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

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    pr_report::{FRESHEST, Known, PrContext, mentions as report_mentions},
    store::Store,
};

/// Default maximum mentioned PRs returned when the caller omits `limit`.
pub const DEFAULT_LIMIT: usize = 15;
/// Upper bound on mentioned PRs returned in one call.
pub const MAX_LIMIT: usize = 100;
/// Maximum recent transcript items scanned per call (newest first).
const MAX_ITEMS_SCANNED: i64 = 600;
/// Maximum characters read from prose item text in SQL.
const MAX_PROSE_CHARS: i64 = 65_536;
/// Maximum characters read from tool arguments in SQL.
const MAX_TOOL_ARGS_CHARS: i64 = 8_192;
/// Maximum characters read from PR-tool output in SQL.
const MAX_TOOL_OUTPUT_CHARS: i64 = 32_768;
/// Maximum PR URLs extracted from any single tool item so bulk logs cannot flood the list.
const MAX_PRS_PER_TOOL_ITEM: usize = 3;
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

/// Tool names whose outputs are PR-specific and safe to scan for explicit PR URLs.
const PR_TOOL_NAMES: &[&str] = &[
    "attach_pr",
    "detach_pr",
    "pr_status",
    "watch_pr",
    "merge_pr",
    "pr_check_log",
];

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
    pub mentioned: Vec<ThreadPrEntry>,
    pub total_mentioned: usize,
    pub has_more: bool,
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
}

static GITHUB_PR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"https://github\.com/([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)/([A-Za-z0-9._-]+)/pull/([1-9]\d*)(?:[/?#][^\s)\]>]*)?",
    )
    .expect("github PR URL regex")
});

/// Matches JS `Number.MAX_SAFE_INTEGER` so oversized digits match chat link filtering.
const MAX_SAFE_PR_NUMBER: u64 = 9_007_199_254_740_991;

fn parse_pr_number(raw: &str) -> Option<u64> {
    let n = raw.parse::<u64>().ok()?;
    (n > 0 && n <= MAX_SAFE_PR_NUMBER).then_some(n)
}

/// Extracts only explicit `https://github.com/owner/repo/pull/N` URLs from text
/// (used for tool arguments and PR-specific tool outputs so logs never produce bare `#N` false positives).
pub fn extract_explicit_pr_urls(text: &str) -> Vec<ExtractedPr> {
    if !text.contains("github.com/") || !text.contains("/pull/") {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for caps in GITHUB_PR_URL.captures_iter(text) {
        let (Some(whole), Some(owner_m), Some(repo_m), Some(num_m)) =
            (caps.get(0), caps.get(1), caps.get(2), caps.get(3))
        else {
            continue;
        };
        let owner = owner_m.as_str();
        let repo = repo_m.as_str();
        if matches!(repo, "." | "..") {
            continue;
        }
        let Some(number) = parse_pr_number(num_m.as_str()) else {
            continue;
        };
        // Reject partial or encoded PR numbers immediately followed by non-delimiter bytes
        // (e.g. `2&#48;1`, `2%301`, `2\01`) so entity/percent-encoded URLs never fabricate
        // a shorter PR number like `/pull/2`. Allow JSON-escaped closing delimiters (`\"`,
        // `\'`, `\n`, `\r`, `\t`) used in serialized tool arguments such as
        // `{"command":"gh pr diff \"https://github.com/org/repo/pull/101\""}`.
        if let Some(&next) = text.as_bytes().get(num_m.end()) {
            let json_escaped_delim = next == b'\\'
                && matches!(
                    text.as_bytes().get(num_m.end() + 1),
                    Some(b'"' | b'\'' | b'n' | b'r' | b't')
                );
            if !json_escaped_delim
                && !next.is_ascii_whitespace()
                && !matches!(
                    next,
                    b'/' | b'?'
                        | b'#'
                        | b'"'
                        | b'\''
                        | b')'
                        | b']'
                        | b'}'
                        | b'>'
                        | b','
                        | b';'
                        | b':'
                        | b'.'
                        | b'|'
                )
            {
                continue;
            }
        }
        let url = format!("https://github.com/{owner}/{repo}/pull/{number}");
        if seen.insert(url.to_ascii_lowercase()) {
            found.push(ExtractedPr {
                url,
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number,
                start: whole.start(),
                end: num_m.end(),
            });
        }
    }
    found
}

/// Extracts pull request mentions from prose (`assistant`, `user`, `peer`) using the shared
/// [`crate::pr_report::mentions`] resolver, guaranteeing exact parity with chat PR links
/// (`src/prLinks.ts`) and `tests/fixtures/pr-references.json`.
pub fn extract_prose_prs(text: &str, known: &Known) -> Vec<ExtractedPr> {
    if !text.contains("github.com/") && !text.contains('#') {
        return Vec::new();
    }
    let mut out = Vec::new();
    for url in report_mentions(text, known) {
        let Ok(parsed) = crate::pr::parse_url(&url) else {
            continue;
        };
        let (start, end) = find_snippet_anchor(text, &parsed.owner, &parsed.name, parsed.number);
        out.push(ExtractedPr {
            url,
            owner: parsed.owner,
            repo: parsed.name,
            number: parsed.number,
            start,
            end,
        });
    }
    out
}

/// Locates a safe char-boundary byte span in `text` for anchoring `build_snippet` around a
/// PR resolved by [`crate::pr_report::mentions`]. Never panics.
fn find_snippet_anchor(text: &str, owner: &str, repo: &str, number: u64) -> (usize, usize) {
    let lower = text.to_ascii_lowercase();
    let candidates = [
        format!(
            "https://github.com/{}/{}/pull/{number}",
            owner.to_ascii_lowercase(),
            repo.to_ascii_lowercase()
        ),
        format!(
            "{}/{}#{number}",
            owner.to_ascii_lowercase(),
            repo.to_ascii_lowercase()
        ),
        format!(
            "{}/{} #{number}",
            owner.to_ascii_lowercase(),
            repo.to_ascii_lowercase()
        ),
        format!("{}#{number}", repo.to_ascii_lowercase()),
        format!("{} #{number}", repo.to_ascii_lowercase()),
        format!("#{number}"),
    ];
    for needle in &candidates {
        let mut from = 0;
        while let Some(rest) = lower.get(from..) {
            let Some(pos) = rest.find(needle) else {
                break;
            };
            let start = from + pos;
            let end = start + needle.len();
            let right_ok = lower
                .get(end..)
                .and_then(|s| s.chars().next())
                .is_none_or(|c| !c.is_ascii_digit());
            // `to_ascii_lowercase` preserves byte offsets only when ASCII; verify boundaries on `text`.
            if right_ok && text.is_char_boundary(start) && text.is_char_boundary(end) {
                return (start, end);
            }
            from = next_char_boundary(&lower, start);
        }
    }
    (0, 0)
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

fn should_scan_tool_output(tool_name: &str, args: &str) -> bool {
    if PR_TOOL_NAMES.contains(&tool_name) {
        return true;
    }
    tool_name == "bash" && (args.contains("gh pr") || args.contains("/pull/"))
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
    /// checks `pr_preview_cache` and read-only cross-thread rows in `prs` (via the `prs_lower_id`
    /// index, never attaching).
    fn best_cached_preview(&self, url: &str, now: DateTime<Utc>) -> Result<CacheLookup> {
        let preview = self.read_pr_preview_cache(url)?;
        if let Some(ref entry) = preview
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
    pub fn thread_prs_with_context(
        &self,
        id: &str,
        limit: usize,
        repo_url: Option<String>,
        listed: Option<&[String]>,
    ) -> Result<ThreadPrsReply> {
        self.thread_prs_with_context_for_peer(id, limit, repo_url, listed, &HashSet::new())
    }

    /// Peer-safe variant of [`Self::thread_prs_with_context`]: when `id` has any withheld PR or
    /// `via` attachment, degrades prose extraction to [`PrContext::Unknown`] (suppressing bare
    /// `#N` and short `name#N` resolution while preserving explicit `owner/repo#N` and URLs), and
    /// excludes withheld owned/mentioned PRs before preview lookup and pagination.
    pub(crate) fn thread_prs_with_context_for_peer(
        &self,
        id: &str,
        limit: usize,
        repo_url: Option<String>,
        listed: Option<&[String]>,
        withheld: &HashSet<String>,
    ) -> Result<ThreadPrsReply> {
        let limit = limit.clamp(1, MAX_LIMIT);
        let now = Utc::now();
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

        // Scan recent transcript items newest-first via `items_thread_seq`, projecting bounded
        // fields in SQL so full multi-MB tool outputs are never decoded into Rust memory.
        struct Acc {
            url: String,
            owner: String,
            repo: String,
            number: u64,
            last_seq: i64,
            last_at: Option<String>,
            count: usize,
            mentions: Vec<MentionRef>,
        }
        let mut mentions_map: HashMap<String, Acc> = HashMap::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, seq,
                    json_extract(body,'$.kind'),
                    json_extract(body,'$.at'),
                    CASE WHEN json_extract(body,'$.kind')='tool'
                         THEN coalesce(json_extract(body,'$.tool.name'),'')
                         ELSE '' END,
                    CASE WHEN json_extract(body,'$.kind')='tool'
                         THEN substr(coalesce(json_extract(body,'$.tool.arguments'),''), 1, ?3)
                         ELSE substr(coalesce(json_extract(body,'$.text'),''), 1, ?4) END,
                    CASE WHEN json_extract(body,'$.kind')='tool'
                         THEN substr(coalesce(json_extract(body,'$.tool.output'),''), 1, ?5)
                         ELSE '' END,
                    coalesce(json_extract(body,'$.from'), ''),
                    CASE WHEN json_extract(body,'$.kind')='tool'
                         THEN length(coalesce(json_extract(body,'$.tool.arguments'),'')) > ?3
                         ELSE length(coalesce(json_extract(body,'$.text'),'')) > ?4 END,
                    CASE WHEN json_extract(body,'$.kind')='tool'
                         THEN length(coalesce(json_extract(body,'$.tool.output'),'')) > ?5
                         ELSE 0 END
             FROM (
                 SELECT id, seq, body FROM items WHERE thread_id=?1 ORDER BY seq DESC LIMIT ?2
             )
             WHERE json_valid(body)
               AND json_extract(body,'$.kind') IN ('assistant','user','peer','tool')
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
            MAX_TOOL_ARGS_CHARS,
            MAX_PROSE_CHARS,
            MAX_TOOL_OUTPUT_CHARS
        ])?;
        while let Some(row) = rows.next()? {
            let item_id: String = row.get(0)?;
            let seq: i64 = row.get(1)?;
            let kind: String = row.get(2)?;
            let at: Option<String> = row.get(3)?;
            let tool_name: String = row.get(4)?;
            let primary_text: String = row.get(5)?;
            let tool_output: String = row.get(6)?;
            let from_thread: String = row.get(7)?;
            let primary_truncated: bool = row.get(8)?;
            let output_truncated: bool = row.get(9)?;
            if !from_thread.is_empty() && withheld.contains(&from_thread) {
                continue;
            }

            let extracted: Vec<(ExtractedPr, Option<String>)> = match kind.as_str() {
                "assistant" | "user" | "peer" => {
                    let scan_text = safe_truncated_prefix(&primary_text, primary_truncated);
                    if (!scan_text.contains("github.com/") && !scan_text.contains('#'))
                        || source_has_withheld_match(scan_text)
                    {
                        continue;
                    }
                    // Scan the resolved `prose_prs` (covering bare/short refs resolved via `known`)
                    // before building snippets, and suppress snippets if SQL `substr` truncated
                    // the prose field while withheld threads/PRs are present.
                    let prose_prs: Vec<ExtractedPr> = extract_prose_prs(scan_text, &known)
                        .into_iter()
                        .filter(|pr| {
                            // Belt-and-suspenders for peers: reject any prose match immediately
                            // followed by an encoding/escape/HTML boundary (`&`, `%`, `\`, `<`).
                            if withheld.is_empty() && withheld_pr_keys.is_empty() {
                                return true;
                            }
                            !matches!(
                                scan_text.as_bytes().get(pr.end),
                                Some(b'&' | b'%' | b'\\' | b'<')
                            )
                        })
                        .collect();
                    let suppress_snippet = source_contains_withheld(scan_text, primary_truncated)
                        || (!withheld_pr_keys.is_empty()
                            && prose_prs
                                .iter()
                                .any(|pr| pr_url_is_withheld_in_keys(&pr.url, &withheld_pr_keys)));
                    prose_prs
                        .into_iter()
                        .map(|pr| {
                            let snippet = (!suppress_snippet)
                                .then(|| build_snippet(scan_text, pr.start, pr.end));
                            (pr, snippet)
                        })
                        .collect()
                }
                "tool" => {
                    let mut tool_prs = Vec::new();
                    let scan_args = safe_truncated_prefix(&primary_text, primary_truncated);
                    if scan_args.contains("/pull/") && !source_has_withheld_match(scan_args) {
                        let suppress_snippet =
                            source_contains_withheld(scan_args, primary_truncated);
                        for pr in extract_explicit_pr_urls(scan_args) {
                            let snippet = (!suppress_snippet)
                                .then(|| build_snippet(scan_args, pr.start, pr.end));
                            tool_prs.push((pr, snippet));
                        }
                    }
                    let scan_output = safe_truncated_prefix(&tool_output, output_truncated);
                    if should_scan_tool_output(&tool_name, &primary_text)
                        && scan_output.contains("/pull/")
                        && !source_has_withheld_match(scan_output)
                    {
                        let suppress_snippet =
                            source_contains_withheld(scan_output, output_truncated);
                        for pr in extract_explicit_pr_urls(scan_output) {
                            let snippet = (!suppress_snippet)
                                .then(|| build_snippet(scan_output, pr.start, pr.end));
                            tool_prs.push((pr, snippet));
                        }
                    }
                    let mut seen_item = HashSet::new();
                    tool_prs
                        .into_iter()
                        .filter(|(pr, _)| seen_item.insert(pr.url.to_ascii_lowercase()))
                        .take(MAX_PRS_PER_TOOL_ITEM)
                        .collect()
                }
                _ => Vec::new(),
            };

            for (pr, snippet) in extracted {
                let key = pr.url.to_ascii_lowercase();
                let entry = mentions_map.entry(key).or_insert_with(|| Acc {
                    url: pr.url,
                    owner: pr.owner,
                    repo: pr.repo,
                    number: pr.number,
                    last_seq: seq,
                    last_at: at.clone(),
                    count: 0,
                    mentions: Vec::new(),
                });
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

        // Build Owned entries (strictly from `prs` table for this thread).
        let mut owned = Vec::with_capacity(owned_order.len());
        for key in &owned_order {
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
            let mut acc = mentions_map.remove(key);
            if let Some(ref mut a) = acc {
                sanitize_mentions(&mut a.mentions);
            }
            let checked_at = pr_val["lastCheckedAt"].as_str().map(str::to_owned);
            let needs_refresh = checked_at
                .as_deref()
                .is_none_or(|at| !is_pr_record_fresh(pr_val, at, now));
            owned.push(ThreadPrEntry {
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
            });
        }

        // Sort remaining (non-owned) mentioned PRs newest-first by last_seq.
        let mut mentioned_accs: Vec<Acc> = mentions_map.into_values().collect();
        mentioned_accs.sort_by(|a, b| b.last_seq.cmp(&a.last_seq).then_with(|| a.url.cmp(&b.url)));

        // Filter out withheld-thread PRs (using authoritative `prs` ownership before
        // preview-cache lookup) and confirmed `not_pr` entries before pagination.
        let mut all_mentioned = Vec::new();
        for mut acc in mentioned_accs {
            if pr_url_is_withheld_in_keys(&acc.url, &withheld_pr_keys) {
                continue;
            }
            sanitize_mentions(&mut acc.mentions);
            match self.best_cached_preview(&acc.url, now)? {
                CacheLookup::NotPr => continue,
                CacheLookup::Pr {
                    pr,
                    checked_at,
                    needs_refresh,
                } => {
                    if is_withheld_pr(&pr) {
                        continue;
                    }
                    all_mentioned.push(ThreadPrEntry {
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
                    });
                }
                CacheLookup::Miss => all_mentioned.push(ThreadPrEntry {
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
                }),
            }
        }

        let total_mentioned = all_mentioned.len();
        let has_more = total_mentioned > limit;
        all_mentioned.truncate(limit);

        Ok(ThreadPrsReply {
            repo_url,
            owned,
            mentioned: all_mentioned,
            total_mentioned,
            has_more,
        })
    }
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

/// Checks if a `pr_preview` error definitively means GitHub has no pull request for that number
/// (for instance, the number refers to an Issue rather than a PR).
pub fn is_not_a_pr_error(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("GitHub returned no pull request for ")
        || text.contains("Could not resolve to a PullRequest")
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
