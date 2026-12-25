use std::{
    io::{ErrorKind, Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use river_pilot_process::{Grouped, Leftovers, Owned};

const BUSY_RETRY: Duration = Duration::from_secs(5);

/// Runs `command` to completion within `timeout`, returning stdout. The
/// error names the command, its exit status, and its stderr.
pub fn output(command: Command, timeout: Duration) -> Result<Vec<u8>> {
    output_with_input(command, &[], timeout)
}

/// [`output`], with `input` written to the command's stdin, which keeps
/// secrets out of its arguments and so out of every error message.
pub fn output_with_input(command: Command, input: &[u8], timeout: Duration) -> Result<Vec<u8>> {
    let what = describe(&command);
    let finished = finish_with_input(command, input, timeout)?;
    if !finished.status.success() {
        bail!(
            "{what} failed with {}: {}",
            finished.status,
            String::from_utf8_lossy(&finished.stderr).trim()
        );
    }
    Ok(finished.stdout)
}

/// How a command that ran to completion exited, and what it printed.
pub struct Finished {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs `command` to completion within `timeout`, whatever its exit
/// status: only failing to start it or to finish in time is the error, so
/// the caller can tell one failure from another.
pub fn finish(command: Command, timeout: Duration) -> Result<Finished> {
    finish_with_input(command, &[], timeout)
}

struct ReapOnDrop(Option<Child>);

impl ReapOnDrop {
    fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child still owned")
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn finish_with_input(mut command: Command, input: &[u8], timeout: Duration) -> Result<Finished> {
    let what = describe(&command);
    #[cfg(windows)]
    river_pilot_process::own_group(&mut command);
    command
        .stdin(stdin_for(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ReapOnDrop(Some(
        spawn(&mut command).with_context(|| format!("Starting {what}"))?,
    ));
    let stdout =
        try_drain(child.child_mut().stdout.take()).with_context(|| format!("Reading {what}"))?;
    let stderr =
        try_drain(child.child_mut().stderr.take()).with_context(|| format!("Reading {what}"))?;
    // Drain output before feeding stdin so full pipes cannot defeat the timeout.
    let feeder = match child.child_mut().stdin.take() {
        Some(mut stdin) if !input.is_empty() => {
            let bytes = input.to_vec();
            Some(
                std::thread::Builder::new()
                    .name("river-pilot-installer-stdin".to_owned())
                    .spawn(move || stdin.write_all(&bytes))
                    .with_context(|| format!("Writing to {what}"))?,
            )
        }
        _ => None,
    };
    let status = wait(child.child_mut(), timeout, &what)?;
    child.disarm();
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    if let Some(feeder) = feeder
        && let Ok(Err(error)) = feeder.join()
        && (status.success() || error.kind() != ErrorKind::BrokenPipe)
    {
        return Err(error).with_context(|| format!("Writing to {what}"));
    }
    Ok(Finished {
        status,
        stdout,
        stderr,
    })
}

/// Runs `command` in a process group of its own (`Grouped`) to completion
/// within `timeout`, whatever its exit status: only failing to start it or to
/// finish in time is an error, so callers can inspect exit code and stderr
/// without surfacing raw command lines.
pub fn finish_grouped(mut command: Grouped, timeout: Duration) -> Result<Finished> {
    let what = describe(command.as_std_mut());
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut owned = spawn_grouped(&mut command).with_context(|| format!("Starting {what}"))?;
    let stdout = try_drain(owned.take_stdout()).with_context(|| format!("Reading {what}"))?;
    let stderr = try_drain(owned.take_stderr()).with_context(|| format!("Reading {what}"))?;
    let status = wait_grouped(owned, timeout, &what)?;
    Ok(Finished {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// [`output`], for a command that runs in a process group of its own
/// (`Grouped`): gh, which nothing else of this process's group may be
/// signalled by. What it leaves running is left, as a terminal leaves it;
/// past `timeout` its whole group ends before it is reaped.
pub fn output_grouped(mut command: Grouped, timeout: Duration) -> Result<Vec<u8>> {
    let what = describe(command.as_std_mut());
    let finished = finish_grouped(command, timeout)?;
    if !finished.status.success() {
        bail!(
            "{what} failed with {}: {}",
            finished.status,
            String::from_utf8_lossy(&finished.stderr).trim()
        );
    }
    Ok(finished.stdout)
}

/// Runs `command`, in a process group of its own (`output_grouped`), with
/// stdout written to `path` and nothing on stdin, reporting the bytes
/// written so far, and returns the file's bytes. Fails early if `max_bytes`
/// is set and the written file exceeds it.
pub fn download_bounded(
    mut command: Grouped,
    path: &Path,
    timeout: Duration,
    max_bytes: Option<u64>,
    progress: &mut dyn FnMut(u64),
) -> Result<Finished> {
    let what = describe(command.as_std_mut());
    let file = fs_err::File::create(path)?;
    command
        .stdin(Stdio::null())
        .stdout(file.into_file())
        .stderr(Stdio::piped());
    let mut owned = spawn_grouped(&mut command).with_context(|| format!("Starting {what}"))?;
    let stderr = try_drain(owned.take_stderr()).with_context(|| format!("Reading {what}"))?;
    let started = Instant::now();
    let status = loop {
        if owned.exited()? {
            break owned.reap()?;
        }
        if started.elapsed() >= timeout {
            // Its group ends, then it is reaped.
            drop(owned);
            bail!("{what} did not finish within {}s", timeout.as_secs());
        }
        let received = fs_err::metadata(path).map_or(0, |meta| meta.len());
        if let Some(limit) = max_bytes
            && received > limit
        {
            drop(owned);
            bail!("Download exceeded the maximum allowed size ({limit} bytes)");
        }
        progress(received);
        std::thread::sleep(Duration::from_millis(250));
    };
    let stderr = stderr.join().unwrap_or_default();
    if status.success() {
        let size = fs_err::metadata(path).map_or(0, |meta| meta.len());
        if let Some(limit) = max_bytes
            && size > limit
        {
            bail!("Download exceeded the maximum allowed size ({limit} bytes)");
        }
        let bytes = fs_err::read(path)?;
        progress(bytes.len() as u64);
        return Ok(Finished {
            status,
            stdout: bytes,
            stderr,
        });
    }
    Ok(Finished {
        status,
        stdout: Vec::new(),
        stderr,
    })
}

/// Runs `command`, in a process group of its own (`output_grouped`), with
/// stdout written to `path` and nothing on stdin, reporting the bytes
/// written so far, and returns the file's bytes.
#[cfg(all(test, unix))]
pub fn download(
    mut command: Grouped,
    path: &Path,
    timeout: Duration,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<u8>> {
    let what = describe(command.as_std_mut());
    let finished = download_bounded(command, path, timeout, None, progress)?;
    anyhow::ensure!(
        finished.status.success(),
        "{what} failed with {}: {}",
        finished.status,
        String::from_utf8_lossy(&finished.stderr).trim()
    );
    Ok(finished.stdout)
}

/// Starts `command` in a process group of its own, retrying while the
/// executable is still open for writing (`spawn`).
fn spawn_grouped(command: &mut Grouped) -> std::io::Result<Owned> {
    retry_busy(|| command.spawn_owned(Leftovers::Keep))
}

fn retry_busy<T>(mut start: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let started = Instant::now();
    loop {
        match start() {
            Err(error)
                if error.kind() == ErrorKind::ExecutableFileBusy
                    && started.elapsed() < BUSY_RETRY =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

/// Waits for `owned` to exit and reaps it, ending its whole group first at
/// `timeout` (`wait`).
fn wait_grouped(owned: Owned, timeout: Duration, what: &str) -> Result<std::process::ExitStatus> {
    let started = Instant::now();
    loop {
        if owned.exited()? {
            return Ok(owned.reap()?);
        }
        if started.elapsed() >= timeout {
            drop(owned);
            bail!("{what} did not finish within {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stdin_for(input: &[u8]) -> Stdio {
    if input.is_empty() {
        Stdio::null()
    } else {
        Stdio::piped()
    }
}

/// Spawns `command`, retrying while the executable is still open for
/// writing: a child forked by another thread of this process inherits a
/// writer's descriptor until its own exec completes, and a file written
/// moments ago fails to exec until that descriptor closes.
pub fn spawn(command: &mut Command) -> std::io::Result<Child> {
    retry_busy(|| command.spawn())
}

/// Waits for `child` to exit, killing it at `timeout`.
pub fn wait(child: &mut Child, timeout: Duration, what: &str) -> Result<std::process::ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{what} did not finish within {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn describe(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

fn try_drain(
    pipe: Option<impl Read + Send + 'static>,
) -> std::io::Result<std::thread::JoinHandle<Vec<u8>>> {
    std::thread::Builder::new()
        .name("river-pilot-installer-pipe".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_finished_command_reports_its_status_and_both_streams() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo out; echo err >&2; exit 3"]);
        let finished = finish(command, Duration::from_secs(30)).unwrap();
        assert_eq!(finished.status.code(), Some(3));
        assert_eq!(finished.stdout, b"out\n");
        assert_eq!(finished.stderr, b"err\n");
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 5"]);
        let error = finish(slow, Duration::from_millis(200)).err().unwrap();
        assert!(format!("{error:#}").contains("did not finish"), "{error:#}");
    }
    /// What a stand-in prints: its own pid, its group, and its parent's
    /// group.
    const GROUPS: &str = "echo $$ $(ps -o pgid= -p $$) $(ps -o pgid= -p $PPID)";

    fn groups(printed: &[u8]) -> Vec<String> {
        String::from_utf8_lossy(printed)
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }

    /// gh's runs lead a process group of their own, outside the installer's:
    /// nothing gh starts can signal the installer.
    #[test]
    fn a_grouped_run_leads_its_own_process_group() {
        let mut command = Grouped::new("/bin/sh");
        command.args(["-c", GROUPS]);
        let printed = output_grouped(command, Duration::from_secs(30)).unwrap();
        let [pid, group, parent] = groups(&printed).try_into().unwrap();
        assert_eq!(pid, group, "{printed:?}");
        assert_ne!(group, parent, "{printed:?}");

        let dir = tempfile::tempdir().unwrap();
        let mut command = Grouped::new("/bin/sh");
        command.args(["-c", GROUPS]);
        let printed = download(
            command,
            &dir.path().join("out"),
            Duration::from_secs(30),
            &mut |_| {},
        )
        .unwrap();
        let [pid, group, parent] = groups(&printed).try_into().unwrap();
        assert_eq!(pid, group, "{printed:?}");
        assert_ne!(group, parent, "{printed:?}");
    }

    /// Started from a terminal, a grouped run whose first start met its
    /// executable still open for writing (ETXTBSY, as a gh just downloaded
    /// can be) starts when it is started again (`spawn_grouped`'s retry).
    /// Its command takes a session of its own through one hook, however often
    /// it starts: when each start added one, the retry's child ran two, the
    /// first made it a session leader, and the second's setsid failed with
    /// EPERM. Linux only: macOS runs a file open for writing, so there the
    /// program starts at once and the double start is the process crate's
    /// test.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_busy_executable_started_from_a_terminal_starts_once_it_is_free() {
        const CASE: &str =
            "process::tests::a_busy_executable_started_from_a_terminal_starts_once_it_is_free";
        const IN_TERMINAL: &str = "RIVER_PILOT_INSTALLER_TEST_IN_TERMINAL";
        if std::env::var_os(IN_TERMINAL).is_some() {
            busy_from_a_terminal();
            return;
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", CASE, "--nocapture"])
            .env(IN_TERMINAL, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let terminal = river_pilot_process::in_terminal(&mut command).unwrap();
        let child = command.spawn().unwrap();
        // Waited on until it exits; the test holds the terminal meanwhile.
        let (sender, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(child.wait_with_output());
        });
        let output = done
            .recv_timeout(Duration::from_secs(60))
            .expect("the run in a terminal never ended")
            .unwrap();
        drop(terminal);
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The half of `a_busy_executable_started_from_a_terminal_starts_once_it_is_free`
    /// that runs with a controlling terminal.
    #[cfg(target_os = "linux")]
    fn busy_from_a_terminal() {
        use std::os::unix::fs::OpenOptionsExt;
        // Only meaningful with a controlling terminal here, which is what
        // makes a grouped run take a session of its own.
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .expect("no controlling terminal");
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("busy");
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&program)
            .unwrap();
        writer.write_all(b"#!/bin/sh\necho started\n").unwrap();
        let mut command = Grouped::new(&program);
        // Its first start, while the file is open for writing, fails with
        // ETXTBSY, as the retry's first attempt does.
        assert_eq!(
            command
                .spawn_owned(Leftovers::Keep)
                .map(drop)
                .unwrap_err()
                .kind(),
            ErrorKind::ExecutableFileBusy
        );
        drop(writer);
        // Started again, as the retry starts it, it runs.
        let printed = output_grouped(command, Duration::from_secs(30))
            .expect("the busy program was never started");
        assert_eq!(printed, b"started\n");
    }

    /// Past its limit, a grouped run ends with its whole group: what the
    /// program started too, before the program is reaped.
    #[test]
    fn a_grouped_run_past_its_limit_ends_its_group() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("helper");
        let mut command = Grouped::new("/bin/sh");
        command.args([
            "-c",
            &format!(
                "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > {}; wait",
                helper.display()
            ),
        ]);
        // The test's own bound on a program that never ends by itself.
        let error = output_grouped(command, Duration::from_millis(500))
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("did not finish"), "{error:#}");
        let pid = fs_err::read_to_string(&helper).unwrap().trim().to_owned();
        // The kill is sent before the run returns; the helper, an orphan
        // reaped by whatever adopted it, counts as ended once a zombie.
        let ended = (0..1000).any(|_| {
            let state = Command::new("ps")
                .args(["-o", "stat=", "-p", &pid])
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .unwrap_or_default();
            if state.is_empty() || state.starts_with('Z') {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
            false
        });
        // Read, never signalled: by now `pid` may be another process's.
        // Should the run have left it, it ends by itself (`sleep 30`).
        assert!(ended, "the helper outlived the run's limit");
    }

    #[test]
    fn output_with_input_handles_large_bidirectional_pipes_and_timeout_without_zombies() {
        let payload = vec![b'x'; 160 * 1024];
        let echo = Command::new("/bin/cat");
        let echoed = output_with_input(echo, &payload, Duration::from_secs(10)).unwrap();
        assert_eq!(echoed.len(), payload.len());
        assert_eq!(echoed, payload);

        let mut early = Command::new("/bin/sh");
        early.args(["-c", "echo early-fail >&2; exit 7"]);
        let err = output_with_input(early, &payload, Duration::from_secs(10))
            .unwrap_err()
            .to_string();
        assert!(err.contains("early-fail"), "{err}");

        let mut stuck = Command::new("/bin/sh");
        stuck.args(["-c", "sleep 30"]);
        let err = output_with_input(stuck, &payload, Duration::from_millis(200))
            .unwrap_err()
            .to_string();
        assert!(err.contains("did not finish"), "{err}");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::{
        os::windows::process::CommandExt as _,
        path::{Path, PathBuf},
        process::{Command, Stdio},
        time::Duration,
    };

    use windows_sys::Win32::System::{Console::GetConsoleWindow, Threading::DETACHED_PROCESS};

    use super::output;

    const ROLE_ENV: &str = "RIVER_PILOT_INSTALLER_NO_CONSOLE_ROLE";
    const OUT_ENV: &str = "RIVER_PILOT_INSTALLER_NO_CONSOLE_OUT";
    const TEST_NAME: &str = "process::windows_tests::output_spawns_without_console_window";

    fn has_console_window() -> bool {
        // SAFETY: Win32 query taking no pointers; returns NULL when no console window exists.
        unsafe { !GetConsoleWindow().is_null() }
    }

    fn read_probe(path: &Path) -> bool {
        match fs_err::read_to_string(path).unwrap().trim() {
            "1" => true,
            "0" => false,
            other => panic!("unexpected console probe output {other:?}"),
        }
    }

    #[test]
    fn output_spawns_without_console_window() {
        match std::env::var(ROLE_ENV).ok().as_deref() {
            Some("probe") => {
                let out = PathBuf::from(std::env::var_os(OUT_ENV).expect("missing probe output"));
                fs_err::write(&out, if has_console_window() { "1" } else { "0" }).unwrap();
                return;
            }
            Some("parent") => {
                assert!(
                    !has_console_window(),
                    "DETACHED_PROCESS parent should not have a console window"
                );
                let exe = std::env::current_exe().unwrap();
                let out = PathBuf::from(std::env::var_os(OUT_ENV).expect("missing probe output"));

                // Positive control: spawning without CREATE_NO_WINDOW allocates a console window.
                let control = Command::new(&exe)
                    .args(["--exact", TEST_NAME, "--nocapture"])
                    .env(ROLE_ENV, "probe")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .unwrap();
                assert!(
                    control.status.success(),
                    "positive control failed: {control:?}"
                );
                assert!(
                    read_probe(&out),
                    "expected console-less parent spawning without CREATE_NO_WINDOW to allocate a console window"
                );
                fs_err::remove_file(&out).unwrap();

                // Production `process::output` must suppress console window allocation.
                let mut cmd = Command::new(&exe);
                cmd.args(["--exact", TEST_NAME, "--nocapture"])
                    .env(ROLE_ENV, "probe");
                output(cmd, Duration::from_secs(30)).unwrap();
                assert!(
                    !read_probe(&out),
                    "installer process::output allocated a console window on Windows"
                );
                return;
            }
            Some(other) => panic!("unexpected {ROLE_ENV}={other:?}"),
            None => {}
        }

        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let out = dir.path().join("probe.txt");
        let spawned = Command::new(&exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(ROLE_ENV, "parent")
            .env(OUT_ENV, &out)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(DETACHED_PROCESS)
            .output()
            .unwrap();
        assert!(
            spawned.status.success(),
            "detached parent test failed ({}):\nstdout:\n{}\nstderr:\n{}",
            spawned.status,
            String::from_utf8_lossy(&spawned.stdout),
            String::from_utf8_lossy(&spawned.stderr),
        );
        assert!(
            !read_probe(&out),
            "detached parent did not leave a passing no-console probe result"
        );
    }
}
