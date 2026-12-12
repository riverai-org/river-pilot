//! Android Emulator discovery, headless lifecycle, and targeted ADB package and intent actions.
//!
//! Works on macOS and Linux wherever the Android SDK (`emulator` and `adb`) is installed. Only
//! local Android Virtual Devices (`android:<AVD_NAME>`) are listed or controlled; physical USB or
//! network devices are never exposed.
//!
//! Every program it starts runs in a process group of its own through `river_pilot_process`. Each
//! `emulator` and `adb` command runs to its end within its limit, its whole group killed when it
//! ends, overruns its limit, or is canceled. A booted emulator leads its own group: one that
//! fails to boot, or is not booted in time, has its whole group killed; one that boots is left
//! running past the call and reaped when it exits.

pub(crate) mod a11y;
#[cfg(test)]
mod a11y_tests;
pub(crate) mod a11y_tree;
pub(crate) mod adb_client;
pub(crate) mod grpc;
mod jwk;
pub(crate) mod session;
#[cfg(all(test, unix))]
pub(crate) mod tests;

use std::collections::{HashMap, VecDeque};
use std::io::Read;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use grpc::{Client, EndpointInfo, VM_STATE_SHUTDOWN};
use parking_lot::Mutex;
use river_pilot_harness::environment::{Grouped, Leftovers, Owned};
pub(crate) use session::Session;

use crate::simulator::{Cancel, Device, Error, FoldableInfo, Result, Screen};

const ANDROID_PREFIX: &str = "android:";

/// How often a shutdown looks for the emulator's process to be gone.
/// Confirmed by the maintainer, Nov 30, 2026.
const CMD_POLL: Duration = Duration::from_millis(50);

/// The limit of each `emulator` or `adb` command that reads the host's state: the AVD list, a
/// device's boot flag or name, `adb emu kill`.
/// Confirmed by the maintainer, Nov 30, 2026.
const DISCOVERY_CMD_TIMEOUT: Duration = Duration::from_secs(3);

/// The limit of each `adb` action: an install, a launch, a URL opened, a button pressed on an AVD
/// with keyboard input off, a boot's wait for its broadcasts to be handled.
/// Confirmed by the maintainer, Nov 30, 2026.
const ADB_ACTION_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a boot looks for the device to have finished booting and handled its broadcasts.
/// Confirmed by the maintainer, Nov 30, 2026.
const BOOT_POLL: Duration = Duration::from_millis(500);

/// How long a boot may take; past it, an emulator the boot started is stopped, its whole group
/// killed.
/// Confirmed by the maintainer, Nov 30, 2026.
const BOOT_TIMEOUT: Duration = Duration::from_secs(180);

/// How long a shutdown waits for the emulator to exit; past it, the shutdown fails and the
/// emulator is left running, never killed.
/// Confirmed by the maintainer, Nov 30, 2026.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// The most of a starting emulator's output kept to explain why it exited. It covers both its
/// stdout and its stderr, read from one pipe, where upstream kept stderr alone: the emulator
/// writes its log, fatal errors included, to stdout, so stderr alone said nothing.
/// Confirmed by the maintainer, Nov 30, 2026.
const OUTPUT_TAIL_LIMIT: usize = 8 * 1024;

/// The tail of a starting emulator's output (stdout and stderr), kept while its boot waits
/// (`None` after).
type OutputTail = Arc<Mutex<Option<VecDeque<u8>>>>;

#[derive(Debug, Clone)]
pub(crate) struct Sdk {
    pub emulator: PathBuf,
    pub adb: PathBuf,
}

/// Where this host's Android tools and state are: the SDK's programs, the AVD folder, and the
/// folder running emulators announce themselves in (`pid_<pid>.ini`).
pub(crate) struct Host {
    pub sdk: Sdk,
    pub avd_home: Option<PathBuf>,
    pub discovery: Option<PathBuf>,
}

impl Host {
    fn from_env() -> Result<Self> {
        Ok(Self {
            sdk: require_sdk()?,
            avd_home: avd_home(),
            discovery: discovery_dir(),
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RunningEmulator {
    pub pid: u32,
    pub avd_name: String,
    pub serial: String,
    pub endpoint: EndpointInfo,
    pub screen: Option<Screen>,
    /// Whether its AVD's config turns keyboard input on or off (`hw.keyboard`), if it says.
    pub keyboard: Option<bool>,
    /// When its discovery file was written, as it started.
    pub started: Option<SystemTime>,
}

pub fn is_android(id: &str) -> bool {
    id.starts_with(ANDROID_PREFIX)
}

pub(crate) fn avd_name(id: &str) -> Result<&str> {
    id.strip_prefix(ANDROID_PREFIX)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Error::Device(format!("invalid Android emulator id {id:?}")))
}

/// Whether this host has the Android SDK's emulator and adb.
pub fn available() -> bool {
    cfg!(any(target_os = "macos", target_os = "linux")) && sdk_root().is_some()
}

pub(crate) fn sdk_root() -> Option<Sdk> {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return None;
    }
    let mut candidates = Vec::new();
    for env_var in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(value) = std::env::var_os(env_var)
            && !value.is_empty()
        {
            candidates.push(PathBuf::from(value));
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        let home = PathBuf::from(home);
        if cfg!(target_os = "macos") {
            candidates.push(home.join("Library/Android/sdk"));
        } else {
            candidates.push(home.join("Android/Sdk"));
        }
    }
    candidates.into_iter().find_map(sdk_at)
}

pub(crate) fn sdk_at(root: PathBuf) -> Option<Sdk> {
    let emulator = root.join("emulator/emulator");
    let adb = root.join("platform-tools/adb");
    (is_executable(&emulator) && is_executable(&adb)).then_some(Sdk { emulator, adb })
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
    }
}

fn require_sdk() -> Result<Sdk> {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return Err(Error::Unsupported);
    }
    sdk_root().ok_or_else(|| {
        Error::Device(
            "Android SDK not found (install Android Emulator and Platform-Tools or set ANDROID_HOME)"
                .into(),
        )
    })
}

pub(crate) fn avd_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ANDROID_AVD_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("ANDROID_USER_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("avd"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".android/avd"))
}

pub(crate) fn discovery_dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        return Some(PathBuf::from(home).join("Library/Caches/TemporaryItems/avd/running"));
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(runtime).join("avd/running"));
        }
        let uid = rustix::process::getuid().as_raw();
        Some(PathBuf::from(format!("/run/user/{uid}/avd/running")))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Strictly checks whether Android emulator `udid` is positively confirmed to be powered off:
/// returns `false` whenever the SDK or discovery directory cannot be resolved, `emulator -list-avds`
/// fails or omits the AVD, any live `pid_*.ini` discovery entry fails to read, parse, or resolve
/// its AVD name, or `adb devices` fails or reports a local `emulator-*` serial whose AVD matches
/// (or cannot be identified).
pub(crate) fn is_confirmed_off(udid: &str, cancel: &Cancel) -> bool {
    let Ok(host) = Host::from_env() else {
        return false;
    };
    is_confirmed_off_on(&host, udid, cancel, pid_alive)
}

pub(crate) fn is_confirmed_off_on(
    host: &Host,
    udid: &str,
    cancel: &Cancel,
    is_alive: impl Fn(u32) -> bool,
) -> bool {
    if cancel.check().is_err() {
        return false;
    }
    let Ok(wanted) = avd_name(udid) else {
        return false;
    };
    let Some(dir) = host.discovery.as_deref() else {
        return false;
    };
    let Ok(avds) = list_avds(&host.sdk, cancel, DISCOVERY_CMD_TIMEOUT) else {
        return false;
    };
    if !avds.iter().any(|name| name == wanted) {
        return false;
    }
    match std::fs::read_dir(dir) {
        Ok(read_dir) => {
            for item in read_dir {
                let Ok(entry) = item else {
                    return false;
                };
                let path = entry.path();
                let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                    return false;
                };
                if file_name.starts_with("pid_") {
                    let Some(pid) = parse_discovery_pid(file_name) else {
                        return false;
                    };
                    if !is_alive(pid) {
                        continue;
                    }
                    let Ok(contents) = std::fs::read_to_string(&path) else {
                        return false;
                    };
                    let Some(running) = parse_discovery_ini(pid, &contents) else {
                        return false;
                    };
                    let resolved_avd = if running.avd_name.is_empty() {
                        let Ok(name) =
                            adb_avd_name(&host.sdk, &running.serial, cancel, DISCOVERY_CMD_TIMEOUT)
                        else {
                            return false;
                        };
                        name
                    } else {
                        running.avd_name
                    };
                    if resolved_avd == wanted {
                        return false;
                    }
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let mut adb_cmd = Grouped::new(&host.sdk.adb);
    adb_cmd.arg("devices");
    let Ok(adb_out) = run_command(adb_cmd, cancel, DISCOVERY_CMD_TIMEOUT, "adb devices") else {
        return false;
    };
    for line in adb_out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }
        let Some(serial) = trimmed.split_whitespace().next() else {
            continue;
        };
        if is_local_emulator_serial(serial) {
            let Ok(name) = adb_avd_name(&host.sdk, serial, cancel, DISCOVERY_CMD_TIMEOUT) else {
                return false;
            };
            if name == wanted {
                return false;
            }
        }
    }
    true
}

/// Every configured local AVD, joined with running emulator state.
pub fn devices(cancel: &Cancel) -> Result<Vec<Device>> {
    devices_on(&Host::from_env()?, cancel)
}

pub(crate) fn devices_on(host: &Host, cancel: &Cancel) -> Result<Vec<Device>> {
    cancel.check()?;
    let avds = list_avds(&host.sdk, cancel, DISCOVERY_CMD_TIMEOUT)?;
    let running = discover_running(host, cancel, DISCOVERY_CMD_TIMEOUT)?;
    let now = SystemTime::now();

    let mut devices = Vec::with_capacity(avds.len());
    for name in avds {
        cancel.check()?;
        let meta = host
            .avd_home
            .as_deref()
            .map(|dir| read_avd_metadata(dir, &name))
            .unwrap_or_default();
        let active = running.iter().find(|entry| entry.avd_name == name);
        let (state, screen, uptime_secs) = match active {
            Some(entry) => {
                let booted =
                    is_guest_booted(&host.sdk, &entry.serial, cancel, DISCOVERY_CMD_TIMEOUT)?;
                let state = if booted { "Booted" } else { "Booting" };
                let screen = if booted {
                    entry.screen.clone().or_else(|| meta.screen.clone())
                } else {
                    None
                };
                // Its age is its discovery file's, written as it started.
                let uptime = entry
                    .started
                    .and_then(|started| now.duration_since(started).ok())
                    .map(|age| age.as_secs());
                (state.to_owned(), screen, uptime)
            }
            None => ("Shutdown".to_owned(), None, None),
        };
        devices.push(Device {
            udid: format!("{ANDROID_PREFIX}{name}"),
            name: meta.display_name.unwrap_or_else(|| name.replace('_', " ")),
            runtime: meta.runtime.unwrap_or_else(|| "Android".to_owned()),
            state,
            screen,
            uptime_secs,
            foldable: meta.foldable,
            owner_thread_ids: None,
            isolated: None,
            usage_state: None,
            active_thread_id: None,
        });
    }
    Ok(devices)
}

/// Arguments passed to `emulator` when starting `avd` headlessly.
///
/// On macOS, `-no-window` causes `hw.gpu.mode=auto` to fall back to CPU SwiftShader; adding
/// `-gpu host` keeps the emulator headless with no window while using Metal/MoltenVK.
pub(crate) fn emulator_boot_args(avd: &str) -> Vec<&str> {
    let mut args = vec![
        "-avd",
        avd,
        "-no-window",
        "-no-boot-anim",
        "-grpc-use-token",
    ];
    if cfg!(target_os = "macos") {
        args.extend(["-gpu", "host"]);
    }
    args
}

/// Boots the named AVD headlessly (`-no-window -no-boot-anim -grpc-use-token`, plus `-gpu host` on
/// macOS) and waits until
/// Android reports `sys.boot_completed=1`, the emulator's gRPC controller is ready, and the
/// broadcasts booting set off have been handled (`broadcasts_idle`). `true` when this call
/// started the emulator, `false` when it found one already starting or running, someone
/// else's: River Pilot never shuts that one down on its own (`simulator::lifecycle`).
pub fn boot(udid: &str, cancel: &Cancel) -> Result<bool> {
    boot_on(&Host::from_env()?, udid, BOOT_TIMEOUT, cancel)
}

/// `boot` on `host`, waiting at most `limit` (`BOOT_TIMEOUT`).
pub(crate) fn boot_on(host: &Host, udid: &str, limit: Duration, cancel: &Cancel) -> Result<bool> {
    let avd = avd_name(udid)?;
    cancel.check()?;
    let known = list_avds(&host.sdk, cancel, DISCOVERY_CMD_TIMEOUT)?;
    if !known.iter().any(|entry| entry == avd) {
        return Err(Error::Device(format!(
            "no Android virtual device named {avd:?}"
        )));
    }
    if let Some(existing) = discover_running(host, cancel, DISCOVERY_CMD_TIMEOUT)?
        .into_iter()
        .find(|entry| entry.avd_name == avd)
    {
        let deadline = Instant::now() + limit;
        return match wait_until_booted(
            host,
            avd,
            Started::Running(existing.pid),
            deadline,
            limit,
            cancel,
        )? {
            Waited::Booted => Ok(false),
            Waited::Exited => Err(Error::Device(format!(
                "Android emulator {avd} exited while starting"
            ))),
        };
    }

    let starting = |error: std::io::Error| {
        Error::Device(format!("starting Android emulator for {avd}: {error}"))
    };
    // Its output and its error output go to one pipe: the emulator writes its log, a fatal
    // error included, to its output, and a failed boot reports the end of what it wrote.
    let (pipe, writer) = std::io::pipe().map_err(starting)?;
    let output = writer.try_clone().map_err(starting)?;
    let mut command = Grouped::new(&host.sdk.emulator);
    command
        .args(emulator_boot_args(avd))
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(writer);
    // It leads a process group of its own, and what it starts is its own once it exits by
    // itself (`Keep`): a booted emulator outlives this call.
    let emulator = command.spawn_owned(Leftovers::Keep).map_err(starting)?;
    // The command holds this process's ends of the pipe for writing; once they go, only the
    // emulator and what it starts hold any.
    drop(command);
    let pid = emulator.id();
    // Drained as it comes, so the emulator never blocks on a full pipe, keeping only a bounded
    // tail while the boot waits. The reader is told over `stop` how to end (`drain_until_told`),
    // and says on `drained` when it has; a reader that never started drops its sender, which
    // says the same.
    let output_tail: OutputTail =
        Arc::new(Mutex::new(Some(VecDeque::with_capacity(OUTPUT_TAIL_LIMIT))));
    let (drained_tx, drained) = std::sync::mpsc::channel::<()>();
    let sink = Arc::clone(&output_tail);
    #[cfg(unix)]
    let (stop, told) = match UnixStream::pair() {
        Ok((tell, told)) => (Some(tell), Some(told)),
        Err(error) => {
            tracing::warn!(%error, "no channel to tell the Android emulator's reader to stop");
            (None, None)
        }
    };
    #[cfg(not(unix))]
    let (stop, told): (Option<()>, Option<()>) = (None, None);
    if let Err(error) = std::thread::Builder::new()
        .name(format!("android-output-{pid}"))
        .spawn(move || {
            #[cfg(unix)]
            match told {
                Some(told) => drain_until_told(pipe, &sink, told),
                None => drain(pipe, &sink),
            }
            #[cfg(not(unix))]
            {
                let _ = told;
                drain(pipe, &sink);
            }
            let _ = drained_tx.send(());
        })
    {
        tracing::warn!(%error, "no thread to read the Android emulator's output");
    }
    let deadline = Instant::now() + limit;
    let result = wait_until_booted(
        host,
        avd,
        Started::Spawned(&emulator),
        deadline,
        limit,
        cancel,
    );
    match result {
        Ok(Waited::Booted) => {
            // Kept no longer once the boot settles; the reader goes on to the pipe's end.
            *output_tail.lock() = None;
            #[cfg(unix)]
            if let Some(mut tell) = stop
                && let Err(error) = tell.write_all(b"k")
            {
                tracing::warn!(%error, "could not tell the Android emulator's reader to go on");
            }
            #[cfg(not(unix))]
            let _ = stop;
            leave_running(emulator);
            Ok(true)
        }
        Ok(Waited::Exited) => {
            // Ended first: its group, what it left running included, is killed until it is
            // empty, and it is reaped, so all it wrote is in the pipe. The reader is told to stop
            // and reads what is there, without waiting for the pipe's end, which a process
            // outside the group can hold off for as long as it runs; the error carries the end
            // of it.
            drop(emulator);
            #[cfg(unix)]
            drop(stop);
            #[cfg(not(unix))]
            let _ = stop;
            let _ = drained.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            let bytes: Vec<u8> = output_tail.lock().take().map(Vec::from).unwrap_or_default();
            let detail = String::from_utf8_lossy(&bytes).trim().to_owned();
            Err(Error::Device(format!(
                "Android emulator {avd} exited while starting: {detail}"
            )))
        }
        Err(error) => {
            *output_tail.lock() = None;
            // Its leader is still unreaped (the wait never reaps it), so the group is its own:
            // dropping it kills the whole group, what it started included, until it is empty,
            // then reaps the leader. The reader stops with it.
            drop(emulator);
            #[cfg(unix)]
            drop(stop);
            #[cfg(not(unix))]
            let _ = stop;
            Err(error)
        }
    }
}

/// Leaves a booted emulator running and reaps it when it exits, on a thread of its own, so its
/// pid never stays a zombie. Its group is never signalled from here.
fn leave_running(emulator: Owned) {
    let pid = emulator.id();
    let held = Arc::new(Mutex::new(Some(emulator)));
    let reaper = Arc::clone(&held);
    let spawned = std::thread::Builder::new()
        .name(format!("android-reap-{pid}"))
        .spawn(move || {
            let Some(emulator) = reaper.lock().take() else {
                return;
            };
            match emulator.wait_exited() {
                Ok(()) => {
                    if let Err(error) = emulator.reap() {
                        tracing::debug!(%error, pid, "could not reap the Android emulator");
                    }
                }
                Err(error) => {
                    // Dropped, it would kill the running emulator: left alone instead.
                    tracing::warn!(%error, pid, "could not wait for the Android emulator");
                    std::mem::forget(emulator);
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, pid, "no thread to reap the Android emulator; it is left unreaped");
        if let Some(emulator) = held.lock().take() {
            std::mem::forget(emulator);
        }
    }
}

fn drain(mut pipe: impl Read, sink: &OutputTail) {
    let mut buf = [0u8; 4096];
    while let Ok(read) = pipe.read(&mut buf) {
        if read == 0 {
            break;
        }
        keep_tail(sink, &buf[..read]);
    }
}

fn keep_tail(sink: &OutputTail, bytes: &[u8]) {
    if let Some(tail) = sink.lock().as_mut() {
        for &byte in bytes {
            if tail.len() == OUTPUT_TAIL_LIMIT {
                tail.pop_front();
            }
            tail.push_back(byte);
        }
    }
}

/// `drain`, until `told` says how to end. A byte on it lets the reader go on to the pipe's end,
/// as for a booted emulator. Its writer dropped without one tells it to stop: it reads what the
/// pipe holds now, without waiting for more, since a process outside the emulator's group may
/// hold the pipe open for as long as it runs, then ends.
#[cfg(unix)]
fn drain_until_told(mut pipe: std::io::PipeReader, sink: &OutputTail, mut told: UnixStream) {
    use rustix::event::{PollFd, PollFlags, poll};
    let mut buf = [0u8; 4096];
    loop {
        let (readable, telling) = {
            let mut fds = [
                PollFd::new(&pipe, PollFlags::IN),
                PollFd::new(&told, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
                Ok(_) => (!fds[0].revents().is_empty(), !fds[1].revents().is_empty()),
                Err(rustix::io::Errno::INTR) => continue,
                // Unable to wait on both: it reads on to the pipe's end, as `drain` does.
                Err(_) => break,
            }
        };
        if telling {
            let mut word = [0u8; 1];
            if matches!(told.read(&mut word), Ok(1)) {
                break;
            }
            // Stopped: what the pipe holds now, read without blocking, and no more.
            if rustix::io::ioctl_fionbio(&pipe, true).is_ok() {
                drain(&mut pipe, sink);
            }
            return;
        }
        if readable {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(read) => keep_tail(sink, &buf[..read]),
            }
        }
    }
    drain(pipe, sink);
}

/// The boot the emulator of `udid` is in, as `simulator::boot_instance_id` names it: its
/// process (`android-pid:<pid>`), from the file a running emulator announces itself in. An
/// error, saying why, when none runs, or that cannot be told.
pub(crate) fn boot_instance(udid: &str) -> std::result::Result<String, String> {
    let running = resolve_running(udid, &Cancel::default()).map_err(|error| error.to_string())?;
    Ok(format!("android-pid:{}", running.pid))
}

/// Resolves the live `HelperTarget` (`adb` + `emulator-<digits>` serial) for `udid` when booted,
/// allowing `release_a11y` and consent revocation to release helpers started by sibling processes.
pub(crate) fn try_resolve_helper_target(udid: &str, cancel: &Cancel) -> Option<a11y::HelperTarget> {
    let host = Host::from_env().ok()?;
    let running = resolve_running_on(&host, udid, cancel).ok()?;
    a11y::HelperTarget::with_sdk_and_serial(
        udid,
        &running.serial,
        Some(running.pid),
        Some(host.sdk),
    )
    .ok()
}

/// Cleanly shuts down the running Android emulator for `udid`.
pub fn shutdown(udid: &str, cancel: &Cancel) -> Result<()> {
    shutdown_on(&Host::from_env()?, udid, SHUTDOWN_TIMEOUT, cancel)
}

/// `shutdown` on `host`, waiting at most `limit` (`SHUTDOWN_TIMEOUT`) for the emulator to exit.
/// One still running then is reported and left running.
pub(crate) fn shutdown_on(host: &Host, udid: &str, limit: Duration, cancel: &Cancel) -> Result<()> {
    let avd = avd_name(udid)?;
    cancel.check()?;
    let Some(running) = discover_running(host, cancel, DISCOVERY_CMD_TIMEOUT)?
        .into_iter()
        .find(|entry| entry.avd_name == avd)
    else {
        return Err(Error::Device(format!(
            "Android emulator {udid} is not running"
        )));
    };
    let grpc_shutdown = shutdown_via_grpc(&running.endpoint, cancel);
    if let Err(Error::Canceled) = grpc_shutdown {
        return Err(Error::Canceled);
    }
    if grpc_shutdown.is_err()
        && let Err(error) = run_command(
            adb_command(&host.sdk, &running.serial, &["emu", "kill"]),
            cancel,
            DISCOVERY_CMD_TIMEOUT,
            "adb emu kill",
        )
    {
        tracing::debug!(%error, "adb emu kill failed");
    }
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        cancel.check()?;
        if !pid_alive(running.pid) {
            return Ok(());
        }
        cancel.sleep(CMD_POLL)?;
    }
    Err(Error::Device(format!(
        "Android emulator {udid} did not shut down within {}s",
        limit.as_secs()
    )))
}

/// Rejects APK paths that are empty, contain NUL, or start with `-` (which
/// `adb install` or `pm install` would parse as options).
pub(crate) fn validate_apk_path(apk_path: &str) -> Result<()> {
    if apk_path.trim().is_empty() {
        return Err(Error::Input("Android APK path must not be empty".into()));
    }
    if apk_path.contains('\0') {
        return Err(Error::Input("Android APK path contains a NUL byte".into()));
    }
    if apk_path.starts_with('-') {
        return Err(Error::Input(format!(
            "Android APK path must not start with '-': {apk_path:?}"
        )));
    }
    Ok(())
}

/// Rejects Android package or component identifiers that are empty, contain
/// NUL, or start with `-` (which `cmd package` or `am` would parse as options).
pub(crate) fn validate_app_id(app_id: &str) -> Result<()> {
    if app_id.trim().is_empty() {
        return Err(Error::Input("Android app_id must not be empty".into()));
    }
    if app_id.contains('\0') {
        return Err(Error::Input("Android app_id contains a NUL byte".into()));
    }
    if app_id.starts_with('-') {
        return Err(Error::Input(format!(
            "Android app_id must not start with '-': {app_id:?}"
        )));
    }
    Ok(())
}

/// Installs an `.apk` onto the running Android emulator `udid`.
pub fn install(udid: &str, apk_path: &str, cancel: &Cancel) -> Result<()> {
    validate_apk_path(apk_path)?;
    install_on(&Host::from_env()?, udid, apk_path, cancel)
}

pub(crate) fn install_on(host: &Host, udid: &str, apk_path: &str, cancel: &Cancel) -> Result<()> {
    validate_apk_path(apk_path)?;
    let running = resolve_running_on(host, udid, cancel)?;
    run_command(
        adb_command(&host.sdk, &running.serial, &["install", "-r", apk_path]),
        cancel,
        ADB_ACTION_TIMEOUT,
        "adb install",
    )?;
    Ok(())
}

/// POSIX single-quoting for arguments evaluated by Android's `/system/bin/sh` via `adb shell`.
pub(crate) fn shell_quote(arg: &str) -> Result<String> {
    if arg.contains('\0') {
        return Err(Error::Input(
            "Android shell argument contains a NUL byte".into(),
        ));
    }
    Ok(format!("'{}'", arg.replace('\'', "'\\''")))
}

/// Launches either an explicit component (`pkg/.Activity` or `pkg/com.example.Activity`) or a
/// bare package name (`com.example.app`) by resolving its main launcher activity.
pub fn launch(udid: &str, app_id: &str, cancel: &Cancel) -> Result<()> {
    validate_app_id(app_id)?;
    launch_on(&Host::from_env()?, udid, app_id, cancel)
}

pub(crate) fn launch_on(host: &Host, udid: &str, app_id: &str, cancel: &Cancel) -> Result<()> {
    validate_app_id(app_id)?;
    let running = resolve_running_on(host, udid, cancel)?;
    let component = if app_id.contains('/') {
        app_id.to_owned()
    } else {
        let quoted_pkg = shell_quote(app_id)?;
        let resolved = run_command(
            adb_command(
                &host.sdk,
                &running.serial,
                &[
                    "shell",
                    "cmd",
                    "package",
                    "resolve-activity",
                    "--brief",
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "--",
                    &quoted_pkg,
                ],
            ),
            cancel,
            ADB_ACTION_TIMEOUT,
            "adb resolve-activity",
        )?;
        let component = parse_resolved_component(&resolved).ok_or_else(|| {
            Error::Device(format!(
                "no launcher activity found for Android package {app_id:?}"
            ))
        })?;
        validate_app_id(&component)?;
        component
    };
    let quoted_component = shell_quote(&component)?;
    let output = run_command(
        adb_command(
            &host.sdk,
            &running.serial,
            &["shell", "am", "start", "-W", "-n", &quoted_component],
        ),
        cancel,
        ADB_ACTION_TIMEOUT,
        "adb am start",
    )?;
    if output.contains("Error:") || output.contains("Exception") {
        return Err(Error::Device(format!(
            "launching {component} failed: {}",
            output.trim()
        )));
    }
    Ok(())
}

/// Opens a URL via `android.intent.action.VIEW` on the running Android emulator `udid`.
pub fn open_url(udid: &str, url: &str, cancel: &Cancel) -> Result<()> {
    let host = Host::from_env()?;
    let running = resolve_running_on(&host, udid, cancel)?;
    let quoted_url = shell_quote(url)?;
    let output = run_command(
        adb_command(
            &host.sdk,
            &running.serial,
            &[
                "shell",
                "am",
                "start",
                "-W",
                "-a",
                "android.intent.action.VIEW",
                "-d",
                &quoted_url,
            ],
        ),
        cancel,
        ADB_ACTION_TIMEOUT,
        "adb am start VIEW",
    )?;
    if output.contains("Error:") || output.contains("Exception") {
        return Err(Error::Device(format!(
            "opening URL {url:?} failed: {}",
            output.trim()
        )));
    }
    Ok(())
}

pub(crate) fn resolve_running(udid: &str, cancel: &Cancel) -> Result<RunningEmulator> {
    resolve_running_on(&Host::from_env()?, udid, cancel)
}

/// `resolve_running`, with the SDK it found the emulator through.
pub(crate) fn resolve_running_with_sdk(
    udid: &str,
    cancel: &Cancel,
) -> Result<(RunningEmulator, Sdk)> {
    let host = Host::from_env()?;
    let running = resolve_running_on(&host, udid, cancel)?;
    Ok((running, host.sdk))
}

/// Presses the Android key `keycode` (a `KEYCODE_…` name) on the emulator at `serial`, through
/// the system's own `input keyevent`: what a button does on an AVD whose keyboard input is off
/// (`hw.keyboard=no`, what `avdmanager` writes), where the emulator drops every gRPC key.
pub(crate) fn press_key(sdk: &Sdk, serial: &str, keycode: &str, cancel: &Cancel) -> Result<()> {
    if !is_local_emulator_serial(serial) {
        return Err(Error::Device(format!(
            "refusing non-emulator adb serial {serial:?}"
        )));
    }
    run_command(
        adb_command(sdk, serial, &["shell", "input", "keyevent", keycode]),
        cancel,
        ADB_ACTION_TIMEOUT,
        "adb input keyevent",
    )?;
    Ok(())
}

fn resolve_running_on(host: &Host, udid: &str, cancel: &Cancel) -> Result<RunningEmulator> {
    let avd = avd_name(udid)?;
    discover_running(host, cancel, DISCOVERY_CMD_TIMEOUT)?
        .into_iter()
        .find(|entry| entry.avd_name == avd)
        .ok_or_else(|| {
            Error::Device(format!(
                "Android emulator {udid} is not booted (start it first)"
            ))
        })
}

fn shutdown_via_grpc(endpoint: &EndpointInfo, cancel: &Cancel) -> Result<()> {
    let runtime = session::shared_runtime()?;
    runtime.block_on(async {
        let client = Client::connect(endpoint, cancel).await?;
        client.set_vm_state(VM_STATE_SHUTDOWN, cancel).await
    })
}

/// The emulator a boot waits on: one already running, by its pid, or the one it started.
enum Started<'a> {
    Running(u32),
    Spawned(&'a Owned),
}

/// How a boot's wait ended, short of an error.
enum Waited {
    Booted,
    /// The emulator exited first; the caller says so, with what it knows of why.
    Exited,
}

/// Waits until the emulator has booted, it exits, or `deadline` (`limit` after the boot began)
/// passes.
fn wait_until_booted(
    host: &Host,
    avd: &str,
    started: Started<'_>,
    deadline: Instant,
    limit: Duration,
    cancel: &Cancel,
) -> Result<Waited> {
    let spawned_pid = match &started {
        Started::Running(pid) => *pid,
        Started::Spawned(emulator) => emulator.id(),
    };
    // Only an emulator this boot started waits for its boot's broadcasts: one found running has
    // handled them, or is someone else's to wait on.
    let spawned = matches!(started, Started::Spawned(_));
    // Seen without reaping it, so its group stays its own for the caller to end.
    let exited = || match &started {
        Started::Spawned(emulator) => emulator.exited().unwrap_or(false),
        Started::Running(pid) => !pid_alive(*pid),
    };
    let mut cached_client: Option<(EndpointInfo, Client)> = None;
    loop {
        cancel.check()?;
        if exited() {
            return Ok(Waited::Exited);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::Device(format!(
                "Android emulator {avd} did not finish booting within {}s",
                limit.as_secs()
            )));
        }
        let step_timeout = remaining.min(DISCOVERY_CMD_TIMEOUT);
        if let Some(running) = discover_running(host, cancel, step_timeout)?
            .into_iter()
            .find(|entry| entry.avd_name == avd || entry.pid == spawned_pid)
            && is_guest_booted(&host.sdk, &running.serial, cancel, step_timeout)?
            && controller_booted(&running.endpoint, &mut cached_client, cancel)?
            && (!spawned
                || broadcasts_idle(
                    &host.sdk,
                    &running.serial,
                    cancel,
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(ADB_ACTION_TIMEOUT),
                )?)
        {
            // It may have exited while the boot waited on it.
            if exited() {
                return Ok(Waited::Exited);
            }
            return Ok(Waited::Booted);
        }
        cancel.sleep(BOOT_POLL.min(deadline.saturating_duration_since(Instant::now())))?;
    }
}

fn controller_booted(
    endpoint: &EndpointInfo,
    cached: &mut Option<(EndpointInfo, Client)>,
    cancel: &Cancel,
) -> Result<bool> {
    let runtime = session::shared_runtime()?;
    let client = match cached {
        Some((info, client)) if info == endpoint => client.clone(),
        _ => match runtime.block_on(Client::connect(endpoint, cancel)) {
            Ok(client) => {
                *cached = Some((endpoint.clone(), client.clone()));
                client
            }
            Err(Error::Canceled) => return Err(Error::Canceled),
            Err(_) => return Ok(false),
        },
    };
    match runtime.block_on(client.get_status(cancel)) {
        Ok(status) => Ok(status.booted),
        Err(Error::Canceled) => Err(Error::Canceled),
        Err(_) => {
            *cached = None;
            Ok(false)
        }
    }
}

fn list_avds(sdk: &Sdk, cancel: &Cancel, timeout: Duration) -> Result<Vec<String>> {
    let mut command = Grouped::new(&sdk.emulator);
    command.arg("-list-avds");
    let stdout = run_command(command, cancel, timeout, "emulator -list-avds")?;
    Ok(parse_avd_list(&stdout))
}

pub(crate) fn parse_avd_list(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("INFO") && !line.starts_with("WARNING")
        })
        .map(ToOwned::to_owned)
        .collect()
}

pub(crate) fn parse_resolved_component(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.contains('/') && !line.starts_with("priority=") && !line.contains(' '))
        .map(ToOwned::to_owned)
}

#[derive(Default, Debug, PartialEq)]
pub(crate) struct AvdMetadata {
    pub display_name: Option<String>,
    pub runtime: Option<String>,
    pub screen: Option<Screen>,
    pub keyboard: Option<bool>,
    pub foldable: Option<FoldableInfo>,
}

pub(crate) fn read_avd_metadata(avd_dir: &Path, avd: &str) -> AvdMetadata {
    let ini_path = avd_dir.join(format!("{avd}.ini"));
    let ini = std::fs::read_to_string(&ini_path)
        .map(|text| parse_ini(&text))
        .unwrap_or_default();
    let avd_folder = ini
        .get("path")
        .map(PathBuf::from)
        .unwrap_or_else(|| avd_dir.join(format!("{avd}.avd")));
    let config_text = std::fs::read_to_string(avd_folder.join("config.ini")).unwrap_or_default();
    let config = parse_ini(&config_text);
    metadata_from_maps(&ini, &config)
}

pub(crate) fn metadata_from_maps(
    ini: &HashMap<String, String>,
    config: &HashMap<String, String>,
) -> AvdMetadata {
    let display_name = config
        .get("avd.ini.displayname")
        .or_else(|| config.get("AvdId"))
        .filter(|value| !value.is_empty())
        .cloned();
    let runtime = config
        .get("target")
        .or_else(|| ini.get("target"))
        .or_else(|| config.get("image.sysdir.1"))
        .and_then(|value| format_runtime(value));
    let config_refs: HashMap<&str, &str> = config
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let screen = screen_from_config(&config_refs);
    let keyboard = keyboard_from_config(&config_refs);
    let foldable = foldable_from_config(&config_refs);
    AvdMetadata {
        display_name,
        runtime,
        screen,
        keyboard,
        foldable,
    }
}

/// A hinge when the AVD's hardware has one (`hw.sensor.hinge`, or a `hw.sensor.hinge.count`
/// above 0), as a foldable's does.
pub(crate) fn foldable_from_config(config: &HashMap<&str, &str>) -> Option<FoldableInfo> {
    let enabled = config.get("hw.sensor.hinge").is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "yes" | "true" | "1"
        )
    });
    let count = config
        .get("hw.sensor.hinge.count")
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(0);
    (enabled || count > 0).then(FoldableInfo::flat)
}

pub(crate) fn format_runtime(raw: &str) -> Option<String> {
    let segment = raw
        .split('/')
        .find(|part| part.starts_with("android-"))
        .unwrap_or(raw);
    let api = segment.strip_prefix("android-")?.trim_end_matches(".0");
    if api.is_empty() {
        return None;
    }
    Some(format!("Android API {api}"))
}

pub(crate) fn screen_from_config(config: &HashMap<&str, &str>) -> Option<Screen> {
    let width_px: u32 = config.get("hw.lcd.width")?.parse().ok()?;
    let height_px: u32 = config.get("hw.lcd.height")?.parse().ok()?;
    // Android's baseline density (mdpi) when the config names none: one pixel a point.
    let density: f64 = config
        .get("hw.lcd.density")
        .and_then(|value| value.parse().ok())
        .unwrap_or(160.0);
    if width_px == 0 || height_px == 0 || density <= 0.0 {
        return None;
    }
    Some(Screen::from_pixels(width_px, height_px, density / 160.0))
}

/// Whether an AVD's hardware settings turn keyboard input on or off (`hw.keyboard`); `None` when
/// they name no setting the emulator reads as either.
pub(crate) fn keyboard_from_config(config: &HashMap<&str, &str>) -> Option<bool> {
    match config
        .get("hw.keyboard")?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

pub(crate) fn parse_ini(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            map.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    map
}

fn discover_running(
    host: &Host,
    cancel: &Cancel,
    timeout: Duration,
) -> Result<Vec<RunningEmulator>> {
    cancel.check()?;
    let Some(dir) = host.discovery.as_deref() else {
        return Ok(Vec::new());
    };
    let mut entries = scan_discovery_dir(dir, pid_alive);
    // Missing AVD names come from adb first, so the metadata lookup below sees every name.
    for entry in &mut entries {
        cancel.check()?;
        if entry.avd_name.is_empty() {
            match adb_avd_name(&host.sdk, &entry.serial, cancel, timeout) {
                Ok(name) => entry.avd_name = name,
                Err(Error::Canceled) => return Err(Error::Canceled),
                Err(_) => {}
            }
        }
    }
    entries.retain(|entry| !entry.avd_name.is_empty());
    // The hardware screen and keyboard setting, where the discovery file named no `avd.dir`
    // config.
    if let Some(avd_dir) = host.avd_home.as_deref() {
        for entry in &mut entries {
            if entry.screen.is_none() || entry.keyboard.is_none() {
                let metadata = read_avd_metadata(avd_dir, &entry.avd_name);
                if entry.screen.is_none() {
                    entry.screen = metadata.screen;
                }
                entry.keyboard = entry.keyboard.or(metadata.keyboard);
            }
        }
    }
    Ok(entries)
}

pub(crate) fn scan_discovery_dir(
    dir: &Path,
    is_alive: impl Fn(u32) -> bool,
) -> Vec<RunningEmulator> {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(pid) = parse_discovery_pid(file_name) else {
            continue;
        };
        if !is_alive(pid) {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(mut running) = parse_discovery_ini(pid, &contents) {
            running.started = entry
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            out.push(running);
        }
    }
    out
}

pub(crate) fn parse_discovery_pid(file_name: &str) -> Option<u32> {
    let rest = file_name.strip_prefix("pid_")?;
    let digits = rest
        .strip_suffix("_info.ini")
        .or_else(|| rest.strip_suffix(".ini"))?;
    digits.parse().ok()
}

pub(crate) fn parse_discovery_ini(pid: u32, contents: &str) -> Option<RunningEmulator> {
    let map = parse_ini(contents);
    let serial_port: u16 = map.get("port.serial")?.parse().ok()?;
    let grpc_port: u16 = map.get("grpc.port")?.parse().ok()?;
    let avd_name = map
        .get("avd.id")
        .or_else(|| map.get("avd.name"))
        .cloned()
        .unwrap_or_default();
    let (screen, keyboard) = map
        .get("avd.dir")
        .and_then(|dir| std::fs::read_to_string(Path::new(dir).join("config.ini")).ok())
        .map_or((None, None), |config_text| {
            let config = parse_ini(&config_text);
            let refs: HashMap<&str, &str> = config
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            (screen_from_config(&refs), keyboard_from_config(&refs))
        });
    Some(RunningEmulator {
        pid,
        avd_name,
        serial: format!("emulator-{serial_port}"),
        endpoint: EndpointInfo {
            port: grpc_port,
            token: map.get("grpc.token").filter(|v| !v.is_empty()).cloned(),
            jwks_dir: map
                .get("grpc.jwks")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            jwk_active: map
                .get("grpc.jwk_active")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        },
        screen,
        keyboard,
        started: None,
    })
}

fn adb_command(sdk: &Sdk, serial: &str, args: &[&str]) -> Grouped {
    let mut command = Grouped::new(&sdk.adb);
    command.args(["-s", serial]).args(args);
    command
}

fn is_guest_booted(sdk: &Sdk, serial: &str, cancel: &Cancel, timeout: Duration) -> Result<bool> {
    if !is_local_emulator_serial(serial) {
        return Ok(false);
    }
    match run_command(
        adb_command(sdk, serial, &["shell", "getprop", "sys.boot_completed"]),
        cancel,
        timeout,
        "adb getprop sys.boot_completed",
    ) {
        Ok(output) => Ok(output.trim() == "1"),
        Err(Error::Canceled) => Err(Error::Canceled),
        Err(_) => Ok(false),
    }
}

/// Whether the device has finished what booting set off: its broadcast queues idle
/// (`am wait-for-broadcast-idle`, which returns once they are). Android reports
/// `sys.boot_completed` before its `BOOT_COMPLETED` broadcasts are handled, and handling them
/// changes the configuration (the assets paths: carrier config, the emulator's post-boot
/// setup), which relaunches every activity on screen: an app opened meanwhile is relaunched and
/// a tap sent to it is lost. A device that says it has no such command (an older image) falls
/// back to `sys.boot_completed` alone; any other failure (the device offline, the emulator
/// gone) or a wait that ran out its `timeout` is not idle, and the boot looks again.
fn broadcasts_idle(sdk: &Sdk, serial: &str, cancel: &Cancel, timeout: Duration) -> Result<bool> {
    match run_command(
        adb_command(sdk, serial, &["shell", "am", "wait-for-broadcast-idle"]),
        cancel,
        timeout,
        "adb am wait-for-broadcast-idle",
    ) {
        Ok(_) => Ok(true),
        Err(Error::Canceled) => Err(Error::Canceled),
        Err(Error::Device(detail)) if command_unknown(&detail) => {
            tracing::debug!(
                detail,
                serial,
                "no wait for the broadcast queues; going by the boot flag"
            );
            Ok(true)
        }
        Err(error) => {
            tracing::debug!(%error, serial, "the broadcast queues are not idle yet");
            Ok(false)
        }
    }
}

/// Whether a device's answer says it has no such command.
fn command_unknown(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    [
        "unknown command",
        "unknown option",
        "not supported",
        "unsupported",
    ]
    .iter()
    .any(|said| detail.contains(said))
}

fn adb_avd_name(sdk: &Sdk, serial: &str, cancel: &Cancel, timeout: Duration) -> Result<String> {
    if !is_local_emulator_serial(serial) {
        return Err(Error::Device(format!(
            "refusing non-emulator adb serial {serial:?}"
        )));
    }
    for prop in ["ro.boot.qemu.avd_name", "ro.kernel.qemu.avd_name"] {
        match run_command(
            adb_command(sdk, serial, &["shell", "getprop", prop]),
            cancel,
            timeout,
            "adb getprop avd_name",
        ) {
            Ok(output) => {
                let trimmed = output.trim();
                if !trimmed.is_empty() {
                    return Ok(trimmed.to_owned());
                }
            }
            Err(Error::Canceled) => return Err(Error::Canceled),
            Err(_) => {}
        }
    }
    Err(Error::Device(format!(
        "could not determine AVD name for {serial}"
    )))
}

pub(crate) fn is_local_emulator_serial(serial: &str) -> bool {
    serial
        .strip_prefix("emulator-")
        .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether a process `pid` exists, as far as this process may see: a probe that sends nothing.
pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        rustix::process::test_kill_process(pid).is_ok()
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &raw mut code) };
        unsafe {
            let _ = CloseHandle(handle);
        }
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

/// Whether no process `pid` exists at all: one this process may not signal is not gone.
pub(crate) fn pid_gone(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
    }
    #[cfg(windows)]
    {
        if pid == 0 {
            return false;
        }
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            // A process we lack permission to open still exists (matches Unix `EPERM` != `ESRCH`).
            return unsafe { GetLastError() } != ERROR_ACCESS_DENIED;
        }
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &raw mut code) };
        unsafe {
            let _ = CloseHandle(handle);
        }
        ok != 0 && code != STILL_ACTIVE as u32
    }
}

/// Runs `command` to its end in a process group of its own for at most `timeout`, and returns
/// its standard output. Its whole group is killed once it exits, past `timeout`, or as soon as
/// `cancel` is set.
pub(crate) fn run_command(
    command: Grouped,
    cancel: &Cancel,
    timeout: Duration,
    label: &str,
) -> Result<String> {
    crate::simulator::run_grouped(command, cancel, Some(timeout), label)
}
