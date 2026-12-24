//! Each thread's tools get a `TMPDIR` of their own (`thread_dir`), in a root
//! only this user can create things in.
//!
//! The root is `/tmp/river-pilot-<8 random hex>`, made by mkdir's atomic create
//! with mode 0700 and checked to be a directory of this user's that no other
//! user can enter. A random name cannot be taken first by another user, as a
//! fixed `/tmp/river-pilot-<uid>` could be, which would leave every tool of this
//! user's without a `TMPDIR`. Its name is kept in a record beside the data,
//! so it outlives a restart.
//!
//! Nothing is assumed to still exist: `systemd-tmpfiles` ages `/tmp` out.
//! Before each tool run the root, then the thread's directory, are made
//! again when they vanished: the root under its old name when that is still
//! free (mkdir succeeds only for a name no one holds, so what it makes is
//! this user's), else under a new one.
//!
//! The paths stay short so a Unix socket a tool makes in its `TMPDIR` fits:
//! macOS limits `sun_path` to 104 bytes, and ssh-agent's
//! `ssh-XXXXXXXXXXXX/agent.<pid>` alone takes up to 30. A thread's directory
//! is named by the first 13 characters of its id (`key`), and the root sits
//! in `/tmp`, not in macOS's per-user temporary directory, whose path is 50
//! bytes before anything of River Pilot's.

#[cfg(unix)]
use std::os::unix::{
    ffi::OsStrExt as _,
    fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _},
};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::{Context as _, Result, bail, ensure};

/// Where a build that ships makes its root: `/tmp`, or on Windows, which has
/// none, the user's own temporary directory. That one goes by its full name:
/// `TEMP` may give a short one (`RUNNER~1`) or other letter case, and not the
/// same at every start, which would lose the recorded root.
pub fn default_parent() -> PathBuf {
    if cfg!(windows) {
        full_name(std::env::temp_dir())
    } else {
        PathBuf::from("/tmp")
    }
}

fn full_name(given: PathBuf) -> PathBuf {
    std::fs::canonicalize(&given)
        .map(crate::policy::strip_windows_verbatim)
        .ok()
        // Else the given name, which may be a short one that fits.
        .filter(|full| fits(full))
        .unwrap_or(given)
}

/// Whether a thread's directory in `parent` has a path that programs on
/// Windows can use. Most stop at 260 characters there, and a directory must
/// leave 12 of them for the name of a file in it.
fn fits(parent: &Path) -> bool {
    const ADDED: usize = 1 + PREFIX.len() + RANDOM + 1 + KEY_LEN;
    !cfg!(windows) || parent.to_string_lossy().encode_utf16().count() + ADDED < 248
}

/// A root's name: this, then `RANDOM` lowercase hex digits.
const PREFIX: &str = "river-pilot-";
const RANDOM: usize = 8;
/// The characters of a thread id that name its directory: its first two
/// groups, `xxxxxxxx-xxxx`, 48 random bits.
pub const KEY_LEN: usize = 13;

/// The name of `thread_id`'s directory under a root.
pub fn key(thread_id: &str) -> &str {
    thread_id.get(..KEY_LEN).unwrap_or(thread_id)
}

/// Whether `name` is a thread directory's name (`key`), not something else
/// in the root.
pub fn is_key(name: &str) -> bool {
    name.len() == KEY_LEN
        && name.char_indices().all(|(index, character)| {
            if index == 8 {
                character == '-'
            } else {
                character.is_ascii_hexdigit()
            }
        })
}

/// Makes `thread_id`'s `TMPDIR`, and the root it is in when that vanished or
/// cannot be this user's, and returns it. `parent` is where a new root is
/// made (`default_parent` in a build that ships) and `record` the file that names
/// the root.
pub fn thread_dir(parent: &Path, record: &Path, thread_id: &str) -> Result<PathBuf> {
    let dir = root(parent, record)?.join(key(thread_id));
    private_dir(&dir)?;
    Ok(dir)
}

/// The root `record` names, made again under that name when it vanished and
/// the name is free; otherwise a new root under `parent`, which `record`
/// then names. None is made where its path would be too long: commands then
/// run with the directory they inherit.
pub fn root(parent: &Path, record: &Path) -> Result<PathBuf> {
    ensure!(
        fits(parent),
        "the path of {} is too long for a private directory in it",
        parent.display()
    );
    // One root per record even when several tools start at once.
    static MAKING: Mutex<()> = Mutex::new(());
    let _making = MAKING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(root) = recorded(parent, record)
        && private_dir(&root).is_ok()
    {
        return Ok(root);
    }
    let root = new_root(parent)?;
    write_record(record, &root)?;
    Ok(root)
}

/// The root `record` names, while it is still a directory only this user can
/// enter: what a sweep lists. Never makes one.
pub fn existing_root(parent: &Path, record: &Path) -> Option<PathBuf> {
    let root = recorded(parent, record)?;
    let canon_parent = std::fs::canonicalize(parent).ok()?;
    let name = root.file_name()?;
    open_private_dir_under(&canon_parent, name).ok()?;
    Some(root)
}

/// Like [`existing_root`], returning the canonicalized logical root path
/// (`<canonical(parent)>/<name>`) paired with the verified open handle to the
/// root directory itself so callers can anchor reads without a path-swap race
/// during or after verification.
pub fn open_existing_root(parent: &Path, record: &Path) -> Option<(PathBuf, std::fs::File)> {
    let root = recorded(parent, record)?;
    let name = root.file_name()?;
    let canon_parent = std::fs::canonicalize(parent).ok()?;
    let dir = open_private_dir_under(&canon_parent, name).ok()?;
    Some((canon_parent.join(name), dir))
}

/// The root `record` names, when it is one this module could have made:
/// `PREFIX` and `RANDOM` hex digits directly in `parent`. Anything else in
/// the record is never used, made or checked.
fn recorded(parent: &Path, record: &Path) -> Option<PathBuf> {
    let text = fs_err::read_to_string(record).ok()?;
    let root = PathBuf::from(text.trim());
    let name = root.file_name()?.to_str()?;
    let random = name.strip_prefix(PREFIX)?;
    (root.parent() == Some(parent)
        && random.len() == RANDOM
        && random
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase()))
    .then_some(root)
}

fn create_private_dir_once(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(windows)]
    {
        windows_acl::create_private_dir_once(path)
    }
}

/// Makes a root under a random name in `parent`, as mkdtemp does: a name
/// another user already holds is skipped, never adopted.
fn new_root(parent: &Path) -> Result<PathBuf> {
    for _ in 0..16 {
        let random = uuid::Uuid::new_v4().simple().to_string();
        let root = parent.join(format!("{PREFIX}{}", &random[..RANDOM]));
        match create_private_dir_once(&root) {
            Ok(()) => {
                // On a disk that keeps no permissions, leaves nothing behind.
                ensure_private(&root).inspect_err(|_| {
                    let _ = std::fs::remove_dir(&root);
                })?;
                return Ok(root);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("creating {}", root.display()));
            }
        }
    }
    bail!("no free name for a TMPDIR root in {}", parent.display())
}

/// Names `root` in `record`, replacing it in one rename.
fn write_record(record: &Path, root: &Path) -> Result<()> {
    let part = record.with_extension(format!("{}.part", uuid::Uuid::new_v4().simple()));
    #[cfg(unix)]
    let bytes = root.as_os_str().as_bytes().to_vec();
    #[cfg(windows)]
    let bytes = root.to_string_lossy().into_owned().into_bytes();
    fs_err::write(&part, &bytes)?;
    fs_err::rename(&part, record)?;
    Ok(())
}

/// Makes `path` with mode 0700 unless it exists, then fails unless it is a
/// directory only this user can enter (`ensure_private`). mkdir is atomic:
/// a directory it makes is this user's, and one that was there already is
/// checked rather than trusted.
pub fn private_dir(path: &Path) -> Result<()> {
    match create_private_dir_once(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("creating {}", path.display())),
    }
    ensure_private(path)
}

/// Fails unless `path` is a directory, not a symlink, that this user owns
/// and no other user can enter.
pub fn ensure_private(path: &Path) -> Result<()> {
    open_private_dir(path).map(|_| ())
}

/// Opens `canon_parent.join(name)` without following symlinks/reparse points
/// at any component (Unix component-wise `O_NOFOLLOW` walk from `/`; Windows
/// no-reparse open + `GetFinalPathNameByHandleW` exact-path verification) and
/// verifies on the open handle that it is a private directory of this user.
fn open_private_dir_under(canon_parent: &Path, name: &std::ffi::OsStr) -> Result<std::fs::File> {
    let target = canon_parent.join(name);
    #[cfg(unix)]
    {
        use nix::{
            fcntl::{OFlag, openat},
            sys::stat::Mode,
        };
        let mut components = target.components();
        anyhow::ensure!(
            matches!(components.next(), Some(std::path::Component::RootDir)),
            "{} must be an absolute canonical path",
            target.display()
        );
        let mut current = std::fs::File::from(
            openat(
                nix::fcntl::AT_FDCWD,
                "/",
                OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
                Mode::empty(),
            )
            .with_context(|| format!("opening root directory for {}", target.display()))?,
        );
        for component in components {
            let std::path::Component::Normal(part) = component else {
                bail!("non-normal component in {}", target.display());
            };
            let next = openat(
                &current,
                part,
                OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                Mode::empty(),
            )
            .with_context(|| format!("opening {}", target.display()))?;
            current = std::fs::File::from(next);
        }
        verify_private_dir_fd(&current, &target)?;
        Ok(current)
    }
    #[cfg(windows)]
    {
        windows_acl::open_verified_private_dir(&target, Some(&target)).with_context(|| {
            format!(
                "{} must be a directory only this user can enter",
                target.display()
            )
        })
    }
}

#[cfg(unix)]
fn verify_private_dir_fd(dir: &std::fs::File, path: &Path) -> Result<()> {
    let meta = dir
        .metadata()
        .with_context(|| format!("inspecting {}", path.display()))?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { nix::libc::geteuid() };
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "{} must be a directory only this user can enter",
        path.display()
    );
    Ok(())
}

/// Opens `path` without following a final symlink/reparse point and verifies
/// on the open handle that it is a real directory owned by this user that no
/// other user can enter.
fn open_private_dir(path: &Path) -> Result<std::fs::File> {
    #[cfg(unix)]
    {
        let dir = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        verify_private_dir_fd(&dir, path)?;
        Ok(dir)
    }
    #[cfg(windows)]
    {
        windows_acl::open_verified_private_dir(path, None).with_context(|| {
            format!(
                "{} must be a directory only this user can enter",
                path.display()
            )
        })
    }
}

#[cfg(windows)]
mod windows_acl {
    use std::{
        io,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            io::FromRawHandle as _,
        },
        path::{Path, PathBuf},
    };

    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
            LocalFree,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
            },
            DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetTokenInformation,
            OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
            TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
            GetFinalPathNameByHandleW, OPEN_EXISTING, READ_CONTROL,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    /// Who may enter beside the user, as in the user's own temporary directory
    /// and as root may on Unix: an installer that asks for an administrator's
    /// password then runs as one of these.
    const SYSTEM_SIDS: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    fn to_wide_null(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn sid_to_string(sid: PSID) -> io::Result<String> {
        if sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "null Windows SID",
            ));
        }
        let mut wide: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is a valid Windows SID; `wide` is freed via `LocalFree`.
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
        // SAFETY: querying current process token with read-only `TOKEN_QUERY`.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0
            || token.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        struct TokenGuard(HANDLE);
        impl Drop for TokenGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _guard = TokenGuard(token);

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

    /// Creates `path` with a protected DACL (current user + `SYSTEM_SIDS`,
    /// inherited by child files/subdirectories), failing with `AlreadyExists` when
    /// the directory already exists so `new_root` skips collisions.
    pub(super) fn create_private_dir_once(path: &Path) -> io::Result<()> {
        let sid = query_current_token_sid(TokenUser)?;
        let [system, administrators] = SYSTEM_SIDS;
        let sddl = format!(
            "O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;{system})(A;OICI;FA;;;{administrators})"
        );
        let wide_sddl = to_wide_null(std::ffi::OsStr::new(&sddl));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated SDDL; `sd` is freed via `LocalFree`.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide_sddl.as_ptr(),
                SDDL_REVISION_1,
                &raw mut sd,
                std::ptr::null_mut(),
            )
        } == 0
            || sd.is_null()
        {
            return Err(io::Error::last_os_error());
        }
        struct SdGuard(PSECURITY_DESCRIPTOR);
        impl Drop for SdGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        let _ = LocalFree(self.0.cast());
                    }
                }
            }
        }
        let _sd_guard = SdGuard(sd);
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let wide_path = to_wide_null(path.as_os_str());
        // SAFETY: `wide_path` is NUL-terminated UTF-16; `attrs` holds valid SD for this call.
        if unsafe { CreateDirectoryW(wide_path.as_ptr(), &raw const attrs) } != 0 {
            return Ok(());
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_ALREADY_EXISTS {
            Err(io::Error::from(io::ErrorKind::AlreadyExists))
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    fn final_path_for_handle(handle: HANDLE) -> io::Result<PathBuf> {
        for _ in 0..3 {
            // SAFETY: querying the required UTF-16 buffer length for a live OS handle.
            let needed = unsafe {
                GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, FILE_NAME_NORMALIZED)
            };
            if needed == 0 {
                return Err(io::Error::last_os_error());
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
                return Err(io::Error::last_os_error());
            }
            if (written as usize) < buf.len() {
                buf.truncate(written as usize);
                return Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
            }
        }
        Err(io::Error::other(
            "directory path changed repeatedly while verifying handle identity",
        ))
    }

    /// Opens `path` without following reparse points, verifies it is a real
    /// directory owned by the current user (or token default owner) with a
    /// non-null DACL granting access exclusively to the current user and
    /// `SYSTEM_SIDS` (and, when `expected_final` is supplied, verifies the opened
    /// handle's kernel-normalized final path matches `expected_final`), and
    /// returns the verified handle.
    pub(super) fn open_verified_private_dir(
        path: &Path,
        expected_final: Option<&Path>,
    ) -> io::Result<std::fs::File> {
        let expected_sid = query_current_token_sid(TokenUser)?;
        let token_owner_sid = query_current_token_sid(TokenOwner).ok();
        let wide_path = to_wide_null(path.as_os_str());
        let (desired_access, share_mode) = if expected_final.is_some() {
            // Request `FILE_LIST_DIRECTORY` and omit `FILE_SHARE_DELETE` for
            // anchored handles so Windows share-access accounting prevents
            // renaming or substituting the verified directory while pinned.
            (
                FILE_LIST_DIRECTORY | READ_CONTROL | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
            )
        } else {
            (
                READ_CONTROL | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            )
        };
        // SAFETY: opening existing directory without following reparse points.
        let handle = unsafe {
            CreateFileW(
                wide_path.as_ptr(),
                desired_access,
                share_mode,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `handle` is a valid, freshly opened OS handle owned exclusively here.
        let file = unsafe { std::fs::File::from_raw_handle(handle.cast()) };

        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refusing non-directory or reparse point {}", path.display()),
            ));
        }
        if let Some(expected) = expected_final {
            let actual = final_path_for_handle(handle)?;
            if actual != expected {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "directory {} resolved to unexpected target {}",
                        path.display(),
                        actual.display()
                    ),
                ));
            }
        }

        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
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
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        struct SdGuard(PSECURITY_DESCRIPTOR);
        impl Drop for SdGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        let _ = LocalFree(self.0.cast());
                    }
                }
            }
        }
        let _sd_guard = SdGuard(sd);

        let owner = sid_to_string(owner_sid)?;
        let owner_ok = owner.eq_ignore_ascii_case(&expected_sid)
            || token_owner_sid
                .as_deref()
                .is_some_and(|tok| owner.eq_ignore_ascii_case(tok));
        if !owner_ok {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "directory {} is owned by {owner}, not {expected_sid}",
                    path.display()
                ),
            ));
        }
        if dacl.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("directory {} has a null DACL", path.display()),
            ));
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
            return Err(io::Error::last_os_error());
        }
        for i in 0..size_info.AceCount {
            let mut ace_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            if unsafe { GetAce(dacl, i, &raw mut ace_ptr) } == 0 || ace_ptr.is_null() {
                return Err(io::Error::last_os_error());
            }
            let header = unsafe { &*(ace_ptr.cast::<ACE_HEADER>()) };
            if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "directory {} has unexpected ACE type {}",
                        path.display(),
                        header.AceType
                    ),
                ));
            }
            let ace = unsafe { &*(ace_ptr.cast::<ACCESS_ALLOWED_ACE>()) };
            let trustee_sid = (&raw const ace.SidStart)
                .cast_mut()
                .cast::<std::ffi::c_void>();
            let trustee = sid_to_string(trustee_sid)?;
            let allowed = trustee.eq_ignore_ascii_case(&expected_sid)
                || SYSTEM_SIDS
                    .iter()
                    .any(|sid| trustee.eq_ignore_ascii_case(sid));
            if !allowed {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "directory {} grants access to unexpected SID {trustee}",
                        path.display()
                    ),
                ));
            }
        }
        Ok(file)
    }
}

/// What agents are told to write for their thread's directory, in a command
/// and in a file tool's path alike (`expand`): the shell's own name for the
/// environment variable.
pub const NAME: &str = if cfg!(windows) {
    "$env:TMPDIR"
} else {
    "$TMPDIR"
};

/// Every way to write it: a shell's, then PowerShell's.
pub const NAMES: [&str; 4] = ["${TMPDIR}", "$TMPDIR", "${env:TMPDIR}", "$env:TMPDIR"];

/// `path` with a leading `$TMPDIR` or `${TMPDIR}`, or on Windows PowerShell's
/// `$env:TMPDIR` or `${env:TMPDIR}`, replaced by `tmpdir`, as a shell would
/// expand it, for the file tools, which take paths but run no shell. `None`
/// when `path` names no `TMPDIR` first, or `tmpdir` is not UTF-8.
pub fn expand(path: &str, tmpdir: &Path) -> Option<String> {
    let names = if cfg!(windows) {
        &NAMES[..]
    } else {
        &NAMES[..2]
    };
    let rest = names.iter().find_map(|name| {
        let (first, rest) = path.split_at_checked(name.len())?;
        // PowerShell takes a name in any letter case.
        let same = first == *name || cfg!(windows) && first.eq_ignore_ascii_case(name);
        same.then_some(rest)
    })?;
    // `$TMPDIR_OLD` or `$TMPDIRS` is another variable.
    let separated =
        rest.is_empty() || rest.starts_with('/') || (cfg!(windows) && rest.starts_with('\\'));
    if !separated {
        return None;
    }
    Some(format!("{}{rest}", tmpdir.to_str()?))
}

/// On every platform, and where a build that ships makes its root.
#[cfg(test)]
mod shipped_tests {
    use super::*;

    /// Removes the root a test made in the real temporary directory.
    struct Made(PathBuf);

    impl Drop for Made {
        fn drop(&mut self) {
            let _ = fs_err::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_thread_gets_a_private_directory_where_this_system_keeps_temporary_files() {
        let records = tempfile::tempdir().unwrap();
        let record = records.path().join("tmpdir-root");
        let parent = default_parent();
        let dir = thread_dir(&parent, &record, "f3be0cd3-5707-4454").unwrap();
        let made = Made(dir.parent().unwrap().to_owned());
        assert_eq!(made.0.parent(), Some(parent.as_path()));
        ensure_private(&made.0).unwrap();
        ensure_private(&dir).unwrap();
        fs_err::write(dir.join("a.txt"), "a tool's file").unwrap();
        assert_eq!(
            thread_dir(&parent, &record, "f3be0cd3-5707-4454").unwrap(),
            dir
        );
        assert_eq!(existing_root(&parent, &record), Some(made.0.clone()));
        assert!(open_existing_root(&parent, &record).is_some());
    }

    /// The file tools take the name agents are told to use, and on Windows
    /// each way PowerShell lets them write it.
    #[test]
    fn the_name_agents_are_told_expands_and_no_other_variable_does() {
        let dir = std::env::temp_dir().join("river-pilot-0123abcd");
        let expanded = |path: &str| expand(path, &dir).map(PathBuf::from);
        let file = Some(dir.join("notes").join("a.txt"));
        assert_eq!(expanded(&format!("{NAME}/notes/a.txt")), file);
        assert_eq!(expanded("$TMPDIR/notes/a.txt"), file);
        let powershell = [
            r"$env:TMPDIR\notes\a.txt",
            "${env:TMPDIR}/notes/a.txt",
            r"$Env:tmpdir\notes\a.txt",
        ];
        for path in powershell {
            assert_eq!(expanded(path), file.clone().filter(|_| cfg!(windows)));
        }
        for other in [
            "$env:TMPDIRS/a",
            "$env:TMP/a",
            "x/$env:TMPDIR/a",
            "$env:",
            "ü",
        ] {
            assert_eq!(expanded(other), None, "{other}");
        }
    }

    /// The root is found again when `TEMP` is spelled another way at the next
    /// start.
    #[cfg(windows)]
    #[test]
    fn a_root_is_kept_however_temp_is_spelled() {
        let parent = tempfile::tempdir().unwrap();
        let record = parent.path().join("tmpdir-root");
        let spelled = parent.path().to_str().unwrap();
        let first = root(&full_name(spelled.into()), &record).unwrap();
        for other in [
            spelled.to_uppercase(),
            spelled.to_lowercase(),
            format!("{spelled}\\"),
        ] {
            let parent = full_name(other.into());
            assert_eq!(root(&parent, &record).unwrap(), first);
            assert_eq!(existing_root(&parent, &record), Some(first.clone()));
        }
    }

    /// A command gets a path of at most 247 characters: through the short name
    /// that was given when the full one is too long, and else none is made.
    #[cfg(windows)]
    #[test]
    fn no_command_gets_a_temporary_directory_with_too_long_a_name() {
        const THREAD: &str = "f3be0cd3-5707-4454-9231-b683dd3cfe6f";
        let parent = tempfile::tempdir().unwrap();
        let base = full_name(parent.path().into());
        let make = |given: PathBuf| {
            let record = base.join(uuid::Uuid::new_v4().to_string());
            thread_dir(&full_name(given), &record, THREAD)
        };
        for length in [212, 213, 240, 250] {
            let long = base.join("d".repeat(length - base.as_os_str().len() - 1));
            std::fs::create_dir(&long).unwrap();
            let short = base.join(format!("short-{length}"));
            let linked = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .args([&short, &long])
                .output()
                .unwrap();
            assert!(linked.status.success(), "{linked:?}");

            let through_short = make(short.clone()).unwrap();
            ensure_private(&through_short).unwrap();
            if length == 212 {
                assert!(through_short.starts_with(&long), "{length}");
                assert_eq!(through_short.as_os_str().len(), 247);
                assert!(make(long).is_ok());
            } else {
                assert!(through_short.starts_with(&short), "{length}");
                let error = make(long).unwrap_err().to_string();
                assert!(error.contains("too long"), "{length}: {error}");
            }
        }
    }

    /// The user, the system and administrators may enter, and no one else.
    #[cfg(windows)]
    #[test]
    fn administrators_may_enter_and_other_users_may_not() {
        let parent = tempfile::tempdir().unwrap();
        let root = root(parent.path(), &parent.path().join("tmpdir-root")).unwrap();
        // Not `Get-Acl`, which printed nothing here when cargo ran in PowerShell 7.
        let script = format!(
            "[IO.DirectoryInfo]::new('{}').GetAccessControl('Access').GetSecurityDescriptorSddlForm('Access')",
            root.display()
        );
        let shown = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .output()
            .unwrap();
        let sddl = String::from_utf8_lossy(&shown.stdout);
        let rules: Vec<&str> = sddl.split('(').skip(1).collect();
        let errors = String::from_utf8_lossy(&shown.stderr);
        assert_eq!(rules.len(), 3, "{sddl}{errors}");
        for who in ["SY", "BA"] {
            let end = format!(";;;{who})");
            let allowed = rules
                .iter()
                .any(|rule| rule.starts_with("A;") && rule.contains(&end));
            assert!(allowed, "{who}: {sddl}");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    const THREAD: &str = "f3be0cd3-5707-4454-9231-b683dd3cfe6f";

    #[test]
    fn a_leading_tmpdir_variable_expands_to_the_thread_dir() {
        let dir = Path::new("/tmp/river-pilot-0123abcd/f3be0cd3-5707");
        for (path, expanded) in [
            ("$TMPDIR", Some("/tmp/river-pilot-0123abcd/f3be0cd3-5707")),
            ("${TMPDIR}", Some("/tmp/river-pilot-0123abcd/f3be0cd3-5707")),
            (
                "$TMPDIR/notes/a.txt",
                Some("/tmp/river-pilot-0123abcd/f3be0cd3-5707/notes/a.txt"),
            ),
            (
                "${TMPDIR}/a.txt",
                Some("/tmp/river-pilot-0123abcd/f3be0cd3-5707/a.txt"),
            ),
            ("$TMPDIRS/a.txt", None),
            ("${TMPDIR_OLD}/a.txt", None),
            ("notes/$TMPDIR/a.txt", None),
            ("/tmp/a.txt", None),
        ] {
            assert_eq!(expand(path, dir).as_deref(), expanded, "{path}");
        }
    }

    fn mode(path: &Path) -> u32 {
        fs_err::symlink_metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn a_root_is_random_private_and_kept_across_calls() {
        let parent = tempfile::tempdir().unwrap();
        let record = parent.path().join("tmpdir-root");
        let dir = thread_dir(parent.path(), &record, THREAD).unwrap();
        let root = dir.parent().unwrap().to_path_buf();
        let name = root.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with(PREFIX) && name.len() == PREFIX.len() + RANDOM,
            "{name}"
        );
        assert_eq!(dir.file_name().unwrap(), "f3be0cd3-5707");
        assert_eq!((mode(&root), mode(&dir)), (0o700, 0o700));
        assert_eq!(existing_root(parent.path(), &record), Some(root.clone()));
        assert_eq!(
            thread_dir(parent.path(), &record, THREAD).unwrap(),
            dir,
            "a second call keeps the root and the thread's directory"
        );
    }

    /// A root that vanished, as `systemd-tmpfiles` ages `/tmp` out, and a
    /// thread directory that vanished, are made again before the next run.
    #[test]
    fn a_vanished_root_or_thread_dir_is_made_again() {
        let parent = tempfile::tempdir().unwrap();
        let record = parent.path().join("tmpdir-root");
        let dir = thread_dir(parent.path(), &record, THREAD).unwrap();
        fs_err::remove_dir(&dir).unwrap();
        assert_eq!(thread_dir(parent.path(), &record, THREAD).unwrap(), dir);
        assert_eq!(mode(&dir), 0o700);
        let root = dir.parent().unwrap().to_path_buf();
        fs_err::remove_dir_all(&root).unwrap();
        assert_eq!(
            existing_root(parent.path(), &record),
            None,
            "a sweep makes nothing"
        );
        assert_eq!(
            thread_dir(parent.path(), &record, THREAD).unwrap(),
            dir,
            "a root whose name is still free is made again under it"
        );
        assert_eq!((mode(&root), mode(&dir)), (0o700, 0o700));
    }

    /// A root someone else holds under the recorded name (here: a
    /// directory others can enter, and a symlink) is never used or changed;
    /// a new root is made and recorded instead.
    #[test]
    fn a_root_name_taken_by_someone_else_is_never_used() {
        let parent = tempfile::tempdir().unwrap();
        let record = parent.path().join("tmpdir-root");
        let first = root(parent.path(), &record).unwrap();
        fs_err::remove_dir(&first).unwrap();
        fs_err::create_dir(&first).unwrap();
        fs_err::set_permissions(&first, std::fs::Permissions::from_mode(0o755)).unwrap();
        let second = root(parent.path(), &record).unwrap();
        assert_ne!(second, first);
        assert_eq!(mode(&first), 0o755, "the taken directory is left alone");
        assert_eq!(existing_root(parent.path(), &record), Some(second.clone()));

        fs_err::remove_dir(&second).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &second).unwrap();
        let third = root(parent.path(), &record).unwrap();
        assert!(third != first && third != second);
        assert!(fs_err::symlink_metadata(&second).unwrap().is_symlink());
        assert_eq!(fs_err::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    /// A record naming anything but a root this module makes in `parent`
    /// (a system directory, a relative path, a root's name elsewhere) is
    /// ignored, and nothing it names is made or checked.
    #[test]
    fn a_record_naming_anything_else_is_ignored() {
        let parent = tempfile::tempdir().unwrap();
        let record = parent.path().join("tmpdir-root");
        for bad in [
            "/etc",
            "river-pilot-0123abcd",
            "/tmp/river-pilot-0123ABCD",
            "/tmp/other-0123abcd",
            "/tmp/river-pilot-0123abcd",
            "/var/tmp/river-pilot-0123abcd",
        ] {
            fs_err::write(&record, bad).unwrap();
            assert_eq!(existing_root(parent.path(), &record), None, "{bad}");
            let made = root(parent.path(), &record).unwrap();
            assert_eq!(made.parent(), Some(parent.path()), "{bad}");
        }
    }

    #[test]
    fn a_thread_directory_name_is_a_key_and_nothing_else_is() {
        assert!(is_key(key(THREAD)));
        assert!(!is_key(".removing-0123"));
        assert!(!is_key("f3be0cd3x5707"));
        assert!(!is_key(THREAD));
    }

    /// The longest `TMPDIR` a build that ships hands a tool leaves room for
    /// ssh-agent's socket, `ssh-XXXXXXXXXXXX/agent.<pid>`, within macOS's
    /// 104-byte `sun_path` (with its NUL).
    #[test]
    fn a_thread_tmpdir_leaves_room_for_a_unix_socket() {
        let root = default_parent().join(format!("{PREFIX}{}", "f".repeat(RANDOM)));
        let tmpdir = root.join(key(THREAD)).display().to_string();
        assert_eq!(tmpdir.len(), 39);
        let socket = format!("{tmpdir}/ssh-XXXXXXXXXXXX/agent.{}", u32::MAX);
        assert!(socket.len() < 104, "{} bytes: {socket}", socket.len());
    }
}
