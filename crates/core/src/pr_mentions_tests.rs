use std::path::PathBuf;

use anyhow::Result;
use chrono::{Duration, Utc};
use serde_json::{Value, json};

use crate::{
    link::{self, Lane},
    model::Workspace,
    pr_mentions::{
        CachedPreview, build_snippet, extract_peer_pr_status, extract_prose_prs, is_not_a_pr_error,
    },
    pr_report::{Known, PrContext},
    session::Request,
    store::Store,
};

fn setup_thread(store: &mut Store, title: &str, repo_url: Option<&str>) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let cwd = format!("/tmp/work-{id}");
    store.create(
        &id,
        title,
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
    if let Some(url) = repo_url {
        store.claim_stale_repos(Some(&cwd))?;
        store.record_repo_lookups(&[(cwd, Ok(url.to_owned()))])?;
    }
    Ok(id)
}

fn add_item(
    store: &mut Store,
    thread_id: &str,
    id: &str,
    kind: &str,
    text: &str,
    at: &str,
) -> Result<()> {
    store.event(&json!({
        "threadId": thread_id,
        "kind": "item",
        "item": {
            "id": id,
            "threadId": thread_id,
            "kind": kind,
            "text": text,
            "state": "complete",
            "at": at,
        }
    }))?;
    Ok(())
}

/// Runs `pr_mentions::extract_prose_prs` against every case in the shared cross-language
/// `apps/desktop/tests/fixtures/pr-references.json` fixture suite, proving 100% parity
/// with chat links (`src/prLinks.ts`) and `pr_report::mentions`.
#[test]
fn shared_pr_reference_fixtures_match_chat_and_pr_report() -> Result<()> {
    let path = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?)
        .join("../../apps/desktop/tests/fixtures/pr-references.json");
    let fixtures: Value = serde_json::from_str(&fs_err::read_to_string(path)?)?;
    let strings = |value: &Value| {
        value.as_array().map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
    };
    let cases = fixtures["cases"].as_array().expect("fixture cases array");
    assert!(cases.len() >= 20, "{} cases", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap_or("unnamed");
        let text = case["text"].as_str().expect("case text");
        let known = Known {
            workspace: fixtures["workspace"].as_str().map(str::to_owned),
            prs: strings(&case["prs"]).map_or(PrContext::Unknown, PrContext::Known),
            listed: strings(&case["listed"]),
        };
        let expected = strings(&case["expected"]).expect("expected array");
        let actual: Vec<String> = extract_prose_prs(text, &known)
            .into_iter()
            .map(|pr| pr.url)
            .collect();
        assert_eq!(actual, expected, "fixture `{name}` diverged");
    }
    Ok(())
}

#[test]
fn bare_numbers_resolve_against_attached_and_via_prs_and_suppress_duplicates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let parent = setup_thread(
        &mut store,
        "parent",
        Some("https://github.com/acme/widgets"),
    )?;
    let child = setup_thread(&mut store, "child", Some("https://github.com/acme/widgets"))?;

    // Parent owns hardware#1137 attached via `child`.
    store.save_pr(
        &parent,
        json!({
            "id": "https://github.com/acme/hardware/pull/1137",
            "url": "https://github.com/acme/hardware/pull/1137",
            "number": 1137,
            "title": "Fix hardware clock gating",
            "state": "MERGED",
            "isDraft": false,
            "headRefName": "hw/clk",
            "baseRefName": "main",
            "checks": "passed",
            "via": child,
            "lastCheckedAt": Utc::now().to_rfc3339(),
        }),
    )?;

    // Mentioning bare `#1137` in `child` (whose workspace is `acme/widgets`) must resolve via
    // `Store::pr_context` (`via` attachment) to `acme/hardware/pull/1137`, NOT `acme/widgets/pull/1137`.
    add_item(
        &mut store,
        &child,
        "m1",
        "assistant",
        "#1137 merged cleanly.",
        "2026-12-09T20:00:00Z",
    )?;
    let child_reply = store.thread_prs_with_context(
        &child,
        15,
        Some("https://github.com/acme/widgets".into()),
        Some(&[]),
    )?;
    let child_urls: Vec<&str> = child_reply
        .mentioned
        .iter()
        .map(|e| e.url.as_str())
        .collect();
    assert_eq!(
        child_urls,
        vec!["https://github.com/acme/hardware/pull/1137"]
    );

    // Duplicate number `#1137` attached across two different repositories must be suppressed.
    let dup_known = Known {
        workspace: Some("https://github.com/acme/widgets".into()),
        prs: PrContext::Known(vec![
            "https://github.com/acme/hardware/pull/1137".into(),
            "https://github.com/acme/infra/pull/1137".into(),
        ]),
        listed: Some(vec![]),
    };
    assert!(
        extract_prose_prs("#1137 merged", &dup_known).is_empty(),
        "ambiguous duplicate attached PR number must not resolve"
    );
    Ok(())
}

#[test]
fn unknown_listed_state_suppresses_word_refs_while_empty_and_known_lists_resolve() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let ws = "https://github.com/unlisted-org-test/webapp";
    let tid = setup_thread(&mut store, "listed-state", Some(ws))?;
    add_item(
        &mut store,
        &tid,
        "m1",
        "assistant",
        "hardware #130 is ready.",
        "2026-12-09T20:00:00Z",
    )?;

    // Cold/failed listing (`listed = None`, owner not cached): `hardware` might be a repo,
    // so `hardware #130` is suppressed rather than falling back to workspace `webapp#130`.
    let cold = store.thread_prs_with_context(&tid, 15, Some(ws.into()), None)?;
    assert!(
        cold.mentioned.is_empty(),
        "cold/failed repository list must suppress `hardware #130`: {:?}",
        cold.mentioned
    );

    // Explicitly empty listing (`listed = Some(&[])`): confirms `hardware` is not a repo,
    // so `hardware #130` resolves to the workspace.
    let empty = store.thread_prs_with_context(&tid, 15, Some(ws.into()), Some(&[]))?;
    assert_eq!(
        empty
            .mentioned
            .iter()
            .map(|e| e.url.as_str())
            .collect::<Vec<_>>(),
        vec!["https://github.com/unlisted-org-test/webapp/pull/130"]
    );

    // Populated listing (`listed = Some(["https://github.com/unlisted-org-test/hardware"])`):
    // resolves `hardware #130` to the listed repository.
    let populated = store.thread_prs_with_context(
        &tid,
        15,
        Some(ws.into()),
        Some(&["https://github.com/unlisted-org-test/hardware".into()]),
    )?;
    assert_eq!(
        populated
            .mentioned
            .iter()
            .map(|e| e.url.as_str())
            .collect::<Vec<_>>(),
        vec!["https://github.com/unlisted-org-test/hardware/pull/130"]
    );
    Ok(())
}

#[test]
fn cross_paragraph_foreign_repo_ambiguity_and_sentence_punctuation_match_chat() {
    let known = Known {
        workspace: Some("https://github.com/acme/webapp".into()),
        prs: PrContext::Known(vec!["https://github.com/acme/infra/pull/1".into()]),
        listed: Some(vec![]),
    };
    // Foreign repo in first paragraph keeps bare `#9` in second paragraph ambiguous too.
    assert!(
        extract_prose_prs(
            "Working in other-org/webapp: #8 is ready.\n\nNext: #9.",
            &known
        )
        .is_empty()
    );
    // Code spans never name repositories in prose (`only_prose_names_a_pr_or_a_repository`),
    // so `#8` outside the code span resolves to the workspace.
    assert_eq!(
        extract_prose_prs("Working in `other/project`: #8 is ready.", &known)
            .into_iter()
            .map(|p| p.url)
            .collect::<Vec<_>>(),
        vec!["https://github.com/acme/webapp/pull/8"]
    );
    // Sentence-ending known foreign repo (`infra.`) suppresses bare `#42`.
    assert!(extract_prose_prs("Changes are in infra. Ready #42.", &known).is_empty());
    // Trailing period in canonical workspace repo (`service.`) and explicit PR URL preserved.
    let dot_known = Known {
        workspace: Some("https://github.com/acme/service.".into()),
        prs: PrContext::Known(vec![]),
        listed: Some(vec![]),
    };
    assert_eq!(
        extract_prose_prs("Ready #12", &dot_known)
            .into_iter()
            .map(|p| p.url)
            .collect::<Vec<_>>(),
        vec!["https://github.com/acme/service./pull/12"]
    );
    assert_eq!(
        extract_prose_prs("Check https://github.com/acme/service./pull/12", &dot_known)
            .into_iter()
            .map(|p| p.url)
            .collect::<Vec<_>>(),
        vec!["https://github.com/acme/service./pull/12"]
    );
}

#[test]
fn long_urls_and_non_ascii_text_never_panic_during_extraction_or_snippet_building() -> Result<()> {
    let long_url = format!(
        "https://github.com/acme/app/pull/418/commits/{}#diff-{}",
        "a".repeat(40),
        "b".repeat(120)
    );
    assert!(long_url.len() > 200);
    let text = format!(
        "日本語のテスト確認：これは非常に長いPRリンクです {long_url} 修正済みのブランチ検証🚀"
    );
    let known = Known {
        workspace: Some("https://github.com/acme/app".into()),
        prs: PrContext::Known(vec![]),
        listed: Some(vec![]),
    };
    let prs = extract_prose_prs(&text, &known);
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0].url, "https://github.com/acme/app/pull/418");

    // Test both canonical span and an artificially huge (>200 byte) span directly in build_snippet.
    let s1 = build_snippet(&text, prs[0].start, prs[0].end);
    let s2 = build_snippet(&text, prs[0].start, prs[0].start + long_url.len());
    let s3 = build_snippet(&text, 0, text.len());
    assert!(!s1.is_empty());
    assert!(!s2.is_empty());
    assert!(!s3.is_empty());

    // End-to-end Store::thread_prs with long URL + non-ASCII PR title and branch name.
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = setup_thread(
        &mut store,
        "utf8-long-url",
        Some("https://github.com/acme/app"),
    )?;
    store.write_pr_preview_cache(
        "https://github.com/acme/app/pull/418",
        "pr",
        &json!({
            "id": "https://github.com/acme/app/pull/418",
            "url": "https://github.com/acme/app/pull/418",
            "number": 418,
            "title": "日本語タイトル：WAL同期の最適化🚀",
            "state": "OPEN",
            "isDraft": false,
            "headRefName": "feat/日本語-ブランチ",
            "baseRefName": "main",
            "checks": "passed",
        }),
        &Utc::now().to_rfc3339(),
    )?;
    add_item(
        &mut store,
        &tid,
        "m1",
        "assistant",
        &text,
        "2026-12-09T20:00:00Z",
    )?;
    let reply = store.thread_prs(&tid, 15)?;
    assert_eq!(reply.mentioned.len(), 1);
    assert_eq!(reply.mentioned[0].number, 418);
    assert_eq!(
        reply.mentioned[0].pr.as_ref().unwrap()["title"],
        "日本語タイトル：WAL同期の最適化🚀"
    );
    assert!(!reply.mentioned[0].mentions[0].snippet.is_empty());
    Ok(())
}

#[test]
fn peer_pr_status_extractor_parses_verified_lines_and_skips_unavailable() {
    let status = "\
PR status from River Pilot, read from GitHub (not the sender's words):
PR acme/app#501 · MERGED · head 1234567
PR acme/infra#92 · draft · 4 passed · 0 failed · 0 pending · head 89abcde
PR org/repo#101 · status unavailable: not found
+1 more PRs not checked";
    let parsed = extract_peer_pr_status(status);
    let urls: Vec<&str> = parsed.iter().map(|pr| pr.url.as_str()).collect();
    assert_eq!(
        urls,
        vec![
            "https://github.com/acme/app/pull/501",
            "https://github.com/acme/infra/pull/92",
        ]
    );
    assert!(!parsed[0].is_open && !parsed[0].is_closed);
    assert!(parsed[1].is_open && !parsed[1].is_closed);

    // Truncated URLs ending in Unicode or ASCII ellipsis must never fabricate shorter PR numbers.
    let known = Known {
        workspace: Some("https://github.com/acme/app".into()),
        prs: PrContext::Known(vec![]),
        listed: Some(vec![]),
    };
    assert!(
        extract_prose_prs(
            "Truncated https://github.com/acme/app/pull/30… and https://github.com/acme/app/pull/40...",
            &known
        )
        .is_empty(),
        "ellipsis-truncated PR URLs must not fabricate shorter PR numbers"
    );
}

#[test]
fn thread_prs_separates_owned_and_mentioned_skips_tools_and_uses_lean_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = setup_thread(
        &mut store,
        "main-thread",
        Some("https://github.com/acme/app"),
    )?;
    let other_tid = setup_thread(
        &mut store,
        "worker-thread",
        Some("https://github.com/acme/app"),
    )?;

    // Owned by main-thread (with passed + failing checks to verify lean filtering)
    store.save_pr(
        &tid,
        json!({
            "id": "https://github.com/acme/app/pull/418",
            "url": "https://github.com/acme/app/pull/418",
            "number": 418,
            "title": "Enable WAL synchronous=NORMAL",
            "state": "OPEN",
            "isDraft": false,
            "headRefName": "rp/wal",
            "baseRefName": "main",
            "checks": "failed",
            "checkDetails": [
                {"name": "unit", "state": "passed", "link": "https://github.com/acme/app/actions/runs/1"},
                {"name": "lint", "state": "failed", "link": "https://github.com/acme/app/actions/runs/2"}
            ],
            "reviewDecision": "APPROVED",
            "mergeable": "MERGEABLE",
            "lastCheckedAt": Utc::now().to_rfc3339(),
        }),
    )?;

    // Owned by ANOTHER thread (must stay owned=false for main-thread, while reusing status!)
    store.save_pr(
        &other_tid,
        json!({
            "id": "https://github.com/acme/app/pull/412",
            "url": "https://github.com/acme/app/pull/412",
            "number": 412,
            "title": "Persist deferred replica cursors",
            "state": "MERGED",
            "isDraft": false,
            "headRefName": "rp/cursors",
            "baseRefName": "main",
            "checks": "passed",
            "reviewDecision": "APPROVED",
            "mergeable": "UNKNOWN",
            "mergedAt": Utc::now().to_rfc3339(),
            "lastCheckedAt": Utc::now().to_rfc3339(),
        }),
    )?;

    // Seed preview cache: one fresh closed PR (5m old), one stale open PR, one confirmed non-PR issue
    let now = Utc::now();
    store.write_pr_preview_cache(
        "https://github.com/acme/app/pull/405",
        "pr",
        &json!({
            "id": "https://github.com/acme/app/pull/405",
            "url": "https://github.com/acme/app/pull/405",
            "number": 405,
            "title": "Superseded prototype",
            "state": "CLOSED",
            "isDraft": false,
            "headRefName": "rp/proto",
            "baseRefName": "main",
            "checks": "none",
        }),
        &(now - Duration::minutes(5)).to_rfc3339(),
    )?;
    store.write_pr_preview_cache(
        "https://github.com/acme/infra/pull/92",
        "pr",
        &json!({
            "id": "https://github.com/acme/infra/pull/92",
            "url": "https://github.com/acme/infra/pull/92",
            "number": 92,
            "title": "Soak PVC mount",
            "state": "OPEN",
            "isDraft": false,
            "headRefName": "infra/pvc",
            "baseRefName": "main",
            "checks": "pending",
        }),
        &(now - Duration::minutes(5)).to_rfc3339(),
    )?;
    store.write_pr_preview_cache(
        "https://github.com/acme/app/pull/700",
        "not_pr",
        &json!({}),
        &now.to_rfc3339(),
    )?;

    add_item(
        &mut store,
        &tid,
        "m1",
        "user",
        "Check #405 and issue #700.",
        "2026-12-09T20:00:00Z",
    )?;
    add_item(
        &mut store,
        &tid,
        "m2",
        "assistant",
        "Reviewed #418 and #412.",
        "2026-12-09T20:05:00Z",
    )?;
    add_item(
        &mut store,
        &tid,
        "m3",
        "assistant",
        "Checking #418 again before merge.",
        "2026-12-09T20:08:00Z",
    )?;
    add_item(
        &mut store,
        &tid,
        "m4",
        "assistant",
        "Also watching acme/infra#92.",
        "2026-12-09T20:10:00Z",
    )?;
    // Tool outputs (both non-PR tools and bash/gh tools) must NOT pollute mentioned PRs.
    store.event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "t-noise",
            "threadId": tid,
            "kind": "tool",
            "state": "complete",
            "at": "2026-12-09T20:11:00Z",
            "tool": {
                "name": "read_activity",
                "arguments": "{\"from\":\"2026-12-09T00:00:00Z\"}",
                "output": "Merged https://github.com/acme/app/pull/888",
            }
        }
    }))?;
    store.event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "t1",
            "threadId": tid,
            "kind": "tool",
            "state": "complete",
            "at": "2026-12-09T20:12:00Z",
            "tool": {
                "name": "bash",
                "arguments": "{\"command\":\"gh pr view\"}",
                "output": "Opened https://github.com/acme/app/pull/510\nerror #999",
            }
        }
    }))?;
    // A prose mention of an uncached PR (#511) IS captured.
    add_item(
        &mut store,
        &tid,
        "m5",
        "assistant",
        "Also opened https://github.com/acme/app/pull/511.",
        "2026-12-09T20:13:00Z",
    )?;

    let reply = store.thread_prs_with_context(
        &tid,
        3,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
    )?;
    assert_eq!(reply.owned.len(), 1);
    assert_eq!(reply.owned[0].number, 418);
    assert!(reply.owned[0].owned);
    assert_eq!(reply.owned[0].mention_count, 2);
    assert_eq!(reply.owned[0].mentions[0].item_id, "m3");
    // Lean checkDetails keeps only failing/pending checks.
    assert_eq!(
        reply.owned[0].pr.as_ref().unwrap()["checkDetails"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // #700 (not_pr), #888 (read_activity), #510/#999 (bash tool output) excluded; 4 unique prose PRs total.
    assert_eq!(reply.total_mentioned, 4);
    assert!(reply.has_more);
    assert_eq!(reply.mentioned.len(), 3);

    // Structural ranking: OPEN infra#92 (m4) -> uncached #511 (m5) -> MERGED #412 (m2) -> (CLOSED #405 truncated by limit=3)
    assert_eq!(reply.mentioned[0].number, 92);
    assert_eq!(reply.mentioned[0].owner, "acme");
    assert_eq!(reply.mentioned[0].repo, "infra");
    assert!(reply.mentioned[0].pr.is_some());
    assert!(
        reply.mentioned[0].needs_refresh,
        "5m-old OPEN preview should need refresh"
    );

    assert_eq!(reply.mentioned[1].number, 511);
    assert!(!reply.mentioned[1].owned);
    assert!(reply.mentioned[1].pr.is_none());
    assert!(reply.mentioned[1].needs_refresh);

    assert_eq!(reply.mentioned[2].number, 412);
    assert!(
        !reply.mentioned[2].owned,
        "PR owned by another thread must stay owned=false"
    );
    assert!(
        reply.mentioned[2].pr.is_some(),
        "should reuse read-only status from other thread's prs row"
    );
    assert!(
        !reply.mentioned[2].needs_refresh,
        "MERGED PR stays fresh for 24h"
    );

    let all = store.thread_prs_with_context(
        &tid,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
    )?;
    assert!(!all.has_more);
    assert_eq!(all.mentioned.len(), 4);
    assert_eq!(all.mentioned[3].number, 405);
    assert!(
        !all.mentioned[3].needs_refresh,
        "5m-old CLOSED preview stays fresh within 10m TTL"
    );

    // Strict ownership invariant: `prs` table for main-thread STILL contains only #418.
    let owned_after = store.prs(&tid)?;
    assert_eq!(owned_after.len(), 1);
    assert_eq!(owned_after[0]["number"], 418);
    Ok(())
}

#[test]
fn cached_preview_freshness_respects_state_ttls_and_future_skew() {
    let now = Utc::now();
    let fresh_open = CachedPreview {
        kind: "pr".into(),
        body: json!({"state": "OPEN"}),
        checked_at: (now - Duration::seconds(30)).to_rfc3339(),
    };
    let stale_open = CachedPreview {
        kind: "pr".into(),
        body: json!({"state": "OPEN"}),
        checked_at: (now - Duration::seconds(90)).to_rfc3339(),
    };
    let fresh_closed = CachedPreview {
        kind: "pr".into(),
        body: json!({"state": "CLOSED"}),
        checked_at: (now - Duration::minutes(5)).to_rfc3339(),
    };
    let stale_closed = CachedPreview {
        kind: "pr".into(),
        body: json!({"state": "CLOSED"}),
        checked_at: (now - Duration::minutes(20)).to_rfc3339(),
    };
    let fresh_merged = CachedPreview {
        kind: "pr".into(),
        body: json!({"state": "MERGED"}),
        checked_at: (now - Duration::hours(12)).to_rfc3339(),
    };
    let stale_merged = CachedPreview {
        kind: "pr".into(),
        body: json!({"state": "MERGED"}),
        checked_at: (now - Duration::hours(30)).to_rfc3339(),
    };
    let fresh_not_pr = CachedPreview {
        kind: "not_pr".into(),
        body: json!({}),
        checked_at: (now - Duration::minutes(15)).to_rfc3339(),
    };
    let stale_not_pr = CachedPreview {
        kind: "not_pr".into(),
        body: json!({}),
        checked_at: (now - Duration::minutes(45)).to_rfc3339(),
    };
    let far_future = CachedPreview {
        kind: "pr".into(),
        body: json!({"state": "MERGED"}),
        checked_at: (now + Duration::hours(2)).to_rfc3339(),
    };

    assert!(fresh_open.is_fresh(now));
    assert!(!stale_open.is_fresh(now));
    assert!(fresh_closed.is_fresh(now));
    assert!(!stale_closed.is_fresh(now));
    assert!(fresh_merged.is_fresh(now));
    assert!(!stale_merged.is_fresh(now));
    assert!(fresh_not_pr.is_fresh(now));
    assert!(!stale_not_pr.is_fresh(now));
    assert!(!far_future.is_fresh(now));
}

#[test]
fn not_a_pr_error_classifier_distinguishes_missing_pr_from_transient_errors() {
    assert!(is_not_a_pr_error(&anyhow::anyhow!(
        "GitHub returned no pull request for https://github.com/acme/repo/pull/7"
    )));
    assert!(is_not_a_pr_error(&anyhow::anyhow!(
        "gh: Could not resolve to a PullRequest with the number of 7."
    )));
    assert!(!is_not_a_pr_error(&anyhow::anyhow!(
        "API rate limit exceeded for user"
    )));
    assert!(!is_not_a_pr_error(&anyhow::anyhow!("connection timed out")));
}

#[tokio::test]
async fn peer_fallback_uses_owner_repo_url_when_connected_and_declines_local_cache_when_offline()
-> Result<()> {
    use crate::{
        action::Actor,
        session::{Request, handle},
        session_tests::{Origins, catch_up, core_with, link},
    };
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let mac = core_with(mac_root.path(), std::sync::Arc::new(Origins::default()))?;
    let vm = core_with(vm_root.path(), std::sync::Arc::new(Origins::default()))?;
    let vm_host = vm.state.store.lock().host.clone();

    // Create a thread on `vm` at `/work/shared` mentioning short-name `real#123`, bare `#456`,
    // and explicit URL `#77`.
    let tid = uuid::Uuid::new_v4().to_string();
    let msg = "Check real#123 and bare #456.\n\nExplicit https://github.com/other/repo/pull/77";
    {
        let mut store = vm.state.store.lock();
        store.create(
            &tid,
            "Remote PR thread",
            Workspace {
                cwd: "/work/shared".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        add_item(
            &mut store,
            &tid,
            "m1",
            "assistant",
            msg,
            "2026-12-09T20:00:00Z",
        )?;
    }

    // Replicate `vm` -> `mac` while linked, including a replicated transcript item on `mac`.
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    add_item(
        &mut mac.state.store.lock(),
        &tid,
        "m1",
        "assistant",
        msg,
        "2026-12-09T20:00:00Z",
    )?;

    // On `mac`, `/work/shared` maps locally to an UNRELATED repository (`local/wrong`).
    mac.state.store.lock().conn.execute(
        "INSERT INTO repo_urls VALUES(?1,json_object('checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now'),'url',?2))",
        rusqlite::params![r#"[null,"/work/shared"]"#, "https://github.com/local/wrong"],
    )?;

    // Case 1: Older connected peer — `workflow::execute` falls back locally on `mac` using the
    // owner's advertised repo URL (`remote/real`). Because `mac` holds a replica (`PrContext::Unknown`),
    // both bare `#456` and short-name `real#123` are safely suppressed (another owner's `real` repo
    // could be attached on the owner), explicit URLs still resolve, and `local/wrong` is never used.
    let peer = mac.state.peers.get(&vm_host).expect("vm peer connected");
    *peer.repo_urls.lock() = json!({ tid.clone(): "https://github.com/remote/real" });
    let older_peer_reply = crate::workflow::execute(
        &mac,
        &tid,
        "thread_prs",
        json!({"limit": 15, "listed": []}),
        false,
    )
    .await?;
    assert_eq!(
        older_peer_reply["repoUrl"].as_str(),
        Some("https://github.com/remote/real"),
        "older connected peer fallback must use owner's advertised repo URL"
    );
    let older_urls: Vec<&str> = older_peer_reply["mentioned"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["url"].as_str())
        .collect();
    assert_eq!(
        older_urls,
        vec!["https://github.com/other/repo/pull/77"],
        "replica with PrContext::Unknown must keep explicit URLs and suppress bare #456 and short-name real#123: {older_urls:?}"
    );
    assert!(
        !older_urls.iter().any(|u| u.contains("local/wrong")),
        "must never resolve via local filesystem cache: {older_urls:?}"
    );

    // Case 2: Offline peer — `vm` is disconnected; `handle` falls back to `mac`'s local store.
    mac.state.peers.unregister(&vm_host, &peer.session);
    let offline_reply = handle(
        &mac,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({"limit": 15})),
        },
    )
    .await?;
    assert!(
        offline_reply["repoUrl"].is_null(),
        "offline peer fallback must not invent a repoUrl from local path cache: {offline_reply}"
    );
    let offline_urls: Vec<&str> = offline_reply["mentioned"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["url"].as_str())
        .collect();
    assert_eq!(
        offline_urls,
        vec!["https://github.com/other/repo/pull/77"],
        "offline peer fallback keeps explicit PR URLs and suppresses workspace/bare refs"
    );
    Ok(())
}

#[tokio::test]
async fn peer_owned_thread_routes_thread_prs_and_pr_preview_to_same_host_and_advances_past_not_pr()
-> Result<()> {
    use crate::{
        action::Actor,
        session::{Request, handle},
        session_tests::{Origins, core_with},
    };
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let mac = core_with(mac_root.path(), std::sync::Arc::new(Origins::default()))?;
    let vm = core_with(vm_root.path(), std::sync::Arc::new(Origins::default()))?;
    let vm_host = vm.state.store.lock().host.clone();

    // Create a thread on `vm` mentioning an older real PR (#412) and a newer issue (#701).
    let tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = vm.state.store.lock();
        store.create(
            &tid,
            "Cross-host pagination",
            Workspace {
                cwd: "/work/vm-repo".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        add_item(
            &mut store,
            &tid,
            "m1",
            "assistant",
            "Earlier PR https://github.com/acme/app/pull/412",
            "2026-12-09T20:00:00Z",
        )?;
        add_item(
            &mut store,
            &tid,
            "m2",
            "user",
            "Newer issue https://github.com/acme/app/pull/701",
            "2026-12-09T20:05:00Z",
        )?;
    }

    // Link `mac` -> `vm` through a test `Session` advertising both `thread_prs` and `pr_preview`,
    // matching a connected up-to-date peer link.
    struct CapBridge {
        to: crate::app::Core,
        from: String,
    }
    impl crate::peers::Session for CapBridge {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>,
        > {
            Box::pin(async move { handle(&self.to, Actor::Peer(self.from.clone()), request).await })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> serde_json::Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::THREAD_PRS, crate::link::PR_PREVIEW],
                },
            })
        }
    }

    let mac_host = mac.state.store.lock().host.clone();
    mac.state
        .peers
        .register(std::sync::Arc::new(crate::peers::Peer::new(
            vm_host.clone(),
            "vm".into(),
            std::sync::Arc::new(CapBridge {
                to: vm.clone(),
                from: mac_host,
            }),
        )))?;
    // Bring `mac`'s replica store current from `vm`'s snapshot so `peers::owner(&mac, &tid)` sees `vm_host`.
    let snapshot = handle(&vm, Actor::Peer(String::new()), Request::Snapshot).await?;
    crate::replica::apply_snapshot_to(&mut mac.state.store.lock(), &vm_host, &snapshot)?;
    let peer = mac.state.peers.get(&vm_host).expect("vm peer connected");
    assert!(
        peer.runs(crate::link::THREAD_PRS) && peer.runs(crate::link::PR_PREVIEW),
        "linked peer should advertise both thread_prs and pr_preview"
    );

    // 1. Page 1 (`limit = 1`) from `mac` routes to `vm` and returns `#701` with `hasMore = true`.
    let page1 = handle(
        &mac,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({"limit": 1})),
        },
    )
    .await?;
    assert_eq!(page1["hasMore"], json!(true));
    assert_eq!(
        page1["mentioned"][0]["url"],
        json!("https://github.com/acme/app/pull/701")
    );

    // 2. Seed `not_pr` for `#701` ONLY on `vm` (NOT on `mac`) to prove `pr_preview` with `tid`
    //    routes to `vm` (the same host as `thread_prs`), whereas `mac` has no cache row for `#701`.
    vm.state.store.lock().write_pr_preview_cache(
        "https://github.com/acme/app/pull/701",
        "not_pr",
        &json!({}),
        &Utc::now().to_rfc3339(),
    )?;
    assert!(
        mac.state
            .reader
            .lock()
            .read_pr_preview_cache("https://github.com/acme/app/pull/701")?
            .is_none(),
        "mac has no local cache entry for #701"
    );

    let preview = handle(
        &mac,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "pr_preview".into(),
            input: Some(json!({
                "url": "https://github.com/acme/app/pull/701",
                "classifyNotPr": true,
            })),
        },
    )
    .await?;
    assert_eq!(
        preview["notPr"],
        json!(true),
        "pr_preview with thread_id must route to owning peer `vm` and read vm's pr_preview_cache"
    );

    // 3. Re-querying `thread_prs(limit = 1)` from `mac` routes to `vm`, which skips `#701`
    //    and immediately uncovers older PR `#412` with `hasMore = false`.
    let refilled = handle(
        &mac,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({"limit": 1})),
        },
    )
    .await?;
    assert_eq!(refilled["hasMore"], json!(false));
    let urls: Vec<&str> = refilled["mentioned"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["url"].as_str())
        .collect();
    assert_eq!(urls, vec!["https://github.com/acme/app/pull/412"]);
    Ok(())
}

#[tokio::test]
async fn mixed_version_wire_compatibility_covers_old_peer_old_hub_and_old_phone() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use crate::{
        action::Actor,
        session::{Request, handle},
        session_tests::{Origins, core_with},
    };

    let (hub_root, old_peer_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let hub = core_with(hub_root.path(), Arc::new(Origins::default()))?;
    let old_peer = core_with(old_peer_root.path(), Arc::new(Origins::default()))?;
    let old_peer_host = old_peer.state.store.lock().host.clone();

    let tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = old_peer.state.store.lock();
        store.create(
            &tid,
            "Mixed-version thread",
            Workspace {
                cwd: "/work/old-peer".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        add_item(
            &mut store,
            &tid,
            "m1",
            "assistant",
            "Tracked https://github.com/acme/app/pull/418 and real#99",
            "2026-12-09T20:00:00Z",
        )?;
    }

    // 1. New hub + old peer (advertises `pr_preview` only, predates `thread_prs`):
    //    neither `thread_prs` nor thread-scoped `pr_preview` may forward to the old peer.
    let forwarded = Arc::new(AtomicUsize::new(0));
    struct OldPeerBridge {
        forwarded: Arc<AtomicUsize>,
    }
    impl crate::peers::Session for OldPeerBridge {
        fn request(
            &self,
            _request: Request,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value>> + Send + '_>,
        > {
            self.forwarded.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { anyhow::bail!("old peer does not know thread_prs") })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> serde_json::Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::PR_PREVIEW],
                },
            })
        }
    }

    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        old_peer_host.clone(),
        "old-peer".into(),
        Arc::new(OldPeerBridge {
            forwarded: forwarded.clone(),
        }),
    )))?;
    let snapshot = handle(&old_peer, Actor::Peer(String::new()), Request::Snapshot).await?;
    crate::replica::apply_snapshot_to(&mut hub.state.store.lock(), &old_peer_host, &snapshot)?;
    add_item(
        &mut hub.state.store.lock(),
        &tid,
        "m1",
        "assistant",
        "Tracked https://github.com/acme/app/pull/418 and real#99",
        "2026-12-09T20:00:00Z",
    )?;
    let peer = hub
        .state
        .peers
        .get(&old_peer_host)
        .expect("old peer connected");
    *peer.repo_urls.lock() = json!({ tid.clone(): "https://github.com/remote/real" });

    // `thread_prs` with omitted optional fields (`input: Some(json!({}))`) stays local on `hub`.
    let reply = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert_eq!(
        forwarded.load(Ordering::SeqCst),
        0,
        "new hub must never forward thread_prs to an old peer lacking the capability"
    );
    assert_eq!(
        reply["repoUrl"].as_str(),
        Some("https://github.com/remote/real"),
        "old-peer fallback still carries the owner's advertised repoUrl"
    );
    let urls: Vec<&str> = reply["mentioned"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["url"].as_str())
        .collect();
    assert_eq!(
        urls,
        vec!["https://github.com/acme/app/pull/418"],
        "replica with PrContext::Unknown keeps explicit URLs and suppresses short-name real#99"
    );

    // Thread-scoped `pr_preview` also stays local on `hub` (never forwarded to old peer) and
    // reads `hub`'s own `pr_preview_cache`.
    hub.state.store.lock().write_pr_preview_cache(
        "https://github.com/acme/app/pull/701",
        "not_pr",
        &json!({}),
        &Utc::now().to_rfc3339(),
    )?;
    let preview = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "pr_preview".into(),
            input: Some(json!({
                "url": "https://github.com/acme/app/pull/701",
                "classifyNotPr": true,
            })),
        },
    )
    .await?;
    assert_eq!(preview["notPr"], json!(true));
    assert_eq!(
        forwarded.load(Ordering::SeqCst),
        0,
        "new hub must not forward thread-scoped pr_preview to a peer lacking thread_prs"
    );

    // 2. Old hub / old phone: `pr_preview_cache` stays strictly per-host (`log::LOCAL`,
    //    never in `log::TABLES` or `Request::Snapshot`), and non-ASCII `listed` values never panic.
    assert!(crate::log::LOCAL.contains(&"pr_preview_cache"));
    assert!(
        !crate::log::TABLES
            .iter()
            .any(|t| t.name == "pr_preview_cache")
    );
    let snap = handle(&hub, Actor::Peer(String::new()), Request::Snapshot).await?;
    assert!(snap.get("prPreviewCache").is_none());

    let non_ascii_listed = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({
                "listed": ["日本語のテスト文字列リポジトリ名/repo"],
            })),
        },
    )
    .await?;
    assert!(non_ascii_listed["mentioned"].is_array());

    // 3. Old client vs new client owned-list pagination over the wire:
    //    attaching 15 merged PRs on a local thread returns all 15 to a legacy caller that omits
    //    `boundOwned`, and bounds to `DEFAULT_OWNED_TERMINAL_LIMIT` (10) with `hasMoreOwned: true`
    //    when a new client opts in via `boundOwned: true`.
    let local_tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(
            &local_tid,
            "Wire owned pagination",
            Workspace {
                cwd: "/work/local".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let now = Utc::now();
        for i in 0..15i64 {
            let n = 900 + i;
            store.save_pr(
                &local_tid,
                json!({
                    "id": format!("https://github.com/acme/app/pull/{n}"),
                    "url": format!("https://github.com/acme/app/pull/{n}"),
                    "number": n,
                    "title": format!("Owned #{n}"),
                    "state": "MERGED",
                    "mergedAt": (now - Duration::hours(i + 1)).to_rfc3339(),
                    "lastCheckedAt": now.to_rfc3339(),
                }),
            )?;
        }
    }
    let legacy_wire = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: local_tid.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({"limit": 15})),
        },
    )
    .await?;
    assert_eq!(
        legacy_wire["owned"].as_array().unwrap().len(),
        15,
        "legacy client omitting boundOwned must receive all owned PRs"
    );
    assert_eq!(legacy_wire["hasMoreOwned"], json!(false));

    let bounded_wire = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: local_tid.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({"limit": 15, "boundOwned": true})),
        },
    )
    .await?;
    assert_eq!(
        bounded_wire["owned"].as_array().unwrap().len(),
        crate::pr_mentions::DEFAULT_OWNED_TERMINAL_LIMIT,
        "new client sending boundOwned: true receives bounded owned list"
    );
    assert_eq!(bounded_wire["totalOwned"], json!(15));
    assert_eq!(bounded_wire["hasMoreOwned"], json!(true));
    Ok(())
}

#[test]
fn thread_prs_wire_contract_requires_capability_and_uses_data_lane() {
    let request = Request::Workflow {
        thread_id: "t1".into(),
        operation: "thread_prs".into(),
        input: Some(json!({"limit": 15})),
    };
    assert_eq!(request.requires(), Some(link::THREAD_PRS));
    assert_eq!(request.lane(), Lane::Data);
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&link::THREAD_PRS));
}

#[test]
fn tool_calls_and_outputs_never_scrape_bogus_pr_mentions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = setup_thread(
        &mut store,
        "design-thread",
        Some("https://github.com/acme/workspace"),
    )?;

    // `pr_status` and `watch_pr` outputs include GitHub review comments containing backticked
    // test-fixture URLs like `org/repo#101` and `secret-org/private#2`.
    for (item_id, tool_name, args, output) in [
        (
            "t-pr-status",
            "pr_status",
            r#"{"url":"https://github.com/acme/workspace/pull/30936"}"#,
            r#"{"summary":"Pit Crew comment: With `secret-org/private#201` withheld, tool output containing `https://github.com/org/repo/pull/101 https://github.com/secret-org/private/pull/2&#0000048;1`..."}"#,
        ),
        (
            "t-watch-pr",
            "watch_pr",
            r#"{"url":"https://github.com/acme/workspace/pull/30936"}"#,
            r#"{"summary":"See https://github.com/org/repo/pull/101 and https://github.com/secret-org/private/pull/2"}"#,
        ),
        (
            "t-bash",
            "bash",
            r#"{"command":"gh pr view https://github.com/org/repo/pull/101"}"#,
            "Fixture https://github.com/fake-org/fake-repo/pull/999",
        ),
        (
            "t-edit",
            "edit_file",
            r#"{"path":"tests/foo.rs","new_string":"let u = \"https://github.com/org/repo/pull/101\";"}"#,
            "ok",
        ),
    ] {
        store.event(&json!({
            "threadId": tid,
            "kind": "item",
            "item": {
                "id": item_id,
                "threadId": tid,
                "kind": "tool",
                "state": "complete",
                "at": "2026-12-10T21:40:00Z",
                "tool": {
                    "name": tool_name,
                    "arguments": args,
                    "output": output,
                }
            }
        }))?;
    }

    // Prose mentions `org/repo#101` ONLY inside inline backticks and fenced code,
    // while `peer.prStatus` carries the real verified PR #30936 alongside multi-repo prose.
    add_item(
        &mut store,
        &tid,
        "m-code-only",
        "assistant",
        "Fixed `https://github.com/org/repo/pull/101` and:\n```\nhttps://github.com/secret-org/private/pull/2\n```",
        "2026-12-10T21:41:00Z",
    )?;
    store.event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "m-peer-prstatus",
            "threadId": tid,
            "kind": "peer",
            "from": "captain-id",
            "state": "complete",
            "at": "2026-12-10T21:42:00Z",
            "text": "PR #30936 merged; next export goes to acme/river-pilot. Also see P1 #5.",
            "peer": {
                "kind": "message",
                "prStatus": "PR status from River Pilot, read from GitHub (not the sender's words):\nPR acme/workspace#30936 · MERGED · head 257f416\nPR acme/workspace#5 · MERGED · head 1111111\nPR acme/legacy#5 · MERGED · head 1111111\nPR acme/workspace#459 · CLOSED · head 2222222\nPR org/repo#101 · status unavailable: not found"
            }
        }
    }))?;

    let reply = store.thread_prs_with_context(
        &tid,
        15,
        Some("https://github.com/acme/workspace".into()),
        Some(&[]),
    )?;
    let urls: Vec<&str> = reply.mentioned.iter().map(|e| e.url.as_str()).collect();
    assert_eq!(
        urls,
        vec!["https://github.com/acme/workspace/pull/30936"],
        "must surface only real PR #30936 from prose/peer.prStatus and zero tool/code-span/bare-ordinal fixtures: {urls:?}"
    );
    assert!(
        reply.mentioned[0].mentions[0].snippet.contains("#30936"),
        "snippet must come from conversational prose, got: {:?}",
        reply.mentioned[0].mentions
    );
    assert!(
        !reply.mentioned[0].mentions[0]
            .snippet
            .contains("PR status from River Pilot"),
        "snippet must not quote raw prStatus header"
    );
    Ok(())
}

#[test]
fn not_a_pr_error_classifies_missing_repository_but_not_transient_or_auth_errors() {
    assert!(is_not_a_pr_error(&anyhow::anyhow!(
        "gh: Could not resolve to a Repository with the name 'org/repo'."
    )));
    assert!(is_not_a_pr_error(&anyhow::anyhow!(
        "gh: Could not resolve to a Repository with the name 'secret-org/private'."
    )));
    assert!(!is_not_a_pr_error(&anyhow::anyhow!(
        "HTTP 401: Bad credentials"
    )));
    assert!(!is_not_a_pr_error(&anyhow::anyhow!(
        "Resource protected by organization SAML enforcement"
    )));
    assert!(!is_not_a_pr_error(&anyhow::anyhow!(
        "HTTP 503: Service Unavailable"
    )));
}

#[test]
fn prose_snippet_anchors_outside_code_and_rejects_encoded_url_tails() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = setup_thread(
        &mut store,
        "prose-anchor",
        Some("https://github.com/acme/app"),
    )?;
    add_item(
        &mut store,
        &tid,
        "m1",
        "assistant",
        "Earlier backtick `#418` was a code example.\n\nReal update: PR #418 is ready for merge.",
        "2026-12-10T21:40:00Z",
    )?;
    add_item(
        &mut store,
        &tid,
        "m2",
        "assistant",
        "Encoded examples https://github.com/org/repo/pull/2&#0000048;1 and https://github.com/org/repo/pull/2%301 must not fabricate #2.",
        "2026-12-10T21:41:00Z",
    )?;

    let reply = store.thread_prs_with_context(
        &tid,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
    )?;
    let urls: Vec<&str> = reply.mentioned.iter().map(|e| e.url.as_str()).collect();
    assert_eq!(urls, vec!["https://github.com/acme/app/pull/418"]);
    let snippet = &reply.mentioned[0].mentions[0].snippet;
    assert!(
        snippet.contains("Real update: PR #418"),
        "snippet must anchor in prose rather than earlier inline code: {snippet}"
    );
    Ok(())
}

#[test]
fn persistent_and_high_volume_threads_prioritize_open_bound_history_and_skip_watch_digests()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let now = Utc::now();

    // 1. Ordinary worker thread: OPEN owned PR (older rowid) must rank ABOVE newer MERGED owned PRs.
    let worker = setup_thread(&mut store, "worker", Some("https://github.com/acme/app"))?;
    store.save_pr(
        &worker,
        json!({
            "id": "https://github.com/acme/app/pull/100",
            "url": "https://github.com/acme/app/pull/100",
            "number": 100,
            "title": "Still open draft",
            "state": "OPEN",
            "isDraft": true,
            "lastCheckedAt": (now - Duration::hours(2)).to_rfc3339(),
        }),
    )?;
    for n in 101..=105 {
        store.save_pr(
            &worker,
            json!({
                "id": format!("https://github.com/acme/app/pull/{n}"),
                "url": format!("https://github.com/acme/app/pull/{n}"),
                "number": n,
                "title": format!("Merged #{n}"),
                "state": "MERGED",
                "isDraft": false,
                "mergedAt": (now - Duration::minutes(106 - n)).to_rfc3339(),
                "lastCheckedAt": now.to_rfc3339(),
            }),
        )?;
    }
    let worker_reply = store.thread_prs_with_context(
        &worker,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
    )?;
    assert_eq!(
        worker_reply.owned[0].number, 100,
        "OPEN owned PR must appear first ahead of merged owned PRs"
    );

    // 2. Persistent coordinator thread with 61 owned PRs (1 OPEN, 10 merged <48h, 50 merged >7d),
    //    watch digests, and 15 direct mentions (1 OPEN, 5 recent merged, 9 old merged >7d).
    let captain = setup_thread(&mut store, "coord", Some("https://github.com/acme/app"))?;
    let mut captain_thread = store.thread(&captain)?;
    captain_thread.persistent = Some(crate::model::Persistence {
        tick_secs: 3600,
        failures: 0,
        quiet_ticks: 0,
        tick_backoff_max_minutes: None,
        last_failure: None,
        retry_after: None,
        busy_tick: None,
    });
    store.save_thread(&captain_thread)?;

    store.save_pr(
        &captain,
        json!({
            "id": "https://github.com/acme/app/pull/500",
            "url": "https://github.com/acme/app/pull/500",
            "number": 500,
            "title": "Active open PR",
            "state": "OPEN",
            "isDraft": false,
            "lastCheckedAt": now.to_rfc3339(),
        }),
    )?;
    for i in 0..10i64 {
        let n = 501 + i;
        store.save_pr(
            &captain,
            json!({
                "id": format!("https://github.com/acme/app/pull/{n}"),
                "url": format!("https://github.com/acme/app/pull/{n}"),
                "number": n,
                "title": format!("Recent merged #{n}"),
                "state": "MERGED",
                "mergedAt": (now - Duration::hours(1 + i)).to_rfc3339(),
                "lastCheckedAt": now.to_rfc3339(),
            }),
        )?;
    }
    for i in 0..50i64 {
        let n = 600 + i;
        store.save_pr(
            &captain,
            json!({
                "id": format!("https://github.com/acme/app/pull/{n}"),
                "url": format!("https://github.com/acme/app/pull/{n}"),
                "number": n,
                "title": format!("Ancient merged #{n}"),
                "state": "MERGED",
                "mergedAt": (now - Duration::days(10 + i)).to_rfc3339(),
                "lastCheckedAt": (now - Duration::days(10 + i)).to_rfc3339(),
            }),
        )?;
    }

    // Watch digest item must NOT pollute mentioned list.
    store.event(&json!({
        "threadId": captain,
        "kind": "item",
        "item": {
            "id": "watch-noise",
            "threadId": captain,
            "kind": "peer",
            "from": "other-thread",
            "state": "complete",
            "at": now.to_rfc3339(),
            "text": "Watched thread replied: merged https://github.com/acme/app/pull/9999",
            "peer": {
                "kind": "watch",
                "prStatus": "PR status from River Pilot, read from GitHub (not the sender's words):\nPR acme/app#9999 · MERGED · head 1111111"
            }
        }
    }))?;

    // Old direct mentions (>7d ago)
    for i in 0..9i64 {
        let n = 700 + i;
        let url = format!("https://github.com/acme/app/pull/{n}");
        store.write_pr_preview_cache(
            &url,
            "pr",
            &json!({"id": url, "url": url, "number": n, "title": format!("Old #{n}"), "state": "MERGED"}),
            &now.to_rfc3339(),
        )?;
        add_item(
            &mut store,
            &captain,
            &format!("old-{i}"),
            "assistant",
            &format!("Shipped #{n}"),
            &(now - Duration::days(8 + i)).to_rfc3339(),
        )?;
    }
    // Open mentioned PR (mentioned slightly earlier than recent merged)
    let open_mention_url = "https://github.com/acme/app/pull/800";
    store.write_pr_preview_cache(
        open_mention_url,
        "pr",
        &json!({"id": open_mention_url, "url": open_mention_url, "number": 800, "title": "Open mention", "state": "OPEN", "isDraft": false}),
        &now.to_rfc3339(),
    )?;
    add_item(
        &mut store,
        &captain,
        "m-open",
        "assistant",
        "Reviewing #800 now.",
        &(now - Duration::hours(6)).to_rfc3339(),
    )?;
    // 5 recent merged mentions (<48h)
    for i in 0..5i64 {
        let n = 801 + i;
        let url = format!("https://github.com/acme/app/pull/{n}");
        store.write_pr_preview_cache(
            &url,
            "pr",
            &json!({"id": url, "url": url, "number": n, "title": format!("Recent #{n}"), "state": "MERGED"}),
            &now.to_rfc3339(),
        )?;
        add_item(
            &mut store,
            &captain,
            &format!("rec-{i}"),
            "assistant",
            &format!("Merged #{n}"),
            &(now - Duration::hours(1 + i)).to_rfc3339(),
        )?;
    }

    // Uncached mention from 3 days ago (>48h) AND an expired CLOSED preview (checked 30m ago,
    // past the 10m CLOSED TTL) from 3 days ago must both remain eligible for hydration so a
    // still-OPEN or reopened PR mentioned >48h ago is not hidden behind stale cache state.
    add_item(
        &mut store,
        &captain,
        "uncached-old",
        "assistant",
        "Waiting on #850…",
        &(now - Duration::days(3)).to_rfc3339(),
    )?;
    let stale_closed_url = "https://github.com/acme/app/pull/851";
    store.write_pr_preview_cache(
        stale_closed_url,
        "pr",
        &json!({
            "id": stale_closed_url,
            "url": stale_closed_url,
            "number": 851,
            "title": "Previously closed PR that may have reopened",
            "state": "CLOSED",
            "closedAt": (now - Duration::days(3)).to_rfc3339(),
        }),
        &(now - Duration::minutes(30)).to_rfc3339(),
    )?;
    add_item(
        &mut store,
        &captain,
        "stale-closed-old",
        "assistant",
        "Check #851 again.",
        &(now - Duration::days(3)).to_rfc3339(),
    )?;

    // 2a. Legacy caller (`bound_owned = false`, no `boundOwned: true` input) receives all 61 owned
    //     PRs (sorted OPEN-first) so older clients without `hasMoreOwned` support never lose history.
    let legacy_reply = store.thread_prs_with_context(
        &captain,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
    )?;
    assert_eq!(
        legacy_reply.owned.len(),
        61,
        "legacy caller without boundOwned opt-in must receive full owned list"
    );
    assert!(!legacy_reply.has_more_owned);
    assert_eq!(
        legacy_reply.owned[0].number, 500,
        "OPEN owned PR must be first"
    );

    // 2b. New caller (`bound_owned = true`) receives bounded owned PRs (1 OPEN + 5 recent = 6).
    let reply = store.thread_prs_with_context_for_peer(
        &captain,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
        &std::collections::HashSet::new(),
        true,
        false,
    )?;
    // Owned: 1 OPEN + 5 recent terminal = 6 (NOT all 61!)
    assert_eq!(reply.owned.len(), 6, "persistent owned PRs must be bounded");
    assert_eq!(reply.total_owned, 61);
    assert!(reply.has_more_owned);
    assert_eq!(reply.owned[0].number, 500, "OPEN owned PR must be first");
    // Mentioned: OPEN #800 first, then 5 recent merged + uncached #850 + expired CLOSED #851, zero watch #9999, zero cached >48h old #700..708!
    let mentioned_nums: Vec<u64> = reply.mentioned.iter().map(|e| e.number).collect();
    assert_eq!(
        mentioned_nums[0], 800,
        "OPEN mentioned PR must rank ahead of more recently mentioned merged PRs"
    );
    assert!(
        mentioned_nums.contains(&850) && mentioned_nums.contains(&851),
        "uncached and expired-CLOSED mentions >48h ago must stay eligible for refresh: {mentioned_nums:?}"
    );
    assert!(
        !mentioned_nums.contains(&9999),
        "watch digest mentions must not flood mentioned PRs"
    );
    assert!(
        mentioned_nums.iter().all(|&n| n >= 800),
        "persistent thread default view must exclude confirmed >48h merged mentions: {mentioned_nums:?}"
    );
    assert!(
        reply.has_more,
        "older mentions remain reachable via hasMore"
    );
    Ok(())
}

#[test]
fn peer_pr_status_respects_withheld_threads_and_pr_ownership() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let public_tid = setup_thread(
        &mut store,
        "public-thread",
        Some("https://github.com/acme/app"),
    )?;
    let private_tid = setup_thread(
        &mut store,
        "private-thread",
        Some("https://github.com/acme/app"),
    )?;
    store.save_pr(
        &private_tid,
        json!({
            "id": "https://github.com/secret-org/secret-repo/pull/201",
            "url": "https://github.com/secret-org/secret-repo/pull/201",
            "number": 201,
            "title": "SECRET_PR",
            "state": "OPEN",
        }),
    )?;

    // 1. Peer message whose `peer.prStatus` mixes a public OPEN PR with a withheld PR must be skipped.
    store.event(&json!({
        "threadId": public_tid,
        "kind": "item",
        "item": {
            "id": "peer-mixed-prstatus",
            "threadId": public_tid,
            "kind": "peer",
            "from": "other-public-thread",
            "state": "complete",
            "at": "2026-12-10T22:00:00Z",
            "text": "Status update for #500 and secret work.",
            "peer": {
                "kind": "message",
                "prStatus": "PR status from River Pilot, read from GitHub (not the sender's words):\nPR acme/app#500 · 2 passed · 0 failed · 0 pending · head 1111111\nPR secret-org/secret-repo#201 · 1 passed · 0 failed · 0 pending · head 2222222"
            }
        }
    }))?;
    // 2. Peer message sent `from` a withheld thread must be skipped completely.
    store.event(&json!({
        "threadId": public_tid,
        "kind": "item",
        "item": {
            "id": "peer-from-private",
            "threadId": public_tid,
            "kind": "peer",
            "from": private_tid,
            "state": "complete",
            "at": "2026-12-10T22:01:00Z",
            "text": "Private sender mentions #501.",
            "peer": {
                "kind": "message",
                "prStatus": "PR status from River Pilot, read from GitHub (not the sender's words):\nPR acme/app#501 · MERGED · head 3333333"
            }
        }
    }))?;
    // 3. Clean public peer message with verified `peer.prStatus` still surfaces.
    store.event(&json!({
        "threadId": public_tid,
        "kind": "item",
        "item": {
            "id": "peer-clean",
            "threadId": public_tid,
            "kind": "peer",
            "from": "other-public-thread",
            "state": "complete",
            "at": "2026-12-10T22:02:00Z",
            "text": "Tracking #502 alongside acme/other-repo.",
            "peer": {
                "kind": "message",
                "prStatus": "PR status from River Pilot, read from GitHub (not the sender's words):\nPR acme/app#502 · MERGED · head 4444444"
            }
        }
    }))?;

    let withheld = std::collections::HashSet::from([private_tid]);
    let reply = store.thread_prs_with_context_for_peer(
        &public_tid,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
        &withheld,
        false,
        false,
    )?;
    let rendered = serde_json::to_string(&reply)?;
    assert!(
        !rendered.contains("secret-org")
            && !rendered.contains("secret-repo")
            && !rendered.contains("SECRET_PR")
            && !rendered.contains("/501"),
        "withheld peer.prStatus leaked: {rendered}"
    );
    let urls: Vec<&str> = reply.mentioned.iter().map(|e| e.url.as_str()).collect();
    assert_eq!(urls, vec!["https://github.com/acme/app/pull/502"]);
    Ok(())
}

#[test]
fn unowned_bare_mentions_require_at_least_100_while_explicit_and_owned_always_show() -> Result<()> {
    let now = Utc::now();

    // Table covering the side-panel rule:
    // - unowned unqualified bare `#N` is shown only when `N >= 100`
    // - explicit references (`owner/repo#N`, `repo#N`, full URL) and owned PRs of any number always show
    // - prose ordinals (`P2 #8`, `Priority #1`) are hidden
    // (label, message_text, attach_owned_number, expected_owned, expected_mentioned)
    struct Case {
        label: &'static str,
        text: &'static str,
        owned: Option<u64>,
        expect_owned: &'static [u64],
        expect_mentioned: &'static [u64],
    }
    let table: &[Case] = &[
        Case {
            label: "bare #8 unowned -> hidden",
            text: "Check #8.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[],
        },
        Case {
            label: "P2 #8 ordinal -> hidden",
            text: "See P2 #8 for details.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[],
        },
        Case {
            label: "Priority #1 ordinal -> hidden",
            text: "Ship Priority #1 first.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[],
        },
        Case {
            label: "bare #99 unowned -> hidden",
            text: "Check #99.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[],
        },
        Case {
            label: "bare #8 owned -> shown in owned",
            text: "Check #8.",
            owned: Some(8),
            expect_owned: &[8],
            expect_mentioned: &[],
        },
        Case {
            label: "bare #100 unowned -> shown",
            text: "Check #100.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[100],
        },
        Case {
            label: "bare #30936 unowned (with ellipsis) -> shown",
            text: "Waiting on #30936…",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[30936],
        },
        Case {
            label: "qualified acme/app#8 -> shown",
            text: "Check acme/app#8.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[8],
        },
        Case {
            label: "short repo app#8 -> shown",
            text: "Check app#8.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[8],
        },
        Case {
            label: "full URL /pull/8 -> shown",
            text: "Check https://github.com/acme/app/pull/8.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[8],
        },
        Case {
            label: "left-boundary barapp#8 + bare #8 -> hidden",
            text: "Compare barapp#8 and #8.",
            owned: None,
            expect_owned: &[],
            expect_mentioned: &[],
        },
    ];

    for case in table {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path())?;
        let tid = setup_thread(&mut store, "rule-case", Some("https://github.com/acme/app"))?;
        if let Some(n) = case.owned {
            let url = format!("https://github.com/acme/app/pull/{n}");
            store.save_pr(
                &tid,
                json!({
                    "id": url,
                    "url": url,
                    "number": n,
                    "title": format!("Owned #{n}"),
                    "state": "OPEN",
                    "isDraft": false,
                    "lastCheckedAt": now.to_rfc3339(),
                }),
            )?;
        }
        add_item(
            &mut store,
            &tid,
            "m1",
            "assistant",
            case.text,
            &now.to_rfc3339(),
        )?;

        // Check both routine read and manual Refresh (`include_not_pr = true`) obey the same rule.
        for include_not_pr in [false, true] {
            let reply = store.thread_prs_with_context_for_peer(
                &tid,
                15,
                Some("https://github.com/acme/app".into()),
                Some(&["acme/app".into()]),
                &std::collections::HashSet::new(),
                true,
                include_not_pr,
            )?;
            let got_owned: Vec<u64> = reply.owned.iter().map(|e| e.number).collect();
            let got_mentioned: Vec<u64> = reply.mentioned.iter().map(|e| e.number).collect();
            assert_eq!(
                got_owned.as_slice(),
                case.expect_owned,
                "{} (include_not_pr={include_not_pr}): owned mismatch",
                case.label
            );
            assert_eq!(
                got_mentioned.as_slice(),
                case.expect_mentioned,
                "{} (include_not_pr={include_not_pr}): mentioned mismatch",
                case.label
            );
        }
    }

    // Message-established repositories (inline qualified ref, reference-style Markdown link,
    // heading URL, and unused reference definition) allow short refs like `hardware#1175` while
    // keeping snippet anchors in body prose outside headings and code.
    let short_known = Known {
        workspace: Some("https://github.com/acme/widgets".into()),
        prs: PrContext::Known(vec![]),
        listed: Some(vec![]),
    };
    let short_urls: Vec<String> = extract_prose_prs(
        "Landed acme/hardware#1174, then hardware#1175; waiting on hardware#1176…",
        &short_known,
    )
    .into_iter()
    .map(|p| p.url)
    .collect();
    assert_eq!(
        short_urls,
        vec![
            "https://github.com/acme/hardware/pull/1174",
            "https://github.com/acme/hardware/pull/1175",
            "https://github.com/acme/hardware/pull/1176",
        ]
    );
    let ref_link_urls: Vec<String> = extract_prose_prs(
        "Check [hardware][r] hardware#1175.\n\n[r]: https://github.com/other/hardware",
        &short_known,
    )
    .into_iter()
    .map(|p| p.url)
    .collect();
    assert_eq!(
        ref_link_urls,
        vec!["https://github.com/other/hardware/pull/1175"]
    );
    let heading_extracted = extract_prose_prs(
        "## https://github.com/other/hardware\n\nShip hardware#1175 now.",
        &short_known,
    );
    assert_eq!(
        heading_extracted
            .iter()
            .map(|p| p.url.as_str())
            .collect::<Vec<_>>(),
        vec!["https://github.com/other/hardware/pull/1175"]
    );
    assert!(
        heading_extracted[0].start > "## https://github.com/other/hardware".len(),
        "snippet anchor must stay in body prose outside heading"
    );
    let unused_ref_urls: Vec<String> = extract_prose_prs(
        "Ship hardware#1176 now.\n\n[unused]: https://github.com/other/hardware",
        &short_known,
    )
    .into_iter()
    .map(|p| p.url)
    .collect();
    assert_eq!(
        unused_ref_urls,
        vec!["https://github.com/other/hardware/pull/1176"]
    );

    // Manual Refresh (`include_not_pr = true`) bypasses fresh negative `not_pr` cache entries
    // so a private repo inaccessible before credential/SSO fixes can recover immediately.
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let retry_tid = setup_thread(
        &mut store,
        "not-pr-retry",
        Some("https://github.com/acme/private-repo"),
    )?;
    let priv_pr_url = "https://github.com/acme/private-repo/pull/420";
    store.write_pr_preview_cache(priv_pr_url, "not_pr", &json!({}), &now.to_rfc3339())?;
    add_item(
        &mut store,
        &retry_tid,
        "r1",
        "assistant",
        "Check https://github.com/acme/private-repo/pull/420.",
        &now.to_rfc3339(),
    )?;
    let normal = store.thread_prs_with_context_for_peer(
        &retry_tid,
        15,
        Some("https://github.com/acme/private-repo".into()),
        Some(&[]),
        &std::collections::HashSet::new(),
        true,
        false,
    )?;
    assert!(normal.mentioned.is_empty());
    let refreshed = store.thread_prs_with_context_for_peer(
        &retry_tid,
        15,
        Some("https://github.com/acme/private-repo".into()),
        Some(&[]),
        &std::collections::HashSet::new(),
        true,
        true,
    )?;
    assert_eq!(refreshed.mentioned.len(), 1);
    assert_eq!(refreshed.mentioned[0].url, priv_pr_url);
    assert!(refreshed.mentioned[0].needs_refresh);
    Ok(())
}

#[test]
fn peer_never_reads_host_global_preview_cache_even_with_include_not_pr() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let now = Utc::now();
    let priv_tid = setup_thread(
        &mut store,
        "priv-holder",
        Some("https://github.com/acme/shared"),
    )?;
    let pub_owner = setup_thread(
        &mut store,
        "pub-owner",
        Some("https://github.com/acme/shared"),
    )?;
    let pub_reader = setup_thread(
        &mut store,
        "pub-reader",
        Some("https://github.com/acme/shared"),
    )?;

    // Authorized public PR #500 owned by another public thread in `prs`.
    store.save_pr(
        &pub_owner,
        json!({
            "id": "https://github.com/acme/shared/pull/500",
            "url": "https://github.com/acme/shared/pull/500",
            "number": 500,
            "title": "PUBLIC_OWNED_PR_500",
            "state": "OPEN",
            "isDraft": false,
            "lastCheckedAt": now.to_rfc3339(),
        }),
    )?;
    // PR #600 present ONLY in host-global `pr_preview_cache` (e.g. hydrated from a private thread).
    store.write_pr_preview_cache(
        "https://github.com/acme/shared/pull/600",
        "pr",
        &json!({
            "id": "https://github.com/acme/shared/pull/600",
            "url": "https://github.com/acme/shared/pull/600",
            "number": 600,
            "title": "HOST_GLOBAL_PREVIEW_ONLY",
            "state": "OPEN",
            "isDraft": false,
        }),
        &now.to_rfc3339(),
    )?;
    add_item(
        &mut store,
        &pub_reader,
        "m1",
        "assistant",
        "Checking #500 and #600.",
        &now.to_rfc3339(),
    )?;

    let withheld = std::collections::HashSet::from([priv_tid]);
    for include_not_pr in [false, true] {
        let reply = store.thread_prs_with_context_for_peer(
            &pub_reader,
            15,
            Some("https://github.com/acme/shared".into()),
            Some(&["acme/shared".into()]),
            &withheld,
            true,
            include_not_pr,
        )?;
        let rendered = serde_json::to_string(&reply)?;
        assert!(
            !rendered.contains("HOST_GLOBAL_PREVIEW_ONLY"),
            "peer (include_not_pr={include_not_pr}) must never read host-global pr_preview_cache: {rendered}"
        );
        let entry_500 = reply
            .mentioned
            .iter()
            .find(|e| e.number == 500)
            .expect("public #500 present");
        assert_eq!(
            entry_500.pr.as_ref().and_then(|p| p["title"].as_str()),
            Some("PUBLIC_OWNED_PR_500"),
            "authorized non-withheld prs row must still hydrate for peers"
        );
        let entry_600 = reply
            .mentioned
            .iter()
            .find(|e| e.number == 600)
            .expect("#600 remains eligible for fresh hydration");
        assert!(
            entry_600.pr.is_none(),
            "host-global preview cache row must stay hidden from peers (pr=None)"
        );
    }
    Ok(())
}

#[test]
fn thread_prs_carries_pr_body_while_index_header_and_journal_omit_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let now = Utc::now().to_rfc3339();
    let owner = setup_thread(&mut store, "owner", Some("https://github.com/acme/app"))?;
    let reader = setup_thread(&mut store, "reader", Some("https://github.com/acme/app"))?;

    // Owned PR with a Markdown body, plus an owned PR with an explicit empty body, plus a legacy
    // PR saved before the body field existed.
    let url_with_body = "https://github.com/acme/app/pull/501";
    let url_empty = "https://github.com/acme/app/pull/502";
    let url_legacy = "https://github.com/acme/app/pull/503";
    let url_cached_mention = "https://github.com/acme/app/pull/504";

    store.save_pr(
        &owner,
        json!({
            "id": url_with_body,
            "url": url_with_body,
            "number": 501,
            "title": "With description",
            "body": "<!-- bot -->\nFixes the poller race.",
            "state": "OPEN",
            "isDraft": false,
            "lastCheckedAt": now,
        }),
    )?;
    store.save_pr(
        &owner,
        json!({
            "id": url_empty,
            "url": url_empty,
            "number": 502,
            "title": "Empty description",
            "body": "",
            "state": "OPEN",
            "isDraft": false,
            "lastCheckedAt": now,
        }),
    )?;
    store.save_pr(
        &owner,
        json!({
            "id": url_legacy,
            "url": url_legacy,
            "number": 503,
            "title": "Legacy row without body",
            "state": "OPEN",
            "isDraft": false,
            "lastCheckedAt": now,
        }),
    )?;

    // Cached mentioned PR with body in `pr_preview_cache`.
    store.write_pr_preview_cache(
        url_cached_mention,
        "pr",
        &json!({
            "id": url_cached_mention,
            "url": url_cached_mention,
            "number": 504,
            "title": "Mentioned with body",
            "body": "Mentioned **Markdown** body.",
            "state": "OPEN",
            "isDraft": false,
        }),
        &now,
    )?;
    add_item(
        &mut store,
        &reader,
        "m1",
        "assistant",
        "Tracking #501 and #504.",
        &now,
    )?;

    // Owned PRs in `thread_prs` preserve body (including `""`) and omit it on legacy rows.
    let owner_reply = store.thread_prs_with_context(
        &owner,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
    )?;
    let body_of = |entries: &[crate::pr_mentions::ThreadPrEntry], num: u64| {
        entries
            .iter()
            .find(|e| e.number == num)
            .and_then(|e| e.pr.as_ref())
            .and_then(|pr| pr.get("body"))
            .cloned()
    };
    assert_eq!(
        body_of(&owner_reply.owned, 501),
        Some(json!("<!-- bot -->\nFixes the poller race."))
    );
    assert_eq!(body_of(&owner_reply.owned, 502), Some(json!("")));
    assert_eq!(body_of(&owner_reply.owned, 503), None);

    // Mentioned PRs in `thread_prs` receive body both from cross-thread `prs` and `pr_preview_cache`.
    let reader_reply = store.thread_prs_with_context(
        &reader,
        15,
        Some("https://github.com/acme/app".into()),
        Some(&[]),
    )?;
    assert_eq!(
        body_of(&reader_reply.mentioned, 501),
        Some(json!("<!-- bot -->\nFixes the poller race."))
    );
    assert_eq!(
        body_of(&reader_reply.mentioned, 504),
        Some(json!("Mentioned **Markdown** body."))
    );

    // Compact summary surfaces (`pr_index`, `pr_index_page`, `header_details`, and `journal`) omit `body`.
    let index = store.pr_index()?;
    for pr in index["prs"].as_array().unwrap() {
        assert!(pr.get("body").is_none(), "pr_index must omit body: {pr}");
    }
    let page = store.pr_index_page(false, None, 48 * 1024, &std::collections::HashSet::new())?;
    for pr in page["prs"].as_array().unwrap() {
        assert!(
            pr.get("body").is_none(),
            "pr_index_page must omit body: {pr}"
        );
    }
    let header = store.header_details(&owner, true, None)?;
    for pr in header["prs"].as_array().unwrap() {
        assert!(
            pr.get("body").is_none(),
            "header_details must omit body: {pr}"
        );
    }
    let journal_data: String = store.conn.query_row(
        "SELECT data FROM journal WHERE thread_id=?1 AND kind='pr' LIMIT 1",
        [&owner],
        |row| row.get(0),
    )?;
    let parsed_journal: Value = serde_json::from_str(&journal_data)?;
    assert!(
        parsed_journal.get("body").is_none(),
        "journal entry must omit body: {parsed_journal}"
    );
    Ok(())
}

#[tokio::test]
async fn preview_with_cache_returns_and_caches_pr_body_and_handles_legacy_rows() -> Result<()> {
    use crate::session_tests::{Origins, core_with};

    let root = tempfile::tempdir()?;
    let core = core_with(root.path(), std::sync::Arc::new(Origins::default()))?;

    // Fresh poller snapshot with `body` -> returned by `pr_preview` and stored in `pr_preview_cache`.
    let fresh_url = format!(
        "https://github.com/acme/preview-body-test/pull/{}",
        uuid::Uuid::new_v4().as_u128() % 900_000 + 100_000
    );
    let mut snap = crate::pr_tests::snapshot();
    snap.url = fresh_url.clone();
    snap.body = Some("## Summary\n\nLive **Markdown** preview.".into());
    crate::pr_poller::pollers().publish(&fresh_url, snap, tokio::time::Instant::now());

    let reply = crate::pr_mentions::preview_with_cache(&core, &fresh_url, false, true).await?;
    assert_eq!(
        reply["pr"]["body"],
        json!("## Summary\n\nLive **Markdown** preview.")
    );
    let cached = core
        .state
        .reader
        .lock()
        .read_pr_preview_cache(&fresh_url)?
        .expect("cached preview written");
    assert_eq!(
        cached.body["body"],
        json!("## Summary\n\nLive **Markdown** preview.")
    );

    // Pre-upgrade cached entry without `body` -> returned cleanly with `body` absent.
    let legacy_url = "https://github.com/acme/preview-body-test/pull/42";
    core.state.store.lock().write_pr_preview_cache(
        legacy_url,
        "pr",
        &json!({
            "id": legacy_url,
            "url": legacy_url,
            "number": 42,
            "title": "Legacy cached PR",
            "state": "OPEN",
            "isDraft": false,
        }),
        &Utc::now().to_rfc3339(),
    )?;
    let legacy_reply =
        crate::pr_mentions::preview_with_cache(&core, legacy_url, false, true).await?;
    assert_eq!(legacy_reply["pr"]["title"], json!("Legacy cached PR"));
    assert!(legacy_reply["pr"].get("body").is_none());
    Ok(())
}
