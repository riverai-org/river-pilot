//! The GitHub page that shows a path a chat names exactly as it is on disk,
//! so a click on the path opens it there; without one, the window opens the
//! copy on disk (`src/Markdown.tsx`).

use std::path::Path;

use crate::{credentials::Operation, files::PathKind, machine::Machine};

/// `https://github.com/owner/name` for a git remote URL on github.com, in
/// any of the forms git accepts; `None` for any other host.
pub fn repository(remote: &str) -> Option<String> {
    let rest = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| remote.strip_prefix(prefix))?
    .trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, name) = crate::github_commits::repository(rest).ok()?;
    Some(format!("https://github.com/{owner}/{name}"))
}

/// The GitHub page for `path`, a `kind` of path, at the first of these
/// commits on origin that has it as it is on disk: the pushed copy of the
/// checked-out branch, the branch's upstream there, then origin's default
/// branch. A file
/// must match byte for byte, so its line numbers mean the same there; a
/// directory or a path deleted from disk need only exist. `None` when the
/// path is in no repository on GitHub or no such commit has it.
pub async fn page(path: &Path, kind: &PathKind) -> Option<String> {
    // Git runs beside the path, so a path in another checkout gets that
    // checkout's repository.
    let mut directory = if *kind == PathKind::Directory {
        path
    } else {
        path.parent()?
    };
    while !directory.is_dir() {
        directory = directory.parent()?;
    }
    // One operation: its git commands share one reading.
    let operation = Operation::new();
    let operation = &operation;
    let git = |args: Vec<String>| async move {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        crate::git::run_inspect(&Machine, operation, directory.to_str()?, &args)
            .await
            .ok()
    };
    let args = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    // Compared as `credentials::repository` gives it, so an origin that
    // carries a token names its repository as a bare one does.
    let repository = repository(&crate::credentials::repository(
        &git(args(&["remote", "get-url", "origin"])).await?,
    )?)?;
    let prefix = git(args(&["rev-parse", "--show-prefix"])).await?;
    let relative = path.strip_prefix(directory).ok()?.to_str()?;
    let relative = format!("{prefix}{}", relative.replace('\\', "/"));
    let relative = relative.trim_end_matches('/');
    // The bytes on disk, unfiltered: a clean filter or line-ending
    // conversion could make a different file hash like the pushed one.
    let local = match kind {
        PathKind::File => {
            Some(git(args(&["hash-object", "--no-filters", "--", path.to_str()?])).await?)
        }
        _ => None,
    };
    let branch = git(args(&["symbolic-ref", "--quiet", "--short", "HEAD"])).await;
    // Only origin's branches are on the repository the page names; an
    // upstream that is a local branch or another remote's is not.
    let upstream = match git(args(&["rev-parse", "--symbolic-full-name", "@{upstream}"])).await {
        Some(upstream) => Some(upstream),
        None => match &branch {
            Some(branch) => configured_upstream(&git, branch).await,
            None => None,
        },
    }
    .filter(|upstream| upstream.starts_with("refs/remotes/origin/"));
    let candidates = [
        branch.map(|branch| format!("refs/remotes/origin/{branch}")),
        upstream,
        Some("refs/remotes/origin/HEAD".to_owned()),
    ];
    for candidate in candidates.into_iter().flatten() {
        let Some(commit) = git(args(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{candidate}^{{commit}}"),
        ]))
        .await
        else {
            continue;
        };
        let object = format!("{commit}:{relative}");
        let Some(id) = git(args(&["rev-parse", "--verify", "--quiet", &object])).await else {
            continue;
        };
        let Some(found) = git(args(&["cat-file", "-t", &id])).await else {
            continue;
        };
        if local.as_ref().is_some_and(|local| *local != id) {
            continue;
        }
        let view = match found.as_str() {
            "blob" => "blob",
            "tree" => "tree",
            _ => continue,
        };
        return Some(format!("{repository}/{view}/{commit}/{}", encode(relative)));
    }
    None
}

/// The remote-tracking ref of `branch`'s upstream as its config names it
/// (`branch.<b>.remote` and `.merge`), for when `@{upstream}` does not
/// resolve: a fork into a single-branch clone tracks its source branch in
/// config only, since origin's fetch mapping leaves that branch out, and
/// the fork fetched `origin/<branch>` itself
/// (`workflow::recreate_worktree`). Only origin's: another remote's is not
/// on the page's repository.
async fn configured_upstream<F, R>(git: &F, branch: &str) -> Option<String>
where
    F: Fn(Vec<String>) -> R,
    R: std::future::Future<Output = Option<String>>,
{
    let key = |key: &str| vec!["config".to_owned(), format!("branch.{branch}.{key}")];
    if git(key("remote")).await? != "origin" {
        return None;
    }
    let merge = git(key("merge")).await?;
    let name = merge.strip_prefix("refs/heads/")?;
    Some(format!("refs/remotes/origin/{name}"))
}

/// `path` with each segment percent-encoded, keeping its slashes.
fn encode(path: &str) -> String {
    path.split('/')
        .map(|segment| urlencoding::encode(segment).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}
