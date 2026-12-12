use anyhow::Result;
use serde_json::{Value, json};

use crate::{needs_human::NeedsHuman, redact, store::Store};

pub const ROW_LIMIT: usize = 200;
const TITLE_LIMIT: usize = 500;
const LINE_LIMIT: usize = 1000;
const BODY_LIMIT: usize = 8000;

/// This host's Needs you list for the phone: every open or dismissed item
/// of a thread it owns, as `needs_human::NeedsHuman` lists them, with each
/// text redacted and then cut to a length a card shows. Open items come
/// first, then dismissed ones, each oldest first, so the cut to `ROW_LIMIT`
/// drops what the user already put aside before anything that still waits.
/// `total` counts the items before the cut. A decision's question is named
/// by `questionId`; the phone holds the item, which its `snapshot` carries
/// while the question is pending.
pub fn read(store: &Store) -> Result<Value> {
    let needs = store.listed_needs(None)?;
    Ok(format_rows(&needs))
}

/// Formats `needs` for a phone: open items first, then dismissed items, clipped
/// to `ROW_LIMIT` and redacted.
pub(crate) fn format_rows(needs: &[NeedsHuman]) -> Value {
    let total = needs.len();
    let (open, dismissed): (Vec<_>, Vec<_>) = needs.iter().partition(|need| !need.dismissed);
    let rows: Vec<Value> = open
        .into_iter()
        .chain(dismissed)
        .take(ROW_LIMIT)
        .map(row)
        .collect();
    let mut result = json!({"needs": rows, "total": total});
    redact::value(&mut result);
    result
}

fn row(need: &NeedsHuman) -> Value {
    let clipped =
        |text: &Option<String>, limit: usize| text.as_deref().map(|text| clip(text, limit));
    let mut row = json!({
        "id": need.id,
        "kind": need.kind,
        "title": clip(&need.title, TITLE_LIMIT),
        "url": need.url,
        "threadId": need.thread_id,
        "threadTitle": clip(&need.thread_title, 240),
        "since": need.since,
        "dismissed": need.dismissed,
        "version": need.version,
        "legacy": need.legacy,
        "retired": need.retired,
        "memory": need.memory.is_some(),
    });
    let source = if need.recommendations.is_empty() {
        need.recommendation.as_slice()
    } else {
        need.recommendations.as_slice()
    };
    let recommendations: Vec<String> = source.iter().map(|text| clip(text, LINE_LIMIT)).collect();
    let optional = [
        ("declaredKind", json!(need.declared_kind)),
        ("itemId", json!(need.item_id)),
        ("action", json!(need.action)),
        (
            "questionId",
            need.question
                .as_ref()
                .map_or(Value::Null, |item| item["id"].clone()),
        ),
        ("blockedOn", json!(clipped(&need.blocked_on, LINE_LIMIT))),
        ("context", json!(clipped(&need.context, BODY_LIMIT))),
        (
            "recommendation",
            json!(clipped(&need.recommendation, LINE_LIMIT)),
        ),
        (
            "recommendations",
            if recommendations.is_empty() {
                Value::Null
            } else {
                json!(recommendations)
            },
        ),
        ("priority", json!(need.priority)),
        ("body", json!(clipped(&need.body, BODY_LIMIT))),
        ("due", json!(need.due)),
        ("pr", need.pr.as_ref().map_or(Value::Null, pr)),
    ];
    for (field, value) in optional {
        if !value.is_null() {
            row[field] = value;
        }
    }
    row
}

/// The fields of a need's pull request a card shows.
fn pr(pr: &Value) -> Value {
    json!({
        "url": pr["url"], "number": pr["number"], "title": clip(pr["title"].as_str().unwrap_or_default(), TITLE_LIMIT),
        "state": pr["state"], "isDraft": pr["isDraft"], "checks": pr["checks"],
        "reviewDecision": pr["reviewDecision"], "readyToMerge": pr["readyToMerge"],
    })
}

/// `text` redacted, then cut to `limit` characters. In that order: a cut
/// can drop the part of a secret its pattern is recognized by and keep the
/// rest, which the pass over the whole result would then let through.
fn clip(text: &str, limit: usize) -> String {
    let redacted = redact::text(text);
    redacted
        .as_deref()
        .unwrap_or(text)
        .chars()
        .take(limit)
        .collect()
}
