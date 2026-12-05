use std::path::Path;

use anyhow::Result;
use serde_json::json;

use crate::{
    session::Request,
    session_tests::core,
    thread_diff::{Content, FileDiff, Status, ThreadDiff, Unavailable, read},
    workflow::run,
};

/// A repository whose one commit holds `files`, and which `origin` calls
/// its default branch `trunk`, as a clone would.
async fn repository(files: &[(&str, &[u8])]) -> Result<tempfile::TempDir> {
    let repo = tempfile::tempdir()?;
    let cwd = repo.path().to_str().unwrap();
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["init", "-b", "trunk"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["config", "user.name", "River Pilot Test"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["config", "user.email", "test@example.invalid"],
    )
    .await?;
    for (path, content) in files {
        fs_err::write(repo.path().join(path), content)?;
    }
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["add", "-A"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["commit", "--allow-empty", "-m", "fixture"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["update-ref", "refs/remotes/origin/trunk", "HEAD"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ],
    )
    .await?;
    Ok(repo)
}

fn files(diff: ThreadDiff) -> Vec<FileDiff> {
    match diff {
        ThreadDiff::Ready { files, .. } => files,
        ThreadDiff::Unavailable { reason } => panic!("the diff was unavailable: {reason:?}"),
    }
}

fn lines(file: &FileDiff) -> Vec<&str> {
    file.hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter().map(String::as_str))
        .collect()
}

#[tokio::test]
async fn a_branch_is_compared_with_where_it_left_the_default_branch() -> Result<()> {
    let repo = repository(&[
        ("kept.txt", b"one\ntwo\nthree\n"),
        ("old name.txt", b"a\nb\nc\nd\ne\nf\n"),
        ("gone.txt", b"bye\n"),
        ("image.bin", b"\x00\x01"),
    ])
    .await?;
    let cwd = repo.path().to_str().unwrap();
    let base = run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["rev-parse", "HEAD"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["checkout", "-b", "work"],
    )
    .await?;
    fs_err::write(repo.path().join("kept.txt"), "one\nTWO\nthree\n")?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["commit", "-am", "committed on the branch"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["mv", "old name.txt", "new name.txt"],
    )
    .await?;
    fs_err::write(repo.path().join("new name.txt"), "a\nb\nc\nd\ne\nF\n")?;
    fs_err::remove_file(repo.path().join("gone.txt"))?;
    fs_err::write(repo.path().join("image.bin"), b"\x00\x02")?;
    fs_err::write(repo.path().join("untracked.txt"), "new\nfile\n")?;

    let ThreadDiff::Ready {
        base: found,
        files,
        truncated,
    } = read(cwd).await?
    else {
        panic!("the diff was unavailable");
    };
    assert_eq!(found.name.as_deref(), Some("trunk"));
    assert_eq!(
        found.oid, base,
        "the commit made on the branch is part of the diff"
    );
    assert!(!truncated);
    let summary: Vec<_> = files
        .iter()
        .map(|file| {
            (
                file.path.as_str(),
                file.status,
                file.added,
                file.removed,
                file.content,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("gone.txt", Status::Deleted, 0, 1, Content::Text),
            ("image.bin", Status::Modified, 0, 0, Content::Binary),
            ("kept.txt", Status::Modified, 1, 1, Content::Text),
            ("new name.txt", Status::Renamed, 1, 1, Content::Text),
            ("untracked.txt", Status::Added, 2, 0, Content::Text),
        ]
    );
    assert!(files[1].hunks.is_empty(), "a binary file sends no text");
    assert_eq!(lines(&files[2]), [" one", "-two", "+TWO", " three"]);
    assert_eq!(
        (files[2].hunks[0].old_start, files[2].hunks[0].new_lines),
        (1, 3)
    );
    assert_eq!(files[3].old_path.as_deref(), Some("old name.txt"));
    assert_eq!(lines(&files[3]), [" c", " d", " e", "-f", "+F"]);
    assert_eq!(lines(&files[4]), ["+new", "+file"]);
    Ok(())
}

#[tokio::test]
async fn a_workspace_below_the_repository_root_gets_its_hunks() -> Result<()> {
    let repo = repository(&[("top.txt", b"one\n")]).await?;
    let nested = repo.path().join("apps/tool");
    fs_err::create_dir_all(&nested)?;
    fs_err::write(nested.join("tracked.txt"), b"old\n")?;
    let cwd = repo.path().to_str().unwrap();
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["add", "-A"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["commit", "-m", "nested"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["update-ref", "refs/remotes/origin/trunk", "HEAD"],
    )
    .await?;
    fs_err::write(nested.join("tracked.txt"), b"new\n")?;
    fs_err::write(nested.join("added.txt"), b"fresh\n")?;

    let files = files(read(nested.to_str().unwrap()).await?);
    let tracked = files
        .iter()
        .find(|file| file.path == "apps/tool/tracked.txt")
        .expect("the tracked file is listed from the repository root");
    assert_eq!(lines(tracked), ["-old", "+new"]);
    let added = files
        .iter()
        .find(|file| file.path == "apps/tool/added.txt")
        .expect("the untracked file is listed from the repository root");
    assert_eq!(lines(added), ["+fresh"]);
    Ok(())
}

#[tokio::test]
async fn the_users_diff_prefix_settings_do_not_lose_the_hunks() -> Result<()> {
    for setting in ["diff.noprefix", "diff.mnemonicPrefix"] {
        let repo = repository(&[("kept.txt", b"old\n")]).await?;
        let cwd = repo.path().to_str().unwrap();
        run(
            &crate::credentials::Operation::new(),
            "git",
            cwd,
            &["config", setting, "true"],
        )
        .await?;
        fs_err::write(repo.path().join("kept.txt"), b"new\n")?;
        let files = files(read(cwd).await?);
        assert_eq!(lines(&files[0]), ["-old", "+new"], "{setting}");
    }
    Ok(())
}

#[tokio::test]
async fn a_large_untracked_tree_lists_only_the_capped_files() -> Result<()> {
    let repo = repository(&[("kept.txt", b"one\n")]).await?;
    let tree = repo.path().join("generated");
    fs_err::create_dir_all(&tree)?;
    for index in 0..400 {
        fs_err::write(tree.join(format!("{index:04}.txt")), b"line\n")?;
    }
    match read(repo.path().to_str().unwrap()).await? {
        ThreadDiff::Ready {
            files, truncated, ..
        } => {
            assert!(truncated);
            assert_eq!(files.len(), 300);
            assert_eq!(files[0].path, "generated/0000.txt");
            assert_eq!(files[299].path, "generated/0299.txt");
        }
        ThreadDiff::Unavailable { reason } => panic!("unavailable: {reason:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn a_long_single_line_file_is_too_large_and_the_rest_keep_their_text() -> Result<()> {
    let repo = repository(&[("a.min.js", b"old\n"), ("b.txt", b"one\n")]).await?;
    let long = "x".repeat(300 << 10);
    fs_err::write(repo.path().join("a.min.js"), format!("{long}\n"))?;
    fs_err::write(repo.path().join("b.txt"), b"two\n")?;
    let files = files(read(repo.path().to_str().unwrap()).await?);
    assert_eq!(files[0].path, "a.min.js");
    assert_eq!(files[0].content, Content::TooLarge);
    assert!(files[0].hunks.is_empty());
    assert_eq!(lines(&files[1]), ["-one", "+two"]);
    Ok(())
}

#[tokio::test]
async fn a_huge_early_file_does_not_hide_a_normal_edit_after_it() -> Result<()> {
    let repo = repository(&[("a.min.js", b"old\n"), ("b.txt", b"one\n")]).await?;
    // One line longer than the whole patch budget.
    fs_err::write(
        repo.path().join("a.min.js"),
        format!("{}\n", "x".repeat(3 << 20)),
    )?;
    fs_err::write(repo.path().join("b.txt"), b"two\n")?;
    let files = files(read(repo.path().to_str().unwrap()).await?);
    assert_eq!(files[0].content, Content::TooLarge);
    assert!(files[0].hunks.is_empty());
    assert_eq!(files[1].content, Content::Text);
    assert_eq!(lines(&files[1]), ["-one", "+two"]);
    Ok(())
}

#[tokio::test]
async fn a_patch_past_the_total_budget_is_cut_and_sends_no_partial_file() -> Result<()> {
    let names: Vec<String> = (0..12).map(|index| format!("{index:02}.txt")).collect();
    let originals: Vec<(&str, &[u8])> = names
        .iter()
        .map(|name| (name.as_str(), &b"old\n"[..]))
        .collect();
    let repo = repository(&originals).await?;
    let line = "y".repeat(200);
    let body = format!("{line}\n").repeat(1_000);
    for name in &names {
        fs_err::write(repo.path().join(name), &body)?;
    }
    let files = files(read(repo.path().to_str().unwrap()).await?);
    let sent: usize = files
        .iter()
        .flat_map(|file| &file.hunks)
        .flat_map(|hunk| &hunk.lines)
        .map(String::len)
        .sum();
    assert!(sent <= 2 << 20, "{sent} bytes sent");
    assert!(files.iter().any(|file| file.content == Content::TooLarge));
    // Every file sent as text is whole; the cut one and those after it send none.
    for file in &files {
        if file.content == Content::Text {
            assert_eq!(
                file.hunks
                    .iter()
                    .map(|hunk| hunk.lines.len())
                    .sum::<usize>(),
                1_001,
                "{} is whole",
                file.path
            );
        } else {
            assert!(file.hunks.is_empty(), "{} sends no text", file.path);
        }
    }
    let shown = files
        .iter()
        .filter(|file| file.content == Content::Text)
        .count();
    assert!(shown > 0 && shown < files.len());
    Ok(())
}

#[tokio::test]
async fn a_file_past_the_cap_sends_its_counts_and_no_text() -> Result<()> {
    let repo = repository(&[("small.txt", b"old\n")]).await?;
    let cwd = repo.path().to_str().unwrap();
    fs_err::write(repo.path().join("small.txt"), "new\n")?;
    fs_err::write(repo.path().join("huge.txt"), "line\n".repeat(2_001))?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["add", "huge.txt"],
    )
    .await?;
    fs_err::write(repo.path().join("wide.txt"), "x".repeat(300 << 10))?;

    let files = files(read(cwd).await?);
    let huge = &files[0];
    assert_eq!(
        (huge.path.as_str(), huge.added, huge.content),
        ("huge.txt", 2_001, Content::TooLarge)
    );
    assert!(huge.hunks.is_empty());
    assert_eq!(lines(&files[1]), ["-old", "+new"]);
    assert_eq!(
        (files[2].content, files[2].hunks.len()),
        (Content::TooLarge, 0),
        "an untracked file over the byte cap is never read"
    );
    Ok(())
}

#[tokio::test]
async fn changed_text_that_looks_like_a_header_stays_text() -> Result<()> {
    let initial: &[(&str, &[u8])] = &[
        ("caf\u{e9}.txt", b"old-utf8\n"),
        (
            "notes.txt",
            b"-- a/first.txt\ndiff --git a/x b/x\n@@ -1 +1 @@\n",
        ),
        #[cfg(unix)]
        ("quo\"te.txt", b"old\n"),
    ];
    let repo = repository(initial).await?;
    let cwd = repo.path().to_str().unwrap();
    fs_err::write(repo.path().join("caf\u{e9}.txt"), "new-utf8\n")?;
    fs_err::write(repo.path().join("notes.txt"), "kept\n")?;
    #[cfg(unix)]
    fs_err::write(repo.path().join("quo\"te.txt"), "new\n")?;

    let files = files(read(cwd).await?);
    assert_eq!(
        lines(&files[0]),
        ["-old-utf8", "+new-utf8"],
        "a UTF-8 path git quotes in its header still gets its hunks"
    );
    assert_eq!(
        lines(&files[1]),
        [
            "--- a/first.txt",
            "-diff --git a/x b/x",
            "-@@ -1 +1 @@",
            "+kept"
        ]
    );
    #[cfg(unix)]
    assert_eq!(
        lines(&files[2]),
        ["-old", "+new"],
        "a path git quotes in its header still gets its hunks"
    );
    Ok(())
}

#[tokio::test]
async fn a_repository_with_no_default_branch_or_commit_still_answers() -> Result<()> {
    let repo = tempfile::tempdir()?;
    let cwd = repo.path().to_str().unwrap();
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["init", "-b", "trunk"],
    )
    .await?;
    fs_err::write(repo.path().join("first.txt"), "hello\n")?;
    let ThreadDiff::Ready { base, files, .. } = read(cwd).await? else {
        panic!("the diff was unavailable");
    };
    assert_eq!(base.name, None);
    assert_eq!(lines(&files[0]), ["+hello"]);
    Ok(())
}

#[tokio::test]
async fn a_folder_that_is_gone_or_no_repository_is_unavailable() -> Result<()> {
    let folder = tempfile::tempdir()?;
    // A folder inside a repository would find it, so the lookup stops here.
    fs_err::write(folder.path().join(".git"), "not a repository")?;
    assert_eq!(
        read(folder.path().to_str().unwrap()).await?,
        ThreadDiff::Unavailable {
            reason: Unavailable::NotARepository
        }
    );
    let gone = folder.path().join("gone");
    assert!(!Path::new(&gone).exists());
    assert_eq!(
        read(gone.to_str().unwrap()).await?,
        ThreadDiff::Unavailable {
            reason: Unavailable::NoWorkspace
        }
    );
    Ok(())
}

fn workspace(cwd: &str) -> crate::model::Workspace {
    crate::model::Workspace {
        cwd: cwd.into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

#[tokio::test]
async fn a_thread_on_a_host_that_is_not_linked_answers_unavailable() -> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, hub) = core()?;
    let id = "c4a00000-0000-4000-8000-000000000001";
    let thread = remote
        .state
        .store
        .lock()
        .create(id, "Remote worker", workspace("/tmp"))?;
    hub.state.store.lock().replica_put_thread(&thread)?;
    let answer = crate::session::handle(
        &hub,
        crate::action::Actor::User,
        Request::Workflow {
            thread_id: id.into(),
            operation: "thread_diff".into(),
            input: None,
        },
    )
    .await?;
    assert_eq!(
        answer,
        json!({"state": "unavailable", "reason": "owner_offline"})
    );
    Ok(())
}

#[tokio::test]
async fn the_workflow_reads_the_threads_own_checkout() -> Result<()> {
    let repo = repository(&[("kept.txt", b"one\n")]).await?;
    let cwd = repo.path().to_str().unwrap();
    fs_err::write(repo.path().join("kept.txt"), "two\n")?;
    let (_root, core) = core()?;
    let id = "c4a00000-0000-4000-8000-000000000002";
    core.state
        .store
        .lock()
        .create(id, "Local", workspace(cwd))?;
    let answer = crate::workflow::execute(&core, id, "thread_diff", json!({}), false).await?;
    assert_eq!(answer["state"], "ready");
    assert_eq!(answer["base"]["name"], "trunk");
    assert_eq!(
        answer["files"],
        json!([{
            "path": "kept.txt",
            "status": "modified",
            "added": 1,
            "removed": 1,
            "content": "text",
            "hunks": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-one", "+two"]}],
        }])
    );
    Ok(())
}

#[test]
fn a_daemon_that_predates_thread_diffs_is_never_asked_for_one() {
    let request = Request::Workflow {
        thread_id: "c4a00000-0000-4000-8000-000000000003".into(),
        operation: "thread_diff".into(),
        input: None,
    };
    assert_eq!(
        request.requires(),
        Some(crate::link::THREAD_DIFF),
        "an older daemon answers the operation as unknown, so the link refuses it instead"
    );
    assert!(
        request.replay_safe(),
        "a diff only reads, so a call whose reply was lost may be sent again"
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::THREAD_DIFF));
}

/// Alive and not a zombie waiting to be reaped.
#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|output| {
            let stat = String::from_utf8_lossy(&output.stdout);
            !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
        })
}

/// Git can run helpers, a textconv driver say, which `--no-ext-diff` does
/// not turn off. A diff given up on, or the daemon stopping under it, stops
/// them with git.
#[cfg(unix)]
#[test]
fn a_diff_given_up_on_stops_the_helpers_git_started() -> Result<()> {
    let repo = tempfile::tempdir()?;
    let git = |args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(repo.path())
            .stdout(std::process::Stdio::null())
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    let pid_file = repo.path().join("textconv.pid");
    git(&["init", "-b", "trunk"])?;
    git(&["config", "user.name", "River Pilot Test"])?;
    git(&["config", "user.email", "test@example.invalid"])?;
    git(&[
        "config",
        "diff.slow.textconv",
        &format!("sh -c 'echo $$ >> {}; exec sleep 300'", pid_file.display()),
    ])?;
    fs_err::write(repo.path().join(".gitattributes"), "a.txt diff=slow\n")?;
    fs_err::write(repo.path().join("a.txt"), "one\n")?;
    git(&["add", "-A"])?;
    git(&["commit", "-m", "fixture"])?;
    fs_err::write(repo.path().join("a.txt"), "two\n")?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let cwd = repo.path().to_string_lossy().into_owned();
    runtime.spawn(async move {
        crate::thread_diff::git_capped(
            &crate::credentials::Operation::new(),
            &cwd,
            &["diff", "--no-color", "--no-ext-diff"],
            1 << 20,
        )
        .await
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let helper = loop {
        if let Ok(text) = fs_err::read_to_string(&pid_file)
            && let Some(pid) = text
                .lines()
                .next()
                .and_then(|line| line.trim().parse::<i32>().ok())
        {
            break pid;
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "git never started its textconv helper"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(process_alive(helper));

    drop(runtime);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while process_alive(helper) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!process_alive(helper), "git's textconv helper survived");
    Ok(())
}
