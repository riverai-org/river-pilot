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
async fn a_reply_the_projector_has_not_folded_yet_is_in_the_turns_a_read_returns() -> Result<()> {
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
    // The reply that ends the turn, written before the projector folds it.
    write(
        &core,
        &id,
        "done",
        "assistant",
        json!({"reply": true, "text": "Done"}),
    )?;
    let page = sync::turns(
        &core,
        TurnsArgs {
            thread_id: Some(id.clone()),
            thread_ids: Vec::new(),
            before: None,
            limit_bytes: None,
            limit_rows: None,
        },
    )?;
    assert_eq!(
        shown_ids(&page),
        ["ask", "done"],
        "the page shows the reply written before it was read"
    );
    assert_eq!(turn_keys(&page), held(&core, &id)?);
    caught_up(&core, after)?;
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
