//! One internal River Pilot operation's reading of the configuration before its
//! git and gh commands (`super::reading_before`), taken once and shared by
//! every command it runs.

use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicUsize, Ordering},
};

use tokio::sync::OnceCell;

#[cfg(all(test, unix))]
#[path = "operation_tests.rs"]
mod tests;

use super::{
    Found, Reading, quotes_remotes, reading_before, reading_before_blocking, stderr_given,
    stderr_given_blocking,
};

/// One operation River Pilot runs on its own, not an agent's: one
/// `thread_diff::read`, one HEAD observation, one worktree setup, one
/// restore step. Every git and gh command River Pilot runs (`workflow::run`,
/// `thread_diff`, `migrate`) runs in one, and asks it for the reading before
/// it starts (`before`): the first command in a directory takes the reading
/// (`reading_before`), and the operation's later commands there share it.
///
/// An operation is made where it starts and dropped where it ends, and is
/// never held across an agent's action, a tool call, or a wait on anything
/// but its own commands: an agent can add a remote that holds a credential
/// between two operations, and the next one reads it. Within one, a command
/// that can change what a reading reads (`changes_nothing`) ends the shared
/// reading: while it runs every other command reads for itself, and the
/// command after it reads again. A command that contacts a remote, whose
/// errors are where git prints remotes' URLs, always reads for itself, as
/// every command did before operations, so a change made outside River Pilot
/// between the operation's first command and it is read. So does every
/// command in a partial clone, any of which can fetch from its promisor
/// remote.
pub struct Operation {
    state: Mutex<State>,
    /// The readings taken, for the tests' count.
    taken: AtomicUsize,
}

#[derive(Default)]
struct State {
    /// The reading in each directory and environment, once taken.
    shared: Vec<(Key, Arc<OnceCell<Arc<Found>>>)>,
    /// The commands running that can change what a reading reads.
    changing: usize,
}

/// A directory, as written, and the environment a command runs with there:
/// what a reading depends on. Not resolved: git's `includeIf "gitdir:"`
/// can match a path through a symlink and not its real path, so the same
/// directory under two names can read differently.
type Key = (String, Vec<(String, String)>);

impl Default for Operation {
    fn default() -> Self {
        Self::new()
    }
}

impl Operation {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            taken: AtomicUsize::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The reading `program` and its `args` get before they start in `cwd`
    /// with `envs`. Hand the command's stderr to `Before::stderr` if it
    /// fails, and drop it once the command ended.
    pub async fn before(
        &self,
        program: &str,
        args: &[&str],
        cwd: &str,
        envs: &[(&str, &str)],
    ) -> Before<'_> {
        let found = match self.slot(program, args, cwd, envs) {
            Some(slot) => {
                let mut took = false;
                let shared = slot
                    .get_or_init(|| async {
                        took = true;
                        self.take(reading_before(program, cwd, envs).await)
                    })
                    .await
                    .clone();
                if !took && partial_clone(&shared) {
                    self.take(reading_before(program, cwd, envs).await)
                } else {
                    shared
                }
            }
            None if quotes_remotes(program) => self.take(reading_before(program, cwd, envs).await),
            None => Arc::new(reading_before(program, cwd, envs).await),
        };
        self.started(found, program, args, envs)
    }

    /// `before` for a caller that cannot await.
    pub fn before_blocking(
        &self,
        program: &str,
        args: &[&str],
        cwd: &str,
        envs: &[(&str, &str)],
    ) -> Before<'_> {
        let found = match self.slot(program, args, cwd, envs) {
            Some(slot) => match slot.get() {
                Some(found) if !partial_clone(found) => found.clone(),
                Some(_) => self.take(reading_before_blocking(program, cwd, envs)),
                None => {
                    let found = self.take(reading_before_blocking(program, cwd, envs));
                    // Another blocking caller may have set it meanwhile:
                    // each command keeps the reading it took.
                    let _ = slot.set(found.clone());
                    found
                }
            },
            None if quotes_remotes(program) => {
                self.take(reading_before_blocking(program, cwd, envs))
            }
            None => Arc::new(reading_before_blocking(program, cwd, envs)),
        };
        self.started(found, program, args, envs)
    }

    /// Where the shared reading in `cwd` with `envs` is kept; `None` for a
    /// program that needs no reading, for a command that contacts a remote
    /// (`contacts_remote`), and while a command that can change what a
    /// reading reads runs: each of those reads for itself.
    fn slot(
        &self,
        program: &str,
        args: &[&str],
        cwd: &str,
        envs: &[(&str, &str)],
    ) -> Option<Arc<OnceCell<Arc<Found>>>> {
        if !quotes_remotes(program) || contacts_remote(program, args) {
            return None;
        }
        let mut state = self.lock();
        if state.changing > 0 {
            return None;
        }
        let key: Key = (
            cwd.to_owned(),
            envs.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        );
        if let Some((_, slot)) = state.shared.iter().find(|(held, _)| *held == key) {
            return Some(slot.clone());
        }
        let slot = Arc::new(OnceCell::new());
        state.shared.push((key, slot.clone()));
        Some(slot)
    }

    fn take(&self, found: Found) -> Arc<Found> {
        self.taken.fetch_add(1, Ordering::Relaxed);
        Arc::new(found)
    }

    fn started(
        &self,
        found: Arc<Found>,
        program: &str,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> Before<'_> {
        let changes = !changes_nothing(program, args);
        if changes {
            self.lock().changing += 1;
        }
        Before {
            found,
            operation: self,
            changes,
            secrets: secrets_given(envs),
        }
    }

    /// How many readings this operation took.
    pub fn readings(&self) -> usize {
        self.taken.load(Ordering::Relaxed)
    }
}

/// The reading one command started with, from its `Operation`. Its
/// failure's words go through `stderr`, which spends it; one is never
/// handed to a second command.
pub struct Before<'op> {
    found: Arc<Found>,
    operation: &'op Operation,
    /// Whether the command can change what a reading reads.
    changes: bool,
    /// The credentials in the command's environment (`secret_name`),
    /// which its words never keep (`scrub`).
    secrets: Vec<Vec<u8>>,
}

impl Before<'_> {
    /// The command's `stderr` as words that may leave this process
    /// (`super::stderr`), checked against this reading and one taken now.
    pub async fn stderr(
        self,
        program: &str,
        cwd: &str,
        stderr: &str,
        envs: &[(&str, &str)],
    ) -> String {
        let stderr = self.scrubbed(stderr);
        stderr_given(program, cwd, &stderr, envs, &self.found).await
    }

    /// `stderr` for a caller that cannot await.
    pub fn stderr_blocking(
        self,
        program: &str,
        cwd: &str,
        stderr: &str,
        envs: &[(&str, &str)],
    ) -> String {
        let stderr = self.scrubbed(stderr);
        stderr_given_blocking(program, cwd, &stderr, envs, &self.found)
    }

    /// Takes every credential in the command's environment out of its
    /// words, `[redacted]` in its place: whatever made the command print
    /// one (a trace target that names it, a chatty helper), whenever that
    /// was turned on. Every runner does this to the stderr it captured, as
    /// bytes, before anything reads it, and `stderr` does it again. Its
    /// stdout is data, read as it printed it (`super`): rewritten, a path
    /// or a ref named like a credential's value would point elsewhere, and
    /// a check that reads it, such as one for hidden edits, would miss it.
    ///
    /// Accepted, as the price of reading stdout as printed: a trace target
    /// pointed at stdout (`/dev/stdout`) prints into data River Pilot keeps as git
    /// printed it, a HEAD subject say; setting one takes a process that can
    /// edit git's configuration or River Pilot's environment. Nor is a credential
    /// kept in git's configuration that a trace target prints
    /// (`trace2.configParams`) taken out: switching that target on after
    /// the operation's reading takes a process that can edit git's
    /// configuration, which can read the credential there itself.
    pub fn scrub(&self, printed: &mut Vec<u8>) {
        redact(printed, &self.secrets);
    }

    fn scrubbed(&self, text: &str) -> String {
        let mut printed = text.as_bytes().to_vec();
        self.scrub(&mut printed);
        String::from_utf8(printed)
            .unwrap_or_else(|lossy| String::from_utf8_lossy(lossy.as_bytes()).into_owned())
    }
}

/// What the name of an environment variable that holds a credential has
/// in it, in any case: gh's tokens (`GH_TOKEN`, `GITHUB_TOKEN`, and their
/// enterprise forms) and the names other credentials go by. A command gets
/// them from the daemon's environment, River Pilot supplying none itself, and
/// git's trace targets print any variable they are told to by name
/// (`trace2.envVars`). Not `AUTH`, which `GIT_AUTHOR_NAME` has, nor a bare
/// `PWD`, the working directory.
const SECRET_NAME_PARTS: [&str; 10] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "SSHPASS",
    "CREDENTIAL",
    "API_KEY",
    "APIKEY",
    "PRIVATE_KEY",
];

/// How the name of an environment variable that holds a credential can
/// end, in any case: a key, a personal access token, a database password.
const SECRET_NAME_ENDS: [&str; 3] = ["_KEY", "_PAT", "_PWD"];

/// Whether an environment variable called `name` holds a credential: its
/// name has one of `SECRET_NAME_PARTS` in it or ends in one of
/// `SECRET_NAME_ENDS`.
fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    SECRET_NAME_PARTS.iter().any(|part| name.contains(part))
        || SECRET_NAME_ENDS.iter().any(|end| name.ends_with(end))
}

/// Shorter than this, a value is no credential, and taking it out would
/// take ordinary words with it.
const SHORTEST_SECRET: usize = 8;

/// The credentials a command started with `envs` has in its environment:
/// the value of every variable with a `secret_name`, as `envs` sets it or
/// as the command inherits it from this process, each as it is and as
/// git's event target writes it (`json_escaped`). The longest come first.
fn secrets_given(envs: &[(&str, &str)]) -> Vec<Vec<u8>> {
    let os_bytes = |value: std::ffi::OsString| -> Vec<u8> {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            value.into_vec()
        }
        #[cfg(not(unix))]
        {
            value.to_string_lossy().into_owned().into_bytes()
        }
    };
    let set = |name: &std::ffi::OsStr| envs.iter().any(|(given, _)| name == *given);
    let mut secrets: Vec<Vec<u8>> = std::env::vars_os()
        .filter(|(name, _)| !set(name))
        .map(|(name, value)| (name.to_string_lossy().into_owned(), os_bytes(value)))
        .chain(
            envs.iter()
                .map(|(name, value)| ((*name).to_owned(), value.as_bytes().to_vec())),
        )
        .filter(|(name, value)| secret_name(name) && value.len() >= SHORTEST_SECRET)
        .flat_map(|(_, value)| {
            let escaped = json_escaped(&value);
            [Some(value.clone()), (escaped != value).then_some(escaped)]
        })
        .flatten()
        .collect();
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
    secrets
}

/// `value` as git's JSON writes it in a string (`trace2.eventTarget`): a
/// quote, a backslash and the control characters escaped, every other byte
/// as it is.
fn json_escaped(value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len());
    for &byte in value {
        match byte {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\r' => out.extend_from_slice(b"\\r"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            control if control < 0x20 => {
                out.extend_from_slice(format!("\\u{control:04x}").as_bytes());
            }
            other => out.push(other),
        }
    }
    out
}

/// `printed` with every place any of `secrets` is in it replaced by
/// `[redacted]`, once where two overlap.
fn redact(printed: &mut Vec<u8>, secrets: &[Vec<u8>]) {
    let mut found: Vec<(usize, usize)> = secrets
        .iter()
        .flat_map(|secret| {
            memchr::memmem::find_iter(printed, secret).map(|at| (at, at + secret.len()))
        })
        .collect();
    if found.is_empty() {
        return;
    }
    found.sort_unstable();
    let mut out = Vec::with_capacity(printed.len());
    let mut from = 0;
    let mut spans = found.into_iter().peekable();
    while let Some((start, mut end)) = spans.next() {
        while let Some(&(next, next_end)) = spans.peek()
            && next <= end
        {
            end = end.max(next_end);
            spans.next();
        }
        out.extend_from_slice(&printed[from..start]);
        out.extend_from_slice(b"[redacted]");
        from = end;
    }
    out.extend_from_slice(&printed[from..]);
    *printed = out;
}

impl Drop for Before<'_> {
    /// A command that could change what a reading reads has ended: the
    /// operation's next command reads again.
    fn drop(&mut self) {
        if self.changes {
            let mut state = self.operation.lock();
            state.changing -= 1;
            state.shared.clear();
        }
    }
}

/// Whether `found` is of a partial clone, where any git command can fetch
/// from the promisor remote and print its URL failing: each command there
/// reads for itself, as one that contacts a remote does.
fn partial_clone(found: &Found) -> bool {
    found.as_ref().is_some_and(Reading::partial_clone)
}

/// Whether `program` run with `args` changes nothing a reading reads: the
/// configuration, the files that define remotes the old way, and which
/// branch HEAD names, which `includeIf "onbranch:"` reads. Only git's and
/// gh's commands that only read count; any other command, and any other
/// program, can, and a reading after it is taken again.
fn changes_nothing(program: &str, args: &[&str]) -> bool {
    let name = std::path::Path::new(program)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    match name {
        "git" => git_reads_only(args),
        "gh" => gh_reads_only(args),
        _ => false,
    }
}

/// Git's command and its arguments, past git's own options before it
/// (`-c name=value`, `-C dir`, `--git-dir=…`); `None` without one.
fn git_command<'a>(args: &'a [&'a str]) -> Option<(&'a str, &'a [&'a str])> {
    let mut rest = args;
    while let [first, tail @ ..] = rest {
        if !first.starts_with('-') {
            break;
        }
        // These take a value in the next argument unless joined with `=`.
        let takes_value = matches!(
            *first,
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        );
        rest = if takes_value {
            tail.get(1..).unwrap_or_default()
        } else {
            tail
        };
    }
    let (command, rest) = rest.split_first()?;
    Some((command, rest))
}

fn git_reads_only(args: &[&str]) -> bool {
    let Some((command, rest)) = git_command(args) else {
        return false;
    };
    let positional = || rest.iter().filter(|arg| !arg.starts_with('-')).count();
    match command {
        "rev-parse" | "status" | "log" | "diff" | "show" | "ls-files" | "ls-tree" | "ls-remote"
        | "merge-base" | "cat-file" | "for-each-ref" | "rev-list" | "describe" | "name-rev"
        | "check-ref-format" | "check-ignore" | "check-attr" | "show-ref" | "blame"
        | "shortlog" | "grep" | "var" | "version" | "count-objects" | "diff-index"
        | "diff-files" | "diff-tree" | "cherry" | "range-diff" => true,
        // `symbolic-ref HEAD refs/heads/other` moves HEAD.
        "symbolic-ref" => positional() <= 1,
        // `remote -v set-url …` and `remote -v add …` write: only these
        // shapes read.
        "remote" => matches!(
            rest,
            [] | ["-v"] | ["--verbose"] | ["get-url", ..] | ["show", ..]
        ),
        // `config name value --get` writes `name = value`, a trailing
        // argument being a value pattern: only a get or list as the first
        // argument reads.
        "config" => matches!(
            rest.first(),
            Some(
                &"get"
                    | &"list"
                    | &"--get"
                    | &"--get-all"
                    | &"--get-regexp"
                    | &"--get-urlmatch"
                    | &"--list"
                    | &"-l"
                    | &"--get-color"
                    | &"--get-colorbool"
            )
        ),
        "worktree" => rest.first() == Some(&"list"),
        "stash" => rest.first() == Some(&"list"),
        "branch" => rest == ["--show-current"],
        _ => false,
    }
}

/// Whether `program` run with `args` contacts a remote: where git prints
/// remotes' URLs in its errors, so the command reads for itself rather than
/// sharing its operation's reading. Its network time dwarfs a reading's.
fn contacts_remote(program: &str, args: &[&str]) -> bool {
    let name = std::path::Path::new(program)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    if name != "git" {
        return false;
    }
    let Some((command, rest)) = git_command(args) else {
        return false;
    };
    match command {
        "fetch" | "pull" | "push" | "clone" | "submodule" => true,
        // `--get-url` only expands the URL, contacting nothing.
        "ls-remote" => !rest.contains(&"--get-url"),
        "remote" => match rest {
            ["show", options @ ..] => !options.contains(&"-n"),
            ["update" | "prune", ..] => true,
            ["set-head", options @ ..] => options
                .iter()
                .any(|option| matches!(*option, "-a" | "--auto")),
            _ => false,
        },
        "archive" => rest.iter().any(|arg| arg.starts_with("--remote")),
        _ => false,
    }
}

fn gh_reads_only(args: &[&str]) -> bool {
    matches!(
        args,
        ["api", ..]
            | ["search", ..]
            | ["pr", "view" | "list" | "status" | "checks" | "diff", ..]
            | ["repo", "view", ..]
            | ["run", "view" | "list", ..]
            | ["issue", "view" | "list", ..]
            | ["release", "view" | "list", ..]
            | ["workflow", "view" | "list", ..]
            | ["auth", "status", ..]
    )
}
