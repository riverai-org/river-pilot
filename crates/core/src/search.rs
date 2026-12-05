//! Full-text search across thread transcripts.
//!
//! `item_search` is an FTS5 index of the text a person searches for: user,
//! peer, and agent messages, questions, and tool calls (name plus key
//! arguments), and, only while `search.toolOutput` is on, tool output.
//! Triggers on `items` keep it current; a background backfill indexes history
//! that predates the index or a change of the tool-output setting. Queries run
//! on a read-only connection, never under the main store lock.

use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::error;

use crate::{app::Core, model::Placement, store::Store};

/// Bump to rebuild the index after changing what a row holds.
const VERSION: i64 = 2;
const BATCH: i64 = 500;
const MAX_HITS: usize = 5_000;
const MAX_GROUPS: usize = 50;
const HITS_PER_GROUP: usize = 100;
const SCAN_BUDGET: Duration = Duration::from_millis(250);
const KINDS: &str = "'user','assistant','peer','question','tool'";
const ARGUMENTS: [&str; 8] = [
    "command",
    "path",
    "query",
    "pattern",
    "description",
    "url",
    "title",
    "message",
];

/// Whether the item in `body` belongs in the index: searchable kinds, with
/// streaming agent text and tool calls indexed once they finish.
fn indexable(body: &str) -> String {
    format!(
        "json_extract({body},'$.kind') IN ({KINDS}) AND NOT (json_extract({body},'$.kind') IN ('assistant','tool') AND json_extract({body},'$.state') IN ('running','pending'))"
    )
}

/// The `text, output, kind, tool` values of the index row for `body`.
fn columns(body: &str) -> String {
    let arguments = ARGUMENTS
        .map(|key| format!("json_extract({body},'$.tool.arguments.{key}')"))
        .join(",");
    format!(
        "CASE WHEN json_extract({body},'$.kind')='tool' THEN coalesce(nullif(concat_ws(' ',
            json_extract({body},'$.tool.name'),
            CASE json_type({body},'$.tool.arguments')
                WHEN 'object' THEN concat_ws(' ',{arguments})
                WHEN 'text' THEN substr(json_extract({body},'$.tool.arguments'),1,4000) END),''),
            substr(json_extract({body},'$.text'),1,2000))
        ELSE json_extract({body},'$.text') END,
        CASE WHEN json_extract({body},'$.kind')='tool' AND (SELECT tool_output FROM search_settings)
            THEN substr(json_extract({body},'$.tool.output'),1,65536) END,
        CASE json_extract({body},'$.kind')
            WHEN 'user' THEN CASE WHEN json_extract({body},'$.from') IS NOT NULL THEN 'peer' ELSE 'user' END
            WHEN 'assistant' THEN 'agent' WHEN 'question' THEN 'agent'
            ELSE json_extract({body},'$.kind') END,
        json_extract({body},'$.tool.name')"
    )
}

pub(crate) fn schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS search_settings(singleton INTEGER PRIMARY KEY CHECK(singleton=1), version INTEGER NOT NULL, tool_output INTEGER NOT NULL);",
    )?;
    let version: Option<i64> = conn
        .query_row("SELECT version FROM search_settings", [], |row| row.get(0))
        .optional()?;
    if version != Some(VERSION) {
        conn.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS item_search_insert;
            DROP TRIGGER IF EXISTS item_search_update;
            DROP TRIGGER IF EXISTS item_search_delete;
            DROP TABLE IF EXISTS item_search;
            INSERT INTO search_settings VALUES(1,{VERSION},0)
                ON CONFLICT(singleton) DO UPDATE SET version=excluded.version;
            DELETE FROM maintenance WHERE task='search_index';"
        ))?;
    }
    let insert = "INSERT INTO item_search(rowid,text,output,kind,tool,thread_id,item_id,seq)";
    conn.execute_batch(&format!(
        "CREATE VIRTUAL TABLE IF NOT EXISTS item_search USING fts5(
            text, output, kind UNINDEXED, tool UNINDEXED, thread_id UNINDEXED, item_id UNINDEXED, seq UNINDEXED,
            tokenize='unicode61 remove_diacritics 2');
        CREATE TRIGGER IF NOT EXISTS item_search_insert AFTER INSERT ON items WHEN {kind} BEGIN
            {insert} SELECT new.rowid,{columns},new.thread_id,new.id,new.seq WHERE {new};
        END;
        CREATE TRIGGER IF NOT EXISTS item_search_update AFTER UPDATE OF body,seq ON items WHEN {kind} BEGIN
            DELETE FROM item_search WHERE rowid=old.rowid;
            {insert} SELECT new.rowid,{columns},new.thread_id,new.id,new.seq WHERE {new};
        END;
        CREATE TRIGGER IF NOT EXISTS item_search_delete AFTER DELETE ON items BEGIN
            DELETE FROM item_search WHERE rowid=old.rowid;
        END;",
        // Items never change kind, so one cheap check keeps unrelated
        // updates (approvals, alerts, reasoning) from paying for the index.
        kind = format!("json_extract(new.body,'$.kind') IN ({KINDS})"),
        new = indexable("new.body"),
        columns = columns("new.body"),
    ))?;
    Ok(())
}

impl Store {
    /// Records whether tool output is indexed. A change restarts the
    /// backfill, which rewrites every row; returns whether it changed.
    pub fn set_search_tool_output(&mut self, on: bool) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE search_settings SET tool_output=?1 WHERE tool_output!=?1",
            [on],
        )? > 0;
        if changed {
            tx.execute("DELETE FROM maintenance WHERE task='search_index'", [])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Indexes the next batch of items the backfill has not reached.
    /// Returns whether the backfill is finished.
    pub fn index_search_batch(&mut self, limit: i64) -> Result<bool> {
        let tx = self.conn.write_transaction()?;
        let progress: Option<(i64, bool)> = tx
            .query_row(
                "SELECT through,done FROM maintenance WHERE task='search_index'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let after = match progress {
            Some((_, true)) => return Ok(true),
            Some((through, false)) => through,
            None => 0,
        };
        let last: i64 = tx.query_row("SELECT coalesce(max(rowid),0) FROM items", [], |row| {
            row.get(0)
        })?;
        let through: i64 = tx.query_row(
            "SELECT coalesce(max(rowid),?1) FROM (SELECT rowid FROM items WHERE rowid>?1 ORDER BY rowid LIMIT ?2)",
            params![after, limit],
            |row| row.get(0),
        )?;
        tx.execute(
            &format!(
                "INSERT OR REPLACE INTO item_search(rowid,text,output,kind,tool,thread_id,item_id,seq)
                SELECT rowid,{},thread_id,id,seq FROM items
                WHERE rowid>?1 AND rowid<=?2 AND {}",
                columns("body"),
                indexable("body")
            ),
            params![after, through],
        )?;
        let done = through >= last;
        tx.execute(
            "INSERT INTO maintenance VALUES('search_index',?1,?2)
             ON CONFLICT(task) DO UPDATE SET through=excluded.through,done=excluded.done",
            params![through, done],
        )?;
        tx.commit()?;
        Ok(done)
    }

    /// The backfill's progress from 0 to 1, or `None` once history is indexed.
    fn search_progress(&self) -> Result<Option<f64>> {
        let progress: Option<(i64, bool)> = self
            .conn
            .query_row(
                "SELECT through,done FROM maintenance WHERE task='search_index'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(match progress {
            Some((_, true)) => None,
            Some((through, false)) => {
                let last: i64 =
                    self.conn
                        .query_row("SELECT coalesce(max(rowid),1) FROM items", [], |row| {
                            row.get(0)
                        })?;
                Some((through as f64 / last.max(1) as f64).min(1.0))
            }
            None => Some(0.0),
        })
    }
}

static WAKE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);

/// Applies `search.toolOutput` and wakes the backfill when it changed.
pub fn configure(core: &Core) -> Result<()> {
    let state = &core.state;
    let on = state.config.lock().search.tool_output;
    if state.store.lock().set_search_tool_output(on)? {
        WAKE.notify_one();
    }
    Ok(())
}

/// Runs the backfill now and again whenever `configure` restarts it.
pub fn start(core: &Core) {
    let core = core.clone();
    core.runtime().spawn(async move {
        loop {
            if let Err(error) = backfill(&core).await {
                error!(
                    error = format!("{error:#}"),
                    "indexing transcripts for search"
                );
            }
            WAKE.notified().await;
        }
    });
}

async fn backfill(core: &Core) -> Result<()> {
    loop {
        let worker = core.clone();
        let done = tokio::task::spawn_blocking(move || {
            worker.state.store.lock().index_search_batch(BATCH)
        })
        .await
        .context("Joining search backfill")??;
        if done {
            return Ok(());
        }
        // Let interactive store writes take the lock between batches.
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ---------------------------------------------------------------------------
// Query language

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Node {
    Term {
        text: String,
        phrase: bool,
        prefix: bool,
    },
    Not(Box<Node>),
    And(Vec<Node>),
    Or(Vec<Node>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Scope {
    #[default]
    Active,
    Backlog,
    Retired,
    All,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Query {
    pub expr: Option<Node>,
    /// Terms matched case-sensitively, on top of their full-text match.
    pub exact: Vec<String>,
    pub title: Vec<String>,
    pub from: Vec<String>,
    pub tools: Vec<String>,
    pub warps: Vec<String>,
    pub scope: Scope,
    pub output_only: bool,
    pub regex: Vec<String>,
}

#[derive(Debug, PartialEq)]
enum Token {
    Open,
    Close,
    Not,
    Or,
    Word(String),
    Phrase(String),
    Regex(String),
    Field(String, String, bool),
}

const FIELDS: [&str; 6] = ["title", "from", "tool", "warp", "in", "match-case"];

fn lex(input: &str) -> Vec<Token> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let quoted = |index: &mut usize| -> String {
        let start = *index + 1;
        let mut end = start;
        while end < chars.len() && chars[end] != '"' {
            end += 1;
        }
        *index = (end + 1).min(chars.len());
        chars[start..end.min(chars.len())].iter().collect()
    };
    while index < chars.len() {
        let char = chars[index];
        if char.is_whitespace() {
            index += 1;
        } else if char == '(' {
            tokens.push(Token::Open);
            index += 1;
        } else if char == ')' {
            tokens.push(Token::Close);
            index += 1;
        } else if char == '-'
            && chars
                .get(index + 1)
                .is_some_and(|next| !next.is_whitespace())
        {
            tokens.push(Token::Not);
            index += 1;
        } else if char == '"' {
            tokens.push(Token::Phrase(quoted(&mut index)));
        } else if char == '/' && chars[index + 1..].contains(&'/') {
            let mut end = index + 1;
            let mut pattern = String::new();
            while end < chars.len() && chars[end] != '/' {
                if chars[end] == '\\' && chars.get(end + 1) == Some(&'/') {
                    pattern.push('/');
                    end += 2;
                } else {
                    pattern.push(chars[end]);
                    end += 1;
                }
            }
            tokens.push(Token::Regex(pattern));
            index = end + 1;
        } else {
            let start = index;
            while index < chars.len()
                && !chars[index].is_whitespace()
                && !matches!(chars[index], '(' | ')' | '"')
            {
                index += 1;
            }
            let word: String = chars[start..index].iter().collect();
            if word == "OR" {
                tokens.push(Token::Or);
            } else if let Some((field, value)) = word.split_once(':')
                && FIELDS.contains(&field.to_lowercase().as_str())
            {
                let field = field.to_lowercase();
                if value.is_empty() && chars.get(index) == Some(&'"') {
                    tokens.push(Token::Field(field, quoted(&mut index), true));
                } else {
                    tokens.push(Token::Field(field, value.to_owned(), false));
                }
            } else {
                tokens.push(Token::Word(word));
            }
        }
    }
    tokens
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    /// Whether the query ends mid-word, so the last word matches as a prefix.
    open_end: bool,
    /// Whether an OR joins the top level, where a filter can't take part.
    top_or: bool,
    /// Whether the top level holds a filter that narrows every match.
    filtered: bool,
    query: Query,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.index)
    }

    fn or(&mut self, depth: usize) -> Result<Option<Node>, String> {
        let mut options = Vec::new();
        loop {
            if let Some(node) = self.and(depth)? {
                options.push(node);
            }
            if self.peek() == Some(&Token::Or) {
                self.index += 1;
                self.top_or |= depth == 0;
            } else {
                break;
            }
        }
        Ok(match options.len() {
            0 => None,
            1 => options.pop(),
            _ => Some(Node::Or(options)),
        })
    }

    fn and(&mut self, depth: usize) -> Result<Option<Node>, String> {
        let mut parts = Vec::new();
        while let Some(token) = self.peek() {
            if *token == Token::Or {
                break;
            }
            if *token == Token::Close {
                if depth == 0 {
                    self.index += 1;
                    continue;
                }
                break;
            }
            if let Some(node) = self.unary(depth, false)? {
                parts.push(node);
            }
        }
        Ok(match parts.len() {
            0 => None,
            1 => parts.pop(),
            _ => Some(Node::And(parts)),
        })
    }

    fn unary(&mut self, depth: usize, negated: bool) -> Result<Option<Node>, String> {
        let index = self.index;
        self.index += 1;
        let last = self.index == self.tokens.len();
        match &self.tokens[index] {
            Token::Not => Ok(match self.peek() {
                Some(_) => self
                    .unary(depth, true)?
                    .map(|node| Node::Not(Box::new(node))),
                None => None,
            }),
            Token::Open => {
                let node = self.or(depth + 1)?;
                if self.peek() == Some(&Token::Close) {
                    self.index += 1;
                }
                Ok(node)
            }
            Token::Word(word) => Ok(Some(Node::Term {
                text: word.clone(),
                phrase: false,
                prefix: last && self.open_end,
            })),
            Token::Phrase(text) => Ok((!text.trim().is_empty()).then(|| Node::Term {
                text: text.clone(),
                phrase: true,
                prefix: false,
            })),
            Token::Regex(pattern) => {
                if depth > 0 || negated {
                    return Err("A /regex/ can't be grouped, excluded, or combined with OR".into());
                }
                self.filtered = true;
                self.query.regex.push(pattern.clone());
                Ok(None)
            }
            Token::Field(field, value, phrase) => {
                let (field, value, phrase) = (field.clone(), value.clone(), *phrase);
                if field == "match-case" {
                    if depth > 0 || negated {
                        return Err(
                            "match-case: works only on a word that isn't grouped or excluded"
                                .into(),
                        );
                    }
                    if value.is_empty() {
                        return Ok(None);
                    }
                    self.filtered = true;
                    self.query.exact.push(value.clone());
                    return Ok(Some(Node::Term {
                        text: value,
                        phrase,
                        prefix: false,
                    }));
                }
                if depth > 0 || negated {
                    return Err(format!(
                        "{field}: can't be grouped, excluded, or combined with OR"
                    ));
                }
                if value.is_empty() {
                    return Ok(None);
                }
                let lower = value.to_lowercase();
                // `in:` picks where to search, so it applies across an OR.
                self.filtered |= field != "in";
                match field.as_str() {
                    "title" => self.query.title.push(lower),
                    "warp" => self.query.warps.push(lower),
                    "tool" => self.query.tools.push(lower),
                    "from" => match lower.as_str() {
                        "user" | "me" | "you" => self.query.from.push("user".into()),
                        "agent" => self.query.from.push("agent".into()),
                        "peer" => self.query.from.push("peer".into()),
                        _ => {
                            return Err(format!(
                                "from:{value} isn't known; use from:user, from:agent, or from:peer"
                            ));
                        }
                    },
                    "in" => match lower.as_str() {
                        "active" => self.query.scope = Scope::Active,
                        "backlog" => self.query.scope = Scope::Backlog,
                        "retired" => self.query.scope = Scope::Retired,
                        "all" => self.query.scope = Scope::All,
                        "output" => self.query.output_only = true,
                        _ => {
                            return Err(format!(
                                "in:{value} isn't known; use in:active, in:backlog, in:retired, in:all, or in:output"
                            ));
                        }
                    },
                    _ => {}
                }
                Ok(None)
            }
            Token::Or | Token::Close => Ok(None),
        }
    }
}

pub(crate) fn parse(input: &str) -> Result<Query, String> {
    let mut parser = Parser {
        tokens: lex(input),
        index: 0,
        open_end: !input.ends_with(char::is_whitespace),
        top_or: false,
        filtered: false,
        query: Query::default(),
    };
    let expr = parser.or(0)?;
    if parser.top_or && parser.filtered {
        return Err(
            "title:, from:, tool:, warp:, match-case:, and /regex/ narrow the whole search, so they can't be combined with OR; put the OR in parentheses, as in title:x (a OR b)"
                .into(),
        );
    }
    parser.query.expr = expr;
    Ok(parser.query)
}

fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

/// The FTS5 expression for `node`. Exclusions need something to exclude
/// from: FTS5's NOT is binary.
pub(crate) fn fts(node: &Node) -> Result<String, String> {
    match node {
        Node::Term { text, prefix, .. } => {
            Ok(format!("{}{}", quote(text), if *prefix { "*" } else { "" }))
        }
        Node::Not(_) => Err("Add a word to search for alongside an exclusion".into()),
        Node::Or(options) => Ok(format!(
            "({})",
            options
                .iter()
                .map(fts)
                .collect::<Result<Vec<_>, _>>()?
                .join(" OR ")
        )),
        Node::And(parts) => {
            let (excluded, included): (Vec<&Node>, Vec<&Node>) =
                parts.iter().partition(|part| matches!(part, Node::Not(_)));
            if included.is_empty() {
                return Err("Add a word to search for alongside an exclusion".into());
            }
            let mut expression = format!(
                "({})",
                included
                    .into_iter()
                    .map(fts)
                    .collect::<Result<Vec<_>, _>>()?
                    .join(" AND ")
            );
            if excluded.is_empty() {
                return Ok(expression);
            }
            for part in excluded {
                let Node::Not(inner) = part else {
                    unreachable!()
                };
                expression = format!("{expression} NOT {}", fts(inner)?);
            }
            // Whole, so that as another NOT's operand it keeps its own
            // exclusions: `a -(b -c)` must not become `a NOT b NOT c`.
            Ok(format!("({expression})"))
        }
    }
}

fn describe(node: &Node) -> String {
    match node {
        Node::Term {
            text,
            phrase,
            prefix,
        } => {
            let quoted = if *phrase {
                format!("the phrase “{text}”")
            } else {
                format!("“{text}”")
            };
            if *prefix {
                format!("{quoted} (or words starting with it)")
            } else {
                quoted
            }
        }
        Node::Not(inner) => format!("not {}", describe(inner)),
        Node::Or(options) => format!(
            "({})",
            options
                .iter()
                .map(describe)
                .collect::<Vec<_>>()
                .join(" or ")
        ),
        Node::And(parts) => parts.iter().map(describe).collect::<Vec<_>>().join(" and "),
    }
}

/// A one-line reading of `query`, shown under the search box.
pub(crate) fn explain(query: &Query, tool_output: bool) -> String {
    let mut parts = Vec::new();
    let subject = if query.output_only {
        "Tool output"
    } else {
        "Messages"
    };
    match &query.expr {
        Some(expr) => parts.push(format!("{subject} containing {}", describe(expr))),
        None if !query.regex.is_empty()
            || !query.from.is_empty()
            || !query.tools.is_empty()
            || query.output_only =>
        {
            parts.push(subject.into())
        }
        None => parts.push("Threads".into()),
    }
    for pattern in &query.regex {
        parts.push(format!("matching /{pattern}/ (ignoring case)"));
    }
    for term in &query.exact {
        parts.push(format!("with “{term}” in exactly that case"));
    }
    if !query.from.is_empty() {
        let names: Vec<&str> = query
            .from
            .iter()
            .map(|from| match from.as_str() {
                "user" => "you",
                "agent" => "agents",
                _ => "peer threads",
            })
            .collect();
        parts.push(format!("from {}", names.join(" or ")));
    }
    if !query.tools.is_empty() {
        parts.push(format!("in {} calls", query.tools.join(" or ")));
    }
    for title in &query.title {
        parts.push(format!("in threads titled “{title}”"));
    }
    for warp in &query.warps {
        parts.push(format!("in warp “{warp}”"));
    }
    parts.push(
        match query.scope {
            Scope::Active => "active threads (in:all searches every thread)",
            Scope::Backlog => "backlog threads",
            Scope::Retired => "retired threads",
            Scope::All => "every thread",
        }
        .into(),
    );
    if query.output_only && !tool_output {
        parts.push("tool output isn't indexed; turn it on in Settings → Search".into());
    }
    parts.join(" · ")
}

// ---------------------------------------------------------------------------
// Running a query

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Relevance,
    Recent,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub query: String,
    /// Words of context around each snippet's match.
    #[serde(default = "default_context")]
    pub context: i64,
    #[serde(default)]
    pub sort: Sort,
    /// Only the threads this daemon owns, as a hub asks its owner.
    #[serde(default)]
    pub owned: bool,
    /// The most hits a group lists, at most `HITS_PER_GROUP`.
    #[serde(default)]
    pub limit: Option<usize>,
    /// `false` leaves tool output out even where this daemon indexes it.
    /// The answer's `toolOutput` says whether output was searched.
    #[serde(default)]
    pub tool_output: Option<bool>,
}

fn default_context() -> i64 {
    12
}

struct Hit {
    thread: String,
    item: String,
    seq: i64,
    kind: String,
    tool: Option<String>,
    snippet: String,
    rank: Option<f64>,
}

/// `text` around the first match of `regex`, with the match between the
/// `\u{1}` and `\u{2}` markers the snippets use.
fn regex_snippet(text: &str, found: regex::Match, context: usize) -> String {
    let start = text[..found.start()]
        .char_indices()
        .rev()
        .nth(context * 6)
        .map_or(0, |(index, _)| index);
    let end = text[found.end()..]
        .char_indices()
        .nth(context * 6)
        .map_or(text.len(), |(index, _)| found.end() + index);
    format!(
        "{}{}\u{1}{}\u{2}{}{}",
        if start > 0 { "…" } else { "" },
        &text[start..found.start()],
        found.as_str(),
        &text[found.end()..end],
        if end < text.len() { "…" } else { "" },
    )
}

pub fn run(store: &Store, request: &Request) -> Result<Value> {
    let indexed: bool =
        store
            .conn
            .query_row("SELECT tool_output FROM search_settings", [], |row| {
                row.get(0)
            })?;
    let tool_output = indexed && request.tool_output.unwrap_or(true);
    let indexing = store.search_progress()?;
    let query = match parse(&request.query) {
        Ok(query) => query,
        Err(message) => {
            return Ok(
                json!({"explain": "", "error": message, "groups": [], "indexing": indexing}),
            );
        }
    };
    let explain = explain(&query, tool_output);
    let failed = |message: String| json!({"explain": explain, "error": message, "groups": [], "indexing": indexing});
    let expression = match query.expr.as_ref().map(fts).transpose() {
        Ok(expression) => expression,
        Err(message) => return Ok(failed(message)),
    };
    let regexes = match query
        .regex
        .iter()
        .map(|pattern| {
            regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
        })
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(regexes) => regexes,
        Err(error) => return Ok(failed(format!("That /regex/ isn't valid: {error}"))),
    };

    let warps: HashMap<String, String> = store
        .warps()?
        .into_iter()
        .map(|warp| (warp.id, warp.name.to_lowercase()))
        .collect();
    let mut threads: Vec<_> = store
        .live_threads()?
        .into_iter()
        .filter(|thread| !request.owned || store.owns(thread))
        .filter(|thread| match query.scope {
            Scope::Active => thread.placement == Placement::Active,
            Scope::Backlog => thread.placement == Placement::Backlog,
            Scope::Retired => thread.placement == Placement::Retired,
            Scope::All => true,
        })
        .filter(|thread| {
            let title = thread.title.to_lowercase();
            query.title.iter().all(|wanted| title.contains(wanted))
        })
        .filter(|thread| {
            query.warps.is_empty()
                || thread
                    .warp
                    .as_ref()
                    .and_then(|warp| warps.get(warp))
                    .is_some_and(|name| query.warps.iter().any(|wanted| name.contains(wanted)))
        })
        .collect();
    threads.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at));
    let recency: HashMap<&str, usize> = threads
        .iter()
        .enumerate()
        .map(|(index, thread)| (thread.id.as_str(), index))
        .collect();
    let allowed =
        serde_json::to_string(&threads.iter().map(|thread| &thread.id).collect::<Vec<_>>())?;

    let message_filters = !query.from.is_empty() || !query.tools.is_empty() || query.output_only;
    if expression.is_none() && regexes.is_empty() && !message_filters {
        let groups: Vec<Value> = threads
            .iter()
            .take(MAX_GROUPS)
            .map(|thread| json!({"threadId": thread.id, "count": 0, "hits": [], "rank": null}))
            .collect();
        return Ok(json!({
            "explain": explain, "groups": groups, "indexing": indexing,
            "totalThreads": threads.len(), "totalHits": 0, "toolOutput": tool_output,
        }));
    }
    if query.output_only && !tool_output {
        return Ok(json!({
            "explain": explain, "groups": [], "indexing": indexing,
            "totalThreads": 0, "totalHits": 0, "toolOutput": false,
        }));
    }

    let mut filters = vec!["thread_id IN (SELECT value FROM json_each(?1))".to_owned()];
    let mut values: Vec<rusqlite::types::Value> = vec![allowed.into()];
    if !query.from.is_empty() {
        let kinds = serde_json::to_string(&query.from)?;
        values.push(kinds.into());
        filters.push(format!(
            "kind IN (SELECT value FROM json_each(?{}))",
            values.len()
        ));
    }
    if !query.tools.is_empty() {
        let tools = serde_json::to_string(&query.tools)?;
        values.push(tools.into());
        filters.push(format!(
            "kind='tool' AND lower(tool) IN (SELECT value FROM json_each(?{}))",
            values.len()
        ));
    }
    if query.output_only && expression.is_none() {
        filters.push("kind='tool' AND coalesce(output,'')!=''".to_owned());
    }
    let column = if query.output_only {
        "{output}"
    } else if tool_output {
        "{text output}"
    } else {
        "{text}"
    };
    let context = request.context.clamp(4, 64);
    let rank = if expression.is_some() {
        "bm25(item_search,1.0,0.6)"
    } else {
        "NULL"
    };
    let mut sql = format!(
        "SELECT thread_id,item_id,seq,kind,tool,snippet(item_search,-1,char(1),char(2),'…',{context}),text,output,{rank} FROM item_search WHERE {}",
        filters.join(" AND ")
    );
    if let Some(expression) = &expression {
        values.push(format!("{column} : ({expression})").into());
        sql.push_str(&format!(" AND item_search MATCH ?{}", values.len()));
    }
    // Case and regex checks run on each row after SQL, so the hit limit and
    // time budget must apply to rows that pass them, not to raw candidates.
    // Those scans stream newest first, since ranking would sort every
    // candidate before the budget could stop the scan. One row past the
    // limit shows when results are incomplete.
    let checked = !regexes.is_empty() || !query.exact.is_empty();
    if checked {
        sql.push_str(" ORDER BY rowid DESC");
    } else if expression.is_some() {
        sql.push_str(&format!(
            " ORDER BY bm25(item_search,1.0,0.6) LIMIT {}",
            MAX_HITS + 1
        ));
    } else {
        sql.push_str(&format!(" ORDER BY rowid DESC LIMIT {}", MAX_HITS + 1));
    }
    let mut statement = store.conn.prepare(&sql)?;
    let mut rows = statement.query(rusqlite::params_from_iter(values))?;
    let started = Instant::now();
    let (mut scanned, mut partial) = (0usize, false);
    let mut hits = Vec::new();
    while let Some(row) = rows.next()? {
        if hits.len() == MAX_HITS || (checked && started.elapsed() > SCAN_BUDGET) {
            partial = true;
            break;
        }
        scanned += 1;
        let text: Option<String> = row.get(6)?;
        let output: Option<String> = if tool_output { row.get(7)? } else { None };
        let haystacks: Vec<&str> = if query.output_only {
            output.as_deref().into_iter().collect()
        } else {
            [text.as_deref(), output.as_deref()]
                .into_iter()
                .flatten()
                .collect()
        };
        if !query.exact.iter().all(|term| {
            haystacks
                .iter()
                .any(|haystack| haystack.contains(term.as_str()))
        }) {
            continue;
        }
        let mut snippet: String = row.get(5)?;
        let mut matched = true;
        for (index, regex) in regexes.iter().enumerate() {
            match haystacks
                .iter()
                .find_map(|haystack| regex.find(haystack).map(|found| (haystack, found)))
            {
                Some((haystack, found)) => {
                    if index == 0 && expression.is_none() {
                        snippet = regex_snippet(haystack, found, context as usize);
                    }
                }
                None => {
                    matched = false;
                    break;
                }
            }
        }
        if !matched {
            continue;
        }
        hits.push(Hit {
            thread: row.get(0)?,
            item: row.get(1)?,
            seq: row.get(2)?,
            kind: row.get(3)?,
            tool: row.get(4)?,
            snippet,
            rank: row.get(8)?,
        });
    }

    // Threads in order of their best hit (relevance) or of recent use.
    let mut order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, Vec<Hit>> = HashMap::new();
    for hit in hits {
        if !grouped.contains_key(&hit.thread) {
            order.push(hit.thread.clone());
        }
        grouped.entry(hit.thread.clone()).or_default().push(hit);
    }
    if request.sort == Sort::Recent || expression.is_none() || checked {
        order.sort_by_key(|thread| recency.get(thread.as_str()).copied().unwrap_or(usize::MAX));
    }
    let total_hits: usize = grouped.values().map(Vec::len).sum();
    let per_group = request.limit.unwrap_or(HITS_PER_GROUP).min(HITS_PER_GROUP);
    let groups: Vec<Value> = order
        .iter()
        .take(MAX_GROUPS)
        .map(|thread| {
            let mut hits = grouped.remove(thread).unwrap_or_default();
            let count = hits.len();
            let rank = hits.iter().filter_map(|hit| hit.rank).reduce(f64::min);
            hits.sort_by_key(|hit| hit.seq);
            hits.truncate(per_group);
            json!({
                "threadId": thread,
                "count": count,
                "rank": rank,
                "hits": hits.into_iter().map(|hit| json!({
                    "itemId": hit.item, "seq": hit.seq, "kind": hit.kind,
                    "tool": hit.tool, "snippet": hit.snippet,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({
        "explain": explain,
        "groups": groups,
        "indexing": indexing,
        "totalThreads": order.len(),
        "totalHits": total_hits,
        "partial": partial.then(|| json!({"scanned": scanned})),
        "toolOutput": tool_output,
    }))
}
