use std::{
    collections::{HashMap, HashSet},
    hash::{Hash, Hasher},
    sync::{LazyLock, atomic::Ordering},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    app::Core,
    model::{Item, Placement, Thread},
    questions::{AskQuestion, FormInput, QuestionInput},
    store::{Store, rows, writable},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NeedKind {
    PrApproval,
    PrFailed,
    PrBlocked,
    PrPending,
    Question,
    Approval,
    Decision,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NeedsHuman {
    pub id: String,
    pub kind: NeedKind,
    pub title: String,
    pub url: String,
    pub thread_id: String,
    pub thread_title: String,
    pub since: String,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_kind: Option<DeclaredKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_on: Option<String>,
    /// A decision's situation, problem, and proposed fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// The choice the declaring thread would make (first entry when several are recommended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// Choices the declaring thread would make.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommendations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<DecisionPriority>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy: bool,
    /// The declaring thread is retired; answering restores it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<Value>,
    /// An action's steps, as Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// When an action is due, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    /// The memory a proposal card is about: it settles with the memory,
    /// in the Memory tab, not with Done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
}

/// One or more recommended choices accepted on decision tool inputs.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(untagged)]
pub enum RecommendationInput {
    One(String),
    Many(Vec<String>),
}

/// Deduplicates non-blank recommendations in order, comparing their displayed
/// text (without citation markers). Blank entries are dropped so empty strings
/// clear recommendations and older declarations with `""` remain valid.
pub(crate) fn dedup_recommendations(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let key = crate::hosted_search::stripped(&item);
        if key.trim().is_empty() {
            continue;
        }
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

/// Merges `recommendation` (string or list) and `recommendations` (list) in
/// order, deduplicating by displayed text.
pub(crate) fn merge_recommendations(
    recommendation: Option<RecommendationInput>,
    recommendations: Vec<String>,
) -> Vec<String> {
    let first = match recommendation {
        Some(RecommendationInput::One(one)) => vec![one],
        Some(RecommendationInput::Many(many)) => many,
        None => Vec::new(),
    };
    dedup_recommendations(first.into_iter().chain(recommendations))
}

/// Deduplicated `recommendations`, each matching one of `options` once
/// citation markers are stripped canonicalized to that option's exact
/// string, so older builds validating `options.contains(recommendation)`
/// accept persisted declarations after rollback.
fn canonical_recommendations(
    options: &[String],
    recommendations: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let shown = crate::hosted_search::stripped;
    dedup_recommendations(recommendations.into_iter().map(|recommendation| {
        if options.is_empty() || options.contains(&recommendation) {
            return recommendation;
        }
        let key = shown(&recommendation);
        options
            .iter()
            .find(|option| shown(option) == key)
            .cloned()
            .unwrap_or(recommendation)
    }))
}

#[derive(Deserialize, JsonSchema)]
struct DeclaredNeedInput {
    kind: DeclaredKind,
    /// A GitHub pull request URL or `thread:<id>`. `thread:<id>` names the
    /// thread the item is about: Needs you heads the card with that thread's
    /// warp and name.
    #[serde(default)]
    url: String,
    title: String,
    /// An action card's steps, as Markdown.
    #[serde(default)]
    #[schemars(skip)]
    body: Option<String>,
    /// When an action card is due, RFC 3339.
    #[serde(default)]
    #[schemars(skip)]
    due: Option<String>,
    /// The memory note this item is about, when it is one's proposal
    /// (`crate::memory`): the association that settles it, whatever the
    /// title becomes.
    #[serde(default)]
    memory: Option<String>,
    /// Required for a decision: the question the user can answer inline.
    #[serde(default)]
    question: Option<String>,
    /// Required for a decision: one sentence naming what the user must do or provide.
    #[serde(default)]
    blocked_on: Option<String>,
    /// For a decision, always: two or three plain sentences the user can decide from
    /// without opening the thread: the situation, the problem, and the fix
    /// you propose. Show what the decision turns on here, as a Markdown
    /// image or a link, instead of saying where in the thread it is.
    /// Optional only so callers from before it keep working.
    #[serde(default)]
    context: Option<String>,
    /// For a decision: the choice you would make (or choices when multiple=true). With options, from them.
    #[serde(default)]
    recommendation: Option<RecommendationInput>,
    /// For a decision with multiple=true: the choices you would make. With options, from them.
    #[serde(default)]
    recommendations: Vec<String>,
    /// For a decision: its priority, p0 (work is stopped) to p3 (can wait indefinitely).
    #[serde(default)]
    priority: Option<DecisionPriority>,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    multiple: bool,
    /// A form's questions (`ask_question` with `form`).
    #[serde(default)]
    #[schemars(skip)]
    questions: Vec<FormQuestion>,
}

/// One question of a form, as its declaration keeps it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct FormQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiple: bool,
    /// The choices the asking thread would make.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommendations: Vec<String>,
}

impl From<DeclaredNeedInput> for DeclaredNeed {
    fn from(input: DeclaredNeedInput) -> Self {
        let (recommendation, recommendations) = match (input.recommendation, input.recommendations)
        {
            (Some(RecommendationInput::One(one)), many) if many.is_empty() => {
                if crate::hosted_search::stripped(&one).trim().is_empty() {
                    (None, Vec::new())
                } else {
                    (Some(one), Vec::new())
                }
            }
            (one, many) => {
                let merged = merge_recommendations(one, many);
                (merged.first().cloned(), merged)
            }
        };
        Self {
            kind: input.kind,
            url: input.url,
            title: input.title,
            body: input.body,
            due: input.due,
            memory: input.memory,
            question: input.question,
            blocked_on: input.blocked_on,
            context: input.context,
            recommendation,
            recommendations,
            priority: input.priority,
            options: input.options,
            multiple: input.multiple,
            questions: input.questions,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(from = "DeclaredNeedInput")]
pub struct DeclaredNeed {
    pub kind: DeclaredKind,
    /// A GitHub pull request URL or `thread:<id>`. `thread:<id>` names the
    /// thread the item is about: Needs you heads the card with that thread's
    /// warp and name.
    #[serde(default)]
    pub url: String,
    pub title: String,
    /// An action card's steps, as Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub body: Option<String>,
    /// When an action card is due, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub due: Option<String>,
    /// The memory note this item is about, when it is one's proposal
    /// (`crate::memory`): the association that settles it, whatever the
    /// title becomes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// Required for a decision: the question the user can answer inline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// Required for a decision: one sentence naming what the user must do or provide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_on: Option<String>,
    /// For a decision, always: two or three plain sentences the user can decide from
    /// without opening the thread: the situation, the problem, and the fix
    /// you propose. Show what the decision turns on here, as a Markdown
    /// image or a link, instead of saying where in the thread it is.
    /// Optional only so callers from before it keep working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// For a decision: the choice you would make (or choices when multiple=true). With options, from them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// For a decision with multiple=true: the choices you would make. With options, from them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommendations: Vec<String>,
    /// For a decision: its priority, p0 (work is stopped) to p3 (can wait indefinitely).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<DecisionPriority>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiple: bool,
    /// A form's questions, every one on this card and answered together;
    /// empty for a decision that asks only `question`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(skip)]
    pub questions: Vec<FormQuestion>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveNeed {
    /// The ID or exact title of a need declared by this thread.
    pub need: String,
}

/// A decision's priority, as an issue tracker ranks them.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DecisionPriority {
    /// Work is stopped, or harm grows, until the user answers.
    P0,
    /// It matters soon: answer it before the rest.
    P1,
    /// The ordinary decision.
    P2,
    /// It can wait indefinitely.
    P3,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeclaredKind {
    // Read from `form` too: how a form's stored declaration names its kind
    // (`FORM_KIND`).
    #[serde(alias = "form")]
    Decision,
    PrApproval,
    /// A card with steps and a Done button. No tool posts one; a memory
    /// proposal is one.
    #[schemars(skip)]
    Action,
}

/// Refuses a need a thread may not declare: an action card. What only the
/// user can do is asked as a decision, so it is answered where every other
/// question is.
pub fn ensure_declarable(need: &DeclaredNeed) -> Result<()> {
    ensure!(
        need.kind != DeclaredKind::Action,
        "Needs you takes kind=decision or kind=pr_approval, not kind=action. For something only the user can do, post a decision: a question the user answers once it is done, with the steps in its context."
    );
    Ok(())
}

/// A short digest of an action's declaration, its version on the board.
fn declaration_version(need: &DeclaredNeed) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(serde_json::to_string(need).unwrap_or_default().as_bytes());
    hex::encode(digest)[..16].to_owned()
}

/// The kind a form's stored declaration names: a build from before forms
/// knows no such kind, so it cannot read the declaration to declare it again
/// (a `board` update), whatever the update gives, and the form stays whole.
/// This build reads it as a decision (`DeclaredKind::Decision`). The row's
/// `declaredKind` stays `decision`, which every build lists and answers.
const FORM_KIND: &str = "form";

/// The resolution recorded when the user marks an action done.
pub const USER_COMPLETED: &str = "done by the user";

/// The resolution of a proposal card its memory's decision withdrew.
const PROPOSAL_SETTLED: &str = "memory proposal settled";

/// The memory a resolved card was about, as an indexed expression.
const PROPOSAL_OF: &str = "json_extract(body,'$.proposalOf')";

/// A memory proposal card's footer naming its memory, for a build from
/// before the declaration's `memory` field, which keeps the body through a
/// board update: a reserved, language-independent comment no renderer
/// shows and no prose contains, recognized only whole, with a canonical id.
pub fn memory_card_footer(memory: &str) -> String {
    format!("<!-- river-pilot-memory-proposal:{memory} -->")
}

/// The memory a proposal card is about, as SQL over `body`: the
/// declaration's `memory` field, or — written by a build without that field
/// — the id in the reserved footer that ends the body of an action card
/// with a `thread:` link (trailing whitespace aside), read from the end,
/// where it is validated. Only
/// that card shape, only a well-formed footer: an action's own https link,
/// or a body someone wrote, is never read for one.
const MEMORY_OF_CARD: &str = "COALESCE(json_extract(body,'$.declaration.memory'), CASE WHEN json_extract(body,'$.declaration.kind')='action' AND json_extract(body,'$.declaration.url') LIKE 'thread:%' AND rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' ') GLOB '*<!-- river-pilot-memory-proposal:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f] -->' THEN substr(rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' '), -40, 36) END)";
/// The same, for `human_decisions d`.
const MEMORY_OF_CARD_D: &str = "COALESCE(json_extract(d.body,'$.declaration.memory'), CASE WHEN json_extract(d.body,'$.declaration.kind')='action' AND json_extract(d.body,'$.declaration.url') LIKE 'thread:%' AND rtrim(json_extract(d.body,'$.declaration.body'),char(9)||char(10)||char(13)||' ') GLOB '*<!-- river-pilot-memory-proposal:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f] -->' THEN substr(rtrim(json_extract(d.body,'$.declaration.body'),char(9)||char(10)||char(13)||' '), -40, 36) END)";

impl DeclaredNeed {
    /// All distinct recommendations declared on this need, preserving order.
    /// When `options` is non-empty, a recommendation that matches an option
    /// after stripping citation markers is canonicalized to that option's exact
    /// string so older builds validating `options.contains(recommendation)`
    /// accept persisted declarations after rollback.
    pub fn resolved_recommendations(&self) -> Vec<String> {
        canonical_recommendations(
            &self.options,
            self.recommendation
                .iter()
                .chain(&self.recommendations)
                .cloned(),
        )
    }

    pub fn validate(&self) -> Result<()> {
        // Judged as shown: the window leaves citation markers out.
        let shown = crate::hosted_search::stripped;
        ensure!(
            !shown(&self.title).trim().is_empty(),
            "Needs-you title must not be empty"
        );
        ensure!(
            self.questions.is_empty() || self.kind == DeclaredKind::Decision,
            "Only a decision asks a form's questions"
        );
        if self.kind == DeclaredKind::Action {
            ensure!(
                self.url.is_empty()
                    || self.url.starts_with("thread:")
                    || self.url.starts_with("https://"),
                "An action's URL must be a thread:<id> link or an https:// link"
            );
            if let Some(due) = &self.due {
                DateTime::parse_from_rfc3339(due)
                    .with_context(|| format!("An action's due time must be RFC 3339: {due:?}"))?;
            }
            return Ok(());
        }
        ensure!(
            self.url.starts_with("thread:") || crate::pr::parse_url(&self.url).is_ok(),
            "Needs-you URL must be a thread:<id> link or a full GitHub pull request URL"
        );
        if matches!(self.kind, DeclaredKind::PrApproval) {
            crate::pr::parse_url(&self.url)?;
        } else {
            ensure!(
                self.blocked_on
                    .as_ref()
                    .is_some_and(|value| !shown(value).trim().is_empty()),
                "A decision requires blocked_on: what must the user do or provide?"
            );
            if !self.questions.is_empty() {
                ensure!(
                    self.options.is_empty()
                        && !self.multiple
                        && self.resolved_recommendations().is_empty(),
                    "A form's choices and recommendations go on its questions, not on the form"
                );
                ensure!(
                    self.question.is_none(),
                    "A form asks its questions; give it no single question"
                );
            }
            for question in self.question_inputs()? {
                let recommendations = question.recommendations.clone();
                ensure!(
                    question.multiple || recommendations.len() <= 1,
                    "A decision's multiple recommendations require multiple=true"
                );
                if !question.options.is_empty() {
                    for recommendation in &recommendations {
                        ensure!(
                            question.options.contains(recommendation),
                            "A decision's recommendation must be one of its options"
                        );
                    }
                }
                question.validate()?;
            }
        }
        Ok(())
    }

    /// The questions the decision's card asks: its form's, else its one
    /// `question`.
    fn question_inputs(&self) -> Result<Vec<QuestionInput>> {
        if self.questions.is_empty() {
            return Ok(vec![self.question_input()?]);
        }
        Ok(self
            .questions
            .iter()
            .map(|question| {
                let recommendations = canonical_recommendations(
                    &question.options,
                    question.recommendations.iter().cloned(),
                );
                QuestionInput {
                    question: question.question.clone(),
                    options: question.options.clone(),
                    multiple: question.multiple,
                    blocked_on: None,
                    about: None,
                    context: None,
                    recommendation: recommendations
                        .first()
                        .cloned()
                        .map(RecommendationInput::One),
                    recommendations,
                    priority: None,
                }
            })
            .collect())
    }

    /// The item a decision's card answers: its questions, as a form when
    /// it has one.
    fn ask_input(&self) -> Result<AskQuestion> {
        Ok(AskQuestion {
            questions: self.question_inputs()?,
            form: (!self.questions.is_empty()).then(|| FormInput {
                title: self.title.clone(),
                blocked_on: None,
                context: None,
                priority: None,
                about: None,
            }),
        })
    }

    fn question_input(&self) -> Result<QuestionInput> {
        let recommendations = self.resolved_recommendations();
        Ok(QuestionInput {
            question: self
                .question
                .clone()
                .context("A decision requires a question the user can answer")?,
            options: self.options.clone(),
            multiple: self.multiple,
            blocked_on: self.blocked_on.clone(),
            about: None,
            context: self.context.clone(),
            recommendation: recommendations
                .first()
                .cloned()
                .map(RecommendationInput::One),
            recommendations,
            priority: None,
        })
    }
}

/// Spans several background PR refresh cycles, so one late cycle does not hide a ready PR.
const OBSERVATION_LIFETIME: TimeDelta = TimeDelta::minutes(10);

/// How long after its last read the background refresh reads a PR again.
pub(crate) const REFRESH_INTERVAL: TimeDelta = TimeDelta::seconds(60);

/// GitHub reports `mergeable: UNKNOWN` until a read asks it to compute
/// mergeability, and answers a later read; so a PR still UNKNOWN is read
/// again this soon, for `UNKNOWN_RETRY_WINDOW` after its first UNKNOWN read.
pub(crate) const UNKNOWN_RETRY: TimeDelta = TimeDelta::seconds(10);
pub(crate) const UNKNOWN_RETRY_WINDOW: TimeDelta = TimeDelta::seconds(60);

/// Sets `unknownSince` on a PR GitHub reports open with UNKNOWN
/// mergeability: when its current run of UNKNOWN reads began, carried from
/// `previous`, the PR's last observation.
pub(crate) fn mark_unknown_since(pr: &mut Value, previous: Option<&Value>, now: &str) {
    let since = (pr["state"] == "OPEN" && pr["mergeable"] == "UNKNOWN").then(|| {
        previous
            .filter(|previous| previous["mergeable"] == "UNKNOWN")
            .and_then(|previous| previous["unknownSince"].as_str())
            .unwrap_or(now)
            .to_owned()
    });
    if let Some(object) = pr.as_object_mut() {
        match since {
            Some(since) => object.insert("unknownSince".to_owned(), json!(since)),
            None => object.remove("unknownSince"),
        };
    }
}

/// How long after its last read the background refresh reads `pr` again.
pub(crate) fn refresh_interval(pr: &Value) -> TimeDelta {
    let computing = pr["unknownSince"]
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .is_some_and(|since| Utc::now().signed_duration_since(since) < UNKNOWN_RETRY_WINDOW);
    if pr["state"] == "OPEN" && pr["mergeable"] == "UNKNOWN" && computing {
        UNKNOWN_RETRY
    } else {
        REFRESH_INTERVAL
    }
}

/// In-memory poll cadence and freshness for PR-linked `human_decisions` rows,
/// so no-op polls do not rewrite `lastCheckedAt` into the replicated
/// `human_decisions` table and its change `log`.
#[derive(Clone, Debug)]
struct DecisionPrPoll {
    /// When this daemon last claimed or observed this decision PR.
    checked_at: DateTime<Utc>,
    /// The `GROUP BY prUrl` `$.lastCheckedAt` value persisted in SQLite when
    /// `checked_at` was recorded. If the DB value changes out-of-band, the DB
    /// timestamp takes precedence.
    db_checked_at: Option<String>,
    /// Per unresolved decision ID, the last successful fetched observation time
    /// and the persisted `$.pr.lastCheckedAt` string it corresponds to.
    observed: HashMap<String, (DateTime<Utc>, Option<String>)>,
}

static DECISION_PR_POLLS: LazyLock<parking_lot::Mutex<HashMap<(String, String), DecisionPrPoll>>> =
    LazyLock::new(Default::default);

fn parse_utc(at: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(at)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn effective_decision_checked_at(
    host: &str,
    url: &str,
    db_checked_at: Option<&str>,
) -> Option<DateTime<Utc>> {
    let db_dt = db_checked_at.and_then(parse_utc);
    let polls = DECISION_PR_POLLS.lock();
    match polls.get(&(host.to_owned(), url.to_owned())) {
        Some(entry) if entry.db_checked_at.as_deref() == db_checked_at => {
            Some(db_dt.map_or(entry.checked_at, |db| db.max(entry.checked_at)))
        }
        _ => db_dt,
    }
}

fn decision_pr_observed_at(
    host: &str,
    url: &str,
    need_id: &str,
    db_pr_checked_at: Option<&str>,
) -> Option<DateTime<Utc>> {
    let polls = DECISION_PR_POLLS.lock();
    let entry = polls.get(&(host.to_owned(), url.to_owned()))?;
    let (observed_at, stored_db) = entry.observed.get(need_id)?;
    (stored_db.as_deref() == db_pr_checked_at).then_some(*observed_at)
}

#[cfg(test)]
pub(crate) fn clear_poll_cache_for_host(host: &str) {
    DECISION_PR_POLLS.lock().retain(|(h, _), _| h != host);
}

pub(crate) fn pr_kind(pr: &Value) -> Option<(NeedKind, &'static str)> {
    pr_kind_at(pr, None)
}

fn pr_kind_at(pr: &Value, observed_at: Option<DateTime<Utc>>) -> Option<(NeedKind, &'static str)> {
    if pr["state"] != "OPEN" || pr["isDraft"] == true || pr["mergeQueue"]["state"] == "queued" {
        return None;
    }
    if pr["checks"] == "failed" {
        return Some((NeedKind::PrFailed, "fix checks"));
    }
    let last_checked = pr["lastCheckedAt"].as_str().and_then(parse_utc);
    let freshest = match (last_checked, observed_at) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    if !pr["error"].is_null()
        || freshest.is_none_or(|at| Utc::now().signed_duration_since(at) > OBSERVATION_LIFETIME)
        || pr["checks"] != "passed"
        || pr["checkDetails"].as_array().is_some_and(|checks| {
            let required = checks.iter().any(|check| check["required"] == true);
            checks
                .iter()
                .filter(|check| !required || check["required"] == true)
                .any(|check| matches!(check["state"].as_str(), Some("failed" | "pending")))
        })
        || pr["mergeable"] != "MERGEABLE"
        || (pr["reviewDecision"] == "APPROVED" && pr["mergeStateStatus"] == "BLOCKED")
        || pr["reviewDecision"] == "CHANGES_REQUESTED"
        || pr["unresolvedReviews"].as_u64().unwrap_or(0) > 0
        || matches!(pr["mergeStateStatus"].as_str(), Some("DIRTY" | "DRAFT"))
        || (pr["mergeStateStatus"] == "BEHIND" && pr["mergeQueueEnabled"] != true)
    {
        return None;
    }
    let merge = pr["reviewDecision"] == "APPROVED"
        || (pr["reviewDecision"].as_str().unwrap_or_default().is_empty()
            && matches!(
                pr["mergeStateStatus"].as_str(),
                Some("CLEAN" | "UNSTABLE" | "HAS_HOOKS" | "BEHIND")
            ));
    if merge && pr["autoMerge"].is_object() {
        return None;
    }
    Some((
        NeedKind::PrApproval,
        if merge { "merge" } else { "approve" },
    ))
}

/// The chip a declared PR item shows: what the PR's GitHub state asks for.
/// A label only; it never hides the item.
#[cfg(test)]
pub(crate) fn pr_label(pr: Option<&Value>) -> &'static str {
    pr_label_at(pr, None)
}

fn pr_label_at(pr: Option<&Value>, observed_at: Option<DateTime<Utc>>) -> &'static str {
    let Some(pr) = pr else { return "pending" };
    match pr["state"].as_str() {
        Some("MERGED") => return "merged",
        Some("CLOSED") => return "closed",
        _ => {}
    }
    if pr["isDraft"] == true {
        return "draft";
    }
    if pr["mergeQueue"]["state"] == "queued" {
        return "queued";
    }
    match pr_kind_at(pr, observed_at) {
        Some((NeedKind::PrApproval, action)) => return action,
        Some((NeedKind::PrFailed, _)) => return "checks failed",
        Some((NeedKind::PrBlocked, _)) => return "changes requested",
        Some((NeedKind::PrPending, _)) => return "pending",
        _ => {}
    }
    if pr["mergeable"] == "CONFLICTING" || pr["mergeStateStatus"] == "DIRTY" {
        "conflict"
    } else if pr["reviewDecision"] == "CHANGES_REQUESTED"
        || pr["unresolvedReviews"].as_u64().unwrap_or(0) > 0
    {
        "changes requested"
    } else if pr["autoMerge"].is_object() {
        "armed"
    } else if pr["mergeStateStatus"] == "BEHIND" && pr["mergeQueueEnabled"] != true {
        "behind"
    } else if pr["checks"] == "passed" && pr["mergeStateStatus"] == "BLOCKED" {
        "blocked"
    } else {
        "pending"
    }
}

pub(crate) fn pr_url(url: &str) -> Option<String> {
    let repo = crate::pr::parse_url(url).ok()?;
    Some(format!(
        "https://github.com/{}/{}/pull/{}",
        repo.owner.to_lowercase(),
        repo.name.to_lowercase(),
        repo.number
    ))
}

impl NeedsHuman {
    fn dismissal_key(&self) -> (String, String, String) {
        let kind = if self.declared_kind == Some(DeclaredKind::PrApproval) {
            "decision".to_owned()
        } else {
            json!(self.kind).as_str().unwrap().to_owned()
        };
        (kind, self.id.clone(), self.version.clone())
    }
}

/// Maximum number of recent resolved needs included in `state` and `read_thread` payloads.
pub(crate) const RESOLVED_NEEDS_LIMIT: usize = 50;

/// Compact representation of a resolved need for `state` (`resolvedNeeds`) and
/// `read_thread` (`resolvedNeeds` and resolved entries of `humanDecisions`).
/// Strips the duplicated `declaration`, `context`, `body`, `options`,
/// `recommendation`, `recommendations`, `blockedOn`, `priority`, and `pr` blobs
/// while keeping every identifier, link, `question`, resolution field, and
/// recorded user `answer` that callers inspect.
pub(crate) fn lean_resolved_need(need: Value) -> Value {
    let mut out = json!({
        "id": need["id"],
        "kind": need["kind"],
        "threadId": need["threadId"],
        "threadTitle": need["threadTitle"],
        "title": need["title"],
        "url": need["url"],
        "resolution": need["resolution"],
        "resolvedAt": need["resolvedAt"],
        "resolved": need["resolved"],
    });
    if let Some(question) = need
        .get("question")
        .and_then(Value::as_str)
        .filter(|q| !q.trim().is_empty())
        .or_else(|| {
            need.pointer("/declaration/question")
                .and_then(Value::as_str)
                .filter(|q| !q.trim().is_empty())
        })
    {
        out["question"] = json!(question);
    }
    if let Some(question_id) = need.get("questionId").filter(|v| !v.is_null()) {
        out["questionId"] = question_id.clone();
    }
    if let Some(answer) = need.get("answer").filter(|v| !v.is_null()) {
        out["answer"] = answer.clone();
    }
    if let Some(pr_state) = need.get("prState").filter(|v| !v.is_null()) {
        out["prState"] = pr_state.clone();
    }
    if let Some(via) = need.get("via").filter(|v| !v.is_null()) {
        out["via"] = via.clone();
    }
    out
}

const DECISION_PR_LAST_CHECKED_AGG: &str = "CASE WHEN MIN(CASE WHEN json_extract(d.body,'$.lastCheckedAt') IS NULL THEN 0 ELSE 1 END)=0 THEN NULL ELSE MAX(json_extract(d.body,'$.lastCheckedAt')) END";

const LOCAL_ELIGIBLE_DECISION_PR_WHERE: &str = "json_extract(d.body,'$.prUrl') IS NOT NULL AND json_extract(t.body,'$.deleted') IS NOT 1 AND json_extract(t.body,'$.host') IN (SELECT host FROM local_host) AND json_extract(d.body,'$.resolved') IS NOT 1 AND (json_extract(d.body,'$.declaredKind') IS NOT 'decision' OR json_extract(d.body,'$.declaredAction') IS 1 OR json_extract(d.body,'$.pr.checks') IS NULL OR json_extract(d.body,'$.pr.error') IS NOT NULL OR coalesce(json_extract(d.body,'$.prState'),'OPEN') NOT IN ('MERGED','CLOSED'))";

impl Store {
    pub(crate) fn needs_schema(conn: &Connection) -> Result<()> {
        crate::store::atomically_conn(conn, "needs_schema", |conn| {
            conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS human_decisions_item ON human_decisions(thread_id,json_extract(body,'$.itemId'));
            CREATE TABLE IF NOT EXISTS dismissed_needs(kind TEXT NOT NULL, id TEXT NOT NULL, version TEXT NOT NULL, PRIMARY KEY(kind,id,version));
            INSERT OR IGNORE INTO dismissed_needs SELECT 'decision',id,'' FROM human_decisions WHERE json_extract(body,'$.dismissedAt') IS NOT NULL;
            UPDATE human_decisions SET body=json_remove(body,'$.dismissedAt') WHERE json_extract(body,'$.dismissedAt') IS NOT NULL;
            UPDATE human_decisions AS d SET body=json_set(body,'$.declaredKind',coalesce((
                SELECT json_extract(n.value,'$.kind') FROM items i, json_each(i.body,'$.needs') n
                WHERE i.thread_id=d.thread_id AND i.id=json_extract(d.body,'$.itemId')
                AND json_extract(n.value,'$.url')=json_extract(d.body,'$.url')
                AND json_extract(n.value,'$.title')=json_extract(d.body,'$.title')
                ORDER BY n.key LIMIT 1
            ),'decision')) WHERE json_extract(body,'$.declaredKind') IS NULL;
            INSERT OR IGNORE INTO dismissed_needs SELECT kind,'pr_approval:' || substr(id,10),version
                FROM dismissed_needs WHERE kind='decision' AND id IN (
                    SELECT id FROM human_decisions WHERE json_extract(body,'$.declaredKind')='pr_approval' AND id LIKE 'decision:%');
            DELETE FROM dismissed_needs WHERE kind='decision' AND id IN (
                SELECT id FROM human_decisions WHERE json_extract(body,'$.declaredKind')='pr_approval' AND id LIKE 'decision:%');
            UPDATE human_decisions SET id='pr_approval:' || substr(id,10),body=json_set(body,'$.id','pr_approval:' || substr(id,10))
                WHERE json_extract(body,'$.declaredKind')='pr_approval' AND id LIKE 'decision:%';
            CREATE INDEX IF NOT EXISTS human_decisions_pr ON human_decisions(json_extract(body,'$.prUrl'));
            CREATE INDEX IF NOT EXISTS prs_lower_url ON prs(lower(json_extract(body,'$.url')));
            CREATE TABLE IF NOT EXISTS completed_needs(id TEXT PRIMARY KEY, declaration TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS human_decisions_open ON human_decisions(id) WHERE json_extract(body,'$.resolved') IS NOT 1;
            CREATE INDEX IF NOT EXISTS human_decisions_resolved_thread ON human_decisions(thread_id, json_extract(body,'$.resolvedAt') DESC) WHERE json_extract(body,'$.resolved')=1;
            CREATE INDEX IF NOT EXISTS human_decisions_resolved_at ON human_decisions(json_extract(body,'$.resolvedAt') DESC) WHERE json_extract(body,'$.resolved')=1;
            CREATE INDEX IF NOT EXISTS human_decisions_question ON human_decisions(json_extract(body,'$.questionId'), thread_id) WHERE json_extract(body,'$.questionId') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS human_decisions_brief_ref ON human_decisions(id) WHERE body LIKE '%brief:%' AND json_extract(body,'$.questionId') IS NOT NULL AND coalesce(json_extract(body,'$.declaredKind'),'decision')='decision' AND json_extract(body,'$.declaredAction') IS NOT 1;
            CREATE INDEX IF NOT EXISTS human_decisions_resolved_legacy_no_question ON human_decisions(json_extract(body,'$.resolvedAt') DESC) WHERE json_extract(body,'$.resolved')=1 AND json_extract(body,'$.questionId') IS NULL AND coalesce(json_extract(body,'$.declaredKind'),'decision')='decision' AND json_extract(body,'$.declaredAction') IS NOT 1;
            CREATE TABLE IF NOT EXISTS memory_dream_read(thread_id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS memory_proposal_cards(memory TEXT PRIMARY KEY, need_id TEXT NOT NULL, thread_id TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS memory_proposal_cards_need ON memory_proposal_cards(need_id);
            CREATE TABLE IF NOT EXISTS brief_links(brief_id TEXT NOT NULL, question_id TEXT NOT NULL, thread_id TEXT NOT NULL, card TEXT NOT NULL, PRIMARY KEY(brief_id,question_id));
            CREATE INDEX IF NOT EXISTS brief_links_thread ON brief_links(thread_id);
            CREATE INDEX IF NOT EXISTS human_decisions_proposal_of ON human_decisions(json_extract(body,'$.proposalOf')) WHERE json_extract(body,'$.proposalOf') IS NOT NULL;
            CREATE INDEX IF NOT EXISTS human_decisions_memory7 ON human_decisions(COALESCE(json_extract(body,'$.declaration.memory'), CASE WHEN json_extract(body,'$.declaration.kind')='action' AND json_extract(body,'$.declaration.url') LIKE 'thread:%' AND rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' ') GLOB '*<!-- river-pilot-memory-proposal:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f] -->' THEN substr(rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' '), -40, 36) END));
            CREATE INDEX IF NOT EXISTS human_decisions_memory_open7 ON human_decisions(COALESCE(json_extract(body,'$.declaration.memory'), CASE WHEN json_extract(body,'$.declaration.kind')='action' AND json_extract(body,'$.declaration.url') LIKE 'thread:%' AND rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' ') GLOB '*<!-- river-pilot-memory-proposal:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f] -->' THEN substr(rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' '), -40, 36) END)) WHERE COALESCE(json_extract(body,'$.declaration.memory'), CASE WHEN json_extract(body,'$.declaration.kind')='action' AND json_extract(body,'$.declaration.url') LIKE 'thread:%' AND rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' ') GLOB '*<!-- river-pilot-memory-proposal:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f] -->' THEN substr(rtrim(json_extract(body,'$.declaration.body'),char(9)||char(10)||char(13)||' '), -40, 36) END) IS NOT NULL AND json_extract(body,'$.resolved') IS NOT 1;
            DROP INDEX IF EXISTS human_decisions_memory6;
            DROP INDEX IF EXISTS human_decisions_memory_open6;
            DROP INDEX IF EXISTS human_decisions_memory3;
            DROP INDEX IF EXISTS human_decisions_memory_open3;
            DROP INDEX IF EXISTS human_decisions_memory4;
            DROP INDEX IF EXISTS human_decisions_memory_open4;
            DROP INDEX IF EXISTS human_decisions_memory5;
            DROP INDEX IF EXISTS human_decisions_memory_open5;
            DROP INDEX IF EXISTS human_decisions_memory;
            DROP INDEX IF EXISTS human_decisions_memory_open;
            DROP INDEX IF EXISTS human_decisions_memory2;
            DROP INDEX IF EXISTS human_decisions_memory_open2;",
            )?;
            Ok(())
        })?;
        for need in rows(
            conn,
            "SELECT body FROM human_decisions WHERE json_extract(body,'$.prUrl') IS NULL AND json_extract(body,'$.url') LIKE 'https://github.com/%'",
            [],
        )? {
            if let Some(url) = need["url"].as_str().and_then(pr_url) {
                conn.execute(
                    "UPDATE human_decisions SET body=json_set(body,'$.prUrl',?2) WHERE id=?1",
                    params![need["id"].as_str(), url],
                )?;
            }
        }
        restore_dropped_decisions(conn)?;
        backfill_brief_links(conn)
    }

    /// Resolves again every open card whose declaration the user marked
    /// done — a build from before Done, rolled back to, rewrites the row
    /// and reopens it — so the board, the archive, and every reader see
    /// it done, not only this listing.
    pub fn reconcile_completed_needs(&mut self) -> Result<()> {
        let reopened: Vec<String> = rows(
            &self.conn,
            "SELECT json_object('id', d.id) FROM completed_needs c JOIN human_decisions d INDEXED BY human_decisions_open ON d.id=c.id AND json_extract(d.body,'$.resolved') IS NOT 1 WHERE json(c.declaration)=json(json_extract(d.body,'$.declaration'))",
            [],
        )?
        .into_iter()
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
        for id in reopened {
            self.resolve_need_id(&id, USER_COMPLETED)?;
        }
        Ok(())
    }

    pub fn needs_human(&self, thread: Option<&str>) -> Result<Vec<NeedsHuman>> {
        self.reconcile_needs()?;
        self.listed_needs(thread)
    }

    /// The needs `needs_human` lists, without first resolving expired ones;
    /// safe on a read-only connection. Only threads this daemon owns: a
    /// replica's needs come from its owner's list, merged in by
    /// `peers::merged_needs`, with the dismissals the owner keeps.
    pub(crate) fn listed_needs(&self, thread: Option<&str>) -> Result<Vec<NeedsHuman>> {
        let mut owners: HashMap<String, Option<Thread>> = HashMap::new();
        let family = thread.map(|id| self.family_ids(id)).transpose()?;
        let includes = |id: &str, via: Option<&str>| {
            family.as_ref().is_none_or(|family| {
                family.contains(id) || via.is_some_and(|via| family.contains(via))
            })
        };
        let mut needs = Vec::new();
        for (kind, sql) in [
            (
                NeedKind::Question,
                "SELECT body FROM items INDEXED BY items_pending_questions WHERE json_extract(body,'$.kind')='question' AND json_extract(body,'$.state')='pending' AND json_extract(body,'$.request.blocking') IS NULL ORDER BY seq",
            ),
            (
                NeedKind::Approval,
                "SELECT body FROM items INDEXED BY items_pending_approvals WHERE json_extract(body,'$.kind')='approval' AND json_extract(body,'$.state')='pending' ORDER BY seq",
            ),
        ] {
            for value in rows(&self.conn, sql, [])? {
                let item: Item = serde_json::from_value(value)?;
                if !includes(&item.thread_id, None) {
                    continue;
                }
                let Some(owner) = self.owned_live_thread(&mut owners, &item.thread_id)? else {
                    continue;
                };
                let title = item
                    .request
                    .as_ref()
                    .and_then(|q| q.questions.first())
                    .map(|q| q.question.clone())
                    .unwrap_or(item.text);
                needs.push(NeedsHuman {
                    id: format!("item:{}:{}", item.thread_id, item.id),
                    kind,
                    version: item.id.clone(),
                    dismissed: false,
                    title,
                    url: format!("thread:{}", item.thread_id),
                    thread_id: item.thread_id,
                    thread_title: owner.title.clone(),
                    since: item.at.unwrap_or_default(),
                    item_id: Some(item.id),
                    action: None,
                    via: None,
                    declared_kind: None,
                    question: None,
                    blocked_on: None,
                    context: None,
                    recommendation: None,
                    recommendations: Vec::new(),
                    priority: None,
                    legacy: false,
                    retired: false,
                    pr: None,
                    body: None,
                    due: None,
                    memory: None,
                });
            }
        }
        // A card's memory is derived the way settlement finds it — the
        // association table, the declaration, or the footer — so a card
        // declared by a build from before the field is one too.
        for value in rows(
            &self.conn,
            &format!(
                "SELECT json_set(d.body,'$.memory',COALESCE((SELECT memory FROM memory_proposal_cards c WHERE c.need_id=d.id),{m})) FROM human_decisions d WHERE json_extract(d.body,'$.resolved') IS NOT 1 AND NOT EXISTS (SELECT 1 FROM completed_needs c WHERE c.id=d.id AND json(c.declaration)=json(json_extract(d.body,'$.declaration'))) ORDER BY d.rowid",
                m = MEMORY_OF_CARD_D
            ),
            [],
        )? {
            let row_thread_id = value["threadId"].as_str().unwrap_or_default();
            if !includes(row_thread_id, None) {
                continue;
            }
            let question_id = value["questionId"].as_str();
            let mut need: NeedsHuman = serde_json::from_value(value.clone())?;
            if need.recommendations.is_empty()
                && let Some(recommendation) = &need.recommendation
            {
                need.recommendations.push(recommendation.clone());
            }
            if value["declaredAction"] == true {
                need.declared_kind = Some(DeclaredKind::Action);
            }
            if let Some(question_id) = question_id {
                need.question = rows(
                    &self.conn,
                    "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                    params![need.thread_id, question_id],
                )?
                .pop();
            } else {
                need.legacy = need.declared_kind == Some(DeclaredKind::Decision);
            }
            let Some(owner) = self.owned_live_thread(&mut owners, &need.thread_id)? else {
                continue;
            };
            need.thread_title = owner.title.clone();
            need.retired = owner.placement == Placement::Retired;
            let mut need_observed = pr_url(&need.url).and_then(|url| {
                need.pr.as_ref().and_then(|pr| {
                    pr["error"]
                        .is_null()
                        .then(|| {
                            decision_pr_observed_at(
                                &self.host,
                                &url,
                                &need.id,
                                pr["lastCheckedAt"].as_str(),
                            )
                        })
                        .flatten()
                })
            });
            if let Some(url) = pr_url(&need.url)
                && let Some(pr) = rows(
                    &self.conn,
                    "SELECT body FROM prs WHERE lower(json_extract(body,'$.url'))=?1 LIMIT 1",
                    [&url],
                )?
                .pop()
            {
                if is_newer_pr_at(&pr, need.pr.as_ref(), need_observed) {
                    need.pr = Some(pr);
                    need_observed = None;
                } else if let (Some(current), Some(owner_thread)) = (
                    need.pr.as_mut().and_then(Value::as_object_mut),
                    pr["threadId"].as_str(),
                ) {
                    current
                        .entry("threadId".to_owned())
                        .or_insert_with(|| json!(owner_thread));
                    if let Some(via) = pr["via"].as_str() {
                        current
                            .entry("via".to_owned())
                            .or_insert_with(|| json!(via));
                    }
                }
            }
            if need.declared_kind == Some(DeclaredKind::PrApproval) {
                need.kind = NeedKind::PrApproval;
                need.action = Some(pr_label_at(need.pr.as_ref(), need_observed).to_owned());
            }
            if let Some(mut pr) = need.pr.take() {
                pr["readyToMerge"] =
                    json!(pr_kind_at(&pr, need_observed) == Some((NeedKind::PrApproval, "merge")));
                need.pr = Some(crate::pr::lean(pr));
            }
            needs.push(need);
        }
        let dismissed = self
            .conn
            .prepare("SELECT kind,id,version FROM dismissed_needs")?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        for need in &mut needs {
            need.dismissed = dismissed.contains(&need.dismissal_key());
        }
        let pr_of = |need: &NeedsHuman| {
            (need.kind == NeedKind::PrApproval)
                .then(|| pr_url(&need.url))
                .flatten()
        };
        let active: HashSet<String> = needs
            .iter()
            .filter(|need| !need.dismissed)
            .filter_map(pr_of)
            .collect();
        let mut seen = HashSet::new();
        let mut prs = HashSet::new();
        needs.retain(|need| {
            seen.insert(need.id.clone())
                && pr_of(need).is_none_or(|url| {
                    (!need.dismissed || !active.contains(&url)) && prs.insert(url)
                })
        });
        needs.sort_by(|a, b| (&a.since, &a.id).cmp(&(&b.since, &b.id)));
        Ok(needs)
    }

    /// `owner` and every transitive descendant through `threads_parent`,
    /// without reading unrelated threads.
    fn family_ids(&self, owner: &str) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare(FAMILY_IDS_SQL)?;
        stmt.query_map([owner], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()
            .map_err(Into::into)
    }

    fn owned_live_thread<'a>(
        &self,
        owners: &'a mut HashMap<String, Option<Thread>>,
        id: &str,
    ) -> Result<Option<&'a Thread>> {
        if !owners.contains_key(id) {
            let found = self
                .find_thread(id)?
                .filter(|thread| self.owns(thread) && !thread.deleted);
            owners.insert(id.to_owned(), found);
        }
        Ok(owners.get(id).and_then(Option::as_ref))
    }

    /// Declares each need from the `notify_user` item that carried it. With
    /// `item` `None`, `ask_question` posted the needs: each links to its own
    /// question item and outlives the current request. Returns each need's
    /// ID and question ID.
    pub fn declare_needs(
        &mut self,
        thread: &str,
        item: Option<&str>,
        needs: &[DeclaredNeed],
    ) -> Result<Vec<Value>> {
        self.declare(thread, item, needs, false)
    }

    /// `declare_needs`, with each decision's question `blocking` when the
    /// thread waits on its answer.
    pub(crate) fn declare(
        &mut self,
        thread: &str,
        item: Option<&str>,
        needs: &[DeclaredNeed],
        blocking: bool,
    ) -> Result<Vec<Value>> {
        self.writable(thread)?;
        let owner = self.thread(thread)?;
        let now = self.now()?;
        for need in needs {
            need.validate()?;
        }
        let mut declarations = Vec::new();
        for need in needs {
            let kind = match need.kind {
                DeclaredKind::Decision => "decision",
                DeclaredKind::PrApproval => "pr_approval",
                DeclaredKind::Action => "action",
            };
            let id = match &need.question {
                Some(question) if need.kind == DeclaredKind::Decision => {
                    format!("decision:{thread}:{question}")
                }
                _ => format!("{kind}:{thread}:{}:{}", need.url, need.title),
            };
            let normalized = pr_url(&need.url);
            let terminal_pr = if let Some(url) = &normalized {
                rows(&self.conn, "SELECT body FROM human_decisions WHERE json_extract(body,'$.prUrl')=?1 AND json_extract(body,'$.prState') IS NOT NULL ORDER BY json_extract(body,'$.lastCheckedAt') DESC LIMIT 1", [url])?.pop().filter(|latest| matches!(latest["prState"].as_str(), Some("MERGED" | "CLOSED")))
            } else {
                None
            };
            let question = if need.kind == DeclaredKind::Decision {
                Some(self.question_item(thread, need.ask_input()?, blocking)?)
            } else {
                None
            };
            let recommendations = need.resolved_recommendations();
            let recommendation = recommendations.first().cloned();
            let mut persisted_declaration = need.clone();
            persisted_declaration.recommendation = recommendation.clone();
            if recommendations.len() > 1 || !persisted_declaration.recommendations.is_empty() {
                persisted_declaration.recommendations = recommendations.clone();
            }
            let entry = NeedsHuman {
                id: id.clone(),
                kind: NeedKind::Decision,
                version: String::new(),
                dismissed: false,
                title: need.title.clone(),
                url: need.url.clone(),
                thread_id: thread.to_owned(),
                thread_title: owner.title.clone(),
                since: now.clone(),
                item_id: item
                    .map(str::to_owned)
                    .or_else(|| question.as_ref().map(|question| question.id.clone())),
                action: None,
                via: None,
                declared_kind: Some(need.kind),
                question: None,
                blocked_on: need.blocked_on.clone(),
                context: need.context.clone(),
                recommendation,
                recommendations,
                priority: need.priority,
                legacy: false,
                retired: false,
                pr: None,
                body: need.body.clone(),
                due: need.due.clone(),
                memory: need.memory.clone(),
            };
            let mut entry = json!(entry);
            if need.kind == DeclaredKind::Action {
                entry["declaredKind"] = json!("decision");
                entry["declaredAction"] = json!(true);
            }
            entry["declaration"] = json!(persisted_declaration);
            if need.kind == DeclaredKind::Decision && !need.questions.is_empty() {
                entry["declaration"]["kind"] = json!(FORM_KIND);
            }
            if let Some(question) = &question {
                entry["questionId"] = json!(question.id);
                entry["version"] = json!(question.id);
            } else if need.kind == DeclaredKind::Action {
                // An action's version is its content: a Done or a Dismiss
                // aimed at an earlier wording is refused rather than
                // settling what the thread has since changed.
                entry["version"] = json!(declaration_version(need));
            }
            if let Some(url) = normalized {
                entry["prUrl"] = json!(url);
            }
            if let Some(terminal) = terminal_pr {
                entry["prState"] = terminal["prState"].clone();
                entry["prEndedAt"] = terminal["prEndedAt"].clone();
            }
            declarations.push((id, entry, question, need.kind));
        }
        let declared = declarations
            .iter()
            .map(|(id, _, question, _)| json!({"id":id,"questionId":question.as_ref().map(|question| &question.id)}))
            .collect();
        let tx = self.conn.write_transaction()?;
        let mut changed = Vec::new();
        for (id, entry, question, kind) in declarations {
            if let Some(question) = question {
                if let Some(previous) = rows(&tx, "SELECT body FROM human_decisions WHERE id=?1 AND json_extract(body,'$.resolved') IS NOT 1", [&id])?.pop()
                    && let Some(item) = resolve_need_row(&tx, &previous, "replaced", &now)? {
                    changed.push(item);
                }
                tx.execute(
                    "DELETE FROM dismissed_needs WHERE kind='decision' AND id=?1",
                    [&id],
                )?;
                let mut item = json!(question);
                tx.execute(
                    "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
                    params![
                        now,
                        thread,
                        json!({"kind":"item","threadId":thread,"item":item}).to_string()
                    ],
                )?;
                let seq = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO items VALUES(?1,?2,?3,?4)",
                    params![thread, question.id, item.to_string(), seq],
                )?;
                item["seq"] = json!(seq);
                changed.push(item);
            }
            // A memory proposal's association lives in its own table as
            // well: a build from before the declaration's `memory` field
            // rewrites the declaration, and the table it never touches.
            // The declaration decides it: a card declared without one, at
            // an identity an earlier proposal's card had, is not that
            // proposal's.
            tx.execute("DELETE FROM memory_proposal_cards WHERE need_id=?1", [&id])?;
            if let Some(memory) = entry["declaration"]["memory"].as_str() {
                tx.execute(
                    "INSERT INTO memory_proposal_cards VALUES(?1,?2,?3) ON CONFLICT(memory) DO UPDATE SET need_id=excluded.need_id, thread_id=excluded.thread_id",
                    params![memory, id, thread],
                )?;
            }
            if kind == DeclaredKind::Decision {
                // Each brief a card names keeps its question, so the brief
                // still finds the answer once a re-declaration overwrites the
                // row, whichever brief the new card names. The row about to be
                // overwritten is linked too: a card from before `brief_links`
                // has no link yet.
                if let Some(previous) =
                    rows(&tx, "SELECT body FROM human_decisions WHERE id=?1", [&id])?.pop()
                {
                    link_briefs(&tx, &previous, thread)?;
                }
                tx.execute(
                    "INSERT INTO human_decisions VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
                    params![id, thread, entry.to_string()],
                )?;
                link_briefs(&tx, &entry, thread)?;
            } else {
                // The same declaration again — a standing thread posting
                // its card every tick — is not news: it neither undoes the
                // user's dismissal nor reopens a card the user marked done.
                // A changed declaration is news, and does both.
                let stored =
                    rows(&tx, "SELECT body FROM human_decisions WHERE id=?1", [&id])?.pop();
                let unchanged = stored.as_ref().is_some_and(|stored| {
                    stored["declaration"] == entry["declaration"]
                        && (stored["resolved"] != true || stored["resolution"] == USER_COMPLETED)
                });
                // The user's Done is kept in its own table, which a build
                // from before Done neither reads nor clears: a declaration
                // the user marked done stays done, however the row was
                // rewritten meanwhile.
                let completed: Option<String> = tx
                    .query_row(
                        "SELECT declaration FROM completed_needs WHERE id=?1",
                        [&id],
                        |row| row.get(0),
                    )
                    .optional()?;
                // ... as long as nothing came between: a different card
                // declared since (by any build) ends the completion, and a
                // stale completion is cleared whichever branch follows.
                let completed = completed
                    .and_then(|declaration| serde_json::from_str::<Value>(&declaration).ok());
                let stored_declaration =
                    stored.as_ref().map(|stored| stored["declaration"].clone());
                let done = completed.as_ref().is_some_and(|completed| {
                    *completed == entry["declaration"]
                        && stored_declaration
                            .as_ref()
                            .is_none_or(|declaration| declaration == completed)
                });
                if completed.is_some() && !done {
                    tx.execute("DELETE FROM completed_needs WHERE id=?1", [&id])?;
                }
                if done {
                    // The row an older build rewrote is put right here.
                    if let Some(stored) = stored.filter(|stored| stored["resolved"] != true) {
                        resolve_need_row(&tx, &stored, USER_COMPLETED, &now)?;
                    }
                    continue;
                }
                if unchanged {
                    continue;
                }
                tx.execute(
                    "INSERT INTO human_decisions VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET body=CASE WHEN json_extract(human_decisions.body,'$.pr') IS NULL THEN excluded.body ELSE json_set(excluded.body,'$.pr',json_extract(human_decisions.body,'$.pr')) END",
                    params![id, thread, entry.to_string()],
                )?;
                tx.execute(
                    "DELETE FROM dismissed_needs WHERE kind='decision' AND id=?1",
                    [&id],
                )?;
            }
        }
        tx.commit()?;
        for item in changed {
            self.needs_outbox.borrow_mut().insert(
                (
                    thread.to_owned(),
                    item["id"]
                        .as_str()
                        .context("Question ID missing")?
                        .to_owned(),
                ),
                item,
            );
        }
        self.resolve_cached_needs_prs()?;
        Ok(declared)
    }

    pub(crate) fn reconcile_needs(&self) -> Result<()> {
        for (id, reason) in self.settled_needs()? {
            self.resolve_need_id(&id, &reason)?;
        }
        Ok(())
    }

    /// The open needs whose question was answered or dismissed, each with
    /// its resolution: what `reconcile_needs` resolves. Only reads, so a
    /// reader connection can ask it (`reconcile`).
    pub(crate) fn settled_needs(&self) -> Result<Vec<(String, String)>> {
        rows(&self.conn,
            "SELECT json_object('id',d.id,'reason',CASE
                WHEN json_extract(i.body,'$.request.dismissed') THEN 'not answered'
                ELSE 'answered' END)
            FROM human_decisions d
            JOIN items i ON i.thread_id=d.thread_id AND i.id=json_extract(d.body,'$.questionId')
            WHERE json_extract(d.body,'$.resolved') IS NOT 1 AND json_extract(i.body,'$.state')='resolved'", [])?
        .into_iter()
        .map(|need| {
            Ok((
                need["id"].as_str().context("Need ID missing")?.to_owned(),
                need["reason"]
                    .as_str()
                    .context("Need resolution missing")?
                    .to_owned(),
            ))
        })
        .collect()
    }

    pub(crate) fn resolve_need_id(&self, id: &str, reason: &str) -> Result<bool> {
        let now = self.now()?;
        let outcome = crate::store::atomically_conn(&self.conn, "resolve_need_id", |tx| {
            let Some(need) = rows(tx, "SELECT body FROM human_decisions WHERE id=?1 AND json_extract(body,'$.resolved') IS NOT 1 AND thread_id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.deleted')=1)", [id])?.pop() else {
                return Ok(None);
            };
            let changed_question = resolve_need_row(tx, &need, reason, &now)?;
            Ok(Some((need, changed_question)))
        })?;
        let Some((need, changed_question)) = outcome else {
            return Ok(false);
        };
        if let Some(item) = changed_question {
            self.needs_outbox.borrow_mut().insert(
                (
                    need["threadId"]
                        .as_str()
                        .context("Need thread missing")?
                        .to_owned(),
                    item["id"]
                        .as_str()
                        .context("Question ID missing")?
                        .to_owned(),
                ),
                item,
            );
        }
        Ok(true)
    }

    /// The memory a need is about, as the card queries read it: the
    /// association table, the declaration's field, or the footer a build
    /// without the field kept.
    pub fn memory_of_need(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT COALESCE((SELECT memory FROM memory_proposal_cards WHERE need_id=?1), {MEMORY_OF_CARD}) FROM human_decisions WHERE id=?1"
                ),
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    /// Whether a need about memory note `memory` was ever declared — open,
    /// dismissed, or resolved: the proposal's item is declared once.
    pub fn has_memory_need(&self, memory: &str) -> Result<bool> {
        let found: bool = self.conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM memory_proposal_cards WHERE memory=?1) OR EXISTS(SELECT 1 FROM human_decisions WHERE {}=?1) OR EXISTS(SELECT 1 FROM human_decisions WHERE {PROPOSAL_OF}=?1)",
                MEMORY_OF_CARD
            ),
            [memory],
            |row| row.get(0),
        )?;
        Ok(found)
    }

    /// The memory ids of every open proposal card of a thread this host
    /// owns. A replica's cards are the owner's to settle, from its own
    /// memory store.
    pub fn open_memory_needs(&self) -> Result<Vec<String>> {
        // Two indexed branches rather than one join: the table's rows, and
        // the cards whose declaration names a memory, each over its index.
        Ok(rows(
            &self.conn,
            &format!(
                "SELECT json_object('memory', memory) FROM (\
                    SELECT c.memory AS memory FROM memory_proposal_cards c JOIN human_decisions d ON d.id=c.need_id JOIN threads t ON t.id=d.thread_id WHERE json_extract(d.body,'$.resolved') IS NOT 1 AND json_extract(t.body,'$.host') IN (SELECT host FROM local_host) \
                    UNION \
                    SELECT {m} AS memory FROM human_decisions d JOIN threads t ON t.id=d.thread_id WHERE {m} IS NOT NULL AND json_extract(d.body,'$.resolved') IS NOT 1 AND json_extract(t.body,'$.host') IN (SELECT host FROM local_host)\
                )",
                m = MEMORY_OF_CARD_D
            ),
            [],
        )?
        .into_iter()
        .filter_map(|row| row["memory"].as_str().map(str::to_owned))
        .collect())
    }

    /// Whether a need about memory note `memory` is unresolved — open or
    /// dismissed — on a thread this host owns.
    pub fn has_unresolved_memory_need(&self, memory: &str) -> Result<bool> {
        let found: bool = self.conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM human_decisions d JOIN threads t ON t.id=d.thread_id WHERE (d.id IN (SELECT need_id FROM memory_proposal_cards WHERE memory=?1) OR {m}=?1) AND json_extract(d.body,'$.resolved') IS NOT 1 AND json_extract(t.body,'$.host') IN (SELECT host FROM local_host))",
                m = MEMORY_OF_CARD_D
            ),
            [memory],
            |row| row.get(0),
        )?;
        Ok(found)
    }

    /// Reopens the card of memory note `memory` that its decision
    /// withdrew, now that the memory is a proposal again: the newest such
    /// card of a thread this host owns, as it was — its wording, and a
    /// dismissal the user gave it, stand. A card resolved any other way
    /// stays resolved. Whether one was reopened.
    pub fn reopen_memory_need(&self, memory: &str) -> Result<bool> {
        crate::store::atomically_conn(&self.conn, "reopen_memory_need", |tx| {
            let Some(card) = rows(
                tx,
                &format!(
                    "SELECT json_object('id', d.id, 'thread', d.thread_id) FROM human_decisions d JOIN threads t ON t.id=d.thread_id WHERE d.id IN (SELECT id FROM human_decisions WHERE {m}=?1 UNION SELECT id FROM human_decisions WHERE {PROPOSAL_OF}=?1) AND json_extract(d.body,'$.resolved')=1 AND json_extract(d.body,'$.resolution')=?2 AND json_extract(t.body,'$.host') IN (SELECT host FROM local_host) AND json_extract(t.body,'$.deleted') IS NOT 1 ORDER BY json_extract(d.body,'$.resolvedAt') DESC, d.id LIMIT 1",
                    m = MEMORY_OF_CARD
                ),
                params![memory, PROPOSAL_SETTLED],
            )?
            .pop() else {
                return Ok(false);
            };
            let (Some(id), Some(thread)) = (card["id"].as_str(), card["thread"].as_str()) else {
                return Ok(false);
            };
            writable(tx, thread)?;
            tx.execute(
                "UPDATE human_decisions SET body=json_remove(body,'$.resolved','$.resolvedAt','$.resolution','$.proposalOf','$.answer') WHERE id=?1",
                [id],
            )?;
            tx.execute(
                "INSERT INTO memory_proposal_cards VALUES(?1,?2,?3) ON CONFLICT(memory) DO UPDATE SET need_id=excluded.need_id, thread_id=excluded.thread_id",
                params![memory, id, thread],
            )?;
            Ok(true)
        })
    }

    /// Resolves every open need about memory note `memory` on a thread
    /// this host owns; whether any was.
    pub fn resolve_memory_needs(&self, memory: &str) -> Result<bool> {
        let ids: Vec<String> = rows(
            &self.conn,
            &format!(
                "SELECT json_object('id', d.id) FROM human_decisions d JOIN threads t ON t.id=d.thread_id WHERE (d.id IN (SELECT need_id FROM memory_proposal_cards WHERE memory=?1) OR {m}=?1) AND json_extract(d.body,'$.resolved') IS NOT 1 AND json_extract(t.body,'$.host') IN (SELECT host FROM local_host)",
                m = MEMORY_OF_CARD_D
            ),
            [memory],
        )?
        .into_iter()
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
        let mut resolved = false;
        for id in ids {
            resolved |= self.resolve_need_id(&id, PROPOSAL_SETTLED)?;
        }
        Ok(resolved)
    }

    pub fn resolve_need(&self, thread: &str, input: ResolveNeed) -> Result<Value> {
        self.reconcile_needs()?;
        let matches = rows(
            &self.conn,
            "SELECT body FROM human_decisions WHERE thread_id=?1 AND (id=?2 OR json_extract(body,'$.title')=?2)",
            params![thread, input.need],
        )?;
        ensure!(
            matches.len() == 1,
            "Expected one need declared by this thread matching {:?}; found {}. Use its ID when titles are ambiguous.",
            input.need,
            matches.len()
        );
        let id = matches[0]["id"].as_str().context("Need ID missing")?;
        self.resolve_need_id(id, "resolved_by_thread")?;
        Ok(json!({"id":id,"status":"resolved"}))
    }

    #[cfg(test)]
    pub(crate) fn need_resolutions(&self, thread: Option<&str>) -> Result<Vec<Value>> {
        self.reconcile_needs()?;
        self.listed_resolutions(thread)
    }

    /// Backfills a legacy row's `$.answer` from its stored question item if
    /// missing, then compacts the resolved row via `lean_resolved_need`.
    pub(crate) fn compact_resolved_need(&self, mut row: Value) -> Result<Value> {
        self.attach_resolution_answer(&mut row)?;
        Ok(lean_resolved_need(row))
    }

    /// The newest resolved needs for `thread` (or globally when `None`), in
    /// lean shape, without first resolving settled ones; safe on a read-only
    /// connection.
    pub(crate) fn listed_resolutions(&self, thread: Option<&str>) -> Result<Vec<Value>> {
        let limit = RESOLVED_NEEDS_LIMIT as i64;
        let fetched = match thread {
            Some(thread_id) => rows(
                &self.conn,
                LISTED_RESOLUTIONS_THREAD_SQL,
                params![thread_id, limit],
            )?,
            None => rows(&self.conn, LISTED_RESOLUTIONS_ALL_SQL, [limit])?,
        };
        fetched
            .into_iter()
            .map(|row| self.compact_resolved_need(row))
            .collect()
    }

    /// The newest resolved needs belonging to `thread_ids`, in lean shape;
    /// safe on a read-only connection.
    pub(crate) fn listed_resolutions_for_threads(
        &self,
        thread_ids: &HashSet<&str>,
    ) -> Result<Vec<Value>> {
        if thread_ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<&str> = thread_ids.iter().copied().collect();
        rows(
            &self.conn,
            "SELECT body FROM human_decisions WHERE thread_id IN (SELECT value FROM json_each(?1)) AND json_extract(body,'$.resolved')=1 ORDER BY json_extract(body,'$.resolvedAt') DESC, rowid DESC LIMIT ?2",
            params![serde_json::to_string(&ids)?, RESOLVED_NEEDS_LIMIT as i64],
        )?
        .into_iter()
        .map(|row| self.compact_resolved_need(row))
        .collect()
    }

    /// Resolved decision cards for one thread, newest first (bounded to 100),
    /// each enriched with the recorded user `answer` (`selected`, `text`,
    /// `skipped`) when available, plus synthetic entries for replaced question
    /// items whose `human_decisions` row was overwritten by re-declaration.
    /// With `brief`, also the resolved decision cards on other threads this
    /// host owns (newest 100) whose url or context names `brief:<brief>` by
    /// full ID, so a brief shows an answer given on a card another thread
    /// posted about it, and the replaced question items of cards that named
    /// it when declared (`brief_links`). Safe on a read-only connection.
    pub(crate) fn resolved_decisions(
        &self,
        thread: &str,
        brief: Option<&str>,
    ) -> Result<Vec<Value>> {
        let mut items = rows(&self.conn, RESOLVED_DECISIONS_THREAD_SQL, [thread])?;
        let brief = brief
            .filter(|brief| !brief.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(brief) = &brief {
            let matches_brief = |need: &Value| {
                ["/url", "/context", "/declaration/context"]
                    .iter()
                    .filter_map(|field| need.pointer(field).and_then(Value::as_str))
                    .any(|text| names_brief(text, brief))
            };
            // Each host answers for its own threads only; a linked host's are
            // that host's to answer for. Indexed through `brief_links` ->
            // `human_decisions_question` (for all question-backed cards) plus
            // the tiny partial index for legacy cards lacking `questionId`.
            let mut linked: Vec<Value> = rows(
                &self.conn,
                RESOLVED_DECISIONS_BRIEF_LINKED_SQL,
                params![brief, thread, self.host],
            )?
            .into_iter()
            .filter(&matches_brief)
            .collect();
            let legacy: Vec<Value> = rows(
                &self.conn,
                RESOLVED_DECISIONS_BRIEF_LEGACY_SQL,
                params![thread, self.host, format!("brief:{brief}")],
            )?
            .into_iter()
            .filter(&matches_brief)
            .collect();
            if !legacy.is_empty() {
                linked.extend(legacy);
                linked.sort_by(|a, b| {
                    b["resolvedAt"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(a["resolvedAt"].as_str().unwrap_or_default())
                });
                linked.truncate(100);
            }
            items.extend(linked);
        }
        let mut seen_questions = std::collections::HashSet::new();
        for item in &mut items {
            self.attach_resolution_answer(item)?;
            if let Some(qid) = item["questionId"].as_str() {
                seen_questions.insert(qid.to_owned());
            }
        }
        let historical_items = rows(
            &self.conn,
            RESOLVED_DECISIONS_HISTORICAL_ITEMS_SQL,
            [thread],
        )?;
        for q_item in historical_items {
            let Some(qid) = q_item["id"].as_str() else {
                continue;
            };
            if seen_questions.contains(qid) {
                continue;
            }
            if let Some(entry) = replaced_question(&q_item, thread) {
                seen_questions.insert(qid.to_owned());
                items.push(entry);
            }
        }
        if let Some(brief) = &brief {
            let links = rows(
                &self.conn,
                RESOLVED_DECISIONS_BRIEF_REPLACED_LINKS_SQL,
                params![brief, thread, self.host],
            )?;
            for link in links {
                let (Some(link_thread), Some(qid)) =
                    (link["thread"].as_str(), link["question"].as_str())
                else {
                    continue;
                };
                if seen_questions.contains(qid) {
                    continue;
                }
                let Some(q_item) = rows(
                    &self.conn,
                    "SELECT body FROM items WHERE thread_id=?1 AND id=?2 \
                       AND json_extract(body,'$.state')='resolved' \
                       AND coalesce(json_extract(body,'$.request.blocking'), 0)=0",
                    params![link_thread, qid],
                )?
                .pop() else {
                    continue;
                };
                if let Some(mut entry) = replaced_question(&q_item, link_thread) {
                    // Named as the card that asked it was, so the brief links it.
                    for field in ["url", "context"] {
                        if let Some(value) =
                            link["card"].get(field).filter(|value| !value.is_null())
                        {
                            entry[field] = value.clone();
                        }
                    }
                    seen_questions.insert(qid.to_owned());
                    items.push(entry);
                }
            }
        }
        Ok(items)
    }

    /// Backfills `$.answer` on a resolved decision row from its stored question
    /// item when the row was resolved before `resolve_need_row` persisted the
    /// answer payload directly.
    pub(crate) fn attach_resolution_answer(&self, decision: &mut Value) -> Result<()> {
        if decision["resolved"] != true
            || decision.get("answer").is_some_and(|v| !v.is_null())
            || !matches!(
                decision["resolution"].as_str(),
                Some("answered" | "not answered")
            )
        {
            return Ok(());
        }
        let (Some(thread_id), Some(question_id)) = (
            decision["threadId"].as_str(),
            decision["questionId"].as_str(),
        ) else {
            return Ok(());
        };
        if let Some(item) = rows(
            &self.conn,
            "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
            params![thread_id, question_id],
        )?
        .pop()
            && let Some(answer) = extract_question_answer(&item)
        {
            decision["answer"] = answer;
        }
        Ok(())
    }

    /// The user marks a declared action done: the card resolves, as the
    /// declaring thread's `resolve_need` would, and stays resolved through
    /// identical re-declarations.
    pub fn complete_need(&mut self, thread: &str, id: &str, version: Option<&str>) -> Result<()> {
        self.writable(thread)?;
        let need = self
            .needs_human(None)?
            .into_iter()
            .find(|need| need.id == id && need.thread_id == thread)
            .with_context(|| {
                format!(
                    "Needs-you item {id} is no longer pending or does not belong to thread {thread}"
                )
            })?;
        ensure!(
            version.is_none_or(|version| version == need.version),
            "Needs-you item {id} changed; refresh before completing it"
        );
        ensure!(
            need.declared_kind == Some(DeclaredKind::Action),
            "only an action is marked done; a question is answered and a pull request merges or closes"
        );
        ensure!(
            self.memory_of_need(id)?.is_none(),
            "a memory proposal's card settles with the memory: confirm or retire it in the Memory tab"
        );
        let declaration: String = self
            .conn
            .query_row(
                "SELECT json_extract(body,'$.declaration') FROM human_decisions WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .context("the card's declaration")?;
        self.conn.execute(
            "INSERT INTO completed_needs VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET declaration=excluded.declaration",
            params![id, declaration],
        )?;
        self.resolve_need_id(id, USER_COMPLETED)?;
        self.journal(
            thread,
            "decision",
            "Marked Needs you item done",
            json!({"id": id}),
        )?;
        Ok(())
    }

    pub fn set_need_dismissed(
        &mut self,
        thread: &str,
        id: &str,
        version: Option<&str>,
        dismissed: bool,
    ) -> Result<()> {
        let need = self
            .needs_human(None)?
            .into_iter()
            .find(|need| need.id == id && need.thread_id == thread)
            .with_context(|| {
                format!(
                    "Needs-you item {id} is no longer pending or does not belong to thread {thread}"
                )
            })?;
        ensure!(
            version.is_none_or(|version| version == need.version),
            "Needs-you item {id} changed; refresh before dismissing or restoring it"
        );
        let (kind, need_id, version) = need.dismissal_key();
        self.conn.execute(
            if dismissed {
                "INSERT OR IGNORE INTO dismissed_needs VALUES(?1,?2,?3)"
            } else {
                "DELETE FROM dismissed_needs WHERE kind=?1 AND id=?2 AND version=?3"
            },
            params![kind, need_id, version],
        )?;
        self.journal(
            thread,
            "decision",
            if dismissed {
                "Dismissed Needs you item"
            } else {
                "Restored Needs you item"
            },
            json!({"id":id,"dismissed":dismissed}),
        )?;
        Ok(())
    }

    pub(crate) fn resolve_cached_needs_prs(&mut self) -> Result<()> {
        let closed = rows(
            &self.conn,
            "SELECT json_object('url',json_extract(d.body,'$.prUrl'),'state',CASE WHEN json_extract(p.body,'$.state') IN ('MERGED','CLOSED') THEN json_extract(p.body,'$.state') ELSE json_extract(d.body,'$.prState') END,'closedAt',CASE WHEN json_extract(p.body,'$.state') IN ('MERGED','CLOSED') THEN coalesce(json_extract(p.body,'$.closedAt'),json_extract(p.body,'$.mergedAt')) ELSE json_extract(d.body,'$.prEndedAt') END)
            FROM human_decisions d LEFT JOIN prs p ON lower(json_extract(p.body,'$.url'))=json_extract(d.body,'$.prUrl')
            WHERE json_extract(d.body,'$.prUrl') IS NOT NULL AND json_extract(d.body,'$.resolved') IS NOT 1 AND (json_extract(p.body,'$.state') IN ('MERGED','CLOSED') OR json_extract(d.body,'$.prState') IN ('MERGED','CLOSED'))
            GROUP BY json_extract(d.body,'$.prUrl')",
            [],
        )?;
        for pr in closed {
            self.observe_needs_pr(&pr)?;
        }
        Ok(())
    }

    pub(crate) fn observe_needs_pr(&mut self, pr: &Value) -> Result<()> {
        let Some(normalized) = pr["url"].as_str().and_then(pr_url) else {
            return Ok(());
        };
        let matching: Vec<(String, Value, bool)> = {
            let mut stmt = self.conn.prepare(
                "SELECT d.id, d.body, coalesce(json_extract(t.body,'$.host') IN (SELECT host FROM local_host), 0) FROM human_decisions d LEFT JOIN threads t ON t.id=d.thread_id WHERE json_extract(d.body,'$.prUrl')=?1 AND (t.id IS NULL OR json_extract(t.body,'$.deleted') IS NOT 1)",
            )?;
            let raw: Vec<(String, String, bool)> = stmt
                .query_map([&normalized], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            raw.into_iter()
                .map(|(id, body, is_local)| {
                    Ok((id, serde_json::from_str::<Value>(&body)?, is_local))
                })
                .collect::<Result<Vec<_>>>()?
        };
        if matching.is_empty() {
            DECISION_PR_POLLS
                .lock()
                .remove(&(self.host.clone(), normalized));
            return Ok(());
        }

        let state = pr["state"].as_str();
        let ended_at = pr["closedAt"].as_str().or(pr["mergedAt"].as_str());
        let fetched = pr["checks"].is_string();
        let now = self.now()?;
        let now_dt = parse_utc(&now).unwrap_or_else(Utc::now);

        let eject_at = pr["mergeQueue"]["at"].as_str();
        let eject_ids: Vec<&str> = if pr["mergeQueue"]["state"] == "ejected" {
            matching
                .iter()
                .filter(|(_, body, _)| {
                    body["declaredKind"].as_str() == Some("pr_approval")
                        && body["pr"]["mergeQueue"]["at"].as_str() != eject_at
                })
                .map(|(id, _, _)| id.as_str())
                .collect()
        } else {
            Vec::new()
        };

        let observed = fetched.then(|| {
            let previous = matching
                .iter()
                .find(|(_, body, _)| body["resolved"] != true && !body["pr"].is_null())
                .map(|(_, body, _)| &body["pr"]);
            let mut observed = pr.clone();
            if let Some(object) = observed.as_object_mut() {
                // Normalize away attachment-only fields that `Store::save_pr` adds
                // so a raw `Snapshot::record()` from `workflow::record_pr` and the
                // immediately following `save_pr` call produce the same observation.
                object.remove("threadId");
                object.remove("via");
                object.remove("needsHumanSince");
            }
            observed["lastCheckedAt"] = json!(now);
            observed["error"] = Value::Null;
            mark_unknown_since(&mut observed, previous, &now);
            observed
        });

        let mut updates: Vec<(&str, Value)> = Vec::new();
        let mut local_unresolved_pr_checked: Vec<(String, Option<String>)> = Vec::new();
        let mut to_resolve: Vec<String> = Vec::new();
        let terminal = matches!(state, Some("MERGED" | "CLOSED"));

        for (id, body, is_local) in &matching {
            let resolved = body["resolved"] == true;
            let state_changed =
                body["prState"].as_str() != state || body["prEndedAt"].as_str() != ended_at;
            if resolved {
                let needs_terminal_timestamp =
                    fetched && terminal && body["lastCheckedAt"].is_null();
                if state_changed || needs_terminal_timestamp {
                    let mut next = body.clone();
                    next["prState"] = json!(state);
                    next["prEndedAt"] = json!(ended_at);
                    if fetched {
                        next["lastCheckedAt"] = json!(now);
                    }
                    updates.push((id.as_str(), next));
                }
                continue;
            }

            let auto_resolves = terminal
                && (body["declaredKind"].as_str() != Some("decision")
                    || body["declaredAction"] == true);
            if auto_resolves {
                to_resolve.push(id.clone());
            }

            if let Some(observed) = &observed {
                let pr_changed = !crate::pr::same_observation(&body["pr"], observed);
                let first_check = body["lastCheckedAt"].is_null();
                if state_changed || pr_changed || first_check {
                    let mut next = body.clone();
                    next["prState"] = json!(state);
                    next["prEndedAt"] = json!(ended_at);
                    next["lastCheckedAt"] = json!(now);
                    next["pr"] = observed.clone();
                    updates.push((id.as_str(), next));
                    if *is_local && !auto_resolves {
                        local_unresolved_pr_checked.push((id.clone(), Some(now.clone())));
                    }
                } else if *is_local && !auto_resolves {
                    local_unresolved_pr_checked.push((
                        id.clone(),
                        body["pr"]["lastCheckedAt"].as_str().map(str::to_owned),
                    ));
                }
            } else if state_changed {
                let mut next = body.clone();
                next["prState"] = json!(state);
                next["prEndedAt"] = json!(ended_at);
                updates.push((id.as_str(), next));
            }
        }

        if !eject_ids.is_empty() || !updates.is_empty() {
            let tx = self.conn.transaction()?;
            if !eject_ids.is_empty() {
                let mut clear =
                    tx.prepare("DELETE FROM dismissed_needs WHERE kind='decision' AND id=?1")?;
                for id in eject_ids {
                    clear.execute([id])?;
                }
            }
            if !updates.is_empty() {
                let mut update = tx.prepare("UPDATE human_decisions SET body=?2 WHERE id=?1")?;
                for (id, body) in updates {
                    update.execute(params![id, body.to_string()])?;
                }
            }
            tx.commit()?;
        }

        if let Some(state @ ("MERGED" | "CLOSED")) = state {
            let reason = if state == "MERGED" {
                "pr_merged"
            } else {
                "pr_closed"
            };
            for id in to_resolve {
                self.resolve_need_id(&id, reason)?;
            }
        }

        // Compute `db_checked_at` using the exact same locally owned eligible
        // row predicate as `due_decision_prs` so replica timestamps from peers
        // never invalidate this host's poll-cadence cache entry.
        let (local_eligible_count, local_db_checked_at): (i64, Option<String>) =
            self.conn.query_row(
                &format!(
                    "SELECT COUNT(*), {DECISION_PR_LAST_CHECKED_AGG} FROM human_decisions d JOIN threads t ON t.id=d.thread_id WHERE json_extract(d.body,'$.prUrl')=?1 AND {LOCAL_ELIGIBLE_DECISION_PR_WHERE}"
                ),
                [&normalized],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;

        let mut polls = DECISION_PR_POLLS.lock();
        let cache_key = (self.host.clone(), normalized);
        if local_eligible_count == 0 && local_unresolved_pr_checked.is_empty() {
            polls.remove(&cache_key);
        } else if fetched {
            let entry = polls.entry(cache_key).or_insert_with(|| DecisionPrPoll {
                checked_at: now_dt,
                db_checked_at: local_db_checked_at.clone(),
                observed: HashMap::new(),
            });
            entry.checked_at = now_dt;
            entry.db_checked_at = local_db_checked_at;
            entry.observed.clear();
            for (need_id, pr_checked_at) in local_unresolved_pr_checked {
                entry.observed.insert(need_id, (now_dt, pr_checked_at));
            }
        }
        Ok(())
    }

    /// Local active threads whose open PRs are due a background refresh:
    /// deleted, retired, and peer-host threads are excluded, while locally
    /// attached PRs from a local delegated child under an active remote parent
    /// (`$.via`) remain polled here.
    pub(crate) fn pr_refresh_threads(&self, sweep: bool) -> Result<Vec<String>> {
        Ok(rows(
            &self.conn,
            "SELECT json_quote(p.thread_id) FROM prs p JOIN threads t ON t.id=p.thread_id WHERE json_extract(p.body,'$.state')='OPEN' AND json_extract(t.body,'$.deleted') IS NOT 1 AND json_extract(t.body,'$.placement')!='retired' AND (json_extract(t.body,'$.host') IN (SELECT host FROM local_host) OR EXISTS(SELECT 1 FROM threads v WHERE v.id=json_extract(p.body,'$.via') AND json_extract(v.body,'$.deleted') IS NOT 1 AND json_extract(v.body,'$.host') IN (SELECT host FROM local_host))) AND (?1 OR (json_extract(p.body,'$.mergeable')='UNKNOWN' AND julianday(json_extract(p.body,'$.unknownSince'))>julianday('now',?2))) GROUP BY p.thread_id",
            params![
                sweep,
                format!("-{} seconds", UNKNOWN_RETRY_WINDOW.num_seconds())
            ],
        )?
        .into_iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect())
    }

    fn due_decision_prs(&self) -> Result<Vec<(String, String, Option<String>)>> {
        let now = Utc::now();
        rows(
            &self.conn,
            &format!(
                "SELECT json_array(json_extract(d.body,'$.prUrl'),json_extract(d.body,'$.threadId'),{DECISION_PR_LAST_CHECKED_AGG},json_object('state',json_extract(d.body,'$.pr.state'),'mergeable',json_extract(d.body,'$.pr.mergeable'),'unknownSince',json_extract(d.body,'$.pr.unknownSince'))) FROM human_decisions d JOIN threads t ON t.id=d.thread_id WHERE {LOCAL_ELIGIBLE_DECISION_PR_WHERE} AND NOT EXISTS(SELECT 1 FROM prs p JOIN threads pt ON pt.id=p.thread_id WHERE lower(json_extract(p.body,'$.url'))=json_extract(d.body,'$.prUrl') AND json_extract(p.body,'$.state')='OPEN' AND json_extract(pt.body,'$.deleted') IS NOT 1 AND json_extract(pt.body,'$.placement')!='retired' AND (json_extract(pt.body,'$.host') IN (SELECT host FROM local_host) OR EXISTS(SELECT 1 FROM threads v WHERE v.id=json_extract(p.body,'$.via') AND json_extract(v.body,'$.deleted') IS NOT 1 AND json_extract(v.body,'$.host') IN (SELECT host FROM local_host)))) GROUP BY json_extract(d.body,'$.prUrl')"
            ),
            [],
        )?
        .into_iter()
        .filter_map(|need| {
            let url = match need[0].as_str().context("Decision PR URL missing") {
                Ok(url) => url.to_owned(),
                Err(error) => return Some(Err(error)),
            };
            let thread = match need[1].as_str().context("Decision thread missing") {
                Ok(thread) => thread.to_owned(),
                Err(error) => return Some(Err(error)),
            };
            let db_checked_at = need[2].as_str().map(str::to_owned);
            let effective =
                effective_decision_checked_at(&self.host, &url, db_checked_at.as_deref());
            let due = effective.is_none_or(|at| {
                now.signed_duration_since(at) >= refresh_interval(&need[3])
            });
            due.then_some(Ok((url, thread, db_checked_at)))
        })
        .collect()
    }

    /// The PR URL and declaring thread of each unresolved PR-linked need on
    /// this host whose PR the attached-PR refresh does not poll and is due a
    /// read (`refresh_interval`). A decision outlives its PR, so its PR stops
    /// being polled once a fetch succeeds and finds it merged or closed.
    #[cfg(test)]
    pub(crate) fn decision_prs_to_refresh(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .due_decision_prs()?
            .into_iter()
            .map(|(url, thread, _)| (url, thread))
            .collect())
    }

    /// Claims due decision PRs in memory for `refresh_decisions`, advancing
    /// their poll cadence without writing timestamp-only updates to
    /// `human_decisions` or the replicated change `log`.
    pub(crate) fn claim_decision_prs_to_refresh(&self) -> Result<Vec<(String, String)>> {
        let due = self.due_decision_prs()?;
        if due.is_empty() {
            return Ok(Vec::new());
        }
        let now = Utc::now();
        let mut polls = DECISION_PR_POLLS.lock();
        let mut claimed = Vec::with_capacity(due.len());
        for (url, thread, db_checked_at) in due {
            let entry = polls
                .entry((self.host.clone(), url.clone()))
                .or_insert_with(|| DecisionPrPoll {
                    checked_at: now,
                    db_checked_at: db_checked_at.clone(),
                    observed: HashMap::new(),
                });
            entry.checked_at = now;
            entry.db_checked_at = db_checked_at;
            claimed.push((url, thread));
        }
        Ok(claimed)
    }

    /// Records a failed decision-PR refresh on both matching unresolved
    /// decisions and any matching attached `prs` row, so a retired thread's
    /// previously green attachment cannot hide the newer failure.
    pub(crate) fn record_decision_pr_error(&self, url: &str, error: &str) -> Result<()> {
        let has_matching: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM human_decisions WHERE json_extract(body,'$.prUrl')=?1 AND json_extract(body,'$.resolved') IS NOT 1 AND thread_id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.deleted')=1))",
            [url],
            |row| row.get(0),
        )?;
        if !has_matching {
            return Ok(());
        }
        self.conn.execute(
            "UPDATE human_decisions SET body=json_set(body,'$.pr.error',?2) WHERE json_extract(body,'$.prUrl')=?1 AND json_extract(body,'$.resolved') IS NOT 1 AND json_extract(body,'$.pr') IS NOT NULL AND json_extract(body,'$.pr.error') IS NOT ?2 AND thread_id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.deleted')=1)",
            params![url, error],
        )?;
        self.conn.execute(
            "UPDATE prs SET body=json_set(body,'$.error',?2) WHERE lower(json_extract(body,'$.url'))=lower(?1) AND json_extract(body,'$.error') IS NOT ?2",
            params![url, error],
        )?;
        if let Some(normalized) = pr_url(url)
            && let Some(entry) = DECISION_PR_POLLS
                .lock()
                .get_mut(&(self.host.clone(), normalized))
        {
            entry.observed.clear();
        }
        Ok(())
    }
}

/// The brief IDs `text` names as `brief:<id>`, lowercase: the tokens the
/// desktop's `briefReferenceMatches` reads.
fn brief_refs(text: &str) -> Vec<String> {
    let text = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    text.match_indices("brief:")
        .filter(|&(at, _)| at == 0 || !word(bytes[at - 1]))
        .map(|(at, prefix)| {
            let start = at + prefix.len();
            let end = bytes[start..]
                .iter()
                .position(|&c| !word(c) && c != b'-')
                .map_or(bytes.len(), |len| start + len);
            text[start..end].to_owned()
        })
        .filter(|id| !id.is_empty())
        .collect()
}

pub(crate) const FAMILY_IDS_SQL: &str = "WITH RECURSIVE fam(id) AS (
    SELECT ?1
    UNION
    SELECT t.id FROM threads t INDEXED BY threads_parent
    JOIN fam f ON json_extract(t.body,'$.parent') = f.id
)
SELECT id FROM fam";

pub(crate) const LISTED_RESOLUTIONS_THREAD_SQL: &str = "SELECT body FROM human_decisions INDEXED BY human_decisions_resolved_thread WHERE thread_id=?1 AND json_extract(body,'$.resolved')=1 ORDER BY json_extract(body,'$.resolvedAt') DESC, rowid DESC LIMIT ?2";
pub(crate) const LISTED_RESOLUTIONS_ALL_SQL: &str = "SELECT body FROM human_decisions INDEXED BY human_decisions_resolved_at WHERE json_extract(body,'$.resolved')=1 ORDER BY json_extract(body,'$.resolvedAt') DESC, rowid DESC LIMIT ?1";

pub(crate) const RESOLVED_DECISIONS_THREAD_SQL: &str = "SELECT body FROM human_decisions INDEXED BY human_decisions_resolved_thread \
     WHERE thread_id=?1 \
       AND json_extract(body,'$.resolved')=1 \
       AND coalesce(json_extract(body,'$.declaredKind'),'decision')='decision' \
       AND json_extract(body,'$.declaredAction') IS NOT 1 \
     ORDER BY json_extract(body,'$.resolvedAt') DESC LIMIT 100";

pub(crate) const RESOLVED_DECISIONS_BRIEF_LINKED_SQL: &str = "SELECT d.body FROM brief_links bl \
     CROSS JOIN human_decisions d INDEXED BY human_decisions_question \
     CROSS JOIN threads t \
     WHERE bl.brief_id = ?1 \
       AND d.thread_id = bl.thread_id \
       AND json_extract(d.body,'$.questionId') = +bl.question_id \
       AND d.thread_id <> ?2 \
       AND t.id = d.thread_id \
       AND json_extract(t.body,'$.host') = ?3 \
       AND json_extract(d.body,'$.questionId') IS NOT NULL \
       AND json_extract(d.body,'$.resolved') = 1 \
       AND coalesce(json_extract(d.body,'$.declaredKind'),'decision') = 'decision' \
       AND json_extract(d.body,'$.declaredAction') IS NOT 1 \
     ORDER BY json_extract(d.body,'$.resolvedAt') DESC LIMIT 100";

pub(crate) const RESOLVED_DECISIONS_BRIEF_LEGACY_SQL: &str = "SELECT d.body FROM human_decisions d INDEXED BY human_decisions_resolved_legacy_no_question \
     CROSS JOIN threads t ON t.id = d.thread_id \
     WHERE d.thread_id <> ?1 \
       AND json_extract(d.body,'$.resolved') = 1 \
       AND json_extract(d.body,'$.questionId') IS NULL \
       AND coalesce(json_extract(d.body,'$.declaredKind'),'decision') = 'decision' \
       AND json_extract(d.body,'$.declaredAction') IS NOT 1 \
       AND json_extract(t.body,'$.host') = ?2 \
       AND d.body LIKE '%' || ?3 || '%' \
     ORDER BY json_extract(d.body,'$.resolvedAt') DESC LIMIT 100";

pub(crate) const RESOLVED_DECISIONS_HISTORICAL_ITEMS_SQL: &str = "SELECT body FROM items INDEXED BY items_questions \
     WHERE thread_id=?1 \
       AND json_extract(body,'$.kind')='question' \
       AND json_extract(body,'$.state')='resolved' \
       AND coalesce(json_extract(body,'$.request.blocking'), 0)=0 \
     ORDER BY seq DESC LIMIT 100";

pub(crate) const RESOLVED_DECISIONS_BRIEF_REPLACED_LINKS_SQL: &str = "SELECT json_object('thread', bl.thread_id, 'question', bl.question_id, 'card', json(bl.card)) \
     FROM brief_links bl \
     CROSS JOIN threads t ON t.id = bl.thread_id \
     WHERE bl.brief_id=?1 AND bl.thread_id<>?2 \
       AND json_extract(t.body,'$.host')=?3 \
     ORDER BY bl.rowid DESC LIMIT 100";

pub(crate) const BRIEF_LINKS_BACKFILL_CANDIDATES_SQL: &str = "SELECT json_object('threadId', thread_id, 'body', json(body)) \
     FROM human_decisions INDEXED BY human_decisions_brief_ref \
     WHERE body LIKE '%brief:%' \
       AND json_extract(body,'$.questionId') IS NOT NULL \
       AND coalesce(json_extract(body,'$.declaredKind'),'decision')='decision' \
       AND json_extract(body,'$.declaredAction') IS NOT 1";

/// Ensures every question-backed decision card mentioning `brief:` in
/// `human_decisions` has its `brief_links` entries present. Scans only the
/// sparse `human_decisions_brief_ref` partial index on open so pre-`brief_links`
/// cards, `declaration.context`-only mentions, and archives restored while
/// rolled back to an older binary are all repaired automatically on reopen.
fn backfill_brief_links(conn: &Connection) -> Result<()> {
    let cards = rows(conn, BRIEF_LINKS_BACKFILL_CANDIDATES_SQL, [])?;
    for row in cards {
        if let Some(tid) = row["threadId"].as_str() {
            link_briefs_if_missing(conn, &row["body"], tid)?;
        }
    }
    Ok(())
}

/// Records in `brief_links` each brief decision card `card` on `thread`
/// names, with the question it asks: the newest link per brief and question.
fn link_briefs(conn: &Connection, card: &Value, thread: &str) -> Result<()> {
    link_briefs_impl(conn, card, thread, true)
}

/// Like `link_briefs`, without overwriting an existing `(brief_id, question_id)`
/// link (used during one-time backfill and archive restore).
pub(crate) fn link_briefs_if_missing(conn: &Connection, card: &Value, thread: &str) -> Result<()> {
    link_briefs_impl(conn, card, thread, false)
}

fn link_briefs_impl(conn: &Connection, card: &Value, thread: &str, overwrite: bool) -> Result<()> {
    let Some(question_id) = card["questionId"].as_str() else {
        return Ok(());
    };
    let named = json!({"url": card["url"], "context": card["context"]}).to_string();
    let mut briefs: Vec<String> = [
        card.pointer("/url"),
        card.pointer("/context"),
        card.pointer("/declaration/context"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .flat_map(brief_refs)
    .collect();
    briefs.sort();
    briefs.dedup();
    let sql = if overwrite {
        "INSERT INTO brief_links VALUES(?1,?2,?3,?4) ON CONFLICT(brief_id,question_id) DO UPDATE SET thread_id=excluded.thread_id, card=excluded.card"
    } else {
        "INSERT OR IGNORE INTO brief_links VALUES(?1,?2,?3,?4)"
    };
    for brief in briefs {
        conn.execute(sql, params![brief, question_id, thread, named])?;
    }
    Ok(())
}

/// Whether `text` names `brief:<id>` by its full ID, ASCII case-insensitive.
fn names_brief(text: &str, id: &str) -> bool {
    brief_refs(text)
        .iter()
        .any(|named| named.eq_ignore_ascii_case(id))
}

/// The `decision:<thread>:replaced:<question>` entry for resolved question
/// item `q_item`, whose `human_decisions` row a re-declaration overwrote:
/// `None` unless an answer, a dismissal, or a Needs-you withdrawal resolved it.
fn replaced_question(q_item: &Value, thread: &str) -> Option<Value> {
    let qid = q_item["id"].as_str()?;
    let (resolution, answer) = if let Some(reason) = q_item["request"]["skipReason"].as_str() {
        if reason != "Needs you: replaced" && reason != "Needs you: resolved_by_thread" {
            return None;
        }
        ("resolved_by_thread", None)
    } else if q_item["request"]["dismissed"] == true {
        (
            "not answered",
            Some(json!({"selected": [], "text": "", "skipped": true})),
        )
    } else {
        let answer = q_item
            .pointer("/request/questions/0/answer")
            .filter(|v| v.is_object())?
            .clone();
        let resolution = if answer["skipped"] == true {
            "not answered"
        } else {
            "answered"
        };
        (resolution, Some(answer))
    };
    let mut synthetic = json!({
        "id": format!("decision:{thread}:replaced:{qid}"),
        "kind": "decision",
        "declaredKind": "decision",
        "dismissed": false,
        "version": qid,
        "title": q_item["text"].as_str().unwrap_or_default(),
        "threadId": thread,
        "questionId": qid,
        "itemId": qid,
        "resolved": true,
        "resolvedAt": q_item["doneAt"],
        "resolution": resolution,
        "question": q_item,
    });
    if let Some(answer) = answer {
        synthetic["answer"] = answer;
    }
    Some(synthetic)
}

fn extract_question_answer(item: &Value) -> Option<Value> {
    let request = item.get("request")?;
    if request["dismissed"] == true {
        return Some(json!({"selected": [], "text": "", "skipped": true}));
    }
    let questions = request.get("questions")?.as_array()?;
    if questions.len() != 1 {
        return None;
    }
    let answer = questions[0].get("answer").filter(|a| a.is_object())?;
    let selected: Vec<Value> = answer
        .get("selected")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let text = answer
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let skipped = answer["skipped"] == true;
    let mut obj = json!({
        "selected": selected,
        "text": text,
    });
    if skipped {
        obj["skipped"] = json!(true);
    }
    Some(obj)
}

pub(crate) fn resolve_need_row(
    conn: &Connection,
    need: &Value,
    reason: &str,
    now: &str,
) -> Result<Option<Value>> {
    writable(conn, need["threadId"].as_str().unwrap_or_default())?;
    conn.execute("UPDATE human_decisions SET body=json_set(body,'$.resolved',json('true'),'$.resolvedAt',?2,'$.resolution',?3) WHERE id=?1", params![need["id"].as_str(), now, reason])?;
    // A memory proposal's association is the open card's; a resolved card
    // — or a later card given the same identity — is not that proposal.
    // The resolved row keeps which memory it was about (`proposalOf`):
    // a card an older build rewrote names it nowhere else, and whether a
    // proposal ever had a card, and which, is read from there.
    conn.execute(
        "UPDATE human_decisions SET body=json_set(body,'$.proposalOf',(SELECT memory FROM memory_proposal_cards WHERE need_id=?1)) WHERE id=?1 AND EXISTS(SELECT 1 FROM memory_proposal_cards WHERE need_id=?1)",
        [need["id"].as_str()],
    )?;
    conn.execute(
        "DELETE FROM memory_proposal_cards WHERE need_id=?1",
        [need["id"].as_str()],
    )?;
    let mut changed_question = None;
    if let Some(question) = need["questionId"].as_str()
        && let Some(mut item) = rows(
            conn,
            "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND id=?2",
            params![need["threadId"].as_str(), question],
        )?
        .pop()
    {
        if item["state"] == "pending" {
            item["state"] = json!("resolved");
            item["doneAt"] = json!(now);
            item["request"]["skipReason"] = json!(format!("Needs you: {reason}"));
            if let Some(questions) = item["request"]["questions"].as_array_mut() {
                for question in questions {
                    question["answer"] = json!({"selected":[],"text":"","skipped":true});
                }
            }
            conn.execute(
                "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
                params![
                    now,
                    need["threadId"].as_str(),
                    json!({"kind":"item","threadId":need["threadId"],"item":item}).to_string()
                ],
            )?;
            conn.execute(
                "UPDATE items SET body=?3 WHERE thread_id=?1 AND id=?2",
                params![need["threadId"].as_str(), question, item.to_string()],
            )?;
        } else if matches!(reason, "answered" | "not answered")
            && let Some(answer) = extract_question_answer(&item)
        {
            conn.execute(
                "UPDATE human_decisions SET body=json_set(body,'$.answer',json(?2)) WHERE id=?1",
                params![need["id"].as_str(), answer.to_string()],
            )?;
        }
        changed_question = Some(item);
    }
    conn.execute("INSERT INTO journal(thread_id,kind,text,data) VALUES(?1,'resolved',?2,?3)", params![need["threadId"].as_str(), format!("Resolved Needs you item: {reason}"), json!({"id":need["id"],"title":need["title"],"url":need["url"],"prState":need["prState"],"number":need["url"].as_str().and_then(|url| crate::pr::parse_url(url).ok()).map(|repo| repo.number),"resolved":true,"resolution":reason,"actorKind":"system","actorThread":null}).to_string()])?;
    Ok(changed_question)
}

/// Reopens needs that the removed `expired` and `request_completed` sweeps
/// resolved in the last seven days, unless the user dismissed them. A
/// decision's question reopens only if that sweep skipped it, so an answered
/// question stays answered.
fn restore_dropped_decisions(conn: &Connection) -> Result<()> {
    let dropped = rows(
        conn,
        "SELECT body FROM human_decisions d WHERE json_extract(body,'$.resolved')=1
            AND json_extract(body,'$.resolution') IN ('expired','request_completed')
            AND julianday(json_extract(body,'$.resolvedAt'))>=julianday('now','-7 days')
            AND NOT EXISTS(SELECT 1 FROM dismissed_needs n WHERE n.id=d.id)",
        [],
    )?;
    for need in dropped {
        let id = need["id"].as_str().context("Need ID missing")?;
        let thread = need["threadId"].as_str().context("Need thread missing")?;
        let reason = need["resolution"]
            .as_str()
            .context("Need resolution missing")?;
        let restored = crate::store::atomically_conn(conn, "restore_dropped_decision", |tx| {
            if let Some(question) = need["questionId"].as_str() {
                let Some(mut item) = rows(
                    tx,
                    "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                    params![thread, question],
                )?
                .pop() else {
                    return Ok(false);
                };
                if item["state"] != "resolved"
                    || item["request"]["skipReason"] != json!(format!("Needs you: {reason}"))
                {
                    return Ok(false);
                }
                item["state"] = json!("pending");
                let body = item
                    .as_object_mut()
                    .context("Question item is not an object")?;
                body.remove("doneAt");
                let request = body["request"]
                    .as_object_mut()
                    .context("Question data is missing")?;
                request.remove("skipReason");
                for question in request
                    .get_mut("questions")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    if let Some(question) = question.as_object_mut() {
                        question.remove("answer");
                    }
                }
                tx.execute(
                    "INSERT INTO events(at,thread_id,body) VALUES(strftime('%Y-%m-%dT%H:%M:%fZ','now'),?1,?2)",
                    params![
                        thread,
                        json!({"kind":"item","threadId":thread,"item":item}).to_string()
                    ],
                )?;
                tx.execute(
                    "UPDATE items SET body=?3 WHERE thread_id=?1 AND id=?2",
                    params![thread, question, item.to_string()],
                )?;
            }
            tx.execute(
                "UPDATE human_decisions SET body=json_remove(body,'$.resolved','$.resolvedAt','$.resolution','$.answer') WHERE id=?1",
                [id],
            )?;
            Ok(true)
        })?;
        if restored {
            tracing::info!(%id, %thread, %reason, "restored a Needs you item the removed sweep resolved");
        }
    }
    Ok(())
}

/// Publishes Needs you. A call made while another is publishing leaves the
/// publisher to run once more, so bursts cost one listing each round.
pub fn emit(core: &Core) -> Result<()> {
    let state = &core.state;
    state.needs_stale.store(true, Ordering::SeqCst);
    while state.needs_stale.load(Ordering::SeqCst) {
        let Some(_publishing) = state.needs_publisher.try_lock() else {
            return Ok(());
        };
        if state.needs_stale.swap(false, Ordering::SeqCst) {
            publish(core)?;
        }
    }
    Ok(())
}

/// `Store::reconcile_needs`, asked first on a reader: the writer is taken
/// only when a need's question settled, which most calls find none of, and
/// then reconciles from its own read, since a need can be declared again
/// between the two.
pub(crate) fn reconcile(core: &Core) -> Result<()> {
    if core.state.reader.lock().settled_needs()?.is_empty() {
        return Ok(());
    }
    core.state.store.lock().reconcile_needs()
}

fn publish(core: &Core) -> Result<()> {
    reconcile(core)?;
    let questions = std::mem::take(&mut *core.state.store.lock().needs_outbox.borrow_mut());
    let needs = core.state.reader.lock().listed_needs(None)?;
    for ((thread, _), item) in questions {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":thread,"item":item}),
        )?;
    }
    let needs = crate::peers::merged_needs(core, json!(needs));
    if !changed(core, &needs) {
        return Ok(());
    }
    core.emit("river-pilot-needs-human", needs)
}

/// Records `needs` as the list windows and peers last got, and whether it
/// differs from the one before.
fn changed(core: &Core, needs: &Value) -> bool {
    let mut hasher = std::hash::DefaultHasher::new();
    needs.to_string().hash(&mut hasher);
    let hash = Some(hasher.finish());
    let mut published = core.state.needs_published.lock();
    let changed = *published != hash;
    *published = hash;
    changed
}

/// A list relayed from a peer reached the windows but not the other peers,
/// so the next publication is sent whatever it holds.
pub(crate) fn relayed(core: &Core) {
    *core.state.needs_published.lock() = None;
}

pub async fn publish_periodically(core: &Core, period: Duration) {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        relayed(core);
        if let Err(error) = emit(core) {
            tracing::error!(error = format!("{error:#}"), "publishing needs-you update");
        }
    }
}

pub async fn refresh_decisions(core: &Core) -> Result<()> {
    let decisions = core.state.store.lock().claim_decision_prs_to_refresh()?;
    if decisions.is_empty() {
        return Ok(());
    }
    let results =
        futures_util::future::join_all(decisions.into_iter().map(|(url, thread)| async move {
            if let Err(error) =
                crate::workflow::execute(core, &thread, "pr_status", json!({"url": url}), false)
                    .await
            {
                core.state
                    .store
                    .lock()
                    .record_decision_pr_error(url.as_str(), &format!("{error:#}"))?;
                tracing::warn!(%url, error = format!("{error:#}"), "refreshing needs-you decision PR");
            }
            Ok::<(), anyhow::Error>(())
        }))
        .await;
    for result in results {
        result?;
    }
    Ok(())
}

/// Whether `candidate` (from `prs`) is at least as fresh as `current` (from
/// `human_decisions.pr`), taking any in-memory `current_observed` timestamp
/// into account, so a fresher decision-PR refresh is not hidden by a stale
/// attached-PR row on an unrelated retired thread.
fn is_newer_pr_at(
    candidate: &Value,
    current: Option<&Value>,
    current_observed: Option<DateTime<Utc>>,
) -> bool {
    let Some(current) = current else {
        return true;
    };
    let parsed = |value: &Value| value["lastCheckedAt"].as_str().and_then(parse_utc);
    let current_at = match (parsed(current), current_observed) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    match (parsed(candidate), current_at) {
        (Some(candidate_at), Some(current_at)) => candidate_at >= current_at,
        (_, None) => true,
        (None, Some(_)) => false,
    }
}
