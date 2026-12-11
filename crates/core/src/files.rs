#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use ignore::WalkBuilder;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
#[cfg(unix)]
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tracing::{debug, error};
use uuid::Uuid;

use crate::app::Platform;

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

#[derive(Default)]
pub struct Files {
    io: Arc<Mutex<()>>,
    /// Held shared by each save and rename, and exclusively while where
    /// document paths lead is changed (`quiesced`).
    paths: parking_lot::RwLock<()>,
    watchers: Mutex<HashMap<String, RecommendedWatcher>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Document {
    pub path: String,
    pub content: String,
    pub hash: String,
}

#[derive(Debug, Serialize)]
pub struct ImageDocument {
    pub path: String,
    pub url: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Preview {
    Text { document: Document },
    Image { path: String },
    Binary { path: String },
    TooLarge { path: String },
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    File,
    Directory,
    Missing,
    Other,
}

#[derive(Debug, Serialize)]
pub struct PathInfo {
    pub path: String,
    pub kind: PathKind,
    /// The GitHub page that shows the path as it is on disk
    /// (`crate::github_files::page`); a window opens it in place of the copy
    /// on disk. A window from before it ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct RemoteFileUrl {
    pub url: String,
    pub forge: String,
}

pub async fn classify_path_on(path: String, cwd: String) -> Result<PathInfo> {
    let requested = format!("path {path:?} from {cwd:?}");
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::task::spawn_blocking(move || classify_path(&path, &cwd))
            .await
            .context("Path classification task failed")?
    })
    .await
    .with_context(|| format!("Classifying {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Classifying {requested}"))
}

/// The remote forge page (currently GitHub) showing `path` from `cwd` as it is
/// on disk, resolved lazily on demand so clicking a file link never waits on
/// git subprocesses.
pub async fn file_remote_url_on(path: String, cwd: String) -> Result<Option<RemoteFileUrl>> {
    let info = classify_path_on(path, cwd).await?;
    let page = tokio::time::timeout(
        Duration::from_secs(10),
        crate::github_files::page(Path::new(&info.path), &info.kind),
    )
    .await
    .ok()
    .flatten();
    Ok(page.map(|url| RemoteFileUrl {
        url,
        forge: "GitHub".to_owned(),
    }))
}

pub fn classify_path(path: &str, cwd: &str) -> Result<PathInfo> {
    let path = std::path::absolute(join_path(path, cwd))?;
    let kind = match fs_err::metadata(&path) {
        Ok(metadata) if metadata.is_file() => PathKind::File,
        Ok(metadata) if metadata.is_dir() => PathKind::Directory,
        Ok(_) => PathKind::Other,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PathKind::Missing,
        Err(error) => return Err(error.into()),
    };
    Ok(PathInfo {
        path: path.to_str().context("Path is not UTF-8")?.to_owned(),
        kind,
        github: None,
    })
}

/// The SHA-256 of the file at `path` from `cwd` (`Request::PathHash`), read
/// now on a blocking thread, so a window can tell whether two hosts hold the
/// same copy; `None` for anything but a regular file with bytes, a file that
/// changed while it was read, or a hash canceled before it finished. A
/// window asks for it only once it has opened a file both hosts have, so a
/// click never waits on it, and nothing is kept: every answer is of the
/// file as it is at the call. It has no deadline; instead it stops at the
/// next buffer once it is canceled (`cancel_path_hash`) or this future is
/// dropped (its caller went away), so slow hashes never pile up.
pub async fn path_hash_on(path: String, cwd: String, hashing: Hashing) -> Result<Option<String>> {
    if hashing.is_canceled() {
        return Ok(None);
    }
    // The guard stays with this future, not the blocking read: dropped (its
    // caller went away), it stops the read at its next buffer.
    let canceled = hashing.running.canceled.clone();
    let answer = tokio::task::spawn_blocking(move || {
        let path = std::path::absolute(join_path(&path, &cwd))?;
        anyhow::Ok(path_hash(&path, &canceled))
    })
    .await
    .context("Path hash task failed")?;
    drop(hashing);
    answer
}

/// One client's name for one path hash: the client (`session::Watches`, by
/// its id) and the `call` its window named the hash by.
type HashKey = (u64, String);

/// A path hash being read: `canceled` stops the read at its next buffer, and
/// `stopped` wakes a wait on it (a hash this daemon forwarded to its host).
#[derive(Clone, Default)]
struct Running {
    canceled: Arc<std::sync::atomic::AtomicBool>,
    stopped: Arc<tokio::sync::Notify>,
}

impl Running {
    fn cancel(&self) {
        self.canceled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.stopped.notify_waiters();
    }
}

/// The path hashes being read, by the client and call that named them, so a
/// cancel finds its hash. Only hashes in flight are here: each leaves as it
/// ends, and a cancel that finds none keeps nothing.
static HASHES: std::sync::LazyLock<Mutex<HashMap<HashKey, Running>>> =
    std::sync::LazyLock::new(Mutex::default);

/// Registers `request`, when it is a path hash its client named, as its
/// line is read: before the next line on that connection is, so the cancel
/// that follows it there (`CancelPathHash` travels on the data connection,
/// as the hash does) always finds it. The guard is held for the call, whose
/// `start_hash` takes the hash up.
pub(crate) fn register_hash(client: u64, request: &crate::session::Request) -> Option<Hashing> {
    let crate::session::Request::PathHash {
        call: Some(call), ..
    } = request
    else {
        return None;
    };
    Some(start_hash(Some(client), Some(call.clone())))
}

/// Path hash `call` of `client`: the one registered as its line was read
/// (`register_hash`), or one registered now.
pub(crate) fn start_hash(client: Option<u64>, call: Option<String>) -> Hashing {
    let key = client.zip(call);
    let mut hashes = HASHES.lock();
    if let Some(key) = &key
        && let Some(running) = hashes.get(key)
    {
        // Registered as its line was read: that guard owns it.
        return Hashing {
            key: None,
            running: running.clone(),
        };
    }
    let running = Running::default();
    if let Some(key) = &key {
        hashes.insert(key.clone(), running.clone());
    }
    Hashing { key, running }
}

/// Cancels `client`'s path hash `call` if it is being read: it stops at its
/// next buffer and answers none, and one this daemon forwarded is canceled
/// on its host. Whether one was. A cancel travels behind its hash on the same
/// connection, so one that finds none came after its hash ended, and
/// nothing is kept for it.
pub fn cancel_path_hash(client: Option<u64>, call: &str) -> bool {
    let Some(client) = client else {
        return false;
    };
    let hashes = HASHES.lock();
    let Some(running) = hashes.get(&(client, call.to_owned())) else {
        return false;
    };
    running.cancel();
    true
}

/// One path hash: dropped, it stops the read (its caller went away), and the
/// guard that registered it takes it out of `HASHES`.
pub struct Hashing {
    key: Option<HashKey>,
    running: Running,
}

impl Hashing {
    pub(crate) fn is_canceled(&self) -> bool {
        self.running
            .canceled
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Resolves once the hash is canceled.
    pub(crate) async fn stopped(&self) {
        loop {
            let stopped = self.running.stopped.notified();
            if self.is_canceled() {
                return;
            }
            stopped.await;
        }
    }

    /// The flag the blocking read checks.
    #[cfg(test)]
    pub(crate) fn canceled(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.running.canceled.clone()
    }
}

impl Drop for Hashing {
    fn drop(&mut self) {
        self.running
            .canceled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(key) = &self.key {
            let mut hashes = HASHES.lock();
            if hashes
                .get(key)
                .is_some_and(|running| Arc::ptr_eq(&running.canceled, &self.running.canceled))
            {
                hashes.remove(key);
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn hashes_of(client: u64) -> usize {
    HASHES
        .lock()
        .keys()
        .filter(|(owner, _)| *owner == client)
        .count()
}

#[cfg(test)]
pub(crate) fn hashes_called(call: &str) -> usize {
    HASHES
        .lock()
        .keys()
        .filter(|(_, named)| named == call)
        .count()
}

/// The SHA-256 of the regular file at `path`, streamed through a fixed
/// buffer so memory stays the same whatever its size; `None` for anything
/// else.
///
/// Only a regular file with bytes is read, and only as many bytes as its
/// length. That keeps a link to a special file from reading for ever, and
/// is correctness, not a limit: a FIFO or a device (`/dev/zero`) is not a
/// regular file, and procfs pseudo-files (`/proc/kmsg`) report a length of
/// zero however much they would yield. A file that yields fewer bytes than
/// its length says (a sysfs attribute) gets none. The file is opened
/// without blocking, so a path swapped for a FIFO cannot hold the open, and
/// its type and length are read from the open handle; one whose length or
/// times moved while it was read gets none, and so does one `canceled`
/// before its last buffer.
pub(crate) fn path_hash(path: &Path, canceled: &std::sync::atomic::AtomicBool) -> Option<String> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok()?
    };
    #[cfg(windows)]
    let file = std::fs::OpenOptions::new().read(true).open(path).ok()?;
    let version = |metadata: &std::fs::Metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (
                metadata.len(),
                (metadata.mtime(), metadata.mtime_nsec()),
                (metadata.ctime(), metadata.ctime_nsec()),
            )
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            (
                metadata.len(),
                (metadata.last_write_time() as i64, 0i64),
                (metadata.creation_time() as i64, 0i64),
            )
        }
    };
    let metadata = file.metadata().ok()?;
    let len = metadata.len();
    if !metadata.is_file() || len == 0 {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut read = 0;
    let mut reader = (&file).take(len);
    loop {
        if canceled.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buffer[..n]);
                read += n as u64;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let unchanged = version(&file.metadata().ok()?) == version(&metadata);
    (read == len && unchanged).then(|| hex::encode(hasher.finalize()))
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Save {
    Saved { document: Document },
    Conflict { document: Document },
}

#[derive(Clone, Debug, Serialize)]
pub struct Change {
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<Document>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub async fn list_workspace_files(cwd: String) -> Result<Vec<String>> {
    let timeout = Duration::from_secs(10);
    let deadline = Instant::now() + timeout;
    tokio::time::timeout(
        timeout,
        tokio::task::spawn_blocking(move || scan(Path::new(&cwd), 250_000, deadline)),
    )
    .await
    .context("Workspace file scan exceeded 10 seconds")?
    .context("Workspace file scan task failed")?
}

pub async fn read_image(path: String, cwd: String) -> Result<ImageDocument> {
    let requested = format!("image {path:?} from {cwd:?}");
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || image(&resolve(&path, &cwd)?)),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Image read task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

pub async fn read_image_resolved(path: PathBuf) -> Result<ImageDocument> {
    let requested = format!("image {}", path.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || image_nofollow(&path)),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Image read task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

/// Reads an image anchored to an already-opened, verified root directory
/// handle (`root_dir`), walking `relative` without following symlinks or
/// reparse points at any component so replacing the root directory or any
/// descendant with a symlink after verification cannot redirect the open.
pub async fn read_image_anchored(
    root_dir: std::fs::File,
    relative: PathBuf,
    resolved: PathBuf,
) -> Result<ImageDocument> {
    let requested = format!("image {}", resolved.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || image_anchored(&root_dir, &relative, &resolved)),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Image read task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

fn image_nofollow(path: &Path) -> Result<ImageDocument> {
    let (file, metadata) = open_regular_nofollow(path, "Image")?;
    image_from_open_file(file, metadata, path)
}

fn image_anchored(
    root_dir: &std::fs::File,
    relative: &Path,
    display_path: &Path,
) -> Result<ImageDocument> {
    let (file, metadata) = open_regular_anchored(root_dir, relative, display_path, "Image")?;
    image_from_open_file(file, metadata, display_path)
}

fn image_from_open_file(
    file: std::fs::File,
    metadata: std::fs::Metadata,
    path: &Path,
) -> Result<ImageDocument> {
    if metadata.len() > MAX_IMAGE_BYTES as u64 {
        bail!("Image exceeds the 20 MiB limit: {}", path.display());
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading image {}", path.display()))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        bail!("Image exceeds the 20 MiB limit: {}", path.display());
    }
    let mime = image_type(&bytes).with_context(|| {
        format!(
            "File is not a supported PNG, JPEG, GIF, WebP, or SVG image: {}",
            path.display()
        )
    })?;
    debug!(path = %path.display(), bytes = bytes.len(), mime, "read image");
    Ok(ImageDocument {
        path: path.to_str().context("Image path is not UTF-8")?.to_owned(),
        url: format!("data:{mime};base64,{}", STANDARD.encode(&bytes)),
    })
}

fn image(path: &Path) -> Result<ImageDocument> {
    let metadata = fs_err::metadata(path)?;
    if !metadata.is_file() {
        bail!("Image is not a regular file: {}", path.display());
    }
    if metadata.len() > MAX_IMAGE_BYTES as u64 {
        bail!("Image exceeds the 20 MiB limit: {}", path.display());
    }
    let file = fs_err::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading image {}", path.display()))?;
    if bytes.len() > MAX_IMAGE_BYTES {
        bail!("Image exceeds the 20 MiB limit: {}", path.display());
    }
    let mime = image_type(&bytes).with_context(|| {
        format!(
            "File is not a supported PNG, JPEG, GIF, WebP, or SVG image: {}",
            path.display()
        )
    })?;
    debug!(path = %path.display(), bytes = bytes.len(), mime, "read image");
    Ok(ImageDocument {
        path: path.to_str().context("Image path is not UTF-8")?.to_owned(),
        url: format!("data:{mime};base64,{}", STANDARD.encode(&bytes)),
    })
}

/// The type of the image `bytes` begins, if it is one a preview shows. The
/// first `IMAGE_HEAD` bytes of a file decide it.
pub(crate) fn image_type(bytes: &[u8]) -> Option<&'static str> {
    image_mime(bytes).or_else(|| svg_document(bytes).then_some("image/svg+xml"))
}

/// As much of a file as `image_type` reads.
const IMAGE_HEAD: usize = 4096;

/// The extensions of the raster image types `open_image` may hand to an
/// external app. SVG is excluded because external browsers execute embedded
/// scripts when opening `.svg` files directly, unlike inline `<img>` previews.
const EXTERNAL_IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// Whether `bytes` is an SVG document: text whose first element, after any
/// XML declaration, doctype, or comments, is `<svg>`. Binary data and other
/// XML or HTML are not, so a web page cannot pose as an image. Only the first
/// 4 KiB is inspected; a prologue longer than that is not an SVG we preview.
fn svg_document(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(IMAGE_HEAD)];
    if head.contains(&0) {
        return false;
    }
    let text = String::from_utf8_lossy(head);
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("<?") {
            let Some(end) = after.find("?>") else {
                return false;
            };
            rest = after[end + 2..].trim_start();
        } else if let Some(after) = rest.strip_prefix("<!--") {
            let Some(end) = after.find("-->") else {
                return false;
            };
            rest = after[end + 3..].trim_start();
        } else if let Some(after) = rest.strip_prefix("<!") {
            let Some(end) = after.find('>') else {
                return false;
            };
            rest = after[end + 1..].trim_start();
        } else {
            break;
        }
    }
    rest.strip_prefix("<svg")
        .and_then(|after| after.chars().next())
        .is_some_and(|next| next.is_ascii_whitespace() || next == '>' || next == '/')
}

pub fn open_external(platform: &dyn Platform, path: &str, cwd: &str) -> Result<()> {
    let path = resolve(path, cwd)?;
    if !path.is_file() {
        bail!(
            "Cannot open a non-file path in an external core: {}",
            path.display()
        );
    }
    platform
        .open_path(&path)
        .with_context(|| format!("Opening {} in its default app", path.display()))
}

/// Opens the image `path` leads to in the system's app for its type, for a
/// picture a window shows. The system picks the app by a file's name, and a
/// preview shows a file by its bytes, so the file handed over is the one the
/// path resolves to, and it must be both: named as a raster image and holding
/// one. SVG files are refused externally (opening an untrusted `.svg` in a
/// browser can execute embedded scripts; inline `read_image` previews keep
/// supporting SVG inside `<img>`), and a link named `chart.png` that leads to
/// a script or SVG, or a script that begins like a PNG, is refused too.
pub fn open_image(platform: &dyn Platform, path: &str, cwd: &str) -> Result<()> {
    let path = resolve(path, cwd)?;
    let extension = path.extension().and_then(|extension| extension.to_str());
    if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) {
        bail!(
            "SVG files are not opened externally in a browser for security: {}",
            path.display()
        );
    }
    let named = extension.is_some_and(|ext| {
        EXTERNAL_IMAGE_EXTENSIONS
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
    });
    if !named {
        bail!(
            "{} is not named as a PNG, JPEG, GIF, or WebP image",
            path.display()
        );
    }
    if !fs_err::metadata(&path)?.is_file() {
        bail!("Image is not a regular file: {}", path.display());
    }
    let mut head = Vec::new();
    fs_err::File::open(&path)?
        .take(IMAGE_HEAD as u64)
        .read_to_end(&mut head)
        .with_context(|| format!("reading image {}", path.display()))?;
    if image_mime(&head).is_none() {
        bail!(
            "File is not a supported PNG, JPEG, GIF, or WebP image: {}",
            path.display()
        );
    }
    platform
        .open_path(&path)
        .with_context(|| format!("Opening {} in its default app", path.display()))
}

impl Files {
    pub fn preview(&self, path: &str, cwd: &str) -> Result<Preview> {
        let _guard = self.io.lock();
        preview(&resolve(path, cwd)?)
    }

    /// Previews an already-canonicalized path without re-resolving or following
    /// a final-component symlink swap.
    pub fn preview_resolved(&self, path: &Path) -> Result<Preview> {
        let _guard = self.io.lock();
        preview_nofollow(path)
    }

    pub fn read(&self, path: &str, cwd: &str) -> Result<Document> {
        let _guard = self.io.lock();
        read(&resolve(path, cwd)?)
    }

    /// Reads an already-canonicalized path without re-resolving or following
    /// a final-component symlink swap.
    pub fn read_resolved(&self, path: &Path) -> Result<Document> {
        let _guard = self.io.lock();
        read_nofollow(path)
    }

    /// Runs `work` while no document is being saved or renamed here, for a
    /// change to where document paths lead: a save resolves its path while
    /// it holds `paths`, so it is wholly before `work` or wholly after it.
    /// Opening a document does not wait.
    pub fn quiesced<R>(&self, work: impl FnOnce() -> R) -> R {
        let paths = self.paths.write();
        let done = work();
        drop(paths);
        done
    }

    pub fn write(&self, path: &str, cwd: &str, content: String, hash: &str) -> Result<Save> {
        let paths = self.paths.read();
        let saved = self.save(path, cwd, content, hash);
        drop(paths);
        saved
    }

    /// Writes an already-canonicalized path without re-resolving or following
    /// a final-component symlink swap.
    pub fn write_resolved(&self, path: &Path, content: String, hash: &str) -> Result<Save> {
        let paths = self.paths.read();
        let saved = self.save_resolved(path, content, hash);
        drop(paths);
        saved
    }

    fn save_resolved(&self, path: &Path, content: String, hash: &str) -> Result<Save> {
        let _guard = self.io.lock();
        if content.len() > MAX_BYTES {
            bail!("Document exceeds the 2 MiB limit: {}", path.display());
        }
        let current = read_nofollow(path)?;
        if current.hash != hash {
            return Ok(Save::Conflict { document: current });
        }
        let meta = fs_err::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            bail!("Refusing to follow symbolic link: {}", path.display());
        }
        let permissions = meta.permissions();
        if permissions.readonly() {
            bail!("Document is read-only: {}", path.display());
        }
        let temporary = path.with_file_name(format!(".river-pilot-{}.tmp", Uuid::new_v4()));
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let mut staged = Staged(Some(temporary.clone()));
        file.set_permissions(permissions)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        let current = read_nofollow(path)?;
        if current.hash != hash {
            return Ok(Save::Conflict { document: current });
        }
        fs_err::rename(&temporary, path)
            .with_context(|| format!("saving document {}", path.display()))?;
        staged.0 = None;
        debug!(path = %path.display(), "saved document");
        Ok(Save::Saved {
            document: document(path, content)?,
        })
    }

    fn save(&self, path: &str, cwd: &str, content: String, hash: &str) -> Result<Save> {
        let _guard = self.io.lock();
        let path = resolve(path, cwd)?;
        if content.len() > MAX_BYTES {
            bail!("Document exceeds the 2 MiB limit: {}", path.display());
        }
        let current = read(&path)?;
        if current.hash != hash {
            return Ok(Save::Conflict { document: current });
        }
        let permissions = fs_err::metadata(&path)?.permissions();
        if permissions.readonly() {
            bail!("Document is read-only: {}", path.display());
        }
        let temporary = path.with_file_name(format!(".river-pilot-{}.tmp", Uuid::new_v4()));
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        let mut staged = Staged(Some(temporary.clone()));
        file.set_permissions(permissions)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        let current = read(&path)?;
        if current.hash != hash {
            return Ok(Save::Conflict { document: current });
        }
        fs_err::rename(&temporary, &path)
            .with_context(|| format!("saving document {}", path.display()))?;
        staged.0 = None;
        debug!(path = %path.display(), "saved document");
        Ok(Save::Saved {
            document: document(&path, content)?,
        })
    }

    pub fn rename(&self, path: &str, cwd: &str, name: &str) -> Result<Document> {
        let paths = self.paths.read();
        let renamed = self.renamed(path, cwd, name);
        drop(paths);
        renamed
    }

    /// Renames an already-canonicalized source to an already-verified
    /// destination without re-resolving or following symlink swaps.
    pub fn rename_resolved(&self, path: &Path, destination: &Path) -> Result<Document> {
        let paths = self.paths.read();
        let renamed = self.renamed_resolved(path, destination);
        drop(paths);
        renamed
    }

    fn renamed_resolved(&self, path: &Path, destination: &Path) -> Result<Document> {
        let guard = self.io.lock();
        read_nofollow(path)?;
        let meta = fs_err::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            bail!("Refusing to follow symbolic link: {}", path.display());
        }
        if meta.permissions().readonly() {
            bail!("Document is read-only: {}", path.display());
        }
        // macOS permits same-path renames even with RENAME_EXCL.
        match fs_err::symlink_metadata(destination) {
            Ok(_) => bail!(
                "Document destination already exists: {}",
                destination.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        rename_noreplace(path, destination).with_context(|| {
            format!(
                "renaming document {} to {} without replacing an existing destination",
                path.display(),
                destination.display()
            )
        })?;
        debug!(path = %path.display(), destination = %destination.display(), "renamed document");
        let document = read_nofollow(destination).with_context(|| {
            format!(
                "Document was renamed from {} to {}, but reading the renamed document failed",
                path.display(),
                destination.display()
            )
        });
        drop(guard);
        document
    }

    fn renamed(&self, path: &str, cwd: &str, name: &str) -> Result<Document> {
        if name.trim().is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\', '\0'])
        {
            bail!(
                "Document name must be a nonempty basename without directory separators: {name:?}"
            );
        }
        let guard = self.io.lock();
        let path = resolve(path, cwd)?;
        read(&path)?;
        if fs_err::metadata(&path)?.permissions().readonly() {
            bail!("Document is read-only: {}", path.display());
        }
        let destination = path.with_file_name(name);
        // macOS permits same-path renames even with RENAME_EXCL.
        match fs_err::symlink_metadata(&destination) {
            Ok(_) => bail!(
                "Document destination already exists: {}",
                destination.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        rename_noreplace(&path, &destination).with_context(|| {
            format!(
                "renaming document {} to {} without replacing an existing destination",
                path.display(),
                destination.display()
            )
        })?;
        debug!(path = %path.display(), destination = %destination.display(), "renamed document");
        let document = read(&destination).with_context(|| {
            format!(
                "Document was renamed from {} to {}, but reading the renamed document failed",
                path.display(),
                destination.display()
            )
        });
        drop(guard);
        document
    }

    pub fn watch(
        &self,
        path: &str,
        cwd: &str,
        token: String,
        emit: impl Fn(Change) + Send + 'static,
    ) -> Result<Document> {
        if token.is_empty() {
            bail!("Document watch token must not be empty");
        }
        let mut watchers = self.watchers.lock();
        if watchers.contains_key(&token) {
            bail!("Document watch token is already registered: {token}");
        }
        let path = resolve(path, cwd)?;
        let parent = path
            .parent()
            .context("Document has no parent directory")?
            .to_path_buf();
        let watched = path.clone();
        let watched_parent = parent.clone();
        let watched_token = token.clone();
        let io = self.io.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let result = match event {
                    Ok(event) => {
                        if matches!(event.kind, EventKind::Access(_))
                            || (!event.need_rescan()
                                && !event.paths.is_empty()
                                && !event
                                    .paths
                                    .iter()
                                    .any(|path| path == &watched || path == &watched_parent))
                        {
                            return;
                        }
                        let _guard = io.lock();
                        read(&watched)
                    }
                    Err(error) => Err(anyhow::Error::new(error)
                        .context(format!("watching {}", watched.display()))),
                };
                let (document, error) = match result {
                    Ok(document) => (Some(document), None),
                    Err(error) => (None, Some(format!("{error:#}"))),
                };
                emit(Change {
                    token: watched_token.clone(),
                    document,
                    error,
                });
            })?;
        watcher
            .watch(&parent, RecursiveMode::NonRecursive)
            .with_context(|| format!("watching document directory {}", parent.display()))?;
        let initial = {
            let _guard = self.io.lock();
            read(&path)
        }?;
        watchers.insert(token, watcher);
        Ok(initial)
    }

    /// Watches an already-canonicalized path under a confinement guard:
    /// before both the initial read and every subsequent change notification,
    /// `check` re-verifies confinement and the file is opened with `O_NOFOLLOW`
    /// so a symlink swap on disk can never leak a file outside the workspace.
    pub fn watch_confined(
        &self,
        path: &Path,
        token: String,
        check: impl Fn(&Path) -> Result<()> + Send + Sync + 'static,
        emit: impl Fn(Change) + Send + 'static,
    ) -> Result<Document> {
        if token.is_empty() {
            bail!("Document watch token must not be empty");
        }
        let mut watchers = self.watchers.lock();
        if watchers.contains_key(&token) {
            bail!("Document watch token is already registered: {token}");
        }
        let parent = path
            .parent()
            .context("Document has no parent directory")?
            .to_path_buf();
        let check = Arc::new(check);
        let watched = path.to_path_buf();
        let watched_parent = parent.clone();
        let watched_token = token.clone();
        let io = self.io.clone();
        let event_check = check.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let result = match event {
                    Ok(event) => {
                        if matches!(event.kind, EventKind::Access(_))
                            || (!event.need_rescan()
                                && !event.paths.is_empty()
                                && !event
                                    .paths
                                    .iter()
                                    .any(|path| path == &watched || path == &watched_parent))
                        {
                            return;
                        }
                        let _guard = io.lock();
                        event_check(&watched).and_then(|()| read_nofollow(&watched))
                    }
                    Err(error) => Err(anyhow::Error::new(error)
                        .context(format!("watching {}", watched.display()))),
                };
                let (document, error) = match result {
                    Ok(document) => (Some(document), None),
                    Err(error) => (None, Some(format!("{error:#}"))),
                };
                emit(Change {
                    token: watched_token.clone(),
                    document,
                    error,
                });
            })?;
        watcher
            .watch(&parent, RecursiveMode::NonRecursive)
            .with_context(|| format!("watching document directory {}", parent.display()))?;
        let initial = {
            let _guard = self.io.lock();
            check(path)?;
            read_nofollow(path)
        }?;
        watchers.insert(token, watcher);
        Ok(initial)
    }

    pub fn unwatch(&self, token: &str) {
        let watcher = self.watchers.lock().remove(token);
        drop(watcher);
    }

    #[cfg(test)]
    pub(crate) fn active_watches(&self) -> usize {
        self.watchers.lock().len()
    }
}

/// The prefix on an error opening a document that does not exist, so the
/// window can tell a missing file from one it may not read.
pub const DOCUMENT_MISSING: &str = "[missing] ";

fn resolve(path: &str, cwd: &str) -> Result<PathBuf> {
    crate::legacy::reject_remote_cwd(cwd)?;
    canonicalize_document(&join_path(path, cwd))
}

pub(crate) fn canonicalize_path(path: &str, cwd: &str) -> Result<PathBuf> {
    resolve(path, cwd)
}

pub(crate) fn join_workspace_path(path: &str, cwd: &str) -> PathBuf {
    join_path(path, cwd)
}

pub(crate) fn open_canonical_file(
    canonical: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    open_canonical_regular(canonical, label)
}

fn canonicalize_document(path: &Path) -> Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(path) => Ok(river_pilot_installer::ipc::strip_windows_verbatim(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!(
                "{DOCUMENT_MISSING}opening document {}: no such file",
                path.display()
            )
        }
        Err(error) => Err(error).with_context(|| format!("opening document {}", path.display())),
    }
}

#[cfg(target_vendor = "apple")]
fn open_canonical_regular(
    canonical: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    use rustix::fs::{Mode, OFlags, open};

    // `O_NOFOLLOW_ANY` forbids following symlinks in any ancestor or leaf
    // component in a single syscall without requiring read permission on
    // parent directories.
    let file = match open(
        canonical,
        OFlags::RDONLY | OFlags::NOFOLLOW_ANY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => std::fs::File::from(fd),
        Err(error) if error == rustix::io::Errno::NOENT => {
            bail!(
                "{DOCUMENT_MISSING}opening document {}: no such file",
                canonical.display()
            );
        }
        Err(error) if error == rustix::io::Errno::LOOP => {
            bail!("Refusing to follow symbolic link: {}", canonical.display());
        }
        Err(error) => {
            return Err(std::io::Error::from(error))
                .with_context(|| format!("opening {}", canonical.display()));
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspecting {}", canonical.display()))?;
    if !metadata.is_file() {
        bail!("{label} is not a regular file: {}", canonical.display());
    }
    Ok((file, metadata))
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn open_canonical_regular(
    canonical: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    use rustix::fs::{Mode, OFlags, open, openat};

    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    let dir_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;

    let mut components = canonical.components();
    if !matches!(components.next(), Some(std::path::Component::RootDir)) {
        bail!("Document path is not absolute: {}", canonical.display());
    }
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for component in components {
        match component {
            std::path::Component::Normal(part) => parts.push(part),
            _ => bail!(
                "Refusing non-canonical path component in {}",
                canonical.display()
            ),
        }
    }
    let Some((file_name, dirs)) = parts.split_last() else {
        bail!("{label} is not a regular file: {}", canonical.display());
    };

    // Walk every ancestor component from `/` with anchored `openat(..., O_NOFOLLOW)`
    // so no intermediate or leaf symlink can ever be traversed (and `O_PATH` on
    // Linux/FreeBSD needs no directory-read permission on search-only parents).
    let mut current = std::fs::File::from(
        open("/", dir_flags, Mode::empty())
            .map_err(std::io::Error::from)
            .with_context(|| format!("opening root directory for {}", canonical.display()))?,
    );
    for dir_name in dirs {
        current = match openat(&current, *dir_name, dir_flags, Mode::empty()) {
            Ok(fd) => std::fs::File::from(fd),
            Err(error) if error == rustix::io::Errno::NOENT => {
                bail!(
                    "{DOCUMENT_MISSING}opening document {}: no such file",
                    canonical.display()
                );
            }
            Err(error)
                if error == rustix::io::Errno::LOOP || error == rustix::io::Errno::NOTDIR =>
            {
                bail!("Refusing to follow symbolic link: {}", canonical.display());
            }
            Err(error) => {
                return Err(std::io::Error::from(error))
                    .with_context(|| format!("opening {}", canonical.display()));
            }
        };
    }

    let file = match openat(
        &current,
        *file_name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => std::fs::File::from(fd),
        Err(error) if error == rustix::io::Errno::NOENT => {
            bail!(
                "{DOCUMENT_MISSING}opening document {}: no such file",
                canonical.display()
            );
        }
        Err(error) if error == rustix::io::Errno::LOOP => {
            bail!("Refusing to follow symbolic link: {}", canonical.display());
        }
        Err(error) => {
            return Err(std::io::Error::from(error))
                .with_context(|| format!("opening {}", canonical.display()));
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspecting {}", canonical.display()))?;
    if !metadata.is_file() {
        bail!("{label} is not a regular file: {}", canonical.display());
    }
    Ok((file, metadata))
}

#[cfg(windows)]
fn open_canonical_regular(
    canonical: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    let (file, metadata) = open_regular_nofollow(canonical, label)?;
    let final_path = river_pilot_installer::ipc::strip_windows_verbatim(
        final_path_by_handle(&file)
            .with_context(|| format!("verifying opened handle for {}", canonical.display()))?,
    );
    if final_path != canonical {
        bail!(
            "Document identity changed while reading: {}",
            canonical.display()
        );
    }
    Ok((file, metadata))
}

fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(std::io::Error::from)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
        let from_wide = river_pilot_installer::ipc::to_wide_null(from.as_os_str());
        let to_wide = river_pilot_installer::ipc::to_wide_null(to.as_os_str());
        // SAFETY: both pointers are NUL-terminated UTF-16 paths; flags = 0 forbids replacing `to`.
        let ok = unsafe { MoveFileExW(from_wide.as_ptr(), to_wide.as_ptr(), 0) };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

fn open_regular_nofollow(path: &Path, label: &str) -> Result<(std::fs::File, std::fs::Metadata)> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!(
                    "{DOCUMENT_MISSING}opening document {}: no such file",
                    path.display()
                );
            }
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                bail!("Refusing to follow symbolic link: {}", path.display());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("opening {}", path.display()));
            }
        }
    };
    #[cfg(windows)]
    let file = match river_pilot_installer::ipc::open_workspace_file_nofollow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!(
                "{DOCUMENT_MISSING}opening document {}: no such file",
                path.display()
            );
        }
        Err(error) if river_pilot_installer::ipc::is_nofollow_refused(&error) => {
            if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
                bail!("{label} is not a regular file: {}", path.display());
            }
            bail!("Refusing to follow symbolic link: {}", path.display());
        }
        Err(error) => {
            if error.kind() == std::io::ErrorKind::PermissionDenied
                && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
            {
                bail!("{label} is not a regular file: {}", path.display());
            }
            return Err(error).with_context(|| format!("opening {}", path.display()));
        }
    };
    let metadata = file
        .metadata()
        .with_context(|| format!("inspecting {}", path.display()))?;
    if !metadata.is_file() {
        bail!("{label} is not a regular file: {}", path.display());
    }
    Ok((file, metadata))
}

#[cfg(unix)]
fn open_regular_anchored(
    root_dir: &std::fs::File,
    relative: &Path,
    display_path: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    use rustix::fs::{Mode, OFlags, openat};
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part),
            _ => bail!(
                "Refusing non-relative path component in {}",
                display_path.display()
            ),
        }
    }
    let Some((file_name, dirs)) = parts.split_last() else {
        bail!("{label} is not a regular file: {}", display_path.display());
    };
    let mut current: Option<std::fs::File> = None;
    for dir_name in dirs {
        let dir_ref: &std::fs::File = current.as_ref().unwrap_or(root_dir);
        let next_fd = match openat(
            dir_ref,
            *dir_name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(error) if error == rustix::io::Errno::NOENT => {
                bail!(
                    "{DOCUMENT_MISSING}opening document {}: no such file",
                    display_path.display()
                );
            }
            Err(error)
                if error == rustix::io::Errno::LOOP || error == rustix::io::Errno::NOTDIR =>
            {
                bail!(
                    "Refusing to follow symbolic link: {}",
                    display_path.display()
                );
            }
            Err(error) => {
                return Err(std::io::Error::from(error))
                    .with_context(|| format!("opening {}", display_path.display()));
            }
        };
        current = Some(std::fs::File::from(next_fd));
    }
    let parent_ref: &std::fs::File = current.as_ref().unwrap_or(root_dir);
    let file_fd = match openat(
        parent_ref,
        *file_name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(error) if error == rustix::io::Errno::NOENT => {
            bail!(
                "{DOCUMENT_MISSING}opening document {}: no such file",
                display_path.display()
            );
        }
        Err(error) if error == rustix::io::Errno::LOOP => {
            bail!(
                "Refusing to follow symbolic link: {}",
                display_path.display()
            );
        }
        Err(error) => {
            return Err(std::io::Error::from(error))
                .with_context(|| format!("opening {}", display_path.display()));
        }
    };
    let file = std::fs::File::from(file_fd);
    let metadata = file
        .metadata()
        .with_context(|| format!("inspecting {}", display_path.display()))?;
    if !metadata.is_file() {
        bail!("{label} is not a regular file: {}", display_path.display());
    }
    Ok((file, metadata))
}

#[cfg(windows)]
pub(crate) fn final_path_by_handle(file: &std::fs::File) -> Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt as _, io::AsRawHandle as _};

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW,
    };
    let handle = file.as_raw_handle().cast();
    for _ in 0..3 {
        // SAFETY: querying the required buffer length for a live OS handle.
        let needed = unsafe {
            GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, FILE_NAME_NORMALIZED)
        };
        if needed == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut buf = vec![0u16; needed as usize + 1];
        // SAFETY: `buf` has capacity `needed + 1` UTF-16 code units.
        let written = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED,
            )
        };
        if written == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if (written as usize) < buf.len() {
            buf.truncate(written as usize);
            return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
        }
    }
    bail!("Path changed repeatedly while resolving handle identity")
}

#[cfg(windows)]
fn open_intermediate_dir_nofollow(path: &Path, display_path: &Path) -> Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle as _;

    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
            GetFileInformationByHandle, OPEN_EXISTING,
        },
    };
    let wide = river_pilot_installer::ipc::to_wide_null(path.as_os_str());
    // SAFETY: opening existing intermediate directory without following reparse points,
    // requesting `FILE_LIST_DIRECTORY` without `FILE_SHARE_DELETE` so Windows
    // share-access accounting prevents renaming or swapping it while held.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            bail!(
                "{DOCUMENT_MISSING}opening document {}: no such file",
                display_path.display()
            );
        }
        return Err(error).with_context(|| format!("opening {}", display_path.display()));
    }
    // SAFETY: `handle` is a valid, freshly opened OS handle owned exclusively here.
    let dir = unsafe { std::fs::File::from_raw_handle(handle.cast()) };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` stays alive via `dir` for the duration of this call.
    if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("inspecting {}", display_path.display()));
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
    {
        bail!(
            "Refusing to follow symbolic link: {}",
            display_path.display()
        );
    }
    Ok(dir)
}

#[cfg(windows)]
fn open_regular_anchored(
    root_dir: &std::fs::File,
    relative: &Path,
    display_path: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => parts.push(part),
            _ => bail!(
                "Refusing non-relative path component in {}",
                display_path.display()
            ),
        }
    }
    let Some((file_name, dirs)) = parts.split_last() else {
        bail!("{label} is not a regular file: {}", display_path.display());
    };
    let root_final = final_path_by_handle(root_dir).with_context(|| {
        format!(
            "resolving verified directory for {}",
            display_path.display()
        )
    })?;
    let mut walk = root_final.clone();
    let mut normalized_rel = PathBuf::new();
    // Retain every verified intermediate directory handle (opened without
    // `FILE_SHARE_DELETE`, alongside `root_dir`) across the leaf open and
    // post-open path verification so no directory in the chain can be renamed
    // or substituted mid-open.
    let mut dir_guards = Vec::with_capacity(dirs.len());
    for dir_name in dirs {
        walk.push(dir_name);
        normalized_rel.push(dir_name);
        dir_guards.push(open_intermediate_dir_nofollow(&walk, display_path)?);
    }
    normalized_rel.push(file_name);
    let candidate = walk.join(file_name);
    let (file, metadata) = open_regular_nofollow(&candidate, label)?;
    let file_final = final_path_by_handle(&file)
        .with_context(|| format!("verifying opened handle for {}", display_path.display()))?;
    let root_final_after = final_path_by_handle(root_dir)
        .with_context(|| format!("re-verifying directory for {}", display_path.display()))?;
    let stayed_exact = file_final
        .strip_prefix(&root_final_after)
        .ok()
        .is_some_and(|rel| rel == normalized_rel);
    drop(dir_guards);
    if !stayed_exact {
        bail!(
            "Refusing to follow symbolic link: {}",
            display_path.display()
        );
    }
    Ok((file, metadata))
}

fn read_nofollow(path: &Path) -> Result<Document> {
    match preview_nofollow(path)? {
        Preview::Text { document } => Ok(document),
        Preview::Image { path } => bail!("Document is an image, not editable text: {path}"),
        Preview::Binary { path } => bail!("Document is not UTF-8 text: {path}"),
        Preview::TooLarge { path } => bail!("Document exceeds the 2 MiB limit: {path}"),
    }
}

fn preview_from_open_file(
    mut file: std::fs::File,
    metadata: std::fs::Metadata,
    path: &Path,
) -> Result<Preview> {
    let resolved = path
        .to_str()
        .context("Document path is not UTF-8")?
        .to_owned();
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(12)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading document signature {}", path.display()))?;
    if image_mime(&bytes).is_some() {
        return Ok(Preview::Image { path: resolved });
    }
    if metadata.len() > MAX_BYTES as u64 {
        return Ok(Preview::TooLarge { path: resolved });
    }
    file.take((MAX_BYTES + 1 - bytes.len()) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading document {}", path.display()))?;
    if bytes.len() > MAX_BYTES {
        return Ok(Preview::TooLarge { path: resolved });
    }
    if bytes.contains(&0) {
        return Ok(Preview::Binary { path: resolved });
    }
    match String::from_utf8(bytes) {
        Ok(content) => Ok(Preview::Text {
            document: document(path, content)?,
        }),
        Err(_) => Ok(Preview::Binary { path: resolved }),
    }
}

fn preview_nofollow(path: &Path) -> Result<Preview> {
    let (file, metadata) = open_canonical_regular(path, "Document")?;
    preview_from_open_file(file, metadata, path)
}

fn read(path: &Path) -> Result<Document> {
    match preview(path)? {
        Preview::Text { document } => Ok(document),
        Preview::Image { path } => bail!("Document is an image, not editable text: {path}"),
        Preview::Binary { path } => bail!("Document is not UTF-8 text: {path}"),
        Preview::TooLarge { path } => bail!("Document exceeds the 2 MiB limit: {path}"),
    }
}

/// Re-canonicalizes `path`, opens the resolved regular file anchored to its
/// verified canonical parent directory without following a symlink swap, and
/// stamps `Document.path` with the verified canonical path.
fn preview(path: &Path) -> Result<Preview> {
    let canonical = canonicalize_document(path)?;
    let (file, metadata) = open_canonical_regular(&canonical, "Document")?;
    preview_from_open_file(file, metadata, &canonical)
}

fn document(path: &Path, content: String) -> Result<Document> {
    Ok(Document {
        path: path
            .to_str()
            .context("Document path is not UTF-8")?
            .to_owned(),
        hash: hex::encode(Sha256::digest(content.as_bytes())),
        content,
    })
}

struct Staged(Option<PathBuf>);

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(path) = &self.0
            && let Err(error) = fs_err::remove_file(path)
        {
            error!(path = %path.display(), %error, "removing staged document");
        }
    }
}

/// `path` on this machine: `~` and `~/…` under this daemon's home, so a path
/// written for a thread's host means that host's home, and any other
/// relative path from `cwd`.
fn join_path(path: &str, cwd: &str) -> PathBuf {
    let path = PathBuf::from(crate::machine::expand_home(path));
    if path.is_absolute() {
        path
    } else {
        Path::new(cwd).join(path)
    }
}

/// Every file under `workspace` that its ignore rules keep, as sorted
/// workspace-relative paths. Fails rather than returning a partial list.
pub fn scan(workspace: &Path, maximum_entries: usize, deadline: Instant) -> Result<Vec<String>> {
    let cwd = workspace.display();
    let root =
        fs_err::canonicalize(workspace).with_context(|| format!("opening workspace {cwd}"))?;
    if !root.is_dir() {
        bail!("Workspace is not a directory: {}", root.display());
    }
    let walker = WalkBuilder::new(&root)
        .hidden(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(move |entry| Instant::now() < deadline && entry.file_name() != ".git")
        .build();
    let mut paths = Vec::new();
    let mut bytes = 0;
    for (count, entry) in walker.enumerate() {
        if count >= maximum_entries {
            bail!("Workspace file scan exceeded {maximum_entries} entries: {cwd}");
        }
        if Instant::now() >= deadline {
            bail!("Workspace file scan exceeded its deadline: {cwd}");
        }
        let entry = entry.with_context(|| format!("scanning workspace {cwd}"))?;
        if let Some(error) = entry.error() {
            bail!(
                "Reading workspace ignore rules for {}: {error}",
                entry.path().display()
            );
        }
        let Some(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() && !(kind.is_symlink() && entry.path().is_file()) {
            continue;
        }
        let path = entry
            .path()
            .strip_prefix(&root)?
            .to_str()
            .with_context(|| format!("Workspace path is not UTF-8: {}", entry.path().display()))?
            .replace(std::path::MAIN_SEPARATOR, "/");
        bytes += path.len();
        if bytes > 32 * 1024 * 1024 {
            bail!("Workspace file paths exceeded 32 MiB: {cwd}");
        }
        paths.push(path);
    }
    if Instant::now() >= deadline {
        bail!("Workspace file scan exceeded its deadline: {cwd}");
    }
    paths.sort_unstable();
    debug!(%cwd, count = paths.len(), "listed workspace files");
    Ok(paths)
}

#[cfg(test)]
mod scan_tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn workspace_files_reject_exhausted_budgets_instead_of_returning_partial_results() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let cwd = root.path();
        fs_err::write(cwd.join("first.rs"), "")?;
        fs_err::write(cwd.join("second.rs"), "")?;
        assert!(scan(cwd, 2, Instant::now() + Duration::from_secs(5)).is_err());
        assert!(scan(cwd, 10, Instant::now()).is_err());
        assert_eq!(
            scan(cwd, 10, Instant::now() + Duration::from_secs(5))?,
            ["first.rs", "second.rs"]
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn watch_reports_new_canonical_path_when_replaced_with_symlink() -> Result<()> {
        use std::sync::mpsc;

        let root = tempfile::tempdir()?;
        let dir = std::fs::canonicalize(root.path())?;
        let a = dir.join("a.html");
        let b = dir.join("b.html");
        let same = dir.join("same.html");
        let shared_html = "<!doctype html><title>Same</title><body>v1</body>";
        fs_err::write(&a, shared_html)?;
        fs_err::write(&b, "<!doctype html><title>Same</title><body>from-b</body>")?;
        fs_err::write(&same, shared_html)?;

        let files = Files::default();
        let (tx, rx) = mpsc::channel();
        let initial = files.watch(
            a.to_str().unwrap(),
            dir.to_str().unwrap(),
            "tok-1".to_owned(),
            move |change| {
                let _ = tx.send(change);
            },
        )?;
        assert_eq!(PathBuf::from(&initial.path), a);

        // 1. Atomically replace watched a.html with a symlink to b.html (different bytes).
        let tmp_link = dir.join(".tmp-link-b");
        std::os::unix::fs::symlink(&b, &tmp_link)?;
        fs_err::rename(&tmp_link, &a)?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_b = false;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(change) = rx.recv_timeout(remaining) else {
                break;
            };
            if let Some(doc) = change.document
                && doc.content.contains("from-b")
            {
                assert_eq!(
                    Path::new(&doc.path),
                    b,
                    "watch must never emit b.html bytes under stale canonical path a.html"
                );
                saw_b = true;
                break;
            }
        }
        assert!(
            saw_b,
            "expected watch notification for symlink swap to b.html"
        );

        // 2. Atomically replace a.html with a symlink to same.html (identical bytes and hash).
        let tmp_link_same = dir.join(".tmp-link-same");
        std::os::unix::fs::symlink(&same, &tmp_link_same)?;
        fs_err::rename(&tmp_link_same, &a)?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_same = false;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(change) = rx.recv_timeout(remaining) else {
                break;
            };
            if let Some(doc) = change.document
                && Path::new(&doc.path) == same
            {
                assert_eq!(doc.content, shared_html);
                assert_eq!(doc.hash, initial.hash);
                saw_same = true;
                break;
            }
        }
        assert!(
            saw_same,
            "expected watch notification with canonical path same.html even when content/hash match"
        );

        files.unwatch("tok-1");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn preview_resolved_and_watch_confined_reject_ancestor_symlink_swap() -> Result<()> {
        let root = tempfile::tempdir()?;
        let base = std::fs::canonicalize(root.path())?;
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        fs_err::create_dir_all(&dir_a)?;
        fs_err::create_dir_all(&dir_b)?;
        let page_a = dir_a.join("page.html");
        let page_b = dir_b.join("page.html");
        fs_err::write(&page_a, "<title>Same</title><body>from-a</body>")?;
        fs_err::write(&page_b, "<title>Same</title><body>from-b</body>")?;

        let files = Files::default();
        let before = files.read_resolved(&page_a)?;
        assert_eq!(Path::new(&before.path), page_a);
        assert!(before.content.contains("from-a"));

        // Replace directory `a` with a symlink pointing to directory `b`.
        let moved_a = base.join("a-old");
        fs_err::rename(&dir_a, &moved_a)?;
        std::os::unix::fs::symlink(&dir_b, &dir_a)?;

        // Both preview_resolved and read_resolved MUST reject the ancestor symlink
        // rather than returning b/page.html bytes stamped with a/page.html.
        assert!(
            files.preview_resolved(&page_a).is_err(),
            "preview_resolved must reject ancestor directory symlink swap"
        );
        assert!(
            files.read_resolved(&page_a).is_err(),
            "read_resolved must reject ancestor directory symlink swap"
        );
        // watch_confined with a permissive confinement callback MUST still reject.
        assert!(
            files
                .watch_confined(&page_a, "confined-tok".to_owned(), |_| Ok(()), |_| {})
                .is_err(),
            "watch_confined must reject ancestor directory symlink swap"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn canonical_reads_succeed_under_search_only_parent_directory() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir()?;
        let base = std::fs::canonicalize(root.path())?;
        let search_only = base.join("search-only");
        fs_err::create_dir_all(&search_only)?;
        let file = search_only.join("page.html");
        fs_err::write(&file, "<title>Search Only</title><body>ok</body>")?;
        fs_err::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;

        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = fs_err::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
        }
        let _restore = RestoreMode(search_only.clone());
        fs_err::set_permissions(&search_only, std::fs::Permissions::from_mode(0o111))?;

        let files = Files::default();
        let doc = files.read(file.to_str().unwrap(), base.to_str().unwrap())?;
        assert_eq!(Path::new(&doc.path), file);
        assert!(doc.content.contains("ok"));

        let resolved = files.read_resolved(&file)?;
        assert_eq!(Path::new(&resolved.path), file);
        assert!(resolved.content.contains("ok"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn canonical_reads_reject_multi_level_ancestor_symlink_and_concurrent_flips() -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = tempfile::tempdir()?;
        let base = std::fs::canonicalize(root.path())?;
        let dir_a = base.join("a");
        let dir_a_sub = dir_a.join("sub");
        let dir_b = base.join("b");
        let dir_b_sub = dir_b.join("sub");
        fs_err::create_dir_all(&dir_a_sub)?;
        fs_err::create_dir_all(&dir_b_sub)?;
        let page_a = dir_a_sub.join("page.html");
        let page_b = dir_b_sub.join("page.html");
        fs_err::write(&page_a, "<title>Same</title><body>from-a</body>")?;
        fs_err::write(&page_b, "<title>Same</title><body>from-b</body>")?;

        let files = Files::default();

        // 1. Deterministic grandparent symlink swap: `a` -> `b` while opening `a/sub/page.html`.
        let saved_a = base.join("a-saved");
        fs_err::rename(&dir_a, &saved_a)?;
        std::os::unix::fs::symlink(&dir_b, &dir_a)?;
        assert!(
            files.read_resolved(&page_a).is_err(),
            "read_resolved must reject grandparent symlink swap"
        );
        assert!(
            files.preview_resolved(&page_a).is_err(),
            "preview_resolved must reject grandparent symlink swap"
        );
        let ordinary = files.read(page_a.to_str().unwrap(), base.to_str().unwrap())?;
        assert_eq!(Path::new(&ordinary.path), page_b);
        assert!(ordinary.content.contains("from-b"));

        // Restore `a` for concurrent swap stress test.
        fs_err::remove_file(&dir_a)?;
        fs_err::rename(&saved_a, &dir_a)?;

        // 2. Concurrent grandparent flip between real `a` and symlink `a -> b`:
        //    no read may EVER return `from-b` stamped with `a/sub/page.html`.
        let stop = Arc::new(AtomicBool::new(false));
        let flip_stop = stop.clone();
        let flip_dir_a = dir_a.clone();
        let flip_dir_b = dir_b.clone();
        let flip_saved = base.join("a-flip-saved");
        let page_a_saved = flip_saved.join("sub").join("page.html");
        let flipper = std::thread::spawn(move || {
            while !flip_stop.load(Ordering::Relaxed) {
                if fs_err::rename(&flip_dir_a, &flip_saved).is_ok() {
                    let _ = std::os::unix::fs::symlink(&flip_dir_b, &flip_dir_a);
                    let _ = fs_err::remove_file(&flip_dir_a);
                    let _ = fs_err::rename(&flip_saved, &flip_dir_a);
                }
            }
        });

        let base_str = base.to_str().unwrap();
        let page_a_str = page_a.to_str().unwrap();
        for _ in 0..400 {
            if let Ok(doc) = files.read_resolved(&page_a) {
                assert_eq!(Path::new(&doc.path), page_a);
                assert!(
                    doc.content.contains("from-a"),
                    "read_resolved leaked b's bytes under a's path"
                );
            }
            if let Ok(doc) = files.read(page_a_str, base_str) {
                if doc.content.contains("from-b") {
                    assert_eq!(
                        Path::new(&doc.path),
                        page_b,
                        "ordinary read leaked b's bytes under a's path"
                    );
                } else {
                    assert!(
                        doc.content.contains("from-a"),
                        "ordinary read returned unexpected content: {}",
                        doc.content
                    );
                    // On macOS, `canonicalize` (`realpath` / `F_GETPATH`) can observe the
                    // flipper's concurrent `rename(a, a-flip-saved)` of the opened inode,
                    // returning `a-flip-saved/sub/page.html` — still `a`'s file, never `b`'s.
                    let doc_path = Path::new(&doc.path);
                    assert!(
                        doc_path == page_a || doc_path == page_a_saved,
                        "ordinary read stamped a's bytes with unexpected path: {}",
                        doc.path
                    );
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        flipper.join().expect("flipper thread panicked");
        assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::CANONICAL_DOCUMENT_PATHS));
        Ok(())
    }

    #[tokio::test]
    async fn read_image_handles_absolute_forward_slash_and_relative_paths() -> Result<()> {
        let root = tempfile::tempdir()?;
        let sub = root.path().join("sub");
        fs_err::create_dir_all(&sub)?;
        let file = sub.join("shot.png");
        let png_bytes = b"\x89PNG\r\n\x1a\npayload";
        fs_err::write(&file, png_bytes)?;

        let expected =
            river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&file)?);
        let expected_str = expected.to_str().context("canonical path")?;
        let cwd = root.path().to_str().context("root path")?;
        let forward = expected_str.replace('\\', "/");
        let relative = if cfg!(windows) {
            r"sub\shot.png"
        } else {
            "sub/shot.png"
        };

        for (requested, request_cwd) in [
            (expected_str, ""),
            (expected_str, cwd),
            (forward.as_str(), ""),
            (forward.as_str(), cwd),
            (relative, cwd),
        ] {
            let image = read_image(requested.to_owned(), request_cwd.to_owned()).await?;
            assert_eq!(image.path, expected_str);
            assert!(!image.path.starts_with(r"\\?\"));
            let encoded = image
                .url
                .strip_prefix("data:image/png;base64,")
                .context("PNG data URL")?;
            assert_eq!(STANDARD.decode(encoded)?, png_bytes);
        }
        Ok(())
    }
}
