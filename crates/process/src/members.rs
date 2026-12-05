//! Ending a process group to its last member (`kill_group_until_empty`).

use std::io;

/// A kill of a process group, sent while the caller holds its leader
/// unreaped, live or exited. On macOS it watches each member it was sent to
/// for its exit, so the group's end (`kill_group_until_empty`) waits for
/// those exits rather than look at the group again and again.
pub(crate) struct GroupKill {
    #[cfg(target_os = "macos")]
    exits: Option<mac::Exits>,
}

impl GroupKill {
    /// Kills the group `leader` leads with SIGKILL, without blocking. What
    /// it could not do, the group's end does again, and reports.
    pub(crate) fn send(leader: i32) -> Self {
        #[cfg(target_os = "macos")]
        let exits = mac::members(leader).ok().and_then(|listed| {
            let alive: Vec<mac::Identity> = listed
                .iter()
                .filter_map(|looked| match *looked {
                    mac::Looked::Alive(identity) => Some(identity),
                    _ => None,
                })
                .collect();
            mac::Exits::watch(&alive, leader, &mut Vec::new()).ok()
        });
        let _ = kill(leader);
        GroupKill {
            #[cfg(target_os = "macos")]
            exits,
        }
    }
}

/// Kills the process group `leader` leads with SIGKILL until no process in
/// it can run again, `leader` aside, which must have exited (`exited_unreaped`)
/// and be held unreaped by the caller, which only this crate's group ends
/// are (`end_group`): its zombie keeps the id the group's,
/// so no kill here reaches another group, and as a zombie it starts nothing
/// more. `earlier` are the kills sent to the group before (`GroupKill`),
/// whose exits it waits for first. It blocks, so call it off an async
/// runtime's workers.
///
/// On Linux one kill reaches every member: a fork looks again for a pending
/// group signal. On macOS a kill that lands while a member forks can miss
/// the new child, so the group's members are listed, each by its pid and the
/// id XNU gives it for the boot, so a pid another process took is never one
/// seen ended; those alive are watched for their exits, killed, and waited
/// for. It ends only once a fresh listing, taken after every member of the
/// one before was seen ended, lists none not already seen ended: a child
/// forked before its parent's exit is in that listing (`mac::looked_at`).
///
/// No limit: each kill reaches what is there, and a killed process forks
/// nothing more. An error is a kill or a look this process may not make,
/// and is never taken for an empty group.
#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(dead_code, reason = "on Linux a group's end sends its one kill itself")
)]
pub(crate) fn kill_group_until_empty(leader: i32, earlier: Vec<GroupKill>) -> io::Result<()> {
    #[cfg(not(target_os = "macos"))]
    {
        drop(earlier);
        kill(leader)
    }
    #[cfg(target_os = "macos")]
    {
        let mut ended: Vec<mac::Identity> = Vec::new();
        for sent in earlier {
            if let Some(exits) = sent.exits {
                exits.wait(leader, &mut ended)?;
            }
        }
        // Pids the listing before could not tell from another process.
        let mut unknown: Vec<libc::pid_t> = Vec::new();
        loop {
            let listed = mac::members(leader)?;
            let unknown_now = mac::unknown(&listed);
            if let Some(pid) = unknown_now.iter().find(|pid| unknown.contains(pid)) {
                return Err(io::Error::other(format!(
                    "process {pid} in group {leader} could not be told from another, twice running"
                )));
            }
            unknown = unknown_now;
            match mac::step(&listed, &mut ended) {
                mac::Step::Done => return Ok(()),
                mac::Step::Again => {}
                mac::Step::Denied(pid) => return Err(mac::denied(pid, leader)),
                mac::Step::Kill(alive) => {
                    let exits = mac::Exits::watch(&alive, leader, &mut ended)?;
                    #[cfg(test)]
                    if let Some(hook) = mac::AFTER_WATCH.with(|hook| hook.borrow_mut().take()) {
                        hook();
                    }
                    kill(leader)?;
                    exits.wait(leader, &mut ended)?;
                }
            }
        }
    }
}

/// Waits, blocking, for child `pid`, which the caller holds unreaped, to
/// post its exit (`NOTE_EXIT`, which a stop does not post); at once if it is
/// already exiting or a zombie, which kqueue no longer watches
/// (`mac::Exits::watch`). For a wait its `waitid` answered with a stop
/// (`exited_unreaped`), which then asks again.
#[cfg(target_os = "macos")]
pub(crate) fn wait_for_exit(pid: i32) -> io::Result<()> {
    mac::wait_for_exit(pid)
}

/// Sends SIGKILL to the group `leader` leads, which the caller holds
/// unreaped.
fn kill(leader: i32) -> io::Result<()> {
    #[cfg(test)]
    if crate::exited_unreaped(leader, false).is_err() {
        // The leader is reaped: the id may be another group's.
        eprintln!("killed group {leader}, whose leader was reaped");
        std::process::abort();
    }
    // SAFETY: `killpg` takes no memory. The caller holds `leader`, the
    // group's id, unreaped.
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: this crate's own group kill, sent while it holds the group's leader unreaped"
    )]
    let killed = unsafe { libc::killpg(leader, libc::SIGKILL) };
    if killed == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(()),
        // Not a denial on its own. XNU's group kill (bsd/kern/kern_sig.c)
        // skips zombies and processes already exiting, and answers EPERM
        // when it signalled none: for a group whose only process left is its
        // zombie leader, as at the end of every command that leaves nothing
        // behind, it is the usual answer. Taking it for a denial would log a
        // false "may run on" for nearly every run. The listings decide: a
        // live member this process may not signal is an error there.
        #[cfg(target_os = "macos")]
        Some(libc::EPERM) => Ok(()),
        _ => Err(error),
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::{
        io,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
    };

    /// A process: its pid, and the id XNU gives it for the boot
    /// (`p_uniqueid`), never another process's, kept across exec.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Identity {
        pub(super) pid: libc::pid_t,
        unique: u64,
    }

    /// A listed member, as it was looked at.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Looked {
        /// Alive, and this process may signal it.
        Alive(Identity),
        /// Alive, and this process may not signal it.
        Protected(Identity),
        /// Exiting or a zombie: it never runs again (`looked_at`).
        Ended(Identity),
        /// Gone by the time it was looked at, or no longer of the group: it
        /// may have forked as it was listed, so the group is listed again.
        Gone(libc::pid_t),
    }

    /// What one listing of the group calls for.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Step {
        /// None is alive, and none was not seen ended before.
        Done,
        /// None is alive, and one was not seen ended before: it may have
        /// forked as it was listed, so list again.
        Again,
        /// These are alive: watch them, kill them, and wait for their exits.
        Kill(Vec<Identity>),
        /// This one is alive, and this process may not signal it.
        Denied(libc::pid_t),
    }

    /// The step a listing calls for, given the members seen ended before,
    /// which it adds to.
    pub(super) fn step(listed: &[Looked], ended: &mut Vec<Identity>) -> Step {
        let mut alive = Vec::new();
        let mut new = false;
        for looked in listed {
            match *looked {
                Looked::Alive(identity) => alive.push(identity),
                Looked::Protected(identity) => return Step::Denied(identity.pid),
                Looked::Ended(identity) => {
                    if !ended.contains(&identity) {
                        ended.push(identity);
                        new = true;
                    }
                }
                Looked::Gone(_) => new = true,
            }
        }
        if !alive.is_empty() {
            Step::Kill(alive)
        } else if new {
            Step::Again
        } else {
            Step::Done
        }
    }

    /// The pids in `listed` gone before they could be told from another
    /// process.
    pub(super) fn unknown(listed: &[Looked]) -> Vec<libc::pid_t> {
        listed
            .iter()
            .filter_map(|looked| match *looked {
                Looked::Gone(pid) => Some(pid),
                _ => None,
            })
            .collect()
    }

    pub(super) fn denied(pid: libc::pid_t, group: i32) -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("process {pid} in group {group} may not be killed by this process"),
        )
    }

    /// `sys/proc_info.h`'s flag for a process that is exiting.
    pub(super) const PROC_FLAG_INEXIT: u32 = 4;

    /// `sys/proc_info_private.h`'s flavor for a process's ids, which, like
    /// `PROC_PIDT_SHORTBSDINFO`, `proc_pidinfo` answers for any process this
    /// one may list, of any user, zombies included (bsd/kern/proc_info.c).
    const PROC_PIDUNIQIDENTIFIERINFO: libc::c_int = 17;

    /// `struct proc_uniqidentifierinfo`.
    #[repr(C)]
    struct UniqueIds {
        uuid: [u8; 16],
        unique: u64,
        parent_unique: u64,
        reserved: [u64; 3],
    }

    /// What a test runs between a listing and its looks, given the pids
    /// listed.
    #[cfg(test)]
    pub(super) type Between = Box<dyn FnOnce(&[libc::pid_t])>;

    #[cfg(test)]
    thread_local! {
        /// Run once, between this thread's next listing and its looks.
        pub(super) static BETWEEN: std::cell::RefCell<Option<Between>> =
            const { std::cell::RefCell::new(None) };
        /// The listings this thread has taken.
        pub(super) static LISTINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Run once, between this thread's next watch of the members and
        /// its kill of them.
        pub(super) static AFTER_WATCH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// The processes in the group `leader` leads, `leader` aside, each as it
    /// was looked at.
    pub(super) fn members(leader: i32) -> io::Result<Vec<Looked>> {
        let mut pids: Vec<libc::pid_t> = vec![0; 64];
        let listed = loop {
            let bytes = libc::c_int::try_from(pids.len() * size_of::<libc::pid_t>())
                .unwrap_or(libc::c_int::MAX);
            // SAFETY: `errno` is this thread's; `pids` has room for `bytes`
            // bytes, which `proc_listpgrppids` fills with pids, returning how
            // many. A listing it may not make says 0 and sets errno, which is
            // cleared first to tell it from an empty one.
            let count = unsafe {
                *crate::errno() = 0;
                libc::proc_listpgrppids(leader, pids.as_mut_ptr().cast(), bytes)
            };
            let failed = io::Error::last_os_error();
            let count = match usize::try_from(count) {
                Ok(0) if failed.raw_os_error().is_some_and(|code| code != 0) => {
                    return Err(failed);
                }
                Ok(count) => count,
                Err(_) => return Err(failed),
            };
            if count < pids.len() {
                break count;
            }
            pids.resize(pids.len() * 2, 0);
        };
        #[cfg(test)]
        {
            LISTINGS.with(|listings| listings.set(listings.get() + 1));
            if let Some(between) = BETWEEN.with(|between| between.borrow_mut().take()) {
                between(&pids[..listed]);
            }
        }
        pids[..listed]
            .iter()
            .filter(|&&pid| pid != leader)
            .map(|&pid| looked_at(pid, leader))
            .collect()
    }

    /// `pid` as it is now, in the group `group`. Gone only when the system
    /// says so (ESRCH), or when the pid is another process's or of another
    /// group; a look this process may not make is an error.
    ///
    /// An exiting process counts as ended, as a zombie does, neither
    /// waited for nor an error. XNU sets `P_LEXIT`, which `proc_pidinfo`
    /// reports as `PROC_FLAG_INEXIT` (bsd/kern/proc_info.c), only once a
    /// process's exit is committed: it never runs user code again. A child
    /// it was forking joined the group in `forkproc` (bsd/kern/kern_fork.c,
    /// `pgrp_enter_locked`) before `fork1` looks at the parent's `P_LEXIT`,
    /// and is killed there should it be set: so a child that runs is in any
    /// listing taken after its parent was seen exiting. `posix_spawn` has no
    /// such check (bsd/kern/kern_exec.c): a member with several threads
    /// that exits on its own while another of its threads is in
    /// `posix_spawn` can start a child after a listing counted it ended.
    /// The members this code watched and kills are not exposed: their exit is waited
    /// for (`NOTE_EXIT`, posted once their last thread is gone) before the
    /// group is listed again. And `NOTE_EXIT` is
    /// posted (bsd/kern/kern_exit.c, `proc_exit`) before the process is a
    /// zombie, so a member waited for can still be listed as exiting, as can
    /// one ending on its own as the kills start: taking it for a refusal
    /// would report a false "may run on", and waiting on it, which kqueue
    /// no longer allows, would spin.
    pub(super) fn looked_at(pid: libc::pid_t, group: i32) -> io::Result<Looked> {
        let gone = Ok(Looked::Gone(pid));
        let Some(unique) = unique_id(pid)? else {
            return gone;
        };
        let Some(info) = short_info(pid)? else {
            return gone;
        };
        // The info is the same process's only if the pid was its throughout.
        if unique_id(pid)? != Some(unique)
            || !u32::try_from(group).is_ok_and(|group| info.pbsi_pgid == group)
        {
            return gone;
        }
        let identity = Identity { pid, unique };
        if info.pbsi_status == libc::SZOMB || info.pbsi_flags & PROC_FLAG_INEXIT != 0 {
            return Ok(Looked::Ended(identity));
        }
        // SAFETY: `kill` takes no memory. Signal 0 sends nothing: it only
        // asks whether this process may signal `pid`.
        #[expect(
            clippy::disallowed_methods,
            reason = "helper: this crate asks whether it may signal one member, by its pid; signal 0 sends nothing"
        )]
        let asked = unsafe { libc::kill(pid, 0) };
        let may = asked == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::EPERM);
        // About the process `identity` only if the pid is still its.
        if unique_id(pid)? != Some(unique) {
            return gone;
        }
        Ok(if may {
            Looked::Alive(identity)
        } else {
            Looked::Protected(identity)
        })
    }

    /// What `proc_pidinfo` failing means: no such process (ESRCH), `None`;
    /// anything else, a look this process may not make, an error.
    fn none_or_error<T>() -> io::Result<Option<T>> {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            Some(code) if code != 0 => Err(error),
            _ => Err(io::Error::other("proc_pidinfo answered short")),
        }
    }

    /// Fills `info` with `pid`'s `flavor`, a zombie's too.
    fn pid_info<T>(pid: libc::pid_t, flavor: libc::c_int, info: &mut T) -> io::Result<Option<()>> {
        let size = libc::c_int::try_from(size_of::<T>()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `errno` is this thread's, cleared to tell a failure that
        // sets none; `info` has room for `size` bytes, which `proc_pidinfo`
        // fills. 1: a zombie's too.
        let filled = unsafe {
            *crate::errno() = 0;
            libc::proc_pidinfo(pid, flavor, 1, std::ptr::from_mut(info).cast(), size)
        };
        if filled == size {
            Ok(Some(()))
        } else {
            none_or_error()
        }
    }

    /// `pid`'s unique id, or `None` if there is no such process.
    fn unique_id(pid: libc::pid_t) -> io::Result<Option<u64>> {
        let mut ids = UniqueIds {
            uuid: [0; 16],
            unique: 0,
            parent_unique: 0,
            reserved: [0; 3],
        };
        Ok(pid_info(pid, PROC_PIDUNIQIDENTIFIERINFO, &mut ids)?.map(|()| ids.unique))
    }

    /// `pid`'s short BSD info, or `None` if there is no such process.
    pub(super) fn short_info(pid: libc::pid_t) -> io::Result<Option<libc::proc_bsdshortinfo>> {
        // SAFETY: an all-zero `proc_bsdshortinfo` is a valid value to fill.
        let mut info: libc::proc_bsdshortinfo = unsafe { std::mem::zeroed() };
        Ok(pid_info(pid, libc::PROC_PIDT_SHORTBSDINFO, &mut info)?.map(|()| info))
    }

    /// A kqueue watching processes for their exits.
    pub(super) struct Exits {
        queue: OwnedFd,
        watched: Vec<Identity>,
    }

    impl Exits {
        /// Watches each of `alive`, members of the group `group` alive as
        /// they were looked at, for its exit, before they are killed. Each
        /// is looked at again once watched, so the watch is on the process
        /// it was; one ended since, its pid gone or another's, is added to
        /// `ended` instead.
        pub(super) fn watch(
            alive: &[Identity],
            group: i32,
            ended: &mut Vec<Identity>,
        ) -> io::Result<Self> {
            // SAFETY: `kqueue` takes no memory.
            let queue = unsafe { libc::kqueue() };
            if queue < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `queue` is a new descriptor, this one's to close.
            let queue = unsafe { OwnedFd::from_raw_fd(queue) };
            let mut watched = Vec::new();
            for &member in alive {
                let added = change(&queue, member.pid, libc::EV_ADD | libc::EV_ONESHOT);
                if let Err(error) = &added
                    && error.raw_os_error() != Some(libc::ESRCH)
                {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("watching process {} for its exit: {error}", member.pid),
                    ));
                }
                match looked_at(member.pid, group)? {
                    Looked::Protected(now) if now == member => {
                        return Err(denied(member.pid, group));
                    }
                    // Watched before it posted its exit, which it posts
                    // once dead whatever it is now.
                    Looked::Alive(now) | Looked::Ended(now) if now == member && added.is_ok() => {
                        watched.push(member);
                    }
                    Looked::Alive(now) if now == member => {
                        return Err(io::Error::other(format!(
                            "process {} in group {group} could not be watched for its exit",
                            member.pid
                        )));
                    }
                    // Ended, or its pid gone or another's: it never runs
                    // again, and the watch, should there be one, may be on
                    // another process.
                    _ => {
                        if added.is_ok() {
                            let _ = change(&queue, member.pid, libc::EV_DELETE);
                        }
                        ended.push(member);
                    }
                }
            }
            Ok(Exits { queue, watched })
        }

        /// Waits, blocking, until each watched process the kill reached has
        /// exited, then adds them to `ended`. Called once the group was
        /// killed: each is looked at again first, and only one still in the
        /// group then is waited for, as the kill reached every process in
        /// the group as it ran. One that left the group before the kill
        /// (`setpgid`, `setsid`) is not the group's: it is not waited for,
        /// and its exit, should it ever come, is not counted. One this
        /// process may no longer signal, which the kill may have missed, is
        /// an error, not a wait without end.
        pub(super) fn wait(self, group: i32, ended: &mut Vec<Identity>) -> io::Result<()> {
            let mut reached = Vec::new();
            for &member in &self.watched {
                match looked_at(member.pid, group)? {
                    Looked::Protected(now) if now == member => {
                        return Err(denied(member.pid, group));
                    }
                    Looked::Alive(now) | Looked::Ended(now) if now == member => {
                        reached.push(member)
                    }
                    // Its pid gone or another's: it ended.
                    _ if unique_id(member.pid)? != Some(member.unique) => {
                        let _ = change(&self.queue, member.pid, libc::EV_DELETE);
                        ended.push(member);
                    }
                    // Out of the group: it left before the kill.
                    _ => {
                        let _ = change(&self.queue, member.pid, libc::EV_DELETE);
                        tracing::debug!(
                            pid = member.pid,
                            group,
                            "a process left the group before its kill, and is not waited for"
                        );
                    }
                }
            }
            let mut left: Vec<libc::pid_t> = reached.iter().map(|member| member.pid).collect();
            while !left.is_empty() {
                // SAFETY: an all-zero `kevent` is a valid value to fill.
                let mut event: libc::kevent = unsafe { std::mem::zeroed() };
                // SAFETY: `event` has room for the one event read. No
                // timeout: each was killed, and exits.
                let got = unsafe {
                    libc::kevent(
                        self.queue.as_raw_fd(),
                        std::ptr::null(),
                        0,
                        &mut event,
                        1,
                        std::ptr::null(),
                    )
                };
                if got < 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(error);
                }
                if event.flags & libc::EV_ERROR != 0 {
                    return Err(io::Error::from_raw_os_error(
                        i32::try_from(event.data).unwrap_or(libc::EIO),
                    ));
                }
                if got == 1 && event.fflags & libc::NOTE_EXIT != 0 {
                    left.retain(|&pid| libc::uintptr_t::try_from(pid).ok() != Some(event.ident));
                }
            }
            ended.extend(reached);
            Ok(())
        }
    }

    /// Waits for `pid`'s exit (`super::wait_for_exit`).
    pub(super) fn wait_for_exit(pid: libc::pid_t) -> io::Result<()> {
        // SAFETY: `kqueue` takes no memory.
        let queue = unsafe { libc::kqueue() };
        if queue < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `queue` is a new descriptor, this one's to close.
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        match change(&queue, pid, libc::EV_ADD | libc::EV_ONESHOT) {
            Ok(()) => {}
            // Exiting or a zombie: its exit is there for `waitid` to see.
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => return Ok(()),
            Err(error) => return Err(error),
        }
        loop {
            // SAFETY: an all-zero `kevent` is a valid value to fill.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            // SAFETY: `event` has room for the one event read. No timeout:
            // the watch was added before the exit was posted, which comes.
            let got = unsafe {
                libc::kevent(
                    queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &mut event,
                    1,
                    std::ptr::null(),
                )
            };
            if got < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(error);
            }
            if event.flags & libc::EV_ERROR != 0 {
                return Err(io::Error::from_raw_os_error(
                    i32::try_from(event.data).unwrap_or(libc::EIO),
                ));
            }
            if got == 1 && event.fflags & libc::NOTE_EXIT != 0 {
                return Ok(());
            }
        }
    }

    /// Adds or deletes (`flags`) the watch on `pid`'s exit in `queue`.
    fn change(queue: &OwnedFd, pid: libc::pid_t, flags: u16) -> io::Result<()> {
        let ident = libc::uintptr_t::try_from(pid).map_err(io::Error::other)?;
        let change = libc::kevent {
            ident,
            filter: libc::EVFILT_PROC,
            flags,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        loop {
            // SAFETY: `change` is a valid `kevent` to apply; no event is
            // read here.
            let applied = unsafe {
                libc::kevent(
                    queue.as_raw_fd(),
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if applied == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINTR) {
                return Err(error);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn id(pid: libc::pid_t, unique: u64) -> Identity {
            Identity { pid, unique }
        }

        /// A listing ends the kills only when it lists nothing alive and
        /// nothing not seen ended before, a pid another process took since
        /// included; an exiting member is ended, neither waited for nor a
        /// refusal.
        #[test]
        fn a_listing_ends_the_kills_only_with_nothing_new() {
            let mut ended = Vec::new();
            let exiting = [Looked::Ended(id(5, 1))];
            assert_eq!(step(&exiting, &mut ended), Step::Again);
            assert_eq!(step(&exiting, &mut ended), Step::Done);
            // The pid, gone by the time it was looked at: maybe another's.
            assert_eq!(step(&[Looked::Gone(5)], &mut ended), Step::Again);
            // The pid, another process's, ended too: new.
            let reused = [Looked::Ended(id(5, 2))];
            assert_eq!(step(&reused, &mut ended), Step::Again);
            assert_eq!(step(&reused, &mut ended), Step::Done);
            let alive = [Looked::Ended(id(5, 2)), Looked::Alive(id(6, 3))];
            assert_eq!(step(&alive, &mut ended), Step::Kill(vec![id(6, 3)]));
            let protected = [Looked::Protected(id(7, 4))];
            assert_eq!(step(&protected, &mut ended), Step::Denied(7));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Read,
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::Duration,
    };

    use super::*;

    /// The test's own bound on what it waits for, never a limit of the code.
    const BOUND: Duration = Duration::from_secs(20);

    /// A shell, in a group of its own, that exits leaving `left` running;
    /// what it leaves holds its output.
    fn leaving(left: &str) -> std::process::Child {
        running(&format!("{left} & exit 0"))
    }

    /// A shell running `script`, in a group of its own.
    fn running(script: &str) -> std::process::Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("starting the shell")
    }

    /// Whether the output every process of the group held ended within the
    /// test's bound: every one of them ended. If not, who holds it is
    /// printed.
    fn all_ended(mut output: std::process::ChildStdout) -> bool {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&output);
        let (ended, end) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            let _ = output.read_to_end(&mut rest);
            let _ = ended.send(());
        });
        if end.recv_timeout(BOUND).is_ok() {
            return true;
        }
        eprintln!("the output is held by:\n{}", holders(fd));
        false
    }

    /// The processes holding the pipe whose read end is this process's
    /// `fd`, as `lsof` and `ps` see them: for a failure's message.
    fn holders(fd: i32) -> String {
        let me = std::process::id().to_string();
        let Ok(listed) = Command::new("lsof").args(["-n", "-P", "-w"]).output() else {
            return "lsof failed".to_owned();
        };
        let listed = String::from_utf8_lossy(&listed.stdout);
        let ours = fd.to_string();
        let Some(pipe) = listed.lines().find_map(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            let fd_column = columns
                .get(3)
                .map(|column| column.trim_end_matches(|c: char| c.is_ascii_alphabetic()));
            (columns.get(1) == Some(&me.as_str()) && fd_column == Some(ours.as_str()))
                .then(|| {
                    columns
                        .last()
                        .map(|name| name.trim_start_matches("->").to_owned())
                })
                .flatten()
        }) else {
            let mine: Vec<&str> = listed
                .lines()
                .filter(|line| line.split_whitespace().nth(1) == Some(me.as_str()))
                .collect();
            return format!("fd {fd} not found by lsof among:\n{}", mine.join("\n"));
        };
        let held: Vec<&str> = listed
            .lines()
            .filter(|line| line.contains(&pipe) && line.contains("PIPE"))
            .collect();
        let pids: Vec<&str> = held
            .iter()
            .filter_map(|line| line.split_whitespace().nth(1))
            .collect();
        let ps = Command::new("ps")
            .args([
                "-o",
                "pid,ppid,pgid,stat,etime,command",
                "-p",
                &pids.join(","),
            ])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        format!("{}\n{ps}", held.join("\n"))
    }

    /// A shell forking 200 children as fast as it can, each sleeping 30 s,
    /// past the test's bound; it says `forking` once 20 are started.
    const FORKING: &str = "(i=0; while [ $i -lt 200 ]; do sleep 30 & i=$((i+1)); [ $i = 20 ] && echo forking; done; wait)";

    /// Reads `output` up to the end of its next line.
    fn line(output: &mut std::process::ChildStdout) -> Option<String> {
        let mut read = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match output.read(&mut byte) {
                Ok(1) if byte[0] == b'\n' => return String::from_utf8(read).ok(),
                Ok(1) => read.push(byte[0]),
                _ => return None,
            }
        }
    }

    /// A group whose leader exited while a member forks without pause is
    /// left with no process, a child forked as a kill landed included, and
    /// no error: it is killed once the forking has begun.
    #[test]
    fn a_group_that_forks_as_it_is_killed_is_left_empty() {
        for round in 0..10 {
            let mut leader = leaving(FORKING);
            let mut output = leader.stdout.take().expect("piped stdout");
            let pid = i32::try_from(leader.id()).expect("a pid");
            crate::exited_unreaped(pid, true).expect("seeing the leader exit");
            // Killed while its shell forks, not before it has started.
            assert!(
                line(&mut output).is_some(),
                "round {round}: it never forked"
            );
            let killed = kill_group_until_empty(pid, Vec::new());
            leader.wait().expect("reaping the leader");
            assert!(killed.is_ok(), "round {round}: {killed:?}");
            assert!(all_ended(output), "round {round}: a forked child ran on");
        }
    }

    /// A group with nothing left but its zombie leader, as at the end of
    /// every command that leaves nothing behind, is empty: no error, though
    /// macOS answers its kill with EPERM.
    #[test]
    fn a_group_with_only_its_zombie_leader_is_empty() {
        for round in 0..20 {
            let mut leader = leaving(":");
            let pid = i32::try_from(leader.id()).expect("a pid");
            crate::exited_unreaped(pid, true).expect("seeing the leader exit");
            let killed = kill_group_until_empty(pid, Vec::new());
            leader.wait().expect("reaping the leader");
            assert!(killed.is_ok(), "round {round}: {killed:?}");
        }
    }

    /// A FIFO in a directory of its own, and the line that releases what
    /// reads it. The gate holds a read end of its own, which it never
    /// reads, so releasing it never waits for the member to open the FIFO:
    /// a member that never gets there is seen not exiting, within the
    /// test's bound, rather than leaving the release blocked in its open.
    #[cfg(target_os = "macos")]
    struct Gate {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        _held: std::fs::File,
    }

    #[cfg(target_os = "macos")]
    impl Gate {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("a directory");
            let path = dir.path().join("go");
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
                .expect("a path without NUL");
            // SAFETY: `name` is a valid C string.
            assert_eq!(
                unsafe { libc::mkfifo(name.as_ptr(), 0o600) },
                0,
                "making the FIFO"
            );
            // A read end, opened without waiting for a writer.
            let held = std::os::unix::fs::OpenOptionsExt::custom_flags(
                std::fs::OpenOptions::new().read(true),
                libc::O_NONBLOCK,
            )
            .open(&path)
            .expect("holding the FIFO's read end");
            Gate {
                _dir: dir,
                path,
                _held: held,
            }
        }

        fn shell_path(&self) -> String {
            self.path.display().to_string()
        }

        /// Releases what reads the FIFO with a line, which the FIFO keeps
        /// for it whatever the order of the opens. The gate's own read end
        /// lets the open return at once.
        fn release(&self) {
            std::fs::write(&self.path, "go\n").expect("releasing the member");
        }
    }

    /// Releases the process `pid` through `gate`, and waits, within the
    /// test's bound, for it to exit.
    #[cfg(target_os = "macos")]
    fn release_and_wait(gate: &Gate, pid: libc::pid_t) {
        // SAFETY: `kqueue` takes no memory.
        let queue = unsafe { libc::kqueue() };
        assert!(queue >= 0, "a kqueue");
        let change = libc::kevent {
            ident: libc::uintptr_t::try_from(pid).expect("a pid"),
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: `change` is a valid `kevent` to apply.
        let added =
            unsafe { libc::kevent(queue, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        assert_eq!(added, 0, "watching the member");
        gate.release();
        // SAFETY: an all-zero `kevent` is a valid value to fill.
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let until = std::time::Instant::now() + BOUND;
        let got = loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let bound = libc::timespec {
                tv_sec: libc::time_t::try_from(left.as_secs()).expect("a bound"),
                tv_nsec: libc::c_long::from(left.subsec_nanos()),
            };
            // SAFETY: `event` has room for the one event read.
            let got = unsafe { libc::kevent(queue, std::ptr::null(), 0, &mut event, 1, &bound) };
            // A signal another test sends this process (an interrupt the
            // forwarding tests pass on) cuts the wait short: wait again.
            let error = std::io::Error::last_os_error();
            if got < 0 && error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break (got, error);
        };
        // SAFETY: `queue` is this function's own descriptor.
        unsafe {
            libc::close(queue);
        }
        let (got, error) = got;
        assert_eq!(got, 1, "the member never exited: {error}");
    }

    /// A member alive as the group is listed that forks and exits before it
    /// is looked at leaves a child out of that listing: the next one, taken
    /// once every member was seen ended, finds it, and it is killed.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_forked_between_the_listing_and_the_looks_is_killed() {
        for round in 0..10 {
            let gate = Gate::new();
            let mut leader = running(&format!(
                "(read _ <> '{}'; sleep 30 & exit 0) & echo $!; exit 0",
                gate.shell_path()
            ));
            let mut output = leader.stdout.take().expect("piped stdout");
            let pid = i32::try_from(leader.id()).expect("a pid");
            let member: libc::pid_t = line(&mut output)
                .and_then(|line| line.trim().parse().ok())
                .expect("the member's pid");
            crate::exited_unreaped(pid, true).expect("seeing the leader exit");
            mac::BETWEEN.with(|between| {
                *between.borrow_mut() = Some(Box::new(move |listed: &[libc::pid_t]| {
                    assert!(listed.contains(&member), "the member was not listed");
                    release_and_wait(&gate, member);
                }));
            });
            let killed = kill_group_until_empty(pid, Vec::new());
            leader.wait().expect("reaping the leader");
            assert!(killed.is_ok(), "round {round}: {killed:?}");
            assert!(all_ended(output), "round {round}: the forked child ran on");
        }
    }

    /// A member that leaves the group between its watch and the kill
    /// (`setsid`) is not the group's: the kill does not reach it, and the
    /// group's end returns without waiting for it, which would be until it
    /// exits on its own: it waits for a second line on its gate, which the
    /// test writes only once the end has returned, or past its bound.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_member_that_leaves_the_group_before_the_kill_is_not_waited_for() {
        for round in 0..10 {
            let gate = Gate::new();
            let mut leader = leaving(&format!(
                "perl -MPOSIX -e '$| = 1; print qq($$\\n); open(my $go, q(+<), $ARGV[0]); <$go>; POSIX::setsid() or die; <$go>; exit 0' '{}'",
                gate.shell_path()
            ));
            let mut output = leader.stdout.take().expect("piped stdout");
            let pid = i32::try_from(leader.id()).expect("a pid");
            let member: libc::pid_t = line(&mut output)
                .and_then(|line| line.trim().parse().ok())
                .expect("the member's pid");
            crate::exited_unreaped(pid, true).expect("seeing the leader exit");
            let gate = std::sync::Arc::new(gate);
            let (done, finished) = std::sync::mpsc::channel();
            let (escaped, left) = std::sync::mpsc::channel();
            let released = gate.clone();
            std::thread::spawn(move || {
                mac::AFTER_WATCH.with(|hook| {
                    *hook.borrow_mut() = Some(Box::new(move || {
                        released.release();
                        // Until it has left the group, within the bound.
                        let started = std::time::Instant::now();
                        while started.elapsed() < BOUND {
                            // SAFETY: `getpgid` only reads.
                            if unsafe { libc::getpgid(member) } != pid {
                                let _ = escaped.send(());
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }));
                });
                let _ =
                    done.send(kill_group_until_empty(pid, Vec::new()).map_err(|e| e.to_string()));
            });
            let answered = finished.recv_timeout(BOUND);
            // The member that left ends on its gate's second line, which it
            // reads in a session of its own. An end that waited for it then
            // returns, and only then is the leader reaped: no kill of the
            // group can follow the reap.
            gate.release();
            if answered.is_err() {
                let _ = finished.recv();
            }
            leader.wait().expect("reaping the leader");
            assert!(
                left.try_recv().is_ok(),
                "round {round}: the member never left the group"
            );
            let killed = answered.unwrap_or_else(|_| {
                panic!("round {round}: the end waited for a member that left the group")
            });
            assert!(killed.is_ok(), "round {round}: {killed:?}");
        }
    }

    /// A member ending on its own as the kills start, seen exiting, is no
    /// error: the kills end with no false "may run on". Its exit is made
    /// slow, so it is looked at while it exits.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_member_ending_on_its_own_as_the_kills_start_is_no_error() {
        let mut seen_exiting = 0;
        for round in 0..10 {
            let gate = Gate::new();
            // 512 MiB of its own to give back: an exit that takes a moment.
            let mut leader = leaving(&format!(
                "perl -e '$| = 1; $x = q(a) x (1 << 29); print qq($$\\n); open(my $go, q(+<), $ARGV[0]); <$go>; exit 0' '{}'",
                gate.shell_path()
            ));
            let mut output = leader.stdout.take().expect("piped stdout");
            let pid = i32::try_from(leader.id()).expect("a pid");
            let member: libc::pid_t = line(&mut output)
                .and_then(|line| line.trim().parse().ok())
                .expect("the member's pid");
            crate::exited_unreaped(pid, true).expect("seeing the leader exit");
            let (exiting, was_exiting) = std::sync::mpsc::channel();
            mac::BETWEEN.with(|between| {
                *between.borrow_mut() = Some(Box::new(move |_: &[libc::pid_t]| {
                    gate.release();
                    // Until it is exiting, or past it, within the bound.
                    let started = std::time::Instant::now();
                    while started.elapsed() < BOUND {
                        match mac::short_info(member) {
                            Ok(Some(info)) if info.pbsi_status == libc::SZOMB => break,
                            Ok(Some(info)) if info.pbsi_flags & mac::PROC_FLAG_INEXIT != 0 => {
                                let _ = exiting.send(());
                                break;
                            }
                            Ok(Some(_)) => std::thread::yield_now(),
                            _ => break,
                        }
                    }
                }));
            });
            let killed = kill_group_until_empty(pid, Vec::new());
            leader.wait().expect("reaping the leader");
            assert!(killed.is_ok(), "round {round}: {killed:?}");
            assert!(all_ended(output), "round {round}: the member ran on");
            seen_exiting += usize::from(was_exiting.try_recv().is_ok());
        }
        assert!(
            seen_exiting > 0,
            "no round looked at the member as it exited"
        );
    }

    /// A member slow to exit is waited for, blocking, not looked at again
    /// and again while it exits: the kills take three listings at most.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_member_slow_to_exit_is_waited_for() {
        for round in 0..5 {
            // 1 GiB of its own to give back: an exit that takes a while.
            let mut leader =
                leaving("perl -e '$| = 1; $x = q(a) x (1 << 30); print qq(ready\\n); sleep 30'");
            let mut output = leader.stdout.take().expect("piped stdout");
            let pid = i32::try_from(leader.id()).expect("a pid");
            assert_eq!(line(&mut output).as_deref(), Some("ready"), "round {round}");
            crate::exited_unreaped(pid, true).expect("seeing the leader exit");
            mac::LISTINGS.with(|listings| listings.set(0));
            let started = std::time::Instant::now();
            let killed = kill_group_until_empty(pid, Vec::new());
            let took = started.elapsed();
            let listings = mac::LISTINGS.with(std::cell::Cell::get);
            leader.wait().expect("reaping the leader");
            assert!(killed.is_ok(), "round {round}: {killed:?}");
            assert!(
                listings <= 3,
                "round {round}: {listings} listings in {took:?}"
            );
            assert!(all_ended(output), "round {round}: the member ran on");
        }
    }

    /// A member this process may signal, though not look at in full, a
    /// setuid program's, is killed, not taken for one it may not signal.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_setuid_member_is_killed() {
        let mut leader = leaving("top -l 0 -s 30");
        let output = leader.stdout.take().expect("piped stdout");
        let pid = i32::try_from(leader.id()).expect("a pid");
        crate::exited_unreaped(pid, true).expect("seeing the leader exit");
        let killed = kill_group_until_empty(pid, Vec::new());
        leader.wait().expect("reaping the leader");
        assert!(killed.is_ok(), "{killed:?}");
        assert!(all_ended(output), "top ran on");
    }

    #[cfg(target_os = "macos")]
    const SANDBOXED: &str = "RIVER_PILOT_PROCESS_TEST_SANDBOXED";

    /// Where this process may not signal, or look at, the group's members,
    /// the kills end at once with an error, never with a live member taken
    /// for ended: run again under sandboxes that deny signals, signals and
    /// process info, and signals with a member that forks and exits between
    /// the listing and the looks.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_kill_this_process_may_not_make_ends_with_an_error() {
        if let Some(case) = std::env::var_os(SANDBOXED) {
            let gate = Gate::new();
            let forks = case == "forks";
            let mut leader = if forks {
                running(&format!(
                    "(read _ <> '{}'; sleep 30 & exit 0) & echo $!; exit 0",
                    gate.shell_path()
                ))
            } else {
                leaving("sleep 30")
            };
            let pid = i32::try_from(leader.id()).expect("a pid");
            if forks {
                let mut output = leader.stdout.take().expect("piped stdout");
                let member: libc::pid_t = line(&mut output)
                    .and_then(|line| line.trim().parse().ok())
                    .expect("the member's pid");
                mac::BETWEEN.with(|between| {
                    *between.borrow_mut() = Some(Box::new(move |_: &[libc::pid_t]| {
                        release_and_wait(&gate, member);
                    }));
                });
            }
            crate::exited_unreaped(pid, true).expect("seeing the leader exit");
            let killed = kill_group_until_empty(pid, Vec::new());
            leader.wait().expect("reaping the leader");
            assert!(killed.is_err(), "{killed:?}");
            return;
        }
        for (case, profile) in [
            ("signals", "(version 1) (allow default) (deny signal)"),
            (
                "signals and pidinfo",
                "(version 1) (allow default) (deny signal) (deny process-info-pidinfo)",
            ),
            (
                "signals and process info",
                "(version 1) (allow default) (deny signal) (deny process-info*)",
            ),
            ("forks", "(version 1) (allow default) (deny signal)"),
        ] {
            for round in 0..if case == "forks" { 10 } else { 1 } {
                let mut sandboxed = Command::new("/usr/bin/sandbox-exec");
                sandboxed
                    .args(["-p", profile])
                    .arg(std::env::current_exe().expect("this test binary"))
                    .args([
                        "--exact",
                        "members::tests::a_kill_this_process_may_not_make_ends_with_an_error",
                        "--nocapture",
                    ])
                    .env(SANDBOXED, case)
                    .stdin(Stdio::null());
                // The sandboxed run leaves members it may not kill, which
                // outlive this test: it must hold nothing of another test's.
                // On macOS std makes a pipe, then marks its ends
                // close-on-exec, so a spawn between the two hands a
                // concurrent test's output to the child, and the members'
                // `sleep 30` would hold it past that test's bound.
                // SAFETY: runs in the forked child before exec, and calls
                // only `getdtablesize` and `fcntl`, which are
                // async-signal-safe.
                unsafe {
                    sandboxed.pre_exec(|| {
                        for fd in 3..libc::getdtablesize() {
                            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                        }
                        Ok(())
                    });
                }
                let mut child = sandboxed.spawn().expect("running the test sandboxed");
                let status = exited_within_bound(&mut child);
                assert!(
                    status.is_some(),
                    "{case}, round {round}: the cleanup hung past the test's bound"
                );
                assert!(
                    status.is_some_and(|status| status.success()),
                    "{case}, round {round}: {status:?}"
                );
            }
        }
    }

    /// `child`'s exit status, if it exits within the test's bound; if not,
    /// it is killed, still unreaped, and reaped, and `None`.
    #[cfg(target_os = "macos")]
    fn exited_within_bound(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
        let pid = libc::pid_t::try_from(child.id()).expect("a pid");
        let (exited, exit) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = exited.send(crate::exited_unreaped(pid, true).is_ok());
        });
        if exit.recv_timeout(BOUND).is_ok() {
            return child.wait().ok();
        }
        // Unreaped, so the pid is still the child's.
        let _ = child.kill();
        let _ = child.wait();
        None
    }
}
