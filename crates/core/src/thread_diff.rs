//! What a thread changed in its checkout: each file's status, counts and
//! hunks against the point where its branch left the default branch. Read
//! only; the Changes tab shows it.

use std::{collections::HashMap, path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{app::Core, credentials::Operation, peers::Owner};

/// The most files one diff lists; the rest are counted out by `truncated`.
const MAX_FILES: usize = 300;
/// The most changed lines a file may have and still send its hunks.
const FILE_LINES: u64 = 2_000;
/// The most hunk text one file sends, in bytes.
const FILE_BYTES: usize = 256 << 10;
/// The most hunk text one diff sends, in bytes.
const TOTAL_BYTES: usize = 2 << 20;
/// Room past the text budget for a patch's headers before it is cut off.
const PATCH_SLACK: usize = 256 << 10;
/// How long one git command may take.
const LIMIT: Duration = Duration::from_secs(30);
/// The tree with no files, the base of a repository with no commit.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ThreadDiff {
    Ready {
        base: Base,
        files: Vec<FileDiff>,
        /// More than `MAX_FILES` files changed, and only the first are listed.
        truncated: bool,
    },
    Unavailable {
        reason: Unavailable,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unavailable {
    /// Another host owns the thread and is not linked now.
    OwnerOffline,
    /// The owner's daemon predates this call.
    Unsupported,
    /// The thread's folder is gone or was on an ssh remote.
    NoWorkspace,
    NotARepository,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Base {
    /// The default branch the diff is against; `None` when the repository
    /// names none, and the diff is then against the last commit.
    pub name: Option<String>,
    pub oid: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    /// Where a renamed file was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: Status,
    pub added: u64,
    pub removed: u64,
    pub content: Content,
    /// Empty unless `content` is `Text`.
    pub hunks: Vec<Hunk>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Added,
    Modified,
    Deleted,
    Renamed,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Text,
    Binary,
    TooLarge,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hunk {
    pub old_start: u64,
    pub old_lines: u64,
    pub new_start: u64,
    pub new_lines: u64,
    /// Each line as git writes it: a space, `+` or `-`, then the text.
    pub lines: Vec<String>,
}

/// The `thread_diff` workflow: the diff of a thread this daemon owns. A
/// replica's request reaches here only when its owner could not be asked.
pub async fn of_thread(core: &Core, id: &str) -> Result<Value> {
    let thread = core.state.store.lock().thread(id)?;
    let diff = match crate::peers::owner(core, id) {
        Owner::Peer(host) => {
            let linked = core
                .state
                .peers
                .get(&host)
                .is_some_and(|peer| peer.session.connected());
            ThreadDiff::Unavailable {
                reason: if linked {
                    Unavailable::Unsupported
                } else {
                    Unavailable::OwnerOffline
                },
            }
        }
        Owner::Here | Owner::Unknown if thread.remote.is_some() => ThreadDiff::Unavailable {
            reason: Unavailable::NoWorkspace,
        },
        Owner::Here | Owner::Unknown => read(&thread.cwd).await?,
    };
    Ok(json!(diff))
}

/// The diff of the checkout at `cwd`, uncommitted and untracked files
/// included: one operation, whose git commands share one reading of the
/// configuration (`crate::credentials::Operation`).
pub async fn read(cwd: &str) -> Result<ThreadDiff> {
    read_in(&Operation::new(), cwd).await
}

/// `read`, its git commands run in `operation`.
pub(crate) async fn read_in(operation: &Operation, cwd: &str) -> Result<ThreadDiff> {
    if !Path::new(cwd).is_dir() {
        return Ok(ThreadDiff::Unavailable {
            reason: Unavailable::NoWorkspace,
        });
    }
    if git(operation, cwd, &["rev-parse", "--is-inside-work-tree"])
        .await
        .is_err()
    {
        return Ok(ThreadDiff::Unavailable {
            reason: Unavailable::NotARepository,
        });
    }
    // Git names changed files from the repository's root, so every command runs there:
    // from a subdirectory those names would match nothing as pathspecs.
    let root = git(operation, cwd, &["rev-parse", "--show-toplevel"]).await?;
    let cwd = root.trim_end_matches(['\r', '\n']);
    let base = base(operation, cwd).await;
    let listed = git(
        operation,
        cwd,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--raw",
            "--numstat",
            "-z",
            "-M",
            "--no-ext-diff",
            &base.oid,
            "--",
        ],
    )
    .await?;
    let others = git(
        operation,
        cwd,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )
    .await?;
    // The files shown are chosen by name before any untracked file is opened, so a
    // large unignored tree costs a sorted list of names, never its contents.
    let mut entries: Vec<(String, Option<FileDiff>)> = tracked(&listed)?
        .into_iter()
        .map(|file| (file.path.clone(), Some(file)))
        .chain(
            others
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(|path| (path.to_owned(), None)),
        )
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let truncated = entries.len() > MAX_FILES;
    entries.truncate(MAX_FILES);
    let mut read_bytes = 0;
    let files: Vec<FileDiff> = entries
        .into_iter()
        .filter_map(|(path, file)| match file {
            Some(file) => Some(file),
            None => {
                let file = untracked(Path::new(cwd), &path, read_bytes >= TOTAL_BYTES)?;
                read_bytes += file
                    .hunks
                    .iter()
                    .flat_map(|hunk| &hunk.lines)
                    .map(String::len)
                    .sum::<usize>();
                Some(file)
            }
        })
        .collect();
    let mut files = files;
    oversized(operation, cwd, &base.oid, &mut files).await?;
    let wanted: Vec<&str> = files
        .iter()
        .filter(|file| file.content == Content::Text && file.hunks.is_empty())
        .flat_map(|file| file.old_path.as_deref().into_iter().chain([&*file.path]))
        .collect();
    if !wanted.is_empty() {
        // The parser reads `a/` and `b/` names; the user's `diff.noprefix` or
        // `diff.mnemonicPrefix` would otherwise change or drop them.
        let mut args = vec![
            "--literal-pathspecs",
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            &base.oid,
            "--",
        ];
        args.extend(wanted);
        // The patch is read only as far as the diff sends text, plus room for
        // headers: past that every file is too large anyway, and a minified or
        // single-line file can make the patch far longer than its line counts.
        let (patch, cut) = git_capped(operation, cwd, &args, TOTAL_BYTES + PATCH_SLACK).await?;
        let read = fill(&mut files, &patch);
        // A cut patch ends inside the last file it reached and never reaches
        // the ones after it: none of those is complete, so none sends text.
        if cut {
            let complete = read.len().saturating_sub(1);
            for (index, file) in files.iter_mut().enumerate() {
                let whole = read[..complete].contains(&index);
                if file.content == Content::Text && !whole {
                    file.content = Content::TooLarge;
                    file.hunks.clear();
                }
            }
        }
    }
    let mut total = 0;
    for file in &mut files {
        let bytes: usize = file
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(String::len)
            .sum();
        total += bytes;
        if file.content == Content::TooLarge || bytes > FILE_BYTES || total > TOTAL_BYTES {
            total -= bytes;
            file.content = Content::TooLarge;
            file.hunks.clear();
        }
    }
    Ok(ThreadDiff::Ready {
        base,
        files,
        truncated,
    })
}

/// Where the checkout's branch left the default branch of `origin`, by the
/// refs already here (nothing is fetched). Without one, the last commit.
async fn base(operation: &Operation, cwd: &str) -> Base {
    if let Ok(default) = git(
        operation,
        cwd,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .await
    {
        let default = default.trim();
        if let Ok(oid) = git(operation, cwd, &["merge-base", "HEAD", default]).await {
            return Base {
                name: Some(default.trim_start_matches("origin/").to_owned()),
                oid: oid.trim().to_owned(),
            };
        }
    }
    let oid = match git(operation, cwd, &["rev-parse", "--verify", "HEAD"]).await {
        Ok(oid) => oid.trim().to_owned(),
        Err(_) => EMPTY_TREE.to_owned(),
    };
    Base { name: None, oid }
}

/// The files of `git diff --raw --numstat -z`: every raw record, then every
/// count record, in the same order.
fn tracked(listed: &str) -> Result<Vec<FileDiff>> {
    let mut fields = listed.split('\0');
    let mut files = Vec::new();
    let mut counted = 0;
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        if let Some(raw) = field.strip_prefix(':') {
            let letter = raw
                .rsplit(' ')
                .next()
                .and_then(|status| status.chars().next());
            let mut path = fields
                .next()
                .context("git diff listed a file with no path")?;
            let mut old_path = None;
            let status = match letter {
                Some('A') => Status::Added,
                Some('D') => Status::Deleted,
                Some('R' | 'C') => {
                    old_path = Some(path.to_owned());
                    path = fields
                        .next()
                        .context("git diff listed a rename with no new path")?;
                    Status::Renamed
                }
                _ => Status::Modified,
            };
            files.push(FileDiff {
                path: path.to_owned(),
                old_path,
                status,
                added: 0,
                removed: 0,
                content: Content::Text,
                hunks: Vec::new(),
            });
            continue;
        }
        let mut counts = field.splitn(3, '\t');
        let (added, removed, path) = (counts.next(), counts.next(), counts.next());
        if path == Some("") {
            // A rename's count record names both paths after it.
            fields.next();
            fields.next();
        }
        let Some(file) = files.get_mut(counted) else {
            bail!("git diff counted a file it did not list");
        };
        counted += 1;
        match (
            added.and_then(|count| count.parse::<u64>().ok()),
            removed.and_then(|count| count.parse::<u64>().ok()),
        ) {
            (Some(added), Some(removed)) => {
                file.added = added;
                file.removed = removed;
                if added + removed > FILE_LINES {
                    file.content = Content::TooLarge;
                }
            }
            _ => file.content = Content::Binary,
        }
    }
    Ok(files)
}

/// An untracked file as an added one, read from disk. `None` for anything
/// but a regular file, such as a nested repository's folder.
/// An untracked file as an added one. With `over_budget`, the diff already holds
/// as much text as it sends, so the file is listed by its size and not read.
fn untracked(root: &Path, path: &str, over_budget: bool) -> Option<FileDiff> {
    let full = root.join(path);
    let size = fs_err::symlink_metadata(&full)
        .ok()
        .filter(std::fs::Metadata::is_file)?
        .len();
    let mut file = FileDiff {
        path: path.to_owned(),
        old_path: None,
        status: Status::Added,
        added: 0,
        removed: 0,
        content: Content::TooLarge,
        hunks: Vec::new(),
    };
    if over_budget || size > FILE_BYTES as u64 {
        return Some(file);
    }
    // Read at most one byte past the cap: the file may have grown since its size
    // was taken, and what is read is all that is ever held.
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(fs_err::File::open(&full).ok()?, FILE_BYTES as u64 + 1),
        &mut bytes,
    )
    .ok()?;
    if bytes.len() > FILE_BYTES {
        return Some(file);
    }
    if bytes.contains(&0) {
        file.content = Content::Binary;
        return Some(file);
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<String> = text.lines().map(|line| format!("+{line}")).collect();
    file.added = lines.len() as u64;
    if file.added <= FILE_LINES {
        file.content = Content::Text;
        if !lines.is_empty() {
            file.hunks.push(Hunk {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: file.added,
                lines,
            });
        }
    }
    Some(file)
}

/// Puts the hunks of `patch` on the files they belong to. A section is
/// matched by its `diff --git` line; inside a hunk the header's line counts
/// say where it ends, so no changed text is ever read as a header.
/// Marks a text file too large when its old or new contents pass the per-file
/// cap, before any patch is asked for. A large file with few lines, such as a
/// minified one, would otherwise fill the capped patch and leave every file
/// after it unread. Sizes come from the working tree and from `git ls-tree`.
async fn oversized(
    operation: &Operation,
    cwd: &str,
    base: &str,
    files: &mut [FileDiff],
) -> Result<()> {
    let limit = FILE_BYTES as u64;
    let candidates: Vec<usize> = (0..files.len())
        .filter(|&index| files[index].content == Content::Text && files[index].hunks.is_empty())
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let mut old_paths: Vec<&str> = candidates
        .iter()
        .map(|&index| {
            files[index]
                .old_path
                .as_deref()
                .unwrap_or(&files[index].path)
        })
        .collect();
    old_paths.sort_unstable();
    old_paths.dedup();
    let mut args = vec![
        "--literal-pathspecs",
        "ls-tree",
        "-r",
        "-l",
        "-z",
        "--full-tree",
        base,
        "--",
    ];
    args.extend(old_paths);
    let listed = git(operation, cwd, &args).await?;
    // Each entry is `<mode> <type> <oid> <size>\t<path>`.
    let old_sizes: HashMap<String, u64> = listed
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let size = meta.split_whitespace().nth(3)?.parse().ok()?;
            Some((path.to_owned(), size))
        })
        .collect();
    for index in candidates {
        let file = &mut files[index];
        let old = file.old_path.as_deref().unwrap_or(&file.path);
        let new_size = fs_err::symlink_metadata(Path::new(cwd).join(&file.path))
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        if new_size > limit || old_sizes.get(old).is_some_and(|&size| size > limit) {
            file.content = Content::TooLarge;
        }
    }
    Ok(())
}

/// Copies `patch`'s hunks into the files they belong to. Returns the files
/// whose sections it read, in the order the patch has them.
fn fill(files: &mut [FileDiff], patch: &str) -> Vec<usize> {
    let mut read = Vec::new();
    let sections: HashMap<String, usize> = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let old = file.old_path.as_deref().unwrap_or(&file.path);
            (
                format!("{} {}", quoted("a/", old), quoted("b/", &file.path)),
                index,
            )
        })
        .collect();
    let mut current = None;
    let (mut old_left, mut new_left): (u64, u64) = (0, 0);
    // Bytes kept for the current file; past the cap the file is too large and
    // nothing more of it is copied.
    let mut kept = 0;
    let mut lines = patch.split('\n').peekable();
    while let Some(line) = lines.next() {
        if old_left + new_left > 0 {
            match line.as_bytes().first() {
                Some(b'+') => new_left = new_left.saturating_sub(1),
                Some(b'-') => old_left = old_left.saturating_sub(1),
                Some(b'\\') => continue,
                _ => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                }
            }
            let Some(file) = current.and_then(|index: usize| files.get_mut(index)) else {
                continue;
            };
            // The patch ended inside this hunk: it was cut, so the file is incomplete.
            if lines.peek().is_none() && old_left + new_left > 0 {
                file.content = Content::TooLarge;
            }
            if file.content == Content::TooLarge {
                continue;
            }
            kept += line.len();
            if kept > FILE_BYTES {
                file.content = Content::TooLarge;
                file.hunks.clear();
                continue;
            }
            let Some(hunk) = file.hunks.last_mut() else {
                continue;
            };
            hunk.lines.push(if line.is_empty() {
                " ".to_owned()
            } else {
                line.to_owned()
            });
        } else if let Some(header) = line.strip_prefix("diff --git ") {
            current = sections.get(header).copied();
            read.extend(current);
            kept = 0;
        } else if let Some(file) = current.and_then(|index| files.get_mut(index))
            && file.content != Content::TooLarge
            && let Some(hunk) = hunk_header(line)
        {
            (old_left, new_left) = (hunk.old_lines, hunk.new_lines);
            file.hunks.push(hunk);
        }
    }
    read
}

/// `@@ -3,4 +3,5 @@ …` as an empty hunk; a count left out is 1.
fn hunk_header(line: &str) -> Option<Hunk> {
    let mut parts = line.strip_prefix("@@ -")?.split(' ');
    let range = |part: &str| -> Option<(u64, u64)> {
        let (start, lines) = part.split_once(',').unwrap_or((part, "1"));
        Some((start.parse().ok()?, lines.parse().ok()?))
    };
    let (old_start, old_lines) = range(parts.next()?)?;
    let (new_start, new_lines) = range(parts.next()?.strip_prefix('+')?)?;
    Some(Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
        lines: Vec::new(),
    })
}

/// `prefix` and `path` as git writes them in a `diff --git` line with
/// `core.quotePath` off: in double quotes with C escapes when the path has
/// a control character, a quote or a backslash.
fn quoted(prefix: &str, path: &str) -> String {
    if !path
        .bytes()
        .any(|byte| byte < 0x20 || byte == 0x7f || byte == b'"' || byte == b'\\')
    {
        return format!("{prefix}{path}");
    }
    let mut out = format!("\"{prefix}");
    for character in path.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            control if (control as u32) < 0x20 || control == '\x7f' => {
                out.push_str(&format!("\\{:03o}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Runs git in `cwd` and returns what it wrote, exactly; text that is not
/// UTF-8 is kept with replacement characters, so one such file never fails
/// the whole diff.
/// `git` with its output read up to `max` bytes; past that git is stopped and
/// what was read so far is returned, with whether it was cut, so a huge patch
/// never sits in memory.
pub(crate) async fn git_capped(
    operation: &Operation,
    cwd: &str,
    args: &[&str],
    max: usize,
) -> Result<(String, bool)> {
    use tokio::io::AsyncReadExt;
    // The configuration is read before git starts, once for the operation:
    // what its words are checked against if it fails
    // (`crate::credentials::Operation`).
    let mut full_args = Vec::with_capacity(crate::git::SAFE_INSPECT_ARGS.len() + args.len());
    full_args.extend_from_slice(crate::git::SAFE_INSPECT_ARGS);
    full_args.extend_from_slice(args);
    let before = operation.before("git", &full_args, cwd, &[]).await;
    let mut command = river_pilot_harness::environment::grouped("git").await?;
    command
        .args(&full_args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Git can start helpers, a textconv driver say: stopping git, or the
    // daemon stopping under it, stops them too.
    let mut child = command
        .spawn(river_pilot_harness::environment::Leftovers::Keep)
        .with_context(|| format!("starting git in {cwd}"))?;
    let mut stdout = child.take_stdout().context("git has no stdout")?;
    let read = async {
        let mut out = Vec::new();
        let mut chunk = vec![0; 64 << 10];
        loop {
            let count = stdout.read(&mut chunk).await?;
            if count == 0 {
                return Ok::<_, std::io::Error>((out, false));
            }
            let room = max - out.len();
            out.extend_from_slice(&chunk[..count.min(room)]);
            if count >= room {
                return Ok((out, true));
            }
        }
    };
    let run = async {
        let (out, cut) = tokio::time::timeout(LIMIT, read)
            .await
            .with_context(|| format!("git {} timed out in {cwd}", args.join(" ")))?
            .with_context(|| format!("reading git in {cwd}"))?;
        if cut {
            drop(child);
            return Ok((out, cut, None));
        }
        let output = child
            .output()
            .await
            .with_context(|| format!("waiting for git in {cwd}"))?;
        Ok::<_, anyhow::Error>((out, cut, Some(output)))
    };
    let (out, cut, output) = run.await?;
    // No credential in git's environment survives in its words
    // (`credentials::Before::scrub`); stdout is data, read as printed.
    if let Some(mut output) = output
        && !output.status.success()
    {
        before.scrub(&mut output.stderr);
        bail!(
            "git {} failed in {cwd}: {}",
            crate::credentials::scrub(&args.join(" ")),
            // Git's words can quote a remote's credentials.
            before
                .stderr("git", cwd, &String::from_utf8_lossy(&output.stderr), &[])
                .await
        );
    }
    Ok((String::from_utf8_lossy(&out).into_owned(), cut))
}

async fn git(operation: &Operation, cwd: &str, args: &[&str]) -> Result<String> {
    let mut full_args = Vec::with_capacity(crate::git::SAFE_INSPECT_ARGS.len() + args.len());
    full_args.extend_from_slice(crate::git::SAFE_INSPECT_ARGS);
    full_args.extend_from_slice(args);
    let before = operation.before("git", &full_args, cwd, &[]).await;
    let mut command = river_pilot_harness::environment::grouped("git").await?;
    command
        .args(&full_args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command
        .spawn(river_pilot_harness::environment::Leftovers::Keep)
        .with_context(|| format!("starting git in {cwd}"))?;
    let output = tokio::time::timeout(LIMIT, child.output()).await;
    let mut output = output
        .with_context(|| format!("git {} timed out in {cwd}", args.join(" ")))?
        .with_context(|| format!("starting git in {cwd}"))?;
    // No credential in git's environment survives in its words
    // (`credentials::Before::scrub`); stdout is data, read as printed.
    before.scrub(&mut output.stderr);
    if !output.status.success() {
        bail!(
            "git {} failed in {cwd}: {}",
            crate::credentials::scrub(&args.join(" ")),
            // Git's words can quote a remote's credentials.
            before
                .stderr("git", cwd, &String::from_utf8_lossy(&output.stderr), &[])
                .await
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
