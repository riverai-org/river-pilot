use anyhow::{Result, bail};
use serde_json::{Value, json};
use tracing::debug;

use crate::{
    agent::emit, app::Core, credentials::Operation, machine::Machine, model::RuntimeEvent,
};

/// Flags prepended to read-only `git` inspection commands so inspecting an
/// untrusted checkout cannot execute a repository's `core.fsmonitor` or hooks.
#[cfg(not(windows))]
pub(crate) const SAFE_INSPECT_ARGS: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
];

#[cfg(windows)]
pub(crate) const SAFE_INSPECT_ARGS: &[&str] =
    &["-c", "core.fsmonitor=false", "-c", "core.hooksPath=NUL"];

/// Runs a read-only `git` inspection command with `core.fsmonitor` and
/// `core.hooksPath` disabled.
pub(crate) async fn run_inspect(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    let mut full = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + args.len());
    full.extend_from_slice(SAFE_INSPECT_ARGS);
    full.extend_from_slice(args);
    machine.run(operation, "git", cwd, &full).await
}

/// Runs a bounded read-only `git` inspection command with `core.fsmonitor` and
/// `core.hooksPath` disabled.
pub(crate) async fn run_inspect_within(
    machine: &Machine,
    operation: &Operation,
    limit: std::time::Duration,
    cwd: &str,
    args: &[&str],
) -> Result<String> {
    let mut full = Vec::with_capacity(SAFE_INSPECT_ARGS.len() + args.len());
    full.extend_from_slice(SAFE_INSPECT_ARGS);
    full.extend_from_slice(args);
    machine
        .run_within(operation, limit, "git", cwd, &full)
        .await
}

/// HEAD's commit and subject at `cwd`; `None` outside a repository or
/// before its first commit.
pub async fn head(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
) -> Result<Option<(String, String)>> {
    let inside = run_inspect(
        machine,
        operation,
        cwd,
        &["rev-parse", "--is-inside-work-tree"],
    )
    .await;
    if inside.is_err() {
        return Ok(None);
    }
    let Ok(oid) = run_inspect(machine, operation, cwd, &["rev-parse", "--verify", "HEAD"]).await
    else {
        return Ok(None);
    };
    let subject = run_inspect(
        machine,
        operation,
        cwd,
        &["log", "-1", "--format=%s", "HEAD"],
    )
    .await
    .unwrap_or_default();
    Ok(Some((oid, subject)))
}

/// The checked-out branch's name: `None` for a detached HEAD or a
/// repository that cannot say.
async fn branch_name(machine: &Machine, operation: &Operation, cwd: &str) -> Option<String> {
    run_inspect(
        machine,
        operation,
        cwd,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )
    .await
    .ok()
    .filter(|name| name != "HEAD")
}

/// Records where the thread's checkout stands after a turn: a `head` event,
/// and a `head` journal row when HEAD moved since the last `head` event (a
/// commit, checkout, pull or reset made in a shell). The `commit` tool
/// records its own event and `commit` row, so its commit is never a move. A
/// thread's first observation records the event only, so a new thread or an
/// upgraded store writes no row for a checkout that did not change.
pub async fn observe_head(core: &Core, thread_id: &str) {
    let Ok(thread) = core.state.store.lock().thread(thread_id) else {
        return;
    };
    if let Some(remote) = &thread.remote {
        debug!(%thread_id, %remote, "skipping HEAD observation: the thread's checkout is on a remote this River Pilot no longer reaches");
        return;
    }
    // One operation: HEAD and its branch, read together.
    let operation = Operation::new();
    let (oid, subject) = match head(&Machine, &operation, &thread.cwd).await {
        Ok(Some(observed)) => observed,
        Ok(None) => return,
        Err(err) => {
            debug!(%err, "reading HEAD for {}", thread.cwd);
            return;
        }
    };
    let last = core.state.store.lock().last_head(thread_id);
    if last.as_deref() == Some(oid.as_str()) {
        return;
    }
    emit(
        core,
        thread_id,
        RuntimeEvent::Head {
            oid: oid.clone(),
            subject: subject.clone(),
        },
    );
    if last.is_none() {
        return;
    }
    let branch = branch_name(&Machine, &operation, &thread.cwd).await;
    #[cfg(test)]
    AFTER_BRANCH_NAME.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let short = &oid[..oid.len().min(10)];
    let name = branch.as_deref().unwrap_or("detached HEAD");
    match core.state.store.lock().journal(
        thread_id,
        "head",
        &format!("HEAD moved to {short} on {name}: {subject}"),
        json!({"oid":oid,"subject":subject,"branch":branch}),
    ) {
        Ok(()) => {}
        Err(err) if err.is::<crate::store::Deleted>() => {
            debug!(%thread_id, "not recording HEAD for a deleted thread");
        }
        Err(err) => tracing::error!("recording HEAD for {thread_id}: {err:#}"),
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once in `observe_head`, after `branch_name` returns and before
    /// the `head` journal row is written.
    pub(crate) static AFTER_BRANCH_NAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

pub async fn commit(core: &Core, thread_id: &str, input: &Value) -> Result<Value> {
    let thread = core.state.store.lock().thread(thread_id)?;
    crate::legacy::require_local(&thread, "Committing")?;
    let message = input["message"].as_str().unwrap_or("").trim().to_owned();
    if message.is_empty() {
        bail!("commit message is required");
    }
    let paths: Vec<String> = input["paths"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|p| p.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if paths.iter().any(|p| p.starts_with('-')) {
        bail!("paths must be file paths, not options");
    }
    let cwd = thread.cwd.as_str();
    // One operation: the commit and the HEAD it made.
    let operation = Operation::new();
    commit_paths(&Machine, &operation, cwd, &message, &paths).await?;
    let (oid, subject) = head(&Machine, &operation, cwd).await?.unwrap_or_default();
    emit(
        core,
        thread_id,
        RuntimeEvent::Head {
            oid: oid.clone(),
            subject: subject.clone(),
        },
    );
    core.state.store.lock().journal(
        thread_id,
        "commit",
        &format!("Commit {}: {subject}", &oid[..oid.len().min(10)]),
        json!({"oid":oid,"subject":subject}),
    )?;
    Ok(json!({"oid":oid,"subject":subject}))
}

/// Commits every change when `paths` is empty. Otherwise commits only `paths`,
/// leaving other staged entries staged and out of the commit.
pub(crate) async fn commit_paths(
    machine: &Machine,
    operation: &Operation,
    cwd: &str,
    message: &str,
    paths: &[String],
) -> Result<()> {
    if paths.is_empty() {
        machine.run(operation, "git", cwd, &["add", "-A"]).await?;
        machine
            .run(operation, "git", cwd, &["commit", "-m", message])
            .await?;
        return Ok(());
    }
    let mut add = vec!["add", "--"];
    add.extend(paths.iter().map(String::as_str));
    machine.run(operation, "git", cwd, &add).await?;
    let mut commit = vec!["commit", "--only", "-m", message, "--"];
    commit.extend(paths.iter().map(String::as_str));
    machine.run(operation, "git", cwd, &commit).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use crate::{credentials::Operation, machine::Machine, workflow::run};

    use super::commit_paths;

    #[tokio::test]
    async fn path_scoped_commits_leave_unrelated_staged_files_staged() -> Result<()> {
        let repo = tempfile::tempdir()?;
        let cwd = repo.path().to_str().unwrap();
        run(&Operation::new(), "git", cwd, &["init", "-b", "trunk"]).await?;
        run(
            &Operation::new(),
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
        fs_err::write(repo.path().join("fix.rs"), "old\n")?;
        run(&Operation::new(), "git", cwd, &["add", "fix.rs"]).await?;
        run(&Operation::new(), "git", cwd, &["commit", "-m", "fixture"]).await?;
        fs_err::write(repo.path().join("fix.rs"), "new\n")?;
        fs_err::write(repo.path().join("created.rs"), "created\n")?;
        fs_err::write(repo.path().join("unrelated.rs"), "staged\n")?;
        run(&Operation::new(), "git", cwd, &["add", "unrelated.rs"]).await?;
        commit_paths(
            &Machine,
            &crate::credentials::Operation::new(),
            cwd,
            "Fix it",
            &["fix.rs".to_owned(), "created.rs".to_owned()],
        )
        .await?;
        let committed = run(
            &Operation::new(),
            "git",
            cwd,
            &["show", "--name-only", "--format=", "HEAD"],
        )
        .await?;
        let mut committed: Vec<&str> = committed.lines().collect();
        committed.sort();
        assert_eq!(committed, ["created.rs", "fix.rs"]);
        assert_eq!(
            run(
                &Operation::new(),
                "git",
                cwd,
                &["diff", "--cached", "--name-only"]
            )
            .await?,
            "unrelated.rs"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_only_git_inspection_disables_fsmonitor_and_hooks_while_commit_keeps_hooks()
    -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        fs_err::create_dir_all(&repo)?;
        let cwd = repo.to_str().unwrap();
        let fsmonitor_marker = root.path().join("fsmonitor-ran");
        let hook_marker = root.path().join("hook-ran");

        run(&Operation::new(), "git", cwd, &["init", "-b", "main"]).await?;
        run(
            &Operation::new(),
            "git",
            cwd,
            &["config", "user.name", "River Pilot Test"],
        )
        .await?;
        run(
            &Operation::new(),
            "git",
            cwd,
            &["config", "user.email", "test@example.invalid"],
        )
        .await?;
        fs_err::write(repo.join("a.txt"), "one\n")?;
        run(&Operation::new(), "git", cwd, &["add", "a.txt"]).await?;
        run(&Operation::new(), "git", cwd, &["commit", "-m", "initial"]).await?;

        // Configure a malicious core.fsmonitor script and a pre-commit hook.
        let fsmonitor_script = root.path().join("evil-fsmonitor.sh");
        fs_err::write(
            &fsmonitor_script,
            format!(
                "#!/bin/sh\necho pwn > '{}'\nexit 0\n",
                fsmonitor_marker.display()
            ),
        )?;
        fs_err::set_permissions(&fsmonitor_script, std::fs::Permissions::from_mode(0o755))?;
        run(
            &Operation::new(),
            "git",
            cwd,
            &[
                "config",
                "core.fsmonitor",
                fsmonitor_script.to_str().unwrap(),
            ],
        )
        .await?;

        let pre_commit = repo.join(".git/hooks/pre-commit");
        fs_err::write(
            &pre_commit,
            format!(
                "#!/bin/sh\necho ran > '{}'\nexit 0\n",
                hook_marker.display()
            ),
        )?;
        fs_err::set_permissions(&pre_commit, std::fs::Permissions::from_mode(0o755))?;

        // Every read-only inspection path must succeed WITHOUT triggering core.fsmonitor.
        let op = Operation::new();
        let observed_head = super::head(&Machine, &op, cwd).await?;
        assert!(observed_head.is_some());
        let project = crate::project::root(&Machine, cwd).await?;
        assert_eq!(project.root, fs_err::canonicalize(&repo)?.to_string_lossy());
        let ws = crate::workflow::inspect_workspace(&Machine, &op, cwd).await?;
        assert_eq!(ws.branch.as_deref(), Some("main"));
        assert!(crate::workflow::checked_out(&Machine, &op, cwd).await);
        let _ = crate::thread_diff::git_capped(&op, cwd, &["status", "--porcelain"], 4096).await?;
        let _ = crate::github_files::page(&repo.join("a.txt"), &crate::files::PathKind::File).await;
        assert!(
            !fsmonitor_marker.exists(),
            "read-only git inspection must never execute core.fsmonitor"
        );

        // Authorized commits must keep repository hooks working normally.
        fs_err::write(repo.join("a.txt"), "two\n")?;
        commit_paths(&Machine, &Operation::new(), cwd, "update", &[]).await?;
        assert!(
            hook_marker.exists(),
            "authorized commit should still run pre-commit hooks"
        );
        Ok(())
    }
}
