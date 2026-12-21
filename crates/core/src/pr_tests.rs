use serde_json::{Value, json};

const HEAD: &str = "d22594bf953132987cd025ed464d70137a0c2eab";
const NEXT_HEAD: &str = "a22594bf953132987cd025ed464d70137a0c2eab";
const FIRST: &str = "Review in progress.";
const SECOND: &str = "Found three issues; see the review threads.";

use crate::pr::{
    AutoMerge, Check, CheckState, Comment, CommentReview, Cursors, Event, MergeQueue, Review,
    ReviewVerdict, Snapshot, Thread, branch_path, classify, detail_pages, from_responses,
    parse_url, required_contexts, transitions, watch_events,
};

pub(crate) fn snapshot() -> Snapshot {
    Snapshot {
        url: "https://github.com/river-pilot/repo/pull/7".into(),
        node_id: "PR_kwDORiverPilot7".into(),
        number: 7,
        title: "Retry policy".into(),
        body: None,
        state: "OPEN".into(),
        draft: false,
        head_branch: "ada/retry".into(),
        head: "abcdef1234567890".into(),
        base: "main".into(),
        mergeable: "MERGEABLE".into(),
        merge_state: "BLOCKED".into(),
        merge_queue: None,
        merge_queue_enabled: false,
        auto_merge: None,
        review_decision: "REVIEW_REQUIRED".into(),
        merged_at: None,
        closed_at: None,
        additions: None,
        deletions: None,
        changed_files: None,
        checks: vec![
            Check {
                name: "lint".into(),
                state: CheckState::Passed,
                link: String::new(),
                required: false,
            },
            Check {
                name: "test".into(),
                state: CheckState::Pending,
                link: "https://github.com/river-pilot/repo/actions/runs/1/job/2".into(),
                required: false,
            },
        ],
        expected_checks: vec![],
        reviews: vec![],
        comments: vec![],
        threads: vec![],
        comment_review: None,
        reviewed_head_is_current: false,
    }
}

#[test]
fn urls_parse_to_owner_name_and_number() {
    let repo = parse_url("https://github.com/river-pilot/repo/pull/7").unwrap();
    assert_eq!(
        (repo.owner.as_str(), repo.name.as_str(), repo.number),
        ("river-pilot", "repo", 7)
    );
    assert!(parse_url("https://github.com/river-pilot/repo/issues/7").is_err());
    assert!(parse_url("river-pilot/repo#7").is_err());
}

#[test]
fn checks_classify_check_runs_and_status_contexts() {
    let run = classify(
        &json!({"name":"lint","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://x/job/9"}),
    );
    assert_eq!(
        (run.name.as_str(), run.state, run.link.as_str()),
        ("lint", CheckState::Failed, "https://x/job/9")
    );
    let context =
        classify(&json!({"context":"ci/circle","state":"PENDING","targetUrl":"https://c"}));
    assert_eq!(
        (context.name.as_str(), context.state),
        ("ci/circle", CheckState::Pending)
    );
    assert_eq!(
        classify(&json!({"name":"docs","conclusion":"SKIPPED"})).state,
        CheckState::Skipped
    );
    assert_eq!(
        classify(&json!({"name":"review","conclusion":"CANCELLED"})).state,
        CheckState::Cancelled
    );
    assert_eq!(
        classify(&json!({"name":"Build and test","workflowName":"Bazel","status":"IN_PROGRESS"}))
            .name,
        "Bazel / Build and test"
    );
}

#[test]
fn cancelled_checks_settle_without_failing() {
    let before = snapshot();
    let mut after = before.clone();
    after.checks[1].state = CheckState::Cancelled;
    assert_eq!(
        transitions(&before, &after, &[Event::ChecksSettled, Event::CheckFailed]),
        vec![Event::ChecksSettled]
    );
    assert_eq!(after.checks_word(), "cancelled");
    let summary = after.summary(None);
    assert!(
        summary.contains("0 failed · 0 pending · 0 skipped · 1 cancelled"),
        "{summary}"
    );
    assert!(
        summary
            .contains("cancelled: test https://github.com/river-pilot/repo/actions/runs/1/job/2"),
        "{summary}"
    );
}

#[test]
fn settling_and_failing_are_states_while_the_rest_are_transitions() {
    let before = snapshot();
    let mut after = before.clone();
    assert!(
        transitions(&before, &after, &Event::ALL).is_empty(),
        "nothing changed"
    );
    after.checks[1].state = CheckState::Failed;
    assert_eq!(
        transitions(&before, &after, &Event::ALL),
        vec![
            Event::ChecksSettled,
            Event::RequiredChecksSettled,
            Event::CheckFailed
        ],
        "with no required checks, every check counts"
    );
    assert_eq!(
        transitions(&before, &after, &[Event::ReviewChanged]),
        Vec::<Event>::new(),
        "only wanted events count"
    );
    let mut reviewed = before.clone();
    reviewed.reviews.push(Review {
        author: "review-bot".into(),
        state: "CHANGES_REQUESTED".into(),
        commit: before.head.clone(),
        at: "2026-09-25T01:00:00Z".into(),
    });
    reviewed.threads.push(Thread {
        path: "src/lib.rs".into(),
        line: Some(4),
        resolved: false,
        outdated: false,
        comments: vec![Comment {
            author: "review-bot".into(),
            body: "Handle the empty case.".into(),
            at: "2026-09-25T01:00:00Z".into(),
            last_edited_at: None,
            url: "https://c/1".into(),
        }],
    });
    assert_eq!(
        transitions(&before, &reviewed, &Event::ALL),
        vec![Event::ReviewChanged, Event::NewComments]
    );
    let mut pushed = before.clone();
    pushed.head = "fedcba".into();
    pushed.merge_state = "CLEAN".into();
    assert_eq!(
        transitions(&before, &pushed, &Event::ALL),
        vec![Event::MergeableChanged, Event::HeadMoved]
    );
    let mut merged = before.clone();
    merged.state = "MERGED".into();
    assert_eq!(
        transitions(&before, &merged, &[Event::Closed]),
        vec![Event::Closed]
    );
}

pub(crate) fn conflicting() -> Snapshot {
    let mut conflicting = snapshot();
    conflicting.mergeable = "CONFLICTING".into();
    conflicting.merge_state = "DIRTY".into();
    conflicting
}

#[test]
fn a_conflict_holds_when_wanted_and_turning_conflicting_wakes_every_watch() {
    let clean = snapshot();
    let conflicting = conflicting();
    assert_eq!(
        transitions(&clean, &conflicting, &Event::ALL),
        vec![Event::MergeableChanged, Event::Conflict]
    );
    assert_eq!(
        transitions(&conflicting, &conflicting, &[Event::Conflict]),
        vec![Event::Conflict],
        "an existing conflict holds when wanted"
    );
    let waiting_for_merge = [Event::Closed, Event::CheckFailed, Event::ReviewChanged];
    assert!(transitions(&clean, &conflicting, &waiting_for_merge).is_empty());
    assert_eq!(
        watch_events(&clean, &clean, &conflicting, &waiting_for_merge),
        vec![Event::Conflict],
        "a new conflict wakes a watch that did not ask for it"
    );
    assert!(
        watch_events(
            &conflicting,
            &conflicting,
            &conflicting,
            &[Event::HeadMoved]
        )
        .is_empty(),
        "an existing conflict does not end a watch that did not ask for it"
    );
    assert_eq!(
        watch_events(&conflicting, &clean, &conflicting, &[Event::Closed]),
        vec![Event::Conflict],
        "a conflict that returns after a resolution is new, whatever the baseline"
    );
    assert_eq!(
        watch_events(&clean, &clean, &conflicting, &[Event::Conflict]),
        vec![Event::Conflict],
        "reported once when also wanted"
    );

    let mut dirty_only = clean.clone();
    dirty_only.mergeable = "UNKNOWN".into();
    dirty_only.merge_state = "DIRTY".into();
    assert!(dirty_only.conflicting());
    let mut merged = conflicting.clone();
    merged.state = "MERGED".into();
    assert!(!merged.conflicting());
    assert!(watch_events(&clean, &clean, &merged, &[Event::Conflict]).is_empty());

    let summary = conflicting.summary(None);
    assert!(summary.contains("Merge conflicts with main"), "{summary}");
    assert!(!clean.summary(None).contains("Merge conflicts"));
}

fn queue_snapshot(state: &str, detail: Value) -> Snapshot {
    from_responses(
        "https://github.com/river-pilot/repo/pull/7",
        7,
        &json!({"state":state,"headRefOid":"abcdef1234567890","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN"}),
        &[json!({"data":{"repository":{"pullRequest":detail}}})],
        &[],
    )
}

fn removed(reason: &str, at: &str) -> Value {
    json!({"mergeQueueEntry":null,"timelineItems":{"nodes":[
        {"__typename":"RemovedFromMergeQueueEvent","reason":reason,"createdAt":at},
    ]}})
}

#[test]
fn merge_queue_entries_and_ejections_parse_from_the_detail_query() {
    let queued = queue_snapshot(
        "OPEN",
        json!({"mergeQueueEntry":{"state":"AWAITING_CHECKS","position":2,"enqueuedAt":"2026-10-28T16:00:00Z"},
            "timelineItems":{"nodes":[{"__typename":"AddedToMergeQueueEvent"}]}}),
    );
    assert_eq!(
        queued.merge_queue,
        Some(MergeQueue::Queued {
            position: Some(2),
            entry_state: "AWAITING_CHECKS".into(),
            enqueued_at: "2026-10-28T16:00:00Z".into(),
        })
    );
    assert_eq!(
        queued.record()["mergeQueue"],
        json!({"state":"queued","position":2,"entryState":"AWAITING_CHECKS","enqueuedAt":"2026-10-28T16:00:00Z"})
    );
    let summary = queued.summary(None);
    assert!(
        summary.contains("queued to merge (position 2)"),
        "{summary}"
    );
    assert!(!summary.contains("mergeable MERGEABLE"), "{summary}");
    assert!(summary.contains("does not await the user"), "{summary}");

    let ejected = queue_snapshot("OPEN", removed("merge_conflict", "2026-10-28T16:05:00Z"));
    assert_eq!(
        ejected.merge_queue,
        Some(MergeQueue::Ejected {
            reason: "merge_conflict".into(),
            at: "2026-10-28T16:05:00Z".into(),
        })
    );
    let summary = ejected.summary(None);
    assert!(
        summary.contains("mergeable MERGEABLE (CLEAN) · removed from merge queue (merge conflict)"),
        "{summary}"
    );
    assert!(summary.contains("needs attention"), "{summary}");

    for (state, detail) in [
        ("MERGED", removed("merged", "2026-10-28T16:05:00Z")),
        ("OPEN", removed("merged", "2026-10-28T16:05:00Z")),
        (
            "OPEN",
            json!({"mergeQueueEntry":null,"timelineItems":{"nodes":[{"__typename":"AddedToMergeQueueEvent"}]}}),
        ),
        (
            "OPEN",
            json!({"mergeQueueEntry":null,"timelineItems":{"nodes":[]}}),
        ),
        ("OPEN", json!({})),
    ] {
        let snapshot = queue_snapshot(state, detail);
        assert_eq!(snapshot.merge_queue, None, "{state}");
        assert!(snapshot.record()["mergeQueue"].is_null());
        assert!(!snapshot.summary(None).contains("merge queue"));
    }
}

#[test]
fn entering_the_queue_is_a_merge_state_change_and_leaving_it_unmerged_is_a_close() {
    let open = snapshot();
    let queue = |position| {
        Some(MergeQueue::Queued {
            position: Some(position),
            entry_state: "QUEUED".into(),
            enqueued_at: "2026-10-28T16:00:00Z".into(),
        })
    };
    let ejected = |at: &str| {
        Some(MergeQueue::Ejected {
            reason: "failed_checks".into(),
            at: at.into(),
        })
    };
    let mut queued = open.clone();
    queued.merge_queue = queue(3);
    assert_eq!(
        transitions(&open, &queued, &Event::ALL),
        vec![Event::MergeableChanged]
    );
    assert!(transitions(&open, &queued, &[Event::Closed]).is_empty());

    let mut advanced = queued.clone();
    advanced.merge_queue = queue(1);
    assert!(
        transitions(&queued, &advanced, &Event::ALL).is_empty(),
        "moving up the queue is not a change"
    );

    let mut removed = queued.clone();
    removed.merge_queue = ejected("2026-10-28T16:05:00Z");
    assert_eq!(
        transitions(&queued, &removed, &[Event::Closed, Event::MergeableChanged]),
        vec![Event::MergeableChanged, Event::Closed]
    );
    assert_eq!(
        transitions(&open, &removed, &[Event::Closed]),
        vec![Event::Closed],
        "queued and ejected between two polls"
    );
    assert!(
        transitions(&removed, &removed.clone(), &Event::ALL).is_empty(),
        "an old ejection does not wake a new watcher"
    );
    let mut again = removed.clone();
    again.merge_queue = ejected("2026-10-28T17:00:00Z");
    assert_eq!(
        transitions(&removed, &again, &[Event::Closed]),
        vec![Event::Closed]
    );

    let mut merged = queued.clone();
    merged.merge_queue = None;
    merged.state = "MERGED".into();
    assert_eq!(
        transitions(&queued, &merged, &[Event::Closed]),
        vec![Event::Closed]
    );
}

pub(crate) fn sticky_snapshot(body: &str, last_edited_at: Option<&str>, head: &str) -> Snapshot {
    from_responses(
        "https://github.com/river-pilot/repo/pull/7",
        7,
        &json!({"state":"OPEN", "headRefOid":head}),
        &[
            json!({"data":{"repository":{"pullRequest":{"comments":{"nodes":[{
                "author":{"login":"github-actions[bot]"},
                "body":body,
                "createdAt":"2026-10-20T01:00:00Z",
                "lastEditedAt":last_edited_at,
                "url":"https://github.com/river-pilot/repo/pull/7#issuecomment-1"
            }]}}}}}),
        ],
        &[],
    )
}

#[test]
fn sticky_comment_edits_wake_existing_comment_watchers() {
    let mut before = sticky_snapshot("Review queued.", None, HEAD);
    for (body, edited) in [
        (SECOND, "2026-10-20T01:10:00Z"),
        (FIRST, "2026-10-20T01:20:00Z"),
    ] {
        let after = sticky_snapshot(body, Some(edited), HEAD);
        assert_eq!(before.comments[0].url, after.comments[0].url);
        assert_eq!(before.comments[0].at, after.comments[0].at);
        assert_eq!(after.comments[0].last_edited_at.as_deref(), Some(edited));
        assert_eq!(
            transitions(&before, &after, &[Event::NewComments]),
            [Event::NewComments]
        );
        assert!(
            transitions(&before, &after, &[Event::ReviewChanged]).is_empty(),
            "an edited comment is not a review"
        );
        assert!(transitions(&after, &after, &[Event::NewComments]).is_empty());
        let summary = after.summary(Some(&before));
        assert!(
            summary.contains("github-actions[bot] [edited]"),
            "{summary}"
        );
        before = after;
    }
}
#[test]
fn comment_changes_compare_body_and_edit_time_not_author_or_creation_time() {
    let before = sticky_snapshot(FIRST, None, HEAD);
    let mut metadata_only = before.clone();
    metadata_only.comments[0].author = "renamed".into();
    metadata_only.comments[0].at = "2026-10-20T03:00:00Z".into();
    assert!(transitions(&before, &metadata_only, &[Event::NewComments]).is_empty());
    let mut body_only = before.clone();
    body_only.comments[0].body = SECOND.into();
    assert_eq!(
        transitions(&before, &body_only, &[Event::NewComments]),
        [Event::NewComments]
    );
    let mut timestamp_only = before.clone();
    timestamp_only.comments[0].last_edited_at = Some("2026-10-20T03:00:00Z".into());
    assert_eq!(
        transitions(&before, &timestamp_only, &[Event::NewComments]),
        [Event::NewComments]
    );
    assert!(timestamp_only.summary(Some(&before)).contains("[edited]"));
    let mut removed = before.clone();
    removed.comments.clear();
    assert!(transitions(&before, &removed, &[Event::NewComments]).is_empty());
}

#[test]
fn a_push_moves_the_head_and_nothing_else() {
    let before = sticky_snapshot(FIRST, None, HEAD);
    let after = sticky_snapshot(FIRST, None, NEXT_HEAD);
    assert_eq!(
        transitions(&before, &after, &Event::ALL),
        [Event::HeadMoved]
    );
}
#[test]
fn the_summary_names_failures_open_threads_and_what_is_new() {
    let before = snapshot();
    let mut after = before.clone();
    after.checks[1].state = CheckState::Failed;
    after.reviews.push(Review {
        author: "review-bot".into(),
        state: "CHANGES_REQUESTED".into(),
        commit: "0000000000".into(),
        at: "2026-09-25T01:00:00Z".into(),
    });
    after.threads.push(Thread {
        path: "src/lib.rs".into(),
        line: Some(4),
        resolved: false,
        outdated: true,
        comments: vec![Comment {
            author: "review-bot".into(),
            body: "Handle   the\nempty case.".into(),
            at: "2026-09-25T01:00:00Z".into(),
            last_edited_at: None,
            url: "https://c/1".into(),
        }],
    });
    after.threads.push(Thread {
        path: "src/old.rs".into(),
        line: None,
        resolved: true,
        outdated: false,
        comments: vec![],
    });
    let summary = after.summary(Some(&before));
    assert!(summary.contains("PR #7 Retry policy — OPEN"), "{summary}");
    assert!(
        summary.contains("1 passed · 1 failed · 0 pending"),
        "{summary}"
    );
    assert!(
        summary.contains("failed: test https://github.com/river-pilot/repo/actions/runs/1/job/2"),
        "{summary}"
    );
    assert!(
        summary.contains("review-bot CHANGES_REQUESTED on commit 00000000 (older commit)"),
        "{summary}"
    );
    assert!(
        summary.contains("Unresolved review threads: 1"),
        "{summary}"
    );
    assert!(
        summary.contains("src/lib.rs:4 (outdated) — review-bot [new]: Handle the empty case."),
        "{summary}"
    );
    assert_eq!(after.checks_word(), "failed");
    assert_eq!(after.record()["checks"], "failed");
}

fn comment_nodes(prefix: &str, range: std::ops::Range<u32>) -> Value {
    json!({"nodes": range
        .map(|n| json!({"author":{"login":"review-bot"},"body":format!("{prefix} {n}"),"createdAt":format!("2026-09-25T01:{:02}:{:02}Z", n / 60, n % 60),"url":format!("https://c/{prefix}/{n}")}))
        .collect::<Vec<_>>()})
}

fn page(
    comments: std::ops::Range<u32>,
    threads: Vec<Value>,
    next: Option<&str>,
    comments_next: Option<&str>,
) -> Value {
    json!({"data":{"repository":{"pullRequest":{
        "reviews":{"nodes":[]},
        "comments":{
            "pageInfo":{"hasNextPage":comments_next.is_some(),"endCursor":comments_next},
            "nodes":comment_nodes("issue", comments)["nodes"],
        },
        "reviewThreads":{
            "pageInfo":{"hasNextPage":next.is_some(),"endCursor":next},
            "nodes":threads,
        },
    }}}})
}

fn review_thread(path: &str, resolved: bool, comments: std::ops::Range<u32>) -> Value {
    json!({"isResolved":resolved,"isOutdated":false,"path":path,"line":1,"comments":comment_nodes(path, comments)})
}

type PageCursors = (Option<String>, Option<String>);

async fn fetch_all(pages: Vec<Value>) -> (Vec<PageCursors>, Snapshot) {
    let mut cursors = Vec::new();
    let mut remaining = pages.into_iter();
    let fetched = detail_pages(|next: Option<Cursors>| {
        let next = next.unwrap_or_default();
        cursors.push((next.threads, next.comments));
        let page = remaining.next().expect("fetched past the last page");
        async move { Ok(page) }
    })
    .await
    .unwrap();
    let view = json!({"title":"Retry policy","state":"OPEN","headRefOid":"abcdef1234567890"});
    let snapshot = from_responses(
        "https://github.com/river-pilot/repo/pull/7",
        7,
        &view,
        &fetched,
        &[],
    );
    (cursors, snapshot)
}

#[tokio::test]
async fn review_threads_past_the_first_page_are_visible_and_wake_watchers() {
    let resolved: Vec<Value> = (0..100)
        .map(|n| review_thread(&format!("src/done{n}.rs"), true, 0..1))
        .collect();
    let (_, before) = fetch_all(vec![page(0..1, resolved.clone(), None, None)]).await;
    let (cursors, after) = fetch_all(vec![
        page(0..1, resolved, Some("cursor-1"), None),
        page(
            0..0,
            vec![review_thread("src/late.rs", false, 0..1)],
            None,
            None,
        ),
    ])
    .await;
    assert_eq!(cursors, [(None, None), (Some("cursor-1".to_owned()), None)]);
    assert_eq!(after.comments, before.comments);
    assert_eq!(after.threads.len(), 101);
    let summary = after.summary(Some(&before));
    assert!(
        summary.contains("Unresolved review threads: 1"),
        "{summary}"
    );
    assert!(summary.contains("src/late.rs:1"), "{summary}");
    assert_eq!(
        transitions(&before, &after, &[Event::NewComments]),
        [Event::NewComments]
    );
}

#[tokio::test]
async fn edits_in_older_or_resolved_thread_comments_remain_visible() {
    let mut thread = review_thread("src/lib.rs", true, 0..2);
    thread["comments"]["nodes"][0]["lastEditedAt"] = json!("2026-10-20T01:00:00Z");
    let (_, before) = fetch_all(vec![page(0..1, vec![thread.clone()], None, None)]).await;
    assert!(!before.summary(None).contains("src/lib.rs"));
    for change in ["body", "lastEditedAt"] {
        let mut edited = thread.clone();
        edited["comments"]["nodes"][0][change] = json!("changed");
        let (_, after) = fetch_all(vec![page(0..1, vec![edited], None, None)]).await;
        assert_eq!(
            transitions(&before, &after, &[Event::NewComments]),
            [Event::NewComments]
        );
        let summary = after.summary(Some(&before));
        assert!(summary.contains("[edited]"), "{summary}");
        assert!(summary.contains("https://c/src/lib.rs/0"), "{summary}");
    }
}

#[tokio::test]
async fn old_edited_comments_survive_issue_comment_pagination() {
    let pages = |body: &str, end: u32| {
        let resolved = (0..100)
            .map(|n| review_thread(&format!("src/done{n}.rs"), true, 0..1))
            .collect();
        let mut first = page(0..100, resolved, Some("cursor-1"), Some("cursor-1"));
        let sticky = &mut first["data"]["repository"]["pullRequest"]["comments"]["nodes"][0];
        sticky["author"]["login"] = json!("github-actions");
        sticky["body"] = json!(body);
        vec![
            first,
            page(
                100..200,
                vec![review_thread("src/late.rs", false, 0..1)],
                None,
                Some("cursor-2"),
            ),
            page(200..end, Vec::new(), None, None),
        ]
    };
    let (_, mut before) = fetch_all(pages(FIRST, 201)).await;
    before.head = HEAD.into();
    let pending = FIRST.replace("in progress", "still in progress");
    for body in [SECOND, pending.as_str()] {
        let (cursors, mut after) = fetch_all(pages(body, 201)).await;
        after.head = HEAD.into();
        assert_eq!(
            cursors,
            [
                (None, None),
                (Some("cursor-1".into()), Some("cursor-1".into())),
                (None, Some("cursor-2".into())),
            ]
        );
        assert_eq!(after.comments.len(), 201);
        assert_eq!(after.threads.len(), 101);
        assert_eq!(
            after
                .comments
                .iter()
                .map(|comment| comment.url.clone())
                .collect::<Vec<_>>(),
            (0..201)
                .map(|n| format!("https://c/issue/{n}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            transitions(&before, &after, &[Event::NewComments]),
            [Event::NewComments]
        );
        let summary = after.summary(Some(&before));
        assert!(summary.contains("[edited]"), "{summary}");
        assert!(summary.contains("https://c/issue/0"), "{summary}");
    }
    let (_, after) = fetch_all(pages(&pending, 202)).await;
    assert_eq!(
        transitions(&before, &after, &[Event::NewComments]),
        [Event::NewComments]
    );
    let summary = after.summary(Some(&before));
    assert!(summary.contains("New or edited comments: 2"), "{summary}");
    assert!(summary.contains("https://c/issue/201"), "{summary}");
}

#[tokio::test]
async fn paginated_sticky_edits_update_the_snapshot() {
    let first = page(0..100, Vec::new(), None, Some("comments-1"));
    let mut last = page(100..201, Vec::new(), None, None);
    let sticky = &mut last["data"]["repository"]["pullRequest"]["comments"]["nodes"][100];
    sticky["author"]["login"] = json!("github-actions");
    sticky["body"] = json!(FIRST);
    sticky["lastEditedAt"] = json!("2026-10-20T01:00:00Z");
    let view = json!({"headRefOid": HEAD});
    let before = from_responses(
        "https://github.com/river-pilot/repo/pull/7",
        7,
        &view,
        &[first.clone(), last.clone()],
        &[],
    );
    for change in ["body", "lastEditedAt"] {
        let mut edited = last.clone();
        edited["data"]["repository"]["pullRequest"]["comments"]["nodes"][100][change] =
            json!(if change == "body" {
                SECOND
            } else {
                "2026-10-20T02:00:00Z"
            });
        let after = from_responses(
            "https://github.com/river-pilot/repo/pull/7",
            7,
            &view,
            &[first.clone(), edited],
            &[],
        );
        assert_eq!(after.comments.len(), 201);
        assert_eq!(
            transitions(&before, &after, &[Event::NewComments]),
            [Event::NewComments]
        );
        assert!(after.summary(Some(&before)).contains("[edited]"));
    }
}

#[tokio::test]
async fn issue_comment_pagination_rejects_a_cursor_cycle() {
    let mut requests = 0;
    let mut cursors = ["cursor-1", "cursor-2", "cursor-1"].into_iter();
    let error = detail_pages(|_| {
        requests += 1;
        let cursor = cursors.next().expect("fetched past the repeated cursor");
        async move { Ok(page(0..100, Vec::new(), None, Some(cursor))) }
    })
    .await
    .unwrap_err();
    assert_eq!(requests, 3);
    assert!(error.to_string().contains("repeated issue comment cursor"));
}

#[tokio::test]
async fn pagination_rejects_missing_or_empty_end_cursors() {
    for connection in ["comments", "reviewThreads"] {
        for cursor in [Value::Null, json!("")] {
            let mut response = page(0..1, Vec::new(), None, None);
            response["data"]["repository"]["pullRequest"][connection]["pageInfo"] =
                json!({"hasNextPage":true,"endCursor":cursor});
            let mut requests = 0;
            let error = detail_pages(|_| {
                requests += 1;
                let response = response.clone();
                async move { Ok(response) }
            })
            .await
            .unwrap_err();
            assert_eq!(requests, 1);
            assert!(error.to_string().contains("without an end cursor"));
        }
    }
}

#[tokio::test]
async fn review_thread_pagination_rejects_a_repeated_cursor() {
    let mut requests = 0;
    let error = detail_pages(|_| {
        requests += 1;
        async { Ok(page(0..1, Vec::new(), Some("same-cursor"), None)) }
    })
    .await
    .unwrap_err();
    assert_eq!(requests, 2);
    assert!(error.to_string().contains("repeated review thread cursor"));
}

#[tokio::test]
async fn new_comment_summaries_use_identity_even_at_the_same_timestamp() {
    let (_, before) = fetch_all(vec![page(0..1, Vec::new(), None, None)]).await;
    let mut after = before.clone();
    let mut added = before.comments[0].clone();
    added.url = "https://c/issue/second".into();
    after.comments = vec![added];
    assert_eq!(
        transitions(&before, &after, &[Event::NewComments]),
        [Event::NewComments]
    );
    let summary = after.summary(Some(&before));
    assert!(summary.contains("https://c/issue/second"), "{summary}");
}

#[tokio::test]
async fn new_comments_wake_watchers_when_their_windows_are_full() {
    let full = |issue: std::ops::Range<u32>, thread: std::ops::Range<u32>| {
        page(
            issue,
            vec![review_thread("src/lib.rs", false, thread)],
            None,
            None,
        )
    };
    let (_, before) = fetch_all(vec![full(0..50, 0..50)]).await;
    let (_, same) = fetch_all(vec![full(0..50, 0..50)]).await;
    assert!(transitions(&before, &same, &[Event::NewComments]).is_empty());
    let (_, issue) = fetch_all(vec![full(1..51, 0..50)]).await;
    assert_eq!(issue.comments.len(), before.comments.len());
    assert_eq!(
        transitions(&before, &issue, &[Event::NewComments]),
        [Event::NewComments]
    );
    let (_, thread) = fetch_all(vec![full(0..50, 1..51)]).await;
    assert_eq!(
        transitions(&before, &thread, &[Event::NewComments]),
        [Event::NewComments]
    );
    let summary = thread.summary(Some(&before));
    assert!(summary.contains("src/lib.rs 50"), "{summary}");
}

#[test]
fn required_checks_come_from_rulesets_and_branch_protection() {
    let rules = json!([
        {"type":"deletion","ruleset_id":1},
        {"type":"pull_request","parameters":{"required_approving_review_count":1}},
        {"type":"required_status_checks","parameters":{"required_status_checks":[
            {"context":"Agentic Pre-Merge","integration_id":4242},
            {"context":"CI","integration_id":4242}
        ]}}
    ]);
    let branch = json!({"protected":true,"protection":{"enabled":true,"required_status_checks":{
        "checks":[{"app_id":4242,"context":"Check file and diff sizes"},{"app_id":4242,"context":"CI"}],
        "contexts":["Check file and diff sizes","CI"],
        "enforcement_level":"everyone"
    }}});
    assert_eq!(
        required_contexts(&rules, &branch),
        ["Agentic Pre-Merge", "CI", "Check file and diff sizes"]
    );
    assert!(required_contexts(&json!([]), &json!({"protected":false})).is_empty());
}

fn rollup_snapshot(rollup: Value, required: &[&str]) -> Snapshot {
    let required: Vec<String> = required.iter().map(|name| (*name).to_owned()).collect();
    from_responses(
        "https://github.com/river-pilot/repo/pull/7",
        7,
        &json!({"state":"OPEN","headRefOid":"abcdef1234567890","statusCheckRollup":rollup}),
        &[],
        &required,
    )
}

#[test]
fn required_checks_settle_while_advisory_checks_still_run() {
    let rollup = |ci: &str| {
        json!([
            {"name":"CI","workflowName":"CI","status":"COMPLETED","conclusion":ci},
            {"name":"Build macOS app","workflowName":"River Pilot","status":"IN_PROGRESS","conclusion":""},
            {"context":"ci/size","state":"SUCCESS"},
        ])
    };
    let running = rollup_snapshot(rollup(""), &["CI", "ci/size"]);
    assert_eq!(
        running
            .checks
            .iter()
            .map(|check| (check.name.as_str(), check.required))
            .collect::<Vec<_>>(),
        [
            ("CI", true),
            ("River Pilot / Build macOS app", false),
            ("ci/size", true)
        ]
    );
    assert!(!running.required_checks_settled());
    let summary = running.summary(None);
    assert!(
        summary.contains("Required checks: 1 of 2 finished\n"),
        "{summary}"
    );
    assert!(summary.contains("pending: CI (required)"), "{summary}");
    assert!(
        summary.contains("pending: River Pilot / Build macOS app"),
        "{summary}"
    );
    assert!(!summary.contains("macOS app (required)"), "{summary}");

    let passed = rollup_snapshot(rollup("SUCCESS"), &["CI", "ci/size"]);
    assert_eq!(
        transitions(&running, &passed, &Event::ALL),
        [Event::RequiredChecksSettled]
    );
    assert!(
        passed
            .summary(None)
            .contains("Required checks: 2 of 2 finished (settled)")
    );

    let failed = rollup_snapshot(rollup("FAILURE"), &["CI", "ci/size"]);
    assert_eq!(
        transitions(&running, &failed, &Event::ALL),
        [Event::RequiredChecksSettled, Event::CheckFailed]
    );
    assert_eq!(
        failed
            .failed_required_checks()
            .map(|check| check.name.as_str())
            .collect::<Vec<_>>(),
        ["CI"]
    );
}

#[test]
fn a_required_check_that_has_not_reported_keeps_required_checks_unsettled() {
    let early = rollup_snapshot(
        json!([{"context":"ci/size","state":"SUCCESS"}]),
        &["CI", "ci/size"],
    );
    assert_eq!(early.expected_checks, ["CI"]);
    assert!(!early.required_checks_settled());
    assert!(
        early
            .summary(None)
            .contains("expected: CI (required, not reported yet)")
    );
    let none = rollup_snapshot(json!([]), &[]);
    assert!(!none.required_checks_settled(), "no checks have run yet");
}

#[test]
fn auto_merge_shows_armed_or_not_armed_and_persists_on_the_record() {
    let detail =
        |auto: Value| [json!({"data":{"repository":{"pullRequest":{"autoMergeRequest":auto}}}})];
    let view = json!({"state":"OPEN","headRefOid":"abcdef1234567890"});
    let url = "https://github.com/river-pilot/repo/pull/7";
    let idle = from_responses(url, 7, &view, &detail(Value::Null), &[]);
    assert_eq!(idle.auto_merge, None);
    assert!(idle.summary(None).contains("Auto-merge not armed."));
    assert!(idle.record()["autoMerge"].is_null());

    let armed = from_responses(
        url,
        7,
        &view,
        &detail(
            json!({"enabledAt":"2026-10-28T16:00:00Z","enabledBy":{"login":"ada"},"mergeMethod":"SQUASH"}),
        ),
        &[],
    );
    assert_eq!(
        armed.auto_merge,
        Some(AutoMerge {
            enabled_at: "2026-10-28T16:00:00Z".into(),
            enabled_by: "ada".into(),
            merge_method: "SQUASH".into(),
        })
    );
    let summary = armed.summary(None);
    assert!(
        summary.contains("Auto-merge armed by ada at 2026-10-28T16:00:00Z (SQUASH)"),
        "{summary}"
    );
    assert_eq!(armed.record()["autoMerge"]["enabledBy"], "ada");
}

#[test]
fn base_branches_are_percent_encoded_for_rest_paths() {
    assert_eq!(branch_path("main"), "main");
    assert_eq!(branch_path("ada/layer-1_v2.0"), "ada/layer-1_v2.0");
    assert_eq!(branch_path("release#1"), "release%231");
    assert_eq!(branch_path("100%?"), "100%25%3F");
    assert_eq!(branch_path("fix/é"), "fix/%C3%A9");
}

fn checks_page(range: std::ops::Range<u32>, next: Option<&str>) -> Value {
    let contexts: Vec<Value> = range
        .map(|n| json!({"__typename":"CheckRun","name":format!("job {n}"),"checkSuite":{"workflowRun":{"workflow":{"name":"CI"}}},"status":"COMPLETED","conclusion":"SUCCESS","detailsUrl":format!("https://github.com/river-pilot/repo/actions/runs/1/job/{n}")}))
        .collect();
    let mut response = page(0..0, Vec::new(), None, None);
    let pr = &mut response["data"]["repository"]["pullRequest"];
    pr["state"] = json!("OPEN");
    pr["headRefOid"] = json!(HEAD);
    pr["commits"] = json!({"nodes":[{"commit":{"statusCheckRollup":{"contexts":{
        "pageInfo":{"hasNextPage":next.is_some(),"endCursor":next},
        "nodes":contexts,
    }}}}]});
    response["data"]["rateLimit"] =
        json!({"remaining":4321,"limit":5000,"resetAt":"2026-11-03T21:30:06Z"});
    response
}

#[tokio::test]
async fn checks_past_the_first_hundred_come_from_later_pages_with_their_workflow_names() {
    let mut pages = vec![
        checks_page(0..100, Some("checks-1")),
        checks_page(100..170, None),
    ]
    .into_iter();
    let mut asked = Vec::new();
    let fetched = detail_pages(|next: Option<Cursors>| {
        asked.push(next);
        let page = pages.next().expect("fetched past the last page");
        async move { Ok(page) }
    })
    .await
    .unwrap();
    assert_eq!(
        asked,
        [
            None,
            Some(Cursors {
                checks: Some("checks-1".into()),
                ..Cursors::default()
            })
        ]
    );
    let view = crate::pr::view_from(&fetched).unwrap();
    let snapshot = from_responses(
        "https://github.com/river-pilot/repo/pull/7",
        7,
        &view,
        &fetched,
        &["job 150".into()],
    );
    assert_eq!(snapshot.checks.len(), 170);
    assert_eq!(snapshot.checks[150].name, "CI / job 150");
    assert!(snapshot.checks[150].required);
    assert!(snapshot.required_checks_settled());
}

#[test]
fn quota_reads_remaining_points_and_time_to_reset() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-03T21:00:06Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let rate = json!({"remaining":900,"limit":5000,"resetAt":"2026-11-03T21:30:06Z"});
    let quota = crate::pr::Quota::parse(&rate, now).unwrap();
    let at = tokio::time::Instant::now();
    assert_eq!((quota.remaining, quota.limit), (900, 5000));
    let resets_in = quota.reset.saturating_duration_since(at).as_secs();
    assert!((1795..=1800).contains(&resets_in), "{resets_in}");
    assert!(quota.low(at), "900 of 5000 is under a fifth");
    assert!(
        !crate::pr::Quota {
            remaining: 1000,
            ..quota
        }
        .low(at)
    );
}

#[test]
fn pages_from_two_heads_are_rejected() {
    let page = |head: &str| json!({"data":{"repository":{"pullRequest":{"headRefOid":head}}}});
    crate::pr::same_head(&[page("aaa"), page("aaa")]).unwrap();
    let error = crate::pr::same_head(&[page("aaa"), page("bbb")]).unwrap_err();
    assert!(
        error.to_string().contains("moved from aaa to bbb"),
        "{error}"
    );
}

#[tokio::test]
async fn batch_reads_keeps_first_page_for_paginated_prs_so_detail_pages_only_fetches_later_pages() {
    let batch_response = json!({
        "data": {
            "rateLimit": {"remaining": 4999, "limit": 5000, "resetAt": "2026-11-03T21:30:06Z"},
            "p0": {
                "pullRequest": {
                    "headRefOid": "aaa",
                    "reviewThreads": {"pageInfo": {"hasNextPage": true, "endCursor": "t1"}, "nodes": []},
                    "comments": {"pageInfo": {"hasNextPage": false}, "nodes": []},
                    "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"pageInfo": {"hasNextPage": false}, "nodes": []}}}}]}
                }
            }
        }
    });
    let mut reads = crate::pr::batch_reads(&batch_response, 1);
    let crate::pr::Read::Page(page1) = reads.remove(0) else {
        panic!("batch_reads must keep page 1 even when hasNextPage is true");
    };
    let second = json!({
        "data": {
            "repository": {
                "pullRequest": {
                    "headRefOid": "aaa",
                    "reviewThreads": {"pageInfo": {"hasNextPage": false}, "nodes": []},
                    "comments": {"pageInfo": {"hasNextPage": false}, "nodes": []},
                    "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"pageInfo": {"hasNextPage": false}, "nodes": []}}}}]}
                }
            }
        }
    });
    let mut first = Some(*page1);
    let mut remote_calls = Vec::new();
    let pages = crate::pr::detail_pages(|cursors| {
        let cached = if cursors.is_none() {
            first.take()
        } else {
            None
        };
        if cached.is_none() {
            remote_calls.push(cursors);
        }
        let second = second.clone();
        async move { Ok(cached.unwrap_or(second)) }
    })
    .await
    .unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(
        remote_calls,
        vec![Some(crate::pr::Cursors {
            threads: Some("t1".into()),
            comments: None,
            checks: None,
        })],
        "the batched first page is reused and only page 2 is fetched"
    );
}

#[test]
fn comment_review_verdict_transitions_and_head_currency() {
    let mut pending = snapshot();
    pending.head = HEAD.into();
    pending.comment_review = Some(CommentReview {
        label: "CI review".into(),
        reviewed_head: Some("d22594b".into()),
        verdict: ReviewVerdict::Pending,
        open_count: 0,
    });
    pending.reviewed_head_is_current = true;
    assert_eq!(pending.comment_review_verdict(), None);
    assert!(!pending.has_blocking_review_on_head());

    let mut blocking = pending.clone();
    blocking.comment_review = Some(CommentReview {
        label: "CI review".into(),
        reviewed_head: Some("d22594b".into()),
        verdict: ReviewVerdict::Blocking,
        open_count: 3,
    });
    assert!(blocking.has_blocking_review_on_head());
    assert_eq!(
        transitions(&pending, &blocking, &[Event::ReviewChanged]),
        vec![Event::ReviewChanged],
        "pending -> blocking wakes review_changed"
    );
    assert!(
        transitions(&blocking, &blocking, &[Event::ReviewChanged]).is_empty(),
        "unchanged blocking verdict does not repeat review_changed"
    );
    let summary = blocking.summary(None);
    assert!(
        summary.contains("CI review: blocking on commit d22594b (current head) · 3 open issues"),
        "{summary}"
    );

    let mut lgtm = blocking.clone();
    lgtm.comment_review = Some(CommentReview {
        label: "CI review".into(),
        reviewed_head: Some("d22594b".into()),
        verdict: ReviewVerdict::Lgtm,
        open_count: 0,
    });
    assert!(!lgtm.has_blocking_review_on_head());
    assert_eq!(
        transitions(&blocking, &lgtm, &[Event::ReviewChanged]),
        vec![Event::ReviewChanged]
    );

    // Pushing a new commit invalidates head currency without firing ReviewChanged.
    let mut pushed = blocking.clone();
    pushed.head = NEXT_HEAD.into();
    pushed.reviewed_head_is_current = false;
    assert!(!pushed.has_blocking_review_on_head());
    assert_eq!(
        transitions(&blocking, &pushed, &Event::ALL),
        vec![Event::HeadMoved]
    );
    assert!(
        pushed
            .summary(None)
            .contains("CI review: blocking on commit d22594b (not current head) · 3 open issues")
    );

    let mut failed = lgtm.clone();
    failed.comment_review = Some(CommentReview {
        label: "CI review".into(),
        reviewed_head: Some("d22594b".into()),
        verdict: ReviewVerdict::FailedRun,
        open_count: 0,
    });
    assert!(failed.has_blocking_review_on_head());
    assert_eq!(
        transitions(&lgtm, &failed, &[Event::ReviewChanged]),
        vec![Event::ReviewChanged]
    );
    assert!(
        failed.summary(None).contains(
            "CI review run FAILED on d22594b — no verdict (current head) · 0 open issues"
        )
    );
}

#[test]
fn native_changes_requested_on_current_head_counts_as_blocking_until_superseded() {
    let mut snap = snapshot();
    assert!(!snap.has_blocking_review_on_head());
    snap.reviews.push(Review {
        author: "reviewer".into(),
        state: "CHANGES_REQUESTED".into(),
        commit: "older-sha".into(),
        at: "2026-10-20T01:00:00Z".into(),
    });
    assert!(
        !snap.has_blocking_review_on_head(),
        "blocking review on an older commit is stale"
    );
    snap.reviews.push(Review {
        author: "reviewer".into(),
        state: "CHANGES_REQUESTED".into(),
        commit: snap.head.clone(),
        at: "2026-10-20T02:00:00Z".into(),
    });
    assert!(snap.has_blocking_review_on_head());
    snap.reviews.push(Review {
        author: "reviewer".into(),
        state: "COMMENTED".into(),
        commit: snap.head.clone(),
        at: "2026-10-20T02:05:00Z".into(),
    });
    assert!(
        snap.has_blocking_review_on_head(),
        "a follow-up COMMENTED review does not clear CHANGES_REQUESTED"
    );
    snap.reviews.push(Review {
        author: "reviewer".into(),
        state: "APPROVED".into(),
        commit: snap.head.clone(),
        at: "2026-10-20T02:10:00Z".into(),
    });
    assert!(
        !snap.has_blocking_review_on_head(),
        "an APPROVED review by the same author on current head clears it"
    );
}

#[test]
fn pr_body_parses_records_clips_and_leans_for_summary_vs_inspector() {
    let url = "https://github.com/river-pilot/repo/pull/7";

    // Present Markdown body -> preserved via view_from, Snapshot, record(), and lean_with_body(), stripped by lean().
    let page = json!({
        "data": {
            "repository": {
                "pullRequest": {
                    "id": "PR_7",
                    "url": url,
                    "number": 7,
                    "state": "OPEN",
                    "title": "Add PR descriptions",
                    "body": "## Summary\n\nAdds a collapsible **description** section.",
                    "headRefOid": HEAD,
                    "commits": {
                        "nodes": [{
                            "commit": {
                                "statusCheckRollup": {
                                    "contexts": {
                                        "nodes": [
                                            {"name": "build", "status": "COMPLETED", "conclusion": "SUCCESS"},
                                            {"name": "lint", "status": "COMPLETED", "conclusion": "FAILURE"}
                                        ]
                                    }
                                }
                            }
                        }]
                    }
                }
            }
        }
    });
    let view = crate::pr::view_from(std::slice::from_ref(&page)).expect("view_from");
    let with_body = from_responses(url, 7, &view, &[page], &[]);
    assert_eq!(
        with_body.body.as_deref(),
        Some("## Summary\n\nAdds a collapsible **description** section.")
    );
    let rec = with_body.record();
    assert_eq!(
        rec["body"],
        json!("## Summary\n\nAdds a collapsible **description** section.")
    );
    let inspector_row = crate::pr::lean_with_body(rec.clone());
    assert_eq!(inspector_row["body"], rec["body"]);
    assert_eq!(inspector_row["checkDetails"].as_array().unwrap().len(), 1);
    let summary_row = crate::pr::lean(rec);
    assert!(
        summary_row.get("body").is_none(),
        "pr::lean must omit body from compact summary surfaces: {summary_row}"
    );
    assert_eq!(summary_row["checkDetails"].as_array().unwrap().len(), 1);

    // Explicit empty body (`""`) -> preserved as Some("") and `"body": ""` so UI distinguishes
    // an empty PR description from an older daemon response lacking the field.
    let empty_body = from_responses(
        url,
        7,
        &json!({"state": "OPEN", "title": "Empty", "body": "", "headRefOid": HEAD}),
        &[],
        &[],
    );
    assert_eq!(empty_body.body.as_deref(), Some(""));
    assert_eq!(empty_body.record().get("body"), Some(&json!("")));

    // Absent body (legacy fixture / older daemon) -> None and omitted from record() & Snapshot JSON.
    let no_body = from_responses(
        url,
        7,
        &json!({"state": "OPEN", "title": "Legacy", "headRefOid": HEAD}),
        &[],
        &[],
    );
    assert_eq!(no_body.body, None);
    assert!(no_body.record().get("body").is_none());
    assert!(
        serde_json::to_value(&no_body)
            .unwrap()
            .get("body")
            .is_none()
    );

    // Oversized multibyte UTF-8 body is clipped cleanly to <= 64 KiB on a char boundary.
    let huge = "界".repeat(30_000); // 90,000 bytes
    let clipped = from_responses(
        url,
        7,
        &json!({"state": "OPEN", "title": "Huge", "body": huge, "headRefOid": HEAD}),
        &[],
        &[],
    );
    let body = clipped.body.as_deref().expect("clipped body present");
    assert!(body.len() <= 64 * 1024, "body len {}", body.len());
    assert!(body.ends_with('…'));
}

#[test]
fn same_observation_ignores_only_last_checked_at() {
    let mut first = snapshot().record();
    first["lastCheckedAt"] = json!("2026-12-20T00:00:00Z");
    first["error"] = Value::Null;

    let mut second = first.clone();
    second["lastCheckedAt"] = json!("2026-12-20T00:05:00Z");
    assert!(
        crate::pr::same_observation(&first, &second),
        "differing only in lastCheckedAt must be treated as unchanged"
    );

    let mut missing_ts = first.clone();
    missing_ts.as_object_mut().unwrap().remove("lastCheckedAt");
    assert!(crate::pr::same_observation(&first, &missing_ts));

    for (field, value) in [
        ("state", json!("MERGED")),
        ("checks", json!("failed")),
        ("reviewDecision", json!("APPROVED")),
        ("mergeable", json!("CONFLICTING")),
        ("additions", json!(42)),
        ("deletions", json!(7)),
        ("changedFiles", json!(3)),
        ("error", json!("rate limited")),
        ("unknownSince", json!("2026-12-20T00:05:00Z")),
    ] {
        let mut mutated = second.clone();
        mutated[field] = value;
        assert!(
            !crate::pr::same_observation(&first, &mutated),
            "changing {field} must be detected as a semantic change"
        );
    }
}

#[test]
fn from_responses_parses_diffstat_fields_and_distinguishes_zero_from_absent() {
    let url = "https://github.com/river-pilot/repo/pull/7";
    let populated = from_responses(
        url,
        7,
        &json!({
            "state": "OPEN",
            "title": "Line counts",
            "headRefOid": HEAD,
            "additions": 123,
            "deletions": 45,
            "changedFiles": 8,
        }),
        &[],
        &[],
    );
    assert_eq!(populated.additions, Some(123));
    assert_eq!(populated.deletions, Some(45));
    assert_eq!(populated.changed_files, Some(8));
    let record = populated.record();
    assert_eq!(record["additions"], 123);
    assert_eq!(record["deletions"], 45);
    assert_eq!(record["changedFiles"], 8);
    let lean_with_body = crate::pr::lean_with_body(record.clone());
    assert_eq!(lean_with_body["additions"], 123);
    assert_eq!(lean_with_body["deletions"], 45);
    assert_eq!(lean_with_body["changedFiles"], 8);
    let lean = crate::pr::lean(record);
    assert_eq!(lean["additions"], 123);
    assert_eq!(lean["deletions"], 45);
    assert_eq!(lean["changedFiles"], 8);

    // Binary/rename-only PR: explicit 0/0 is preserved as Some(0), distinct from absent.
    let binary = from_responses(
        url,
        7,
        &json!({
            "state": "OPEN",
            "title": "Add PNG assets",
            "headRefOid": HEAD,
            "additions": 0,
            "deletions": 0,
            "changedFiles": 3,
        }),
        &[],
        &[],
    );
    assert_eq!(binary.additions, Some(0));
    assert_eq!(binary.deletions, Some(0));
    assert_eq!(binary.changed_files, Some(3));
    let binary_record = binary.record();
    assert_eq!(binary_record["additions"], 0);
    assert_eq!(binary_record["deletions"], 0);
    assert_eq!(binary_record["changedFiles"], 3);

    // Legacy / minimal response without diffstat fields omits them from Snapshot and record().
    let legacy = from_responses(
        url,
        7,
        &json!({"state": "OPEN", "title": "Legacy", "headRefOid": HEAD}),
        &[],
        &[],
    );
    assert_eq!(legacy.additions, None);
    assert_eq!(legacy.deletions, None);
    assert_eq!(legacy.changed_files, None);
    let legacy_record = legacy.record();
    assert!(legacy_record.get("additions").is_none());
    assert!(legacy_record.get("deletions").is_none());
    assert!(legacy_record.get("changedFiles").is_none());
    let serialized = serde_json::to_value(&legacy).unwrap();
    assert!(serialized.get("additions").is_none());
    assert!(serialized.get("deletions").is_none());
    assert!(serialized.get("changedFiles").is_none());
}
