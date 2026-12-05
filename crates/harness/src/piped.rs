//! A command whose input and output stay in memory: nothing it reads or
//! writes is saved to a capture file, so it may carry a secret from one
//! program to another (`river-pilot-daemon cli exec`). Tool calls use
//! `ops::LocalExecutor`, which keeps their output for the transcript.
//!
//! The command lives no longer than the future that runs it: dropping
//! that future kills its process group.
//!
//! Its group is owned by `river_pilot_process` (`GroupChild::adopt`), which ends
//! it as every group it owns: killed only while its leader is unreaped,
//! whose zombie keeps the id the group's, and once the leader has exited
//! killed until no live process is left in it, then the leader reaped. A
//! kill that lands while the leader forks can miss the new child on macOS,
//! and the leader dead, nothing in the group is left to fork past the kills.

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use river_pilot_process::{GroupChild, Leftovers};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// How a piped command ended, and everything it wrote.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ended {
    /// Its exit status; `None` when a signal or the timeout ended it.
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// How long the outputs may keep flowing once the command ended and its
/// group was killed: only from a process that left the group.
const DRAIN: Duration = Duration::from_secs(2);

/// Runs `command` with `bash -lc` in `cwd`, writing `stdin` to it and
/// keeping up to `max_output` bytes of each of its outputs. When the shell
/// exits, or at `timeout`, its process group is killed, so a background
/// child holding an output open cannot hold the answer; what it wrote until
/// then is kept. An output past `max_output` kills it too, and is an error.
pub async fn run(
    command: &str,
    stdin: Vec<u8>,
    cwd: &Path,
    timeout: Duration,
    max_output: usize,
) -> Result<Ended> {
    // Under a tool parent of its own when this process has one, as tool
    // commands are (`crate::tool_parent`).
    let parent = crate::tool_parent::program();
    #[cfg(unix)]
    let (shell_program, shell_flags): (std::ffi::OsString, &'static [&'static str]) =
        (std::ffi::OsString::from("bash"), &["-lc"]);
    #[cfg(windows)]
    let (shell_program, shell_flags) = crate::ops::windows_shell();
    #[expect(
        clippy::disallowed_methods,
        reason = "tool machinery: the tool parent or shell, running a piped tool command, in a group `GroupChild::adopt` owns and ends"
    )]
    let mut launcher =
        crate::environment::command(parent.map_or(shell_program.as_os_str(), Path::as_os_str))
            .await?;
    if parent.is_some() {
        let mut argv: Vec<&std::ffi::OsStr> = Vec::with_capacity(shell_flags.len() + 2);
        argv.push(shell_program.as_os_str());
        for flag in shell_flags {
            argv.push(std::ffi::OsStr::new(flag));
        }
        argv.push(command.as_ref());
        crate::tool_parent::wrap(&mut launcher, &argv);
    } else {
        launcher.args(shell_flags).arg(command);
    }
    #[cfg(unix)]
    if parent.is_none() {
        // A tool parent leads a session, and with it a process group, of its
        // own (`tool_parent::wrap`).
        launcher.process_group(0);
    }
    launcher
        .current_dir(cwd)
        .env_remove("RIVER_PILOT_INSTANCE_ID")
        .env_remove("RIVER_PILOT_INSTANCE_NAME")
        .env_remove("RIVER_PILOT_INSTANCE_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Owned by `river_pilot_process`, which reaps it only once its group is
    // ended: however this ends, an error or the caller giving up included,
    // dropping it kills the group, the shell with it, until it is empty,
    // then reaps the shell, on a thread of its own.
    let mut child = GroupChild::adopt(launcher.into_std(), Leftovers::Kill)
        .with_context(|| format!("starting bash in {}", cwd.display()))?;
    if parent.is_some()
        && let Some(id) = child.id()
    {
        crate::tool_parent::record(id);
    }
    let (input, stdout, stderr) = (child.take_stdin(), child.take_stdout(), child.take_stderr());
    let mut input = input.context("the command's stdin is not piped")?;
    let stdout = stdout.context("the command's stdout is not piped")?;
    let stderr = stderr.context("the command's stderr is not piped")?;
    // A command that exits without reading all of it is not an error.
    let writer = Aborting(tokio::spawn(async move {
        let _ = input.write_all(&stdin).await;
    }));
    // An output past its limit kills the group, while its leader is
    // unreaped (`GroupSignal`).
    let signal = child.signaller();
    let kill = move || signal.send(river_pilot_process::SIGKILL);
    let out = Collected::start(stdout, max_output, kill);
    let err = Collected::start(stderr, max_output, kill);
    // Its exit; then every process left in its group ends, and it is reaped
    // (`Leftovers::Kill`). Past the timeout it is ended, its group with it.
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => Some(status.context("waiting for the command")?),
        Err(_) => {
            child.end().await.context("ending the command")?;
            None
        }
    };
    drop(writer);
    let (stdout, stderr) = (out.finish("stdout").await?, err.finish("stderr").await?);
    #[cfg(unix)]
    let exit_signal = status.and_then(|status| status.signal());
    #[cfg(not(unix))]
    let exit_signal = None;
    Ok(Ended {
        exit: status.and_then(|status| status.code()),
        signal: exit_signal,
        timed_out: status.is_none(),
        stdout,
        stderr,
    })
}

/// A task that is stopped when its handle is dropped, never left running.
struct Aborting<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for Aborting<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One output, read as it comes, into a buffer that outlives the reading.
struct Collected {
    kept: std::sync::Arc<parking_lot::Mutex<Vec<u8>>>,
    reading: Aborting<std::io::Result<()>>,
    max: usize,
}

impl Collected {
    fn start(
        mut reader: impl AsyncRead + Unpin + Send + 'static,
        max: usize,
        kill: impl Fn() + Send + 'static,
    ) -> Self {
        let kept = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let buffer = kept.clone();
        let reading = Aborting(tokio::spawn(async move {
            let mut chunk = vec![0; 64 * 1024];
            loop {
                let read = reader.read(&mut chunk).await?;
                if read == 0 {
                    return Ok(());
                }
                let mut kept = buffer.lock();
                kept.extend_from_slice(&chunk[..read]);
                if kept.len() > max {
                    kill();
                    return Ok(());
                }
            }
        }));
        Self { kept, reading, max }
    }

    /// What was read, once the output closed or `DRAIN` passed; a reader
    /// still waiting then, on a process that left the group, is stopped.
    async fn finish(mut self, name: &str) -> Result<Vec<u8>> {
        match tokio::time::timeout(DRAIN, &mut self.reading.0).await {
            Ok(Ok(read)) => read.with_context(|| format!("reading the command's {name}"))?,
            Ok(Err(error)) => bail!("reading the command's {name}: {error}"),
            Err(_) => {
                self.reading.0.abort();
                let _ = (&mut self.reading.0).await;
            }
        }
        let kept = std::mem::take(&mut *self.kept.lock());
        if kept.len() > self.max {
            bail!(
                "the command wrote more than {} MiB to {name}; write it to a file instead",
                self.max >> 20
            );
        }
        Ok(kept)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Instant;

    use super::*;

    const MIB: usize = 1024 * 1024;

    async fn piped(command: &str, stdin: &[u8]) -> Ended {
        let cwd = tempfile::tempdir().unwrap();
        run(
            command,
            stdin.to_vec(),
            cwd.path(),
            Duration::from_secs(20),
            MIB,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn input_and_output_pass_through_byte_for_byte() {
        let bytes: Vec<u8> = (0..=255).collect();
        let ended = piped("cat; printf diagnostic >&2; exit 7", &bytes).await;
        assert_eq!(ended.stdout, bytes);
        assert_eq!(ended.stderr, b"diagnostic");
        assert_eq!(
            (ended.exit, ended.signal, ended.timed_out),
            (Some(7), None, false)
        );
    }

    #[tokio::test]
    async fn a_command_that_ignores_its_input_is_not_an_error() {
        let ended = piped("echo done", &vec![b'x'; 4 * MIB]).await;
        assert_eq!(ended.stdout, b"done\n");
        assert_eq!(ended.exit, Some(0));
    }

    /// A named pipe in `dir` that a command's processes hold open for
    /// writing (`exec 3>"$HELD"`, inherited by all it starts), and a thread
    /// reading it to its end, which is the end of every process that held
    /// it. The reader's open waits for the command's, and the command's for
    /// the reader's, so neither misses the other.
    fn held(dir: &Path) -> (std::path::PathBuf, std::sync::mpsc::Receiver<()>) {
        let path = dir.join("held");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success(), "mkfifo: {made}");
        let (ended, end) = std::sync::mpsc::channel();
        let reading = path.clone();
        // A thread of its own: should a process the command started run
        // on, it reads until that ends by itself, and holds up nothing.
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            if let Ok(mut held) = std::fs::File::open(reading) {
                let _ = std::io::Read::read_to_end(&mut held, &mut rest);
                let _ = ended.send(());
            }
        });
        (path, end)
    }

    /// Whether every process that held the pipe of `held` ended within the
    /// test's bound: they were killed, since each sleeps past it.
    fn all_ended(end: &std::sync::mpsc::Receiver<()>) -> bool {
        end.recv_timeout(Duration::from_secs(20)).is_ok()
    }

    /// Runs `command` until `started` exists, then drops the run, as a
    /// caller that gives up does.
    async fn dropped_once_started(command: &str, cwd: &Path, started: &Path) {
        let running = run(command, Vec::new(), cwd, Duration::from_secs(60), MIB);
        let gave_up = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::pin!(running);
            loop {
                tokio::select! {
                    _ = &mut running => panic!("the command ended on its own"),
                    () = tokio::time::sleep(Duration::from_millis(10)) => {
                        if started.exists() {
                            return;
                        }
                    }
                }
            }
        })
        .await;
        assert!(gave_up.is_ok(), "the command never started");
    }

    #[tokio::test]
    async fn the_timeout_kills_the_whole_group() {
        let cwd = tempfile::tempdir().unwrap();
        let (pipe, end) = held(cwd.path());
        let started = Instant::now();
        let ended = run(
            &format!("exec 3>'{}'; sleep 30 & sleep 30", pipe.display()),
            Vec::new(),
            cwd.path(),
            Duration::from_millis(500),
            MIB,
        )
        .await
        .unwrap();
        assert!(ended.timed_out);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(all_ended(&end), "the background child was killed too");
    }

    /// A lone shell, the only process of its group, that ignores SIGTERM
    /// and outlives the timeout is ended at once: its group's end kills it
    /// by its pid too, which the macOS listing of its group leaves out.
    #[tokio::test]
    async fn the_timeout_ends_a_lone_shell() {
        let cwd = tempfile::tempdir().unwrap();
        let (pipe, end) = held(cwd.path());
        let started = Instant::now();
        let ended = run(
            &format!("trap '' TERM; exec 3>'{}'; exec sleep 30", pipe.display()),
            Vec::new(),
            cwd.path(),
            Duration::from_millis(500),
            MIB,
        )
        .await
        .unwrap();
        assert!(ended.timed_out);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(all_ended(&end), "the lone shell ran on");
    }

    #[tokio::test]
    async fn dropping_the_run_kills_the_whole_group() {
        let cwd = tempfile::tempdir().unwrap();
        let (pipe, end) = held(cwd.path());
        let started = cwd.path().join("started");
        let command = format!(
            "exec 3>'{}'; touch '{}'; sleep 30 & wait",
            pipe.display(),
            started.display()
        );
        dropped_once_started(&command, cwd.path(), &started).await;
        assert!(
            all_ended(&end),
            "the background child was killed with the run"
        );
    }

    /// A shell, not the command's own, that starts many children as fast as
    /// it can, each holding the pipe: a kill lands while it forks.
    fn forking(pipe: &Path, started: &Path) -> String {
        format!(
            "exec 3>'{}'; (touch '{}'; i=0; while [ $i -lt 200 ]; do sleep 30 & i=$((i+1)); done; wait) &",
            pipe.display(),
            started.display()
        )
    }

    /// Dropped while a process of its group forks without pause, the run
    /// still ends every process in the group, a child forked as the kill
    /// landed included: on macOS such a child can miss the kill, and the
    /// group is killed until none is left. Several rounds, to land the kill
    /// mid-fork.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dropped_run_ends_a_group_that_forks_as_it_is_killed() {
        for round in 0..5 {
            let cwd = tempfile::tempdir().unwrap();
            let (pipe, end) = held(cwd.path());
            let started = cwd.path().join("started");
            let command = format!("{} wait", forking(&pipe, &started));
            dropped_once_started(&command, cwd.path(), &started).await;
            assert!(all_ended(&end), "round {round}: a forked child ran on");
        }
    }

    /// A command that exits while a process it left in its group forks
    /// without pause still leaves nothing running in its group.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_that_exits_ends_a_group_that_forks_on() {
        for round in 0..5 {
            let cwd = tempfile::tempdir().unwrap();
            let (pipe, end) = held(cwd.path());
            let started = cwd.path().join("started");
            let command = format!(
                "{} while [ ! -e '{}' ]; do :; done; exit 0",
                forking(&pipe, &started),
                started.display()
            );
            let ended = run(
                &command,
                Vec::new(),
                cwd.path(),
                Duration::from_secs(60),
                MIB,
            )
            .await
            .unwrap();
            assert_eq!(ended.exit, Some(0), "round {round}");
            assert!(all_ended(&end), "round {round}: a forked child ran on");
        }
    }

    #[tokio::test]
    async fn a_background_child_holding_an_output_does_not_hold_the_answer() {
        let started = Instant::now();
        let ended = piped("sleep 60 & printf done; exit 7", b"").await;
        assert_eq!(
            (ended.exit, ended.timed_out, ended.stdout.as_slice()),
            (Some(7), false, b"done".as_slice())
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn a_timeout_keeps_what_the_command_wrote_until_then() {
        let cwd = tempfile::tempdir().unwrap();
        let ended = run(
            "printf before; printf diagnostic >&2; sleep 60",
            Vec::new(),
            cwd.path(),
            Duration::from_secs(1),
            MIB,
        )
        .await
        .unwrap();
        assert!(ended.timed_out);
        assert_eq!(ended.stdout, b"before");
        assert_eq!(ended.stderr, b"diagnostic");
    }

    #[tokio::test]
    async fn a_reader_still_waiting_at_the_drain_deadline_is_stopped() {
        let (read, mut write) = tokio::io::duplex(64);
        let finished = Collected::start(read, MIB, || {})
            .finish("stdout")
            .await
            .unwrap();
        assert!(finished.is_empty());
        let after = write.write_all(b"written after the deadline").await;
        assert!(
            after.is_err(),
            "nothing reads the output any more: {after:?}"
        );
    }

    #[tokio::test]
    async fn too_much_output_kills_the_command_and_fails() {
        let cwd = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let error = run("yes", Vec::new(), cwd.path(), Duration::from_secs(60), MIB)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("more than 1 MiB to stdout"),
            "{error:#}"
        );
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}
