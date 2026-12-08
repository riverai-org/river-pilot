use std::{future::Future, path::Path, pin::Pin, time::Duration};

use anyhow::Result;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    ops::Executor,
    policy::{Class, Policy},
};

pub const DEFAULT_MAX_OUTPUT: usize = 20_000;
pub const MAX_OUTPUT: usize = 200_000;
pub const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 600;

#[derive(Clone, Debug)]
pub struct Spec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub class: Class,
}

impl Spec {
    pub fn definition(&self) -> Value {
        json!({
            "type": "function",
            "name": self.name,
            "description": self.description,
            "parameters": self.parameters,
            "strict": false,
        })
    }
}

/// A decoded built-in tool call. It stays in this process: transcripts keep
/// the raw tool arguments, so its serialized form may change.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Shell {
        command: String,
        max_output: usize,
        timeout_secs: u64,
    },
    Search(crate::search::Args),
    ReadFile {
        path: String,
        offset: usize,
        #[serde(default)]
        byte_offset: Option<u64>,
        limit: usize,
        max_output: usize,
    },
    EditFile {
        edits: Vec<Edit>,
    },
    WriteFile {
        path: String,
        content: String,
    },
    ViewImage {
        path: String,
    },
    SkillUse {
        name: String,
    },
    Compact,
    Host {
        name: String,
        arguments: Value,
    },
}

impl Operation {
    /// The paths a file tool reads, writes, or searches, as the call gave them.
    fn paths_mut(&mut self) -> Vec<&mut String> {
        match self {
            Operation::ReadFile { path, .. }
            | Operation::WriteFile { path, .. }
            | Operation::ViewImage { path } => vec![path],
            Operation::EditFile { edits } => edits.iter_mut().map(|edit| &mut edit.path).collect(),
            Operation::Search(args) => args.paths.iter_mut().collect(),
            Operation::Shell { .. }
            | Operation::SkillUse { .. }
            | Operation::Compact
            | Operation::Host { .. } => Vec::new(),
        }
    }

    /// Whether a path of this file tool starts with `$TMPDIR` (`tmpdir::expand`).
    pub fn names_tmpdir(&self) -> bool {
        let names = |path: &String| crate::tmpdir::expand(path, Path::new("/")).is_some();
        match self {
            Operation::ReadFile { path, .. }
            | Operation::WriteFile { path, .. }
            | Operation::ViewImage { path } => names(path),
            Operation::EditFile { edits } => edits.iter().any(|edit| names(&edit.path)),
            Operation::Search(args) => args.paths.iter().any(names),
            Operation::Shell { .. }
            | Operation::SkillUse { .. }
            | Operation::Compact
            | Operation::Host { .. } => false,
        }
    }

    /// This operation with each path's leading `$TMPDIR` replaced by the
    /// thread's own `tmpdir`, as the shell the agent was told to use it in
    /// would: the file tools run no shell. `None` when `tmpdir` is not UTF-8.
    pub fn in_tmpdir(mut self, tmpdir: &Path) -> Option<Self> {
        tmpdir.to_str()?;
        for path in self.paths_mut() {
            if let Some(expanded) = crate::tmpdir::expand(path, tmpdir) {
                *path = expanded;
            }
        }
        Some(self)
    }
}

/// One exact-string replacement in the file at `path`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Edit {
    pub path: String,
    pub old: String,
    pub new: String,
    pub replace_all: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Edit {
        path: String,
        added: u32,
        removed: u32,
    },
    Command {
        text: String,
        exit_code: Option<i32>,
    },
    SkillRead {
        path: String,
    },
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Outcome {
    pub output: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, with = "image_base64")]
    pub image: Option<(String, Vec<u8>)>,
    #[serde(default)]
    pub effects: Vec<Effect>,
}

mod image_base64 {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(
        image: &Option<(String, Vec<u8>)>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        image
            .as_ref()
            .map(|(media_type, bytes)| (media_type, STANDARD.encode(bytes)))
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<(String, Vec<u8>)>, D::Error> {
        let Some((media_type, encoded)) = Option::<(String, String)>::deserialize(deserializer)?
        else {
            return Ok(None);
        };
        let bytes = STANDARD.decode(encoded).map_err(D::Error::custom)?;
        Ok(Some((media_type, bytes)))
    }
}

/// A child result awaiting the thread's review: the child and the delivery
/// the review is of, so the child's next result is a new review.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PendingReview {
    pub thread: String,
    /// `None` for a result from an owner from before deliveries had ids.
    pub delivery: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Approval {
    pub id: String,
    pub call_id: String,
    pub tool: String,
    pub arguments: Value,
    /// The class of the call, which the policy asks about.
    pub class: Class,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Host: Send + Sync {
    fn specs(&self) -> Vec<Spec>;
    /// `input_id` identifies the user message seen by the originating model call, even after a steer.
    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        input_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value>>;
    fn approve<'a>(&'a self, request: Approval) -> BoxFuture<'a, bool>;

    /// The approval policy now; read before every tool call so a change
    /// applies to the next call.
    fn policy(&self) -> Policy;

    /// The current workspace binding, refreshed before each model call.
    fn workspace(&self) -> Result<Option<std::path::PathBuf>> {
        Ok(None)
    }

    /// The executor for the current workspace binding, refreshed before each
    /// model call. `None` keeps the executor the session started with.
    fn executor(&self) -> BoxFuture<'_, Result<Option<std::sync::Arc<dyn Executor>>>> {
        Box::pin(async { Ok(None) })
    }

    /// Saved thread instructions, refreshed before each model call. None keeps the session's instructions.
    fn thread_instructions(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// The thread's scratchpad, refreshed before each model call. None keeps the session's scratchpad.
    fn scratchpad(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// The memory layer this thread sees, rendered by the host and refreshed
    /// before each model call. `None` or empty means none: the coordinator
    /// then appends an explicit empty copy over any earlier one, so a host
    /// that stops supplying memories withdraws them from the next call on.
    fn memories(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Durable peer updates and user answers consumed at a safe model-call
    /// boundary. The host records them before returning; a user message with
    /// an id becomes the turn's input, as one sent to the session does.
    fn updates(&self) -> Result<Vec<crate::item::Item>> {
        Ok(Vec::new())
    }

    fn has_updates(&self) -> Result<bool> {
        Ok(false)
    }

    /// Child results that still need this thread's review and acceptance,
    /// each as the child and the delivery awaiting review, so a child's next
    /// result is a new review rather than the one already reminded of.
    fn pending_reviews(&self) -> Result<Vec<PendingReview>> {
        Ok(Vec::new())
    }

    /// Whether this turn may end silently, including after a user message was delivered by a tool.
    fn quiet_turn(&self) -> Result<bool> {
        Ok(false)
    }

    /// Whether a pending user decision permits ending without a completion reply.
    fn awaiting_user(&self) -> Result<bool> {
        Ok(false)
    }

    /// The timeout a host call ends by on its own, such as watching a pull
    /// request; `None` for a call with no bound of its own. No heartbeat
    /// fires while a running call is within its timeout.
    fn own_timeout(&self, _name: &str, _arguments: &Value) -> Option<Duration> {
        None
    }

    /// Whether the thread asked the user something it needs the answer to.
    /// Unlike `awaiting_user`, the thread keeps reading updates meanwhile.
    fn awaits_answer(&self) -> Result<bool> {
        Ok(false)
    }

    /// The thread's stored history, which a loop that released its own
    /// (`Settings::release_after`) reloads before its next input. Only a
    /// host that sets `release_after` is asked.
    fn history(&self) -> BoxFuture<'_, Result<crate::History>> {
        Box::pin(async { anyhow::bail!("this host keeps no history to reload") })
    }

    /// Called once the loop has dropped the thread's history, so the host
    /// can give the freed memory back to the system.
    fn released(&self) {}
}

#[derive(Deserialize, JsonSchema)]
struct BashArgs {
    /// The shell command to execute with bash -lc in the workspace.
    command: String,
    /// Five to ten words saying what the command does, shown to the user as the title of the run.
    #[serde(default)]
    #[expect(dead_code)]
    description: Option<String>,
    /// Maximum characters returned per output field; longer output keeps head and tail around a marker and names the full capture file.
    #[serde(default)]
    max_output_length: Option<usize>,
    /// Seconds before the command is killed. Defaults to 600.
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
struct ReadFileArgs {
    /// File path, absolute or relative to the workspace.
    path: String,
    /// 1-based line to start from.
    #[serde(default)]
    offset: Option<usize>,
    /// Zero-based byte position, overriding offset. Must be a UTF-8 boundary. Use the continuation byte_offset to page long lines.
    #[serde(default)]
    byte_offset: Option<u64>,
    /// Maximum lines to return.
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct EditFileArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    old_string: Option<String>,
    #[serde(default)]
    new_string: Option<String>,
    #[serde(default)]
    replace_all: bool,
    #[serde(default)]
    edits: Vec<EditArgs>,
}

/// Schema advertised to models for `edit_file`. Requiring `edits` avoids an
/// empty `required: []` top-level object while `translate` keeps accepting
/// legacy single-edit arguments for backwards compatibility.
#[derive(JsonSchema)]
struct EditFileSchema {
    /// Ordered list of exact string replacements to apply atomically.
    #[expect(dead_code)]
    edits: Vec<EditArgs>,
}

#[derive(Deserialize, JsonSchema)]
struct EditArgs {
    /// File path, absolute or relative to the workspace.
    path: String,
    /// Exact text to replace. Must match exactly once unless replace_all is set.
    old_string: String,
    /// Replacement text.
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

impl From<EditArgs> for Edit {
    fn from(args: EditArgs) -> Self {
        Edit {
            path: args.path,
            old: args.old_string,
            new: args.new_string,
            replace_all: args.replace_all,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct WriteFileArgs {
    /// File path, absolute or relative to the workspace. Parent directories are created.
    path: String,
    content: String,
}

#[derive(Deserialize, JsonSchema)]
struct ViewImageArgs {
    /// Image path, absolute or relative to the workspace.
    path: String,
}

#[derive(Deserialize, JsonSchema)]
struct SkillUseArgs {
    /// Exact name of a listed skill.
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CompactArgs {}

fn parameters(mut schema: Value) -> Value {
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.remove("title");
    }
    schema
}

pub fn builtin_specs() -> Vec<Spec> {
    let bash_description = if cfg!(windows) {
        "Run a PowerShell command (pwsh or powershell.exe -NoProfile -NonInteractive -Command) in the workspace in the background. Independent commands may be issued as parallel tool calls in one turn. Child processes are killed when the command finishes or is canceled. For scratch files use `$env:TEMP`; never a fixed shared path."
    } else {
        "Run a shell command in the workspace in the background. Independent commands may be issued as parallel tool calls in one turn. Child processes are killed when the command finishes or is canceled. For scratch files use `$TMPDIR` or `mktemp`; never a fixed path under /tmp, which other threads share."
    };
    vec![
        Spec {
            name: "bash".into(),
            description: bash_description.into(),
            parameters: parameters(serde_json::to_value(schema_for!(BashArgs)).unwrap_or_default()),
            class: Class::Shell,
        },
        Spec {
            name: "search".into(),
            description: "Search file contents with ripgrep. Prefer this over shell grep for repository searches. Returns JSON with workspace root, paths, 1-based lines and UTF-16 columns, match/context text, and explicit truncation. Uses ripgrep ignore/glob rules, includes hidden files except .git, and does not follow directory symlinks. Requires rg on PATH.".into(),
            parameters: parameters(serde_json::to_value(schema_for!(crate::search::Args)).unwrap_or_default()),
            class: Class::Read,
        },
        Spec {
            name: "read_file".into(),
            description: "Read a text file, optionally a line range. Prefer this over cat for files you intend to edit.".into(),
            parameters: parameters(serde_json::to_value(schema_for!(ReadFileArgs)).unwrap_or_default()),
            class: Class::Read,
        },
        Spec {
            name: "edit_file".into(),
            description: "Replace exact strings in files you have read; old_string must match exactly once unless replace_all is true. Pass one or more changes, in one or more files, in edits: they apply in order, and if one fails, no file changes.".into(),
            parameters: parameters(serde_json::to_value(schema_for!(EditFileSchema)).unwrap_or_default()),
            class: Class::Edit,
        },
        Spec {
            name: "write_file".into(),
            description: "Create or overwrite a file with the given content.".into(),
            parameters: parameters(serde_json::to_value(schema_for!(WriteFileArgs)).unwrap_or_default()),
            class: Class::Edit,
        },
        Spec {
            name: "view_image".into(),
            description: "View a local PNG, JPEG, GIF, or WebP image. The image arrives in your next turn.".into(),
            parameters: parameters(serde_json::to_value(schema_for!(ViewImageArgs)).unwrap_or_default()),
            class: Class::Read,
        },
        Spec {
            name: "compact".into(),
            description: "Request context compaction at the next safe model-call boundary, without stopping running tools. Bypasses the automatic usage threshold. The result reports whether compaction was requested, not completed; short history may have nothing to compact. Continue unfinished work after compaction.".into(),
            parameters: parameters(serde_json::to_value(schema_for!(CompactArgs)).unwrap_or_default()),
            class: Class::Read,
        },
        Spec {
            name: "skill_use".into(),
            description: "Load the full instructions of a listed skill by name.".into(),
            parameters: parameters(serde_json::to_value(schema_for!(SkillUseArgs)).unwrap_or_default()),
            class: Class::Read,
        },
    ]
}

/// The tools a session offers. A read-only session keeps only the builtins
/// that read the workspace; the host chooses its own tools for that session.
pub fn available(host: &dyn Host, read_only: bool) -> Vec<Spec> {
    builtin_specs()
        .into_iter()
        .filter(|spec| !read_only || READ_ONLY_BUILTINS.contains(&spec.name.as_str()))
        .chain(host.specs())
        .collect()
}

const READ_ONLY_BUILTINS: [&str; 5] = ["search", "read_file", "view_image", "compact", "skill_use"];

/// Whether `path` resolves, through symlinks, inside `root`.
fn inside(root: &std::path::Path, path: &std::path::Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|real| real.starts_with(root))
}

/// The skills a session may load. A read-only session sees only skills whose
/// files lie under `cwd`, such as the repository's own.
pub fn confine_skills(
    cwd: &std::path::Path,
    read_only: bool,
    skills: Vec<crate::skills::Skill>,
) -> Vec<crate::skills::Skill> {
    if !read_only {
        return skills;
    }
    let Ok(root) = std::fs::canonicalize(cwd) else {
        return Vec::new();
    };
    skills
        .into_iter()
        .filter(|skill| inside(&root, std::path::Path::new(&skill.path)))
        .collect()
}

/// The project documents a session may see. A read-only session sees only
/// documents whose real path lies under `cwd`, so ancestor `AGENTS.md` files
/// and symlinks out of the folder stay hidden.
pub fn confine_docs(
    cwd: &std::path::Path,
    read_only: bool,
    docs: Vec<(std::path::PathBuf, String)>,
) -> Vec<(std::path::PathBuf, String)> {
    if !read_only {
        return docs;
    }
    let Ok(root) = std::fs::canonicalize(cwd) else {
        return Vec::new();
    };
    docs.into_iter()
        .filter(|(path, _)| inside(&root, path))
        .collect()
}

/// Rejects an operation a read-only session may not run: anything but a
/// workspace read, a listed skill, or a host tool, or a read whose path
/// resolves, through symlinks, outside `cwd`.
pub fn confine(cwd: &std::path::Path, operation: &Operation) -> Result<(), String> {
    let paths: Vec<&str> = match operation {
        Operation::ReadFile { path, .. } | Operation::ViewImage { path } => vec![path.as_str()],
        Operation::Search(args) => args.paths.iter().map(String::as_str).collect(),
        Operation::Compact | Operation::Host { .. } | Operation::SkillUse { .. } => {
            return Ok(());
        }
        Operation::Shell { .. } | Operation::EditFile { .. } | Operation::WriteFile { .. } => {
            return Err("this session is read-only".to_owned());
        }
    };
    let root = std::fs::canonicalize(cwd)
        .map_err(|error| format!("resolving the workspace {}: {error}", cwd.display()))?;
    for path in paths {
        let resolved = std::fs::canonicalize(cwd.join(path))
            .map_err(|error| format!("resolving {path}: {error}"))?;
        if !resolved.starts_with(&root) {
            return Err(format!(
                "{path} is outside the workspace; this session may read only files under {}",
                root.display()
            ));
        }
    }
    Ok(())
}

pub fn translate(
    specs: &[Spec],
    name: &str,
    arguments: &str,
) -> Result<(Operation, Class), String> {
    let spec = specs
        .iter()
        .find(|spec| spec.name == name)
        .ok_or_else(|| format!("Tool {name} is not available"))?;
    let value: Value = if arguments.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(arguments)
            .map_err(|e| format!("{name}: arguments are not valid JSON: {e}"))?
    };
    let decode = |e: serde_json::Error| format!("{name}: invalid arguments: {e}");
    let operation = match name {
        "bash" => {
            let args: BashArgs = serde_json::from_value(value).map_err(decode)?;
            let max_output = args
                .max_output_length
                .unwrap_or(DEFAULT_MAX_OUTPUT)
                .clamp(1, MAX_OUTPUT);
            Operation::Shell {
                command: args.command,
                max_output,
                timeout_secs: args
                    .timeout_secs
                    .unwrap_or(DEFAULT_SHELL_TIMEOUT_SECS)
                    .max(1),
            }
        }
        "search" => Operation::Search(serde_json::from_value(value).map_err(decode)?),
        "read_file" => {
            let args: ReadFileArgs = serde_json::from_value(value).map_err(decode)?;
            Operation::ReadFile {
                path: args.path,
                offset: args.offset.unwrap_or(1).max(1),
                byte_offset: args.byte_offset,
                limit: args.limit.unwrap_or(2000).max(1),
                // Keep the continuation cursor inside the coordinator's output budget.
                max_output: DEFAULT_MAX_OUTPUT - 512,
            }
        }
        // Without `edits`, the single-edit form decodes as it always has.
        "edit_file" if value.get("edits").is_none_or(Value::is_null) => {
            let args: EditArgs = serde_json::from_value(value).map_err(decode)?;
            Operation::EditFile {
                edits: vec![args.into()],
            }
        }
        "edit_file" => {
            let args: EditFileArgs = serde_json::from_value(value).map_err(decode)?;
            let first = match (args.path, args.old_string, args.new_string) {
                (Some(path), Some(old_string), Some(new_string)) => Some(EditArgs {
                    path,
                    old_string,
                    new_string,
                    replace_all: args.replace_all,
                }),
                (None, None, None) => None,
                _ => {
                    return Err(
                        "edit_file: give path, old_string and new_string together".to_owned()
                    );
                }
            };
            let edits: Vec<Edit> = first
                .into_iter()
                .chain(args.edits)
                .map(Edit::from)
                .collect();
            if edits.is_empty() {
                return Err("edit_file: give path, old_string and new_string, or edits".to_owned());
            }
            Operation::EditFile { edits }
        }
        "write_file" => {
            let args: WriteFileArgs = serde_json::from_value(value).map_err(decode)?;
            Operation::WriteFile {
                path: args.path,
                content: args.content,
            }
        }
        "view_image" => {
            let args: ViewImageArgs = serde_json::from_value(value).map_err(decode)?;
            Operation::ViewImage { path: args.path }
        }
        "compact" => {
            if !value.is_object() {
                return Err("compact: arguments must be an empty object".to_owned());
            }
            serde_json::from_value::<CompactArgs>(value).map_err(decode)?;
            Operation::Compact
        }
        "skill_use" => {
            let args: SkillUseArgs = serde_json::from_value(value).map_err(decode)?;
            Operation::SkillUse { name: args.name }
        }
        other => Operation::Host {
            name: other.to_owned(),
            arguments: value,
        },
    };
    Ok((operation, spec.class))
}

pub fn bound_output(text: &str, limit: usize, capture: Option<&str>) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head_len = limit / 2;
    let tail_len = limit - head_len;
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text
        .chars()
        .rev()
        .take(tail_len)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let omitted = text.chars().count() - limit;
    let where_ = capture
        .map(|path| format!("; full output at {path}"))
        .unwrap_or_default();
    format!("{head}\n[... {omitted} characters omitted{where_} ...]\n{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoHost;
    impl Host for NoHost {
        fn specs(&self) -> Vec<Spec> {
            vec![Spec {
                name: "commit".into(),
                description: "".into(),
                parameters: json!({"type":"object"}),
                class: Class::Result,
            }]
        }
        fn call<'a>(
            &'a self,
            _: &'a str,
            _: Value,
            _: Option<&'a str>,
        ) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async { Ok(Value::Null) })
        }
        fn approve<'a>(&'a self, _: Approval) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }
        fn policy(&self) -> crate::policy::Policy {
            crate::policy::Policy::default()
        }
    }

    #[test]
    fn translate_validates_arguments_without_io() {
        let specs = available(&NoHost, false);
        let (op, class) = translate(&specs, "bash", r#"{"command":"ls"}"#).unwrap();
        assert_eq!(class, Class::Shell);
        assert!(
            matches!(op, Operation::Shell { max_output, .. } if max_output == DEFAULT_MAX_OUTPUT)
        );
        assert!(translate(&specs, "bash", r#"{"cmd":"ls"}"#).is_err());
        assert!(translate(&specs, "nope", "{}").is_err());
        let (op, _) = translate(&specs, "commit", r#"{"message":"m"}"#).unwrap();
        assert!(matches!(op, Operation::Host { name, .. } if name == "commit"));
    }

    #[test]
    fn edit_file_takes_one_edit_a_list_or_both_in_order() {
        let specs = available(&NoHost, false);
        let edit = |path: &str, old: &str, new: &str, replace_all| Edit {
            path: path.into(),
            old: old.into(),
            new: new.into(),
            replace_all,
        };
        let edits = |arguments: &str| match translate(&specs, "edit_file", arguments) {
            Ok((Operation::EditFile { edits }, Class::Edit)) => Ok(edits),
            other => Err(format!("{other:?}")),
        };
        assert_eq!(
            edits(r#"{"path":"a","old_string":"x","new_string":"y"}"#),
            Ok(vec![edit("a", "x", "y", false)])
        );
        assert_eq!(
            edits(
                r#"{"path":"a","old_string":"x","new_string":"y","replace_all":true,
                    "edits":[{"path":"b","old_string":"p","new_string":"q"}]}"#
            ),
            Ok(vec![edit("a", "x", "y", true), edit("b", "p", "q", false)])
        );
        assert_eq!(
            edits(
                r#"{"edits":[{"path":"b","old_string":"p","new_string":"q","replace_all":true}]}"#
            ),
            Ok(vec![edit("b", "p", "q", true)])
        );
        for invalid in [
            "{}",
            r#"{"edits":[]}"#,
            r#"{"path":"a","old_string":"x","edits":[]}"#,
            r#"{"edits":[{"path":"b","old_string":"p"}]}"#,
        ] {
            assert!(edits(invalid).is_err(), "{invalid}");
        }
        // The single-edit form reports a bad argument as its decoder does.
        let legacy = |arguments: &str| {
            let error = translate(&specs, "edit_file", arguments).unwrap_err();
            let value: Value = serde_json::from_str(arguments).unwrap();
            let decoded = serde_json::from_value::<EditArgs>(value).err().unwrap();
            assert_eq!(error, format!("edit_file: invalid arguments: {decoded}"));
        };
        legacy(r#"{"path":"a","old_string":"x"}"#);
        legacy(r#"{"path":"a","old_string":"x","new_string":null,"edits":null}"#);
    }

    #[test]
    fn edit_file_schema_requires_edits_and_preserves_property_order() {
        let specs = builtin_specs();
        let edit_spec = specs
            .iter()
            .find(|spec| spec.name == "edit_file")
            .expect("edit_file spec");
        assert_eq!(edit_spec.parameters["required"], json!(["edits"]));
        let item_props = edit_spec.parameters["properties"]["edits"]["items"]["properties"]
            .as_object()
            .or_else(|| edit_spec.parameters["$defs"]["EditArgs"]["properties"].as_object())
            .expect("edit item properties");
        let keys: Vec<&str> = item_props.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["path", "old_string", "new_string", "replace_all"]
        );
    }

    #[test]
    fn read_file_byte_offsets_remain_read_only_and_default_when_absent() {
        let specs = available(&NoHost, true);
        let (operation, class) = translate(
            &specs,
            "read_file",
            r#"{"path":"capture.json","byte_offset":1234}"#,
        )
        .unwrap();
        assert_eq!(class, Class::Read);
        assert!(matches!(
            operation,
            Operation::ReadFile {
                byte_offset: Some(1234),
                ..
            }
        ));
        let legacy =
            json!({"read_file": {"path": "a", "offset": 1, "limit": 2, "max_output": 1000}});
        let operation: Operation = serde_json::from_value(legacy).unwrap();
        assert!(matches!(
            operation,
            Operation::ReadFile {
                byte_offset: None,
                ..
            }
        ));
        let (operation, _) = translate(&specs, "read_file", r#"{"path":"a","offset":2}"#).unwrap();
        assert!(matches!(
            operation,
            Operation::ReadFile {
                offset: 2,
                byte_offset: None,
                ..
            }
        ));
        assert!(translate(&specs, "read_file", r#"{"path":"a","byte_offset":-1}"#).is_err());
    }

    #[test]
    fn compact_accepts_only_empty_arguments_and_needs_no_approval() {
        let specs = available(&NoHost, false);
        let (operation, class) = translate(&specs, "compact", "{}").unwrap();
        assert_eq!(operation, Operation::Compact);
        assert_eq!(class, Class::Read);
        assert!(!crate::policy::Policy::default().needs_approval(class));
        assert!(translate(&specs, "compact", r#"{"force":true}"#).is_err());
        assert!(translate(&specs, "compact", "null").is_err());
        assert!(translate(&specs, "compact", "[]").is_err());
    }

    #[test]
    fn read_only_sessions_offer_only_workspace_reads() {
        let names: Vec<String> = available(&NoHost, true)
            .into_iter()
            .map(|spec| spec.name)
            .collect();
        assert_eq!(
            names,
            [
                "search",
                "read_file",
                "view_image",
                "compact",
                "skill_use",
                "commit"
            ]
        );
        let specs = available(&NoHost, true);
        assert!(translate(&specs, "bash", r#"{"command":"ls"}"#).is_err());
        assert!(translate(&specs, "write_file", r#"{"path":"a","content":""}"#).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn confine_rejects_reads_that_resolve_outside_the_workspace() {
        let outside = tempfile::tempdir().unwrap();
        fs_err::write(outside.path().join("secret"), "s").unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        fs_err::create_dir(root.join("src")).unwrap();
        fs_err::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), root.join("link")).unwrap();
        let read = |path: &str| Operation::ReadFile {
            path: path.to_owned(),
            offset: 1,
            byte_offset: Some(0),
            limit: 1,
            max_output: 1,
        };
        assert_eq!(confine(root, &read("src/main.rs")), Ok(()));
        let inside = root.join("src/main.rs").to_string_lossy().into_owned();
        assert_eq!(confine(root, &read(&inside)), Ok(()));
        for escape in [
            "../",
            "link",
            outside.path().join("secret").to_str().unwrap(),
        ] {
            assert!(confine(root, &read(escape)).is_err(), "{escape} escaped");
        }
        let search = |paths: &[&str]| {
            Operation::Search(crate::search::Args {
                query: "x".into(),
                paths: paths.iter().map(|path| (*path).to_owned()).collect(),
                globs: Vec::new(),
                literal: false,
                ignore_case: false,
                context: None,
                max_results: None,
                max_output_chars: None,
                timeout_secs: None,
            })
        };
        assert_eq!(confine(root, &search(&[])), Ok(()));
        assert!(confine(root, &search(&["src", ".."])).is_err());
        let shell = Operation::Shell {
            command: "true".into(),
            max_output: 1,
            timeout_secs: 1,
        };
        assert!(confine(root, &shell).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_sessions_see_only_documents_inside_the_workspace() {
        let repo = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let service = repo.path().join("service");
        fs_err::create_dir(&service).unwrap();
        let doc = |path: std::path::PathBuf| {
            fs_err::write(&path, "rules").unwrap();
            (path, "rules".to_owned())
        };
        let ancestor = doc(repo.path().join("AGENTS.md"));
        let own = doc(service.join("AGENTS.md"));
        let target = doc(outside.path().join("AGENTS.md"));
        std::os::unix::fs::symlink(&target.0, service.join("LINKED.md")).unwrap();
        let linked = (service.join("LINKED.md"), "rules".to_owned());
        let docs = vec![ancestor.clone(), own.clone(), linked.clone()];
        assert_eq!(
            confine_docs(&service, true, docs.clone()),
            vec![own.clone()]
        );
        assert_eq!(confine_docs(&service, false, docs.clone()), docs);
        let skill = |path: &std::path::Path| crate::skills::Skill {
            name: "s".into(),
            description: "d".into(),
            path: path.to_string_lossy().into_owned(),
        };
        let repo_skill = skill(&own.0);
        let home_skill = skill(&target.0);
        assert_eq!(
            confine_skills(&service, true, vec![repo_skill.clone(), home_skill])
                .into_iter()
                .map(|skill| skill.path)
                .collect::<Vec<_>>(),
            [repo_skill.path]
        );
    }

    #[test]
    fn bound_output_keeps_head_and_tail() {
        let text: String = (0..100)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let bounded = bound_output(&text, 20, Some("/tmp/x.out"));
        assert!(bounded.starts_with("abcdefghij"));
        assert!(bounded.contains("80 characters omitted; full output at /tmp/x.out"));
        assert!(bounded.ends_with(&text[90..]));
        assert_eq!(bound_output("short", 20, None), "short");
    }
}
