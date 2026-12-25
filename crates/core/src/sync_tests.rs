use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::{
    app::Core,
    log,
    projector::{self, backfill},
    projector_tests::{caught_up, core, thread},
    remote_control::answer,
    store::Store,
    sync::{self, Announcer, DirectoryArgs, TailArgs, TurnsArgs, WANT},
    turn_rows,
    turn_rows_tests::{call, write},
};

const HOST: &str = "host-owner";

fn store() -> Result<(tempfile::TempDir, Store)> {
    let root = tempfile::tempdir()?;
    fs_err::write(root.path().join("remote-control-host-id"), HOST)?;
    let store = Store::open(root.path())?;
    Ok((root, store))
}

fn list(conn: &Connection, id: &str, position: i64, placement: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO directory VALUES(?1, json_object('id',?1,'host',?2,'title','A thread with a title of ordinary length','placement',?4,'position',?3))
            ON CONFLICT(id) DO UPDATE SET body=excluded.body",
        params![id, HOST, position, placement],
    )?;
    Ok(())
}

fn keys(reply: &Value) -> Vec<String> {
    reply["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["key"].as_str().map(str::to_owned))
        .collect()
}

fn tail(
    conn: &Connection,
    generation: &Value,
    after: &Value,
    limit: Option<usize>,
) -> Result<Value> {
    sync::tail(
        conn,
        TailArgs {
            generation: generation.as_str().unwrap_or_default().to_owned(),
            after: after.as_i64().unwrap_or_default(),
            want: Vec::new(),
            limit_bytes: limit,
        },
    )
}

fn turn_keys(reply: &Value) -> Vec<(String, i64)> {
    reply["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["tbl"] == "turns")
        .map(|entry| {
            let row = &entry["row"];
            assert_eq!(
                entry["key"],
                json!(json!([row["thread_id"], row["seq"]]).to_string()),
                "a paged entry is keyed as a logged one"
            );
            (
                row["thread_id"].as_str().unwrap().to_owned(),
                row["seq"].as_i64().unwrap(),
            )
        })
        .collect()
}

fn held(core: &Core, thread: &str) -> Result<Vec<(String, i64)>> {
    let store = core.state.store.lock();
    let mut statement = store
        .conn
        .prepare("SELECT seq FROM turns WHERE thread_id=?1 ORDER BY seq DESC")?;
    let rows = statement
        .query_map([thread], |row| Ok((thread.to_owned(), row.get(0)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

#[tokio::test]
async fn a_client_wants_a_thread_pages_its_turns_and_tails_only_its_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let (mine, other) = (thread(&core, "Mine")?, thread(&core, "Other")?);
    for id in [&mine, &other] {
        for index in 0..200 {
            call(&core, id, &format!("call-{index}"), "complete")?;
        }
    }
    after = caught_up(&core, after)?;
    let first = sync::directory(&core.state.reader.lock().conn, DirectoryArgs::default())?;

    let mut paged = Vec::new();
    let mut before = None;
    loop {
        let page = sync::turns(
            &core,
            TurnsArgs {
                thread_id: Some(mine.clone()),
                thread_ids: Vec::new(),
                before,
                limit_bytes: Some(1),
                limit_rows: None,
                full: false,
            },
        )?;
        assert!(page["asOf"].as_i64() >= first["through"].as_i64());
        assert!(serde_json::to_vec(&page)?.len() < 4096);
        paged.extend(turn_keys(&page));
        before = page["before"].as_i64();
        if before.is_none() {
            break;
        }
    }
    assert_eq!(paged.len(), 4);
    assert_eq!(paged, held(&core, &mine)?, "every row, newest first, once");

    for id in [&mine, &other] {
        write(
            &core,
            id,
            "done",
            "assistant",
            json!({"reply": true, "text": "Done"}),
        )?;
    }
    caught_up(&core, after)?;
    let wanting = |want: Vec<String>| {
        sync::tail(
            &core.state.reader.lock().conn,
            TailArgs {
                generation: first["generation"].as_str().unwrap().to_owned(),
                after: first["through"].as_i64().unwrap(),
                want,
                limit_bytes: None,
            },
        )
    };
    let changed = wanting(vec![mine.clone()])?;
    assert_eq!(
        turn_keys(&changed),
        held(&core, &mine)?[..1],
        "the changed row of the wanted thread, and no row of another"
    );
    assert_eq!(
        changed["entries"][0]["row"]["body"]["entries"][1]["id"],
        "done"
    );
    assert_eq!(turn_keys(&wanting(Vec::new())?), []);
    let newest = sync::turns(
        &core,
        TurnsArgs {
            thread_id: Some(mine.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: Some(1),
            limit_rows: None,
            full: false,
        },
    )?;
    assert_eq!(
        newest["entries"][0]["row"], changed["entries"][0]["row"],
        "a paged row is the row a tail carries"
    );
    let three = sync::turns(
        &core,
        TurnsArgs {
            thread_id: Some(mine.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: None,
            limit_rows: Some(3),
            full: false,
        },
    )?;
    assert_eq!(turn_keys(&three), held(&core, &mine)?[..3]);
    assert_eq!(three["before"], json!(held(&core, &mine)?[2].1));

    let several = |limit_bytes: Option<usize>| {
        sync::turns(
            &core,
            TurnsArgs {
                thread_id: None,
                thread_ids: vec![mine.clone(), "no-such-thread".into(), other.clone()],
                before: None,
                limit_bytes,
                limit_rows: Some(3),
                full: false,
            },
        )
    };
    let all = several(None)?;
    assert_eq!(
        turn_keys(&all),
        [&held(&core, &mine)?[..3], &held(&core, &other)?[..3]].concat(),
        "the newest three rows of each thread the host lists, in the order asked"
    );
    assert_eq!(all["rest"], json!([]));
    let written = log::head(&core.state.reader.lock().conn)?;
    for index in 0..8 {
        write(
            &core,
            &mine,
            &format!("long-{index}"),
            "assistant",
            json!({"reply": true, "text": "word ".repeat(400)}),
        )?;
    }
    caught_up(&core, written)?;
    let many = sync::turns(
        &core,
        TurnsArgs {
            thread_id: None,
            thread_ids: vec![mine.clone(), other.clone()],
            before: None,
            limit_bytes: Some(1),
            limit_rows: Some(1_000_000),
            full: false,
        },
    )?;
    assert_eq!(
        turn_keys(&many),
        held(&core, &mine)?[..1],
        "a page full at its first row stops there, whatever rows were asked for"
    );
    assert!(serde_json::to_vec(&many)?.len() < 4096);
    assert_eq!(
        many["rest"],
        json!([other]),
        "and names the thread it did not reach"
    );
    assert!(wanting(vec![mine.clone(); WANT + 1]).is_err());
    core.state.agent.shutdown();
    Ok(())
}

/// The ids of the items the turns rows of `page` show.
fn shown_ids(page: &Value) -> Vec<String> {
    page["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| {
            entry["row"]["body"]["entries"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn a_reply_the_projector_has_not_folded_yet_triggers_background_catch_up_without_blocking()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Answered")?;
    write(&core, &id, "ask", "user", json!({"text": "Ask"}))?;
    let after = caught_up(&core, after)?;
    assert!(
        !held(&core, &id)?.is_empty(),
        "the projector folded the prompt"
    );
    let through_before = sync::turns(
        &core,
        TurnsArgs {
            thread_id: Some(id.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: None,
            limit_rows: None,
            full: false,
        },
    )?["entries"][0]["row"]["through"]
        .as_i64()
        .context("folded row carries through watermark")?;

    // The reply that ends the turn, written before the projector folds it.
    write(
        &core,
        &id,
        "done",
        "assistant",
        json!({"reply": true, "text": "Done"}),
    )?;
    // Hold `FOLDING` to prove `pull("turns")` returns immediately with existing
    // coherent rows and never blocks the UI click path on `turn_rows::catch_up`.
    let folding = turn_rows::FOLDING.lock();
    let page = sync::turns(
        &core,
        TurnsArgs {
            thread_id: Some(id.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: None,
            limit_rows: None,
            full: false,
        },
    )?;
    assert_eq!(
        shown_ids(&page),
        ["ask"],
        "returns existing folded rows immediately while a fold is blocked"
    );
    assert_eq!(
        page["entries"][0]["row"]["through"].as_i64(),
        Some(through_before),
        "preserves the row's through watermark so clients overlay newer live items"
    );
    let as_of = page["asOf"].as_i64().context("page carries asOf")?;
    let generation = page["generation"]
        .as_str()
        .context("page carries generation")?
        .to_owned();
    drop(folding);

    // Without calling `sync::turns` again, the background `catch_up` scheduled
    // by the single stale read must deliver the updated folded row via `tail`
    // after `asOf`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let delta = sync::tail(
            &core.state.reader.lock().conn,
            TailArgs {
                generation: generation.clone(),
                after: as_of,
                want: vec![id.clone()],
                limit_bytes: None,
            },
        )?;
        if shown_ids(&delta) == ["ask", "done"] {
            assert_eq!(turn_keys(&delta), held(&core, &id)?);
            break;
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "background catch_up never delivered the folded reply via tail: {delta}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    caught_up(&core, after)?;
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_turns_returns_immediately_and_coalesces_repeated_background_catch_ups() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let mut ids = Vec::new();
    for index in 0..5 {
        let id = thread(&core, &format!("Rapid clicks {index}"))?;
        write(&core, &id, "ask", "user", json!({"text": "Ask"}))?;
        ids.push(id);
    }
    let after = caught_up(&core, after)?;
    for id in &ids {
        write(
            &core,
            id,
            "later",
            "assistant",
            json!({"reply": true, "text": "Later"}),
        )?;
    }

    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let active_workers = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_concurrent_workers = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let runs_counter = runs.clone();
    let active_counter = active_workers.clone();
    let max_counter = max_concurrent_workers.clone();
    let watched = ids[0].clone();
    turn_rows::set_test_background_catch_up_observer(
        &core,
        Some(std::sync::Arc::new(move |thread_id| {
            let now = active_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            max_counter.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
            if thread_id == watched {
                runs_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            active_counter.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        })),
    );

    let folding = turn_rows::FOLDING.lock();
    // Repeated clicks on the same thread + a batch read across 5 distinct stale threads.
    for _ in 0..10 {
        let page = sync::turns(
            &core,
            TurnsArgs {
                thread_id: Some(ids[0].clone()),
                thread_ids: Vec::new(),
                before: None,
                limit_bytes: None,
                limit_rows: None,
                full: false,
            },
        )?;
        assert_eq!(shown_ids(&page), ["ask"]);
    }
    let batch = sync::turns(
        &core,
        TurnsArgs {
            thread_id: None,
            thread_ids: ids.clone(),
            before: None,
            limit_bytes: None,
            limit_rows: Some(1),
            full: false,
        },
    )?;
    assert_eq!(batch["entries"].as_array().map(Vec::len), Some(ids.len()));
    drop(folding);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut all_done = true;
        for id in &ids {
            let updated = sync::turns(
                &core,
                TurnsArgs {
                    thread_id: Some(id.clone()),
                    thread_ids: Vec::new(),
                    before: None,
                    limit_bytes: None,
                    limit_rows: None,
                    full: false,
                },
            )?;
            if shown_ids(&updated) != ["ask", "later"] {
                all_done = false;
                break;
            }
        }
        if all_done {
            break;
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "coalesced background catch_up never folded all threads"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let total_runs = runs.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        (1..=2).contains(&total_runs),
        "10 clicks must coalesce into at most 2 background catch_up passes, got {total_runs}"
    );
    assert_eq!(
        max_concurrent_workers.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "distinct stale threads must drain through a single bounded background worker"
    );

    turn_rows::set_test_background_catch_up_observer(&core, None);
    caught_up(&core, after)?;
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn paging_back_to_an_older_turn_keeps_a_file_only_reply() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Files")?;
    let files =
        json!([{"path": "/saved/chart.png", "name": "chart.png", "mediaType": "image/png"}]);
    write(&core, &id, "ask", "user", json!({"text": "Chart"}))?;
    write(&core, &id, "empty", "assistant", json!({"attachments": []}))?;
    write(
        &core,
        &id,
        "file",
        "assistant",
        json!({"reply": true, "attachments": files}),
    )?;
    write(&core, &id, "next", "user", json!({"text": "Next"}))?;
    caught_up(&core, after)?;

    let latest = answer(&core, "turns", json!({"threadId": id, "limitRows": 1})).await?;
    let before = latest["before"].as_i64().context("older turn")?;
    let older = answer(&core, "turns", json!({"threadId": id, "before": before})).await?;
    let entries = &older["entries"][0]["row"]["body"]["entries"];
    assert_eq!(entries[1]["id"], "file");
    assert_eq!(entries[1]["attachments"], files);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_thread_nothing_folded_is_folded_when_its_turns_are_first_read() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let retired = thread(&core, "Retired")?;
    call(&core, &retired, "first", "complete")?;
    write(
        &core,
        &retired,
        "done",
        "assistant",
        json!({"text": "Done"}),
    )?;
    core.state
        .store
        .lock()
        .patch(json!({"id": retired, "placement": "retired"}))?;
    let after = backfill(&core)?;
    assert_eq!(held(&core, &retired)?, []);

    let turns = |thread: &str| {
        sync::turns(
            &core,
            TurnsArgs {
                thread_id: Some(thread.to_owned()),
                thread_ids: Vec::new(),
                before: None,
                limit_bytes: None,
                limit_rows: None,
                full: false,
            },
        )
    };
    let page = turns(&retired)?;
    assert_eq!(turn_keys(&page), held(&core, &retired)?);
    assert_eq!(
        page["entries"][0]["row"]["body"]["entries"][1]["id"],
        "done"
    );
    assert_eq!(page["before"], Value::Null);
    caught_up(&core, after)?;
    let listed: String = core.state.reader.lock().conn.query_row(
        "SELECT json_extract(body,'$.last.text') FROM directory WHERE id=?1",
        [&retired],
        |row| row.get(0),
    )?;
    assert_eq!(
        listed, "Done",
        "the fold a read made reaches the directory row"
    );
    assert!(turns("no-such-thread").is_err());
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_client_pages_the_directory_then_tails_what_changed_since_its_first_page() -> Result<()> {
    let (_root, store) = store()?;
    let conn = &store.conn;
    for position in 0..40 {
        list(
            conn,
            &format!("live-{position:02}"),
            40 - position,
            "active",
        )?;
    }
    list(conn, "old", 0, "retired")?;

    let mut seen = Vec::new();
    let mut after = None;
    let mut first: Option<Value> = None;
    loop {
        let page = sync::directory(
            conn,
            DirectoryArgs {
                retired: false,
                after: after.take(),
                limit_bytes: Some(1),
            },
        )?;
        let size = serde_json::to_vec(&page)?.len();
        assert!(size < 4096, "a page of the smallest size is {size} bytes");
        seen.extend(keys(&page));
        if first.is_none() {
            list(conn, "live-39", 1, "retired")?;
            list(conn, "late", 100, "active")?;
            conn.execute("DELETE FROM directory WHERE id='live-00'", [])?;
        }
        after = serde_json::from_value(page["next"].clone())?;
        first.get_or_insert(page);
        if after.is_none() {
            break;
        }
    }
    let first = first.expect("one page at least");
    let mut once = seen.clone();
    once.sort();
    once.dedup();
    assert_eq!(once.len(), seen.len(), "no row is paged twice");
    assert_eq!(seen[1], "live-38", "pages follow sidebar order");
    assert!(
        (1..39).all(|position| seen.contains(&format!("live-{position:02}"))),
        "a row that did not change is in some page: {seen:?}"
    );
    assert!(
        !seen.contains(&"old".to_owned()),
        "retired rows are a page of their own"
    );

    let changed = tail(conn, &first["generation"], &first["through"], None)?;
    assert_eq!(changed["more"], false);
    let mut entries = changed["entries"].as_array().cloned().unwrap_or_default();
    entries.sort_by_key(|entry| entry["key"].as_str().map(str::to_owned));
    assert_eq!(
        entries
            .iter()
            .map(|entry| (&entry["key"], &entry["row"]["body"]["placement"]))
            .collect::<Vec<_>>(),
        [
            (&json!("late"), &json!("active")),
            (&json!("live-00"), &Value::Null),
            (&json!("live-39"), &json!("retired")),
        ],
        "every change after the first page arrives, a deleted row as a null row"
    );
    assert_eq!(changed["through"], json!(log::head(conn)?));

    let retired = sync::directory(
        conn,
        DirectoryArgs {
            retired: true,
            ..DirectoryArgs::default()
        },
    )?;
    assert_eq!(keys(&retired), ["old", "live-39"]);
    assert_eq!(retired["next"], Value::Null);
    Ok(())
}

#[test]
fn a_tail_is_bounded_resumes_from_its_cursor_and_skips_other_tables() -> Result<()> {
    let (_root, store) = store()?;
    let conn = &store.conn;
    let generation = json!(log::generation(conn)?);
    for position in 0..600 {
        list(conn, &format!("thread-{position:03}"), position, "active")?;
    }
    list(conn, "thread-000", 0, "backlog")?;

    let mut cursor = json!(0);
    let mut held = std::collections::BTreeMap::new();
    let mut calls = 0;
    loop {
        let reply = tail(conn, &generation, &cursor, Some(usize::MAX))?;
        assert!(
            serde_json::to_vec(&reply)?.len() < 64 * 1024,
            "no reply reaches 64 KiB, whatever the client asks for"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            held.insert(
                entry["key"].as_str().unwrap_or_default().to_owned(),
                entry["row"]["body"]["placement"].clone(),
            );
        }
        calls += 1;
        cursor = reply["through"].clone();
        if reply["more"] == false {
            break;
        }
    }
    assert!(calls > 1, "600 rows do not fit one reply");
    assert_eq!(held.len(), 600);
    assert_eq!(held["thread-000"], "backlog", "the newest copy of a row");

    conn.execute(
        "INSERT INTO threads VALUES('t', json_object('id','t','host',?1,'title','t'))",
        [HOST],
    )?;
    let quiet = tail(conn, &generation, &cursor, None)?;
    assert_eq!(keys(&quiet), Vec::<String>::new());
    assert_eq!(
        quiet["through"],
        json!(log::head(conn)?),
        "the cursor passes entries of tables the client does not hold"
    );

    assert_eq!(
        tail(conn, &json!("another-store"), &cursor, None)?,
        json!({"rebase": true})
    );
    assert_eq!(
        tail(conn, &generation, &json!(i64::MAX), None)?,
        json!({"rebase": true}),
        "a cursor past the head is from a store this one replaced"
    );

    let oldest: i64 = conn.query_row("SELECT min(seq) FROM log", [], |row| row.get(0))?;
    conn.execute("DELETE FROM log WHERE seq<=?1", [oldest + 1])?;
    assert_eq!(
        tail(conn, &generation, &json!(oldest), None)?,
        json!({"rebase": true}),
        "a cursor older than the oldest entry kept would pass over the dropped one"
    );
    let kept = tail(conn, &generation, &json!(oldest + 1), None)?;
    assert!(kept["rebase"].is_null(), "{kept}");
    assert_eq!(kept["generation"], generation);
    Ok(())
}

#[test]
fn a_reply_stays_bounded_whatever_a_title_holds() -> Result<()> {
    let (_root, store) = store()?;
    let conn = &store.conn;
    let title = "é".repeat(35_000);
    let thread = json!({"id": "long", "host": HOST, "title": title, "placement": "active", "position": 0, "status": "idle"});
    let row = projector::row(&thread, HOST).expect("a thread of this host");
    let head = row["title"].as_str().unwrap_or_default();
    assert!(
        head.len() <= projector::TITLE && head.len() > projector::TITLE - 4,
        "a title is cut on a character boundary: {} bytes",
        head.len()
    );
    assert!(title.starts_with(head));
    conn.execute(
        "INSERT INTO directory VALUES('long', ?1)",
        [row.to_string()],
    )?;

    let page = sync::directory(
        conn,
        DirectoryArgs {
            limit_bytes: Some(1),
            ..DirectoryArgs::default()
        },
    )?;
    assert_eq!(keys(&page), ["long"]);
    assert!(serde_json::to_vec(&page)?.len() < 4096);
    let changed = tail(conn, &page["generation"], &json!(0), Some(1))?;
    assert_eq!(keys(&changed), ["long"]);
    assert!(serde_json::to_vec(&changed)?.len() < 4096);
    Ok(())
}

#[test]
fn a_directory_page_reads_its_rows_in_order_from_an_index() -> Result<()> {
    let (_root, store) = store()?;
    for seek in [false, true] {
        let sql = format!("EXPLAIN QUERY PLAN {}", sync::page_sql(seek));
        let mut statement = store.conn.prepare(&sql)?;
        let detail = |row: &rusqlite::Row<'_>| row.get(3);
        let plan: Vec<String> = if seek {
            statement.query_map(params![false, 0, ""], detail)?
        } else {
            statement.query_map(params![false], detail)?
        }
        .collect::<rusqlite::Result<_>>()?;
        let plan = plan.join("; ");
        assert!(
            plan.contains("directory_order") && !plan.contains("TEMP B-TREE"),
            "a page reads its rows in order from the index: {plan}"
        );
        assert_eq!(
            plan.contains("<expr>>?"),
            seek,
            "a later page seeks past its cursor: {plan}"
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_row_an_older_build_wrote_is_served_only_after_the_start_up_comparison() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core, "Long")?;
    let title = "é".repeat(35_000);
    let generation = {
        let mut store = core.state.store.lock();
        store.patch(json!({"id": id, "title": title}))?;
        let host = store.host.clone();
        store.conn.execute(
            "INSERT INTO directory VALUES(?1, json_object('id',?1,'host',?2,'title',?3,'placement','active','position',0))",
            params![id, host, title],
        )?;
        log::generation(&store.conn)?
    };
    let calls = [
        ("directory", json!({"limitBytes": 1})),
        (
            "sync",
            json!({"generation": generation, "after": 0, "limitBytes": 1}),
        ),
    ];
    for (call, args) in &calls {
        let refused = answer(&core, call, args.clone()).await;
        assert!(
            refused.is_err_and(|error| error.to_string().contains("start-up comparison")),
            "{call} waits for the comparison and then says so"
        );
    }

    backfill(&core)?;
    for (call, args) in &calls {
        let reply = answer(&core, call, args.clone()).await?;
        assert_eq!(keys(&reply), std::slice::from_ref(&id), "{call}");
        assert!(serde_json::to_vec(&reply)?.len() < 4096, "{call}");
    }
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_page_of_turns_seeks_to_the_rows_before_its_cursor() -> Result<()> {
    let (_root, store) = store()?;
    for seek in [false, true] {
        let sql = format!("EXPLAIN QUERY PLAN {}", sync::turns_sql(seek));
        let mut statement = store.conn.prepare(&sql)?;
        let detail = |row: &rusqlite::Row<'_>| row.get(3);
        let plan: Vec<String> = if seek {
            statement.query_map(params!["thread", 0], detail)?
        } else {
            statement.query_map(params!["thread"], detail)?
        }
        .collect::<rusqlite::Result<_>>()?;
        let plan = plan.join("; ");
        assert!(
            plan.contains("thread_id=?") && !plan.contains("TEMP B-TREE"),
            "a page reads one thread's rows in order: {plan}"
        );
        assert_eq!(plan.contains("seq<?"), seek, "{plan}");
    }
    Ok(())
}

#[tokio::test]
async fn a_host_announces_its_head_when_a_row_it_serves_changes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut after = backfill(&core)?;
    let id = thread(&core, "Mine")?;
    after = caught_up(&core, after)?;
    let mut announcer = Announcer::default();
    let mut due = |repeat| announcer.due(&core.state.reader.lock().conn, repeat);

    let first = due(false)?.expect("the first look announces");
    let head = log::head(&core.state.reader.lock().conn)?;
    assert_eq!(first["head"], json!(head.0));
    assert_eq!(due(false)?, None, "nothing changed");
    assert_eq!(
        due(true)?,
        Some(first.clone()),
        "a repeat sends the head again"
    );

    core.state
        .store
        .lock()
        .patch(json!({"id": id, "draft": "a draft no client lists"}))?;
    after = caught_up(&core, after)?;
    assert_eq!(due(false)?, None, "a write that changes no served row");

    core.state
        .store
        .lock()
        .patch(json!({"id": id, "title": "Renamed"}))?;
    caught_up(&core, after)?;
    let moved = due(false)?.expect("a directory row changed");
    let batch = tail(
        &core.state.reader.lock().conn,
        &first["generation"],
        &first["head"],
        None,
    )?;
    assert_eq!(keys(&batch), std::slice::from_ref(&id));
    assert_eq!(moved["head"], batch["entries"][0]["seq"]);
    assert!(
        batch["through"].as_i64() >= moved["head"].as_i64(),
        "a client that pulled is at or past the head"
    );
    assert_eq!(due(false)?, None);

    let before = log::head(&core.state.reader.lock().conn)?;
    core.state
        .store
        .lock()
        .patch(json!({"id": id, "title": "Renamed again"}))?;
    caught_up(&core, before)?;
    assert_eq!(
        announcer.look(&core.state.reader.lock().conn, before, false)?,
        None,
        "a look that read the log before a row was written does not see it"
    );
    let found = announcer
        .due(&core.state.reader.lock().conn, false)?
        .expect("and the next look finds it");
    assert!(found["head"].as_i64() > Some(before.0));
    core.state.agent.shutdown();
    Ok(())
}

/// A fold that moves every row of a thread is stopped between two of its
/// holds, with rows of the old fold beside rows of the new one. A page
/// asked for then waits for the fold and holds rows of one fold.
#[tokio::test]
async fn a_page_holds_rows_of_one_fold() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Rewritten")?;
    for index in 0..1100 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    caught_up(&core, after)?;
    core.state.store.lock().conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id='call-0'",
        [&id],
    )?;
    let overlaps = |ranges: &[(i64, i64)]| ranges.windows(2).any(|pair| pair[1].0 <= pair[0].1);

    let (paused, at_the_pause) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel::<()>();
    let fold = std::thread::Builder::new().name("fold".into()).spawn({
        let (core, id) = (core.clone(), id.clone());
        let mut first = true;
        move || {
            turn_rows::fold(&core, &id, move || {
                if std::mem::take(&mut first) {
                    paused.send(()).expect("the test waits for the first pause");
                    resumed.recv().expect("the test resumes the fold");
                }
            })
        }
    })?;
    at_the_pause.recv()?;
    {
        let store = core.state.store.lock();
        let ranges: Vec<(i64, i64)> = store
            .conn
            .prepare("SELECT seq, through FROM turns WHERE thread_id=?1 ORDER BY seq")?
            .query_map([&id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(overlaps(&ranges), "rows of two folds");
        assert_eq!(
            turn_rows::position(&store.conn, &id)?,
            None,
            "and no position to say they are current"
        );
    }

    let page = std::thread::Builder::new().name("page".into()).spawn({
        let (core, id) = (core.clone(), id.clone());
        move || {
            sync::turns(
                &core,
                TurnsArgs {
                    thread_id: Some(id),
                    thread_ids: Vec::new(),
                    before: None,
                    limit_bytes: Some(usize::MAX),
                    limit_rows: None,
                    full: false,
                },
            )
        }
    })?;
    resume.send(())?;
    let page = page.join().expect("the page thread")?;
    fold.join().expect("the fold thread")?;
    let mut ranges: Vec<(i64, i64)> = page["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some((
                entry["row"]["seq"].as_i64()?,
                entry["row"]["through"].as_i64()?,
            ))
        })
        .collect();
    ranges.reverse();
    assert!(ranges.len() > 16, "{} rows", ranges.len());
    assert!(!overlaps(&ranges), "{ranges:?}");
    assert_eq!(turn_keys(&page), held(&core, &id)?[..ranges.len()]);
    core.state.agent.shutdown();
    Ok(())
}

/// A fold written in several holds of the store lock is read whole or not
/// at all: a sync that arrives between two holds waits for the last one.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_read_waits_for_a_fold_written_in_several_holds() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Folded in several holds")?;
    for index in 0..40 {
        write(
            &core,
            &id,
            &format!("u{index}"),
            "user",
            json!({"text": format!("prompt {index}")}),
        )?;
    }
    let after = caught_up(&core, after)?;
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let folding = turn_rows::FOLDING.lock();
    core.state
        .store
        .lock()
        .conn
        .execute("UPDATE items SET seq=seq+1000000 WHERE thread_id=?1", [&id])?;
    let (changes, at) = turn_rows::pending(&core, &id)?.context("the moved items refold")?;
    let mut holds = changes.chunks(16).peekable();
    ensure!(holds.len() > 2, "the refold takes several holds");
    turn_rows::hold(&core, &id, holds.next().unwrap_or_default(), true, None)?;
    let reading = {
        let core = core.clone();
        let args = TailArgs {
            generation,
            after: after.0,
            want: vec![id.clone()],
            limit_bytes: None,
        };
        std::thread::spawn(move || sync::tail_folded(&core, args))
    };
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(!reading.is_finished(), "a sync read waits for the fold");
    while let Some(chunk) = holds.next() {
        let last = holds.peek().is_none();
        turn_rows::hold(&core, &id, chunk, false, last.then_some(at))?;
    }
    drop(folding);
    let reply = reading
        .join()
        .map_err(|_| anyhow::anyhow!("the sync read panicked"))??;
    let prefix = format!("[\"{id}\",");
    let mut kept: Vec<i64> = reply["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["tbl"] == "turns"
                && entry["key"]
                    .as_str()
                    .is_some_and(|key| key.starts_with(&prefix))
                && !entry["row"].is_null()
        })
        .map(|entry| entry["row"]["seq"].as_i64().unwrap_or_default())
        .collect();
    kept.sort_unstable_by(|a, b| b.cmp(a));
    let whole: Vec<i64> = held(&core, &id)?.into_iter().map(|(_, seq)| seq).collect();
    assert_eq!(
        kept, whole,
        "the reply holds the one fold the thread has now"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A fold a crash cut short between two holds leaves its thread with rows
/// of two folds and no position; a sync that wants the thread folds it
/// before it answers.
#[tokio::test]
async fn a_sync_folds_a_wanted_thread_a_write_left_cut_short() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Cut short between holds")?;
    for index in 0..40 {
        write(
            &core,
            &id,
            &format!("u{index}"),
            "user",
            json!({"text": format!("prompt {index}")}),
        )?;
    }
    let after = caught_up(&core, after)?;
    let generation = log::generation(&core.state.reader.lock().conn)?;
    {
        let _folding = turn_rows::FOLDING.lock();
        core.state
            .store
            .lock()
            .conn
            .execute("UPDATE items SET seq=seq+1000000 WHERE thread_id=?1", [&id])?;
        let (changes, _) = turn_rows::pending(&core, &id)?.context("the moved items refold")?;
        ensure!(changes.len() > 16, "the refold takes several holds");
        turn_rows::hold(&core, &id, &changes[..16], true, None)?;
    }
    let reply = sync::tail_folded(
        &core,
        TailArgs {
            generation,
            after: after.0,
            want: vec![id.clone()],
            limit_bytes: None,
        },
    )?;
    let prefix = format!("[\"{id}\",");
    let mut kept: Vec<i64> = reply["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["tbl"] == "turns"
                && entry["key"]
                    .as_str()
                    .is_some_and(|key| key.starts_with(&prefix))
                && !entry["row"].is_null()
        })
        .map(|entry| entry["row"]["seq"].as_i64().unwrap_or_default())
        .collect();
    kept.sort_unstable_by(|a, b| b.cmp(a));
    let whole: Vec<i64> = held(&core, &id)?.into_iter().map(|(_, seq)| seq).collect();
    assert_eq!(kept, whole, "the reply holds one whole fold");
    assert!(whole.iter().all(|seq| *seq > 1_000_000), "{whole:?}");
    core.state.agent.shutdown();
    Ok(())
}

/// A linked hub's announcer (`Announcer::peer`) moves on this host's own
/// rows, the threads' among them, and never on a copy of another host's.
#[tokio::test]
async fn a_peer_announcer_moves_on_this_hosts_rows_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core, "Mine")?;
    let mut announcer = Announcer::peer();
    let mut due = |repeat| announcer.due(&core.state.reader.lock().conn, repeat);
    due(false)?.expect("the first look announces");
    assert_eq!(due(false)?, None);

    let mut other = core.state.store.lock().thread(&id)?;
    other.id = "copy-of-another-hosts-thread".into();
    other.host = "another-host".into();
    core.state.store.lock().replica_put_thread(&other)?;
    assert_eq!(due(false)?, None, "a replica's row is not this host's");

    core.state
        .store
        .lock()
        .patch(json!({"id": id, "draft": "a hub follows every field of a thread row"}))?;
    due(false)?.expect("a thread row of this host changed");
    core.state.agent.shutdown();
    Ok(())
}

/// What a hub that tails this host reads: a boot page of its threads, then
/// only what changed after the cursor, with a thread that left marked gone
/// and a cursor of another store refused.
#[tokio::test]
async fn a_replica_read_boots_then_tails_from_its_cursor() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (a, b) = (thread(&core, "A")?, thread(&core, "B")?);
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let threads = |reply: &Value| -> Vec<String> {
        reply["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["tbl"] == "thread")
            .filter_map(|entry| entry["key"].as_str().map(str::to_owned))
            .collect()
    };
    let boot = read(json!({"boot": ""}))?;
    let mut listed = threads(&boot);
    listed.sort();
    let mut both = vec![a.clone(), b.clone()];
    both.sort();
    assert_eq!(listed, both);
    assert!(boot["next"].is_null(), "two threads fit one page");
    assert_eq!(boot["requests"], true);
    let (generation, through) = (boot["generation"].clone(), boot["through"].clone());
    let row = &boot["entries"][0]["row"];
    assert!(row["thread"].is_object() && row["items"] == true);
    assert_eq!(boot["emptyUnnamed"], true, "empty queues have no entries");

    let quiet = read(json!({"generation": generation, "after": through}))?;
    assert_eq!(threads(&quiet), Vec::<String>::new(), "nothing changed");
    assert_eq!(quiet["more"], false);

    core.state
        .store
        .lock()
        .patch(json!({"id": a, "title": "Renamed"}))?;
    // Purged: its row is gone, as `crate::purge` leaves it.
    crate::records::delete_thread_rows(&core.state.store.lock().conn, &b)?;
    let changed = read(json!({"generation": generation, "after": quiet["through"]}))?;
    let mut changed_keys = threads(&changed);
    changed_keys.sort();
    assert_eq!(changed_keys, both);
    for entry in changed["entries"].as_array().into_iter().flatten() {
        if entry["tbl"] != "thread" {
            continue;
        }
        match entry["key"].as_str() {
            Some(id) if id == a => assert_eq!(entry["row"]["thread"]["title"], "Renamed"),
            _ => assert_eq!(entry["row"]["gone"], true),
        }
    }

    let other = read(json!({"generation": "another store", "after": 0}))?;
    assert_eq!(other["rebase"], true);
    core.state.agent.shutdown();
    Ok(())
}

/// A reply cut short by its bytes moves the cursor past every thread it
/// sent and stops before the first it left out, whatever order their ids
/// sort in, so paging always ends; and a reply that holds every queue
/// holds the queue of a thread whose row it cut.
#[tokio::test]
async fn a_replica_read_cut_by_its_bytes_always_moves_on() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let long = "a title long enough that one thread fills a page ".repeat(30);
    // Made in the order their ids sort backwards: the first change has the last id.
    let mut made = Vec::new();
    let (last, middle, first) = (
        "f0000000-0000-4000-8000-000000000000",
        "80000000-0000-4000-8000-000000000000",
        "00000000-0000-4000-8000-000000000000",
    );
    for id in [last, middle, first] {
        core.state.store.lock().create(
            id,
            &long,
            crate::model::Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        made.push(id.to_owned());
    }
    core.state
        .store
        .lock()
        .enqueue(last, "waiting".into(), Vec::new(), Vec::new())?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let (mut after, mut seen, mut pages) = (0, Vec::new(), 0);
    let mut queued_in_first = false;
    loop {
        let reply = read(json!({
            "generation": generation,
            "after": after,
            "full": pages == 0,
            "limitBytes": 1024,
        }))?;
        pages += 1;
        ensure!(pages < 10, "paging did not end");
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread" {
                seen.push(entry["key"].as_str().unwrap_or_default().to_owned());
            }
            if pages == 1 && entry["tbl"] == "queue" && entry["key"] == last {
                queued_in_first = true;
            }
        }
        let through = reply["through"].as_i64().context("a cursor")?;
        if reply["more"] != true {
            break;
        }
        ensure!(through > after, "a page that says more moved the cursor");
        after = through;
    }
    assert!(pages >= 3, "one thread a page: {pages}");
    for id in &made {
        assert!(seen.contains(id), "{id} never came");
    }
    assert!(
        queued_in_first,
        "a whole page names every queue, cut rows or not"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Every thread a queue entry names comes with its row in the same reply,
/// however the reply is cut: a hub writes no queue of a thread it has no
/// row of.
#[tokio::test]
async fn a_replica_read_sends_the_rows_its_queues_need() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let long = "a title long enough that one thread fills a page ".repeat(30);
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let after = log::head(&core.state.reader.lock().conn)?.0;
    let queued = thread(&core, "Queued")?;
    core.state
        .store
        .lock()
        .enqueue(&queued, "waiting".into(), Vec::new(), Vec::new())?;
    for _ in 0..3 {
        let other = thread(&core, "Other")?;
        core.state
            .store
            .lock()
            .patch(json!({"id": other, "title": long}))?;
    }
    core.state
        .store
        .lock()
        .patch(json!({"id": queued, "title": long}))?;
    let reply = read(json!({"generation": generation, "after": after, "limitBytes": 1024}))?;
    assert_eq!(reply["more"], true, "the reply was cut");
    let entries = reply["entries"].as_array().context("entries")?;
    for entry in entries.iter().filter(|entry| entry["tbl"] == "queue") {
        assert!(
            entries
                .iter()
                .any(|row| row["tbl"] == "thread" && row["key"] == entry["key"]),
            "a queue came without its thread's row: {entry}"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_thread_visible_through_a_row_change_alone_carries_its_open_items() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core, "Withheld")?;
    {
        let mut store = core.state.store.lock();
        store.set_flag(&id, "private", true)?;
        store.conn.execute(
            "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,'q1',json_object('id','q1','threadId',?1,'kind','question','text','Choose','state','pending','seq',1),1)",
            [&id],
        )?;
        store
            .conn
            .execute("DELETE FROM log WHERE tbl='items' AND thread_id=?1", [&id])?;
        store
            .conn
            .execute("DELETE FROM log_items_latest WHERE thread_id=?1", [&id])?;
    }
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let head = log::head(&core.state.reader.lock().conn)?;
    core.state.store.lock().set_flag(&id, "private", false)?;
    let reply = read(json!({
        "generation": generation,
        "after": head.0,
        "full": true,
    }))?;
    let entries = reply["entries"].as_array().context("entries")?;
    let thread_entry = entries
        .iter()
        .find(|entry| entry["tbl"] == "thread" && entry["key"].as_str() == Some(&id))
        .context("the thread must appear")?;
    let open_items = thread_entry["row"]["openItems"]
        .as_array()
        .context("openItems")?;
    assert!(
        open_items.iter().any(|item| item["id"] == "q1"),
        "the open question must be attached: {open_items:?}"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_replica_reply_delivers_every_refresh_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let ids: Vec<String> = (0..50)
        .map(|_| thread(&core, "Filler"))
        .collect::<Result<_>>()?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let head = log::head(&core.state.reader.lock().conn)?;
    let reply = read(json!({
        "generation": generation,
        "after": head.0,
        "full": true,
        "refresh": ids,
        "limitBytes": 1024,
    }))?;
    let entries = reply["entries"].as_array().context("entries")?;
    let delivered: std::collections::HashSet<String> = entries
        .iter()
        .filter_map(|e| {
            if e["tbl"] == "thread" {
                e["key"].as_str().map(str::to_owned)
            } else {
                None
            }
        })
        .collect();
    for id in &ids {
        assert!(
            delivered.contains(id.as_str()),
            "every refresh id must be delivered: {id} missing"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// With `pagedExtra`, refresh rows that exceed `limitBytes` are deferred
/// into `extraRemaining`; without it, every refresh row is delivered
/// regardless of size (old behavior preserved for rolling upgrades).
#[tokio::test]
async fn paged_extra_bounds_refresh_rows_and_returns_remaining() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let long = "a title long enough that one thread fills a page ".repeat(30);
    let ids: Vec<String> = (0..10)
        .map(|_| thread(&core, &long))
        .collect::<Result<_>>()?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let head = log::head(&core.state.reader.lock().conn)?;
    // A tail read whose change-list is empty: nothing changed after `head`,
    // but `refresh` names the threads the hub asks for again.
    let reply = read(json!({
        "generation": generation,
        "after": head.0,
        "refresh": &ids,
        "limitBytes": 1024,
        "pagedExtra": true,
    }))?;
    let entries = reply["entries"].as_array().context("entries")?;
    let delivered: std::collections::HashSet<String> = entries
        .iter()
        .filter_map(|e| (e["tbl"] == "thread").then(|| e["key"].as_str().map(str::to_owned))?)
        .collect();
    let remaining: Vec<String> = reply["extraRemaining"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !remaining.is_empty(),
        "with a small limit and many long-titled threads, some must be deferred"
    );
    for id in &remaining {
        assert!(
            !delivered.contains(id),
            "a remaining id must not be in the delivered set"
        );
    }
    let combined: std::collections::HashSet<String> = delivered
        .union(&remaining.iter().cloned().collect())
        .cloned()
        .collect();
    for id in &ids {
        assert!(
            combined.contains(id.as_str()),
            "every refresh id must be delivered or remaining: {id} missing"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn without_paged_extra_all_refresh_ids_are_delivered_in_one_reply() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let long = "a title long enough that one thread fills a page ".repeat(30);
    let ids: Vec<String> = (0..10)
        .map(|_| thread(&core, &long))
        .collect::<Result<_>>()?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let head = log::head(&core.state.reader.lock().conn)?;
    let reply = read(json!({
        "generation": generation,
        "after": head.0,
        "refresh": &ids,
        "limitBytes": 1024,
    }))?;
    assert!(
        reply["extraRemaining"].is_null(),
        "without pagedExtra the reply must not contain extraRemaining"
    );
    let entries = reply["entries"].as_array().context("entries")?;
    let delivered: std::collections::HashSet<String> = entries
        .iter()
        .filter_map(|e| (e["tbl"] == "thread").then(|| e["key"].as_str().map(str::to_owned))?)
        .collect();
    for id in &ids {
        assert!(
            delivered.contains(id.as_str()),
            "every refresh id must be delivered without pagedExtra: {id} missing"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Every incremental `sync::replica` reply on a bulk batch of changed threads
/// counts its per-thread `queue` and `inbox` entries, `requests`, and JSON
/// envelope toward `limitBytes` so the serialized wire payload stays within
/// `limitBytes` (and strictly under 64 KiB for `TAIL_PAGE = 60 KiB`).
#[tokio::test]
async fn replica_incremental_bulk_batch_stays_within_byte_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let start = log::head(&core.state.reader.lock().conn)?.0;
    let mut made = Vec::new();
    for n in 0..120 {
        made.push(thread(&core, &format!("Bulk worker {n}"))?);
    }
    // Mix in a queued message, a pending inbox item, and a warp so small
    // tables and per-thread queues/inboxes are exercised alongside bulk rows.
    core.state
        .store
        .lock()
        .enqueue(&made[0], "queued payload".into(), Vec::new(), Vec::new())?;
    core.state.store.lock().create_warp("Bulk Warp")?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let limit = 60 * 1024;
    let (mut after, mut pages, mut max_bytes) = (start, 0usize, 0usize);
    let mut delivered = std::collections::HashSet::new();
    loop {
        let reply = read(json!({
            "generation": generation,
            "after": after,
            "limitBytes": limit,
            "pagedExtra": true,
        }))?;
        pages += 1;
        ensure!(pages <= 20, "bulk incremental paging did not finish");
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        max_bytes = max_bytes.max(wire_bytes);
        assert!(
            wire_bytes <= limit,
            "incremental page {pages} serialized to {wire_bytes} B > {limit} B"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread"
                && let Some(id) = entry["key"].as_str()
            {
                delivered.insert(id.to_owned());
            }
        }
        let through = reply["through"].as_i64().context("through")?;
        if reply["more"] != true {
            break;
        }
        assert!(through > after, "cursor must advance when more=true");
        after = through;
    }
    assert!(
        pages >= 2,
        "120 threads must span multiple 60 KiB pages (got {pages}, max {max_bytes} B)"
    );
    for id in &made {
        assert!(
            delivered.contains(id.as_str()),
            "thread {id} missing from bulk incremental pages"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Every boot `sync::replica` reply on a bulk batch stays within `limitBytes`,
/// including deferring `requests`/`warps`/`needs` to a final boot page when
/// appending them to the last thread page would exceed the limit.
#[tokio::test]
async fn replica_boot_bulk_batch_stays_within_byte_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut made = Vec::new();
    for n in 0..120 {
        made.push(thread(&core, &format!("Boot worker {n}"))?);
    }
    for n in 0..8 {
        core.state.store.lock().create_warp(&format!("Warp {n}"))?;
    }
    core.state
        .store
        .lock()
        .enqueue(&made[10], "boot queued".into(), Vec::new(), Vec::new())?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    for limit in [60 * 1024usize, 4096usize] {
        let (mut next, mut through, mut generation) = (String::new(), None::<i64>, String::new());
        let mut pages = 0usize;
        let mut delivered = std::collections::HashSet::new();
        loop {
            let reply = read(json!({
                "boot": next,
                "through": through,
                "generation": generation,
                "limitBytes": limit,
            }))?;
            pages += 1;
            ensure!(pages <= 150, "boot paging did not finish for limit={limit}");
            let wire_bytes = serde_json::to_vec(&reply)?.len();
            assert!(
                wire_bytes <= limit,
                "boot page {pages} (limit={limit}) serialized to {wire_bytes} B > {limit} B"
            );
            through = reply["through"].as_i64();
            generation = reply["generation"].as_str().unwrap_or_default().to_owned();
            for entry in reply["entries"].as_array().into_iter().flatten() {
                if entry["tbl"] == "thread"
                    && let Some(id) = entry["key"].as_str()
                {
                    delivered.insert(id.to_owned());
                }
            }
            if reply["next"].is_null() {
                assert_eq!(reply["requests"], true);
                assert_eq!(reply["warps"], true);
                assert_eq!(reply["needs"], true);
                break;
            }
            next = reply["next"].as_str().context("next")?.to_owned();
        }
        assert!(pages >= 2, "expected multiple boot pages for limit={limit}");
        for id in &made {
            assert!(
                delivered.contains(id.as_str()),
                "thread {id} missing from boot pages (limit={limit})"
            );
        }
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Paged `refresh` (`pagedExtra: true`) counts per-thread `queue`, `inbox`,
/// `requests`, and `extraRemaining` itself toward `limitBytes` so every
/// continuation reply stays within `limitBytes`.
#[tokio::test]
async fn replica_paged_extra_bulk_batch_stays_within_byte_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let ids: Vec<String> = (0..120)
        .map(|n| thread(&core, &format!("Refresh worker {n}")))
        .collect::<Result<_>>()?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let head = log::head(&core.state.reader.lock().conn)?.0;
    let limit = 16 * 1024;
    let mut remaining = ids.clone();
    let mut delivered = std::collections::HashSet::new();
    let mut pages = 0usize;
    while !remaining.is_empty() {
        let reply = read(json!({
            "generation": generation,
            "after": head,
            "refresh": &remaining,
            "limitBytes": limit,
            "pagedExtra": true,
        }))?;
        pages += 1;
        ensure!(pages <= 40, "pagedExtra paging did not finish");
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        assert!(
            wire_bytes <= limit,
            "pagedExtra page {pages} serialized to {wire_bytes} B > {limit} B"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread"
                && let Some(id) = entry["key"].as_str()
            {
                delivered.insert(id.to_owned());
            }
        }
        let next_remaining: Vec<String> = reply["extraRemaining"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            next_remaining.len() < remaining.len(),
            "extraRemaining must strictly shrink every page"
        );
        remaining = next_remaining;
    }
    assert!(pages >= 4, "expected multiple pagedExtra pages");
    for id in &ids {
        assert!(
            delivered.contains(id.as_str()),
            "refresh thread {id} missing"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// A single thread larger than `limitBytes` is still emitted in both boot and
/// incremental modes so paging can never stall on an oversized thread.
#[tokio::test]
async fn replica_single_oversized_thread_always_makes_progress() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let start = log::head(&core.state.reader.lock().conn)?.0;
    let huge = "oversized title payload ".repeat(120);
    let a = thread(&core, &huge)?;
    let b = thread(&core, &huge)?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    // Incremental: 1 thread per page, advancing cursor each time.
    let (mut after, mut seen, mut inc_pages) = (start, std::collections::HashSet::new(), 0);
    loop {
        let reply = read(json!({
            "generation": generation,
            "after": after,
            "limitBytes": 1024,
        }))?;
        inc_pages += 1;
        ensure!(inc_pages <= 5, "incremental oversized paging stalled");
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread"
                && let Some(id) = entry["key"].as_str()
            {
                seen.insert(id.to_owned());
            }
        }
        let through = reply["through"].as_i64().context("through")?;
        if reply["more"] != true {
            break;
        }
        assert!(through > after);
        after = through;
    }
    assert!(seen.contains(&a) && seen.contains(&b));
    assert_eq!(inc_pages, 2);

    // Boot: 1 thread per page, then final page if needed, never stalling.
    let (mut next, mut through, mut boot_seen, mut boot_pages) = (
        String::new(),
        None::<i64>,
        std::collections::HashSet::new(),
        0,
    );
    loop {
        let reply = read(json!({
            "boot": next,
            "through": through,
            "generation": generation,
            "limitBytes": 1024,
        }))?;
        boot_pages += 1;
        ensure!(boot_pages <= 5, "boot oversized paging stalled");
        through = reply["through"].as_i64();
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread"
                && let Some(id) = entry["key"].as_str()
            {
                boot_seen.insert(id.to_owned());
            }
        }
        if reply["next"].is_null() {
            break;
        }
        next = reply["next"].as_str().context("next")?.to_owned();
    }
    assert!(boot_seen.contains(&a) && boot_seen.contains(&b));
    assert!(boot_pages >= 2);
    core.state.agent.shutdown();
    Ok(())
}

/// Queue-only updates (no thread or item changes) still honor `limitBytes`
/// because committed small-table touches advance the cursor and count toward
/// the byte budget.
#[tokio::test]
async fn replica_queue_only_updates_respect_byte_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut ids = Vec::new();
    for n in 0..60 {
        ids.push(thread(&core, &format!("Queue worker {n}"))?);
    }
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let start = log::head(&core.state.reader.lock().conn)?.0;
    for (n, id) in ids.iter().enumerate() {
        core.state.store.lock().enqueue(
            id,
            format!("queued message {n} {}", "payload ".repeat(20)),
            Vec::new(),
            Vec::new(),
        )?;
    }
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let limit = 8192;
    let (mut after, mut pages) = (start, 0usize);
    let mut delivered_queues = std::collections::HashSet::new();
    let mut delivered_threads = std::collections::HashSet::new();
    loop {
        let reply = read(json!({
            "generation": generation,
            "after": after,
            "limitBytes": limit,
            "pagedExtra": true,
        }))?;
        pages += 1;
        ensure!(pages <= 40, "queue-only paging did not finish");
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        assert!(
            wire_bytes <= limit,
            "queue-only page {pages} serialized to {wire_bytes} B > {limit} B"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            match entry["tbl"].as_str() {
                Some("queue") => {
                    if let Some(id) = entry["key"].as_str() {
                        delivered_queues.insert(id.to_owned());
                    }
                }
                Some("thread") => {
                    if let Some(id) = entry["key"].as_str() {
                        delivered_threads.insert(id.to_owned());
                    }
                }
                _ => {}
            }
        }
        let through = reply["through"].as_i64().context("through")?;
        if reply["more"] != true {
            break;
        }
        assert!(through > after, "queue-only cut must advance cursor");
        after = through;
    }
    assert!(pages >= 4, "expected multiple pages (got {pages})");
    for id in &ids {
        assert!(delivered_queues.contains(id), "queue missing for {id}");
        assert!(
            delivered_threads.contains(id),
            "named thread row missing for queued {id}"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Inbox-only updates and small-table updates logged *before* the first thread
/// change both respect `limitBytes` and advance the cursor monotonically.
#[tokio::test]
async fn replica_inbox_only_and_leading_small_touches_respect_byte_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let title_pad = "x".repeat(600);
    let mut ids = Vec::new();
    for n in 0..60 {
        ids.push(thread(&core, &format!("Inbox {n} {title_pad}"))?);
    }
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let limit = 8192;

    // Shape 1: inbox-only changes with zero thread/item changes.
    let start_a = log::head(&core.state.reader.lock().conn)?.0;
    {
        let store = core.state.store.lock();
        for (n, id) in ids.iter().enumerate() {
            store.conn.execute(
                "INSERT INTO peer_inbox(recipient,body) VALUES(?1,json_object('id',?2,'kind','message','from',?1,'text','ping'))",
                rusqlite::params![id, format!("inbox-a-{n}")],
            )?;
        }
    }
    let (mut after, mut pages, mut seen_inboxes) =
        (start_a, 0usize, std::collections::HashSet::new());
    loop {
        let reply = read(json!({
            "generation": generation,
            "after": after,
            "limitBytes": limit,
            "pagedExtra": true,
        }))?;
        pages += 1;
        ensure!(pages <= 40, "inbox-only paging did not finish");
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        assert!(
            wire_bytes <= limit,
            "inbox-only page {pages} serialized to {wire_bytes} B > {limit} B"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "inbox"
                && let Some(id) = entry["key"].as_str()
            {
                seen_inboxes.insert(id.to_owned());
            }
        }
        let through = reply["through"].as_i64().context("through")?;
        if reply["more"] != true {
            break;
        }
        assert!(through > after);
        after = through;
    }
    assert!(pages >= 4);
    for id in &ids {
        assert!(seen_inboxes.contains(id), "inbox missing for {id}");
    }

    // Shape 2: inbox updates logged *before* a thread change.
    let start_b = log::head(&core.state.reader.lock().conn)?.0;
    {
        let store = core.state.store.lock();
        for (n, id) in ids.iter().enumerate() {
            store.conn.execute(
                "INSERT INTO peer_inbox(recipient,body) VALUES(?1,json_object('id',?2,'kind','message','from',?1,'text','pong'))",
                rusqlite::params![id, format!("inbox-b-{n}")],
            )?;
        }
    }
    core.state
        .store
        .lock()
        .patch(json!({"id": ids[0], "title": format!("Updated {title_pad}")}))?;
    let (mut after, mut pages, mut seen_inboxes, mut saw_updated) =
        (start_b, 0usize, std::collections::HashSet::new(), false);
    loop {
        let reply = read(json!({
            "generation": generation,
            "after": after,
            "limitBytes": limit,
            "pagedExtra": true,
        }))?;
        pages += 1;
        ensure!(pages <= 40, "leading-inbox paging did not finish");
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        assert!(
            wire_bytes <= limit,
            "leading-inbox page {pages} serialized to {wire_bytes} B > {limit} B"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "inbox"
                && let Some(id) = entry["key"].as_str()
            {
                seen_inboxes.insert(id.to_owned());
            }
            if entry["tbl"] == "thread"
                && entry["key"].as_str() == Some(ids[0].as_str())
                && entry["row"]["thread"]["title"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("Updated "))
            {
                saw_updated = true;
            }
        }
        let through = reply["through"].as_i64().context("through")?;
        if reply["more"] != true {
            break;
        }
        assert!(through > after);
        after = through;
    }
    assert!(pages >= 4);
    assert!(saw_updated, "trailing thread change must be delivered");
    for id in &ids {
        assert!(seen_inboxes.contains(id), "leading inbox missing for {id}");
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Booting 1,100 threads whose repository URLs alone exceed 64 KiB (~190 KiB):
/// - With `pagedBootTail: true` (new hub), every thread page AND every boot
///   tail continuation page stays `<= limitBytes` (`<= 60 KiB`), emitting
///   `requests/warps/needs: true` only on the final page.
/// - Without `pagedBootTail` (old hub ↔ new owner mixed version), no
///   `bootTailPartial`/`bootTailNext` fields are emitted and boot completes
///   with the full thread/warp/repo set and no duplicates.
#[tokio::test]
async fn replica_paged_boot_tail_bounds_large_repo_urls_and_preserves_legacy_shape() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let long_url = "https://github.com/acme/very-long-repository-name-for-bounded-boot-tail-paging-test-1234567890";
    let mut made = Vec::with_capacity(1100);
    {
        let mut store = core.state.store.lock();
        let ws = crate::model::Workspace {
            cwd: "/work".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        for n in 0..1100 {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            store.create(&id, &format!("Repo worker {n}"), ws.clone())?;
            made.push(id);
        }
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', ?1))",
            [long_url],
        )?;
        for n in 0..6 {
            store.create_warp(&format!("Boot Warp {n}"))?;
        }
    }
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };

    // 1. New hub (`pagedBootTail: true`): every single page <= 60 KiB.
    let limit = 60 * 1024;
    let (mut next, mut boot_tail, mut through, mut generation) =
        (String::new(), None::<String>, None::<i64>, String::new());
    let mut pages = 0usize;
    let mut partial_tail_pages = 0usize;
    let mut threads = Vec::new();
    let mut repos = Vec::new();
    let mut warps = Vec::new();
    loop {
        let mut req = json!({
            "boot": next,
            "through": through,
            "generation": generation,
            "limitBytes": limit,
            "pagedBootTail": true,
        });
        if let Some(ref cursor) = boot_tail {
            req["bootTail"] = json!(cursor);
        }
        let reply = read(req)?;
        pages += 1;
        ensure!(pages <= 100, "paged boot did not terminate");
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        assert!(
            wire_bytes <= limit,
            "paged boot page {pages} serialized to {wire_bytes} B > {limit} B"
        );
        through = reply["through"].as_i64();
        generation = reply["generation"].as_str().unwrap_or_default().to_owned();
        for entry in reply["entries"].as_array().into_iter().flatten() {
            match entry["tbl"].as_str() {
                Some("thread") => threads.push(entry["key"].as_str().context("tid")?.to_owned()),
                Some("repo") => repos.push(entry["key"].as_str().context("rid")?.to_owned()),
                Some("warp") => warps.push(entry["key"].as_str().context("wid")?.to_owned()),
                _ => {}
            }
        }
        if reply["bootTailPartial"] == true {
            partial_tail_pages += 1;
            assert_eq!(reply["requests"], false);
            assert_eq!(reply["warps"], false);
            assert_eq!(reply["needs"], false);
            assert!(reply["next"].is_null());
            boot_tail = Some(
                reply["bootTailNext"]
                    .as_str()
                    .context("bootTailNext")?
                    .to_owned(),
            );
            continue;
        }
        assert!(reply["bootTailNext"].is_null());
        if let Some(last) = reply["next"].as_str() {
            assert_eq!(reply["requests"], false);
            assert_eq!(reply["warps"], false);
            assert_eq!(reply["needs"], false);
            next = last.to_owned();
            continue;
        }
        assert_eq!(reply["requests"], true);
        assert_eq!(reply["warps"], true);
        assert_eq!(reply["needs"], true);
        break;
    }
    assert!(
        partial_tail_pages >= 2,
        "1,100 long repo URLs must paginate across multiple boot tail pages (got {partial_tail_pages})"
    );
    assert_eq!(threads.len(), 1100);
    assert_eq!(
        threads
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        1100
    );
    assert_eq!(repos.len(), 1100);
    assert_eq!(
        repos.iter().collect::<std::collections::HashSet<_>>().len(),
        1100
    );
    assert_eq!(warps.len(), 6);
    assert_eq!(
        warps.iter().collect::<std::collections::HashSet<_>>().len(),
        6
    );

    // 2. Old hub (omits `pagedBootTail`): legacy reply shape unchanged, full set delivered.
    let (mut next, mut through, mut generation) = (String::new(), None::<i64>, String::new());
    let mut legacy_pages = 0usize;
    let mut legacy_threads = Vec::new();
    let mut legacy_repos = Vec::new();
    let mut legacy_warps = Vec::new();
    loop {
        let reply = read(json!({
            "boot": next,
            "through": through,
            "generation": generation,
            "limitBytes": limit,
        }))?;
        legacy_pages += 1;
        ensure!(legacy_pages <= 100, "legacy boot did not terminate");
        assert!(
            reply.get("bootTailPartial").is_none(),
            "old hub must not receive bootTailPartial"
        );
        assert!(
            reply.get("bootTailNext").is_none(),
            "old hub must not receive bootTailNext"
        );
        through = reply["through"].as_i64();
        generation = reply["generation"].as_str().unwrap_or_default().to_owned();
        for entry in reply["entries"].as_array().into_iter().flatten() {
            match entry["tbl"].as_str() {
                Some("thread") => {
                    legacy_threads.push(entry["key"].as_str().context("tid")?.to_owned());
                }
                Some("repo") => {
                    legacy_repos.push(entry["key"].as_str().context("rid")?.to_owned());
                }
                Some("warp") => {
                    legacy_warps.push(entry["key"].as_str().context("wid")?.to_owned());
                }
                _ => {}
            }
        }
        if let Some(last) = reply["next"].as_str() {
            next = last.to_owned();
            continue;
        }
        assert_eq!(reply["requests"], true);
        assert_eq!(reply["warps"], true);
        assert_eq!(reply["needs"], true);
        break;
    }
    assert_eq!(legacy_threads.len(), 1100);
    assert_eq!(legacy_repos.len(), 1100);
    assert_eq!(legacy_warps.len(), 6);
    core.state.agent.shutdown();
    Ok(())
}

/// Regression: prefix-colliding need IDs (such as `call_123` vs `call_1234`
/// and `decision:Deploy` vs `decision:Deploy again`) that land across a
/// `pagedBootTail` page boundary must all be delivered with nothing skipped
/// or duplicated because enumeration and continuation filter share the exact
/// same cursor order.
#[tokio::test]
async fn replica_paged_boot_tail_prefix_colliding_need_ids_never_skip() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let tid = thread(&core, "Prefix needs")?;
    let pad = "detail ".repeat(350);
    let cases = [
        (format!("item:{tid}:call_123"), "Approve call_123"),
        (format!("item:{tid}:call_1234"), "Approve call_1234"),
        (format!("decision:{tid}:thread:{tid}:Deploy"), "Deploy"),
        (
            format!("decision:{tid}:thread:{tid}:Deploy again"),
            "Deploy again",
        ),
    ];
    {
        let store = core.state.store.lock();
        for (need_id, title) in &cases {
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": title,
                "url": format!("thread:{tid}"),
                "threadId": tid,
                "threadTitle": "Prefix needs",
                "since": "2026-12-09T00:00:00Z",
                "context": pad,
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tid, body.to_string()],
            )?;
        }
    }
    let read = |args: Value| -> Result<Value> {
        sync::replica(&core.state.reader.lock(), &serde_json::from_value(args)?)
    };
    let limit = 4096;
    let (mut next, mut boot_tail, mut through, mut generation) =
        (String::new(), None::<String>, None::<i64>, String::new());
    let mut pages = 0usize;
    let mut partial_pages = 0usize;
    let mut delivered = Vec::new();
    loop {
        let mut req = json!({
            "boot": next,
            "through": through,
            "generation": generation,
            "limitBytes": limit,
            "pagedBootTail": true,
        });
        if let Some(ref cursor) = boot_tail {
            req["bootTail"] = json!(cursor);
        }
        let reply = read(req)?;
        pages += 1;
        ensure!(pages <= 20, "prefix-colliding boot tail did not terminate");
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        assert!(
            wire_bytes <= limit,
            "page {pages} serialized to {wire_bytes} B > {limit} B"
        );
        through = reply["through"].as_i64();
        generation = reply["generation"].as_str().unwrap_or_default().to_owned();
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "need"
                && let Some(id) = entry["row"]["id"].as_str()
            {
                delivered.push(id.to_owned());
            }
        }
        if reply["bootTailPartial"] == true {
            partial_pages += 1;
            boot_tail = Some(
                reply["bootTailNext"]
                    .as_str()
                    .context("bootTailNext")?
                    .to_owned(),
            );
            continue;
        }
        if let Some(last) = reply["next"].as_str() {
            next = last.to_owned();
            continue;
        }
        break;
    }
    assert!(
        partial_pages >= 3,
        "expected needs to split across multiple tail pages (got {partial_pages})"
    );
    assert_eq!(delivered.len(), cases.len(), "delivered: {delivered:?}");
    let delivered_set: std::collections::HashSet<&str> =
        delivered.iter().map(String::as_str).collect();
    for (need_id, _) in &cases {
        assert!(
            delivered_set.contains(need_id.as_str()),
            "missing need {need_id} in {delivered:?}"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// RFC 4231 test case 2 for `hmac_sha256`, plus epoch-mismatch detection:
/// reopening the owner store on the same database mints a fresh `BootTailKey`
/// epoch, so any `bootTail` continuation cursor from the previous daemon
/// process returns `{"rebase": true}` instead of comparing across keys.
#[tokio::test]
async fn replica_boot_tail_rejects_mismatched_epoch_with_rebase() -> Result<()> {
    // RFC 4231 test case 2 ("Jefe" zero-padded to 32 bytes).
    let mut rfc_key = [0u8; 32];
    rfc_key[..4].copy_from_slice(b"Jefe");
    assert_eq!(
        hex::encode(sync::hmac_sha256(&rfc_key, b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );

    let open_locked = |root: &std::path::Path| -> Result<Core> {
        struct Silent;
        impl crate::app::Events for Silent {
            fn emit(&self, _: &str, _: Value) -> Result<()> {
                Ok(())
            }
        }
        let state = crate::app::State::new(
            crate::app::Install {
                root: root.to_path_buf(),
                resource_dir: root.to_path_buf(),
                system_config_dir: root.to_path_buf(),
                version: "test".into(),
            },
            crate::stop_all_tests::locked_store(root)?,
            crate::config::Config::default(),
            None,
        )?;
        Ok(Core::new(
            std::sync::Arc::new(state),
            std::sync::Arc::new(Silent),
            std::sync::Arc::new(crate::app::NoopPlatform),
        ))
    };

    let root = tempfile::tempdir()?;
    let core1 = open_locked(root.path())?;
    let tid = thread(&core1, "Epoch test")?;
    let pad = "detail ".repeat(350);
    {
        let store = core1.state.store.lock();
        for n in 0..4 {
            let need_id = format!("decision:{tid}:thread:{tid}:Card {n}");
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": format!("Card {n}"),
                "url": format!("thread:{tid}"),
                "threadId": tid,
                "threadTitle": "Epoch test",
                "since": "2026-12-09T00:00:00Z",
                "context": pad,
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tid, body.to_string()],
            )?;
        }
    }
    // Obtain a real non-empty epoch-prefixed bootTailNext cursor from `core1`.
    let mut next = String::new();
    let mut through = None::<i64>;
    let mut generation = String::new();
    let old_cursor = loop {
        let reply = sync::replica(
            &core1.state.reader.lock(),
            &serde_json::from_value(json!({
                "boot": next,
                "through": through,
                "generation": generation,
                "limitBytes": 4096,
                "pagedBootTail": true,
            }))?,
        )?;
        through = reply["through"].as_i64();
        generation = reply["generation"].as_str().unwrap_or_default().to_owned();
        if reply["bootTailPartial"] == true {
            let cursor = reply["bootTailNext"]
                .as_str()
                .context("bootTailNext")?
                .to_owned();
            if !cursor.is_empty() {
                break cursor;
            }
            // Empty cursor on last thread page: fetch first tail page from core1.
            let first_tail = sync::replica(
                &core1.state.reader.lock(),
                &serde_json::from_value(json!({
                    "boot": "",
                    "through": through,
                    "generation": generation,
                    "limitBytes": 4096,
                    "pagedBootTail": true,
                    "bootTail": "",
                }))?,
            )?;
            assert_eq!(first_tail["bootTailPartial"], true);
            break first_tail["bootTailNext"]
                .as_str()
                .context("first tail bootTailNext")?
                .to_owned();
        }
        next = reply["next"].as_str().context("next")?.to_owned();
    };

    // Reopen a fresh daemon `core2` on the exact same SQLite store (same
    // generation and through, fresh per-process `BootTailKey` epoch).
    let core2 = crate::stop_all_tests::reopen_with(core1, || open_locked(root.path())).await?;
    let stale_reply = sync::replica(
        &core2.state.reader.lock(),
        &serde_json::from_value(json!({
            "boot": "",
            "through": through,
            "generation": &generation,
            "limitBytes": 4096,
            "pagedBootTail": true,
            "bootTail": old_cursor,
        }))?,
    )?;
    assert_eq!(
        stale_reply["rebase"], true,
        "bootTail cursor from a previous daemon epoch must trigger rebase: {stale_reply}"
    );
    let malformed_reply = sync::replica(
        &core2.state.reader.lock(),
        &serde_json::from_value(json!({
            "boot": "",
            "through": through,
            "generation": &generation,
            "limitBytes": 4096,
            "pagedBootTail": true,
            "bootTail": "missing-epoch-delimiter",
        }))?,
    )?;
    assert_eq!(malformed_reply["rebase"], true);
    core2.state.agent.shutdown();
    Ok(())
}

/// With `pagedFlagged: true`, flagged threads on a `full: true` reconnect are
/// cursor-paged via `flaggedNext` within `limitBytes` without rebasing or
/// listing every UUID in `extraRemaining`. For existing `pagedExtra: true`
/// hubs without `pagedFlagged`, `extraRemaining` metadata deduction is capped
/// at `limitBytes / 2` so throughput never collapses to 1 thread per reply.
/// Legacy hubs (`pagedExtra: false`) keep their unpaged path.
#[tokio::test]
async fn replica_paged_flagged_and_legacy_extra_cap() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let flags: std::collections::BTreeSet<String> = ["private".to_owned()].into();
    let workspace = crate::model::Workspace {
        cwd: "/work".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let template_body: String = {
        let mut store = core.state.store.lock();
        let id = "00000000-0000-4000-8000-000000000000";
        store.create_in_with_flags(id, "Flagged 0", workspace, None, flags)?;
        store
            .conn
            .query_row("SELECT body FROM threads WHERE id=?1", [id], |row| {
                row.get(0)
            })?
    };
    {
        let store = core.state.store.lock();
        let tx = store.conn.unchecked_transaction()?;
        let mut stmt = tx.prepare_cached(
            "INSERT INTO threads(id, body) VALUES(?1, json_set(?2, '$.id', ?1, '$.title', ?3))",
        )?;
        for n in 1..1_600usize {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            stmt.execute(rusqlite::params![
                &id,
                &template_body,
                format!("Flagged {n}")
            ])?;
        }
        drop(stmt);
        tx.commit()?;
    }
    let reader = core.state.reader.lock();
    let generation = log::generation(&reader.conn)?;
    let head = log::head(&reader.conn)?;
    let limit = 60 * 1024;

    // 1. New hub (`pagedFlagged: true`): zero rebase, every reply <= limit, all 1,600 delivered.
    let mut delivered = std::collections::HashSet::with_capacity(1_600);
    let mut flagged_after: Option<String> = None;
    let mut pages = 0usize;
    loop {
        let mut args = json!({
            "generation": &generation,
            "after": head.0,
            "full": flagged_after.is_none(),
            "limitBytes": limit,
            "pagedExtra": true,
            "pagedFlagged": true,
        });
        if let Some(ref cursor) = flagged_after {
            args["flaggedAfter"] = json!(cursor);
        }
        let reply = sync::replica(&reader, &serde_json::from_value(args)?)?;
        pages += 1;
        ensure!(pages < 100, "pagedFlagged took too many pages: {pages}");
        assert_ne!(reply["rebase"], true);
        assert!(reply["extraRemaining"].is_null());
        let wire = serde_json::to_vec(&reply)?.len();
        assert!(
            wire <= limit,
            "pagedFlagged page {pages} was {wire} B > {limit} B"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread"
                && let Some(id) = entry["key"].as_str()
            {
                delivered.insert(id.to_owned());
            }
        }
        match reply["flaggedNext"].as_str() {
            Some(next) => flagged_after = Some(next.to_owned()),
            None => break,
        }
    }
    assert_eq!(delivered.len(), 1_600);

    // 2. Existing hub (`pagedExtra: true, pagedFlagged: false`) on 1,600 flagged threads:
    //    never rebases, never collapses to 1 thread/reply (packs >= 25 threads/page).
    let old_hub_reply = sync::replica(
        &reader,
        &serde_json::from_value(json!({
            "generation": &generation,
            "after": head.0,
            "full": true,
            "limitBytes": limit,
            "pagedExtra": true,
        }))?,
    )?;
    assert_ne!(old_hub_reply["rebase"], true);
    let old_hub_threads = old_hub_reply["entries"]
        .as_array()
        .context("entries")?
        .iter()
        .filter(|e| e["tbl"] == "thread")
        .count();
    assert!(
        old_hub_threads >= 25,
        "existing pagedExtra hub must pack many threads per page even above 1,500 flagged IDs (got {old_hub_threads})"
    );

    // 3. Legacy hub (`pagedExtra: false`) keeps its unpaged path without rebasing.
    let legacy_reply = sync::replica(
        &reader,
        &serde_json::from_value(json!({
            "generation": &generation,
            "after": head.0,
            "full": true,
            "limitBytes": limit,
            "pagedExtra": false,
        }))?,
    )?;
    assert_ne!(legacy_reply["rebase"], true);
    assert!(legacy_reply["flaggedNext"].is_null());
    drop(reader);
    core.state.agent.shutdown();
    Ok(())
}

/// 20,000 flagged threads + 5,000 unchanged unflagged threads on reconnect:
/// `pagedFlagged: true` never forces a rebase, never touches the 5,000
/// unchanged unflagged threads, keeps every single reply `<= 60 KiB`, and
/// delivers all 20,000 flagged threads in bounded calls.
#[tokio::test]
async fn replica_flagged_20000_pages_within_budget_without_rebase() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let flags: std::collections::BTreeSet<String> = ["private".to_owned()].into();
    let workspace = crate::model::Workspace {
        cwd: "/work".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let (flagged_template, plain_template): (String, String) = {
        let mut store = core.state.store.lock();
        let fid = "f0000000-0000-4000-8000-000000000000";
        store.create_in_with_flags(fid, "Flagged 0", workspace.clone(), None, flags)?;
        let pid = "a0000000-0000-4000-8000-000000000000";
        store.create(pid, "Plain 0", workspace)?;
        (
            store
                .conn
                .query_row("SELECT body FROM threads WHERE id=?1", [fid], |row| {
                    row.get(0)
                })?,
            store
                .conn
                .query_row("SELECT body FROM threads WHERE id=?1", [pid], |row| {
                    row.get(0)
                })?,
        )
    };
    {
        let store = core.state.store.lock();
        let tx = store.conn.unchecked_transaction()?;
        let mut stmt = tx.prepare_cached(
            "INSERT INTO threads(id, body) VALUES(?1, json_set(?2, '$.id', ?1, '$.title', ?3))",
        )?;
        for n in 1..20_000usize {
            let id = format!("f{n:07}-0000-4000-8000-000000000000");
            stmt.execute(rusqlite::params![
                &id,
                &flagged_template,
                format!("Flagged {n}")
            ])?;
        }
        for n in 1..5_000usize {
            let id = format!("a{n:07}-0000-4000-8000-000000000000");
            stmt.execute(rusqlite::params![
                &id,
                &plain_template,
                format!("Plain {n}")
            ])?;
        }
        drop(stmt);
        tx.commit()?;
    }

    let reader = core.state.reader.lock();
    let generation = log::generation(&reader.conn)?;
    let head = log::head(&reader.conn)?;
    let limit = 60 * 1024;

    let mut flagged_after: Option<String> = None;
    let mut calls = 0usize;
    let mut delivered = std::collections::HashSet::with_capacity(20_000);
    loop {
        let mut args = json!({
            "generation": &generation,
            "after": head.0,
            "full": flagged_after.is_none(),
            "limitBytes": limit,
            "pagedExtra": true,
            "pagedFlagged": true,
        });
        if let Some(ref cursor) = flagged_after {
            args["flaggedAfter"] = json!(cursor);
        }
        let reply = sync::replica(&reader, &serde_json::from_value(args)?)?;
        calls += 1;
        ensure!(
            calls < 500,
            "20,000 flagged reconnect exceeded bounded calls: {calls}"
        );
        assert_ne!(
            reply["rebase"], true,
            "must not rebase unchanged unflagged threads"
        );
        let wire_bytes = serde_json::to_vec(&reply)?.len();
        assert!(
            wire_bytes <= 65_536,
            "flagged page {calls} exceeded 64 KiB: {wire_bytes} B"
        );
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "thread"
                && let Some(id) = entry["key"].as_str()
            {
                assert!(
                    id.starts_with('f'),
                    "unchanged unflagged thread {id} must not be resent"
                );
                delivered.insert(id.to_owned());
            }
        }
        match reply["flaggedNext"].as_str() {
            Some(cursor) => flagged_after = Some(cursor.to_owned()),
            None => break,
        }
    }
    assert_eq!(
        delivered.len(),
        20_000,
        "all 20,000 flagged threads must arrive"
    );
    drop(reader);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn replica_boot_uses_host_id_index_and_256k_limit_without_breaking_small_limits() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    {
        let reader = core.state.reader.lock();
        let mut plan_rows = Vec::new();
        let mut stmt = reader.conn.prepare(
            "EXPLAIN QUERY PLAN SELECT id FROM threads WHERE json_extract(body,'$.host')=?1 AND id>?2 ORDER BY id LIMIT ?3",
        )?;
        let mut rows = stmt.query(rusqlite::params![&reader.host, "", 256i64])?;
        while let Some(row) = rows.next()? {
            plan_rows.push(row.get::<_, String>(3)?);
        }
        let plan = plan_rows.join("\n");
        assert!(
            plan.contains("threads_host_id"),
            "boot thread scan must use covering index threads_host_id, got: {plan}"
        );
    }

    let pad = "w".repeat(700);
    for idx in 0..100 {
        thread(&core, &format!("Boot-{idx:03}-{pad}"))?;
    }

    let big_page = sync::answer(
        &core,
        "sync",
        json!({
            "replica": true,
            "boot": "",
            "limitBytes": 256 * 1024,
            "pagedBootTail": true,
        }),
    )
    .await?;
    let big_wire = serde_json::to_vec(&big_page)?.len();
    assert!(
        big_wire > 60 * 1024 && big_wire <= 256 * 1024 + 64,
        "256 KiB boot page should pack >60 KiB within 256 KiB budget, got {big_wire} B"
    );
    assert!(
        big_page["next"].is_null(),
        "100 ~1.6 KiB threads must fit in a single 256 KiB boot page"
    );

    let small_page = sync::answer(
        &core,
        "sync",
        json!({
            "replica": true,
            "boot": "",
            "limitBytes": 2048,
            "pagedBootTail": true,
        }),
    )
    .await?;
    let small_wire = serde_json::to_vec(&small_page)?.len();
    assert!(
        small_wire <= 2048 + 64 && small_page["next"].is_string(),
        "explicit small limitBytes=2048 must still clamp to 2048 B, got {small_wire} B"
    );

    core.state.agent.shutdown();
    Ok(())
}

/// Regression test for incremental `sync::replica` pagination collapse when
/// many active threads hold open thread-caller requests (> 60 KiB combined):
/// 1. Normal thread/item changes without `requests` touches must NOT re-send
///    all outstanding requests or unrelated named threads, so changed threads
///    batch cleanly inside `TAIL_PAGE` (60 KiB).
/// 2. An incremental `requests` touch sends the request entries plus only the
///    touched callee thread rather than dragging in every unrelated thread.
/// 3. Clearing a thread's `private` flag re-logs its open peer requests so
///    incremental `sync::replica` delivers them whole.
#[tokio::test]
async fn replica_incremental_does_not_bloat_pages_with_unrelated_request_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let caller_id = thread(&core, "Coordinator")?;
    let pad = "x".repeat(3_500);
    let mut workers = Vec::new();
    {
        let mut store = core.state.store.lock();
        let caller = crate::delegation::Caller::Thread {
            thread: caller_id.clone(),
        };
        for i in 0..25 {
            let wid = uuid::Uuid::new_v4().to_string();
            let ws = crate::model::Workspace {
                cwd: "/work".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            };
            store.create(&wid, &format!("Worker {i}"), ws)?;
            let mut t = store.thread(&wid)?;
            t.instructions = format!("instr-{i}-{pad}");
            store.save_thread(&t)?;
            store.enqueue_request(
                &wid,
                format!("task {i}"),
                Vec::new(),
                Vec::new(),
                caller.clone(),
                None,
            )?;
            workers.push(wid);
        }
    }

    let generation = log::generation(&core.state.reader.lock().conn)?;
    let head = log::head(&core.state.reader.lock().conn)?.0;
    let limit = 60 * 1024;

    // 1. Mutate 6 workers without touching `requests`: all 6 must batch in one
    //    reply with `requests: false`, `more: false`, and strictly <= 60 KiB.
    {
        let store = core.state.store.lock();
        for (i, wid) in workers.iter().take(6).enumerate() {
            let mut t = store.thread(wid)?;
            t.title = format!("Worker {i} updated");
            store.save_thread(&t)?;
        }
    }
    let reply = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": generation,
            "after": head,
            "full": false,
            "limitBytes": limit,
        }))?,
    )?;
    let wire_bytes = serde_json::to_vec(&reply)?.len();
    assert_eq!(
        reply["requests"], false,
        "unchanged requests must not be re-sent"
    );
    assert_eq!(
        reply["more"], false,
        "6 changed threads must fit one 60 KiB page"
    );
    assert!(
        wire_bytes <= limit,
        "batched incremental reply exceeded 60 KiB: {wire_bytes} B"
    );
    let sent_threads: std::collections::HashSet<String> = reply["entries"]
        .as_array()
        .context("entries")?
        .iter()
        .filter(|e| e["tbl"] == "thread")
        .filter_map(|e| e["key"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        sent_threads.len(),
        6,
        "only the 6 changed threads should be sent"
    );
    for wid in workers.iter().take(6) {
        assert!(sent_threads.contains(wid), "missing changed thread {wid}");
    }

    // 2. Touch `requests` on one worker: reply sends `requests: true`, stays
    //    <= 60 KiB, and does NOT embed all 24 unrelated worker thread rows.
    let head2 = log::head(&core.state.reader.lock().conn)?.0;
    {
        let mut store = core.state.store.lock();
        store.enqueue_request(
            &workers[0],
            "follow-up task".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: caller_id.clone(),
            },
            None,
        )?;
    }
    let req_reply = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": generation,
            "after": head2,
            "full": false,
            "limitBytes": limit,
        }))?,
    )?;
    let req_wire = serde_json::to_vec(&req_reply)?.len();
    assert_eq!(req_reply["requests"], true);
    assert_eq!(req_reply["more"], false);
    assert!(
        req_wire <= limit,
        "incremental request touch must stay within 60 KiB, got {req_wire} B"
    );
    let req_threads: std::collections::HashSet<String> = req_reply["entries"]
        .as_array()
        .context("entries")?
        .iter()
        .filter(|e| e["tbl"] == "thread")
        .filter_map(|e| e["key"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        req_threads,
        std::collections::HashSet::from([workers[0].clone(), caller_id.clone()]),
        "incremental request touch must name only the touched callee and its caller"
    );

    // 3. Clearing a thread's `private` flag via `save_thread` re-logs its open
    //    peer request so incremental `sync::replica` delivers `requests: true`,
    //    and setting the flag back to `private` also triggers `requests: true`
    //    with the `private` flag attached (so peers without the flag drop it).
    let priv_id = thread(&core, "PrivateWorker")?;
    {
        let mut store = core.state.store.lock();
        let mut t = store.thread(&priv_id)?;
        t.flags.insert("private".into());
        store.save_thread(&t)?;
        store.enqueue_request(
            &priv_id,
            "private task".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: caller_id.clone(),
            },
            None,
        )?;
    }
    let head3 = log::head(&core.state.reader.lock().conn)?.0;
    {
        let store = core.state.store.lock();
        let mut t = store.thread(&priv_id)?;
        t.flags.clear();
        store.save_thread(&t)?;
    }
    let unflag_reply = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": generation,
            "after": head3,
            "full": false,
            "limitBytes": limit,
        }))?,
    )?;
    assert_eq!(
        unflag_reply["requests"], true,
        "clearing a thread's flag must trigger requests delivery"
    );
    assert!(
        unflag_reply["entries"]
            .as_array()
            .context("entries")?
            .iter()
            .any(|e| e["tbl"] == "request" && e["row"]["threadId"] == json!(priv_id)),
        "cleared thread's open request must appear in reply"
    );

    // Re-flagging `priv_id` as `private` must also emit `requests: true` with
    // the updated `private` flag so peers lacking that capability remove it.
    let head4 = log::head(&core.state.reader.lock().conn)?.0;
    {
        let store = core.state.store.lock();
        let mut t = store.thread(&priv_id)?;
        t.flags.insert("private".into());
        store.save_thread(&t)?;
    }
    let reflag_reply = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": generation,
            "after": head4,
            "full": false,
            "limitBytes": limit,
        }))?,
    )?;
    assert_eq!(
        reflag_reply["requests"], true,
        "setting a thread's flag must trigger requests delivery"
    );
    assert!(
        reflag_reply["entries"]
            .as_array()
            .context("entries")?
            .iter()
            .any(|e| {
                e["tbl"] == "request"
                    && e["row"]["threadId"] == json!(priv_id)
                    && e["row"]["flags"]
                        .as_array()
                        .is_some_and(|f| f.contains(&json!("private")))
            }),
        "re-flagged thread's open request must carry the private flag"
    );

    // 4. Owned caller + foreign replica callee: toggling the owned caller's
    //    flags must NOT forge `owned = 1` log rows for the foreign callee's
    //    replicated request.
    let foreign_callee = uuid::Uuid::new_v4().to_string();
    let foreign_req = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let mut rep = store.thread(&caller_id)?;
        rep.id = foreign_callee.clone();
        rep.host = "other-host".into();
        rep.flags.clear();
        store.replica_put_thread(&rep)?;
        store.replica_put_requests(
            "other-host",
            &[json!({
                "id": foreign_req,
                "threadId": foreign_callee,
                "callerId": caller_id,
                "state": "active",
            })],
        )?;
    }
    let head5 = log::head(&core.state.reader.lock().conn)?.0;
    {
        let store = core.state.store.lock();
        let mut t = store.thread(&caller_id)?;
        t.flags.insert("private".into());
        store.save_thread(&t)?;
    }
    let forged_owned: i64 = core.state.reader.lock().conn.query_row(
        "SELECT count(*) FROM log WHERE seq > ?1 AND tbl = 'requests' AND key = ?2 AND owned = 1",
        rusqlite::params![head5, &foreign_req],
        |row| row.get(0),
    )?;
    assert_eq!(
        forged_owned, 0,
        "flag change on owned caller must not log owned=1 for foreign replica callee"
    );

    // 5. Cross-host replica caller flag change via `replica_put_thread` must
    //    re-log locally-owned open requests referencing that caller.
    let remote_caller = uuid::Uuid::new_v4().to_string();
    let local_callee = thread(&core, "LocalCallee")?;
    {
        let mut store = core.state.store.lock();
        let mut rep = store.thread(&local_callee)?;
        rep.id = remote_caller.clone();
        rep.host = "other-host".into();
        rep.flags.clear();
        rep.rev = 1;
        store.replica_put_thread(&rep)?;
        store.enqueue_request(
            &local_callee,
            "from remote caller".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: remote_caller.clone(),
            },
            None,
        )?;
    }
    let head6 = log::head(&core.state.reader.lock().conn)?.0;
    {
        let mut store = core.state.store.lock();
        let mut rep = store.thread(&remote_caller)?;
        rep.flags.insert("private".into());
        rep.rev += 1;
        store.replica_put_thread(&rep)?;
    }
    let rep_caller_reply = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": generation,
            "after": head6,
            "full": false,
            "limitBytes": limit,
        }))?,
    )?;
    assert_eq!(
        rep_caller_reply["requests"], true,
        "replica caller flag update via replica_put_thread must trigger requests delivery"
    );
    assert!(
        rep_caller_reply["entries"]
            .as_array()
            .context("entries")?
            .iter()
            .any(|e| {
                e["tbl"] == "request"
                    && e["row"]["threadId"] == json!(local_callee)
                    && e["row"]["flags"]
                        .as_array()
                        .is_some_and(|f| f.contains(&json!("private")))
            }),
        "locally-owned request from newly-flagged replica caller must carry private flag"
    );

    // 6. `mark_deleted` on an owned caller triggers `requests: true` so hubs
    //    drop open requests from the deleted caller promptly.
    let del_caller = thread(&core, "DeletedCaller")?;
    let del_callee = thread(&core, "DeletedCallee")?;
    {
        let mut store = core.state.store.lock();
        store.enqueue_request(
            &del_callee,
            "before caller delete".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: del_caller.clone(),
            },
            None,
        )?;
    }
    let head7 = log::head(&core.state.reader.lock().conn)?.0;
    core.state.store.lock().mark_deleted(&del_caller)?;
    let deleted_caller_reply = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": generation,
            "after": head7,
            "full": false,
            "limitBytes": limit,
        }))?,
    )?;
    assert_eq!(
        deleted_caller_reply["requests"], true,
        "mark_deleted on an owned caller must trigger requests delivery"
    );

    // 7. Importing a longer manifest for caller C with changed flags via
    //    `import_thread` must re-log open local requests referencing C so
    //    incremental `sync::replica` delivers the updated request visibility.
    let imp_caller = thread(&core, "ImportedCaller")?;
    let imp_callee = thread(&core, "ImportedCallee")?;
    let mut imported_archive = {
        let mut store = core.state.store.lock();
        store.enqueue_request(
            &imp_callee,
            "before import flag change".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: imp_caller.clone(),
            },
            None,
        )?;
        store.manifest(&imp_caller)?
    };
    // Make the manifest strictly longer (one extra item) and add `local_only`.
    imported_archive["schemaVersion"] = json!(5);
    imported_archive["details"]["thread"]["flags"] = json!([crate::team_sharing::LOCAL_ONLY_FLAG]);
    imported_archive["transcript"]
        .as_array_mut()
        .context("transcript")?
        .push(json!({
            "id": "imp-item-1",
            "threadId": imp_caller,
            "kind": "user",
            "text": "imported turn",
            "state": "complete",
            "seq": 1,
        }));
    let head8 = log::head(&core.state.reader.lock().conn)?.0;
    {
        let mut store = core.state.store.lock();
        let (kind, _) = store.import_thread(&imported_archive, "other-host", "Other")?;
        assert!(matches!(kind, crate::records::Import::Replaced));
    }
    let imported_reply = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": generation,
            "after": head8,
            "full": false,
            "limitBytes": limit,
        }))?,
    )?;
    assert_eq!(
        imported_reply["requests"], true,
        "import_thread changing caller flags must trigger requests delivery"
    );
    assert!(
        imported_reply["entries"]
            .as_array()
            .context("entries")?
            .iter()
            .any(|e| {
                e["tbl"] == "request"
                    && e["row"]["threadId"] == json!(imp_callee)
                    && e["row"]["flags"]
                        .as_array()
                        .is_some_and(|f| f.contains(&json!(crate::team_sharing::LOCAL_ONLY_FLAG)))
            }),
        "open local request from caller flagged via import_thread must carry local_only flag"
    );

    core.state.agent.shutdown();
    Ok(())
}

fn work_of(page: &Value) -> Vec<Value> {
    page["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| {
            entry["row"]["body"]["entries"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect()
}

#[tokio::test]
async fn a_full_turns_read_carries_each_shown_entry_whole_and_a_range_reads_one_turns_work()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Whole")?;
    let long = "a long line of prose. ".repeat(150);
    write(
        &core,
        &id,
        "ask",
        "user",
        json!({"text": long, "message": {"type": "text", "text": long}}),
    )?;
    for index in 0..5 {
        call(&core, &id, &format!("call-{index}"), "complete")?;
    }
    write(
        &core,
        &id,
        "digest",
        "user",
        json!({"text": "A digest", "message": {"type": "request", "text": "A digest"}}),
    )?;
    let plan = json!({"id": "plan-1", "title": "Plan", "summary": "S", "text": long});
    write(
        &core,
        &id,
        "plan",
        "tool",
        json!({"tool": {"name": "create_plan", "arguments": {}, "output": plan.to_string()}}),
    )?;
    write(&core, &id, "reply", "assistant", json!({"text": long}))?;
    write(
        &core,
        &id,
        "next",
        "user",
        json!({"text": "Next", "message": {"type": "text"}}),
    )?;
    caught_up(&core, after)?;
    let read = |full| {
        sync::turns(
            &core,
            TurnsArgs {
                thread_id: Some(id.clone()),
                thread_ids: Vec::new(),
                before: None,
                limit_bytes: None,
                limit_rows: None,
                full,
            },
        )
    };

    let cut = work_of(&read(false)?);
    let reply = cut
        .iter()
        .find(|entry| entry["id"] == "reply")
        .context("no reply")?;
    assert_eq!(reply["text"].as_str().map(str::len), Some(1024));
    assert_eq!(reply["textBytes"], json!(long.len()));

    let whole = work_of(&read(true)?);
    for shown in ["ask", "reply"] {
        let entry = whole
            .iter()
            .find(|entry| entry["id"] == shown)
            .context("no entry")?;
        assert_eq!(entry["text"], json!(long), "{shown} is whole");
        assert!(entry["textBytes"].is_null() && entry["threadId"].is_null());
    }
    let card = whole
        .iter()
        .find(|entry| entry["id"] == "plan")
        .context("a created plan shows as its card")?;
    assert_eq!(
        serde_json::from_str::<Value>(card["tool"]["output"].as_str().unwrap_or_default())?,
        json!({"id": "plan-1", "title": "Plan", "summary": "S"})
    );
    assert!(
        whole.iter().all(|entry| entry["id"] != "digest"),
        "a thread-to-thread request folds into the work: {whole:?}"
    );
    let work = whole
        .iter()
        .find(|entry| entry["kind"] == "work")
        .context("no work")?;
    let seqs: Vec<i64> = {
        let store = core.state.store.lock();
        let mut statement = store.conn.prepare(
            "SELECT seq FROM items WHERE thread_id=?1 AND (id LIKE 'call-%' OR id='digest') ORDER BY seq",
        )?;
        statement
            .query_map([&id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    assert_eq!(work["seq"], json!(seqs[0]));
    assert_eq!(work["through"], json!(seqs[seqs.len() - 1]));
    assert_eq!(work["events"], json!(seqs.len()));

    let range = crate::session::handle(
        &core,
        crate::action::Actor::User,
        crate::session::Request::TranscriptRange {
            thread_id: id.clone(),
            from: work["seq"].as_i64(),
            through: work["through"].as_i64(),
            item: None,
        },
    )
    .await?;
    let ids: Vec<&str> = range["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["call-0", "call-1", "call-2", "call-3", "call-4", "digest"]
    );
    let found = crate::session::handle(
        &core,
        crate::action::Actor::User,
        crate::session::Request::TranscriptRange {
            thread_id: id.clone(),
            from: None,
            through: None,
            item: Some("call-3".into()),
        },
    )
    .await?;
    assert_eq!(found["items"][0]["seq"], json!(seqs[3]));
    assert!(
        crate::peers::dial_capabilities()
            .iter()
            .any(|capability| capability == crate::link::wire::TRANSCRIPT_ROWS)
    );
    Ok(())
}

#[tokio::test]
async fn a_full_turns_read_pages_by_the_bytes_of_its_whole_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Long replies")?;
    let long = "a long reply line. ".repeat(1600);
    for turn in 0..6 {
        write(
            &core,
            &id,
            &format!("ask-{turn}"),
            "user",
            json!({"text": "Go", "message": {"type": "text"}}),
        )?;
        write(
            &core,
            &id,
            &format!("reply-{turn}"),
            "assistant",
            json!({"text": long}),
        )?;
    }
    caught_up(&core, after)?;
    let (mut before, mut replies) = (None, Vec::new());
    loop {
        let page = sync::turns(
            &core,
            TurnsArgs {
                thread_id: Some(id.clone()),
                thread_ids: Vec::new(),
                before,
                limit_bytes: Some(16 * 1024),
                limit_rows: None,
                full: true,
            },
        )?;
        let size = serde_json::to_vec(&page)?.len();
        assert!(
            page["entries"].as_array().map(Vec::len) == Some(1) || size < 3 * 16 * 1024,
            "a page of whole rows overran its bytes: {size}"
        );
        for entry in work_of(&page) {
            if entry["kind"] == "assistant" {
                assert_eq!(entry["text"], json!(long));
                replies.push(entry["id"].as_str().unwrap_or_default().to_owned());
            }
        }
        before = page["before"].as_i64();
        if before.is_none() {
            break;
        }
    }
    replies.sort();
    assert_eq!(
        replies,
        (0..6)
            .map(|turn| format!("reply-{turn}"))
            .collect::<Vec<_>>(),
        "every row once"
    );
    Ok(())
}

#[tokio::test]
async fn a_full_turns_read_lists_and_folds_an_owned_thread_the_directory_lacks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    backfill(&core)?;
    let id = thread(&core, "Just made")?;
    write(
        &core,
        &id,
        "ask",
        "user",
        json!({"text": "Go", "message": {"type": "text"}}),
    )?;
    write(&core, &id, "reply", "assistant", json!({"text": "Done"}))?;
    let read = |full| {
        sync::turns(
            &core,
            TurnsArgs {
                thread_id: Some(id.clone()),
                thread_ids: Vec::new(),
                before: None,
                limit_bytes: None,
                limit_rows: None,
                full,
            },
        )
    };
    assert!(
        read(false).is_err(),
        "a cut read of an unlisted thread is refused as before"
    );
    let ids: Vec<Value> = work_of(&read(true)?)
        .iter()
        .map(|entry| entry["id"].clone())
        .collect();
    assert_eq!(ids, [json!("ask"), json!("reply")]);
    Ok(())
}

#[tokio::test]
async fn a_full_turns_read_names_the_latest_reply_and_the_questions_its_answers_reply_to()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Answers")?;
    write(
        &core,
        &id,
        "ask",
        "question",
        json!({"state": "resolved", "request": {"id": "q", "question": true}}),
    )?;
    write(
        &core,
        &id,
        "report",
        "assistant",
        json!({"text": "Report", "reply": true}),
    )?;
    let long = "filler prose. ".repeat(400);
    for turn in 0..8 {
        write(
            &core,
            &id,
            &format!("go-{turn}"),
            "user",
            json!({"text": "Go", "message": {"type": "text"}}),
        )?;
        write(
            &core,
            &id,
            &format!("say-{turn}"),
            "assistant",
            json!({"text": long}),
        )?;
    }
    write(
        &core,
        &id,
        "answer",
        "user",
        json!({"text": "Yes", "answerTo": "ask"}),
    )?;
    caught_up(&core, after)?;
    let page = sync::turns(
        &core,
        TurnsArgs {
            thread_id: Some(id.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: Some(1024),
            limit_rows: None,
            full: true,
        },
    )?;
    assert!(page["before"].is_i64(), "the newest page leaves older rows");
    assert_eq!(page["latestReplyId"], json!("report"));
    let related: Vec<&Value> = page["related"].as_array().into_iter().flatten().collect();
    assert_eq!(related.len(), 1);
    assert_eq!(related[0]["id"], json!("ask"));
    Ok(())
}

#[tokio::test]
async fn a_full_turns_read_counts_the_questions_it_carries_toward_its_bytes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let after = backfill(&core)?;
    let id = thread(&core, "Big questions")?;
    let long = "a long question body. ".repeat(600);
    for index in 0..6 {
        write(
            &core,
            &id,
            &format!("ask-{index}"),
            "question",
            json!({"state": "resolved", "text": long, "request": {"id": format!("q{index}"), "question": true}}),
        )?;
    }
    for index in 0..6 {
        write(
            &core,
            &id,
            &format!("answer-{index}"),
            "user",
            json!({"text": "Yes", "answerTo": format!("ask-{index}")}),
        )?;
    }
    caught_up(&core, after)?;
    let page = sync::turns(
        &core,
        TurnsArgs {
            thread_id: Some(id.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: Some(1024),
            limit_rows: None,
            full: true,
        },
    )?;
    let related = page["related"].as_array().map_or(0, Vec::len);
    assert!(
        page["entries"].as_array().map(Vec::len) == Some(1) && related <= 6,
        "one row and its questions past the bytes: {} rows, {related} questions",
        page["entries"].as_array().map_or(0, Vec::len)
    );
    assert!(
        serde_json::to_vec(&page)?.len() < 6 * long.len(),
        "the page carried every question at once"
    );
    Ok(())
}

/// Content-hash comparison for `needs` (including embedded PR payloads) and
/// `repo_urls`:
/// - Legacy callers without `needDigests` / `reposDigest` receive the full
///   legacy reply (`needs: true`, all `need` and `repo` entries).
/// - Callers sending matching `needDigests` + `reposDigest` receive zero
///   `need` and zero `repo` entries (`needs: false`, `needsDelta: true`,
///   `reposUnchanged: true`).
/// - When one need changes, one is removed, and one is added, only the changed
///   and added needs are sent plus `needsRemoved` for the deleted id.
/// - Withheld threads are excluded before digest comparison so newly-private
///   needs are removed on the peer and guessed digests never leak presence.
#[tokio::test]
async fn replica_need_digests_and_repos_digest_skip_unchanged_and_send_surgical_delta() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut tids = Vec::new();
    for n in 0..20 {
        let id = thread(&core, &format!("Digest thread {n}"))?;
        tids.push(id);
    }
    let tid = tids[0].clone();
    {
        let store = core.state.store.lock();
        let cwd: String = store.conn.query_row(
            "SELECT json_extract(body,'$.cwd') FROM threads WHERE id=?1",
            [&tid],
            |row| row.get(0),
        )?;
        let key = json!([Value::Null, cwd]).to_string();
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES(?1, json_object('url', 'https://github.com/acme/repo'))",
            [&key],
        )?;
        for n in 0..10 {
            let need_id = format!("decision:{tid}:pr:{n}");
            let pr_url = format!("https://github.com/acme/repo/pull/{}", 100 + n);
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": format!("Merge PR #{n}"),
                "url": pr_url,
                "prUrl": pr_url,
                "threadId": tid,
                "threadTitle": "Digest thread 0",
                "since": format!("2026-12-09T00:00:{n:02}Z"),
                "context": format!("Context for PR {n}"),
                "pr": {
                    "id": pr_url,
                    "url": pr_url,
                    "number": 100 + n,
                    "title": format!("PR {n}"),
                    "state": "OPEN",
                    "checks": "pending",
                    "checkDetails": [
                        {"name": "ci", "state": "pending", "link": "", "required": true}
                    ]
                }
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tid, body.to_string()],
            )?;
        }
    }
    let generation = log::generation(&core.state.reader.lock().conn)?;
    let head = log::head(&core.state.reader.lock().conn)?.0;

    // 1. Legacy hub (no digests): receives all 10 needs and all 20 repo URLs.
    let legacy = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": &generation,
            "after": head,
            "full": true,
            "limitBytes": 60 * 1024,
        }))?,
    )?;
    assert_eq!(legacy["needs"], true);
    assert!(legacy.get("needsDelta").is_none());
    assert!(legacy.get("reposUnchanged").is_none());
    let mut need_digests = std::collections::BTreeMap::new();
    let mut repo_map = std::collections::BTreeMap::new();
    for entry in legacy["entries"].as_array().context("entries")? {
        match entry["tbl"].as_str() {
            Some("need") => {
                let row = &entry["row"];
                let id = row["id"].as_str().context("need id")?.to_owned();
                need_digests.insert(id, sync::need_digest(row));
            }
            Some("repo") => {
                let key = entry["key"].as_str().context("repo key")?.to_owned();
                let url = entry["row"].as_str().context("repo url")?.to_owned();
                repo_map.insert(key, url);
            }
            _ => {}
        }
    }
    assert_eq!(need_digests.len(), 10);
    assert_eq!(repo_map.len(), 20);
    let repos_digest = sync::repos_digest(repo_map.iter().map(|(k, v)| (k.as_str(), v.as_str())));

    // 2. Matching digests with checkNeeds: zero need and zero repo entries sent.
    let unchanged = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": &generation,
            "after": head,
            "full": false,
            "checkNeeds": true,
            "needDigests": &need_digests,
            "reposDigest": &repos_digest,
            "limitBytes": 60 * 1024,
        }))?,
    )?;
    assert_eq!(unchanged["needs"], false);
    assert_eq!(unchanged["needsDelta"], true);
    assert!(unchanged.get("needsRemoved").is_none());
    assert_eq!(unchanged["reposUnchanged"], true);
    assert!(
        unchanged["entries"]
            .as_array()
            .context("entries")?
            .is_empty(),
        "matching digests must emit zero need/repo entries: {unchanged}"
    );

    // 3. Mutate 1 need's PR checks, resolve 1 need, add 1 new need -> surgical delta.
    let changed_id = format!("decision:{tid}:pr:2");
    let removed_id = format!("decision:{tid}:pr:5");
    let added_id = format!("decision:{tid}:pr:99");
    {
        let store = core.state.store.lock();
        store.conn.execute(
            "UPDATE human_decisions SET body = json_set(body, '$.pr.checks', 'passed', '$.pr.checkDetails', json('[]')) WHERE id=?1",
            [&changed_id],
        )?;
        store
            .conn
            .execute("DELETE FROM human_decisions WHERE id=?1", [&removed_id])?;
        let new_body = json!({
            "id": added_id,
            "kind": "decision",
            "title": "New card",
            "url": format!("thread:{tid}"),
            "threadId": tid,
            "threadTitle": "Digest thread 0",
            "since": "2026-12-09T01:00:00Z",
            "context": "Brand new decision",
        });
        store.conn.execute(
            "INSERT INTO human_decisions VALUES(?1,?2,?3)",
            rusqlite::params![added_id, tid, new_body.to_string()],
        )?;
    }
    let delta = sync::replica(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": &generation,
            "after": head,
            "full": false,
            "checkNeeds": true,
            "needDigests": &need_digests,
            "reposDigest": &repos_digest,
            "limitBytes": 60 * 1024,
        }))?,
    )?;
    assert_eq!(delta["needs"], false);
    assert_eq!(delta["needsDelta"], true);
    assert_eq!(delta["reposUnchanged"], true);
    assert_eq!(delta["needsRemoved"], json!([removed_id]));
    let sent_needs: Vec<String> = delta["entries"]
        .as_array()
        .context("entries")?
        .iter()
        .filter(|e| e["tbl"] == "need")
        .filter_map(|e| e["row"]["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(sent_needs, vec![changed_id.clone(), added_id.clone()]);
    assert!(
        delta["entries"]
            .as_array()
            .context("entries")?
            .iter()
            .all(|e| e["tbl"] != "repo"),
        "unchanged repos must not be resent"
    );

    // 4. Withheld thread privacy: withholding `tid` removes all its needs and
    // causes `reposDigest` to mismatch (emitting only the 19 non-withheld repos).
    let withheld: std::collections::HashSet<String> = [tid.clone()].into();
    let private_reply = sync::replica_for_peer(
        &core.state.reader.lock(),
        &serde_json::from_value(json!({
            "generation": &generation,
            "after": head,
            "full": false,
            "checkNeeds": true,
            "needDigests": &need_digests,
            "reposDigest": &repos_digest,
            "limitBytes": 60 * 1024,
        }))?,
        Some(&withheld),
    )?;
    assert_eq!(private_reply["needsDelta"], true);
    assert_eq!(
        private_reply["needsRemoved"].as_array().map(Vec::len),
        Some(10),
        "all 10 needs on the withheld thread must be removed on the peer"
    );
    assert_eq!(private_reply["repos"], true);
    assert!(private_reply.get("reposUnchanged").is_none());
    let sent_repos: Vec<&str> = private_reply["entries"]
        .as_array()
        .context("entries")?
        .iter()
        .filter(|e| e["tbl"] == "repo")
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert_eq!(sent_repos.len(), 19);
    assert!(!sent_repos.contains(&tid.as_str()));

    core.state.agent.shutdown();
    Ok(())
}
