#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use river_pilot_installer::ipc::LocalStream;
use serde_json::{Value, json};
#[cfg(unix)]
use tracing::debug;
use tracing::info;

use crate::Dirs;

pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// A first start on a large store has taken over 20 s to answer; the
/// restart loop keeps it up either way.
const START_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// The restart loop's name (`$0`), which `still_the_loop` knows it by.
#[cfg(unix)]
const LOOP_NAME: &str = "river-pilot-daemon-loop";

// Its first step closes its stdout, which `spawn_loop` reads to its end
// (`started`). exit 0 is a stop; any other status restarts with a growing
// delay.
#[cfg(unix)]
const LOOP: &str = r#"exec >/dev/null
log=$1; shift; delay=2
while :; do
  "$@" >> "$log" 2>&1
  code=$?
  [ "$code" -eq 0 ] && exit 0
  echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) river-pilot-daemon exited with status $code; restarting in ${delay}s" >> "$log"
  sleep "$delay"
  [ "$delay" -lt 60 ] && delay=$((delay * 2))
done
"#;

/// Sends one command line over the control socket and returns the JSON
/// line the daemon answers with. Fails when no daemon answers, and with a
/// `Refused` error when it answers `{"error": …}` (a command an older daemon
/// does not know, say), which is never an answer to read as one.
pub fn call(socket: &Path, command: &str) -> Result<Value> {
    let stream = crate::dirs::connect_unix(socket)
        .with_context(|| format!("connecting to {}", socket.display()))?;
    refused(exchange(stream, command, command, CALL_TIMEOUT)?)
}

/// `call` for an async caller that must not wait on the daemon past `wait`,
/// the connection included: a socket whose backlog is full holds a blocking
/// connect.
pub async fn call_within(socket: &Path, command: &str, wait: Duration) -> Result<Value> {
    use tokio::io::AsyncWriteExt;
    let exchange = async {
        let mut stream = crate::dirs::connect_unix_async(socket)
            .await
            .with_context(|| format!("connecting to {}", socket.display()))?;
        stream.write_all(format!("{command}\n").as_bytes()).await?;
        stream.flush().await?;
        let mut reader = tokio::io::BufReader::new(stream);
        let answer = crate::run::read_bounded_line(&mut reader, crate::run::MAX_CONTROL_LINE_BYTES)
            .await
            .with_context(|| format!("reading the answer to {command}"))?
            .unwrap_or_default();
        if answer.trim().is_empty() {
            bail!("the daemon closed the control socket without answering {command}");
        }
        let answer: Value = serde_json::from_str(&answer)
            .with_context(|| format!("decoding the answer to {command}"))?;
        refused(answer)
    };
    tokio::time::timeout(wait, exchange)
        .await
        .map_err(|_| anyhow::anyhow!("no answer to {command} within {wait:?}"))?
}

/// `answer`, or the `Refused` error it is.
fn refused(answer: Value) -> Result<Value> {
    match answer["error"].as_str() {
        Some(error) => Err(Refused(error.to_owned()).into()),
        None => Ok(answer),
    }
}

/// What `river-pilot-daemon dirs` and the app's `river-pilot daemon dirs` print: the
/// control socket and data directory `dirs` names, as this program resolves
/// them in its environment, and this machine's name. A window that links
/// through `link` follows its daemon's deletion of local history at that
/// socket and directory, never the default ones.
pub fn dirs_report(dirs: &Dirs) -> Value {
    json!({
        "socket": dirs.socket,
        "root": dirs.root,
        "host": river_pilot_core::remote_control::host_name(),
    })
}

/// Whether a daemon answered `result`, refusing or not: one that is up.
pub fn answered(result: &Result<Value>) -> bool {
    match result {
        Ok(_) => true,
        Err(error) => error.downcast_ref::<Refused>().is_some(),
    }
}

/// Calls `read` again whenever a signal interrupts it, each time with what is
/// left of `wait`, so signals never make the wait longer.
fn read_through_signals(
    wait: Option<Duration>,
    mut read: impl FnMut(Option<Duration>) -> std::io::Result<usize>,
) -> std::io::Result<usize> {
    let started = Instant::now();
    let mut left = wait;
    loop {
        match read(left) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                left = wait.map(|wait| wait.saturating_sub(started.elapsed()));
                if left == Some(Duration::ZERO) {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
            }
            done => return done,
        }
    }
}

/// The daemon's answer on `stream`, each read of it waiting up to `wait`.
/// Linux never resumes a socket read that has a timeout after a signal, even
/// one handled with `SA_RESTART`.
struct AnswerReader<'a> {
    stream: &'a LocalStream,
    wait: Duration,
}

impl Read for AnswerReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        read_through_signals(Some(self.wait), |left| {
            // macOS refuses a new timeout once the daemon has hung up; the
            // read then returns at once, whatever its timeout.
            let _ = self.stream.set_read_timeout(left);
            self.stream.read(buf)
        })
    }
}

fn read_bounded_line_sync<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    what: &str,
) -> Result<String> {
    let mut buf = Vec::new();
    loop {
        let chunk = reader
            .fill_buf()
            .with_context(|| format!("reading the answer to {what}"))?;
        if chunk.is_empty() {
            break;
        }
        if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                bail!("answer to {what} exceeds {max_bytes} bytes");
            }
            buf.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            break;
        }
        let avail = chunk.len();
        if buf.len() + avail > max_bytes {
            bail!("answer to {what} exceeds {max_bytes} bytes");
        }
        buf.extend_from_slice(chunk);
        reader.consume(avail);
    }
    if buf.ends_with(b"\n") {
        buf.pop();
        if buf.ends_with(b"\r") {
            buf.pop();
        }
    }
    String::from_utf8(buf).with_context(|| format!("decoding UTF-8 answer to {what}"))
}

/// Writes `line` to `stream` and decodes the one JSON line answering it
/// within `wait`; `what` names the line in errors.
fn exchange(mut stream: LocalStream, line: &str, what: &str, wait: Duration) -> Result<Value> {
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(wait))?;
    stream.write_all(format!("{line}\n").as_bytes())?;
    stream.flush()?;
    let mut reader = BufReader::new(AnswerReader {
        stream: &stream,
        wait,
    });
    let answer = read_bounded_line_sync(&mut reader, crate::run::MAX_CONTROL_LINE_BYTES, what)?;
    if answer.trim().is_empty() {
        bail!("the daemon closed the control socket without answering {what}");
    }
    serde_json::from_str(&answer).with_context(|| format!("decoding the answer to {what}"))
}

/// The running daemon refused a call: its error, as it wrote it.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

impl Refused {
    /// Whether the daemon refused because it does not know the call at
    /// all: a daemon from before JSON calls on the control socket, before
    /// the request, or before the backend method.
    pub fn unknown_call(&self) -> bool {
        [
            "unknown control command",
            "malformed session call",
            "Unknown backend operation",
        ]
        .iter()
        .any(|prefix| self.0.starts_with(prefix))
    }
}

/// Makes one session call (`{"request": …}`) on the running daemon, which
/// runs it as this machine's user, and returns what it answered with; a
/// refusal is a `Refused` error. Waits up to `wait` for the answer; `what`
/// names the call in errors.
pub fn session_call(dirs: &Dirs, mut call: Value, what: &str, wait: Duration) -> Result<Value> {
    let stream = crate::dirs::connect_unix(&dirs.socket).map_err(|error| {
        anyhow::anyhow!(
            "river-pilot-daemon is not running on this host: nothing answers on {} ({error}). Start it with `river-pilot daemon start`, or `systemctl --user start river-pilot-daemon` where it runs as a service, and try again.",
            dirs.socket.display()
        )
    })?;
    call["id"] = json!(1);
    let answer = exchange(stream, &call.to_string(), what, wait)?;
    if let Some(error) = answer["error"].as_str() {
        return Err(Refused(error.to_owned()).into());
    }
    answer
        .get("ok")
        .cloned()
        .with_context(|| format!("the daemon answered {what} with {answer}"))
}

/// Posts `text` into `thread` on the running daemon as a peer event from
/// the script `label` (`river-pilot daemon send`), and returns what the daemon
/// answered: the thread, the event id, and the sender.
pub fn send(
    dirs: &Dirs,
    thread: &str,
    label: Option<&str>,
    kind: river_pilot_core::delegation::PeerKind,
    text: &str,
) -> Result<Value> {
    let call = json!({
        "request": "script_event",
        "threadId": thread,
        "label": label,
        "kind": kind,
        "text": text,
    });
    session_call(dirs, call, "the event", CALL_TIMEOUT).map_err(|error| {
        match error.downcast_ref::<Refused>() {
            Some(refused) if refused.unknown_call() => anyhow::anyhow!(
                "the running river-pilot-daemon is older than this command and cannot take events from scripts; restart it on the installed build (`river-pilot daemon stop` then `river-pilot daemon start`, or `systemctl --user restart river-pilot-daemon`) and send again ({refused})"
            ),
            _ => error,
        }
    })
}

/// The daemon reads every file of the old trees and of its copy of them,
/// tree by tree, before it moves each.
const RETIRE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// `river-pilot daemon retire-mac-store`: has the running daemon set aside the
/// trees of the store the Mac app kept before the daemon that its copy
/// holds byte for byte, and returns what it did. The daemon does it because
/// it holds that directory's lock; a refusal is a `Refused` error naming
/// the reason.
pub fn retire_mac_store(dirs: &Dirs) -> Result<Value> {
    let command = crate::run::RETIRE_MAC_STORE;
    let stream = crate::dirs::connect_unix(&dirs.socket).map_err(|error| {
        anyhow::anyhow!(
            "river-pilot-daemon is not running on this Mac: nothing answers on {} ({error}). Only the running daemon changes the old store's folder",
            dirs.socket.display()
        )
    })?;
    let answer = exchange(stream, command, command, RETIRE_TIMEOUT)?;
    match answer["error"]
        .as_str()
        .map(|error| Refused(error.to_owned()))
    {
        Some(refused) if refused.unknown_call() => bail!(
            "the running river-pilot-daemon is older than this command; update River Pilot, which restarts it on the installed build"
        ),
        Some(refused) => Err(refused.into()),
        None => Ok(answer),
    }
}

/// Returns a single-line `RIVER_PILOT_MIGRATING <json>` wire status when
/// `<state_dir>/migration-progress.json` OR the canonical bridge location
/// `$HOME/.local/state/<slug>/migration-progress.json` records persistent
/// `"needs_recovery"` so remote `link`/`attach` calls still surface recovery
/// instructions if the target daemon socket is unavailable (including under
/// custom `XDG_STATE_HOME` / `RIVER_PILOT_HOME` overrides or older probes).
fn read_needs_recovery_progress_line_with_home(
    state_dir: &Path,
    home_dir: Option<&Path>,
    slug: &str,
) -> Option<String> {
    let mut candidates = vec![state_dir.join("migration-progress.json")];
    if let Some(home) = home_dir {
        let canonical = home
            .join(".local/state")
            .join(slug)
            .join("migration-progress.json");
        if canonical != candidates[0] {
            candidates.push(canonical);
        }
    }
    for path in candidates {
        let Ok(raw) = fs_err::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        if val.get("phase").and_then(|p| p.as_str()) != Some("needs_recovery") {
            continue;
        }
        if let Ok(compact) = serde_json::to_string(&val) {
            return Some(format!("RIVER_PILOT_MIGRATING {compact}"));
        }
    }
    None
}

fn read_needs_recovery_progress_line(state_dir: &Path) -> Option<String> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let slug = river_pilot_core::config::folder(river_pilot_core::config::dev_build());
    read_needs_recovery_progress_line_with_home(state_dir, home.as_deref(), slug)
}

/// Bridges stdin and stdout to the running daemon's socket until either
/// side closes, after writing `prefix` as the first line when given.
/// `ssh <host> river-pilot-daemon link` is how a River Pilot on another machine opens
/// each connection of its link; `attach` is the single-stream session an
/// older River Pilot opens.
pub async fn attach(dirs: &Dirs, prefix: Option<&str>) -> Result<()> {
    use tokio::io::{AsyncWriteExt, copy};
    let stream = match crate::dirs::connect_unix_async(&dirs.socket).await {
        Ok(stream) => stream,
        Err(err) => {
            if let Some(line) = read_needs_recovery_progress_line(&dirs.state) {
                println!("{line}");
                return Ok(());
            }
            return Err(err).with_context(|| {
                format!(
                    "connecting to {}; is river-pilot-daemon running?",
                    dirs.socket.display()
                )
            });
        }
    };
    let (mut from_daemon, mut to_daemon) = stream.into_split();
    if let Some(prefix) = prefix {
        to_daemon
            .write_all(format!("{prefix}\n").as_bytes())
            .await?;
    }
    let (lines, mut incoming) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    std::thread::Builder::new()
        .name("river-pilot-daemon-attach-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                match read_through_signals(None, |_| stdin.read(&mut buffer)) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if lines.blocking_send(buffer[..read].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .context("starting the stdin reader")?;
    let inbound = async {
        while let Some(bytes) = incoming.recv().await {
            to_daemon.write_all(&bytes).await?;
        }
        to_daemon.shutdown().await
    };
    let mut stdout = tokio::io::stdout();
    let outbound = async {
        copy(&mut from_daemon, &mut stdout).await?;
        stdout.flush().await
    };
    tokio::select! {
        result = inbound => result.context("copying the client's calls to the daemon")?,
        result = outbound => result.context("copying the daemon's frames to the client")?,
    }
    Ok(())
}

/// Snapshots the stopped daemon's store to `out`.
pub fn snapshot(
    dirs: &Dirs,
    out: &Path,
    version: &str,
    move_id: &str,
) -> Result<river_pilot_core::snapshot::Written> {
    let mut last = String::new();
    let home = river_pilot_core::instance::home_dir();
    let home = home
        .to_str()
        .filter(|value| !value.is_empty())
        .context("HOME (or USERPROFILE) is not set")?;
    river_pilot_core::snapshot::write_from_root(
        &dirs.root,
        &dirs.config,
        version,
        home,
        move_id,
        out,
        &mut |phase| {
            if phase != last {
                eprintln!("snapshot: {phase}");
                last = phase.to_owned();
            }
        },
    )
}

/// Drains the running daemon (`crate::run::DRAIN`): prints its answer, then
/// keeps the connection, and so the drain, until this process's stdin
/// closes or the daemon closes the connection, as it does when it exits.
pub fn hold_drain(dirs: &Dirs) -> Result<()> {
    let mut stream = crate::dirs::connect_unix(&dirs.socket)
        .with_context(|| format!("connecting to {}", dirs.socket.display()))?;
    stream.set_read_timeout(Some(CALL_TIMEOUT))?;
    stream.write_all(format!("{}\n", crate::run::DRAIN).as_bytes())?;
    stream.flush()?;
    let mut reader = BufReader::new(AnswerReader {
        stream: &stream,
        wait: CALL_TIMEOUT,
    });
    let answer =
        read_bounded_line_sync(&mut reader, crate::run::MAX_HANDSHAKE_LINE_BYTES, "drain")?;
    let answer: Value =
        serde_json::from_str(answer.trim()).context("decoding the drain's answer")?;
    // A daemon that refuses says why on stdout too, so heal can tell one too
    // old to drain from a drain that failed.
    println!("{answer}");
    std::io::Write::flush(&mut std::io::stdout())?;
    anyhow::ensure!(
        answer["draining"] == true,
        "river-pilot-daemon drain: {answer}"
    );
    stream.set_read_timeout(None)?;
    std::thread::spawn(|| {
        // Stdin closing, as when the installer ends the drain or dies,
        // ends the drain.
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        std::process::exit(0);
    });
    // The daemon closing the connection, as when it exits for the restart,
    // ends it too.
    let _ = std::io::copy(&mut stream, &mut std::io::sink());
    Ok(())
}

/// The running daemon's status, or `{"running": false}`. A daemon that
/// answers with an error is running, its status unknown.
pub fn status(dirs: &Dirs) -> Value {
    match call(&dirs.socket, "status") {
        Ok(mut status) => {
            status["running"] = json!(true);
            status
        }
        Err(error) => match error.downcast_ref::<Refused>() {
            Some(refused) => json!({"running": true, "error": refused.0}),
            None => json!({"running": false, "detail": format!("{error:#}")}),
        },
    }
}

/// Starts the daemon under its restart loop unless one already answers on
/// the control socket, then returns its status.
/// `run` is the command line that runs the daemon in the foreground:
/// `river-pilot-daemon run`, or `river-pilot daemon run` from the desktop binary.
pub fn start(dirs: &Dirs, run: &[&str]) -> Result<Value> {
    let exe = std::env::current_exe().context("locating river-pilot-daemon")?;
    {
        let _lock = lock(dirs)?;
        if answered(&call(&dirs.socket, "status")) {
            let status = status(dirs);
            info!(pid = ?status["pid"], "river-pilot-daemon is already running");
            return Ok(status);
        }
        spawn_loop(dirs, &exe, run)?;
    }
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if answered(&call(&dirs.socket, "status")) {
            return Ok(status(dirs));
        }
        if Instant::now() > deadline {
            bail!(
                "river-pilot-daemon did not answer on {} within {START_TIMEOUT:?}; see {}",
                dirs.socket.display(),
                dirs.log().display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Holds `daemon.lock` in the state directory, so one `start` or `stop`
/// runs at a time.
fn lock(dirs: &Dirs) -> Result<fs_err::File> {
    fs_err::create_dir_all(&dirs.state)?;
    let file = fs_err::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dirs.state.join("daemon.lock"))?;
    file.file()
        .lock()
        .with_context(|| format!("locking {}", file.path().display()))?;
    Ok(file)
}

/// Replaces any restart loop the pidfile names, one backing off after a
/// crash included, with a new loop running `exe`, so exactly one loop
/// supervises the daemon. Call with `lock` held.
#[cfg(unix)]
fn spawn_loop(dirs: &Dirs, exe: &Path, run: &[&str]) -> Result<()> {
    end_loop(dirs)?;
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: sh, the daemon's restart loop, outlives `river-pilot-daemon start`"
    )]
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(LOOP)
        .arg(LOOP_NAME)
        .arg(dirs.log())
        .arg(exe)
        .args(run)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let child = spawn_started(&mut command)?;
    fs_err::write(dirs.pidfile(), child.id().to_string())?;
    info!(pid = child.id(), exe = %exe.display(), log = %dirs.log().display(), "started river-pilot-daemon");
    Ok(())
}

/// Starts the loop `command` runs and waits for it to run its script,
/// which closes its stdout as its first step, or to end: its stdout's end,
/// read here, says one or the other. A
/// stop takes the pidfile only once `start` has let `daemon.lock` go, so it
/// then finds the loop's arguments, which `still_the_loop` reads, showing:
/// they show only once the shell runs its script, its exec done. The end of
/// the close-on-exec pipe `spawn` itself waits on comes before that, while
/// the new program's arguments are still being set up. No limit: a shell
/// runs its first line, or ends.
#[cfg(unix)]
fn spawn_started(command: &mut Command) -> Result<std::process::Child> {
    let mut started = command
        .stdout(Stdio::piped())
        .spawn()
        .context("starting the river-pilot-daemon restart loop")?;
    if let Some(mut stdout) = started.stdout.take() {
        std::io::copy(&mut stdout, &mut std::io::sink())
            .context("waiting for the river-pilot-daemon restart loop to start")?;
    }
    Ok(started)
}

/// Terminates the restart loop the pidfile names and removes the pidfile.
/// Returns the loop's process group, which the daemon is in, when the
/// pidfile named one that is still this daemon's (`still_the_loop`): a
/// pidfile left behind names a pid another process may have taken since,
/// whose group is never signalled.
#[cfg(unix)]
fn end_loop(dirs: &Dirs) -> Result<Option<rustix::process::Pid>> {
    let pid = match fs_err::read_to_string(dirs.pidfile()) {
        // Never 1 or below: kill(2) takes those for init, every process, or
        // this process's own group.
        Ok(pid) => pid.trim().parse::<i32>().ok().filter(|pid| *pid > 1),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if let Some(pid) = pid {
        // The daemon refuses a stop from its own tool commands; ending its
        // loop first would leave it running without one.
        match river_pilot_harness::stop_signal::descends_from(std::process::id() as i32, pid) {
            Some(false) => {}
            Some(true) => bail!(
                "this command runs under the river-pilot-daemon it would stop, as one of its tool commands, and the daemon takes no stop from those; stop it from a terminal or through its service"
            ),
            None => bail!(
                "could not tell whether this command runs under the river-pilot-daemon it would stop: an ancestor of it went away; try again"
            ),
        }
    }
    let group = pid
        .and_then(rustix::process::Pid::from_raw)
        .filter(|group| still_the_loop(dirs, *group));
    if let Some(group) = group {
        if signal_group(group)? {
            debug!(pid = ?pid, "terminated the river-pilot-daemon restart loop");
        }
    } else if let Some(pid) = pid {
        info!(
            pid,
            "the pidfile names no restart loop of this daemon's any more; removing it, signalling nothing"
        );
    }
    fs_err::remove_file(dirs.pidfile())?;
    Ok(group)
}

/// Sends SIGTERM to process group `group`, which the caller has just proved
/// still belongs to this daemon's restart loop or running daemon. Returns
/// `true` when the signal was delivered, or `false` when the group is gone.
#[cfg(unix)]
fn signal_group(group: rustix::process::Pid) -> Result<bool> {
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: the restart loop an earlier `river-pilot-daemon start` started, which outlives it; this process is not its parent, so it cannot hold its leader unreaped as river_pilot_process's handles do, and checks it is still that loop or its daemon first (`still_the_loop`, `daemon_in_group`)"
    )]
    let terminated = rustix::process::kill_process_group(group, rustix::process::Signal::TERM);
    match terminated {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::SRCH) => Ok(false),
        Err(error) => {
            Err(error).context(format!("terminating process group {}", group.as_raw_pid()))
        }
    }
}

/// Whether `status` from this daemon's control socket names a running daemon
/// in process group `group`. While any member of `group` runs, the kernel
/// never reuses `group` as another process's pid or group id.
#[cfg(unix)]
fn daemon_in_group(status: &Value, group: rustix::process::Pid) -> bool {
    status["pid"]
        .as_i64()
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 0)
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|daemon| rustix::process::getpgid(Some(daemon)).is_ok_and(|its| its == group))
}

/// Whether process group `group`, the pid a pidfile names, is still the
/// restart loop `spawn_loop` started for `dirs`, so signalling it reaches
/// that loop and its daemon and nothing else. Either of two proves it:
///
/// - The pid runs, leads its own group, and was started as this daemon's
///   loop for this log (`sh -c LOOP river-pilot-daemon-loop <its log> …`, or, from
///   a build before 2026-11-03, `… river-pilot-daemon-loop <exe> <its log> …`). A
///   pid the loop left may since be another process's, which this tells
///   apart.
/// - The daemon that answers on this daemon's socket is in the group, as it
///   is in its loop's. That holds with the loop gone, or a zombie no one has
///   reaped, while its daemon runs on: and no process takes a pid that is
///   still a group's id, so the group the daemon is in is the one the pid
///   named. A group that merely has that id, with its leader gone, proves
///   nothing: its last leader may have been another process that took the
///   pid since.
///
/// What this cannot see is the loop ending between this look and the
/// signal, as it does once its daemon stops by itself, and its pid taken
/// by a new group's leader in that moment, which needs the pids to wrap.
#[cfg(unix)]
fn still_the_loop(dirs: &Dirs, group: rustix::process::Pid) -> bool {
    let leads = rustix::process::getpgid(Some(group)).is_ok_and(|own| own == group);
    if leads
        && river_pilot_harness::stop_signal::arguments(group.as_raw_pid())
            .is_some_and(|arguments| started_as_loop(&arguments, &dirs.log()))
    {
        return true;
    }
    call(&dirs.socket, "status")
        .ok()
        .is_some_and(|status| daemon_in_group(&status, group))
}

/// Whether `arguments` are those of this daemon's loop for `log`, in the
/// places `spawn_loop` puts them: `sh -c LOOP river-pilot-daemon-loop <log> …`,
/// or, as a build before 2026-11-03 started it, `… river-pilot-daemon-loop <exe>
/// <log> …`. The log is matched as written, or as the same file.
#[cfg(unix)]
fn started_as_loop(arguments: &[std::ffi::OsString], log: &Path) -> bool {
    let names_log = |at: usize| {
        arguments.get(at).is_some_and(|argument| {
            let argument = Path::new(argument);
            argument == log || same_file(argument, log)
        })
    };
    arguments.get(1).is_some_and(|flag| flag == "-c")
        && arguments.get(3).is_some_and(|name| name == LOOP_NAME)
        && (names_log(4) || names_log(5))
}

/// Whether `a` and `b` name one file, which both must exist to be.
#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(unix)]
fn group_alive(group: rustix::process::Pid) -> bool {
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: the restart loop an earlier `river-pilot-daemon start` started, which outlives it; this process is not its parent, so it cannot hold its leader unreaped as river_pilot_process's handles do"
    )]
    let looked = rustix::process::test_kill_process_group(group);
    !matches!(looked, Err(rustix::io::Errno::SRCH))
}

/// Pure-Rust restart supervisor used on Windows (no `sh` dependency).
///
/// Runs `command[0]` with `command[1..]`, appending stdout and stderr to `log`.
/// Exits 0 cleanly when the daemon exits 0 or when `stop_event` is signaled
/// (also signaling `daemon_stop_event` and waiting up to 15s for the child to
/// flush gracefully before killing and reaping it so a booting daemon is never
/// orphaned); otherwise restarts with exponential backoff (2s up to 60s).
pub fn supervise(
    log: &Path,
    stop_event: Option<&str>,
    daemon_stop_event: Option<&str>,
    command: &[String],
) -> Result<()> {
    supervise_with_grace(
        log,
        stop_event,
        daemon_stop_event,
        command,
        Duration::from_secs(15),
    )
}

/// Like [`supervise`], with a configurable child graceful-exit wait window
/// before fallback kill + reap (used by tests to avoid waiting 15s).
pub fn supervise_with_grace(
    log: &Path,
    stop_event: Option<&str>,
    daemon_stop_event: Option<&str>,
    command: &[String],
    child_grace: Duration,
) -> Result<()> {
    #[cfg(not(windows))]
    let _ = child_grace;
    let Some((program, args)) = command.split_first() else {
        bail!("supervise requires a command");
    };
    if let Some(parent) = log.parent() {
        fs_err::create_dir_all(parent)?;
    }
    #[cfg(windows)]
    let stop_handle = match stop_event {
        Some(name) => Some(river_pilot_installer::ipc::StopEventHandle::create_named(
            name,
        )?),
        None => None,
    };
    #[cfg(not(windows))]
    let _ = (stop_event, daemon_stop_event);

    let mut delay = Duration::from_secs(2);
    loop {
        #[cfg(windows)]
        if let Some(handle) = &stop_handle
            && handle.wait_timeout(Duration::ZERO).unwrap_or(false)
        {
            return Ok(());
        }
        let log_file = fs_err::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .with_context(|| format!("opening {}", log.display()))?;
        let stderr_file = log_file.try_clone()?;
        #[expect(
            clippy::disallowed_methods,
            reason = "detached: pure-Rust daemon supervisor spawns the daemon child and waits on it"
        )]
        let mut child_cmd = Command::new(program);
        child_cmd
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file.into_file()))
            .stderr(Stdio::from(stderr_file.into_file()));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            use windows_sys::Win32::System::Threading::{
                CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
            };
            child_cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }
        let mut child = child_cmd
            .spawn()
            .with_context(|| format!("running {program}"))?;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            #[cfg(windows)]
            if let Some(handle) = &stop_handle {
                if handle
                    .wait_timeout(Duration::from_millis(100))
                    .unwrap_or(false)
                {
                    // Stop was requested for this supervisor: ask the daemon child
                    // to exit cleanly via its per-instance stop event and wait up
                    // to 5s; if it is still alive (for example stuck in slow store
                    // initialization before creating its stop event), terminate and
                    // reap it so replacing a supervisor never orphans a live child.
                    if let Some(name) = daemon_stop_event {
                        let _ = river_pilot_installer::ipc::signal_named_event(name);
                    }
                    let wait_deadline = Instant::now() + child_grace;
                    let mut exited = false;
                    while Instant::now() < wait_deadline {
                        if let Ok(Some(_)) = child.try_wait() {
                            exited = true;
                            break;
                        }
                        if let Some(name) = daemon_stop_event {
                            let _ = river_pilot_installer::ipc::signal_named_event(name);
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    if !exited {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return Ok(());
                }
                continue;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if status.success() {
            return Ok(());
        }
        #[cfg(windows)]
        if let Some(handle) = &stop_handle
            && handle.wait_timeout(Duration::ZERO).unwrap_or(false)
        {
            return Ok(());
        }
        if let Ok(mut file) = fs_err::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
        {
            let _ = writeln!(
                file,
                "{} river-pilot-daemon exited with status {status}; restarting in {}s",
                river_pilot_core::store::utc_now(),
                delay.as_secs()
            );
        }
        #[cfg(windows)]
        if let Some(handle) = &stop_handle {
            if handle.wait_timeout(delay).unwrap_or(false) {
                return Ok(());
            }
        } else {
            std::thread::sleep(delay);
        }
        #[cfg(not(windows))]
        std::thread::sleep(delay);
        if delay < Duration::from_secs(60) {
            delay = (delay * 2).min(Duration::from_secs(60));
        }
    }
}

/// Parses a Windows `daemon.pid` entry (`"<pid> <creation_time_100ns>"` or legacy `"<pid>"`).
#[cfg(any(windows, test))]
fn parse_windows_pidfile(text: &str) -> Option<(u32, Option<u64>)> {
    let mut parts = text.split_whitespace();
    let pid = parts.next()?.parse::<u32>().ok().filter(|pid| *pid > 0)?;
    let created = parts.next().and_then(|s| s.parse::<u64>().ok());
    Some((pid, created))
}

#[cfg(any(windows, test))]
fn strip_exe_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        // SAFETY of indexing: the last 4 bytes are ASCII `".exe"`, so
        // `name.len() - 4` is guaranteed to be a valid UTF-8 char boundary.
        &name[..name.len() - 4]
    } else {
        name
    }
}

/// Whether `exe` belongs to this app (same executable or inside its bundle /
/// update staging slots) and matches the daemon or app binary name.
#[cfg(windows)]
fn is_same_app_daemon_or_app_exe(exe: &Path) -> bool {
    if std::env::current_exe()
        .ok()
        .is_some_and(|cur| crate::owner::windows_same_path(exe, &cur))
    {
        return true;
    }
    let Some(name) = exe.file_name().and_then(std::ffi::OsStr::to_str) else {
        return false;
    };
    let stem = strip_exe_suffix(name);
    let flavor = river_pilot_core::flavor::current().installer;
    let name_matches = stem.eq_ignore_ascii_case(flavor.executable_name)
        || stem.eq_ignore_ascii_case(flavor.daemon_name);
    if !name_matches {
        return false;
    }
    std::env::current_exe()
        .ok()
        .is_some_and(|cur| crate::owner::same_app(exe, &cur))
}

/// A single pinned Win32 process handle opened once with
/// `PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | PROCESS_TERMINATE`
/// after verifying its executable identity and optional creation time, so PID
/// reuse cannot redirect a later wait or fallback `TerminateProcess` to an
/// unrelated process.
#[cfg(windows)]
struct PinnedWindowsProcess {
    handle: windows_sys::Win32::Foundation::HANDLE,
    can_terminate: bool,
}

#[cfg(windows)]
impl PinnedWindowsProcess {
    fn open_verified(
        pid: u32,
        expected_created: Option<u64>,
        allow_terminate: bool,
        check: impl FnOnce(&Path) -> bool,
    ) -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        };
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let desired = PROCESS_QUERY_LIMITED_INFORMATION
            | PROCESS_SYNCHRONIZE
            | if allow_terminate {
                PROCESS_TERMINATE
            } else {
                0
            };
        // SAFETY: opening a single process handle once to inspect, wait on, and
        // optionally terminate the same kernel process object.
        let handle = unsafe { OpenProcess(desired, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let guard = Self {
            handle,
            can_terminate: allow_terminate,
        };
        if let Some(expected) = expected_created {
            let actual = crate::owner::process_creation_time(guard.handle)?;
            if actual != expected {
                return None;
            }
        }
        let exe = crate::owner::executable_of_handle(guard.handle)?;
        if !check(&exe) {
            return None;
        }
        Some(guard)
    }

    fn set_can_terminate(&mut self, allow: bool) {
        self.can_terminate = allow;
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject,
        };
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: waiting on our pinned process handle with `SYNCHRONIZE`.
        unsafe { WaitForSingleObject(self.handle, ms) == WAIT_OBJECT_0 }
    }

    fn terminate(&self) -> bool {
        if !self.can_terminate {
            return false;
        }
        use windows_sys::Win32::System::Threading::TerminateProcess;
        // SAFETY: terminating the already-verified pinned process handle.
        unsafe { TerminateProcess(self.handle, 1) != 0 }
    }
}

#[cfg(windows)]
impl Drop for PinnedWindowsProcess {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        // SAFETY: closing the owned process handle once.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Walks the Windows parent-process chain via ToolHelp snapshot with
/// `GetProcessTimes` monotonic creation-time verification (guarding against
/// PID reuse) so a daemon tool command cannot `stop` its own host daemon.
#[cfg(windows)]
fn windows_descends_from(ancestor_pid: u32) -> bool {
    use std::collections::HashMap;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    let me = std::process::id();
    if ancestor_pid == 0 {
        return false;
    }
    if me == ancestor_pid {
        return true;
    }
    // SAFETY: taking a read-only process snapshot.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut parents: HashMap<u32, u32> = HashMap::new();
    // SAFETY: POD Win32 struct with `dwSize` initialized before calling `Process32FirstW`.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap, &raw mut entry) };
    while ok != 0 {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        ok = unsafe { Process32NextW(snap, &raw mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snap);
    }

    let created_of = |pid: u32| -> Option<u64> {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        let t = crate::owner::process_creation_time(h);
        unsafe {
            let _ = CloseHandle(h);
        }
        t
    };

    let mut cursor = me;
    let mut cursor_created = created_of(cursor);
    for _ in 0..64 {
        let Some(&parent) = parents.get(&cursor) else {
            break;
        };
        if parent == 0 || parent == cursor {
            break;
        }
        let parent_created = created_of(parent);
        if let (Some(pc), Some(cc)) = (parent_created, cursor_created)
            && pc > cc
        {
            // Parent PID was reused after `cursor` started; ancestry chain ended.
            break;
        }
        if parent == ancestor_pid {
            return true;
        }
        cursor = parent;
        cursor_created = parent_created;
    }
    false
}

/// Quotes one Windows argv element according to `CommandLineToArgvW` / MSVCRT rules.
#[cfg(any(windows, test))]
fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.bytes().any(|b| matches!(b, b' ' | b'\t' | b'"')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Spawns `exe` with `args` completely detached from the caller's inheritable
/// handles (`bInheritHandles = FALSE`).
///
/// Rust's `std::process::Command::spawn()` sets `bInheritHandles = TRUE`
/// whenever `Stdio::null()` is used, which leaks the parent's inheritable
/// stdout/stderr pipes (for example from `Command::output()` or a PowerShell
/// pipeline) into the detached supervisor and daemon so the caller hangs
/// forever waiting for EOF. Using `CreateProcessW` with `bInheritHandles = 0`
/// guarantees zero handle inheritance.
#[cfg(windows)]
fn spawn_detached_no_inherit(
    exe: &Path,
    args: &[std::ffi::OsString],
) -> std::io::Result<(u32, Option<u64>)> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION,
            STARTUPINFOW,
        },
    };

    let app_wide = river_pilot_installer::ipc::to_wide_null(exe.as_os_str());
    let mut cmdline = quote_windows_arg(&exe.to_string_lossy());
    for arg in args {
        cmdline.push(' ');
        cmdline.push_str(&quote_windows_arg(&arg.to_string_lossy()));
    }
    let mut cmdline_wide: Vec<u16> = std::ffi::OsStr::new(&cmdline)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: POD Win32 structs zero-initialized with `cb` set to struct size.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    // SAFETY: `app_wide` and `cmdline_wide` are NUL-terminated UTF-16 buffers,
    // `cmdline_wide` is mutable as required by `CreateProcessW`, and
    // `bInheritHandles = 0` prevents inheriting any parent pipe or lock handles.
    let ok = unsafe {
        CreateProcessW(
            app_wide.as_ptr(),
            cmdline_wide.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &raw const startup,
            &raw mut process_info,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let pid = process_info.dwProcessId;
    let created = crate::owner::process_creation_time(process_info.hProcess);
    // SAFETY: closing the newly created process and primary thread handles once.
    unsafe {
        let _ = CloseHandle(process_info.hThread);
        let _ = CloseHandle(process_info.hProcess);
    }
    Ok((pid, created))
}

#[cfg(windows)]
fn spawn_loop(dirs: &Dirs, exe: &Path, run: &[&str]) -> Result<()> {
    end_loop_windows(dirs)?;
    // Also ask any booting daemon child from a previous loop to stop before
    // starting the replacement supervisor so the old child never orphans.
    let _ = river_pilot_installer::ipc::signal_stop_event(&dirs.socket);
    fs_err::create_dir_all(&dirs.state)?;
    let stop_event = river_pilot_installer::ipc::supervisor_stop_event_name_for_path(&dirs.socket);
    let daemon_stop_event = river_pilot_installer::ipc::stop_event_name_for_path(&dirs.socket);
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if run.first() == Some(&"daemon") {
        args.push("daemon".into());
    }
    args.push("supervise".into());
    args.push("--log".into());
    args.push(dirs.log().into_os_string());
    args.push("--stop-event".into());
    args.push(stop_event.into());
    args.push("--daemon-stop-event".into());
    args.push(daemon_stop_event.into());
    args.push("--".into());
    args.push(exe.as_os_str().to_os_string());
    args.extend(run.iter().map(std::ffi::OsString::from));

    let (pid, created) = spawn_detached_no_inherit(exe, &args)
        .context("starting the river-pilot-daemon supervisor")?;
    let pid_record = match created {
        Some(ts) => format!("{pid} {ts}"),
        None => pid.to_string(),
    };
    fs_err::write(dirs.pidfile(), pid_record)?;
    info!(
        pid,
        exe = %exe.display(),
        log = %dirs.log().display(),
        "started river-pilot-daemon"
    );
    Ok(())
}

#[cfg(windows)]
fn end_loop_windows(dirs: &Dirs) -> Result<bool> {
    let parsed = match fs_err::read_to_string(dirs.pidfile()) {
        Ok(text) => parse_windows_pidfile(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };

    if let Some((pid, _)) = parsed
        && windows_descends_from(pid)
    {
        bail!(
            "refusing to stop river-pilot-daemon from a tool command it started (ancestor pid {pid})"
        );
    }

    // Pin the supervisor handle BEFORE signaling or removing `daemon.pid` so
    // PID reuse cannot hijack a fallback `TerminateProcess`. Only allow
    // fallback `TerminateProcess` when the pidfile recorded an exact creation
    // time that matches the pinned handle (preventing a reused PID from ever
    // terminating an unrelated desktop GUI window or other profile instance).
    let pinned = parsed.and_then(|(pid, expected_created)| {
        PinnedWindowsProcess::open_verified(
            pid,
            expected_created,
            expected_created.is_some(),
            is_same_app_daemon_or_app_exe,
        )
    });

    // Ask the supervisor to exit via its dedicated per-instance named event.
    let stop_event = river_pilot_installer::ipc::supervisor_stop_event_name_for_path(&dirs.socket);
    let event_signaled =
        river_pilot_installer::ipc::signal_named_event(&stop_event).unwrap_or(false);
    let _ = fs_err::remove_file(dirs.pidfile());

    if let Some(proc_handle) = pinned {
        if !proc_handle.wait_timeout(Duration::from_secs(18)) && proc_handle.terminate() {
            let _ = proc_handle.wait_timeout(Duration::from_secs(2));
        }
        return Ok(true);
    }
    Ok(event_signaled)
}

/// Ends the restart loop the pidfile names (SIGTERM on Unix, per-instance stop
/// event + supervisor teardown on Windows), and waits for the control endpoint
/// to stop answering so the store's lock is free when this returns.
pub fn stop(dirs: &Dirs) -> Result<Value> {
    let _lock = lock(dirs)?;
    let status_before = call(&dirs.socket, "status");
    let running = answered(&status_before);
    #[cfg(unix)]
    {
        let group = end_loop(dirs)?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        if running {
            let mut first = true;
            loop {
                let reply = call(&dirs.socket, "status");
                if !answered(&reply) {
                    break;
                }
                if Instant::now() > deadline {
                    bail!(
                        "river-pilot-daemon is still answering {STOP_TIMEOUT:?} after its loop was signalled; it is not run by {}, stop its service instead",
                        dirs.pidfile().display()
                    );
                }
                // On macOS, XNU keeps one sender slot per process, not per signal:
                // a child exiting between `end_loop`'s SIGTERM and its delivery
                // overwrites `si_pid` with `CLD_EXITED`, causing the daemon to
                // refuse that stop as unidentified (`stop_signal::reported`).
                // Re-signal `group` while this daemon still answers in it, after
                // giving the initial SIGTERM a poll interval to take effect.
                if !first
                    && let (Some(group), Ok(status)) = (group, &reply)
                    && daemon_in_group(status, group)
                    && signal_group(group)?
                {
                    debug!(
                        pid = group.as_raw_pid(),
                        "re-signalled the river-pilot-daemon process group"
                    );
                }
                first = false;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if let Some(group) = group {
            let mut first = true;
            while group_alive(group) {
                if Instant::now() > deadline {
                    bail!(
                        "river-pilot-daemon's process group {group:?} is still alive {STOP_TIMEOUT:?} after it was signalled"
                    );
                }
                // Also covers a stop issued while the daemon was starting up
                // (`running == false` above): once it answers in `group` (or if
                // its loop still runs), re-signal it if the initial SIGTERM was
                // lost.
                if !first && still_the_loop(dirs, group) && signal_group(group)? {
                    debug!(
                        pid = group.as_raw_pid(),
                        "re-signalled the river-pilot-daemon process group"
                    );
                }
                first = false;
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        if !running && group.is_none() {
            info!("river-pilot-daemon was not running");
        }
        Ok(json!({"running": false, "stopped": running || group.is_some()}))
    }
    #[cfg(windows)]
    {
        // Identify the daemon PID from either live `status` on this instance's
        // control pipe or a `store.lock` explicitly owned by `river-pilot-daemon `
        // (never `snapshotting its store` or `restoring a snapshot over its store`).
        let status_pid = status_before
            .as_ref()
            .ok()
            .and_then(|value| value["pid"].as_u64())
            .and_then(|pid| u32::try_from(pid).ok());
        let lock_path = dirs.root.join("store.lock");
        let lock_pid = if river_pilot_core::store::lock_held(&lock_path) == Some(true) {
            fs_err::read_to_string(&lock_path).ok().and_then(|text| {
                text.trim_start()
                    .starts_with("river-pilot-daemon ")
                    .then(|| crate::owner::lock_pid(&text))
                    .flatten()
            })
        } else {
            None
        };
        let daemon_pid = status_pid.or(lock_pid);
        if let Some(pid) = daemon_pid
            && windows_descends_from(pid)
        {
            bail!(
                "refusing to stop river-pilot-daemon from a tool command it started (ancestor pid {pid})"
            );
        }

        // Pin the daemon handle once BEFORE stopping the supervisor so PID
        // reuse during `end_loop_windows` cannot redirect waiting or fallback
        // termination. Enable fallback termination only after `end_loop_windows`
        // confirms a supervisor owned this instance (matching Unix's refusal to
        // kill a daemon outside this app's supervisor group).
        let mut pinned_daemon = daemon_pid.and_then(|pid| {
            PinnedWindowsProcess::open_verified(pid, None, true, is_same_app_daemon_or_app_exe)
        });
        if let Some(proc_handle) = pinned_daemon.as_mut() {
            proc_handle.set_can_terminate(false);
        }

        // Stop the supervisor first so it will not respawn the daemon after stop
        // (also checks supervisor ancestry before signaling).
        let supervisor_stopped = end_loop_windows(dirs)?;
        if let Some(proc_handle) = pinned_daemon.as_mut() {
            proc_handle.set_can_terminate(supervisor_stopped);
        }

        let signaled = river_pilot_installer::ipc::signal_stop_event(&dirs.socket).unwrap_or(false);
        let deadline = Instant::now() + STOP_TIMEOUT;
        if running || signaled || pinned_daemon.is_some() {
            while answered(&call(&dirs.socket, "status"))
                || (lock_pid.is_some()
                    && river_pilot_core::store::lock_held(&lock_path) == Some(true))
            {
                // Re-signal in case a booting daemon created its stop event just after our first signal.
                let _ = river_pilot_installer::ipc::signal_stop_event(&dirs.socket);
                if Instant::now() > deadline {
                    if let Some(proc_handle) = pinned_daemon.as_ref()
                        && proc_handle.terminate()
                    {
                        let _ = proc_handle.wait_timeout(Duration::from_secs(5));
                        break;
                    }
                    bail!(
                        "river-pilot-daemon is still answering {STOP_TIMEOUT:?} after stop was requested; it is not run by {}, stop its service instead",
                        dirs.pidfile().display()
                    );
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if let Some(proc_handle) = pinned_daemon {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let _ = proc_handle.wait_timeout(remaining.max(Duration::from_millis(500)));
            }
        }
        let stopped = running || signaled || supervisor_stopped || daemon_pid.is_some();
        if !stopped {
            info!("river-pilot-daemon was not running");
        }
        Ok(json!({"running": false, "stopped": stopped}))
    }
}

#[cfg(all(test, unix))]
mod tests {
    /// A daemon that answers every control line with `answer`.
    fn answering(socket: &Path, answer: Value) -> std::thread::JoinHandle<()> {
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                let _ = reader.read_line(&mut line);
                let _ = writeln!(&stream, "{answer}");
            }
        })
    }

    /// An older daemon that does not know a command answers with an error,
    /// which no caller reads as an answer: `call` refuses, saying it was
    /// unknown, and the daemon still counts as running.
    #[test]
    fn an_error_answer_is_a_refusal_not_an_answer() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let unknown = "unknown control command \"local-history\"; use status, a call, or link";
        let daemon = answering(&socket, json!({ "error": unknown }));
        let result = call(&socket, "local-history");
        daemon.join().unwrap();
        assert!(answered(&result), "a daemon answered");
        let error = result.unwrap_err();
        let refused = error.downcast_ref::<Refused>().expect("a refusal");
        assert!(refused.unknown_call(), "{refused}");

        let socket = dir.path().join("status.sock");
        let dirs = Dirs {
            root: dir.path().join("data"),
            config: dir.path().join("config.toml"),
            hosts: dir.path().join("hosts.toml"),
            state: dir.path().join("state"),
            socket: socket.clone(),
        };
        let daemon = answering(&socket, json!({ "error": "the store is locked" }));
        let status = status(&dirs);
        daemon.join().unwrap();
        assert_eq!(status["running"], true, "{status}");
        assert_eq!(status["error"], "the store is locked", "{status}");
    }

    /// A stop, or a start that replaces a loop, run under the restart loop it
    /// would end, as one of the daemon's tool commands is, is refused before
    /// it signals the loop or removes the pidfile: the daemon refuses a stop
    /// from its tool commands, and would run on with neither.
    #[test]
    fn a_stop_from_under_the_loop_leaves_the_loop_alone() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = Dirs {
            root: dir.path().join("data"),
            config: dir.path().join("config.toml"),
            hosts: dir.path().join("hosts.toml"),
            state: dir.path().join("state"),
            socket: dir.path().join("daemon.sock"),
        };
        fs_err::create_dir_all(&dirs.state).unwrap();
        // This process stands for the loop it runs under.
        fs_err::write(dirs.pidfile(), std::process::id().to_string()).unwrap();
        let error = end_loop(&dirs).unwrap_err();
        assert!(
            format!("{error:#}").contains("as one of its tool commands"),
            "{error:#}"
        );
        assert!(dirs.pidfile().exists(), "the pidfile was removed");
        let error = stop(&dirs).unwrap_err();
        assert!(
            format!("{error:#}").contains("as one of its tool commands"),
            "{error:#}"
        );
        assert!(dirs.pidfile().exists(), "the pidfile was removed");
    }

    /// A deletion's record that failed is an answer, its failure under its
    /// own key: only a top-level `error` is the daemon refusing.
    #[test]
    fn a_failed_record_is_an_answer() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let record = json!({
            "state": "failed",
            "id": "x",
            "serving": true,
            "failure": {"message": "disk full", "phase": "copied", "at": "2026-11-24T12:00:00Z"},
        });
        let daemon = answering(&socket, record.clone());
        let answer = call(&socket, crate::run::LOCAL_HISTORY).unwrap();
        daemon.join().unwrap();
        assert_eq!(answer, record);
    }

    /// Signals that keep interrupting the wait for an answer neither fail it
    /// nor make it longer.
    #[test]
    fn signals_neither_fail_nor_prolong_the_wait_for_an_answer() -> Result<()> {
        use nix::sys::{pthread, signal};
        use std::io::ErrorKind::{TimedOut, WouldBlock};
        use std::sync::atomic::{AtomicBool, Ordering};

        const SIGNALLED: Duration = Duration::from_secs(10);
        extern "C" fn interrupt(_: i32) {}
        // Without SA_RESTART. It stays: no other test uses this signal, and a
        // program one starts gets the default back.
        let action = signal::SigAction::new(
            signal::SigHandler::Handler(interrupt),
            signal::SaFlags::empty(),
            signal::SigSet::empty(),
        );
        // SAFETY: the handler does nothing.
        unsafe { signal::sigaction(signal::SIGUSR2, &action) }?;
        let reader = pthread::pthread_self();
        // An exchange on this thread, which alone gets a signal every 2 ms
        // once the request is in, until it returns. Unanswered, the signals
        // stop after `SIGNALLED`, so a wait they prolong ends too.
        let exchange_under_signals = |wait, answers: bool| {
            let (client, daemon) = std::os::unix::net::UnixStream::pair().unwrap();
            let (started, returned) = (Instant::now(), AtomicBool::new(false));
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let _ = BufReader::new(&daemon).read_line(&mut String::new());
                    for sent in 0.. {
                        if returned.load(Ordering::SeqCst)
                            || !answers && started.elapsed() > SIGNALLED
                        {
                            break;
                        }
                        if answers && sent == 50 {
                            let _ = writeln!(&daemon, "{}", json!({ "up": true }));
                        }
                        pthread::pthread_kill(reader, signal::SIGUSR2).unwrap();
                        std::thread::sleep(Duration::from_millis(2));
                    }
                });
                let answer = exchange(LocalStream::from_unix(client), "status", "status", wait);
                returned.store(true, Ordering::SeqCst);
                (answer, started.elapsed())
            })
        };
        let (answer, _) = exchange_under_signals(Duration::from_secs(60), true);
        assert_eq!(answer?, json!({ "up": true }));
        let wait = Duration::from_millis(300);
        let (answer, waited) = exchange_under_signals(wait, false);
        let error = answer.unwrap_err();
        let kind = error.downcast_ref().map(std::io::Error::kind);
        assert!(matches!(kind, Some(TimedOut | WouldBlock)), "{error:#}");
        assert!(wait / 2 < waited && waited < SIGNALLED, "{waited:?}");
        Ok(())
    }

    #[tokio::test]
    async fn an_async_call_refuses_an_error_answer_and_gives_up_in_time() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let daemon = answering(&socket, json!({ "error": "unknown control command \"x\"" }));
        let result = call_within(&socket, "x", Duration::from_secs(5)).await;
        daemon.join().unwrap();
        assert!(result.unwrap_err().downcast_ref::<Refused>().is_some());
        // A daemon that never answers.
        let quiet = dir.path().join("quiet.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&quiet).unwrap();
        let started = std::time::Instant::now();
        assert!(
            call_within(&quiet, "status", Duration::from_millis(200))
                .await
                .is_err()
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }
    use super::*;

    fn alive(pid: i32) -> bool {
        rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()).is_ok()
    }

    fn dirs(root: &Path) -> Dirs {
        Dirs {
            root: root.join("data"),
            config: root.join("config.toml"),
            hosts: root.join("hosts.toml"),
            state: root.join("state"),
            socket: root.join("daemon.sock"),
        }
    }

    #[test]
    fn a_script_event_with_no_daemon_says_how_to_start_one() -> Result<()> {
        let root = tempfile::tempdir()?;
        let error = send(
            &dirs(root.path()),
            "thread",
            None,
            river_pilot_core::delegation::PeerKind::Message,
            "hello",
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("river-pilot-daemon is not running")
                && error.contains("river-pilot daemon start"),
            "{error}"
        );
        Ok(())
    }

    /// Ends a test daemon from `answering` whether or not anything called
    /// it, so a test whose code under test never asks fails rather than
    /// waits for good: a connection of the test's own lets an unused one go.
    fn hang_up(socket: &Path, daemon: std::thread::JoinHandle<()>) {
        let _ = std::os::unix::net::UnixStream::connect(socket);
        daemon.join().unwrap();
        let _ = fs_err::remove_file(socket);
    }

    /// Kills a group the test started when it goes, so a failure leaves
    /// nothing of it running.
    struct Ends(rustix::process::Pid);

    impl Drop for Ends {
        fn drop(&mut self) {
            let _ = rustix::process::kill_process_group(self.0, rustix::process::Signal::KILL);
        }
    }

    /// A group leader `sh` named `name` for `log`, whose own `sleep` runs
    /// in its group: `then` is what the shell does after starting it.
    /// Started as `spawn_loop` starts its loop (`spawn_started`): it returns
    /// once the shell runs its script, so its arguments show and stay. A
    /// shell that is a program handing over to another, as macOS's
    /// `/bin/sh` is, shows its arguments before it is done starting.
    fn leader(name: &str, log: &Path, then: &str, member: &Path) -> Result<std::process::Child> {
        spawn_started(
            Command::new("sh")
                .args([
                    "-c",
                    &format!(
                        "exec >/dev/null; sleep 60 >/dev/null 2>&1 & echo $! > \"$2\"; {then}"
                    ),
                    name,
                ])
                .arg(log)
                .arg(member)
                .process_group(0)
                .stdin(Stdio::null())
                .stderr(Stdio::null()),
        )
    }

    fn member(path: &Path) -> Result<i32> {
        let started = Instant::now();
        loop {
            if let Ok(pid) = fs_err::read_to_string(path).map(|text| text.trim().parse::<i32>())
                && let Ok(pid) = pid
            {
                return Ok(pid);
            }
            anyhow::ensure!(
                started.elapsed() < Duration::from_secs(10),
                "the leader never named its member"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_start_during_restart_backoff_replaces_the_old_loop() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        fs_err::create_dir_all(&dirs.state)?;
        // A loop as `spawn_loop` starts one, backing off: its shell stays,
        // waiting on its sleep.
        let mut backing_off = leader(LOOP_NAME, &dirs.log(), "wait", &root.path().join("m"))?;
        let old = backing_off.id() as i32;
        let _ends = Ends(rustix::process::Pid::from_raw(old).unwrap());
        fs_err::write(dirs.pidfile(), old.to_string())?;

        spawn_loop(&dirs, Path::new("/usr/bin/false"), &["run"])?;
        let ended = backing_off.wait()?;
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&ended),
            Some(rustix::process::Signal::TERM.as_raw()),
            "the old restart loop was not ended by the second start: {ended:?}"
        );
        let new: i32 = fs_err::read_to_string(dirs.pidfile())?.trim().parse()?;
        let _new = Ends(rustix::process::Pid::from_raw(new).unwrap());
        assert_ne!(new, old);
        assert!(alive(new));

        assert!(end_loop(&dirs)?.is_some());
        assert!(!dirs.pidfile().exists());
        Ok(())
    }

    /// A pidfile whose pid is now another process's, one leading a group of
    /// its own, is removed and that group is never signalled: neither a
    /// process with no loop's name, nor this daemon's loop name for another
    /// log, another daemon's.
    #[test]
    fn a_pidfile_naming_another_process_signals_nothing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        fs_err::create_dir_all(&dirs.state)?;
        let other_log = root.path().join("other.log");
        for (name, log) in [("not-the-loop", dirs.log()), (LOOP_NAME, other_log.clone())] {
            let mut other = leader(name, &log, "wait", &root.path().join("m"))?;
            let pid = other.id() as i32;
            let _ends = Ends(rustix::process::Pid::from_raw(pid).unwrap());
            fs_err::write(dirs.pidfile(), pid.to_string())?;
            let ended = end_loop(&dirs);
            let lived = alive(pid) && other.try_wait()?.is_none();
            assert_eq!(ended?, None, "{name}");
            assert!(!dirs.pidfile().exists(), "{name}: the pidfile stayed");
            assert!(lived, "{name}: another process's group was signalled");
        }
        Ok(())
    }

    /// A loop that has gone while the daemon it ran runs on in its group
    /// still has its group signalled: the daemon answering on this
    /// daemon's socket is in it.
    #[test]
    fn a_gone_loops_group_is_signalled_while_its_daemon_is_in_it() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        fs_err::create_dir_all(&dirs.state)?;
        let path = root.path().join("member");
        let mut leader = leader(LOOP_NAME, &dirs.log(), "exit 0", &path)?;
        let pid = leader.id() as i32;
        let group = rustix::process::Pid::from_raw(pid).unwrap();
        let _ends = Ends(group);
        // Its shell exits, and is reaped here: only its sleep runs on, the
        // daemon it left, which answers on the socket.
        leader.wait()?;
        let daemon = member(&path)?;
        let answers = answering(&dirs.socket, json!({ "pid": daemon }));
        fs_err::write(dirs.pidfile(), pid.to_string())?;
        let ended = end_loop(&dirs);
        hang_up(&dirs.socket, answers);
        assert_eq!(ended?, Some(group));
        let started = Instant::now();
        while group_alive(group) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the gone loop's group, its daemon {daemon}, ran on"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// A group that merely has the pidfile's id, its leader gone, is never
    /// signalled: its last leader may have been another process that took
    /// the pid since, as a daemon that forks and leaves does. Not with no
    /// daemon answering, nor with one in another group.
    #[test]
    fn a_gone_pids_group_without_this_daemon_in_it_is_left_alone() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        fs_err::create_dir_all(&dirs.state)?;
        for answered in [false, true] {
            let path = root.path().join(format!("member-{answered}"));
            let mut leader = leader("some-daemon-that-forks", &dirs.log(), "exit 0", &path)?;
            let pid = leader.id() as i32;
            let group = rustix::process::Pid::from_raw(pid).unwrap();
            let _ends = Ends(group);
            leader.wait()?;
            let left = member(&path)?;
            // A daemon that answers, but runs in this test's own group.
            let answers =
                answered.then(|| answering(&dirs.socket, json!({ "pid": std::process::id() })));
            fs_err::write(dirs.pidfile(), pid.to_string())?;
            let ended = end_loop(&dirs);
            if let Some(answers) = answers {
                hang_up(&dirs.socket, answers);
            }
            assert_eq!(ended?, None, "answered: {answered}");
            assert!(
                !dirs.pidfile().exists(),
                "answered: {answered}: the pidfile stayed"
            );
            assert!(
                alive(left) && group_alive(group),
                "answered: {answered}: another process's group was signalled"
            );
        }
        Ok(())
    }

    /// A started loop is known as soon as `spawn_loop` returns, so a stop
    /// that takes the lock at once finds it: its arguments show by then.
    /// Many rounds, as the moment after an exec in which they do not is
    /// short.
    #[test]
    fn a_started_loop_is_known_at_once() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        fs_err::create_dir_all(&dirs.state)?;
        for round in 0..50 {
            spawn_loop(&dirs, Path::new("/usr/bin/false"), &["run"])?;
            let pid: i32 = fs_err::read_to_string(dirs.pidfile())?.trim().parse()?;
            let group = rustix::process::Pid::from_raw(pid).unwrap();
            let _ends = Ends(group);
            let known = still_the_loop(&dirs, group);
            assert_eq!(end_loop(&dirs)?, Some(group), "round {round}");
            assert!(known, "round {round}: the loop just started was not known");
        }
        Ok(())
    }

    /// `spawn_started`, which `spawn_loop` starts its loop with, returns only
    /// once the loop's shell has run its first line, which closes its
    /// stdout, never while the shell is held before it: the window it is
    /// given to return wrongly is only the test's. A wait that never ends
    /// fails the test rather than holding it up.
    #[test]
    fn a_loop_is_started_once_it_runs_its_script() -> Result<()> {
        assert!(LOOP.starts_with("exec >/dev/null\n"), "{LOOP}");
        let root = tempfile::tempdir()?;
        let (pid_file, gate) = (root.path().join("pid"), root.path().join("gate"));
        let mut held = Command::new("sh");
        held.args([
            "-c",
            // Held until the gate opens, or its folder goes with a test that
            // failed before it could end it.
            "echo $$ > \"$1\"; while [ ! -e \"$2\" ] && [ -e \"$1\" ]; do sleep 0.02 >/dev/null; done; exec >/dev/null; sleep 60 >/dev/null 2>&1",
            LOOP_NAME,
        ])
        .arg(&pid_file)
        .arg(&gate)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
        let (done, waited) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let started = spawn_started(&mut held);
            let _ = done.send(started.is_ok());
            started.ok()
        });
        let ends = Ends(rustix::process::Pid::from_raw(member(&pid_file)?).unwrap());
        let early = waited.recv_timeout(Duration::from_millis(500));
        fs_err::write(&gate, "")?;
        let late = early.or_else(|_| waited.recv_timeout(Duration::from_secs(10)));
        // Its group ended first, so a wait that never returns lets the join
        // go; the shell is reaped after.
        drop(ends);
        if let Ok(Some(mut started)) = waiter.join() {
            let _ = started.wait();
        }
        assert!(
            early.is_err(),
            "it returned before the shell ran its script: {early:?}"
        );
        assert_eq!(
            late,
            Ok(true),
            "it never returned once the shell ran its script"
        );
        Ok(())
    }

    /// A loop is known by its name and its log, next to it or, as a build
    /// before 2026-11-03 started it, after the executable; the log as
    /// written or as the same file under another path.
    #[test]
    fn a_loop_is_known_by_its_name_and_its_log() -> Result<()> {
        let root = tempfile::tempdir()?;
        let log = root.path().join("daemon.log");
        fs_err::write(&log, "")?;
        let link = root.path().join("link.log");
        std::os::unix::fs::symlink(&log, &link)?;
        let args = |list: &[&std::ffi::OsStr]| -> Vec<std::ffi::OsString> {
            list.iter().map(|argument| (*argument).to_owned()).collect()
        };
        let (sh, c, script, exe) = (
            "sh".as_ref(),
            "-c".as_ref(),
            "LOOP".as_ref(),
            "/bin/false".as_ref(),
        );
        let name: &std::ffi::OsStr = LOOP_NAME.as_ref();
        assert!(started_as_loop(
            &args(&[sh, c, script, name, log.as_os_str(), exe]),
            &log
        ));
        assert!(started_as_loop(
            &args(&[sh, c, script, name, exe, log.as_os_str()]),
            &log
        ));
        assert!(started_as_loop(
            &args(&[sh, c, script, name, link.as_os_str(), exe]),
            &log
        ));
        assert!(!started_as_loop(
            &args(&[sh, c, script, "other".as_ref(), log.as_os_str()]),
            &log
        ));
        // Its name and log elsewhere in another program's arguments.
        assert!(!started_as_loop(
            &args(&["grep".as_ref(), "-n".as_ref(), name, log.as_os_str()]),
            &log
        ));
        assert!(!started_as_loop(
            &args(&["grep".as_ref(), name, "-r".as_ref(), log.as_os_str()]),
            &log
        ));
        assert!(!started_as_loop(
            &args(&[
                sh,
                c,
                script,
                name,
                root.path().join("else.log").as_os_str()
            ]),
            &log
        ));
        Ok(())
    }

    /// Starts a stand-in restart loop (`LOOP_NAME`, `dirs.log()`) whose child
    /// daemon ignores its first SIGTERM (as macOS's daemon does when a child
    /// exit clobbers `si_pid` to `CLD_EXITED`) and exits cleanly on the second.
    /// Returns `(group, daemon_pid, outer_child, ends_guard)`.
    fn loop_with_first_term_refused(
        dirs: &Dirs,
        pid_file: &Path,
        signals_file: &Path,
        done_file: &Path,
    ) -> Result<(rustix::process::Pid, i32, std::process::Child, Ends)> {
        let inner_sh = if Path::new("/bin/dash").exists() {
            "/bin/dash"
        } else {
            "/bin/sh"
        };
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                &format!(
                    concat!(
                        "exec >/dev/null\n",
                        "{inner_sh} -c '",
                        "pid_file=$1; signals_file=$2; done_file=$3; count=0; ",
                        "trap \"\" TERM; sleep 60 </dev/null >/dev/null 2>&1 & bg=$!; ",
                        "on_term() {{ ",
                        "count=$((count + 1)); ",
                        "printf \"%s\\n\" \"$count\" >> \"$signals_file\"; ",
                        "if [ \"$count\" -ge 2 ]; then ",
                        ": > \"$done_file\"; ",
                        "kill -KILL \"$bg\" 2>/dev/null || true; ",
                        "wait \"$bg\" 2>/dev/null || true; ",
                        "exit 0; ",
                        "fi; ",
                        "}}; ",
                        "trap on_term TERM; ",
                        "printf \"%s\\n\" \"$$\" > \"$pid_file.tmp\" && mv \"$pid_file.tmp\" \"$pid_file\"; ",
                        "while :; do wait \"$bg\"; done",
                        "' fake-daemon \"$2\" \"$3\" \"$4\" </dev/null >/dev/null 2>&1 &\n",
                        "wait\n",
                    ),
                    inner_sh = inner_sh,
                ),
                LOOP_NAME,
            ])
            .arg(dirs.log())
            .arg(pid_file)
            .arg(signals_file)
            .arg(done_file)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut outer = spawn_started(&mut command)?;
        let group = rustix::process::Pid::from_raw(outer.id() as i32).unwrap();
        let ends = Ends(group);
        let daemon = match member(pid_file) {
            Ok(daemon) => daemon,
            Err(error) => {
                drop(ends);
                let _ = outer.wait();
                return Err(error);
            }
        };
        Ok((group, daemon, outer, ends))
    }

    /// Serves `{"pid": daemon}` on `socket` until `done_file` appears or
    /// `stop_server` is set.
    fn serve_status_until(
        socket: std::path::PathBuf,
        daemon: i32,
        done_file: std::path::PathBuf,
        stop_server: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<std::thread::JoinHandle<()>> {
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        Ok(std::thread::spawn(move || {
            loop {
                if done_file.exists() || stop_server.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        if done_file.exists()
                            || stop_server.load(std::sync::atomic::Ordering::Acquire)
                        {
                            break;
                        }
                        let _ = stream.set_nonblocking(false);
                        let mut line = String::new();
                        let mut reader = BufReader::new(&stream);
                        let _ = reader.read_line(&mut line);
                        let _ = writeln!(&stream, "{}", json!({ "pid": daemon }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        }))
    }

    /// When the initial SIGTERM is refused by the daemon (as on macOS when
    /// XNU overwrites `si_pid` with an exiting child's `CLD_EXITED`), `stop`
    /// re-signals the verified process group while the daemon keeps answering
    /// in it, rather than waiting out `STOP_TIMEOUT` and failing.
    #[test]
    fn stop_resignals_when_the_first_sigterm_is_refused() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        fs_err::create_dir_all(&dirs.state)?;
        let pid_file = root.path().join("daemon.pid");
        let signals_file = root.path().join("signals");
        let done_file = root.path().join("done");

        let (group, daemon, mut outer, ends) =
            loop_with_first_term_refused(&dirs, &pid_file, &signals_file, &done_file)?;
        // Reap the loop leader as init would in production so a zombie does
        // not keep `group_alive(group)` true after the daemon exits.
        let reaper = std::thread::spawn(move || outer.wait());

        let stop_server = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server = serve_status_until(
            dirs.socket.clone(),
            daemon,
            done_file.clone(),
            stop_server.clone(),
        )?;
        fs_err::write(dirs.pidfile(), group.as_raw_pid().to_string())?;

        let result = stop(&dirs);
        stop_server.store(true, std::sync::atomic::Ordering::Release);
        hang_up(&dirs.socket, server);
        if result.is_err() {
            drop(ends);
            let _ = reaper.join();
            result?;
            unreachable!();
        }
        let ended = reaper.join().unwrap()?;

        let stopped = result?;
        assert_eq!(stopped["running"], false, "{stopped}");
        assert_eq!(stopped["stopped"], true, "{stopped}");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&ended),
            Some(rustix::process::Signal::TERM.as_raw()),
            "loop leader should exit on SIGTERM: {ended:?}"
        );
        let count = fs_err::read_to_string(&signals_file)?.lines().count();
        assert!(
            count >= 2,
            "expected stop to re-signal after the first SIGTERM was refused, saw {count}"
        );
        assert!(!group_alive(group));
        drop(ends);
        Ok(())
    }

    /// Also covers a stop issued while the daemon is still starting up (not
    /// yet answering on its control socket): once it starts answering in its
    /// loop's group after losing the first SIGTERM, `stop` re-signals it and
    /// finishes cleanly instead of timing out on `group_alive`.
    #[test]
    fn stop_resignals_a_daemon_that_starts_answering_after_the_first_sigterm() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dirs = dirs(root.path());
        fs_err::create_dir_all(&dirs.state)?;
        let pid_file = root.path().join("daemon.pid");
        let signals_file = root.path().join("signals");
        let done_file = root.path().join("done");

        let (group, daemon, mut outer, ends) =
            loop_with_first_term_refused(&dirs, &pid_file, &signals_file, &done_file)?;
        let reaper = std::thread::spawn(move || outer.wait());

        // Start serving the control socket only after the daemon has observed
        // and refused the initial SIGTERM (so `stop` initially sees
        // `running == false`).
        let stop_server = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let delayed_server = {
            let socket = dirs.socket.clone();
            let signals = signals_file.clone();
            let done = done_file.clone();
            let stop_flag = stop_server.clone();
            std::thread::spawn(move || -> Result<()> {
                let started = Instant::now();
                while !signals.exists() {
                    if stop_flag.load(std::sync::atomic::Ordering::Acquire)
                        || started.elapsed() > Duration::from_secs(10)
                    {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                if stop_flag.load(std::sync::atomic::Ordering::Acquire) {
                    return Ok(());
                }
                let server = serve_status_until(socket, daemon, done, stop_flag)?;
                server.join().unwrap();
                Ok(())
            })
        };

        fs_err::write(dirs.pidfile(), group.as_raw_pid().to_string())?;
        let result = stop(&dirs);
        stop_server.store(true, std::sync::atomic::Ordering::Release);
        delayed_server.join().unwrap()?;
        let _ = fs_err::remove_file(&dirs.socket);
        if result.is_err() {
            drop(ends);
            let _ = reaper.join();
            result?;
            unreachable!();
        }
        let _ = reaper.join().unwrap()?;

        let stopped = result?;
        assert_eq!(stopped["running"], false, "{stopped}");
        assert_eq!(stopped["stopped"], true, "{stopped}");
        let count = fs_err::read_to_string(&signals_file)?.lines().count();
        assert!(
            count >= 2,
            "expected stop to re-signal once the daemon answered in its group, saw {count}"
        );
        assert!(!group_alive(group));
        drop(ends);
        Ok(())
    }

    #[test]
    fn daemon_in_group_matches_only_processes_in_that_group() {
        let own = std::process::id() as i32;
        let own_pid = rustix::process::Pid::from_raw(own).unwrap();
        let own_pgid = rustix::process::getpgid(Some(own_pid)).unwrap();
        assert!(daemon_in_group(&json!({ "pid": own }), own_pgid));
        let other_pgid =
            rustix::process::Pid::from_raw(if own_pgid.as_raw_pid() == 1 { 2 } else { 1 }).unwrap();
        assert!(!daemon_in_group(&json!({ "pid": own }), other_pgid));
        assert!(!daemon_in_group(&json!({}), own_pgid));
        assert!(!daemon_in_group(&json!({ "pid": "not-a-pid" }), own_pgid));
        assert!(!daemon_in_group(&json!({ "pid": 0 }), own_pgid));
        assert!(!daemon_in_group(&json!({ "pid": -1 }), own_pgid));
    }

    #[test]
    fn read_needs_recovery_progress_line_surfaces_aged_recovery_and_ignores_other_phases() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let progress = state.join("migration-progress.json");
        assert!(super::read_needs_recovery_progress_line(state).is_none());

        fs_err::write(
            &progress,
            r#"{"version":1,"phase":"migrating_captures","percent":50}"#,
        )
        .unwrap();
        assert!(super::read_needs_recovery_progress_line(state).is_none());

        fs_err::write(
            &progress,
            r#"{"version":1,"phase":"needs_recovery","phaseLabel":"Manual recovery required","detail":"See NEEDS-RECOVERY.txt"}"#,
        )
        .unwrap();
        assert!(
            std::process::Command::new("touch")
                .args(["-t", "202001010000"])
                .arg(&progress)
                .status()
                .unwrap()
                .success()
        );
        let line = super::read_needs_recovery_progress_line(state)
            .expect("aged needs_recovery must be surfaced when daemon socket is down");
        assert!(line.starts_with("RIVER_PILOT_MIGRATING "));
        let parsed: serde_json::Value =
            serde_json::from_str(line.strip_prefix("RIVER_PILOT_MIGRATING ").unwrap()).unwrap();
        assert_eq!(parsed["phase"], "needs_recovery");

        // Also prove custom `XDG_STATE_HOME` / `RIVER_PILOT_HOME` falls back to
        // canonical `$HOME/.local/state/<slug>/migration-progress.json`!
        let custom_dir = tempfile::tempdir().unwrap();
        let custom_state = custom_dir.path().join("custom-profile/state");
        let fake_home = custom_dir.path().join("home");
        let canonical = fake_home.join(".local/state/river-pilot/migration-progress.json");
        fs_err::create_dir_all(&custom_state).unwrap();
        fs_err::create_dir_all(canonical.parent().unwrap()).unwrap();
        fs_err::write(
            &canonical,
            r#"{"version":1,"phase":"needs_recovery","detail":"canonical path"}"#,
        )
        .unwrap();
        let line_custom = super::read_needs_recovery_progress_line_with_home(
            &custom_state,
            Some(&fake_home),
            "river-pilot",
        )
        .expect("canonical $HOME/.local/state/<slug>/migration-progress.json must be found under custom state-dir overrides");
        let parsed_custom: serde_json::Value =
            serde_json::from_str(line_custom.strip_prefix("RIVER_PILOT_MIGRATING ").unwrap())
                .unwrap();
        assert_eq!(parsed_custom["phase"], "needs_recovery");
        assert_eq!(parsed_custom["detail"], "canonical path");
    }
}

#[cfg(test)]
mod windows_quoting_tests {
    use super::{parse_windows_pidfile, quote_windows_arg, strip_exe_suffix};

    #[test]
    fn quotes_plain_spaces_trailing_backslashes_and_embedded_quotes() {
        assert_eq!(quote_windows_arg("supervise"), "supervise");
        assert_eq!(quote_windows_arg("--log"), "--log");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(
            quote_windows_arg(r"C:\Program Files\River Pilot\river-pilot.exe"),
            r#""C:\Program Files\River Pilot\river-pilot.exe""#
        );
        assert_eq!(
            quote_windows_arg(r"C:\dir with space\"),
            r#""C:\dir with space\\""#
        );
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_windows_arg(r#"a\"b"#), r#""a\\\"b""#);
    }

    #[test]
    fn parses_windows_pidfile_with_and_without_creation_time() {
        assert_eq!(
            parse_windows_pidfile("1234 133800000000000000\n"),
            Some((1234, Some(133_800_000_000_000_000)))
        );
        assert_eq!(parse_windows_pidfile("42\n"), Some((42, None)));
        assert_eq!(parse_windows_pidfile("0 123"), None);
        assert_eq!(parse_windows_pidfile(""), None);
    }

    #[test]
    fn strips_exe_suffix_case_insensitively() {
        assert_eq!(strip_exe_suffix("river-pilot.exe"), "river-pilot");
        assert_eq!(strip_exe_suffix("river-pilot.EXE"), "river-pilot");
        assert_eq!(strip_exe_suffix("river-pilot.Exe"), "river-pilot");
        assert_eq!(strip_exe_suffix("river-pilot"), "river-pilot");
        assert_eq!(strip_exe_suffix("日本語ab"), "日本語ab");
        assert_eq!(strip_exe_suffix("日本語ab.exe"), "日本語ab");
    }

    #[test]
    fn read_bounded_line_sync_rejects_oversized_and_invalid_utf8() {
        let mut ok = std::io::BufReader::new(&b"{\"ok\":true}\r\nrest"[..]);
        assert_eq!(
            super::read_bounded_line_sync(&mut ok, 32, "status").unwrap(),
            "{\"ok\":true}"
        );
        let mut too_big = std::io::BufReader::new(&b"123456789\n"[..]);
        assert!(super::read_bounded_line_sync(&mut too_big, 8, "status").is_err());
        let mut bad_utf8 = std::io::BufReader::new(&[0xffu8, 0xfe, b'\n'][..]);
        assert!(super::read_bounded_line_sync(&mut bad_utf8, 8, "status").is_err());
        let mut eof = std::io::BufReader::new(&b""[..]);
        assert_eq!(
            super::read_bounded_line_sync(&mut eof, 8, "status").unwrap(),
            ""
        );
    }
}
