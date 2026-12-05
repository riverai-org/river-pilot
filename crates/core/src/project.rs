use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::{
    app::Core,
    config::{WorktreeLocation, Worktrees, managed_worktree_directory},
    credentials::Operation,
    machine::Machine,
    model::Placement,
};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub root: String,
    pub name: String,
}

/// Non-retired threads whose workspace belongs to the project, in sidebar order.
pub fn threads_in(store: &crate::store::Store, project: &Project) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for thread in store.threads()? {
        if thread.placement == Placement::Retired {
            continue;
        }
        let row = crate::store::rows(
            &store.conn,
            "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
            [thread.id.as_str()],
        )?
        .pop()
        .filter(|row| row["remote"].is_null());
        let root = row.as_ref().and_then(|row| {
            row["repository"]
                .as_str()
                .and_then(primary_checkout)
                .or_else(|| row["cwd"].as_str().map(str::to_owned))
        });
        if root.as_deref() == Some(project.root.as_str()) {
            ids.push(thread.id);
        }
    }
    Ok(ids)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub primary: bool,
    pub owner: Option<String>,
}

pub async fn root(machine: &Machine, path: &str) -> Result<Project> {
    // One operation: its git commands share one reading.
    let operation = Operation::new();
    let directory = {
        let path = crate::machine::expand_home(path);
        let path = river_pilot_installer::ipc::strip_windows_verbatim(
            fs_err::canonicalize(&path).with_context(|| format!("opening {path}"))?,
        );
        let directory = if path.is_dir() {
            path
        } else {
            path.parent().context("path has no parent")?.to_path_buf()
        };
        directory.to_string_lossy().into_owned()
    };
    let root = match crate::git::run_inspect(
        machine,
        &operation,
        &directory,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    {
        Ok(common) => primary_checkout(&common).unwrap_or(directory),
        Err(error)
            if crate::workflow::command_says(&error, |said| {
                said.contains("not a git repository")
            }) =>
        {
            directory
        }
        Err(error) => return Err(error),
    };
    Ok(Project {
        name: Path::new(&root)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.clone()),
        root,
    })
}

pub fn primary_checkout(git_common_dir: &str) -> Option<String> {
    let common = PathBuf::from(git_common_dir);
    if common.file_name()? != ".git" {
        return None;
    }
    Some(common.parent()?.to_string_lossy().into_owned())
}

pub async fn worktrees(core: &Core, machine: &Machine, project: &str) -> Result<Vec<Worktree>> {
    let listing = crate::git::run_inspect(
        machine,
        &Operation::new(),
        project,
        &["worktree", "list", "--porcelain"],
    )
    .await?;
    let owners: Vec<(String, String)> = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .filter(|t| t.placement != Placement::Retired && t.remote.is_none())
        .map(|t| (t.cwd, t.title))
        .collect();
    let mut result = Vec::new();
    for block in listing.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let mut path = None;
        let mut branch = None;
        let mut head = None;
        let mut bare = false;
        for line in block.lines() {
            if let Some(value) = line.strip_prefix("worktree ") {
                path = Some(value.to_owned());
            } else if let Some(value) = line.strip_prefix("branch refs/heads/") {
                branch = Some(value.to_owned());
            } else if let Some(value) = line.strip_prefix("HEAD ") {
                head = Some(value.to_owned());
            } else if line == "bare" {
                bare = true;
            }
        }
        let Some(path) = path else { continue };
        if bare {
            continue;
        }
        let owner = owners
            .iter()
            .find(|(cwd, _)| cwd == &path)
            .map(|(_, title)| title.clone());
        result.push(Worktree {
            primary: result.is_empty(),
            path,
            branch,
            head,
            owner,
        });
    }
    if result.is_empty() {
        bail!("git worktree list returned nothing for {project}");
    }
    Ok(result)
}

pub fn known(core: &Core) -> Result<Vec<Project>> {
    let state = &core.state;
    let store = state.store.lock();
    let rows = crate::store::rows(
        &store.conn,
        "SELECT body FROM workspaces ORDER BY id DESC",
        [],
    )?;
    let mut projects: Vec<Project> = Vec::new();
    for row in rows.into_iter().filter(|row| row["remote"].is_null()) {
        let root = match row["repository"].as_str() {
            Some(common) => match primary_checkout(common) {
                Some(root) => root,
                None => continue,
            },
            None => match row["cwd"].as_str() {
                Some(cwd) => cwd.to_owned(),
                None => continue,
            },
        };
        if !Path::new(&root).is_dir() || projects.iter().any(|p| p.root == root) {
            continue;
        }
        projects.push(Project {
            name: Path::new(&root)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.clone()),
            root,
        });
    }
    Ok(projects)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Defaults {
    pub branch: String,
    pub destination: String,
}

pub fn defaults(project: &str, title: &str, settings: &Worktrees) -> Result<Defaults> {
    settings.validate()?;
    let slug = slug(title);
    let name = if slug.is_empty() { "thread" } else { &slug };
    let root = Path::new(project);
    let folder = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".to_owned());
    let parent = match settings.location {
        WorktreeLocation::Adjacent => root.parent().unwrap_or(root).to_path_buf(),
        WorktreeLocation::Managed => managed_worktree_directory()?,
        WorktreeLocation::Custom => PathBuf::from(settings.directory.trim()),
    };
    Ok(Defaults {
        branch: format!("{}{name}", settings.branch_prefix),
        destination: parent
            .join(format!("{folder}-{name}"))
            .to_string_lossy()
            .into_owned(),
    })
}

pub fn slug(title: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.trim_end_matches('-').to_owned()
}
