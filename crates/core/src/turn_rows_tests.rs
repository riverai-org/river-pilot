use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};

use crate::{
    app::Core,
    link::tail::app_batch,
    log,
    projector::backfill,
    projector_tests::{caught_up, core, thread},
    turn_rows::{
        FOLDING, ITEMS_MOVED, TABLE, behind, catch_up, forget, hold, orphans, pending, stale,
    },
    turns::{Fold, Row},
};

pub(crate) fn write(core: &Core, thread: &str, id: &str, kind: &str, more: Value) -> Result<()> {
    let mut item =
        json!({"id": id, "threadId": thread, "kind": kind, "state": "complete", "text": ""});
    for (key, value) in more.as_object().into_iter().flatten() {
        item[key] = value.clone();
    }
    core.state
        .store
        .lock()
        .event(&json!({"kind": "item", "threadId": thread, "item": item}))?;
    Ok(())
}

pub(crate) fn call(core: &Core, thread: &str, id: &str, state: &str) -> Result<()> {
    write(
        core,
        thread,
        id,
        "tool",
        json!({"state": state, "tool": {"name": "bash", "arguments": {}, "output": "x".repeat(4096)}}),
    )
}

fn rows(core: &Core, thread: &str) -> Result<Vec<Row>> {
    let store = core.state.store.lock();
    let mut statement = store
        .conn
        .prepare("SELECT seq, through, items, body FROM turns WHERE thread_id=?1 ORDER BY seq")?;
    let rows = statement
        .query_map([thread], |row| {
            Ok(Row {
                seq: row.get(0)?,
                through: row.get(1)?,
                items: row.get(2)?,
                body: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Every item of the thread folded in one pass: what the table must hold
/// once the projector has caught up.
fn whole(core: &Core, thread: &str) -> Result<Vec<Row>> {
    let store = core.state.store.lock();
    let mut statement = store.conn.prepare(
        "SELECT seq, json_remove(body,'$.tool.output') FROM items WHERE thread_id=?1 ORDER BY seq",
    )?;
    let mut items = statement.query([thread])?;
    let mut fold = Fold::default();
    let mut rows = Vec::new();
    while let Some(item) = items.next()? {
        let body: String = item.get(1)?;
        rows.extend(fold.push(item.get(0)?, serde_json::from_str(&body)?));
    }
    rows.extend(fold.finish());
    Ok(rows)
}

fn logged(core: &Core) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM log WHERE tbl=?1",
        [TABLE],
        |row| row.get(0),
    )?)
}

fn lists(core: &Core) -> Result<(Vec<String>, Vec<String>)> {
    let reader = core.state.reader.lock();
    Ok((
        behind(&reader.conn, &reader.host)?,
        orphans(&reader.conn, &reader.host)?,
    ))
}

#[tokio::test]
async fn rows_follow_item_writes_deletes_and_moves() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let id = thread(&core, "Folded")?;
    write(
        &core,
        &id,
        "ask",
        "user",
        json!({"text": "Do it", "message": {"type": "text", "text": "Do it"}}),
    )?;
    call(&core, &id, "early", "running")?;
    for index in 0..150 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    after = caught_up(&core, after)?;
    let held = rows(&core, &id)?;
    assert_eq!(held, whole(&core, &id)?);
    assert_eq!(
        held.iter().map(|row| row.items).collect::<Vec<_>>(),
        [64, 64, 24]
    );
    assert!(
        held.iter().all(|row| row.body.len() < 1024),
        "a row carries no tool output"
    );
    let shown: Vec<i64> = core
        .state
        .store
        .lock()
        .conn
        .prepare("SELECT shown FROM turns WHERE thread_id=?1 ORDER BY seq")?
        .query_map([&id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(shown, [1, 0, 0], "the prompt, then rows of calls alone");

    let written = logged(&core)?;
    call(&core, &id, "early", "complete")?;
    after = caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);
    assert_eq!(
        logged(&core)?,
        written + 1,
        "a change to an item of the first row writes that row only"
    );

    write(
        &core,
        &id,
        "draft",
        "assistant",
        json!({"state": "running", "text": "Half"}),
    )?;
    call(&core, &id, "half", "running")?;
    after = caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);
    core.state.store.lock().event(
        &json!({"kind": "retry", "threadId": id, "retry": null, "discarded": ["draft", "half"]}),
    )?;
    after = caught_up(&core, after)?;
    assert_eq!(
        rows(&core, &id)?,
        whole(&core, &id)?,
        "discarded items leave their row"
    );

    write(
        &core,
        &id,
        "ask-user",
        "question",
        json!({"state": "pending", "text": "Which?"}),
    )?;
    write(
        &core,
        &id,
        "answer",
        "user",
        json!({"answerTo": "ask-user", "text": "This"}),
    )?;
    write(
        &core,
        &id,
        "done",
        "assistant",
        json!({"reply": true, "text": "Done"}),
    )?;
    after = caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);
    core.state.store.lock().conn.execute_batch(&format!(
        "INSERT INTO events(thread_id,body) VALUES('{id}','{{\"kind\":\"usage\"}}');
        UPDATE items SET seq=(SELECT max(seq) FROM events), body=json_set(body,'$.text','That')
            WHERE thread_id='{id}' AND id='answer';"
    ))?;
    caught_up(&core, after)?;
    let held = rows(&core, &id)?;
    assert_eq!(
        held,
        whole(&core, &id)?,
        "an answer written again at a new seq moves"
    );
    assert_eq!(
        held.iter()
            .filter(|row| row.body.contains("\"answer\""))
            .count(),
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_start_folds_live_threads_and_then_only_what_changed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let live = thread(&core, "Live")?;
    let retired = thread(&core, "Retired")?;
    for id in [&live, &retired] {
        call(&core, id, "first", "complete")?;
        write(&core, id, "said", "assistant", json!({"text": "Done"}))?;
    }
    core.state
        .store
        .lock()
        .patch(json!({"id": retired, "placement": "retired"}))?;
    let after = backfill(&core)?;
    assert_eq!(
        lists(&core)?,
        (vec![live.clone()], vec![]),
        "a retired thread is folded when something reads or writes it, not at start"
    );
    assert!(catch_up(&core, &live)? > 0);
    assert_eq!(rows(&core, &live)?, whole(&core, &live)?);
    assert_eq!(lists(&core)?.0, Vec::<String>::new());
    assert_eq!(catch_up(&core, &live)?, 0);

    write(&core, &live, "more", "assistant", json!({"text": "More"}))?;
    assert_eq!(
        lists(&core)?.0,
        std::slice::from_ref(&live),
        "a logged change after its position"
    );
    catch_up(&core, &live)?;
    assert_eq!(rows(&core, &live)?, whole(&core, &live)?);

    write(
        &core,
        &retired,
        "late",
        "assistant",
        json!({"text": "Late"}),
    )?;
    caught_up(&core, after)?;
    let held = rows(&core, &retired)?;
    assert_eq!(
        held,
        whole(&core, &retired)?,
        "the first write a tail sees folds the thread whole"
    );
    assert!(!held.is_empty());

    log::forget(&core.state.store.lock().conn)?;
    assert_eq!(
        lists(&core)?.0,
        std::slice::from_ref(&live),
        "a position from another generation is no position"
    );
    core.state.store.lock().conn.execute(
        "UPDATE turns SET body='{\"entries\":[]}' WHERE thread_id=?1",
        [&live],
    )?;
    catch_up(&core, &live)?;
    assert_eq!(rows(&core, &live)?, whole(&core, &live)?);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn reopening_refolds_old_event_counts_once_without_rewriting_history() -> Result<()> {
    use crate::stop_all_tests::{core, reopen_with};

    let root = tempfile::tempdir()?;

    let old = core(root.path())?;
    let id = thread(&old, "Hidden")?;
    call(&old, &id, "tool", "complete")?;
    for i in 1..70 {
        write(&old, &id, &format!("hidden-{i}"), "reasoning", json!({}))?;
    }
    backfill(&old)?;
    catch_up(&old, &id)?;
    // An older build counted every item and left a current position.
    old.state.store.lock().conn.execute_batch(
        "UPDATE turns SET body=json_set(body,'$.entries[0].events',items);
         DELETE FROM maintenance WHERE task='turns_visible_events';",
    )?;
    let upgraded = reopen_with(old, || core(root.path())).await?;
    assert_eq!(lists(&upgraded)?.0, std::slice::from_ref(&id));
    let counts = || -> Result<Vec<i64>> {
        rows(&upgraded, &id)?
            .iter()
            .map(|row| {
                serde_json::from_str::<Value>(&row.body)?["entries"][0]["events"]
                    .as_i64()
                    .context("missing work count")
            })
            .collect()
    };
    assert_eq!(counts()?, [64, 6], "opening only invalidates the position");
    assert_eq!(catch_up(&upgraded, &id)?, 2);
    assert_eq!(counts()?, [1, 0]);
    assert_eq!(rows(&upgraded, &id)?, whole(&upgraded, &id)?);
    let core = reopen_with(upgraded, || core(root.path())).await?;
    assert!(lists(&core)?.0.is_empty());
    assert_eq!(catch_up(&core, &id)?, 0);
    assert_eq!(
        rows(&core, &id)?.iter().map(|row| row.items).sum::<i64>(),
        70
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_deleted_threads_rows_are_forgotten() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let id = thread(&core, "Gone")?;
    call(&core, &id, "first", "complete")?;
    after = caught_up(&core, after)?;
    assert!(!rows(&core, &id)?.is_empty());

    core.state.store.lock().mark_deleted(&id)?;
    after = caught_up(&core, after)?;
    let positions = |core: &Core| -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT count(*) FROM turns_through",
            [],
            |row| row.get(0),
        )?)
    };
    assert_eq!((rows(&core, &id)?.len(), positions(&core)?), (0, 0));

    core.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1", [&id])?;
    caught_up(&core, after)?;
    assert_eq!(
        (rows(&core, &id)?.len(), positions(&core)?),
        (0, 0),
        "a purge of its items folds nothing back"
    );

    assert_eq!(
        (
            catch_up(&core, &id)?,
            rows(&core, &id)?.len(),
            positions(&core)?
        ),
        (0, 0, 0),
        "a fold asked for after the thread went writes nothing"
    );

    core.state.store.lock().conn.execute_batch(
        "INSERT INTO turns VALUES('ghost',1,1,1,0,'{\"entries\":[]}');
        INSERT INTO turns_through VALUES('left',1,'generation');",
    )?;
    let (_, mut gone) = lists(&core)?;
    gone.sort();
    assert_eq!(gone, ["ghost", "left"]);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn turns_name_no_thread_in_the_log_and_reach_the_window() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let id = thread(&core, "Retired")?;
    call(&core, &id, "first", "complete")?;
    core.state
        .store
        .lock()
        .patch(json!({"id": id, "placement": "retired"}))?;
    after = caught_up(&core, after)?;
    let before = core.state.store.lock().retired_change_seqs()?;
    assert!(before.1.contains_key(&id));

    forget(&core, &id)?;
    catch_up(&core, &id)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);
    assert_eq!(
        core.state.store.lock().retired_change_seqs()?,
        before,
        "a hub that holds the thread whole does not fetch it again"
    );
    let store = core.state.store.lock();
    let named: i64 = store.conn.query_row(
        "SELECT count(*) FROM log WHERE tbl=?1 AND thread_id IS NOT NULL",
        [TABLE],
        |row| row.get(0),
    )?;
    assert_eq!(named, 0);
    let key = format!("[\"{id}\",");
    let older = app_batch(&store.conn, after, false)?;
    assert!(
        older.entries.iter().all(|entry| entry.tbl != TABLE),
        "a window that did not say `turns` gets none"
    );
    let window = app_batch(&store.conn, after, true)?;
    let turns: Vec<_> = window
        .entries
        .iter()
        .filter(|entry| entry.tbl == TABLE && entry.key.starts_with(&key))
        .collect();
    assert!(
        !turns.is_empty(),
        "a window that said `turns` tails its threads' turns"
    );
    for entry in turns {
        let row: Value =
            serde_json::from_str(entry.row.as_ref().context("a refolded row is kept")?.get())?;
        assert!(row["body"]["entries"].is_array(), "{row}");
    }
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn rows_match_a_whole_fold_after_any_mix_of_writes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    for seed in 0..3_u64 {
        let id = thread(&core, "Mixed")?;
        after = caught_up(&core, after)?;
        let mut state = 0x5eed_u64 + seed;
        let mut pick = |below: u64| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) % below
        };
        let mut ids: Vec<String> = Vec::new();
        for step in 0..400 {
            let sql = |sql: &str, item: &str| -> Result<()> {
                let store = core.state.store.lock();
                store.conn.execute(
                    "INSERT INTO events(thread_id,body) VALUES(?1,'{\"kind\":\"usage\"}')",
                    [&id],
                )?;
                store.conn.execute(
                    &format!("UPDATE items SET {sql} WHERE thread_id=?1 AND id=?2"),
                    params![id, item],
                )?;
                Ok(())
            };
            let known = (!ids.is_empty()).then(|| ids[pick(ids.len() as u64) as usize].clone());
            match (pick(20), known) {
                (0..=1, Some(item)) => {
                    core.state.store.lock().conn.execute(
                        "DELETE FROM items WHERE thread_id=?1 AND id=?2",
                        params![id, item],
                    )?;
                    ids.retain(|known| *known != item);
                }
                (2, Some(item)) => sql(
                    "seq=(SELECT max(seq) FROM events), body=json_set(body,'$.state','complete')",
                    &item,
                )?,
                (3..=4, Some(item)) => sql(
                    "body=json_set(body,'$.state','complete','$.text',printf('%.*c',?3,'x'))"
                        .replace("?3", &pick(3000).to_string())
                        .as_str(),
                    &item,
                )?,
                (5, Some(item)) => sql(
                    "body=json_set(body,'$.state','complete','$.display','background')",
                    &item,
                )?,
                (6, Some(item)) => sql(
                    "body=json_set(body,'$.state','complete','$.reply',json('true'),'$.display','reply')",
                    &item,
                )?,
                (kind, _) => {
                    let item = format!("item-{step}");
                    let text = "word ".repeat(pick(500) as usize);
                    match kind % 7 {
                        0 => write(&core, &id, &item, "user", json!({"text": text}))?,
                        1 => write(&core, &id, &item, "user", json!({"scheduled": true}))?,
                        2 => write(&core, &id, &item, "assistant", json!({"text": text}))?,
                        3 => write(&core, &id, &item, "assistant", json!({"state": "running"}))?,
                        4 => write(&core, &id, &item, "question", json!({"state": "pending"}))?,
                        5 => call(&core, &id, &item, "running")?,
                        _ => call(&core, &id, &item, "complete")?,
                    }
                    ids.push(item);
                }
            }
            if pick(3) == 0 {
                after = caught_up(&core, after)?;
                let shape = |rows: &[Row]| {
                    rows.iter()
                        .map(|row| (row.seq, row.through, row.items))
                        .collect::<Vec<_>>()
                };
                let (held, wanted) = (rows(&core, &id)?, whole(&core, &id)?);
                assert_eq!(
                    shape(&held),
                    shape(&wanted),
                    "seed {seed}, after step {step}"
                );
                assert_eq!(held, wanted, "seed {seed}, after step {step}");
            }
        }
        after = caught_up(&core, after)?;
        let held = rows(&core, &id)?;
        assert_eq!(held, whole(&core, &id)?, "seed {seed}");
        assert!(held.len() > 4, "{} rows", held.len());
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_refold_a_crash_cut_short_is_folded_whole() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Cut")?;
    for index in 0..1100 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);

    core.state.store.lock().conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id='call-0'",
        [&id],
    )?;
    let (changes, _) = pending(&core, &id)?.expect("a deleted item leaves the thread stale");
    assert!(
        changes.len() > 32,
        "every row moves by one item: {} changes",
        changes.len()
    );
    hold(&core, &id, &changes[..16], true, None)?;
    assert_ne!(rows(&core, &id)?, whole(&core, &id)?, "old and new rows");

    assert!(catch_up(&core, &id)? > 0);
    assert_eq!(
        rows(&core, &id)?,
        whole(&core, &id)?,
        "a fold after the crash compares every row"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn cleanup_waits_for_a_fold_under_way() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Folding")?;
    call(&core, &id, "first", "complete")?;
    caught_up(&core, after)?;

    let folding = FOLDING.lock();
    let cleanup = std::thread::Builder::new().name("forget".into()).spawn({
        let (core, id) = (core.clone(), id.clone());
        move || forget(&core, &id)
    })?;
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        !rows(&core, &id)?.is_empty(),
        "the rows stay while a fold holds the lock"
    );
    drop(folding);
    cleanup.join().expect("the cleanup thread")?;
    assert!(rows(&core, &id)?.is_empty());
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_directory_row_shows_the_newest_entry_and_since_when_the_thread_works() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let id = thread(&core, "Listed")?;
    let listed = |core: &Core| -> Result<Value> {
        let body: String = core.state.store.lock().conn.query_row(
            "SELECT body FROM directory WHERE id=?1",
            [&id],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&body)?)
    };
    let writes = |core: &Core| -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT count(*) FROM log WHERE tbl='directory'",
            [],
            |row| row.get(0),
        )?)
    };
    write(&core, &id, "ask", "user", json!({"text": "Fix the bug"}))?;
    core.state
        .store
        .lock()
        .event(&json!({"kind": "status", "threadId": id, "status": "running", "turn": true}))?;
    call(&core, &id, "call-0", "complete")?;
    after = caught_up(&core, after)?;
    let row = listed(&core)?;
    assert_eq!(
        (&row["last"]["kind"], &row["last"]["text"]),
        (&json!("user"), &json!("Fix the bug"))
    );
    let since = row["working"]["since"].clone();
    assert!(since.is_string(), "{row}");

    let written = writes(&core)?;
    for index in 1..200 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    after = caught_up(&core, after)?;
    let row = listed(&core)?;
    assert_eq!(
        row["last"]["text"], "Fix the bug",
        "the prompt, four rows of calls back"
    );
    assert_eq!(
        row["working"]["since"], since,
        "one run of work, whatever rows it spans"
    );
    assert_eq!(
        writes(&core)?,
        written,
        "more calls in a run write no directory row"
    );

    write(
        &core,
        &id,
        "done",
        "assistant",
        json!({"reply": true, "text": "é".repeat(200)}),
    )?;
    after = caught_up(&core, after)?;
    let row = listed(&core)?;
    assert_eq!(
        row["last"]["text"],
        json!("é".repeat(80)),
        "160 bytes, cut on a character"
    );
    assert_eq!(row["working"], Value::Null, "the newest entry is a reply");

    call(&core, &id, "after", "running")?;
    core.state
        .store
        .lock()
        .event(&json!({"kind": "status", "threadId": id, "status": "idle"}))?;
    caught_up(&core, after)?;
    let row = listed(&core)?;
    assert_eq!(
        row["working"],
        Value::Null,
        "a thread that is not running is not working"
    );
    assert!(serde_json::to_vec(&row)?.len() < 1024);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_row_that_shows_nothing_does_not_end_a_run_of_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Quiet")?;
    write(&core, &id, "ask", "user", json!({"text": "Fix the bug"}))?;
    core.state
        .store
        .lock()
        .event(&json!({"kind": "status", "threadId": id, "status": "running", "turn": true}))?;
    for index in 0..63 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    write(&core, &id, "silent", "assistant", json!({}))?;
    caught_up(&core, after)?;
    assert_eq!(
        rows(&core, &id)?.last().map(|row| row.body.as_str()),
        Some(r#"{"entries":[]}"#),
        "the newest row counts one item and shows none"
    );
    let row: String = core.state.reader.lock().conn.query_row(
        "SELECT body FROM directory WHERE id=?1",
        [&id],
        |row| row.get(0),
    )?;
    let row: Value = serde_json::from_str(&row)?;
    assert_eq!(row["last"]["text"], "Fix the bug");
    assert!(
        row["working"]["since"].is_string(),
        "the run of calls before the empty row is still the newest entry: {row}"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// An item changed in one batch of the log and another moved in a later
/// batch, both written before the projector reads either: the fold of the
/// first batch sees the move as well, and the rows equal a whole fold.
#[tokio::test]
async fn a_change_and_a_later_move_fold_as_a_whole_fold_does() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let (id, other) = (thread(&core, "Moved")?, thread(&core, "Busy")?);
    call(&core, &id, "one", "complete")?;
    call(&core, &id, "two", "complete")?;
    write(
        &core,
        &id,
        "answer",
        "user",
        json!({"answerTo": "asked", "text": "This"}),
    )?;
    call(&core, &id, "four", "running")?;
    write(&core, &id, "prompt", "user", json!({"text": "Next"}))?;
    let after = caught_up(&core, after)?;
    let held = rows(&core, &id)?;
    assert_eq!(held, whole(&core, &id)?);
    assert_eq!(
        held.iter().map(|row| row.items).collect::<Vec<_>>(),
        [2, 2, 1],
        "two calls, the answer and a call, the prompt"
    );

    call(&core, &id, "four", "complete")?;
    for index in 0..300 {
        call(&core, &other, &format!("call-{index}"), "complete")?;
    }
    core.state.store.lock().conn.execute_batch(&format!(
        "INSERT INTO events(thread_id,body) VALUES('{id}','{{\"kind\":\"usage\"}}');
        UPDATE items SET seq=(SELECT max(seq) FROM events) WHERE thread_id='{id}' AND id='answer';"
    ))?;
    let (through, more, written) = crate::projector::tail(&core, after)?;
    assert!(more, "the move is in a later batch of the log");
    for thread in &written {
        catch_up(&core, thread)?;
    }
    caught_up(&core, through)?;
    let held = rows(&core, &id)?;
    assert_eq!(held, whole(&core, &id)?);
    assert_eq!(
        held.iter().map(|row| row.items).collect::<Vec<_>>(),
        [3, 1, 1],
        "the three calls are one run of work again"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// An import of a longer copy deletes the history and writes it again at
/// new seqs, items of every kind: no row of the old seqs stays.
#[tokio::test]
async fn an_import_that_replaces_a_history_leaves_no_row_of_the_old_one() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Imported")?;
    for index in 0..150 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    let after = caught_up(&core, after)?;
    let before = rows(&core, &id)?;
    assert_eq!(before.len(), 3);

    let mut longer = core.state.store.lock().manifest(&id)?;
    let transcript = longer["transcript"]
        .as_array_mut()
        .expect("a manifest has a transcript");
    let mut more = transcript[0].clone();
    more["id"] = json!("call-more");
    transcript.push(more);
    core.state
        .store
        .lock()
        .import_thread(&longer, "h1", "Laptop")?;
    caught_up(&core, after)?;
    let held = rows(&core, &id)?;
    assert!(
        held[0].seq > before[2].through,
        "the import wrote every item at a new seq"
    );
    assert_eq!(held, whole(&core, &id)?);
    assert_eq!(held.iter().map(|row| row.items).sum::<i64>(), 151);
    core.state.agent.shutdown();
    Ok(())
}

/// A daemon that stops between two holds of a retired thread's fold
/// leaves it with rows of two folds. The next start folds it, with no
/// `turns` call to ask for it.
#[tokio::test]
async fn a_start_folds_a_retired_thread_whose_fold_was_cut_short() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let id = thread(&core, "Shelved")?;
    for index in 0..600 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    after = caught_up(&core, after)?;
    core.state
        .store
        .lock()
        .patch(json!({"id": id, "placement": "retired"}))?;
    caught_up(&core, after)?;
    assert_eq!(lists(&core)?.0, Vec::<String>::new());

    core.state.store.lock().conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id='call-0'",
        [&id],
    )?;
    let (changes, _) = pending(&core, &id)?.expect("every row moves by one item");
    hold(&core, &id, &changes[..16], true, None)?;
    assert_ne!(rows(&core, &id)?, whole(&core, &id)?, "old and new rows");

    let behind = lists(&core)?.0;
    assert_eq!(
        behind,
        std::slice::from_ref(&id),
        "a start lists the thread"
    );
    for thread in &behind {
        catch_up(&core, thread)?;
    }
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);
    assert_eq!(lists(&core)?.0, Vec::<String>::new());
    core.state.agent.shutdown();
    Ok(())
}

/// Where a fold of `thread` would begin now.
fn from(core: &Core, thread: &str) -> Result<Option<i64>> {
    let reader = core.state.reader.lock();
    Ok(stale(&reader.conn, thread, log::head(&reader.conn)?)?.map(|(from, _)| from))
}

/// A change to an item where it is folds from the row before it; an item
/// deleted, given a new seq, or written again by an import leaves no
/// trace of where it was, and the thread is folded from its first item.
#[tokio::test]
async fn a_fold_begins_at_the_change_unless_an_item_left_its_place() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let id = thread(&core, "Partly")?;
    let moves = |core: &Core| -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT coalesce((SELECT moves FROM items_moved WHERE thread_id=?1),0)",
            [&id],
            |row| row.get(0),
        )?)
    };
    for index in 0..300 {
        call(&core, &id, &format!("call-{index}"), "running")?;
    }
    after = caught_up(&core, after)?;
    let held = rows(&core, &id)?;
    assert_eq!(held.len(), 5);
    assert_eq!(from(&core, &id)?, None, "nothing changed");

    call(&core, &id, "appended", "complete")?;
    assert_eq!(from(&core, &id)?, Some(held[4].seq), "the newest row");
    call(&core, &id, "call-130", "complete")?;
    assert_eq!(
        from(&core, &id)?,
        Some(held[2].seq),
        "the row that holds the earliest change"
    );
    call(&core, &id, "call-128", "complete")?;
    assert_eq!(
        from(&core, &id)?,
        Some(held[1].seq),
        "a change to a row's first item: the row before"
    );
    after = caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);

    core.state.store.lock().conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id='call-299'",
        [&id],
    )?;
    assert_eq!(from(&core, &id)?, Some(i64::MIN), "a deleted item");
    assert_eq!(moves(&core)?, 1);
    after = caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);

    core.state.store.lock().conn.execute_batch(&format!(
        "INSERT INTO events(thread_id,body) VALUES('{id}','{{\"kind\":\"usage\"}}');
        UPDATE items SET seq=(SELECT max(seq) FROM events), body=json_set(body,'$.state','complete')
            WHERE thread_id='{id}' AND id='call-5';"
    ))?;
    assert_eq!(from(&core, &id)?, Some(i64::MIN), "an item given a new seq");
    assert_eq!(moves(&core)?, 2);
    after = caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);

    call(&core, &id, "appended", "complete")?;
    let newest = rows(&core, &id)?.last().expect("rows").seq;
    assert_eq!(
        from(&core, &id)?,
        Some(newest),
        "after a whole fold a change folds from its row again"
    );
    after = caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);

    core.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM items_moved WHERE thread_id=?1", [&id])?;
    call(&core, &id, "another", "complete")?;
    assert_eq!(
        from(&core, &id)?,
        Some(i64::MIN),
        "rows a build without the count wrote are not trusted"
    );
    caught_up(&core, after)?;
    assert_eq!(rows(&core, &id)?, whole(&core, &id)?);
    call(&core, &id, "last", "complete")?;
    assert!(from(&core, &id)? > Some(i64::MIN), "and then they are");
    core.state.agent.shutdown();
    Ok(())
}

/// Resident kilobytes, from page tables: this kernel's `/proc/self/status` reports none.
fn rss_kb() -> Result<u64> {
    let rollup = fs_err::read_to_string("/proc/self/smaps_rollup")?;
    let line = rollup
        .lines()
        .find(|line| line.starts_with("Rss:"))
        .ok_or_else(|| anyhow::anyhow!("no Rss in /proc/self/smaps_rollup"))?;
    Ok(line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("no value for Rss"))?
        .parse()?)
}

/// Runs `work` beside a `directory` reader and a memory sampler: how long
/// it took, the most resident memory seen, the slowest read and how many.
fn beside<T>(
    core: &Core,
    work: impl FnOnce() -> Result<T>,
) -> Result<(T, std::time::Duration, u64, f64, u32)> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (probing, stopped) = (core.clone(), stop.clone());
    let probe = std::thread::Builder::new()
        .name("directory-probe".into())
        .spawn(move || -> Result<(f64, u32)> {
            let (mut worst, mut reads) = (0f64, 0);
            while !stopped.load(Ordering::Relaxed) {
                let asked = std::time::Instant::now();
                crate::sync::directory(&probing.state.reader.lock().conn, Default::default())?;
                worst = worst.max(asked.elapsed().as_secs_f64() * 1e3);
                reads += 1;
            }
            Ok((worst, reads))
        })?;
    let stopped = stop.clone();
    let sampler = std::thread::Builder::new()
        .name("rss-sampler".into())
        .spawn(move || -> Result<u64> {
            let mut peak = 0;
            while !stopped.load(Ordering::Relaxed) {
                peak = peak.max(rss_kb()?);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Ok(peak)
        })?;
    let asked = std::time::Instant::now();
    let done = work();
    let took = asked.elapsed();
    stop.store(true, Ordering::Relaxed);
    let (worst, reads) = probe.join().expect("the probe thread")?;
    let peak = sampler.join().expect("the sampler thread")?;
    Ok((done?, took, peak, worst, reads))
}

/// For a thread of about 72 MB of items: its first fold, a fold after one
/// more item, and what the `items_moved` triggers add to deleting every
/// item of such a thread and to a replica's replacing every item of one
/// (`replica_put_items`). Prints a line a measurement.
#[tokio::test]
#[ignore = "measurement; Linux only"]
async fn folds_and_deletes_of_a_large_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let said = "A sentence an agent writes between its calls. ".repeat(8);
    let large = |title: &str| -> Result<String> {
        let id = thread(&core, title)?;
        for index in 0..17_000 {
            if index % 40 == 0 {
                let text = format!("Prompt {index}");
                write(
                    &core,
                    &id,
                    &format!("ask-{index}"),
                    "user",
                    json!({"text": text}),
                )?;
            }
            if index % 3 == 0 {
                write(
                    &core,
                    &id,
                    &format!("say-{index}"),
                    "assistant",
                    json!({"text": said}),
                )?;
            }
            call(&core, &id, &format!("call-{index}"), "complete")?;
        }
        Ok(id)
    };
    let id = large("Large")?;
    backfill(&core)?;
    let (items, bytes): (i64, i64) = core.state.store.lock().conn.query_row(
        "SELECT count(*), sum(length(body)) FROM items WHERE thread_id=?1",
        [&id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let before = rss_kb()?;
    let ((changes, at), held, peak, worst, reads) = beside(&core, || {
        Ok(pending(&core, &id)?.expect("the thread is unfolded"))
    })?;
    println!(
        "large_thread first_fold items={items} items_bytes={bytes} rows={} reader_held_ms={} rss_before_kb={before} rss_peak_kb={peak} directory_worst_ms={worst:.2} directory_reads={reads}",
        changes.len(),
        held.as_millis(),
    );
    let wrote = std::time::Instant::now();
    for chunk in changes.chunks(16) {
        hold(&core, &id, chunk, false, None)?;
    }
    hold(&core, &id, &[], false, Some(at))?;
    println!("large_thread wrote_ms={}", wrote.elapsed().as_millis());
    drop(changes);

    for (label, whole) in [("from_the_change", false), ("from_the_first_item", true)] {
        call(&core, &id, &format!("call-{label}"), "complete")?;
        if whole {
            core.state
                .store
                .lock()
                .conn
                .execute("DELETE FROM turns_through WHERE thread_id=?1", [&id])?;
        }
        let before = rss_kb()?;
        let ((changes, at), held, peak, worst, reads) =
            beside(&core, || Ok(pending(&core, &id)?.expect("one more item")))?;
        println!(
            "large_thread fold_after_one_item {label} changes={} reader_held_us={} rss_before_kb={before} rss_peak_kb={peak} directory_worst_ms={worst:.2} directory_reads={reads}",
            changes.len(),
            held.as_micros(),
        );
        hold(&core, &id, &changes, false, Some(at))?;
    }

    let threads = [large("A")?, large("B")?, large("C")?, large("D")?];
    backfill(&core)?;
    for (index, thread) in threads.iter().enumerate() {
        let store = core.state.store.lock();
        let triggers = index % 2 == 0;
        if !triggers {
            store.conn.execute_batch(
                "DROP TRIGGER IF EXISTS items_moved_delete; DROP TRIGGER IF EXISTS items_moved_update;",
            )?;
        }
        let began = std::time::Instant::now();
        let gone = store
            .conn
            .execute("DELETE FROM items WHERE thread_id=?1", [thread])?;
        println!(
            "large_thread delete_every_item triggers={triggers} items={gone} ms={}",
            began.elapsed().as_millis()
        );
        store.conn.execute_batch(ITEMS_MOVED)?;
    }

    for index in 0..4 {
        let mut store = core.state.store.lock();
        let mut peer = store.new_thread(
            &format!("11111111-1111-4111-8111-11111111111{index}"),
            "A peer's thread",
            &crate::model::Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        peer.host = "peer-host".into();
        store.replica_put_thread(&peer)?;
        let items: Vec<Value> = (1..=23_092)
            .map(|seq| {
                json!({
                    "id": format!("call-{seq}"), "seq": seq, "threadId": peer.id, "kind": "tool",
                    "state": "complete", "text": "",
                    "tool": {"name": "bash", "arguments": {}, "output": "x".repeat(3200)},
                })
            })
            .collect();
        store.replica_put_items(&peer.id, &items, false)?;
        let triggers = index % 2 == 0;
        if !triggers {
            store.conn.execute_batch(
                "DROP TRIGGER IF EXISTS items_moved_delete; DROP TRIGGER IF EXISTS items_moved_update;",
            )?;
        }
        let began = std::time::Instant::now();
        store.replica_put_items(&peer.id, &items, true)?;
        println!(
            "large_thread replica_replace_every_item triggers={triggers} items={} ms={}",
            items.len(),
            began.elapsed().as_millis()
        );
        store.conn.execute_batch(ITEMS_MOVED)?;
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_notification_stored_without_its_needs_folds_with_the_ones_it_declared() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Alerts")?;
    let declared = serde_json::from_value::<crate::needs_human::DeclaredNeed>(json!({
        "kind": "decision",
        "url": "thread:other",
        "title": "Choose direction",
        "question": "Choose direction",
        "blocked_on": "Choose an option or provide details"
    }))?;
    write(
        &core,
        &id,
        "alert",
        "assistant",
        json!({"text": "One decision", "notification": true}),
    )?;
    core.state
        .store
        .lock()
        .declare_needs(&id, Some("alert"), std::slice::from_ref(&declared))?;
    write(&core, &id, "later", "assistant", json!({"text": "Done"}))?;
    caught_up(&core, after)?;
    let entries: Vec<Value> = rows(&core, &id)?
        .iter()
        .flat_map(|row| {
            serde_json::from_str::<Value>(&row.body).map_or_else(
                |_| Vec::new(),
                |body| body["entries"].as_array().cloned().unwrap_or_default(),
            )
        })
        .collect();
    let alert = entries
        .iter()
        .find(|entry| entry["id"] == "alert")
        .context("the notification is a row entry")?;
    assert_eq!(alert["needs"], json!([declared]));
    Ok(())
}
