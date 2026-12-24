//! Which app a running daemon belongs to. Two River Pilot apps can sit side by
//! side and take turns on the same data and socket: each app's daemon and
//! window then deal with a daemon from the other app by leaving it alone,
//! and replace only a daemon of their own app, such as an older build an
//! update left running.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// The executable a daemon runs, from the status it answered: the path it
/// reports (`executable`, as it started), else that of its `pid`, for a
/// daemon from before it reported one.
pub fn running_executable(status: &Value) -> Option<PathBuf> {
    if let Some(path) = status["executable"].as_str() {
        return Some(PathBuf::from(path));
    }
    executable_of(u32::try_from(status["pid"].as_u64()?).ok()?)
}

#[cfg(target_os = "windows")]
pub(crate) fn executable_of_handle(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> Option<PathBuf> {
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: `handle` is a valid process handle with at least `PROCESS_QUERY_LIMITED_INFORMATION`.
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &raw mut len) };
    (ok != 0 && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

#[cfg(target_os = "windows")]
pub(crate) fn process_creation_time(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
    let mut created = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = created;
    let mut kernel = created;
    let mut user = created;
    // SAFETY: `handle` is a valid process handle with `PROCESS_QUERY_LIMITED_INFORMATION`.
    let ok = unsafe {
        GetProcessTimes(
            handle,
            &raw mut created,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    (ok != 0)
        .then_some(((u64::from(created.dwHighDateTime)) << 32) | u64::from(created.dwLowDateTime))
}

/// Every process there is and its parent's id, by its own; `None` when they
/// cannot be listed.
#[cfg(target_os = "windows")]
pub(crate) fn windows_parents() -> Option<std::collections::HashMap<u32, u32>> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };
    // SAFETY: taking a read-only process snapshot.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut parents = std::collections::HashMap::new();
    // SAFETY: POD Win32 struct with `dwSize` initialized before calling `Process32FirstW`.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap, &raw mut entry) };
    while ok != 0 {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        ok = unsafe { Process32NextW(snap, &raw mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snap);
    }
    Some(parents)
}

#[cfg(target_os = "windows")]
pub(crate) fn windows_same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let p = fs_err::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let raw = p.to_string_lossy();
        let trimmed = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
            .unwrap_or_else(|| raw.into_owned());
        trimmed.replace('/', "\\").to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

/// The executable process `pid` runs, as it was started: on macOS the path
/// `ps` names, on Linux the `/proc` link without the ` (deleted)` an
/// update leaves on a replaced file.
pub fn executable_of(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let exe = executable_of_handle(handle);
        unsafe {
            let _ = CloseHandle(handle);
        }
        exe
    }
    #[cfg(not(target_os = "windows"))]
    {
        if cfg!(target_os = "macos") {
            return river_pilot_installer::executable_by_ps(pid);
        }
        let path = fs_err::read_link(format!("/proc/{pid}/exe")).ok()?;
        let text = path.to_string_lossy();
        Some(PathBuf::from(
            text.strip_suffix(" (deleted)").unwrap_or(&text).to_owned(),
        ))
    }
}

/// Whether `other`, a running daemon's executable, is this app's, whose
/// executable is `own`: the same file, or inside this app's bundle or any
/// update staging/rollback slot for it (the private slot under the installer
/// state directory, the cross-volume hidden dotfile sibling `.<bundle>.update`,
/// or the legacy visible `<bundle>.update` sibling), where a daemon started
/// before the swap now runs from.
pub fn same_app(other: &Path, own: &Path) -> bool {
    let home = river_pilot_core::instance::home_dir();
    let home = (!home.as_os_str().is_empty()).then_some(home);
    same_app_with_home(other, own, home.as_deref())
}

/// [`same_app`], using `home` instead of the process environment to locate
/// the installer's staging directory.
pub fn same_app_with_home(other: &Path, own: &Path, home: Option<&Path>) -> bool {
    if other == own {
        return true;
    }
    #[cfg(target_os = "windows")]
    if windows_same_path(other, own) {
        return true;
    }
    let Ok(bundle) = river_pilot_installer::bundle_of(own) else {
        return false;
    };
    river_pilot_installer::is_in_bundle_or_staging(other, &bundle, home)
}

/// The executable of the process that holds the store in `root` now, as
/// its `store.lock` names it (`<who> (pid N)`); `None` while nothing holds
/// the lock, whatever name an earlier holder left in it, or when the holder
/// cannot be read (`holder` says why).
pub fn store_holder(root: &Path) -> Option<PathBuf> {
    match holder(root) {
        Holder::Running(executable) | Holder::Stopping(executable, _) => Some(executable),
        _ => None,
    }
}

/// What a look at the store's holder found (`holder`).
#[derive(Debug, PartialEq, Eq)]
pub enum Holder {
    /// The process holding the store's lock runs this executable.
    Running(PathBuf),
    /// The process holding the store's lock, this pid, runs this
    /// executable, and its lock says it is stopping (`STOPPING`): it is
    /// letting the store go.
    Stopping(PathBuf, u32),
    /// Nothing holds the lock now.
    Free,
    /// Whether anything holds the lock could not be told.
    Unknown,
    /// The lock is held, and its text names no process.
    Unnamed,
    /// The lock is held, and the process its text names, this pid, shows
    /// no executable because it is exiting (`exiting`): its memory is gone
    /// and its files close next.
    Exiting(u32),
    /// The lock is held, and the process its text names, this pid, shows
    /// no executable and nothing shows it exiting: gone, a zombie that
    /// holds nothing, or one this user may not inspect.
    Unreadable(u32),
}

impl std::fmt::Display for Holder {
    /// Why the holder is not another app's, as the end of a sentence.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running(executable) => write!(
                f,
                "its holder runs {}, this app's, and is not stopping: a daemon serving another control socket, or another of this app's commands",
                executable.display()
            ),
            Self::Stopping(executable, pid) => write!(
                f,
                "its holder, {pid}, runs {}, this app's, and is stopping",
                executable.display()
            ),
            Self::Exiting(pid) => write!(f, "the process its lock names, {pid}, is exiting"),
            Self::Free => f.write_str("its lock was free again when looked at"),
            Self::Unknown => f.write_str("whether anything holds its lock could not be told"),
            Self::Unnamed => f.write_str("its lock names no process"),
            Self::Unreadable(pid) => write!(
                f,
                "the process its lock names, {pid}, shows no executable, and nothing shows it exiting: it is gone, holds nothing, or may not be inspected"
            ),
        }
    }
}

/// Whether process `pid` still runs, or has run and is not yet reaped:
/// one the kernel still knows, whoever's it is.
pub fn running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        let Some(pid) = rustix::process::Pid::from_raw(pid) else {
            return false;
        };
        match rustix::process::test_kill_process(pid) {
            Ok(()) => true,
            Err(error) => error == rustix::io::Errno::PERM,
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ACCESS_DENIED, WAIT_TIMEOUT},
            System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        };
        // Use `PROCESS_SYNCHRONIZE` + `WaitForSingleObject(handle, 0) == WAIT_TIMEOUT`
        // rather than `GetExitCodeProcess == STILL_ACTIVE` (259) so a dead
        // process that exited with code 259 is never misclassified as running.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return std::io::Error::last_os_error().raw_os_error()
                == Some(ERROR_ACCESS_DENIED as i32);
        }
        let state = unsafe { WaitForSingleObject(handle, 0) };
        unsafe {
            let _ = CloseHandle(handle);
        }
        state == WAIT_TIMEOUT
    }
}

#[cfg(test)]
thread_local! {
    /// Runs once in `holder`, before it looks whether the lock is held.
    pub(crate) static BEFORE_PROBE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once in `holder`, after it found the lock held and before it
    /// looks at the process the lock names.
    pub(crate) static AFTER_PROBE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// What a daemon that is stopping adds to its store lock's text
/// (`StoreLock::describe`), as the first step of its stop: `<who> (pid N),
/// stopping`.
pub const STOPPING: &str = "stopping";

/// Whether a store lock's text, `<who> (pid N)[, doing]`, says its holder
/// is stopping.
pub fn says_stopping(text: &str) -> bool {
    text.split_once(", ")
        .is_some_and(|(_, doing)| doing.trim() == STOPPING)
}

/// The pid a store lock's text, `<who> (pid N)[, doing]`, names.
pub fn lock_pid(text: &str) -> Option<u32> {
    text.split_once("(pid ")?
        .1
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse::<u32>()
        .ok()
}

/// The process that holds the store in `root` now, as its `store.lock`
/// names it (`<who> (pid N)`), or why it cannot be told.
pub fn holder(root: &Path) -> Holder {
    let path = root.join("store.lock");
    #[cfg(test)]
    BEFORE_PROBE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    match river_pilot_core::store::lock_held(&path) {
        Some(true) => {}
        Some(false) => return Holder::Free,
        None => return Holder::Unknown,
    }
    #[cfg(test)]
    AFTER_PROBE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    // One read, so the pid and whether it says it is stopping come from the
    // same holder's text.
    let text = fs_err::read_to_string(&path).unwrap_or_default();
    let Some(pid) = lock_pid(&text) else {
        return Holder::Unnamed;
    };
    match executable_of(pid) {
        Some(executable) if says_stopping(&text) => Holder::Stopping(executable, pid),
        Some(executable) => Holder::Running(executable),
        None if exiting(pid) => Holder::Exiting(pid),
        None => Holder::Unreadable(pid),
    }
}

/// Whether process `pid` is exiting, as only the kernel can show it: on
/// Linux its executable gone (its memory released) while its threads are
/// not all done, on macOS `ps` marking it exiting. A process that merely
/// cannot be inspected, or a zombie whose threads are all done, which has
/// closed its files, is not.
pub fn exiting(pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        let _ = pid;
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        if cfg!(target_os = "macos") {
            #[expect(
                clippy::disallowed_methods,
                reason = "run to completion: ps, which starts nothing, says whether a process is exiting on macOS"
            )]
            let Ok(output) = std::process::Command::new("/bin/ps")
                .args(["-p", &pid.to_string(), "-o", "stat="])
                .output()
            else {
                return false;
            };
            return output.status.success()
                && exiting_by_ps(&String::from_utf8_lossy(&output.stdout));
        }
        let Ok(stat) = fs_err::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let exe = std::fs::read_link(format!("/proc/{pid}/exe"));
        exiting_by_proc(&stat, exe.err().map(|error| error.kind()))
    }
}

/// `exiting` from what Linux's `/proc/<pid>/stat` says and how reading
/// `/proc/<pid>/exe` failed, if it did: exiting while its executable is
/// gone (`NotFound`) and it is not yet a zombie (`Z`) or dead (`X`), or is
/// a zombie whose other threads the kernel still counts. The main thread of
/// a process with several finishes its exit first and turns zombie while
/// the others still tear its memory down and hold its files, its locks
/// among them; the last of them closes those before it is counted out.
/// That a zombie main thread means the whole process is leaving holds for
/// the processes that take a store's lock, all River Pilot's own: their
/// main thread ends only by ending the process, never alone (as a C
/// program's `pthread_exit` would leave its other threads running).
#[cfg(any(unix, test))]
pub(crate) fn exiting_by_proc(stat: &str, exe_error: Option<std::io::ErrorKind>) -> bool {
    // The fields follow the command's closing parenthesis, which may itself
    // hold parentheses and spaces: the state first, the thread count 18th.
    let mut fields = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.split_whitespace())
        .into_iter()
        .flatten();
    let state = fields.next().and_then(|state| state.chars().next());
    let threads = fields.nth(16).and_then(|count| count.parse::<u64>().ok());
    exe_error == Some(std::io::ErrorKind::NotFound)
        && match state {
            None | Some('X') => false,
            Some('Z') => threads.is_some_and(|count| count > 1),
            Some(_) => true,
        }
}

/// `exiting` from the state `ps -o stat=` gives on macOS: `E`, trying to
/// exit, and not yet a zombie (`Z`).
#[cfg(any(unix, test))]
pub(crate) fn exiting_by_ps(stat: &str) -> bool {
    let stat = stat.trim();
    stat.contains('E') && !stat.contains('Z')
}

/// A watch on one process's exit: ready once it has exited, whatever pid
/// the system gives out meanwhile. Linux watches a pidfd, macOS a kqueue
/// process filter; neither looks again on a timer.
pub struct ExitWatch {
    #[cfg(target_os = "linux")]
    pidfd: std::os::fd::OwnedFd,
    #[cfg(all(unix, not(target_os = "linux")))]
    kqueue: std::os::fd::OwnedFd,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
// SAFETY: Win32 process handles are thread-safe kernel objects.
unsafe impl Send for ExitWatch {}

#[cfg(windows)]
impl Drop for ExitWatch {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

impl ExitWatch {
    /// A watch on process `pid`, or `None` when it has already gone.
    pub fn open(pid: u32) -> std::io::Result<Option<Self>> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::ERROR_INVALID_PARAMETER, Storage::FileSystem::SYNCHRONIZE,
                System::Threading::OpenProcess,
            };
            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                    return Ok(None);
                }
                return Err(err);
            }
            Ok(Some(Self { handle }))
        }
        #[cfg(unix)]
        {
            let Some(pid) = i32::try_from(pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            else {
                return Ok(None);
            };
            #[cfg(target_os = "linux")]
            {
                match rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()) {
                    Ok(pidfd) => Ok(Some(Self { pidfd })),
                    Err(rustix::io::Errno::SRCH) => Ok(None),
                    Err(error) => Err(error.into()),
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                use rustix::event::kqueue::{
                    Event, EventFilter, EventFlags, ProcessEvents, kevent,
                };
                let kqueue = rustix::event::kqueue::kqueue()?;
                let watch = Event::new(
                    EventFilter::Proc {
                        pid,
                        flags: ProcessEvents::EXIT,
                    },
                    EventFlags::ADD | EventFlags::ONESHOT,
                    std::ptr::null_mut(),
                );
                let mut none: [Event; 0] = [];
                match unsafe {
                    kevent(
                        &kqueue,
                        &[watch],
                        &mut none[..],
                        Some(std::time::Duration::ZERO),
                    )
                } {
                    Ok(_) => Ok(Some(Self { kqueue })),
                    Err(rustix::io::Errno::SRCH) => Ok(None),
                    Err(error) => Err(error.into()),
                }
            }
        }
    }

    /// Blocks until the process has exited, however long that takes.
    pub fn wait(self) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::{
                Foundation::WAIT_OBJECT_0,
                System::Threading::{INFINITE, WaitForSingleObject},
            };
            match unsafe { WaitForSingleObject(self.handle, INFINITE) } {
                WAIT_OBJECT_0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            }
        }
        #[cfg(target_os = "linux")]
        loop {
            let mut ready = [rustix::event::PollFd::new(
                &self.pidfd,
                rustix::event::PollFlags::IN,
            )];
            match rustix::event::poll(&mut ready, None) {
                Ok(_) => return Ok(()),
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        loop {
            let mut events: Vec<rustix::event::kqueue::Event> = Vec::with_capacity(1);
            match unsafe {
                rustix::event::kqueue::kevent(
                    &self.kqueue,
                    &[],
                    rustix::buffer::spare_capacity(&mut events),
                    None,
                )
            } {
                Ok(_) if !events.is_empty() => return Ok(()),
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Waits up to `timeout` for the process to exit (`Ok(true)` if exited).
    #[cfg(windows)]
    pub fn wait_timeout(&self, timeout: std::time::Duration) -> std::io::Result<bool> {
        use windows_sys::Win32::{
            Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::WaitForSingleObject,
        };
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        match unsafe { WaitForSingleObject(self.handle, ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_daemon_is_this_apps_only_from_inside_its_bundle() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let paths = river_pilot_installer::Paths::app(home.clone());
        let app = if cfg!(target_os = "macos") {
            root.path().join("Applications/River Pilot Next.app")
        } else {
            root.path().join("lib/river-pilot/River Pilot")
        };
        let own = river_pilot_installer_executable(&app);
        let rel_exe = if cfg!(target_os = "macos") {
            "Contents/MacOS/river-pilot"
        } else {
            "river-pilot"
        };
        assert!(
            same_app_with_home(&own, &own, Some(&home)),
            "an older build in this bundle"
        );
        // Primary staging slot inside installer state dir.
        let swapped_primary = paths.primary_staging(&app).join(rel_exe);
        assert!(
            same_app_with_home(&swapped_primary, &own, Some(&home)),
            "the build an update swapped into the private staging slot"
        );
        // Hidden dotfile cross-volume fallback slot.
        let swapped_hidden = river_pilot_installer::hidden_sibling_staging(&app).join(rel_exe);
        assert!(
            same_app_with_home(&swapped_hidden, &own, Some(&home)),
            "the build an update swapped into the hidden sibling slot"
        );
        // Legacy visible `<app>.update` slot from older installers.
        let swapped_legacy = river_pilot_installer::legacy_staging(&app).join(rel_exe);
        assert!(
            same_app_with_home(&swapped_legacy, &own, Some(&home)),
            "the build an older installer swapped into the legacy sibling slot"
        );
        // Legacy shared installer state dir on macOS before `adopt_shared_state`.
        if cfg!(target_os = "macos") {
            let shared = river_pilot_installer::Paths::new(home.clone());
            let swapped_shared = shared.primary_staging(&app).join(rel_exe);
            assert!(
                same_app_with_home(&swapped_shared, &own, Some(&home)),
                "the build swapped into the shared installer state slot"
            );
        }
        let other_app = if cfg!(target_os = "macos") {
            root.path().join("Applications/River Pilot.app")
        } else {
            root.path().join("lib/other/River Pilot")
        };
        let other = other_app.join(rel_exe);
        assert!(
            !same_app_with_home(&other, &own, Some(&home)),
            "another app's bundle"
        );
        assert!(
            !same_app_with_home(
                &paths.primary_staging(&other_app).join(rel_exe),
                &own,
                Some(&home)
            ),
            "another app's primary staging slot"
        );
        assert!(
            !same_app_with_home(
                &river_pilot_installer::hidden_sibling_staging(&other_app).join(rel_exe),
                &own,
                Some(&home)
            ),
            "another app's hidden sibling staging slot"
        );
        assert!(
            !same_app_with_home(
                &river_pilot_installer::legacy_staging(&other_app).join(rel_exe),
                &own,
                Some(&home)
            ),
            "another app's legacy staging slot"
        );
        assert!(!same_app_with_home(
            Path::new("/usr/local/bin/river-pilot-daemon"),
            &own,
            Some(&home)
        ));
        assert!(
            !same_app_with_home(
                &own,
                Path::new("/src/target/debug/river-pilot"),
                Some(&home)
            ),
            "a build outside any bundle owns only its own file"
        );
    }

    /// The executable a bundle at `app` runs, with the record that makes it
    /// a bundle on Linux.
    fn river_pilot_installer_executable(app: &Path) -> PathBuf {
        let executable = if cfg!(target_os = "macos") {
            app.join("Contents/MacOS/river-pilot")
        } else {
            app.join("river-pilot")
        };
        fs_err::create_dir_all(executable.parent().unwrap()).unwrap();
        if !cfg!(target_os = "macos") {
            fs_err::write(app.join("bundle.json"), "{}").unwrap();
        }
        executable
    }

    #[test]
    fn the_executable_comes_from_the_status_or_the_pid() {
        assert_eq!(
            running_executable(
                &json!({"executable": "/Applications/River Pilot.app/Contents/MacOS/river-pilot", "pid": 1})
            ),
            Some(PathBuf::from(
                "/Applications/River Pilot.app/Contents/MacOS/river-pilot"
            ))
        );
        let me = std::env::current_exe().unwrap();
        let found = running_executable(&json!({"pid": std::process::id()})).unwrap();
        assert_eq!(
            found.canonicalize().unwrap(),
            me.canonicalize().unwrap(),
            "a daemon from before `executable`: its pid's"
        );
        assert_eq!(running_executable(&json!({})), None);
    }

    #[test]
    fn the_store_holder_is_read_from_its_lock_while_it_holds_it() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(store_holder(root.path()), None);
        let path = root.path().join("store.lock");
        fs_err::write(
            &path,
            format!("river-pilot-daemon (pid {}), copying\n", std::process::id()),
        )
        .unwrap();
        assert_eq!(store_holder(root.path()), None, "a name left behind");
        let lock = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let lock = river_pilot_core::store::HeldLock::exclusive(lock)
            .unwrap()
            .unwrap();
        assert_eq!(
            store_holder(root.path()).unwrap().canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        drop(lock);
    }

    /// Each way the holder cannot be told is told apart, for the error a
    /// daemon that cannot take its store gives.
    #[test]
    fn why_the_holder_cannot_be_told_is_told() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("store.lock");
        assert_eq!(holder(root.path()), Holder::Unknown, "no lock file");
        fs_err::write(&path, "river-pilot-daemon (pid 1)\n").unwrap();
        assert_eq!(holder(root.path()), Holder::Free);
        let lock = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let lock = river_pilot_core::store::HeldLock::exclusive(lock)
            .unwrap()
            .unwrap();
        fs_err::write(&path, "someone\n").unwrap();
        assert_eq!(holder(root.path()), Holder::Unnamed);
        // A pid no process has: above the system's largest.
        fs_err::write(&path, "river-pilot-daemon (pid 4294967294)\n").unwrap();
        assert_eq!(holder(root.path()), Holder::Unreadable(4_294_967_294));
        assert!(
            holder(root.path())
                .to_string()
                .contains("4294967294, shows no executable")
        );
        // This process, saying it is stopping.
        let me = std::process::id();
        fs_err::write(&path, format!("river-pilot-daemon (pid {me}), stopping\n")).unwrap();
        assert!(matches!(holder(root.path()), Holder::Stopping(_, pid) if pid == me));
        drop(lock);
    }

    /// Only the kernel's own signs of an exit count: a process that cannot
    /// be inspected, or a zombie whose threads are all done, is not exiting;
    /// one whose main thread is a zombie while others still run is.
    #[test]
    fn only_a_process_on_its_way_out_is_exiting() {
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        let stats = |state: char, threads: u32| {
            format!(
                "1234 (river-pilot (dae) mon) {state} 1 1234 1234 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 {threads} 0 100"
            )
        };
        let stat = |state: char| stats(state, 1);
        assert!(exiting_by_proc(&stat('R'), Some(NotFound)), "memory gone");
        assert!(exiting_by_proc(&stat('D'), Some(NotFound)), "memory gone");
        assert!(!exiting_by_proc(&stat('Z'), Some(NotFound)), "a zombie");
        assert!(
            exiting_by_proc(&stats('Z', 3), Some(NotFound)),
            "a zombie main thread, its other threads still exiting"
        );
        assert!(
            exiting_by_proc(&stats('Z', 2), Some(NotFound)),
            "one thread left"
        );
        assert!(
            !exiting_by_proc(&stats('Z', 0), Some(NotFound)),
            "none counted"
        );
        assert!(
            !exiting_by_proc(&stats('Z', 3), None),
            "its executable shown"
        );
        assert!(
            !exiting_by_proc(&stats('Z', 3), Some(PermissionDenied)),
            "not inspectable"
        );
        assert!(
            !exiting_by_proc("1234 (river-pilot) Z 1 1234", Some(NotFound)),
            "a zombie, no thread count"
        );
        assert!(
            !exiting_by_proc(
                &stats('Z', 3).replace(" 3 0 100", " x 0 100"),
                Some(NotFound)
            ),
            "a zombie, a thread count that is no number"
        );
        assert!(!exiting_by_proc(&stat('X'), Some(NotFound)), "dead");
        assert!(
            !exiting_by_proc(&stat('S'), Some(PermissionDenied)),
            "not inspectable"
        );
        assert!(!exiting_by_proc(&stat('S'), None), "running");
        assert!(!exiting_by_proc("garbage", Some(NotFound)), "no state");
        assert!(exiting_by_ps("E\n"));
        assert!(exiting_by_ps("RE"));
        assert!(!exiting_by_ps("Z"));
        assert!(!exiting_by_ps("ZE"));
        assert!(!exiting_by_ps("S"));
        assert!(!exiting_by_ps(""));
    }

    /// A watch on a process is ready once it exits, and none is made for one
    /// already gone.
    #[test]
    fn an_exit_watch_is_ready_once_its_process_exits() {
        #[cfg(unix)]
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        let mut child = std::process::Command::new("findstr")
            .args(["^"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let watch = ExitWatch::open(child.id()).unwrap().expect("it runs");
        let waiting = std::thread::spawn(move || watch.wait());
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!waiting.is_finished(), "ready before its process exited");
        drop(child.stdin.take());
        child.wait().unwrap();
        waiting.join().unwrap().unwrap();
        assert!(
            ExitWatch::open(4_294_967_294).unwrap().is_none(),
            "no such pid"
        );
    }
}
