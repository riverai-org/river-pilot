//! Windows stop-signal listener for the River Pilot daemon.
//!
//! Listens for both console Ctrl+C (`tokio::signal::ctrl_c`) and an optional
//! per-instance Win32 Named Event (`Local\river-pilot-stop-...`) signaled by
//! `river-pilot daemon stop`, returning a graceful [`Stop`] event matching the
//! Unix `stop_signal` API.

use std::{ffi::OsStr, fmt, os::windows::ffi::OsStrExt, sync::Arc};

use anyhow::Result;
use tokio::sync::mpsc;
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree, WAIT_OBJECT_0,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
        },
        DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetTokenInformation,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_OWNER,
        TOKEN_QUERY, TOKEN_USER, TokenOwner, TokenUser,
    },
    System::Threading::{
        CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, ResetEvent, SetEvent,
        WaitForSingleObject,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    SIGINT,
    SIGTERM,
}

impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SIGINT => f.write_str("SIGINT"),
            Self::SIGTERM => f.write_str("SIGTERM"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Stop {
    pub signal: Signal,
    pub sender: Sender,
}

#[derive(Clone, Debug)]
pub struct Sender {
    pub pid: i32,
    pub command: Option<String>,
    pub scope: Option<String>,
    pub origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Kernel,
    Outside,
    Tool(String),
    Unidentified(String),
}

impl Sender {
    pub fn stops(&self) -> bool {
        matches!(self.origin, Origin::Kernel | Origin::Outside)
    }
}

impl fmt::Display for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.origin {
            Origin::Kernel => write!(f, "the kernel (Ctrl-C)"),
            Origin::Outside => write!(f, "river-pilot daemon stop"),
            Origin::Tool(why) => write!(f, "pid {}, a tool command: {why}", self.pid),
            Origin::Unidentified(why) => write!(f, "pid {}, unidentified: {why}", self.pid),
        }
    }
}

struct OwnedEvent(HANDLE);

// SAFETY: Win32 Event handles are thread-safe kernel objects.
unsafe impl Send for OwnedEvent {}
unsafe impl Sync for OwnedEvent {}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: closing the owned event handle once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn current_user_sid_string() -> std::io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: querying the current process's user token.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0
        || token.is_null()
    {
        return Err(std::io::Error::last_os_error());
    }
    let mut needed: u32 = 0;
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &raw mut needed);
    }
    if (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
        let err = std::io::Error::last_os_error();
        unsafe {
            let _ = CloseHandle(token);
        }
        return Err(err);
    }
    let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
    let mut buf = vec![0usize; words];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    unsafe {
        let _ = CloseHandle(token);
    }
    if ok == 0 || (needed as usize) < std::mem::size_of::<TOKEN_USER>() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `buf` is aligned for `usize` (>= `align_of::<TOKEN_USER>()`) and at least
    // `size_of::<TOKEN_USER>()` bytes long.
    let sid = unsafe {
        std::ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_USER>())
            .User
            .Sid
    };
    let mut sid_wide: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &raw mut sid_wide) } == 0 || sid_wide.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let sid_string = unsafe {
        let mut len = 0usize;
        while *sid_wide.add(len) != 0 {
            len += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(sid_wide, len));
        let _ = LocalFree(sid_wide.cast());
        value
    };
    Ok(sid_string)
}

const LOCAL_SYSTEM_SID: &str = "S-1-5-18";
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

fn sid_to_string(sid: PSID) -> std::io::Result<String> {
    if sid.is_null() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "null Windows SID",
        ));
    }
    let mut wide_sid: *mut u16 = std::ptr::null_mut();
    // SAFETY: `sid` is a valid non-null Windows SID; `wide_sid` is freed via `LocalFree`.
    if unsafe { ConvertSidToStringSidW(sid, &raw mut wide_sid) } == 0 || wide_sid.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let mut len = 0usize;
    // SAFETY: `wide_sid` is NUL-terminated UTF-16 allocated by `ConvertSidToStringSidW`.
    while unsafe { *wide_sid.add(len) } != 0 {
        len += 1;
    }
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(wide_sid, len) });
    // SAFETY: freeing the string buffer allocated by `ConvertSidToStringSidW`.
    unsafe {
        let _ = LocalFree(wide_sid.cast());
    }
    Ok(text)
}

fn current_token_owner_sid_string() -> std::io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: opening current process token with read-only `TOKEN_QUERY`.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
    if ok == 0 || token.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    struct TokenGuard(HANDLE);
    impl Drop for TokenGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _token_guard = TokenGuard(token);

    let mut needed: u32 = 0;
    let _ =
        unsafe { GetTokenInformation(token, TokenOwner, std::ptr::null_mut(), 0, &raw mut needed) };
    let min_len = std::mem::size_of::<TOKEN_OWNER>();
    if (needed as usize) < min_len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid TokenOwner buffer size {needed} (< {min_len})"),
        ));
    }
    let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
    let mut buf = vec![0usize; words];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenOwner,
            buf.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if ok == 0 || (needed as usize) < min_len {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `buf` is pointer-aligned (`Vec<usize>`) and at least `size_of::<TOKEN_OWNER>()`.
    let owner = unsafe { &*(buf.as_ptr().cast::<TOKEN_OWNER>()) };
    sid_to_string(owner.Owner)
}

fn verify_kernel_object_owner_only(
    handle: HANDLE,
    expected_sid: &str,
    label: &str,
) -> std::io::Result<()> {
    let token_owner_sid = current_token_owner_sid_string().ok();
    let mut owner_sid: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: querying owner and DACL of a valid kernel object handle; `sd` is freed via `LocalFree`.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner_sid,
            std::ptr::null_mut(),
            &raw mut dacl,
            std::ptr::null_mut(),
            &raw mut sd,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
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
    let owner_ok = owner.eq_ignore_ascii_case(expected_sid)
        || token_owner_sid
            .as_deref()
            .is_some_and(|tok| owner.eq_ignore_ascii_case(tok));
    if !owner_ok {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing pre-existing {label} owned by {owner}, expected {expected_sid}"),
        ));
    }
    if dacl.is_null() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing pre-existing {label} with null DACL (world-accessible)"),
        ));
    }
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
        return Err(std::io::Error::last_os_error());
    }
    for i in 0..size_info.AceCount {
        let mut ace_ptr = std::mem::MaybeUninit::<*mut std::ffi::c_void>::zeroed();
        if unsafe { GetAce(dacl, i, ace_ptr.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `ace_ptr` was zero-initialized and populated by `GetAce`.
        let Some(ace_ptr) = std::ptr::NonNull::new(unsafe { ace_ptr.assume_init() }) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("GetAce returned null ACE pointer for {label}"),
            ));
        };
        // SAFETY: `GetAce` succeeded and returned a non-null ACE within `dacl`; every ACE begins
        // with an `ACE_HEADER`.
        let header = unsafe { std::ptr::read_unaligned(ace_ptr.as_ptr().cast::<ACE_HEADER>()) };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "refusing pre-existing {label} with unexpected ACE type {}",
                    header.AceType
                ),
            ));
        }
        if usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "refusing pre-existing {label} with truncated ACE size {}",
                    header.AceSize
                ),
            ));
        }
        // SAFETY: `header.AceSize >= size_of::<ACCESS_ALLOWED_ACE>()`, and offsetting the raw
        // pointer directly preserves the ACL buffer's provenance across the variable-length SID
        // instead of narrowing it through `&ACCESS_ALLOWED_ACE`.
        let trustee_sid = unsafe {
            ace_ptr
                .as_ptr()
                .cast::<u8>()
                .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                .cast::<std::ffi::c_void>()
        };
        let trustee = sid_to_string(trustee_sid)?;
        let allowed = trustee.eq_ignore_ascii_case(expected_sid)
            || trustee.eq_ignore_ascii_case(LOCAL_SYSTEM_SID);
        if !allowed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "refusing pre-existing {label} granting access to unexpected SID {trustee}"
                ),
            ));
        }
    }
    Ok(())
}

fn create_user_event(name: &str) -> std::io::Result<OwnedEvent> {
    let sid = current_user_sid_string()?;
    let sddl: Vec<u16> = OsStr::new(&format!(
        "O:{sid}D:P(A;;GA;;;{sid})(A;;GA;;;{LOCAL_SYSTEM_SID})"
    ))
    .encode_wide()
    .chain(std::iter::once(0))
    .collect();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: constructing a current-user-only security descriptor.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let wide_name: Vec<u16> = OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: creating the per-instance named shutdown event with our current-user DACL.
    let handle = unsafe { CreateEventW(&raw const attrs, 1, 0, wide_name.as_ptr()) };
    let last_err = unsafe { GetLastError() };
    unsafe {
        let _ = LocalFree(sd.cast());
    }
    if handle.is_null() {
        return Err(std::io::Error::from_raw_os_error(last_err as i32));
    }
    let event = OwnedEvent(handle);
    // If another handle already held this named event, `CreateEventW` ignored
    // `attrs.lpSecurityDescriptor`. Verify ownership and DACL before trusting it
    // so another session account cannot pre-create a permissive event to signal shutdown.
    if last_err == ERROR_ALREADY_EXISTS {
        verify_kernel_object_owner_only(event.0, &sid, "shutdown event")?;
    }
    // Clear any pre-existing signaled state if a previous handle of ours briefly
    // kept this named event alive across a fast restart.
    // SAFETY: `event.0` is a verified manual-reset event handle owned by this user.
    unsafe {
        let _ = ResetEvent(event.0);
    }
    Ok(event)
}

pub struct Stops {
    rx: Option<mpsc::UnboundedReceiver<Stop>>,
    // Held to wake and release the background event-waiter thread on drop.
    event: Option<Arc<OwnedEvent>>,
}

impl Drop for Stops {
    fn drop(&mut self) {
        if let Some(event) = &self.event {
            // Wake the waiting thread so it exits cleanly instead of leaking.
            unsafe {
                let _ = SetEvent(event.0);
            }
        }
    }
}

impl Stops {
    pub fn lost(&self) -> u64 {
        0
    }

    pub async fn next(&mut self) -> Result<Stop> {
        let recv_event = async {
            match self.rx.as_mut() {
                Some(rx) => rx
                    .recv()
                    .await
                    .ok_or_else(|| anyhow::anyhow!("stop signal channel closed")),
                None => std::future::pending().await,
            }
        };
        let mut shutdown = tokio::signal::windows::ctrl_shutdown().ok();
        let mut logoff = tokio::signal::windows::ctrl_logoff().ok();
        let recv_shutdown = async {
            match shutdown.as_mut() {
                Some(sig) => sig.recv().await,
                None => std::future::pending().await,
            }
        };
        let recv_logoff = async {
            match logoff.as_mut() {
                Some(sig) => sig.recv().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            received = recv_event => received,
            ctrl_c = tokio::signal::ctrl_c() => {
                ctrl_c?;
                Ok(Stop {
                    signal: Signal::SIGINT,
                    sender: Sender {
                        pid: 0,
                        command: None,
                        scope: None,
                        origin: Origin::Kernel,
                    },
                })
            }
            Some(()) = recv_shutdown => Ok(Stop {
                signal: Signal::SIGTERM,
                sender: Sender {
                    pid: 0,
                    command: None,
                    scope: None,
                    origin: Origin::Kernel,
                },
            }),
            Some(()) = recv_logoff => Ok(Stop {
                signal: Signal::SIGTERM,
                sender: Sender {
                    pid: 0,
                    command: None,
                    scope: None,
                    origin: Origin::Kernel,
                },
            }),
        }
    }
}

/// Starts listening for console Ctrl+C stops.
pub fn listen() -> Result<Stops> {
    Ok(Stops {
        rx: None,
        event: None,
    })
}

/// Starts listening for console Ctrl+C AND a per-instance Win32 Named Event
/// (`Local\river-pilot-stop-...`) signaled by `river-pilot daemon stop`.
pub fn listen_with_event(event_name: &str) -> Result<Stops> {
    let event = Arc::new(create_user_event(event_name)?);
    let (tx, rx) = mpsc::unbounded_channel();
    let waiter = event.clone();
    std::thread::Builder::new()
        .name("river-pilot-stop-event".into())
        .spawn(move || {
            // SAFETY: waiting on the valid Win32 event handle owned by `waiter`.
            let waited = unsafe { WaitForSingleObject(waiter.0, INFINITE) };
            if waited == WAIT_OBJECT_0 {
                let _ = tx.send(Stop {
                    signal: Signal::SIGTERM,
                    sender: Sender {
                        pid: 0,
                        command: None,
                        scope: None,
                        origin: Origin::Outside,
                    },
                });
            }
        })?;
    Ok(Stops {
        rx: Some(rx),
        event: Some(event),
    })
}

pub fn record_scope(_unit: &str) {}
pub fn record_mark(_thread: &str) {}

pub fn sender(pid: i32) -> Sender {
    Sender {
        pid,
        command: None,
        scope: None,
        origin: Origin::Outside,
    }
}

pub fn descends_from(_pid: i32, _ancestor: i32) -> Option<bool> {
    Some(false)
}

pub fn arguments(_pid: i32) -> Option<Vec<String>> {
    None
}
