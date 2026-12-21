//! What a client reads when its user opens what a turns row folds: the
//! items of a seq range as headers, and one item's text or tool output by
//! byte range. A header is the item as a turns entry carries it
//! (`turns::entry`), with `tool.outputBytes` for the output it leaves out.

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{sync::bytes, turns};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemsArgs {
    pub thread_id: String,
    /// The first and last seq wanted: a row's or a `work` entry's
    /// `seq` and `through`.
    pub from: i64,
    pub through: i64,
    #[serde(default)]
    pub limit_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyArgs {
    pub thread_id: String,
    pub item_id: String,
    pub part: Part,
    /// The byte to start at: 0, or the `next` of the chunk before.
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit_bytes: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Part {
    Text,
    Output,
}

fn listed(conn: &Connection, thread: &str) -> Result<()> {
    let listed: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM directory WHERE id=?1)",
        [thread],
        |row| row.get(0),
    )?;
    ensure!(listed, "This host lists no thread {thread}");
    Ok(())
}

/// The headers of a thread's items from seq `from` through `through`, in
/// seq order, with `next` as the `from` of the following page when the
/// reply was cut short. A call that has output carries neither the output
/// nor its `text`, which repeats the output after the call's name and
/// arguments.
pub fn headers(conn: &Connection, args: ItemsArgs) -> Result<Value> {
    listed(conn, &args.thread_id)?;
    stored_headers(conn, args)
}

/// [`headers`] of a thread the caller already found, whether or not this
/// host lists it: a linked host's thread, as this host holds its items.
pub(crate) fn stored_headers(conn: &Connection, args: ItemsArgs) -> Result<Value> {
    let limit = bytes(args.limit_bytes);
    let mut items = Vec::new();
    let mut held = 0;
    let mut next = None;
    for (ancestor_id, upper, nearer_ids) in
        crate::fork::inherited_chain_conn(conn, &args.thread_id)?
    {
        if upper <= args.from {
            continue;
        }
        let ceiling = args.through.min(upper.saturating_sub(1));
        if ceiling < args.from {
            continue;
        }
        let nearer_json = serde_json::to_string(&nearer_ids)?;
        let mut statement = conn.prepare_cached(
            "SELECT seq, CASE
                    WHEN NOT json_valid(body) THEN 'null'
                    WHEN json_type(body,'$.tool.output')='text' THEN json_set(
                        json_remove(body,'$.request','$.tool.output','$.text'),
                        '$.threadId',?4,
                        '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),
                        '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                            THEN 'resolved' ELSE json_extract(body,'$.state') END,
                        '$.tool.outputBytes', length(CAST(json_extract(body,'$.tool.output') AS BLOB)))
                    ELSE json_set(
                        json_remove(body,'$.request'),
                        '$.threadId',?4,
                        '$.originThreadId',coalesce(json_extract(body,'$.originThreadId'),?1),
                        '$.state',CASE WHEN json_extract(body,'$.state') IN ('running','pending')
                            THEN 'resolved' ELSE json_extract(body,'$.state') END) END
                FROM items
                WHERE thread_id=?1 AND seq>=?2 AND seq<=?3
                  AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                    OR json_extract(body,'$.notification')=1)
                  AND NOT EXISTS(
                      SELECT 1 FROM json_each(?5) AS n
                      JOIN items own ON own.thread_id=json_extract(n.value,'$[0]')
                        AND own.id=items.id
                        AND own.seq<json_extract(n.value,'$[1]')
                  )
                ORDER BY seq",
        )?;
        let mut rows = statement.query(params![
            &ancestor_id,
            args.from,
            ceiling,
            &args.thread_id,
            nearer_json
        ])?;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            if held >= limit {
                next = Some(seq);
                return Ok(json!({"threadId": args.thread_id, "items": items, "next": next}));
            }
            let body: String = row.get(1)?;
            let item = serde_json::from_str(&body).with_context(|| {
                format!(
                    "decoding the inherited item at seq {seq} of thread {}",
                    args.thread_id
                )
            })?;
            let header = turns::entry(item, seq);
            held += header.to_string().len();
            items.push(header);
        }
    }
    let mut statement = conn.prepare_cached(
        "SELECT seq, CASE
                WHEN NOT json_valid(body) THEN 'null'
                WHEN json_type(body,'$.tool.output')='text' THEN json_set(
                    json_remove(body,'$.tool.output','$.text'),
                    '$.tool.outputBytes', length(CAST(json_extract(body,'$.tool.output') AS BLOB)))
                ELSE body END
            FROM items WHERE thread_id=?1 AND seq>=?2 AND seq<=?3 ORDER BY seq",
    )?;
    let mut rows = statement.query(params![args.thread_id, args.from, args.through])?;
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        if held >= limit {
            next = Some(seq);
            break;
        }
        let body: String = row.get(1)?;
        let item = serde_json::from_str(&body).with_context(|| {
            format!(
                "decoding the item at seq {seq} of thread {}",
                args.thread_id
            )
        })?;
        let header = turns::entry(item, seq);
        held += header.to_string().len();
        items.push(header);
    }
    Ok(json!({"threadId": args.thread_id, "items": items, "next": next}))
}

/// One chunk of an item's text or tool output from byte `offset`, cut on
/// a character boundary, with the part's whole length in `bytes` and
/// `next` as the offset of the following chunk when more remains. `hash`
/// is the SHA-256 of the part's whole bytes, as `files::Document::hash` is
/// of a file's: chunks that carry one `hash` were cut from the same bytes.
pub fn body(conn: &Connection, args: BodyArgs) -> Result<Value> {
    listed(conn, &args.thread_id)?;
    let path = match args.part {
        Part::Text => "$.text",
        Part::Output => "$.tool.output",
    };
    let mut whole: Option<Option<String>> = conn
        .query_row(
            "SELECT iif(json_valid(body),json_extract(body,?3),NULL) FROM items
                WHERE thread_id=?1 AND id=?2",
            params![args.thread_id, args.item_id, path],
            |row| row.get(0),
        )
        .optional()?;
    if whole.is_none() {
        for (ancestor_id, upper, _) in crate::fork::inherited_chain_conn(conn, &args.thread_id)?
            .into_iter()
            .rev()
        {
            whole = conn
                .query_row(
                    "SELECT iif(json_valid(body),json_extract(body,?3),NULL) FROM items
                        WHERE thread_id=?1 AND id=?2 AND seq<?4
                          AND (json_extract(body,'$.kind') IN ('user','assistant','reasoning','tool','compaction')
                            OR json_extract(body,'$.notification')=1)",
                    params![&ancestor_id, &args.item_id, path, upper],
                    |row| row.get(0),
                )
                .optional()?;
            if whole.is_some() {
                break;
            }
        }
    }
    let Some(whole) = whole else {
        bail!("Thread {} has no item {}", args.thread_id, args.item_id);
    };
    let whole = whole.unwrap_or_default();
    ensure!(
        whole.is_char_boundary(args.offset),
        "Offset {} is not the start of a character in the {} bytes of item {}",
        args.offset,
        whole.len(),
        args.item_id
    );
    let end = whole.floor_char_boundary(
        whole
            .len()
            .min(args.offset.saturating_add(bytes(args.limit_bytes))),
    );
    Ok(json!({
        "threadId": args.thread_id,
        "itemId": args.item_id,
        "bytes": whole.len(),
        "hash": hex::encode(Sha256::digest(whole.as_bytes())),
        "offset": args.offset,
        "text": whole[args.offset..end],
        "next": (end < whole.len()).then_some(end),
    }))
}
