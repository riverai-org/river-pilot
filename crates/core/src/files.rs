#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use ignore::{
    WalkBuilder,
    gitignore::{Gitignore, GitignoreBuilder},
};
use notify::{EventKind, RecursiveMode};
use parking_lot::Mutex;
#[cfg(unix)]
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tracing::{debug, error};
use uuid::Uuid;

use crate::{app::Platform, dir_watch::DirWatcher};

const MAX_BYTES: usize = 2 * 1024 * 1024;
/// The largest HTML page read. A page that carries its own images or code is
/// often past what the editor takes; a window shows it, and does not edit it.
const MAX_PAGE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_PDF_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_MEDIA_SLICE_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_ATTACHMENT_SLICE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PDF_SLICE_BYTES: usize = MAX_ATTACHMENT_SLICE_BYTES;
pub use river_pilot_harness::video::video_type;

#[derive(Default)]
pub struct Files {
    io: Arc<Mutex<()>>,
    /// Held shared by each save and rename, and exclusively while where
    /// document paths lead is changed (`quiesced`).
    paths: parking_lot::RwLock<()>,
    watchers: Mutex<HashMap<String, DirWatcher>>,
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

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttachmentPreview {
    Image {
        path: String,
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
    },
    Text {
        path: String,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
    },
    Binary {
        path: String,
        size: u64,
    },
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MediaSlice {
    pub path: String,
    pub media_type: String,
    pub total_bytes: u64,
    pub offset: u64,
    pub bytes_base64: String,
    pub eof: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentSlice {
    pub path: String,
    pub total_bytes: u64,
    pub offset: u64,
    pub bytes_base64: String,
    pub eof: bool,
    pub revision: String,
}

pub type PdfSlice = AttachmentSlice;

impl AttachmentPreview {
    pub fn path(&self) -> &str {
        match self {
            Self::Image { path, .. } | Self::Text { path, .. } | Self::Binary { path, .. } => path,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Preview {
    Text {
        document: Document,
    },
    Image {
        path: String,
    },
    Pdf {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
    Binary {
        path: String,
    },
    TooLarge {
        path: String,
    },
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

const MAX_WORKSPACE_ENTRIES: usize = 250_000;
const MAX_WORKSPACE_PATHS_BYTES: usize = 32 * 1024 * 1024;
const WORKSPACE_CACHE_TTL: Duration = Duration::from_secs(60);
const WORKSPACE_CACHE_MAX_ENTRIES: usize = 64;
const WORKSPACE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_RESOLVE_BASENAMES: usize = 1_000;
const MAX_BASENAME_BYTES: usize = 255;

/// A workspace file listing stored as one contiguous NUL-delimited buffer of
/// sorted, deduplicated workspace-relative paths alongside its SHA-256 content
/// identity (`etag`). Keeping one buffer instead of `Vec<String>` avoids ~100k
/// per-string heap allocations in the daemon cache for large monorepos.
#[derive(Clone, Debug)]
pub struct WorkspaceListing {
    blob: Arc<str>,
    count: usize,
    pub etag: String,
}

impl WorkspaceListing {
    fn from_sorted_paths(paths: &[String]) -> Self {
        let total_len: usize = paths
            .iter()
            .map(String::len)
            .sum::<usize>()
            .saturating_add(paths.len().saturating_sub(1));
        let mut blob = String::with_capacity(total_len);
        for (idx, path) in paths.iter().enumerate() {
            if idx > 0 {
                blob.push('\0');
            }
            blob.push_str(path);
        }
        let etag = Sha256::digest(blob.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            blob: Arc::from(blob),
            count: paths.len(),
            etag,
        }
    }

    /// Materializes the sorted workspace-relative paths.
    pub fn paths(&self) -> Vec<String> {
        if self.count == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(self.count);
        out.extend(self.blob.split('\0').map(str::to_owned));
        out
    }

    /// Resolves only the requested basenames against this listing with the same
    /// semantics as the desktop `buildBasenameIndex`:
    /// - `Some(path)`: exact root-level file (beats nested duplicates) or a
    ///   unique nested match;
    /// - `None`: ambiguous basename present in more than one directory;
    /// - omitted: basename not present in this workspace.
    pub fn resolve_basenames(&self, names: &[String]) -> BTreeMap<String, Option<String>> {
        if self.count == 0 || names.is_empty() {
            return BTreeMap::new();
        }
        #[derive(Clone, Copy)]
        enum Match<'a> {
            Root(&'a str),
            Unique(&'a str),
            Ambiguous,
        }
        let mut wanted: HashMap<&str, Option<Match<'_>>> = HashMap::with_capacity(names.len());
        let mut min_len = usize::MAX;
        let mut max_len = 0usize;
        for name in names {
            if name.is_empty() || name.contains('/') || name.contains('\\') {
                continue;
            }
            min_len = min_len.min(name.len());
            max_len = max_len.max(name.len());
            wanted.entry(name.as_str()).or_insert(None);
        }
        if wanted.is_empty() {
            return BTreeMap::new();
        }
        for raw in self.blob.split('\0') {
            let path = raw.strip_prefix("./").unwrap_or(raw);
            let (nested, base) = match path.rfind('/') {
                Some(idx) => (true, &path[idx + 1..]),
                None => (false, path),
            };
            if base.len() < min_len || base.len() > max_len {
                continue;
            }
            let Some(slot) = wanted.get_mut(base) else {
                continue;
            };
            if !nested {
                *slot = Some(Match::Root(path));
            } else {
                match slot {
                    None => *slot = Some(Match::Unique(path)),
                    Some(Match::Unique(_)) => *slot = Some(Match::Ambiguous),
                    Some(Match::Root(_)) | Some(Match::Ambiguous) => {}
                }
            }
        }
        let mut resolved = BTreeMap::new();
        for (name, matched) in wanted {
            match matched {
                Some(Match::Root(path) | Match::Unique(path)) => {
                    resolved.insert(name.to_owned(), Some(path.to_owned()));
                }
                Some(Match::Ambiguous) => {
                    resolved.insert(name.to_owned(), None);
                }
                None => {}
            }
        }
        resolved
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitStamp {
    index: Option<FileStamp>,
    head_file: Option<FileStamp>,
    head_content: Option<String>,
    head_ref: Option<FileStamp>,
    head_target_oid: Option<String>,
    packed_refs: Option<FileStamp>,
    work_tree_gitignore: Option<FileStamp>,
    root_gitignore: Option<FileStamp>,
    work_tree_dot_ignore: Option<FileStamp>,
    root_dot_ignore: Option<FileStamp>,
    info_exclude: Option<FileStamp>,
    sparse_checkout: Option<FileStamp>,
}

#[derive(Clone, Debug)]
struct GitRepo {
    work_tree: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
}

fn read_bounded_text(path: &Path, limit: u64) -> Option<String> {
    let file = fs_err::File::open(path).ok()?;
    let mut text = String::new();
    file.take(limit).read_to_string(&mut text).ok()?;
    Some(text)
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs_err::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    if let Some(raw) = read_bounded_text(&git_dir.join("commondir"), 4096) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = Path::new(trimmed);
            let joined = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                git_dir.join(candidate)
            };
            if let Ok(canon) = fs_err::canonicalize(&joined) {
                return canon;
            }
        }
    }
    git_dir.to_path_buf()
}

fn find_git_repo(root: &Path) -> Option<GitRepo> {
    for dir in root.ancestors() {
        let dot_git = dir.join(".git");
        let Ok(meta) = fs_err::symlink_metadata(&dot_git) else {
            continue;
        };
        let git_dir = if meta.is_dir() {
            dot_git
        } else if meta.is_file() {
            let raw = read_bounded_text(&dot_git, 4096)?;
            let rest = raw.trim().strip_prefix("gitdir:")?.trim();
            if rest.is_empty() {
                return None;
            }
            let candidate = Path::new(rest);
            let joined = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                dir.join(candidate)
            };
            fs_err::canonicalize(&joined).ok()?
        } else {
            return None;
        };
        if !git_dir.join("HEAD").is_file() {
            return None;
        }
        let common_dir = resolve_common_dir(&git_dir);
        return Some(GitRepo {
            work_tree: dir.to_path_buf(),
            git_dir,
            common_dir,
        });
    }
    None
}

impl GitRepo {
    fn stamp(&self, root: &Path) -> GitStamp {
        let head_path = self.git_dir.join("HEAD");
        let head_file = file_stamp(&head_path);
        let head_content = read_bounded_text(&head_path, 512).map(|s| s.trim().to_owned());
        let (head_ref, head_target_oid) = match head_content
            .as_deref()
            .and_then(|s| s.strip_prefix("ref:"))
            .map(str::trim)
            .filter(|r| !r.is_empty() && !r.contains(".."))
        {
            Some(ref_name) => {
                let local_ref = self.git_dir.join(ref_name);
                let ref_path = if local_ref.is_file() {
                    local_ref
                } else {
                    self.common_dir.join(ref_name)
                };
                (
                    file_stamp(&ref_path),
                    read_bounded_text(&ref_path, 128).map(|s| s.trim().to_owned()),
                )
            }
            None => (None, None),
        };
        GitStamp {
            index: file_stamp(&self.git_dir.join("index")),
            head_file,
            head_content,
            head_ref,
            head_target_oid,
            packed_refs: file_stamp(&self.common_dir.join("packed-refs")),
            work_tree_gitignore: file_stamp(&self.work_tree.join(".gitignore")),
            root_gitignore: (root != self.work_tree)
                .then(|| file_stamp(&root.join(".gitignore")))
                .flatten(),
            work_tree_dot_ignore: file_stamp(&self.work_tree.join(".ignore")),
            root_dot_ignore: (root != self.work_tree)
                .then(|| file_stamp(&root.join(".ignore")))
                .flatten(),
            info_exclude: file_stamp(&self.common_dir.join("info").join("exclude")),
            sparse_checkout: file_stamp(&self.git_dir.join("info").join("sparse-checkout"))
                .or_else(|| file_stamp(&self.common_dir.join("info").join("sparse-checkout"))),
        }
    }
}

struct CachedWorkspace {
    stamp: GitStamp,
    submodules: Vec<(PathBuf, GitRepo, GitStamp)>,
    ignore_files: Vec<(PathBuf, Option<FileStamp>)>,
    listing: WorkspaceListing,
    cached_at: Instant,
    last_used: u64,
    bytes: usize,
}

enum CacheHit {
    Ready(WorkspaceListing),
    VerifyAux {
        listing: WorkspaceListing,
        submodules: Vec<(PathBuf, GitRepo, GitStamp)>,
        ignore_files: Vec<(PathBuf, Option<FileStamp>)>,
    },
}

#[derive(Default)]
struct WorkspaceCache {
    entries: HashMap<PathBuf, CachedWorkspace>,
    total_bytes: usize,
    clock: u64,
}

impl WorkspaceCache {
    fn get(&mut self, root: &Path, stamp: &GitStamp) -> Option<CacheHit> {
        let entry = self.entries.get_mut(root)?;
        if entry.stamp != *stamp || entry.cached_at.elapsed() >= WORKSPACE_CACHE_TTL {
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        if entry.submodules.is_empty() && entry.ignore_files.is_empty() {
            Some(CacheHit::Ready(entry.listing.clone()))
        } else {
            Some(CacheHit::VerifyAux {
                listing: entry.listing.clone(),
                submodules: entry.submodules.clone(),
                ignore_files: entry.ignore_files.clone(),
            })
        }
    }

    fn insert(
        &mut self,
        root: PathBuf,
        stamp: GitStamp,
        submodules: Vec<(PathBuf, GitRepo, GitStamp)>,
        ignore_files: Vec<(PathBuf, Option<FileStamp>)>,
        listing: WorkspaceListing,
    ) {
        let bytes = listing.blob.len();
        if let Some(old) = self.entries.remove(&root) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        if bytes > WORKSPACE_CACHE_MAX_BYTES {
            return;
        }
        self.clock = self.clock.wrapping_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(
            root.clone(),
            CachedWorkspace {
                stamp,
                submodules,
                ignore_files,
                listing,
                cached_at: Instant::now(),
                last_used: self.clock,
                bytes,
            },
        );
        while self.entries.len() > WORKSPACE_CACHE_MAX_ENTRIES
            || self.total_bytes > WORKSPACE_CACHE_MAX_BYTES
        {
            let Some(victim) = self
                .entries
                .iter()
                .filter(|(key, _)| *key != &root)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
    }
}

async fn check_cache(root: &Path, stamp: &GitStamp) -> Option<WorkspaceListing> {
    let hit = WORKSPACE_CACHE.lock().get(root, stamp)?;
    match hit {
        CacheHit::Ready(listing) => Some(listing),
        CacheHit::VerifyAux {
            listing,
            submodules,
            ignore_files,
        } => {
            let valid = tokio::task::spawn_blocking(move || {
                submodules
                    .into_iter()
                    .all(|(sub_root, sub_repo, sub_stamp)| sub_repo.stamp(&sub_root) == sub_stamp)
                    && ignore_files
                        .into_iter()
                        .all(|(path, expected)| file_stamp(&path) == expected)
            })
            .await
            .unwrap_or(false);
            valid.then_some(listing)
        }
    }
}

static WORKSPACE_CACHE: LazyLock<Mutex<WorkspaceCache>> = LazyLock::new(Default::default);
static WORKSPACE_SCANS: LazyLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

struct ScanLockGuard {
    root: PathBuf,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl ScanLockGuard {
    fn acquire(root: PathBuf) -> Self {
        let lock = {
            let mut scans = WORKSPACE_SCANS.lock();
            scans
                .entry(root.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        Self { root, lock }
    }
}

impl Drop for ScanLockGuard {
    fn drop(&mut self) {
        let mut scans = WORKSPACE_SCANS.lock();
        if let Some(entry) = scans.get(&self.root)
            && Arc::ptr_eq(entry, &self.lock)
            && Arc::strong_count(entry) == 2
        {
            scans.remove(&self.root);
        }
    }
}

enum GitScanError {
    Budget(anyhow::Error),
    Unavailable(anyhow::Error),
}

struct GitScanResult {
    paths: Vec<String>,
    submodules: Vec<(PathBuf, GitRepo, GitStamp)>,
    ignore_files: Vec<(PathBuf, Option<FileStamp>)>,
}

fn is_safe_workspace_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') {
        return false;
    }
    if rel.split('/').any(|seg| matches!(seg, "" | "." | "..")) {
        return false;
    }
    Path::new(rel)
        .components()
        .all(|component| matches!(component, std::path::Component::Normal(_)))
}

struct DirIgnoreRules {
    dot_ignore: Option<Gitignore>,
    gitignore: Option<Gitignore>,
}

struct WorkspaceIgnoreRules {
    dirs: HashMap<String, DirIgnoreRules>,
    ancestors: Vec<DirIgnoreRules>,
    info_exclude: Option<Gitignore>,
    global: Gitignore,
    watched_files: Vec<(PathBuf, Option<FileStamp>)>,
}

fn load_gitignore_file(base_dir: &Path, rule_file: &Path) -> Option<Gitignore> {
    if !rule_file.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(base_dir);
    let _ = builder.add(rule_file);
    builder.build().ok()
}

fn match_dir_rules(rules: &DirIgnoreRules, full: &Path, is_dir: bool) -> Option<bool> {
    if let Some(m) = &rules.dot_ignore {
        match m.matched(full, is_dir) {
            ignore::Match::Ignore(_) => return Some(true),
            ignore::Match::Whitelist(_) => return Some(false),
            ignore::Match::None => {}
        }
    }
    if let Some(m) = &rules.gitignore {
        match m.matched(full, is_dir) {
            ignore::Match::Ignore(_) => return Some(true),
            ignore::Match::Whitelist(_) => return Some(false),
            ignore::Match::None => {}
        }
    }
    None
}

impl WorkspaceIgnoreRules {
    fn build(root: &Path, git_repo: &GitRepo, verified_dirs: &[String]) -> Self {
        let mut dirs = HashMap::new();
        let mut watched_files = Vec::new();
        for dir_rel in verified_dirs {
            let dir_path = if dir_rel.is_empty() {
                root.to_path_buf()
            } else {
                root.join(dir_rel)
            };
            let dot_ignore_path = dir_path.join(".ignore");
            let gitignore_path = dir_path.join(".gitignore");
            let dot_ignore = load_gitignore_file(&dir_path, &dot_ignore_path);
            let gitignore = load_gitignore_file(&dir_path, &gitignore_path);
            if dot_ignore.is_some() {
                let stamp = file_stamp(&dot_ignore_path);
                watched_files.push((dot_ignore_path, stamp));
            }
            if gitignore.is_some() {
                let stamp = file_stamp(&gitignore_path);
                watched_files.push((gitignore_path, stamp));
            }
            if dot_ignore.is_some() || gitignore.is_some() {
                dirs.insert(
                    dir_rel.clone(),
                    DirIgnoreRules {
                        dot_ignore,
                        gitignore,
                    },
                );
            }
        }
        let mut ancestors = Vec::new();
        for anc in root.ancestors().skip(1) {
            if !anc.starts_with(&git_repo.work_tree) {
                break;
            }
            let dot_ignore_path = anc.join(".ignore");
            let gitignore_path = anc.join(".gitignore");
            let dot_ignore = load_gitignore_file(anc, &dot_ignore_path);
            let gitignore = load_gitignore_file(anc, &gitignore_path);
            if dot_ignore.is_some() {
                let stamp = file_stamp(&dot_ignore_path);
                watched_files.push((dot_ignore_path, stamp));
            }
            if gitignore.is_some() {
                let stamp = file_stamp(&gitignore_path);
                watched_files.push((gitignore_path, stamp));
            }
            if dot_ignore.is_some() || gitignore.is_some() {
                ancestors.push(DirIgnoreRules {
                    dot_ignore,
                    gitignore,
                });
            }
        }
        let exclude_path = git_repo.common_dir.join("info").join("exclude");
        let info_exclude = load_gitignore_file(&git_repo.work_tree, &exclude_path);
        let (global, _) = Gitignore::global();
        Self {
            dirs,
            ancestors,
            info_exclude,
            global,
            watched_files,
        }
    }

    fn is_entry_ignored(&self, root: &Path, rel: &str, is_dir: bool) -> bool {
        let full = root.join(rel);
        let mut parent = rel.rfind('/').map(|idx| &rel[..idx]);
        loop {
            let key = parent.unwrap_or("");
            if let Some(rules) = self.dirs.get(key)
                && let Some(ignored) = match_dir_rules(rules, &full, is_dir)
            {
                return ignored;
            }
            match parent {
                Some(p) => parent = p.rfind('/').map(|idx| &p[..idx]),
                None => break,
            }
        }
        for rules in &self.ancestors {
            if let Some(ignored) = match_dir_rules(rules, &full, is_dir) {
                return ignored;
            }
        }
        if let Some(m) = &self.info_exclude {
            match m.matched(&full, is_dir) {
                ignore::Match::Ignore(_) => return true,
                ignore::Match::Whitelist(_) => return false,
                ignore::Match::None => {}
            }
        }
        matches!(self.global.matched(&full, is_dir), ignore::Match::Ignore(_))
    }

    fn dir_is_ignored(&self, root: &Path, dir: &str, cache: &mut HashMap<String, bool>) -> bool {
        if dir.is_empty() {
            return false;
        }
        if let Some(&ignored) = cache.get(dir) {
            return ignored;
        }
        let parent_ignored = match dir.rfind('/') {
            Some(idx) => self.dir_is_ignored(root, &dir[..idx], cache),
            None => false,
        };
        let ignored = parent_ignored || self.is_entry_ignored(root, dir, true);
        cache.insert(dir.to_owned(), ignored);
        ignored
    }
}

fn dir_has_no_symlink_ancestors(root: &Path, dir: &str, cache: &mut HashMap<String, bool>) -> bool {
    if dir.is_empty() {
        return true;
    }
    if let Some(&ok) = cache.get(dir) {
        return ok;
    }
    let parent_ok = match dir.rfind('/') {
        Some(idx) => dir_has_no_symlink_ancestors(root, &dir[..idx], cache),
        None => true,
    };
    let ok = parent_ok
        && std::fs::symlink_metadata(root.join(dir))
            .map(|meta| meta.file_type().is_dir())
            .unwrap_or(false);
    cache.insert(dir.to_owned(), ok);
    ok
}

fn filter_git_candidates_chunk(
    root: &Path,
    candidates: &[&str],
    dir_ok: &HashMap<String, bool>,
    ignore_rules: &WorkspaceIgnoreRules,
    deadline: Instant,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut kept = Vec::with_capacity(candidates.len());
    let mut submodules = Vec::new();
    let mut dir_ignored = HashMap::new();
    for (idx, rel) in candidates.iter().enumerate() {
        if idx % 256 == 0 && Instant::now() >= deadline {
            bail!(
                "Workspace file scan exceeded its deadline: {}",
                root.display()
            );
        }
        let parent = rel.rfind('/').map(|slash| &rel[..slash]).unwrap_or("");
        if !parent.is_empty() && !dir_ok.get(parent).copied().unwrap_or(false) {
            continue;
        }
        if ignore_rules.dir_is_ignored(root, parent, &mut dir_ignored) {
            continue;
        }
        let full = root.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_file() || (ft.is_symlink() && full.is_file()) {
            if !ignore_rules.is_entry_ignored(root, rel, false) {
                kept.push((*rel).to_owned());
            }
        } else if ft.is_dir()
            && full.join(".git").exists()
            && !ignore_rules.is_entry_ignored(root, rel, true)
        {
            submodules.push((*rel).to_owned());
        }
    }
    Ok((kept, submodules))
}

fn has_dot_ignore_in_ancestors(root: &Path) -> bool {
    root.ancestors().any(|dir| dir.join(".ignore").is_file())
}

fn filter_and_expand_git_stdout(
    root: &Path,
    git_repo: &GitRepo,
    stdout: &[u8],
    maximum_entries: usize,
    max_bytes: usize,
    deadline: Instant,
) -> std::result::Result<GitScanResult, GitScanError> {
    let mut candidates = Vec::new();
    for raw in stdout.split(|&b| b == 0) {
        let raw = raw.strip_suffix(b"/").unwrap_or(raw);
        if raw.is_empty() {
            continue;
        }
        let rel = std::str::from_utf8(raw)
            .with_context(|| format!("Workspace path is not UTF-8 under {}", root.display()))
            .map_err(GitScanError::Budget)?;
        if !is_safe_workspace_rel_path(rel) {
            continue;
        }
        candidates.push(rel);
    }
    candidates.sort_unstable();
    candidates.dedup();

    // Verify all ancestor directories once (rejecting any symlinked directory
    // ancestors) and collect verified directories so `.ignore` / `.gitignore`
    // rules are loaded even when the rule files themselves are gitignored.
    let mut dir_ok = HashMap::new();
    let mut verified_dirs = vec![String::new()];
    let mut seen_dirs = HashSet::new();
    seen_dirs.insert("");
    for (idx, rel) in candidates.iter().enumerate() {
        if idx % 256 == 0 && Instant::now() >= deadline {
            return Err(GitScanError::Budget(anyhow::anyhow!(
                "Workspace file scan exceeded its deadline: {}",
                root.display()
            )));
        }
        let mut cur = rel.rfind('/').map(|slash| &rel[..slash]);
        while let Some(dir) = cur {
            if !seen_dirs.insert(dir) {
                break;
            }
            if dir_has_no_symlink_ancestors(root, dir, &mut dir_ok) {
                verified_dirs.push(dir.to_owned());
            }
            cur = dir.rfind('/').map(|slash| &dir[..slash]);
        }
    }
    let ignore_rules = WorkspaceIgnoreRules::build(root, git_repo, &verified_dirs);
    if ignore_rules
        .dirs
        .values()
        .chain(ignore_rules.ancestors.iter())
        .any(|rules| rules.dot_ignore.is_some())
    {
        return Err(GitScanError::Unavailable(anyhow::anyhow!(
            "Workspace contains .ignore rules; falling back to directory walk"
        )));
    }

    let workers = if candidates.len() >= 2_048 {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .clamp(1, 8)
    } else {
        1
    };

    let (mut paths, submodules_rel) = if workers == 1 {
        filter_git_candidates_chunk(root, &candidates, &dir_ok, &ignore_rules, deadline)
            .map_err(GitScanError::Budget)?
    } else {
        let chunk_size = candidates.len().div_ceil(workers);
        std::thread::scope(|scope| -> Result<(Vec<String>, Vec<String>)> {
            let mut handles = Vec::with_capacity(workers);
            let dir_ok_ref = &dir_ok;
            let ignore_ref = &ignore_rules;
            for chunk in candidates.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    filter_git_candidates_chunk(root, chunk, dir_ok_ref, ignore_ref, deadline)
                }));
            }
            let mut all_paths = Vec::with_capacity(candidates.len());
            let mut all_submodules = Vec::new();
            for handle in handles {
                let (chunk_paths, chunk_subs) = handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("Workspace file filter thread panicked"))??;
                all_paths.extend(chunk_paths);
                all_submodules.extend(chunk_subs);
            }
            Ok((all_paths, all_submodules))
        })
        .map_err(GitScanError::Budget)?
    };

    if paths.len() > maximum_entries {
        return Err(GitScanError::Budget(anyhow::anyhow!(
            "Workspace file scan exceeded {maximum_entries} entries: {}",
            root.display()
        )));
    }
    let mut bytes = 0usize;
    for path in &paths {
        bytes = bytes.saturating_add(path.len());
        if bytes > max_bytes {
            return Err(GitScanError::Budget(anyhow::anyhow!(
                "Workspace file paths exceeded {max_bytes} bytes: {}",
                root.display()
            )));
        }
    }

    let mut submodule_stamps = Vec::with_capacity(submodules_rel.len());
    let had_submodules = !submodules_rel.is_empty();
    for sub_rel in submodules_rel {
        if Instant::now() >= deadline {
            return Err(GitScanError::Budget(anyhow::anyhow!(
                "Workspace file scan exceeded its deadline: {}",
                root.display()
            )));
        }
        let sub_root = root.join(&sub_rel);
        let remaining_entries = maximum_entries.saturating_sub(paths.len());
        if remaining_entries == 0 {
            return Err(GitScanError::Budget(anyhow::anyhow!(
                "Workspace file scan exceeded {maximum_entries} entries: {}",
                root.display()
            )));
        }
        let remaining_bytes = max_bytes.saturating_sub(bytes);
        let prefix_bytes = sub_rel.len().saturating_add(1);
        if let Ok(canon_sub) = fs_err::canonicalize(&sub_root)
            && let Some(sub_repo) = find_git_repo(&canon_sub)
        {
            let sub_stamp = sub_repo.stamp(&canon_sub);
            submodule_stamps.push((canon_sub, sub_repo, sub_stamp));
        }
        let sub_paths = scan_with_budget(
            &sub_root,
            remaining_entries,
            remaining_bytes,
            prefix_bytes,
            deadline,
        )
        .map_err(GitScanError::Budget)?;
        for child in sub_paths {
            let prefixed = format!("{sub_rel}/{child}");
            bytes = bytes.saturating_add(prefixed.len());
            if bytes > max_bytes {
                return Err(GitScanError::Budget(anyhow::anyhow!(
                    "Workspace file paths exceeded {max_bytes} bytes: {}",
                    root.display()
                )));
            }
            paths.push(prefixed);
        }
    }

    if had_submodules {
        paths.sort_unstable();
        paths.dedup();
    }
    if paths.len() > maximum_entries {
        return Err(GitScanError::Budget(anyhow::anyhow!(
            "Workspace file scan exceeded {maximum_entries} entries: {}",
            root.display()
        )));
    }
    debug!(cwd = %root.display(), count = paths.len(), "listed workspace files via git");
    Ok(GitScanResult {
        paths,
        submodules: submodule_stamps,
        ignore_files: ignore_rules.watched_files,
    })
}

async fn git_scan(
    root: &Path,
    git_repo: &GitRepo,
    maximum_entries: usize,
    max_bytes: usize,
    deadline: Instant,
) -> std::result::Result<GitScanResult, GitScanError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(GitScanError::Budget(anyhow::anyhow!(
            "Workspace file scan exceeded its deadline: {}",
            root.display()
        )));
    }
    let root_for_ignore = root.to_path_buf();
    let has_ancestor_ignore =
        tokio::task::spawn_blocking(move || has_dot_ignore_in_ancestors(&root_for_ignore))
            .await
            .unwrap_or(false);
    if has_ancestor_ignore {
        return Err(GitScanError::Unavailable(anyhow::anyhow!(
            "Workspace has ancestor .ignore rules; falling back to directory walk"
        )));
    }
    let cwd = root
        .to_str()
        .ok_or_else(|| GitScanError::Unavailable(anyhow::anyhow!("Workspace path is not UTF-8")))?;
    let max_nul_records = maximum_entries.saturating_mul(4);
    let max_stdout_bytes = max_bytes.saturating_add(max_nul_records);
    let operation = crate::credentials::Operation::new();
    let stdout = match crate::git::run_inspect_bounded(
        &operation,
        remaining,
        cwd,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--exclude=!.ignore",
            "-z",
        ],
        max_stdout_bytes,
        max_nul_records,
    )
    .await
    {
        Ok(stdout) => stdout,
        Err(crate::workflow::BoundedOutputError::Budget(error)) => {
            return Err(GitScanError::Budget(error));
        }
        Err(crate::workflow::BoundedOutputError::Failed(error)) => {
            return Err(if Instant::now() >= deadline {
                GitScanError::Budget(error)
            } else {
                GitScanError::Unavailable(error)
            });
        }
    };

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(GitScanError::Budget(anyhow::anyhow!(
            "Workspace file scan exceeded its deadline: {}",
            root.display()
        )));
    }
    let root_owned = root.to_path_buf();
    let repo_owned = git_repo.clone();
    tokio::time::timeout(
        remaining,
        tokio::task::spawn_blocking(move || {
            filter_and_expand_git_stdout(
                &root_owned,
                &repo_owned,
                &stdout,
                maximum_entries,
                max_bytes,
                deadline,
            )
        }),
    )
    .await
    .map_err(|_| {
        GitScanError::Budget(anyhow::anyhow!(
            "Workspace file scan exceeded its deadline: {}",
            root.display()
        ))
    })?
    .map_err(|error| GitScanError::Budget(anyhow::Error::new(error)))?
}

#[cfg(test)]
pub(crate) async fn git_scan_with_budget_for_test(
    root: &Path,
    maximum_entries: usize,
    max_bytes: usize,
) -> Result<Vec<String>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let canon = fs_err::canonicalize(root)?;
    let repo = find_git_repo(&canon).context("not a git repository")?;
    git_scan(&canon, &repo, maximum_entries, max_bytes, deadline)
        .await
        .map(|result| result.paths)
        .map_err(|err| match err {
            GitScanError::Budget(e) | GitScanError::Unavailable(e) => e,
        })
}

#[cfg(test)]
pub(crate) fn is_safe_workspace_rel_path_for_test(rel: &str) -> bool {
    is_safe_workspace_rel_path(rel)
}

#[cfg(test)]
pub(crate) async fn list_workspace_files_with_budget_for_test(
    cwd: String,
    maximum_entries: usize,
    max_bytes: usize,
) -> Result<Vec<String>> {
    list_workspace_files_cached_with_budget(cwd, maximum_entries, max_bytes)
        .await
        .map(|listing| listing.paths())
}

pub async fn list_workspace_files_cached(cwd: String) -> Result<WorkspaceListing> {
    list_workspace_files_cached_with_budget(cwd, MAX_WORKSPACE_ENTRIES, MAX_WORKSPACE_PATHS_BYTES)
        .await
}

async fn list_workspace_files_cached_with_budget(
    cwd: String,
    maximum_entries: usize,
    max_bytes: usize,
) -> Result<WorkspaceListing> {
    let timeout = Duration::from_secs(10);
    let deadline = Instant::now() + timeout;
    let probe = tokio::time::timeout(
        timeout,
        tokio::task::spawn_blocking(move || -> Result<(PathBuf, Option<(GitRepo, GitStamp)>)> {
            let root =
                fs_err::canonicalize(&cwd).with_context(|| format!("opening workspace {cwd}"))?;
            if !root.is_dir() {
                bail!("Workspace is not a directory: {}", root.display());
            }
            let git = find_git_repo(&root).map(|repo| {
                let stamp = repo.stamp(&root);
                (repo, stamp)
            });
            Ok((root, git))
        }),
    )
    .await
    .context("Workspace file scan exceeded 10 seconds")?
    .context("Workspace file scan task failed")??;

    let (root, git) = probe;
    let use_cache =
        maximum_entries == MAX_WORKSPACE_ENTRIES && max_bytes == MAX_WORKSPACE_PATHS_BYTES;
    if use_cache
        && let Some((_, ref stamp)) = git
        && let Some(cached) = check_cache(&root, stamp).await
    {
        return Ok(cached);
    }

    let Some((git_repo, _)) = git else {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("Workspace file scan exceeded 10 seconds");
        }
        let paths = tokio::time::timeout(
            remaining,
            tokio::task::spawn_blocking(move || {
                scan_with_budget(&root, maximum_entries, max_bytes, 0, deadline)
            }),
        )
        .await
        .context("Workspace file scan exceeded 10 seconds")?
        .context("Workspace file scan task failed")??;
        return Ok(WorkspaceListing::from_sorted_paths(&paths));
    };

    let guard = ScanLockGuard::acquire(root.clone());
    let _permit = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        guard.lock.lock(),
    )
    .await
    .context("Workspace file scan exceeded 10 seconds")?;

    let stamp_before = {
        let repo = git_repo.clone();
        let root_for_stamp = root.clone();
        tokio::task::spawn_blocking(move || repo.stamp(&root_for_stamp))
            .await
            .context("Workspace git stamp task failed")?
    };
    if use_cache && let Some(cached) = check_cache(&root, &stamp_before).await {
        return Ok(cached);
    }

    let (paths, submodules, ignore_files) =
        match git_scan(&root, &git_repo, maximum_entries, max_bytes, deadline).await {
            Ok(result) => (result.paths, result.submodules, result.ignore_files),
            Err(GitScanError::Unavailable(error) | GitScanError::Budget(error)) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                debug!(
                    cwd = %root.display(),
                    %error,
                    "git ls-files did not complete; falling back to bounded directory walk"
                );
                let walk_root = root.clone();
                let walked = tokio::time::timeout(
                    remaining,
                    tokio::task::spawn_blocking(move || {
                        scan_with_budget(&walk_root, maximum_entries, max_bytes, 0, deadline)
                    }),
                )
                .await
                .context("Workspace file scan exceeded 10 seconds")?
                .context("Workspace file scan task failed")??;
                (walked, Vec::new(), Vec::new())
            }
        };

    let listing = WorkspaceListing::from_sorted_paths(&paths);
    let stamp_after = {
        let repo = git_repo;
        let root_for_stamp = root.clone();
        tokio::task::spawn_blocking(move || repo.stamp(&root_for_stamp))
            .await
            .context("Workspace git stamp task failed")?
    };
    if use_cache && stamp_before == stamp_after {
        WORKSPACE_CACHE
            .lock()
            .insert(root, stamp_after, submodules, ignore_files, listing.clone());
    }
    Ok(listing)
}

pub async fn list_workspace_files(cwd: String) -> Result<Vec<String>> {
    list_workspace_files_cached(cwd)
        .await
        .map(|listing| listing.paths())
}

pub async fn resolve_workspace_basenames(
    cwd: String,
    names: Vec<String>,
) -> Result<BTreeMap<String, Option<String>>> {
    let mut seen = HashSet::new();
    let mut wanted = Vec::new();
    for name in names {
        if name.is_empty()
            || name.len() > MAX_BASENAME_BYTES
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
        {
            continue;
        }
        if seen.insert(name.clone()) {
            wanted.push(name);
            if wanted.len() >= MAX_RESOLVE_BASENAMES {
                break;
            }
        }
    }
    if wanted.is_empty() {
        return Ok(BTreeMap::new());
    }
    let listing = list_workspace_files_cached(cwd).await?;
    Ok(listing.resolve_basenames(&wanted))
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
    let (file, metadata) = open_canonical_regular(path, "Image")?;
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
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .with_context(|| format!("opening image {}", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("Image is not a regular file: {}", path.display());
    }
    image_from_open_file(file, metadata, path)
}

const ATTACHMENT_PREVIEW_HEAD: usize = 8192;
const ATTACHMENT_PREVIEW_MAX_LINES: usize = 20;
const ATTACHMENT_PREVIEW_MAX_LINE_CHARS: usize = 120;

pub async fn read_attachment_preview(path: String, cwd: String) -> Result<AttachmentPreview> {
    let requested = format!("attachment preview {path:?} from {cwd:?}");
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            attachment_preview_local(&resolve_attachment_or_path(&path, &cwd)?)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Attachment preview task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

pub async fn read_attachment_preview_resolved(path: PathBuf) -> Result<AttachmentPreview> {
    let requested = format!("attachment preview {}", path.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || attachment_preview_nofollow(&path)),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Attachment preview task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

pub async fn read_attachment_preview_anchored(
    root_dir: std::fs::File,
    relative: PathBuf,
    resolved: PathBuf,
) -> Result<AttachmentPreview> {
    let requested = format!("attachment preview {}", resolved.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            attachment_preview_anchored(&root_dir, &relative, &resolved)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Attachment preview task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

fn resolve_attachment_or_path(path: &str, cwd: &str) -> Result<PathBuf> {
    let mapped = crate::snapshot::current_attachment_path(path);
    let mapped_path = Path::new(&mapped);
    if mapped != path && mapped_path.exists() {
        return canonicalize_document(mapped_path);
    }
    resolve(path, cwd)
}

fn attachment_preview_local(path: &Path) -> Result<AttachmentPreview> {
    let metadata = fs_err::metadata(path)?;
    if !metadata.is_file() {
        bail!("Attachment is not a regular file: {}", path.display());
    }
    let file = fs_err::File::open(path)?;
    attachment_preview_from_open_file(file.into(), metadata, path)
}

fn attachment_preview_nofollow(path: &Path) -> Result<AttachmentPreview> {
    let (file, metadata) = open_canonical_regular(path, "Attachment")?;
    attachment_preview_from_open_file(file, metadata, path)
}

fn attachment_preview_anchored(
    root_dir: &std::fs::File,
    relative: &Path,
    display_path: &Path,
) -> Result<AttachmentPreview> {
    let (file, metadata) = open_regular_anchored(root_dir, relative, display_path, "Attachment")?;
    attachment_preview_from_open_file(file, metadata, display_path)
}

fn read_preview_bytes(
    file: &std::fs::File,
    mut bytes: Vec<u8>,
    size: u64,
    path: &Path,
    kind: &str,
) -> Result<Option<Vec<u8>>> {
    if size > MAX_IMAGE_BYTES as u64 {
        return Ok(None);
    }
    if (bytes.len() as u64) < size {
        let remaining = (MAX_IMAGE_BYTES - bytes.len()) as u64 + 1;
        file.take(remaining)
            .read_to_end(&mut bytes)
            .with_context(|| format!("reading {kind} {}", path.display()))?;
    }
    Ok((bytes.len() <= MAX_IMAGE_BYTES).then_some(bytes))
}

fn attachment_preview_from_open_file(
    file: std::fs::File,
    metadata: std::fs::Metadata,
    path: &Path,
) -> Result<AttachmentPreview> {
    let size = metadata.len();
    let path_str = path
        .to_str()
        .context("Attachment path is not UTF-8")?
        .to_owned();
    let head_cap = ATTACHMENT_PREVIEW_HEAD.min(usize::try_from(size).unwrap_or(usize::MAX));
    let mut head = Vec::with_capacity(head_cap);
    (&file)
        .take(ATTACHMENT_PREVIEW_HEAD as u64)
        .read_to_end(&mut head)
        .with_context(|| format!("reading attachment preview {}", path.display()))?;

    if matches!(
        image_type(&head),
        Some("image/png" | "image/jpeg" | "image/gif" | "image/webp")
    ) {
        if let Some(bytes) = read_preview_bytes(&file, head, size, path, "image preview")?
            && let Some(url) = render_raster_image_preview_data_url(&bytes)
        {
            return Ok(AttachmentPreview::Image {
                path: path_str,
                url,
                size: Some(size),
            });
        }
        return Ok(AttachmentPreview::Binary {
            path: path_str,
            size,
        });
    }

    if let Some(mime) = video_type(&head) {
        if let Some(bytes) = read_preview_bytes(&file, head, size, path, "video preview")?
            && let Some(jpeg) = render_video_poster_jpeg_from_bytes(&bytes, mime)
        {
            return Ok(AttachmentPreview::Image {
                path: path_str,
                url: format!("data:image/jpeg;base64,{}", STANDARD.encode(&jpeg)),
                size: Some(size),
            });
        }
        return Ok(AttachmentPreview::Binary {
            path: path_str,
            size,
        });
    }

    if head.starts_with(b"%PDF-") {
        #[cfg(target_os = "macos")]
        if let Some(bytes) = read_preview_bytes(&file, head, size, path, "PDF")?
            && let Some(png) = macos_pdf::render_first_page_png(&bytes)
        {
            return Ok(AttachmentPreview::Image {
                path: path_str,
                url: format!("data:image/png;base64,{}", STANDARD.encode(&png)),
                size: Some(size),
            });
        }
        return Ok(AttachmentPreview::Binary {
            path: path_str,
            size,
        });
    }

    if let Some(snippet) = extract_text_snippet(&head) {
        return Ok(AttachmentPreview::Text {
            path: path_str,
            text: snippet,
            size: Some(size),
        });
    }

    Ok(AttachmentPreview::Binary {
        path: path_str,
        size,
    })
}

const PREVIEWED_PICTURE: (u32, u64) = (8192, 64 * 1024 * 1024);

/// `None` for a file that is no picture, or one beyond `(side, memory)`: its pixels
/// along one side, and the bytes to hold them.
pub(crate) fn decode_image(
    bytes: &[u8],
    (side, memory): (u32, u64),
) -> Option<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(side);
    limits.max_image_height = Some(side);
    limits.max_alloc = Some(memory);
    reader.limits(limits);
    reader.decode().ok()
}

/// Whether a picture has more than the one frame a preview shows.
pub(crate) fn is_moving(bytes: &[u8], content_type: &str) -> bool {
    use image::{AnimationDecoder, ImageDecoder, codecs};
    let file = std::io::Cursor::new(bytes);
    match content_type {
        // The first frame says nothing of the size of the next, and one that is too
        // large counts as a frame.
        "image/gif" => codecs::gif::GifDecoder::new(file).is_ok_and(|mut gif| {
            gif.set_limits(image::Limits::default()).is_err()
                || gif.into_frames().take(2).count() > 1
        }),
        "image/webp" => codecs::webp::WebPDecoder::new(file).is_ok_and(|webp| webp.has_animation()),
        "image/png" => {
            codecs::png::PngDecoder::new(file).is_ok_and(|png| png.is_apng().unwrap_or(true))
        }
        _ => false,
    }
}

pub(crate) fn render_raster_image_preview_data_url(bytes: &[u8]) -> Option<String> {
    image_preview_data_url(decode_image(bytes, PREVIEWED_PICTURE)?)
}

pub(crate) fn image_preview_data_url(img: image::DynamicImage) -> Option<String> {
    let (w, h) = (img.width(), img.height());
    let thumb = if w > 360 || h > 360 {
        img.resize(360, 360, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let has_alpha =
        thumb.color().has_alpha() && thumb.to_rgba8().pixels().any(|px| px.0[3] < u8::MAX);
    if has_alpha {
        let mut out = Vec::new();
        thumb
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .ok()?;
        Some(format!("data:image/png;base64,{}", STANDARD.encode(&out)))
    } else {
        let mut out = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 78);
        enc.encode_image(&thumb.to_rgb8()).ok()?;
        Some(format!("data:image/jpeg;base64,{}", STANDARD.encode(&out)))
    }
}

#[expect(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "run to completion: bounded 5s video poster child (ffmpeg / qlmanage), killed and reaped on timeout"
)]
pub(crate) fn run_poster_helper_with_deadline(
    program: &str,
    args: &[&str],
    deadline: Duration,
) -> bool {
    river_pilot_harness::environment::may_spawn();
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    river_pilot_harness::environment::own_group(&mut command);
    let Ok(mut child) = command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if start.elapsed() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn render_video_poster_jpeg_from_bytes(bytes: &[u8], mime: &str) -> Option<Vec<u8>> {
    let dir = tempfile::tempdir().ok()?;
    let ext = match mime {
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        _ => "mp4",
    };
    let input_path = dir.path().join(format!("clip.{ext}"));
    fs_err::write(&input_path, bytes).ok()?;
    let input_str = input_path.to_str()?;

    let poster_path = dir.path().join("poster.jpg");
    if let Some(poster_str) = poster_path.to_str()
        && run_poster_helper_with_deadline(
            "ffmpeg",
            &[
                "-y",
                "-nostdin",
                "-v",
                "error",
                "-i",
                input_str,
                "-frames:v",
                "1",
                "-vf",
                "scale='min(360,iw)':-2",
                "-f",
                "image2",
                "-c:v",
                "mjpeg",
                "-q:v",
                "6",
                poster_str,
            ],
            Duration::from_secs(5),
        )
        && let Ok(jpeg) = fs_err::read(&poster_path)
        && jpeg.starts_with(&[0xFF, 0xD8, 0xFF])
    {
        return Some(jpeg);
    }

    #[cfg(target_os = "macos")]
    {
        let ql_dir = dir.path().join("ql");
        if fs_err::create_dir_all(&ql_dir).is_ok()
            && let Some(ql_str) = ql_dir.to_str()
            && run_poster_helper_with_deadline(
                "qlmanage",
                &["-t", "-s", "360", "-o", ql_str, input_str],
                Duration::from_secs(5),
            )
            && let Ok(entries) = fs_err::read_dir(&ql_dir)
        {
            for entry in entries.flatten() {
                if let Ok(raw) = fs_err::read(entry.path())
                    && let Some(decoded) = decode_image(&raw, PREVIEWED_PICTURE)
                {
                    let mut jpeg = Vec::new();
                    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 78);
                    if enc.encode_image(&decoded.to_rgb8()).is_ok() {
                        return Some(jpeg);
                    }
                }
            }
        }
    }

    None
}

pub async fn read_media_slice(
    path: String,
    cwd: String,
    offset: u64,
    length: usize,
) -> Result<MediaSlice> {
    let requested = format!("media slice {path:?} from {cwd:?}");
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let resolved = resolve_attachment_or_path(&path, &cwd)?;
            let metadata = fs_err::metadata(&resolved)?;
            if !metadata.is_file() {
                bail!("Video is not a regular file: {}", resolved.display());
            }
            let file = fs_err::File::open(&resolved)?;
            media_slice_from_open_file(file.into(), metadata, &resolved, offset, length)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Media slice task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

pub async fn read_media_slice_resolved(
    path: PathBuf,
    offset: u64,
    length: usize,
) -> Result<MediaSlice> {
    let requested = format!("media slice {}", path.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let (file, metadata) = open_canonical_regular(&path, "Video")?;
            media_slice_from_open_file(file, metadata, &path, offset, length)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Media slice task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

pub async fn read_media_slice_anchored(
    root_dir: std::fs::File,
    relative: PathBuf,
    resolved: PathBuf,
    offset: u64,
    length: usize,
) -> Result<MediaSlice> {
    let requested = format!("media slice {}", resolved.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let (file, metadata) = open_regular_anchored(&root_dir, &relative, &resolved, "Video")?;
            media_slice_from_open_file(file, metadata, &resolved, offset, length)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("Media slice task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

fn media_slice_from_open_file(
    mut file: std::fs::File,
    metadata: std::fs::Metadata,
    path: &Path,
    offset: u64,
    length: usize,
) -> Result<MediaSlice> {
    let total_bytes = metadata.len();
    if total_bytes > MAX_IMAGE_BYTES as u64 {
        bail!("Video exceeds the 20 MiB limit: {}", path.display());
    }
    let mut head = Vec::with_capacity(96);
    (&file)
        .take(96)
        .read_to_end(&mut head)
        .with_context(|| format!("reading video header {}", path.display()))?;
    let mime = video_type(&head).with_context(|| {
        format!(
            "File is not a supported MP4, MOV, or WebM video: {}",
            path.display()
        )
    })?;
    let clamped_len = length.clamp(1, MAX_MEDIA_SLICE_BYTES);
    let safe_offset = offset.min(total_bytes);
    file.seek(SeekFrom::Start(safe_offset))
        .with_context(|| format!("seeking video {}", path.display()))?;
    let to_read = (total_bytes - safe_offset).min(clamped_len as u64) as usize;
    let mut chunk = Vec::with_capacity(to_read);
    if to_read > 0 {
        (&file)
            .take(to_read as u64)
            .read_to_end(&mut chunk)
            .with_context(|| format!("reading video slice {}", path.display()))?;
    }
    let eof = safe_offset + (chunk.len() as u64) >= total_bytes;
    Ok(MediaSlice {
        path: path.to_str().context("Video path is not UTF-8")?.to_owned(),
        media_type: mime.to_owned(),
        total_bytes,
        offset: safe_offset,
        bytes_base64: STANDARD.encode(&chunk),
        eof,
    })
}

pub fn is_pdf_signature(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-")
}

pub async fn read_pdf_slice(
    path: String,
    cwd: String,
    offset: u64,
    length: usize,
) -> Result<PdfSlice> {
    let requested = format!("PDF slice {path:?} from {cwd:?}");
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let resolved = resolve_attachment_or_path(&path, &cwd)?;
            if !fs_err::metadata(&resolved)?.is_file() {
                bail!("PDF is not a regular file: {}", resolved.display());
            }
            let file: std::fs::File = fs_err::File::open(&resolved)?.into();
            let metadata = file
                .metadata()
                .with_context(|| format!("reading opened PDF metadata {}", resolved.display()))?;
            if !metadata.is_file() {
                bail!("PDF is not a regular file: {}", resolved.display());
            }
            pdf_slice_from_open_file(file, metadata, &resolved, offset, length)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("PDF slice task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

pub async fn read_pdf_slice_resolved(
    path: PathBuf,
    offset: u64,
    length: usize,
) -> Result<PdfSlice> {
    let requested = format!("PDF slice {}", path.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let (file, metadata) = open_canonical_regular(&path, "PDF")?;
            pdf_slice_from_open_file(file, metadata, &path, offset, length)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("PDF slice task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

pub async fn read_pdf_slice_anchored(
    root_dir: std::fs::File,
    relative: PathBuf,
    resolved: PathBuf,
    offset: u64,
    length: usize,
) -> Result<PdfSlice> {
    let requested = format!("PDF slice {}", resolved.display());
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || {
            let (file, metadata) = open_regular_anchored(&root_dir, &relative, &resolved, "PDF")?;
            pdf_slice_from_open_file(file, metadata, &resolved, offset, length)
        }),
    )
    .await
    .with_context(|| format!("Reading {requested} exceeded 10 seconds"))?
    .with_context(|| format!("PDF slice task failed for {requested}"))?
    .with_context(|| format!("Reading {requested}"))
}

fn file_metadata_revision(metadata: &std::fs::Metadata) -> String {
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        format!(
            "{}:{}:{}:{}:{}",
            metadata.len(),
            mtime.map_or(0, |(s, _)| s),
            mtime.map_or(0, |(_, n)| n),
            metadata.dev(),
            metadata.ino(),
        )
    }
    #[cfg(not(unix))]
    {
        format!(
            "{}:{}:{}",
            metadata.len(),
            mtime.map_or(0, |(s, _)| s),
            mtime.map_or(0, |(_, n)| n),
        )
    }
}

fn pdf_slice_from_open_file(
    file: std::fs::File,
    metadata: std::fs::Metadata,
    path: &Path,
    offset: u64,
    length: usize,
) -> Result<PdfSlice> {
    let total_bytes = metadata.len();
    if total_bytes > MAX_PDF_BYTES as u64 {
        bail!(
            "PDF exceeds the {} MiB limit: {}",
            MAX_PDF_BYTES / (1024 * 1024),
            path.display()
        );
    }
    let mut head = Vec::with_capacity(5);
    (&file)
        .take(5)
        .read_to_end(&mut head)
        .with_context(|| format!("reading PDF header {}", path.display()))?;
    if !is_pdf_signature(&head) {
        bail!("File is not a PDF document: {}", path.display());
    }
    read_revisioned_slice(
        file,
        &metadata,
        path,
        offset.min(total_bytes),
        length.clamp(1, MAX_PDF_SLICE_BYTES),
        "PDF",
    )
}

pub(crate) fn read_revisioned_slice(
    mut file: std::fs::File,
    metadata: &std::fs::Metadata,
    path: &Path,
    offset: u64,
    length: usize,
    label: &str,
) -> Result<AttachmentSlice> {
    let revision = file_metadata_revision(metadata);
    let total_bytes = metadata.len();
    let remaining = total_bytes
        .checked_sub(offset)
        .context("Offset past end of file")?;
    file.seek(SeekFrom::Start(offset))
        .with_context(|| format!("seeking {label} {}", path.display()))?;
    let to_read = remaining.min(length as u64) as usize;
    let mut chunk = Vec::with_capacity(to_read);
    if to_read > 0 {
        (&file)
            .take(to_read as u64)
            .read_to_end(&mut chunk)
            .with_context(|| format!("reading {label} slice {}", path.display()))?;
    }
    let after_meta = file
        .metadata()
        .with_context(|| format!("re-checking {label} metadata {}", path.display()))?;
    if file_metadata_revision(&after_meta) != revision {
        bail!("{label} changed on disk while reading: {}", path.display());
    }
    let eof = chunk.len() as u64 == remaining;
    Ok(AttachmentSlice {
        path: path
            .to_str()
            .with_context(|| format!("{label} path is not UTF-8"))?
            .to_owned(),
        total_bytes,
        offset,
        bytes_base64: STANDARD.encode(&chunk),
        eof,
        revision,
    })
}

fn extract_text_snippet(head: &[u8]) -> Option<String> {
    if head.contains(&0) {
        return None;
    }
    let trimmed = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let text = match std::str::from_utf8(trimmed) {
        Ok(valid) => valid,
        Err(err) if err.error_len().is_none() && head.len() == ATTACHMENT_PREVIEW_HEAD => {
            std::str::from_utf8(&trimmed[..err.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };
    let mut total_chars = 0usize;
    let mut control_chars = 0usize;
    for ch in text.chars() {
        total_chars += 1;
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t' | '\x0c') {
            control_chars += 1;
        }
    }
    if total_chars > 0 && control_chars * 50 > total_chars {
        return None;
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = Vec::with_capacity(ATTACHMENT_PREVIEW_MAX_LINES);
    let mut started = false;
    let mut prev_blank = false;
    for raw_line in normalized.lines() {
        let blank = raw_line.trim().is_empty();
        if !started && blank {
            continue;
        }
        started = true;
        if blank && prev_blank {
            continue;
        }
        prev_blank = blank;
        let truncated: String = raw_line
            .chars()
            .take(ATTACHMENT_PREVIEW_MAX_LINE_CHARS)
            .collect();
        out.push(truncated);
        if out.len() == ATTACHMENT_PREVIEW_MAX_LINES {
            break;
        }
    }
    while out.last().is_some_and(|line| line.trim().is_empty()) {
        out.pop();
    }
    Some(out.join("\n"))
}

#[cfg(target_os = "macos")]
mod macos_pdf {
    use std::ffi::c_void;
    use std::ptr;

    use image::ImageEncoder as _;
    use image::codecs::png::PngEncoder;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGAffineTransform {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        tx: f64,
        ty: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDataProviderCreateWithData(
            info: *mut c_void,
            data: *const c_void,
            size: usize,
            release_data: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>,
        ) -> *mut c_void;
        fn CGDataProviderRelease(provider: *mut c_void);
        fn CGPDFDocumentCreateWithProvider(provider: *mut c_void) -> *mut c_void;
        fn CGPDFDocumentRelease(document: *mut c_void);
        fn CGPDFDocumentIsUnlocked(document: *mut c_void) -> bool;
        fn CGPDFDocumentGetNumberOfPages(document: *mut c_void) -> usize;
        fn CGPDFDocumentGetPage(document: *mut c_void, page_number: usize) -> *mut c_void;
        fn CGPDFPageGetBoxRect(page: *mut c_void, box_type: i32) -> CGRect;
        fn CGPDFPageGetRotationAngle(page: *mut c_void) -> i32;
        fn CGPDFPageGetDrawingTransform(
            page: *mut c_void,
            box_type: i32,
            rect: CGRect,
            rotate: i32,
            preserve_aspect_ratio: bool,
        ) -> CGAffineTransform;
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *mut c_void,
            bitmap_info: u32,
        ) -> *mut c_void;
        fn CGContextRelease(c: *mut c_void);
        fn CGContextSetInterpolationQuality(c: *mut c_void, quality: i32);
        fn CGContextConcatCTM(c: *mut c_void, transform: CGAffineTransform);
        fn CGContextDrawPDFPage(c: *mut c_void, page: *mut c_void);
    }

    const MEDIA_BOX: i32 = 0;
    const CROP_BOX: i32 = 1;
    const ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const INTERPOLATION_HIGH: i32 = 3;
    const TARGET_WIDTH: usize = 320;
    const MAX_HEIGHT: usize = 460;

    pub(super) fn render_first_page_png(bytes: &[u8]) -> Option<Vec<u8>> {
        if bytes.is_empty() {
            return None;
        }
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: `bytes` outlives `provider` and `document`, both of which
            // are released before this closure returns.
            unsafe {
                let provider = CGDataProviderCreateWithData(
                    ptr::null_mut(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    None,
                );
                if provider.is_null() {
                    return None;
                }
                let document = CGPDFDocumentCreateWithProvider(provider);
                CGDataProviderRelease(provider);
                if document.is_null() {
                    return None;
                }
                let rendered = render_document_page_one(document);
                CGPDFDocumentRelease(document);
                rendered
            }
        })
    }

    unsafe fn render_document_page_one(document: *mut c_void) -> Option<Vec<u8>> {
        // SAFETY: `document` is a valid `CGPDFDocumentRef` owned by the caller.
        unsafe {
            if !CGPDFDocumentIsUnlocked(document) || CGPDFDocumentGetNumberOfPages(document) == 0 {
                return None;
            }
            let page = CGPDFDocumentGetPage(document, 1);
            if page.is_null() {
                return None;
            }
            let crop = CGPDFPageGetBoxRect(page, CROP_BOX);
            let (box_type, rect) = if crop.size.width > 1.0 && crop.size.height > 1.0 {
                (CROP_BOX, crop)
            } else {
                (MEDIA_BOX, CGPDFPageGetBoxRect(page, MEDIA_BOX))
            };
            if !rect.size.width.is_finite()
                || !rect.size.height.is_finite()
                || rect.size.width <= 1.0
                || rect.size.height <= 1.0
            {
                return None;
            }
            let rotation = CGPDFPageGetRotationAngle(page).rem_euclid(360);
            let (page_w, page_h) = if rotation == 90 || rotation == 270 {
                (rect.size.height, rect.size.width)
            } else {
                (rect.size.width, rect.size.height)
            };
            let width = TARGET_WIDTH;
            let full_h = (width as f64 * page_h / page_w).round().max(1.0);
            let height = (full_h.min(MAX_HEIGHT as f64) as usize).max(1);
            let mut rgba = vec![255u8; width * height * 4];
            let space = CGColorSpaceCreateDeviceRGB();
            if space.is_null() {
                return None;
            }
            let context = CGBitmapContextCreate(
                rgba.as_mut_ptr().cast(),
                width,
                height,
                8,
                width * 4,
                space,
                ALPHA_PREMULTIPLIED_LAST,
            );
            CGColorSpaceRelease(space);
            if context.is_null() {
                return None;
            }
            CGContextSetInterpolationQuality(context, INTERPOLATION_HIGH);
            let draw_rect = CGRect {
                origin: CGPoint {
                    x: 0.0,
                    y: (height as f64) - full_h,
                },
                size: CGSize {
                    width: width as f64,
                    height: full_h,
                },
            };
            let transform = CGPDFPageGetDrawingTransform(page, box_type, draw_rect, 0, true);
            CGContextConcatCTM(context, transform);
            CGContextDrawPDFPage(context, page);
            CGContextRelease(context);

            let mut rgb = Vec::with_capacity(width * height * 3);
            for pixel in rgba.chunks_exact(4) {
                rgb.extend_from_slice(&pixel[..3]);
            }
            let mut png = Vec::new();
            PngEncoder::new(&mut png)
                .write_image(
                    &rgb,
                    width as u32,
                    height as u32,
                    image::ExtendedColorType::Rgb8,
                )
                .ok()?;
            Some(png)
        }
    }
}

/// The type of the image `bytes` begins, if it is one a preview shows. Raster
/// formats are sniffed from their magic bytes and SVG prologues from the first
/// `SVG_HEAD` bytes.
pub(crate) fn image_type(bytes: &[u8]) -> Option<&'static str> {
    image_mime(bytes).or_else(|| svg_document(bytes).then_some("image/svg+xml"))
}

/// As much of a file as raster sniffing (`open_image`) reads.
const IMAGE_HEAD: usize = 4096;
/// As much of a file as `svg_document` inspects for an SVG root element.
const SVG_HEAD: usize = 16 * 1024;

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
/// 16 KiB is inspected; a prologue longer than that is not an SVG we preview.
fn svg_document(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(SVG_HEAD)];
    if head.contains(&0) {
        return false;
    }
    let head = match std::str::from_utf8(head) {
        Ok(valid) => valid.as_bytes(),
        Err(err) if err.error_len().is_none() => &head[..err.valid_up_to()],
        Err(_) => head,
    };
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
            let Some(end) = find_xml_decl_end(after) else {
                return false;
            };
            rest = after[end + 1..].trim_start();
        } else {
            break;
        }
    }
    rest.get(..4)
        .is_some_and(|tag| tag.eq_ignore_ascii_case("<svg"))
        && rest[4..]
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_whitespace() || next == '>' || next == '/')
}

/// Finds the closing `>` of an XML declaration such as `<!DOCTYPE svg [ ... ]>`,
/// respecting quoted literals and `[...]` internal subsets.
fn find_xml_decl_end(after: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    let mut bracket_depth = 0usize;
    for (idx, b) in after.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'>' if bracket_depth == 0 => return Some(idx),
            _ => {}
        }
    }
    None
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
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
            let (parent_fd, file_name) = open_canonical_parent_dir(path, "Document")?;
            let (file, meta) = open_regular_in_dir(&parent_fd, &file_name, path, "Document")?;
            let permissions = meta.permissions();
            let current = document_from_preview(preview_from_open_file(file, meta, path)?)?;
            if current.hash != hash {
                return Ok(Save::Conflict { document: current });
            }
            if permissions.readonly() {
                bail!("Document is read-only: {}", path.display());
            }
            let tmp_name = format!(".river-pilot-{}.tmp", Uuid::new_v4());
            let mut file = std::fs::File::from(
                openat(
                    &parent_fd,
                    &tmp_name,
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o600),
                )
                .map_err(std::io::Error::from)
                .with_context(|| format!("staging document {}", path.display()))?,
            );
            struct StagedAt<'a> {
                dir: &'a std::fs::File,
                name: Option<String>,
            }
            impl Drop for StagedAt<'_> {
                fn drop(&mut self) {
                    if let Some(name) = &self.name
                        && let Err(error) = unlinkat(self.dir, name.as_str(), AtFlags::empty())
                    {
                        error!(name = %name, %error, "removing staged document");
                    }
                }
            }
            let mut staged = StagedAt {
                dir: &parent_fd,
                name: Some(tmp_name.clone()),
            };
            file.set_permissions(permissions)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            drop(file);
            let (file, meta) = open_regular_in_dir(&parent_fd, &file_name, path, "Document")?;
            let current = document_from_preview(preview_from_open_file(file, meta, path)?)?;
            if current.hash != hash {
                return Ok(Save::Conflict { document: current });
            }
            renameat(&parent_fd, tmp_name.as_str(), &parent_fd, &file_name)
                .map_err(std::io::Error::from)
                .with_context(|| format!("saving document {}", path.display()))?;
            staged.name = None;
            debug!(path = %path.display(), "saved document");
            Ok(Save::Saved {
                document: document(path, content)?,
            })
        }
        #[cfg(not(unix))]
        {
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
        #[cfg(unix)]
        let document = {
            use rustix::fs::{AtFlags, statat};
            let (src_parent, src_name) = open_canonical_parent_dir(path, "Document")?;
            let (dst_parent, dst_name) = open_canonical_parent_dir(destination, "Document")?;
            let (file, meta) = open_regular_in_dir(&src_parent, &src_name, path, "Document")?;
            if meta.permissions().readonly() {
                bail!("Document is read-only: {}", path.display());
            }
            let current = document_from_preview(preview_from_open_file(file, meta, path)?)?;
            renames_within_limit(&current, destination)?;
            match statat(&dst_parent, &dst_name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => bail!(
                    "Document destination already exists: {}",
                    destination.display()
                ),
                Err(error) if error == rustix::io::Errno::NOENT => {}
                Err(error) => return Err(std::io::Error::from(error).into()),
            }
            renameat_with(
                &src_parent,
                &src_name,
                &dst_parent,
                &dst_name,
                RenameFlags::NOREPLACE,
            )
            .map_err(std::io::Error::from)
            .with_context(|| {
                format!(
                    "renaming document {} to {} without replacing an existing destination",
                    path.display(),
                    destination.display()
                )
            })?;
            debug!(path = %path.display(), destination = %destination.display(), "renamed document");
            open_regular_in_dir(&dst_parent, &dst_name, destination, "Document")
                .and_then(|(file, meta)| {
                    document_from_preview(preview_from_open_file(file, meta, destination)?)
                })
                .with_context(|| {
                    format!(
                        "Document was renamed from {} to {}, but reading the renamed document failed",
                        path.display(),
                        destination.display()
                    )
                })
        };
        #[cfg(not(unix))]
        let document = {
            renames_within_limit(&read_nofollow(path)?, destination)?;
            let meta = fs_err::symlink_metadata(path)?;
            if meta.file_type().is_symlink() {
                bail!("Refusing to follow symbolic link: {}", path.display());
            }
            if meta.permissions().readonly() {
                bail!("Document is read-only: {}", path.display());
            }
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
            read_nofollow(destination).with_context(|| {
                format!(
                    "Document was renamed from {} to {}, but reading the renamed document failed",
                    path.display(),
                    destination.display()
                )
            })
        };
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
        let destination = path.with_file_name(name);
        renames_within_limit(&read(&path)?, &destination)?;
        if fs_err::metadata(&path)?.permissions().readonly() {
            bail!("Document is read-only: {}", path.display());
        }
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
        let path = resolve(path, cwd)?;
        self.watch_inner(path, token, read, emit)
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
        self.watch_inner(
            path.to_path_buf(),
            token,
            move |watched| check(watched).and_then(|()| read_nofollow(watched)),
            emit,
        )
    }

    fn watch_inner(
        &self,
        path: PathBuf,
        token: String,
        reader: impl Fn(&Path) -> Result<Document> + Send + Sync + 'static,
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
        let reader = Arc::new(reader);
        let watched = path.clone();
        let watched_parent = parent.clone();
        let watched_token = token.clone();
        let io = self.io.clone();
        let event_reader = reader.clone();
        let mut watcher = DirWatcher::new(move |event: notify::Result<notify::Event>| {
            let result =
                match event {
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
                        event_reader(&watched)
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
        if let Err(error) = watcher
            .watch(&parent, RecursiveMode::NonRecursive)
            .with_context(|| format!("watching document directory {}", parent.display()))
        {
            drop(watchers);
            drop(watcher);
            return Err(error);
        }
        let initial = {
            let _guard = self.io.lock();
            reader(&path)
        };
        let initial = match initial {
            Ok(document) => document,
            Err(error) => {
                drop(watchers);
                drop(watcher);
                return Err(error);
            }
        };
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

#[cfg(unix)]
fn open_canonical_parent_dir(
    canonical: &Path,
    label: &str,
) -> Result<(std::fs::File, std::ffi::OsString)> {
    use rustix::fs::{Mode, OFlags, open, openat};

    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    let dir_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    #[cfg(target_vendor = "apple")]
    let dir_flags =
        OFlags::from_bits_retain(libc::O_SEARCH as u32) | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_vendor = "apple"
    )))]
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
    Ok((current, (*file_name).to_os_string()))
}

#[cfg(unix)]
fn open_regular_in_dir(
    dir: &std::fs::File,
    file_name: &std::ffi::OsStr,
    display_path: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    use rustix::fs::{Mode, OFlags, openat};

    let file = match openat(
        dir,
        file_name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => std::fs::File::from(fd),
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
    let metadata = file
        .metadata()
        .with_context(|| format!("inspecting {}", display_path.display()))?;
    if !metadata.is_file() {
        bail!("{label} is not a regular file: {}", display_path.display());
    }
    Ok((file, metadata))
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn open_canonical_regular(
    canonical: &Path,
    label: &str,
) -> Result<(std::fs::File, std::fs::Metadata)> {
    let (parent, file_name) = open_canonical_parent_dir(canonical, label)?;
    open_regular_in_dir(&parent, &file_name, canonical, label)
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

#[cfg(windows)]
fn open_regular_nofollow(path: &Path, label: &str) -> Result<(std::fs::File, std::fs::Metadata)> {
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
pub(crate) fn open_regular_anchored(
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
pub(crate) fn open_regular_anchored(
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
        Preview::Pdf { path, .. } => bail!("Document is a PDF, not editable text: {path}"),
        Preview::Binary { path } => bail!("Document is not UTF-8 text: {path}"),
        Preview::TooLarge { path } => bail!(
            "Document exceeds the {} MiB limit: {path}",
            max_bytes(Path::new(&path)) / (1024 * 1024)
        ),
    }
}

/// The most bytes of the document at `path` that are read as text.
fn max_bytes(path: &Path) -> usize {
    let page = path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    });
    if page { MAX_PAGE_BYTES } else { MAX_BYTES }
}

/// Refuses to rename `document` to a name under which it is too large to read.
fn renames_within_limit(document: &Document, destination: &Path) -> Result<()> {
    let limit = max_bytes(destination);
    if document.content.len() > limit {
        bail!(
            "Document exceeds the {} MiB limit: {}",
            limit / (1024 * 1024),
            destination.display()
        );
    }
    Ok(())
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
    if is_pdf_signature(&bytes) {
        if metadata.len() > MAX_PDF_BYTES as u64 {
            return Ok(Preview::TooLarge { path: resolved });
        }
        return Ok(Preview::Pdf {
            path: resolved,
            revision: Some(file_metadata_revision(&metadata)),
        });
    }
    let limit = max_bytes(path);
    if metadata.len() > limit as u64 {
        return Ok(Preview::TooLarge { path: resolved });
    }
    file.take((limit + 1 - bytes.len()) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading document {}", path.display()))?;
    if bytes.len() > limit {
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

fn document_from_preview(preview: Preview) -> Result<Document> {
    match preview {
        Preview::Text { document } => Ok(document),
        Preview::Image { path } => bail!("Document is an image, not editable text: {path}"),
        Preview::Pdf { path, .. } => bail!("Document is a PDF, not editable text: {path}"),
        Preview::Binary { path } => bail!("Document is not UTF-8 text: {path}"),
        Preview::TooLarge { path } => bail!(
            "Document exceeds the {} MiB limit: {path}",
            max_bytes(Path::new(&path)) / (1024 * 1024)
        ),
    }
}

fn read(path: &Path) -> Result<Document> {
    document_from_preview(preview(path)?)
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
    scan_with_budget(
        workspace,
        maximum_entries,
        MAX_WORKSPACE_PATHS_BYTES,
        0,
        deadline,
    )
}

fn scan_with_budget(
    workspace: &Path,
    maximum_entries: usize,
    max_bytes: usize,
    prefix_bytes: usize,
    deadline: Instant,
) -> Result<Vec<String>> {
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
    let mut bytes = 0usize;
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
        bytes = bytes
            .saturating_add(prefix_bytes)
            .saturating_add(path.len());
        if bytes > max_bytes {
            bail!("Workspace file paths exceeded {max_bytes} bytes: {cwd}");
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
