//! Windows implementation of `river-pilot-process` backed by Win32 Job Objects.
//!
//! Every child with `Leftovers::Kill` or `Leftovers::Keep` is spawned suspended
//! (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_SUSPENDED`), assigned
//! to a dedicated Win32 Job Object before its first instruction runs, and then
//! resumed via `Toolhelp32Snapshot` + `ResumeThread`. Terminating the Job Object
//! (`TerminateJobObject`) atomically terminates the entire process tree.
//!
//! `Leftovers::Keep` omits `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so closing the
//! job handle on normal `reap` leaves surviving descendants running, while
//! early drop, timeout, or explicit signalling calls `TerminateJobObject` first.
//! `Leftovers::Shared` tracks only the leader's duplicated process handle so
//! termination affects the leader alone and leaves detached helpers untouched.

use std::{
    ffi::OsStr,
    io::{self, Read},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BAD_LENGTH, ERROR_MORE_DATA,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Console::SetConsoleCtrlHandler,
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess,
            INFINITE, OpenProcess, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
            TerminateProcess, WaitForSingleObject,
        },
    },
};

use crate::{Leftovers, may_spawn, program};

/// Creation flags for isolated child processes on Windows.
const GROUP_FLAGS: u32 = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
/// Win32 `SYNCHRONIZE` access right for waiting on a process handle to exit.
const PROCESS_SYNCHRONIZE: u32 = 0x0010_0000;
/// Bounded wait for terminated Job Object descendants to finish exiting and
/// releasing open file handles.
const JOB_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Owned Win32 Job Object handle.
struct JobHandle(HANDLE);

// SAFETY: Win32 kernel handles are thread-safe to pass and close across threads.
unsafe impl Send for JobHandle {}
unsafe impl Sync for JobHandle {}

impl JobHandle {
    fn new(kill_on_close: bool) -> io::Result<Self> {
        // SAFETY: creating an anonymous job object with default security attributes.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);
        if kill_on_close {
            // SAFETY: zero-initializing POD Win32 struct and setting its LimitFlags.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(job)
    }

    fn assign(&self, process: HANDLE) -> io::Result<()> {
        // SAFETY: `self.0` is a valid job handle and `process` is an open child process handle.
        let ok = unsafe { AssignProcessToJobObject(self.0, process) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn terminate(&self) {
        // SAFETY: `self.0` is a valid job handle owned by `self`.
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
        }
    }

    /// Parses the raw `JOBOBJECT_BASIC_PROCESS_ID_LIST` buffer returned by
    /// `QueryInformationJobObject`. The fixed header is the two `u32` counters
    /// preceding `ProcessIdList` (8 bytes on x86_64); an empty Job Object returns
    /// only those 8 bytes (no trailing `ProcessIdList` entries).
    fn parse_job_process_id_list(buf: &[usize], returned: usize) -> io::Result<Vec<u32>> {
        let header_size = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
        let buf_bytes = buf.len().saturating_mul(std::mem::size_of::<usize>());
        if returned < header_size || returned > buf_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "QueryInformationJobObject returned invalid process list size ({returned}, header {header_size}, buf {buf_bytes})"
                ),
            ));
        }
        // SAFETY: `buf` is pointer-aligned (`&[usize]`) and `returned >= header_size >= 8`,
        // so reading the two leading `u32` header counters is aligned and in-bounds without
        // forming a reference to the trailing `[usize; 1]` placeholder on empty responses.
        let header_u32 = buf.as_ptr().cast::<u32>();
        let count = unsafe { *header_u32.add(1) } as usize;
        let needed_bytes = count
            .checked_mul(std::mem::size_of::<usize>())
            .and_then(|entries| header_size.checked_add(entries))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "QueryInformationJobObject entry count overflow",
                )
            })?;
        if needed_bytes > returned {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "QueryInformationJobObject returned truncated entries ({returned} < {needed_bytes} for {count} pids)"
                ),
            ));
        }
        let pids_ptr = unsafe { buf.as_ptr().cast::<u8>().add(header_size).cast::<usize>() };
        let mut pids = Vec::with_capacity(count);
        for i in 0..count {
            // SAFETY: `header_size + (i + 1) * size_of::<usize>() <= needed_bytes <= returned <= buf_bytes`.
            let pid = unsafe { std::ptr::read_unaligned(pids_ptr.add(i)) };
            if let Ok(pid_u32) = u32::try_from(pid)
                && pid_u32 != 0
            {
                pids.push(pid_u32);
            }
        }
        Ok(pids)
    }

    /// Queries the PIDs of all processes currently assigned to this Job Object.
    fn member_pids(&self) -> io::Result<Vec<u32>> {
        let mut capacity: usize = 64;
        loop {
            let header_size = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
            let extra_bytes = capacity.saturating_mul(std::mem::size_of::<usize>());
            let byte_len = header_size.saturating_add(extra_bytes);
            let words = byte_len.div_ceil(std::mem::size_of::<usize>());
            let mut buf = vec![0usize; words];
            let mut returned: u32 = 0;
            // SAFETY: `buf` is pointer-aligned (`Vec<usize>`) and sized for `byte_len` bytes.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicProcessIdList,
                    buf.as_mut_ptr().cast(),
                    u32::try_from(buf.len() * std::mem::size_of::<usize>()).unwrap_or(u32::MAX),
                    &raw mut returned,
                )
            };
            if ok == 0 {
                let code = unsafe { GetLastError() };
                if code == ERROR_MORE_DATA && capacity < 4096 {
                    capacity = capacity.saturating_mul(2);
                    continue;
                }
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            return Self::parse_job_process_id_list(&buf, returned as usize);
        }
    }

    /// Terminates every process in this Job Object and waits (up to `timeout`)
    /// until no member processes remain active so descendants have released
    /// open file handles and I/O before callers continue.
    ///
    /// Fails closed (returns `Err`) if process-list enumeration fails or if
    /// active job members still remain when `timeout` expires.
    fn terminate_and_wait(&self, timeout: Duration) -> io::Result<()> {
        self.terminate();
        let deadline = Instant::now() + timeout;
        loop {
            let pids = self.member_pids()?;
            if pids.is_empty() {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "Windows Job Object still has {} active member process(es) after {timeout:?}",
                        pids.len()
                    ),
                ));
            }
            let mut waited_any = false;
            for pid in pids {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                // SAFETY: opening job member process with `SYNCHRONIZE` to wait for exit.
                let proc_handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
                if !proc_handle.is_null() {
                    waited_any = true;
                    let ms = u32::try_from(rem.as_millis()).unwrap_or(250).min(250);
                    // SAFETY: waiting on valid owned process handle, then closing it.
                    unsafe {
                        let _ = WaitForSingleObject(proc_handle, ms);
                        let _ = CloseHandle(proc_handle);
                    }
                }
            }
            if !waited_any {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned exclusively by `self` and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Duplicated Win32 process handle for waiting on or terminating the leader
/// without consuming `std::process::Child` / `tokio::process::Child`.
struct ProcessHandle(HANDLE);

// SAFETY: Win32 process handles are thread-safe kernel objects.
unsafe impl Send for ProcessHandle {}
unsafe impl Sync for ProcessHandle {}

impl ProcessHandle {
    fn duplicate_from(raw: HANDLE) -> io::Result<Self> {
        let mut duplicated: HANDLE = std::ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` is a pseudo-handle; `raw` is a valid child handle;
        // `duplicated` receives the newly owned handle on success.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                raw,
                GetCurrentProcess(),
                &raw mut duplicated,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 || duplicated.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(duplicated))
    }

    fn terminate(&self) {
        // SAFETY: `self.0` is a valid process handle owned by `self`.
        unsafe {
            let _ = TerminateProcess(self.0, 1);
        }
    }

    fn exited(&self, block: bool) -> io::Result<bool> {
        let timeout = if block { INFINITE } else { 0 };
        // SAFETY: `self.0` is a valid waitable process handle.
        match unsafe { WaitForSingleObject(self.0, timeout) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned exclusively by `self` and closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Resumes every thread belonging to `pid` after a `CREATE_SUSPENDED` spawn.
fn resume_process_threads(pid: u32) -> io::Result<()> {
    // `CreateToolhelp32Snapshot` can transiently fail with `ERROR_BAD_LENGTH`
    // while the system thread list is changing; retry a few times.
    let mut snapshot = INVALID_HANDLE_VALUE;
    let mut last_err = None;
    for _ in 0..16 {
        // SAFETY: taking a system-wide thread snapshot.
        let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            snapshot = handle;
            break;
        }
        let code = unsafe { GetLastError() };
        last_err = Some(io::Error::from_raw_os_error(code as i32));
        if code != ERROR_BAD_LENGTH {
            break;
        }
        std::thread::yield_now();
    }
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return Err(last_err.unwrap_or_else(io::Error::last_os_error));
    }
    struct SnapshotGuard(HANDLE);
    impl Drop for SnapshotGuard {
        fn drop(&mut self) {
            // SAFETY: valid snapshot handle closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _guard = SnapshotGuard(snapshot);

    // SAFETY: zero-initialized Win32 struct with `dwSize` set per Win32 contract.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = 0usize;

    // SAFETY: `snapshot` is valid and `entry.dwSize` is initialized.
    let mut ok = unsafe { Thread32First(snapshot, &raw mut entry) };
    while ok != 0 {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: opening the suspended thread belonging to our freshly spawned child.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                // SAFETY: `thread` is a valid handle with `THREAD_SUSPEND_RESUME`.
                let prev = unsafe { ResumeThread(thread) };
                unsafe {
                    let _ = CloseHandle(thread);
                }
                if prev != u32::MAX {
                    resumed += 1;
                }
            }
        }
        // SAFETY: advancing through the snapshot.
        ok = unsafe { Thread32Next(snapshot, &raw mut entry) };
    }
    if resumed == 0 {
        return Err(io::Error::other(format!(
            "could not resume suspended process {pid}"
        )));
    }
    Ok(())
}

/// Attaches a freshly spawned (suspended) child process to its Job Object (for
/// `Keep`/`Kill`) and resumes its primary thread.
///
/// Fails closed (terminating the suspended child) if Job Object assignment
/// fails for `Leftovers::Kill`, so descendants never escape process-tree
/// shutdown or timeout cleanup.
fn attach_and_resume(
    pid: u32,
    raw_handle: HANDLE,
    leftovers: Leftovers,
) -> io::Result<(Option<Arc<JobHandle>>, Arc<ProcessHandle>)> {
    #[cfg(feature = "test-hooks")]
    reached(Paused::Created, pid);
    let leader = Arc::new(ProcessHandle::duplicate_from(raw_handle)?);
    let job = if leftovers == Leftovers::Shared {
        None
    } else {
        let job = match JobHandle::new(leftovers == Leftovers::Kill) {
            Ok(job) => job,
            Err(error) => {
                leader.terminate();
                return Err(error);
            }
        };
        if let Err(error) = job.assign(raw_handle) {
            if leftovers == Leftovers::Kill {
                leader.terminate();
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "failed to assign child process {pid} to Job Object for Kill-group cleanup: {error}"
                    ),
                ));
            }
            tracing::warn!(
                pid,
                %error,
                "could not assign Keep-group child process to Job Object; falling back to leader-only control"
            );
            None
        } else {
            Some(Arc::new(job))
        }
    };
    #[cfg(feature = "test-hooks")]
    reached(Paused::InJob, pid);
    if let Err(error) = resume_process_threads(pid) {
        if let Some(job) = &job {
            job.terminate();
        }
        leader.terminate();
        return Err(error);
    }
    Ok((job, leader))
}

static LIVE: Mutex<Live> = Mutex::new(Live(Vec::new(), None));
static SERIALS: AtomicU64 = AtomicU64::new(1);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static FIRST: AtomicI32 = AtomicI32::new(0);

struct Live(Vec<Entry>, Option<i32>);

struct Entry {
    pid: u32,
    serial: u64,
    leftovers: Leftovers,
    job: Option<Arc<JobHandle>>,
    leader: Arc<ProcessHandle>,
}

impl Entry {
    fn terminate(&self) {
        if self.leftovers == Leftovers::Shared {
            self.leader.terminate();
            return;
        }
        if let Some(job) = &self.job {
            job.terminate();
        }
        self.leader.terminate();
    }
}

impl Live {
    fn push(
        &mut self,
        pid: u32,
        leftovers: Leftovers,
        job: Option<Arc<JobHandle>>,
        leader: Arc<ProcessHandle>,
    ) -> u64 {
        let serial = SERIALS.fetch_add(1, Ordering::Relaxed);
        let entry = Entry {
            pid,
            serial,
            leftovers,
            job,
            leader,
        };
        if self.1.is_some() {
            entry.terminate();
        }
        self.0.push(entry);
        serial
    }

    fn remove(&mut self, pid: u32, serial: u64) {
        self.0
            .retain(|entry| !(entry.pid == pid && entry.serial == serial));
    }
}

fn live() -> MutexGuard<'static, Live> {
    LIVE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed) || FIRST.load(Ordering::SeqCst) != 0
}

fn wait_for_the_end() -> ! {
    let signal = match FIRST.load(Ordering::SeqCst) {
        0 => crate::SIGINT,
        signal => signal,
    };
    // Ensure every live Job Object / process group has been terminated (and
    // wait for any in-flight `ctrl_handler` holding `LIVE` to finish) before
    // exiting the process.
    signal_live_groups(signal);
    std::process::exit(128 + signal)
}

fn refuse_after_interrupt() {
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

/// Sends `signal` to every live process group (Job Object for `Keep`/`Kill`,
/// leader process only for `Shared`).
pub fn signal_live_groups(signal: i32) {
    let mut live = live();
    live.1 = Some(signal);
    for entry in &live.0 {
        entry.terminate();
    }
}

/// Terminates the leader of every live `Leftovers::Shared` group without
/// terminating detached helpers.
pub fn kill_shared_leaders() {
    let live = live();
    for entry in &live.0 {
        if entry.leftovers == Leftovers::Shared {
            entry.leader.terminate();
        }
    }
}

/// A handle on one process group this process started, to signal it from any
/// thread while its leader is unreaped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupSignal(Option<(u32, u64)>);

impl GroupSignal {
    pub fn send(&self, _signal: i32) {
        let Some((pid, serial)) = self.0 else {
            return;
        };
        let live = live();
        if let Some(entry) = live
            .0
            .iter()
            .find(|entry| entry.pid == pid && entry.serial == serial)
        {
            entry.terminate();
        }
    }
}

#[cfg(feature = "test-hooks")]
pub struct LiveHold {
    _live: MutexGuard<'static, Live>,
}

#[cfg(feature = "test-hooks")]
pub fn hold_live_groups() -> LiveHold {
    LiveHold { _live: live() }
}

/// A point in the start of a `Kill` or `Keep` child at which the child is
/// still paused (`hold_starts`).
#[cfg(feature = "test-hooks")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paused {
    Created,
    InJob,
}

#[cfg(feature = "test-hooks")]
type Hold = (Paused, Box<dyn Fn(u32) + Send + Sync>);

#[cfg(feature = "test-hooks")]
static HOLD: std::sync::OnceLock<Hold> = std::sync::OnceLock::new();

/// From now on a start in this process that reaches `point` tells `held` the
/// paused child's pid and goes no further, for a test to end this process there.
#[cfg(feature = "test-hooks")]
pub fn hold_starts(point: Paused, held: impl Fn(u32) + Send + Sync + 'static) {
    let _ = HOLD.set((point, Box::new(held)));
}

#[cfg(feature = "test-hooks")]
fn reached(point: Paused, pid: u32) {
    if let Some((_, held)) = HOLD.get().filter(|(at, _)| *at == point) {
        held(pid);
        loop {
            std::thread::park();
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn default_interrupts(_command: &mut Command) {}

/// Configures `command` to run in its own process group with no console window.
pub fn own_group(command: &mut Command) {
    command.creation_flags(GROUP_FLAGS);
}

/// A child that owns its Job Object / process group until reaped or dropped.
pub struct Owned {
    child: Option<Child>,
    pid: u32,
    serial: u64,
    leftovers: Leftovers,
    job: Option<Arc<JobHandle>>,
    leader: Arc<ProcessHandle>,
}

impl Owned {
    #[track_caller]
    pub fn spawn(command: &mut Command, leftovers: Leftovers) -> io::Result<Self> {
        own_group(command);
        Self::start(command, leftovers)
    }

    #[track_caller]
    fn start(command: &mut Command, leftovers: Leftovers) -> io::Result<Self> {
        may_spawn();
        refuse_after_interrupt();
        let suspended = leftovers != Leftovers::Shared;
        command.creation_flags(if suspended {
            GROUP_FLAGS | CREATE_SUSPENDED
        } else {
            GROUP_FLAGS
        });
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(_) if interrupted() => wait_for_the_end(),
            Err(error) => return Err(error),
        };
        let pid = child.id();
        let raw_handle = child.as_raw_handle();
        let (job, leader) = if suspended {
            match attach_and_resume(pid, raw_handle, leftovers) {
                Ok(handles) => handles,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        } else {
            match ProcessHandle::duplicate_from(raw_handle) {
                Ok(leader) => (None, Arc::new(leader)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        };
        // Register under `LIVE` after spawn/resume so concurrent spawns are not
        // serialized on the mutex. If an interrupt arrived meanwhile, `push`
        // terminates the newly spawned child immediately.
        let serial = live().push(pid, leftovers, job.clone(), leader.clone());
        if interrupted() {
            std::mem::forget(child);
            wait_for_the_end();
        }
        Ok(Self {
            child: Some(child),
            pid,
            serial,
            leftovers,
            job,
            leader,
        })
    }

    pub fn signaller(&self) -> GroupSignal {
        GroupSignal(Some((self.pid, self.serial)))
    }

    pub fn id(&self) -> u32 {
        self.pid
    }

    fn child(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .expect("an Owned holds its child until it is reaped")
    }

    pub fn take_stdin(&mut self) -> Option<std::process::ChildStdin> {
        self.child().stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.child().stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.child().stderr.take()
    }

    pub fn exited(&self) -> io::Result<bool> {
        self.leader.exited(false)
    }

    pub fn wait_exited(&self) -> io::Result<()> {
        self.leader.exited(true).map(drop)
    }

    pub fn reap(mut self) -> io::Result<ExitStatus> {
        let mut child = self
            .child
            .take()
            .expect("an Owned holds its child until it is reaped");
        if interrupted() {
            std::mem::forget(child);
            wait_for_the_end();
        }
        // Always release the live registry entry even if `child.wait()` or
        // `terminate_and_wait()` returns `Err` after `self` is consumed.
        struct LiveCleanupGuard {
            pid: u32,
            serial: u64,
        }
        impl Drop for LiveCleanupGuard {
            fn drop(&mut self) {
                live().remove(self.pid, self.serial);
            }
        }
        let _guard = LiveCleanupGuard {
            pid: self.pid,
            serial: self.serial,
        };
        let status = child.wait();
        if self.leftovers == Leftovers::Kill
            && let Some(job) = &self.job
        {
            job.terminate_and_wait(JOB_DRAIN_TIMEOUT)?;
        }
        status
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if interrupted() {
            std::mem::forget(child);
            wait_for_the_end();
        }
        if self.leftovers == Leftovers::Shared {
            self.leader.terminate();
        } else {
            if let Some(job) = &self.job {
                let _ = job.terminate_and_wait(Duration::from_secs(2));
            }
            self.leader.terminate();
        }
        let _ = child.wait();
        live().remove(self.pid, self.serial);
    }
}

/// Runs `command` in its own Job Object for at most `limit`.
#[track_caller]
pub fn output_blocking(
    command: &mut Command,
    limit: Option<Duration>,
    leftovers: Leftovers,
) -> io::Result<Output> {
    own_group(command);
    output_started(command, limit, leftovers, |_| {})
}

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
    drop(owned.take_stdin());
    let (sender, read) = mpsc::channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        owned.take_stdout().map(|pipe| Box::new(pipe) as _),
        owned.take_stderr().map(|pipe| Box::new(pipe) as _),
    ];
    for (which, pipe) in pipes.into_iter().enumerate() {
        let sender = sender.clone();
        std::thread::Builder::new()
            .name("river-pilot-process-pipe".to_owned())
            .spawn(move || {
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
            let (sender, exited) = mpsc::channel();
            let leader = owned.leader.clone();
            std::thread::Builder::new()
                .name("river-pilot-process-exit".to_owned())
                .spawn(move || {
                    let _ = sender.send(leader.exited(true));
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

/// Async child process owning a Windows Job Object.
#[cfg(feature = "tokio")]
pub struct GroupChild {
    child: Option<tokio::process::Child>,
    /// Leader exit status cached across any cancellation during the Job Object
    /// drain await so a subsequent `wait()` or `end()` still drains and returns it.
    exit_status: Option<ExitStatus>,
    pid: Option<u32>,
    serial: u64,
    leftovers: Leftovers,
    job: Option<Arc<JobHandle>>,
    leader: Option<Arc<ProcessHandle>>,
}

#[cfg(feature = "tokio")]
impl GroupChild {
    #[track_caller]
    pub(crate) fn spawn(mut command: Command, leftovers: Leftovers) -> io::Result<Self> {
        may_spawn();
        refuse_after_interrupt();
        let suspended = leftovers != Leftovers::Shared;
        command.creation_flags(if suspended {
            GROUP_FLAGS | CREATE_SUSPENDED
        } else {
            GROUP_FLAGS
        });
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(_) if interrupted() => wait_for_the_end(),
            Err(error) => return Err(error),
        };
        let pid = child.id();
        let (job, leader, serial) = match (pid, child.raw_handle()) {
            (Some(pid), Some(raw_handle)) => {
                let (job, leader) = if suspended {
                    match attach_and_resume(pid, raw_handle, leftovers) {
                        Ok(handles) => handles,
                        Err(error) => {
                            let _ = child.start_kill();
                            return Err(error);
                        }
                    }
                } else {
                    match ProcessHandle::duplicate_from(raw_handle) {
                        Ok(leader) => (None, Arc::new(leader)),
                        Err(error) => {
                            let _ = child.start_kill();
                            return Err(error);
                        }
                    }
                };
                // Register after spawn/resume so concurrent spawns never
                // serialize on `LIVE`; `push` terminates immediately if already interrupted.
                let serial = live().push(pid, leftovers, job.clone(), leader.clone());
                if interrupted() {
                    std::mem::forget(child);
                    wait_for_the_end();
                }
                (job, Some(leader), serial)
            }
            _ => (None, None, 0),
        };
        Ok(Self {
            child: Some(child),
            exit_status: None,
            pid,
            serial,
            leftovers,
            job,
            leader,
        })
    }

    #[track_caller]
    pub fn adopt(command: Command, leftovers: Leftovers) -> io::Result<Self> {
        Self::spawn(command, leftovers)
    }

    pub fn signaller(&self) -> GroupSignal {
        GroupSignal(self.pid.map(|pid| (pid, self.serial)))
    }

    pub async fn end(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(pid) = self.pid else {
            return Ok(None);
        };
        if interrupted() {
            wait_for_the_end();
        }
        if self.leftovers == Leftovers::Shared {
            if let Some(leader) = &self.leader {
                leader.terminate();
            }
            return self.wait().await.map(Some);
        }
        if let Some(job) = &self.job {
            job.terminate();
        }
        if let Some(leader) = &self.leader {
            leader.terminate();
        }
        let status = if let Some(status) = self.exit_status {
            Some(status)
        } else if let Some(child) = self.child.as_mut() {
            let status = child.wait().await?;
            self.exit_status = Some(status);
            self.child = None;
            Some(status)
        } else {
            None
        };
        // Drain every remaining Job Object descendant so handles/I/O have closed
        // before reporting whole-tree cleanup complete. Keep ownership in `self`
        // until the drain succeeds so cancellation or timeout never loses state.
        if let Some(job) = self.job.clone() {
            tokio::task::spawn_blocking(move || job.terminate_and_wait(JOB_DRAIN_TIMEOUT))
                .await
                .map_err(|err| {
                    io::Error::other(format!("joining Windows job drain task: {err}"))
                })??;
        }
        live().remove(pid, self.serial);
        self.pid = None;
        self.exit_status = None;
        Ok(status)
    }

    pub fn id(&self) -> Option<u32> {
        self.pid
    }

    pub fn take_stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.child.as_mut().and_then(|child| child.stdin.take())
    }

    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.as_mut().and_then(|child| child.stdout.take())
    }

    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.child.as_mut().and_then(|child| child.stderr.take())
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = if let Some(status) = self.exit_status {
            status
        } else {
            if let Some(child) = self.child.as_mut() {
                drop(child.stdin.take());
            }
            let Some(child) = self.child.as_mut() else {
                return Err(io::Error::other("child has already been reaped"));
            };
            let status = child.wait().await?;
            // Cache `status` on `self` before awaiting the Job Object drain so
            // cancelling `wait()` during the drain never loses the exit status
            // or breaks a subsequent `wait()` / `end()`.
            self.exit_status = Some(status);
            self.child = None;
            status
        };
        if interrupted() {
            wait_for_the_end();
        }
        if self.leftovers == Leftovers::Kill
            && let Some(job) = self.job.clone()
        {
            tokio::task::spawn_blocking(move || job.terminate_and_wait(JOB_DRAIN_TIMEOUT))
                .await
                .map_err(|err| {
                    io::Error::other(format!("joining Windows job drain task: {err}"))
                })??;
        }
        self.exit_status = None;
        if let Some(pid) = self.pid.take() {
            live().remove(pid, self.serial);
        }
        Ok(status)
    }

    pub async fn output(mut self) -> io::Result<Output> {
        use tokio::io::{AsyncRead, AsyncReadExt};

        async fn read(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                pipe.read_to_end(&mut bytes).await?;
            }
            Ok(bytes)
        }
        let stdout = self.take_stdout();
        let stderr = self.take_stderr();
        let (status, stdout, stderr) = tokio::join!(self.wait(), read(stdout), read(stderr));
        Ok(Output {
            status: status?,
            stdout: stdout?,
            stderr: stderr?,
        })
    }
}

#[cfg(feature = "tokio")]
impl Drop for GroupChild {
    fn drop(&mut self) {
        let Some(pid) = self.pid.take() else {
            return;
        };
        if interrupted() {
            if let Some(child) = self.child.take() {
                std::mem::forget(child);
            }
            wait_for_the_end();
        }
        if self.leftovers == Leftovers::Shared {
            if let Some(leader) = &self.leader {
                leader.terminate();
            }
        } else {
            if let Some(job) = &self.job {
                let _ = job.terminate_and_wait(Duration::from_secs(2));
            }
            if let Some(leader) = &self.leader {
                leader.terminate();
            }
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
        live().remove(pid, self.serial);
    }
}

/// A command that runs only inside its own Windows Job Object.
pub struct Grouped {
    command: Command,
    set: [bool; 3],
    grouped: bool,
    path_given: bool,
}

impl Grouped {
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

    pub fn with_path(program: impl AsRef<OsStr>, path: impl AsRef<OsStr>) -> Self {
        let (program, path) = (program.as_ref(), path.as_ref());
        #[expect(
            clippy::disallowed_methods,
            reason = "helper: `Grouped::with_path`, one of the two constructors a grouped command is built by"
        )]
        let mut command = match program::find(program, path) {
            Some(found) => Command::new(found),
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
            !(self.path_given && key.as_ref().eq_ignore_ascii_case("PATH")),
            "PATH set again after the program was found along the one given (`with_path`)"
        );
        self.command.env(key, value);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        debug_assert!(
            !(self.path_given && key.as_ref().eq_ignore_ascii_case("PATH")),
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

    pub fn as_std_mut(&mut self) -> &mut Command {
        &mut self.command
    }

    fn own_group_once(&mut self) {
        if !self.grouped {
            own_group(&mut self.command);
            self.grouped = true;
        }
    }

    fn output_stdio(&mut self) {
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

    #[track_caller]
    pub fn spawn_owned(&mut self, leftovers: Leftovers) -> io::Result<Owned> {
        self.own_group_once();
        Owned::start(&mut self.command, leftovers)
    }

    #[cfg(feature = "tokio")]
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: an empty placeholder `Grouped::take` leaves behind, never started"
    )]
    fn take(&mut self) -> Command {
        std::mem::replace(&mut self.command, Command::new(""))
    }

    #[cfg(feature = "tokio")]
    #[track_caller]
    pub fn spawn(&mut self, leftovers: Leftovers) -> io::Result<GroupChild> {
        self.own_group_once();
        GroupChild::spawn(self.take(), leftovers)
    }

    #[cfg(feature = "tokio")]
    pub async fn output(
        &mut self,
        limit: Option<Duration>,
        leftovers: Leftovers,
    ) -> io::Result<Output> {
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

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> i32 {
    let _ = FIRST.compare_exchange(0, crate::SIGINT, Ordering::SeqCst, Ordering::SeqCst);
    INTERRUPTED.store(true, Ordering::SeqCst);
    signal_live_groups(crate::SIGINT);
    // Return 0 so Windows runs the default termination handler after our Job Objects are killed.
    0
}

/// Forwards console Ctrl+C / Ctrl+Break / Close events to every live Job Object
/// before the process exits.
pub fn forward_interrupts() -> io::Result<Forwarding> {
    static STARTED: Mutex<bool> = Mutex::new(false);
    let mut started = STARTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *started {
        return Ok(Forwarding { _private: () });
    }
    // SAFETY: registering a static `extern "system"` console control handler.
    let ok = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), 1) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    *started = true;
    Ok(Forwarding { _private: () })
}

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

pub fn exit_unless_interrupted(code: i32) -> ! {
    if FIRST.load(Ordering::SeqCst) != 0 {
        wait_for_the_end();
    }
    std::process::exit(code)
}

#[cfg(all(test, feature = "tokio"))]
mod tests {
    use windows_sys::Win32::System::Threading::PROCESS_TERMINATE;

    use super::*;

    const DESCENDANT_ROLE_ENV: &str = "RIVER_PILOT_TEST_WIN_JOB_DESCENDANT_ROLE";
    const DESCENDANT_TEST_NAME: &str =
        "windows::tests::job_object_terminates_descendant_tree_on_drop";
    const GRANDCHILD_READY_MARKER: &str = "RIVER_PILOT_GRANDCHILD_READY";
    const GRANDCHILD_PID_PREFIX: &str = "RIVER_PILOT_GRANDCHILD_PID=";

    /// Owned Win32 process handle opened before `drop(child)` so the kernel
    /// pins the process object (preventing PID reuse) and `WaitForSingleObject`
    /// observes the real exit signal. Terminates on drop unless exited, so a
    /// failed assertion never leaks a sleeping helper process.
    struct ObservedProcess {
        handle: HANDLE,
        terminate_on_drop: bool,
    }

    // SAFETY: Win32 process handles are thread-safe kernel objects.
    unsafe impl Send for ObservedProcess {}

    impl ObservedProcess {
        fn open(pid: u32) -> io::Result<Self> {
            // SAFETY: opening a test helper process we spawned for exit
            // synchronization and best-effort failure cleanup.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                handle,
                terminate_on_drop: true,
            })
        }

        fn wait_exit(&mut self, timeout: Duration) -> io::Result<bool> {
            let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: `self.handle` is a valid waitable process handle owned by `self`.
            match unsafe { WaitForSingleObject(self.handle, ms) } {
                WAIT_OBJECT_0 => {
                    self.terminate_on_drop = false;
                    Ok(true)
                }
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    impl Drop for ObservedProcess {
        fn drop(&mut self) {
            if self.terminate_on_drop {
                // SAFETY: `self.handle` was opened with `PROCESS_TERMINATE`.
                unsafe {
                    let _ = TerminateProcess(self.handle, 1);
                }
            }
            // SAFETY: `self.handle` is owned exclusively by `self` and closed once.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    #[test]
    fn grouped_output_blocking_runs_command_and_captures_stdout() {
        let mut cmd = Grouped::new("cmd");
        cmd.args(["/C", "echo hello-windows"]);
        let out = cmd
            .output_blocking(Some(Duration::from_secs(10)), Leftovers::Kill)
            .expect("cmd /C echo");
        assert!(out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("hello-windows"),
            "{out:?}"
        );
    }

    #[tokio::test]
    async fn job_object_terminates_descendant_tree_on_drop() {
        if let Ok(role) = std::env::var(DESCENDANT_ROLE_ENV) {
            match role.as_str() {
                "grandchild" => {
                    use std::io::Write as _;

                    // Leading newline separates the marker from libtest's inline test-name output.
                    println!("\n{GRANDCHILD_READY_MARKER}");
                    let _ = std::io::stdout().flush();
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    return;
                }
                "child" => {
                    use std::io::{BufRead as _, Write as _};

                    let exe = std::env::current_exe().expect("current_exe");
                    let mut grandchild = Command::new(exe)
                        .args([
                            "--exact",
                            DESCENDANT_TEST_NAME,
                            "--nocapture",
                            "--test-threads=1",
                        ])
                        .env(DESCENDANT_ROLE_ENV, "grandchild")
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .expect("spawn grandchild");
                    let grandchild_pid = grandchild.id();
                    let grandchild_stdout = grandchild.stdout.take().expect("grandchild stdout");
                    let mut grandchild_stderr =
                        grandchild.stderr.take().expect("grandchild stderr");
                    let mut reader = std::io::BufReader::new(grandchild_stdout);
                    let mut line = String::new();
                    let mut ready = false;
                    while reader.read_line(&mut line).expect("read grandchild stdout") > 0 {
                        if line.trim() == GRANDCHILD_READY_MARKER {
                            ready = true;
                            break;
                        }
                        line.clear();
                    }
                    if !ready {
                        let mut err = String::new();
                        let _ = grandchild_stderr.read_to_string(&mut err);
                        let status = grandchild.wait().ok();
                        panic!(
                            "grandchild {grandchild_pid} exited before ready ({status:?}): {err}"
                        );
                    }
                    drop(reader);
                    drop(grandchild_stderr);
                    println!("\n{GRANDCHILD_PID_PREFIX}{grandchild_pid}");
                    let _ = std::io::stdout().flush();
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    let _ = grandchild.kill();
                    let _ = grandchild.wait();
                    return;
                }
                other => panic!("unexpected {DESCENDANT_ROLE_ENV}={other:?}"),
            }
        }

        use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};

        // Spawn the already-loaded test binary as a lightweight child -> grandchild
        // tree, avoiding cold-starting legacy Windows PowerShell 5.1 (.NET Framework 4.8)
        // and non-atomic PID file / Get-Process polling.
        let exe = std::env::current_exe().expect("current_exe");
        let mut cmd = Grouped::new(exe);
        cmd.args([
            "--exact",
            DESCENDANT_TEST_NAME,
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DESCENDANT_ROLE_ENV, "child")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd.spawn(Leftovers::Kill).expect("spawn child helper");
        let child_pid = child.id().expect("child pid");
        let mut child_handle = ObservedProcess::open(child_pid).expect("open child process handle");

        let stdout = child.take_stdout().expect("child stdout");
        let mut stderr = child.take_stderr().expect("child stderr");

        let grandchild_pid: u32 = {
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            let mut seen = Vec::new();
            let read_pid = async {
                while let Some(line) = lines.next_line().await.expect("read child stdout") {
                    if let Some(pid_text) = line.trim().strip_prefix(GRANDCHILD_PID_PREFIX)
                        && let Ok(pid) = pid_text.parse::<u32>()
                    {
                        return Some(pid);
                    }
                    seen.push(line);
                }
                None
            };
            match tokio::time::timeout(Duration::from_secs(15), read_pid).await {
                Ok(Some(pid)) => pid,
                outcome => {
                    drop(child);
                    let mut err_buf = String::new();
                    let _ = tokio::time::timeout(
                        Duration::from_secs(2),
                        stderr.read_to_string(&mut err_buf),
                    )
                    .await;
                    panic!(
                        "grandchild pid never appeared ({outcome:?}); stdout={seen:?}; stderr={err_buf:?}"
                    );
                }
            }
        };
        drop(stderr);

        let mut grandchild_handle =
            ObservedProcess::open(grandchild_pid).expect("open grandchild process handle");
        assert!(
            !child_handle.wait_exit(Duration::ZERO).expect("probe child"),
            "child {child_pid} exited before drop"
        );
        assert!(
            !grandchild_handle
                .wait_exit(Duration::ZERO)
                .expect("probe grandchild"),
            "grandchild {grandchild_pid} exited before drop"
        );

        drop(child);

        // Wait directly on the pinned Win32 process handles for both processes
        // to exit, avoiding PID reuse races and external process polling.
        let wait_timeout = Duration::from_secs(5);
        let child_exited =
            tokio::task::spawn_blocking(move || child_handle.wait_exit(wait_timeout))
                .await
                .expect("join child exit wait")
                .expect("wait on child handle");
        assert!(child_exited, "child {child_pid} survived Job Object drop");

        let grandchild_exited =
            tokio::task::spawn_blocking(move || grandchild_handle.wait_exit(wait_timeout))
                .await
                .expect("join grandchild exit wait")
                .expect("wait on grandchild handle");
        assert!(
            grandchild_exited,
            "grandchild {grandchild_pid} survived Job Object drop"
        );
    }

    #[tokio::test]
    async fn cancelling_wait_keeps_child_alive_for_subsequent_wait_or_end() {
        let mut cmd = Grouped::new("cmd.exe");
        cmd.args(["/c", "ping -n 30 127.0.0.1 >nul"]);
        let mut child = cmd.spawn(Leftovers::Kill).expect("spawn child");
        let pid = child.id().expect("child pid");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), child.wait())
                .await
                .is_err(),
            "short timeout should cancel wait before process exits"
        );
        // Child must still be owned and alive after wait cancellation.
        assert_eq!(child.id(), Some(pid));
        assert!(child.child.is_some());
        let status = child.end().await.expect("end after cancelled wait");
        assert!(status.is_some(), "end() should reap the live child");
        assert!(child.wait().await.is_err(), "already reaped after end()");
    }

    #[tokio::test]
    async fn cached_exit_status_survives_cancellation_before_drain_completes() {
        let mut cmd = Grouped::new("cmd.exe");
        cmd.args(["/c", "exit 7"]);
        let mut child = cmd.spawn(Leftovers::Kill).expect("spawn child");
        // Reap the leader directly into `exit_status` (the exact state left if
        // `wait()` is cancelled during the blocking job-drain await) and verify
        // a subsequent `wait()` still finishes draining and returns exit code 7.
        let inner = child
            .child
            .as_mut()
            .expect("child")
            .wait()
            .await
            .expect("leader wait");
        child.exit_status = Some(inner);
        child.child = None;
        let recovered = child
            .wait()
            .await
            .expect("subsequent wait returns cached status");
        assert_eq!(recovered.code(), Some(7));
        assert!(
            child.wait().await.is_err(),
            "already reaped after completion"
        );
    }

    #[test]
    fn parse_job_process_id_list_accepts_empty_header_and_rejects_truncation() {
        let header_size = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
        // Empty Job Object returns exactly the 8-byte header with 0 entries.
        let mut buf = vec![0usize; 4];
        assert_eq!(
            JobHandle::parse_job_process_id_list(&buf, header_size).unwrap(),
            Vec::<u32>::new()
        );
        // Truncated header (< 8 bytes) fails closed.
        assert!(JobHandle::parse_job_process_id_list(&buf, header_size - 1).is_err());

        // Populated list with 2 PIDs (1234, 5678).
        let hdr = buf.as_mut_ptr().cast::<u32>();
        unsafe {
            *hdr = 2;
            *hdr.add(1) = 2;
            let pids_ptr = buf
                .as_mut_ptr()
                .cast::<u8>()
                .add(header_size)
                .cast::<usize>();
            std::ptr::write_unaligned(pids_ptr, 1234);
            std::ptr::write_unaligned(pids_ptr.add(1), 5678);
        }
        let full_len = header_size + 2 * std::mem::size_of::<usize>();
        assert_eq!(
            JobHandle::parse_job_process_id_list(&buf, full_len).unwrap(),
            vec![1234, 5678]
        );
        // Truncated entry payload fails closed.
        assert!(JobHandle::parse_job_process_id_list(&buf, full_len - 1).is_err());
    }
}
