use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Arc, LazyLock, Weak},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{Local, TimeZone, Utc};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared, join_all},
};
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    needs_human::{NeedKind, pr_kind},
    peers::Peer,
    session::Request,
    store::{Store, rows},
};

const JOURNAL_FILTER: &str = "kind IN ('created','spawn','warp','warp_dissolved','milestone','merged','resolved','commit','head') OR (kind='replied' AND json_extract(data,'$.idle') IS NOT 1) OR (kind='plan_delegated' AND thread_id=json_extract(data,'$.to')) OR (kind='pr' AND json_extract(data,'$.state')='OPEN') OR (kind='settings' AND json_extract(data,'$.placement')='retired') OR (kind='worktree' AND json_extract(data,'$.requestId') IS NULL) OR (kind='merge' AND json_extract(data,'$.outcome') IN ('queued','armed'))";
const ITEM_FILTER: &str = "json_extract(body,'$.kind')='question'";
const CREATOR_FILTER: &str =
    "kind='spawn' OR (kind='plan_delegated' AND thread_id=json_extract(data,'$.to'))";
const WARP_FILTER: &str =
    "kind IN ('warp','spawn','plan_delegated') AND json_type(data,'$.warp') IS NOT NULL";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Cursor {
    pub at: String,
    pub source: u8,
    pub id: i64,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Query {
    pub before: Option<Cursor>,
    pub limit: Option<usize>,
    /// PR rows, waits and totals from every linked host, and their history:
    /// see `paged`.
    #[serde(default)]
    pub hosts: bool,
    /// With `hosts`, `events` holds every host's history in one list paged
    /// by `cursor`. Without it, as an older window asks, `events` stays this
    /// daemon's own and the first page carries each host's newest rows as
    /// `peerEvents`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paged: bool,
    /// Where each host's history continues, as the last `paged` page
    /// returned it: a host mapped to `None`, or missing, has no more rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<BTreeMap<String, Option<Cursor>>>,
    /// This daemon's own threads only, as one host's part of `hosts`.
    #[serde(default)]
    pub local: bool,
    /// The day that `workersSpawnedToday` and `prsMergedToday` count, as
    /// the asking daemon's local clock sees it.
    #[serde(default)]
    pub today: Option<Day>,
    /// The PR URLs the asking daemon holds open; `details.settled` lists
    /// only those. Without it, every PR that left the open state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Day {
    pub from: String,
    pub to: String,
}

/// How long the hub waits for a linked host's page before naming it
/// unreachable and showing the rest. The host's answer still comes: it is
/// kept for the next reload of the same query.
pub const PEER_BOUND: Duration = Duration::from_secs(2);

/// The newest history rows a linked host sends with an older window's first
/// page, shown beside this daemon's own.
pub const PEER_HISTORY_ROWS: usize = 20;

/// A linked host clips each history row's `sourceText` to this many
/// characters; the board shows it only for the focused row.
const PEER_TEXT_CHARS: usize = 500;

pub(crate) fn schema(conn: &Connection) -> Result<()> {
    crate::store::atomically_conn(conn, "status_board_schema", |tx| {
        for (name, target, filter) in [
            (
                "journal_status_board",
                "journal(julianday(at),id)",
                JOURNAL_FILTER,
            ),
            (
                "items_status_board",
                "items(julianday(json_extract(body,'$.at')),seq)",
                ITEM_FILTER,
            ),
            (
                "journal_status_creators",
                "journal(thread_id,id)",
                CREATOR_FILTER,
            ),
            ("journal_status_warps", "journal(thread_id,id)", WARP_FILTER),
        ] {
            let sql = format!("CREATE INDEX {name} ON {target} WHERE {filter}");
            let existing: Option<String> = tx
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='index' AND name=?1",
                    [name],
                    |row| row.get(0),
                )
                .optional()?;
            if existing.as_deref() != Some(&sql) {
                tx.execute_batch(&format!("DROP INDEX IF EXISTS {name}; {sql}"))
                    .with_context(|| format!("Creating status board index {name}"))?;
            }
        }
        crate::journal::schema(tx)?;
        Ok(())
    })
    .context("Saving status board schema")
}

pub fn read(root: &Path, host: &str, query: &Query) -> Result<Value> {
    read_holding(root, None, host, query)
}

/// [`read`] in a process that holds the store's lock, `lock`: the reader's
/// connection holds it too, for as long as it is open (`store::connect`).
pub fn read_holding(
    root: &Path,
    lock: Option<crate::store::StoreLock>,
    host: &str,
    query: &Query,
) -> Result<Value> {
    let conn = crate::store::connect(
        root.join("threads.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
        lock,
    )
    .context("Opening status board reader")?;
    conn.busy_timeout(Duration::from_secs(5))?;
    page(&conn, host, query)
}

/// This daemon's history and stats. Moves and retirements of threads
/// another host owns are skipped: that host records them, and stores from
/// before the journal triggers checked ownership hold copies. As one host's
/// part of `hosts`, replica threads' questions and stats are skipped too.
pub(crate) fn page(conn: &Connection, host: &str, query: &Query) -> Result<Value> {
    page_for(conn, host, query, false)
}

pub(crate) fn client_page(conn: &Connection, host: &str, limit: usize) -> Result<Value> {
    page_for(
        conn,
        host,
        &Query {
            local: true,
            limit: Some(limit),
            ..Default::default()
        },
        true,
    )
}

fn page_for(conn: &Connection, host: &str, query: &Query, client: bool) -> Result<Value> {
    let limit = query.limit.unwrap_or(100).clamp(1, 100);
    let owner = (query.hosts || query.local).then_some(host);
    let history_owner = query.local.then_some(host);
    if let Some(cursor) = &query.before {
        ensure!(
            cursor.source <= 1 && cursor.id >= 0,
            "Invalid activity cursor"
        );
        chrono::DateTime::parse_from_rfc3339(&cursor.at)
            .context("Invalid activity cursor timestamp")?;
    }
    let (at, source, id) = match &query.before {
        None => ("9999-12-31T23:59:59.999Z", 1, i64::MAX),
        Some(cursor) => (cursor.at.as_str(), i64::from(cursor.source), cursor.id),
    };
    let mut candidates = Vec::with_capacity((limit + 1) * 2);
    for source_kind in [0, 1] {
        let sql = if client {
            visible_page_sql(source_kind, true)
        } else {
            page_sql(source_kind)
        };
        let mut statement = conn.prepare_cached(&sql)?;
        let found = statement.query_map(
            &params![at, source, id, (limit + 1) as i64, history_owner, host]
                [..5 + usize::from(source_kind == 0)],
            |row| raw(row, source_kind),
        )?;
        candidates.extend(found.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    candidates.sort_by(|a, b| (&b.at, b.source, b.id).cmp(&(&a.at, a.source, a.id)));
    let more = candidates.len() > limit;
    candidates.truncate(limit);
    let before = more
        .then(|| {
            candidates.last().map(|row| Cursor {
                at: row.at.clone(),
                source: row.source,
                id: row.id,
            })
        })
        .flatten();
    let mut events = candidates
        .iter()
        .map(|row| render(row, &facts(conn, row)?))
        .collect::<Result<Vec<_>>>()?;
    if query.hosts && !query.local {
        for event in &mut events {
            if event["kind"] != "question" {
                continue;
            }
            let owner: Option<String> = conn
                .query_row(
                    "SELECT json_extract(body,'$.host') FROM threads WHERE id=?1",
                    [event["recordThreadId"].as_str().unwrap_or_default()],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(owner) = owner.filter(|owner| !owner.is_empty() && owner != host) {
                event["replicaOf"] = json!(owner);
            }
        }
    }
    if query.local && query.hosts {
        for event in &mut events {
            if let Some(text) = event["sourceText"].as_str() {
                event["sourceText"] = json!(bounded(text, PEER_TEXT_CHARS));
            }
        }
    }
    if client {
        return Ok(json!({"events": events, "before": before}));
    }
    let mut stats = stats(conn, owner, query.today.as_ref())?;
    if let (Some(open), Some(settled)) = (&query.open, stats["details"]["settled"].as_array_mut()) {
        settled.retain(|done| open.iter().any(|url| done[0] == url.as_str()));
    }
    Ok(json!({"host": host, "events": events, "before": before, "stats": stats}))
}

pub(crate) fn page_sql(source: u8) -> String {
    visible_page_sql(source, false)
}

fn visible_page_sql(source: u8, client: bool) -> String {
    let eligible = match (client, source) {
        (false, _) => "",
        (true, 0) => {
            " AND thread_id IN (SELECT id FROM threads WHERE json_extract(body,'$.deleted') IS NOT 1 AND (json_extract(body,'$.host')=?5 OR journal.kind IN ('pr','merged','merge')))"
        }
        (true, _) => {
            " AND thread_id IN (SELECT id FROM threads WHERE json_extract(body,'$.host')=?5 AND json_extract(body,'$.deleted') IS NOT 1)"
        }
    };
    match source {
        0 => format!(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ',at),id,thread_id,kind,data,text FROM journal INDEXED BY journal_status_board WHERE ({JOURNAL_FILTER})
            AND (kind NOT IN ('created','spawn','plan_delegated','warp','settings') OR NOT EXISTS (SELECT 1 FROM threads WHERE threads.id=journal.thread_id AND json_extract(body,'$.role.kind')='reviewer'))
            AND (kind NOT IN ('created','warp') OR NOT EXISTS (
                SELECT 1 FROM journal AS origin INDEXED BY journal_status_creators WHERE origin.thread_id=journal.thread_id AND ({CREATOR_FILTER})
                AND (journal.kind='created' OR (origin.id>journal.id AND json_extract(origin.data,'$.warp')=json_extract(journal.data,'$.warp')))
            ))
            AND (kind NOT IN ('warp','settings') OR NOT EXISTS (SELECT 1 FROM threads WHERE threads.id=journal.thread_id AND json_extract(threads.body,'$.host')!=?6))
            {eligible} AND julianday(at)<=julianday(?1) AND (julianday(at),0,id)<(julianday(?1),?2,?3) ORDER BY julianday(at) DESC,id DESC LIMIT ?4"
        ),
        _ => format!(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ',json_extract(body,'$.at')),seq,thread_id,json_extract(body,'$.kind'),body,'' FROM items INDEXED BY items_status_board WHERE {ITEM_FILTER} {eligible} AND (?5 IS NULL OR NOT EXISTS (SELECT 1 FROM threads WHERE threads.id=items.thread_id AND json_extract(threads.body,'$.host')!=?5)) AND julianday(json_extract(body,'$.at'))<=julianday(?1) AND (julianday(json_extract(body,'$.at')),1,seq)<(julianday(?1),?2,?3) ORDER BY julianday(json_extract(body,'$.at')) DESC,seq DESC LIMIT ?4"
        ),
    }
}

struct Record {
    at: String,
    source: u8,
    id: i64,
    thread: Option<String>,
    kind: String,
    data: String,
    text: String,
}

fn raw(row: &rusqlite::Row<'_>, source: u8) -> rusqlite::Result<Record> {
    Ok(Record {
        at: row.get(0)?,
        source,
        id: row.get(1)?,
        thread: row.get(2)?,
        kind: row.get(3)?,
        data: row.get(4)?,
        text: row.get(5)?,
    })
}

/// What a history row's sentence is made from beyond its own record, as
/// `facts_sql` read it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Facts {
    actor: Option<String>,
    #[serde(default)]
    actor_thread: Value,
    #[serde(default)]
    thread: Value,
    #[serde(default)]
    caller: Value,
    #[serde(default)]
    warp: Value,
    #[serde(default)]
    warp_body: Value,
    pr_title: Option<String>,
}

/// Every character Rust's `str::trim` removes, for SQLite's `trim(X,Y)`:
/// a value of only these is empty, as `nonempty` reads it.
static WHITESPACE: LazyLock<String> =
    LazyLock::new(|| ('\0'..=char::MAX).filter(|c| c.is_whitespace()).collect());

static FACTS: LazyLock<String> =
    LazyLock::new(|| format!("SELECT {}", facts_sql(["?1", "?2", "?3", "?4", "?5", "?6"])));

fn facts(conn: &Connection, row: &Record) -> Result<Facts> {
    let facts: String = conn.prepare_cached(&FACTS)?.query_row(
        params![row.thread, row.kind, row.data, row.at, row.id, row.source],
        |row| row.get(0),
    )?;
    serde_json::from_str(&facts).context("Decoding activity facts")
}

/// One SQL expression for everything a history row's sentence reads beyond
/// its record: who acted, the record's thread, a reply's caller, a spawn or
/// move's warp, and a merge's PR title, as one JSON object. The arguments
/// are SQL for the record's thread, kind, data, time, id and source.
fn facts_sql([thread, kind, data, at, id, source]: [&str; 6]) -> String {
    let space = &*WHITESPACE;
    let text = |path: &str| {
        format!(
            "CASE WHEN json_type({data},'{path}')='text' AND trim(json_extract({data},'{path}'),'{space}')!='' THEN json_extract({data},'{path}') END"
        )
    };
    let thread_facts = |id: &str| {
        format!(
            "json((SELECT json_object('title',json_extract(t.body,'$.title'),'status',json_extract(t.body,'$.status'),'openTask',json_extract(t.body,'$.nudge.task'),'waitingFor',json_extract(t.body,'$.waitingFor'),'warp',json(w.body)) FROM threads t LEFT JOIN warps w ON w.id=json_extract(t.body,'$.warp') WHERE t.id={id}))"
        )
    };
    let (acted, from) = (text("$.actorThread"), text("$.from"));
    let caller = format!(
        "SELECT json_extract(r.body,'$.caller') FROM requests r JOIN threads t ON t.id=r.thread_id LEFT JOIN items i ON i.thread_id=r.thread_id AND i.id=r.id WHERE r.thread_id={thread} AND json_extract(r.body,'$.caller.kind') IN ('thread','user') AND (julianday(json_extract(i.body,'$.at'))<=julianday({at}) OR (i.id IS NULL AND r.id=json_extract(t.body,'$.requestId'))) ORDER BY (r.id=json_extract(t.body,'$.requestId')) DESC,r.rowid DESC LIMIT 1"
    );
    let spawner = format!(
        "SELECT coalesce(json_extract(data,'$.actorThread'),json_extract(data,'$.from')) FROM journal AS spawn INDEXED BY journal_status_creators WHERE spawn.thread_id={thread} AND ({CREATOR_FILTER}) AND julianday(spawn.at)<=julianday({at}) AND coalesce(json_extract(data,'$.actorThread'),json_extract(data,'$.from')) IS NOT NULL ORDER BY spawn.id DESC LIMIT 1"
    );
    let parent = format!(
        "SELECT coalesce(json_extract(body,'$.role.author'),json_extract(body,'$.parent')) FROM threads WHERE id={thread}"
    );
    let actor = format!(
        "CASE WHEN json_extract({data},'$.actorKind')='human' THEN NULL
        WHEN {acted} IS NOT NULL THEN {acted}
        WHEN {kind}='warp_dissolved' THEN NULL
        WHEN {kind}='resolved' THEN coalesce((SELECT thread_id FROM human_decisions WHERE id=json_extract({data},'$.id')),{thread})
        WHEN {source}=1 OR {kind} IN ('milestone','pr','merged','commit','head','worktree','merge') THEN coalesce({},{},{thread})
        WHEN {from} IS NOT NULL THEN {from}
        ELSE (SELECT CASE WHEN caller IS NULL THEN coalesce(({spawner}),({parent}),{thread}) WHEN json_extract(caller,'$.kind')='user' THEN NULL ELSE json_extract(caller,'$.thread') END FROM (SELECT ({caller}) AS caller))
        END",
        text("$.via"),
        text("$.threadId"),
    );
    let context = format!(
        "CASE WHEN {kind} IN ('spawn','plan_delegated','warp') THEN CASE WHEN json_type({data},'$.warp') IS NOT NULL THEN {data} ELSE ({}) END END",
        warp_lookup(thread, at, source, id)
    );
    format!(
        "(SELECT json_object('actor',c.actor,'actorThread',{},'thread',{},'caller',{},'warp',json(c.context),'warpBody',json((SELECT body FROM warps WHERE id=json_extract(c.context,'$.warp'))),'prTitle',CASE WHEN {kind}='merge' THEN (SELECT json_extract(body,'$.title') FROM prs WHERE id=json_extract({data},'$.url')) END) FROM (SELECT {actor} AS actor,{context} AS context) AS c)",
        thread_facts("c.actor"),
        thread_facts(thread),
        thread_facts(&text("$.caller")),
    )
}

fn render(row: &Record, facts: &Facts) -> Result<Value> {
    let data: Value = serde_json::from_str(&row.data).context("Decoding activity source record")?;
    let actor = facts.actor.clone();
    let actor_thread = actor
        .as_deref()
        .map(|id| thread_part(id, &facts.actor_thread));
    let actor_kind = if actor.is_some() { "thread" } else { "human" };
    let source = if row.source == 0 { "journal" } else { "item" };
    let id = format!("{source}:{}", row.id);
    let mut parts = vec![actor_thread.clone().unwrap_or_else(|| text_part("you"))];
    let mut item_id = None;
    let (kind, verb) = match row.kind.as_str() {
        "spawn" | "plan_delegated" => ("spawn", "spawned"),
        "warp" => ("move", "moved"),
        "created" => ("created", "created"),
        "settings" => ("retire", "retired"),
        "pr" => ("pr_open", "opened"),
        "merged" => ("pr_merge", "merged"),
        "resolved" => ("resolved", "resolved"),
        "milestone" => ("milestone", "recorded"),
        "question" => ("question", "asked"),
        "replied" => ("reply", "replied"),
        "warp_dissolved" => ("dissolve", "dissolved"),
        "commit" => ("commit", "committed"),
        "head" => ("head", "moved to"),
        "worktree" => ("worktree", "checked out"),
        "merge" => (
            "merge",
            match data["outcome"].as_str() {
                Some("armed") => "armed",
                _ => "queued",
            },
        ),
        _ => anyhow::bail!("Unsupported activity source kind: {}", row.kind),
    };
    parts.push(text_part(verb));
    match kind {
        "dissolve" => {
            let mut warp = text_part(
                nonempty(&data["warpName"]).context("Dissolve activity missing warp name")?,
            );
            warp["id"] = data["warp"].clone();
            parts.push(warp);
            let threads = data["threads"]
                .as_u64()
                .context("Dissolve activity missing thread count")?;
            let retired = data["retired"]
                .as_u64()
                .context("Dissolve activity missing retired count")?;
            let noun = if threads == 1 { "thread" } else { "threads" };
            parts.push(text_part(&format!("({threads} {noun}, {retired} retired)")));
        }
        "created" | "spawn" | "move" | "retire" => {
            let thread = record_thread(row)?;
            let mut object = if actor.as_deref() == Some(thread) {
                text_part("itself")
            } else {
                thread_part(thread, &facts.thread)
            };
            object["id"] = json!(thread);
            object["threadId"] = json!(thread);
            object["itemId"] = data["itemId"].clone();
            if object["kind"] == "text" {
                object["target"] = json!("record");
            }
            parts.push(object);
            let warp = if matches!(kind, "spawn" | "move") {
                event_warp(facts)
            } else {
                None
            };
            if kind == "move" {
                parts.push(text_part("to"));
                parts.push(
                    warp.as_ref()
                        .map(warp_part)
                        .unwrap_or_else(|| text_part("Unwarped threads")),
                );
            } else if kind == "spawn"
                && let Some(warp) = &warp
            {
                parts.push(text_part("in"));
                parts.push(warp_part(warp));
            }
        }
        "pr_open" | "pr_merge" => {
            let url = nonempty(&data["url"]).context("PR activity missing URL")?;
            let mut part = pr_part(url, nonempty(&data["title"]).unwrap_or("Pull request"))?;
            if let Some(state) =
                nonempty(&data["state"]).or_else(|| (kind == "pr_merge").then_some("MERGED"))
            {
                part["state"] = json!(state);
            }
            parts.push(part);
        }
        "resolved" | "milestone" => {
            let mut object = text_part(nonempty(&data["title"]).unwrap_or(if kind == "resolved" {
                "Need"
            } else {
                "Result"
            }));
            object["target"] = json!(if kind == "resolved" {
                "record"
            } else {
                "milestone"
            });
            object["id"] = data["id"].clone();
            object["threadId"] = json!(record_thread(row)?);
            parts.push(object);
            if kind == "milestone"
                && let Some(evidence) = data["evidence"].as_array()
            {
                for url in evidence
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|url| crate::pr::parse_url(url).is_ok())
                {
                    if !parts.iter().any(|part| part["url"] == url) {
                        parts.push(pr_part(url, url)?);
                    }
                }
            }
            if kind == "resolved"
                && let Some(resolution) = nonempty(&data["resolution"])
            {
                parts.push(text_part(match resolution {
                    "pr_merged" => "merged",
                    "pr_closed" => "closed",
                    "resolved_by_thread" => "by thread",
                    other => other,
                }));
            }
        }
        "commit" | "head" | "worktree" => {
            let label = if kind != "worktree" {
                let oid = nonempty(&data["oid"]).context("Commit activity missing oid")?;
                let short = &oid[..oid.floor_char_boundary(10)];
                let branch = nonempty(&data["branch"]).map(|branch| format!("{branch} "));
                let subject = nonempty(&data["subject"]).map(|subject| format!(" {subject}"));
                format!(
                    "{}{short}{}",
                    branch.unwrap_or_default(),
                    subject.unwrap_or_default()
                )
            } else {
                nonempty(&data["branch"])
                    .context("Worktree activity missing branch")?
                    .to_owned()
            };
            let mut object = text_part(&label);
            object["target"] = json!("record");
            object["id"] = json!(row.id);
            object["threadId"] = json!(record_thread(row)?);
            parts.push(object);
        }
        "merge" => {
            let url = nonempty(&data["url"]).context("Merge activity missing URL")?;
            parts.push(pr_part(
                url,
                facts.pr_title.as_deref().unwrap_or("Pull request"),
            )?);
        }
        "reply" => {
            item_id = data["itemId"].as_str();
            let mut object = text_part(&row.text);
            object["target"] = json!("reply");
            object["id"] = data["itemId"].clone();
            object["threadId"] = json!(record_thread(row)?);
            object["itemId"] = data["itemId"].clone();
            parts.push(object);
            if let Some(caller) = nonempty(&data["caller"]) {
                parts.push(text_part("to"));
                parts.push(thread_part(caller, &facts.caller));
            }
        }
        "question" => {
            item_id = data["id"].as_str();
            let text = data["request"]["questions"]
                .as_array()
                .and_then(|qs| qs.first())
                .and_then(|q| nonempty(&q["question"]))
                .or_else(|| nonempty(&data["text"]))
                .unwrap_or("Question");
            let mut object = text_part(text);
            object["target"] = json!("question");
            object["id"] = data["id"].clone();
            object["threadId"] = json!(record_thread(row)?);
            object["itemId"] = data["id"].clone();
            parts.push(object);
        }
        _ => unreachable!(),
    }
    let source_text = if row.source == 0 {
        row.text.as_str()
    } else {
        data["text"].as_str().unwrap_or_default()
    };
    Ok(
        json!({"id":id,"at":row.at,"cursor":{"at":row.at,"source":row.source,"id":row.id},"kind":kind,"actorThread":actor_thread,"actorKind":actor_kind,"recordThreadId":row.thread,"journalId":(row.source==0).then_some(row.id),"itemId":item_id,"parts":parts,"sourceText":source_text}),
    )
}

fn record_thread(row: &Record) -> Result<&str> {
    row.thread.as_deref().with_context(|| {
        format!(
            "Activity record {} of kind {} has no thread",
            row.id, row.kind
        )
    })
}

fn event_warp(facts: &Facts) -> Option<Value> {
    let id = nonempty(&facts.warp["warp"])?;
    let warp = &facts.warp_body;
    let mut result = json!({"id":id,"name":nonempty(&facts.warp["warpName"]).or_else(|| nonempty(&warp["name"])).unwrap_or(id),"color":warp["color"].as_u64().unwrap_or(0)});
    if let Some(style) = warp.get("style") {
        result["style"] = style.clone();
    }
    Some(result)
}

#[cfg(test)]
pub(crate) fn facts_query() -> &'static str {
    &FACTS
}

#[cfg(test)]
pub(crate) fn warp_sql() -> String {
    warp_lookup("?1", "?2", "?3", "?4")
}

fn warp_lookup(thread: &str, at: &str, source: &str, id: &str) -> String {
    format!(
        "SELECT data FROM journal AS moved INDEXED BY journal_status_warps WHERE moved.thread_id={thread} AND ({WARP_FILTER}) AND julianday(moved.at)<=julianday({at}) AND ({source}=1 OR moved.id<={id}) ORDER BY moved.id DESC LIMIT 1"
    )
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn live_thread_part(conn: &Connection, id: &str) -> Result<Value> {
    let thread: Option<String> = conn
        .prepare_cached("SELECT json_object('title',json_extract(t.body,'$.title'),'status',json_extract(t.body,'$.status'),'openTask',json_extract(t.body,'$.nudge.task'),'waitingFor',json_extract(t.body,'$.waitingFor'),'warp',json(w.body)) FROM threads t LEFT JOIN warps w ON w.id=json_extract(t.body,'$.warp') WHERE t.id=?1")?
        .query_row([id], |row| row.get(0))
        .optional()?;
    let thread = thread
        .map(|body| serde_json::from_str(&body))
        .transpose()?
        .unwrap_or(Value::Null);
    Ok(thread_part(id, &thread))
}

fn thread_part(id: &str, thread: &Value) -> Value {
    let title = nonempty(&thread["title"]).unwrap_or(id);
    let mut part = json!({"kind":"thread","id":id,"threadId":id,"label":thread_label(title),"title":title,"status":thread["status"],"warp":thread["warp"]});
    for key in ["openTask", "waitingFor"] {
        if !thread[key].is_null() {
            part[key] = thread[key].clone();
        }
    }
    part
}

fn pr_part(url: &str, title: &str) -> Result<Value> {
    let pr = crate::pr::parse_url(url)?;
    Ok(json!({"kind":"pr","id":url,"url":url,"label":format!("#{}",pr.number),"title":title}))
}

fn warp_part(warp: &Value) -> Value {
    let title = warp["name"].as_str().unwrap();
    json!({"kind":"warp","id":warp["id"],"label":bounded(title,28),"title":title,"warp":warp})
}

fn text_part(text: &str) -> Value {
    json!({"kind":"text","label":bounded(text,72),"title":text})
}

fn thread_label(title: &str) -> String {
    let end = [" — ", ":", " ("]
        .into_iter()
        .filter_map(|separator| title.find(separator))
        .min()
        .unwrap_or(title.len());
    let clause = title[..end].trim();
    let clause = if clause.is_empty() { title } else { clause };
    bounded(clause, 27)
}

fn thread_title(conn: &Connection, id: &str) -> Result<String> {
    Ok(conn
        .prepare_cached("SELECT json_extract(body,'$.title') FROM threads WHERE id=?1")?
        .query_row([id], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .flatten()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| id.to_owned()))
}

fn bounded(text: &str, width: usize) -> String {
    if text.chars().count() > width {
        format!("{}…", text.chars().take(width - 1).collect::<String>())
    } else {
        text.to_owned()
    }
}

/// Totals for the threads `owner` runs, or every thread here without one.
/// Every PR row here counts: a delegated child's daemon keeps its PRs
/// under a parent another host may own. As part of a merged page,
/// `details.settled` lists the URLs and refresh times of every PR this
/// daemon saw leave the open state, so a newer merge on one host retires an
/// older open copy on another, however old.
pub(crate) fn stats(conn: &Connection, owner: Option<&str>, today: Option<&Day>) -> Result<Value> {
    stats_filtered(conn, owner, None, today)
}

/// Totals for every thread here except those owned by hosts in `exclude_hosts`,
/// so a hub merging live peer `state` replies keeps hub-owned AND offline/legacy
/// peer replicas in its base `stats` without double-counting answering peers.
pub(crate) fn stats_excluding(
    conn: &Connection,
    exclude_hosts: &HashSet<String>,
    today: Option<&Day>,
) -> Result<Value> {
    stats_filtered(conn, None, Some(exclude_hosts), today)
}

fn stats_filtered(
    conn: &Connection,
    owner: Option<&str>,
    exclude_hosts: Option<&HashSet<String>>,
    today: Option<&Day>,
) -> Result<Value> {
    let excluded_json = exclude_hosts.and_then(|set| {
        (!set.is_empty()).then(|| {
            let list: Vec<&str> = set.iter().map(String::as_str).collect();
            json!(list).to_string()
        })
    });
    let mut pending_questions = conn.prepare_cached("SELECT items.thread_id,json_extract(items.body,'$.request.blocking') IS NOT 0 AND NOT EXISTS(SELECT 1 FROM dismissed_needs WHERE kind='decision' AND version=items.id) FROM items INDEXED BY items_pending_questions JOIN threads ON threads.id=items.thread_id WHERE json_extract(items.body,'$.kind')='question' AND json_extract(items.body,'$.state')='pending' AND json_extract(threads.body,'$.placement')!='retired' AND (?1 IS NULL OR json_extract(threads.body,'$.host')=?1) AND (?2 IS NULL OR json_extract(threads.body,'$.host') NOT IN (SELECT value FROM json_each(?2)))")?;
    let mut waiting = HashSet::new();
    let mut questions = 0;
    for question in pending_questions.query_map(params![owner, excluded_json], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
    })? {
        let (thread, waits) = question?;
        if waits {
            waiting.insert(thread);
        }
        questions += 1;
    }
    let mut counts = json!({"running":0,"waiting":0,"idle":0,"failed":0});
    let mut details = json!({"prs":[],"waiting":[],"running":[]});
    let mut warps = std::collections::BTreeSet::new();
    for thread in rows(
        conn,
        "SELECT body FROM threads WHERE json_extract(body,'$.placement')!='retired' AND (?1 IS NULL OR json_extract(body,'$.host')=?1) AND (?2 IS NULL OR json_extract(body,'$.host') NOT IN (SELECT value FROM json_each(?2)))",
        params![owner, excluded_json],
    )? {
        let bucket = if waiting.contains(thread["id"].as_str().context("Thread missing ID")?) {
            "waiting"
        } else {
            match thread["status"].as_str() {
                Some("running" | "delegating") => "running",
                Some("waiting") => "waiting",
                Some("failed" | "disconnected" | "killed") => "failed",
                _ => "idle",
            }
        };
        counts[bucket] = json!(counts[bucket].as_u64().unwrap_or(0) + 1);
        if bucket == "waiting" || bucket == "running" {
            let id = thread["id"].as_str().context("Thread missing ID")?;
            details[bucket]
                .as_array_mut()
                .unwrap()
                .push(live_thread_part(conn, id)?);
        }
        if let Some(warp) = thread["warp"].as_str() {
            warps.insert(warp.to_owned());
        }
    }
    details["warps"] = json!(warps);
    for mut pr in rows(
        conn,
        "SELECT body FROM prs WHERE json_extract(body,'$.state')='OPEN' ORDER BY coalesce(json_extract(body,'$.isDraft'),0),json_extract(body,'$.url')",
        [],
    )? {
        let rate_limited = rate_limited(&pr["error"]);
        let green = (pr["error"].is_null() || rate_limited)
            && pr["isDraft"] != true
            && pr["mergeable"] != "CONFLICTING"
            && pr["mergeStateStatus"] != "DIRTY"
            && pr["checks"] == "passed";
        let awaiting_approval =
            pr["error"].is_null() && pr_kind(&pr) == Some((NeedKind::PrApproval, "approve"));
        let id = pr["threadId"]
            .as_str()
            .context("PR missing owning thread")?;
        let title = thread_title(conn, id)?;
        // `label` fields serve attached clients that predate full-title rendering; drop them with link protocol 1.
        pr["owner"] = json!({"id":id,"title":title,"label":thread_label(&title)});
        pr["label"] = json!(format!(
            "{}{}",
            thread_label(nonempty(&pr["title"]).unwrap_or("Pull request")),
            crate::pr::draft_suffix(pr["isDraft"] == true)
        ));
        pr["green"] = json!(green);
        pr["awaitingApproval"] = json!(awaiting_approval);
        pr["rateLimited"] = json!(rate_limited);
        pr["readyToMerge"] = json!(pr_kind(&pr) == Some((NeedKind::PrApproval, "merge")));
        details["prs"]
            .as_array_mut()
            .unwrap()
            .push(crate::pr::lean(pr));
    }
    let today = match today {
        Some(day) => day.clone(),
        None => local_day()?,
    };
    let mut daily = conn.prepare_cached(&format!("SELECT kind,count(*) FROM journal INDEXED BY journal_status_board WHERE ({JOURNAL_FILTER}) AND julianday(at)>=julianday(?1) AND julianday(at)<julianday(?2) AND kind IN ('spawn','plan_delegated') GROUP BY kind"))?;
    let mut spawned = 0;
    for count in daily.query_map(params![today.from, today.to], |row| row.get::<_, i64>(1))? {
        spawned += count?;
    }
    let merged_today = rows(
        conn,
        &format!(
            "SELECT DISTINCT json_quote(coalesce(json_extract(data,'$.url'),'journal:'||id)) FROM journal INDEXED BY journal_status_board WHERE ({JOURNAL_FILTER}) AND julianday(at)>=julianday(?1) AND julianday(at)<julianday(?2) AND kind='merged' ORDER BY 1"
        ),
        params![today.from, today.to],
    )?;
    let merged = merged_today.len();
    details["mergedToday"] = json!(merged_today);
    if owner.is_some() || excluded_json.is_some() {
        details["settled"] = json!(settled(conn, None)?);
    }
    let mut stats = json!({"threads":counts,"warpsActive":warps.len(),"questionsPending":questions,"workersSpawnedToday":spawned,"prsMergedToday":merged,"details":details});
    stats["prs"] = pr_totals(&stats["details"]["prs"]);
    Ok(stats)
}

/// `[url, lastCheckedAt]` of each PR here that left the open state, however
/// long ago; with `urls`, only those. An open copy of the same URL checked
/// before that time, on any host, is stale: `merge_stats` drops it.
pub(crate) fn settled(conn: &Connection, urls: Option<&[String]>) -> Result<Vec<Value>> {
    let urls = urls.map(|urls| json!(urls).to_string());
    rows(
        conn,
        "SELECT json_array(json_extract(body,'$.url'),json_extract(body,'$.lastCheckedAt')) FROM prs WHERE json_extract(body,'$.state')!='OPEN' AND (?1 IS NULL OR json_extract(body,'$.url') IN (SELECT value FROM json_each(?1)))",
        [urls],
    )
}

/// Whether a PR row's refresh failed on a GitHub rate limit, so its last
/// known state still stands.
fn rate_limited(error: &Value) -> bool {
    error
        .as_str()
        .is_some_and(|error| error.to_ascii_lowercase().contains("rate limit"))
}

fn pr_totals(prs: &Value) -> Value {
    let prs = prs.as_array().map(Vec::as_slice).unwrap_or_default();
    let count = |key: &str| prs.iter().filter(|pr| pr[key] == true).count();
    json!({"open":prs.len(),"green":count("green"),"awaitingApproval":count("awaitingApproval"),"rateLimited":count("rateLimited")})
}

/// Today in this daemon's local time zone, as RFC 3339 instants.
pub fn local_day() -> Result<Day> {
    let today = Local::now().date_naive();
    let start = Local
        .from_local_datetime(
            &today
                .and_hms_opt(0, 0, 0)
                .context("Local day has no midnight")?,
        )
        .earliest()
        .context("Local midnight is ambiguous")?
        .with_timezone(&Utc)
        .to_rfc3339();
    let end = Local
        .from_local_datetime(
            &today
                .succ_opt()
                .context("Local date overflow")?
                .and_hms_opt(0, 0, 0)
                .context("Local day has no midnight")?,
        )
        .earliest()
        .context("Next local midnight is ambiguous")?
        .with_timezone(&Utc)
        .to_rfc3339();
    Ok(Day {
        from: start,
        to: end,
    })
}

/// How long a linked host's page is reused: every board reload asks each
/// host, and the board reloads on most row changes.
pub(crate) const PEER_PAGE_KEPT: Duration = Duration::from_secs(10);

/// Each linked host's pages by the query they answered, reused for
/// `PEER_PAGE_KEPT` when the same query asks again, so a reload and the
/// catch-up pages between reloads do not evict each other. A host's expired
/// pages go when that host's next page is kept.
static PEER_PAGES: LazyLock<Mutex<HashMap<AskKey, KeptPage>>> = LazyLock::new(Default::default);

/// A linked host and the query it is asked.
type AskKey = (String, String);

/// When a host answered, and its page.
type KeptPage = (Instant, Value);

/// Each linked host's calls in flight by query, shared by every reload asking
/// that query of the same peer session while it runs, so a host slower than
/// the bound is asked once and its answer reaches the next reload. Each call
/// keeps its page and removes itself before any reload sees its answer, and a
/// task of its own drives it, whether or not any reload waits.
static PEER_ASKS: LazyLock<Mutex<HashMap<AskKey, PendingAsk>>> = LazyLock::new(Default::default);

struct PendingAsk {
    peer: Weak<Peer>,
    page: Shared<BoxFuture<'static, Result<Value, String>>>,
}

impl PendingAsk {
    fn answers(&self, peer: &Arc<Peer>) -> bool {
        Weak::ptr_eq(&self.peer, &Arc::downgrade(peer))
    }
}

/// The open PR URLs each linked host last listed, sent in `open` with this
/// daemon's own so the next board reload asks each host once, with the same
/// query, and reuses its kept page.
static PEER_OPEN: LazyLock<Mutex<HashMap<String, Vec<String>>>> = LazyLock::new(Default::default);

/// The instant `PEER_PAGE_KEPT` is measured from.
#[cfg(not(test))]
fn now() -> Instant {
    Instant::now()
}

#[cfg(test)]
fn now() -> Instant {
    PEER_PAGE_CLOCK
        .with(std::cell::Cell::get)
        .unwrap_or_else(Instant::now)
}

#[cfg(test)]
thread_local! {
    static PEER_PAGE_CLOCK: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Stops this thread's `PEER_PAGE_KEPT` clock until the guard drops; it then
/// moves only by `PeerPageClock::advance`.
#[cfg(test)]
pub fn stop_peer_page_clock() -> PeerPageClock {
    PEER_PAGE_CLOCK.with(|clock| clock.set(Some(Instant::now())));
    PeerPageClock
}

#[cfg(test)]
pub struct PeerPageClock;

#[cfg(test)]
impl PeerPageClock {
    pub fn advance(&self, by: Duration) {
        PEER_PAGE_CLOCK.with(|clock| clock.set(clock.get().map(|at| at + by)));
    }
}

#[cfg(test)]
impl Drop for PeerPageClock {
    fn drop(&mut self) {
        PEER_PAGE_CLOCK.with(|clock| clock.set(None));
    }
}

/// Drops `host`'s reused pages, as if `PEER_PAGE_KEPT` had passed.
#[cfg(test)]
pub fn forget_peer_page(host: &str) {
    PEER_PAGES.lock().retain(|(kept, _), _| kept != host);
}

/// How many calls to `host` are in flight.
#[cfg(test)]
pub fn peer_asks_in_flight(host: &str) -> usize {
    PEER_ASKS
        .lock()
        .keys()
        .filter(|(asked, _)| asked == host)
        .count()
}

/// One linked host's answer to `status_activity`.
pub struct Answer {
    pub host: String,
    pub name: String,
    pub page: Result<Value>,
}

/// Asks every linked host for its own page at once, each bounded by
/// `bound`, so one slow host delays the board by `bound` at most.
pub async fn ask_peers(query: &Query, peers: Vec<Arc<Peer>>, bound: Duration) -> Vec<Answer> {
    join_all(peers.into_iter().map(|peer| {
        let mut input = json!(Query {
            cursor: None,
            paged: false,
            local: true,
            ..query.clone()
        });
        let before = host_before(query, &peer.host).filter(|_| in_traversal(query, &peer.host));
        match (query.paged, before) {
            (true, before) => {
                input["before"] = json!(before);
                input["limit"] = json!(
                    query
                        .limit
                        .unwrap_or(PEER_HISTORY_ROWS)
                        .min(PEER_HISTORY_ROWS)
                );
            }
            (false, _) => {
                input["limit"] = json!(if query.before.is_none() {
                    PEER_HISTORY_ROWS
                } else {
                    1
                });
                input["before"] = Value::Null;
            }
        }
        let request = Request::Workflow {
            thread_id: String::new(),
            operation: "status_activity".into(),
            input: Some(input.clone()),
        };
        let key: AskKey = (peer.host.clone(), input.to_string());
        async move {
            let kept = peer
                .session
                .connected()
                .then(|| PEER_PAGES.lock().get(&key).cloned())
                .flatten()
                .filter(|(at, _)| now().saturating_duration_since(*at) < PEER_PAGE_KEPT);
            if let Some((_, page)) = kept {
                return Answer {
                    host: peer.host.clone(),
                    name: peer.name.clone(),
                    page: Ok(page),
                };
            }
            let pending = {
                let mut asks = PEER_ASKS.lock();
                match asks.get(&key) {
                    Some(ask) if ask.answers(&peer) => ask.page.clone(),
                    _ => {
                        let (called, asked) = (Arc::clone(&peer), key.clone());
                        let page = async move {
                            let page = called
                                .call(request)
                                .await
                                .map_err(|error| format!("{error:#}"));
                            if let Ok(page) = &page {
                                let mut pages = PEER_PAGES.lock();
                                let at = now();
                                pages.retain(|(host, _), (kept, _)| {
                                    *host != asked.0
                                        || at.saturating_duration_since(*kept) < PEER_PAGE_KEPT
                                });
                                pages.insert(asked.clone(), (at, page.clone()));
                            }
                            let mut asks = PEER_ASKS.lock();
                            if asks.get(&asked).is_some_and(|ask| ask.answers(&called)) {
                                asks.remove(&asked);
                            }
                            page
                        }
                        .boxed()
                        .shared();
                        asks.insert(
                            key,
                            PendingAsk {
                                peer: Arc::downgrade(&peer),
                                page: page.clone(),
                            },
                        );
                        tokio::spawn(page.clone());
                        page
                    }
                }
            };
            let page = match tokio::time::timeout(bound, pending).await {
                Ok(page) => page.map_err(anyhow::Error::msg),
                Err(_) => Err(anyhow!(
                    "{} did not answer within {}s",
                    peer.name,
                    bound.as_secs_f32()
                )),
            };
            Answer {
                host: peer.host.clone(),
                name: peer.name.clone(),
                page,
            }
        }
    }))
    .await
}

/// Every linked host's page, each listing `details.settled` only for `open`,
/// the PR URLs this daemon holds open. When a host lists an open PR that
/// `open` lacks, every host is asked again with it, so a merge one host saw
/// still retires an open copy another host holds.
pub async fn ask_peers_settling(
    query: &Query,
    mut open: Vec<String>,
    peers: Vec<Arc<Peer>>,
    bound: Duration,
) -> Vec<Answer> {
    {
        let listed = PEER_OPEN.lock();
        for peer in &peers {
            open.extend(listed.get(&peer.host).into_iter().flatten().cloned());
        }
    }
    open.sort();
    open.dedup();
    let asked = |open: &[String]| Query {
        open: Some(open.to_vec()),
        ..query.clone()
    };
    let answers = ask_peers(&asked(&open), peers.clone(), bound).await;
    let mut missed = Vec::new();
    for answer in &answers {
        let Ok(page) = &answer.page else { continue };
        let mut listed: Vec<String> = page["stats"]["details"]["prs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|pr| pr["url"].as_str().map(str::to_owned))
            .collect();
        listed.sort();
        missed.extend(
            listed
                .iter()
                .filter(|url| open.binary_search(url).is_err())
                .cloned(),
        );
        PEER_OPEN.lock().insert(answer.host.clone(), listed);
    }
    if missed.is_empty() {
        return answers;
    }
    open.extend(missed);
    open.sort();
    open.dedup();
    ask_peers(&asked(&open), peers, bound).await
}

/// The hosts that own replica threads here but are not linked: their
/// threads' history is missing, so the page names them.
pub fn unlinked(
    replica_hosts: impl IntoIterator<Item = String>,
    peers: &[Arc<Peer>],
) -> Vec<String> {
    let mut hosts: Vec<String> = replica_hosts
        .into_iter()
        .filter(|host| !peers.iter().any(|peer| &peer.host == host))
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Where `host`'s history continues for `query`: the host's entry in
/// `cursor`, or a cursor matching nothing once that host has no more rows or
/// is not part of this traversal; `None` to read from the newest row, on a
/// first page or, with `before` set and no `cursor`, for an older window
/// paging this daemon alone.
pub fn host_before(query: &Query, host: &str) -> Option<Cursor> {
    let cursor = query.cursor.as_ref()?;
    Some(cursor.get(host).cloned().flatten().unwrap_or_else(floor))
}

/// Whether `host` is part of the traversal `query` continues. A first page
/// takes in every host that answers or fails to; a later page only the hosts
/// in its `cursor`, so a host away at the first page waits for the next one.
fn in_traversal(query: &Query, host: &str) -> bool {
    query
        .cursor
        .as_ref()
        .is_none_or(|cursor| cursor.contains_key(host))
}

/// The `cursor` entry a host keeps when this page reads none of its rows:
/// its entry as the query gave it, so an exhausted host stays exhausted, or
/// on a first page its newest row.
fn kept_place(query: &Query, host: &str) -> Option<Cursor> {
    match query.cursor.as_ref().and_then(|cursor| cursor.get(host)) {
        Some(entry) => entry.clone(),
        None => Some(top()),
    }
}

/// A cursor before every row.
fn floor() -> Cursor {
    Cursor {
        at: "0001-01-01T00:00:00.000Z".into(),
        source: 0,
        id: 0,
    }
}

/// This daemon's history page with PR rows, waits and totals from every
/// linked host. With `paged`, `events` holds every host's history: the
/// newest rows across this daemon and each host that answered, `limit` at
/// most, each peer row with its `host` and an id that host's prefix keeps
/// apart; `cursor` says where each host continues, and `before` is set while
/// any host has more. Without it, as an older window asks, `events` and
/// `before` stay this daemon's own and the first page carries each host's
/// newest rows as `peerEvents`. A host that did not answer is named in
/// `unreachable`, never silently missing, and keeps its place.
pub fn merge(mut own: Value, answers: Vec<Answer>, absent: Vec<String>, query: &Query) -> Value {
    let mut unreachable: Vec<Value> = absent
        .into_iter()
        .map(|host| json!({"name": host.chars().take(8).collect::<String>(), "host": host, "error": "not linked to this daemon"}))
        .collect();
    let mut stats = vec![own["stats"].take()];
    let mut pages = Vec::new();
    let mut kept = BTreeMap::new();
    for answer in answers {
        match answer.page {
            Ok(mut page) if page["host"] == answer.host.as_str() => {
                stats.push(page["stats"].take());
                if in_traversal(query, &answer.host) {
                    pages.push((answer.host, page));
                }
            }
            Ok(_) => unreachable.push(json!({"name": answer.name, "host": answer.host, "error": "runs a River Pilot without cross-host status; update it"})),
            Err(error) => {
                if in_traversal(query, &answer.host) {
                    kept.insert(answer.host.clone(), kept_place(query, &answer.host));
                }
                unreachable.push(json!({"name": answer.name, "host": answer.host, "error": format!("{error:#}").trim_start_matches(crate::link::LINK_ERROR)}));
            }
        }
    }
    own["stats"] = merge_stats(stats.iter());
    own["unreachable"] = json!(unreachable);
    if !query.paged {
        if query.before.is_none() {
            let peer_events: Vec<Value> = pages
                .into_iter()
                .flat_map(|(host, mut page)| match page["events"].take() {
                    Value::Array(events) => events
                        .into_iter()
                        .map(|event| tagged(&host, event))
                        .collect(),
                    _ => Vec::new(),
                })
                .collect();
            own["peerEvents"] = json!(peer_events);
        }
        return own;
    }
    let answered: HashSet<&str> = pages.iter().map(|(host, _)| host.as_str()).collect();
    for host in query.cursor.iter().flat_map(BTreeMap::keys) {
        if !answered.contains(host.as_str()) && host != own["host"].as_str().unwrap_or_default() {
            kept.entry(host.clone())
                .or_insert_with(|| kept_place(query, host));
        }
    }
    paged_history(own, pages, kept, query)
}

/// `merge`'s history for a `paged` query, newest first: by time, then host
/// with this daemon first, then each host's own order, as the window keeps
/// it. A row is taken only while no host
/// that has more could hold a newer one: never past the last row fetched
/// from such a host. The hub's copy of a question whose owner is part of the
/// traversal is not shown, since the owner's own row shows it, yet still
/// counts toward where this daemon's history continues. A host this page read
/// nothing from keeps its `cursor` entry.
fn paged_history(
    mut own: Value,
    pages: Vec<(String, Value)>,
    kept: BTreeMap<String, Option<Cursor>>,
    query: &Query,
) -> Value {
    let own_host = own["host"].as_str().unwrap_or_default().to_owned();
    let paging: HashSet<String> = pages
        .iter()
        .map(|(host, _)| host.clone())
        .chain(kept.keys().cloned())
        .collect();
    let mut more = BTreeMap::new();
    let mut rows: Vec<(String, bool, Value)> = Vec::new();
    for (host, mut page) in std::iter::once((own_host.clone(), own.take())).chain(pages) {
        more.insert(host.clone(), !page["before"].is_null());
        let events = page["events"].take();
        if host == own_host {
            own = page;
        }
        let Value::Array(events) = events else {
            continue;
        };
        for event in events {
            let shown = host != own_host
                || !event["replicaOf"]
                    .as_str()
                    .is_some_and(|owner| paging.contains(owner));
            rows.push((host.clone(), shown, event));
        }
    }
    let order = |event: &Value| {
        (
            event["cursor"]["at"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            event["cursor"]["source"].as_u64().unwrap_or_default(),
            event["cursor"]["id"].as_i64().unwrap_or_default(),
        )
    };
    let rank = |host: &str| if host == own_host { "" } else { host }.to_owned();
    rows.sort_by(|(left_host, _, left), (right_host, _, right)| {
        let (left, right) = (order(left), order(right));
        right
            .0
            .cmp(&left.0)
            .then_with(|| rank(left_host).cmp(&rank(right_host)))
            .then_with(|| (right.1, right.2).cmp(&(left.1, left.2)))
    });
    let fetched = more
        .iter()
        .filter(|(_, has_more)| **has_more)
        .filter_map(|(host, _)| rows.iter().rposition(|(row_host, _, _)| row_host == host))
        .map(|last| last + 1)
        .min()
        .unwrap_or(rows.len());
    let take = query.limit.unwrap_or(100).clamp(1, 100).min(fetched);
    let left_over: HashSet<String> = rows
        .iter()
        .skip(take)
        .map(|(host, _, _)| host.clone())
        .collect();
    rows.truncate(take);
    let mut next: BTreeMap<String, Option<Cursor>> = kept;
    for (host, has_more) in more {
        let last = rows.iter().rev().find(|(row_host, _, _)| *row_host == host);
        let continues = has_more || left_over.contains(&host);
        next.insert(
            host.clone(),
            continues.then(|| match last {
                Some((_, _, event)) => {
                    serde_json::from_value(event["cursor"].clone()).unwrap_or_else(|_| floor())
                }
                None => host_before(query, &host).unwrap_or_else(top),
            }),
        );
    }
    let events: Vec<Value> = rows
        .into_iter()
        .filter(|(_, shown, _)| *shown)
        .map(|(host, _, event)| {
            if host == own_host {
                event
            } else {
                tagged(&host, event)
            }
        })
        .collect();
    own["events"] = json!(events);
    let any = next.values().any(Option::is_some);
    own["before"] = match next.get(&own_host).cloned().flatten() {
        Some(cursor) => json!(cursor),
        None if any => json!(floor()),
        None => Value::Null,
    };
    own["cursor"] = json!(next);
    own
}

/// One of `host`'s history rows, with its `host` and an id that host's
/// prefix keeps apart from this daemon's.
fn tagged(host: &str, mut event: Value) -> Value {
    event["id"] = json!(format!(
        "{host}:{}",
        event["id"].as_str().unwrap_or_default()
    ));
    event["host"] = json!(host);
    event
}

/// A cursor after every row, read from the newest. Its id stays exact
/// through a JavaScript number, as the window sends it back.
fn top() -> Cursor {
    Cursor {
        at: "9999-12-31T23:59:59.999Z".into(),
        source: 1,
        id: (1 << 53) - 1,
    }
}

pub(crate) fn merge_stats<'a>(all: impl Iterator<Item = &'a Value>) -> Value {
    let mut merged = json!({"threads":{"running":0,"waiting":0,"idle":0,"failed":0},"questionsPending":0,"workersSpawnedToday":0,"details":{"prs":[],"waiting":[],"running":[]}});
    let mut warps = std::collections::BTreeSet::new();
    let mut merged_today = std::collections::BTreeSet::new();
    let mut merged_unlisted = 0;
    let mut prs: Vec<Value> = Vec::new();
    let mut settled: Vec<Value> = Vec::new();
    for stats in all {
        for key in ["running", "waiting", "idle", "failed"] {
            merged["threads"][key] = json!(
                merged["threads"][key].as_u64().unwrap_or(0)
                    + stats["threads"][key].as_u64().unwrap_or(0)
            );
        }
        for key in ["questionsPending", "workersSpawnedToday"] {
            merged[key] =
                json!(merged[key].as_u64().unwrap_or(0) + stats[key].as_u64().unwrap_or(0));
        }
        // A host from before `mergedToday` reports only its count; drop this with link protocol 1.
        match stats["details"]["mergedToday"].as_array() {
            Some(urls) => {
                merged_today.extend(urls.iter().filter_map(Value::as_str).map(str::to_owned))
            }
            None => merged_unlisted += stats["prsMergedToday"].as_u64().unwrap_or(0),
        }
        for key in ["waiting", "running"] {
            if let (Some(mine), Some(theirs)) = (
                merged["details"][key].as_array_mut(),
                stats["details"][key].as_array(),
            ) {
                mine.extend(theirs.iter().cloned());
            }
        }
        warps.extend(
            stats["details"]["warps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
        for pr in stats["details"]["prs"].as_array().into_iter().flatten() {
            match prs.iter_mut().find(|known| known["url"] == pr["url"]) {
                Some(known) if known["lastCheckedAt"].as_str() < pr["lastCheckedAt"].as_str() => {
                    *known = pr.clone();
                }
                Some(_) => {}
                None => prs.push(pr.clone()),
            }
        }
        settled.extend(
            stats["details"]["settled"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
    }
    prs.retain(|pr| {
        !settled
            .iter()
            .any(|done| done[0] == pr["url"] && done[1].as_str() > pr["lastCheckedAt"].as_str())
    });
    prs.sort_by(|a, b| {
        (a["isDraft"] == true, a["url"].as_str()).cmp(&(b["isDraft"] == true, b["url"].as_str()))
    });
    merged["prs"] = pr_totals(&json!(prs));
    merged["details"]["prs"] = json!(prs);
    merged["warpsActive"] = json!(warps.len());
    merged["details"]["warps"] = json!(warps);
    merged["prsMergedToday"] = json!(merged_today.len() as u64 + merged_unlisted);
    merged["details"]["mergedToday"] = json!(merged_today);
    merged
}

impl Store {
    pub(crate) fn record_spawn(&mut self, actor: &str, child: &str, item_id: &str) -> Result<()> {
        let thread = self.thread(child)?;
        let warp = thread.warp.as_deref().map(|id| self.warp(id)).transpose()?;
        self.journal(child, "spawn", "Worker spawned", json!({"actorThread":actor,"itemId":item_id,"warp":thread.warp,"warpName":warp.map(|warp| warp.name)}))
    }
}
