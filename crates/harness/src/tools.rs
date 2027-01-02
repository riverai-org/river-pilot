use std::{future::Future, path::Path, pin::Pin, time::Duration};

use anyhow::Result;
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    ops::Executor,
    policy::{Class, Policy},
};

pub const DEFAULT_MAX_OUTPUT: usize = 20_000;
pub const MAX_OUTPUT: usize = 200_000;
pub const CELL_MAX_OUTPUT: usize = 20 * 1024 * 1024;
pub const EXEC_MAX_SOURCE_BYTES: usize = 1024 * 1024;
pub const EXEC_DEFAULT_MAX_OUTPUT: usize = 40_000;
pub const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 600;

pub const CODE_MODE_TOP_LEVEL: [&str; 8] = [
    "exec",
    "bash",
    "read_file",
    "edit_file",
    "write_file",
    "ask_question",
    "notify_user",
    "cancel_tool",
];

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
    Exec {
        code: String,
        #[serde(default)]
        description: Option<String>,
        max_output: usize,
    },
    CancelTool {
        call_id: String,
    },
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
            Operation::Exec { .. }
            | Operation::CancelTool { .. }
            | Operation::Shell { .. }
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
            Operation::Exec { .. }
            | Operation::CancelTool { .. }
            | Operation::Shell { .. }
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
    ExecTrace {
        call_id: String,
        entries: Vec<crate::code_mode::ExecTraceEntry>,
        #[serde(default)]
        raw_nested_output_bytes: u64,
    },
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Outcome {
    pub output: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, with = "image_base64")]
    pub image: Option<(String, Vec<u8>)>,
    #[serde(skip)]
    pub extra_images: Vec<(String, Vec<u8>)>,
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
    /// `call` for a tool that an answer from `account` asked for
    /// (`Completion::account`). A host whose tools act for that account takes
    /// it from here: by the time the tool runs, the session may have sent
    /// other requests, to other accounts, or another user may have signed in.
    fn call_on_account<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        input_id: Option<&'a str>,
        _: Option<crate::responses::SignedIn>,
    ) -> BoxFuture<'a, Result<Value>> {
        self.call(name, arguments, input_id)
    }
    fn approve<'a>(&'a self, request: Approval) -> BoxFuture<'a, bool>;

    /// The approval policy now; read before every tool call so a change
    /// applies to the next call.
    fn policy(&self) -> Policy;

    /// Optional pre-approval availability check for a host tool. Returning
    /// `Some(reason)` fails the tool call immediately with `Error: {reason}`
    /// without prompting the user or reporting a user denial.
    fn tool_unavailable(&self, _name: &str) -> Option<String> {
        None
    }

    /// Async version of [`Self::tool_unavailable`] used from Tokio tasks so
    /// admission probes, fsyncs, and background-inspection drains never block
    /// runtime worker threads (including single-worker runtimes).
    fn tool_unavailable_async<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Option<String>> {
        let reason = self.tool_unavailable(name);
        Box::pin(async move { reason })
    }

    /// Why this call cannot run whatever the user would answer. Asked before every
    /// call, and before they are asked to approve it. The model reads the reason.
    fn refusal<'a>(
        &'a self,
        _name: &'a str,
        _arguments: &'a Value,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    /// Whether built-in tool `name` (`bash`, `search`, `read_file`, etc.) is
    /// offered to this session (`tools::available`). Defaults to `true`.
    fn allow_builtin(&self, _name: &str) -> bool {
        true
    }

    /// Whether file operations (`read_file`, `search`, `view_image`,
    /// `edit_file`, `write_file`) and discovered repo docs/skills must stay
    /// strictly confined inside `cwd` even when `read_only` is `false`.
    fn confine_workspace(&self) -> bool {
        false
    }

    /// Additional River Pilot state/data directories that a confined session's
    /// workspace root must never equal or enclose (such as `core.state.root`).
    fn confined_extra_protected(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }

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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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

#[derive(JsonSchema)]
struct EditFileSchema {
    /// Ordered list of exact string replacements to apply atomically.
    #[expect(dead_code)]
    edits: Vec<EditArgs>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
struct WriteFileArgs {
    /// File path, absolute or relative to the workspace. Parent directories are created.
    path: String,
    content: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ViewImageArgs {
    /// Image path, absolute or relative to the workspace.
    path: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SkillUseArgs {
    /// Exact name of a listed skill.
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecArgs {
    /// JavaScript ES module source to execute in an isolated QuickJS subprocess.
    code: String,
    /// Five to ten words saying what the script does, shown as the run title and in running-call placeholders.
    #[serde(default)]
    description: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CancelToolArgs {
    /// The `call_id` of one of this thread's own currently running tool calls.
    call_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CompactArgs {}

/// `T`'s JSON Schema as a tool's parameters: subschemas inline rather than
/// behind `$ref`, an `Option` field typed as its value without the `null`
/// schemars adds (`drop_null`; schemars already leaves it out of `required`),
/// and `oneOf`/`anyOf` unions made only of string constants collapsed into a
/// plain string `enum` with variant descriptions kept in `description`
/// (`flatten_string_enums`). The generator's own keys are dropped too:
/// `$schema`, `title`, and the type's doc comment as a top-level `description`
/// (the tool's description is `Spec::description`).
pub fn parameters_of<T: JsonSchema>() -> Value {
    let schema = SchemaSettings::draft2020_12()
        .with(|settings| settings.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<T>();
    let mut value = serde_json::to_value(schema).expect("a JSON Schema serializes");
    if let Some(object) = value.as_object_mut() {
        for key in ["$schema", "title", "description"] {
            object.remove(key);
        }
    }
    drop_null(&mut value);
    flatten_string_enums(&mut value);
    value
}

/// Keywords whose value is one subschema, and those whose value is a list or
/// a map of them; every other keyword holds a literal or an annotation.
const SUBSCHEMA: [&str; 9] = [
    "items",
    "additionalProperties",
    "unevaluatedProperties",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
];
const SUBSCHEMAS: [&str; 6] = [
    "anyOf",
    "oneOf",
    "allOf",
    "prefixItems",
    "properties",
    "patternProperties",
];

/// Takes the `null` schemars adds for an `Option` out of every property its
/// object leaves out of `required` with no default but `null`, where omitting
/// the key means what `null` does. A required property, one whose default is
/// another value, an array's items, and literal values keep theirs.
fn drop_null(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let required: Vec<String> = object
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|key| key.as_str().map(str::to_owned))
        .collect();
    if let Some(Value::Object(properties)) = object.get_mut("properties") {
        for (name, property) in properties.iter_mut() {
            if !required.contains(name) && property.get("default").is_none_or(Value::is_null) {
                drop_option_null(property);
            }
        }
    }
    for key in SUBSCHEMA {
        if let Some(subschema) = object.get_mut(key) {
            drop_null(subschema);
        }
    }
    for key in SUBSCHEMAS {
        match object.get_mut(key) {
            Some(Value::Array(subschemas)) => subschemas.iter_mut().for_each(drop_null),
            Some(Value::Object(subschemas)) => subschemas.values_mut().for_each(drop_null),
            _ => {}
        }
    }
}

/// Keywords that describe a schema without constraining it: an outer one may
/// replace an arm's.
const ANNOTATIONS: [&str; 6] = [
    "description",
    "title",
    "default",
    "examples",
    "deprecated",
    "format",
];

/// Undoes what schemars' `allow_null` does to an `Option`'s schema: `null` in
/// its `type` list or `enum`, a `default: null`, or an `anyOf` of the value's
/// schema and `{"type": "null"}`, which becomes the value's schema under the
/// outer annotations when the outer schema holds nothing else.
fn drop_option_null(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if object.get("default").is_some_and(Value::is_null) {
        object.remove("default");
    }
    let null = json!("null");
    if let Some(Value::Array(types)) = object.get_mut("type") {
        types.retain(|kind| *kind != null);
        if let [kind] = types.as_slice() {
            let kind = kind.clone();
            object.insert("type".to_owned(), kind);
        }
    }
    if let Some(Value::Array(values)) = object.get_mut("enum") {
        values.retain(|value| !value.is_null());
    }
    let Some(Value::Array(arms)) = object.get("anyOf") else {
        return;
    };
    let null_arm = json!({"type": "null"});
    let mut kept: Vec<Value> = arms
        .iter()
        .filter(|arm| **arm != null_arm)
        .cloned()
        .collect();
    if kept.len() == arms.len() || kept.is_empty() {
        return;
    }
    let lone = match kept.as_slice() {
        [Value::Object(arm)] => Some(arm.clone()),
        _ => None,
    };
    match lone {
        Some(mut arm)
            if object
                .keys()
                .all(|key| key == "anyOf" || ANNOTATIONS.contains(&key.as_str())) =>
        {
            object.remove("anyOf");
            arm.append(object);
            *object = arm;
        }
        _ => {
            object.insert("anyOf".to_owned(), Value::Array(std::mem::take(&mut kept)));
        }
    }
}

/// Annotation keys allowed on an arm collapsed into a string `enum`.
const ARM_ANNOTATIONS: [&str; 4] = ["description", "title", "deprecated", "examples"];

/// Collapses any `oneOf` or `anyOf` made only of string constants (or string
/// `enum` lists, which schemars emits alongside documented `const` variants)
/// into `{"type": "string", "enum": [...]}` and folds variant descriptions into
/// `description`. Schemas that mix constants with other types or constraints
/// stay as they are.
fn flatten_string_enums(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    for key in SUBSCHEMA {
        if let Some(sub) = object.get_mut(key) {
            flatten_string_enums(sub);
        }
    }
    for key in SUBSCHEMAS {
        match object.get_mut(key) {
            Some(Value::Array(subs)) => subs.iter_mut().for_each(flatten_string_enums),
            Some(Value::Object(subs)) => subs.values_mut().for_each(flatten_string_enums),
            _ => {}
        }
    }
    collapse_string_union(object);
}

fn collapse_string_union(object: &mut serde_json::Map<String, Value>) {
    let key = match (object.contains_key("oneOf"), object.contains_key("anyOf")) {
        (true, false) => "oneOf",
        (false, true) => "anyOf",
        _ => return,
    };
    let is_str = |m: &serde_json::Map<String, Value>| {
        m.get("type").and_then(Value::as_str) == Some("string")
    };
    let outer_ok = object
        .keys()
        .all(|k| k == key || (k == "type" && is_str(object)) || ANNOTATIONS.contains(&k.as_str()));
    let Some(Value::Array(arms)) = outer_ok.then(|| object.get(key)).flatten() else {
        return;
    };
    if arms.is_empty() {
        return;
    }
    let (mut values, mut notes) = (Vec::<String>::new(), Vec::<String>::new());
    for arm in arms {
        let Some(arm) = arm.as_object() else {
            return;
        };
        if !arm.keys().all(|k| {
            matches!(k.as_str(), "const" | "enum")
                || (k == "type" && is_str(arm))
                || ARM_ANNOTATIONS.contains(&k.as_str())
        }) {
            return;
        }
        let arm_values: Vec<&str> = match (arm.get("const"), arm.get("enum")) {
            (Some(Value::String(s)), None) => vec![s.as_str()],
            (None, Some(Value::Array(items))) if !items.is_empty() => {
                let Some(ss) = items.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else {
                    return;
                };
                ss
            }
            _ => return,
        };
        for s in &arm_values {
            if !values.iter().any(|existing| existing == s) {
                values.push((*s).to_owned());
            } else if key == "oneOf" {
                return;
            }
        }
        let parts: Vec<String> = ["title", "description"]
            .into_iter()
            .filter_map(|k| arm.get(k)?.as_str())
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty() {
            let note = parts.join(": ");
            notes.push(match arm_values.as_slice() {
                [single] => format!("{single}: {note}"),
                _ => note,
            });
        }
    }
    object.remove(key);
    object.insert("type".to_owned(), json!("string"));
    object.insert(
        "enum".to_owned(),
        Value::Array(values.into_iter().map(Value::String).collect()),
    );
    if !notes.is_empty() {
        let joined = notes.join("\n");
        let desc = object
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || joined.clone(),
                |existing| format!("{existing}\n{joined}"),
            );
        object.insert("description".to_owned(), Value::String(desc));
    }
}

pub fn builtin_specs() -> Vec<Spec> {
    let bash_description = if cfg!(windows) {
        "Run a PowerShell command (pwsh or powershell.exe -NoProfile -NonInteractive -Command) in the workspace in the background. Independent commands may be issued as parallel tool calls in one turn. Child processes are killed when the command finishes or is canceled. For scratch files use `$env:TMPDIR`, which a path in the file tools may start with too; never a fixed shared path."
    } else {
        "Run a shell command in the workspace in the background. Independent commands may be issued as parallel tool calls in one turn. Child processes are killed when the command finishes or is canceled. For scratch files use `$TMPDIR` or `mktemp`; never a fixed path under /tmp, which other threads share."
    };
    vec![
        Spec {
            name: "bash".into(),
            description: bash_description.into(),
            parameters: parameters_of::<BashArgs>(),
            class: Class::Shell,
        },
        Spec {
            name: "search".into(),
            description: "Search file contents with ripgrep. Prefer this over shell grep for repository searches. Returns JSON with workspace root, paths, 1-based lines and UTF-16 columns, match/context text, and explicit truncation. Uses ripgrep ignore/glob rules, includes hidden files except .git, and does not follow directory symlinks. Requires rg on PATH.".into(),
            parameters: parameters_of::<crate::search::Args>(),
            class: Class::Read,
        },
        Spec {
            name: "read_file".into(),
            description: "Read a text file, optionally a line range. Prefer this over cat for files you intend to edit.".into(),
            parameters: parameters_of::<ReadFileArgs>(),
            class: Class::Read,
        },
        Spec {
            name: "edit_file".into(),
            description: "Replace exact strings in files you have read; old_string must match exactly once unless replace_all is true. Pass one or more changes, in one or more files, in edits: they apply in order, and if one fails, no file changes.".into(),
            parameters: parameters_of::<EditFileSchema>(),
            class: Class::Edit,
        },
        Spec {
            name: "write_file".into(),
            description: "Create or overwrite a file with the given content.".into(),
            parameters: parameters_of::<WriteFileArgs>(),
            class: Class::Edit,
        },
        Spec {
            name: "view_image".into(),
            description: "View a local PNG, JPEG, GIF, or WebP image. The image arrives in your next turn.".into(),
            parameters: parameters_of::<ViewImageArgs>(),
            class: Class::Read,
        },
        Spec {
            name: "compact".into(),
            description: "Request context compaction at the next safe model-call boundary, without stopping running tools. Bypasses the automatic usage threshold. The result reports whether compaction was requested, not completed; short history may have nothing to compact. Continue unfinished work after compaction.".into(),
            parameters: parameters_of::<CompactArgs>(),
            class: Class::Read,
        },
        Spec {
            name: "skill_use".into(),
            description: "Load the full instructions of a listed skill by name.".into(),
            parameters: parameters_of::<SkillUseArgs>(),
            class: Class::Read,
        },
        Spec {
            name: "cancel_tool".into(),
            description: "Cancel one of this thread's own currently running tool calls by its call_id (as shown in the running-call placeholder).".into(),
            parameters: parameters_of::<CancelToolArgs>(),
            class: Class::Read,
        },
    ]
}

/// The tools a session offers. A read-only session keeps only the builtins
/// that read the workspace; the host chooses its own tools for that session.
pub fn available(host: &dyn Host, read_only: bool) -> Vec<Spec> {
    builtin_specs()
        .into_iter()
        .filter(|spec| {
            host.allow_builtin(&spec.name)
                && (!read_only || READ_ONLY_BUILTINS.contains(&spec.name.as_str()))
        })
        .chain(host.specs())
        .collect()
}

/// Returns `(top_level_specs, cell_specs)` for a session. When `code_mode` is
/// false, `top_level_specs` is the full tool set and `cell_specs` is empty.
/// When `code_mode` is true, `top_level_specs` is the minimal RISC surface
/// (`exec` + local primitives + `ask_question`, `notify_user`, `cancel_tool`)
/// and `cell_specs` holds every available tool callable via `tools.*`.
pub fn available_for_mode(
    host: &dyn Host,
    read_only: bool,
    code_mode: bool,
) -> (Vec<Spec>, Vec<Spec>) {
    let all = available(host, read_only);
    if !code_mode {
        return (all, Vec::new());
    }
    let catalog = crate::code_mode::build_tool_catalog(&all);
    let exec_spec = Spec {
        name: "exec".into(),
        description: crate::code_mode::exec_description(&CODE_MODE_TOP_LEVEL, &catalog),
        parameters: parameters_of::<ExecArgs>(),
        class: Class::Read,
    };
    let mut top = vec![exec_spec];
    top.extend(
        all.iter()
            .filter(|spec| CODE_MODE_TOP_LEVEL.contains(&spec.name.as_str()))
            .cloned(),
    );
    (top, all)
}

const READ_ONLY_BUILTINS: [&str; 6] = [
    "search",
    "read_file",
    "view_image",
    "compact",
    "skill_use",
    "cancel_tool",
];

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
        Operation::Exec { .. }
        | Operation::CancelTool { .. }
        | Operation::Compact
        | Operation::Host { .. }
        | Operation::SkillUse { .. } => {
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

/// Rejects any file operation whose path escapes `cwd` (via `..`, absolute
/// paths, symlinks, dangling symlinks, or `$TMPDIR`), and rejects `Shell`
/// calls. Used for write-capable but workspace-confined sessions (such as
/// external-team `Write` turns).
pub fn confine_workspace(cwd: &std::path::Path, operation: &Operation) -> Result<(), String> {
    if operation.names_tmpdir() {
        let name = crate::tmpdir::NAME;
        return Err(format!("paths under {name} are outside the workspace"));
    }
    let root = std::fs::canonicalize(cwd)
        .map_err(|error| format!("resolving the workspace {}: {error}", cwd.display()))?;
    match operation {
        Operation::ReadFile { path, .. } | Operation::ViewImage { path } => {
            check_confined_existing(&root, cwd, path)
        }
        Operation::Search(args) => {
            for path in &args.paths {
                check_confined_existing(&root, cwd, path)?;
            }
            Ok(())
        }
        Operation::EditFile { edits } => {
            for edit in edits {
                check_confined_existing(&root, cwd, &edit.path)?;
            }
            Ok(())
        }
        Operation::WriteFile { path, .. } => check_confined_write(&root, cwd, path),
        Operation::Exec { .. }
        | Operation::CancelTool { .. }
        | Operation::Compact
        | Operation::Host { .. }
        | Operation::SkillUse { .. } => Ok(()),
        Operation::Shell { .. } => {
            Err("shell commands are not permitted in a workspace-confined session".to_owned())
        }
    }
}

fn check_confined_existing(root: &Path, cwd: &Path, raw: &str) -> Result<(), String> {
    let resolved = std::fs::canonicalize(cwd.join(raw))
        .map_err(|error| format!("resolving {raw}: {error}"))?;
    if !resolved.starts_with(root) {
        return Err(format!(
            "{raw} is outside the workspace; this session may access only files under {}",
            root.display()
        ));
    }
    Ok(())
}

fn check_confined_write(root: &Path, cwd: &Path, raw: &str) -> Result<(), String> {
    let candidate = cwd.join(raw);
    if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
        if meta.file_type().is_symlink() {
            let resolved = std::fs::canonicalize(&candidate)
                .map_err(|error| format!("resolving symlink {raw}: {error}"))?;
            if !resolved.starts_with(root) {
                return Err(format!(
                    "{raw} is a symlink outside the workspace; this session may write only under {}",
                    root.display()
                ));
            }
            return Ok(());
        }
        return check_confined_existing(root, cwd, raw);
    }
    let mut cur = candidate.as_path();
    while !cur.exists() {
        if cur.file_name().is_none() {
            return Err(format!("{raw} is outside the workspace"));
        }
        if let Ok(meta) = std::fs::symlink_metadata(cur)
            && meta.file_type().is_symlink()
        {
            return Err(format!("{raw} traverses a dangling symlink"));
        }
        let Some(parent) = cur.parent() else {
            return Err(format!("{raw} is outside the workspace"));
        };
        cur = parent;
    }
    let resolved_anc =
        std::fs::canonicalize(cur).map_err(|error| format!("resolving {raw}: {error}"))?;
    if !resolved_anc.starts_with(root) {
        return Err(format!(
            "{raw} is outside the workspace; this session may write only under {}",
            root.display()
        ));
    }
    Ok(())
}

pub fn translate(
    specs: &[Spec],
    name: &str,
    arguments: &str,
) -> Result<(Operation, Class), String> {
    translate_with_mode(specs, name, arguments, false)
}

pub fn translate_with_mode(
    specs: &[Spec],
    name: &str,
    arguments: &str,
    in_cell: bool,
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
        "exec" => {
            let args: ExecArgs = serde_json::from_value(value).map_err(decode)?;
            if args.code.len() > EXEC_MAX_SOURCE_BYTES {
                return Err(format!(
                    "exec: source ({} bytes) exceeds limit ({EXEC_MAX_SOURCE_BYTES} bytes)",
                    args.code.len()
                ));
            }
            Operation::Exec {
                code: args.code,
                description: args.description,
                max_output: EXEC_DEFAULT_MAX_OUTPUT,
            }
        }
        "cancel_tool" => {
            let args: CancelToolArgs = serde_json::from_value(value).map_err(decode)?;
            if args.call_id.trim().is_empty() {
                return Err("cancel_tool: call_id must not be empty".to_owned());
            }
            Operation::CancelTool {
                call_id: args.call_id,
            }
        }
        "bash" => {
            let args: BashArgs = serde_json::from_value(value).map_err(decode)?;
            let cap = if in_cell { CELL_MAX_OUTPUT } else { MAX_OUTPUT };
            let default_max = if in_cell {
                CELL_MAX_OUTPUT
            } else {
                DEFAULT_MAX_OUTPUT
            };
            let max_output = args.max_output_length.unwrap_or(default_max).clamp(1, cap);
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
                limit: args
                    .limit
                    .unwrap_or(if in_cell { usize::MAX } else { 2000 })
                    .max(1),
                // Top-level reads keep the continuation cursor inside the coordinator's
                // output budget; in-cell reads deliver up to CELL_MAX_OUTPUT to JS RAM.
                max_output: if in_cell {
                    CELL_MAX_OUTPUT
                } else {
                    DEFAULT_MAX_OUTPUT - 512
                },
            }
        }
        // Without `edits`, the single-edit form decodes as it always has; a
        // null `edits` is no edits.
        "edit_file" if value.get("edits").is_none_or(Value::is_null) => {
            let mut value = value;
            if let Some(object) = value.as_object_mut() {
                object.remove("edits");
            }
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
        // The single-edit form reports a bad argument as its decoder does; a
        // null `edits` is no edits.
        let legacy = |arguments: &str| {
            let error = translate(&specs, "edit_file", arguments).unwrap_err();
            let mut value: Value = serde_json::from_str(arguments).unwrap();
            value.as_object_mut().unwrap().remove("edits");
            let decoded = serde_json::from_value::<EditArgs>(value).err().unwrap();
            assert_eq!(error, format!("edit_file: invalid arguments: {decoded}"));
        };
        legacy(r#"{"path":"a","old_string":"x"}"#);
        legacy(r#"{"path":"a","old_string":"x","new_string":null,"edits":null}"#);
        assert!(
            translate(
                &specs,
                "edit_file",
                r#"{"path":"a","old_string":"x","new_string":"y","edits":null}"#
            )
            .is_ok()
        );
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
                "cancel_tool",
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

    /// Fails on anything in `schema`, at any depth, that a model would have
    /// to resolve or could read as an invitation to send `null`.
    fn assert_plain(tool: &str, schema: &Value) {
        match schema {
            Value::Object(object) => {
                for key in ["$defs", "definitions", "$ref", "nullable"] {
                    assert!(!object.contains_key(key), "{tool}: {key} in {schema}");
                }
                let types = match &object.get("type") {
                    Some(Value::Array(types)) => types.iter().collect(),
                    Some(one) => vec![*one],
                    None => Vec::new(),
                };
                assert!(
                    !types.contains(&&json!("null")),
                    "{tool}: null type in {schema}"
                );
                assert!(
                    !object
                        .get("enum")
                        .and_then(Value::as_array)
                        .is_some_and(|values| values.contains(&Value::Null)),
                    "{tool}: null in an enum in {schema}"
                );
                assert!(
                    object.get("default") != Some(&Value::Null),
                    "{tool}: default null in {schema}"
                );
                if let Some(required) = object.get("required") {
                    let properties = object.get("properties").and_then(Value::as_object);
                    for key in required.as_array().into_iter().flatten() {
                        let key = key.as_str().unwrap_or_default();
                        assert!(
                            properties.is_some_and(|properties| properties.contains_key(key)),
                            "{tool}: required {key} is not a property in {schema}"
                        );
                    }
                }
                object.values().for_each(|value| assert_plain(tool, value));
            }
            Value::Array(items) => items.iter().for_each(|item| assert_plain(tool, item)),
            _ => {}
        }
    }

    /// Arguments that fill exactly the required keys of `schema`, recursively.
    fn sample(schema: &Value) -> Value {
        match schema["type"].as_str() {
            Some("object") => Value::Object(
                schema["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|key| (key.to_owned(), sample(&schema["properties"][key])))
                    .collect(),
            ),
            Some("array") => json!([sample(&schema["items"])]),
            Some("string") => json!("x"),
            Some("integer" | "number") => json!(1),
            Some("boolean") => json!(false),
            other => panic!("no sample for type {other:?} in {schema}"),
        }
    }

    #[test]
    fn builtin_schemas_are_inline_and_never_offer_null() {
        for spec in builtin_specs() {
            assert_plain(&spec.name, &spec.parameters);
            assert!(
                spec.parameters.get("description").is_none(),
                "{}: the tool's description is Spec::description, not a doc comment: {}",
                spec.name,
                spec.parameters
            );
        }
    }

    #[test]
    fn a_builtin_requires_exactly_the_keys_its_decoder_demands() {
        let specs = builtin_specs();
        for spec in &specs {
            let minimal = sample(&spec.parameters);
            let decode = |arguments: &Value| translate(&specs, &spec.name, &arguments.to_string());
            assert!(
                decode(&minimal).is_ok(),
                "{}: {minimal} must decode: {:?}",
                spec.name,
                decode(&minimal)
            );
            let properties = spec.parameters["properties"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            for (key, property) in &properties {
                let mut arguments = minimal.clone();
                if arguments.get(key).is_some() {
                    arguments.as_object_mut().unwrap().remove(key);
                    assert!(
                        decode(&arguments).is_err(),
                        "{}: decoded without required {key}",
                        spec.name
                    );
                } else {
                    arguments[key] = sample(property);
                    assert!(
                        decode(&arguments).is_ok(),
                        "{}: rejects its optional {key}: {:?}",
                        spec.name,
                        decode(&arguments)
                    );
                }
            }
        }
    }

    #[test]
    fn an_unknown_key_fails_naming_the_tool_and_the_key() {
        let specs = builtin_specs();
        for spec in &specs {
            let mut arguments = sample(&spec.parameters);
            arguments["offest"] = json!(1);
            let error = translate(&specs, &spec.name, &arguments.to_string()).expect_err(&format!(
                "{}: an unknown key must not be dropped silently",
                spec.name
            ));
            assert!(
                error.contains(&spec.name) && error.contains("offest"),
                "{}: {error}",
                spec.name
            );
        }
        // A key a model misspells inside an edit names it too.
        let error = translate(
            &specs,
            "edit_file",
            r#"{"edits":[{"path":"a","old_string":"x","new_string":"y","new_string_unused":"z"}]}"#,
        )
        .unwrap_err();
        assert!(
            error.contains("edit_file") && error.contains("new_string_unused"),
            "{error}"
        );
    }

    #[derive(JsonSchema)]
    #[serde(untagged)]
    #[expect(dead_code)]
    enum TextOrNothing {
        Text(String),
        Nothing(()),
    }

    #[derive(JsonSchema)]
    #[expect(dead_code)]
    struct Inner {
        size: u32,
        note: Option<String>,
    }

    fn ten() -> Option<u32> {
        Some(10)
    }

    #[derive(JsonSchema)]
    #[expect(dead_code)]
    struct Probe {
        #[serde(rename = "anyOf")]
        any_of: String,
        #[schemars(extend("examples" = [{"default": null, "enum": [null, "x"]}]))]
        literal: String,
        /// An inner object.
        inner: Option<Inner>,
        counts: Vec<Option<i64>>,
        either: TextOrNothing,
        #[serde(default)]
        limit: Option<u32>,
        #[serde(default = "ten")]
        page: Option<u32>,
    }

    #[test]
    fn only_an_omittable_options_null_is_dropped() {
        let schema = parameters_of::<Probe>();
        assert_eq!(
            schema["required"],
            json!(["anyOf", "literal", "counts", "either"])
        );
        let properties = &schema["properties"];
        assert_eq!(properties["anyOf"], json!({"type": "string"}));
        assert_eq!(
            properties["literal"]["examples"],
            json!([{"default": null, "enum": [null, "x"]}])
        );
        let inner = &properties["inner"];
        assert!(inner.get("anyOf").is_none(), "{inner}");
        assert_eq!(inner["type"], "object");
        assert_eq!(inner["description"], "An inner object.");
        assert_eq!(inner["required"], json!(["size"]));
        assert_eq!(inner["properties"]["note"], json!({"type": "string"}));
        assert_eq!(
            properties["counts"]["items"]["type"],
            json!(["integer", "null"])
        );
        assert!(
            properties["either"].to_string().contains("null"),
            "{}",
            properties["either"]
        );
        assert_eq!(properties["limit"]["type"], "integer");
        assert!(
            properties["limit"].get("default").is_none(),
            "{}",
            properties["limit"]
        );
        // Omitted, `page` is 10; null, it is none: the schema keeps both.
        assert_eq!(properties["page"]["type"], json!(["integer", "null"]));
        assert_eq!(properties["page"]["default"], 10);
    }

    #[test]
    fn a_lone_arm_is_merged_only_when_nothing_conflicts() {
        let mut conflicting =
            json!({"type": "integer", "anyOf": [{"type": "string"}, {"type": "null"}]});
        drop_option_null(&mut conflicting);
        assert_eq!(
            conflicting,
            json!({"type": "integer", "anyOf": [{"type": "string"}]})
        );
        let mut constrained = json!({
            "additionalProperties": false,
            "anyOf": [{"type": "object", "properties": {"x": {"type": "string"}}}, {"type": "null"}]
        });
        drop_option_null(&mut constrained);
        assert_eq!(
            constrained,
            json!({
                "additionalProperties": false,
                "anyOf": [{"type": "object", "properties": {"x": {"type": "string"}}}]
            })
        );
        let mut only_null = json!({"anyOf": [{"type": "null"}]});
        drop_option_null(&mut only_null);
        assert_eq!(only_null, json!({"anyOf": [{"type": "null"}]}));
        let mut described = json!({"description": "d", "anyOf": [{"type": "object", "description": "inner"}, {"type": "null"}]});
        drop_option_null(&mut described);
        assert_eq!(described, json!({"type": "object", "description": "d"}));
    }

    #[derive(JsonSchema)]
    #[serde(rename_all = "snake_case")]
    #[expect(dead_code)]
    enum DocumentedChoice {
        /// First choice, across
        /// two lines.
        Alpha,
        /// Second choice.
        Beta,
    }

    #[derive(JsonSchema)]
    #[serde(rename_all = "snake_case")]
    #[expect(dead_code)]
    enum PartiallyDocumented {
        Plain,
        Other,
        /// Only documented variant.
        Special,
    }

    #[derive(JsonSchema)]
    #[serde(untagged)]
    #[expect(dead_code)]
    enum MixedChoice {
        Named(DocumentedChoice),
        Count(u32),
    }

    #[derive(JsonSchema)]
    #[expect(dead_code)]
    struct EnumProbe {
        /// Pick one or more.
        list: Vec<DocumentedChoice>,
        /// Optional level.
        optional: Option<DocumentedChoice>,
        partial: PartiallyDocumented,
        mixed: MixedChoice,
        nullable_items: Vec<Option<DocumentedChoice>>,
    }

    #[test]
    fn string_constant_unions_flatten_into_enum_and_leave_mixed_schemas_unchanged() {
        let schema = parameters_of::<EnumProbe>();
        let props = &schema["properties"];

        // Vec<DocumentedChoice>: oneOf of const arms collapses into enum on items.
        let items = &props["list"]["items"];
        assert_eq!(items["type"], "string");
        assert_eq!(items["enum"], json!(["alpha", "beta"]));
        assert!(items.get("oneOf").is_none(), "{items}");
        assert!(items.get("anyOf").is_none(), "{items}");
        assert_eq!(
            items["description"],
            "alpha: First choice, across two lines.\nbeta: Second choice."
        );

        // Option<DocumentedChoice>: drop_null drops null, then anyOf collapses while keeping outer description.
        let optional = &props["optional"];
        assert_eq!(optional["type"], "string");
        assert_eq!(optional["enum"], json!(["alpha", "beta"]));
        assert!(optional.get("anyOf").is_none(), "{optional}");
        assert_eq!(
            optional["description"],
            "Optional level.\nalpha: First choice, across two lines.\nbeta: Second choice."
        );

        // PartiallyDocumented: schemars emits enum arm + const arm; both merge into one enum.
        let partial = &props["partial"];
        assert_eq!(partial["type"], "string");
        assert_eq!(partial["enum"], json!(["plain", "other", "special"]));
        assert!(partial.get("oneOf").is_none(), "{partial}");
        assert_eq!(partial["description"], "special: Only documented variant.");

        // MixedChoice (string constants + integer) stays a union and is NOT flattened to enum.
        let mixed = &props["mixed"];
        assert!(mixed.get("anyOf").is_some(), "{mixed}");
        assert!(mixed.get("enum").is_none(), "{mixed}");

        // Vec<Option<DocumentedChoice>> intentionally retains null, so it stays mixed.
        let nullable = &props["nullable_items"]["items"];
        assert!(nullable.get("anyOf").is_some(), "{nullable}");
        assert!(nullable.get("enum").is_none(), "{nullable}");

        // Direct checks on tricky mixed schemas: const + integer, const + constrained string,
        // non-string const, duplicate const in oneOf, and outer constraint alongside oneOf.
        for unchanged in [
            json!({"oneOf": [{"type": "string", "const": "auto"}, {"type": "integer"}]}),
            json!({"anyOf": [{"type": "string", "const": "auto"}, {"type": "string", "minLength": 5}]}),
            json!({"oneOf": [{"const": "a"}, {"const": 1}]}),
            json!({"oneOf": [{"type": "string", "const": "a"}, {"type": "string", "const": "a"}]}),
            json!({"pattern": "^[a-z]+$", "oneOf": [{"type": "string", "const": "a"}]}),
            json!({"oneOf": [{"type": "string", "const": "a", "minLength": 2}]}),
        ] {
            let mut probe = unchanged.clone();
            flatten_string_enums(&mut probe);
            assert_eq!(probe, unchanged, "mixed schema must stay unchanged");
        }
    }

    #[cfg(unix)]
    #[test]
    fn confine_workspace_blocks_traversals_dangling_symlinks_and_tmpdir() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().unwrap();
        let ws = outer.path().join("ws");
        let outside = outer.path().join("outside");
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(ws.join("sub/ok.txt"), "ok").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        symlink(outside.join("missing"), ws.join("dangling")).unwrap();
        symlink(&outside, ws.join("link_dir")).unwrap();

        for bad_write in [
            "../outside/new.txt",
            "sub/../../outside/new.txt",
            "nonexistent/../../outside/new.txt",
            "dangling/new.txt",
            "dangling",
            "link_dir/new.txt",
            "$TMPDIR/new.txt",
            "${TMPDIR}/new.txt",
        ] {
            let op = Operation::WriteFile {
                path: bad_write.into(),
                content: "x".into(),
            };
            assert!(
                confine_workspace(&ws, &op).is_err(),
                "must reject escaping write path: {bad_write}"
            );
        }

        for ok_write in ["sub/new.txt", "fresh/nested/file.txt"] {
            let op = Operation::WriteFile {
                path: ok_write.into(),
                content: "x".into(),
            };
            assert!(
                confine_workspace(&ws, &op).is_ok(),
                "must allow in-workspace write path: {ok_write}"
            );
        }
    }
}
