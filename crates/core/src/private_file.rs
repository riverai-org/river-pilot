//! Credentials River Pilot keeps in its data directory: one regular file per
//! secret, readable only by its owner (mode 0600), replaced in one rename and
//! never followed through a symlink. The ChatGPT session and the web search
//! key use it.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::io::{ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt};
use std::path::Path;

#[cfg(unix)]
use anyhow::ensure;
use anyhow::{Context, Result, bail};
#[cfg(unix)]
use fs_err::os::unix::fs::OpenOptionsExt;
use uuid::Uuid;

/// The file's contents, or `None` when it does not exist. Opens with
/// `O_NOFOLLOW | O_NONBLOCK` and checks `fstat` on the open descriptor on Unix
/// (mode `0600`), or refuses reparse points and enforces a regular file on
/// Windows. `label` names the secret in errors, never its value.
pub(crate) fn read(path: &Path, label: &str) -> Result<Option<Vec<u8>>> {
    #[cfg(unix)]
    {
        let mut file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
                bail!("{label} file must be a regular file with mode 0600");
            }
            Err(error) => return Err(error).with_context(|| format!("Inspect {label}")),
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("Inspect {label}"))?;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o600,
            "{label} file must be a regular file with mode 0600"
        );
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .with_context(|| format!("Read {label}"))?;
        Ok(Some(bytes))
    }
    #[cfg(windows)]
    {
        let mut file =
            match river_pilot_installer::ipc::open_disk_file_nofollow(path, true, false, false) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) if river_pilot_installer::ipc::is_nofollow_refused(&error) => {
                    bail!("{label} file must be a private regular file");
                }
                Err(error) => return Err(error).with_context(|| format!("Inspect {label}")),
            };
        river_pilot_installer::ipc::UserOnlySecurity::verify_file_owner_only(&file, path)
            .with_context(|| format!("{label} file must be a private regular file"))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .with_context(|| format!("Read {label}"))?;
        Ok(Some(bytes))
    }
}

/// Whether a secret file exists, without reading it.
pub(crate) fn exists(path: &Path) -> bool {
    fs_err::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Stages `bytes` into a new private temporary file (`0600` on Unix,
/// current-user DACL on Windows) and flushes its contents to disk before
/// closing the handle.
fn stage_private_temp(temporary: &Path, bytes: &[u8], label: &str) -> Result<()> {
    #[cfg(unix)]
    {
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(temporary)
            .with_context(|| format!("Create private {label} file"))?;
        file.write_all(bytes)
            .with_context(|| format!("Write {label}"))?;
        file.sync_all().with_context(|| format!("Sync {label}"))?;
        Ok(())
    }
    #[cfg(windows)]
    {
        let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
            .with_context(|| format!("Build DACL for private {label} file"))?;
        let mut file = security
            .create_new_file(temporary)
            .with_context(|| format!("Create private {label} file"))?;
        file.write_all(bytes)
            .with_context(|| format!("Write {label}"))?;
        file.sync_all().with_context(|| format!("Sync {label}"))?;
        Ok(())
    }
}

/// Flushes a newly published file entry to stable storage (directory `sync_all`
/// on Unix; post-publish `open_disk_file_nofollow` + `sync_all` on Windows to
/// commit the NTFS directory/MFT update).
fn sync_published(path: &Path, label: &str) -> Result<()> {
    #[cfg(unix)]
    {
        sync_directory(path, label)
    }
    #[cfg(windows)]
    {
        let synced = river_pilot_installer::ipc::open_disk_file_nofollow(path, true, true, false)
            .with_context(|| format!("Reopen {label} after replace"))?;
        synced
            .sync_all()
            .with_context(|| format!("Flush {label} after replace"))?;
        Ok(())
    }
}

fn remove_temporary(temporary: &Path, label: &str) -> Result<()> {
    match fs_err::remove_file(temporary) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Remove incomplete {label}")),
    }
}

fn is_hard_link_unsupported(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(code)
                if code == rustix::io::Errno::PERM.raw_os_error()
                    || code == rustix::io::Errno::OPNOTSUPP.raw_os_error()
                    || code == rustix::io::Errno::NOTSUP.raw_os_error()
                    || code == rustix::io::Errno::NOSYS.raw_os_error()
        )
    }
    #[cfg(windows)]
    {
        // ERROR_INVALID_FUNCTION (1), ERROR_ACCESS_DENIED (5), ERROR_NOT_SUPPORTED (50).
        error.kind() == ErrorKind::Unsupported || matches!(error.raw_os_error(), Some(1 | 5 | 50))
    }
}

/// Atomically moves `from` to `to` only when `to` does not exist yet
/// (`renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on
/// macOS, `MoveFileExW(..., 0)` on Windows). Never clobbers an existing entry
/// and never exposes an empty or partially written destination file.
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            from,
            rustix::fs::CWD,
            to,
            rustix::fs::RenameFlags::NOREPLACE,
        )
        .map_err(std::io::Error::from)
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

/// Atomic no-clobber fallback for filesystems that do not support hard links:
/// publishes the completed, synced staging file via `rename_noreplace`, or
/// cleans up the staging file and fails without ever creating an incomplete
/// destination entry.
fn publish_via_rename_noreplace(temporary: &Path, path: &Path, label: &str) -> Result<bool> {
    match rename_noreplace(temporary, path) {
        Ok(()) => {
            sync_published(path, label)?;
            Ok(true)
        }
        Err(error)
            if error.kind() == ErrorKind::AlreadyExists
                || error.kind() == ErrorKind::IsADirectory =>
        {
            remove_temporary(temporary, label)?;
            Ok(false)
        }
        Err(error) => {
            let _ = fs_err::remove_file(temporary);
            Err(error).with_context(|| format!("Publish private {label} file"))
        }
    }
}

fn write_if_absent_with<S, L>(
    path: &Path,
    bytes: &[u8],
    label: &str,
    stage: S,
    link: L,
) -> Result<bool>
where
    S: FnOnce(&Path, &[u8], &str) -> Result<()>,
    L: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    if let Err(error) = stage(&temporary, bytes, label) {
        let _ = fs_err::remove_file(&temporary);
        return Err(error);
    }
    match link(&temporary, path) {
        Ok(()) => {
            remove_temporary(&temporary, label)?;
            sync_published(path, label)?;
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            remove_temporary(&temporary, label)?;
            Ok(false)
        }
        Err(error) if is_hard_link_unsupported(&error) => {
            publish_via_rename_noreplace(&temporary, path, label)
        }
        Err(error) => {
            let _ = fs_err::remove_file(&temporary);
            Err(error).with_context(|| format!("Publish private {label} file"))
        }
    }
}

/// Replaces the file with `bytes` through a private staging file, then flushes
/// the replacement to stable storage (directory `sync_all` on Unix;
/// POSIX-semantic `fs_err::rename` plus post-rename `open_disk_file_nofollow`
/// and `sync_all` on Windows so replacements work even with concurrent open
/// readers and commit the NTFS directory/MFT update to disk).
pub(crate) fn write(path: &Path, bytes: &[u8], label: &str) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let result = (|| {
        stage_private_temp(&temporary, bytes, label)?;
        fs_err::rename(&temporary, path).with_context(|| format!("Replace {label}"))?;
        sync_published(path, label)
    })();
    if result.is_err() {
        remove_temporary(&temporary, label)?;
    }
    result
}

/// Atomically creates `path` with `bytes` only when no directory entry exists
/// at `path` yet, returning `true` if this call published the file and `false`
/// if an entry already existed (leaving any existing file, symlink, or
/// directory untouched).
///
/// Stages the complete payload in a private sibling temp file (`0600` on Unix,
/// current-user DACL on Windows), fsyncs it, links it into place without
/// clobbering via `hard_link`, removes the temp file, and flushes the
/// published entry to stable storage. On filesystems that do not support hard
/// links, falls back to atomic no-clobber rename (`RENAME_NOREPLACE` /
/// `RENAME_EXCL` / `MoveFileExW(..., 0)`) of the completed staging file so an
/// empty or partially written destination file is never exposed.
pub(crate) fn write_if_absent(path: &Path, bytes: &[u8], label: &str) -> Result<bool> {
    write_if_absent_with(path, bytes, label, stage_private_temp, |from, to| {
        std::fs::hard_link(from, to)
    })
}

/// Appends `bytes` to the file, creating it private (0600 on Unix, protected
/// current-user DACL on Windows) when absent, and syncs.
pub(crate) fn append(path: &Path, bytes: &[u8], label: &str) -> Result<()> {
    #[cfg(unix)]
    {
        let mut file = match std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .mode(0o600)
            .open(path)
        {
            Ok(file) => file,
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(code)
                        if code == rustix::io::Errno::LOOP.raw_os_error()
                            || code == rustix::io::Errno::ISDIR.raw_os_error()
                            || code == rustix::io::Errno::NXIO.raw_os_error()
                ) =>
            {
                bail!("{label} file must be a regular file with mode 0600");
            }
            Err(error) => {
                return Err(error).with_context(|| format!("Open private {label} file"));
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("Inspect {label}"))?;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o777 == 0o600,
            "{label} file must be a regular file with mode 0600"
        );
        file.write_all(bytes)
            .with_context(|| format!("Append to {label}"))?;
        file.sync_all().with_context(|| format!("Sync {label}"))
    }
    #[cfg(windows)]
    {
        let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
            .with_context(|| format!("Build DACL for private {label} file"))?;
        match security.create_new_file(path) {
            Ok(created) => {
                // Close the `GENERIC_WRITE` creation handle and reopen with
                // `FILE_APPEND_DATA` below so two concurrent initial creators
                // both append atomically without overwriting offset 0.
                drop(created);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Open private {label} file"));
            }
        }
        let mut file =
            river_pilot_installer::ipc::open_disk_file_nofollow(path, false, false, true)
                .with_context(|| format!("{label} file must be a private regular file"))?;
        river_pilot_installer::ipc::UserOnlySecurity::verify_file_owner_only(&file, path)
            .with_context(|| format!("{label} file must be a private regular file"))?;
        file.write_all(bytes)
            .with_context(|| format!("Append to {label}"))?;
        file.sync_all().with_context(|| format!("Sync {label}"))
    }
}

/// Deletes the file; a missing file is already removed.
pub(crate) fn remove(path: &Path, label: &str) -> Result<()> {
    match fs_err::remove_file(path) {
        Ok(()) => sync_directory(path, label),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Remove {label}")),
    }
}

/// Deletes an ephemeral file (such as a short-lived local probe in `/tmp`)
/// without fsyncing its parent directory; a missing file is already removed.
pub(crate) fn remove_ephemeral(path: &Path, label: &str) -> Result<()> {
    match fs_err::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Remove {label}")),
    }
}

fn sync_directory(path: &Path, label: &str) -> Result<()> {
    #[cfg(unix)]
    {
        fs_err::File::open(
            path.parent()
                .with_context(|| format!("{label} path has no parent"))?,
        )?
        .sync_all()
        .with_context(|| format!("Sync {label} directory"))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, label);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    #[test]
    fn read_uses_nofollow_and_fstat_to_enforce_private_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secret");
        assert_eq!(read(&target, "test secret").unwrap(), None);

        write(&target, b"hello", "test secret").unwrap();
        assert_eq!(
            read(&target, "test secret").unwrap(),
            Some(b"hello".to_vec())
        );

        // Symlink to a valid 0600 file must be refused by O_NOFOLLOW.
        let link = dir.path().join("link");
        symlink(&target, &link).unwrap();
        let err = read(&link, "test secret").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );

        // Directory must be refused by fstat.
        let subdir = dir.path().join("dir");
        fs_err::create_dir(&subdir).unwrap();
        let err = read(&subdir, "test secret").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );

        // Regular file with mode != 0600 must be refused by fstat.
        fs_err::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = read(&target, "test secret").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );

        // Dangling symlink must be refused by O_NOFOLLOW rather than treated as missing.
        let dangling = dir.path().join("dangling");
        symlink(dir.path().join("does-not-exist"), &dangling).unwrap();
        let err = read(&dangling, "test secret").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );

        // FIFO must be refused without blocking (O_NONBLOCK + fstat).
        let fifo = dir.path().join("pipe");
        let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path string read by `mkfifo`.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0, "mkfifo");
        let err = read(&fifo, "test secret").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );
    }

    #[test]
    fn append_uses_nofollow_nonblock_and_fstat_to_enforce_private_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("journal");
        append(&target, b"line1\n", "test journal").unwrap();
        append(&target, b"line2\n", "test journal").unwrap();
        assert_eq!(
            read(&target, "test journal").unwrap(),
            Some(b"line1\nline2\n".to_vec())
        );

        // Symlink to a valid 0600 file must be refused without modifying the target.
        let link = dir.path().join("link");
        symlink(&target, &link).unwrap();
        let err = append(&link, b"nope\n", "test journal").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );
        assert_eq!(
            read(&target, "test journal").unwrap(),
            Some(b"line1\nline2\n".to_vec())
        );

        // Directory and FIFO must be refused without blocking.
        let subdir = dir.path().join("dir");
        fs_err::create_dir(&subdir).unwrap();
        let err = append(&subdir, b"nope\n", "test journal").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );

        let fifo = dir.path().join("pipe");
        let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path string read by `mkfifo`.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0, "mkfifo");
        let err = append(&fifo, b"nope\n", "test journal").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );

        // Regular file with mode != 0600 must be refused without appending.
        fs_err::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = append(&target, b"nope\n", "test journal").unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file with mode 0600"),
            "{err:#}"
        );
        assert_eq!(fs_err::read_to_string(&target).unwrap(), "line1\nline2\n");
    }

    #[test]
    fn write_if_absent_is_atomic_no_clobber_and_cleans_up_temp_files() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("secret.key");

        // Fresh creation publishes 0600 file and leaves no temp files.
        assert!(write_if_absent(&target, b"winner", "test secret").unwrap());
        assert_eq!(
            fs_err::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            read(&target, "test secret").unwrap(),
            Some(b"winner".to_vec())
        );

        // Second call never overwrites the existing file and cleans up its temp file.
        assert!(!write_if_absent(&target, b"loser", "test secret").unwrap());
        assert_eq!(
            read(&target, "test secret").unwrap(),
            Some(b"winner".to_vec())
        );

        // Existing live symlink, dangling symlink, directory, and FIFO are never clobbered.
        let link = dir.path().join("link.key");
        symlink(&target, &link).unwrap();
        assert!(!write_if_absent(&link, b"nope", "test secret").unwrap());
        assert_eq!(
            read(&target, "test secret").unwrap(),
            Some(b"winner".to_vec())
        );
        assert!(
            fs_err::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let dangling = dir.path().join("dangling.key");
        let missing = dir.path().join("missing-target");
        symlink(&missing, &dangling).unwrap();
        assert!(!write_if_absent(&dangling, b"nope", "test secret").unwrap());
        assert!(!missing.exists());
        assert!(
            fs_err::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let subdir = dir.path().join("dir.key");
        fs_err::create_dir(&subdir).unwrap();
        assert!(!write_if_absent(&subdir, b"nope", "test secret").unwrap());
        assert!(fs_err::symlink_metadata(&subdir).unwrap().is_dir());

        let fifo = dir.path().join("pipe.key");
        let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path string read by `mkfifo`.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0, "mkfifo");
        assert!(!write_if_absent(&fifo, b"nope", "test secret").unwrap());

        let leftovers: Vec<_> = fs_err::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        // Concurrent `write_if_absent` (simulating cross-process race): exactly one winner.
        const THREADS: usize = 16;
        let race_dir = tempfile::tempdir().unwrap();
        let race_target = race_dir.path().join("raced.key");
        let barrier = Arc::new(Barrier::new(THREADS));
        let outcomes: Vec<(bool, [u8; 32])> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|idx| {
                    let target = race_target.as_path();
                    let barrier = Arc::clone(&barrier);
                    let candidate = [idx as u8 + 1; 32];
                    scope.spawn(move || {
                        barrier.wait();
                        let won = write_if_absent(target, &candidate, "test secret").unwrap();
                        (won, candidate)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });
        let winners: Vec<_> = outcomes.iter().filter(|(won, _)| *won).collect();
        assert_eq!(winners.len(), 1, "exactly one creator must win");
        assert_eq!(
            read(&race_target, "test secret").unwrap().as_deref(),
            Some(winners[0].1.as_slice())
        );
        let race_leftovers: Vec<_> = fs_err::read_dir(race_dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            race_leftovers.is_empty(),
            "leftover temp files after race: {race_leftovers:?}"
        );
    }

    #[test]
    fn write_if_absent_fallback_publishes_atomically_and_survives_interrupted_writer() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let unsupported_errnos = [
            rustix::io::Errno::PERM,
            rustix::io::Errno::OPNOTSUPP,
            rustix::io::Errno::NOTSUP,
            rustix::io::Errno::NOSYS,
        ];

        // Every hard-link-unsupported errno falls back to atomic `rename_noreplace`.
        for (idx, errno) in unsupported_errnos.into_iter().enumerate() {
            let target = dir.path().join(format!("fallback-{idx}.key"));
            let won = write_if_absent_with(
                &target,
                b"first",
                "test secret",
                stage_private_temp,
                |_, _| Err(std::io::Error::from(errno)),
            )
            .unwrap();
            assert!(won, "errno {errno:?} should publish atomically");
            assert_eq!(
                fs_err::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                read(&target, "test secret").unwrap(),
                Some(b"first".to_vec())
            );
            let again = write_if_absent_with(
                &target,
                b"second",
                "test secret",
                stage_private_temp,
                |_, _| Err(std::io::Error::from(errno)),
            )
            .unwrap();
            assert!(!again, "errno {errno:?} must never clobber existing file");
            assert_eq!(
                read(&target, "test secret").unwrap(),
                Some(b"first".to_vec())
            );
        }

        // Forced fallback never clobbers live symlink, dangling symlink, directory, or FIFO.
        let existing = dir.path().join("fallback-0.key");
        let link = dir.path().join("fallback-link.key");
        symlink(&existing, &link).unwrap();
        assert!(
            !write_if_absent_with(&link, b"nope", "test secret", stage_private_temp, |_, _| {
                Err(std::io::Error::from(rustix::io::Errno::OPNOTSUPP))
            })
            .unwrap()
        );
        assert_eq!(
            read(&existing, "test secret").unwrap(),
            Some(b"first".to_vec())
        );
        assert!(
            fs_err::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        let dangling = dir.path().join("fallback-dangling.key");
        let missing = dir.path().join("fallback-missing-target");
        symlink(&missing, &dangling).unwrap();
        assert!(
            !write_if_absent_with(
                &dangling,
                b"nope",
                "test secret",
                stage_private_temp,
                |_, _| { Err(std::io::Error::from(rustix::io::Errno::OPNOTSUPP)) }
            )
            .unwrap()
        );
        assert!(!missing.exists());

        let subdir = dir.path().join("fallback-dir.key");
        fs_err::create_dir(&subdir).unwrap();
        assert!(
            !write_if_absent_with(
                &subdir,
                b"nope",
                "test secret",
                stage_private_temp,
                |_, _| { Err(std::io::Error::from(rustix::io::Errno::OPNOTSUPP)) }
            )
            .unwrap()
        );
        assert!(fs_err::symlink_metadata(&subdir).unwrap().is_dir());

        let fifo = dir.path().join("fallback-pipe.key");
        let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path string read by `mkfifo`.
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0, "mkfifo");
        assert!(
            !write_if_absent_with(&fifo, b"nope", "test secret", stage_private_temp, |_, _| {
                Err(std::io::Error::from(rustix::io::Errno::OPNOTSUPP))
            })
            .unwrap()
        );

        // Interrupted writer during staging (partial write before crash/error)
        // must never create an empty or truncated destination file and must
        // clean up the temp file so the next creator succeeds.
        let interrupted = dir.path().join("interrupted.key");
        let err = write_if_absent_with(
            &interrupted,
            &[0xAA; 32],
            "test secret",
            |temp, bytes, _| {
                let mut file = fs_err::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(temp)?;
                file.write_all(&bytes[..5])?;
                bail!("simulated writer interruption before publish")
            },
            |_, _| Err(std::io::Error::from(rustix::io::Errno::OPNOTSUPP)),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("interruption"), "{err:#}");
        assert!(
            fs_err::symlink_metadata(&interrupted).is_err(),
            "destination file must never exist after an interrupted staging write"
        );
        assert!(
            write_if_absent_with(
                &interrupted,
                &[0xBB; 32],
                "test secret",
                stage_private_temp,
                |_, _| Err(std::io::Error::from(rustix::io::Errno::OPNOTSUPP)),
            )
            .unwrap()
        );
        assert_eq!(
            read(&interrupted, "test secret").unwrap(),
            Some(vec![0xBB; 32])
        );

        // Concurrent creators through the forced `rename_noreplace` fallback:
        // exactly one winner, every concurrent reader sees complete bytes or None.
        const THREADS: usize = 16;
        let race_dir = tempfile::tempdir().unwrap();
        let race_target = race_dir.path().join("fallback-raced.key");
        let barrier = Arc::new(Barrier::new(THREADS));
        let outcomes: Vec<(bool, [u8; 32])> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|idx| {
                    let target = race_target.as_path();
                    let barrier = Arc::clone(&barrier);
                    let candidate = [idx as u8 + 1; 32];
                    scope.spawn(move || {
                        barrier.wait();
                        let won = write_if_absent_with(
                            target,
                            &candidate,
                            "test secret",
                            stage_private_temp,
                            |_, _| Err(std::io::Error::from(rustix::io::Errno::OPNOTSUPP)),
                        )
                        .unwrap();
                        let observed = read(target, "test secret").unwrap().unwrap();
                        assert_eq!(observed.len(), 32, "must never observe partial bytes");
                        (won, candidate)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });
        let winners: Vec<_> = outcomes.iter().filter(|(won, _)| *won).collect();
        assert_eq!(winners.len(), 1, "exactly one fallback creator must win");
        assert_eq!(
            read(&race_target, "test secret").unwrap().as_deref(),
            Some(winners[0].1.as_slice())
        );

        for check_dir in [dir.path(), race_dir.path()] {
            let leftovers: Vec<_> = fs_err::read_dir(check_dir)
                .unwrap()
                .filter_map(std::result::Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
        }
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::sync::{Arc, Barrier};

    use super::*;

    #[test]
    fn write_read_append_and_remove_private_file_with_user_dacl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.bin");
        assert_eq!(read(&path, "test secret").unwrap(), None);

        write(&path, b"first", "test secret").unwrap();
        assert!(exists(&path));
        assert_eq!(read(&path, "test secret").unwrap(), Some(b"first".to_vec()));

        write(&path, b"replaced", "test secret").unwrap();
        assert_eq!(
            read(&path, "test secret").unwrap(),
            Some(b"replaced".to_vec())
        );

        append(&path, b"-more", "test secret").unwrap();
        assert_eq!(
            read(&path, "test secret").unwrap(),
            Some(b"replaced-more".to_vec())
        );

        remove(&path, "test secret").unwrap();
        assert_eq!(read(&path, "test secret").unwrap(), None);
    }

    #[test]
    fn write_if_absent_is_atomic_no_clobber_and_concurrent_with_user_dacl() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exclusive.bin");

        assert!(write_if_absent(&path, b"winner", "test secret").unwrap());
        assert!(!write_if_absent(&path, b"loser", "test secret").unwrap());
        assert_eq!(
            read(&path, "test secret").unwrap(),
            Some(b"winner".to_vec())
        );

        // Forced `MoveFileExW(..., 0)` fallback when hard links are unsupported.
        let fallback = dir.path().join("fallback.bin");
        assert!(
            write_if_absent_with(
                &fallback,
                b"first",
                "test secret",
                stage_private_temp,
                |_, _| { Err(std::io::Error::from(ErrorKind::Unsupported)) }
            )
            .unwrap()
        );
        assert!(
            !write_if_absent_with(
                &fallback,
                b"second",
                "test secret",
                stage_private_temp,
                |_, _| Err(std::io::Error::from(ErrorKind::Unsupported)),
            )
            .unwrap()
        );
        assert_eq!(
            read(&fallback, "test secret").unwrap(),
            Some(b"first".to_vec())
        );

        // Interrupted staging writer must never create the destination file.
        let interrupted = dir.path().join("interrupted.bin");
        assert!(
            write_if_absent_with(
                &interrupted,
                &[0xAA; 32],
                "test secret",
                |temp, bytes, _| {
                    let security =
                        river_pilot_installer::ipc::UserOnlySecurity::for_private_path()?;
                    let mut file = security.create_new_file(temp)?;
                    file.write_all(&bytes[..5])?;
                    bail!("simulated writer interruption before publish")
                },
                |_, _| Err(std::io::Error::from(ErrorKind::Unsupported)),
            )
            .is_err()
        );
        assert!(fs_err::symlink_metadata(&interrupted).is_err());

        // Concurrent creators racing on Windows: exactly one winner.
        const THREADS: usize = 16;
        let race_target = dir.path().join("raced.bin");
        let barrier = Arc::new(Barrier::new(THREADS));
        let outcomes: Vec<(bool, [u8; 32])> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|idx| {
                    let target = race_target.as_path();
                    let barrier = Arc::clone(&barrier);
                    let candidate = [idx as u8 + 1; 32];
                    scope.spawn(move || {
                        barrier.wait();
                        let won = write_if_absent(target, &candidate, "test secret").unwrap();
                        (won, candidate)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });
        let winners: Vec<_> = outcomes.iter().filter(|(won, _)| *won).collect();
        assert_eq!(winners.len(), 1, "exactly one creator must win");
        assert_eq!(
            read(&race_target, "test secret").unwrap().as_deref(),
            Some(winners[0].1.as_slice())
        );

        let leftovers: Vec<_> = fs_err::read_dir(dir.path())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }
}
