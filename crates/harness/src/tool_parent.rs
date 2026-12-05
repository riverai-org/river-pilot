//! A parent of its own for each tool command, between the process that runs
//! tools (the daemon) and the command's shell.
//!
//! Without it the shell's parent is the daemon, and a command that signals
//! "the parent of" a process it started, as `kill $(ps -o ppid= -p $pid)`
//! or a `pkill -f` that matches its own shell then does, signals River Pilot
//! itself. The tool parent is that parent instead: it runs the shell, passes
//! on the signals it gets, and leaves with the shell's status, so such a
//! signal ends the command and nothing else. Its own command line carries
//! nothing of the command, so `pgrep -f` on the command never finds it.
//!
//! The parent is the running executable started with `FLAG`: a binary that
//! runs tools calls `run_or_enable` first thing in `main`.
//!
//! On Linux the shell's parent is the tool parent's keeper (`keeper`), a
//! child subreaper the tool parent starts first: a process the command
//! leaves behind, its own parent gone, becomes the keeper's child, not the
//! service manager's (`systemd --user`, the subreaper above every tool), so
//! signalling "the parent of" such an orphan, as an agent's cleanup may,
//! reaches the keeper, which logs it and goes on, and never the service
//! manager and every service with it. The keeper stays until the last of
//! those processes is gone; the tool parent leaves with the command, as
//! before, so the command's result comes back when the command ends.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::OnceLock,
    sync::atomic::{AtomicI32, Ordering},
};

use nix::{
    sys::{
        signal::{
            SaFlags, SigAction, SigHandler, SigSet, SigmaskHow, Signal, sigaction, sigprocmask,
        },
        wait::{WaitStatus, waitpid},
    },
    unistd::Pid,
};

/// The argument that starts an executable as a tool parent.
pub const FLAG: &str = "--river-pilot-tool-parent";

/// How many arguments the command the parent runs has, and the prefix of
/// the variable that holds each, numbered from 0: in the environment rather
/// than on the parent's command line, each as it is, so a command the shell
/// could take directly the parent can take too.
const ARGC_ENV: &str = "RIVER_PILOT_TOOL_PARENT_ARGC";
const ARG_ENV: &str = "RIVER_PILOT_TOOL_PARENT_ARG";

/// The variable that names the descriptor, open in the tool parent, of the
/// pipe its keeper reports the signals it gets on (`keeper::reports`).
#[cfg(target_os = "linux")]
const REPORTS_ENV: &str = "RIVER_PILOT_TOOL_PARENT_REPORTS";

/// The signals the parent passes on to the command. `SIGKILL` and
/// `SIGSTOP` cannot be caught; a kill of the command's process group, as
/// the executor's, reaches both anyway.
const FORWARDED: [Signal; 6] = [
    Signal::SIGTERM,
    Signal::SIGINT,
    Signal::SIGHUP,
    Signal::SIGQUIT,
    Signal::SIGUSR1,
    Signal::SIGUSR2,
];

#[cfg(target_os = "linux")]
mod keeper;

static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

/// The command's pid, for the signal handler; 0 before it starts.
static CHILD: AtomicI32 = AtomicI32::new(0);

/// A signal that came before the command started, to pass on once it has.
static PENDING: AtomicI32 = AtomicI32::new(0);

/// Runs this process as a tool parent when it was started as one, and then
/// exits with the command's status; otherwise records that this executable
/// can be one, so tool commands run under it. Call it first thing in `main`,
/// before any thread starts.
pub fn run_or_enable() {
    if std::env::args_os().nth(1).as_deref() == Some(OsStr::new(FLAG)) {
        std::process::exit(parent());
    }
    if let Ok(executable) = std::env::current_exe() {
        let _ = PROGRAM.set(executable);
    }
}

/// Runs tool commands under `program` started with `FLAG`, as a test that
/// is not itself such a binary does with one.
pub fn set_program(program: PathBuf) {
    let _ = PROGRAM.set(program);
}

/// The executable tool commands run under, when this process has one.
pub fn program() -> Option<&'static Path> {
    PROGRAM.get().map(PathBuf::as_path)
}

/// Makes `command`, which runs the tool parent `program()`, start `argv`
/// under it, in a session of its own: every process the command starts
/// keeps that session, its parent gone or not, so `is_tool_session` knows
/// it for a tool's. The session's process group is the command's group too;
/// do not also give `command` a process group, which would keep it from
/// leading a session.
pub fn wrap(command: &mut tokio::process::Command, argv: &[&OsStr]) {
    command.arg(FLAG).env(ARGC_ENV, argv.len().to_string());
    for (index, arg) in argv.iter().enumerate() {
        command.env(format!("{ARG_ENV}{index}"), arg);
    }
    // The pipe the command's keeper reports on, passed down open: its
    // descriptor is closed on exec everywhere else.
    #[cfg(target_os = "linux")]
    let reports = keeper::reports();
    #[cfg(not(target_os = "linux"))]
    let reports: Option<i32> = None;
    #[cfg(target_os = "linux")]
    if let Some(fd) = reports {
        command.env(REPORTS_ENV, fd.to_string());
    }
    // SAFETY: the closure runs in the child between fork and exec and calls
    // only setsid(2) and fcntl(2), which are async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            if nix::libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some(fd) = reports
                && nix::libc::fcntl(fd, nix::libc::F_SETFD, 0) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// The sessions of the tool commands this process started, each its tool
/// parent's pid with that parent's start time: kept for the life of this
/// process, as a process a tool command started may outlive both.
static SESSIONS: std::sync::Mutex<Vec<(i32, Option<u64>)>> = std::sync::Mutex::new(Vec::new());

/// Records that the tool parent `pid`, just started with `wrap`, leads a
/// tool command's session.
pub fn record(pid: u32) {
    let pid = pid as i32;
    let started = start_time(pid);
    if let Ok(mut sessions) = SESSIONS.lock() {
        // A pid the system gave a new tool parent leads a new session: its
        // record replaces the one before.
        match sessions.iter_mut().find(|(session, _)| *session == pid) {
            Some(entry) => entry.1 = started,
            None => sessions.push((pid, started)),
        }
    }
}

/// Whether session `session` is one a tool command of this process leads.
/// A session's id is its leader's pid, which the system gives no new
/// process while any process is still in the session: a leader with that
/// pid that started at another time leads a new session, not the tool's,
/// and the record is dropped.
pub fn is_tool_session(session: i32) -> bool {
    let Ok(mut sessions) = SESSIONS.lock() else {
        return false;
    };
    let Some(index) = sessions.iter().position(|(pid, _)| *pid == session) else {
        return false;
    };
    let ours = still_ours(sessions[index].1, start_time(session));
    if !ours {
        sessions.swap_remove(index);
    }
    ours
}

/// Whether a recorded tool session whose leader started at `recorded` is
/// still that session, its leader's pid now held by a process that started
/// at `now`, or by none.
fn still_ours(recorded: Option<u64>, now: Option<u64>) -> bool {
    match now {
        // The leader is gone, and the pid is kept for the session's members.
        None => true,
        Some(now) => recorded == Some(now),
    }
}

/// When process `pid` started, in the system's own units; `None` when it
/// is gone.
#[cfg(target_os = "linux")]
fn start_time(pid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The fields after the command name's last `)` start with the state,
    // field 3; the start time is field 22.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(target_os = "macos")]
fn start_time(pid: i32) -> Option<u64> {
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let mut info: nix::libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<nix::libc::proc_bsdinfo>() as i32;
    let written = unsafe {
        nix::libc::proc_pidinfo(
            pid,
            nix::libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    (written == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn start_time(_pid: i32) -> Option<u64> {
    None
}

/// The command a tool parent was started to run, from its environment.
fn command_from_env() -> Option<Vec<OsString>> {
    let count: usize = std::env::var(ARGC_ENV).ok()?.parse().ok()?;
    let argv = (0..count)
        .map(|index| std::env::var_os(format!("{ARG_ENV}{index}")))
        .collect::<Option<Vec<_>>>()?;
    (!argv.is_empty()).then_some(argv)
}

/// The tool parent: starts the command (on Linux through its keeper,
/// `keeper`), passes it every signal of `FORWARDED` it gets, and leaves as
/// the command did, with its exit status or killed by its signal.
fn parent() -> i32 {
    let Some(argv) = command_from_env() else {
        eprintln!("{FLAG}: no command in {ARGC_ENV}");
        return 127;
    };
    // Caught from before the command starts, so none is lost on the way: a
    // caught signal's action reverts to the default in the command, where a
    // blocked one would stay blocked.
    let action = SigAction::new(
        SigHandler::SigAction(forward),
        SaFlags::SA_RESTART | SaFlags::SA_SIGINFO,
        SigSet::empty(),
    );
    for signal in FORWARDED {
        // SAFETY: `forward` touches only atomics and makes only
        // async-signal-safe calls: getppid(2), open(2), read(2), close(2) and
        // kill(2).
        let _ = unsafe { sigaction(signal, &action) };
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "tool machinery: the command the tool parent supervises"
    )]
    let mut command = std::process::Command::new(&argv[0]);
    command.args(&argv[1..]).env_remove(ARGC_ENV);
    for index in 0..argv.len() {
        command.env_remove(format!("{ARG_ENV}{index}"));
    }
    #[cfg(target_os = "linux")]
    {
        let reports = std::env::var(REPORTS_ENV)
            .ok()
            .and_then(|fd| fd.parse::<i32>().ok());
        command.env_remove(REPORTS_ENV);
        keeper::run(command, reports)
    }
    #[cfg(not(target_os = "linux"))]
    {
        match spawn(&mut command) {
            Ok(pid) => {
                started(pid);
                wait_for(pid)
            }
            Err(status) => status,
        }
    }
}

/// Starts `command`, returning its pid, or `Err` with the status a shell
/// gives a command it cannot start, having said why on stderr.
fn spawn(command: &mut std::process::Command) -> Result<Pid, i32> {
    match command.spawn() {
        Ok(child) => Ok(Pid::from_raw(child.id() as i32)),
        Err(error) => Err(not_started(command.get_program(), &error)),
    }
}

/// Says on stderr why `program` could not start, as a shell does, and
/// returns the status a shell gives it.
fn not_started(program: &OsStr, error: &std::io::Error) -> i32 {
    eprintln!("bash: {}: {error}", program.to_string_lossy());
    if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

/// Notes that the command started as `pid`, and passes it the signal that
/// came before it did, if one did.
fn started(pid: Pid) {
    CHILD.store(pid.as_raw(), Ordering::SeqCst);
    let pending = PENDING.swap(0, Ordering::SeqCst);
    if pending != 0 {
        // SAFETY: kill(2) on the command this process started.
        #[expect(
            clippy::disallowed_methods,
            reason = "tool machinery: the tool parent passes a signal to the command, its child or (on Linux) its keeper's, by its pid"
        )]
        let _ = unsafe { nix::libc::kill(pid.as_raw(), pending) };
    }
}

/// Waits for this process's child `pid`, the command, and returns the
/// status to leave with (`leave_as`).
fn wait_for(pid: Pid) -> i32 {
    loop {
        match waitpid(pid, None) {
            Ok(status @ (WaitStatus::Exited(..) | WaitStatus::Signaled(..))) => {
                return leave_as(status);
            }
            Ok(_) | Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => return 1,
        }
    }
}

/// Leaves the way the command did: with its exit status, or killed by its
/// signal. Returns the status to exit with when the signal does not end
/// this process.
fn leave_as(status: WaitStatus) -> i32 {
    match status {
        WaitStatus::Exited(_, code) => code,
        WaitStatus::Signaled(_, signal, _) => {
            let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
            // SAFETY: restoring the default action has no handler.
            let _ = unsafe { sigaction(signal, &default) };
            let mut only = SigSet::empty();
            only.add(signal);
            let _ = sigprocmask(SigmaskHow::SIG_UNBLOCK, Some(&only), None);
            let _ = nix::sys::signal::raise(signal);
            128 + signal as i32
        }
        _ => 1,
    }
}

extern "C" fn forward(
    signal: nix::libc::c_int,
    info: *mut nix::libc::siginfo_t,
    _: *mut nix::libc::c_void,
) {
    let sender = if info.is_null() {
        0
    } else {
        // SAFETY: the kernel passes a valid siginfo with SA_SIGINFO.
        unsafe { (*info).si_pid() }
    };
    let child = CHILD.load(Ordering::SeqCst);
    if child <= 0 {
        // The command has yet to start, so no signal to its group reached it.
        PENDING.store(signal, Ordering::SeqCst);
    } else if !to_the_whole_command(sender) {
        // SAFETY: kill(2) is async-signal-safe.
        #[expect(
            clippy::disallowed_methods,
            reason = "tool machinery: the tool parent passes a signal to the command, its child or (on Linux) its keeper's, by its pid"
        )]
        let _ = unsafe { nix::libc::kill(child, signal) };
    }
}

/// Whether a signal from `sender` came to the command's whole process group
/// or service scope, the command's shell with it, so passing it on would
/// give the command a second one: one from the process that runs tools
/// (this one's parent), which signals the group (`ops::kill_thread_processes`,
/// a timeout, an interrupt), from the kernel (a terminal's), or from the
/// service manager stopping the tool's scope. Async-signal-safe.
fn to_the_whole_command(sender: nix::libc::pid_t) -> bool {
    // SAFETY: getppid(2) is async-signal-safe.
    sender <= 0 || sender == unsafe { nix::libc::getppid() } || is_service_manager(sender)
}

#[cfg(target_os = "linux")]
fn is_service_manager(pid: nix::libc::pid_t) -> bool {
    // `/proc/<pid>/comm`, written out by hand: nothing here may allocate.
    let mut path = [0u8; 32];
    path[..6].copy_from_slice(b"/proc/");
    let mut digits = [0u8; 11];
    let mut count = 0;
    let mut rest = pid as u32;
    loop {
        digits[count] = b'0' + (rest % 10) as u8;
        count += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    let mut at = 6;
    for digit in digits[..count].iter().rev() {
        path[at] = *digit;
        at += 1;
    }
    for byte in b"/comm\0" {
        path[at] = *byte;
        at += 1;
    }
    // SAFETY: open(2), read(2) and close(2) are async-signal-safe, and
    // `path` is NUL-terminated.
    unsafe {
        let fd = nix::libc::open(
            path.as_ptr().cast(),
            nix::libc::O_RDONLY | nix::libc::O_CLOEXEC,
        );
        if fd < 0 {
            return false;
        }
        let mut comm = [0u8; 16];
        let read = nix::libc::read(fd, comm.as_mut_ptr().cast(), comm.len());
        nix::libc::close(fd);
        read == 8 && &comm[..8] == b"systemd\n"
    }
}

#[cfg(not(target_os = "linux"))]
fn is_service_manager(pid: nix::libc::pid_t) -> bool {
    // launchd.
    pid == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recorded session stays a tool's while its leader lives, or while
    /// its pid is held by nothing, kept for its members; a pid a new process
    /// took leads a new session.
    #[test]
    fn a_recorded_session_is_the_tools_until_its_leaders_pid_is_reused() {
        assert!(still_ours(Some(7), Some(7)));
        assert!(still_ours(Some(7), None));
        assert!(!still_ours(Some(7), Some(9)));
        assert!(!still_ours(None, Some(9)));

        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        assert!(!is_tool_session(pid as i32));
        record(pid);
        assert!(start_time(pid as i32).is_some());
        assert!(is_tool_session(pid as i32));
        let _ = child.kill();
        let _ = child.wait();
        // Gone: its pid kept for any member left.
        assert!(is_tool_session(pid as i32));
        // Its pid taken by a process that started at another time.
        let other = std::process::id() as i32;
        SESSIONS.lock().unwrap().push((other, Some(1)));
        assert!(!is_tool_session(other), "a reused pid leads a new session");
        assert!(
            !SESSIONS
                .lock()
                .unwrap()
                .iter()
                .any(|(session, _)| *session == other),
            "the stale record is dropped"
        );
        // A pid a new tool parent took, behind its old record: the new
        // record replaces the old, and the first lookup knows the session.
        SESSIONS.lock().unwrap().push((other, Some(1)));
        record(other as u32);
        assert!(is_tool_session(other), "the new session is the tool's");
        let records = SESSIONS
            .lock()
            .unwrap()
            .iter()
            .filter(|(session, _)| *session == other)
            .count();
        assert_eq!(records, 1);
    }
}
