//! What the keep-awake reload tests share. Their daemon runs as a child
//! process (this test binary again, as its ignored `daemon` test), so a
//! daemon that aborts ends that child, not the test, which reads how it
//! ended. A stand-in for `caffeinate` first on its `PATH` records each
//! sleep assertion the daemon takes, then runs the real one, which ends
//! with the daemon (`-w`). The test talks to the daemon as an app does.
//!
//! A settings reload runs on the config watcher's own thread, which has no
//! Tokio runtime: on macOS the FSEvents callback, where a panic cannot
//! unwind and aborts the process. Inside the linger after an agent's turn
//! it tells the sleep assertion no agent works, which schedules its
//! release. Only a Mac's daemon holds one (`keep_awake::set`): on Linux
//! these tests are controls, which pass whether or not the release can be
//! scheduled from that thread.
//!
//! A binary that uses it declares the ignored test that runs its daemon:
//!
//! ```ignore
//! #[tokio::test(flavor = "multi_thread")]
//! #[ignore = "the daemon of the test beside it, in a process of its own"]
//! async fn daemon() -> anyhow::Result<()> {
//!     keep_awake::serve().await
//! }
//! ```

#![allow(dead_code, reason = "each test binary uses only some of it")]

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use river_pilot_core::{
    delegation::PeerKind,
    link::{
        Role,
        wire::{ClientId, ControlMsg, DataMsg, Hello, Line, Outcome, PROTOCOL, encode},
    },
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::{Dirs, control};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    time::timeout,
};

/// How long a step may take before the test fails.
pub const WAIT: Duration = Duration::from_secs(20);

/// Names the home of the daemon a test runs, for its `daemon` test.
const HOME: &str = "RIVER_PILOT_TEST_KEEP_AWAKE_HOME";

/// A test machine of its own, its daemon not started yet.
pub struct Machine {
    pub home: tempfile::TempDir,
    pub dirs: Dirs,
}

impl Machine {
    /// This test process as a machine of its own under a new home, with a
    /// daemon's directories there, keep-awake on (the default), and the
    /// `caffeinate` stand-in first on its `PATH`.
    ///
    /// # Safety
    ///
    /// As `std::env::set_var`: call it first in the only test of its
    /// binary (besides `daemon`, which runs in a process of its own),
    /// before anything reads the environment.
    pub unsafe fn new() -> Result<Self> {
        // Under the temporary folder as the system resolves it
        // (/private/tmp on macOS, where /tmp is a link): the config watcher
        // must hear of the settings folder's changes.
        let home = tempfile::Builder::new().tempdir_in(fs_err::canonicalize("/tmp")?)?;
        let root = home.path();
        for directory in ["config", "run", "workspace"] {
            fs_err::create_dir_all(root.join(directory))?;
        }
        let bin = root.join("keep-awake");
        fs_err::create_dir_all(&bin)?;
        river_pilot_harness::fixture::executable(
            &bin.join("caffeinate"),
            format!(
                "#!/bin/sh\necho \"$$ $*\" >> '{}'\nexec /usr/bin/caffeinate \"$@\"\n",
                assertions(root).display()
            ),
        )?;
        // SAFETY: the caller's; the daemon must not touch the user's
        // directories, nor reach the user manager over the session bus.
        unsafe {
            crate::common::seal(root);
            let path = std::env::var("PATH").unwrap_or_default();
            std::env::set_var("PATH", format!("{}:{path}", bin.display()));
            std::env::set_var("HOME", root);
            std::env::set_var("RIVER_PILOT_CONFIG_DIR", root.join("config"));
            std::env::set_var("RIVER_PILOT_DATA_DIR", root.join("data"));
            std::env::set_var("XDG_STATE_HOME", root.join("state"));
            std::env::set_var("XDG_RUNTIME_DIR", root.join("run"));
            std::env::set_var(HOME, root);
        }
        let dirs = Dirs::from_env()?;
        crate::common::assert_isolated(&dirs, root);
        fs_err::create_dir_all(&dirs.root)?;
        fs_err::write(&dirs.config, "")?;
        Ok(Self { home, dirs })
    }

    /// The sleep assertions the daemon took: each stand-in's pid and
    /// arguments.
    pub fn assertions(&self) -> Vec<String> {
        fs_err::read_to_string(assertions(self.home.path()))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Rewrites `config.toml` as a person editing it does.
    pub fn edit(&self, text: &str) -> Result<()> {
        fs_err::write(&self.dirs.config, text)?;
        Ok(())
    }
}

fn assertions(home: &Path) -> PathBuf {
    home.join("caffeinate-calls")
}

/// The `daemon` test: the daemon of the test that started this process,
/// on its machine, until that test ends it.
pub async fn serve() -> Result<()> {
    let home = std::env::var_os(HOME).context("run only by the test beside it, as its daemon")?;
    let dirs = Dirs::from_env()?;
    crate::common::assert_isolated(&dirs, Path::new(&home));
    // Its warnings and errors go with what it prints, which a failing test
    // shows (`Daemon::report`).
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_env_filter("warn,river_pilot_core::config=debug")
            .with_ansi(false)
            .with_writer(std::io::stderr)
            .finish(),
    )?;
    crate::common::run(&dirs).await
}

/// The daemon, in a process of its own: killed and reaped when dropped.
pub struct Daemon {
    child: Child,
    log: PathBuf,
}

impl Daemon {
    pub fn start(machine: &Machine) -> Result<Self> {
        let log = machine.home.path().join("daemon.log");
        let out = std::fs::File::create(&log)?;
        let child = Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "daemon",
                "--nocapture",
                "--test-threads=1",
            ])
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .spawn()?;
        Ok(Self { child, log })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Whether the daemon's process still runs.
    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// How the daemon ended, or that it still runs, with what it printed:
    /// for a step that lost it. A process that aborts is gone once its
    /// connections close, give or take its exit.
    pub fn report(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break None,
            }
        };
        let printed = fs_err::read_to_string(&self.log).unwrap_or_default();
        match status {
            Some(status) => format!("the daemon ended ({status}); it printed:\n{printed}"),
            None => format!("the daemon still runs; it printed:\n{printed}"),
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One connection of a link, as an app opens it: control carries calls
/// and their replies, data carries the daemon's events.
pub struct Session {
    role: Role,
    lines: tokio::io::Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    /// Post-hello bytes read on this connection, including each line's
    /// newline.
    read_bytes: usize,
}

async fn read_line(lines: &mut tokio::io::Lines<BufReader<OwnedReadHalf>>) -> Result<String> {
    timeout(WAIT, lines.next_line())
        .await
        .context("waiting for a line")??
        .context("the daemon closed the connection")
}

impl Session {
    async fn open(dirs: &Dirs, client: &ClientId, role: Role, daemon: &mut Daemon) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + WAIT;
        let stream = loop {
            match UnixStream::connect(&dirs.socket).await {
                Ok(stream) => break stream,
                Err(_) if tokio::time::Instant::now() < deadline && daemon.running() => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => {
                    return Err(error)
                        .context(format!("the daemon never answered: {}", daemon.report()));
                }
            }
        };
        let (reader, mut writer) = stream.into_split();
        let hello = Hello {
            role,
            client: client.clone(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: String::new(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let line = match role {
            Role::Control => serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?,
            Role::Data => serde_json::to_string(&Line::<DataMsg>::Hello(hello))?,
        };
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut lines = BufReader::new(reader).lines();
        // The daemon writes `Hello` before opening its data byte window, so
        // the handshake line is never credited back.
        let raw_answer = read_line(&mut lines).await?;
        let answer: Value =
            serde_json::from_str(&raw_answer).with_context(|| format!("decoding {raw_answer}"))?;
        ensure!(
            answer.get("hello").is_some(),
            "the daemon's first line was not its hello: {answer}"
        );
        Ok(Self {
            role,
            lines,
            writer,
            read_bytes: 0,
        })
    }

    pub fn bytes_read(&self) -> usize {
        self.read_bytes
    }

    async fn next(&mut self) -> Result<Value> {
        let line = read_line(&mut self.lines).await?;
        let bytes = line.len() + 1;
        self.read_bytes += bytes;
        if self.role == Role::Data {
            let credit = encode(&Line::Msg(DataMsg::Credit {
                bytes: u32::try_from(bytes).unwrap_or(u32::MAX),
            }));
            self.writer
                .write_all(format!("{credit}\n").as_bytes())
                .await?;
        }
        serde_json::from_str(&line).with_context(|| format!("decoding {line}"))
    }

    /// Sends `request` as call `id`, and waits for its answer.
    async fn call(&mut self, id: u64, request: Value) -> Result<Value> {
        let call = json!({"msg": {"call": {"id": id, "request": request}}});
        self.writer
            .write_all(format!("{call}\n").as_bytes())
            .await?;
        loop {
            let line = self.next().await?;
            if line["msg"]["reply"]["id"] == id {
                let outcome: Outcome =
                    serde_json::from_value(line["msg"]["reply"]["outcome"].clone())?;
                return match outcome {
                    Outcome::Ok(raw) => Ok(serde_json::from_str(raw.get())?),
                    Outcome::Refused(error) => bail!("call {id} failed: {error}"),
                };
            }
        }
    }

    /// The payload of the next event named `name` that `wanted` takes.
    async fn event(&mut self, name: &str, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let line = self.next().await?;
            let event = &line["msg"]["event"];
            if event["name"] == name && wanted(&event["payload"]) {
                return Ok(event["payload"].clone());
            }
        }
    }

    /// The next keep-awake frame: what the daemon tells its windows each
    /// time it holds or releases its sleep assertion (`keep_awake::refresh`,
    /// once the assertion's `set` has returned), as `(busy, enabled)`.
    async fn keep_awake(&mut self) -> Result<(bool, bool)> {
        loop {
            let line = self.next().await?;
            let frame = &line["msg"]["platform"];
            if frame["platform"] == "keep_awake" {
                return Ok((frame["busy"] == true, frame["enabled"] == true));
            }
        }
    }
}

/// The daemon linked to as an app links to it.
pub struct Link {
    pub control: Session,
    pub data: Session,
    next_call: u64,
}

impl Link {
    pub async fn open(machine: &Machine, daemon: &mut Daemon) -> Result<Self> {
        let client = ClientId::fresh();
        let control = Session::open(&machine.dirs, &client, Role::Control, daemon).await?;
        let data = Session::open(&machine.dirs, &client, Role::Data, daemon).await?;
        Ok(Self {
            control,
            data,
            next_call: 1,
        })
    }

    async fn call(&mut self, request: Value) -> Result<Value> {
        self.next_call += 1;
        self.control.call(self.next_call, request).await
    }

    /// Waits for the settings to be applied with `defaultEffort` set to
    /// `effort` (`river-pilot-config`), and for that apply to have told the
    /// daemon's sleep assertion that no agent works. The apply sends its
    /// keep-awake frame once the assertion's `set` has returned: a reload
    /// that panics there sends none.
    pub async fn applied_idle(&mut self, effort: &str) -> Result<()> {
        self.applied_idle_matching(|config| config["defaultEffort"] == effort)
            .await
    }

    /// Waits for a `river-pilot-config` event matching `wanted`, and for the
    /// idle keep-awake frame emitted after that apply.
    pub async fn applied_idle_matching(&mut self, wanted: impl Fn(&Value) -> bool) -> Result<()> {
        self.data.event("river-pilot-config", wanted).await?;
        let (busy, enabled) = self.data.keep_awake().await?;
        ensure!(
            !busy && enabled,
            "the apply told the sleep assertion busy {busy}, enabled {enabled}"
        );
        Ok(())
    }
}

/// The machine after an agent's turn on its daemon: a thread a script's
/// message woke, its turn over, so no agent works and the daemon's sleep
/// assertion lingers. On macOS it holds exactly one (`held`); on Linux the
/// daemon holds none.
pub async fn after_a_turn(machine: &Machine, daemon: &mut Daemon) -> Result<Link> {
    let mut link = Link::open(machine, daemon).await?;
    let thread = uuid::Uuid::new_v4().to_string();
    let workspace = machine.home.path().join("workspace");
    let created = link
        .call(json!({
            "request": "workflow",
            "threadId": thread,
            "operation": "create",
            "input": {"title": "Keep awake", "cwd": workspace.display().to_string()},
        }))
        .await?;
    ensure!(created["id"] == thread, "create answered {created}");
    let sent = control::send(
        &machine.dirs,
        &thread,
        Some("keep-awake"),
        PeerKind::Message,
        "a message that starts a turn",
    )?;
    ensure!(sent["event"].is_string(), "the script's message: {sent}");
    link.data
        .event("river-pilot-event", |event| {
            event["kind"] == "status" && event["threadId"] == thread && event["status"] == "running"
        })
        .await?;
    // The daemon holds its assertion while the turn runs, then says no agent
    // works: the assertion lingers.
    while link.data.keep_awake().await? != (true, true) {}
    loop {
        let (busy, enabled) = link.data.keep_awake().await?;
        ensure!(enabled, "keep-awake turned off during the turn");
        if !busy {
            break;
        }
    }
    if cfg!(target_os = "macos") {
        // The stand-in records the assertion as it starts, a moment after
        // the daemon started it.
        let deadline = Instant::now() + WAIT;
        while machine.assertions().is_empty() {
            ensure!(
                Instant::now() < deadline,
                "the daemon never took a sleep assertion for the turn: {}",
                daemon.report()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        held(machine, daemon)?;
    } else {
        ensure!(
            machine.assertions().is_empty(),
            "a Linux daemon holds no sleep assertion: {:?}",
            machine.assertions()
        );
    }
    Ok(link)
}

/// The daemon holds one sleep assertion, the one it took for the turn,
/// for its own process, and that assertion still runs.
pub fn held(machine: &Machine, daemon: &Daemon) -> Result<()> {
    let taken = machine.assertions();
    let [assertion] = taken.as_slice() else {
        bail!(
            "the daemon took {} sleep assertions: {taken:?}",
            taken.len()
        );
    };
    let (pid, args) = assertion.split_once(' ').context("the stand-in's record")?;
    ensure!(
        args == format!("-i -w {}", daemon.pid()),
        "the assertion is not the daemon's: {assertion}"
    );
    let pid = rustix::process::Pid::from_raw(pid.parse()?).context("the assertion's pid")?;
    ensure!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the assertion {assertion} has ended"
    );
    Ok(())
}
