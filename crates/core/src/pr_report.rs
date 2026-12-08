use std::{collections::HashMap, sync::LazyLock, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::Value;
use tokio::time::Instant;
use tracing::debug;

use crate::{
    app::Core,
    delegation::{Caller, RequestState},
    pr::MergeQueue,
    store::{Store, rows},
};

pub const MAX_PRS: usize = 5;
pub const HEADER: &str = "PR status from River Pilot, read from GitHub (not the sender's words):";
const FRESH: TimeDelta = TimeDelta::minutes(3);
const FETCH_TIMEOUT: Duration = Duration::from_secs(4);
const KEEP: TimeDelta = TimeDelta::minutes(10);
const FAILED_NAMES: usize = 60;
const ERROR_CHARS: usize = 200;
/// The stored status of PR `?1`, whatever the case of its URL: the row
/// spelled exactly so first. `prs_lower_id` answers it.
pub(crate) const FRESHEST: &str =
    "SELECT body FROM prs WHERE lower(id)=lower(?1) ORDER BY id=?1 DESC LIMIT 1";

static PR_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https://github\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/pull/(\d+)")
        .expect("PR URL pattern")
});
static PR_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\s(\[,;:])#(\d+)\b").expect("PR number pattern"));

static FETCHED: LazyLock<Mutex<HashMap<String, Checked>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone)]
struct Checked {
    at: DateTime<Utc>,
    record: Result<Value, String>,
}

/// The pull requests `text` names, as canonical URLs in order of first
/// mention: full PR URLs, and `#N` resolved against `repo`
/// (`https://github.com/owner/name`) when it is known.
pub fn mentions(text: &str, repo: Option<&str>) -> Vec<String> {
    let mut found: Vec<(usize, String)> = PR_URL
        .captures_iter(text)
        .filter_map(|caps| {
            let number: u64 = caps[3].parse().ok()?;
            Some((
                caps.get(0)?.start(),
                format!("https://github.com/{}/{}/pull/{number}", &caps[1], &caps[2]),
            ))
        })
        .collect();
    if let Some(repo) = repo.map(|repo| repo.trim_end_matches('/')) {
        found.extend(PR_NUMBER.captures_iter(text).filter_map(|caps| {
            let number = caps.get(1)?;
            let number: u64 = number.as_str().parse().ok()?;
            Some((caps.get(1)?.start(), format!("{repo}/pull/{number}")))
        }));
    }
    found.sort_by_key(|(at, _)| *at);
    let mut urls: Vec<String> = Vec::new();
    for (_, url) in found {
        if !urls.iter().any(|seen| seen.eq_ignore_ascii_case(&url)) {
            urls.push(url);
        }
    }
    urls
}

fn may_name_prs(text: &str) -> bool {
    text.contains("github.com/") || text.contains('#')
}

impl Store {
    /// The status block from River Pilot for the PRs `text` names, using the
    /// sender's repository for `#N`. Reads the freshest of the `prs` table
    /// and `prefetch`'s results; never touches the network.
    pub fn pr_report(&self, sender: &str, text: &str) -> Option<String> {
        if !may_name_prs(text) {
            return None;
        }
        let repo = match self.repo_url(sender) {
            Ok(repo) => repo,
            Err(error) => {
                debug!(%sender, error = format!("{error:#}"), "PR report without the sender's repository");
                None
            }
        };
        let urls = mentions(text, repo.as_deref());
        if urls.is_empty() {
            return None;
        }
        let now = Utc::now();
        let mut lines = vec![HEADER.to_owned()];
        for url in urls.iter().take(MAX_PRS) {
            let label = label(url, repo.as_deref());
            let line = match self.freshest(url) {
                Ok(Some(checked)) => match &checked.record {
                    Ok(record) => status_line(&label, record, now - checked.at),
                    Err(error) => format!("{label} · status unavailable: {error}"),
                },
                Ok(None) => format!("{label} · status unavailable: not read from GitHub yet"),
                Err(error) => format!(
                    "{label} · status unavailable: {}",
                    clip_error(&format!("{error:#}"))
                ),
            };
            lines.push(line);
        }
        if urls.len() > MAX_PRS {
            lines.push(format!("+{} more PRs not checked", urls.len() - MAX_PRS));
        }
        Some(lines.join("\n"))
    }

    /// The first `MAX_PRS` PRs `text` names whose freshest status is older
    /// than `FRESH` at `now`, or missing.
    pub fn stale_mentions(&self, sender: &str, text: &str, now: DateTime<Utc>) -> Vec<String> {
        if !may_name_prs(text) {
            return Vec::new();
        }
        let repo = self.repo_url(sender).ok().flatten();
        mentions(text, repo.as_deref())
            .into_iter()
            .take(MAX_PRS)
            .filter(
                |url| !matches!(self.freshest(url), Ok(Some(checked)) if now - checked.at <= FRESH),
            )
            .collect()
    }

    fn freshest(&self, url: &str) -> anyhow::Result<Option<Checked>> {
        let stored = rows(&self.conn, FRESHEST, [url])?.pop().and_then(|record| {
            let at = DateTime::parse_from_rfc3339(record["lastCheckedAt"].as_str()?).ok()?;
            Some(Checked {
                at: at.with_timezone(&Utc),
                record: Ok(record),
            })
        });
        let fetched = FETCHED.lock().get(&url.to_ascii_lowercase()).cloned();
        Ok(match (stored, fetched) {
            (Some(stored), Some(fetched)) if fetched.at > stored.at => Some(fetched),
            (Some(stored), _) => Some(stored),
            (None, fetched) => fetched,
        })
    }
}

/// Reads the status of the PRs `text` names whose cached status is stale,
/// waiting at most `FETCH_TIMEOUT` in total, so a following `pr_report`
/// reports fresh statuses or the reason they are missing.
pub async fn prefetch(core: &Core, sender: &str, text: &str) {
    let stale = core
        .state
        .store
        .lock()
        .stale_mentions(sender, text, Utc::now());
    if stale.is_empty() {
        return;
    }
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let place = tokio::time::timeout_at(deadline, crate::workflow::gh_place(core, sender)).await;
    let (_, cwd) = match place {
        Ok(Ok(place)) => place,
        Ok(Err(error)) => {
            remember(stale, Err(clip_error(&format!("{error:#}"))));
            return;
        }
        Err(_) => {
            remember(stale, Err(timed_out()));
            return;
        }
    };
    fetch(stale, deadline, |url| {
        let cwd = &cwd;
        async move {
            Ok(crate::pr_poller::pollers()
                .fresh(cwd, &url, Duration::from_secs(30))
                .await?
                .record())
        }
    })
    .await;
}

/// `prefetch` for `id`'s latest reply when a thread will receive it: a
/// thread caller's active request or a watcher.
pub async fn prefetch_reply(core: &Core, id: &str) {
    let reply = {
        let store = core.state.store.lock();
        let reported = store
            .watchers(id)
            .is_ok_and(|watchers| !watchers.is_empty())
            || store
                .requests(id, RequestState::Active)
                .is_ok_and(|requests| {
                    requests
                        .iter()
                        .any(|request| matches!(request.caller, Caller::Thread { .. }))
                });
        if !reported {
            return;
        }
        match store.latest_text(id, &["assistant"]) {
            Ok(reply) => reply,
            Err(error) => {
                debug!(thread = %id, error = format!("{error:#}"), "reading the reply to report PR status");
                None
            }
        }
    };
    if let Some(reply) = reply {
        prefetch(core, id, &reply).await;
    }
}

/// Reads every URL with `read` concurrently until `deadline` and remembers
/// each record or error for `pr_report`.
pub async fn fetch<F, Fut>(urls: Vec<String>, deadline: Instant, read: F)
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = anyhow::Result<Value>>,
{
    let reads = urls.into_iter().map(|url| {
        let read = read(url.clone());
        async move {
            let record = match tokio::time::timeout_at(deadline, read).await {
                Ok(Ok(record)) => Ok(record),
                Ok(Err(error)) => Err(clip_error(&format!("{error:#}"))),
                Err(_) => Err(timed_out()),
            };
            (url, record)
        }
    });
    let read = futures_util::future::join_all(reads).await;
    let now = Utc::now();
    let mut fetched = FETCHED.lock();
    fetched.retain(|_, checked| now - checked.at < KEEP);
    for (url, record) in read {
        fetched.insert(url.to_ascii_lowercase(), Checked { at: now, record });
    }
}

fn remember(urls: Vec<String>, record: Result<Value, String>) {
    let now = Utc::now();
    let mut fetched = FETCHED.lock();
    for url in urls {
        fetched.insert(
            url.to_ascii_lowercase(),
            Checked {
                at: now,
                record: record.clone(),
            },
        );
    }
}

fn timed_out() -> String {
    format!("GitHub did not answer within {}s", FETCH_TIMEOUT.as_secs())
}

fn clip_error(error: &str) -> String {
    let line = error
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(error)
        .trim();
    clip(line, ERROR_CHARS)
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn label(url: &str, repo: Option<&str>) -> String {
    let (base, number) = url.rsplit_once("/pull/").unwrap_or((url, ""));
    if repo.is_some_and(|repo| repo.trim_end_matches('/').eq_ignore_ascii_case(base)) {
        format!("PR #{number}")
    } else {
        let path = base.strip_prefix("https://github.com/").unwrap_or(base);
        format!("PR {path}#{number}")
    }
}

/// One PR's line from a `pr::Snapshot::record`, such as
/// `PR #185 · 21 passed · 1 failed (River Pilot / macOS build) · 0 pending ·
/// review required · CONFLICTING · head 7b92a94`.
/// A queued PR shows `in merge queue (position N)` in place of `mergeable`.
pub fn status_line(label: &str, record: &Value, age: TimeDelta) -> String {
    let text = |key: &str| record[key].as_str().unwrap_or_default();
    let mut parts = vec![label.to_owned()];
    let state = text("state");
    if !state.is_empty() && state != "OPEN" {
        parts.push(state.to_owned());
    }
    if record["isDraft"].as_bool().unwrap_or(false) {
        parts.push("draft".to_owned());
    }
    if state.is_empty() || state == "OPEN" {
        let checks = record["checkDetails"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let count =
            |wanted: &'static str| checks.iter().filter(move |check| check["state"] == wanted);
        parts.push(format!("{} passed", count("passed").count()));
        let failed: Vec<&str> = count("failed")
            .map(|check| check["name"].as_str().unwrap_or("check"))
            .collect();
        parts.push(if failed.is_empty() {
            "0 failed".to_owned()
        } else {
            format!(
                "{} failed ({})",
                failed.len(),
                clip(&failed.join(", "), FAILED_NAMES)
            )
        });
        parts.push(format!("{} pending", count("pending").count()));
        let decision = text("reviewDecision");
        if !decision.is_empty() {
            parts.push(decision.to_lowercase().replace('_', " "));
        }
        let queue = serde_json::from_value::<MergeQueue>(record["mergeQueue"].clone()).ok();
        let mergeable = text("mergeable");
        match queue {
            Some(MergeQueue::Queued { position, .. }) => parts.push(match position {
                Some(position) => format!("in merge queue (position {position})"),
                None => "in merge queue".to_owned(),
            }),
            ejected => {
                if !mergeable.is_empty() {
                    parts.push(mergeable.to_owned());
                }
                if let Some(ejected) = ejected {
                    parts.push(ejected.label());
                }
                if record["autoMerge"].is_object() {
                    parts.push("auto-merge armed".to_owned());
                }
            }
        }
    }
    let head = text("headRefOid");
    if !head.is_empty() {
        parts.push(format!("head {}", head.get(..7).unwrap_or(head)));
    }
    if age > FRESH {
        parts.push(format!("checked {} ago", ago(age)));
    }
    parts.join(" · ")
}

fn ago(age: TimeDelta) -> String {
    match age.num_seconds() {
        seconds if seconds < 120 => format!("{seconds}s"),
        seconds if seconds < 7200 => format!("{}m", seconds / 60),
        seconds => format!("{}h", seconds / 3600),
    }
}
