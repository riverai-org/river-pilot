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
    let running = {
        let mut command = std::process::Command::new("pgrep");
        #[cfg(windows)]
        river_pilot_harness::environment::own_group(&mut command);
        command.args(["-x", exe_name]).output()
    };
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
        (
            "requests",
            "SELECT count(*) FROM requests r \
             LEFT JOIN threads t ON t.id = r.thread_id \
             WHERE json_extract(r.body,'$.caller.kind')='external_team' \
                OR ( \
                    json_extract(r.body,'$.externalReplyDelivered') = 0 \
                    AND COALESCE(json_extract(r.body,'$.outcome'),'') != 'canceled' \
                    AND COALESCE(json_extract(r.body,'$.externalTeamCaller.requestId'),'') != '' \
                ) \
                OR ( \
                    json_extract(r.body,'$.externalTeamCaller') IS NOT NULL \
                    AND COALESCE(json_extract(r.body,'$.outcome'),'') NOT IN ('replied','retired') \
                    AND r.id = json_extract(t.body,'$.requestId') \
                    AND ( \
                        COALESCE(json_extract(t.body,'$.status'),'') NOT IN ('idle','killed') \
                        OR COALESCE(json_extract(t.body,'$.interruptedByAll'),0) = 1 \
                        OR COALESCE(json_extract(t.body,'$.stoppedByAll'),0) = 1 \
                        OR json_extract(t.body,'$.failedOn') IS NOT NULL \
                    ) \
                )",
            "active or resumable external team request(s)",
        ),
    ] {
        let n = count(table, sql)?;
        if n > 0 {
            found.push(format!("{n} {what}"));
        }
    }
    found.extend(crate::modules::blocking_move_state(root)?);
    found.extend(crate::team_sharing::blocking_move_state(root)?);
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
        let has_requests: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='requests')",
            [],
            |row| row.get(0),
        )?;
        if has_requests {
            let ext_ids: Vec<(String, String)> = conn
                .prepare("SELECT thread_id, id FROM requests WHERE json_extract(body,'$.caller.kind')='external_team'")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let resumable_pairs: Vec<(String, String)> = conn
                .prepare(
                    "SELECT r.thread_id, r.id FROM requests r \
                     LEFT JOIN threads t ON t.id = r.thread_id \
                     WHERE json_extract(r.body,'$.externalTeamCaller') IS NOT NULL \
                       AND COALESCE(json_extract(r.body,'$.outcome'),'') NOT IN ('replied','retired') \
                       AND ( \
                           COALESCE(json_extract(r.body,'$.outcome'),'') <> 'canceled' \
                           OR ( \
                               r.id = json_extract(t.body,'$.requestId') \
                               AND ( \
                                   COALESCE(json_extract(t.body,'$.status'),'') NOT IN ('idle','killed') \
                                   OR COALESCE(json_extract(t.body,'$.interruptedByAll'),0) = 1 \
                                   OR COALESCE(json_extract(t.body,'$.stoppedByAll'),0) = 1 \
                                   OR json_extract(t.body,'$.failedOn') IS NOT NULL \
                               ) \
                           ) \
                       )",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let has_undeliv: bool = conn.query_row(
                crate::team_sharing::UNDELIVERED_EXTERNAL_REPLY_FENCE_SQL,
                [],
                |row| row.get(0),
            )?;
            if !ext_ids.is_empty() || !resumable_pairs.is_empty() || has_undeliv {
                let (invalidated, cleared_undeliv) = crate::store::atomically_conn(
                    &conn,
                    "migrate_external_team",
                    |tx| {
                        let mut canceled_by_thread: std::collections::BTreeMap<
                            String,
                            Vec<String>,
                        > = std::collections::BTreeMap::new();
                        for (tid, rid) in &ext_ids {
                            tx.execute(
                                "DELETE FROM queued_messages WHERE thread_id=?1 AND id=?2",
                                rusqlite::params![tid, rid],
                            )?;
                            crate::delegation::settle_external_team_row_conn(
                                tx, rid, "canceled", None, None, false,
                            )?;
                            canceled_by_thread
                                .entry(tid.clone())
                                .or_default()
                                .push(rid.clone());
                        }
                        let invalidated = tx.execute(
                            "UPDATE requests \
                             SET body = json_set(body, '$.outcome', 'canceled') \
                             WHERE json_extract(body,'$.externalTeamCaller') IS NOT NULL \
                               AND COALESCE(json_extract(body,'$.outcome'),'') NOT IN ('replied','retired','canceled')",
                            [],
                        )?;
                        let cleared_undeliv = tx.execute(
                            "UPDATE requests \
                             SET body = json_set(body, '$.externalReplyDelivered', json('true')) \
                             WHERE json_extract(body,'$.externalReplyDelivered') = 0",
                            [],
                        )?;
                        for (tid, rid) in &resumable_pairs {
                            canceled_by_thread
                                .entry(tid.clone())
                                .or_default()
                                .push(rid.clone());
                        }
                        for (tid, rids) in &canceled_by_thread {
                            crate::delegation::clear_interrupted_thread_resumability_conn(
                                tx, tid, rids,
                            )?;
                        }
                        crate::store::sync_flag_schema_version_conn(tx)?;
                        Ok((invalidated, cleared_undeliv))
                    },
                )?;
                let total = ext_ids.len() + invalidated + cleared_undeliv;
                if total > 0 {
                    cleared.push(format!(
                        "{total} active or resumable external team request(s)"
                    ));
                }
            }
        }
    }
    cleared.extend(crate::modules::clear_blocking_move_state(root, false)?);
    cleared.extend(crate::team_sharing::clear_blocking_move_state(root)?);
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
    let conn = open_read_only(root)?;
    let sandboxed =
        crate::team_sharing::seed_sandboxed_workspaces_from_root_with_conn(root, conn.as_deref())?;
    let Some(conn) = conn else {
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
        let in_git_checkout = Path::new(&cwd)
            .ancestors()
            .any(|dir| dir.join(".git").exists());
        let unsandboxed_guard = sandboxed.enter_unsandboxed(&[&cwd]);
        let is_sandboxed = unsandboxed_guard.is_none();
        if is_sandboxed && let Err(reason) = crate::git::kernel_no_exec_supported() {
            if Path::new(&cwd).join(".git").is_file() {
                bail!(
                    "cannot export snapshot/move worktree metadata for shared linked worktree {cwd} without kernel no-exec support ({reason})"
                );
            }
            if in_git_checkout {
                dirty.push(cwd.clone());
            }
            continue;
        }
        if !is_sandboxed
            && Path::new(&cwd).is_dir()
            && let Some(reason) = risky_repo_blocking(&cwd)
        {
            if Path::new(&cwd).join(".git").is_file() {
                bail!(
                    "cannot export snapshot/move worktree metadata for risky linked worktree {cwd} ({reason})"
                );
            }
            if in_git_checkout {
                dirty.push(cwd.clone());
            }
            continue;
        }
        // One operation per worktree: its git commands share one reading.
        let operation = Operation::new();
        let run_git_res = |args: &[&str]| run_git_mode(&operation, &cwd, args, is_sandboxed);
        let run_git = |args: &[&str]| -> Option<String> {
            run_git_res(args)
                .ok()
                .filter(|output| output.status.success())
                .map(|output| output.stdout.trim().to_owned())
        };
        if Path::new(&cwd).is_dir() {
            let status_args: &[&str] = if is_sandboxed {
                &["status", "--porcelain", "--ignore-submodules=dirty"]
            } else {
                &["status", "--porcelain"]
            };
            // Conservative fail-closed check: any `160000` gitlink or refused
            // `git` spawn on a sandboxed checkout marks it dirty so store moves
            // warn instead of silently dropping uncommitted edits.
            let has_submodule = is_sandboxed
                && run_git(&["ls-files", "--stage"])
                    .is_some_and(|stage| stage.lines().any(|line| line.starts_with("160000 ")));
            let status_dirty = match run_git_res(status_args) {
                Ok(output) => {
                    (is_sandboxed && in_git_checkout && !output.status.success())
                        || (output.status.success() && !output.stdout.trim().is_empty())
                }
                Err(_) => is_sandboxed && in_git_checkout,
            };
            if has_submodule || status_dirty {
                dirty.push(cwd.clone());
            }
        }
        if !Path::new(&cwd).join(".git").is_file() {
            continue;
        }
        let Some(branch) = run_git(&["rev-parse", "--abbrev-ref", "HEAD"]) else {
            continue;
        };
        if branch == "HEAD" {
            continue;
        }
        let Some(common) = run_git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        else {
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

/// Synchronous bridge to [`crate::git::checkout_risky_git_config_reason`] that
/// fast-paths to `None` with zero runtime overhead when no shared workspaces
/// are registered in this process.
fn risky_repo_blocking(cwd: &str) -> Option<String> {
    if !river_pilot_harness::environment::has_shared_workspaces() {
        return None;
    }
    let path = Path::new(cwd).to_path_buf();
    let run = move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()
            .and_then(|rt| rt.block_on(crate::git::checkout_risky_git_config_reason(&path, false)))
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(run).join().ok().flatten()
    } else {
        run()
    }
}

/// Creates each worktree that is missing here from its branch on `origin`,
/// in the repository's main checkout at the same path, and fast-forwards
/// one that already exists on that branch. Returns the ones that could not
/// be created or brought to the branch, with the reason; `snapshot::restore`
/// parks their threads.
#[cfg(test)]
pub fn recreate_worktrees(worktrees: &[Worktree]) -> Vec<(String, String)> {
    recreate_worktrees_checked(worktrees, &crate::team_sharing::SandboxedGitCheck::Never)
}

pub(crate) fn recreate_worktrees_checked(
    worktrees: &[Worktree],
    sandboxed: &crate::team_sharing::SandboxedGitCheck,
) -> Vec<(String, String)> {
    let mut failed = Vec::new();
    for worktree in worktrees {
        let unsandboxed_guard = sandboxed.enter_unsandboxed(&[&worktree.cwd, &worktree.repository]);
        let is_sandboxed = unsandboxed_guard.is_none();
        if river_pilot_harness::environment::is_shared_workspaces_fail_closed() {
            failed.push((
                worktree.cwd.clone(),
                "Refusing to run `git`: local team-sharing sandbox records could not be loaded"
                    .to_owned(),
            ));
            continue;
        }
        if is_sandboxed && let Err(reason) = crate::git::kernel_no_exec_supported() {
            failed.push((worktree.cwd.clone(), reason));
            continue;
        }
        if !is_sandboxed {
            let risky = risky_repo_blocking(&worktree.repository).or_else(|| {
                Path::new(&worktree.cwd)
                    .is_dir()
                    .then(|| risky_repo_blocking(&worktree.cwd))
                    .flatten()
            });
            if let Some(reason) = risky {
                warn!(cwd = %worktree.cwd, %reason, "skipping worktree recreation for risky checkout");
                failed.push((
                    worktree.cwd.clone(),
                    format!("skipped risky checkout: {reason}"),
                ));
                continue;
            }
        }
        if Path::new(&worktree.cwd).is_dir() {
            // One operation for the fast-forward: one reading.
            match fast_forward(&Operation::new(), worktree, is_sandboxed) {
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
        if let Err(error) = recreate_worktree(worktree, is_sandboxed) {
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

/// Runs git in `cwd` with every configured repository helper (filters, diff
/// textconv/external, hooks, fsmonitor, proxies, and uploadpack helpers)
/// disabled. Remote `fetch` keeps standard network transports
/// (`http`/`https`/`ssh`/`git` with `ssh -o BatchMode=yes` confined by kernel
/// `no-exec`) while disabling local `file` transport so sandboxed worktrees
/// can still recover cleanly during `snapshot::restore`. Fails closed under W2
/// when kernel `no-exec` enforcement is unavailable.
fn git_sandboxed(operation: &Operation, cwd: &str, args: &[&str]) -> Result<Printed> {
    if let Err(reason) = crate::git::kernel_no_exec_supported() {
        bail!("{reason}");
    }
    let allow_remote_transport = args.first() == Some(&"fetch");
    let mut query = Vec::with_capacity(crate::git::SAFE_INSPECT_ARGS.len() + 4);
    query.extend_from_slice(crate::git::SAFE_INSPECT_ARGS);
    query.extend_from_slice(if allow_remote_transport {
        &["config", "--list", "--null"][..]
    } else {
        &["config", "--list", "--name-only", "--null"][..]
    });
    let config_out = git_env(operation, cwd, &query, crate::git::SANDBOXED_GIT_ENVS)?;
    if !config_out.status.success() {
        bail!(
            "git config listing failed in sandboxed checkout {}: {}",
            cwd,
            config_out.stderr.trim()
        );
    }
    let helpers =
        crate::git::build_disabled_helpers(cwd, &config_out.stdout, allow_remote_transport)?;
    let extra = helpers.arg_refs();
    let mut envs = helpers.env_refs();
    if allow_remote_transport {
        envs.push(("LC_ALL", "C"));
    }
    let mut full =
        Vec::with_capacity(crate::git::SAFE_INSPECT_ARGS.len() + extra.len() + args.len());
    full.extend_from_slice(crate::git::SAFE_INSPECT_ARGS);
    full.extend_from_slice(&extra);
    full.extend_from_slice(args);
    git_env(operation, cwd, &full, &envs)
}

/// Runs git in `cwd`: every git this module starts runs here, so its words
/// are redacted before any message is made of them.
fn git_env(
    operation: &Operation,
    cwd: &str,
    args: &[&str],
    envs: &[(&str, &str)],
) -> Result<Printed> {
    let before = operation.before_blocking("git", args, cwd, envs);
    // In a group of its own (`Grouped`): nothing git starts can signal the
    // daemon's. What a hook starts keeps running, as from a terminal.
    let mut grouped = river_pilot_harness::environment::grouped_blocking("git")?;
    grouped.arg("-C").arg(cwd).args(args);
    for &(k, v) in envs {
        grouped.env(k, v);
    }
    // `GIT_CONFIG` only overrides `git config` (never `git status`/`git fetch`),
    // so strip any inherited value before running helper discovery or Git ops.
    grouped.as_std_mut().env_remove("GIT_CONFIG");
    let mut output = grouped
        .output_blocking(None, river_pilot_harness::environment::Leftovers::Keep)
        .with_context(|| format!("running git {}", args.join(" ")))?;
    // No credential in git's environment survives in its words
    // (`credentials::Before::scrub`); stdout is data, read as printed.
    before.scrub(&mut output.stderr);
    Ok(Printed {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: before.stderr_blocking("git", cwd, &String::from_utf8_lossy(&output.stderr), envs),
    })
}

/// Runs `git_sandboxed` when `sandboxed`, else `git`.
fn run_git_mode(
    operation: &Operation,
    cwd: &str,
    args: &[&str],
    sandboxed: bool,
) -> Result<Printed> {
    if sandboxed {
        git_sandboxed(operation, cwd, args)
    } else {
        git_env(operation, cwd, args, &[])
    }
}

/// `git` that fails, with what git said, unless git succeeds.
fn git_ok(operation: &Operation, cwd: &str, args: &[&str], sandboxed: bool) -> Result<String> {
    let output = run_git_mode(operation, cwd, args, sandboxed)?;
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

fn fast_forward(operation: &Operation, worktree: &Worktree, sandboxed: bool) -> Result<()> {
    let git = |args: &[&str]| git_ok(operation, &worktree.cwd, args, sandboxed);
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

fn recreate_worktree(worktree: &Worktree, sandboxed: bool) -> Result<()> {
    if river_pilot_harness::environment::is_shared_workspaces_fail_closed() {
        bail!("Refusing to run `git`: local team-sharing sandbox records could not be loaded");
    }
    if !Path::new(&worktree.repository).join(".git").exists() {
        bail!(
            "{} is not a git checkout on this machine; clone it there first",
            worktree.repository
        );
    }
    // One operation for the worktree: its git commands, in the repository
    // and then the worktree, each share one reading there.
    let operation = Operation::new();
    let git = |args: &[&str]| git_ok(&operation, &worktree.repository, args, sandboxed).map(drop);
    git(&[
        "fetch",
        "--no-recurse-submodules",
        "origin",
        &worktree.branch,
    ])
    .map_err(|error| {
        if sandboxed && format!("{error:#}").contains("transport 'file' not allowed") {
            error.context("sandboxed worktree restore cannot fetch from a local-path origin")
        } else {
            error.context(format!(
                "{} is not on origin; push it from the machine that has it, then retry the workspace",
                worktree.branch
            ))
        }
    })?;
    if let Some(parent) = Path::new(&worktree.cwd).parent() {
        fs_err::create_dir_all(parent)?;
    }
    let local = format!("refs/heads/{}", worktree.branch);
    let has_local = run_git_mode(
        &operation,
        &worktree.repository,
        &["show-ref", "--verify", "--quiet", &local],
        sandboxed,
    )
    .is_ok_and(|output| output.status.success());
    // When sandboxed, create the worktree with `--no-checkout` first so any
    // branch-conditional filters (e.g. `includeIf "onbranch:<branch>"`) are
    // discovered from the new worktree's own effective config before populating
    // working-tree files via `git reset --hard HEAD`.
    let add_worktree = |extra: &[&str]| -> Result<()> {
        let mut args = vec!["worktree", "add"];
        if sandboxed {
            args.push("--no-checkout");
        }
        args.extend_from_slice(extra);
        git(&args)?;
        if sandboxed
            && let Err(err) = git_ok(
                &operation,
                &worktree.cwd,
                &["reset", "--hard", "HEAD"],
                true,
            )
        {
            let _ = git(&["worktree", "remove", "--force", "--", &worktree.cwd]);
            return Err(err);
        }
        Ok(())
    };
    if has_local {
        add_worktree(&["--", &worktree.cwd, &worktree.branch])?;
        fast_forward(&operation, worktree, sandboxed)
    } else {
        let upstream = format!("origin/{}", worktree.branch);
        add_worktree(&[
            "--track",
            "-b",
            &worktree.branch,
            "--",
            &worktree.cwd,
            &upstream,
        ])
    }
}
