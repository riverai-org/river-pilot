//! Child processes that each lead a process group of their own, owned until
//! they are reaped.
//!
//! Nothing such a child starts can signal its caller's process group: in the
//! daemon that group is its restart loop's, and on GitHub's macOS runner a
//! SIGTERM from a git River Pilot ran there reached it (#255). What the child starts
//! goes with it when its caller gives up on it.
//!
//! Every group is ended before its leader is reaped: until the reap the
//! leader, a zombie once it exits, holds the group's id, so a kill cannot
//! reach a group that took the id since. A leader is reaped only under the
//! lock of the registry of live groups, after it leaves the registry, so
//! nothing that reads the registry (`signal_live_groups`,
//! `forward_interrupts`) can signal a group whose leader is gone.
//!
//! A group is ended by killing it until no process is left in it
//! (`kill_group_until_empty`): on macOS one kill can miss a child forked as
//! it lands. Those kills wait for the exits they cause, so they run holding
//! only the group's own turn (`Turn`), not the registry's lock: a member
//! slow to die holds up its own group's owner alone, and every other group
//! starts and is reaped meanwhile. The group's leader is reaped holding both
//! its turn and the registry's lock, so no kill of it follows its reap.
//!
//! A group whose program's leftovers may serve others (`Leftovers::Shared`:
//! an ssh's proxy, which a shared master it detached carries its connection
//! over) is never signalled at all: only its leader is, by its pid, while it
//! is unreaped. Given up on, the leader is asked to stop (SIGTERM) and reaped
//! when it exits, on a thread of its own; nothing kills it but a second
//! interrupt this process forwards, or `kill_shared_leaders`, which the
//! daemon's process ends with.
//!
//! No program is started while this thread holds a lock that forbids it
//! (`forbid_spawns`), the daemon's store lock: a program can take any time to
//! finish, a hung git forever, and every other user of the lock would wait.
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]

use std::{
    ffi::OsStr,
    io::{self, Read},
    path::Path,
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(feature = "tokio")]
use crate::GroupChild;
#[cfg(target_os = "macos")]
use crate::members::kill_group_until_empty;
use crate::{Leftovers, may_spawn, members::GroupKill, program};

/// The process groups this process started and has not reaped the leader
/// of, by id, each with what its leftovers get once its leader exits.
static LIVE: Mutex<Live> = Mutex::new(Live(Vec::new(), None));

/// The registry of live groups (`LIVE`), and the signal every group got
/// when this process passed its stop on (`signal_live_groups`), which a
/// group that registers after gets too.
pub(crate) struct Live(Vec<Entry>, Option<libc::c_int>);

/// The registration of each group this process starts, never reused, so a
/// handle on a group (`GroupSignal`) never reaches a later one that took its
/// id.
static SERIALS: AtomicU64 = AtomicU64::new(1);

/// A live group in the registry.
struct Entry {
    group: i32,
    /// Its registration (`SERIALS`).
    serial: u64,
    leftovers: Leftovers,
    /// Its owner is killing it until it is empty (`begin_end`), holding its
    /// turn and not the registry's lock: the forwarder's thread never reaps
    /// it, since those kills may still be running.
    ending: bool,
    /// Held by whoever kills it without the registry's lock, and by whoever
    /// reaps its leader.
    turn: Arc<TurnState>,
}

impl Live {
    #[cfg(all(test, feature = "tokio"))]
    pub(crate) fn contains(&self, group: i32) -> bool {
        self.0.iter().any(|entry| entry.group == group)
    }

    /// Registers `group`, which this process just started: once this
    /// process has passed its stop on to every group (`signal_live_groups`),
    /// the group gets that signal at once, as it would have had it been
    /// registered then, so a program started after a stop cannot hold the
    /// stop up. Returns its registration (`SERIALS`).
    pub(crate) fn push(&mut self, group: i32, leftovers: Leftovers) -> u64 {
        #[cfg(test)]
        if let Some(hold) = REGISTERING.with(|hold| hold.borrow_mut().take()) {
            hold();
        }
        let serial = SERIALS.fetch_add(1, Ordering::Relaxed);
        self.0.push(Entry {
            group,
            serial,
            leftovers,
            ending: false,
            turn: Arc::default(),
        });
        if let Some(signal) = self.1 {
            // `group` was just started, its leader unreaped under the
            // registry's lock this holds, so the id is its.
            send_to(group, leftovers, signal);
        }
        serial
    }

    /// Whether `group` is live under registration `serial`.
    fn holds(&self, group: i32, serial: u64) -> bool {
        self.0
            .iter()
            .any(|entry| entry.group == group && entry.serial == serial)
    }

    fn remove(&mut self, group: i32) {
        self.0.retain(|entry| entry.group != group);
    }

    fn groups(&self) -> impl Iterator<Item = i32> + '_ {
        self.0.iter().map(|entry| entry.group)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `group`'s turn, marking it as being ended first when `ending`;
    /// `None` for a group no longer live.
    fn turn(&mut self, group: i32, ending: bool) -> Option<Arc<TurnState>> {
        let entry = self.0.iter_mut().find(|entry| entry.group == group)?;
        entry.ending |= ending;
        Some(entry.turn.clone())
    }
}

/// Whether a group's turn is taken (`Turn`).
#[derive(Default)]
pub(crate) struct TurnState {
    taken: Mutex<bool>,
    freed: Condvar,
}

/// A group's turn, taken: what kills the group without the registry's lock,
/// or reaps its leader, holds it, so neither happens during the other. Taken
/// before the registry's lock, never under it. It can be sent to another
/// thread, as the kills of an awaiting owner run on a blocking one.
pub(crate) struct Turn(Arc<TurnState>);

impl Turn {
    /// Waits for the turn and takes it.
    pub(crate) fn take(state: Arc<TurnState>) -> Self {
        let mut taken = state
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *taken {
            taken = state
                .freed
                .wait(taken)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *taken = true;
        drop(taken);
        Self(state)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *self
            .0
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
        self.0.freed.notify_all();
    }
}

/// The first step of ending live `group`, whose leader the caller holds
/// unreaped and alone reaps: under the registry's lock it marks the group
/// as being ended when `kill` (the forwarder's thread then never reaps it),
/// then, the lock let go, takes the group's turn. `None` for a group no
/// longer live. Interrupted, it never returns: the forwarder's thread ends
/// the group.
pub(crate) fn begin_end(group: i32, kill: bool) -> Option<Turn> {
    let state = {
        let mut live = live();
        if interrupted() {
            drop(live);
            wait_for_the_end();
        }
        live.turn(group, kill)?
    };
    Some(Turn::take(state))
}

/// The first step of ending live `group` at once, for an owner that hands
/// the rest to a thread (`GroupChild`'s drop and `end`): under the
/// registry's lock it marks the group as being ended and kills it, its
/// leader by its pid too, so the end is under way before the owner goes on.
/// The turn, to take on that thread; `None` for a group no longer live.
/// Interrupted, it never returns: the forwarder's thread ends the group.
#[cfg(feature = "tokio")]
pub(crate) fn mark_and_kill(group: i32) -> Option<Arc<TurnState>> {
    let mut live = live();
    if interrupted() {
        drop(live);
        wait_for_the_end();
    }
    let state = live.turn(group, true)?;
    kill_group(&live, group);
    kill_leader(group);
    Some(state)
}

/// Kills `leader`, which this process holds unreaped, by its pid: a leader
/// that left its own group (`setpgid`) is out of reach of the group's kill.
fn kill_leader(leader: i32) {
    signal_leader(leader, libc::SIGKILL);
}

/// Sends `signal` to `leader`, which this process holds unreaped, by its
/// pid alone.
fn signal_leader(leader: i32, signal: libc::c_int) {
    #[cfg(test)]
    if exited_unreaped(leader, false).is_err() {
        // The leader is reaped: the pid may be another process's.
        eprintln!("signalled leader {leader}, which was reaped");
        std::process::abort();
    }
    // SAFETY: `kill` takes no memory. The caller holds `leader` unreaped,
    // so the pid is still its.
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: this crate's signal to a group's leader by its pid, which it holds unreaped"
    )]
    let _ = unsafe { libc::kill(leader, signal) };
}

/// Sends `signal` to `group`, whose leader this process holds unreaped, as
/// its leftovers allow: to its leader alone, by its pid, when what the
/// group holds may serve others (`Leftovers::Shared`); to the whole group
/// otherwise.
fn send_to(group: i32, leftovers: Leftovers, signal: libc::c_int) {
    if leftovers == Leftovers::Shared {
        signal_leader(group, signal);
        return;
    }
    // SAFETY: `killpg` takes no memory. The caller holds the group's leader
    // unreaped, so the id is still its.
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: this crate's own group signal, sent while it holds the group's leader unreaped"
    )]
    let _ = unsafe { libc::killpg(group, signal) };
}

/// Kills `group`, being ended by its holder of the turn (`begin_end`),
/// until no process is left in it, holding no lock of the registry's
/// (`end_group`).
pub(crate) fn kill_until_empty(group: i32, _turn: &Turn) {
    #[cfg(test)]
    killing(group);
    end_group(group);
}

/// Kills `group`, whose leader this process holds unreaped, live or exited,
/// until no process is left in it. First one kill of the group, and of its
/// leader by its pid, which reach the leader whatever comes after them, also
/// a lone one the macOS listing would leave out; then the leader's exit, waited for without
/// reaping it, as `kill_group_until_empty` needs, so the reap after it never
/// blocks; then, on macOS, the kills until the group is empty. On Linux the
/// one kill reaches every member. What it could not do is logged.
fn end_group(group: i32) {
    kill_leader(group);
    let sent = GroupKill::send(group);
    if let Err(error) = exited_unreaped(group, true) {
        tracing::warn!(group, "the program's exit could not be awaited: {error}");
        return;
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = kill_group_until_empty(group, vec![sent]) {
        tracing::warn!(group, "a process the program started may run on: {error}");
    }
    // On Linux the kill sent is all there is to it.
    #[cfg(not(target_os = "macos"))]
    let _ = sent;
}

/// The last step of ending `group`: under the registry's lock, still
/// holding its turn, `reap` reaps its leader and the group leaves the
/// registry. Interrupted, it never returns.
pub(crate) fn finish_end<T>(group: i32, turn: Option<Turn>, reap: impl FnOnce() -> T) -> T {
    let mut live = live();
    if interrupted() {
        drop(live);
        drop(turn);
        wait_for_the_end();
    }
    let reaped = reap();
    live.remove(group);
    drop(live);
    drop(turn);
    reaped
}

/// Ends live `group` and reaps its leader with `reap`, for a caller that
/// can block: killed until empty first when `kill` (`begin_end`,
/// `kill_until_empty`, `finish_end`).
fn end_and_reap<T>(group: i32, kill: bool, reap: impl FnOnce() -> T) -> T {
    let turn = begin_end(group, kill);
    if kill && let Some(turn) = &turn {
        kill_until_empty(group, turn);
    }
    finish_end(group, turn, reap)
}

pub(crate) fn live() -> MutexGuard<'static, Live> {
    LIVE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Once `forward_interrupts` has passed an interrupt on, no program starts
/// and none is reaped: the groups it signalled are all there are. Set under
/// the registry's lock, which the forwarder's thread then holds for good.
pub(crate) static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Whether this process got an interrupt it forwards (`forward_interrupts`),
/// passed on yet or not: from then on nothing that runs or reaps a program
/// returns (`wait_for_the_end`).
pub(crate) fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed) || FIRST.load(Ordering::SeqCst) != 0
}

/// Kills `group`, a live one, under the registry's lock `live`, which every
/// reap of a leader holds too: no kill can follow its leader's reap.
fn kill_group(live: &MutexGuard<'static, Live>, group: i32) {
    signal_group(live, group, libc::SIGKILL);
}

/// Sends `signal` to `group`, a live one, under the registry's lock `live`,
/// which every reap of a leader holds too: no signal can follow its leader's
/// reap. A group whose leftovers may serve others (`Leftovers::Shared`)
/// never gets it: its leader alone does (`send_to`).
pub(crate) fn signal_group(live: &MutexGuard<'static, Live>, group: i32, signal: libc::c_int) {
    let Some(entry) = live.0.iter().find(|entry| entry.group == group) else {
        return;
    };
    #[cfg(test)]
    if exited_unreaped(group, false).is_err() {
        // The leader is reaped: the id may be another group's.
        eprintln!("signalled group {group}, whose leader was reaped");
        std::process::abort();
    }
    // `group` is live: a group this process started whose leader, under
    // this lock, is unreaped, so the id is still its.
    send_to(group, entry.leftovers, signal);
}

/// Sends `signal` to every process group this process started and has not
/// reaped the leader of (a `Leftovers::Shared` group's leader alone), under
/// the registry's lock, which every reap holds too, and reaps none: each
/// group's owner reaps its leader on its own path.
/// The daemon passes its stop on with this (SIGTERM) before it shuts down,
/// as the stop reached the programs it ran when they shared its group, so a
/// hung one cannot hold the stop up. A group started after it gets the
/// signal as it registers (`Live::push`): a program the stopping daemon
/// still starts cannot hold the stop up either.
pub fn signal_live_groups(signal: libc::c_int) {
    let mut live = live();
    live.1 = Some(signal);
    for group in live.groups() {
        signal_group(&live, group, signal);
    }
}

/// Kills the leader of every group this process started whose leftovers
/// may serve others (`Leftovers::Shared`) and whose leader is unreaped, by
/// its pid alone, never its group, under the registry's lock. The daemon's
/// process ends with this (`run_daemon_to_its_end`), after everything it
/// waits for, so no such leader still running outlives it: on a stop, one
/// that let the stop's SIGTERM go by; on a restart, which sends no early
/// SIGTERM, any. Each owner reaps its leader as it exits. It reaches every
/// such leader in this process, whoever started it: only a process's last
/// step may call it, never work that runs beside other work, as a test's
/// daemon runs beside other tests (a test may, where every test that starts
/// such a program is kept from running beside it).
pub fn kill_shared_leaders() {
    let live = live();
    let shared: Vec<i32> = live
        .0
        .iter()
        .filter(|entry| entry.leftovers == Leftovers::Shared)
        .map(|entry| entry.group)
        .collect();
    for group in shared {
        signal_group(&live, group, libc::SIGKILL);
    }
}

/// Gives up on live `group`, whose leftovers may serve others
/// (`Leftovers::Shared`), for an owner that does not wait: its leader alone
/// is asked to stop (SIGTERM), under the registry's lock, then a thread of
/// its own waits for the leader to exit, however long that takes, and reaps
/// it with `reap` (`end_and_reap`, killing nothing). With no thread to
/// spare, or a leader whose exit cannot be awaited, it is left registered
/// and unreaped, its id its own, for `kill_shared_leaders`: nothing waits
/// for it, under the registry's lock or on the caller's thread, which a
/// leader that lets the SIGTERM go by would hold up for good. Interrupted,
/// it never returns: the forwarder's thread ends the group.
pub(crate) fn end_shared(group: i32, reap: impl FnOnce() + Send + 'static) {
    {
        let live = live();
        if interrupted() {
            drop(live);
            wait_for_the_end();
        }
        signal_group(&live, group, libc::SIGTERM);
    }
    let end = Arc::new(Mutex::new(Some(move || {
        // Unreaped until the reap after it, so the id is its.
        match exited_unreaped(group, true) {
            Ok(true) => end_and_reap(group, false, reap),
            awaited => {
                // The forwarder's thread may have reaped it: then that
                // thread ends the group, and this goes no further.
                if interrupted() {
                    wait_for_the_end();
                }
                tracing::warn!(
                    group,
                    "a program given up on cannot be awaited, so it is left unreaped: {awaited:?}"
                );
                // Kept, not dropped: a tokio child's drop would kill and
                // reap it behind the registry.
                std::mem::forget(reap);
            }
        }
    })));
    let run = {
        let end = end.clone();
        move || {
            let taken = end
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(end) = taken {
                end();
            }
        }
    };
    if thread("river-pilot-process-reap", run).is_err() {
        // No thread to spare: left registered and unreaped, never waited for
        // here. Kept, not dropped: a tokio child's drop would kill and reap
        // it behind the registry.
        tracing::warn!(
            group,
            "no thread to reap a program given up on, so it is left unreaped"
        );
        let taken = end
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        std::mem::forget(taken);
    }
}

/// A handle on one process group this process started, to signal it from
/// any thread, as often as needed: a kill from another task, a SIGTERM
/// before an end, an interrupt passed on. It signals the group only while
/// its leader is unreaped, checked under the registry's lock, which every
/// reap holds too, so no signal follows the reap; and only under the
/// registration it was made for, so none reaches a later group that took
/// the id. The group's owner alone ends it and reaps its leader. A group
/// whose leftovers may serve others (`Leftovers::Shared`) is never signalled:
/// its leader alone is. One for a program with no group does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupSignal(pub(crate) Option<(i32, u64)>);

impl GroupSignal {
    /// Sends `signal` to the group, if its leader is still unreaped. Once
    /// an interrupt was passed on (`forward_interrupts`), whose thread
    /// holds the registry from then on, it never returns.
    pub fn send(&self, signal: libc::c_int) {
        let Some((group, serial)) = self.0 else {
            return;
        };
        let live = live();
        if live.holds(group, serial) {
            signal_group(&live, group, signal);
        }
    }
}

/// A test's hold on the registry of live groups (`hold_live_groups`).
#[cfg(feature = "test-hooks")]
pub struct LiveHold {
    _live: MutexGuard<'static, Live>,
}

/// Holds the registry of live groups until the hold is dropped, for a test
/// that shows what waits on it (`signal_live_groups`, a reap) and what goes
/// on without it.
#[cfg(feature = "test-hooks")]
pub fn hold_live_groups() -> LiveHold {
    LiveHold { _live: live() }
}

/// Starts `command`'s child with SIGINT, SIGTERM and SIGHUP at their
/// defaults, as a command typed in a terminal has them, whatever the caller
/// left them at: a test runner started with one ignored, as `cargo test &`
/// from a script is, would pass that on to the command a test runs, and a
/// command that forwards interrupts leaves a signal ignored from its start
/// ignored (`forward_interrupts`). Hooks added after it run after it.
#[cfg(any(test, feature = "test-hooks"))]
pub fn default_interrupts(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the hook runs in the child between fork and exec and calls
    // only signal(2), which is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// A pty a test gave a command as its controlling terminal (`in_terminal`):
/// its master end, open while the test holds it.
#[cfg(any(test, feature = "test-hooks"))]
pub struct Terminal {
    _master: std::os::fd::OwnedFd,
}

/// Makes `command`'s child the leader of a session whose controlling
/// terminal is a new pty, as a command typed in a terminal is, for a test
/// of what its grouped programs do with a terminal around. Hold the
/// `Terminal` until the child has ended.
#[cfg(any(test, feature = "test-hooks"))]
pub fn in_terminal(command: &mut Command) -> io::Result<Terminal> {
    use std::os::{fd::FromRawFd, unix::process::CommandExt};
    // ptsname returns a static buffer: callers take turns.
    static PTSNAME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = PTSNAME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: calls on a pty this opens and owns; ptsname's result is
    // copied out while this holds `PTSNAME`, before another caller can
    // overwrite it. The master is made close-on-exec by fcntl, not by
    // posix_openpt, which takes only O_RDWR and O_NOCTTY on macOS.
    let (master, slave) = unsafe {
        let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let master = std::os::fd::OwnedFd::from_raw_fd(fd);
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1
            || libc::grantpt(fd) != 0
            || libc::unlockpt(fd) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let name = libc::ptsname(fd);
        if name.is_null() {
            return Err(io::Error::last_os_error());
        }
        (master, std::ffi::CStr::from_ptr(name).to_owned())
    };
    // SAFETY: the closure runs in the child between fork and exec, and calls
    // only setsid(2), open(2) and ioctl(2), which are async-signal-safe, on
    // a path made before the fork.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            let fd = libc::open(slave.as_ptr(), libc::O_RDWR);
            if fd < 0 || libc::ioctl(fd, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(Terminal { _master: master })
}

#[cfg(test)]
/// A group whose end the tests hold in its kills (`hold_kills`), and
/// whether its kills have reached the hold.
static KILL_HOLD: (Mutex<(Option<i32>, bool)>, Condvar) =
    (Mutex::new((None, false)), Condvar::new());

/// In a test that holds `group`'s kills (`hold_kills`): says the kills
/// began, holding the group's turn and not the registry's lock, and waits
/// until the test lets go, as a member slow to die would hold them up.
#[cfg(test)]
fn killing(group: i32) {
    let mut hold = KILL_HOLD
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if hold.0 != Some(group) {
        return;
    }
    hold.1 = true;
    KILL_HOLD.1.notify_all();
    while hold.0 == Some(group) {
        hold = KILL_HOLD
            .1
            .wait(hold)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

/// Holds `group`'s kills once they begin (`killing`), until `let_go_kills`.
#[cfg(all(test, feature = "tokio"))]
pub(crate) fn hold_kills(group: i32) {
    *KILL_HOLD
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = (Some(group), false);
}

/// Whether the held kills began within `bound`.
#[cfg(all(test, feature = "tokio"))]
pub(crate) fn kills_held(bound: Duration) -> bool {
    let hold = KILL_HOLD
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (hold, _) = KILL_HOLD
        .1
        .wait_timeout_while(hold, bound, |hold| !hold.1)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    hold.1
}

/// Lets the held kills go on.
#[cfg(all(test, feature = "tokio"))]
pub(crate) fn let_go_kills() {
    *KILL_HOLD
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = (None, false);
    KILL_HOLD.1.notify_all();
}

#[cfg(test)]
/// The groups whose owner is about to take the registry's lock to reap
/// their leader: what the tests wait on to hold that lock against it.
pub(crate) static REAPING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Notes, for the tests, that `group`'s leader is about to be reaped; in
/// the race test, after a pause that widens the window between an owner
/// seeing its program's exit and taking the registry's lock. Only a test
/// build has it, and its callers call it there alone.
#[cfg(test)]
pub(crate) fn reaping(group: i32) {
    if LINGER.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(2));
    }
    REAPING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(group);
}

/// Whether child `pid` has exited, seen without reaping it (`WNOWAIT`), so
/// its zombie keeps its process group's id reserved. With `block`, waits for
/// that, on the calling thread.
///
/// Only an exit counts (`CLD_EXITED`, `CLD_KILLED`, `CLD_DUMPED`). macOS's
/// `waitid` reports a stopped child (`CLD_STOPPED`) for `WEXITED` alone, at
/// once, also when it blocks, and again on every call while the child stays
/// stopped: a stopped program is not an exit, and taking it for one would
/// end its group under it. So on macOS a wait that is told anything but an
/// exit waits for the child's exit itself (`members::wait_for_exit`), which
/// a stop does not post, and asks again. Linux's `waitid` reports only exits
/// for `WEXITED`. The wait never hangs: a watch added is a watch the exit is
/// posted to. It asks again at most while a stopped child the kernel itself
/// kills (rather than a signal, which sets it running first) is exiting, for
/// as long as that exit takes.
pub(crate) fn exited_unreaped(pid: i32, block: bool) -> io::Result<bool> {
    let id = libc::id_t::try_from(pid).map_err(io::Error::other)?;
    let flags = libc::WEXITED | libc::WNOWAIT | if block { 0 } else { libc::WNOHANG };
    loop {
        // SAFETY: an all-zero `siginfo_t` is a valid value for `waitid` to
        // fill.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid `siginfo_t`, which `waitid` writes.
        if unsafe { libc::waitid(libc::P_PID, id, &mut info, flags) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINTR) {
                return Err(error);
            }
            continue;
        }
        // SAFETY: `waitid` filled `info`; with `WNOHANG` its pid is 0 while
        // the child has nothing to report.
        let reported = unsafe { info.si_pid() } != 0;
        let exit = matches!(
            info.si_code,
            libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED
        );
        if reported && exit {
            return Ok(true);
        }
        if !block {
            return Ok(false);
        }
        #[cfg(target_os = "macos")]
        crate::members::wait_for_exit(pid)?;
        #[cfg(not(target_os = "macos"))]
        return Err(io::Error::other(format!(
            "waiting for process {pid}'s exit was answered with code {} instead",
            info.si_code
        )));
    }
}

#[cfg(test)]
thread_local! {
    /// Makes every thread this crate starts from the current thread fail
    /// to start, as when the system has none to give.
    pub(crate) static NO_THREADS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What the next registration on the current thread (`Live::push`) runs
    /// first, once, between its program's start and its registration: a
    /// test's wait for the program to start members of its group before it
    /// is registered. A start that fails before it registers leaves it set.
    pub(crate) static REGISTERING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Starts a thread, failing as an error rather than a panic when the
/// system has none to give.
pub(crate) fn thread(name: &str, body: impl FnOnce() + Send + 'static) -> io::Result<()> {
    #[cfg(test)]
    if NO_THREADS.with(std::cell::Cell::get) {
        return Err(io::Error::other("no thread to start"));
    }
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
        .map(drop)
}

/// Once this process got an interrupt it forwards (`forward_interrupts`),
/// a start goes no further: this process is ending, and starts nothing
/// more, nor hands back an error its caller would go on past. A start
/// checks first without the registry's lock, which the forwarder's thread
/// holds from the interrupt on, and again under it, which decides.
pub(crate) fn refuse_after_interrupt() {
    if interrupted() {
        wait_for_the_end();
    }
}

fn timed_out(limit: Option<Duration>) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("did not finish within {:?}", limit.unwrap_or_default()),
    )
}

/// Makes `command`'s child the leader of a process group of its own (its pid
/// is the group's id), and, when this process has a controlling terminal,
/// of a session of its own too.
///
/// With a terminal (a `restore`, `snapshot` or foreground `run` typed in
/// one), a group of its own in the terminal's session is not the terminal's
/// foreground group, so a program in it that asks the terminal (git's or
/// ssh's prompt for a password, a passphrase, a host key) would be stopped
/// (SIGTTIN, SIGTTOU) and its caller would wait on it for ever. A session of
/// its own has no controlling terminal, so the program fails at once with
/// its own error instead, as under launchd or systemd. `setsid` replaces
/// `process_group(0)` there, since a group leader cannot start a session.
///
/// Without a terminal (launchd, systemd, CI, an agent's tool shell, `river-pilot
/// move` over `ssh -T`) nothing can stop that way, and `process_group(0)`
/// keeps std's `posix_spawn` path: a `pre_exec` hook makes std fork instead,
/// which costs 52 ms per program from a 1 GB process on Linux (75 ms under
/// load), against 0.46 ms for `posix_spawn`, and doubled river-pilot-core's test
/// run (497 s to 1,026 s, side by side). A daemon run in the foreground from
/// a terminal, and a test run typed in one, pay that cost on every program
/// they start: on Linux, 80 river-pilot-core tests took 61 to 73 s in a pty against
/// about 15 s without one; on macOS it adds a few milliseconds a program.
///
/// Public for a program started outside this crate that must not stop on a
/// terminal either (the harness's login shell).
pub fn own_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    if !has_terminal() {
        command.process_group(0);
        return;
    }
    // A raw `Command` started again carries this hook once per start, so
    // that start's child runs it twice: the first call makes the child lead
    // a session of its own, and setsid fails (EPERM) for a session leader,
    // so already leading its session counts as done. (A `Grouped` adds the
    // hook once, however often it starts.)
    // SAFETY: the closure runs in the child between fork and exec, and calls
    // only setsid(2) and getpid(2), which POSIX lists as async-signal-safe,
    // and getsid(2), which it does not list but which glibc and macOS's
    // libSystem implement as a plain system call wrapper.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                let error = io::Error::last_os_error();
                if libc::getsid(0) != libc::getpid() {
                    return Err(error);
                }
            }
            Ok(())
        });
    }
}

/// Whether this process has a controlling terminal: opening `/dev/tty`
/// fails with ENXIO without one (ENOENT where there is no `/dev/tty`), and
/// opening does not stop a background group. Any other failure (a sandbox's
/// EACCES, say) counts as a terminal, which costs only a fork, never a stop.
/// O_NONBLOCK keeps a serial console from holding the probe. Asked for each
/// command as it is first set up to start, in microseconds, so a process
/// that loses its terminal stops paying for it.
pub(crate) fn has_terminal() -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open("/dev/tty")
    {
        Ok(_) => true,
        Err(error) => !matches!(error.raw_os_error(), Some(libc::ENXIO | libc::ENOENT)),
    }
}

/// A child that leads a process group of its own, for a caller that cannot
/// await. Dropped while the child is unreaped, it kills the whole group,
/// then the child, and reaps it; for `Leftovers::Shared`, it asks the child
/// alone to stop and reaps it when it exits, on a thread of its own
/// (`end_shared`). Once an interrupt was passed on (`forward_interrupts`),
/// it leaves the group to it.
pub struct Owned {
    child: Option<Child>,
    pub(crate) group: i32,
    /// Its group's registration (`SERIALS`).
    serial: u64,
    leftovers: Leftovers,
}

impl Owned {
    /// Starts `command` as the leader of a process group of its own, and of
    /// a session of its own when this process has a terminal (`own_group`).
    #[track_caller]
    pub fn spawn(command: &mut Command, leftovers: Leftovers) -> io::Result<Self> {
        own_group(command);
        Self::start(command, leftovers)
    }

    /// `spawn`, for a command `own_group` already set up: a `Grouped` sets
    /// its command up once, however often it starts.
    #[track_caller]
    fn start(command: &mut Command, leftovers: Leftovers) -> io::Result<Self> {
        may_spawn();
        refuse_after_interrupt();
        // Registered before anything that reads the registry can run.
        let mut live = live();
        if interrupted() {
            drop(live);
            wait_for_the_end();
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            // A start that failed as the interrupt came hands nothing back
            // either.
            Err(_) if interrupted() => {
                drop(live);
                wait_for_the_end();
            }
            Err(error) => return Err(error),
        };
        let Ok(group) = i32::try_from(child.id()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("a process id beyond i32"));
        };
        let serial = live.push(group, leftovers);
        Ok(Self {
            child: Some(child),
            group,
            serial,
            leftovers,
        })
    }

    /// A handle that signals its group while its leader is unreaped
    /// (`GroupSignal`).
    pub fn signaller(&self) -> GroupSignal {
        GroupSignal(Some((self.group, self.serial)))
    }

    /// Its leader's pid, the group's id: its own while the `Owned` holds it
    /// unreaped, as it does until `reap` or its drop.
    pub fn id(&self) -> u32 {
        self.group.unsigned_abs()
    }

    /// The child, to take its pipes. Not handed out: what holds it could
    /// reap it behind the registry, and only this crate reaps a leader.
    pub(crate) fn child(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .expect("an Owned holds its child until it is reaped")
    }

    /// Its stdin, once, if it was piped.
    pub fn take_stdin(&mut self) -> Option<std::process::ChildStdin> {
        self.child().stdin.take()
    }

    /// Its stdout, once, if it was piped.
    pub fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.child().stdout.take()
    }

    /// Its stderr, once, if it was piped.
    pub fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.child().stderr.take()
    }

    /// Whether the child has exited, seen without reaping it.
    pub fn exited(&self) -> io::Result<bool> {
        exited_unreaped(self.group, false)
    }

    /// Waits for the child to exit, without reaping it.
    pub fn wait_exited(&self) -> io::Result<()> {
        exited_unreaped(self.group, true).map(drop)
    }

    /// Reaps a child that exited (`exited`, `wait_exited`): for
    /// `Leftovers::Kill` its group is killed until it is empty first, while
    /// its zombie holds the id (`end_and_reap`). The reap lets go of the
    /// group.
    pub fn reap(mut self) -> io::Result<ExitStatus> {
        let mut child = self
            .child
            .take()
            .expect("an Owned holds its child until it is reaped");
        // Its program interrupted, its failure is not handed back: the
        // forwarder's thread ends its group and reaps its leader as this
        // would, and ends the process by the interrupt (`finish`,
        // `end_groups`). Checked without the registry's lock, which that
        // thread holds from the interrupt on, and again under it.
        if interrupted() {
            std::mem::forget(child);
            wait_for_the_end();
        }
        #[cfg(test)]
        reaping(self.group);
        // Interrupted meanwhile, this never returns, and `child` is never
        // dropped.
        end_and_reap(self.group, self.leftovers == Leftovers::Kill, || {
            child.wait()
        })
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Interrupted, the group gets the interrupt: it stays live and
            // unreaped, its id its own, until the forwarder's thread ends it
            // as a reap would (`end_groups`), or a second interrupt kills it;
            // the code that dropped it goes no further. Checked without the
            // registry's lock, which the forwarder's thread holds from the
            // interrupt on, and again under it (`begin_end`).
            if interrupted() {
                std::mem::forget(child);
                wait_for_the_end();
            }
            if self.leftovers == Leftovers::Shared {
                end_shared(self.group, move || {
                    let _ = child.wait();
                });
                return;
            }
            // The whole group is killed, the leader with it, until it is
            // empty, then the leader reaped.
            end_and_reap(self.group, true, || {
                let _ = child.wait();
            });
        }
    }
}

/// Runs `command`, configured with its stdio, in a process group of its
/// own, for at most `limit`, reading its stdout and stderr on threads of
/// their own so neither stalls it. Its stdin is closed first. In this
/// order: its exit seen without reaping it; for `Leftovers::Kill`, its
/// group killed; it reaped; then its pipes read to their end. Past `limit`
/// before the reap, or on any error then, its group is killed while it is
/// unreaped (for `Leftovers::Shared`, its leader alone asked to stop and
/// reaped when it exits); past `limit` after the reap, for `Leftovers::Keep` (what it
/// left holds its output open), the error is `TimedOut` and its group is
/// left alone.
#[track_caller]
pub fn output_blocking(
    command: &mut Command,
    limit: Option<Duration>,
    leftovers: Leftovers,
) -> io::Result<Output> {
    own_group(command);
    output_started(command, limit, leftovers, |_| {})
}

/// `output_blocking`, for a command `own_group` already set up, calling
/// `started` with a handle on its group (`GroupSignal`) once the program
/// runs, before anything waits on it.
#[track_caller]
fn output_started(
    command: &mut Command,
    limit: Option<Duration>,
    leftovers: Leftovers,
    started: impl FnOnce(GroupSignal),
) -> io::Result<Output> {
    let deadline = limit.map(|limit| Instant::now() + limit);
    fn receive<T>(received: &mpsc::Receiver<T>, deadline: Option<Instant>) -> Option<T> {
        match deadline {
            Some(deadline) => received
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok(),
            None => received.recv().ok(),
        }
    }
    let mut owned = Owned::start(command, leftovers)?;
    started(owned.signaller());
    drop(owned.child().stdin.take());
    let (sender, read) = mpsc::channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        owned.child().stdout.take().map(|pipe| Box::new(pipe) as _),
        owned.child().stderr.take().map(|pipe| Box::new(pipe) as _),
    ];
    for (which, pipe) in pipes.into_iter().enumerate() {
        let sender = sender.clone();
        thread("river-pilot-process-pipe", move || {
            let mut bytes = Vec::new();
            let result = match pipe {
                Some(mut pipe) => pipe.read_to_end(&mut bytes).map(|_| bytes),
                None => Ok(bytes),
            };
            let _ = sender.send((which, result));
        })?;
    }
    drop(sender);
    match deadline {
        None => owned.wait_exited()?,
        Some(_) => {
            // The wait blocks, so it runs on a thread of its own; past the
            // limit it is left to end when the group does.
            let (sender, exited) = mpsc::channel();
            let group = owned.group;
            thread("river-pilot-process-exit", move || {
                let _ = sender.send(exited_unreaped(group, true));
            })?;
            match receive(&exited, deadline) {
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error),
                None => return Err(timed_out(limit)),
            }
        }
    }
    let status = owned.reap()?;
    let mut printed = [Vec::new(), Vec::new()];
    for _ in 0..printed.len() {
        match receive(&read, deadline) {
            Some((which, Ok(bytes))) => printed[which] = bytes,
            Some((_, Err(error))) => return Err(error),
            None => return Err(timed_out(limit)),
        }
    }
    let [stdout, stderr] = printed;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// A command that runs only as the leader of a process group of its own:
/// every git and gh River Pilot runs for itself is built here. It is spent by
/// whichever of its runs is called.
pub struct Grouped {
    command: Command,
    /// Which of stdin, stdout and stderr its caller set: its outputs set
    /// the others as `Command::output` does (stdin from nothing, the
    /// outputs read).
    set: [bool; 3],
    /// Whether `own_group` set the command up. It does so once, however
    /// often the command starts (the installer's retry while its
    /// executable is busy), so a second start adds no second session hook.
    grouped: bool,
    /// Whether its PATH was given with its program (`with_path`), which
    /// nothing may change after.
    path_given: bool,
}

impl Grouped {
    /// `program` through the inherited PATH.
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: `Grouped::new`, one of the two constructors a grouped command is built by"
    )]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            command: Command::new(program),
            set: [false; 3],
            grouped: false,
            path_given: false,
        }
    }

    /// `program` through `path`, which it runs with as its PATH: named by
    /// the file found along `path` (`program::find`), so that it starts by
    /// posix_spawn, not fork, with `program` still its `argv[0]`; by its
    /// name, left to execvp, when none is. Its PATH must not be set again
    /// after (`env`, `envs`): the program was found along this one.
    pub fn with_path(program: impl AsRef<OsStr>, path: impl AsRef<OsStr>) -> Self {
        let (program, path) = (program.as_ref(), path.as_ref());
        #[expect(
            clippy::disallowed_methods,
            reason = "helper: `Grouped::with_path`, one of the two constructors a grouped command is built by"
        )]
        let mut command = match program::find(program, path) {
            Some(found) => {
                let mut command = Command::new(found);
                std::os::unix::process::CommandExt::arg0(&mut command, program);
                command
            }
            None => Command::new(program),
        };
        command.env("PATH", path);
        Self {
            command,
            set: [false; 3],
            grouped: false,
            path_given: true,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(args);
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        debug_assert!(
            !(self.path_given && key.as_ref() == "PATH"),
            "PATH set again after the program was found along the one given (`with_path`)"
        );
        self.command.env(key, value);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        debug_assert!(
            !(self.path_given && key.as_ref() == "PATH"),
            "PATH removed after the program was found along the one given (`with_path`)"
        );
        self.command.env_remove(key);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (key, value) in vars {
            self.env(key, value);
        }
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.command.current_dir(dir);
        self
    }

    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.command.stdin(cfg);
        self.set[0] = true;
        self
    }

    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.command.stdout(cfg);
        self.set[1] = true;
        self
    }

    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.command.stderr(cfg);
        self.set[2] = true;
        self
    }

    /// The command's settings, to mark it as a tool's or read them back:
    /// never to start it, which only this type's own runs do.
    pub fn as_std_mut(&mut self) -> &mut Command {
        &mut self.command
    }

    /// Sets the command up to lead a group of its own (`own_group`), the
    /// first time it starts.
    fn own_group_once(&mut self) {
        if !self.grouped {
            own_group(&mut self.command);
            self.grouped = true;
        }
    }

    /// What `Command::output` sets that its caller did not.
    pub(crate) fn output_stdio(&mut self) {
        if !self.set[0] {
            self.command.stdin(Stdio::null());
        }
        if !self.set[1] {
            self.command.stdout(Stdio::piped());
        }
        if !self.set[2] {
            self.command.stderr(Stdio::piped());
        }
    }

    /// Runs it to its end, for at most `limit` (`output_blocking`).
    #[track_caller]
    pub fn output_blocking(
        &mut self,
        limit: Option<Duration>,
        leftovers: Leftovers,
    ) -> io::Result<Output> {
        self.output_stdio();
        self.own_group_once();
        output_started(&mut self.command, limit, leftovers, |_| {})
    }

    /// `output_blocking`, calling `started` with a handle on its group
    /// (`GroupSignal`) once it runs and before anything waits on it, for a
    /// caller that may have to signal it meanwhile.
    #[track_caller]
    pub fn output_blocking_started(
        &mut self,
        limit: Option<Duration>,
        leftovers: Leftovers,
        started: impl FnOnce(GroupSignal),
    ) -> io::Result<Output> {
        self.output_stdio();
        self.own_group_once();
        output_started(&mut self.command, limit, leftovers, started)
    }

    /// Starts it for a caller that cannot await (`Owned`).
    #[track_caller]
    pub fn spawn_owned(&mut self, leftovers: Leftovers) -> io::Result<Owned> {
        self.own_group_once();
        Owned::start(&mut self.command, leftovers)
    }

    /// The command, taken out to start it on tokio, leaving one that runs
    /// nothing.
    #[cfg(feature = "tokio")]
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: an empty placeholder `Grouped::take` leaves behind, never started"
    )]
    fn take(&mut self) -> Command {
        std::mem::replace(&mut self.command, Command::new(""))
    }

    /// Starts it for a caller that awaits (`GroupChild`).
    #[cfg(feature = "tokio")]
    #[track_caller]
    pub fn spawn(&mut self, leftovers: Leftovers) -> io::Result<GroupChild> {
        self.own_group_once();
        GroupChild::spawn(self.take(), leftovers)
    }

    /// Runs it to its end, for at most `limit` when one is given, counted
    /// from before it starts (`GroupChild::output`). Past `limit` its group
    /// is killed while it is unreaped, and the error is `TimedOut`; for
    /// `Leftovers::Keep`, once it was reaped, what it left is left alone.
    #[cfg(feature = "tokio")]
    pub async fn output(
        &mut self,
        limit: Option<Duration>,
        leftovers: Leftovers,
    ) -> io::Result<Output> {
        // Set before the spawn, which can take a while: the limit covers it.
        let deadline = limit.map(|limit| tokio::time::Instant::now() + limit);
        self.output_stdio();
        let child = self.spawn(leftovers)?;
        match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, child.output())
                .await
                .map_err(|_| timed_out(limit))?,
            None => child.output().await,
        }
    }
}

/// The write end of the pipe `forward_interrupts`' handler wakes its
/// thread through.
static SIGNALLED: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(signal: libc::c_int) {
    // The first interrupt is how this process ends (`Forwarding`), recorded
    // here, before anything else can run: a command that returns before the
    // forwarder's thread wakes still ends by it. A lock-free atomic, safe in
    // a signal handler.
    let _ = FIRST.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
    let fd = SIGNALLED.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    // Only async-signal-safe calls: errno read and restored, one write.
    let errno = errno();
    // SAFETY: `errno` points at this thread's errno.
    let saved = unsafe { *errno };
    let byte = u8::try_from(signal).unwrap_or(0);
    // SAFETY: `fd` is the pipe's write end, which stays open, and `byte`
    // is one valid byte.
    unsafe {
        libc::write(fd, (&raw const byte).cast(), 1);
        *errno = saved;
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn errno() -> *mut libc::c_int {
    // SAFETY: returns this thread's errno.
    unsafe { libc::__errno_location() }
}

#[cfg(target_os = "macos")]
pub(crate) fn errno() -> *mut libc::c_int {
    // SAFETY: returns this thread's errno.
    unsafe { libc::__error() }
}

/// The first interrupt `forward_interrupts` passed on, or 0: how this
/// process ends (`Forwarding`).
static FIRST: AtomicI32 = AtomicI32::new(0);

/// For a command run in the foreground, from a terminal or a session's
/// service manager: on SIGINT, SIGTERM or SIGHUP, passes that signal on to
/// every process group this process started and has not reaped (a
/// `Leftovers::Shared` group's leader alone), as the
/// terminal or the manager would have sent it to a child in the caller's own
/// group, so a git cleans up (its `index.lock`, a half-made worktree) as it
/// does on Ctrl-C. Then it waits, reaping none, until every group it
/// signalled has its leader exited, and ends this process by that signal:
/// an interrupted program's failure is never handed back to the code that
/// ran it, which would go on (a restore swapping its store in, say). From
/// the interrupt on, nothing that runs or reaps a program returns: no
/// program starts, and no owner reaps its own. With no group to pass it to,
/// this process ends at once by the signal. A second such signal kills the
/// groups and ends this process by the first. A process that handles those
/// signals itself (the daemon) never calls this.
///
/// A signal ignored when this is first called, as one this process started
/// with ignored is, stays ignored, neither caught nor passed on, as a shell
/// and ssh leave one: `nohup` ignores SIGHUP so its command outlives the
/// terminal, and a script ignores SIGINT for a job it runs in the
/// background. The programs this process starts keep it ignored too, as
/// they inherit it.
///
/// Hold the returned `Forwarding` for the whole command: however the
/// command returns once interrupted, its drop ends this process by the
/// signal. Calling this again forwards nothing more and returns another
/// such guard.
pub fn forward_interrupts() -> io::Result<Forwarding> {
    static STARTED: Mutex<bool> = Mutex::new(false);
    let mut started = STARTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *started {
        return Ok(Forwarding { _private: () });
    }
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors `pipe` writes.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: `fd` is one of the pipe's, just made.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    let [read_end, write_end] = fds;
    thread("river-pilot-process-signals", move || {
        // The first interrupt; never returns once it has one.
        if let Some(signal) = next(read_end) {
            #[cfg(test)]
            held(Hold::AfterRead);
            let signal = match FIRST.load(Ordering::SeqCst) {
                0 => signal,
                first => first,
            };
            finish(signal, read_end);
        }
        // The pipe failed, which it does not: what waits for the end ends
        // the process itself. Set and told under the lock a waiter checks
        // it under, so none misses it.
        let _ending = ENDING
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        GONE.store(true, Ordering::SeqCst);
        ENDING.1.notify_all();
    })?;
    SIGNALLED.store(write_end, Ordering::Relaxed);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        if ignored(signal)? {
            continue;
        }
        // SAFETY: an all-zero `sigaction` is a valid value to fill in.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: `action` is a valid `sigaction` with an empty mask and a
        // handler that makes only async-signal-safe calls.
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    *started = true;
    Ok(Forwarding { _private: () })
}

/// Whether `signal` is ignored in this process (`SIG_IGN`), as `nohup` or a
/// script's background job leaves one: read, never changed.
pub(crate) fn ignored(signal: libc::c_int) -> io::Result<bool> {
    // SAFETY: an all-zero `sigaction` is a valid value to fill in.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action only reads the current one into `current`.
    if unsafe { libc::sigaction(signal, std::ptr::null(), &mut current) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(current.sa_sigaction == libc::SIG_IGN)
}

/// A foreground command's hold on `forward_interrupts`: dropped, as the
/// command returns or unwinds, it ends this process by the first interrupt
/// this process got, if it got one, once that interrupt has reached every
/// live group, whichever side gets there first.
#[must_use = "dropped, it ends the process by a forwarded interrupt: hold it for the whole command"]
pub struct Forwarding {
    _private: (),
}

impl Drop for Forwarding {
    fn drop(&mut self) {
        if FIRST.load(Ordering::SeqCst) != 0 {
            wait_for_the_end();
        }
    }
}

/// Ends this process with `code`, as `std::process::exit` does, unless it
/// got an interrupt it forwards (`forward_interrupts`): then it ends it by
/// that interrupt, once every group it signalled has its leader exited, as a
/// dropped `Forwarding` does. For a thread that ends the command while another
/// holds the `Forwarding`, which it cannot drop: `std::process::exit` there
/// would end an interrupted command by `code`, before its programs had
/// cleaned up.
pub fn exit_unless_interrupted(code: i32) -> ! {
    if FIRST.load(Ordering::SeqCst) != 0 {
        wait_for_the_end();
    }
    std::process::exit(code)
}

#[cfg(test)]
/// Makes owners linger between seeing their program's exit and taking the
/// registry's lock to reap it (`reaping`): the window in which a signal
/// sent outside that lock would reach a reaped group.
pub(crate) static LINGER: AtomicBool = AtomicBool::new(false);

/// Whether the forwarder's thread is gone, so the end is up to whatever
/// waits for it (`wait_for_the_end`). Its pipe never fails, so it never is.
static GONE: AtomicBool = AtomicBool::new(false);

/// What `wait_for_the_end` waits on: the forwarder's thread gone.
static ENDING: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

/// The next signal the handler sent through the pipe `read_end`, or the
/// watcher's wake-up (0); `None` should the pipe fail.
fn next(read_end: libc::c_int) -> Option<libc::c_int> {
    loop {
        let mut byte = 0u8;
        // SAFETY: `read_end` is the pipe's read end, which stays open, and
        // `byte` has room for the one byte read.
        let read = unsafe { libc::read(read_end, (&raw mut byte).cast(), 1) };
        if read == 1 {
            return Some(libc::c_int::from(byte));
        }
        if read == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return None;
        }
    }
}

/// The forwarder's thread, once interrupted by `signal`: takes the
/// registry's lock for good, so no program starts and no owner reaps its
/// leader from here on, and sends `signal` to every live group. With none,
/// this process ends at once. Otherwise a watcher waits, reaping none, for
/// every leader to exit, and wakes this thread, which ends each group as its
/// owner's reap would (`end_groups`) and the process by `signal`; a second
/// interrupt kills every live group and ends the process. Either way the
/// lock is held to the end, so every signal goes to an unreaped group.
fn finish(signal: libc::c_int, read_end: libc::c_int) -> ! {
    let mut live = live();
    INTERRUPTED.store(true, Ordering::SeqCst);
    #[cfg(test)]
    held(Hold::BeforeSignal);
    for group in live.groups().collect::<Vec<_>>() {
        signal_group(&live, group, signal);
    }
    if live.is_empty() {
        end_by(signal);
    }
    let leaders: Vec<i32> = live.groups().collect();
    let watching = thread("river-pilot-process-watch", move || {
        for leader in leaders {
            // Unreaped while the lock is held, so the id is its; an error
            // here is a leader already gone.
            let _ = exited_unreaped(leader, true);
        }
        wake();
    });
    if watching.is_err() {
        // Nothing can see them exit: the groups have the signal, and the
        // process ends by it now.
        end_by(signal);
    }
    // A second interrupt: what is still live is killed, and the command
    // ends by the first, whatever it was waiting on.
    if let Some(second) = next(read_end)
        && second != 0
    {
        kill_live_once(&live);
        end_by(signal)
    }
    // The watcher: every signalled leader has exited.
    end_groups(&mut live, read_end);
    end_by(signal)
}

/// A second interrupt's kill: every live group, once, under the registry's
/// lock this thread holds for good.
fn kill_live_once(live: &MutexGuard<'static, Live>) {
    for group in live.groups().collect::<Vec<_>>() {
        kill_group(live, group);
    }
}

/// Every live group, whose leader has exited, ended as its owner's reap
/// would. Those whose leftovers go with them (`Leftovers::Kill`), and those
/// their owners were ending, are killed until they are empty while their
/// zombie leaders hold the ids, on a thread of its own, since the kills
/// wait for the exits they cause: a second interrupt meanwhile still kills
/// every live group at once and ends the process. Then the leaders are
/// reaped, but for those of groups their owners were ending, whose kills
/// may still be running: never reaped, they hold their ids until the
/// process ends. One teardown, whichever way the command ends. The
/// registry's lock this thread holds for good keeps every leader unreaped
/// through the kills.
fn end_groups(live: &mut MutexGuard<'static, Live>, read_end: libc::c_int) {
    let killed: Vec<i32> = live
        .0
        .iter()
        // Never a group whose leftovers may serve others (`Leftovers::Shared`),
        // which no end marks as being ended either: no kill reaches its group.
        .filter(|entry| {
            entry.leftovers != Leftovers::Shared
                && (entry.leftovers == Leftovers::Kill || entry.ending)
        })
        .map(|entry| entry.group)
        .collect();
    let killing = {
        let killed = killed.clone();
        thread("river-pilot-process-end", move || {
            for group in killed {
                end_group(group);
            }
            wake();
        })
    };
    match killing {
        // No thread to spare: each is killed once, here.
        Err(_) => {
            for group in killed {
                kill_group(live, group);
            }
        }
        Ok(()) => {
            // Anything but the end thread's word that it is done (`wake`), a
            // second interrupt or the pipe failing, kills every live group
            // at once and ends here, reaping none: that thread may still be
            // killing them.
            if next(read_end) != Some(0) {
                kill_live_once(live);
                return;
            }
        }
    }
    for (group, ending) in live
        .0
        .iter()
        .map(|entry| (entry.group, entry.ending))
        .collect::<Vec<_>>()
    {
        if ending {
            continue;
        }
        // SAFETY: `waitpid` writes nothing with a null status. `group` is
        // this process's child, exited and unreaped: its owner waits for the
        // end and never reaps it now.
        unsafe {
            libc::waitpid(group, std::ptr::null_mut(), libc::WNOHANG);
        }
        live.remove(group);
    }
}

/// Wakes the forwarder's thread with 0, which no signal is.
fn wake() {
    let fd = SIGNALLED.load(Ordering::Relaxed);
    let byte = 0u8;
    // SAFETY: `fd` is the pipe's write end, which stays open, and `byte` is
    // one valid byte.
    unsafe {
        libc::write(fd, (&raw const byte).cast(), 1);
    }
}

/// Never returns, once this process got an interrupt it forwards: the
/// forwarder's thread ends the process (`finish`), once the interrupt has
/// reached every group and they have exited. A command that would go on
/// past an interrupted program, its start refused, its owner about to
/// reap or drop it, or the command returning, waits here instead. Should
/// that thread be gone, which it is not, this ends the process itself.
pub(crate) fn wait_for_the_end() -> ! {
    #[cfg(test)]
    seen(|seen| seen.waiting = true);
    let mut ending = ENDING
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        if GONE.load(Ordering::SeqCst) {
            let signal = match FIRST.load(Ordering::SeqCst) {
                0 => libc::SIGTERM,
                first => first,
            };
            let live = live();
            for group in live.groups() {
                signal_group(&live, group, signal);
            }
            end_by(signal);
        }
        ending = ENDING
            .1
            .wait(ending)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

#[cfg(test)]
/// Where the tests hold the forwarder's thread to open a race's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    Nothing,
    /// Once it has read the handler's byte, before it takes the registry's
    /// lock, until something waits for the end (`wait_for_the_end`).
    AfterRead,
    /// Under the registry's lock, before it signals the groups, until
    /// something waits for the end.
    BeforeSignal,
}

#[cfg(test)]
pub(crate) static HOLD: Mutex<Hold> = Mutex::new(Hold::Nothing);

#[cfg(test)]
/// What the held forwarder and `Forwarding`'s drop have reached.
#[derive(Default)]
pub(crate) struct Seen {
    pub(crate) read: bool,
    pub(crate) holding: bool,
    /// Something waits for the end (`wait_for_the_end`).
    pub(crate) waiting: bool,
}

#[cfg(test)]
pub(crate) static SEEN: (Mutex<Seen>, std::sync::Condvar) = (
    Mutex::new(Seen {
        read: false,
        holding: false,
        waiting: false,
    }),
    std::sync::Condvar::new(),
);

#[cfg(test)]
fn seen(update: impl FnOnce(&mut Seen)) {
    let mut seen = SEEN
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    update(&mut seen);
    SEEN.1.notify_all();
}

#[cfg(test)]
/// Waits until `reached` holds of what was seen.
pub(crate) fn wait_seen(reached: impl Fn(&Seen) -> bool) {
    let mut seen = SEEN
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !reached(&seen) {
        seen = SEEN
            .1
            .wait(seen)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

#[cfg(test)]
/// Holds the forwarder's thread at `at`, should the test ask it to.
fn held(at: Hold) {
    let hold = *HOLD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if hold != at {
        return;
    }
    match at {
        Hold::AfterRead => {
            seen(|seen| seen.read = true);
            wait_seen(|seen| seen.waiting);
        }
        Hold::BeforeSignal => {
            seen(|seen| seen.holding = true);
            wait_seen(|seen| seen.waiting);
        }
        Hold::Nothing => {}
    }
}

/// Ends this process by `signal`, as the signal would have.
fn end_by(signal: libc::c_int) -> ! {
    // SAFETY: restores the signal's default action and raises it on this
    // thread, which ends the process as the signal would have; should it
    // not (blocked, say), `_exit` ends it with no exit handler or destructor
    // run that could hold it up.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
        libc::_exit(128 + signal)
    }
}
