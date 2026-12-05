use std::{
    io::{self, BufRead, Read},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawFd, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

use super::*;

/// The test's own bound on what it waits for, never a limit of the code.
const BOUND: Duration = Duration::from_secs(10);

/// A named pipe the programs under test and what they start hold open, as
/// fd 3: each writes one line when it has started its helper. The test
/// holds a write end of its own until it waits for the end, so the pipe
/// ends only once every holder has exited, whatever reaps it after: a
/// process's ends close as it exits, before it is a zombie. A barrier, not
/// a sleep.
struct Barrier {
    path: PathBuf,
    lines: mpsc::Receiver<Option<String>>,
    holder: Option<std::fs::File>,
}

impl Barrier {
    fn new(dir: &Path) -> io::Result<Self> {
        let path = dir.join("barrier");
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `c_path` is a valid C string.
        if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)?;
        let holder = std::fs::OpenOptions::new().write(true).open(&path)?;
        let fd = reader.as_raw_fd();
        // SAFETY: `fd` is `reader`'s, open for the calls.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in io::BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                if sender.send(Some(line)).is_err() {
                    return;
                }
            }
            let _ = sender.send(None);
        });
        Ok(Self {
            path,
            lines,
            holder: Some(holder),
        })
    }

    /// Waits for `count` programs to have started their helpers.
    fn started(&self, count: usize) -> bool {
        (0..count).all(|_| matches!(self.lines.recv_timeout(BOUND), Ok(Some(_))))
    }

    /// Lets go of the test's own end and waits for every holder to have
    /// exited.
    fn all_exited(&mut self) -> bool {
        self.rest().is_some()
    }

    /// Lets go of the test's own end and waits for every holder to have
    /// exited: every line said since the last one read, or `None` past the
    /// test's bound.
    fn rest(&mut self) -> Option<Vec<String>> {
        self.holder = None;
        let mut said = Vec::new();
        loop {
            match self.lines.recv_timeout(BOUND) {
                Ok(Some(line)) => said.push(line),
                Ok(None) => return Some(said),
                Err(_) => return None,
            }
        }
    }
}

/// `ps`'s state for `pid`: empty once it is gone and reaped.
/// `pid`'s state as ps prints it, empty when no process has that id: a ps
/// that cannot run fails the test, not reads as a process gone.
fn state(pid: i32) -> String {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("running ps");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn pid_in(path: &Path) -> i32 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// A named pipe only the test holds open for writing (close-on-exec, read
/// and write, so opening it never waits): a helper that reads it
/// (`cat < "$HOLD"`, an external program, so no copy of its other fds
/// is kept around it) runs until the test lets go of the tether, and
/// then exits by itself at its end. So the test never signals a pid it
/// saved, which by then could be another process's.
struct Tether {
    path: PathBuf,
    held: Option<std::fs::File>,
    dir: Option<tempfile::TempDir>,
}

impl Tether {
    fn new() -> io::Result<Self> {
        // Removed with the tether, or on any failure here.
        let dir = tempfile::tempdir()?;
        let path = dir.path().to_owned();
        Self::made_in(&path, Some(dir))
    }

    /// A tether whose pipe is in `dir`, which its caller owns and removes:
    /// for a process the test may kill, whose own drops never run.
    fn new_in(dir: &Path) -> io::Result<Self> {
        Self::made_in(dir, None)
    }

    fn made_in(dir: &Path, owned: Option<tempfile::TempDir>) -> io::Result<Self> {
        let path = dir.join("tether");
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `c_path` is a valid C string.
        if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        Ok(Self {
            path,
            held: Some(held),
            dir: owned,
        })
    }

    /// Its path, for a program's `HOLD`.
    fn fd(&self) -> &Path {
        &self.path
    }
}

impl Drop for Tether {
    /// In this order: the pipe is unlinked while its writer is still open,
    /// so a reader that opened it gets its end once the writer closes, and
    /// one that comes after finds no pipe (`ENOENT`). Closed first, the
    /// writer would leave a moment in which a reader opening the pipe waits
    /// for good for a writer nothing will open. Then the directory goes.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        drop(self.held.take());
        drop(self.dir.take());
    }
}

/// A tether's pipe never outlives its writer: a reader that keeps opening
/// it as the tether is dropped gets its end or finds no pipe, and never
/// waits for good on a pipe nothing will write to. Many rounds, so a reader
/// opens in every moment of the drop.
#[test]
fn a_dropped_tether_leaves_no_reader_waiting() -> io::Result<()> {
    for round in 0..200 {
        let tether = Tether::new()?;
        let path = tether.fd().to_path_buf();
        let (opened, first) = mpsc::channel();
        let (sender, ended) = mpsc::channel();
        std::thread::spawn(move || {
            let mut said = false;
            while let Ok(mut pipe) = std::fs::File::open(&path) {
                if !said {
                    let _ = opened.send(());
                    said = true;
                }
                let _ = pipe.read_to_end(&mut Vec::new());
            }
            let _ = sender.send(());
        });
        assert!(
            first.recv_timeout(BOUND).is_ok(),
            "round {round}: the reader never opened the pipe"
        );
        drop(tether);
        assert!(
            ended.recv_timeout(BOUND).is_ok(),
            "round {round}: a reader waited on the dropped tether's pipe"
        );
    }
    Ok(())
}

/// After a tether is dropped, a reader that comes to its pipe finds none
/// (`ENOENT`) at once, rather than waiting for a writer.
#[test]
fn a_late_reader_of_a_dropped_tether_finds_no_pipe() -> io::Result<()> {
    let tether = Tether::new()?;
    let path = tether.fd().to_path_buf();
    drop(tether);
    let (sender, opened) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(std::fs::File::open(&path).map(drop));
    });
    let opened = opened
        .recv_timeout(BOUND)
        .expect("the late reader waited on the dropped tether's pipe");
    assert_eq!(
        opened.map_err(|error| error.kind()),
        Err(io::ErrorKind::NotFound)
    );
    Ok(())
}

/// A program on the barrier that starts a helper, which lets go of the
/// program's output and outlives it until the test lets go of `tether`,
/// records both pids, and then `end`s: `echo done` to exit, `wait` to hang.
fn program(dir: &Path, barrier: &Barrier, tether: &Tether, end: &str) -> Grouped {
    let mut command = Grouped::new("/bin/sh");
    // The signals a test sends it, at their defaults, whatever the runner
    // left them at (`default_interrupts`).
    default_interrupts(command.as_std_mut());
    command
        .arg("-c")
        .arg(format!(
            "exec 3>\"$BARRIER\"\ncat < \"$HOLD\" >/dev/null 2>&1 &\necho $! > \"$DIR/helper\"\necho $$ > \"$DIR/leader\"\necho started >&3\nexec 3>&-\n{end}"
        ))
        .env("BARRIER", &barrier.path)
        .env("HOLD", tether.fd())
        .env("DIR", dir);
    command
}

/// The same program, but its helper holds its stdout open.
fn holding_program(dir: &Path, barrier: &Barrier, tether: &Tether) -> Grouped {
    let mut command = Grouped::new("/bin/sh");
    default_interrupts(command.as_std_mut());
    command
        .arg("-c")
        .arg("exec 3>\"$BARRIER\"\ncat < \"$HOLD\" &\necho $! > \"$DIR/helper\"\necho $$ > \"$DIR/leader\"\necho started >&3\nexec 3>&-\nwait")
        .env("BARRIER", &barrier.path)
        .env("HOLD", tether.fd())
        .env("DIR", dir);
    command
}

#[derive(Clone, Copy, Debug)]
enum Way {
    Blocking,
    Awaited,
}

async fn run(
    command: &mut Grouped,
    path: Way,
    limit: Option<Duration>,
    leftovers: Leftovers,
) -> io::Result<Output> {
    match path {
        Way::Blocking => {
            let command = std::mem::replace(command, Grouped::new(""));
            tokio::task::spawn_blocking(move || {
                let mut command = command;
                command.output_blocking(limit, leftovers)
            })
            .await?
        }
        Way::Awaited => command.output(limit, leftovers).await,
    }
}

/// `Leftovers::Kill`: once the program has exited, what it left running
/// is ended, and the program itself is reaped.
#[tokio::test]
async fn kill_ends_what_a_finished_program_left_and_reaps_it() -> io::Result<()> {
    for path in [Way::Blocking, Way::Awaited] {
        let dir = tempfile::tempdir()?;
        let mut barrier = Barrier::new(dir.path())?;
        let tether = Tether::new()?;
        let output = run(
            &mut program(dir.path(), &barrier, &tether, "echo done"),
            path,
            None,
            Leftovers::Kill,
        )
        .await?;
        let leader = state(pid_in(&dir.path().join("leader")));
        let exited = barrier.all_exited();
        assert_eq!(output.stdout, b"done\n", "{path:?}");
        assert!(output.status.success(), "{path:?}");
        assert!(exited, "{path:?}: the helper outlived its program");
        assert!(
            leader.is_empty(),
            "{path:?}: the program is unreaped: {leader}"
        );
    }
    Ok(())
}

/// `Leftovers::Keep`: what a program that exited by itself started keeps
/// running, as from a terminal; the program itself is reaped.
#[tokio::test]
async fn keep_leaves_what_a_finished_program_started_running() -> io::Result<()> {
    for path in [Way::Blocking, Way::Awaited] {
        let dir = tempfile::tempdir()?;
        let barrier = Barrier::new(dir.path())?;
        let tether = Tether::new()?;
        let output = run(
            &mut program(dir.path(), &barrier, &tether, "echo done"),
            path,
            None,
            Leftovers::Keep,
        )
        .await?;
        let helper = pid_in(&dir.path().join("helper"));
        let (helper_state, leader) = (state(helper), state(pid_in(&dir.path().join("leader"))));
        assert!(output.status.success(), "{path:?}");
        assert!(
            !helper_state.is_empty() && !helper_state.starts_with('Z'),
            "{path:?}: the helper was ended: {helper_state:?}"
        );
        assert!(
            leader.is_empty(),
            "{path:?}: the program is unreaped: {leader}"
        );
    }
    Ok(())
}

/// Past its limit, a program whose helper holds its stdout open is ended
/// with its whole group, for `Leftovers::Keep` too, as it was never reaped,
/// and the error says it timed out.
#[tokio::test]
async fn past_its_limit_a_program_ends_with_its_group() -> io::Result<()> {
    for path in [Way::Blocking, Way::Awaited] {
        let dir = tempfile::tempdir()?;
        let mut barrier = Barrier::new(dir.path())?;
        let tether = Tether::new()?;
        // The test's own bound on a program that never ends by itself.
        let limit = Some(Duration::from_millis(500));
        let result = run(
            &mut holding_program(dir.path(), &barrier, &tether),
            path,
            limit,
            Leftovers::Keep,
        )
        .await;
        let exited = barrier.all_exited();
        let error = result.expect_err("it ran past its limit");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{path:?}");
        assert!(exited, "{path:?}: the group outlived the limit");
    }
    Ok(())
}

/// A group whose end is slow, its kills held as a member slow to die would
/// hold them, holds up only its own owner: its kills hold no lock of the
/// registry's, so other programs start and are reaped meanwhile.
#[test]
fn a_slow_group_end_holds_up_only_its_owner() -> io::Result<()> {
    let mut slow = Grouped::new("sleep");
    slow.arg("300");
    let owned = slow.spawn_owned(Leftovers::Keep)?;
    let group = owned.group;
    crate::hold_kills(group);
    let dropping = std::thread::spawn(move || drop(owned));
    let held = crate::kills_held(BOUND);
    let other = if held {
        let (sender, done) = mpsc::channel();
        std::thread::spawn(move || {
            let mut other = Grouped::new("true");
            let ran = other
                .output_blocking(None, Leftovers::Kill)
                .map(|output| output.status.success());
            let _ = sender.send(ran);
        });
        done.recv_timeout(BOUND).ok()
    } else {
        None
    };
    crate::let_go_kills();
    let ended = dropping.join().is_ok();
    assert!(held, "the slow group's kills never began");
    assert!(
        matches!(other, Some(Ok(true))),
        "another program waited on the slow group's end: {other:?}"
    );
    assert!(ended, "the slow group's end failed");
    assert!(state(group).is_empty(), "the slow group outlived its end");
    Ok(())
}

/// A piped stdin nothing writes to is closed before the wait, so a program
/// reading it to its end exits: the wait for its exit never holds it open.
#[tokio::test]
async fn a_piped_stdin_is_closed_before_the_wait() -> io::Result<()> {
    for path in [Way::Blocking, Way::Awaited] {
        for leftovers in [Leftovers::Keep, Leftovers::Kill] {
            let mut command = Grouped::new("cat");
            command.stdin(Stdio::piped());
            // The test's own bound: `cat` ends at once on its stdin's end.
            let output = run(&mut command, path, Some(BOUND), leftovers).await?;
            assert!(output.status.success(), "{path:?} {leftovers:?}");
            assert!(output.stdout.is_empty(), "{path:?} {leftovers:?}");
        }
    }
    Ok(())
}

/// When a thread a blocking run needs cannot start, the run fails rather
/// than panics, and the program's whole group is ended and the program
/// reaped, as for any run given up on.
#[test]
fn a_thread_that_cannot_start_ends_the_group() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut barrier = Barrier::new(dir.path())?;
    let tether = Tether::new()?;
    let mut command = holding_program(dir.path(), &barrier, &tether);
    // The program is started before its pipes' threads are; held up, it
    // has started its helper by the time the run gives up.
    command.output_stdio();
    let mut owned = command.spawn_owned(Leftovers::Keep)?;
    assert!(barrier.started(1), "the program started its helper");
    drop(owned.child().stdout.take());
    drop(owned);
    let exited = barrier.all_exited();
    assert!(exited, "the group outlived the owner given up on");

    let dir = tempfile::tempdir()?;
    let mut barrier = Barrier::new(dir.path())?;
    let tether = Tether::new()?;
    let mut command = holding_program(dir.path(), &barrier, &tether);
    NO_THREADS.with(|no| no.set(true));
    let result = command.output_blocking(None, Leftovers::Keep);
    NO_THREADS.with(|no| no.set(false));
    let exited = barrier.all_exited();
    let leader = state(pid_in(&dir.path().join("leader")));
    assert!(result.is_err(), "the run failed");
    assert!(exited, "the group outlived the failed run");
    assert!(leader.is_empty(), "the program is unreaped: {leader}");
    Ok(())
}

/// An awaited run dropped before its program ends, as a cancelled task
/// is, ends the program's whole group.
#[tokio::test]
async fn a_dropped_run_ends_its_group() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let barrier = Barrier::new(dir.path())?;
    let tether = Tether::new()?;
    let mut command = holding_program(dir.path(), &barrier, &tether);
    let run = tokio::spawn(async move { command.output(None, Leftovers::Keep).await });
    let started = tokio::task::spawn_blocking(move || {
        let started = barrier.started(1);
        (barrier, started)
    })
    .await?;
    let (mut barrier, started) = started;
    run.abort();
    let _ = run.await;
    let exited = barrier.all_exited();
    assert!(started, "the program started its helper");
    assert!(exited, "the group outlived the dropped run");
    Ok(())
}

/// A reaped program's group leaves the registry of live groups.
#[test]
fn a_reaped_group_leaves_the_registry() -> io::Result<()> {
    let mut command = Grouped::new("true");
    command.output_stdio();
    let owned = command.spawn_owned(Leftovers::Keep)?;
    let group = owned.group;
    assert!(live().contains(group));
    owned.wait_exited()?;
    owned.reap()?;
    assert!(!live().contains(group));
    Ok(())
}

/// The `Leftovers::Shared` tests, one at a time: `kill_shared_leaders`
/// reaches every shared leader in this process.
static SHARED: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Waits, up to the test's own bound, for `group` to leave the registry:
/// its leader reaped.
fn left_the_registry(group: i32) -> bool {
    let deadline = std::time::Instant::now() + BOUND;
    while std::time::Instant::now() < deadline {
        if !live().contains(group) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// Running, not a zombie.
fn runs(pid: i32) -> bool {
    let state = state(pid);
    !state.is_empty() && !state.starts_with('Z')
}

/// `program`, which first lets every SIGTERM go by.
fn deaf_program(dir: &Path, barrier: &Barrier, tether: &Tether) -> Grouped {
    let mut command = Grouped::new("/bin/sh");
    default_interrupts(command.as_std_mut());
    command
        .arg("-c")
        .arg("trap '' TERM\nexec 3>\"$BARRIER\"\ncat < \"$HOLD\" >/dev/null 2>&1 &\necho $! > \"$DIR/helper\"\necho started >&3\nexec 3>&-\nwait")
        .env("BARRIER", &barrier.path)
        .env("HOLD", tether.fd())
        .env("DIR", dir);
    command
}

/// A `Leftovers::Shared` program its owner gives up on, either kind of
/// owner, dropped, gets SIGTERM, its leader alone: what it started, which
/// may serve others, runs on, and the leader, once it exits, is reaped on a
/// thread of its own.
#[tokio::test]
async fn a_shared_program_given_up_on_is_asked_alone_to_stop_and_reaped() -> io::Result<()> {
    let _one = SHARED.lock().await;
    for way in [Way::Blocking, Way::Awaited] {
        let dir = tempfile::tempdir()?;
        let barrier = Barrier::new(dir.path())?;
        let tether = Tether::new()?;
        let mut command = program(dir.path(), &barrier, &tether, "wait");
        let group = match way {
            Way::Blocking => {
                let owned = command.spawn_owned(Leftovers::Shared)?;
                assert!(barrier.started(1), "{way:?}: it never started");
                owned.group
            }
            Way::Awaited => {
                let child = command.spawn(Leftovers::Shared)?;
                assert!(barrier.started(1), "{way:?}: it never started");
                child.group.expect("a started child leads its group")
            }
        };
        // Both owners were dropped as the arms above ended.
        assert!(
            left_the_registry(group),
            "{way:?}: its leader was never reaped"
        );
        assert!(
            state(group).is_empty(),
            "{way:?}: its leader is left: {}",
            state(group)
        );
        let helper = pid_in(&dir.path().join("helper"));
        assert!(
            runs(helper),
            "{way:?}: what it started was ended: {}",
            state(helper)
        );
    }
    Ok(())
}

/// A `Leftovers::Shared` leader that lets the SIGTERM go by runs on, given
/// up on, until `kill_shared_leaders`, which the daemon's process ends with,
/// kills it, the leader alone; it is reaped then, and what it started runs
/// on. It calls the last kill in this shared test process, which reaches no
/// other test's shared program: those tests hold `SHARED` too.
#[test]
fn a_shared_leader_deaf_to_sigterm_is_killed_alone_at_the_end() -> io::Result<()> {
    let _one = SHARED.blocking_lock();
    let dir = tempfile::tempdir()?;
    let barrier = Barrier::new(dir.path())?;
    let tether = Tether::new()?;
    let owned = deaf_program(dir.path(), &barrier, &tether).spawn_owned(Leftovers::Shared)?;
    assert!(barrier.started(1), "it never started");
    let group = owned.group;
    // The drop sends its SIGTERM before it returns, and an ignored signal
    // is dropped as it is sent.
    drop(owned);
    assert!(
        runs(group),
        "it ended on the SIGTERM it ignores: {}",
        state(group)
    );
    assert!(live().contains(group), "it was reaped while it runs");
    kill_shared_leaders();
    assert!(
        left_the_registry(group),
        "the killed leader was never reaped"
    );
    let helper = pid_in(&dir.path().join("helper"));
    assert!(runs(helper), "what it started was ended: {}", state(helper));
    Ok(())
}

/// A `Leftovers::Shared` group's signal (`GroupSignal`, and with it the stop
/// the daemon passes on) and its awaited end reach its leader alone.
#[tokio::test]
async fn a_shared_groups_signal_and_end_reach_its_leader_alone() -> io::Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let _one = SHARED.lock().await;
    for end in [false, true] {
        let dir = tempfile::tempdir()?;
        let barrier = Barrier::new(dir.path())?;
        let tether = Tether::new()?;
        let mut child = program(dir.path(), &barrier, &tether, "wait").spawn(Leftovers::Shared)?;
        assert!(barrier.started(1), "it never started");
        let group = child.group.expect("a started child leads its group");
        let status = if end {
            child.end().await?.expect("it was unreaped")
        } else {
            child.signaller().send(libc::SIGTERM);
            child.wait().await?
        };
        assert_eq!(
            status.signal(),
            Some(libc::SIGTERM),
            "end {end}: {status:?}"
        );
        assert!(!live().contains(group), "end {end}: it is still registered");
        let helper = pid_in(&dir.path().join("helper"));
        assert!(
            runs(helper),
            "end {end}: what it started was ended: {}",
            state(helper)
        );
    }
    Ok(())
}

/// This test binary, to run one of its tests again as a command of its own,
/// with SIGINT, SIGTERM and SIGHUP at their defaults whatever the runner
/// left them at (`default_interrupts`). A test's own hooks, added after,
/// run after that one.
fn this_test_binary() -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    default_interrupts(&mut command);
    Ok(command)
}

const FORWARDED: &str = "RIVER_PILOT_PROCESS_TEST_FORWARDED";

/// The shell for a program under test that traps SIGINT and then waits:
/// `dash` where there is one (Debian's and Ubuntu's `/bin/sh`, and macOS has
/// shipped it since 10.15), else `/bin/sh`. Its `wait` must end on a trapped
/// SIGINT that came just before it started, as POSIX asks. dash's does: it
/// looks for a pending signal with signals blocked, and waits in
/// `sigsuspend`. bash 3.2's, which is macOS's `/bin/sh`, does not: its trap
/// handler only marks the signal pending until `wait` has begun, and `wait`
/// then blocks in `waitpid` for the child, here a helper that ends only once
/// the test lets go of it, after the test's bound. A test that sends the
/// interrupt as soon as the program says it started can land it there.
fn trapping_shell() -> &'static str {
    if Path::new("/bin/dash").exists() {
        "/bin/dash"
    } else {
        "/bin/sh"
    }
}

/// The program a foreground command runs in `interrupted`: it holds a lock
/// file, as a git holds `index.lock`, and records each SIGINT it gets on the
/// barrier. `on_interrupt` is its trap: a git's cleanup, or nothing.
fn interruptible(dir: &Path, on_interrupt: &str) -> Grouped {
    let mut command = Grouped::new(trapping_shell());
    command
        .arg("-c")
        .arg(format!(
            "exec 3>\"$BARRIER\"\n: > \"$DIR/index.lock\"\ntrap 'echo interrupted >&3; {on_interrupt}' INT\ncat < \"$HOLD\" 3>&- >/dev/null 2>&1 &\nsleeper=$!\necho $sleeper > \"$DIR/helper\"\necho $$ > \"$DIR/leader\"\necho started >&3\nwait $sleeper\nwhile [ $? -gt 128 ]; do wait $sleeper; done"
        ))
        .env("BARRIER", dir.join("barrier"))
        .env("DIR", dir);
    command.output_stdio();
    command
}

/// Runs this test binary's test `name` as a foreground command that
/// forwards interrupts, with `dir` for its program, and sends it SIGINT once
/// the program started, then again for each of `again` once the program
/// said it got the one before. The command is reaped only after the last
/// signal the test sends it, so none can reach another process that took
/// its id. Its exit status, if it ended within the test's bound, whether the
/// program said what was asked of it while the command still ran, and
/// whether the program's group was gone by the end.
fn interrupted(
    name: &str,
    dir: &Path,
    tether: &Tether,
    again: usize,
) -> io::Result<(Option<std::process::ExitStatus>, bool, bool)> {
    interrupted_with(name, dir, tether, again, &[])
}

/// `interrupted`, with `env` set for the command too.
fn interrupted_with(
    name: &str,
    dir: &Path,
    tether: &Tether,
    again: usize,
    env: &[(&str, &str)],
) -> io::Result<(Option<std::process::ExitStatus>, bool, bool)> {
    let mut barrier = Barrier::new(dir)?;
    let mut foreground = this_test_binary()?
        .args(["--exact", name, "--nocapture"])
        .env(FORWARDED, dir)
        .env("HOLD", tether.fd())
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .spawn()?;
    let pid = i32::try_from(foreground.id()).map_err(io::Error::other)?;
    // Its end, seen without reaping it: until the reap below, `pid` is its.
    let (sender, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(exited_unreaped(pid, true));
    });
    let signal = |signal| {
        // SAFETY: `pid` is this test's own child, unreaped until the end.
        unsafe {
            libc::kill(pid, signal);
        }
    };
    let mut said = barrier.started(1);
    signal(libc::SIGINT);
    for _ in 0..again {
        said &= barrier.started(1);
        said &= matches!(ended.try_recv(), Err(mpsc::TryRecvError::Empty));
        signal(libc::SIGINT);
    }
    let finished = ended.recv_timeout(BOUND).is_ok();
    if !finished {
        signal(libc::SIGKILL);
        // Its end seen, the reap below is the only one.
        let _ = ended.recv();
    }
    let status = foreground.wait()?;
    let exited = barrier.all_exited();
    Ok((finished.then_some(status), said, exited))
}

/// The command under test in `interrupted`: forwards interrupts, runs the
/// program to its end, and returns as a command would once its git is done.
/// Interrupted, it ends by the signal all the same (`Forwarding`).
fn foreground(dir: &Path, on_interrupt: &str) -> io::Result<()> {
    let _forwarding = forward_interrupts()?;
    let owned = interruptible(dir, on_interrupt).spawn_owned(Leftovers::Keep)?;
    owned.wait_exited()?;
    owned.reap()?;
    Ok(())
}

/// A foreground command's Ctrl-C reaches the program it runs as Ctrl-C, as
/// it did when they shared a process group: the program cleans up (here,
/// as a git removes its `index.lock`) and exits, and then the command ends
/// by SIGINT.
#[test]
fn a_foreground_interrupt_reaches_the_program_which_cleans_up() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED) {
        return foreground(Path::new(&dir), "rm -f \"$DIR/index.lock\"; exit 130");
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let (status, started, exited) = interrupted(
        "process_tests::a_foreground_interrupt_reaches_the_program_which_cleans_up",
        dir.path(),
        &tether,
        0,
    )?;
    assert!(started, "the program started");
    let status = status.expect("the interrupted command ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(exited, "the program outlived the interrupted command");
    assert!(
        !dir.path().join("index.lock").exists(),
        "the program got no SIGINT to clean up on"
    );
    Ok(())
}

/// The command under test in `a_signal_ignored_from_the_start_stays_ignored`:
/// forwards interrupts, says which of SIGHUP and SIGINT it then ignores and
/// catches, and runs the program to its end.
fn ignoring_foreground(dir: &Path) -> io::Result<()> {
    let _forwarding = forward_interrupts()?;
    let caught = |signal| -> io::Result<bool> {
        // SAFETY: an all-zero `sigaction` is a valid value to fill in.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null new action only reads the current one.
        if unsafe { libc::sigaction(signal, std::ptr::null(), &mut current) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(current.sa_sigaction != libc::SIG_IGN && current.sa_sigaction != libc::SIG_DFL)
    };
    std::fs::write(
        dir.join("dispositions"),
        format!(
            "hup-ignored={} int-caught={}",
            ignored(libc::SIGHUP)?,
            caught(libc::SIGINT)?
        ),
    )?;
    let owned = interruptible(dir, "exit 130").spawn_owned(Leftovers::Keep)?;
    owned.wait_exited()?;
    owned.reap()?;
    Ok(())
}

/// A signal a command started with ignored stays ignored once it forwards
/// interrupts, as under `nohup`, which ignores SIGHUP so its command
/// outlives the terminal: a SIGHUP does not end the command, and its
/// program, which inherits SIGHUP ignored, never gets it either. The
/// signals it did not start ignoring it still passes on: a SIGINT after it
/// reaches the program, and the command ends by it.
#[test]
fn a_signal_ignored_from_the_start_stays_ignored() -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    if let Some(dir) = std::env::var_os(FORWARDED) {
        return ignoring_foreground(Path::new(&dir));
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let mut barrier = Barrier::new(dir.path())?;
    let mut command = this_test_binary()?;
    command
        .args([
            "--exact",
            "process_tests::a_signal_ignored_from_the_start_stays_ignored",
            "--nocapture",
        ])
        .env(FORWARDED, dir.path())
        .env("HOLD", tether.fd())
        .stdin(Stdio::null());
    // SAFETY: the hook runs in the child between fork and exec and calls
    // only signal(2), which is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGHUP, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut foreground = command.spawn()?;
    let pid = i32::try_from(foreground.id()).map_err(io::Error::other)?;
    // Its end, seen without reaping it: until the reap below, `pid` is its.
    let (sender, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(exited_unreaped(pid, true));
    });
    let signal = |signal| {
        // SAFETY: `pid` is this test's own child, unreaped until the end.
        unsafe {
            libc::kill(pid, signal);
        }
    };
    let started = barrier.started(1);
    let dispositions = std::fs::read_to_string(dir.path().join("dispositions")).unwrap_or_default();
    signal(libc::SIGHUP);
    signal(libc::SIGINT);
    // The program says it got the SIGINT.
    let interrupted = barrier.started(1);
    let finished = ended.recv_timeout(BOUND).is_ok();
    if !finished {
        signal(libc::SIGKILL);
        // Its end seen, the reap below is the only one.
        let _ = ended.recv();
    }
    let status = foreground.wait()?;
    let exited = barrier.all_exited();
    assert!(started, "the program started");
    assert_eq!(
        dispositions, "hup-ignored=true int-caught=true",
        "forwarding caught a signal ignored from the start, or missed one it must pass on"
    );
    assert!(interrupted, "the SIGINT never reached the program");
    assert!(finished, "the command outlived the SIGINT");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(exited, "the program outlived the command");
    Ok(())
}

/// The command under test in
/// `a_forwarded_interrupt_reaches_a_shared_programs_leader_alone`: as
/// `foreground`, its program run as one whose leftovers may serve others,
/// and its helper one that a SIGINT ends. A shell's background job starts
/// with SIGINT ignored, which no shell it starts can undo, so the helper is
/// a `perl` that sets it back and writes its own pid, and only then says
/// it started: the interrupt comes after both.
fn shared_foreground(dir: &Path) -> io::Result<()> {
    let _forwarding = forward_interrupts()?;
    let mut program = Grouped::new(trapping_shell());
    program
        .arg("-c")
        .arg("exec 3>\"$BARRIER\"\ntrap 'echo interrupted >&3; exit 130' INT\nperl -e '$SIG{INT} = \"DEFAULT\"; open(my $p, \">\", \"$ENV{DIR}/helper\") or die; print $p \"$$\\n\"; close $p; open(my $b, \">\", $ENV{BARRIER}) or die; print $b \"started\\n\"; close $b; open(my $h, \"<\", $ENV{HOLD}) or die; 1 while <$h>' 3>&- >/dev/null 2>&1 &\nsleeper=$!\nwait $sleeper\nwhile [ $? -gt 128 ]; do wait $sleeper; done")
        .env("BARRIER", dir.join("barrier"))
        .env("DIR", dir);
    program.output_stdio();
    let owned = program.spawn_owned(Leftovers::Shared)?;
    owned.wait_exited()?;
    owned.reap()?;
    Ok(())
}

/// An interrupt a command passes on reaches the leader alone of a program
/// whose leftovers may serve others (`Leftovers::Shared`): the program ends
/// by it, and the command by it after, but what the program started, in its
/// group, gets no interrupt and is not ended with the group: it runs on.
#[test]
fn a_forwarded_interrupt_reaches_a_shared_programs_leader_alone() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED) {
        return shared_foreground(Path::new(&dir));
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let (status, started, exited) = interrupted(
        "process_tests::a_forwarded_interrupt_reaches_a_shared_programs_leader_alone",
        dir.path(),
        &tether,
        0,
    )?;
    let helper = pid_in(&dir.path().join("helper"));
    let helper_ran_on = runs(helper);
    // Its end: the helper reads the tether until it goes.
    drop(tether);
    assert!(started, "the program started");
    let status = status.expect("the interrupted command ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(exited, "the program outlived the interrupted command");
    assert!(
        helper_ran_on,
        "the interrupt, or the command's end, reached what the program started"
    );
    Ok(())
}

const NO_THREAD: &str = "RIVER_PILOT_PROCESS_TEST_SHARED_NO_THREAD";

/// A program whose leftovers may serve others, given up on with no thread
/// to spare to wait for its exit (`end_shared`), is not waited for on the
/// caller's thread, blocking (`Owned`) or awaited (`GroupChild`): the drop
/// returns once its SIGTERM is sent, and a leader that lets that go by is
/// left registered and unreaped, its id its own, until the last kill
/// (`kill_shared_leaders`) ends it, its leader alone. Its own process, which
/// keeps what is left registered.
#[test]
fn a_shared_program_given_up_on_with_no_thread_to_spare_is_left_for_the_last_kill() -> io::Result<()>
{
    if let Some(dir) = std::env::var_os(NO_THREAD) {
        let dir = PathBuf::from(dir);
        let mut left = Vec::new();
        for way in [Way::Blocking, Way::Awaited] {
            let sub = dir.join(format!("{way:?}"));
            std::fs::create_dir(&sub)?;
            // A tether for each way's helper, held until that way's last
            // look: on macOS, once a named pipe's last writer
            // closes, only the first read waiting on it is sure to see its
            // end (the kernel clears the end once a read has returned it),
            // so a second process reading the same pipe can wait for good.
            let tether = Tether::new_in(&sub)?;
            let barrier = Barrier::new(&sub)?;
            let group = match way {
                Way::Blocking => {
                    let owned =
                        deaf_program(&sub, &barrier, &tether).spawn_owned(Leftovers::Shared)?;
                    assert!(barrier.started(1), "{way:?}: it never started");
                    let group = owned.group;
                    NO_THREADS.with(|no| no.set(true));
                    drop(owned);
                    NO_THREADS.with(|no| no.set(false));
                    group
                }
                Way::Awaited => tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(async {
                        let child =
                            deaf_program(&sub, &barrier, &tether).spawn(Leftovers::Shared)?;
                        assert!(barrier.started(1), "{way:?}: it never started");
                        let group = child.group.expect("a started child leads its group");
                        NO_THREADS.with(|no| no.set(true));
                        drop(child);
                        NO_THREADS.with(|no| no.set(false));
                        io::Result::Ok(group)
                    })?,
            };
            assert!(runs(group), "{way:?}: it ended on the SIGTERM it ignores");
            assert!(live().contains(group), "{way:?}: it was reaped");
            left.push((way, group, pid_in(&sub.join("helper")), tether));
        }
        kill_shared_leaders();
        for (way, group, helper, tether) in left {
            let started = Instant::now();
            // Its id stays its own: killed, it is left unreaped, a zombie,
            // and registered, never reaped behind the registry. Each look
            // reads its state once, so a reap is told as one at once.
            loop {
                let now = state(group);
                assert!(!now.is_empty(), "{way:?}: it was reaped, not left a zombie");
                if now.starts_with('Z') {
                    break;
                }
                assert!(
                    started.elapsed() < BOUND,
                    "{way:?}: the last kill missed it: {now:?}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(live().contains(group), "{way:?}: it left the registry");
            assert!(runs(helper), "{way:?}: what it started was ended");
            drop(tether);
        }
        return Ok(());
    }
    // The tether's directory is this process's, so it goes even if the
    // child is killed below.
    let dir = tempfile::tempdir()?;
    let mut child = this_test_binary()?
        .args([
            "--exact",
            "process_tests::a_shared_program_given_up_on_with_no_thread_to_spare_is_left_for_the_last_kill",
            "--nocapture",
        ])
        .env(NO_THREAD, dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // A drop that waits for a leader deaf to its SIGTERM never returns,
    // until the child is killed here. Twice the child's own bound, so a
    // failure the child sees itself (the last kill missing a leader) reaches
    // this process as the child's own message.
    let started = Instant::now();
    while child.try_wait()?.is_none() {
        if started.elapsed() > 2 * BOUND {
            let _ = child.kill();
            let output = child.wait_with_output()?;
            panic!(
                "a drop with no thread to spare waited for its program past {:?}:\n{}{}",
                2 * BOUND,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output()?;
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{said}");
    // It ran the test, not nothing under a name that no longer matches.
    assert!(said.contains("1 passed"), "{said}");
    Ok(())
}

/// A program that does not end on Ctrl-C keeps its command waiting, and a
/// second Ctrl-C kills its group; the command then ends by the first
/// signal.
#[test]
fn a_second_foreground_interrupt_kills_the_live_groups() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED) {
        return foreground(Path::new(&dir), ":");
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let (status, said, exited) = interrupted(
        "process_tests::a_second_foreground_interrupt_kills_the_live_groups",
        dir.path(),
        &tether,
        1,
    )?;
    assert!(
        said,
        "the program started, got the first SIGINT, and its command still ran"
    );
    let status = status.expect("the twice interrupted command ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(exited, "the group outlived the second interrupt");
    assert!(
        dir.path().join("index.lock").exists(),
        "the program ignored SIGINT and was killed, so it never cleaned up"
    );
    Ok(())
}

const CLEANING: &str = "RIVER_PILOT_PROCESS_TEST_CLEANING";

/// What the program under test in `held_in_its_cleanup` does on SIGINT: it
/// waits for the test's `go` before it removes its lock file and exits.
const CLEANS_UP_ON_GO: &str = "read -r _ < \"$DIR/go\"; rm -f \"$DIR/index.lock\"; exit 130";

/// How `held_in_its_cleanup` saw the interrupted command end.
struct HeldInCleanup {
    /// Its status, if it ended within the test's bound.
    status: Option<std::process::ExitStatus>,
    /// Whether its program started and said it got the interrupt.
    interrupted: bool,
    /// Whether it ended while its program waited in its cleanup.
    early: bool,
    /// Whether its program's group was gone by the end.
    exited: bool,
}

/// Runs this test binary's test `name` as a foreground command that
/// forwards interrupts, with `flag` set, and interrupts it once its
/// program started. The program waits in its cleanup for the test's `go`
/// (`CLEANS_UP_ON_GO`), so the command cannot end yet; a moment to see it
/// would, should it not wait. Let go, the program cleans up.
fn held_in_its_cleanup(name: &str, dir: &Path, flag: &str) -> io::Result<HeldInCleanup> {
    let go = dir.join("go");
    let c_go = std::ffi::CString::new(go.as_os_str().as_bytes())?;
    // SAFETY: `c_go` is a valid C string.
    if unsafe { libc::mkfifo(c_go.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let tether = Tether::new()?;
    let mut barrier = Barrier::new(dir)?;
    let mut foreground = this_test_binary()?
        .args(["--exact", name, "--nocapture"])
        .env(FORWARDED, dir)
        .env(flag, "1")
        .env("HOLD", tether.fd())
        .stdin(Stdio::null())
        .spawn()?;
    let pid = i32::try_from(foreground.id()).map_err(io::Error::other)?;
    let (sender, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(exited_unreaped(pid, true));
    });
    let started = barrier.started(1);
    // SAFETY: `pid` is this test's own child, unreaped until the end.
    unsafe {
        libc::kill(pid, libc::SIGINT);
    }
    let interrupted = started && barrier.started(1);
    let early = ended.recv_timeout(Duration::from_millis(500)).is_ok();
    // Only a program in its cleanup opens `go` to read: with none, opening
    // it to write would wait for good, and a broken command would hang the
    // test rather than fail it.
    if interrupted {
        std::io::Write::write_all(
            &mut std::fs::OpenOptions::new().write(true).open(&go)?,
            b"go\n",
        )?;
    }
    let finished = early || ended.recv_timeout(BOUND).is_ok();
    if !finished {
        // SAFETY: as above: unreaped, its end not yet seen.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        let _ = ended.recv();
    }
    let status = foreground.wait()?;
    Ok(HeldInCleanup {
        status: finished.then_some(status),
        interrupted,
        early,
        exited: barrier.all_exited(),
    })
}

/// An interrupted command ends only once its program has finished cleaning
/// up: the program's trap waits for the test before it removes its lock
/// file, and meanwhile the command still runs; let go, the program cleans
/// up, and the command ends by SIGINT.
#[test]
fn an_interrupted_command_waits_for_its_program_to_clean_up() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED)
        && std::env::var_os(CLEANING).is_some()
    {
        return foreground(Path::new(&dir), CLEANS_UP_ON_GO);
    }
    let dir = tempfile::tempdir()?;
    let held = held_in_its_cleanup(
        "process_tests::an_interrupted_command_waits_for_its_program_to_clean_up",
        dir.path(),
        CLEANING,
    )?;
    assert!(held.interrupted, "the program got the interrupt");
    assert!(
        !held.early,
        "the command ended while its program was cleaning up"
    );
    let status = held.status.expect("the interrupted command never ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(held.exited, "the program outlived the interrupted command");
    assert!(
        !dir.path().join("index.lock").exists(),
        "the program never cleaned up"
    );
    Ok(())
}

const EXITING: &str = "RIVER_PILOT_PROCESS_TEST_EXITING";

/// A thread that ends an interrupted command with an exit code of its own
/// (`exit_unless_interrupted`), as the CLI's does once nothing reads its
/// output, ends it by the interrupt instead, once its program has cleaned
/// up: the thread cannot let go of the `Forwarding` the command holds.
#[test]
fn an_exit_from_another_thread_ends_an_interrupted_command_by_the_interrupt() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED)
        && std::env::var_os(EXITING).is_some()
    {
        std::thread::spawn(|| {
            // The test's own bound on what it waits for.
            let started = Instant::now();
            while !crate::interrupted() && started.elapsed() < BOUND {
                std::thread::sleep(Duration::from_millis(5));
            }
            exit_unless_interrupted(141);
        });
        return foreground(Path::new(&dir), CLEANS_UP_ON_GO);
    }
    let dir = tempfile::tempdir()?;
    let held = held_in_its_cleanup(
        "process_tests::an_exit_from_another_thread_ends_an_interrupted_command_by_the_interrupt",
        dir.path(),
        EXITING,
    )?;
    assert!(held.interrupted, "the program got the interrupt");
    let status = held.status.expect("the interrupted command never ended");
    assert!(
        !held.early,
        "the thread's exit ended the command while its program was cleaning up: {status:?}"
    );
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(held.exited, "the program outlived the interrupted command");
    assert!(
        !dir.path().join("index.lock").exists(),
        "the program never cleaned up"
    );
    Ok(())
}

const STARTING: &str = "RIVER_PILOT_PROCESS_TEST_STARTING";

/// The command under test in `a_start_after_an_interrupt_never_returns`:
/// its program ignores Ctrl-C, so the first interrupt leaves it running;
/// once the interrupt has been passed on, the command starts another
/// program, as a restore whose last git just ended would start its next.
/// It says on the barrier before the start and after it returns.
fn starting_foreground(dir: &Path) -> io::Result<()> {
    use std::io::Write;
    let _forwarding = forward_interrupts()?;
    let say = |line: &str| -> io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("barrier"))?
            .write_all(format!("{line}\n").as_bytes())
    };
    let owned = interruptible(dir, ":").spawn_owned(Leftovers::Keep)?;
    while !INTERRUPTED.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }
    say("starting")?;
    let mut next = Grouped::new("/bin/sh");
    next.args(["-c", "exit 0"]);
    let started = next.output_blocking(None, Leftovers::Kill);
    say(&format!("returned {}", started.is_ok()))?;
    drop(owned);
    Ok(())
}

/// Once an interrupt has been passed on, a start never returns to its
/// caller, neither with a program nor with an error the caller would go on
/// past: the command waits, and a second interrupt ends it by the first.
#[test]
fn a_start_after_an_interrupt_never_returns() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED)
        && std::env::var_os(STARTING).is_some()
    {
        return starting_foreground(Path::new(&dir));
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let mut barrier = Barrier::new(dir.path())?;
    let mut foreground = this_test_binary()?
        .args([
            "--exact",
            "process_tests::a_start_after_an_interrupt_never_returns",
            "--nocapture",
        ])
        .env(FORWARDED, dir.path())
        .env(STARTING, "1")
        .env("HOLD", tether.fd())
        .stdin(Stdio::null())
        .spawn()?;
    let pid = i32::try_from(foreground.id()).map_err(io::Error::other)?;
    let (sender, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(exited_unreaped(pid, true));
    });
    let signal = |signal| {
        // SAFETY: `pid` is this test's own child, unreaped until the end.
        unsafe {
            libc::kill(pid, signal);
        }
    };
    let started = barrier.started(1);
    signal(libc::SIGINT);
    // The program's "interrupted", and the command's "starting", in either
    // order.
    let lines: Vec<String> = (0..2)
        .filter_map(|_| barrier.lines.recv_timeout(BOUND).ok().flatten())
        .collect();
    // A moment for a start that returns to say so.
    let returned = matches!(
        barrier.lines.recv_timeout(Duration::from_millis(500)),
        Ok(Some(_))
    );
    let still = matches!(ended.try_recv(), Err(mpsc::TryRecvError::Empty));
    signal(libc::SIGINT);
    let finished = ended.recv_timeout(BOUND).is_ok();
    if !finished {
        signal(libc::SIGKILL);
        let _ = ended.recv();
    }
    let status = foreground.wait()?;
    let rest = barrier.rest();
    assert!(started, "the program started");
    assert!(
        lines.iter().any(|line| line == "starting"),
        "the command came to its start: {lines:?}"
    );
    assert!(!returned, "the start returned to its caller");
    assert!(still, "the command ended before the second interrupt");
    assert!(finished, "the twice interrupted command never ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert_eq!(rest, Some(Vec::new()), "the caller went on past its start");
    Ok(())
}

const KILLING: &str = "RIVER_PILOT_PROCESS_TEST_KILLING";

/// The command under test in `an_interrupted_kill_run_leaves_nothing_behind`:
/// runs a program with `Leftovers::Kill` whose helper ignores Ctrl-C and
/// holds the barrier, and the program exits on it.
fn killing_foreground(dir: &Path) -> io::Result<()> {
    let _forwarding = forward_interrupts()?;
    let mut command = Grouped::new(trapping_shell());
    command
        .arg("-c")
        .arg(
            "exec 3>\"$BARRIER\"\n(trap '' INT; exec cat < \"$HOLD\") </dev/null >/dev/null 2>&1 &\ntrap 'exit 130' INT\necho started >&3\nwait",
        )
        .env("BARRIER", dir.join("barrier"))
        .env("DIR", dir);
    command.output_stdio();
    let owned = command.spawn_owned(Leftovers::Kill)?;
    owned.wait_exited()?;
    owned.reap()?;
    Ok(())
}

/// An interrupted `Leftovers::Kill` run ends as an uninterrupted one does:
/// what its program left, a helper that ignores Ctrl-C, is killed with its
/// group, and the command ends by SIGINT.
#[test]
fn an_interrupted_kill_run_leaves_nothing_behind() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED)
        && std::env::var_os(KILLING).is_some()
    {
        return killing_foreground(Path::new(&dir));
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let (status, started, exited) = interrupted_with(
        "process_tests::an_interrupted_kill_run_leaves_nothing_behind",
        dir.path(),
        &tether,
        0,
        &[(KILLING, "1")],
    )?;
    assert!(started, "the program started");
    let status = status.expect("the interrupted command ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(
        exited,
        "the Kill run's helper outlived the interrupted command"
    );
    Ok(())
}

const HELD: &str = "RIVER_PILOT_PROCESS_TEST_HELD";

/// The command under test in `interrupted`, with the forwarder's thread held
/// at `hold` once it gets the interrupt, until something waits for the end:
/// once it has read the interrupt (`AfterRead`), or under the registry's
/// lock before it signals the groups (`BeforeSignal`). The command then
/// returns, its program still running and registered, so `Forwarding`'s
/// drop is what waits.
fn held_foreground(dir: &Path, hold: Hold) -> io::Result<()> {
    let _forwarding = forward_interrupts()?;
    *HOLD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = hold;
    let owned =
        interruptible(dir, "rm -f \"$DIR/index.lock\"; exit 130").spawn_owned(Leftovers::Keep)?;
    match hold {
        Hold::AfterRead => wait_seen(|seen| seen.read),
        _ => wait_seen(|seen| seen.holding),
    }
    // Left running, as a command that returns before its program ends
    // would; its group stays registered for the forwarder.
    std::mem::forget(owned);
    Ok(())
}

/// A command that returns after the handler recorded the interrupt but
/// before the forwarder's thread passed it on waits for the end: its
/// program still gets the interrupt and cleans up, and only then does the
/// command end by it.
#[test]
fn an_interrupt_ends_the_command_before_the_forwarder_passes_it_on() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED)
        && std::env::var_os(HELD).is_some()
    {
        return held_foreground(Path::new(&dir), Hold::AfterRead);
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let (status, started, exited) = interrupted_with(
        "process_tests::an_interrupt_ends_the_command_before_the_forwarder_passes_it_on",
        dir.path(),
        &tether,
        0,
        &[(HELD, "1")],
    )?;
    assert!(started, "the program started");
    let status = status.expect("the interrupted command ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(exited, "the program outlived the interrupted command");
    assert!(
        !dir.path().join("index.lock").exists(),
        "the program got no SIGINT to clean up on"
    );
    Ok(())
}

/// A command that returns while the forwarder's thread is passing the
/// interrupt on ends by it only once its groups got it and exited.
#[test]
fn a_command_that_returns_mid_forwarding_ends_after_its_groups_get_it() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(FORWARDED)
        && std::env::var_os(HELD).is_some()
    {
        return held_foreground(Path::new(&dir), Hold::BeforeSignal);
    }
    let dir = tempfile::tempdir()?;
    let tether = Tether::new()?;
    let (status, started, exited) = interrupted_with(
        "process_tests::a_command_that_returns_mid_forwarding_ends_after_its_groups_get_it",
        dir.path(),
        &tether,
        0,
        &[(HELD, "1")],
    )?;
    assert!(started, "the program started");
    let status = status.expect("the interrupted command ended");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    assert!(exited, "the program outlived the interrupted command");
    assert!(
        !dir.path().join("index.lock").exists(),
        "the command ended before its program got SIGINT"
    );
    Ok(())
}

const RAISED: &str = "RIVER_PILOT_PROCESS_TEST_RAISED";

/// A command that gets an interrupt and returns at once, before the
/// forwarder's thread can wake, ends by it: 300 rounds, a third each of
/// SIGINT, SIGTERM and SIGHUP.
#[test]
fn a_command_that_returns_as_it_is_interrupted_ends_by_the_signal() -> io::Result<()> {
    if let Some(signal) = std::env::var_os(RAISED) {
        let signal: libc::c_int = signal.to_string_lossy().parse().map_err(io::Error::other)?;
        let _forwarding = forward_interrupts()?;
        // SAFETY: raises a signal this process handles, on this thread,
        // whose handler runs before `raise` returns.
        unsafe {
            libc::raise(signal);
        }
        return Ok(());
    }
    for round in 0..300 {
        let signal = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP][round % 3];
        let status = this_test_binary()?
            .args([
                "--exact",
                "process_tests::a_command_that_returns_as_it_is_interrupted_ends_by_the_signal",
                "--nocapture",
            ])
            .env(RAISED, signal.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        assert_eq!(status.signal(), Some(signal), "round {round}: {status:?}");
    }
    Ok(())
}

const READING: &str = "RIVER_PILOT_PROCESS_TEST_READING";

/// How `reading_foreground` runs its program.
#[derive(Clone, Copy, Debug)]
enum Reading {
    /// `Owned`: waited for, reaped, then its output read.
    Owned,
    /// `GroupChild`: the same, awaited.
    Awaited,
    /// `output_blocking`, as a command runs one.
    Output,
}

/// The command under test in `an_interrupted_run_never_returns_to_its_caller`:
/// its program, a git failing on Ctrl-C, exits on it, leaving a helper that
/// ignores it holding the program's output open; the command runs it, and
/// once the run returns says so on the barrier and starts another program,
/// as a restore would go on to swap its store in. The program says it
/// started only once the helper ignores Ctrl-C: the helper writes a line to
/// `ready` after its trap, and the program reads it. A line, not an empty
/// open and close: macOS can lose the end of a FIFO whose writer opens and
/// closes it while its reader is still opening it, and the reader then waits
/// for good (15 of 200 runs under load); the line stays in the FIFO for the
/// reader whatever the order. The handshake is needed: macOS's `sh` ignores
/// SIGINT in a background job only once it runs, not from its fork.
fn reading_foreground(dir: &Path, reading: Reading) -> io::Result<()> {
    let _forwarding = forward_interrupts()?;
    let mut command = Grouped::new(trapping_shell());
    command
        .arg("-c")
        .arg(
            "exec 3>\"$BARRIER\"\nmkfifo \"$DIR/ready\"\n(trap '' INT; exec 4< \"$HOLD\"; echo ready > \"$DIR/ready\"; exec cat <&4 4<&-) 3>&- </dev/null 2>/dev/null &\necho $! > \"$DIR/kept\"\nread -r _ < \"$DIR/ready\"\ntrap 'exit 130' INT\necho started >&3\nwait",
        )
        .env("BARRIER", dir.join("barrier"))
        .env("DIR", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let ran: io::Result<Vec<u8>> = match reading {
        Reading::Output => command
            .output_blocking(None, Leftovers::Keep)
            .map(|output| output.stdout),
        Reading::Owned => (|| {
            let mut owned = command.spawn_owned(Leftovers::Keep)?;
            let mut stdout = owned.child().stdout.take().expect("piped stdout");
            owned.wait_exited()?;
            owned.reap()?;
            let mut output = Vec::new();
            stdout.read_to_end(&mut output)?;
            Ok(output)
        })(),
        Reading::Awaited => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            runtime.block_on(async {
                use tokio::io::AsyncReadExt;
                let mut child = command.spawn(Leftovers::Keep)?;
                let mut stdout = child.take_stdout().expect("piped stdout");
                child.wait().await?;
                let mut output = Vec::new();
                stdout.read_to_end(&mut output).await?;
                Ok(output)
            })
        }
    };
    // What the caller does next, failed run or not: it must never come to it.
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.join("barrier"))?
            .write_all(format!("returned {}\n", ran.is_ok()).as_bytes())?;
    }
    let mut next = Grouped::new("/bin/sh");
    next.args(["-c", "echo next >\"$1\"", "next"])
        .arg(dir.join("barrier"));
    let _ = next.output_blocking(None, Leftovers::Kill);
    Ok(())
}

/// A run interrupted by Ctrl-C never returns to its caller, failed or not,
/// on every path a command runs a program by: once its program exits on the
/// interrupt the command ends by it, even while a helper that ignores
/// Ctrl-C holds the program's output open. The helper, its group sent only
/// the first interrupt, is not killed.
#[test]
fn an_interrupted_run_never_returns_to_its_caller() -> io::Result<()> {
    if let (Some(dir), Some(reading)) = (std::env::var_os(FORWARDED), std::env::var_os(READING)) {
        let reading = match reading.to_string_lossy().as_ref() {
            "owned" => Reading::Owned,
            "awaited" => Reading::Awaited,
            _ => Reading::Output,
        };
        return reading_foreground(Path::new(&dir), reading);
    }
    for (reading, name) in [
        (Reading::Owned, "owned"),
        (Reading::Awaited, "awaited"),
        (Reading::Output, "output"),
    ] {
        let dir = tempfile::tempdir()?;
        let tether = Tether::new()?;
        let mut barrier = Barrier::new(dir.path())?;
        let mut foreground = this_test_binary()?
            .args([
                "--exact",
                "process_tests::an_interrupted_run_never_returns_to_its_caller",
                "--nocapture",
            ])
            .env(FORWARDED, dir.path())
            .env(READING, name)
            .env("HOLD", tether.fd())
            .stdin(Stdio::null())
            .spawn()?;
        let pid = i32::try_from(foreground.id()).map_err(io::Error::other)?;
        let (sender, ended) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(exited_unreaped(pid, true));
        });
        let started = barrier.started(1);
        // SAFETY: `pid` is this test's own child, unreaped until the end.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
        let finished = ended.recv_timeout(BOUND).is_ok();
        if !finished {
            // SAFETY: as above: unreaped, its end not yet seen.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            let _ = ended.recv();
        }
        let status = foreground.wait()?;
        // Running, before the tether goes: a zombie is a helper that was
        // killed.
        let helper = state(pid_in(&dir.path().join("kept")));
        let helper_alive = !helper.is_empty() && !helper.starts_with('Z');
        drop(tether);
        let said = barrier.rest();
        assert!(started, "{reading:?}: the program started");
        assert!(finished, "{reading:?}: the interrupted command never ended");
        assert_eq!(
            status.signal(),
            Some(libc::SIGINT),
            "{reading:?}: {status:?}"
        );
        assert_eq!(
            said,
            Some(Vec::new()),
            "{reading:?}: the caller went on past the interrupted run"
        );
        assert!(
            helper_alive,
            "{reading:?}: the first interrupt killed a group: helper {helper:?}"
        );
    }
    Ok(())
}

/// No program starts while this thread holds a lock that forbids it, on
/// either path: a panic in a test build, naming where the lock was taken.
/// It starts again once the lock is let go, nested marks let go in any
/// order.
#[test]
fn a_program_never_starts_under_a_lock_that_forbids_it() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let run = |way: Way| -> io::Result<()> {
        let mut command = Grouped::new("/bin/sh");
        command.args(["-c", "exit 0"]);
        match way {
            Way::Blocking => command.output_blocking(None, Leftovers::Kill).map(drop),
            Way::Awaited => runtime
                .block_on(command.output(None, Leftovers::Kill))
                .map(drop),
        }
    };
    let outer = Location::caller();
    for way in [Way::Blocking, Way::Awaited] {
        let forbidden = forbid_spawns(outer);
        let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(way)));
        drop(forbidden);
        let message = refused
            .expect_err("a program started under the lock")
            .downcast::<String>()
            .map(|message| *message)
            .unwrap_or_default();
        assert!(
            message.contains(&outer.to_string()),
            "{way:?}: the panic names where the lock was taken: {message}"
        );
        run(way)?;
    }
    let inner = Location::caller();
    let first = forbid_spawns(outer);
    let second = forbid_spawns(inner);
    drop(first);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(Way::Blocking))).is_err(),
        "a program started while the inner lock was held"
    );
    drop(second);
    run(Way::Blocking)
}

/// In a release build a program started under such a lock is not refused,
/// but warned about, once for each pair of places.
#[test]
fn a_release_build_warns_once_for_each_place() {
    let lock = Location::caller();
    let (spawn, other) = (Location::caller(), Location::caller());
    assert!(spawned_under(lock, spawn, false));
    assert!(!spawned_under(lock, spawn, false));
    assert!(spawned_under(lock, other, false));
}

/// Waits, up to the test's own bound, for `group`'s owner to be about to
/// take the registry's lock to reap it.
fn wait_reaping(group: i32) -> bool {
    let deadline = std::time::Instant::now() + BOUND;
    while std::time::Instant::now() < deadline {
        if REAPING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&group)
        {
            return true;
        }
        std::thread::yield_now();
    }
    false
}

/// An owner reaping a `Kill` program kills its group only once it marked it
/// as being ended under the registry's lock (`begin_end`), which the
/// forwarder holds while it ends the live groups and reaps their leaders:
/// with the lock held, as the forwarder would, the owner about to reap has
/// not killed the group, and does once it is let go, holding then only the
/// group's turn. Both the blocking and the awaited owner.
#[test]
fn an_owner_kills_its_group_only_once_marked_under_the_registry_lock() -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    for way in [Way::Blocking, Way::Awaited] {
        let dir = tempfile::tempdir()?;
        let mut barrier = Barrier::new(dir.path())?;
        let tether = Tether::new()?;
        let mut command = program(dir.path(), &barrier, &tether, "echo done");
        command.output_stdio();
        let (group, reaped) = match way {
            Way::Blocking => {
                let owned = command.spawn_owned(Leftovers::Kill)?;
                let group = owned.group;
                owned.wait_exited()?;
                let held = live();
                let reaped = std::thread::spawn(move || owned.reap().map(drop));
                let waiting = wait_reaping(group);
                let helper = state(pid_in(&dir.path().join("helper")));
                drop(held);
                (
                    group,
                    (
                        waiting,
                        helper,
                        reaped
                            .join()
                            .map_err(|_| io::Error::other("reap panicked"))?,
                    ),
                )
            }
            Way::Awaited => {
                let mut child = {
                    let _entered = runtime.enter();
                    command.spawn(Leftovers::Kill)?
                };
                let group = child.group.expect("a live group");
                assert!(barrier.started(1), "the program started its helper");
                let held = live();
                let reaped = runtime.spawn(async move { child.wait().await.map(drop) });
                let waiting = wait_reaping(group);
                let helper = state(pid_in(&dir.path().join("helper")));
                drop(held);
                (
                    group,
                    (
                        waiting,
                        helper,
                        runtime.block_on(reaped).map_err(io::Error::other)?,
                    ),
                )
            }
        };
        let (waiting, helper, result) = reaped;
        let exited = barrier.all_exited();
        assert!(waiting, "{way:?}: the owner came to reap {group}");
        assert!(
            !helper.is_empty() && !helper.starts_with('Z'),
            "{way:?}: the owner killed the group before it marked it: helper {helper:?}"
        );
        result?;
        assert!(
            exited,
            "{way:?}: the group outlived its Kill once the lock was let go"
        );
    }
    Ok(())
}

const RACED: &str = "RIVER_PILOT_PROCESS_TEST_RACED";

/// Waits, blocking, until `pid`, a child of this process, has stopped,
/// without taking the report.
fn stopped(pid: i32) -> io::Result<()> {
    let id = libc::id_t::try_from(pid).map_err(io::Error::other)?;
    loop {
        // SAFETY: an all-zero `siginfo_t` is a valid value for `waitid` to
        // fill.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid `siginfo_t`, which `waitid` writes.
        if unsafe { libc::waitid(libc::P_PID, id, &mut info, libc::WSTOPPED | libc::WNOWAIT) } == 0
        {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

/// Sends `signal` to `pid`, a child of this process it holds unreaped.
fn signal_child(pid: i32, signal: libc::c_int) -> io::Result<()> {
    // SAFETY: `kill` takes no memory; the caller holds `pid` unreaped.
    let sent = unsafe { libc::kill(pid, signal) };
    if sent == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A stopped program has not exited: its owner, blocking or awaited, goes
/// on waiting, and leaves it and its group alone, until it exits. macOS's
/// `waitid` reports a stop for `WEXITED` alone, which an owner took for the
/// program's exit, and then ended its group under it. The window the wait
/// is given to return wrongly is only the test's: the right wait never
/// returns in it, whatever the load.
#[test]
fn a_stopped_program_is_not_taken_for_an_exited_one() -> io::Result<()> {
    const WINDOW: Duration = Duration::from_millis(500);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    for way in [Way::Blocking, Way::Awaited] {
        let mut command = Grouped::new("sleep");
        command.arg("30");
        match way {
            Way::Blocking => {
                let owned = command.spawn_owned(Leftovers::Kill)?;
                let pid = owned.group;
                signal_child(pid, libc::SIGSTOP)?;
                stopped(pid)?;
                assert!(!owned.exited()?, "{way:?}: a stop was taken for an exit");
                std::thread::scope(|scope| -> io::Result<()> {
                    let (sender, waited) = mpsc::channel();
                    let owned = &owned;
                    scope.spawn(move || {
                        let _ = sender.send(owned.wait_exited());
                    });
                    let early = waited.recv_timeout(WINDOW);
                    let still = state(pid);
                    signal_child(pid, libc::SIGKILL)?;
                    assert!(
                        early.is_err(),
                        "{way:?}: the wait took the stop for an exit: {early:?}"
                    );
                    assert!(
                        still.starts_with('T'),
                        "{way:?}: the stopped program was not left stopped: {still:?}"
                    );
                    waited
                        .recv_timeout(BOUND)
                        .map_err(|_| io::Error::other("the wait never saw the kill"))??;
                    Ok(())
                })?;
                let status = owned.reap()?;
                assert_eq!(status.signal(), Some(libc::SIGKILL), "{way:?}");
            }
            Way::Awaited => {
                let mut child = {
                    let _entered = runtime.enter();
                    command.spawn(Leftovers::Kill)?
                };
                let pid = child.group.expect("a live group");
                signal_child(pid, libc::SIGSTOP)?;
                stopped(pid)?;
                let early =
                    runtime.block_on(async { tokio::time::timeout(WINDOW, child.wait()).await });
                let still = state(pid);
                // A wait that returned has ended and reaped the program: its
                // pid may be another's, so it is not signalled.
                assert!(
                    early.is_err(),
                    "{way:?}: the wait took the stop for an exit: {early:?}"
                );
                signal_child(pid, libc::SIGKILL)?;
                assert!(
                    still.starts_with('T'),
                    "{way:?}: the stopped program was not left stopped: {still:?}"
                );
                let status = runtime
                    .block_on(async { tokio::time::timeout(BOUND, child.wait()).await })
                    .map_err(|_| io::Error::other("the wait never saw the kill"))??;
                assert_eq!(status.signal(), Some(libc::SIGKILL), "{way:?}");
            }
        }
    }
    Ok(())
}

/// Forwarded interrupts raced against owners reaping `Kill` programs, on
/// both paths, many times: the forwarder lingers after its reaps, and a
/// signal to a group whose leader is reaped aborts the command, so each
/// command must die by SIGINT, never SIGABRT.
#[test]
fn forwarded_interrupts_race_reaps_without_signalling_a_reaped_group() -> io::Result<()> {
    if let Some(barrier) = std::env::var_os(RACED) {
        // The command under test, run by the test below.
        LINGER.store(true, Ordering::Relaxed);
        let _forwarding = forward_interrupts()?;
        let reap_forever = || loop {
            let mut command = Grouped::new("/bin/sh");
            command.args(["-c", "exit 0"]);
            let _ = command.output_blocking(None, Leftovers::Kill);
        };
        for _ in 0..4 {
            std::thread::spawn(reap_forever);
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        for _ in 0..4 {
            runtime.spawn(async {
                loop {
                    let mut command = Grouped::new("/bin/sh");
                    command.args(["-c", "exit 0"]);
                    let _ = command.output(None, Leftovers::Kill).await;
                }
            });
        }
        std::fs::write(&barrier, "running\n")?;
        // Runs programs until interrupted, when its next start or reap
        // waits for the end, as every other thread's does: the forwarder's
        // thread ends it by the signal once the groups have exited.
        loop {
            let mut command = Grouped::new("/bin/sh");
            command.args(["-c", "exit 0"]);
            let _ = command.output_blocking(None, Leftovers::Kill);
        }
    }
    for round in 0..20u64 {
        let dir = tempfile::tempdir()?;
        let barrier = Barrier::new(dir.path())?;
        let raced = this_test_binary()?
            .args([
                "--exact",
                "process_tests::forwarded_interrupts_race_reaps_without_signalling_a_reaped_group",
                "--nocapture",
            ])
            .env(RACED, &barrier.path)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        assert!(barrier.started(1), "round {round}: the command started");
        // Jitter, not synchronization: each round interrupts at another
        // point of the reaps.
        std::thread::sleep(Duration::from_millis(round * 7 % 40));
        let pid = i32::try_from(raced.id()).map_err(io::Error::other)?;
        // Its end, seen without reaping it: until the reap below, which
        // follows the last signal this test can send, `pid` is its.
        let (sender, ended) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(exited_unreaped(pid, true));
        });
        // SAFETY: `raced` is this test's own child, unreaped.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
        let finished = ended.recv_timeout(BOUND).is_ok();
        if !finished {
            // SAFETY: as above: unreaped, its end not yet seen.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            let _ = ended.recv();
        }
        let output = raced.wait_with_output()?;
        assert!(
            finished,
            "round {round}: the interrupted command did not end"
        );
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGINT),
            "round {round}: {:?} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// The limit of an awaited run covers its start, as a blocking run's does:
/// a start slower than the limit, of a program still running when the limit
/// has passed, ends in `TimedOut` without waiting for it. (A result already
/// there when a run first looks is taken, as before.)
#[test]
fn a_run_s_limit_counts_its_start() -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    for way in [Way::Blocking, Way::Awaited] {
        let mut command = Grouped::new("sleep");
        command.arg("0.5");
        // SAFETY: the hook sleeps, which is all it does, in the child
        // before its exec: the test's slow start.
        unsafe {
            command.as_std_mut().pre_exec(|| {
                std::thread::sleep(Duration::from_millis(1500));
                Ok(())
            });
        }
        let limit = Some(Duration::from_secs(1));
        let result = match way {
            Way::Blocking => command.output_blocking(limit, Leftovers::Keep),
            Way::Awaited => runtime.block_on(command.output(limit, Leftovers::Keep)),
        };
        let error = result.expect_err("the start ran past the limit");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{way:?}");
    }
    Ok(())
}

const TERMINAL: &str = "RIVER_PILOT_PROCESS_TEST_TERMINAL";
/// Set in the child of `a_process_without_a_terminal_is_told_it_has_none`.
const NO_TERMINAL: &str = "RIVER_PILOT_PROCESS_TEST_NO_TERMINAL";

/// The command under test in
/// `a_program_that_asks_the_terminal_fails_at_once`, run as the leader of a
/// session whose controlling terminal is a pty, as a command typed in a
/// terminal is: a grouped program that reads the terminal (as git's or
/// ssh's prompt does) fails at once with its own error, rather than being
/// stopped as a background group and leaving its caller waiting on it.
fn asking_foreground() -> io::Result<()> {
    // The test is only meaningful with a controlling terminal here, which
    // is what makes a grouped program take a session of its own.
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|error| io::Error::other(format!("no controlling terminal: {error}")))?;
    if !crate::has_terminal() {
        return Err(io::Error::other(
            "has_terminal() missed this process's terminal",
        ));
    }
    // Both ways a grouped program starts: blocking (`Owned`) and awaited
    // (`GroupChild`).
    let asking = || {
        let mut command = Grouped::new("/bin/sh");
        command
            .arg("-c")
            .arg("read answer < /dev/tty && echo \"read $answer\"");
        command
    };
    let checked = |how: &str, output: Output, took: Duration| {
        if output.status.success() {
            return Err(io::Error::other(format!(
                "{how}: the program read the terminal: {}",
                String::from_utf8_lossy(&output.stdout)
            )));
        }
        if took >= BOUND / 2 {
            return Err(io::Error::other(format!(
                "{how}: the program took {took:?} to fail"
            )));
        }
        // It failed opening the terminal, not for some other reason.
        let said = String::from_utf8_lossy(&output.stderr);
        if !said.contains("/dev/tty") {
            return Err(io::Error::other(format!(
                "{how}: the program failed, but not on the terminal: {said}"
            )));
        }
        Ok(())
    };
    let started = std::time::Instant::now();
    let output = asking().output_blocking(Some(BOUND), Leftovers::Kill)?;
    checked("blocking", output, started.elapsed())?;
    let started = std::time::Instant::now();
    let output = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async { asking().output(Some(BOUND), Leftovers::Kill).await })?;
    checked("awaited", output, started.elapsed())?;
    // Its own group still, which `killpg` and the registry rely on, and no
    // controlling terminal (`ps` prints `?` on Linux, `??` on macOS), where
    // a group of its own in this session would have this one's.
    let mut leader = Grouped::new("/bin/sh");
    leader.arg("-c").arg("echo $$; ps -o pgid=,tty= -p $$");
    let printed = leader.output_blocking(Some(BOUND), Leftovers::Kill)?;
    let said = String::from_utf8_lossy(&printed.stdout).into_owned();
    let mut words = said.split_whitespace();
    let (pid, group, terminal) = (words.next(), words.next(), words.next());
    if pid.is_none() || group != pid || !terminal.is_some_and(|tty| tty.starts_with('?')) {
        return Err(io::Error::other(format!(
            "the grouped program should lead its group with no terminal: {said:?}"
        )));
    }
    // The same `Grouped` started again, as the installer's retry while its
    // executable is busy does, starts again. When each start added a session
    // hook, the second start's child ran two: the first made it a session
    // leader, and the second's setsid failed with EPERM.
    let mut again = Grouped::new("/bin/sh");
    again.arg("-c").arg("exit 0");
    for start in ["first", "second"] {
        let output = again
            .output_blocking(Some(BOUND), Leftovers::Kill)
            .map_err(|error| io::Error::other(format!("the {start} start failed: {error}")))?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "the {start} start exited {}",
                output.status
            )));
        }
    }
    Ok(())
}

/// A grouped program that asks the terminal fails at once, even when the
/// command that runs it has one: it runs in a session of its own, with no
/// controlling terminal (`own_group`). In a group of its own in the
/// terminal's session it would be stopped (SIGTTIN) and its caller would
/// wait on it for ever.
#[test]
fn a_program_that_asks_the_terminal_fails_at_once() -> io::Result<()> {
    if std::env::var_os(TERMINAL).is_some() {
        return asking_foreground();
    }
    let mut command = this_test_binary()?;
    command
        .args([
            "--exact",
            "process_tests::a_program_that_asks_the_terminal_fails_at_once",
            "--nocapture",
        ])
        .env(TERMINAL, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let terminal = in_terminal(&mut command)?;
    let child = command.spawn()?;
    // The child, waited on until it exits; the test holds the terminal
    // meanwhile.
    let (sender, done) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    let output = done
        .recv_timeout(BOUND * 2)
        .map_err(|_| io::Error::other("the command in a terminal never ended"))??;
    drop(terminal);
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(())
}

/// Without a controlling terminal (a service, CI, a test run from a tool),
/// `has_terminal` says so, and a grouped program keeps `posix_spawn`'s path
/// (`process_group(0)`, no `pre_exec` hook) rather than paying for a fork.
#[test]
fn a_process_without_a_terminal_is_told_it_has_none() -> io::Result<()> {
    const CASE: &str = "process_tests::a_process_without_a_terminal_is_told_it_has_none";
    if std::env::var_os(NO_TERMINAL).is_some() {
        if crate::has_terminal() {
            return Err(io::Error::other(
                "a process with no terminal was told it has one",
            ));
        }
        return Ok(());
    }
    let mut command = this_test_binary()?;
    command
        .args(["--exact", CASE, "--nocapture"])
        .env(NO_TERMINAL, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs in the child between fork and exec, and calls
    // only setsid(2), which is async-signal-safe: the child leads a session
    // with no controlling terminal, whatever this test run has.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command.output()?;
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && said.contains("1 passed"),
        "{said}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

const AFTER_THE_STOP: &str = "RIVER_PILOT_PROCESS_TEST_AFTER_THE_STOP";

/// A program started after this process passed its stop on to every group
/// (`signal_live_groups`), as a stopping daemon may still start one, gets
/// the stop too as it starts: it ends by it at once, blocking and awaited,
/// rather than run on and hold the stop up. Its own process, as the stop is
/// the process's. Each program reads a tether the test holds (`Tether`), so
/// one the stop missed ends once the test lets go, never runs on after it.
#[test]
fn a_program_started_after_the_stop_gets_it_at_once() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(AFTER_THE_STOP) {
        let tether = Tether::new_in(Path::new(&dir))?;
        let held = |command: &mut Grouped| {
            command
                .args(["-c", "exec cat < \"$HOLD\""])
                .env("HOLD", tether.fd());
        };
        signal_live_groups(libc::SIGTERM);
        let started = Instant::now();
        let mut blocking = Grouped::new("/bin/sh");
        held(&mut blocking);
        let blocking = blocking.output_blocking(None, Leftovers::Kill)?;
        assert_eq!(
            blocking.status.signal(),
            Some(libc::SIGTERM),
            "{blocking:?}"
        );
        let awaited = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let mut awaited = Grouped::new("/bin/sh");
                held(&mut awaited);
                awaited.output(None, Leftovers::Kill).await
            })?;
        assert_eq!(awaited.status.signal(), Some(libc::SIGTERM), "{awaited:?}");
        assert!(
            started.elapsed() < BOUND,
            "it ran on for {:?}",
            started.elapsed()
        );
        return Ok(());
    }
    // The tether's directory is this process's, so it goes even if the
    // child is killed below.
    let dir = tempfile::tempdir()?;
    let mut child = this_test_binary()?
        .args([
            "--exact",
            "process_tests::a_program_started_after_the_stop_gets_it_at_once",
            "--nocapture",
        ])
        .env(AFTER_THE_STOP, dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Within the test's bound: a program the stop missed reads the tether
    // until the child is killed here.
    let started = Instant::now();
    while child.try_wait()?.is_none() {
        if started.elapsed() > BOUND {
            let _ = child.kill();
            let _ = child.wait();
            panic!("a program started after the stop ran on past {BOUND:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output()?;
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{said}");
    // It ran the test, not nothing under a name that no longer matches.
    assert!(said.contains("1 passed"), "{said}");
    Ok(())
}

const LATE_STOP_SHARED: &str = "RIVER_PILOT_PROCESS_TEST_LATE_STOP_SHARED";

/// A program whose leftovers may serve others (`Leftovers::Shared`),
/// started after this process passed its stop on (`signal_live_groups`),
/// gets that stop as it registers (`Live::push`), its leader alone: what it
/// started before it was registered runs on. Each start is held between its
/// program's start and its registration until the program has started its
/// helper, so its group holds more than its leader when the stop reaches
/// it, blocking (`Owned`) and awaited (`GroupChild`). Its own process, as
/// the stop is the process's. Each way has a tether of its own: on macOS,
/// once a named pipe's last writer closes, only the first read waiting on it
/// is sure to see its end (the kernel clears the end once a read has
/// returned it), so a second process reading the same pipe can wait for
/// good.
#[test]
fn a_late_stop_reaches_a_shared_programs_leader_alone() -> io::Result<()> {
    if let Some(dir) = std::env::var_os(LATE_STOP_SHARED) {
        let dir = PathBuf::from(dir);
        signal_live_groups(libc::SIGTERM);
        for way in [Way::Blocking, Way::Awaited] {
            let sub = dir.join(format!("{way:?}"));
            std::fs::create_dir(&sub)?;
            let tether = Tether::new_in(&sub)?;
            let barrier = Barrier::new(&sub)?;
            let mut program = holding_program(&sub, &barrier, &tether);
            let started = std::rc::Rc::new(std::cell::Cell::new(false));
            let seen = started.clone();
            REGISTERING.with(|hold| {
                *hold.borrow_mut() = Some(Box::new(move || seen.set(barrier.started(1))));
            });
            let status = match way {
                Way::Blocking => program.spawn_owned(Leftovers::Shared)?.reap()?,
                Way::Awaited => tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(async { program.spawn(Leftovers::Shared)?.wait().await })?,
            };
            assert!(started.get(), "{way:?}: it never started its helper");
            assert_eq!(
                status.signal(),
                Some(libc::SIGTERM),
                "{way:?}: the late stop never ended its leader: {status:?}"
            );
            let helper = pid_in(&sub.join("helper"));
            assert!(
                runs(helper),
                "{way:?}: the late stop reached what it started: {:?}",
                state(helper)
            );
        }
        return Ok(());
    }
    // The tethers' directory is this process's, so it goes even if the
    // child is killed below. The child's output goes to a file there, not a
    // pipe: a helper it started inherits it, and one that ran on would hold
    // a pipe this process reads to its end.
    let dir = tempfile::tempdir()?;
    let said = dir.path().join("said");
    let output = std::fs::File::create(&said)?;
    let mut child = this_test_binary()?
        .args([
            "--exact",
            "process_tests::a_late_stop_reaches_a_shared_programs_leader_alone",
            "--nocapture",
        ])
        .env(LATE_STOP_SHARED, dir.path())
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output)
        .spawn()?;
    // Within the test's bound: a leader the stop missed waits for its
    // helper, which reads the tether until the child is killed here.
    let started = Instant::now();
    while child.try_wait()?.is_none() {
        if started.elapsed() > BOUND {
            let _ = child.kill();
            let _ = child.wait();
            let said = std::fs::read_to_string(&said).unwrap_or_default();
            panic!("a shared program started after the stop ran on past {BOUND:?}:\n{said}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = child.wait()?;
    let said = std::fs::read_to_string(&said)?;
    assert!(status.success(), "{said}");
    // It ran the test, not nothing under a name that no longer matches.
    assert!(said.contains("1 passed"), "{said}");
    Ok(())
}

/// An owner dropped while its program forks without pause leaves nothing of
/// the group running, blocking (`Owned`) and awaited (`GroupChild`): its end
/// kills the group until it is empty, so a child forked as a kill landed,
/// which one kill can miss on macOS, is ended too. Each `sleep` would hold
/// the barrier 30 s, past the test's bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_owner_whose_program_forks_leaves_nothing_running() -> io::Result<()> {
    const FORKING: &str = "exec 3>\"$BARRIER\"; echo forking >&3; i=0; while [ $i -lt 200 ]; do sleep 30 & i=$((i+1)); done; wait";
    for round in 0..10 {
        for path in [Way::Blocking, Way::Awaited] {
            let dir = tempfile::tempdir()?;
            let mut barrier = Barrier::new(dir.path())?;
            let mut command = Grouped::new("/bin/sh");
            command
                .args(["-c", FORKING])
                .env("BARRIER", &barrier.path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            match path {
                Way::Blocking => {
                    let owned = command.spawn_owned(Leftovers::Kill)?;
                    assert!(barrier.started(1), "round {round}: it never forked");
                    drop(owned);
                }
                Way::Awaited => {
                    let child = command.spawn(Leftovers::Kill)?;
                    assert!(barrier.started(1), "round {round}: it never forked");
                    drop(child);
                }
            }
            assert!(
                barrier.all_exited(),
                "round {round}, {path:?}: a child forked as the group was ended ran on"
            );
        }
    }
    Ok(())
}

/// A lone live leader, the only process of its group, ends with its group's
/// end at once, blocking and awaited: the end kills the leader by its pid
/// too, so a leader the macOS listing leaves out (it lists the leader's
/// group without it) is still killed rather than waited for. It ignores
/// SIGTERM and would hold the barrier 30 s, past the test's bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_lone_live_leader_is_ended_by_its_groups_end() -> io::Result<()> {
    const LONE: &str = "trap '' TERM; exec 3>\"$BARRIER\"; echo ready >&3; exec sleep 30";
    for round in 0..5 {
        // Awaited first: an end that waits for the leader fails within the
        // test's bound there, where a blocking drop would hang.
        for path in [Way::Awaited, Way::Blocking] {
            let dir = tempfile::tempdir()?;
            let mut barrier = Barrier::new(dir.path())?;
            let mut command = Grouped::new("/bin/sh");
            command
                .args(["-c", LONE])
                .env("BARRIER", &barrier.path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            match path {
                Way::Blocking => {
                    let owned = command.spawn_owned(Leftovers::Kill)?;
                    assert!(barrier.started(1), "round {round}: it never started");
                    drop(owned);
                }
                Way::Awaited => {
                    let mut child = command.spawn(Leftovers::Kill)?;
                    assert!(barrier.started(1), "round {round}: it never started");
                    let ended = tokio::time::timeout(BOUND, child.end()).await;
                    assert!(
                        matches!(ended, Ok(Ok(Some(_)))),
                        "round {round}: the end waited for the lone leader: {ended:?}"
                    );
                }
            }
            assert!(
                barrier.all_exited(),
                "round {round}, {path:?}: the lone leader ran on"
            );
        }
    }
    Ok(())
}

/// A leader that moved itself into another process group of its session
/// (`setpgid`), out of reach of its own group's kill, ends with its group's
/// end at once: the end kills it by its pid too. Its program is set up to
/// lead a group of its own (`process_group`), not a session, which it could
/// not leave, and adopted (`GroupChild::adopt`); it moves only once told
/// to, after the adoption looked at its group. The member it joins holds
/// the test's tether, and ends when the test lets go of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_leader_that_left_its_group_is_ended_by_its_groups_end() -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use tokio::io::AsyncWriteExt;
    const MOVING: &str = r#"
        $| = 1;
        my $go = <STDIN>;
        my $pid = fork();
        die "fork: $!" unless defined $pid;
        if ($pid == 0) {
            POSIX::setpgid(0, 0) or die "setpgid: $!";
            exec("sh", "-c", "exec cat < \"\$HOLD\"");
        }
        until (getpgrp($pid) == $pid) { select(undef, undef, undef, 0.01) }
        POSIX::setpgid(0, $pid) or die "moving: $!";
        open(my $barrier, ">", $ENV{BARRIER}) or die "barrier: $!";
        # Its line said at once, the barrier held open until it exits.
        select((select($barrier), $| = 1)[0]);
        print $barrier "moved\n";
        sleep 30;
    "#;
    for round in 0..5 {
        let dir = tempfile::tempdir()?;
        let mut barrier = Barrier::new(dir.path())?;
        let tether = Tether::new()?;
        let mut command = Command::new("perl");
        command
            .args(["-MPOSIX", "-e", MOVING])
            .env("BARRIER", &barrier.path)
            .env("HOLD", tether.fd())
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.path().join("said"))?);
        let mut child = GroupChild::adopt(command, Leftovers::Kill)?;
        let mut input = child.take_stdin().expect("piped stdin");
        input.write_all(b"go\n").await?;
        drop(input);
        let moved = barrier.started(1);
        assert!(
            moved,
            "round {round}: the leader never moved: {}",
            std::fs::read_to_string(dir.path().join("said")).unwrap_or_default()
        );
        let ended = tokio::time::timeout(BOUND, child.end()).await;
        assert!(
            matches!(ended, Ok(Ok(Some(_)))),
            "round {round}: the end waited for the leader that moved: {ended:?}"
        );
        assert!(
            barrier.all_exited(),
            "round {round}: the leader that moved ran on"
        );
        drop(tether);
    }
    Ok(())
}

/// An awaited owner dropped with no thread to spare for its end ends its
/// group all the same, on the dropping thread: nothing of the group runs
/// on, and its leader is reaped.
#[tokio::test]
async fn an_awaited_owner_dropped_with_no_thread_still_ends_its_group() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut barrier = Barrier::new(dir.path())?;
    let tether = Tether::new()?;
    let mut command = holding_program(dir.path(), &barrier, &tether);
    command.output_stdio();
    let child = command.spawn(Leftovers::Keep)?;
    assert!(barrier.started(1), "the program started its helper");
    NO_THREADS.with(|no| no.set(true));
    drop(child);
    NO_THREADS.with(|no| no.set(false));
    let exited = barrier.all_exited();
    let leader = state(pid_in(&dir.path().join("leader")));
    assert!(exited, "the group outlived the owner dropped");
    assert!(leader.is_empty(), "the program is unreaped: {leader}");
    Ok(())
}

/// Waits given up on, as a `select!` gives up on the branch it did not take
/// each time round its loop, share one watch on the program's exit: 100 of
/// them start one, not one each, which would each hold a thread until the
/// program exits. The program, its group ended, is then reaped.
#[tokio::test(flavor = "multi_thread")]
async fn waits_given_up_on_share_one_watch_on_the_exit() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut barrier = Barrier::new(dir.path())?;
    let tether = Tether::new()?;
    let mut command = holding_program(dir.path(), &barrier, &tether);
    command.output_stdio();
    let mut child = command.spawn(Leftovers::Kill)?;
    assert!(barrier.started(1), "the program started its helper");
    for _ in 0..100 {
        // Polled once, then given up on.
        let _ = tokio::time::timeout(Duration::ZERO, child.wait()).await;
    }
    assert_eq!(
        child.watches, 1,
        "each wait given up on started a watch of its own"
    );
    let ended = tokio::time::timeout(BOUND, child.end()).await;
    assert!(matches!(ended, Ok(Ok(Some(_)))), "{ended:?}");
    assert!(barrier.all_exited(), "the group outlived its end");
    Ok(())
}
