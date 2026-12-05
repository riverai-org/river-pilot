//! Free space on the filesystem that holds River Pilot's files. Under `Level::Low`
//! the daemon warns the user; under `Level::Floor` it refuses bulk writes,
//! so what is left goes to the store's small writes and turns can finish.

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const GIB: u64 = 1 << 30;

/// Under this, or a tenth of a smaller disk (`Space::low_bytes`: min(30 GiB,
/// 10%)), the daemon warns: a log line on each check and one Needs-you card,
/// withdrawn once space recovers.
pub const LOW_BYTES: u64 = 30 * GIB;
/// Under this, or a hundredth of a smaller disk (`Space::floor_bytes`:
/// min(5 GiB, 1%)), bulk writes are refused (`ensure_room`).
pub const FLOOR_BYTES: u64 = 5 * GIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Plenty,
    Low,
    Floor,
}

impl Space {
    /// The space on the filesystem holding `path`, or its nearest existing
    /// ancestor when `path` is not made yet.
    pub fn of(path: &Path) -> Result<Self> {
        let existing = path
            .ancestors()
            .find(|ancestor| ancestor.exists())
            .unwrap_or(path);
        #[cfg(unix)]
        {
            let stat = nix::sys::statvfs::statvfs(existing)
                .with_context(|| format!("reading free space on {}", existing.display()))?;
            let bytes = |blocks: u128| {
                u64::try_from(blocks * u128::from(stat.fragment_size())).unwrap_or(u64::MAX)
            };
            Ok(Self {
                free: bytes(u128::from(stat.blocks_available())),
                total: bytes(u128::from(stat.blocks())),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

            let wide: Vec<u16> = existing
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut free_available: u64 = 0;
            let mut total: u64 = 0;
            let mut total_free: u64 = 0;
            // SAFETY: `wide` is NUL-terminated UTF-16; output pointers are valid `u64`s.
            let ok = unsafe {
                GetDiskFreeSpaceExW(
                    wide.as_ptr(),
                    &raw mut free_available,
                    &raw mut total,
                    &raw mut total_free,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error())
                    .with_context(|| format!("reading free space on {}", existing.display()));
            }
            Ok(Self {
                free: free_available,
                total,
            })
        }
    }

    pub fn low_bytes(self) -> u64 {
        LOW_BYTES.min(self.total / 10)
    }

    pub fn floor_bytes(self) -> u64 {
        FLOOR_BYTES.min(self.total / 100)
    }

    pub fn level(self) -> Level {
        match self.free {
            free if free < self.floor_bytes() => Level::Floor,
            free if free < self.low_bytes() => Level::Low,
            _ => Level::Plenty,
        }
    }
}

/// A bulk write refused because its filesystem is under the floor.
#[derive(Debug)]
pub struct Refused {
    pub what: String,
    pub mount: PathBuf,
    pub space: Space,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "River Pilot did not save {}: the filesystem at {} has {} free, under River Pilot's floor of {}. Free space on {} to save it again",
            self.what,
            self.mount.display(),
            gib(self.space.free),
            gib(self.space.floor_bytes()),
            self.mount.display()
        )
    }
}

impl std::error::Error for Refused {}

/// Refuses writing `what` under `path` when `space`, the space on its
/// filesystem, is under the floor. Under the floor River Pilot refuses only its
/// bulk writes: a saved full tool output (`capture_output`; the model gets
/// the output bounded, with this error, and the turn goes on), a command's
/// full output capture (its first and last bytes are kept in memory
/// instead), a new attachment, and a thread's archive. The store's own
/// writes are never refused.
pub fn ensure_room(space: Space, path: &Path, what: &str) -> Result<(), Refused> {
    if space.level() != Level::Floor {
        return Ok(());
    }
    Err(Refused {
        what: what.to_owned(),
        mount: mount_point(path),
        space,
    })
}

/// Whether `error` is a write the disk had no room for: one `ensure_room`
/// refused, or one the filesystem failed as full.
pub fn no_room(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<Refused>()
            || cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::StorageFull)
    })
}

/// The mount point of the filesystem holding `path`: its highest existing
/// ancestor on the same device.
pub fn mount_point(path: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        let device = |ancestor: &Path| fs_err::metadata(ancestor).ok().map(|meta| meta.dev());
        let mut existing = path
            .ancestors()
            .skip_while(|ancestor| device(ancestor).is_none());
        let Some(first) = existing.next() else {
            return path.to_owned();
        };
        let on = device(first);
        existing
            .take_while(|ancestor| device(ancestor) == on)
            .last()
            .unwrap_or(first)
            .to_owned()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

        let existing = path
            .ancestors()
            .find(|ancestor| ancestor.exists())
            .unwrap_or(path);
        let wide: Vec<u16> = existing
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut buf = vec![0u16; wide.len().max(260) + 1];
        // SAFETY: `wide` is NUL-terminated UTF-16; `buf` holds `buf.len()` `u16`s.
        let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if ok != 0 {
            let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            if len > 0 {
                return PathBuf::from(String::from_utf16_lossy(&buf[..len]));
            }
        }
        existing.to_owned()
    }
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn space(free: u64, total: u64) -> Space {
        Space { free, total }
    }

    #[test]
    fn a_large_disk_is_low_under_30_gib_and_at_its_floor_under_5_gib() {
        let total = 2048 * GIB;
        assert_eq!(space(31 * GIB, total).level(), Level::Plenty);
        assert_eq!(space(30 * GIB, total).level(), Level::Plenty);
        assert_eq!(space(30 * GIB - 1, total).level(), Level::Low);
        assert_eq!(space(5 * GIB, total).level(), Level::Low);
        assert_eq!(space(5 * GIB - 1, total).level(), Level::Floor);
        assert_eq!(space(0, total).level(), Level::Floor);
    }

    #[test]
    fn a_small_disk_scales_both_thresholds_to_its_size() {
        let total = 100 * GIB;
        assert_eq!(space(11 * GIB, total).level(), Level::Plenty);
        assert_eq!(space(9 * GIB, total).level(), Level::Low);
        assert_eq!(space(2 * GIB, total).level(), Level::Low);
        assert_eq!(space(GIB / 2, total).level(), Level::Floor);
    }

    #[test]
    fn a_refusal_names_the_mount_and_the_free_space() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("captures").join("thread");
        ensure_room(space(10 * GIB, 100 * GIB), &path, "full tool output").unwrap();
        let refused =
            ensure_room(space(GIB / 2, 100 * GIB), &path, "full tool output").unwrap_err();
        let mount = mount_point(dir.path());
        assert_eq!(refused.mount, mount);
        let text = refused.to_string();
        assert!(text.contains("full tool output"), "{text}");
        assert!(text.contains(&mount.display().to_string()), "{text}");
        assert!(text.contains("0.5 GiB"), "{text}");
        assert!(no_room(&anyhow::Error::new(refused).context("saving")));
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(no_room(&anyhow::Error::new(full).context("writing")));
        assert!(!no_room(&anyhow::anyhow!("something else")));
    }

    #[test]
    fn a_real_filesystem_reports_its_space() {
        let dir = tempfile::tempdir().unwrap();
        let space = Space::of(&dir.path().join("not/made/yet")).unwrap();
        assert!(space.total > 0);
        assert!(space.free <= space.total);
    }
}
