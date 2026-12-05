use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::item::{Content, FunctionCall, FunctionCallTag, Item, Message, MessageTag, Role};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Codex,
    Cursor,
    Claude,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub source: Source,
    pub path: String,
    pub cwd: Option<String>,
    pub title: String,
    pub modified: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Imported {
    pub cwd: Option<String>,
    pub title: String,
    /// The tool's own id for the session, where its file says (Codex's rollout header).
    pub id: Option<String>,
    /// A session the tool ran for itself, such as Codex's review subagents: not the user's work.
    pub subagent: bool,
    pub model: Option<String>,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub struct Roots {
    pub codex: PathBuf,
    pub cursor: PathBuf,
    pub claude: PathBuf,
}

impl Roots {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_default();
        let pick = |var: &str, default: PathBuf| {
            std::env::var_os(var).map(PathBuf::from).unwrap_or(default)
        };
        Self {
            codex: pick("RIVER_PILOT_CODEX_HOME", home.join(".codex")),
            cursor: pick("RIVER_PILOT_CURSOR_HOME", home.join(".cursor")),
            claude: pick("RIVER_PILOT_CLAUDE_HOME", home.join(".claude")),
        }
    }
}

pub const MISSING_RESULT: &str = "(result not recorded in the imported transcript)";
const TITLE_LIMIT: usize = 80;

pub fn encode_project_path(cwd: &Path, leading_dash: bool) -> String {
    let text = cwd.to_string_lossy();
    let mut encoded: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    if !leading_dash {
        encoded = encoded.trim_start_matches('-').to_owned();
    }
    encoded
}

pub fn discover(roots: &Roots, cwd: &Path) -> Vec<Candidate> {
    let mut found = Vec::new();
    found.extend(discover_codex(
        &roots.codex.join("sessions"),
        cwd,
        &codex_titles(&roots.codex),
    ));
    let cursor_dir = roots
        .cursor
        .join("projects")
        .join(encode_project_path(cwd, false))
        .join("agent-transcripts");
    found.extend(discover_dir(&cursor_dir, Source::Cursor, cwd, true));
    let claude_dir = roots
        .claude
        .join("projects")
        .join(encode_project_path(cwd, true));
    found.extend(discover_dir(&claude_dir, Source::Claude, cwd, false));
    found.sort_by(|a, b| b.modified.cmp(&a.modified));
    found
}

/// The newest Claude Code and Codex sessions on this machine, from every project, newest first:
/// at most `limit`, each with the folder it ran in, which still exists. The number of histories
/// read is bounded, not only the result: a session is ruled out from its first lines (a subagent,
/// or a folder that is gone) before its history is read, and at most `limit * 3` histories are
/// read whole, newest first. Only regular files are read: a symlink or a FIFO named `.jsonl` is
/// skipped, and the walk never follows a symlinked folder.
pub fn discover_recent(roots: &Roots, limit: usize) -> Vec<Candidate> {
    let mut files: Vec<(SystemTime, Source, PathBuf)> = Vec::new();
    let mut codex = Vec::new();
    walk(&roots.codex.join("sessions"), &mut codex);
    files.extend(
        codex
            .into_iter()
            .map(|path| (Source::Codex, path))
            .filter_map(dated),
    );
    if let Ok(projects) = fs_err::read_dir(roots.claude.join("projects")) {
        for project in projects.flatten() {
            let Ok(entries) = fs_err::read_dir(project.path()) else {
                continue;
            };
            files.extend(
                entries
                    .flatten()
                    .filter(regular_file)
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|e| e == "jsonl"))
                    .map(|path| (Source::Claude, path))
                    .filter_map(dated),
            );
        }
    }
    files.sort_by_key(|(time, _, _)| std::cmp::Reverse(*time));
    let names = codex_titles(&roots.codex);
    files
        .into_iter()
        .filter(|(_, source, path)| worth_reading(*source, path))
        .take(limit * 3)
        .filter_map(|(_, source, path)| {
            let text = fs_err::read_to_string(&path).ok()?;
            let imported = match source {
                Source::Codex => parse_codex(&text).ok()?,
                Source::Claude => parse_claude(&text).ok()?,
                Source::Cursor => parse_cursor(&text).ok()?,
            };
            let cwd = imported.cwd?;
            if imported.items.is_empty() || imported.subagent || !Path::new(&cwd).is_dir() {
                return None;
            }
            Some(Candidate {
                source,
                modified: modified(&path),
                path: path.to_string_lossy().into_owned(),
                cwd: Some(cwd),
                title: named(&names, imported.id.as_deref()).unwrap_or(imported.title),
            })
        })
        .take(limit)
        .collect()
}

/// Whether a session can be offered, from its first lines alone: it names the folder it ran in,
/// that folder still exists, and (for Codex) it is not one of the tool's own subagents.
fn worth_reading(source: Source, path: &Path) -> bool {
    use std::io::BufRead;
    let Ok(file) = fs_err::File::open(path) else {
        return false;
    };
    // Claude Code writes the folder on its first conversation records; a few dozen lines find it.
    for line in std::io::BufReader::new(file).lines().take(64) {
        let Ok(record) = serde_json::from_str::<Value>(&line.unwrap_or_default()) else {
            continue;
        };
        let (cwd, subagent) = match source {
            Source::Codex => (
                &record["payload"]["cwd"],
                record["payload"]["source"].get("subagent").is_some(),
            ),
            _ => (&record["cwd"], false),
        };
        if let Some(cwd) = cwd.as_str() {
            return !subagent && Path::new(cwd).is_dir();
        }
        // A rollout says everything on its first line.
        if source == Source::Codex {
            return false;
        }
    }
    false
}

fn dated((source, path): (Source, PathBuf)) -> Option<(SystemTime, Source, PathBuf)> {
    let time = fs_err::metadata(&path).and_then(|m| m.modified()).ok()?;
    Some((time, source, path))
}

fn modified(path: &Path) -> String {
    fs_err::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| {
            let secs = d.as_secs() as i64;
            let days = secs.div_euclid(86_400);
            let rem = secs.rem_euclid(86_400);
            let (y, m, dd) = civil_from_days(days);
            format!(
                "{y:04}-{m:02}-{dd:02}T{:02}:{:02}:{:02}Z",
                rem / 3600,
                (rem % 3600) / 60,
                rem % 60
            )
        })
        .unwrap_or_default()
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Every `.jsonl` regular file under `dir`. Symlinks are never followed, so a link cycle cannot
/// keep the walk going, and a FIFO is never opened.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs_err::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            walk(&path, out);
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
}

/// Whether a directory entry is a regular file itself, not a symlink, FIFO or device.
fn regular_file(entry: &fs_err::DirEntry) -> bool {
    entry.file_type().is_ok_and(|kind| kind.is_file())
}

fn matches_cwd(candidate: &str, cwd: &Path) -> bool {
    let cwd = cwd.to_string_lossy();
    #[cfg(windows)]
    {
        candidate == cwd
            || candidate.starts_with(&format!("{cwd}/"))
            || candidate.starts_with(&format!("{cwd}\\"))
    }
    #[cfg(not(windows))]
    {
        candidate == cwd || candidate.starts_with(&format!("{cwd}/"))
    }
}

/// Codex's own titles for its sessions, by session id, from `session_index.jsonl`: one line a
/// rename, so the last line for an id holds its title. Empty where Codex keeps none.
fn codex_titles(codex: &Path) -> HashMap<String, String> {
    let index = codex.join("session_index.jsonl");
    // Only a regular file (or a link to one): a FIFO there would hold discovery on its search.
    if !fs_err::metadata(&index).is_ok_and(|meta| meta.is_file()) {
        return HashMap::new();
    }
    let Ok(text) = fs_err::read_to_string(&index) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|entry| {
            let name = entry["thread_name"].as_str()?.trim();
            let id = entry["id"].as_str()?;
            (!name.is_empty()).then(|| (id.to_owned(), name.to_owned()))
        })
        .collect()
}

fn named(names: &HashMap<String, String>, id: Option<&str>) -> Option<String> {
    id.and_then(|id| names.get(id)).map(|name| title_of(name))
}

fn discover_codex(sessions: &Path, cwd: &Path, names: &HashMap<String, String>) -> Vec<Candidate> {
    let mut files = Vec::new();
    walk(sessions, &mut files);
    files
        .into_iter()
        .filter_map(|path| {
            let text = fs_err::read_to_string(&path).ok()?;
            let first = text.lines().next()?;
            let meta: Value = serde_json::from_str(first).ok()?;
            if meta["type"] != "session_meta" {
                return None;
            }
            let session_cwd = meta["payload"]["cwd"].as_str()?.to_owned();
            if !matches_cwd(&session_cwd, cwd) {
                return None;
            }
            let imported = parse_codex(&text).ok()?;
            if imported.subagent {
                return None;
            }
            let title = named(names, imported.id.as_deref())
                .or_else(|| first_user_text(&imported.items))
                .unwrap_or_else(|| {
                    path.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
            Some(Candidate {
                source: Source::Codex,
                modified: modified(&path),
                path: path.to_string_lossy().into_owned(),
                cwd: Some(session_cwd),
                title,
            })
        })
        .collect()
}

fn discover_dir(dir: &Path, source: Source, cwd: &Path, recursive: bool) -> Vec<Candidate> {
    let mut files = Vec::new();
    if recursive {
        walk(dir, &mut files);
    } else if let Ok(entries) = fs_err::read_dir(dir) {
        files.extend(
            entries
                .flatten()
                .filter(regular_file)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "jsonl")),
        );
    }
    files
        .into_iter()
        .filter_map(|path| {
            let text = fs_err::read_to_string(&path).ok()?;
            let imported = match source {
                Source::Cursor => parse_cursor(&text).ok()?,
                Source::Claude => parse_claude(&text).ok()?,
                Source::Codex => return None,
            };
            if imported.items.is_empty() {
                return None;
            }
            Some(Candidate {
                source,
                modified: modified(&path),
                path: path.to_string_lossy().into_owned(),
                cwd: Some(
                    imported
                        .cwd
                        .unwrap_or_else(|| cwd.to_string_lossy().into_owned()),
                ),
                title: imported.title,
            })
        })
        .collect()
}

pub fn load(source: Source, path: &Path) -> Result<Imported> {
    let text =
        fs_err::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    match source {
        Source::Codex => parse_codex(&text),
        Source::Cursor => parse_cursor(&text),
        Source::Claude => parse_claude(&text),
    }
}

fn first_user_text(items: &[Item]) -> Option<String> {
    items.iter().find_map(|item| match item {
        Item::Message(Message {
            role: Role::User,
            content,
            ..
        }) => content.iter().find_map(|part| match part {
            Content::InputText { text, .. } if !text.trim().is_empty() => Some(title_of(text)),
            _ => None,
        }),
        _ => None,
    })
}

fn title_of(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_owned();
    if line.chars().count() > TITLE_LIMIT {
        let cut: String = line.chars().take(TITLE_LIMIT - 1).collect();
        format!("{cut}…")
    } else {
        line
    }
}

fn strip_tag(text: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        match rest[start..].find(&close) {
            Some(end) => rest = &rest[start + end + close.len()..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn unwrap_tag(text: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    match (text.find(&open), text.find(&close)) {
        (Some(start), Some(end)) if end > start => text[start + open.len()..end].to_owned(),
        _ => text.to_owned(),
    }
}

pub fn clean_cursor_user_text(text: &str) -> String {
    let mut cleaned = text.to_owned();
    for tag in [
        "timestamp",
        "system_reminder",
        "system_notification",
        "open_and_recently_viewed_files",
        "external_links",
        "image_files",
        "git_status",
        "user_info",
    ] {
        cleaned = strip_tag(&cleaned, tag);
    }
    unwrap_tag(&cleaned, "user_query").trim().to_owned()
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                part["text"]
                    .as_str()
                    .or(part["content"].as_str())
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn user(text: String) -> Item {
    Item::user_text(text)
}

fn assistant(text: String, phase: Option<String>) -> Item {
    Item::Message(Message {
        kind: MessageTag::Message,
        role: Role::Assistant,
        content: vec![Content::output_text(text)],
        phase,
        id: None,
        native_step: None,
    })
}

fn call(call_id: String, name: String, arguments: String) -> Item {
    Item::FunctionCall(FunctionCall {
        kind: FunctionCallTag::FunctionCall,
        call_id,
        name,
        arguments,
        id: None,
        native_step: None,
    })
}

pub fn parse_codex(text: &str) -> Result<Imported> {
    let mut imported = Imported::default();
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let first = lines.next().context("empty rollout")?;
    let meta: Value = serde_json::from_str(first).context("rollout header is not JSON")?;
    if meta["type"] != "session_meta" {
        bail!("not a Codex rollout: first line is {}", meta["type"]);
    }
    imported.cwd = meta["payload"]["cwd"].as_str().map(str::to_owned);
    imported.id = meta["payload"]["id"]
        .as_str()
        .or(meta["payload"]["session_id"].as_str())
        .map(str::to_owned);
    imported.subagent = meta["payload"]["source"].get("subagent").is_some();
    for line in lines {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match record["type"].as_str() {
            Some("turn_context") => {
                if let Some(model) = record["payload"]["model"].as_str() {
                    imported.model = Some(model.to_owned());
                }
            }
            Some("response_item") => {}
            _ => continue,
        }
        let payload = &record["payload"];
        match payload["type"].as_str().unwrap_or("") {
            "message" => {
                let body = match payload["role"].as_str() {
                    Some("user") => typed_by_user(payload),
                    _ => text_of(&payload["content"]),
                };
                match payload["role"].as_str() {
                    Some("user") => {
                        let trimmed = body.trim_start();
                        if trimmed.starts_with("<environment_context>")
                            || trimmed.starts_with("<user_instructions>")
                            || trimmed.starts_with("<app-context>")
                            || trimmed.starts_with("<permissions instructions>")
                            || trimmed.is_empty()
                        {
                            continue;
                        }
                        imported.items.push(user(body));
                    }
                    Some("assistant") if !body.trim().is_empty() => {
                        imported.items.push(assistant(
                            body,
                            payload["phase"].as_str().map(str::to_owned),
                        ));
                    }
                    _ => {}
                }
            }
            "function_call" => imported.items.push(call(
                payload["call_id"].as_str().unwrap_or("").to_owned(),
                payload["name"].as_str().unwrap_or("tool").to_owned(),
                payload["arguments"].as_str().unwrap_or("{}").to_owned(),
            )),
            "custom_tool_call" => imported.items.push(call(
                payload["call_id"].as_str().unwrap_or("").to_owned(),
                payload["name"].as_str().unwrap_or("tool").to_owned(),
                serde_json::json!({"input": payload["input"].as_str().unwrap_or("")}).to_string(),
            )),
            "local_shell_call" => imported.items.push(call(
                payload["call_id"].as_str().unwrap_or("").to_owned(),
                "shell".to_owned(),
                payload["action"].to_string(),
            )),
            "function_call_output" | "custom_tool_call_output" => {
                imported.items.push(Item::function_call_output(
                    payload["call_id"].as_str().unwrap_or(""),
                    text_of(&payload["output"]),
                ));
            }
            _ => {}
        }
    }
    finish(&mut imported);
    Ok(imported)
}

pub fn parse_cursor(text: &str) -> Result<Imported> {
    let mut imported = Imported::default();
    let mut counter = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let role = record["role"].as_str().unwrap_or("");
        let parts = record["message"]["content"].clone();
        match role {
            "user" => {
                let body = clean_cursor_user_text(&text_of(&parts));
                if !body.is_empty() {
                    imported.items.push(user(body));
                }
            }
            "assistant" => {
                for part in parts.as_array().into_iter().flatten() {
                    match part["type"].as_str() {
                        Some("text") => {
                            let body = part["text"].as_str().unwrap_or("").to_owned();
                            if !body.trim().is_empty() {
                                imported.items.push(assistant(body, None));
                            }
                        }
                        Some("tool_use") => {
                            counter += 1;
                            let id = part["id"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("cursor-call-{counter}"));
                            imported.items.push(call(
                                id,
                                part["name"].as_str().unwrap_or("tool").to_owned(),
                                part["input"].to_string(),
                            ));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if imported.items.is_empty() {
        bail!("no user or assistant messages in the Cursor transcript");
    }
    finish(&mut imported);
    Ok(imported)
}

pub fn parse_claude(text: &str) -> Result<Imported> {
    let mut imported = Imported::default();
    let (mut custom, mut generated) = (None, None);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if record["isSidechain"] == true || record["isMeta"] == true {
            continue;
        }
        // A compaction's summary, or a note shown only in the transcript: kept as history, but
        // never what names the session.
        let written =
            record["isCompactSummary"] != true && record["isVisibleInTranscriptOnly"] != true;
        if imported.cwd.is_none()
            && let Some(cwd) = record["cwd"].as_str()
        {
            imported.cwd = Some(cwd.to_owned());
        }
        let message = &record["message"];
        match record["type"].as_str() {
            // The title the user gave the session, else the one Claude Code gave it; the last
            // of each holds.
            Some("custom-title") => {
                if let Some(title) = record["customTitle"]
                    .as_str()
                    .filter(|t| !t.trim().is_empty())
                {
                    custom = Some(title_of(title));
                }
            }
            Some("ai-title") => {
                if let Some(title) = record["aiTitle"].as_str().filter(|t| !t.trim().is_empty()) {
                    generated = Some(title_of(title));
                }
            }
            Some("user") => match &message["content"] {
                Value::String(body) => {
                    if !skip_claude_text(body) {
                        if written && imported.title.is_empty() {
                            imported.title = title_of(body);
                        }
                        imported.items.push(user(body.clone()));
                    }
                }
                Value::Array(parts) => {
                    for part in parts {
                        match part["type"].as_str() {
                            Some("text") => {
                                let body = part["text"].as_str().unwrap_or("");
                                if !skip_claude_text(body) {
                                    if written && imported.title.is_empty() {
                                        imported.title = title_of(body);
                                    }
                                    imported.items.push(user(body.to_owned()));
                                }
                            }
                            Some("tool_result") => imported.items.push(Item::function_call_output(
                                part["tool_use_id"].as_str().unwrap_or(""),
                                text_of(&part["content"]),
                            )),
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            Some("assistant") => {
                if message["model"]
                    .as_str()
                    .is_some_and(|m| m != "<synthetic>")
                {
                    imported.model = message["model"].as_str().map(str::to_owned);
                }
                if record["isApiErrorMessage"] == true {
                    continue;
                }
                for part in message["content"].as_array().into_iter().flatten() {
                    match part["type"].as_str() {
                        Some("text") => {
                            let body = part["text"].as_str().unwrap_or("").to_owned();
                            if !body.trim().is_empty() {
                                imported.items.push(assistant(body, None));
                            }
                        }
                        Some("tool_use") => imported.items.push(call(
                            part["id"].as_str().unwrap_or("").to_owned(),
                            part["name"].as_str().unwrap_or("tool").to_owned(),
                            part["input"].to_string(),
                        )),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if imported.items.is_empty() {
        bail!("no user or assistant messages in the Claude session");
    }
    if let Some(title) = custom.or(generated) {
        imported.title = title;
    }
    finish(&mut imported);
    Ok(imported)
}

fn skip_claude_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.is_empty()
        || trimmed.starts_with("<command-")
        || trimmed.starts_with("<local-command")
        || trimmed.starts_with("<system-reminder>")
}

fn finish(imported: &mut Imported) {
    imported.items = complete_tool_calls(std::mem::take(&mut imported.items));
    if imported.title.is_empty() {
        imported.title =
            first_user_text(&imported.items).unwrap_or_else(|| "Imported session".to_owned());
    }
}

/// A Codex user message's text, without what Codex put there itself: where the rollout says
/// where each part came from (`content_item_metadata`, one entry a part), only the user's own
/// parts, so AGENTS.md and the harness's notes are not taken for something the user wrote.
fn typed_by_user(payload: &Value) -> String {
    let origins =
        payload["internal_chat_message_metadata_passthrough"]["content_item_metadata"].as_array();
    let Some(origins) = origins else {
        return text_of(&payload["content"]);
    };
    let parts: Vec<Value> = payload["content"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(origins)
        .filter(|(_, origin)| origin["provenance"]["type"] == "user")
        .map(|(part, _)| part.clone())
        .collect();
    text_of(&Value::Array(parts))
}

pub fn complete_tool_calls(items: Vec<Item>) -> Vec<Item> {
    let answered: HashSet<String> = items
        .iter()
        .filter_map(|item| match item {
            Item::FunctionCallOutput(output) => Some(output.call_id.clone()),
            _ => None,
        })
        .collect();
    let mut out = Vec::with_capacity(items.len());
    let mut pending: Vec<String> = Vec::new();
    for item in items {
        if !matches!(item, Item::FunctionCall(_) | Item::FunctionCallOutput(_)) {
            for call_id in pending.drain(..) {
                out.push(Item::function_call_output(call_id, MISSING_RESULT));
            }
        }
        if let Item::FunctionCall(call) = &item
            && !answered.contains(&call.call_id)
        {
            pending.push(call.call_id.clone());
        }
        out.push(item);
    }
    for call_id in pending {
        out.push(Item::function_call_output(call_id, MISSING_RESULT));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODEX: &str = r#"{"timestamp":"2026-09-04T14:57:11.361Z","ordinal":0,"type":"session_meta","payload":{"session_id":"s1","cwd":"/work/repo","originator":"codex_work_desktop","model_provider":"openai"}}
{"timestamp":"t","ordinal":1,"type":"event_msg","payload":{"type":"task_started","turn_id":"turn1"}}
{"timestamp":"t","ordinal":2,"type":"response_item","payload":{"type":"message","id":"msg_dev","role":"developer","content":[{"type":"input_text","text":"<app-context>desktop context</app-context>"}]}}
{"timestamp":"t","ordinal":3,"type":"response_item","payload":{"type":"message","id":"msg_env","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd=/work/repo</environment_context>"}]}}
{"timestamp":"t","ordinal":4,"type":"response_item","payload":{"type":"message","id":"msg_u","role":"user","content":[{"type":"input_text","text":"Find the retry bug"}]}}
{"timestamp":"t","ordinal":5,"type":"turn_context","payload":{"turn_id":"turn1","cwd":"/work/repo","model":"gpt-5.5"}}
{"timestamp":"t","ordinal":6,"type":"response_item","payload":{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"gAAAA"}}
{"timestamp":"t","ordinal":7,"type":"response_item","payload":{"type":"custom_tool_call","id":"ctc_1","status":"completed","call_id":"call_1","name":"exec","input":"rg retry src"}}
{"timestamp":"t","ordinal":8,"type":"response_item","payload":{"type":"custom_tool_call_output","id":"ctco_1","call_id":"call_1","output":[{"type":"input_text","text":"src/a.rs:3: retry"}]}}
{"timestamp":"t","ordinal":9,"type":"response_item","payload":{"type":"function_call","id":"fc_2","call_id":"call_2","name":"shell","arguments":"{\"command\":[\"cat\",\"src/a.rs\"]}"}}
{"timestamp":"t","ordinal":10,"type":"response_item","payload":{"type":"message","id":"msg_a","role":"assistant","content":[{"type":"output_text","text":"The retry loop is in src/a.rs."}]}}
{"timestamp":"t","ordinal":11,"type":"token_usage_record","payload":{"usage":{"input_tokens":10}}}
"#;

    #[test]
    fn codex_import_preserves_assistant_phase() {
        for phase in [
            None,
            Some("commentary"),
            Some("final_answer"),
            Some("future_phase"),
        ] {
            let mut payload = serde_json::json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "reply"}],
            });
            if let Some(phase) = phase {
                payload["phase"] = serde_json::json!(phase);
            }
            let transcript = format!(
                "{}\n{}",
                serde_json::json!({"type": "session_meta", "payload": {"cwd": "/work/repo"}}),
                serde_json::json!({"type": "response_item", "payload": payload}),
            );
            let imported = parse_codex(&transcript).unwrap();
            let [Item::Message(message)] = imported.items.as_slice() else {
                panic!("assistant message must be imported");
            };
            assert_eq!(message.phase.as_deref(), phase);
        }
    }

    #[test]
    fn codex_rollout_keeps_conversation_and_tool_calls_and_drops_injected_context() {
        let imported = parse_codex(CODEX).unwrap();
        assert_eq!(imported.cwd.as_deref(), Some("/work/repo"));
        assert_eq!(imported.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(imported.title, "Find the retry bug");
        let kinds: Vec<&str> = imported.items.iter().map(Item::kind_name).collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "function_call",
                "function_call_output",
                "function_call",
                "function_call_output",
                "assistant"
            ]
        );
        assert!(
            matches!(&imported.items[1], Item::FunctionCall(c) if c.name == "exec" && c.arguments.contains("rg retry src"))
        );
        assert!(
            matches!(&imported.items[4], Item::FunctionCallOutput(o) if o.call_id == "call_2" && o.output == MISSING_RESULT)
        );
        let text = serde_json::to_string(&imported.items).unwrap();
        assert!(
            !text.contains("gAAAA"),
            "encrypted reasoning must not be imported"
        );
        assert!(!text.contains("app-context"));
    }

    const CURSOR: &str = r#"{"role":"user","message":{"content":[{"type":"text","text":"<timestamp>Tuesday, Sep 8, 2026</timestamp>\n<user_query>\nreview the plan\n</user_query>"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"Reading the plan first.\n"},{"type":"tool_use","name":"Read","input":{"path":"/repo/PLAN.md"}}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"The plan is fine."}]}}
{"type":"turn_ended","status":"success"}
{"role":"user","message":{"content":[{"type":"text","text":"<system_reminder>ask mode</system_reminder><user_query>\nthanks\n</user_query>"}]}}
"#;

    #[test]
    fn cursor_transcript_strips_envelopes_and_synthesizes_tool_results() {
        let imported = parse_cursor(CURSOR).unwrap();
        assert_eq!(imported.title, "review the plan");
        let kinds: Vec<&str> = imported.items.iter().map(Item::kind_name).collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "assistant",
                "function_call",
                "function_call_output",
                "assistant",
                "user"
            ]
        );
        assert!(
            matches!(&imported.items[2], Item::FunctionCall(c) if c.name == "Read" && c.arguments.contains("PLAN.md"))
        );
        assert!(
            matches!(&imported.items[3], Item::FunctionCallOutput(o) if o.output == MISSING_RESULT)
        );
        assert!(
            matches!(&imported.items[5], Item::Message(m) if serde_json::to_string(&m.content).unwrap().contains("\"thanks\""))
        );
        let text = serde_json::to_string(&imported.items).unwrap();
        assert!(!text.contains("timestamp>"));
        assert!(!text.contains("system_reminder"));
    }

    const CLAUDE: &str = r#"{"type":"queue-operation","operation":"enqueue","sessionId":"s"}
{"type":"user","cwd":"/work/repo","isSidechain":false,"message":{"role":"user","content":[{"type":"text","text":"Fix the flaky test"}]}}
{"type":"assistant","cwd":"/work/repo","isSidechain":false,"message":{"model":"claude-x","role":"assistant","content":[{"type":"thinking","thinking":"hmm","signature":"sig"},{"type":"text","text":"Looking."},{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"cargo test"}}]}}
{"type":"user","cwd":"/work/repo","isSidechain":false,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"1 failed"}]}}
{"type":"user","cwd":"/work/repo","isSidechain":true,"message":{"role":"user","content":[{"type":"text","text":"subagent prompt"}]}}
{"type":"user","cwd":"/work/repo","isMeta":true,"message":{"role":"user","content":"<command-name>/clear</command-name>"}}
{"type":"assistant","cwd":"/work/repo","message":{"model":"claude-x","role":"assistant","content":[{"type":"text","text":"Fixed it."}]}}
{"type":"last-prompt","sessionId":"s"}
"#;

    #[test]
    fn claude_session_maps_blocks_and_skips_sidechains_and_meta() {
        let imported = parse_claude(CLAUDE).unwrap();
        assert_eq!(imported.cwd.as_deref(), Some("/work/repo"));
        assert_eq!(imported.model.as_deref(), Some("claude-x"));
        let kinds: Vec<&str> = imported.items.iter().map(Item::kind_name).collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "assistant",
                "function_call",
                "function_call_output",
                "assistant"
            ]
        );
        assert!(
            matches!(&imported.items[3], Item::FunctionCallOutput(o) if o.call_id == "toolu_1" && o.output == "1 failed")
        );
        let text = serde_json::to_string(&imported.items).unwrap();
        assert!(!text.contains("subagent prompt"));
        assert!(!text.contains("/clear"));
        assert!(!text.contains("\"hmm\""));
    }

    #[test]
    fn discovery_finds_sessions_for_a_workspace_in_all_three_stores() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cwd = root.join("work/repo");
        fs_err::create_dir_all(&cwd).unwrap();
        let codex = root.join("codex/sessions/2026/09/04");
        fs_err::create_dir_all(&codex).unwrap();
        let json_path = |p: &Path| {
            let encoded = serde_json::to_string(p.to_str().unwrap()).unwrap();
            encoded[1..encoded.len() - 1].to_owned()
        };
        fs_err::write(
            codex.join("rollout-a.jsonl"),
            CODEX.replace("/work/repo", &json_path(&cwd)),
        )
        .unwrap();
        fs_err::write(codex.join("rollout-other.jsonl"), CODEX).unwrap();
        let cursor = root
            .join("cursor/projects")
            .join(encode_project_path(&cwd, false))
            .join("agent-transcripts/abc");
        fs_err::create_dir_all(&cursor).unwrap();
        fs_err::write(cursor.join("abc.jsonl"), CURSOR).unwrap();
        let claude = root
            .join("claude/projects")
            .join(encode_project_path(&cwd, true));
        fs_err::create_dir_all(&claude).unwrap();
        fs_err::write(
            claude.join("s.jsonl"),
            CLAUDE.replace("/work/repo", &json_path(&cwd)),
        )
        .unwrap();
        let roots = Roots {
            codex: root.join("codex"),
            cursor: root.join("cursor"),
            claude: root.join("claude"),
        };
        let found = discover(&roots, &cwd);
        let sources: Vec<Source> = found.iter().map(|c| c.source).collect();
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(sources.contains(&Source::Codex));
        assert!(sources.contains(&Source::Cursor));
        assert!(sources.contains(&Source::Claude));
        assert!(
            found
                .iter()
                .all(|c| !c.title.is_empty() && !c.modified.is_empty())
        );
        let codex_candidate = found.iter().find(|c| c.source == Source::Codex).unwrap();
        assert_eq!(codex_candidate.title, "Find the retry bug");
        let loaded = load(Source::Codex, Path::new(&codex_candidate.path)).unwrap();
        assert_eq!(loaded.items.len(), 6);
    }

    #[test]
    fn codex_keeps_only_what_the_user_wrote_where_the_rollout_says_who_wrote_it() {
        let meta = serde_json::json!({"type": "session_meta", "payload": {"cwd": "/work/repo"}});
        let message = |parts: &[(&str, &str)]| {
            serde_json::json!({"type": "response_item", "payload": {
                "type": "message",
                "role": "user",
                "content": parts.iter().map(|(text, _)| serde_json::json!({"type": "input_text", "text": text})).collect::<Vec<_>>(),
                "internal_chat_message_metadata_passthrough": {"content_item_metadata":
                    parts.iter().map(|(_, from)| serde_json::json!({"provenance": {"type": from}})).collect::<Vec<_>>()},
            }})
        };
        let transcript = [
            meta,
            message(&[
                ("# Repository instructions", "agents_md"),
                ("<env/>", "harness"),
            ]),
            message(&[("<page/>", "harness")]),
            message(&[("Tidy the README", "user")]),
        ]
        .map(|line| line.to_string())
        .join("\n");
        let imported = parse_codex(&transcript).unwrap();
        assert_eq!(imported.title, "Tidy the README");
        let kinds: Vec<&str> = imported.items.iter().map(Item::kind_name).collect();
        assert_eq!(
            kinds,
            vec!["user"],
            "only the user's own message is imported"
        );
    }

    #[test]
    fn claude_is_named_by_what_the_user_wrote_not_a_compaction_summary() {
        let transcript = [
            serde_json::json!({"type": "user", "cwd": "/work/repo", "isCompactSummary": true, "isVisibleInTranscriptOnly": true,
                "message": {"role": "user", "content": "Summary of the earlier conversation"}}),
            serde_json::json!({"type": "user", "cwd": "/work/repo",
                "message": {"role": "user", "content": [{"type": "text", "text": "Now ship it"}]}}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        let imported = parse_claude(&transcript).unwrap();
        assert_eq!(imported.title, "Now ship it");
        // The summary stays: it is what the continued session built on.
        assert_eq!(imported.items.len(), 2);
    }

    #[test]
    fn sessions_wear_the_titles_their_tools_gave_them() {
        // Claude Code: the user's own title over the one it generated, the last of each holding.
        let claude = [
            serde_json::json!({"type": "user", "cwd": "/w", "message": {"role": "user", "content": "first words"}}),
            serde_json::json!({"type": "ai-title", "aiTitle": "Generated title"}),
            serde_json::json!({"type": "custom-title", "customTitle": "Old name"}),
            serde_json::json!({"type": "custom-title", "customTitle": "Renamed by the user"}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        assert_eq!(parse_claude(&claude).unwrap().title, "Renamed by the user");
        let generated = claude.lines().take(2).collect::<Vec<_>>().join("\n");
        assert_eq!(parse_claude(&generated).unwrap().title, "Generated title");

        // Codex: the session index's last name for the rollout's id; its subagents are left out.
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots {
            codex: dir.path().join("codex"),
            cursor: dir.path().join("cursor"),
            claude: dir.path().join("claude"),
        };
        let work = dir.path().join("work");
        fs_err::create_dir_all(&work).unwrap();
        let sessions = roots.codex.join("sessions");
        fs_err::create_dir_all(&sessions).unwrap();
        let work_json = {
            let encoded = serde_json::to_string(work.to_str().unwrap()).unwrap();
            encoded[1..encoded.len() - 1].to_owned()
        };
        let rollout = |id: &str, source: serde_json::Value| {
            CODEX.replacen(
                r#""payload":{"session_id":"s1","cwd":"/work/repo""#,
                &format!(r#""payload":{{"id":"{id}","source":{source},"cwd":"{work_json}""#,),
                1,
            )
        };
        fs_err::write(
            sessions.join("a.jsonl"),
            rollout("a", serde_json::json!("vscode")),
        )
        .unwrap();
        fs_err::write(
            sessions.join("b.jsonl"),
            rollout("b", serde_json::json!({"subagent": {"other": "guardian"}})),
        )
        .unwrap();
        fs_err::write(
            roots.codex.join("session_index.jsonl"),
            [
                serde_json::json!({"id": "a", "thread_name": "First name"}),
                serde_json::json!({"id": "a", "thread_name": "Fix the retry loop"}),
                serde_json::json!({"id": "b", "thread_name": "Guardian review"}),
            ]
            .map(|line| line.to_string())
            .join("\n"),
        )
        .unwrap();
        let found = discover_recent(&roots, 10);
        let titles: Vec<&str> = found.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, vec!["Fix the retry loop"]);
    }

    #[test]
    fn recent_discovery_bounds_its_reading_not_only_its_results() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots {
            codex: dir.path().join("codex"),
            cursor: dir.path().join("cursor"),
            claude: dir.path().join("claude"),
        };
        let work = dir.path().join("work");
        fs_err::create_dir_all(&work).unwrap();
        let sessions = roots.codex.join("sessions");
        fs_err::create_dir_all(&sessions).unwrap();
        let at = |path: &Path, age: u64| {
            fs_err::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::now() - std::time::Duration::from_secs(age))
                .unwrap();
        };
        let meta = |source: serde_json::Value| {
            serde_json::json!({"type": "session_meta", "payload": {"cwd": work, "source": source}})
                .to_string()
        };
        // The oldest session is the one to offer.
        let wanted = sessions.join("wanted.jsonl");
        let work_json = {
            let encoded = serde_json::to_string(work.to_str().unwrap()).unwrap();
            encoded[1..encoded.len() - 1].to_owned()
        };
        fs_err::write(&wanted, CODEX.replace("/work/repo", &work_json)).unwrap();
        at(&wanted, 1000);
        // Newer, and ruled out from their first line: they cost no reading of their history.
        for index in 0..20 {
            let path = sessions.join(format!("subagent-{index}.jsonl"));
            fs_err::write(
                &path,
                meta(serde_json::json!({"subagent": {"other": "guardian"}})),
            )
            .unwrap();
            at(&path, 10 + index);
        }
        assert_eq!(discover_recent(&roots, 1).len(), 1);
        // Newer still, and readable but empty: each costs a read, and only `limit * 3` are read.
        for index in 0..20 {
            let path = sessions.join(format!("empty-{index}.jsonl"));
            fs_err::write(&path, meta(serde_json::json!("vscode"))).unwrap();
            at(&path, index);
        }
        assert!(discover_recent(&roots, 1).is_empty());
        assert_eq!(discover_recent(&roots, 10).len(), 1);
    }

    /// Only regular files are read: a symlinked folder that loops back is never followed, and a
    /// FIFO or a symlink named `.jsonl`, or a FIFO in place of Codex's session index, is never
    /// opened, so discovery neither recurses forever nor blocks on a pipe no one writes.
    #[cfg(unix)]
    #[test]
    fn recent_discovery_reads_only_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots {
            codex: dir.path().join("codex"),
            cursor: dir.path().join("cursor"),
            claude: dir.path().join("claude"),
        };
        let work = dir.path().join("work");
        fs_err::create_dir_all(&work).unwrap();
        let sessions = roots.codex.join("sessions");
        fs_err::create_dir_all(&sessions).unwrap();
        let real = sessions.join("real.jsonl");
        fs_err::write(&real, CODEX.replace("/work/repo", work.to_str().unwrap())).unwrap();
        std::os::unix::fs::symlink(&sessions, sessions.join("loop")).unwrap();
        std::os::unix::fs::symlink(&real, sessions.join("link.jsonl")).unwrap();
        let fifo = |path: PathBuf| {
            let made = std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap();
            assert!(made.success(), "mkfifo {}", path.display());
        };
        fifo(sessions.join("pipe.jsonl"));
        fifo(roots.codex.join("session_index.jsonl"));
        let project = roots.claude.join("projects/p");
        fs_err::create_dir_all(&project).unwrap();
        fifo(project.join("pipe.jsonl"));
        let found = discover_recent(&roots, 10);
        assert_eq!(
            found
                .iter()
                .map(|each| each.path.as_str())
                .collect::<Vec<_>>(),
            [real.to_str().unwrap()]
        );
    }

    #[test]
    fn recent_discovery_spans_projects_newest_first_and_skips_lost_folders() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots {
            codex: dir.path().join("codex"),
            cursor: dir.path().join("cursor"),
            claude: dir.path().join("claude"),
        };
        let [one, two, gone] = ["one", "two", "gone"].map(|name| dir.path().join(name));
        fs_err::create_dir_all(&one).unwrap();
        fs_err::create_dir_all(&two).unwrap();
        let codex = roots.codex.join("sessions/2026/11/24");
        fs_err::create_dir_all(&codex).unwrap();
        let write = |path: PathBuf, text: String, age: u64| {
            fs_err::create_dir_all(path.parent().unwrap()).unwrap();
            fs_err::write(&path, text).unwrap();
            let at = SystemTime::now() - std::time::Duration::from_secs(age);
            fs_err::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(at)
                .unwrap();
        };
        let json_path = |p: &Path| {
            let encoded = serde_json::to_string(p.to_str().unwrap()).unwrap();
            encoded[1..encoded.len() - 1].to_owned()
        };
        write(
            codex.join("rollout-a.jsonl"),
            CODEX.replace("/work/repo", &json_path(&one)),
            30,
        );
        write(
            roots.claude.join("projects/-two/s.jsonl"),
            CLAUDE.replace("/work/repo", &json_path(&two)),
            10,
        );
        // A session whose folder is gone cannot be opened, so it is not offered.
        write(
            roots.claude.join("projects/-gone/s.jsonl"),
            CLAUDE.replace("/work/repo", &json_path(&gone)),
            5,
        );
        let found = discover_recent(&roots, 10);
        let summary: Vec<(Source, Option<String>)> =
            found.iter().map(|c| (c.source, c.cwd.clone())).collect();
        assert_eq!(
            summary,
            vec![
                (Source::Claude, Some(two.to_string_lossy().into_owned())),
                (Source::Codex, Some(one.to_string_lossy().into_owned())),
            ]
        );
        assert_eq!(discover_recent(&roots, 1).len(), 1);
    }

    #[test]
    fn discovery_keeps_more_than_one_hundred_sessions_searchable() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("workspace");
        fs_err::create_dir_all(&cwd).unwrap();
        let roots = Roots {
            codex: dir.path().join("codex"),
            cursor: dir.path().join("cursor"),
            claude: dir.path().join("claude"),
        };
        let codex = roots.codex.join("sessions");
        let cursor = roots
            .cursor
            .join("projects")
            .join(encode_project_path(&cwd, false))
            .join("agent-transcripts");
        fs_err::create_dir_all(&codex).unwrap();
        fs_err::create_dir_all(&cursor).unwrap();
        let cwd_json = {
            let encoded = serde_json::to_string(cwd.to_str().unwrap()).unwrap();
            encoded[1..encoded.len() - 1].to_owned()
        };
        let transcript = CODEX.replace("/work/repo", &cwd_json);
        for index in 0..110 {
            fs_err::write(codex.join(format!("rollout-{index}.jsonl")), &transcript).unwrap();
            fs_err::write(cursor.join(format!("session-{index}.jsonl")), CURSOR).unwrap();
        }
        let found = discover(&roots, &cwd);
        assert_eq!(found.len(), 220);
        for source in [Source::Codex, Source::Cursor] {
            assert_eq!(
                found
                    .iter()
                    .filter(|candidate| candidate.source == source)
                    .count(),
                110
            );
        }
        assert!(
            found
                .windows(2)
                .all(|pair| pair[0].modified >= pair[1].modified)
        );
    }

    #[test]
    fn project_path_encoding_matches_cursor_and_claude_conventions() {
        let path = Path::new("/Users/ada/code/mono.repo");
        assert_eq!(encode_project_path(path, false), "Users-ada-code-mono-repo");
        assert_eq!(encode_project_path(path, true), "-Users-ada-code-mono-repo");
    }
}
