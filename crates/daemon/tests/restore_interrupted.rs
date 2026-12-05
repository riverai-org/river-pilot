#![cfg(unix)]
//! A `restore --replace` interrupted while its git runs leaves the store it
//! would have replaced as it was: the git gets the interrupt and cleans up,
//! and the command ends by it, never handed the git's failure to go on past
//! and swap the restored store in.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use river_pilot_core::{model::Workspace, store::Store};
use river_pilot_daemon::Dirs;

mod common;

/// The test's own bound on what it waits for, never a limit of the code.
const WAIT: Duration = Duration::from_secs(20);

/// Runs the real git in `cwd`, as the test sets up its source.
fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Waits, up to the test's bound, for `path` to exist.
fn appears(path: &Path) -> bool {
    let deadline = Instant::now() + WAIT;
    while !path.exists() {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn an_interrupted_restore_leaves_the_store_it_would_replace() -> Result<()> {
    let tempdir = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = fs_err::canonicalize(tempdir.path())?;
    let config_dir = home.join("config");
    fs_err::create_dir_all(&config_dir)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the restore must not touch the user's directories.
    unsafe {
        common::seal(&home);
        std::env::set_var("HOME", &home);
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.join("data"));
        std::env::set_var("XDG_STATE_HOME", home.join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", home.join("run"));
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, &home);

    // The source: a thread in a linked worktree on `feature`, on another
    // home, snapshotted.
    let source = home.join("source");
    let checkout = source.join("code").join("repo");
    fs_err::create_dir_all(&checkout)?;
    git(&checkout, &["init", "-q", "-b", "main"])?;
    fs_err::write(checkout.join("README"), "hi")?;
    git(&checkout, &["add", "."])?;
    git(&checkout, &["commit", "-q", "-m", "init"])?;
    let worktree = source.join("code").join("repo-feature");
    git(
        &checkout,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            &worktree.to_string_lossy(),
        ],
    )?;
    let source_root = source.join("data");
    let source_config = source.join("config.toml");
    fs_err::write(&source_config, "keepAwake = false\n")?;
    let restored_id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = Store::open(&source_root)?;
        store.create(
            &restored_id,
            "Restored",
            Workspace {
                cwd: worktree.to_string_lossy().into_owned(),
                repository: Some(checkout.join(".git").to_string_lossy().into_owned()),
                branch: Some("feature".into()),
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
    }
    let archive = home.join("snap.tar.zst");
    river_pilot_core::snapshot::write_from_root(
        &source_root,
        &source_config,
        "0.0.0-test",
        &source.to_string_lossy(),
        "",
        &archive,
        &mut |_| {},
    )?;

    // The store a `--replace` would move aside, with its move markers.
    let original_id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = Store::open(&dirs.root)?;
        store.create(
            &original_id,
            "Original",
            Workspace {
                cwd: home.to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
    }
    let markers = [
        (
            dirs.root.join(river_pilot_core::migrate::MOVED_TO),
            "to before",
        ),
        (
            dirs.root.join(river_pilot_core::migrate::MOVED_ID),
            "id before",
        ),
    ];
    for (path, text) in &markers {
        fs_err::write(path, text)?;
    }
    // Here, the worktree's main checkout, where the restore runs its git.
    fs_err::create_dir_all(home.join("code").join("repo").join(".git"))?;

    // A git that hangs on the worktree's fetch, as one over a slow link
    // would, holding a lock file as a git holds `index.lock`, and cleans up
    // on Ctrl-C; every other git (the credential readings) is the real one.
    let real_git = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()?
            .stdout,
    )?
    .trim()
    .to_owned();
    let bin = home.join("git-bin");
    fs_err::create_dir_all(&bin)?;
    river_pilot_harness::fixture::executable(
        &bin.join("git"),
        "#!/bin/sh\nfor arg in \"$@\"; do case $arg in fetch|worktree) hang=1 ;; esac; done\n[ -n \"$hang\" ] || exec \"$REAL_GIT\" \"$@\"\n: > \"$GIT_LOCK\"\nsleep 60 </dev/null >/dev/null 2>&1 &\ntrap 'kill $! 2>/dev/null; rm -f \"$GIT_LOCK\"; exit 130' INT\necho \"$*\" > \"$GIT_WAITING\"\nwait $!\n",
    )?;
    let (lock, waiting) = (home.join("index.lock"), home.join("git-waiting"));
    let path = std::env::var("PATH").unwrap_or_default();
    let log = std::fs::File::create(home.join("restore.log"))?;
    let mut restore = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .arg("restore")
        .arg(&archive)
        .arg("--replace")
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("REAL_GIT", &real_git)
        .env("GIT_LOCK", &lock)
        .env("GIT_WAITING", &waiting)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let git_ran = appears(&waiting);
    // `restore` is this test's own child, unreaped until the `try_wait`
    // below sees it end.
    rustix::process::kill_process(
        rustix::process::Pid::from_child(&restore),
        rustix::process::Signal::INT,
    )?;
    let deadline = Instant::now() + WAIT;
    let status = loop {
        if let Some(status) = restore.try_wait()? {
            break Some(status);
        }
        if Instant::now() > deadline {
            // Unreaped: `try_wait` has not seen it end.
            restore.kill()?;
            restore.wait()?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let said = fs_err::read_to_string(home.join("restore.log")).unwrap_or_default();

    ensure!(git_ran, "the restore never ran its git: {said}");
    let waited_on = fs_err::read_to_string(&waiting)?;
    ensure!(
        waited_on.contains("fetch"),
        "the git interrupted was not the worktree's fetch: {waited_on}"
    );
    let status =
        status.ok_or_else(|| anyhow::anyhow!("the interrupted restore never ended: {said}"))?;
    ensure!(
        status.signal() == Some(rustix::process::Signal::INT.as_raw()),
        "the restore ended by {status:?}, not the interrupt: {said}"
    );
    ensure!(!lock.exists(), "the git got no interrupt to clean up on");
    let store = Store::open(&dirs.root)?;
    ensure!(
        store.thread(&original_id).is_ok(),
        "the original store was replaced: {said}"
    );
    ensure!(
        store.thread(&restored_id).is_err(),
        "the restored store was swapped in: {said}"
    );
    drop(store);
    for (path, text) in &markers {
        ensure!(
            fs_err::read_to_string(path)? == *text,
            "{} was changed: {said}",
            path.display()
        );
    }
    let entries: Vec<String> = fs_err::read_dir(&dirs.root)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    ensure!(
        !entries.iter().any(|name| name.starts_with("replaced-")
            || (name.starts_with("worktree-") && name.ends_with(".json"))),
        "the restore moved the store aside or wrote its intents: {entries:?}"
    );
    Ok(())
}
