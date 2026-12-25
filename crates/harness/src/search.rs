use std::{ffi::OsStr, path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tracing::debug;

use crate::tools::{DEFAULT_MAX_OUTPUT, MAX_OUTPUT};

#[cfg(all(test, unix))]
#[path = "search_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "search_unreadable_tests.rs"]
mod unreadable_tests;
#[cfg(all(test, windows))]
#[path = "search_windows_tests.rs"]
mod windows_tests;

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Ripgrep regular expression, or exact text when literal is true.
    pub query: String,
    /// Files or directories to search, relative to the workspace or absolute. Defaults to the workspace.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Ripgrep glob filters, such as *.rs or !generated/**. Explicit include globs override ignore rules.
    #[serde(default)]
    pub globs: Vec<String>,
    #[serde(default)]
    pub literal: bool,
    /// Case-insensitive matching. Defaults to false.
    #[serde(default)]
    pub ignore_case: bool,
    /// Lines of context before and after each match. Defaults to 2, capped at 10.
    #[serde(default)]
    pub context: Option<usize>,
    /// Maximum returned lines, including context. Defaults to 100, capped at 1000.
    #[serde(default)]
    pub max_results: Option<usize>,
    /// Maximum result JSON characters. Defaults to 20000, bounded to 1024..200000.
    #[serde(default)]
    pub max_output_chars: Option<usize>,
    /// Search deadline in seconds. Defaults to 10, bounded to 1..60.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
struct SearchResult {
    root: String,
    results: Vec<Line>,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unreadable: Vec<String>,
    /// Whether more could not be read than is named.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unreadable_more: bool,
    /// rg sums up a search only when it made one: not for a bad pattern.
    #[serde(skip)]
    searched: bool,
}

#[derive(Debug, Serialize)]
struct Line {
    path: String,
    line: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<usize>,
    text: String,
    is_match: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum Event {
    Match(RgLine),
    Context(RgLine),
    Begin(serde::de::IgnoredAny),
    End(serde::de::IgnoredAny),
    Summary(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
struct RgLine {
    path: RgText,
    lines: RgText,
    line_number: u64,
    #[serde(default)]
    submatches: Vec<Submatch>,
}

#[derive(Deserialize)]
struct Submatch {
    start: usize,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RgText {
    Text { text: String },
    Bytes { bytes: String },
}

impl RgText {
    fn decode(self) -> Result<String> {
        match self {
            Self::Text { text } => Ok(text),
            Self::Bytes { bytes } => String::from_utf8(STANDARD.decode(bytes)?)
                .context("rg returned non-UTF-8 data; narrow the search to UTF-8 text files"),
        }
    }
}

pub(crate) async fn search(cwd: &Path, args: Args) -> Result<String> {
    run(cwd, args, OsStr::new("rg")).await
}

async fn run(cwd: &Path, args: Args, program: &OsStr) -> Result<String> {
    let timeout = args.timeout_secs.unwrap_or(10).clamp(1, 60);
    let max_results = args.max_results.unwrap_or(100).clamp(1, 1000);
    let max_output = args
        .max_output_chars
        .unwrap_or(DEFAULT_MAX_OUTPUT)
        .clamp(1024, MAX_OUTPUT);
    #[expect(
        clippy::disallowed_methods,
        reason = "tool machinery: rg, the agent's search tool, run and cancelled with its turn"
    )]
    let mut command = crate::environment::command(program).await?;
    #[cfg(windows)]
    crate::environment::own_group(command.as_std_mut());
    command.args([
        "--no-config",
        "--no-require-git",
        "--no-ignore-messages",
        "--json",
        "--color",
        "never",
        "--sort",
        "path",
        "--hidden",
        "--glob",
        "!.git",
    ]);
    command
        .arg("--context")
        .arg(args.context.unwrap_or(2).min(10).to_string());
    if args.literal {
        command.arg("--fixed-strings");
    }
    if args.ignore_case {
        command.arg("--ignore-case");
    }
    for glob in &args.globs {
        command.arg(format!("--glob={glob}"));
    }
    command.arg(format!("--regexp={}", args.query)).arg("--");
    if args.paths.is_empty() {
        command.arg(".");
    } else {
        command.args(&args.paths);
    }
    debug!(cwd = %cwd.display(), query = %args.query, "searching workspace with ripgrep");
    let mut child = command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting rg for search; install ripgrep and make rg available on PATH")?;
    let stdout = child.stdout.take().context("rg stdout was not piped")?;
    let stderr = child.stderr.take().context("rg stderr was not piped")?;
    let root = cwd
        .to_str()
        .context("search workspace path is not UTF-8")?
        .to_owned();
    let search = async {
        let collected = async {
            let result = collect(stdout, root, max_results, max_output).await?;
            if result.truncated {
                child.start_kill().context("stopping truncated rg search")?;
            }
            let status = child.wait().await.context("waiting for rg search")?;
            Ok::<_, anyhow::Error>((result, status))
        };
        let ((mut result, status), (said, cut)) = tokio::try_join!(collected, diagnostics(stderr))?;
        // Windows ends a killed program with 1 too: only the sum tells that rg
        // was done.
        let done = match status.code() {
            Some(0 | 1) => result.searched,
            Some(2) => result.searched && !said.is_empty(),
            _ => false,
        };
        if !done && !result.truncated {
            // Without a search, what rg says is about the pattern or the globs
            // and not about a file, which may be one of River Pilot's own.
            let unsearched = status.code() == Some(2) && !result.searched;
            let why: String = said.chars().take(max_output).collect();
            let why = if unsearched {
                &why
            } else {
                "it did not finish"
            };
            bail!("rg search failed ({status}): {why}");
        }
        if !said.is_empty() {
            for path in &args.paths {
                // rg goes on without it, as it does without a file it cannot read.
                let there = tokio::fs::try_exists(cwd.join(path)).await;
                if path.is_empty() || matches!(there, Ok(false)) {
                    bail!("search path {path:?} does not exist");
                }
            }
            let nothing = result.results.is_empty() && !result.truncated;
            let cwd = cwd.to_owned();
            let (names, more) = tokio::task::spawn_blocking(move || unread(&said, &cwd)).await?;
            result.unreadable_more = more || cut;
            // With room for the two fields themselves.
            let mut used = serde_json::to_string(&result)?.chars().count() + 48;
            for name in names {
                used += serde_json::to_string(&name)?.chars().count() + 1;
                if used > max_output {
                    result.unreadable_more = true;
                    break;
                }
                result.unreadable.push(name);
            }
            if nothing && (result.unreadable_more || !result.unreadable.is_empty()) {
                let result = serde_json::to_string(&result)?;
                bail!("Nothing found, but not everything could be read: {result}");
            }
        }
        let output = serde_json::to_string(&result)?;
        debug!(
            lines = result.results.len(),
            truncated = result.truncated,
            "completed workspace search"
        );
        Ok(output)
    };
    tokio::time::timeout(Duration::from_secs(timeout), search)
        .await
        .with_context(|| {
            format!(
                "rg search for {:?} in {} timed out after {timeout}s",
                args.query,
                cwd.display()
            )
        })?
}

async fn collect(
    reader: impl AsyncRead + Unpin,
    root: String,
    max_results: usize,
    max_output: usize,
) -> Result<SearchResult> {
    let mut reader = BufReader::new(reader);
    let mut result = SearchResult {
        root,
        results: Vec::new(),
        truncated: false,
        reason: None,
        unreadable: Vec::new(),
        unreadable_more: false,
        searched: false,
    };
    let mut used = serde_json::to_string(&result)?.chars().count() + 128;
    if used > max_output {
        bail!("Search output limit is too small for the workspace path");
    }
    let mut bytes = Vec::new();
    // The file the last lines came from, and whether they are left out: its
    // matches follow one another.
    let own = tokio::task::spawn_blocking(crate::own_credentials::Own::on_this_computer).await?;
    let own = std::sync::Arc::new(own);
    let mut file = (String::new(), false);
    loop {
        bytes.clear();
        let read = (&mut reader)
            .take((MAX_OUTPUT * 8 + 1) as u64)
            .read_until(b'\n', &mut bytes)
            .await?;
        if read == 0 {
            break;
        }
        if read > MAX_OUTPUT * 8 {
            result.reason = Some(
                "Search event exceeded the 1.6 MB line limit; narrow the query or exclude large files",
            );
            break;
        }
        let (line, is_match) = match serde_json::from_slice::<Event>(&bytes)
            .context("decoding rg JSON search event")?
        {
            Event::Match(line) => (line, true),
            Event::Context(line) => (line, false),
            Event::Begin(_) | Event::End(_) => continue,
            Event::Summary(_) => {
                result.searched = true;
                continue;
            }
        };
        let path = line.path.decode()?;
        if file.0 != path {
            let (own, at) = (own.clone(), Path::new(&result.root).join(&path));
            let held = tokio::task::spawn_blocking(move || own.holds(&at)).await?;
            file = (path.clone(), held);
        }
        if file.1 {
            continue;
        }
        if result.results.len() == max_results {
            result.reason = Some("max_results reached; narrow the query, paths, or globs");
            break;
        }
        let path = named(Path::new(&path), Path::new(&result.root))?;
        let text = line.lines.decode()?;
        let column = line
            .submatches
            .first()
            .map(|matched| {
                text.get(..matched.start)
                    .context("rg match offset is not a UTF-8 character boundary")
                    .map(|prefix| prefix.encode_utf16().count() + 1)
            })
            .transpose()?;
        let entry = Line {
            path,
            line: line.line_number,
            column,
            text: text.trim_end_matches(['\r', '\n']).to_owned(),
            is_match,
        };
        used += serde_json::to_string(&entry)?.chars().count() + 1;
        if used > max_output {
            result.reason = Some("max_output_chars reached; narrow the query or reduce context");
            break;
        }
        result.results.push(entry);
    }
    result.truncated = result.reason.is_some();
    Ok(result)
}

/// `path` as rg gives it, without the folder searched from.
fn named(path: &Path, root: &Path) -> Result<String> {
    let path = path.strip_prefix(root).unwrap_or(path);
    let path = path.strip_prefix(".").unwrap_or(path);
    let path = path.to_str().context("search result path is not UTF-8")?;
    Ok(if path.is_empty() { "." } else { path }.to_owned())
}

/// The files and folders that `said`, rg's error output, starts its lines with,
/// and whether a line starts with none there is. River Pilot's own sign-ins and
/// keys are left out, as they are of the results. Reads the disk: call it off
/// the async runtime.
fn unread(said: &str, cwd: &Path) -> (Vec<String>, bool) {
    let own = crate::own_credentials::Own::on_this_computer();
    let (mut names, mut more) = (Vec::new(), false);
    for line in said.lines() {
        let line = line.strip_prefix("rg: ").unwrap_or(line);
        // A path may hold a colon as well: the longest there is is meant.
        let paths = line.rmatch_indices(": ").map(|(end, _)| &line[..end]);
        let paths: Vec<_> = paths.map(|path| cwd.join(path)).collect();
        // Also one that is gone by now, as while a sign-in is saved.
        if paths.iter().any(|path| own.holds(path)) {
            continue;
        }
        let there = |path: &&std::path::PathBuf| fs_err::symlink_metadata(path).is_ok();
        match paths.iter().find(there).map(|path| named(path, cwd)) {
            Some(Ok(name)) => names.push(name),
            _ => more = true,
        }
    }
    (names, more)
}

/// The whole lines rg says on stderr, and whether there were more.
async fn diagnostics(mut reader: impl AsyncRead + Unpin) -> Result<(String, bool)> {
    let mut said = Vec::new();
    let most = (MAX_OUTPUT * 80) as u64;
    (&mut reader).take(most).read_to_end(&mut said).await?;
    let cut = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await? > 0;
    let end = said.iter().rposition(|byte| *byte == b'\n');
    said.truncate(end.map_or(0, |end| end + 1));
    Ok((String::from_utf8_lossy(&said).into_owned(), cut))
}
