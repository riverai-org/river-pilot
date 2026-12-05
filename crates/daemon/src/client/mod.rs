//! `river-pilot-daemon cli`: the River Pilot window's operations from a shell, for
//! people and agents on this machine or another, as the user, on every
//! daemon it reaches (`conn.rs`). A daemon shows and acts on the threads of
//! the hosts linked to it, so one target reaches them all. `cli setup`
//! installs it on another machine as `river-pilot`, a wrapper that runs it here
//! over ssh.

mod alias;
mod chat;
mod conn;
mod screen;
#[cfg(all(test, unix))]
mod tests;

use std::{
    collections::HashMap,
    ffi::OsString,
    io::Read,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Map, Value, json};

pub use conn::{Conn, Target, Targets, Unavailable};

/// The agent skill `river-pilot skill` prints: the repository's own, so agents
/// working here and those `river-pilot skill` sets up read the same text.
const SKILL: &str = include_str!("../../../../skills/river-pilot-cli/SKILL.md");

#[derive(Debug, Parser)]
#[command(
    name = "river-pilot",
    version,
    about = "Drive River Pilot from a shell: threads, the Chief of Staff, the Status Board, Needs you, and every action the window takes",
    after_help = "Exit codes: 0 done, 1 the request failed or was stopped, 2 a thread needs you, 3 still running at --timeout, 64 usage, 69 River Pilot unreachable or too old, 70 River Pilot refused the call."
)]
pub struct Cli {
    /// Use only this target from cli.toml; default every target, or the
    /// daemon on this machine when there are none.
    #[arg(long, global = true)]
    target: Option<String>,
    /// Print JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The machines this CLI reaches, kept in ~/.config/river-pilot/cli.toml.
    #[command(subcommand)]
    Target(TargetCommand),
    /// Each target's own host and the hosts linked to it.
    Hosts,
    /// List, show, start, message, wait on, stop, move, and rename threads.
    #[command(subcommand)]
    Thread(ThreadCommand),
    /// Talk to your Chief of Staff, the thread that acts for you. Without a
    /// message, shows its latest messages.
    Chief {
        message: Option<String>,
        #[command(flatten)]
        wait: Wait,
        /// Which one, when several threads act for you.
        #[arg(long)]
        thread: Option<String>,
    },
    /// Talk with threads. On a terminal it takes the whole screen: the
    /// threads in a sidebar, each under the thread it works for, and the
    /// conversation with the chosen one beside it. THREAD, an id, the start
    /// of one, or a title, is the one it opens on; without it, the first
    /// message starts a thread. In a pipe or with --plain it prints lines:
    /// each line typed is a message, and the thread's work, replies,
    /// questions, and approvals print as they arrive; the end of input
    /// leaves once the reply is whole.
    Chat {
        thread: Option<String>,
        /// Print lines instead of taking the whole terminal, which is what
        /// a pipe or an ssh session without a terminal gets anyway.
        #[arg(long)]
        plain: bool,
        #[command(flatten)]
        place: Place,
    },
    /// The Status Board: totals, and activity across every linked host.
    Board {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Needs you: decisions, questions, and approvals waiting for you.
    Needs,
    /// Answer a thread's pending question, or a decision it put on Needs
    /// you.
    Answer {
        thread: String,
        /// The question's id, when the thread has several waiting (`river-pilot
        /// needs --json` lists them).
        #[arg(long)]
        question: Option<String>,
        /// The answer's text, for a one-question batch.
        #[arg(long)]
        text: Option<String>,
        /// A chosen option, for a one-question batch; repeat for several.
        #[arg(long)]
        choose: Vec<String>,
        /// Decline to answer a one-question batch.
        #[arg(long)]
        skip: bool,
        /// Every answer as JSON, `{"<question id>": {"selected": [...],
        /// "text": "...", "skipped": false}}`, or `-` for stdin.
        #[arg(long, conflicts_with_all = ["text", "choose", "skip"])]
        answers: Option<String>,
    },
    /// Allow a thread's pending approval, or deny it.
    Approve {
        thread: String,
        /// The approval's id, as `needs --json` (`itemId`) or a `--wait`
        /// that stopped on it shows it; needed when the thread has several.
        #[arg(long)]
        approval: Option<String>,
        #[arg(long)]
        deny: bool,
    },
    /// Search every thread's transcript, as the window's search does.
    Search { query: String },
    /// Warps and their thread counts.
    Warps,
    /// Any action the window takes, by its name: `river-pilot act set_title
    /// id=<thread> title=Hello`. FIELDS are `key=text`, `key:=<json>`,
    /// `key=@file`, or `key=@-` for stdin, which keeps secrets out of argv.
    Act { name: String, fields: Vec<String> },
    /// Any workflow operation, by its name: `river-pilot workflow plans`.
    Workflow {
        operation: String,
        #[arg(long, default_value = "")]
        thread: String,
        fields: Vec<String>,
    },
    /// Any backend method, by its name: `river-pilot backend
    /// web_search_set_key key=@-`.
    Backend { method: String, fields: Vec<String> },
    /// A raw session call as JSON, or `-` for stdin: `{"request":
    /// "transcript_page", "threadId": "…"}`.
    Call { call: String },
    /// Run a command as the user on a host linked to this one, or on this
    /// one, from its home folder. Its input and output pass through in
    /// memory and are never saved, so it may carry a secret: `river-pilot exec
    /// --host mac-mini -- op read 'op://Vault/Item/password' | docker login
    /// --password-stdin`. One argument is a shell command line; several are
    /// a program and its arguments. At --timeout its process group is
    /// killed; processes it detaches on purpose (`set -m` jobs, `setsid`,
    /// daemons) are not tracked. It usually also ends when this does, or
    /// when whatever reads its output goes away. Exits with the command's
    /// status: 124 when it timed out, 128+N when signal N ended it, 141
    /// when nothing read its output.
    Exec {
        /// The linked host, by name or id; default this one.
        #[arg(long)]
        host: Option<String>,
        /// Send this command's stdin, up to 1 MiB; without it the command
        /// reads none.
        #[arg(short = 'i', long)]
        stdin: bool,
        /// Seconds before the command's process group is killed, at least 1.
        #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Print the agent skill that teaches this CLI.
    Skill {
        /// As a plain markdown memory file for an agent on another machine:
        /// no frontmatter, opening with when to use it.
        #[arg(long)]
        memory: bool,
    },
    /// Print a script that installs `river-pilot` on another machine, such as
    /// one an agent runs on: a wrapper that runs this CLI here over `ssh
    /// DESTINATION`, the name that machine reaches this one by. Run it
    /// there: `ssh <this machine> <this binary> cli setup <this machine> |
    /// sh`.
    Setup { destination: String },
}

#[derive(Debug, Subcommand)]
enum TargetCommand {
    List,
    /// Add a machine: reached over ssh as NAME, or as --ssh, or through a
    /// forwarded --socket.
    Add {
        name: String,
        #[arg(long)]
        ssh: Option<String>,
        #[arg(long, conflicts_with = "ssh")]
        socket: Option<PathBuf>,
    },
    Remove {
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum ThreadCommand {
    /// Non-retired threads on every linked host.
    List {
        /// A warp's id or name.
        #[arg(long)]
        warp: Option<String>,
        #[arg(long, value_parser = ["active", "backlog"])]
        placement: Option<String>,
        /// idle, running, waiting, delegating, failed, disconnected, killed.
        #[arg(long)]
        status: Vec<String>,
        #[arg(long)]
        unread: bool,
        /// Only threads with something in Needs you.
        #[arg(long)]
        needs_human: bool,
        /// Keep the list on screen as a sidebar for a terminal pane: each
        /// thread under the thread it works for, drawn again when it
        /// changes, until Ctrl-C.
        #[arg(long, conflicts_with = "json")]
        watch: bool,
    },
    /// A thread's state and latest messages.
    Show {
        thread: String,
        #[arg(long, default_value_t = 10)]
        messages: usize,
    },
    /// Start a thread and send it a message (`-` reads stdin).
    New {
        message: String,
        #[command(flatten)]
        place: Place,
        #[command(flatten)]
        key: Key,
        #[command(flatten)]
        wait: Wait,
    },
    /// Send a thread a message (`-` reads stdin). It waits for a running
    /// turn to end unless --steer.
    Send {
        thread: String,
        message: String,
        /// Join the running turn instead of queueing.
        #[arg(long)]
        steer: bool,
        #[command(flatten)]
        key: Key,
        #[command(flatten)]
        wait: Wait,
    },
    /// Wait for a request sent earlier and print its reply.
    Wait {
        thread: String,
        request: String,
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Stop the running turn.
    Stop {
        thread: String,
    },
    /// Move a thread to Active, Backlog, or Retired, or into a warp.
    Move {
        thread: String,
        #[arg(value_parser = ["active", "backlog", "retired"])]
        placement: Option<String>,
        /// A warp's id or name; `none` takes it out of its warp.
        #[arg(long)]
        warp: Option<String>,
    },
    Rename {
        thread: String,
        title: String,
    },
    /// Sets or clears an extension-owned boolean flag on a thread.
    Flag {
        thread: String,
        flag: String,
        /// Clear the flag instead of setting it.
        #[arg(long)]
        off: bool,
    },
}

/// Where and how a new thread starts.
#[derive(Debug, clap::Args)]
struct Place {
    /// The host to run it on, by name or id; default the target's own.
    #[arg(long)]
    host: Option<String>,
    /// Its working folder; default the host's.
    #[arg(long)]
    cwd: Option<String>,
    /// Default the message's first line.
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    effort: Option<String>,
    /// In a new git worktree of the folder's repository.
    #[arg(long)]
    worktree: bool,
    #[arg(long, requires = "worktree")]
    branch: Option<String>,
    /// Extension-owned boolean flag to set on the new thread (repeatable).
    #[arg(long = "flag")]
    flags: Vec<String>,
}

impl Place {
    /// Creates `thread`, titled from `message` unless a title was given,
    /// and returns the target that reaches it.
    fn create<'a>(
        &self,
        river_pilot: &'a mut RiverPilot,
        thread: &str,
        message: &str,
    ) -> Result<&'a mut Conn> {
        let title = self.title.clone().unwrap_or_else(|| title_of(message));
        let mut input = json!({"title": title, "newWorktree": self.worktree});
        for (field, value) in [
            ("cwd", &self.cwd),
            ("model", &self.model),
            ("effort", &self.effort),
            ("branch", &self.branch),
        ] {
            if let Some(value) = value {
                input[field] = json!(value);
            }
        }
        if !self.flags.is_empty() {
            input["flags"] = json!(self.flags);
        }
        let conn = match &self.host {
            Some(host) => river_pilot.host(host, &mut input),
            None => river_pilot.first(),
        };
        if !self.flags.is_empty() && !conn.can(river_pilot_core::link::THREAD_FLAGS)? {
            bail!(Unavailable(format!(
                "{} runs a River Pilot that does not support thread flags; update it",
                conn.target.name
            )));
        }
        // A thread on a linked host starts in the folder the link names
        // for it, as one the window starts there does, when the command
        // names none: that host has no default folder of its own to take.
        if let Some(host) = input["host"].as_str().map(str::to_owned)
            && (self.cwd.is_none() || !self.flags.is_empty())
        {
            let hosts = conn.hosts()?;
            let listed = |under: &Value| under.as_array().cloned().unwrap_or_default();
            let peers = listed(&hosts["hosts"]);
            // The host as its link shows it: by its id, or by its name.
            let chosen = peers
                .iter()
                .find(|linked| linked["id"] == host || linked["name"] == host);
            if !self.flags.is_empty()
                && let Some(caps) =
                    chosen.and_then(|linked| linked["daemon"]["capabilities"].as_array())
                && !caps
                    .iter()
                    .any(|cap| cap == river_pilot_core::link::THREAD_FLAGS)
            {
                let name = chosen
                    .and_then(|linked| linked["name"].as_str())
                    .unwrap_or(&host);
                bail!(Unavailable(format!(
                    "{name} runs a River Pilot that does not support thread flags; update it"
                )));
            }
            if self.cwd.is_none() {
                let name = chosen.map_or(json!(host), |linked| linked["name"].clone());
                // The settings name a folder for the host this daemon links
                // to, by that host's name. The folder is the chosen host's
                // only when the chosen host is that link: not a host that
                // linked itself to this daemon under the same name, which
                // shows in place of a link not made yet, and not one of two
                // hosts of one name, which cannot be told apart there. Such a
                // host starts the thread in its own default folder.
                let outgoing = chosen.is_some_and(|linked| linked["inbound"] != true);
                let one = |named: &[Value]| {
                    named.iter().filter(|linked| linked["name"] == name).count() == 1
                };
                let settings = listed(&hosts["config"]["hosts"]);
                let workspace = settings
                    .iter()
                    .find(|linked| linked["name"] == name)
                    .filter(|_| outgoing && one(&peers) && one(&settings))
                    .map(|linked| linked["workspace"].clone())
                    .filter(|workspace| {
                        workspace.as_str().is_some_and(|folder| !folder.is_empty())
                    });
                if let Some(workspace) = workspace {
                    input["cwd"] = workspace;
                }
            }
        }
        let created = conn.workflow(thread, "create", input)?;
        if !self.flags.is_empty() {
            let actual: std::collections::HashSet<&str> = created["flags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            for flag in &self.flags {
                let flag = flag.trim();
                if flag.is_empty() || !actual.contains(flag) {
                    bail!(
                        "{} created thread {thread} without requested flag {flag:?}; refusing to send the message",
                        conn.target.name
                    );
                }
            }
        }
        Ok(conn)
    }
}

#[derive(Debug, clap::Args)]
struct Wait {
    /// Wait for the reply and print it.
    #[arg(long)]
    wait: bool,
    /// Seconds --wait waits before exiting 3.
    #[arg(long, default_value_t = 600)]
    timeout: u64,
}

#[derive(Debug, clap::Args)]
struct Key {
    /// Makes a retry with the same key the same request, never a second
    /// one.
    #[arg(long)]
    key: Option<String>,
}

impl Key {
    /// The id for `kind`: derived from the key, or new.
    fn id(&self, kind: &str) -> String {
        match &self.key {
            Some(key) => {
                use sha2::Digest;
                let digest = sha2::Sha256::digest(format!("river-pilot {kind}\0{key}"));
                let bytes: [u8; 16] = digest[..16].try_into().expect("16 of 32 bytes");
                uuid::Builder::from_custom_bytes(bytes).into_uuid()
            }
            None => uuid::Uuid::new_v4(),
        }
        .to_string()
    }
}

/// The models the full-screen chat's Ctrl-O lists for `thread`, through
/// the daemon at `socket`, by the screen's own calls. Only for the
/// end-to-end test of `river-pilot chat` (`tests/cli.rs`), which reads them from
/// a running daemon: a call the daemon refuses fails it there.
#[doc(hidden)]
pub fn screen_models(socket: &std::path::Path, thread: &str) -> Result<Vec<Value>> {
    screen::models_for(socket, thread)
}

/// Runs `river-pilot` with `args` (the program name first) and returns its exit
/// code.
pub fn main(args: impl IntoIterator<Item = OsString>) -> u8 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return if error.use_stderr() { 64 } else { 0 };
        }
    };
    let json = cli.json;
    match run(cli) {
        Ok(code) => code,
        Err(error) => {
            if json {
                println!("{}", json!({"error": format!("{error:#}")}));
            }
            eprintln!("river_pilot: {error:#}");
            if error.chain().any(|cause| cause.is::<conn::TimedOut>()) {
                3
            } else if error.chain().any(|cause| cause.is::<Unavailable>()) {
                69
            } else if error
                .chain()
                .any(|cause| cause.is::<crate::control::Refused>())
            {
                70
            } else {
                1
            }
        }
    }
}

fn run(cli: Cli) -> Result<u8> {
    let out = Out { json: cli.json };
    let river_pilot = || RiverPilot::open(cli.target.as_deref());
    match cli.command {
        Command::Target(command) => target(command, &out),
        Command::Skill { memory } => {
            print!(
                "{}",
                if memory {
                    memory_skill()
                } else {
                    SKILL.to_owned()
                }
            );
            Ok(0)
        }
        Command::Setup { destination } => {
            print!("{}", setup(&destination)?);
            Ok(0)
        }
        Command::Hosts => out.value(&labelled(river_pilot()?.each(Conn::hosts)?)),
        Command::Thread(command) => thread(&mut river_pilot()?, command, &out),
        Command::Chief {
            message,
            wait,
            thread,
        } => {
            let mut river_pilot = river_pilot()?;
            if message.is_some() && wait.wait {
                river_pilot.bound(wait.timeout);
            }
            let id = match thread {
                Some(thread) => thread,
                None => river_pilot.chief()?,
            };
            match message {
                Some(message) => send(
                    &mut river_pilot,
                    &id,
                    &message,
                    false,
                    &Key { key: None },
                    &wait,
                    &out,
                ),
                None => show(&mut river_pilot, &id, 10, &out),
            }
        }
        Command::Chat {
            thread,
            plain,
            place,
        } => {
            use std::io::IsTerminal;
            ensure!(
                !out.json,
                "chat prints text for a person; use `thread send --wait --json`"
            );
            if !plain && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
                return screen::run(river_pilot()?, thread, place, alias::Aliases::load());
            }
            chat::chat(
                &mut river_pilot()?,
                thread,
                &place,
                alias::Aliases::load(),
                std::io::BufReader::new(std::io::stdin()),
                &mut std::io::stdout(),
            )
        }
        Command::Board { limit } => out.value(&labelled(river_pilot()?.each(|conn| {
            let stats = conn.backend("state", json!({}))?["stats"].take();
            let activity = conn.workflow(
                "",
                "status_activity",
                json!({"paged": true, "hosts": true, "limit": limit}),
            )?;
            Ok(json!({"stats": stats, "activity": activity}))
        })?)),
        Command::Needs => needs(&mut river_pilot()?, &out),
        Command::Answer {
            thread,
            question,
            text,
            choose,
            skip,
            answers,
        } => {
            let mut river_pilot = river_pilot()?;
            let (id, questions) = pending_question(&mut river_pilot, &thread, question.as_deref())?;
            let answers: Value = match answers {
                Some(answers) => serde_json::from_str(&text_argument(&answers)?)
                    .context("--answers is not JSON")?,
                None => {
                    let [only] = questions.as_slice() else {
                        bail!(
                            "This question batch asks several questions; answer them with --answers"
                        );
                    };
                    json!({only["id"].as_str().unwrap_or_default(): {"selected": choose, "text": text.unwrap_or_default(), "skipped": skip}})
                }
            };
            river_pilot.thread(&thread)?.workflow(
                &thread,
                "answer_question",
                json!({"id": id, "answers": answers}),
            )?;
            out.done(&format!("Answered {thread}"))
        }
        Command::Approve {
            thread,
            approval,
            deny,
        } => {
            approve(&mut river_pilot()?, &thread, approval, deny)?;
            out.done(if deny { "Denied" } else { "Allowed" })
        }
        Command::Search { query } => {
            out.value(&labelled(river_pilot()?.each(|conn| {
                conn.backend("search_threads", json!({"query": query}))
            })?))
        }
        Command::Warps => out.value(&river_pilot()?.sidebar(json!({}))?["warps"]),
        Command::Act { name, fields } => {
            let mut action = object(&fields)?;
            action.insert("action".into(), json!(name));
            let action = Value::Object(action);
            let mut river_pilot = river_pilot()?;
            let conn = match action["id"].as_str() {
                Some(id) => river_pilot.thread(id)?,
                _ => river_pilot.first(),
            };
            out.value(&conn.act(action)?)
        }
        Command::Workflow {
            operation,
            thread,
            fields,
        } => {
            let input = Value::Object(object(&fields)?);
            let mut river_pilot = river_pilot()?;
            let conn = if thread.is_empty() {
                river_pilot.first()
            } else {
                river_pilot.thread(&thread)?
            };
            out.value(&conn.workflow(&thread, &operation, input)?)
        }
        Command::Backend { method, fields } => {
            let params = Value::Object(object(&fields)?);
            out.value(&river_pilot()?.first().backend(&method, params)?)
        }
        Command::Call { call } => {
            let call: Value =
                serde_json::from_str(&text_argument(&call)?).context("the call is not JSON")?;
            out.value(&river_pilot()?.first().call(call)?)
        }
        Command::Exec {
            host,
            stdin,
            timeout,
            command,
        } => {
            let input = if stdin { read_input()? } else { Vec::new() };
            exec(
                river_pilot()?.first(),
                json!({
                    "request": "host_run",
                    "host": host,
                    "command": command_line(&command),
                    "stdin": river_pilot_core::host_exec::encode(&input),
                    "timeoutSecs": timeout,
                }),
                timeout,
            )
        }
    }
}

/// Every target a command may use, connected on first use.
struct RiverPilot {
    conns: Vec<Conn>,
}

impl RiverPilot {
    fn open(target: Option<&str>) -> Result<Self> {
        let targets = Targets::load()?.targets;
        let chosen = match target {
            Some(name) => vec![
                targets
                    .into_iter()
                    .find(|target| target.name == name)
                    .with_context(|| {
                        format!(
                            "No target {name} in {}; add it with `river-pilot target add {name}`",
                            Targets::file().display()
                        )
                    })?,
            ],
            None if targets.is_empty() => vec![Target {
                name: "this machine".into(),
                ssh: None,
                socket: None,
            }],
            None => targets,
        };
        Ok(Self {
            conns: chosen.into_iter().map(Conn::new).collect(),
        })
    }

    fn first(&mut self) -> &mut Conn {
        &mut self.conns[0]
    }

    /// The target for `thread`: the one whose daemon owns it, else the
    /// first whose daemon shows it and forwards to the owner.
    fn thread(&mut self, thread: &str) -> Result<&mut Conn> {
        if self.conns.len() == 1 {
            return Ok(self.first());
        }
        let mut shown = None;
        for (index, conn) in self.conns.iter_mut().enumerate() {
            let host = match conn.backend("thread_host", json!({"threadId": thread})) {
                Ok(host) => host,
                Err(error) if error.is::<conn::TimedOut>() => return Err(error),
                Err(_) => continue,
            };
            if conn.hosts().is_ok_and(|hosts| hosts["self"]["id"] == host) {
                shown = Some(index);
                break;
            }
            shown.get_or_insert(index);
        }
        let index = shown.with_context(|| format!("No target shows thread {thread}"))?;
        Ok(&mut self.conns[index])
    }

    /// Bounds every call from here, routing and connecting included, by
    /// `timeout` seconds from now, unless the command already set a
    /// deadline; a call past it is `TimedOut`.
    fn bound(&mut self, timeout: u64) {
        let deadline = Instant::now() + Duration::from_secs(timeout);
        for conn in &mut self.conns {
            conn.deadline.get_or_insert(deadline);
        }
    }

    /// The sidebar across targets: each thread once, from the target that
    /// owns it when one does, with the name of its host.
    fn sidebar(&mut self, query: Value) -> Result<Value> {
        let by_warp = !query["filter"]["warp"].is_null();
        let mut unknown = None;
        let answers = self.each(|conn| {
            let hosts = conn.hosts()?;
            let state = match conn.backend("state", query.clone()) {
                // A warp this target does not have: no threads here.
                Err(error) if by_warp && error.is::<crate::control::Refused>() => {
                    unknown = Some(error);
                    json!({})
                }
                state => state?,
            };
            Ok(json!({"hosts": hosts, "state": state}))
        })?;
        if let Some(error) = unknown
            && answers
                .iter()
                .all(|(_, answer)| answer["state"] == json!({}))
        {
            return Err(error);
        }
        let (mut threads, mut needs, mut warps) = (Vec::<Value>::new(), Vec::new(), Vec::new());
        let mut names = HashMap::new();
        for (_, answer) in &answers {
            let (hosts, state) = (&answer["hosts"], &answer["state"]);
            for host in std::iter::once(&hosts["self"])
                .chain(hosts["hosts"].as_array().into_iter().flatten())
            {
                if let (Some(id), Some(name)) = (host["id"].as_str(), host["name"].as_str()) {
                    names.insert(id.to_owned(), name.to_owned());
                }
            }
            for thread in state["threads"].as_array().into_iter().flatten() {
                match threads.iter_mut().find(|seen| seen["id"] == thread["id"]) {
                    Some(seen) if thread["host"] == hosts["self"]["id"] => *seen = thread.clone(),
                    Some(_) => {}
                    None => threads.push(thread.clone()),
                }
            }
            merge(&mut needs, &state["needsHuman"], |a, b| {
                a["id"] == b["id"] && a["threadId"] == b["threadId"]
            });
            merge(&mut warps, &state["warps"], |a, b| a["id"] == b["id"]);
        }
        for thread in &mut threads {
            if let Some(name) = thread["host"].as_str().and_then(|host| names.get(host)) {
                thread["hostName"] = json!(name);
            }
        }
        Ok(json!({"threads": threads, "needsHuman": needs, "warps": warps}))
    }

    /// Runs `read` on every target. With several, one that cannot be
    /// reached is skipped with a note; none answering is `Unavailable`.
    fn each(
        &mut self,
        mut read: impl FnMut(&mut Conn) -> Result<Value>,
    ) -> Result<Vec<(String, Value)>> {
        let several = self.conns.len() > 1;
        let mut answers = Vec::new();
        for conn in &mut self.conns {
            match read(conn) {
                Ok(answer) => answers.push((conn.target.name.clone(), answer)),
                Err(error) if several && error.chain().any(|cause| cause.is::<Unavailable>()) => {
                    eprintln!("river_pilot: skipping {}: {error:#}", conn.target.name);
                }
                Err(error) => return Err(error),
            }
        }
        ensure!(
            !answers.is_empty(),
            Unavailable("No target answered".into())
        );
        Ok(answers)
    }

    /// `thread`'s sidebar entry.
    fn entry(&mut self, thread: &str) -> Result<Value> {
        self.sidebar(json!({}))?["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["id"] == thread)
            .cloned()
            .with_context(|| format!("No live thread {thread}"))
    }

    /// The id of the thread a person names: an id, the start of one, or a
    /// title, when one live thread has it. A whole id is taken as it is, so
    /// a retired thread is reached by its id.
    fn named(&mut self, wanted: &str) -> Result<String> {
        if uuid::Uuid::parse_str(wanted).is_ok() {
            return Ok(wanted.to_owned());
        }
        let sidebar = self.sidebar(json!({}))?;
        let found: Vec<&Value> = sidebar["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|thread| {
                thread["title"] == wanted
                    || thread["id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with(wanted))
            })
            .collect();
        match found.as_slice() {
            [thread] => Ok(text(&thread["id"])),
            [] => bail!(
                "No live thread has the title {wanted:?} or an id that starts with it; `river-pilot thread list` shows them"
            ),
            several => bail!(
                "Several threads match {wanted:?}; name one by its id: {}",
                several
                    .iter()
                    .map(|thread| format!("{} ({})", text(&thread["id"]), text(&thread["title"])))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// The one thread that acts for the user.
    fn chief(&mut self) -> Result<String> {
        let sidebar = self.sidebar(json!({}))?;
        let chiefs: Vec<&Value> = sidebar["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|thread| thread["delegate"] == true)
            .collect();
        match chiefs.as_slice() {
            [chief] => Ok(chief["id"].as_str().unwrap_or_default().to_owned()),
            [] => bail!(
                "No thread acts for you. In River Pilot, right-click your Chief of Staff and choose Acts for me"
            ),
            several => bail!(
                "Several threads act for you; pick one with --thread: {}",
                several
                    .iter()
                    .map(|thread| format!(
                        "{} ({})",
                        thread["id"].as_str().unwrap_or_default(),
                        thread["title"].as_str().unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl RiverPilot {
    /// The target to start a thread on `host` from: the one that is that
    /// host, else the first, which forwards the create to its linked host.
    fn host(&mut self, host: &str, input: &mut Value) -> &mut Conn {
        let named = |entry: &Value| entry["id"] == host || entry["name"] == host;
        let listed: Vec<Value> = self
            .conns
            .iter_mut()
            .map(|conn| conn.hosts().unwrap_or_default())
            .collect();
        if let Some(own) = listed.iter().position(|hosts| named(&hosts["self"])) {
            return &mut self.conns[own];
        }
        // A target linked to that host forwards the create to it.
        input["host"] = json!(host);
        let linked = listed.iter().position(|hosts| {
            hosts["hosts"]
                .as_array()
                .is_some_and(|linked| linked.iter().any(named))
        });
        &mut self.conns[linked.unwrap_or_default()]
    }
}

fn thread(river_pilot: &mut RiverPilot, command: ThreadCommand, out: &Out) -> Result<u8> {
    match command {
        ThreadCommand::List {
            warp,
            placement,
            status,
            unread,
            needs_human,
            watch,
        } => {
            let mut filter = Map::new();
            for (key, value) in [
                ("warp", warp.map(Value::from)),
                ("placement", placement.map(Value::from)),
            ] {
                if let Some(value) = value {
                    filter.insert(key.into(), value);
                }
            }
            if !status.is_empty() {
                filter.insert("status".into(), json!(status));
            }
            if unread {
                filter.insert("unread".into(), json!(true));
            }
            if needs_human {
                filter.insert("needsHuman".into(), json!(true));
            }
            if watch {
                return chat::sidebar(
                    river_pilot,
                    &json!({"filter": filter}),
                    &mut std::io::stdout(),
                );
            }
            let mut sidebar = river_pilot.sidebar(json!({"filter": filter}))?;
            let threads = sidebar["threads"].take();
            if out.json {
                println!("{threads}");
                return Ok(0);
            }
            for thread in threads.as_array().into_iter().flatten() {
                let needs = if !thread["pendingQuestion"].is_null() {
                    "  [question]"
                } else if !thread["pendingApproval"].is_null() {
                    "  [approval]"
                } else {
                    ""
                };
                println!(
                    "{}  {:<12} {:<12} {}{needs}",
                    text(&thread["id"]),
                    text(&thread["status"]),
                    text(&thread["hostName"]),
                    text(&thread["title"]),
                );
            }
            Ok(0)
        }
        ThreadCommand::Show { thread, messages } => show(river_pilot, &thread, messages, out),
        ThreadCommand::New {
            message,
            place,
            key,
            wait,
        } => {
            let message = text_argument(&message)?;
            if wait.wait {
                river_pilot.bound(wait.timeout);
            }
            let thread = key.id("thread");
            let conn = place.create(river_pilot, &thread, &message)?;
            send_on(conn, &thread, &message, false, &key, &wait, out)
        }
        ThreadCommand::Send {
            thread,
            message,
            steer,
            key,
            wait,
        } => send(river_pilot, &thread, &message, steer, &key, &wait, out),
        ThreadCommand::Wait {
            thread,
            request,
            timeout,
        } => {
            river_pilot.bound(timeout);
            wait_for(
                river_pilot.thread(&thread)?,
                &thread,
                &request,
                timeout,
                out,
            )
        }
        ThreadCommand::Stop { thread } => {
            river_pilot
                .thread(&thread)?
                .act(json!({"action": "stop", "id": thread}))?;
            out.done("Stopped")
        }
        ThreadCommand::Move {
            thread,
            placement,
            warp,
        } => {
            ensure!(
                placement.is_some() || warp.is_some(),
                "Name a placement, --warp, or both"
            );
            let conn = river_pilot.thread(&thread)?;
            if let Some(warp) = warp {
                let warp = match warp.as_str() {
                    "none" => Value::Null,
                    wanted => conn.backend("state", json!({}))?["warps"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|warp| warp["id"] == wanted || warp["name"] == wanted)
                        .map(|warp| warp["id"].clone())
                        .with_context(|| format!("No warp {wanted}"))?,
                };
                conn.act(json!({"action": "assign_warp", "id": thread, "warp": warp}))?;
            }
            if let Some(placement) = placement {
                conn.act(json!({"action": "set_placement", "id": thread, "placement": placement}))?;
            }
            out.done("Moved")
        }
        ThreadCommand::Rename { thread, title } => {
            river_pilot
                .thread(&thread)?
                .act(json!({"action": "set_title", "id": thread, "title": title}))?;
            out.done("Renamed")
        }
        ThreadCommand::Flag { thread, flag, off } => {
            let enabled = !off;
            river_pilot.thread(&thread)?.act(
                json!({"action": "set_flag", "id": thread, "flag": flag, "enabled": enabled}),
            )?;
            out.done(if enabled { "Flag set" } else { "Flag cleared" })
        }
    }
}

fn show(river_pilot: &mut RiverPilot, thread: &str, messages: usize, out: &Out) -> Result<u8> {
    // A retired thread has no sidebar entry; its messages still show.
    let entry = river_pilot.entry(thread).unwrap_or(Value::Null);
    let shown = messages_of(river_pilot.thread(thread)?, thread, messages)?;
    if out.json {
        println!("{}", json!({"thread": entry, "messages": shown}));
        return Ok(0);
    }
    if !entry.is_null() {
        println!("{}", text(&entry["title"]));
        println!(
            "{}  {}  {}",
            thread,
            text(&entry["status"]),
            text(&entry["hostName"])
        );
    }
    for message in &shown {
        println!(
            "\n[{}] {}\n{}",
            text(&message["kind"]),
            text(&message["at"]),
            text(&message["text"])
        );
    }
    Ok(0)
}

/// Each target's answer, with the target's name in it.
fn labelled(answers: Vec<(String, Value)>) -> Value {
    answers
        .into_iter()
        .map(|(target, mut answer)| {
            answer["target"] = json!(target);
            answer
        })
        .collect()
}

/// Adds to `into` each value of the array `from` that `same` finds no
/// match for.
fn merge(into: &mut Vec<Value>, from: &Value, same: fn(&Value, &Value) -> bool) {
    for value in from.as_array().into_iter().flatten() {
        if !into.iter().any(|seen| same(seen, value)) {
            into.push(value.clone());
        }
    }
}

/// `thread`'s latest `count` messages, oldest first, read back through
/// as many transcript pages as that takes.
fn messages_of(conn: &mut Conn, thread: &str, count: usize) -> Result<Vec<Value>> {
    let (mut shown, mut before) = (Vec::new(), Value::Null);
    loop {
        let mut page =
            conn.call(json!({"request": "transcript_page", "threadId": thread, "before": before}))?;
        let mut older: Vec<Value> = page["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| {
                matches!(
                    item["kind"].as_str(),
                    Some("user" | "assistant" | "question" | "error")
                )
            })
            .map(|item| json!({"id": item["id"], "kind": item["kind"], "at": item["at"], "text": item_text(item)}))
            .collect();
        older.append(&mut shown);
        shown = older;
        before = page["before"].take();
        if shown.len() >= count || before.is_null() {
            break;
        }
    }
    shown.drain(..shown.len().saturating_sub(count));
    Ok(shown)
}

fn send(
    river_pilot: &mut RiverPilot,
    thread: &str,
    message: &str,
    steer: bool,
    key: &Key,
    wait: &Wait,
    out: &Out,
) -> Result<u8> {
    let message = text_argument(message)?;
    if wait.wait {
        river_pilot.bound(wait.timeout);
    }
    send_on(
        river_pilot.thread(thread)?,
        thread,
        &message,
        steer,
        key,
        wait,
        out,
    )
}

fn send_on(
    conn: &mut Conn,
    thread: &str,
    message: &str,
    steer: bool,
    key: &Key,
    wait: &Wait,
    out: &Out,
) -> Result<u8> {
    let request = key.id(&format!("request {thread}"));
    let mut action = json!({"action": "send", "id": thread, "request": request, "prompt": message});
    if steer {
        action["delivery"] = json!("steer");
    }
    conn.act(action)?;
    if wait.wait {
        return wait_for(conn, thread, &request, wait.timeout, out);
    }
    if out.json {
        println!("{}", json!({"threadId": thread, "requestId": request}));
    } else {
        println!("thread {thread}\nrequest {request}");
    }
    Ok(0)
}

/// Follows a request until it settles, needs the user, or `timeout`
/// seconds pass, and prints the reply or what holds it.
fn wait_for(conn: &mut Conn, thread: &str, request: &str, timeout: u64, out: &Out) -> Result<u8> {
    // The command's deadline, set before it routed and sent (`bound`).
    let deadline = *conn
        .deadline
        .get_or_insert_with(|| Instant::now() + Duration::from_secs(timeout));
    let mut pause = Duration::from_millis(250);
    let (code, mut status) = loop {
        let status = match conn.backend(
            "request_status",
            json!({"threadId": thread, "requestId": request}),
        ) {
            Ok(status) => status,
            Err(error) if error.is::<conn::TimedOut>() => break (3, json!({})),
            Err(error) => return Err(error),
        };
        let paused = status["state"] == "queued" && status["thread"]["queuePaused"] == true;
        if status["state"] == "completed" {
            break (u8::from(status["outcome"] != "replied"), status);
        }
        if !status["question"].is_null() || !status["approval"].is_null() || paused {
            break (2, status);
        }
        if Instant::now() >= deadline {
            break (3, status);
        }
        std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
        pause = (pause * 2).min(Duration::from_secs(2));
    };
    status["threadId"] = json!(thread);
    status["requestId"] = json!(request);
    if out.json {
        println!("{status}");
        return Ok(code);
    }
    match code {
        0 => println!("{}", text(&status["reply"])),
        1 => eprintln!(
            "Request {request} {}: {}",
            text(&status["outcome"]),
            text(&status["reply"])
        ),
        // The question or approval may be in a thread doing delegated work.
        2 if !status["question"].is_null() => {
            let holder = text(&status["question"]["threadId"]);
            println!("{}", item_text(&status["question"]));
            eprintln!(
                "Thread {holder} asks you; `river-pilot answer {holder} --question {} …`",
                text(&status["question"]["id"])
            );
        }
        2 if !status["approval"].is_null() => {
            let holder = text(&status["approval"]["threadId"]);
            println!("{}", text(&status["approval"]["text"]));
            eprintln!(
                "Thread {holder} waits for approval; `river-pilot approve {holder} --approval {}` or `--deny`",
                text(&status["approval"]["id"])
            );
        }
        2 => eprintln!("Thread {thread}'s queue is paused; resume it in River Pilot"),
        _ => eprintln!(
            "Still waiting after {timeout}s; resume with `river-pilot thread wait {thread} {request}`"
        ),
    }
    Ok(code)
}

fn needs(river_pilot: &mut RiverPilot, out: &Out) -> Result<u8> {
    let sidebar = river_pilot.sidebar(json!({}))?;
    let mut needs: Vec<Value> = sidebar["needsHuman"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|need| need["dismissed"] != true)
        .cloned()
        .collect();
    // A thread's blocking question or approval, unless Needs you lists it.
    for thread in sidebar["threads"].as_array().into_iter().flatten() {
        for kind in ["question", "approval"] {
            let pending = &thread[if kind == "question" {
                "pendingQuestion"
            } else {
                "pendingApproval"
            }];
            let listed = needs
                .iter()
                .any(|need| need["itemId"] == pending["id"] || need[kind]["id"] == pending["id"]);
            if !pending.is_null() && !listed {
                needs.push(json!({"kind": kind, "threadId": thread["id"], "threadTitle": thread["title"], kind: pending}));
            }
        }
    }
    if out.json {
        println!("{}", json!(needs));
        return Ok(0);
    }
    for need in &needs {
        let questions = questions_of(&need["question"]);
        let what = if !questions.is_empty() {
            questions
                .iter()
                .map(|question| text(&question["question"]))
                .collect::<Vec<_>>()
                .join(" / ")
        } else if need["approval"].is_object() {
            text(&need["approval"]["text"])
        } else {
            text(&need["title"])
        };
        println!(
            "{}  {:<12} {}: {what}",
            text(&need["threadId"]),
            text(&need["kind"]),
            text(&need["threadTitle"])
        );
    }
    Ok(0)
}

/// Allows or denies one pending approval of `thread`: `approval`, or the
/// thread's only one. An approval is never guessed among several.
fn approve(
    river_pilot: &mut RiverPilot,
    thread: &str,
    approval: Option<String>,
    deny: bool,
) -> Result<()> {
    let request = match approval {
        // The daemon refuses one no longer pending.
        Some(approval) => approval,
        None => {
            let pending: Vec<String> = river_pilot.sidebar(json!({}))?["needsHuman"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|need| need["kind"] == "approval" && need["threadId"] == thread)
                .filter_map(|need| need["itemId"].as_str().map(str::to_owned))
                .collect();
            match pending.as_slice() {
                [only] => only.clone(),
                [] => bail!("Thread {thread} has no pending approval"),
                _ => bail!(
                    "Thread {thread} has several pending approvals; pick one with --approval: {}",
                    pending.join(", ")
                ),
            }
        }
    };
    river_pilot
        .thread(thread)?
        .act(json!({"action": "approve", "id": thread, "request": request, "allow": !deny}))?;
    Ok(())
}

/// The questions of a question item, or of a sidebar's pending question.
fn questions_of(question: &Value) -> Vec<Value> {
    question["request"]["questions"]
        .as_array()
        .or(question["questions"].as_array())
        .cloned()
        .unwrap_or_default()
}

/// The question `thread` waits on, or a decision it put on Needs you: the
/// question item's id and its questions. `wanted` picks one by id.
fn pending_question(
    river_pilot: &mut RiverPilot,
    thread: &str,
    wanted: Option<&str>,
) -> Result<(String, Vec<Value>)> {
    let sidebar = river_pilot.sidebar(json!({}))?;
    let blocking = sidebar["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["id"] == thread)
        .map(|entry| &entry["pendingQuestion"]);
    let declared = sidebar["needsHuman"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|need| need["threadId"] == thread && need["dismissed"] != true)
        .map(|need| &need["question"]);
    let mut found: Vec<(String, Vec<Value>)> = Vec::new();
    for question in blocking.chain(declared) {
        if let Some(id) = question["id"].as_str()
            && !found.iter().any(|(seen, _)| seen == id)
        {
            found.push((id.to_owned(), questions_of(question)));
        }
    }
    found.retain(|(id, _)| wanted.is_none_or(|wanted| wanted == id));
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => bail!(
            "Thread {thread} has no question waiting{}",
            wanted.map_or(String::new(), |id| format!(" with id {id}"))
        ),
        _ => bail!(
            "Thread {thread} has several questions waiting; pick one with --question: {}",
            found
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn target(command: TargetCommand, out: &Out) -> Result<u8> {
    let mut targets = Targets::load()?;
    match command {
        TargetCommand::List => return out.value(&json!(targets.targets)),
        TargetCommand::Add { name, ssh, socket } => {
            targets.targets.retain(|target| target.name != name);
            let ssh = match socket {
                Some(_) => None,
                None => Some(ssh.unwrap_or_else(|| name.clone())),
            };
            targets.targets.push(Target { name, ssh, socket });
        }
        TargetCommand::Remove { name } => {
            let before = targets.targets.len();
            targets.targets.retain(|target| target.name != name);
            ensure!(targets.targets.len() < before, "No target {name}");
        }
    }
    targets.save()?;
    out.value(&json!(targets.targets))
}

/// The skill as a memory file: plain markdown, without the frontmatter, so
/// its description opens it, which is what a memory search finds it by; and
/// where an agent on another machine runs `river-pilot`.
fn memory_skill() -> String {
    let (front, body) = SKILL
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .unwrap_or(("", SKILL));
    let description = front
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .unwrap_or_default();
    let (title, rest) = body.trim_start().split_once('\n').unwrap_or((body, ""));
    format!(
        "{title}\n\n{description}\n\nRun `river-pilot` on the user's computer, where setup installed it, through the tool that runs commands there; your own sandbox may have neither `river-pilot` nor SSH access to the user's River Pilot machine.\n{rest}"
    )
}

/// `exec`'s command: one argument as a shell command line, several as a
/// program and its arguments, each quoted.
fn command_line(command: &[String]) -> String {
    match command {
        [line] => line.clone(),
        words => words
            .iter()
            .map(|word| crate::ssh::quote(word))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn read_input() -> Result<Vec<u8>> {
    let max = river_pilot_core::host_exec::RUN_INPUT_MAX;
    let mut input = Vec::new();
    std::io::stdin()
        .take(max as u64 + 1)
        .read_to_end(&mut input)
        .context("reading stdin")?;
    ensure!(
        input.len() <= max,
        "stdin is over {} MiB; send a file instead",
        max >> 20
    );
    Ok(input)
}

/// What `exec` exits with once nothing reads its output: 128 + SIGPIPE,
/// as a shell reports a broken pipe.
const BROKEN_PIPE: u8 = 141;

/// Runs `request` and passes the command's outputs and status through.
fn exec(conn: &mut Conn, request: Value, timeout: u64) -> Result<u8> {
    use std::io::Write;
    exit_when_unread();
    let ran: river_pilot_core::host_exec::Ran =
        serde_json::from_value(conn.call(request)?).context("reading how the command ended")?;
    let written = (|| {
        let mut stdout = std::io::stdout();
        stdout.write_all(&ran.stdout)?;
        stdout.flush()?;
        std::io::stderr().write_all(&ran.stderr)
    })();
    match written {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => return Ok(BROKEN_PIPE),
        written => written.context("writing the command's output")?,
    }
    if ran.timed_out {
        // Only a note: a stderr no one reads leaves the status as it is.
        let _ = writeln!(
            std::io::stderr(),
            "river_pilot: the command was killed after {timeout}s"
        );
    }
    Ok(status(&ran))
}

/// Exits once nothing reads this process's output: the program it pipes
/// to ended, or the ssh session that ran it closed, which leaves no signal
/// behind without a terminal. Exiting closes the daemon connection, which
/// ends the command (`host_exec`); it would otherwise run until it ends or
/// times out, with no one to hear it.
/// An interrupt the CLI forwards still ends it by that interrupt
/// (`exit_unless_interrupted`): this thread cannot let go of the forwarding
/// the CLI holds.
fn exit_when_unread() {
    #[cfg(unix)]
    {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        std::thread::spawn(|| {
            // macOS reports a reader gone only to a poll that asks for POLLOUT,
            // which a healthy pipe answers at once; so each look waits for
            // nothing and the loop sleeps between them.
            let now = Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            loop {
                let stdout = std::io::stdout();
                let mut watched = [PollFd::new(&stdout, PollFlags::OUT)];
                if poll(&mut watched, Some(&now)).is_err() {
                    return;
                }
                if watched[0]
                    .revents()
                    .intersects(PollFlags::HUP | PollFlags::ERR)
                {
                    river_pilot_harness::environment::exit_unless_interrupted(BROKEN_PIPE.into());
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, GetLastError, INVALID_HANDLE_VALUE},
            Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType, WriteFile},
            System::Console::{GetStdHandle, STD_OUTPUT_HANDLE},
        };
        // SAFETY: querying standard output handle and its file type.
        let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if stdout.is_null()
            || stdout == INVALID_HANDLE_VALUE
            || unsafe { GetFileType(stdout) } != FILE_TYPE_PIPE
        {
            return;
        }
        let raw_stdout = stdout as usize;
        std::thread::spawn(move || {
            let handle = raw_stdout as windows_sys::Win32::Foundation::HANDLE;
            loop {
                let mut written: u32 = 0;
                // Zero-byte WriteFile on a pipe succeeds immediately while the
                // reader is alive and fails with ERROR_BROKEN_PIPE / ERROR_NO_DATA
                // once the reader closes without emitting any bytes.
                let ok = unsafe {
                    WriteFile(
                        handle,
                        std::ptr::null(),
                        0,
                        &raw mut written,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    let err = unsafe { GetLastError() };
                    if matches!(err, ERROR_BROKEN_PIPE | ERROR_NO_DATA) {
                        river_pilot_harness::environment::exit_unless_interrupted(
                            BROKEN_PIPE.into(),
                        );
                    }
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
    }
}

/// `exec`'s exit status for how the command ended, as a shell reports it.
fn status(ran: &river_pilot_core::host_exec::Ran) -> u8 {
    match (ran.timed_out, ran.exit, ran.signal) {
        (true, ..) => 124,
        (false, Some(code), _) => code as u8,
        (false, None, Some(signal)) => 128u8.saturating_add(signal as u8),
        (false, None, None) => 1,
    }
}

/// A script that installs `~/.local/bin/river-pilot` on another machine: a
/// wrapper that runs this CLI here over `ssh destination`, passing its
/// arguments, stdin, and exit code through.
fn setup(destination: &str) -> Result<String> {
    river_pilot_core::config::validate_ssh_destination(destination)?;
    let flavor = river_pilot_core::flavor::current().installer;
    let installed = crate::Dirs::from_env()?
        .root
        .join("daemon/current")
        .join(flavor.daemon_name);
    // A Mac has no installed daemon build; its app runs the CLI.
    let command = if installed.exists() {
        format!("{} cli", crate::ssh::quote(&installed.to_string_lossy()))
    } else {
        let app = std::env::current_exe().context("finding this binary")?;
        format!("{} daemon cli", crate::ssh::quote(&app.to_string_lossy()))
    };
    setup_script(destination, &command)
}

/// `setup`'s script, whose wrapper runs `command`, the CLI here as `sh`
/// words, with its own arguments after it.
fn setup_script(destination: &str, command: &str) -> Result<String> {
    // The command sits in the wrapper's double quotes.
    ensure!(
        !command.contains(['"', '$', '`', '\\']),
        "{command} cannot be quoted for the wrapper"
    );
    let ssh = crate::ssh::quote(destination);
    // Each argument joins the command in POSIX single quotes, for `sh`
    // there. The login shell there, which may be fish or csh, never reads
    // it: it gets the command's base64 in the one command every shell
    // reads alike (`river_pilot_core::ssh::remote`), built here as the wrapper
    // runs. The destination is printed, never run.
    let (before, after) = river_pilot_core::ssh::remote_frame();
    let flavor = river_pilot_core::flavor::current().installer;
    let cli_bin = flavor.executable_name;
    let daemon_bin = flavor.daemon_name;
    let product = flavor.product_name;
    Ok(format!(
        r#"set -e
mkdir -p "$HOME/.local/bin"
cat > "$HOME/.local/bin/{cli_bin}" <<'RIVER_PILOT'
#!/usr/bin/env bash
# {product}'s CLI on {destination}, over ssh: written by `{daemon_bin} cli setup`.
command="{command}"
for argument in "$@"; do
  quoted=${{argument//\'/\'\\\'\'}}
  command="$command '$quoted'"
done
before={before}
after={after}
script=$(printf '%s\n%s' {mark} "$command" | base64 | tr -d '\r\n')
[ -n "$script" ] || {{ echo 'river_pilot: base64 is missing on this machine' >&2; exit 127; }}
exec ssh -T -o BatchMode=yes -o ControlMaster=auto -o ControlPersist=10m -o "ControlPath=${{XDG_RUNTIME_DIR:-/tmp}}/river-pilot-ssh-%C" -- {ssh} "$before$script$after"
RIVER_PILOT
chmod 755 "$HOME/.local/bin/{cli_bin}"
"$HOME/.local/bin/{cli_bin}" hosts >/dev/null
printf '%s runs {product} on %s\n' "$HOME/.local/bin/{cli_bin}" {ssh}
"#,
        before = crate::ssh::quote(&before),
        after = crate::ssh::quote(after),
        mark = crate::ssh::quote(river_pilot_core::ssh::SCRIPT_MARK),
    ))
}

/// How a command prints.
struct Out {
    json: bool,
}

impl Out {
    /// A result whose text form is its JSON, indented.
    fn value(&self, value: &Value) -> Result<u8> {
        if self.json {
            println!("{value}");
        } else {
            println!("{}", serde_json::to_string_pretty(value)?);
        }
        Ok(0)
    }

    fn done(&self, text: &str) -> Result<u8> {
        if self.json {
            println!("{}", json!({"done": text}));
        } else {
            println!("{text}");
        }
        Ok(0)
    }
}

/// A JSON string's text, or the value as JSON; empty for null.
fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// What a transcript item says, a question batch as its questions.
fn item_text(item: &Value) -> String {
    let questions: Vec<String> = item["request"]["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|question| {
            let options = question["options"]
                .as_array()
                .map_or(String::new(), |options| {
                    options
                        .iter()
                        .map(|option| format!("\n  - {}", text(option)))
                        .collect()
                });
            format!(
                "{} (id {}){options}",
                text(&question["question"]),
                text(&question["id"])
            )
        })
        .collect();
    if questions.is_empty() {
        text(&item["text"])
    } else {
        questions.join("\n")
    }
}

/// A thread title from a message: its first line, at most 80 characters.
fn title_of(message: &str) -> String {
    let line = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("New thread");
    line.chars().take(80).collect()
}

/// An argument that is text, or `-` for stdin.
fn text_argument(argument: &str) -> Result<String> {
    if argument != "-" {
        return Ok(argument.to_owned());
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .context("reading stdin")?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

/// `key=text`, `key:=<json>`, `key=@file`, and `key=@-` (stdin) fields as
/// a JSON object, the way HTTPie takes them.
fn object(fields: &[String]) -> Result<Map<String, Value>> {
    let mut object = Map::new();
    for field in fields {
        let (key, value) = field
            .split_once('=')
            .with_context(|| format!("{field}: expected key=text, key:=json, or key=@file"))?;
        let (key, is_json) = match key.strip_suffix(':') {
            Some(key) => (key, true),
            None => (key, false),
        };
        let value = match value.strip_prefix('@') {
            Some("-") => text_argument("-")?,
            Some(path) => std::fs::read_to_string(path)
                .with_context(|| format!("reading {path}"))?
                .trim_end_matches(['\r', '\n'])
                .to_owned(),
            None => value.to_owned(),
        };
        let value = if is_json {
            serde_json::from_str(&value).with_context(|| format!("{key}: not JSON"))?
        } else {
            Value::String(value)
        };
        object.insert(key.to_owned(), value);
    }
    Ok(object)
}
