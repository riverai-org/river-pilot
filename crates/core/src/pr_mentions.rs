//! Pull requests owned by or recently mentioned in one thread.
//!
//! Read-only against the thread's transcript (`items`) and its attached PRs
//! (`prs`). Mentioned PRs are never attached or written to `prs`; preview
//! metadata lives in the separate per-host `pr_preview_cache` table so
//! `attach_pr` ownership semantics stay untouched.
//!
//! Prose PR extraction delegates directly to [`crate::pr_report::mentions`]
//! and [`Store::pr_context`] so the side panel matches chat link resolution,
//! thread-PR number matching, listed-repository state (`Option`), and
//! cross-message ambiguity rules identically.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    pr_report::{FRESHEST, Known, PrContext, mentions as report_mentions},
    store::Store,
};

/// Default maximum mentioned PRs returned when the caller omits `limit`.
pub const DEFAULT_LIMIT: usize = 15;
/// Default maximum mentioned PRs returned on persistent threads (CoS, Captains, monitors)
/// before the user explicitly expands older history.
pub const PERSISTENT_MENTIONED_LIMIT: usize = 8;
/// Default maximum terminal (MERGED/CLOSED) owned PRs returned on ordinary threads.
pub const DEFAULT_OWNED_TERMINAL_LIMIT: usize = 10;
/// Default maximum terminal (MERGED/CLOSED) owned PRs returned on persistent threads.
pub const PERSISTENT_OWNED_TERMINAL_LIMIT: usize = 5;
/// Safety ceiling on open owned PRs returned in one call.
const MAX_OWNED_OPEN: usize = 50;
/// Recency window for terminal (MERGED/CLOSED) PRs shown by default on persistent threads.
const PERSISTENT_RECENT_WINDOW: TimeDelta = TimeDelta::hours(48);
/// Minimum pull request number for an unowned, unqualified bare `#N` mention in the side panel.
/// Explicit references (`https://github.com/.../pull/N`, `owner/repo#N`, `repo#N`) and owned
/// PRs of any number always show; bare `#1..#99` tokens are overwhelmingly prose ordinals
/// (`P2 #8`, `Priority #1`, `see #5`).
const MIN_BARE_MENTION_PR_NUMBER: u64 = 100;
/// Window during which an expired `CLOSED` preview is automatically kept eligible for refresh
/// in case the PR was reopened; older closed PRs still re-check on explicit manual Refresh.
const CLOSED_REOPEN_WATCH_WINDOW: TimeDelta = TimeDelta::days(7);
/// Upper bound on mentioned or terminal owned PRs returned in one call.
pub const MAX_LIMIT: usize = 100;
/// Maximum recent transcript items scanned per call (newest first).
const MAX_ITEMS_SCANNED: i64 = 600;
/// Maximum characters read from prose item text in SQL.
const MAX_PROSE_CHARS: i64 = 65_536;
/// Maximum characters read from structured `peer.prStatus` metadata in SQL.
const MAX_PR_STATUS_CHARS: i64 = 4_096;
/// Maximum mention excerpts kept per PR for multi-mention cycling.
const MAX_MENTIONS_PER_PR: usize = 5;
/// Maximum characters in one contextual mention snippet.
const SNIPPET_CHARS: usize = 140;
/// Maximum cached preview entries kept in `pr_preview_cache`.
const MAX_CACHE_ROWS: i64 = 2_000;
/// Clock skew tolerance for future timestamps before treating a cached entry as stale.
const MAX_FUTURE_SKEW: TimeDelta = TimeDelta::minutes(5);

/// Freshness TTL for cached open PR previews.
pub const OPEN_CACHE_TTL: TimeDelta = TimeDelta::seconds(60);
/// Freshness TTL for closed (unmerged) PR previews (closed PRs can be reopened).
pub const CLOSED_CACHE_TTL: TimeDelta = TimeDelta::minutes(10);
/// Freshness TTL for merged PR previews (immutable terminal state).
pub const MERGED_CACHE_TTL: TimeDelta = TimeDelta::hours(24);
/// Freshness TTL for negative (`not_pr`) lookups so numbers mentioned before a PR opens recover quickly.
pub const NOT_PR_CACHE_TTL: TimeDelta = TimeDelta::minutes(30);

/// One entry in `pr_preview_cache`.
#[derive(Clone, Debug)]
pub struct CachedPreview {
    pub kind: String,
    pub body: Value,
    pub checked_at: String,
}

impl CachedPreview {
    /// Freshness TTL for this entry's kind/state.
    pub fn ttl(&self) -> TimeDelta {
        if self.kind == "not_pr" {
            return NOT_PR_CACHE_TTL;
        }
        state_ttl(self.body["state"].as_str())
    }

    /// Whether this entry is still fresh at `now` and needs no GitHub re-read.
    pub fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        timestamp_is_fresh(&self.checked_at, self.ttl(), now)
    }
}

fn state_ttl(state: Option<&str>) -> TimeDelta {
    match state {
        Some("MERGED") => MERGED_CACHE_TTL,
        Some("CLOSED") => CLOSED_CACHE_TTL,
        _ => OPEN_CACHE_TTL,
    }
}

fn parse_utc(iso: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(iso)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn timestamp_is_fresh(checked_at: &str, ttl: TimeDelta, now: DateTime<Utc>) -> bool {
    let Some(checked) = parse_utc(checked_at) else {
        return false;
    };
    let age = now.signed_duration_since(checked);
    // Reject implausibly far-future timestamps (e.g. skewed peer clocks) as stale.
    age >= -MAX_FUTURE_SKEW && age <= ttl
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionRef {
    pub item_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub kind: String,
    pub snippet: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPrEntry {
    pub url: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub owned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_mentioned_at: Option<String>,
    pub mention_count: usize,
    pub mentions: Vec<MentionRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_at: Option<String>,
    pub needs_refresh: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPrsReply {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_url: Option<String>,
    pub owned: Vec<ThreadPrEntry>,
    pub total_owned: usize,
    pub has_more_owned: bool,
    pub mentioned: Vec<ThreadPrEntry>,
    pub total_mentioned: usize,
    pub has_more: bool,
    pub is_persistent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedPr {
    pub url: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
    /// Byte span in the source text used to anchor contextual snippets (guaranteed char boundaries).
    pub start: usize,
    pub end: usize,
    /// `true` when matched only via a bare `#N` token (no URL, `owner/repo#N`, or `repo#N`).
    pub bare_ref: bool,
}

/// Matches JS `Number.MAX_SAFE_INTEGER` so oversized digits match chat link filtering.
const MAX_SAFE_PR_NUMBER: u64 = 9_007_199_254_740_991;

fn parse_pr_number(raw: &str) -> Option<u64> {
    let n = raw.parse::<u64>().ok()?;
    (n > 0 && n <= MAX_SAFE_PR_NUMBER).then_some(n)
}

/// Markdown byte spans used to anchor extracted PR references strictly outside code, HTML,
/// math, images, and headings.
struct MarkdownSpans {
    /// Contiguous prose text ranges (`Event::Text` outside hidden containers and headings).
    text_ranges: Vec<Range<usize>>,
    /// GitHub Markdown link ranges (`Tag::Link` with `https://github.com/` destination).
    link_ranges: Vec<Range<usize>>,
    /// Resolved lowercase `https://github.com/...` destinations from inline and reference links.
    link_destinations: Vec<String>,
    /// Excluded code/HTML/image/math spans (never used for reference-definition fallback).
    excluded_ranges: Vec<Range<usize>>,
}

fn push_merged_range(ranges: &mut Vec<Range<usize>>, range: Range<usize>) {
    if range.is_empty() {
        return;
    }
    if let Some(last) = ranges.last_mut()
        && range.start <= last.end
    {
        last.end = last.end.max(range.end);
        return;
    }
    ranges.push(range);
}

fn markdown_spans(text: &str) -> MarkdownSpans {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH;
    let mut text_ranges = Vec::new();
    let mut link_ranges = Vec::new();
    let mut link_destinations = Vec::new();
    let mut excluded_ranges = Vec::new();
    let mut hidden = 0usize;
    let mut heading_depth = 0usize;

    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        match event {
            Event::Start(
                Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Image { .. } | Tag::MetadataBlock(_),
            ) => {
                push_merged_range(&mut excluded_ranges, range);
                hidden += 1;
            }
            Event::End(
                TagEnd::CodeBlock | TagEnd::HtmlBlock | TagEnd::Image | TagEnd::MetadataBlock(_),
            ) => {
                hidden = hidden.saturating_sub(1);
            }
            Event::Code(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_) => {
                push_merged_range(&mut excluded_ranges, range);
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                if hidden == 0 && dest_url.starts_with("https://github.com/") {
                    push_merged_range(&mut link_ranges, range);
                    link_destinations.push(dest_url.to_ascii_lowercase());
                }
                hidden += 1;
            }
            Event::End(TagEnd::Link) => hidden = hidden.saturating_sub(1),
            Event::Start(Tag::Heading { .. }) => heading_depth += 1,
            Event::End(TagEnd::Heading(_)) => heading_depth = heading_depth.saturating_sub(1),
            Event::Text(_) if hidden == 0 && heading_depth == 0 => {
                push_merged_range(&mut text_ranges, range);
            }
            _ => {}
        }
    }

    MarkdownSpans {
        text_ranges,
        link_ranges,
        link_destinations,
        excluded_ranges,
    }
}

/// Returns `true` when the bytes immediately after a matched PR number end a complete,
/// non-obfuscated reference (rejecting digits, letters, and encoded tails like
/// `2&#48;1`, `2%301`, `2\01`, `2<!--x-->01`). Full PR URLs (`is_url == true`) also reject
/// directly attached ellipsis truncations (`pull/30…` / `pull/30...`), while prose `#N`
/// references keep normal trailing punctuation such as `Waiting on #30936…`.
fn valid_pr_number_boundary(text: &str, end: usize, is_url: bool) -> bool {
    let Some(tail) = text.get(end..) else {
        return false;
    };
    let Some(first) = tail.chars().next() else {
        return true;
    };
    if first.is_ascii_alphanumeric() || matches!(first, '&' | '%' | '\\' | '<') {
        return false;
    }
    if is_url && (first == '\u{2026}' || tail.starts_with("...")) {
        return false;
    }
    true
}

/// Returns `true` when the character immediately before `start` cannot fuse `needle` into a
/// larger identifier, repository path, or HTML character reference (rejecting `barrepo#N`,
/// `xowner/repo#N`, and `&#8;`).
fn valid_anchor_left_boundary(text: &str, start: usize, needle: &str) -> bool {
    if start == 0 {
        return true;
    }
    let Some(prev) = text
        .get(..start)
        .and_then(|prefix| prefix.chars().next_back())
    else {
        return false;
    };
    if needle.starts_with('#') {
        return !(prev.is_ascii_alphanumeric() || matches!(prev, '_' | '-' | '.' | '/' | '&'));
    }
    !(prev.is_ascii_alphanumeric() || matches!(prev, '_' | '-' | '.' | '/'))
}

fn find_in_ranges(
    text: &str,
    lower: &str,
    ranges: &[Range<usize>],
    candidates: &[String],
) -> Option<(usize, usize)> {
    for needle in candidates {
        for range in ranges {
            let Some(slice) = lower.get(range.clone()) else {
                continue;
            };
            let mut from = 0;
            while let Some(rest) = slice.get(from..) {
                let Some(pos) = rest.find(needle) else {
                    break;
                };
                let start = range.start + from + pos;
                let end = start + needle.len();
                if text.is_char_boundary(start)
                    && text.is_char_boundary(end)
                    && valid_anchor_left_boundary(text, start, needle)
                    && valid_pr_number_boundary(text, end, needle.starts_with("https://"))
                {
                    return Some((start, end));
                }
                from = next_char_boundary(slice, from + pos);
            }
        }
    }
    None
}

fn range_overlaps_excluded(excluded: &[Range<usize>], start: usize, end: usize) -> bool {
    excluded.iter().any(|r| start < r.end && end > r.start)
}

/// Locates a safe char-boundary byte span strictly inside Markdown prose (never inside inline
/// code, fenced/indented code blocks, HTML, math, or headings) for anchoring `build_snippet`
/// around a PR resolved by [`crate::pr_report::mentions`].
///
/// Short `repo#N` anchors are enabled whenever `allow_short` is true (either `owner/repo` is
/// known to the thread's workspace, attached PRs, or listed repos, OR the same message
/// established `owner/repo` via an explicit URL or `owner/repo#N`). Unqualified bare `#N`
/// anchors are enabled only when `allow_bare` is true (`owner/repo` is known to the thread),
/// so a rejected explicit foreign URL like `https://github.com/org/repo/pull/2%301` can never
/// falsely anchor on an unrelated bare `#2` elsewhere in the message.
///
/// Returns `(start, end, is_bare)` where `is_bare` is `true` only when the match came solely
/// from an unqualified `#N` token rather than an explicit URL, `owner/repo#N`, or `repo#N`.
/// Returns `None` when every matching occurrence in `text` carries an encoded/obfuscated
/// numeric tail (e.g. `pull/2&#48;1`, `pull/2%301`).
#[allow(clippy::too_many_arguments)]
fn find_prose_anchor(
    text: &str,
    lower: &str,
    spans: &MarkdownSpans,
    owner: &str,
    repo: &str,
    number: u64,
    allow_short: bool,
    allow_bare: bool,
) -> Option<(usize, usize, bool)> {
    let owner_l = owner.to_ascii_lowercase();
    let repo_l = repo.to_ascii_lowercase();
    let url_needle = format!("https://github.com/{owner_l}/{repo_l}/pull/{number}");
    let mut explicit_candidates = vec![
        url_needle.clone(),
        format!("{owner_l}/{repo_l}#{number}"),
        format!("{owner_l}/{repo_l} #{number}"),
    ];
    if allow_short {
        explicit_candidates.push(format!("{repo_l}#{number}"));
        explicit_candidates.push(format!("{repo_l} #{number}"));
    }
    if let Some((start, end)) =
        find_in_ranges(text, lower, &spans.text_ranges, &explicit_candidates)
    {
        return Some((start, end, false));
    }
    if let Some((start, end)) = find_in_ranges(
        text,
        lower,
        &spans.link_ranges,
        std::slice::from_ref(&url_needle),
    ) {
        return Some((start, end, false));
    }
    // Reference link definitions (`[id]: https://github.com/owner/repo/pull/N`) live outside
    // `Event::Text` and `Tag::Link`; locate them only outside excluded code/HTML/math spans.
    let mut from = 0;
    while let Some(rest) = lower.get(from..) {
        let Some(pos) = rest.find(&url_needle) else {
            break;
        };
        let start = from + pos;
        let end = start + url_needle.len();
        if text.is_char_boundary(start)
            && text.is_char_boundary(end)
            && !range_overlaps_excluded(&spans.excluded_ranges, start, end)
            && valid_anchor_left_boundary(text, start, &url_needle)
            && valid_pr_number_boundary(text, end, true)
        {
            return Some((start, end, false));
        }
        from = next_char_boundary(lower, start);
    }
    if allow_bare
        && let Some((start, end)) =
            find_in_ranges(text, lower, &spans.text_ranges, &[format!("#{number}")])
    {
        return Some((start, end, true));
    }
    None
}

fn repo_known_for_short_anchor(owner: &str, repo: &str, known: &Known) -> bool {
    let target = format!("{owner}/{repo}").to_ascii_lowercase();
    if known
        .workspace
        .as_deref()
        .and_then(normalize_repo_path)
        .is_some_and(|p| p.eq_ignore_ascii_case(&target))
    {
        return true;
    }
    if let PrContext::Known(urls) = &known.prs
        && urls.iter().any(|u| {
            crate::pr::parse_url(u).is_ok_and(|p| {
                p.owner.eq_ignore_ascii_case(owner) && p.name.eq_ignore_ascii_case(repo)
            })
        })
    {
        return true;
    }
    known.listed.as_ref().is_some_and(|list| {
        list.iter()
            .filter_map(|entry| normalize_repo_path(entry))
            .any(|p| p.eq_ignore_ascii_case(&target))
    })
}

/// Extracts pull request mentions from conversational prose (`assistant`, `user`, `peer`)
/// using [`crate::pr_report::mentions`] (CommonMark-aware, skipping inline code, fenced/indented
/// code blocks, HTML, math, images, link labels, and headings) and validates each match against
/// real prose boundaries so encoded tails never fabricate PRs.
pub fn extract_prose_prs(text: &str, known: &Known) -> Vec<ExtractedPr> {
    if !text.contains("github.com/") && !text.contains('#') {
        return Vec::new();
    }
    let mentions = report_mentions(text, known);
    if mentions.is_empty() {
        return Vec::new();
    }
    let lower = text.to_ascii_lowercase();
    let spans = markdown_spans(text);
    // Repositories established explicitly anywhere outside excluded code/HTML/math spans
    // (prose, headings, inline links, and used/unused Markdown reference definitions) allow
    // subsequent short references like `hardware#1175` to anchor cleanly in prose, matching
    // `pr_report::mentions` while keeping snippet anchors strictly outside headings and code.
    let message_established_repo = |owner: &str, repo: &str| -> bool {
        let slug = format!("{owner}/{repo}").to_ascii_lowercase();
        let url_prefix = format!("https://github.com/{slug}");
        let qualified_hash = format!("{slug}#");
        let qualified_spaced = format!("{slug} #");
        let has_unexcluded = |needle: &str, url_boundary: bool| {
            let mut from = 0;
            while let Some(rest) = lower.get(from..) {
                let Some(pos) = rest.find(needle) else {
                    break;
                };
                let start = from + pos;
                let end = start + needle.len();
                let left_ok = valid_anchor_left_boundary(text, start, needle);
                let right_ok = if url_boundary {
                    text.get(end..)
                        .and_then(|t| t.chars().next())
                        .is_none_or(|c| {
                            !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                        })
                } else {
                    true
                };
                if text.is_char_boundary(start)
                    && text.is_char_boundary(end)
                    && !range_overlaps_excluded(&spans.excluded_ranges, start, end)
                    && left_ok
                    && right_ok
                {
                    return true;
                }
                from = next_char_boundary(&lower, start);
            }
            false
        };
        let has_link_dest = spans.link_destinations.iter().any(|dest| {
            dest.strip_prefix(&url_prefix).is_some_and(|rest| {
                rest.chars()
                    .next()
                    .is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            })
        });
        has_link_dest
            || has_unexcluded(&url_prefix, true)
            || has_unexcluded(&qualified_hash, false)
            || has_unexcluded(&qualified_spaced, false)
    };
    let mut out = Vec::new();
    for url in mentions {
        let Ok(parsed) = crate::pr::parse_url(&url) else {
            continue;
        };
        let known_repo = repo_known_for_short_anchor(&parsed.owner, &parsed.name, known);
        let allow_short = known_repo || message_established_repo(&parsed.owner, &parsed.name);
        let Some((start, end, bare_ref)) = find_prose_anchor(
            text,
            &lower,
            &spans,
            &parsed.owner,
            &parsed.name,
            parsed.number,
            allow_short,
            known_repo,
        ) else {
            continue;
        };
        out.push(ExtractedPr {
            url,
            owner: parsed.owner,
            repo: parsed.name,
            number: parsed.number,
            start,
            end,
            bare_ref,
        });
    }
    out
}

/// One verified pull request reference extracted from structured `peer.prStatus` metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerStatusPr {
    pub url: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub is_open: bool,
    pub is_closed: bool,
}

/// Extracts verified pull request references from River Pilot's structured `peer.prStatus`
/// metadata (`PR owner/repo#N · <status>`). Skips `status unavailable:` lines so unverified
/// or failed lookups at the sender never surface as mentions.
pub fn extract_peer_pr_status(pr_status: &str) -> Vec<PeerStatusPr> {
    if !pr_status.contains("PR ") || !pr_status.contains('#') {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in pr_status.lines() {
        let Some(rest) = line.trim().strip_prefix("PR ") else {
            continue;
        };
        let Some((target, detail)) = rest.split_once(" · ") else {
            continue;
        };
        let detail = detail.trim_start();
        if detail.starts_with("status unavailable:") {
            continue;
        }
        let is_merged = detail.starts_with("MERGED");
        let is_closed = detail.starts_with("CLOSED");
        let is_open = !is_merged && !is_closed;
        let Some((repo_path, num_str)) = target.rsplit_once('#') else {
            continue;
        };
        let Some(number) = parse_pr_number(num_str.trim()) else {
            continue;
        };
        let Some(norm_repo) = normalize_repo_path(repo_path) else {
            continue;
        };
        let Some((owner, repo)) = norm_repo.split_once('/') else {
            continue;
        };
        let owner_ok = owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !owner.starts_with('-')
            && !owner.ends_with('-');
        let repo_ok = repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !owner_ok || !repo_ok {
            continue;
        }
        let url = format!("https://github.com/{owner}/{repo}/pull/{number}");
        if seen.insert(url.to_ascii_lowercase()) {
            out.push(PeerStatusPr {
                url,
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number,
                is_open,
                is_closed,
            });
        }
    }
    out
}

fn next_char_boundary(s: &str, byte_idx: usize) -> usize {
    if byte_idx >= s.len() {
        return s.len();
    }
    let mut next = byte_idx + 1;
    while next < s.len() && !s.is_char_boundary(next) {
        next += 1;
    }
    next
}

/// Builds a concise single-line snippet around `[start..end]` in `text`.
/// Guaranteed panic-free for arbitrarily long matches and multi-byte UTF-8 text.
pub fn build_snippet(text: &str, start: usize, end: usize) -> String {
    if text.is_empty() {
        return String::new();
    }
    let start = floor_char_boundary(text, start.min(text.len()));
    let end = ceil_char_boundary(text, end.min(text.len())).max(start);
    let half_window = SNIPPET_CHARS / 2;

    // Anchor on the match midpoint when short, or on `start` when the match exceeds the window.
    let anchor = if end.saturating_sub(start) <= SNIPPET_CHARS {
        start + (end - start) / 2
    } else {
        start
    };

    let mut win_start = floor_char_boundary(text, anchor.saturating_sub(half_window)).min(start);
    let mut win_end =
        ceil_char_boundary(text, win_start.saturating_add(SNIPPET_CHARS)).min(text.len());
    let clamped_end = end.min(win_end).max(start);

    // Snap window boundaries to whitespace when trimming mid-text, only when strictly ordered.
    if win_start > 0
        && win_start < start
        && let Some(prefix) = text.get(win_start..start)
        && let Some(space) = prefix.find(char::is_whitespace)
    {
        let candidate = win_start + space + 1;
        if candidate <= start && text.is_char_boundary(candidate) {
            win_start = candidate;
        }
    }
    if win_end < text.len()
        && clamped_end < win_end
        && let Some(suffix) = text.get(clamped_end..win_end)
        && let Some(space) = suffix.rfind(char::is_whitespace)
    {
        let candidate = clamped_end + space;
        if candidate >= clamped_end && text.is_char_boundary(candidate) {
            win_end = candidate;
        }
    }

    let raw = text.get(win_start..win_end).unwrap_or_default();
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    if win_start > 0 {
        out.push('…');
    }
    out.push_str(&collapsed);
    if win_end < text.len() {
        out.push('…');
    }
    if out.chars().count() > SNIPPET_CHARS + 2 {
        let clipped: String = out.chars().take(SNIPPET_CHARS).collect();
        return format!("{clipped}…");
    }
    out
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index < s.len() && !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Normalizes a GitHub repository URL or `owner/name` string to `owner/name` for [`Known::listed`].
fn normalize_repo_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let path = if trimmed
        .get(..19)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://github.com/"))
    {
        &trimmed[19..]
    } else {
        trimmed
    };
    let (owner, name) = path.split_once('/')?;
    if owner.is_empty() || name.is_empty() || name.contains('/') || matches!(name, "." | "..") {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

/// Extracts lower-case GitHub owner logins from a workspace repo URL and attached PR URLs.
fn owners_of(workspace: Option<&str>, prs: &[String]) -> BTreeSet<String> {
    workspace
        .into_iter()
        .chain(prs.iter().map(String::as_str))
        .filter_map(|url| {
            let trimmed = url.trim().trim_end_matches('/');
            let rest = if trimmed
                .get(..19)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://github.com/"))
            {
                &trimmed[19..]
            } else {
                return None;
            };
            let owner = rest.split('/').next()?;
            (!owner.is_empty()).then(|| owner.to_ascii_lowercase())
        })
        .collect()
}

/// Canonicalizes a GitHub PR URL to lowercase `https://github.com/<owner>/<repo>/pull/<n>`.
pub(crate) fn canonical_pr_url(url: &str) -> Option<String> {
    crate::pr::parse_url(url).ok().map(|parsed| {
        format!(
            "https://github.com/{}/{}/pull/{}",
            parsed.owner, parsed.name, parsed.number
        )
        .to_ascii_lowercase()
    })
}

/// Returns `true` when `url` matches any raw or canonical key in `keys`.
pub(crate) fn pr_url_is_withheld_in_keys(url: &str, keys: &HashSet<String>) -> bool {
    if keys.is_empty() {
        return false;
    }
    if keys.contains(&url.to_ascii_lowercase()) {
        return true;
    }
    canonical_pr_url(url).is_some_and(|c| keys.contains(&c))
}

/// Raw Markdown-independent scanner extracting every explicit GitHub PR reference from `text`
/// (including inside inline code, fenced code blocks, link labels, HTML, headings, and
/// `pulldown_cmark`-decoded Markdown link destinations such as HTML-entity-encoded PR numbers):
/// - `github.com/<owner>/<repo>/pull/<number>` (with or without `https://`)
/// - `api.github.com/repos/<owner>/<repo>/pulls/<number>`
/// - `<owner>/<repo>#<number>` and spaced `<owner>/<repo> #<number>`
///
/// Uses exact numeric boundaries so `/pull/10` never collides with `/pull/101`.
pub(crate) fn extract_pr_urls_for_privacy_scan(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    scan_pr_urls_raw(text, &mut out);
    // Also scan obfuscation-decoded raw text (HTML decimal/hex entities like `&#48;` / `&#x30;`,
    // ASCII percent-encoding `%30` / `%2f`, backslash escapes, HTML comments `<!--...-->`, and
    // zero-width chars, up to 2 passes for double-encoding like `%2530`), plus `pulldown_cmark`
    // decoded Markdown link destinations so bare and linked encoded URLs are handled uniformly.
    if text.contains('&')
        || text.contains('%')
        || text.contains('\\')
        || text.contains("<!--")
        || text.chars().any(is_ignorable_format_char)
    {
        let pass1 = decode_for_privacy_scan_once(text);
        scan_pr_urls_raw(&pass1, &mut out);
        if pass1.contains('&') || pass1.contains('%') || pass1.contains('\\') {
            let pass2 = decode_for_privacy_scan_once(&pass1);
            if pass2 != pass1 {
                scan_pr_urls_raw(&pass2, &mut out);
            }
        }
    }
    if text.contains('&') || text.contains('\\') || text.contains("](") || text.contains("]:") {
        for event in pulldown_cmark::Parser::new(text) {
            if let pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { dest_url, .. }) = event
            {
                let dest = dest_url.as_ref();
                scan_pr_urls_raw(dest, &mut out);
                if dest.contains('&') || dest.contains('%') || dest.contains('\\') {
                    let decoded = decode_for_privacy_scan_once(dest);
                    scan_pr_urls_raw(&decoded, &mut out);
                }
            }
        }
    }
    out
}

fn is_ignorable_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{00ad}'
    )
}

fn decode_for_privacy_scan_once(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        // Strip HTML comments (`<!--...-->`).
        if text[i..].starts_with("<!--")
            && let Some(end_rel) = text[i + 4..].find("-->")
        {
            i += 4 + end_rel + 3;
            continue;
        }
        // Decode ASCII percent-encoding (`%HH`).
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            let val = ((hi << 4) | lo) as u8;
            if val.is_ascii() && !val.is_ascii_control() {
                out.push(val as char);
                i += 3;
                continue;
            }
        }
        // Decode ASCII HTML numeric character references (`&#48;` / `&#x30;`).
        if bytes[i] == b'&'
            && i + 3 < bytes.len()
            && bytes[i + 1] == b'#'
            && let Some((ch, consumed)) = parse_ascii_html_entity(&text[i..])
        {
            out.push(ch);
            i += consumed;
            continue;
        }
        // Unescape ASCII punctuation/alphanumeric backslash escapes (`\/`, `\0`, `\#`).
        if bytes[i] == b'\\'
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii()
            && !bytes[i + 1].is_ascii_control()
        {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        if !is_ignorable_format_char(ch) {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out
}

fn parse_ascii_html_entity(s: &str) -> Option<(char, usize)> {
    let rest = s.strip_prefix("&#")?;
    let (radix, digits_str, prefix_len) =
        if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
            (16u32, hex, 3usize)
        } else {
            (10u32, rest, 2usize)
        };
    // Accept arbitrary leading zeros (e.g. `&#0000048;` or `&#x00000030;`) without truncating
    // significant digits.
    let digit_len = digits_str
        .bytes()
        .take_while(|b| (*b as char).is_digit(radix))
        .count();
    if digit_len == 0 {
        return None;
    }
    let trimmed = digits_str[..digit_len].trim_start_matches('0');
    if trimmed.is_empty() || trimmed.len() > 6 {
        return None;
    }
    let val = u32::from_str_radix(trimmed, radix).ok()?;
    if !(0x20..=0x7e).contains(&val) {
        return None;
    }
    let after = prefix_len + digit_len;
    let consumed = if s.as_bytes().get(after) == Some(&b';') {
        after + 1
    } else {
        after
    };
    Some((val as u8 as char, consumed))
}

/// Returns `true` if `source` contains any unresolved encoded or obfuscated GitHub PR candidate
/// (e.g. `github.com/.../pull/...` or `api.github.com/repos/.../pulls/...` accompanied by HTML
/// entities, percent-encoding, HTML comments, or backslash escapes). Used to fail closed by
/// omitting snippets when withheld threads/PRs exist.
fn has_obfuscated_pr_candidate(source: &str) -> bool {
    let lower = source.to_ascii_lowercase();
    let has_pr_shape = lower.contains("github.com/") || lower.contains("api.github.com/repos/");
    if !has_pr_shape {
        return false;
    }
    if source.contains("&#") || source.contains("<!--") {
        return true;
    }
    // Check for percent-encoded bytes (`%HH`) or named HTML entities (`&...;`) glued to a PR URL.
    let bytes = source.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && (bytes[i + 1] as char).is_ascii_hexdigit()
            && (bytes[i + 2] as char).is_ascii_hexdigit()
        {
            return true;
        }
        if bytes[i] == b'&' && i + 2 < bytes.len() && bytes[i + 1].is_ascii_alphabetic() {
            let tail = &source[i + 1..];
            let name_len = tail
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric())
                .count();
            if name_len >= 2 && tail.as_bytes().get(name_len) == Some(&b';') {
                return true;
            }
        }
    }
    false
}

fn scan_pr_urls_raw(text: &str, out: &mut Vec<String>) {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();

    // 1. Scan `github.com/<owner>/<repo>/pull/<number>` (with or without scheme).
    let needle = "github.com/";
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(needle) {
        let start = offset + pos + needle.len();
        let rest = &text[start..];
        let mut parts = rest.splitn(4, '/');
        if let (Some(owner), Some(repo), Some(seg), Some(tail)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
            && seg.eq_ignore_ascii_case("pull")
            && !owner.is_empty()
            && !repo.is_empty()
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            let digits_len = tail.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 {
                let num = &tail[..digits_len];
                out.push(format!("https://github.com/{owner}/{repo}/pull/{num}"));
            }
        }
        offset = start;
    }

    // 1b. Scan REST API URLs `api.github.com/repos/<owner>/<repo>/pulls/<number>`.
    let api_needle = "api.github.com/repos/";
    let mut api_offset = 0;
    while let Some(pos) = lower[api_offset..].find(api_needle) {
        let start = api_offset + pos + api_needle.len();
        let rest = &text[start..];
        let mut parts = rest.splitn(4, '/');
        if let (Some(owner), Some(repo), Some(seg), Some(tail)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
            && seg.eq_ignore_ascii_case("pulls")
            && !owner.is_empty()
            && !repo.is_empty()
            && owner
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            let digits_len = tail.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 {
                let num = &tail[..digits_len];
                out.push(format!("https://github.com/{owner}/{repo}/pull/{num}"));
            }
        }
        api_offset = start;
    }

    // 2. Scan raw `<owner>/<repo>#<number>` and `<owner>/<repo> #<number>` independent of Markdown.
    let is_owner = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    let is_repo = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
    for (hash_idx, &b) in bytes.iter().enumerate() {
        if b != b'#' {
            continue;
        }
        let digit_start = hash_idx + 1;
        let mut digit_end = digit_start;
        while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
            digit_end += 1;
        }
        if digit_end == digit_start {
            continue;
        }
        // Skip optional single whitespace immediately before `#`.
        let mut repo_end = hash_idx;
        if repo_end > 0 && bytes[repo_end - 1].is_ascii_whitespace() {
            repo_end -= 1;
        }
        let mut repo_start = repo_end;
        while repo_start > 0 && is_repo(bytes[repo_start - 1]) {
            repo_start -= 1;
        }
        if repo_start == repo_end || repo_start == 0 || bytes[repo_start - 1] != b'/' {
            continue;
        }
        let owner_end = repo_start - 1;
        let mut owner_start = owner_end;
        while owner_start > 0 && is_owner(bytes[owner_start - 1]) {
            owner_start -= 1;
        }
        if owner_start == owner_end {
            continue;
        }
        // Reject when immediately preceded by another identifier or `/` (e.g. URL path).
        if owner_start > 0 && (is_repo(bytes[owner_start - 1]) || bytes[owner_start - 1] == b'/') {
            continue;
        }
        let owner = &text[owner_start..owner_end];
        let repo = &text[repo_start..repo_end];
        let num = &text[digit_start..digit_end];
        out.push(format!("https://github.com/{owner}/{repo}/pull/{num}"));
    }
}

impl Store {
    /// Reads one cached preview from `pr_preview_cache` (separate from `prs`).
    pub fn read_pr_preview_cache(&self, url: &str) -> Result<Option<CachedPreview>> {
        let key = url.to_ascii_lowercase();
        let row: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT kind, body, checked_at FROM pr_preview_cache WHERE url=?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(kind, body, checked_at)| {
            let body = serde_json::from_str(&body).ok()?;
            Some(CachedPreview {
                kind,
                body,
                checked_at,
            })
        }))
    }

    /// Writes one entry into `pr_preview_cache`, skipping redundant fsyncs when unchanged
    /// and pruning only once the cache exceeds `MAX_CACHE_ROWS`.
    /// Never modifies the `prs` ownership table.
    pub fn write_pr_preview_cache(
        &mut self,
        url: &str,
        kind: &str,
        body: &Value,
        checked_at: &str,
    ) -> Result<()> {
        let key = url.to_ascii_lowercase();
        let encoded = serde_json::to_string(body)?;

        // Skip redundant write/fsync if the existing entry matches and is still well within TTL.
        if let Some(existing) = self.read_pr_preview_cache(&key)?
            && existing.kind == kind
            && serde_json::to_string(&existing.body).ok().as_deref() == Some(encoded.as_str())
            && let (Some(prev_at), Some(new_at)) =
                (parse_utc(&existing.checked_at), parse_utc(checked_at))
            && new_at.signed_duration_since(prev_at) < existing.ttl() / 2
        {
            return Ok(());
        }

        let tx = self.conn.write_transaction()?;
        tx.execute(
            "INSERT INTO pr_preview_cache(url, kind, body, checked_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET kind=excluded.kind, body=excluded.body, checked_at=excluded.checked_at",
            params![key, kind, encoded, checked_at],
        )?;
        let count: i64 = tx.query_row("SELECT count(*) FROM pr_preview_cache", [], |r| r.get(0))?;
        if count > MAX_CACHE_ROWS {
            tx.execute(
                "DELETE FROM pr_preview_cache WHERE url IN (
                    SELECT url FROM pr_preview_cache ORDER BY checked_at ASC LIMIT ?1
                )",
                [count - MAX_CACHE_ROWS],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Best-available cached PR record for `url` without hitting the network:
    /// checks `pr_preview_cache` (when `allow_preview_cache` is true) and read-only cross-thread
    /// rows in `prs` (via the `prs_lower_id` index, never attaching). When `ignore_not_pr` is
    /// true (explicit manual Refresh), fresh negative `not_pr` entries are treated as cache
    /// misses so repos that became readable after credential or SSO updates can be re-checked
    /// against GitHub.
    fn best_cached_preview(
        &self,
        url: &str,
        now: DateTime<Utc>,
        ignore_not_pr: bool,
        allow_preview_cache: bool,
    ) -> Result<CacheLookup> {
        let preview = if allow_preview_cache {
            self.read_pr_preview_cache(url)?
        } else {
            None
        };
        if !ignore_not_pr
            && let Some(ref entry) = preview
            && entry.kind == "not_pr"
            && entry.is_fresh(now)
        {
            return Ok(CacheLookup::NotPr);
        }

        // Also check if any thread on this daemon already polled this PR in `prs` (read-only).
        let stored_pr: Option<Value> = self
            .conn
            .query_row(FRESHEST, [url], |r| r.get::<_, String>(0))
            .optional()?
            .and_then(|s| serde_json::from_str(&s).ok())
            .map(crate::pr::lean);

        let preview_pr = preview.filter(|e| e.kind == "pr");
        let chosen: Option<(Value, String, bool)> = match (preview_pr, stored_pr) {
            (Some(p), Some(s)) => {
                let s_at = s["lastCheckedAt"].as_str().unwrap_or_default().to_owned();
                let prefer_stored = match (parse_utc(&s_at), parse_utc(&p.checked_at)) {
                    (Some(sa), Some(pa)) => sa > pa,
                    (Some(_), None) => true,
                    _ => false,
                };
                if prefer_stored {
                    let fresh = is_pr_record_fresh(&s, &s_at, now);
                    Some((s, s_at, !fresh))
                } else {
                    let fresh = p.is_fresh(now);
                    Some((p.body, p.checked_at, !fresh))
                }
            }
            (Some(p), None) => {
                let fresh = p.is_fresh(now);
                Some((p.body, p.checked_at, !fresh))
            }
            (None, Some(s)) => {
                let s_at = s["lastCheckedAt"].as_str().unwrap_or_default().to_owned();
                let fresh = is_pr_record_fresh(&s, &s_at, now);
                Some((s, s_at, !fresh))
            }
            (None, None) => None,
        };

        Ok(match chosen {
            Some((pr, checked_at, needs_refresh)) => CacheLookup::Pr {
                pr,
                checked_at,
                needs_refresh,
            },
            None => CacheLookup::Miss,
        })
    }

    /// Lists owned and recently mentioned PRs for thread `id` from local SQLite only
    /// (zero GitHub API calls). Uses the local repository cache only when this daemon
    /// owns `id`, never applying local path lookups to a remote peer's replica.
    #[cfg(test)]
    pub fn thread_prs(&self, id: &str, limit: usize) -> Result<ThreadPrsReply> {
        let thread = self.thread(id)?;
        let repo_url = if self.owns(&thread) {
            self.repo_url(id)?
        } else {
            None
        };
        self.thread_prs_with_context(id, limit, repo_url, None)
    }

    /// Precomputes the lowercase raw and canonical `/pull/<n>` key set for all PRs currently
    /// owned by or historically attached/merged under ownership of a thread in `withheld`
    /// (`thread_id`, `$.threadId`, `$.via` — ownership only, not `actorThread`/`by`).
    pub(crate) fn withheld_pr_url_keys(
        &self,
        withheld: &HashSet<String>,
    ) -> Result<HashSet<String>> {
        if withheld.is_empty() {
            return Ok(HashSet::new());
        }
        let ids_json = serde_json::to_string(&withheld.iter().collect::<Vec<_>>())?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT id FROM prs
             WHERE thread_id IN (SELECT value FROM json_each(?1))
                OR json_extract(body, '$.via') IN (SELECT value FROM json_each(?1))
             UNION
             SELECT json_extract(body, '$.url') FROM prs
             WHERE thread_id IN (SELECT value FROM json_each(?1))
                OR json_extract(body, '$.via') IN (SELECT value FROM json_each(?1))
             UNION
             SELECT json_extract(data, '$.url') FROM journal
             WHERE kind IN ('pr', 'merged')
               AND (
                   thread_id IN (SELECT value FROM json_each(?1))
                   OR json_extract(data, '$.threadId') IN (SELECT value FROM json_each(?1))
                   OR json_extract(data, '$.via') IN (SELECT value FROM json_each(?1))
               )",
        )?;
        let mut rows = stmt.query([&ids_json])?;
        let mut keys = HashSet::new();
        while let Some(row) = rows.next()? {
            if let rusqlite::types::Value::Text(stored) = row.get::<_, rusqlite::types::Value>(0)? {
                keys.insert(stored.to_ascii_lowercase());
                if let Some(canon) = canonical_pr_url(&stored) {
                    keys.insert(canon);
                }
            }
        }
        Ok(keys)
    }

    /// Returns `true` when any current or historical PR row owned by or attached `via` a thread
    /// in `withheld` matches `url` (comparing raw and canonical `/pull/<n>` spellings).
    pub(crate) fn pr_url_is_withheld(&self, url: &str, withheld: &HashSet<String>) -> Result<bool> {
        let keys = self.withheld_pr_url_keys(withheld)?;
        Ok(pr_url_is_withheld_in_keys(url, &keys))
    }

    /// Returns `true` when `id` has any attached PR or `via` attachment involving a withheld thread.
    pub(crate) fn has_withheld_pr_context(
        &self,
        id: &str,
        withheld: &HashSet<String>,
    ) -> Result<bool> {
        if withheld.is_empty() {
            return Ok(false);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT thread_id, json_extract(body, '$.via') FROM prs \
             WHERE thread_id=?1 OR json_extract(body, '$.via')=?1",
        )?;
        let mut rows = stmt.query([id])?;
        while let Some(row) = rows.next()? {
            let owner: String = row.get(0)?;
            let via: Option<String> = row.get(1)?;
            if withheld.contains(&owner) || via.as_deref().is_some_and(|tid| withheld.contains(tid))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Lists owned and recently mentioned PRs for thread `id` using an already-scoped
    /// workspace repository URL and optional GitHub-listed repositories (`listed`).
    ///
    /// Preserves the three-way distinction for `listed` (`Some(non_empty)`, `Some([])`, and
    /// `None` when any owner's list has not been read or failed), matching [`Store::known_prs`].
    /// `bound_owned` opts into bounding terminal owned PRs (paired with `has_more_owned`); legacy
    /// callers omit it so they continue receiving the full owned list.
    pub fn thread_prs_with_context(
        &self,
        id: &str,
        limit: usize,
        repo_url: Option<String>,
        listed: Option<&[String]>,
    ) -> Result<ThreadPrsReply> {
        self.thread_prs_with_context_for_peer(
            id,
            limit,
            repo_url,
            listed,
            &HashSet::new(),
            false,
            false,
        )
    }

    /// Peer-safe variant of [`Self::thread_prs_with_context`]: when `id` has any withheld PR or
    /// `via` attachment, degrades prose extraction to [`PrContext::Unknown`] (suppressing bare
    /// `#N` and short `name#N` resolution while preserving explicit `owner/repo#N` and URLs), and
    /// excludes withheld owned/mentioned PRs before preview lookup and pagination.
    ///
    /// - `bound_owned`: opts into bounding terminal owned PRs (paired with `has_more_owned`).
    /// - `include_not_pr`: bypasses fresh negative `not_pr` cache entries on explicit manual
    ///   Refresh so previously inaccessible private repos can be re-checked after credential fixes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn thread_prs_with_context_for_peer(
        &self,
        id: &str,
        limit: usize,
        repo_url: Option<String>,
        listed: Option<&[String]>,
        withheld: &HashSet<String>,
        bound_owned: bool,
        include_not_pr: bool,
    ) -> Result<ThreadPrsReply> {
        let limit = limit.clamp(1, MAX_LIMIT);
        let now = Utc::now();
        let is_persistent = self
            .find_thread(id)?
            .is_some_and(|thread| thread.persistent.is_some());
        let is_withheld_pr = |pr: &Value| {
            !withheld.is_empty()
                && (pr["threadId"]
                    .as_str()
                    .is_some_and(|tid| withheld.contains(tid))
                    || pr["via"].as_str().is_some_and(|tid| withheld.contains(tid)))
        };
        let owned_rows: Vec<Value> = self
            .prs(id)?
            .into_iter()
            .filter(|row| !is_withheld_pr(row))
            .map(crate::pr::lean)
            .collect();
        let pr_ctx = if self.has_withheld_pr_context(id, withheld)? {
            PrContext::Unknown
        } else {
            self.pr_context(id).unwrap_or(PrContext::Unknown)
        };

        // Preserve `None` (unknown/unread/failed list) vs `Some(paths)` (every owner's list read).
        let known_listed: Option<Vec<String>> = match listed {
            Some(raw) => Some(
                raw.iter()
                    .filter_map(|entry| normalize_repo_path(entry))
                    .collect(),
            ),
            None => {
                let pr_urls: Vec<String> = match &pr_ctx {
                    PrContext::Known(urls) => urls.clone(),
                    PrContext::Unknown => Vec::new(),
                };
                owners_of(repo_url.as_deref(), &pr_urls)
                    .iter()
                    .map(|owner| crate::github_repositories::cached(owner))
                    .collect::<Option<Vec<_>>>()
                    .map(|lists| lists.concat())
            }
        };

        let known = Known {
            workspace: repo_url.clone(),
            prs: pr_ctx,
            listed: known_listed,
        };

        // Index owned PRs by lowercase canonical URL.
        let mut owned_map: HashMap<String, Value> = HashMap::new();
        let mut owned_order: Vec<String> = Vec::new();
        for row in owned_rows {
            if let Some(url) = row["url"].as_str() {
                let key = url.to_ascii_lowercase();
                if !owned_map.contains_key(&key) {
                    owned_order.push(key.clone());
                }
                owned_map.insert(key, row);
            }
        }

        // Scan recent conversational items newest-first via `items_thread_seq`, projecting bounded
        // prose and structured `peer.prStatus` metadata in SQL (never tool arguments or outputs).
        struct Acc {
            url: String,
            owner: String,
            repo: String,
            number: u64,
            last_seq: i64,
            last_at: Option<String>,
            has_direct_prose: bool,
            has_explicit_ref: bool,
            count: usize,
            mentions: Vec<MentionRef>,
        }
        let mut mentions_map: HashMap<String, Acc> = HashMap::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, seq,
                    json_extract(body,'$.kind'),
                    json_extract(body,'$.at'),
                    substr(coalesce(json_extract(body,'$.text'),''), 1, ?3),
                    coalesce(json_extract(body,'$.from'), ''),
                    coalesce(json_extract(body,'$.peer.kind'), ''),
                    substr(coalesce(json_extract(body,'$.peer.prStatus'),''), 1, ?4),
                    length(coalesce(json_extract(body,'$.text'),'')) > ?3,
                    length(coalesce(json_extract(body,'$.peer.prStatus'),'')) > ?4
             FROM (
                 SELECT id, seq, body FROM items WHERE thread_id=?1 ORDER BY seq DESC LIMIT ?2
             )
             WHERE json_valid(body)
               AND json_extract(body,'$.kind') IN ('assistant','user','peer')
             ORDER BY seq DESC",
        )?;
        let withheld_pr_keys = self.withheld_pr_url_keys(withheld)?;
        let source_has_withheld_match = |source: &str| -> bool {
            if withheld.is_empty() && withheld_pr_keys.is_empty() {
                return false;
            }
            if withheld.iter().any(|tid| source.contains(tid.as_str())) {
                return true;
            }
            if !withheld_pr_keys.is_empty() {
                return extract_pr_urls_for_privacy_scan(source)
                    .iter()
                    .any(|u| pr_url_is_withheld_in_keys(u, &withheld_pr_keys));
            }
            false
        };
        let source_contains_withheld = |source: &str, truncated: bool| -> bool {
            if withheld.is_empty() && withheld_pr_keys.is_empty() {
                return false;
            }
            // Fail closed when SQL `substr` truncated this field before the privacy scan could
            // observe its tail, when the source contains an unresolved obfuscated PR candidate,
            // or when a withheld thread ID / PR URL is matched.
            truncated || has_obfuscated_pr_candidate(source) || source_has_withheld_match(source)
        };

        fn safe_truncated_prefix(source: &str, truncated: bool) -> &str {
            if !truncated {
                return source;
            }
            // Drop any potentially split trailing token touching the SQL `substr` boundary so a
            // private PR URL cut mid-number (e.g. `/pull/666` -> `/pull/6`) can never be
            // extracted as a forged PR number that bypasses ownership filtering.
            let end = source
                .rfind(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | '}' | ']' | '"' | '\'' | ')' | '>' | ';')
                })
                .unwrap_or(0);
            &source[..end]
        }

        let mut rows = stmt.query(params![
            id,
            MAX_ITEMS_SCANNED,
            MAX_PROSE_CHARS,
            MAX_PR_STATUS_CHARS
        ])?;
        while let Some(row) = rows.next()? {
            let item_id: String = row.get(0)?;
            let seq: i64 = row.get(1)?;
            let kind: String = row.get(2)?;
            let at: Option<String> = row.get(3)?;
            let primary_text: String = row.get(4)?;
            let from_thread: String = row.get(5)?;
            let peer_kind: String = row.get(6)?;
            let peer_pr_status: String = row.get(7)?;
            let primary_truncated: bool = row.get(8)?;
            let pr_status_truncated: bool = row.get(9)?;
            if !from_thread.is_empty() && withheld.contains(&from_thread) {
                continue;
            }
            // Automated background watch digests echo other threads' historical PRs and
            // truncate URLs mid-number; skip them structurally.
            if kind == "peer" && peer_kind == "watch" {
                continue;
            }

            let scan_text = safe_truncated_prefix(&primary_text, primary_truncated);
            let scan_pr_status = safe_truncated_prefix(&peer_pr_status, pr_status_truncated);
            let has_prose_hint = scan_text.contains("github.com/") || scan_text.contains('#');
            let has_status_hint = kind == "peer" && !scan_pr_status.is_empty();
            if !has_prose_hint && !has_status_hint {
                continue;
            }
            if source_has_withheld_match(scan_text)
                || (has_status_hint && source_has_withheld_match(scan_pr_status))
            {
                continue;
            }

            let prose_prs = if has_prose_hint {
                extract_prose_prs(scan_text, &known)
            } else {
                Vec::new()
            };
            let peer_status_prs = if has_status_hint {
                extract_peer_pr_status(scan_pr_status)
            } else {
                Vec::new()
            };
            if prose_prs.is_empty() && peer_status_prs.is_empty() {
                continue;
            }

            let suppress_snippet = source_contains_withheld(scan_text, primary_truncated)
                || (has_status_hint
                    && source_contains_withheld(scan_pr_status, pr_status_truncated))
                || (!withheld_pr_keys.is_empty()
                    && (prose_prs
                        .iter()
                        .any(|pr| pr_url_is_withheld_in_keys(&pr.url, &withheld_pr_keys))
                        || peer_status_prs
                            .iter()
                            .any(|pr| pr_url_is_withheld_in_keys(&pr.url, &withheld_pr_keys))));

            let mut item_prs: Vec<(ExtractedPr, Option<String>)> = Vec::new();
            let mut seen_in_item: HashSet<String> = HashSet::new();
            for pr in prose_prs {
                let key = pr.url.to_ascii_lowercase();
                if seen_in_item.insert(key) {
                    let snippet =
                        (!suppress_snippet).then(|| build_snippet(scan_text, pr.start, pr.end));
                    item_prs.push((pr, snippet));
                }
            }
            if !peer_status_prs.is_empty() {
                let workspace_path = repo_url.as_deref().and_then(normalize_repo_path);
                let lower_text = scan_text.to_ascii_lowercase();
                let spans = markdown_spans(scan_text);
                for pr in peer_status_prs {
                    let key = pr.url.to_ascii_lowercase();
                    if !seen_in_item.insert(key) {
                        continue;
                    }
                    // Accept `peer.prStatus` extras structurally when either:
                    // - the PR is OPEN (active work), OR
                    // - the PR is non-CLOSED and belongs to this thread's workspace repo
                    //   (or its repository is explicitly named in the message text).
                    // This preserves real workspace PRs suppressed by multi-repo prose ambiguity
                    // (e.g. `#30936` alongside another repo) while preventing a sender's old
                    // unrelated attached PRs (e.g. `other-repo#5` from `P1 #5`) from leaking in.
                    let pr_repo_path = format!("{}/{}", pr.owner, pr.repo);
                    let matches_workspace = workspace_path
                        .as_deref()
                        .is_some_and(|ws| ws.eq_ignore_ascii_case(&pr_repo_path));
                    let named_in_text = lower_text.contains(&pr_repo_path.to_ascii_lowercase());
                    if !pr.is_open && (pr.is_closed || (!matches_workspace && !named_in_text)) {
                        continue;
                    }
                    // Preserve bare-ref classification from the message text so unqualified bare
                    // `#1..#99` lines resolved in the sender's context follow the same rule as prose.
                    let (start, end, bare_ref) = find_prose_anchor(
                        scan_text,
                        &lower_text,
                        &spans,
                        &pr.owner,
                        &pr.repo,
                        pr.number,
                        true,
                        true,
                    )
                    .unwrap_or((0, 0, true));
                    let snippet = (!suppress_snippet && !scan_text.is_empty())
                        .then(|| build_snippet(scan_text, start, end));
                    item_prs.push((
                        ExtractedPr {
                            url: pr.url,
                            owner: pr.owner,
                            repo: pr.repo,
                            number: pr.number,
                            start,
                            end,
                            bare_ref,
                        },
                        snippet,
                    ));
                }
            }

            let is_direct_prose = matches!(kind.as_str(), "user" | "assistant");
            for (pr, snippet) in item_prs {
                let key = pr.url.to_ascii_lowercase();
                let is_explicit = !pr.bare_ref;
                let entry = mentions_map.entry(key).or_insert_with(|| Acc {
                    url: pr.url,
                    owner: pr.owner,
                    repo: pr.repo,
                    number: pr.number,
                    last_seq: seq,
                    last_at: at.clone(),
                    has_direct_prose: false,
                    has_explicit_ref: false,
                    count: 0,
                    mentions: Vec::new(),
                });
                entry.has_direct_prose |= is_direct_prose;
                entry.has_explicit_ref |= is_explicit;
                entry.count += 1;
                if let Some(snippet) = snippet
                    && entry.mentions.len() < MAX_MENTIONS_PER_PR
                {
                    entry.mentions.push(MentionRef {
                        item_id: item_id.clone(),
                        at: at.clone(),
                        kind: kind.clone(),
                        snippet,
                    });
                }
            }
        }

        let sanitize_mentions = |mentions: &mut Vec<MentionRef>| {
            if withheld_pr_keys.is_empty() && withheld.is_empty() {
                return;
            }
            mentions.retain(|m| {
                if withheld.iter().any(|tid| m.snippet.contains(tid.as_str())) {
                    return false;
                }
                if !withheld_pr_keys.is_empty() {
                    let parsed_urls = extract_pr_urls_for_privacy_scan(&m.snippet);
                    if parsed_urls
                        .iter()
                        .any(|u| pr_url_is_withheld_in_keys(u, &withheld_pr_keys))
                    {
                        return false;
                    }
                }
                true
            });
        };

        // Build and rank Owned entries (strictly from `prs` table for this thread):
        // OPEN ready -> OPEN draft -> MERGED -> CLOSED, newest activity first, and bounded so
        // persistent coordinator threads (with hundreds of historical PRs) stay scannable.
        struct RankedOwned {
            tier: u8,
            activity_at: Option<DateTime<Utc>>,
            order_idx: usize,
            entry: ThreadPrEntry,
        }
        let mut owned_ranked: Vec<RankedOwned> = Vec::with_capacity(owned_order.len());
        for (order_idx, key) in owned_order.iter().enumerate() {
            let Some(pr_val) = owned_map.get(key) else {
                continue;
            };
            let url = pr_val["url"].as_str().unwrap_or_default().to_owned();
            let parsed = crate::pr::parse_url(&url).ok();
            let (owner, repo, number) = match parsed {
                Some(r) => (r.owner, r.name, r.number),
                None => (
                    String::new(),
                    String::new(),
                    pr_val["number"].as_u64().unwrap_or_default(),
                ),
            };
            // Exclude every non-withheld owned PR from `mentioned` so an owned PR never
            // displays as "not owned".
            let mut acc = mentions_map.remove(key);
            if let Some(ref mut a) = acc {
                sanitize_mentions(&mut a.mentions);
            }
            let checked_at = pr_val["lastCheckedAt"].as_str().map(str::to_owned);
            let needs_refresh = checked_at
                .as_deref()
                .is_none_or(|at| !is_pr_record_fresh(pr_val, at, now));
            let tier = pr_state_tier(Some(pr_val));
            let activity_at = pr_activity_time(pr_val);
            owned_ranked.push(RankedOwned {
                tier,
                activity_at,
                order_idx,
                entry: ThreadPrEntry {
                    url,
                    owner,
                    repo,
                    number,
                    owned: true,
                    last_mentioned_at: acc.as_ref().and_then(|a| a.last_at.clone()),
                    mention_count: acc.as_ref().map_or(0, |a| a.count),
                    mentions: acc.map_or_else(Vec::new, |a| a.mentions),
                    pr: Some(pr_val.clone()),
                    cached_at: checked_at,
                    needs_refresh,
                },
            });
        }
        owned_ranked.sort_by(|a, b| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| b.activity_at.cmp(&a.activity_at))
                .then_with(|| a.order_idx.cmp(&b.order_idx))
        });

        let total_owned = owned_ranked.len();
        let default_view = limit <= DEFAULT_LIMIT;
        let owned: Vec<ThreadPrEntry> = if bound_owned {
            let terminal_owned_cap = if default_view {
                if is_persistent {
                    PERSISTENT_OWNED_TERMINAL_LIMIT
                } else {
                    DEFAULT_OWNED_TERMINAL_LIMIT
                }
            } else {
                limit
            };
            let mut bounded = Vec::new();
            let mut open_kept = 0usize;
            let mut terminal_kept = 0usize;
            for item in owned_ranked {
                if item.tier <= 1 {
                    if open_kept < MAX_OWNED_OPEN {
                        bounded.push(item.entry);
                        open_kept += 1;
                    }
                } else if terminal_kept < terminal_owned_cap {
                    let within_window = !is_persistent
                        || !default_view
                        || is_within_recent_window(item.activity_at, now, PERSISTENT_RECENT_WINDOW);
                    if within_window {
                        bounded.push(item.entry);
                        terminal_kept += 1;
                    }
                }
            }
            bounded
        } else {
            // Legacy clients without `boundOwned: true` do not read `hasMoreOwned`, so keep the
            // full owned list intact (sorted OPEN-first) for backwards compatibility.
            owned_ranked.into_iter().map(|item| item.entry).collect()
        };
        let has_more_owned = bound_owned && owned.len() < total_owned;

        // Filter out withheld-thread PRs (using authoritative `prs` ownership before
        // preview-cache lookup), unowned unqualified bare `#1..#99` tokens, and confirmed
        // `not_pr` entries before ranking & pagination.
        struct RankedMention {
            /// `0` = OPEN ready, `1` = OPEN draft, `2` = merged, closed, or uncached
            /// (`pr_state_tier(...).min(2)`), ordered by recency within each tier.
            open_tier: u8,
            last_seq: i64,
            last_at: Option<DateTime<Utc>>,
            has_cached_pr: bool,
            is_closed: bool,
            closed_recently: bool,
            has_direct_prose: bool,
            mention_count: usize,
            entry: ThreadPrEntry,
        }
        // Linked peers with withheld threads never consult host-global `pr_preview_cache`
        // (consulting only authorized non-withheld `prs` rows) so private preview activity
        // cannot leak across threads.
        let allow_preview_cache = withheld.is_empty();
        let mut ranked_mentions: Vec<RankedMention> = Vec::new();
        for mut acc in mentions_map.into_values() {
            if pr_url_is_withheld_in_keys(&acc.url, &withheld_pr_keys) {
                continue;
            }
            // Show unowned, unqualified bare `#N` only when `N >= 100`. Explicit references
            // (`https://github.com/.../pull/N`, `owner/repo#N`, `repo#N`) and owned PRs always
            // show regardless of number.
            if !acc.has_explicit_ref && acc.number < MIN_BARE_MENTION_PR_NUMBER {
                continue;
            }
            sanitize_mentions(&mut acc.mentions);
            let last_at_dt = acc.last_at.as_deref().and_then(parse_utc);
            match self.best_cached_preview(&acc.url, now, include_not_pr, allow_preview_cache)? {
                CacheLookup::NotPr => continue,
                CacheLookup::Pr {
                    pr,
                    checked_at,
                    needs_refresh,
                } => {
                    if is_withheld_pr(&pr) {
                        continue;
                    }
                    let open_tier = pr_state_tier(Some(&pr)).min(2);
                    let is_closed = pr["state"].as_str() == Some("CLOSED");
                    let closed_recently = is_closed && closed_within_reopen_window(&pr, now);
                    ranked_mentions.push(RankedMention {
                        open_tier,
                        last_seq: acc.last_seq,
                        last_at: last_at_dt,
                        has_cached_pr: true,
                        is_closed,
                        closed_recently,
                        has_direct_prose: acc.has_direct_prose,
                        mention_count: acc.count,
                        entry: ThreadPrEntry {
                            url: acc.url,
                            owner: acc.owner,
                            repo: acc.repo,
                            number: acc.number,
                            owned: false,
                            last_mentioned_at: acc.last_at,
                            mention_count: acc.count,
                            mentions: acc.mentions,
                            pr: Some(pr),
                            cached_at: Some(checked_at),
                            needs_refresh,
                        },
                    });
                }
                CacheLookup::Miss => ranked_mentions.push(RankedMention {
                    open_tier: 2,
                    last_seq: acc.last_seq,
                    last_at: last_at_dt,
                    has_cached_pr: false,
                    is_closed: false,
                    closed_recently: false,
                    has_direct_prose: acc.has_direct_prose,
                    mention_count: acc.count,
                    entry: ThreadPrEntry {
                        url: acc.url,
                        owner: acc.owner,
                        repo: acc.repo,
                        number: acc.number,
                        owned: false,
                        last_mentioned_at: acc.last_at,
                        mention_count: acc.count,
                        mentions: acc.mentions,
                        pr: None,
                        cached_at: None,
                        needs_refresh: true,
                    },
                }),
            }
        }

        // Rank mentioned PRs structurally: OPEN (ready -> draft) first, then recency (`last_seq`
        // DESC) so recently merged/mentioned PRs stay ahead of older uncached mentions; break
        // same-item ties by verified cached preview, direct prose, mention count, and URL.
        ranked_mentions.sort_by(|a, b| {
            a.open_tier
                .cmp(&b.open_tier)
                .then_with(|| b.last_seq.cmp(&a.last_seq))
                .then_with(|| b.has_cached_pr.cmp(&a.has_cached_pr))
                .then_with(|| b.has_direct_prose.cmp(&a.has_direct_prose))
                .then_with(|| b.mention_count.cmp(&a.mention_count))
                .then_with(|| a.entry.url.cmp(&b.entry.url))
        });

        let total_mentioned = ranked_mentions.len();
        let mention_cap = if is_persistent && default_view {
            limit.min(PERSISTENT_MENTIONED_LIMIT)
        } else {
            limit
        };
        let mentioned: Vec<ThreadPrEntry> = ranked_mentions
            .into_iter()
            .filter(|item| {
                // On persistent threads, apply the 48h cutoff only to confirmed terminal PRs:
                // immutable `MERGED`, fresh `CLOSED`, or ancient `CLOSED` (>7d ago on routine
                // reads). Uncached entries (`!has_cached_pr`), recently closed expired `CLOSED`
                // entries (`closed_recently && needs_refresh`), and any expired `CLOSED` entry on
                // manual Refresh (`include_not_pr`) stay eligible for hydration so reopened PRs
                // can be discovered without churning ancient closed history every 10 minutes.
                let stale_reopen_candidate = item.is_closed
                    && item.entry.needs_refresh
                    && (item.closed_recently || include_not_pr);
                let confirmed_terminal =
                    item.has_cached_pr && item.open_tier >= 2 && !stale_reopen_candidate;
                if !is_persistent || !default_view || !confirmed_terminal {
                    return true;
                }
                is_within_recent_window(item.last_at, now, PERSISTENT_RECENT_WINDOW)
            })
            .take(mention_cap)
            .map(|item| item.entry)
            .collect();
        let has_more = mentioned.len() < total_mentioned;

        Ok(ThreadPrsReply {
            repo_url,
            owned,
            total_owned,
            has_more_owned,
            mentioned,
            total_mentioned,
            has_more,
            is_persistent,
        })
    }
}

fn closed_within_reopen_window(pr: &Value, now: DateTime<Utc>) -> bool {
    let Some(closed_at) = pr["closedAt"].as_str().and_then(parse_utc) else {
        return false;
    };
    now.signed_duration_since(closed_at) <= CLOSED_REOPEN_WATCH_WINDOW
}

/// Structural sort tier for PR relevance:
/// `0` = OPEN ready, `1` = OPEN draft, `2` = uncached (needs lookup), `3` = MERGED, `4` = CLOSED/other.
fn pr_state_tier(pr: Option<&Value>) -> u8 {
    let Some(pr) = pr else {
        return 2;
    };
    match pr["state"].as_str() {
        Some("OPEN") => {
            if pr["isDraft"].as_bool().unwrap_or(false) {
                1
            } else {
                0
            }
        }
        Some("MERGED") => 3,
        Some("CLOSED") => 4,
        _ => 4,
    }
}

fn pr_activity_time(pr: &Value) -> Option<DateTime<Utc>> {
    pr["mergedAt"]
        .as_str()
        .or_else(|| pr["closedAt"].as_str())
        .or_else(|| pr["lastCheckedAt"].as_str())
        .and_then(parse_utc)
}

fn is_within_recent_window(
    at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    window: TimeDelta,
) -> bool {
    // Keep entries with no timestamp (e.g. legacy or minimal test items).
    let Some(at) = at else {
        return true;
    };
    now.signed_duration_since(at) <= window
}

enum CacheLookup {
    NotPr,
    Pr {
        pr: Value,
        checked_at: String,
        needs_refresh: bool,
    },
    Miss,
}

fn is_pr_record_fresh(record: &Value, checked_at: &str, now: DateTime<Utc>) -> bool {
    timestamp_is_fresh(checked_at, state_ttl(record["state"].as_str()), now)
}

/// Checks if a `pr_preview` error means GitHub resolved no pull request or repository at that
/// URL (an Issue rather than a PR, a non-existent `owner/repo`, or a repository unreadable to
/// the active `gh` token — GitHub GraphQL reports both missing and inaccessible repos with
/// `Could not resolve to a Repository`). Cached as `not_pr` for `NOT_PR_CACHE_TTL` and
/// bypassable at any time via manual Refresh (`force: true`). Transient network, rate-limit,
/// HTTP 401, and SAML SSO enforcement errors return `false`.
pub fn is_not_a_pr_error(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("GitHub returned no pull request for ")
        || text.contains("Could not resolve to a PullRequest")
        || text.contains("Could not resolve to a Repository")
}

/// Runs `pr_preview`. Existing chat link callers (`classify_not_pr == false && !force`) keep
/// their exact original `pr_poller` semantics without extra DB fsyncs or stale cache hits;
/// the thread PRs pane (`classify_not_pr == true`) uses `pr_preview_cache` to keep merged/closed
/// previews and non-PR misses quota-safe across restarts.
pub async fn preview_with_cache(
    core: &crate::app::Core,
    url: &str,
    force: bool,
    classify_not_pr: bool,
) -> Result<Value> {
    crate::pr::parse_url(url)?;
    let now = Utc::now();

    if classify_not_pr
        && !force
        && let Some(cached) = core.state.reader.lock().read_pr_preview_cache(url)?
        && cached.is_fresh(now)
    {
        if cached.kind == "not_pr" {
            return Ok(json!({
                "notPr": true,
                "cached": true,
                "checkedAt": cached.checked_at,
            }));
        }
        return Ok(json!({
            "pr": cached.body,
            "note": Value::Null,
            "cached": true,
            "checkedAt": cached.checked_at,
        }));
    }

    let max_age = if force {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_secs(30)
    };
    let cwd = core.state.root.to_string_lossy().into_owned();
    match crate::pr_poller::pollers()
        .current(&cwd, url, max_age)
        .await
    {
        Ok(current) => {
            let lean = crate::pr::lean(current.snapshot.record());
            let checked_at = Utc::now().to_rfc3339();
            if classify_not_pr
                && current.note.is_none()
                && let Err(err) =
                    core.state
                        .store
                        .lock()
                        .write_pr_preview_cache(url, "pr", &lean, &checked_at)
            {
                tracing::warn!(%url, error = %err, "caching PR preview");
            }
            Ok(json!({
                "pr": lean,
                "note": current.note,
                "checkedAt": checked_at,
            }))
        }
        Err(err) => {
            if classify_not_pr && is_not_a_pr_error(&err) {
                let checked_at = Utc::now().to_rfc3339();
                if let Err(cache_err) = core.state.store.lock().write_pr_preview_cache(
                    url,
                    "not_pr",
                    &json!({}),
                    &checked_at,
                ) {
                    tracing::warn!(%url, error = %cache_err, "caching non-PR preview miss");
                }
                return Ok(json!({
                    "notPr": true,
                    "checkedAt": checked_at,
                }));
            }
            Err(err)
        }
    }
}
