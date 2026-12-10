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
        let limit = limit.clamp(1, MAX_LIMIT);
        let now = Utc::now();
        let owned_rows: Vec<Value> = self.prs(id)?.into_iter().map(crate::pr::lean).collect();
        let pr_ctx = self.pr_context(id).unwrap_or(PrContext::Unknown);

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
                         ELSE '' END
             FROM (
                 SELECT id, seq, body FROM items WHERE thread_id=?1 ORDER BY seq DESC LIMIT ?2
             )
             WHERE json_valid(body)
               AND json_extract(body,'$.kind') IN ('assistant','user','peer','tool')
             ORDER BY seq DESC",
        )?;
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

            let extracted: Vec<(ExtractedPr, String)> = match kind.as_str() {
                "assistant" | "user" | "peer" => {
                    if !primary_text.contains("github.com/") && !primary_text.contains('#') {
                        continue;
                    }
                    extract_prose_prs(&primary_text, &known)
                        .into_iter()
                        .map(|pr| {
                            let snippet = build_snippet(&primary_text, pr.start, pr.end);
                            (pr, snippet)
                        })
                        .collect()
                }
                "tool" => {
                    let mut tool_prs = Vec::new();
                    if primary_text.contains("/pull/") {
                        for pr in extract_explicit_pr_urls(&primary_text) {
                            let snippet = build_snippet(&primary_text, pr.start, pr.end);
                            tool_prs.push((pr, snippet));
                        }
                    }
                    if should_scan_tool_output(&tool_name, &primary_text)
                        && tool_output.contains("/pull/")
                    {
                        for pr in extract_explicit_pr_urls(&tool_output) {
                            let snippet = build_snippet(&tool_output, pr.start, pr.end);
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
                if entry.mentions.len() < MAX_MENTIONS_PER_PR {
                    entry.mentions.push(MentionRef {
                        item_id: item_id.clone(),
                        at: at.clone(),
                        kind: kind.clone(),
                        snippet,
                    });
                }
            }
        }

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
            let acc = mentions_map.remove(key);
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

        // Filter out confirmed `not_pr` entries and attach cached metadata.
        let mut all_mentioned = Vec::new();
        for acc in mentioned_accs {
            match self.best_cached_preview(&acc.url, now)? {
                CacheLookup::NotPr => continue,
                CacheLookup::Pr {
                    pr,
                    checked_at,
                    needs_refresh,
                } => all_mentioned.push(ThreadPrEntry {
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
                }),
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
