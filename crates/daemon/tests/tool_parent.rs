#![cfg(unix)]
//! Each tool command runs under a parent of its own, never the process
//! that runs tools: signalling "the parent of" a command's shell, as an
//! agent's cleanup may, ends that command and nothing else.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::time::{Duration, Instant};

use anyhow::Result;
use river_pilot_harness::{
    ops::{Executor, LocalExecutor},
    tools::Operation,
};

fn shell(command: &str, timeout_secs: u64) -> Operation {
    Operation::Shell {
        command: command.to_owned(),
        max_output: 100_000,
        timeout_secs,
    }
}

/// Whether process `pid` runs: on Linux not a zombie either, as one whose
/// parent went first waits for the subreaper above to reap it.
fn alive(pid: i32) -> bool {
    #[cfg(target_os = "linux")]
    if std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
    }) {
        return false;
    }
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|status| status.success())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_commands_parent_is_its_own_and_its_signals_end_only_the_command() -> Result<()> {
    river_pilot_harness::tool_parent::set_program(fs_err::canonicalize(env!(
        "CARGO_BIN_EXE_river-pilot-daemon"
    ))?);
    let dir = tempfile::tempdir()?;
    let executor = std::sync::Arc::new(LocalExecutor::new(
        dir.path().join("captures"),
        Vec::new(),
        Vec::new(),
    ));
    let own = std::process::id().to_string();

    // The shell's parent is the tool parent, on Linux the tool parent's
    // keeper, not this process, and its command line carries nothing of
    // the command.
    let seen = executor
        .execute(
            dir.path(),
            "parent",
            shell(
                "echo \"parent=$PPID\"; echo \"args=$(ps -o args= -p $PPID)\"; grand=$(ps -o ppid= -p $PPID | tr -d ' '); echo \"grand=$grand\"; echo \"great=$(ps -o ppid= -p $grand | tr -d ' ')\" # marker-xyzzy",
                60,
            ),
        )
        .await;
    assert!(!seen.is_error, "{}", seen.output);
    let field = |name: &str| {
        seen.output
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
            .unwrap_or_default()
            .to_owned()
    };
    assert_ne!(
        field("parent"),
        own,
        "the shell's parent is this process:\n{}",
        seen.output
    );
    // The tool parent is this process's child: on Linux the keeper's
    // parent.
    let tool_parent = if cfg!(target_os = "linux") {
        "great"
    } else {
        "grand"
    };
    assert_eq!(
        field(tool_parent),
        own,
        "the tool parent is this process's child:\n{}",
        seen.output
    );
    assert!(
        field("args").contains(river_pilot_harness::tool_parent::FLAG),
        "{}",
        seen.output
    );
    assert!(
        !field("args").contains("marker-xyzzy"),
        "the parent's command line holds the command: {}",
        seen.output
    );

    // `pgrep -f` on the command finds its shell, never the tool parent.
    let found = executor
        .execute(
            dir.path(),
            "pgrep",
            shell(
                "for p in $(pgrep -f marker-plugh); do echo \"$p $(ps -o args= -p $p)\"; done; echo \"parent=$PPID\" # marker-plugh",
                60,
            ),
        )
        .await;
    let parent = found
        .output
        .lines()
        .find_map(|line| line.strip_prefix("parent="))
        .unwrap_or_default()
        .to_owned();
    assert!(!parent.is_empty(), "{}", found.output);
    assert!(
        !found
            .output
            .lines()
            .any(|line| line.split_whitespace().next() == Some(parent.as_str())),
        "pgrep -f on the command found its tool parent:\n{}",
        found.output
    );

    // Signalling the shell's parent ends the command at once; this process,
    // the one that runs tools, goes on.
    let started = Instant::now();
    let killed = executor
        .execute(
            dir.path(),
            "kill-parent",
            shell("kill -TERM $PPID; sleep 30; echo survived", 60),
        )
        .await;
    assert!(killed.is_error, "{}", killed.output);
    assert!(!killed.output.contains("survived"), "{}", killed.output);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );

    // An exit status passes through the parent as it was.
    let exited = executor
        .execute(dir.path(), "exit", shell("exit 7", 60))
        .await;
    assert!(exited.output.contains("Exit code: 7"), "{}", exited.output);

    // A command as long as the shell takes directly, all quotes, runs as it
    // would without the parent.
    let quotes = "\"".repeat(70_000);
    let long = executor
        .execute(
            dir.path(),
            "long",
            shell(&format!("printf '%s' '{quotes}' | wc -c"), 60),
        )
        .await;
    assert!(!long.is_error, "{}", long.output);
    assert!(long.output.contains("70000"), "{}", long.output);

    // An interrupt of the command's group, as the process that runs tools
    // sends, reaches the shell once, though the parent gets it too: held
    // stopped while it comes, the parent passes nothing on (on Linux the
    // shell's parent is the keeper, outside the group, and the tool parent,
    // which gets it, passes on nothing from the process that runs tools).
    // One sent to the shell's parent alone it passes on, once.
    let traps = dir.path().join("traps");
    let ready = dir.path().join("ready");
    let done = dir.path().join("done");
    let interrupted = {
        let executor = executor.clone();
        let cwd = dir.path().to_owned();
        let command = format!(
            "trap 'echo INT >> \"{traps}\"' INT; echo $PPID > \"{ready}\"; while [ ! -e \"{done}\" ]; do sleep 0.05; done; echo finished",
            traps = traps.display(),
            ready = ready.display(),
            done = done.display(),
        );
        tokio::spawn(async move {
            executor
                .execute(&cwd, "interrupt", shell(&command, 120))
                .await
        })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let parent = loop {
        if let Ok(pid) = fs_err::read_to_string(&ready)
            && let Ok(pid) = pid.trim().parse::<i32>()
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "the command never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let signal = |signal: &str, pid: i32| {
        std::process::Command::new("kill")
            .args([signal, &pid.to_string()])
            .status()
            .is_ok_and(|status| status.success())
    };
    let count = || {
        fs_err::read_to_string(&traps)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    };
    let settle = || tokio::time::sleep(Duration::from_millis(500));
    assert!(signal("-STOP", parent));
    executor.interrupt_all();
    settle().await;
    assert!(signal("-CONT", parent));
    settle().await;
    assert_eq!(count(), 1, "the group's interrupt reached the shell twice");
    assert!(signal("-INT", parent));
    settle().await;
    assert_eq!(count(), 2, "the parent did not pass on its own interrupt");
    fs_err::write(&done, "")?;
    let interrupted = tokio::time::timeout(Duration::from_secs(20), interrupted).await??;
    assert!(
        interrupted.output.contains("finished"),
        "{}",
        interrupted.output
    );

    // A command that runs past its timeout is ended with its parent (on
    // Linux the keeper, which leaves once nothing it keeps is left).
    let pid_file = dir.path().join("tool-parent.pid");
    let timed_out = executor
        .execute(
            dir.path(),
            "timeout",
            shell(
                &format!("echo $PPID > '{}'; sleep 300", pid_file.display()),
                1,
            ),
        )
        .await;
    assert!(timed_out.is_error, "{}", timed_out.output);
    let parent: i32 = fs_err::read_to_string(&pid_file)?.trim().parse()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(parent) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !alive(parent),
        "the tool parent outlived its command's timeout"
    );
    Ok(())
}

/// Waits, in a command, until the server it just started in the
/// background, `$!`, leads a session of its own and runs `sleep`: out of
/// the command's process group, which the process that runs tools kills
/// once the command is done.
#[cfg(target_os = "linux")]
const SERVED: &str = r#"until [ "$(ps -o sid= -p $! | tr -d ' ')" = "$!" ] && [ "$(ps -o comm= -p $!)" = sleep ]; do sleep 0.01; done;"#;

/// The pid in field `name=` of `output`.
#[cfg(target_os = "linux")]
fn pid_field(output: &str, name: &str) -> i32 {
    output
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")))
        .and_then(|pid| pid.trim().parse().ok())
        .unwrap_or_else(|| panic!("no {name}= in:\n{output}"))
}

/// Process `pid`'s parent and state, from `/proc`; `None` once it is gone.
#[cfg(target_os = "linux")]
fn stat(pid: i32) -> Option<(i32, char)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let parent = fields.next()?.parse().ok()?;
    Some((parent, state))
}

/// Whether process `pid` has ended: gone, or a zombie no one reaped yet.
#[cfg(target_os = "linux")]
fn ended(pid: i32) -> bool {
    stat(pid).is_none_or(|(_, state)| state == 'Z')
}

#[cfg(target_os = "linux")]
fn command_line(pid: i32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|line| String::from_utf8_lossy(&line).replace('\0', " "))
        .unwrap_or_default()
}

/// Waits up to 20 seconds for `done`.
#[cfg(target_os = "linux")]
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// On Linux a server a command leaves behind becomes its keeper's child:
/// the command's result comes back as the command ends, the keeper stays
/// while the server runs and leaves after it, and a keeper killed before
/// its command ends leaves the command's own status to the tool parent.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_server_a_command_leaves_behind_is_its_keepers_until_it_ends() -> Result<()> {
    river_pilot_harness::tool_parent::set_program(fs_err::canonicalize(env!(
        "CARGO_BIN_EXE_river-pilot-daemon"
    ))?);
    let dir = tempfile::tempdir()?;
    let executor = LocalExecutor::new(dir.path().join("captures"), Vec::new(), Vec::new());

    let started = Instant::now();
    let left = executor
        .execute(
            dir.path(),
            "server",
            shell(
                &format!("setsid sleep 300 & {SERVED} echo \"server=$!\"; echo \"keeper=$PPID\""),
                60,
            ),
        )
        .await;
    assert!(!left.is_error, "{}", left.output);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the result waited for the server: {:?}",
        started.elapsed()
    );
    let server = pid_field(&left.output, "server");
    let keeper = pid_field(&left.output, "keeper");
    assert_eq!(
        stat(server).map(|(parent, _)| parent),
        Some(keeper),
        "the server is not its keeper's:\n{}",
        left.output
    );
    assert!(
        command_line(keeper).contains(river_pilot_harness::tool_parent::FLAG),
        "{}",
        command_line(keeper)
    );
    assert!(!ended(keeper), "the keeper left with the command");

    std::process::Command::new("kill")
        .args(["-KILL", &server.to_string()])
        .status()?;
    until("the keeper outlived the last process it keeps", || {
        ended(keeper)
    })
    .await;

    // The shell starts with no signal blocked, whatever its keeper blocks.
    let mask = executor
        .execute(
            dir.path(),
            "mask",
            shell("grep '^SigBlk:' /proc/self/status", 60),
        )
        .await;
    assert!(
        mask.output.contains("SigBlk:\t0000000000000000"),
        "{}",
        mask.output
    );

    // Its keeper killed first, the command still ends with its own status.
    let orphaned = executor
        .execute(
            dir.path(),
            "keeper-killed",
            shell(
                "kill -KILL $PPID; echo \"parent=$(ps -o ppid= -p $$ | tr -d ' ')\"; exit 5",
                60,
            ),
        )
        .await;
    assert!(
        orphaned.output.contains("Exit code: 5"),
        "{}",
        orphaned.output
    );
    Ok(())
}

/// Set in the process `the_service_manager_is_out_of_reach_of_an_agents_cleanup`
/// starts as the stand-in for the service manager.
#[cfg(target_os = "linux")]
const STAND_IN: &str = "RIVER_PILOT_TEST_STAND_IN_SERVICE_MANAGER";

/// A test log, kept for the stand-in to read back.
#[cfg(target_os = "linux")]
#[derive(Clone, Default)]
struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

#[cfg(target_os = "linux")]
impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Log {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// The cleanup that killed the user's service manager, and every service
/// with it: a later command ends a server an earlier one left behind, and
/// its parent with it, `kill -TERM $pid $ppid; kill -KILL $ppid`. The
/// server's parent is the earlier command's keeper, not the service
/// manager: the keeper logs the TERM and goes on, the KILL ends it, and the
/// service manager gets nothing.
///
/// The test runs again in a process of its own that stands in for the
/// service manager, a child subreaper above the tool commands as `systemd
/// --user` is, so a regression ends that process and not this one. The
/// cleanup signals nothing outside the stand-in's own processes.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn the_service_manager_is_out_of_reach_of_an_agents_cleanup() -> Result<()> {
    const NAME: &str = "the_service_manager_is_out_of_reach_of_an_agents_cleanup";
    if std::env::var_os(STAND_IN).is_none() {
        let stand_in = std::process::Command::new(std::env::current_exe()?)
            .args([NAME, "--exact", "--nocapture", "--test-threads=1"])
            .env(STAND_IN, "1")
            .output()?;
        assert!(
            stand_in.status.success(),
            "the stand-in for the service manager: {}\n{}\n{}",
            stand_in.status,
            String::from_utf8_lossy(&stand_in.stdout),
            String::from_utf8_lossy(&stand_in.stderr)
        );
        return Ok(());
    }

    let own = std::process::id() as i32;
    rustix::process::set_child_subreaper(Some(rustix::process::getpid()))?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let log = Log::default();
    let writer = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    )?;
    river_pilot_harness::tool_parent::set_program(fs_err::canonicalize(env!(
        "CARGO_BIN_EXE_river-pilot-daemon"
    ))?);
    let dir = tempfile::tempdir()?;
    let thread = "thread-of-the-cleanup";
    let executor = std::sync::Arc::new(LocalExecutor::new(
        dir.path().join("captures"),
        Vec::new(),
        vec![(
            river_pilot_harness::ops::THREAD_ENV.to_owned(),
            thread.to_owned(),
        )],
    ));

    // A server that ignores TERM, left behind.
    let left = executor
        .execute(
            dir.path(),
            "server",
            shell(
                &format!(
                    "setsid sh -c 'trap \"\" TERM; exec sleep 300' & {SERVED} echo \"server=$!\""
                ),
                60,
            ),
        )
        .await;
    assert!(!left.is_error, "{}", left.output);
    let server = pid_field(&left.output, "server");

    // Only processes of the stand-in's own are signalled, whatever happens.
    let guard = format!(
        r#"inside=
p=$ppid
while [ -n "$p" ] && [ "$p" -gt 1 ]; do
  if [ "$p" = {own} ]; then inside=1; break; fi
  p=$(ps -o ppid= -p $p | tr -d ' ')
done
[ -n "$inside" ] || {{ echo "not signalling $ppid: it is not the stand-in's"; exit 3; }}"#
    );
    let find = format!(
        r#"pid={server}
ppid=$(ps -o ppid= -p $pid | tr -d ' ')
echo "parent=$ppid"
echo "shell=$$"
{guard}"#
    );

    // A later command signals the server's parent: its keeper, which logs
    // the signal, with the command that sent it, and goes on keeping it.
    // The command waits until the keeper has logged it, so its command line
    // can still be read: a sender already gone is logged without one.
    let logged = dir.path().join("logged");
    let signalling = {
        let executor = executor.clone();
        let cwd = dir.path().to_owned();
        let command = format!(
            "{find}\nkill -TERM $ppid\nwhile [ ! -e '{}' ]; do sleep 0.01; done",
            logged.display()
        );
        tokio::spawn(async move {
            executor
                .execute(&cwd, "signal-parent", shell(&command, 60))
                .await
        })
    };
    let reported = |text: &str| {
        text.lines()
            .find(|line| line.contains("signal=SIGTERM"))
            .map(str::to_owned)
    };
    until("the keeper never logged the signal", || {
        reported(&log.text()).is_some()
    })
    .await;
    fs_err::write(&logged, "")?;
    let signalled = tokio::time::timeout(Duration::from_secs(20), signalling).await??;
    assert!(!signalled.is_error, "{}", signalled.output);
    let keeper = pid_field(&signalled.output, "parent");
    let sender = pid_field(&signalled.output, "shell");
    assert_ne!(
        keeper, own,
        "the server's parent is the service manager:\n{}",
        signalled.output
    );
    let line = reported(&log.text()).unwrap_or_default();
    assert!(line.contains(&format!("keeper={keeper}")), "{line}");
    assert!(line.contains(&format!("sender={sender}")), "{line}");
    assert!(line.contains(&format!("thread={thread}")), "{line}");
    assert!(line.contains("sender_command=\"bash"), "{line}");
    assert_eq!(
        stat(server).map(|(parent, _)| parent),
        Some(keeper),
        "the keeper let go of the server"
    );

    // The cleanup as the agent ran it: the server and its parent, TERM and
    // then KILL. The KILL ends the keeper, which may come before it reads
    // the TERM; the stand-in gets neither.
    let cleanup = executor
        .execute(
            dir.path(),
            "cleanup",
            shell(
                &format!("{find}\nkill -TERM $pid $ppid; kill -KILL $ppid"),
                60,
            ),
        )
        .await;
    assert!(!cleanup.is_error, "{}", cleanup.output);
    assert_eq!(pid_field(&cleanup.output, "parent"), keeper);
    until("the KILL did not end the keeper", || ended(keeper)).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(1), terminate.recv())
            .await
            .is_err(),
        "the stand-in for the service manager got a TERM"
    );

    // Gone up to the stand-in with its keeper killed, the server is the
    // stand-in's to end.
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(server).expect("a pid"),
        rustix::process::Signal::KILL,
    )?;
    Ok(())
}

/// The tool parent `wrap` makes of `command`, running `script` in `sh`.
#[cfg(target_os = "linux")]
fn tool_parent(script: &str) -> Result<tokio::process::Command> {
    let program = fs_err::canonicalize(env!("CARGO_BIN_EXE_river-pilot-daemon"))?;
    river_pilot_harness::tool_parent::set_program(program.clone());
    let mut command = tokio::process::Command::new(program);
    river_pilot_harness::tool_parent::wrap(
        &mut command,
        &["sh".as_ref(), "-c".as_ref(), script.as_ref()],
    );
    command
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    Ok(command)
}

/// A command that kills its keeper first thing still ends with its own
/// status: it runs only once the tool parent has its pid.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_kills_its_keeper_at_once_ends_with_its_own_status() -> Result<()> {
    for _ in 0..100 {
        let status = tool_parent("kill -KILL $PPID; exit 5")?.status().await?;
        assert_eq!(status.code(), Some(5), "{status}");
    }
    Ok(())
}

/// A keeper killed after its command ended, before it sent the command's
/// status, leaves that status to the tool parent: the keeper reaps the
/// command only once it has sent it.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_keeper_killed_before_it_sends_the_status_leaves_it_to_the_tool_parent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let keeper_file = dir.path().join("keeper");
    let shell_file = dir.path().join("shell");
    let go = dir.path().join("go");
    let mut parent = tool_parent(&format!(
        "echo $PPID > '{keeper}.new'; mv '{keeper}.new' '{keeper}'; echo $$ > '{shell}.new'; mv '{shell}.new' '{shell}'; while [ ! -e '{go}' ]; do sleep 0.01; done; exit 5",
        keeper = keeper_file.display(),
        shell = shell_file.display(),
        go = go.display(),
    ))?
    .spawn()?;
    let read = |path: &std::path::Path| -> Option<i32> {
        fs_err::read_to_string(path).ok()?.trim().parse().ok()
    };
    let mut pids = None;
    until("the command never started", || {
        pids = read(&keeper_file).zip(read(&shell_file));
        pids.is_some()
    })
    .await;
    let (keeper, shell) = pids.expect("both pids");
    let pid = |pid: i32| rustix::process::Pid::from_raw(pid).expect("a pid");
    // The keeper stopped, the command ends: its status is not yet sent.
    rustix::process::kill_process(pid(keeper), rustix::process::Signal::STOP)?;
    fs_err::write(&go, "")?;
    until("the command never ended", || {
        stat(shell).is_some_and(|(_, state)| state == 'Z')
    })
    .await;
    rustix::process::kill_process(pid(keeper), rustix::process::Signal::KILL)?;
    let status = tokio::time::timeout(Duration::from_secs(20), parent.wait()).await??;
    assert_eq!(status.code(), Some(5), "{status}");
    Ok(())
}

/// The variable that holds a debug build's keeper with its command started
/// but not yet run (`tool_parent::keeper::hold_for_test`): the tests that
/// use it run only where the keeper has it, in a build with debug
/// assertions.
#[cfg(all(target_os = "linux", debug_assertions))]
const HOLD: &str = "RIVER_PILOT_TEST_TOOL_KEEPER_HOLD";

/// A tool parent whose keeper holds its command, started but not yet run,
/// until `release` exists; returned once it holds.
#[cfg(all(target_os = "linux", debug_assertions))]
async fn held(script: &str, release: &std::path::Path) -> Result<tokio::process::Child> {
    let child = tool_parent(script)?.env(HOLD, release).spawn()?;
    let held = std::path::PathBuf::from(format!("{}.held", release.display()));
    until("the keeper never held the command", || held.exists()).await;
    Ok(child)
}

/// An interrupt of the command's process group, as the process that runs
/// tools sends, while the command waits to run reaches it: it is in the
/// group before the tool parent counts it started, and the interrupt ends
/// it once it runs.
#[cfg(all(target_os = "linux", debug_assertions))]
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_of_the_group_before_the_command_runs_reaches_it() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir()?;
    let release = dir.path().join("release");
    let out = dir.path().join("out");
    let mut parent = held(
        &format!("sleep 2; echo survived > '{}'", out.display()),
        &release,
    )
    .await?;
    let group =
        rustix::process::Pid::from_raw(parent.id().expect("running") as i32).expect("a pid");
    rustix::process::kill_process_group(group, rustix::process::Signal::INT)?;
    fs_err::write(&release, "")?;
    let status = tokio::time::timeout(Duration::from_secs(20), parent.wait()).await??;
    // SIGINT.
    assert_eq!(status.signal(), Some(2), "{status}");
    assert!(!out.exists(), "the command ran on past the interrupt");
    Ok(())
}

/// A signal sent to the tool parent alone while the command waits to run
/// is passed on, and the command gets it once it runs.
#[cfg(all(target_os = "linux", debug_assertions))]
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_passed_on_before_the_command_runs_reaches_it() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir()?;
    let release = dir.path().join("release");
    let out = dir.path().join("out");
    let mut parent = held(
        &format!("sleep 2; echo survived > '{}'", out.display()),
        &release,
    )
    .await?;
    // From a process other than the tool parent's own parent, which the
    // tool parent takes for a signal to the whole group.
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &parent.id().expect("running").to_string()])
        .status()?;
    assert!(sent.success());
    // Passed on before the command runs: pending in the command, which the
    // keeper started as its child, every signal still blocked.
    let parent_pid = parent.id().expect("running") as i32;
    until("the signal never reached the waiting command", || {
        children(parent_pid)
            .into_iter()
            .flat_map(children)
            .any(|command| pending(command) & (1 << (15 - 1)) != 0)
    })
    .await;
    fs_err::write(&release, "")?;
    let status = tokio::time::timeout(Duration::from_secs(20), parent.wait()).await??;
    // SIGTERM.
    assert_eq!(status.signal(), Some(15), "{status}");
    assert!(!out.exists(), "the command ran on past the signal");
    Ok(())
}

/// Process `pid`'s children.
#[cfg(all(target_os = "linux", debug_assertions))]
fn children(pid: i32) -> Vec<i32> {
    std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|child| child.parse().ok())
        .collect()
}

/// The signals pending for process `pid`, as a mask of bit `signal - 1`.
#[cfg(all(target_os = "linux", debug_assertions))]
fn pending(pid: i32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    status
        .lines()
        .filter_map(|line| {
            line.strip_prefix("SigPnd:")
                .or_else(|| line.strip_prefix("ShdPnd:"))
        })
        .filter_map(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .fold(0, |all, mask| all | mask)
}
