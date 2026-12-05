//! One-shot, off-serving-path startup sweep for abandoned SQLite background
//! verification snapshots (`.threads.sqlite.bg-verify-*`) left behind after a
//! reboot once the migration bridge has retired.
//!
//! Runs at most once per daemon start on Tokio's blocking pool (no timers, no
//! deferred retries, and no same-boot deletion). A snapshot is removed **only**
//! when BOTH conditions hold:
//! 1. Its `.owner` metadata records a non-empty `boot_id` that differs from the
//!    current boot ID (proving the snapshot originated before a reboot, so no
//!    process from that boot can still exist even if its PID was reused), AND
//! 2. An exclusive non-blocking `flock(2)` on `<snap>.lock` succeeds (never
//!    touching any active verifier).
//!
//! All same-boot snapshots, snapshots without `.owner`/`boot_id`, symlinks, and
//! locked snapshots are left untouched.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(unix)]
use anyhow::{Context, Result};
#[cfg(unix)]
use serde::Deserialize;
#[cfg(unix)]
use tracing::{debug, info};

#[cfg(unix)]
const BG_VERIFY_SNAP_PREFIX: &str = ".threads.sqlite.bg-verify-";

/// Deterministic JSON payload printed by `--capabilities` / `capabilities`.
pub const CAPABILITIES_JSON: &str =
    r#"{"capabilities":["bg_verify_sweep","migration_recovery","river_pilot_events"]}"#;

/// Log message emitted once the one-shot startup sweep finishes removing one or
/// more abandoned prior-boot snapshots and all of their sidecars.
pub const STARTUP_SWEEP_DONE_LOG: &str =
    "swept abandoned prior-boot background SQLite verification snapshot(s)";

const CAPABILITIES_MARKER_BYTES: &[u8] =
    b"RIVER_PILOT_CAPABILITIES_V1:bg_verify_sweep,migration_recovery,river_pilot_events\n";

/// Explicit non-elided capability marker embedded in compiled binaries for
/// cross-architecture archive inspection when executing `--capabilities` fails
/// with `ENOEXEC`.
#[used]
static CAPABILITIES_MARKER: [u8; CAPABILITIES_MARKER_BYTES.len()] = {
    let mut buf = [0u8; CAPABILITIES_MARKER_BYTES.len()];
    let mut i = 0;
    while i < CAPABILITIES_MARKER_BYTES.len() {
        buf[i] = CAPABILITIES_MARKER_BYTES[i];
        i += 1;
    }
    buf
};

#[cfg(unix)]
#[derive(Deserialize)]
struct SnapshotOwner {
    #[serde(default)]
    boot_id: Option<String>,
}

/// Guard that cancels the one-shot startup sweep if the daemon stops before
/// the blocking scan finishes (never waiting on drop).
pub struct StartupSweepGuard {
    #[cfg(unix)]
    cancelled: Arc<AtomicBool>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for StartupSweepGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.cancelled.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Schedules the one-shot post-reboot snapshot sweep once per daemon start,
/// strictly off the serving path (executed on Tokio's blocking pool).
pub fn spawn_startup_sweep(data_dir: PathBuf) -> StartupSweepGuard {
    let _ = std::hint::black_box(&CAPABILITIES_MARKER);
    #[cfg(unix)]
    {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel_task = Arc::clone(&cancelled);
        let handle = tokio::spawn(async move {
            if cancel_task.load(Ordering::Acquire) {
                return;
            }
            let dir = data_dir.clone();
            match tokio::task::spawn_blocking(move || {
                sweep_prior_boot_snapshots(&dir, &cancel_task)
            })
            .await
            {
                Ok(removed) if removed > 0 => {
                    info!(
                        dir = %data_dir.display(),
                        removed,
                        "{STARTUP_SWEEP_DONE_LOG}"
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    debug!(
                        dir = %data_dir.display(),
                        error = %error,
                        "background verification snapshot startup sweep ended early"
                    );
                }
            }
        });
        StartupSweepGuard {
            cancelled,
            handle: Some(handle),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
        StartupSweepGuard { handle: None }
    }
}

/// Removes abandoned `.threads.sqlite.bg-verify-*` snapshots from `data_dir`
/// whose recorded `boot_id` differs from the current boot ID and whose `.lock`
/// can be acquired non-blocking.
pub fn sweep_abandoned_snapshots(data_dir: &Path) -> usize {
    #[cfg(unix)]
    {
        let never_cancelled = AtomicBool::new(false);
        sweep_prior_boot_snapshots(data_dir, &never_cancelled)
    }
    #[cfg(not(unix))]
    {
        let _ = data_dir;
        0
    }
}

#[cfg(unix)]
fn sidecar(base: &Path, suffix: &str) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

#[cfg(unix)]
pub(crate) fn current_boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        fs_err::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn sysctlbyname(
                name: *const std::ffi::c_char,
                oldp: *mut std::ffi::c_void,
                oldlenp: *mut usize,
                newp: *mut std::ffi::c_void,
                newlen: usize,
            ) -> std::ffi::c_int;
        }
        let mut buf = [0u8; 128];
        let mut len = buf.len();
        let name = c"kern.bootsessionuuid";
        // SAFETY: `name` is a valid NUL-terminated C string, `buf` is valid for
        // `len` writable bytes, and `newp` is null with `newlen == 0` (read-only).
        let rc = unsafe {
            sysctlbyname(
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || len == 0 {
            return None;
        }
        let raw = &buf[..len.min(buf.len())];
        let trimmed = raw.split(|&b| b == 0).next().unwrap_or(raw);
        std::str::from_utf8(trimmed)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(unix)]
fn read_regular_owner_file(path: &Path) -> Option<String> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use std::io::Read;

    let fd = openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let file = std::fs::File::from(fd);
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(4096).read_to_string(&mut text).ok()?;
    Some(text)
}

#[cfg(unix)]
fn owner_is_from_prior_boot(snap: &Path, cur_boot: &str) -> bool {
    let owner_path = sidecar(snap, ".owner");
    let Some(text) = read_regular_owner_file(&owner_path) else {
        return false;
    };
    let Ok(owner) = serde_json::from_str::<SnapshotOwner>(&text) else {
        return false;
    };
    owner
        .boot_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|recorded| !recorded.is_empty() && recorded != cur_boot)
}

/// Opens (or creates with `0o600` without following symlinks) `<snap>.lock`
/// and tries to acquire a non-blocking exclusive `flock(2)`. Returns:
/// - `Ok(Some(file))` if a regular lock file was opened and exclusively locked,
/// - `Ok(None)` if an active verifier holds the lock, or if `<snap>.lock` is a
///   symlink (including a dangling symlink) or non-regular file.
#[cfg(unix)]
fn try_lock_snapshot(snap: &Path) -> Result<Option<std::fs::File>> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use std::os::unix::fs::MetadataExt;

    let lock_path = sidecar(snap, ".lock");
    for _ in 0..3 {
        let fd = match openat(
            CWD,
            &lock_path,
            OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) {
            Ok(fd) => fd,
            Err(err) if err == rustix::io::Errno::LOOP || err == rustix::io::Errno::ISDIR => {
                return Ok(None);
            }
            Err(err) => {
                return Err(std::io::Error::from(err))
                    .with_context(|| format!("opening {}", lock_path.display()));
            }
        };
        let file = std::fs::File::from(fd);
        let fd_meta = file.metadata()?;
        if !fd_meta.file_type().is_file() {
            return Ok(None);
        }
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => match fs_err::symlink_metadata(&lock_path) {
                Ok(path_meta)
                    if path_meta.file_type().is_file()
                        && path_meta.dev() == fd_meta.dev()
                        && path_meta.ino() == fd_meta.ino() =>
                {
                    return Ok(Some(file));
                }
                _ => continue,
            },
            Err(err) if err == rustix::io::Errno::WOULDBLOCK || err == rustix::io::Errno::AGAIN => {
                return Ok(None);
            }
            Err(err) => {
                return Err(std::io::Error::from(err))
                    .with_context(|| format!("locking {}", lock_path.display()));
            }
        }
    }
    Ok(None)
}

#[cfg(unix)]
fn remove_regular_file(path: &Path) {
    if fs_err::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file()) {
        let _ = fs_err::remove_file(path);
    }
}

#[cfg(unix)]
fn remove_snapshot_files(snap: &Path) {
    remove_regular_file(snap);
    remove_regular_file(&sidecar(snap, "-wal"));
    remove_regular_file(&sidecar(snap, "-shm"));
    remove_regular_file(&sidecar(snap, "-journal"));
    remove_regular_file(&sidecar(snap, ".owner"));
    remove_regular_file(&sidecar(snap, ".lock"));
}

#[cfg(unix)]
fn sweep_prior_boot_snapshots(data_dir: &Path, cancelled: &AtomicBool) -> usize {
    if cancelled.load(Ordering::Acquire) {
        return 0;
    }
    let Some(cur_boot) = current_boot_id() else {
        return 0;
    };
    let Ok(entries) = fs_err::read_dir(data_dir) else {
        return 0;
    };
    let mut base_snaps = Vec::new();
    let mut orphan_owners = Vec::new();
    for entry in entries.flatten() {
        if cancelled.load(Ordering::Acquire) {
            return 0;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !name.starts_with(BG_VERIFY_SNAP_PREFIX) {
            continue;
        }
        let path = entry.path();
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            continue;
        }
        if let Some(base) = name.strip_suffix(".owner") {
            orphan_owners.push(data_dir.join(base));
        } else if !name.ends_with(".lock")
            && !name.ends_with("-wal")
            && !name.ends_with("-shm")
            && !name.ends_with("-journal")
        {
            base_snaps.push(path);
        }
    }

    let mut removed = 0usize;
    for snap in base_snaps {
        if cancelled.load(Ordering::Acquire) {
            return removed;
        }
        // Only touch snapshots definitively created before a reboot.
        if !owner_is_from_prior_boot(&snap, &cur_boot) {
            continue;
        }
        if cancelled.load(Ordering::Acquire) {
            return removed;
        }
        let lock_guard = match try_lock_snapshot(&snap) {
            Ok(Some(f)) => f,
            Ok(None) | Err(_) => continue,
        };
        if cancelled.load(Ordering::Acquire) {
            drop(lock_guard);
            return removed;
        }
        if !snap.exists() || !owner_is_from_prior_boot(&snap, &cur_boot) {
            drop(lock_guard);
            continue;
        }
        if cancelled.load(Ordering::Acquire) {
            drop(lock_guard);
            return removed;
        }
        remove_snapshot_files(&snap);
        drop(lock_guard);
        removed += 1;
    }

    // Also clean up stray prior-boot sidecars whose base snapshot was already
    // deleted or never finished cloning before the reboot.
    for base_path in orphan_owners {
        if cancelled.load(Ordering::Acquire) {
            return removed;
        }
        if base_path.exists() || !owner_is_from_prior_boot(&base_path, &cur_boot) {
            continue;
        }
        if cancelled.load(Ordering::Acquire) {
            return removed;
        }
        let lock_guard = match try_lock_snapshot(&base_path) {
            Ok(Some(f)) => f,
            Ok(None) | Err(_) => continue,
        };
        if cancelled.load(Ordering::Acquire) || base_path.exists() {
            drop(lock_guard);
            continue;
        }
        remove_snapshot_files(&base_path);
        drop(lock_guard);
    }

    removed
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{OpenOptionsExt, symlink};

    #[test]
    fn sweeps_only_prior_boot_unlocked_snapshots_and_never_touches_same_boot_or_locked() {
        let cur_boot = current_boot_id().expect("Unix test host must expose a boot ID");
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let live_pid = std::process::id();

        // 1. Prior-boot unlocked snapshot (even with reused live PID) + sidecars -> MUST sweep!
        let prior_boot = data.join(format!(".threads.sqlite.bg-verify-{live_pid}-1000"));
        let prior_wal = data.join(format!(".threads.sqlite.bg-verify-{live_pid}-1000-wal"));
        let prior_owner = data.join(format!(".threads.sqlite.bg-verify-{live_pid}-1000.owner"));
        let prior_lock = data.join(format!(".threads.sqlite.bg-verify-{live_pid}-1000.lock"));
        fs_err::write(&prior_boot, b"prior-boot-snapshot").unwrap();
        fs_err::write(&prior_wal, b"prior-wal").unwrap();
        fs_err::write(
            &prior_owner,
            format!(
                "{{\"creator_pid\":{live_pid},\"created_at\":1,\"boot_id\":\"00000000-prior\"}}"
            ),
        )
        .unwrap();
        fs_err::write(&prior_lock, b"").unwrap();

        // 2. Same-boot snapshot (even with dead PID and old timestamp) -> NEVER touched!
        let same_boot = data.join(".threads.sqlite.bg-verify-99999999-2000");
        let same_boot_owner = data.join(".threads.sqlite.bg-verify-99999999-2000.owner");
        fs_err::write(&same_boot, b"same-boot-snapshot").unwrap();
        fs_err::write(
            &same_boot_owner,
            format!("{{\"creator_pid\":99999999,\"created_at\":1,\"boot_id\":\"{cur_boot}\"}}"),
        )
        .unwrap();

        // 3. Snapshot without `.owner` (or missing `boot_id`) -> NEVER touched!
        let no_owner = data.join(".threads.sqlite.bg-verify-99999999-3000");
        fs_err::write(&no_owner, b"no-owner-snapshot").unwrap();
        let no_boot_id = data.join(".threads.sqlite.bg-verify-99999999-3001");
        let no_boot_id_owner = data.join(".threads.sqlite.bg-verify-99999999-3001.owner");
        fs_err::write(&no_boot_id, b"no-boot-id-snapshot").unwrap();
        fs_err::write(
            &no_boot_id_owner,
            b"{\"creator_pid\":99999999,\"created_at\":1}",
        )
        .unwrap();

        // 4. Active `flock`-locked verifier (even with prior `boot_id`) -> NEVER touched!
        let locked = data.join(".threads.sqlite.bg-verify-88888888-4000");
        let locked_owner = data.join(".threads.sqlite.bg-verify-88888888-4000.owner");
        let locked_lock_path = data.join(".threads.sqlite.bg-verify-88888888-4000.lock");
        fs_err::write(&locked, b"active-locked").unwrap();
        fs_err::write(
            &locked_owner,
            b"{\"creator_pid\":88888888,\"created_at\":1,\"boot_id\":\"00000000-prior\"}",
        )
        .unwrap();
        let active_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&locked_lock_path)
            .unwrap();
        rustix::fs::flock(
            &active_lock,
            rustix::fs::FlockOperation::NonBlockingLockExclusive,
        )
        .unwrap();

        // 5. Unrelated `threads.sqlite` -> NEVER touched!
        let threads_db = data.join("threads.sqlite");
        fs_err::write(&threads_db, b"live-db").unwrap();

        assert_eq!(sweep_abandoned_snapshots(data), 1);
        assert!(!prior_boot.exists());
        assert!(!prior_wal.exists());
        assert!(!prior_owner.exists());
        assert!(!prior_lock.exists());
        assert!(
            same_boot.exists(),
            "same-boot snapshot must never be touched"
        );
        assert!(same_boot_owner.exists());
        assert!(
            no_owner.exists(),
            "snapshot without .owner must not be touched"
        );
        assert!(
            no_boot_id.exists(),
            "snapshot without boot_id must not be touched"
        );
        assert!(
            locked.exists(),
            "flock-locked snapshot must never be touched"
        );
        assert!(threads_db.exists());

        // Unlocking lets a subsequent sweep reclaim the prior-boot snapshot.
        rustix::fs::flock(&active_lock, rustix::fs::FlockOperation::Unlock).unwrap();
        drop(active_lock);
        assert_eq!(sweep_abandoned_snapshots(data), 1);
        assert!(!locked.exists());
        assert!(!locked_owner.exists());
        assert!(!locked_lock_path.exists());
        assert!(same_boot.exists());
    }

    #[test]
    fn dangling_lock_symlink_never_creates_external_target() {
        let outer = tempfile::tempdir().unwrap();
        let data = outer.path().join("data");
        fs_err::create_dir_all(&data).unwrap();
        let outside = outer.path().join("outside-created");

        let snap = data.join(".threads.sqlite.bg-verify-99999999-6000");
        let owner = data.join(".threads.sqlite.bg-verify-99999999-6000.owner");
        let lock = data.join(".threads.sqlite.bg-verify-99999999-6000.lock");
        fs_err::write(&snap, b"prior-snap").unwrap();
        fs_err::write(
            &owner,
            b"{\"creator_pid\":99999999,\"created_at\":1,\"boot_id\":\"00000000-prior\"}",
        )
        .unwrap();
        symlink(&outside, &lock).unwrap();

        assert_eq!(sweep_abandoned_snapshots(&data), 0);
        assert!(
            !outside.exists(),
            "dangling .lock symlink must never create external target"
        );
        assert!(
            snap.exists(),
            "snapshot with symlinked .lock must be skipped"
        );
    }

    #[test]
    fn dropping_guard_cancels_queued_blocking_sweep_before_mutation() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let snap = dir.path().join(".threads.sqlite.bg-verify-99999999-7000");
            let owner = dir
                .path()
                .join(".threads.sqlite.bg-verify-99999999-7000.owner");
            fs_err::write(&snap, b"queued-prior-snap").unwrap();
            fs_err::write(
                &owner,
                b"{\"creator_pid\":99999999,\"created_at\":1,\"boot_id\":\"00000000-prior\"}",
            )
            .unwrap();

            let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let blocker = tokio::task::spawn_blocking(move || {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
            });
            started_rx.recv().unwrap();

            let guard = spawn_startup_sweep(dir.path().to_path_buf());
            tokio::task::yield_now().await;
            drop(guard);

            release_tx.send(()).unwrap();
            blocker.await.unwrap();
            tokio::task::spawn_blocking(|| {}).await.unwrap();

            assert!(
                snap.exists(),
                "queued blocking sweep must observe cancellation after guard drop"
            );
            assert!(owner.exists());
        });
    }
}
