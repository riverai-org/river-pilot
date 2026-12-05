//! Writes `apps/desktop/tests/fixtures/pr-index-rows.json` and checks the
//! checked-in copy matches: the rows a window bootstraps from, this host's
//! `pr_index` reply at that point, the batch a window's tail then sends for
//! writes to PRs and threads, and the reply after them.
//! `apps/desktop/tests/pr-index-rows.test.ts` applies the batch to the first
//! reply and must arrive at the second. `split` is one more batch as a byte
//! limit would cut it, a PR's row ahead of its thread's, and `afterSplit`
//! the reply after both. Run with `RIVER_PILOT_UPDATE_FIXTURES=1` to rewrite it.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use rusqlite::params;
use serde_json::{Value, json};

use crate::{
    link::tail::app_batch,
    log::{self, Seq},
    store::Store,
};

const HOST: &str = "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e";

fn thread(store: &Store, id: &str, title: &str) -> Result<()> {
    let body = json!({
        "id": id, "host": HOST, "title": title, "cwd": "/work", "model": "model",
        "instructions": "", "placement": "active", "hold": "", "position": 0,
        "draft": "", "document": "", "scroll": 0.0, "status": "idle",
    });
    store.conn.execute(
        "INSERT INTO threads VALUES(?1,?2)
            ON CONFLICT(id) DO UPDATE SET body=json_set(body,'$.title',?3)",
        params![id, body.to_string(), title],
    )?;
    Ok(())
}

fn delete_thread(store: &Store, id: &str) -> Result<()> {
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.deleted',json('true')) WHERE id=?1",
        [id],
    )?;
    Ok(())
}

fn url(number: i64) -> String {
    format!("https://github.com/o/r/pull/{number}")
}

fn pr(store: &Store, number: i64, thread: &str, checked: &str, checks: &str) -> Result<()> {
    let body = json!({
        "id": url(number), "threadId": thread, "url": url(number), "number": number,
        "title": format!("PR {number}"), "state": "OPEN", "checks": checks,
        "lastCheckedAt": format!("2026-11-16T06:{checked}.000Z"),
    });
    store.conn.execute(
        "INSERT INTO prs VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
        params![url(number), thread, body.to_string()],
    )?;
    Ok(())
}

/// A window's batch after `after`, with its seqs counted from `start`, the
/// log's head once the store was open, and the store's generation named
/// `store`: both differ from run to run.
fn batch(store: &Store, after: Seq, start: Seq) -> Result<Value> {
    let batch = app_batch(&store.conn, after, true)?;
    let through = batch.through.0 - start.0;
    let mut batch = serde_json::to_value(batch)?;
    for entry in batch["entries"].as_array_mut().into_iter().flatten() {
        entry["seq"] = json!(entry["seq"].as_i64().unwrap_or_default() - start.0);
    }
    batch["through"] = json!(through);
    batch["generation"] = json!("store");
    Ok(batch)
}

/// `batch` as a byte limit between its two entries cuts it: `log::newest`
/// sends a row at its newest entry, so a thread written again after a PR
/// was attached to it follows that PR's row and can land in the next batch.
fn split(batch: &Value) -> Result<Value> {
    let entries = batch["entries"].as_array().context("A batch has entries")?;
    let [pr, thread] = entries.as_slice() else {
        bail!("Expected a PR's entry, then its thread's: {entries:?}");
    };
    if pr["tbl"] != "prs" || thread["tbl"] != "threads" {
        bail!("Expected a PR's entry, then its thread's: {entries:?}");
    }
    let generation = &batch["generation"];
    Ok(json!([
        {"entries": [pr], "through": pr["seq"], "generation": generation},
        {"entries": [thread], "through": batch["through"], "generation": generation},
    ]))
}

/// The batch holds a refresh that moves only a row's time (twice for one
/// row), two rows checked in the same instant, a change of content, a new
/// row, a row that goes, a row of a thread deleted before the window
/// opened, a thread deleted now, a rename and a new thread.
#[test]
fn the_pr_index_fixture_is_what_this_host_sends() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs_err::write(root.path().join("remote-control-host-id"), HOST)?;
    let store = Store::open(root.path())?;
    let start = log::head(&store.conn)?;

    for (id, title) in [
        ("thread-a", "A"),
        ("thread-b", "B"),
        ("thread-c", "Deleted in the batch"),
        ("thread-d", "Deleted before the window opened"),
    ] {
        thread(&store, id, title)?;
    }
    pr(&store, 1, "thread-a", "00:05", "passing")?;
    pr(&store, 2, "thread-b", "00:05", "passing")?;
    pr(&store, 3, "thread-a", "00:09", "pending")?;
    pr(&store, 4, "thread-c", "00:07", "passing")?;
    pr(&store, 5, "thread-d", "00:08", "passing")?;
    pr(&store, 10, "thread-b", "00:05", "failing")?;
    delete_thread(&store, "thread-d")?;
    let bootstrap = batch(&store, start, start)?;
    let before = store.pr_index()?;
    let cursor = log::head(&store.conn)?;

    pr(&store, 1, "thread-a", "01:00", "passing")?;
    pr(&store, 1, "thread-a", "01:30", "passing")?;
    pr(&store, 10, "thread-b", "01:10", "failing")?;
    pr(&store, 2, "thread-b", "01:10", "passing")?;
    pr(&store, 3, "thread-a", "01:20", "passing")?;
    pr(&store, 6, "thread-b", "01:05", "pending")?;
    store
        .conn
        .execute("DELETE FROM prs WHERE id=?1", [url(3)])?;
    pr(&store, 5, "thread-d", "01:40", "passing")?;
    delete_thread(&store, "thread-c")?;
    thread(&store, "thread-b", "B renamed")?;
    thread(&store, "thread-e", "New")?;
    let rows = batch(&store, cursor, start)?;
    let after = store.pr_index()?;
    let cursor = log::head(&store.conn)?;

    thread(&store, "thread-f", "F")?;
    pr(&store, 7, "thread-f", "02:00", "pending")?;
    thread(&store, "thread-f", "F renamed")?;
    let split = split(&batch(&store, cursor, start)?)?;
    let after_split = store.pr_index()?;

    let mut fixture = json!({
        "bootstrap": bootstrap, "before": before, "batch": rows, "after": after,
        "split": split, "afterSplit": after_split,
    });
    fixture.sort_all_objects();
    let rendered = format!("{}\n", serde_json::to_string_pretty(&fixture)?);
    let path = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?)
        .join("../../apps/desktop/tests/fixtures/pr-index-rows.json");
    if std::env::var_os("RIVER_PILOT_UPDATE_FIXTURES").is_some() {
        fs_err::write(path, &rendered)?;
        return Ok(());
    }
    if fs_err::read_to_string(&path)?.replace("\r\n", "\n") != rendered {
        bail!(
            "{} is stale. Run `RIVER_PILOT_UPDATE_FIXTURES=1 cargo test -p river-pilot-core pr_index_fixture` and commit.",
            path.display()
        );
    }
    let order: Vec<&str> = after["prs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pr| pr["id"].as_str())
        .collect();
    assert_eq!(
        order,
        [url(1), url(10), url(2), url(6)],
        "newest check first, then by id as text; no row of a deleted thread"
    );
    Ok(())
}
