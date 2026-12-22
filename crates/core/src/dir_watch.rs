//! Cross-platform directory watcher (`DirWatcher`).
//!
//! On Unix this delegates directly to `notify::RecommendedWatcher`.
//!
//! On Windows, `notify` 8.2.0's `ReadDirectoryChangesWatcher` calls `CloseHandle`
//! on each watched directory handle *before* draining queued APC completions,
//! and its `handle_event` APC callback unconditionally calls
//! `ReadDirectoryChangesW` again on that closed handle when an already-completed
//! `ERROR_SUCCESS` change races with teardown. If another thread in the process
//! reuses that numeric handle value for a synchronous directory handle (such as
//! `std::fs::remove_dir_all` or `std::fs::read_dir` calling
//! `GetFileInformationByHandleEx`), `ReadDirectoryChangesW` blocks indefinitely
//! on the synchronous `FILE_OBJECT` lock and deadlocks both threads in the
//! Windows kernel (`ntdll!NtNotifyChangeDirectoryFileEx` vs
//! `ntdll!NtQueryDirectoryFile`). `notify` 8.2.0 also releases its wakeup
//! semaphore from `Drop` concurrently with the background thread closing it.
//!
//! The Windows backend here uses an I/O Completion Port
//! (`CreateIoCompletionPort` + overlapped `ReadDirectoryChangesW` with no APC):
//! teardown marks each watch `stopping`, calls `CancelIoEx` while the directory
//! handle is still open, drains the matching IOCP completion packet so the
//! kernel no longer references the handle or overlapped buffer, and only then
//! closes the handle. `unwatch` awaits completion and `Drop` joins the worker
//! thread, so no handle lingers after teardown returns.

use std::path::Path;

use notify::RecursiveMode;

pub(crate) struct DirWatcher {
    #[cfg(not(windows))]
    inner: notify::RecommendedWatcher,
    #[cfg(windows)]
    inner: windows::WindowsWatcher,
}

impl DirWatcher {
    pub(crate) fn new<F>(event_handler: F) -> notify::Result<Self>
    where
        F: notify::EventHandler,
    {
        #[cfg(not(windows))]
        {
            Ok(Self {
                inner: notify::recommended_watcher(event_handler)?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                inner: windows::WindowsWatcher::new(event_handler)?,
            })
        }
    }

    pub(crate) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        #[cfg(not(windows))]
        {
            use notify::Watcher as _;
            self.inner.watch(path, mode)
        }
        #[cfg(windows)]
        {
            self.inner.watch(path, mode)
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        #[cfg(not(windows))]
        {
            use notify::Watcher as _;
            self.inner.unwatch(path)
        }
        #[cfg(windows)]
        {
            self.inner.unwatch(path)
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        collections::{HashMap, HashSet},
        ffi::OsString,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        path::{Path, PathBuf},
        ptr,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
    };

    use notify::{
        Event, EventHandler, EventKind, RecursiveMode,
        event::{CreateKind, Flag, ModifyKind, RemoveKind, RenameMode},
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_NOTIFY_ENUM_DIR, ERROR_OPERATION_ABORTED, HANDLE,
            INVALID_HANDLE_VALUE,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
            FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
            FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
            FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SECURITY, FILE_NOTIFY_CHANGE_SIZE,
            FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING, ReadDirectoryChangesW,
        },
        System::{
            IO::{
                CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
                PostQueuedCompletionStatus,
            },
            Threading::INFINITE,
        },
    };

    const WAKE_KEY: usize = 0;
    const BUF_U32_LEN: usize = 4096;
    const NOTIFY_FLAGS: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_CREATION
        | FILE_NOTIFY_CHANGE_SECURITY;

    struct SharedIocp(OwnedHandle);

    impl SharedIocp {
        fn create() -> notify::Result<Arc<Self>> {
            // SAFETY: Creating a new unbound I/O completion port with concurrency 1.
            let raw =
                unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 1) };
            if raw.is_null() {
                return Err(notify::Error::io(std::io::Error::last_os_error()));
            }
            // SAFETY: `raw` is a valid, exclusively owned handle from `CreateIoCompletionPort`.
            Ok(Arc::new(Self(unsafe {
                OwnedHandle::from_raw_handle(raw.cast())
            })))
        }

        fn raw(&self) -> HANDLE {
            self.0.as_raw_handle().cast()
        }

        fn wake(&self) -> std::io::Result<()> {
            // SAFETY: `self.0` stays open for the lifetime of `Arc<SharedIocp>`.
            let ok = unsafe { PostQueuedCompletionStatus(self.raw(), 0, WAKE_KEY, ptr::null()) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }
    }

    enum Command {
        Watch {
            path: PathBuf,
            recursive: bool,
            reply: mpsc::SyncSender<notify::Result<()>>,
        },
        Unwatch {
            path: PathBuf,
            reply: mpsc::SyncSender<notify::Result<()>>,
        },
        Stop,
    }

    #[repr(C)]
    struct OverlappedBuf {
        overlapped: OVERLAPPED,
        buffer: [u32; BUF_U32_LEN],
    }

    struct ActiveWatch {
        path: PathBuf,
        dir: PathBuf,
        file_filter: Option<PathBuf>,
        recursive: bool,
        handle: OwnedHandle,
        io: *mut OverlappedBuf,
        in_flight: bool,
        stopping: bool,
    }

    impl Drop for ActiveWatch {
        fn drop(&mut self) {
            // Only free the heap-allocated `OVERLAPPED` + buffer after the kernel
            // has delivered the completion packet (`in_flight == false`). `Server::drop`
            // cancels and drains all watches before dropping `self.watches`.
            if !self.in_flight && !self.io.is_null() {
                // SAFETY: `self.io` came from `Box::into_raw` and no kernel I/O
                // references it once `in_flight` is false.
                unsafe {
                    drop(Box::from_raw(self.io));
                }
                self.io = ptr::null_mut();
            }
        }
    }

    pub(super) struct WindowsWatcher {
        iocp: Arc<SharedIocp>,
        stopped: Arc<AtomicBool>,
        tx: mpsc::Sender<Command>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl WindowsWatcher {
        pub(super) fn new<F>(handler: F) -> notify::Result<Self>
        where
            F: EventHandler,
        {
            let iocp = SharedIocp::create()?;
            let stopped = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel();
            let worker_iocp = Arc::clone(&iocp);
            let worker_stopped = Arc::clone(&stopped);
            let thread = thread::Builder::new()
                .name("river-pilot-win-watch".to_owned())
                .spawn(move || {
                    let mut server = Server {
                        iocp: worker_iocp,
                        stopped: worker_stopped,
                        rx,
                        handler,
                        watches: HashMap::new(),
                        by_path: HashMap::new(),
                        next_id: 1,
                    };
                    server.run();
                })
                .map_err(notify::Error::io)?;
            Ok(Self {
                iocp,
                stopped,
                tx,
                thread: Some(thread),
            })
        }

        pub(super) fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            let normalized = normalize_path(path)?;
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            self.tx
                .send(Command::Watch {
                    path: normalized,
                    recursive: matches!(mode, RecursiveMode::Recursive),
                    reply: reply_tx,
                })
                .map_err(|_| notify::Error::generic("Windows directory watcher stopped"))?;
            self.iocp.wake().map_err(notify::Error::io)?;
            reply_rx
                .recv()
                .map_err(|_| notify::Error::generic("Windows directory watcher stopped"))?
        }

        pub(super) fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            let normalized = normalize_path(path)?;
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            self.tx
                .send(Command::Unwatch {
                    path: normalized,
                    reply: reply_tx,
                })
                .map_err(|_| notify::Error::generic("Windows directory watcher stopped"))?;
            self.iocp.wake().map_err(notify::Error::io)?;
            reply_rx
                .recv()
                .map_err(|_| notify::Error::generic("Windows directory watcher stopped"))?
        }
    }

    impl Drop for WindowsWatcher {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::Release);
            let _ = self.tx.send(Command::Stop);
            let _ = self.iocp.wake();
            if let Some(thread) = self.thread.take()
                && thread.thread().id() != thread::current().id()
            {
                let _ = thread.join();
            }
        }
    }

    struct Server<F: EventHandler> {
        iocp: Arc<SharedIocp>,
        stopped: Arc<AtomicBool>,
        rx: mpsc::Receiver<Command>,
        handler: F,
        watches: HashMap<usize, ActiveWatch>,
        by_path: HashMap<PathBuf, usize>,
        next_id: usize,
    }

    impl<F: EventHandler> Drop for Server<F> {
        fn drop(&mut self) {
            let ids: Vec<usize> = self.watches.keys().copied().collect();
            if !ids.is_empty() {
                let mut ignored = Vec::new();
                self.cancel_and_drain(&ids, true, &mut ignored);
            }
        }
    }

    impl<F: EventHandler> Server<F> {
        fn run(&mut self) {
            let mut pending_events = Vec::new();
            loop {
                let mut stop = false;
                while let Ok(cmd) = self.rx.try_recv() {
                    match cmd {
                        Command::Watch {
                            path,
                            recursive,
                            reply,
                        } => {
                            let res = self.add_watch(path, recursive, &mut pending_events);
                            let _ = reply.send(res);
                        }
                        Command::Unwatch { path, reply } => {
                            let res = self.remove_watch(&path, &mut pending_events);
                            let _ = reply.send(res);
                        }
                        Command::Stop => {
                            stop = true;
                            break;
                        }
                    }
                }
                if stop {
                    let ids: Vec<usize> = self.watches.keys().copied().collect();
                    let mut ignored = Vec::new();
                    self.cancel_and_drain(&ids, true, &mut ignored);
                    break;
                }

                for event in pending_events.drain(..) {
                    if self.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    self.handler.handle_event(event);
                }
                if self.stopped.load(Ordering::Acquire) {
                    let ids: Vec<usize> = self.watches.keys().copied().collect();
                    let mut ignored = Vec::new();
                    self.cancel_and_drain(&ids, true, &mut ignored);
                    break;
                }

                let mut bytes: u32 = 0;
                let mut key: usize = 0;
                let mut overlapped: *mut OVERLAPPED = ptr::null_mut();
                // SAFETY: `self.iocp` is valid for the duration of `Server`.
                let ok = unsafe {
                    GetQueuedCompletionStatus(
                        self.iocp.raw(),
                        &mut bytes,
                        &mut key,
                        &mut overlapped,
                        INFINITE,
                    )
                };
                let status_err = (ok == 0).then(std::io::Error::last_os_error);

                if overlapped.is_null() {
                    if ok == 0 {
                        // Unexpected IOCP wait error; drain any active watches via Drop and exit.
                        break;
                    }
                    // `WAKE_KEY`: loop back to drain `self.rx`.
                    continue;
                }

                self.handle_completion(key, bytes, status_err, &mut pending_events);
                for event in pending_events.drain(..) {
                    if self.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    self.handler.handle_event(event);
                }
            }
        }

        fn remove_watch_entry(&mut self, id: usize) -> Option<ActiveWatch> {
            let watch = self.watches.remove(&id)?;
            if self.by_path.get(&watch.path) == Some(&id) {
                self.by_path.remove(&watch.path);
            }
            Some(watch)
        }

        fn allocate_id(&mut self) -> usize {
            loop {
                let id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1);
                if id != WAKE_KEY && !self.watches.contains_key(&id) {
                    return id;
                }
            }
        }

        fn add_watch(
            &mut self,
            path: PathBuf,
            recursive: bool,
            deferred: &mut Vec<notify::Result<Event>>,
        ) -> notify::Result<()> {
            let meta = std::fs::metadata(&path)
                .map_err(|err| notify::Error::io(err).add_path(path.clone()))?;
            let (dir, file_filter) = if meta.is_dir() {
                (path.clone(), None)
            } else if meta.is_file() {
                let parent = path
                    .parent()
                    .ok_or_else(|| {
                        notify::Error::generic("Watched file has no parent directory")
                            .add_path(path.clone())
                    })?
                    .to_path_buf();
                (parent, Some(path.clone()))
            } else {
                return Err(notify::Error::generic(
                    "Input watch path is neither a file nor a directory.",
                )
                .add_path(path));
            };

            if let Some(old_id) = self.by_path.remove(&path) {
                self.cancel_and_drain(&[old_id], false, deferred);
            }

            let encoded: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
            // SAFETY: `encoded` is NUL-terminated UTF-16; opens an overlapped directory handle
            // with full share flags so deleting, renaming, or modifying watched files is never blocked.
            let raw = unsafe {
                CreateFileW(
                    encoded.as_ptr(),
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                    ptr::null_mut(),
                )
            };
            if raw == INVALID_HANDLE_VALUE || raw.is_null() {
                return Err(notify::Error::io(std::io::Error::last_os_error()).add_path(path));
            }
            // SAFETY: `raw` is a valid, exclusively owned handle from `CreateFileW`.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };

            let id = self.allocate_id();
            // SAFETY: Both `handle` and `self.iocp` are valid open handles.
            let assoc = unsafe {
                CreateIoCompletionPort(handle.as_raw_handle().cast(), self.iocp.raw(), id, 0)
            };
            if assoc.is_null() {
                return Err(notify::Error::io(std::io::Error::last_os_error()).add_path(path));
            }

            // SAFETY: `OVERLAPPED` is POD and valid zero-initialized.
            let overlapped = unsafe { std::mem::zeroed::<OVERLAPPED>() };
            let io = Box::into_raw(Box::new(OverlappedBuf {
                overlapped,
                buffer: [0u32; BUF_U32_LEN],
            }));
            let mut watch = ActiveWatch {
                path: path.clone(),
                dir,
                file_filter,
                recursive,
                handle,
                io,
                in_flight: false,
                stopping: false,
            };
            if let Err(err) = start_read(&mut watch) {
                return Err(notify::Error::io(err).add_path(path));
            }
            self.watches.insert(id, watch);
            self.by_path.insert(path, id);
            Ok(())
        }

        fn remove_watch(
            &mut self,
            path: &Path,
            deferred: &mut Vec<notify::Result<Event>>,
        ) -> notify::Result<()> {
            let Some(id) = self.by_path.remove(path) else {
                return Err(notify::Error::watch_not_found());
            };
            self.cancel_and_drain(&[id], false, deferred);
            Ok(())
        }

        fn cancel_and_drain(
            &mut self,
            ids: &[usize],
            stopping_all: bool,
            deferred: &mut Vec<notify::Result<Event>>,
        ) {
            let mut pending_stop = HashSet::new();
            for &id in ids {
                let Some(watch) = self.watches.get_mut(&id) else {
                    continue;
                };
                watch.stopping = true;
                if watch.in_flight {
                    // SAFETY: `watch.handle` is still open and `watch.io` remains pinned at a
                    // stable heap address until its IOCP completion packet is dequeued below.
                    let _ = unsafe {
                        CancelIoEx(
                            watch.handle.as_raw_handle().cast(),
                            &raw const (*watch.io).overlapped,
                        )
                    };
                    pending_stop.insert(id);
                } else {
                    self.remove_watch_entry(id);
                }
            }

            while !pending_stop.is_empty() {
                let mut bytes: u32 = 0;
                let mut key: usize = 0;
                let mut overlapped: *mut OVERLAPPED = ptr::null_mut();
                // SAFETY: `self.iocp` is valid for the duration of `Server`.
                let ok = unsafe {
                    GetQueuedCompletionStatus(
                        self.iocp.raw(),
                        &mut bytes,
                        &mut key,
                        &mut overlapped,
                        INFINITE,
                    )
                };
                let status_err = (ok == 0).then(std::io::Error::last_os_error);

                if overlapped.is_null() {
                    if ok == 0 {
                        break;
                    }
                    // `WAKE_KEY` consumed while draining; `run()` always drains `self.rx`
                    // before waiting again.
                    continue;
                }

                if pending_stop.remove(&key) {
                    if let Some(mut watch) = self.remove_watch_entry(key) {
                        watch.in_flight = false;
                        // Dropping `watch` now frees `io` and closes `dir_handle` strictly
                        // after the kernel finished with the overlapped I/O.
                        drop(watch);
                    }
                } else if !stopping_all {
                    self.handle_completion(key, bytes, status_err, deferred);
                }
            }
        }

        fn handle_completion(
            &mut self,
            id: usize,
            bytes: u32,
            status_err: Option<std::io::Error>,
            out: &mut Vec<notify::Result<Event>>,
        ) {
            let Some(watch) = self.watches.get_mut(&id) else {
                return;
            };
            watch.in_flight = false;
            if watch.stopping {
                self.remove_watch_entry(id);
                return;
            }

            if let Some(io_err) = status_err {
                match io_err.raw_os_error().map(|code| code as u32) {
                    Some(ERROR_OPERATION_ABORTED) => {
                        self.remove_watch_entry(id);
                        return;
                    }
                    Some(ERROR_NOTIFY_ENUM_DIR) => {
                        out.push(Ok(Event::new(EventKind::Other)
                            .set_flag(Flag::Rescan)
                            .add_path(watch.path.clone())));
                    }
                    Some(ERROR_ACCESS_DENIED) => {
                        let vanished = !watch.dir.exists();
                        let path = watch.path.clone();
                        self.remove_watch_entry(id);
                        if !vanished {
                            out.push(Err(notify::Error::io(io_err).add_path(path)));
                        }
                        return;
                    }
                    _ => {
                        let path = watch.path.clone();
                        self.remove_watch_entry(id);
                        out.push(Err(notify::Error::io(io_err).add_path(path)));
                        return;
                    }
                }
            } else {
                parse_notifications(watch, bytes, out);
            }

            // Re-arm before delivering callbacks so events occurring while the callback
            // runs are buffered by the kernel.
            if let Err(err) = start_read(watch) {
                let vanished = err.raw_os_error().map(|code| code as u32)
                    == Some(ERROR_ACCESS_DENIED)
                    && !watch.dir.exists();
                let path = watch.path.clone();
                self.remove_watch_entry(id);
                if !vanished {
                    out.push(Err(notify::Error::io(err).add_path(path)));
                }
            }
        }
    }

    fn normalize_path(path: &Path) -> notify::Result<PathBuf> {
        if path.is_absolute() {
            Ok(path.to_path_buf())
        } else {
            Ok(std::env::current_dir()
                .map_err(notify::Error::io)?
                .join(path))
        }
    }

    fn start_read(watch: &mut ActiveWatch) -> std::io::Result<()> {
        debug_assert!(!watch.in_flight);
        debug_assert!(!watch.stopping);
        // SAFETY: `watch.in_flight == false`, so no kernel I/O accesses `watch.io`.
        let (overlapped_ptr, buf_ptr) = unsafe {
            let ov = &raw mut (*watch.io).overlapped;
            ptr::write(ov, std::mem::zeroed());
            (ov, (&raw mut (*watch.io).buffer).cast::<u32>())
        };
        let monitor_subdir = i32::from(watch.file_filter.is_none() && watch.recursive);
        let mut ignored_bytes: u32 = 0;
        // SAFETY: `watch.handle` is an open overlapped directory handle bound to the
        // worker's IOCP; `overlapped_ptr` and `buf_ptr` stay valid until completion.
        let ok = unsafe {
            ReadDirectoryChangesW(
                watch.handle.as_raw_handle().cast(),
                buf_ptr.cast(),
                (BUF_U32_LEN * std::mem::size_of::<u32>()) as u32,
                monitor_subdir,
                NOTIFY_FLAGS,
                &mut ignored_bytes,
                overlapped_ptr,
                None,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        watch.in_flight = true;
        Ok(())
    }

    fn parse_notifications(watch: &ActiveWatch, bytes: u32, out: &mut Vec<notify::Result<Event>>) {
        debug_assert!(!watch.in_flight);
        if bytes == 0 {
            out.push(Ok(Event::new(EventKind::Other)
                .set_flag(Flag::Rescan)
                .add_path(watch.path.clone())));
            return;
        }
        let max_bytes = BUF_U32_LEN * std::mem::size_of::<u32>();
        let len = (bytes as usize).min(max_bytes);
        // SAFETY: `watch.in_flight == false`, so `(*watch.io).buffer` is exclusively
        // readable by this thread for `len <= max_bytes` bytes.
        let buf = unsafe {
            std::slice::from_raw_parts((&raw const (*watch.io).buffer).cast::<u8>(), len)
        };
        parse_notify_buffer(&watch.dir, watch.file_filter.as_deref(), buf, out);
    }

    pub(super) fn parse_notify_buffer(
        dir: &Path,
        file_filter: Option<&Path>,
        buf: &[u8],
        out: &mut Vec<notify::Result<Event>>,
    ) {
        const HEADER_LEN: usize = 12;
        const _: () = assert!(std::mem::offset_of!(FILE_NOTIFY_INFORMATION, NextEntryOffset) == 0);
        const _: () = assert!(std::mem::offset_of!(FILE_NOTIFY_INFORMATION, Action) == 4);
        const _: () = assert!(std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileNameLength) == 8);
        const _: () =
            assert!(std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName) == HEADER_LEN);

        let mut offset = 0usize;
        while let Some(header) = buf.get(offset..).and_then(|tail| tail.get(..HEADER_LEN)) {
            let next_entry_offset =
                u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
            let action = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            let name_bytes =
                u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
            let Some(name_slice) = buf
                .get(offset + HEADER_LEN..)
                .and_then(|tail| tail.get(..name_bytes))
            else {
                break;
            };
            if !name_bytes.is_multiple_of(2) {
                break;
            }
            let utf16: Vec<u16> = name_slice
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let path = dir.join(OsString::from_wide(&utf16));
            let skip = file_filter.is_some_and(|target| target != path);
            if !skip && let Some(kind) = event_kind_for_action(action) {
                out.push(Ok(Event::new(kind).add_path(path)));
            }
            if next_entry_offset == 0 {
                break;
            }
            let Some(next) = offset.checked_add(next_entry_offset as usize) else {
                break;
            };
            if next <= offset {
                break;
            }
            offset = next;
        }
    }

    fn event_kind_for_action(action: u32) -> Option<EventKind> {
        match action {
            FILE_ACTION_ADDED => Some(EventKind::Create(CreateKind::Any)),
            FILE_ACTION_REMOVED => Some(EventKind::Remove(RemoveKind::Any)),
            FILE_ACTION_MODIFIED => Some(EventKind::Modify(ModifyKind::Any)),
            FILE_ACTION_RENAMED_OLD_NAME => {
                Some(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
            }
            FILE_ACTION_RENAMED_NEW_NAME => {
                Some(EventKind::Modify(ModifyKind::Name(RenameMode::To)))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::mpsc,
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result};
    use notify::{Event, EventKind, RecursiveMode};

    use super::DirWatcher;

    fn wait_for_path(rx: &mpsc::Receiver<notify::Result<Event>>, expected: &Path) -> Result<Event> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            anyhow::ensure!(
                !remaining.is_zero(),
                "timed out waiting for event on {}",
                expected.display()
            );
            let event = rx
                .recv_timeout(remaining)
                .with_context(|| format!("waiting for event on {}", expected.display()))??;
            if event.paths.iter().any(|path| path == expected)
                && !matches!(event.kind, EventKind::Access(_))
            {
                return Ok(event);
            }
        }
    }

    #[test]
    fn dir_watcher_reports_file_changes_and_unwatch_releases_directory() -> Result<()> {
        let root = tempfile::tempdir()?;
        let root_canon =
            river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(root.path())?);
        let sub_a = root_canon.join("a");
        let sub_b = root_canon.join("b");
        fs_err::create_dir_all(&sub_a)?;
        fs_err::create_dir_all(&sub_b)?;

        let (tx, rx) = mpsc::channel();
        let mut watcher = DirWatcher::new(move |event| {
            let _ = tx.send(event);
        })?;
        watcher.watch(&sub_a, RecursiveMode::NonRecursive)?;
        watcher.watch(&sub_b, RecursiveMode::NonRecursive)?;

        let file_a = sub_a.join("doc.md");
        fs_err::write(&file_a, "v1")?;
        wait_for_path(&rx, &file_a)?;

        // Unwatching `sub_a` must release its OS directory handle synchronously so
        // removing `sub_a` immediately succeeds on Windows while `sub_b` stays live.
        watcher.unwatch(&sub_a)?;
        fs_err::remove_file(&file_a)?;
        fs_err::remove_dir(&sub_a)?;

        let file_b = sub_b.join("other.md");
        fs_err::write(&file_b, "v2")?;
        wait_for_path(&rx, &file_b)?;

        drop(watcher);
        fs_err::remove_dir_all(&sub_b)?;
        Ok(())
    }

    #[test]
    fn dir_watcher_teardown_racing_with_directory_removal_never_deadlocks() -> Result<()> {
        for index in 0..40 {
            let dir = tempfile::tempdir()?;
            let file = dir.path().join("watched.md");
            fs_err::write(&file, format!("initial-{index}"))?;

            let mut watcher = DirWatcher::new(|_event| {})?;
            watcher.watch(dir.path(), RecursiveMode::NonRecursive)?;

            // Trigger a real filesystem change immediately before dropping the
            // watcher so an in-flight completion races with teardown, then drop
            // `dir` (which runs `remove_dir_all` / synchronous directory enumeration).
            fs_err::write(&file, format!("updated-{index}"))?;
            drop(watcher);
            fs_err::remove_dir_all(dir.path())?;
            drop(dir);
        }
        Ok(())
    }

    #[test]
    fn dir_watcher_rewatching_same_path_replaces_old_watch_without_leaking_handle() -> Result<()> {
        let root = tempfile::tempdir()?;
        let sub =
            river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(root.path())?)
                .join("re-watched");
        fs_err::create_dir_all(&sub)?;

        let (tx, rx) = mpsc::channel();
        let mut watcher = DirWatcher::new(move |event| {
            let _ = tx.send(event);
        })?;
        watcher.watch(&sub, RecursiveMode::NonRecursive)?;
        watcher.watch(&sub, RecursiveMode::NonRecursive)?;

        let file = sub.join("note.md");
        fs_err::write(&file, "hello")?;
        wait_for_path(&rx, &file)?;

        watcher.unwatch(&sub)?;
        fs_err::remove_file(&file)?;
        fs_err::remove_dir(&sub)?;
        Ok(())
    }

    #[test]
    fn dir_watcher_missing_path_preserves_not_found_and_unknown_unwatch_fails() -> Result<()> {
        let root = tempfile::tempdir()?;
        let missing = root.path().join("does-not-exist");
        let existing = root.path().join("exists");
        fs_err::create_dir_all(&existing)?;

        let mut watcher = DirWatcher::new(|_event| {})?;
        let watch_err = watcher
            .watch(&missing, RecursiveMode::NonRecursive)
            .expect_err("watching a missing path must fail");
        #[cfg(windows)]
        assert!(
            matches!(
                watch_err.kind,
                notify::ErrorKind::Io(ref io) if io.kind() == std::io::ErrorKind::NotFound
            ),
            "expected Io(NotFound), got {watch_err:?}"
        );
        #[cfg(not(windows))]
        assert!(
            matches!(
                watch_err.kind,
                notify::ErrorKind::PathNotFound | notify::ErrorKind::Io(_)
            ),
            "expected PathNotFound/Io, got {watch_err:?}"
        );

        let unwatch_err = watcher
            .unwatch(&existing)
            .expect_err("unwatching an unwatched path must fail");
        assert!(
            matches!(unwatch_err.kind, notify::ErrorKind::WatchNotFound),
            "expected WatchNotFound, got {unwatch_err:?}"
        );
        Ok(())
    }

    #[test]
    fn dir_watcher_single_file_watch_filters_sibling_edits() -> Result<()> {
        let root = tempfile::tempdir()?;
        let base =
            river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(root.path())?);
        let target = base.join("target.md");
        let sibling = base.join("sibling.md");
        fs_err::write(&target, "initial")?;
        fs_err::write(&sibling, "initial")?;

        let (tx, rx) = mpsc::channel();
        let mut watcher = DirWatcher::new(move |event| {
            let _ = tx.send(event);
        })?;
        watcher.watch(&target, RecursiveMode::NonRecursive)?;

        fs_err::write(&sibling, "sibling-edit")?;
        fs_err::write(&target, "target-edit")?;
        let seen = wait_for_path(&rx, &target)?;
        assert!(seen.paths.iter().all(|path| path == &target), "{seen:?}");

        drop(watcher);
        for extra in rx.try_iter().flatten() {
            assert!(
                !extra.paths.iter().any(|path| path == &sibling),
                "single-file watch must not report sibling edits: {extra:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn dir_watcher_recursive_mode_reports_nested_changes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let base =
            river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(root.path())?);
        let nested = base.join("nested").join("deep");
        fs_err::create_dir_all(&nested)?;

        let (tx, rx) = mpsc::channel();
        let mut watcher = DirWatcher::new(move |event| {
            let _ = tx.send(event);
        })?;
        watcher.watch(&base, RecursiveMode::Recursive)?;

        let file = nested.join("leaf.md");
        fs_err::write(&file, "nested-content")?;
        wait_for_path(&rx, &file)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn dir_watcher_self_drop_from_callback_does_not_deadlock() -> Result<()> {
        use std::sync::Arc;

        use parking_lot::Mutex;

        struct DropSignal(Option<mpsc::Sender<()>>);
        impl Drop for DropSignal {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }

        let root = tempfile::tempdir()?;
        let base =
            river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(root.path())?);
        let slot: Arc<Mutex<Option<DirWatcher>>> = Arc::new(Mutex::new(None));
        let cb_slot = Arc::clone(&slot);
        let (done_tx, done_rx) = mpsc::channel();
        let signal = DropSignal(Some(done_tx));

        let mut watcher = DirWatcher::new(move |_event| {
            let _keep_signal = &signal;
            // Dropping the watcher from inside its own callback must not self-join deadlock.
            let taken = cb_slot.lock().take();
            drop(taken);
        })?;
        watcher.watch(&base, RecursiveMode::NonRecursive)?;
        *slot.lock() = Some(watcher);

        fs_err::write(base.join("trigger.md"), "go")?;
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .context("worker thread did not exit cleanly after self-drop in callback")?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn parse_notify_buffer_handles_malformed_and_boundary_inputs() {
        use std::path::PathBuf;

        use windows_sys::Win32::Storage::FileSystem::FILE_ACTION_ADDED;

        let dir = PathBuf::from(r"C:\watch");
        let mut events = Vec::new();

        // Truncated header (< 12 bytes) emits nothing.
        super::windows::parse_notify_buffer(&dir, None, &[0u8; 11], &mut events);
        assert!(events.is_empty());

        // FileNameLength extending past buffer end emits nothing.
        let mut past_end = Vec::new();
        past_end.extend_from_slice(&0u32.to_le_bytes());
        past_end.extend_from_slice(&FILE_ACTION_ADDED.to_le_bytes());
        past_end.extend_from_slice(&100u32.to_le_bytes());
        past_end.extend_from_slice(&(b'x' as u16).to_le_bytes());
        super::windows::parse_notify_buffer(&dir, None, &past_end, &mut events);
        assert!(events.is_empty());

        // Odd FileNameLength (not valid UTF-16 byte length) emits nothing.
        let mut odd_len = Vec::new();
        odd_len.extend_from_slice(&0u32.to_le_bytes());
        odd_len.extend_from_slice(&FILE_ACTION_ADDED.to_le_bytes());
        odd_len.extend_from_slice(&3u32.to_le_bytes());
        odd_len.extend_from_slice(&[b'a', 0, b'b']);
        super::windows::parse_notify_buffer(&dir, None, &odd_len, &mut events);
        assert!(events.is_empty());

        // Unknown action code is ignored while still advancing cleanly, and
        // NextEntryOffset pointing past buffer end terminates without panicking.
        let mut unknown_and_oob = Vec::new();
        unknown_and_oob.extend_from_slice(&u32::MAX.to_le_bytes());
        unknown_and_oob.extend_from_slice(&999u32.to_le_bytes());
        unknown_and_oob.extend_from_slice(&2u32.to_le_bytes());
        unknown_and_oob.extend_from_slice(&(b'z' as u16).to_le_bytes());
        super::windows::parse_notify_buffer(&dir, None, &unknown_and_oob, &mut events);
        assert!(events.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn parse_notify_buffer_handles_short_one_char_entries_and_chained_records() {
        use std::path::PathBuf;

        use notify::event::{CreateKind, ModifyKind, RenameMode};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ACTION_ADDED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
        };

        let dir = PathBuf::from(r"C:\watch");
        // Single-char UTF-16 filename ("a") produces a 14-byte record (< 16-byte struct size).
        let mut short_buf = Vec::new();
        short_buf.extend_from_slice(&0u32.to_le_bytes());
        short_buf.extend_from_slice(&FILE_ACTION_ADDED.to_le_bytes());
        short_buf.extend_from_slice(&2u32.to_le_bytes());
        short_buf.extend_from_slice(&(b'a' as u16).to_le_bytes());
        assert_eq!(short_buf.len(), 14);

        let mut events = Vec::new();
        super::windows::parse_notify_buffer(&dir, None, &short_buf, &mut events);
        assert_eq!(events.len(), 1);
        let ev = events.pop().unwrap().unwrap();
        assert_eq!(ev.kind, EventKind::Create(CreateKind::Any));
        assert_eq!(ev.paths, vec![dir.join("a")]);

        // Two chained rename records (old -> new), with file_filter keeping only the second.
        let mut chained = Vec::new();
        let old_utf16: Vec<u16> = "old.md".encode_utf16().collect();
        let first_len = 12 + old_utf16.len() * 2;
        let padded_next = (first_len + 3) & !3;
        chained.extend_from_slice(&(padded_next as u32).to_le_bytes());
        chained.extend_from_slice(&FILE_ACTION_RENAMED_OLD_NAME.to_le_bytes());
        chained.extend_from_slice(&((old_utf16.len() * 2) as u32).to_le_bytes());
        for u in &old_utf16 {
            chained.extend_from_slice(&u.to_le_bytes());
        }
        chained.resize(padded_next, 0);

        let new_utf16: Vec<u16> = "new.md".encode_utf16().collect();
        chained.extend_from_slice(&0u32.to_le_bytes());
        chained.extend_from_slice(&FILE_ACTION_RENAMED_NEW_NAME.to_le_bytes());
        chained.extend_from_slice(&((new_utf16.len() * 2) as u32).to_le_bytes());
        for u in &new_utf16 {
            chained.extend_from_slice(&u.to_le_bytes());
        }

        let target = dir.join("new.md");
        super::windows::parse_notify_buffer(&dir, Some(&target), &chained, &mut events);
        assert_eq!(events.len(), 1);
        let ev = events.pop().unwrap().unwrap();
        assert_eq!(ev.kind, EventKind::Modify(ModifyKind::Name(RenameMode::To)));
        assert_eq!(ev.paths, vec![target]);

        // Without filter, both rename events are emitted in order.
        super::windows::parse_notify_buffer(&dir, None, &chained, &mut events);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0].as_ref().unwrap().kind,
            EventKind::Modify(ModifyKind::Name(RenameMode::From))
        );
        assert_eq!(
            events[1].as_ref().unwrap().kind,
            EventKind::Modify(ModifyKind::Name(RenameMode::To))
        );
    }
}
