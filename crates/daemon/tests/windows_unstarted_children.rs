#![cfg(windows)]
//! A daemon that ends while it is starting a program leaves nothing paused
//! behind: its supervisor ends what never ran, and nothing else.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    os::windows::{
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
        process::CommandExt as _,
    },
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use river_pilot_process::{Grouped, Leftovers, Paused, hold_starts};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::{
        JobObjects::{AssignProcessToJobObject, CreateJobObjectW},
        Threading::{
            CREATE_SUSPENDED, GetCurrentProcess, OpenProcess, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
        },
    },
};

const HELPER: &str = "a_daemon_held_in_a_start";
const CASE: &str = "__river_pilot_held_start__";

/// One daemon: how it starts the program it is held in, and whether it is in
/// a job of somebody else's itself.
#[derive(Clone, Copy, Debug)]
struct Case {
    awaited: bool,
    leftovers: Leftovers,
    point: Paused,
    in_a_job: bool,
}

/// Both starts, with what each may leave, held at each point.
fn cases(in_a_job: bool) -> Vec<Case> {
    let mut cases = Vec::new();
    for awaited in [false, true] {
        for leftovers in [Leftovers::Kill, Leftovers::Keep] {
            for point in [Paused::Created, Paused::InJob] {
                cases.push(Case {
                    awaited,
                    leftovers,
                    point,
                    in_a_job,
                });
            }
        }
    }
    cases
}

/// A process, ended with this if it is still there.
struct Process(OwnedHandle);

impl Process {
    fn open(pid: u32) -> Self {
        // SAFETY: the handle is owned here when there is one.
        unsafe {
            let process = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid);
            assert!(!process.is_null(), "no process {pid}");
            Self(OwnedHandle::from_raw_handle(process))
        }
    }

    fn ended(&self, within: Duration) -> bool {
        // SAFETY: the handle is open with the right to wait.
        let waited =
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), within.as_millis() as u32) };
        waited == WAIT_OBJECT_0
    }

    fn end(&self) {
        // SAFETY: the handle is open with the right to end it.
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.end();
    }
}

/// `ping` for a minute, or paused for good with `CREATE_SUSPENDED`.
fn ping(flags: u32) -> u32 {
    let mut ping = Command::new("ping");
    ping.args(["-n", "60", "127.0.0.1"]).creation_flags(flags);
    ping.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ping.spawn().expect("ping").id()
}

/// The daemon: it runs two programs, then is held in the start of a third
/// until it is ended. Started again, it exits, which ends its supervisor.
#[tokio::test]
#[ignore = "the daemon the tests here supervise"]
async fn a_daemon_held_in_a_start() {
    let args: Vec<String> = std::env::args().collect();
    let Some([_, _, index, in_a_job, dir]) = args
        .windows(5)
        .find(|args| args[0] == "--skip" && args[1] == CASE)
    else {
        return;
    };
    let pids = Path::new(dir).join("pids");
    if pids.exists() {
        return;
    }
    let case = cases(in_a_job == "true")[index.parse::<usize>().expect("an index")];
    if case.in_a_job {
        // SAFETY: a job of its own, its handle left open until this ends.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
        }
    }
    let program = || {
        let mut program = Grouped::new("ping");
        program.args(["-n", "60", "127.0.0.1"]);
        program
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        program
    };
    let kept = program().spawn_owned(Leftovers::Keep).expect("ping");
    let started = format!("{} {} {}", std::process::id(), kept.id(), ping(0));
    hold_starts(case.point, move |paused| {
        let written = pids.with_extension("part");
        fs_err::write(&written, format!("{started} {paused}")).expect("writing the pids");
        fs_err::rename(&written, &pids).expect("naming the pids");
    });
    if case.awaited {
        let _never = program().spawn(case.leftovers);
    } else {
        let _never = program().spawn_owned(case.leftovers);
    }
    unreachable!("the start is held");
}

/// The supervisor of one daemon, which stops with this and ends the daemon.
struct Supervisor {
    stop: String,
    running: Option<std::thread::JoinHandle<anyhow::Result<()>>>,
}

impl Supervisor {
    fn has_ended(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
    }

    fn finish(mut self) {
        let running = self.running.take().expect("the supervisor");
        running.join().expect("the supervisor").expect("its end");
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            let _ = river_pilot_installer::ipc::signal_named_event(&self.stop);
            let _ = running.join();
        }
    }
}

/// Runs each case's daemon under a supervisor, ends the daemon by `end`, given
/// its process and its supervisor's stop event, and asserts what is left.
fn after(cases: Vec<Case>, end: impl Fn(&Process, &str) + Copy + Send + Sync) {
    let left: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = cases
            .iter()
            .enumerate()
            .map(|(index, case)| scope.spawn(move || run(index, *case, end)))
            .collect();
        let ran = runs.into_iter().zip(&cases);
        ran.flat_map(|(run, case)| {
            let wrong = run.join().unwrap_or_else(|panic| vec![said(&*panic)]);
            wrong
                .into_iter()
                .map(move |wrong| format!("{case:?}: {wrong}"))
        })
        .collect()
    });
    assert!(left.is_empty(), "{left:#?}");
}

/// What a thread that panicked said.
fn said(panic: &(dyn std::any::Any + Send)) -> String {
    match (panic.downcast_ref::<String>(), panic.downcast_ref::<&str>()) {
        (Some(said), _) => said.clone(),
        (_, Some(said)) => (*said).to_owned(),
        _ => "the test panicked".to_owned(),
    }
}

fn run(index: usize, case: Case, end: impl Fn(&Process, &str)) -> Vec<String> {
    let dir = tempfile::tempdir().expect("a directory");
    let pids = dir.path().join("pids");
    let socket = dir.path().join("daemon.sock");
    let stop = river_pilot_installer::ipc::supervisor_stop_event_name_for_path(&socket);
    let command = [
        std::env::current_exe()
            .expect("this test")
            .to_str()
            .expect("its path"),
        "--ignored",
        "--exact",
        HELPER,
        "--nocapture",
        "--skip",
        CASE,
        &index.to_string(),
        &case.in_a_job.to_string(),
        dir.path().to_str().expect("a path"),
    ]
    .map(str::to_owned);
    let supervisor = Supervisor {
        stop: stop.clone(),
        running: Some({
            let (log, stop) = (dir.path().join("daemon.log"), stop.clone());
            std::thread::spawn(move || {
                river_pilot_daemon::control::supervise_with_grace(
                    &log,
                    Some(&stop),
                    None,
                    &command,
                    Duration::from_millis(500),
                )
            })
        }),
    };
    let until = Instant::now() + Duration::from_secs(30);
    let started = loop {
        if let Ok(pids) = fs_err::read_to_string(&pids) {
            break pids;
        }
        if supervisor.has_ended() {
            supervisor.finish();
            panic!("the daemon ended before it started anything");
        }
        assert!(Instant::now() < until, "the daemon started nothing");
        std::thread::sleep(Duration::from_millis(20));
    };
    let started: Vec<_> = started
        .split(' ')
        .map(|pid| Process::open(pid.parse().expect("a pid")))
        .collect();
    let [daemon, in_its_job, in_no_job, paused] = &started[..] else {
        panic!("{} pids", started.len());
    };
    // This process's own, one of them as paused as the daemon's.
    let [running, held] = [0, CREATE_SUSPENDED].map(|flags| Process::open(ping(flags)));

    end(daemon, &stop);
    let mut wrong = Vec::new();
    if !paused.ended(Duration::from_secs(10)) {
        wrong.push("the program it had not started is left".to_owned());
    }
    supervisor.finish();
    for (process, what) in [
        (in_its_job, "a program it had started, in a job, was ended"),
        (in_no_job, "a program it had started, in no job, was ended"),
        (&running, "another process's program was ended"),
        (&held, "another process's paused program was ended"),
    ] {
        if process.ended(Duration::ZERO) {
            wrong.push(what.to_owned());
        }
    }
    wrong
}

#[test]
fn a_killed_daemon_leaves_nothing_paused() {
    after(cases(false), |daemon, _| daemon.end());
}

#[test]
fn a_killed_daemon_in_a_job_leaves_nothing_paused() {
    after(cases(true), |daemon, _| daemon.end());
}

/// It has no stop event, so its supervisor ends it once its time is up.
#[test]
fn a_daemon_that_does_not_stop_leaves_nothing_paused() {
    after(cases(false), |_, stop| {
        let asked = river_pilot_installer::ipc::signal_named_event(stop);
        assert!(asked.expect("asking it to stop"), "nothing to ask");
    });
}
