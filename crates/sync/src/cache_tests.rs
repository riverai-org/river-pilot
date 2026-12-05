use std::time::Instant;

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    cache::{BODIES, BOUNDARY, BY_VIEW, COLDEST, Cache, Level, OLDEST, UNSEEN},
    wire::{Body, Chunk, Entry},
};

fn entry(seq: i64, tbl: &str, key: String, row: Option<Value>) -> Result<Entry> {
    Ok(serde_json::from_value(
        json!({"seq": seq, "tbl": tbl, "key": key, "row": row}),
    )?)
}

fn thread(seq: i64, id: &str, position: i64, placement: &str) -> Result<Entry> {
    let (placement, status) = match placement {
        "waiting" => ("active", "waiting"),
        placement => (placement, "idle"),
    };
    let body = json!({"id": id, "position": position, "placement": placement, "status": status});
    entry(
        seq,
        "directory",
        id.to_owned(),
        Some(json!({"id": id, "body": body})),
    )
}

fn turn(seq: i64, id: &str, at: i64, bytes: usize) -> Result<Entry> {
    let row =
        json!({"thread_id": id, "seq": at, "through": at, "items": 1, "body": "t".repeat(bytes)});
    entry(seq, "turns", json!([id, at]).to_string(), Some(row))
}

fn gone(seq: i64, id: &str, at: i64) -> Result<Entry> {
    entry(seq, "turns", json!([id, at]).to_string(), None)
}

fn open(dir: &tempfile::TempDir) -> Result<Cache> {
    Cache::open(&dir.path().join("cache.sqlite"), "host", 1 << 30, 3)
}

fn keys(cache: &Cache, tbl: &str) -> Result<Vec<String>> {
    Ok(cache
        .rows(tbl)?
        .into_iter()
        .map(|(key, _, _)| key)
        .collect())
}

fn key(id: &str, at: i64) -> String {
    json!([id, at]).to_string()
}

/// Two wanted threads with four turns each, `a` viewed before `b`, and
/// a third listed thread that needs the user.
fn filled(dir: &tempfile::TempDir) -> Result<Cache> {
    let mut cache = open(dir)?;
    let write = cache.write()?;
    for (now, id) in ["a", "b"].into_iter().enumerate() {
        let now = i64::try_from(now)?;
        write.view(id, now, 10)?;
        write.put(&thread(1, id, now, "active")?)?;
        write.cover(id, 0)?;
        for at in 1..=4 {
            write.put(&turn(1, id, at * 10, 1000)?)?;
        }
    }
    write.put(&thread(1, "c", 5, "waiting")?)?;
    write.commit()?;
    Ok(cache)
}

#[test]
fn eviction_drops_turns_outside_the_window_then_shrinks_the_working_set() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;

    cache.set_budget(cache.held()? - 1)?;
    assert_eq!(cache.rows("turns")?.len(), 7);
    assert!(!keys(&cache, "turns")?.contains(&key("a", 10)));
    assert_eq!(cache.wanted()?[1].held_from, Some(11));

    cache.set_budget(cache.held()? - 2000)?;
    assert_eq!(cache.rows("turns")?.len(), 5);
    assert_eq!(cache.meta()?.window, 2);

    cache.set_budget(cache.held()? - 4000)?;
    let wanted: Vec<String> = cache.wanted()?.into_iter().map(|w| w.id).collect();
    assert_eq!(wanted, ["b"]);
    assert_eq!(cache.meta()?.window, 1);

    cache.set_budget(cache.held()? - 1)?;
    assert!(cache.wanted()?.is_empty());
    assert!(!cache.meta()?.paged);

    cache.set_budget(cache.held()? - 1)?;
    assert_eq!(keys(&cache, "directory")?, ["b", "c"]);
    assert!(cache.meta()?.paged);

    cache.set_budget(cache.held()? - 1)?;
    assert_eq!(keys(&cache, "directory")?, ["c"]);
    Ok(())
}

#[test]
fn a_write_over_the_budget_evicts_before_it_commits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let budget = cache.held()?;
    cache.set_budget(budget)?;
    let write = cache.write()?;
    write.put(&turn(2, "b", 50, 3000)?)?;
    write.commit()?;
    assert!(cache.held()? <= budget);
    assert!(keys(&cache, "turns")?.contains(&key("b", 50)));
    assert!(!keys(&cache, "turns")?.contains(&key("a", 10)));
    assert_eq!(cache.meta()?.window, 3);
    Ok(())
}

#[test]
fn an_older_entry_never_replaces_a_newer_row() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let write = cache.write()?;
    write.put(&thread(0, "a", 99, "active")?)?;
    write.put(&gone(1, "a", 40)?)?;
    write.put(&turn(5, "a", 30, 10)?)?;
    write.put(&gone(6, "a", 20)?)?;
    write.commit()?;
    let rows = cache.rows("turns")?;
    let seq = |at| {
        let key = key("a", at);
        rows.iter()
            .find(|(k, _, _)| *k == key)
            .map(|(_, seq, _)| *seq)
    };
    assert_eq!(seq(40), Some(1));
    assert_eq!(seq(30), Some(5));
    assert_eq!(seq(20), None);
    assert!(cache.rows("directory")?[0].2.contains(r#""position":0"#));
    Ok(())
}

#[test]
fn a_turn_outside_what_is_held_is_not_kept() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = open(&dir)?;
    let write = cache.write()?;
    write.view("a", 0, 10)?;
    write.cover("a", 20)?;
    write.put(&turn(2, "a", 10, 10)?)?;
    write.put(&turn(2, "a", 20, 10)?)?;
    write.put(&turn(2, "c", 30, 10)?)?;
    write.commit()?;
    assert_eq!(keys(&cache, "turns")?, [key("a", 20)]);
    Ok(())
}

#[test]
fn a_retired_thread_drops_everything_it_held() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let write = cache.write()?;
    write.put(&thread(2, "a", 0, "retired")?)?;
    write.put(&entry(2, "directory", "b".to_owned(), None)?)?;
    write.commit()?;
    assert_eq!(keys(&cache, "directory")?, ["c"]);
    assert!(keys(&cache, "turns")?.is_empty());
    assert!(cache.wanted()?.is_empty());
    Ok(())
}

#[test]
fn wanting_past_the_most_drops_the_least_recently_viewed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let write = cache.write()?;
    write.view("c", 2, 2)?;
    write.commit()?;
    let wanted: Vec<String> = cache.wanted()?.into_iter().map(|w| w.id).collect();
    assert_eq!(wanted, ["c", "b"]);
    assert!(!keys(&cache, "turns")?.contains(&key("a", 10)));
    let write = cache.write()?;
    write.view("a", 3, 2)?;
    write.commit()?;
    assert_eq!(cache.wanted()?[0].held_from, None);
    Ok(())
}

#[test]
fn held_bytes_follow_every_insert_update_and_delete() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let sum = |cache: &Cache| -> Result<i64> {
        let mut bytes = 0;
        for tbl in ["directory", "turns"] {
            for (key, _, body) in cache.rows(tbl)? {
                bytes += i64::try_from(key.len() + body.len())?;
            }
        }
        Ok(bytes)
    };
    assert_eq!(cache.held()?, sum(&cache)?);
    let write = cache.write()?;
    write.put(&turn(2, "a", 30, 5000)?)?;
    write.put(&gone(2, "b", 10)?)?;
    write.view("c", 3, 1)?;
    write.commit()?;
    assert_eq!(cache.held()?, sum(&cache)?);
    Ok(())
}

#[test]
fn another_endpoint_wipes_the_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    drop(filled(&dir)?);
    assert!(open(&dir)?.held()? > 0);
    let other = Cache::open(&dir.path().join("cache.sqlite"), "another host", 1 << 30, 3)?;
    assert_eq!(other.held()?, 0);
    assert!(other.wanted()?.is_empty());
    Ok(())
}

#[test]
fn a_deleted_row_stays_deleted_against_older_and_equal_entries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let write = cache.write()?;
    write.put(&turn(5, "a", 30, 10)?)?;
    write.put(&gone(6, "a", 30)?)?;
    write.put(&turn(5, "a", 30, 10)?)?;
    write.put(&turn(6, "a", 30, 10)?)?;
    write.put(&thread(7, "c", 5, "retired")?)?;
    write.put(&thread(7, "c", 5, "active")?)?;
    write.commit()?;
    drop(cache);

    let mut cache = open(&dir)?;
    let write = cache.write()?;
    write.put(&turn(6, "a", 30, 10)?)?;
    write.put(&thread(6, "c", 5, "active")?)?;
    write.commit()?;
    assert!(!keys(&cache, "turns")?.contains(&key("a", 30)));
    assert_eq!(keys(&cache, "directory")?, ["a", "b"]);

    let write = cache.write()?;
    write.put(&turn(7, "a", 30, 10)?)?;
    write.put(&thread(8, "c", 5, "active")?)?;
    write.commit()?;
    assert!(keys(&cache, "turns")?.contains(&key("a", 30)));
    assert_eq!(keys(&cache, "directory")?, ["a", "b", "c"]);
    Ok(())
}

#[test]
fn nothing_older_than_the_floor_applies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let write = cache.write()?;
    write.put(&gone(6, "a", 30)?)?;
    write.floor(10)?;
    write.floor(8)?;
    write.put(&turn(9, "a", 30, 10)?)?;
    write.put(&turn(9, "b", 50, 10)?)?;
    write.put(&thread(9, "d", 7, "active")?)?;
    write.commit()?;
    assert!(!keys(&cache, "turns")?.contains(&key("a", 30)));
    assert!(!keys(&cache, "turns")?.contains(&key("b", 50)));
    assert!(!keys(&cache, "directory")?.contains(&"d".to_owned()));

    let write = cache.write()?;
    write.put(&turn(10, "a", 30, 10)?)?;
    write.commit()?;
    assert!(keys(&cache, "turns")?.contains(&key("a", 30)));
    Ok(())
}

#[test]
fn a_file_of_another_version_is_recreated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cache.sqlite");
    let old = rusqlite::Connection::open(&path)?;
    old.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value);
            INSERT INTO meta VALUES('partition', 'host v0');
            CREATE TABLE rows(key TEXT PRIMARY KEY);
            CREATE TRIGGER rows_added AFTER INSERT ON rows BEGIN SELECT 1; END;",
    )?;
    drop(old);
    drop(filled(&dir)?);
    let cache = open(&dir)?;
    assert_eq!(keys(&cache, "directory")?, ["a", "b", "c"]);
    assert_eq!(cache.rows("turns")?.len(), 8);
    Ok(())
}

#[test]
fn a_file_written_by_the_first_version_is_recreated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cache.sqlite");
    let old = rusqlite::Connection::open(&path)?;
    old.execute_batch(
        "PRAGMA auto_vacuum = INCREMENTAL;
            CREATE TABLE meta(key TEXT PRIMARY KEY, value);
            INSERT INTO meta VALUES('partition', 'host v1');
            CREATE TABLE rows(tbl TEXT NOT NULL, key TEXT NOT NULL, thread TEXT NOT NULL,
                pos INTEGER NOT NULL, seq INTEGER NOT NULL, bytes INTEGER NOT NULL,
                body TEXT NOT NULL, PRIMARY KEY(tbl, key));
            INSERT INTO rows VALUES('directory', 'old', 'old', 0, 1, 10, '{}');
            CREATE TABLE threads(id TEXT PRIMARY KEY, viewed INTEGER NOT NULL,
                wanted INTEGER NOT NULL, held_from INTEGER);
            CREATE TABLE held(bytes INTEGER NOT NULL);
            INSERT INTO held VALUES(10);",
    )?;
    drop(old);
    let cache = filled(&dir)?;
    assert_eq!(keys(&cache, "directory")?, ["a", "b", "c"]);
    assert_eq!(cache.rows("turns")?.len(), 8);
    Ok(())
}

#[test]
fn a_file_without_incremental_vacuum_is_recreated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cache.sqlite");
    let old = rusqlite::Connection::open(&path)?;
    old.execute_batch("CREATE TABLE stray(x); INSERT INTO stray VALUES(1);")?;
    drop(old);
    drop(filled(&dir)?);
    let conn = rusqlite::Connection::open(&path)?;
    let mode: i64 = conn.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    assert_eq!(mode, 2);
    let stray: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name = 'stray'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(stray, 0);
    Ok(())
}

#[test]
fn eviction_reads_through_indexes_and_sorts_nothing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    drop(filled(&dir)?);
    let conn = rusqlite::Connection::open(dir.path().join("cache.sqlite"))?;
    for query in [BODIES, BY_VIEW, BOUNDARY, OLDEST, COLDEST, UNSEEN] {
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))?
            .query_map(
                rusqlite::params_from_iter(["a", "1"].iter().take(query.matches('?').count())),
                |row| row.get(3),
            )?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            !plan.iter().any(|step| step.contains("TEMP B-TREE")),
            "{query} sorts: {plan:?}"
        );
        assert!(
            plan.iter()
                .all(|step| !step.starts_with("SCAN") || step.contains("INDEX")),
            "{query} scans a table: {plan:?}"
        );
    }
    Ok(())
}

fn file_bytes(dir: &tempfile::TempDir) -> Result<u64> {
    let mut bytes = 0;
    for name in ["cache.sqlite", "cache.sqlite-wal"] {
        if let Ok(meta) = fs_err::metadata(dir.path().join(name)) {
            bytes += meta.len();
        }
    }
    Ok(bytes)
}

#[test]
fn the_file_stays_near_the_budget_through_churn_and_a_cut() -> Result<()> {
    const MB: i64 = 1 << 20;
    let dir = tempfile::tempdir()?;
    let mut cache = Cache::open(&dir.path().join("cache.sqlite"), "host", 8 * MB, 3)?;
    let limit = |budget: i64| u64::try_from(budget + budget / 4 + 16 * MB);
    let mut seq = 0;
    for round in 0..96 {
        if round == 64 {
            cache.set_budget(2 * MB)?;
            assert!(file_bytes(&dir)? <= limit(2 * MB)?);
        }
        let write = cache.write()?;
        for _ in 0..30 {
            seq += 1;
            let mut row = thread(seq, &format!("t{seq}"), seq, "active")?;
            let body = json!({"id": seq, "body": {"position": seq, "title": "x".repeat(20_000)}});
            row.row = Some(serde_json::value::to_raw_value(&body)?);
            write.put(&row)?;
        }
        write.commit()?;
        let budget = cache.budget();
        assert!(cache.held()? <= budget);
        assert!(
            file_bytes(&dir)? <= limit(budget)?,
            "round {round}: {} bytes on disk for a budget of {budget}",
            file_bytes(&dir)?
        );
    }
    Ok(())
}

#[test]
#[ignore = "a measurement: cargo test -- --ignored --nocapture eviction_cost"]
fn eviction_cost_on_a_large_cache() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = Cache::open(&dir.path().join("cache.sqlite"), "host", 1 << 40, 3)?;
    let write = cache.write()?;
    for n in 0..100_000 {
        write.put(&thread(1, &format!("t{n}"), n, "active")?)?;
    }
    for n in 0..30 {
        let id = format!("t{n}");
        write.view(&id, n, 30)?;
        write.cover(&id, 0)?;
        for at in 0..2_000 {
            write.put(&turn(1, &id, at, 800)?)?;
        }
    }
    write.commit()?;
    let held = cache.held()?;
    for (step, budget) in [
        ("turns outside the window", held - 1),
        ("window narrowing", held - 30 * 1_997 * 850),
        ("directory", 10 << 20),
    ] {
        let started = Instant::now();
        cache.set_budget(budget)?;
        println!(
            "{step}: {:?} to evict down to {budget} bytes",
            started.elapsed()
        );
    }
    let started = Instant::now();
    let write = cache.write()?;
    write.put(&thread(2, "new", -1, "active")?)?;
    write.commit()?;
    println!("one over-budget write: {:?}", started.elapsed());
    Ok(())
}

#[test]
fn a_narrowed_window_survives_reopening() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    cache.set_budget(cache.held()? - 3000)?;
    let narrowed = cache.meta()?.window;
    ensure!(narrowed < 3, "the window did not narrow: {narrowed}");
    let budget = cache.budget();
    drop(cache);
    let cache = Cache::open(&dir.path().join("cache.sqlite"), "host", budget, 3)?;
    ensure!(
        cache.meta()?.window == narrowed,
        "reopening reset the window to {}",
        cache.meta()?.window
    );
    Ok(())
}

#[test]
fn a_smaller_window_on_reopen_wins_over_the_narrowed_one() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    cache.set_budget(cache.held()? - 3000)?;
    ensure!(
        cache.meta()?.window == 2,
        "the window narrowed to {}",
        cache.meta()?.window
    );
    let budget = cache.budget();
    drop(cache);
    let cache = Cache::open(&dir.path().join("cache.sqlite"), "host", budget, 1)?;
    ensure!(
        cache.meta()?.window == 1,
        "reopening with 1 reports {}",
        cache.meta()?.window
    );
    Ok(())
}

#[test]
fn viewing_a_thread_marks_only_its_directory_row() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let write = cache.write()?;
    write.view("a", 50, 10)?;
    write.commit()?;
    let conn = rusqlite::Connection::open(dir.path().join("cache.sqlite"))?;
    let viewed: Vec<(String, i64)> = conn
        .prepare("SELECT tbl, viewed FROM rows WHERE thread = 'a'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    ensure!(viewed.len() > 1, "thread a holds no turns: {viewed:?}");
    for (tbl, at) in &viewed {
        let expected = if tbl == "directory" { 50 } else { 0 };
        ensure!(
            *at == expected,
            "a {tbl} row of a was marked viewed at {at}"
        );
    }
    Ok(())
}

/// The `len` bytes of `whole` from `offset`, as the host serves them.
const DIGITS: &str = "0123456789";

/// MOVE
fn piece(whole: &str, offset: usize, len: usize) -> Chunk {
    let end = offset + len;
    let hash = json!(hex::encode(Sha256::digest(whole.as_bytes()))).to_string();
    Chunk {
        thread: "a".to_owned(),
        item: "i".to_owned(),
        bytes: i64::try_from(whole.len()).expect("a short part"),
        offset: i64::try_from(offset).expect("a short part"),
        text: whole[offset..end].to_owned(),
        next: (end < whole.len()).then_some(i64::try_from(end).expect("a short part")),
        hash: Some(serde_json::value::RawValue::from_string(hash).expect("a JSON string")),
    }
}

fn without_hash(chunk: Chunk) -> Chunk {
    Chunk {
        hash: None,
        ..chunk
    }
}

fn body(thread: &str, row: i64, item: &str, part: &str) -> Body {
    Body {
        thread: thread.to_owned(),
        row,
        item: item.to_owned(),
        part: part.to_owned(),
    }
}

fn bodies(cache: &Cache) -> Result<Vec<(String, String)>> {
    Ok(cache
        .rows("body")?
        .into_iter()
        .map(|(key, _, text)| (key, text))
        .collect())
}

#[test]
fn bodies_go_first_and_tool_output_before_full_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let (output, text) = (body("a", 40, "i", "output"), body("a", 40, "i", "text"));
    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.want_body(&text, Level::Full)?;
    write.body(&output, &piece(&"o".repeat(3000), 0, 3000))?;
    write.body(&text, &piece(&"x".repeat(3000), 0, 3000))?;
    write.commit()?;
    let turns = cache.rows("turns")?.len();

    cache.set_budget(cache.held()? - 1)?;
    assert_eq!(keys(&cache, "body")?, [r#"["a",40,"i","text"]"#]);
    cache.set_budget(cache.held()? - 1)?;
    assert!(keys(&cache, "body")?.is_empty());
    assert_eq!(cache.rows("turns")?.len(), turns);
    Ok(())
}

#[test]
fn a_fetch_that_does_not_continue_or_changes_rev_starts_over() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let before = cache.held()?;
    let output = body("a", 40, "i", "output");
    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.body(&output, &piece(DIGITS, 0, 5))?;
    write.body(&output, &piece(DIGITS, 7, 3))?;
    write.commit()?;
    assert_eq!(cache.pending_body()?, Some((output.clone(), 0)));

    let write = cache.write()?;
    write.body(&output, &piece(DIGITS, 0, 5))?;
    write.body(&output, &piece("01234abcde", 5, 5))?;
    write.commit()?;
    assert_eq!(cache.pending_body()?, Some((output.clone(), 0)));
    assert!(bodies(&cache)?.is_empty());
    assert_eq!(
        cache.held()?,
        before + i64::try_from(r#"["a",40,"i","output"]"#.len())?
    );

    let write = cache.write()?;
    write.body(&output, &piece(DIGITS, 0, 5))?;
    write.body(&output, &piece(DIGITS, 5, 5))?;
    write.commit()?;
    assert_eq!(bodies(&cache)?[0].1, "0123456789");
    assert!(cache.pending_body()?.is_none());
    assert!(cache.rows("fetch")?.is_empty());
    Ok(())
}

#[test]
fn a_reopened_body_shows_its_copy_until_the_refetch_replaces_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let output = body("a", 40, "i", "output");
    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.body(&output, &piece("before", 0, 6))?;
    write.commit()?;
    let held = cache.held()?;

    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.body(&output, &piece("after", 0, 3))?;
    write.commit()?;
    assert_eq!(bodies(&cache)?[0].1, "before");
    assert_eq!(cache.pending_body()?, Some((output.clone(), 3)));

    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.commit()?;
    assert_eq!(cache.pending_body()?, Some((output.clone(), 0)));

    let write = cache.write()?;
    write.body(&output, &piece("after", 0, 3))?;
    write.body(&output, &piece("after", 3, 2))?;
    write.commit()?;
    assert_eq!(bodies(&cache)?[0].1, "after");
    assert!(cache.rows("fetch")?.is_empty());
    assert_eq!(cache.held()?, held - 1);
    Ok(())
}

#[test]
fn a_body_belongs_to_its_thread_and_lives_as_long_as_its_row() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let (in_a, in_b) = (body("a", 40, "i", "output"), body("b", 40, "i", "output"));
    let write = cache.write()?;
    write.want_body(&in_a, Level::Body)?;
    write.want_body(&in_b, Level::Body)?;
    write.want_body(&body("a", 99, "j", "output"), Level::Body)?;
    write.body(&in_a, &piece("a", 0, 1))?;
    write.body(&in_b, &piece("b", 0, 1))?;
    write.commit()?;
    let texts: Vec<String> = bodies(&cache)?.into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["a", "b"]);

    let write = cache.write()?;
    write.put(&turn(2, "a", 40, 10)?)?;
    write.commit()?;
    assert_eq!(bodies(&cache)?.len(), 2);

    let write = cache.write()?;
    write.put(&gone(3, "a", 40)?)?;
    write.commit()?;
    assert_eq!(keys(&cache, "body")?, [r#"["b",40,"i","output"]"#]);

    let write = cache.write()?;
    write.view("c", 9, 1)?;
    write.commit()?;
    assert!(keys(&cache, "body")?.is_empty());
    Ok(())
}

#[test]
fn reopening_a_thread_protects_its_bodies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let (in_a, in_b) = (body("a", 40, "i", "output"), body("b", 40, "i", "output"));
    let write = cache.write()?;
    write.want_body(&in_a, Level::Body)?;
    write.body(&in_a, &piece(&"a".repeat(2000), 0, 2000))?;
    write.view("b", 5, 10)?;
    write.want_body(&in_b, Level::Body)?;
    write.body(&in_b, &piece(&"b".repeat(2000), 0, 2000))?;
    write.view("a", 6, 10)?;
    write.commit()?;

    cache.set_budget(cache.held()? - 1)?;
    assert_eq!(keys(&cache, "body")?, [r#"["a",40,"i","output"]"#]);
    Ok(())
}

#[test]
fn a_same_length_rewrite_between_chunks_restarts_and_never_mixes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let output = body("a", 40, "i", "output");
    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.body(&output, &piece(&"a".repeat(10), 0, 5))?;
    write.body(&output, &piece(&"b".repeat(10), 5, 5))?;
    write.commit()?;
    assert!(bodies(&cache)?.is_empty());
    assert_eq!(cache.pending_body()?, Some((output.clone(), 0)));

    let write = cache.write()?;
    write.body(&output, &piece(&"b".repeat(10), 0, 5))?;
    write.body(&output, &piece(&"b".repeat(10), 5, 5))?;
    write.commit()?;
    assert_eq!(bodies(&cache)?[0].1, "bbbbbbbbbb");
    Ok(())
}

#[test]
fn a_chunk_without_rev_is_kept_as_a_first_page_and_never_stitched() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let output = body("a", 40, "i", "output");
    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.body(&output, &without_hash(piece(DIGITS, 0, 5)))?;
    write.body(&output, &without_hash(piece(DIGITS, 5, 5)))?;
    write.commit()?;
    let held = cache.rows("body")?;
    assert_eq!(held.len(), 1);
    assert_eq!((held[0].1, held[0].2.as_str()), (10, "01234"));
    assert!(cache.pending_body()?.is_none());
    Ok(())
}

#[test]
fn joined_bytes_that_do_not_hash_to_the_hash_start_over() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let output = body("a", 40, "i", "output");
    let write = cache.write()?;
    write.want_body(&output, Level::Body)?;
    write.body(&output, &piece(DIGITS, 0, 5))?;
    write.body(
        &output,
        &Chunk {
            text: "XXXXX".to_owned(),
            ..piece(DIGITS, 5, 5)
        },
    )?;
    write.commit()?;
    assert!(bodies(&cache)?.is_empty());
    assert_eq!(cache.pending_body()?, Some((output, 0)));
    Ok(())
}

#[test]
fn listed_threads_are_wanted_in_sidebar_order_up_to_the_most() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let write = cache.write()?;
    write.put(&thread(2, "e", 9, "active")?)?;
    write.put(&thread(2, "d", 7, "active")?)?;
    write.want_listed(4)?;
    write.commit()?;
    let wanted: Vec<String> = cache
        .wanted()?
        .into_iter()
        .map(|wanted| wanted.id)
        .collect();
    assert_eq!(wanted, ["b", "a", "c", "d"]);
    let write = cache.write()?;
    write.want_listed(4)?;
    write.forget("a")?;
    write.commit()?;
    assert_eq!(cache.wanted()?.len(), 3);
    assert!(!keys(&cache, "turns")?.contains(&key("a", 10)));
    Ok(())
}

#[test]
fn a_thread_eviction_took_out_of_the_wanted_set_is_not_wanted_again() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    let listed: usize = cache
        .rows("directory")?
        .iter()
        .map(|(key, _, body)| key.len() + body.len())
        .sum();
    cache.set_budget(i64::try_from(listed)? + 1500)?;
    let kept: Vec<String> = cache
        .wanted()?
        .into_iter()
        .map(|wanted| wanted.id)
        .collect();
    assert_eq!(kept, ["b"], "the budget took a out");
    let write = cache.write()?;
    write.want_listed(10)?;
    write.commit()?;
    let again: Vec<String> = cache
        .wanted()?
        .into_iter()
        .map(|wanted| wanted.id)
        .collect();
    assert_eq!(
        again,
        ["b", "c"],
        "c was never wanted; a was, until the budget"
    );
    Ok(())
}

#[test]
fn a_page_of_held_turns_runs_newest_first_and_names_the_rows_before_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = filled(&dir)?;
    let seqs = |page: &crate::cache::TurnsHeld| -> Vec<String> {
        page.entries.iter().map(|(key, _, _)| key.clone()).collect()
    };
    let first = cache.turns_page("a", None, 2, 1 << 20)?.expect("a is held");
    assert_eq!(seqs(&first), [key("a", 40), key("a", 30)]);
    assert_eq!(first.before, Some(30));
    let rest = cache
        .turns_page("a", first.before, 10, 1 << 20)?
        .expect("a is held");
    assert_eq!(seqs(&rest), [key("a", 20), key("a", 10)]);
    assert_eq!(rest.before, None, "a is held from its start");
    assert_eq!(
        cache.turns_page("c", None, 2, 1 << 20)?,
        None,
        "c is not wanted"
    );
    Ok(())
}

#[test]
fn a_cache_is_partial_while_a_syncs_pages_are_under_way() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cache = filled(&dir)?;
    assert!(!cache.meta()?.partial);
    let write = cache.write()?;
    write.partial(true)?;
    write.commit()?;
    drop(cache);
    let mut cache = open(&dir)?;
    assert!(cache.meta()?.partial, "a reopened cache keeps the mark");
    let write = cache.write()?;
    write.partial(false)?;
    write.commit()?;
    assert!(!cache.meta()?.partial);
    Ok(())
}
