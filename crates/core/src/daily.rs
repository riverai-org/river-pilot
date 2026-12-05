//! Daily (`Config::daily`): one shared outline page per local date, plus
//! subpages that blocks open. Every thread and the user write to the same
//! pages; a block does nothing by itself. Agents and the Daily view change
//! pages through the same [`DailyOp`]s, and the store enforces what an agent
//! may change: it may add items and check any block, but rewrites and
//! deletes only what it wrote.
//!
//! A stored file is a copy owned by Daily, so it outlives the worktree that
//! produced it, and it can be linked to any number of subpages.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::Core,
    store::{Store, rows},
};

/// The author of what the user wrote; any other author is a thread ID.
pub const USER: &str = "user";
/// Most agent-written items under one block: an ASD-STE100 procedure.
pub const MAX_STEPS: usize = 7;
/// Most words in one agent-written item under a block.
pub const MAX_STEP_WORDS: usize = 20;
/// Largest file Daily stores.
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Largest stored text the UI reads back for a preview.
const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;
/// Position gap below which a block's siblings are renumbered.
const MIN_GAP: f64 = 1e-6;
const OFF: &str = "Daily is off; turn it on in Settings or set daily = true";

/// One checkbox item of a day's outline.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub id: String,
    pub date: String,
    /// The block this one is nested under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub position: f64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked: bool,
    /// Inline Markdown.
    pub text: String,
    /// [`USER`] or the thread that wrote it.
    pub author: String,
    /// The subpage this block opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// The earlier block this one was carried over from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<Carried>,
    /// The later day this unchecked item was carried over to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_to: Option<String>,
    /// An agent changed it since the user last opened it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    /// Each thread's latest change, for its transcript's pointers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched: Vec<Touch>,
    pub created_at: String,
    pub updated_at: String,
    /// Counts text edits; an edit naming an older revision is rejected.
    pub revision: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Carried {
    pub date: String,
    pub block: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Touch {
    pub thread: String,
    pub at: String,
}

/// Details, artifacts, and results behind one block.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub id: String,
    pub title: String,
    /// Markdown.
    #[serde(default)]
    pub body: String,
    /// The block that opens it, and that block's day.
    pub block: String,
    pub date: String,
    pub author: String,
    #[serde(default)]
    pub results: Vec<Entry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched: Vec<Touch>,
    pub created_at: String,
    pub updated_at: String,
    /// Counts title and body edits.
    pub revision: u64,
}

/// One result on a subpage's timeline.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub at: String,
    pub author: String,
    /// Markdown.
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Image,
    Html,
    Markdown,
    Text,
    Other,
    Link,
}

impl FileKind {
    fn of(name: &str) -> Self {
        let extension = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" => Self::Image,
            "html" | "htm" | "svg" => Self::Html,
            "md" | "markdown" => Self::Markdown,
            "txt" | "csv" | "tsv" | "json" | "jsonl" | "log" | "yaml" | "yml" | "toml" => {
                Self::Text
            }
            _ => Self::Other,
        }
    }

    fn textual(self) -> bool {
        matches!(self, Self::Html | Self::Markdown | Self::Text)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DailyFile {
    pub id: String,
    pub name: String,
    pub kind: FileKind,
    /// Daily's own copy, for every kind except `link`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub size: u64,
    pub author: String,
    pub at: String,
    /// Subpages this file is linked to.
    #[serde(default)]
    pub pages: Vec<String>,
}

/// A block or subpage a thread changed, at its latest change.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Moment {
    pub id: String,
    pub kind: &'static str,
    pub date: String,
    pub label: String,
    pub at: String,
    pub unread: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DailyOp {
    Read {
        /// A day as YYYY-MM-DD; defaults to today.
        date: Option<String>,
        /// A subpage ID.
        page: Option<String>,
    },
    Add {
        /// A day as YYYY-MM-DD; defaults to today.
        date: Option<String>,
        /// A block ID to nest the items under; omit for the end of the day.
        under: Option<String>,
        /// One checkbox item each, in inline Markdown.
        items: Vec<String>,
    },
    Check {
        /// A block ID.
        block: String,
        checked: bool,
    },
    Edit {
        /// A block ID.
        block: String,
        /// The item's revision from read.
        revision: u64,
        text: String,
    },
    Delete {
        /// A block ID.
        block: String,
    },
    CreatePage {
        /// A block ID.
        block: String,
        title: String,
        /// Markdown.
        #[serde(default)]
        body: String,
    },
    UpdatePage {
        /// A subpage ID.
        page: String,
        /// The item's revision from read.
        revision: u64,
        title: Option<String>,
        /// Markdown.
        body: Option<String>,
    },
    Result {
        /// A subpage ID.
        page: String,
        text: String,
        /// IDs of files from attach to show with this result.
        #[serde(default)]
        files: Vec<String>,
    },
    Attach {
        /// A subpage ID.
        page: String,
        /// A file in your workspace, relative or absolute; Daily keeps a copy.
        path: Option<String>,
        /// Inline text such as HTML, SVG, Markdown, or CSV; name sets its type.
        content: Option<String>,
        url: Option<String>,
        /// File name; required with content.
        name: Option<String>,
    },
    /// A block the user typed, with the ID the view already shows.
    #[schemars(skip)]
    Insert {
        date: String,
        id: String,
        under: Option<String>,
        /// The sibling it follows; none for the first place.
        after: Option<String>,
        #[serde(default)]
        text: String,
    },
    /// Indent, outdent, or reorder a block within its day.
    #[schemars(skip)]
    Move {
        block: String,
        under: Option<String>,
        after: Option<String>,
    },
    /// The user opened a block or subpage.
    #[schemars(skip)]
    Seen {
        block: Option<String>,
        page: Option<String>,
    },
}

/// Where a file being attached came from, after the caller has read it.
pub enum Source {
    Bytes { name: String, data: Vec<u8> },
    Url { name: String, url: String },
}

impl Store {
    pub(crate) fn daily_schema(conn: &rusqlite::Connection) -> Result<()> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS daily_blocks(id TEXT PRIMARY KEY, date TEXT NOT NULL, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS daily_pages(id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS daily_files(id TEXT PRIMARY KEY, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS daily_carried(date TEXT PRIMARY KEY);
            CREATE INDEX IF NOT EXISTS daily_blocks_date ON daily_blocks(date);",
        )?;
        Ok(())
    }

    /// Applies a change other than `attach` for `actor` (a thread ID, or
    /// none for the user). `today` is the local date; its page first
    /// receives the unchecked items carried over from the latest earlier day.
    pub fn apply_daily(&mut self, today: &str, actor: Option<&str>, op: DailyOp) -> Result<Value> {
        let now = self.now()?;
        self.carry_over(today, &now)?;
        let author = actor.unwrap_or(USER);
        match op {
            DailyOp::Read {
                page: Some(page), ..
            } => self.daily_page_view(&page),
            DailyOp::Read { date, page: None } => {
                let date = day(date.as_deref().unwrap_or(today))?;
                self.daily_day(&date, today, actor)
            }
            DailyOp::Add { date, under, items } => {
                ensure!(!items.is_empty(), "items must not be empty");
                let (date, parent) = match under {
                    Some(under) => {
                        let parent = self.daily_block(&under)?;
                        (parent.date, Some(parent.id))
                    }
                    None => (day(date.as_deref().unwrap_or(today))?, None),
                };
                let items = items
                    .into_iter()
                    .map(|item| nonempty(item, "item"))
                    .collect::<Result<Vec<_>>>()?;
                if let (Some(parent), Some(_)) = (&parent, actor) {
                    self.check_steps(parent, &items)?;
                }
                let mut position = self.last_position(&date, parent.as_deref())?;
                let mut added = Vec::new();
                for text in items {
                    position += 1.0;
                    let mut block = Block {
                        id: Uuid::new_v4().to_string(),
                        date: date.clone(),
                        parent: parent.clone(),
                        position,
                        checked: false,
                        text,
                        author: author.to_owned(),
                        page: None,
                        carried_from: None,
                        carried_to: None,
                        unread: false,
                        touched: Vec::new(),
                        created_at: now.clone(),
                        updated_at: now.clone(),
                        revision: 1,
                    };
                    mark(&mut block.unread, &mut block.touched, actor, &now);
                    self.save_block(&block)?;
                    added.push(block);
                }
                Ok(json!({"added": added}))
            }
            DailyOp::Check { block, checked } => {
                let mut block = self.daily_block(&block)?;
                block.checked = checked;
                block.updated_at = now.clone();
                mark(&mut block.unread, &mut block.touched, actor, &now);
                self.save_block(&block)?;
                Ok(json!(block))
            }
            DailyOp::Edit {
                block,
                revision,
                text,
            } => {
                let mut block = self.daily_block(&block)?;
                may_rewrite(&block.author, actor, "block")?;
                ensure!(
                    block.revision == revision,
                    "Revision conflict: the block is at revision {}; read it again before editing",
                    block.revision
                );
                block.text = match actor {
                    Some(_) => nonempty(text, "text")?,
                    None => text,
                };
                if actor.is_some() && block.parent.is_some() {
                    check_words(std::slice::from_ref(&block.text))?;
                }
                block.revision += 1;
                block.updated_at = now.clone();
                mark(&mut block.unread, &mut block.touched, actor, &now);
                self.save_block(&block)?;
                Ok(json!(block))
            }
            DailyOp::Delete { block } => {
                let block = self.daily_block(&block)?;
                may_rewrite(&block.author, actor, "block")?;
                let blocks = self.daily_blocks(&block.date)?;
                let subtree = subtree(&blocks, &block.id);
                if let Some(thread) = actor {
                    ensure!(
                        subtree.iter().all(|b| b.author == thread),
                        "Others wrote items under this block; delete only what you wrote"
                    );
                    for page in subtree.iter().filter_map(|b| b.page.as_deref()) {
                        ensure!(
                            self.page_written_by(page, thread)?,
                            "Others wrote on a subpage under this block; delete only what you wrote"
                        );
                    }
                }
                let mut deleted = Vec::new();
                for removed in subtree {
                    self.conn
                        .execute("DELETE FROM daily_blocks WHERE id=?1", [&removed.id])?;
                    if let Some(page) = &removed.page {
                        self.release_page(page)?;
                    }
                    deleted.push(removed.id.clone());
                }
                Ok(json!({"deleted": deleted}))
            }
            DailyOp::CreatePage { block, title, body } => {
                let mut block = self.daily_block(&block)?;
                if let Some(page) = &block.page {
                    bail!("This block already opens subpage {page}; update it instead");
                }
                let mut page = Page {
                    id: Uuid::new_v4().to_string(),
                    title: nonempty(title, "title")?,
                    body,
                    block: block.id.clone(),
                    date: block.date.clone(),
                    author: author.to_owned(),
                    results: Vec::new(),
                    unread: false,
                    touched: Vec::new(),
                    created_at: now.clone(),
                    updated_at: now.clone(),
                    revision: 1,
                };
                mark(&mut page.unread, &mut page.touched, actor, &now);
                block.page = Some(page.id.clone());
                block.updated_at = now;
                self.save_page(&page)?;
                self.save_block(&block)?;
                Ok(json!(page))
            }
            DailyOp::UpdatePage {
                page,
                revision,
                title,
                body,
            } => {
                let mut page = self.daily_page(&page)?;
                may_rewrite(&page.author, actor, "subpage")?;
                ensure!(
                    page.revision == revision,
                    "Revision conflict: the subpage is at revision {}; read it again before updating",
                    page.revision
                );
                if let Some(title) = title {
                    page.title = nonempty(title, "title")?;
                }
                if let Some(body) = body {
                    page.body = body;
                }
                page.revision += 1;
                page.updated_at = now.clone();
                mark(&mut page.unread, &mut page.touched, actor, &now);
                self.save_page(&page)?;
                Ok(json!(page))
            }
            DailyOp::Result { page, text, files } => {
                let mut page = self.daily_page(&page)?;
                for file in &files {
                    self.link(file, &page.id)?;
                }
                page.results.push(Entry {
                    at: now.clone(),
                    author: author.to_owned(),
                    text: nonempty(text, "text")?,
                    files,
                });
                page.updated_at = now.clone();
                mark(&mut page.unread, &mut page.touched, actor, &now);
                self.save_page(&page)?;
                Ok(json!(page))
            }
            DailyOp::Insert {
                date,
                id,
                under,
                after,
                text,
            } => {
                ensure!(actor.is_none(), "insert is for the Daily view; use add");
                let date = day(&date)?;
                Uuid::parse_str(&id).context("A new block needs a UUID")?;
                ensure!(self.find_block(&id)?.is_none(), "Block {id} already exists");
                if let Some(under) = &under {
                    ensure!(
                        self.daily_block(under)?.date == date,
                        "A block nests only under a block of the same day"
                    );
                }
                let block = Block {
                    position: self.slot(&date, under.as_deref(), after.as_deref(), &id)?,
                    id,
                    date,
                    parent: under,
                    checked: false,
                    text,
                    author: USER.to_owned(),
                    page: None,
                    carried_from: None,
                    carried_to: None,
                    unread: false,
                    touched: Vec::new(),
                    created_at: now.clone(),
                    updated_at: now,
                    revision: 1,
                };
                self.save_block(&block)?;
                Ok(json!(block))
            }
            DailyOp::Move {
                block,
                under,
                after,
            } => {
                ensure!(actor.is_none(), "move is for the Daily view");
                let mut block = self.daily_block(&block)?;
                if let Some(under) = &under {
                    let blocks = self.daily_blocks(&block.date)?;
                    ensure!(
                        blocks.iter().any(|b| b.id == *under),
                        "A block nests only under a block of the same day"
                    );
                    ensure!(
                        !subtree(&blocks, &block.id).iter().any(|b| b.id == *under),
                        "A block cannot nest under itself"
                    );
                }
                block.position =
                    self.slot(&block.date, under.as_deref(), after.as_deref(), &block.id)?;
                block.parent = under;
                block.updated_at = now;
                self.save_block(&block)?;
                Ok(json!(block))
            }
            DailyOp::Seen { block, page } => {
                ensure!(actor.is_none(), "seen is for the Daily view");
                if let Some(block) = block {
                    let mut block = self.daily_block(&block)?;
                    if block.unread {
                        block.unread = false;
                        self.save_block(&block)?;
                    }
                }
                if let Some(page) = page {
                    let mut page = self.daily_page(&page)?;
                    if page.unread {
                        page.unread = false;
                        self.save_page(&page)?;
                    }
                }
                Ok(json!({"unread": self.daily_unread()?.0}))
            }
            DailyOp::Attach { .. } => bail!("attach stores a file; use daily::run"),
        }
    }

    /// Copies the latest earlier day's unchecked top-level items, with
    /// the items under them, to the end of `today`, once per day. Each
    /// original stays on its day, marked with the day it was carried to.
    fn carry_over(&mut self, today: &str, now: &str) -> Result<()> {
        let done: Option<String> = self
            .conn
            .query_row(
                "SELECT date FROM daily_carried WHERE date=?1",
                [today],
                |row| row.get(0),
            )
            .optional()?;
        if done.is_some() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        let previous: Option<String> = self.conn.query_row(
            "SELECT MAX(date) FROM daily_blocks WHERE date<?1",
            [today],
            |row| row.get(0),
        )?;
        if let Some(previous) = previous {
            let blocks = self.daily_blocks(&previous)?;
            let mut position = self.last_position(today, None)?;
            for original in blocks
                .iter()
                .filter(|b| b.parent.is_none() && !b.checked && b.carried_to.is_none())
            {
                position += 1.0;
                self.copy_tree(&blocks, original, today, None, position, now)?;
                let mut original = original.clone();
                original.carried_to = Some(today.to_owned());
                self.save_block(&original)?;
            }
        }
        self.conn
            .execute("INSERT INTO daily_carried VALUES(?1)", [today])?;
        tx.commit()?;
        Ok(())
    }

    /// Copies `block` and everything under it to `date`. Subpages follow the
    /// copy.
    fn copy_tree(
        &self,
        blocks: &[Block],
        block: &Block,
        date: &str,
        parent: Option<&str>,
        position: f64,
        now: &str,
    ) -> Result<()> {
        let copy = Block {
            id: Uuid::new_v4().to_string(),
            date: date.to_owned(),
            parent: parent.map(str::to_owned),
            position,
            carried_from: parent.is_none().then(|| Carried {
                date: block.date.clone(),
                block: block.id.clone(),
            }),
            carried_to: None,
            unread: false,
            touched: Vec::new(),
            created_at: now.to_owned(),
            updated_at: now.to_owned(),
            revision: 1,
            ..block.clone()
        };
        if let Some(page) = &copy.page {
            let mut page = self.daily_page(page)?;
            page.block = copy.id.clone();
            page.date = date.to_owned();
            self.save_page(&page)?;
        }
        self.save_block(&copy)?;
        for child in blocks
            .iter()
            .filter(|b| b.parent.as_deref() == Some(&block.id))
        {
            self.copy_tree(blocks, child, date, Some(&copy.id), child.position, now)?;
        }
        Ok(())
    }

    fn daily_day(&self, date: &str, today: &str, actor: Option<&str>) -> Result<Value> {
        let blocks = self.daily_blocks(date)?;
        let mut pages = Vec::new();
        let mut seen = HashSet::new();
        for page in blocks.iter().filter_map(|b| b.page.as_deref()) {
            if seen.insert(page) {
                let page = self.daily_page(page)?;
                pages.push(json!({
                    "id": page.id,
                    "title": page.title,
                    "author": page.author,
                    "results": page.results.len(),
                    "unread": page.unread,
                }));
            }
        }
        let (unread, unread_dates) = self.daily_unread()?;
        let mut view = json!({
            "date": date,
            "today": today,
            "blocks": outline(&blocks, None),
            "pages": pages,
            "unread": unread,
            "unreadDates": unread_dates,
        });
        if let Some(thread) = actor {
            view["you"] = json!(thread);
        }
        Ok(view)
    }

    fn daily_page_view(&self, id: &str) -> Result<Value> {
        let page = self.daily_page(id)?;
        let files: Vec<DailyFile> = self
            .daily_files()?
            .into_iter()
            .filter(|file| file.pages.contains(&page.id))
            .collect();
        let block = self.find_block(&page.block)?;
        Ok(json!({
            "page": page,
            "files": files,
            "block": block.map(|b| json!({"id": b.id, "date": b.date, "text": b.text})),
        }))
    }

    /// How many blocks and subpages are unread, and on which days.
    fn daily_unread(&self) -> Result<(usize, Vec<String>)> {
        let mut query = self.conn.prepare(
            "SELECT date FROM daily_blocks WHERE json_extract(body,'$.unread')=1
            UNION ALL SELECT json_extract(body,'$.date') FROM daily_pages WHERE json_extract(body,'$.unread')=1",
        )?;
        let dates = query
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let count = dates.len();
        let mut days: Vec<String> = dates
            .into_iter()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        days.sort();
        Ok((count, days))
    }

    /// Every block and subpage `thread` changed, at its latest change by
    /// that thread, oldest first.
    pub fn daily_moments(&self, thread: &str) -> Result<Vec<Moment>> {
        let touched = |touched: &[Touch]| {
            touched
                .iter()
                .find(|touch| touch.thread == thread)
                .map(|touch| touch.at.clone())
        };
        let query = |table: &str| {
            rows(
                &self.conn,
                &format!(
                    "SELECT body FROM {table} WHERE EXISTS
                    (SELECT 1 FROM json_each(body,'$.touched') WHERE json_extract(value,'$.thread')=?1)"
                ),
                [thread],
            )
        };
        let mut moments = Vec::new();
        for value in query("daily_blocks")? {
            let block: Block = serde_json::from_value(value)?;
            if let Some(at) = touched(&block.touched) {
                moments.push(Moment {
                    id: block.id,
                    kind: "block",
                    date: block.date,
                    label: block.text,
                    at,
                    unread: block.unread,
                });
            }
        }
        for value in query("daily_pages")? {
            let page: Page = serde_json::from_value(value)?;
            if let Some(at) = touched(&page.touched) {
                moments.push(Moment {
                    id: page.id,
                    kind: "page",
                    date: page.date,
                    label: page.title,
                    at,
                    unread: page.unread,
                });
            }
        }
        moments.sort_by(|a, b| a.at.cmp(&b.at));
        Ok(moments)
    }

    /// A day's blocks in sibling order.
    fn daily_blocks(&self, date: &str) -> Result<Vec<Block>> {
        let mut blocks: Vec<Block> = rows(
            &self.conn,
            "SELECT body FROM daily_blocks WHERE date=?1",
            [date],
        )?
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()?;
        blocks.sort_by(|a, b| a.position.total_cmp(&b.position));
        Ok(blocks)
    }

    fn find_block(&self, id: &str) -> Result<Option<Block>> {
        let body: Option<String> = self
            .conn
            .query_row("SELECT body FROM daily_blocks WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        body.map(|body| serde_json::from_str(&body).context("decoding Daily block"))
            .transpose()
    }

    fn daily_block(&self, id: &str) -> Result<Block> {
        self.find_block(id)?
            .with_context(|| format!("No block {id} on Daily"))
    }

    fn daily_page(&self, id: &str) -> Result<Page> {
        let body: Option<String> = self
            .conn
            .query_row("SELECT body FROM daily_pages WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        serde_json::from_str(&body.with_context(|| format!("No subpage {id} on Daily"))?)
            .context("decoding Daily subpage")
    }

    fn daily_files(&self) -> Result<Vec<DailyFile>> {
        rows(
            &self.conn,
            "SELECT body FROM daily_files ORDER BY json_extract(body,'$.at')",
            [],
        )?
        .into_iter()
        .map(|value| Ok(serde_json::from_value(value)?))
        .collect()
    }

    pub(crate) fn daily_file(&self, id: &str) -> Result<DailyFile> {
        let body: Option<String> = self
            .conn
            .query_row("SELECT body FROM daily_files WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        serde_json::from_str(&body.with_context(|| format!("No file {id} on Daily"))?)
            .context("decoding Daily file")
    }

    fn save_block(&self, block: &Block) -> Result<()> {
        self.conn.execute(
            "INSERT INTO daily_blocks VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET date=excluded.date, body=excluded.body",
            params![block.id, block.date, serde_json::to_string(block)?],
        )?;
        Ok(())
    }

    fn save_page(&self, page: &Page) -> Result<()> {
        self.conn.execute(
            "INSERT INTO daily_pages VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            params![page.id, serde_json::to_string(page)?],
        )?;
        Ok(())
    }

    fn save_file(&self, file: &DailyFile) -> Result<()> {
        self.conn.execute(
            "INSERT INTO daily_files VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            params![file.id, serde_json::to_string(file)?],
        )?;
        Ok(())
    }

    fn link(&self, file: &str, page: &str) -> Result<()> {
        let mut file = self.daily_file(file)?;
        if !file.pages.iter().any(|linked| linked == page) {
            file.pages.push(page.to_owned());
            self.save_file(&file)?;
        }
        Ok(())
    }

    /// Deletes a subpage no remaining block opens, with the stored files
    /// linked to it alone.
    /// Whether `thread` wrote a subpage and everything on it: its results
    /// and the files linked to it.
    fn page_written_by(&self, page: &str, thread: &str) -> Result<bool> {
        let page = self.daily_page(page)?;
        Ok(page.author == thread
            && page.results.iter().all(|entry| entry.author == thread)
            && self
                .daily_files()?
                .iter()
                .filter(|file| file.pages.contains(&page.id))
                .all(|file| file.author == thread))
    }

    fn release_page(&self, page: &str) -> Result<()> {
        let opened: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM daily_blocks WHERE json_extract(body,'$.page')=?1",
            [page],
            |row| row.get(0),
        )?;
        if opened > 0 {
            return Ok(());
        }
        self.conn
            .execute("DELETE FROM daily_pages WHERE id=?1", [page])?;
        for mut file in self.daily_files()? {
            if !file.pages.iter().any(|linked| linked == page) {
                continue;
            }
            file.pages.retain(|linked| linked != page);
            if !file.pages.is_empty() {
                self.save_file(&file)?;
                continue;
            }
            self.conn
                .execute("DELETE FROM daily_files WHERE id=?1", [&file.id])?;
            if let Some(path) = &file.path {
                match fs_err::remove_file(path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error.into());
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Records a file whose bytes (if any) are already at its path, linked
    /// to `page`.
    pub(crate) fn add_daily_file(
        &mut self,
        mut file: DailyFile,
        page: &str,
        actor: Option<&str>,
    ) -> Result<DailyFile> {
        let mut page = self.daily_page(page)?;
        file.pages = vec![page.id.clone()];
        self.save_file(&file)?;
        mark(&mut page.unread, &mut page.touched, actor, &file.at);
        page.updated_at = file.at.clone();
        self.save_page(&page)?;
        Ok(file)
    }

    /// The position after the last child of `parent` on `date`.
    fn last_position(&self, date: &str, parent: Option<&str>) -> Result<f64> {
        Ok(self
            .daily_blocks(date)?
            .iter()
            .filter(|b| b.parent.as_deref() == parent)
            .map(|b| b.position)
            .fold(0.0, f64::max))
    }

    /// The position that places `moving` under `parent`, right after
    /// `after` or first. Siblings packed too tightly are renumbered.
    fn slot(
        &self,
        date: &str,
        parent: Option<&str>,
        after: Option<&str>,
        moving: &str,
    ) -> Result<f64> {
        let mut siblings: Vec<Block> = self
            .daily_blocks(date)?
            .into_iter()
            .filter(|b| b.parent.as_deref() == parent && b.id != moving)
            .collect();
        let index = match after {
            Some(after) => Some(
                siblings
                    .iter()
                    .position(|b| b.id == after)
                    .with_context(|| format!("No block {after} at that place"))?,
            ),
            None => None,
        };
        let between = |siblings: &[Block]| {
            let previous = index.map(|i| siblings[i].position);
            let next = siblings.get(index.map_or(0, |i| i + 1)).map(|b| b.position);
            match (previous, next) {
                (Some(previous), Some(next)) => (previous + next) / 2.0,
                (Some(previous), None) => previous + 1.0,
                (None, Some(next)) => next - 1.0,
                (None, None) => 1.0,
            }
        };
        let position = between(&siblings);
        let crowded = siblings
            .iter()
            .any(|b| (b.position - position).abs() < MIN_GAP);
        if !crowded {
            return Ok(position);
        }
        for (number, sibling) in siblings.iter_mut().enumerate() {
            sibling.position = number as f64 + 1.0;
            self.save_block(sibling)?;
        }
        Ok(between(&siblings))
    }

    /// Rejects an agent's checklist under `parent` that would exceed the
    /// ASD-STE100 limits on steps per procedure and words per step.
    fn check_steps(&self, parent: &str, items: &[String]) -> Result<()> {
        let date = self.daily_block(parent)?.date;
        let written = self
            .daily_blocks(&date)?
            .iter()
            .filter(|b| b.parent.as_deref() == Some(parent) && b.author != USER)
            .count();
        ensure!(
            written + items.len() <= MAX_STEPS,
            "A checklist under a block holds at most {MAX_STEPS} agent-written items; this block has {written}, so add at most {}. Combine steps, or delete finished items you wrote.",
            MAX_STEPS.saturating_sub(written)
        );
        check_words(items)
    }
}

fn check_words(items: &[String]) -> Result<()> {
    for (index, item) in items.iter().enumerate() {
        let words = item.split_whitespace().count();
        ensure!(
            words <= MAX_STEP_WORDS,
            "Item {} has {words} words; write one instruction of at most {MAX_STEP_WORDS} words",
            index + 1
        );
    }
    Ok(())
}

/// Marks an item an agent changed: unread until the user opens it, with the
/// agent's latest change recorded. The user's own changes are already seen.
fn mark(unread: &mut bool, touched: &mut Vec<Touch>, actor: Option<&str>, now: &str) {
    match actor {
        Some(thread) => {
            *unread = true;
            touched.retain(|touch| touch.thread != thread);
            touched.push(Touch {
                thread: thread.to_owned(),
                at: now.to_owned(),
            });
        }
        None => *unread = false,
    }
}

/// The user may change anything; an agent only what it wrote.
fn may_rewrite(author: &str, actor: Option<&str>, what: &str) -> Result<()> {
    match actor {
        Some(thread) if thread != author && author == USER => bail!(
            "The user wrote this {what}; you may check it, add items under it, or add results, but not rewrite or delete it"
        ),
        Some(thread) if thread != author => {
            bail!("Another thread wrote this {what}; edit or delete only what you wrote")
        }
        _ => Ok(()),
    }
}

/// A day's blocks in reading order: each followed by the blocks under it.
fn outline<'a>(blocks: &'a [Block], parent: Option<&str>) -> Vec<&'a Block> {
    blocks
        .iter()
        .filter(|b| b.parent.as_deref() == parent)
        .flat_map(|b| std::iter::once(b).chain(outline(blocks, Some(&b.id))))
        .collect()
}

/// `id` and every block nested under it, from one day's blocks.
fn subtree<'a>(blocks: &'a [Block], id: &str) -> Vec<&'a Block> {
    let mut found: Vec<&Block> = blocks.iter().filter(|b| b.id == id).collect();
    let mut index = 0;
    while index < found.len() {
        let parent = found[index].id.as_str();
        found.extend(
            blocks
                .iter()
                .filter(|b| b.parent.as_deref() == Some(parent)),
        );
        index += 1;
    }
    found
}

/// A date as YYYY-MM-DD.
fn day(date: &str) -> Result<String> {
    Ok(chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .with_context(|| format!("{date} is not a date as YYYY-MM-DD"))?
        .format("%Y-%m-%d")
        .to_string())
}

fn nonempty(value: String, field: &str) -> Result<String> {
    let value = value.trim().to_owned();
    ensure!(!value.is_empty(), "{field} must not be empty");
    Ok(value)
}

/// A file name safe to keep on disk: its last path segment, with anything
/// outside letters, digits, `.`, `-`, and `_` replaced.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.');
    if cleaned.is_empty() {
        "file".to_owned()
    } else {
        cleaned.chars().take(120).collect()
    }
}

/// Reads an `attach` request's source. `cwd` resolves a relative path:
/// the calling thread's workspace, or none for the UI, which sends absolute
/// paths. When called by an agent (`cwd.is_some()`), rejects files resolving
/// into River Pilot's config/data/state or sensitive credential directories.
pub fn source(op: &DailyOp, cwd: Option<&Path>) -> Result<Source> {
    let protected = river_pilot_harness::policy::ProtectedDirs::from_env();
    source_with(op, cwd, &protected)
}

pub(crate) fn source_with(
    op: &DailyOp,
    cwd: Option<&Path>,
    protected: &river_pilot_harness::policy::ProtectedDirs,
) -> Result<Source> {
    let DailyOp::Attach {
        path,
        content,
        url,
        name,
        ..
    } = op
    else {
        bail!("not an attach request");
    };
    match (path, content, url) {
        (Some(path), None, None) => {
            let trimmed = path.trim();
            let requested = Path::new(trimmed);
            let full = match cwd {
                Some(cwd) if requested.is_relative() => cwd.join(requested),
                _ if requested.is_absolute() => requested.to_path_buf(),
                _ => bail!("path must be absolute"),
            };
            if cwd.is_some() {
                let resolved = river_pilot_harness::policy::resolve_path(&full)
                    .with_context(|| format!("resolving Daily attach path {trimmed}"))?;
                if protected.is_sensitive_path(&resolved) {
                    bail!(
                        "Daily attach path {trimmed} ({}) cannot read from River Pilot's config/data/state or credential directories",
                        resolved.display()
                    );
                }
            }
            if !fs_err::metadata(&full)?.is_file() {
                bail!("{} is not a regular file", full.display());
            }
            // Read at most one byte past the limit: the file may grow, and
            // its metadata length is only advisory.
            let mut data = Vec::new();
            fs_err::File::open(&full)?
                .take(MAX_FILE_BYTES + 1)
                .read_to_end(&mut data)?;
            if data.len() as u64 > MAX_FILE_BYTES {
                bail!(
                    "{} is larger than the {MAX_FILE_BYTES} bytes Daily stores",
                    full.display()
                );
            }
            Ok(Source::Bytes {
                name: name.clone().unwrap_or_else(|| {
                    full.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "file".to_owned())
                }),
                data,
            })
        }
        (None, Some(content), None) => {
            let name = name.clone().context("name is required with content")?;
            if content.len() as u64 > MAX_FILE_BYTES {
                bail!("content exceeds {MAX_FILE_BYTES} bytes");
            }
            Ok(Source::Bytes {
                name,
                data: content.clone().into_bytes(),
            })
        }
        (None, None, Some(url)) => {
            if !url.starts_with("https://") && !url.starts_with("http://") {
                bail!("url must be http or https");
            }
            Ok(Source::Url {
                name: name.clone().unwrap_or_else(|| url.clone()),
                url: url.clone(),
            })
        }
        _ => bail!("Give exactly one of path, content, or url"),
    }
}

/// Runs a Daily operation for `actor` (a thread ID, or none for the user)
/// while Daily is `enabled`. `files` is the directory of stored copies.
/// Attached files are read and written without holding the store lock.
pub fn run(
    store: &crate::store_lock::StoreLock,
    files: &Path,
    enabled: bool,
    today: &str,
    actor: Option<&str>,
    op: DailyOp,
) -> Result<Value> {
    ensure!(enabled, OFF);
    let DailyOp::Attach { page, .. } = &op else {
        return store.lock().apply_daily(today, actor, op);
    };
    let cwd = match actor {
        Some(thread) => {
            let thread = store.lock().thread(thread)?;
            crate::legacy::require_local(&thread, "Attaching a file to Daily")?;
            Some(PathBuf::from(thread.cwd))
        }
        None => None,
    };
    let now = {
        let store = store.lock();
        store.daily_page(page)?;
        store.now()?
    };
    let id = Uuid::new_v4().to_string();
    let author = actor.unwrap_or(USER).to_owned();
    let file = match source(&op, cwd.as_deref())? {
        Source::Url { name, url } => DailyFile {
            id,
            name,
            kind: FileKind::Link,
            path: None,
            url: Some(url),
            size: 0,
            author,
            at: now,
            pages: Vec::new(),
        },
        Source::Bytes { name, data } => {
            fs_err::create_dir_all(files)?;
            let path = files.join(format!("{id}-{}", safe_name(&name)));
            crate::records::atomic_write_bytes(&path, &data)?;
            DailyFile {
                id,
                kind: FileKind::of(&name),
                name,
                path: Some(path.to_string_lossy().into_owned()),
                url: None,
                size: data.len() as u64,
                author,
                at: now,
                pages: Vec::new(),
            }
        }
    };
    let stored = file.path.clone();
    let added = store.lock().add_daily_file(file, page, actor);
    if added.is_err()
        && let Some(path) = stored
    {
        fs_err::remove_file(path).ok();
    }
    Ok(json!(added?))
}

fn today() -> String {
    chrono::Local::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string()
}

/// Runs a Daily operation from the app and tells the UI Daily changed.
pub fn execute(core: &Core, actor: Option<&str>, op: DailyOp) -> Result<Value> {
    let state = &core.state;
    let enabled = state.config.lock().daily;
    let read = matches!(op, DailyOp::Read { .. });
    let result = run(
        &state.store,
        &state.root.join("daily"),
        enabled,
        &today(),
        actor,
        op,
    )?;
    if !read {
        core.emit("river-pilot-daily", ())?;
    }
    Ok(result)
}

/// The Daily view's reads: a day or subpage, a stored file's text, and a
/// thread's moments for its transcript pointers.
pub fn backend(core: &Core, method: &str, params: &Value) -> Result<Value> {
    let state = &core.state;
    ensure!(state.config.lock().daily, OFF);
    let text = |key: &str| params[key].as_str().map(str::to_owned);
    match method {
        "daily" => execute(
            core,
            None,
            DailyOp::Read {
                date: text("date"),
                page: text("page"),
            },
        ),
        "daily_file_text" => {
            let file = text("file").context("A file is required")?;
            Ok(json!(file_text(&state.store, &file)?))
        }
        "daily_moments" => {
            let thread = text("thread").context("A thread is required")?;
            Ok(json!(state.store.lock().daily_moments(&thread)?))
        }
        other => bail!("Unknown Daily operation: {other}"),
    }
}

/// The text of a stored HTML, Markdown, or text file, for previews.
pub fn file_text(store: &crate::store_lock::StoreLock, file: &str) -> Result<String> {
    let file = store.lock().daily_file(file)?;
    ensure!(file.kind.textual(), "{} is not a text file", file.name);
    ensure!(
        file.size <= MAX_TEXT_BYTES,
        "{} is too large to preview",
        file.name
    );
    let path = file.path.context("stored file has no path")?;
    fs_err::read_to_string(path).context("reading stored file")
}
