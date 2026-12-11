use std::path::PathBuf;

use anyhow::Result;
use chrono::{Duration, Utc};
use serde_json::{Value, json};

use crate::{
    link::{self, Lane},
    model::Workspace,
    pr_mentions::{
        CachedPreview, build_snippet, extract_explicit_pr_urls, extract_prose_prs,
        is_not_a_pr_error,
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
        "hardware #13 is ready.",
        "2026-12-09T20:00:00Z",
    )?;

    // Cold/failed listing (`listed = None`, owner not cached): `hardware` might be a repo,
    // so `hardware #13` is suppressed rather than falling back to workspace `webapp#13`.
    let cold = store.thread_prs_with_context(&tid, 15, Some(ws.into()), None)?;
    assert!(
        cold.mentioned.is_empty(),
        "cold/failed repository list must suppress `hardware #13`: {:?}",
        cold.mentioned
    );

    // Explicitly empty listing (`listed = Some(&[])`): confirms `hardware` is not a repo,
    // so `hardware #13` resolves to the workspace.
    let empty = store.thread_prs_with_context(&tid, 15, Some(ws.into()), Some(&[]))?;
    assert_eq!(
        empty
            .mentioned
            .iter()
            .map(|e| e.url.as_str())
            .collect::<Vec<_>>(),
        vec!["https://github.com/unlisted-org-test/webapp/pull/13"]
    );

    // Populated listing (`listed = Some(["https://github.com/unlisted-org-test/hardware"])`):
    // resolves `hardware #13` to the listed repository.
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
        vec!["https://github.com/unlisted-org-test/hardware/pull/13"]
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
        extract_explicit_pr_urls("Check https://github.com/acme/service./pull/12")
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
fn explicit_tool_extractor_ignores_bare_numbers() {
    let output =
        "error #123 in src/lib.rs\nOpened https://github.com/acme/app/pull/501/files#diff-1\n#456";
    let prs = extract_explicit_pr_urls(output);
    let urls: Vec<&str> = prs.iter().map(|p| p.url.as_str()).collect();
    assert_eq!(urls, vec!["https://github.com/acme/app/pull/501"]);

    // Quoted PR URLs inside JSON-encoded tool arguments (`\"` closing quote or `\n`) must still
    // be discovered while encoded/escaped numeric tails (`\0`, `&#48;`, `%30`) remain rejected.
    let quoted_arg = r#"{"command":"gh pr diff \"https://github.com/org/repo/pull/101\""}"#;
    let quoted = extract_explicit_pr_urls(quoted_arg);
    assert_eq!(quoted.len(), 1);
    assert_eq!(quoted[0].url, "https://github.com/org/repo/pull/101");
    let encoded_tails = extract_explicit_pr_urls(
        r#"https://github.com/org/repo/pull/2\01 https://github.com/org/repo/pull/2&#48;1 https://github.com/org/repo/pull/2%301"#,
    );
    assert!(encoded_tails.is_empty());
}

#[test]
fn thread_prs_separates_owned_and_mentioned_filters_non_pr_tools_and_uses_lean_rows() -> Result<()>
{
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
    // Unrelated `read_activity` tool output with PR URLs must NOT flood mentioned list.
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
    // PR-specific bash `gh pr` tool output IS captured, ignoring bare `#999`.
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

    // #700 (not_pr), #888 (read_activity noise), and #999 (bare in tool output) excluded; 4 unique mentioned PRs total.
    assert_eq!(reply.total_mentioned, 4);
    assert!(reply.has_more);
    assert_eq!(reply.mentioned.len(), 3);

    // Recency order: #510 (t1) -> infra#92 (m4) -> #412 (m2) -> (#405 truncated by limit=3)
    assert_eq!(reply.mentioned[0].number, 510);
    assert!(!reply.mentioned[0].owned);
    assert!(reply.mentioned[0].pr.is_none());
    assert!(reply.mentioned[0].needs_refresh);

    assert_eq!(reply.mentioned[1].number, 92);
    assert_eq!(reply.mentioned[1].owner, "acme");
    assert_eq!(reply.mentioned[1].repo, "infra");
    assert!(reply.mentioned[1].pr.is_some());
    assert!(
        reply.mentioned[1].needs_refresh,
        "5m-old OPEN preview should need refresh"
    );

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
