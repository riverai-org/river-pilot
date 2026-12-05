use std::path::Path;

use anyhow::Result;

use crate::{
    files::PathKind,
    github_files::{page, repository},
    workflow::run,
};

#[test]
fn a_remote_on_github_names_its_repository_in_any_form_git_accepts() {
    for remote in [
        "https://github.com/acme/widgets",
        "https://github.com/acme/widgets.git",
        "https://github.com/acme/widgets/",
        "git@github.com:acme/widgets.git",
        "ssh://git@github.com/acme/widgets.git",
    ] {
        assert_eq!(
            repository(remote).as_deref(),
            Some("https://github.com/acme/widgets"),
            "{remote}"
        );
    }
    for remote in [
        "https://gitlab.com/acme/widgets.git",
        "https://github.com.evil.example/acme/widgets",
        "/srv/git/widgets.git",
        "https://github.com/acme",
        "https://github.com/acme/widgets/pull/1",
    ] {
        assert_eq!(repository(remote), None, "{remote}");
    }
}

/// A checkout of `acme/widgets` on `main`, whose pushed copy is the first
/// commit; returns that commit.
async fn checkout(root: &Path) -> Result<String> {
    let cwd = root.to_str().unwrap();
    let operation = crate::credentials::Operation::new();
    let git = |args: &'static [&'static str]| run(&operation, "git", cwd, args);
    git(&["init", "-b", "main"]).await?;
    git(&["config", "user.name", "River Pilot Test"]).await?;
    git(&["config", "user.email", "test@example.invalid"]).await?;
    git(&["remote", "add", "origin", "git@github.com:acme/widgets.git"]).await?;
    fs_err::create_dir_all(root.join("src/docs"))?;
    for (name, text) in [
        ("src/same.rs", "same\n"),
        ("src/changed.rs", "before\n"),
        ("src/gone.rs", "gone\n"),
        ("src/docs/guide.md", "guide\n"),
        ("src/my file.rs", "spaced\n"),
    ] {
        fs_err::write(root.join(name), text)?;
    }
    git(&["add", "-A"]).await?;
    git(&["commit", "-m", "fixture"]).await?;
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]).await?;
    git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ])
    .await?;
    fs_err::write(root.join("src/changed.rs"), "after\n")?;
    fs_err::remove_file(root.join("src/gone.rs"))?;
    fs_err::write(root.join("src/new.rs"), "new\n")?;
    git(&["rev-parse", "HEAD"]).await
}

#[tokio::test]
async fn a_path_links_to_github_only_where_github_shows_it_as_it_is_on_disk() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root = river_pilot_installer::ipc::strip_windows_verbatim(root.path().canonicalize()?);
    let pushed = checkout(&root).await?;
    let base = "https://github.com/acme/widgets";
    let src = root.join("src");
    for (path, kind, expected) in [
        (
            src.join("same.rs"),
            PathKind::File,
            Some(format!("{base}/blob/{pushed}/src/same.rs")),
        ),
        (
            src.join("my file.rs"),
            PathKind::File,
            Some(format!("{base}/blob/{pushed}/src/my%20file.rs")),
        ),
        (
            src.join("docs"),
            PathKind::Directory,
            Some(format!("{base}/tree/{pushed}/src/docs")),
        ),
        // Deleted here, GitHub still has it.
        (
            src.join("gone.rs"),
            PathKind::Missing,
            Some(format!("{base}/blob/{pushed}/src/gone.rs")),
        ),
        // Changed or never pushed: GitHub would show other lines, or nothing.
        (src.join("changed.rs"), PathKind::File, None),
        (src.join("new.rs"), PathKind::File, None),
        (src.join("never.rs"), PathKind::Missing, None),
    ] {
        assert_eq!(page(&path, &kind).await, expected, "{}", path.display());
    }
    let outside = tempfile::tempdir()?;
    fs_err::write(outside.path().join("notes.md"), "notes\n")?;
    assert_eq!(
        page(&outside.path().join("notes.md"), &PathKind::File).await,
        None
    );
    Ok(())
}

#[tokio::test]
async fn a_pushed_branch_shows_the_files_it_changed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root = river_pilot_installer::ipc::strip_windows_verbatim(root.path().canonicalize()?);
    checkout(&root).await?;
    let cwd = root.to_str().unwrap();
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["checkout", "-q", "-b", "work"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["commit", "-qam", "change"],
    )
    .await?;
    let changed = root.join("src/changed.rs");
    assert_eq!(
        page(&changed, &PathKind::File).await,
        None,
        "not pushed yet"
    );
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["update-ref", "refs/remotes/origin/work", "HEAD"],
    )
    .await?;
    let pushed = run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["rev-parse", "HEAD"],
    )
    .await?;
    assert_eq!(
        page(&changed, &PathKind::File).await,
        Some(format!(
            "https://github.com/acme/widgets/blob/{pushed}/src/changed.rs"
        ))
    );
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["remote", "set-url", "origin", "/srv/git/widgets.git"],
    )
    .await?;
    assert_eq!(page(&changed, &PathKind::File).await, None, "not on GitHub");
    Ok(())
}

#[tokio::test]
async fn a_file_matches_github_by_its_bytes_on_disk_not_by_what_a_filter_makes_of_them()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let root = river_pilot_installer::ipc::strip_windows_verbatim(root.path().canonicalize()?);
    let pushed = checkout(&root).await?;
    let cwd = root.to_str().unwrap();
    // A clean filter that keeps only the first line hides a local-only second line from git.
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["config", "filter.first.clean", "head -n 1"],
    )
    .await?;
    fs_err::write(root.join(".gitattributes"), "*.rs filter=first\n")?;
    let same = root.join("src/same.rs");
    fs_err::write(&same, "same\nlocal only\n")?;
    assert_eq!(page(&same, &PathKind::File).await, None);
    fs_err::write(&same, "same\r\n")?;
    assert_eq!(
        page(&same, &PathKind::File).await,
        None,
        "other line endings"
    );
    fs_err::write(&same, "same\n")?;
    assert_eq!(
        page(&same, &PathKind::File).await,
        Some(format!(
            "https://github.com/acme/widgets/blob/{pushed}/src/same.rs"
        ))
    );
    Ok(())
}

#[tokio::test]
async fn an_upstream_that_is_not_on_origin_is_never_taken_for_github() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root = river_pilot_installer::ipc::strip_windows_verbatim(root.path().canonicalize()?);
    checkout(&root).await?;
    let cwd = root.to_str().unwrap();
    // A branch tracking a local branch, and one tracking another remote, hold unpushed work.
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["branch", "-q", "local-base"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["checkout", "-q", "-b", "work", "--track", "local-base"],
    )
    .await?;
    fs_err::write(root.join("src/new.rs"), "new\n")?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["add", "src/new.rs"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["commit", "-qm", "local"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["update-ref", "refs/heads/local-base", "HEAD"],
    )
    .await?;
    let new = root.join("src/new.rs");
    assert_eq!(page(&new, &PathKind::File).await, None, "local upstream");
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &[
            "remote",
            "add",
            "fork",
            "git@github.com:someone/widgets.git",
        ],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["update-ref", "refs/remotes/fork/work", "HEAD"],
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        cwd,
        &["branch", "-q", "--set-upstream-to", "fork/work"],
    )
    .await?;
    assert_eq!(
        page(&new, &PathKind::File).await,
        None,
        "another remote's upstream"
    );
    Ok(())
}

/// A fork that landed in a single-branch clone under a fresh name, as
/// `workflow::recreate_worktree` leaves it, tracks its source branch in
/// config only, and `@{upstream}` does not resolve there: its files still
/// link to the pushed source branch.
#[tokio::test]
async fn a_renamed_fork_in_a_single_branch_clone_links_to_its_source_branch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = river_pilot_installer::ipc::strip_windows_verbatim(dir.path().canonicalize()?);
    let at = |path: &Path| path.to_str().unwrap().to_owned();
    let origin = at(&dir.join("origin.git"));
    run(
        &crate::credentials::Operation::new(),
        "git",
        &at(&dir),
        &["init", "-q", "--bare", "-b", "main", &origin],
    )
    .await?;
    let seed = dir.join("seed");
    fs_err::create_dir_all(seed.join("src"))?;
    let git = |args: &[&str]| {
        let seed = at(&seed);
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            run(&crate::credentials::Operation::new(), "git", &seed, &args).await
        }
    };
    git(&["init", "-q", "-b", "main"]).await?;
    git(&["config", "user.name", "River Pilot Test"]).await?;
    git(&["config", "user.email", "test@example.invalid"]).await?;
    fs_err::write(seed.join("src/changed.rs"), "before\n")?;
    git(&["add", "-A"]).await?;
    git(&["commit", "-qm", "fixture"]).await?;
    git(&["remote", "add", "origin", &origin]).await?;
    git(&["push", "-q", "origin", "main"]).await?;
    git(&["checkout", "-q", "-b", "work"]).await?;
    fs_err::write(seed.join("src/changed.rs"), "after\n")?;
    git(&["commit", "-qam", "change"]).await?;
    git(&["push", "-q", "origin", "work"]).await?;
    let pushed = git(&["rev-parse", "HEAD"]).await?;

    let clone = at(&dir.join("clone"));
    run(
        &crate::credentials::Operation::new(),
        "git",
        &at(&dir),
        &[
            "clone",
            "-q",
            "-c",
            "core.autocrlf=false",
            "--single-branch",
            "--branch",
            "main",
            &origin,
            &clone,
        ],
    )
    .await?;
    let fork = at(&dir.join("clone-work-2"));
    crate::workflow::recreate_worktree(
        &crate::machine::Machine,
        &serde_json::json!({
            "cwd": fork,
            "repository": clone,
            "branch": "work-2",
            "from": "work",
        }),
        std::time::Duration::from_secs(60),
    )
    .await?;
    run(
        &crate::credentials::Operation::new(),
        "git",
        &clone,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:acme/widgets.git",
        ],
    )
    .await?;
    assert_eq!(
        run(
            &crate::credentials::Operation::new(),
            "git",
            &clone,
            &["config", "--get-all", "remote.origin.fetch"]
        )
        .await?,
        "+refs/heads/main:refs/remotes/origin/main",
        "the clone's fetch mapping is its own"
    );
    assert!(
        run(
            &crate::credentials::Operation::new(),
            "git",
            &fork,
            &["rev-parse", "@{upstream}"]
        )
        .await
        .is_err(),
        "a single-branch clone's mapping leaves the upstream unresolved"
    );

    let changed = Path::new(&fork).join("src/changed.rs");
    assert_eq!(
        page(&changed, &PathKind::File).await,
        Some(format!(
            "https://github.com/acme/widgets/blob/{pushed}/src/changed.rs"
        ))
    );
    Ok(())
}

#[tokio::test]
async fn classify_path_on_skips_git_and_file_remote_url_resolves_lazily() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root = river_pilot_installer::ipc::strip_windows_verbatim(root.path().canonicalize()?);
    let pushed = checkout(&root).await?;
    let cwd = root.to_str().unwrap().to_owned();

    let info = crate::files::classify_path_on("src/same.rs".into(), cwd.clone()).await?;
    assert_eq!(info.kind, PathKind::File);
    assert_eq!(
        info.github, None,
        "classify_path_on must stay pure stat without git lookup"
    );

    let remote = crate::files::file_remote_url_on("src/same.rs".into(), cwd.clone()).await?;
    assert_eq!(
        remote,
        Some(crate::files::RemoteFileUrl {
            url: format!("https://github.com/acme/widgets/blob/{pushed}/src/same.rs"),
            forge: "GitHub".to_owned(),
        })
    );

    let modified = crate::files::file_remote_url_on("src/changed.rs".into(), cwd).await?;
    assert_eq!(modified, None);
    Ok(())
}
