use std::{
    path::PathBuf,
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
    github_repositories,
    model::{RuntimeEvent, Status, Workspace},
    pr_report::{HEADER, Known, MAX_PRS, PrContext, fetch, mentions, read_listings, status_line},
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

/// A repository of an owner no other test uses, so GitHub's list for it,
/// which River Pilot holds for the whole process, is this test's alone.
fn unique_repo() -> String {
    format!("https://github.com/o{}/widgets", Uuid::new_v4().simple())
}

/// Holds GitHub's list for `repo`'s owner as read, naming only `repo`.
fn listed(repo: &str) {
    let path = repo.trim_start_matches("https://github.com/");
    let (owner, _) = path.split_once('/').unwrap();
    github_repositories::remember(owner, vec![path.to_owned()]);
}

/// What a thread whose workspace is `REPO` and whose attached PRs are
/// `prs` resolves references against, with GitHub's list for its owner read
/// and naming no other repository.
fn known(prs: &[&str]) -> Known {
    Known {
        workspace: Some(REPO.to_owned()),
        prs: PrContext::Known(prs.iter().map(|url| (*url).to_owned()).collect()),
        listed: Some(vec!["acme/widgets".into()]),
    }
}

#[test]
fn mentions_extract_urls_and_numbers_in_order_without_duplicates() {
    let text = "Opened https://github.com/acme/widgets/pull/185/files, then #186 (and #185 again). \
        Issue anchors like x#5 or #12a name nothing.";
    assert_eq!(
        mentions(text, &known(&[])),
        vec![
            "https://github.com/acme/widgets/pull/185",
            "https://github.com/acme/widgets/pull/186",
        ]
    );
    assert_eq!(
        mentions("#186 only", &Known::default()),
        Vec::<String>::new(),
        "#N needs the sender's repository"
    );
    assert_eq!(
        mentions("#9 at start", &known(&[])),
        vec![format!("{REPO}/pull/9")]
    );
}

#[test]
fn references_after_any_script_resolve_without_splitting_a_character() {
    let hardware = "https://github.com/acme/hardware";
    assert_eq!(
        mentions(
            "見て #999、確認済み:acme/hardware#12 и hardware#13 — «#14»",
            &known(&[]),
        ),
        vec![format!("{hardware}/pull/12"), format!("{hardware}/pull/13"),]
    );
    assert_eq!(
        mentions("見て #999", &known(&[])),
        vec![format!("{REPO}/pull/999")]
    );
}

#[test]
fn only_prose_names_a_pr_or_a_repository() {
    let hardware = "https://github.com/acme/hardware";
    let worked = known(&[&format!("{hardware}/pull/900")]);
    // Paths in code, a reference in a code block, and a link's text are not
    // prose: they name nothing, so #12 is the workspace's.
    let text = "Edited `hardware/MOVED.md`, `src/main.rs` and `origin/main`.\n\n\
        ```\nacme/hardware#5\n```\n\n[#13](https://example.com/13), then #12.";
    assert_eq!(mentions(text, &worked), vec![format!("{REPO}/pull/12")]);
    // Emphasis, quotation marks and brackets of any script before a number.
    assert_eq!(
        mentions("**#185**, “#186”, （#187） and PR—#188.", &known(&[])),
        (185..=188)
            .map(|n| format!("{REPO}/pull/{n}"))
            .collect::<Vec<_>>()
    );
    // A repository named at the end of a sentence still names it; one that is
    // only a path's first part does not.
    assert!(mentions("Merged in hardware. #540 is next.", &worked).is_empty());
    assert_eq!(
        mentions("Edited hardware/src; #540 next.", &worked),
        Vec::<String>::new(),
        "a two-part path in prose may be a repository, as in the chat"
    );
    // Part of a longer word is no name.
    assert!(mentions("caféhardware#1174", &worked).is_empty());
}

#[test]
fn a_pr_url_in_code_or_in_a_links_words_and_a_file_or_image_link_name_nothing() {
    let hardware = "https://github.com/acme/hardware";
    // A PR URL in code, in a code block, or as a link's words is no mention.
    let text = format!(
        "`{hardware}/pull/5`\n\n```\n{hardware}/pull/6\n```\n\n[{hardware}/pull/7](https://example.com)"
    );
    assert!(mentions(&text, &known(&[])).is_empty(), "{text}");
    // A GitHub link's target is.
    assert_eq!(
        mentions(&format!("[the fix]({hardware}/pull/8)"), &known(&[])),
        vec![format!("{hardware}/pull/8")]
    );
    // A workspace file's or an image's link names no repository and no PR,
    // so a bare number beside it is still the workspace's.
    let text = "[main.rs](src/main.rs#L12C4), [spec](docs/spec.md#2 \"Spec\"), \
        ![chart](out/chart.png) and ![diagram](https://github.com/other/assets/raw/main/a.png); \
        #12 next.";
    assert_eq!(mentions(text, &known(&[])), vec![format!("{REPO}/pull/12")]);
    // A code span on one line is no fence: what follows is still prose.
    assert_eq!(
        mentions("```code```\n\n#13 next.", &known(&[])),
        vec![format!("{REPO}/pull/13")]
    );
}

#[test]
fn a_plain_owner_repo_or_a_name_github_lists_twice_names_no_pr_of_the_workspace() {
    // `other-org/widgets` makes `widgets` ambiguous and names another
    // repository, so no number here is the workspace's.
    let text = "Working in other-org/widgets: widgets#8 is ready.\n\nNext: #9.";
    assert!(mentions(text, &known(&[])).is_empty());
    // A name two listed repositories share names neither, with or without a
    // space, and never the workspace's PR.
    let mut listed = known(&[]);
    listed.listed = Some(vec!["acme/provisioner".into(), "other/provisioner".into()]);
    assert!(mentions("provisioner #7 and provisioner#8", &listed).is_empty());
}

#[test]
fn a_qualified_reference_a_url_and_a_known_name_each_name_their_own_repository() {
    let hardware = "https://github.com/acme/hardware";
    assert_eq!(
        mentions(
            "acme/hardware#1174, then hardware#1175 and https://github.com/acme/hardware/pull/1176.",
            &known(&[]),
        ),
        vec![
            format!("{hardware}/pull/1174"),
            format!("{hardware}/pull/1175"),
            format!("{hardware}/pull/1176"),
        ]
    );
    // A repository the thread has PRs in is known by its name alone, with or
    // without a space before the number.
    let attached = known(&[&format!("{hardware}/pull/900")]);
    assert_eq!(
        mentions("hardware#1174 and hardware #1175", &attached),
        vec![
            format!("{hardware}/pull/1174"),
            format!("{hardware}/pull/1175")
        ]
    );
}

#[test]
fn until_githubs_list_is_read_a_word_before_a_number_may_be_a_repository() {
    // GitHub's list not read (not yet, offline, rate-limited): `hardware #1174`
    // may be hardware's PR, and so may `PR #12`; neither is the workspace's.
    let unread = Known {
        listed: None,
        ..known(&[])
    };
    for text in [
        "hardware #1174 merged.",
        "PR #12 merged.",
        "hardware#1174 merged.",
    ] {
        assert!(mentions(text, &unread).is_empty(), "{text}");
    }
    // A bare number, a qualified reference and a known name need no list.
    let hardware = "https://github.com/acme/hardware";
    let worked = Known {
        listed: None,
        ..known(&[&format!("{hardware}/pull/1")])
    };
    assert_eq!(
        mentions("#12, then (#13).", &unread),
        vec![format!("{REPO}/pull/12"), format!("{REPO}/pull/13")]
    );
    assert_eq!(
        mentions("acme/infra#14 merged.", &unread),
        vec!["https://github.com/acme/infra/pull/14"]
    );
    assert_eq!(
        mentions("hardware #15 merged.", &worked),
        vec![format!("{hardware}/pull/15")]
    );
    // Once the list is read and has no repository called PR, the word is
    // prose; `#1 #2` is two numbers whatever the list says.
    assert_eq!(
        mentions("PR #12 merged.", &known(&[])),
        vec![format!("{REPO}/pull/12")]
    );
    assert_eq!(
        mentions("#1 #2", &unread),
        vec![format!("{REPO}/pull/1"), format!("{REPO}/pull/2")]
    );
}

#[test]
fn indented_code_names_nothing_but_a_list_items_continuation_is_prose() {
    let hardware = "https://github.com/acme/hardware";
    // Indented code, after a blank line or at the start, is code.
    assert_eq!(
        mentions("    acme/hardware#1174\n\n#540 next.", &known(&[])),
        vec![format!("{REPO}/pull/540")]
    );
    assert_eq!(
        mentions("Ran:\n\n\tacme/hardware#1174\n\n#540 next.", &known(&[])),
        vec![format!("{REPO}/pull/540")]
    );
    // An indented line that continues a paragraph, or a list item, is prose.
    assert_eq!(
        mentions("Merged\n    acme/hardware#1174 today.", &known(&[])),
        vec![format!("{hardware}/pull/1174")]
    );
    assert_eq!(
        mentions("- Merged:\n\n    acme/hardware#1174 today.", &known(&[])),
        vec![format!("{hardware}/pull/1174")]
    );
    // Code inside a list item is four columns past its content.
    assert_eq!(
        mentions(
            "1. Ran:\n\n       acme/hardware#1174\n\n#540 next.",
            &known(&[])
        ),
        vec![format!("{REPO}/pull/540")]
    );
    // After the list ends, indented code is code again.
    assert_eq!(
        mentions(
            "- item\n\nDone.\n\n    acme/hardware#1174\n\n#540 next.",
            &known(&[])
        ),
        vec![format!("{REPO}/pull/540")]
    );
}

/// The cases in `apps/desktop/tests/fixtures/pr-references.json`, which
/// `tests/pr-reference-fixtures.test.tsx` holds the chat's links to: a
/// status line names what a link in the sender's chat would.
#[test]
fn the_shared_reference_fixtures_name_what_the_chat_links() -> Result<()> {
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
    let cases = fixtures["cases"].as_array().unwrap();
    assert!(cases.len() >= 20, "{} cases", cases.len());
    for case in cases {
        let known = Known {
            workspace: fixtures["workspace"].as_str().map(str::to_owned),
            prs: strings(&case["prs"]).map_or(PrContext::Unknown, PrContext::Known),
            listed: strings(&case["listed"]),
        };
        assert_eq!(
            mentions(case["text"].as_str().unwrap(), &known),
            strings(&case["expected"]).unwrap(),
            "{}",
            case["name"]
        );
    }
    Ok(())
}

#[test]
fn code_html_and_escapes_name_nothing_in_any_markdown_container() {
    let workspace_540 = vec![format!("{REPO}/pull/540")];
    for text in [
        // Indented code in a quotation, and fenced code in one or in a list item.
        ">     acme/hardware#1174\n\n#540 next.",
        "> ```\n> acme/hardware#1174\n> ```\n\n#540 next.",
        "- Ran:\n\n  ```\n  acme/hardware#1174\n  ```\n\n#540 next.",
        // HTML, and math.
        "<div>acme/hardware#1174</div>\n\n#540 next.",
        "$acme/hardware#1174$ and #540 next.",
    ] {
        assert_eq!(mentions(text, &known(&[])), workspace_540, "{text}");
    }
    // A quotation's prose is prose.
    assert_eq!(
        mentions("> acme/hardware#1174 merged.", &known(&[])),
        vec!["https://github.com/acme/hardware/pull/1174"]
    );
    // An escaped `#` is no reference; a text with an entity, such as an
    // encoded `#`, holds none, as the chat links nothing in it.
    assert_eq!(
        mentions("\\#109 and #111.", &known(&[])),
        vec![format!("{REPO}/pull/111")]
    );
    assert!(mentions("&#35;110 and #111.", &known(&[])).is_empty());
    assert_eq!(
        mentions("&#35;110 and *then* #111.", &known(&[])),
        vec![format!("{REPO}/pull/111")]
    );
}

#[test]
fn a_heading_names_a_repository_but_holds_no_reference() {
    assert_eq!(
        mentions("# Heading #101\n\n#102 next.", &known(&[])),
        vec![format!("{REPO}/pull/102")]
    );
    // As in the chat, a heading's `owner/repo` makes other numbers ambiguous.
    assert!(mentions("# acme/hardware\n\n#540 next.", &known(&[])).is_empty());
}

#[tokio::test]
async fn a_list_that_fails_or_stalls_is_not_asked_for_again_by_the_next_message() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let stalled = unique_repo();
    let failing = unique_repo();
    let owner = |repo: &str| {
        repo.trim_start_matches("https://github.com/")
            .split_once('/')
            .unwrap()
            .0
            .to_owned()
    };
    let sender = thread(&mut store, Some(&stalled))?;
    store_pr(&mut store, &sender, &format!("{failing}/pull/1"), 5)?;
    let mut unlisted = store.unlisted_owners(&sender);
    unlisted.sort();
    let mut expected = vec![owner(&stalled), owner(&failing)];
    expected.sort();
    assert_eq!(unlisted, expected);
    // One list never arrives within the wait, the other fails.
    let started = Instant::now();
    let stalled_owner = owner(&stalled);
    read_listings(unlisted, started + Duration::from_millis(50), |listed| {
        let stalls = listed == stalled_owner;
        async move {
            if stalls {
                std::future::pending::<()>().await;
            }
            bail!("gh: API rate limit exceeded")
        }
    })
    .await;
    assert!(started.elapsed() < Duration::from_secs(2));
    // The next message waits on neither.
    assert!(store.unlisted_owners(&sender).is_empty());
    Ok(())
}

#[test]
fn a_name_that_does_not_resolve_names_no_pr_rather_than_the_workspaces() {
    // No PR, URL or listing makes `hardware` a repository: `hardware#1174`
    // is not the workspace's #1174.
    assert!(mentions("hardware#1174 merged.", &known(&[])).is_empty());
    // Once GitHub's list for the owner is read, the name resolves there.
    let mut listed = known(&[]);
    listed.listed = Some(vec!["acme/widgets".into(), "acme/hardware".into()]);
    assert_eq!(
        mentions("hardware#1174 merged.", &listed),
        vec!["https://github.com/acme/hardware/pull/1174"]
    );
    // A name two repositories share names neither.
    let shared = known(&[
        "https://github.com/acme/hardware/pull/1",
        "https://github.com/other/hardware/pull/2",
    ]);
    assert!(mentions("hardware#1174 and hardware #1175", &shared).is_empty());
}

#[test]
fn a_bare_number_names_the_threads_own_pr_and_otherwise_only_an_unambiguous_one() {
    let hardware = "https://github.com/acme/hardware";
    // The thread's attached PR with that number decides its repository.
    let attached = known(&[&format!("{hardware}/pull/1137"), &format!("{REPO}/pull/12")]);
    assert_eq!(
        mentions("#1137 merged; #12 next.", &attached),
        vec![format!("{hardware}/pull/1137"), format!("{REPO}/pull/12")]
    );
    // Two attached PRs with that number: no status rather than the wrong one.
    let both = known(&[
        &format!("{hardware}/pull/1137"),
        &format!("{REPO}/pull/1137"),
    ]);
    assert!(mentions("#1137 merged.", &both).is_empty());
    // None attached: the workspace's, unless the text names another repository.
    assert_eq!(
        mentions("PR #1138 merged.", &known(&[])),
        vec![format!("{REPO}/pull/1138")]
    );
    for text in [
        "acme/hardware#1137 merged; #1138 next.",
        "See https://github.com/acme/hardware for #1138.",
    ] {
        assert_eq!(
            mentions(text, &known(&[])),
            [format!("{hardware}/pull/1137")]
                .into_iter()
                .filter(|_| text.contains("#1137"))
                .collect::<Vec<_>>(),
            "{text}"
        );
    }
    // A repository the thread works with, named in the text, makes another
    // number ambiguous too; its own attached number still resolves.
    let worked = known(&[&format!("{hardware}/pull/1137")]);
    assert_eq!(
        mentions("hardware: #1137 is in, #1138 is not.", &worked),
        vec![format!("{hardware}/pull/1137")]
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
    let path = repo.trim_start_matches("https://github.com/");
    assert!(
        lines[1].starts_with(&format!("PR {path}#1 · 2 passed · 1 failed")),
        "{}",
        lines[1]
    );
    assert!(!lines[1].contains("checked"), "{}", lines[1]);
    assert_eq!(
        lines[2],
        format!("PR {path}#2 · status unavailable: not read from GitHub yet")
    );
    assert_eq!(lines[MAX_PRS + 1], "+2 more PRs not checked");
    assert_eq!(store.pr_report(&sender, "No PRs here."), None);
    Ok(())
}

#[test]
fn a_status_block_follows_the_senders_own_pr_into_its_repository() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let workspace = unique_repo();
    let other = unique_repo();
    let sender = thread(&mut store, Some(&workspace))?;
    // The sender's PR #1137 is in another repository than its workspace's.
    store_pr(&mut store, &sender, &format!("{other}/pull/1137"), 5)?;
    let block = store.pr_report(&sender, "#1137 merged.").unwrap();
    let path = other.trim_start_matches("https://github.com/");
    assert_eq!(
        block.lines().nth(1),
        Some(format!("PR {path}#1137 · 2 passed · 1 failed (River Pilot / macOS build) · 1 pending · review required · CONFLICTING · head 7b92a94").as_str())
    );
    // With a PR of that number in its workspace too, which one is meant is
    // unknown: no status rather than another PR's.
    store_pr(&mut store, &sender, &format!("{workspace}/pull/1137"), 5)?;
    assert_eq!(store.pr_report(&sender, "#1137 merged."), None);
    // A qualified reference still names its repository.
    let block = store
        .pr_report(&sender, &format!("{path}#1137 merged."))
        .unwrap();
    assert!(block.contains(&format!("PR {path}#1137 · ")), "{block}");
    Ok(())
}

#[test]
fn a_delegated_child_reports_the_pr_it_attached_though_its_ancestor_holds_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let workspace = unique_repo();
    let other = unique_repo();
    let parent = thread(&mut store, Some(&workspace))?;
    let child = thread(&mut store, Some(&workspace))?;
    let warp = store.create_warp("Hardware")?;
    for id in [&parent, &child] {
        store.assign_warp(id, Some(&warp.id))?;
    }
    store.delegate(&child, &parent)?;
    // Attached by the child, held by the parent with the child as `via`.
    store_pr(&mut store, &child, &format!("{other}/pull/1137"), 5)?;
    assert_eq!(store.prs(&parent)?[0]["via"], child);
    let path = other.trim_start_matches("https://github.com/");
    for sender in [&child, &parent] {
        let block = store.pr_report(sender, "#1137 merged.").unwrap();
        assert!(block.contains(&format!("PR {path}#1137 · ")), "{block}");
    }
    // Made independent, the child still attached it: its reports and its
    // chat's details resolve #1137 there, whatever its parent is now.
    store.make_independent(&child)?;
    assert!(store.thread(&child)?.parent.is_none());
    let block = store.pr_report(&child, "#1137 merged.").unwrap();
    assert!(block.contains(&format!("PR {path}#1137 · ")), "{block}");
    Ok(())
}

#[test]
fn another_hosts_thread_names_no_pr_of_the_workspace_by_a_bare_number() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let workspace = unique_repo();
    let sender = thread(&mut store, Some(&workspace))?;
    listed(&workspace);
    // This host holds the thread's PRs: #12 is the workspace's.
    assert!(store.pr_report(&sender, "#12 merged.").is_some());
    // A thread another host owns has its PRs there, which this host does not
    // know: #12 and a short name may refer to another owner's repository.
    store.conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','another-host') WHERE id=?1",
        [&sender],
    )?;
    assert_eq!(store.pr_report(&sender, "#12 merged."), None);
    let path = workspace.trim_start_matches("https://github.com/");
    let short_name = path.split('/').nth(1).unwrap();
    assert_eq!(
        store.pr_report(&sender, &format!("{short_name}#12 merged.")),
        None
    );
    // A qualified reference still names its repository.
    assert!(
        store
            .pr_report(&sender, &format!("{path}#12 merged."))
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn stale_records_are_fetched_and_fresh_ones_are_not() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let repo = unique_repo();
    let sender = thread(&mut store, Some(&repo))?;
    listed(&repo);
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
    let path = repo.trim_start_matches("https://github.com/");
    assert!(lines[2].starts_with(&format!("PR {path}#2 ·")), "{report}");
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
    let path = repo.trim_start_matches("https://github.com/");
    assert_eq!(
        lines[1],
        format!("PR {path}#1 · status unavailable: GitHub did not answer within 4s")
    );
    assert_eq!(
        lines[2],
        format!("PR {path}#2 · status unavailable: gh: Could not resolve to a PullRequest")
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
    listed(&repo);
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
    let path = repo.trim_start_matches("https://github.com/");
    assert!(
        block.contains(&format!("PR {path}#185 · 2 passed · 1 failed")),
        "{block}"
    );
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
