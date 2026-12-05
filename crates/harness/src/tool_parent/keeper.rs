//! A tool command's keeper (Linux): a child subreaper between the tool
//! parent and the command's shell.
//!
//! A process whose parent exits becomes the child of its nearest ancestor
//! that is a subreaper, and above a tool command that is the service
//! manager, `systemd --user`. An agent that cleans up a server a command
//! left behind with `kill $pid $(ps -o ppid= -p $pid)` then signals the
//! service manager, and `kill -KILL` on it ends every service of the user,
//! River Pilot's daemon with them. The keeper is that nearest subreaper instead:
//! the processes a command leaves behind become its children. It never ends
//! on a signal it can catch: it reads each from a signalfd, reports it to
//! the process that runs tools (`reports`), which logs it, and goes on. It
//! leaves once it has no child left, so it holds nothing up: its own
//! process group, which the group kill after the command does not reach,
//! and the scope it runs in ends with the last of the processes it keeps.
//!
//! While the command's shell runs, a signal of `FORWARDED` sent to the
//! keeper alone is passed on to the shell, as the tool parent passes on its
//! own: signalling the shell's parent still ends the command.
//!
//! The tool parent stays the process that runs tools' child and leaves with
//! the command's status, which the keeper sends it as soon as the command
//! ends, so the command's result comes back as before. It is a subreaper
//! too: should the keeper be killed before it has sent the status, the
//! command becomes the tool parent's child, and its status the tool
//! parent's to read. So that this holds whenever the keeper goes, the
//! command runs only once the tool parent knows its pid (`start`), and the
//! keeper reaps it only once it has sent its status (`relay`). What that cannot
//! cover is a deliberate second kill: once the keeper is SIGKILLed, its
//! processes go up to the service manager again, and a later
//! `kill $(ps -o ppid= -p $pid)` reaches it.
//!
//! A seccomp filter that refused signals to the service manager would cover
//! that too, but installing one unprivileged needs `PR_SET_NO_NEW_PRIVS`,
//! inherited by the whole command, which turns off `sudo` and every other
//! setuid program for agents' commands.

use std::{
    ffi::OsStr,
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
        unix::process::CommandExt,
    },
    sync::OnceLock,
};

use nix::{
    errno::Errno,
    libc,
    sys::{
        signal::{
            SaFlags, SigAction, SigHandler, SigSet, SigmaskHow, Signal, sigaction, sigprocmask,
        },
        signalfd::{SfdFlags, SignalFd, siginfo},
        wait::{Id, WaitPidFlag, WaitStatus, waitid, waitpid},
    },
    unistd::{ForkResult, Pid, fork, getpgrp, setpgid},
};

use super::{FORWARDED, is_service_manager, leave_as, not_started, spawn, started, wait_for};

/// In a status the keeper sends: the command was killed by the signal in
/// the low byte, rather than exiting with the status there.
const SIGNALED: i32 = 0x100;
/// With `SIGNALED`: and it dumped core.
const CORE: i32 = 0x200;

/// The longest report: a write of at most `PIPE_BUF` bytes to a pipe is
/// atomic, so the reports of keepers that write at once never interleave.
/// A sender's command line that would make one longer is cut short.
const REPORT_MAX: usize = libc::PIPE_BUF;

static REPORTS: OnceLock<Option<RawFd>> = OnceLock::new();

/// The write end of the pipe the keepers of this process's tool commands
/// report the signals they get on, made with the thread that logs them the
/// first time a tool command starts. It stays open for the life of the
/// process, closed on exec except in a tool parent (`super::wrap`).
pub(super) fn reports() -> Option<RawFd> {
    *REPORTS.get_or_init(|| {
        let (read, write) = pipe()?;
        // A keeper never waits on a full pipe: the report is dropped. The
        // flag is on the pipe's write end itself, so every keeper's copy of
        // the descriptor has it, and this process never writes to it.
        // SAFETY: fcntl(2) on a descriptor this process owns.
        unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        std::thread::Builder::new()
            .name("tool keepers".to_owned())
            .spawn(move || log_reports(read))
            .ok()?;
        Some(write.into_raw_fd())
    })
}

/// A pipe, both ends closed on exec.
fn pipe() -> Option<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe2(2) writes two new descriptors into `fds`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } == -1 {
        return None;
    }
    // SAFETY: both are new descriptors that nothing else owns.
    Some(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Logs each report the keepers write on `read`: one line of tab-separated
/// fields, as `report` writes it.
fn log_reports(read: OwnedFd) {
    use std::io::BufRead;
    let reader = std::io::BufReader::new(std::fs::File::from(read));
    for line in reader.split(b'\n') {
        let Ok(line) = line else {
            return;
        };
        let line = String::from_utf8_lossy(&line);
        let mut fields = line.splitn(5, '\t');
        let thread = fields.next().unwrap_or_default();
        let keeper = fields.next().unwrap_or_default();
        let signal = fields.next().unwrap_or_default();
        let sender = fields.next().unwrap_or_default();
        let sender_command = fields.next().unwrap_or_default();
        tracing::warn!(
            thread = %thread,
            keeper = %keeper,
            signal = %signal,
            sender = %sender,
            sender_command,
            "a tool command's keeper got a signal and went on: the processes the command left \
             behind stay its own, and the service manager above it got nothing"
        );
    }
}

/// The tool parent, with a keeper: starts the keeper, which starts
/// `command` as its own child, and leaves as the command does. `reports` is
/// the descriptor the keeper reports on, as the tool parent got it.
pub(super) fn run(command: std::process::Command, reports: Option<RawFd>) -> i32 {
    let reports = reports.filter(|fd| is_pipe(*fd));
    if let Some(fd) = reports {
        // Neither the command nor anything it starts gets it.
        // SAFETY: fcntl(2) on a descriptor this process holds.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // Should the keeper go before the command, the command becomes this
    // process's child, its status this process's to read.
    let _ = nix::sys::prctl::set_child_subreaper(true);
    let Some((from_keeper, to_parent)) = pipe() else {
        return without_keeper(command, reports);
    };
    // Every signal is blocked across the fork: the keeper reads the ones
    // sent to it from a signalfd, and none sent before it has one is lost;
    // this process unblocks them again.
    let mut before = SigSet::empty();
    let _ = sigprocmask(
        SigmaskHow::SIG_SETMASK,
        Some(&SigSet::all()),
        Some(&mut before),
    );
    let group = getpgrp();
    // SAFETY: this process has one thread: it runs as a tool parent from
    // the start of `main`, before any thread starts (`run_or_enable`).
    match unsafe { fork() } {
        Ok(ForkResult::Child) => {
            drop(from_keeper);
            keep(command, to_parent, reports, group)
        }
        Ok(ForkResult::Parent { child }) => {
            let _ = sigprocmask(SigmaskHow::SIG_SETMASK, Some(&before), None);
            drop(to_parent);
            if let Some(fd) = reports {
                // SAFETY: the keeper has its own copy; this one is unused.
                unsafe { libc::close(fd) };
            }
            wait_for_keeper(from_keeper, child)
        }
        Err(_) => {
            let _ = sigprocmask(SigmaskHow::SIG_SETMASK, Some(&before), None);
            without_keeper(command, reports)
        }
    }
}

/// Whether `fd` is an open pipe: the descriptor a tool parent was told to
/// report on, and not one its variable names by chance.
fn is_pipe(fd: RawFd) -> bool {
    // SAFETY: fstat(2) writes at most a `stat` into `stat`.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstat(fd, &raw mut stat) }) == 0 && stat.st_mode & libc::S_IFMT == libc::S_IFIFO
}

/// The tool parent as it runs where no keeper can start: the command its
/// own child.
fn without_keeper(mut command: std::process::Command, reports: Option<RawFd>) -> i32 {
    if let Some(fd) = reports {
        // SAFETY: closing a descriptor nothing else here uses.
        unsafe { libc::close(fd) };
    }
    match spawn(&mut command) {
        Ok(pid) => {
            started(pid);
            wait_for(pid)
        }
        Err(status) => status,
    }
}

/// The tool parent's side: reads from the keeper the command's pid, then
/// its status, and leaves with that status.
fn wait_for_keeper(from_keeper: OwnedFd, keeper: Pid) -> i32 {
    let mut from_keeper = std::fs::File::from(from_keeper);
    let Some(pid) = word(&mut from_keeper) else {
        // The keeper went before it started the command.
        reap(keeper);
        return 1;
    };
    if pid <= 0 {
        // The command could not start: the keeper said why on stderr.
        return -pid;
    }
    let pid = Pid::from_raw(pid);
    started(pid);
    match word(&mut from_keeper) {
        Some(status) => leave_as(decode(pid, status)),
        None => {
            // The keeper went first. Once it is reaped, the command is this
            // process's child, a subreaper's, and its status this process's
            // to read.
            reap(keeper);
            wait_for(pid)
        }
    }
}

/// How the keeper sends the command's end, `status`: its exit status, or
/// its signal with `SIGNALED`, and `CORE` when it dumped core. `None` for a
/// status that is no end.
fn encode(status: WaitStatus) -> Option<i32> {
    match status {
        WaitStatus::Exited(_, code) => Some(code),
        WaitStatus::Signaled(_, signal, core) => {
            Some(SIGNALED | signal as i32 | if core { CORE } else { 0 })
        }
        _ => None,
    }
}

/// The end of command `pid` from what the keeper sent (`encode`).
fn decode(pid: Pid, sent: i32) -> WaitStatus {
    if sent & SIGNALED == 0 {
        return WaitStatus::Exited(pid, sent);
    }
    match Signal::try_from(sent & 0xff) {
        Ok(signal) => WaitStatus::Signaled(pid, signal, sent & CORE != 0),
        Err(_) => WaitStatus::Exited(pid, 1),
    }
}

/// One `i32` the keeper sent; `None` once it has closed its end.
fn word(from: &mut std::fs::File) -> Option<i32> {
    let mut bytes = [0; 4];
    from.read_exact(&mut bytes).ok()?;
    Some(i32::from_ne_bytes(bytes))
}

/// Writes `value` to the tool parent; a tool parent that has gone reads
/// nothing.
fn send(to: &OwnedFd, value: i32) {
    let bytes = value.to_ne_bytes();
    // SAFETY: write(2) of four bytes from a live buffer.
    let _ = unsafe { libc::write(to.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
}

/// Waits until child `pid` has ended and is reaped.
fn reap(pid: Pid) {
    while let Err(Errno::EINTR) = waitpid(pid, None) {}
}

/// The keeper: starts `command` in the tool parent's process `group`, tells
/// the tool parent its pid and then its status, and reaps every process
/// that becomes its child until none is left. Never returns.
fn keep(
    mut command: std::process::Command,
    to_parent: OwnedFd,
    reports: Option<RawFd>,
    group: Pid,
) -> ! {
    let _ = nix::sys::prctl::set_child_subreaper(true);
    // Out of the command's process group, which the process that runs tools
    // kills once the command is done: the keeper outlives that.
    let _ = setpgid(Pid::from_raw(0), Pid::from_raw(0));
    // Every signal has been blocked since before the fork (`run`).
    let signals = SignalFd::with_flags(&SigSet::all(), SfdFlags::SFD_CLOEXEC).ok();
    command.process_group(group.as_raw());
    // SAFETY: the closure runs in the child between fork and exec and calls
    // only sigemptyset(3) and sigprocmask(2), which are async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            // The command starts with no signal blocked, whatever the
            // keeper blocks.
            let mut none = std::mem::zeroed::<libc::sigset_t>();
            libc::sigemptyset(&raw mut none);
            if libc::sigprocmask(libc::SIG_SETMASK, &raw const none, std::ptr::null_mut()) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let Some(shell) = start(command, &to_parent, group) else {
        leave()
    };
    let mut to_parent = Some(to_parent);
    release();
    loop {
        relay(shell, &mut to_parent);
        match &signals {
            Some(signals) => {
                if let Ok(Some(signal)) = signals.read_signal() {
                    got(&signal, shell, to_parent.is_some(), reports);
                }
            }
            None => {
                // No signalfd: wait for a child to end instead, every signal
                // left blocked, and leave it for `relay` to reap.
                let flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT;
                if waitid(Id::All, flags) == Err(Errno::ECHILD) {
                    leave();
                }
            }
        }
    }
}

/// Starts `command` as the keeper's child, in the command's process
/// `group`, and has it run only once the tool parent has its pid: a command
/// that kills its keeper first thing is still the tool parent's to wait
/// for. Every signal stays blocked in the child until it runs the command,
/// and one sent to it, or to the group, while it waits is the command's
/// once it runs. Returns its pid, or `None` when it could not start, the
/// tool parent told so.
fn start(mut command: std::process::Command, to_parent: &OwnedFd, group: Pid) -> Option<Pid> {
    let not = |error: &std::io::Error| {
        send(to_parent, -not_started(command.get_program(), error));
        None
    };
    let Some((gate, open)) = pipe() else {
        return not(&std::io::Error::last_os_error());
    };
    // SAFETY: the keeper has one thread: the tool parent forked it before
    // starting any.
    match unsafe { fork() } {
        Ok(ForkResult::Child) => {
            drop(open);
            // In the command's group before the tool parent counts it
            // started: the keeper sets it too, whichever comes first.
            let _ = setpgid(Pid::from_raw(0), group);
            // The tool parent's handlers, inherited through the keeper,
            // would take a signal that comes while the command waits and
            // keep it from the command: it gets each as it would.
            let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
            for signal in FORWARDED {
                // SAFETY: restoring the default action has no handler.
                let _ = unsafe { sigaction(signal, &default) };
            }
            let mut byte = [0; 1];
            if std::fs::File::from(gate).read_exact(&mut byte).is_err() {
                // The keeper went before the tool parent had this pid: the
                // command does not run.
                // SAFETY: _exit(2) ends the process without running anything
                // else of the keeper's.
                unsafe { libc::_exit(1) }
            }
            let error = command.exec();
            let status = not_started(command.get_program(), &error);
            // SAFETY: as above.
            unsafe { libc::_exit(status) }
        }
        Ok(ForkResult::Parent { child }) => {
            drop(gate);
            let _ = setpgid(child, group);
            send(to_parent, child.as_raw());
            #[cfg(debug_assertions)]
            hold_for_test();
            // SAFETY: write(2) of one byte from a live buffer.
            let _ = unsafe { libc::write(open.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
            Some(child)
        }
        Err(errno) => not(&std::io::Error::from(errno)),
    }
}

/// In a debug build, the variable that holds the keeper with its command
/// started but not yet run, for a test: it names a file, which the keeper
/// creates with `.held` added once it holds, and which the test creates to
/// let it go on.
#[cfg(debug_assertions)]
pub(crate) const HOLD_ENV: &str = "RIVER_PILOT_TEST_TOOL_KEEPER_HOLD";

#[cfg(debug_assertions)]
fn hold_for_test() {
    let Some(release) = std::env::var_os(HOLD_ENV) else {
        return;
    };
    let mut held = release.clone();
    held.push(".held");
    let _ = std::fs::write(&held, "");
    while !std::path::Path::new(&release).exists() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Reaps every child of the keeper's that has ended, first sending the
/// tool parent the status of its command, `shell`, while it still waits for
/// one: a status is reaped only once it is sent, so a keeper killed at any
/// point leaves it to the tool parent. Ends the keeper once no child is
/// left.
fn relay(shell: Pid, to_parent: &mut Option<OwnedFd>) {
    loop {
        let flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT;
        match waitid(Id::All, flags) {
            Ok(WaitStatus::StillAlive) => return,
            Ok(status) => {
                let Some(pid) = status.pid() else {
                    return;
                };
                if pid == shell
                    && let Some(to) = to_parent.take()
                    && let Some(sent) = encode(status)
                {
                    send(&to, sent);
                }
                reap(pid);
            }
            Err(Errno::EINTR) => continue,
            // No child left.
            Err(_) => leave(),
        }
    }
}

/// What the keeper does with a signal it read: passes one of `FORWARDED`
/// on to the command's `shell` while it runs, as the tool parent does, and
/// reports every one but a child's end, the service manager's, and its own.
fn got(signal: &siginfo, shell: Pid, running: bool, reports: Option<RawFd>) {
    let number = signal.ssi_signo as i32;
    if number == libc::SIGCHLD {
        return;
    }
    let sender = signal.ssi_pid as i32;
    // The service manager stopping the tool's scope signals every process
    // in it, the command's with the keeper's; the keeper's own are the
    // SIGPIPE of a report to a tool parent that has gone.
    if sender > 0 && (is_service_manager(sender) || sender == std::process::id() as i32) {
        return;
    }
    if running
        && sender > 0
        && FORWARDED
            .iter()
            .any(|forwarded| *forwarded as i32 == number)
    {
        // SAFETY: kill(2) on the command this keeper started.
        #[expect(
            clippy::disallowed_methods,
            reason = "tool machinery: the keeper passes a signal to its own child, the command's shell, by its pid"
        )]
        let _ = unsafe { libc::kill(shell.as_raw(), number) };
    }
    if let Some(fd) = reports {
        report(fd, number, sender);
    }
}

/// Reports signal `number` from `sender` on `fd`: one line of the thread's
/// id, the keeper's pid, the signal, the sender's pid and its command line,
/// as far as it can still be read, separated by tabs.
fn report(fd: RawFd, number: i32, sender: i32) {
    let thread = std::env::var_os(crate::ops::THREAD_ENV).unwrap_or_default();
    let name = Signal::try_from(number).map_or_else(
        |_| format!("signal {number}"),
        |signal| signal.as_str().to_owned(),
    );
    let mut line = Vec::new();
    line.extend(field(thread.as_encoded_bytes()));
    line.push(b'\t');
    line.extend(std::process::id().to_string().bytes());
    line.push(b'\t');
    line.extend(name.bytes());
    line.push(b'\t');
    line.extend(sender.to_string().bytes());
    line.push(b'\t');
    line.extend(field(&command_line(sender)));
    line.truncate(REPORT_MAX - 1);
    line.push(b'\n');
    // SAFETY: write(2) from a live buffer; the descriptor does not block.
    let _ = unsafe { libc::write(fd, line.as_ptr().cast(), line.len()) };
}

/// `bytes` as one field of a report: no tab or line break in it.
fn field(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    bytes.iter().map(|byte| {
        if matches!(byte, b'\t' | b'\n' | b'\r') {
            b' '
        } else {
            *byte
        }
    })
}

/// Process `pid`'s command line, its arguments separated by spaces, or its
/// name when it has none; empty when it cannot be read.
fn command_line(pid: i32) -> Vec<u8> {
    if pid <= 0 {
        return Vec::new();
    }
    let arguments = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let joined: Vec<u8> = arguments
        .split(|byte| *byte == 0)
        .filter(|argument| !argument.is_empty())
        .collect::<Vec<_>>()
        .join(&b' ');
    if !joined.is_empty() {
        return joined;
    }
    let mut name = std::fs::read(format!("/proc/{pid}/comm")).unwrap_or_default();
    name.retain(|byte| *byte != b'\n');
    name
}

/// Lets go of what the keeper got from the tool parent and holds no use
/// for: the command's input and output, and its directory, so the keeper
/// keeps no file of the command open and no directory busy.
fn release() {
    let Ok(null) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
    else {
        return;
    };
    for fd in 0..=2 {
        // SAFETY: dup2(2) onto the standard descriptors.
        unsafe { libc::dup2(null.as_raw_fd(), fd) };
    }
    let _ = std::env::set_current_dir(OsStr::new("/"));
}

/// Ends the keeper at once, as nothing of the tool parent's process it was
/// forked from is its own to clean up.
fn leave() -> ! {
    // SAFETY: _exit(2) ends the process without running anything else.
    unsafe { libc::_exit(0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every end of a command reaches the tool parent as it was.
    #[test]
    fn a_command_s_end_reaches_the_tool_parent_as_it_was() {
        let pid = Pid::from_raw(42);
        for status in [
            WaitStatus::Exited(pid, 0),
            WaitStatus::Exited(pid, 5),
            WaitStatus::Exited(pid, 255),
            WaitStatus::Signaled(pid, Signal::SIGKILL, false),
            WaitStatus::Signaled(pid, Signal::SIGSEGV, true),
            WaitStatus::Signaled(pid, Signal::SIGTERM, false),
        ] {
            let sent = encode(status).unwrap();
            assert_eq!(decode(pid, sent), status);
        }
        assert_eq!(encode(WaitStatus::StillAlive), None);
    }
}
