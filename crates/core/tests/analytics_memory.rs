//! Reading an old month of analytics takes the same memory however long
//! the history in the store: a daemon with ten times the history reads it
//! in the same heap, and keeps the same cache.
//!
//! A counting allocator measures this binary's heap, so it holds this one
//! test alone: another test running beside it would count too. SQLite's
//! own memory is its page cache, bounded per connection, and reported
//! beside it.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

use anyhow::Result;
use chrono::{DateTime, Utc};
use river_pilot_core::{
    analytics::{self, Query, Quota, Series},
    model::Workspace,
    store::Store,
};
use rusqlite::{Connection, params};
use serde_json::json;

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` unchanged; the counters only add up
// the sizes it hands out and takes back.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The heap `run` needs beyond what was live before it, at its peak.
fn peak_of<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let value = run();
    (value, PEAK.load(Ordering::Relaxed) - before)
}

/// Requests each thread makes a day.
const REQUESTS: i64 = 12;
const DAY: i64 = 86_400;

/// Threads making requests the whole history long: six, times
/// `RIVER_PILOT_ANALYTICS_MEMORY_SCALE` for a heavier store.
fn threads() -> usize {
    6 * std::env::var("RIVER_PILOT_ANALYTICS_MEMORY_SCALE")
        .ok()
        .and_then(|scale| scale.parse().ok())
        .unwrap_or(1)
}

fn iso(seconds: i64) -> String {
    DateTime::from_timestamp(seconds, 0)
        .unwrap()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// A store with `days` days of requests before `now`: each thread's turns
/// of a request and its call, with transcripts' worth of other events
/// between them. Returns its event count.
fn seed(root: &Path, days: i64, now: i64) -> Result<(String, usize)> {
    let mut store = Store::open(root)?;
    let threads = (0..threads())
        .map(|index| {
            let id = uuid::Uuid::new_v4().to_string();
            store.create(
                &id,
                &format!("Thread {index}"),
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
            Ok(id)
        })
        .collect::<Result<Vec<_>>>()?;
    let host = store.host.clone();
    drop(store);
    let mut conn = Connection::open(root.join("threads.sqlite"))?;
    let tx = conn.transaction()?;
    let mut events = 0;
    {
        let mut insert = tx.prepare("INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)")?;
        let transcript = "x".repeat(500);
        let every = DAY / REQUESTS;
        let mut at = now - days * DAY;
        while at < now - every {
            for (index, thread) in threads.iter().enumerate() {
                let start = at + index as i64 * 7;
                let end = start + 60 + (index as i64 * 13) % 600;
                let mut row = |at: i64, body: serde_json::Value| {
                    events += 1;
                    insert.execute(params![iso(at), thread, body.to_string()])
                };
                row(start, json!({"kind":"status","status":"running"}))?;
                row(start, json!({"kind":"context"}))?;
                row(start + 1, json!({"kind":"item","item":{"text":transcript}}))?;
                row(
                    end,
                    json!({
                        "kind": "call",
                        "requestedAt": iso(start),
                        "attemptRequestedAt": iso(start),
                        "startedAt": iso(start),
                        "firstItemAt": iso(start + 1),
                        "firstVisibleAt": iso(start + 2),
                        "completedAt": iso(end),
                        "usage": {"input_tokens": 1_000, "cached_input_tokens": 600, "cache_creation_input_tokens": 0, "output_tokens": 50},
                        "routing": {
                            "baseUrl": "https://api.openai.com/v1",
                            "model": if index % 2 == 0 { "gpt-5.4" } else { "claude-opus-4-6" },
                            "effort": if index % 3 == 0 { "high" } else { "medium" },
                            "provider": "openai",
                            "providerName": "OpenAI",
                            "route": "direct",
                            "auth": "env"
                        }
                    }),
                )?;
                row(end, json!({"kind":"status","status":"idle"}))?;
            }
            at += every;
        }
    }
    tx.commit()?;
    Ok((host, events))
}

fn query(from: i64, to: i64, bucket: i64) -> Query {
    serde_json::from_value(json!({
        "from": iso(from),
        "to": iso(to),
        "bucket": bucket,
        "today": iso(to - to.rem_euclid(DAY)),
        "latency": true,
    }))
    .unwrap()
}

fn tokens(series: &Series) -> u64 {
    series
        .groups
        .iter()
        .flat_map(|group| group.input.iter().chain(&group.cached_input))
        .sum()
}

struct Measured {
    days: i64,
    events: usize,
    /// What the cache keeps live.
    cache: usize,
    /// An old month's read: heap at its peak, SQLite's memory at its peak,
    /// and how long it took.
    old: (usize, i64, u128),
    /// The same, once an event dated in that month was written last, so the
    /// month's day ranges reach to the newest events.
    backdated: (usize, i64, u128),
    /// A recent month's read with the cache warm, for comparison.
    recent: u128,
}

fn measure(days: i64) -> Result<Measured> {
    let root = tempfile::tempdir()?;
    let now = DateTime::parse_from_rfc3339("2026-11-05T12:00:00Z")?.to_utc();
    let (host, events) = seed(root.path(), days, now.timestamp())?;
    let quota = Quota { used: 0, limit: 0 };
    let read =
        |query: &Query, now: DateTime<Utc>| analytics::read(root.path(), &host, query, now, quota);
    // The open page's month builds the cache; what stays live after it is
    // the cache.
    let before = LIVE.load(Ordering::Relaxed);
    let recent = read(
        &query(now.timestamp() - 30 * DAY, now.timestamp(), 3_600),
        now,
    )?;
    assert!(tokens(&recent) > 0);
    let cache = LIVE.load(Ordering::Relaxed) - before;
    let started = Instant::now();
    read(
        &query(now.timestamp() - 30 * DAY, now.timestamp(), 3_600),
        now,
    )?;
    let recent = started.elapsed().as_millis();
    // The history's first month, hour by hour.
    let first = now.timestamp() - days * DAY;
    let old = query(first, first + 30 * DAY, 3_600);
    let threads = threads() as u64;
    let calls = 30 * REQUESTS as u64 * threads;
    let measure = || -> Result<(usize, i64, u128)> {
        unsafe { rusqlite::ffi::sqlite3_memory_highwater(1) };
        let started = Instant::now();
        let (series, peak) = peak_of(|| read(&old, now));
        let millis = started.elapsed().as_millis();
        let series = series?;
        let sqlite = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) };
        assert!(
            tokens(&series) >= 1_000 * (calls - threads),
            "the old month reads every call: {} tokens",
            tokens(&series)
        );
        assert!(series.first.is_some());
        assert!(
            series
                .latency
                .as_ref()
                .is_some_and(|latency| !latency.summary.is_empty()),
            "old month reads latency histograms too"
        );
        Ok((peak, sqlite, millis))
    };
    let old_read = measure()?;
    // A search dated in the old month, written after everything else, as a
    // clock set back would.
    let conn = Connection::open(root.path().join("threads.sqlite"))?;
    let thread: String = conn.query_row("SELECT id FROM threads LIMIT 1", [], |row| row.get(0))?;
    conn.execute(
        "INSERT INTO events(at,thread_id,body) VALUES(?1,?2,?3)",
        params![
            iso(first + DAY),
            thread,
            json!({"kind":"webSearch"}).to_string()
        ],
    )?;
    let backdated = measure()?;
    Ok(Measured {
        days,
        events,
        cache,
        old: old_read,
        backdated,
        recent,
    })
}

#[test]
fn an_old_month_reads_in_the_same_memory_however_long_the_history() -> Result<()> {
    let short = measure(60)?;
    let long = measure(600)?;
    for run in [&short, &long] {
        let (heap, sqlite, millis) = run.old;
        let (late_heap, late_sqlite, late_millis) = run.backdated;
        println!(
            "{} days, {} events: cache {} KiB; an old month's read peaks at {} KiB of heap and {} KiB of SQLite memory, in {millis} ms; with an event backdated into it, {} KiB and {} KiB, in {late_millis} ms; a recent month's read takes {} ms",
            run.days,
            run.events,
            run.cache / 1024,
            heap / 1024,
            sqlite / 1024,
            late_heap / 1024,
            late_sqlite / 1024,
            run.recent,
        );
    }
    // Ten times the history: the same month needs the same heap, even when
    // a backdated event makes its read replay all of it, and the cache
    // only one more day range for each day of history.
    for (long, short) in [
        (long.old.0, short.old.0),
        (long.backdated.0, short.backdated.0),
    ] {
        assert!(long <= short + short / 10, "{long} vs {short} bytes");
    }
    assert!(
        long.cache <= short.cache + short.cache / 10,
        "{} vs {} bytes",
        long.cache,
        short.cache
    );
    Ok(())
}
