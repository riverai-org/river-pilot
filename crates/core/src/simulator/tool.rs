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

use super::android::a11y_tree::SelectorQuery;
use super::{
    Button, Cancel, FoldPose, Key, RotationDirection, Session, StreamOptions, resolve_hinge_angle,
};

/// Finger movement direction when swiping over a matched Android element or the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SwipeDirection {
    /// Finger moves upward (scrolls list content downward).
    Up,
    /// Finger moves downward (scrolls list content upward).
    Down,
    /// Finger moves left.
    Left,
    /// Finger moves right.
    Right,
}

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
    /// Reads the current Android UI accessibility tree in dp with `@eN` refs, `interactionHash`,
    /// keyboard/alert metadata, and optional compact diffs.
    Inspect {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        /// Return only interactive controls (buttons, inputs, switches, scrollable lists).
        #[serde(default)]
        interactive_only: Option<bool>,
        /// Return compact added/removed/changed diffs against the previous inspect when <60% changed.
        #[serde(default)]
        diff: Option<bool>,
        /// Filter elements whose label, value, hint, or resource_id matches this text.
        #[serde(default)]
        query: Option<String>,
    },
    /// Immediately releases Android's single `UiAutomation` slot on this emulator (auto-released
    /// after 30s idle) so Espresso or `uiautomator` instrumentation tests can run at once.
    ReleaseA11y {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
    },
    Tap {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        /// Points from the left edge (omit on Android when targeting by ref_id, resource_id, or target_text).
        #[serde(default)]
        x: Option<f64>,
        /// Points from the top edge (omit on Android when targeting by ref_id, resource_id, or target_text).
        #[serde(default)]
        y: Option<f64>,
        /// Android element reference from inspect (such as `@e12`), used by tap, swipe, or type.
        #[serde(default)]
        ref_id: Option<String>,
        /// Android view resource-id or Compose testTag (full `pkg:id/name` or short `name`), used by tap, swipe, or type.
        #[serde(default)]
        resource_id: Option<String>,
        /// Android visible label, text, or hint to target on tap, swipe, or type.
        #[serde(default)]
        target_text: Option<String>,
        /// Require an exact normalized match for target_text rather than a substring match.
        #[serde(default)]
        exact: Option<bool>,
        /// Android interactionHash from inspect; fails closed without acting if the actionable screen changed.
        #[serde(default)]
        if_interaction: Option<String>,
    },
    /// A straight drag, for scrolling and swiping (by coordinates, or on Android by swipe_direction over an element or screen).
    Swipe {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        #[serde(default)]
        x1: Option<f64>,
        #[serde(default)]
        y1: Option<f64>,
        #[serde(default)]
        x2: Option<f64>,
        #[serde(default)]
        y2: Option<f64>,
        /// Seconds the drag takes; 0.3 when omitted.
        #[serde(default)]
        duration: Option<f64>,
        /// Finger movement direction (`up`, `down`, `left`, `right`) on Android when coordinates are omitted.
        #[serde(default)]
        swipe_direction: Option<SwipeDirection>,
        /// Android element reference from inspect (such as `@e12`), used by tap, swipe, or type.
        #[serde(default)]
        ref_id: Option<String>,
        /// Android view resource-id or Compose testTag (full `pkg:id/name` or short `name`), used by tap, swipe, or type.
        #[serde(default)]
        resource_id: Option<String>,
        /// Android visible label, text, or hint to target on tap, swipe, or type.
        #[serde(default)]
        target_text: Option<String>,
        /// Require an exact normalized match for target_text rather than a substring match.
        #[serde(default)]
        exact: Option<bool>,
        /// Android interactionHash from inspect; fails closed without acting if the actionable screen changed.
        #[serde(default)]
        if_interaction: Option<String>,
    },
    /// Types text into the focused field (printable ASCII on iOS; full UTF-8 and optional field targeting on Android).
    Type {
        /// The device's ID, from list (an iOS UDID or `android:<AVD>`).
        udid: String,
        text: String,
        /// On Android, clear existing text in the target field before typing/pasting.
        #[serde(default)]
        clear: Option<bool>,
        /// Android element reference from inspect (such as `@e12`), used by tap, swipe, or type.
        #[serde(default)]
        ref_id: Option<String>,
        /// Android view resource-id or Compose testTag (full `pkg:id/name` or short `name`), used by tap, swipe, or type.
        #[serde(default)]
        resource_id: Option<String>,
        /// Android visible label, text, or hint to target on tap, swipe, or type.
        #[serde(default)]
        target_text: Option<String>,
        /// Require an exact normalized match for target_text rather than a substring match.
        #[serde(default)]
        exact: Option<bool>,
        /// Android interactionHash from inspect; fails closed without acting if the actionable screen changed.
        #[serde(default)]
        if_interaction: Option<String>,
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
            | Self::Inspect { udid, .. }
            | Self::ReleaseA11y { udid }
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
            | Self::Inspect { udid, .. }
            | Self::ReleaseA11y { udid }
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
    if super::is_android(udid) {
        super::android::a11y::forget_device(udid);
    }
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
    let target_udid = operation.udid().map(str::to_owned);
    let outcome: Result<Value> = match operation {
        Operation::List => validate_consent()
            .map_err(anyhow::Error::from)
            .and_then(|()| {
                let pre_leases = lifecycle.pre_list_leases();
                let mut devices = lifecycle.devices(cancel)?;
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
                match execute_with_consent(
                    other,
                    access.owner,
                    &captures,
                    cancel,
                    lifecycle.machine(),
                    validate_consent.as_ref(),
                ) {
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
                        execute_with_consent(
                            other,
                            access.owner,
                            &captures,
                            cancel,
                            lifecycle.machine(),
                            validate_consent.as_ref(),
                        )
                    })
            }
        }
    };
    if outcome.is_ok()
        && let Some(ref udid) = target_udid
        && super::is_android(udid)
    {
        super::android::a11y::attach_idle_consent_guard(udid, Arc::clone(&validate_consent));
    }
    if watcher.was_revoked() || validate_consent().is_err() {
        if let Some(ref udid) = target_udid
            && super::is_android(udid)
        {
            super::android::a11y::forget_device(udid);
        }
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
    execute_with_consent(
        operation,
        "",
        captures,
        cancel,
        &super::lifecycle::Local,
        &|| Ok(()),
    )
}

fn execute_with_consent(
    operation: Operation,
    caller: &str,
    captures: &Path,
    cancel: &Cancel,
    machine: &dyn super::lifecycle::Machine,
    check_consent: &(dyn Fn() -> super::Result<()> + Send + Sync),
) -> Result<Value> {
    Ok(match operation {
        Operation::List => json!(machine.devices(cancel)?),
        Operation::Boot { udid } => {
            machine.boot(&udid, cancel)?;
            json!({"booted": udid})
        }
        Operation::Shutdown { udid } => {
            forget(&udid);
            machine.shutdown(&udid, cancel)?;
            json!({"shutdown": udid})
        }
        Operation::Install { udid, app_path } => {
            let udid = super::validate_device_id(&udid)?;
            check_consent()?;
            machine.install(&udid, &app_path, cancel)?;
            json!({"installed": app_path})
        }
        Operation::Launch { udid, bundle_id } => {
            let udid = super::validate_device_id(&udid)?;
            check_consent()?;
            machine.launch(&udid, &bundle_id, cancel)?;
            json!({"launched": bundle_id})
        }
        Operation::OpenUrl { udid, url } => {
            let udid = super::validate_device_id(&udid)?;
            check_consent()?;
            machine.open_url(&udid, &url, cancel)?;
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
        Operation::Inspect {
            udid,
            interactive_only,
            diff,
            query,
        } => {
            let udid = super::validate_device_id(&udid)?;
            if !super::is_android(&udid) {
                return Err(super::Error::Input(
                    "inspect is only supported on Android emulators (`android:<AVD>`); on iOS use screenshot and view_image".into(),
                )
                .into());
            }
            let (snapshot, screen) =
                with_session_checked(&udid, cancel, check_consent, |session| {
                    let android = session.android_session()?;
                    let snap = android.inspect_tree_for_caller(
                        caller,
                        interactive_only.unwrap_or(false),
                        diff.unwrap_or(false),
                        query.as_deref(),
                        cancel,
                    )?;
                    Ok((snap, session.screen()))
                })?;
            let mut out = serde_json::to_value(&snapshot)?;
            if let Some(obj) = out.as_object_mut() {
                if snapshot.format == "diff" {
                    obj.remove("elements");
                }
                obj.insert("udid".into(), json!(udid));
                obj.insert(
                    "screen".into(),
                    json!({
                        "widthPt": screen.width_pt,
                        "heightPt": screen.height_pt,
                        "scale": screen.scale,
                    }),
                );
            }
            out
        }
        Operation::ReleaseA11y { udid } => {
            let udid = super::validate_device_id(&udid)?;
            check_consent()?;
            if !super::is_android(&udid) {
                return Err(super::Error::Input(
                    "release_a11y is only supported on Android emulators (`android:<AVD>`)".into(),
                )
                .into());
            }
            let was_connected = super::android::a11y::release_device(&udid, cancel)?;
            json!({
                "released": udid,
                "wasConnected": was_connected,
            })
        }
        Operation::Tap {
            udid,
            x,
            y,
            ref_id,
            resource_id,
            target_text,
            exact,
            if_interaction,
        } => {
            let selector = SelectorQuery {
                ref_id: ref_id.as_deref(),
                resource_id: resource_id.as_deref(),
                text: target_text.as_deref(),
                exact: exact.unwrap_or(false),
                if_interaction: if_interaction.as_deref(),
                require_enabled: true,
                allow_under_keyboard: false,
            };
            match (x, y, selector.is_present()) {
                (Some(px), Some(py), false) => {
                    if !super::is_android(&udid) && if_interaction.is_some() {
                        return Err(super::Error::Input(
                            "if_interaction is only supported on Android emulators (`android:<AVD>`)"
                                .into(),
                        )
                        .into());
                    }
                    with_session_checked(&udid, cancel, check_consent, |session| {
                        if let Some(expected_hash) = if_interaction.as_deref() {
                            session
                                .android_session()?
                                .verify_interaction_hash(expected_hash, cancel)?;
                        }
                        session.tap(px, py, cancel)
                    })?;
                    json!({"tapped": [px, py]})
                }
                (None, None, true) => {
                    let (matched, via) =
                        with_session_checked(&udid, cancel, check_consent, |session| {
                            let android = session.android_session()?;
                            let (matched, clicked) =
                                android.resolve_selector_element(&selector, true, cancel)?;
                            if clicked {
                                Ok((matched, "accessibility_click"))
                            } else {
                                let (cx, cy) = matched.bounds.center();
                                session.tap(cx, cy, cancel)?;
                                Ok((matched, "touch"))
                            }
                        })?;
                    let (cx, cy) = matched.bounds.center();
                    json!({
                        "tapped": [cx, cy],
                        "via": via,
                        "matchedElement": matched,
                    })
                }
                (Some(_), None, _) | (None, Some(_), _) => {
                    return Err(super::Error::Input(
                        "tap requires both x and y when tapping by coordinates".into(),
                    )
                    .into());
                }
                (Some(_), Some(_), true) => {
                    return Err(super::Error::Input(
                        "pass either (x, y) coordinates or one Android selector (ref_id, resource_id, or target_text), not both".into(),
                    )
                    .into());
                }
                (None, None, false) => {
                    return Err(super::Error::Input(
                        "tap requires (x, y) coordinates or, on Android, ref_id, resource_id, or target_text".into(),
                    )
                    .into());
                }
            }
        }
        Operation::Swipe {
            udid,
            x1,
            y1,
            x2,
            y2,
            duration,
            swipe_direction,
            ref_id,
            resource_id,
            target_text,
            exact,
            if_interaction,
        } => {
            let selector = SelectorQuery {
                ref_id: ref_id.as_deref(),
                resource_id: resource_id.as_deref(),
                text: target_text.as_deref(),
                exact: exact.unwrap_or(false),
                if_interaction: if_interaction.as_deref(),
                require_enabled: false,
                allow_under_keyboard: false,
            };
            let dur = duration.unwrap_or(0.3);
            match (x1, y1, x2, y2, swipe_direction) {
                (Some(sx1), Some(sy1), Some(sx2), Some(sy2), None) if !selector.is_present() => {
                    if !super::is_android(&udid) && if_interaction.is_some() {
                        return Err(super::Error::Input(
                            "if_interaction is only supported on Android emulators (`android:<AVD>`)"
                                .into(),
                        )
                        .into());
                    }
                    with_session_checked(&udid, cancel, check_consent, |session| {
                        if let Some(expected_hash) = if_interaction.as_deref() {
                            session
                                .android_session()?
                                .verify_interaction_hash(expected_hash, cancel)?;
                        }
                        session.swipe((sx1, sy1), (sx2, sy2), dur, cancel)
                    })?;
                    json!({"swiped": [[sx1, sy1], [sx2, sy2]]})
                }
                (None, None, None, None, Some(dir)) => {
                    let (from, to, matched) =
                        with_session_checked(&udid, cancel, check_consent, |session| {
                            let android = session.android_session()?;
                            let screen = android.refresh_screen(cancel)?;
                            let (area, matched_el) = if selector.is_present() {
                                let (el, _) = android.resolve_selector_element_with_screen(
                                    &screen, &selector, false, cancel,
                                )?;
                                (el.bounds, Some(el))
                            } else {
                                if let Some(expected_hash) = if_interaction.as_deref() {
                                    android.verify_interaction_hash_with_screen(
                                        &screen,
                                        expected_hash,
                                        cancel,
                                    )?;
                                }
                                (
                                    super::android::a11y_tree::RectPt {
                                        x: 0.0,
                                        y: 0.0,
                                        width: screen.width_pt,
                                        height: screen.height_pt,
                                    },
                                    None,
                                )
                            };
                            let (from, to) = compute_swipe_endpoints(
                                area,
                                screen.width_pt,
                                screen.height_pt,
                                dir,
                            );
                            session.swipe(from, to, dur, cancel)?;
                            Ok((from, to, matched_el))
                        })?;
                    let mut reply = json!({"swiped": [[from.0, from.1], [to.0, to.1]]});
                    if let Some(el) = matched {
                        reply["matchedElement"] = json!(el);
                    }
                    reply
                }
                _ => {
                    return Err(super::Error::Input(
                        "swipe requires either (x1, y1, x2, y2) coordinates or, on Android, swipe_direction (with optional ref_id, resource_id, or target_text)".into(),
                    )
                    .into());
                }
            }
        }
        Operation::Type {
            udid,
            text,
            clear,
            ref_id,
            resource_id,
            target_text,
            exact,
            if_interaction,
        } => {
            let selector = SelectorQuery {
                ref_id: ref_id.as_deref(),
                resource_id: resource_id.as_deref(),
                text: target_text.as_deref(),
                exact: exact.unwrap_or(false),
                if_interaction: if_interaction.as_deref(),
                require_enabled: true,
                allow_under_keyboard: true,
            };
            let has_android_opts =
                selector.is_present() || clear == Some(true) || if_interaction.is_some();
            if !super::is_android(&udid) && has_android_opts {
                return Err(super::Error::Input(
                    "field selectors, clear, and if_interaction on type are only supported on Android emulators (`android:<AVD>`)".into(),
                )
                .into());
            }
            if has_android_opts {
                let (matched, outcome) =
                    with_session_checked(&udid, cancel, check_consent, |session| {
                        let android = session.android_session()?;
                        if !selector.is_present()
                            && let Some(expected_hash) = if_interaction.as_deref()
                        {
                            android.verify_interaction_hash(expected_hash, cancel)?;
                        }
                        android.paste_with_selector(
                            &text,
                            clear.unwrap_or(false),
                            selector.is_present().then_some(&selector),
                            cancel,
                        )
                    })?;
                let mut reply = json!({
                    "typed": text.chars().count(),
                    "method": outcome.method,
                    "verified": outcome.verified,
                    "observedLength": outcome.observed_length,
                });
                if let Some(el) = matched {
                    reply["matchedElement"] = json!(el);
                }
                reply
            } else {
                let paste_outcome =
                    with_session_checked(&udid, cancel, check_consent, |session| {
                        if let Ok(android) = session.android_session() {
                            return android.text_with_outcome(&text, cancel);
                        }
                        session.text(&text, cancel)?;
                        Ok(None)
                    })?;
                if let Some(outcome) = paste_outcome {
                    json!({
                        "typed": text.chars().count(),
                        "method": outcome.method,
                        "verified": outcome.verified,
                        "observedLength": outcome.observed_length,
                    })
                } else {
                    json!({"typed": text.chars().count()})
                }
            }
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

/// Computes start and end points inside `area` (keeping away from Android's 24 dp side/bottom
/// system gesture zones) for a directional swipe.
fn compute_swipe_endpoints(
    area: super::android::a11y_tree::RectPt,
    screen_w: f64,
    screen_h: f64,
    dir: SwipeDirection,
) -> ((f64, f64), (f64, f64)) {
    let area_right = (area.x + area.width).min(screen_w.max(1.0));
    let area_bottom = (area.y + area.height).min(screen_h.max(1.0));
    let area_left = area.x.clamp(0.0, area_right);
    let area_top = area.y.clamp(0.0, area_bottom);
    let span_w = (area_right - area_left).max(1.0);
    let span_h = (area_bottom - area_top).max(1.0);

    // Stay clear of 24 dp system edge-gesture bands when the element spans beyond them, while
    // keeping `safe_left < safe_right` and `safe_top < safe_bottom` for small edge elements.
    let safe_left = if area_left < 28.0 && area_right > 64.0 {
        28.0_f64.min(area_left + span_w * 0.35)
    } else {
        area_left
    };
    let safe_right = if area_right > screen_w - 28.0 && area_left < screen_w - 64.0 {
        (screen_w - 28.0).max(area_right - span_w * 0.35)
    } else {
        area_right
    };
    let safe_top = if area_top < 48.0 && area_bottom > 104.0 {
        48.0_f64.min(area_top + span_h * 0.35)
    } else {
        area_top
    };
    let safe_bottom = if area_bottom > screen_h - 48.0 && area_top < screen_h - 104.0 {
        (screen_h - 48.0).max(area_bottom - span_h * 0.35)
    } else {
        area_bottom
    };

    let usable_w = (safe_right - safe_left).max(1.0);
    let usable_h = (safe_bottom - safe_top).max(1.0);
    let inset_x = usable_w * 0.2;
    let inset_y = usable_h * 0.2;
    let left = safe_left + inset_x;
    let right = safe_right - inset_x;
    let top = safe_top + inset_y;
    let bottom = safe_bottom - inset_y;
    let cx = (safe_left + safe_right) * 0.5;
    let cy = (safe_top + safe_bottom) * 0.5;

    match dir {
        SwipeDirection::Up => ((cx, bottom), (cx, top)),
        SwipeDirection::Down => ((cx, top), (cx, bottom)),
        SwipeDirection::Left => ((right, cy), (left, cy)),
        SwipeDirection::Right => ((left, cy), (right, cy)),
    }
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
