#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use rusqlite::OpenFlags;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::credentials::Operation;

pub const MOVED_TO: &str = "moved-to";

/// Written to `<data root>/moved-to` once a move restored this store on
/// another host. A desktop with the marker refuses to start; a daemon with
/// it idles. `river-pilot move back` clears it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MovedTo {
    pub host: String,
    pub at: String,
    pub snapshot: String,
    /// Names the move; the snapshot carries it and the restored store
    /// keeps it in `moved-id`, so a move back can tell this move's store
    /// from one the host already had.
    #[serde(default)]
    pub id: String,
}

pub const MOVED_ID: &str = "moved-id";

/// The id of the move that restored the store at `root`, if any.
pub fn moved_id(root: &Path) -> Result<Option<String>> {
    match fs_err::read_to_string(root.join(MOVED_ID)) {
        Ok(text) => Ok(Some(text.trim().to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {MOVED_ID}")),
    }
}

pub fn mark_moved_id(root: &Path, id: &str) -> Result<()> {
    crate::records::atomic_write(&root.join(MOVED_ID), id)
}

pub fn moved_to(root: &Path) -> Result<Option<MovedTo>> {
    match fs_err::read_to_string(root.join(MOVED_TO)) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).with_context(|| format!("decoding {MOVED_TO}"))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {MOVED_TO}")),
    }
}

pub fn mark_moved(root: &Path, moved: &MovedTo) -> Result<()> {
    crate::records::atomic_write(&root.join(MOVED_TO), &serde_json::to_string_pretty(moved)?)
}

pub fn clear_moved(root: &Path) -> Result<()> {
    match fs_err::remove_file(root.join(MOVED_TO)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {MOVED_TO}")),
    }
}

/// Fails unless no River Pilot has the store open: no `river-pilot` executable other
/// than this process is running (the app bundle's binary is
/// `Contents/MacOS/river-pilot`, the same binary that runs this check), and
/// `store.lock` is free. Returns the lock, held for the life of the move.
pub fn require_quit(root: &Path, what: &str) -> Result<crate::store::Exclusive> {
    let me = std::process::id();
    river_pilot_harness::environment::may_spawn();
    let exe_name = crate::flavor::current().installer.executable_name;
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: pgrep, which starts nothing"
    )]
    let running = std::process::Command::new("pgrep")
        .args(["-x", exe_name])
        .output();
    if let Ok(output) = running
        && output.status.success()
        && String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
            .any(|pid| pid != me)
    {
        bail!(
            "Quit {} first: a {exe_name} process is running",
            crate::flavor::current().installer.product_name
        );
    }
    crate::store::Exclusive::acquire(root, what)
}

fn open_read_only(root: &Path) -> Result<Option<crate::store::StoreConnection>> {
    let path = root.join("threads.sqlite");
    if !path.exists() {
        return Ok(None);
    }
    // Its caller holds the store's lock (`exclusive`) for the whole read.
    let conn = crate::store::connect(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        None,
    )
    .with_context(|| format!("opening {} read-only", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(Some(conn))
}

/// Live team state that is addressed to this host and cannot follow the
/// store: published agents, teammates' conversations with threads that are
/// still active, and replies not yet sent. A move refuses while any exists.
pub fn team_state(root: &Path) -> Result<Vec<String>> {
    let Some(conn) = open_read_only(root)? else {
        return Ok(Vec::new());
    };
    let count = |table: &str, sql: &str| -> Result<i64> {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(0);
        }
        Ok(conn.query_row(sql, [], |row| row.get(0))?)
    };
    let mut found = Vec::new();
    for (table, sql, what) in [
        (
            "threads",
            "SELECT count(*) FROM threads WHERE json_extract(body,'$.publication') IS NOT NULL",
            "published agent(s)",
        ),
        (
            "team_conversations",
            "SELECT count(*) FROM team_conversations c JOIN threads t ON t.id=c.thread_id WHERE json_extract(t.body,'$.placement')!='retired'",
            "team conversation(s) with an active thread",
        ),
        (
            "team_outbox",
            "SELECT count(*) FROM team_outbox",
            "team reply(ies) not yet sent",
        ),
    ] {
        let n = count(table, sql)?;
        if n > 0 {
            found.push(format!("{n} {what}"));
        }
    }
    found.extend(crate::modules::blocking_move_state(root)?);
    Ok(found)
}

/// Deletes team conversations whose thread is retired or gone: nothing
/// will answer on them. Returns how many went.
pub fn forget_stale_team_conversations(root: &Path) -> Result<usize> {
    let mut removed = 0usize;
    let path = root.join("threads.sqlite");
    if path.exists() {
        let conn = crate::store::connect(&path, OpenFlags::default(), None)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='team_conversations')",
            [],
            |row| row.get(0),
        )?;
        if exists {
            removed += conn.execute(
                "DELETE FROM team_conversations WHERE thread_id NOT IN (SELECT id FROM threads WHERE json_extract(body,'$.placement')!='retired')",
                [],
            )?;
        }
    }
    removed += crate::modules::clear_blocking_move_state(root, true)?.len();
    Ok(removed)
}

/// Deletes every team conversation and unsent reply, and unpublishes every
/// agent, so a move can proceed. Returns a line per thing cleared.
pub fn forget_team(root: &Path) -> Result<Vec<String>> {
    let mut cleared = Vec::new();
    let path = root.join("threads.sqlite");
    if path.exists() {
        let conn = crate::store::connect(&path, OpenFlags::default(), None)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        for (table, sql, what) in [
            (
                "team_conversations",
                "DELETE FROM team_conversations",
                "team conversation(s)",
            ),
            (
                "team_outbox",
                "DELETE FROM team_outbox",
                "unsent team reply(ies)",
            ),
            (
                "threads",
                "UPDATE threads SET body=json_remove(body,'$.publication') WHERE json_extract(body,'$.publication') IS NOT NULL",
                "published agent(s)",
            ),
        ] {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )?;
            if !exists {
                continue;
            }
            let n = conn.execute(sql, [])?;
            if n > 0 {
                cleared.push(format!("{n} {what}"));
            }
        }
    }
    cleared.extend(crate::modules::clear_blocking_move_state(root, false)?);
    Ok(cleared)
}

/// A thread's git worktree, as the snapshot records it so the other host
/// can recreate it from `origin`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    pub cwd: String,
    /// The repository's main checkout, the one `git worktree add` runs in.
    pub repository: String,
    pub branch: String,
}

/// The linked git worktrees of every active thread (`.git` is a file
/// there; a main checkout has a directory), read from the checkouts
/// themselves, and the paths of every active thread's checkout with
/// uncommitted changes, which stay on this machine. Nothing is pushed: committing and pushing their work is
/// the agents' job before a move.
pub fn worktrees(root: &Path) -> Result<(Vec<Worktree>, Vec<String>)> {
    let Some(conn) = open_read_only(root)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut query = conn.prepare(
        "SELECT DISTINCT json_extract(body,'$.cwd') FROM threads WHERE json_extract(body,'$.placement') != 'retired' ORDER BY 1",
    )?;
    let cwds = query
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut found = Vec::new();
    let mut dirty = Vec::new();
    for cwd in cwds {
        // One operation per worktree: its git commands share one reading.
        let operation = Operation::new();
        let git = |args: &[&str]| -> Option<String> {
            git(&operation, &cwd, args)
                .ok()
                .filter(|output| output.status.success())
                .map(|output| output.stdout.trim().to_owned())
        };
        if Path::new(&cwd).is_dir()
            && git(&["status", "--porcelain"]).is_some_and(|status| !status.is_empty())
        {
            dirty.push(cwd.clone());
        }
        if !Path::new(&cwd).join(".git").is_file() {
            continue;
        }
        let Some(branch) = git(&["rev-parse", "--abbrev-ref", "HEAD"]) else {
            continue;
        };
        if branch == "HEAD" {
            continue;
        }
        let Some(common) = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]) else {
            continue;
        };
        let Some(repository) = Path::new(&common).parent() else {
            continue;
        };
        found.push(Worktree {
            cwd: cwd.clone(),
            repository: repository.to_string_lossy().into_owned(),
            branch,
        });
    }
    Ok((found, dirty))
}

/// Creates each worktree that is missing here from its branch on `origin`,
/// in the repository's main checkout at the same path, and fast-forwards
/// one that already exists on that branch. Returns the ones that could not
/// be created or brought to the branch, with the reason; `snapshot::restore`
/// parks their threads.
pub fn recreate_worktrees(worktrees: &[Worktree]) -> Vec<(String, String)> {
    let mut failed = Vec::new();
    for worktree in worktrees {
        if Path::new(&worktree.cwd).is_dir() {
            // One operation for the fast-forward: one reading.
            match fast_forward(&Operation::new(), worktree) {
                Ok(()) => {
                    info!(cwd = %worktree.cwd, branch = %worktree.branch, "fast-forwarded worktree")
                }
                Err(error) => {
                    warn!(cwd = %worktree.cwd, "fast-forward failed: {error:#}");
                    failed.push((worktree.cwd.clone(), format!("{error:#}")));
                }
            }
            continue;
        }
        if let Err(error) = recreate_worktree(worktree) {
            warn!(cwd = %worktree.cwd, "recreating worktree failed: {error:#}");
            failed.push((worktree.cwd.clone(), format!("{error:#}")));
        } else {
            info!(cwd = %worktree.cwd, branch = %worktree.branch, "recreated worktree");
        }
    }
    failed
}

/// What git printed running in `cwd`: stdout as data, and stderr as
/// words that may be stored or sent on, without the credentials of the
/// repository's remotes (`crate::credentials`).
struct Printed {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// Runs git in `cwd`: every git this module starts runs here, so its words
/// are redacted before any message is made of them.
fn git(operation: &Operation, cwd: &str, args: &[&str]) -> Result<Printed> {
    let before = operation.before_blocking("git", args, cwd, &[]);
    // In a group of its own (`Grouped`): nothing git starts can signal the
    // daemon's. What a hook starts keeps running, as from a terminal.
    let mut output = river_pilot_harness::environment::Grouped::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output_blocking(None, river_pilot_harness::environment::Leftovers::Keep)
        .with_context(|| format!("running git {}", args.join(" ")))?;
    // No credential in git's environment survives in its words
    // (`credentials::Before::scrub`); stdout is data, read as printed.
    before.scrub(&mut output.stderr);
    Ok(Printed {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: before.stderr_blocking("git", cwd, &String::from_utf8_lossy(&output.stderr), &[]),
    })
}

/// `git` that fails, with what git said, unless git succeeds.
fn git_ok(operation: &Operation, cwd: &str, args: &[&str]) -> Result<String> {
    let output = git(operation, cwd, args)?;
    if !output.status.success() {
        bail!(
            "git {} failed ({}): {}",
            crate::credentials::scrub(&args.join(" ")),
            output.status,
            output.stderr.trim()
        );
    }
    Ok(output.stdout.trim().to_owned())
}

fn fast_forward(operation: &Operation, worktree: &Worktree) -> Result<()> {
    let git = |args: &[&str]| git_ok(operation, &worktree.cwd, args);
    if git(&["rev-parse", "--abbrev-ref", "HEAD"])? != worktree.branch {
        bail!("{} is not on {}", worktree.cwd, worktree.branch);
    }
    // Never into submodules, whose remotes' credentials could not be told
    // apart in git's errors (`crate::credentials`).
    git(&[
        "fetch",
        "--no-recurse-submodules",
        "origin",
        &worktree.branch,
    ])?;
    git(&["merge", "--ff-only", "FETCH_HEAD"])?;
    Ok(())
}

fn recreate_worktree(worktree: &Worktree) -> Result<()> {
    if !Path::new(&worktree.repository).join(".git").exists() {
        bail!(
            "{} is not a git checkout on this machine; clone it there first",
            worktree.repository
        );
    }
    // One operation for the worktree: its git commands, in the repository
    // and then the worktree, each share one reading there.
    let operation = Operation::new();
    let git = |args: &[&str]| git_ok(&operation, &worktree.repository, args).map(drop);
    git(&[
        "fetch",
        "--no-recurse-submodules",
        "origin",
        &worktree.branch,
    ])
    .with_context(|| {
        format!(
            "{} is not on origin; push it from the machine that has it, then retry the workspace",
            worktree.branch
        )
    })?;
    if let Some(parent) = Path::new(&worktree.cwd).parent() {
        fs_err::create_dir_all(parent)?;
    }
    let local = format!("refs/heads/{}", worktree.branch);
    let has_local = self::git(
        &operation,
        &worktree.repository,
        &["show-ref", "--verify", "--quiet", &local],
    )
    .is_ok_and(|output| output.status.success());
    if has_local {
        git(&["worktree", "add", "--", &worktree.cwd, &worktree.branch])?;
        fast_forward(&operation, worktree)
    } else {
        let upstream = format!("origin/{}", worktree.branch);
        git(&[
            "worktree",
            "add",
            "--track",
            "-b",
            &worktree.branch,
            "--",
            &worktree.cwd,
            &upstream,
        ])
    }
}
