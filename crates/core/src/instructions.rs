use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use river_pilot_harness::policy::{ProtectedDirs, resolve_path};

use crate::model::Thread;

/// Reads an instructions file for `thread`, naming the path in every error.
/// Refuses files targeting River Pilot's own config/data/state directories or
/// sensitive credential directories (`~/.ssh`, `~/.aws`, `~/.gnupg`), including
/// through symlinks.
pub fn read(thread: &Thread, file: &str) -> Result<String> {
    let path = resolve(thread, file)?;
    ensure_allowed(&path, file)?;
    fs_err::read_to_string(&path).with_context(|| {
        format!(
            "Reading thread instructions file {file} ({}); fix the file, or clear it with set_thread_instructions file: \"\"",
            path.display()
        )
    })
}

/// Refuses `path` if its canonical target lies inside River Pilot's config/data/state
/// directories or sensitive credential directories.
pub fn ensure_allowed(path: &Path, file: &str) -> Result<()> {
    ensure_allowed_with(path, file, &ProtectedDirs::from_env())
}

pub(crate) fn ensure_allowed_with(
    path: &Path,
    file: &str,
    protected: &ProtectedDirs,
) -> Result<()> {
    let resolved = resolve_path(path).with_context(|| {
        format!(
            "Resolving thread instructions file {file} ({}); fix the path, or clear it with set_thread_instructions file: \"\"",
            path.display()
        )
    })?;
    if protected.is_sensitive_path(&resolved) {
        bail!(
            "Thread instructions file {file} ({}) cannot read from River Pilot's config/data/state or credential directories",
            resolved.display()
        );
    }
    Ok(())
}

/// An absolute path as given; a relative one from the repository root that
/// contains the thread's workspace.
pub fn resolve(thread: &Thread, file: &str) -> Result<PathBuf> {
    let file = file.trim();
    let path = Path::new(file);
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    let cwd = Path::new(&thread.cwd);
    let Some(root) = cwd.ancestors().find(|dir| dir.join(".git").exists()) else {
        bail!(
            "Thread instructions file {file} is relative, but the thread's workspace {} is not in a Git repository; use an absolute path",
            cwd.display()
        );
    };
    Ok(root.join(path))
}
