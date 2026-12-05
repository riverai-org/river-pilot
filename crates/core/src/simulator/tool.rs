//! The `simulator` tool: an agent's hands on an iOS Simulator or an Android Emulator.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Button, Cancel, FoldPose, Key, RotationDirection, Session, StreamOptions, resolve_hinge_angle,
};

/// One simulator action. Coordinates are in points, from the top-left of the screen; a
/// screenshot's pixels divided by its `scale` are points.
#[derive(Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    /// Every simulator, with its state and, when booted, its screen size in points.
    List,
    Boot {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
    },
    Shutdown {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
    },
    /// Installs a built .app bundle (iOS) or .apk file (Android).
    Install {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        /// Path to the built .app bundle (iOS) or .apk file (Android).
        app_path: String,
    },
    Launch {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        /// An iOS bundle ID, or an Android package name or `package/.Activity` component.
        bundle_id: String,
    },
    OpenUrl {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        url: String,
    },
    /// Saves the screen as a JPEG and returns its path; look at it with view_image.
    Screenshot {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
    },
    Tap {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        /// Points from the left edge.
        x: f64,
        /// Points from the top edge.
        y: f64,
    },
    /// A straight drag, for scrolling and swiping.
    Swipe {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        /// Seconds the drag takes; 0.3 when omitted.
        duration: Option<f64>,
    },
    /// Types text into the focused field (US keyboard, printable ASCII).
    Type {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        text: String,
    },
    Key {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        key: Key,
    },
    Button {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        button: Button,
    },
    /// Turns the device a quarter turn: `right` clockwise, `left` counter-clockwise. iPhone Duo
    /// turns with its fold instead, and refuses it.
    Rotate {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        /// `right` (the default) or `left`.
        #[serde(default)]
        direction: Option<RotationDirection>,
    },
    /// Folds a foldable device (iPhone Duo, or an Android foldable) to a pose or a hinge angle.
    Fold {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        /// `closed` (0°), `half_open` (110°) or `open` (180°).
        #[serde(default)]
        pose: Option<FoldPose>,
        /// The hinge angle in degrees, from 0 (closed) to 180 (open flat); it wins over `pose`.
        #[serde(default)]
        angle: Option<f64>,
    },
}

impl Operation {
    /// The device a device's operation acts on; none for `List`.
    pub fn udid(&self) -> Option<&str> {
        match self {
            Self::List => None,
            Self::Boot { udid }
            | Self::Shutdown { udid }
            | Self::Install { udid, .. }
            | Self::Launch { udid, .. }
            | Self::OpenUrl { udid, .. }
            | Self::Screenshot { udid }
            | Self::Tap { udid, .. }
            | Self::Swipe { udid, .. }
            | Self::Type { udid, .. }
            | Self::Key { udid, .. }
            | Self::Button { udid, .. }
            | Self::Rotate { udid, .. }
            | Self::Fold { udid, .. } => Some(udid),
        }
    }

    /// Names its device as one concrete device does (`validate_device_id`), refusing a `simctl`
    /// selector such as `booted` or `all`, and returns that canonical ID (`None` for `List`).
    pub fn normalize_udid(&mut self) -> super::Result<Option<String>> {
        let udid = match self {
            Self::List => return Ok(None),
            Self::Boot { udid }
            | Self::Shutdown { udid }
            | Self::Install { udid, .. }
            | Self::Launch { udid, .. }
            | Self::OpenUrl { udid, .. }
            | Self::Screenshot { udid }
            | Self::Tap { udid, .. }
            | Self::Swipe { udid, .. }
            | Self::Type { udid, .. }
            | Self::Key { udid, .. }
            | Self::Button { udid, .. }
            | Self::Rotate { udid, .. }
            | Self::Fold { udid, .. } => udid,
        };
        let canonical = super::validate_device_id(udid)?;
        *udid = canonical.clone();
        Ok(Some(canonical))
    }
}

/// Whether this Mac has Xcode's CoreSimulator frameworks.
pub(super) fn ios_available() -> bool {
    cfg!(target_os = "macos")
        && Path::new("/Library/Developer/PrivateFrameworks/CoreSimulator.framework").exists()
}

/// Whether this machine can run local simulators: Xcode on macOS, or the Android SDK on macOS
/// or Linux.
pub fn available() -> bool {
    ios_available() || super::android::available()
}

/// Open input sessions by device, kept between calls: opening one waits for the device's input
/// service. A session that fails is dropped, and the next call opens a new one.
fn sessions() -> &'static Mutex<HashMap<String, Arc<Session>>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<Session>>>> = OnceLock::new();
    SESSIONS.get_or_init(Mutex::default)
}

fn session(udid: &str, cancel: &Cancel) -> Result<Arc<Session>> {
    if let Some(open) = sessions().lock().expect("simulator sessions").get(udid) {
        return Ok(open.clone());
    }
    let opened = Arc::new(Session::open_with_cancel(
        udid,
        StreamOptions::default(),
        cancel,
    )?);
    sessions()
        .lock()
        .expect("simulator sessions")
        .insert(udid.to_owned(), opened.clone());
    Ok(opened)
}

/// Runs `act` on the device's session, revalidating `check_consent` right before opening and
/// right after session open and input readiness checks so revoking consent during a slow
/// HID/session wait prevents touching or screenshotting the device.
fn with_session_checked<T>(
    udid: &str,
    cancel: &Cancel,
    check_consent: &(dyn Fn() -> super::Result<()> + Send + Sync),
    act: impl FnOnce(&Session) -> super::Result<T>,
) -> Result<T> {
    check_consent()?;
    once_on_live(
        session(udid, cancel)?,
        |kept| kept.check_input(cancel),
        || {
            forget(udid);
            session(udid, cancel)
        },
        |live| {
            check_consent()?;
            act(live)
        },
    )
}

/// Runs `act` once on a session that `check` finds live, replacing a `kept` one that is not
/// with `reopen`'s. The check sends nothing, so replacing is safe; `act` is never replayed,
/// since one that failed partway, with half its text typed, would type that half again.
pub(super) fn once_on_live<S, T>(
    kept: S,
    check: impl FnOnce(&S) -> super::Result<()>,
    reopen: impl FnOnce() -> Result<S>,
    act: impl FnOnce(&S) -> super::Result<T>,
) -> Result<T> {
    let live = match check(&kept) {
        Ok(()) => kept,
        // A device that restarted: its kept connection is gone.
        Err(super::Error::Device(_) | super::Error::Framework(_)) => reopen()?,
        Err(error) => return Err(error.into()),
    };
    Ok(act(&live)?)
}

fn forget(udid: &str) {
    sessions().lock().expect("simulator sessions").remove(udid);
}

/// Per-device execution gate serializing concurrent tool operations on the same simulator while
/// allowing independent simulators (e.g. iOS + Android in the same turn) to run in parallel.
struct DeviceGate {
    lock: parking_lot::Mutex<()>,
    active_owner: parking_lot::Mutex<Option<String>>,
}

fn device_gate(udid: &str) -> Arc<DeviceGate> {
    static GATES: OnceLock<parking_lot::Mutex<HashMap<String, Arc<DeviceGate>>>> = OnceLock::new();
    let canonical = super::canonical_udid(udid);
    Arc::clone(
        GATES
            .get_or_init(parking_lot::Mutex::default)
            .lock()
            .entry(canonical)
            .or_insert_with(|| {
                Arc::new(DeviceGate {
                    lock: parking_lot::Mutex::new(()),
                    active_owner: parking_lot::Mutex::new(None),
                })
            }),
    )
}

struct ActiveOwnerGuard<'a> {
    gate: &'a DeviceGate,
}

impl<'a> ActiveOwnerGuard<'a> {
    fn set(gate: &'a DeviceGate, owner: &str) -> Self {
        *gate.active_owner.lock() = Some(owner.to_owned());
        Self { gate }
    }
}

impl Drop for ActiveOwnerGuard<'_> {
    fn drop(&mut self) {
        *self.gate.active_owner.lock() = None;
    }
}

/// Thread ID currently executing an in-flight `simulator` operation on `udid`, if any.
pub fn active_owner_on_device(udid: &str) -> Option<String> {
    device_gate(udid).active_owner.lock().clone()
}

/// Whether `owner` currently has an in-flight `simulator` operation executing on `udid`.
pub fn is_owner_active_on_device(udid: &str, owner: &str) -> bool {
    active_owner_on_device(udid).as_deref() == Some(owner)
}

/// Keeps `session` as the one the agent's calls on `udid` act on, as a call that opened it does.
#[cfg(test)]
pub(super) fn keep_session(udid: &str, session: Session) {
    sessions()
        .lock()
        .expect("simulator sessions")
        .insert(udid.to_owned(), Arc::new(session));
}

#[cfg(test)]
pub(super) fn forget_session(udid: &str) {
    forget(udid);
}

/// How often [`ConsentWatcher`] rechecks simulator consent while an agent action runs.
pub(crate) const CONSENT_WATCH_POLL: Duration = Duration::from_millis(50);

/// Watches `validate_consent` while an authorized operation executes (including during device
/// lock, boot, shutdown, or HID/session readiness waits) and immediately cancels `cancel` if
/// consent is revoked.
struct ConsentWatcher {
    stop: Arc<(parking_lot::Mutex<bool>, parking_lot::Condvar)>,
    revoked: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ConsentWatcher {
    fn start(
        cancel: Cancel,
        validate_consent: Arc<dyn Fn() -> super::Result<()> + Send + Sync>,
    ) -> Self {
        let stop = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
        let revoked = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let revoked_bg = Arc::clone(&revoked);
        let handle = std::thread::Builder::new()
            .name("simulator-consent-watch".into())
            .spawn(move || {
                let (lock, cv) = &*stop_bg;
                let mut done = lock.lock();
                while !*done {
                    if validate_consent().is_err() {
                        revoked_bg.store(true, Ordering::Release);
                        cancel.cancel();
                        break;
                    }
                    let _ = cv.wait_for(&mut done, CONSENT_WATCH_POLL);
                }
            })
            .ok();
        Self {
            stop,
            revoked,
            handle,
        }
    }

    fn was_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }
}

impl Drop for ConsentWatcher {
    fn drop(&mut self) {
        let (lock, cv) = &*self.stop;
        *lock.lock() = true;
        cv.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Execution context for [`run_authorized_with_context`].
pub struct ToolRunContext {
    pub root: PathBuf,
    pub owner: String,
    pub ancestors: Vec<String>,
    pub enforce_isolation: bool,
    pub is_live_thread: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub is_busy_thread: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// Runs one authorized agent operation of thread `owner` inside [`blocking`] so cancellation
/// (`Settle`) stops and settles every action (including `Boot` and `Shutdown`), and consent is
/// watched continuously and revalidated inside device locks and after session readiness waits.
pub async fn run_authorized(
    operation: Operation,
    root: PathBuf,
    owner: String,
    validate_consent: impl Fn() -> super::Result<()> + Send + Sync + 'static,
) -> Result<Value> {
    run_authorized_with_context(
        operation,
        ToolRunContext {
            root,
            owner,
            ancestors: Vec::new(),
            enforce_isolation: false,
            is_live_thread: Arc::new(|_| true),
            is_busy_thread: Arc::new(|_| false),
        },
        validate_consent,
    )
    .await
}

/// Like [`run_authorized`], carrying thread-isolation policy, non-retired `Thread.parent` /
/// reviewer `ancestors`, `is_live_thread`, and `is_busy_thread`.
pub async fn run_authorized_with_context(
    mut operation: Operation,
    ctx: ToolRunContext,
    validate_consent: impl Fn() -> super::Result<()> + Send + Sync + 'static,
) -> Result<Value> {
    let ToolRunContext {
        root,
        owner,
        ancestors,
        enforce_isolation,
        is_live_thread,
        is_busy_thread,
    } = ctx;
    let target = operation.normalize_udid()?;
    // Where the window's daemon is this one, the window shares its folds with it here.
    super::share_folds_in(&root);
    let validator: Arc<dyn Fn() -> super::Result<()> + Send + Sync> = Arc::new(validate_consent);
    blocking(move |cancel| {
        let isolated = enforce_isolation
            && target
                .as_deref()
                .is_none_or(|udid| super::permissions::is_device_isolated(&root, udid));
        let access = super::lifecycle::AgentAccess {
            owner: &owner,
            ancestors: &ancestors,
            isolated,
            is_live_thread: is_live_thread.as_ref(),
            is_busy_thread: is_busy_thread.as_ref(),
        };
        execute_authorized_with_access(operation, &root, &access, validator, cancel)
    })
    .await
}

/// `execute_with_consent` for `access` under continuous consent watching: enforces per-device
/// thread isolation and ancestor lease borrowing, annotates `List` with live ownership, and
/// serializes concurrent operations per device while letting distinct devices (e.g. iOS + Android)
/// execute in parallel.
pub(super) fn execute_authorized_with_access(
    operation: Operation,
    root: &Path,
    access: &super::lifecycle::AgentAccess<'_>,
    validate_consent: Arc<dyn Fn() -> super::Result<()> + Send + Sync>,
    cancel: &Cancel,
) -> Result<Value> {
    cancel.check()?;
    validate_consent()?;
    let watcher = ConsentWatcher::start(cancel.clone(), Arc::clone(&validate_consent));
    let lifecycle = super::lifecycle::at(root);
    let captures = root.join("simulator");
    let outcome: Result<Value> = match operation {
        Operation::List => validate_consent()
            .map_err(anyhow::Error::from)
            .and_then(|()| {
                let pre_leases = lifecycle.pre_list_leases();
                let mut devices = super::devices_with_cancel(cancel)?;
                reconcile_listed_devices(
                    &lifecycle,
                    root,
                    &pre_leases,
                    &mut devices,
                    access,
                    cancel,
                );
                Ok(json!(devices))
            }),
        Operation::Boot { udid } => lifecycle
            .boot_for_agent(&udid, access, cancel, || validate_consent())
            .map(|kind| match kind {
                super::lifecycle::LeaseKind::Takeover { previous } if !previous.is_empty() => {
                    json!({ "booted": udid, "tookOverFrom": previous })
                }
                _ => json!({ "booted": udid }),
            })
            .map_err(anyhow::Error::from),
        Operation::Shutdown { udid } => lifecycle
            .shutdown_for_agent(&udid, access, cancel, || validate_consent())
            .map(|outcome| match outcome {
                super::lifecycle::ShutdownOutcome::ShutDown => {
                    forget(&udid);
                    json!({"shutdown": udid})
                }
                super::lifecycle::ShutdownOutcome::KeptForOthers(shared_with) => {
                    json!({
                        "shutdown": udid,
                        "keptRunning": true,
                        "sharedWith": shared_with,
                    })
                }
            })
            .map_err(anyhow::Error::from),
        other => {
            if let Some(udid) = other.udid().map(str::to_owned) {
                let pre_kind = lifecycle
                    .preflight_agent(&udid, access, false, cancel)
                    .map_err(anyhow::Error::from)?;
                let gate = device_gate(&udid);
                if let super::lifecycle::LeaseKind::Borrowed { ref ancestor } = pre_kind
                    && gate.active_owner.lock().as_deref() == Some(ancestor.as_str())
                {
                    return Err(super::Error::Input(format!(
                        "simulator {udid} is currently executing an action for parent thread \
                         {ancestor}; wait until the parent thread is idle before borrowing it"
                    ))
                    .into());
                }
                let _held = super::lifecycle::lock_cancelable(&gate.lock, cancel)
                    .map_err(anyhow::Error::from)?;
                let _active = ActiveOwnerGuard::set(&gate, access.owner);
                // Reserve ownership and stop any detach timer before running the action so owner
                // retirement or timer expiry cannot shut down the simulator mid-action, rolling
                // back provisionally on `udid` alone if `execute_with_consent` fails.
                let (_lease_kind, action_guard) = lifecycle
                    .begin_agent_action(&udid, access, cancel, || validate_consent())
                    .map_err(anyhow::Error::from)?;
                match execute_with_consent(other, &captures, cancel, validate_consent.as_ref()) {
                    Ok(value) => {
                        action_guard.commit();
                        Ok(value)
                    }
                    Err(err) => {
                        action_guard.rollback(access.is_live_thread);
                        Err(err)
                    }
                }
            } else {
                validate_consent()
                    .map_err(anyhow::Error::from)
                    .and_then(|()| {
                        execute_with_consent(other, &captures, cancel, validate_consent.as_ref())
                    })
            }
        }
    };
    if watcher.was_revoked() || validate_consent().is_err() {
        validate_consent()?;
    }
    outcome
}

/// Annotates listed simulator `devices` with ownership and `usage_state`, pruning stale
/// `record.leases` entries for `"Shutdown"` devices ONLY when `lifecycle.is_device_off` positively
/// confirms the simulator is off (so incomplete Android discovery never drops a busy owner's lease).
pub(super) fn reconcile_listed_devices(
    lifecycle: &super::lifecycle::Lifecycle,
    root: &Path,
    pre_leases: &std::collections::BTreeMap<String, (u64, std::collections::BTreeSet<String>)>,
    devices: &mut [super::Device],
    access: &super::lifecycle::AgentAccess<'_>,
    cancel: &Cancel,
) {
    let snapshot = lifecycle.snapshot_with_busy(access.is_live_thread, access.is_busy_thread);
    let mut shutdown_candidates = Vec::new();
    for device in devices.iter_mut() {
        let key = super::canonical_udid(&device.udid);
        device.isolated = Some(super::permissions::is_device_isolated(root, &key));
        let confirmed_off = device.state == "Shutdown"
            && (!pre_leases.contains_key(&key) || lifecycle.is_device_off(&key, cancel));
        if device.state == "Shutdown" && confirmed_off {
            if let Some((pre_epoch, pre_owners)) = pre_leases.get(&key) {
                shutdown_candidates.push((key, *pre_epoch, pre_owners.clone()));
            }
            device.owner_thread_ids = Some(Vec::new());
            device.active_thread_id = None;
            device.usage_state = Some(super::SimulatorUsageState::Off);
        } else {
            let entry = snapshot.get(&key);
            let owners = entry.map(|e| e.thread_owners.clone()).unwrap_or_default();
            let active = active_owner_on_device(&key)
                .or_else(|| entry.and_then(|e| e.active_thread_id.clone()));
            device.usage_state = Some(if active.is_some() {
                super::SimulatorUsageState::InUse
            } else if owners.is_empty() {
                super::SimulatorUsageState::Unassigned
            } else {
                super::SimulatorUsageState::LeasedIdle
            });
            device.owner_thread_ids = Some(owners);
            device.active_thread_id = active;
        }
    }
    lifecycle.prune_shutdown_leases(&shutdown_candidates);
}

/// Runs `work` on a blocking thread with a [`Cancel`] that is set if this future is dropped
/// first; that drop returns only once `work` has.
pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce(&Cancel) -> Result<T> + Send + 'static,
) -> Result<T> {
    let cancel = Cancel::default();
    let (ended, end) = mpsc::channel::<()>();
    let _settle = Settle {
        cancel: cancel.clone(),
        end,
    };
    tokio::task::spawn_blocking(move || {
        // Dropped, and so seen by `Settle`, when the work returns or unwinds.
        let _ended = ended;
        work(&cancel)
    })
    .await
    .context("Running the simulator action")?
}

/// Cancels the blocking work of a dropped call and waits for it to end.
struct Settle {
    cancel: Cancel,
    end: mpsc::Receiver<()>,
}

impl Drop for Settle {
    fn drop(&mut self) {
        self.cancel.cancel();
        // Nothing is sent: the channel closes when the work ends, at once if it already has.
        // Canceled work stops at its next wait, within one input's send.
        let wait = || while self.end.recv().is_ok() {};
        match tokio::runtime::Handle::try_current() {
            Ok(runtime)
                if runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
            {
                tokio::task::block_in_place(wait);
            }
            _ => wait(),
        }
    }
}

#[cfg(test)]
pub(super) fn execute(operation: Operation, captures: &Path, cancel: &Cancel) -> Result<Value> {
    execute_with_consent(operation, captures, cancel, &|| Ok(()))
}

fn execute_with_consent(
    operation: Operation,
    captures: &Path,
    cancel: &Cancel,
    check_consent: &(dyn Fn() -> super::Result<()> + Send + Sync),
) -> Result<Value> {
    Ok(match operation {
        Operation::List => json!(super::devices_with_cancel(cancel)?),
        Operation::Boot { udid } => {
            super::boot(&udid, cancel)?;
            json!({"booted": udid})
        }
        Operation::Shutdown { udid } => {
            forget(&udid);
            super::shutdown(&udid, cancel)?;
            json!({"shutdown": udid})
        }
        Operation::Install { udid, app_path } => {
            let udid = super::validate_device_id(&udid)?;
            check_consent()?;
            if super::is_android(&udid) {
                super::android::install(&udid, &app_path, cancel)?;
            } else {
                super::simctl(&["install", &udid, &app_path], cancel)?;
            }
            json!({"installed": app_path})
        }
        Operation::Launch { udid, bundle_id } => {
            let udid = super::validate_device_id(&udid)?;
            check_consent()?;
            if super::is_android(&udid) {
                super::android::launch(&udid, &bundle_id, cancel)?;
            } else {
                super::simctl(&["launch", &udid, &bundle_id], cancel)?;
            }
            json!({"launched": bundle_id})
        }
        Operation::OpenUrl { udid, url } => {
            let udid = super::validate_device_id(&udid)?;
            check_consent()?;
            if super::is_android(&udid) {
                super::android::open_url(&udid, &url, cancel)?;
            } else {
                super::simctl(&["openurl", &udid, &url], cancel)?;
            }
            json!({"opened": url})
        }
        Operation::Screenshot { udid } => {
            // The screen read with the frame, from the same session: an Android screen turns
            // with the device.
            let (frame, screen) = with_session_checked(&udid, cancel, check_consent, |session| {
                let frame = session.snapshot(cancel)?;
                Ok((frame, session.screen()))
            })?;
            check_consent()?;
            std::fs::create_dir_all(captures).context("Creating the screenshot folder")?;
            let path = captures.join(format!(
                "{}-{}.jpg",
                sanitize_capture_prefix(&udid),
                chrono::Utc::now().format("%Y%m%dT%H%M%S%.3f")
            ));
            std::fs::write(&path, &frame.jpeg).context("Saving the screenshot")?;
            json!({
                "path": path,
                "width": frame.width,
                "height": frame.height,
                "scale": frame.width as f64 / screen.width_pt,
                "widthPt": screen.width_pt,
                "heightPt": screen.height_pt,
            })
        }
        Operation::Tap { udid, x, y } => {
            with_session_checked(&udid, cancel, check_consent, |session| {
                session.tap(x, y, cancel)
            })?;
            json!({"tapped": [x, y]})
        }
        Operation::Swipe {
            udid,
            x1,
            y1,
            x2,
            y2,
            duration,
        } => {
            with_session_checked(&udid, cancel, check_consent, |session| {
                session.swipe((x1, y1), (x2, y2), duration.unwrap_or(0.3), cancel)
            })?;
            json!({"swiped": [[x1, y1], [x2, y2]]})
        }
        Operation::Type { udid, text } => {
            with_session_checked(&udid, cancel, check_consent, |session| {
                session.text(&text, cancel)
            })?;
            json!({"typed": text.chars().count()})
        }
        Operation::Key { udid, key } => {
            with_session_checked(&udid, cancel, check_consent, |session| {
                session.key(key, cancel)
            })?;
            json!({"pressed": key})
        }
        Operation::Button { udid, button } => {
            with_session_checked(&udid, cancel, check_consent, |session| {
                session.button(button, cancel)
            })?;
            json!({"pressed": button})
        }
        Operation::Rotate { udid, direction } => {
            let direction = direction.unwrap_or(RotationDirection::Right);
            with_session_checked(&udid, cancel, check_consent, |session| {
                session.rotate(direction, cancel)
            })?;
            json!({"rotated": direction})
        }
        Operation::Fold { udid, pose, angle } => {
            let degrees = resolve_hinge_angle(pose, angle).map_err(super::Error::Input)?;
            with_session_checked(&udid, cancel, check_consent, |session| {
                session.fold(degrees, cancel)
            })?;
            json!({"folded": degrees})
        }
    })
}

/// A device ID as a file-name prefix: anything but ASCII letters, digits, `-`, `_` and `.`
/// becomes `_` (an Android ID's `:` included).
pub(super) fn sanitize_capture_prefix(udid: &str) -> String {
    udid.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}
