use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use rusqlite::params;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    events_archive::{self, KINDS, Limits},
    model::Workspace,
    store::{Store, rows},
};

/// Archives every eligible row however young its compaction, in segments
/// small enough that a thread takes several.
const NOW: Limits = Limits {
    rows: 16,
    bytes: 1 << 20,
    min_age: Duration::ZERO,
};

fn workspace(cwd: &str) -> Workspace {
    Workspace {
        cwd: cwd.into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn create(store: &mut Store, cwd: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(&id, "Source", workspace(cwd))?;
    Ok(id)
}

/// Deterministic prose of about `bytes` bytes that compresses like text.
fn prose(seed: u64, bytes: usize) -> String {
    const VOCABULARY: &str = "the store thread event compaction segment archive fn let result error context history fork model tool output cargo test passed failed warning unused import struct impl match Some None Ok returns while reads writes lock transaction { } ( ); => src/store.rs:3126 assert_eq! 0x7f3a 2026-12-07";
    let words: Vec<&str> = VOCABULARY.split(' ').collect();
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let mut text = String::with_capacity(bytes + 16);
    while text.len() < bytes {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        text.push_str(words[(state >> 33) as usize % words.len()]);
        text.push(if (state >> 20).is_multiple_of(11) {
            '\n'
        } else {
            ' '
        });
    }
    text
}

/// One turn of thread `id`: a user message, a tool call and its result,
/// a reply, a notification and the control rows around them.
fn turn(store: &mut Store, id: &str, n: usize, payload: usize) -> Result<()> {
    let user = format!("user-{n}");
    let call = format!("call-{n}");
    let reply = format!("reply-{n}");
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":user,"role":"user","content":[{"type":"input_text","text":format!("Please do step {n}")}]}}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":user,"threadId":id,"kind":"user","text":format!("Please do step {n}"),"state":"complete"}}))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"function_call","call_id":call,"name":"bash","arguments":"{\"command\":\"cargo test\"}"}}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":call,"threadId":id,"kind":"tool","text":"Running","state":"running","tool":{"name":"bash","arguments":{"command":"cargo test"}}}}))?;
    let output = prose(n as u64, payload);
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":call,"threadId":id,"kind":"tool","text":"Done","state":"complete","tool":{"name":"bash","arguments":{"command":"cargo test"},"output":output}}}))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"function_call_output","call_id":call,"output":output}}))?;
    let text = prose(n as u64 + 7, payload / 4);
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":reply,"role":"assistant","content":[{"type":"output_text","text":text}]}}))?;
    // As `Store::event` logs a published notification, with its message.
    let note = json!({"id":format!("note-{n}"),"threadId":id,"kind":"assistant","text":format!("Step {n} done"),"state":"complete"});
    store.record(
        Some(id),
        &json!({"kind":"notification","threadId":id,"inputId":user,"item":note}),
    )?;
    store.event(&json!({"kind":"item","threadId":id,"item":note}))?;
    store.event(&json!({"kind":"item","threadId":id,"item":{"id":reply,"threadId":id,"kind":"assistant","text":text,"state":"complete"}}))?;
    store.record(
        Some(id),
        &json!({"kind":"usage","threadId":id,"used":1000 + n,"window":200_000,"estimated":false}),
    )?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(())
}

fn compaction(store: &mut Store, id: &str, summary: &str) -> Result<()> {
    store.event(&json!({"kind":"compaction","threadId":id,"items":[river_pilot_harness::Item::user_text(summary)]}))?;
    Ok(())
}

/// A thread of eight turns and two compactions. The second summarized every
/// user message away, so `Store::history` names the input before it, and only
/// a reply follows it.
fn compacted_thread(store: &mut Store, cwd: &str) -> Result<String> {
    let id = create(store, cwd)?;
    store.event(&json!({"threadId":id,"kind":"modelItem","source":"welcome","item":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Welcome"}]}}))?;
    for n in 1..=4 {
        turn(store, &id, n, 2_000)?;
    }
    compaction(store, &id, "Summary of turns one to four")?;
    for n in 5..=8 {
        turn(store, &id, n, 2_000)?;
    }
    compaction(store, &id, "Summary of everything")?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":"after","role":"assistant","content":[{"type":"output_text","text":"Continuing"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    Ok(id)
}

/// Every `events` row of `thread`, as `seq|at|body`.
fn events(store: &Store, thread: &str) -> Result<Vec<Value>> {
    rows(
        &store.conn,
        "SELECT json_array(seq,at,body) FROM events WHERE thread_id=?1 ORDER BY seq",
        [thread],
    )
}

/// The rows no reader but a fork, a snapshot and a rehydration reads again.
fn hot_kept(store: &Store, thread: &str) -> Result<Vec<Value>> {
    rows(
        &store.conn,
        &format!(
            "SELECT json_array(seq,body) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind') NOT IN {KINDS} ORDER BY seq"
        ),
        [thread],
    )
}

/// What a fork of `source` at `at` holds, with its own id written `FORK`.
fn fork(store: &mut Store, source: &str, at: Option<&str>) -> Result<Value> {
    let fork = store.fork(source, at)?;
    let items: Vec<Value> = rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 ORDER BY seq",
        [&fork.id],
    )?;
    let history = store.history(&fork.id)?;
    let events: Vec<Value> = rows(
        &store.conn,
        "SELECT body FROM events WHERE thread_id=?1 ORDER BY seq",
        [&fork.id],
    )?;
    let shown = json!({
        "boundary": fork.forked_from.as_ref().map(|from| from.event_seq),
        "items": items,
        "events": events,
        "active": history.active,
        "originals": history.originals,
        "input": history.input_id,
    })
    .to_string()
    .replace(&fork.id, "FORK");
    Ok(serde_json::from_str(&shown)?)
}

fn history(store: &Store, thread: &str) -> Result<Value> {
    let history = store.history(thread)?;
    Ok(json!({"active":history.active,"originals":history.originals,"input":history.input_id}))
}

fn forks(store: &mut Store, source: &str) -> Result<Vec<Value>> {
    ["user-1", "reply-2", "note-3", "user-6", "reply-8"]
        .into_iter()
        .map(Some)
        .chain([None])
        .map(|at| fork(store, source, at))
        .collect()
}

#[test]
fn history_forks_and_control_rows_read_the_same_after_archiving_and_rehydrating() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let written = events(&store, &source)?;
    let kept = hot_kept(&store, &source)?;
    let before = history(&store, &source)?;
    assert_eq!(
        before["input"], "user-8",
        "the second compaction names the input before it"
    );
    let forked = forks(&mut store, &source)?;

    let report = store.archive_cold_events(&NOW)?;
    assert!(report.rows > 0 && report.segments > 0, "{report:?}");
    assert!(report.stored < report.bytes, "{report:?}");
    let left = events(&store, &source)?;
    assert!(left.len() < written.len());
    let compactions: Vec<i64> = rows(
        &store.conn,
        "SELECT json_quote(seq) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction' ORDER BY seq",
        [&source],
    )?
    .iter()
    .filter_map(Value::as_i64)
    .collect();
    let latest = *compactions.last().unwrap();
    for row in &left {
        let body: Value = serde_json::from_str(row[2].as_str().unwrap())?;
        let seq = row[0].as_i64().unwrap();
        let kind = body["kind"].as_str().unwrap();
        let kept_payload =
            kind == "modelItem" && (body["source"] == "welcome" || body["item"]["id"] == "user-8");
        assert!(
            seq >= latest || !KINDS.contains(&format!("'{kind}'")) || kept_payload,
            "a payload row before the latest compaction stayed: {body}"
        );
    }
    assert!(
        events_archive::newest_cold_seq(&store.conn, &source)?.unwrap() < latest,
        "nothing a build without the archive reads for history moved"
    );
    assert_eq!(hot_kept(&store, &source)?, kept, "control rows never move");
    assert_eq!(history(&store, &source)?, before);
    assert_eq!(forks(&mut store, &source)?, forked);
    let segments = events_archive::segments(&store.conn, &source, i64::MAX)?;
    store.archive_cold_events(&NOW)?;
    assert_eq!(
        events_archive::segments(&store.conn, &source, i64::MAX)?,
        segments,
        "a second pass finds nothing new of the source"
    );

    let restored = store.rehydrate_cold_events()?;
    assert!(restored >= report.rows);
    assert_eq!(
        events(&store, &source)?,
        written,
        "every row comes back as it was"
    );
    assert!(events_archive::segments(&store.conn, &source, i64::MAX)?.is_empty());
    assert_eq!(history(&store, &source)?, before);
    Ok(())
}

#[test]
fn later_compactions_archive_only_what_moved_before_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    store.archive_cold_events(&NOW)?;
    let first = events_archive::newest_cold_seq(&store.conn, &source)?.unwrap();
    for n in 9..=10 {
        turn(&mut store, &source, n, 1_000)?;
    }
    compaction(&mut store, &source, "Third summary")?;
    let before = history(&store, &source)?;
    assert_eq!(before["input"], "user-10");
    let forked = fork(&mut store, &source, Some("reply-9"))?;
    let report = store.archive_cold_events(&NOW)?;
    assert!(report.rows > 0);
    assert!(events_archive::newest_cold_seq(&store.conn, &source)?.unwrap() > first);
    let hot_inputs: Vec<Value> = rows(
        &store.conn,
        "SELECT json_quote(json_extract(body,'$.item.id')) FROM events WHERE thread_id=?1
            AND json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.item.role')='user'",
        [&source],
    )?;
    assert_eq!(
        hot_inputs,
        [json!("user-10")],
        "the input the latest compaction replaced moves; the new one stays"
    );
    assert_eq!(history(&store, &source)?, before);
    assert_eq!(fork(&mut store, &source, Some("reply-9"))?, forked);
    Ok(())
}

#[test]
fn young_compactions_and_other_hosts_threads_keep_their_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let report = store.archive_cold_events(&Limits::default())?;
    assert_eq!(
        report.rows, 0,
        "a compaction under an hour old moves nothing"
    );
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','another-host') WHERE id=?1",
        [&source],
    )?;
    assert_eq!(store.archive_cold_events(&NOW)?.rows, 0);
    Ok(())
}

#[test]
fn a_batch_recorded_twice_moves_its_rows_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let written = events(&store, &source)?;
    let batch = store.next_cold_batch(&source, &NOW)?.unwrap();
    let encoded = events_archive::encode_segment(&batch)?;
    assert!(store.commit_cold_batch(&batch, Some(&encoded))?);
    let left = events(&store, &source)?;
    assert!(
        !store.commit_cold_batch(&batch, Some(&encoded))?,
        "a retry finds its rows gone and changes nothing"
    );
    assert_eq!(events(&store, &source)?, left);
    assert_eq!(
        events_archive::segments(&store.conn, &source, i64::MAX)?,
        [encoded.segment]
    );
    store.rehydrate_cold_events()?;
    assert_eq!(events(&store, &source)?, written);
    Ok(())
}

#[test]
fn a_row_gone_before_the_record_leaves_everything_in_place() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let batch = store.next_cold_batch(&source, &NOW)?.unwrap();
    let encoded = events_archive::encode_segment(&batch)?;
    store
        .conn
        .execute("DELETE FROM events WHERE seq=?1", [batch.rows[3].seq])?;
    let left = events(&store, &source)?;
    assert!(!store.commit_cold_batch(&batch, Some(&encoded))?);
    assert_eq!(events(&store, &source)?, left);
    assert!(events_archive::segments(&store.conn, &source, i64::MAX)?.is_empty());
    Ok(())
}

#[test]
fn a_corrupt_segment_fails_the_read_instead_of_losing_rows() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    store.archive_cold_events(&NOW)?;
    let segment = events_archive::segments(&store.conn, &source, i64::MAX)?.remove(0);
    store.conn.execute(
        "UPDATE events_archive_segments SET data=zeroblob(stored) WHERE thread_id=?1 AND first_seq=?2",
        params![segment.thread_id, segment.first_seq],
    )?;
    assert!(store.fork(&source, Some("user-1")).is_err());
    assert!(store.rehydrate_cold_events().is_err());
    Ok(())
}

#[test]
fn a_snapshot_copy_holds_every_archived_row() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let written = events(&store, &source)?;
    store.archive_cold_events(&NOW)?;
    let copy_dir = tempfile::tempdir()?;
    let copy_path = copy_dir.path().join("threads.sqlite");
    store
        .conn
        .execute("VACUUM INTO ?1", [copy_path.to_str().unwrap()])?;
    let copy = rusqlite::Connection::open(&copy_path)?;
    events_archive::rehydrate_copy(&copy)?;
    let copied = rows(
        &copy,
        "SELECT json_array(seq,at,body) FROM events WHERE thread_id=?1 ORDER BY seq",
        [&source],
    )?;
    assert_eq!(copied, written);
    let segments: i64 =
        copy.query_row("SELECT count(*) FROM events_archive_segments", [], |row| {
            row.get(0)
        })?;
    assert_eq!(segments, 0);
    Ok(())
}

#[tokio::test]
async fn purging_a_deleted_thread_removes_its_archived_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    let state = State::new(
        Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "test".into(),
        },
        crate::stop_all_tests::locked_store(root.path())?,
        Config::default(),
        None,
    )?;
    let core = Core::new(Arc::new(state), Arc::new(Quiet), Arc::new(NoopPlatform));
    let source = {
        let mut store = core.state.store.lock();
        let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
        store.archive_cold_events(&NOW)?;
        store.mark_deleted(&source)?;
        source
    };
    assert!(crate::purge::purge(&core, &source, usize::MAX)?);
    let left: i64 = core.state.store.lock().conn.query_row(
        "SELECT (SELECT count(*) FROM events_archive_segments WHERE thread_id=?1)
            + (SELECT count(*) FROM events_archive_threads WHERE thread_id=?1)",
        [&source],
        |row| row.get(0),
    )?;
    assert_eq!(left, 0);
    Ok(())
}

struct Quiet;

impl Events for Quiet {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn live_pages(store: &Store) -> Result<(i64, i64, i64)> {
    Ok(store.conn.query_row(
        "SELECT page_count - freelist_count, page_count, page_size FROM pragma_page_count, pragma_freelist_count, pragma_page_size",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

/// Archives a synthetic store of `RIVER_PILOT_COLD_EVENTS_BENCH_MB` (2 by
/// default) of transcript payload across threads, and prints throughput,
#[test]
fn archive_preserves_history_and_reclaims_incrementally() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_str().unwrap().to_owned();
    let mut threads = Vec::new();
    for _ in 0..3 {
        let id = create(&mut store, &cwd)?;
        for n in 1..=10 {
            turn(&mut store, &id, n, 200)?;
        }
        compaction(&mut store, &id, "summary")?;
        threads.push(id);
    }
    let before_history: Vec<Value> = threads
        .iter()
        .map(|id| history(&store, id))
        .collect::<Result<_>>()?;
    store.archive_cold_events(&Limits::default_now())?;
    let step = store.reclaim_cold_pages(64)?;
    assert!(step.incremental, "a new store reclaims incrementally");
    store.rehydrate_cold_events()?;
    let after_history: Vec<Value> = threads
        .iter()
        .map(|id| history(&store, id))
        .collect::<Result<_>>()?;
    assert_eq!(after_history, before_history, "archiving is lossless");
    Ok(())
}

/// write-lock holds, compression and the store's live pages before and
/// after.
#[test]
#[ignore = "slow benchmark; runs with 2 MiB default or RIVER_PILOT_COLD_EVENTS_BENCH_MB"]
fn benchmark_archive_throughput_holds_and_reclaimed_pages() -> Result<()> {
    let megabytes: usize = std::env::var("RIVER_PILOT_COLD_EVENTS_BENCH_MB")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let cwd = root.path().to_str().unwrap().to_owned();
    let payload = 6_000;
    // About 1.7 payloads of body per turn.
    let turns = megabytes * (1 << 20) / (payload * 17 / 10);
    let per_thread = 40;
    let mut threads = Vec::new();
    let mut n = 0;
    while n < turns {
        let id = create(&mut store, &cwd)?;
        for _ in 0..per_thread.min(turns - n) {
            n += 1;
            turn(&mut store, &id, n, payload)?;
            if n.is_multiple_of(10) {
                compaction(&mut store, &id, &format!("Summary through {n}"))?;
            }
        }
        compaction(&mut store, &id, "Latest summary")?;
        threads.push(id);
    }
    store
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let before_history: Vec<Value> = threads
        .iter()
        .map(|id| history(&store, id))
        .collect::<Result<_>>()?;
    let (live_before, file_before, page_size) = live_pages(&store)?;
    let rows_before: i64 = store
        .conn
        .query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;

    let started = Instant::now();
    let report = store.archive_cold_events(&Limits::default_now())?;
    let elapsed = started.elapsed();
    store
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let (live_after, _, _) = live_pages(&store)?;
    let mut reclaim_holds = Vec::new();
    loop {
        let started = Instant::now();
        let step = store.reclaim_cold_pages(64)?;
        reclaim_holds.push(started.elapsed());
        assert!(step.incremental, "a new store reclaims incrementally");
        if step.freed == 0 {
            break;
        }
    }
    store
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let (_, file_after, _) = live_pages(&store)?;
    let rows_after: i64 = store
        .conn
        .query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
    let after_history: Vec<Value> = threads
        .iter()
        .map(|id| history(&store, id))
        .collect::<Result<_>>()?;
    assert_eq!(after_history, before_history);

    let mib = |bytes: i64| bytes as f64 / f64::from(1 << 20);
    let ratio = report.bytes as f64 / report.stored as f64;
    reclaim_holds.sort();
    eprintln!(
        "cold events benchmark: {threads} threads, {rows_before} -> {rows_after} event rows; archived {rows} rows, {raw:.1} MiB of bodies into {segments} segments of {stored:.2} MiB (zstd {ratio:.1}x) in {secs:.2}s ({rate:.1} MiB/s); write-lock hold p50 {p50:?} p99 {p99:?} max {max:?}; live pages {live_before} -> {live_after} ({live_pct:.1}% fewer, {live_mib:.1} MiB); file {file_before_mib:.1} -> {file_after_mib:.1} MiB after reclaim (reclaim step max {reclaim_max:?})",
        threads = threads.len(),
        rows = report.rows,
        raw = mib(report.bytes),
        segments = report.segments,
        stored = mib(report.stored),
        secs = elapsed.as_secs_f64(),
        rate = mib(report.bytes) / elapsed.as_secs_f64(),
        p50 = report.hold_percentile(0.5),
        p99 = report.hold_percentile(0.99),
        max = report.hold_percentile(1.0),
        live_pct = 100.0 * (live_before - live_after) as f64 / live_before as f64,
        live_mib = mib((live_before - live_after) * page_size),
        file_before_mib = mib(file_before * page_size),
        file_after_mib = mib(file_after * page_size),
        reclaim_max = reclaim_holds.last().copied().unwrap_or_default(),
    );
    assert!(ratio > 2.0, "segments compress: {ratio}");
    assert!(
        live_after * 10 < live_before * 8,
        "{live_before} -> {live_after}"
    );
    assert!(file_after < file_before, "{file_before} -> {file_after}");
    Ok(())
}

impl Limits {
    /// The daemon's limits, with no wait for a compaction to age.
    fn default_now() -> Self {
        Self {
            min_age: Duration::ZERO,
            ..Self::default()
        }
    }
}

#[test]
fn an_existing_store_keeps_its_page_mode_and_reports_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    {
        let conn = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
        conn.execute_batch("CREATE TABLE legacy(x)")?;
    }
    let mut store = Store::open(root.path())?;
    let mode: i64 = store
        .conn
        .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    assert_eq!(mode, 0, "opening never rewrites an existing store");
    assert!(!store.reclaim_cold_pages(256)?.incremental);
    let fresh = tempfile::tempdir()?;
    let fresh = Store::open(fresh.path())?;
    let mode: i64 = fresh
        .conn
        .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    assert_eq!(mode, 2);
    Ok(())
}

#[test]
fn history_reads_archived_rows_it_needs_when_a_store_holds_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let before = history(&store, &source)?;
    // Every payload row, the anchor and those after the latest compaction
    // included: more than a pass moves, as a store archived another way
    // might hold.
    let rows: Vec<events_archive::ColdEvent> = rows(
        &store.conn,
        &format!(
            "SELECT json_object('seq',seq,'at',at,'threadId',thread_id,'body',body) FROM events
             WHERE thread_id=?1 AND json_extract(body,'$.kind') IN {KINDS} ORDER BY seq"
        ),
        [&source],
    )?
    .into_iter()
    .map(serde_json::from_value)
    .collect::<Result<_, _>>()?;
    let batch = events_archive::Batch {
        thread_id: source.clone(),
        rows,
        through: 0,
        anchor: None,
        done: true,
    };
    let encoded = events_archive::encode_segment(&batch)?;
    assert!(store.commit_cold_batch(&batch, Some(&encoded))?);
    assert_eq!(history(&store, &source)?, before);
    assert_eq!(
        before["input"], "user-8",
        "the anchor is read from the archive"
    );
    Ok(())
}

fn user_version(store: &Store) -> Result<i64> {
    Ok(store
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

#[test]
fn archived_events_fence_older_builds_out_until_rehydrated() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    assert_eq!(user_version(&store)?, 2);
    store.archive_cold_events(&NOW)?;
    assert_eq!(
        user_version(&store)?,
        4,
        "a build from before the archive refuses the store"
    );
    // A flag set and cleared meanwhile keeps the fence.
    crate::store::ensure_flag_schema_version_conn(&store.conn, 3)?;
    crate::store::sync_flag_schema_version_conn(&store.conn)?;
    assert_eq!(user_version(&store)?, 4);
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(history(&store, &source)?["input"], "user-8");
    store.rehydrate_cold_events()?;
    assert_eq!(
        user_version(&store)?,
        2,
        "every row is back: the fence lifts"
    );
    Ok(())
}

#[test]
fn a_thread_imported_over_its_archived_copy_starts_without_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    store.archive_cold_events(&NOW)?;
    crate::records::delete_thread_rows(&store.conn, &source)?;
    assert!(events_archive::segments(&store.conn, &source, i64::MAX)?.is_empty());
    assert_eq!(user_version(&store)?, 2);
    // The same id again, with a history of its own and no compaction.
    store.create_in(
        &source,
        "Imported",
        workspace(root.path().to_str().unwrap()),
        None,
    )?;
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{"type":"message","id":"only","role":"user","content":[{"type":"input_text","text":"Imported"}]}}))?;
    let history = store.history(&source)?;
    assert_eq!(history.active.len(), 1, "no archived row of the old copy");
    assert_eq!(history.input_id.as_deref(), Some("only"));
    Ok(())
}

#[test]
fn compactions_of_mixed_ages_archive_each_row_once_across_passes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let age = |store: &Store, summary: &str| -> Result<()> {
        store.conn.execute(
            "UPDATE events SET at=strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 hours')
             WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'
                AND json_extract(body,'$.items[0].content[0].text')=?2",
            params![&source, summary],
        )?;
        Ok(())
    };
    let hourly = Limits {
        rows: 4,
        bytes: 1 << 20,
        min_age: Duration::from_secs(3_600),
    };
    let forked = fork(&mut store, &source, Some("reply-6"))?;
    // Only the first compaction is old: the input the younger one names lies
    // past the rows this pass considers.
    age(&store, "Summary of turns one to four")?;
    assert!(store.archive_cold_events(&hourly)?.rows > 0);
    for n in 9..=10 {
        turn(&mut store, &source, n, 1_000)?;
    }
    compaction(&mut store, &source, "Third summary")?;
    age(&store, "Summary of everything")?;
    let before = history(&store, &source)?;
    store.archive_cold_events(&hourly)?;
    let segments = events_archive::segments(&store.conn, &source, i64::MAX)?;
    for pair in segments.windows(2) {
        assert!(pair[0].first_seq <= pair[0].last_seq && pair[0].last_seq < pair[1].first_seq);
    }
    let hot_inputs: Vec<Value> = rows(
        &store.conn,
        "SELECT json_quote(json_extract(body,'$.item.id')) FROM events WHERE thread_id=?1
            AND json_extract(body,'$.kind')='modelItem' AND json_extract(body,'$.item.role')='user'
            AND seq<(SELECT max(seq) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='compaction'
                AND json_extract(body,'$.items[0].content[0].text')='Summary of everything')",
        [&source],
    )?;
    assert!(hot_inputs.is_empty(), "{hot_inputs:?}");
    assert_eq!(history(&store, &source)?, before);
    assert_eq!(fork(&mut store, &source, Some("reply-6"))?, forked);
    Ok(())
}

#[test]
fn a_session_ended_disconnection_is_still_recognised_once_its_error_is_archived() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    store.event(&json!({"kind":"status","threadId":source,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":source,"item":{"id":"ended","threadId":source,"kind":"error","text":"The agent session ended before finishing its turn.","state":"complete"}}))?;
    store.event(&json!({"kind":"status","threadId":source,"status":"disconnected"}))?;
    compaction(&mut store, &source, "Summary after the disconnection")?;
    assert!(store.ended_session_disconnected(&source)?);
    store.archive_cold_events(&NOW)?;
    let hot: i64 = store.conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.id')='ended'",
        [&source],
        |row| row.get(0),
    )?;
    assert_eq!(hot, 0, "the error moved");
    assert!(store.ended_session_disconnected(&source)?);
    Ok(())
}

#[test]
fn rehydration_leaves_a_deleted_threads_segments_to_its_purge() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let kept = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    store.archive_cold_events(&NOW)?;
    let left = events(&store, &source)?;
    store.mark_deleted(&source)?;
    store.rehydrate_cold_events()?;
    assert_eq!(
        events(&store, &source)?,
        left,
        "nothing of a deleted thread comes back"
    );
    assert!(!events_archive::segments(&store.conn, &source, i64::MAX)?.is_empty());
    assert!(events_archive::segments(&store.conn, &kept, i64::MAX)?.is_empty());
    Ok(())
}

#[test]
fn a_restore_elsewhere_rewrites_archived_paths_as_it_rewrites_hot_ones() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = create(&mut store, root.path().to_str().unwrap())?;
    let capture = root.path().join("captures").join(&source).join("out.txt");
    let capture = capture.to_str().unwrap();
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{"type":"message","id":"u","role":"user","content":[{"type":"input_text","text":format!("See {capture}")}]}}))?;
    // A later input, so the one naming the capture is not the kept anchor.
    store.event(&json!({"kind":"modelItem","threadId":source,"item":{"type":"message","id":"v","role":"user","content":[{"type":"input_text","text":"Next"}]}}))?;
    compaction(&mut store, &source, "Summary")?;
    let copies = tempfile::tempdir()?;
    // Copies as a snapshot makes them, before and after archiving: the
    // second holds the segment, as an earlier build's snapshot would.
    let copy = |store: &Store, name: &str| -> Result<rusqlite::Connection> {
        let path = copies.path().join(name);
        store
            .conn
            .execute("VACUUM INTO ?1", [path.to_str().unwrap()])?;
        Ok(rusqlite::Connection::open(&path)?)
    };
    let hot = copy(&store, "hot.sqlite")?;
    store.archive_cold_events(&NOW)?;
    assert!(!events_archive::segments(&store.conn, &source, i64::MAX)?.is_empty());
    let archived = copy(&store, "archived.sqlite")?;
    let elsewhere = tempfile::tempdir()?;
    let relocated = |conn: &rusqlite::Connection| -> Result<Vec<Value>> {
        crate::snapshot::relocate_attachments(conn, root.path(), elsewhere.path())?;
        rows(
            conn,
            "SELECT json_array(seq,at,body) FROM events WHERE thread_id=?1 ORDER BY seq",
            [&source],
        )
    };
    assert_eq!(relocated(&archived)?, relocated(&hot)?);
    assert!(events_archive::segments(&archived, &source, i64::MAX)?.is_empty());
    Ok(())
}

#[test]
fn partial_rehydration_preserves_through_and_anchor_while_segments_remain() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    let before_events = events(&store, &source)?;
    let before_history = history(&store, &source)?;
    store.archive_cold_events(&NOW)?;
    let segments = events_archive::segments(&store.conn, &source, i64::MAX)?;
    assert!(
        segments.len() >= 2,
        "need at least two segments: got {}",
        segments.len()
    );
    let last = segments.last().unwrap();
    let good_data: Vec<u8> = store.conn.query_row(
        "SELECT data FROM events_archive_segments WHERE thread_id=?1 AND first_seq=?2",
        rusqlite::params![source, last.first_seq],
        |row| row.get(0),
    )?;
    store.conn.execute(
        "UPDATE events_archive_segments SET data=X'00' WHERE thread_id=?1 AND first_seq=?2",
        rusqlite::params![source, last.first_seq],
    )?;
    let result = store.rehydrate_cold_events();
    assert!(result.is_err(), "corrupt segment fails rehydration");
    let remaining = events_archive::segments(&store.conn, &source, i64::MAX)?;
    assert!(
        remaining.iter().all(|s| s.first_seq == last.first_seq),
        "earlier segments were restored before the corrupt one"
    );
    let hot_after_partial = events(&store, &source)?;
    assert!(
        hot_after_partial.len() > before_events.len() - hot_after_partial.len(),
        "earlier segments' events are present in hot events table"
    );
    let (through, anchor): (Option<i64>, Option<i64>) = store.conn.query_row(
        "SELECT through, anchor FROM events_archive_threads WHERE thread_id=?1",
        [&source],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert!(through.is_some(), "through preserved while segments remain");
    assert!(anchor.is_some(), "anchor preserved while segments remain");
    store.conn.execute(
        "UPDATE events_archive_segments SET data=?3 WHERE thread_id=?1 AND first_seq=?2",
        rusqlite::params![source, last.first_seq, good_data],
    )?;
    store.rehydrate_cold_events()?;
    let final_segments = events_archive::segments(&store.conn, &source, i64::MAX)?;
    assert!(final_segments.is_empty(), "all segments restored");
    assert_eq!(
        events(&store, &source)?,
        before_events,
        "restored events match pre-archive snapshot"
    );
    assert_eq!(
        history(&store, &source)?,
        before_history,
        "history matches after full restore"
    );
    Ok(())
}

#[test]
fn newest_cold_stops_at_first_matching_segment_without_decompressing_earlier() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let source = compacted_thread(&mut store, root.path().to_str().unwrap())?;
    store.archive_cold_events(&NOW)?;
    let segments = events_archive::segments(&store.conn, &source, i64::MAX)?;
    assert!(
        segments.len() >= 2,
        "need at least two segments: got {}",
        segments.len()
    );
    let newest_seg = segments.last().unwrap();
    let rows = events_archive::load(&store.conn, newest_seg)?;
    let last_seq = rows.last().unwrap().seq;
    for seg in &segments[..segments.len() - 1] {
        store.conn.execute(
            "UPDATE events_archive_segments SET data=X'00' WHERE thread_id=?1 AND first_seq=?2",
            rusqlite::params![source, seg.first_seq],
        )?;
    }
    let found = events_archive::newest(&store.conn, &source, 0..=i64::MAX, |_| true)?
        .expect("the newest segment is decompressed");
    assert!(
        found.seq >= newest_seg.first_seq,
        "newest must come from the latest segment; seq {} < first {}",
        found.seq,
        newest_seg.first_seq
    );
    assert_eq!(
        found.seq, last_seq,
        "found the last row in the newest segment"
    );
    Ok(())
}
