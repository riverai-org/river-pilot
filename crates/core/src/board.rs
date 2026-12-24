use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    needs_human::{DeclaredKind, DeclaredNeed, RecommendationInput, ResolveNeed},
    store::{Store, rows},
};

/// One `board` call: `op` picks what it does, the other fields fill or change an item.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Board {
    pub op: Op,
    /// update: the item's ID. resolve: its ID or exact title.
    #[serde(default)]
    pub item: Option<String>,
    #[serde(default)]
    pub kind: Option<Kind>,
    #[serde(default)]
    pub title: Option<String>,
    /// merge: the GitHub pull request URL. decision: optional; thread:<id>, the thread the item
    /// is about, whose warp and name head the card, or a GitHub pull request URL.
    #[serde(default)]
    pub url: Option<String>,
    /// decision: the question the user answers inline.
    #[serde(default)]
    pub question: Option<String>,
    /// decision: one sentence naming what the user must do or provide.
    #[serde(default)]
    pub blocked_on: Option<String>,
    /// decision: two or three plain sentences the user can decide from without opening the thread: the
    /// situation, the problem, and the fix you propose. Show what the decision turns on here, as
    /// a Markdown image or a link, instead of saying where in the thread it is.
    #[serde(default)]
    pub context: Option<String>,
    /// decision: the choice you would make (or choices when multiple=true); with options, from
    /// them. update: "" or [] clears it.
    #[serde(default)]
    pub recommendation: Option<RecommendationInput>,
    /// decision: choices you would make when multiple=true; with options, from them. update: []
    /// clears them.
    #[serde(default)]
    pub recommendations: Option<Vec<String>>,
    /// decision: its priority, p0 (work is stopped) to p3 (can wait indefinitely).
    #[serde(default)]
    pub priority: Option<crate::needs_human::DecisionPriority>,
    /// decision: choices the user can pick.
    #[serde(default)]
    pub options: Option<Vec<String>>,
    /// decision: whether several choices may be picked.
    #[serde(default)]
    pub multiple: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Add,
    Update,
    Resolve,
    List,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Merge,
    Decision,
}

impl From<Kind> for DeclaredKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Merge => DeclaredKind::PrApproval,
            Kind::Decision => DeclaredKind::Decision,
        }
    }
}

impl Board {
    /// `previous` with every field this call names replaced.
    fn applied_to(self, previous: DeclaredNeed) -> DeclaredNeed {
        let kind = self.kind.map_or(previous.kind, DeclaredKind::from);
        let (recommendation, recommendations) = resolve_recommendations(
            self.recommendation,
            self.recommendations,
            previous.recommendation,
            previous.recommendations,
        );
        DeclaredNeed {
            kind,
            url: self.url.unwrap_or(previous.url),
            title: self.title.unwrap_or(previous.title),
            question: self.question.or(previous.question),
            blocked_on: self.blocked_on.or(previous.blocked_on),
            context: self.context.or(previous.context),
            recommendation,
            recommendations,
            priority: self.priority.or(previous.priority),
            options: self.options.unwrap_or(previous.options),
            multiple: self.multiple.unwrap_or(previous.multiple),
            body: previous.body,
            due: previous.due,
            memory: previous.memory,
            // A form's questions stay with it while it is a decision.
            questions: if kind == DeclaredKind::Decision {
                previous.questions
            } else {
                Vec::new()
            },
        }
    }
}

/// Replaces recommendations when this call names either field, clearing both on `""` or `[]`,
/// else keeps `previous`.
fn resolve_recommendations(
    given_one: Option<RecommendationInput>,
    given_many: Option<Vec<String>>,
    prev_one: Option<String>,
    prev_many: Vec<String>,
) -> (Option<String>, Vec<String>) {
    if given_one.is_none() && given_many.is_none() {
        return (prev_one, prev_many);
    }
    let first = match given_one {
        Some(RecommendationInput::One(value)) if value.is_empty() => Vec::new(),
        Some(RecommendationInput::One(value)) => vec![value],
        Some(RecommendationInput::Many(values)) => values,
        None => Vec::new(),
    };
    let merged = crate::needs_human::dedup_recommendations(
        first.into_iter().chain(given_many.unwrap_or_default()),
    );
    (merged.first().cloned(), merged)
}

impl Store {
    /// Runs one `board` call for `thread`. Items are `human_decisions` rows
    /// declared without a message, as `notify_user` needs and `resolve_need`
    /// keep them.
    pub fn board(&mut self, thread: &str, input: Board) -> Result<Value> {
        match input.op {
            Op::Add => {
                let kind = input
                    .kind
                    .context("board add needs kind: merge or decision")?;
                let blank: DeclaredNeed =
                    serde_json::from_value(json!({"kind": DeclaredKind::from(kind), "title": ""}))?;
                let mut need = input.applied_to(blank);
                if need.kind == DeclaredKind::Decision && need.url.is_empty() {
                    need.url = format!("thread:{thread}");
                }
                let declared = self.declare_needs(thread, None, &[need])?;
                Ok(json!({"item": declared[0], "status": "added"}))
            }
            Op::Update => {
                let id = input
                    .item
                    .clone()
                    .context("board update needs item: the ID add returned")?;
                let stored = rows(
                    &self.conn,
                    "SELECT body FROM human_decisions WHERE thread_id=?1 AND id=?2 AND json_extract(body,'$.resolved') IS NOT 1",
                    rusqlite::params![thread, id],
                )?
                .pop()
                .with_context(|| format!("This thread has no open board item {id:?}"))?;
                let mut previous: DeclaredNeed =
                    serde_json::from_value(stored["declaration"].clone()).with_context(|| {
                        format!("Board item {id:?} has no declaration to update")
                    })?;
                // A memory proposal's association, as the store reads it —
                // from the field, or from the footer a build without the
                // field left as the only one — so an edit that replaces the
                // body keeps the card its memory's.
                if previous.memory.is_none() {
                    previous.memory = self.memory_of_need(&id)?;
                }
                let need = input.applied_to(previous);
                let blocking = match stored["questionId"].as_str() {
                    Some(question) => self
                        .question(thread, question)?
                        .request
                        .is_some_and(|request| request.blocking != Some(false)),
                    None => false,
                };
                let declared = self.declare(thread, None, &[need], blocking)?;
                let replaced = declared[0]["id"] != id.as_str();
                if replaced {
                    self.resolve_need_id(&id, "replaced")?;
                }
                Ok(
                    json!({"item": declared[0], "replaced": replaced.then_some(id), "status": "updated"}),
                )
            }
            Op::Resolve => self.resolve_need(
                thread,
                ResolveNeed {
                    need: input
                        .item
                        .context("board resolve needs item: an ID or exact title")?,
                },
            ),
            Op::List => {
                self.reconcile_needs()?;
                // A card the user marked done, reopened by a build from
                // before Done, is done again here before the thread reads.
                self.reconcile_completed_needs()?;
                let items = rows(
                    &self.conn,
                    "SELECT json_object('id',id,'kind',CASE WHEN json_extract(body,'$.declaredAction') IS 1 THEN 'action' ELSE coalesce(json_extract(body,'$.declaredKind'),'decision') END,'title',json_extract(body,'$.title'),'url',json_extract(body,'$.url'),'body',json_extract(body,'$.declaration.body'),'due',json_extract(body,'$.declaration.due'),'question',json_extract(body,'$.declaration.question'),'blockedOn',json_extract(body,'$.blockedOn'),'since',json_extract(body,'$.since')) FROM human_decisions WHERE thread_id=?1 AND json_extract(body,'$.resolved') IS NOT 1 ORDER BY rowid",
                    [thread],
                )?;
                Ok(json!({ "items": items }))
            }
        }
    }
}
