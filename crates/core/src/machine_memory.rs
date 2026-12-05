//! How much this machine can hold, for the few sizes bounded by nothing
//! else: what an admitted phone announces for one frame or message, and a
//! thread manifest moved between hosts. A size the machine could never
//! hold is refused, closing that one connection or refusing that one move,
//! instead of failing an allocation, which aborts the whole daemon. Any
//! size the machine can actually hold is taken.

/// One frame, message or manifest may claim up to this share of physical
/// memory: a quarter, which leaves room for the copies that decoding and
/// answering it make.
const SHARE: u64 = 4;

/// This machine's physical memory in bytes, or `None` when the system will
/// not say.
pub fn physical() -> Option<u64> {
    #[cfg(unix)]
    {
        // SAFETY: `sysconf` only reads the system's configuration.
        let (pages, page) = unsafe {
            (
                libc::sysconf(libc::_SC_PHYS_PAGES),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        let pages = u64::try_from(pages).ok().filter(|pages| *pages > 0)?;
        let page = u64::try_from(page).ok().filter(|page| *page > 0)?;
        pages.checked_mul(page)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: zero-initializing POD Win32 struct and setting `dwLength`.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0 && status.ullTotalPhys > 0 {
            Some(status.ullTotalPhys)
        } else {
            None
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// The largest size one frame, message or manifest may claim here: a
/// quarter of physical memory, or as much as `usize` holds when the system
/// will not say how much there is.
pub fn share() -> usize {
    physical()
        .map(|bytes| bytes / SHARE)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .unwrap_or(usize::MAX)
}

/// `bytes` exactly, with its size in MiB or GiB to one decimal for a
/// person: two sizes a byte apart never read the same.
pub fn describe(bytes: usize) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * MIB;
    let size = bytes as f64;
    let rounded = if size >= GIB {
        format!("{:.1} GiB", size / GIB)
    } else {
        format!("{:.1} MiB", size / MIB)
    };
    format!("{bytes} bytes ({rounded})")
}
