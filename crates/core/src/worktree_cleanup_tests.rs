use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::{Config, KeepWorktrees, WorktreeCleanup},
    machine::Machine,
    model::SetupState,
    store::Store,
    workflow::inspect_workspace,
    worktree_cleanup::{
        MergedPr, Outcome, Report, disposable, due, merged_for, next_branch, sweep,
    },
};

fn git(path: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(path)
        .env("GIT_AUTHOR_NAME", "River Pilot Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "River Pilot Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

struct Quiet;

impl Events for Quiet {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// A repository with a bare `origin`, its main checkout, and a core whose
/// threads live in it.
struct Fixture {
    root: tempfile::TempDir,
    primary: PathBuf,
    core: Core,
}

/// Fails every announcement to the windows.
struct Broken;

impl Events for Broken {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        anyhow::bail!("the window is gone")
    }
}

impl Fixture {
    fn new(settings: WorktreeCleanup) -> Result<Self> {
        Self::with_events(settings, Arc::new(Quiet))
    }

    fn with_events(settings: WorktreeCleanup, events: Arc<dyn Events>) -> Result<Self> {
        let root = tempfile::tempdir()?;
        let base = root.path().canonicalize()?;
        let origin = base.join("origin.git");
        let primary = base.join("repo");
        fs_err::create_dir(&primary)?;
        git(
            &base,
            &[
                "init",
                "--bare",
                "-b",
                "main",
                origin.to_str().context("origin")?,
            ],
        )?;
        git(&primary, &["init", "-b", "main"])?;
        fs_err::write(primary.join(".gitignore"), ".env\nnode_modules/\n")?;
        git(&primary, &["add", ".gitignore"])?;
        git(&primary, &["commit", "-m", "base"])?;
        git(
            &primary,
            &[
                "remote",
                "add",
                "origin",
                origin.to_str().context("origin")?,
            ],
        )?;
        git(&primary, &["push", "-u", "origin", "main"])?;
        let data = base.join("data");
        fs_err::create_dir(&data)?;
        let state = Arc::new(State::new(
            Install {
                root: data.clone(),
                resource_dir: data.clone(),
                system_config_dir: data.clone(),
                version: "test".into(),
            },
            Store::open(&data)?,
            Config {
                worktree_cleanup: settings,
                ..Config::default()
            },
            None,
        )?);
        Ok(Self {
            root,
            primary,
            core: Core::new(state, events, Arc::new(NoopPlatform)),
        })
    }

    /// A worktree on `branch` with one commit, pushed.
    fn worktree(&self, branch: &str) -> Result<(PathBuf, String)> {
        let path = self
            .root
            .path()
            .canonicalize()?
            .join(branch.replace('/', "-"));
        git(
            &self.primary,
            &[
                "worktree",
                "add",
                "-b",
                branch,
                "--",
                path.to_str().context("path")?,
                "main",
            ],
        )?;
        fs_err::write(path.join("work.txt"), branch)?;
        git(&path, &["add", "work.txt"])?;
        git(&path, &["commit", "-m", branch])?;
        git(&path, &["push", "-u", "origin", branch])?;
        let head = git(&path, &["rev-parse", "HEAD"])?;
        Ok((path, head))
    }

    async fn thread(&self, cwd: &Path) -> Result<String> {
        let workspace = inspect_workspace(
            &Machine,
            &crate::credentials::Operation::new(),
            cwd.to_str().context("cwd")?,
        )
        .await?;
        let id = Uuid::new_v4().to_string();
        self.core.state.store.lock().create(
            &id,
            &format!("Thread on {}", cwd.display()),
            workspace,
        )?;
        Ok(id)
    }

    fn merged(&self, thread: &str, branch: &str, head: &str, ago: Duration) -> Result<()> {
        let number = rand_number(branch);
        let url = format!("https://github.com/o/r/pull/{number}");
        self.core.state.store.lock().conn.execute(
            "INSERT INTO prs(id, thread_id, body) VALUES (?1, ?2, ?3)",
            rusqlite::params![
                url,
                thread,
                json!({
                    "url": url,
                    "number": number,
                    "state": "MERGED",
                    "headRefName": branch,
                    "headRefOid": head,
                    "baseRefName": "main",
                    "mergedAt": (Utc::now() - ago).to_rfc3339(),
                })
                .to_string()
            ],
        )?;
        Ok(())
    }

    /// Lands other work on `main`, as a squash merge leaves it: the
    /// worktree's commit is not on `main`.
    fn squash_merge(&self) -> Result<()> {
        git(
            &self.primary,
            &["commit", "--allow-empty", "-m", "squashed"],
        )?;
        git(&self.primary, &["push", "origin", "main"])?;
        Ok(())
    }

    fn set(&self, settings: WorktreeCleanup) {
        self.core.state.config.lock().worktree_cleanup = settings;
    }
}

fn rand_number(branch: &str) -> u64 {
    branch.bytes().map(u64::from).sum()
}

fn entry<'a>(report: &'a Report, path: &Path) -> &'a crate::worktree_cleanup::Entry {
    report
        .entries
        .iter()
        .find(|entry| Path::new(&entry.path) == path)
        .unwrap_or_else(|| panic!("no entry for {}: {report:#?}", path.display()))
}

const ON: WorktreeCleanup = WorktreeCleanup {
    merged: true,
    after_hours: 0,
    keep: KeepWorktrees::UncommittedChanges,
};

#[tokio::test]
async fn a_merged_idle_clean_worktree_goes_and_comes_back_off_main() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (merged, _) = fixture.worktree("river-pilot/merged")?;
    fs_err::create_dir(merged.join("sub"))?;
    fs_err::write(merged.join("sub/part.txt"), "part")?;
    git(&merged, &["add", "sub"])?;
    git(&merged, &["commit", "-m", "part"])?;
    git(&merged, &["push", "origin", "river-pilot/merged"])?;
    let head = git(&merged, &["rev-parse", "HEAD"])?;
    // Ignored files do not keep a worktree under the default setting.
    fs_err::write(merged.join(".env"), "SECRET=1")?;
    let id = fixture.thread(&merged).await?;
    // A thread working in a folder inside the worktree shares it.
    let inside = fixture.thread(&merged.join("sub")).await?;
    let main_thread = fixture.thread(&fixture.primary).await?;
    fixture.merged(&id, "river-pilot/merged", &head, Duration::hours(2))?;
    fixture.merged(&main_thread, "main", "0000", Duration::hours(2))?;
    fixture.squash_merge()?;

    let report = sweep(&fixture.core, true).await?;

    assert_eq!(
        (report.removed, report.kept, report.failed),
        (1, 0, 0),
        "{report:#?}"
    );
    assert!(report.manual);
    let removed = entry(&report, &merged);
    assert_eq!(removed.outcome, Outcome::Removed);
    let mut on_it: Vec<&str> = removed
        .threads
        .iter()
        .map(|thread| thread.id.as_str())
        .collect();
    on_it.sort_unstable();
    let mut expected = [id.as_str(), inside.as_str()];
    expected.sort_unstable();
    assert_eq!(on_it, expected, "both threads on the worktree are named");
    assert!(!merged.exists(), "the worktree folder is gone");
    assert_eq!(
        git(
            &fixture.primary,
            &["branch", "--list", "river-pilot/merged"]
        )?,
        "river-pilot/merged",
        "the branch stays"
    );
    assert!(
        !report
            .entries
            .iter()
            .any(|entry| Path::new(&entry.path) == fixture.primary),
        "a main checkout is never a candidate"
    );
    let thread = fixture.core.state.store.lock().thread(&id)?;
    let setup = thread.setup.clone().context("the thread is parked")?;
    assert_eq!(setup.state, SetupState::Failed);
    let note = thread
        .worktree_removed
        .clone()
        .context("the thread says why")?;
    assert_eq!(note.branch, "river-pilot/merged-2");
    assert_eq!(note.number, rand_number("river-pilot/merged"));
    let journal = crate::store::rows(
        &fixture.core.state.store.lock().conn,
        "SELECT json_object('text',text) FROM journal WHERE thread_id=?1 AND kind='worktree'",
        [&id],
    )?;
    assert!(
        journal
            .iter()
            .any(|row| row["text"].as_str().unwrap_or("").contains("removed")),
        "the work log records the removal: {journal:?}"
    );

    // The thread's next turn runs the parked setup: a fresh worktree in the
    // same folder on a new branch off the default branch.
    crate::workflow::retry_failed_setup(&fixture.core, &id)?;
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none() && thread.worktree_removed.is_none());
    assert_eq!(Path::new(&thread.cwd), merged);
    assert_eq!(
        git(&merged, &["branch", "--show-current"])?,
        "river-pilot/merged-2"
    );
    assert_eq!(
        git(&merged, &["rev-parse", "HEAD"])?,
        git(&fixture.primary, &["rev-parse", "origin/main"])?,
        "the fresh worktree starts at the remote default branch"
    );

    // The other thread on it adopts the recreated worktree.
    let parked = fixture.core.state.store.lock().thread(&inside)?;
    assert!(parked.worktree_removed.is_some());
    crate::workflow::retry_failed_setup(&fixture.core, &inside)?;
    let adopted = crate::action::await_setup(&fixture.core, &inside).await?;
    assert!(adopted.setup.is_none());
    assert_eq!(Path::new(&adopted.cwd), merged);

    // Recreated, it has no merged PR on its new branch and stays.
    let again = sweep(&fixture.core, false).await?;
    assert_eq!(again.removed, 0, "{again:#?}");
    Ok(())
}

#[tokio::test]
async fn work_a_merge_would_lose_or_a_busy_thread_keeps_the_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (dirty, dirty_head) = fixture.worktree("river-pilot/dirty")?;
    fs_err::write(dirty.join("notes.txt"), "untracked")?;
    let (ahead, ahead_head) = fixture.worktree("river-pilot/ahead")?;
    git(
        &ahead,
        &["commit", "--allow-empty", "-m", "after the merge"],
    )?;
    let (open, _) = fixture.worktree("river-pilot/open")?;
    let (queued, queued_head) = fixture.worktree("river-pilot/queued")?;
    let (fresh, fresh_head) = fixture.worktree("river-pilot/fresh")?;
    for (path, branch, head) in [
        (&dirty, "river-pilot/dirty", Some(&dirty_head)),
        (&ahead, "river-pilot/ahead", Some(&ahead_head)),
        (&open, "river-pilot/open", None),
        (&queued, "river-pilot/queued", Some(&queued_head)),
    ] {
        let id = fixture.thread(path).await?;
        if let Some(head) = head {
            // Due under the 24-hour wait below, so each meets its own check.
            fixture.merged(&id, branch, head, Duration::hours(30))?;
        }
        if branch == "river-pilot/queued" {
            fixture
                .core
                .state
                .store
                .lock()
                .enqueue(&id, "next".into(), Vec::new(), Vec::new())?;
        }
    }
    let fresh_thread = fixture.thread(&fresh).await?;
    fixture.merged(
        &fresh_thread,
        "river-pilot/fresh",
        &fresh_head,
        Duration::minutes(30),
    )?;
    fixture.squash_merge()?;
    fixture.set(WorktreeCleanup {
        after_hours: 24,
        ..ON
    });

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(report.removed, 0, "{report:#?}");
    for (path, reason) in [
        (&dirty, "uncommitted changes (1 file)"),
        (&ahead, "commits that are not in PR"),
        (&open, "No merged pull request"),
        (&queued, "queued messages"),
        (&fresh, "due in 24 hours"),
    ] {
        let entry = entry(&report, path);
        assert_eq!(entry.outcome, Outcome::Kept, "{entry:?}");
        assert!(
            entry.reason.contains(reason),
            "{} kept for {reason}: {entry:?}",
            path.display()
        );
        assert!(path.exists());
    }
    let threads = fixture.core.state.store.lock().threads()?;
    assert!(
        threads.iter().all(|thread| thread.setup.is_none()),
        "a kept worktree's thread is never parked"
    );
    Ok(())
}

#[tokio::test]
async fn any_local_files_keeps_ignored_files_but_not_dependency_caches() -> Result<()> {
    let fixture = Fixture::new(WorktreeCleanup {
        keep: KeepWorktrees::AnyLocalFiles,
        ..ON
    })?;
    let (secret, secret_head) = fixture.worktree("river-pilot/secret")?;
    fs_err::write(secret.join(".env"), "SECRET=1")?;
    let (cache, cache_head) = fixture.worktree("river-pilot/cache")?;
    fs_err::create_dir_all(cache.join("node_modules/left-pad"))?;
    fs_err::write(cache.join("node_modules/left-pad/index.js"), "")?;
    for (path, branch, head) in [
        (&secret, "river-pilot/secret", &secret_head),
        (&cache, "river-pilot/cache", &cache_head),
    ] {
        let id = fixture.thread(path).await?;
        fixture.merged(&id, branch, head, Duration::hours(2))?;
    }

    let report = sweep(&fixture.core, false).await?;

    let kept = entry(&report, &secret);
    assert_eq!(kept.outcome, Outcome::Kept);
    assert!(kept.reason.contains(".env"), "{kept:?}");
    assert!(secret.join(".env").exists());
    assert_eq!(entry(&report, &cache).outcome, Outcome::Removed);
    assert!(!cache.exists());
    Ok(())
}

#[tokio::test]
async fn a_sweep_refuses_while_the_setting_is_off() -> Result<()> {
    let fixture = Fixture::new(WorktreeCleanup::default())?;
    let (path, head) = fixture.worktree("river-pilot/off")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/off", &head, Duration::days(30))?;
    assert!(sweep(&fixture.core, true).await.is_err());
    assert!(path.exists());
    Ok(())
}

#[test]
fn a_worktree_is_due_after_the_later_of_the_merge_and_the_last_turn() {
    let merged = Utc::now() - Duration::hours(10);
    assert_eq!(due(merged, None, 24), merged + Duration::hours(24));
    let turn = Utc::now() - Duration::hours(1);
    assert_eq!(due(merged, Some(turn), 24), turn + Duration::hours(24));
    let earlier = merged - Duration::hours(5);
    assert_eq!(due(merged, Some(earlier), 0), merged);
}

#[test]
fn only_a_pull_request_from_the_branch_attached_to_a_thread_on_it_counts() {
    let pr = |url: &str, branch: &str, threads: &[&str], hours: i64| MergedPr {
        url: url.into(),
        number: 1,
        branch: branch.into(),
        head: "abc".into(),
        base: "main".into(),
        merged_at: Utc::now() - Duration::hours(hours),
        threads: threads.iter().map(|id| (*id).to_owned()).collect(),
    };
    let merged = [
        pr("older", "feature", &["a"], 5),
        pr("newer", "feature", &["owner", "a"], 1),
        pr("other-branch", "other", &["a"], 1),
        pr("other-thread", "feature", &["b"], 0),
    ];
    assert_eq!(
        merged_for(&merged, &["a"], "feature").map(|pr| pr.url.as_str()),
        Some("newer")
    );
    assert!(merged_for(&merged, &["c"], "feature").is_none());
    assert!(merged_for(&merged, &["a"], "missing").is_none());
}

#[test]
fn dependency_caches_and_build_output_are_disposable() {
    for path in [
        "node_modules/",
        "apps/web/node_modules/",
        "target/",
        ".venv/",
        "a/__pycache__/",
        ".DS_Store",
    ] {
        assert!(disposable(path), "{path}");
    }
    for path in [
        ".env",
        "config/.env.local",
        "terraform.tfstate",
        "build-notes/",
        "my_target/",
    ] {
        assert!(!disposable(path), "{path}");
    }
}

#[test]
fn a_recreated_worktree_gets_the_next_free_numbered_branch() {
    assert_eq!(
        next_branch("river-pilot/fix", |_| false),
        "river-pilot/fix-2"
    );
    assert_eq!(
        next_branch("river-pilot/fix-2", |_| false),
        "river-pilot/fix-3"
    );
    assert_eq!(
        next_branch("river-pilot/fix", |name| name == "river-pilot/fix-2"
            || name == "river-pilot/fix-3"),
        "river-pilot/fix-4"
    );
    assert_eq!(
        next_branch("river-pilot/fix-3", |name| name == "river-pilot/fix-2"),
        "river-pilot/fix-4"
    );
    assert_eq!(
        next_branch("river-pilot/v2-api", |_| false),
        "river-pilot/v2-api-2"
    );
}

#[tokio::test]
async fn edits_git_is_told_to_hide_keep_the_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let mut kept = Vec::new();
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let branch = format!("river-pilot/hidden{flag}");
        let (path, head) = fixture.worktree(&branch)?;
        git(&path, &["update-index", flag, "work.txt"])?;
        fs_err::write(path.join("work.txt"), "an edit git status does not show")?;
        assert_eq!(
            git(&path, &["status", "--porcelain"])?,
            "",
            "{flag} hides the edit"
        );
        let id = fixture.thread(&path).await?;
        fixture.merged(&id, &branch, &head, Duration::hours(2))?;
        kept.push(path);
    }

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(report.removed, 0, "{report:#?}");
    for path in &kept {
        let entry = entry(&report, path);
        assert!(
            entry.reason.contains("assume-unchanged or skip-worktree"),
            "{entry:?}"
        );
        assert_eq!(
            fs_err::read_to_string(path.join("work.txt"))?,
            "an edit git status does not show"
        );
    }
    Ok(())
}

/// What a test does to a worktree between parking and the last look.
type Change = Box<dyn FnOnce(&Core, &Path)>;

/// Sweeps one merged worktree, running `change` after its threads are
/// parked and before the last look, and returns the report, the worktree
/// and its thread.
async fn sweep_changing(
    settings: WorktreeCleanup,
    change: impl FnOnce(&Core, &Path) + 'static,
) -> Result<(Fixture, Report, PathBuf, String)> {
    let fixture = Fixture::new(settings)?;
    let (path, head) = fixture.worktree("river-pilot/late")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/late", &head, Duration::hours(2))?;
    let (core, at) = (fixture.core.clone(), path.clone());
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || change(&core, &at)));
    });
    let report = sweep(&fixture.core, false).await?;
    Ok((fixture, report, path, id))
}

#[tokio::test]
async fn the_last_look_keeps_a_worktree_that_changed_after_its_threads_were_parked() -> Result<()> {
    let cases: Vec<(&str, WorktreeCleanup, Change)> = vec![
        (
            "ignored files",
            WorktreeCleanup {
                keep: KeepWorktrees::AnyLocalFiles,
                ..ON
            },
            Box::new(|_, path| fs_err::write(path.join(".env"), "SECRET=1").unwrap()),
        ),
        (
            "setting changed",
            ON,
            Box::new(|core, _| core.state.config.lock().worktree_cleanup.merged = false),
        ),
        (
            "branch or HEAD changed",
            ON,
            Box::new(|_, path| {
                git(path, &["switch", "-c", "river-pilot/unmerged"]).unwrap();
                git(path, &["commit", "--allow-empty", "-m", "unpushed"]).unwrap();
            }),
        ),
    ];
    for (reason, settings, change) in cases {
        let (fixture, report, path, id) = sweep_changing(settings, change).await?;
        let entry = entry(&report, &path);
        assert_eq!(entry.outcome, Outcome::Kept, "{reason}: {entry:?}");
        assert!(entry.reason.contains(reason), "{reason}: {entry:?}");
        assert!(path.exists());
        let thread = fixture.core.state.store.lock().thread(&id)?;
        assert!(
            thread.setup.is_none() && thread.worktree_removed.is_none(),
            "{reason}: a kept worktree's thread goes back to it"
        );
    }
    Ok(())
}

#[tokio::test]
async fn no_thread_binds_to_a_worktree_while_it_is_being_removed() -> Result<()> {
    let refused = Arc::new(parking_lot::Mutex::new(None));
    let seen = refused.clone();
    let (fixture, report, path, _) = sweep_changing(ON, move |core, path| {
        let workspace = crate::model::Workspace {
            cwd: path.join("sub").to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        let created =
            core.state
                .store
                .lock()
                .create(&Uuid::new_v4().to_string(), "Late", workspace);
        *seen.lock() = Some(created.map(|_| ()).map_err(|error| format!("{error:#}")));
    })
    .await?;
    let refused = refused.lock().clone().context("the hook ran")?;
    assert!(
        refused
            .as_ref()
            .is_err_and(|error| error.contains("being removed")),
        "{refused:?}"
    );
    assert_eq!(entry(&report, &path).outcome, Outcome::Removed);
    // Once the removal ends, the folder takes threads again.
    let workspace = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        fixture.primary.to_str().context("primary")?,
    )
    .await?;
    let mut later = workspace.clone();
    later.cwd = path.to_string_lossy().into_owned();
    fixture
        .core
        .state
        .store
        .lock()
        .create(&Uuid::new_v4().to_string(), "Later", later)?;
    Ok(())
}

#[tokio::test]
async fn a_restart_leaves_a_cleaned_worktree_dormant_and_settles_an_interrupted_removal()
-> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (cleaned, head) = fixture.worktree("river-pilot/cleaned")?;
    let id = fixture.thread(&cleaned).await?;
    fixture.merged(&id, "river-pilot/cleaned", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    assert!(!crate::workflow::intent_path(&fixture.core.state, &id).exists());
    crate::worktree_cleanup::startup(&fixture.core).await?;
    let dormant = fixture.core.state.store.lock().thread(&id)?;
    assert!(!cleaned.exists(), "a restart recreates nothing on its own");
    assert_eq!(
        dormant.setup.map(|setup| setup.state),
        Some(SetupState::Failed)
    );
    assert!(dormant.worktree_removed.is_some());

    // River Pilot stopped with a thread parked: the worktree still whole goes back
    // to it; one already gone leaves it dormant. Recovery, before any setup
    // resumes, settles both and drops their intents.
    let (whole, _) = fixture.worktree("river-pilot/whole")?;
    let (gone, _) = fixture.worktree("river-pilot/gone")?;
    let mut parked = Vec::new();
    for path in [&whole, &gone] {
        let id = fixture.thread(path).await?;
        park_by_hand(&fixture, &id, path, "river-pilot/next")?;
        parked.push(id);
    }
    git(
        &fixture.primary,
        &["worktree", "remove", "--", gone.to_str().context("gone")?],
    )?;
    crate::worktree_cleanup::startup(&fixture.core).await?;
    for id in &parked {
        assert!(!crate::workflow::intent_path(&fixture.core.state, id).exists());
    }
    let store = fixture.core.state.store.lock();
    let back = store.thread(&parked[0])?;
    assert!(back.setup.is_none() && back.worktree_removed.is_none());
    let left = store.thread(&parked[1])?;
    assert_eq!(
        left.setup.map(|setup| setup.state),
        Some(SetupState::Failed)
    );
    assert!(left.worktree_removed.is_some());
    for id in &parked {
        assert!(!crate::workflow::intent_path(&fixture.core.state, id).exists());
    }
    Ok(())
}

#[tokio::test]
async fn a_peer_event_for_a_dormant_thread_asks_for_its_worktree_back() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/mail")?;
    let id = fixture.thread(&path).await?;
    let sender = fixture.thread(&fixture.primary).await?;
    fixture.merged(&id, "river-pilot/mail", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    let mut store = fixture.core.state.store.lock();
    assert!(!crate::worktree_cleanup::dormant_with_mail(&store, &id)?);
    store.post_peer(
        &id,
        &sender,
        None,
        crate::delegation::PeerKind::Message,
        "One more thing",
    )?;
    assert!(crate::worktree_cleanup::dormant_with_mail(&store, &id)?);
    assert!(!crate::worktree_cleanup::dormant_with_mail(
        &store, &sender
    )?);
    Ok(())
}

/// What `park` leaves when River Pilot stops mid-removal: the thread Preparing on
/// the removal, with its recreation intent in place.
fn park_by_hand(fixture: &Fixture, id: &str, path: &Path, branch: &str) -> Result<()> {
    fs_err::write(
        crate::workflow::intent_path(&fixture.core.state, id),
        serde_json::to_string(&serde_json::json!({
            "requestId": "test",
            "cwd": fixture.primary.to_string_lossy(),
            "destination": path.to_string_lossy(),
            "branch": branch,
        }))?,
    )?;
    let mut store = fixture.core.state.store.lock();
    let mut thread = store.set_setup(
        id,
        Some(crate::model::Setup {
            state: SetupState::Preparing,
            detail: "Removing the worktree; PR #1 merged".into(),
            reason: None,
        }),
    )?;
    thread.worktree_removed = Some(crate::model::RemovedWorktree {
        pull_request: "https://github.com/o/r/pull/1".into(),
        number: 1,
        branch: branch.into(),
        path: path.to_string_lossy().into_owned(),
        repository: fixture.primary.to_string_lossy().into_owned(),
        removing: true,
        deleting: true,
        previous: None,
    });
    store.save_thread(&thread)?;
    Ok(())
}

fn woken() -> Vec<String> {
    crate::worktree_cleanup::WOKEN.with(|woken| woken.borrow_mut().drain(..).collect())
}

#[tokio::test]
async fn a_fork_prepared_before_parking_is_never_placed_in_the_removed_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/forked")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/forked", &head, Duration::hours(2))?;
    let mut prepared = fixture.core.state.store.lock().prepare_fork(&id, None)?;
    let fork = prepared.thread.id.clone();
    let placed = Arc::new(parking_lot::Mutex::new(None));
    let seen = placed.clone();
    let core = fixture.core.clone();
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let result = core.state.store.lock().place_fork(&mut prepared);
            *seen.lock() = Some(result.map(|_| ()).map_err(|error| format!("{error:#}")));
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    let placed = placed.lock().clone().context("the hook ran")?;
    assert!(placed.is_err(), "{placed:?}");
    assert!(
        fixture.core.state.store.lock().thread(&fork).is_err(),
        "no fork row"
    );
    assert_eq!(entry(&report, &path).outcome, Outcome::Removed);
    Ok(())
}

#[tokio::test]
async fn a_second_retry_while_the_first_recreates_changes_nothing() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/twice")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/twice", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    crate::workflow::retry_failed_setup(&fixture.core, &id)?;
    let intent = fs_err::read_to_string(crate::workflow::intent_path(&fixture.core.state, &id))?;
    crate::workflow::retry_failed_setup(&fixture.core, &id)?;
    assert_eq!(
        fs_err::read_to_string(crate::workflow::intent_path(&fixture.core.state, &id))?,
        intent,
        "the second retry writes no intent over the first"
    );
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none() && thread.worktree_removed.is_none());
    assert_eq!(
        git(&path, &["branch", "--show-current"])?,
        "river-pilot/twice-2"
    );
    Ok(())
}

#[tokio::test]
async fn a_cancelled_removal_delivers_what_waited_and_a_failed_recreation_stays_retryable()
-> Result<()> {
    // Cancelled: a peer event came in while parked, then a new file kept
    // the worktree.
    let fixture = Fixture::new(ON)?;
    let (kept, kept_head) = fixture.worktree("river-pilot/kept")?;
    let id = fixture.thread(&kept).await?;
    let sender = fixture.thread(&fixture.primary).await?;
    fixture.merged(&id, "river-pilot/kept", &kept_head, Duration::hours(2))?;
    let (core, at, to, from) = (
        fixture.core.clone(),
        kept.clone(),
        id.clone(),
        sender.clone(),
    );
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            core.state
                .store
                .lock()
                .post_peer(
                    &to,
                    &from,
                    None,
                    crate::delegation::PeerKind::Message,
                    "Still there?",
                )
                .unwrap();
            fs_err::write(at.join("notes.txt"), "new").unwrap();
        }));
    });
    woken();
    let report = sweep(&fixture.core, false).await?;
    assert_eq!(entry(&report, &kept).outcome, Outcome::Kept);
    assert!(fixture.core.state.store.lock().thread(&id)?.setup.is_none());
    assert!(woken().contains(&id), "the refused peer wake is delivered");

    // Removed with a peer event waiting: the thread is claimed for its
    // recreation at once, which brings the worktree back.
    let (gone, gone_head) = fixture.worktree("river-pilot/blocked")?;
    let blocked = fixture.thread(&gone).await?;
    fixture.merged(
        &blocked,
        "river-pilot/blocked",
        &gone_head,
        Duration::hours(2),
    )?;
    let (core, to, from) = (fixture.core.clone(), blocked.clone(), sender.clone());
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            core.state
                .store
                .lock()
                .post_peer(
                    &to,
                    &from,
                    None,
                    crate::delegation::PeerKind::Message,
                    "Next step",
                )
                .unwrap();
        }));
    });
    let report = sweep(&fixture.core, false).await?;
    assert_eq!(entry(&report, &gone).outcome, Outcome::Removed);
    let thread = crate::action::await_setup(&fixture.core, &blocked).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(
        git(&gone, &["branch", "--show-current"])?,
        "river-pilot/blocked-2"
    );
    Ok(())
}

#[tokio::test]
async fn a_recovery_recreates_a_dormant_thread_with_mail() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/crashed")?;
    let id = fixture.thread(&path).await?;
    let sender = fixture.thread(&fixture.primary).await?;
    park_by_hand(&fixture, &id, &path, "river-pilot/crashed-2")?;
    fixture.core.state.store.lock().post_peer(
        &id,
        &sender,
        None,
        crate::delegation::PeerKind::Message,
        "Waiting",
    )?;
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;
    crate::worktree_cleanup::startup(&fixture.core).await?;
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none());
    assert_eq!(
        git(&path, &["branch", "--show-current"])?,
        "river-pilot/crashed-2"
    );
    Ok(())
}

#[tokio::test]
async fn a_removal_git_stops_part_way_never_hands_back_a_broken_checkout() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/stuck")?;
    let locked = path.join("node_modules/pkg");
    fs_err::create_dir_all(&locked)?;
    fs_err::write(locked.join("index.js"), "")?;
    fs_err::set_permissions(&locked, std::fs::Permissions::from_mode(0o555))?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/stuck", &head, Duration::hours(2))?;

    let report = sweep(&fixture.core, false).await;

    fs_err::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))?;
    let report = report?;
    let thread = fixture.core.state.store.lock().thread(&id)?;
    let whole = path.join(".git").exists()
        && path.join("work.txt").exists()
        && git(&path, &["status", "--porcelain"]).is_ok_and(|status| status.is_empty());
    match entry(&report, &path).outcome {
        Outcome::Removed => assert!(!path.exists()),
        Outcome::Failed | Outcome::Kept => assert_eq!(
            thread.setup.is_none(),
            whole,
            "a thread goes back only to a whole checkout: {:?}",
            thread.setup
        ),
    }
    Ok(())
}

#[tokio::test]
#[ignore = "measurement: prints the cleanup's longest store-lock holds"]
async fn measure_lock_holds_for_a_hundred_threads_on_one_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/hundred")?;
    let mut ids = Vec::new();
    for _ in 0..100 {
        ids.push(fixture.thread(&path).await?);
    }
    fixture.merged(&ids[0], "river-pilot/hundred", &head, Duration::hours(2))?;
    fixture.core.state.store.reset();
    let report = sweep(&fixture.core, false).await?;
    assert_eq!(report.removed, 1, "{report:#?}");
    for (site, stats) in fixture.core.state.store.sites() {
        if site.contains("worktree_cleanup.rs") {
            println!("{site}: {} holds, max {:?}", stats.count, stats.hold.max);
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_claim_writes_its_intent_before_it_holds_the_thread() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/claimed")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/claimed", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    let intent = crate::workflow::intent_path(&fixture.core.state, &id);

    // The write fails: the thread stays dormant, not Preparing.
    fs_err::create_dir(&intent)?;
    let refused = crate::worktree_cleanup::claim(&fixture.core, &id);
    assert!(refused.is_err());
    let thread = fixture.core.state.store.lock().thread(&id)?;
    assert_eq!(
        thread.setup.map(|setup| setup.state),
        Some(SetupState::Failed)
    );
    fs_err::remove_dir(&intent)?;
    let strays: Vec<_> = fs_err::read_dir(intent.parent().context("data")?)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        strays.is_empty(),
        "a failed claim leaves no staged intent: {strays:?}"
    );

    // Claimed and then River Pilot stops before its worker starts: the intent is
    // there, and the restart's resume recreates the worktree.
    let claimed = crate::worktree_cleanup::claim(&fixture.core, &id)?;
    assert!(claimed.is_some() && intent.exists());
    crate::worktree_cleanup::startup(&fixture.core).await?;
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none());
    assert_eq!(
        git(&path, &["branch", "--show-current"])?,
        "river-pilot/claimed-2"
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_announcement_does_not_stop_a_recreation() -> Result<()> {
    let fixture = Fixture::with_events(ON, Arc::new(Broken))?;
    let (path, head) = fixture.worktree("river-pilot/quiet")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/quiet", &head, Duration::hours(2))?;
    let report = sweep(&fixture.core, false).await?;
    assert_eq!(entry(&report, &path).outcome, Outcome::Removed);
    crate::workflow::retry_failed_setup(&fixture.core, &id)?;
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none());
    assert!(path.exists());
    Ok(())
}

#[tokio::test]
async fn threads_sharing_a_removed_worktree_all_get_the_one_recreated() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/shared")?;
    let mut ids = Vec::new();
    for _ in 0..8 {
        ids.push(fixture.thread(&path).await?);
    }
    fixture.merged(&ids[0], "river-pilot/shared", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    for id in &ids {
        crate::workflow::retry_failed_setup(&fixture.core, id)?;
    }
    for id in &ids {
        let thread = crate::action::await_setup(&fixture.core, id).await?;
        assert!(thread.setup.is_none(), "{id}: {:?}", thread.setup);
        assert_eq!(Path::new(&thread.cwd), path);
    }
    assert_eq!(
        git(&path, &["branch", "--show-current"])?,
        "river-pilot/shared-2"
    );
    Ok(())
}

#[tokio::test]
async fn slow_storage_never_holds_the_store_lock_while_a_claim_writes_or_renames() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/slow")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/slow", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    // Midway through the claim's intent write, an unrelated reader on another
    // thread takes the store lock, and the write waits until it has: only a
    // claim that held the lock meanwhile runs out the bound.
    let (asked, ask) = std::sync::mpsc::channel::<()>();
    let (took, taken) = std::sync::mpsc::channel::<()>();
    let got = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = got.clone();
    crate::worktree_cleanup::MID_INTENT_WRITE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let reached = asked.send(()).is_ok()
                && taken
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .is_ok();
            seen.set(Some(reached));
        }));
    });
    let core = fixture.core.clone();
    std::thread::scope(|scope| -> Result<()> {
        let reader = scope.spawn(move || {
            if ask.recv().is_ok() {
                drop(core.state.store.lock());
                let _ = took.send(());
            }
        });
        let retried = crate::workflow::retry_failed_setup(&fixture.core, &id);
        // Unblocks the reader if the claim never wrote an intent.
        crate::worktree_cleanup::MID_INTENT_WRITE.with(|hook| hook.borrow_mut().take());
        reader
            .join()
            .map_err(|_| anyhow::anyhow!("the reader panicked"))?;
        retried
    })?;
    assert_eq!(
        got.get(),
        Some(true),
        "an unrelated store reader could not take the store lock while the claim wrote its intent"
    );
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none());
    Ok(())
}

#[tokio::test]
async fn a_recovery_delivers_a_queue_unless_the_queue_is_paused() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let mut ids = Vec::new();
    for (branch, paused) in [
        ("river-pilot/queued-open", false),
        ("river-pilot/queued-paused", true),
    ] {
        let (path, _) = fixture.worktree(branch)?;
        let id = fixture.thread(&path).await?;
        park_by_hand(&fixture, &id, &path, &format!("{branch}-2"))?;
        {
            let mut store = fixture.core.state.store.lock();
            store.enqueue(&id, "carry on".into(), Vec::new(), Vec::new())?;
            let mut thread = store.thread(&id)?;
            thread.queue_paused = paused;
            store.save_thread(&thread)?;
        }
        git(
            &fixture.primary,
            &["worktree", "remove", "--", path.to_str().context("path")?],
        )?;
        ids.push(id);
    }
    crate::worktree_cleanup::DELIVERED.with(|delivered| delivered.borrow_mut().clear());
    crate::worktree_cleanup::startup(&fixture.core).await?;
    let delivered =
        crate::worktree_cleanup::DELIVERED.with(|delivered| delivered.borrow_mut().clone());
    assert_eq!(
        delivered,
        vec![ids[0].clone()],
        "only the open queue is delivered"
    );
    // The open queue's worktree is recreated for it; the paused one stays
    // dormant until its queue opens.
    let open = crate::action::await_setup(&fixture.core, &ids[0]).await?;
    assert!(open.setup.is_none(), "{:?}", open.setup);
    let paused = fixture.core.state.store.lock().thread(&ids[1])?;
    assert!(crate::worktree_cleanup::dormant_note(&paused).is_some());
    for id in &ids {
        assert_eq!(fixture.core.state.store.lock().queued(Some(id))?.len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn threads_park_one_at_a_time_and_a_late_refusal_unparks_them_all() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/crowded")?;
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(fixture.thread(&path).await?);
    }
    fixture.merged(&ids[0], "river-pilot/crowded", &head, Duration::hours(2))?;
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    let late = sorted.last().cloned().context("threads")?;
    let (core, busy) = (fixture.core.clone(), late.clone());
    crate::worktree_cleanup::AFTER_FIRST_PARKED.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            core.state
                .store
                .lock()
                .enqueue(&busy, "late".into(), Vec::new(), Vec::new())
                .unwrap();
        }));
    });
    woken();

    let report = sweep(&fixture.core, false).await?;

    let entry = entry(&report, &path);
    assert_eq!(entry.outcome, Outcome::Kept, "{entry:?}");
    assert!(entry.reason.contains("queued messages"), "{entry:?}");
    assert!(path.exists());
    for id in &ids {
        let thread = fixture.core.state.store.lock().thread(id)?;
        assert!(
            thread.setup.is_none() && thread.worktree_removed.is_none(),
            "{id} unparked"
        );
        assert!(!crate::workflow::intent_path(&fixture.core.state, id).exists());
    }
    // Every thread before the late one parked, and is woken going back.
    assert_eq!(woken().len(), ids.len() - 1);
    Ok(())
}

#[tokio::test]
async fn a_thread_rebound_between_parkings_keeps_the_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/rebound")?;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(fixture.thread(&path).await?);
    }
    fixture.merged(&ids[0], "river-pilot/rebound", &head, Duration::hours(2))?;
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    let moved = sorted.last().cloned().context("threads")?;
    let elsewhere = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        fixture.primary.to_str().context("primary")?,
    )
    .await?;
    let (core, id) = (fixture.core.clone(), moved.clone());
    crate::worktree_cleanup::AFTER_FIRST_PARKED.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            core.state.store.lock().bind(&id, elsewhere).unwrap();
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    let entry = entry(&report, &path);
    assert_eq!(entry.outcome, Outcome::Kept, "{entry:?}");
    assert!(entry.reason.contains("changed its workspace"), "{entry:?}");
    assert!(path.exists());
    let store = fixture.core.state.store.lock();
    for id in &ids {
        let thread = store.thread(id)?;
        assert!(
            thread.setup.is_none() && thread.worktree_removed.is_none(),
            "{id}"
        );
    }
    assert_eq!(Path::new(&store.thread(&moved)?.cwd), fixture.primary);
    Ok(())
}

#[tokio::test]
async fn an_older_build_can_resume_every_state_cleanup_holds_a_thread_preparing_in() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    // While parked and while claimed, the thread's intent recreates the
    // worktree on its fresh branch.
    let (path, head) = fixture.worktree("river-pilot/rollback")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/rollback", &head, Duration::hours(2))?;
    let seen = Arc::new(parking_lot::Mutex::new(None));
    let (state, at, saw) = (fixture.core.state.clone(), id.clone(), seen.clone());
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            *saw.lock() = fs_err::read_to_string(crate::workflow::intent_path(&state, &at)).ok();
        }));
    });
    sweep(&fixture.core, false).await?;
    let intent: Value =
        serde_json::from_str(&seen.lock().clone().context("an intent while parked")?)?;
    assert_eq!(intent["destination"].as_str(), path.to_str());
    assert_eq!(intent["branch"], "river-pilot/rollback-2");
    assert!(crate::worktree_cleanup::claim(&fixture.core, &id)?.is_some());
    let intent: Value = serde_json::from_str(&fs_err::read_to_string(
        crate::workflow::intent_path(&fixture.core.state, &id),
    )?)?;
    assert_eq!(intent["destination"].as_str(), path.to_str());

    // An older build's startup runs whatever intent it finds. A folder still
    // in place, whole or partly deleted, is not on the fresh branch, so the
    // setup fails and can be retried, dismissed or replaced; a folder that
    // is gone is recreated.
    let (whole, _) = fixture.worktree("river-pilot/old-whole")?;
    let (partial, _) = fixture.worktree("river-pilot/old-partial")?;
    let (gone, _) = fixture.worktree("river-pilot/old-gone")?;
    let mut parked = Vec::new();
    for (path, branch) in [
        (&whole, "river-pilot/old-whole-2"),
        (&partial, "river-pilot/old-partial-2"),
        (&gone, "river-pilot/old-gone-2"),
    ] {
        let id = fixture.thread(path).await?;
        park_by_hand(&fixture, &id, path, branch)?;
        parked.push(id);
    }
    fs_err::remove_file(partial.join(".git"))?;
    fs_err::remove_file(partial.join("work.txt"))?;
    git(
        &fixture.primary,
        &["worktree", "remove", "--", gone.to_str().context("gone")?],
    )?;
    for id in &parked {
        crate::workflow::restart_setup(&mut fixture.core.state.store.lock(), id)?;
        crate::workflow::spawn_setup(fixture.core.clone(), id.clone())?;
    }
    for (id, path) in [(&parked[0], &whole), (&parked[1], &partial)] {
        assert!(crate::action::await_setup(&fixture.core, id).await.is_err());
        let thread = fixture.core.state.store.lock().thread(id)?;
        assert_eq!(
            thread.setup.map(|setup| setup.state),
            Some(SetupState::Failed),
            "{}",
            path.display()
        );
    }
    let recreated = crate::action::await_setup(&fixture.core, &parked[2]).await?;
    assert!(recreated.setup.is_none(), "{:?}", recreated.setup);
    assert_eq!(
        git(&gone, &["branch", "--show-current"])?,
        "river-pilot/old-gone-2"
    );
    Ok(())
}

#[tokio::test]
async fn a_dormant_sibling_does_not_keep_a_recreated_shared_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/siblings")?;
    let resumed = fixture.thread(&path).await?;
    let idle = fixture.thread(&path).await?;
    fixture.merged(&resumed, "river-pilot/siblings", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    crate::workflow::retry_failed_setup(&fixture.core, &resumed)?;
    crate::action::await_setup(&fixture.core, &resumed).await?;
    let branch = git(&path, &["branch", "--show-current"])?;
    let again = git(&path, &["rev-parse", "HEAD"])?;
    let still = fixture.core.state.store.lock().thread(&idle)?;
    assert!(crate::worktree_cleanup::dormant_note(&still).is_some());

    // Only one sibling came back; its next pull request merges.
    fixture.merged(&resumed, &branch, &again, Duration::hours(2))?;
    let report = sweep(&fixture.core, false).await?;

    assert_eq!(entry(&report, &path).outcome, Outcome::Removed);
    assert!(!path.exists());
    let store = fixture.core.state.store.lock();
    for id in [&resumed, &idle] {
        let thread = store.thread(id)?;
        let note = crate::worktree_cleanup::dormant_note(&thread).context("dormant")?;
        assert_ne!(note.branch, branch, "{id} recreates on a fresh branch");
    }
    Ok(())
}

#[tokio::test]
async fn a_thread_whose_worktree_cleanup_removed_can_be_deleted() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/deleted")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/deleted", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    let mut store = fixture.core.state.store.lock();
    let mut thread = store.thread(&id)?;
    thread.placement = crate::model::Placement::Retired;
    store.save_thread(&thread)?;
    assert!(store.delete_thread(&id)?.deleted);
    Ok(())
}

#[tokio::test]
async fn a_removal_keeps_what_else_changed_on_its_threads() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/edited")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/edited", &head, Duration::hours(2))?;
    let (core, at) = (fixture.core.clone(), id.clone());
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let store = core.state.store.lock();
            let mut thread = store.thread(&at).unwrap();
            thread.queue_paused = true;
            thread.instructions = "Keep these".into();
            store.save_thread(&thread).unwrap();
        }));
    });
    let report = sweep(&fixture.core, false).await?;
    assert_eq!(entry(&report, &path).outcome, Outcome::Removed);
    let thread = fixture.core.state.store.lock().thread(&id)?;
    assert!(thread.queue_paused);
    assert_eq!(thread.instructions, "Keep these");
    assert!(crate::worktree_cleanup::dormant_note(&thread).is_some());
    Ok(())
}

#[tokio::test]
async fn a_startup_leaves_parked_intents_to_recovery_and_drops_stale_ones() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/stale")?;
    let dormant = fixture.thread(&path).await?;
    fixture.merged(&dormant, "river-pilot/stale", &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    let deleted = fixture.thread(&fixture.primary).await?;
    {
        let mut store = fixture.core.state.store.lock();
        let mut thread = store.thread(&deleted)?;
        thread.placement = crate::model::Placement::Retired;
        store.save_thread(&thread)?;
        store.delete_thread(&deleted)?;
    }
    let (parked_path, _) = fixture.worktree("river-pilot/parked")?;
    let parked = fixture.thread(&parked_path).await?;
    park_by_hand(&fixture, &parked, &parked_path, "river-pilot/parked-2")?;
    for id in [&dormant, &deleted] {
        fs_err::write(crate::workflow::intent_path(&fixture.core.state, id), "{}")?;
    }

    crate::workflow::resume_setups(&fixture.core)?;

    for id in [&dormant, &deleted] {
        assert!(!crate::workflow::intent_path(&fixture.core.state, id).exists());
    }
    let thread = fixture.core.state.store.lock().thread(&dormant)?;
    assert!(crate::worktree_cleanup::dormant_note(&thread).is_some());
    assert!(crate::workflow::intent_path(&fixture.core.state, &parked).exists());
    crate::worktree_cleanup::recover(&fixture.core).await?;
    assert!(!crate::workflow::intent_path(&fixture.core.state, &parked).exists());
    let thread = fixture.core.state.store.lock().thread(&parked)?;
    assert!(thread.setup.is_none(), "a whole worktree goes back to it");
    Ok(())
}

#[tokio::test]
async fn no_plan_is_delegated_into_a_worktree_while_it_is_being_removed() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, head) = fixture.worktree("river-pilot/delegated")?;
    let first = fixture.thread(&path).await?;
    let second = fixture.thread(&path).await?;
    fixture.merged(&first, "river-pilot/delegated", &head, Duration::hours(2))?;
    // The one parked last owns the plan: still idle after the first parks.
    let owner = std::cmp::max(first.clone(), second.clone());
    let plan = fixture.core.state.store.lock().create_plan(
        &owner,
        json!({"name":"Plan","overview":"Overview","plan":"# Work","todos":[]}),
    )?;
    let delegated = Arc::new(parking_lot::Mutex::new(None));
    let (core, from, seen) = (fixture.core.clone(), owner.clone(), delegated.clone());
    crate::worktree_cleanup::AFTER_FIRST_PARKED.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let input = serde_json::from_value(json!({
                "plan": plan["id"], "revision": plan["revision"],
                "prompt": "Carry on.", "relationship": "top_level",
            }))
            .unwrap();
            let result = core.state.store.lock().delegate_plan(&from, input);
            *seen.lock() = Some(result.map(|_| ()).map_err(|error| format!("{error:#}")));
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    let result = delegated.lock().clone().context("the hook ran")?;
    let refusal = result.expect_err("refused");
    assert!(refusal.contains("worktree cleanup"), "{refusal}");
    assert_eq!(entry(&report, &path).outcome, Outcome::Removed);
    assert_eq!(crate::worktree_cleanup::bound_ids(&fixture.core, &path)?, {
        let mut ids = vec![first, second];
        ids.sort_unstable();
        ids
    });
    Ok(())
}

#[tokio::test]
async fn a_startup_resumes_work_a_claim_river_pilot_stopped_in_was_for() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let sender = fixture.thread(&fixture.primary).await?;
    let mut threads = Vec::new();
    // Mail, an open queue, a paused queue, nothing.
    for (branch, work) in [
        ("river-pilot/claim-mail", "mail"),
        ("river-pilot/claim-queue", "queue"),
        ("river-pilot/claim-paused", "paused"),
        ("river-pilot/claim-idle", "idle"),
    ] {
        let (path, head) = fixture.worktree(branch)?;
        let id = fixture.thread(&path).await?;
        fixture.merged(&id, branch, &head, Duration::hours(2))?;
        threads.push((id, path, branch, work));
    }
    sweep(&fixture.core, false).await?;
    for (id, path, branch, work) in &threads {
        let mut store = fixture.core.state.store.lock();
        match *work {
            "mail" => {
                store.post_peer(
                    id,
                    &sender,
                    None,
                    crate::delegation::PeerKind::Message,
                    "Go",
                )?;
            }
            "queue" | "paused" => {
                store.enqueue(id, "carry on".into(), Vec::new(), Vec::new())?;
                let mut thread = store.thread(id)?;
                thread.queue_paused = *work == "paused";
                store.save_thread(&thread)?;
            }
            _ => {}
        }
        // River Pilot stopped after the claim wrote its intent, before the thread
        // became Preparing.
        fs_err::write(
            crate::workflow::intent_path(&fixture.core.state, id),
            serde_json::to_string(&json!({
                "requestId": "test",
                "cwd": fixture.primary.to_string_lossy(),
                "destination": path.to_string_lossy(),
                "branch": format!("{branch}-2"),
            }))?,
        )?;
    }
    crate::worktree_cleanup::DELIVERED.with(|delivered| delivered.borrow_mut().clear());

    crate::worktree_cleanup::startup(&fixture.core).await?;

    let (mail, mail_path, mail_branch, _) = &threads[0];
    let thread = crate::action::await_setup(&fixture.core, mail).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(
        git(mail_path, &["branch", "--show-current"])?,
        format!("{mail_branch}-2")
    );
    let delivered =
        crate::worktree_cleanup::DELIVERED.with(|delivered| delivered.borrow_mut().clone());
    assert_eq!(
        delivered,
        vec![threads[1].0.clone()],
        "only the open queue is delivered"
    );
    for (id, path, _, _) in &threads[2..] {
        let thread = fixture.core.state.store.lock().thread(id)?;
        assert!(
            crate::worktree_cleanup::dormant_note(&thread).is_some(),
            "{id} stays dormant"
        );
        assert!(!path.exists());
        assert!(!crate::workflow::intent_path(&fixture.core.state, id).exists());
    }
    Ok(())
}

#[tokio::test]
async fn a_startup_settles_every_thread_on_a_shared_worktree_before_recreating_it() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/shared-crash")?;
    let sender = fixture.thread(&fixture.primary).await?;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let id = fixture.thread(&path).await?;
        park_by_hand(&fixture, &id, &path, "river-pilot/shared-crash-2")?;
        ids.push(id);
    }
    ids.sort_unstable();
    // The first to be recovered has mail, so its recreation starts.
    fixture.core.state.store.lock().post_peer(
        &ids[0],
        &sender,
        None,
        crate::delegation::PeerKind::Message,
        "Go",
    )?;
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;

    crate::worktree_cleanup::startup(&fixture.core).await?;

    let recreated = crate::action::await_setup(&fixture.core, &ids[0]).await?;
    assert!(recreated.setup.is_none(), "{:?}", recreated.setup);
    // The others are dormant, not taken for a broken removal, and come back
    // on the same worktree.
    for id in &ids[1..] {
        let thread = fixture.core.state.store.lock().thread(id)?;
        assert!(
            crate::worktree_cleanup::dormant_note(&thread).is_some(),
            "{id}: {:?}",
            thread.setup
        );
        crate::workflow::retry_failed_setup(&fixture.core, id)?;
        let thread = crate::action::await_setup(&fixture.core, id).await?;
        assert!(thread.setup.is_none(), "{:?}", thread.setup);
        assert_eq!(Path::new(&thread.cwd), path);
    }
    assert_eq!(
        git(&path, &["branch", "--show-current"])?,
        "river-pilot/shared-crash-2"
    );
    Ok(())
}

#[tokio::test]
async fn a_startup_settles_parked_siblings_before_a_claimed_recreation_runs() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/mixed-crash")?;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(fixture.thread(&path).await?);
    }
    // River Pilot stopped part way through settling: the first thread is already
    // claimed for its recreation, the others are still parked.
    for id in &ids {
        park_by_hand(&fixture, id, &path, "river-pilot/mixed-crash-2")?;
    }
    {
        let store = fixture.core.state.store.lock();
        let mut thread = store.thread(&ids[0])?;
        let mut removed = thread.worktree_removed.clone().context("parked")?;
        removed.removing = false;
        thread.setup = Some(crate::model::Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree river-pilot/mixed-crash-2".into(),
            reason: None,
        });
        thread.worktree_removed = Some(removed);
        store.save_thread(&thread)?;
    }
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;

    crate::worktree_cleanup::startup(&fixture.core).await?;

    // The siblings were settled before the claimed recreation ran, so
    // nothing its work does to the folder can be taken for a broken removal.
    let first = crate::action::await_setup(&fixture.core, &ids[0]).await?;
    assert!(first.setup.is_none(), "{:?}", first.setup);
    git(&path, &["switch", "-c", "river-pilot/elsewhere"])?;
    fs_err::write(path.join("new-work.txt"), "work")?;
    for id in &ids[1..] {
        let thread = fixture.core.state.store.lock().thread(id)?;
        let note = crate::worktree_cleanup::dormant_note(&thread).context("dormant")?;
        assert_eq!(note.branch, "river-pilot/mixed-crash-2");
    }
    // Retry refuses the worktree on another branch, and its intent stays for
    // the next Retry.
    crate::workflow::retry_failed_setup(&fixture.core, &ids[1])?;
    assert!(
        crate::action::await_setup(&fixture.core, &ids[1])
            .await
            .is_err()
    );
    assert!(crate::workflow::intent_path(&fixture.core.state, &ids[1]).exists());
    // Back on the fresh branch, Retry takes it.
    git(&path, &["switch", "river-pilot/mixed-crash-2"])?;
    crate::workflow::retry_failed_setup(&fixture.core, &ids[2])?;
    let thread = crate::action::await_setup(&fixture.core, &ids[2]).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    Ok(())
}

#[tokio::test]
async fn a_message_waiting_through_a_restart_gets_the_recreated_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/restart-queued")?;
    let id = fixture.thread(&path).await?;
    park_by_hand(&fixture, &id, &path, "river-pilot/restart-queued-2")?;
    fixture
        .core
        .state
        .store
        .lock()
        .enqueue(&id, "carry on".into(), Vec::new(), Vec::new())?;
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;

    crate::worktree_cleanup::startup(&fixture.core).await?;

    // Never Failed while the message waits: recovery claims the recreation.
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(
        git(&path, &["branch", "--show-current"])?,
        "river-pilot/restart-queued-2"
    );
    assert!(!fixture.core.state.store.lock().thread(&id)?.queue_paused);
    Ok(())
}

#[tokio::test]
async fn a_dormant_thread_in_a_subfolder_the_fresh_worktree_lacks_does_not_keep_it() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, root, nested, branch, again) =
        stray_subfolder(&fixture, "river-pilot/subfolder").await?;
    assert!(
        !path.join("sub").exists(),
        "the fresh worktree lacks the subfolder"
    );

    // Only the root thread came back; its next pull request merges.
    fixture.merged(&root, &branch, &again, Duration::hours(2))?;
    let report = sweep(&fixture.core, false).await?;

    let entry = entry(&report, &path);
    assert_eq!(entry.outcome, Outcome::Removed, "{entry:?}");
    assert!(!path.exists());
    let store = fixture.core.state.store.lock();
    for id in [&root, &nested] {
        let thread = store.thread(id)?;
        let note = crate::worktree_cleanup::dormant_note(&thread).context("dormant")?;
        assert_ne!(note.branch, branch, "{id} recreates on a fresh branch");
    }
    Ok(())
}

/// A worktree on `branch` with a committed subfolder only that branch has,
/// a thread at its root and one in the subfolder; merged, cleaned up, and
/// recreated through the root thread, so the subfolder thread is dormant in
/// a folder the fresh worktree lacks. Returns the path, both threads and
/// the recreated worktree's branch and head.
async fn stray_subfolder(
    fixture: &Fixture,
    branch: &str,
) -> Result<(PathBuf, String, String, String, String)> {
    let (path, _) = fixture.worktree(branch)?;
    fs_err::create_dir(path.join("sub"))?;
    fs_err::write(path.join("sub/notes.txt"), "notes")?;
    git(&path, &["add", "sub/notes.txt"])?;
    git(&path, &["commit", "-m", "sub"])?;
    git(&path, &["push", "origin", branch])?;
    let head = git(&path, &["rev-parse", "HEAD"])?;
    let root = fixture.thread(&path).await?;
    let nested = fixture.thread(&path.join("sub")).await?;
    fixture.merged(&root, branch, &head, Duration::hours(2))?;
    sweep(&fixture.core, false).await?;
    crate::workflow::retry_failed_setup(&fixture.core, &root)?;
    crate::action::await_setup(&fixture.core, &root).await?;
    let current = git(&path, &["branch", "--show-current"])?;
    let again = git(&path, &["rev-parse", "HEAD"])?;
    Ok((path, root, nested, current, again))
}

#[tokio::test]
async fn a_cancelled_second_cleanup_leaves_a_stray_subfolder_thread_retryable() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, root, nested, current, again) =
        stray_subfolder(&fixture, "river-pilot/stray-cancel").await?;
    fixture.merged(&root, &current, &again, Duration::hours(2))?;
    let at = path.clone();
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            fs_err::write(at.join("draft.txt"), "keep me").unwrap();
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(entry(&report, &path).outcome, Outcome::Kept);
    let thread = fixture.core.state.store.lock().thread(&nested)?;
    let note = crate::worktree_cleanup::dormant_note(&thread).context("still dormant")?;
    assert_eq!(note.branch, current, "it points at the worktree as it is");
    crate::workflow::retry_failed_setup(&fixture.core, &nested)?;
    let thread = crate::action::await_setup(&fixture.core, &nested).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(
        Path::new(&thread.cwd),
        path,
        "Retry takes the worktree as it is"
    );
    let thread = fixture.core.state.store.lock().thread(&root)?;
    assert!(thread.setup.is_none() && thread.worktree_removed.is_none());
    Ok(())
}

#[tokio::test]
async fn a_startup_takes_a_recreated_worktree_with_new_work_for_a_finished_removal() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/recreated-dirty")?;
    let sibling = fixture.thread(&path).await?;
    let nested = fixture.thread(&path).await?;
    park_by_hand(&fixture, &sibling, &path, "river-pilot/recreated-dirty-2")?;
    park_by_hand(&fixture, &nested, &path, "river-pilot/recreated-dirty-2")?;
    {
        // The nested thread worked in a subfolder the fresh worktree lacks.
        let store = fixture.core.state.store.lock();
        let mut thread = store.thread(&nested)?;
        thread.cwd = path.join("sub").to_string_lossy().into_owned();
        store.save_thread(&thread)?;
    }
    // Another thread already recreated it, and its work changed it.
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;
    git(
        &fixture.primary,
        &[
            "worktree",
            "add",
            "-b",
            "river-pilot/recreated-dirty-2",
            "--",
            path.to_str().context("path")?,
            "main",
        ],
    )?;
    fs_err::write(path.join("new-work.txt"), "work")?;

    crate::worktree_cleanup::startup(&fixture.core).await?;

    let thread = fixture.core.state.store.lock().thread(&sibling)?;
    assert!(
        thread.setup.is_none(),
        "back on the worktree: {:?}",
        thread.setup
    );
    assert!(thread.worktree_removed.is_none());
    let thread = fixture.core.state.store.lock().thread(&nested)?;
    let note = crate::worktree_cleanup::dormant_note(&thread).context("dormant")?;
    assert_eq!(note.branch, "river-pilot/recreated-dirty-2");
    crate::workflow::retry_failed_setup(&fixture.core, &nested)?;
    let thread = crate::action::await_setup(&fixture.core, &nested).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    assert!(path.join("new-work.txt").exists());
    Ok(())
}

#[tokio::test]
async fn a_startup_gives_a_thread_back_its_earlier_note_when_the_removal_never_happened()
-> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, root, nested, current, _) =
        stray_subfolder(&fixture, "river-pilot/stray-crash").await?;
    // River Pilot stopped with both parked on the second removal, before Git
    // deleted anything.
    for id in [&root, &nested] {
        let previous = {
            let thread = fixture.core.state.store.lock().thread(id)?;
            crate::worktree_cleanup::dormant_note(&thread)
        };
        park_by_hand(&fixture, id, &path, "river-pilot/stray-crash-3")?;
        let store = fixture.core.state.store.lock();
        let mut thread = store.thread(id)?;
        if let Some(note) = thread.worktree_removed.as_mut() {
            note.previous = previous.map(Box::new);
        }
        store.save_thread(&thread)?;
    }

    crate::worktree_cleanup::startup(&fixture.core).await?;

    let thread = fixture.core.state.store.lock().thread(&root)?;
    assert!(thread.setup.is_none() && thread.worktree_removed.is_none());
    let thread = fixture.core.state.store.lock().thread(&nested)?;
    let note = crate::worktree_cleanup::dormant_note(&thread).context("dormant again")?;
    assert_eq!(note.branch, current);
    crate::workflow::retry_failed_setup(&fixture.core, &nested)?;
    let thread = crate::action::await_setup(&fixture.core, &nested).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    Ok(())
}

#[tokio::test]
async fn a_recreation_that_stopped_part_way_through_its_checkout_is_not_taken_as_whole()
-> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/interrupted")?;
    let sibling = fixture.thread(&path).await?;
    let creator = fixture.thread(&path).await?;
    park_by_hand(&fixture, &sibling, &path, "river-pilot/interrupted-2")?;
    park_by_hand(&fixture, &creator, &path, "river-pilot/interrupted-2")?;
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;
    // River Pilot stopped while Git checked out the recreation: the branch and the
    // worktree's records are there, its index is not, and its lock is left.
    git(
        &fixture.primary,
        &[
            "worktree",
            "add",
            "-b",
            "river-pilot/interrupted-2",
            "--",
            path.to_str().context("path")?,
            "main",
        ],
    )?;
    let index = path.join(git(&path, &["rev-parse", "--git-path", "index"])?);
    fs_err::remove_file(&index)?;
    fs_err::write(index.with_extension("lock"), "")?;
    assert!(
        !crate::workflow::checked_out(
            &Machine,
            &crate::credentials::Operation::new(),
            path.to_str().context("path")?
        )
        .await
    );

    crate::worktree_cleanup::startup(&fixture.core).await?;

    for id in [&sibling, &creator] {
        let thread = fixture.core.state.store.lock().thread(id)?;
        let setup = thread.setup.context("not taken as ready")?;
        assert_eq!(setup.state, SetupState::Failed, "{id}");
    }
    assert!(
        path.join("work.txt").exists() || path.exists(),
        "nothing is deleted"
    );
    // Adopting it as a setup refuses too.
    let refused = crate::workflow::setup_worktree(
        &Machine,
        &json!({
            "cwd": fixture.primary.to_string_lossy(),
            "destination": path.to_string_lossy(),
            "branch": "river-pilot/interrupted-2",
        }),
        std::time::Duration::from_secs(60),
    )
    .await;
    let Err(error) = refused else {
        anyhow::bail!("adopting a half-checked-out worktree succeeded");
    };
    let refusal = format!("{error:#}");
    assert!(refusal.contains("did not finish"), "{refusal}");
    Ok(())
}

#[tokio::test]
async fn work_a_cancelled_removal_gives_back_starts_only_once_its_fence_is_down() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let sender = fixture.thread(&fixture.primary).await?;
    let (path, root, nested, current, again) =
        stray_subfolder(&fixture, "river-pilot/stray-mail").await?;
    fixture.merged(&root, &current, &again, Duration::hours(2))?;
    let (core, at, to, from) = (
        fixture.core.clone(),
        path.clone(),
        nested.clone(),
        sender.clone(),
    );
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            core.state
                .store
                .lock()
                .post_peer(&to, &from, None, crate::delegation::PeerKind::Message, "Go")
                .unwrap();
            fs_err::write(at.join("draft.txt"), "keep me").unwrap();
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(entry(&report, &path).outcome, Outcome::Kept);
    // Its mail takes the worktree as it is, never stuck preparing.
    let thread = crate::action::await_setup(&fixture.core, &nested).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_right_after_a_cancelled_removal_gives_a_thread_back_finishes() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, root, nested, current, again) =
        stray_subfolder(&fixture, "river-pilot/stray-retry").await?;
    fixture.merged(&root, &current, &again, Duration::hours(2))?;
    let at = path.clone();
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            fs_err::write(at.join("draft.txt"), "keep me").unwrap();
        }));
    });
    // Recreate now, as soon as the thread is dormant again, and its setup
    // given time to bind while cleanup is still finishing.
    let (core, id) = (fixture.core.clone(), nested.clone());
    crate::worktree_cleanup::AFTER_GIVEN_BACK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            crate::workflow::retry_failed_setup(&core, &id).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(entry(&report, &path).outcome, Outcome::Kept);
    let thread = crate::action::await_setup(&fixture.core, &nested).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    Ok(())
}

#[tokio::test]
async fn a_setup_whose_binding_is_refused_fails_instead_of_staying_preparing() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/refused")?;
    let id = fixture.thread(&fixture.primary).await?;
    let intent = crate::workflow::intent_path(&fixture.core.state, &id);
    let expected = fixture.core.state.store.lock().set_setup(
        &id,
        Some(crate::model::Setup {
            state: SetupState::Preparing,
            detail: "Preparing".into(),
            reason: None,
        }),
    )?;
    fs_err::write(&intent, "{}")?;
    let workspace = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        path.to_str().context("path")?,
    )
    .await?;
    let fence = crate::worktree_cleanup::Fence::raise(path.to_str().context("path")?);

    let settled = crate::workflow::finish_setup(
        &mut fixture.core.state.store.lock(),
        &intent,
        &expected,
        None,
        Ok(workspace),
    )?;

    drop(fence);
    let thread = settled.context("settled")?;
    let setup = thread.setup.context("failed")?;
    assert_eq!(setup.state, SetupState::Failed);
    assert!(
        setup.detail.contains("worktree cleanup"),
        "{}",
        setup.detail
    );
    assert!(intent.exists(), "kept for Retry");
    assert_eq!(Path::new(&thread.cwd), fixture.primary);
    Ok(())
}

#[tokio::test]
async fn a_message_waiting_on_a_cancelled_removal_gets_the_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, root, nested, current, again) =
        stray_subfolder(&fixture, "river-pilot/stray-queued").await?;
    fixture.merged(&root, &current, &again, Duration::hours(2))?;
    let (core, at, id) = (fixture.core.clone(), path.clone(), nested.clone());
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            // A message comes in while it is parked, and its delivery waits
            // for the workspace; then a new file keeps the worktree.
            core.state
                .store
                .lock()
                .enqueue(&id, "carry on".into(), Vec::new(), Vec::new())
                .unwrap();
            fs_err::write(at.join("draft.txt"), "keep me").unwrap();
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(entry(&report, &path).outcome, Outcome::Kept);
    // Never Failed while the delivery waits: it gets the worktree.
    let thread = crate::action::await_setup(&fixture.core, &nested).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    assert!(!thread.queue_paused);
    assert_eq!(
        fixture.core.state.store.lock().queued(Some(&nested))?.len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_thread_dismissed_onto_a_missing_subfolder_does_not_keep_the_worktree() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, root, nested, current, again) =
        stray_subfolder(&fixture, "river-pilot/dismissed").await?;
    // Dismiss: the thread stays on its folder, which the worktree lacks.
    crate::workflow::execute(&fixture.core, &nested, "dismiss_setup", json!({}), false).await?;
    let thread = fixture.core.state.store.lock().thread(&nested)?;
    assert!(thread.setup.is_none() && !Path::new(&thread.cwd).exists());
    fixture.merged(&root, &current, &again, Duration::hours(2))?;

    let report = sweep(&fixture.core, false).await?;

    let entry = entry(&report, &path);
    assert_eq!(entry.outcome, Outcome::Removed, "{entry:?}");
    let thread = fixture.core.state.store.lock().thread(&nested)?;
    assert!(crate::worktree_cleanup::dormant_note(&thread).is_some());
    Ok(())
}

#[tokio::test]
async fn a_cancelled_removal_that_cannot_write_an_intent_still_gives_the_thread_back() -> Result<()>
{
    let fixture = Fixture::new(ON)?;
    let (path, root, nested, current, again) =
        stray_subfolder(&fixture, "river-pilot/stray-nospace").await?;
    fixture.merged(&root, &current, &again, Duration::hours(2))?;
    let (core, at, id) = (fixture.core.clone(), path.clone(), nested.clone());
    crate::worktree_cleanup::BEFORE_LAST_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            // Writing the earlier note's intent will fail.
            let intent = crate::workflow::intent_path(&core.state, &id);
            fs_err::remove_file(&intent).unwrap();
            fs_err::create_dir(&intent).unwrap();
            fs_err::write(at.join("draft.txt"), "keep me").unwrap();
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(entry(&report, &path).outcome, Outcome::Kept);
    let thread = fixture.core.state.store.lock().thread(&nested)?;
    let note = crate::worktree_cleanup::dormant_note(&thread).context("given back, dormant")?;
    assert_eq!(note.branch, current);
    assert!(
        thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.detail.contains("last attempt failed")),
        "{:?}",
        thread.setup
    );
    // Storage recovers; Retry takes the worktree.
    fs_err::remove_dir(crate::workflow::intent_path(&fixture.core.state, &nested))?;
    crate::workflow::retry_failed_setup(&fixture.core, &nested)?;
    let thread = crate::action::await_setup(&fixture.core, &nested).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    Ok(())
}

#[tokio::test]
async fn a_finished_recreation_in_the_middle_of_a_commit_counts_as_recreated() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/busy-index")?;
    let sibling = fixture.thread(&path).await?;
    park_by_hand(&fixture, &sibling, &path, "river-pilot/busy-index-2")?;
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;
    git(
        &fixture.primary,
        &[
            "worktree",
            "add",
            "-b",
            "river-pilot/busy-index-2",
            "--",
            path.to_str().context("path")?,
            "main",
        ],
    )?;
    // Another thread's work is mid-commit: edits, and Git's index lock.
    fs_err::write(path.join("new-work.txt"), "work")?;
    let index = path.join(git(&path, &["rev-parse", "--git-path", "index"])?);
    fs_err::write(index.with_extension("lock"), "")?;
    assert!(
        crate::workflow::checked_out(
            &Machine,
            &crate::credentials::Operation::new(),
            path.to_str().context("path")?
        )
        .await
    );

    crate::worktree_cleanup::startup(&fixture.core).await?;

    let thread = fixture.core.state.store.lock().thread(&sibling)?;
    assert!(
        thread.setup.is_none(),
        "back on the worktree: {:?}",
        thread.setup
    );
    assert!(thread.worktree_removed.is_none());
    // A setup adopts it too.
    let adopted = crate::workflow::setup_worktree(
        &Machine,
        &json!({
            "cwd": fixture.primary.to_string_lossy(),
            "destination": path.to_string_lossy(),
            "branch": "river-pilot/busy-index-2",
        }),
        std::time::Duration::from_secs(60),
    )
    .await;
    assert!(adopted.is_ok());
    fs_err::remove_file(index.with_extension("lock"))?;
    Ok(())
}

#[tokio::test]
async fn work_during_startup_recovery_waits_for_it_before_recreating() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let sender = fixture.thread(&fixture.primary).await?;
    let (path, _) = fixture.worktree("river-pilot/startup-race")?;
    let settled = fixture.thread(&path).await?;
    let parked = fixture.thread(&path).await?;
    // River Pilot stopped part way through settling: one thread already dormant,
    // its sibling still parked on the removed worktree.
    park_by_hand(&fixture, &settled, &path, "river-pilot/startup-race-2")?;
    park_by_hand(&fixture, &parked, &path, "river-pilot/startup-race-2")?;
    {
        let store = fixture.core.state.store.lock();
        let mut thread = store.thread(&settled)?;
        let mut removed = thread.worktree_removed.clone().context("parked")?;
        removed.removing = false;
        thread.setup = Some(crate::model::Setup {
            state: SetupState::Failed,
            detail: "Worktree removed".into(),
            reason: None,
        });
        thread.worktree_removed = Some(removed);
        store.save_thread(&thread)?;
    }
    fs_err::remove_file(crate::workflow::intent_path(&fixture.core.state, &settled))?;
    git(
        &fixture.primary,
        &["worktree", "remove", "--", path.to_str().context("path")?],
    )?;
    crate::worktree_cleanup::hold(&fixture.core)?;
    // A peer event comes in while recovery runs: its recreation is claimed
    // but held, and no thread binds into the folder.
    let (core, to, from, at) = (
        fixture.core.clone(),
        settled.clone(),
        sender.clone(),
        path.clone(),
    );
    crate::worktree_cleanup::BEFORE_RECOVERY_LOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            core.state
                .store
                .lock()
                .post_peer(&to, &from, None, crate::delegation::PeerKind::Message, "Go")
                .unwrap();
            crate::workflow::retry_failed_setup(&core, &to).unwrap();
            let thread = core.state.store.lock().thread(&to).unwrap();
            assert_eq!(
                thread.setup.map(|setup| setup.state),
                Some(SetupState::Preparing)
            );
            assert_eq!(
                crate::worktree_cleanup::held(at.to_str().unwrap()),
                Some(vec![to.clone()])
            );
            assert!(crate::worktree_cleanup::admit(at.to_str().unwrap()).is_err());
        }));
    });

    crate::worktree_cleanup::startup(&fixture.core).await?;

    assert_eq!(
        crate::worktree_cleanup::held(path.to_str().context("path")?),
        None
    );
    let thread = crate::action::await_setup(&fixture.core, &settled).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    // The parked sibling was settled against the folder as River Pilot left it.
    let thread = fixture.core.state.store.lock().thread(&parked)?;
    let note = crate::worktree_cleanup::dormant_note(&thread).context("dormant")?;
    assert_eq!(note.branch, "river-pilot/startup-race-2");
    crate::workflow::retry_failed_setup(&fixture.core, &parked)?;
    let thread = crate::action::await_setup(&fixture.core, &parked).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(Path::new(&thread.cwd), path);
    Ok(())
}

#[tokio::test]
async fn work_during_a_removal_waits_until_every_thread_is_settled() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let sender = fixture.thread(&fixture.primary).await?;
    let (path, head) = fixture.worktree("river-pilot/settling")?;
    let first = fixture.thread(&path).await?;
    let second = fixture.thread(&path).await?;
    fixture.merged(&first, "river-pilot/settling", &head, Duration::hours(2))?;
    // A peer event comes in for the first thread settled while its sibling
    // is still parked: its recreation is claimed but held.
    let (core, from, at) = (fixture.core.clone(), sender.clone(), path.clone());
    let seen = Arc::new(parking_lot::Mutex::new(None));
    let saw = seen.clone();
    crate::worktree_cleanup::AFTER_FIRST_SETTLED.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |id: &str| {
            core.state
                .store
                .lock()
                .post_peer(id, &from, None, crate::delegation::PeerKind::Message, "Go")
                .unwrap();
            crate::workflow::retry_failed_setup(&core, id).unwrap();
            let state = core.state.store.lock().thread(id).unwrap().setup;
            *saw.lock() = Some((
                id.to_owned(),
                state.map(|setup| setup.state),
                crate::worktree_cleanup::held(at.to_str().unwrap()),
            ));
        }));
    });

    let report = sweep(&fixture.core, false).await?;

    assert_eq!(entry(&report, &path).outcome, Outcome::Removed);
    let (id, state, held) = seen.lock().clone().context("the hook ran")?;
    assert_eq!(state, Some(SetupState::Preparing));
    assert_eq!(held, Some(vec![id.clone()]));
    assert_eq!(
        crate::worktree_cleanup::held(path.to_str().context("path")?),
        None
    );
    let thread = crate::action::await_setup(&fixture.core, &id).await?;
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    let other = if id == first { &second } else { &first };
    let thread = fixture.core.state.store.lock().thread(other)?;
    assert!(crate::worktree_cleanup::dormant_note(&thread).is_some());
    Ok(())
}

#[tokio::test]
async fn a_startup_gives_back_a_changed_folder_whose_removal_never_began_deleting() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (path, _) = fixture.worktree("river-pilot/never-deleted")?;
    let mut ids = Vec::new();
    for _ in 0..2 {
        let id = fixture.thread(&path).await?;
        park_by_hand(&fixture, &id, &path, "river-pilot/never-deleted-2")?;
        ids.push(id);
    }
    // River Pilot stopped before Git deleted anything, after a thread given back
    // had already changed the folder.
    {
        let store = fixture.core.state.store.lock();
        for id in &ids {
            let mut thread = store.thread(id)?;
            if let Some(note) = thread.worktree_removed.as_mut() {
                note.deleting = false;
            }
            store.save_thread(&thread)?;
        }
    }
    fs_err::write(path.join("work.txt"), "edited")?;
    fs_err::write(path.join("new-work.txt"), "work")?;

    crate::worktree_cleanup::startup(&fixture.core).await?;

    for id in &ids {
        let thread = fixture.core.state.store.lock().thread(id)?;
        assert!(thread.setup.is_none(), "{id}: {:?}", thread.setup);
        assert!(thread.worktree_removed.is_none());
    }
    assert!(path.join("new-work.txt").exists());
    Ok(())
}

#[tokio::test]
async fn worktrees_cleaned_up_together_get_different_fresh_branches() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let mut paths = Vec::new();
    for branch in ["river-pilot/topic", "river-pilot/topic-2"] {
        let (path, head) = fixture.worktree(branch)?;
        let id = fixture.thread(&path).await?;
        fixture.merged(&id, branch, &head, Duration::hours(2))?;
        paths.push((path, id));
    }

    sweep(&fixture.core, false).await?;

    let mut fresh = Vec::new();
    for (path, id) in &paths {
        let thread = fixture.core.state.store.lock().thread(id)?;
        let note = crate::worktree_cleanup::dormant_note(&thread).context("dormant")?;
        fresh.push(note.branch.clone());
        crate::workflow::retry_failed_setup(&fixture.core, id)?;
        let thread = crate::action::await_setup(&fixture.core, id).await?;
        assert!(thread.setup.is_none(), "{:?}", thread.setup);
        assert_eq!(git(path, &["branch", "--show-current"])?, note.branch);
    }
    assert_ne!(fresh[0], fresh[1]);
    Ok(())
}

#[tokio::test]
async fn a_failed_recreation_keeps_its_branch_from_a_later_cleanup() -> Result<()> {
    let fixture = Fixture::new(ON)?;
    let (first_path, first_head) = fixture.worktree("river-pilot/topic")?;
    let first = fixture.thread(&first_path).await?;
    let (second_path, second_head) = fixture.worktree("river-pilot/topic-2")?;
    let second = fixture.thread(&second_path).await?;
    fixture.merged(&first, "river-pilot/topic", &first_head, Duration::hours(2))?;
    // Cleaned up while the second is not yet merged: promised topic-3.
    sweep(&fixture.core, false).await?;
    let note = {
        let thread = fixture.core.state.store.lock().thread(&first)?;
        crate::worktree_cleanup::dormant_note(&thread).context("dormant")?
    };
    assert_eq!(note.branch, "river-pilot/topic-3");
    // Its recreation fails, which clears the note and keeps the intent.
    fs_err::create_dir(&first_path)?;
    crate::workflow::retry_failed_setup(&fixture.core, &first)?;
    assert!(
        crate::action::await_setup(&fixture.core, &first)
            .await
            .is_err()
    );
    let thread = fixture.core.state.store.lock().thread(&first)?;
    assert!(thread.worktree_removed.is_none());
    // The second is cleaned up now, and must not be promised topic-3.
    fixture.merged(
        &second,
        "river-pilot/topic-2",
        &second_head,
        Duration::hours(2),
    )?;
    sweep(&fixture.core, false).await?;
    let thread = fixture.core.state.store.lock().thread(&second)?;
    let other = crate::worktree_cleanup::dormant_note(&thread).context("dormant")?;
    assert_ne!(other.branch, "river-pilot/topic-3");
    // Both come back, each on its own branch.
    fs_err::remove_dir(&first_path)?;
    crate::workflow::retry_failed_setup(&fixture.core, &first)?;
    crate::action::await_setup(&fixture.core, &first).await?;
    assert_eq!(
        git(&first_path, &["branch", "--show-current"])?,
        "river-pilot/topic-3"
    );
    crate::workflow::retry_failed_setup(&fixture.core, &second)?;
    crate::action::await_setup(&fixture.core, &second).await?;
    assert_eq!(
        git(&second_path, &["branch", "--show-current"])?,
        other.branch
    );
    Ok(())
}

#[tokio::test]
async fn an_unreadable_setup_intent_keeps_a_worktree_rather_than_reuse_its_branch() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(ON)?;
    let other = fixture.thread(&fixture.primary).await?;
    let intent = crate::workflow::intent_path(&fixture.core.state, &other);
    fs_err::write(
        &intent,
        serde_json::to_string(
            &json!({"cwd": "/elsewhere", "destination": "/elsewhere/x", "branch": "river-pilot/held-3"}),
        )?,
    )?;
    fs_err::set_permissions(&intent, std::fs::Permissions::from_mode(0o000))?;
    let (path, head) = fixture.worktree("river-pilot/held")?;
    let id = fixture.thread(&path).await?;
    fixture.merged(&id, "river-pilot/held", &head, Duration::hours(2))?;

    let report = sweep(&fixture.core, false).await;

    fs_err::set_permissions(&intent, std::fs::Permissions::from_mode(0o600))?;
    let report = report?;
    assert_eq!(entry(&report, &path).outcome, Outcome::Failed);
    assert!(path.exists(), "the worktree stays");
    let thread = fixture.core.state.store.lock().thread(&id)?;
    assert!(thread.setup.is_none() && thread.worktree_removed.is_none());
    Ok(())
}

/// A file named the same as a credential's variable holds
/// (`GOOGLE_APPLICATION_CREDENTIALS`, which names a file) is listed as git
/// printed it, so a hidden edit to it still keeps the worktree: River Pilot takes
/// credentials out of git's words, never out of what git prints for it to
/// read. The variable is set for this test alone, in a process of its own.
#[test]
fn a_hidden_edit_to_a_file_named_like_a_credential_keeps_the_worktree() -> Result<()> {
    const CASE: &str = "worktree_cleanup_tests::a_hidden_edit_to_a_file_named_like_a_credential_keeps_the_worktree";
    const NAMED: &str = "RIVER_PILOT_TEST_CREDENTIAL_NAMED_FILE";
    if std::env::var(NAMED).as_deref() != Ok(CASE) {
        let mut command = Command::new(std::env::current_exe()?);
        river_pilot_harness::fixture::without_profile(&mut command);
        let output = command
            .args([CASE, "--exact", "--nocapture"])
            .env(NAMED, CASE)
            .env("GOOGLE_APPLICATION_CREDENTIALS", "work.txt")
            .output()?;
        let said = String::from_utf8_lossy(&output.stdout);
        anyhow::ensure!(
            output.status.success() && said.contains("1 passed"),
            "{CASE} ran and passed in its own process: {said}\n{}",
            String::from_utf8_lossy(&output.stderr),
        );
        return Ok(());
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let fixture = Fixture::new(ON)?;
            let branch = "river-pilot/hidden-credential-named";
            let (path, head) = fixture.worktree(branch)?;
            git(&path, &["update-index", "--skip-worktree", "work.txt"])?;
            fs_err::write(path.join("work.txt"), "an edit git status does not show")?;
            let id = fixture.thread(&path).await?;
            fixture.merged(&id, branch, &head, Duration::hours(2))?;

            let report = sweep(&fixture.core, false).await?;

            assert_eq!(report.removed, 0, "{report:#?}");
            let entry = entry(&report, &path);
            assert!(
                entry.reason.contains("assume-unchanged or skip-worktree"),
                "{entry:?}"
            );
            assert_eq!(
                fs_err::read_to_string(path.join("work.txt"))?,
                "an edit git status does not show"
            );
            Ok(())
        })
}
