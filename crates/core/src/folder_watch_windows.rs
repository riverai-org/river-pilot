//! Windows folder watcher backed by `notify::RecommendedWatcher`
//! (`ReadDirectoryChangesW`, `RecursiveMode::NonRecursive`).

#[cfg(test)]
use std::sync::Arc;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;

type FolderId = (u64, u64);

pub(crate) struct FolderWatch {
    watcher: Mutex<RecommendedWatcher>,
    watched: Mutex<BTreeSet<PathBuf>>,
    #[cfg(test)]
    handed: Arc<std::sync::atomic::AtomicU64>,
}

impl FolderWatch {
    pub(crate) fn start(
        mut handler: impl FnMut(notify::Result<notify::Event>) + Send + 'static,
    ) -> std::io::Result<Self> {
        #[cfg(test)]
        let handed = Arc::new(std::sync::atomic::AtomicU64::new(0));
        #[cfg(test)]
        let handed_cb = Arc::clone(&handed);
        let watcher = notify::recommended_watcher(move |event| {
            #[cfg(test)]
            handed_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            handler(event);
        })
        .map_err(std::io::Error::other)?;
        Ok(Self {
            watcher: Mutex::new(watcher),
            watched: Mutex::new(BTreeSet::new()),
            #[cfg(test)]
            handed,
        })
    }

    pub(crate) fn add(&self, folder: &Path) -> std::io::Result<FolderId> {
        // Preserve the real OS error kind (`PermissionDenied` vs `NotFound`) so
        // `Follower` caches lasting permission refusals instead of spin-looping.
        let id = crate::config::windows_file_id_io(folder, true)?;
        let mut watcher = self.watcher.lock();
        let mut watched = self.watched.lock();
        if watched.remove(folder) {
            let _ = watcher.unwatch(folder);
        }
        watcher
            .watch(folder, RecursiveMode::NonRecursive)
            .map_err(notify_error_to_io)?;
        // Re-verify folder identity after `watch()` closes the TOCTOU window
        // where `folder` could be swapped between `windows_file_id_io` and `watch`.
        match crate::config::windows_file_id_io(folder, true) {
            Ok(after) if after == id => {
                watched.insert(folder.to_path_buf());
                Ok(id)
            }
            Ok(_) => {
                let _ = watcher.unwatch(folder);
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "folder changed while installing watch: {}",
                        folder.display()
                    ),
                ))
            }
            Err(err) => {
                let _ = watcher.unwatch(folder);
                Err(err)
            }
        }
    }

    pub(crate) fn remove(&self, folder: &Path) {
        let mut watcher = self.watcher.lock();
        let mut watched = self.watched.lock();
        if watched.remove(folder) {
            let _ = watcher.unwatch(folder);
        }
    }

    pub(crate) fn holds(&self, folder: &Path) -> bool {
        self.watched.lock().contains(folder)
    }

    #[cfg(test)]
    pub(crate) fn drain(&self) -> u64 {
        std::thread::sleep(std::time::Duration::from_millis(25));
        self.handed.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn handed(&self) -> u64 {
        self.handed.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn when_asked(&self) -> impl FnOnce() + Send + use<> {
        || {}
    }
}

fn notify_error_to_io(error: notify::Error) -> std::io::Error {
    match error.kind {
        notify::ErrorKind::Io(io_err) => io_err,
        notify::ErrorKind::PathNotFound => {
            std::io::Error::new(std::io::ErrorKind::NotFound, error.to_string())
        }
        _ => std::io::Error::other(error),
    }
}
