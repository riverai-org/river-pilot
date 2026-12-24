use anyhow::{Context, Result, bail};
use rusqlite::params;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

use crate::{
    message::Message,
    model::{Attachment, Form, Item, ItemKind, ItemState, Question, Request, Status},
    needs_human::{
        DecisionPriority, DeclaredKind, DeclaredNeed, FormQuestion, RecommendationInput,
    },
    queue::{QueueState, QueuedMessage},
    store::{Store, rows},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskQuestion {
    #[schemars(length(min = 1))]
    pub questions: Vec<QuestionInput>,
    /// Post all the questions as one form: one Needs-you card the user answers together, delivered as one answer with an optional note for the whole form. Give blocked_on, context, priority and about here, not on each question. Omit to post each question as its own decision.
    #[serde(default)]
    pub form: Option<FormInput>,
}

/// The card a form's questions share (`AskQuestion::form`).
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FormInput {
    /// The form's headline, shown as the title of its card.
    pub title: String,
    /// What the user must do or provide, shown on Needs you.
    #[serde(default)]
    pub blocked_on: Option<String>,
    /// Always: two or three plain sentences on what the form is for, so the user can answer without opening the thread.
    #[serde(default)]
    pub context: Option<String>,
    /// Its priority, p0 (work is stopped) to p3 (can wait indefinitely).
    #[serde(default)]
    pub priority: Option<DecisionPriority>,
    /// The ID of the thread the form is about, when it is not this one.
    #[serde(default)]
    pub about: Option<String>,
}

/// How a form's note is labelled where the agent reads it: in its answer,
/// and in an answer's text when the note was folded into it (`fold_note`).
pub const FORM_NOTE_LABEL: &str = "Note for the whole form: ";

/// Whether an `answer_question` call's input carries a form's note.
pub fn has_note(input: &Value) -> bool {
    input["note"]
        .as_str()
        .is_some_and(|note| !note.trim().is_empty())
}

/// What a skipped question folded a note into says in place of its skip,
/// which a host takes with no text (`fold_note`).
pub const FOLDED_SKIP: &str = "Skipped.";

/// Folds a form's note into one answer's text, labelled, for a host that
/// takes no separate note (`link::ANSWER_NOTE`), so the note still reaches
/// the agent. It joins the first answer, by question ID, that is not
/// skipped; when every question is skipped, the first one carries the note
/// instead of its skip, and says it was skipped.
pub fn fold_note(answers: &mut BTreeMap<String, Answer>, note: &str) {
    let note = note.trim();
    if note.is_empty() {
        return;
    }
    let target = answers
        .iter()
        .find(|(_, answer)| !answer.skipped)
        .or_else(|| answers.iter().next())
        .map(|(id, _)| id.clone());
    let Some(answer) = target.and_then(|id| answers.get_mut(&id)) else {
        return;
    };
    let labelled = format!("{FORM_NOTE_LABEL}{note}");
    answer.text = if answer.skipped {
        format!("{FOLDED_SKIP} {labelled}")
    } else if answer.text.trim().is_empty() {
        labelled
    } else {
        format!("{}\n\n{labelled}", answer.text)
    };
    answer.skipped = false;
}

/// An `answer_question` call's input made ready for an owner that takes a
/// form's note apart as `takes_notes` says (`link::ANSWER_NOTE`): the note
/// kept, folded into the answers, or, while that is not known, the call not
/// sent yet, with a link error the window's outbox hands it over again on.
pub fn note_for_owner(input: &mut Value, takes_notes: Option<bool>, owner: &str) -> Result<()> {
    if !has_note(input) {
        return Ok(());
    }
    match takes_notes {
        Some(true) => Ok(()),
        Some(false) => fold_note_into_input(input),
        None => bail!("{}Not connected to {owner}", crate::link::LINK_ERROR),
    }
}

/// `fold_note` on an `answer_question` call's input: its `note` taken out
/// and folded into its `answers`.
pub fn fold_note_into_input(input: &mut Value) -> Result<()> {
    let Some(note) = input
        .as_object_mut()
        .and_then(|fields| fields.remove("note"))
    else {
        return Ok(());
    };
    let Some(note) = note.as_str().filter(|note| !note.trim().is_empty()) else {
        return Ok(());
    };
    let mut answers: BTreeMap<String, Answer> =
        serde_json::from_value(input["answers"].clone()).context("Invalid question answers")?;
    fold_note(&mut answers, note);
    input["answers"] = serde_json::to_value(answers)?;
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionInput {
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub multiple: bool,
    /// What the user must do or provide, shown on Needs you.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_on: Option<String>,
    /// The ID of the thread the question is about, when it is not this one. Needs you heads the card with that thread's warp and name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Always: two or three plain sentences the user can decide from without opening the thread: the situation, the problem, and the fix you propose. Link a document, a plan, or a long list; never paste it here. Show what the decision turns on here, as a Markdown image or a link, instead of saying where in the thread it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The choice you would make (or choices when multiple=true); with options, from them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<RecommendationInput>,
    /// Choices you would make when multiple=true; with options, from them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommendations: Vec<String>,
    /// Its priority, p0 (work is stopped) to p3 (can wait indefinitely).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<crate::needs_human::DecisionPriority>,
}

/// The skip reason of a question its thread's retirement closed.
pub(crate) const SKIPPED_BY_RETIREMENT: &str = "Skipped because the thread was retired";

impl QuestionInput {
    /// Checks the words as they are recorded and shown, without citation
    /// markers: removing one can empty a choice or make two the same.
    pub(crate) fn validate(&self) -> Result<()> {
        use crate::hosted_search::stripped;
        if stripped(&self.question).trim().is_empty() {
            bail!("Question must not be empty");
        }
        let mut options = HashSet::new();
        for option in &self.options {
            let option = stripped(option);
            if option.trim().is_empty() || !options.insert(option) {
                bail!("Question choices must be nonempty and unique");
            }
        }
        Ok(())
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnswerQuestion {
    Read {
        thread: String,
    },
    Answer {
        thread: String,
        id: String,
        answers: BTreeMap<String, Answer>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, JsonSchema)]
pub struct Answer {
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub text: String,
    /// The responder declined to answer; `selected` and `text` are empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
    /// Pictures the user added to the answer, saved on the thread's host.
    /// Only the user's own answer carries any (`queue::answer_question`);
    /// they are no part of what a thread answering for the user may send.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub attachments: Vec<Attachment>,
}

/// The pictures of the answers a thread has not read yet, by path: each as
/// the `data:` URL its model request carries, or `None` for one that could
/// not be read, which the agent is still told the path of.
pub type AnswerImages = std::collections::HashMap<String, Option<String>>;

impl Store {
    /// The first open question `owner` waits on, unless the user dismissed
    /// its card.
    pub fn pending_question(&self, owner: &str) -> Result<Option<Item>> {
        rows(&self.conn, "SELECT body FROM items INDEXED BY items_pending_questions WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending' AND json_extract(body,'$.request.blocking') IS NOT 0 AND NOT EXISTS(SELECT 1 FROM dismissed_needs WHERE kind='decision' AND version=items.id) ORDER BY seq LIMIT 1", [owner])?
            .pop().map(serde_json::from_value).transpose().context("Reading unanswered question")
    }

    /// A question batch as an earlier build stored it: no Needs-you row, and
    /// `blocking` absent.
    #[cfg(test)]
    pub fn ask_question(&mut self, owner: &str, input: Value) -> Result<Item> {
        let mut item = self.question_item(
            owner,
            serde_json::from_value(input).context("Invalid question")?,
            true,
        )?;
        if let Some(request) = &mut item.request {
            request.blocking = None;
        }
        self.event(&json!({"threadId":owner,"kind":"item","item":item}))?;
        Ok(item)
    }

    /// Posts each question as a Needs-you decision; the thread is never
    /// paused. A thread that neither acts for the user nor persists asks
    /// because it needs the answer, so it waits on its decisions (`blocking`).
    pub fn ask(&mut self, owner: &str, input: Value) -> Result<Vec<Value>> {
        let thread = self.thread(owner)?;
        let blocking = !thread.delegate && thread.persistent.is_none();
        let input: AskQuestion = serde_json::from_value(input).context("Invalid question")?;
        if input.questions.is_empty() {
            bail!("Ask at least one question");
        }
        for about in input
            .questions
            .iter()
            .filter_map(|q| q.about.as_deref())
            .chain(input.form.as_ref().and_then(|form| form.about.as_deref()))
        {
            self.thread(about)
                .with_context(|| format!("about names no thread: {about}"))?;
        }
        if let Some(form) = input.form {
            let need = form_need(owner, form, input.questions)?;
            return self.declare(owner, None, &[need], blocking);
        }
        let needs = input
            .questions
            .into_iter()
            .map(|question| {
                let recommendations = crate::needs_human::merge_recommendations(
                    question.recommendation,
                    question.recommendations,
                );
                let recommendation = recommendations.first().cloned();
                DeclaredNeed {
                    kind: DeclaredKind::Decision,
                    url: format!("thread:{}", question.about.as_deref().unwrap_or(owner)),
                    title: question.question.clone(),
                    blocked_on: Some(
                        question
                            .blocked_on
                            .unwrap_or_else(|| "Answer this question.".to_owned()),
                    ),
                    question: Some(question.question),
                    options: question.options,
                    multiple: question.multiple,
                    context: question.context,
                    recommendation,
                    recommendations,
                    priority: question.priority,
                    body: None,
                    due: None,
                    memory: None,
                    questions: Vec::new(),
                }
            })
            .collect::<Vec<_>>();
        self.declare(owner, None, &needs, blocking)
    }

    /// Completes the requests an open question held on an idle thread, once
    /// none is open; returns the thread callers to wake. A turn that ends
    /// does this itself; this is for a question the user dismissed.
    pub fn release_held(&mut self, owner: &str) -> Result<Vec<String>> {
        let thread = self.thread(owner)?;
        if thread.status != Status::Idle
            || thread.sleep.as_ref().is_some_and(|sleep| sleep.pending)
            || self.pending_question(owner)?.is_some()
        {
            return Ok(Vec::new());
        }
        if thread.queue_paused {
            return self.complete_requests(owner, Status::Killed, None);
        }
        let signals = if self.nudge_applies(&thread) {
            self.open_task_signals(owner)?
        } else {
            Vec::new()
        };
        let task = self.open_task(owner, &signals)?;
        let held = task
            .as_deref()
            .filter(|_| self.holds_requests(&thread, &signals));
        let recipients = self.complete_requests(owner, Status::Idle, held)?;
        let mut thread = self.thread(owner)?;
        self.arm_nudge(&mut thread, task);
        self.save_thread(&thread)?;
        Ok(recipients)
    }

    pub(crate) fn question_item(
        &self,
        owner: &str,
        mut input: AskQuestion,
        blocking: bool,
    ) -> Result<Item> {
        self.thread(owner)?;
        for question in &mut input.questions {
            std::iter::once(&mut question.question)
                .chain(&mut question.options)
                .for_each(crate::hosted_search::strip_markers);
        }
        if input.questions.is_empty() {
            bail!("Ask at least one question");
        }
        for question in &input.questions {
            question.validate()?;
        }
        let id = Uuid::new_v4().to_string();
        let single = input.questions.len() == 1;
        let form = input.form.map(|form| Form {
            title: form.title,
            note: None,
        });
        let text = match &form {
            Some(form) => form.title.clone(),
            None => input
                .questions
                .iter()
                .map(|q| q.question.as_str())
                .collect::<Vec<_>>()
                .join("\n\n"),
        };
        let questions = input
            .questions
            .into_iter()
            .map(|question| {
                let mut recommendations = crate::needs_human::merge_recommendations(
                    question.recommendation,
                    question.recommendations,
                );
                recommendations
                    .iter_mut()
                    .for_each(crate::hosted_search::strip_markers);
                let recommendations = crate::needs_human::dedup_recommendations(recommendations);
                let recommendation = recommendations.first().cloned();
                Question {
                    id: if single {
                        id.clone()
                    } else {
                        Uuid::new_v4().to_string()
                    },
                    question: question.question,
                    options: question.options,
                    multiple: question.multiple,
                    recommendation,
                    recommendations,
                    blocked_on: question.blocked_on,
                    context: question.context,
                    answer: None,
                }
            })
            .collect();
        let item = Item {
            id: id.clone(),
            thread_id: owner.to_owned(),
            kind: ItemKind::Question,
            text,
            state: ItemState::Pending,
            request: Some(Request {
                id: id.clone(),
                question: true,
                blocking: Some(blocking),
                questions,
                skip_reason: None,
                dismissed: false,
                reason: None,
                form,
            }),
            tool: None,
            at: Some(self.now()?),
            done_at: None,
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
        Ok(item)
    }

    /// Resolves the open question batch an earlier build asked, which has no
    /// card on Needs you, with every answer skipped, for `reason`.
    pub(crate) fn skip_pending_question(
        &mut self,
        owner: &str,
        from: Option<&str>,
        reason: String,
    ) -> Result<Option<Item>> {
        let Some(mut item) = self.pending_question(owner)?.filter(|item| {
            item.request
                .as_ref()
                .is_some_and(|request| request.blocking.is_none())
        }) else {
            return Ok(None);
        };
        let request = item.request.as_mut().context("Question data is missing")?;
        for question in &mut request.questions {
            question.answer = Some(Answer {
                selected: Vec::new(),
                text: String::new(),
                skipped: true,
                attachments: Vec::new(),
            });
        }
        request.skip_reason = Some(reason);
        item.from = from.map(str::to_owned);
        item.state = ItemState::Resolved;
        item.done_at = Some(self.now()?);
        self.event(&json!({"threadId":owner,"kind":"item","item":item}))?;
        Ok(Some(item))
    }

    pub(crate) fn question(&self, owner: &str, id: &str) -> Result<Item> {
        Ok(serde_json::from_value(rows(&self.conn,
            "SELECT body FROM items WHERE thread_id=?1 AND id=?2 AND json_extract(body,'$.kind')='question'",
            params![owner,id])?.pop().context("Question not found in this thread")?)?)
    }

    /// Resolves a question batch without answering it: no message reaches
    /// the agent and no turn starts. The asking turn's work ends as though
    /// it had not asked. Repeating it on a dismissed batch is a no-op.
    pub fn dismiss_question(&mut self, owner: &str, id: &str) -> Result<Item> {
        self.reconcile_needs()?;
        let mut item = self.question(owner, id)?;
        let request = item.request.as_mut().context("Question data is missing")?;
        if item.state == ItemState::Resolved {
            if request.dismissed {
                return Ok(item);
            }
            if let Some(reason) = &request.skip_reason {
                bail!("This question is no longer pending: {reason}");
            }
            bail!("These questions have already been answered");
        }
        request.dismissed = true;
        item.from = None;
        item.state = ItemState::Resolved;
        item.done_at = Some(self.now()?);
        self.event(&json!({"threadId":owner,"kind":"item","item":item}))?;
        self.reconcile_needs()?;
        Ok(item)
    }

    pub fn answer_question(
        &mut self,
        owner: &str,
        id: &str,
        answers: BTreeMap<String, Answer>,
    ) -> Result<(Item, Option<QueuedMessage>)> {
        self.answer_question_from(owner, id, answers, None)
    }

    pub fn answer_question_from(
        &mut self,
        owner: &str,
        id: &str,
        answers: BTreeMap<String, Answer>,
        from: Option<&str>,
    ) -> Result<(Item, Option<QueuedMessage>)> {
        self.answer_noted(owner, id, answers, None, from)
    }

    /// `answer_question_from`, with the user's `note` for the whole form
    /// when the question item was asked as one. A note on any other
    /// question is refused.
    pub fn answer_noted(
        &mut self,
        owner: &str,
        id: &str,
        answers: BTreeMap<String, Answer>,
        note: Option<String>,
        from: Option<&str>,
    ) -> Result<(Item, Option<QueuedMessage>)> {
        self.reconcile_needs()?;
        let note = note
            .map(|note| note.trim().to_owned())
            .filter(|note| !note.is_empty());
        if let Some(source) = from {
            if source == owner {
                bail!("A thread cannot answer its own questions");
            }
            self.thread(source)?;
        }
        let mut item = self.question(owner, id)?;
        let request = item.request.as_mut().context("Question data is missing")?;
        if request.questions.is_empty() {
            bail!("Question data is missing");
        }
        if answers.len() != request.questions.len()
            || request
                .questions
                .iter()
                .any(|question| !answers.contains_key(&question.id))
        {
            bail!("Answers must match every question ID exactly");
        }
        if note.is_some() && request.form.is_none() {
            bail!("Only a form takes a note; question {id} was not asked as one");
        }
        if item.state == ItemState::Resolved {
            if request.dismissed {
                bail!("These questions were dismissed without an answer");
            }
            if request.skip_reason.is_none()
                && item.from.as_deref() == from
                && request.form.as_ref().and_then(|form| form.note.as_ref()) == note.as_ref()
                && request
                    .questions
                    .iter()
                    .all(|question| question.answer.as_ref() == answers.get(&question.id))
            {
                return Ok((item, None));
            }
            if let Some(reason) = &request.skip_reason {
                bail!("This question is no longer pending: {reason}");
            }
            bail!("These questions have already been answered");
        }
        for question in &request.questions {
            let answer = &answers[&question.id];
            if answer.skipped {
                if !answer.selected.is_empty()
                    || !answer.text.trim().is_empty()
                    || !answer.attachments.is_empty()
                {
                    bail!(
                        "A skipped question cannot also have an answer: {}",
                        question.id
                    );
                }
                continue;
            }
            if answer.selected.is_empty()
                && answer.text.trim().is_empty()
                && answer.attachments.is_empty()
            {
                bail!(
                    "Choose an option or enter an answer for question {}",
                    question.id
                );
            }
            if !question.multiple && answer.selected.len() > 1 {
                bail!("Choose one option for question {}", question.id);
            }
            let mut selected = HashSet::new();
            for option in &answer.selected {
                if !question.options.contains(option) || !selected.insert(option) {
                    bail!(
                        "Answer contains an unknown or repeated choice for question {}",
                        question.id
                    );
                }
            }
        }
        for question in &mut request.questions {
            question.answer = answers.get(&question.id).cloned();
        }
        if let Some(form) = &mut request.form {
            form.note = note.clone();
        }
        // In the questions' order, the order the agent reads the answers in.
        let attachments: Vec<Attachment> = request
            .questions
            .iter()
            .flat_map(|question| {
                question
                    .answer
                    .iter()
                    .flat_map(|answer| &answer.attachments)
            })
            .cloned()
            .collect();
        let answer = Message::answer(id, request, from);
        let prompt = answer.body(self, id, &self.now()?)?;
        // An answer with pictures is recorded as builds before typed messages
        // recorded every answer: by its text, which names each picture's
        // path. A daemon rolled back before the thread reads it would rebuild
        // a typed answer without the pictures it does not know, and deliver an
        // answer that says nothing of them; from the text, its agent still
        // learns where each one is. Typed again once no build a daemon can be
        // rolled back to predates `link::ANSWER_ATTACHMENTS`. A form's note
        // is kept the same way, until none predates `link::ANSWER_NOTE`.
        let typed = (attachments.is_empty() && note.is_none()).then_some(answer);
        item.from = from.map(str::to_owned);
        item.state = ItemState::Resolved;
        item.done_at = Some(self.now()?);
        let message = QueuedMessage {
            id: format!("answer-{id}"),
            thread_id: owner.to_owned(),
            prompt,
            skills: Vec::new(),
            attachments,
            state: QueueState::Queued,
            answer_to: Some(id.to_owned()),
            message: typed,
            from: from.map(str::to_owned),
            interrupted_at: None,
            scheduled: false,
            steer: false,
            joins: false,
        };
        self.event(&json!({"threadId":owner,"kind":"item","item":item,"answer":message}))?;
        self.reconcile_needs()?;
        Ok((item, Some(message)))
    }

    pub fn has_pending_answers(&self, owner: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM queued_messages WHERE thread_id=?1 AND json_extract(body,'$.answerTo') IS NOT NULL)",
            [owner],
            |row| row.get(0),
        )?)
    }

    /// Recorded answers the thread has not read yet. They are stored with the
    /// queue's rows, so an earlier build reads them after a rollback or a move,
    /// but they are never queued requests: `Store::queued` leaves them out.
    pub fn pending_answers(&self, owner: &str) -> Result<Vec<QueuedMessage>> {
        rows(
            &self.conn,
            "SELECT body FROM queued_messages WHERE thread_id=?1 AND json_extract(body,'$.answerTo') IS NOT NULL ORDER BY rowid",
            [owner],
        )?
        .into_iter()
        .map(|value| Ok(serde_json::from_value(value)?))
        .collect()
    }

    /// The paths of the pictures in `owner`'s unread answers that `images`
    /// does not hold yet.
    pub fn answer_pictures(&self, owner: &str, images: &AnswerImages) -> Result<Vec<Attachment>> {
        Ok(self
            .pending_answers(owner)?
            .into_iter()
            .flat_map(|answer| answer.attachments)
            .filter(|attachment| !images.contains_key(&attachment.path))
            .collect())
    }

    /// Hands every recorded answer to the thread's next model call, in the
    /// order the user submitted them. Each becomes a user model item and a
    /// transcript reply, and the active request's input, in the transaction
    /// that removes it, so an answer reaches the model exactly once, across
    /// restarts. Returns the transcript items, with their sequence, and the
    /// model items. An answer's pictures follow its text, each after the
    /// path it is saved at, as a message's attachments do; `images` holds
    /// them, read before the store was locked (`answer_pictures`).
    pub fn take_answers(
        &mut self,
        owner: &str,
        images: &AnswerImages,
    ) -> Result<(Vec<Value>, Vec<river_pilot_harness::Item>)> {
        self.writable(owner)?;
        let answers = self.pending_answers(owner)?;
        if answers.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let at = self.now()?;
        let answers = answers
            .into_iter()
            .map(|answer| {
                let message = self.message_of(&answer)?;
                let prompt = crate::message::queued_prompt(self, &answer)?;
                Ok((answer, message, prompt))
            })
            .collect::<Result<Vec<_>>>()?;
        let tx = self.conn.transaction()?;
        let mut transcript = Vec::new();
        let mut model = Vec::new();
        for (answer, message, prompt) in answers {
            let mut content = vec![river_pilot_harness::item::Content::input_text(prompt)];
            for attachment in &answer.attachments {
                // The path ties the picture to the answer that names it, and
                // outlives the pixels when compaction drops them.
                content.push(river_pilot_harness::item::Content::input_text(format!(
                    "Attached image: {}",
                    attachment.path
                )));
                if let Some(Some(image_url)) = images.get(&attachment.path) {
                    content.push(river_pilot_harness::item::Content::InputImage {
                        image_url: image_url.clone(),
                    });
                }
            }
            let mut item = river_pilot_harness::Item::user(content);
            if let river_pilot_harness::Item::Message(model_message) = &mut item {
                model_message.id = Some(answer.id.clone());
            }
            tx.execute(
                "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
                params![
                    at,
                    owner,
                    json!({"threadId":owner,"kind":"modelItem","item":item}).to_string()
                ],
            )?;
            let mut reply = crate::action::user_item(
                &QueuedMessage {
                    message: Some(message.clone()),
                    ..answer.clone()
                },
                at.clone(),
            );
            reply.request = message.answered_request();
            reply.awaits_read = true;
            let mut reply = json!(reply);
            tx.execute(
                "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
                params![
                    at,
                    owner,
                    json!({"threadId":owner,"kind":"item","item":reply}).to_string()
                ],
            )?;
            let seq = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO items VALUES(?1,?2,?3,?4) ON CONFLICT(thread_id,id) DO UPDATE SET body=excluded.body,seq=excluded.seq",
                params![owner, answer.id, reply.to_string(), seq],
            )?;
            tx.execute(
                "DELETE FROM queued_messages WHERE thread_id=?1 AND id=?2",
                params![owner, answer.id],
            )?;
            tx.execute(
                "UPDATE requests SET body=json_remove(json_set(body,'$.inputId',?2),'$.notificationId','$.completionReplyId') WHERE id=(SELECT json_extract(body,'$.requestId') FROM threads WHERE id=?1) AND thread_id=?1",
                params![owner, answer.id],
            )?;
            reply["seq"] = json!(seq);
            transcript.push(reply);
            model.push(item);
        }
        tx.commit()?;
        Ok((transcript, model))
    }
}

/// The one decision a form posts: its card, with every question on it.
fn form_need(owner: &str, form: FormInput, questions: Vec<QuestionInput>) -> Result<DeclaredNeed> {
    if let Some(question) = questions.iter().find(|question| {
        question.blocked_on.is_some()
            || question.context.is_some()
            || question.priority.is_some()
            || question.about.is_some()
    }) {
        bail!(
            "A form takes blocked_on, context, priority and about once, on form, not on its questions: {:?}",
            question.question
        );
    }
    Ok(DeclaredNeed {
        kind: DeclaredKind::Decision,
        url: format!("thread:{}", form.about.as_deref().unwrap_or(owner)),
        title: form.title,
        blocked_on: Some(
            form.blocked_on
                .unwrap_or_else(|| "Answer these questions.".to_owned()),
        ),
        // A form asks its questions, never a single one. The card's identity
        // is its link and title, so the same form asked again replaces it.
        question: None,
        options: Vec::new(),
        multiple: false,
        context: form.context,
        recommendation: None,
        recommendations: Vec::new(),
        priority: form.priority,
        body: None,
        due: None,
        memory: None,
        questions: questions
            .into_iter()
            .map(|question| FormQuestion {
                recommendations: crate::needs_human::merge_recommendations(
                    question.recommendation,
                    question.recommendations,
                ),
                question: question.question,
                options: question.options,
                multiple: question.multiple,
            })
            .collect(),
    })
}
