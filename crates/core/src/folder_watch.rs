//! Watches folders one at a time (`FolderWatch`), each through a handle of
//! its own on the folder itself, never anything below it, and knows which
//! folder each watch holds: what the system's own handle on it is, never
//! what its path leads to before or after. On macOS through kqueue: the
//! folders that hold no settings file (`crate::config::WatchFor::Names`), as
//! FSEvents, notify's backend there, delivers everything below a folder it
//! watches and leaves the filtering to the process, which costs a share of a
//! core whenever anything below is busy. On Linux through inotify: every
//! folder, as inotify watches a folder alone, and reports what is written in
//! the files in it.
//!
//! Each backend reports, as notify does: an entry made, removed or renamed
//! in a folder, its own permissions, owner or attributes changed, and the
//! folder itself removed or renamed, under the path it was watched at; and
//! events the system had to drop, as notify's `Rescan`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a folder is: its device and inode (`crate::config::FolderId`).
type FolderId = (u64, u64);

/// The handler a watch hands its events to.
type Handler = dyn FnMut(notify::Result<notify::Event>) + Send;

/// Folders watched one at a time, on a thread of their own (`folder_watch`'s
/// module comment). Dropped, it stops that thread and gives up every watch.
pub(crate) struct FolderWatch {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The watches a backend holds, each with the paths that claim it. inotify
/// gives a folder it watches already, asked for under another path (a link
/// to it for a moment, a bind mount), the watch it has: one watch, two
/// claims. A watch is given up only with its last claim, and one the system
/// ends takes every claim on it. kqueue gives each folder watched a
/// descriptor and a token of its own, so there each watch has one claim.
pub(crate) struct Claims<K, W> {
    /// Each watch, by its key, with what holds it and the paths claiming it.
    watches: HashMap<K, (W, BTreeSet<PathBuf>)>,
    /// The watch each path claims.
    paths: BTreeMap<PathBuf, K>,
}

impl<K: Copy + Eq + std::hash::Hash, W> Claims<K, W> {
    pub(crate) fn new() -> Self {
        Self {
            watches: HashMap::new(),
            paths: BTreeMap::new(),
        }
    }

    /// Has `path`, which claims no watch, claim the watch `key`, held by
    /// `watch` when it is a new one.
    pub(crate) fn claim(&mut self, path: &Path, key: K, watch: W) {
        self.paths.insert(path.to_path_buf(), key);
        self.watches
            .entry(key)
            .or_insert_with(|| (watch, BTreeSet::new()))
            .1
            .insert(path.to_path_buf());
    }

    /// Takes back `path`'s claim. Returns the watch it claimed when no claim
    /// is left on it, to give up.
    pub(crate) fn release(&mut self, path: &Path) -> Option<(K, W)> {
        let key = self.paths.remove(path)?;
        let (_, claims) = self.watches.get_mut(&key)?;
        claims.remove(path);
        if !claims.is_empty() {
            return None;
        }
        self.watches.remove(&key).map(|(watch, _)| (key, watch))
    }

    /// The system ended the watch `key`: every claim on it goes. Returns the
    /// paths that claimed it. inotify's alone: a kqueue watch whose folder is
    /// deleted or whose volume goes (`NOTE_DELETE`, `NOTE_REVOKE`) is reported
    /// removed, and the watcher gives it up, claim by claim, on its next pass.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn end(&mut self, key: K) -> Vec<PathBuf> {
        let Some((_, claims)) = self.watches.remove(&key) else {
            return Vec::new();
        };
        for path in &claims {
            self.paths.remove(path);
        }
        claims.into_iter().collect()
    }

    /// The paths claiming the watch `key`.
    pub(crate) fn paths(&self, key: K) -> Vec<PathBuf> {
        self.watches
            .get(&key)
            .map(|(_, claims)| claims.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The watch `path` claims.
    pub(crate) fn key(&self, path: &Path) -> Option<K> {
        self.paths.get(path).copied()
    }

    /// Every watch held, by its key.
    #[cfg(test)]
    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.watches.keys()
    }

    /// Every path claiming a watch, with its watch.
    #[cfg(test)]
    pub(crate) fn claims(&self) -> impl Iterator<Item = (&PathBuf, &K)> {
        self.paths.iter()
    }
}

/// What the watch and its thread hold of the folders watched.
struct Folders {
    /// Each folder watched, by what the system calls its watch, with the
    /// paths that claim it (`Claims`).
    claims: Claims<Key, Watched>,
    /// The watch is dropped: its thread ends.
    stopped: bool,
    /// Barriers asked for (`FolderWatch::drain`), and those answered.
    #[cfg(test)]
    barriers: (u64, u64),
    /// Events handed over, and how many had been when the last barrier was
    /// answered.
    #[cfg(test)]
    handed: (u64, u64),
}

impl FolderWatch {
    /// Starts the thread that hands `handler` each event of the folders this
    /// watches (`folder_watch`'s module comment).
    pub(crate) fn start(
        handler: impl FnMut(notify::Result<notify::Event>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::new()?);
        let worker = shared.clone();
        let mut handler: Box<Handler> = Box::new(handler);
        let thread = std::thread::Builder::new()
            .name("river-pilot-config-folders".into())
            .spawn(move || worker.run(&mut *handler))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Watches `folder` in place of any watch already at its path, and
    /// returns what the watch holds: the folder its path led to when the
    /// system's handle on it was opened, whatever it leads to by now.
    pub(crate) fn add(&self, folder: &Path) -> std::io::Result<FolderId> {
        let mut folders = self.shared.folders.lock();
        if let Some((key, old)) = folders.claims.release(folder) {
            self.shared.forget(key, old);
        }
        let (key, watched, id) = self.shared.watch(folder)?;
        folders.claims.claim(folder, key, watched);
        Ok(id)
    }

    /// Stops watching `folder`: its watch is given up once nothing else
    /// claims it (`Claims`).
    pub(crate) fn remove(&self, folder: &Path) {
        let mut folders = self.shared.folders.lock();
        if let Some((key, old)) = folders.claims.release(folder) {
            self.shared.forget(key, old);
        }
    }

    /// Whether it holds a watch for `folder`.
    pub(crate) fn holds(&self, folder: &Path) -> bool {
        self.shared.folders.lock().claims.key(folder).is_some()
    }

    /// Returns once the thread has handed over every event the system had
    /// queued for these watches before the call: how many events it had
    /// handed over by then.
    #[cfg(test)]
    pub(crate) fn drain(&self) -> u64 {
        drain(&self.shared)
    }

    /// What asks for a barrier as `drain` does, without the watch, so a test
    /// can ask for one while another is waiting.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn drainer(&self) -> impl Fn() -> u64 + Send + use<> {
        let shared = self.shared.clone();
        move || drain(&shared)
    }

    /// How many events the thread has handed over.
    #[cfg(test)]
    pub(crate) fn handed(&self) -> u64 {
        self.shared.folders.lock().handed.0
    }

    /// On Linux: the watches inotify holds for this watch, as the kernel
    /// lists them (`/proc/self/fdinfo`), the watches claimed, and the paths
    /// claiming them.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn held(&self) -> (BTreeSet<i32>, BTreeSet<i32>, BTreeSet<PathBuf>) {
        let folders = self.shared.folders.lock();
        (
            self.shared.kernel_watches(),
            folders.claims.keys().copied().collect(),
            folders
                .claims
                .claims()
                .map(|(path, _)| path.clone())
                .collect(),
        )
    }

    /// What waits, without the watch, until a barrier is asked for after
    /// now (`drain`).
    #[cfg(test)]
    pub(crate) fn when_asked(&self) -> impl FnOnce() + Send + use<> {
        let shared = self.shared.clone();
        let now = shared.folders.lock().barriers.0;
        move || {
            let mut folders = shared.folders.lock();
            while folders.barriers.0 <= now {
                shared.drained.wait(&mut folders);
            }
        }
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        self.shared.folders.lock().stopped = true;
        // Woken, the thread ends; the watches go with the last hold on what
        // it shares, once it has.
        if self.shared.wake().is_ok()
            && let Some(thread) = self.thread.take()
        {
            thread.join().ok();
        }
    }
}

impl Folders {
    fn new() -> parking_lot::Mutex<Self> {
        parking_lot::Mutex::new(Self {
            claims: Claims::new(),
            stopped: false,
            #[cfg(test)]
            barriers: (0, 0),
            #[cfg(test)]
            handed: (0, 0),
        })
    }
}

/// `FolderWatch::drain`.
#[cfg(test)]
fn drain(shared: &Shared) -> u64 {
    let mut folders = shared.folders.lock();
    folders.barriers.0 += 1;
    let asked = folders.barriers.0;
    shared.drained.notify_all();
    if shared.wake().is_err() {
        return folders.handed.1;
    }
    while folders.barriers.1 < asked && !folders.stopped {
        shared.drained.wait(&mut folders);
    }
    folders.handed.1
}

/// How many barriers were asked for (`FolderWatch::drain`), as the thread
/// is about to read every event queued; none outside a test.
type Asked = u64;

/// The barriers asked for by now (`Asked`).
#[cfg(test)]
fn asked(shared: &Shared) -> Asked {
    shared.folders.lock().barriers.0
}
#[cfg(not(test))]
fn asked(_: &Shared) -> Asked {
    0
}

/// After the thread has handed over what it read: whether to stop, and, when
/// that was every event queued (`drained`), answers the barriers asked for
/// before the read: every event queued before them has been handed over.
/// One asked for since waits for the next read, which its wake starts.
#[cfg(test)]
fn read_all(shared: &Shared, drained: Option<Asked>) -> bool {
    let mut folders = shared.folders.lock();
    // The count a barrier answers is what had been handed over when it was
    // answered, never what came after.
    if let Some(asked) = drained
        && asked > folders.barriers.1
    {
        folders.barriers.1 = asked;
        folders.handed.1 = folders.handed.0;
        shared.drained.notify_all();
    }
    folders.stopped
}
#[cfg(not(test))]
fn read_all(shared: &Shared, _: Option<Asked>) -> bool {
    shared.folders.lock().stopped
}

/// The path an event reports for `folder` watched at `path`, and, with
/// `name`, an entry in it.
fn event_path(path: &Path, name: Option<&std::ffi::OsStr>) -> PathBuf {
    match name {
        Some(name) => path.join(name),
        None => path.to_path_buf(),
    }
}

#[cfg(target_os = "macos")]
mod backend {
    //! kqueue. The module's only unsafe code is its calls to `kevent`, made
    //! through libc: rustix's asks that a descriptor an event names stay
    //! open for the queue's whole life, which a folder unwatched while the
    //! queue lives does not. The system's own rule is kept instead (kqueue(2)
    //! on macOS and the BSDs): a folder's event is deleted from the queue
    //! before its descriptor closes, and closing a descriptor removes every
    //! event that names it, from every queue.

    use std::fs::File;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    use notify::event::{EventKind, MetadataKind, ModifyKind, RemoveKind, RenameMode};

    use super::{FolderId, Folders, Handler, event_path, read_all};

    /// A folder's watch: the token its events carry, never one taken before,
    /// so an event read for a folder since unwatched names no other folder.
    /// Each watch has a descriptor and a token of its own, so one claim
    /// (`Claims`).
    pub(super) type Key = usize;

    /// A folder watched: the descriptor that holds it.
    pub(super) struct Watched {
        folder: File,
    }

    /// The identifier of the queue's own event, which wakes its thread.
    const WAKE: libc::uintptr_t = 0;

    /// What a folder's descriptor reports: an entry made, removed or renamed
    /// in it, and the folder itself removed, renamed, revoked, or its
    /// permissions, owner or attributes changed.
    const FOLDER_EVENTS: u32 = libc::NOTE_WRITE
        | libc::NOTE_LINK
        | libc::NOTE_DELETE
        | libc::NOTE_RENAME
        | libc::NOTE_REVOKE
        | libc::NOTE_ATTRIB;

    /// The events the thread reads at a time.
    const READ_AT_ONCE: usize = 32;

    /// What the watch and its thread share.
    pub(super) struct Shared {
        queue: OwnedFd,
        pub(super) folders: parking_lot::Mutex<Folders>,
        /// Wakes a test waiting on a barrier.
        #[cfg(test)]
        pub(super) drained: parking_lot::Condvar,
        /// The token the next folder watched takes.
        next: std::sync::atomic::AtomicUsize,
    }

    impl Shared {
        pub(super) fn new() -> std::io::Result<Self> {
            let shared = Self {
                queue: rustix::event::kqueue::kqueue()?,
                folders: Folders::new(),
                #[cfg(test)]
                drained: parking_lot::Condvar::new(),
                next: std::sync::atomic::AtomicUsize::new(1),
            };
            shared.change(event(
                WAKE,
                libc::EVFILT_USER,
                libc::EV_ADD | libc::EV_CLEAR,
                0,
                0,
            ))?;
            Ok(shared)
        }

        /// Opens `folder` and watches it through that descriptor.
        pub(super) fn watch(&self, folder: &Path) -> std::io::Result<(Key, Watched, FolderId)> {
            let opened = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_EVTONLY | libc::O_DIRECTORY)
                .open(folder)?;
            let metadata = opened.metadata()?;
            #[cfg(test)]
            crate::config::following_step(&crate::config::Following::Opened(folder.to_path_buf()));
            let key = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.change(vnode(&opened, libc::EV_ADD | libc::EV_CLEAR, key))?;
            let watched = Watched { folder: opened };
            Ok((key, watched, (metadata.dev(), metadata.ino())))
        }

        /// Deletes a folder's event from the queue, then closes its
        /// descriptor.
        pub(super) fn forget(&self, _key: Key, old: Watched) {
            // A failure leaves no event to delete: closing the descriptor
            // deletes it too.
            self.change(vnode(&old.folder, libc::EV_DELETE, 0)).ok();
            drop(old);
        }

        /// Wakes the thread.
        pub(super) fn wake(&self) -> std::io::Result<()> {
            self.change(event(WAKE, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, 0))
        }

        /// Makes one change to the queue's events.
        fn change(&self, change: libc::kevent) -> std::io::Result<()> {
            let at_once = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: the queue is open while `self` is. `change` is one
            // event, read during the call: the wake event, which names no
            // descriptor, or a folder's, which names a descriptor its caller
            // holds open through the call: the `Watched` that owns it, kept
            // in `Folders`' claims while its event is in this queue and
            // handed to `forget`, which deletes the event before dropping it
            // (closing a descriptor deletes its events too, on macOS and the
            // BSDs). Its `udata` is a token the kernel hands back, never
            // followed. No event is read back (no list, and a count of 0),
            // and `at_once` outlives the call.
            let made = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    &raw const change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    &raw const at_once,
                )
            };
            if made == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        /// Reads up to `READ_AT_ONCE` of the queue's events into `events`,
        /// waiting for one unless `now`: how many it read.
        fn wait(
            &self,
            events: &mut [libc::kevent; READ_AT_ONCE],
            now: bool,
        ) -> std::io::Result<usize> {
            let at_once = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            let timeout = if now {
                &raw const at_once
            } else {
                std::ptr::null()
            };
            // SAFETY: the queue is open while `self` is. No change is made,
            // the kernel writes at most `READ_AT_ONCE` events into `events`,
            // which the call borrows alone, and `timeout` is null (wait for
            // one) or `at_once`, which outlives the call.
            let read = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    READ_AT_ONCE as libc::c_int,
                    timeout,
                )
            };
            usize::try_from(read).map_err(|_| std::io::Error::last_os_error())
        }

        /// Hands `handler` the events of the folders watched, until the
        /// watch is dropped.
        pub(super) fn run(&self, handler: &mut Handler) {
            let mut events = [event(0, 0, 0, 0, 0); READ_AT_ONCE];
            // Whether to read without waiting: after any read but one that
            // took every event queued.
            let mut now = true;
            loop {
                let asked = super::asked(self);
                let read = match self.wait(&mut events, now) {
                    Ok(read) => read,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        handler(Err(notify::Error::io(error)));
                        return;
                    }
                };
                let mut woken = false;
                for event in &events[..read] {
                    if event.filter != libc::EVFILT_VNODE {
                        woken = true;
                        continue;
                    }
                    // Unwatched since the event was read: no path claims it.
                    let token = event.udata as usize;
                    #[cfg(test)]
                    {
                        self.folders.lock().handed.0 += 1;
                    }
                    let paths = self.folders.lock().claims.paths(token);
                    for path in paths {
                        for kind in kinds(event.fflags) {
                            handler(Ok(
                                notify::Event::new(kind).add_path(event_path(&path, None))
                            ));
                        }
                    }
                }
                // A read that did not wait, and took fewer than it could, took
                // every event queued before it: the barriers asked for by
                // then are answered, and the next read waits. One that took
                // the thread's wake reads again first: a barrier may have
                // been asked for since the barriers were counted.
                let drained = now && read < READ_AT_ONCE && !woken;
                if read_all(self, drained.then_some(asked)) {
                    return;
                }
                now = !drained;
            }
        }
    }

    /// A kqueue event: what it watches (`ident`, through `filter`), what to
    /// do with it (`flags`), what it reports (`fflags`), and the token it
    /// hands back.
    fn event(
        ident: libc::uintptr_t,
        filter: i16,
        flags: u16,
        fflags: u32,
        token: usize,
    ) -> libc::kevent {
        libc::kevent {
            ident,
            filter,
            flags,
            fflags,
            data: 0,
            // A token, never a pointer: the event hands it back as it was.
            udata: token as *mut std::ffi::c_void,
        }
    }

    /// The event a folder's descriptor makes (`FOLDER_EVENTS`).
    fn vnode(folder: &File, flags: u16, token: usize) -> libc::kevent {
        let descriptor = libc::uintptr_t::try_from(folder.as_raw_fd()).unwrap_or_default();
        event(descriptor, libc::EVFILT_VNODE, flags, FOLDER_EVENTS, token)
    }

    /// What a folder's event reports, as notify reports it.
    fn kinds(fflags: u32) -> Vec<EventKind> {
        let mut kinds = Vec::new();
        if fflags & (libc::NOTE_WRITE | libc::NOTE_LINK) != 0 {
            kinds.push(EventKind::Modify(ModifyKind::Any));
        }
        if fflags & libc::NOTE_ATTRIB != 0 {
            kinds.push(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)));
        }
        if fflags & (libc::NOTE_DELETE | libc::NOTE_REVOKE) != 0 {
            kinds.push(EventKind::Remove(RemoveKind::Folder));
        } else if fflags & libc::NOTE_RENAME != 0 {
            kinds.push(EventKind::Modify(ModifyKind::Name(RenameMode::From)));
        }
        kinds
    }

    /// How many descriptors the process holds open for events only
    /// (`O_EVTONLY`), as this watch opens each folder's: a test counts them
    /// against the folders watched.
    #[cfg(test)]
    pub(crate) fn open_watch_descriptors() -> usize {
        let Ok(listing) = std::fs::read_dir("/dev/fd") else {
            return 0;
        };
        listing
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter(|&descriptor| {
                // SAFETY: `fcntl(F_GETFL)` only reads a descriptor's flags;
                // one not open (the listing's own, closed since) fails with
                // EBADF.
                let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
                flags != -1 && flags & libc::O_EVTONLY != 0
            })
            .count()
    }
}

#[cfg(target_os = "linux")]
mod backend {
    //! inotify, through rustix's safe calls. Each folder is opened first,
    //! with `O_PATH`, and watched through that descriptor's own path in
    //! `/proc/self/fd`, so the watch holds the folder the descriptor's
    //! identity names, whatever its path leads to meanwhile; the descriptor
    //! closes once the watch is made, which holds the folder itself. Without
    //! `/proc`, a folder is watched by its path, and counted only if that
    //! path leads to the folder opened both before and after: an ancestor
    //! swapped and swapped back in between is the one change that misses. A
    //! watch lasts until it is removed or the system ends it (`IN_IGNORED`:
    //! its folder deleted, or its file system unmounted), which is reported
    //! as the folder removed.

    use std::ffi::OsStr;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use notify::event::{
        CreateKind, DataChange, EventKind, Flag, MetadataKind, ModifyKind, RemoveKind, RenameMode,
    };
    use rustix::fs::inotify::{self, ReadFlags, WatchFlags};

    use super::{FolderId, Folders, Handler, event_path, read_all};

    /// A folder's watch: the descriptor inotify gave it. A folder watched
    /// already, asked for under another path, gets the descriptor it has
    /// (`Claims`).
    pub(super) type Key = i32;

    /// A folder watched: inotify holds it, by its descriptor.
    pub(super) struct Watched;

    /// What a folder's watch reports.
    const FOLDER_EVENTS: WatchFlags = WatchFlags::CREATE
        .union(WatchFlags::DELETE)
        .union(WatchFlags::MOVED_FROM)
        .union(WatchFlags::MOVED_TO)
        .union(WatchFlags::MODIFY)
        .union(WatchFlags::ATTRIB)
        .union(WatchFlags::DELETE_SELF)
        .union(WatchFlags::MOVE_SELF)
        .union(WatchFlags::ONLYDIR);

    /// What the watch and its thread share.
    pub(super) struct Shared {
        inotify: OwnedFd,
        /// Wakes the thread.
        waker: OwnedFd,
        pub(super) folders: parking_lot::Mutex<Folders>,
        /// Wakes a test waiting on a barrier.
        #[cfg(test)]
        pub(super) drained: parking_lot::Condvar,
    }

    impl Shared {
        pub(super) fn new() -> std::io::Result<Self> {
            Ok(Self {
                inotify: inotify::init(
                    inotify::CreateFlags::CLOEXEC | inotify::CreateFlags::NONBLOCK,
                )?,
                waker: rustix::event::eventfd(
                    0,
                    rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
                )?,
                folders: Folders::new(),
                #[cfg(test)]
                drained: parking_lot::Condvar::new(),
            })
        }

        /// Opens `folder` and watches the folder that descriptor holds.
        pub(super) fn watch(&self, folder: &Path) -> std::io::Result<(Key, Watched, FolderId)> {
            use rustix::fs::{Mode, OFlags};
            let opened = rustix::fs::open(
                folder,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let stat = rustix::fs::fstat(&opened)?;
            let id = (stat.st_dev, stat.st_ino);
            #[cfg(test)]
            crate::config::following_step(&crate::config::Following::Opened(folder.to_path_buf()));
            let held = format!("/proc/self/fd/{}", opened.as_raw_fd());
            #[cfg(test)]
            let through_proc = !super::NO_PROC.load(std::sync::atomic::Ordering::SeqCst);
            #[cfg(not(test))]
            let through_proc = true;
            let first = if through_proc {
                inotify::add_watch(&self.inotify, held.as_str(), FOLDER_EVENTS)
            } else {
                Err(rustix::io::Errno::NOENT)
            };
            let key = match first {
                Ok(key) => key,
                // No `/proc`: by its path (`backend`'s module comment).
                Err(rustix::io::Errno::NOENT) => {
                    let key = inotify::add_watch(&self.inotify, folder, FOLDER_EVENTS)?;
                    let after = rustix::fs::stat(folder).map(|stat| (stat.st_dev, stat.st_ino));
                    if after != Ok(id) {
                        inotify::remove_watch(&self.inotify, key).ok();
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "the folder there changed while it was watched",
                        ));
                    }
                    key
                }
                Err(error) => return Err(error.into()),
            };
            Ok((key, Watched, id))
        }

        /// Removes a folder's watch.
        pub(super) fn forget(&self, key: Key, _old: Watched) {
            // Ended by the system already: nothing to remove.
            inotify::remove_watch(&self.inotify, key).ok();
        }

        /// Wakes the thread.
        pub(super) fn wake(&self) -> std::io::Result<()> {
            rustix::io::write(&self.waker, &1u64.to_ne_bytes())?;
            Ok(())
        }

        /// Hands `handler` the events of the folders watched, until the
        /// watch is dropped.
        pub(super) fn run(&self, handler: &mut Handler) {
            use rustix::event::{PollFd, PollFlags};
            let mut buffer = [std::mem::MaybeUninit::<u8>::uninit(); 8192];
            loop {
                let mut ready = [
                    PollFd::new(&self.inotify, PollFlags::IN),
                    PollFd::new(&self.waker, PollFlags::IN),
                ];
                match rustix::event::poll(&mut ready, None) {
                    Ok(_) | Err(rustix::io::Errno::INTR) => {}
                    Err(error) => {
                        handler(Err(notify::Error::io(error.into())));
                        return;
                    }
                }
                #[cfg(test)]
                crate::config::following_step(&crate::config::Following::Polled);
                // Its wake read before the barriers asked for are, so a
                // barrier asked after them wakes it again.
                let mut woken = [0u8; 8];
                rustix::io::read(&self.waker, &mut woken).ok();
                let asked = super::asked(self);
                let mut drained = None;
                let mut reader = inotify::Reader::new(&self.inotify, &mut buffer);
                loop {
                    match reader.next() {
                        Ok(event) => {
                            let name = event
                                .file_name()
                                .map(|name| OsStr::from_bytes(name.to_bytes()));
                            let reported = self.report(event.wd(), event.events(), name);
                            for event in reported {
                                handler(Ok(event));
                            }
                        }
                        Err(rustix::io::Errno::INTR) => {}
                        // Every event queued is read.
                        Err(rustix::io::Errno::AGAIN) => {
                            drained = Some(asked);
                            break;
                        }
                        Err(error) => {
                            handler(Err(notify::Error::io(error.into())));
                            break;
                        }
                    }
                }
                if read_all(self, drained) {
                    return;
                }
            }
        }

        /// What one inotify event reports, as notify reports it.
        fn report(&self, key: Key, flags: ReadFlags, name: Option<&OsStr>) -> Vec<notify::Event> {
            if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                return vec![notify::Event::new(EventKind::Other).set_flag(Flag::Rescan)];
            }
            let mut folders = self.folders.lock();
            #[cfg(test)]
            {
                folders.handed.0 += 1;
            }
            // Given up since: no path claims it.
            let paths = folders.claims.paths(key);
            if paths.is_empty() {
                return Vec::new();
            }
            let folder = flags.contains(ReadFlags::ISDIR);
            let mut kinds = Vec::new();
            if flags.contains(ReadFlags::CREATE) {
                kinds.push(EventKind::Create(if folder {
                    CreateKind::Folder
                } else {
                    CreateKind::File
                }));
            }
            if flags.contains(ReadFlags::DELETE) {
                kinds.push(EventKind::Remove(if folder {
                    RemoveKind::Folder
                } else {
                    RemoveKind::File
                }));
            }
            if flags.contains(ReadFlags::MOVED_FROM) || flags.contains(ReadFlags::MOVE_SELF) {
                kinds.push(EventKind::Modify(ModifyKind::Name(RenameMode::From)));
            }
            if flags.contains(ReadFlags::MOVED_TO) {
                kinds.push(EventKind::Modify(ModifyKind::Name(RenameMode::To)));
            }
            if flags.contains(ReadFlags::MODIFY) {
                kinds.push(EventKind::Modify(ModifyKind::Data(DataChange::Any)));
            }
            if flags.contains(ReadFlags::ATTRIB) {
                kinds.push(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)));
            }
            if flags.contains(ReadFlags::DELETE_SELF) {
                kinds.push(EventKind::Remove(RemoveKind::Folder));
            }
            if flags.contains(ReadFlags::IGNORED) {
                // The system ended the watch: no path claims it any longer.
                folders.claims.end(key);
                kinds.push(EventKind::Remove(RemoveKind::Other));
            }
            let mut events = Vec::new();
            for path in paths {
                let path = event_path(&path, name);
                for kind in &kinds {
                    events.push(notify::Event::new(*kind).add_path(path.clone()));
                }
            }
            events
        }
    }

    impl Shared {
        /// The watches the kernel holds for this inotify instance, as its
        /// `fdinfo` lists them (`inotify wd:<hex>`).
        #[cfg(test)]
        pub(super) fn kernel_watches(&self) -> std::collections::BTreeSet<i32> {
            std::fs::read_to_string(format!("/proc/self/fdinfo/{}", self.inotify.as_raw_fd()))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.strip_prefix("inotify wd:"))
                .filter_map(|rest| i32::from_str_radix(rest.split_whitespace().next()?, 16).ok())
                .collect()
        }
    }

    /// How many `O_PATH` descriptors the process holds, as this watch opens
    /// each folder's while it watches it: a test holds them to none once a
    /// watch is made.
    #[cfg(test)]
    pub(crate) fn open_watch_descriptors() -> usize {
        let Ok(listing) = std::fs::read_dir("/proc/self/fdinfo") else {
            return 0;
        };
        listing
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .filter(|info| {
                info.lines()
                    .find_map(|line| line.strip_prefix("flags:"))
                    .and_then(|flags| u32::from_str_radix(flags.trim(), 8).ok())
                    .is_some_and(|flags| flags & 0o10_000_000 != 0)
            })
            .count()
    }
}

#[cfg(test)]
pub(crate) use backend::open_watch_descriptors;

/// For a test, on Linux: each folder is watched by its path, as without
/// `/proc` (`backend::Shared::watch`).
#[cfg(all(test, target_os = "linux"))]
pub(crate) static NO_PROC: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
use backend::{Key, Shared, Watched};
