use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;
use serde_json::json;
use uuid::Uuid;

use crate::{
    analytics::{
        self, Call, Open, Query, Search, Series, ThreadInfo, Tokens, add_searches, series,
    },
    model::Workspace,
    store::Store,
};

/// The web search quota the store reader is given.
const QUOTA: analytics::Quota = analytics::Quota {
    used: 3,
    limit: 10_000,
};

fn ms(at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(at)
        .unwrap()
        .timestamp_millis()
}

/// `HH:MM` on the test day as epoch milliseconds.
fn at(clock: &str) -> i64 {
    ms(&format!("2026-11-05T{clock}:00Z"))
}

fn query(from: &str, to: &str, bucket: i64) -> Query {
    Query {
        from: format!("2026-11-05T{from}:00Z"),
        to: format!("2026-11-05T{to}:00Z"),
        bucket,
        today: None,
        hosts: false,
        starts: None,
        latency: false,
    }
}

fn call(thread: &str, start: &str, end: &str) -> Call {
    Call {
        seq: 0,
        thread: thread.into(),
        start: at(start),
        end: at(end),
        tokens: Tokens::default(),
        ..Call::default()
    }
}

fn threads(entries: &[(&str, Option<&str>, bool)]) -> HashMap<String, ThreadInfo> {
    entries
        .iter()
        .map(|(id, warp, subagent)| {
            (
                (*id).to_owned(),
                ThreadInfo {
                    title: Some(format!("Thread {id}")),
                    warp: warp.map(str::to_owned),
                    subagent: *subagent,
                    running: false,
                    owned: true,
                },
            )
        })
        .collect()
}

fn group<'a>(series: &'a Series, warp: Option<&str>, subagent: bool) -> &'a analytics::Group {
    series
        .groups
        .iter()
        .find(|group| group.warp.as_deref() == warp && group.subagent == subagent)
        .unwrap_or_else(|| panic!("no group for {warp:?} subagent={subagent}"))
}

#[test]
fn a_call_across_a_bucket_edge_splits_its_time_between_buckets() -> Result<()> {
    let series = series(
        &query("00:00", "00:15", 300),
        &[call("a", "00:04", "00:11")],
        &[],
        &HashMap::new(),
        at("00:15"),
    )?;
    assert_eq!(series.count, 3);
    assert_eq!(group(&series, None, false).sampling, vec![0.2, 1.0, 0.2]);
    assert_eq!(series.peaks.all, vec![1, 1, 1]);
    Ok(())
}

#[test]
fn calls_clip_to_the_window_and_a_partial_last_bucket_is_not_diluted() -> Result<()> {
    let series = series(
        &query("00:00", "00:07", 300),
        &[call("a", "23:00", "23:59"), call("b", "00:05", "00:07")],
        &[],
        &HashMap::new(),
        at("00:07"),
    )?;
    // Bucket two holds only two minutes of the window, all of them sampled.
    assert_eq!(group(&series, None, false).sampling, vec![0.0, 1.0]);
    Ok(())
}

#[test]
fn one_thread_with_overlapping_calls_samples_once() -> Result<()> {
    let series = series(
        &query("00:00", "00:10", 300),
        &[call("a", "00:00", "00:05"), call("a", "00:02", "00:07")],
        &[],
        &HashMap::new(),
        at("00:10"),
    )?;
    assert_eq!(group(&series, None, false).sampling, vec![1.0, 0.4]);
    assert_eq!(series.peaks.all, vec![1, 1]);
    Ok(())
}

#[test]
fn peaks_count_threads_at_once_and_a_handoff_is_not_an_overlap() -> Result<()> {
    let series = series(
        &query("00:00", "00:15", 300),
        &[
            // Bucket one: a then b back to back, never two at once.
            call("a", "00:00", "00:02"),
            call("b", "00:02", "00:04"),
            // Bucket two: three threads at once for a minute.
            call("a", "00:05", "00:08"),
            call("b", "00:06", "00:09"),
            call("c", "00:07", "00:08"),
        ],
        &[],
        &HashMap::new(),
        at("00:15"),
    )?;
    assert_eq!(series.peaks.all, vec![1, 3, 0]);
    assert_eq!(group(&series, None, false).sampling, vec![0.8, 1.4, 0.0]);
    Ok(())
}

#[test]
fn top_level_and_subagent_threads_have_their_own_groups_and_peaks() -> Result<()> {
    let threads = threads(&[("lead", None, false), ("child", None, true)]);
    let series = series(
        &query("00:00", "00:10", 300),
        &[
            call("lead", "00:00", "00:05"),
            call("child", "00:01", "00:06"),
        ],
        &[],
        &threads,
        at("00:10"),
    )?;
    assert_eq!(group(&series, None, false).sampling, vec![1.0, 0.0]);
    assert_eq!(group(&series, None, true).sampling, vec![0.8, 0.2]);
    assert_eq!(series.peaks.all, vec![2, 1]);
    assert_eq!(series.peaks.top_level, vec![1, 0]);
    assert_eq!(series.peaks.subagent, vec![1, 1]);
    Ok(())
}

#[test]
fn threads_group_by_warp_and_unknown_threads_have_no_warp() -> Result<()> {
    let threads = threads(&[
        ("a", Some("w1"), false),
        ("b", Some("w1"), false),
        ("c", Some("w2"), false),
    ]);
    let series = series(
        &query("00:00", "00:05", 300),
        &[
            call("a", "00:00", "00:05"),
            call("b", "00:00", "00:05"),
            call("c", "00:00", "00:01"),
            call("gone", "00:00", "00:05"),
        ],
        &[],
        &threads,
        at("00:05"),
    )?;
    assert_eq!(series.groups.len(), 3);
    assert_eq!(group(&series, Some("w1"), false).sampling, vec![2.0]);
    assert_eq!(group(&series, Some("w2"), false).sampling, vec![0.2]);
    assert_eq!(group(&series, None, false).sampling, vec![1.0]);
    assert_eq!(series.peaks.all, vec![4]);
    Ok(())
}

#[test]
fn tokens_split_by_kind_count_where_their_call_completed_and_sum_today() -> Result<()> {
    let threads = threads(&[("lead", Some("w"), false), ("child", Some("w"), true)]);
    let mut first = call("lead", "00:01", "00:04");
    first.tokens = Tokens::from_usage(1_000, 700, 200, 50);
    let mut second = call("lead", "00:04", "00:06");
    second.tokens = Tokens::from_usage(500, 400, 0, 20);
    let mut third = call("child", "00:02", "00:03");
    third.tokens = Tokens::from_usage(10, 0, 0, 5);
    let mut yesterday = call("lead", "00:00", "00:00");
    yesterday.start = ms("2026-11-04T23:00:00Z");
    yesterday.end = ms("2026-11-04T23:30:00Z");
    yesterday.tokens = Tokens::from_usage(9_999, 0, 0, 0);
    let mut query = query("00:00", "00:10", 300);
    query.today = Some("2026-11-05T00:00:00Z".into());
    let series = series(
        &query,
        &[yesterday, first, second, third],
        &[],
        &threads,
        at("00:10"),
    )?;
    let lead = group(&series, Some("w"), false);
    assert_eq!(lead.input, vec![100, 100]);
    assert_eq!(lead.cached_input, vec![700, 400]);
    assert_eq!(lead.cache_write, vec![200, 0]);
    assert_eq!(lead.output, vec![50, 20]);
    assert_eq!(group(&series, Some("w"), true).input, vec![10, 0]);
    assert_eq!(series.today.top_level.tokens, 1_570);
    assert_eq!(series.today.subagent.tokens, 15);
    assert_eq!(series.today.top_level.seconds, 300.0);
    assert_eq!(series.today.subagent.seconds, 60.0);
    Ok(())
}

#[test]
fn a_request_in_flight_samples_until_now() -> Result<()> {
    let threads = threads(&[("a", Some("w"), false), ("b", None, true)]);
    let series = series(
        &query("00:00", "00:08", 300),
        &[],
        &[
            Open {
                thread: "a".into(),
                start: at("00:03"),
            },
            Open {
                thread: "b".into(),
                start: at("00:06"),
            },
        ],
        &threads,
        at("00:08"),
    )?;
    assert_eq!(group(&series, Some("w"), false).sampling, vec![0.4, 1.0]);
    assert_eq!(series.peaks.all, vec![1, 2]);
    assert_eq!(
        (series.in_flight.top_level, series.in_flight.subagent),
        (1, 1)
    );
    Ok(())
}

#[test]
fn day_buckets_follow_the_local_days_the_window_names_across_a_clock_change() -> Result<()> {
    // Los Angeles leaves daylight time on November 1, 2026: that local day
    // lasts 25 hours, from 07:00Z to 08:00Z the next day.
    let query = Query {
        from: "2026-10-31T07:00:00Z".into(),
        to: "2026-11-03T08:00:00Z".into(),
        bucket: 86_400,
        today: None,
        hosts: false,
        starts: Some(vec![
            "2026-10-31T07:00:00Z".into(),
            "2026-11-01T07:00:00Z".into(),
            "2026-11-02T08:00:00Z".into(),
        ]),
        latency: false,
    };
    let mut late = Call {
        thread: "a".into(),
        start: ms("2026-11-02T06:00:00Z"),
        end: ms("2026-11-02T07:30:00Z"),
        ..Call::default()
    };
    late.tokens.output = 5;
    let series = series(
        &query,
        &[late],
        &[],
        &HashMap::new(),
        ms("2026-11-03T08:00:00Z"),
    )?;
    assert_eq!(series.count, 3);
    // 23:30 local on November 1 is still that day.
    assert_eq!(group(&series, None, false).output, vec![0, 5, 0]);
    let hours = group(&series, None, false).sampling[1] * 25.0;
    assert!((hours - 1.5).abs() < 0.01, "{hours}");
    let mut bad = query.clone();
    bad.starts = Some(vec!["2026-11-01T07:00:00Z".into()]);
    assert!(analytics::series(&bad, &[], &[], &HashMap::new(), 0).is_err());
    Ok(())
}

#[test]
fn queries_name_a_supported_bucket_and_a_bounded_window() {
    let run = |query: Query| series(&query, &[], &[], &HashMap::new(), at("00:00"));
    assert!(run(query("00:00", "01:00", 60)).is_err());
    assert!(run(query("01:00", "00:00", 300)).is_err());
    let mut long = query("00:00", "00:00", 300);
    long.from = "2026-10-01T00:00:00Z".into();
    assert!(run(long.clone()).is_err());
    long.bucket = 3_600;
    assert_eq!(run(long).unwrap().count, 35 * 24);
}

fn create(store: &mut Store, warp: Option<&str>, parent: Option<&str>) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Sampling",
        Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.warp',json(?2),'$.parent',json(?3)) WHERE id=?1",
        params![id, json!(warp).to_string(), json!(parent).to_string()],
    )?;
    Ok(id)
}

fn insert(store: &Store, thread: &str, body: serde_json::Value) -> Result<()> {
    store.conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
        params![
            body["completedAt"]
                .as_str()
                .unwrap_or("2026-11-05T00:00:00.000Z"),
            thread,
            body.to_string()
        ],
    )?;
    Ok(())
}

fn call_event(start: &str, end: &str, input: u64) -> serde_json::Value {
    json!({
        "kind": "call",
        "responseId": Uuid::new_v4().to_string(),
        "requestedAt": format!("2026-11-05T{start}:00.000Z"),
        "startedAt": format!("2026-11-05T{start}:30.000Z"),
        "completedAt": format!("2026-11-05T{end}:00.000Z"),
        "usage": {"input_tokens": input, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 1},
    })
}

#[test]
fn the_store_reader_reads_new_calls_and_requests_in_flight() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lead = create(&mut store, Some("w"), None)?;
    let child = create(&mut store, None, Some(&lead))?;
    insert(&store, &lead, call_event("00:01", "00:04", 10))?;
    // A call from before the retention never reaches the series.
    let mut old = call_event("00:01", "00:02", 99);
    old["completedAt"] = json!("2026-09-01T00:00:00.000Z");
    insert(&store, &lead, old)?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let query = query("00:00", "00:10", 300);
    let first = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(group(&first, Some("w"), false).input, vec![10, 0]);
    assert_eq!(group(&first, Some("w"), false).sampling, vec![0.6, 0.0]);

    // A later call is read on the next refresh; the child's request that has
    // no call yet samples until now while the child runs.
    insert(&store, &child, call_event("00:05", "00:06", 4))?;
    store.conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES('2026-11-05T00:07:00.000Z',?1,?2)",
        params![
            child,
            json!({"kind":"context","threadId":child}).to_string()
        ],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.status','running') WHERE id=?1",
        [&child],
    )?;
    let second = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(group(&second, Some("w"), false).input, vec![10, 0]);
    let child_group = group(&second, None, true);
    assert_eq!(child_group.input, vec![0, 4]);
    assert_eq!(child_group.sampling, vec![0.0, 0.8]);
    assert_eq!(second.in_flight.subagent, 1);
    assert_eq!(second.peaks.subagent, vec![0, 1]);

    // A compaction sends no context: the lead samples from the moment its
    // compaction starts until the compaction's call arrives.
    store.conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES('2026-11-05T00:08:00.000Z',?1,?2)",
        params![
            lead,
            json!({"kind":"compacting","compacting":true}).to_string()
        ],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.status','running') WHERE id=?1",
        [&lead],
    )?;
    let third = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(third.in_flight.top_level, 1);
    assert_eq!(group(&third, Some("w"), false).sampling, vec![0.6, 0.4]);
    let mut compaction = call_event("00:08", "00:09", 2);
    compaction["compaction"] = json!(true);
    insert(&store, &lead, compaction)?;
    let fourth = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(fourth.in_flight.top_level, 0);
    assert_eq!(group(&fourth, Some("w"), false).sampling, vec![0.6, 0.2]);

    // Stopping the child's request ends its turn with no call: the minutes
    // it sampled stay, and it no longer samples now.
    store.conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES('2026-11-05T00:09:00.000Z',?1,?2)",
        params![child, json!({"kind":"status","status":"idle"}).to_string()],
    )?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.status','idle') WHERE id=?1",
        [&child],
    )?;
    let stopped = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(stopped.in_flight.subagent, 0);
    assert_eq!(group(&stopped, None, true).sampling, vec![0.0, 0.6]);

    // History deleted under a warm cache (an archive, an import) reads as a
    // fresh daemon would.
    store.conn.execute(
        "DELETE FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='call'",
        [&lead],
    )?;
    let mut after = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(group(&after, Some("w"), false).input, vec![0, 0]);
    // Only the history token tells them apart: this daemon saw history go.
    analytics::forget(root.path());
    let mut fresh = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_ne!(fresh.history, after.history);
    (fresh.history, after.history) = (None, None);
    assert_eq!(fresh, after);
    Ok(())
}

#[test]
fn a_request_a_restart_interrupted_ends_when_the_daemon_stopped() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, Some("w"), None)?;
    let event = |at: &str, body: serde_json::Value| {
        store.conn.execute(
            "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
            params![format!("2026-11-05T{at}:00.000Z"), thread, body.to_string()],
        )
    };
    event("00:01", json!({"kind":"context"}))?;
    // The daemon stopped at 00:03 and started again at 00:40; the recovered
    // turn resumes waiting, which alone would not end the request.
    event(
        "00:40",
        json!({"kind":"status","status":"waiting","interruptedAt":"2026-11-05T00:03:00.000Z","resuming":true}),
    )?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T01:00:00Z")?.to_utc();
    let mut query = query("00:00", "01:00", 300);
    query.today = Some("2026-11-05T00:00:00Z".into());
    let series = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(series.today.top_level.seconds, 120.0);
    assert_eq!(series.peaks.all.iter().filter(|peak| **peak > 0).count(), 1);
    Ok(())
}

#[test]
fn a_replica_threads_requests_never_count_here() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let replica = create(&mut store, None, None)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','another-host','$.status','running') WHERE id=?1",
        [&replica],
    )?;
    for at in ["00:01", "00:04"] {
        store.conn.execute(
            "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
            params![
                format!("2026-11-05T{at}:00.000Z"),
                replica,
                json!({"kind":"context"}).to_string()
            ],
        )?;
    }
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let series = analytics::read(
        root.path(),
        &store.host,
        &query("00:00", "00:10", 300),
        now,
        QUOTA,
    )?;
    assert!(series.groups.is_empty());
    assert_eq!(series.in_flight.top_level, 0);
    Ok(())
}

#[test]
fn linked_hosts_add_their_own_series_and_a_host_without_the_call_is_not_included() -> Result<()> {
    let query = query("00:00", "00:10", 300);
    let mine = series(
        &query,
        &[call("a", "00:00", "00:05")],
        &[],
        &threads(&[("a", Some("w"), false)]),
        at("00:10"),
    )?;
    let mut theirs = series(
        &query,
        &[call("b", "00:01", "00:06"), call("c", "00:02", "00:03")],
        &[],
        &threads(&[("b", Some("w"), false), ("c", None, true)]),
        at("00:10"),
    )?;
    theirs.today.top_level.tokens = 7;
    let other_window = series(
        &self::query("00:00", "00:15", 300),
        &[],
        &[],
        &HashMap::new(),
        at("00:15"),
    )?;
    let me = analytics::HostPart {
        host: "mac".into(),
        name: "Mac".into(),
        included: true,
        reason: None,
    };
    let combined = analytics::combine(
        mine,
        me,
        vec![
            (
                "vm".into(),
                "vm-alex".into(),
                Ok(serde_json::to_value(&theirs)?),
            ),
            (
                "old".into(),
                "old-host".into(),
                Err(anyhow::anyhow!("Unknown River Pilot operation: analytics")),
            ),
            (
                "odd".into(),
                "odd-host".into(),
                Ok(serde_json::to_value(&other_window)?),
            ),
        ],
    );
    assert_eq!(group(&combined, Some("w"), false).sampling, vec![1.8, 0.2]);
    assert_eq!(group(&combined, None, true).sampling, vec![0.2, 0.0]);
    assert_eq!(combined.peaks.all, vec![3, 1]);
    assert!(combined.peaks_summed);
    assert_eq!(combined.today.top_level.tokens, 7);
    let included: Vec<_> = combined
        .hosts
        .iter()
        .map(|host| (host.name.as_str(), host.included))
        .collect();
    assert_eq!(
        included,
        [
            ("Mac", true),
            ("vm-alex", true),
            ("old-host", false),
            ("odd-host", false)
        ]
    );
    assert!(
        combined.hosts[2]
            .reason
            .as_deref()
            .unwrap()
            .contains("analytics")
    );
    Ok(())
}

fn search(thread: &str, clock: &str) -> Search {
    Search {
        thread: thread.into(),
        at: at(clock),
    }
}

#[test]
fn web_searches_count_per_bucket_by_group_and_by_thread_in_the_window() -> Result<()> {
    let mut query = query("01:00", "01:15", 300);
    query.today = Some("2026-11-05T00:00:00Z".into());
    let threads = threads(&[
        ("a", Some("w"), false),
        ("b", Some("w"), false),
        ("c", None, true),
    ]);
    let mut series = series(&query, &[], &[], &threads, at("01:15"))?;
    add_searches(
        &mut series,
        &query,
        &[
            // Before the window: today, but in no bucket or thread row.
            search("a", "00:30"),
            search("a", "01:00"),
            search("a", "01:04"),
            search("b", "01:06"),
            search("c", "01:07"),
            search("c", "01:11"),
            search("c", "01:14"),
            // After the window's end and now.
            search("a", "01:20"),
            // An unknown thread counts with no warp.
            search("gone", "01:12"),
        ],
        &threads,
        at("01:15"),
        QUOTA,
    )?;
    assert_eq!(series.count, 3);
    assert_eq!(group(&series, Some("w"), false).searches, vec![2, 1, 0]);
    assert_eq!(group(&series, None, true).searches, vec![0, 1, 2]);
    assert_eq!(group(&series, None, false).searches, vec![0, 0, 1]);
    // Groups without searches still hold one zero per bucket.
    assert_eq!(group(&series, None, true).input, vec![0, 0, 0]);
    let summary = series.web_search.as_ref().unwrap();
    assert_eq!((summary.today.top_level, summary.today.subagent), (5, 3));
    assert_eq!(summary.quota, QUOTA);
    let rows: Vec<_> = summary
        .threads
        .iter()
        .map(|row| {
            (
                row.thread.as_str(),
                row.title.as_deref(),
                row.warp.as_deref(),
                row.subagent,
                row.count,
                row.last.as_str(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "c",
                Some("Thread c"),
                None,
                true,
                3,
                "2026-11-05T01:14:00.000Z"
            ),
            (
                "a",
                Some("Thread a"),
                Some("w"),
                false,
                2,
                "2026-11-05T01:04:00.000Z"
            ),
            ("gone", None, None, false, 1, "2026-11-05T01:12:00.000Z"),
            (
                "b",
                Some("Thread b"),
                Some("w"),
                false,
                1,
                "2026-11-05T01:06:00.000Z"
            ),
        ]
    );
    Ok(())
}

#[test]
fn the_search_thread_list_keeps_each_scopes_top_threads() -> Result<()> {
    let query = query("00:00", "01:00", 3_600);
    let mut entries: Vec<(String, bool)> =
        (0..25).map(|n| (format!("top-{n:02}"), false)).collect();
    entries.extend((0..3).map(|n| (format!("sub-{n}"), true)));
    let threads: HashMap<String, ThreadInfo> = entries
        .iter()
        .map(|(id, subagent)| {
            (
                id.clone(),
                ThreadInfo {
                    subagent: *subagent,
                    owned: true,
                    ..ThreadInfo::default()
                },
            )
        })
        .collect();
    // Thread top-NN searches NN+1 times, so the top-level list keeps 24..=05.
    let searches: Vec<Search> = entries
        .iter()
        .enumerate()
        .flat_map(|(index, (id, _))| {
            (0..=index % 25).map(move |minute| Search {
                thread: id.clone(),
                at: at(&format!("00:{minute:02}")),
            })
        })
        .collect();
    let mut series = series(&query, &[], &[], &threads, at("01:00"))?;
    add_searches(&mut series, &query, &searches, &threads, at("01:00"), QUOTA)?;
    let rows = &series.web_search.as_ref().unwrap().threads;
    let top: Vec<_> = rows.iter().filter(|row| !row.subagent).collect();
    assert_eq!(top.len(), analytics::TOP_SEARCH_THREADS);
    assert_eq!(top[0].thread, "top-24");
    assert_eq!(top.last().unwrap().thread, "top-05");
    assert_eq!(rows.iter().filter(|row| row.subagent).count(), 3);
    assert!(rows.windows(2).all(|pair| pair[0].count >= pair[1].count));
    Ok(())
}

#[test]
fn the_store_reader_counts_recorded_web_searches_incrementally() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lead = create(&mut store, Some("w"), None)?;
    let replica = create(&mut store, None, None)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','another-host') WHERE id=?1",
        [&replica],
    )?;
    let searched = |thread: &str, at: &str| {
        store.conn.execute(
            "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
            params![
                at,
                thread,
                json!({"kind":"webSearch","threadId":thread}).to_string()
            ],
        )
    };
    searched(&lead, "2026-11-05T00:01:00.000Z")?;
    // Outside the retention, and a replica's, which this host never sent.
    searched(&lead, "2026-09-01T00:00:00.000Z")?;
    searched(&replica, "2026-11-05T00:02:00.000Z")?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let mut query = query("00:00", "00:10", 300);
    query.today = Some("2026-11-05T00:00:00Z".into());
    let quota = analytics::Quota {
        used: 9,
        limit: 500,
    };
    let first = analytics::read(root.path(), &store.host, &query, now, quota)?;
    assert_eq!(group(&first, Some("w"), false).searches, vec![1, 0]);
    assert!(first.groups.iter().all(|group| group.warp.is_some()));
    let summary = first.web_search.as_ref().unwrap();
    assert_eq!((summary.today.top_level, summary.quota), (1, quota));
    assert_eq!(summary.threads.len(), 1);
    assert_eq!(summary.threads[0].title.as_deref(), Some("Sampling"));

    searched(&lead, "2026-11-05T00:06:00.000Z")?;
    searched(&lead, "2026-11-05T00:07:00.000Z")?;
    let second = analytics::read(root.path(), &store.host, &query, now, quota)?;
    assert_eq!(group(&second, Some("w"), false).searches, vec![1, 2]);
    let row = &second.web_search.as_ref().unwrap().threads[0];
    assert_eq!(
        (row.count, row.last.as_str()),
        (3, "2026-11-05T00:07:00.000Z")
    );
    analytics::forget(root.path());
    assert_eq!(
        analytics::read(root.path(), &store.host, &query, now, quota)?,
        second
    );
    Ok(())
}

#[test]
fn hosted_searches_count_from_their_call_events_beside_serper_queries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lead = create(&mut store, Some("w"), None)?;
    let mut searched = call_event("00:01", "00:02", 10);
    searched["usage"]["web_search_requests"] = json!(3);
    insert(&store, &lead, searched)?;
    // A call that ran no hosted search, as every older call event reads.
    insert(&store, &lead, call_event("00:06", "00:07", 10))?;
    store.conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
        params![
            "2026-11-05T00:08:00.000Z",
            lead,
            json!({"kind":"webSearch","threadId":lead}).to_string()
        ],
    )?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let mut query = query("00:00", "00:10", 300);
    query.today = Some("2026-11-05T00:00:00Z".into());
    let series = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(
        group(&series, Some("w"), false).searches,
        vec![3, 1],
        "hosted searches count when their call completed, Serper queries when sent"
    );
    let summary = series.web_search.as_ref().unwrap();
    assert_eq!(summary.today.top_level, 4);
    assert_eq!(
        (summary.threads[0].count, summary.threads[0].last.as_str()),
        (4, "2026-11-05T00:08:00.000Z")
    );
    Ok(())
}

#[test]
fn linked_hosts_add_their_searches_and_an_older_host_is_named_missing() -> Result<()> {
    let query = query("00:00", "00:10", 300);
    let with = |searches: &[Search], threads: &HashMap<String, ThreadInfo>| -> Result<Series> {
        let mut series = series(&query, &[], &[], threads, at("00:10"))?;
        add_searches(&mut series, &query, searches, threads, at("00:10"), QUOTA)?;
        Ok(series)
    };
    let mine = with(
        &[search("a", "00:01")],
        &threads(&[("a", Some("w"), false)]),
    )?;
    let theirs = with(
        &[search("b", "00:02"), search("b", "00:06")],
        &threads(&[("b", Some("w"), false)]),
    )?;
    // A build before searches: its groups have no searches field at all.
    let mut older = serde_json::to_value(series(
        &query,
        &[call("c", "00:01", "00:02")],
        &[],
        &threads(&[("c", None, true)]),
        at("00:10"),
    )?)?;
    for group in older["groups"].as_array_mut().unwrap() {
        group.as_object_mut().unwrap().remove("searches");
    }
    let combined = analytics::combine(
        mine,
        analytics::HostPart {
            host: "mac".into(),
            name: "Mac".into(),
            included: true,
            reason: None,
        },
        vec![
            (
                "vm".into(),
                "vm-alex".into(),
                Ok(serde_json::to_value(&theirs)?),
            ),
            ("old".into(), "old-host".into(), Ok(older)),
        ],
    );
    assert!(combined.hosts.iter().all(|host| host.included));
    assert_eq!(group(&combined, Some("w"), false).searches, vec![2, 1]);
    assert_eq!(group(&combined, None, true).searches, vec![0, 0]);
    let summary = combined.web_search.as_ref().unwrap();
    assert_eq!(
        summary.quota,
        analytics::Quota {
            used: 2 * QUOTA.used,
            limit: 2 * QUOTA.limit
        }
    );
    assert_eq!(summary.missing, ["old-host"]);
    let rows: Vec<_> = summary
        .threads
        .iter()
        .map(|row| (row.thread.as_str(), row.count))
        .collect();
    assert_eq!(rows, [("b", 2), ("a", 1)]);
    Ok(())
}

#[test]
fn the_quota_is_each_hosts_own_count_not_the_windows_day() -> Result<()> {
    // The window is in Los Angeles, its day starting at 08:00 UTC; a host
    // on UTC counted a 02:00 search against today's limit.
    let mut query = query("00:00", "09:00", 3_600);
    query.today = Some("2026-11-05T08:00:00Z".into());
    let threads = threads(&[("a", None, false)]);
    let mut series = series(&query, &[], &[], &threads, at("09:00"))?;
    let quota = analytics::Quota {
        used: 1,
        limit: 10_000,
    };
    add_searches(
        &mut series,
        &query,
        &[search("a", "02:00")],
        &threads,
        at("09:00"),
        quota,
    )?;
    let summary = series.web_search.as_ref().unwrap();
    assert_eq!((summary.today.top_level, summary.today.subagent), (0, 0));
    assert_eq!(summary.quota, quota);
    assert_eq!(group(&series, None, false).searches[2], 1);
    Ok(())
}

/// Records `body` in `thread` at `at` (RFC 3339).
fn record(store: &Store, thread: &str, at: &str, body: serde_json::Value) -> Result<()> {
    store.conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
        params![at, thread, body.to_string()],
    )?;
    Ok(())
}

/// A call event requested at `start` and completed at `end` (RFC 3339).
fn completed(start: &str, end: &str, input: u64) -> serde_json::Value {
    json!({
        "kind": "call",
        "responseId": Uuid::new_v4().to_string(),
        "requestedAt": start,
        "startedAt": start,
        "completedAt": end,
        "usage": {"input_tokens": input, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 1},
    })
}

#[test]
fn a_window_older_than_the_cache_reads_its_calls_from_the_store() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lead = create(&mut store, Some("w"), None)?;
    let child = create(&mut store, None, Some(&lead))?;
    let search = json!({"kind":"webSearch"});
    // Two months back: a request stopped across the window's start, a call
    // and a search inside it, and a child's call across its end.
    let old = |clock: &str| format!("2026-09-05T{clock}:00.000Z");
    record(
        &store,
        &lead,
        "2026-09-04T23:58:00.000Z",
        json!({"kind":"context"}),
    )?;
    record(
        &store,
        &lead,
        &old("00:02"),
        json!({"kind":"status","status":"idle"}),
    )?;
    record(&store, &lead, &old("00:03"), json!({"kind":"context"}))?;
    record(
        &store,
        &lead,
        &old("00:04"),
        completed(&old("00:03"), &old("00:04"), 10),
    )?;
    record(&store, &lead, &old("00:06"), search.clone())?;
    record(&store, &child, &old("00:09"), json!({"kind":"context"}))?;
    record(
        &store,
        &child,
        &old("00:12"),
        completed(&old("00:09"), &old("00:12"), 7),
    )?;
    record(&store, &child, &old("00:13"), search)?;
    // And a call today, for the summary.
    record(
        &store,
        &lead,
        "2026-11-05T00:01:00.000Z",
        json!({"kind":"context"}),
    )?;
    record(
        &store,
        &lead,
        "2026-11-05T00:02:00.000Z",
        completed("2026-11-05T00:01:00.000Z", "2026-11-05T00:02:00.000Z", 5),
    )?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let query = Query {
        from: old("00:00"),
        to: old("00:10"),
        bucket: 300,
        today: Some("2026-11-05T00:00:00Z".into()),
        hosts: false,
        starts: None,
        latency: false,
    };
    let series = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    let lead_group = group(&series, Some("w"), false);
    assert_eq!(lead_group.input, vec![10, 0]);
    assert_eq!(lead_group.sampling, vec![0.6, 0.0]);
    assert_eq!(lead_group.searches, vec![0, 1]);
    let child_group = group(&series, None, true);
    assert_eq!(child_group.input, vec![0, 0], "its call completed later");
    assert_eq!(child_group.sampling, vec![0.0, 0.2]);
    assert_eq!(series.peaks.all, vec![1, 1]);
    assert_eq!(series.today.top_level.tokens, 6);
    let searches = series.web_search.as_ref().unwrap();
    assert_eq!(searches.threads.len(), 1);
    assert_eq!(searches.threads[0].last, old("00:06"));
    assert_eq!(series.first.as_deref(), Some("2026-09-04T23:58:00.000Z"));
    // A fresh daemon reads the same.
    analytics::forget(root.path());
    assert_eq!(
        analytics::read(root.path(), &store.host, &query, now, QUOTA)?,
        series
    );
    // The recent window still says how far back the page reaches.
    let recent = analytics::read(
        root.path(),
        &store.host,
        &self::query("00:00", "00:10", 300),
        now,
        QUOTA,
    )?;
    assert_eq!(recent.first, series.first);
    assert_eq!(group(&recent, Some("w"), false).input, vec![5, 0]);

    // Deleted history is gone from the next read.
    store.conn.execute(
        "DELETE FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='call'",
        [&lead],
    )?;
    let after = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
    assert_eq!(group(&after, Some("w"), false).input, vec![0, 0]);
    Ok(())
}

/// A small deterministic generator, so a failure replays.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

/// Turns for `thread` from `from` to `to` (epoch seconds), as the daemon
/// records them: requests answered, stopped, interrupted by a restart, a
/// compaction alone or beside a turn, and web searches.
fn turns(
    thread: &str,
    from: i64,
    to: i64,
    random: &mut Lcg,
) -> Vec<(i64, String, serde_json::Value)> {
    let iso = |seconds: i64| {
        chrono::DateTime::from_timestamp(seconds, 0)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string()
    };
    let mut events = Vec::new();
    let mut push = |at: i64, body: serde_json::Value| events.push((at, thread.to_owned(), body));
    let call = |start: i64, end: i64, input: u64, compaction: bool, hosted: u64| {
        let mut body = completed(&iso(start), &iso(end), input);
        body["compaction"] = json!(compaction);
        body["usage"]["web_search_requests"] = json!(hosted);
        body
    };
    let mut at = from;
    while at < to {
        at += 60 + random.below(3 * 3_600) as i64;
        push(at, json!({"kind":"status","status":"running"}));
        let mut ended = false;
        for _ in 0..1 + random.below(6) {
            let took = 10 + random.below(1_200) as i64;
            match random.below(10) {
                0 => {
                    // Stopped before its call.
                    push(at, json!({"kind":"context"}));
                    at += took;
                    push(at, json!({"kind":"status","status":"idle"}));
                    ended = true;
                    break;
                }
                1 => {
                    // Interrupted: the restart names when the daemon stopped.
                    push(at, json!({"kind":"context"}));
                    let stopped = at + took;
                    at = stopped + 600 + random.below(7_200) as i64;
                    push(
                        at,
                        json!({"kind":"status","status":"waiting","interruptedAt":iso(stopped)}),
                    );
                    at += 5;
                    push(at, json!({"kind":"status","status":"idle"}));
                    ended = true;
                    break;
                }
                2 => {
                    push(at, json!({"kind":"compacting","compacting":true}));
                    at += took;
                    push(at, call(at - took, at, 1_000, true, 0));
                    push(at, json!({"kind":"compacting","compacting":false}));
                }
                3 => {
                    // A compaction beside the turn's request, finishing
                    // before or after it.
                    let request = at;
                    push(at, json!({"kind":"context"}));
                    let compaction = at + 1 + random.below(30) as i64;
                    push(compaction, json!({"kind":"compacting","compacting":true}));
                    let answered = request + took;
                    let compacted = compaction + 10 + random.below(1_200) as i64;
                    let mut ends = [
                        (answered, call(request, answered, 300, false, 0)),
                        (compacted, call(compaction, compacted, 900, true, 0)),
                    ];
                    ends.sort_by_key(|(at, _)| *at);
                    for (end, body) in ends {
                        push(end, body);
                    }
                    at = answered.max(compacted);
                    push(at, json!({"kind":"compacting","compacting":false}));
                }
                kind => {
                    push(at, json!({"kind":"context"}));
                    if kind == 4 {
                        push(at + took / 2, json!({"kind":"webSearch"}));
                    }
                    at += took;
                    let hosted = if kind == 5 { 2 } else { 0 };
                    push(
                        at,
                        call(at - took, at, 100 + random.below(10_000), false, hosted),
                    );
                }
            }
            at += random.below(120) as i64;
        }
        if !ended {
            push(at, json!({"kind":"status","status":"idle"}));
        }
    }
    events.retain(|(at, ..)| *at < to);
    events
}

#[test]
fn the_store_reads_any_window_as_the_cache_does_across_its_chunks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lead = create(&mut store, Some("w1"), None)?;
    let child = create(&mut store, Some("w1"), Some(&lead))?;
    let other = create(&mut store, Some("w2"), None)?;
    let loose = create(&mut store, None, None)?;
    let replica = create(&mut store, Some("w2"), None)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','another-host') WHERE id=?1",
        [&replica],
    )?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T12:00:00Z")?.to_utc();
    let from = ms("2026-11-03T00:00:00Z") / 1_000;
    let mut random = Lcg(7);
    let mut events: Vec<_> = [&lead, &child, &other, &loose, &replica]
        .into_iter()
        .flat_map(|thread| turns(thread, from, now.timestamp(), &mut random))
        .collect();
    // Requests stopped and interrupted across midnights, where the store
    // keeps its day ranges: a chunk after midnight learns of them only
    // from the day before.
    let night = create(&mut store, None, None)?;
    let second = |at: &str| ms(at) / 1_000;
    for (at, body) in [
        ("2026-11-03T23:50:00Z", json!({"kind":"context"})),
        (
            "2026-11-04T00:20:00Z",
            json!({"kind":"status","status":"idle"}),
        ),
        ("2026-11-04T23:40:00Z", json!({"kind":"context"})),
        (
            "2026-11-05T01:00:00Z",
            json!({"kind":"status","status":"waiting","interruptedAt":"2026-11-05T00:30:00.000Z"}),
        ),
    ] {
        events.push((second(at), night.clone(), body));
    }
    // The lead is still waiting on its newest request.
    events.push((
        now.timestamp() - 90,
        lead.clone(),
        json!({"kind":"context"}),
    ));
    events.sort_by_key(|(at, ..)| *at);
    for (at, thread, body) in &events {
        let at = chrono::DateTime::from_timestamp(*at, 0)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        record(&store, thread, &at, body.clone())?;
    }
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.status','running') WHERE id=?1",
        [&lead],
    )?;
    assert!(events.len() > 300, "{} events", events.len());

    let windows = [
        ("2026-11-03T00:00:00Z", 300),
        ("2026-11-03T00:00:00Z", 3_600),
        ("2026-11-04T06:00:00Z", 900),
        ("2026-11-03T00:00:00Z", 86_400),
    ];
    for (start, bucket) in windows {
        let query = Query {
            from: start.into(),
            to: now.to_rfc3339(),
            bucket,
            today: Some("2026-11-05T00:00:00Z".into()),
            hosts: false,
            starts: None,
            latency: false,
        };
        let cached = analytics::read(root.path(), &store.host, &query, now, QUOTA)?;
        assert!(
            cached
                .groups
                .iter()
                .any(|group| group.input.iter().any(|tokens| *tokens > 0))
        );
        assert_eq!(cached.in_flight.top_level, 1);
        // Chunks an hour, seven hours, and a day long put chunk edges
        // inside requests, calls, and compactions.
        for chunk in [3_600_000, 7 * 3_600_000, 86_400_000] {
            let read =
                analytics::read_history(root.path(), &store.host, &query, now, QUOTA, chunk)?;
            assert_eq!(
                read, cached,
                "window from {start}, {bucket}s buckets, {chunk} ms chunks"
            );
        }
    }
    Ok(())
}

#[test]
fn linked_hosts_reach_back_to_the_earliest_first_request() -> Result<()> {
    let query = query("00:00", "00:10", 300);
    let with_first = |first: Option<&str>| -> Result<Series> {
        let mut series = series(&query, &[], &[], &HashMap::new(), at("00:10"))?;
        series.first = first.map(str::to_owned);
        Ok(series)
    };
    let me = || analytics::HostPart {
        host: "mac".into(),
        name: "Mac".into(),
        included: true,
        reason: None,
    };
    let combined = analytics::combine(
        with_first(Some("2026-10-01T00:00:00.000Z"))?,
        me(),
        vec![
            (
                "vm".into(),
                "vm-alex".into(),
                Ok(serde_json::to_value(with_first(Some(
                    "2026-08-01T00:00:00.000Z",
                ))?)?),
            ),
            (
                "old".into(),
                "old-host".into(),
                Ok(serde_json::to_value(with_first(None)?)?),
            ),
        ],
    );
    assert_eq!(combined.first.as_deref(), Some("2026-08-01T00:00:00.000Z"));
    let combined = analytics::combine(
        with_first(None)?,
        me(),
        vec![(
            "vm".into(),
            "vm-alex".into(),
            Ok(serde_json::to_value(with_first(Some(
                "2026-08-01T00:00:00.000Z",
            ))?)?),
        )],
    );
    assert_eq!(combined.first.as_deref(), Some("2026-08-01T00:00:00.000Z"));
    Ok(())
}

/// A window `minutes` long from `from` (RFC 3339) in five-minute buckets.
fn window(from: &str, minutes: i64) -> Query {
    let to =
        chrono::DateTime::parse_from_rfc3339(from).unwrap() + chrono::Duration::minutes(minutes);
    Query {
        from: from.into(),
        to: to.to_rfc3339(),
        bucket: 300,
        today: None,
        hosts: false,
        starts: None,
        latency: false,
    }
}

#[test]
fn a_call_recorded_the_day_after_it_was_requested_samples_on_both_days() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let lead = create(&mut store, None, None)?;
    let other = create(&mut store, None, None)?;
    // Another thread's turn ended just before midnight, after the call was
    // requested; the call's own thread recorded nothing until it completed.
    record(
        &store,
        &other,
        "2026-09-04T23:59:00.000Z",
        json!({"kind":"status","status":"idle"}),
    )?;
    record(
        &store,
        &lead,
        "2026-09-05T00:02:00.000Z",
        completed("2026-09-04T23:58:00.000Z", "2026-09-05T00:02:00.000Z", 10),
    )?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let before = analytics::read(
        root.path(),
        &store.host,
        &window("2026-09-04T23:55:00Z", 5),
        now,
        QUOTA,
    )?;
    assert_eq!(group(&before, None, false).sampling, vec![0.4]);
    assert_eq!(before.peaks.all, vec![1]);
    assert_eq!(before.first.as_deref(), Some("2026-09-04T23:58:00.000Z"));
    Ok(())
}

#[test]
fn history_reaches_a_thread_this_host_came_to_own() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, None, None)?;
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','another-host') WHERE id=?1",
        [&thread],
    )?;
    record(
        &store,
        &thread,
        "2026-09-05T00:01:00.000Z",
        json!({"kind":"context"}),
    )?;
    record(
        &store,
        &thread,
        "2026-09-05T00:02:00.000Z",
        completed("2026-09-05T00:01:00.000Z", "2026-09-05T00:02:00.000Z", 99),
    )?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let old = window("2026-09-05T00:00:00Z", 5);
    let another = analytics::read(root.path(), &store.host, &old, now, QUOTA)?;
    assert!(another.groups.is_empty());
    assert_eq!(another.first, None);
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host',?2) WHERE id=?1",
        params![thread, store.host],
    )?;
    let owned = analytics::read(root.path(), &store.host, &old, now, QUOTA)?;
    assert_eq!(group(&owned, None, false).input, vec![99]);
    assert_eq!(owned.first.as_deref(), Some("2026-09-05T00:01:00.000Z"));
    assert_ne!(owned.history, another.history);
    Ok(())
}

#[test]
fn the_history_token_changes_when_older_history_or_its_grouping_does() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let thread = create(&mut store, Some("w"), None)?;
    record(
        &store,
        &thread,
        "2026-09-05T00:01:00.000Z",
        json!({"kind":"context"}),
    )?;
    record(
        &store,
        &thread,
        "2026-09-05T00:02:00.000Z",
        completed("2026-09-05T00:01:00.000Z", "2026-09-05T00:02:00.000Z", 5),
    )?;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();
    let recent = query("00:00", "00:10", 300);
    let token = || -> Result<Option<String>> {
        Ok(analytics::read(root.path(), &store.host, &recent, now, QUOTA)?.history)
    };
    let first = token()?;
    assert!(first.is_some());
    // A new call leaves older windows as they were.
    record(
        &store,
        &thread,
        "2026-11-05T00:01:00.000Z",
        json!({"kind":"context"}),
    )?;
    assert_eq!(token()?, first);
    // A search recorded now with an older time, as a clock set back would
    // write it, changes them.
    record(
        &store,
        &thread,
        "2026-09-05T00:03:00.000Z",
        json!({"kind":"webSearch"}),
    )?;
    let backdated = token()?;
    assert_ne!(backdated, first);
    let first = backdated;
    // Deleting an old call changes them, though the cache never held it.
    store.conn.execute(
        "DELETE FROM events WHERE thread_id=?1 AND at<'2026-10-01'",
        [&thread],
    )?;
    let deleted = token()?;
    assert_ne!(deleted, first);
    // So does moving the thread to another warp.
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.warp','other') WHERE id=?1",
        [&thread],
    )?;
    assert_ne!(token()?, deleted);

    // Across hosts, the token names each host's, and which hosts count.
    let mine = analytics::read(root.path(), &store.host, &recent, now, QUOTA)?;
    let mut theirs = series(&recent, &[], &[], &HashMap::new(), at("00:10"))?;
    theirs.history = Some("theirs".into());
    let me = || analytics::HostPart {
        host: "mac".into(),
        name: "Mac".into(),
        included: true,
        reason: None,
    };
    let both = analytics::combine(
        mine,
        me(),
        vec![("vm".into(), "vm".into(), Ok(serde_json::to_value(&theirs)?))],
    );
    let mine = analytics::read(root.path(), &store.host, &recent, now, QUOTA)?;
    let alone = analytics::combine(
        mine,
        me(),
        vec![("vm".into(), "vm".into(), Err(anyhow::anyhow!("offline")))],
    );
    assert!(both.history.as_deref().unwrap().contains("vm=theirs"));
    assert_ne!(both.history, alone.history);
    Ok(())
}

#[test]
fn log_histogram_quantiles_are_accurate_associative_and_bounded() {
    use crate::analytics::{LATENCY_BUCKET_GAMMA, LATENCY_SUMMARY_GAMMA, LogHistogram};

    // Deterministic skewed distribution spanning 10 ms to 300_000 ms (5 min).
    let mut raw: Vec<u32> = Vec::new();
    for i in 0..1_000u32 {
        let value = match i % 20 {
            0..=11 => 120 + (i * 17) % 1_800,
            12..=17 => 2_000 + (i * 131) % 18_000,
            18 => 25_000 + (i * 997) % 90_000,
            _ => 120_000 + (i * 1_511) % 180_000,
        };
        raw.push(value);
    }
    let mut sorted = raw.clone();
    sorted.sort_unstable();
    let exact = |p: f64| -> f64 {
        let rank = ((p * sorted.len() as f64).ceil().max(1.0) as usize).min(sorted.len()) - 1;
        f64::from(sorted[rank])
    };

    for (gamma, max_rel_err) in [
        (LATENCY_SUMMARY_GAMMA, 0.011),
        (LATENCY_BUCKET_GAMMA, 0.026),
    ] {
        let mut whole = LogHistogram::default();
        for &v in &raw {
            whole.add(v, gamma);
        }
        for p in [0.5, 0.9, 0.95, 0.99] {
            let est = whole.quantile(p, gamma).unwrap();
            let truth = exact(p);
            let rel = (est - truth).abs() / truth;
            assert!(
                rel <= max_rel_err,
                "gamma={gamma} p={p}: est={est}, truth={truth}, rel={rel}"
            );
        }
        // Monotonicity and clamping to [min, max].
        let p50 = whole.quantile(0.5, gamma).unwrap();
        let p90 = whole.quantile(0.9, gamma).unwrap();
        let p95 = whole.quantile(0.95, gamma).unwrap();
        assert!(
            f64::from(whole.min) <= p50 && p50 <= p90 && p90 <= p95 && p95 <= f64::from(whole.max)
        );

        // Multi-host associativity & commutativity: splitting arbitrarily across 3 hosts
        // and merging in either order produces the EXACT same LogHistogram as whole.
        let (mut a, mut b, mut c) = (
            LogHistogram::default(),
            LogHistogram::default(),
            LogHistogram::default(),
        );
        for (idx, &v) in raw.iter().enumerate() {
            match idx % 3 {
                0 => a.add(v, gamma),
                1 => b.add(v, gamma),
                _ => c.add(v, gamma),
            }
        }
        let mut ab_c = a.clone();
        ab_c.merge(&b);
        ab_c.merge(&c);
        let mut c_ba = c.clone();
        let mut ba = b.clone();
        ba.merge(&a);
        c_ba.merge(&ba);
        assert_eq!(ab_c, whole);
        assert_eq!(c_ba, whole);
    }

    // Single-sample and zero-ms edge cases return exact values.
    let mut single = LogHistogram::default();
    single.add(1_234, LATENCY_SUMMARY_GAMMA);
    assert_eq!(single.quantile(0.5, LATENCY_SUMMARY_GAMMA), Some(1_234.0));
    assert_eq!(single.quantile(0.95, LATENCY_SUMMARY_GAMMA), Some(1_234.0));

    let mut zero = LogHistogram::default();
    zero.add(0, LATENCY_SUMMARY_GAMMA);
    assert_eq!(zero.quantile(0.5, LATENCY_SUMMARY_GAMMA), Some(0.0));
    assert_eq!(
        LogHistogram::default().quantile(0.5, LATENCY_SUMMARY_GAMMA),
        None
    );
}

#[test]
fn latency_aggregation_handles_modern_legacy_retries_compaction_and_chunk_parity() -> Result<()> {
    use river_pilot_harness::{Credential, RouteKind};

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let main_thread = create(&mut store, Some("w"), None)?;
    let sub_thread = create(&mut store, Some("w"), Some(&main_thread))?;

    // 1. Modern PR 1 call (effort, firstVisibleAt, attemptRequestedAt after retry backoff,
    // explicit provider/route, decode_ms = 2000 ms, output = 100 tok -> 50.0 tok/s -> 500 deci-tps).
    record(
        &store,
        &main_thread,
        "2026-11-05T00:01:00.000Z",
        json!({"kind": "context"}),
    )?;
    record(
        &store,
        &main_thread,
        "2026-11-05T00:01:05.000Z",
        json!({"kind": "retry", "retry": {"attempt": 2}, "discarded": []}),
    )?;
    record(
        &store,
        &main_thread,
        "2026-11-05T00:01:33.000Z",
        json!({
            "kind": "call",
            "requestedAt": "2026-11-05T00:01:00.000Z",
            "attemptRequestedAt": "2026-11-05T00:01:30.000Z",
            "startedAt": "2026-11-05T00:01:30.400Z",
            "firstItemAt": "2026-11-05T00:01:31.000Z",
            "firstVisibleAt": "2026-11-05T00:01:32.000Z",
            "completedAt": "2026-11-05T00:01:33.000Z",
            "attempts": 2,
            "usage": {"input_tokens": 500, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 100},
            "routing": {
                "baseUrl": "https://relay.example/v1",
                "model": "claude-opus-4-6",
                "effort": "high",
                "provider": "acme-gw",
                "providerName": "Acme Gateway",
                "route": "gateway",
                "auth": "session"
            }
        }),
    )?;

    // 2. Legacy call (no effort, no firstVisibleAt, no attemptRequestedAt, no provider/route):
    // resolved read-time via ProviderResolver, counts toward TTFT/Total/decode_tps and legacy counters.
    record(
        &store,
        &sub_thread,
        "2026-11-05T00:06:00.000Z",
        json!({"kind": "context"}),
    )?;
    record(
        &store,
        &sub_thread,
        "2026-11-05T00:06:02.500Z",
        json!({
            "kind": "call",
            "requestedAt": "2026-11-05T00:06:00.000Z",
            "startedAt": "2026-11-05T00:06:00.200Z",
            "firstItemAt": "2026-11-05T00:06:00.500Z",
            "completedAt": "2026-11-05T00:06:02.500Z",
            "usage": {"input_tokens": 200, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 80},
            "routing": {
                "baseUrl": "https://api.anthropic.com/v1/",
                "model": "claude-opus-4-6",
                "auth": "env"
            }
        }),
    )?;

    // 3. Legacy retried call (no attemptRequestedAt + preceding retry event): excluded from latency
    // so retry backoff sleep does not skew percentiles, while still counted in tokens/sampling.
    record(
        &store,
        &main_thread,
        "2026-11-05T00:07:00.000Z",
        json!({"kind": "context"}),
    )?;
    record(
        &store,
        &main_thread,
        "2026-11-05T00:07:02.000Z",
        json!({"kind": "retry", "retry": {"attempt": 2}, "discarded": ["m1"]}),
    )?;
    record(
        &store,
        &main_thread,
        "2026-11-05T00:07:45.000Z",
        json!({
            "kind": "call",
            "requestedAt": "2026-11-05T00:07:00.000Z",
            "startedAt": "2026-11-05T00:07:40.000Z",
            "firstItemAt": "2026-11-05T00:07:41.000Z",
            "completedAt": "2026-11-05T00:07:45.000Z",
            "usage": {"input_tokens": 100, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 20},
            "routing": {
                "baseUrl": "https://api.anthropic.com/v1",
                "model": "claude-opus-4-6",
                "auth": "env"
            }
        }),
    )?;

    // 4. Compaction call & short-output decode guard (< 10 tokens or < 100 ms):
    // compaction is excluded from latency entirely; tiny call counts in latency but omits decode_tps.
    record(
        &store,
        &main_thread,
        "2026-11-05T00:08:05.000Z",
        json!({
            "kind": "call",
            "requestedAt": "2026-11-05T00:08:00.000Z",
            "attemptRequestedAt": "2026-11-05T00:08:00.000Z",
            "startedAt": "2026-11-05T00:08:00.500Z",
            "firstItemAt": "2026-11-05T00:08:01.000Z",
            "completedAt": "2026-11-05T00:08:05.000Z",
            "compaction": true,
            "usage": {"input_tokens": 1000, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 200},
            "routing": {
                "baseUrl": "https://relay.example/v1",
                "model": "claude-opus-4-6",
                "provider": "acme-gw",
                "providerName": "Acme Gateway",
                "route": "gateway",
                "auth": "session"
            }
        }),
    )?;
    record(
        &store,
        &main_thread,
        "2026-11-05T00:09:00.550Z",
        json!({
            "kind": "call",
            "requestedAt": "2026-11-05T00:09:00.000Z",
            "attemptRequestedAt": "2026-11-05T00:09:00.000Z",
            "startedAt": "2026-11-05T00:09:00.400Z",
            "firstItemAt": "2026-11-05T00:09:00.500Z",
            "firstVisibleAt": "2026-11-05T00:09:00.510Z",
            "completedAt": "2026-11-05T00:09:00.550Z",
            "usage": {"input_tokens": 50, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 5},
            "routing": {
                "baseUrl": "https://relay.example/v1",
                "model": "tiny-model",
                "effort": "low",
                "provider": "acme-gw",
                "providerName": "Acme Gateway",
                "route": "gateway",
                "auth": "session"
            }
        }),
    )?;

    let mut anthropic = crate::provider::Provider::new(
        "anthropic",
        crate::provider::Api::Messages,
        "https://api.anthropic.com/v1",
        Credential::Env("ANTHROPIC_API_KEY".into()),
    );
    anthropic.name = "Anthropic".into();
    anthropic.preset = "anthropic".into();
    let resolver = analytics::ProviderResolver::from_providers(&[anthropic]);

    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T00:10:00Z")?.to_utc();

    // Without latency=true (older callers), Series::latency is omitted completely.
    let without = analytics::read_with_providers(
        root.path(),
        &store.host,
        &query("00:00", "00:10", 300),
        now,
        QUOTA,
        &resolver,
    )?;
    assert!(without.latency.is_none());
    assert!(serde_json::to_value(&without)?.get("latency").is_none());

    // With latency=true, both cached and chunked history reads match exactly.
    let mut with_latency = query("00:00", "00:10", 300);
    with_latency.latency = true;
    let cached = analytics::read_with_providers(
        root.path(),
        &store.host,
        &with_latency,
        now,
        QUOTA,
        &resolver,
    )?;
    let chunked = analytics::read_history_with_providers(
        root.path(),
        &store.host,
        &with_latency,
        now,
        QUOTA,
        &resolver,
        300_000,
    )?;
    assert_eq!(chunked, cached);

    let lat = cached.latency.as_ref().expect("latency returned");
    assert!(lat.missing.is_empty());
    assert_eq!(lat.legacy_missing_effort, 1);
    assert_eq!(lat.legacy_missing_visible, 1);
    assert_eq!(lat.summary.len(), 3);

    // Modern retried call used attemptRequestedAt (TTFT=1000ms, firstVisible=2000ms, total=3000ms,
    // NOT 33000ms with 30s backoff), decode=50.0 tok/s (500 deci-tps), retried=1.
    let modern = lat
        .summary
        .iter()
        .find(|c| c.model == "claude-opus-4-6" && c.effort.as_deref() == Some("high"))
        .expect("modern cell");
    assert_eq!(modern.provider, "acme-gw");
    assert_eq!(modern.provider_name, "Acme Gateway");
    assert_eq!(modern.route, RouteKind::Gateway);
    assert!(!modern.subagent);
    assert_eq!(modern.n, 1);
    assert_eq!(modern.retried, 1);
    assert_eq!(modern.ttft.min, 1_000);
    assert_eq!(modern.first_visible.min, 2_000);
    assert_eq!(modern.total.min, 3_000);
    assert_eq!(modern.decode_tps.min, 500);

    // Legacy subagent call resolved via ProviderResolver -> Anthropic Direct, effort=None,
    // first_visible empty, TTFT=500ms, total=2500ms, decode=40.0 tok/s (400 deci-tps).
    let legacy = lat
        .summary
        .iter()
        .find(|c| c.model == "claude-opus-4-6" && c.effort.is_none())
        .expect("legacy cell");
    assert_eq!(legacy.provider, "anthropic");
    assert_eq!(legacy.provider_name, "Anthropic");
    assert_eq!(legacy.route, RouteKind::Direct);
    assert!(legacy.subagent);
    assert_eq!(legacy.n, 1);
    assert_eq!(legacy.retried, 0);
    assert_eq!(legacy.ttft.min, 500);
    assert!(legacy.first_visible.is_empty());
    assert_eq!(legacy.total.min, 2_500);
    assert_eq!(legacy.decode_tps.min, 400);

    // Tiny call: total=550ms, ttft=500ms, first_visible=510ms, decode_tps skipped (< 100ms & < 10 tok).
    let tiny = lat
        .summary
        .iter()
        .find(|c| c.model == "tiny-model")
        .expect("tiny cell");
    assert_eq!(tiny.n, 1);
    assert_eq!(tiny.total.min, 550);
    assert!(tiny.decode_tps.is_empty());

    // Sparse buckets match call completion buckets (0 for 00:01, 1 for 00:06 and 00:09).
    assert_eq!(lat.buckets.len(), 3);
    let modern_idx = lat
        .summary
        .iter()
        .position(|c| c.model == "claude-opus-4-6" && c.effort.as_deref() == Some("high"))
        .unwrap();
    let bucket0 = lat
        .buckets
        .iter()
        .find(|b| b.cell == modern_idx)
        .expect("modern bucket");
    assert_eq!(bucket0.bucket, 0);
    assert_eq!(bucket0.total.count, 1);
    Ok(())
}

#[test]
fn combine_merges_multi_host_latency_and_marks_older_peers_missing() -> Result<()> {
    use crate::analytics::{
        LATENCY_BUCKET_GAMMA, LATENCY_SUMMARY_GAMMA, Latency, LatencyBucket, LatencyCell,
        LogHistogram,
    };
    use river_pilot_harness::RouteKind;

    let mut q = query("00:00", "00:10", 300);
    q.latency = true;

    let make_cell = |host: &str, model: &str, ttft_ms: u32, total_ms: u32| -> LatencyCell {
        let mut ttft = LogHistogram::default();
        ttft.add(ttft_ms, LATENCY_SUMMARY_GAMMA);
        let mut total = LogHistogram::default();
        total.add(total_ms, LATENCY_SUMMARY_GAMMA);
        LatencyCell {
            host: host.into(),
            provider: "acme".into(),
            provider_name: "Acme".into(),
            route: RouteKind::Gateway,
            model: model.into(),
            effort: Some("high".into()),
            subagent: false,
            n: 1,
            retried: 0,
            ttft,
            first_visible: LogHistogram::default(),
            total,
            decode_tps: LogHistogram::default(),
        }
    };

    let mut mine = series(&q, &[], &[], &HashMap::new(), at("00:10"))?;
    let mut b0 = LogHistogram::default();
    b0.add(800, LATENCY_BUCKET_GAMMA);
    mine.latency = Some(Latency {
        summary: vec![make_cell("local-placeholder", "m1", 800, 2_000)],
        buckets: vec![LatencyBucket {
            bucket: 0,
            cell: 0,
            ttft: b0,
            first_visible: LogHistogram::default(),
            total: LogHistogram::default(),
            decode_tps: LogHistogram::default(),
        }],
        legacy_missing_effort: 2,
        legacy_missing_visible: 3,
        ..Latency::default()
    });

    let mut peer_new = series(&q, &[], &[], &HashMap::new(), at("00:10"))?;
    let mut b1 = LogHistogram::default();
    b1.add(1_500, LATENCY_BUCKET_GAMMA);
    peer_new.latency = Some(Latency {
        summary: vec![make_cell("vm-internal-id", "m1", 1_500, 4_000)],
        buckets: vec![LatencyBucket {
            bucket: 1,
            cell: 0,
            ttft: b1,
            first_visible: LogHistogram::default(),
            total: LogHistogram::default(),
            decode_tps: LogHistogram::default(),
        }],
        legacy_missing_effort: 4,
        legacy_missing_visible: 5,
        ..Latency::default()
    });

    // Older peer daemon omits `latency` altogether.
    let mut peer_old = serde_json::to_value(series(&q, &[], &[], &HashMap::new(), at("00:10"))?)?;
    peer_old.as_object_mut().unwrap().remove("latency");

    let combined = analytics::combine(
        mine,
        analytics::HostPart {
            host: "mac".into(),
            name: "Mac".into(),
            included: true,
            reason: None,
        },
        vec![
            (
                "vm".into(),
                "vm-alex".into(),
                Ok(serde_json::to_value(&peer_new)?),
            ),
            ("old".into(), "old-box".into(), Ok(peer_old)),
        ],
    );

    let lat = combined.latency.as_ref().expect("combined latency");
    assert_eq!(lat.missing, vec!["old-box"]);
    assert_eq!(lat.legacy_missing_effort, 6);
    assert_eq!(lat.legacy_missing_visible, 8);
    assert_eq!(lat.summary.len(), 2);
    assert_eq!(lat.summary[0].host, "mac");
    assert_eq!(lat.summary[1].host, "vm");
    // Bucket indices are remapped to the combined summary indices.
    assert_eq!(lat.buckets.len(), 2);
    assert_eq!((lat.buckets[0].bucket, lat.buckets[0].cell), (0, 0));
    assert_eq!((lat.buckets[1].bucket, lat.buckets[1].cell), (1, 1));
    // Merging both hosts' histograms yields the exact combined count/min/max.
    let mut merged = lat.summary[0].ttft.clone();
    merged.merge(&lat.summary[1].ttft);
    assert_eq!((merged.count, merged.min, merged.max), (2, 800, 1_500));
    Ok(())
}

#[test]
fn latency_cache_reclaims_expired_strings_tracks_resolver_in_history_token_and_orders_provider_names()
-> Result<()> {
    use chrono::Duration as ChronoDuration;
    use river_pilot_harness::Credential;

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let t1 = create(&mut store, None, None)?;
    let t2 = create(&mut store, None, None)?;

    // 1. High model-name churn across 40 days (past the 32-day cache retention):
    // seed 100 distinct model names on day 0, then advance past retention and verify
    // expired strings are reclaimed and cached vs history reads match on the latest day.
    let day0 = chrono::DateTime::parse_from_rfc3339("2026-09-01T12:00:00Z")?.to_utc();
    for i in 0..100u32 {
        let start = (day0 + ChronoDuration::seconds(i64::from(i)))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        let end = (day0 + ChronoDuration::seconds(i64::from(i) + 1))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        record(
            &store,
            &t1,
            &end,
            json!({
                "kind": "call",
                "requestedAt": start,
                "attemptRequestedAt": start,
                "startedAt": start,
                "firstItemAt": start,
                "completedAt": end,
                "usage": {"input_tokens": 10, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 10},
                "routing": {
                    "baseUrl": "https://api.example/v1",
                    "model": format!("old-burst-model-{i}"),
                    "effort": "high",
                    "provider": "acme",
                    "providerName": "Acme",
                    "route": "direct",
                    "auth": "env"
                }
            }),
        )?;
    }
    let day0_q = Query {
        from: (day0 - ChronoDuration::hours(1)).to_rfc3339(),
        to: (day0 + ChronoDuration::hours(1)).to_rfc3339(),
        bucket: 3_600,
        today: None,
        hosts: false,
        starts: None,
        latency: true,
    };
    let _ = analytics::read(
        root.path(),
        &store.host,
        &day0_q,
        day0 + ChronoDuration::hours(1),
        QUOTA,
    )?;
    assert!(analytics::cached_strings(root.path()) >= 100);

    for day in 1..40i64 {
        let base = day0 + ChronoDuration::days(day);
        let start = base.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let first = (base + ChronoDuration::milliseconds(400))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        let end = (base + ChronoDuration::milliseconds(1_200))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        record(
            &store,
            &t1,
            &end,
            json!({
                "kind": "call",
                "requestedAt": start,
                "attemptRequestedAt": start,
                "startedAt": start,
                "firstItemAt": first,
                "firstVisibleAt": first,
                "completedAt": end,
                "usage": {"input_tokens": 100, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 30},
                "routing": {
                    "baseUrl": "https://api.example/v1",
                    "model": format!("churn-model-{day}"),
                    "effort": "high",
                    "provider": "acme",
                    "providerName": "Acme",
                    "route": "direct",
                    "auth": "env"
                }
            }),
        )?;
        // Advance `now` day-by-day so cache retention prunes and compacts strings incrementally.
        let win_start = (base - ChronoDuration::hours(1)).to_rfc3339();
        let win_end = (base + ChronoDuration::hours(1)).to_rfc3339();
        let q = Query {
            from: win_start,
            to: win_end,
            bucket: 3_600,
            today: None,
            hosts: false,
            starts: None,
            latency: true,
        };
        let _ = analytics::read(
            root.path(),
            &store.host,
            &q,
            base + ChronoDuration::hours(1),
            QUOTA,
        )?;
    }
    assert!(
        analytics::cached_strings(root.path()) < 50,
        "expired day-0 model strings must be reclaimed after retention window passes, got {}",
        analytics::cached_strings(root.path())
    );

    // 2. Two threads record calls with the same provider id but different display names
    // (as happens across a provider rename): cached and per-thread chunked history must
    // produce identical canonical summary ordering.
    let final_day = day0 + ChronoDuration::days(39);
    for (thread, name, offset_s) in [(&t2, "Zeta Name", 10), (&t1, "Alpha Name", 20)] {
        let start = (final_day + ChronoDuration::seconds(offset_s))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        let end = (final_day + ChronoDuration::seconds(offset_s + 2))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        record(
            &store,
            thread,
            &end,
            json!({
                "kind": "call",
                "requestedAt": start,
                "attemptRequestedAt": start,
                "startedAt": start,
                "firstItemAt": start,
                "completedAt": end,
                "usage": {"input_tokens": 10, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 10},
                "routing": {
                    "baseUrl": "https://api.example/v1",
                    "model": "shared-model",
                    "effort": "medium",
                    "provider": "renamed-prov",
                    "providerName": name,
                    "route": "direct",
                    "auth": "env"
                }
            }),
        )?;
    }

    let final_q = Query {
        from: (final_day - ChronoDuration::hours(1)).to_rfc3339(),
        to: (final_day + ChronoDuration::hours(1)).to_rfc3339(),
        bucket: 3_600,
        today: None,
        hosts: false,
        starts: None,
        latency: true,
    };
    let final_now = final_day + ChronoDuration::hours(1);
    let cached = analytics::read(root.path(), &store.host, &final_q, final_now, QUOTA)?;
    let chunked = analytics::read_history(
        root.path(),
        &store.host,
        &final_q,
        final_now,
        QUOTA,
        3_600_000,
    )?;
    assert_eq!(chunked, cached);
    let names: Vec<&str> = cached
        .latency
        .as_ref()
        .unwrap()
        .summary
        .iter()
        .filter(|cell| cell.model == "shared-model")
        .map(|cell| cell.provider_name.as_str())
        .collect();
    assert_eq!(names, vec!["Alpha Name", "Zeta Name"]);

    // 3. Changing a configured provider's display name changes Series::history for
    // latency queries so cached historical pages re-read with the new resolved name.
    let mut old_provider = crate::provider::Provider::new(
        "custom",
        crate::provider::Api::Responses,
        "https://legacy.example/v1",
        Credential::Env("KEY".into()),
    );
    old_provider.name = "Old Name".into();
    let mut new_provider = old_provider.clone();
    new_provider.name = "New Name".into();
    let old_resolver = analytics::ProviderResolver::from_providers(&[old_provider]);
    let new_resolver = analytics::ProviderResolver::from_providers(&[new_provider]);

    let old_series = analytics::read_with_providers(
        root.path(),
        &store.host,
        &final_q,
        final_now,
        QUOTA,
        &old_resolver,
    )?;
    let new_series = analytics::read_with_providers(
        root.path(),
        &store.host,
        &final_q,
        final_now,
        QUOTA,
        &new_resolver,
    )?;
    assert_ne!(old_series.history, new_series.history);

    // Non-latency queries keep an identical history token when only the resolver changes.
    let plain_q = Query {
        latency: false,
        ..final_q
    };
    let plain_old = analytics::read_with_providers(
        root.path(),
        &store.host,
        &plain_q,
        final_now,
        QUOTA,
        &old_resolver,
    )?;
    let plain_new = analytics::read_with_providers(
        root.path(),
        &store.host,
        &plain_q,
        final_now,
        QUOTA,
        &new_resolver,
    )?;
    assert_eq!(plain_old.history, plain_new.history);
    Ok(())
}

#[test]
fn legacy_loopback_gateway_matches_modern_route_and_boundary_retries_survive_cache_rebuild()
-> Result<()> {
    use chrono::Duration as ChronoDuration;
    use river_pilot_harness::{Credential, RouteKind, Routing};

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let t_gw = create(&mut store, None, None)?;
    let t_local = create(&mut store, None, None)?;
    let t_bound_a = create(&mut store, None, None)?;
    let t_bound_b = create(&mut store, None, None)?;

    // 1. Custom loopback provider returning `x-gateway-*` headers must resolve to Gateway
    // on legacy rows (matching `provider::classify_route` on modern rows), while an explicit
    // local preset (`ollama`) stays Local.
    let mut custom_loopback = crate::provider::Provider::new(
        "local-relay",
        crate::provider::Api::Chat,
        "http://127.0.0.1:4000/v1",
        Credential::None,
    );
    custom_loopback.name = "Local Relay".into();

    let mut ollama = crate::provider::Provider::new(
        "ollama",
        crate::provider::Api::Chat,
        "http://127.0.0.1:11434/v1",
        Credential::None,
    );
    ollama.name = "Ollama".into();
    ollama.preset = "ollama".into();

    let mut gw_routing = Routing {
        base_url: custom_loopback.base_url.clone(),
        ..Routing::default()
    };
    gw_routing
        .headers
        .insert("x-gateway-upstream".into(), "vendor".into());
    assert_eq!(
        crate::provider::classify_route(&custom_loopback, &gw_routing),
        RouteKind::Gateway
    );
    assert_eq!(
        crate::provider::classify_route(&ollama, &gw_routing),
        RouteKind::Local
    );

    let now = chrono::DateTime::parse_from_rfc3339("2026-11-05T12:00:00Z")?.to_utc();
    let cutoff = now - ChronoDuration::days(analytics::RETAIN_DAYS);
    let fmt = |t: chrono::DateTime<chrono::Utc>| t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    // Legacy call through custom loopback with `x-gateway-*` header -> Gateway.
    let gw_start = cutoff + ChronoDuration::minutes(5);
    record(
        &store,
        &t_gw,
        &fmt(gw_start + ChronoDuration::seconds(2)),
        json!({
            "kind": "call",
            "requestedAt": fmt(gw_start),
            "startedAt": fmt(gw_start + ChronoDuration::milliseconds(200)),
            "firstItemAt": fmt(gw_start + ChronoDuration::milliseconds(400)),
            "completedAt": fmt(gw_start + ChronoDuration::seconds(2)),
            "usage": {"input_tokens": 20, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 20},
            "routing": {
                "baseUrl": "http://127.0.0.1:4000/v1",
                "model": "relay-model",
                "auth": "none",
                "headers": {"x-gateway-upstream": "vendor"}
            }
        }),
    )?;

    // Legacy call through explicit `ollama` local preset -> stays Local even with header.
    record(
        &store,
        &t_local,
        &fmt(gw_start + ChronoDuration::seconds(3)),
        json!({
            "kind": "call",
            "requestedAt": fmt(gw_start),
            "startedAt": fmt(gw_start + ChronoDuration::milliseconds(200)),
            "firstItemAt": fmt(gw_start + ChronoDuration::milliseconds(500)),
            "completedAt": fmt(gw_start + ChronoDuration::seconds(3)),
            "usage": {"input_tokens": 20, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 20},
            "routing": {
                "baseUrl": "http://127.0.0.1:11434/v1",
                "model": "local-model",
                "auth": "none",
                "headers": {"x-gateway-upstream": "ignored"}
            }
        }),
    )?;

    // 2. Boundary-spanning legacy retries across `now - RETAIN_DAYS`:
    // Case A: context before cutoff, retry after cutoff, call after cutoff.
    let a_ctx = cutoff - ChronoDuration::seconds(30);
    let a_retry = cutoff + ChronoDuration::seconds(10);
    let a_end = cutoff + ChronoDuration::seconds(45);
    record(&store, &t_bound_a, &fmt(a_ctx), json!({"kind": "context"}))?;
    record(
        &store,
        &t_bound_a,
        &fmt(a_retry),
        json!({"kind": "retry", "retry": {"attempt": 2}, "discarded": []}),
    )?;
    record(
        &store,
        &t_bound_a,
        &fmt(a_end),
        json!({
            "kind": "call",
            "requestedAt": fmt(a_ctx),
            "startedAt": fmt(a_end - ChronoDuration::seconds(2)),
            "firstItemAt": fmt(a_end - ChronoDuration::seconds(1)),
            "completedAt": fmt(a_end),
            "usage": {"input_tokens": 10, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 10},
            "routing": {"baseUrl": "http://127.0.0.1:4000/v1", "model": "boundary-a", "auth": "none"}
        }),
    )?;

    // Case B: both context AND retry occurred 4 hours before cutoff (beyond the
    // 2h IN_FLIGHT_LIMIT_MS, e.g., across host sleep), and the call completes after cutoff.
    let b_ctx = cutoff - ChronoDuration::hours(4);
    let b_retry = cutoff - ChronoDuration::hours(3);
    let b_end = cutoff + ChronoDuration::seconds(20);
    record(&store, &t_bound_b, &fmt(b_ctx), json!({"kind": "context"}))?;
    record(
        &store,
        &t_bound_b,
        &fmt(b_retry),
        json!({"kind": "retry", "retry": {"attempt": 2}, "discarded": ["m1"]}),
    )?;
    record(
        &store,
        &t_bound_b,
        &fmt(b_end),
        json!({
            "kind": "call",
            "requestedAt": fmt(b_ctx),
            "startedAt": fmt(b_end - ChronoDuration::seconds(2)),
            "firstItemAt": fmt(b_end - ChronoDuration::seconds(1)),
            "completedAt": fmt(b_end),
            "usage": {"input_tokens": 10, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 10},
            "routing": {"baseUrl": "http://127.0.0.1:4000/v1", "model": "boundary-b", "auth": "none"}
        }),
    )?;

    // Case C: a stale retry from an earlier ended turn before cutoff must NOT poison
    // an unretried legacy call whose context started before cutoff and completed after.
    let t_bound_c = create(&mut store, None, None)?;
    let c_old_ctx = cutoff - ChronoDuration::hours(6);
    let c_old_retry = cutoff - ChronoDuration::hours(5);
    let c_old_end = cutoff - ChronoDuration::hours(4);
    let c_ctx = cutoff - ChronoDuration::hours(3);
    let c_end = cutoff + ChronoDuration::minutes(10);
    record(
        &store,
        &t_bound_c,
        &fmt(c_old_ctx),
        json!({"kind": "context"}),
    )?;
    record(
        &store,
        &t_bound_c,
        &fmt(c_old_retry),
        json!({"kind": "retry", "retry": {"attempt": 2}, "discarded": []}),
    )?;
    record(
        &store,
        &t_bound_c,
        &fmt(c_old_end),
        json!({"kind": "status", "status": "idle"}),
    )?;
    record(&store, &t_bound_c, &fmt(c_ctx), json!({"kind": "context"}))?;
    record(
        &store,
        &t_bound_c,
        &fmt(c_end),
        json!({
            "kind": "call",
            "requestedAt": fmt(c_ctx),
            "startedAt": fmt(c_end - ChronoDuration::seconds(2)),
            "firstItemAt": fmt(c_end - ChronoDuration::seconds(1)),
            "completedAt": fmt(c_end),
            "usage": {"input_tokens": 10, "cached_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 10},
            "routing": {"baseUrl": "http://127.0.0.1:4000/v1", "model": "boundary-c-clean", "auth": "none"}
        }),
    )?;

    let resolver = analytics::ProviderResolver::from_providers(&[custom_loopback, ollama]);
    let q = Query {
        from: fmt(cutoff),
        to: fmt(cutoff + ChronoDuration::hours(1)),
        bucket: 300,
        today: None,
        hosts: false,
        starts: None,
        latency: true,
    };

    // Warm cache (built when cutoff-spanning events were well inside retention),
    // rebuilt cache (cold start at `now`), and chunked history must all agree:
    // both boundary-spanning retried legacy calls are excluded, relay-model is Gateway,
    // and local-model is Local.
    analytics::forget(root.path());
    let warm_at = cutoff + ChronoDuration::hours(2);
    let _ =
        analytics::read_with_providers(root.path(), &store.host, &q, warm_at, QUOTA, &resolver)?;
    let warm = analytics::read_with_providers(root.path(), &store.host, &q, now, QUOTA, &resolver)?;

    analytics::forget(root.path());
    let rebuilt =
        analytics::read_with_providers(root.path(), &store.host, &q, now, QUOTA, &resolver)?;
    let history = analytics::read_history_with_providers(
        root.path(),
        &store.host,
        &q,
        now,
        QUOTA,
        &resolver,
        1_800_000,
    )?;
    assert_eq!(warm, rebuilt);
    assert_eq!(rebuilt, history);

    let summary = &rebuilt.latency.as_ref().unwrap().summary;
    let models: Vec<(&str, RouteKind)> = summary
        .iter()
        .map(|cell| (cell.model.as_str(), cell.route))
        .collect();
    assert_eq!(
        models,
        vec![
            ("boundary-c-clean", RouteKind::Local),
            ("local-model", RouteKind::Local),
            ("relay-model", RouteKind::Gateway),
        ]
    );
    Ok(())
}
