//! Screenshots the user takes, offered to the window to attach to the message
//! being written. macOS saves a screenshot in its screenshot folder (the
//! `location` the Screenshot app keeps, the Desktop by default) and marks it
//! with `kMDItemIsScreenCapture`; a file that appears there with that mark,
//! written just now, is announced to every window as `EVENT` under a one-time
//! token. Only a window that has the focus takes it (`screenshots.ts`), and
//! only through `read_screenshot`, which reads nothing but a file announced.
//!
//! The folder is watched through kqueue on the folder itself, so only an
//! entry made, removed or renamed in it wakes the watch, never a change
//! below it; then its names are listed and only new ones are looked at.

use std::collections::{HashSet, VecDeque};
use std::ffi::{CString, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use objc2_foundation::{NSString, NSUserDefaults};
use parking_lot::Mutex;
use serde::Serialize;
use tauri::{Emitter, Manager};

/// What a window hears when a screenshot is taken.
pub const EVENT: &str = "river-pilot-screenshot";
/// The mark macOS gives a file the Screenshot app saved.
const MARK: &str = "com.apple.metadata:kMDItemIsScreenCapture";
/// A file older than this when it appears was not just taken (one moved in).
const FRESH: Duration = Duration::from_secs(60);
/// The largest screenshot offered.
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// How many announced screenshots wait for a window to take them.
const KEPT: usize = 8;
/// How often the watch looks again at where screenshots are saved.
const RECHECK: Duration = Duration::from_secs(30);

/// Screenshots announced and not taken yet, newest last, by token.
#[derive(Default)]
pub struct Screenshots(Mutex<VecDeque<(String, PathBuf)>>);

impl Screenshots {
    fn offer(&self, path: PathBuf) -> String {
        let token = uuid::Uuid::new_v4().to_string();
        let mut offered = self.0.lock();
        offered.push_back((token.clone(), path));
        while offered.len() > KEPT {
            offered.pop_front();
        }
        token
    }

    fn take(&self, token: &str) -> Option<PathBuf> {
        let mut offered = self.0.lock();
        let index = offered.iter().position(|(held, _)| held == token)?;
        offered.remove(index).map(|(_, path)| path)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Taken {
    token: String,
    name: String,
    media_type: &'static str,
}

/// Starts watching for screenshots for the life of the app.
pub fn start(app: &tauri::AppHandle) {
    app.manage(Screenshots::default());
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("screenshots".into())
        .spawn(move || watch(&app));
    if let Err(error) = spawned {
        tracing::debug!(%error, "starting the screenshot watch");
    }
}

/// Reads the screenshot announced under `token`, once.
#[tauri::command]
pub async fn read_screenshot(
    token: String,
    screenshots: tauri::State<'_, Screenshots>,
) -> Result<tauri::ipc::Response, String> {
    let path = screenshots
        .take(&token)
        .ok_or_else(|| "This screenshot is no longer offered".to_owned())?;
    let bytes = tokio::task::spawn_blocking(move || read_limited(&path))
        .await
        .map_err(|error| format!("Reading a screenshot: {error}"))?
        .map_err(|error| format!("Reading a screenshot: {error}"))?;
    Ok(tauri::ipc::Response::new(bytes))
}

fn read_limited(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs_err::File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(std::io::Error::other(
            "the screenshot is too large to attach",
        ));
    }
    Ok(bytes)
}

/// Where the Screenshot app saves: its `location`, else the Desktop.
fn screenshot_folder() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let chosen = NSUserDefaults::standardUserDefaults()
        .persistentDomainForName(&NSString::from_str("com.apple.screencapture"))
        .and_then(|domain| domain.objectForKey(&NSString::from_str("location")))
        .and_then(|location| location.downcast::<NSString>().ok())
        .map(|location| location.to_string());
    Some(match chosen.as_deref().map(str::trim) {
        Some(path) if path.starts_with("~/") => home.join(&path[2..]),
        Some(path) if path.starts_with('/') => PathBuf::from(path),
        _ => home.join("Desktop"),
    })
}

/// Watches the screenshot folder until the app ends, following it when the
/// user moves it; a folder that cannot be watched is tried again later.
fn watch(app: &tauri::AppHandle) {
    loop {
        let Some(folder) = screenshot_folder() else {
            std::thread::sleep(RECHECK);
            continue;
        };
        if let Err(error) = watch_folder(app, &folder) {
            tracing::debug!(error = %error, folder = %folder.display(), "watching for screenshots");
            std::thread::sleep(RECHECK);
        }
    }
}

/// Watches `folder` until it is removed or renamed, or screenshots go elsewhere.
fn watch_folder(app: &tauri::AppHandle, folder: &Path) -> std::io::Result<()> {
    let watch = FolderEvents::open(folder)?;
    let mut known = names(folder)?;
    loop {
        match watch.wait(RECHECK)? {
            Change::Entries => {
                let now = names(folder)?;
                for name in now.difference(&known) {
                    announce(app, &folder.join(name));
                }
                known = now;
            }
            Change::Gone => return Ok(()),
            Change::None => {
                if screenshot_folder().as_deref() != Some(folder) {
                    return Ok(());
                }
            }
        }
    }
}

fn names(folder: &Path) -> std::io::Result<HashSet<OsString>> {
    fs_err::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect()
}

/// Offers `path` to the windows when it is a screenshot taken just now.
fn announce(app: &tauri::AppHandle, path: &Path) {
    // The mark may land a moment after the name does.
    let Some(media_type) = screenshot_type(path).or_else(|| {
        std::thread::sleep(Duration::from_millis(300));
        screenshot_type(path)
    }) else {
        return;
    };
    let Some(screenshots) = app.try_state::<Screenshots>() else {
        return;
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let token = screenshots.offer(path.to_owned());
    if let Err(error) = app.emit(
        EVENT,
        Taken {
            token,
            name,
            media_type,
        },
    ) {
        tracing::debug!(%error, "announcing a screenshot");
    }
}

/// The media type of the screenshot at `path`, or `None` when it is not one
/// taken just now: hidden (still being written), not a PNG or JPEG, not a
/// regular file, unmarked, or older than `FRESH`.
pub(crate) fn screenshot_type(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_string_lossy();
    if name.starts_with('.') {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let media_type = if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else {
        return None;
    };
    let metadata = fs_err::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return None;
    }
    let age = SystemTime::now()
        .duration_since(metadata.modified().ok()?)
        .unwrap_or_default();
    (age <= FRESH && marked(path)).then_some(media_type)
}

/// Whether `path` carries the Screenshot app's mark.
fn marked(path: &Path) -> bool {
    let (Ok(path), Ok(mark)) = (
        CString::new(path.as_os_str().as_bytes()),
        CString::new(MARK),
    ) else {
        return false;
    };
    // SAFETY: both are NUL-terminated strings that outlive the call; a null
    // buffer of size 0 asks only for the attribute's size.
    let size =
        unsafe { libc::getxattr(path.as_ptr(), mark.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
    size > 0
}

enum Change {
    /// An entry was made, removed or renamed in the folder.
    Entries,
    /// The folder itself was removed, renamed or unmounted.
    Gone,
    /// Nothing, for the time waited.
    None,
}

/// A kqueue watch on one folder, closed when dropped.
struct FolderEvents {
    queue: libc::c_int,
    folder: libc::c_int,
}

impl FolderEvents {
    fn open(path: &Path) -> std::io::Result<Self> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: `path` is NUL-terminated and outlives the call.
        let folder = unsafe { libc::open(path.as_ptr(), libc::O_EVTONLY | libc::O_DIRECTORY) };
        if folder < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: kqueue takes no arguments.
        let queue = unsafe { libc::kqueue() };
        if queue < 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: `folder` is a descriptor this function opened.
            unsafe { libc::close(folder) };
            return Err(error);
        }
        let watch = Self { queue, folder };
        let change = libc::kevent {
            ident: folder as libc::uintptr_t,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: one change from a live array of one, no events asked for.
        let added =
            unsafe { libc::kevent(queue, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if added < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(watch)
    }

    fn wait(&self, timeout: Duration) -> std::io::Result<Change> {
        let timeout = libc::timespec {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_nsec: 0,
        };
        // SAFETY: an all-zero kevent is a valid value for the kernel to overwrite.
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        // SAFETY: room for one event, in a live value; no changes passed.
        let got = unsafe { libc::kevent(self.queue, std::ptr::null(), 0, &mut event, 1, &timeout) };
        match got {
            n if n < 0 => {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    Ok(Change::None)
                } else {
                    Err(error)
                }
            }
            0 => Ok(Change::None),
            _ if event.fflags & (libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE)
                != 0 =>
            {
                Ok(Change::Gone)
            }
            _ => Ok(Change::Entries),
        }
    }
}

impl Drop for FolderEvents {
    fn drop(&mut self) {
        // SAFETY: both descriptors were opened by `open` and are closed once, here.
        unsafe {
            libc::close(self.queue);
            libc::close(self.folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screenshot_is_a_fresh_marked_picture() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let shot = folder
            .path()
            .join("Screenshot 2026-12-09 at 5.14.01 PM.png");
        fs_err::write(&shot, b"\x89PNG")?;
        // Unmarked: a picture saved there by anything else.
        assert_eq!(screenshot_type(&shot), None);
        mark(&shot)?;
        assert_eq!(screenshot_type(&shot), Some("image/png"));

        let hidden = folder
            .path()
            .join(".Screenshot 2026-12-09 at 5.14.01 PM.png");
        fs_err::write(&hidden, b"\x89PNG")?;
        mark(&hidden)?;
        assert_eq!(screenshot_type(&hidden), None, "still being written");

        let movie = folder.path().join("Screen Recording.mov");
        fs_err::write(&movie, b"moov")?;
        mark(&movie)?;
        assert_eq!(screenshot_type(&movie), None);
        Ok(())
    }

    #[test]
    fn a_token_reads_its_screenshot_once_and_only_the_latest_are_kept() {
        let screenshots = Screenshots::default();
        let first = screenshots.offer(PathBuf::from("/a.png"));
        let tokens: Vec<_> = (0..KEPT)
            .map(|n| screenshots.offer(PathBuf::from(format!("/{n}.png"))))
            .collect();
        assert_eq!(screenshots.take(&first), None, "the oldest went");
        assert_eq!(screenshots.take(&tokens[0]), Some(PathBuf::from("/0.png")));
        assert_eq!(screenshots.take(&tokens[0]), None, "once");
        assert_eq!(screenshots.take("made up"), None);
    }

    fn mark(path: &Path) -> std::io::Result<()> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mark = CString::new(MARK)?;
        let value = b"bplist00\x09\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x09";
        // SAFETY: NUL-terminated names and a live value, all outliving the call.
        let set = unsafe {
            libc::setxattr(
                path.as_ptr(),
                mark.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        if set < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}
