//! The calls a client cache makes to a host and the shapes of their
//! results. Every field name on the wire is in this file.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};

/// What carries a call to a host and brings back its result as JSON text.
pub trait Host {
    fn call(&mut self, name: &str, args: &Value) -> Result<String>;
}

/// A call and its arguments, as they go on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Call {
    Directory {
        after: Option<(i64, String)>,
        #[serde(rename = "limitBytes")]
        limit: usize,
    },
    Sync {
        generation: String,
        after: i64,
        want: Vec<String>,
        #[serde(rename = "limitBytes")]
        limit: usize,
    },
    Turns {
        #[serde(rename = "threadId")]
        thread: String,
        before: Option<i64>,
        #[serde(rename = "limitRows")]
        rows: i64,
        #[serde(rename = "limitBytes")]
        limit: usize,
    },
    /// The newest `rows` rows of each thread, in order.
    Newest {
        #[serde(rename = "threadIds")]
        threads: Vec<String>,
        #[serde(rename = "limitRows")]
        rows: i64,
        #[serde(rename = "limitBytes")]
        limit: usize,
    },
    /// One chunk of an item's `part`, from byte `offset`.
    Body {
        #[serde(flatten)]
        body: Body,
        offset: i64,
        #[serde(rename = "limitBytes")]
        limit: usize,
    },
}

impl Call {
    pub fn name(&self) -> &'static str {
        match self {
            Call::Directory { .. } => "directory",
            Call::Sync { .. } => "sync",
            Call::Turns { .. } | Call::Newest { .. } => "turns",
            Call::Body { .. } => "body",
        }
    }
}

pub fn parse<'a, T: Deserialize<'a>>(call: &Call, text: &'a str) -> Result<T> {
    serde_json::from_str(text).with_context(|| format!("decoding the result of `{}`", call.name()))
}

/// One changed row of a host's change log: its body, or `None` when it is gone.
#[derive(Debug, Deserialize)]
pub struct Entry {
    pub seq: i64,
    pub tbl: String,
    pub key: String,
    pub row: Option<Box<RawValue>>,
}

#[derive(Debug, Deserialize)]
pub struct DirectoryPage {
    pub entries: Vec<Entry>,
    pub through: i64,
    pub generation: String,
    pub next: Option<(i64, String)>,
}

/// A `sync` result: the entries after the cursor, or `Rebase` when the
/// cursor names another store.
pub enum Sync {
    Batch(Batch),
    Rebase,
}

#[derive(Debug, Deserialize)]
pub struct Batch {
    pub entries: Vec<Entry>,
    pub through: i64,
    pub generation: String,
    pub more: bool,
}

#[derive(Deserialize)]
struct Rebase {
    #[serde(default)]
    rebase: bool,
}

impl Sync {
    pub fn parse(call: &Call, text: &str) -> Result<Sync> {
        match parse(call, text)? {
            Rebase { rebase: true } => Ok(Sync::Rebase),
            Rebase { rebase: false } => Ok(Sync::Batch(parse(call, text)?)),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct TurnsPage {
    pub entries: Vec<Entry>,
    pub generation: String,
    pub before: Option<i64>,
    /// The threads of a list-form call the page did not reach.
    #[serde(default)]
    pub rest: Vec<String>,
}

/// An item's `part` (`text` or `output`) in the turns row at seq `row`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Body {
    #[serde(rename = "threadId")]
    pub thread: String,
    #[serde(skip)]
    pub row: i64,
    #[serde(rename = "itemId")]
    pub item: String,
    pub part: String,
}

/// A `body` result: `text` holds the part's bytes from `offset`, of
/// `bytes` in all, and `next` is the following offset. Chunks of one
/// `hash` are of one version of the part.
#[derive(Debug, Deserialize)]
pub struct Chunk {
    #[serde(rename = "threadId")]
    pub thread: String,
    #[serde(rename = "itemId")]
    pub item: String,
    pub bytes: i64,
    pub offset: i64,
    pub text: String,
    pub next: Option<i64>,
    /// The SHA-256 of the part's whole bytes, compared for equality only;
    /// absent from a host older than it.
    pub hash: Option<Box<RawValue>>,
}

/// An `items` result: the headers of a row's items, as its entries carry
/// them; a call's header leaves its output to `body`.
#[derive(Debug, Deserialize)]
pub struct ItemsPage {
    #[serde(rename = "threadId")]
    pub thread: String,
    pub items: Vec<Item>,
    pub next: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct Item {
    pub id: String,
    pub seq: i64,
    pub kind: String,
    pub text: Option<String>,
    pub tool: Option<Tool>,
}

#[derive(Debug, Deserialize)]
pub struct Tool {
    pub name: String,
    #[serde(rename = "outputBytes")]
    pub output_bytes: Option<i64>,
}

/// What the cache files a row under.
#[derive(Debug, PartialEq, Eq)]
pub enum Row {
    /// A `directory` row. `needs` when the thread waits on the user,
    /// `gone` when it was deleted or retired.
    Thread {
        id: String,
        position: i64,
        needs: bool,
        gone: bool,
    },
    /// A `turns` row, keyed by its thread and the seq of its first item.
    Turn { thread: String, seq: i64 },
}

#[derive(Deserialize)]
struct DirectoryRow {
    body: ThreadFields,
}

#[derive(Deserialize)]
struct ThreadFields {
    #[serde(default)]
    position: i64,
    #[serde(default)]
    placement: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Deserialize)]
struct TurnRow {
    thread_id: String,
    seq: i64,
}

impl Entry {
    /// `None` for a table this cache does not hold.
    pub fn parse(&self) -> Result<Option<Row>> {
        let context = || format!("decoding the `{}` row {}", self.tbl, self.key);
        let row = match (self.tbl.as_str(), &self.row) {
            ("directory", None) => Row::Thread {
                id: self.key.clone(),
                position: 0,
                needs: false,
                gone: true,
            },
            ("directory", Some(raw)) => {
                let row: DirectoryRow = serde_json::from_str(raw.get()).with_context(context)?;
                Row::Thread {
                    id: self.key.clone(),
                    position: row.body.position,
                    needs: row.body.status.as_deref() == Some("waiting"),
                    gone: row.body.placement.as_deref() == Some("retired"),
                }
            }
            ("turns", None) => {
                let (thread, seq) = serde_json::from_str(&self.key).with_context(context)?;
                Row::Turn { thread, seq }
            }
            ("turns", Some(raw)) => {
                let row: TurnRow = serde_json::from_str(raw.get()).with_context(context)?;
                Row::Turn {
                    thread: row.thread_id,
                    seq: row.seq,
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(row))
    }
}
