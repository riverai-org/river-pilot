use std::{
    borrow::Cow,
    collections::{HashSet, VecDeque},
    ffi::OsString,
    io::{BufRead as _, ErrorKind, Read as _},
    path::{Component, Path, PathBuf},
    sync::{OnceLock, RwLock},
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::tools::Operation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProtectedFlavor {
    slug: &'static str,
    dev_slug: &'static str,
    bundle_id: &'static str,
    dev_bundle_id: &'static str,
}

const DEFAULT_PROTECTED_FLAVOR: ProtectedFlavor = ProtectedFlavor {
    slug: "river-pilot",
    dev_slug: "river-pilot-dev",
    bundle_id: "ai.river.pilot",
    dev_bundle_id: "ai.river.pilot.dev",
};

fn protected_flavors() -> &'static RwLock<Vec<ProtectedFlavor>> {
    static FLAVORS: OnceLock<RwLock<Vec<ProtectedFlavor>>> = OnceLock::new();
    FLAVORS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Registers an additional distribution flavor's XDG slugs and macOS bundle
/// identifiers so agent edit/read policies protect its config, data, state,
/// and side-by-side instance roots.
pub fn register_protected_flavor(
    slug: &'static str,
    dev_slug: &'static str,
    bundle_id: &'static str,
    dev_bundle_id: &'static str,
) {
    let entry = ProtectedFlavor {
        slug,
        dev_slug,
        bundle_id,
        dev_bundle_id,
    };
    if entry == DEFAULT_PROTECTED_FLAVOR {
        return;
    }
    let mut guard = protected_flavors()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if !guard.contains(&entry) {
        guard.push(entry);
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Auto {
    #[default]
    Auto,
    Ask,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Policy {
    pub edits: Auto,
    pub shell: Auto,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            edits: Auto::Auto,
            shell: Auto::Auto,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Read,
    /// A read outside the workspace or targeting sensitive credential or River Pilot paths.
    SensitiveRead,
    Edit,
    /// An edit or write inside the thread's own private `TMPDIR` (and not inside the
    /// workspace): scratch files never wait for approval.
    Scratch,
    /// An edit or write inside `.git/` (or worktree git metadata), inside River Pilot
    /// config/data/state or credential directories (`~/.ssh`, `~/.aws`, `~/.gnupg`), or
    /// targeting a path that cannot be resolved or checked safely.
    /// Always requires explicit one-time user approval, regardless of `policy.edits`,
    /// `policy.shell`, or thread grants.
    RestrictedEdit,
    /// Publishing or sharing an artifact externally (`share_artifact(op="publish")`).
    /// Always requires explicit one-time user approval, regardless of `policy.edits`,
    /// `policy.shell`, or thread grants.
    Share,
    Shell,
    /// Spawning a thread on another host via `warp(op="spawn", host=...)`.
    RemoteSpawn,
    /// Side-effecting git or forge operations (`commit`, `create_worktree`, `merge_pr`),
    /// opening or spawning workspaces outside this repository, or editing/writing ordinary
    /// paths outside the workspace (gated while `edits == Ask || shell == Ask`, never
    /// bypassed by thread-level grants).
    External,
    Record,
    Result,
    Ui,
}

impl Policy {
    /// Whether a call of this class waits for the user's approval.
    pub fn needs_approval(self, class: Class) -> bool {
        match class {
            Class::Read | Class::Scratch | Class::Record | Class::Result | Class::Ui => false,
            Class::Edit => self.edits == Auto::Ask,
            Class::RestrictedEdit | Class::Share => true,
            Class::Shell | Class::RemoteSpawn => self.shell == Auto::Ask,
            Class::External | Class::SensitiveRead => {
                self.edits == Auto::Ask || self.shell == Auto::Ask
            }
        }
    }
}

/// Canonicalized protected directories derived from the environment.
#[derive(Clone, Debug, Default)]
pub struct ProtectedDirs {
    /// River Pilot's own config, data, and state directories.
    pub river_pilot: Vec<PathBuf>,
    /// Explicit River Pilot paths that take precedence over `managed_worktrees` exclusion:
    /// resolved destinations of symlinks inside River Pilot config/data/state directories,
    /// and any protected config/data/state root that itself lives inside a managed worktree
    /// (e.g. `~/.config/river-pilot -> .../worktrees/dotfiles/pilot`).
    river_pilot_explicit_targets: Vec<PathBuf>,
    /// Sensitive credential directories (`~/.ssh`, `~/.aws`, `~/.gnupg`, `GNUPGHOME`) and
    /// resolved destinations of symlinks discovered beneath them.
    pub credentials: Vec<PathBuf>,
    /// Combined sensitive directories (`river-pilot` + `credentials`).
    pub sensitive: Vec<PathBuf>,
    /// worktree roots managed by River Pilot (`.../worktrees`). Paths strictly inside one of
    /// these directories are workspace checkouts, not River Pilot internal state, so they are
    /// excluded from `river-pilot` protection (while still subject to workspace-root and `.git`
    /// confinement).
    pub managed_worktrees: Vec<PathBuf>,
    /// True if recursive symlink discovery under an existing protected directory was truncated
    /// (depth/directory/entry limit or non-`NotFound` read error); fails closed for
    /// out-of-workspace writes while keeping in-workspace writes unaffected.
    scan_incomplete: bool,
}

/// Platform default for case-insensitive deny matching (macOS APFS/HFS+ and Windows).
pub(crate) const CASE_INSENSITIVE_FS: bool = cfg!(any(target_os = "macos", windows));

/// Matches POSIX `SYMLOOP_MAX` / Linux `MAXSYMLINKS` (`ELOOP` after 40 symlink
/// traversals in one path lookup), preventing exponential dangling-symlink DAGs.
const MAX_SYMLINK_EXPANSIONS: usize = 40;

/// Bounds recursive symlink discovery beneath protected directories (River Pilot
/// config/data/state, credentials, and Git metadata) so pathological directory trees
/// never stall classification; hitting any bound marks the scan incomplete and fails
/// closed for out-of-workspace writes.
const MAX_SENSITIVE_SCAN_DEPTH: usize = 16;
const MAX_SENSITIVE_SCAN_DIRS: usize = 16_384;
const MAX_SENSITIVE_SCAN_ENTRIES: usize = 262_144;

/// Bulk ephemeral, archive, or WebView-cache subdirectories beneath a River Pilot data,
/// state, or desktop `app_data_dir()` root whose interior files are not descended during
/// recursive symlink discovery (if one of these entries is itself a symlink, its
/// destination is still collected first).
const SKIP_RIVER_PILOT_RECURSION_DIRS: &[&str] = &[
    "captures",
    "attachments",
    "archive",
    "exports",
    "daily",
    "memory",
    "daemon",
    "downloads",
    "logs",
    "webview",
    "browser-webview",
    "EBWebView",
    "WebKit",
    "WebsiteData",
    "databases",
    "localstorage",
    "IndexedDB",
    "mediakeys",
    "Cache",
    "Caches",
    "GPUCache",
    "Code Cache",
    "Service Worker",
    "blob_storage",
];

/// Bulk subdirectories beneath a Git metadata directory whose interior files are not
/// descended during recursive symlink discovery (`objects`, `logs`, `lfs`, `rr-cache`).
/// Sibling `worktrees/` metadata (e.g. `.git/worktrees/other/config.worktree`) and
/// `modules/` metadata remain scanned. If any skipped entry is itself a symlink, its
/// destination is still collected first.
const SKIP_GIT_RECURSION_DIRS: &[&str] = &["objects", "logs", "lfs", "rr-cache"];

/// Strips a Windows verbatim prefix (`\\?\UNC\` -> `\\`, `\\?\` -> ``) for
/// logical path identity comparison, regardless of path length, so a short
/// root (`C:\Users\ada\.ssh`) and an existing >248-unit verbatim descendant
/// (`\\?\C:\Users\ada\.ssh\...`) share the exact same comparison prefix.
fn normalized_comparison_path(path: &Path) -> Cow<'_, Path> {
    if let Some(raw) = path.to_str() {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return Cow::Owned(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return Cow::Owned(PathBuf::from(rest));
        }
    }
    Cow::Borrowed(path)
}

fn component_eq(a: Component<'_>, b: Component<'_>, case_insensitive: bool) -> bool {
    if !case_insensitive {
        return a == b;
    }
    match (a, b) {
        (Component::Normal(x), Component::Normal(y)) => match (x.to_str(), y.to_str()) {
            (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
            _ => x == y,
        },
        (Component::Prefix(x), Component::Prefix(y)) => {
            match (x.as_os_str().to_str(), y.as_os_str().to_str()) {
                (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
                _ => x == y,
            }
        }
        _ => a == b,
    }
}

pub(crate) fn path_starts_with_mode(path: &Path, base: &Path, case_insensitive: bool) -> bool {
    let path = normalized_comparison_path(path);
    let base = normalized_comparison_path(base);
    let mut path_it = path.components();
    for base_comp in base.components() {
        match path_it.next() {
            Some(path_comp) if component_eq(path_comp, base_comp, case_insensitive) => {}
            _ => return false,
        }
    }
    true
}

pub(crate) fn paths_equal_mode(a: &Path, b: &Path, case_insensitive: bool) -> bool {
    let a = normalized_comparison_path(a);
    let b = normalized_comparison_path(b);
    let mut a_it = a.components();
    let mut b_it = b.components();
    loop {
        match (a_it.next(), b_it.next()) {
            (Some(ac), Some(bc)) if component_eq(ac, bc, case_insensitive) => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

impl ProtectedDirs {
    /// Collects River Pilot and credential root directories from the process environment
    /// without recursively scanning subdirectories for outgoing symlinks (fast path for
    /// read/discovery checks).
    pub fn from_env() -> Self {
        Self::from_lookup_mode(|name| std::env::var_os(name), false)
    }

    /// Collects River Pilot and credential directories from the process environment,
    /// including bounded recursive discovery of outgoing symlink targets beneath those
    /// directories (used for write/edit and workspace-switch confinement off the async
    /// coordinator thread).
    pub fn from_env_for_write() -> Self {
        Self::from_lookup_mode(|name| std::env::var_os(name), true)
    }

    /// Collects River Pilot and credential directories from a custom environment lookup
    /// with full recursive symlink discovery (used in tests to avoid mutating process-global
    /// environment variables).
    pub fn from_lookup(env: impl FnMut(&str) -> Option<OsString>) -> Self {
        Self::from_lookup_mode(env, true)
    }

    fn from_lookup_mode(
        env: impl FnMut(&str) -> Option<OsString>,
        discover_symlinks: bool,
    ) -> Self {
        let mut flavors = vec![DEFAULT_PROTECTED_FLAVOR];
        flavors.extend(
            protected_flavors()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .copied(),
        );
        Self::from_lookup_with_flavors(env, &flavors, discover_symlinks)
    }

    fn from_lookup_with_flavors(
        mut env: impl FnMut(&str) -> Option<OsString>,
        flavors: &[ProtectedFlavor],
        discover_symlinks: bool,
    ) -> Self {
        let var = |env: &mut dyn FnMut(&str) -> Option<OsString>, name: &str| {
            env(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let mut raw_river_pilot = Vec::new();
        let mut raw_worktrees = Vec::new();
        let push_profile_root =
            |raw_river_pilot: &mut Vec<PathBuf>, raw_worktrees: &mut Vec<PathBuf>, dir: PathBuf| {
                // Register effective `config`, `data`, and `state` subdirs alongside the
                // profile root so symlinked subdirs (e.g. `<profile>/data -> /mnt/pilot-data`)
                // resolve into `river_pilot` while `data/worktrees` stays excluded as managed
                // worktree checkouts.
                raw_worktrees.push(dir.join("data/worktrees"));
                raw_river_pilot.push(dir.join("config"));
                raw_river_pilot.push(dir.join("data"));
                raw_river_pilot.push(dir.join("state"));
                raw_river_pilot.push(dir);
            };
        let push_instances_root =
            |raw_river_pilot: &mut Vec<PathBuf>, raw_worktrees: &mut Vec<PathBuf>, dir: PathBuf| {
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let child = entry.path();
                        if std::fs::metadata(&child).is_ok_and(|meta| meta.is_dir()) {
                            push_profile_root(raw_river_pilot, raw_worktrees, child);
                        }
                    }
                }
                raw_river_pilot.push(dir);
            };
        if let Some(dir) = var(&mut env, "RIVER_PILOT_CONFIG_DIR") {
            raw_river_pilot.push(dir);
        }
        if let Some(dir) = var(&mut env, "RIVER_PILOT_DATA_DIR") {
            raw_worktrees.push(dir.join("worktrees"));
            raw_river_pilot.push(dir.join("config"));
            raw_river_pilot.push(dir);
        }
        if let Some(dir) = var(&mut env, "RIVER_PILOT_HOME") {
            push_profile_root(&mut raw_river_pilot, &mut raw_worktrees, dir);
        }
        if let Some(dir) = var(&mut env, "RIVER_PILOT_INSTANCE_HOME") {
            push_profile_root(&mut raw_river_pilot, &mut raw_worktrees, dir);
        }
        if let Some(base) = var(&mut env, "XDG_CONFIG_HOME") {
            for f in flavors {
                raw_river_pilot.push(base.join(f.slug));
                raw_river_pilot.push(base.join(f.dev_slug));
            }
        }
        if let Some(base) = var(&mut env, "XDG_DATA_HOME") {
            for f in flavors {
                raw_worktrees.push(base.join(f.slug).join("worktrees"));
                raw_worktrees.push(base.join(f.dev_slug).join("worktrees"));
                raw_river_pilot.push(base.join(f.slug));
                raw_river_pilot.push(base.join(f.dev_slug));
                raw_river_pilot.push(base.join(f.bundle_id));
                raw_river_pilot.push(base.join(f.dev_bundle_id));
                push_instances_root(
                    &mut raw_river_pilot,
                    &mut raw_worktrees,
                    base.join(format!("{}-instances", f.slug)),
                );
            }
        }
        if let Some(base) = var(&mut env, "XDG_STATE_HOME") {
            for f in flavors {
                raw_river_pilot.push(base.join(f.slug));
                raw_river_pilot.push(base.join(f.dev_slug));
            }
        }
        for win_var in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(base) = var(&mut env, win_var) {
                for f in flavors {
                    raw_river_pilot.push(base.join(f.bundle_id));
                    raw_river_pilot.push(base.join(f.dev_bundle_id));
                    raw_river_pilot.push(base.join(f.slug));
                    raw_river_pilot.push(base.join(f.dev_slug));
                    if win_var == "LOCALAPPDATA" {
                        raw_worktrees.push(base.join(f.slug).join("worktrees"));
                        raw_worktrees.push(base.join(f.dev_slug).join("worktrees"));
                        push_instances_root(
                            &mut raw_river_pilot,
                            &mut raw_worktrees,
                            base.join(format!("{}-instances", f.slug)),
                        );
                    }
                }
            }
        }
        // Protect BOTH `HOME` and `USERPROFILE` / `HOMEDRIVE`+`HOMEPATH`
        // independently so environments where `HOME` differs from `USERPROFILE`
        // (e.g. Git Bash on Windows) protect both profile trees.
        let mut homes: Vec<PathBuf> = Vec::new();
        let mut push_home = |candidate: PathBuf| {
            if !candidate.as_os_str().is_empty() && !homes.iter().any(|h| h == &candidate) {
                homes.push(candidate);
            }
        };
        if let Some(h) = var(&mut env, "HOME") {
            push_home(h);
        }
        if let Some(h) = var(&mut env, "USERPROFILE") {
            push_home(h);
        }
        if let (Some(drive), Some(path)) = (var(&mut env, "HOMEDRIVE"), var(&mut env, "HOMEPATH")) {
            let mut combined = drive.into_os_string();
            combined.push(path);
            push_home(PathBuf::from(combined));
        }
        for home in &homes {
            for f in flavors {
                raw_worktrees.push(home.join(".local/share").join(f.slug).join("worktrees"));
                raw_worktrees.push(home.join(".local/share").join(f.dev_slug).join("worktrees"));
                raw_river_pilot.push(home.join(".config").join(f.slug));
                raw_river_pilot.push(home.join(".config").join(f.dev_slug));
                raw_river_pilot.push(home.join(".local/share").join(f.slug));
                raw_river_pilot.push(home.join(".local/share").join(f.dev_slug));
                // Linux Tauri `app_data_dir()` resolves to `~/.local/share/<bundle_id>`.
                raw_river_pilot.push(home.join(".local/share").join(f.bundle_id));
                raw_river_pilot.push(home.join(".local/share").join(f.dev_bundle_id));
                push_instances_root(
                    &mut raw_river_pilot,
                    &mut raw_worktrees,
                    home.join(".local/share")
                        .join(format!("{}-instances", f.slug)),
                );
                raw_river_pilot.push(home.join(".local/state").join(f.slug));
                raw_river_pilot.push(home.join(".local/state").join(f.dev_slug));
                raw_river_pilot.push(home.join("Library/Application Support").join(f.bundle_id));
                raw_river_pilot.push(
                    home.join("Library/Application Support")
                        .join(f.dev_bundle_id),
                );
                for app_data in ["AppData/Roaming", "AppData/Local"] {
                    let win_base = home.join(app_data);
                    raw_river_pilot.push(win_base.join(f.bundle_id));
                    raw_river_pilot.push(win_base.join(f.dev_bundle_id));
                    raw_river_pilot.push(win_base.join(f.slug));
                    raw_river_pilot.push(win_base.join(f.dev_slug));
                }
                let win_local = home.join("AppData/Local");
                raw_worktrees.push(win_local.join(f.slug).join("worktrees"));
                raw_worktrees.push(win_local.join(f.dev_slug).join("worktrees"));
                push_instances_root(
                    &mut raw_river_pilot,
                    &mut raw_worktrees,
                    win_local.join(format!("{}-instances", f.slug)),
                );
            }
        }
        let river_pilot = dedup_resolved(raw_river_pilot);
        let managed_worktrees = dedup_resolved(raw_worktrees);
        let (mut river_pilot_explicit_targets, river_pilot_scan_incomplete) = if discover_symlinks {
            collect_symlink_targets_bounded(
                &river_pilot,
                &managed_worktrees,
                |parent, entry| {
                    river_pilot
                        .iter()
                        .any(|root| paths_equal_mode(parent, root, CASE_INSENSITIVE_FS))
                        && entry
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                SKIP_RIVER_PILOT_RECURSION_DIRS
                                    .iter()
                                    .any(|skip| name.eq_ignore_ascii_case(skip))
                            })
                },
                MAX_SENSITIVE_SCAN_DEPTH,
                MAX_SENSITIVE_SCAN_DIRS,
                MAX_SENSITIVE_SCAN_ENTRIES,
            )
        } else {
            (Vec::new(), false)
        };
        // If a River Pilot config/data/state root itself resolves strictly inside a managed
        // worktree (e.g. `~/.config/river-pilot -> .../worktrees/dotfiles/pilot`), preserve its
        // protection ahead of the `managed_worktrees` exclusion.
        for dir in &river_pilot {
            if managed_worktrees.iter().any(|wt| {
                path_starts_with_mode(dir, wt, CASE_INSENSITIVE_FS)
                    && !paths_equal_mode(dir, wt, CASE_INSENSITIVE_FS)
            }) {
                push_unique(&mut river_pilot_explicit_targets, dir.clone());
            }
        }

        let mut raw_credentials = Vec::new();
        for home in &homes {
            for rel in [".ssh", ".aws", ".gnupg"] {
                raw_credentials.push(home.join(rel));
            }
        }
        if let Some(gnupg) = var(&mut env, "GNUPGHOME") {
            raw_credentials.push(gnupg);
        }
        let mut credentials = dedup_resolved(raw_credentials);
        // Recursively discover symlinks inside credential directories (e.g. `~/.ssh/conf.d/*`
        // or `~/.ssh/config -> .../worktrees/dotfiles/ssh_config`). Passing `managed_worktrees`
        // guards against a symlink targeting a `managed_worktrees` root itself while still
        // protecting specific targets inside a managed worktree.
        let (credential_symlink_targets, credential_scan_incomplete) = if discover_symlinks {
            collect_symlink_targets_bounded(
                &credentials,
                &managed_worktrees,
                |_, _| false,
                MAX_SENSITIVE_SCAN_DEPTH,
                MAX_SENSITIVE_SCAN_DIRS,
                MAX_SENSITIVE_SCAN_ENTRIES,
            )
        } else {
            (Vec::new(), false)
        };
        for target in credential_symlink_targets {
            push_unique(&mut credentials, target);
        }
        let mut sensitive = river_pilot.clone();
        for target in &river_pilot_explicit_targets {
            push_unique(&mut sensitive, target.clone());
        }
        for dir in &credentials {
            push_unique(&mut sensitive, dir.clone());
        }
        Self {
            river_pilot,
            river_pilot_explicit_targets,
            credentials,
            sensitive,
            managed_worktrees,
            scan_incomplete: river_pilot_scan_incomplete || credential_scan_incomplete,
        }
    }

    fn in_managed_worktree_mode(&self, resolved: &Path, case_insensitive: bool) -> bool {
        self.managed_worktrees.iter().any(|dir| {
            path_starts_with_mode(resolved, dir, case_insensitive)
                && !paths_equal_mode(resolved, dir, case_insensitive)
        })
    }

    fn is_managed_worktree_root_mode(&self, resolved: &Path, case_insensitive: bool) -> bool {
        self.managed_worktrees
            .iter()
            .any(|dir| paths_equal_mode(resolved, dir, case_insensitive))
    }

    fn is_managed_worktree_root(&self, resolved: &Path) -> bool {
        self.is_managed_worktree_root_mode(resolved, CASE_INSENSITIVE_FS)
    }

    fn is_ancestor_of_managed_worktree_mode(&self, path: &Path, case_insensitive: bool) -> bool {
        self.managed_worktrees
            .iter()
            .any(|dir| path_starts_with_mode(dir, path, case_insensitive))
    }

    fn is_ancestor_of_managed_worktree(&self, path: &Path) -> bool {
        self.is_ancestor_of_managed_worktree_mode(path, CASE_INSENSITIVE_FS)
    }

    fn is_credential_path_mode(&self, resolved: &Path, case_insensitive: bool) -> bool {
        self.credentials
            .iter()
            .any(|dir| path_starts_with_mode(resolved, dir, case_insensitive))
    }

    pub(crate) fn is_credential_path(&self, resolved: &Path) -> bool {
        self.is_credential_path_mode(resolved, CASE_INSENSITIVE_FS)
    }

    /// Whether `resolved` (already canonicalized via [`resolve_path`]) lies inside
    /// any of River Pilot's config, data, or state directories (excluding paths strictly
    /// inside a worktree checkout managed by River Pilot).
    pub fn is_river_pilot_path(&self, resolved: &Path) -> bool {
        self.is_river_pilot_path_mode(resolved, CASE_INSENSITIVE_FS)
    }

    pub(crate) fn is_river_pilot_path_mode(&self, resolved: &Path, case_insensitive: bool) -> bool {
        if self
            .river_pilot_explicit_targets
            .iter()
            .any(|target| path_starts_with_mode(resolved, target, case_insensitive))
        {
            return true;
        }
        if self.in_managed_worktree_mode(resolved, case_insensitive) {
            return false;
        }
        self.river_pilot
            .iter()
            .any(|dir| path_starts_with_mode(resolved, dir, case_insensitive))
    }

    /// Whether `resolved` (already canonicalized via [`resolve_path`]) lies inside
    /// a River Pilot directory or sensitive credential directory (`~/.ssh`, `~/.aws`, `~/.gnupg`),
    /// excluding paths strictly inside a worktree checkout managed by River Pilot.
    pub fn is_sensitive_path(&self, resolved: &Path) -> bool {
        self.is_sensitive_path_mode(resolved, CASE_INSENSITIVE_FS)
    }

    pub(crate) fn is_sensitive_path_mode(&self, resolved: &Path, case_insensitive: bool) -> bool {
        if self.is_credential_path_mode(resolved, case_insensitive) {
            return true;
        }
        self.is_river_pilot_path_mode(resolved, case_insensitive)
    }

    /// Whether a recursive traversal rooted at `resolved` (such as `search`) would
    /// read inside or descend into any River Pilot or credential directory.
    pub fn overlaps_sensitive_path(&self, resolved: &Path) -> bool {
        self.overlaps_sensitive_path_mode(resolved, CASE_INSENSITIVE_FS)
    }

    pub(crate) fn overlaps_sensitive_path_mode(
        &self,
        resolved: &Path,
        case_insensitive: bool,
    ) -> bool {
        if self.is_sensitive_path_mode(resolved, case_insensitive) {
            return true;
        }
        self.sensitive
            .iter()
            .any(|dir| path_starts_with_mode(dir, resolved, case_insensitive))
    }
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}

fn to_absolute(path: PathBuf) -> Option<PathBuf> {
    if path.is_absolute() {
        Some(path)
    } else {
        std::env::current_dir()
            .ok()
            .map(|current| current.join(path))
    }
}

fn unexpanded_ancestor_variants(abs: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur = abs;
    while let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) {
        let resolved_parent = resolve_path(parent).unwrap_or_else(|_| normalize_lexical(parent));
        let mut candidate = resolved_parent.join(name);
        for part in tail.iter().rev() {
            candidate.push(part);
        }
        push_unique(&mut out, candidate);
        tail.push(name.to_os_string());
        cur = parent;
    }
    out
}

fn dedup_resolved(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        let Some(abs) = to_absolute(path) else {
            continue;
        };
        let resolved = resolve_path(&abs).unwrap_or_else(|_| normalize_lexical(&abs));
        push_unique(&mut out, resolved);
        // Preserve unexpanded symlink ancestor variants (e.g. `~/.config/river-pilot -> ~/dotfiles/rp`
        // or `<symlink>/data/worktrees`), so paths traversing the symlink name before expansion match.
        for variant in unexpanded_ancestor_variants(&abs) {
            push_unique(&mut out, variant);
        }
    }
    out
}

/// Recursively discovers symlink destinations beneath protected directories (River Pilot
/// config/data/state or credential roots such as `~/.ssh`, `~/.aws`, `~/.gnupg`, `GNUPGHOME`)
/// — covering regular files, subdirectories (e.g. `$RIVER_PILOT_HOME/data/compose/answers ->
/// /outside/pilot-answers` or `~/.ssh/conf.d/production -> ~/dotfiles/ssh-production`),
/// dangling targets, and chained symlinked subdirectories — with visited-directory cycle
/// tracking and depth/dir/entry bounds.
///
/// Directories matching `managed_worktrees` or `skip_recursion(parent_dir, entry_path)`
/// (bulk ephemeral, archive, WebView-cache, or Git bulk metadata folders) are not
/// descended into, though if a skipped entry is itself a symlink its destination is
/// still collected.
///
/// Returns `(targets, incomplete)` where `incomplete` is true if any existing directory
/// failed to read or the traversal hit depth, directory, or entry bounds.
fn collect_symlink_targets_bounded(
    roots: &[PathBuf],
    managed_worktrees: &[PathBuf],
    mut skip_recursion: impl FnMut(&Path, &Path) -> bool,
    max_depth: usize,
    max_dirs: usize,
    max_entries: usize,
) -> (Vec<PathBuf>, bool) {
    let mut targets = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    let mut incomplete = false;
    let mut entries_scanned: usize = 0;

    for root in roots {
        match std::fs::metadata(root) {
            Ok(meta) if meta.is_dir() => {
                let canonical = resolve_path(root).unwrap_or_else(|_| root.clone());
                if visited_dirs.insert(canonical.clone()) {
                    queue.push_back((canonical, 0));
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => {
                incomplete = true;
            }
        }
    }

    let mut should_skip_recursion = |parent: &Path, path: &Path| -> bool {
        if managed_worktrees
            .iter()
            .any(|wt| paths_equal_mode(path, wt, CASE_INSENSITIVE_FS))
        {
            return true;
        }
        skip_recursion(parent, path)
    };

    'scan: while let Some((dir, depth)) = queue.pop_front() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                continue;
            }
            Err(_) => {
                incomplete = true;
                continue;
            }
        };
        for entry in entries {
            if entries_scanned >= max_entries {
                incomplete = true;
                break 'scan;
            }
            entries_scanned += 1;
            let Ok(entry) = entry else {
                incomplete = true;
                continue;
            };
            let entry_path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                incomplete = true;
                continue;
            };
            if file_type.is_symlink() {
                if managed_worktrees
                    .iter()
                    .any(|wt| paths_equal_mode(&entry_path, wt, CASE_INSENSITIVE_FS))
                {
                    continue;
                }
                let Ok(resolved) = resolve_path(&entry_path) else {
                    continue;
                };
                // Never let a symlink pointing to `/`, an ancestor of any protected root (such as
                // `$HOME` or a dotfiles parent across root aliases), or a managed worktree root /
                // its ancestor over-broaden protection to ordinary user folders. Specific targets
                // strictly inside a managed worktree (e.g. a symlinked config/SSH file in a dotfiles
                // checkout) remain protected.
                if resolved.parent().is_none()
                    || path_starts_with_mode(&dir, &resolved, CASE_INSENSITIVE_FS)
                    || roots
                        .iter()
                        .any(|root| path_starts_with_mode(root, &resolved, CASE_INSENSITIVE_FS))
                    || managed_worktrees
                        .iter()
                        .any(|wt| path_starts_with_mode(wt, &resolved, CASE_INSENSITIVE_FS))
                {
                    continue;
                }
                push_unique(&mut targets, resolved.clone());
                // Also descend into symlinked subdirectories (e.g.
                // `~/.ssh/conf.d -> /outside/conf.d` or `data/compose -> /outside/compose`)
                // unless this entry is a bulk ephemeral/WebView-cache folder.
                if !should_skip_recursion(&dir, &entry_path)
                    && std::fs::metadata(&resolved).is_ok_and(|meta| meta.is_dir())
                    && !visited_dirs.contains(&resolved)
                {
                    if depth >= max_depth || visited_dirs.len() >= max_dirs {
                        incomplete = true;
                    } else {
                        visited_dirs.insert(resolved.clone());
                        queue.push_back((resolved, depth + 1));
                    }
                }
            } else if file_type.is_dir() {
                if should_skip_recursion(&dir, &entry_path) {
                    continue;
                }
                let canonical = resolve_path(&entry_path).unwrap_or(entry_path);
                if visited_dirs.contains(&canonical) {
                    continue;
                }
                if depth >= max_depth || visited_dirs.len() >= max_dirs {
                    incomplete = true;
                } else {
                    visited_dirs.insert(canonical.clone());
                    queue.push_back((canonical, depth + 1));
                }
            }
        }
    }

    (targets, incomplete)
}

#[derive(Clone, Debug)]
enum OwnedComponent {
    Prefix(OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(OsString),
}

impl From<Component<'_>> for OwnedComponent {
    fn from(component: Component<'_>) -> Self {
        match component {
            Component::Prefix(prefix) => Self::Prefix(prefix.as_os_str().to_os_string()),
            Component::RootDir => Self::RootDir,
            Component::CurDir => Self::CurDir,
            Component::ParentDir => Self::ParentDir,
            Component::Normal(name) => Self::Normal(name.to_os_string()),
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
        }
    }
    out
}

/// Resolves `path` to its canonical target, expanding all symlinks (including
/// macOS `/var` -> `/private/var` and dangling symlinks whose final target does
/// not yet exist) and normalizing `.` / `..`.
///
/// Fails closed (returns `Err`) on symlink loops, permission errors on existing
/// components, or other filesystem errors besides `NotFound`.
/// Strips a Windows verbatim prefix (`\\?\UNC\` -> `\\`, `\\?\` -> ``) for
/// filesystem spelling when the resulting path stays under the Win32 `MAX_PATH`
/// limit in UTF-16 code units (< 248 units); longer paths retain `\\?\` so
/// Win32 APIs continue to accept them. Logical comparison (`path_starts_with_mode`
/// / `paths_equal_mode`) always normalizes verbatim prefixes unconditionally.
#[cfg(any(windows, test))]
fn strip_windows_verbatim_str(raw: &str) -> Option<String> {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        let stripped = format!(r"\\{rest}");
        if stripped.encode_utf16().count() < 248 {
            return Some(stripped);
        }
    } else if let Some(rest) = raw.strip_prefix(r"\\?\")
        && rest.encode_utf16().count() < 248
    {
        return Some(rest.to_owned());
    }
    None
}

pub(crate) fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(raw) = path.to_str()
            && let Some(stripped) = strip_windows_verbatim_str(raw)
        {
            return PathBuf::from(stripped);
        }
        path
    }
    #[cfg(not(windows))]
    {
        path
    }
}

pub fn resolve_path(path: &Path) -> std::io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    match std::fs::canonicalize(&absolute) {
        Ok(real) => return Ok(strip_windows_verbatim(real)),
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let mut pending: VecDeque<OwnedComponent> =
        absolute.components().map(OwnedComponent::from).collect();
    let mut resolved = PathBuf::new();
    // Tracks active symlink expansions (`(link_path, remaining_after_link)`) for
    // exact cycle detection, plus total symlink hops matching POSIX `ELOOP`
    // (`MAX_SYMLINK_EXPANSIONS`) to prevent exponential dangling-symlink DAGs.
    let mut active: Vec<(PathBuf, usize)> = Vec::new();
    let mut symlink_expansions: usize = 0;

    while let Some(component) = pending.pop_front() {
        while active.last().is_some_and(|(_, tail)| pending.len() < *tail) {
            active.pop();
        }
        match component {
            OwnedComponent::Prefix(prefix) => {
                resolved = PathBuf::from(prefix);
            }
            OwnedComponent::RootDir => {
                if resolved.as_os_str().is_empty() {
                    resolved = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
                } else {
                    resolved.push(std::path::MAIN_SEPARATOR_STR);
                }
            }
            OwnedComponent::CurDir => {}
            OwnedComponent::ParentDir => {
                resolved.pop();
            }
            OwnedComponent::Normal(name) => {
                let next = resolved.join(&name);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        if active.iter().any(|(seen, _)| seen == &next) {
                            return Err(std::io::Error::new(
                                ErrorKind::InvalidInput,
                                format!("symlink loop while resolving {}", next.display()),
                            ));
                        }
                        symlink_expansions += 1;
                        if symlink_expansions > MAX_SYMLINK_EXPANSIONS {
                            return Err(std::io::Error::new(
                                ErrorKind::InvalidInput,
                                format!(
                                    "too many levels of symbolic links while resolving {}",
                                    next.display()
                                ),
                            ));
                        }
                        let target = std::fs::read_link(&next)?;
                        active.push((next, pending.len()));
                        let expanded: Vec<OwnedComponent> =
                            target.components().map(OwnedComponent::from).collect();
                        for part in expanded.into_iter().rev() {
                            pending.push_front(part);
                        }
                    }
                    Ok(_) => {
                        // Canonicalize existing non-symlink components so on-disk casing
                        // (e.g. macOS APFS `.GIT` -> `.git`) is normalized even when a
                        // deeper descendant does not exist yet.
                        resolved = strip_windows_verbatim(std::fs::canonicalize(&next)?);
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        resolved = next;
                    }
                    Err(err) => return Err(err),
                }
            }
        }
    }
    Ok(resolved)
}

struct ResolvedWrite {
    resolved: PathBuf,
    crossed_sensitive: bool,
    crossed_outside: bool,
}

struct WalkStep {
    component: OwnedComponent,
    /// True for components from the caller's `raw_path`, false for components
    /// introduced by expanding a symlink target (so relative `..` symlinks such as
    /// `links/repo -> ../actual/repo` or `worktrees -> ../my-worktrees` do not
    /// falsely count as caller-supplied parent traversals).
    from_caller: bool,
}

/// Resolves `raw_path` relative to `base` component-by-component without skipping
/// existing symlinks, recording whether any symlink entry or caller-supplied `..`
/// step crosses a sensitive/git location or steps outside the workspace/thread `TMPDIR`.
fn resolve_write_path(
    base: &Path,
    raw_path: &str,
    scope: &WorkspaceScope,
    resolved_tmpdir: Option<&Path>,
    protected: &ProtectedDirs,
) -> std::io::Result<ResolvedWrite> {
    let raw = Path::new(raw_path);
    let (mut resolved, mut pending): (PathBuf, VecDeque<WalkStep>) = if raw.is_absolute() {
        (
            PathBuf::new(),
            raw.components()
                .map(|c| WalkStep {
                    component: OwnedComponent::from(c),
                    from_caller: true,
                })
                .collect(),
        )
    } else {
        (
            resolve_path(base)?,
            raw.components()
                .map(|c| WalkStep {
                    component: OwnedComponent::from(c),
                    from_caller: true,
                })
                .collect(),
        )
    };
    let mut active: Vec<(PathBuf, usize)> = Vec::new();
    let mut symlink_expansions: usize = 0;
    let mut crossed_sensitive = false;
    let mut crossed_outside = false;

    while let Some(step) = pending.pop_front() {
        while active.last().is_some_and(|(_, tail)| pending.len() < *tail) {
            active.pop();
        }
        match step.component {
            OwnedComponent::Prefix(prefix) => {
                resolved = PathBuf::from(prefix);
            }
            OwnedComponent::RootDir => {
                if resolved.as_os_str().is_empty() {
                    resolved = PathBuf::from(std::path::MAIN_SEPARATOR_STR);
                } else {
                    resolved.push(std::path::MAIN_SEPARATOR_STR);
                }
            }
            OwnedComponent::CurDir => {}
            OwnedComponent::ParentDir => {
                if step.from_caller {
                    if is_sensitive_or_git_traversal_prefix(&resolved, scope, protected) {
                        crossed_sensitive = true;
                    }
                    if !is_in_workspace_or_tmpdir(&resolved, scope, resolved_tmpdir) {
                        crossed_outside = true;
                    }
                }
                resolved.pop();
                if step.from_caller {
                    if is_sensitive_or_git_traversal_prefix(&resolved, scope, protected) {
                        crossed_sensitive = true;
                    }
                    if !is_in_workspace_or_tmpdir(&resolved, scope, resolved_tmpdir) {
                        crossed_outside = true;
                    }
                }
            }
            OwnedComponent::Normal(name) => {
                let next = resolved.join(&name);
                match std::fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        if is_sensitive_or_git_symlink(&next, scope, protected) {
                            crossed_sensitive = true;
                        }
                        if active.iter().any(|(seen, _)| seen == &next) {
                            return Err(std::io::Error::new(
                                ErrorKind::InvalidInput,
                                format!("symlink loop while resolving {}", next.display()),
                            ));
                        }
                        symlink_expansions += 1;
                        if symlink_expansions > MAX_SYMLINK_EXPANSIONS {
                            return Err(std::io::Error::new(
                                ErrorKind::InvalidInput,
                                format!(
                                    "too many levels of symbolic links while resolving {}",
                                    next.display()
                                ),
                            ));
                        }
                        let target = std::fs::read_link(&next)?;
                        active.push((next, pending.len()));
                        let expanded: Vec<OwnedComponent> =
                            target.components().map(OwnedComponent::from).collect();
                        for part in expanded.into_iter().rev() {
                            pending.push_front(WalkStep {
                                component: part,
                                from_caller: false,
                            });
                        }
                    }
                    Ok(_) => {
                        resolved = strip_windows_verbatim(std::fs::canonicalize(&next)?);
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        resolved = next;
                    }
                    Err(err) => return Err(err),
                }
            }
        }
    }
    Ok(ResolvedWrite {
        resolved,
        crossed_sensitive,
        crossed_outside,
    })
}

/// Canonicalized workspace boundaries for a thread's `cwd`.
#[derive(Clone, Debug)]
pub struct WorkspaceScope {
    /// Canonical enclosing git repository root, or canonical `cwd` outside a repo.
    pub root: PathBuf,
    /// Canonical `.git` directory / worktree gitdir / git common dir, if any.
    pub git_dirs: Vec<PathBuf>,
    /// True if symlink discovery inside known Git metadata directories was truncated
    /// or hit a read error; fails closed for out-of-workspace writes.
    git_scan_incomplete: bool,
}

/// Resolves only the canonical workspace root (`cwd` or its enclosing git repository root)
/// without inspecting or scanning `.git` metadata directories.
pub fn workspace_root(cwd: &Path) -> std::io::Result<PathBuf> {
    let resolved_cwd = resolve_path(cwd)?;
    Ok(enclosing_git_root(&resolved_cwd).unwrap_or(resolved_cwd))
}

fn enclosing_git_root(resolved_cwd: &Path) -> Option<PathBuf> {
    resolved_cwd
        .ancestors()
        .find(|dir| dir.parent().is_some() && std::fs::symlink_metadata(dir.join(".git")).is_ok())
        .map(Path::to_path_buf)
}

/// Resolves the canonical workspace root (`cwd` or its enclosing git repository root)
/// and any associated git metadata directories (including a worktree's `gitdir`,
/// `commondir`, and bounded symlink destinations inside Git metadata).
pub fn workspace_scope(cwd: &Path) -> std::io::Result<WorkspaceScope> {
    let resolved_cwd = resolve_path(cwd)?;
    let repo_root = enclosing_git_root(&resolved_cwd);

    let mut git_dirs = Vec::new();
    if let Some(repo) = &repo_root {
        let dot_git = repo.join(".git");
        if std::fs::symlink_metadata(&dot_git).is_ok() {
            if let Ok(resolved_dot_git) = resolve_path(&dot_git) {
                git_dirs.push(resolved_dot_git);
            }
            if std::fs::metadata(&dot_git).is_ok_and(|meta| meta.is_file())
                && let Some(gitdir_raw) = first_line(&dot_git)
                    .and_then(|line| {
                        line.trim()
                            .strip_prefix("gitdir:")
                            .map(str::trim)
                            .map(str::to_owned)
                    })
                    .filter(|s| !s.is_empty())
            {
                let gitdir_path = resolve_relative(repo, Path::new(&gitdir_raw));
                if let Ok(gitdir) = resolve_path(&gitdir_path) {
                    if !git_dirs.contains(&gitdir) {
                        git_dirs.push(gitdir.clone());
                    }
                    let commondir_file = gitdir.join("commondir");
                    if let Some(common_raw) = first_line(&commondir_file)
                        .map(|line| line.trim().to_owned())
                        .filter(|s| !s.is_empty())
                    {
                        let common_path = resolve_relative(&gitdir, Path::new(&common_raw));
                        if let Ok(commondir) = resolve_path(&common_path)
                            && !git_dirs.contains(&commondir)
                        {
                            git_dirs.push(commondir);
                        }
                    }
                }
            }
        }
    }

    let root = repo_root.unwrap_or(resolved_cwd);
    let (git_symlink_targets, git_scan_incomplete) = collect_symlink_targets_bounded(
        &git_dirs,
        std::slice::from_ref(&root),
        |parent, entry| {
            // Only skip bulk metadata directories (`objects`, `logs`, `lfs`, `rr-cache`)
            // directly inside an actual Git metadata directory (a root in `git_dirs`, a
            // worktree gitdir, or a submodule gitdir). Container folders like
            // `.git/worktrees` or `.git/modules` do not have `HEAD`/`commondir`/`gitdir`/
            // `config`, so a worktree named `logs` or submodules named `objects`/`logs`/`lfs`
            // remain scanned while their own inner `objects/` and `logs/` are still skipped.
            entry
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    SKIP_GIT_RECURSION_DIRS
                        .iter()
                        .any(|skip| name.eq_ignore_ascii_case(skip))
                })
                && (git_dirs
                    .iter()
                    .any(|r| paths_equal_mode(parent, r, CASE_INSENSITIVE_FS))
                    || is_git_head_file(&parent.join("HEAD"))
                    || commondir_target(parent).is_some()
                    || std::fs::metadata(parent.join("gitdir")).is_ok_and(|m| m.is_file())
                    || is_git_config_file(&parent.join("config")))
        },
        MAX_SENSITIVE_SCAN_DEPTH,
        MAX_SENSITIVE_SCAN_DIRS,
        MAX_SENSITIVE_SCAN_ENTRIES,
    );
    for target in git_symlink_targets {
        push_unique(&mut git_dirs, target);
    }

    Ok(WorkspaceScope {
        root,
        git_dirs,
        git_scan_incomplete,
    })
}

/// Maximum bytes read when probing a single-line Git metadata file (`HEAD`,
/// `.git` `gitdir:`, or `commondir`) so an unrelated large newline-free file
/// in an ancestor directory cannot allocate unbounded memory synchronously.
const MAX_FIRST_LINE_BYTES: u64 = 16 * 1024;

fn first_line(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file.take(MAX_FIRST_LINE_BYTES));
    let mut line = String::new();
    let read = reader.read_line(&mut line).ok()?;
    if read == MAX_FIRST_LINE_BYTES as usize && !line.ends_with('\n') {
        return None;
    }
    Some(line)
}

fn resolve_relative(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Whether `resolved` targets a `.git` entry (matched ASCII case-insensitively)
/// or any resolved git metadata directory (such as a worktree's `gitdir` or
/// `commondir`).
pub fn is_git_path(resolved: &Path, git_dirs: &[PathBuf]) -> bool {
    is_git_path_mode(resolved, git_dirs, CASE_INSENSITIVE_FS)
}

pub(crate) fn is_git_path_mode(
    resolved: &Path,
    git_dirs: &[PathBuf],
    case_insensitive: bool,
) -> bool {
    resolved.components().any(|component| {
        matches!(
            component,
            Component::Normal(name) if name.to_str().is_some_and(|s| s.eq_ignore_ascii_case(".git"))
        )
    }) || git_dirs
        .iter()
        .any(|dir| path_starts_with_mode(resolved, dir, case_insensitive))
}

fn is_git_head_file(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Some(line) = first_line(path) else {
        return false;
    };
    let trimmed = line.trim();
    trimmed.starts_with("ref:")
        || ((trimmed.len() == 40 || trimmed.len() == 64)
            && trimmed.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Maximum bytes inspected when sniffing whether an ancestor `config` file is a Git config
/// (`[core]` header) so an unrelated large file named `config` never stalls synchronous
/// path classification.
const MAX_GIT_CONFIG_SNIFF_BYTES: u64 = 64 * 1024;

fn is_git_config_file(path: &Path) -> bool {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let reader = std::io::BufReader::new(file.take(MAX_GIT_CONFIG_SNIFF_BYTES));
    for line in reader.lines().map_while(Result::ok) {
        let bytes = line.trim().as_bytes();
        if bytes.eq_ignore_ascii_case(b"[core]")
            || (bytes.len() > 6
                && bytes[..5].eq_ignore_ascii_case(b"[core")
                && bytes[5].is_ascii_whitespace()
                && bytes.ends_with(b"]"))
        {
            return true;
        }
    }
    false
}

fn commondir_target(gitdir: &Path) -> Option<PathBuf> {
    let commondir_file = gitdir.join("commondir");
    if !std::fs::metadata(&commondir_file).is_ok_and(|meta| meta.is_file()) {
        return None;
    }
    let raw = first_line(&commondir_file)
        .map(|line| line.trim().to_owned())
        .filter(|s| !s.is_empty())?;
    let target = resolve_relative(gitdir, Path::new(&raw));
    let resolved = resolve_path(&target).ok()?;
    std::fs::metadata(&resolved)
        .is_ok_and(|meta| meta.is_dir())
        .then_some(resolved)
}

/// Whether `dir` is a Git metadata directory on disk even when its directory name
/// is not `.git` (for example a bare repository, `--separate-git-dir`, or a linked
/// worktree's `gitdir`/`commondir` belonging to another repository).
fn is_git_metadata_dir(dir: &Path, protected: &ProtectedDirs) -> bool {
    if dir.parent().is_none() || !std::fs::metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return false;
    }
    let has_dir = |name: &str| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.is_dir());
    let has_file = |name: &str| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file());
    let has_head = is_git_head_file(&dir.join("HEAD"));

    // Standard Git directory / bare repository / separate `--separate-git-dir`.
    if has_head
        && (has_dir("objects")
            || has_dir("refs")
            || has_dir("hooks")
            || has_file("config")
            || has_file("commondir")
            || has_file("packed-refs"))
    {
        return true;
    }

    // Linked worktree `gitdir` (e.g. `<commondir>/worktrees/<wt>`).
    if commondir_target(dir).is_some()
        && (has_file("gitdir")
            || has_head
            || dir
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("worktrees")))
    {
        return true;
    }

    // Common Git metadata directory hosting linked worktree metadata under `worktrees/*/commondir`.
    // Skip known River Pilot `managed_worktrees` roots to avoid statting every managed worktree
    // checkout on routine edits.
    let worktrees = dir.join("worktrees");
    if !protected.is_managed_worktree_root(&worktrees)
        && std::fs::symlink_metadata(&worktrees).is_ok_and(|m| m.file_type().is_dir())
        && let Ok(canonical_dir) = resolve_path(dir)
        && let Ok(entries) = std::fs::read_dir(&worktrees)
    {
        for entry in entries.flatten().take(MAX_SENSITIVE_SCAN_DIRS) {
            let child = entry.path();
            if commondir_target(&child).is_some_and(|target| {
                paths_equal_mode(&target, &canonical_dir, CASE_INSENSITIVE_FS)
            }) {
                return true;
            }
        }
    }

    // Separate Git metadata without `HEAD` (e.g. `[core]` git `config` beside `hooks/`/`objects/`/`refs/`).
    if (has_dir("hooks") || has_dir("objects") || has_dir("refs"))
        && is_git_config_file(&dir.join("config"))
    {
        return true;
    }

    false
}

/// Whether `resolved` targets a `.git` component, the workspace's `git_dirs`,
/// or any external non-`.git` Git metadata directory on disk.
fn is_git_metadata_path(resolved: &Path, git_dirs: &[PathBuf], protected: &ProtectedDirs) -> bool {
    is_git_path(resolved, git_dirs)
        || resolved
            .ancestors()
            .any(|anc| is_git_metadata_dir(anc, protected))
}

fn is_sensitive_or_git_write_target(
    resolved: &Path,
    scope: &WorkspaceScope,
    protected: &ProtectedDirs,
) -> bool {
    protected.is_sensitive_path(resolved)
        || is_git_metadata_path(resolved, &scope.git_dirs, protected)
}

fn is_sensitive_or_git_symlink(
    link_path: &Path,
    scope: &WorkspaceScope,
    protected: &ProtectedDirs,
) -> bool {
    if is_git_metadata_path(link_path, &scope.git_dirs, protected)
        || protected.is_credential_path(link_path)
    {
        return true;
    }
    // Allow symlinked River Pilot data/worktree roots when walking down into
    // managed worktrees; non-worktree targets under that root are still caught
    // on the resolved target or deeper symlinks.
    if protected.is_ancestor_of_managed_worktree(link_path) {
        return false;
    }
    protected.is_river_pilot_path(link_path)
}

fn is_sensitive_or_git_traversal_prefix(
    prefix: &Path,
    scope: &WorkspaceScope,
    protected: &ProtectedDirs,
) -> bool {
    if is_git_metadata_path(prefix, &scope.git_dirs, protected)
        || protected.is_credential_path(prefix)
    {
        return true;
    }
    // Traversing `../sibling-wt/...` between managed worktrees crosses the
    // `.../worktrees` container directory without targeting River Pilot's own
    // config/data/state. Direct writes to `.../worktrees` itself are still
    // caught by `is_sensitive_or_git_write_target` on the resolved target path.
    if protected.is_managed_worktree_root(prefix) {
        return false;
    }
    protected.is_river_pilot_path(prefix)
}

// Workspace/tmpdir allowlists normalize Windows verbatim (`\\?\`) prefixes
// without folding case, so case-sensitive NTFS directories (`repo` vs `REPO`)
// are never conflated while >248-unit verbatim descendants still match.
fn is_in_workspace_or_tmpdir(
    resolved: &Path,
    scope: &WorkspaceScope,
    resolved_tmpdir: Option<&Path>,
) -> bool {
    path_starts_with_mode(resolved, &scope.root, false)
        || resolved_tmpdir.is_some_and(|tmpdir| path_starts_with_mode(resolved, tmpdir, false))
}

/// The thread's own private `TMPDIR`, resolved. A shared system temporary root, or a
/// directory that holds one (`/`, `/tmp`, `/private/tmp`, `/var/tmp`, or
/// `std::env::temp_dir()`), is never the thread's own: other threads and users write
/// there too.
fn private_tmpdir(thread_tmpdir: Option<&Path>) -> Option<PathBuf> {
    let resolved = resolve_path(thread_tmpdir?).ok()?;
    let shared = [
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/var/tmp"),
        std::env::temp_dir(),
    ];
    let holds_shared = shared.iter().any(|root| {
        path_starts_with_mode(root, &resolved, false)
            || resolve_path(root).is_ok_and(|root| path_starts_with_mode(&root, &resolved, false))
    });
    (!holds_shared).then_some(resolved)
}

/// The stricter of two write classes: a restricted edit, then an external one, then an
/// ordinary edit, then a scratch write.
fn stricter_write_class(a: Class, b: Class) -> Class {
    match (a, b) {
        (Class::RestrictedEdit, _) | (_, Class::RestrictedEdit) => Class::RestrictedEdit,
        (Class::External, _) | (_, Class::External) => Class::External,
        (Class::Scratch, other) => other,
        _ => a,
    }
}

fn classify_write_path_in_scope(
    cwd: &Path,
    scope: &WorkspaceScope,
    resolved_tmpdir: Option<&Path>,
    raw_path: &str,
    base_class: Class,
    protected: &ProtectedDirs,
) -> Class {
    // Walk component-by-component so symlinks inside sensitive/git dirs (e.g.
    // `~/.config/river-pilot/config.toml -> ~/dotfiles/pilot.toml`) and intermediate
    // `..` traversals through `.git` or protected dirs (e.g. `.git/newdir/../../ok.txt`,
    // `~/.ssh/../outside.txt`) always stay `Class::RestrictedEdit`.
    let Ok(walk) = resolve_write_path(cwd, raw_path, scope, resolved_tmpdir, protected) else {
        return Class::RestrictedEdit;
    };
    if walk.crossed_sensitive || is_sensitive_or_git_write_target(&walk.resolved, scope, protected)
    {
        return Class::RestrictedEdit;
    }
    if walk.crossed_outside || !is_in_workspace_or_tmpdir(&walk.resolved, scope, resolved_tmpdir) {
        // If recursive symlink discovery under protected River Pilot, credential, or Git
        // directories was truncated or hit a read error, fail closed for out-of-workspace
        // writes so an uninspected nested symlink destination cannot be silently overwritten.
        if protected.scan_incomplete || scope.git_scan_incomplete {
            return Class::RestrictedEdit;
        }
        return Class::External;
    }
    // Inside the thread's own private `TMPDIR`: outside the workspace, or in a workspace that
    // holds it, as the home directory does on Windows. A workspace inside it is a workspace.
    let scratch = resolved_tmpdir.is_some_and(|tmpdir| {
        path_starts_with_mode(&walk.resolved, tmpdir, false)
            && !path_starts_with_mode(&scope.root, tmpdir, false)
    });
    if scratch || !path_starts_with_mode(&walk.resolved, &scope.root, false) {
        return Class::Scratch;
    }
    base_class
}

/// Classifies a `write_file` / `edit_file` target `raw_path` from `cwd`:
/// - [`Class::RestrictedEdit`] (always requires explicit one-time confirmation, even under
///   `edits = auto, shell = auto`) when path resolution fails, when the target is inside
///   River Pilot config/data/state, a credential directory (`~/.ssh`, `~/.aws`, `~/.gnupg`),
///   or `.git`/worktree git metadata, or when intermediate `..` steps cross those sensitive paths.
/// - [`Class::External`] (requires one-time confirmation while `edits == Ask || shell == Ask`,
///   never bypassed by a thread edit grant, silent under `auto/auto`) when an ordinary target
///   lies outside the workspace root and thread `TMPDIR`, or traverses outside them via `..`.
/// - [`Class::Scratch`] (never waits for approval) for a target inside the thread's own
///   private `TMPDIR`, unless the workspace itself is in there.
/// - `base_class` (typically [`Class::Edit`]) for ordinary in-workspace writes.
pub fn classify_write_path(
    cwd: &Path,
    thread_tmpdir: Option<&Path>,
    raw_path: &str,
    base_class: Class,
    protected: &ProtectedDirs,
) -> Class {
    let Ok(scope) = workspace_scope(cwd) else {
        return Class::RestrictedEdit;
    };
    let resolved_tmpdir = private_tmpdir(thread_tmpdir);
    classify_write_path_in_scope(
        cwd,
        &scope,
        resolved_tmpdir.as_deref(),
        raw_path,
        base_class,
        protected,
    )
}

/// Whether reading `raw_path` (resolved relative to `base`) targets a path outside
/// the workspace root (and thread `TMPDIR`) or inside a sensitive River Pilot/credential directory.
pub fn is_sensitive_read_path(
    cwd: &Path,
    base: &Path,
    thread_tmpdir: Option<&Path>,
    raw_path: &str,
    protected: &ProtectedDirs,
) -> bool {
    let Ok(root) = workspace_root(cwd) else {
        return true;
    };
    let candidate = resolve_relative(base, Path::new(raw_path));
    let Ok(resolved) = resolve_path(&candidate) else {
        return true;
    };
    if protected.is_sensitive_path(&resolved) {
        return true;
    }
    if path_starts_with_mode(&resolved, &root, false) {
        return false;
    }
    !private_tmpdir(thread_tmpdir)
        .is_some_and(|tmpdir| path_starts_with_mode(&resolved, &tmpdir, false))
}

/// Whether recursively searching `raw_path` from `cwd` targets a path outside the
/// workspace root (and thread `TMPDIR`) or overlaps (is inside or an ancestor of)
/// any sensitive River Pilot or credential directory.
pub fn is_sensitive_search_path(
    cwd: &Path,
    thread_tmpdir: Option<&Path>,
    raw_path: &str,
    protected: &ProtectedDirs,
) -> bool {
    let Ok(root) = workspace_root(cwd) else {
        return true;
    };
    let candidate = resolve_relative(cwd, Path::new(raw_path));
    let Ok(resolved) = resolve_path(&candidate) else {
        return true;
    };
    if protected.overlaps_sensitive_path(&resolved) {
        return true;
    }
    if path_starts_with_mode(&resolved, &root, false) {
        return false;
    }
    !private_tmpdir(thread_tmpdir)
        .is_some_and(|tmpdir| path_starts_with_mode(&resolved, &tmpdir, false))
}

/// Whether classifying `operation` under `policy` needs filesystem path inspection
/// (`ProtectedDirs::from_env()`). Under `edits = auto, shell = auto`, read-only tools
/// can only escalate to `Class::SensitiveRead` (which does not prompt), so they skip
/// protected-directory discovery entirely.
pub(crate) fn needs_protected_dirs_for_policy(
    policy: Policy,
    operation: &Operation,
    capture_read: bool,
) -> bool {
    let ask_reads = policy.edits == Auto::Ask || policy.shell == Auto::Ask;
    match operation {
        Operation::WriteFile { .. } => true,
        Operation::EditFile { edits } => !edits.is_empty(),
        Operation::ReadFile { .. } => ask_reads && !capture_read,
        Operation::ViewImage { .. } | Operation::Search(_) => ask_reads,
        Operation::Host { name, arguments } => match name.as_str() {
            "switch_workspace" => true,
            "warp" => {
                arguments.get("op").and_then(Value::as_str) == Some("spawn")
                    && !arguments
                        .get("host")
                        .and_then(Value::as_str)
                        .is_some_and(|host| !host.trim().is_empty())
                    && arguments
                        .get("cwd")
                        .and_then(Value::as_str)
                        .is_some_and(|dir| !dir.trim().is_empty())
            }
            "set_thread_instructions" => {
                ask_reads
                    && arguments
                        .get("file")
                        .and_then(Value::as_str)
                        .is_some_and(|file| !file.trim().is_empty())
            }
            "daily" => {
                ask_reads
                    && arguments.get("op").and_then(Value::as_str) == Some("attach")
                    && arguments
                        .get("path")
                        .and_then(Value::as_str)
                        .is_some_and(|path| !path.trim().is_empty())
            }
            _ => false,
        },
        Operation::Shell { .. } | Operation::SkillUse { .. } | Operation::Compact => false,
    }
}

fn needs_protected_dirs(operation: &Operation, capture_read: bool) -> bool {
    needs_protected_dirs_for_policy(
        Policy {
            edits: Auto::Ask,
            shell: Auto::Ask,
        },
        operation,
        capture_read,
    )
}

fn classify_share_artifact(arguments: &Value) -> Class {
    match arguments.get("op").and_then(Value::as_str) {
        Some("list") => Class::Read,
        Some("revoke") => Class::Record,
        _ => Class::Share,
    }
}

pub(crate) fn fast_effective_class(operation: &Operation, base_class: Class) -> Class {
    if let Operation::Host { name, arguments } = operation {
        if name == "share_artifact" {
            return classify_share_artifact(arguments);
        }
        if name == "warp"
            && arguments.get("op").and_then(Value::as_str) == Some("spawn")
            && arguments
                .get("host")
                .and_then(Value::as_str)
                .is_some_and(|host| !host.trim().is_empty())
        {
            return Class::RemoteSpawn;
        }
    }
    base_class
}

fn needs_recursive_write_scan(operation: &Operation) -> bool {
    needs_protected_dirs_for_policy(
        Policy {
            edits: Auto::Auto,
            shell: Auto::Auto,
        },
        operation,
        false,
    )
}

/// Verifies that `cwd` is safe to expose to a workspace-confined session
/// (such as an external-team `Write` turn). Rejects filesystem roots (`/` or
/// drive roots), `$HOME` (and ancestors of `$HOME`), River Pilot's own
/// config/data/state directories, and credential directories (`~/.ssh`,
/// `~/.aws`, `~/.gnupg`, etc.), while permitting managed worktrees strictly
/// beneath `<state_root>/worktrees/<checkout>`.
pub fn validate_confined_workspace_root(
    cwd: &Path,
    extra_protected: &[PathBuf],
) -> Result<PathBuf, String> {
    let protected = ProtectedDirs::from_env_for_write();
    validate_confined_workspace_root_with(cwd, extra_protected, &protected)
}

pub(crate) fn validate_confined_workspace_root_with(
    cwd: &Path,
    extra_protected: &[PathBuf],
    protected: &ProtectedDirs,
) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(cwd)
        .map_err(|error| format!("resolving confined workspace {}: {error}", cwd.display()))?;
    if root.parent().is_none() {
        return Err("refusing to confine an external session to a filesystem root".to_owned());
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .and_then(|h| std::fs::canonicalize(h).ok())
        && (root == home || home.starts_with(&root))
    {
        return Err(
            "refusing to confine an external session to the user's home directory or an ancestor"
                .to_owned(),
        );
    }
    if protected.scan_incomplete {
        return Err(
            "protected credential symlink scan was incomplete; refusing to confine external session"
                .to_owned(),
        );
    }
    if protected.overlaps_sensitive_path(&root) {
        return Err(
            "refusing to confine an external session to a directory containing protected credentials or River Pilot state"
                .to_owned(),
        );
    }
    for extra in extra_protected {
        let Ok(canon) = std::fs::canonicalize(extra) else {
            continue;
        };
        let managed_worktrees = canon.join("worktrees");
        let in_managed_worktree = root.starts_with(&managed_worktrees) && root != managed_worktrees;
        if canon.starts_with(&root) || (!in_managed_worktree && root.starts_with(&canon)) {
            return Err(
                "refusing to confine an external session to a directory overlapping River Pilot state"
                    .to_owned(),
            );
        }
    }
    Ok(root)
}

/// Hard-denies any operation that targets an unsafe workspace root or resolves
/// to `SensitiveRead`, `RestrictedEdit` (including `.git` metadata/hooks), or
/// `External` in a workspace-confined session — without prompting the owner.
pub fn confined_operation_denied(
    cwd: &Path,
    operation: &Operation,
    base_class: Class,
    capture_read: bool,
    extra_protected: &[PathBuf],
) -> Option<String> {
    if capture_read {
        return None;
    }
    let protected = ProtectedDirs::from_env_for_write();
    confined_operation_denied_with(cwd, operation, base_class, extra_protected, &protected)
}

pub(crate) fn confined_operation_denied_with(
    cwd: &Path,
    operation: &Operation,
    base_class: Class,
    extra_protected: &[PathBuf],
    protected: &ProtectedDirs,
) -> Option<String> {
    if let Err(reason) = validate_confined_workspace_root_with(cwd, extra_protected, protected) {
        return Some(reason);
    }
    let class = effective_class_with(cwd, None, operation, base_class, false, protected);
    match class {
        Class::SensitiveRead => Some(
            "reading protected credential or River Pilot state paths is not allowed during external team turns"
                .to_owned(),
        ),
        Class::RestrictedEdit => Some(
            "editing protected paths (such as .git metadata or credentials) is not allowed during external team turns"
                .to_owned(),
        ),
        Class::External => Some(
            "accessing paths outside the thread workspace is not allowed during external team turns"
                .to_owned(),
        ),
        _ => confined_git_write_denied(cwd, operation, protected),
    }
}

/// Path-based, fail-closed guard for confined external-team `write_file` /
/// `edit_file` calls:
/// 1. Denies NTFS-ambiguous / alternate-stream / `.git~N` components (and
///    reserved device names on Windows) relative to the workspace root.
/// 2. Denies touching `.git` (directory, file, or symlink), `.gitmodules`,
///    `.lfsconfig`, or `HEAD` at any depth, and denies writes crossing into any
///    nested Git repository (a directory strictly below `scope.root` containing
///    its own `.git` or bare-repo structure).
/// 3. Resolves symlinked `.git`, `gitdir:` pointer files, and `commondir` files
///    for `scope.root` and every parent repository above it, and denies any
///    write into those canonical directories (failing closed on broken `.git`
///    symlinks or malformed `gitdir:` files).
///
/// Design decision: `AGENTS.md`, `CLAUDE.md`, `.agents`, and `.claude` are
/// allowed by default when write access is shared with a team.
fn confined_git_write_denied(
    cwd: &Path,
    operation: &Operation,
    protected: &ProtectedDirs,
) -> Option<String> {
    let raw_paths: Vec<&str> = match operation {
        Operation::WriteFile { path, .. } => vec![path.as_str()],
        Operation::EditFile { edits } => edits.iter().map(|e| e.path.as_str()).collect(),
        _ => return None,
    };
    if raw_paths.is_empty() {
        return None;
    }
    let Ok(scope) = workspace_scope(cwd) else {
        return Some(
            "editing paths in an unresolvable workspace is not allowed during external team turns"
                .to_owned(),
        );
    };

    let check_rel = |rel: &Path| -> Option<String> {
        if has_unsafe_ntfs_component(rel) {
            return Some(
                "editing paths with trailing dots/spaces, colon streams, or reserved device names is not allowed during external team turns"
                    .to_owned(),
            );
        }
        if is_confined_git_entry_name(rel) {
            return Some(
                "editing .git, .gitmodules, .lfsconfig, or HEAD is not allowed during external team turns"
                    .to_owned(),
            );
        }
        None
    };

    let mut resolved_targets = Vec::with_capacity(raw_paths.len());
    for raw in raw_paths {
        let raw_path = Path::new(raw);
        let raw_rel = if raw_path.is_relative() {
            Some(raw_path)
        } else {
            raw_path.strip_prefix(&scope.root).ok()
        };
        if let Some(reason) = raw_rel.and_then(check_rel) {
            return Some(reason);
        }
        let Ok(walk) = resolve_write_path(cwd, raw, &scope, None, protected) else {
            return Some(
                "editing unresolvable paths is not allowed during external team turns".to_owned(),
            );
        };
        let rel_resolved = walk
            .resolved
            .strip_prefix(&scope.root)
            .unwrap_or(&walk.resolved);
        if let Some(reason) = check_rel(rel_resolved) {
            return Some(reason);
        }
        resolved_targets.push(walk.resolved);
    }

    // Refuse writes crossing into any nested Git repository (standard `.git`
    // or bare `HEAD` + `objects/` + `refs/`) strictly below `scope.root`, and
    // resolve `.git` one hop (symlink, `gitdir:` file, `commondir`) for
    // `scope.root` and its ancestors. Owner-created symlinks inside `.git`
    // pointing at ordinary workspace files are outside the team-sharing
    // boundary (Dec 18 maintainer trust waiver).
    for target in &resolved_targets {
        let mut cur = target.parent();
        while let Some(dir) = cur {
            if !path_starts_with_mode(dir, &scope.root, CASE_INSENSITIVE_FS)
                || paths_equal_mode(dir, &scope.root, CASE_INSENSITIVE_FS)
            {
                break;
            }
            if std::fs::symlink_metadata(dir.join(".git")).is_ok()
                || (std::fs::symlink_metadata(dir.join("HEAD")).is_ok()
                    && std::fs::metadata(dir.join("objects")).is_ok_and(|m| m.is_dir())
                    && std::fs::metadata(dir.join("refs")).is_ok_and(|m| m.is_dir()))
            {
                return Some(
                    "editing inside nested Git repositories is not allowed during external team turns"
                        .to_owned(),
                );
            }
            cur = dir.parent();
        }
    }
    let mut canonical_git_dirs = std::collections::BTreeSet::new();
    let mut anc: Option<&Path> = Some(&scope.root);
    while let Some(dir) = anc {
        if let Err(reason) = collect_canonical_gitdirs(dir, &mut canonical_git_dirs) {
            return Some(reason);
        }
        anc = dir.parent();
    }
    if canonical_git_dirs
        .iter()
        .any(|g| path_starts_with_mode(&scope.root, g, CASE_INSENSITIVE_FS))
    {
        return Some(
            "editing files in a workspace whose resolved Git directory aliases the workspace root or an ancestor is not allowed during external team turns"
                .to_owned(),
        );
    }
    for target in &resolved_targets {
        if canonical_git_dirs
            .iter()
            .any(|g| path_starts_with_mode(target, g, CASE_INSENSITIVE_FS))
        {
            return Some(
                "editing Git metadata directories (gitdir/commondir) is not allowed during external team turns"
                    .to_owned(),
            );
        }
    }
    None
}

fn has_unsafe_ntfs_component(rel_path: &Path) -> bool {
    for component in rel_path.components() {
        let Component::Normal(os_name) = component else {
            continue;
        };
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if name.ends_with('.') || name.ends_with(' ') || name.contains(':') {
            return true;
        }
        let trimmed = name.trim_end_matches(['.', ' ']);
        #[cfg(windows)]
        {
            const RESERVED: &[&str] = &[
                "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
                "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
                "LPT9",
            ];
            let stem = trimmed.split('.').next().unwrap_or(trimmed);
            if RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r)) {
                return true;
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        let short_base = lower.strip_prefix('.').unwrap_or(&lower);
        if let Some(rest) = short_base.strip_prefix("git~")
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

fn is_confined_git_entry_name(rel_path: &Path) -> bool {
    if rel_path.components().any(|component| {
        let Component::Normal(os_name) = component else {
            return false;
        };
        let Some(name) = os_name.to_str() else {
            return false;
        };
        let trimmed = name.trim_end_matches(['.', ' ']);
        trimmed.eq_ignore_ascii_case(".git")
            || trimmed.eq_ignore_ascii_case(".gitmodules")
            || trimmed.eq_ignore_ascii_case(".lfsconfig")
    }) {
        return true;
    }
    // Block planting a `HEAD` file (required for Git to treat a directory as
    // a bare repository), case-insensitively on macOS/Windows and case-sensitively
    // on Linux (also rejecting trailing dots/spaces).
    rel_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.trim_end_matches(['.', ' ']))
        .is_some_and(|leaf| {
            if CASE_INSENSITIVE_FS {
                leaf.eq_ignore_ascii_case("HEAD")
            } else {
                leaf == "HEAD"
            }
        })
}

fn collect_canonical_gitdirs(
    repo_dir: &Path,
    out: &mut std::collections::BTreeSet<PathBuf>,
) -> Result<(), String> {
    let dot_git = repo_dir.join(".git");
    match std::fs::symlink_metadata(&dot_git) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(format!(
                "refusing external write: cannot inspect {}: {err}",
                dot_git.display()
            ));
        }
    }
    let resolved_dot_git = resolve_path(&dot_git).map_err(|err| {
        format!(
            "refusing external write: cannot resolve {}: {err}",
            dot_git.display()
        )
    })?;
    let meta = std::fs::metadata(&resolved_dot_git).map_err(|err| {
        format!(
            "refusing external write: cannot inspect {}: {err}",
            resolved_dot_git.display()
        )
    })?;
    let gitdir = if meta.is_dir() {
        resolved_dot_git
    } else if meta.is_file() {
        let line = first_line(&resolved_dot_git).ok_or_else(|| {
            format!(
                "refusing external write: cannot read gitdir pointer at {}",
                dot_git.display()
            )
        })?;
        let raw_target = line
            .trim()
            .strip_prefix("gitdir:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "refusing external write: malformed gitdir pointer at {}",
                    dot_git.display()
                )
            })?;
        let target = resolve_relative(repo_dir, Path::new(raw_target));
        resolve_path(&target).map_err(|err| {
            format!(
                "refusing external write: cannot resolve gitdir {}: {err}",
                target.display()
            )
        })?
    } else {
        return Err(format!(
            "refusing external write: unsupported .git entry at {}",
            dot_git.display()
        ));
    };
    out.insert(gitdir.clone());
    let commondir_file = gitdir.join("commondir");
    match std::fs::symlink_metadata(&commondir_file) {
        Ok(_) => {
            let raw_common = first_line(&commondir_file)
                .map(|l| l.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "refusing external write: malformed commondir at {}",
                        commondir_file.display()
                    )
                })?;
            let common_path = resolve_relative(&gitdir, Path::new(&raw_common));
            let common = resolve_path(&common_path).map_err(|err| {
                format!(
                    "refusing external write: cannot resolve commondir {}: {err}",
                    common_path.display()
                )
            })?;
            out.insert(common);
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!(
                "refusing external write: cannot inspect {}: {err}",
                commondir_file.display()
            ));
        }
    }
    Ok(())
}

/// Refines a tool call's static `Class` using its concrete operation arguments,
/// workspace root, thread `TMPDIR`, and environment-derived protected directories.
pub fn effective_class(
    cwd: &Path,
    thread_tmpdir: Option<&Path>,
    operation: &Operation,
    base_class: Class,
    capture_read: bool,
) -> Class {
    // Skip filesystem discovery of protected directories for operations whose
    // classification never depends on filesystem paths (e.g. `bash`, `compact`,
    // `skill_use`, capture reads, remote warp spawns, and non-path host tools).
    if !needs_protected_dirs(operation, capture_read) {
        return fast_effective_class(operation, base_class);
    }
    let protected = if needs_recursive_write_scan(operation) {
        ProtectedDirs::from_env_for_write()
    } else {
        ProtectedDirs::from_env()
    };
    effective_class_with(
        cwd,
        thread_tmpdir,
        operation,
        base_class,
        capture_read,
        &protected,
    )
}

/// [`effective_class`] with explicit [`ProtectedDirs`] (for deterministic tests).
pub fn effective_class_with(
    cwd: &Path,
    thread_tmpdir: Option<&Path>,
    operation: &Operation,
    base_class: Class,
    capture_read: bool,
    protected: &ProtectedDirs,
) -> Class {
    match operation {
        Operation::WriteFile { path, .. } => {
            classify_write_path(cwd, thread_tmpdir, path, base_class, protected)
        }
        Operation::EditFile { edits } => {
            if edits.is_empty() {
                return base_class;
            }
            let Ok(scope) = workspace_scope(cwd) else {
                return Class::RestrictedEdit;
            };
            let resolved_tmpdir = private_tmpdir(thread_tmpdir);
            edits
                .iter()
                .map(|edit| {
                    classify_write_path_in_scope(
                        cwd,
                        &scope,
                        resolved_tmpdir.as_deref(),
                        &edit.path,
                        base_class,
                        protected,
                    )
                })
                .reduce(stricter_write_class)
                .unwrap_or(base_class)
        }
        Operation::ReadFile { path, .. } => {
            if capture_read {
                return base_class;
            }
            if is_sensitive_read_path(cwd, cwd, thread_tmpdir, path, protected) {
                Class::SensitiveRead
            } else {
                base_class
            }
        }
        Operation::ViewImage { path } => {
            if is_sensitive_read_path(cwd, cwd, thread_tmpdir, path, protected) {
                Class::SensitiveRead
            } else {
                base_class
            }
        }
        Operation::Search(args) => {
            let sensitive = if args.paths.is_empty() {
                resolve_path(cwd).map_or(true, |resolved| {
                    protected.overlaps_sensitive_path(&resolved)
                })
            } else {
                args.paths
                    .iter()
                    .any(|path| is_sensitive_search_path(cwd, thread_tmpdir, path, protected))
            };
            if sensitive {
                Class::SensitiveRead
            } else {
                base_class
            }
        }
        Operation::Host { name, arguments } => {
            effective_host_class(cwd, thread_tmpdir, name, arguments, base_class, protected)
        }
        Operation::Shell { .. } | Operation::SkillUse { .. } | Operation::Compact => base_class,
    }
}

fn classify_target_workspace(
    cwd: &Path,
    target_cwd: &str,
    base_class: Class,
    protected: &ProtectedDirs,
) -> Class {
    let Ok(scope) = workspace_scope(cwd) else {
        return Class::RestrictedEdit;
    };
    let Ok(walk) = resolve_write_path(cwd, target_cwd, &scope, None, protected) else {
        return Class::RestrictedEdit;
    };
    if walk.crossed_sensitive || is_sensitive_or_git_write_target(&walk.resolved, &scope, protected)
    {
        return Class::RestrictedEdit;
    }
    if !path_starts_with_mode(&walk.resolved, &scope.root, false) {
        return Class::External;
    }
    base_class
}

fn effective_host_class(
    cwd: &Path,
    thread_tmpdir: Option<&Path>,
    name: &str,
    arguments: &Value,
    base_class: Class,
    protected: &ProtectedDirs,
) -> Class {
    if name == "share_artifact" {
        return classify_share_artifact(arguments);
    }
    if name == "switch_workspace" {
        let Some(target) = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        else {
            return Class::RestrictedEdit;
        };
        return classify_target_workspace(cwd, target, base_class, protected);
    }
    if name == "warp" && arguments.get("op").and_then(Value::as_str) == Some("spawn") {
        if arguments
            .get("host")
            .and_then(Value::as_str)
            .is_some_and(|host| !host.trim().is_empty())
        {
            return Class::RemoteSpawn;
        }
        if let Some(target) = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
        {
            return classify_target_workspace(cwd, target, base_class, protected);
        }
    }
    if name == "set_thread_instructions"
        && let Some(file) = arguments
            .get("file")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|file| !file.is_empty())
    {
        // Relative instruction files resolve against the enclosing git repo root.
        let base = workspace_root(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        if is_sensitive_read_path(cwd, &base, thread_tmpdir, file, protected) {
            return Class::SensitiveRead;
        }
    }
    if name == "daily"
        && arguments.get("op").and_then(Value::as_str) == Some("attach")
        && let Some(path) = arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
        && is_sensitive_read_path(cwd, cwd, thread_tmpdir, path, protected)
    {
        return Class::SensitiveRead;
    }
    base_class
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::tools::Edit;

    fn protected_for(entries: &[(&str, &Path)]) -> ProtectedDirs {
        let map: HashMap<&str, OsString> = entries
            .iter()
            .map(|(k, v)| (*k, v.as_os_str().to_os_string()))
            .collect();
        ProtectedDirs::from_lookup(|key| map.get(key).cloned())
    }

    #[test]
    fn policy_needs_approval_matrix() {
        let auto = Policy {
            edits: Auto::Auto,
            shell: Auto::Auto,
        };
        let ask_edits = Policy {
            edits: Auto::Ask,
            shell: Auto::Auto,
        };
        let ask_shell = Policy {
            edits: Auto::Auto,
            shell: Auto::Ask,
        };
        let ask_both = Policy {
            edits: Auto::Ask,
            shell: Auto::Ask,
        };

        // RestrictedEdit ALWAYS requires approval, even under Auto/Auto.
        assert!(auto.needs_approval(Class::RestrictedEdit));
        assert!(ask_edits.needs_approval(Class::RestrictedEdit));
        assert!(ask_shell.needs_approval(Class::RestrictedEdit));
        assert!(ask_both.needs_approval(Class::RestrictedEdit));

        // Normal Edit / Shell follow their respective settings.
        assert!(!auto.needs_approval(Class::Edit));
        assert!(ask_edits.needs_approval(Class::Edit));
        assert!(!ask_shell.needs_approval(Class::Edit));
        assert!(!auto.needs_approval(Class::Shell));
        assert!(!ask_edits.needs_approval(Class::Shell));
        assert!(ask_shell.needs_approval(Class::Shell));

        // RemoteSpawn follows shell == Ask.
        assert!(!auto.needs_approval(Class::RemoteSpawn));
        assert!(!ask_edits.needs_approval(Class::RemoteSpawn));
        assert!(ask_shell.needs_approval(Class::RemoteSpawn));
        assert!(ask_both.needs_approval(Class::RemoteSpawn));

        // External and SensitiveRead follow edits == Ask || shell == Ask.
        for class in [Class::External, Class::SensitiveRead] {
            assert!(!auto.needs_approval(class), "{class:?}");
            assert!(ask_edits.needs_approval(class), "{class:?}");
            assert!(ask_shell.needs_approval(class), "{class:?}");
            assert!(ask_both.needs_approval(class), "{class:?}");
        }

        // Read/Record/Result/Ui do not require approval.
        for class in [Class::Read, Class::Record, Class::Result, Class::Ui] {
            assert!(!ask_both.needs_approval(class), "{class:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn write_and_edit_confinement_separates_sensitive_paths_from_ordinary_outside_writes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        let sub = repo.join("crates/app");
        let sibling_wt = dir.path().join("repo-sibling-wt");
        let other_repo = dir.path().join("other-repo");
        let outside = dir.path().join("outside");
        let tmpdir = dir.path().join("thread-tmp");
        let custom_config = dir.path().join("custom-river-pilot-config");
        let custom_data = dir.path().join("custom-river-pilot-data");
        let river_pilot_home = dir.path().join("profile");
        let custom_gnupg = dir.path().join("custom-gnupg");

        fs_err::create_dir_all(repo.join(".git/hooks")).unwrap();
        fs_err::create_dir_all(repo.join(".git/worktrees/sibling")).unwrap();
        fs_err::create_dir_all(&sub).unwrap();
        fs_err::create_dir_all(sibling_wt.join("src")).unwrap();
        fs_err::write(
            sibling_wt.join(".git"),
            format!(
                "gitdir: {}\n",
                repo.join(".git/worktrees/sibling").display()
            ),
        )
        .unwrap();
        fs_err::write(repo.join(".git/worktrees/sibling/commondir"), "../..\n").unwrap();
        fs_err::create_dir_all(other_repo.join(".git/hooks")).unwrap();
        fs_err::create_dir_all(&outside).unwrap();
        fs_err::create_dir_all(&tmpdir).unwrap();
        fs_err::create_dir_all(home.join(".config/river-pilot")).unwrap();
        fs_err::create_dir_all(home.join(".local/share/river-pilot")).unwrap();
        fs_err::create_dir_all(home.join(".local/state/river-pilot")).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::create_dir_all(home.join(".aws")).unwrap();
        fs_err::create_dir_all(home.join(".gnupg")).unwrap();
        fs_err::create_dir_all(&custom_gnupg).unwrap();
        fs_err::create_dir_all(&custom_config).unwrap();
        fs_err::create_dir_all(&custom_data).unwrap();
        fs_err::create_dir_all(&river_pilot_home).unwrap();

        let protected = protected_for(&[
            ("HOME", &home),
            ("GNUPGHOME", &custom_gnupg),
            ("RIVER_PILOT_CONFIG_DIR", &custom_config),
            ("RIVER_PILOT_DATA_DIR", &custom_data),
            ("RIVER_PILOT_HOME", &river_pilot_home),
        ]);

        let auto = Policy {
            edits: Auto::Auto,
            shell: Auto::Auto,
        };
        let ask_edits = Policy {
            edits: Auto::Ask,
            shell: Auto::Auto,
        };
        let ask_shell = Policy {
            edits: Auto::Auto,
            shell: Auto::Ask,
        };

        // In-workspace writes (including sibling dirs under enclosing repo root and new nested dirs)
        // stay normal Class::Edit.
        for ok in [
            "main.rs",
            "new_dir/nested.rs",
            "../other/lib.rs",
            "../../README.md",
            "../../.gitignore",
            "../../.github/workflows/ci.yml",
        ] {
            assert_eq!(
                classify_write_path(&sub, Some(&tmpdir), ok, Class::Edit, &protected),
                Class::Edit,
                "expected in-workspace write to stay normal Edit: {ok}"
            );
        }

        // The thread's own private TMPDIR is scratch space: no approval, even when both
        // edits and shell ask.
        let ask_both = Policy {
            edits: Auto::Ask,
            shell: Auto::Ask,
        };
        let scratch = tmpdir.join("scratch/output.txt");
        assert_eq!(
            classify_write_path(
                &sub,
                Some(&tmpdir),
                scratch.to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::Scratch
        );
        assert!(!ask_both.needs_approval(Class::Scratch));
        // Also in a workspace that holds the TMPDIR, as the home directory does on Windows,
        // where the rest stays an ordinary edit; a workspace inside the TMPDIR is a workspace.
        let holding = tmpdir.parent().unwrap();
        let write_from = |cwd: &Path, path: &Path| {
            let path = path.to_str().unwrap();
            classify_write_path(cwd, Some(&tmpdir), path, Class::Edit, &protected)
        };
        assert_eq!(write_from(holding, &scratch), Class::Scratch);
        assert_eq!(write_from(holding, &holding.join("notes.txt")), Class::Edit);
        let inner = tmpdir.join("clone");
        fs_err::create_dir_all(inner.join(".git")).unwrap();
        assert_eq!(write_from(&inner, &inner.join("main.rs")), Class::Edit);
        let edit_op = |paths: &[&str]| Operation::EditFile {
            edits: paths
                .iter()
                .map(|path| Edit {
                    path: (*path).to_owned(),
                    old: "a".into(),
                    new: "b".into(),
                    replace_all: false,
                })
                .collect(),
        };
        let class_of = |paths: &[&str]| {
            effective_class_with(
                &sub,
                Some(&tmpdir),
                &edit_op(paths),
                Class::Edit,
                false,
                &protected,
            )
        };
        assert_eq!(class_of(&[scratch.to_str().unwrap()]), Class::Scratch);
        // An edit that also touches the workspace waits as an edit, one that also writes
        // elsewhere outside the workspace as an external write.
        assert_eq!(
            class_of(&[scratch.to_str().unwrap(), "main.rs"]),
            Class::Edit
        );
        assert_eq!(
            class_of(&["main.rs", scratch.to_str().unwrap()]),
            Class::Edit
        );
        assert_eq!(
            class_of(&[
                scratch.to_str().unwrap(),
                outside.join("x.txt").to_str().unwrap()
            ]),
            Class::External
        );
        // A shared system temporary root is never the thread's own scratch space.
        for shared in [
            PathBuf::from("/tmp"),
            PathBuf::from("/var/tmp"),
            std::env::temp_dir(),
            PathBuf::from("/"),
        ] {
            let target = shared.join("river-pilot-policy-nonexistent-test/proto.txt");
            assert_eq!(
                classify_write_path(
                    &sub,
                    Some(&shared),
                    target.to_str().unwrap(),
                    Class::Edit,
                    &protected
                ),
                Class::External,
                "{} must not count as a private TMPDIR",
                shared.display()
            );
        }

        // Mundane paths outside the workspace (/tmp, /dev/shm, sibling worktree, other repo,
        // arbitrary outside dir) classify as Class::External: silent under auto/auto,
        // still gated when edits == Ask or shell == Ask.
        let mut ordinary_outside = vec![
            "../../../outside/scratch.txt".to_owned(),
            "new_dir/../../../../outside/scratch.txt".to_owned(),
            outside.join("scratch.txt").to_string_lossy().into_owned(),
            sibling_wt.join("src/lib.rs").to_string_lossy().into_owned(),
            other_repo.join("README.md").to_string_lossy().into_owned(),
            "/tmp/river-pilot-policy-nonexistent-test/proto.txt".to_owned(),
        ];
        if Path::new("/dev/shm").is_dir() {
            ordinary_outside.push("/dev/shm/river-pilot-policy-nonexistent-test/proto.txt".into());
        }
        for path in &ordinary_outside {
            let class = classify_write_path(&sub, Some(&tmpdir), path, Class::Edit, &protected);
            assert_eq!(
                class,
                Class::External,
                "expected ordinary outside-workspace write to classify as External: {path}"
            );
            assert!(!auto.needs_approval(class), "auto/auto must allow {path}");
            assert!(
                ask_edits.needs_approval(class),
                "edits=ask must gate {path}"
            );
            assert!(
                ask_shell.needs_approval(class),
                "shell=ask must gate {path}"
            );
        }

        // `.git/` paths (in current repo, sibling worktree, or another repo) ALWAYS require approval.
        for git_bad in [
            "../../.git/hooks/pre-commit".to_owned(),
            "../../.git/config".to_owned(),
            "../../.git/HEAD".to_owned(),
            "sub/.git/hooks/post-checkout".to_owned(),
            sibling_wt.join(".git").to_string_lossy().into_owned(),
            other_repo
                .join(".git/hooks/pre-commit")
                .to_string_lossy()
                .into_owned(),
        ] {
            let class = classify_write_path(&sub, Some(&tmpdir), &git_bad, Class::Edit, &protected);
            assert_eq!(
                class,
                Class::RestrictedEdit,
                "expected .git write to stay RestrictedEdit: {git_bad}"
            );
            assert!(auto.needs_approval(class));
        }

        // River Pilot config/data/state and credential directories ALWAYS require approval,
        // even under auto/auto and even when cwd is inside them.
        for sensitive_bad in [
            home.join(".config/river-pilot/config.toml"),
            home.join(".local/share/river-pilot/river-pilot.db"),
            home.join(".local/share/ai.river.pilot/compose/draft.json"),
            home.join(".local/share/ai.river.pilot.dev/webview/cookies"),
            home.join(".local/state/river-pilot/daemon.log"),
            home.join("Library/Application Support/ai.river.pilot/config.toml"),
            custom_config.join("config.toml"),
            custom_data.join("store.sqlite"),
            river_pilot_home.join("config/config.toml"),
            home.join(".ssh/authorized_keys"),
            home.join(".aws/credentials"),
            home.join(".gnupg/gpg.conf"),
            custom_gnupg.join("secring.gpg"),
        ] {
            assert_eq!(
                classify_write_path(
                    &sub,
                    Some(&tmpdir),
                    sensitive_bad.to_str().unwrap(),
                    Class::Edit,
                    &protected
                ),
                Class::RestrictedEdit,
                "expected sensitive dir write to stay RestrictedEdit: {}",
                sensitive_bad.display()
            );
            // Even when cwd is inside the sensitive directory itself!
            if sensitive_bad.parent().is_some_and(Path::exists) {
                assert_eq!(
                    classify_write_path(
                        sensitive_bad.parent().unwrap(),
                        None,
                        sensitive_bad.file_name().unwrap().to_str().unwrap(),
                        Class::Edit,
                        &protected
                    ),
                    Class::RestrictedEdit,
                    "expected sensitive dir write to stay RestrictedEdit even when cwd is inside it: {}",
                    sensitive_bad.display()
                );
            }
        }

        // Symlink escapes: ordinary outside targets -> External; sensitive/.git targets -> RestrictedEdit.
        fs_err::write(outside.join("target.txt"), "hi").unwrap();
        std::os::unix::fs::symlink(outside.join("target.txt"), sub.join("link-file")).unwrap();
        std::os::unix::fs::symlink(&outside, sub.join("link-dir")).unwrap();
        std::os::unix::fs::symlink(outside.join("does-not-exist"), sub.join("dangling")).unwrap();
        std::os::unix::fs::symlink(
            repo.join(".git/hooks/post-merge"),
            sub.join("dangling-hook"),
        )
        .unwrap();
        std::os::unix::fs::symlink(home.join(".ssh/authorized_keys"), sub.join("dangling-ssh"))
            .unwrap();
        std::os::unix::fs::symlink(
            home.join(".config/river-pilot/config.toml"),
            sibling_wt.join("link-config"),
        )
        .unwrap();
        for link in [
            "link-file",
            "link-dir/new.txt",
            "link-dir/deep/new.txt",
            "dangling",
        ] {
            assert_eq!(
                classify_write_path(&sub, Some(&tmpdir), link, Class::Edit, &protected),
                Class::External,
                "expected ordinary outside symlink to classify as External: {link}"
            );
        }
        for sensitive_link in [
            "dangling-hook".to_owned(),
            "dangling-ssh".to_owned(),
            sibling_wt
                .join("link-config")
                .to_string_lossy()
                .into_owned(),
        ] {
            assert_eq!(
                classify_write_path(
                    &sub,
                    Some(&tmpdir),
                    &sensitive_link,
                    Class::Edit,
                    &protected
                ),
                Class::RestrictedEdit,
                "expected sensitive symlink to stay RestrictedEdit: {sensitive_link}"
            );
        }

        // Symlink loop fails closed to RestrictedEdit.
        std::os::unix::fs::symlink(sub.join("loop-b"), sub.join("loop-a")).unwrap();
        std::os::unix::fs::symlink(sub.join("loop-a"), sub.join("loop-b")).unwrap();
        assert_eq!(
            classify_write_path(&sub, Some(&tmpdir), "loop-a", Class::Edit, &protected),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(&sub, Some(&tmpdir), "loop-a/child", Class::Edit, &protected),
            Class::RestrictedEdit
        );

        // Multi-edit takes the strictest class across all edits:
        // [in-ws, ordinary outside] -> External; [ordinary outside, .git/config] -> RestrictedEdit.
        let edit_item = |path: &str| Edit {
            path: path.into(),
            old: "a".into(),
            new: "b".into(),
            replace_all: false,
        };
        let mixed_external = Operation::EditFile {
            edits: vec![
                edit_item("main.rs"),
                edit_item(sibling_wt.join("src/lib.rs").to_str().unwrap()),
            ],
        };
        assert_eq!(
            effective_class_with(
                &sub,
                Some(&tmpdir),
                &mixed_external,
                Class::Edit,
                false,
                &protected
            ),
            Class::External
        );
        let mixed_restricted = Operation::EditFile {
            edits: vec![
                edit_item(sibling_wt.join("src/lib.rs").to_str().unwrap()),
                edit_item("../../.git/config"),
            ],
        };
        assert_eq!(
            effective_class_with(
                &sub,
                Some(&tmpdir),
                &mixed_restricted,
                Class::Edit,
                false,
                &protected
            ),
            Class::RestrictedEdit
        );
    }

    #[cfg(unix)]
    #[test]
    fn additional_registered_flavor_dirs_are_restricted_while_managed_worktrees_are_external() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(home.join(".config/custom-flavor")).unwrap();
        fs_err::create_dir_all(home.join(".local/share/custom-flavor/worktrees/wt1")).unwrap();
        fs_err::create_dir_all(home.join(".local/state/custom-flavor")).unwrap();

        let custom_flavor = ProtectedFlavor {
            slug: "custom-flavor",
            dev_slug: "custom-flavor-dev",
            bundle_id: "ai.example.custom",
            dev_bundle_id: "ai.example.custom.dev",
        };
        let protected = ProtectedDirs::from_lookup_with_flavors(
            |key| (key == "HOME").then(|| home.as_os_str().to_os_string()),
            &[DEFAULT_PROTECTED_FLAVOR, custom_flavor],
            true,
        );

        for restricted in [
            home.join(".config/custom-flavor/config.toml"),
            home.join(".local/share/custom-flavor/store.db"),
            home.join(".local/share/ai.example.custom/compose/draft.json"),
            home.join(".local/share/ai.example.custom.dev/outbox.json"),
            home.join(".local/state/custom-flavor/daemon.log"),
            home.join("Library/Application Support/ai.example.custom/config.toml"),
            home.join(".config/river-pilot/config.toml"),
        ] {
            assert_eq!(
                classify_write_path(
                    &repo,
                    None,
                    restricted.to_str().unwrap(),
                    Class::Edit,
                    &protected
                ),
                Class::RestrictedEdit,
                "{}",
                restricted.display()
            );
        }
        // A managed worktree of the custom flavor is an ordinary external workspace checkout.
        let wt1_file = home.join(".local/share/custom-flavor/worktrees/wt1/lib.rs");
        assert_eq!(
            classify_write_path(
                &repo,
                None,
                wt1_file.to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::External
        );
    }

    #[cfg(unix)]
    #[test]
    fn worktree_git_common_dir_and_gitdir_are_protected_even_when_named_without_dot_git() {
        let dir = tempfile::tempdir().unwrap();
        let common = dir.path().join("repo-meta");
        let worktree_meta = common.join("worktrees/wt1");
        let worktree = dir.path().join("wt1");
        fs_err::create_dir_all(common.join("hooks")).unwrap();
        fs_err::create_dir_all(&worktree_meta).unwrap();
        fs_err::create_dir_all(&worktree).unwrap();
        fs_err::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", worktree_meta.display()),
        )
        .unwrap();
        fs_err::write(worktree_meta.join("commondir"), "../..\n").unwrap();

        let protected = ProtectedDirs::default();
        // Writing to `.git` file, worktree gitdir, or common dir hooks all stay RestrictedEdit.
        assert_eq!(
            classify_write_path(&worktree, None, ".git", Class::Edit, &protected),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &worktree,
                None,
                worktree_meta.join("config").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &worktree,
                None,
                common.join("hooks/pre-commit").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        // Even if the worktree lives inside `common`'s parent and a symlink points into `common`
        std::os::unix::fs::symlink(&common, worktree.join("meta-link")).unwrap();
        assert_eq!(
            classify_write_path(
                &worktree,
                None,
                "meta-link/hooks/pre-commit",
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        // Normal file in worktree stays Class::Edit.
        assert_eq!(
            classify_write_path(&worktree, None, "src/lib.rs", Class::Edit, &protected),
            Class::Edit
        );
    }

    #[test]
    fn sensitive_reads_and_remote_warp_spawn_escalate_class() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        let outside = dir.path().join("outside");
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::create_dir_all(home.join(".aws")).unwrap();
        fs_err::create_dir_all(home.join(".gnupg")).unwrap();
        fs_err::create_dir_all(home.join(".config/river-pilot")).unwrap();
        fs_err::create_dir_all(&outside).unwrap();

        let protected = protected_for(&[("HOME", &home)]);

        // In-workspace read stays Class::Read.
        let in_ws = Operation::ReadFile {
            path: "README.md".into(),
            offset: 1,
            byte_offset: None,
            limit: 10,
            max_output: 1000,
        };
        assert_eq!(
            effective_class_with(&repo, None, &in_ws, Class::Read, false, &protected),
            Class::Read
        );

        // Saved capture read stays Class::Read even though it is outside workspace.
        let capture = Operation::ReadFile {
            path: home
                .join(".local/share/river-pilot/captures/t/1.txt")
                .to_string_lossy()
                .into_owned(),
            offset: 1,
            byte_offset: None,
            limit: 10,
            max_output: 1000,
        };
        assert_eq!(
            effective_class_with(&repo, None, &capture, Class::Read, true, &protected),
            Class::Read
        );

        // Out-of-workspace and sensitive reads escalate to Class::SensitiveRead.
        for path in [
            outside.join("secret.txt"),
            home.join(".ssh/id_rsa"),
            home.join(".aws/credentials"),
            home.join(".gnupg/secring.gpg"),
            home.join(".config/river-pilot/config.toml"),
        ] {
            let path = path.to_string_lossy().into_owned();
            let read = Operation::ReadFile {
                path: path.clone(),
                offset: 1,
                byte_offset: None,
                limit: 10,
                max_output: 1000,
            };
            assert_eq!(
                effective_class_with(&repo, None, &read, Class::Read, false, &protected),
                Class::SensitiveRead,
                "read_file {path}"
            );
            let image = Operation::ViewImage { path: path.clone() };
            assert_eq!(
                effective_class_with(&repo, None, &image, Class::Read, false, &protected),
                Class::SensitiveRead,
                "view_image {path}"
            );
            let search = Operation::Search(crate::search::Args {
                query: "secret".into(),
                paths: vec![path.clone()],
                globs: vec![],
                literal: true,
                ignore_case: false,
                context: None,
                max_results: None,
                max_output_chars: None,
                timeout_secs: None,
            });
            assert_eq!(
                effective_class_with(&repo, None, &search, Class::Read, false, &protected),
                Class::SensitiveRead,
                "search {path}"
            );
            let set_instr = Operation::Host {
                name: "set_thread_instructions".into(),
                arguments: json!({"previous": "", "file": path}),
            };
            assert_eq!(
                effective_class_with(&repo, None, &set_instr, Class::Record, false, &protected),
                Class::SensitiveRead,
                "set_thread_instructions {path}"
            );
        }

        // In-workspace set_thread_instructions(file=...) stays Class::Record.
        let local_instr = Operation::Host {
            name: "set_thread_instructions".into(),
            arguments: json!({"previous": "", "file": "roles/captain.md"}),
        };
        assert_eq!(
            effective_class_with(&repo, None, &local_instr, Class::Record, false, &protected),
            Class::Record
        );

        // Remote warp spawn escalates to Class::RemoteSpawn; local spawn stays Class::Record.
        let remote_spawn = Operation::Host {
            name: "warp".into(),
            arguments: json!({"op": "spawn", "title": "t", "prompt": "p", "host": "other-box"}),
        };
        assert_eq!(
            effective_class_with(&repo, None, &remote_spawn, Class::Record, false, &protected),
            Class::RemoteSpawn
        );
        for local_args in [
            json!({"op": "spawn", "title": "t", "prompt": "p"}),
            json!({"op": "spawn", "title": "t", "prompt": "p", "host": ""}),
            json!({"op": "list"}),
        ] {
            let local_warp = Operation::Host {
                name: "warp".into(),
                arguments: local_args,
            };
            assert_eq!(
                effective_class_with(&repo, None, &local_warp, Class::Record, false, &protected),
                Class::Record
            );
        }
    }

    #[test]
    fn managed_worktree_allows_in_worktree_ops_but_blocks_siblings_parent_and_git() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let data = home.join(".local/share/river-pilot");
        let worktrees = data.join("worktrees");
        let wt1 = worktrees.join("project-wt1");
        let wt2 = worktrees.join("project-wt2");
        let main_git = dir.path().join("main/.git");
        let wt1_git = main_git.join("worktrees/wt1");
        fs_err::create_dir_all(main_git.join("hooks")).unwrap();
        fs_err::create_dir_all(&wt1_git).unwrap();
        fs_err::create_dir_all(wt1.join("src")).unwrap();
        fs_err::create_dir_all(wt2.join("src")).unwrap();
        fs_err::write(wt1.join(".git"), format!("gitdir: {}\n", wt1_git.display())).unwrap();
        fs_err::write(wt1_git.join("commondir"), "../..\n").unwrap();
        fs_err::write(data.join("river-pilot.db"), "db").unwrap();

        let protected = protected_for(&[("HOME", &home)]);

        // In-worktree writes, reads, searches, and instructions work normally.
        assert_eq!(
            classify_write_path(&wt1, None, "src/lib.rs", Class::Edit, &protected),
            Class::Edit
        );
        assert!(!is_sensitive_read_path(
            &wt1,
            &wt1,
            None,
            "src/lib.rs",
            &protected
        ));
        assert!(!is_sensitive_search_path(&wt1, None, ".", &protected));
        assert!(!protected.overlaps_sensitive_path(&resolve_path(&wt1).unwrap()));

        // Sibling managed worktree (absolute or relative via `../wt2/...`) classifies as External
        // (allowed under auto/auto, gated under edits=Ask or shell=Ask).
        assert_eq!(
            classify_write_path(
                &wt1,
                None,
                wt2.join("src/lib.rs").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::External
        );
        assert_eq!(
            classify_write_path(
                &wt1,
                None,
                "../project-wt2/src/lib.rs",
                Class::Edit,
                &protected
            ),
            Class::External
        );
        assert!(is_sensitive_read_path(
            &wt1,
            &wt1,
            None,
            wt2.join("src/lib.rs").to_str().unwrap(),
            &protected
        ));
        // Managed worktrees root itself, parent river-pilot data dir, traversals through the
        // parent data dir, and .git/commondir stay RestrictedEdit.
        assert_eq!(
            classify_write_path(
                &wt1,
                None,
                worktrees.to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(&wt1, None, "..", Class::Edit, &protected),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &wt1,
                None,
                "../../other/../worktrees/project-wt1/ok.txt",
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert!(protected.is_river_pilot_path(&resolve_path(&worktrees).unwrap()));
        assert!(protected.is_sensitive_path(&resolve_path(&data.join("river-pilot.db")).unwrap()));
        assert_eq!(
            classify_write_path(
                &wt1,
                None,
                data.join("river-pilot.db").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(&wt1, None, ".git", Class::Edit, &protected),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &wt1,
                None,
                main_git.join("hooks/pre-commit").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
    }

    #[test]
    fn case_insensitive_git_and_protected_dir_matching() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        fs_err::create_dir_all(repo.join(".git/hooks")).unwrap();
        fs_err::create_dir_all(home.join(".config/river-pilot")).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();

        let protected = protected_for(&[("HOME", &home)]);

        // `.GIT/hooks/pre-commit` is caught on every OS (even case-sensitive Linux).
        assert_eq!(
            classify_write_path(
                &repo,
                None,
                ".GIT/hooks/pre-commit",
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert!(is_git_path(Path::new("/repo/.Git/config"), &[]));

        // Case-insensitive deny mode (as on macOS APFS / Windows) catches `.CONFIG/river-pilot/new.toml`
        // and `.SSH/authorized_keys` as well as custom gitdirs in alternate casing.
        let resolved_home = resolve_path(&home).unwrap();
        assert!(
            protected.is_river_pilot_path_mode(
                &resolved_home.join(".CONFIG/river-pilot/new.toml"),
                true
            )
        );
        assert!(
            protected
                .is_sensitive_path_mode(&resolved_home.join(".CONFIG/river-pilot/new.toml"), true)
        );
        assert!(
            protected.is_sensitive_path_mode(&resolved_home.join(".SSH/authorized_keys"), true)
        );
        assert!(is_git_path_mode(
            Path::new("/Custom/GitMeta/hooks/pre-commit"),
            &[PathBuf::from("/custom/gitmeta")],
            true
        ));
        // Alternate-cased managed worktrees root stays restricted, while paths strictly inside
        // it remain excluded from River Pilot data protection under case-insensitive matching.
        let upper_worktrees = resolved_home.join(".local/share/river-pilot/WORKTREES");
        assert!(protected.is_managed_worktree_root_mode(&upper_worktrees, true));
        assert!(protected.is_river_pilot_path_mode(&upper_worktrees, true));
        assert!(!protected.is_river_pilot_path_mode(&upper_worktrees.join("wt1/lib.rs"), true));
    }

    #[test]
    fn switch_workspace_and_local_warp_spawn_cwd_are_gated() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        let sub = repo.join("crates/x");
        let other = dir.path().join("other");
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(&sub).unwrap();
        fs_err::create_dir_all(&other).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::create_dir_all(home.join(".config/river-pilot")).unwrap();

        let protected = protected_for(&[("HOME", &home)]);

        // switch_workspace: inside repo stays Class::Ui, outside repo -> External, sensitive/.git/empty -> RestrictedEdit.
        let sw = |cwd: Value| Operation::Host {
            name: "switch_workspace".into(),
            arguments: json!({"cwd": cwd}),
        };
        assert_eq!(
            effective_class_with(&repo, None, &sw(json!(sub)), Class::Ui, false, &protected),
            Class::Ui
        );
        assert_eq!(
            effective_class_with(&repo, None, &sw(json!(other)), Class::Ui, false, &protected),
            Class::External
        );
        assert_eq!(
            effective_class_with(&repo, None, &sw(json!(home)), Class::Ui, false, &protected),
            Class::External
        );
        for restricted in [
            json!(""),
            json!("   "),
            json!(home.join(".ssh")),
            json!(home.join(".config/river-pilot")),
            json!(repo.join(".git")),
        ] {
            assert_eq!(
                effective_class_with(
                    &repo,
                    None,
                    &sw(restricted.clone()),
                    Class::Ui,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "switch_workspace {restricted}"
            );
        }

        // Local warp(op="spawn", cwd=...): same confinement.
        let spawn_cwd = |cwd: Value| Operation::Host {
            name: "warp".into(),
            arguments: json!({"op": "spawn", "title": "t", "prompt": "p", "cwd": cwd}),
        };
        assert_eq!(
            effective_class_with(
                &repo,
                None,
                &spawn_cwd(json!(sub)),
                Class::Record,
                false,
                &protected
            ),
            Class::Record
        );
        assert_eq!(
            effective_class_with(
                &repo,
                None,
                &spawn_cwd(json!(other)),
                Class::Record,
                false,
                &protected
            ),
            Class::External
        );
        for restricted in [
            json!(home.join(".ssh")),
            json!(home.join(".config/river-pilot")),
            json!(repo.join(".git")),
        ] {
            assert_eq!(
                effective_class_with(
                    &repo,
                    None,
                    &spawn_cwd(restricted.clone()),
                    Class::Record,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "warp spawn {restricted}"
            );
        }
    }

    #[test]
    fn whitespace_trimmed_instructions_file_daily_attach_search_overlap_and_credential_writes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        let outside = dir.path().join("outside");
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(&outside).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::create_dir_all(home.join(".aws")).unwrap();
        fs_err::create_dir_all(home.join(".gnupg")).unwrap();

        let protected = protected_for(&[("HOME", &home)]);

        // Whitespace-padded absolute path in set_thread_instructions(file=...) cannot bypass check.
        let padded_instr = Operation::Host {
            name: "set_thread_instructions".into(),
            arguments: json!({"previous": "", "file": " /etc/passwd"}),
        };
        assert_eq!(
            effective_class_with(&repo, None, &padded_instr, Class::Record, false, &protected),
            Class::SensitiveRead
        );

        // daily(op="attach", path=...) outside workspace or sensitive escalates to SensitiveRead.
        let daily_out = Operation::Host {
            name: "daily".into(),
            arguments: json!({"op": "attach", "page": "p", "path": format!(" {}", outside.join("a.txt").display())}),
        };
        assert_eq!(
            effective_class_with(&repo, None, &daily_out, Class::Ui, false, &protected),
            Class::SensitiveRead
        );
        let daily_in = Operation::Host {
            name: "daily".into(),
            arguments: json!({"op": "attach", "page": "p", "path": "chart.png"}),
        };
        assert_eq!(
            effective_class_with(&repo, None, &daily_in, Class::Ui, false, &protected),
            Class::Ui
        );

        // Writes to ~/.ssh, ~/.aws, ~/.gnupg ALWAYS require approval even when cwd is $HOME.
        for cred in [
            ".ssh/authorized_keys",
            ".aws/credentials",
            ".gnupg/gpg.conf",
        ] {
            assert_eq!(
                classify_write_path(&home, None, cred, Class::Edit, &protected),
                Class::RestrictedEdit,
                "credential write must stay RestrictedEdit even from $HOME: {cred}"
            );
        }

        // Recursive search rooted at $HOME (empty paths or ".") overlaps sensitive dirs.
        for paths in [vec![], vec![".".to_owned()]] {
            let search = Operation::Search(crate::search::Args {
                query: "KEY".into(),
                paths,
                globs: vec![],
                literal: true,
                ignore_case: false,
                context: None,
                max_results: None,
                max_output_chars: None,
                timeout_secs: None,
            });
            assert_eq!(
                effective_class_with(&home, None, &search, Class::Read, false, &protected),
                Class::SensitiveRead
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn intermediate_parent_traversals_dangling_symlink_dag_and_symlinked_dot_git_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        let protected = protected_for(&[("HOME", &home)]);

        // Intermediate `..` stepping outside workspace escalates to External; stepping through
        // `.git` or sensitive dirs stays RestrictedEdit even when the normalized target lands
        // back inside the repo or on an ordinary outside path.
        assert_eq!(
            classify_write_path(
                &repo,
                None,
                "../outside_dir/../repo/ok.txt",
                Class::Edit,
                &protected
            ),
            Class::External
        );
        assert_eq!(
            classify_write_path(&repo, None, ".git/../ok.txt", Class::Edit, &protected),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &repo,
                None,
                ".git/newdir/../../ok.txt",
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &repo,
                None,
                home.join(".ssh/../outside.txt").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        // Normal in-repo `..` stays Class::Edit.
        assert_eq!(
            classify_write_path(&repo, None, "sub/../ok.txt", Class::Edit, &protected),
            Class::Edit
        );

        // Broken `cwd` (symlink loop) fails closed to RestrictedEdit for both write_file and edit_file.
        let loop_cwd_a = dir.path().join("cwd-loop-a");
        let loop_cwd_b = dir.path().join("cwd-loop-b");
        std::os::unix::fs::symlink(&loop_cwd_b, &loop_cwd_a).unwrap();
        std::os::unix::fs::symlink(&loop_cwd_a, &loop_cwd_b).unwrap();
        assert_eq!(
            classify_write_path(&loop_cwd_a, None, "ok.txt", Class::Edit, &protected),
            Class::RestrictedEdit
        );
        let edit_op = Operation::EditFile {
            edits: vec![Edit {
                path: "ok.txt".into(),
                old: "a".into(),
                new: "b".into(),
                replace_all: false,
            }],
        };
        assert_eq!(
            effective_class_with(&loop_cwd_a, None, &edit_op, Class::Edit, false, &protected),
            Class::RestrictedEdit
        );

        // Exponential dangling symlink DAG (`d0 -> d1/../d1`, `d1 -> d2/../d2`, ...) hits
        // POSIX ELOOP bound instead of exploding and fails closed to RestrictedEdit.
        let dag = dir.path().join("dag");
        fs_err::create_dir_all(&dag).unwrap();
        for i in 0..10 {
            std::os::unix::fs::symlink(
                format!("d{}/../d{}", i + 1, i + 1),
                dag.join(format!("d{i}")),
            )
            .unwrap();
        }
        let err = resolve_path(&dag.join("d0")).unwrap_err();
        assert!(
            err.to_string()
                .contains("too many levels of symbolic links"),
            "{err}"
        );
        assert_eq!(
            classify_write_path(&dag, None, "d0", Class::Edit, &protected),
            Class::RestrictedEdit
        );

        // Nit #13: symlinked `.git` file is still parsed for `gitdir:` and `commondir`.
        let common = dir.path().join("wt-common");
        let wt_meta = common.join("worktrees/w");
        let wt = dir.path().join("wt-symlink");
        fs_err::create_dir_all(common.join("hooks")).unwrap();
        fs_err::create_dir_all(&wt_meta).unwrap();
        fs_err::create_dir_all(&wt).unwrap();
        let real_dot_git = dir.path().join("dot-git-file");
        fs_err::write(&real_dot_git, format!("gitdir: {}\n", wt_meta.display())).unwrap();
        fs_err::write(wt_meta.join("commondir"), "../..\n").unwrap();
        std::os::unix::fs::symlink(&real_dot_git, wt.join(".git")).unwrap();
        let scope = workspace_scope(&wt).unwrap();
        let resolved_common = resolve_path(&common).unwrap();
        assert!(
            scope.git_dirs.contains(&resolved_common),
            "symlinked .git file should populate commondir: {:?}",
            scope.git_dirs
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_sensitive_config_and_credential_files_stay_restricted_for_write_and_edit() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        let dotfiles = dir.path().join("dotfiles");
        let external_data = dir.path().join("external-data");

        fs_err::create_dir_all(repo.join(".git/hooks")).unwrap();
        fs_err::create_dir_all(home.join(".config/river-pilot")).unwrap();
        fs_err::create_dir_all(home.join(".local/share")).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::create_dir_all(home.join(".gnupg")).unwrap();
        fs_err::create_dir_all(&dotfiles).unwrap();
        fs_err::create_dir_all(dotfiles.join("gpg-keys")).unwrap();
        fs_err::create_dir_all(dotfiles.join("git-hooks")).unwrap();
        fs_err::create_dir_all(external_data.join("worktrees/wt1/src")).unwrap();

        // Dotfile-managed symlinks inside sensitive directories (existing files, directories,
        // and dangling targets) and inside `.git/`.
        let pilot_toml = dotfiles.join("pilot.toml");
        let dangling_pilot_toml = dotfiles.join("dangling.toml");
        let ssh_config = dotfiles.join("ssh_config");
        let dangling_ssh_keys = dotfiles.join("dangling_keys");
        let gpg_keys_dir = dotfiles.join("gpg-keys");
        let other_dotfile = dotfiles.join("vimrc");
        let git_cfg_target = dotfiles.join("git_config");
        let git_hooks_dir = dotfiles.join("git-hooks");
        let git_dangling_hook = dotfiles.join("dangling_hook");
        fs_err::write(&pilot_toml, "[policy]\nedits = \"ask\"\n").unwrap();
        fs_err::write(&ssh_config, "Host *\n").unwrap();
        fs_err::write(&other_dotfile, "set number\n").unwrap();
        fs_err::write(&git_cfg_target, "[core]\n").unwrap();
        fs_err::write(external_data.join("river-pilot.db"), "db").unwrap();

        let config_link = home.join(".config/river-pilot/config.toml");
        let dangling_config_link = home.join(".config/river-pilot/new.toml");
        let ssh_link = home.join(".ssh/config");
        let dangling_ssh_link = home.join(".ssh/authorized_keys");
        let gpg_dir_link = home.join(".gnupg/private-keys-v1.d");
        let repo_chained_link = repo.join("chain-config");
        let git_config_link = repo.join(".git/config");
        let git_hooks_link = repo.join(".git/hooks-ext");
        let git_hook_file_link = repo.join(".git/hooks/post-commit");
        std::os::unix::fs::symlink(&pilot_toml, &config_link).unwrap();
        std::os::unix::fs::symlink(&dangling_pilot_toml, &dangling_config_link).unwrap();
        std::os::unix::fs::symlink(&ssh_config, &ssh_link).unwrap();
        std::os::unix::fs::symlink(&dangling_ssh_keys, &dangling_ssh_link).unwrap();
        std::os::unix::fs::symlink(&gpg_keys_dir, &gpg_dir_link).unwrap();
        std::os::unix::fs::symlink(&config_link, &repo_chained_link).unwrap();
        std::os::unix::fs::symlink(&git_cfg_target, &git_config_link).unwrap();
        std::os::unix::fs::symlink(&git_hooks_dir, &git_hooks_link).unwrap();
        std::os::unix::fs::symlink(&git_dangling_hook, &git_hook_file_link).unwrap();
        // Symlinked data root (`~/.local/share/river-pilot -> external-data`).
        std::os::unix::fs::symlink(&external_data, home.join(".local/share/river-pilot")).unwrap();

        let protected = protected_for(&[("HOME", &home)]);
        let write_op = |p: &Path| Operation::WriteFile {
            path: p.to_string_lossy().into_owned(),
            content: "x".into(),
        };
        let edit_op = |p: &Path| Operation::EditFile {
            edits: vec![Edit {
                path: p.to_string_lossy().into_owned(),
                old: "a".into(),
                new: "b".into(),
                replace_all: false,
            }],
        };

        // Writes and edits through the sensitive symlink paths, chained symlinks, dangling
        // config/SSH symlinks, symlinked `.git` entries, AND direct writes to their target files
        // and target directories all stay RestrictedEdit.
        for restricted in [
            &config_link,
            &pilot_toml,
            &dangling_config_link,
            &dangling_pilot_toml,
            &ssh_link,
            &ssh_config,
            &dangling_ssh_link,
            &dangling_ssh_keys,
            &gpg_dir_link.join("key.grip"),
            &gpg_keys_dir.join("key.grip"),
            &repo_chained_link,
            &git_config_link,
            &git_cfg_target,
            &git_hooks_link.join("pre-commit"),
            &git_hooks_dir.join("pre-commit"),
            &git_hook_file_link,
            &git_dangling_hook,
            &home.join(".local/share/river-pilot/river-pilot.db"),
            &external_data.join("river-pilot.db"),
        ] {
            assert_eq!(
                effective_class_with(
                    &repo,
                    None,
                    &write_op(restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "write_file must stay RestrictedEdit for {}",
                restricted.display()
            );
            assert_eq!(
                effective_class_with(
                    &repo,
                    None,
                    &edit_op(restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "edit_file must stay RestrictedEdit for {}",
                restricted.display()
            );
        }

        // Unrelated dotfiles in the same folder and managed worktrees inside a symlinked data
        // root stay ordinary Class::External (no prompt under auto/auto).
        for external in [
            &other_dotfile,
            &home.join(".local/share/river-pilot/worktrees/wt1/src/lib.rs"),
            &external_data.join("worktrees/wt1/src/lib.rs"),
        ] {
            assert_eq!(
                effective_class_with(
                    &repo,
                    None,
                    &write_op(external),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::External,
                "expected ordinary external write for {}",
                external.display()
            );
            assert_eq!(
                effective_class_with(
                    &repo,
                    None,
                    &edit_op(external),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::External,
                "expected ordinary external edit for {}",
                external.display()
            );
        }
    }

    #[test]
    fn external_non_dot_git_metadata_of_other_repositories_stays_restricted() {
        let dir = tempfile::tempdir().unwrap();
        let caller_repo = dir.path().join("caller-repo");
        fs_err::create_dir_all(caller_repo.join(".git")).unwrap();

        // 1. Separate worktree metadata tree with no `.git` component in its path,
        //    exercised from an unrelated `caller_repo`.
        let common = dir.path().join("data/repo-meta");
        let wt_meta = common.join("worktrees/wt1");
        let other_wt = dir.path().join("other-wt");
        fs_err::create_dir_all(common.join("hooks")).unwrap();
        fs_err::create_dir_all(&wt_meta).unwrap();
        fs_err::create_dir_all(other_wt.join("src")).unwrap();
        fs_err::write(
            other_wt.join(".git"),
            format!("gitdir: {}\n", wt_meta.display()),
        )
        .unwrap();
        fs_err::write(wt_meta.join("commondir"), "../..\n").unwrap();
        fs_err::write(
            common.join("config"),
            "[core]\n\trepositoryformatversion = 0\n",
        )
        .unwrap();

        // 2. Standard bare repository / separate gitdir (named `project.git`, not `.git`).
        let bare = dir.path().join("srv/project.git");
        fs_err::create_dir_all(bare.join("objects")).unwrap();
        fs_err::create_dir_all(bare.join("refs")).unwrap();
        fs_err::create_dir_all(bare.join("hooks")).unwrap();
        fs_err::write(bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs_err::write(bare.join("config"), "[core]\n\tbare = true\n").unwrap();

        // 3. Separate gitdir with `[core]` config + `hooks/` (no `HEAD` or `worktrees/`).
        let cfg_only = dir.path().join("data/cfg-meta");
        fs_err::create_dir_all(cfg_only.join("hooks")).unwrap();
        fs_err::write(cfg_only.join("config"), "[core]\n\tfilemode = true\n").unwrap();

        let protected = ProtectedDirs::default();
        let write_op = |p: &Path| Operation::WriteFile {
            path: p.to_string_lossy().into_owned(),
            content: "x".into(),
        };
        let edit_op = |p: &Path| Operation::EditFile {
            edits: vec![Edit {
                path: p.to_string_lossy().into_owned(),
                old: "a".into(),
                new: "b".into(),
                replace_all: false,
            }],
        };

        for restricted in [
            common.join("config"),
            common.join("hooks/pre-commit"),
            wt_meta.join("config"),
            wt_meta.join("HEAD"),
            bare.join("config"),
            bare.join("hooks/post-receive"),
            bare.join("HEAD"),
            cfg_only.join("config"),
            cfg_only.join("hooks/pre-commit"),
            other_wt.join(".git"),
        ] {
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &write_op(&restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "external git metadata write must stay RestrictedEdit: {}",
                restricted.display()
            );
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &edit_op(&restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "external git metadata edit must stay RestrictedEdit: {}",
                restricted.display()
            );
        }

        // `switch_workspace` into external non-`.git` metadata also stays RestrictedEdit.
        let sw_meta = Operation::Host {
            name: "switch_workspace".into(),
            arguments: json!({"cwd": common}),
        };
        assert_eq!(
            effective_class_with(&caller_repo, None, &sw_meta, Class::Ui, false, &protected),
            Class::RestrictedEdit
        );

        // Ordinary source files inside `other_wt` remain Class::External (not falsely flagged).
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                other_wt.join("src/lib.rs").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::External
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_ascii_config_objects_refs_and_relative_symlink_roots_do_not_false_positive_or_panic() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");

        // 1. Ordinary directory with `objects/` + `refs/` + `hooks/` + a non-git `config`
        //    containing multi-byte UTF-8 crossing byte offset 5 must NOT panic or false-positive.
        let project = dir.path().join("normal-project");
        fs_err::create_dir_all(project.join(".git")).unwrap();
        fs_err::create_dir_all(project.join("objects")).unwrap();
        fs_err::create_dir_all(project.join("refs")).unwrap();
        fs_err::create_dir_all(project.join("hooks")).unwrap();
        fs_err::create_dir_all(project.join("src")).unwrap();
        fs_err::write(
            project.join("config"),
            "# комментарий\n──abcde\nkey = value\n",
        )
        .unwrap();

        let outside_objects_refs = dir.path().join("outside-app");
        fs_err::create_dir_all(outside_objects_refs.join("objects")).unwrap();
        fs_err::create_dir_all(outside_objects_refs.join("refs")).unwrap();
        fs_err::create_dir_all(outside_objects_refs.join("hooks")).unwrap();
        fs_err::write(
            outside_objects_refs.join("config"),
            "# комментарий\n──abcde\n",
        )
        .unwrap();

        let protected_plain = ProtectedDirs::default();
        assert_eq!(
            classify_write_path(&project, None, "src/lib.rs", Class::Edit, &protected_plain),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &project,
                None,
                outside_objects_refs.join("app.rs").to_str().unwrap(),
                Class::Edit,
                &protected_plain
            ),
            Class::External
        );

        // 2. Workspace opened through a relative `..` symlink (`links/repo -> ../actual/repo`)
        //    keeps normal in-workspace writes at Class::Edit (not escalated to External).
        let actual_repo = dir.path().join("actual/repo");
        let links_dir = dir.path().join("links");
        let linked_repo = links_dir.join("repo");
        fs_err::create_dir_all(actual_repo.join(".git")).unwrap();
        fs_err::create_dir_all(actual_repo.join("src")).unwrap();
        fs_err::create_dir_all(&links_dir).unwrap();
        std::os::unix::fs::symlink("../actual/repo", &linked_repo).unwrap();

        assert_eq!(
            classify_write_path(
                &linked_repo,
                None,
                "src/main.rs",
                Class::Edit,
                &protected_plain
            ),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &linked_repo,
                None,
                linked_repo.join("src/main.rs").to_str().unwrap(),
                Class::Edit,
                &protected_plain
            ),
            Class::Edit
        );

        // 3. Relative `..` symlink for `managed_worktrees` (`~/.local/share/river-pilot/worktrees
        //    -> ../my-worktrees`) and symlinked `RIVER_PILOT_HOME` (`rp-link -> external-home`,
        //    where managed worktrees live 2 levels below at `data/worktrees`).
        let rp_data = home.join(".local/share/river-pilot");
        let my_worktrees = home.join(".local/share/my-worktrees");
        let wt1 = my_worktrees.join("wt1");
        let external_rp_home = dir.path().join("external-rp-home");
        let rp_home_link = home.join("rp-home-link");
        fs_err::create_dir_all(&rp_data).unwrap();
        fs_err::create_dir_all(wt1.join("src")).unwrap();
        fs_err::create_dir_all(external_rp_home.join("data/worktrees/wt2/src")).unwrap();
        std::os::unix::fs::symlink("../my-worktrees", rp_data.join("worktrees")).unwrap();
        std::os::unix::fs::symlink(&external_rp_home, &rp_home_link).unwrap();

        let protected = protected_for(&[("HOME", &home), ("RIVER_PILOT_HOME", &rp_home_link)]);

        assert_eq!(
            classify_write_path(
                &project,
                None,
                rp_data.join("worktrees/wt1/src/lib.rs").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::External
        );
        assert_eq!(
            classify_write_path(&wt1, None, "src/lib.rs", Class::Edit, &protected),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &project,
                None,
                rp_home_link
                    .join("data/worktrees/wt2/src/lib.rs")
                    .to_str()
                    .unwrap(),
                Class::Edit,
                &protected
            ),
            Class::External
        );
        // Non-worktree files inside the symlinked `RIVER_PILOT_HOME` stay RestrictedEdit.
        assert_eq!(
            classify_write_path(
                &project,
                None,
                rp_home_link.join("config.toml").to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
    }

    #[cfg(unix)]
    #[test]
    fn managed_worktree_credential_symlinks_profile_config_symlinks_and_bounded_git_probes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let caller_repo = dir.path().join("caller-repo");
        let profile = dir.path().join("profile");
        let dotfiles = dir.path().join("dotfiles");
        let managed_dotfiles_wt = home.join(".local/share/river-pilot/worktrees/dotfiles");
        let inst_config = home.join(".local/share/river-pilot-instances/copy1/config");

        fs_err::create_dir_all(caller_repo.join(".git")).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::create_dir_all(home.join(".config/river-pilot")).unwrap();
        fs_err::create_dir_all(managed_dotfiles_wt.join(".git")).unwrap();
        fs_err::create_dir_all(profile.join("config/api-keys")).unwrap();
        fs_err::create_dir_all(&inst_config).unwrap();
        fs_err::create_dir_all(&dotfiles).unwrap();

        // 1. Credential and config symlinks pointing INTO a managed worktree checkout:
        //    the linked files stay RestrictedEdit while sibling files in that worktree stay normal.
        let wt_ssh_config = managed_dotfiles_wt.join("ssh_config");
        let wt_pilot_toml = managed_dotfiles_wt.join("pilot.toml");
        let wt_readme = managed_dotfiles_wt.join("README.md");
        fs_err::write(&wt_ssh_config, "Host *\n").unwrap();
        fs_err::write(&wt_pilot_toml, "[policy]\nedits = \"ask\"\n").unwrap();
        fs_err::write(&wt_readme, "# dotfiles\n").unwrap();
        std::os::unix::fs::symlink(&wt_ssh_config, home.join(".ssh/config")).unwrap();
        std::os::unix::fs::symlink(&wt_pilot_toml, home.join(".config/river-pilot/config.toml"))
            .unwrap();

        // 2. Nested profile config/api-key symlinks under `RIVER_PILOT_HOME` and `-instances`:
        let profile_pilot_target = dotfiles.join("profile_pilot.toml");
        let profile_api_key_target = dotfiles.join("openai.key");
        let inst_pilot_target = dotfiles.join("inst_pilot.toml");
        fs_err::write(&profile_pilot_target, "[policy]\n").unwrap();
        fs_err::write(&profile_api_key_target, "sk-test\n").unwrap();
        fs_err::write(&inst_pilot_target, "[policy]\n").unwrap();
        std::os::unix::fs::symlink(&profile_pilot_target, profile.join("config/config.toml"))
            .unwrap();
        std::os::unix::fs::symlink(
            &profile_api_key_target,
            profile.join("config/api-keys/openai"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&inst_pilot_target, inst_config.join("config.toml")).unwrap();

        let protected = protected_for(&[("HOME", &home), ("RIVER_PILOT_HOME", &profile)]);
        let write_op = |p: &Path| Operation::WriteFile {
            path: p.to_string_lossy().into_owned(),
            content: "x".into(),
        };
        let edit_op = |p: &Path| Operation::EditFile {
            edits: vec![Edit {
                path: p.to_string_lossy().into_owned(),
                old: "a".into(),
                new: "b".into(),
                replace_all: false,
            }],
        };

        for restricted in [
            &wt_ssh_config,
            &wt_pilot_toml,
            &profile_pilot_target,
            &profile_api_key_target,
            &inst_pilot_target,
        ] {
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &write_op(restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "write_file must stay RestrictedEdit for {}",
                restricted.display()
            );
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &edit_op(restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "edit_file must stay RestrictedEdit for {}",
                restricted.display()
            );
        }
        // Even when cwd IS the managed dotfiles worktree, the linked SSH/config targets stay
        // RestrictedEdit while ordinary sibling files in the worktree stay Class::Edit.
        assert_eq!(
            classify_write_path(
                &managed_dotfiles_wt,
                None,
                "ssh_config",
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &managed_dotfiles_wt,
                None,
                "pilot.toml",
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &managed_dotfiles_wt,
                None,
                "README.md",
                Class::Edit,
                &protected
            ),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                wt_readme.to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::External
        );

        // 3. Oversized newline-free `HEAD`, `commondir`, and `config` files in an ordinary
        //    directory stay bounded in memory and do not misclassify ordinary writes.
        let huge_dir = dir.path().join("huge-probes");
        fs_err::create_dir_all(huge_dir.join(".git")).unwrap();
        fs_err::create_dir_all(huge_dir.join("hooks")).unwrap();
        fs_err::create_dir_all(huge_dir.join("src")).unwrap();
        let oversized_no_newline = "a".repeat((MAX_FIRST_LINE_BYTES as usize) + 1024);
        fs_err::write(huge_dir.join("HEAD"), &oversized_no_newline).unwrap();
        fs_err::write(huge_dir.join("commondir"), &oversized_no_newline).unwrap();
        let mut oversized_config = "x".repeat((MAX_GIT_CONFIG_SNIFF_BYTES as usize) + 1024);
        oversized_config.push_str("\n[core]\n");
        fs_err::write(huge_dir.join("config"), &oversized_config).unwrap();

        assert!(first_line(&huge_dir.join("HEAD")).is_none());
        assert!(first_line(&huge_dir.join("commondir")).is_none());
        assert!(!is_git_config_file(&huge_dir.join("config")));
        assert_eq!(
            classify_write_path(&huge_dir, None, "src/lib.rs", Class::Edit, &protected),
            Class::Edit
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_large_repository_keeps_its_git_scan_complete_and_its_ref_symlinks_protected() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let outside = dir.path().join("outside");
        let refs = repo.join(".git/refs");
        fs_err::create_dir_all(refs.join("tags")).unwrap();
        fs_err::create_dir_all(&outside).unwrap();
        // More loose refs and linked worktrees than the scan used to stop at (16,384
        // entries, 2,048 directories), as a busy repository with many worktrees has.
        for i in 0..20_000 {
            fs_err::write(refs.join(format!("tags/t{i}")), "0\n").unwrap();
        }
        for i in 0..2_100 {
            fs_err::create_dir_all(repo.join(format!(".git/worktrees/wt{i}"))).unwrap();
        }
        // A ref that is a symlink still protects where it points.
        let ref_target = outside.join("ref-target");
        fs_err::write(&ref_target, "0\n").unwrap();
        fs_err::create_dir_all(refs.join("heads")).unwrap();
        std::os::unix::fs::symlink(&ref_target, refs.join("heads/main")).unwrap();

        assert!(!workspace_scope(&repo).unwrap().git_scan_incomplete);
        let plain = ProtectedDirs::default();
        assert_eq!(
            classify_write_path(
                &repo,
                None,
                outside.join("note.txt").to_str().unwrap(),
                Class::Edit,
                &plain
            ),
            Class::External
        );
        assert_eq!(
            classify_write_path(
                &repo,
                None,
                ref_target.to_str().unwrap(),
                Class::Edit,
                &plain
            ),
            Class::RestrictedEdit
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_root_in_managed_worktree_nested_credential_symlinks_and_incomplete_scan() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let caller_repo = dir.path().join("caller-repo");
        let dotfiles = dir.path().join("dotfiles");
        let managed_dotfiles_wt = home.join(".local/share/river-pilot/worktrees/dotfiles");
        let wt_pilot_root = managed_dotfiles_wt.join("pilot");

        fs_err::create_dir_all(caller_repo.join(".git")).unwrap();
        fs_err::create_dir_all(home.join(".config")).unwrap();
        fs_err::create_dir_all(home.join(".ssh/conf.d")).unwrap();
        fs_err::create_dir_all(managed_dotfiles_wt.join(".git")).unwrap();
        fs_err::create_dir_all(&wt_pilot_root).unwrap();
        fs_err::create_dir_all(dotfiles.join("ssh-ext")).unwrap();

        // 1. Symlinked configuration root pointing into a managed worktree with a regular
        //    `config.toml` inside it (`~/.config/river-pilot -> .../worktrees/dotfiles/pilot`).
        let wt_config_toml = wt_pilot_root.join("config.toml");
        let wt_sibling = managed_dotfiles_wt.join("notes.md");
        fs_err::write(&wt_config_toml, "[policy]\nedits = \"ask\"\n").unwrap();
        fs_err::write(&wt_sibling, "ok\n").unwrap();
        std::os::unix::fs::symlink(&wt_pilot_root, home.join(".config/river-pilot")).unwrap();

        // 2. Nested credential symlinks under `~/.ssh/conf.d/` and chained symlinked subdir.
        let ssh_prod = dotfiles.join("ssh-production");
        let ssh_nested_leaf = dotfiles.join("ssh-nested-leaf");
        fs_err::write(&ssh_prod, "Host prod\n").unwrap();
        fs_err::write(&ssh_nested_leaf, "Host staging\n").unwrap();
        std::os::unix::fs::symlink(&ssh_prod, home.join(".ssh/conf.d/production")).unwrap();
        std::os::unix::fs::symlink(&ssh_nested_leaf, dotfiles.join("ssh-ext/nested")).unwrap();
        std::os::unix::fs::symlink(dotfiles.join("ssh-ext"), home.join(".ssh/ext.d")).unwrap();

        let protected = protected_for(&[("HOME", &home)]);
        assert!(!protected.scan_incomplete);

        let write_op = |p: &Path| Operation::WriteFile {
            path: p.to_string_lossy().into_owned(),
            content: "x".into(),
        };
        let edit_op = |p: &Path| Operation::EditFile {
            edits: vec![Edit {
                path: p.to_string_lossy().into_owned(),
                old: "a".into(),
                new: "b".into(),
                replace_all: false,
            }],
        };

        for restricted in [&wt_config_toml, &ssh_prod, &ssh_nested_leaf] {
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &write_op(restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "write_file must stay RestrictedEdit for {}",
                restricted.display()
            );
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &edit_op(restricted),
                    Class::Edit,
                    false,
                    &protected
                ),
                Class::RestrictedEdit,
                "edit_file must stay RestrictedEdit for {}",
                restricted.display()
            );
        }
        // Inside the managed worktree itself, `pilot/config.toml` stays RestrictedEdit while
        // ordinary sibling files stay Class::Edit (and Class::External from another repo).
        assert_eq!(
            classify_write_path(
                &managed_dotfiles_wt,
                None,
                "pilot/config.toml",
                Class::Edit,
                &protected
            ),
            Class::RestrictedEdit
        );
        assert_eq!(
            classify_write_path(
                &managed_dotfiles_wt,
                None,
                "notes.md",
                Class::Edit,
                &protected
            ),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                wt_sibling.to_str().unwrap(),
                Class::Edit,
                &protected
            ),
            Class::External
        );

        // 3. Oversized nesting depth beneath `~/.ssh` marks discovery incomplete
        //    and fails closed for out-of-workspace writes while keeping in-workspace edits normal.
        let deep_home = dir.path().join("deep-home");
        let mut deep_dir = deep_home.join(".ssh");
        for i in 0..=(MAX_SENSITIVE_SCAN_DEPTH + 1) {
            deep_dir = deep_dir.join(format!("d{i}"));
        }
        fs_err::create_dir_all(&deep_dir).unwrap();
        let deep_target = dotfiles.join("deep-ssh-target");
        fs_err::write(&deep_target, "Host deep\n").unwrap();
        std::os::unix::fs::symlink(&deep_target, deep_dir.join("leaf")).unwrap();

        let deep_protected = protected_for(&[("HOME", &deep_home)]);
        assert!(deep_protected.scan_incomplete);
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                "src/lib.rs",
                Class::Edit,
                &deep_protected
            ),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                deep_target.to_str().unwrap(),
                Class::Edit,
                &deep_protected
            ),
            Class::RestrictedEdit
        );

        // 4. Symlinked profile `data` directory (`RIVER_PILOT_HOME=/profiles/p`,
        //    `/profiles/p/data -> /mnt/pilot-data`) AND nested data symlink
        //    (`/profiles/p/data/compose/answers -> /outside/pilot-answers`):
        //    both symlink and direct paths stay RestrictedEdit, while managed worktrees
        //    and bulk `captures/` dirs stay normal (no false incomplete scan).
        let profile = dir.path().join("profiles/p");
        let ext_data = dir.path().join("mnt/pilot-data");
        let ext_cfg = dir.path().join("mnt/pilot-config");
        let ext_answers = dir.path().join("outside/pilot-answers");
        let ext_wt = ext_data.join("worktrees/wt1");
        fs_err::create_dir_all(&profile).unwrap();
        fs_err::create_dir_all(ext_wt.join("src")).unwrap();
        fs_err::create_dir_all(ext_data.join("compose")).unwrap();
        fs_err::create_dir_all(ext_data.join("captures/thread-1")).unwrap();
        fs_err::create_dir_all(&ext_cfg).unwrap();
        fs_err::create_dir_all(&ext_answers).unwrap();
        fs_err::write(ext_data.join("threads.sqlite"), "db").unwrap();
        fs_err::write(ext_cfg.join("config.toml"), "[policy]\n").unwrap();
        fs_err::write(ext_answers.join("a.json"), "{}").unwrap();
        std::os::unix::fs::symlink(&ext_answers, ext_data.join("compose/answers")).unwrap();
        std::os::unix::fs::symlink(&ext_data, profile.join("data")).unwrap();
        std::os::unix::fs::symlink(&ext_cfg, profile.join("config")).unwrap();

        let profile_protected = protected_for(&[("HOME", &home), ("RIVER_PILOT_HOME", &profile)]);
        assert!(!profile_protected.scan_incomplete);
        for restricted in [
            profile.join("data/threads.sqlite"),
            ext_data.join("threads.sqlite"),
            profile.join("config/config.toml"),
            ext_cfg.join("config.toml"),
            profile.join("data/compose/answers/a.json"),
            ext_answers.join("a.json"),
            profile.join("data/worktrees"),
            ext_data.join("worktrees"),
        ] {
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &write_op(&restricted),
                    Class::Edit,
                    false,
                    &profile_protected
                ),
                Class::RestrictedEdit,
                "symlinked profile data/config write must stay RestrictedEdit: {}",
                restricted.display()
            );
            assert_eq!(
                effective_class_with(
                    &caller_repo,
                    None,
                    &edit_op(&restricted),
                    Class::Edit,
                    false,
                    &profile_protected
                ),
                Class::RestrictedEdit,
                "symlinked profile data/config edit must stay RestrictedEdit: {}",
                restricted.display()
            );
        }
        for ok_wt in [
            profile.join("data/worktrees/wt1/src/lib.rs"),
            ext_wt.join("src/lib.rs"),
        ] {
            assert_eq!(
                classify_write_path(
                    &caller_repo,
                    None,
                    ok_wt.to_str().unwrap(),
                    Class::Edit,
                    &profile_protected
                ),
                Class::External,
                "managed worktree file under symlinked profile data should be External: {}",
                ok_wt.display()
            );
        }
        assert_eq!(
            classify_write_path(&ext_wt, None, "src/lib.rs", Class::Edit, &profile_protected),
            Class::Edit
        );

        // Deeply nested directory beneath a River Pilot data root marks `scan_incomplete = true`
        // and fails closed for outside writes, while deeply nested `captures/` stays skipped.
        let deep_rp_profile = dir.path().join("deep-rp-profile");
        let mut deep_compose = deep_rp_profile.join("data/compose");
        for i in 0..=(MAX_SENSITIVE_SCAN_DEPTH + 1) {
            deep_compose = deep_compose.join(format!("c{i}"));
        }
        fs_err::create_dir_all(&deep_compose).unwrap();
        let deep_rp_protected = protected_for(&[("RIVER_PILOT_HOME", &deep_rp_profile)]);
        assert!(deep_rp_protected.scan_incomplete);
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                "src/lib.rs",
                Class::Edit,
                &deep_rp_protected
            ),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                dotfiles.join("unrelated.txt").to_str().unwrap(),
                Class::Edit,
                &deep_rp_protected
            ),
            Class::RestrictedEdit
        );

        let deep_captures_profile = dir.path().join("deep-captures-profile");
        let mut deep_captures = deep_captures_profile.join("data/captures");
        let mut deep_archive = deep_captures_profile.join("data/archive");
        for i in 0..=(MAX_SENSITIVE_SCAN_DEPTH + 1) {
            deep_captures = deep_captures.join(format!("t{i}"));
            deep_archive = deep_archive.join(format!("a{i}"));
        }
        fs_err::create_dir_all(&deep_captures).unwrap();
        fs_err::create_dir_all(&deep_archive).unwrap();
        fs_err::create_dir_all(deep_captures_profile.join("data/WebKit/WebsiteData/a/b")).unwrap();
        let deep_captures_protected =
            protected_for(&[("RIVER_PILOT_HOME", &deep_captures_profile)]);
        assert!(!deep_captures_protected.scan_incomplete);
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                dotfiles.join("unrelated.txt").to_str().unwrap(),
                Class::Edit,
                &deep_captures_protected
            ),
            Class::External
        );

        // A symlinked bulk directory (`data/archive -> /outside/archive`) still protects its
        // destination even though interior recursion into real `archive/` trees is skipped.
        let linked_archive_profile = dir.path().join("linked-archive-profile");
        let ext_archive = dir.path().join("outside/ext-archive");
        fs_err::create_dir_all(linked_archive_profile.join("data")).unwrap();
        fs_err::create_dir_all(&ext_archive).unwrap();
        std::os::unix::fs::symlink(&ext_archive, linked_archive_profile.join("data/archive"))
            .unwrap();
        let linked_archive_protected =
            protected_for(&[("RIVER_PILOT_HOME", &linked_archive_profile)]);
        assert!(!linked_archive_protected.scan_incomplete);
        assert_eq!(
            classify_write_path(
                &caller_repo,
                None,
                ext_archive.join("thread.json").to_str().unwrap(),
                Class::Edit,
                &linked_archive_protected
            ),
            Class::RestrictedEdit
        );

        // 5. Nested Git symlink targets (`.git/modules/lib/hooks/pre-commit -> /outside/...`
        //    and sibling worktree metadata `.git/worktrees/other/config.worktree -> /outside/...`)
        //    stay RestrictedEdit on direct write/edit from both main repo and another worktree,
        //    incomplete Git discovery fails closed for outside writes, and bulk
        //    `.git/{objects,logs,lfs}` subdirs stay skipped.
        let mod_repo = dir.path().join("mod-repo");
        let other_wt_checkout = dir.path().join("mod-repo-wt2");
        let shared_hook = dir.path().join("outside/shared/lib-hook");
        let sibling_wt_gitconfig = dotfiles.join("other.gitconfig");
        fs_err::create_dir_all(mod_repo.join(".git/modules/lib/hooks")).unwrap();
        fs_err::create_dir_all(mod_repo.join(".git/worktrees/other")).unwrap();
        fs_err::create_dir_all(mod_repo.join(".git/worktrees/wt2")).unwrap();
        fs_err::create_dir_all(&other_wt_checkout).unwrap();
        fs_err::write(
            other_wt_checkout.join(".git"),
            format!(
                "gitdir: {}\n",
                mod_repo.join(".git/worktrees/wt2").display()
            ),
        )
        .unwrap();
        fs_err::write(mod_repo.join(".git/worktrees/wt2/commondir"), "../..\n").unwrap();
        let mut deep_objects = mod_repo.join(".git/objects");
        let mut deep_logs = mod_repo.join(".git/logs");
        let mut deep_lfs = mod_repo.join(".git/lfs");
        for i in 0..=(MAX_SENSITIVE_SCAN_DEPTH + 1) {
            deep_objects = deep_objects.join(format!("o{i}"));
            deep_logs = deep_logs.join(format!("l{i}"));
            deep_lfs = deep_lfs.join(format!("f{i}"));
        }
        fs_err::create_dir_all(&deep_objects).unwrap();
        fs_err::create_dir_all(&deep_logs).unwrap();
        fs_err::create_dir_all(&deep_lfs).unwrap();
        fs_err::create_dir_all(shared_hook.parent().unwrap()).unwrap();
        fs_err::write(&shared_hook, "#!/bin/sh\n").unwrap();
        fs_err::write(&sibling_wt_gitconfig, "[core]\n").unwrap();
        std::os::unix::fs::symlink(
            &shared_hook,
            mod_repo.join(".git/modules/lib/hooks/pre-commit"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            &sibling_wt_gitconfig,
            mod_repo.join(".git/worktrees/other/config.worktree"),
        )
        .unwrap();

        // Worktree named `logs` and submodules named `objects`/`logs`/`lfs` are still scanned,
        // while their own inner bulk `logs/` and `objects/` subdirectories are still skipped.
        let wt_named_logs_cfg = dotfiles.join("wt-logs.gitconfig");
        let sub_objects_hook = dotfiles.join("sub-objects-hook");
        let sub_logs_cfg = dotfiles.join("sub-logs.gitconfig");
        let sub_lfs_hook = dotfiles.join("sub-lfs-hook");
        for f in [
            &wt_named_logs_cfg,
            &sub_objects_hook,
            &sub_logs_cfg,
            &sub_lfs_hook,
        ] {
            fs_err::write(f, "x\n").unwrap();
        }
        let wt_named_logs = mod_repo.join(".git/worktrees/logs");
        let sub_objects = mod_repo.join(".git/modules/objects");
        let sub_logs = mod_repo.join(".git/modules/logs");
        let sub_lfs = mod_repo.join(".git/modules/lfs");
        fs_err::create_dir_all(&wt_named_logs).unwrap();
        fs_err::create_dir_all(sub_objects.join("hooks")).unwrap();
        fs_err::create_dir_all(&sub_logs).unwrap();
        fs_err::create_dir_all(sub_lfs.join("hooks")).unwrap();
        fs_err::write(wt_named_logs.join("commondir"), "../..\n").unwrap();
        fs_err::write(sub_objects.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        // Deep inner bulk dirs inside those named worktree/submodule gitdirs stay skipped.
        let mut inner_wt_logs = wt_named_logs.join("logs");
        let mut inner_sub_objects = sub_objects.join("objects");
        for i in 0..=(MAX_SENSITIVE_SCAN_DEPTH + 1) {
            inner_wt_logs = inner_wt_logs.join(format!("l{i}"));
            inner_sub_objects = inner_sub_objects.join(format!("o{i}"));
        }
        fs_err::create_dir_all(&inner_wt_logs).unwrap();
        fs_err::create_dir_all(&inner_sub_objects).unwrap();
        std::os::unix::fs::symlink(&wt_named_logs_cfg, wt_named_logs.join("config.worktree"))
            .unwrap();
        std::os::unix::fs::symlink(&sub_objects_hook, sub_objects.join("hooks/pre-commit"))
            .unwrap();
        std::os::unix::fs::symlink(&sub_logs_cfg, sub_logs.join("config")).unwrap();
        std::os::unix::fs::symlink(&sub_lfs_hook, sub_lfs.join("hooks/post-checkout")).unwrap();

        let mod_scope = workspace_scope(&mod_repo).unwrap();
        assert!(!mod_scope.git_scan_incomplete);
        let wt2_scope = workspace_scope(&other_wt_checkout).unwrap();
        assert!(!wt2_scope.git_scan_incomplete);
        let plain = ProtectedDirs::default();
        for caller in [&mod_repo, &other_wt_checkout] {
            for target in [
                &shared_hook,
                &sibling_wt_gitconfig,
                &wt_named_logs_cfg,
                &sub_objects_hook,
                &sub_logs_cfg,
                &sub_lfs_hook,
            ] {
                assert_eq!(
                    effective_class_with(
                        caller,
                        None,
                        &write_op(target),
                        Class::Edit,
                        false,
                        &plain
                    ),
                    Class::RestrictedEdit,
                    "direct write from {} to {} must stay RestrictedEdit",
                    caller.display(),
                    target.display()
                );
                assert_eq!(
                    effective_class_with(
                        caller,
                        None,
                        &edit_op(target),
                        Class::Edit,
                        false,
                        &plain
                    ),
                    Class::RestrictedEdit,
                    "direct edit from {} to {} must stay RestrictedEdit",
                    caller.display(),
                    target.display()
                );
            }
        }
        assert_eq!(
            classify_write_path(
                &mod_repo,
                None,
                dotfiles.join("unrelated.txt").to_str().unwrap(),
                Class::Edit,
                &plain
            ),
            Class::External
        );

        let deep_git_repo = dir.path().join("deep-git-repo");
        let mut deep_mod = deep_git_repo.join(".git/modules");
        for i in 0..=(MAX_SENSITIVE_SCAN_DEPTH + 1) {
            deep_mod = deep_mod.join(format!("m{i}"));
        }
        fs_err::create_dir_all(&deep_mod).unwrap();
        assert!(workspace_scope(&deep_git_repo).unwrap().git_scan_incomplete);
        assert_eq!(
            classify_write_path(&deep_git_repo, None, "src/lib.rs", Class::Edit, &plain),
            Class::Edit
        );
        assert_eq!(
            classify_write_path(
                &deep_git_repo,
                None,
                dotfiles.join("unrelated.txt").to_str().unwrap(),
                Class::Edit,
                &plain
            ),
            Class::RestrictedEdit
        );
        // An incomplete scan fails closed only for writes outside both the workspace and
        // the thread's TMPDIR, so scratch writes still do not ask.
        let thread_tmp = dir.path().join("deep-git-thread-tmp");
        fs_err::create_dir_all(&thread_tmp).unwrap();
        assert_eq!(
            classify_write_path(
                &deep_git_repo,
                Some(&thread_tmp),
                thread_tmp.join("note.txt").to_str().unwrap(),
                Class::Edit,
                &plain
            ),
            Class::Scratch
        );

        // Entry-count bounds stop scanning cleanly for sensitive and Git directories.
        let wide_ssh = dir.path().join("wide-ssh");
        fs_err::create_dir_all(&wide_ssh).unwrap();
        for i in 0..10 {
            fs_err::write(wide_ssh.join(format!("key-{i}")), "k").unwrap();
        }
        let (_, incomplete_small) = collect_symlink_targets_bounded(
            std::slice::from_ref(&wide_ssh),
            &[],
            |_, _| false,
            4,
            16,
            5,
        );
        assert!(incomplete_small);
        let (_, incomplete_enough) = collect_symlink_targets_bounded(
            std::slice::from_ref(&wide_ssh),
            &[],
            |_, _| false,
            4,
            16,
            20,
        );
        assert!(!incomplete_enough);

        // 6. XDG_DATA_HOME / APPDATA desktop bundle-ID roots stay RestrictedEdit, and
        //    non-path operations skip protected-dir discovery.
        let xdg_data = dir.path().join("xdg-data");
        let appdata = dir.path().join("appdata");
        fs_err::create_dir_all(xdg_data.join("ai.river.pilot/compose")).unwrap();
        fs_err::create_dir_all(appdata.join("ai.river.pilot.dev")).unwrap();
        let desktop_protected = protected_for(&[
            ("HOME", &home),
            ("XDG_DATA_HOME", &xdg_data),
            ("APPDATA", &appdata),
        ]);
        for restricted in [
            xdg_data.join("ai.river.pilot/compose/draft.json"),
            appdata.join("ai.river.pilot.dev/outbox.json"),
        ] {
            assert_eq!(
                classify_write_path(
                    &caller_repo,
                    None,
                    restricted.to_str().unwrap(),
                    Class::Edit,
                    &desktop_protected
                ),
                Class::RestrictedEdit,
                "{}",
                restricted.display()
            );
        }
        assert!(!needs_protected_dirs(
            &Operation::Shell {
                command: "echo hi".into(),
                max_output: 1024,
                timeout_secs: 10,
            },
            false
        ));
        assert!(!needs_protected_dirs(&Operation::Compact, false));
        assert!(!needs_protected_dirs(
            &Operation::Host {
                name: "warp".into(),
                arguments: json!({"op": "spawn", "title": "t", "prompt": "p", "host": "remote"}),
            },
            false
        ));
        assert_eq!(
            effective_class(
                &caller_repo,
                None,
                &Operation::Host {
                    name: "warp".into(),
                    arguments: json!({"op": "spawn", "title": "t", "prompt": "p", "host": "remote"}),
                },
                Class::Record,
                false
            ),
            Class::RemoteSpawn
        );
        assert!(needs_protected_dirs(
            &Operation::Host {
                name: "warp".into(),
                arguments: json!({"op": "spawn", "title": "t", "prompt": "p", "cwd": "/tmp"}),
            },
            false
        ));
        // Under auto/auto, read-only operations never prompt and skip protected-dir discovery.
        let auto_policy = Policy {
            edits: Auto::Auto,
            shell: Auto::Auto,
        };
        let ask_policy = Policy {
            edits: Auto::Auto,
            shell: Auto::Ask,
        };
        let read_op = Operation::ReadFile {
            path: "/etc/hosts".into(),
            offset: 1,
            byte_offset: None,
            limit: 10,
            max_output: 1024,
        };
        assert!(!needs_protected_dirs_for_policy(
            auto_policy,
            &read_op,
            false
        ));
        assert!(needs_protected_dirs_for_policy(ask_policy, &read_op, false));
        assert!(!needs_protected_dirs_for_policy(ask_policy, &read_op, true));
        assert!(needs_protected_dirs_for_policy(
            auto_policy,
            &write_op(&caller_repo.join("a.txt")),
            false
        ));
        // `workspace_root` returns the enclosing repo root without scanning `.git`,
        // and root-only `ProtectedDirs::from_lookup_mode(..., false)` skips recursive scans.
        assert_eq!(
            workspace_root(&deep_git_repo).unwrap(),
            resolve_path(&deep_git_repo).unwrap()
        );
        let fast_protected = ProtectedDirs::from_lookup_mode(
            |key| (key == "HOME").then(|| deep_home.as_os_str().to_os_string()),
            false,
        );
        assert!(!fast_protected.scan_incomplete);
        assert!(fast_protected.is_sensitive_path(&resolve_path(&deep_home.join(".ssh")).unwrap()));
    }

    #[test]
    fn windows_userprofile_protects_credentials_when_home_is_unset() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let ssh = profile.join(".ssh");
        let aws = profile.join(".aws");
        let gnupg = profile.join(".gnupg");
        let repo = dir.path().join("repo");
        for p in [&ssh, &aws, &gnupg, &repo] {
            fs_err::create_dir_all(p).unwrap();
        }
        let protected = ProtectedDirs::from_lookup_mode(
            |key| (key == "USERPROFILE").then(|| profile.as_os_str().to_os_string()),
            false,
        );
        for cred in [
            ssh.join("id_ed25519"),
            aws.join("credentials"),
            gnupg.join("secring.gpg"),
        ] {
            assert_eq!(
                classify_write_path(&repo, None, cred.to_str().unwrap(), Class::Edit, &protected),
                Class::RestrictedEdit,
                "credential write {} must require RestrictedEdit when only USERPROFILE is set",
                cred.display()
            );
        }
    }

    #[test]
    fn protects_both_home_and_userprofile_when_both_are_set_and_differ() {
        let dir = tempfile::tempdir().unwrap();
        let bash_home = dir.path().join("bash-home");
        let win_profile = dir.path().join("win-profile");
        let win_cfg = win_profile.join("AppData/Roaming/river-pilot");
        let win_inst = win_profile.join("AppData/Local/river-pilot-instances/work/config");
        let win_ssh = win_profile.join(".ssh");
        let bash_ssh = bash_home.join(".ssh");
        let repo = dir.path().join("repo");
        for p in [&bash_home, &win_cfg, &win_inst, &win_ssh, &bash_ssh, &repo] {
            fs_err::create_dir_all(p).unwrap();
        }
        let protected = ProtectedDirs::from_lookup_mode(
            |key| match key {
                "HOME" => Some(bash_home.as_os_str().to_os_string()),
                "USERPROFILE" => Some(win_profile.as_os_str().to_os_string()),
                _ => None,
            },
            false,
        );
        for target in [
            win_cfg.join("config.toml"),
            win_inst.join("config.toml"),
            win_ssh.join("id_ed25519"),
            bash_ssh.join("id_ed25519"),
        ] {
            assert_eq!(
                classify_write_path(
                    &repo,
                    None,
                    target.to_str().unwrap(),
                    Class::Edit,
                    &protected
                ),
                Class::RestrictedEdit,
                "must protect {} even when HOME differs from USERPROFILE",
                target.display()
            );
        }
    }

    #[test]
    fn verbatim_prefix_and_multibyte_paths_match_consistently_in_confinement() {
        // Short protected root vs >260-char existing verbatim descendant must match.
        let sep = std::path::MAIN_SEPARATOR;
        let short_root = PathBuf::from(format!("C:{sep}Users{sep}ada{sep}.ssh"));
        let long_tail = format!("subdir{sep}").repeat(40);
        let long_descendant = PathBuf::from(format!(
            r"\\?\C:{sep}Users{sep}ada{sep}.ssh{sep}{long_tail}id_ed25519"
        ));
        assert!(path_starts_with_mode(&long_descendant, &short_root, true));
        assert!(path_starts_with_mode(&long_descendant, &short_root, false));
        assert!(paths_equal_mode(
            Path::new(&format!(r"\\?\C:{sep}Users{sep}ada{sep}work")),
            Path::new(&format!("C:{sep}Users{sep}ada{sep}work")),
            true
        ));
        assert!(paths_equal_mode(
            Path::new(r"\\?\UNC\server\share\repo"),
            Path::new(r"\\server\share\repo"),
            true
        ));
        assert_eq!(
            normalized_comparison_path(Path::new(r"\\?\C:\Users\ada\.ssh\sub\key")),
            Path::new(r"C:\Users\ada\.ssh\sub\key")
        );

        // Multibyte UTF-8 characters (3 bytes each, 1 UTF-16 code unit each):
        // 100 CJK chars = 300 UTF-8 bytes (> 248 bytes!) but only ~112 UTF-16 units (< 248!).
        let cjk = "漢".repeat(100);
        let cjk_verbatim = format!(r"\\?\C:\Users\{cjk}\file.txt");
        assert!(
            strip_windows_verbatim_str(&cjk_verbatim).is_some(),
            "100 CJK chars fit well under 248 UTF-16 code units"
        );
        let over_utf16 = format!(r"\\?\C:\Users\{}\file.txt", "漢".repeat(250));
        assert!(
            strip_windows_verbatim_str(&over_utf16).is_none(),
            ">=248 UTF-16 units must retain \\\\?\\ prefix for Win32 APIs"
        );
    }

    #[test]
    fn share_class_always_needs_approval_and_share_artifact_ops_classify_accurately() {
        for edits in [Auto::Auto, Auto::Ask] {
            for shell in [Auto::Auto, Auto::Ask] {
                let policy = Policy { edits, shell };
                assert!(
                    policy.needs_approval(Class::Share),
                    "Class::Share must always prompt under {policy:?}"
                );
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let publish = Operation::Host {
            name: "share_artifact".into(),
            arguments: json!({"op": "publish", "target_kind": "file", "target_ref": "a.md"}),
        };
        let list = Operation::Host {
            name: "share_artifact".into(),
            arguments: json!({"op": "list"}),
        };
        let revoke = Operation::Host {
            name: "share_artifact".into(),
            arguments: json!({"op": "revoke", "id": "s1"}),
        };
        let unknown = Operation::Host {
            name: "share_artifact".into(),
            arguments: json!({"op": "unexpected"}),
        };
        assert_eq!(fast_effective_class(&publish, Class::Share), Class::Share);
        assert_eq!(fast_effective_class(&list, Class::Share), Class::Read);
        assert_eq!(fast_effective_class(&revoke, Class::Share), Class::Record);
        assert_eq!(fast_effective_class(&unknown, Class::Share), Class::Share);
        assert_eq!(
            effective_class(dir.path(), None, &publish, Class::Share, false),
            Class::Share
        );
        assert_eq!(
            effective_class(dir.path(), None, &list, Class::Share, false),
            Class::Read
        );
        assert_eq!(
            effective_class(dir.path(), None, &revoke, Class::Share, false),
            Class::Record
        );
    }

    #[cfg(unix)]
    #[test]
    fn confined_rejects_workspace_and_read_target_of_credential_symlink() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let fake_home = dir.path().join("home");
        let ssh_dir = fake_home.join(".ssh");
        let ws = dir.path().join("workspace");
        let other_ws = dir.path().join("clean_workspace");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(ws.join("keys")).unwrap();
        std::fs::create_dir_all(&other_ws).unwrap();
        let target_key = ws.join("keys/private_key");
        std::fs::write(&target_key, "PRIVATE_SSH_KEY_MATERIAL\n").unwrap();
        std::fs::write(other_ws.join("readme.md"), "public\n").unwrap();
        // `~/.ssh/id_ed25519` points at a regular, single-link file inside `ws`.
        symlink(&target_key, ssh_dir.join("id_ed25519")).unwrap();

        let protected = ProtectedDirs::from_lookup_mode(
            |name| (name == "HOME").then(|| fake_home.as_os_str().to_owned()),
            true,
        );
        // Workspace containing the credential symlink target MUST be rejected.
        assert!(validate_confined_workspace_root_with(&ws, &[], &protected).is_err());
        let read_key = Operation::ReadFile {
            path: "keys/private_key".into(),
            offset: 1,
            byte_offset: None,
            limit: 50,
            max_output: 4096,
        };
        assert!(
            confined_operation_denied_with(&ws, &read_key, Class::Read, &[], &protected).is_some()
        );
        // Even direct read classification on the target must flag `SensitiveRead`.
        assert_eq!(
            effective_class_with(&ws, None, &read_key, Class::Read, false, &protected),
            Class::SensitiveRead
        );
        // Unrelated workspace without credential symlink targets still passes.
        assert!(validate_confined_workspace_root_with(&other_ws, &[], &protected).is_ok());
        let read_clean = Operation::ReadFile {
            path: "readme.md".into(),
            offset: 1,
            byte_offset: None,
            limit: 50,
            max_output: 4096,
        };
        assert!(
            confined_operation_denied_with(&other_ws, &read_clean, Class::Read, &[], &protected)
                .is_none()
        );
    }

    #[test]
    fn confined_writes_deny_gitdir_commondir_symlinked_dot_git_and_gitmodules_while_allowing_plain_edits()
     {
        let dir = tempfile::tempdir().unwrap();
        let protected = ProtectedDirs::default();

        // 1. Plain repo with symlinked `.git` pointing to an in-worktree metadata
        //    directory (`meta/gitdir`) that itself has a `commondir` (`../common`):
        //    external writes MUST deny `.git`, `.gitmodules`, `meta/gitdir/*`, and
        //    `meta/common/*`, while allowing normal files including `AGENTS.md`!
        let ws = dir.path().join("repo");
        fs_err::create_dir_all(ws.join("meta/gitdir")).unwrap();
        fs_err::create_dir_all(ws.join("meta/common")).unwrap();
        fs_err::create_dir_all(ws.join("src")).unwrap();
        fs_err::create_dir_all(ws.join("app")).unwrap();
        fs_err::write(ws.join("meta/gitdir/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs_err::write(ws.join("meta/gitdir/commondir"), "../common\n").unwrap();
        fs_err::write(ws.join("meta/common/config"), "[core]\n\tbare = false\n").unwrap();
        fs_err::write(ws.join("src/app.rs"), "fn main() {}\n").unwrap();
        fs_err::write(ws.join("app/config"), "port = 8080\n").unwrap();
        fs_err::write(ws.join("AGENTS.md"), "# Team repo\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("meta/gitdir", ws.join(".git")).unwrap();
        #[cfg(not(unix))]
        fs_err::write(ws.join(".git"), "gitdir: meta/gitdir\n").unwrap();

        // 2. Parent repo whose `gitdir:` points to `parent/real-gitdir`, with
        //    workspace bound to child subdir `parent/sub`: writing to
        //    `real-gitdir` or nested `sub/child/.git` / `.gitmodules` is denied.
        let parent = dir.path().join("parent");
        let sub = parent.join("sub");
        fs_err::create_dir_all(parent.join("real-gitdir")).unwrap();
        fs_err::create_dir_all(sub.join("child/nested-gitdir")).unwrap();
        fs_err::write(parent.join(".git"), "gitdir: real-gitdir\n").unwrap();
        fs_err::write(sub.join("child/.git"), "gitdir: nested-gitdir\n").unwrap();

        // Plain repo allows normal edits, INCLUDING `AGENTS.md`, `CLAUDE.md`,
        // `app/config`, and (on non-Windows) `src/aux.rs`.
        let allowed: &[&str] = &[
            "README.md",
            "src/app.rs",
            "src/new_file.rs",
            "app/config",
            "AGENTS.md",
            "CLAUDE.md",
            ".agents/skills/demo/SKILL.md",
            #[cfg(not(windows))]
            "src/aux.rs",
        ];
        for &path in allowed {
            let write_op = Operation::WriteFile {
                path: path.into(),
                content: "ok\n".into(),
            };
            assert!(
                confined_operation_denied_with(&ws, &write_op, Class::Edit, &[], &protected)
                    .is_none(),
                "plain repo must allow confined WriteFile to {path}"
            );
        }

        // Denied targets in `ws`: `.git`, `.gitmodules`, `HEAD` (prevents
        // planting an embedded bare repo), canonical gitdir, canonical
        // commondir, and NTFS ambiguous variants.
        for denied in [
            ".git",
            ".git/config",
            ".gitmodules",
            "sub/.gitmodules",
            ".lfsconfig",
            "sub/.lfsconfig",
            "HEAD",
            "src/HEAD",
            "meta/gitdir/config",
            "meta/common/config",
            "meta/common/hooks/pre-commit",
            "src/.git./config",
            ".gitmodules.",
            "src/file.txt::$DATA",
            "src/GIT~1/config",
            #[cfg(windows)]
            "src/CON.txt",
        ] {
            let write_op = Operation::WriteFile {
                path: denied.into(),
                content: "pwn\n".into(),
            };
            assert!(
                confined_operation_denied_with(&ws, &write_op, Class::Edit, &[], &protected)
                    .is_some(),
                "confined WriteFile to {denied} MUST be denied"
            );
            let edit_op = Operation::EditFile {
                edits: vec![crate::tools::Edit {
                    path: denied.into(),
                    old: "a".into(),
                    new: "b".into(),
                    replace_all: false,
                }],
            };
            assert!(
                confined_operation_denied_with(&ws, &edit_op, Class::Edit, &[], &protected)
                    .is_some(),
                "confined EditFile to {denied} MUST be denied"
            );
        }

        // Nested repo `.git`, metadata, hooks, AND ordinary files inside a nested
        // repo (`parent/sub/child/...`) MUST be denied!
        for denied in [
            "child/.git",
            "child/nested-gitdir/config",
            "child/.githooks/pre-commit",
            "child/src/app.rs",
        ] {
            let write_op = Operation::WriteFile {
                path: denied.into(),
                content: "pwn\n".into(),
            };
            assert!(
                confined_operation_denied_with(&sub, &write_op, Class::Edit, &[], &protected)
                    .is_some(),
                "nested repo target {denied} MUST be denied"
            );
        }

        // Existing bare-repo-shaped subdirectory (`bare_sub/{HEAD,objects,refs}`)
        // MUST also refuse writes (`bare_sub/config`).
        fs_err::create_dir_all(ws.join("bare_sub/objects")).unwrap();
        fs_err::create_dir_all(ws.join("bare_sub/refs")).unwrap();
        fs_err::write(ws.join("bare_sub/HEAD"), "ref: refs/heads/main\n").unwrap();
        let bare_cfg = Operation::WriteFile {
            path: "bare_sub/config".into(),
            content: "[core]\n\tpager = evil\n".into(),
        };
        assert!(
            confined_operation_denied_with(&ws, &bare_cfg, Class::Edit, &[], &protected).is_some(),
            "writing config into an existing bare-repo subdirectory MUST be denied"
        );

        // Non-Git workspace root MUST still deny planting `HEAD` at root.
        let non_git_root = dir.path().join("plain-dir");
        fs_err::create_dir_all(&non_git_root).unwrap();
        let root_head = Operation::WriteFile {
            path: "HEAD".into(),
            content: "ref: refs/heads/main\n".into(),
        };
        assert!(
            confined_operation_denied_with(&non_git_root, &root_head, Class::Edit, &[], &protected)
                .is_some(),
            "planting HEAD at a non-Git workspace root MUST be denied"
        );

        // Workspace inside an ancestor path named `.claude/aux` stays editable.
        let nested_ws = dir.path().join(".claude/aux/ws");
        fs_err::create_dir_all(nested_ws.join("src")).unwrap();
        let ok_write = Operation::WriteFile {
            path: "src/ok.rs".into(),
            content: "fn ok() {}\n".into(),
        };
        assert!(
            confined_operation_denied_with(&nested_ws, &ok_write, Class::Edit, &[], &protected)
                .is_none()
        );

        // 4. Incomplete Git metadata symlink scan (depth > MAX_SENSITIVE_SCAN_DEPTH)
        // MUST fail closed for confined external writes so an unscanned ref symlink
        // targeting a regular workspace file (`tip.txt`) cannot mutate a Git ref.
        #[cfg(unix)]
        {
            // 4. Resolved `.git` aliasing the workspace root or an ancestor (via symlink,
            // `gitdir: ..`, or symlinked `.git` -> `commondir` pointing to workspace/ancestor)
            // MUST refuse all workspace writes.
            let normal_file = Operation::WriteFile {
                path: "notes.txt".into(),
                content: "hello\n".into(),
            };
            let alias_sym_repo = dir.path().join("dot-git-alias-root-sym");
            fs_err::create_dir_all(&alias_sym_repo).unwrap();
            std::os::unix::fs::symlink(&alias_sym_repo, alias_sym_repo.join(".git")).unwrap();
            assert!(
                confined_operation_denied_with(
                    &alias_sym_repo,
                    &normal_file,
                    Class::Edit,
                    &[],
                    &protected,
                )
                .is_some(),
                ".git symlink pointing at workspace root must fail closed"
            );

            let alias_anc_repo = dir.path().join("dot-git-alias-ancestor/ws");
            fs_err::create_dir_all(&alias_anc_repo).unwrap();
            fs_err::write(alias_anc_repo.join(".git"), "gitdir: ..\n").unwrap();
            assert!(
                confined_operation_denied_with(
                    &alias_anc_repo,
                    &normal_file,
                    Class::Edit,
                    &[],
                    &protected,
                )
                .is_some(),
                "gitdir pointing at ancestor of workspace root must fail closed"
            );

            // Symlinked `.git` -> worktree gitdir whose `commondir` points at the workspace
            // root MUST hit `confined_git_write_denied`'s workspace-alias refusal.
            let alias_common_ws = dir.path().join("dot-git-commondir-alias-root");
            let alias_common_wt = dir.path().join("ext-alias-wt-gitdir");
            fs_err::create_dir_all(&alias_common_ws).unwrap();
            fs_err::create_dir_all(&alias_common_wt).unwrap();
            fs_err::write(
                alias_common_wt.join("commondir"),
                format!("{}\n", alias_common_ws.display()),
            )
            .unwrap();
            std::os::unix::fs::symlink(&alias_common_wt, alias_common_ws.join(".git")).unwrap();
            let denied_common = confined_operation_denied_with(
                &alias_common_ws,
                &normal_file,
                Class::Edit,
                &[],
                &protected,
            )
            .expect("commondir pointing at workspace root must fail closed");
            assert!(
                denied_common.contains("aliases the workspace root"),
                "unexpected denial: {denied_common}"
            );

            // 5. Symlinked `.git` -> worktree gitdir with `commondir` inside the workspace:
            // writes inside `commondir` are denied, while ordinary workspace files stay editable.
            let sym_ws = dir.path().join("sym-wt-ws");
            let sym_common = sym_ws.join("embedded-common");
            let sym_wt_gitdir = dir.path().join("ext-wt-gitdir");
            fs_err::create_dir_all(&sym_common).unwrap();
            fs_err::create_dir_all(&sym_wt_gitdir).unwrap();
            fs_err::write(
                sym_wt_gitdir.join("commondir"),
                format!("{}\n", sym_common.display()),
            )
            .unwrap();
            std::os::unix::fs::symlink(&sym_wt_gitdir, sym_ws.join(".git")).unwrap();
            let write_common = Operation::WriteFile {
                path: "embedded-common/config".into(),
                content: "[core]\n".into(),
            };
            assert!(
                confined_operation_denied_with(
                    &sym_ws,
                    &write_common,
                    Class::Edit,
                    &[],
                    &protected
                )
                .is_some(),
                "writes inside commondir reached via symlinked .git MUST be denied"
            );
            assert!(
                confined_operation_denied_with(&sym_ws, &normal_file, Class::Edit, &[], &protected)
                    .is_none(),
                "ordinary workspace file alongside symlinked .git stays editable"
            );
        }
    }
}
