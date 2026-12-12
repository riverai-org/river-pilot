//! Local iOS Simulators and Android Emulators: live JPEG screen streams, and touches, keys,
//! buttons, rotations, folds and app actions sent to them.
//!
//! On macOS, iOS simulators load CoreSimulator and SimulatorKit from the installed Xcode at run
//! time (`dlopen` plus the Objective-C runtime); nothing private is linked at build time, so a Mac
//! without Xcode gets [`Error::XcodeMissing`]. Every call into those frameworks catches
//! Objective-C exceptions and returns them as [`Error::Framework`]. The approach follows Meta's
//! idb (MIT), which is credited where code was ported. Off macOS every iOS function returns
//! [`Error::Unsupported`].
//!
//! On macOS and Linux, Android emulators use the local Android SDK (`emulator`, `adb`, and the
//! emulator's authenticated local `EmulatorController` gRPC endpoint).

mod android;
#[cfg(any(target_os = "macos", test))]
mod display;
mod hid;
pub mod lifecycle;
#[cfg(target_os = "macos")]
mod macos;
pub mod permissions;
#[cfg(all(test, unix))]
mod tests;
pub mod tool;

use std::fmt;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use river_pilot_harness::environment::{Grouped, Leftovers};

use serde::{Deserialize, Serialize};

#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(not(target_os = "macos"))]
use unsupported as imp;

pub use hid::{Button, FoldPose, Key, Phase, RotationDirection, resolve_hinge_angle};

/// A device's main screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Screen {
    pub width_px: u32,
    pub height_px: u32,
    pub scale: f64,
    pub width_pt: f64,
    pub height_pt: f64,
    /// The radius of the display's rounded corners in points, from Xcode's device chrome, when
    /// the device type has one.
    pub corner_radius_pt: Option<f64>,
}

impl Screen {
    pub fn from_pixels(width_px: u32, height_px: u32, scale: f64) -> Self {
        Self {
            width_px,
            height_px,
            scale,
            width_pt: f64::from(width_px) / scale,
            height_pt: f64::from(height_px) / scale,
            corner_radius_pt: None,
        }
    }
}

/// The hinge of a foldable simulator (iPhone Duo, or an Android foldable AVD), in degrees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldableInfo {
    pub min_angle: f64,
    pub max_angle: f64,
    /// The angle this process last folded it to, while it is booted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle: Option<f64>,
}

impl FoldableInfo {
    /// A hinge that turns from closed flat to open flat, at no angle known yet.
    pub(crate) fn flat() -> Self {
        Self {
            min_angle: 0.0,
            max_angle: 180.0,
            angle: None,
        }
    }
}

/// Live availability of a simulator in `action: "list"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimulatorUsageState {
    /// Powered off (`Shutdown`); any thread may boot it.
    Off,
    /// Running with no live owning thread; any thread may claim it immediately.
    Unassigned,
    /// Running and leased to an idle thread (`ownerThreadIds`), with no active turn or simulator
    /// call under way; another thread may automatically take over the lease when needed.
    LeasedIdle,
    /// Running and actively in use (`activeThreadId` is mid-turn or executing a `simulator` call);
    /// unrelated threads are refused.
    InUse,
}

/// A simulator device. `screen` is set while it is booted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    pub udid: String,
    pub name: String,
    pub runtime: String,
    pub state: String,
    pub screen: Option<Screen>,
    /// Seconds since a booted device started: the one booted last is the one most likely in use.
    pub uptime_secs: Option<u64>,
    /// Set for a device with a hinge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foldable: Option<FoldableInfo>,
    /// Live thread IDs that currently lease this running simulator (populated in agent `list`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_thread_ids: Option<Vec<String>>,
    /// Whether this simulator enforces single-thread isolation (populated in agent `list`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolated: Option<bool>,
    /// Whether this simulator is `off`, `unassigned`, `leased_idle` (takeover-eligible), or
    /// `in_use` (busy; populated in agent `list`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_state: Option<SimulatorUsageState>,
    /// Thread currently running a turn or executing a `simulator` action on this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_thread_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamOptions {
    /// Scale frames down to at most this many pixels wide.
    pub max_width: Option<u32>,
    pub fps: u32,
    /// JPEG quality, 0 to 1.
    pub quality: f32,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            max_width: None,
            // An Android stream clamps it to 1 to 60. Confirmed by the maintainer, Nov 30, 2026.
            fps: 30,
            quality: 0.7,
        }
    }
}

/// One JPEG frame of the screen; `width` and `height` are its pixel size.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// No local simulator runs on this system: iOS simulators need macOS, Android emulators
    /// macOS or Linux.
    Unsupported,
    /// Xcode or its simulator frameworks are not installed.
    XcodeMissing(String),
    /// No device has this UDID, or it is not booted.
    Device(String),
    /// A call into the simulator frameworks or services failed or raised an exception.
    Framework(String),
    /// Bad input from the caller, such as text with a character the keyboard cannot type.
    Input(String),
    /// The caller's [`Cancel`] was set: the pane closed, or the tool call was stopped.
    Canceled,
    /// The device has no input service this build drives: Xcode before 27. Its screen still
    /// streams.
    InputUnavailable,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => write!(
                f,
                "local simulators are only supported on macOS (Xcode / Android SDK) and Linux (Android SDK)"
            ),
            Self::Canceled => write!(f, "the simulator action was canceled"),
            Self::InputUnavailable => write!(
                f,
                "simulator input needs Xcode 27 or later: this Xcode's simulators have no HID \
                 digitizer service, so the screen shows but takes no touches or keys"
            ),
            Self::XcodeMissing(detail) => {
                write!(f, "Xcode is needed for the iOS Simulator: {detail}")
            }
            Self::Device(detail) | Self::Framework(detail) | Self::Input(detail) => {
                f.write_str(detail)
            }
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn is_android(id: &str) -> bool {
    android::is_android(id)
}

/// The file the processes that drive simulators share the last fold of each iOS foldable in
/// (`display::Folds`), in the daemon's data directory.
pub const FOLD_FILE: &str = "simulator-fold.json";

/// The directory this process shares folds in (`FOLD_FILE`): the daemon's data directory, in
/// the daemon and in a window whose daemon is on this computer. Until it is set, a process keeps
/// its folds to itself.
static FOLD_DIR: parking_lot::RwLock<Option<std::path::PathBuf>> = parking_lot::RwLock::new(None);

/// Shares this process's folds with the other processes that drive simulators, in `dir`, the
/// daemon's data directory.
pub fn share_folds_in(dir: &std::path::Path) {
    if FOLD_DIR.read().as_deref() != Some(dir) {
        *FOLD_DIR.write() = Some(dir.to_owned());
    }
}

/// Where this process shares folds, once it does.
#[cfg(target_os = "macos")]
pub(crate) fn fold_file() -> Option<std::path::PathBuf> {
    FOLD_DIR.read().as_ref().map(|dir| dir.join(FOLD_FILE))
}

/// `udid` as one concrete device: `android:<AVD>`, or an iOS simulator's UUID, upper case. A
/// `simctl` selector (`booted`, `all`) or a device's name is refused: what River Pilot records it
/// booted, and what an agent acts on, is always one device.
pub fn validate_device_id(udid: &str) -> Result<String> {
    if is_android(udid) {
        let avd = udid.strip_prefix("android:").unwrap_or_default();
        if avd.is_empty() || avd.contains(['/', '\\', '\0']) || avd.chars().any(char::is_whitespace)
        {
            return Err(Error::Input(format!(
                "invalid Android emulator id {udid:?}; pass `android:<AVD>` as list names it"
            )));
        }
        return Ok(udid.to_owned());
    }
    let parsed = uuid::Uuid::parse_str(udid).map_err(|_| {
        Error::Input(format!(
            "invalid iOS simulator UDID {udid:?}; pass one device's UDID as list names it \
             (a selector such as \"booted\" or \"all\" is not one device)"
        ))
    })?;
    Ok(parsed.hyphenated().to_string().to_ascii_uppercase())
}

/// The key a device is recorded under: an iOS UDID upper case (UUIDs ignore case), an Android
/// id as it is (AVD names do not).
pub fn canonical_udid(udid: &str) -> String {
    if is_android(udid) {
        udid.to_owned()
    } else {
        udid.to_ascii_uppercase()
    }
}

/// Returns `true` only when `udid`'s platform SDK can be queried cleanly and positively reports
/// `udid` in `state == "Shutdown"`; returns `false` if `udid` is running, booting, shutting down,
/// missing from the listing, or if platform discovery fails (so isolation fails closed when state
/// cannot be confirmed).
pub(crate) fn is_confirmed_off(udid: &str, cancel: &Cancel) -> bool {
    let key = canonical_udid(udid);
    if is_android(&key) {
        return android::is_confirmed_off(&key, cancel);
    }
    match imp::devices() {
        Ok(devices) => devices
            .iter()
            .find(|d| canonical_udid(&d.udid) == key)
            .is_some_and(|d| d.state == "Shutdown"),
        Err(_) => false,
    }
}

/// Every simulator device from each installed local SDK (Xcode's CoreSimulator, the Android
/// SDK, or both). One SDK that is broken or missing does not hide the other's devices.
pub fn devices() -> Result<Vec<Device>> {
    devices_with_cancel(&Cancel::default())
}

/// [`devices`], passing `cancel` on to the SDK queries that can be canceled.
pub fn devices_with_cancel(cancel: &Cancel) -> Result<Vec<Device>> {
    cancel.check()?;
    let has_ios = tool::ios_available();
    let has_android = android::available();
    match (has_ios, has_android) {
        (true, false) | (false, false) => imp::devices(),
        (false, true) => android::devices(cancel),
        (true, true) => match (imp::devices(), android::devices(cancel)) {
            (Ok(mut ios), Ok(android)) => {
                ios.extend(android);
                Ok(ios)
            }
            (_, Err(Error::Canceled)) | (Err(Error::Canceled), _) => Err(Error::Canceled),
            (Ok(list), Err(error)) | (Err(error), Ok(list)) => {
                tracing::warn!(%error, "could not list one simulator platform");
                Ok(list)
            }
            (Err(ios), Err(android)) => Err(Error::Device(format!("{ios}; {android}"))),
        },
    }
}

/// Boots the device and returns once it has finished booting, so its screen and input are ready.
/// Stops simulator work that is waiting: on a device's input service, through a gesture, or on
/// `simctl`. The pane sets it when it closes or shows another device, and a stopped tool call
/// sets its own. Cloned handles share one signal.
#[derive(Clone, Default)]
pub struct Cancel(Arc<(Mutex<bool>, Condvar)>);

impl Cancel {
    pub fn cancel(&self) {
        *self.0.0.lock() = true;
        self.0.1.notify_all();
    }

    pub fn check(&self) -> Result<()> {
        if *self.0.0.lock() {
            return Err(Error::Canceled);
        }
        Ok(())
    }

    /// Waits `duration`, or fails as soon as the signal is set. A [`Cancel::wake`] meant for
    /// another waiter does not end it early.
    pub fn sleep(&self, duration: Duration) -> Result<()> {
        let deadline = Instant::now() + duration;
        let mut canceled = self.0.0.lock();
        while !*canceled {
            if self.0.1.wait_until(&mut canceled, deadline).timed_out() {
                break;
            }
        }
        if *canceled {
            return Err(Error::Canceled);
        }
        Ok(())
    }

    /// Waits until the signal is set, which fails, or until `done` holds, looked at each time
    /// [`Cancel::wake`] is called: whoever makes it hold calls `wake` after.
    pub(crate) fn wait_unless(&self, done: impl Fn() -> bool) -> Result<()> {
        let mut canceled = self.0.0.lock();
        loop {
            if *canceled {
                return Err(Error::Canceled);
            }
            if done() {
                return Ok(());
            }
            self.0.1.wait(&mut canceled);
        }
    }

    /// Has every [`Cancel::wait_unless`] look at its condition again, without setting the
    /// signal. Taken under the signal's lock, so a waiter about to wait cannot miss it.
    pub(crate) fn wake(&self) {
        let _held = self.0.0.lock();
        self.0.1.notify_all();
    }
}

/// Boots the device and waits until it has finished starting. `true` when this call started
/// it; `false` when it was already starting or on, started by someone else (Xcode, Device Hub,
/// Android Studio, another call), whom it is left to.
pub fn boot(udid: &str, cancel: &Cancel) -> Result<bool> {
    let udid = validate_device_id(udid)?;
    if is_android(&udid) {
        return android::boot(&udid, cancel);
    }
    // `simctl boot` only moves the device from Shutdown to Booting, at once; it runs to its end
    // whatever is canceled, so its answer always says whether this call started the device.
    boot_ios_with(
        || simctl(&["boot", &udid], &Cancel::default()),
        |cancel| simctl(&["bootstatus", &udid], cancel),
        || {
            if let Err(error) = simctl(&["shutdown", &udid], &Cancel::default()) {
                tracing::debug!(%error, "could not shut down the simulator a canceled boot started");
            }
        },
        cancel,
    )
}

/// An iOS boot: `start` moves the device to Booting, or says it is already Booting or Booted,
/// started by someone else; then `wait_ready` waits for it to finish. A boot canceled or failed
/// after `start` shuts down (`cleanup`) only a device this call started.
pub(crate) fn boot_ios_with(
    start: impl FnOnce() -> Result<()>,
    wait_ready: impl FnOnce(&Cancel) -> Result<()>,
    cleanup: impl FnOnce(),
    cancel: &Cancel,
) -> Result<bool> {
    cancel.check()?;
    let started = match start() {
        Ok(()) => true,
        Err(Error::Device(detail))
            if detail.contains("current state: Booted")
                || detail.contains("current state: Booting") =>
        {
            false
        }
        Err(error) => return Err(error),
    };
    if let Err(error) = cancel.check().and_then(|()| wait_ready(cancel)) {
        if started {
            cleanup();
        }
        return Err(error);
    }
    Ok(started)
}

/// The boot `udid` is in now: an iOS simulator's as CoreSimulator keeps it in this process,
/// when it last booted (`ios-boot:<seconds>`, read only while it is booted); an Android
/// emulator's, its process (`android-pid:<pid>`). `None` when it is off, or that cannot be told.
/// No program is started to tell. River Pilot shuts a device down on its own only while it is still
/// in the boot River Pilot started (`lifecycle`).
pub fn boot_instance_id(udid: &str) -> Option<String> {
    boot_instance(udid).ok().map(|booted| booted.id)
}

/// `boot_instance_id`, with when the boot began where that is known, or why the boot cannot be
/// told.
pub(crate) fn boot_instance(udid: &str) -> std::result::Result<lifecycle::Booted, String> {
    if is_android(udid) {
        return android::boot_instance(udid).map(|id| lifecycle::Booted { id, at: None });
    }
    #[cfg(target_os = "macos")]
    {
        macos::boot_identity(udid)
            .map(|(id, at)| lifecycle::Booted { id, at: Some(at) })
            .map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("only a Mac runs iOS simulators".into())
    }
}

/// Formats a CoreSimulator `lastBootedAt` value (`timeIntervalSince1970`) to whole seconds
/// since the Unix epoch (`ios-boot:<seconds>`) and its `SystemTime`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn ios_boot_from_secs(seconds: f64) -> Result<(String, std::time::SystemTime)> {
    let since = Duration::try_from_secs_f64(seconds)
        .map_err(|_| Error::Device(format!("its boot time {seconds} does not read")))?;
    let whole = since.as_secs();
    let at = std::time::UNIX_EPOCH
        .checked_add(Duration::from_secs(whole))
        .ok_or_else(|| Error::Device(format!("its boot time {seconds} does not read")))?;
    Ok((format!("ios-boot:{whole}"), at))
}

pub fn shutdown(udid: &str, cancel: &Cancel) -> Result<()> {
    let udid = validate_device_id(udid)?;
    if is_android(&udid) {
        return android::shutdown(&udid, cancel);
    }
    simctl(&["shutdown", &udid], cancel)
}

/// Runs `xcrun simctl`, killing it when `cancel` is set: a boot can take minutes.
pub(crate) fn simctl(args: &[&str], cancel: &Cancel) -> Result<()> {
    if cfg!(not(target_os = "macos")) {
        return Err(Error::Unsupported);
    }
    cancel.check()?;
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: xcrun simctl, killed and reaped when canceled; the devices it boots are CoreSimulator's, not its own"
    )]
    let mut child = std::process::Command::new("/usr/bin/xcrun")
        .arg("simctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| Error::XcodeMissing(format!("cannot run xcrun simctl: {error}")))?;
    // simctl writes little to stderr, well under a pipe's buffer, so reading it after the exit
    // cannot stall the child.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => return Err(Error::Framework(format!("waiting for simctl: {error}"))),
        }
        if let Err(canceled) = cancel.sleep(SIMCTL_POLL) {
            if let Err(error) = child.kill() {
                tracing::debug!(%error, "simctl had already exited when it was canceled");
            }
            if let Err(error) = child.wait() {
                tracing::debug!(%error, "cannot reap the canceled simctl");
            }
            return Err(canceled);
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut detail = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        use std::io::Read;
        if let Err(error) = stderr.read_to_string(&mut detail) {
            tracing::debug!(%error, "cannot read simctl's error output");
        }
    }
    Err(Error::Device(format!(
        "simctl {} failed: {}",
        args.join(" "),
        detail.trim()
    )))
}

const SIMCTL_POLL: Duration = Duration::from_millis(50);

/// Where `xcrun` is on a Mac.
#[cfg(target_os = "macos")]
const XCRUN: &str = "/usr/bin/xcrun";

/// What rotating an iOS foldable says: iPhone Duo turns with its fold, and a rotation does
/// nothing on it.
#[cfg(any(target_os = "macos", test))]
pub(crate) const FOLDABLE_ROTATION: &str =
    "iPhone Duo turns with its fold, not by rotation: fold it instead";

/// Turns the iOS simulator `udid` a quarter turn with `xcrun devicectl device orientation
/// rotate`, `xcrun` being the program at that path. It runs until it ends or `cancel` is set,
/// which kills its whole group, as a canceled `simctl` is killed. A `foldable` device (iPhone
/// Duo) is refused before anything runs: it turns with its fold.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn rotate_ios(
    xcrun: &std::path::Path,
    udid: &str,
    foldable: bool,
    direction: RotationDirection,
    cancel: &Cancel,
) -> Result<()> {
    if foldable {
        return Err(Error::Input(FOLDABLE_ROTATION.to_owned()));
    }
    let mut command = Grouped::new(xcrun);
    // Its output says nothing the rotation needs, and a pipe a descendant kept open would hold
    // the read after the group is killed; only what it says on failure is read.
    command.stdout(std::process::Stdio::null());
    command.args([
        "devicectl",
        "device",
        "orientation",
        "rotate",
        "--device",
        udid,
        match direction {
            RotationDirection::Left => "left",
            RotationDirection::Right => "right",
        },
    ]);
    run_grouped(
        command,
        cancel,
        None,
        "xcrun devicectl device orientation rotate",
    )
    .map(drop)
}

#[cfg(test)]
thread_local! {
    /// Set by a test: the cancel watchers `run_grouped` starts on this thread fail to start, as
    /// on a host out of threads.
    pub(crate) static NO_CANCEL_WATCHER: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn cancel_watcher_refused() -> bool {
    NO_CANCEL_WATCHER.with(std::cell::Cell::get)
}

#[cfg(not(test))]
const fn cancel_watcher_refused() -> bool {
    false
}

/// Runs `command` to its end in a process group of its own, for at most `limit` when one is
/// given, and returns its standard output. Its whole group is killed once it exits, past
/// `limit`, or as soon as `cancel` is set. Without a thread to watch for the cancel, a command
/// with a limit runs to it, and one without is killed at once and fails: nothing else would
/// end it.
pub(crate) fn run_grouped(
    mut command: Grouped,
    cancel: &Cancel,
    limit: Option<Duration>,
    label: &str,
) -> Result<String> {
    cancel.check()?;
    let (done, killed) = (&AtomicBool::new(false), &AtomicBool::new(false));
    let unwatched = &AtomicBool::new(false);
    let output = std::thread::scope(|scope| {
        let output = command.output_blocking_started(limit, Leftovers::Kill, |group| {
            // Waits for the cancel, or for the command to be done, without polling: a
            // cancel kills the group at once, through its handle, which reaches it only
            // while its leader is unreaped.
            let watcher = if cancel_watcher_refused() {
                Err(std::io::Error::other("no thread may start"))
            } else {
                std::thread::Builder::new()
                    .name("simulator-cmd-cancel".into())
                    .spawn_scoped(scope, move || {
                        if cancel.wait_unless(|| done.load(Ordering::SeqCst)).is_err() {
                            killed.store(true, Ordering::SeqCst);
                            group.send(river_pilot_harness::environment::SIGKILL);
                        }
                    })
            };
            if let Err(error) = watcher {
                if limit.is_some() {
                    tracing::warn!(%error, "no thread to cancel {label}; it runs to its limit");
                } else {
                    tracing::warn!(%error, "no thread to cancel {label}; it is stopped");
                    unwatched.store(true, Ordering::SeqCst);
                    group.send(river_pilot_harness::environment::SIGKILL);
                }
            }
        });
        done.store(true, Ordering::SeqCst);
        cancel.wake();
        output
    });
    if killed.load(Ordering::SeqCst) {
        return Err(Error::Canceled);
    }
    if unwatched.load(Ordering::SeqCst) {
        return Err(Error::Device(format!(
            "cannot run {label}: no thread could start to watch for its cancel"
        )));
    }
    let output = match (output, limit) {
        (Ok(output), _) => output,
        (Err(error), Some(limit)) if error.kind() == std::io::ErrorKind::TimedOut => {
            return Err(Error::Device(format!(
                "{label} timed out after {:.1}s",
                limit.as_secs_f64()
            )));
        }
        (Err(error), _) => return Err(Error::Device(format!("cannot run {label}: {error}"))),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(Error::Device(format!("{label} failed: {detail}")))
}

enum InnerSession {
    Ios(Box<imp::Session>),
    Android(Box<android::Session>),
}

/// A live connection to one booted device: frames out, input in. Dropping it stops the stream
/// and releases the framework callbacks or the gRPC stream.
pub struct Session {
    inner: InnerSession,
}

#[cfg(test)]
impl Session {
    /// An Android session as a session of any device.
    pub(crate) fn android(session: android::Session) -> Self {
        Self {
            inner: InnerSession::Android(Box::new(session)),
        }
    }
}

impl Session {
    pub fn open(udid: &str, options: StreamOptions) -> Result<Self> {
        Self::open_with_cancel(udid, options, &Cancel::default())
    }

    /// [`Session::open`], ended early by `cancel`.
    pub fn open_with_cancel(udid: &str, options: StreamOptions, cancel: &Cancel) -> Result<Self> {
        let inner = if is_android(udid) {
            InnerSession::Android(Box::new(android::Session::open(udid, options, cancel)?))
        } else {
            InnerSession::Ios(Box::new(imp::Session::open(udid, options)?))
        };
        Ok(Self { inner })
    }

    pub fn screen(&self) -> Screen {
        match &self.inner {
            InnerSession::Ios(session) => session.screen(),
            InnerSession::Android(session) => session.screen(),
        }
    }

    /// Calls `callback` with each new frame, on a thread of its own. Frames come only when the
    /// screen changes, at most `fps` a second; a callback still busy with one frame gets only the
    /// newest frame next, never a backlog.
    pub fn subscribe(&self, callback: Box<dyn Fn(Frame) + Send + Sync>) {
        match &self.inner {
            InnerSession::Ios(session) => session.subscribe(callback),
            InnerSession::Android(session) => session.subscribe(callback),
        }
    }

    /// The current screen at full resolution.
    pub fn snapshot(&self, cancel: &Cancel) -> Result<Frame> {
        match &self.inner {
            InnerSession::Ios(session) => session.snapshot(cancel),
            InnerSession::Android(session) => session.snapshot(cancel),
        }
    }

    /// The current screen at full resolution, without the input check [`Session::snapshot`]
    /// makes first: the pane saves a screenshot this way, also of a device whose Xcode takes no
    /// input.
    pub fn capture_screen(&self, cancel: &Cancel) -> Result<Frame> {
        match &self.inner {
            InnerSession::Ios(session) => session.capture_screen(),
            InnerSession::Android(session) => session.snapshot(cancel),
        }
    }

    /// Connects input now, waiting while a device that just booted starts its input service.
    /// Input connects on first use otherwise.
    pub fn connect_input(&self, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => session.connect_input(cancel),
            InnerSession::Android(session) => session.connect_input(cancel),
        }
    }

    /// Fails when the session's input no longer reaches its device, as after the device
    /// restarted; connects it first if it never was. Sends nothing to the device.
    pub fn check_input(&self, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => session.check_input(cancel),
            InnerSession::Android(session) => session.check_input(cancel),
        }
    }

    /// Stops the stream: no subscriber gets another frame. Work that still holds the session,
    /// such as an input on its way, ends by its own [`Cancel`].
    pub fn close(&self) {
        match &self.inner {
            InnerSession::Ios(session) => session.close(),
            InnerSession::Android(session) => session.close(),
        }
    }

    /// One touch event at a point (in points, top-left origin).
    pub fn touch(&self, phase: Phase, x: f64, y: f64, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => session.touch(phase, x, y, cancel),
            InnerSession::Android(session) => session.touch(phase, x, y, cancel),
        }
    }

    pub fn tap(&self, x: f64, y: f64, cancel: &Cancel) -> Result<()> {
        self.touch(Phase::Down, x, y, cancel)?;
        let held = cancel.sleep(hid::TAP_HOLD);
        // A canceled tap still lifts the finger it put down.
        self.touch(Phase::Up, x, y, &Cancel::default())?;
        held
    }

    /// A straight drag from one point to another over `duration` seconds.
    pub fn swipe(
        &self,
        (x1, y1): (f64, f64),
        (x2, y2): (f64, f64),
        duration: f64,
        cancel: &Cancel,
    ) -> Result<()> {
        let points = hid::swipe_points((x1, y1), (x2, y2));
        let step = Duration::from_secs_f64(duration.max(0.05) / points.len() as f64);
        self.touch(Phase::Down, x1, y1, cancel)?;
        let mut last = (x1, y1);
        let dragged = points.into_iter().try_for_each(|(x, y)| {
            cancel.sleep(step)?;
            self.touch(Phase::Move, x, y, cancel)?;
            last = (x, y);
            Ok(())
        });
        // A canceled or failed drag still lifts the finger, where it got to.
        let end = if dragged.is_ok() { (x2, y2) } else { last };
        let lifted = self.touch(Phase::Up, end.0, end.1, &Cancel::default());
        dragged.and(lifted)
    }

    /// Types `text` on the hardware keyboard (US layout, printable ASCII, newline and tab).
    pub fn text(&self, text: &str, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => {
                let strokes = hid::keystrokes(text).map_err(Error::Input)?;
                for stroke in strokes {
                    session.press(stroke, cancel)?;
                }
                Ok(())
            }
            InnerSession::Android(session) => session.text(text, cancel),
        }
    }

    pub fn key(&self, key: Key, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => session.press(
                hid::Keystroke {
                    usage: key.usage(),
                    shift: false,
                },
                cancel,
            ),
            InnerSession::Android(session) => session.key(key, cancel),
        }
    }

    pub fn button(&self, button: Button, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => session.button(button, cancel),
            InnerSession::Android(session) => session.button(button, cancel),
        }
    }

    /// Turns the device a quarter turn.
    pub fn rotate(&self, direction: RotationDirection, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => session.rotate(direction, cancel),
            InnerSession::Android(session) => session.rotate(direction, cancel),
        }
    }

    /// Opens a foldable's hinge to `angle` degrees (0 closed, 180 open flat).
    pub fn fold(&self, angle: f64, cancel: &Cancel) -> Result<()> {
        match &self.inner {
            InnerSession::Ios(session) => session.fold(angle, cancel),
            InnerSession::Android(session) => session.fold(angle, cancel),
        }
    }

    pub(crate) fn android_session(&self) -> Result<&android::Session> {
        match &self.inner {
            InnerSession::Android(session) => Ok(session),
            InnerSession::Ios(_) => Err(Error::Input(
                "Android accessibility inspection and element selectors are only supported on Android emulators (`android:<AVD>`); on iOS use screenshot and point coordinates".into(),
            )),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod unsupported {
    use super::{
        Button, Cancel, Device, Error, Frame, Phase, Result, RotationDirection, Screen,
        StreamOptions, hid::Keystroke,
    };

    pub fn devices() -> Result<Vec<Device>> {
        Err(Error::Unsupported)
    }

    pub enum Session {}

    impl Session {
        pub fn open(_udid: &str, _options: StreamOptions) -> Result<Self> {
            Err(Error::Unsupported)
        }

        pub fn screen(&self) -> Screen {
            match *self {}
        }

        pub fn subscribe(&self, _callback: Box<dyn Fn(Frame) + Send + Sync>) {
            match *self {}
        }

        pub fn snapshot(&self, _cancel: &Cancel) -> Result<Frame> {
            match *self {}
        }

        pub fn capture_screen(&self) -> Result<Frame> {
            match *self {}
        }

        pub fn connect_input(&self, _cancel: &Cancel) -> Result<()> {
            match *self {}
        }

        pub fn check_input(&self, _cancel: &Cancel) -> Result<()> {
            match *self {}
        }

        pub fn close(&self) {
            match *self {}
        }

        pub fn touch(&self, _phase: Phase, _x: f64, _y: f64, _cancel: &Cancel) -> Result<()> {
            match *self {}
        }

        pub fn press(&self, _stroke: Keystroke, _cancel: &Cancel) -> Result<()> {
            match *self {}
        }

        pub fn button(&self, _button: Button, _cancel: &Cancel) -> Result<()> {
            match *self {}
        }

        pub fn rotate(&self, _direction: RotationDirection, _cancel: &Cancel) -> Result<()> {
            match *self {}
        }

        pub fn fold(&self, _angle: f64, _cancel: &Cancel) -> Result<()> {
            match *self {}
        }
    }
}
