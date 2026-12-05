//! Merged-worktree cleanup (Settings → General → Worktrees, from
//! `worktree-cleanup.toml`): removes a thread's worktree once its pull
//! request has merged and every thread using the worktree has been idle for
//! the configured time. A sweep runs a few minutes after startup, hourly,
//! when the setting changes, and from **Clean up now**.
//!
//! Only linked worktrees of threads this host owns qualify, never a main
//! checkout, and only when the worktree's branch is the head branch of a
//! merged pull request attached to one of those threads and every local
//! commit is in it. Removal is `git worktree remove` without `--force`, so
//! Git itself refuses a worktree with tracked edits or untracked files, and
//! the branch stays. Each thread that used the worktree is parked with a
//! failed setup whose intent creates a fresh worktree at the same path off
//! the default branch; its next message runs it
//! (`workflow::retry_failed_setup`).
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::{error, info};
use uuid::Uuid;

use crate::{
    app::Core,
    config::{KeepWorktrees, WorktreeCleanup},
    credentials::Operation,
    delegation::RequestState,
    machine::Machine,
    model::{RemovedWorktree, Setup, SetupState, Thread},
    store::Store,
};

/// How often a sweep runs on its own.
const INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How long removing one worktree may take: deleting a large build
/// output folder takes minutes, and a removal stopped part way would leave a
/// half-deleted checkout.
const REMOVE_LIMIT: Duration = Duration::from_secs(60 * 60);
/// How long after startup the first sweep waits, so it never competes with
/// the launch.
const STARTUP_DELAY: Duration = Duration::from_secs(5 * 60);
/// The most worktrees a report lists; the counts cover every one.
const REPORT_LIMIT: usize = 200;
/// Ignored files and folders that never keep a worktree under
/// `KeepWorktrees::AnyLocalFiles`: dependency caches and build output the
/// tooling recreates, and Finder's folder metadata.
const DISPOSABLE: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".DS_Store",
];

static WAKE: LazyLock<Notify> = LazyLock::new(Notify::new);
/// Held from reading the worktree names already promised until a new
/// promise is saved: by a removal until its note is (`park`), and by a fork
/// import until its setup intent is (`handoff::import`), so no name is
/// promised twice.
pub(crate) static NAMING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static SWEEPING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// What the last sweep did, for Settings.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// Started from **Clean up now** rather than on its own.
    pub manual: bool,
    pub started_at: String,
    pub finished_at: String,
    pub removed: usize,
    pub kept: usize,
    pub failed: usize,
    /// Removed and failed worktrees first, then kept ones, at most
    /// `REPORT_LIMIT`.
    pub entries: Vec<Entry>,
    /// Why the sweep as a whole failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub path: String,
    pub branch: Option<String>,
    pub threads: Vec<ThreadName>,
    pub outcome: Outcome,
    /// Why it was removed or kept, or how removal failed.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadName {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Removed,
    Failed,
    Kept,
}

/// A merged pull request attached to a thread (`prs`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MergedPr {
    pub url: String,
    pub number: u64,
    pub branch: String,
    pub head: String,
    pub base: String,
    pub merged_at: DateTime<Utc>,
    /// The owning thread and, for a delegated child's PR, the child.
    pub threads: Vec<String>,
}

/// A thread on a worktree, read under one store lock.
struct Bound {
    thread: Thread,
    /// Why the thread holds on to its workspace now, if it does.
    busy: Option<String>,
    /// When its last turn started or ended.
    last_turn: Option<DateTime<Utc>>,
}

/// One linked worktree and the threads on it.
struct Group {
    path: String,
    /// The repository's main checkout.
    primary: String,
    branch: Option<String>,
    threads: Vec<Bound>,
}

/// Starts the sweeper: a few minutes after startup, then hourly or on
/// `request`, while the setting is on.
pub fn start(core: &Core) {
    let sweeper = core.clone();
    core.runtime().spawn(async move {
        tokio::select! {
            () = tokio::time::sleep(STARTUP_DELAY) => {}
            () = WAKE.notified() => {}
        }
        loop {
            if sweeper.state.config.lock().worktree_cleanup.merged
                && let Err(error) = sweep(&sweeper, false).await
            {
                error!(error = format!("{error:#}"), "worktree cleanup sweep");
            }
            tokio::select! {
                () = tokio::time::sleep(INTERVAL) => {}
                () = WAKE.notified() => {}
            }
        }
    });
}

/// Asks the sweeper for a sweep now, as when the setting changes.
pub fn request() {
    WAKE.notify_one();
}

/// The last sweep's report, if any sweep finished on this host.
pub fn last_report(core: &Core) -> Result<Option<Report>> {
    match fs_err::read_to_string(report_path(core)) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).context("Reading the worktree cleanup report")?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Not `worktree-*.json`: `workflow::resume_setups` deletes every such
/// file that names no thread.
fn report_path(core: &Core) -> PathBuf {
    core.state.root.join("merged-worktree-cleanup.json")
}

/// **Clean up now**: starts a sweep in the background, which may outlast
/// any request's deadline while Git deletes large folders; Settings reads
/// its report when it lands.
pub fn run_now(core: &Core) -> Result<()> {
    if !core.state.config.lock().worktree_cleanup.merged {
        bail!("Turn on Remove merged worktrees first");
    }
    let sweeper = core.clone();
    core.runtime().spawn(async move {
        if let Err(error) = sweep(&sweeper, true).await {
            error!(error = format!("{error:#}"), "worktree cleanup sweep");
        }
    });
    Ok(())
}

/// Sweeps once with the current setting and saves the report, which
/// Settings reads; a sweep that fails as a whole saves its error instead.
/// One sweep runs at a time; a second waits for the first.
pub async fn sweep(core: &Core, manual: bool) -> Result<Report> {
    let _sweeping = SWEEPING.lock().await;
    let settings = core.state.config.lock().worktree_cleanup;
    if !settings.merged {
        bail!("Turn on Remove merged worktrees first");
    }
    let started_at = Utc::now();
    match sweep_with(core, settings, manual, started_at).await {
        Ok(report) => Ok(report),
        Err(error) => {
            let report = Report {
                manual,
                started_at: timestamp(started_at),
                finished_at: timestamp(Utc::now()),
                error: Some(format!("{error:#}")),
                ..Report::default()
            };
            save(core, &report)?;
            Err(error)
        }
    }
}

fn save(core: &Core, report: &Report) -> Result<()> {
    crate::records::atomic_write(&report_path(core), &serde_json::to_string_pretty(report)?)
        .context("Saving the worktree cleanup report")
}

async fn sweep_with(
    core: &Core,
    settings: WorktreeCleanup,
    manual: bool,
    started_at: DateTime<Utc>,
) -> Result<Report> {
    let groups = groups(core).await?;
    let merged = merged_prs(&core.state.store.lock())?;
    let mut entries = Vec::new();
    for group in groups {
        let entry = evaluate(core, settings, group, &merged).await;
        if entry.outcome == Outcome::Removed {
            info!(path = %entry.path, reason = %entry.reason, "worktree cleanup removed a worktree");
        }
        entries.push(entry);
    }
    let count = |outcome| {
        entries
            .iter()
            .filter(|entry| entry.outcome == outcome)
            .count()
    };
    let mut report = Report {
        manual,
        started_at: timestamp(started_at),
        finished_at: timestamp(Utc::now()),
        removed: count(Outcome::Removed),
        kept: count(Outcome::Kept),
        failed: count(Outcome::Failed),
        entries,
        error: None,
    };
    report.entries.sort_by_key(|entry| entry.outcome);
    report.entries.truncate(REPORT_LIMIT);
    save(core, &report)?;
    Ok(report)
}

fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// The linked worktrees threads this host owns sit in, each with every
/// such thread, found from the threads' folders.
async fn groups(core: &Core) -> Result<Vec<Group>> {
    let threads: Vec<Thread> = {
        let store = core.state.store.lock();
        store
            .threads()?
            .into_iter()
            .filter(|thread| !thread.deleted && thread.remote.is_none() && store.owns(thread))
            .collect()
    };
    // Each folder's worktree, `None` outside a linked worktree.
    let mut worktrees: BTreeMap<String, Option<(String, String)>> = BTreeMap::new();
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    // Threads whose folder is gone, as one in a subfolder the fresh worktree
    // does not have, left dormant there or dismissed there.
    let mut strays = Vec::new();
    for thread in threads {
        if !worktrees.contains_key(&thread.cwd) {
            let found = if Path::new(&thread.cwd).is_dir() {
                linked_worktree(&Operation::new(), &thread.cwd).await
            } else {
                None
            };
            worktrees.insert(thread.cwd.clone(), found);
        }
        let Some((top, primary)) = worktrees[&thread.cwd].clone() else {
            strays.push(thread);
            continue;
        };
        groups
            .entry(top.clone())
            .or_insert_with(|| Group {
                path: top,
                primary,
                branch: None,
                threads: Vec::new(),
            })
            .threads
            .push(Bound {
                thread,
                busy: None,
                last_turn: None,
            });
    }
    // Each belongs with the worktree its folder is in, as cleanup counts
    // every thread bound inside a worktree (`bound_to`).
    for thread in strays {
        if let Some(group) = groups
            .values_mut()
            .find(|group| inside(&thread.cwd, &group.path))
        {
            group.threads.push(Bound {
                thread,
                busy: None,
                last_turn: None,
            });
        }
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    for group in &mut groups {
        group.branch = crate::git::run_inspect(
            &Machine,
            &Operation::new(),
            &group.path,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
        )
        .await
        .ok()
        .filter(|branch| !branch.is_empty());
        // A reader connection: evaluating never holds the shared store lock.
        let store = core.state.reader.lock();
        for bound in &mut group.threads {
            bound.thread = store.thread(&bound.thread.id)?;
            bound.busy = busy(&store, &bound.thread)?;
            bound.last_turn = last_turn(&store, &bound.thread.id)?;
        }
    }
    Ok(groups)
}

/// The linked worktree `cwd` is in, as its top folder and the repository's
/// main checkout; `None` in a main checkout or outside Git. A thread may
/// work in a folder inside the worktree; the worktree is what goes.
async fn linked_worktree(operation: &Operation, cwd: &str) -> Option<(String, String)> {
    let found = crate::git::run_inspect(
        &Machine,
        operation,
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
        ],
    )
    .await
    .ok()?;
    let mut lines = found.lines();
    let (top, git_dir, common) = (lines.next()?, lines.next()?, lines.next()?);
    let primary = crate::project::primary_checkout(common)?;
    (git_dir != common && top != primary).then(|| (top.to_owned(), primary))
}

/// Why `thread` still needs its workspace now: it is working, has work
/// waiting, is moving, or is a standing thread.
pub(crate) fn busy(store: &Store, thread: &Thread) -> Result<Option<String>> {
    let id = &thread.id;
    Ok(Some(
        if thread.persistent.is_some() {
            "a persistent thread uses it"
        } else if thread.moved_to.is_some() {
            "its thread is moving to another host"
        } else if thread.status.busy()
            || thread.active_turn
            || thread.compacting
            || !thread.running_tools.is_empty()
        {
            "its thread is working"
        } else if thread.setup.is_some() && dormant_note(thread).is_none() {
            "its thread's workspace setup has not finished"
        } else if thread.sleep.is_some() || thread.reminder.is_some() {
            "its thread is asleep until a set time"
        } else if !store.queued(Some(id))?.is_empty() {
            "its thread has queued messages"
        } else if !store.requests(id, RequestState::Active)?.is_empty()
            || !store.requests(id, RequestState::Queued)?.is_empty()
        {
            "its thread has an open request"
        } else if store.pending_question(id)?.is_some() {
            "its thread is waiting on your answer"
        } else {
            return Ok(None);
        }
        .to_owned(),
    ))
}

/// When the thread's last turn started or ended: its last status event,
/// which PR polling and other bookkeeping never write.
fn last_turn(store: &Store, id: &str) -> Result<Option<DateTime<Utc>>> {
    let at: Option<String> = rusqlite::OptionalExtension::optional(store.conn.query_row(
        "SELECT at FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='status' ORDER BY seq DESC LIMIT 1",
        [id],
        |row| row.get(0),
    ))?;
    Ok(at.as_deref().and_then(parse_time))
}

/// Every merged pull request attached to a thread.
pub(crate) fn merged_prs(store: &Store) -> Result<Vec<MergedPr>> {
    let rows = crate::store::rows(
        &store.conn,
        "SELECT json_object('threadId',thread_id,'via',json_extract(body,'$.via'),'url',json_extract(body,'$.url'),'number',json_extract(body,'$.number'),'branch',json_extract(body,'$.headRefName'),'head',json_extract(body,'$.headRefOid'),'base',json_extract(body,'$.baseRefName'),'mergedAt',json_extract(body,'$.mergedAt')) FROM prs WHERE json_extract(body,'$.state')='MERGED'",
        [],
    )?;
    Ok(rows.iter().filter_map(merged_pr).collect())
}

fn merged_pr(row: &Value) -> Option<MergedPr> {
    let text = |key: &str| row[key].as_str().filter(|value| !value.is_empty());
    Some(MergedPr {
        url: text("url")?.to_owned(),
        number: row["number"].as_u64()?,
        branch: text("branch")?.to_owned(),
        head: text("head")?.to_owned(),
        base: text("base")?.to_owned(),
        merged_at: parse_time(text("mergedAt")?)?,
        threads: [text("threadId"), text("via")]
            .into_iter()
            .flatten()
            .map(str::to_owned)
            .collect(),
    })
}

/// The latest merged pull request from `branch` attached to one of
/// `threads`.
pub(crate) fn merged_for<'a>(
    merged: &'a [MergedPr],
    threads: &[&str],
    branch: &str,
) -> Option<&'a MergedPr> {
    merged
        .iter()
        .filter(|pr| {
            pr.branch == branch && pr.threads.iter().any(|id| threads.contains(&id.as_str()))
        })
        .max_by_key(|pr| pr.merged_at)
}

/// When a worktree merged at `merged_at`, whose threads' last turn was
/// `last_turn`, becomes due.
pub(crate) fn due(
    merged_at: DateTime<Utc>,
    last_turn: Option<DateTime<Utc>>,
    after_hours: u32,
) -> DateTime<Utc> {
    last_turn.map_or(merged_at, |turn| turn.max(merged_at))
        + chrono::Duration::hours(i64::from(after_hours))
}

/// Whether an ignored path from `git ls-files --others --ignored
/// --directory` is one `DISPOSABLE` names.
pub(crate) fn disposable(path: &str) -> bool {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .is_some_and(|name| DISPOSABLE.contains(&name))
}

/// The branches the setup intents still outstanding will create. An intent
/// that cannot be read is an error, not a free name.
fn intended_branches(state: &crate::app::State) -> Result<Vec<String>> {
    Ok(intents(state)?
        .iter()
        .filter_map(|intent| intent["branch"].as_str().map(str::to_owned))
        .collect())
}

/// The setup intents still outstanding. An intent that cannot be read is
/// an error, not one fewer claim on a name.
pub(crate) fn intents(state: &crate::app::State) -> Result<Vec<Value>> {
    let mut intents = Vec::new();
    for entry in fs_err::read_dir(&state.root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("worktree-") || !name.ends_with(".json") {
            continue;
        }
        let text = match fs_err::read_to_string(entry.path()) {
            Ok(text) => text,
            // Its setup finished meanwhile: what it made is read next.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        intents.push(
            serde_json::from_str(&text)
                .with_context(|| format!("Reading the setup intent {}", entry.path().display()))?,
        );
    }
    Ok(intents)
}

/// A fresh branch name after `branch`: `<base>-2`, `-3`, ... where `<base>`
/// drops a numeric suffix an earlier recreation added; the first that is
/// neither `branch` nor `taken`.
pub(crate) fn next_branch(branch: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = match branch.rsplit_once('-') {
        Some((base, suffix))
            if !base.is_empty()
                && !suffix.is_empty()
                && suffix.bytes().all(|b| b.is_ascii_digit()) =>
        {
            base
        }
        _ => branch,
    };
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| candidate != branch && !taken(candidate))
        .expect("an unbounded range always finds a free name")
}

fn hours(duration: chrono::Duration) -> String {
    let hours = (duration.num_minutes().max(0) + 59) / 60;
    if hours == 1 {
        "1 hour".to_owned()
    } else {
        format!("{hours} hours")
    }
}

async fn evaluate(
    core: &Core,
    settings: WorktreeCleanup,
    group: Group,
    merged: &[MergedPr],
) -> Entry {
    let mut entry = Entry {
        path: group.path.clone(),
        branch: group.branch.clone(),
        threads: group
            .threads
            .iter()
            .map(|bound| ThreadName {
                id: bound.thread.id.clone(),
                title: bound.thread.title.clone(),
            })
            .collect(),
        outcome: Outcome::Kept,
        reason: String::new(),
        pull_request: None,
    };
    match decide(settings, &group, merged).await {
        Ok(Decision::Keep(reason)) => entry.reason = reason,
        Ok(Decision::Remove { pr, head }) => {
            entry.pull_request = Some(pr.url.clone());
            match remove(core, settings, &group, &pr, &head).await {
                Ok(Some(reason)) => entry.reason = reason,
                Ok(None) => {
                    entry.outcome = Outcome::Removed;
                    entry.reason = format!("PR #{} merged", pr.number);
                }
                Err(error) => {
                    entry.outcome = Outcome::Failed;
                    entry.reason = format!("{error:#}");
                }
            }
        }
        Err(error) => {
            entry.outcome = Outcome::Failed;
            entry.reason = format!("{error:#}");
        }
    }
    entry
}

enum Decision {
    Keep(String),
    /// Remove it: `pr` merged with every commit at `head`.
    Remove {
        pr: MergedPr,
        head: String,
    },
}

/// Whether `group` goes, reading only: every check but the last-moment
/// ones in `remove`.
async fn decide(settings: WorktreeCleanup, group: &Group, merged: &[MergedPr]) -> Result<Decision> {
    // One operation: its git commands share one reading.
    let operation = Operation::new();
    let keep = |reason: &str| Ok(Decision::Keep(reason.to_owned()));
    let Some(branch) = &group.branch else {
        return keep("Not on a branch");
    };
    let ids: Vec<&str> = group
        .threads
        .iter()
        .map(|bound| bound.thread.id.as_str())
        .collect();
    let Some(pr) = merged_for(merged, &ids, branch) else {
        return keep("No merged pull request attached for this branch");
    };
    if let Some(reason) = group.threads.iter().find_map(|bound| bound.busy.as_deref()) {
        return Ok(Decision::Keep(format!(
            "PR #{} merged, but {reason}",
            pr.number
        )));
    }
    let last_turn = group
        .threads
        .iter()
        .filter_map(|bound| bound.last_turn)
        .max();
    let due = due(pr.merged_at, last_turn, settings.after_hours);
    let now = Utc::now();
    if now < due {
        return Ok(Decision::Keep(format!(
            "PR #{} merged; due in {}",
            pr.number,
            hours(due - now)
        )));
    }
    let listing = crate::git::run_inspect(
        &Machine,
        &operation,
        &group.primary,
        &["worktree", "list", "--porcelain"],
    )
    .await?;
    let locked = listing.split("\n\n").any(|block| {
        let mut lines = block.lines();
        lines.next().and_then(|line| line.strip_prefix("worktree ")) == Some(group.path.as_str())
            && lines.any(|line| line == "locked" || line.starts_with("locked "))
    });
    if locked {
        return keep("Locked with git worktree lock");
    }
    let head =
        crate::git::run_inspect(&Machine, &operation, &group.path, &["rev-parse", "HEAD"]).await?;
    if !in_pull_request(&operation, &group.path, &head, pr).await {
        return Ok(Decision::Keep(format!(
            "Has commits that are not in PR #{}",
            pr.number
        )));
    }
    if let Some(reason) = local_changes(&operation, &group.path, settings.keep).await? {
        return Ok(Decision::Keep(reason));
    }
    Ok(Decision::Remove {
        pr: pr.clone(),
        head,
    })
}

/// Whether every commit at `head` is in the merged pull request: `head` is
/// its head commit or behind it, or already on its base branch.
async fn in_pull_request(operation: &Operation, path: &str, head: &str, pr: &MergedPr) -> bool {
    if head == pr.head {
        return true;
    }
    for target in [pr.head.clone(), format!("refs/remotes/origin/{}", pr.base)] {
        if crate::git::run_inspect(
            &Machine,
            operation,
            path,
            &["merge-base", "--is-ancestor", head, &target],
        )
        .await
        .is_ok()
        {
            return true;
        }
    }
    false
}

/// Files Git is told to stop looking at: an `assume-unchanged` entry, or a
/// `skip-worktree` one that is checked out. `git status` and `git worktree
/// remove` both miss an edit to either, so such a worktree stays. A sparse
/// checkout's `skip-worktree` entries are absent and lose nothing.
async fn hidden_edits(operation: &Operation, path: &str) -> Result<Option<String>> {
    let listing =
        crate::git::run_inspect(&Machine, operation, path, &["ls-files", "-v", "-z"]).await?;
    let hidden = listing
        .split('\0')
        .filter_map(|entry| entry.split_once(' '))
        .filter(|(tag, file)| {
            tag.chars().next().is_some_and(|tag| {
                tag.is_ascii_lowercase()
                    || (tag == 'S' && Path::new(path).join(file).symlink_metadata().is_ok())
            })
        })
        .count();
    Ok((hidden > 0).then(|| {
        format!(
            "Has {hidden} {} marked assume-unchanged or skip-worktree, whose edits Git does not show",
            if hidden == 1 { "file" } else { "files" }
        )
    }))
}

/// What in the worktree keeps it under `keep`, if anything.
async fn local_changes(
    operation: &Operation,
    path: &str,
    keep: KeepWorktrees,
) -> Result<Option<String>> {
    // `git worktree remove` refuses these too; checking first gives the
    // reason instead of an error. The flag overrides a config that hides
    // untracked files, which removal would delete.
    let status = crate::git::run_inspect(
        &Machine,
        operation,
        path,
        &[
            "-c",
            "status.showUntrackedFiles=normal",
            "status",
            "--porcelain",
        ],
    )
    .await?;
    let changed = status.lines().filter(|line| !line.is_empty()).count();
    if changed > 0 {
        return Ok(Some(format!(
            "Has uncommitted changes ({changed} {})",
            if changed == 1 { "file" } else { "files" }
        )));
    }
    if let Some(reason) = hidden_edits(operation, path).await? {
        return Ok(Some(reason));
    }
    if keep == KeepWorktrees::AnyLocalFiles {
        let ignored = crate::git::run_inspect(
            &Machine,
            operation,
            path,
            &[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
            ],
        )
        .await?;
        let kept: Vec<&str> = ignored
            .lines()
            .filter(|line| !line.is_empty() && !disposable(line))
            .collect();
        if !kept.is_empty() {
            let shown = kept.iter().take(3).copied().collect::<Vec<_>>().join(", ");
            let more = kept.len().saturating_sub(3);
            return Ok(Some(if more > 0 {
                format!("Has ignored files: {shown} and {more} more")
            } else {
                format!("Has ignored files: {shown}")
            }));
        }
    }
    Ok(None)
}

/// A test hook given the thread it runs for.
#[cfg(test)]
type ThreadHook = Option<Box<dyn FnOnce(&str)>>;

#[cfg(test)]
thread_local! {
    /// Runs once in `remove`, after the threads are parked and the path
    /// fenced, before the last look at the worktree.
    pub(crate) static BEFORE_LAST_LOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in `park`, after its first thread is parked.
    pub(crate) static AFTER_FIRST_PARKED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in `finish`, after it settles the first thread.
    pub(crate) static AFTER_FIRST_SETTLED: std::cell::RefCell<ThreadHook> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in `recover`, before it looks at any folder.
    pub(crate) static BEFORE_RECOVERY_LOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in `remove`, after a cancelled removal gives its threads
    /// back and before it delivers what waited on them.
    pub(crate) static AFTER_GIVEN_BACK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Runs once in `write_intent`, between writing the temporary file and
    /// renaming it into place, to stand in for slow storage.
    pub(crate) static MID_INTENT_WRITE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// The threads whose queues `deliver_queue` would have delivered.
    pub(crate) static DELIVERED: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The threads `wake` would have woken: tests run no agent sessions.
    pub(crate) static WOKEN: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The worktrees a sweep is removing now. A thread is never bound into one:
/// binders on the store lock check it (`admit`); a fork, placed on a
/// connection of its own, holds it through its commit (`admit_held`). The
/// sweep fences a path before it reads who is bound there, so a binder
/// either committed first and is seen, or sees the fence.
static REMOVING: LazyLock<parking_lot::Mutex<Vec<String>>> =
    LazyLock::new(|| parking_lot::Mutex::new(Vec::new()));

fn inside(path: &str, folder: &str) -> bool {
    #[cfg(windows)]
    {
        let normalize = |s: &str| {
            s.strip_prefix(r"\\?\UNC\")
                .map(|r| format!(r"\\{r}"))
                .or_else(|| s.strip_prefix(r"\\?\").map(str::to_owned))
                .unwrap_or_else(|| s.to_owned())
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_ascii_lowercase()
        };
        let p = normalize(path);
        let f = normalize(folder);
        p == f || p.strip_prefix(&f).is_some_and(|rest| rest.starts_with('/'))
    }
    #[cfg(not(windows))]
    {
        path == folder
            || path
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

fn refuse(fenced: &[String], cwd: &str) -> Result<()> {
    if let Some(folder) = fenced.iter().find(|folder| inside(cwd, folder)) {
        bail!(
            "{folder} is being removed by worktree cleanup after its pull request merged; try again in a moment"
        );
    }
    Ok(())
}

/// Refuses to bind a thread to `cwd` while worktree cleanup removes the
/// worktree it is in. For callers holding the store lock, which the sweep
/// takes to read who is bound to a worktree it fenced.
pub(crate) fn admit(cwd: &str) -> Result<()> {
    refuse(&REMOVING.lock(), cwd)
}

/// `admit` for a binder that commits on a connection of its own: hold the
/// guard until the binding commits. Take it inside a write transaction, as
/// nothing that holds it waits for one.
pub(crate) fn admit_held(cwd: &str) -> Result<parking_lot::MutexGuard<'static, Vec<String>>> {
    let fenced = REMOVING.lock();
    refuse(&fenced, cwd)?;
    Ok(fenced)
}

/// Lifts `REMOVING` for a worktree when its removal ends, however it ends.
pub(crate) struct Fence(String);

impl Fence {
    pub(crate) fn raise(path: &str) -> Self {
        REMOVING.lock().push(path.to_owned());
        Self(path.to_owned())
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        let mut fenced = REMOVING.lock();
        if let Some(at) = fenced.iter().position(|folder| *folder == self.0) {
            fenced.remove(at);
        }
    }
}

/// The folders whose recreations wait, each with the threads whose
/// recreation work claimed meanwhile (`start_recreation`). A removal holds
/// its folder while it settles its threads, and startup holds every folder
/// a removal was under way in until recovery has settled it, so no thread's
/// work changes a folder while a sibling there is still to be settled.
static HELD: LazyLock<parking_lot::Mutex<std::collections::HashMap<String, Vec<String>>>> =
    LazyLock::new(Default::default);

fn hold_folder(path: &str) {
    HELD.lock().entry(path.to_owned()).or_default();
}

/// Ends the hold on `path`, returning the threads whose recreation waited.
fn release_folder(path: &str) -> Vec<String> {
    HELD.lock().remove(path).unwrap_or_default()
}

/// What startup holds for each data folder (`hold`) until `startup`
/// releases it: the folders removals were under way in, and their fences.
struct Starting {
    folders: Vec<String>,
    fences: Vec<Fence>,
}

static STARTING: LazyLock<parking_lot::Mutex<std::collections::HashMap<PathBuf, Starting>>> =
    LazyLock::new(Default::default);

/// Holds, from before anything takes or produces work at startup until
/// `startup` has settled what interrupted removals left, every folder a
/// removal was under way in: a recreation work claims there (a message, a
/// peer event, Recreate now) leaves its thread Preparing, so a delivery
/// waits, but starts only then, and no thread binds into the folder.
pub(crate) fn hold(core: &Core) -> Result<()> {
    let folders: Vec<String> = {
        let store = core.state.store.lock();
        let folders: std::collections::BTreeSet<String> = store
            .threads()?
            .into_iter()
            .filter(|thread| store.owns(thread) && !thread.deleted && parked(thread))
            .filter_map(|thread| thread.worktree_removed.map(|removed| removed.path))
            .collect();
        folders.into_iter().collect()
    };
    for folder in &folders {
        hold_folder(folder);
    }
    let fences = folders.iter().map(|folder| Fence::raise(folder)).collect();
    STARTING
        .lock()
        .insert(core.state.root.clone(), Starting { folders, fences });
    Ok(())
}

#[cfg(test)]
pub(crate) fn held(path: &str) -> Option<Vec<String>> {
    HELD.lock().get(path).cloned()
}

/// One writer at a time of each thread's setup intent (`worktree-<id>.json`):
/// worktree cleanup, and `workflow::begin_binding` and `begin_worktree`
/// (`with_intent`). Taken before the store lock, never while holding it.
static INTENTS: LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, std::sync::Arc<parking_lot::Mutex<()>>>>,
> = LazyLock::new(Default::default);

/// Runs `work` as the only writer of thread `id`'s setup intent.
///
/// Every cleanup state that holds a thread Preparing has its recreation
/// intent in place, which any build's startup (`workflow::resume_setups`)
/// can run, so a rollback never strands a thread (`recreate_intent`).
/// Holding this lock, cleanup writes the intent before the thread becomes
/// Preparing, and removes it only after the thread has left Preparing; the
/// intent I/O runs outside the store lock.
pub(crate) fn with_intent<T>(id: &str, work: impl FnOnce() -> T) -> T {
    let turn = INTENTS.lock().entry(id.to_owned()).or_default().clone();
    let result = {
        let _held = turn.lock();
        work()
    };
    let mut intents = INTENTS.lock();
    // Only the map and this writer hold it: no other writer waits.
    if std::sync::Arc::strong_count(&turn) == 2 {
        intents.remove(id);
    }
    result
}

/// Writes thread `id`'s setup intent: a temporary file renamed into place.
fn write_intent(state: &crate::app::State, id: &str, intent: &Value) -> Result<()> {
    let path = crate::workflow::intent_path(state, id);
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let written = fs_err::write(&temporary, serde_json::to_string_pretty(intent)?)
        .and_then(|()| {
            #[cfg(test)]
            MID_INTENT_WRITE.with(|hook| {
                if let Some(hook) = hook.borrow_mut().take() {
                    hook();
                }
            });
            fs_err::rename(&temporary, &path)
        })
        .context("Writing the worktree cleanup setup intent");
    if written.is_err() {
        let _ = fs_err::remove_file(&temporary);
    }
    written
}

/// Creates a fresh worktree where cleanup removed one, on its fresh branch.
/// It is also what a parked thread's intent says, for a build without
/// cleanup: there `setup_worktree` refuses a folder still in place, whole or
/// partly deleted, since it is not on the fresh branch, leaving a failed
/// setup to retry, dismiss or replace; and recreates one that is gone.
fn recreate_intent(removed: &RemovedWorktree) -> Value {
    json!({
        "requestId": Uuid::new_v4().to_string(),
        "cwd": removed.repository,
        "destination": removed.path,
        "branch": removed.branch,
    })
}

/// Removes thread `id`'s setup intent; call holding `with_intent`, once the
/// thread is no longer Preparing on it.
fn drop_intent(state: &crate::app::State, id: &str) {
    if let Err(error) = fs_err::remove_file(crate::workflow::intent_path(state, id))
        && error.kind() != std::io::ErrorKind::NotFound
    {
        error!(%error, thread = %id, "removing a worktree cleanup intent");
    }
}

fn recreating(removed: &RemovedWorktree) -> Setup {
    Setup {
        state: SetupState::Preparing,
        detail: format!("Creating worktree {}", removed.branch),
        reason: None,
    }
}

fn dormant(removed: &RemovedWorktree, failure: Option<&str>) -> Setup {
    let mut detail = format!(
        "Worktree cleanup removed this worktree after PR #{} merged. The next message, or Retry, creates a fresh one here on {} off the default branch.",
        removed.number, removed.branch
    );
    if let Some(failure) = failure {
        detail = format!("{detail} The last attempt failed: {failure}");
    }
    Setup {
        state: SetupState::Failed,
        detail,
        reason: None,
    }
}

/// The removal note of a thread worktree cleanup left dormant: its setup
/// is failed and nothing runs it, so it is idle and may be deleted.
pub(crate) fn dormant_note(thread: &Thread) -> Option<RemovedWorktree> {
    thread
        .worktree_removed
        .clone()
        .filter(|removed| !removed.removing)
        .filter(|_| {
            thread
                .setup
                .as_ref()
                .is_some_and(|setup| setup.state == SetupState::Failed)
        })
}

/// Sets one thread's setup and removal note when `expect` still holds for
/// it, reading it again under the store lock so other changes to it stay;
/// then journals `journal`, if given, and announces it. Returns the saved
/// thread, or `None` when `expect` no longer held.
fn update(
    core: &Core,
    id: &str,
    expect: impl FnOnce(&Thread) -> bool,
    setup: Option<Setup>,
    removed: Option<RemovedWorktree>,
    journal: Option<(&str, &Value)>,
) -> Result<Option<Thread>> {
    let thread = {
        let store = core.state.store.lock();
        let mut thread = store.thread(id)?;
        if thread.deleted || !expect(&thread) {
            return Ok(None);
        }
        thread.setup = setup;
        thread.worktree_removed = removed;
        store.save_thread(&thread)?;
        thread
    };
    record(core, id, journal);
    publish(core, std::slice::from_ref(&thread));
    Ok(Some(thread))
}

/// Journals a cleanup step. A failure only logs: the state it records is
/// saved, and what follows from it must still run.
fn record(core: &Core, id: &str, journal: Option<(&str, &Value)>) {
    let Some((text, data)) = journal else {
        return;
    };
    if let Err(error) = core
        .state
        .store
        .lock()
        .journal(id, "worktree", text, data.clone())
    {
        error!(error = format!("{error:#}"), thread = %id, "journaling worktree cleanup");
    }
}

/// Whether `thread` is still parked on a removal.
fn parked(thread: &Thread) -> bool {
    thread
        .worktree_removed
        .as_ref()
        .is_some_and(|removed| removed.removing)
}

/// Claims a dormant thread's recreation: its recreation intent goes in
/// place first, then under the store lock the thread becomes Preparing, so
/// a concurrent retry or delivery sees it running and claims nothing. A
/// claim that fails or finds the thread changed or deleted removes its
/// intent. Returns the claimed thread, or `None` when it is not dormant.
pub(crate) fn claim(core: &Core, id: &str) -> Result<Option<Thread>> {
    with_intent(id, || {
        let thread = core.state.store.lock().thread(id)?;
        let Some(removed) = dormant_note(&thread).filter(|_| !thread.deleted) else {
            return Ok(None);
        };
        write_intent(&core.state, id, &recreate_intent(&removed))?;
        let claimed = update(
            core,
            id,
            |thread| dormant_note(thread).as_ref() == Some(&removed),
            Some(recreating(&removed)),
            Some(removed.clone()),
            None,
        );
        if !matches!(claimed, Ok(Some(_))) {
            drop_intent(&core.state, id);
        }
        claimed
    })
}

/// Starts the setup worker of a claimed recreation. If it cannot start, the
/// thread goes back to dormant with the failure, then its intent goes, so
/// it never stays Preparing with no worker and a restart does not recreate
/// it.
pub(crate) fn start_recreation(core: &Core, id: &str) -> Result<()> {
    let folder = core
        .state
        .store
        .lock()
        .thread(id)?
        .worktree_removed
        .map(|removed| removed.path);
    if let Some(folder) = folder
        && let Some(held) = HELD.lock().get_mut(&folder)
    {
        held.push(id.to_owned());
        return Ok(());
    }
    let Err(error) = crate::workflow::spawn_setup(core.clone(), id.to_owned()) else {
        return Ok(());
    };
    with_intent(id, || -> Result<()> {
        let Some(removed) = core.state.store.lock().thread(id)?.worktree_removed else {
            return Ok(());
        };
        let failure = format!("{error:#}");
        let settled = update(
            core,
            id,
            |thread| thread.setup == Some(recreating(&removed)),
            Some(dormant(&removed, Some(&failure))),
            Some(removed.clone()),
            None,
        )?;
        if settled.is_some() {
            drop_intent(&core.state, id);
        }
        Ok(())
    })?;
    Err(error.context("Recreating the worktree worktree cleanup removed"))
}

/// Whether a peer event or answer waits for a thread whose worktree
/// cleanup removed: its wake recreates the worktree first
/// (`Agent::wake_peer`), and the setup's completion wakes it again.
pub(crate) fn dormant_with_mail(store: &Store, id: &str) -> Result<bool> {
    let thread = store.thread(id)?;
    Ok(dormant_note(&thread).is_some()
        && (store.has_pending_peers(id)? || store.has_pending_answers(id)?))
}

/// Delivers what waited on a thread while its worktree cleanup held it:
/// a peer event or answer refused while its setup was Preparing.
fn wake(core: &Core, id: &str) {
    #[cfg(test)]
    {
        WOKEN.with(|woken| woken.borrow_mut().push(id.to_owned()));
    }
    #[cfg(not(test))]
    if let Err(error) = core.state.agent.wake_peer(core, id) {
        crate::errors::internal(
            core,
            Some(id),
            "Delivering peer events after worktree cleanup",
            &error,
        );
    }
    #[cfg(test)]
    let _ = core;
}

/// The ids of the threads this host owns bound to a folder in `path`.
fn bound_to(store: &Store, path: &str) -> Result<Vec<String>> {
    let rows = crate::store::rows(
        &store.conn,
        "SELECT body FROM threads WHERE json_extract(body,'$.cwd')=?1 OR substr(json_extract(body,'$.cwd'),1,length(?1)+1)=?1||'/'",
        [path],
    )?;
    let mut ids = Vec::new();
    for row in rows {
        let thread: Thread = serde_json::from_value(row)?;
        if !thread.deleted && thread.remote.is_none() && store.owns(&thread) {
            ids.push(thread.id);
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

#[cfg(test)]
pub(crate) fn bound_ids(core: &Core, path: &Path) -> Result<Vec<String>> {
    bound_to(&core.state.store.lock(), &path.to_string_lossy())
}

/// Announces thread states to the windows; a failure only logs, since the
/// states are saved and nothing waits on the announcement.
pub(crate) fn publish(core: &Core, threads: &[Thread]) {
    if let Err(error) = crate::warps::emit_threads(core, threads) {
        error!(%error, "publishing worktree cleanup thread states");
    }
}

/// Whether `path` is still a whole linked worktree: Git knows it, and
/// nothing tracked in it is missing or changed. A removal Git stopped part
/// way, as on a file it could not delete, fails this.
async fn intact(path: &str) -> bool {
    // One operation: its git commands share one reading.
    let operation = Operation::new();
    if linked_worktree(&operation, path)
        .await
        .map(|(top, _)| top)
        .as_deref()
        != Some(path)
    {
        return false;
    }
    crate::git::run_inspect(
        &Machine,
        &operation,
        path,
        &[
            "-c",
            "status.showUntrackedFiles=normal",
            "status",
            "--porcelain",
        ],
    )
    .await
    .is_ok_and(|status| status.trim().is_empty())
}

fn broken(path: &str, failure: &str) -> Setup {
    Setup {
        state: SetupState::Failed,
        detail: format!(
            "Worktree cleanup could not finish removing {path} ({failure}), so it may be missing files. Remove the folder, or choose another folder for this thread."
        ),
        reason: None,
    }
}

/// Whether the sweep may still park `thread`: on the workspace it read,
/// owned, idle, and with no turn since.
fn parkable(store: &Store, thread: &Thread, read: &Bound, pr: &MergedPr) -> Result<()> {
    if thread.cwd != read.thread.cwd || thread.deleted || !store.owns(thread) {
        bail!("A thread changed its workspace during the sweep");
    }
    if let Some(reason) = busy(store, thread)? {
        bail!("PR #{} merged, but {reason}", pr.number);
    }
    if last_turn(store, &thread.id)? != read.last_turn {
        bail!("A thread started a turn during the sweep");
    }
    Ok(())
}

/// Parks `ids` one at a time, each with its recreation intent in place first,
/// returning, on a refusal, why and the threads it had parked, for the
/// caller to give back once the fence is down.
/// under its intent lock, and each checked idle under one short hold of
/// the store lock. A refusal unparks the threads already parked and says
/// why.
fn park(
    core: &Core,
    group: &Group,
    pr: &MergedPr,
    removed: &RemovedWorktree,
    ids: &[String],
) -> Result<Option<(String, Vec<String>)>> {
    let removing = Setup {
        state: SetupState::Preparing,
        detail: format!("Removing the worktree; PR #{} merged", pr.number),
        reason: None,
    };
    let mut parked: Vec<String> = Vec::new();
    let mut refusal = None;
    for id in ids {
        let Some(read) = group.threads.iter().find(|bound| bound.thread.id == *id) else {
            refusal = Some("A thread joined the worktree during the sweep".to_owned());
            break;
        };
        let step = with_intent(id, || -> Result<Thread> {
            // A setup under way has an intent of its own: check before
            // writing this one.
            {
                let store = core.state.store.lock();
                parkable(&store, &store.thread(id)?, read, pr)?;
            }
            write_intent(&core.state, id, &recreate_intent(removed))?;
            let parked = (|| -> Result<Thread> {
                let store = core.state.store.lock();
                let mut thread = store.thread(id)?;
                parkable(&store, &thread, read, pr)?;
                thread.worktree_removed = Some(RemovedWorktree {
                    removing: true,
                    previous: dormant_note(&thread).map(Box::new),
                    ..removed.clone()
                });
                thread.setup = Some(removing.clone());
                store.save_thread(&thread)?;
                Ok(thread)
            })();
            if parked.is_err() {
                drop_intent(&core.state, id);
            }
            parked
        });
        match step {
            Ok(thread) => {
                parked.push(id.clone());
                publish(core, std::slice::from_ref(&thread));
                #[cfg(test)]
                AFTER_FIRST_PARKED.with(|hook| {
                    if let Some(hook) = hook.borrow_mut().take() {
                        hook();
                    }
                });
            }
            Err(error) => {
                refusal = Some(format!("{error:#}"));
                break;
            }
        }
    }
    let Some(refusal) = refusal else {
        return Ok(None);
    };
    Ok(Some((refusal, parked)))
}

/// Settles each of `ids` that is still parked by this removal, under its
/// intent lock: `next` gives its new setup and note, saved before the
/// intent goes. Returns the settled threads.
fn settle(
    core: &Core,
    ids: &[String],
    mut next: impl FnMut(&Thread) -> (Option<Setup>, Option<RemovedWorktree>),
) -> Result<Vec<String>> {
    let mut settled = Vec::new();
    for id in ids {
        let done = with_intent(id, || -> Result<bool> {
            let thread = core.state.store.lock().thread(id)?;
            if !parked(&thread) {
                return Ok(false);
            }
            let (setup, removed) = next(&thread);
            if update(core, id, parked, setup, removed, None)?.is_none() {
                return Ok(false);
            }
            drop_intent(&core.state, id);
            Ok(true)
        });
        match done {
            Ok(true) => settled.push(id.clone()),
            Ok(false) => {}
            Err(error) => {
                error!(error = format!("{error:#}"), thread = %id, "settling a thread worktree cleanup parked")
            }
        }
    }
    Ok(settled)
}

/// Whether a peer event, an answer or a queued message in an open queue
/// waits on a parked thread, or a turn or delivery is under way on it.
fn work_waiting(store: &Store, thread: &Thread) -> Result<bool> {
    Ok(thread.status.busy()
        || thread.active_turn
        || store.has_pending_peers(&thread.id)?
        || store.has_pending_answers(&thread.id)?
        || (!thread.queue_paused && !store.queued(Some(&thread.id))?.is_empty()))
}

/// Records on each thread still parked whether its removal has begun
/// deleting the folder, a few threads per hold of the store lock. Startup
/// recovery gives a folder whose removal never began deleting back to its
/// threads as it is, however their work changed it (`recover`).
fn mark_deleting(core: &Core, ids: &[String], deleting: bool) -> Result<()> {
    for chunk in ids.chunks(8) {
        let store = core.state.store.lock();
        for id in chunk {
            let mut thread = store.thread(id)?;
            let Some(note) = thread.worktree_removed.as_mut() else {
                continue;
            };
            if !note.removing || note.deleting == deleting {
                continue;
            }
            note.deleting = deleting;
            store.save_thread(&thread)?;
        }
    }
    Ok(())
}

/// Settles one parked thread once its removal is over: ready when `note` is
/// `None`, else dormant on `note`, or, when work waits on it (as a delivery
/// waiting for its workspace), claimed at once for the recreation `note`
/// describes. The note's intent goes in place first, and the check and the
/// save happen in one hold of the store lock, so work that comes in after
/// finds the thread dormant and its wake recreates the worktree. A failed
/// write still settles it, dormant with the failure. Returns whether it was
/// claimed, or `None` when it was no longer parked.
fn give_back(
    core: &Core,
    id: &str,
    note: Option<&RemovedWorktree>,
    journal: Option<(&str, &Value)>,
) -> Result<Option<bool>> {
    with_intent(id, || {
        if !parked(&core.state.store.lock().thread(id)?) {
            return Ok(None);
        }
        let written = match note {
            Some(note) => write_intent(&core.state, id, &recreate_intent(note))
                .map_err(|error| format!("{error:#}")),
            None => Ok(()),
        };
        let settled = {
            let store = core.state.store.lock();
            let mut thread = store.thread(id)?;
            if thread.deleted || !parked(&thread) {
                None
            } else {
                let claimed = note.is_some() && written.is_ok() && work_waiting(&store, &thread)?;
                (thread.setup, thread.worktree_removed) = match note {
                    Some(note) if claimed => (Some(recreating(note)), Some(note.clone())),
                    Some(note) => (
                        Some(dormant(note, written.as_ref().err().map(String::as_str))),
                        Some(note.clone()),
                    ),
                    None => (None, None),
                };
                store.save_thread(&thread)?;
                Some((thread, claimed))
            }
        };
        let Some((thread, claimed)) = settled else {
            drop_intent(&core.state, id);
            return Ok(None);
        };
        if !claimed {
            drop_intent(&core.state, id);
        }
        record(core, id, journal);
        publish(core, std::slice::from_ref(&thread));
        Ok(Some(claimed))
    })
}

/// Returns parked threads to their worktree. Returns the ones given back,
/// whose waiting work the caller delivers after lifting the fence
/// (`resume_all`), and the ones claimed for a recreation, which the caller
/// starts then (`start_recreation`).
fn unpark(core: &Core, ids: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    // The folder stays: recorded before any thread can work in it, so a
    // startup after a crash gives it back as it is.
    mark_deleting(core, ids, false)?;
    let mut given_back = Vec::new();
    let mut claimed = Vec::new();
    for id in ids {
        // A thread an earlier cleanup had left dormant goes back to that.
        let previous = core
            .state
            .store
            .lock()
            .thread(id)?
            .worktree_removed
            .and_then(|removed| removed.previous)
            .map(|previous| *previous);
        match give_back(core, id, previous.as_ref(), None) {
            Ok(Some(true)) => claimed.push(id.clone()),
            Ok(Some(false)) => given_back.push(id.clone()),
            Ok(None) => {}
            Err(error) => {
                error!(error = format!("{error:#}"), thread = %id, "giving back a thread worktree cleanup parked")
            }
        }
    }
    Ok((given_back, claimed))
}

/// Starts the recreations a removal claimed, once its fence is down.
fn start_all(core: &Core, ids: &[String]) {
    for id in ids {
        if let Err(error) = start_recreation(core, id) {
            crate::errors::report(core, Some(id), &format!("{error:#}"));
        }
    }
}

/// Delivers what waited on threads a removal gave back, once its fence is
/// down: a recreation that work starts may bind into the folder.
fn resume_all(core: &Core, ids: &[String]) {
    for id in ids {
        if let Err(error) = resume(core, id) {
            crate::errors::report(core, Some(id), &format!("{error:#}"));
        }
    }
}

/// Leaves threads on a checkout a failed removal broke with a failed setup
/// that says so.
fn fail(core: &Core, path: &str, failure: &str, ids: &[String]) -> Result<()> {
    settle(core, ids, |_| (Some(broken(path, failure)), None))?;
    Ok(())
}

/// Settles the parked threads once the worktree is gone (`give_back`): each
/// dormant, or claimed for recreation at once when work waits on it.
/// Returns the claimed ones.
fn finish(
    core: &Core,
    pr: &MergedPr,
    removed: &RemovedWorktree,
    old: &str,
    ids: &[String],
) -> Result<Vec<String>> {
    let text = format!(
        "Worktree cleanup removed {} after PR #{} merged; the next turn recreates it on {} off the default branch",
        removed.path, pr.number, removed.branch
    );
    let data = json!({"path": removed.path, "branch": old, "pullRequest": pr.url, "fresh": removed.branch});
    let mut claimed = Vec::new();
    for id in ids {
        match give_back(core, id, Some(removed), Some((text.as_str(), &data))) {
            Ok(Some(true)) => claimed.push(id.clone()),
            Ok(_) => {}
            Err(error) => {
                error!(error = format!("{error:#}"), thread = %id, "settling a thread whose worktree cleanup removed")
            }
        }
        #[cfg(test)]
        AFTER_FIRST_SETTLED.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook(id);
            }
        });
    }
    Ok(claimed)
}

/// Removes `group`'s worktree, proven merged at `head`.
///
/// It fences the path, then checks under the store lock that the threads
/// bound to it are exactly the group, and parks them one at a time, each
/// checked idle (`park`). Then, outside the lock, it checks the setting,
/// the branch, `HEAD` and the files once more and removes the worktree.
/// Last it leaves each thread dormant, or recreating at once when work
/// came in meanwhile, or back on a worktree that stayed. Returns why it
/// kept the worktree, if it did.
async fn remove(
    core: &Core,
    settings: WorktreeCleanup,
    group: &Group,
    pr: &MergedPr,
    head: &str,
) -> Result<Option<String>> {
    let old = group.branch.clone().context("Worktree has no branch")?;
    let naming = NAMING.lock().await;
    // Names already promised are taken too: by other removals' notes, and by
    // every setup intent still outstanding, which outlives a note a failed
    // recreation clears. Read in the order a promise lives (note, intent,
    // branch), so one that becomes a branch meanwhile is seen as one or the
    // other.
    let mut promised: std::collections::BTreeSet<String> = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .filter_map(|thread| thread.worktree_removed)
        .filter(|note| note.repository == group.primary)
        .flat_map(|note| {
            let previous = note.previous.map(|previous| previous.branch);
            std::iter::once(note.branch).chain(previous)
        })
        .collect();
    promised.extend(intended_branches(&core.state)?);
    let branches = crate::git::run_inspect(
        &Machine,
        &Operation::new(),
        &group.primary,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
    )
    .await?;
    let removed = RemovedWorktree {
        pull_request: pr.url.clone(),
        number: pr.number,
        branch: next_branch(&old, |name| {
            promised.contains(name) || branches.lines().any(|line| line == name)
        }),
        path: group.path.clone(),
        repository: group.primary.clone(),
        removing: false,
        deleting: false,
        previous: None,
    };
    // Before reading who is bound: a binder either committed already and
    // is read here, or meets the fence.
    let fence = Fence::raise(&group.path);
    let mut ids: Vec<String> = group
        .threads
        .iter()
        .map(|bound| bound.thread.id.clone())
        .collect();
    ids.sort_unstable();
    if bound_to(&core.state.store.lock(), &group.path)? != ids {
        return Ok(Some(
            "The threads using it changed during the sweep".to_owned(),
        ));
    }
    let parked = park(core, group, pr, &removed, &ids);
    drop(naming);
    if let Some((refusal, parked)) = parked? {
        // Held until every thread is given back (`HELD`).
        hold_folder(&group.path);
        drop(fence);
        let unparked = unpark(core, &parked);
        let held = release_folder(&group.path);
        let (given_back, claimed) = unparked?;
        start_all(core, &claimed);
        start_all(core, &held);
        resume_all(core, &given_back);
        return Ok(Some(refusal));
    }
    #[cfg(test)]
    BEFORE_LAST_LOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    // The last look and the removal hold the folder's setup turn, so no
    // setup creates or adopts a worktree there meanwhile.
    let outcome = crate::workflow::at_destination(&group.path, async {
        // One operation, begun once the folder's setup turn is held: the
        // last look and the removal share one reading.
        let operation = Operation::new();
        // The last look before deleting: a turned-off or stricter setting, a
        // new branch or commit, or a new file keeps the worktree.
        if core.state.config.lock().worktree_cleanup != settings {
            return Ok(Some("The setting changed during the sweep".to_owned()));
        }
        let branch = crate::git::run_inspect(
            &Machine,
            &operation,
            &group.path,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
        )
        .await
        .ok();
        let now =
            crate::git::run_inspect(&Machine, &operation, &group.path, &["rev-parse", "HEAD"])
                .await?;
        if branch.as_deref() != Some(old.as_str()) || now != head {
            return Ok(Some(
                "Its branch or HEAD changed during the sweep".to_owned(),
            ));
        }
        if let Some(reason) = local_changes(&operation, &group.path, settings.keep).await? {
            return Ok(Some(reason));
        }
        mark_deleting(core, &ids, true)?;
        let removal = Machine
            .run_within(
                &operation,
                REMOVE_LIMIT,
                "git",
                &group.primary,
                &["worktree", "remove", "--", &group.path],
            )
            .await;
        match removal {
            Ok(_) => Ok(None),
            // Git deleted the folder but failed after, as in pruning its
            // records: the worktree is gone all the same.
            Err(_) if !Path::new(&group.path).exists() => Ok(None),
            Err(error) => Err(error),
        }
    })
    .await;
    // A failed removal may have deleted part of the checkout before Git
    // stopped; only a whole one goes back to its threads.
    let whole = match &outcome {
        Err(_) => intact(&group.path).await,
        Ok(_) => true,
    };
    // Recreations wait until every thread is settled (`HELD`), so no
    // thread's work changes the folder while a sibling is still parked.
    hold_folder(&group.path);
    // Down before any thread is settled, since a settled thread can be
    // claimed for a recreation at once, which binds into the folder: the
    // worktree is gone, or stays as it was, or is broken, and in none of
    // these does a binding meet a folder being deleted.
    drop(fence);
    // The threads claimed for recreation, and the ones given back.
    let settled = match &outcome {
        Ok(None) => finish(core, pr, &removed, &old, &ids).map(|claimed| (claimed, Vec::new())),
        Err(error) if !whole => {
            fail(core, &group.path, &format!("{error:#}"), &ids).map(|()| (Vec::new(), Vec::new()))
        }
        Ok(Some(_)) | Err(_) => {
            unpark(core, &ids).map(|(given_back, claimed)| (claimed, given_back))
        }
    };
    let held = release_folder(&group.path);
    start_all(core, &held);
    let (claimed, unparked) = settled?;
    #[cfg(test)]
    if !unparked.is_empty() {
        AFTER_GIVEN_BACK.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
    }
    start_all(core, &claimed);
    resume_all(core, &unparked);
    outcome
}

/// What a startup finds where a removal was under way.
#[derive(Clone)]
enum Folder {
    /// The worktree on this branch, as its threads left it: the removal
    /// never began deleting it, or left it intact.
    Whole(String),
    /// A worktree of the same repository on the removal's fresh branch whose
    /// checkout finished: a thread already recreated it, and may have
    /// changed it since.
    Recreated,
    /// Something else, as a checkout Git stopped removing part way.
    Partial,
    Gone,
}

/// What is at a removal's folder; `began` says whether the removal began
/// deleting it. One that never began is the worktree as its threads left
/// it, changed or not.
async fn look(removed: &RemovedWorktree, began: bool) -> Folder {
    // One operation: its git commands share one reading.
    let operation = Operation::new();
    let path = &removed.path;
    if linked_worktree(&operation, path).await == Some((path.clone(), removed.repository.clone())) {
        let branch = crate::git::run_inspect(
            &Machine,
            &operation,
            path,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
        )
        .await
        .unwrap_or_default();
        if !began {
            return Folder::Whole(branch);
        }
        // On the fresh branch, but only whole once its checkout finished.
        if branch == removed.branch
            && crate::workflow::checked_out(&Machine, &operation, path).await
        {
            return Folder::Recreated;
        }
        if intact(path).await {
            return Folder::Whole(branch);
        }
    }
    if Path::new(path).exists() {
        Folder::Partial
    } else {
        Folder::Gone
    }
}

/// Starts River Pilot's worktree work after a restart, in an order that lets no
/// work run on a folder recovery still has to look at: first it settles the
/// threads a removal left parked (`recover`), then it resumes workspace
/// setups, among them recreations claimed before the restart or by
/// recovery (`workflow::resume_setups`), and releases the ones work claimed
/// meanwhile (`hold`), and only then delivers what waited (`resume_after`).
pub(crate) async fn startup(core: &Core) -> Result<()> {
    let recovered = recover(core).await;
    let (folders, fences) = STARTING
        .lock()
        .remove(&core.state.root)
        .map(|starting| (starting.folders, starting.fences))
        .unwrap_or_default();
    // Settled: threads may bind into those folders again.
    drop(fences);
    let setups = crate::workflow::resume_setups(core);
    // The recreations work claimed meanwhile start now, but none twice.
    let held: Vec<String> = folders
        .iter()
        .flat_map(|folder| release_folder(folder))
        .collect();
    let restarted = setups.as_deref().unwrap_or(&[]);
    for id in held.iter().filter(|id| !restarted.contains(id)) {
        if let Err(error) = start_recreation(core, id) {
            crate::errors::report(core, Some(id), &format!("{error:#}"));
        }
    }
    let resumed = resume_after(core, recovered.as_deref().unwrap_or(&[]));
    recovered.context("Recovering interrupted worktree cleanups")?;
    setups.context("Resuming worktree setups")?;
    resumed
}

/// Settles threads a removal left parked when River Pilot stopped part way, each
/// as the folder now is: back to a worktree still whole, or recreated by a
/// sibling, when the thread's folder is in it; dormant, or claimed for its
/// recreation when work waits (`give_back`), when its folder is gone; failed
/// when Git stopped part way through the removal. Every folder is looked at
/// before any thread is settled. Returns the threads it settled, whose work
/// `resume_after` delivers once setups have resumed.
pub(crate) async fn recover(core: &Core) -> Result<Vec<String>> {
    // No sweep's `finish` settles threads meanwhile.
    let _sweeping = SWEEPING.lock().await;
    let parked: Vec<Thread> = {
        let store = core.state.store.lock();
        store
            .threads()?
            .into_iter()
            .filter(|thread| store.owns(thread) && !thread.deleted && parked(thread))
            .collect()
    };
    #[cfg(test)]
    BEFORE_RECOVERY_LOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    // A folder's removal began deleting only if every thread parked there
    // says so: marking is the last step before Git deletes anything.
    let mut deleting: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for thread in &parked {
        if let Some(note) = &thread.worktree_removed {
            *deleting.entry(note.path.clone()).or_insert(true) &= note.deleting;
        }
    }
    let parked_paths: std::collections::HashMap<String, String> = parked
        .iter()
        .filter_map(|thread| {
            let note = thread.worktree_removed.as_ref()?;
            Some((thread.id.clone(), note.path.clone()))
        })
        .collect();
    let mut folders: std::collections::HashMap<String, Folder> = std::collections::HashMap::new();
    // Each thread's note to go back to (`None` for ready), or the folder a
    // removal left broken.
    let mut decided: Vec<(String, std::result::Result<Option<RemovedWorktree>, String>)> =
        Vec::new();
    for thread in parked {
        let Some(note) = thread.worktree_removed.clone() else {
            continue;
        };
        let previous = note.previous.clone().map(|previous| *previous);
        let removed = RemovedWorktree {
            removing: false,
            deleting: false,
            previous: None,
            ..note
        };
        let folder = match folders.get(&removed.path) {
            Some(folder) => folder.clone(),
            None => {
                // Under the folder's setup turn, so a setup someone starts
                // meanwhile is never seen half made.
                let began = deleting.get(&removed.path).copied().unwrap_or(true);
                let folder =
                    crate::workflow::at_destination(&removed.path, look(&removed, began)).await;
                folders.insert(removed.path.clone(), folder.clone());
                folder
            }
        };
        let here = Path::new(&thread.cwd).is_dir();
        let decision = match folder {
            // The removal never happened: back to what it was.
            Folder::Whole(_) if previous.is_some() => Ok(previous),
            Folder::Whole(_) | Folder::Recreated if here => Ok(None),
            // Its folder is not in the worktree there now: dormant on the
            // worktree's branch, so Retry takes the worktree as it is.
            Folder::Whole(branch) => Ok(Some(RemovedWorktree {
                branch,
                ..removed.clone()
            })),
            Folder::Recreated | Folder::Gone => Ok(Some(removed.clone())),
            Folder::Partial => Err(removed.path.clone()),
        };
        decided.push((thread.id, decision));
    }
    // Folders that stay are recorded as such before any thread can work in
    // them, so a startup after a crash gives them back as they are.
    let staying: Vec<String> = decided
        .iter()
        .filter(|(id, _)| {
            parked_paths
                .get(id)
                .and_then(|path| folders.get(path))
                .is_some_and(|folder| matches!(folder, Folder::Whole(_) | Folder::Recreated))
        })
        .map(|(id, _)| id.clone())
        .collect();
    mark_deleting(core, &staying, false)?;
    let mut settled = Vec::new();
    for (id, decision) in decided {
        match decision {
            // A claimed one is Preparing on its intent, which
            // `workflow::resume_setups` runs; its queued messages are
            // delivered after, and wait for it.
            Ok(note) => match give_back(core, &id, note.as_ref(), None) {
                Ok(Some(_)) => settled.push(id),
                Ok(None) => {}
                Err(error) => {
                    error!(error = format!("{error:#}"), thread = %id, "recovering a thread worktree cleanup parked")
                }
            },
            Err(path) => {
                settled.extend(settle(core, std::slice::from_ref(&id), |_| {
                    (
                        Some(broken(&path, "River Pilot stopped during the removal")),
                        None,
                    )
                })?);
            }
        }
    }
    Ok(settled)
}

/// Delivers, once setups have resumed, what waited on the threads recovery
/// settled and on any dormant thread with work, as River Pilot leaves one it
/// stopped while claiming a recreation for: the startup's resume dropped its
/// intent. Idle dormant threads stay as they are.
fn resume_after(core: &Core, settled: &[String]) -> Result<()> {
    let waiting: Vec<String> = {
        let store = core.state.store.lock();
        let mut waiting = Vec::new();
        for thread in store.threads()? {
            if !store.owns(&thread)
                || thread.deleted
                || dormant_note(&thread).is_none()
                || settled.contains(&thread.id)
            {
                continue;
            }
            if dormant_with_mail(&store, &thread.id)?
                || (!thread.queue_paused && !store.queued(Some(&thread.id))?.is_empty())
            {
                waiting.push(thread.id);
            }
        }
        waiting
    };
    for id in settled.iter().chain(&waiting) {
        resume(core, id)?;
    }
    Ok(())
}

/// Continues what waited on a thread cleanup settled: a dormant one with a
/// peer event or answer recreates its worktree, whose setup then wakes it;
/// any other is woken. Queued messages are delivered unless the queue is
/// paused; their delivery recreates a removed worktree itself
/// (`workflow::retry_failed_setup`) and waits for it.
fn resume(core: &Core, id: &str) -> Result<()> {
    let epochs = core.state.agent.epochs(id);
    let (mail, queued) = {
        let store = core.state.store.lock();
        (
            dormant_with_mail(&store, id)?,
            !store.thread(id)?.queue_paused && !store.queued(Some(id))?.is_empty(),
        )
    };
    if mail {
        crate::workflow::retry_failed_setup(core, id)?;
    } else {
        wake(core, id);
    }
    if queued {
        deliver_queue(core, id, epochs);
    }
    Ok(())
}

/// Delivers a thread's queued messages, as a turn's end does.
fn deliver_queue(core: &Core, id: &str, epochs: crate::agent::Epochs) {
    #[cfg(test)]
    {
        DELIVERED.with(|delivered| delivered.borrow_mut().push(id.to_owned()));
        let _ = (core, epochs);
    }
    #[cfg(not(test))]
    crate::queue::advance(core, id, None, crate::queue::Delivery::Queue, epochs);
}
