//! `GroupChild`: a child in a process group of its own, for a caller that
//! awaits.

use std::{
    io,
    mem::ManuallyDrop,
    process::{Command, ExitStatus, Output},
};

use tokio::io::{AsyncRead, AsyncReadExt};

#[cfg(test)]
use crate::reaping;
use crate::{
    GroupSignal, Leftovers, Turn, begin_end, exited_unreaped, finish_end, interrupted,
    kill_until_empty, live, mark_and_kill, may_spawn, refuse_after_interrupt, wait_for_the_end,
};

/// A child that leads a process group of its own, which it owns while the
/// child is unreaped. Dropped then, as when its caller gives up on it, on a
/// timeout, or as the daemon stops under it, it kills the whole group, then
/// the child (`kill_on_drop`): what the command started goes with it, a Git
/// hook's children say; once an interrupt was passed on
/// (`forward_interrupts`), it leaves the group to it. For
/// `Leftovers::Shared`, it asks the child alone to stop instead, and reaps it
/// when it exits, on a thread of its own. A reaped child lets go of its group
/// (`Leftovers`).
pub struct GroupChild {
    /// Dropped only when the group is let go: once interrupted it is left,
    /// unreaped, to the forwarder's thread (`end_groups`).
    child: ManuallyDrop<tokio::process::Child>,
    /// The group, while its leader is unreaped.
    pub(crate) group: Option<i32>,
    /// Its group's registration (`SERIALS`).
    serial: u64,
    leftovers: Leftovers,
    /// The watch on its leader's exit, once a `wait` started it: kept
    /// across waits, so one cancelled (a `select!` another branch won)
    /// leaves no watch behind, and the next takes up the same one.
    exit: Option<ExitWatch>,
    /// The watches started on its exit (`exit`), for a test.
    #[cfg(test)]
    pub(crate) watches: usize,
}

impl GroupChild {
    #[track_caller]
    pub(crate) fn spawn(command: Command, leftovers: Leftovers) -> io::Result<Self> {
        may_spawn();
        refuse_after_interrupt();
        // Its `Grouped` set it up to lead a group of its own, and a session
        // of its own when this process has a terminal (`own_group`).
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        // Registered before anything that reads the registry can run.
        let mut live = live();
        if interrupted() {
            drop(live);
            wait_for_the_end();
        }
        let child = match command.spawn() {
            Ok(child) => child,
            // A start that failed as the interrupt came hands nothing back
            // either.
            Err(_) if interrupted() => {
                drop(live);
                wait_for_the_end();
            }
            Err(error) => return Err(error),
        };
        let group = child.id().and_then(|id| i32::try_from(id).ok());
        let serial = group.map_or(0, |group| live.push(group, leftovers));
        Ok(Self {
            child: ManuallyDrop::new(child),
            group,
            serial,
            leftovers,
            exit: None,
            #[cfg(test)]
            watches: 0,
        })
    }

    /// Starts `command`, which its caller already set up to lead a process
    /// group of its own (`process_group(0)`) or a session of its own (a
    /// `setsid` hook), as the agents' tool commands are, and owns its group
    /// as `Grouped::spawn` would: so its end and its reap go through this
    /// crate, in its order, kill before reap. A `command` that leads no
    /// group of its own would put this process's group in reach of its
    /// kills: it is refused.
    #[track_caller]
    pub fn adopt(command: Command, leftovers: Leftovers) -> io::Result<Self> {
        let child = Self::spawn(command, leftovers)?;
        if let Some(group) = child.group {
            // SAFETY: `getpgid` only reads; `group` is the child's pid,
            // unreaped.
            let led = unsafe { libc::getpgid(group) };
            // Read once it ran its setup: its own group from the fork
            // (`process_group`), or a session of its own from its hook, so
            // either way its pid by now, or it failed to start. One that
            // already exited runs nothing more: macOS answers ESRCH for it,
            // a zombie, and it is taken as it is.
            let exited =
                led == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if led != group && !exited {
                let error = io::Error::other(format!(
                    "a program adopted must lead a process group of its own; {group} is in {led}"
                ));
                drop(child);
                return Err(error);
            }
        }
        Ok(child)
    }

    /// A handle that signals its group while its leader is unreaped
    /// (`GroupSignal`), from any task: a kill another task asks for, say.
    pub fn signaller(&self) -> GroupSignal {
        GroupSignal(self.group.map(|group| (group, self.serial)))
    }

    /// Ends it at once, however far it got: its group killed, the leader
    /// with it, until no process is left in it, then the leader reaped;
    /// `None` when it was reaped already. The kills wait for the exits they
    /// cause, so they run on a blocking thread, holding only the group's
    /// turn. Dropped meanwhile, it leaves the end to that thread. For
    /// `Leftovers::Shared`, whose group is never signalled, its leader alone
    /// is asked to stop (SIGTERM) and reaped when it exits, however long
    /// that takes.
    pub async fn end(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(group) = self.group else {
            return Ok(None);
        };
        if interrupted() {
            wait_for_the_end();
        }
        if self.leftovers == Leftovers::Shared {
            crate::signal_group(&live(), group, libc::SIGTERM);
            return self.wait().await.map(Some);
        }
        let Some(state) = mark_and_kill(group) else {
            // No longer live: let go of.
            self.group = None;
            return Ok(None);
        };
        let turn = tokio::task::spawn_blocking(move || {
            let turn = Turn::take(state);
            kill_until_empty(group, &turn);
            turn
        })
        .await
        .map_err(io::Error::other)?;
        // Its leader exited (`end_group`), so this reaps it at once.
        let status = finish_end(group, Some(turn), || self.child.try_wait())?;
        self.group = None;
        Ok(status)
    }

    /// Its leader's pid, the group's id, while it is unreaped.
    pub fn id(&self) -> Option<u32> {
        self.group.and_then(|group| u32::try_from(group).ok())
    }

    /// Its stdin, once, if it was piped. The child itself is not handed out:
    /// what holds it could reap it behind the registry, and only this crate
    /// reaps a leader.
    pub fn take_stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.child.stdin.take()
    }

    /// Its stdout, once, if it was piped.
    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// Its stderr, once, if it was piped.
    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.child.stderr.take()
    }

    /// Closes its stdin, waits for it to exit, and reaps it, which lets go
    /// of its group. Its exit is seen first without reaping it, and for
    /// `Leftovers::Kill` its group killed until it is empty while its zombie
    /// holds the id, on a blocking thread, since those kills wait for the
    /// exits they cause.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.child.stdin.take());
        let Some(group) = self.group else {
            return self.child.wait().await;
        };
        // The wait blocks, so it runs on a thread of its own, started once
        // and kept across waits (`exit`); dropped meanwhile, this kills the
        // group, which ends that wait.
        let watch = match &mut self.exit {
            Some(watch) => watch,
            None => {
                #[cfg(test)]
                {
                    self.watches += 1;
                }
                self.exit.insert(ExitWatch::start(group))
            }
        };
        let seen = watch.seen().await;
        self.exit = None;
        // As `Owned::reap`: its failure is not handed back, nor the end of a
        // wait the forwarder's thread cut short by reaping its leader
        // (`end_groups`); `drop` leaves the child undropped.
        if interrupted() {
            wait_for_the_end();
        }
        seen??;
        #[cfg(test)]
        reaping(group);
        let kill = self.leftovers == Leftovers::Kill;
        let turn = if kill {
            // Dropped meanwhile, this leaves the turn to the kills, which the
            // drop's end waits for (`Turn`).
            tokio::task::spawn_blocking(move || {
                let turn = begin_end(group, true);
                if let Some(turn) = &turn {
                    kill_until_empty(group, turn);
                }
                turn
            })
            .await
            .map_err(io::Error::other)?
        } else {
            begin_end(group, false)
        };
        // It exited, so this reaps it at once. The group leaves the registry
        // whether or not the reap succeeds, so it is let go of here either way.
        let reaped = finish_end(group, turn, || self.child.try_wait());
        self.group = None;
        reaped?.ok_or_else(|| io::Error::other("a child that exited could not be reaped"))
    }

    /// Waits for it (`wait`) while reading the stdout and stderr it still
    /// has to their end, as `Command::output` does: for
    /// `Leftovers::Keep`, what it left holding them open is waited for.
    pub async fn output(mut self) -> io::Result<Output> {
        async fn read(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                pipe.read_to_end(&mut bytes).await?;
            }
            Ok(bytes)
        }
        let stdout = self.child.stdout.take();
        let stderr = self.child.stderr.take();
        let (status, stdout, stderr) = tokio::join!(self.wait(), read(stdout), read(stderr));
        Ok(Output {
            status: status?,
            stdout: stdout?,
            stderr: stderr?,
        })
    }
}

/// A watch on a group's leader's exit, seen without reaping it, on a thread
/// of its own: a command can run for hours, and the runtime's blocking pool
/// is shared and capped. With no thread to spare, on that pool. Awaited by
/// reference, so a wait given up on leaves it to the next.
enum ExitWatch {
    Thread(tokio::sync::oneshot::Receiver<io::Result<bool>>),
    Pool(tokio::task::JoinHandle<io::Result<bool>>),
}

impl ExitWatch {
    fn start(group: i32) -> Self {
        let (send, exited) = tokio::sync::oneshot::channel();
        let watch = std::sync::Arc::new(std::sync::Mutex::new(Some(send)));
        let watching = watch.clone();
        let started = crate::thread("river-pilot-process-exit", move || {
            let send = watching
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(send) = send {
                let _ = send.send(exited_unreaped(group, true));
            }
        });
        if started.is_ok() {
            return Self::Thread(exited);
        }
        drop(watch);
        Self::Pool(tokio::task::spawn_blocking(move || {
            exited_unreaped(group, true)
        }))
    }

    async fn seen(&mut self) -> io::Result<io::Result<bool>> {
        match self {
            Self::Thread(exited) => exited.await.map_err(io::Error::other),
            Self::Pool(exited) => exited.await.map_err(io::Error::other),
        }
    }
}

impl Drop for GroupChild {
    fn drop(&mut self) {
        let Some(group) = self.group else {
            // SAFETY: dropped once, here, and never used after.
            unsafe { ManuallyDrop::drop(&mut self.child) };
            return;
        };
        // Interrupted, the group gets the interrupt: the child is left
        // undropped, so neither its `kill_on_drop` nor tokio's reaper touches
        // it, and it stays live and unreaped, its id its own, until the
        // forwarder's thread ends it as a reap would (`end_groups`), or a
        // second interrupt kills it; the code that dropped it goes no further.
        // Checked here without the registry's lock, which the forwarder's
        // thread holds from the interrupt on, and again under it
        // (`begin_end`).
        if interrupted() {
            wait_for_the_end();
        }
        // SAFETY: taken once, here; `self.child` is never used after.
        let mut child = unsafe { ManuallyDrop::take(&mut self.child) };
        if self.leftovers == Leftovers::Shared {
            // Its leader alone asked to stop, and reaped when it exits
            // through tokio, so its reaper never looks for it.
            crate::end_shared(group, move || {
                let _ = child.try_wait();
                drop(child);
            });
            return;
        }
        // The group is marked as being ended and killed, the child with it,
        // before this returns, so nothing of it runs on even should this
        // process exit before the rest is done. The rest, the kills until
        // the group is empty and the child's reap, through tokio so its
        // reaper never looks for it, goes on a thread of its own: the kills
        // wait for the exits they cause.
        let state = mark_and_kill(group);
        let end = move || {
            let turn = state.map(Turn::take);
            if let Some(turn) = &turn {
                kill_until_empty(group, turn);
            }
            finish_end(group, turn, || {
                let _ = child.try_wait();
            });
            drop(child);
        };
        let end = std::sync::Arc::new(std::sync::Mutex::new(Some(end)));
        let run = {
            let end = end.clone();
            move || {
                if let Some(end) = end
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    end();
                }
            }
        };
        if crate::thread("river-pilot-process-end", run).is_err() {
            // No thread to spare: here, then.
            if let Some(end) = end
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                end();
            }
        }
    }
}
