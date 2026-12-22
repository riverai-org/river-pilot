//! Thread-scoped Answers & Questions index and synced per-answer ack state.
//!
//! Maintains a small local-only projection (`thread_answers_items` +
//! `thread_answers_through`, both in `log::LOCAL`) tracked by `(through, moves,
//! generation)` against `log` and `items_moved` (matching `turn_rows.rs`, so
//! streaming `running -> running` updates that `log` suppresses never trigger
//! false rescans). Backfills run off the main store lock in bounded windows
//! serialized per `(host, thread_id)` so cold backfills never block unrelated
//! warm threads, and interaction-path reads and `Ack all` stay O(answers)
//! without full-table scans or blocking startup indexes over `items`.
//!
//! Ack state lives as an additive optional `unacked` boolean inside
//! `items.body` JSON so mutations automatically replicate through the existing
//! `items` change log (`log::TABLES`) and live-tail into open windows via
//! `rowsStore`, while older desktop, phone, and daemon builds ignore the
//! unknown field safely.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, LazyLock, Weak},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{debug, info};

use crate::{
    action::Actor,
    app::Core,
    link::LINK_ERROR,
    log,
    model::Question,
    peers::Peer,
    session::{CallPolicy, Request},
    store::Store,
};

/// Default maximum entries returned per `thread_answers` page.
pub const DEFAULT_LIMIT: usize = 50;
/// Upper bound on entries returned in one `thread_answers` call.
pub const MAX_LIMIT: usize = 200;
/// Bounded window of raw `items` read per reader hold during initial thread backfill.
const BACKFILL_READ_WINDOW: i64 = 500;
/// Rows written to `thread_answers_items` per hold of the store lock.
const INDEX_WRITE_BATCH: usize = 64;
/// Unacked answers mutated per hold of the store lock during `Ack all`.
const ACK_WRITE_BATCH: usize = 64;
/// Brief pause between multi-chunk write holds so interactive writes stay unblocked.
const CHUNK_PAUSE: Duration = Duration::from_millis(5);
/// Maximum legacy `TranscriptPage` RPCs fetched per read from an online pre-capability peer.
const LEGACY_PEER_MAX_PAGES: usize = 6;
/// Maximum off-lock catch-up retries when a concurrent write lands before a read/ack snapshot.
const STALE_RETRIES: usize = 4;
/// Maximum characters projected for an answer body in SQL.
const MAX_TEXT_CHARS: i64 = 8_192;
/// Maximum characters projected for a paired question excerpt.
const MAX_QUESTION_CHARS: usize = 2_048;

type ThreadLockMap = parking_lot::Mutex<HashMap<(String, String), Weak<parking_lot::Mutex<()>>>>;

/// Per-`(host, thread_id)` indexing locks so concurrent catch-up calls for the
/// same thread serialize without ever blocking unrelated threads or cores.
static THREAD_LOCKS: LazyLock<ThreadLockMap> =
    LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

pub(crate) fn thread_index_lock(host: &str, thread_id: &str) -> Arc<parking_lot::Mutex<()>> {
    let mut map = THREAD_LOCKS.lock();
    let key = (host.to_owned(), thread_id.to_owned());
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    if map.len() > 64 {
        map.retain(|_, weak| weak.strong_count() > 0);
    }
    let lock = Arc::new(parking_lot::Mutex::new(()));
    map.insert(key, Arc::downgrade(&lock));
    lock
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadAnswerKind {
    Answer,
    UserQuestion,
    AgentQuestion,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThreadAnswerSource {
    Reply,
    NotifyUser,
    Decision,
    InProgress,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAnswerEntry {
    /// Stable transcript item ID (used for click-to-scroll and acking).
    pub id: String,
    pub seq: i64,
    pub kind: ThreadAnswerKind,
    pub source: ThreadAnswerSource,
    /// RFC3339 timestamp of the item (`doneAt` fallback `at`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Transcript item ID of the paired question (user prompt or agent question).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_item_id: Option<String>,
    /// Paired question text (user prompt or agent `ask_question` prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    /// Answer body (or user's recorded answer summary for resolved decisions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// True when the answer text exceeded the SQL projection limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// True when the item supports ack/un-ack (`kind == Answer`).
    pub ackable: bool,
    /// True when acknowledged (pre-upgrade items without `unacked == true` default to acked).
    pub acked: bool,
    /// True for an open `ask_question` card or unanswered in-flight user question.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// Raw daemon `unacked` field on the item (`None` for pre-upgrade items).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_unacked: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAnswersReply {
    pub entries: Vec<ThreadAnswerEntry>,
    pub total_answers: usize,
    pub unacked_count: usize,
    pub total_questions: usize,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_seq: Option<i64>,
    /// True when `total_answers` / `unacked_count` / `total_questions` reflect
    /// only the returned entries of a bounded legacy transcript scan (e.g. an
    /// online pre-capability peer with older pages) rather than authoritative
    /// thread-wide totals.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub counts_partial: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerAckUpdate {
    pub id: String,
    pub acked: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAnswerAcks {
    #[serde(default)]
    pub updates: Vec<AnswerAckUpdate>,
    #[serde(default)]
    pub ack_all: bool,
    #[serde(default)]
    pub local: bool,
}

#[derive(Clone, Debug, Default)]
pub struct AnswerAckBatchOutcome {
    pub updated: Vec<Value>,
    pub failed: Vec<Value>,
    pub changed: bool,
    pub total_answers: usize,
    pub unacked_count: usize,
    /// False when the projection became stale concurrently before this chunk ran,
    /// signaling the caller to run `catch_up` off-lock and refresh counts.
    pub counts_authoritative: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IndexedRow {
    item_id: String,
    seq: i64,
    kind: String,
    eligible: bool,
    unacked: bool,
    paired_user_id: Option<String>,
    extra_paired_ids: Option<String>,
}

#[derive(Clone, Debug)]
struct Watermark {
    through: i64,
    moves: i64,
    generation: String,
}

struct ClassifyRow {
    id: String,
    seq: i64,
    kind: String,
    state: String,
    display: Option<String>,
    from: Option<String>,
    to: Option<String>,
    reply: bool,
    notification: bool,
    scheduled: bool,
    answers: Option<String>,
    reply_to: Option<String>,
    answer_to: Option<String>,
    interrupted_at: Option<String>,
    unacked: Option<bool>,
    msg_type: Option<String>,
    has_text: bool,
    dismissed: bool,
}

struct RawRow {
    id: String,
    seq: i64,
    kind: String,
    state: String,
    display: Option<String>,
    at: Option<String>,
    done_at: Option<String>,
    from: Option<String>,
    to: Option<String>,
    reply: bool,
    notification: bool,
    scheduled: bool,
    answers: Option<String>,
    reply_to: Option<String>,
    answer_to: Option<String>,
    interrupted_at: Option<String>,
    unacked: Option<bool>,
    msg_type: Option<String>,
    text: String,
    text_truncated: bool,
    questions_json: Option<String>,
    dismissed: bool,
    skip_reason: Option<String>,
}

fn is_human_user_prompt(row: &RawRow) -> bool {
    row.kind == "user"
        && row.from.is_none()
        && !row.scheduled
        && row.interrupted_at.is_none()
        && row.answer_to.is_none()
        && matches!(row.msg_type.as_deref(), None | Some("text"))
        && !row.text.trim().is_empty()
}

fn is_human_user_prompt_classify(row: &ClassifyRow) -> bool {
    row.kind == "user"
        && row.from.is_none()
        && !row.scheduled
        && row.interrupted_at.is_none()
        && row.answer_to.is_none()
        && matches!(row.msg_type.as_deref(), None | Some("text"))
        && row.has_text
}

fn is_human_answer(row: &RawRow) -> bool {
    row.kind == "assistant"
        && row.state == "complete"
        && row.display.as_deref() != Some("background")
        && row.to.is_none()
        && (row.reply || row.notification)
        && !row.text.trim().is_empty()
}

fn is_human_answer_classify(row: &ClassifyRow) -> bool {
    row.kind == "assistant"
        && row.state == "complete"
        && row.display.as_deref() != Some("background")
        && row.to.is_none()
        && (row.reply || row.notification)
        && row.has_text
}

fn is_eligible_answer_json(body: &Value) -> bool {
    body["kind"].as_str() == Some("assistant")
        && body["state"].as_str() == Some("complete")
        && body["display"].as_str() != Some("background")
        && body["to"].is_null()
        && (body["reply"].as_bool() == Some(true) || body["notification"].as_bool() == Some(true))
        && body["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn parse_answer_ids(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    if raw.starts_with('[')
        && let Ok(list) = serde_json::from_str::<Vec<String>>(raw)
    {
        return list
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
    }
    vec![raw.to_owned()]
}

fn format_question_card(
    row: &RawRow,
    answer_by_question: &HashMap<String, String>,
) -> (Option<String>, Option<String>) {
    let parsed: Vec<Question> = row
        .questions_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();

    let prompt = if !parsed.is_empty() {
        let joined: Vec<&str> = parsed
            .iter()
            .map(|q| q.question.trim())
            .filter(|q| !q.is_empty())
            .collect();
        if !joined.is_empty() {
            Some(truncate_chars(&joined.join(" · "), MAX_QUESTION_CHARS))
        } else {
            let fallback = row.text.trim();
            (!fallback.is_empty()).then(|| truncate_chars(fallback, MAX_QUESTION_CHARS))
        }
    } else {
        let fallback = row.text.trim();
        (!fallback.is_empty()).then(|| truncate_chars(fallback, MAX_QUESTION_CHARS))
    };

    let pending = row.state == "pending";
    if pending {
        let opts: Vec<&str> = parsed
            .first()
            .map(|q| {
                q.options
                    .iter()
                    .map(String::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let summary = if !opts.is_empty() {
            Some(format!("Options: {}", opts.join(" · ")))
        } else {
            None
        };
        return (prompt, summary);
    }

    let mut answers = Vec::new();
    for q in &parsed {
        if let Some(ans) = &q.answer {
            if ans.skipped {
                answers.push("Skipped".to_owned());
                continue;
            }
            let mut parts: Vec<String> = ans
                .selected
                .iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            let text = ans.text.trim();
            if !text.is_empty() {
                parts.push(text.to_owned());
            }
            if !parts.is_empty() {
                answers.push(parts.join(" · "));
            }
        }
    }

    let summary = if !answers.is_empty() {
        Some(answers.join(" · "))
    } else if let Some(reason) = row
        .skip_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(reason.to_owned())
    } else {
        answer_by_question
            .get(&row.id)
            .map(|text| truncate_chars(text, MAX_QUESTION_CHARS))
    };

    (prompt, summary)
}

fn is_unknown_operation(error: &str, operation: &str) -> bool {
    let suffix = format!(" operation: {operation}");
    error.split("Unknown ").skip(1).any(|tail| {
        let Some(pos) = tail.find(&suffix) else {
            return false;
        };
        let prefix = &tail[..pos];
        if prefix.is_empty()
            || !prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'_' || b == b'-')
        {
            return false;
        }
        let rest = &tail[pos + suffix.len()..];
        rest.chars()
            .next()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
    })
}

fn load_request_input_map(conn: &Connection, thread_id: &str) -> Result<HashMap<String, String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT
            id,
            json_extract(body,'$.inputId'),
            json_extract(body,'$.completionReplyId'),
            json_extract(body,'$.notificationId')
         FROM requests
         WHERE thread_id=?1
           AND (json_extract(body,'$.completionReplyId') IS NOT NULL
                OR json_extract(body,'$.notificationId') IS NOT NULL)",
    )?;
    let mut map: HashMap<String, String> = HashMap::new();
    let rows = stmt.query_map([thread_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows {
        let (req_id, input_id, completion_reply_id, notification_id) = row?;
        let qid = input_id.filter(|s| !s.is_empty()).unwrap_or(req_id);
        if let Some(reply_id) = completion_reply_id.filter(|s| !s.is_empty()) {
            map.entry(reply_id).or_insert_with(|| qid.clone());
        }
        if let Some(notif_id) = notification_id.filter(|s| !s.is_empty()) {
            map.entry(notif_id).or_insert(qid);
        }
    }
    Ok(map)
}

fn current_watermark(conn: &Connection, thread_id: &str) -> Result<Watermark> {
    let through = log::head(conn)?.0;
    let moves: i64 = conn.query_row(
        "SELECT coalesce((SELECT moves FROM items_moved WHERE thread_id=?1), 0)",
        [thread_id],
        |row| row.get(0),
    )?;
    let generation: String = conn.query_row(
        "SELECT coalesce((SELECT generation FROM log_self WHERE singleton=1), '')",
        [],
        |row| row.get(0),
    )?;
    Ok(Watermark {
        through,
        moves,
        generation,
    })
}

fn saved_watermark(conn: &Connection, thread_id: &str) -> Result<Option<Watermark>> {
    Ok(conn
        .query_row(
            "SELECT through, moves, generation FROM thread_answers_through WHERE thread_id=?1",
            [thread_id],
            |row| {
                Ok(Watermark {
                    through: row.get(0)?,
                    moves: row.get(1)?,
                    generation: row.get(2)?,
                })
            },
        )
        .optional()?)
}

fn has_index_for_generation(conn: &Connection, thread_id: &str) -> Result<bool> {
    let Some(saved) = saved_watermark(conn, thread_id)? else {
        return Ok(false);
    };
    let generation: String = conn.query_row(
        "SELECT coalesce((SELECT generation FROM log_self WHERE singleton=1), '')",
        [],
        |row| row.get(0),
    )?;
    Ok(saved.generation == generation)
}

/// Fast O(1) currency check aligned with `log.rs`'s streaming suppression:
/// running-to-running streaming updates neither append to `log` nor change
/// `items_moved.moves`, so the projection stays current during streaming.
pub(crate) fn is_index_current(conn: &Connection, thread_id: &str) -> Result<bool> {
    let Some(saved) = saved_watermark(conn, thread_id)? else {
        return Ok(false);
    };
    let current = current_watermark(conn, thread_id)?;
    if saved.generation != current.generation || saved.moves != current.moves {
        return Ok(false);
    }
    if saved.through >= current.through {
        return Ok(true);
    }
    if !log::holds(conn, &saved.generation, saved.through, current.through)? {
        return Ok(false);
    }
    let has_item_changes: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM log
            WHERE thread_id=?1 AND tbl='items' AND seq>?2 AND seq<=?3
         )",
        params![thread_id, saved.through, current.through],
        |r| r.get(0),
    )?;
    Ok(!has_item_changes)
}

fn is_valid_user_prompt_item(conn: &Connection, thread_id: &str, item_id: &str) -> Result<bool> {
    let valid: Option<bool> = conn
        .query_row(
            "SELECT
                json_extract(body,'$.from'),
                coalesce(json_extract(body,'$.scheduled'),0),
                json_extract(body,'$.interruptedAt'),
                json_extract(body,'$.answerTo'),
                json_extract(body,'$.message.type'),
                trim(coalesce(json_extract(body,'$.text'),''))!=''
             FROM items
             WHERE thread_id=?1 AND id=?2 AND json_valid(body) AND json_extract(body,'$.kind')='user'",
            params![thread_id, item_id],
            |row| {
                let from: Option<String> = row.get(0)?;
                let scheduled: i64 = row.get(1)?;
                let interrupted: Option<String> = row.get(2)?;
                let answer_to: Option<String> = row.get(3)?;
                let msg_type: Option<String> = row.get(4)?;
                let has_text: i64 = row.get(5)?;
                Ok(from.is_none()
                    && scheduled == 0
                    && interrupted.is_none()
                    && answer_to.is_none()
                    && matches!(msg_type.as_deref(), None | Some("text"))
                    && has_text != 0)
            },
        )
        .optional()?;
    Ok(valid.unwrap_or(false))
}

fn classify_row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClassifyRow> {
    Ok(ClassifyRow {
        id: row.get(0)?,
        seq: row.get(1)?,
        kind: row.get(2)?,
        state: row.get(3)?,
        display: row.get(4)?,
        from: row.get(5)?,
        to: row.get(6)?,
        reply: row.get::<_, i64>(7)? != 0,
        notification: row.get::<_, i64>(8)? != 0,
        scheduled: row.get::<_, i64>(9)? != 0,
        answers: row.get(10)?,
        reply_to: row.get(11)?,
        answer_to: row.get(12)?,
        interrupted_at: row.get(13)?,
        unacked: row.get::<_, Option<i64>>(14)?.map(|v| v != 0),
        msg_type: row.get(15)?,
        has_text: row.get::<_, i64>(16)? != 0,
        dismissed: row.get::<_, i64>(17)? != 0,
    })
}

const CLASSIFY_SELECT_COLUMNS: &str = "
    id,
    seq,
    coalesce(json_extract(body,'$.kind'),''),
    coalesce(json_extract(body,'$.state'),''),
    json_extract(body,'$.display'),
    json_extract(body,'$.from'),
    json_extract(body,'$.to'),
    coalesce(json_extract(body,'$.reply'),0),
    coalesce(json_extract(body,'$.notification'),0),
    coalesce(json_extract(body,'$.scheduled'),0),
    json_extract(body,'$.answers'),
    json_extract(body,'$.replyTo'),
    json_extract(body,'$.answerTo'),
    json_extract(body,'$.interruptedAt'),
    CASE json_type(body,'$.unacked')
        WHEN 'true' THEN 1
        WHEN 'false' THEN 0
        ELSE NULL
    END,
    json_extract(body,'$.message.type'),
    trim(coalesce(json_extract(body,'$.text'),''))!='',
    CASE WHEN json_extract(body,'$.kind')='question'
         THEN coalesce(json_extract(body,'$.request.dismissed'),0)
         ELSE 0 END";

fn pair_answer_ids(
    conn: &Connection,
    thread_id: &str,
    row: &ClassifyRow,
    request_input_by_reply: &HashMap<String, String>,
    fallback_last_user_id: Option<&str>,
    known_user_ids: &mut HashMap<String, bool>,
) -> Result<(Option<String>, Option<String>)> {
    let mut check_user = |qid: &str| -> Result<bool> {
        if let Some(&valid) = known_user_ids.get(qid) {
            return Ok(valid);
        }
        let valid = is_valid_user_prompt_item(conn, thread_id, qid)?;
        known_user_ids.insert(qid.to_owned(), valid);
        Ok(valid)
    };

    let answer_ids = parse_answer_ids(row.answers.as_deref());
    let mut explicit_valid = Vec::new();
    for qid in answer_ids {
        if check_user(&qid)? {
            explicit_valid.push(qid);
        }
    }
    if explicit_valid.is_empty()
        && let Some(qid) = row
            .reply_to
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| request_input_by_reply.get(&row.id).map(String::as_str))
        && check_user(qid)?
    {
        explicit_valid.push(qid.to_owned());
    }

    if !explicit_valid.is_empty() {
        let primary = explicit_valid[0].clone();
        let extra = if explicit_valid.len() > 1 {
            Some(format!(",{},", explicit_valid[1..].join(",")))
        } else {
            None
        };
        return Ok((Some(primary), extra));
    }

    if row.reply {
        if let Some(last) = fallback_last_user_id {
            return Ok((Some(last.to_owned()), None));
        }
        let prev: Option<String> = conn
            .query_row(
                "SELECT item_id FROM thread_answers_items INDEXED BY thread_answers_items_seq
                 WHERE thread_id=?1 AND kind='user' AND seq<?2
                 ORDER BY seq DESC LIMIT 1",
                params![thread_id, row.seq],
                |r| r.get(0),
            )
            .optional()?;
        return Ok((prev, None));
    }

    Ok((None, None))
}

fn classify_to_indexed(
    conn: &Connection,
    thread_id: &str,
    row: &ClassifyRow,
    request_input_by_reply: &HashMap<String, String>,
    fallback_last_user_id: Option<&str>,
    known_user_ids: &mut HashMap<String, bool>,
) -> Result<Option<IndexedRow>> {
    if is_human_user_prompt_classify(row) {
        known_user_ids.insert(row.id.clone(), true);
        return Ok(Some(IndexedRow {
            item_id: row.id.clone(),
            seq: row.seq,
            kind: "user".to_owned(),
            eligible: false,
            unacked: false,
            paired_user_id: None,
            extra_paired_ids: None,
        }));
    }
    if is_human_answer_classify(row) {
        let (paired_user_id, extra_paired_ids) = pair_answer_ids(
            conn,
            thread_id,
            row,
            request_input_by_reply,
            fallback_last_user_id,
            known_user_ids,
        )?;
        return Ok(Some(IndexedRow {
            item_id: row.id.clone(),
            seq: row.seq,
            kind: "assistant".to_owned(),
            eligible: true,
            unacked: row.unacked == Some(true),
            paired_user_id,
            extra_paired_ids,
        }));
    }
    if row.kind == "question" && !row.dismissed {
        return Ok(Some(IndexedRow {
            item_id: row.id.clone(),
            seq: row.seq,
            kind: "question".to_owned(),
            eligible: false,
            unacked: false,
            paired_user_id: None,
            extra_paired_ids: None,
        }));
    }
    if row.kind == "user"
        && row.has_text
        && let Some(qid) = row.answer_to.as_deref().filter(|s| !s.is_empty())
    {
        return Ok(Some(IndexedRow {
            item_id: row.id.clone(),
            seq: row.seq,
            kind: "question_answer".to_owned(),
            eligible: false,
            unacked: false,
            paired_user_id: Some(qid.to_owned()),
            extra_paired_ids: None,
        }));
    }
    Ok(None)
}

enum IndexDelta {
    Put(IndexedRow),
    Delete(String),
}

enum CatchUpPlan {
    Current,
    Incremental {
        deltas: Vec<IndexDelta>,
        watermark: Watermark,
    },
    FullRescan,
}

fn plan_incremental(conn: &Connection, thread_id: &str) -> Result<CatchUpPlan> {
    let current = current_watermark(conn, thread_id)?;
    let Some(saved) = saved_watermark(conn, thread_id)? else {
        return Ok(CatchUpPlan::FullRescan);
    };
    if saved.generation != current.generation || saved.moves != current.moves {
        return Ok(CatchUpPlan::FullRescan);
    }
    if saved.through >= current.through {
        return Ok(CatchUpPlan::Current);
    }
    if !log::holds(conn, &saved.generation, saved.through, current.through)? {
        return Ok(CatchUpPlan::FullRescan);
    }

    let changed_ids: Vec<String> = {
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT json_extract(key,'$[1]')
             FROM log
             WHERE thread_id=?1 AND tbl='items' AND seq>?2 AND seq<=?3",
        )?;
        stmt.query_map(params![thread_id, saved.through, current.through], |row| {
            row.get::<_, Option<String>>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect()
    };

    if changed_ids.is_empty() {
        // Other threads wrote to `log`, or this thread only had streaming updates
        // suppressed by `log.rs` — nothing conversational changed for `thread_id`.
        return Ok(CatchUpPlan::Current);
    }

    let request_input_by_reply = load_request_input_map(conn, thread_id)?;
    let mut known_user_ids: HashMap<String, bool> = HashMap::new();
    let mut raw_rows: Vec<(String, Option<ClassifyRow>)> = Vec::with_capacity(changed_ids.len());
    let sql = format!(
        "SELECT {CLASSIFY_SELECT_COLUMNS} FROM items WHERE thread_id=?1 AND id=?2 AND json_valid(body)"
    );
    let mut lookup = conn.prepare_cached(&sql)?;
    for id in changed_ids {
        let row = lookup
            .query_row(params![thread_id, id], classify_row_from_sql)
            .optional()?;
        if row.is_none() {
            let was_user: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM thread_answers_items WHERE thread_id=?1 AND item_id=?2 AND kind='user')",
                params![thread_id, id],
                |r| r.get(0),
            )?;
            if was_user {
                return Ok(CatchUpPlan::FullRescan);
            }
        }
        raw_rows.push((id, row));
    }

    raw_rows.sort_by_key(|(_, row)| row.as_ref().map_or(i64::MIN, |r| r.seq));

    let mut deltas = Vec::with_capacity(raw_rows.len());
    let mut last_new_user: Option<(i64, String)> = None;
    for (id, row) in raw_rows {
        let Some(row) = row else {
            deltas.push(IndexDelta::Delete(id));
            continue;
        };
        let fallback_user = last_new_user
            .as_ref()
            .filter(|(seq, _)| *seq < row.seq)
            .map(|(_, uid)| uid.as_str());
        if let Some(indexed) = classify_to_indexed(
            conn,
            thread_id,
            &row,
            &request_input_by_reply,
            fallback_user,
            &mut known_user_ids,
        )? {
            if indexed.kind == "user" {
                last_new_user = Some((indexed.seq, indexed.item_id.clone()));
            }
            deltas.push(IndexDelta::Put(indexed));
        } else {
            deltas.push(IndexDelta::Delete(id));
        }
    }

    Ok(CatchUpPlan::Incremental {
        deltas,
        watermark: current,
    })
}

fn scan_full_windowed(
    read_conn: impl Fn(&mut dyn FnMut(&Connection) -> Result<()>) -> Result<()>,
    thread_id: &str,
) -> Result<(Vec<IndexedRow>, Watermark)> {
    let mut start_wm: Option<Watermark> = None;
    let mut request_input_by_reply = HashMap::new();
    let mut max_seq: Option<i64> = None;
    read_conn(&mut |conn| {
        start_wm = Some(current_watermark(conn, thread_id)?);
        request_input_by_reply = load_request_input_map(conn, thread_id)?;
        max_seq = conn.query_row(
            "SELECT max(seq) FROM items INDEXED BY items_thread_seq WHERE thread_id=?1",
            [thread_id],
            |r| r.get(0),
        )?;
        Ok(())
    })?;
    let wm = start_wm.expect("start_wm populated");
    let Some(max_seq) = max_seq else {
        return Ok((Vec::new(), wm));
    };

    let sql = format!(
        "SELECT {CLASSIFY_SELECT_COLUMNS}
         FROM items INDEXED BY items_thread_seq
         WHERE thread_id=?1 AND seq>?2 AND seq<=?3
         ORDER BY seq ASC
         LIMIT ?4"
    );
    let mut indexed_rows = Vec::new();
    let mut known_user_ids: HashMap<String, bool> = HashMap::new();
    let mut last_user_id: Option<String> = None;
    let mut after_seq = i64::MIN;

    loop {
        let mut batch_rows: Vec<ClassifyRow> = Vec::new();
        let mut raw_count: usize = 0;
        let mut batch_last_seq = after_seq;
        read_conn(&mut |conn| {
            let mut stmt = conn.prepare_cached(&sql)?;
            let mapped = stmt.query_map(
                params![thread_id, after_seq, max_seq, BACKFILL_READ_WINDOW],
                |row| {
                    let kind: String = row.get(2)?;
                    let seq: i64 = row.get(1)?;
                    if matches!(kind.as_str(), "assistant" | "question" | "user") {
                        Ok((seq, Some(classify_row_from_sql(row)?)))
                    } else {
                        Ok((seq, None))
                    }
                },
            )?;
            for item in mapped {
                let (seq, classified) = item?;
                raw_count += 1;
                batch_last_seq = seq;
                if let Some(c) = classified {
                    batch_rows.push(c);
                }
            }
            for row in &batch_rows {
                if let Some(indexed) = classify_to_indexed(
                    conn,
                    thread_id,
                    row,
                    &request_input_by_reply,
                    last_user_id.as_deref(),
                    &mut known_user_ids,
                )? {
                    if indexed.kind == "user" {
                        last_user_id = Some(indexed.item_id.clone());
                    }
                    indexed_rows.push(indexed);
                }
            }
            Ok(())
        })?;
        if raw_count < usize::try_from(BACKFILL_READ_WINDOW).unwrap_or(500)
            || batch_last_seq >= max_seq
        {
            break;
        }
        after_seq = batch_last_seq;
    }

    Ok((indexed_rows, wm))
}

fn diff_against_held(
    conn: &Connection,
    thread_id: &str,
    fresh: Vec<IndexedRow>,
) -> Result<Vec<IndexDelta>> {
    let mut held: HashMap<String, IndexedRow> = conn
        .prepare_cached(
            "SELECT item_id, seq, kind, eligible, unacked, paired_user_id, extra_paired_ids
             FROM thread_answers_items WHERE thread_id=?1",
        )?
        .query_map([thread_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                IndexedRow {
                    item_id: row.get(0)?,
                    seq: row.get(1)?,
                    kind: row.get(2)?,
                    eligible: row.get::<_, i64>(3)? != 0,
                    unacked: row.get::<_, i64>(4)? != 0,
                    paired_user_id: row.get(5)?,
                    extra_paired_ids: row.get(6)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut deltas = Vec::new();
    for row in fresh {
        if held.remove(&row.item_id).as_ref() != Some(&row) {
            deltas.push(IndexDelta::Put(row));
        }
    }
    deltas.extend(held.into_keys().map(IndexDelta::Delete));
    Ok(deltas)
}

fn apply_deltas_chunk(
    tx: &rusqlite::Transaction<'_>,
    thread_id: &str,
    chunk: &[IndexDelta],
    watermark: Option<&Watermark>,
) -> Result<()> {
    let mut put = tx.prepare_cached(
        "INSERT INTO thread_answers_items(thread_id,item_id,seq,kind,eligible,unacked,paired_user_id,extra_paired_ids)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(thread_id,item_id) DO UPDATE SET
            seq=excluded.seq,
            kind=excluded.kind,
            eligible=excluded.eligible,
            unacked=excluded.unacked,
            paired_user_id=excluded.paired_user_id,
            extra_paired_ids=excluded.extra_paired_ids",
    )?;
    let mut del =
        tx.prepare_cached("DELETE FROM thread_answers_items WHERE thread_id=?1 AND item_id=?2")?;
    for delta in chunk {
        match delta {
            IndexDelta::Put(row) => {
                put.execute(params![
                    thread_id,
                    row.item_id,
                    row.seq,
                    row.kind,
                    i64::from(row.eligible),
                    i64::from(row.unacked),
                    row.paired_user_id,
                    row.extra_paired_ids,
                ])?;
            }
            IndexDelta::Delete(item_id) => {
                del.execute(params![thread_id, item_id])?;
            }
        }
    }
    if let Some(wm) = watermark {
        tx.execute(
            "INSERT INTO thread_answers_through(thread_id,through,moves,generation)
             VALUES(?1,?2,?3,?4)
             ON CONFLICT(thread_id) DO UPDATE SET
                through=excluded.through,
                moves=excluded.moves,
                generation=excluded.generation",
            params![thread_id, wm.through, wm.moves, wm.generation],
        )?;
    }
    Ok(())
}

fn thread_is_live(conn: &Connection, thread_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE id=?1 AND coalesce(json_extract(body,'$.deleted'),0)=0)",
        [thread_id],
        |row| row.get(0),
    )?)
}

fn write_deltas_batched(
    core: &Core,
    thread_id: &str,
    deltas: &[IndexDelta],
    watermark: &Watermark,
    mut pause: impl FnMut(),
) -> Result<()> {
    if deltas.is_empty() {
        core.state.store.lock_fair(|store| {
            let tx = store.conn.write_transaction()?;
            if !thread_is_live(&tx, thread_id)? {
                return Ok::<_, anyhow::Error>(());
            }
            apply_deltas_chunk(&tx, thread_id, &[], Some(watermark))?;
            tx.commit()?;
            Ok::<_, anyhow::Error>(())
        })?;
        return Ok(());
    }
    let chunks: Vec<&[IndexDelta]> = deltas.chunks(INDEX_WRITE_BATCH).collect();
    let last = chunks.len().saturating_sub(1);
    for (idx, chunk) in chunks.into_iter().enumerate() {
        if idx > 0 {
            pause();
        }
        let wm = (idx == last).then_some(watermark);
        let live = core.state.store.lock_fair(|store| {
            let tx = store.conn.write_transaction()?;
            if !thread_is_live(&tx, thread_id)? {
                return Ok::<_, anyhow::Error>(false);
            }
            apply_deltas_chunk(&tx, thread_id, chunk, wm)?;
            tx.commit()?;
            Ok::<_, anyhow::Error>(true)
        })?;
        if !live {
            return Ok(());
        }
    }
    Ok(())
}

/// Brings `thread_id`'s `thread_answers_items` projection current off the main
/// store lock: checks the O(1) current fast path before taking any per-thread
/// indexing lock, applies incremental `log` deltas on live edits, and runs
/// bounded-window reads + chunked writes on initial backfill without ever
/// blocking unrelated threads.
pub(crate) fn catch_up(core: &Core, thread_id: &str) -> Result<usize> {
    if thread_id.is_empty() {
        return Ok(0);
    }
    // O(1) fast path BEFORE acquiring any indexing lock so warm threads never
    // wait behind background backfills on other threads (or even themselves).
    {
        let reader = core.state.reader.lock();
        let _snapshot = reader.conn.unchecked_transaction()?;
        if is_index_current(&reader.conn, thread_id)? {
            return Ok(0);
        }
    }

    let per_thread = thread_index_lock(&core.state.host, thread_id);
    let _guard = per_thread.lock();
    let plan = {
        let reader = core.state.reader.lock();
        let _snapshot = reader.conn.unchecked_transaction()?;
        plan_incremental(&reader.conn, thread_id)?
    };
    match plan {
        CatchUpPlan::Current => Ok(0),
        CatchUpPlan::Incremental { deltas, watermark } => {
            let n = deltas.len();
            write_deltas_batched(core, thread_id, &deltas, &watermark, || {
                std::thread::sleep(CHUNK_PAUSE);
            })?;
            Ok(n)
        }
        CatchUpPlan::FullRescan => {
            let (fresh, watermark) = scan_full_windowed(
                |f| {
                    let reader = core.state.reader.lock();
                    f(&reader.conn)
                },
                thread_id,
            )?;
            let deltas = {
                let reader = core.state.reader.lock();
                diff_against_held(&reader.conn, thread_id, fresh)?
            };
            let mut total = deltas.len();
            write_deltas_batched(core, thread_id, &deltas, &watermark, || {
                std::thread::sleep(CHUNK_PAUSE);
            })?;
            // If new items arrived while the windowed scan ran, catch up the tiny tail.
            let tail = {
                let reader = core.state.reader.lock();
                let _snapshot = reader.conn.unchecked_transaction()?;
                plan_incremental(&reader.conn, thread_id)?
            };
            if let CatchUpPlan::Incremental { deltas, watermark } = tail {
                total += deltas.len();
                write_deltas_batched(core, thread_id, &deltas, &watermark, || {
                    std::thread::sleep(CHUNK_PAUSE);
                })?;
            }
            Ok(total)
        }
    }
}

/// Low-priority background backfill run after daemon startup so existing
/// threads already have a warm `thread_answers_items` index before the user
/// opens the Answers tab. Uses per-thread locks and yields between threads so
/// warm interactive reads are never blocked.
pub(crate) async fn backfill_background(core: &Core) -> Result<()> {
    let candidates: Vec<String> = {
        let worker = core.clone();
        tokio::task::spawn_blocking(move || {
            let reader = worker.state.reader.lock();
            let mut stmt = reader.conn.prepare(
                "SELECT t.id FROM threads t
                 WHERE coalesce(json_extract(t.body,'$.deleted'),0)=0
                   AND (
                     NOT EXISTS(
                         SELECT 1 FROM thread_answers_through a
                         WHERE a.thread_id=t.id
                           AND a.generation=(SELECT generation FROM log_self WHERE singleton=1)
                           AND a.moves=coalesce((SELECT moves FROM items_moved m WHERE m.thread_id=t.id),0)
                     )
                     OR EXISTS(
                         SELECT 1 FROM thread_answers_through a
                         JOIN log l ON l.thread_id=t.id AND l.tbl='items' AND l.seq>a.through
                         WHERE a.thread_id=t.id
                     )
                   )
                 ORDER BY coalesce(json_extract(t.body,'$.placement')='retired',0), t.id",
            )?;
            let ids = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, anyhow::Error>(ids)
        })
        .await
        .context("Listing threads for answers index backfill")??
    };
    if candidates.is_empty() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let mut threads_done = 0usize;
    let mut rows_written = 0usize;
    for thread_id in candidates {
        if core.state.agent.shutting_down() {
            break;
        }
        let worker = core.clone();
        let tid_for_log = thread_id.clone();
        match tokio::task::spawn_blocking(move || catch_up(&worker, &thread_id))
            .await
            .context("Joining answers index backfill")
            .and_then(|res| res)
        {
            Ok(written) => {
                threads_done += 1;
                rows_written += written;
            }
            Err(error) => {
                tracing::warn!(
                    thread_id = %tid_for_log,
                    error = format!("{error:#}"),
                    "thread answers index backfill failed for thread; continuing"
                );
            }
        }
        tokio::time::sleep(CHUNK_PAUSE).await;
    }
    if threads_done > 0 && !core.state.agent.shutting_down() {
        info!(
            threads = threads_done,
            rows = rows_written,
            elapsed_ms = started.elapsed().as_millis(),
            "backfilled thread answers index"
        );
    }
    Ok(())
}

fn indexed_counts(conn: &Connection, thread_id: &str) -> Result<(usize, usize, usize)> {
    let total_answers_i64: i64 = conn
        .query_row(
            "SELECT count(*) FROM thread_answers_items INDEXED BY thread_answers_items_eligible
             WHERE thread_id=?1 AND eligible=1",
            [thread_id],
            |row| row.get(0),
        )
        .context("Counting indexed thread answers")?;
    let unacked_count_i64: i64 = conn
        .query_row(
            "SELECT count(*) FROM thread_answers_items INDEXED BY thread_answers_items_unacked
             WHERE thread_id=?1 AND eligible=1 AND unacked=1",
            [thread_id],
            |row| row.get(0),
        )
        .context("Counting indexed unacked thread answers")?;
    let max_answer_seq: Option<i64> = conn.query_row(
        "SELECT max(seq) FROM thread_answers_items INDEXED BY thread_answers_items_eligible
         WHERE thread_id=?1 AND eligible=1",
        [thread_id],
        |row| row.get(0),
    )?;
    let paired_and_agent_q: i64 = conn.query_row(
        "SELECT count(*) FROM thread_answers_items INDEXED BY thread_answers_items_seq
         WHERE thread_id=?1
           AND (kind='question' OR (eligible=1 AND paired_user_id IS NOT NULL))",
        [thread_id],
        |row| row.get(0),
    )?;
    let in_flight_user_q: i64 = conn.query_row(
        "SELECT count(*) FROM thread_answers_items INDEXED BY thread_answers_items_seq
         WHERE thread_id=?1 AND kind='user' AND (?2 IS NULL OR seq > ?2)",
        params![thread_id, max_answer_seq],
        |row| row.get(0),
    )?;
    Ok((
        usize::try_from(total_answers_i64).unwrap_or(0),
        usize::try_from(unacked_count_i64).unwrap_or(0),
        usize::try_from(paired_and_agent_q + in_flight_user_q).unwrap_or(0),
    ))
}

fn fetch_raw_row_by_pk(
    conn: &Connection,
    thread_id: &str,
    item_id: &str,
) -> Result<Option<RawRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT
            id,
            seq,
            coalesce(json_extract(body,'$.kind'),''),
            coalesce(json_extract(body,'$.state'),''),
            json_extract(body,'$.display'),
            json_extract(body,'$.at'),
            json_extract(body,'$.doneAt'),
            json_extract(body,'$.from'),
            json_extract(body,'$.to'),
            coalesce(json_extract(body,'$.reply'),0),
            coalesce(json_extract(body,'$.notification'),0),
            coalesce(json_extract(body,'$.scheduled'),0),
            json_extract(body,'$.answers'),
            json_extract(body,'$.replyTo'),
            json_extract(body,'$.answerTo'),
            json_extract(body,'$.interruptedAt'),
            CASE json_type(body,'$.unacked')
                WHEN 'true' THEN 1
                WHEN 'false' THEN 0
                ELSE NULL
            END,
            json_extract(body,'$.message.type'),
            substr(coalesce(json_extract(body,'$.text'),''), 1, ?3),
            length(coalesce(json_extract(body,'$.text'),'')) > ?3,
            CASE WHEN json_extract(body,'$.kind')='question'
                 THEN json_extract(body,'$.request.questions')
                 ELSE NULL END,
            CASE WHEN json_extract(body,'$.kind')='question'
                 THEN coalesce(json_extract(body,'$.request.dismissed'),0)
                 ELSE 0 END,
            CASE WHEN json_extract(body,'$.kind')='question'
                 THEN json_extract(body,'$.request.skipReason')
                 ELSE NULL END
         FROM items
         WHERE thread_id=?1 AND id=?2 AND json_valid(body)",
    )?;
    Ok(stmt
        .query_row(params![thread_id, item_id, MAX_TEXT_CHARS], |row| {
            Ok(RawRow {
                id: row.get(0)?,
                seq: row.get(1)?,
                kind: row.get(2)?,
                state: row.get(3)?,
                display: row.get(4)?,
                at: row.get(5)?,
                done_at: row.get(6)?,
                from: row.get(7)?,
                to: row.get(8)?,
                reply: row.get::<_, i64>(9)? != 0,
                notification: row.get::<_, i64>(10)? != 0,
                scheduled: row.get::<_, i64>(11)? != 0,
                answers: row.get(12)?,
                reply_to: row.get(13)?,
                answer_to: row.get(14)?,
                interrupted_at: row.get(15)?,
                unacked: row.get::<_, Option<i64>>(16)?.map(|v| v != 0),
                msg_type: row.get(17)?,
                text: row.get(18)?,
                text_truncated: row.get::<_, i64>(19)? != 0,
                questions_json: row.get(20)?,
                dismissed: row.get::<_, i64>(21)? != 0,
                skip_reason: row.get(22)?,
            })
        })
        .optional()?)
}

fn lookup_prompt_text(
    conn: &Connection,
    thread_id: &str,
    qid: &str,
    cache: &mut HashMap<String, Option<String>>,
) -> Result<Option<String>> {
    if let Some(cached) = cache.get(qid) {
        return Ok(cached.clone());
    }
    let fetched: Option<String> = conn
        .query_row(
            "SELECT substr(coalesce(json_extract(body,'$.text'),''), 1, ?3)
             FROM items
             WHERE thread_id=?1 AND id=?2 AND json_valid(body) AND json_extract(body,'$.kind')='user'",
            params![thread_id, qid, MAX_QUESTION_CHARS as i64],
            |row| row.get(0),
        )
        .optional()?;
    let value = fetched
        .filter(|text| !text.trim().is_empty())
        .map(|text| truncate_chars(&text, MAX_QUESTION_CHARS));
    cache.insert(qid.to_owned(), value.clone());
    Ok(value)
}

fn lookup_answer_to_question(
    conn: &Connection,
    thread_id: &str,
    question_id: &str,
) -> Result<Option<String>> {
    let answer_id = format!("answer-{question_id}");
    let direct: Option<String> = conn
        .query_row(
            "SELECT substr(coalesce(json_extract(body,'$.text'),''), 1, ?3)
             FROM items
             WHERE thread_id=?1 AND id=?2 AND json_valid(body) AND json_extract(body,'$.kind')='user'",
            params![thread_id, answer_id, MAX_QUESTION_CHARS as i64],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(text) = direct.filter(|t| !t.trim().is_empty()) {
        return Ok(Some(truncate_chars(&text, MAX_QUESTION_CHARS)));
    }
    // O(1) indexed lookup for explicit `answerTo` items with non-synthetic IDs
    // (never scans subsequent raw `items` rows).
    let indexed_answer_id: Option<String> = conn
        .query_row(
            "SELECT item_id FROM thread_answers_items INDEXED BY thread_answers_items_paired
             WHERE thread_id=?1 AND paired_user_id=?2 AND kind='question_answer'
             ORDER BY seq ASC LIMIT 1",
            params![thread_id, question_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(indexed_id) = indexed_answer_id else {
        return Ok(None);
    };
    let explicit: Option<String> = conn
        .query_row(
            "SELECT substr(coalesce(json_extract(body,'$.text'),''), 1, ?3)
             FROM items
             WHERE thread_id=?1 AND id=?2 AND json_valid(body)",
            params![thread_id, indexed_id, MAX_QUESTION_CHARS as i64],
            |row| row.get(0),
        )
        .optional()?;
    Ok(explicit
        .filter(|t| !t.trim().is_empty())
        .map(|t| truncate_chars(&t, MAX_QUESTION_CHARS)))
}

fn is_user_prompt_paired(conn: &Connection, thread_id: &str, user_id: &str) -> Result<bool> {
    let direct: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM thread_answers_items INDEXED BY thread_answers_items_paired
            WHERE thread_id=?1 AND paired_user_id=?2 AND eligible=1
         )",
        params![thread_id, user_id],
        |r| r.get(0),
    )?;
    if direct {
        return Ok(true);
    }
    let needle = format!(",{user_id},");
    let extra: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM thread_answers_items INDEXED BY thread_answers_items_extra
            WHERE thread_id=?1 AND extra_paired_ids IS NOT NULL AND instr(extra_paired_ids, ?2) > 0
         )",
        params![thread_id, needle],
        |r| r.get(0),
    )?;
    Ok(extra)
}

/// Projects `ThreadAnswersReply` from an in-memory slice of decoded transcript
/// items (used for bounded read-through projection of online legacy peers).
pub(crate) fn project_answers_from_items(
    items: &[Value],
    request_input_by_reply: &HashMap<String, String>,
    limit: usize,
    before_seq: Option<i64>,
    older_transcript_exists: bool,
    oldest_scanned_seq: Option<i64>,
    counts_partial: bool,
) -> ThreadAnswersReply {
    let limit = limit.clamp(1, MAX_LIMIT);
    let mut raw_rows: Vec<RawRow> = items
        .iter()
        .filter_map(|item| {
            let kind = item["kind"].as_str()?.to_owned();
            if !matches!(kind.as_str(), "assistant" | "question" | "user") {
                return None;
            }
            let id = item["id"].as_str()?.to_owned();
            let seq = item["seq"].as_i64()?;
            let raw_text = item["text"].as_str().unwrap_or("");
            let truncated = raw_text.chars().count() > MAX_TEXT_CHARS as usize;
            let text = if truncated {
                raw_text.chars().take(MAX_TEXT_CHARS as usize).collect()
            } else {
                raw_text.to_owned()
            };
            let answers = match &item["answers"] {
                Value::String(s) => Some(s.clone()),
                Value::Array(_) => serde_json::to_string(&item["answers"]).ok(),
                _ => None,
            };
            let questions_json = if kind == "question" && !item["request"]["questions"].is_null() {
                serde_json::to_string(&item["request"]["questions"]).ok()
            } else {
                None
            };
            Some(RawRow {
                id,
                seq,
                kind,
                state: item["state"].as_str().unwrap_or("").to_owned(),
                display: item["display"].as_str().map(str::to_owned),
                at: item["at"].as_str().map(str::to_owned),
                done_at: item["doneAt"].as_str().map(str::to_owned),
                from: item["from"].as_str().map(str::to_owned),
                to: item["to"].as_str().map(str::to_owned),
                reply: item["reply"].as_bool() == Some(true),
                notification: item["notification"].as_bool() == Some(true),
                scheduled: item["scheduled"].as_bool() == Some(true),
                answers,
                reply_to: item["replyTo"].as_str().map(str::to_owned),
                answer_to: item["answerTo"].as_str().map(str::to_owned),
                interrupted_at: item["interruptedAt"].as_str().map(str::to_owned),
                unacked: item["unacked"].as_bool(),
                msg_type: item["message"]["type"].as_str().map(str::to_owned),
                text,
                text_truncated: truncated,
                questions_json,
                dismissed: item["request"]["dismissed"].as_bool() == Some(true),
                skip_reason: item["request"]["skipReason"].as_str().map(str::to_owned),
            })
        })
        .collect();
    raw_rows.sort_by_key(|r| r.seq);

    let mut user_prompts: HashMap<String, String> = HashMap::new();
    let mut answer_by_question: HashMap<String, String> = HashMap::new();
    for row in &raw_rows {
        if is_human_user_prompt(row) {
            user_prompts.insert(
                row.id.clone(),
                truncate_chars(&row.text, MAX_QUESTION_CHARS),
            );
        } else if row.kind == "user"
            && let Some(qid) = row.answer_to.as_deref().filter(|s| !s.is_empty())
            && !row.text.trim().is_empty()
        {
            answer_by_question
                .entry(qid.to_owned())
                .or_insert_with(|| row.text.trim().to_owned());
        }
    }

    let mut total_answers = 0usize;
    let mut unacked_count = 0usize;
    let mut last_user_prompt: Option<(String, String)> = None;
    let mut answered_user_prompts: HashSet<String> = HashSet::new();
    let mut latest_answer_seq: Option<i64> = None;
    let mut entries: Vec<ThreadAnswerEntry> = Vec::new();

    for row in &raw_rows {
        if is_human_user_prompt(row) {
            if let Some(text) = user_prompts.get(&row.id) {
                last_user_prompt = Some((row.id.clone(), text.clone()));
            }
            continue;
        }
        if is_human_answer(row) {
            total_answers += 1;
            if row.unacked == Some(true) {
                unacked_count += 1;
            }
            latest_answer_seq = Some(row.seq);
            let explicit_ids = parse_answer_ids(row.answers.as_deref());
            let explicit_qid = explicit_ids
                .first()
                .map(String::as_str)
                .or_else(|| row.reply_to.as_deref().filter(|s| !s.is_empty()))
                .or_else(|| request_input_by_reply.get(&row.id).map(String::as_str));
            for qid in &explicit_ids {
                answered_user_prompts.insert(qid.clone());
            }
            let paired = if let Some(qid) = explicit_qid {
                user_prompts
                    .get(qid)
                    .map(|text| (qid.to_owned(), text.clone()))
            } else if row.reply {
                last_user_prompt.clone()
            } else {
                None
            };
            let (question_item_id, question) = match paired {
                Some((qid, qtext)) => {
                    answered_user_prompts.insert(qid.clone());
                    (Some(qid), Some(qtext))
                }
                None => (None, None),
            };
            if before_seq.is_none_or(|b| row.seq < b) {
                let unacked = row.unacked == Some(true);
                let source = if row.notification {
                    ThreadAnswerSource::NotifyUser
                } else {
                    ThreadAnswerSource::Reply
                };
                entries.push(ThreadAnswerEntry {
                    id: row.id.clone(),
                    seq: row.seq,
                    kind: ThreadAnswerKind::Answer,
                    source,
                    at: row.done_at.clone().or_else(|| row.at.clone()),
                    question_item_id,
                    question,
                    answer: Some(row.text.trim().to_owned()),
                    truncated: row.text_truncated,
                    ackable: true,
                    acked: !unacked,
                    pending: false,
                    raw_unacked: row.unacked,
                });
            }
            continue;
        }
        if row.kind == "question" && !row.dismissed && before_seq.is_none_or(|b| row.seq < b) {
            let pending = row.state == "pending";
            let (prompt, summary) = format_question_card(row, &answer_by_question);
            entries.push(ThreadAnswerEntry {
                id: row.id.clone(),
                seq: row.seq,
                kind: ThreadAnswerKind::AgentQuestion,
                source: ThreadAnswerSource::Decision,
                at: row.done_at.clone().or_else(|| row.at.clone()),
                question_item_id: Some(row.id.clone()),
                question: prompt,
                answer: summary,
                truncated: false,
                ackable: false,
                acked: !pending,
                pending,
                raw_unacked: None,
            });
        }
    }

    if before_seq.is_none() {
        for row in &raw_rows {
            if is_human_user_prompt(row)
                && !answered_user_prompts.contains(&row.id)
                && latest_answer_seq.is_none_or(|seq| row.seq > seq)
            {
                entries.push(ThreadAnswerEntry {
                    id: row.id.clone(),
                    seq: row.seq,
                    kind: ThreadAnswerKind::UserQuestion,
                    source: ThreadAnswerSource::InProgress,
                    at: row.at.clone(),
                    question_item_id: Some(row.id.clone()),
                    question: user_prompts.get(&row.id).cloned(),
                    answer: None,
                    truncated: false,
                    ackable: false,
                    acked: false,
                    pending: true,
                    raw_unacked: None,
                });
            }
        }
    }

    entries.sort_by_key(|entry| std::cmp::Reverse(entry.seq));
    let total_questions = entries
        .iter()
        .filter(|e| e.kind != ThreadAnswerKind::Answer || e.question.is_some())
        .count();
    let has_more = entries.len() > limit || older_transcript_exists;
    if entries.len() > limit {
        entries.truncate(limit);
    }
    // When `counts_partial` is true, scope partial counts strictly to the
    // returned `entries` slice rather than mixing in scanned-but-unreturned
    // items beyond `limit`, so clients can reconcile per-item local overrides
    // deterministically against the returned entries.
    let (total_answers, unacked_count, total_questions) = if counts_partial {
        let answers = entries
            .iter()
            .filter(|e| e.kind == ThreadAnswerKind::Answer)
            .count();
        let unacked = entries
            .iter()
            .filter(|e| e.kind == ThreadAnswerKind::Answer && e.ackable && !e.acked)
            .count();
        let questions = entries
            .iter()
            .filter(|e| e.kind != ThreadAnswerKind::Answer || e.question.is_some())
            .count();
        (answers, unacked, questions)
    } else {
        (total_answers, unacked_count, total_questions)
    };
    let next_before_seq = if has_more {
        entries.last().map(|entry| entry.seq).or(oldest_scanned_seq)
    } else {
        None
    };

    ThreadAnswersReply {
        entries,
        total_answers,
        unacked_count,
        total_questions,
        has_more,
        next_before_seq,
        counts_partial,
    }
}

async fn read_from_legacy_peer(
    peer: &Arc<Peer>,
    thread_id: &str,
    limit: usize,
    before_seq: Option<i64>,
) -> Result<ThreadAnswersReply> {
    let limit = limit.clamp(1, MAX_LIMIT);
    let mut cursor = before_seq;
    let mut by_id: HashMap<String, Value> = HashMap::new();
    let mut pages = 0usize;
    let mut oldest_seq: Option<i64> = None;
    let mut older_exists = false;

    while pages < LEGACY_PEER_MAX_PAGES {
        let page = peer
            .call(Request::TranscriptPage {
                thread_id: thread_id.to_owned(),
                before: cursor,
                allow_stale: false,
                lean: false,
            })
            .await?;
        pages += 1;
        let items = page["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        for item in items {
            if let Some(seq) = item["seq"].as_i64() {
                oldest_seq = Some(oldest_seq.map_or(seq, |old| old.min(seq)));
            }
            if let Some(id) = item["id"].as_str() {
                by_id.entry(id.to_owned()).or_insert_with(|| item.clone());
            }
        }
        let next_before = page["before"].as_i64();
        older_exists = next_before.is_some();
        let Some(next) = next_before else {
            break;
        };
        if cursor == Some(next) {
            break;
        }
        cursor = Some(next);
        let answer_or_question_count = by_id
            .values()
            .filter(|item| {
                let seq = item["seq"].as_i64().unwrap_or(i64::MAX);
                before_seq.is_none_or(|b| seq < b)
                    && ((item["kind"] == "question"
                        && item["request"]["dismissed"].as_bool() != Some(true))
                        || is_eligible_answer_json(item))
            })
            .count();
        if answer_or_question_count > limit {
            break;
        }
    }

    let items: Vec<Value> = by_id.into_values().collect();
    let empty_requests = HashMap::new();
    // Counts are only thread-wide authoritative when page 1 reached the start
    // of the legacy transcript (`before_seq.is_none() && !older_exists`).
    let counts_partial = before_seq.is_some() || older_exists;
    Ok(project_answers_from_items(
        &items,
        &empty_requests,
        limit,
        before_seq,
        older_exists,
        oldest_seq,
        counts_partial,
    ))
}

impl Store {
    /// Synchronizes `thread_answers_items` for `thread_id` directly on this
    /// writable store connection (used by unit tests; production daemon code
    /// runs `catch_up(&core, thread_id)` off the main store write lock).
    pub fn sync_thread_answers_index(&mut self, thread_id: &str) -> Result<usize> {
        if thread_id.is_empty() {
            return Ok(0);
        }
        let plan = plan_incremental(&self.conn, thread_id)?;
        match plan {
            CatchUpPlan::Current => Ok(0),
            CatchUpPlan::Incremental { deltas, watermark } => {
                let count = deltas.len();
                let tx = self.conn.write_transaction()?;
                apply_deltas_chunk(&tx, thread_id, &deltas, Some(&watermark))?;
                tx.commit()?;
                Ok(count)
            }
            CatchUpPlan::FullRescan => {
                let (fresh, watermark) = scan_full_windowed(|f| f(&self.conn), thread_id)?;
                let deltas = diff_against_held(&self.conn, thread_id, fresh)?;
                let count = deltas.len();
                let tx = self.conn.write_transaction()?;
                apply_deltas_chunk(&tx, thread_id, &deltas, Some(&watermark))?;
                tx.commit()?;
                Ok(count)
            }
        }
    }

    /// Reads `thread_id`'s answers exclusively from the indexed
    /// `thread_answers_items` projection (O(answers), never scanning raw
    /// `items`). Safe on a read-only connection (`state.reader`).
    pub fn thread_answers(
        &self,
        thread_id: &str,
        limit: usize,
        before_seq: Option<i64>,
    ) -> Result<ThreadAnswersReply> {
        let limit = limit.clamp(1, MAX_LIMIT);
        self.thread_answers_indexed(thread_id, limit, before_seq)
    }

    /// Synchronizes the projection on a mutable store and reads the indexed
    /// page (convenience helper for direct `Store` unit tests).
    #[cfg(test)]
    pub(crate) fn thread_answers_synced(
        &mut self,
        thread_id: &str,
        limit: usize,
        before_seq: Option<i64>,
    ) -> Result<ThreadAnswersReply> {
        self.sync_thread_answers_index(thread_id)?;
        self.thread_answers(thread_id, limit, before_seq)
    }

    fn thread_answers_indexed(
        &self,
        thread_id: &str,
        limit: usize,
        before_seq: Option<i64>,
    ) -> Result<ThreadAnswersReply> {
        let (total_answers, unacked_count, total_questions) =
            indexed_counts(&self.conn, thread_id)?;
        let max_answer_seq: Option<i64> = self.conn.query_row(
            "SELECT max(seq) FROM thread_answers_items INDEXED BY thread_answers_items_eligible
             WHERE thread_id=?1 AND eligible=1",
            [thread_id],
            |row| row.get(0),
        )?;

        let mut prompt_cache: HashMap<String, Option<String>> = HashMap::new();
        let mut entries: Vec<ThreadAnswerEntry> = Vec::with_capacity(limit + 1);
        let mut cursor = before_seq;
        let slice_limit = i64::try_from((limit + 1).saturating_mul(2).max(32)).unwrap_or(64);
        let mut index_exhausted = false;

        let mut slice_stmt = self.conn.prepare_cached(
            "SELECT item_id, seq, kind, eligible, unacked, paired_user_id
             FROM thread_answers_items INDEXED BY thread_answers_items_seq
             WHERE thread_id=?1
               AND (?2 IS NULL OR seq < ?2)
               AND (eligible=1 OR kind='question' OR (?3 IS NULL AND kind='user' AND (?4 IS NULL OR seq > ?4)))
             ORDER BY seq DESC
             LIMIT ?5",
        )?;

        while entries.len() <= limit {
            let batch: Vec<(String, i64, String, bool, bool, Option<String>)> = slice_stmt
                .query_map(
                    params![thread_id, cursor, before_seq, max_answer_seq, slice_limit],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get::<_, i64>(3)? != 0,
                            row.get::<_, i64>(4)? != 0,
                            row.get(5)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<_>>()?;

            if batch.is_empty() {
                index_exhausted = true;
                break;
            }
            let fetched = batch.len();
            let last_seq = batch.last().map(|r| r.1);

            for (item_id, _seq, kind, eligible, unacked, paired_user_id) in batch {
                let Some(row) = fetch_raw_row_by_pk(&self.conn, thread_id, &item_id)? else {
                    continue;
                };
                if eligible {
                    let (question_item_id, question) = match paired_user_id {
                        Some(qid) => {
                            let text =
                                lookup_prompt_text(&self.conn, thread_id, &qid, &mut prompt_cache)?;
                            if let Some(qtext) = text {
                                (Some(qid), Some(qtext))
                            } else {
                                (None, None)
                            }
                        }
                        None => (None, None),
                    };
                    let source = if row.notification {
                        ThreadAnswerSource::NotifyUser
                    } else {
                        ThreadAnswerSource::Reply
                    };
                    entries.push(ThreadAnswerEntry {
                        id: row.id,
                        seq: row.seq,
                        kind: ThreadAnswerKind::Answer,
                        source,
                        at: row.done_at.or(row.at),
                        question_item_id,
                        question,
                        answer: Some(row.text.trim().to_owned()),
                        truncated: row.text_truncated,
                        ackable: true,
                        acked: !unacked,
                        pending: false,
                        raw_unacked: row.unacked,
                    });
                } else if kind == "question" && !row.dismissed {
                    let pending = row.state == "pending";
                    let empty_answers = HashMap::new();
                    let (prompt, mut summary) = format_question_card(&row, &empty_answers);
                    if !pending && summary.is_none() {
                        summary = lookup_answer_to_question(&self.conn, thread_id, &row.id)?;
                    }
                    entries.push(ThreadAnswerEntry {
                        id: row.id.clone(),
                        seq: row.seq,
                        kind: ThreadAnswerKind::AgentQuestion,
                        source: ThreadAnswerSource::Decision,
                        at: row.done_at.or(row.at),
                        question_item_id: Some(row.id),
                        question: prompt,
                        answer: summary,
                        truncated: false,
                        ackable: false,
                        acked: !pending,
                        pending,
                        raw_unacked: None,
                    });
                } else if kind == "user"
                    && before_seq.is_none()
                    && !is_user_prompt_paired(&self.conn, thread_id, &row.id)?
                {
                    entries.push(ThreadAnswerEntry {
                        id: row.id.clone(),
                        seq: row.seq,
                        kind: ThreadAnswerKind::UserQuestion,
                        source: ThreadAnswerSource::InProgress,
                        at: row.at,
                        question_item_id: Some(row.id),
                        question: Some(truncate_chars(&row.text, MAX_QUESTION_CHARS)),
                        answer: None,
                        truncated: false,
                        ackable: false,
                        acked: false,
                        pending: true,
                        raw_unacked: None,
                    });
                }
                if entries.len() > limit {
                    break;
                }
            }

            if fetched < usize::try_from(slice_limit).unwrap_or(64) {
                index_exhausted = true;
                break;
            }
            cursor = last_seq;
        }

        let has_more = if entries.len() > limit {
            entries.truncate(limit);
            true
        } else {
            !index_exhausted
        };
        let next_before_seq = if has_more {
            entries.last().map(|entry| entry.seq)
        } else {
            None
        };

        Ok(ThreadAnswersReply {
            entries,
            total_answers,
            unacked_count,
            total_questions,
            has_more,
            next_before_seq,
            counts_partial: false,
        })
    }

    /// Updates `unacked` flags for locally owned answer items without changing
    /// item `seq`. Refuses deleted threads, non-owned replica rows, and
    /// non-answer items. Direct `Store` entry point for unit tests; daemon RPCs
    /// use `set_acks` which runs `catch_up` off the store lock and retries if
    /// stale.
    pub fn set_answer_acks(
        &mut self,
        thread_id: &str,
        updates: &[AnswerAckUpdate],
        ack_all: bool,
    ) -> Result<AnswerAckBatchOutcome> {
        let mut outcome = AnswerAckBatchOutcome::default();
        if !ack_all && updates.is_empty() {
            if is_index_current(&self.conn, thread_id)? {
                let (total, unacked, _) = indexed_counts(&self.conn, thread_id)?;
                outcome.total_answers = total;
                outcome.unacked_count = unacked;
                outcome.counts_authoritative = true;
            }
            return Ok(outcome);
        }
        for _ in 0..STALE_RETRIES {
            if !is_index_current(&self.conn, thread_id)? {
                self.sync_thread_answers_index(thread_id)?;
            }
            if let Some(outcome) =
                self.try_apply_answer_acks_chunk(thread_id, updates, ack_all, usize::MAX)?
            {
                return Ok(outcome);
            }
        }
        bail!("Thread answers index remained stale during set_answer_acks")
    }

    /// Applies one bounded chunk of ack writes under `state.store`.
    /// Never runs a full-thread rescan under the write lock: if `ack_all` sees
    /// a stale projection, it returns `Ok(None)` immediately so the caller
    /// releases `state.store`, runs bounded `catch_up` off-lock, and retries.
    fn try_apply_answer_acks_chunk(
        &mut self,
        thread_id: &str,
        updates: &[AnswerAckUpdate],
        ack_all: bool,
        max_ack_all: usize,
    ) -> Result<Option<AnswerAckBatchOutcome>> {
        let mut outcome = AnswerAckBatchOutcome::default();
        let own_host = self.host.clone();
        let tx = self.conn.write_transaction()?;

        crate::store::writable(&tx, thread_id)?;
        let owner_host: Option<String> = tx
            .query_row(
                "SELECT json_extract(body, '$.host') FROM threads WHERE id=?1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(host) = owner_host
            && !host.is_empty()
            && host != own_host
        {
            bail!("Thread {thread_id} belongs to host {host}");
        }

        let was_current = is_index_current(&tx, thread_id)?;
        if ack_all && !was_current {
            return Ok(None);
        }

        let mut updated_by_id: BTreeMap<String, Value> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();

        if ack_all {
            let unacked_ids: Vec<String> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT item_id FROM thread_answers_items INDEXED BY thread_answers_items_unacked
                     WHERE thread_id=?1 AND eligible=1 AND unacked=1
                     ORDER BY seq DESC
                     LIMIT ?2",
                )?;
                let limit_i64 = i64::try_from(max_ack_all).unwrap_or(i64::MAX);
                stmt.query_map(params![thread_id, limit_i64], |row| row.get(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            };
            for item_id in unacked_ids {
                let changed = tx.execute(
                    "UPDATE items SET body=json_set(body,'$.unacked',json('false')) WHERE thread_id=?1 AND id=?2",
                    params![thread_id, item_id],
                )?;
                tx.execute(
                    "UPDATE thread_answers_items SET unacked=0 WHERE thread_id=?1 AND item_id=?2",
                    params![thread_id, item_id],
                )?;
                if changed > 0 {
                    outcome.changed = true;
                    order.push(item_id.clone());
                    updated_by_id.insert(
                        item_id.clone(),
                        json!({"id": item_id, "acked": true, "rawUnacked": false}),
                    );
                }
            }
        }

        for update in updates {
            let row: Option<String> = tx
                .query_row(
                    "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
                    params![thread_id, update.id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(body_str) = row else {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": "Answer item not found",
                }));
                continue;
            };
            let body: Value = match serde_json::from_str(&body_str) {
                Ok(val) => val,
                Err(error) => {
                    outcome.failed.push(json!({
                        "id": update.id,
                        "error": format!("Invalid item record: {error}"),
                    }));
                    continue;
                }
            };
            if !is_eligible_answer_json(&body) {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": format!("{} is not an acknowledgeable answer", update.id),
                }));
                continue;
            }
            let desired_unacked = !update.acked;
            let current_unacked = body["unacked"].as_bool();
            if current_unacked != Some(desired_unacked) {
                let flag_json = if desired_unacked { "true" } else { "false" };
                tx.execute(
                    "UPDATE items SET body=json_set(body,'$.unacked',json(?3)) WHERE thread_id=?1 AND id=?2",
                    params![thread_id, update.id, flag_json],
                )?;
                tx.execute(
                    "UPDATE thread_answers_items SET unacked=?3 WHERE thread_id=?1 AND item_id=?2",
                    params![thread_id, update.id, i64::from(desired_unacked)],
                )?;
                outcome.changed = true;
            }
            if !updated_by_id.contains_key(&update.id) {
                order.push(update.id.clone());
            }
            updated_by_id.insert(
                update.id.clone(),
                json!({
                    "id": update.id,
                    "acked": update.acked,
                    "rawUnacked": desired_unacked,
                }),
            );
        }

        if was_current {
            let wm = current_watermark(&tx, thread_id)?;
            apply_deltas_chunk(&tx, thread_id, &[], Some(&wm))?;
            let (total_answers, unacked_count, _) = indexed_counts(&tx, thread_id)?;
            outcome.total_answers = total_answers;
            outcome.unacked_count = unacked_count;
            outcome.counts_authoritative = true;
        }

        tx.commit()?;
        for id in order {
            if let Some(entry) = updated_by_id.remove(&id) {
                outcome.updated.push(entry);
            }
        }
        Ok(Some(outcome))
    }
}

/// Serves a `thread_answers` read for local, peer-capable, legacy-peer, copied
/// replica, or offline peer threads.
///
/// - Connected peer with `THREAD_ANSWERS`: forwarded to the owning peer.
/// - Connected legacy peer without `THREAD_ANSWERS`: on read-through hubs,
///   projects answers from bounded `TranscriptPage` RPCs (marking partial
///   counts explicitly with `countsPartial: true`); on copied replicas,
///   ensures replica completeness (`replica::complete_before_read`) first.
/// - Offline peer: serves a complete local copied replica if available;
///   otherwise returns a `LINK_ERROR` offline failure so the desktop preserves
///   its last successful result instead of rendering an empty page.
pub async fn read(
    core: &Core,
    thread_id: &str,
    limit: usize,
    before_seq: Option<i64>,
    peer_policy: Option<(&Actor, &CallPolicy)>,
) -> Result<(ThreadAnswersReply, Option<HashSet<String>>)> {
    let limit = limit.clamp(1, MAX_LIMIT);

    if peer_policy.is_none()
        && !thread_id.is_empty()
        && let crate::peers::Owner::Peer(host) = crate::peers::owner(core, thread_id)
    {
        let linked = core
            .state
            .peers
            .get(&host)
            .filter(|peer| peer.session.connected());
        let through = match &linked {
            Some(_) => crate::peers::reads_through(core),
            None => core.state.reader.lock().replica_reads_through(&host)?,
        };
        if let Some(peer) = linked {
            match peer.capability(crate::link::THREAD_ANSWERS) {
                Some(true) => {
                    let required_flags = {
                        let reader = core.state.reader.lock();
                        crate::warps::union_local_flags(&reader, &[thread_id])?
                    };
                    let request = Request::Workflow {
                        thread_id: thread_id.to_owned(),
                        operation: "thread_answers".to_owned(),
                        input: Some(json!({
                            "limit": limit,
                            "beforeSeq": before_seq,
                        })),
                    };
                    let value = peer.call_requiring_flags(request, required_flags).await?;
                    let reply: ThreadAnswersReply = serde_json::from_value(value)
                        .context("Decoding peer thread_answers reply")?;
                    return Ok((reply, None));
                }
                Some(false) => {
                    if through {
                        let started = std::time::Instant::now();
                        let reply =
                            read_from_legacy_peer(&peer, thread_id, limit, before_seq).await?;
                        debug!(
                            thread_id,
                            host = %peer.host,
                            ms = started.elapsed().as_secs_f64() * 1000.0,
                            "thread answers projected from legacy owner transcript"
                        );
                        return Ok((reply, None));
                    }
                    crate::replica::complete_before_read(core, thread_id).await?;
                    let complete = core.state.reader.lock().replica_complete(thread_id)?;
                    if !complete {
                        bail!(
                            "{LINK_ERROR}{} is offline",
                            crate::peers::host_name(core, &host)
                        );
                    }
                }
                None => {
                    let complete = core.state.reader.lock().replica_complete(thread_id)?;
                    if through || !complete {
                        bail!(
                            "{LINK_ERROR}{} is offline",
                            crate::peers::host_name(core, &host)
                        );
                    }
                }
            }
        } else {
            let complete = core.state.reader.lock().replica_complete(thread_id)?;
            if through || !complete {
                bail!(
                    "{LINK_ERROR}{} is offline",
                    crate::peers::host_name(core, &host)
                );
            }
        }
    }

    let run_core = core.clone();
    let tid = thread_id.to_owned();
    let peer_ctx = peer_policy.map(|(a, p)| (a.clone(), p.clone()));
    tokio::task::spawn_blocking(move || {
        // Authorize peer callers before any index write for this thread.
        if let Some((pa, pp)) = &peer_ctx {
            let reader = run_core.state.reader.lock();
            let (withheld, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
            if !tid.is_empty() && withheld.contains(&tid) {
                bail!("Peer does not support all flags on thread {tid}");
            }
        }
        // Retry bounded off-lock catch-up if a concurrent write lands between
        // catch-up and acquiring the reader snapshot; never fall back to an
        // unbounded `items` scan on the interaction path.
        for attempt in 0..STALE_RETRIES {
            catch_up(&run_core, &tid)?;
            let reader = run_core.state.reader.lock();
            let _snapshot = reader.conn.unchecked_transaction()?;
            let captured = match &peer_ctx {
                Some((pa, pp)) => {
                    let (w, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                    if !tid.is_empty() && w.contains(&tid) {
                        bail!("Peer does not support all flags on thread {tid}");
                    }
                    Some(w)
                }
                None => None,
            };
            if tid.is_empty()
                || is_index_current(&reader.conn, &tid)?
                || (attempt + 1 == STALE_RETRIES && has_index_for_generation(&reader.conn, &tid)?)
            {
                let reply = reader.thread_answers(&tid, limit, before_seq)?;
                return Ok::<_, anyhow::Error>((reply, captured));
            }
        }
        let reader = run_core.state.reader.lock();
        let _snapshot = reader.conn.unchecked_transaction()?;
        let captured = match &peer_ctx {
            Some((pa, pp)) => {
                let (w, _) = crate::session::peer_withheld_threads(&reader, pa, pp)?;
                if !tid.is_empty() && w.contains(&tid) {
                    bail!("Peer does not support all flags on thread {tid}");
                }
                Some(w)
            }
            None => None,
        };
        let reply = reader.thread_answers(&tid, limit, before_seq)?;
        Ok::<_, anyhow::Error>((reply, captured))
    })
    .await
    .context("Reading thread answers")?
}

/// Persists answer ack/un-ack updates for `thread_id` on its owning host.
/// Local threads catch up the index off the write lock and commit updates in
/// bounded chunks (releasing `state.store` and retrying off-lock if a
/// concurrent write makes the index stale); peer-owned threads forward to the
/// owning peer when it advertises `THREAD_ANSWERS` and return structured
/// `unsupported` entries when the peer predates the capability.
pub async fn set_acks(core: &Core, thread_id: &str, input: Value) -> Result<Value> {
    if thread_id.trim().is_empty() {
        bail!("set_answer_acks requires a thread ID");
    }
    let parsed: SetAnswerAcks =
        serde_json::from_value(input).context("Invalid answer ack batch")?;
    if !parsed.ack_all && parsed.updates.is_empty() {
        return Ok(json!({
            "updated": [],
            "unsupported": [],
            "unsupportedAll": false,
            "failed": [],
        }));
    }

    let owner = if parsed.local {
        crate::peers::Owner::Here
    } else {
        crate::peers::owner(core, thread_id)
    };

    match owner {
        crate::peers::Owner::Here | crate::peers::Owner::Unknown => {
            let worker = core.clone();
            let tid = thread_id.to_owned();
            let updates = parsed.updates;
            let ack_all = parsed.ack_all;
            let outcome = tokio::task::spawn_blocking(move || {
                let mut combined = AnswerAckBatchOutcome::default();
                let mut first_hold = true;

                if ack_all {
                    let mut stale_retries = 0usize;
                    loop {
                        catch_up(&worker, &tid)?;
                        if !first_hold {
                            std::thread::sleep(CHUNK_PAUSE);
                        }
                        first_hold = false;
                        let chunk = worker.state.store.lock_fair(|store| {
                            store.try_apply_answer_acks_chunk(&tid, &[], true, ACK_WRITE_BATCH)
                        })?;
                        let Some(chunk) = chunk else {
                            stale_retries += 1;
                            if stale_retries > STALE_RETRIES {
                                if combined.changed || !combined.updated.is_empty() {
                                    combined.failed.push(json!({
                                        "id": "",
                                        "error": "Thread answers index remained busy during ack_all; remaining answers were not acknowledged",
                                    }));
                                    combined.counts_authoritative = false;
                                    break;
                                }
                                bail!("Thread answers index remained busy during ack_all");
                            }
                            continue;
                        };
                        stale_retries = 0;
                        let batch_len = chunk.updated.len();
                        combined.changed |= chunk.changed;
                        combined.updated.extend(chunk.updated);
                        combined.failed.extend(chunk.failed);
                        combined.total_answers = chunk.total_answers;
                        combined.unacked_count = chunk.unacked_count;
                        combined.counts_authoritative = chunk.counts_authoritative;
                        if batch_len < ACK_WRITE_BATCH || chunk.unacked_count == 0 {
                            break;
                        }
                    }
                }

                if !updates.is_empty() {
                    // Warm the projection off-lock once so the short PK mutation
                    // transaction returns authoritative counts directly.
                    catch_up(&worker, &tid)?;
                    for update_chunk in updates.chunks(ACK_WRITE_BATCH) {
                        if !first_hold {
                            std::thread::sleep(CHUNK_PAUSE);
                        }
                        first_hold = false;
                        let chunk = worker
                            .state
                            .store
                            .lock_fair(|store| {
                                store.try_apply_answer_acks_chunk(&tid, update_chunk, false, 0)
                            })?
                            .expect("explicit updates never return None");
                        combined.changed |= chunk.changed;
                        combined.updated.extend(chunk.updated);
                        combined.failed.extend(chunk.failed);
                        if chunk.counts_authoritative {
                            combined.total_answers = chunk.total_answers;
                            combined.unacked_count = chunk.unacked_count;
                            combined.counts_authoritative = true;
                        } else {
                            combined.counts_authoritative = false;
                        }
                    }
                    if !combined.counts_authoritative {
                        catch_up(&worker, &tid)?;
                        let reader = worker.state.reader.lock();
                        let (total, unacked, _) = indexed_counts(&reader.conn, &tid)?;
                        combined.total_answers = total;
                        combined.unacked_count = unacked;
                        combined.counts_authoritative = true;
                    }
                } else if !combined.counts_authoritative
                    && (combined.changed || !combined.updated.is_empty())
                {
                    let _ = catch_up(&worker, &tid);
                    let reader = worker.state.reader.lock();
                    let (total, unacked, _) = indexed_counts(&reader.conn, &tid)?;
                    combined.total_answers = total;
                    combined.unacked_count = unacked;
                    combined.counts_authoritative = true;
                }

                // Deduplicate updated entries preserving latest status if an ID appeared in both ack_all and updates.
                let mut latest: HashMap<String, Value> = HashMap::new();
                let mut order: Vec<String> = Vec::new();
                for entry in combined.updated {
                    if let Some(id) = entry["id"].as_str() {
                        if !latest.contains_key(id) {
                            order.push(id.to_owned());
                        }
                        latest.insert(id.to_owned(), entry);
                    }
                }
                combined.updated = order
                    .into_iter()
                    .filter_map(|id| latest.remove(&id))
                    .collect();
                Ok::<_, anyhow::Error>(combined)
            })
            .await
            .context("Writing answer acks")??;

            if outcome.changed {
                core.emit("river-pilot-changed", thread_id)?;
            }
            Ok(json!({
                "updated": outcome.updated,
                "unsupported": [],
                "unsupportedAll": false,
                "failed": outcome.failed,
                "totalAnswers": outcome.total_answers,
                "unackedCount": outcome.unacked_count,
            }))
        }
        crate::peers::Owner::Peer(host) => {
            let Some(peer) = core.state.peers.get(&host) else {
                let error =
                    format!("{LINK_ERROR}thread's host {host} is not linked to this daemon");
                let failed: Vec<Value> = parsed
                    .updates
                    .iter()
                    .map(|u| json!({"id": u.id, "error": error}))
                    .collect();
                return Ok(json!({
                    "updated": [],
                    "unsupported": [],
                    "unsupportedAll": false,
                    "failed": if failed.is_empty() { vec![json!({"id": "", "error": error})] } else { failed },
                }));
            };
            match peer.capability(crate::link::THREAD_ANSWERS) {
                Some(false) => {
                    // Connected peer's hello explicitly omits `THREAD_ANSWERS`
                    // (confirmed pre-capability build): signal local-only fallback.
                    let unsupported: Vec<String> =
                        parsed.updates.iter().map(|u| u.id.clone()).collect();
                    return Ok(json!({
                        "updated": [],
                        "unsupported": unsupported,
                        "unsupportedAll": parsed.ack_all,
                        "failed": [],
                    }));
                }
                None => {
                    // Peer is offline or its hello capabilities are not yet known:
                    // return a retryable offline failure instead of misclassifying
                    // a capable owner as a legacy peer and persisting local-only acks.
                    let error = format!(
                        "{LINK_ERROR}{} is offline",
                        crate::peers::host_name(core, &host)
                    );
                    let failed: Vec<Value> = parsed
                        .updates
                        .iter()
                        .map(|u| json!({"id": u.id, "error": error}))
                        .collect();
                    return Ok(json!({
                        "updated": [],
                        "unsupported": [],
                        "unsupportedAll": false,
                        "failed": if failed.is_empty() { vec![json!({"id": "", "error": error})] } else { failed },
                    }));
                }
                Some(true) => {}
            }
            let required_flags = {
                let store = core.state.store.lock();
                crate::warps::union_local_flags(&store, &[thread_id])?
            };
            let request = Request::Workflow {
                thread_id: thread_id.to_owned(),
                operation: "set_answer_acks".to_owned(),
                input: Some(json!({
                    "updates": parsed.updates,
                    "ackAll": parsed.ack_all,
                    "local": true,
                })),
            };
            match peer.call_requiring_flags(request, required_flags).await {
                Ok(reply) => Ok(reply),
                Err(error) => {
                    let message = format!("{error:#}");
                    if is_unknown_operation(&message, "set_answer_acks") {
                        let unsupported: Vec<String> =
                            parsed.updates.iter().map(|u| u.id.clone()).collect();
                        Ok(json!({
                            "updated": [],
                            "unsupported": unsupported,
                            "unsupportedAll": parsed.ack_all,
                            "failed": [],
                        }))
                    } else {
                        Err(error)
                    }
                }
            }
        }
    }
}
