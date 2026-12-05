use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use anyhow::{Result, bail};
use chrono::{TimeDelta, Utc};
use rusqlite::params;
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;

use crate::{
    delegation::{Caller, PeerKind, WatchScope},
    model::{RuntimeEvent, Status, Workspace},
    pr_report::{HEADER, MAX_PRS, fetch, mentions, status_line},
    store::Store,
};

const REPO: &str = "https://github.com/acme/widgets";

fn thread(store: &mut Store, repo: Option<&str>) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    let cwd = format!("/tmp/{id}");
    store.create(
        &id,
        "Task",
        Workspace {
            cwd: cwd.clone(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    if let Some(repo) = repo {
        store.conn.execute(
            "INSERT INTO repo_urls VALUES(?1,json_object('checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'),'url',?2))",
            params![json!([Value::Null, cwd]).to_string(), repo],
        )?;
    }
    Ok(id)
}

fn record(url: &str, number: u64) -> Value {
    json!({
        "id": url,
        "url": url,
        "number": number,
        "state": "OPEN",
        "isDraft": false,
        "headRefOid": "7b92a94c0ffee",
        "reviewDecision": "REVIEW_REQUIRED",
        "mergeable": "CONFLICTING",
        "checkDetails": [
            {"name": "River Pilot / macOS build", "state": "failed", "link": ""},
            {"name": "lint", "state": "passed", "link": ""},
            {"name": "test", "state": "passed", "link": ""},
            {"name": "e2e", "state": "pending", "link": ""},
            {"name": "docs", "state": "skipped", "link": ""},
        ],
    })
}

fn store_pr(store: &mut Store, owner: &str, url: &str, seconds_ago: i64) -> Result<()> {
    store.save_pr(owner, record(url, 1))?;
    store.conn.execute(
        "UPDATE prs SET body=json_set(body,'$.lastCheckedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now',?2)) WHERE id=?1",
        params![url, format!("-{seconds_ago} seconds")],
    )?;
    Ok(())
}

fn unique_repo() -> String {
    format!("https://github.com/acme/r{}", Uuid::new_v4().simple())
}

#[test]
fn mentions_extract_urls_and_numbers_in_order_without_duplicates() {
    let text = "Opened https://github.com/acme/widgets/pull/185/files, then #186 (and #185 again). \
        See https://github.com/other/thing/pull/7#discussion_r1 and issue anchors like x#5 or #12a.";
    assert_eq!(
        mentions(text, Some(REPO)),
        vec![
            "https://github.com/acme/widgets/pull/185",
            "https://github.com/acme/widgets/pull/186",
            "https://github.com/other/thing/pull/7",
        ]
    );
    assert_eq!(
        mentions("#186 only", None),
        Vec::<String>::new(),
        "#N needs the sender's repository"
    );
    assert_eq!(
        mentions("#9 at start", Some(REPO)),
        vec![format!("{REPO}/pull/9")]
    );
}

#[test]
fn status_line_reports_checks_reviews_and_head() {
    let line = status_line("PR #185", &record("u", 185), TimeDelta::seconds(5));
    assert_eq!(
        line,
        "PR #185 · 2 passed · 1 failed (River Pilot / macOS build) · 1 pending · review required · CONFLICTING · head 7b92a94"
    );
    let stale = status_line("PR #185", &record("u", 185), TimeDelta::minutes(5));
    assert!(stale.ends_with("· checked 5m ago"), "{stale}");
    let mut queued = record("u", 1);
    queued["mergeable"] = json!("MERGEABLE");
    queued["mergeQueue"] = json!({"state":"queued","position":2,"entryState":"QUEUED","enqueuedAt":"2026-10-28T16:00:00Z"});
    let line = status_line("PR #1", &queued, TimeDelta::zero());
    assert!(
        line.ends_with("review required · in merge queue (position 2) · head 7b92a94"),
        "{line}"
    );
    queued["mergeQueue"] =
        json!({"state":"ejected","reason":"failed_checks","at":"2026-10-28T16:05:00Z"});
    let line = status_line("PR #1", &queued, TimeDelta::zero());
    assert!(
        line.ends_with("MERGEABLE · removed from merge queue (failed checks) · head 7b92a94"),
        "{line}"
    );
    queued["mergeQueue"] = Value::Null;
    queued["autoMerge"] =
        json!({"enabledAt":"2026-10-28T16:00:00Z","enabledBy":"ada","mergeMethod":"SQUASH"});
    let line = status_line("PR #1", &queued, TimeDelta::zero());
    assert!(
        line.ends_with("MERGEABLE · auto-merge armed · head 7b92a94"),
        "{line}"
    );
    let mut merged = record("u", 1);
    merged["state"] = json!("MERGED");
    assert_eq!(
        status_line("PR #1", &merged, TimeDelta::zero()),
        "PR #1 · MERGED · head 7b92a94"
    );
}

#[test]
fn report_uses_the_cached_record_and_caps_the_list() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let repo = unique_repo();
    let sender = thread(&mut store, Some(&repo))?;
    store_pr(&mut store, &sender, &format!("{repo}/pull/1"), 5)?;
    let text = (1..=MAX_PRS + 2)
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    let report = store.pr_report(&sender, &text).unwrap();
    let lines: Vec<&str> = report.lines().collect();
    assert_eq!(lines[0], HEADER);
    assert_eq!(lines.len(), 1 + MAX_PRS + 1);
    assert!(
        lines[1].starts_with("PR #1 · 2 passed · 1 failed"),
        "{}",
        lines[1]
    );
    assert!(!lines[1].contains("checked"), "{}", lines[1]);
    assert_eq!(
        lines[2],
        "PR #2 · status unavailable: not read from GitHub yet"
    );
    assert_eq!(lines[MAX_PRS + 1], "+2 more PRs not checked");
    assert_eq!(store.pr_report(&sender, "No PRs here."), None);
    Ok(())
}

#[tokio::test]
async fn stale_records_are_fetched_and_fresh_ones_are_not() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let repo = unique_repo();
    let sender = thread(&mut store, Some(&repo))?;
    let fresh = format!("{repo}/pull/1");
    let stale = format!("{repo}/pull/2");
    store_pr(&mut store, &sender, &fresh, 5)?;
    store_pr(&mut store, &sender, &stale, 600)?;
    let text = "#1 and #2";
    assert!(
        store
            .pr_report(&sender, text)
            .unwrap()
            .contains("· checked 10m ago")
    );
    let urls = store.stale_mentions(&sender, text, Utc::now());
    assert_eq!(urls, vec![stale.clone()]);
    let reads = AtomicUsize::new(0);
    fetch(urls, Instant::now() + Duration::from_secs(5), |url| {
        reads.fetch_add(1, Ordering::SeqCst);
        async move {
            let mut record = record(&url, 2);
            record["mergeable"] = json!("MERGEABLE");
            Ok(record)
        }
    })
    .await;
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let report = store.pr_report(&sender, text).unwrap();
    let lines: Vec<&str> = report.lines().collect();
    assert!(lines[2].starts_with("PR #2 ·"), "{report}");
    assert!(lines[2].contains("MERGEABLE"), "{report}");
    assert!(!lines[2].contains("checked"), "{report}");
    assert!(store.stale_mentions(&sender, text, Utc::now()).is_empty());
    Ok(())
}

#[tokio::test]
async fn a_slow_or_failed_fetch_reports_why_status_is_unavailable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let repo = unique_repo();
    let sender = thread(&mut store, Some(&repo))?;
    let started = Instant::now();
    fetch(
        vec![format!("{repo}/pull/1"), format!("{repo}/pull/2")],
        started + Duration::from_millis(50),
        |url| async move {
            if url.ends_with("/1") {
                std::future::pending::<()>().await;
            }
            bail!("gh: Could not resolve to a PullRequest\nmore detail")
        },
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(2));
    let report = store.pr_report(&sender, "#1 #2").unwrap();
    let lines: Vec<&str> = report.lines().collect();
    assert_eq!(
        lines[1],
        "PR #1 · status unavailable: GitHub did not answer within 4s"
    );
    assert_eq!(
        lines[2],
        "PR #2 · status unavailable: gh: Could not resolve to a PullRequest"
    );
    Ok(())
}

#[test]
fn a_result_naming_a_pr_arrives_with_the_status_block() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let repo = unique_repo();
    let parent = thread(&mut store, None)?;
    let child = thread(&mut store, Some(&repo))?;
    let url = format!("{repo}/pull/185");
    store_pr(&mut store, &child, &url, 5)?;
    let watcher = thread(&mut store, None)?;
    store.subscribe(&watcher, WatchScope::Thread, Some(&child))?;
    let (message, _) = store.enqueue_request(
        &child,
        "Ship it".into(),
        Vec::new(),
        Vec::new(),
        Caller::Thread {
            thread: parent.clone(),
        },
        None,
    )?;
    store.event(&json!({"kind":"modelItem","threadId":child,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Ship it"}]}}))?;
    store.event(&json!({"kind":"status","threadId":child,"status":"running","turn":true}))?;
    let reply = "PR #185 is green.";
    store.event(&json!({"kind":"item","threadId":child,"item":{"id":"final","threadId":child,"kind":"assistant","state":"complete","text":reply}}))?;
    let previous = store.thread(&child)?.status;
    store.event(&json!({"kind":"status","threadId":child,"status":"idle"}))?;
    let idle = RuntimeEvent::Status {
        status: Status::Idle,
        turn: false,
        failed_on: None,
    };
    let digests = store.watch_event(&child, previous, &idle)?;
    assert_eq!(digests.len(), 1);
    let (events, item) = store.take_peers(&parent, None)?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, PeerKind::Result);
    assert_eq!(events[0].text, reply);
    let block = events[0].pr_status.as_deref().unwrap();
    assert!(block.starts_with(HEADER), "{block}");
    assert!(block.contains("PR #185 · 2 passed · 1 failed"), "{block}");
    assert!(serde_json::to_string(&item)?.contains("prStatus"));
    let page = store.transcript_page(&parent, None)?;
    let delivered = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == events[0].id)
        .unwrap();
    assert_eq!(delivered["text"], reply);
    assert_eq!(delivered["peer"]["prStatus"], block);
    let (digests, _) = store.take_peers(&watcher, None)?;
    assert_eq!(digests.len(), 1);
    assert_eq!(digests[0].kind, PeerKind::Watch);
    assert_eq!(digests[0].pr_status.as_deref(), Some(block));
    Ok(())
}
