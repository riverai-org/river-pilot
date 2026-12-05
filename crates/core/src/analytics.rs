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
use river_pilot_harness::{RouteKind, Routing};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Rows, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{peers::Peer, provider::Provider, session::Request};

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

/// Logarithmic histogram ratio for window-level latency summaries (`<= 1%`
/// relative quantile error across `[1 .. u32::MAX]`).
pub const LATENCY_SUMMARY_GAMMA: f64 = 1.02;

/// Logarithmic histogram ratio for per-bucket latency trend histograms
/// (`<= 2.5%` relative quantile error).
pub const LATENCY_BUCKET_GAMMA: f64 = 1.05;

/// Minimum decode window (ms) required before computing decode tok/s, avoiding
/// single-chunk timing spikes.
const MIN_DECODE_MS: i64 = 100;

/// Minimum output tokens required before computing decode tok/s.
const MIN_DECODE_OUTPUT_TOKENS: u64 = 10;

/// Scale factor for storing decode tok/s as integer tenths (`deci-tok/s`) inside
/// [`LogHistogram`].
pub const DECODE_TPS_SCALE: f64 = 10.0;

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
    /// Include per-(model, effort, provider, route) latency histograms.
    /// Opt-in so older callers receive zero extra payload bytes.
    #[serde(default)]
    pub latency: bool,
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
    pub(crate) latency: Option<CallLatency>,
}

/// Compact per-call latency measurements retained in memory (zero heap
/// allocations per call; strings are interned inside `Replay::strings`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CallLatency {
    pub model: Option<u32>,
    pub effort: Option<u32>,
    pub provider: Option<u32>,
    pub provider_name: Option<u32>,
    pub route: Option<RouteKind>,
    /// Legacy fallback fields populated only when `provider` or `route` is absent.
    pub legacy_base_url: Option<u32>,
    pub legacy_auth: Option<u32>,
    pub has_gateway_header: bool,
    pub ttft_ms: Option<u32>,
    pub first_visible_ms: Option<u32>,
    pub missing_first_visible: bool,
    pub total_ms: u32,
    pub decode_deci_tps: Option<u32>,
    pub retried: bool,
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
    /// The window's model latency histograms; present when [`Query::latency`]
    /// is true and missing from older daemons without latency analytics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<Latency>,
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

fn default_summary_gamma() -> f64 {
    LATENCY_SUMMARY_GAMMA
}

fn default_bucket_gamma() -> f64 {
    LATENCY_BUCKET_GAMMA
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Associative, commutative sparse logarithmic histogram (DDSketch-style) for
/// bounded-error percentile aggregation across linked hosts and history chunks.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LogHistogram {
    pub count: u64,
    pub min: u32,
    pub max: u32,
    pub sum: u64,
    /// Sorted `(bin_index, count)` pairs; empty when `count == 0`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<(u16, u32)>,
}

impl LogHistogram {
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Maps an integer measurement to its sparse log bin index.
    /// `0` maps to bin `0`; `v >= 1` maps to `floor(ln(v) / ln(gamma)) + 1`.
    pub fn bin_for(value: u32, gamma: f64) -> u16 {
        if value == 0 {
            0
        } else {
            let index = (f64::from(value).ln() / gamma.ln()).floor() as u64 + 1;
            index.min(u64::from(u16::MAX)) as u16
        }
    }

    /// Geometric midpoint of `bin`, covering `[gamma^(bin-1), gamma^bin)`.
    pub fn bin_midpoint(bin: u16, gamma: f64) -> f64 {
        if bin == 0 {
            0.0
        } else {
            gamma.powf(f64::from(bin) - 0.5)
        }
    }

    /// Records one measurement using binning ratio `gamma`.
    pub fn add(&mut self, value: u32, gamma: f64) {
        if self.count == 0 {
            self.min = value;
            self.max = value;
        } else {
            self.min = self.min.min(value);
            self.max = self.max.max(value);
        }
        self.count = self.count.saturating_add(1);
        self.sum = self.sum.saturating_add(u64::from(value));
        let bin = Self::bin_for(value, gamma);
        match self.bins.binary_search_by_key(&bin, |&(index, _)| index) {
            Ok(pos) => self.bins[pos].1 = self.bins[pos].1.saturating_add(1),
            Err(pos) => self.bins.insert(pos, (bin, 1)),
        }
    }

    /// Canonicalizes `bins` into strictly ascending, non-zero `(bin, count)` pairs.
    fn normalize(&mut self) {
        if self.count == 0 {
            self.min = 0;
            self.max = 0;
            self.sum = 0;
            self.bins.clear();
            return;
        }
        let sorted = self.bins.windows(2).all(|pair| pair[0].0 < pair[1].0)
            && self.bins.iter().all(|&(_, count)| count > 0);
        if sorted {
            return;
        }
        self.bins.sort_unstable_by_key(|&(bin, _)| bin);
        let mut out: Vec<(u16, u32)> = Vec::with_capacity(self.bins.len());
        for (bin, count) in self.bins.drain(..) {
            if count == 0 {
                continue;
            }
            if let Some(last) = out.last_mut()
                && last.0 == bin
            {
                last.1 = last.1.saturating_add(count);
            } else {
                out.push((bin, count));
            }
        }
        self.bins = out;
    }

    /// Merges `other` (recorded with the same `gamma`) into `self`.
    pub fn merge(&mut self, other: &Self) {
        if other.count == 0 {
            return;
        }
        if self.count == 0 {
            *self = other.clone();
            self.normalize();
            return;
        }
        self.normalize();
        let mut rhs = other.clone();
        rhs.normalize();
        self.min = self.min.min(rhs.min);
        self.max = self.max.max(rhs.max);
        self.count = self.count.saturating_add(rhs.count);
        self.sum = self.sum.saturating_add(rhs.sum);
        let mut merged = Vec::with_capacity(self.bins.len() + rhs.bins.len());
        let (mut i, mut j) = (0, 0);
        while i < self.bins.len() && j < rhs.bins.len() {
            let (left_bin, left_count) = self.bins[i];
            let (right_bin, right_count) = rhs.bins[j];
            if left_bin < right_bin {
                merged.push((left_bin, left_count));
                i += 1;
            } else if right_bin < left_bin {
                merged.push((right_bin, right_count));
                j += 1;
            } else {
                merged.push((left_bin, left_count.saturating_add(right_count)));
                i += 1;
                j += 1;
            }
        }
        merged.extend_from_slice(&self.bins[i..]);
        merged.extend_from_slice(&rhs.bins[j..]);
        self.bins = merged;
    }

    /// Estimates quantile `p` (`0.0..=1.0`), clamped to `[min, max]`.
    pub fn quantile(&self, p: f64, gamma: f64) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let p = p.clamp(0.0, 1.0);
        if p <= 0.0 {
            return Some(f64::from(self.min));
        }
        if p >= 1.0 {
            return Some(f64::from(self.max));
        }
        let target = (p * self.count as f64).ceil().max(1.0) as u64;
        let mut seen = 0u64;
        for &(bin, count) in &self.bins {
            seen = seen.saturating_add(u64::from(count));
            if seen >= target {
                let value = Self::bin_midpoint(bin, gamma);
                return Some(value.clamp(f64::from(self.min), f64::from(self.max)));
            }
        }
        Some(f64::from(self.max))
    }

    pub fn mean(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum as f64 / self.count as f64)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Latency {
    #[serde(default = "default_summary_gamma")]
    pub summary_gamma: f64,
    #[serde(default = "default_bucket_gamma")]
    pub bucket_gamma: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summary: Vec<LatencyCell>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buckets: Vec<LatencyBucket>,
    /// Included peer host names whose build omitted latency analytics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    /// Eligible window calls that lacked a recorded `effort` (legacy rows).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub legacy_missing_effort: u64,
    /// Eligible window calls that lacked a recorded `firstVisibleAt` (legacy rows).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub legacy_missing_visible: u64,
}

impl Default for Latency {
    fn default() -> Self {
        Self {
            summary_gamma: LATENCY_SUMMARY_GAMMA,
            bucket_gamma: LATENCY_BUCKET_GAMMA,
            summary: Vec::new(),
            buckets: Vec::new(),
            missing: Vec::new(),
            legacy_missing_effort: 0,
            legacy_missing_visible: 0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LatencyCell {
    pub host: String,
    pub provider: String,
    pub provider_name: String,
    pub route: RouteKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub subagent: bool,
    pub n: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub retried: u64,
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub ttft: LogHistogram,
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub first_visible: LogHistogram,
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub total: LogHistogram,
    /// Decode throughput in tenths of output tokens/sec (`DECODE_TPS_SCALE`).
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub decode_tps: LogHistogram,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LatencyBucket {
    pub bucket: usize,
    /// Index into [`Latency::summary`].
    pub cell: usize,
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub ttft: LogHistogram,
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub first_visible: LogHistogram,
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub total: LogHistogram,
    #[serde(default, skip_serializing_if = "LogHistogram::is_empty")]
    pub decode_tps: LogHistogram,
}

/// Snapshot of a host's configured providers used to resolve legacy `call`
/// records that predate explicit `routing.provider` / `routing.route` stamping,
/// without writing anything back to SQLite.
#[derive(Clone, Debug, Default)]
pub struct ProviderResolver {
    entries: Vec<ResolvedProvider>,
}

#[derive(Clone, Debug)]
struct ResolvedProvider {
    base_url: String,
    auth: String,
    provider_id: String,
    provider_name: String,
    route: RouteKind,
    gateway_route: RouteKind,
}

impl ProviderResolver {
    pub fn from_providers(providers: &[Provider]) -> Self {
        let leads = crate::provider::group_leads(providers);
        let entries = providers
            .iter()
            .map(|provider| {
                let lead = leads.get(provider.id.as_str()).copied().unwrap_or(provider);
                let plain = Routing {
                    base_url: provider.base_url.clone(),
                    ..Routing::default()
                };
                let mut with_gateway = plain.clone();
                with_gateway
                    .headers
                    .insert("x-gateway-header".to_owned(), "1".to_owned());
                ResolvedProvider {
                    base_url: normalize_base_url(&provider.base_url),
                    auth: provider.credential.label(),
                    provider_id: lead.id.clone(),
                    provider_name: lead.display_name().to_owned(),
                    route: crate::provider::classify_route(provider, &plain),
                    gateway_route: crate::provider::classify_route(provider, &with_gateway),
                }
            })
            .collect();
        Self { entries }
    }

    fn resolve(
        &self,
        base_url: Option<&str>,
        auth: Option<&str>,
        has_gateway_header: bool,
    ) -> (String, String, RouteKind) {
        let normalized = base_url.map(normalize_base_url);
        if let Some(url) = normalized.as_deref() {
            let matched = auth
                .and_then(|auth| {
                    self.entries
                        .iter()
                        .find(|entry| entry.base_url == url && entry.auth == auth)
                })
                .or_else(|| self.entries.iter().find(|entry| entry.base_url == url));
            if let Some(entry) = matched {
                let route = if has_gateway_header {
                    entry.gateway_route
                } else {
                    entry.route
                };
                return (
                    entry.provider_id.clone(),
                    entry.provider_name.clone(),
                    route,
                );
            }
            // Fall back to compiled-in preset templates so removed/default
            // presets still resolve cleanly on legacy calls.
            for preset in crate::provider::presets() {
                if let Some(provider) = preset
                    .providers
                    .iter()
                    .find(|provider| normalize_base_url(&provider.base_url) == url)
                {
                    let mut routing = Routing {
                        base_url: provider.base_url.clone(),
                        ..Routing::default()
                    };
                    if has_gateway_header {
                        routing
                            .headers
                            .insert("x-gateway-header".to_owned(), "1".to_owned());
                    }
                    let lead = preset.providers.first().unwrap_or(provider);
                    let route = crate::provider::classify_route(provider, &routing);
                    return (lead.id.clone(), preset.name.clone(), route);
                }
            }
        }
        let route = if has_gateway_header {
            RouteKind::Gateway
        } else if base_url.is_some_and(crate::provider::is_loopback_url) {
            RouteKind::Local
        } else {
            RouteKind::Direct
        };
        ("unknown".to_owned(), "Unknown".to_owned(), route)
    }

    fn fingerprint(&self) -> u64 {
        let mut acc = 0u64;
        for (index, entry) in self.entries.iter().enumerate() {
            acc = acc.wrapping_add(hash((
                index,
                &entry.base_url,
                &entry.auth,
                &entry.provider_id,
                &entry.provider_name,
                route_rank(entry.route),
                route_rank(entry.gateway_route),
            )));
        }
        acc
    }
}

fn normalize_base_url(url: &str) -> String {
    url.trim_end_matches('/').to_owned()
}

fn route_rank(route: RouteKind) -> u8 {
    match route {
        RouteKind::Direct => 0,
        RouteKind::Gateway => 1,
        RouteKind::Local => 2,
    }
}

fn parse_route_kind(value: &str) -> Option<RouteKind> {
    match value {
        "direct" => Some(RouteKind::Direct),
        "gateway" => Some(RouteKind::Gateway),
        "local" => Some(RouteKind::Local),
        _ => None,
    }
}

fn has_gateway_header_json(raw: &str) -> bool {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    map.keys().any(|key| key.starts_with("x-gateway-"))
}

#[derive(Default)]
struct Strings {
    values: Vec<String>,
    index: HashMap<String, u32>,
}

impl Strings {
    fn intern(&mut self, value: &str) -> Option<u32> {
        if value.is_empty() {
            return None;
        }
        if let Some(&id) = self.index.get(value) {
            return Some(id);
        }
        let id = u32::try_from(self.values.len()).ok()?;
        self.values.push(value.to_owned());
        self.index.insert(value.to_owned(), id);
        Some(id)
    }

    fn get(&self, id: u32) -> Option<&str> {
        self.values.get(id as usize).map(String::as_str)
    }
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
        latency: None,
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

/// Latency histograms tallied across one or more runs of a window's buckets.
#[derive(Default)]
struct LatencyTally {
    cells: HashMap<LatencyKey, usize>,
    summary: Vec<LatencyCell>,
    buckets: HashMap<(usize, usize), BucketSketches>,
    legacy_missing_effort: u64,
    legacy_missing_visible: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LatencyKey {
    provider: String,
    provider_name: String,
    route: RouteKind,
    model: String,
    effort: Option<String>,
    subagent: bool,
}

#[derive(Default)]
struct BucketSketches {
    ttft: LogHistogram,
    first_visible: LogHistogram,
    total: LogHistogram,
    decode_tps: LogHistogram,
}

impl LatencyTally {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        host: &str,
        offset: usize,
        buckets: &Buckets,
        calls: &[Call],
        strings: &Strings,
        threads: &HashMap<String, ThreadInfo>,
        resolver: &ProviderResolver,
    ) {
        let unknown = ThreadInfo::default();
        for call in calls {
            let Some(lat) = call.latency else {
                continue;
            };
            let Some(index) = buckets.index(call.end) else {
                continue;
            };
            let Some(model) = lat.model.and_then(|id| strings.get(id)) else {
                continue;
            };
            let effort = lat.effort.and_then(|id| strings.get(id)).map(str::to_owned);
            let explicit_provider = lat.provider.and_then(|id| strings.get(id));
            let explicit_name = lat.provider_name.and_then(|id| strings.get(id));
            let (provider, provider_name, route) =
                if let (Some(provider), Some(route)) = (explicit_provider, lat.route) {
                    (
                        provider.to_owned(),
                        explicit_name.unwrap_or(provider).to_owned(),
                        route,
                    )
                } else {
                    let (fallback_id, fallback_name, fallback_route) = resolver.resolve(
                        lat.legacy_base_url.and_then(|id| strings.get(id)),
                        lat.legacy_auth.and_then(|id| strings.get(id)),
                        lat.has_gateway_header,
                    );
                    let provider = explicit_provider.map(str::to_owned).unwrap_or(fallback_id);
                    let provider_name = explicit_name
                        .or(explicit_provider)
                        .map(str::to_owned)
                        .unwrap_or(fallback_name);
                    let route = lat.route.unwrap_or(fallback_route);
                    (provider, provider_name, route)
                };
            let subagent = threads.get(&call.thread).unwrap_or(&unknown).subagent;
            let key = LatencyKey {
                provider: provider.clone(),
                provider_name: provider_name.clone(),
                route,
                model: model.to_owned(),
                effort: effort.clone(),
                subagent,
            };
            let cell_index = match self.cells.get(&key) {
                Some(&idx) => idx,
                None => {
                    let idx = self.summary.len();
                    self.cells.insert(key, idx);
                    self.summary.push(LatencyCell {
                        host: host.to_owned(),
                        provider,
                        provider_name,
                        route,
                        model: model.to_owned(),
                        effort,
                        subagent,
                        n: 0,
                        retried: 0,
                        ttft: LogHistogram::default(),
                        first_visible: LogHistogram::default(),
                        total: LogHistogram::default(),
                        decode_tps: LogHistogram::default(),
                    });
                    idx
                }
            };
            let cell = &mut self.summary[cell_index];
            cell.n += 1;
            if lat.retried {
                cell.retried += 1;
            }
            if lat.effort.is_none() {
                self.legacy_missing_effort += 1;
            }
            if lat.missing_first_visible {
                self.legacy_missing_visible += 1;
            }
            cell.total.add(lat.total_ms, LATENCY_SUMMARY_GAMMA);
            if let Some(ttft) = lat.ttft_ms {
                cell.ttft.add(ttft, LATENCY_SUMMARY_GAMMA);
            }
            if let Some(visible) = lat.first_visible_ms {
                cell.first_visible.add(visible, LATENCY_SUMMARY_GAMMA);
            }
            if let Some(tps) = lat.decode_deci_tps {
                cell.decode_tps.add(tps, LATENCY_SUMMARY_GAMMA);
            }

            let bucket_entry = self
                .buckets
                .entry((offset + index, cell_index))
                .or_default();
            bucket_entry.total.add(lat.total_ms, LATENCY_BUCKET_GAMMA);
            if let Some(ttft) = lat.ttft_ms {
                bucket_entry.ttft.add(ttft, LATENCY_BUCKET_GAMMA);
            }
            if let Some(visible) = lat.first_visible_ms {
                bucket_entry
                    .first_visible
                    .add(visible, LATENCY_BUCKET_GAMMA);
            }
            if let Some(tps) = lat.decode_deci_tps {
                bucket_entry.decode_tps.add(tps, LATENCY_BUCKET_GAMMA);
            }
        }
    }

    fn finish(self) -> Latency {
        let mut order: Vec<usize> = (0..self.summary.len()).collect();
        order.sort_by(|&a, &b| {
            let left = &self.summary[a];
            let right = &self.summary[b];
            (
                &left.host,
                &left.model,
                &left.effort,
                &left.provider,
                &left.provider_name,
                route_rank(left.route),
                left.subagent,
            )
                .cmp(&(
                    &right.host,
                    &right.model,
                    &right.effort,
                    &right.provider,
                    &right.provider_name,
                    route_rank(right.route),
                    right.subagent,
                ))
        });
        let mut remap = vec![0usize; self.summary.len()];
        for (new_idx, &old_idx) in order.iter().enumerate() {
            remap[old_idx] = new_idx;
        }
        let mut old_summary: Vec<Option<LatencyCell>> =
            self.summary.into_iter().map(Some).collect();
        let summary: Vec<LatencyCell> = order
            .into_iter()
            .filter_map(|old_idx| old_summary[old_idx].take())
            .collect();
        let mut buckets: Vec<LatencyBucket> = self
            .buckets
            .into_iter()
            .map(|((bucket, old_cell), sketches)| LatencyBucket {
                bucket,
                cell: remap[old_cell],
                ttft: sketches.ttft,
                first_visible: sketches.first_visible,
                total: sketches.total,
                decode_tps: sketches.decode_tps,
            })
            .collect();
        buckets.sort_unstable_by_key(|entry| (entry.bucket, entry.cell));
        Latency {
            summary_gamma: LATENCY_SUMMARY_GAMMA,
            bucket_gamma: LATENCY_BUCKET_GAMMA,
            summary,
            buckets,
            missing: Vec::new(),
            legacy_missing_effort: self.legacy_missing_effort,
            legacy_missing_visible: self.legacy_missing_visible,
        }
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
/// changed, how its threads group (warp and scope), and—for latency queries—
/// the provider resolver mappings that classify legacy rows.
fn history_token(
    cache: &Cache,
    threads: &HashMap<String, ThreadInfo>,
    resolver: Option<&ProviderResolver>,
) -> String {
    let grouping = threads
        .iter()
        .filter(|(_, info)| info.owned)
        .fold(0u64, |sum, (id, info)| {
            sum.wrapping_add(hash((id, &info.warp, info.subagent)))
        });
    match resolver {
        Some(resolver) => format!(
            "{}.{}.{grouping:x}.{:x}",
            *RUN,
            cache.epoch,
            resolver.fingerprint()
        ),
        None => format!("{}.{}.{grouping:x}", *RUN, cache.epoch),
    }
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
    "json_extract(body,'$.kind') IN ('call','context','compacting','status','webSearch','retry')";

/// The kinds in [`KINDS`], which a history read follows one by one, each
/// in seq order on the `events_kind_thread` index.
const REQUEST_KINDS: [&str; 6] = [
    "call",
    "context",
    "compacting",
    "status",
    "webSearch",
    "retry",
];

/// A request event's fields, in the order [`Event::read`] takes them.
const COLUMNS: &str = "seq, thread_id, json_extract(body,'$.kind'), at,
    json_extract(body,'$.requestedAt'),
    json_extract(body,'$.startedAt'),
    json_extract(body,'$.completedAt'),
    coalesce(json_extract(body,'$.usage.input_tokens'),0),
    coalesce(json_extract(body,'$.usage.cached_input_tokens'),0),
    coalesce(json_extract(body,'$.usage.cache_creation_input_tokens'),0),
    coalesce(json_extract(body,'$.usage.output_tokens'),0),
    json_extract(body,'$.compacting'),
    json_extract(body,'$.status'),
    json_extract(body,'$.interruptedAt'),
    coalesce(json_extract(body,'$.usage.web_search_requests'),0),
    json_extract(body,'$.attemptRequestedAt'),
    json_extract(body,'$.firstItemAt'),
    json_extract(body,'$.firstVisibleAt'),
    coalesce(json_extract(body,'$.attempts'),1),
    coalesce(json_extract(body,'$.compaction'),0),
    json_extract(body,'$.routing.model'),
    json_extract(body,'$.routing.effort'),
    json_extract(body,'$.routing.provider'),
    json_extract(body,'$.routing.providerName'),
    json_extract(body,'$.routing.route'),
    CASE WHEN json_extract(body,'$.routing.provider') IS NULL OR json_extract(body,'$.routing.route') IS NULL
         THEN json_extract(body,'$.routing.baseUrl') END,
    CASE WHEN json_extract(body,'$.routing.provider') IS NULL OR json_extract(body,'$.routing.route') IS NULL
         THEN json_extract(body,'$.routing.auth') END,
    CASE WHEN json_extract(body,'$.routing.route') IS NULL
         THEN json_extract(body,'$.routing.headers') END,
    json_extract(body,'$.retry') IS NOT NULL
        OR (CASE WHEN json_type(body,'$.discarded')='array' THEN json_array_length(body,'$.discarded') ELSE 0 END) > 0";

/// One request event, as [`Replay`] plays it.
struct Event {
    seq: i64,
    thread: String,
    kind: String,
    at: i64,
    /// A call's request time, stream start, and completion.
    requested_at: Option<String>,
    started_at: Option<String>,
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
    /// Winning attempt send time, first output item, first visible output,
    /// total attempts, compaction flag, and routing metadata on `call` events.
    attempt_requested_at: Option<String>,
    first_item_at: Option<String>,
    first_visible_at: Option<String>,
    attempts: u32,
    compaction: bool,
    model: Option<String>,
    effort: Option<String>,
    provider: Option<String>,
    provider_name: Option<String>,
    route: Option<RouteKind>,
    legacy_base_url: Option<String>,
    legacy_auth: Option<String>,
    has_gateway_header: bool,
    /// On a `retry` event, whether a retry/discard actually happened (rather
    /// than a retry-cleared marker).
    retry_active: bool,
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
        let headers_json = text(27);
        Ok(Some(Self {
            seq: row.get(0)?,
            thread,
            kind,
            at,
            requested_at: text(4),
            started_at: text(5),
            end: text(6),
            usage: [7, 8, 9, 10].map(|index| row.get::<_, i64>(index).unwrap_or(0).max(0) as u64),
            hosted: row.get::<_, i64>(14).unwrap_or(0).clamp(0, 1_000),
            compacting: row
                .get::<_, Option<bool>>(11)
                .ok()
                .flatten()
                .unwrap_or(false),
            status: text(12),
            interrupted: text(13),
            attempt_requested_at: text(15),
            first_item_at: text(16),
            first_visible_at: text(17),
            attempts: row
                .get::<_, i64>(18)
                .unwrap_or(1)
                .clamp(1, i64::from(u32::MAX)) as u32,
            compaction: row.get::<_, i64>(19).unwrap_or(0) != 0,
            model: text(20),
            effort: text(21).filter(|effort| !effort.is_empty()),
            provider: text(22).filter(|provider| !provider.is_empty()),
            provider_name: text(23).filter(|name| !name.is_empty()),
            route: text(24).as_deref().and_then(parse_route_kind),
            legacy_base_url: text(25),
            legacy_auth: text(26),
            has_gateway_header: headers_json.as_deref().is_some_and(has_gateway_header_json),
            retry_active: row.get::<_, i64>(28).unwrap_or(0) != 0,
        }))
    }

    fn sampling_start(&self) -> Option<&str> {
        self.requested_at.as_deref().or(self.started_at.as_deref())
    }
}

/// Plays owned threads' request events in seq order into their calls, the
/// requests that ended without one, and their web searches.
#[derive(Default)]
struct Replay {
    calls: Vec<Call>,
    searches: Vec<Search>,
    /// Interned model/effort/provider/legacy-routing strings referenced by
    /// `Call::latency`.
    strings: Strings,
    /// Thread to when its unanswered request started.
    pending: HashMap<String, i64>,
    /// Threads whose currently pending request saw a `retry` event before its
    /// `call` landed, mapped to the retry event timestamp (used to detect
    /// backoff-polluted legacy calls).
    retried: HashMap<String, i64>,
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
            "retry" => {
                if event.retry_active {
                    self.retried.insert(event.thread, at);
                }
                false
            }
            "call" => {
                self.pending.remove(thread);
                let legacy_retry = self.retried.remove(thread).is_some();
                let (Some(Ok(start)), Some(Ok(end))) = (
                    event.sampling_start().map(millis),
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
                let latency = self.extract_latency(&event, end, output, legacy_retry);
                self.calls.push(Call {
                    seq,
                    thread: event.thread,
                    start: start.min(end),
                    end,
                    tokens: Tokens::from_usage(input, cached, write, output),
                    latency,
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

    fn extract_latency(
        &mut self,
        event: &Event,
        end: i64,
        output_tokens: u64,
        legacy_retry: bool,
    ) -> Option<CallLatency> {
        if event.compaction {
            return None;
        }
        let model_str = event.model.as_deref().filter(|m| !m.is_empty())?;
        // A legacy row preceded by a retry event has no attemptRequestedAt, so
        // its requestedAt includes retry backoff sleep; exclude it from latency.
        let attempt_start = match event.attempt_requested_at.as_deref().map(millis) {
            Some(Ok(ts)) => ts,
            Some(Err(_)) => return None,
            None => {
                if legacy_retry {
                    return None;
                }
                match event.requested_at.as_deref().map(millis) {
                    Some(Ok(ts)) => ts,
                    _ => return None,
                }
            }
        };
        let total_delta = end - attempt_start;
        if total_delta < 0 {
            return None;
        }
        let total_ms = total_delta.min(i64::from(u32::MAX)) as u32;
        let first_item = event
            .first_item_at
            .as_deref()
            .and_then(|ts| millis(ts).ok());
        let ttft_ms = first_item.and_then(|ts| {
            let delta = ts - attempt_start;
            (delta >= 0 && ts <= end).then(|| delta.min(i64::from(u32::MAX)) as u32)
        });
        let missing_first_visible = event.first_visible_at.is_none();
        let first_visible_ms = event
            .first_visible_at
            .as_deref()
            .and_then(|ts| millis(ts).ok())
            .and_then(|ts| {
                let delta = ts - attempt_start;
                (delta >= 0 && ts <= end).then(|| delta.min(i64::from(u32::MAX)) as u32)
            });
        let decode_deci_tps = first_item.and_then(|ts| {
            let decode_ms = end - ts;
            if decode_ms < MIN_DECODE_MS || output_tokens < MIN_DECODE_OUTPUT_TOKENS {
                return None;
            }
            let deci =
                ((output_tokens as f64) * 1_000.0 * DECODE_TPS_SCALE / (decode_ms as f64)).round();
            if !deci.is_finite() || deci < 1.0 {
                return None;
            }
            Some((deci as u64).min(u64::from(u32::MAX)) as u32)
        });
        let model = self.strings.intern(model_str);
        let effort = event.effort.as_deref().and_then(|e| self.strings.intern(e));
        let provider = event
            .provider
            .as_deref()
            .and_then(|p| self.strings.intern(p));
        let provider_name = event
            .provider_name
            .as_deref()
            .and_then(|p| self.strings.intern(p));
        let legacy_base_url = event
            .legacy_base_url
            .as_deref()
            .and_then(|u| self.strings.intern(u));
        let legacy_auth = event
            .legacy_auth
            .as_deref()
            .and_then(|a| self.strings.intern(a));
        Some(CallLatency {
            model,
            effort,
            provider,
            provider_name,
            route: event.route,
            legacy_base_url,
            legacy_auth,
            has_gateway_header: event.has_gateway_header,
            ttft_ms,
            first_visible_ms,
            missing_first_visible,
            total_ms,
            decode_deci_tps,
            retried: event.attempts > 1 || legacy_retry,
        })
    }

    /// Whether something from `start` to `end` reaches into the window:
    /// it samples there, or ends there and counts there.
    fn reaches(&self, start: i64, end: i64) -> bool {
        self.window
            .is_none_or(|(from, to)| end >= from && start < to)
    }

    /// Reclaims interned strings no longer referenced by any retained call and
    /// remaps retained `CallLatency` ids into the compacted table.
    fn compact_strings(&mut self) {
        if self.strings.values.is_empty() {
            return;
        }
        let mut next = Strings::default();
        let mut remap = |slot: &mut Option<u32>| {
            if let Some(old) = *slot {
                *slot = self.strings.get(old).and_then(|value| next.intern(value));
            }
        };
        for call in &mut self.calls {
            if let Some(lat) = &mut call.latency {
                remap(&mut lat.model);
                remap(&mut lat.effort);
                remap(&mut lat.provider);
                remap(&mut lat.provider_name);
                remap(&mut lat.legacy_base_url);
                remap(&mut lat.legacy_auth);
            }
        }
        self.strings = next;
    }

    /// A request that ends without a call still sampled until it ended.
    fn close(&mut self, thread: &str, end: i64, seq: i64) {
        self.retried.remove(thread);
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
                latency: None,
            });
        }
    }
}

/// Checks via `events_kind_thread` whether an active `retry` event occurred on
/// `thread` after the newest request/turn boundary (`context`, `compacting`,
/// `call`, or turn-ending `status`) strictly before `call_seq`. Used during
/// cache refresh for retained legacy calls whose `requestedAt` predates the
/// 32-day cache retention cutoff (e.g., across long host-sleep gaps).
fn legacy_call_had_retry_before(
    conn: &Connection,
    thread: &str,
    call_seq: i64,
) -> rusqlite::Result<bool> {
    let mut prev_kind = conn.prepare_cached(
        "SELECT seq FROM events INDEXED BY events_kind_thread
         WHERE json_extract(body,'$.kind')=?1 AND thread_id=?2 AND seq<?3
         ORDER BY seq DESC LIMIT 1",
    )?;
    let mut boundary_seq = 0i64;
    for kind in ["context", "compacting", "call"] {
        if let Some(seq) = prev_kind
            .query_row(params![kind, thread, call_seq], |row| row.get::<_, i64>(0))
            .optional()?
        {
            boundary_seq = boundary_seq.max(seq);
        }
    }
    let mut prev_status = conn.prepare_cached(
        "SELECT seq FROM events INDEXED BY events_kind_thread
         WHERE json_extract(body,'$.kind')='status' AND thread_id=?1 AND seq<?2
           AND (json_extract(body,'$.interruptedAt') IS NOT NULL
                OR coalesce(json_extract(body,'$.status'),'') NOT IN ('running','waiting'))
         ORDER BY seq DESC LIMIT 1",
    )?;
    if let Some(seq) = prev_status
        .query_row(params![thread, call_seq], |row| row.get::<_, i64>(0))
        .optional()?
    {
        boundary_seq = boundary_seq.max(seq);
    }
    let mut retry_stmt = conn.prepare_cached(
        "SELECT 1 FROM events INDEXED BY events_kind_thread
         WHERE json_extract(body,'$.kind')='retry' AND thread_id=?1 AND seq>?2 AND seq<?3
           AND (json_extract(body,'$.retry') IS NOT NULL
                OR (CASE WHEN json_type(body,'$.discarded')='array'
                         THEN json_array_length(body,'$.discarded') ELSE 0 END) > 0)
         LIMIT 1",
    )?;
    Ok(retry_stmt
        .query_row(params![thread, boundary_seq, call_seq], |_| Ok(()))
        .optional()?
        .is_some())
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
        if let Some(Ok(start)) = event.sampling_start().map(millis) {
            cache.days.note(event.seq, start);
        }
        if event.at >= since {
            // Reconstruct retry state for any retained legacy call whose request
            // started before `since` (including multi-hour/multi-day host-sleep
            // gaps), so warm-cache, rebuilt-cache, and chunked history reads agree.
            if event.kind == "call"
                && event.attempt_requested_at.is_none()
                && !event.compaction
                && !cache.replay.retried.contains_key(&event.thread)
                && event
                    .requested_at
                    .as_deref()
                    .and_then(|ts| millis(ts).ok())
                    .is_some_and(|start| start < since)
                && legacy_call_had_retry_before(conn, &event.thread, event.seq)?
            {
                cache.replay.retried.insert(event.thread.clone(), event.at);
            }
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
    let before_calls = cache.replay.calls.len();
    cache.replay.calls.retain(|call| call.end >= since);
    if cache.replay.calls.len() < before_calls {
        cache.replay.compact_strings();
    }
    cache.replay.searches.retain(|search| search.at >= since);
    cache.replay.pending.retain(|_, start| *start >= since);
    cache.replay.retried.retain(|_, at| *at >= since);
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
         WHERE json_extract(body,'$.kind') IN ('context','compacting','status','webSearch','retry')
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

#[cfg(test)]
pub(crate) fn cached_strings(root: &Path) -> usize {
    CACHE
        .lock()
        .get(root)
        .map_or(0, |cache| cache.replay.strings.values.len())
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
    read_with(
        root,
        None,
        host,
        query,
        now,
        quota,
        &ProviderResolver::default(),
        None,
    )
}

/// [`read`] with a [`ProviderResolver`] for read-time provider/route lookup on
/// legacy calls recorded before explicit routing metadata.
pub fn read_with_providers(
    root: &Path,
    host: &str,
    query: &Query,
    now: DateTime<Utc>,
    quota: Quota,
    resolver: &ProviderResolver,
) -> Result<Series> {
    read_with(root, None, host, query, now, quota, resolver, None)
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
    resolver: &ProviderResolver,
) -> Result<Series> {
    read_with(root, lock, host, query, now, quota, resolver, None)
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
    read_with(
        root,
        None,
        host,
        query,
        now,
        quota,
        &ProviderResolver::default(),
        Some(chunk),
    )
}

/// [`read_history`] with a [`ProviderResolver`] for legacy provider/route checks.
#[cfg(test)]
pub fn read_history_with_providers(
    root: &Path,
    host: &str,
    query: &Query,
    now: DateTime<Utc>,
    quota: Quota,
    resolver: &ProviderResolver,
    chunk: i64,
) -> Result<Series> {
    read_with(root, None, host, query, now, quota, resolver, Some(chunk))
}

/// [`read`]; with `history`, from the store in chunks of that many
/// milliseconds whatever the window.
#[allow(clippy::too_many_arguments)]
fn read_with(
    root: &Path,
    lock: Option<crate::store::StoreLock>,
    host: &str,
    query: &Query,
    now: DateTime<Utc>,
    quota: Quota,
    resolver: &ProviderResolver,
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
        let token = history_token(cache, &threads, query.latency.then_some(resolver));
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
            if query.latency {
                let mut latency = LatencyTally::default();
                latency.add(
                    host,
                    0,
                    &buckets,
                    &cache.replay.calls,
                    &cache.replay.strings,
                    &threads,
                    resolver,
                );
                series.latency = Some(latency.finish());
            }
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
        &snapshot, host, query, &buckets, today, &threads, recent, now, quota, resolver,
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
    host: &str,
    query: &Query,
    buckets: &Buckets,
    today: Option<i64>,
    threads: &HashMap<String, ThreadInfo>,
    recent: Recent,
    now: i64,
    quota: Quota,
    resolver: &ProviderResolver,
) -> Result<Series> {
    let count = buckets.count();
    let mut groups = Groups::new();
    let mut peaks = Peaks {
        all: vec![0; count],
        top_level: vec![0; count],
        subagent: vec![0; count],
    };
    let mut searches = SearchTally::default();
    let mut latency = query.latency.then(LatencyTally::default);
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
        if let Some(tally) = &mut latency {
            tally.add(
                host,
                range.start,
                &chunk,
                &replay.calls,
                &replay.strings,
                threads,
                resolver,
            );
        }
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
        latency: latency.map(LatencyTally::finish),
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
    if let Some(mine) = &mut own.latency {
        for cell in &mut mine.summary {
            cell.host = me.host.clone();
        }
    }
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
        match (&mut own.latency, series.latency) {
            (Some(mine), Some(theirs)) => {
                if (theirs.summary_gamma - mine.summary_gamma).abs() < 1e-9
                    && (theirs.bucket_gamma - mine.bucket_gamma).abs() < 1e-9
                {
                    let base = mine.summary.len();
                    let theirs_len = theirs.summary.len();
                    for mut cell in theirs.summary {
                        cell.host = host.clone();
                        cell.ttft.normalize();
                        cell.first_visible.normalize();
                        cell.total.normalize();
                        cell.decode_tps.normalize();
                        mine.summary.push(cell);
                    }
                    for mut bucket in theirs.buckets {
                        if bucket.bucket < count && bucket.cell < theirs_len {
                            bucket.cell += base;
                            bucket.ttft.normalize();
                            bucket.first_visible.normalize();
                            bucket.total.normalize();
                            bucket.decode_tps.normalize();
                            mine.buckets.push(bucket);
                        }
                    }
                    mine.missing.extend(theirs.missing);
                    mine.legacy_missing_effort += theirs.legacy_missing_effort;
                    mine.legacy_missing_visible += theirs.legacy_missing_visible;
                } else {
                    mine.missing.push(name.clone());
                }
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
    if let Some(latency) = &mut own.latency {
        latency
            .buckets
            .sort_unstable_by_key(|entry| (entry.bucket, entry.cell));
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
