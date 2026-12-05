//! Daemon process memory reporting, periodic heap trimming, and liveness
//! recording (`Store::record_ran`, which the next launch uses to count its
//! downtime via `store::LAST_ACTIVITY`).

use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::time::MissedTickBehavior;
use tracing::warn;

use crate::app::Core;

pub const INTERVAL: Duration = Duration::from_secs(60);

/// Every `INTERVAL`, returns the heap the allocator holds free when resident
/// memory grew `TRIM_ABOVE` past where the last trim left it or a session
/// ended or released its history since the last tick (`Agent::histories_freed`),
/// and marks that this daemon ran (`Store::record_ran`).
pub fn start(core: &Core) {
    let core = core.clone();
    core.runtime().spawn(async move {
        let mut ticks = tokio::time::interval(INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut floor = None;
        let mut freed = 0;
        loop {
            ticks.tick().await;
            tick(&core, &mut floor, &mut freed).await;
        }
    });
}

/// One tick: trims when `trims` says so and marks that this daemon ran
/// (`record_ran`). `floor` and `freed` carry from tick to tick.
pub(crate) async fn tick(core: &Core, floor: &mut Option<u64>, freed: &mut u64) {
    let now_freed = core.state.agent.histories_freed();
    let released = now_freed != *freed;
    *freed = now_freed;
    match trim_when_grown(*floor, released).await {
        Ok(left) => *floor = Some(left),
        Err(error) => warn!(
            error = format!("{error:#}"),
            "returning this daemon's free heap"
        ),
    }
    record_ran(core);
}

/// Marks that this daemon ran until now (`Store::record_ran`): every
/// minute, and as it stops, so the next launch counts its downtime from the
/// stop, or within a minute of a kill.
fn record_ran(core: &Core) {
    if let Err(error) = core.state.store.lock().record_ran() {
        warn!(
            error = format!("{error:#}"),
            "recording when this daemon last ran"
        );
    }
}

/// What the daemon records as it stops: that it ran until now.
pub fn record_stop(core: &Core) {
    record_ran(core);
}

/// How far resident memory may grow past where the last trim left it
/// before the next `trim`: about what loading one large thread's history
/// leaves behind.
pub const TRIM_ABOVE: u64 = 256 << 20;

/// Whether the sample tick trims: a session released its history since the
/// last tick, or `resident` grew `TRIM_ABOVE` past `floor`, the resident
/// bytes the last tick left.
pub(crate) fn trims(resident: u64, floor: Option<u64>, released: bool) -> bool {
    released || floor.is_some_and(|floor| resident > floor + TRIM_ABOVE)
}

/// Resident bytes now, trimming first on a blocking thread when `trims`
/// says so.
async fn trim_when_grown(floor: Option<u64>, released: bool) -> Result<u64> {
    let resident = usage()?.rss_bytes;
    if trims(resident, floor, released) {
        tokio::task::spawn_blocking(trim)
            .await
            .context("Joining the heap trim")?;
        return Ok(usage()?.rss_bytes);
    }
    Ok(floor.map_or(resident, |floor| floor.min(resident)))
}

/// Returns the heap the allocator holds free to the system. glibc keeps
/// what a large load frees in its arenas, resident or in swap, until asked;
/// other allocators and systems return it themselves, so this does nothing
/// there.
fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim takes no pointers; it only gives free heap pages
    // back to the system.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// What `process_memory` answers: this daemon's memory now, and its
/// machine's.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub now: Reading,
    pub machine: Machine,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    pub at: String,
    pub rss_bytes: u64,
    /// Absent where the system does not say (macOS).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_bytes: Option<u64>,
    /// The physical footprint Activity Monitor shows; macOS only. There the
    /// resident size also counts pages the allocator freed, which the system
    /// keeps until it needs them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footprint_bytes: Option<u64>,
}

/// The machine's RAM and swap. On macOS, available is RAM less what
/// Activity Monitor counts as Memory Used.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Machine {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
}

pub fn memory() -> Result<Memory> {
    Ok(Memory {
        now: reading()?,
        machine: machine().context("Reading this machine's memory")?,
    })
}

/// This daemon's memory now.
fn reading() -> Result<Reading> {
    let usage = usage().context("Reading this process's memory")?;
    #[cfg(target_os = "macos")]
    let footprint_bytes = Some(footprint()?);
    #[cfg(not(target_os = "macos"))]
    let footprint_bytes = None;
    Ok(Reading {
        at: crate::store::utc_now(),
        rss_bytes: usage.rss_bytes,
        swap_bytes: usage.swap_bytes,
        footprint_bytes,
    })
}

/// This process's physical footprint (`Reading::footprint_bytes`).
#[cfg(target_os = "macos")]
fn footprint() -> Result<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: getpid touches no memory of ours, and `info` has room for the
    // RUSAGE_INFO_V2 record proc_pid_rusage writes.
    let status = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error()).context("proc_pid_rusage(RUSAGE_INFO_V2)");
    }
    // SAFETY: proc_pid_rusage returned 0, so it filled `info`.
    Ok(unsafe { info.assume_init() }.ri_phys_footprint)
}

#[cfg(target_os = "linux")]
fn machine() -> Result<Machine> {
    let meminfo = fs_err::read_to_string("/proc/meminfo")?;
    let field = |name| kilobytes(&meminfo, name).context("Reading /proc/meminfo");
    Ok(Machine {
        total_bytes: field("MemTotal")?,
        available_bytes: field("MemAvailable")?,
        swap_total_bytes: field("SwapTotal")?,
        swap_free_bytes: field("SwapFree")?,
    })
}

#[cfg(target_os = "macos")]
fn machine() -> Result<Machine> {
    // SAFETY: hw.memsize is a u64 and vm.swapusage an xsw_usage, the
    // types `sysctl` reads them into.
    let (total_bytes, swap) = unsafe {
        (
            sysctl::<u64>(c"hw.memsize")?,
            sysctl::<libc::xsw_usage>(c"vm.swapusage")?,
        )
    };
    let vm = vm_statistics()?;
    // SAFETY: sysconf reads a system constant and touches no memory of ours.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    anyhow::ensure!(page > 0, "sysconf(_SC_PAGESIZE) returned {page}");
    // Activity Monitor's Memory Used: app memory (anonymous pages that are
    // not purgeable), wired memory, and the compressor's pages.
    let used_pages = u64::from(vm.internal_page_count)
        .saturating_sub(u64::from(vm.purgeable_count))
        + u64::from(vm.wire_count)
        + u64::from(vm.compressor_page_count);
    Ok(Machine {
        total_bytes,
        available_bytes: total_bytes.saturating_sub(used_pages * page as u64),
        swap_total_bytes: swap.xsu_total,
        swap_free_bytes: swap.xsu_avail,
    })
}

/// Reads sysctl `name` into a `T`.
///
/// # Safety
///
/// `T` must be the type the kernel writes for `name`, valid for any bytes.
#[cfg(target_os = "macos")]
unsafe fn sysctl<T>(name: &std::ffi::CStr) -> Result<T> {
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    let mut len = size_of::<T>();
    // SAFETY: sysctlbyname writes at most `len` bytes into `value` and
    // sets `len` to the number it wrote.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("sysctl {name:?}"));
    }
    anyhow::ensure!(
        len == size_of::<T>(),
        "sysctl {name:?} wrote {len} bytes, not {}",
        size_of::<T>()
    );
    // SAFETY: sysctlbyname filled all of `value`, and the caller promises
    // any bytes are a valid `T`.
    Ok(unsafe { value.assume_init() })
}

/// The kernel's page counts (`vm_stat`'s source).
#[cfg(target_os = "macos")]
#[expect(
    deprecated,
    reason = "libc points at the mach2 crate for mach_host_self; one call does not warrant it"
)]
fn vm_statistics() -> Result<libc::vm_statistics64> {
    use std::sync::LazyLock;

    // Each mach_host_self call adds a reference to the host port, so this
    // takes one for the life of the process.
    static HOST: LazyLock<libc::mach_port_t> = LazyLock::new(|| {
        // SAFETY: mach_host_self takes no arguments and returns a send right.
        unsafe { libc::mach_host_self() }
    });
    let mut info = std::mem::MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `info` has room for the `count` words of the HOST_VM_INFO64
    // flavor asked for, and `count` is the in-out length it requires.
    let status = unsafe {
        libc::host_statistics64(
            *HOST,
            libc::HOST_VM_INFO64,
            info.as_mut_ptr().cast(),
            &mut count,
        )
    };
    anyhow::ensure!(
        status == libc::KERN_SUCCESS,
        "host_statistics64(HOST_VM_INFO64) returned {status}"
    );
    // SAFETY: `info` started zeroed and holds only integers, so it is valid
    // whether host_statistics64 filled all of it or, on an older kernel,
    // only the leading fields of an earlier revision; the fields `machine`
    // reads are in every revision on the macOS versions River Pilot supports.
    Ok(unsafe { info.assume_init() })
}

#[cfg(target_os = "windows")]
fn machine() -> Result<Machine> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    // SAFETY: zero-initializing POD Win32 struct and setting `dwLength`.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&raw mut status) } == 0 {
        return Err(std::io::Error::last_os_error()).context("GlobalMemoryStatusEx");
    }
    let swap_total = status.ullTotalPageFile.saturating_sub(status.ullTotalPhys);
    let swap_free = status.ullAvailPageFile.saturating_sub(status.ullAvailPhys);
    Ok(Machine {
        total_bytes: status.ullTotalPhys,
        available_bytes: status.ullAvailPhys,
        swap_total_bytes: swap_total,
        swap_free_bytes: swap_free,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn machine() -> Result<Machine> {
    anyhow::bail!(
        "machine memory is not implemented on {}",
        std::env::consts::OS
    )
}

struct Usage {
    rss_bytes: u64,
    swap_bytes: Option<u64>,
}

#[cfg(target_os = "linux")]
fn usage() -> Result<Usage> {
    let statm = fs_err::read_to_string("/proc/self/statm")?;
    let pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .context("/proc/self/statm has no resident field")?
        .parse()
        .context("Parsing the resident pages in /proc/self/statm")?;
    // SAFETY: sysconf reads a system constant and touches no memory of ours.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    anyhow::ensure!(page > 0, "sysconf(_SC_PAGESIZE) returned {page}");
    let status = fs_err::read_to_string("/proc/self/status")?;
    Ok(Usage {
        rss_bytes: pages * page as u64,
        swap_bytes: Some(kilobytes(&status, "VmSwap").context("Reading /proc/self/status")?),
    })
}

/// The `name:  123 kB` line of a `/proc` status or meminfo file, in bytes.
#[cfg(target_os = "linux")]
pub(crate) fn kilobytes(file: &str, name: &str) -> Result<u64> {
    let line = file
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .with_context(|| format!("no {name} line"))?;
    let kilobytes: u64 = line
        .trim()
        .strip_suffix("kB")
        .with_context(|| format!("{name} is not in kB: {line}"))?
        .trim()
        .parse()
        .with_context(|| format!("parsing {name}: {line}"))?;
    Ok(kilobytes * 1024)
}

#[cfg(target_os = "macos")]
#[expect(
    deprecated,
    reason = "libc points at the mach2 crate for mach_task_self; one call does not warrant it"
)]
fn usage() -> Result<Usage> {
    let mut info = std::mem::MaybeUninit::<libc::mach_task_basic_info>::zeroed();
    let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
    // SAFETY: `info` has room for the `count` words of the
    // MACH_TASK_BASIC_INFO flavor asked for, and `count` is the in-out
    // length task_info requires.
    let status = unsafe {
        libc::task_info(
            libc::mach_task_self(),
            libc::MACH_TASK_BASIC_INFO,
            info.as_mut_ptr().cast(),
            &mut count,
        )
    };
    anyhow::ensure!(
        status == libc::KERN_SUCCESS,
        "task_info(MACH_TASK_BASIC_INFO) returned {status}"
    );
    // SAFETY: task_info succeeded, so it filled `info`.
    let info = unsafe { info.assume_init() };
    Ok(Usage {
        rss_bytes: info.resident_size,
        swap_bytes: None,
    })
}

#[cfg(target_os = "windows")]
fn usage() -> Result<Usage> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };

    let current = unsafe { GetCurrentProcess() };
    let mut mem: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    mem.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    if unsafe { GetProcessMemoryInfo(current, &raw mut mem, mem.cb) } == 0 {
        return Err(std::io::Error::last_os_error()).context("GetProcessMemoryInfo");
    }
    Ok(Usage {
        rss_bytes: mem.WorkingSetSize as u64,
        // On Windows, `PagefileUsage` reports total private commit charge (the
        // closest lightweight Win32 equivalent to per-process swap/commit).
        swap_bytes: Some(mem.PagefileUsage as u64),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn usage() -> Result<Usage> {
    anyhow::bail!(
        "process memory is not implemented on {}",
        std::env::consts::OS
    )
}
