//! What the user composes, kept durable on the machine they type on: each
//! thread's composer draft, and the outbox of sent messages the host has
//! not yet acknowledged. Both live as small JSON files under
//! `<data dir>/compose/`, each written with fsync before the call that
//! wrote it returns, so a crash, a kill, or a restart of the app, the
//! host, or the link never loses what was typed or sent.
//!
//! A sent message is handed to the host under its request id. It leaves
//! the outbox only when the host answers, which it does after the message
//! is committed to its store. While the link is down, or an attempt ends
//! without an answer, it waits, with later messages to its thread behind
//! it, and is handed over again on its own under the same request id,
//! which the host deduplicates. Other threads' messages go meanwhile. A
//! refusal, or River Pilot closing first, leaves it visible until the user
//! retries it under the same request id or dismisses it.
//!
//! An answer to a question waits in `answers/` the same way, but is handed
//! over again on its own while no answer arrives: the host records an
//! identical answer once, so a repeat after a lost reply or a restart costs
//! nothing. A refused answer stays, marked failed, until the user submits
//! the question again or the answer is dismissed.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::{debug, info, warn};

use crate::{
    action::Action,
    model::{Attachment, Skill},
    questions::Answer,
    queue::Delivery,
};

/// The suffix an outbox answer that carries pictures is kept under. A build
/// from before answers carried pictures reads only `.json` files there: it
/// would read such an answer without its pictures, hand over the rest, and
/// remove it once the host took that. It never sees this file, so the answer
/// waits, whole, for a build that sends it. Written as `.json` again once no
/// build the app can be rolled back to predates `link::ANSWER_ATTACHMENTS`.
const PICTURED: &str = ".pictures";
/// The suffix an outbox answer that carries a form's note is kept under,
/// for the same reason: a build from before notes reads `.json` and
/// `.pictures` files and would hand the answer over without its note.
/// Written as `.json` again once no build the app can be rolled back to
/// predates `link::ANSWER_NOTE`.
const NOTED: &str = ".noted";
const JSON: &str = ".json";

/// How long an answer the host did not confirm waits before it is handed over again.
const ANSWER_RETRY: std::time::Duration = std::time::Duration::from_secs(1);
/// How long a message waits before it is handed over again after the link
/// failed it, doubling up to `SEND_RETRY_MAX` while the link stays down.
const SEND_RETRY_MIN: std::time::Duration = std::time::Duration::from_secs(1);
const SEND_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(5);

/// One thread's unsent composer contents.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub thread_id: String,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Increases with every edit; a write older than the stored one is
    /// ignored, so saves that land out of order cannot resurrect old text.
    pub rev: u64,
    /// The host whose thread this draft belongs to, when a build before
    /// hosts saved it; this window's drafts name none and are always shown.
    #[serde(default)]
    pub host: String,
}

/// A message the user sent that the host has not acknowledged yet.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Outgoing {
    /// The request id the host deduplicates on; a UUID.
    pub id: String,
    /// The id of the host that owns the thread.
    pub host: String,
    pub thread_id: String,
    pub prompt: String,
    #[serde(default)]
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub delivery: Delivery,
    /// Steer the message once the host has queued it: a released build set
    /// it when the user steered a message still in the outbox.
    #[serde(default)]
    pub steer: bool,
    pub created_at: String,
    /// The composer revision this send cleared, so a crash between the
    /// outbox write and the clear can finish the clear on the next open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_rev: Option<u64>,
    /// Why the last attempt did not deliver it; it waits for a retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// The failed attempt may have reached the host (the link dropped or no
    /// answer came), so it is shown as unconfirmed, never as not sent. A
    /// retry reuses the request id, which the host deduplicates.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconfirmed: bool,
    /// Provenance and structured payload when sent from an interactive HTML
    /// preview (`link::PAGE_REPLY`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<crate::message::PageReply>,
}

/// An answer to a question that the host has not acknowledged yet.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingAnswer {
    /// Names this outbox entry; a UUID.
    pub id: String,
    /// Which backend the question is on: `local` or the attached host.
    pub host: String,
    pub thread_id: String,
    /// The question item's id.
    pub question: String,
    pub answers: BTreeMap<String, Answer>,
    /// The user's note for the whole form, when the question was asked as one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: String,
    /// Why the host refused it; it waits for a resubmission or a dismissal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
}

/// Why a delivery attempt did not end in the host's answer.
#[derive(Debug)]
pub enum Undelivered {
    /// The host answered and refused the message.
    Refused(String),
    /// No answer arrived; the host may hold the message.
    Unconfirmed(String),
}

impl std::fmt::Display for Undelivered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(error) | Self::Unconfirmed(error) => f.write_str(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    /// Waiting for its turn to be handed to the host.
    Waiting,
    /// Handed to the host; its answer has not arrived.
    Delivering,
    /// Not delivered; waits for the user to retry or dismiss it.
    Failed,
}

/// An outbox entry as the interface shows it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    #[serde(flatten)]
    pub outgoing: Outgoing,
    pub state: PendingState,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    /// The whole outbox, after any change.
    Outbox {
        pending: Vec<Pending>,
        answers: Vec<OutgoingAnswer>,
    },
    /// The host acknowledged this message; it left the outbox.
    Delivered { id: String, thread_id: String },
}

/// The backend messages are delivered to.
pub trait Transport: Send + Sync + 'static {
    /// The id of the daemon answering; `None` while there is none yet. It
    /// takes a message for any host: its own threads it queues, a
    /// replica's it forwards to the owner.
    fn host(&self) -> Option<String>;
    fn act(&self, action: Action) -> impl Future<Output = Result<Value, Undelivered>> + Send;
    fn workflow(
        &self,
        thread_id: String,
        operation: &'static str,
        input: Value,
    ) -> impl Future<Output = Result<Value, Undelivered>> + Send;
    /// Whether the host records a repeated answer without side effects
    /// (`link::ANSWER_RETRIES`), so one that may have arrived can be handed
    /// over again; `None` while that is not known yet, as during a connect.
    fn retries_answers(&self) -> Option<bool>;
    /// Whether the host takes a form's note apart from its answers
    /// (`link::ANSWER_NOTE`); `None` while that is not known yet, as during
    /// a connect, when an answer with a note waits. One that does not take
    /// notes gets the note folded into the answers' text
    /// (`questions::fold_note`), so it is never lost.
    fn takes_answer_notes(&self) -> Option<bool> {
        Some(false)
    }
}

type Listener = Box<dyn Fn(Event) + Send + Sync>;

pub struct Compose {
    root: PathBuf,
    state: Mutex<Inner>,
    kick: Notify,
    listener: Mutex<Option<Listener>>,
    /// Set while this computer's history is being deleted (`seal`).
    sealed: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct Inner {
    drafts: HashMap<String, Draft>,
    outbox: HashMap<String, Entry>,
    answers: HashMap<String, OutgoingAnswer>,
    /// Answers that may have reached the host: an attempt ended without its
    /// reply, or an earlier run left them.
    unconfirmed: HashSet<String>,
}

struct Entry {
    outgoing: Outgoing,
    delivering: bool,
}

/// Fails while `data_dir`'s compose store holds what a move would strand:
/// outbox messages and drafts name the host they were typed for, and draft
/// attachments are paths on this machine.
pub fn require_movable(data_dir: &Path, doing: &str) -> Result<()> {
    let root = data_dir.join("compose");
    let unsent = files(&root.join("outbox"), JSON)?.len()
        + files(&root.join("answers"), JSON)?.len()
        + files(&root.join("answers"), PICTURED)?.len()
        + files(&root.join("answers"), NOTED)?.len();
    if unsent > 0 {
        bail!(
            "{unsent} message(s) typed in this River Pilot have not reached their host yet; open River Pilot, Retry or Dismiss them, then try {doing} again"
        );
    }
    let mut unsent = 0;
    for path in files(&root.join("drafts"), JSON)? {
        let draft: Draft = serde_json::from_slice(&fs_err::read(&path)?)
            .with_context(|| format!("reading the draft {}", path.display()))?;
        if !draft.text.trim().is_empty() || !draft.attachments.is_empty() {
            unsent += 1;
        }
    }
    if unsent > 0 {
        bail!(
            "{unsent} unsent draft(s) in this River Pilot belong to the host they were typed for; open River Pilot, send, copy or clear them, then try {doing} again"
        );
    }
    Ok(())
}

/// The compose files in `dir` whose names end in `suffix`.
fn files(dir: &Path, suffix: &str) -> Result<Vec<PathBuf>> {
    match fs_err::read_dir(dir) {
        Ok(entries) => Ok(entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(suffix) && !name.contains(".tmp-"))
            })
            .collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error).with_context(|| format!("reading {}", dir.display())),
    }
}

impl Compose {
    /// Opens the compose store under `data_dir`, reading every draft and
    /// outbox entry left by an earlier run. A message an earlier run never
    /// heard back about is shown as failed: the host may or may not hold
    /// it, and only the user's retry sends it again. An answer is handed
    /// over again.
    pub fn open(data_dir: &Path) -> Result<Self> {
        let root = data_dir.join("compose");
        for dir in ["drafts", "outbox", "answers"] {
            fs_err::create_dir_all(root.join(dir))
                .with_context(|| format!("creating the compose store in {}", root.display()))?;
        }
        let mut inner = Inner::default();
        for draft in read_dir::<Draft>(&root.join("drafts"), JSON)? {
            inner.drafts.insert(draft.thread_id.clone(), draft);
        }
        for mut outgoing in read_dir::<Outgoing>(&root.join("outbox"), JSON)? {
            if outgoing.failed.is_none() {
                outgoing.failed = Some(format!(
                    "River Pilot closed before {} confirmed this message",
                    outgoing.host
                ));
                outgoing.unconfirmed = true;
            }
            inner.outbox.insert(
                outgoing.id.clone(),
                Entry {
                    outgoing,
                    delivering: false,
                },
            );
        }
        for suffix in [JSON, PICTURED, NOTED] {
            for answer in read_dir::<OutgoingAnswer>(&root.join("answers"), suffix)? {
                inner.unconfirmed.insert(answer.id.clone());
                inner.answers.insert(answer.id.clone(), answer);
            }
        }
        let compose = Self {
            root,
            state: Mutex::new(inner),
            kick: Notify::new(),
            listener: Mutex::new(None),
            sealed: std::sync::atomic::AtomicBool::new(false),
        };
        compose.clear_sent_drafts()?;
        let state = compose.state.lock();
        info!(
            root = %compose.root.display(),
            drafts = state.drafts.len(),
            outbox = state.outbox.len(),
            answers = state.answers.len(),
            "compose store open"
        );
        drop(state);
        Ok(compose)
    }

    /// A send that crashed between writing its outbox entry and clearing
    /// the composer left the sent text in the composer; the clear it
    /// recorded is finished now, unless a newer edit already replaced it.
    fn clear_sent_drafts(&self) -> Result<()> {
        let mut state = self.state.lock();
        let sent: Vec<Outgoing> = state
            .outbox
            .values()
            .map(|entry| entry.outgoing.clone())
            .collect();
        for outgoing in sent {
            self.finish_clear(&mut state, &outgoing)?;
        }
        Ok(())
    }

    /// Writes the empty draft a send recorded, unless a draft at that
    /// revision or newer is already on disk. A message's outbox record is
    /// removed only after this succeeds, so a restart never brings sent
    /// text back as a draft.
    fn finish_clear(&self, state: &mut Inner, outgoing: &Outgoing) -> Result<()> {
        let Some(rev) = outgoing.cleared_rev else {
            return Ok(());
        };
        if state
            .drafts
            .get(&outgoing.thread_id)
            .is_some_and(|draft| draft.rev >= rev)
        {
            return Ok(());
        }
        let draft = Draft {
            thread_id: outgoing.thread_id.clone(),
            text: String::new(),
            attachments: Vec::new(),
            rev,
            host: state
                .drafts
                .get(&outgoing.thread_id)
                .map_or_else(|| outgoing.host.clone(), |draft| draft.host.clone()),
        };
        self.write_draft(state, draft)
    }

    pub fn set_listener(&self, listener: impl Fn(Event) + Send + Sync + 'static) {
        *self.listener.lock() = Some(Box::new(listener));
        self.publish();
    }

    pub fn drafts(&self) -> Vec<Draft> {
        self.state.lock().drafts.values().cloned().collect()
    }

    pub fn pending(&self) -> Vec<Pending> {
        pending(&self.state.lock())
    }

    pub fn answers(&self) -> Vec<OutgoingAnswer> {
        answers(&self.state.lock())
    }

    /// Puts an answer in the outbox, durably, then hands it to the
    /// deliverer. It replaces a refused answer to the same question.
    /// Submitting the same id again is a no-op.
    pub fn answer(&self, answer: OutgoingAnswer) -> Result<()> {
        self.writable()?;
        uuid::Uuid::parse_str(&answer.id)
            .with_context(|| format!("answer id {:?} is not a UUID", answer.id))?;
        {
            let mut state = self.state.lock();
            if state.answers.contains_key(&answer.id) {
                return Ok(());
            }
            let refused: Vec<(String, PathBuf)> = state
                .answers
                .values()
                .filter(|held| {
                    held.failed.is_some()
                        && held.host == answer.host
                        && held.thread_id == answer.thread_id
                        && held.question == answer.question
                })
                .map(|held| (held.id.clone(), self.answer_path(held)))
                .collect();
            write_json(&self.answer_path(&answer), &answer)?;
            state.answers.insert(answer.id.clone(), answer);
            for (id, path) in refused {
                remove_file(&path)?;
                state.answers.remove(&id);
            }
        }
        self.publish();
        self.kick.notify_one();
        Ok(())
    }

    /// Removes a refused answer, at the user's request or because its
    /// question was resolved another way.
    pub fn dismiss_answer(&self, id: &str) -> Result<()> {
        {
            let mut state = self.state.lock();
            let Some(answer) = state.answers.get(id) else {
                return Ok(());
            };
            if answer.failed.is_none() {
                bail!("this answer is still being delivered");
            }
            remove_file(&self.answer_path(answer))?;
            state.answers.remove(id);
            state.unconfirmed.remove(id);
        }
        self.publish();
        Ok(())
    }

    /// Saves a thread's composer contents, unless a newer edit already
    /// landed. Returns whether it was written.
    pub fn save_draft(&self, draft: Draft) -> Result<bool> {
        self.writable()?;
        let mut state = self.state.lock();
        if state
            .drafts
            .get(&draft.thread_id)
            .is_some_and(|saved| saved.rev > draft.rev)
        {
            return Ok(false);
        }
        self.write_draft(&mut state, draft)?;
        Ok(true)
    }

    /// Deletes a draft the user dismissed, the only way a draft leaves
    /// disk, unless an edit newer than `rev` has landed since. Returns
    /// whether it was deleted.
    pub fn discard_draft(&self, thread_id: &str, rev: u64) -> Result<bool> {
        let mut state = self.state.lock();
        if state
            .drafts
            .get(thread_id)
            .is_some_and(|draft| draft.rev > rev)
        {
            return Ok(false);
        }
        remove_file(&self.draft_path(thread_id))?;
        state.drafts.remove(thread_id);
        Ok(true)
    }

    /// Puts a sent message in the outbox, durably, and clears the thread's
    /// composer as of `cleared_rev`, if given, then hands it to the
    /// deliverer. Sending the same id again is a no-op.
    pub fn send(&self, mut outgoing: Outgoing, cleared_rev: Option<u64>) -> Result<()> {
        self.writable()?;
        uuid::Uuid::parse_str(&outgoing.id)
            .with_context(|| format!("outbox request id {:?} is not a UUID", outgoing.id))?;
        if outgoing.prompt.trim().is_empty() && outgoing.attachments.is_empty() {
            bail!("Message must not be empty");
        }
        {
            let mut state = self.state.lock();
            if state.outbox.contains_key(&outgoing.id) {
                return Ok(());
            }
            outgoing.cleared_rev = cleared_rev;
            write_json(&self.outbox_path(&outgoing.id), &outgoing)?;
            if let Err(error) = self.finish_clear(&mut state, &outgoing) {
                // The message is safe in the outbox, which keeps the clear
                // until it is on disk; `clear_sent_drafts` retries it on open.
                warn!(error = %format!("{error:#}"), "clearing a sent draft");
            }
            state.outbox.insert(
                outgoing.id.clone(),
                Entry {
                    outgoing,
                    delivering: false,
                },
            );
        }
        self.publish();
        self.kick.notify_one();
        Ok(())
    }

    /// Hands waiting messages to the host now instead of after the retry
    /// backoff: a link they wait on may be back.
    pub fn wake(&self) {
        self.kick.notify_one();
    }

    /// Hands a failed message to the host again, under the same request id.
    pub fn retry(&self, id: &str) -> Result<()> {
        self.update(id, |outgoing| {
            outgoing.failed = None;
            outgoing.unconfirmed = false;
        })?;
        self.publish();
        self.kick.notify_one();
        Ok(())
    }

    /// Refuses every new draft, message and answer until `clear_all` or
    /// `unseal`, while this computer's history is being deleted, so nothing
    /// the window still holds is written back.
    pub fn seal(&self) {
        self.sealed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Takes drafts, messages and answers again after `seal`.
    pub fn unseal(&self) {
        self.sealed
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    fn writable(&self) -> Result<()> {
        if self.sealed.load(std::sync::atomic::Ordering::SeqCst) {
            bail!("River Pilot is deleting this computer's history");
        }
        Ok(())
    }

    /// Deletes every draft, outbox message and answer, and every file the
    /// compose store holds, unreadable ones set aside included, as deleting
    /// this computer's history does; then takes new ones again. A delivery
    /// already handed over may still land; nothing is handed over after.
    ///
    /// It changes only the compose store's own folders, never through a link
    /// (`reset_fs`): a compose store, or a folder in it, that is a link goes
    /// as a link, and what it points at is never touched.
    #[deny(clippy::disallowed_methods)]
    pub fn clear_all(&self) -> Result<()> {
        {
            let mut state = self.state.lock();
            let window = self
                .root
                .parent()
                .context("a compose store with no parent")?;
            let window =
                crate::reset_fs::Owned::resolve(window, crate::reset_fs::home().as_deref())?;
            if fs_err::symlink_metadata(&self.root).is_ok_and(|metadata| !metadata.is_dir()) {
                crate::reset_fs::remove_owned(&window, &self.root)?;
            }
            crate::reset_fs::create_dir_owned(&window, &self.root)?;
            let store =
                crate::reset_fs::Owned::resolve(&self.root, crate::reset_fs::home().as_deref())?;
            for dir in ["drafts", "outbox", "answers"] {
                let dir = self.root.join(dir);
                crate::reset_fs::remove_owned(&store, &dir)?;
                crate::reset_fs::create_dir_owned(&store, &dir)?;
            }
            sync_dir(&self.root.join("drafts"))?;
            *state = Inner::default();
        }
        self.unseal();
        self.publish();
        Ok(())
    }

    /// Removes a failed message from the outbox at the user's request.
    pub fn dismiss(&self, id: &str) -> Result<()> {
        {
            let mut state = self.state.lock();
            let Some(entry) = state.outbox.get(id) else {
                bail!("no outbox message {id}");
            };
            if entry.outgoing.failed.is_none() {
                bail!("this message is still being delivered");
            }
            let outgoing = entry.outgoing.clone();
            self.finish_clear(&mut state, &outgoing)
                .context("clearing the composer this message was sent from")?;
            remove_file(&self.outbox_path(id))?;
            state.outbox.remove(id);
        }
        self.publish();
        Ok(())
    }

    /// Applies `change` to an outbox entry and writes it, under the store
    /// lock, so concurrent changes to one entry cannot overwrite each other.
    fn update(&self, id: &str, change: impl FnOnce(&mut Outgoing)) -> Result<()> {
        let mut state = self.state.lock();
        let Some(entry) = state.outbox.get_mut(id) else {
            bail!("no outbox message {id}");
        };
        let mut outgoing = entry.outgoing.clone();
        change(&mut outgoing);
        if outgoing != entry.outgoing {
            write_json(&self.outbox_path(id), &outgoing)?;
            entry.outgoing = outgoing;
        }
        Ok(())
    }

    /// Delivers the outbox for as long as the process runs: each message
    /// that is waiting, oldest first, handed to the host once.
    pub async fn deliver(self: Arc<Self>, transport: impl Transport) {
        let mut send_retry = SEND_RETRY_MIN;
        loop {
            let unconfirmed = self.deliver_answers(&transport).await;
            let link_down = self.deliver_waiting(&transport).await;
            let wait = if link_down {
                let wait = send_retry;
                send_retry = (send_retry * 2).min(SEND_RETRY_MAX);
                Some(wait)
            } else {
                send_retry = SEND_RETRY_MIN;
                unconfirmed.then_some(ANSWER_RETRY)
            };
            match wait {
                Some(wait) => tokio::select! {
                    () = self.kick.notified() => {}
                    () = tokio::time::sleep(wait) => {}
                },
                None => self.kick.notified().await,
            }
        }
    }

    /// Hands each answer to the host, oldest first, once there is one: the
    /// host takes an answer for any thread it shows, its own or a replica's,
    /// and routes it to the owner. Returns whether any is still unconfirmed,
    /// to be handed over again after `ANSWER_RETRY`.
    async fn deliver_answers(&self, transport: &impl Transport) -> bool {
        let Some(host) = transport.host() else {
            return self
                .state
                .lock()
                .answers
                .values()
                .any(|answer| answer.failed.is_none());
        };
        let mut unconfirmed = false;
        for answer in self
            .answers()
            .into_iter()
            .filter(|answer| answer.failed.is_none())
        {
            // An answer cleared while an earlier one was being handed over
            // (`clear_all`) is not handed over.
            if !self.state.lock().answers.contains_key(&answer.id) {
                continue;
            }
            if self.state.lock().unconfirmed.contains(&answer.id) {
                match transport.retries_answers() {
                    Some(true) => {}
                    Some(false) => {
                        self.refuse(
                            &answer.id,
                            format!("{host} may have recorded this answer before the link dropped; check the thread, then submit again or dismiss it"),
                        );
                        continue;
                    }
                    None => {
                        unconfirmed = true;
                        continue;
                    }
                }
            }
            let mut answers = answer.answers.clone();
            let mut note = None;
            if let Some(written) = &answer.note {
                match transport.takes_answer_notes() {
                    Some(true) => note = Some(written),
                    Some(false) => crate::questions::fold_note(&mut answers, written),
                    // Folded only once the host is known not to take notes.
                    None => {
                        unconfirmed = true;
                        continue;
                    }
                }
            }
            let mut input = json!({"id": answer.question, "answers": answers});
            if let Some(note) = note {
                input["note"] = json!(note);
            }
            let result = transport
                .workflow(answer.thread_id.clone(), "answer_question", input)
                .await;
            {
                let mut state = self.state.lock();
                match result {
                    Ok(_) => {
                        debug!(id = %answer.id, thread = %answer.thread_id, "answer delivered");
                        state.unconfirmed.remove(&answer.id);
                        if let Err(error) = remove_file(&self.answer_path(&answer)) {
                            // The host records an identical answer once, so a file
                            // that could not be removed costs a repeat, never a duplicate.
                            warn!(id = %answer.id, error = %format!("{error:#}"), "removing a delivered answer");
                        }
                        state.answers.remove(&answer.id);
                    }
                    Err(Undelivered::Unconfirmed(error)) => {
                        debug!(id = %answer.id, thread = %answer.thread_id, %error, "an answer is unconfirmed; handing it over again");
                        state.unconfirmed.insert(answer.id.clone());
                        unconfirmed = true;
                        continue;
                    }
                    Err(Undelivered::Refused(error)) => {
                        drop(state);
                        self.refuse(&answer.id, error);
                        continue;
                    }
                }
            }
            self.publish();
        }
        unconfirmed
    }

    /// Marks an answer failed, on disk and in memory, and publishes it.
    fn refuse(&self, id: &str, error: String) {
        warn!(%id, %error, "an answer was not recorded");
        {
            let mut state = self.state.lock();
            state.unconfirmed.remove(id);
            if let Some(held) = state.answers.get_mut(id) {
                held.failed = Some(error);
                if let Err(write) = write_json(&self.answer_path(held), &*held) {
                    warn!(%id, error = %format!("{write:#}"), "recording a refused answer");
                }
            }
        }
        self.publish();
    }

    /// Hands each waiting message to the host, oldest first. Returns whether
    /// the link failed one, which then waits with every later message to its
    /// thread behind it; other threads' messages still go.
    async fn deliver_waiting(&self, transport: &impl Transport) -> bool {
        let mut held: HashSet<String> = HashSet::new();
        loop {
            let next = {
                let mut state = self.state.lock();
                let next = state
                    .outbox
                    .values_mut()
                    .filter(|entry| {
                        entry.outgoing.failed.is_none()
                            && !entry.delivering
                            && !held.contains(&entry.outgoing.thread_id)
                    })
                    .min_by(|a, b| {
                        (&a.outgoing.created_at, &a.outgoing.id)
                            .cmp(&(&b.outgoing.created_at, &b.outgoing.id))
                    });
                next.map(|entry| {
                    entry.delivering = true;
                    entry.outgoing.clone()
                })
            };
            let Some(outgoing) = next else {
                return !held.is_empty();
            };
            self.publish();
            let result = match transport.host() {
                Some(_) => {
                    let action = Action::Send {
                        id: outgoing.thread_id.clone(),
                        request: Some(outgoing.id.clone()),
                        prompt: outgoing.prompt.clone(),
                        skills: outgoing.skills.clone(),
                        attachments: outgoing.attachments.clone(),
                        delivery: outgoing.delivery,
                        page: outgoing.page.clone().map(Box::new),
                    };
                    transport.act(action).await
                }
                None => Err(Undelivered::Unconfirmed(
                    "River Pilot is still starting".to_owned(),
                )),
            };
            match result {
                Ok(_) => self.acknowledged(&outgoing, transport).await,
                Err(Undelivered::Unconfirmed(error)) => {
                    info!(id = %outgoing.id, thread = %outgoing.thread_id, %error, "a message waits for the link");
                    self.waits(&outgoing.id);
                    held.insert(outgoing.thread_id.clone());
                }
                Err(Undelivered::Refused(error)) => {
                    warn!(id = %outgoing.id, thread = %outgoing.thread_id, %error, "a message was not delivered");
                    self.failed(&outgoing.id, error, false);
                }
            }
        }
    }

    /// Drops an acknowledged message from the outbox, then steers it if
    /// that was asked for while it was in the outbox.
    async fn acknowledged(&self, outgoing: &Outgoing, transport: &impl Transport) {
        let steer = {
            let listener = self.listener.lock();
            let mut state = self.state.lock();
            let steer = state
                .outbox
                .get(&outgoing.id)
                .is_some_and(|entry| entry.outgoing.steer);
            let cleared = self
                .finish_clear(&mut state, outgoing)
                .inspect_err(|error| warn!(id = %outgoing.id, error = %format!("{error:#}"), "clearing a delivered message's draft"))
                .is_ok();
            if cleared && let Err(error) = remove_file(&self.outbox_path(&outgoing.id)) {
                // The host deduplicates a retry, so a file that could not be
                // removed costs a repeat, never a duplicate.
                warn!(id = %outgoing.id, error = %format!("{error:#}"), "removing a delivered message");
            }
            state.outbox.remove(&outgoing.id);
            drop(state);
            debug!(id = %outgoing.id, thread = %outgoing.thread_id, "message delivered");
            if let Some(listener) = &*listener {
                listener(Event::Delivered {
                    id: outgoing.id.clone(),
                    thread_id: outgoing.thread_id.clone(),
                });
            }
            steer
        };
        self.publish();
        if steer && outgoing.delivery == Delivery::Queue {
            let steer = Action::SendQueued {
                id: outgoing.thread_id.clone(),
                request: outgoing.id.clone(),
                delivery: Delivery::Steer,
                prompt: None,
                attachments: None,
            };
            if let Err(error) = transport.act(steer).await {
                warn!(id = %outgoing.id, %error, "steering a delivered message");
            }
        }
    }

    /// Puts a message the link failed back to waiting, marked as possibly
    /// held by the host, for the next attempt under the same request id.
    fn waits(&self, id: &str) {
        {
            let mut state = self.state.lock();
            if let Some(entry) = state.outbox.get_mut(id) {
                entry.delivering = false;
                if !entry.outgoing.unconfirmed {
                    entry.outgoing.unconfirmed = true;
                    if let Err(write) = write_json(&self.outbox_path(id), &entry.outgoing) {
                        warn!(%id, error = %format!("{write:#}"), "recording an unconfirmed delivery");
                    }
                }
            }
        }
        self.publish();
    }

    /// Marks a message failed. Memory changes even if the disk write does
    /// not: a message never handed over again on its own, and a file still
    /// without the mark is loaded as failed on the next open anyway.
    fn failed(&self, id: &str, error: String, unconfirmed: bool) {
        {
            let mut state = self.state.lock();
            if let Some(entry) = state.outbox.get_mut(id) {
                entry.outgoing.failed = Some(error);
                entry.outgoing.unconfirmed = unconfirmed;
                entry.delivering = false;
                if let Err(write) = write_json(&self.outbox_path(id), &entry.outgoing) {
                    warn!(%id, error = %format!("{write:#}"), "recording a failed delivery");
                }
            }
        }
        self.publish();
    }

    fn write_draft(&self, state: &mut Inner, draft: Draft) -> Result<()> {
        write_json(&self.draft_path(&draft.thread_id), &draft)?;
        state.drafts.insert(draft.thread_id.clone(), draft);
        Ok(())
    }

    /// Reads and emits the outbox under the listener lock, so snapshots
    /// reach the window in the order they were taken. `acknowledged` holds
    /// the same lock from removing a message to emitting `Delivered`, so no
    /// snapshot without it reaches the window first.
    fn publish(&self) {
        let listener = self.listener.lock();
        let (pending, answers) = {
            let state = self.state.lock();
            (pending(&state), answers(&state))
        };
        if let Some(listener) = &*listener {
            listener(Event::Outbox { pending, answers });
        }
    }

    fn draft_path(&self, thread_id: &str) -> PathBuf {
        self.root
            .join("drafts")
            .join(format!("{}.json", file_stem(thread_id)))
    }

    /// Where `answer` waits: under `NOTED` when it carries a form's note,
    /// else under `PICTURED` when it carries pictures.
    fn answer_path(&self, answer: &OutgoingAnswer) -> PathBuf {
        let pictured = answer
            .answers
            .values()
            .any(|answer| !answer.attachments.is_empty());
        let suffix = if answer.note.is_some() {
            NOTED
        } else if pictured {
            PICTURED
        } else {
            JSON
        };
        self.root
            .join("answers")
            .join(format!("{}{suffix}", file_stem(&answer.id)))
    }

    fn outbox_path(&self, id: &str) -> PathBuf {
        self.root
            .join("outbox")
            .join(format!("{}.json", file_stem(id)))
    }
}

fn pending(state: &Inner) -> Vec<Pending> {
    let mut pending: Vec<Pending> = state
        .outbox
        .values()
        .map(|entry| Pending {
            outgoing: entry.outgoing.clone(),
            state: if entry.outgoing.failed.is_some() {
                PendingState::Failed
            } else if entry.delivering {
                PendingState::Delivering
            } else {
                PendingState::Waiting
            },
        })
        .collect();
    pending.sort_by(|a, b| {
        (&a.outgoing.created_at, &a.outgoing.id).cmp(&(&b.outgoing.created_at, &b.outgoing.id))
    });
    pending
}

fn answers(state: &Inner) -> Vec<OutgoingAnswer> {
    let mut answers: Vec<OutgoingAnswer> = state.answers.values().cloned().collect();
    answers.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
    answers
}

fn file_stem(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Reads every file in `dir` whose name ends in `suffix`. A file that cannot
/// be decoded is kept on disk, renamed aside, and reported: it may hold the
/// only copy of something the user wrote.
fn read_dir<T: for<'de> Deserialize<'de>>(dir: &Path, suffix: &str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    for entry in fs_err::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.contains(".tmp-") {
            fs_err::remove_file(&path).ok();
            continue;
        }
        if !name.ends_with(suffix) {
            continue;
        }
        let bytes = match fs_err::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!(
                    path = %path.display(),
                    error = %format!("{error:#}"),
                    "could not read compose file; leaving in place"
                );
                continue;
            }
        };
        match serde_json::from_slice::<T>(&bytes) {
            Ok(value) => values.push(value),
            Err(error) => {
                let mut aside = path.with_extension("unreadable");
                if aside.exists() {
                    aside = path.with_extension(format!("unreadable-{}", uuid::Uuid::new_v4()));
                }
                warn!(
                    path = %path.display(),
                    aside = %aside.display(),
                    error = %format!("{error:#}"),
                    "unreadable compose file; kept aside"
                );
                fs_err::rename(&path, &aside).ok();
            }
        }
    }
    Ok(values)
}

/// Writes `value` to `path` so that after this returns the new contents
/// survive a crash or power loss: a synced temporary file renamed over the
/// old one, then the directory synced.
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    let temporary = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    struct Cleanup(Option<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Some(tmp) = &self.0 {
                let _ = fs_err::remove_file(tmp);
            }
        }
    }
    let mut cleanup = Cleanup(Some(temporary.clone()));
    let mut open = fs_err::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use fs_err::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open.open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()
        .with_context(|| format!("syncing {}", temporary.display()))?;
    drop(file);
    fs_err::rename(&temporary, path)?;
    cleanup.0 = None;
    sync_dir(path)
}

fn remove_file(path: &Path) -> Result<()> {
    match fs_err::remove_file(path) {
        Ok(()) => sync_dir(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let dir = path.parent().context("compose file has no directory")?;
        fs_err::File::open(dir)?
            .sync_all()
            .with_context(|| format!("syncing {}", dir.display()))
    }
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}
