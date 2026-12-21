use std::{
    sync::{Arc, Barrier},
    time::{Duration, SystemTime},
};

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::json;
use uuid::Uuid;

use crate::{
    analytics::LogHistogram,
    briefs,
    compose::{Compose, Draft},
    config, credentials,
    daily::{DailyFile, DailyOp, FileKind},
    delegation::ExternalTeamCaller,
    events_archive::{self, Batch, ColdEvent, Limits, Report},
    files::{self, Files},
    github_repositories,
    link::conn::{Liveness, max_line_bytes, read_lines},
    log, loopback, made_images,
    message::PageReply,
    model::Workspace,
    pr::{Review, Snapshot},
    pr_mentions,
    pr_report::Known,
    projector::Folds,
    redact, reset_fs,
    simulator::hid,
    snapshot,
    store::Store,
    sync::{TailArgs, WANT, tail_folded},
    team_sharing::{auth::ExternalCallerIdentity, db::TeamSharingDb},
    warps::{RETIRED_GAP, retired_slots},
    worktree_cleanup,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() as usize) % bound
        }
    }

    fn next_i64(&mut self) -> i64 {
        self.next_u64() as i64
    }

    fn next_bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.next_usize(max_len + 1);
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let v = self.next_u64().to_le_bytes();
            let take = (len - out.len()).min(v.len());
            out.extend_from_slice(&v[..take]);
        }
        out
    }

    fn next_adversarial_str(&mut self, max_tokens: usize) -> String {
        const TOKENS: &[&str] = &[
            "",
            " ",
            "\n",
            "\r\n",
            "\t",
            "\0",
            "/",
            "=",
            "\"",
            "'",
            "<",
            ">",
            "<a href=\"javascript:alert(1)\">",
            "<img src=\"x\" alt='y' disabled / = >",
            "https://github.com/org/repo/pull/42",
            "api.github.com/repos/a/b/pulls/99",
            "HTTPS://:tok_1234567890@host.example/repo",
            "Authorization: Basic dXNlcjpwYXNzMTIzNDU=",
            "Authorization: Token tok_abcdefghijklmnop",
            "Bearer abcdefghijklmnopqrstuvwxyz",
            "-----BEGIN PRIVATE KEY-----\nMIIE",
            "org/repo#123",
            "é",
            "🚀",
            "日本語テスト",
            "a\u{0301}b\u{200d}c",
            "0123456789",
            ":",
            "-",
            "#",
            "?",
            "@",
            "..",
            ".git",
        ];
        let count = self.next_usize(max_tokens + 1);
        let mut s = String::new();
        for _ in 0..count {
            if self.next_usize(4) == 0 {
                let code = (self.next_u64() % 0x11_0000) as u32;
                if let Some(ch) = char::from_u32(code) {
                    s.push(ch);
                }
            } else {
                s.push_str(TOKENS[self.next_usize(TOKENS.len())]);
            }
        }
        s
    }
}

fn make_thread(store: &mut Store, cwd: &std::path::Path, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        title,
        Workspace {
            cwd: cwd.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

#[test]
fn cyclic_parent_thread_lineage_and_pr_owner_terminate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let a = make_thread(&mut store, dir.path(), "Thread A")?;
    let b = make_thread(&mut store, dir.path(), "Thread B")?;

    let mut ta = store.thread(&a)?;
    ta.parent = Some(b.clone());
    ta.delegation = Some(crate::model::Delegation::Working);
    store.save_thread(&ta)?;

    let mut tb = store.thread(&b)?;
    tb.parent = Some(a.clone());
    tb.delegation = Some(crate::model::Delegation::Working);
    store.save_thread(&tb)?;

    let lineage = store.thread_lineage(&a)?;
    assert_eq!(lineage.len(), 2);
    assert_eq!(lineage[0].id, a);
    assert_eq!(lineage[1].id, b);

    let owner = store.pr_owner(&a)?;
    assert_eq!(owner, b);

    ta.parent = Some(a.clone());
    store.save_thread(&ta)?;
    assert_eq!(store.thread_lineage(&a)?.len(), 1);
    assert_eq!(store.pr_owner(&a)?, a);
    Ok(())
}

#[test]
fn patch_inner_multi_child_retired_rebase_is_atomic_and_consistent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;

    let existing = make_thread(&mut store, dir.path(), "Old retired")?;
    store.patch(json!({"id": existing, "placement": "retired"}))?;
    let mut old_retired = store.thread(&existing)?;
    old_retired.position = i64::MAX - 2 * RETIRED_GAP;
    store.save_thread(&old_retired)?;

    let parent = make_thread(&mut store, dir.path(), "Parent")?;
    let mut children = Vec::new();
    for i in 0..3 {
        let child = make_thread(&mut store, dir.path(), &format!("Child {i}"))?;
        let mut row = store.thread(&child)?;
        row.parent = Some(parent.clone());
        row.delegation = Some(crate::model::Delegation::Finished);
        store.save_thread(&row)?;
        children.push(child);
    }

    store.patch(json!({"id": parent, "placement": "retired"}))?;

    let mut positions: Vec<i64> = std::iter::once(existing)
        .chain(std::iter::once(parent))
        .chain(children)
        .map(|id| store.thread(&id).map(|t| t.position))
        .collect::<Result<_>>()?;
    let original_order = positions.clone();
    positions.sort_unstable();
    positions.dedup();
    assert_eq!(
        positions.len(),
        5,
        "all 5 retired threads must hold distinct positions: {original_order:?}"
    );
    assert!(
        original_order.windows(2).all(|w| w[0] < w[1]),
        "positions must stay strictly increasing after rebase: {original_order:?}"
    );
    assert!(
        *positions.last().unwrap() < i64::MAX - RETIRED_GAP,
        "rebased positions must stay far below i64::MAX: {positions:?}"
    );
    Ok(())
}

#[test]
fn open_store_with_null_retired_position_succeeds() -> Result<()> {
    let dir = tempfile::tempdir()?;
    {
        let mut store = Store::open(dir.path())?;
        let tid = make_thread(&mut store, dir.path(), "Legacy retired")?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {
                "id": "keep-nonempty",
                "threadId": tid,
                "kind": "assistant",
                "state": "complete",
                "text": "non-empty retired thread",
            }
        }))?;
        store.patch(json!({"id": tid, "placement": "retired"}))?;
        store.conn.execute(
            "UPDATE threads SET body = json_remove(body, '$.position') WHERE id = ?1",
            [&tid],
        )?;
        store
            .conn
            .execute("DELETE FROM maintenance WHERE task = 'retired_spacing'", [])?;
    }
    let reopened = Store::open(dir.path())?;
    let threads = reopened.threads()?;
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].position, 0);
    Ok(())
}

#[test]
fn store_atomically_rolls_back_needs_outbox() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    store
        .needs_outbox
        .borrow_mut()
        .insert(("t0".into(), "q0".into()), json!({"id": "q0"}));

    let res: Result<()> = store.atomically("rollback_needs_test", |s| {
        s.needs_outbox
            .borrow_mut()
            .insert(("t1".into(), "q1".into()), json!({"id": "q1"}));
        anyhow::bail!("forced rollback")
    });
    assert!(res.is_err());
    let outbox = store.needs_outbox.borrow();
    assert!(outbox.contains_key(&("t0".into(), "q0".into())));
    assert!(!outbox.contains_key(&("t1".into(), "q1".into())));
    Ok(())
}

#[test]
fn write_workspace_inserts_when_workspaces_row_missing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = make_thread(&mut store, dir.path(), "Workspace thread")?;
    store
        .conn
        .execute("DELETE FROM workspaces WHERE thread_id = ?1", [&tid])?;
    assert_eq!(store.workspace_generation(&tid)?, 0);

    store.bind(
        &tid,
        Workspace {
            cwd: dir.path().to_string_lossy().into_owned(),
            repository: Some("https://github.com/org/repo".into()),
            branch: Some("main".into()),
            head: Some("deadbeef".into()),
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    assert!(
        store.workspace_generation(&tid)? > 0,
        "refreshing an existing cwd with no workspaces row must insert one"
    );
    Ok(())
}

#[test]
fn events_archive_zero_row_limit_percentile_and_corrupt_bounds() -> Result<()> {
    let report = Report {
        threads: 1,
        segments: 1,
        rows: 3,
        bytes: 100,
        stored: 50,
        holds: vec![
            Duration::from_millis(1),
            Duration::from_millis(5),
            Duration::from_millis(9),
        ],
    };
    assert_eq!(report.hold_percentile(f64::NAN), Duration::from_millis(1));
    assert_eq!(report.hold_percentile(-5.0), Duration::from_millis(1));
    assert_eq!(report.hold_percentile(0.0), Duration::from_millis(1));
    assert_eq!(report.hold_percentile(1.0), Duration::from_millis(9));
    assert_eq!(report.hold_percentile(2.5), Duration::from_millis(9));
    assert_eq!(
        report.hold_percentile(f64::INFINITY),
        Duration::from_millis(9)
    );

    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = make_thread(&mut store, dir.path(), "Cold archive")?;
    store.conn.execute(
        "INSERT INTO events(at, thread_id, body) VALUES('2020-01-01T00:00:00.000Z', ?1, ?2)",
        rusqlite::params![
            &tid,
            json!({"kind": "modelItem", "item": {"type": "message"}}).to_string()
        ],
    )?;
    store.conn.execute(
        "INSERT INTO events(at, thread_id, body) VALUES('2020-01-01T00:01:00.000Z', ?1, ?2)",
        rusqlite::params![&tid, json!({"kind": "compaction"}).to_string()],
    )?;

    let batch = store
        .next_cold_batch(
            &tid,
            &Limits {
                rows: 0,
                bytes: 1024,
                min_age: Duration::ZERO,
            },
        )?
        .expect("cold batch expected");
    assert!(
        !batch.rows.is_empty() || batch.done,
        "rows == 0 limit must never return an empty unfinished batch"
    );

    let encoded = events_archive::encode_segment(&Batch {
        thread_id: tid.clone(),
        rows: vec![ColdEvent {
            seq: 1,
            at: "2020-01-01T00:00:00Z".into(),
            thread_id: tid.clone(),
            body: "{}".into(),
        }],
        through: 2,
        anchor: None,
        done: true,
    })?;
    store.conn.execute(
        "INSERT INTO events_archive_segments(thread_id, first_seq, last_seq, rows, bytes, stored, sha256, data)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            encoded.segment.thread_id,
            encoded.segment.first_seq,
            encoded.segment.last_seq,
            i64::MAX,
            encoded.segment.bytes,
            encoded.segment.stored,
            encoded.segment.sha256,
            encoded.data
        ],
    )?;
    let mut bad_segment = encoded.segment.clone();
    bad_segment.rows = i64::MAX;
    assert!(events_archive::load(&store.conn, &bad_segment).is_err());
    bad_segment.rows = 0;
    assert!(events_archive::load(&store.conn, &bad_segment).is_err());
    Ok(())
}

#[tokio::test]
async fn sync_tail_folded_rejects_excessive_want_and_log_prune_edge_cases() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let args = TailArgs {
        generation: String::new(),
        after: 0,
        want: (0..=WANT).map(|i| format!("t-{i}")).collect(),
        limit_bytes: Some(4096),
    };
    assert!(tail_folded(&core, args).is_err());

    let store = core.state.store.lock();
    assert_eq!(log::prune(&store.conn, 0, 0)?, 0);
    assert_eq!(log::prune(&store.conn, 5, -10)?, 0);
    Ok(())
}

#[test]
fn overflow_and_utf8_truncation_guards_never_panic() -> Result<()> {
    let now = Utc::now();
    assert_eq!(
        worktree_cleanup::due(now, Some(now), u32::MAX),
        DateTime::<Utc>::MAX_UTC
    );

    let t2 = tokio::time::Instant::now();
    let t1 = t2 + Duration::from_secs(5);
    let mut folds = Folds::default();
    folds.folded("t1".into(), t1, t2);

    let reply = PageReply {
        host: Some("mac".into()),
        path: "page.html".into(),
        sha256: "🚀🔥✨🎯💡⚡".into(),
        text: "hello".into(),
        data: None,
        reviewed: true,
    };
    assert!(reply.prompt_body()?.contains("Reply from page"));

    let snap = Snapshot {
        url: "https://github.com/org/repo/pull/1".into(),
        node_id: String::new(),
        number: 1,
        title: "Emoji commit".into(),
        body: None,
        state: "OPEN".into(),
        draft: false,
        base: "main".into(),
        head_branch: "feat".into(),
        head: "🚀🔥✨🎯".into(),
        mergeable: "MERGEABLE".into(),
        merge_state: "CLEAN".into(),
        merge_queue: None,
        merge_queue_enabled: false,
        auto_merge: None,
        review_decision: String::new(),
        merged_at: None,
        closed_at: None,
        additions: None,
        deletions: None,
        changed_files: None,
        checks: Vec::new(),
        expected_checks: Vec::new(),
        reviews: vec![Review {
            author: "alice".into(),
            state: "APPROVED".into(),
            commit: "日本語コミット".into(),
            at: "2026-01-01T00:00:00Z".into(),
        }],
        comments: Vec::new(),
        threads: Vec::new(),
        comment_review: None,
        reviewed_head_is_current: false,
    };
    assert!(!snap.summary(None).is_empty());

    let hist = LogHistogram {
        count: 3,
        min: 500,
        max: 100,
        sum: 900,
        bins: vec![(10, 3)],
    };
    assert!(hist.quantile(0.5, 0.01).is_some());
    assert!(hist.quantile(f64::NAN, 0.01).is_some());
    assert!(hist.quantile(f64::INFINITY, 0.01).is_some());
    Ok(())
}

#[test]
fn redact_closes_auth_schemes_url_creds_and_json_key_context() {
    let basic = redact::text(concat!(
        "curl -H 'Authorization: Basic ",
        "dXNlcjpwYXNzMTIzNDU=' https://x"
    ))
    .expect("Basic auth must be redacted");
    assert!(!basic.contains("dXNlcjpwYXNzMTIzNDU="));

    let tok =
        redact::text("Authorization: Token tok_abcdef123456").expect("Token auth must be redacted");
    assert!(!tok.contains("tok_abcdef123456"));

    let url = redact::text("git clone HTTPS://:ghp_secret1234567890@github.com/o/r")
        .expect("uppercase scheme with empty user must be redacted");
    assert!(!url.contains("ghp_secret1234567890"));

    let mut payload = json!({
        "password": "my-secret-value-1234",
        "aws_secret_access_key": concat!("wJalrXUtnFEMI/", "K7MDENG/bPxRfiCYEXAMPLEKEY"),
        "short_hint": "short",
        "password_short": "short",
        "token": "this has spaces so prose",
        "title": "normal text"
    });
    let counts = redact::value(&mut payload);
    assert_eq!(payload["password"], "[redacted:assigned secret]");
    assert_eq!(
        payload["aws_secret_access_key"],
        "[redacted:aws secret key]"
    );
    assert_eq!(payload["short_hint"], "short");
    assert_eq!(payload["password_short"], "short");
    assert_eq!(payload["token"], "this has spaces so prose");
    assert_eq!(payload["title"], "normal text");
    assert_eq!(counts["assigned secret"], 1);
    assert_eq!(counts["aws secret key"], 1);
}

#[test]
fn simulator_hid_bounds_jpeg_markers_and_elapsed_secs_overflow() {
    assert!(hid::swipe_points((0.0, 0.0), (1e12, 0.0)).len() <= 1000);
    assert_eq!(
        hid::swipe_points((f64::NAN, 0.0), (f64::INFINITY, 0.0)).len(),
        2
    );

    let jpeg = [
        0xFF, 0xD8, 0xFF, 0xFF, 0xFF, 0x01, 0xFF, 0xD0, 0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x01, 0xE0, 0x02, 0x80, 0x03, 0x01, 0x11, 0x00, 0xFF, 0xD9,
    ];
    assert_eq!(hid::jpeg_size(&jpeg), Some((640, 480)));

    let malformed = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00, 0xFF, 0xD9];
    assert_eq!(hid::jpeg_size(&malformed), None);

    assert_eq!(hid::elapsed_secs("99999999999999999999-00:00"), None);
    assert_eq!(hid::elapsed_secs("1-02:03:04"), Some(86_400 + 7_384));
}

#[test]
fn config_connect_retry_window_and_atomic_side_file_rollback() -> Result<()> {
    let mut harness = config::Harness {
        connect_retry_minutes: 1e30,
        ..Default::default()
    };
    assert_eq!(
        harness.connect_retry_window(),
        Duration::from_secs(24 * 3600)
    );
    harness.connect_retry_minutes = f64::NAN;
    assert_eq!(harness.connect_retry_window(), Duration::ZERO);
    harness.connect_retry_minutes = f64::INFINITY;
    assert_eq!(harness.connect_retry_window(), Duration::ZERO);

    let dir = tempfile::tempdir()?;
    let cfg_path = dir.path().join("config.toml");
    config::patch_file(&cfg_path, json!({"briefs": {"richHtml": false}}))?;
    assert!(!config::load(&cfg_path)?.briefs.rich_html);

    let err = config::patch_file(
        &cfg_path,
        json!({
            "briefs": {"richHtml": true},
            "nonexistentTopLevelSetting": 123
        }),
    );
    assert!(err.is_err());
    assert!(
        !config::load(&cfg_path)?.briefs.rich_html,
        "failed multi-key config patch must roll back mutated side files"
    );

    let briefs_path = dir.path().join("briefs.toml");
    let raw_non_utf8 = [0xff_u8, 0xfe, 0xfd];
    fs_err::write(&briefs_path, raw_non_utf8)?;
    let chat_path = dir.path().join("chat.toml");
    assert!(!chat_path.exists());
    let err = config::patch_file(
        &cfg_path,
        json!({
            "chat": {"fontSize": 16.0},
            "briefs": {"richHtml": true},
        }),
    );
    assert!(err.is_err());
    assert_eq!(
        fs_err::read(&briefs_path)?,
        raw_non_utf8,
        "SideFileRollback must never delete a side file that failed to read"
    );
    assert!(
        !chat_path.exists(),
        "earlier side-file mutations must still roll back when a later record() fails"
    );
    Ok(())
}

#[tokio::test]
async fn link_serve_next_line_is_cancel_safe_across_mid_line_drops() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (mut writer, reader) = tokio::io::duplex(64);
    let mut lines = BufReader::new(reader).lines();
    let inbound = crate::link::serve::Inbound::app();
    let mut line_buf = Vec::new();

    writer.write_all(b"hello ").await?;
    tokio::select! {
        biased;
        res = crate::link::serve::next_line(&mut lines, &mut line_buf, &inbound) => {
            panic!("incomplete line must not resolve before newline: {res:?}");
        }
        () = tokio::task::yield_now() => {}
    }
    assert_eq!(
        line_buf, b"hello ",
        "partial prefix must stay buffered across select! cancellation"
    );

    writer.write_all(b"world\r").await?;
    tokio::select! {
        biased;
        res = crate::link::serve::next_line(&mut lines, &mut line_buf, &inbound) => {
            panic!("CRLF split before LF must not resolve early: {res:?}");
        }
        () = tokio::task::yield_now() => {}
    }
    assert_eq!(line_buf, b"hello world\r");

    writer.write_all(b"\nsecond\n").await?;
    drop(writer);

    assert_eq!(
        crate::link::serve::next_line(&mut lines, &mut line_buf, &inbound).await?,
        Some("hello world".to_owned())
    );
    assert!(line_buf.is_empty());
    assert_eq!(
        crate::link::serve::next_line(&mut lines, &mut line_buf, &inbound).await?,
        Some("second".to_owned())
    );
    assert_eq!(
        crate::link::serve::next_line(&mut lines, &mut line_buf, &inbound).await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn thread_diff_git_capped_cuts_past_os_pipe_buffer_without_deadlocking() -> Result<()> {
    let repo = tempfile::tempdir()?;
    let cwd = repo.path().to_str().expect("utf8 tempdir");
    let op = crate::credentials::Operation::new();
    crate::workflow::run(&op, "git", cwd, &["init", "-b", "trunk"]).await?;
    crate::workflow::run(&op, "git", cwd, &["config", "user.name", "Test"]).await?;
    crate::workflow::run(
        &op,
        "git",
        cwd,
        &["config", "user.email", "test@example.invalid"],
    )
    .await?;
    let file = repo.path().join("big.txt");
    fs_err::write(&file, "a\n")?;
    crate::workflow::run(&op, "git", cwd, &["add", "big.txt"]).await?;
    crate::workflow::run(&op, "git", cwd, &["commit", "-m", "init"]).await?;

    let big = "0123456789abcdef0123456789abcdef\n".repeat(11_000);
    fs_err::write(&file, big)?;

    let (out, cut) = tokio::time::timeout(
        Duration::from_secs(5),
        crate::thread_diff::git_capped(&op, cwd, &["diff", "--no-color", "--no-ext-diff"], 4096),
    )
    .await
    .expect("git_capped must cut promptly instead of deadlocking on stdout pipe")?;
    assert!(cut, "diff far exceeding max must report cut == true");
    assert!(out.len() <= 4096);
    Ok(())
}

#[test]
fn daily_result_validates_text_before_linking_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let added = store.apply_daily(
        "2026-12-17",
        None,
        DailyOp::Add {
            date: Some("2026-12-17".into()),
            under: None,
            items: vec!["Task".into()],
        },
    )?;
    let block_id = added["added"][0]["id"].as_str().unwrap().to_owned();
    let page = store.apply_daily(
        "2026-12-17",
        None,
        DailyOp::CreatePage {
            block: block_id,
            title: "Subpage".into(),
            body: String::new(),
        },
    )?;
    let page_id = page["id"].as_str().unwrap().to_owned();
    let other_page = store.apply_daily(
        "2026-12-17",
        None,
        DailyOp::Add {
            date: Some("2026-12-17".into()),
            under: None,
            items: vec!["Other".into()],
        },
    )?;
    let other_block = other_page["added"][0]["id"].as_str().unwrap().to_owned();
    let other_page_id = store.apply_daily(
        "2026-12-17",
        None,
        DailyOp::CreatePage {
            block: other_block,
            title: "Other page".into(),
            body: String::new(),
        },
    )?["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let file = store.add_daily_file(
        DailyFile {
            id: Uuid::new_v4().to_string(),
            name: "note.txt".into(),
            kind: FileKind::Text,
            path: None,
            url: None,
            size: 4,
            author: "user".into(),
            at: "2026-12-17T00:00:00Z".into(),
            pages: vec![],
        },
        &other_page_id,
        None,
    )?;

    let err = store.apply_daily(
        "2026-12-17",
        None,
        DailyOp::Result {
            page: page_id.clone(),
            text: "   ".into(),
            files: vec![file.id.clone()],
        },
    );
    assert!(err.is_err());
    let view = store.apply_daily(
        "2026-12-17",
        None,
        DailyOp::Read {
            date: None,
            page: Some(page_id),
        },
    )?;
    assert_eq!(view["files"].as_array().map(Vec::len), Some(0));
    Ok(())
}

#[tokio::test]
async fn github_repositories_list_rejects_option_injection() {
    assert!(github_repositories::list(".", "--json").await.is_err());
    assert!(github_repositories::list(".", "-bad").await.is_err());
}

#[test]
fn team_sharing_caller_domain_check_and_monotonic_applied_version() -> Result<()> {
    let caller = ExternalCallerIdentity::from_stored_caller(&ExternalTeamCaller {
        peer_id: "peer-1".into(),
        share_id: "share-1".into(),
        request_id: "req-1".into(),
        email: None,
        company_domain: Some("example.com".into()),
        verified_org: true,
    });
    assert!(
        !caller.verified_org,
        "verified_org must fail closed when email is absent"
    );

    let dir = tempfile::tempdir()?;
    let mut db = TeamSharingDb::open(dir.path(), "host-a")?;
    db.set_applied_version(10)?;
    db.set_applied_version(5)?;
    assert_eq!(db.applied_version()?, 10);
    db.set_applied_version(12)?;
    assert_eq!(db.applied_version()?, 12);
    Ok(())
}

#[cfg(unix)]
#[test]
fn compose_permissions_0600_and_quarantine_only_on_decode_error() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    let compose = Compose::open(dir.path())?;
    compose.save_draft(Draft {
        thread_id: "t1".into(),
        text: "secret user draft".into(),
        attachments: Vec::new(),
        rev: 1,
        host: String::new(),
    })?;
    let draft_path = dir.path().join("compose/drafts/t1.json");
    let mode = fs_err::metadata(&draft_path)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "compose draft files must be 0600");

    let bad = dir.path().join("compose/drafts/bad.json");
    fs_err::write(&bad, b"{not valid json")?;
    let _ = Compose::open(dir.path())?;
    let first_aside = dir.path().join("compose/drafts/bad.unreadable");
    assert!(first_aside.exists());

    fs_err::write(&bad, b"{second corrupt json")?;
    let _ = Compose::open(dir.path())?;
    assert_eq!(fs_err::read(&first_aside)?, b"{not valid json");
    let unreadable_count = fs_err::read_dir(dir.path().join("compose/drafts"))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("unreadable"))
        .count();
    assert_eq!(unreadable_count, 2);

    let io_err_path = dir.path().join("compose/drafts/eisdir.json");
    fs_err::create_dir(&io_err_path)?;
    let _ = Compose::open(dir.path())?;
    assert!(
        io_err_path.exists(),
        "I/O error must leave file in place instead of quarantining it"
    );
    Ok(())
}

#[tokio::test]
async fn loopback_listener_binds_and_link_read_lines_enforces_cap() -> Result<()> {
    let listener = loopback::Listener::bind("test login")?;
    assert!(listener.port()? > 0);

    let input = b"line1\nline2\n";
    let mut seen = Vec::new();
    let mut arriving_states = Vec::new();
    read_lines(
        &input[..],
        || true,
        |partial| arriving_states.push(partial),
        |line| {
            seen.push(line.to_owned());
            true
        },
    )
    .await?;
    assert_eq!(seen, vec!["line1", "line2"]);
    assert_eq!(arriving_states, vec![false]);

    let mut liveness = Liveness::default();
    liveness.ping(1, Duration::from_secs(5));
    liveness.arriving(true);
    assert!(liveness.receiving());
    liveness.arriving(false);
    assert!(!liveness.receiving());
    assert!(max_line_bytes() >= 64 * 1024 * 1024);
    Ok(())
}

#[test]
fn reset_fs_create_dir_owned_allows_root_itself() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owned = reset_fs::Owned::resolve(dir.path(), None)?;
    reset_fs::create_dir_owned(&owned, owned.path())?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn made_images_skips_fifo_without_blocking() -> Result<()> {
    use std::ffi::CString;
    let dir = tempfile::tempdir()?;
    let fifo = dir.path().join("plot.png");
    let cpath = CString::new(fifo.to_string_lossy().as_bytes())?;
    // SAFETY: valid NUL-terminated path for mkfifo inside a temporary directory.
    let rc = unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed");
    let found = made_images::made_since(
        dir.path(),
        None,
        SystemTime::UNIX_EPOCH,
        &[fifo.to_string_lossy().into_owned()],
    );
    assert!(found.is_empty());
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn paired_phone_read_image_confinement_and_ancestor_symlink_rejection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;

    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let ws_canon = fs_err::canonicalize(workspace.path())?;
    let ws_str = ws_canon.to_string_lossy().into_owned();

    {
        let mut store = core.state.store.lock();
        make_thread(&mut store, &ws_canon, "Phone image test")?;
    }

    let inside_img = ws_canon.join("ok.png");
    fs_err::write(&inside_img, png)?;

    let git_dir = ws_canon.join(".git");
    fs_err::create_dir(&git_dir)?;
    let git_img = git_dir.join("secret.png");
    fs_err::write(&git_img, png)?;

    let outside_img = outside.path().join("private.png");
    fs_err::write(&outside_img, png)?;

    let data_img = root.path().join("internal.png");
    fs_err::write(&data_img, png)?;

    let ok = crate::remote_control::answer_for_host(
        &core,
        &core.state.host,
        &core.state.host,
        "phone-1",
        "read_image",
        json!({"path": "ok.png", "cwd": ws_str}),
    )
    .await?;
    assert!(
        ok["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    );

    for (label, path) in [
        ("outside", outside_img.to_string_lossy().into_owned()),
        ("git_metadata", git_img.to_string_lossy().into_owned()),
        ("data_dir", data_img.to_string_lossy().into_owned()),
    ] {
        let res = crate::remote_control::answer_for_host(
            &core,
            &core.state.host,
            &core.state.host,
            "phone-1",
            "read_image",
            json!({"path": path, "cwd": ws_str}),
        )
        .await;
        assert!(
            res.is_err(),
            "paired-phone read_image must refuse {label} path"
        );
    }

    let linked_sub = ws_canon.join("linked_sub");
    std::os::unix::fs::symlink(outside.path(), &linked_sub)?;
    assert!(
        files::read_image_resolved(linked_sub.join("private.png"))
            .await
            .is_err(),
        "read_image_resolved must reject ancestor symlink"
    );

    let outside_doc = outside.path().join("doc.txt");
    fs_err::write(&outside_doc, "original")?;
    let files_svc = Files::default();
    let hash = files_svc
        .read(
            &outside_doc.to_string_lossy(),
            &outside.path().to_string_lossy(),
        )?
        .hash;
    assert!(
        files_svc
            .write_resolved(&linked_sub.join("doc.txt"), "pwned".into(), &hash)
            .is_err(),
        "write_resolved must reject ancestor symlink"
    );
    assert_eq!(fs_err::read_to_string(&outside_doc)?, "original");

    assert!(
        files_svc
            .rename_resolved(&linked_sub.join("doc.txt"), &ws_canon.join("moved.txt"))
            .is_err(),
        "rename_resolved must reject ancestor symlink"
    );
    assert!(outside_doc.exists());
    Ok(())
}

#[test]
fn sqlite_wal_concurrent_writer_with_write_transactions_never_busy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = make_thread(&mut store, dir.path(), "WAL thread")?;
    let db_path = dir.path().join("threads.sqlite");

    let start = Arc::new(Barrier::new(2));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fg_step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bg_writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let start_bg = start.clone();
    let done_bg = done.clone();
    let fg_step_bg = fg_step.clone();
    let bg_writes_bg = bg_writes.clone();
    let bg = std::thread::spawn(move || -> Result<()> {
        let conn = rusqlite::Connection::open(&db_path)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(Duration::from_secs(10))?;
        start_bg.wait();
        let mut i = 0_usize;
        while !done_bg.load(std::sync::atomic::Ordering::Acquire) {
            let allowed = fg_step_bg
                .load(std::sync::atomic::Ordering::Acquire)
                .saturating_add(1)
                .saturating_mul(4);
            if i >= allowed {
                std::thread::yield_now();
                continue;
            }
            conn.execute(
                "INSERT INTO maintenance(task, through, done) VALUES('wal_stress', ?1, 0)
                 ON CONFLICT(task) DO UPDATE SET through = excluded.through",
                [i as i64],
            )?;
            i += 1;
            bg_writes_bg.store(i, std::sync::atomic::Ordering::Release);
            std::thread::yield_now();
        }
        Ok(())
    });

    start.wait();
    for i in 0..30_usize {
        fg_step.store(i, std::sync::atomic::Ordering::Release);
        let _ = store.resolve_need_id(&format!("missing-{i}"), "test")?;
        let _ = store.reopen_memory_need(&format!("mem-{i}"))?;
        let _ = store.set_brief_states(&[crate::briefs::BriefStateUpdate {
            id: format!("brief-{i}"),
            thread_id: Some(tid.clone()),
            host: None,
            unread: Some(false),
            archived: Some(true),
        }])?;
        let _ = store.revoke_pairing(&format!("phone-{i}"), "gen-1")?;
        let _ = log::prune(&store.conn, i as i64, 10)?;
    }
    done.store(true, std::sync::atomic::Ordering::Release);
    bg.join().expect("wal writer thread panicked")?;
    assert!(
        bg_writes.load(std::sync::atomic::Ordering::Acquire) > 0,
        "background WAL writer must execute concurrent commits"
    );
    Ok(())
}

#[test]
fn snapshot_restore_succeeds_with_preexisting_dirs_and_no_sqlite() -> Result<()> {
    let src = tempfile::tempdir()?;
    let mut store = Store::open(src.path())?;
    make_thread(&mut store, src.path(), "Snapshot thread")?;
    fs_err::create_dir_all(src.path().join("attachments"))?;
    fs_err::write(src.path().join("attachments/a.txt"), b"from-src")?;

    let archive = src.path().join("snap.tar.zst");
    let cfg = src.path().join("config.toml");
    snapshot::write(
        &store.conn,
        src.path(),
        &cfg,
        "host-a",
        "0.1.0",
        "",
        vec![],
        "move-1",
        &archive,
        &mut |_| {},
    )?;
    drop(store);

    let dst = tempfile::tempdir()?;
    fs_err::create_dir_all(dst.path().join("attachments"))?;
    fs_err::write(dst.path().join("attachments/stale.txt"), b"stale")?;
    let dst_cfg = dst.path().join("config.toml");

    snapshot::restore(&archive, dst.path(), &dst_cfg, false, "")?;
    assert!(dst.path().join("threads.sqlite").exists());
    assert_eq!(
        fs_err::read(dst.path().join("attachments/a.txt"))?,
        b"from-src"
    );
    Ok(())
}

#[test]
fn fuzz_parsers_and_sanitizers_never_panic_or_hang() {
    let mut rng = SplitMix64::new(0x5EED_C0DE_2026_1217);
    let known = Known::default();

    for _ in 0..1000 {
        let s = rng.next_adversarial_str(12);
        let s2 = rng.next_adversarial_str(6);

        let _ = redact::text(&s);
        let mut v = json!({
            s.clone(): s2.clone(),
            "password": s.clone(),
            "nested": [s.clone(), s2.clone(), 42, null, true],
        });
        let _ = redact::value(&mut v);

        let _ = briefs::detect_brief_format(&s);
        let _ = briefs::brief_html_to_markdown(&s, &s2, &s);

        let _ = pr_mentions::extract_prose_prs(&s, &known);
        let _ = pr_mentions::extract_pr_urls_for_privacy_scan(&s);
        let start = rng.next_usize(s.len().saturating_add(16));
        let end = rng.next_usize(s.len().saturating_add(16));
        let _ = pr_mentions::build_snippet(&s, start, end);

        let _ = credentials::repository(&s);
        let _ = credentials::scrub(&s);

        let bytes = rng.next_bytes(64);
        let _ = hid::jpeg_size(&bytes);
        let _ = hid::elapsed_secs(&s);
        let _ = hid::keystrokes(&s);
        let pts = hid::swipe_points(
            (
                f64::from_bits(rng.next_u64()),
                f64::from_bits(rng.next_u64()),
            ),
            (
                f64::from_bits(rng.next_u64()),
                f64::from_bits(rng.next_u64()),
            ),
        );
        assert!((2..=1000).contains(&pts.len()));

        let hist = LogHistogram {
            count: rng.next_u64() % 100,
            min: rng.next_u64() as u32,
            max: rng.next_u64() as u32,
            sum: rng.next_u64(),
            bins: vec![(rng.next_u64() as u16 % 500, rng.next_u64() as u32 % 50)],
        };
        let p = f64::from_bits(rng.next_u64());
        let _ = hist.quantile(p, 0.01);

        let report = Report {
            threads: 1,
            segments: 1,
            rows: 1,
            bytes: 1,
            stored: 1,
            holds: vec![Duration::from_micros(rng.next_u64() % 1_000_000)],
        };
        let _ = report.hold_percentile(p);
    }
}

#[test]
fn fuzz_warps_retired_slots_property_invariants() {
    let mut rng = SplitMix64::new(0xBEEF_CAFE_9001);
    let extremes = [
        i64::MIN,
        i64::MIN + 1,
        i64::MIN + RETIRED_GAP,
        -RETIRED_GAP,
        -1,
        0,
        1,
        RETIRED_GAP,
        i64::MAX - RETIRED_GAP,
        i64::MAX - 1,
        i64::MAX,
    ];

    for _ in 0..500 {
        let len = rng.next_usize(40);
        let mut input = Vec::with_capacity(len);
        for _ in 0..len {
            if rng.next_usize(3) == 0 {
                input.push(extremes[rng.next_usize(extremes.len())]);
            } else {
                input.push(rng.next_i64());
            }
        }
        let slots = retired_slots(&input);
        assert_eq!(slots.len(), input.len());
        assert!(
            slots.windows(2).all(|w| w[0] < w[1]),
            "retired_slots must always return strictly increasing distinct positions: in={input:?} out={slots:?}"
        );
    }
}

#[test]
fn chaos_events_archive_corrupt_and_truncated_segments() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path())?;
    let tid = make_thread(&mut store, dir.path(), "Corrupt archive chaos")?;
    let rows = vec![
        ColdEvent {
            seq: 10,
            at: "2026-01-01T00:00:00Z".into(),
            thread_id: tid.clone(),
            body: json!({"kind": "modelItem", "text": "hello world"}).to_string(),
        },
        ColdEvent {
            seq: 11,
            at: "2026-01-01T00:00:01Z".into(),
            thread_id: tid.clone(),
            body: json!({"kind": "modelItem", "text": "second row"}).to_string(),
        },
    ];
    let encoded = events_archive::encode_segment(&Batch {
        thread_id: tid.clone(),
        rows: rows.clone(),
        through: 12,
        anchor: None,
        done: true,
    })?;

    store.conn.execute(
        "INSERT INTO events_archive_segments(thread_id, first_seq, last_seq, rows, bytes, stored, sha256, data)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            encoded.segment.thread_id,
            encoded.segment.first_seq,
            encoded.segment.last_seq,
            encoded.segment.rows,
            encoded.segment.bytes,
            encoded.segment.stored,
            encoded.segment.sha256,
            encoded.data
        ],
    )?;
    assert_eq!(
        events_archive::load(&store.conn, &encoded.segment)?.len(),
        2
    );

    let mut rng = SplitMix64::new(0xA11C_E5ED);
    for cut in 0..encoded.data.len() {
        let truncated = &encoded.data[..cut];
        store.conn.execute(
            "UPDATE events_archive_segments SET data = ?1 WHERE thread_id = ?2 AND first_seq = ?3",
            rusqlite::params![truncated, &tid, encoded.segment.first_seq],
        )?;
        assert!(events_archive::load(&store.conn, &encoded.segment).is_err());
    }
    for _ in 0..64 {
        let mut flipped = encoded.data.clone();
        let idx = rng.next_usize(flipped.len());
        flipped[idx] ^= 1 << (rng.next_usize(8));
        store.conn.execute(
            "UPDATE events_archive_segments SET data = ?1 WHERE thread_id = ?2 AND first_seq = ?3",
            rusqlite::params![flipped, &tid, encoded.segment.first_seq],
        )?;
        assert!(events_archive::load(&store.conn, &encoded.segment).is_err());
    }
    Ok(())
}

#[test]
fn chaos_sqlite_concurrent_store_mutations_and_reopen_invariants() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().to_path_buf();
    let initial_store = Arc::new(parking_lot::Mutex::new(Store::open(&root)?));
    let mut seed_threads = Vec::new();
    {
        let mut store = initial_store.lock();
        for i in 0..6 {
            seed_threads.push(make_thread(&mut store, &root, &format!("Chaos {i}"))?);
        }
    }

    let barrier = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    for worker in 0..4_u64 {
        let store = initial_store.clone();
        let root_w = root.clone();
        let threads = seed_threads.clone();
        let bar = barrier.clone();
        handles.push(std::thread::spawn(move || -> Result<()> {
            let mut rng = SplitMix64::new(0xC001_0000 + worker);
            bar.wait();
            for step in 0..40 {
                let tid = &threads[rng.next_usize(threads.len())];
                match rng.next_usize(6) {
                    0 => {
                        let mut s = store.lock();
                        let _ = s.patch(json!({
                            "id": tid,
                            "title": format!("W{worker}-S{step}-🚀"),
                        }))?;
                    }
                    1 => {
                        let mut s = store.lock();
                        let res: Result<()> = s.atomically("chaos_rollback", |s| {
                            s.needs_outbox
                                .borrow_mut()
                                .insert((tid.clone(), format!("q-{worker}-{step}")), json!({}));
                            s.conn.execute(
                                "UPDATE threads SET body = json_set(body, '$.title', 'SHOULD_ROLLBACK') WHERE id = ?1",
                                [tid],
                            )?;
                            anyhow::bail!("intentional chaos rollback")
                        });
                        assert!(res.is_err());
                    }
                    2 => {
                        let mut s = store.lock();
                        let _ = s.event(&json!({
                            "kind": "item",
                            "threadId": tid,
                            "item": {
                                "id": format!("item-{worker}-{step}"),
                                "threadId": tid,
                                "kind": "assistant",
                                "state": "complete",
                                "text": format!("chaos payload {worker}/{step}"),
                            }
                        }))?;
                    }
                    3 => {
                        let s = store.lock();
                        let _ = s.threads()?;
                        let _ = s.thread_lineage(tid)?;
                        let _ = s.pr_owner(tid)?;
                    }
                    4 => {
                        let mut s = store.lock();
                        let _ = make_thread(&mut s, &root_w, &format!("Dynamic {worker}-{step}"))?;
                    }
                    _ => {
                        let s = store.lock();
                        let _ = log::prune(&s.conn, 1000, 5)?;
                    }
                }
            }
            Ok(())
        }));
    }

    for h in handles {
        h.join().expect("chaos worker panicked")?;
    }
    drop(initial_store);

    let reopened = Store::open(&root)?;
    let integrity: String = reopened
        .conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    assert_eq!(integrity, "ok");
    for thread in reopened.threads()? {
        assert_ne!(
            thread.title, "SHOULD_ROLLBACK",
            "rolled-back mutation leaked into committed database"
        );
    }
    assert!(
        reopened.needs_outbox.borrow().is_empty(),
        "rolled-back needs_outbox entries must not leak"
    );
    Ok(())
}
