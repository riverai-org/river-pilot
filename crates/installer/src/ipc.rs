//! Local single-machine IPC shared across the installer, daemon, and desktop app.
//!
//! - On Unix: Unix domain sockets (`std::os::unix::net::{UnixStream, UnixListener}`),
//!   preserving exact existing filesystem layout and peer-UID semantics.
//! - On Windows: Named Pipes (`\\.\pipe\river-pilot-<flavor_slug>-<sha256_32hex>`)
//!   with a protected current-user + SYSTEM DACL (`D:P(A;;GA;;;{sid})(A;;GA;;;SY)`),
//!   `PIPE_REJECT_REMOTE_CLIENTS`, and `FILE_FLAG_FIRST_PIPE_INSTANCE`, plus a
//!   matching per-instance named shutdown event (`Local\river-pilot-stop-...`)
//!   for graceful daemon shutdown.

use std::path::Path;

use sha2::{Digest, Sha256};

/// Normalized deterministic 32-hex identifier derived from a logical socket path.
///
/// Canonicalizes existing ancestor components so equivalent paths (for example
/// Windows verbatim `\\?\C:\...` vs `C:\...` or differing drive/path case) always
/// map to the exact same pipe and stop-event names.
pub fn endpoint_hash(socket: &Path) -> String {
    let canonical = crate::state::canonicalize_parent_and_name(socket);
    let raw = canonical.to_string_lossy();
    let trimmed = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| raw.into_owned());
    let normalized = if cfg!(windows) {
        trimmed.replace('/', "\\").to_ascii_lowercase()
    } else {
        trimmed
    };
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Deterministic Windows Named Pipe path for a logical socket path, scoped by
/// the active distribution flavor so OSS, Internal, dev, renamed instances, and
/// `RIVER_PILOT_HOME` test profiles never collide.
pub fn pipe_name_for_path(socket: &Path) -> String {
    let slug = crate::flavor::current().slug;
    let hash = endpoint_hash(socket);
    format!(r"\\.\pipe\river-pilot-{slug}-{hash}")
}

/// Deterministic per-session Windows Named Event name used to signal a running
/// daemon for graceful shutdown (the Windows equivalent of `SIGTERM`).
pub fn stop_event_name_for_path(socket: &Path) -> String {
    let slug = crate::flavor::current().slug;
    let hash = endpoint_hash(socket);
    format!(r"Local\river-pilot-stop-{slug}-{hash}")
}

/// Deterministic per-session Windows Named Event name used to stop the
/// background daemon supervisor loop without relying on raw PID termination.
pub fn supervisor_stop_event_name_for_path(socket: &Path) -> String {
    let slug = crate::flavor::current().slug;
    let hash = endpoint_hash(socket);
    format!(r"Local\river-pilot-supervisor-stop-{slug}-{hash}")
}

/// Strips Windows `\\?\` verbatim prefixes from `std::fs::canonicalize` results
/// when the normalized path fits within Win32 `MAX_PATH` (< 248 chars),
/// converting `\\?\UNC\server\share` to `\\server\share` and `\\?\C:\...` to
/// `C:\...`.
///
/// Prevents verbatim-prefix failures with Win32 8.3 short-name expansion
/// (`RUNNER~1`), Git for Windows `cwd` handling, and `\\?\` vs `C:\` mismatches.
/// No-op on Unix.
pub fn strip_windows_verbatim(path: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        strip_windows_verbatim_str(&path.to_string_lossy())
            .map(std::path::PathBuf::from)
            .unwrap_or(path)
    }
    #[cfg(not(windows))]
    {
        path
    }
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim_str(raw: &str) -> Option<String> {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        let stripped = format!(r"\\{rest}");
        return (stripped.encode_utf16().count() < 248).then_some(stripped);
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return (rest.encode_utf16().count() < 248).then(|| rest.to_owned());
    }
    None
}

#[cfg(unix)]
mod platform {
    use std::{
        io::{self, Read, Write},
        net::Shutdown,
        os::unix::net::{UnixListener, UnixStream},
        path::Path,
        time::Duration,
    };

    pub struct LocalStream(UnixStream);

    impl LocalStream {
        pub fn connect(socket: &Path) -> io::Result<Self> {
            UnixStream::connect(socket).map(Self)
        }

        pub fn from_unix(stream: UnixStream) -> Self {
            Self(stream)
        }

        pub fn into_unix(self) -> UnixStream {
            self.0
        }

        pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.0.set_read_timeout(timeout)
        }

        pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.0.set_write_timeout(timeout)
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            self.0.try_clone().map(Self)
        }

        pub fn shutdown_write(&self) -> io::Result<()> {
            self.0.shutdown(Shutdown::Write)
        }

        pub fn shutdown_both(&self) -> io::Result<()> {
            self.0.shutdown(Shutdown::Both)
        }
    }

    impl Read for LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Read for &LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (&self.0).read(buf)
        }
    }

    impl Write for LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    impl Write for &LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            (&self.0).write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            (&self.0).flush()
        }
    }

    pub struct LocalListener(UnixListener);

    impl LocalListener {
        pub fn bind(socket: &Path) -> io::Result<Self> {
            UnixListener::bind(socket).map(Self)
        }

        pub fn accept(&self) -> io::Result<LocalStream> {
            let (stream, _) = self.0.accept()?;
            Ok(LocalStream(stream))
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{
        ffi::OsStr,
        io::{self, Read, Write},
        os::windows::{
            ffi::OsStrExt,
            fs::OpenOptionsExt,
            io::{AsRawHandle, FromRawHandle},
        },
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ALREADY_EXISTS,
            ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NO_DATA,
            ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ,
            GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
            WAIT_TIMEOUT,
        },
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
                SetSecurityInfo,
            },
            DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetSecurityDescriptorDacl,
            GetTokenInformation, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
            TokenOwner, TokenUser,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_FIRST_PIPE_INSTANCE,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, FILE_TYPE_DISK, FileAttributeTagInfo, GetFileAttributesW,
            GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileType, OPEN_EXISTING,
            PIPE_ACCESS_DUPLEX, READ_CONTROL, ReadFile, SECURITY_IDENTIFICATION,
            SECURITY_SQOS_PRESENT, WRITE_DAC, WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId,
                PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
                PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
            },
            Threading::{
                CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, INFINITE, OpenEventW,
                OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, ResetEvent,
                SetEvent, WaitForMultipleObjects, WaitForSingleObject,
            },
        },
    };

    use super::{pipe_name_for_path, stop_event_name_for_path};

    const PIPE_BUFFER_SIZE: u32 = 64 * 1024;
    const CONNECT_BUSY_WAIT: Duration = Duration::from_secs(5);
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    const LOCAL_SYSTEM_SID: &str = "S-1-5-18";

    /// Marker error attached to `io::Error` when `open_disk_file_nofollow`
    /// explicitly rejects a reparse point, directory, or non-disk device
    /// (distinct from an OS `ERROR_ACCESS_DENIED` on opening a regular file).
    #[derive(Debug)]
    struct NoFollowRefused(String);

    impl std::fmt::Display for NoFollowRefused {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for NoFollowRefused {}

    /// Whether `error` came from `open_disk_file_nofollow` rejecting a symlink,
    /// reparse point, directory, or non-disk handle (rather than an OS ACL error).
    pub fn is_nofollow_refused(error: &io::Error) -> bool {
        error
            .get_ref()
            .is_some_and(|inner| inner.is::<NoFollowRefused>())
    }

    pub fn to_wide_null(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn sid_to_string(sid: PSID) -> io::Result<String> {
        if sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "null Windows SID",
            ));
        }
        let mut sid_wide: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is a valid non-null Win32 SID pointer; output is freed via `LocalFree`.
        let ok = unsafe { ConvertSidToStringSidW(sid, &raw mut sid_wide) };
        if ok == 0 || sid_wide.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 buffer owned via LocalAlloc.
        let sid_string = unsafe {
            let mut len = 0usize;
            while *sid_wide.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_wide, len);
            let value = String::from_utf16_lossy(slice);
            let _ = LocalFree(sid_wide.cast());
            value
        };
        Ok(sid_string)
    }

    fn verify_handle_owner(handle: HANDLE, object_type: i32, label: &str) -> io::Result<()> {
        let expected_sid = current_user_sid_string()?;
        let token_owner_sid = current_token_owner_sid_string().ok();
        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: querying owner of a valid Win32 handle; `sd` is freed via `LocalFree`.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                object_type,
                OWNER_SECURITY_INFORMATION,
                &raw mut owner_sid,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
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
        let owner_matches = owner.eq_ignore_ascii_case(&expected_sid)
            || token_owner_sid
                .as_deref()
                .is_some_and(|tok| owner.eq_ignore_ascii_case(tok));
        if !owner_matches {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} is not owned by the current user (owned by {owner})"),
            ));
        }
        Ok(())
    }

    fn verify_handle_owner_only(handle: HANDLE, object_type: i32, label: &str) -> io::Result<()> {
        let expected_sid = current_user_sid_string()?;
        let token_owner_sid = current_token_owner_sid_string().ok();
        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: querying owner + DACL of the open handle; `sd` is freed via `LocalFree`.
        let status = unsafe {
            GetSecurityInfo(
                handle,
                object_type,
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
                    // SAFETY: `self.0` was allocated by `GetSecurityInfo`.
                    unsafe {
                        let _ = LocalFree(self.0.cast());
                    }
                }
            }
        }
        let _sd_guard = SdGuard(sd);

        let owner = sid_to_string(owner_sid)?;
        let owner_matches = owner.eq_ignore_ascii_case(&expected_sid)
            || token_owner_sid
                .as_deref()
                .is_some_and(|tok| owner.eq_ignore_ascii_case(tok));
        if !owner_matches {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} is not owned by the current user"),
            ));
        }
        if dacl.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} has no DACL (world-accessible)"),
            ));
        }
        // SAFETY: POD Win32 struct populated by `GetAclInformation`.
        let mut size_info: ACL_SIZE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            GetAclInformation(
                dacl,
                (&raw mut size_info).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        for idx in 0..size_info.AceCount {
            let mut ace_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `idx < size_info.AceCount` for valid `dacl`.
            if unsafe { GetAce(dacl, idx, &raw mut ace_ptr) } == 0 || ace_ptr.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: every ACE begins with an `ACE_HEADER`.
            let header = unsafe { std::ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
            if header.AceType == ACCESS_ALLOWED_ACE_TYPE {
                // SAFETY: `ACCESS_ALLOWED_ACE` stores the trustee SID starting at `SidStart`.
                let ace = ace_ptr.cast::<ACCESS_ALLOWED_ACE>();
                let sid_ptr = unsafe { std::ptr::addr_of!((*ace).SidStart).cast_mut().cast() };
                let trustee = sid_to_string(sid_ptr)?;
                if !trustee.eq_ignore_ascii_case(&expected_sid)
                    && !trustee.eq_ignore_ascii_case(LOCAL_SYSTEM_SID)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "{label} has overly broad permissions (grants access to {trustee})"
                        ),
                    ));
                }
            } else if header.AceType != ACCESS_DENIED_ACE_TYPE {
                // Reject unexpected allow/callback/object ACE types rather than skipping them.
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "{label} has unexpected ACE type {} in its DACL",
                        header.AceType
                    ),
                ));
            }
        }
        Ok(())
    }

    fn verify_pipe_server_user(pipe_handle: HANDLE, label: &str) -> io::Result<()> {
        let expected_sid = current_user_sid_string()?;
        let mut server_pid: u32 = 0;
        // SAFETY: querying the PID of the server end of an open client pipe handle.
        if unsafe { GetNamedPipeServerProcessId(pipe_handle, &raw mut server_pid) } == 0
            || server_pid == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: opening the peer process with minimum query rights to verify its user SID.
        let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, server_pid) };
        if proc_handle.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing named pipe {label}: cannot verify server process {server_pid} ({})",
                    io::Error::last_os_error()
                ),
            ));
        }
        struct HandleGuard(HANDLE);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _proc_guard = HandleGuard(proc_handle);

        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: opening peer process token read-only to query its user SID.
        if unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &raw mut token) } == 0
            || token.is_null()
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing named pipe {label}: cannot read server token for pid {server_pid} ({})",
                    io::Error::last_os_error()
                ),
            ));
        }
        let _token_guard = HandleGuard(token);

        let mut needed: u32 = 0;
        let _ = unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &raw mut needed)
        };
        let min_len = std::mem::size_of::<TOKEN_USER>();
        if (needed as usize) < min_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "refusing named pipe {label}: invalid TokenUser buffer size {needed} (< {min_len})"
                ),
            ));
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        if unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &raw mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `buf` is pointer-aligned (`Vec<usize>`) and at least `size_of::<TOKEN_USER>()`.
        let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
        let server_sid = sid_to_string(user.User.Sid)?;
        if !server_sid.eq_ignore_ascii_case(&expected_sid)
            && !server_sid.eq_ignore_ascii_case(LOCAL_SYSTEM_SID)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing named pipe {label}: server pid {server_pid} runs as {server_sid}, expected {expected_sid}"
                ),
            ));
        }
        Ok(())
    }

    /// Authenticates an already-connected client Named Pipe handle by checking
    /// both the pipe object's owner/DACL and the server process's user SID.
    ///
    /// Shared between synchronous (`LocalStream::connect`) and asynchronous
    /// (`river_pilot_daemon::ipc::AsyncLocalStream::connect`) clients so a
    /// local attacker squatting on a predictable pipe name cannot MITM RPCs.
    pub fn verify_connected_pipe_server(
        pipe_handle: std::os::windows::raw::HANDLE,
        label: &str,
    ) -> io::Result<()> {
        let handle = pipe_handle as HANDLE;
        verify_handle_owner_only(handle, SE_KERNEL_OBJECT, label)?;
        verify_pipe_server_user(handle, label)
    }

    /// Creates a raw overlapped Named Pipe server instance bound to no IOCP
    /// port yet, protected by `UserOnlySecurity::for_kernel_object()` and
    /// `PIPE_REJECT_REMOTE_CLIENTS`. Callers may transfer the returned
    /// `OwnedHandle` to another thread/runtime before adopting it into Tokio.
    pub fn create_overlapped_pipe_server_raw(
        pipe_name: &str,
        first: bool,
    ) -> io::Result<std::os::windows::io::OwnedHandle> {
        use std::os::windows::io::FromRawHandle as _;
        let wide = to_wide_null(OsStr::new(pipe_name));
        let handle = LocalListener::create_instance(&wide, first)?;
        // SAFETY: `CreateNamedPipeW` returned a fresh non-null owned handle.
        Ok(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle as _) })
    }

    /// Returns the string SID of the current process's user token (for example
    /// `"S-1-5-21-..."`).
    pub fn current_user_sid_string() -> io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: querying the current process's access token.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
        if ok == 0 || token.is_null() {
            return Err(io::Error::last_os_error());
        }
        struct TokenGuard(HANDLE);
        impl Drop for TokenGuard {
            fn drop(&mut self) {
                // SAFETY: closing the owned token handle once.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _guard = TokenGuard(token);

        let mut needed: u32 = 0;
        // SAFETY: querying required buffer size for `TokenUser`.
        unsafe {
            let _ = GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &raw mut needed);
        }
        if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
            return Err(io::Error::last_os_error());
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buffer = vec![0usize; words];
        // SAFETY: `buffer` is `usize`-aligned (>= `align_of::<TOKEN_USER>()`) and at least
        // `needed` bytes long.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                needed,
                &raw mut needed,
            )
        };
        if ok == 0 || (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `GetTokenInformation` populated `TOKEN_USER` at the start of `buffer`.
        let sid = unsafe {
            std::ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_USER>())
                .User
                .Sid
        };
        sid_to_string(sid)
    }

    /// Returns the default object owner SID (`TokenOwner`) of the current
    /// process token. For elevated Administrators this is `S-1-5-32-544`
    /// (`BUILTIN\Administrators`) rather than `TokenUser`.
    pub fn current_token_owner_sid_string() -> io::Result<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: querying the current process's access token.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
        if ok == 0 || token.is_null() {
            return Err(io::Error::last_os_error());
        }
        struct TokenGuard(HANDLE);
        impl Drop for TokenGuard {
            fn drop(&mut self) {
                // SAFETY: closing the owned token handle once.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _guard = TokenGuard(token);

        let mut needed: u32 = 0;
        // SAFETY: querying required buffer size for `TokenOwner`.
        unsafe {
            let _ =
                GetTokenInformation(token, TokenOwner, std::ptr::null_mut(), 0, &raw mut needed);
        }
        if (needed as usize) < std::mem::size_of::<TOKEN_OWNER>() {
            return Err(io::Error::last_os_error());
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buffer = vec![0usize; words];
        // SAFETY: `buffer` is `usize`-aligned and at least `needed` bytes long.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenOwner,
                buffer.as_mut_ptr().cast(),
                needed,
                &raw mut needed,
            )
        };
        if ok == 0 || (needed as usize) < std::mem::size_of::<TOKEN_OWNER>() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `GetTokenInformation` populated `TOKEN_OWNER` at the start of `buffer`.
        let sid = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_OWNER>()).Owner };
        sid_to_string(sid)
    }

    /// Protected DACL granting full access ONLY to the current user SID and
    /// LOCAL SYSTEM, blocking inheritance and every other local account.
    pub struct UserOnlySecurity {
        sd: PSECURITY_DESCRIPTOR,
        attrs: SECURITY_ATTRIBUTES,
    }

    // SAFETY: the security descriptor is immutable after creation and freed once on drop.
    unsafe impl Send for UserOnlySecurity {}
    unsafe impl Sync for UserOnlySecurity {}

    impl UserOnlySecurity {
        /// Builds a protected DACL for kernel objects (Named Pipes, Events).
        pub fn for_kernel_object() -> io::Result<Self> {
            let sid = current_user_sid_string()?;
            Self::from_sddl(&format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"))
        }

        /// Builds a protected DACL for private files and directories (owner + SYSTEM only).
        ///
        /// Sets explicit owner `O:{sid}` so files created by elevated Administrators
        /// (whose default `TokenOwner` is `BUILTIN\Administrators`) are still owned
        /// directly by the current user SID.
        pub fn for_private_path() -> io::Result<Self> {
            let sid = current_user_sid_string()?;
            Self::from_sddl(&format!("O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)"))
        }

        fn from_sddl(sddl: &str) -> io::Result<Self> {
            let wide = to_wide_null(OsStr::new(sddl));
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated UTF-16; `sd` receives a LocalAlloc descriptor.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &raw mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || sd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let attrs = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            Ok(Self { sd, attrs })
        }

        /// Pointer suitable for Win32 `SECURITY_ATTRIBUTES*` / Tokio `create_with_security_attributes_raw`.
        pub fn as_mut_ptr(&mut self) -> *mut core::ffi::c_void {
            (&raw mut self.attrs).cast()
        }

        fn dacl_ptr(&self) -> io::Result<*mut ACL> {
            let mut present: i32 = 0;
            let mut defaulted: i32 = 0;
            let mut dacl: *mut ACL = std::ptr::null_mut();
            // SAFETY: `self.sd` is a valid security descriptor with a DACL.
            let ok = unsafe {
                GetSecurityDescriptorDacl(
                    self.sd,
                    &raw mut present,
                    &raw mut dacl,
                    &raw mut defaulted,
                )
            };
            if ok == 0 || present == 0 || dacl.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(dacl)
        }

        /// Applies this protected current-user-only DACL directly to an open
        /// Win32 file/directory handle (zero symlink TOCTOU).
        fn apply_to_handle(&self, handle: HANDLE) -> io::Result<()> {
            let dacl = self.dacl_ptr()?;
            // SAFETY: `handle` is an open file/dir handle and `dacl` comes from `self.sd`.
            let status = unsafe {
                SetSecurityInfo(
                    handle,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    dacl,
                    std::ptr::null_mut(),
                )
            };
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            Ok(())
        }

        /// Creates a brand-new regular file atomically with this protected DACL
        /// at creation time (`CREATE_NEW | FILE_FLAG_OPEN_REPARSE_POINT`).
        pub fn create_new_file(&self, path: &Path) -> io::Result<std::fs::File> {
            let wide = to_wide_null(path.as_os_str());
            // SAFETY: `wide` is NUL-terminated UTF-16 and `self.attrs` holds our protected DACL.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    &raw const self.attrs,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `handle` is a freshly created, uniquely owned Win32 file handle.
            Ok(unsafe { std::fs::File::from_raw_handle(handle) })
        }

        /// Creates `dir` (and any missing parents) with this protected DACL at
        /// creation time. If `dir` already exists, opens it without following
        /// reparse points, rejects symlinks/junctions/files, and applies the
        /// protected DACL on the open handle.
        pub fn create_dir_all(&self, dir: &Path) -> io::Result<()> {
            if let Some(parent) = dir.parent()
                && !parent.as_os_str().is_empty()
                && !parent.exists()
            {
                std::fs::create_dir_all(parent)?;
            }
            let wide = to_wide_null(dir.as_os_str());
            // SAFETY: `wide` is NUL-terminated UTF-16 and `self.attrs` holds our protected DACL.
            let created = unsafe { CreateDirectoryW(wide.as_ptr(), &raw const self.attrs) };
            if created != 0 {
                return Ok(());
            }
            let code = unsafe { GetLastError() };
            if code != ERROR_ALREADY_EXISTS {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            // Open existing directory without following reparse points and harden via handle.
            // SAFETY: `wide` is NUL-terminated UTF-16.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    READ_CONTROL | WRITE_DAC,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            struct HandleGuard(HANDLE);
            impl Drop for HandleGuard {
                fn drop(&mut self) {
                    // SAFETY: closing the owned directory handle once.
                    unsafe {
                        let _ = CloseHandle(self.0);
                    }
                }
            }
            let _guard = HandleGuard(handle);
            // SAFETY: POD Win32 struct filled by `GetFileInformationByHandle`.
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing symlinked or reparse-point directory {}",
                        dir.display()
                    ),
                ));
            }
            if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("expected a real directory, not a file: {}", dir.display()),
                ));
            }
            verify_handle_owner(handle, SE_FILE_OBJECT, &dir.display().to_string())?;
            self.apply_to_handle(handle)
        }

        /// Verifies that an already-open file is owned by the current
        /// user (or token default owner) and its DACL grants access ONLY to the
        /// current user and LOCAL SYSTEM.
        pub fn verify_file_owner_only(file: &std::fs::File, path: &Path) -> io::Result<()> {
            verify_handle_owner_only(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                &path.display().to_string(),
            )
        }

        /// Applies this protected current-user-only DACL to an existing file or
        /// directory without following reparse points (handle-based `SetSecurityInfo`).
        pub fn apply_to_path(&self, path: &Path) -> io::Result<()> {
            let wide = to_wide_null(path.as_os_str());
            // SAFETY: opening without following reparse points to set DACL on the handle.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    READ_CONTROL | WRITE_DAC,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            struct HandleGuard(HANDLE);
            impl Drop for HandleGuard {
                fn drop(&mut self) {
                    // SAFETY: closing the owned handle once.
                    unsafe {
                        let _ = CloseHandle(self.0);
                    }
                }
            }
            let _guard = HandleGuard(handle);
            // SAFETY: POD Win32 struct filled by `GetFileInformationByHandle`.
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing symlinked or reparse-point path {}",
                        path.display()
                    ),
                ));
            }
            self.apply_to_handle(handle)
        }
    }

    impl Drop for UserOnlySecurity {
        fn drop(&mut self) {
            if !self.sd.is_null() {
                // SAFETY: `self.sd` came from `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe {
                    let _ = LocalFree(self.sd.cast());
                }
            }
        }
    }

    /// Opens an existing regular disk file without following reparse points
    /// (symlinks/junctions), verifying `GetFileType == FILE_TYPE_DISK` and
    /// non-reparse, non-directory attributes directly on the opened handle.
    pub fn open_disk_file_nofollow(
        path: &Path,
        read: bool,
        write: bool,
        append: bool,
    ) -> io::Result<std::fs::File> {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(read)
            .write(write)
            .append(append)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = opts.open(path)?;
        let handle = file.as_raw_handle();
        // SAFETY: querying file type on the open handle.
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                NoFollowRefused(format!("refusing non-disk file {}", path.display())),
            ));
        }
        // SAFETY: POD Win32 struct populated by `GetFileInformationByHandle`.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                NoFollowRefused(format!(
                    "refusing symlinked or reparse-point path {}",
                    path.display()
                )),
            ));
        }
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                NoFollowRefused(format!(
                    "{} is a directory, not a regular file",
                    path.display()
                )),
            ));
        }
        Ok(file)
    }

    /// Whether `tag` is a Microsoft Cloud Files / OneDrive Files On-Demand
    /// placeholder reparse tag (`IO_REPARSE_TAG_CLOUD`..`IO_REPARSE_TAG_CLOUD_F`,
    /// `0x9000_001A`..`0x9000_F01A`), as opposed to a symlink (`0xA000_000C`),
    /// junction/mount point (`0xA000_0003`), or app-exec alias (`0x8000_001B`).
    fn is_cloud_placeholder_reparse_tag(tag: u32) -> bool {
        (tag & 0xFFFF_0FFF) == 0x9000_001A
    }

    /// Opens an existing user workspace file for reading without following
    /// symlinks, junctions, or non-cloud reparse points, while transparently
    /// allowing Windows OneDrive / Cloud Files placeholders to hydrate.
    ///
    /// For secret/config paths under `%APPDATA%`/`%LOCALAPPDATA%`, use
    /// [`open_disk_file_nofollow`], which refuses every reparse point.
    pub fn open_workspace_file_nofollow(path: &Path) -> io::Result<std::fs::File> {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = opts.open(path)?;
        let handle = file.as_raw_handle();
        // SAFETY: POD Win32 struct populated by `GetFileInformationByHandleEx`.
        let mut tag_info: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileAttributeTagInfo,
                (&raw mut tag_info).cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if (tag_info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                NoFollowRefused(format!(
                    "{} is a directory, not a regular file",
                    path.display()
                )),
            ));
        }
        if (tag_info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            if !is_cloud_placeholder_reparse_tag(tag_info.ReparseTag) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    NoFollowRefused(format!(
                        "refusing symlinked or reparse-point path {}",
                        path.display()
                    )),
                ));
            }
            // OneDrive / Cloud Files placeholder: capture its file identity while
            // holding the nofollow handle open (preventing NTFS file-index reuse),
            // reopen without `FILE_FLAG_OPEN_REPARSE_POINT` so Windows hydrates it
            // transparently, and fail closed if the reopened handle's identity
            // does not match the checked placeholder (closing symlink replacement races).
            let orig_id = file_id_from_handle(&file)?;
            let hydrated = std::fs::OpenOptions::new().read(true).open(path)?;
            let hydrated_handle = hydrated.as_raw_handle();
            // SAFETY: querying file type and attributes on the hydrated handle.
            if unsafe { GetFileType(hydrated_handle) } != FILE_TYPE_DISK {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    NoFollowRefused(format!("refusing non-disk file {}", path.display())),
                ));
            }
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(hydrated_handle, &raw mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    NoFollowRefused(format!(
                        "{} is a directory, not a regular file",
                        path.display()
                    )),
                ));
            }
            let hydrated_id = file_id_from_handle(&hydrated)?;
            drop(file);
            if hydrated_id != orig_id {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    NoFollowRefused(format!(
                        "refusing {} because its file identity changed during cloud hydration",
                        path.display()
                    )),
                ));
            }
            return Ok(hydrated);
        }
        // SAFETY: querying file type on the open handle.
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                NoFollowRefused(format!("refusing non-disk file {}", path.display())),
            ));
        }
        Ok(file)
    }

    /// Reads the `(volume_serial, file_index)` identity directly from an open
    /// Win32 file handle (zero path-based TOCTOU).
    pub fn file_id_from_handle(file: &std::fs::File) -> io::Result<(u64, u64)> {
        // SAFETY: POD Win32 struct filled by `GetFileInformationByHandle`.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        Ok((u64::from(info.dwVolumeSerialNumber), index))
    }

    /// Checks that `path`, if it exists on disk, is not a reparse point (symlink / junction).
    pub fn refuse_reparse_point(path: &Path) -> io::Result<()> {
        let wide = to_wide_null(path.as_os_str());
        // SAFETY: `wide` is NUL-terminated UTF-16.
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs != u32::MAX && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing symlinked or reparse-point path {}",
                    path.display()
                ),
            ));
        }
        Ok(())
    }

    struct EventGuard(HANDLE);

    impl EventGuard {
        fn new_manual() -> io::Result<Self> {
            // SAFETY: creating an anonymous manual-reset unsignaled Win32 event.
            let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }
    }

    impl Drop for EventGuard {
        fn drop(&mut self) {
            // SAFETY: closing the owned event handle once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY: Win32 event handles can be signaled and waited across threads.
    unsafe impl Send for EventGuard {}
    unsafe impl Sync for EventGuard {}

    /// Shared sticky shutdown state across a `LocalStream` and all `try_clone()`
    /// handles so `shutdown_both()` prevents both in-flight AND subsequently
    /// submitted reads/writes from blocking on a silent peer.
    struct StreamShutdown {
        closed: AtomicBool,
        cancel_event: EventGuard,
    }

    impl StreamShutdown {
        fn new() -> io::Result<Arc<Self>> {
            Ok(Arc::new(Self {
                closed: AtomicBool::new(false),
                cancel_event: EventGuard::new_manual()?,
            }))
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::Acquire)
        }

        fn mark_closed(&self) {
            self.closed.store(true, Ordering::Release);
            // SAFETY: signaling our owned manual-reset event wakes all waiters
            // and remains signaled permanently so late-submitted I/O never blocks.
            unsafe {
                let _ = SetEvent(self.cancel_event.0);
            }
        }
    }

    fn wait_overlapped(
        handle: HANDLE,
        overlapped: &mut OVERLAPPED,
        timeout: Option<Duration>,
        shutdown: Option<&StreamShutdown>,
        is_read: bool,
    ) -> io::Result<u32> {
        let wait_ms = timeout
            .map(|d| u32::try_from(d.as_millis()).unwrap_or(u32::MAX - 1))
            .unwrap_or(INFINITE);
        let wait_result = match shutdown {
            Some(s) => {
                let handles = [overlapped.hEvent, s.cancel_event.0];
                // SAFETY: waiting on our stack overlapped event and owned cancel event.
                unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, wait_ms) }
            }
            // SAFETY: waiting on the event attached to `overlapped`.
            None => unsafe { WaitForSingleObject(overlapped.hEvent, wait_ms) },
        };
        match wait_result {
            WAIT_OBJECT_0 => {
                let mut transferred: u32 = 0;
                // SAFETY: retrieving completed overlapped I/O result.
                let ok =
                    unsafe { GetOverlappedResult(handle, overlapped, &raw mut transferred, 1) };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                        return Ok(0);
                    }
                    if err.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
                        return Ok(transferred);
                    }
                    if err.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32)
                        && shutdown.is_some_and(StreamShutdown::is_closed)
                    {
                        return if is_read {
                            Ok(0)
                        } else {
                            Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "local stream shut down",
                            ))
                        };
                    }
                    return Err(err);
                }
                Ok(transferred)
            }
            x if x == WAIT_OBJECT_0 + 1 => {
                // `shutdown_both()` fired: cancel and drain the pending IRP before
                // returning so the kernel cannot touch stack `overlapped`/`buf`.
                let mut transferred: u32 = 0;
                unsafe {
                    let _ = CancelIoEx(handle, overlapped);
                    let _ = GetOverlappedResult(handle, overlapped, &raw mut transferred, 1);
                }
                if is_read {
                    Ok(0)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "local stream shut down",
                    ))
                }
            }
            WAIT_TIMEOUT => {
                let mut transferred: u32 = 0;
                // SAFETY: cancel pending I/O and wait for completion so `overlapped` and the
                // caller's buffer on the stack are never touched after this function returns.
                let ok = unsafe {
                    let _ = CancelIoEx(handle, overlapped);
                    GetOverlappedResult(handle, overlapped, &raw mut transferred, 1)
                };
                if ok != 0 {
                    // I/O completed before cancellation took effect; return the real byte count
                    // so stream framing is never corrupted.
                    return Ok(transferred);
                }
                let err = io::Error::last_os_error();
                match err.raw_os_error().map(|c| c as u32) {
                    Some(ERROR_OPERATION_ABORTED) => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "named pipe I/O timed out",
                    )),
                    Some(ERROR_BROKEN_PIPE) => Ok(0),
                    Some(ERROR_MORE_DATA) => Ok(transferred),
                    _ => Err(err),
                }
            }
            _ => {
                let wait_err = io::Error::last_os_error();
                // SAFETY: must cancel and drain pending overlapped I/O before returning so
                // the kernel cannot write into our stack `overlapped` / `buf` after return.
                unsafe {
                    let _ = CancelIoEx(handle, overlapped);
                    let mut ignored: u32 = 0;
                    let _ = GetOverlappedResult(handle, overlapped, &raw mut ignored, 1);
                }
                Err(wait_err)
            }
        }
    }

    /// Synchronous overlapped Windows Named Pipe stream.
    pub struct LocalStream {
        handle: HANDLE,
        timeouts: Arc<Mutex<(Option<Duration>, Option<Duration>)>>,
        shutdown: Arc<StreamShutdown>,
    }

    // SAFETY: Win32 overlapped pipe handles can be shared and transferred across threads.
    unsafe impl Send for LocalStream {}
    unsafe impl Sync for LocalStream {}

    impl LocalStream {
        pub fn connect(socket: &Path) -> io::Result<Self> {
            refuse_reparse_point(socket)?;
            let pipe_name = pipe_name_for_path(socket);
            let wide = to_wide_null(OsStr::new(&pipe_name));
            let deadline = Instant::now() + CONNECT_BUSY_WAIT;
            loop {
                // SAFETY: opening the named pipe with overlapped I/O and identification-only
                // impersonation level so a peer cannot impersonate the client.
                let handle = unsafe {
                    CreateFileW(
                        wide.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                        std::ptr::null_mut(),
                    )
                };
                if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                    let shutdown = match StreamShutdown::new() {
                        Ok(s) => s,
                        Err(err) => {
                            unsafe {
                                let _ = CloseHandle(handle);
                            }
                            return Err(err);
                        }
                    };
                    let stream = Self {
                        handle,
                        timeouts: Arc::new(Mutex::new((None, None))),
                        shutdown,
                    };
                    // Authenticate the pipe object owner/DACL and the server process's
                    // user SID before sending any protocol traffic so another local
                    // account cannot squat on the predictable pipe name.
                    verify_handle_owner_only(stream.handle, SE_KERNEL_OBJECT, &pipe_name)?;
                    verify_pipe_server_user(stream.handle, &pipe_name)?;
                    return Ok(stream);
                }
                let code = unsafe { GetLastError() };
                if code == ERROR_PIPE_BUSY {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("timed out waiting for busy named pipe {pipe_name}"),
                        ));
                    }
                    let ms = u32::try_from(remaining.as_millis())
                        .unwrap_or(1000)
                        .clamp(1, 250);
                    // SAFETY: waiting for a pipe instance to become available.
                    let ok = unsafe { WaitNamedPipeW(wide.as_ptr(), ms) };
                    if ok == 0 {
                        std::thread::sleep(remaining.min(Duration::from_millis(10)));
                    }
                    continue;
                }
                return Err(io::Error::from_raw_os_error(code as i32));
            }
        }

        pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.timeouts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0 = timeout;
            Ok(())
        }

        pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.timeouts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .1 = timeout;
            Ok(())
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            let mut duplicated: HANDLE = std::ptr::null_mut();
            // SAFETY: duplicating our owned pipe handle within the current process.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    self.handle,
                    GetCurrentProcess(),
                    &raw mut duplicated,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 || duplicated.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                handle: duplicated,
                timeouts: Arc::clone(&self.timeouts),
                shutdown: Arc::clone(&self.shutdown),
            })
        }

        /// Non-blocking cancellation of any pending I/O on this handle.
        ///
        /// Named pipes have no half-close (`SHUT_WR`) primitive and calling
        /// `FlushFileBuffers` would block indefinitely against a wedged peer.
        pub fn shutdown_write(&self) -> io::Result<()> {
            Ok(())
        }

        /// Permanently marks this stream (and all `try_clone()` handles) shut
        /// down, signals the shared manual-reset cancel event so any blocked or
        /// newly submitted I/O returns immediately without blocking on a silent
        /// peer, and cancels pending overlapped I/O.
        pub fn shutdown_both(&self) -> io::Result<()> {
            self.shutdown.mark_closed();
            // SAFETY: cancels any pending overlapped I/O across threads for `self.handle`.
            let _ = unsafe { CancelIoEx(self.handle, std::ptr::null()) };
            Ok(())
        }

        fn read_inner(&self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() || self.shutdown.is_closed() {
                return Ok(0);
            }
            let timeout = self
                .timeouts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
            let event = EventGuard::new_manual()?;
            // SAFETY: zero-initializing Win32 OVERLAPPED and attaching our manual-reset event.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.0;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `buf` and `overlapped` stay pinned on stack until I/O finishes;
            // passing `null_mut()` for `lpNumberOfBytesRead` per Win32 overlapped contract.
            let ok = unsafe {
                ReadFile(
                    self.handle,
                    buf.as_mut_ptr(),
                    len,
                    std::ptr::null_mut(),
                    &raw mut overlapped,
                )
            };
            if ok != 0 {
                let mut transferred: u32 = 0;
                // SAFETY: retrieving authoritative byte count for immediately-completed overlapped I/O.
                if unsafe {
                    GetOverlappedResult(self.handle, &raw const overlapped, &raw mut transferred, 1)
                } != 0
                {
                    return Ok(transferred as usize);
                }
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                    return Ok(0);
                }
                if err.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
                    return Ok(transferred as usize);
                }
                return Err(err);
            }
            let code = unsafe { GetLastError() };
            match code {
                ERROR_IO_PENDING => Ok(wait_overlapped(
                    self.handle,
                    &mut overlapped,
                    timeout,
                    Some(&self.shutdown),
                    true,
                )? as usize),
                ERROR_BROKEN_PIPE => Ok(0),
                ERROR_OPERATION_ABORTED if self.shutdown.is_closed() => Ok(0),
                ERROR_MORE_DATA => {
                    let mut transferred: u32 = 0;
                    let _ = unsafe {
                        GetOverlappedResult(
                            self.handle,
                            &raw const overlapped,
                            &raw mut transferred,
                            1,
                        )
                    };
                    Ok(transferred as usize)
                }
                other => Err(io::Error::from_raw_os_error(other as i32)),
            }
        }

        fn write_inner(&self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.shutdown.is_closed() {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "local stream shut down",
                ));
            }
            let timeout = self
                .timeouts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .1;
            let event = EventGuard::new_manual()?;
            // SAFETY: zero-initializing Win32 OVERLAPPED and attaching our manual-reset event.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.0;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `buf` and `overlapped` stay pinned on stack until I/O finishes;
            // passing `null_mut()` for `lpNumberOfBytesWritten` per Win32 overlapped contract.
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    buf.as_ptr(),
                    len,
                    std::ptr::null_mut(),
                    &raw mut overlapped,
                )
            };
            if ok != 0 {
                let mut transferred: u32 = 0;
                // SAFETY: retrieving authoritative byte count for immediately-completed overlapped I/O.
                if unsafe {
                    GetOverlappedResult(self.handle, &raw const overlapped, &raw mut transferred, 1)
                } != 0
                {
                    return Ok(transferred as usize);
                }
                return Err(io::Error::last_os_error());
            }
            let code = unsafe { GetLastError() };
            match code {
                ERROR_IO_PENDING => Ok(wait_overlapped(
                    self.handle,
                    &mut overlapped,
                    timeout,
                    Some(&self.shutdown),
                    false,
                )? as usize),
                ERROR_OPERATION_ABORTED if self.shutdown.is_closed() => Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "local stream shut down",
                )),
                other => Err(io::Error::from_raw_os_error(other as i32)),
            }
        }
    }

    impl Drop for LocalStream {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                // SAFETY: closing the owned pipe handle once.
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
            }
        }
    }

    impl Read for LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read_inner(buf)
        }
    }

    impl Read for &LocalStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read_inner(buf)
        }
    }

    impl Write for LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_inner(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Write for &LocalStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_inner(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Synchronous Windows Named Pipe listener (used by tests and sync helpers).
    pub struct LocalListener {
        pipe_name: Vec<u16>,
        next_instance: Mutex<Option<HANDLE>>,
    }

    // SAFETY: `next_instance` is protected by a Mutex and owns a Win32 pipe handle.
    unsafe impl Send for LocalListener {}
    unsafe impl Sync for LocalListener {}

    impl LocalListener {
        fn create_instance(pipe_name: &[u16], first: bool) -> io::Result<HANDLE> {
            let mut security = UserOnlySecurity::for_kernel_object()?;
            let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
            if first {
                open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
            }
            let pipe_mode =
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
            // SAFETY: creating a byte-stream named pipe with our current-user-only DACL.
            let handle = unsafe {
                CreateNamedPipeW(
                    pipe_name.as_ptr(),
                    open_mode,
                    pipe_mode,
                    PIPE_UNLIMITED_INSTANCES,
                    PIPE_BUFFER_SIZE,
                    PIPE_BUFFER_SIZE,
                    0,
                    security.as_mut_ptr().cast(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(handle)
        }

        pub fn bind(socket: &Path) -> io::Result<Self> {
            refuse_reparse_point(socket)?;
            let pipe_name = to_wide_null(OsStr::new(&pipe_name_for_path(socket)));
            let first = Self::create_instance(&pipe_name, true)?;
            Ok(Self {
                pipe_name,
                next_instance: Mutex::new(Some(first)),
            })
        }

        pub fn accept(&self) -> io::Result<LocalStream> {
            loop {
                let instance = {
                    let mut slot = self
                        .next_instance
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match slot.take() {
                        Some(handle) => handle,
                        None => Self::create_instance(&self.pipe_name, false)?,
                    }
                };
                // Wrap the pipe handle in an RAII guard immediately so any fallible
                // step before returning `LocalStream` (including `EventGuard::new_manual`)
                // closes the handle without leaking it.
                struct PipeGuard(HANDLE);
                impl PipeGuard {
                    fn into_raw(mut self) -> HANDLE {
                        let h = self.0;
                        self.0 = std::ptr::null_mut();
                        h
                    }
                }
                impl Drop for PipeGuard {
                    fn drop(&mut self) {
                        if !self.0.is_null() {
                            // SAFETY: closing the owned unconnected pipe instance once.
                            unsafe {
                                let _ = CloseHandle(self.0);
                            }
                        }
                    }
                }
                let instance_guard = PipeGuard(instance);
                let event = EventGuard::new_manual()?;
                // SAFETY: zero-initializing Win32 OVERLAPPED and attaching our manual-reset event.
                let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
                overlapped.hEvent = event.0;
                // SAFETY: waiting for a client connection on `instance_guard.0`.
                let ok = unsafe { ConnectNamedPipe(instance_guard.0, &raw mut overlapped) };
                let connected = if ok != 0 {
                    Ok(())
                } else {
                    match unsafe { GetLastError() } {
                        ERROR_PIPE_CONNECTED => Ok(()),
                        ERROR_IO_PENDING => {
                            wait_overlapped(instance_guard.0, &mut overlapped, None, None, true)
                                .map(|_| ())
                        }
                        other => Err(io::Error::from_raw_os_error(other as i32)),
                    }
                };
                if let Err(error) = connected {
                    drop(instance_guard);
                    // A client connected and disconnected before `ConnectNamedPipe` completed;
                    // discard this instance and wait for the next client rather than failing
                    // the listener loop.
                    if matches!(
                        error.raw_os_error().map(|c| c as u32),
                        Some(ERROR_NO_DATA | ERROR_BROKEN_PIPE)
                    ) {
                        continue;
                    }
                    return Err(error);
                }
                // Pre-create the next listening instance immediately so back-to-back clients never
                // observe ERROR_FILE_NOT_FOUND while this connection is being served.
                if let Ok(next) = Self::create_instance(&self.pipe_name, false) {
                    let mut slot = self
                        .next_instance
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if slot.is_none() {
                        *slot = Some(next);
                    } else {
                        unsafe {
                            let _ = CloseHandle(next);
                        }
                    }
                }
                let shutdown = StreamShutdown::new()?;
                return Ok(LocalStream {
                    handle: instance_guard.into_raw(),
                    timeouts: Arc::new(Mutex::new((None, None))),
                    shutdown,
                });
            }
        }
    }

    impl Drop for LocalListener {
        fn drop(&mut self) {
            if let Some(handle) = self
                .next_instance
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                && !handle.is_null()
                && handle != INVALID_HANDLE_VALUE
            {
                // SAFETY: closing the unused waiting instance handle.
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    /// Owned Win32 Named Event created by a running daemon or supervisor to
    /// receive graceful shutdown requests from `river-pilot daemon stop`.
    pub struct StopEventHandle(HANDLE);

    // SAFETY: Win32 Event handles are thread-safe kernel objects.
    unsafe impl Send for StopEventHandle {}
    unsafe impl Sync for StopEventHandle {}

    impl StopEventHandle {
        pub fn create(socket: &Path) -> io::Result<Self> {
            Self::create_named(&stop_event_name_for_path(socket))
        }

        pub fn create_named(event_name: &str) -> io::Result<Self> {
            let mut security = UserOnlySecurity::for_kernel_object()?;
            let name = to_wide_null(OsStr::new(event_name));
            // SAFETY: creating a manual-reset unsignaled named event with our current-user DACL.
            let handle = unsafe { CreateEventW(security.as_mut_ptr().cast(), 1, 0, name.as_ptr()) };
            let last_err = unsafe { GetLastError() };
            if handle.is_null() {
                return Err(io::Error::from_raw_os_error(last_err as i32));
            }
            let event = Self(handle);
            // If an existing named event was opened, `CreateEventW` ignored our
            // security descriptor; verify owner and DACL before trusting it.
            if last_err == ERROR_ALREADY_EXISTS {
                verify_handle_owner_only(event.0, SE_KERNEL_OBJECT, event_name)?;
            }
            // Clear any stale signaled state if a previous handle briefly kept
            // this named event alive across a fast restart.
            // SAFETY: `event.0` is a verified manual-reset event handle owned by this user.
            unsafe {
                let _ = ResetEvent(event.0);
            }
            Ok(event)
        }

        pub fn wait_timeout(&self, timeout: Duration) -> io::Result<bool> {
            let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: waiting on our owned event handle.
            match unsafe { WaitForSingleObject(self.0, ms) } {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error()),
            }
        }

        pub fn wait_blocking(&self) -> io::Result<()> {
            // SAFETY: blocking until the event is signaled.
            match unsafe { WaitForSingleObject(self.0, INFINITE) } {
                WAIT_OBJECT_0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        }

        pub fn signal(&self) -> io::Result<()> {
            // SAFETY: signaling our owned event handle.
            if unsafe { SetEvent(self.0) } == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }

    impl Drop for StopEventHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: closing the owned event handle once.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    /// Signals a named Win32 event, returning `Ok(false)` if no process holds it.
    pub fn signal_named_event(event_name: &str) -> io::Result<bool> {
        let name = to_wide_null(OsStr::new(event_name));
        // SAFETY: opening the named event with modify permission only.
        let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                return Ok(false);
            }
            return Err(error);
        }
        // SAFETY: signaling the opened event and closing our handle.
        let ok = unsafe { SetEvent(handle) };
        let err = if ok == 0 {
            Some(io::Error::last_os_error())
        } else {
            None
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        match err {
            Some(err) => Err(err),
            None => Ok(true),
        }
    }

    /// Signals a running daemon's per-instance stop event, if it exists.
    pub fn signal_stop_event(socket: &Path) -> io::Result<bool> {
        signal_named_event(&stop_event_name_for_path(socket))
    }
}

pub use platform::{LocalListener, LocalStream};
#[cfg(windows)]
pub use platform::{
    StopEventHandle, UserOnlySecurity, create_overlapped_pipe_server_raw,
    current_token_owner_sid_string, current_user_sid_string, file_id_from_handle,
    is_nofollow_refused, open_disk_file_nofollow, open_workspace_file_nofollow,
    refuse_reparse_point, signal_named_event, signal_stop_event, to_wide_null,
    verify_connected_pipe_server,
};

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        time::Duration,
    };

    use super::*;

    #[test]
    fn pipe_and_stop_event_names_are_deterministic_and_distinct_per_path() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("alpha/daemon.sock");
        let b = dir.path().join("beta/daemon.sock");
        let pipe_a = pipe_name_for_path(&a);
        let pipe_b = pipe_name_for_path(&b);
        assert!(pipe_a.starts_with(r"\\.\pipe\river-pilot-"));
        assert_eq!(pipe_a, pipe_name_for_path(&a));
        assert_ne!(pipe_a, pipe_b);
        assert_ne!(stop_event_name_for_path(&a), stop_event_name_for_path(&b));
        assert!(stop_event_name_for_path(&a).starts_with(r"Local\river-pilot-stop-"));
    }

    #[test]
    fn strip_windows_verbatim_normalizes_drive_and_unc_and_keeps_long_paths() {
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\C:\Users\runneradmin\AppData\Local\Temp"),
            Some(r"C:\Users\runneradmin\AppData\Local\Temp".to_owned())
        );
        assert_eq!(
            strip_windows_verbatim_str(r"\\?\UNC\server\share\dir"),
            Some(r"\\server\share\dir".to_owned())
        );
        assert_eq!(strip_windows_verbatim_str(r"C:\Users\ada"), None);
        let long = format!(r"\\?\C:\{}", "a".repeat(260));
        assert_eq!(strip_windows_verbatim_str(&long), None);
    }

    #[test]
    fn local_listener_and_stream_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("ipc.sock");
        let listener = LocalListener::bind(&sock).unwrap();
        let handle = std::thread::spawn(move || {
            let mut server = listener.accept().unwrap();
            let mut buf = [0u8; 5];
            server.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"hello");
            server.write_all(b"world").unwrap();
            server.flush().unwrap();
        });
        let mut client = LocalStream::connect(&sock).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.write_all(b"hello").unwrap();
        client.flush().unwrap();
        let mut reply = [0u8; 5];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"world");
        handle.join().unwrap();
    }
}
