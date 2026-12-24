//! The programs a daemon that is gone had created but never let run.
//!
//! On Windows a child is created paused and runs only once it is in its Job
//! Object (`river_pilot_process`). A daemon killed in between leaves it paused
//! for good, holding the output it inherited open, so whoever reads that output
//! to its end waits forever. The daemon's supervisor outlives it and ends
//! them (`end_unstarted_children`).

use std::{
    ffi::c_void,
    io,
    mem::offset_of,
    os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    process::Child,
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{FILETIME, HANDLE},
    System::{
        Diagnostics::Debug::ReadProcessMemory,
        Diagnostics::ProcessSnapshotting::{
            PSS_CAPTURE_THREADS, PSS_PROCESS_INFORMATION, PSS_QUERY_PROCESS_INFORMATION,
            PSS_QUERY_THREAD_INFORMATION, PSS_THREAD_ENTRY, PSS_THREAD_INFORMATION,
            PSS_WALK_THREADS, PssCaptureSnapshot, PssFreeSnapshot, PssQuerySnapshot,
            PssWalkMarkerCreate, PssWalkMarkerFree, PssWalkSnapshot,
        },
        Threading::{
            GetCurrentProcess, OpenProcess, PEB, PROCESS_QUERY_INFORMATION, PROCESS_TERMINATE,
            PROCESS_VM_READ, TerminateProcess,
        },
    },
};

/// A process as Windows describes it.
#[derive(Clone, Copy, Debug)]
struct Seen {
    parent: u32,
    created: u64,
    /// The processor time it has used, which Windows counts in steps of some
    /// 15 ms: 0 for one that has just started, too.
    ran: u64,
    threads: u32,
    /// How many times its first thread is suspended: 0 once it was let run,
    /// unless something paused it again.
    suspended: u16,
    /// Whether Windows began to load it, which comes before any code of its own.
    loading: bool,
}

impl Seen {
    /// Whether the process `parent`, itself created at `parent_created`,
    /// created this one and never let it run.
    fn never_started_by(&self, parent: u32, parent_created: u64) -> bool {
        self.parent == parent
            && self.created >= parent_created
            && self.threads == 1
            && self.suspended > 0
            && self.ran == 0
            && !self.loading
    }

    /// Reads what Windows says of `process`, which goes on undisturbed.
    /// `None` when it does not say all of it.
    fn look(process: HANDLE) -> Option<Self> {
        let time =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        let mut all = PSS_PROCESS_INFORMATION::default();
        let mut threads = PSS_THREAD_INFORMATION::default();
        let mut first = PSS_THREAD_ENTRY::default();
        let (mut snapshot, mut marker) = (null_mut(), null_mut());
        let mut loader: *mut c_void = null_mut();
        // SAFETY: each buffer is as large as Windows is told, and what is
        // captured and created here is freed here.
        let told = unsafe {
            if PssCaptureSnapshot(process, PSS_CAPTURE_THREADS, 0, &raw mut snapshot) != 0 {
                return None;
            }
            let told = [
                PssQuerySnapshot(
                    snapshot,
                    PSS_QUERY_PROCESS_INFORMATION,
                    (&raw mut all).cast(),
                    size_of_val(&all) as u32,
                ),
                PssQuerySnapshot(
                    snapshot,
                    PSS_QUERY_THREAD_INFORMATION,
                    (&raw mut threads).cast(),
                    size_of_val(&threads) as u32,
                ),
                PssWalkMarkerCreate(null(), &raw mut marker),
            ] == [0; 3]
                && PssWalkSnapshot(
                    snapshot,
                    PSS_WALK_THREADS,
                    marker,
                    (&raw mut first).cast(),
                    size_of_val(&first) as u32,
                ) == 0;
            if !marker.is_null() {
                PssWalkMarkerFree(marker);
            }
            PssFreeSnapshot(GetCurrentProcess(), snapshot);
            // Null until its first thread starts loading the program.
            let at = all.PebBaseAddress.wrapping_byte_add(offset_of!(PEB, Ldr));
            let size = size_of_val(&loader);
            told && ReadProcessMemory(process, at, (&raw mut loader).cast(), size, null_mut()) != 0
        };
        told.then(|| Self {
            parent: all.ParentProcessId,
            created: time(all.CreateTime),
            ran: time(all.KernelTime) + time(all.UserTime),
            threads: threads.ThreadsCaptured,
            suspended: first.SuspendCount,
            loading: !loader.is_null(),
        })
    }
}

/// Ends the children that `gone`, a process that has exited, had created but
/// never let run, and says how many. No other process can have `gone`'s id
/// while it is held. A child that was let run is left alone, as is one Windows
/// does not say enough about.
pub(crate) fn end_unstarted_children(gone: &Child) -> io::Result<usize> {
    let created = crate::owner::process_creation_time(gone.as_raw_handle())
        .ok_or_else(io::Error::last_os_error)?;
    let parents = crate::owner::windows_parents().ok_or_else(io::Error::last_os_error)?;
    let children = parents.iter().filter(|(_, parent)| **parent == gone.id());
    Ok(children
        .filter(|(pid, _)| end_unstarted(**pid, gone.id(), created))
        .count())
}

/// Ends the process `pid` if `parent`, itself created at `parent_created`,
/// created it and never let it run, and says whether it did.
fn end_unstarted(pid: u32, parent: u32, parent_created: u64) -> bool {
    let rights = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_TERMINATE;
    // SAFETY: a handle, owned here when there is one, on whichever process
    // has the id by now: the one looked at is the one ended.
    unsafe {
        let process = OpenProcess(rights, 0, pid);
        if process.is_null() {
            return false;
        }
        let process = OwnedHandle::from_raw_handle(process);
        Seen::look(process.as_raw_handle())
            .is_some_and(|seen| seen.never_started_by(parent, parent_created))
            && TerminateProcess(process.as_raw_handle(), 1) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_paused_child_that_never_ran_counts() {
        let paused = Seen {
            parent: 7,
            created: 100,
            ran: 0,
            threads: 1,
            suspended: 1,
            loading: false,
        };
        assert!(paused.never_started_by(7, 100));
        for (why, other) in [
            (
                "another parent",
                Seen {
                    parent: 8,
                    ..paused
                },
            ),
            (
                "older than the parent",
                Seen {
                    created: 99,
                    ..paused
                },
            ),
            ("it used time", Seen { ran: 1, ..paused }),
            (
                "it was let run",
                Seen {
                    suspended: 0,
                    ..paused
                },
            ),
            (
                "two threads",
                Seen {
                    threads: 2,
                    ..paused
                },
            ),
            (
                "it began to load",
                Seen {
                    loading: true,
                    ..paused
                },
            ),
        ] {
            assert!(!other.never_started_by(7, 100), "{why}");
        }
    }

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtSuspendProcess(process: HANDLE) -> i32;
        fn NtResumeProcess(process: HANDLE) -> i32;
    }

    /// `ping`, paused before it ran.
    fn paused() -> Child {
        use std::os::windows::process::CommandExt as _;

        std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED)
            .spawn()
            .unwrap()
    }

    /// Whether `end_unstarted` ends `child`, which is gone after this either way.
    fn is_ended(mut child: Child) -> bool {
        // SAFETY: always this process.
        let created = crate::owner::process_creation_time(unsafe { GetCurrentProcess() });
        let ended = end_unstarted(child.id(), std::process::id(), created.unwrap());
        child.kill().unwrap();
        child.wait().unwrap();
        ended
    }

    /// A program let run for a moment and paused again, before it has a second
    /// thread or has used time Windows counts, is left alone.
    #[test]
    fn a_program_paused_again_is_left_alone() {
        assert!(is_ended(paused()), "one that never ran");
        let mut caught = false;
        for _ in 0..200 {
            let child = paused();
            let seen = loop {
                // SAFETY: `child` holds the handle open.
                unsafe {
                    NtResumeProcess(child.as_raw_handle());
                    std::thread::yield_now();
                    NtSuspendProcess(child.as_raw_handle());
                }
                let seen = Seen::look(child.as_raw_handle()).unwrap();
                if seen.loading {
                    break seen;
                }
            };
            assert!(!is_ended(child), "{seen:?}");
            if (seen.threads, seen.suspended, seen.ran) == (1, 1, 0) {
                caught = true;
                break;
            }
        }
        assert!(caught, "none looked like one that never ran");
    }
}
