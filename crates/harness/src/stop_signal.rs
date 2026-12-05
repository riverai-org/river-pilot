//! The signals that stop a daemon, SIGTERM and SIGINT, each with the process
//! that sent it, so the daemon can say who stopped it and refuse a stop
//! from one of its own tool commands.
//!
//! A sender is outside the daemon's tool commands only when that is proved
//! (`Origin`). What a tool command started cannot lose its session, which
//! its tool parent leads (`tool_parent::wrap`), nor, on Linux, its tool's
//! scope: a sender in either is a tool command's, its tool parent gone or
//! not. So is one in this daemon's own session, when it leads one (a
//! service's daemon does), or carrying a thread's tool mark. All of these
//! are this daemon's own, recorded as it made them: another daemon's tool
//! scope, session, tool parent or mark is not, nor is the service a daemon
//! inherits from another daemon's tool command that started it. Its cgroup
//! proves nothing either, as a subreaper may adopt such a daemon, so this
//! daemon's own service is no evidence. Any other sender is
//! outside only when its ancestry, read whole, reaches the daemon's own
//! parent (its service manager or restart loop) or the root of the process
//! tree without passing the daemon or a tool parent. A sender that cannot
//! be read whole, gone before it is seen as a `pkill` or a one-shot `kill`
//! may be, or with an ancestor gone, is unidentified, and its stop is
//! refused too. Every stop River Pilot sends keeps its sender there: the service
//! manager, launchd, a terminal's shell, `river-pilot-daemon stop`, which waits
//! for the daemon to be gone. A stop the daemon refuses comes again from
//! the service manager as SIGKILL after its timeout, which the store
//! survives.
//!
//! On macOS the kernel keeps one sender for each process, not one for each
//! signal: a caught signal sets it as it is sent, a child's exit sets it to
//! that child's pid with a child's `si_code`, and the next handler to run is
//! given whatever it holds. A child that exits between a stop being sent and
//! the stop being delivered takes its sender's place. The handler sees that
//! `si_code` and reports the sender as lost, so the stop is unidentified and
//! refused, as it was when that child was taken for its sender, which no
//! longer happens. Linux keeps each pending signal's own sender.
//!
//! This guards against accidents, not against intent: `pkill` or `pgrep`
//! matching the daemon, a tool's command signalling the wrong process, a
//! sender gone before it is seen. A process of the same user that means to
//! stop the daemon always can, through its service manager
//! (`systemctl --user stop`, `launchctl kill`) or by removing its files,
//! and a tool's process that leaves its tool's session on purpose
//! (`setsid`) and is orphaned, outside a tool scope, is not told from one
//! outside: no sender check could stop either.

use std::{
    collections::BTreeSet,
    os::fd::{FromRawFd, OwnedFd},
    sync::atomic::{AtomicI32, AtomicU32, Ordering},
    sync::{Mutex, OnceLock},
};

use anyhow::{Context, Result};
use nix::{
    errno::Errno,
    libc,
    sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction},
};
use tokio::io::AsyncReadExt;

/// The write end of the pipe the handler reports each signal on; -1 until
/// `listen`.
static REPORTS: AtomicI32 = AtomicI32::new(-1);

/// For each stop signal, SIGTERM then SIGINT, the sender of the latest one
/// the pipe had no room for (`encode`); 0 when none was lost. A flood of one
/// signal cannot hide the other, nor the last of its own.
static OVERFLOW: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];

/// How many reports the pipe had no room for.
static LOST: AtomicU32 = AtomicU32::new(0);

/// A stop signal the daemon got.
#[derive(Clone, Debug)]
pub struct Stop {
    pub signal: Signal,
    pub sender: Sender,
}

/// The process that sent a signal, as far as it can still be seen.
#[derive(Clone, Debug)]
pub struct Sender {
    /// Its pid; 0 for the kernel, as a terminal's Ctrl-C; -1 when the
    /// kernel lost it (`lost_sender`).
    pub pid: i32,
    /// Its command line, while it runs.
    pub command: Option<String>,
    /// The tool scope it runs in (Linux), `river-pilot-tool-….scope`.
    pub scope: Option<String>,
    /// Where it came from, as far as that could be proved.
    pub origin: Origin,
}

/// Where a signal came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The kernel, as a terminal's interrupt.
    Kernel,
    /// A process proved to be outside the daemon's tool commands.
    Outside,
    /// One of the daemon's tool commands, or something one started; why.
    Tool(String),
    /// A process that could not be told apart from a tool command; why.
    Unidentified(String),
}

impl Sender {
    /// Whether the signal stops the daemon: it came from the kernel or from
    /// a process proved to be outside its tool commands.
    pub fn stops(&self) -> bool {
        matches!(self.origin, Origin::Kernel | Origin::Outside)
    }
}

impl std::fmt::Display for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.origin == Origin::Kernel {
            return write!(f, "the kernel (a terminal's interrupt, say)");
        }
        if self.pid < 0 {
            write!(f, "an unknown sender")?;
        } else {
            write!(f, "pid {}", self.pid)?;
        }
        if let Some(command) = &self.command {
            write!(f, " ({command})")?;
        }
        match &self.origin {
            Origin::Kernel | Origin::Outside => Ok(()),
            Origin::Tool(why) => write!(f, ", a tool command: {why}"),
            Origin::Unidentified(why) => write!(f, ", unidentified: {why}"),
        }
    }
}

/// The stop signals this process gets from now on, in place of their
/// default action.
pub struct Stops {
    reports: tokio::net::unix::pipe::Receiver,
    /// The overflow slot `next` looks at first, so neither signal's flood
    /// starves the other's.
    turn: usize,
}

/// Takes over SIGTERM and SIGINT for this process: from now on each one is
/// a `Stop` from `Stops::next`, and nothing else.
pub fn listen() -> Result<Stops> {
    let _ = CONTEXT.get_or_init(Ours::of_this_process);
    let (write, reports) =
        tokio::net::unix::pipe::pipe().context("creating the stop-signal pipe")?;
    let write = write
        .into_nonblocking_fd()
        .context("taking the stop-signal pipe's write end")?;
    let old = REPORTS.swap(std::os::fd::IntoRawFd::into_raw_fd(write), Ordering::SeqCst);
    if old >= 0 {
        // SAFETY: `old` is the write end an earlier `listen` owned.
        drop(unsafe { OwnedFd::from_raw_fd(old) });
    }
    let action = SigAction::new(
        SigHandler::SigAction(report),
        SaFlags::SA_RESTART | SaFlags::SA_SIGINFO,
        SigSet::empty(),
    );
    for signal in [Signal::SIGTERM, Signal::SIGINT] {
        // SAFETY: `report` calls only write(2) and reads and restores errno,
        // all async-signal-safe.
        unsafe { sigaction(signal, &action) }.with_context(|| format!("handling {signal}"))?;
    }
    Ok(Stops { reports, turn: 0 })
}

impl Stops {
    /// The next stop signal, with its sender. One the pipe had no room for
    /// comes first, so a backlog never holds it up.
    pub async fn next(&mut self) -> Result<Stop> {
        let (signal, sender) = match self.overflowed() {
            Some(overflowed) => overflowed,
            None => {
                let mut record = [0u8; 8];
                self.reports
                    .read_exact(&mut record)
                    .await
                    .context("reading a stop signal")?;
                let signal = i32::from_ne_bytes(record[..4].try_into().expect("four bytes"));
                let sender = i32::from_ne_bytes(record[4..].try_into().expect("four bytes"));
                (signal, sender)
            }
        };
        let signal = Signal::try_from(signal).context("an unknown stop signal")?;
        let sender = match decode(sender) {
            Reported::Sender(pid) => tokio::task::spawn_blocking(move || self::sender(pid))
                .await
                .context("looking up a signal's sender")?,
            Reported::Lost { child } => lost_sender(child),
        };
        Ok(Stop { signal, sender })
    }

    /// How many stop signals the pipe had no room for since the last call:
    /// their senders are unknown, all but the latest of each signal's.
    pub fn lost(&self) -> u32 {
        LOST.swap(0, Ordering::SeqCst)
    }

    /// The latest stop signal the pipe had no room for, with its sender,
    /// the two signals' slots taken in turn.
    fn overflowed(&mut self) -> Option<(i32, i32)> {
        const SIGNALS: [Signal; 2] = [Signal::SIGTERM, Signal::SIGINT];
        for offset in 0..SIGNALS.len() {
            let index = (self.turn + offset) % SIGNALS.len();
            let sender = OVERFLOW[index].swap(0, Ordering::SeqCst);
            if sender != 0 {
                self.turn = index + 1;
                return Some((SIGNALS[index] as i32, sender));
            }
        }
        None
    }
}

/// A signal's sender as the handler reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reported {
    /// The pid the kernel gave as its sender; 0 for the kernel itself.
    Sender(i32),
    /// The kernel gave child `child`'s exit in place of its sender.
    Lost { child: i32 },
}

/// `reported` as one nonzero number, for the pipe and `OVERFLOW`: a
/// sender's pid plus one, or a lost sender's child's pid plus one, negated.
fn encode(reported: Reported) -> i32 {
    match reported {
        Reported::Sender(pid) => pid.max(0).saturating_add(1),
        Reported::Lost { child } => -(child.max(0).saturating_add(1)),
    }
}

fn decode(encoded: i32) -> Reported {
    if encoded < 0 {
        Reported::Lost {
            child: -(encoded + 1),
        }
    } else {
        Reported::Sender(encoded.saturating_sub(1))
    }
}

/// What the kernel's `si_pid` and `si_code` for a stop signal say of its
/// sender. A child's `si_code` on a SIGTERM or SIGINT is macOS's: the
/// process's one sender slot was taken by that child's exit after the
/// signal was sent (XNU's `proc_exit` sets it, `sendsig` hands it over), so
/// `si_pid` is the child's, not the sender's. Linux never sets one there.
fn reported(pid: i32, code: i32) -> Reported {
    if matches!(code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED) {
        Reported::Lost { child: pid }
    } else {
        Reported::Sender(pid)
    }
}

/// A sender the kernel lost, child `child`'s exit given in its place: it
/// cannot be told from a tool command, and is not that child.
fn lost_sender(child: i32) -> Sender {
    Sender {
        pid: -1,
        command: None,
        scope: None,
        origin: Origin::Unidentified(format!(
            "the kernel lost it, reporting the exit of child {child} in its place, as macOS does when a child exits before a signal is delivered"
        )),
    }
}

extern "C" fn report(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    let saved = Errno::last_raw();
    let sender = if info.is_null() {
        Reported::Sender(0)
    } else {
        // SAFETY: the kernel passes a valid siginfo with SA_SIGINFO.
        let (pid, code) = unsafe { ((*info).si_pid(), (*info).si_code) };
        reported(pid, code)
    };
    send_report(signal, encode(sender));
    Errno::set_raw(saved);
}

/// Writes a report for `Stops::next`: async-signal-safe, for `report`.
fn send_report(signal: libc::c_int, sender: i32) {
    let fd = REPORTS.load(Ordering::SeqCst);
    if fd >= 0 {
        let mut record = [0u8; 8];
        record[..4].copy_from_slice(&signal.to_ne_bytes());
        record[4..].copy_from_slice(&sender.to_ne_bytes());
        // SAFETY: write(2) is async-signal-safe, and eight bytes to a pipe
        // are written whole or not at all.
        let written = unsafe { libc::write(fd, record.as_ptr().cast(), record.len()) };
        if written != record.len() as isize {
            // No room: keep this one, the latest, where `next` looks first.
            let slot = usize::from(signal == libc::SIGINT);
            OVERFLOW[slot].store(sender, Ordering::SeqCst);
            LOST.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// Reports stop `signal`, SIGTERM or SIGINT, as sent by this process
/// itself, to `Stops::next`, as the handler does for one the kernel names
/// this process as the sender of: for a test that stops a daemon it runs in
/// its own process. Such a test does not signal itself with kill(2). On
/// macOS a child's exit before the signal is delivered takes its sender's
/// place (`reported`), and the daemon, which starts programs and so has
/// children exiting, then refuses the stop as unidentified.
#[cfg(any(test, feature = "testing"))]
pub fn report_from_this_process(signal: libc::c_int) -> Result<()> {
    anyhow::ensure!(
        signal == libc::SIGTERM || signal == libc::SIGINT,
        "{signal} is no stop signal"
    );
    anyhow::ensure!(
        REPORTS.load(Ordering::SeqCst) >= 0,
        "nothing listens for stop signals yet (`listen`)"
    );
    send_report(signal, encode(Reported::Sender(std::process::id() as i32)));
    Ok(())
}

/// What this process knows of itself, read once in `listen`.
struct Ours {
    /// This process.
    own: i32,
    /// Its parent: the service manager, launchd, or the restart loop.
    parent: i32,
    /// Whether it leads its own session, as a service the manager started
    /// does: then every other process in the session is one it started.
    leads_session: bool,
}

impl Ours {
    fn of_this_process() -> Self {
        let own = std::process::id() as i32;
        let parent = System.process(own).map_or(1, |process| process.parent);
        let leads_session = System.session(own) == Some(own);
        Self {
            own,
            parent,
            leads_session,
        }
    }
}

static CONTEXT: OnceLock<Ours> = OnceLock::new();

/// The `river-pilot-tool-….scope` units this process made for its tool commands
/// (`isolation`). Each name is a fresh UUID, never made again, so a name
/// alone tells this process's scope from another daemon's: a daemon a tool
/// command of another daemon started, such as a test's or a dev build's,
/// runs in that daemon's scope, and so do the commands that stop it.
static SCOPES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// The threads whose tool commands this process marked (`ops::mark_tool`).
/// Another daemon's marks, inherited by a daemon one of its tool commands
/// started, are not this one's.
static MARKS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Records that this process made tool scope `unit`.
pub fn record_scope(unit: &str) {
    if let Ok(mut scopes) = SCOPES.lock() {
        scopes.insert(unit.to_owned());
    }
}

/// Records that this process marks thread `thread`'s tool commands.
pub fn record_mark(thread: &str) {
    if let Ok(mut marks) = MARKS.lock() {
        marks.insert(thread.to_owned());
    }
}

/// A process, as one read of it saw it.
#[derive(Clone, Debug)]
struct Process {
    parent: i32,
    command: Option<String>,
}

/// Where processes are read from: the system, or a test's table.
trait Processes {
    /// Process `pid`, or `None` when it cannot be read.
    fn process(&self, pid: i32) -> Option<Process>;
    /// Its session; `None` when it cannot be read.
    fn session(&self, pid: i32) -> Option<i32>;
    /// Whether `session` is one a tool command of this process leads: its
    /// leader, a tool parent this process started, alive or gone.
    fn tool_session(&self, session: i32) -> bool;
    /// Whether this process made tool scope `unit`.
    fn own_scope(&self, unit: &str) -> bool;
    /// Its cgroup's path (Linux); `None` when it cannot be read, or on a
    /// system without cgroups.
    fn cgroup(&self, pid: i32) -> Option<String>;
    /// Whether cgroups tell processes apart here: on Linux, a process
    /// whose cgroup cannot be read is gone.
    fn has_cgroups(&self) -> bool;
    /// Whether its environment carries the tool mark (`ops::THREAD_ENV`)
    /// of a thread whose tool commands this process marked, as far as it
    /// can be read.
    fn marked(&self, pid: i32) -> bool;
}

/// What can still be seen of process `pid`, which sent this process a
/// signal.
pub fn sender(pid: i32) -> Sender {
    let ours = CONTEXT.get_or_init(Ours::of_this_process);
    classify(&System, ours, pid)
}

fn classify(processes: &impl Processes, ours: &Ours, pid: i32) -> Sender {
    let sender = |command: Option<String>, scope: Option<String>, origin: Origin| Sender {
        pid,
        command,
        scope,
        origin,
    };
    let command = || processes.process(pid).and_then(|process| process.command);
    let gone = || Origin::Unidentified("it was gone before it could be seen".into());
    if pid <= 0 {
        return sender(None, None, Origin::Kernel);
    }
    if pid == ours.own {
        return sender(None, None, Origin::Outside);
    }
    // Its cgroup first: one of this daemon's tool scopes decides it with
    // nothing else read. Another daemon's tool scope decides nothing: a
    // daemon that one of its tool commands started runs there too, beside
    // what stops it.
    let cgroup = processes.cgroup(pid);
    if processes.has_cgroups() && cgroup.is_none() {
        return sender(None, None, gone());
    }
    let scope = cgroup.as_deref().and_then(tool_scope);
    if let Some(unit) = &scope
        && processes.own_scope(unit)
    {
        let why = format!("it runs in tool scope {unit}");
        return sender(command(), scope, Origin::Tool(why));
    }
    // Its session, which it keeps whatever becomes of its parents.
    let Some(session) = processes.session(pid) else {
        return sender(None, scope, gone());
    };
    if processes.tool_session(session) {
        let why = format!("it runs in tool session {session}");
        return sender(command(), scope, Origin::Tool(why));
    }
    if ours.leads_session && session == ours.own {
        let why = "it runs in this daemon's own session".to_owned();
        return sender(command(), scope, Origin::Tool(why));
    }
    let Some(first) = processes.process(pid) else {
        return sender(None, scope, gone());
    };
    let command = first.command.clone();
    if processes.marked(pid) {
        let why = "it carries the tool mark of one of this daemon's threads".to_owned();
        return sender(command, scope, Origin::Tool(why));
    }
    // Its ancestry, read whole, up to the daemon's own parent or the root.
    // A tool parent on the way is this daemon's only when it is one this
    // daemon started, the leader of one of its tool sessions: another
    // daemon's is just a process.
    let mut seen = std::collections::HashSet::new();
    let mut current = pid;
    let mut process = first;
    loop {
        if current == ours.own {
            let why = "it descends from this daemon".to_owned();
            return sender(command, scope, Origin::Tool(why));
        }
        if processes.tool_session(current) {
            let why = format!("it descends from tool parent {current}");
            return sender(command, scope, Origin::Tool(why));
        }
        if current == ours.parent || current == 1 || process.parent <= 0 {
            return sender(command, scope, Origin::Outside);
        }
        if !seen.insert(current) || seen.len() > 4096 {
            let why = "its ancestry loops".to_owned();
            return sender(command, scope, Origin::Unidentified(why));
        }
        current = process.parent;
        process = match processes.process(current) {
            Some(process) => process,
            None => {
                let why =
                    format!("its ancestor {current} was gone before its ancestry could be read");
                return sender(command, scope, Origin::Unidentified(why));
            }
        };
    }
}

/// The `river-pilot-tool-….scope` in cgroup path `cgroup`, if any.
fn tool_scope(cgroup: &str) -> Option<String> {
    cgroup
        .split('/')
        .find(|unit| unit.starts_with("river-pilot-tool-") && unit.ends_with(".scope"))
        .map(str::to_owned)
}

/// Whether process `pid` is `ancestor` or descends from it: `Some(false)`
/// only when its ancestry, read whole, reaches the root without it, `None`
/// when that could not be read.
pub fn descends_from(pid: i32, ancestor: i32) -> Option<bool> {
    let mut seen = std::collections::HashSet::new();
    let mut current = pid;
    loop {
        if current == ancestor {
            return Some(true);
        }
        let process = System.process(current)?;
        if current == 1 || process.parent <= 0 {
            return Some(false);
        }
        if !seen.insert(current) {
            return None;
        }
        current = process.parent;
    }
}

/// Process `pid`'s session; `None` when it is gone.
fn session_of(pid: i32) -> Option<i32> {
    // SAFETY: getsid(2) only reads.
    let session = unsafe { libc::getsid(pid) };
    (session >= 0).then_some(session)
}

/// The processes of the running system.
struct System;

#[cfg(target_os = "linux")]
impl Processes for System {
    fn process(&self, pid: i32) -> Option<Process> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name, in parentheses, may hold anything; the fields
        // after its last `)` are the state, then the parent.
        let (_, rest) = stat.rsplit_once(')')?;
        let parent = rest.split_whitespace().nth(1)?.parse().ok()?;
        let command = std::fs::read(format!("/proc/{pid}/cmdline"))
            .ok()
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .split('\0')
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|command| !command.is_empty());
        Some(Process { parent, command })
    }

    fn session(&self, pid: i32) -> Option<i32> {
        session_of(pid)
    }

    fn tool_session(&self, session: i32) -> bool {
        crate::tool_parent::is_tool_session(session)
    }

    fn cgroup(&self, pid: i32) -> Option<String> {
        let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
        Some(
            cgroup
                .lines()
                .find_map(|line| line.strip_prefix("0::"))
                .unwrap_or_default()
                .to_owned(),
        )
    }

    fn has_cgroups(&self) -> bool {
        true
    }

    fn own_scope(&self, unit: &str) -> bool {
        SCOPES.lock().is_ok_and(|scopes| scopes.contains(unit))
    }

    fn marked(&self, pid: i32) -> bool {
        let marker = format!("{}=", crate::ops::THREAD_ENV);
        let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) else {
            return false;
        };
        let Ok(marks) = MARKS.lock() else {
            return false;
        };
        environ
            .split(|byte| *byte == 0)
            .filter_map(|var| var.strip_prefix(marker.as_bytes()))
            .any(|thread| marks.contains(String::from_utf8_lossy(thread).as_ref()))
    }
}

#[cfg(not(target_os = "linux"))]
impl Processes for System {
    /// Read from the kernel in this process, starting no program: the stop
    /// path must not wait on one. The parent from
    /// `proc_pidinfo(PROC_PIDT_SHORTBSDINFO)`, which any process may read of
    /// any other, launchd and other users' included (the full
    /// `PROC_PIDTBSDINFO` refuses those); the command line from
    /// `sysctl(KERN_PROCARGS2)`, or the short name where that is refused.
    fn process(&self, pid: i32) -> Option<Process> {
        // SAFETY: an all-zero `proc_bsdshortinfo` is a valid value for
        // `proc_pidinfo` to fill, which writes at most `size` bytes.
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdshortinfo>()).ok()?;
        // SAFETY: `info` has `size` writable bytes.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDT_SHORTBSDINFO,
                0,
                (&raw mut info).cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        let parent = i32::try_from(info.pbsi_ppid).ok()?;
        let command = command_line(pid).or_else(|| {
            let name: Vec<u8> = info
                .pbsi_comm
                .iter()
                .take_while(|byte| **byte != 0)
                .map(|byte| *byte as u8)
                .collect();
            Some(String::from_utf8_lossy(&name).into_owned()).filter(|name| !name.is_empty())
        });
        Some(Process { parent, command })
    }

    fn session(&self, pid: i32) -> Option<i32> {
        session_of(pid)
    }

    fn tool_session(&self, session: i32) -> bool {
        crate::tool_parent::is_tool_session(session)
    }

    fn cgroup(&self, _pid: i32) -> Option<String> {
        None
    }

    fn has_cgroups(&self) -> bool {
        false
    }

    fn own_scope(&self, _unit: &str) -> bool {
        false
    }

    fn marked(&self, _pid: i32) -> bool {
        // macOS shows no process another's environment.
        false
    }
}

/// The command line of `pid`, its arguments joined by spaces, as `ps`
/// shows it; `None` when this user may not read it or the process has
/// exited.
#[cfg(not(target_os = "linux"))]
fn command_line(pid: i32) -> Option<String> {
    let command = arguments(pid)?
        .iter()
        .map(|argument| argument.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    (!command.is_empty()).then_some(command)
}

/// The arguments `pid` was started with, its program's name first, as it
/// passed them, read in this process (`/proc/<pid>/cmdline`). `None` when
/// this user may not read them, or the process shows none: it has exited,
/// is a zombie, or is between the two halves of an exec.
#[cfg(target_os = "linux")]
pub fn arguments(pid: i32) -> Option<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStrExt as _;

    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let bytes = bytes.strip_suffix(b"\0").unwrap_or(&bytes);
    (!bytes.is_empty()).then(|| {
        bytes
            .split(|byte| *byte == 0)
            .map(|argument| std::ffi::OsStr::from_bytes(argument).to_owned())
            .collect()
    })
}

/// The arguments `pid` was started with, its program's name first, as it
/// passed them, read in this process (`sysctl(KERN_PROCARGS2)`). `None`
/// when this user may not read them, or the process shows none: it has
/// exited, or is a zombie. `KERN_PROCARGS2` lays out `argc`, the executable
/// path, NUL padding, then `argc` arguments, each NUL-terminated.
#[cfg(not(target_os = "linux"))]
pub fn arguments(pid: i32) -> Option<Vec<std::ffi::OsString>> {
    use std::os::unix::ffi::OsStrExt as _;

    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `mib` names two valid levels, `argmax` is a writable c_int, and
    // `size` holds its size; nothing is written to the kernel.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut argmax).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 || argmax <= 0 {
        return None;
    }
    let mut buffer = vec![0u8; usize::try_from(argmax).ok()?];
    let mut size = buffer.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: `buffer` has `size` writable bytes; sysctl writes at most that
    // many and stores the length it wrote back into `size`.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    let argc = usize::try_from(i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?)).ok()?;
    let rest = &buffer[4..];
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let strings_start = path_end + rest[path_end..].iter().position(|byte| *byte != 0)?;
    let arguments: Vec<std::ffi::OsString> = rest[strings_start..]
        .split(|byte| *byte == 0)
        .take(argc)
        .map(|argument| std::ffi::OsStr::from_bytes(argument).to_owned())
        .collect();
    (!arguments.is_empty()).then_some(arguments)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// A process table a test lays out.
    #[derive(Default)]
    struct Table {
        processes: HashMap<i32, Process>,
        sessions: HashMap<i32, i32>,
        tool_sessions: Vec<i32>,
        own_scopes: Vec<String>,
        cgroups: HashMap<i32, String>,
        marked: Vec<i32>,
        has_cgroups: bool,
    }

    impl Table {
        /// Process `pid` under `parent` in session `session`.
        fn with(mut self, pid: i32, parent: i32, session: i32, command: &str) -> Self {
            self.processes.insert(
                pid,
                Process {
                    parent,
                    command: Some(command.to_owned()),
                },
            );
            self.sessions.insert(pid, session);
            self
        }

        fn in_cgroup(mut self, pid: i32, cgroup: &str) -> Self {
            self.has_cgroups = true;
            self.cgroups.insert(pid, cgroup.to_owned());
            self
        }

        fn in_group_scope(mut self, pids: &[i32], cgroup: &str) -> Self {
            for pid in pids {
                self = self.in_cgroup(*pid, cgroup);
            }
            self
        }

        fn without(mut self, pid: i32) -> Self {
            self.processes.remove(&pid);
            self.sessions.remove(&pid);
            self
        }
    }

    impl Processes for Table {
        fn process(&self, pid: i32) -> Option<Process> {
            self.processes.get(&pid).cloned()
        }

        fn session(&self, pid: i32) -> Option<i32> {
            self.sessions.get(&pid).copied()
        }

        fn tool_session(&self, session: i32) -> bool {
            self.tool_sessions.contains(&session)
        }

        fn own_scope(&self, unit: &str) -> bool {
            self.own_scopes.iter().any(|scope| scope == unit)
        }

        fn cgroup(&self, pid: i32) -> Option<String> {
            self.cgroups.get(&pid).cloned()
        }

        fn has_cgroups(&self) -> bool {
            self.has_cgroups
        }

        fn marked(&self, pid: i32) -> bool {
            self.marked.contains(&pid)
        }
    }

    const DAEMON: i32 = 100;
    const MANAGER: i32 = 50;
    const TOOL_PARENT: i32 = 200;
    const TERMINAL: i32 = 300;

    fn ours(leads_session: bool) -> Ours {
        Ours {
            own: DAEMON,
            parent: MANAGER,
            leads_session,
        }
    }

    /// The daemon under its manager under init; a tool command in its
    /// tool parent's session under the daemon; a terminal's `kill`.
    fn system() -> Table {
        let mut table = Table::default()
            .with(1, 0, 1, "init")
            .with(MANAGER, 1, MANAGER, "systemd --user")
            .with(DAEMON, MANAGER, DAEMON, "river-pilot-daemon run")
            .with(
                TOOL_PARENT,
                DAEMON,
                TOOL_PARENT,
                "river-pilot-daemon --river-pilot-tool-parent",
            )
            .with(201, TOOL_PARENT, TOOL_PARENT, "bash -lc kill $PPID")
            .with(TERMINAL, 1, TERMINAL, "bash")
            .with(301, TERMINAL, TERMINAL, "kill -TERM 100");
        table.tool_sessions.push(TOOL_PARENT);
        table
    }

    fn origin(table: &Table, ours: &Ours, pid: i32) -> Origin {
        classify(table, ours, pid).origin
    }

    #[test]
    fn only_a_sender_proved_outside_stops_the_daemon() {
        let table = system();
        let ours = ours(true);
        assert_eq!(origin(&table, &ours, 0), Origin::Kernel);
        // The manager itself, and a terminal's `kill` whose ancestry reaches
        // init without passing the daemon.
        assert_eq!(origin(&table, &ours, MANAGER), Origin::Outside);
        assert_eq!(origin(&table, &ours, 301), Origin::Outside);
        assert!(classify(&table, &ours, 301).stops());
        // A tool command, and its tool parent.
        assert!(matches!(origin(&table, &ours, 201), Origin::Tool(_)));
        assert!(matches!(
            origin(&table, &ours, TOOL_PARENT),
            Origin::Tool(_)
        ));
        assert!(!classify(&table, &ours, 201).stops());
        // A sender gone before it is read.
        assert!(matches!(
            origin(&table, &ours, 999),
            Origin::Unidentified(_)
        ));
    }

    /// An orphan a tool command left, reparented to init after its tool
    /// parent is gone, keeps the tool's session: its stop is refused.
    #[test]
    fn an_orphan_whose_tool_parent_is_gone_is_still_a_tool_process() {
        let table = system()
            .with(202, 1, TOOL_PARENT, "sh -c sleep 1; kill -TERM 100")
            .without(TOOL_PARENT)
            .without(201);
        let found = classify(&table, &ours(true), 202);
        assert!(
            matches!(&found.origin, Origin::Tool(why) if why.contains("tool session")),
            "{found:?}"
        );
        assert!(!found.stops());
        // One the daemon started without a tool parent keeps the daemon's
        // session, when the daemon leads one.
        let table = system().with(203, 1, DAEMON, "git hook leftover");
        assert!(matches!(
            origin(&table, &ours(true), 203),
            Origin::Tool(why) if why.contains("own session")
        ));
        // A daemon in its starter's session shares it with what is outside.
        let table = system().with(204, 1, DAEMON, "kill -TERM 100");
        assert_eq!(origin(&table, &ours(false), 204), Origin::Outside);
        // A thread's tool mark gives one away too.
        let mut table = system().with(205, 1, 205, "kill -TERM 100");
        table.marked.push(205);
        assert!(matches!(
            origin(&table, &ours(true), 205),
            Origin::Tool(why) if why.contains("mark")
        ));
    }

    /// A sender whose ancestor is gone before its ancestry is read whole is
    /// unidentified, though it is still there itself.
    #[test]
    fn a_vanished_ancestor_leaves_the_sender_unidentified() {
        let table = system().with(400, 401, 400, "kill -TERM 100");
        let found = classify(&table, &ours(true), 400);
        assert!(
            matches!(&found.origin, Origin::Unidentified(why) if why.contains("ancestor 401")),
            "{found:?}"
        );
        assert!(!found.stops());
        // An ancestry that loops proves nothing either.
        let table = system().with(500, 501, 500, "a").with(501, 500, 500, "b");
        assert!(matches!(
            origin(&table, &ours(true), 500),
            Origin::Unidentified(_)
        ));
        // Nor does a session that cannot be read.
        let mut table = system();
        table.sessions.remove(&301);
        assert!(matches!(
            origin(&table, &ours(true), 301),
            Origin::Unidentified(_)
        ));
    }

    #[test]
    fn a_cgroup_decides_before_anything_else() {
        let service = "/user.slice/user@2000.service/app.slice/river-pilot-daemon.service";
        // Outside by its session and ancestry, but in one of this daemon's
        // tool scopes.
        let mut table = system().in_cgroup(
            301,
            "/user.slice/user@2000.service/river-pilot.slice/river-pilot-tool-c14d53e8.scope",
        );
        table
            .own_scopes
            .push("river-pilot-tool-c14d53e8.scope".to_owned());
        let found = classify(&table, &ours(true), 301);
        assert_eq!(
            found.scope.as_deref(),
            Some("river-pilot-tool-c14d53e8.scope")
        );
        assert!(matches!(found.origin, Origin::Tool(_)), "{found:?}");
        // In another daemon's tool scope: the scope decides nothing, and the
        // rest proves it outside.
        table.own_scopes.clear();
        let found = classify(&table, &ours(true), 301);
        assert_eq!(
            found.scope.as_deref(),
            Some("river-pilot-tool-c14d53e8.scope")
        );
        assert_eq!(found.origin, Origin::Outside, "{found:?}");
        // In the daemon's own service, or another service: a cgroup that is
        // no tool scope of this daemon's decides nothing, and the rest
        // proves it.
        let table = system().in_cgroup(301, service);
        assert_eq!(origin(&table, &ours(true), 301), Origin::Outside);
        let table = system().in_cgroup(301, "/system.slice/sshd.service");
        assert_eq!(origin(&table, &ours(true), 301), Origin::Outside);
        // A tool of this daemon's in its service, though, is in its session.
        let table = system()
            .with(302, 1, DAEMON, "git hook leftover")
            .in_cgroup(302, service);
        assert!(matches!(
            origin(&table, &ours(true), 302),
            Origin::Tool(why) if why.contains("own session")
        ));
        // With cgroups, a sender whose cgroup cannot be read is gone.
        let table = system().in_cgroup(MANAGER, "/");
        assert!(matches!(
            origin(&table, &ours(true), 301),
            Origin::Unidentified(_)
        ));
    }

    /// Tonight's leak: a daemon a tool command of another daemon started,
    /// a test's or a dev build's, runs in that daemon's tool scope and tool
    /// session, under its tool parent, with its thread's mark, beside the
    /// runner that stops it. None of that is this daemon's: a stop from its
    /// own parent, or from a sibling of the runner, stops it; one from its
    /// own tool commands still does not.
    /// A tool command runs in a scope of a slice of its own under the tool
    /// slice (`isolation::Isolation::command_slice`): a sender in it is
    /// this daemon's tool when the scope is one this daemon made, and only
    /// then, whatever slices lie between.
    #[test]
    fn a_sender_in_its_commands_own_slice_is_known_by_its_scope() {
        const OURS: &str = "/user.slice/user-2000.slice/user@2000.service/river-pilot.slice/river-pilot-tools.slice/river-pilot-tools-3a6eb0790f39f00d1e0a4d6c8b5e2f71a9.slice/river-pilot-tool-0a1b2c3d.scope";
        const FOREIGN: &str = "/user.slice/user-2000.slice/user@2000.service/river-pilot.slice/river-pilot-tools.slice/river-pilot-tools-77c1d0e2a4b5590a5f1f2e3d4c5b6a7980.slice/river-pilot-tool-590a5f1f.scope";
        assert_eq!(
            tool_scope(OURS).as_deref(),
            Some("river-pilot-tool-0a1b2c3d.scope")
        );
        let mut table = Table::default()
            .with(1, 0, 1, "init")
            .with(MANAGER, 1, MANAGER, "systemd --user")
            .with(DAEMON, MANAGER, DAEMON, "river-pilot-daemon run")
            .with(300, MANAGER, 300, "bash -lc kill -TERM 100")
            .with(301, MANAGER, 301, "bash -lc kill -TERM 100")
            .in_group_scope(&[1, MANAGER, DAEMON], "/user.slice")
            .in_group_scope(&[300], OURS)
            .in_group_scope(&[301], FOREIGN);
        table
            .own_scopes
            .push("river-pilot-tool-0a1b2c3d.scope".to_owned());
        let ours = Ours {
            own: DAEMON,
            parent: MANAGER,
            leads_session: false,
        };
        // An agent's command, reparented away from the daemon: its scope,
        // in its own slice, says it is the daemon's tool.
        let agent = classify(&table, &ours, 300);
        assert!(
            matches!(&agent.origin, Origin::Tool(why) if why.contains("river-pilot-tool-0a1b2c3d")),
            "{agent:?}"
        );
        assert_eq!(
            agent.scope.as_deref(),
            Some("river-pilot-tool-0a1b2c3d.scope")
        );
        assert!(!agent.stops());
        // Another daemon's, in a slice of its own the same way: outside.
        assert_eq!(origin(&table, &ours, 301), Origin::Outside);
    }

    #[test]
    fn a_daemon_another_daemons_tool_started_obeys_its_runner() {
        const LIVE: i32 = 700;
        const FOREIGN_PARENT: i32 = 701;
        const RUNNER: i32 = 702;
        const FOREIGN: &str = "/user.slice/user@2000.service/river-pilot.slice/river-pilot-tools.slice/river-pilot-tool-590a5f1f.scope";
        const OURS: &str = "/user.slice/user@2000.service/river-pilot.slice/river-pilot-tools.slice/river-pilot-tool-0a1b2c3d.scope";
        let mut table = Table::default()
            .with(1, 0, 1, "init")
            .with(MANAGER, 1, MANAGER, "systemd --user")
            .with(LIVE, MANAGER, LIVE, "river-pilot-daemon run")
            .with(
                FOREIGN_PARENT,
                LIVE,
                FOREIGN_PARENT,
                "river-pilot-daemon --river-pilot-tool-parent",
            )
            .with(
                RUNNER,
                FOREIGN_PARENT,
                FOREIGN_PARENT,
                "bash -lc pnpm test:desktop",
            )
            .with(DAEMON, RUNNER, FOREIGN_PARENT, "river-pilot-daemon run")
            .with(703, RUNNER, FOREIGN_PARENT, "kill -TERM 100")
            .with(704, FOREIGN_PARENT, FOREIGN_PARENT, "kill -TERM 100")
            .with(
                TOOL_PARENT,
                DAEMON,
                TOOL_PARENT,
                "river-pilot-daemon --river-pilot-tool-parent",
            )
            .with(201, TOOL_PARENT, TOOL_PARENT, "bash -lc kill $PPID")
            .in_group_scope(&[1, MANAGER, LIVE], "/user.slice")
            .in_group_scope(&[FOREIGN_PARENT, RUNNER, DAEMON, 703, 704], FOREIGN)
            .in_group_scope(&[TOOL_PARENT, 201], OURS);
        table.tool_sessions.push(TOOL_PARENT);
        table
            .own_scopes
            .push("river-pilot-tool-0a1b2c3d.scope".to_owned());
        // The runner's thread's mark is another daemon's: not this one's.
        let ours = Ours {
            own: DAEMON,
            parent: RUNNER,
            leads_session: false,
        };
        // Its own parent, the runner.
        let runner = classify(&table, &ours, RUNNER);
        assert_eq!(runner.origin, Origin::Outside, "{runner:?}");
        assert!(runner.stops());
        // A sibling of the runner, and one under the other daemon's tool
        // parent directly: that tool parent is not this daemon's.
        assert_eq!(origin(&table, &ours, 703), Origin::Outside);
        assert_eq!(origin(&table, &ours, 704), Origin::Outside);
        // Its own tool command still does not stop it.
        let own = classify(&table, &ours, 201);
        assert!(
            matches!(&own.origin, Origin::Tool(why) if why.contains("river-pilot-tool-0a1b2c3d")),
            "{own:?}"
        );
        // Nor one in its own tool session, its scope aside.
        table.cgroups.insert(201, FOREIGN.to_owned());
        assert!(matches!(origin(&table, &ours, 201), Origin::Tool(_)));
        // Nor one carrying one of its own threads' marks.
        table.marked.push(704);
        assert!(matches!(
            origin(&table, &ours, 704),
            Origin::Tool(why) if why.contains("mark")
        ));
    }

    /// A daemon a runner inside another daemon's service started, or that
    /// a subreaper adopted after its launcher left, inherits that service's
    /// cgroup and `INVOCATION_ID`. Neither is this daemon's: what stops it
    /// from inside that service is outside, as long as it is not in this
    /// daemon's own session.
    #[test]
    fn another_daemons_service_is_not_this_daemons() {
        let service = "/user.slice/user@2000.service/app.slice/river-pilot-daemon.service";
        // The runner its parent, or the daemon adopted by the service
        // manager after its launcher left.
        for parent in [702, MANAGER] {
            let table = Table::default()
                .with(1, 0, 1, "init")
                .with(MANAGER, 1, MANAGER, "systemd --user")
                .with(700, MANAGER, 700, "river-pilot-daemon run")
                .with(702, 700, 700, "river-pilot-daemon cli exec -- pnpm test")
                .with(703, 700, 700, "kill -TERM 100")
                .with(DAEMON, parent, 700, "river-pilot-daemon run")
                .in_group_scope(&[1, MANAGER], "/user.slice")
                .in_group_scope(&[700, 702, 703, DAEMON], service);
            let ours = Ours {
                own: DAEMON,
                parent,
                leads_session: false,
            };
            assert_eq!(origin(&table, &ours, 702), Origin::Outside);
            assert_eq!(origin(&table, &ours, 703), Origin::Outside);
        }
    }

    #[test]
    fn this_system_shows_a_child_as_a_tool_process_and_this_process_as_outside() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        // `spawn` returns once the child has begun its exec, which puts the
        // new program's arguments in place only after that: until then its
        // command line reads empty, and the command is `None`, as it is for
        // any sender read in that window. The assertion on the command below
        // needs the arguments in place, so the test waits for them while the
        // child runs, with no deadline of its own.
        while System
            .process(pid)
            .and_then(|process| process.command)
            .is_none_or(|command| !command.contains("sleep 30"))
        {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("the child ended, {status}, before its command line showed");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let found = sender(pid);
        let _ = child.kill();
        let _ = child.wait();
        assert!(matches!(found.origin, Origin::Tool(_)), "{found:?}");
        assert!(
            found
                .command
                .as_deref()
                .is_some_and(|command| command.contains("sleep 30")),
            "{found:?}"
        );
        assert!(sender(std::process::id() as i32).stops());
        let kernel = sender(0);
        assert!(kernel.stops());
        assert_eq!(
            kernel.to_string(),
            "the kernel (a terminal's interrupt, say)"
        );
        // Gone, and reaped, before it is looked at.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id() as i32;
        child.wait().unwrap();
        let gone = sender(pid);
        assert!(matches!(gone.origin, Origin::Unidentified(_)), "{gone:?}");
        assert!(!gone.stops());
    }

    /// macOS gives a stop signal's handler a child's `si_code` and pid
    /// when that child exited before the stop was delivered: the sender is
    /// lost, never that child, and its stop is refused. Any other `si_code`
    /// leaves `si_pid` the sender's.
    #[test]
    fn a_childs_exit_in_a_senders_place_loses_the_sender() {
        for code in [libc::CLD_EXITED, libc::CLD_KILLED, libc::CLD_DUMPED] {
            assert_eq!(reported(4242, code), Reported::Lost { child: 4242 });
        }
        // kill(2) as macOS reports it, and SI_USER, SI_QUEUE as macOS and
        // Linux number them, Linux's SI_TKILL and SI_KERNEL.
        for code in [0, 0x10001, 0x10002, -1, -6, 0x80] {
            assert_eq!(reported(4242, code), Reported::Sender(4242));
        }
        for reported in [
            Reported::Sender(0),
            Reported::Sender(1),
            Reported::Sender(4242),
            Reported::Lost { child: 0 },
            Reported::Lost { child: 4242 },
        ] {
            let encoded = encode(reported);
            assert_ne!(encoded, 0, "0 means no report in `OVERFLOW`");
            assert_eq!(decode(encoded), reported);
        }
        let lost = lost_sender(4242);
        assert!(matches!(lost.origin, Origin::Unidentified(_)), "{lost:?}");
        assert!(!lost.stops());
        assert_eq!(lost.pid, -1);
        let said = lost.to_string();
        assert!(
            said.starts_with("an unknown sender, unidentified: "),
            "{said}"
        );
        assert!(said.contains("child 4242"), "{said}");
    }

    #[test]
    fn this_process_descends_from_its_ancestors_only() {
        let own = std::process::id() as i32;
        let parent = System.process(own).unwrap().parent;
        assert_eq!(descends_from(own, own), Some(true));
        assert_eq!(descends_from(own, parent), Some(true));
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let child_pid = child.id() as i32;
        let (up, down) = (descends_from(own, child_pid), descends_from(child_pid, own));
        // Ended before the asserts, so a failure leaves no sleep behind.
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(up, Some(false));
        assert_eq!(down, Some(true));
    }

    /// On macOS the sender's parent and command line come from the kernel,
    /// in this process, and say what `ps` says of them: for this process,
    /// and for a child whose arguments it chose.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_kernel_says_what_ps_says_of_a_process() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("starting sleep");
        let pid = i32::try_from(child.id()).expect("a pid");
        // Read, then the child ended, before anything is asserted, so a
        // failure leaves no `sleep` behind.
        let read = System.process(pid);
        let _ = child.kill();
        let _ = child.wait();
        let read = read.expect("reading the child");
        assert_eq!(
            read.parent,
            i32::try_from(std::process::id()).expect("a pid")
        );
        assert_eq!(read.command.as_deref(), Some("/bin/sleep 30"));
        let own = i32::try_from(std::process::id()).expect("a pid");
        let ps = std::process::Command::new("/bin/ps")
            .args(["-o", "ppid=", "-p", &own.to_string()])
            .output()
            .expect("running ps");
        let parent: i32 = String::from_utf8_lossy(&ps.stdout)
            .trim()
            .parse()
            .expect("a ppid");
        assert_eq!(
            System.process(own).expect("reading this process").parent,
            parent
        );
        assert!(System.process(i32::MAX).is_none(), "no such process");
        // launchd, root's: its parent is read, the root of every ancestry.
        let launchd = System.process(1).expect("reading launchd");
        assert!(launchd.parent <= 0, "{:?}", launchd.parent);
        assert!(launchd.command.is_some(), "launchd has a name");
    }
}
