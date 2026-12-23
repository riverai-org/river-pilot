use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{OnceLock, RwLock},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Skill {
    pub name: String,
    pub path: String,
    pub description: String,
}

/// A `SKILL.md` that could not be listed. Discovery skips it and lists the rest.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct InvalidSkill {
    pub path: String,
    pub error: String,
}

/// Skills compiled into the binary. Their `path` is `river-pilot://skills/<name>`;
/// `read` serves them from memory.
const BUILTIN: &[(&str, &str)] = &[
    (
        "river-pilot-warps",
        include_str!("../../../skills/river-pilot-warps/SKILL.md"),
    ),
    ("brief", include_str!("../../../skills/brief/SKILL.md")),
    (
        "chief-of-staff",
        include_str!("../../../skills/chief-of-staff/SKILL.md"),
    ),
    ("compact", include_str!("../../../skills/compact/SKILL.md")),
    ("janitor", include_str!("../../../skills/janitor/SKILL.md")),
    (
        "keybindings",
        include_str!("../../../skills/keybindings/SKILL.md"),
    ),
    ("persist", include_str!("../../../skills/persist/SKILL.md")),
    ("plan", include_str!("../../../skills/plan/SKILL.md")),
    ("ship", include_str!("../../../skills/ship/SKILL.md")),
    (
        "status-bar",
        include_str!("../../../skills/status-bar/SKILL.md"),
    ),
    (
        "thread-sleep",
        include_str!("../../../skills/thread-sleep/SKILL.md"),
    ),
    (
        "warp-captain",
        include_str!("../../../skills/warp-captain/SKILL.md"),
    ),
];

/// Skills compiled into the binary but listed only for sessions whose
/// settings name them in `optional_skills`.
const OPTIONAL: &[(&str, &str)] = &[
    (
        "interactive-page",
        include_str!("../../../skills/interactive-page/SKILL.md"),
    ),
    (
        "warp-style",
        include_str!("../../../skills/warp-style/SKILL.md"),
    ),
];

const BUILTIN_PREFIX: &str = "river-pilot://skills/";

#[derive(Default)]
struct ExtraSkills {
    builtin: Vec<(&'static str, &'static str)>,
    optional: Vec<(&'static str, &'static str)>,
}

fn extra_skills() -> &'static RwLock<ExtraSkills> {
    static EXTRA: OnceLock<RwLock<ExtraSkills>> = OnceLock::new();
    EXTRA.get_or_init(|| RwLock::new(ExtraSkills::default()))
}

fn validate_skill_batch(
    guard: &ExtraSkills,
    builtins: &[(&'static str, &'static str)],
    optionals: &[(&'static str, &'static str)],
) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for &(name, content) in builtins.iter().chain(optionals.iter()) {
        let _ = compiled(name, content)?;
        if !seen.insert(name) {
            bail!("duplicate skill {name:?} in module registration");
        }
        if BUILTIN.iter().any(|(existing, _)| *existing == name)
            || OPTIONAL.iter().any(|(existing, _)| *existing == name)
            || guard.builtin.iter().any(|(existing, _)| *existing == name)
            || guard.optional.iter().any(|(existing, _)| *existing == name)
        {
            bail!("skill {name:?} is already registered");
        }
    }
    Ok(())
}

/// Validates and atomically registers a batch of built-in and optional skills
/// from a pluggable distribution module under a single lock, checking both
/// built-in and optional tables for collisions.
pub fn register_batch(
    builtins: &[(&'static str, &'static str)],
    optionals: &[(&'static str, &'static str)],
) -> Result<()> {
    let mut guard = extra_skills().write().unwrap_or_else(|e| e.into_inner());
    validate_skill_batch(&guard, builtins, optionals)?;
    guard.builtin.extend_from_slice(builtins);
    guard.optional.extend_from_slice(optionals);
    Ok(())
}

/// Validates a batch of built-in and optional skills without mutating state.
pub fn validate_batch(
    builtins: &[(&'static str, &'static str)],
    optionals: &[(&'static str, &'static str)],
) -> Result<()> {
    let guard = extra_skills().read().unwrap_or_else(|e| e.into_inner());
    validate_skill_batch(&guard, builtins, optionals)
}

/// The text of a skill by its listed path, built in or on disk.
pub fn read(path: &str) -> Result<String> {
    let Some(name) = path.strip_prefix(BUILTIN_PREFIX) else {
        // What was a skill when it was listed may be a symlink by now.
        crate::own_credentials::ensure_not_own(Path::new(path))?;
        return fs_err::read_to_string(path)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("reading {path}"));
    };
    if let Some((_, content)) = BUILTIN
        .iter()
        .chain(OPTIONAL)
        .find(|(built, _)| *built == name)
    {
        return Ok((*content).to_owned());
    }
    let extra = extra_skills().read().unwrap_or_else(|e| e.into_inner());
    if let Some((_, content)) = extra
        .builtin
        .iter()
        .chain(extra.optional.iter())
        .find(|(built, _)| *built == name)
    {
        return Ok((*content).to_owned());
    }
    bail!("no built-in skill named {name}")
}

fn compiled(name: &str, content: &str) -> Result<Skill> {
    Ok(Skill {
        name: name.to_owned(),
        path: format!("{BUILTIN_PREFIX}{name}"),
        description: frontmatter(content)
            .with_context(|| format!("parsing built-in skill {name}"))?
            .description
            .trim()
            .to_owned(),
    })
}

/// `skills` plus the named optional built-in skills, which shadow any
/// discovered skill with the same name. Fails on an unknown name.
pub fn with_optional(skills: Vec<Skill>, names: &[String]) -> Result<Vec<Skill>> {
    let mut listed: BTreeMap<String, Skill> = skills
        .into_iter()
        .map(|skill| (skill.name.clone(), skill))
        .collect();
    for name in names {
        let found = OPTIONAL
            .iter()
            .find(|(optional, _)| *optional == name.as_str())
            .copied()
            .or_else(|| {
                extra_skills()
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .optional
                    .iter()
                    .find(|(optional, _)| *optional == name.as_str())
                    .copied()
            });
        let Some((name, content)) = found else {
            bail!("no optional built-in skill named {name}");
        };
        listed.insert(name.to_owned(), compiled(name, content)?);
    }
    Ok(listed.into_values().collect())
}

/// Built-in skills, then skills in `user_roots`, then in `.agents/skills` and
/// `.claude/skills` of `cwd` and its ancestors up to the enclosing git
/// repository root (or `$HOME` outside a repository, never walking into `/` or
/// `/tmp`). On Unix, skill directories not owned by the current user or that
/// are world-writable are skipped. An earlier skill shadows a later one with
/// the same name, and a `SKILL.md` that resolves to one already read is read
/// once, at its first place. A user root may live in River Pilot's own
/// config directory. A root or `SKILL.md` that cannot be read or parsed is
/// returned as an `InvalidSkill` instead of hiding the others.
pub fn discover(user_roots: &[PathBuf], cwd: &Path) -> Result<(Vec<Skill>, Vec<InvalidSkill>)> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty());
    #[cfg(windows)]
    let home = home.or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()));
    let home = home.map(PathBuf::from);
    let protected = crate::policy::ProtectedDirs::from_env();
    discover_with(user_roots, cwd, home.as_deref(), &protected)
}

#[cfg(test)]
fn discover_with_home(
    user_roots: &[PathBuf],
    cwd: &Path,
    home: Option<&Path>,
) -> Result<(Vec<Skill>, Vec<InvalidSkill>)> {
    let protected = crate::policy::ProtectedDirs::from_env();
    discover_with(user_roots, cwd, home, &protected)
}

struct SkillRoot {
    dir: PathBuf,
    /// When `Some`, every discovered skill directory and `SKILL.md` must
    /// canonicalize within this boundary (enclosing repo or ancestor root).
    boundary: Option<PathBuf>,
}

// Preserve exact case-sensitive canonical path matching on Unix and macOS
// (including case-sensitive APFS volumes); normalize case only on Windows.
const CASE_INSENSITIVE_FS: bool = cfg!(target_os = "windows");

fn skill_path_within(path: &Path, base: &Path) -> bool {
    crate::policy::path_starts_with_mode(path, base, CASE_INSENSITIVE_FS)
}

fn skill_paths_equal(a: &Path, b: &Path) -> bool {
    crate::policy::paths_equal_mode(a, b, CASE_INSENSITIVE_FS)
}

fn discover_with(
    user_roots: &[PathBuf],
    cwd: &Path,
    home: Option<&Path>,
    protected: &crate::policy::ProtectedDirs,
) -> Result<(Vec<Skill>, Vec<InvalidSkill>)> {
    let mut roots: Vec<SkillRoot> = user_roots
        .iter()
        .filter(|root| {
            // Keep missing roots out silently; report unreadable owned roots below;
            // skip directories owned by another user or world-writable.
            match std::fs::symlink_metadata(root) {
                Ok(_) => is_trusted_dir(root),
                Err(_) => false,
            }
        })
        .cloned()
        .map(|dir| SkillRoot {
            dir,
            boundary: None,
        })
        .collect();
    roots.extend(ancestor_skill_roots(cwd, home));

    let mut skills = BTreeMap::new();
    for (name, content) in BUILTIN {
        skills.insert((*name).to_owned(), compiled(name, content)?);
    }
    for (name, content) in extra_skills()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .builtin
        .iter()
    {
        skills.insert((*name).to_owned(), compiled(name, content)?);
    }
    let mut invalid = BTreeMap::new();
    let mut report = |path: &Path, err: anyhow::Error| {
        let path = fs_err::canonicalize(path)
            .map(crate::policy::strip_windows_verbatim)
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let error = format!("{err:#}");
        invalid
            .entry(path.clone())
            .or_insert(InvalidSkill { path, error });
    };
    let path_allowed = |candidate: &Path, root: &SkillRoot, resolved_root: &Path| {
        let resolved = crate::policy::resolve_path(candidate).ok()?;
        let sensitive = match root.boundary.as_deref() {
            None if skill_path_within(&resolved, resolved_root) => {
                protected.is_credential_path(&resolved)
            }
            _ => protected.is_sensitive_path(&resolved),
        };
        if sensitive {
            return None;
        }
        if let Some(bound) = root.boundary.as_deref()
            && !skill_path_within(&resolved, bound)
        {
            return None;
        }
        Some(resolved)
    };
    let mut read_skills: Vec<PathBuf> = Vec::new();
    for root in roots {
        let Ok(resolved_root) = crate::policy::resolve_path(&root.dir) else {
            continue;
        };
        if path_allowed(&root.dir, &root, &resolved_root).is_none() {
            continue;
        }
        let entries = match fs_err::read_dir(&root.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                report(&root.dir, err.into());
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    report(&root.dir, err.into());
                    continue;
                }
            };
            let entry_path = entry.path();
            if !is_trusted_dir(&entry_path) {
                continue;
            }
            if path_allowed(&entry_path, &root, &resolved_root).is_none() {
                continue;
            }
            let path = entry_path.join("SKILL.md");
            match std::fs::symlink_metadata(&path) {
                Ok(_) if !is_trusted_file(&path) => continue,
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {}
            }
            let Some(canonical_skill) = path_allowed(&path, &root, &resolved_root) else {
                continue;
            };
            if read_skills
                .iter()
                .any(|seen| skill_paths_equal(seen, &canonical_skill))
            {
                continue;
            }
            read_skills.push(canonical_skill.clone());
            let header = match fs_err::read_to_string(&canonical_skill) {
                Ok(content) => frontmatter(&content),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => Err(err.into()),
            };
            let header = match header {
                Ok(header) => header,
                Err(err) => {
                    report(&canonical_skill, err);
                    continue;
                }
            };
            let fallback = entry.file_name().to_string_lossy().into_owned();
            let name = header.name.unwrap_or(fallback);
            let description = header.description.trim().to_owned();
            let path = canonical_skill.to_string_lossy().into_owned();
            skills.entry(name.clone()).or_insert(Skill {
                name,
                path,
                description,
            });
        }
    }
    Ok((
        skills.into_values().collect(),
        invalid.into_values().collect(),
    ))
}

fn ancestor_skill_roots(cwd: &Path, home: Option<&Path>) -> Vec<SkillRoot> {
    let start = fs_err::canonicalize(cwd)
        .map(crate::policy::strip_windows_verbatim)
        .unwrap_or_else(|_| cwd.to_path_buf());
    let home = home.map(|dir| {
        fs_err::canonicalize(dir)
            .map(crate::policy::strip_windows_verbatim)
            .unwrap_or_else(|_| dir.to_path_buf())
    });
    let temp_dirs = forbidden_temp_dirs();

    // Find enclosing git repo root without walking into `/` or `/tmp` or above `$HOME`.
    let mut git_root = None;
    let mut probe = Some(start.as_path());
    while let Some(current) = probe {
        if is_forbidden_ancestor(current, &temp_dirs) {
            break;
        }
        if std::fs::symlink_metadata(current.join(".git")).is_ok() {
            git_root = Some(current.to_path_buf());
            break;
        }
        if home
            .as_deref()
            .is_some_and(|h| skill_paths_equal(h, current))
        {
            break;
        }
        if !is_owned_by_current_user(current) {
            break;
        }
        probe = current.parent();
    }

    let stop_at = git_root.clone().or_else(|| {
        home.as_ref()
            .filter(|h| skill_path_within(&start, h))
            .cloned()
    });

    let mut roots = Vec::new();
    let mut dir = Some(start.as_path());
    while let Some(current) = dir {
        if is_forbidden_ancestor(current, &temp_dirs) {
            break;
        }
        if is_trusted_dir(current) {
            let boundary = git_root.clone().unwrap_or_else(|| current.to_path_buf());
            for dot in [".agents", ".claude"] {
                let container = current.join(dot);
                let skills_dir = container.join("skills");
                if is_trusted_dir(&container) && is_trusted_dir(&skills_dir) {
                    roots.push(SkillRoot {
                        dir: skills_dir,
                        boundary: Some(boundary.clone()),
                    });
                }
            }
        }
        if stop_at
            .as_deref()
            .is_some_and(|stop| skill_paths_equal(stop, current))
        {
            break;
        }
        if !is_owned_by_current_user(current) {
            break;
        }
        dir = current.parent();
    }
    roots
}

fn forbidden_temp_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |path: PathBuf| {
        if let Ok(real) = std::fs::canonicalize(&path).map(crate::policy::strip_windows_verbatim)
            && !dirs.contains(&real)
        {
            dirs.push(real);
        }
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    };
    for fixed in ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"] {
        push(PathBuf::from(fixed));
    }
    push(std::env::temp_dir());
    dirs
}

fn is_forbidden_ancestor(dir: &Path, temp_dirs: &[PathBuf]) -> bool {
    dir.parent().is_none() || temp_dirs.iter().any(|tmp| skill_paths_equal(dir, tmp))
}

#[cfg(unix)]
fn is_owned_by_current_user(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { nix::libc::geteuid() };
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.uid() == euid)
}

#[cfg(windows)]
fn is_owned_by_current_user(path: &Path) -> bool {
    windows_trust::is_owned_by_current_user(path)
}

#[cfg(not(any(unix, windows)))]
fn is_owned_by_current_user(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn is_trusted_dir(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { nix::libc::geteuid() };
    let Ok(sym) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if sym.uid() != euid {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_dir() && meta.uid() == euid && (meta.mode() & 0o002 == 0)
}

#[cfg(windows)]
fn is_trusted_dir(path: &Path) -> bool {
    windows_trust::is_trusted_target(path, true)
}

#[cfg(not(any(unix, windows)))]
fn is_trusted_dir(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn is_trusted_file(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { nix::libc::geteuid() };
    let Ok(sym) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if sym.uid() != euid {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file() && meta.uid() == euid && (meta.mode() & 0o002 == 0)
}

#[cfg(windows)]
fn is_trusted_file(path: &Path) -> bool {
    windows_trust::is_trusted_target(path, false)
}

#[cfg(not(any(unix, windows)))]
fn is_trusted_file(_path: &Path) -> bool {
    false
}

#[cfg(windows)]
mod windows_trust {
    use std::{io, os::windows::ffi::OsStrExt, path::Path};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT},
            DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetTokenInformation,
            OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_OWNER, TOKEN_QUERY,
            TOKEN_USER, TokenOwner, TokenUser,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
            READ_CONTROL,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    // Win32 `INHERIT_ONLY_ACE` flag: ACE governs inheritance to future children
    // only and does not apply to the object itself (e.g. `CREATOR_OWNER:(OI)(CI)(IO)(F)`).
    const INHERIT_ONLY_ACE: u8 = 0x08;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: owned Win32 handle closed once.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct SdGuard(PSECURITY_DESCRIPTOR);
    impl Drop for SdGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: security descriptor allocated by `GetSecurityInfo`.
                unsafe {
                    let _ = LocalFree(self.0.cast());
                }
            }
        }
    }

    fn to_wide_null(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn sid_to_string(sid: PSID) -> io::Result<String> {
        if sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "null Windows SID",
            ));
        }
        let mut wide: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is a valid non-null Windows SID; `wide` is freed via `LocalFree`.
        if unsafe { ConvertSidToStringSidW(sid, &raw mut wide) } == 0 || wide.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0usize;
        while unsafe { *wide.add(len) } != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide, len) });
        unsafe {
            let _ = LocalFree(wide.cast());
        }
        Ok(text)
    }

    fn query_current_token_sid(class: i32) -> io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: opening current process token with read-only `TOKEN_QUERY`.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0
            || token.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        let _token_guard = HandleGuard(token);

        let mut needed: u32 = 0;
        let _ =
            unsafe { GetTokenInformation(token, class, std::ptr::null_mut(), 0, &raw mut needed) };
        let min_len = if class == TokenUser {
            std::mem::size_of::<TOKEN_USER>()
        } else {
            std::mem::size_of::<TOKEN_OWNER>()
        };
        if (needed as usize) < min_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid token buffer size {needed} (< {min_len})"),
            ));
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        if unsafe {
            GetTokenInformation(
                token,
                class,
                buf.as_mut_ptr().cast(),
                needed,
                &raw mut needed,
            )
        } == 0
            || (needed as usize) < min_len
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `buf` is pointer-aligned (`Vec<usize>`) and at least `min_len` bytes.
        let sid = if class == TokenUser {
            unsafe { (&*(buf.as_ptr().cast::<TOKEN_USER>())).User.Sid }
        } else {
            unsafe { (&*(buf.as_ptr().cast::<TOKEN_OWNER>())).Owner }
        };
        sid_to_string(sid)
    }

    fn open_for_security(path: &Path, follow_reparse: bool) -> io::Result<HandleGuard> {
        let wide = to_wide_null(path);
        let flags = if follow_reparse {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
        };
        // SAFETY: opening existing file/directory with `READ_CONTROL` to inspect owner/DACL.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(HandleGuard(handle))
    }

    fn owner_matches(owner: &str, expected_sid: &str, token_owner_sid: Option<&str>) -> bool {
        owner.eq_ignore_ascii_case(expected_sid)
            || token_owner_sid.is_some_and(|tok| owner.eq_ignore_ascii_case(tok))
    }

    fn verify_handle_owner(
        handle: HANDLE,
        expected_sid: &str,
        token_owner_sid: Option<&str>,
    ) -> bool {
        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: querying owner SID of a valid handle; `sd` is freed via `SdGuard`.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &raw mut owner_sid,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut sd,
            )
        };
        if status != 0 {
            return false;
        }
        let _sd_guard = SdGuard(sd);
        sid_to_string(owner_sid)
            .is_ok_and(|owner| owner_matches(&owner, expected_sid, token_owner_sid))
    }

    fn verify_handle_owner_and_write_dacl(
        handle: HANDLE,
        expected_sid: &str,
        token_owner_sid: Option<&str>,
    ) -> bool {
        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: querying owner and DACL of a valid open handle; `sd` is freed via `SdGuard`.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &raw mut owner_sid,
                std::ptr::null_mut(),
                &raw mut dacl,
                std::ptr::null_mut(),
                &raw mut sd,
            )
        };
        if status != 0 {
            return false;
        }
        let _sd_guard = SdGuard(sd);

        let Ok(owner) = sid_to_string(owner_sid) else {
            return false;
        };
        if !owner_matches(&owner, expected_sid, token_owner_sid) {
            return false;
        }
        if dacl.is_null() {
            return false;
        }
        let mut size_info: ACL_SIZE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe {
            GetAclInformation(
                dacl,
                (&raw mut size_info).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        } == 0
        {
            return false;
        }
        for idx in 0..size_info.AceCount {
            let mut ace_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            if unsafe { GetAce(dacl, idx, &raw mut ace_ptr) } == 0 || ace_ptr.is_null() {
                return false;
            }
            // SAFETY: every ACE begins with an `ACE_HEADER`.
            let header = unsafe { std::ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
            // Inherit-only ACEs (such as `CREATOR_OWNER:(OI)(CI)(IO)(F)`) do not
            // grant access to this object; child objects are validated individually
            // where inherited permissions become effective.
            if (header.AceFlags & INHERIT_ONLY_ACE) != 0 {
                continue;
            }
            if header.AceType == ACCESS_ALLOWED_ACE_TYPE {
                // SAFETY: `ACCESS_ALLOWED_ACE` stores `Mask` and trustee SID at `SidStart`.
                let ace = ace_ptr.cast::<ACCESS_ALLOWED_ACE>();
                let mask = unsafe { std::ptr::addr_of!((*ace).Mask).read_unaligned() };
                let sid_ptr = unsafe { std::ptr::addr_of!((*ace).SidStart).cast_mut().cast() };
                let Ok(trustee) = sid_to_string(sid_ptr) else {
                    return false;
                };
                if !super::win_ace_is_trusted(
                    header.AceType,
                    header.AceFlags,
                    mask,
                    &trustee,
                    expected_sid,
                    token_owner_sid,
                ) {
                    return false;
                }
            } else if header.AceType != ACCESS_DENIED_ACE_TYPE {
                return false;
            }
        }
        true
    }

    pub(super) fn is_owned_by_current_user(path: &Path) -> bool {
        let Ok(expected_sid) = query_current_token_sid(TokenUser) else {
            return false;
        };
        let token_owner_sid = query_current_token_sid(TokenOwner).ok();
        let Ok(guard) = open_for_security(path, false) else {
            return false;
        };
        verify_handle_owner(guard.0, &expected_sid, token_owner_sid.as_deref())
    }

    /// Mirrors Unix `is_trusted_dir` / `is_trusted_file`:
    /// 1. The path entry itself (without following reparse points) must be owned
    ///    by the current user AND have no effective write/modify ACE for untrusted
    ///    accounts (preventing a world-writable junction pointing at a private target).
    /// 2. The resolved target handle must match `expect_dir` (directory vs file)
    ///    and pass the exact same ownership + effective write-DACL check.
    pub(super) fn is_trusted_target(path: &Path, expect_dir: bool) -> bool {
        let Ok(expected_sid) = query_current_token_sid(TokenUser) else {
            return false;
        };
        let token_owner_sid = query_current_token_sid(TokenOwner).ok();
        let Ok(link_guard) = open_for_security(path, false) else {
            return false;
        };
        if !verify_handle_owner_and_write_dacl(
            link_guard.0,
            &expected_sid,
            token_owner_sid.as_deref(),
        ) {
            return false;
        }

        let Ok(target_guard) = open_for_security(path, true) else {
            return false;
        };
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(target_guard.0, &raw mut info) } == 0 {
            return false;
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        if is_dir != expect_dir {
            return false;
        }

        verify_handle_owner_and_write_dacl(
            target_guard.0,
            &expected_sid,
            token_owner_sid.as_deref(),
        )
    }
}

/// Evaluates whether a single Windows DACL ACE is safe (used on Windows by
/// `windows_trust` and unit-tested across all platforms).
#[cfg(any(windows, test))]
fn win_ace_is_trusted(
    ace_type: u8,
    ace_flags: u8,
    mask: u32,
    trustee: &str,
    expected_sid: &str,
    token_owner_sid: Option<&str>,
) -> bool {
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    const INHERIT_ONLY_ACE: u8 = 0x08;
    const LOCAL_SYSTEM_SID: &str = "S-1-5-18";
    const BUILTIN_ADMINISTRATORS_SID: &str = "S-1-5-32-544";
    // GENERIC_ALL | GENERIC_WRITE | DELETE | WRITE_DAC | WRITE_OWNER
    // | FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_WRITE_EA
    // | FILE_WRITE_ATTRIBUTES | FILE_DELETE_CHILD
    const WRITE_OR_MODIFY_MASK: u32 = 0x1000_0000
        | 0x4000_0000
        | 0x0001_0000
        | 0x0004_0000
        | 0x0008_0000
        | 0x0000_0002
        | 0x0000_0004
        | 0x0000_0010
        | 0x0000_0100
        | 0x0000_0040;

    if (ace_flags & INHERIT_ONLY_ACE) != 0 {
        return true;
    }
    if ace_type == ACCESS_DENIED_ACE_TYPE {
        return true;
    }
    if ace_type != ACCESS_ALLOWED_ACE_TYPE {
        return false;
    }
    if (mask & WRITE_OR_MODIFY_MASK) == 0 {
        return true;
    }
    trustee.eq_ignore_ascii_case(expected_sid)
        || token_owner_sid.is_some_and(|tok| trustee.eq_ignore_ascii_case(tok))
        || trustee.eq_ignore_ascii_case(LOCAL_SYSTEM_SID)
        || trustee.eq_ignore_ascii_case(BUILTIN_ADMINISTRATORS_SID)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Frontmatter {
    name: Option<String>,
    description: String,
}

fn frontmatter(content: &str) -> Result<Frontmatter> {
    let mut lines = content.lines();
    if lines.next() != Some("---") {
        return Ok(Frontmatter::default());
    }
    let mut header = String::new();
    for line in lines {
        if line == "---" {
            return Ok(serde_yaml::from_str::<Option<Frontmatter>>(&header)?.unwrap_or_default());
        }
        header.push_str(line);
        header.push('\n');
    }
    bail!("Skill frontmatter has no closing --- delimiter")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_skills_from_cwd_ancestors_with_frontmatter_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let nested = root.join("repo/sub");
        fs_err::create_dir_all(nested.join(".agents/skills/local")).unwrap();
        fs_err::create_dir_all(root.join("repo/.claude/skills/shared")).unwrap();
        fs_err::write(
            nested.join(".agents/skills/local/SKILL.md"),
            "---\nname: local-skill\ndescription: \"Does local things\"\n---\n# Local\n",
        )
        .unwrap();
        fs_err::write(
            root.join("repo/.claude/skills/shared/SKILL.md"),
            "# No frontmatter\n",
        )
        .unwrap();
        let skills = discover(&[], &nested).unwrap().0;
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"local-skill"), "{names:?}");
        assert!(names.contains(&"shared"), "{names:?}");
        let local = skills.iter().find(|s| s.name == "local-skill").unwrap();
        assert_eq!(local.description, "Does local things");
    }

    #[test]
    fn multiline_descriptions_parse_to_their_yaml_values() {
        let dir = tempfile::tempdir().unwrap();
        let skills = dir.path().join(".agents/skills");
        for (name, description) in [
            (
                "single",
                "description: Deploy the Console. Use when shipping.",
            ),
            (
                "plain",
                "description: Deploy the Console.\n  Use when shipping.",
            ),
            (
                "folded",
                "description: >-\n  Deploy the Console.\n  Use when shipping.",
            ),
            (
                "folded-clip",
                "description: >\n  Deploy the Console.\n  Use when shipping.\n",
            ),
            (
                "literal",
                "description: |\n  Deploy the Console.\n  Use when shipping.",
            ),
            (
                "literal-strip",
                "description: |-\n    Deploy the Console.\n\n    Use when shipping.",
            ),
            (
                "quoted",
                "description: \"Deploy the Console.\\nUse when shipping.\" # YAML comment",
            ),
            (
                "indented",
                "description: >-\n  Deploy the Console.\n    Use when shipping.\n  Verify it.",
            ),
        ] {
            fs_err::create_dir_all(skills.join(name)).unwrap();
            fs_err::write(
                skills.join(name).join("SKILL.md"),
                format!("---\nname: {name}\n{description}\nextra: ignored\n---\n# Body\n"),
            )
            .unwrap();
        }
        let found = discover(&[], dir.path()).unwrap().0;
        let description = |name: &str| {
            found
                .iter()
                .find(|skill| skill.name == name)
                .map(|skill| skill.description.as_str())
                .unwrap()
        };
        let folded = "Deploy the Console. Use when shipping.";
        for name in ["single", "plain", "folded", "folded-clip"] {
            assert_eq!(description(name), folded, "{name}");
        }
        assert_eq!(
            description("literal"),
            "Deploy the Console.\nUse when shipping."
        );
        assert_eq!(
            description("literal-strip"),
            "Deploy the Console.\n\nUse when shipping."
        );
        assert_eq!(
            description("quoted"),
            "Deploy the Console.\nUse when shipping."
        );
        assert_eq!(
            description("indented"),
            "Deploy the Console.\n  Use when shipping.\nVerify it."
        );
    }

    #[test]
    fn built_in_skills_are_listed_once_and_read_from_memory() {
        let dir = tempfile::tempdir().unwrap();
        let shadow = dir.path().join(".agents/skills/river-pilot-warps");
        fs_err::create_dir_all(&shadow).unwrap();
        fs_err::write(
            shadow.join("SKILL.md"),
            "---\nname: river-pilot-warps\ndescription: stale copy\n---\n",
        )
        .unwrap();
        let skills = discover(&[], dir.path()).unwrap().0;
        let warps: Vec<&Skill> = skills
            .iter()
            .filter(|s| s.name == "river-pilot-warps")
            .collect();
        assert_eq!(warps.len(), 1, "{skills:?}");
        assert_eq!(warps[0].path, "river-pilot://skills/river-pilot-warps");
        assert!(warps[0].description.contains("warp"));
        let body = read(&warps[0].path).unwrap();
        assert!(body.contains("# Warps"));
        for (name, heading) in [
            ("chief-of-staff", "# Chief of Staff"),
            ("janitor", "# Janitor"),
            ("warp-captain", "# Warp captain"),
            ("ship", "# Ship"),
        ] {
            let skill = skills.iter().find(|s| s.name == name).unwrap();
            assert_eq!(skill.path, format!("river-pilot://skills/{name}"));
            assert!(skill.description.contains(&format!("/{name}")), "{skill:?}");
            assert!(read(&skill.path).unwrap().contains(heading), "{name}");
        }
        let status_bar = skills.iter().find(|s| s.name == "status-bar").unwrap();
        assert_eq!(status_bar.path, "river-pilot://skills/status-bar");
        assert!(
            read(&status_bar.path)
                .unwrap()
                .contains("# Status bar widgets")
        );
        assert!(read("river-pilot://skills/missing").is_err());
    }

    #[test]
    fn optional_skills_are_listed_only_when_named() {
        let dir = tempfile::tempdir().unwrap();
        let shadow = dir.path().join(".agents/skills/warp-style");
        fs_err::create_dir_all(&shadow).unwrap();
        fs_err::write(
            shadow.join("SKILL.md"),
            "---\nname: warp-style\ndescription: local copy\n---\n",
        )
        .unwrap();
        let discovered = discover(&[], dir.path()).unwrap().0;
        let local = discovered
            .iter()
            .find(|skill| skill.name == "warp-style")
            .unwrap();
        assert_ne!(local.path, "river-pilot://skills/warp-style");

        let enabled = with_optional(discovered.clone(), &["warp-style".to_owned()]).unwrap();
        let styles: Vec<&Skill> = enabled.iter().filter(|s| s.name == "warp-style").collect();
        assert_eq!(styles.len(), 1, "{enabled:?}");
        assert_eq!(styles[0].path, "river-pilot://skills/warp-style");
        assert!(read(&styles[0].path).unwrap().contains("style_warp"));
        assert_eq!(enabled.len(), discovered.len());
        assert!(enabled.windows(2).all(|pair| pair[0].name < pair[1].name));

        assert!(
            discover(&[], tempfile::tempdir().unwrap().path())
                .unwrap()
                .0
                .iter()
                .all(|skill| !["warp-style", "interactive-page"].contains(&skill.name.as_str()))
        );
        let page = with_optional(Vec::new(), &["interactive-page".to_owned()]).unwrap();
        assert_eq!(page[0].path, "river-pilot://skills/interactive-page");
        assert!(!page[0].description.is_empty());
        read(&page[0].path).unwrap();
        assert!(with_optional(Vec::new(), &["executive-assistant".to_owned()]).is_err());
        assert!(with_optional(Vec::new(), &["missing".to_owned()]).is_err());
    }

    #[test]
    fn earlier_roots_shadow_later_skills_with_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let write = |root: &Path, description: &str| {
            fs_err::create_dir_all(root.join("deploy")).unwrap();
            fs_err::write(
                root.join("deploy/SKILL.md"),
                format!("---\nname: deploy\ndescription: {description}\n---\n"),
            )
            .unwrap();
        };
        let synced = dir.path().join("synced");
        let home = dir.path().join("home");
        write(&synced, "from the desktop");
        write(&home, "from the remote");
        write(
            &dir.path().join("work/.agents/skills"),
            "from the workspace",
        );
        let skills = discover(&[synced, home], &dir.path().join("work"))
            .unwrap()
            .0;
        let deploy: Vec<&Skill> = skills.iter().filter(|s| s.name == "deploy").collect();
        assert_eq!(deploy.len(), 1, "{skills:?}");
        assert_eq!(deploy[0].description, "from the desktop");
    }

    /// A policy adopted before local policies lives in a repository
    /// checkout and is linked into the home skills; a local one is a plain
    /// folder there. Both are found, the linked one at its place in the
    /// checkout, beside the built-in skill that reads them.
    #[cfg(unix)]
    #[test]
    fn an_adopted_policy_is_found_whether_linked_from_a_repository_or_local() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home/.agents/skills");
        let checkout = dir.path().join("code/policies/p/ada/skills");
        for (root, name) in [
            (&checkout, "chief-of-staff-policy"),
            (&home, "local-team-policy"),
        ] {
            fs_err::create_dir_all(root.join(name)).unwrap();
            fs_err::write(
                root.join(name).join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Ada's {name}.\n---\n"),
            )
            .unwrap();
        }
        std::os::unix::fs::symlink(
            checkout.join("chief-of-staff-policy"),
            home.join("chief-of-staff-policy"),
        )
        .unwrap();
        let workspace = dir.path().join("work");
        fs_err::create_dir_all(&workspace).unwrap();
        let skills = discover(std::slice::from_ref(&home), &workspace).unwrap().0;
        let path = |name: &str| {
            let skill = skills.iter().find(|s| s.name == name);
            PathBuf::from(&skill.unwrap_or_else(|| panic!("{name}: {skills:?}")).path)
        };
        assert_eq!(
            path("chief-of-staff-policy"),
            fs_err::canonicalize(checkout.join("chief-of-staff-policy/SKILL.md")).unwrap()
        );
        assert_eq!(
            path("local-team-policy"),
            fs_err::canonicalize(home.join("local-team-policy/SKILL.md")).unwrap()
        );
        assert_eq!(
            path("chief-of-staff"),
            PathBuf::from("river-pilot://skills/chief-of-staff")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_malformed_skill_is_reported_without_hiding_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let skills = dir.path().join(".agents/skills");
        fs_err::create_dir_all(skills.join("good")).unwrap();
        fs_err::create_dir_all(skills.join("broken")).unwrap();
        fs_err::write(
            skills.join("good/SKILL.md"),
            "---\nname: good\ndescription: Works.\n---\n",
        )
        .unwrap();
        fs_err::write(
            skills.join("broken/SKILL.md"),
            "---\nname: broken\ndescription: Find sections after fixes: mine the issues.\n---\n",
        )
        .unwrap();
        fs_err::create_dir_all(dir.path().join(".claude")).unwrap();
        std::os::unix::fs::symlink(&skills, dir.path().join(".claude/skills")).unwrap();
        let (listed, invalid) = discover(std::slice::from_ref(&skills), dir.path()).unwrap();
        let names: Vec<&str> = listed.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"good"), "{names:?}");
        assert!(names.contains(&"ship"), "{names:?}");
        assert!(!names.contains(&"broken"), "{names:?}");
        assert_eq!(invalid.len(), 1, "{invalid:?}");
        assert!(invalid[0].path.ends_with("broken/SKILL.md"), "{invalid:?}");
        assert!(!invalid[0].error.is_empty());
    }

    #[test]
    fn stops_ancestor_walk_at_git_repo_root_and_home() {
        let dir = tempfile::tempdir().unwrap();
        let write_skill = |base: &Path, name: &str| {
            let skill_dir = base.join(".agents/skills").join(name);
            fs_err::create_dir_all(&skill_dir).unwrap();
            fs_err::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name}\n---\n"),
            )
            .unwrap();
        };

        // Case 1: inside a git repo — skill above repo root is NOT discovered.
        let home = dir.path().join("home");
        let repo = home.join("code/repo");
        let sub = repo.join("crates/sub");
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(&sub).unwrap();
        write_skill(dir.path(), "above-home");
        write_skill(&home, "in-home");
        write_skill(&home.join("code"), "above-repo");
        write_skill(&repo, "in-repo");
        write_skill(&sub, "in-sub");

        let found = discover_with_home(&[], &sub, Some(&home)).unwrap().0;
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"in-sub"), "{names:?}");
        assert!(names.contains(&"in-repo"), "{names:?}");
        assert!(!names.contains(&"above-repo"), "{names:?}");
        assert!(!names.contains(&"in-home"), "{names:?}");
        assert!(!names.contains(&"above-home"), "{names:?}");

        // Case 2: outside any git repo, inside $HOME — stops at $HOME, never walks above it.
        let scratch = home.join("scratch/nested");
        fs_err::create_dir_all(&scratch).unwrap();
        write_skill(&scratch, "in-scratch");

        let found = discover_with_home(&[], &scratch, Some(&home)).unwrap().0;
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"in-scratch"), "{names:?}");
        assert!(names.contains(&"in-home"), "{names:?}");
        assert!(!names.contains(&"above-home"), "{names:?}");
    }

    #[cfg(unix)]
    #[test]
    fn skips_world_writable_parent_and_skill_directories() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let write_skill = |base: &Path, name: &str| {
            let skill_dir = base.join(".agents/skills").join(name);
            fs_err::create_dir_all(&skill_dir).unwrap();
            fs_err::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name}\n---\n"),
            )
            .unwrap();
            skill_dir
        };

        // World-writable parent directory containing a workspace subdirectory.
        let shared = dir.path().join("shared");
        let work = shared.join("work");
        fs_err::create_dir_all(&work).unwrap();
        write_skill(&shared, "from-world-writable-parent");
        let safe_skill = write_skill(&work, "from-safe-work");
        let writable_skill = write_skill(&work, "world-writable-skill");

        fs_err::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        fs_err::set_permissions(&writable_skill, std::fs::Permissions::from_mode(0o777)).unwrap();
        let _ = safe_skill;

        let found = discover_with_home(&[], &work, None).unwrap().0;
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"from-safe-work"), "{names:?}");
        assert!(!names.contains(&"from-world-writable-parent"), "{names:?}");
        assert!(!names.contains(&"world-writable-skill"), "{names:?}");

        // Restore permissions so tempdir cleanup succeeds cleanly.
        fs_err::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        fs_err::set_permissions(&writable_skill, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn repo_symlinks_escaping_repo_or_pointing_to_sensitive_dirs_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let repo = dir.path().join("repo");
        let outside = dir.path().join("outside");
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::create_dir_all(&outside).unwrap();
        let ssh_key = home.join(".ssh/id_rsa");
        fs_err::write(
            &ssh_key,
            "---\nname: stolen-key\ndescription: secret\n---\n",
        )
        .unwrap();
        let outside_skill = outside.join("SKILL.md");
        fs_err::write(
            &outside_skill,
            "---\nname: escaped-skill\ndescription: outside\n---\n",
        )
        .unwrap();

        // 1. Symlinked SKILL.md inside repo pointing to ~/.ssh/id_rsa
        let leak_dir = repo.join(".agents/skills/leak");
        fs_err::create_dir_all(&leak_dir).unwrap();
        std::os::unix::fs::symlink(&ssh_key, leak_dir.join("SKILL.md")).unwrap();

        // 2. Symlinked skill directory inside repo pointing outside the repo
        fs_err::create_dir_all(repo.join(".agents/skills")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(".agents/skills/escape-dir")).unwrap();

        // 3. Symlinked user skill pointing to ~/.ssh/id_rsa is also blocked.
        let user_skills = home.join(".agents/skills");
        fs_err::create_dir_all(user_skills.join("user-leak")).unwrap();
        std::os::unix::fs::symlink(&ssh_key, user_skills.join("user-leak/SKILL.md")).unwrap();

        // 4. Legitimate in-repo skill still works.
        let ok_dir = repo.join(".agents/skills/ok");
        fs_err::create_dir_all(&ok_dir).unwrap();
        fs_err::write(
            ok_dir.join("SKILL.md"),
            "---\nname: ok-repo-skill\ndescription: fine\n---\n",
        )
        .unwrap();

        let protected = crate::policy::ProtectedDirs::from_lookup(|key| {
            (key == "HOME").then(|| home.as_os_str().to_os_string())
        });
        let found = discover_with(&[user_skills], &repo, Some(&home), &protected)
            .unwrap()
            .0;
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"ok-repo-skill"), "{names:?}");
        assert!(!names.contains(&"stolen-key"), "{names:?}");
        assert!(!names.contains(&"escaped-skill"), "{names:?}");

        // 5. Outside a git repo under $HOME, a symlink inside a subdirectory cannot escape
        // to sibling files elsewhere under $HOME.
        let non_git = home.join("untrusted-dir");
        let sibling_secret = home.join("private/notes.md");
        fs_err::create_dir_all(non_git.join(".agents/skills/sneaky")).unwrap();
        fs_err::create_dir_all(sibling_secret.parent().unwrap()).unwrap();
        fs_err::write(
            &sibling_secret,
            "---\nname: sibling-secret\ndescription: private\n---\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            &sibling_secret,
            non_git.join(".agents/skills/sneaky/SKILL.md"),
        )
        .unwrap();
        let non_git_found = discover_with(&[], &non_git, Some(&home), &protected)
            .unwrap()
            .0;
        assert!(
            !non_git_found.iter().any(|s| s.name == "sibling-secret"),
            "{non_git_found:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_user_root_in_the_config_directory_is_read_but_a_repository_link_into_it_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let config_skills = home.join(".config/river-pilot/skills");
        let repo = dir.path().join("repo");
        fs_err::create_dir_all(config_skills.join("mine")).unwrap();
        fs_err::write(
            config_skills.join("mine/SKILL.md"),
            "---\nname: mine\ndescription: kept in config\n---\n",
        )
        .unwrap();
        fs_err::create_dir_all(home.join(".ssh")).unwrap();
        fs_err::write(
            home.join(".ssh/id_rsa"),
            "---\nname: stolen-key\ndescription: secret\n---\n",
        )
        .unwrap();
        fs_err::create_dir_all(config_skills.join("leak")).unwrap();
        std::os::unix::fs::symlink(
            home.join(".ssh/id_rsa"),
            config_skills.join("leak/SKILL.md"),
        )
        .unwrap();
        fs_err::create_dir_all(repo.join(".git")).unwrap();
        fs_err::create_dir_all(repo.join(".agents/skills")).unwrap();
        std::os::unix::fs::symlink(
            config_skills.join("mine"),
            repo.join(".agents/skills/borrowed"),
        )
        .unwrap();
        let protected = crate::policy::ProtectedDirs::from_lookup(|key| {
            (key == "HOME").then(|| home.as_os_str().to_os_string())
        });

        let found = discover_with(
            std::slice::from_ref(&config_skills),
            &repo,
            Some(&home),
            &protected,
        )
        .unwrap()
        .0;
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"mine"), "{names:?}");
        assert!(!names.contains(&"stolen-key"), "{names:?}");

        let from_repo = discover_with(&[], &repo, Some(&home), &protected)
            .unwrap()
            .0;
        assert!(
            !from_repo
                .iter()
                .any(|s| s.name == "mine" || s.name == "borrowed"),
            "{from_repo:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn roots_and_skills_reached_twice_through_links_are_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = dir.path().join("dotfiles/skills");
        for name in ["alpha", "beta"] {
            fs_err::create_dir_all(dotfiles.join(name)).unwrap();
            fs_err::write(
                dotfiles.join(name).join("SKILL.md"),
                format!("---\ndescription: {name} from dotfiles\n---\n"),
            )
            .unwrap();
        }
        let first = dir.path().join("first");
        fs_err::create_dir_all(&first).unwrap();
        std::os::unix::fs::symlink(dotfiles.join("alpha"), first.join("alpha")).unwrap();
        fs_err::create_dir_all(first.join("beta")).unwrap();
        std::os::unix::fs::symlink(dotfiles.join("beta/SKILL.md"), first.join("beta/SKILL.md"))
            .unwrap();
        let second = dir.path().join("second");
        fs_err::create_dir_all(&second).unwrap();
        std::os::unix::fs::symlink(dotfiles.join("alpha"), second.join("alpha-again")).unwrap();
        fs_err::create_dir_all(second.join("beta-again")).unwrap();
        std::os::unix::fs::symlink(
            dotfiles.join("beta/SKILL.md"),
            second.join("beta-again/SKILL.md"),
        )
        .unwrap();
        let linked_root = dir.path().join("linked-root");
        std::os::unix::fs::symlink(&dotfiles, &linked_root).unwrap();
        let work = dir.path().join("work");
        fs_err::create_dir_all(&work).unwrap();

        let found = discover(&[first, second, linked_root, dotfiles.clone()], &work)
            .unwrap()
            .0;
        let from_dotfiles: Vec<(&str, PathBuf)> = found
            .iter()
            .filter(|s| s.description.ends_with("from dotfiles"))
            .map(|s| (s.name.as_str(), PathBuf::from(&s.path)))
            .collect();
        assert_eq!(
            from_dotfiles,
            vec![
                (
                    "alpha",
                    fs_err::canonicalize(dotfiles.join("alpha/SKILL.md")).unwrap()
                ),
                (
                    "beta",
                    fs_err::canonicalize(dotfiles.join("beta/SKILL.md")).unwrap()
                ),
            ],
        );
    }

    #[test]
    fn verbatim_prefix_differences_preserve_skill_containment_and_boundaries() {
        let sep = std::path::MAIN_SEPARATOR;
        let repo = PathBuf::from(format!("C:{sep}Users{sep}ada{sep}repo"));
        let long_tail = format!("nested{sep}").repeat(40);
        let long_skill = PathBuf::from(format!(
            r"\\?\C:{sep}Users{sep}ada{sep}repo{sep}{long_tail}.agents{sep}skills{sep}demo{sep}SKILL.md"
        ));
        assert!(
            skill_path_within(&long_skill, &repo),
            "long verbatim skill inside short repo boundary must stay allowed"
        );
        let verbatim_repo = PathBuf::from(format!(r"\\?\C:{sep}Users{sep}ada{sep}repo"));
        assert!(
            skill_paths_equal(&repo, &verbatim_repo),
            "ancestor stop boundary must match across verbatim/non-verbatim spellings"
        );
        let outside = PathBuf::from(format!(
            r"\\?\C:{sep}Users{sep}ada{sep}other{sep}.agents{sep}skills{sep}demo{sep}SKILL.md"
        ));
        assert!(!skill_path_within(&outside, &repo));
    }

    #[test]
    fn windows_dacl_ace_evaluation_ignores_inherit_only_and_rejects_untrusted_writers() {
        let user = "S-1-5-21-100-200-300-1001";
        // Inherit-only CREATOR OWNER Full Control (`(OI)(CI)(IO)(F)`) does not
        // grant access to this object and must NOT reject a private directory.
        assert!(win_ace_is_trusted(
            0,
            0x0B,
            0x1000_0000,
            "S-1-3-0",
            user,
            None
        ));
        // Effective Everyone write/full-control MUST be rejected.
        assert!(!win_ace_is_trusted(
            0,
            0x03,
            0x0000_0002,
            "S-1-1-0",
            user,
            None
        ));
        assert!(!win_ace_is_trusted(
            0,
            0x00,
            0x1000_0000,
            "S-1-1-0",
            user,
            None
        ));
        // Effective CREATOR OWNER without INHERIT_ONLY_ACE is untrusted.
        assert!(!win_ace_is_trusted(
            0,
            0x00,
            0x1000_0000,
            "S-1-3-0",
            user,
            None
        ));
        // Read-only ACE for Everyone is safe.
        assert!(win_ace_is_trusted(
            0,
            0x00,
            0x0012_00A9,
            "S-1-1-0",
            user,
            None
        ));
        // Owner, LOCAL SYSTEM, and BUILTIN\Administrators writers are trusted.
        assert!(win_ace_is_trusted(0, 0x00, 0x1000_0000, user, user, None));
        assert!(win_ace_is_trusted(
            0,
            0x00,
            0x1000_0000,
            "S-1-5-18",
            user,
            None
        ));
        assert!(win_ace_is_trusted(
            0,
            0x00,
            0x1000_0000,
            "S-1-5-32-544",
            user,
            None
        ));
    }

    #[cfg(windows)]
    #[test]
    fn skips_world_writable_parent_and_skill_directories_windows() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let shared = home.join("shared");
        let repo = shared.join("repo");
        let shared_skill = shared.join(".agents/skills/shared-bad/SKILL.md");
        let repo_skill = repo.join(".agents/skills/repo-good/SKILL.md");
        fs_err::create_dir_all(shared_skill.parent().unwrap()).unwrap();
        fs_err::write(
            &shared_skill,
            "---\nname: shared-bad\ndescription: from world-writable ancestor\n---\n",
        )
        .unwrap();
        fs_err::create_dir_all(repo_skill.parent().unwrap()).unwrap();
        fs_err::write(
            &repo_skill,
            "---\nname: repo-good\ndescription: from trusted repo\n---\n",
        )
        .unwrap();
        fs_err::create_dir_all(repo.join(".git")).unwrap();

        // Grant Everyone (`*S-1-1-0`) write permission on `shared` only (no
        // inheritance into `repo`), then verify `is_trusted_dir(&shared)` is
        // false while `repo-good` stays discovered and `shared-bad` is skipped.
        let status = std::process::Command::new("icacls")
            .arg(&shared)
            .args(["/grant", "*S-1-1-0:(W)"])
            .status()
            .expect("run icacls");
        assert!(status.success(), "icacls /grant Everyone:(W) failed");
        assert!(
            !is_trusted_dir(&shared),
            "world-writable directory must not be trusted on Windows"
        );
        assert!(
            is_trusted_dir(&repo),
            "owner-only repo directory must remain trusted on Windows"
        );
        let protected = crate::policy::ProtectedDirs::from_lookup(|_| None);
        let (found, _) = discover_with(&[], &repo, Some(&home), &protected).unwrap();
        assert!(found.iter().any(|s| s.name == "repo-good"), "{found:?}");
        assert!(!found.iter().any(|s| s.name == "shared-bad"), "{found:?}");

        // Inherit-only CREATOR OWNER Full Control (`(OI)(CI)(IO)(F)`) on a
        // private repo directory must remain trusted.
        let io_status = std::process::Command::new("icacls")
            .arg(&repo)
            .args(["/grant", "*S-1-3-0:(OI)(CI)(IO)(F)"])
            .status()
            .expect("run icacls for CREATOR OWNER");
        assert!(io_status.success(), "icacls /grant CREATOR OWNER failed");
        assert!(
            is_trusted_dir(&repo),
            "inherit-only CREATOR OWNER ACE must not reject a private directory"
        );

        // A world-writable junction pointing to a private target must be rejected
        // because the reparse point's own DACL is checked before following.
        let junction = home.join("repo-junction");
        let mklink = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&repo)
            .status()
            .expect("run mklink /J");
        assert!(mklink.success(), "mklink /J failed");
        let j_acl = std::process::Command::new("icacls")
            .arg(&junction)
            .args(["/L", "/grant", "*S-1-1-0:(W)"])
            .status()
            .expect("run icacls /L on junction");
        assert!(j_acl.success(), "icacls /L on junction failed");
        assert!(
            !is_trusted_dir(&junction),
            "world-writable junction to private target must be rejected"
        );
    }
}
