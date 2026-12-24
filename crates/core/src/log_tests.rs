use anyhow::Result;
use rusqlite::{Connection, params};

use crate::{
    log::{self, Batch, LOCAL, Limits, OWN, Scope, Seq, TABLES},
    store::Store,
};

const OWNER: &str = "host-owner";
const HUB: &str = "host-hub";
const OTHER: &str = "host-other";
const MINE: &str = "11111111-1111-4111-8111-111111111111";
const THEIRS: &str = "22222222-2222-4222-8222-222222222222";
const ALL: Limits = Limits {
    rows: 100_000,
    bytes: usize::MAX,
};

fn store(host: &str) -> Result<(tempfile::TempDir, Store)> {
    let root = tempfile::tempdir()?;
    fs_err::write(root.path().join("remote-control-host-id"), host)?;
    let store = Store::open(root.path())?;
    Ok((root, store))
}

fn thread(conn: &Connection, id: &str, host: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO threads VALUES(?1, json_object('id',?1,'host',?2,'title','t'))",
        params![id, host],
    )?;
    Ok(())
}

fn fill(conn: &Connection, thread_id: &str) -> Result<()> {
    let tag = &thread_id[..8];
    conn.execute_batch(&format!(
        "INSERT INTO items VALUES('{thread_id}','item-{tag}',json_object('kind','assistant','state','complete','text','hello'),1);
        INSERT INTO items VALUES('{thread_id}','gone-{tag}',json_object('kind','assistant','state','complete','text','bye'),2);
        INSERT INTO queued_messages VALUES('queued-{tag}','{thread_id}',json_object('text','next'));
        INSERT INTO events(thread_id,body) VALUES('{thread_id}',json_object('kind','usage','used',5));
        INSERT INTO events(thread_id,body) VALUES('{thread_id}',json_object('kind','context','used',7));
        INSERT INTO events(thread_id,body) VALUES('{thread_id}',json_object('kind','modelItem','item',json_object('type','message')));
        INSERT INTO journal(thread_id,kind,text,data,source) VALUES('{thread_id}','spawn','Spawned','{{}}','source-{tag}');
        INSERT INTO workspaces(thread_id,body) VALUES('{thread_id}',json_object('cwd','/tmp/{tag}'));
        INSERT INTO artifacts VALUES('plan-{tag}','{thread_id}',json_object('title','Plan'));
        INSERT INTO artifact_revisions VALUES('plan-{tag}',1,json_object('text','v1'));
        INSERT INTO artifact_revisions VALUES('plan-{tag}',2,json_object('text','v2'));
        INSERT INTO milestones VALUES('ms-{tag}','{thread_id}',json_object('title','Done'));
        INSERT INTO milestone_revisions VALUES('ms-{tag}',1,json_object('title','Done'));
        INSERT INTO prs VALUES('pr-{tag}','{thread_id}',json_object('url','https://example.com/{tag}'));
        INSERT INTO human_decisions VALUES('need-{tag}','{thread_id}',json_object('question','Ship?'));
        INSERT INTO requests VALUES('req-{tag}','{thread_id}',json_object('state','active'));
        INSERT INTO peer_inbox(recipient,body) VALUES('{thread_id}',json_object('id','event-{tag}','text','hi'));
        INSERT INTO watches VALUES('{thread_id}','thread','{tag}');
        UPDATE items SET body=json_set(body,'$.text','hello again') WHERE id='item-{tag}';
        UPDATE requests SET body=json_set(body,'$.state','completed') WHERE id='req-{tag}';
        DELETE FROM items WHERE id='gone-{tag}';
        DELETE FROM events WHERE json_extract(body,'$.kind')='context' AND thread_id='{thread_id}';"
    ))?;
    Ok(())
}

fn fill_hostless(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "INSERT INTO warps VALUES('warp-1',json_object('name','River Pilot'));
        INSERT INTO directory VALUES('listed',json_object('id','listed','title','t'));
        INSERT INTO turns VALUES('listed',1,1,1,0,json_object('entries',json_array()));
        INSERT INTO repo_urls VALUES('/repo',json_object('url','https://example.com/repo'));
        INSERT INTO dismissed_needs VALUES('decision','need-x','');",
    )?;
    Ok(())
}

/// A row count and content digest per replicated table over `thread_id`'s
/// rows (and every row of a table without a thread), leaving out local ids.
fn digest(conn: &Connection, thread_id: &str) -> Result<Vec<(String, i64, String)>> {
    let mut out = Vec::new();
    for table in TABLES {
        let columns: Vec<(String, i64, String)> = conn
            .prepare("SELECT name, pk, type FROM pragma_table_info(?1)")?
            .query_map([table.name], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let local_id = columns.iter().filter(|(_, pk, _)| *pk > 0).count() == 1
            && columns
                .iter()
                .any(|(_, pk, kind)| *pk > 0 && kind.eq_ignore_ascii_case("INTEGER"));
        let fields = columns
            .iter()
            .filter(|(name, pk, _)| {
                name != "origin" && name != "origin_key" && !(local_id && *pk > 0)
            })
            .map(|(name, _, _)| format!("'{name}',{name}"))
            .collect::<Vec<_>>()
            .join(",");
        let thread = table.thread_expr("r");
        let only = table.only_expr("r");
        let filter = if thread == "NULL" {
            only
        } else {
            format!("{thread}=?1 AND {only}")
        };
        let (count, content): (i64, Option<String>) = conn.query_row(
            &format!(
                "SELECT count(*), group_concat(j, '|') FROM (SELECT json_object({fields}) AS j FROM {name} AS r WHERE {filter} ORDER BY j)",
                name = table.name
            ),
            rusqlite::params_from_iter(if thread == "NULL" {
                vec![]
            } else {
                vec![thread_id]
            }),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        out.push((table.name.to_owned(), count, content.unwrap_or_default()));
    }
    Ok(out)
}

fn replicate(from: &Connection, to: &Connection, after: Seq, limits: Limits) -> Result<Seq> {
    let mut cursor = after;
    loop {
        let Batch {
            entries, through, ..
        } = log::tail_batch(from, cursor, Scope::Owned, limits)?;
        if through == cursor {
            return Ok(cursor);
        }
        let tx = to.unchecked_transaction()?;
        log::apply(&tx, OWNER, &entries)?;
        tx.commit()?;
        cursor = through;
    }
}

#[test]
fn every_table_is_replicated_or_local() -> Result<()> {
    let (_root, store) = store(OWNER)?;
    let tables: Vec<String> = store
        .conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE 'item_search%'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for table in &tables {
        assert!(
            TABLES.iter().any(|t| t.name == table)
                || LOCAL.contains(&table.as_str())
                || OWN.contains(&table.as_str()),
            "table {table} is neither in log::TABLES nor log::LOCAL: replicate it or say it stays local"
        );
    }
    for table in TABLES {
        assert!(
            tables.iter().any(|t| t == table.name),
            "{} is gone",
            table.name
        );
        let triggers: i64 = store.conn.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='trigger' AND tbl_name=?1 AND name LIKE 'log_%'",
            [table.name],
            |row| row.get(0),
        )?;
        assert_eq!(triggers, 4, "{} lacks its log triggers", table.name);
    }
    Ok(())
}

#[test]
fn a_replica_matches_its_owner_for_every_table() -> Result<()> {
    let (_owner_root, owner) = store(OWNER)?;
    let (_hub_root, hub) = store(HUB)?;
    thread(&owner.conn, MINE, OWNER)?;
    thread(&owner.conn, THEIRS, OTHER)?;
    fill(&owner.conn, MINE)?;
    fill(&owner.conn, THEIRS)?;
    fill_hostless(&owner.conn)?;
    hub.conn.execute_batch(
        "INSERT INTO events(thread_id,body) VALUES(NULL,json_object('kind','usage'))",
    )?;

    replicate(
        &owner.conn,
        &hub.conn,
        Seq(0),
        Limits {
            rows: 3,
            bytes: 200,
        },
    )?;
    let expected = digest(&owner.conn, MINE)?;
    assert_eq!(digest(&hub.conn, MINE)?, expected);
    for (table, count, _) in &expected {
        assert!(*count > 0, "the fixture writes no {table} row");
    }
    for (table, count, _) in digest(&hub.conn, THEIRS)? {
        if TABLES
            .iter()
            .any(|t| t.name == table && t.thread_expr("r") != "NULL")
        {
            assert_eq!(
                count, 0,
                "{table} rows of another host's thread reached the hub"
            );
        }
    }

    let cursor = log::tail_batch(&owner.conn, Seq(0), Scope::Owned, ALL)?.through;
    owner.conn.execute_batch(&format!(
        "UPDATE prs SET body=json_set(body,'$.state','merged') WHERE thread_id='{MINE}';
        DELETE FROM artifact_revisions WHERE id='plan-11111111' AND revision=1;
        DELETE FROM events WHERE thread_id='{MINE}';
        DELETE FROM watches WHERE subscriber='{MINE}';
        DELETE FROM warps;"
    ))?;
    replicate(&owner.conn, &hub.conn, cursor, ALL)?;
    assert_eq!(digest(&hub.conn, MINE)?, digest(&owner.conn, MINE)?);
    let local: i64 = hub.conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id IS NULL AND origin IS NULL",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        local, 1,
        "replicated events must not overwrite the hub's own"
    );
    Ok(())
}

#[test]
fn a_peer_tail_never_serves_applied_rows() -> Result<()> {
    let (_owner_root, owner) = store(OWNER)?;
    let (_hub_root, hub) = store(HUB)?;
    thread(&owner.conn, MINE, OWNER)?;
    fill(&owner.conn, MINE)?;
    fill_hostless(&owner.conn)?;
    let before = log::tail_batch(&hub.conn, Seq(0), Scope::Owned, ALL)?.through;
    replicate(&owner.conn, &hub.conn, Seq(0), ALL)?;
    let served = log::tail_batch(&hub.conn, before, Scope::Owned, ALL)?;
    assert!(served.entries.is_empty(), "served {:?}", served.entries);
    let owned: i64 = hub.conn.query_row(
        "SELECT count(*) FROM log WHERE owned AND thread_id=?1",
        [MINE],
        |row| row.get(0),
    )?;
    assert_eq!(
        owned, 0,
        "a cache apply logged an owned entry for the owner's thread"
    );
    let seen = log::tail_batch(&hub.conn, before, Scope::All, ALL)?;
    assert!(
        seen.entries.iter().any(|entry| entry.tbl == "items"),
        "the app tail sees replica rows"
    );
    Ok(())
}

#[test]
fn open_item_bootstrap_reads_only_partial_indexes() -> Result<()> {
    let (_root, store) = store(OWNER)?;
    let mut plan = store.conn.prepare(&format!(
        "EXPLAIN QUERY PLAN SELECT body FROM items AS r WHERE {}",
        log::OPEN_ITEM
    ))?;
    let steps = plan
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let scans: Vec<&String> = steps
        .iter()
        .filter(|step| step.starts_with("SCAN") && !step.contains("INDEX"))
        .collect();
    assert!(scans.is_empty(), "open items scan history: {steps:#?}");
    Ok(())
}

/// A cursor is kept while no entry after it is gone. An emptied log's head
/// is the seq before its next entry's, so a cursor read at that head is
/// kept once entries follow.
#[test]
fn a_cursor_is_kept_until_an_entry_after_it_goes() -> Result<()> {
    let (_root, store) = store("mac")?;
    let conn = &store.conn;
    thread(conn, "a", "mac")?;
    thread(conn, "b", "mac")?;
    let written = log::head(conn)?.0;
    assert!(log::kept_after(conn, 0)?);
    conn.execute("DELETE FROM log WHERE seq<?1", [written])?;
    assert!(
        !log::kept_after(conn, written - 2)?,
        "the entry after it went"
    );
    assert!(log::kept_after(conn, written - 1)?);

    log::forget(conn)?;
    assert_eq!(log::head(conn)?.0, written, "an emptied log's head");
    assert!(!log::kept_after(conn, written - 1)?, "its last entry went");
    assert!(
        log::kept_after(conn, written)?,
        "nothing was written after it"
    );
    let generation = log::generation(conn)?;
    thread(conn, "c", "mac")?;
    assert!(log::holds(conn, &generation, written, log::head(conn)?.0)?);
    Ok(())
}

/// A cursor at an empty log's head is kept when the first entry commits
/// while the check runs: an app tailing a fresh or fully pruned log is not
/// told to rebase by its own first change.
#[test]
fn a_cursor_at_an_empty_logs_head_is_kept_while_the_first_entry_commits() -> Result<()> {
    let (_root, mut store) = store("mac")?;
    let conn = &mut store.conn;
    let entries: i64 = conn.query_row("SELECT count(*) FROM log", [], |row| row.get(0))?;
    assert_eq!(entries, 0, "a new store's log is empty");
    let head = log::head(conn)?.0;
    let writer = Connection::open(conn.path().unwrap_or_default())?;
    let mut writing = Some(writer);
    conn.progress_handler(
        1,
        Some(move || {
            if let Some(writer) = writing.take() {
                thread(&writer, "a", "mac").expect("the first entry commits");
            }
            false
        }),
    )?;
    let kept = log::kept_after(conn, head)?;
    conn.progress_handler(0, None::<fn() -> bool>)?;
    assert!(log::head(conn)?.0 > head, "the first entry committed");
    assert!(kept, "nothing after the cursor went");
    Ok(())
}

fn marks(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    Ok(conn
        .prepare("SELECT seq, at FROM log_marks ORDER BY seq")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn entries(conn: &Connection) -> Result<(i64, i64)> {
    Ok(conn.query_row(
        "SELECT count(*), coalesce(min(seq),0) FROM log",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

/// The head is dated at most once an hour, and never by a clock behind
/// the newest mark's.
#[test]
fn the_head_is_dated_once_an_hour() -> Result<()> {
    let (_root, store) = store("mac")?;
    let conn = &store.conn;
    const T: i64 = 1_800_000_000;
    thread(conn, "a", "mac")?;
    log::mark(conn, T)?;
    let first = log::head(conn)?.0;
    thread(conn, "b", "mac")?;
    log::mark(conn, T + 3_599)?;
    log::mark(conn, T - 10)?;
    assert_eq!(marks(conn)?, [(first, T)]);
    log::mark(conn, T + 3_600)?;
    assert_eq!(marks(conn)?, [(first, T), (log::head(conn)?.0, T + 3_600)]);
    Ok(())
}

/// An entry goes once a mark dates it `KEEP` before now, a batch at a
/// time, and no entry after that mark goes. A cursor at the mark is kept.
#[test]
fn entries_a_mark_dates_fourteen_days_old_are_dropped() -> Result<()> {
    let (_root, store) = store("mac")?;
    let conn = &store.conn;
    const T: i64 = 1_800_000_000;
    for id in ["a", "b", "c", "d", "e"] {
        thread(conn, id, "mac")?;
    }
    log::mark(conn, T)?;
    let old = log::head(conn)?.0;
    thread(conn, "f", "mac")?;
    thread(conn, "g", "mac")?;
    log::mark(conn, T + 3_600)?;
    let newer = log::head(conn)?.0;
    thread(conn, "h", "mac")?;
    let generation = log::generation(conn)?;
    let (all, _) = entries(conn)?;

    assert_eq!(log::prune(conn, T + log::KEEP - 1, 100)?, 0, "not old yet");
    assert_eq!(entries(conn)?.0, all);

    assert_eq!(log::prune(conn, T + log::KEEP, 2)?, 2, "a batch");
    assert_eq!(log::prune(conn, T + log::KEEP, 2)?, 2);
    let mut dropped = 4;
    loop {
        let batch = log::prune(conn, T + log::KEEP, 2)?;
        if batch == 0 {
            break;
        }
        dropped += batch;
    }
    assert_eq!(entries(conn)?, (all - old, old + 1), "{dropped} dropped");
    assert_eq!(dropped as i64, old);
    assert!(log::holds(conn, &generation, old, log::head(conn)?.0)?);
    assert!(!log::holds(conn, &generation, old - 1, log::head(conn)?.0)?);
    assert_eq!(
        marks(conn)?,
        [(old, T), (newer, T + 3_600)],
        "the floor's mark stays"
    );

    assert_eq!(
        log::prune(conn, T + 3_600 + log::KEEP, 100)? as i64,
        newer - old
    );
    assert_eq!(entries(conn)?.1, newer + 1);
    assert_eq!(marks(conn)?, [(newer, T + 3_600)]);
    Ok(())
}

/// The turns fold reads a thread's `items` entries after the seq its rows
/// are folded through. Such an entry stays, with every entry after it,
/// until the fold has passed it.
#[test]
fn an_items_entry_its_turns_are_not_folded_through_is_kept() -> Result<()> {
    let (_root, store) = store("mac")?;
    let conn = &store.conn;
    const T: i64 = 1_800_000_000;
    thread(conn, "a", "mac")?;
    let folded = log::head(conn)?.0;
    conn.execute(
        "INSERT INTO turns_through VALUES('a',?1,(SELECT generation FROM log_self))",
        [folded],
    )?;
    thread(conn, "b", "mac")?;
    conn.execute(
        "INSERT INTO items VALUES('a','i',json_object('kind','assistant','state','complete','text','x'),1)",
        [],
    )?;
    let unfolded: i64 = conn.query_row(
        "SELECT seq FROM log WHERE tbl='items' AND thread_id='a'",
        [],
        |row| row.get(0),
    )?;
    thread(conn, "c", "mac")?;
    log::mark(conn, T)?;

    log::prune(conn, T + log::KEEP, 100)?;
    assert_eq!(entries(conn)?.1, unfolded, "the fold still reads it");
    assert_eq!(log::prune(conn, T + log::KEEP, 100)?, 0);

    conn.execute("UPDATE turns_through SET through=?1", [unfolded])?;
    assert!(log::prune(conn, T + log::KEEP, 100)? > 0);
    assert_eq!(entries(conn)?.0, 0, "every entry was at or before the mark");
    assert_eq!(log::head(conn)?.0, log::head(conn)?.0.max(unfolded + 1));
    Ok(())
}

/// What one batch of `prune` costs on a log the size of a busy host's:
/// 6.5 M entries over 1,800 threads, each with a `turns_through` row.
/// `spread` gives every thread an entry in each 1,800, the worst case for
/// the per-thread index; `clustered` gives 20 threads the entries of each
/// 2,000, as a host with a few running threads writes them.
#[test]
#[ignore = "measures the store hold of a prune batch on a 6.5 M-entry log"]
fn pruning_a_large_log() -> Result<()> {
    const T: i64 = 1_800_000_000;
    for (shape, thread) in [
        ("spread", "i%1800"),
        ("clustered", "((i/2000)*13 + i%20)%1800"),
    ] {
        let (_root, store) = store("mac")?;
        let conn = &store.conn;
        let started = std::time::Instant::now();
        conn.execute_batch(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1800)
                INSERT INTO turns_through SELECT 'thread-'||i, 6500000, (SELECT generation FROM log_self) FROM n;
            WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<6500000)
                INSERT INTO log(tbl,key,thread_id,owned)
                SELECT CASE i%3 WHEN 0 THEN 'threads' ELSE 'items' END,
                    json_array('thread-'||({thread}), 'item-'||i),
                    CASE i%5 WHEN 0 THEN NULL ELSE 'thread-'||({thread}) END, i%7>0 FROM n;"
        ))?;
        conn.execute("INSERT INTO log_marks VALUES(6000000,?1)", [T])?;
        eprintln!(
            "large_log {shape} built entries=6500000 ms={}",
            started.elapsed().as_millis()
        );
        for batch in [500, 1_000, 2_000, 5_000, 20_000] {
            let mut holds = Vec::new();
            for _ in 0..20 {
                let began = std::time::Instant::now();
                let dropped = log::prune(conn, T + log::KEEP, batch)?;
                holds.push(began.elapsed().as_micros());
                assert_eq!(dropped as i64, batch);
            }
            holds.sort_unstable();
            eprintln!(
                "large_log {shape} prune batch={batch} median_us={} max_us={}",
                holds[holds.len() / 2],
                holds[holds.len() - 1]
            );
        }
    }
    Ok(())
}

#[test]
fn streaming_text_is_not_logged() -> Result<()> {
    let (_root, store) = store(OWNER)?;
    thread(&store.conn, MINE, OWNER)?;
    let logged = |conn: &Connection| -> Result<i64> {
        Ok(
            conn.query_row("SELECT count(*) FROM log WHERE tbl='items'", [], |row| {
                row.get(0)
            })?,
        )
    };
    store.conn.execute(
        "INSERT INTO items VALUES(?1,'live',json_object('kind','assistant','state','running','text','he'),1)",
        [MINE],
    )?;
    assert_eq!(logged(&store.conn)?, 1, "a running item's insert is logged");
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.text','hello') WHERE id='live'",
        [],
    )?;
    assert_eq!(logged(&store.conn)?, 1, "running text is not logged");
    store.conn.execute(
        "UPDATE items SET body=json_set(body,'$.state','complete') WHERE id='live'",
        [],
    )?;
    assert_eq!(logged(&store.conn)?, 2, "the finished item is logged");
    Ok(())
}

#[test]
fn a_batch_coalesces_rewrites_and_resumes_from_its_cursor() -> Result<()> {
    let (_root, store) = store(OWNER)?;
    thread(&store.conn, MINE, OWNER)?;
    let start = log::tail_batch(&store.conn, Seq(0), Scope::Owned, ALL)?.through;
    for n in 0..50 {
        store.conn.execute(
            "INSERT INTO requests VALUES('req',?1,json_object('n',?2)) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            params![MINE, n],
        )?;
    }
    let batch = log::tail_batch(&store.conn, start, Scope::Owned, ALL)?;
    assert_eq!(batch.entries.len(), 1);
    assert_eq!(
        batch.entries[0].row.as_ref().map(|row| row.get()),
        Some(r#"{"id":"req","thread_id":"11111111-1111-4111-8111-111111111111","body":{"n":49}}"#)
    );

    let mut cursor = start;
    let mut seen = 0;
    loop {
        let batch = log::tail_batch(
            &store.conn,
            cursor,
            Scope::Owned,
            Limits {
                rows: 7,
                bytes: usize::MAX,
            },
        )?;
        if batch.through == cursor {
            break;
        }
        assert!(batch.entries.len() <= 7);
        seen += batch.entries.len();
        cursor = batch.through;
    }
    assert_eq!(
        seen, 8,
        "50 rewrites in batches of 7 log rows coalesce to one entry per batch"
    );
    Ok(())
}

#[test]
#[ignore = "measures the log triggers' cost on a copy of a real store in $RIVER_PILOT_LOG_RIG"]
fn rig_trigger_cost() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var("RIVER_PILOT_LOG_RIG")?);
    let host = fs_err::read_to_string(root.join("remote-control-host-id"))?;
    let conn = Connection::open(root.join("threads.sqlite"))?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    let started = std::time::Instant::now();
    log::schema(&conn, host.trim())?;
    eprintln!("log schema on an existing store: {:?}", started.elapsed());
    let thread: String = conn.query_row(
        "SELECT id FROM threads WHERE json_extract(body,'$.host')=?1 LIMIT 1",
        [host.trim()],
        |row| row.get(0),
    )?;
    let inserts = |conn: &Connection| -> Result<std::time::Duration> {
        let started = std::time::Instant::now();
        let tx = conn.unchecked_transaction()?;
        for n in 0..10_000 {
            tx.execute(
                "INSERT INTO items VALUES(?1,?2,json_object('kind','assistant','state','complete','text','x'),?3)",
                params![thread, format!("rig-{n}"), -n],
            )?;
        }
        tx.rollback()?;
        Ok(started.elapsed())
    };
    for _ in 0..3 {
        let logged = inserts(&conn)?;
        for op in ["insert", "update", "rekey", "delete"] {
            conn.execute_batch(&format!("DROP TRIGGER log_items_{op}"))?;
        }
        let unlogged = inserts(&conn)?;
        log::schema(&conn, host.trim())?;
        eprintln!("10k item inserts: logged {logged:?}, unlogged {unlogged:?}");
    }
    Ok(())
}

/// The app tail mode on the data connection (`link::tail`).
mod tail {
    use std::{sync::Arc, time::Duration};

    use anyhow::{Context, Result};
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf},
        task::JoinHandle,
    };

    use crate::{
        app::{Core, Events, Install, NoopPlatform, State},
        config::Config,
        link::{
            Role,
            serve::{self, Broadcast, Clients, Feed},
            tail::{self, Live, Rebuilt},
            wire::{ClientId, DataMsg, Hello, Line, PROTOCOL, encode},
        },
        log::{Batch, Seq},
        store::Store,
    };

    const THREAD: &str = "11111111-1111-4111-8111-111111111111";
    const WAIT: Duration = Duration::from_secs(10);

    fn core(root: &std::path::Path) -> Result<(Core, Arc<Broadcast>)> {
        let broadcast = Arc::new(Broadcast::default());
        let core = Core::new(
            Arc::new(State::new(
                Install {
                    root: root.into(),
                    resource_dir: root.into(),
                    system_config_dir: root.into(),
                    version: "test-build".into(),
                },
                Store::open(root)?,
                Config::default(),
                None,
            )?),
            broadcast.clone(),
            Arc::new(NoopPlatform),
        );
        crate::store_lock::checkpoint_in_background(&core)?;
        Ok((core, broadcast))
    }

    struct App {
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
        serving: JoinHandle<Result<()>>,
    }

    impl App {
        async fn connect(core: &Core, broadcast: &Broadcast) -> Result<Self> {
            Self::connect_with(core, broadcast, true).await
        }

        async fn connect_with(
            core: &Core,
            broadcast: &Broadcast,
            skip_fork_items: bool,
        ) -> Result<Self> {
            let (client_end, daemon_end) = tokio::io::duplex(1 << 20);
            let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
            let hello = Hello {
                role: Role::Data,
                client: ClientId::fresh(),
                protocol: PROTOCOL,
                host: String::new(),
                name: String::new(),
                version: String::new(),
                instance: "i".into(),
                capabilities: vec![tail::TAIL.into()],
                link_level: crate::link::wire::LINK_LEVEL,
                shared: false,
                os: None,
                home: None,
            };
            let mut inbound = serve::Inbound::app();
            inbound.stale_reset = skip_fork_items;
            let events = broadcast.subscribe();
            let serving = {
                let core = core.clone();
                tokio::spawn(async move {
                    let lines = BufReader::new(daemon_read).lines();
                    serve::data(
                        lines,
                        daemon_write,
                        hello,
                        &core,
                        &Arc::new(Clients::default()),
                        &inbound,
                        events,
                        Feed::<fn(&str) -> bool>::Tail {
                            turns: false,
                            skip_fork_items,
                        },
                        || {},
                    )
                    .await
                })
            };
            let (client_read, writer) = tokio::io::split(client_end);
            let mut lines = BufReader::new(client_read).lines();
            lines.next_line().await?.context("the daemon's hello")?;
            Ok(Self {
                lines,
                writer,
                serving,
            })
        }

        async fn tail(&mut self, after: Seq, generation: &str) -> Result<()> {
            let line = encode(&Line::Msg(DataMsg::Tail {
                after,
                generation: generation.to_owned(),
            }));
            self.writer
                .write_all(format!("{line}\n").as_bytes())
                .await?;
            Ok(())
        }

        async fn next(&mut self) -> Result<DataMsg> {
            loop {
                let line = tokio::time::timeout(WAIT, self.lines.next_line())
                    .await
                    .context("waiting for a data line")??
                    .context("the data connection closed")?;
                if let Line::Msg(msg) = serde_json::from_str::<Line<DataMsg>>(&line)? {
                    return Ok(msg);
                }
            }
        }

        async fn batch(&mut self) -> Result<Batch> {
            loop {
                if let DataMsg::Batch(batch) = self.next().await? {
                    return Ok(batch);
                }
            }
        }

        fn close(self) {
            self.serving.abort();
        }
    }

    fn write(core: &Core, sql: &str) -> Result<()> {
        core.state.store.lock().conn.execute_batch(sql)?;
        Ok(())
    }

    fn running(core: &Core, text: &str) -> Result<()> {
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":THREAD,"item":{"id":"live","threadId":THREAD,"kind":"assistant","state":"running","text":text}}),
        )
    }

    /// The row of the item `running` streams.
    fn item(state: &str, text: &str) -> String {
        format!(
            "INSERT OR REPLACE INTO items(thread_id,id,body,seq) VALUES('{THREAD}','live',json_object('id','live','threadId','{THREAD}','kind','assistant','state','{state}','text','{text}'),1)"
        )
    }

    fn keys(batch: &Batch) -> Vec<(String, String)> {
        batch
            .entries
            .iter()
            .map(|entry| (entry.tbl.clone(), entry.key.clone()))
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_app_tails_from_its_bootstrap_and_resumes_after_a_reconnect() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let host = core.state.store.lock().host.clone();
        write(
            &core,
            &format!(
                "INSERT INTO threads VALUES('{THREAD}',json_object('id','{THREAD}','host','{host}'));
                INSERT INTO peer_inbox(recipient,body) VALUES('{THREAD}',json_object('id','pending'))"
            ),
        )?;
        let rows: Batch = serde_json::from_value(tail::rows(&core).await?)?;
        assert!(keys(&rows).contains(&("threads".into(), THREAD.into())));
        assert!(
            rows.entries.iter().any(|entry| entry.tbl == "peer_inbox"),
            "a pending inbox row, keyed by an integer, bootstraps"
        );
        let generation = rows.generation.clone();

        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(rows.through, &generation).await?;
        write(
            &core,
            &format!(
                "INSERT INTO requests VALUES('first','{THREAD}',json_object('state','active'))"
            ),
        )?;
        let first = app.batch().await?;
        assert_eq!(keys(&first), [("requests".to_owned(), "first".to_owned())]);
        write(
            &core,
            &format!(
                "UPDATE threads SET body=json_set(body,'$.title','Renamed','$.placement','retired') WHERE id='{THREAD}'"
            ),
        )?;
        let renamed = app.batch().await?;
        let entry = renamed
            .entries
            .iter()
            .find(|entry| entry.tbl == "threads" && entry.key == THREAD)
            .context("a thread update committed while the app is connected reaches it")?;
        let row: Value =
            serde_json::from_str(entry.row.as_ref().context("a thread tombstone")?.get())?;
        assert_eq!(
            (&row["body"]["title"], &row["body"]["placement"]),
            (&json!("Renamed"), &json!("retired"))
        );

        running(&core, "he")?;
        running(&core, "hello")?;
        let mut rebuilt = Rebuilt::default();
        let mut text = String::new();
        while text != "hello" {
            if let DataMsg::Live {
                thread,
                item,
                from,
                append,
                whole,
                rev,
            } = app.next().await?
            {
                let item = rebuilt
                    .apply(thread, item, from, append, whole, rev)
                    .context("a live frame that does not apply")?;
                text = item["text"].as_str().unwrap_or_default().to_owned();
            }
        }
        app.close();

        write(
            &core,
            &format!(
                "INSERT INTO requests VALUES('second','{THREAD}',json_object('state','active'))"
            ),
        )?;
        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(renamed.through, &generation).await?;
        let second = app.batch().await?;
        assert_eq!(
            keys(&second),
            [("requests".to_owned(), "second".to_owned())]
        );
        running(&core, "hello again")?;
        loop {
            if let DataMsg::Live { whole, append, .. } = app.next().await? {
                let whole: Value = serde_json::from_str(
                    whole
                        .context("a reconnect's first live frame is whole")?
                        .get(),
                )?;
                assert_eq!(whole["text"], "hello again");
                assert!(append.is_empty());
                break;
            }
        }

        app.tail(second.through, "another store").await?;
        loop {
            if matches!(app.next().await?, DataMsg::Rebase) {
                break;
            }
        }
        app.close();
        Ok(())
    }

    /// The log may drop its oldest entries. An app whose cursor is older
    /// than the oldest kept is told to rebase, as for another store, and
    /// one at the oldest kept entry is sent what follows.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cursor_older_than_the_oldest_kept_entry_is_told_to_rebase() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let host = core.state.store.lock().host.clone();
        write(
            &core,
            &format!(
                "INSERT INTO threads VALUES('{THREAD}',json_object('id','{THREAD}','host','{host}'))"
            ),
        )?;
        let rows: Batch = serde_json::from_value(tail::rows(&core).await?)?;
        for request in ["first", "second", "third"] {
            write(
                &core,
                &format!(
                    "INSERT INTO requests VALUES('{request}','{THREAD}',json_object('state','active'))"
                ),
            )?;
        }
        let oldest = rows.through.0 + 2;
        write(&core, &format!("DELETE FROM log WHERE seq<{oldest}"))?;

        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(rows.through, &rows.generation).await?;
        loop {
            match app.next().await? {
                DataMsg::Rebase => break,
                DataMsg::Batch(batch) => {
                    anyhow::bail!(
                        "a batch that passes over a dropped entry: {:?}",
                        keys(&batch)
                    )
                }
                _ => {}
            }
        }
        app.close();

        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(Seq(oldest - 1), &rows.generation).await?;
        assert_eq!(
            keys(&app.batch().await?),
            [
                ("requests".to_owned(), "second".to_owned()),
                ("requests".to_owned(), "third".to_owned())
            ]
        );
        app.close();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_event_reaches_the_app_after_the_rows_committed_before_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let host = core.state.store.lock().host.clone();
        write(
            &core,
            &format!(
                "INSERT INTO threads VALUES('{THREAD}',json_object('id','{THREAD}','host','{host}'))"
            ),
        )?;
        let rows: Batch = serde_json::from_value(tail::rows(&core).await?)?;
        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(rows.through, &rows.generation).await?;
        // The daemon reads the Tail line on its own task, and before it has,
        // the connection tails no rows and passes events straight on. A batch
        // after the Tail shows the tail has started.
        write(
            &core,
            &format!(
                "INSERT INTO requests VALUES('tailing','{THREAD}',json_object('state','active'))"
            ),
        )?;
        while !keys(&app.batch().await?).contains(&("requests".to_owned(), "tailing".to_owned())) {}
        for n in 0..50 {
            let key = format!("request-{n}");
            write(
                &core,
                &format!(
                    "INSERT INTO requests VALUES('{key}','{THREAD}',json_object('state','active'))"
                ),
            )?;
            broadcast.emit_from(
                "peer-host",
                "river-pilot-event",
                json!({"kind":"status","threadId":THREAD,"status":"idle","n":n}),
            )?;
            let mut row = false;
            loop {
                match app.next().await? {
                    DataMsg::Batch(batch) => {
                        row |= keys(&batch).contains(&("requests".to_owned(), key.clone()));
                    }
                    DataMsg::Event { name, payload } if name == "river-pilot-event" => {
                        let payload: Value = serde_json::from_str(payload.get())?;
                        if payload["n"] == n {
                            assert!(row, "peer status {n} overtook the row committed before it");
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        app.close();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_app_holds_this_hosts_rows_only() -> Result<()> {
        const PEER_THREAD: &str = "22222222-2222-4222-8222-222222222222";
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let host = core.state.store.lock().host.clone();
        write(
            &core,
            &format!(
                "INSERT INTO threads VALUES('{THREAD}',json_object('id','{THREAD}','host','{host}'));
                INSERT INTO threads VALUES('{PEER_THREAD}',json_object('id','{PEER_THREAD}','host','peer-host'))"
            ),
        )?;
        let rows: Batch = serde_json::from_value(tail::rows(&core).await?)?;
        let threads: Vec<String> = rows
            .entries
            .iter()
            .filter(|entry| entry.tbl == "threads")
            .map(|entry| entry.key.clone())
            .collect();
        assert_eq!(threads, [THREAD.to_owned()]);
        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(rows.through, &rows.generation).await?;
        write(
            &core,
            &format!(
                "UPDATE threads SET body=json_set(body,'$.title','peer') WHERE id='{PEER_THREAD}';
                UPDATE threads SET body=json_set(body,'$.title','mine') WHERE id='{THREAD}'"
            ),
        )?;
        let batch = app.batch().await?;
        assert_eq!(keys(&batch), [("threads".to_owned(), THREAD.to_owned())]);
        write(
            &core,
            &format!(
                "INSERT INTO queued_messages VALUES('second','{THREAD}','{{}}'); INSERT INTO queued_messages VALUES('first','{THREAD}','{{}}')"
            ),
        )?;
        let mut orders: Vec<(String, i64)> = Vec::new();
        while orders.len() < 2 {
            for entry in app.batch().await?.entries {
                let row: Value =
                    serde_json::from_str(entry.row.as_ref().context("a queued tombstone")?.get())?;
                orders.push((entry.key, row["rowid"].as_i64().unwrap_or_default()));
            }
        }
        assert!(orders.iter().all(|(_, order)| *order > 0), "{orders:?}");
        orders.sort_by_key(|(_, order)| *order);
        assert_eq!(
            orders
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            ["second", "first"],
            "a queued row carries its insertion order: {orders:?}"
        );
        let warp: crate::warps::Warp =
            serde_json::from_value(json!({"id":"peer-warp","name":"Peer warp","color":1}))?;
        core.state.store.lock().replica_put_warps(&[warp])?;
        let batch = app.batch().await?;
        assert_eq!(
            keys(&batch),
            [("warps".to_owned(), "peer-warp".to_owned())],
            "a peer's warp is a row the app holds, so it needs no event of its own"
        );
        app.close();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_running_row_is_followed_by_its_newest_live_copy_and_a_finished_one_by_none()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let rows: Batch = serde_json::from_value(tail::rows(&core).await?)?;
        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(rows.through, &rows.generation).await?;
        let host = core.state.store.lock().host.clone();
        write(
            &core,
            &format!(
                "INSERT INTO threads VALUES('{THREAD}',json_object('id','{THREAD}','host','{host}'))"
            ),
        )?;
        app.batch().await?;
        running(&core, "hello")?;
        loop {
            if matches!(app.next().await?, DataMsg::Live { .. }) {
                break;
            }
        }
        write(&core, &item("running", "he"))?;
        loop {
            match app.next().await? {
                DataMsg::Batch(batch) if keys(&batch).iter().any(|(tbl, _)| tbl == "items") => {
                    break;
                }
                DataMsg::Live { .. } => panic!("a live frame went before the batch it must follow"),
                _ => {}
            }
        }
        loop {
            if let DataMsg::Live { whole, .. } = app.next().await? {
                let whole: Value = serde_json::from_str(
                    whole.context("the copy after an older row is whole")?.get(),
                )?;
                assert_eq!(whole["text"], "hello");
                break;
            }
        }
        running(&core, "hello wor")?;
        write(&core, &item("complete", "hello world"))?;
        let mut finished = false;
        let quiet = tokio::time::Instant::now() + Duration::from_millis(500);
        while let Ok(msg) = tokio::time::timeout_at(quiet, app.next()).await {
            match msg? {
                DataMsg::Batch(batch) if keys(&batch).iter().any(|(tbl, _)| tbl == "items") => {
                    finished = true
                }
                DataMsg::Live { .. } if finished => {
                    panic!("a live frame followed its item's finished row")
                }
                _ => {}
            }
        }
        assert!(finished);
        app.close();
        Ok(())
    }

    /// A running frame sent before its item's finished row commits can
    /// still wait in the feed's queue when the read that carries the row
    /// returns. Here both land while the feed reads: the row settles the
    /// frame, so no live copy follows the finished row.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_running_frame_sent_while_the_feed_reads_its_finished_row_is_not_sent_after_it()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let host = core.state.store.lock().host.clone();
        write(
            &core,
            &format!(
                "INSERT INTO threads VALUES('{THREAD}',json_object('id','{THREAD}','host','{host}'))"
            ),
        )?;
        let rows: Batch = serde_json::from_value(tail::rows(&core).await?)?;
        let mut app = App::connect(&core, &broadcast).await?;
        app.tail(rows.through, &rows.generation).await?;
        write(&core, &item("running", "he"))?;
        while !keys(&app.batch().await?)
            .iter()
            .any(|(tbl, _)| tbl == "items")
        {}
        running(&core, "hello")?;
        while !matches!(app.next().await?, DataMsg::Live { .. }) {}

        // The first statement of the feed's next read sends the frame, then
        // commits the row, from whichever reader connection it runs on.
        let pending = Arc::new(parking_lot::Mutex::new(Some(core.clone())));
        core.state.reader.each(|reader| {
            let pending = pending.clone();
            reader.conn.progress_handler(
                1,
                Some(move || {
                    if let Some(core) = pending.lock().take() {
                        running(&core, "hello wor").expect("the frame goes");
                        write(&core, &item("complete", "hello world")).expect("the row commits");
                    }
                    false
                }),
            )?;
            Ok(())
        })?;
        write(
            &core,
            &format!(
                "INSERT INTO requests VALUES('read','{THREAD}',json_object('state','active'))"
            ),
        )?;
        loop {
            match app.next().await? {
                DataMsg::Batch(batch) if keys(&batch).iter().any(|(tbl, _)| tbl == "items") => {
                    break;
                }
                _ => {}
            }
        }
        assert!(
            pending.lock().is_none(),
            "the frame and row went during a read"
        );
        core.state
            .reader
            .each(|reader| Ok(reader.conn.progress_handler(0, None::<fn() -> bool>)?))?;

        // Frames go in order: another item's live copy comes after any the
        // earlier frame left behind.
        core.emit(
            "river-pilot-event",
            json!({"kind":"item","threadId":THREAD,"item":{"id":"other","threadId":THREAD,"kind":"assistant","state":"running","text":"next"}}),
        )?;
        loop {
            if let DataMsg::Live { item, .. } = app.next().await? {
                assert_eq!(
                    item, "other",
                    "a live frame followed its item's finished row"
                );
                break;
            }
        }
        app.close();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn this_hosts_change_to_a_peer_thread_reaches_the_app_as_an_event() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let host = core.state.store.lock().host.clone();
        let mut app = App::connect(&core, &broadcast).await?;
        core.emit(
            "river-pilot-event",
            json!({"kind":"thread","threadId":THREAD,"thread":{"id":THREAD,"host":host,"title":"mine"}}),
        )?;
        core.emit(
            "river-pilot-event",
            json!({"kind":"thread","threadId":"peer-thread","thread":{"id":"peer-thread","host":"peer-host","unread":false}}),
        )?;
        loop {
            if let DataMsg::Event { name, payload } = app.next().await?
                && name == "river-pilot-event"
            {
                let payload: Value = serde_json::from_str(payload.get())?;
                assert_eq!(
                    payload["threadId"], "peer-thread",
                    "this host's own thread goes as rows only"
                );
                assert_eq!(payload["thread"]["unread"], false);
                break;
            }
        }
        app.close();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peers_whole_activity_map_reaches_apps_as_its_threads_edit_totals() -> Result<()> {
        const PEER_THREAD: &str = "22222222-2222-4222-8222-222222222222";
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        core.state.store.lock().create(
            PEER_THREAD,
            "Peer",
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
        write(
            &core,
            &format!(
                "UPDATE threads SET body=json_set(body,'$.host','peer-host') WHERE id='{PEER_THREAD}'"
            ),
        )?;
        let mut heard = broadcast.subscribe();
        crate::replica::apply(
            &core,
            "peer-host",
            "river-pilot-activity",
            &json!({PEER_THREAD:{"edits":5},THREAD:{"edits":9}}),
        )?;
        let line: Value = serde_json::from_str(&tokio::time::timeout(WAIT, heard.recv()).await??)?;
        assert_eq!(line["from"], "peer-host");
        assert_eq!(line["event"], "river-pilot-event");
        assert_eq!(
            line["payload"],
            json!({"kind":"edit","threadId":PEER_THREAD,"activity":{"edits":5}})
        );
        assert!(
            heard.try_recv().is_err(),
            "a thread the peer does not own takes no totals from its map"
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_snapshot_keeps_the_tools_compacting_retry_and_inbox_a_peer_sent() -> Result<()> {
        const PEER_THREAD: &str = "33333333-3333-4333-8333-333333333333";
        let root = tempfile::tempdir()?;
        let (core, _broadcast) = core(root.path())?;
        core.state.store.lock().create(
            PEER_THREAD,
            "Peer",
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
        write(
            &core,
            &format!(
                "UPDATE threads SET body=json_set(body,'$.host','peer-host') WHERE id='{PEER_THREAD}'"
            ),
        )?;
        let retry = json!({"attempt":2,"maxAttempts":5,"retryAt":"2026-11-04T00:00:00Z","reason":"rate limited"});
        for event in [
            json!({"kind":"tools","threadId":PEER_THREAD,"running":["call-1"],"waiting":true}),
            json!({"kind":"compacting","threadId":PEER_THREAD,"compacting":true}),
            json!({"kind":"retry","threadId":PEER_THREAD,"retry":retry,"discarded":[]}),
            json!({"kind":"inbox","threadId":PEER_THREAD,"pending":2}),
        ] {
            crate::replica::apply(&core, "peer-host", "river-pilot-event", &event)?;
        }
        let thread = core.state.store.lock().thread(PEER_THREAD)?;
        crate::replica::apply(
            &core,
            "peer-host",
            "river-pilot-event",
            &json!({"kind":"thread","threadId":PEER_THREAD,"thread":thread}),
        )?;
        let snapshot = core.state.reader.lock().startup_snapshot()?;
        let thread = snapshot["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|thread| thread["id"] == PEER_THREAD)
            .context("the peer thread in the snapshot")?;
        assert_eq!(thread["runningTools"], json!(["call-1"]));
        assert_eq!(thread["waitingOnTools"], true);
        assert_eq!(thread["compacting"], true);
        assert_eq!(thread["retry"], retry);
        assert_eq!(
            snapshot["inboxPending"][PEER_THREAD], 2,
            "a later event for the thread leaves the owner's inbox count in the snapshot"
        );
        let thread = core.state.store.lock().thread(PEER_THREAD)?;
        crate::replica::apply_snapshot_to(
            &mut core.state.store.lock(),
            "peer-host",
            &json!({"threads":[thread],"warps":[],"queued":[],"inboxPending":{}}),
        )?;
        let snapshot = core.state.reader.lock().startup_snapshot()?;
        assert!(
            snapshot["inboxPending"].get(PEER_THREAD).is_none(),
            "a reconnect snapshot that lists no inbox count clears it: {}",
            snapshot["inboxPending"]
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_stream_reaches_the_app_as_events_with_deltas() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let mut app = App::connect(&core, &broadcast).await?;
        let mut text = String::new();
        for _ in 0..200 {
            text.push_str("word ");
            broadcast.emit_from(
                "peer-host",
                "river-pilot-event",
                json!({"kind":"item","threadId":THREAD,"item":{"id":"stream","threadId":THREAD,"kind":"assistant","state":"running","text":text}}),
            )?;
        }
        broadcast.emit_from(
            "peer-host",
            "river-pilot-event",
            json!({"kind":"compacting","threadId":THREAD,"compacting":true}),
        )?;
        let mut deltas = 0;
        loop {
            match app.next().await? {
                DataMsg::Delta { .. } => deltas += 1,
                DataMsg::Live { .. } => panic!("a peer's item went on the live lane"),
                DataMsg::Event { name, payload } if name == "river-pilot-event" => {
                    let payload: Value = serde_json::from_str(payload.get())?;
                    if payload["kind"] == "compacting" {
                        break;
                    }
                }
                _ => {}
            }
        }
        assert_eq!(
            deltas, 199,
            "every copy after the first is the text it gained"
        );
        app.close();
        Ok(())
    }

    #[test]
    fn an_app_that_stops_reading_closes_its_tail_instead_of_holding_every_event() {
        let mut out = tail::Outgoing::default();
        for n in 0..tail::QUEUED {
            out.push(None, n.to_string().into());
        }
        assert!(!out.overflowed());
        out.push(None, "one more".into());
        assert!(out.overflowed());
    }

    #[test]
    fn repeated_frames_queued_together_all_go_in_order() {
        let mut out = tail::Outgoing::default();
        for pending in ["0", "1", "0"] {
            out.push(None, pending.into());
        }
        let sent: Vec<Arc<str>> = std::iter::from_fn(|| out.pop()).collect();
        assert_eq!(sent, ["0".into(), "1".into(), "0".into()] as [Arc<str>; 3]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn passed_events_keep_only_the_newest_whole_state_frame() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let mut app = App::connect(&core, &broadcast).await?;
        let started = std::time::Instant::now();
        for n in 0..2_000 {
            core.emit("river-pilot-config", json!({"n": n}))?;
        }
        core.emit("river-pilot-warps", json!([]))?;
        core.emit("river-pilot-changed", json!("thread"))?;
        core.emit(
            "river-pilot-event",
            json!({"kind":"edit","threadId":THREAD,"activity":{"edits":3}}),
        )?;
        broadcast.emit_from("peer-host", "river-pilot-changed", json!(THREAD))?;
        for discarded in ["a", "b"] {
            broadcast.emit_from(
                "peer-host",
                "river-pilot-event",
                json!({"kind":"retry","threadId":THREAD,"discarded":[discarded]}),
            )?;
        }
        core.emit("river-pilot-error", json!("boom"))?;
        let mut configs = Vec::new();
        let mut activity = Value::Null;
        let mut errored = false;
        let mut peer_changed = Vec::new();
        let mut peer_events = Vec::new();
        // The newest copy goes last, once `SETTLE` has passed since the one
        // before it, so the reading goes on until it arrives.
        while !(errored
            && !activity.is_null()
            && peer_changed.len() == 1
            && peer_events.len() == 2
            && configs.last() == Some(&json!(1_999)))
        {
            match app.next().await? {
                DataMsg::Event { name, payload } if name == "river-pilot-config" => {
                    configs.push(serde_json::from_str::<Value>(payload.get())?["n"].clone());
                }
                DataMsg::Event { name, payload } if name == "river-pilot-activity" => {
                    activity =
                        serde_json::from_str::<Value>(payload.get())?[THREAD]["edits"].clone();
                }
                DataMsg::Event { name, payload } if name == "river-pilot-changed" => {
                    peer_changed.push(serde_json::from_str::<Value>(payload.get())?);
                }
                DataMsg::Event { name, payload } if name == "river-pilot-event" => {
                    peer_events.push(serde_json::from_str::<Value>(payload.get())?);
                }
                DataMsg::Event { name, .. } if name == "river-pilot-error" => errored = true,
                DataMsg::Event { name, .. } => panic!("{name} is a row now and must not pass"),
                _ => {}
            }
        }
        // Each copy that goes leaves at least `SETTLE` after the one before
        // it, however long the burst takes to reach the tail: so many
        // frames fit in the time it took, and the rest were dropped.
        let elapsed = started.elapsed();
        let most = 1 + elapsed.as_millis() / tail::SETTLE.as_millis();
        assert!(
            configs.len() as u128 <= most,
            "{} config frames in {elapsed:?}, at most {most}",
            configs.len()
        );
        assert!(
            configs
                .windows(2)
                .all(|pair| pair[0].as_u64() < pair[1].as_u64()),
            "config frames go oldest first: {configs:?}"
        );
        assert_eq!(activity, 3, "edit totals reach the window");
        assert_eq!(peer_changed, [json!(THREAD)], "only a peer's change passes");
        assert!(
            peer_events.iter().all(|event| event["kind"] == "retry"),
            "a local event is a row, a peer's passes unchanged: {peer_events:?}"
        );
        app.close();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_activity_frame_is_the_whole_map() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let mut app = App::connect(&core, &broadcast).await?;
        core.emit(
            "river-pilot-event",
            json!({"kind":"edit","threadId":"edited","activity":{"edits":2}}),
        )?;
        core.emit(
            "river-pilot-activity",
            json!({"edited":{"edits":1},"other":{"edits":5}}),
        )?;
        let mut last = Value::Null;
        while last.get("other").is_none() {
            if let DataMsg::Event { name, payload } = app.next().await?
                && name == "river-pilot-activity"
            {
                last = serde_json::from_str(payload.get())?;
            }
        }
        assert_eq!(
            last,
            json!({"edited":{"edits":2},"other":{"edits":5}}),
            "the store's map fills in every thread and a newer edit keeps its totals"
        );
        app.close();
        Ok(())
    }

    #[tokio::test]
    async fn a_tail_that_misses_broadcast_frames_closes_so_the_app_reconnects() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let mut app = App::connect(&core, &broadcast).await?;
        for n in 0..crate::link::serve::BROADCAST_CAPACITY * 2 {
            core.emit("river-pilot-config", json!({"n": n}))?;
        }
        let closed = loop {
            if let Err(error) = app.next().await {
                break error;
            }
        };
        assert!(
            format!("{closed:#}").contains("the data connection closed"),
            "the connection closes after a lag: {closed:#}"
        );
        Ok(())
    }

    #[test]
    fn a_running_item_that_ends_before_it_is_sent_leaves_nothing_to_send() {
        let mut live = Live::default();
        let item = |state: &str| {
            serde_json::value::to_raw_value(
                &json!({"kind":"item","threadId":THREAD,"item":{"id":"live","state":state,"text":"x"}}),
            )
            .expect("an item")
        };
        live.event(&item("running"));
        live.event(&item("complete"));
        assert!(!live.dirty());
        assert!(live.next_line().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fork_completion_notifies_current_tail_clients_with_stale_and_keeps_legacy_stream()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let source = {
            let mut store = core.state.store.lock();
            store.create(
                THREAD,
                "Source",
                crate::model::Workspace {
                    cwd: root.path().to_str().unwrap().into(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            for n in 0..10 {
                let id = format!("msg-{n}");
                store.event(&json!({
                    "kind": "modelItem",
                    "threadId": THREAD,
                    "item": {"type": "message", "id": id, "role": "user", "content": [{"type": "input_text", "text": id}]}
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": THREAD,
                    "item": {"id": id, "threadId": THREAD, "kind": "user", "text": id, "state": "complete"}
                }))?;
            }
            THREAD.to_owned()
        };
        let boot = tail::rows(&core).await?;
        let after = Seq(boot["through"].as_i64().context("bootstrap through")?);
        let generation = boot["generation"]
            .as_str()
            .context("generation")?
            .to_owned();

        let mut current = App::connect_with(&core, &broadcast, true).await?;
        let mut legacy = App::connect_with(&core, &broadcast, false).await?;
        current.tail(after, &generation).await?;
        legacy.tail(after, &generation).await?;

        let fork = crate::fork::execute(&core, source, None).await?;
        let _ = crate::action::await_setup(&core, &fork.id).await?;

        // Current client receives `river-pilot-transcript-stale`, never copied item rows or Rebase.
        loop {
            match current.next().await? {
                DataMsg::Batch(batch) => {
                    assert!(
                        !batch.entries.iter().any(|entry| {
                            entry.tbl == "items" && entry.thread.as_deref() == Some(&fork.id)
                        }),
                        "current tail client must not receive copied fork items"
                    );
                }
                DataMsg::Event { name, payload } if name == crate::peers::TRANSCRIPT_STALE => {
                    let value: Value = serde_json::from_str(payload.get())?;
                    assert_eq!(value["threads"], json!([fork.id]));
                    assert_eq!(value["inherited"], json!([]));
                    break;
                }
                DataMsg::Rebase => panic!("current tail client must not rebase on fork completion"),
                _ => {}
            }
        }

        // Legacy tail client (without `FORK_COPY_FILTER`) stays on the
        // unfiltered `log` item stream so it recovers identically across live,
        // reconnect, and daemon-rollback paths.
        let mut legacy_items = 0usize;
        while legacy_items < 10 {
            match legacy.next().await? {
                DataMsg::Batch(batch) => {
                    legacy_items += batch
                        .entries
                        .iter()
                        .filter(|entry| {
                            entry.tbl == "items" && entry.thread.as_deref() == Some(&fork.id)
                        })
                        .count();
                }
                DataMsg::Event { name, .. } if name == crate::peers::TRANSCRIPT_STALE => {
                    panic!("legacy tail client ignores transcript-stale");
                }
                _ => {}
            }
        }
        assert_eq!(legacy_items, 10);

        // History the fork no longer inherits is named, so a window drops it at once.
        // Its log row and marker commit together, as `settle_read_through`
        // writes them: two commits would let the tail read the row and pass
        // its seq before the marker that names it lands.
        {
            let mut store = core.state.store.lock();
            let tx = store.conn.write_transaction()?;
            crate::fork::record_inheritance_cleared_conn(&tx, &fork.id)?;
            tx.commit()?;
        }
        loop {
            if let DataMsg::Event { name, payload } = current.next().await?
                && name == crate::peers::TRANSCRIPT_STALE
            {
                let value: Value = serde_json::from_str(payload.get())?;
                assert_eq!(value["threads"], json!([fork.id]));
                assert_eq!(value["inherited"], json!([fork.id]));
                break;
            }
        }

        current.close();
        legacy.close();
        core.state.agent.shutdown();
        Ok(())
    }

    /// A reset of a peer's thread's inherited history (`peers::defer_open`)
    /// writes an unowned `log` row and its `fork_inheritance_cleared` marker.
    /// When another connection (as `fork::execute`'s copy does) commits an
    /// owned row right after the reset's first commit and a window reads
    /// through it, the window must still be told to drop the inherited pages:
    /// a marker committed after the window's cursor passed its seq is never
    /// replayed, live or on reconnect.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_that_reads_past_an_inherited_reset_still_hears_of_it() -> Result<()> {
        const OWNED: &str = "22222222-2222-4222-8222-222222222222";
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let workspace = crate::model::Workspace {
            cwd: root.path().to_str().unwrap().into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        let path = {
            let mut store = core.state.store.lock();
            store.create(THREAD, "A peer's thread", workspace.clone())?;
            let mut copy = store.thread(THREAD)?;
            copy.host = "remote-owner-host".into();
            store.save_thread(&copy)?;
            std::path::PathBuf::from(store.conn.path().context("the store's path")?)
        };
        let boot = tail::rows(&core).await?;
        let after = Seq(boot["through"].as_i64().context("bootstrap through")?);
        let generation = boot["generation"]
            .as_str()
            .context("generation")?
            .to_owned();
        let mut window = App::connect(&core, &broadcast).await?;
        window.tail(after, &generation).await?;

        // After the reset's first commit, commit an owned row on the store's
        // connection and hold the reset until the window has read through it.
        let mut reset = rusqlite::Connection::open(&path)?;
        reset.busy_timeout(WAIT)?;
        let (owned_tx, mut owned_rx) = tokio::sync::mpsc::unbounded_channel::<Result<Seq>>();
        let (read_tx, read_rx) = std::sync::mpsc::channel::<()>();
        let hook_core = core.clone();
        let hook_workspace = workspace.clone();
        let mut first = true;
        reset.wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _: i32| {
            if std::mem::take(&mut first) {
                let owned = (|| {
                    let mut store = hook_core.state.store.lock();
                    store.create(OWNED, "Owned", hook_workspace.clone())?;
                    crate::log::head(&store.conn)
                })();
                let _ = owned_tx.send(owned);
                let _ = read_rx.recv_timeout(WAIT);
            }
            Ok(())
        }))?;
        let resetting = tokio::task::spawn_blocking(move || {
            crate::fork::record_inheritance_cleared_conn(&reset, THREAD)
        });

        let mut inherited = false;
        let mut note = |msg: &DataMsg| -> Result<()> {
            if let DataMsg::Event { name, payload } = msg
                && name == crate::peers::TRANSCRIPT_STALE
            {
                let value: Value = serde_json::from_str(payload.get())?;
                inherited |= value["inherited"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == THREAD));
            }
            Ok(())
        };
        let owned = tokio::time::timeout(WAIT, owned_rx.recv())
            .await?
            .context("the owned write")??;
        loop {
            let msg = window.next().await?;
            note(&msg)?;
            if let DataMsg::Batch(batch) = msg
                && batch.through >= owned
            {
                break;
            }
        }
        read_tx.send(())?;
        resetting.await??;

        // A later owned write moves the window on; by its batch the window
        // must have heard of the reset.
        let later = {
            let mut store = core.state.store.lock();
            store.create("33333333-3333-4333-8333-333333333333", "Later", workspace)?;
            crate::log::head(&store.conn)?
        };
        loop {
            let msg = window.next().await?;
            note(&msg)?;
            if let DataMsg::Batch(batch) = msg
                && batch.through >= later
            {
                break;
            }
        }
        assert!(
            inherited,
            "the window must be told to drop {THREAD}'s inherited pages"
        );

        window.close();
        core.state.agent.shutdown();
        Ok(())
    }

    /// Regression: an older desktop without `FORK_COPY_FILTER` (even one that
    /// already advertised `TRANSCRIPT_STALE_REBUILD`) must never have its
    /// cursor advanced past unfiltered copied fork items while copying: an
    /// unrelated thread update committed mid-copy advances its cursor only
    /// alongside the copied items already written, so disconnecting before
    /// completion and reconnecting through a rollback reader (`skip_fork_items:
    /// false`, which ignores `fork_copy_log`) delivers every remaining copied
    /// item with zero gap.
    #[tokio::test(flavor = "multi_thread")]
    async fn legacy_tail_client_recovers_all_fork_items_when_reconnecting_after_missed_completion()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let source = {
            let mut store = core.state.store.lock();
            store.create(
                THREAD,
                "Source",
                crate::model::Workspace {
                    cwd: root.path().to_str().unwrap().into(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            for n in 0..10 {
                let id = format!("msg-{n}");
                store.event(&json!({
                    "kind": "modelItem",
                    "threadId": THREAD,
                    "item": {"type": "message", "id": id, "role": "user", "content": [{"type": "input_text", "text": id}]}
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": THREAD,
                    "item": {"id": id, "threadId": THREAD, "kind": "user", "text": id, "state": "complete"}
                }))?;
            }
            THREAD.to_owned()
        };

        // Place the fork (copying) so the older client observes it mid-copy.
        let prepared = {
            let mut store = core.state.store.lock();
            let mut prepared = store.prepare_fork(&source, None)?;
            let (a, g) = crate::team_sharing::tool::test_gate();
            store.place_fork(&mut prepared, (&a, &g))?;
            prepared
        };
        let fork_id = prepared.thread.id.clone();
        let boot = tail::rows(&core).await?;
        let start_cursor = Seq(boot["through"].as_i64().context("bootstrap through")?);
        let generation = boot["generation"]
            .as_str()
            .context("generation")?
            .to_owned();

        // Older client without `FORK_COPY_FILTER` connects during copying.
        // While copying is in progress, items are copied and an unrelated
        // thread update commits, advancing the client's saved cursor before it
        // disconnects ahead of fork completion.
        let mut legacy = App::connect_with(&core, &broadcast, false).await?;
        legacy.tail(start_cursor, &generation).await?;
        {
            let mut store = core.state.store.lock();
            store.fill_fork(&prepared)?;
            store.patch(json!({"id": THREAD, "title": "Unrelated mid-copy update"}))?;
        }
        let mut seen = Vec::new();
        let saved_cursor = loop {
            let batch = legacy.batch().await?;
            let mut saw_unrelated = false;
            for entry in batch.entries {
                if entry.tbl == "items" && entry.thread.as_deref() == Some(&fork_id) {
                    seen.push(entry.key);
                } else if entry.tbl == "threads"
                    && entry.key == THREAD
                    && entry
                        .row
                        .as_ref()
                        .is_some_and(|raw| raw.get().contains("Unrelated mid-copy update"))
                {
                    saw_unrelated = true;
                }
            }
            if saw_unrelated {
                break batch.through;
            }
        };
        // Because `skip_fork_items` is false for clients without `FORK_COPY_FILTER`,
        // advancing the cursor past the mid-copy commit delivered every copied item.
        assert_eq!(seen.len(), 10);
        legacy.close();

        // Fork completes AND receives a live message while disconnected.
        {
            let mut store = core.state.store.lock();
            let ready = store.set_setup(&fork_id, None)?;
            drop(store);
            crate::fork::announce(&core, &ready)?;
        }
        {
            let mut store = core.state.store.lock();
            store.event(&json!({
                "kind": "item",
                "threadId": fork_id,
                "item": {"id": "live-after", "threadId": fork_id, "kind": "user", "text": "live", "state": "complete"}
            }))?;
        }

        // Reconnect at `saved_cursor` through the unfiltered rollback reader:
        // zero copied items were skipped, and the post-fork live item arrives.
        let mut resumed = App::connect_with(&core, &broadcast, false).await?;
        resumed.tail(saved_cursor, &generation).await?;
        while seen.len() < 11 {
            if let DataMsg::Batch(batch) = resumed.next().await? {
                for entry in batch.entries {
                    if entry.tbl == "items" && entry.thread.as_deref() == Some(&fork_id) {
                        seen.push(entry.key);
                    }
                }
            }
        }
        assert_eq!(seen.len(), 11);

        resumed.close();
        core.state.agent.shutdown();
        Ok(())
    }

    /// Regression: after `tail::feed` skips an all-filtered batch of copied
    /// fork items, it must immediately resume the loop and re-arm the commit
    /// wakeup so a subsequent database-only commit with no broadcast reaches
    /// the client without stalling.
    #[tokio::test(flavor = "multi_thread")]
    async fn skipped_fork_item_batch_wakes_on_subsequent_db_only_commit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let source = {
            let mut store = core.state.store.lock();
            store.create(
                THREAD,
                "Source",
                crate::model::Workspace {
                    cwd: root.path().to_str().unwrap().into(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            for n in 0..5 {
                let id = format!("msg-{n}");
                store.event(&json!({
                    "kind": "modelItem",
                    "threadId": THREAD,
                    "item": {"type": "message", "id": id, "role": "user", "content": [{"type": "input_text", "text": id}]}
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": THREAD,
                    "item": {"id": id, "threadId": THREAD, "kind": "user", "text": id, "state": "complete"}
                }))?;
            }
            THREAD.to_owned()
        };

        let prepared = {
            let mut store = core.state.store.lock();
            let mut prepared = store.prepare_fork(&source, None)?;
            let (a, g) = crate::team_sharing::tool::test_gate();
            store.place_fork(&mut prepared, (&a, &g))?;
            prepared
        };
        let fork_id = prepared.thread.id.clone();

        let boot = tail::rows(&core).await?;
        let after = Seq(boot["through"].as_i64().context("bootstrap through")?);
        let generation = boot["generation"]
            .as_str()
            .context("generation")?
            .to_owned();

        let mut app = App::connect_with(&core, &broadcast, true).await?;
        app.tail(after, &generation).await?;

        // Copy only the fork's items (still `setup = Copying history`): every
        // entry in this batch is filtered out, leaving `next.entries` empty.
        core.state.store.lock().fill_fork(&prepared)?;
        // Let the tail task process the empty skipped batch and settle into `select!`.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Perform a pure database-only update with NO broadcast event.
        core.state
            .store
            .lock()
            .patch(json!({"id": THREAD, "title": "Renamed without broadcast"}))?;

        let batch = app.batch().await?;
        assert!(
            batch.entries.iter().any(|entry| {
                entry.tbl == "threads"
                    && entry.key == THREAD
                    && entry
                        .row
                        .as_ref()
                        .is_some_and(|raw| raw.get().contains("Renamed without broadcast"))
            }),
            "db-only commit after skipped fork-item batch must wake the tail immediately: {batch:?}"
        );
        assert!(
            !batch
                .entries
                .iter()
                .any(|entry| entry.tbl == "items" && entry.thread.as_deref() == Some(&fork_id)),
            "copied fork items must stay filtered"
        );

        app.close();
        core.state.agent.shutdown();
        Ok(())
    }

    /// Regression: a client advertising `FORK_COPY_FILTER` that disconnects
    /// before completion (missing any broadcast) and reconnects with its saved
    /// cursor must receive `river-pilot-transcript-stale` strictly BEFORE the
    /// batch advancing its cursor, and reconnecting after disconnecting between
    /// those two frames still delivers `river-pilot-transcript-stale` first.
    #[tokio::test(flavor = "multi_thread")]
    async fn rebuild_capable_tail_client_receives_transcript_stale_when_reconnecting_after_missed_completion()
    -> Result<()> {
        let root = tempfile::tempdir()?;
        let (core, broadcast) = core(root.path())?;
        let source = {
            let mut store = core.state.store.lock();
            store.create(
                THREAD,
                "Source",
                crate::model::Workspace {
                    cwd: root.path().to_str().unwrap().into(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            for n in 0..10 {
                let id = format!("msg-{n}");
                store.event(&json!({
                    "kind": "modelItem",
                    "threadId": THREAD,
                    "item": {"type": "message", "id": id, "role": "user", "content": [{"type": "input_text", "text": id}]}
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": THREAD,
                    "item": {"id": id, "threadId": THREAD, "kind": "user", "text": id, "state": "complete"}
                }))?;
            }
            THREAD.to_owned()
        };

        let prepared = {
            let mut store = core.state.store.lock();
            let mut prepared = store.prepare_fork(&source, None)?;
            let (a, g) = crate::team_sharing::tool::test_gate();
            store.place_fork(&mut prepared, (&a, &g))?;
            prepared
        };
        let fork_id = prepared.thread.id.clone();

        // Client saves its mid-copy cursor, then disconnects before completion.
        let boot = tail::rows(&core).await?;
        let saved_cursor = Seq(boot["through"].as_i64().context("bootstrap through")?);
        let generation = boot["generation"]
            .as_str()
            .context("generation")?
            .to_owned();

        // Fork completes and receives a live message while no client is connected.
        {
            let mut store = core.state.store.lock();
            store.fill_fork(&prepared)?;
            let _ = store.set_setup(&fork_id, None)?;
            store.event(&json!({
                "kind": "item",
                "threadId": fork_id,
                "item": {"id": "live-after", "threadId": fork_id, "kind": "user", "text": "live", "state": "complete"}
            }))?;
        }

        // Reconnect with `transcript_stale = true` at the saved mid-copy cursor:
        // `river-pilot-transcript-stale` must arrive strictly BEFORE the batch
        // that advances the client's persisted resume cursor past completion.
        let mut first = App::connect_with(&core, &broadcast, true).await?;
        first.tail(saved_cursor, &generation).await?;
        match first.next().await? {
            DataMsg::Event { name, payload } if name == crate::peers::TRANSCRIPT_STALE => {
                let value: Value = serde_json::from_str(payload.get())?;
                assert_eq!(value["threads"], json!([fork_id]));
            }
            other => panic!(
                "transcript-stale must arrive before any batch advancing the cursor, got {other:?}"
            ),
        }
        // Disconnect between `transcript-stale` and the batch: because the
        // batch did not advance the saved cursor yet, a second reconnect from
        // `saved_cursor` still delivers `transcript-stale` first, then the batch.
        first.close();

        let mut reconnected = App::connect_with(&core, &broadcast, true).await?;
        reconnected.tail(saved_cursor, &generation).await?;
        match reconnected.next().await? {
            DataMsg::Event { name, payload } if name == crate::peers::TRANSCRIPT_STALE => {
                let value: Value = serde_json::from_str(payload.get())?;
                assert_eq!(value["threads"], json!([fork_id]));
            }
            other => panic!("expected transcript-stale first on retry, got {other:?}"),
        }
        let batch = reconnected.batch().await?;
        let mut saw_live = false;
        for entry in &batch.entries {
            if entry.tbl == "items" && entry.thread.as_deref() == Some(&fork_id) {
                assert!(
                    entry.key.contains("live-after"),
                    "copied fork items must stay filtered on reconnect: {}",
                    entry.key
                );
                saw_live = true;
            }
        }
        assert!(saw_live, "live post-fork item still delivered in batch");

        reconnected.close();
        core.state.agent.shutdown();
        Ok(())
    }
}

/// What one phase of `index_costs` cost: its writes' durations and the
/// bytes it appended to the WAL, which nothing checkpoints meanwhile.
struct Cost {
    phase: &'static str,
    wal_bytes: u64,
    total_ms: f64,
    writes_ms: Vec<f64>,
}

impl Cost {
    fn percentile(&self, p: f64) -> f64 {
        let mut sorted = self.writes_ms.clone();
        sorted.sort_by(f64::total_cmp);
        sorted[((sorted.len() - 1) as f64 * p).round() as usize]
    }
}

const TURN_ITEMS: usize = 1500;
const STREAMED_UPDATES: usize = 300;

fn transcript_event(
    thread: &str,
    item: &str,
    kind: &str,
    state: &str,
    text: &str,
) -> serde_json::Value {
    serde_json::json!({"kind": "item", "threadId": thread, "item": {
        "id": item, "threadId": thread, "kind": kind, "state": state, "text": text
    }})
}

fn workspace() -> crate::model::Workspace {
    crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

/// A busy turn's writes to `thread`: `TURN_ITEMS` model messages of 1 KB
/// each with their transcript items, which a fork copies, and one
/// assistant item streamed `STREAMED_UPDATES` times.
fn busy_turn(store: &mut Store, thread: &str, times: &mut Vec<f64>) -> Result<()> {
    let text = "x".repeat(1024);
    for index in 0..TURN_ITEMS {
        let id = format!("item-{index}");
        let started = std::time::Instant::now();
        store.event(
            &serde_json::json!({"kind": "modelItem", "threadId": thread, "item": {
                "type": "message", "id": id, "role": "assistant",
                "content": [{"type": "output_text", "text": text}]
            }}),
        )?;
        store.event(&transcript_event(
            thread,
            &id,
            "assistant",
            "complete",
            &text,
        ))?;
        times.push(started.elapsed().as_secs_f64() * 1e3);
    }
    for update in 0..STREAMED_UPDATES {
        let started = std::time::Instant::now();
        store.event(&transcript_event(
            thread,
            "streamed",
            "assistant",
            "running",
            &text[..update % 1024],
        ))?;
        times.push(started.elapsed().as_secs_f64() * 1e3);
    }
    store.event(&transcript_event(
        thread,
        "streamed",
        "assistant",
        "complete",
        &text,
    ))?;
    Ok(())
}

/// Runs `work` and returns its cost: the WAL starts empty and nothing
/// checkpoints it until `work` returns.
fn measured(
    core: &crate::app::Core,
    phase: &'static str,
    work: impl FnOnce(&mut Vec<f64>) -> Result<()>,
) -> Result<Cost> {
    let wal = {
        let store = core.state.store.lock();
        store
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        let path: String = store.conn.query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |row| row.get(0),
        )?;
        std::path::PathBuf::from(format!("{path}-wal"))
    };
    let before = fs_err::metadata(&wal).map_or(0, |meta| meta.len());
    let mut writes_ms = Vec::new();
    let started = std::time::Instant::now();
    work(&mut writes_ms)?;
    let total_ms = started.elapsed().as_secs_f64() * 1e3;
    if writes_ms.is_empty() {
        writes_ms.push(total_ms);
    }
    Ok(Cost {
        phase,
        wal_bytes: fs_err::metadata(&wal)?.len() - before,
        total_ms,
        writes_ms,
    })
}

/// Every phase's cost on a fresh store, with `log_thread` or without it.
fn index_costs(indexed: bool, manifest: &serde_json::Value) -> Result<Vec<Cost>> {
    let (_root, core) = crate::session_tests::core()?;
    let thread = "33333333-3333-4333-8333-333333333333";
    {
        let mut store = core.state.store.lock();
        store.stop_wal_checkpointer();
        if !indexed {
            store.conn.execute("DROP INDEX log_thread", [])?;
        }
        log::watch_commits_only(&mut store.conn)?;
        store.create(thread, "Busy", workspace())?;
    }
    let turn = measured(&core, "busy turn", |times| {
        busy_turn(&mut core.state.store.lock(), thread, times)
    })?;
    let mut fork_id = String::new();
    let fork = measured(&core, "bulk fork", |_| {
        fork_id = core.state.store.lock().fork(thread, None)?.id;
        Ok(())
    })?;
    let import = measured(&core, "import", |_| {
        core.state
            .store
            .lock()
            .import_thread(manifest, "h1", "Laptop")?;
        Ok(())
    })?;
    core.state.store.lock().mark_deleted(&fork_id)?;
    let purge = measured(&core, "purge", |_| {
        anyhow::ensure!(
            crate::purge::purge(&core, &fork_id, usize::MAX)?,
            "the purge finished"
        );
        Ok(())
    })?;
    core.state.agent.shutdown();
    Ok(vec![turn, fork, import, purge])
}

/// `log_thread` costs writers little: with it, every phase appends at most
/// half again the WAL bytes it appends without it. Each is measured once, on
/// a store of its own whose WAL every phase truncates first, after the source
/// thread's busy turn has warmed the process's write path. Purge batches end
/// on rows and bytes alone, not on `purge::BATCH_TIME`, so the purge's
/// batches no longer depend on how loaded the machine is. The report lists
/// each phase's WAL bytes and write latencies for both, the latencies for
/// information only.
#[tokio::test]
async fn the_per_thread_log_index_adds_little_to_writes() -> Result<()> {
    crate::purge::BATCH_TIME_ON_THIS_THREAD.set(Some(std::time::Duration::MAX));
    let source_root = tempfile::tempdir()?;
    let mut source = Store::open(source_root.path())?;
    let imported = "44444444-4444-4444-8444-444444444444";
    source.create(imported, "Imported", workspace())?;
    busy_turn(&mut source, imported, &mut Vec::new())?;
    let manifest = source.manifest(imported)?;

    let without = index_costs(false, &manifest)?;
    let with = index_costs(true, &manifest)?;
    let mut report = String::from(
        "phase | WAL KiB without | with | ratio | p50 ms without | with | p99 ms without | with | total ms without | with\n",
    );
    for (bare, indexed) in without.iter().zip(&with) {
        report.push_str(&format!(
            "{} | {} | {} | {:.2} | {:.3} | {:.3} | {:.3} | {:.3} | {:.0} | {:.0}\n",
            bare.phase,
            bare.wal_bytes / 1024,
            indexed.wal_bytes / 1024,
            indexed.wal_bytes as f64 / bare.wal_bytes.max(1) as f64,
            bare.percentile(0.5),
            indexed.percentile(0.5),
            bare.percentile(0.99),
            indexed.percentile(0.99),
            bare.total_ms,
            indexed.total_ms,
        ));
    }
    eprintln!("{report}");
    for (bare, indexed) in without.iter().zip(&with) {
        assert!(
            indexed.wal_bytes <= bare.wal_bytes * 3 / 2 + 64 * 1024,
            "{} appends too much more to the WAL with log_thread:\n{report}",
            bare.phase
        );
    }
    Ok(())
}

#[test]
fn log_latest_backfill_discards_stale_chunk_after_forget_and_prune_cleans_tables() -> Result<()> {
    let (_root, mut store) = store("host-a")?;
    let t1 = "11111111-1111-4111-8111-111111111111";
    let t2 = "22222222-2222-4222-8222-222222222222";
    store.create(t1, "One", workspace())?;
    store.create(t2, "Two", workspace())?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'i1', json_object('kind','assistant','state','complete','text','hi'), 1)",
        [t1],
    )?;

    // Reset backfill marker to simulate an in-progress upgrade scan.
    store.conn.execute_batch(
        "DELETE FROM log_threads_latest;
         DELETE FROM log_items_latest;",
    )?;
    store.conn.execute(
        "INSERT INTO maintenance(task, through, done) VALUES(?1, 0, 0)
         ON CONFLICT(task) DO UPDATE SET through=0, done=0",
        rusqlite::params![log::LOG_LATEST_BACKFILL],
    )?;

    // Read a chunk from the old generation, then run log::forget() BEFORE applying it.
    let reader = store.archive_reader()?;
    let stale_chunk = log::read_latest_backfill_chunk(
        &reader.conn,
        None,
        100,
        std::time::Duration::from_secs(1),
    )?
    .expect("chunk from old generation");
    log::forget(&store.conn)?;
    assert!(log::latest_backfill_done(&store.conn)?);
    // Applying the stale chunk must be a no-op and must not resurrect pre-forget entries.
    assert!(log::apply_latest_backfill_chunk(
        &mut store.conn,
        &stale_chunk
    )?);
    let threads_count: i64 =
        store
            .conn
            .query_row("SELECT count(*) FROM log_threads_latest", [], |r| r.get(0))?;
    let items_count: i64 =
        store
            .conn
            .query_row("SELECT count(*) FROM log_items_latest", [], |r| r.get(0))?;
    assert_eq!(threads_count, 0);
    assert_eq!(items_count, 0);

    // New writes after forget populate log_threads_latest/log_items_latest, and prune removes aged rows.
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.title','After forget') WHERE id=?1",
        [t1],
    )?;
    store.conn.execute(
        "INSERT INTO items(thread_id, id, body, seq) VALUES(?1, 'i2', json_object('kind','assistant','state','complete','text','after'), 2)",
        [t1],
    )?;
    let t_before: i64 =
        store
            .conn
            .query_row("SELECT count(*) FROM log_threads_latest", [], |r| r.get(0))?;
    let i_before: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log_items_latest", [], |r| r.get(0))?;
    assert_eq!(t_before, 1);
    assert_eq!(i_before, 1);

    let mark_time = 1_700_000_000_i64;
    log::mark(&store.conn, mark_time)?;
    let pruned = log::prune(&store.conn, mark_time + log::KEEP + 60, 100)?;
    assert!(pruned >= 2);
    let t_after: i64 =
        store
            .conn
            .query_row("SELECT count(*) FROM log_threads_latest", [], |r| r.get(0))?;
    let i_after: i64 = store
        .conn
        .query_row("SELECT count(*) FROM log_items_latest", [], |r| r.get(0))?;
    assert_eq!(t_after, 0);
    assert_eq!(i_after, 0);
    Ok(())
}
