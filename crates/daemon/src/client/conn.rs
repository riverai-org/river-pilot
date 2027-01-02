//! How `river-pilot` reaches a River Pilot daemon: its control socket on this machine,
//! a socket forwarded from another (`ssh -N -L`), or `ssh <host>` bridging
//! stdio to the daemon there, as host links do. One connection carries
//! every call a command makes, one JSON line each way, as the user.

use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};

use anyhow::{Context, Result, bail};
use river_pilot_installer::ipc::LocalStream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::control::Refused;

/// What the remote shell runs: the daemon's own bridge to its socket, from
/// the installed build or, on a Mac, the app's `river-pilot` launcher.
pub(super) fn bridge_script() -> String {
    let flavor = river_pilot_core::flavor::current().installer;
    let slug = flavor.slug;
    let daemon = flavor.daemon_name;
    let cli = flavor.executable_name;
    let fallback = match flavor.fallback_remote_daemon {
        Some(fb) => format!(
            "\nfb=\"$HOME/.local/share/{fb_slug}/daemon/current/{fb_daemon}\"\nif [ -x \"$fb\" ]; then exec \"$fb\" link; fi",
            fb_slug = fb.slug,
            fb_daemon = fb.daemon_name,
        ),
        None => String::new(),
    };
    format!(
        r#"d="${{RIVER_PILOT_DATA_DIR:-${{XDG_DATA_HOME:-$HOME/.local/share}}/{slug}}}"
b="$d/daemon/current/{daemon}"
if [ -x "$b" ]; then exec "$b" link; fi
if [ -x "$HOME/.local/bin/{cli}" ]; then exec "$HOME/.local/bin/{cli}" daemon link; fi{fallback}
echo RIVER_PILOT_MISSING
"#
    )
}

/// A machine in `cli.toml`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub name: String,
    /// An ssh destination; options come from `~/.ssh/config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<String>,
    /// A daemon socket reachable here, such as one forwarded with `ssh -L`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Targets {
    #[serde(default)]
    pub targets: Vec<Target>,
}

impl Targets {
    pub fn file() -> PathBuf {
        river_pilot_core::config::directory().join("cli.toml")
    }

    pub fn load() -> Result<Self> {
        let path = Self::file();
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("reading {}", path.display()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::file();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, toml::to_string(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

/// The target is unreachable or its daemon cannot serve the call; `river-pilot`
/// exits 69 for it.
#[derive(Debug)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unavailable {}

/// The command's deadline passed before the daemon answered; `river-pilot` exits
/// 3 for it.
#[derive(Debug)]
pub struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("timed out waiting for River Pilot to answer")
    }
}

impl std::error::Error for TimedOut {}

/// An open connection. Threads write and read its lines, so a call stops
/// at a deadline however the daemon or the transport stalls.
struct Io {
    lines: mpsc::Receiver<std::io::Result<String>>,
    calls: mpsc::Sender<String>,
    /// Set before `shutdown_both()` so the reader thread exits after a
    /// one-shot Windows `CancelIoEx` instead of looping back into `ReadFile`.
    closed: Arc<AtomicBool>,
    /// The ssh to a host's daemon, in a group of its own that holds what a
    /// shared master it made carries its connection over (`Leftovers::Shared`).
    child: Option<river_pilot_harness::environment::Owned>,
    socket: Option<LocalStream>,
}

impl Io {
    fn new(
        mut reader: impl BufRead + Send + 'static,
        mut writer: impl Write + Send + 'static,
    ) -> Self {
        let closed = Arc::new(AtomicBool::new(false));
        let reader_closed = Arc::clone(&closed);
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                if reader_closed.load(Ordering::Acquire) {
                    break;
                }
                let mut buf = String::new();
                let res = reader.read_line(&mut buf);
                if reader_closed.load(Ordering::Acquire) {
                    break;
                }
                match res {
                    Ok(0) => break,
                    Ok(_) => {
                        if buf.ends_with('\n') {
                            buf.pop();
                            if buf.ends_with('\r') {
                                buf.pop();
                            }
                        }
                        if send.send(Ok(buf)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = send.send(Err(err));
                        break;
                    }
                }
            }
        });
        let (calls, receive) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for call in receive {
                if writeln!(writer, "{call}")
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            lines,
            calls,
            closed,
            child: None,
            socket: None,
        }
    }
}

impl Drop for Io {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(socket) = &self.socket {
            let _ = socket.shutdown_both();
        }
        // The ssh, given up on, is asked alone to stop, and reaped when it
        // exits, on a thread of its own: its group holds the proxy a shared
        // master it made carries its connection over. ssh, once connected,
        // passes the stop on to a proxy of its own (while it connects or
        // signs in, the proxy runs on until its connection ends). One that
        // lets the SIGTERM go by outlives this command.
        drop(self.child.take());
    }
}

/// The longest path ssh takes for the socket of a shared connection, less
/// the name it gets here: `river-pilot-ssh-`, the 40 characters of `%C`, and the
/// 17 ssh adds while it makes the socket. A socket's path holds 104 bytes
/// on a Mac, which is the least of the systems River Pilot runs on.
#[cfg(any(not(windows), test))]
pub(super) const CONTROL_FOLDER: usize = 104 - 1 - "/river-pilot-ssh-".len() - 40 - 17;

/// Where the socket of a shared ssh connection goes: a folder of the
/// user's own whose path is short enough. A Mac's temporary folder is
/// not, and ssh ends rather than go on without the socket.
fn control_folder() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // Win32-OpenSSH does not support ControlMaster/ControlPersist
        // multiplexing; never pass `-o ControlPath=...` on Windows even when
        // `%TEMP%` is short (for example `C:\Temp`).
        None
    }
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh"));
        [
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            Some(std::env::temp_dir()),
            home,
        ]
        .into_iter()
        .flatten()
        .find(|folder| short_enough(folder))
    }
}

#[cfg(any(not(windows), test))]
pub(super) fn short_enough(folder: &std::path::Path) -> bool {
    folder.as_os_str().len() <= CONTROL_FOLDER && folder.is_dir()
}

/// The ssh with `program` that bridges stdio to the daemon at
/// `destination`: RiverPilot's shared leading options (`river_pilot_core::ssh::options`),
/// so a `ConnectTimeout` the user's ssh configuration sets applies, then a
/// connection later commands share, where a folder is short enough to hold
/// its socket (`control_folder`). `BRIDGE` runs whatever the login shell
/// there (`river_pilot_core::ssh::remote`).
pub(crate) fn ssh_command(program: &std::ffi::OsStr, destination: &str) -> Command {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: ssh, the CLI's connection to a daemon on a host, in batch mode so it never prompts, in a group of its own the connection owns (`Owned`, `Leftovers::Shared`), whose leader alone it ever signals: the shared master ssh may detach (`ControlPersist`) carries its connection over a proxy in that group"
    )]
    let mut command = Command::new(program);
    command.args(river_pilot_core::ssh::options_blocking(
        program,
        &[],
        destination,
    ));
    // Later commands reuse the first one's connection.
    if let Some(folder) = control_folder() {
        command
            .args(["-o", "ControlMaster=auto", "-o", "ControlPersist=10m", "-o"])
            .arg(format!(
                "ControlPath={}",
                folder.join("river-pilot-ssh-%C").display()
            ));
    }
    command
        .arg("--")
        .arg(destination)
        .arg(river_pilot_core::ssh::remote(&bridge_script()));
    command
}

/// One daemon, connected on first use.
pub struct Conn {
    pub target: Target,
    /// Whether what ssh writes of its own is dropped, for a full screen.
    pub quiet: bool,
    /// When calls stop waiting for an answer (`TimedOut`).
    pub deadline: Option<Instant>,
    io: Option<Io>,
    next: u64,
    /// Whether the daemon answers several calls per connection, once asked.
    multi: Option<bool>,
    /// What the daemon's `pong` says it understands, once asked.
    capabilities: Vec<String>,
    own: Option<Value>,
}

impl Conn {
    pub fn new(target: Target) -> Self {
        Self {
            target,
            quiet: false,
            deadline: None,
            io: None,
            next: 0,
            multi: None,
            capabilities: Vec::new(),
            own: None,
        }
    }

    fn open(&self) -> Result<Io> {
        if let Some(destination) = &self.target.ssh {
            let program = std::env::var_os("RIVER_PILOT_SSH").unwrap_or("ssh".into());
            let mut command = ssh_command(&program, destination);
            command.stdin(Stdio::piped()).stdout(Stdio::piped());
            // A full screen has no place for what ssh says on its own.
            if self.quiet {
                command.stderr(Stdio::null());
            }
            let mut child = river_pilot_harness::environment::Owned::spawn(
                &mut command,
                river_pilot_harness::environment::Leftovers::Shared,
            )
            .context("running ssh")?;
            let reader = BufReader::new(child.take_stdout().context("ssh stdout")?);
            let writer = child.take_stdin().context("ssh stdin")?;
            let mut io = Io::new(reader, writer);
            io.child = Some(child);
            return Ok(io);
        }
        let socket = match &self.target.socket {
            Some(socket) => socket.clone(),
            None => crate::Dirs::from_env()?.socket,
        };
        let connected = match self.deadline {
            None => crate::dirs::connect_unix(&socket),
            // A wedged daemon's full backlog holds `connect`, so it runs aside.
            Some(deadline) => {
                let (send, receive) = mpsc::channel();
                let path = socket.clone();
                std::thread::spawn(move || send.send(crate::dirs::connect_unix(&path)));
                receive
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|_| TimedOut)?
            }
        };
        let stream = connected.map_err(|error| {
            Unavailable(format!(
                "no River Pilot daemon answers on {} ({error})",
                socket.display()
            ))
        })?;
        let mut io = Io::new(BufReader::new(stream.try_clone()?), stream.try_clone()?);
        io.socket = Some(stream);
        Ok(io)
    }

    /// Makes one session call; what the daemon refuses is `Refused`,
    /// whatever the reason.
    fn asked(&mut self, request: Value) -> Result<Value> {
        self.greet()?;
        // An older daemon answers one call per connection, then closes it.
        if self.multi == Some(false) {
            self.io = None;
        }
        self.exchange(request)
    }

    /// Makes one session call and returns its `ok`; a refusal is
    /// `Refused`, an unreachable daemon `Unavailable`. A call is never sent
    /// twice: a connection lost before the answer is an error, since the
    /// daemon may have run it.
    pub fn call(&mut self, request: Value) -> Result<Value> {
        self.asked(request)
            .map_err(|error| match error.downcast_ref::<Refused>() {
                Some(refused) if refused.unknown_call() => Unavailable(format!(
                    "{} runs a River Pilot that does not know this call; update it ({})",
                    self.target.name, refused.0
                ))
                .into(),
                _ => error,
            })
    }

    /// Asks the daemon what it understands, once.
    fn greet(&mut self) -> Result<()> {
        if self.multi.is_none() {
            self.capabilities = match self.exchange(json!({"request": "ping"})) {
                Ok(pong) => pong["capabilities"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|capability| capability.as_str().map(str::to_owned))
                    .collect(),
                // A daemon from before `ping` refuses it, and answers one
                // call per connection.
                Err(error) if error.chain().any(|cause| cause.is::<Refused>()) => Vec::new(),
                Err(error) => return Err(error),
            };
            self.multi = Some(self.can_already(river_pilot_core::session::MULTI_CALL));
        }
        Ok(())
    }

    fn can_already(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|listed| listed == capability)
    }

    /// Whether the daemon's `pong` lists `capability`.
    pub fn can(&mut self, capability: &str) -> Result<bool> {
        self.greet()?;
        Ok(self.can_already(capability))
    }

    /// A backend call that a daemon from before it does not know: `None`
    /// from that daemon, which answered. A daemon that did not answer is
    /// an error as for any call, so the caller can ask again later.
    pub fn backend_if_known(&mut self, method: &str, params: Value) -> Result<Option<Value>> {
        match self.asked(json!({"request": "backend", "method": method, "params": params})) {
            Ok(answer) => Ok(Some(answer)),
            Err(error)
                if error
                    .downcast_ref::<Refused>()
                    .is_some_and(Refused::unknown_call) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn exchange(&mut self, request: Value) -> Result<Value> {
        let io = match &mut self.io {
            Some(io) => io,
            None => self.io.insert(self.open()?),
        };
        self.next += 1;
        let mut call = request;
        call["id"] = json!(self.next);
        let closed = || "it closed the connection".to_owned();
        let line = match io.calls.send(call.to_string()) {
            Err(_) => Err(closed()),
            Ok(()) => match self.deadline {
                Some(deadline) => {
                    match io
                        .lines
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            self.io = None;
                            return Err(TimedOut.into());
                        }
                        received => received.map_err(|_| closed()),
                    }
                }
                None => io.lines.recv().map_err(|_| closed()),
            }
            .and_then(|line| line.map_err(|error| error.to_string())),
        };
        match line {
            Ok(line) => self.answer(&line),
            Err(why) => {
                self.io = None;
                Err(Unavailable(format!(
                    "lost {} before it answered ({why}); the call may or may not have run",
                    self.target.name
                ))
                .into())
            }
        }
    }

    fn answer(&mut self, line: &str) -> Result<Value> {
        if line.trim() == "RIVER_PILOT_MISSING" {
            self.io = None;
            bail!(Unavailable(format!(
                "River Pilot is not installed on {}",
                self.target.name
            )));
        }
        let answer: Value = serde_json::from_str(line)
            .with_context(|| format!("{} answered {line:?}", self.target.name))?;
        if let Some(error) = answer.get("error").filter(|value| !value.is_null()) {
            if let Some(message) = error.as_str() {
                bail!(Refused(message.to_owned()));
            }
            bail!("{} answered {line:?}", self.target.name);
        }
        answer
            .get("ok")
            .cloned()
            .with_context(|| format!("{} answered {line:?}", self.target.name))
    }

    pub fn backend(&mut self, method: &str, params: Value) -> Result<Value> {
        self.call(json!({"request": "backend", "method": method, "params": params}))
    }

    pub fn act(&mut self, action: Value) -> Result<Value> {
        let req = json!({"request": "act", "action": action});
        let raw_budget_mutation = matches!(
            (
                req["action"].get("action").and_then(Value::as_str),
                req["action"].get("budgetLimit"),
                req["action"].get("budget"),
            ),
            (Some("create_warp"), Some(v), _) | (Some("update_warp"), _, Some(v))
                if !v.is_null()
        );
        let needs_budget_cap = raw_budget_mutation
            || serde_json::from_value::<river_pilot_core::session::Request>(req.clone())
                .ok()
                .and_then(|r| r.requires())
                == Some(river_pilot_core::link::WARP_TOKEN_BUDGETS);
        if needs_budget_cap && !self.can(river_pilot_core::link::WARP_TOKEN_BUDGETS)? {
            bail!(Refused(format!(
                "Update River Pilot on {} to use token budgets.",
                self.target.name
            )));
        }
        self.call(req)
    }

    pub fn workflow(&mut self, thread: &str, operation: &str, input: Value) -> Result<Value> {
        self.call(json!({"request": "workflow", "threadId": thread, "operation": operation, "input": input}))
    }

    /// This daemon's own host and the hosts linked to it, as they are
    /// now: read again, for the calls after it too.
    pub fn hosts_now(&mut self) -> Result<Value> {
        self.own = None;
        self.hosts()
    }

    /// This daemon's own host and the hosts linked to it.
    pub fn hosts(&mut self) -> Result<Value> {
        if let Some(hosts) = &self.own {
            return Ok(hosts.clone());
        }
        let hosts = self.backend("hosts", json!({}))?;
        self.own = Some(hosts.clone());
        Ok(hosts)
    }
}

#[cfg(test)]
mod answer_tests {
    use super::*;

    fn dummy_conn() -> Conn {
        Conn::new(Target {
            name: "test-host".to_owned(),
            ssh: None,
            socket: None,
        })
    }

    #[test]
    fn answer_requires_ok_or_string_error_and_rejects_malformed_envelopes() {
        let mut conn = dummy_conn();
        assert_eq!(conn.answer(r#"{"ok":{"a":1}}"#).unwrap(), json!({"a": 1}));
        assert_eq!(conn.answer(r#"{"ok":null}"#).unwrap(), Value::Null);

        let refused = conn.answer(r#"{"error":"denied"}"#).unwrap_err();
        assert!(refused.is::<Refused>());
        assert_eq!(refused.to_string(), "denied");

        let missing = conn.answer("RIVER_PILOT_MISSING\n").unwrap_err();
        assert!(missing.is::<Unavailable>());

        for malformed in [
            "{}",
            r#"{"unexpected":1}"#,
            r#"{"error":123}"#,
            r#"{"error":{"msg":"bad"}}"#,
            "[]",
            "null",
            "not json",
        ] {
            let err = conn
                .answer(malformed)
                .expect_err(&format!("malformed response must fail: {malformed}"));
            assert!(
                !err.is::<Refused>(),
                "malformed {malformed} should not be misclassified as Refused"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn act_refuses_warp_budget_mutation_on_older_daemon_without_capability() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("old-daemon.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut seen = Vec::new();
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                let req: Value = serde_json::from_str(&line).unwrap();
                seen.push(req["request"].as_str().unwrap_or("").to_owned());
                if req["request"] == "ping" {
                    // Older daemon: supports `calls`, does NOT list `warp_token_budgets`.
                    writeln!(writer, r#"{{"ok":{{"capabilities":["calls"]}}}}"#).unwrap();
                } else {
                    writeln!(writer, r#"{{"ok":null}}"#).unwrap();
                }
                line.clear();
            }
            seen
        });

        let mut conn = Conn::new(Target {
            name: "old-box".to_owned(),
            ssh: None,
            socket: Some(sock),
        });

        let create_err = conn
            .act(json!({"action": "create_warp", "name": "Capped", "budgetLimit": 5000}))
            .unwrap_err();
        assert!(create_err.is::<Refused>());
        assert_eq!(
            create_err.to_string(),
            "Update River Pilot on old-box to use token budgets."
        );

        let update_err = conn
            .act(json!({
                "action": "update_warp",
                "warp": "w1",
                "budget": {"op": "set", "limitTokens": 5000, "resetUsed": false}
            }))
            .unwrap_err();
        assert!(update_err.is::<Refused>());
        assert_eq!(
            update_err.to_string(),
            "Update River Pilot on old-box to use token budgets."
        );

        // Even malformed budget-bearing actions (e.g. CLI string `budgetLimit="5000"`)
        // are refused before reaching an older daemon that would ignore the unknown field.
        let malformed_err = conn
            .act(json!({"action": "create_warp", "name": "CappedStr", "budgetLimit": "5000"}))
            .unwrap_err();
        assert!(malformed_err.is::<Refused>());
        assert_eq!(
            malformed_err.to_string(),
            "Update River Pilot on old-box to use token budgets."
        );

        // Plain warp mutations without budget fields still work against the older daemon.
        conn.act(json!({"action": "create_warp", "name": "Plain"}))
            .unwrap();
        drop(conn);

        let seen = server.join().unwrap();
        assert_eq!(
            seen,
            vec!["ping", "act"],
            "budgeted mutations must never be sent to an older daemon"
        );
    }
}
