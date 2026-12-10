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

/// Replaces the file with `bytes` through a private staging file, then flushes
/// the replacement to stable storage (directory `sync_all` on Unix;
/// POSIX-semantic `fs_err::rename` plus post-rename `open_disk_file_nofollow`
/// and `sync_all` on Windows so replacements work even with concurrent open
/// readers and commit the NTFS directory/MFT update to disk).
pub(crate) fn write(path: &Path, bytes: &[u8], label: &str) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let result = (|| {
        #[cfg(unix)]
        {
            let mut file = fs_err::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)
                .with_context(|| format!("Create private {label} file"))?;
            file.write_all(bytes)
                .with_context(|| format!("Write {label}"))?;
            file.sync_all().with_context(|| format!("Sync {label}"))?;
            fs_err::rename(&temporary, path).with_context(|| format!("Replace {label}"))?;
            sync_directory(path, label)
        }
        #[cfg(windows)]
        {
            {
                let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
                    .with_context(|| format!("Build DACL for private {label} file"))?;
                let mut file = security
                    .create_new_file(&temporary)
                    .with_context(|| format!("Create private {label} file"))?;
                file.write_all(bytes)
                    .with_context(|| format!("Write {label}"))?;
                file.sync_all().with_context(|| format!("Sync {label}"))?;
            }
            fs_err::rename(&temporary, path).with_context(|| format!("Replace {label}"))?;
            let synced =
                river_pilot_installer::ipc::open_disk_file_nofollow(path, true, true, false)
                    .with_context(|| format!("Reopen {label} after replace"))?;
            synced
                .sync_all()
                .with_context(|| format!("Flush {label} after replace"))?;
            Ok(())
        }
    })();
    if result.is_err() {
        match fs_err::remove_file(&temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("Remove incomplete {label}")),
        }
    }
    result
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
}

#[cfg(all(test, windows))]
mod windows_tests {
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
}
