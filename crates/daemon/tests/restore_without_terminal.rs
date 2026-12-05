#![cfg(unix)]
//! A `restore --replace` typed in a terminal whose git asks the terminal (an
//! ssh passphrase, a host key, a user name) goes on without it: the git runs
//! in a session of its own, with no controlling terminal, so it fails at
//! once with its own error, as under launchd or systemd, and the restore
//! parks that worktree's thread. In a process group of its own in the
//! terminal's session it would be stopped (SIGTTIN) and the restore would
//! wait on it for ever, holding the store.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use river_pilot_core::{
    model::{SetupState, Workspace},
    store::Store,
};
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

#[test]
fn a_restore_whose_git_asks_the_terminal_goes_on_without_it() -> Result<()> {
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

    // A git that asks the terminal on the worktree's fetch, as ssh asks for
    // a passphrase or a host key, and says whether it could; every other
    // git (the credential readings) is the real one.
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
        "#!/bin/sh\nfor arg in \"$@\"; do case $arg in fetch|worktree) ask=1 ;; esac; done\n[ -n \"$ask\" ] || exec \"$REAL_GIT\" \"$@\"\nif read answer < /dev/tty; then echo \"read $answer\" > \"$GIT_ASKED\"; else echo 'no terminal' > \"$GIT_ASKED\"; fi\necho 'fatal: could not read Username: No such device or address' >&2\nexit 128\n",
    )?;
    let asked = home.join("git-asked");
    let path = std::env::var("PATH").unwrap_or_default();
    let log = std::fs::File::create(home.join("restore.log"))?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
    command
        .arg("restore")
        .arg(&archive)
        .arg("--replace")
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("REAL_GIT", &real_git)
        .env("GIT_ASKED", &asked)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // Typed in a terminal: the leader of a session whose controlling
    // terminal is a pty this test holds until the restore ends.
    let terminal = river_pilot_process::in_terminal(&mut command)?;
    let mut restore = command.spawn()?;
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
    drop(terminal);
    let said = fs_err::read_to_string(home.join("restore.log")).unwrap_or_default();

    let status = status.ok_or_else(|| {
        anyhow::anyhow!("the restore never ended: its git waited on the terminal: {said}")
    })?;
    ensure!(status.success(), "the restore failed ({status:?}): {said}");
    let answer = fs_err::read_to_string(&asked).unwrap_or_default();
    ensure!(
        answer.trim() == "no terminal",
        "the git found a terminal ({answer:?}): {said}"
    );
    let store = Store::open(&dirs.root)?;
    let thread = store.thread(&restored_id)?;
    ensure!(
        thread
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == SetupState::Failed),
        "the thread whose worktree the git could not fetch was not parked: {:?}: {said}",
        thread.setup
    );
    Ok(())
}
