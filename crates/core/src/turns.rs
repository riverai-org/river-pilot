//! The conversation as a reader sees it, folded from a thread's items into
//! `turns` rows. A row holds a run of items in seq order as entries. A
//! prompt, a reply, a question, an approval, an error or an alert is the
//! item itself with its seq, without its thread id, its tool output or
//! the copy of its text in `message`, and with every string cut to `HEAD`
//! bytes; `textBytes` is the length of a cut `text`. A plan or brief the
//! thread created is shown too, as its card. Every run of tool calls,
//! reasoning, peer events, thread-to-thread requests, notices and
//! background prose between them is one `work` summary. A prompt starts a row, and a row closes at
//! `ROW_ITEMS` items or `ROW_BYTES` of entries, so a row's content
//! depends only on the item it starts at: a fold from any row's first
//! item rebuilds that row and the rows after it.

use chrono::DateTime;
use serde_json::{Value, json};

/// The bytes of any one string an entry carries: a phone's screen of text.
pub const HEAD: usize = 1024;
/// The bytes of entries after which the next entry starts a row, so the
/// newest row of a thread costs a reader about a screen.
const ROW_BYTES: usize = 1024;
/// The items after which the next item starts a row.
const ROW_ITEMS: i64 = 64;
/// What a `work` entry counts toward `ROW_BYTES`.
const WORK_BYTES: usize = 192;

/// One `turns` row: the items from `seq` through `through`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub seq: i64,
    pub through: i64,
    pub items: i64,
    pub body: String,
}

/// What an item is to a reader of the conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// What someone asked: it starts a row.
    Prompt,
    Entry,
    Work,
    /// An assistant item that ended without text or attachments: counted, never shown.
    Empty,
}

fn has_text(item: &Value) -> bool {
    item["text"]
        .as_str()
        .is_some_and(|text| !text.trim().is_empty())
}

/// The tools whose result is a document the user keeps seeing, as a card.
const CREATED_DOCUMENTS: &[&str] = &["create_plan", "create_brief"];

/// The `{id, title, summary}` of the document a finished `create_plan` or
/// `create_brief` call of this thread saved.
fn created_document(item: &Value) -> Option<Value> {
    let name = item["tool"]["name"].as_str()?;
    if !CREATED_DOCUMENTS.contains(&name)
        || item["state"] != "complete"
        || !item["originThreadId"].is_null()
    {
        return None;
    }
    let output: Value = serde_json::from_str(item["tool"]["output"].as_str()?).ok()?;
    let card = json!({"id": output["id"], "title": output["title"], "summary": output["summary"]});
    ["id", "title", "summary"]
        .iter()
        .all(|key| card[key].is_string())
        .then_some(card)
}

pub fn class(item: &Value) -> Class {
    match item["kind"].as_str() {
        Some("user") => {
            // As the window reads an item from before messages (`messageOf`).
            let work = match item["message"]["type"].as_str() {
                Some(kind) => kind == "notice" || kind == "request",
                None => {
                    item["answerTo"].is_null()
                        && (item["interruptedAt"].is_string()
                            || !item["from"].is_null()
                            || item["scheduled"] == true)
                }
            };
            if work { Class::Work } else { Class::Prompt }
        }
        Some("assistant") => {
            if item["state"] != "running"
                && !has_text(item)
                && item["attachments"].as_array().is_none_or(Vec::is_empty)
            {
                Class::Empty
            } else if item["display"] == "background" {
                Class::Work
            } else {
                Class::Entry
            }
        }
        Some("question" | "approval" | "error" | "system") => Class::Entry,
        Some("tool") if created_document(item).is_some() => Class::Entry,
        _ => Class::Work,
    }
}

/// The entry of a prompt or `Class::Entry` item, and the header of any
/// item: the item with its seq, without its thread id or tool output, and
/// with every string cut to `HEAD` bytes.
pub fn entry(mut item: Value, seq: i64) -> Value {
    // A running item's text changes without a change-log entry, so no row holds it.
    if item["state"] == "running" {
        item["text"] = json!("");
    }
    let mut entry = full_entry(item, seq);
    let text = entry["text"].as_str().map_or(0, str::len);
    cut(&mut entry);
    if text > HEAD
        && let Some(object) = entry.as_object_mut()
    {
        object.insert("textBytes".into(), json!(text));
    }
    entry
}

/// `entry` with every string whole, read from the item as it is now, a
/// running one's text so far among them: what a window that shows a thread
/// from its rows reads (`sync::TurnsArgs::full`). A created document's tool
/// output is only its card.
pub fn full_entry(mut item: Value, seq: i64) -> Value {
    let card = created_document(&item);
    if let Some(object) = item.as_object_mut() {
        object.remove("threadId");
        if let Some(tool) = object.get_mut("tool").and_then(Value::as_object_mut) {
            match card {
                Some(card) => tool.insert("output".into(), json!(card.to_string())),
                None => tool.remove("output"),
            };
        }
        if let Some(message) = object.get_mut("message").and_then(Value::as_object_mut) {
            message.remove("text");
        }
        object.insert("seq".into(), json!(seq));
    }
    item
}

fn cut(value: &mut Value) {
    match value {
        Value::String(text) if text.len() > HEAD => {
            let end = text.floor_char_boundary(HEAD);
            text.truncate(end);
        }
        Value::Array(values) => values.iter_mut().for_each(cut),
        Value::Object(fields) => fields.values_mut().for_each(cut),
        _ => {}
    }
}

struct Work {
    id: String,
    seq: i64,
    through: i64,
    events: u64,
    start_at: Option<String>,
    end_at: Option<String>,
    unfinished: u64,
    last_tool: Option<String>,
    /// The videos the run's tool calls attached, newest last, at most `VIDEOS`.
    videos: Vec<Value>,
}

/// The videos a `work` entry carries, which show below the work while it is folded.
const VIDEOS: usize = 8;

impl Work {
    fn entry(self) -> Value {
        json!({
            "kind": "work",
            "id": self.id,
            "seq": self.seq,
            "through": self.through,
            "events": self.events,
            "startAt": self.start_at,
            "endAt": self.end_at,
            "unfinished": self.unfinished,
            "lastTool": self.last_tool,
            "videos": self.videos,
        })
    }
}

// Seq order is not time order: a peer event keeps the time its sender wrote it.
fn before(at: &str, than: &str) -> bool {
    matches!(
        (DateTime::parse_from_rfc3339(at), DateTime::parse_from_rfc3339(than)),
        (Ok(at), Ok(than)) if at < than
    )
}

struct Open {
    seq: i64,
    through: i64,
    items: i64,
    bytes: usize,
    entries: Vec<Value>,
    work: Option<Work>,
}

impl Open {
    fn close(mut self) -> Row {
        self.entries.extend(self.work.take().map(Work::entry));
        Row {
            seq: self.seq,
            through: self.through,
            items: self.items,
            body: json!({"entries": self.entries}).to_string(),
        }
    }
}

/// Folds items pushed in seq order into rows.
#[derive(Default)]
pub struct Fold {
    open: Option<Open>,
}

impl Fold {
    /// Whether `item` would start a row: the fold holds no open row, or
    /// `item` closes it.
    pub fn starts_row(&self, item: &Value) -> bool {
        let Some(open) = &self.open else {
            return true;
        };
        let class = class(item);
        class == Class::Prompt
            || open.items >= ROW_ITEMS
            || (class == Class::Entry && open.bytes >= ROW_BYTES)
    }

    /// Adds the item at `seq`, and returns the row it closed.
    pub fn push(&mut self, seq: i64, item: Value) -> Option<Row> {
        let closed = if self.starts_row(&item) {
            self.open.take().map(Open::close)
        } else {
            None
        };
        let open = self.open.get_or_insert(Open {
            seq,
            through: seq,
            items: 0,
            bytes: 0,
            entries: Vec::new(),
            work: None,
        });
        open.through = seq;
        open.items += 1;
        match class(&item) {
            Class::Empty => {}
            Class::Work => {
                if open.work.is_none() {
                    open.bytes += WORK_BYTES;
                }
                let work = open.work.get_or_insert(Work {
                    id: item["id"].as_str().unwrap_or_default().to_owned(),
                    seq,
                    through: seq,
                    events: 0,
                    start_at: None,
                    end_at: None,
                    unfinished: 0,
                    last_tool: None,
                    videos: Vec::new(),
                });
                work.through = seq;
                // Hidden thoughts still anchor the run and contribute elapsed time.
                if item["kind"] != "reasoning" || has_text(&item) {
                    work.events += 1;
                }
                if matches!(item["state"].as_str(), Some("running" | "pending")) {
                    work.unfinished += 1;
                }
                let (at, ended) = (item["at"].as_str(), item["doneAt"].as_str());
                if let Some(at) = at
                    && work
                        .start_at
                        .as_deref()
                        .is_none_or(|start| before(at, start))
                {
                    work.start_at = Some(at.to_owned());
                }
                if let Some(ended) = ended.or(at)
                    && work.end_at.as_deref().is_none_or(|end| before(end, ended))
                {
                    work.end_at = Some(ended.to_owned());
                }
                if let Some(tool) = item["tool"]["name"].as_str() {
                    work.last_tool = Some(tool.to_owned());
                }
                let attachments = match item["kind"].as_str() {
                    Some("tool") => item["attachments"].as_array(),
                    _ => None,
                };
                for attachment in attachments.into_iter().flatten() {
                    let video = attachment["mediaType"]
                        .as_str()
                        .is_some_and(|kind| kind.starts_with("video/"));
                    if video
                        && !work
                            .videos
                            .iter()
                            .any(|seen| seen["path"] == attachment["path"])
                    {
                        work.videos.push(attachment.clone());
                        if work.videos.len() > VIDEOS {
                            work.videos.remove(0);
                        }
                    }
                }
            }
            Class::Prompt | Class::Entry => {
                open.entries.extend(open.work.take().map(Work::entry));
                let entry = entry(item, seq);
                open.bytes += entry.to_string().len();
                open.entries.push(entry);
            }
        }
        closed
    }

    /// The row still open, closed.
    pub fn finish(self) -> Option<Row> {
        self.open.map(Open::close)
    }
}
