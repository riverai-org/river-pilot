//! The user's own context for every session: the global `AGENTS.md` and the
//! user skill roots. Both come from this build's config directory first, then
//! from the config directories registered modules share
//! ([`crate::modules::ExtensionModule::shared_config_folders`]).

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use parking_lot::Mutex;
use tracing::warn;

/// Config directories other than this build's whose `skills` and `AGENTS.md`
/// it also reads. Empty while an override points [`crate::config::directory`]
/// elsewhere, so tests and side-by-side instances never read the user's own.
pub fn shared_directories() -> Vec<PathBuf> {
    if crate::config::overridden_directory().is_some() {
        return Vec::new();
    }
    let own = crate::config::directory();
    let mut dirs = Vec::new();
    for folder in crate::modules::shared_config_folders() {
        let dir = crate::config::platform_directory(folder);
        if dir != own && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The user skill roots, an earlier one shadowing a later: `skills` in this
/// build's config directory, then in each [`shared_directories`], then
/// `~/.agents/skills` and `~/.claude/skills`.
pub fn skill_roots() -> Vec<PathBuf> {
    skill_roots_in(
        &crate::config::directory(),
        &shared_directories(),
        &crate::instance::home_dir(),
    )
}

pub(crate) fn skill_roots_in(own: &Path, shared: &[PathBuf], home: &Path) -> Vec<PathBuf> {
    std::iter::once(own)
        .chain(shared.iter().map(PathBuf::as_path))
        .map(|dir| dir.join("skills"))
        .chain([home.join(".agents/skills"), home.join(".claude/skills")])
        .collect()
}

/// The global `AGENTS.md`: this build's own when it exists, else the first
/// in [`shared_directories`] that does. A shadowed one that resolves to a
/// different file is logged once per process.
pub fn agents_md() -> PathBuf {
    agents_md_in(&crate::config::directory(), &shared_directories())
}

pub(crate) fn agents_md_in(own: &Path, shared: &[PathBuf]) -> PathBuf {
    let own = own.join("AGENTS.md");
    let mut present = std::iter::once(own.clone())
        .chain(shared.iter().map(|dir| dir.join("AGENTS.md")))
        .filter(|path| path.is_file());
    let Some(chosen) = present.next() else {
        return own;
    };
    let resolved = fs_err::canonicalize(&chosen).ok();
    for shadowed in present {
        if fs_err::canonicalize(&shadowed).ok() != resolved && first_shadowing(&chosen, &shadowed) {
            warn!(
                chosen = %chosen.display(),
                shadowed = %shadowed.display(),
                "global AGENTS.md shadows a different file; only the first is read"
            );
        }
    }
    chosen
}

/// Whether `chosen` shadowing `shadowed` is new to this process.
pub(crate) fn first_shadowing(chosen: &Path, shadowed: &Path) -> bool {
    static LOGGED: LazyLock<Mutex<HashSet<(PathBuf, PathBuf)>>> = LazyLock::new(Default::default);
    LOGGED
        .lock()
        .insert((chosen.to_path_buf(), shadowed.to_path_buf()))
}
