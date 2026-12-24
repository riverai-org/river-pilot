//! Child processes that each lead a process group of their own (Unix process
//! groups, Windows Job Objects), owned until they are reaped.
//!
//! Nothing such a child starts can signal its caller's process group, and
//! everything the child starts goes with it when its caller gives up on it.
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

use std::{cell::RefCell, marker::PhantomData, panic::Location, sync::Mutex};

pub mod program;
pub mod tool_scope_sweep;

#[cfg(unix)]
mod members;
#[cfg(all(unix, test, feature = "tokio"))]
mod process_tests;
#[cfg(all(unix, feature = "tokio"))]
mod tokio_child;
#[cfg(unix)]
mod unix;

#[cfg(windows)]
mod windows;

/// Portable POSIX signal numbers accepted by [`signal_live_groups`] and
/// [`GroupSignal::send`]. On Unix these are the platform `libc` constants; on
/// Windows they map to Job Object / process termination.
#[cfg(unix)]
pub const SIGHUP: i32 = libc::SIGHUP;
#[cfg(unix)]
pub const SIGINT: i32 = libc::SIGINT;
#[cfg(unix)]
pub const SIGKILL: i32 = libc::SIGKILL;
#[cfg(unix)]
pub const SIGTERM: i32 = libc::SIGTERM;

#[cfg(windows)]
pub const SIGHUP: i32 = 1;
#[cfg(windows)]
pub const SIGINT: i32 = 2;
#[cfg(windows)]
pub const SIGKILL: i32 = 9;
#[cfg(windows)]
pub const SIGTERM: i32 = 15;

/// What a program's process group is left with when the program exits by
/// itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leftovers {
    /// What it started keeps running, as a terminal leaves it, even while
    /// that holds the program's output open: a credential cache's daemon a
    /// git started, say. Its group is never signalled once it is reaped.
    Keep,
    /// The whole group ends with it: a reading that starts nothing meant to
    /// outlive it. Its exit is seen first without reaping it, then its
    /// group is killed while its zombie holds the id, then it is reaped;
    /// its output may still be read after.
    Kill,
    /// What it started may serve others after it, as an ssh's proxy
    /// (`ProxyCommand`, `ProxyJump`) does the shared master (`ControlPersist`)
    /// that ssh detached, which carries its connection over the proxy: its
    /// group is never signalled, by an end, a stop or an interrupt passed
    /// on; its leader alone is, by its pid. Given up on, the leader is asked
    /// to stop (SIGTERM), which an ssh, once connected, passes on to a proxy
    /// of its own (while it connects or signs in, it ends at once and the
    /// proxy runs on until its connection ends), and reaped when it exits,
    /// however long that takes. Nothing kills it but `kill_shared_leaders`
    /// and a second interrupt (`forward_interrupts`), each its leader alone.
    Shared,
}

thread_local! {
    /// Where this thread took each lock it holds that no program may be
    /// started under.
    static FORBIDDEN: RefCell<Vec<&'static Location<'static>>> = const { RefCell::new(Vec::new()) };
}

/// Held while this thread holds a lock no program may be started under, the
/// daemon's store lock (`forbid_spawns`).
#[must_use]
pub struct SpawnsForbidden {
    site: &'static Location<'static>,
    /// The mark is this thread's: the guard stays on it.
    _thread: PhantomData<*const ()>,
}

/// Marks this thread, until the guard is dropped, as holding the lock taken
/// at `site`, under which no program may start: one can take any time to
/// finish, a hung git (an fsmonitor hook, say) forever, and every other user
/// of the lock, the daemon's stop included, would wait for it. Starting a
/// program here meanwhile is a bug: a panic in a debug build, and in a
/// release one a warning, once for each place it happens.
pub fn forbid_spawns(site: &'static Location<'static>) -> SpawnsForbidden {
    FORBIDDEN.with(|forbidden| forbidden.borrow_mut().push(site));
    SpawnsForbidden {
        site,
        _thread: PhantomData,
    }
}

impl Drop for SpawnsForbidden {
    fn drop(&mut self) {
        let _ = FORBIDDEN.try_with(|forbidden| {
            let mut forbidden = forbidden.borrow_mut();
            if let Some(at) = forbidden.iter().rposition(|site| *site == self.site) {
                forbidden.remove(at);
            }
        });
    }
}

/// Checks that this thread holds no lock a program may not start under
/// (`forbid_spawns`), for a program its caller starts: every `Grouped` does,
/// and a caller about to start a program another way calls it first.
#[track_caller]
pub fn may_spawn() {
    let held = FORBIDDEN
        .try_with(|forbidden| forbidden.borrow().last().copied())
        .ok()
        .flatten();
    if let Some(lock) = held {
        spawned_under(lock, Location::caller(), cfg!(debug_assertions));
    }
}

/// A program started at `spawn` while this thread holds the lock taken at
/// `lock`: a panic when `panic`, else a warning, once for each pair of
/// places. Whether it warned.
fn spawned_under(
    lock: &'static Location<'static>,
    spawn: &'static Location<'static>,
    panic: bool,
) -> bool {
    if panic {
        panic!(
            "a program started at {spawn} while this thread holds the lock taken at {lock}, which no program may start under"
        );
    }
    type Sites = (&'static Location<'static>, &'static Location<'static>);
    static WARNED: Mutex<Vec<Sites>> = Mutex::new(Vec::new());
    let mut warned = WARNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if warned.contains(&(lock, spawn)) {
        return false;
    }
    warned.push((lock, spawn));
    tracing::warn!(
        %spawn,
        %lock,
        "a program started while this thread holds a lock no program may start under; anything else waiting for that lock waits for the program"
    );
    true
}

#[cfg(all(unix, feature = "tokio"))]
pub use tokio_child::GroupChild;
#[cfg(all(unix, any(test, feature = "tokio", target_os = "macos")))]
#[allow(unused_imports)]
use unix::*;
#[cfg(unix)]
pub use unix::{
    Forwarding, GroupSignal, Grouped, Owned, exit_unless_interrupted, forward_interrupts,
    kill_shared_leaders, output_blocking, own_group, signal_live_groups,
};
#[cfg(all(unix, feature = "test-hooks"))]
pub use unix::{LiveHold, hold_live_groups};
#[cfg(all(unix, any(test, feature = "test-hooks")))]
pub use unix::{Terminal, default_interrupts, in_terminal};

#[cfg(all(windows, feature = "tokio"))]
pub use windows::GroupChild;
#[cfg(all(windows, any(test, feature = "test-hooks")))]
pub use windows::default_interrupts;
#[cfg(windows)]
pub use windows::{
    Forwarding, GroupSignal, Grouped, Owned, exit_unless_interrupted, forward_interrupts,
    kill_shared_leaders, output_blocking, own_group, signal_live_groups,
};
#[cfg(all(windows, feature = "test-hooks"))]
pub use windows::{LiveHold, Paused, hold_live_groups, hold_starts};
