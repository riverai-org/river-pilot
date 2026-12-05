//! The one place a deletion of local history, a full reset or a rollback
//! of either changes anything on disk (`local_history`, and the window's
//! `compose::clear_all`): every removal, rename, directory made and copy.
//! A reset or rollback only ever changes paths whose canonical form lies
//! under a River Pilot root, and never through a link. Every rule of that lives
//! here:
//!
//! - a directory a deletion clears is resolved once ([`Owned::resolve`]), and
//!   refused when it is `/`, or the home directory or an ancestor of it;
//! - an entry is removed by what it is itself (`symlink_metadata`): a link
//!   goes as a link and what it points at is never touched, and a directory
//!   goes with `std::fs::remove_dir_all`, which removes the links in it as
//!   links and follows none;
//! - an entry is removed, renamed, made or copied only once its canonical
//!   parent is found to lie in its resolved directory, and a directory is
//!   listed or written into only when it is a directory itself, not a link
//!   to one.
//!
//! One exception: [`make_root`] makes a full reset's settings directory, when
//! it is missing, as it is named (`create_dir_all`, links in its path
//! followed), before it is resolved and checked. It only ever adds empty
//! directories, and removes and replaces nothing.
//!
//! Clippy keeps every other removal, rename, directory made and copy out of
//! the modules a reset runs
//! (`clippy::disallowed_methods`, `crates/core/clippy.toml`): this module
//! alone may call them.
#![expect(
    clippy::disallowed_methods,
    reason = "the one place a reset changes the disk, under the rules above"
)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

/// A directory a deletion may clear, resolved once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Owned(PathBuf);

impl Owned {
    /// `path`, resolved once: refused when it is `/`, or the home directory
    /// `home` or an ancestor of it, or cannot be resolved.
    pub(crate) fn resolve(path: &Path, home: Option<&Path>) -> Result<Self> {
        let resolved = fs_err::canonicalize(path)?;
        let home = home.and_then(|home| fs_err::canonicalize(home).ok());
        ensure!(
            resolved.parent().is_some()
                && !home
                    .as_deref()
                    .is_some_and(|home| home.starts_with(&resolved)),
            "{} is not a directory River Pilot may clear (it resolves to {})",
            path.display(),
            resolved.display()
        );
        Ok(Self(resolved))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

/// The home directory, which no deletion clears.
pub(crate) fn home() -> Option<PathBuf> {
    crate::machine::home_dir().map(PathBuf::from)
}

/// Removes `path`, an entry under the resolved directory `root`, as what it
/// is itself, once its canonical parent is found to lie in `root`. An entry
/// that is not there is no error.
pub(crate) fn remove_owned(root: &Owned, path: &Path) -> Result<()> {
    let metadata = match fs_err::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    within(root, path)?;
    #[cfg(windows)]
    let removed = {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        let attrs = metadata.file_attributes();
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 && (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            // Directory symlink or NTFS junction: unlink only the reparse point itself.
            std::fs::remove_dir(path)
        } else if metadata.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    };
    #[cfg(not(windows))]
    let removed = if metadata.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {}", path.display())),
    }
}

/// Whether `path`'s canonical parent lies in `root`.
fn within(root: &Owned, path: &Path) -> Result<()> {
    // An entry by its own name, never `..` or the root's parent.
    ensure!(
        path.file_name().is_some(),
        "{} names no entry; not changing it",
        path.display()
    );
    let parent = path.parent().context("an entry with no parent")?;
    let parent = fs_err::canonicalize(parent)?;
    ensure!(
        parent.starts_with(root.path()),
        "{} is not in {}; not changing it",
        path.display(),
        root.path().display()
    );
    Ok(())
}

/// Whether `path` is a directory itself, not a link to one: `None` when
/// nothing is there.
fn real_dir(path: &Path) -> Result<Option<()>> {
    match fs_err::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(())),
        Ok(_) => anyhow::bail!("{} is not a directory of River Pilot's own", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The entries of `dir`, a directory under `root` that is a directory
/// itself, not a link to one: none when it is not there; refused when it is
/// a link or lies elsewhere.
pub(crate) fn read_dir_owned(root: &Owned, dir: &Path) -> Result<Vec<std::fs::DirEntry>> {
    if real_dir(dir)?.is_none() {
        return Ok(Vec::new());
    }
    let resolved = fs_err::canonicalize(dir)?;
    ensure!(
        resolved.starts_with(root.path()),
        "{} is not in {}; not reading it",
        dir.display(),
        root.path().display()
    );
    std::fs::read_dir(dir)
        .and_then(Iterator::collect)
        .with_context(|| format!("reading {}", dir.display()))
}

/// Makes `dir` under `root`, and the directories between: each one there
/// already must be a directory itself, not a link.
pub(crate) fn create_dir_owned(root: &Owned, dir: &Path) -> Result<()> {
    if real_dir(dir)?.is_some() {
        return within(root, dir);
    }
    let parent = dir.parent().context("a directory with no parent")?;
    if real_dir(parent)?.is_none() {
        create_dir_owned(root, parent)?;
    }
    within(root, dir)?;
    match std::fs::create_dir(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            real_dir(dir).map(|_| ())
        }
        Err(error) => Err(error).with_context(|| format!("making {}", dir.display())),
    }
}

/// Renames `from` to `to`, both under `root`: the entry itself moves, a link
/// as a link, never what it points at.
pub(crate) fn rename_owned(root: &Owned, from: &Path, to: &Path) -> Result<()> {
    within(root, from)?;
    within(root, to)?;
    std::fs::rename(from, to)
        .with_context(|| format!("moving {} to {}", from.display(), to.display()))
}

/// Copies the file `from` to `to`, both under `root`: `from` must be a file
/// itself, not a link, and `to` must not be there yet, so the copy never
/// writes through a link.
pub(crate) fn copy_owned(root: &Owned, from: &Path, to: &Path) -> Result<()> {
    within(root, from)?;
    within(root, to)?;
    ensure!(
        fs_err::symlink_metadata(from)?.is_file(),
        "{} is not a file of River Pilot's own",
        from.display()
    );
    let mut source = fs_err::File::open(from)?;
    let mut copy = fs_err::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    std::io::copy(&mut source, &mut copy)
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    copy.sync_all()?;
    Ok(())
}

/// Makes `dir`, a River Pilot root itself (its settings directory), when it is not
/// there: the one change here made before its directory is resolved and
/// checked, links in its path followed. It only ever adds empty
/// directories.
pub(crate) fn make_root(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))
}
