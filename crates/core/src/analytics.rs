//! The Analytics page's series: how many threads were sampling a model at
//! once, and the tokens their calls used, per time bucket.
//!
//! A model call is a `call` event (`requestedAt`, `startedAt`,
//! `completedAt`, `usage`); a thread samples from the request to its
//! completion. Requests start with `context` (or, for a compaction,
//! `compacting`) events; one stopped or failed before its call samples
//! until the thread's next request or the status that ends its turn, and a
//! running thread's unanswered request samples until now (see `KINDS`).
//!
//! Call events are each host's own (the change log does not replicate
//! them), so a daemon's series cover the threads it owns. It keeps the
//! last [`RETAIN_DAYS`] days of requests as compact records in memory and
//! reads only events newer than the last one it saw, so a window refreshes
//! without rescanning history, and the window receives only small bucketed
//! arrays.
//!
//! A window that starts earlier reads its requests from the store, a
//! month of them at a time (see `history`), so the page reaches back to a
//! host's first call and memory holds what the cache does however long
//! the history. Beside the cache the daemon keeps where each UTC day's
//! request events lie in the event log, one seq range a day, so those
//! reads seek straight to their days.
//!
//! Web searches come from the same scan: a `webSearch` event records each
//! `web_search` query the moment it counts against the daily limits, just
//! before it goes to Serper (`crate::web_search`), and a call event's
//! `usage.web_search_requests` counts the provider-hosted searches that
//! call ran, at its completion. Like call events, the change log does not
//! carry `webSearch` events.

use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::future::join_all;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Rows, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{peers::Peer, session::Request};

/// The bucket sizes the page offers, in seconds: 5 minutes, 15 minutes, an
/// hour, and a day.
pub const BUCKETS: [i64; 4] = [300, 900, 3_600, 86_400];

/// The most buckets one answer holds, so a window stays a small payload.
pub const MAX_BUCKETS: i64 = 3_000;

/// The most threads [`WebSearches::threads`] lists per scope.
pub const TOP_SEARCH_THREADS: usize = 20;

/// How far back the in-memory call records reach: the longest window the
/// page offers, 30 days, plus a day of slack for a window aligned to a
/// bucket edge. A window starting earlier reads the store.
pub const RETAIN_DAYS: i64 = 32;

const DAY_MS: i64 = 86_400_000;

/// The longest run of buckets one history read holds at once: as long as
/// the cache reaches, so reading a window of any length needs what the
/// cache does. A batch size: every bucket is read.
const CHUNK_MS: i64 = RETAIN_DAYS * DAY_MS;

/// A request whose newest `context` event is older than this is not
/// counted as in flight: its call ended without a `call` event (a failure
/// or a stop) and the thread has not asked again.
const IN_FLIGHT_LIMIT_MS: i64 = 2 * 3_600_000;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    /// The first bucket's start (RFC 3339). The window aligns it: to a
    /// multiple of the bucket, or to local midnight for day buckets.
    pub from: String,
    /// The window's end, normally now (RFC 3339).
    pub to: String,
    /// Bucket size in seconds, one of [`BUCKETS`].
    pub bucket: i64,
    /// When "today" began on the window's clock (RFC 3339), for the
    /// summary's tokens and agent-hours today.
    #[serde(default)]
    pub today: Option<String>,
    /// Add every linked host's own series to this host's.
    #[serde(default)]
    pub hosts: bool,
    /// Every bucket's start (RFC 3339), the first equal to `from`, for
    /// buckets of uneven length: local days across a daylight-saving
    /// change. Without them each bucket is `bucket` seconds long.
    #[serde(default)]
    pub starts: Option<Vec<String>>,
}

/// One completed model call, as much as the series need.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub seq: i64,
    pub thread: String,
    /// Milliseconds since the epoch: the request left (or, for calls that
    /// recorded no request time, the stream started).
    pub start: i64,
    pub end: i64,
    pub tokens: Tokens,
}

/// A call's tokens split into parts that add up to its total input plus
/// output: `input` excludes the cached and cache-write parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub cached_input: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Tokens {
    /// From a call's `usage`, where `input_tokens` counts every input
    /// token, cached and cache-written ones included.
    pub fn from_usage(input: u64, cached: u64, cache_write: u64, output: u64) -> Self {
        Self {
            input: input.saturating_sub(cached).saturating_sub(cache_write),
            cached_input: cached,
            cache_write,
            output,
        }
    }

    pub fn total(&self) -> u64 {
        self.input + self.cached_input + self.cache_write + self.output
    }
}

/// One web search a thread ran, at epoch milliseconds: a `web_search`
/// query sent to Serper, or a provider-hosted search a model call reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    pub thread: String,
    pub at: i64,
}

/// What the series need to know about a thread.
#[derive(Clone, Debug, Default)]
pub struct ThreadInfo {
    pub title: Option<String>,
    pub warp: Option<String>,
    /// The thread has a parent or came from a delegation.
    pub subagent: bool,
    /// The thread's turn is running (or waiting on a question or approval
    /// beside running work), so a request without a call may be in flight.
    pub running: bool,
    /// This host owns the thread. A replica's `context` events reach this
    /// store through the change log, but its calls do not: only owned
    /// threads' requests count.
    pub owned: bool,
}

/// A request still in flight: the thread has sampled since `start`.
#[derive(Clone, Debug)]
pub struct Open {
    pub thread: String,
    pub start: i64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub warp: Option<String>,
    pub subagent: bool,
    /// Time-weighted average of this group's sampling threads per bucket.
    pub sampling: Vec<f64>,
    pub input: Vec<u64>,
    pub cached_input: Vec<u64>,
    pub cache_write: Vec<u64>,
    pub output: Vec<u64>,
    /// Web searches sent per bucket; empty from a host without them.
    #[serde(default)]
    pub searches: Vec<u64>,
}

/// The most threads sampling at any instant of each bucket. Peaks do not
/// add across groups, so each scope has its own.
#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Peaks {
    pub all: Vec<u32>,
    pub top_level: Vec<u32>,
    pub subagent: Vec<u32>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Today {
    pub tokens: u64,
    /// Thread-seconds spent sampling.
    pub seconds: f64,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TodayByScope {
    pub top_level: Today,
    pub subagent: Today,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Series {
    pub from: String,
    pub to: String,
    pub bucket: i64,
    pub count: usize,
    pub groups: Vec<Group>,
    pub peaks: Peaks,
    pub today: TodayByScope,
    /// Threads sampling right now.
    pub in_flight: InFlight,
    /// With `hosts`: every host asked, and whether its series is included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<HostPart>,
    /// The peaks add each host's own peak, so they bound the true peak
    /// from above: hosts do not share their sampling intervals.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub peaks_summed: bool,
    /// The window's web searches; missing from a host without them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search: Option<WebSearches>,
    /// When the counted hosts' first recorded request was made (RFC 3339):
    /// how far back the page can scroll. Missing from a host without
    /// history reads, or with no requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<String>,
    /// Changes when the counted hosts' recorded history changes under the
    /// window (deleted or replaced, or threads regrouped), so a page that
    /// kept older windows reads them again. Missing from a host without
    /// history reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WebSearches {
    /// Searches sent since `Query::today`, the window's midnight.
    pub today: ScopeCount,
    /// The counted hosts' daily limits and what their queries used of them,
    /// added up.
    pub quota: Quota,
    /// The threads that searched in the window, most searches first: the
    /// [`TOP_SEARCH_THREADS`] top-level and subagent threads with the most,
    /// so each scope's top list is complete.
    pub threads: Vec<ThreadSearches>,
    /// Hosts whose series is included but whose build records no searches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

/// A host's web search limit (`webSearch.dailyLimit`) and its usage
/// counter's count against it. Each host's count resets at its own local
/// midnight, which need not be the window's, so it does not come from
/// `WebSearches::today`.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    pub used: u64,
    pub limit: u64,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScopeCount {
    pub top_level: u64,
    pub subagent: u64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSearches {
    pub thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub warp: Option<String>,
    pub subagent: bool,
    pub count: u64,
    /// The thread's newest search in the window (RFC 3339).
    pub last: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HostPart {
    pub host: String,
    pub name: String,
    pub included: bool,
    /// Why a host's series is missing: offline, slow, or a build without
    /// this call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InFlight {
    pub top_level: u32,
    pub subagent: u32,
}

fn millis(at: &str) -> Result<i64> {
    Ok(DateTime::parse_from_rfc3339(at)
        .with_context(|| format!("Invalid timestamp {at}"))?
        .timestamp_millis())
}

fn rfc3339(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// A window's buckets: each one's start in milliseconds, and the end of
/// the last.
struct Buckets {
    starts: Vec<i64>,
    to: i64,
}

impl Buckets {
    /// A query's buckets, checked.
    fn of(query: &Query) -> Result<Self> {
        ensure!(
            BUCKETS.contains(&query.bucket),
            "Unsupported analytics bucket {}s; use one of {BUCKETS:?}",
            query.bucket
        );
        let (from, to) = (millis(&query.from)?, millis(&query.to)?);
        ensure!(to > from, "The analytics window ends before it starts");
        let starts = match &query.starts {
            Some(starts) => {
                ensure!(
                    starts.len() as i64 <= MAX_BUCKETS,
                    "An analytics window holds at most {MAX_BUCKETS} buckets"
                );
                let starts = starts
                    .iter()
                    .map(|start| millis(start))
                    .collect::<Result<Vec<_>>>()?;
                ensure!(
                    starts.first() == Some(&from)
                        && starts.windows(2).all(|pair| pair[0] < pair[1])
                        && starts.last().is_some_and(|last| *last < to),
                    "Analytics bucket starts must rise from the window's start to before its end"
                );
                starts
            }
            None => {
                let size = query.bucket * 1_000;
                let count = (to - from + size - 1) / size;
                ensure!(
                    count <= MAX_BUCKETS,
                    "An analytics window holds at most {MAX_BUCKETS} buckets; use a larger bucket"
                );
                (0..count).map(|index| from + index * size).collect()
            }
        };
        Ok(Self { starts, to })
    }

    /// No buckets: a tally over them counts only the summary.
    fn none() -> Self {
        Self {
            starts: Vec::new(),
            to: i64::MIN,
        }
    }

    /// Buckets `range` of these, as a window of their own.
    fn slice(&self, range: Range<usize>) -> Self {
        Self {
            to: self.end(range.end - 1),
            starts: self.starts[range].to_vec(),
        }
    }

    /// Consecutive runs of these buckets, each spanning at most `span`
    /// milliseconds unless one bucket alone is longer.
    fn chunks(&self, span: i64) -> Vec<Range<usize>> {
        let mut chunks = Vec::new();
        let mut first = 0;
        for index in 1..self.count() {
            if self.end(index) - self.starts[first] > span {
                chunks.push(first..index);
                first = index;
            }
        }
        if self.count() > 0 {
            chunks.push(first..self.count());
        }
        chunks
    }

    /// The first bucket's start; for no buckets, after every instant.
    fn from(&self) -> i64 {
        self.starts.first().copied().unwrap_or(i64::MAX)
    }

    fn count(&self) -> usize {
        self.starts.len()
    }

    fn end(&self, index: usize) -> i64 {
        self.starts.get(index + 1).copied().unwrap_or(self.to)
    }

    /// The bucket holding `at`, if the window does.
    fn index(&self, at: i64) -> Option<usize> {
        if at < self.from() || at >= self.to {
            return None;
        }
        Some(self.starts.partition_point(|start| *start <= at) - 1)
    }
}

/// Merges one thread's intervals, sorted by start, into disjoint ones: a
/// thread with two calls at once (a compaction beside its turn) samples
/// once.
fn merge(mut intervals: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    intervals.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(intervals.len());
    for (start, end) in intervals {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Adds `[start, end)`'s overlap with each bucket to `seconds`.
fn spread(seconds: &mut [f64], buckets: &Buckets, start: i64, end: i64) {
    let mut at = start;
    while let Some(index) = buckets.index(at).filter(|_| at < end) {
        let edge = buckets.end(index).min(end);
        seconds[index] += (edge - at) as f64 / 1_000.0;
        at = edge;
    }
}

impl Group {
    fn empty(warp: Option<String>, subagent: bool, count: usize) -> Self {
        Self {
            warp,
            subagent,
            sampling: vec![0.0; count],
            input: vec![0; count],
            cached_input: vec![0; count],
            cache_write: vec![0; count],
            output: vec![0; count],
            searches: vec![0; count],
        }
    }

    /// Copies `chunk`'s buckets over this group's from bucket `offset` on.
    fn place(&mut self, offset: usize, chunk: &Group) {
        let at = |length: usize| offset..offset + length;
        self.sampling[at(chunk.sampling.len())].copy_from_slice(&chunk.sampling);
        self.input[at(chunk.input.len())].copy_from_slice(&chunk.input);
        self.cached_input[at(chunk.cached_input.len())].copy_from_slice(&chunk.cached_input);
        self.cache_write[at(chunk.cache_write.len())].copy_from_slice(&chunk.cache_write);
        self.output[at(chunk.output.len())].copy_from_slice(&chunk.output);
    }
}

type Groups = BTreeMap<(Option<String>, bool), Group>;

fn group_for<'a>(groups: &'a mut Groups, info: &ThreadInfo, count: usize) -> &'a mut Group {
    groups
        .entry((info.warp.clone(), info.subagent))
        .or_insert_with(|| Group::empty(info.warp.clone(), info.subagent, count))
}

/// One window's series before it is named: groups keyed by warp and
/// scope, with the summary of `today` and the requests in flight.
struct Tally {
    groups: Groups,
    peaks: Peaks,
    today: TodayByScope,
    in_flight: InFlight,
}

/// The series for one window from completed calls, requests in flight, and
/// what each thread is. `now` ends every in-flight request.
pub fn series(
    query: &Query,
    calls: &[Call],
    open: &[Open],
    threads: &HashMap<String, ThreadInfo>,
    now: i64,
) -> Result<Series> {
    let buckets = Buckets::of(query)?;
    let today = query.today.as_deref().map(millis).transpose()?;
    let tally = tally(&buckets, today, calls, open, threads, now);
    Ok(Series {
        from: rfc3339(buckets.from()),
        to: rfc3339(buckets.to),
        bucket: query.bucket,
        count: buckets.count(),
        groups: tally.groups.into_values().collect(),
        peaks: tally.peaks,
        today: tally.today,
        in_flight: tally.in_flight,
        hosts: Vec::new(),
        peaks_summed: false,
        web_search: None,
        first: None,
        history: None,
    })
}

/// Tallies `buckets` from completed calls and requests in flight, and the
/// summary since `today`.
fn tally(
    buckets: &Buckets,
    today: Option<i64>,
    calls: &[Call],
    open: &[Open],
    threads: &HashMap<String, ThreadInfo>,
    now: i64,
) -> Tally {
    let (from, to, count) = (buckets.from(), buckets.to, buckets.count());
    let unknown = ThreadInfo::default();
    let info = |thread: &str| threads.get(thread).unwrap_or(&unknown);

    let mut groups = Groups::new();
    let mut summary = TodayByScope::default();

    // Tokens count in the bucket where their call completed.
    let mut sampled: HashMap<&str, Vec<(i64, i64)>> = HashMap::new();
    for call in calls {
        let info = info(&call.thread);
        if let Some(index) = buckets.index(call.end) {
            let group = group_for(&mut groups, info, count);
            group.input[index] += call.tokens.input;
            group.cached_input[index] += call.tokens.cached_input;
            group.cache_write[index] += call.tokens.cache_write;
            group.output[index] += call.tokens.output;
        }
        if today.is_some_and(|today| call.end >= today && call.end <= now) {
            let scope = if info.subagent {
                &mut summary.subagent
            } else {
                &mut summary.top_level
            };
            scope.tokens += call.tokens.total();
        }
        if call.end > call.start {
            sampled
                .entry(&call.thread)
                .or_default()
                .push((call.start, call.end));
        }
    }
    let mut in_flight = InFlight::default();
    for request in open {
        if request.start >= now {
            continue;
        }
        if info(&request.thread).subagent {
            in_flight.subagent += 1;
        } else {
            in_flight.top_level += 1;
        }
        sampled
            .entry(&request.thread)
            .or_default()
            .push((request.start, now));
    }

    // Sampling: each thread's merged intervals, as time-weighted averages
    // per group and as peaks per scope.
    let mut edges: Vec<(i64, i32, bool)> = Vec::new();
    for (thread, intervals) in sampled {
        let info = info(thread);
        for (start, end) in merge(intervals) {
            if let Some(today) = today {
                let (start, end) = (start.max(today), end.min(now));
                if end > start {
                    let scope = if info.subagent {
                        &mut summary.subagent
                    } else {
                        &mut summary.top_level
                    };
                    scope.seconds += (end - start) as f64 / 1_000.0;
                }
            }
            let (start, end) = (start.max(from), end.min(to));
            if end <= start {
                continue;
            }
            let group = group_for(&mut groups, info, count);
            spread(&mut group.sampling, buckets, start, end);
            edges.push((start, 1, info.subagent));
            edges.push((end, -1, info.subagent));
        }
    }
    // At one instant, ends come before starts: a thread that stops as
    // another starts never overlaps it.
    edges.sort_unstable_by_key(|&(at, delta, _)| (at, delta));
    let mut peaks = Peaks {
        all: vec![0; count],
        top_level: vec![0; count],
        subagent: vec![0; count],
    };
    // Threads sampling now: [top-level, subagent].
    let mut counts = [0i32; 2];
    let mut next = edges.iter().peekable();
    for index in 0..count {
        let (start, end) = (buckets.starts[index], buckets.end(index));
        // The bucket starts with every change at its first instant applied.
        while let Some(&&(_, delta, sub)) = next.peek().filter(|edge| edge.0 <= start) {
            next.next();
            counts[usize::from(sub)] += delta;
        }
        let mut peak = (counts[0], counts[1], counts[0] + counts[1]);
        while let Some(&&(_, delta, sub)) = next.peek().filter(|edge| edge.0 < end) {
            next.next();
            counts[usize::from(sub)] += delta;
            peak = (
                peak.0.max(counts[0]),
                peak.1.max(counts[1]),
                peak.2.max(counts[0] + counts[1]),
            );
        }
        peaks.top_level[index] = peak.0.max(0) as u32;
        peaks.subagent[index] = peak.1.max(0) as u32;
        peaks.all[index] = peak.2.max(0) as u32;
    }

    // Averages divide by the part of each bucket inside the window, so the
    // last, partial bucket is not diluted.
    for group in groups.values_mut() {
        for (index, value) in group.sampling.iter_mut().enumerate() {
            let length = (buckets.end(index) - buckets.starts[index]) as f64 / 1_000.0;
            *value = (*value / length * 1_000.0).round() / 1_000.0;
        }
    }
    Tally {
        groups,
        peaks,
        today: summary,
        in_flight,
    }
}

/// Web searches tallied over one or more runs of a window's buckets.
#[derive(Default)]
struct SearchTally {
    /// Searches sent since `today`.
    today: ScopeCount,
    /// Thread to its searches in the window and the newest one.
    threads: HashMap<String, (u64, i64)>,
}

impl SearchTally {
    /// Counts `searches` into `groups`, whose buckets `buckets` are from
    /// bucket `offset` of `count` on, and into the summary since `today`.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        groups: &mut Groups,
        count: usize,
        offset: usize,
        buckets: &Buckets,
        today: Option<i64>,
        searches: &[Search],
        threads: &HashMap<String, ThreadInfo>,
        now: i64,
    ) {
        let unknown = ThreadInfo::default();
        for search in searches {
            let info = threads.get(&search.thread).unwrap_or(&unknown);
            if today.is_some_and(|today| search.at >= today && search.at <= now) {
                if info.subagent {
                    self.today.subagent += 1;
                } else {
                    self.today.top_level += 1;
                }
            }
            let Some(index) = buckets.index(search.at) else {
                continue;
            };
            group_for(groups, info, count).searches[offset + index] += 1;
            let entry = match self.threads.get_mut(&search.thread) {
                Some(entry) => entry,
                None => self
                    .threads
                    .entry(search.thread.clone())
                    .or_insert((0, search.at)),
            };
            entry.0 += 1;
            entry.1 = entry.1.max(search.at);
        }
    }

    /// The window's summary: today's searches, `quota`, and the threads
    /// that searched most.
    fn finish(self, threads: &HashMap<String, ThreadInfo>, quota: Quota) -> WebSearches {
        let unknown = ThreadInfo::default();
        let mut rows: Vec<ThreadSearches> = self
            .threads
            .into_iter()
            .map(|(thread, (count, last))| {
                let info = threads.get(&thread).unwrap_or(&unknown);
                ThreadSearches {
                    title: info.title.clone(),
                    warp: info.warp.clone(),
                    subagent: info.subagent,
                    thread,
                    count,
                    last: rfc3339(last),
                }
            })
            .collect();
        top_threads(&mut rows);
        WebSearches {
            today: self.today,
            quota,
            threads: rows,
            missing: Vec::new(),
        }
    }
}

/// Adds the window's web searches to `series`: per bucket in each thread's
/// group, today's count, the threads that searched most, and this host's
/// `quota`.
pub fn add_searches(
    series: &mut Series,
    query: &Query,
    searches: &[Search],
    threads: &HashMap<String, ThreadInfo>,
    now: i64,
    quota: Quota,
) -> Result<()> {
    let buckets = Buckets::of(query)?;
    let count = buckets.count();
    let today = query.today.as_deref().map(millis).transpose()?;
    let mut groups: Groups = std::mem::take(&mut series.groups)
        .into_iter()
        .map(|group| ((group.warp.clone(), group.subagent), group))
        .collect();
    let mut tally = SearchTally::default();
    tally.add(
        &mut groups,
        count,
        0,
        &buckets,
        today,
        searches,
        threads,
        now,
    );
    series.groups = groups.into_values().collect();
    series.web_search = Some(tally.finish(threads, quota));
    Ok(())
}

/// Sorts `rows` by searches, then the newest search, and keeps the
/// [`TOP_SEARCH_THREADS`] of each scope.
fn top_threads(rows: &mut Vec<ThreadSearches>) {
    rows.sort_by(|a, b| (b.count, &b.last, &a.thread).cmp(&(a.count, &a.last, &b.thread)));
    let mut kept = [0usize; 2];
    rows.retain(|row| {
        let kept = &mut kept[usize::from(row.subagent)];
        *kept += 1;
        *kept <= TOP_SEARCH_THREADS
    });
}

/// The calls of the last [`RETAIN_DAYS`] days, kept per store, each
/// thread's request still waiting for its call, and where each day's
/// request events lie.
#[derive(Default)]
struct Cache {
    /// The newest event read.
    through: i64,
    /// Request events at or before this seq were outside the retention, or
    /// another host's, when the cache was built, so their deletion cannot
    /// change it.
    floor: i64,
    /// How many request events (`KINDS`) the store held after `floor` up to
    /// `through` at the last read; fewer later means history was deleted or
    /// replaced.
    seen: i64,
    /// How many it held up to `through` in all: fewer later means older
    /// history went, which the cache holds none of but loaded pages do.
    all: i64,
    /// Counts the times history changed under this daemon; part of
    /// [`Series::history`]. Survives a rebuild.
    epoch: u64,
    /// The hashes of the threads another host owned at the last read,
    /// sorted: one this host owns now brings history `days` never noted.
    strangers: Vec<u64>,
    /// The retained calls and searches, and the requests awaiting calls.
    replay: Replay,
    days: Days,
}

/// This daemon run, in [`Series::history`]: a restarted daemon's counts
/// start again.
static RUN: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().simple().to_string());

fn hash(value: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(value)
}

/// [`Series::history`] for this host: the daemon run, the times history
/// changed, and how its threads group (warp and scope), in any order.
fn history_token(cache: &Cache, threads: &HashMap<String, ThreadInfo>) -> String {
    let grouping = threads
        .iter()
        .filter(|(_, info)| info.owned)
        .fold(0u64, |sum, (id, info)| {
            sum.wrapping_add(hash((id, &info.warp, info.subagent)))
        });
    format!("{}.{}.{grouping:x}", *RUN, cache.epoch)
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, Cache>>> = LazyLock::new(Default::default);

/// The lowest and highest seq of this host's request events on each UTC
/// day, and when its first request was made: one entry a day, enough to
/// find any window's events in the store. Events deleted since leave
/// ranges that still bound the rest.
#[derive(Default)]
struct Days {
    seqs: BTreeMap<i64, (i64, i64)>,
    first: Option<i64>,
    /// The latest time noted: an event recorded later with an earlier
    /// time (a clock set back) changed history already read.
    latest: i64,
}

impl Days {
    /// Notes event `seq` on `at`'s day: when it was recorded, or when the
    /// call it records started.
    fn note(&mut self, seq: i64, at: i64) {
        let range = self.seqs.entry(at.div_euclid(DAY_MS)).or_insert((seq, seq));
        range.0 = range.0.min(seq);
        range.1 = range.1.max(seq);
        self.first = Some(self.first.map_or(at, |first| first.min(at)));
        self.latest = self.latest.max(at);
    }

    /// The lowest seq of the request events from `from`'s day on: every
    /// event at or after `from` has at least this seq, and every one with a
    /// lower seq came before `from`.
    fn after(&self, from: i64) -> Option<i64> {
        self.seqs
            .range(from.div_euclid(DAY_MS)..)
            .map(|(_, range)| range.0)
            .min()
    }

    /// Seqs every request event from `from` to before `to` lies between:
    /// [`Days::after`] `from`, and the highest seq up to `to`'s day, past
    /// which every event came at or after `to` (just before `after` when
    /// none came earlier: a call still sampled before its event). None
    /// when no request event came from `from` on: none can have sampled
    /// in between, since whatever ends a request comes after it.
    fn bounds(&self, from: i64, to: i64) -> Option<(i64, i64)> {
        let lo = self.after(from)?;
        let hi = self
            .seqs
            .range(..=(to - 1).div_euclid(DAY_MS))
            .map(|(_, range)| range.1)
            .max();
        Some((lo, hi.unwrap_or(lo - 1)))
    }
}

/// The events that start and end a thread's model requests. A request
/// starts with a `context` event, or, for a compaction, which sends no
/// context, with a `compacting` event that turns it on. It ends with its
/// `call` event; or, when it was stopped or failed and so has no call,
/// with the thread's next request, the end of the compaction, a status
/// that ends the turn, or the interruption a restart's status names. A
/// `webSearch` event is one web search sent.
const KINDS: &str =
    "json_extract(body,'$.kind') IN ('call','context','compacting','status','webSearch')";

/// The kinds in [`KINDS`], which a history read follows one by one, each
/// in seq order on the `events_kind_thread` index.
const REQUEST_KINDS: [&str; 5] = ["call", "context", "compacting", "status", "webSearch"];

/// A request event's fields, in the order [`Event::read`] takes them.
const COLUMNS: &str = "seq, thread_id, json_extract(body,'$.kind'), at,
    coalesce(json_extract(body,'$.requestedAt'), json_extract(body,'$.startedAt')),
    json_extract(body,'$.completedAt'),
    coalesce(json_extract(body,'$.usage.input_tokens'),0),
    coalesce(json_extract(body,'$.usage.cached_input_tokens'),0),
    coalesce(json_extract(body,'$.usage.cache_creation_input_tokens'),0),
    coalesce(json_extract(body,'$.usage.output_tokens'),0),
    json_extract(body,'$.compacting'),
    json_extract(body,'$.status'),
    json_extract(body,'$.interruptedAt'),
    coalesce(json_extract(body,'$.usage.web_search_requests'),0)";

/// One request event, as [`Replay`] plays it.
struct Event {
    seq: i64,
    thread: String,
    kind: String,
    at: i64,
    /// A call's request time (or, without one, its stream's start) and
    /// completion.
    start: Option<String>,
    end: Option<String>,
    /// A call's input, cached input, cache-write and output tokens.
    usage: [u64; 4],
    /// The provider-hosted searches a call ran.
    hosted: i64,
    /// A `compacting` event turns a compaction on.
    compacting: bool,
    status: Option<String>,
    /// When a restart says the daemon stopped.
    interrupted: Option<String>,
}

impl Event {
    /// The event in a row of [`COLUMNS`]; none without a thread, a kind,
    /// or a time.
    fn read(row: &Row<'_>) -> rusqlite::Result<Option<Self>> {
        let (Some(thread), Some(kind), Ok(at)) = (
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            millis(&row.get::<_, String>(3)?),
        ) else {
            return Ok(None);
        };
        let text = |index| row.get::<_, Option<String>>(index).ok().flatten();
        Ok(Some(Self {
            seq: row.get(0)?,
            thread,
            kind,
            at,
            start: text(4),
            end: text(5),
            usage: [6, 7, 8, 9].map(|index| row.get::<_, i64>(index).unwrap_or(0).max(0) as u64),
            hosted: row.get::<_, i64>(13).unwrap_or(0).clamp(0, 1_000),
            compacting: row
                .get::<_, Option<bool>>(10)
                .ok()
                .flatten()
                .unwrap_or(false),
            status: text(11),
            interrupted: text(12),
        }))
    }
}

/// Plays owned threads' request events in seq order into their calls, the
/// requests that ended without one, and their web searches.
#[derive(Default)]
struct Replay {
    calls: Vec<Call>,
    searches: Vec<Search>,
    /// Thread to when its unanswered request started.
    pending: HashMap<String, i64>,
    /// Keeps only the calls and searches that reach into this window, when
    /// replaying more of the store than one chunk's.
    window: Option<(i64, i64)>,
}

impl Replay {
    /// Plays one event. Returns whether it ended the thread's request or
    /// turn: a call, the end of a compaction, or a status ending a turn.
    fn feed(&mut self, event: Event) -> bool {
        let Event {
            seq,
            thread,
            kind,
            at,
            ..
        } = &event;
        let (seq, at) = (*seq, *at);
        match kind.as_str() {
            "webSearch" => {
                if self.reaches(at, at) {
                    self.searches.push(Search {
                        thread: event.thread,
                        at,
                    });
                }
                false
            }
            "call" => {
                self.pending.remove(thread);
                let (Some(Ok(start)), Some(Ok(end))) = (
                    event.start.as_deref().map(millis),
                    event.end.as_deref().map(millis),
                ) else {
                    return true;
                };
                if !self.reaches(start.min(end), end) {
                    return true;
                }
                // Hosted searches count when their call completed.
                if self.reaches(end, end) {
                    self.searches.extend((0..event.hosted).map(|_| Search {
                        thread: thread.clone(),
                        at: end,
                    }));
                }
                let [input, cached, write, output] = event.usage;
                self.calls.push(Call {
                    seq,
                    thread: event.thread,
                    start: start.min(end),
                    end,
                    tokens: Tokens::from_usage(input, cached, write, output),
                });
                true
            }
            "context" => {
                self.close(thread, at, seq);
                self.pending.insert(event.thread, at);
                false
            }
            "compacting" => {
                self.close(thread, at, seq);
                if event.compacting {
                    self.pending.insert(event.thread, at);
                }
                !event.compacting
            }
            _ => {
                // A restart records the status of a turn it interrupted
                // when the daemon starts again, naming when it stopped:
                // the request ended then, not across the downtime.
                let interrupted = event
                    .interrupted
                    .as_deref()
                    .and_then(|interrupted| millis(interrupted).ok());
                if let Some(interrupted) = interrupted {
                    self.close(thread, interrupted.min(at), seq);
                    true
                } else if !matches!(event.status.as_deref(), Some("running" | "waiting")) {
                    self.close(thread, at, seq);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Whether something from `start` to `end` reaches into the window:
    /// it samples there, or ends there and counts there.
    fn reaches(&self, start: i64, end: i64) -> bool {
        self.window
            .is_none_or(|(from, to)| end >= from && start < to)
    }

    /// A request that ends without a call still sampled until it ended.
    fn close(&mut self, thread: &str, end: i64, seq: i64) {
        if let Some(start) = self.pending.remove(thread)
            && end > start
            && self.reaches(start, end)
        {
            self.calls.push(Call {
                seq,
                thread: thread.to_owned(),
                start,
                end,
                tokens: Tokens::default(),
            });
        }
    }
}

/// Brings `cache` up to the store's newest event and drops calls older
/// than the retention. `events_kind_thread` finds the request events, and
/// the seq filter reads only the ones this cache has not seen; history that
/// was deleted or replaced since (an archive, an import) is read again. A
/// cache being built first notes where every day's request events lie,
/// then replays only the retention's.
fn refresh(
    conn: &Connection,
    cache: &mut Cache,
    threads: &HashMap<String, ThreadInfo>,
    now: i64,
) -> Result<()> {
    let newest: i64 = conn.query_row("SELECT coalesce(max(seq),0) FROM events", [], |row| {
        row.get(0)
    })?;
    // Request events up to `through`, and those after `floor` among them.
    let count = |floor: i64, through: i64| -> rusqlite::Result<(i64, i64)> {
        conn.prepare_cached(&format!(
            "SELECT count(*), count(CASE WHEN seq>?1 THEN 1 END) FROM events
             WHERE {KINDS} AND seq<=?2"
        ))?
        .query_row([floor, through], |row| Ok((row.get(0)?, row.get(1)?)))
    };
    let adopted = threads
        .iter()
        .any(|(id, info)| info.owned && cache.strangers.binary_search(&hash(id)).is_ok());
    let mut rebuild = adopted || newest < cache.through;
    if !rebuild && cache.through > 0 {
        let (all, seen) = count(cache.floor, cache.through)?;
        rebuild = seen != cache.seen;
        if all != cache.all {
            cache.epoch += 1;
        }
    }
    if rebuild {
        *cache = Cache {
            epoch: cache.epoch + 1,
            ..Cache::default()
        };
    }
    cache.strangers = threads
        .iter()
        .filter(|(_, info)| !info.owned)
        .map(|(id, _)| hash(id))
        .collect();
    cache.strangers.sort_unstable();
    let since = now - RETAIN_DAYS * DAY_MS;
    let building = cache.through == 0;
    let mut after = cache.through;
    if building {
        note_days(conn, &mut cache.days, threads, newest)?;
        after = cache.days.after(since).map_or(newest, |first| first - 1);
    }
    // A cache being built takes its floor from the first event it reads.
    let mut floor = building.then_some(newest);
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM events
         WHERE {KINDS} AND seq>?1 AND seq<=?2 AND (?4 OR at>=?3)
         ORDER BY seq"
    ))?;
    // Events new since the last read are noted whenever they were made.
    let mut rows = statement.query(params![after, newest, rfc3339(since), !building])?;
    let mut backdated = false;
    while let Some(row) = rows.next()? {
        if floor == Some(newest) {
            floor = Some(row.get::<_, i64>(0)? - 1);
        }
        let Some(event) = Event::read(row)? else {
            continue;
        };
        if !threads.get(&event.thread).is_some_and(|info| info.owned) {
            continue;
        }
        backdated |= !building && event.at < cache.days.latest;
        cache.days.note(event.seq, event.at);
        if let Some(Ok(start)) = event.start.as_deref().map(millis) {
            cache.days.note(event.seq, start);
        }
        if event.at >= since {
            cache.replay.feed(event);
        }
    }
    drop(rows);
    if backdated {
        cache.epoch += 1;
    }
    if let Some(floor) = floor {
        cache.floor = floor;
    }
    cache.through = newest;
    (cache.all, cache.seen) = count(cache.floor, newest)?;
    cache.replay.calls.retain(|call| call.end >= since);
    cache.replay.searches.retain(|search| search.at >= since);
    cache.replay.pending.retain(|_, start| *start >= since);
    Ok(())
}

/// Notes the day of every owned thread's request event through `newest`,
/// and the day each call started, which a call's event may come days
/// after. Reads only the events' times, and calls' bodies for their starts.
fn note_days(
    conn: &Connection,
    days: &mut Days,
    threads: &HashMap<String, ThreadInfo>,
    newest: i64,
) -> Result<()> {
    let owned = |row: &Row<'_>| -> rusqlite::Result<bool> {
        Ok(row
            .get_ref(1)?
            .as_str_or_null()?
            .and_then(|thread| threads.get(thread))
            .is_some_and(|info| info.owned))
    };
    let mut statement = conn.prepare_cached(
        "SELECT seq, thread_id, at FROM events INDEXED BY events_kind_thread
         WHERE json_extract(body,'$.kind') IN ('context','compacting','status','webSearch')
            AND seq<=?1",
    )?;
    let mut rows = statement.query([newest])?;
    while let Some(row) = rows.next()? {
        if let (true, Some(Ok(at))) = (owned(row)?, row.get_ref(2)?.as_str_or_null()?.map(millis)) {
            days.note(row.get(0)?, at);
        }
    }
    let mut statement = conn.prepare_cached(
        "SELECT seq, thread_id, at,
                coalesce(json_extract(body,'$.requestedAt'), json_extract(body,'$.startedAt'))
         FROM events INDEXED BY events_kind_thread
         WHERE json_extract(body,'$.kind')='call' AND seq<=?1",
    )?;
    let mut rows = statement.query([newest])?;
    while let Some(row) = rows.next()? {
        if !owned(row)? {
            continue;
        }
        let seq = row.get(0)?;
        if let Some(Ok(at)) = row.get_ref(2)?.as_str_or_null()?.map(millis) {
            days.note(seq, at);
        }
        let start = row.get::<_, Option<String>>(3).ok().flatten();
        if let Some(Ok(start)) = start.as_deref().map(millis) {
            days.note(seq, start);
        }
    }
    Ok(())
}

fn threads(conn: &Connection, host: &str) -> Result<HashMap<String, ThreadInfo>> {
    let mut statement = conn.prepare(
        "SELECT id, json_extract(body,'$.title'), json_extract(body,'$.warp'),
                json_extract(body,'$.parent') IS NOT NULL OR json_extract(body,'$.delegation') IS NOT NULL,
                json_extract(body,'$.status') IN ('running','waiting'),
                json_extract(body,'$.host')=?1
         FROM threads",
    )?;
    let rows = statement.query_map([host], |row| {
        Ok((
            row.get::<_, String>(0)?,
            ThreadInfo {
                title: row.get(1)?,
                warp: row.get(2)?,
                subagent: row.get(3)?,
                running: row.get::<_, Option<bool>>(4)?.unwrap_or(false),
                owned: row.get::<_, Option<bool>>(5)?.unwrap_or(false),
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The requests in flight now: a running thread's unanswered request,
/// unless it is too old to still be waiting for its call.
fn open(cache: &Cache, threads: &HashMap<String, ThreadInfo>, now: i64) -> Vec<Open> {
    cache
        .replay
        .pending
        .iter()
        .filter(|(thread, start)| {
            threads.get(*thread).is_some_and(|info| info.running)
                && now - **start <= IN_FLIGHT_LIMIT_MS
        })
        .map(|(thread, start)| Open {
            thread: thread.clone(),
            start: *start,
        })
        .collect()
}

/// Drops the calls kept for the store under `root`, as a restart would.
#[cfg(test)]
pub fn forget(root: &Path) {
    CACHE.lock().remove(root);
}

/// The series for `query` from the store under `root`, on a read-only
/// connection so no writer waits on it. `quota` is this host's web search
/// quota today.
pub fn read(
    root: &Path,
    host: &str,
    query: &Query,
    now: DateTime<Utc>,
    quota: Quota,
) -> Result<Series> {
    read_with(root, None, host, query, now, quota, None)
}

/// [`read`] in a process that holds the store's lock, `lock`: the reader's
/// connection holds it too, for as long as it is open (`store::connect`).
pub fn read_holding(
    root: &Path,
    lock: Option<crate::store::StoreLock>,
    host: &str,
    query: &Query,
    now: DateTime<Utc>,
    quota: Quota,
) -> Result<Series> {
    read_with(root, lock, host, query, now, quota, None)
}

/// [`read`], from the store even for a window the cache holds, in chunks
/// of `chunk` milliseconds.
#[cfg(test)]
pub fn read_history(
    root: &Path,
    host: &str,
    query: &Query,
    now: DateTime<Utc>,
    quota: Quota,
    chunk: i64,
) -> Result<Series> {
    read_with(root, None, host, query, now, quota, Some(chunk))
}

/// [`read`]; with `history`, from the store in chunks of that many
/// milliseconds whatever the window.
fn read_with(
    root: &Path,
    lock: Option<crate::store::StoreLock>,
    host: &str,
    query: &Query,
    now: DateTime<Utc>,
    quota: Quota,
    history: Option<i64>,
) -> Result<Series> {
    let buckets = Buckets::of(query)?;
    let today = query.today.as_deref().map(millis).transpose()?;
    let now = now.timestamp_millis();
    let conn = crate::store::connect(
        root.join("threads.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
        lock,
    )
    .context("Opening analytics reader")?;
    conn.busy_timeout(Duration::from_secs(5))?;
    // One read transaction, so the threads, the deletion check, and the new
    // events all come from one snapshot: an archive committing mid-read
    // cannot leave its deleted calls cached under an updated count.
    let snapshot = conn.unchecked_transaction()?;
    let threads = threads(&snapshot, host)?;
    let (recent, first, token) = {
        let mut caches = CACHE.lock();
        let cache = caches.entry(root.to_path_buf()).or_default();
        refresh(&snapshot, cache, &threads, now).context("Reading model calls")?;
        let first = cache.days.first.map(rfc3339);
        let token = history_token(cache, &threads);
        if buckets.from() >= now - RETAIN_DAYS * DAY_MS && history.is_none() {
            let mut series = series(
                query,
                &cache.replay.calls,
                &open(cache, &threads, now),
                &threads,
                now,
            )?;
            add_searches(
                &mut series,
                query,
                &cache.replay.searches,
                &threads,
                now,
                quota,
            )?;
            series.first = first;
            series.history = Some(token);
            return Ok(series);
        }
        let chunk = history.unwrap_or(CHUNK_MS);
        (
            Recent::of(cache, &buckets, chunk, today, &threads, now),
            first,
            token,
        )
    };
    // The store read runs without the cache's lock, so it holds up no
    // other window.
    let mut series = self::history(
        &snapshot, query, &buckets, today, &threads, recent, now, quota,
    )
    .context("Reading model calls from history")?;
    series.first = first;
    series.history = Some(token);
    Ok(series)
}

/// What a history read takes from the cache: the requests in flight and
/// the summary's calls and searches, which are recent, and where each of
/// its chunks' request events lie.
struct Recent {
    open: Vec<Open>,
    /// The retained calls that ended since the window's `today`.
    today: Vec<Call>,
    searches_today: ScopeCount,
    chunks: Vec<Chunk>,
}

/// A run of a window's buckets, and the seqs its request events lie
/// between ([`Days::bounds`]).
type Chunk = (Range<usize>, Option<(i64, i64)>);

impl Recent {
    fn of(
        cache: &Cache,
        buckets: &Buckets,
        chunk: i64,
        today: Option<i64>,
        threads: &HashMap<String, ThreadInfo>,
        now: i64,
    ) -> Self {
        let mut searches = SearchTally::default();
        searches.add(
            &mut Groups::new(),
            0,
            0,
            &Buckets::none(),
            today,
            &cache.replay.searches,
            threads,
            now,
        );
        Self {
            open: open(cache, threads, now),
            today: today
                .map(|today| {
                    cache
                        .replay
                        .calls
                        .iter()
                        .filter(|call| call.end >= today)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            searches_today: searches.today,
            chunks: buckets
                .chunks(chunk)
                .into_iter()
                .map(|range| {
                    let bounds = cache
                        .days
                        .bounds(buckets.starts[range.start], buckets.end(range.end - 1));
                    (range, bounds)
                })
                .collect(),
        }
    }
}

/// The series for a window the cache does not reach, from the store: each
/// chunk replays every owned thread's request events from where the
/// thread stood before the chunk to the end of what it was doing at the
/// chunk's end, tallies the chunk's buckets, and lets its calls go.
#[allow(clippy::too_many_arguments)]
fn history(
    conn: &Connection,
    query: &Query,
    buckets: &Buckets,
    today: Option<i64>,
    threads: &HashMap<String, ThreadInfo>,
    recent: Recent,
    now: i64,
    quota: Quota,
) -> Result<Series> {
    let count = buckets.count();
    let mut groups = Groups::new();
    let mut peaks = Peaks {
        all: vec![0; count],
        top_level: vec![0; count],
        subagent: vec![0; count],
    };
    let mut searches = SearchTally::default();
    for (range, bounds) in recent.chunks {
        let chunk = buckets.slice(range.clone());
        let mut replay = Replay {
            window: Some((chunk.from(), chunk.to)),
            ..Replay::default()
        };
        if let Some((lo, hi)) = bounds {
            for (thread, info) in threads {
                if info.owned {
                    replay_thread(conn, &mut replay, thread, lo, hi)?;
                }
            }
        }
        let tally = tally(&chunk, None, &replay.calls, &recent.open, threads, now);
        for (key, part) in tally.groups {
            groups
                .entry(key)
                .or_insert_with(|| Group::empty(part.warp.clone(), part.subagent, count))
                .place(range.start, &part);
        }
        peaks.all[range.clone()].copy_from_slice(&tally.peaks.all);
        peaks.top_level[range.clone()].copy_from_slice(&tally.peaks.top_level);
        peaks.subagent[range.clone()].copy_from_slice(&tally.peaks.subagent);
        searches.add(
            &mut groups,
            count,
            range.start,
            &chunk,
            None,
            &replay.searches,
            threads,
            now,
        );
    }
    let summary = tally(
        &Buckets::none(),
        today,
        &recent.today,
        &recent.open,
        threads,
        now,
    );
    searches.today = recent.searches_today;
    Ok(Series {
        from: rfc3339(buckets.from()),
        to: rfc3339(buckets.to),
        bucket: query.bucket,
        count,
        groups: groups.into_values().collect(),
        peaks,
        today: summary.today,
        in_flight: summary.in_flight,
        hosts: Vec::new(),
        peaks_summed: false,
        web_search: Some(searches.finish(threads, quota)),
        first: None,
        history: None,
    })
}

/// Plays `thread`'s request events into `replay`: from its newest request
/// start before seq `lo`, after which the replay knows where it stood,
/// through `hi`, and on until the request or turn under way at `hi`
/// ends, so a call made in the chunk counts however late it completed.
/// Each kind is read in seq order on its index and merged.
fn replay_thread(
    conn: &Connection,
    replay: &mut Replay,
    thread: &str,
    lo: i64,
    hi: i64,
) -> Result<()> {
    let mut head = None;
    {
        let mut statement = conn.prepare_cached(
            "SELECT seq FROM events INDEXED BY events_kind_thread
             WHERE json_extract(body,'$.kind')=?1 AND thread_id=?2 AND seq<?3
             ORDER BY seq DESC LIMIT 1",
        )?;
        for kind in ["context", "compacting"] {
            let seq: Option<i64> = statement
                .query_row(params![kind, thread, lo], |row| row.get(0))
                .optional()?;
            head = head.max(seq);
        }
    }
    let sql = format!(
        "SELECT {COLUMNS} FROM events INDEXED BY events_kind_thread
         WHERE json_extract(body,'$.kind')=?1 AND thread_id=?2 AND seq>=?3
         ORDER BY seq"
    );
    let mut statements = REQUEST_KINDS
        .iter()
        .map(|_| conn.prepare_cached(&sql))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let from = head.unwrap_or(lo);
    let mut cursors = statements
        .iter_mut()
        .zip(REQUEST_KINDS)
        .map(|(statement, kind)| statement.query(params![kind, thread, from]))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut next = cursors
        .iter_mut()
        .map(next_event)
        .collect::<rusqlite::Result<Vec<_>>>()?;
    while let Some(index) = (0..next.len())
        .filter_map(|index| Some((next[index].as_ref()?.seq, index)))
        .min()
        .map(|(_, index)| index)
    {
        let Some(event) = next[index].take() else {
            break;
        };
        next[index] = next_event(&mut cursors[index])?;
        let seq = event.seq;
        if replay.feed(event) && seq > hi && !replay.pending.contains_key(thread) {
            break;
        }
    }
    replay.pending.remove(thread);
    Ok(())
}

fn next_event(rows: &mut Rows<'_>) -> rusqlite::Result<Option<Event>> {
    while let Some(row) = rows.next()? {
        if let Some(event) = Event::read(row)? {
            return Ok(Some(event));
        }
    }
    Ok(None)
}

fn add<T: Copy + std::ops::AddAssign>(into: &mut [T], from: &[T]) {
    for (into, from) in into.iter_mut().zip(from) {
        *into += *from;
    }
}

/// One linked host's answer to `analytics`: its host id, name, and series.
pub type Answer = (String, String, Result<Value>);

/// Adds each linked host's own series to this host's. A host that did not
/// answer, or answered for another window, is listed as not included. Each
/// host counts only the threads it owns, so nothing counts twice.
pub fn combine(mut own: Series, me: HostPart, answers: Vec<Answer>) -> Series {
    // The history of every host, and which hosts count: a host joining or
    // dropping out changes older windows too.
    let mut histories = vec![format!(
        "{}={}",
        me.host,
        own.history.as_deref().unwrap_or("-")
    )];
    own.hosts.push(me);
    let count = own.count;
    for (host, name, answer) in answers {
        let series = answer.and_then(|value| {
            let series: Series = serde_json::from_value(value)?;
            ensure!(
                series.from == own.from && series.bucket == own.bucket && series.count == own.count,
                "answered for another window"
            );
            Ok(series)
        });
        let series = match series {
            Ok(series) => series,
            Err(error) => {
                histories.push(format!("{host}!"));
                own.hosts.push(HostPart {
                    host,
                    name,
                    included: false,
                    reason: Some(format!("{error:#}")),
                });
                continue;
            }
        };
        match (&mut own.web_search, series.web_search) {
            (Some(mine), Some(theirs)) => {
                mine.today.top_level += theirs.today.top_level;
                mine.today.subagent += theirs.today.subagent;
                mine.quota.used += theirs.quota.used;
                mine.quota.limit += theirs.quota.limit;
                mine.threads.extend(theirs.threads);
                mine.missing.extend(theirs.missing);
            }
            (Some(mine), None) => mine.missing.push(name.clone()),
            (None, _) => {}
        }
        histories.push(format!(
            "{host}={}",
            series.history.as_deref().unwrap_or("-")
        ));
        // The page reaches back to the earliest first request of any host.
        if let Some(theirs) = series.first
            && let Ok(at) = millis(&theirs)
            && own
                .first
                .as_deref()
                .is_none_or(|mine| millis(mine).is_ok_and(|mine| at < mine))
        {
            own.first = Some(theirs);
        }
        for mut group in series.groups {
            // A build without searches sends none per bucket.
            group.searches.resize(count, 0);
            match own
                .groups
                .iter_mut()
                .find(|mine| mine.warp == group.warp && mine.subagent == group.subagent)
            {
                Some(mine) => {
                    add(&mut mine.sampling, &group.sampling);
                    add(&mut mine.input, &group.input);
                    add(&mut mine.cached_input, &group.cached_input);
                    add(&mut mine.cache_write, &group.cache_write);
                    add(&mut mine.output, &group.output);
                    add(&mut mine.searches, &group.searches);
                }
                None => own.groups.push(group),
            }
        }
        add(&mut own.peaks.all, &series.peaks.all);
        add(&mut own.peaks.top_level, &series.peaks.top_level);
        add(&mut own.peaks.subagent, &series.peaks.subagent);
        for (mine, theirs) in [
            (&mut own.today.top_level, series.today.top_level),
            (&mut own.today.subagent, series.today.subagent),
        ] {
            mine.tokens += theirs.tokens;
            mine.seconds += theirs.seconds;
        }
        own.in_flight.top_level += series.in_flight.top_level;
        own.in_flight.subagent += series.in_flight.subagent;
        own.peaks_summed = true;
        own.hosts.push(HostPart {
            host,
            name,
            included: true,
            reason: None,
        });
    }
    for group in &mut own.groups {
        for value in &mut group.sampling {
            *value = (*value * 1_000.0).round() / 1_000.0;
        }
    }
    if let Some(searches) = &mut own.web_search {
        top_threads(&mut searches.threads);
    }
    histories.sort();
    own.history = Some(histories.join(" "));
    own
}

/// Asks every linked host for its own series at once, each bounded by
/// `bound`, so one slow host delays the page by `bound` at most.
pub async fn ask_peers(query: &Value, peers: Vec<Arc<Peer>>, bound: Duration) -> Vec<Answer> {
    let mut input = query.clone();
    input["hosts"] = Value::Bool(false);
    join_all(peers.into_iter().map(|peer| {
        let request = Request::Workflow {
            thread_id: String::new(),
            operation: "analytics".into(),
            input: Some(input.clone()),
        };
        async move {
            let answer = match tokio::time::timeout(bound, peer.call(request)).await {
                Ok(answer) => answer,
                Err(_) => Err(anyhow!(
                    "{} did not answer within {}s",
                    peer.name,
                    bound.as_secs_f32()
                )),
            };
            (peer.host.clone(), peer.name.clone(), answer)
        }
    }))
    .await
}
