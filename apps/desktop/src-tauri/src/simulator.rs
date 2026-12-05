//! The Simulator pane's side of the window: the devices, one live session, its frames
//! sent to the pane as raw JPEG over a channel, its screen as it turns or folds, and the pane's
//! touches, keys, rotations, folds and saved screenshots; and the devices' lifecycle, which the
//! window's daemon keeps where it is on this computer (`simulator::lifecycle`).

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use river_pilot_core::session::Request;
use river_pilot_core::simulator::lifecycle::{DeviceOwnership, LIFECYCLE_CAPABILITY};
use river_pilot_core::simulator::permissions::{self, CONSENT_CAPABILITY};
use river_pilot_core::simulator::{
    self, Button, Cancel, Device, FoldPose, Frame, Key, Phase, RotationDirection, Screen, Session,
    StreamOptions, resolve_hinge_angle,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, State};

/// What this app's Simulator pane boots and attaches to is owned as `pane:<uuid>`, new each
/// time the app starts: the user quitting it lets go of that alone.
fn window_owner() -> &'static str {
    static OWNER: OnceLock<String> = OnceLock::new();
    OWNER.get_or_init(|| format!("pane:{}", uuid::Uuid::new_v4()))
}

/// How long quitting waits for the daemon to take the window's leave (`window_exit`), which it
/// answers at once; a daemon that does not answer by then is not waited for.
const WINDOW_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The data directory of the window's daemon, where that daemon is on this computer (`hub`):
/// found once, and none while it cannot be found.
async fn local_daemon() -> Option<PathBuf> {
    static ROOT: tokio::sync::OnceCell<Option<PathBuf>> = tokio::sync::OnceCell::const_new();
    match ROOT.get_or_try_init(crate::hub::local_daemon_root).await {
        Ok(root) => root.clone(),
        Err(error) => {
            tracing::debug!(
                error = format!("{error:#}"),
                "cannot tell where the window's daemon is"
            );
            None
        }
    }
}

const CONSENT_UNSUPPORTED: &str =
    "Connected daemon does not support simulator consent; update or restart the daemon first.";
const REMOTE_DAEMON: &str = "Connected daemon does not control local simulators on this machine.";

/// What the pane's lifecycle and consent calls ask of the window's daemon: the hub, or a test's
/// stand-in.
trait Daemon: Sync {
    /// Whether it keeps this computer's simulators' lifecycle via the Part-2 protocol: it is on
    /// this computer and said so (`LIFECYCLE_CAPABILITY`). Read again after a call fails.
    fn answers_lifecycle(&self) -> impl Future<Output = bool> + Send;
    /// Whether it advertises `CONSENT_CAPABILITY` (`Request::SimulatorConsent` and `local_probe`
    /// verification on `Request::SimulatorLifecycle`).
    fn supports_consent(&self) -> bool;
    /// Whether a daemon on this computer is not connected now, so what it keeps cannot be told:
    /// a call it would have taken goes unasked.
    fn unreached(&self) -> impl Future<Output = bool> + Send;
    fn ask(&self, request: Request) -> impl Future<Output = anyhow::Result<Value>> + Send;
}

/// Whether a daemon keeps this computer's simulators' lifecycle: it said so in its hello
/// (`capability`, `None` before it said hello) and it is on this computer (`local`). One on
/// another computer never does: its simulators are not this computer's.
fn keeps_lifecycle(capability: Option<bool>, local: bool) -> bool {
    capability == Some(true) && local
}

/// The window's daemon, through the hub's link.
struct HubDaemon(Option<Arc<river_pilot_core::link::Link>>);

impl HubDaemon {
    fn of(app: &AppHandle) -> Self {
        Self(
            app.try_state::<crate::app::Hub>()
                .map(|hub| Arc::clone(&hub.0)),
        )
    }
}

impl Daemon for HubDaemon {
    async fn answers_lifecycle(&self) -> bool {
        match &self.0 {
            Some(link) => keeps_lifecycle(
                link.capability(LIFECYCLE_CAPABILITY),
                local_daemon().await.is_some(),
            ),
            None => false,
        }
    }

    fn supports_consent(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|link| link.supports(CONSENT_CAPABILITY))
    }

    async fn unreached(&self) -> bool {
        match &self.0 {
            Some(link) => {
                link.capability(LIFECYCLE_CAPABILITY).is_none()
                    && link.capability(CONSENT_CAPABILITY).is_none()
                    && local_daemon().await.is_some()
            }
            None => local_daemon().await.is_some(),
        }
    }

    async fn ask(&self, request: Request) -> anyhow::Result<Value> {
        match &self.0 {
            Some(link) => link.request(request).await,
            None => anyhow::bail!("the window has no daemon yet"),
        }
    }
}

async fn create_local_probe() -> Result<permissions::LocalProbe, String> {
    tokio::task::spawn_blocking(permissions::LocalProbe::create)
        .await
        .map_err(text)?
        .map_err(text)
}

async fn drop_local_probe(probe: Option<permissions::LocalProbe>) {
    if let Some(probe) = probe {
        let _ = tokio::task::spawn_blocking(move || drop(probe)).await;
    }
}

/// Asks the window's daemon to `op` (`udid`, at the pane's `generation`) for this window:
/// `Ok(true)` once a compatible local daemon took it. `Ok(false)` where the daemon does not keep
/// this computer's simulators' lifecycle (one from before it, one on another computer, or none
/// yet): the caller does what it can itself, and River Pilot shuts nothing down on its own for it.
async fn lifecycle(
    daemon: &impl Daemon,
    op: &str,
    udid: Option<String>,
    generation: Option<u64>,
) -> Result<bool, String> {
    lifecycle_with_thread(daemon, op, udid, generation, None).await
}

async fn lifecycle_with_thread(
    daemon: &impl Daemon,
    op: &str,
    udid: Option<String>,
    generation: Option<u64>,
    thread: Option<String>,
) -> Result<bool, String> {
    let with_probe = daemon.supports_consent();
    if !with_probe && !daemon.answers_lifecycle().await {
        return Ok(false);
    }
    let probe = if with_probe {
        Some(create_local_probe().await?)
    } else {
        None
    };
    let asked = daemon
        .ask(Request::SimulatorLifecycle {
            op: op.to_owned(),
            udid,
            owner: window_owner().to_owned(),
            generation,
            local_probe: probe.as_ref().map(|p| p.token().to_owned()),
            thread,
        })
        .await;
    drop_local_probe(probe).await;
    match asked {
        Ok(value) => {
            // A daemon with `CONSENT_CAPABILITY` replies `{"supported": true|false}`; a Part-2
            // daemon without it replies `{}`.
            let supported = value
                .get("supported")
                .and_then(Value::as_bool)
                .unwrap_or(!with_probe);
            Ok(supported)
        }
        // The link went to an older daemon, or went down, before it was asked: done here instead.
        Err(error)
            if (with_probe && !daemon.supports_consent())
                || (!with_probe && !daemon.answers_lifecycle().await) =>
        {
            tracing::debug!(
                error = format!("{error:#}"),
                op,
                "the daemon no longer keeps the simulators' lifecycle"
            );
            Ok(false)
        }
        Err(error) => Err(text(error)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnersRpcReply {
    supported: bool,
    #[serde(default)]
    owners: BTreeMap<String, DeviceOwnership>,
}

async fn list_owners(daemon: &impl Daemon) -> Option<BTreeMap<String, DeviceOwnership>> {
    if !daemon.supports_consent() {
        return None;
    }
    let probe = create_local_probe().await.ok()?;
    let asked = daemon
        .ask(Request::SimulatorLifecycle {
            op: "list_owners".to_owned(),
            udid: None,
            owner: window_owner().to_owned(),
            generation: None,
            local_probe: Some(probe.token().to_owned()),
            thread: None,
        })
        .await;
    drop_local_probe(Some(probe)).await;
    let value = match asked {
        Ok(value) => value,
        Err(error) => {
            tracing::debug!(%error, "simulator ownership state unavailable");
            return None;
        }
    };
    let reply: OwnersRpcReply = serde_json::from_value(value).ok()?;
    reply.supported.then_some(reply.owners)
}

async fn release_thread_owner(
    daemon: &impl Daemon,
    udid: String,
    thread_id: Option<String>,
) -> Result<(), String> {
    if !daemon.supports_consent() {
        return Err(CONSENT_UNSUPPORTED.to_owned());
    }
    let supported =
        lifecycle_with_thread(daemon, "release_thread", Some(udid), None, thread_id).await?;
    if !supported {
        return Err(REMOTE_DAEMON.to_owned());
    }
    Ok(())
}

async fn claim_thread_owner(
    daemon: &impl Daemon,
    udid: String,
    thread_id: String,
) -> Result<(), String> {
    if !daemon.supports_consent() {
        return Err(CONSENT_UNSUPPORTED.to_owned());
    }
    let supported =
        lifecycle_with_thread(daemon, "claim_thread", Some(udid), None, Some(thread_id)).await?;
    if !supported {
        return Err(REMOTE_DAEMON.to_owned());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsentRpcReply {
    supported: bool,
    state: Option<permissions::ConsentState>,
}

async fn call_daemon_consent(
    daemon: &impl Daemon,
    op: &str,
    udid: Option<String>,
    allowed: Option<bool>,
    enabled: Option<bool>,
) -> Result<ConsentRpcReply, String> {
    if !daemon.supports_consent() {
        return Err(CONSENT_UNSUPPORTED.to_owned());
    }
    let probe = create_local_probe().await?;
    let asked = daemon
        .ask(Request::SimulatorConsent {
            op: op.to_owned(),
            udid,
            allowed,
            enabled,
            local_probe: probe.token().to_owned(),
        })
        .await;
    drop_local_probe(Some(probe)).await;
    let reply = asked.map_err(text)?;
    serde_json::from_value(reply).map_err(text)
}

async fn is_local_daemon(daemon: &impl Daemon) -> bool {
    if !daemon.supports_consent() {
        return false;
    }
    match call_daemon_consent(daemon, "local_check", None, None, None).await {
        Ok(reply) => reply.supported,
        Err(error) => {
            tracing::debug!(%error, "simulator local daemon probe did not pass");
            false
        }
    }
}

async fn consent_state(daemon: &impl Daemon, udid: String) -> Option<permissions::ConsentState> {
    let reply = match call_daemon_consent(daemon, "get", Some(udid), None, None).await {
        Ok(reply) => reply,
        Err(error) => {
            tracing::debug!(%error, "simulator consent state unavailable");
            return None;
        }
    };
    if reply.supported { reply.state } else { None }
}

async fn set_consent(
    daemon: &impl Daemon,
    udid: String,
    allowed: bool,
) -> Result<permissions::ConsentState, String> {
    let reply = call_daemon_consent(daemon, "set_device", Some(udid), Some(allowed), None).await?;
    if !reply.supported {
        return Err(REMOTE_DAEMON.to_owned());
    }
    reply.state.ok_or_else(|| REMOTE_DAEMON.to_owned())
}

async fn set_agent_enabled(
    daemon: &impl Daemon,
    enabled: bool,
) -> Result<permissions::ConsentState, String> {
    let reply = call_daemon_consent(daemon, "set_enabled", None, None, Some(enabled)).await?;
    if !reply.supported {
        return Err(REMOTE_DAEMON.to_owned());
    }
    reply.state.ok_or_else(|| REMOTE_DAEMON.to_owned())
}

async fn set_isolation(
    daemon: &impl Daemon,
    isolated: bool,
    udid: Option<String>,
) -> Result<permissions::ConsentState, String> {
    let reply = call_daemon_consent(daemon, "set_isolation", udid, None, Some(isolated)).await?;
    if !reply.supported {
        return Err(REMOTE_DAEMON.to_owned());
    }
    reply.state.ok_or_else(|| REMOTE_DAEMON.to_owned())
}

async fn set_device_shared(
    daemon: &impl Daemon,
    udid: String,
    shared: bool,
) -> Result<permissions::ConsentState, String> {
    let reply =
        call_daemon_consent(daemon, "set_device_shared", Some(udid), Some(shared), None).await?;
    if !reply.supported {
        return Err(REMOTE_DAEMON.to_owned());
    }
    reply.state.ok_or_else(|| REMOTE_DAEMON.to_owned())
}

/// The user is quitting the app: the daemon lets go of what this window's pane booted or
/// attached to, so what it alone owns is shut down. Waits at most `WINDOW_EXIT_TIMEOUT`; asks
/// nothing of a daemon that does not keep the lifecycle. An app restarting for an update never
/// gets here.
pub async fn quitting(app: &AppHandle) {
    window_exit(&HubDaemon::of(app), WINDOW_EXIT_TIMEOUT).await;
}

async fn window_exit(daemon: &impl Daemon, limit: Duration) {
    match tokio::time::timeout(limit, lifecycle(daemon, "window_exit", None, None)).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => tracing::warn!(%error, "the daemon did not take the window's leave"),
        Err(_) => tracing::warn!(?limit, "the daemon did not take the window's leave in time"),
    }
}

/// Which viewport slot in the Simulator pane owns a live stream (`Primary` in single view or the
/// left column of side-by-side view; `Secondary` in the right column of side-by-side view).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    #[default]
    Primary,
    Secondary,
}

impl Slot {
    fn other(self) -> Self {
        match self {
            Self::Primary => Self::Secondary,
            Self::Secondary => Self::Primary,
        }
    }
}

/// The sessions the pane is showing, up to two side-by-side (`Primary` and `Secondary`) per
/// window. `next_generation` counts opens and closes across both slots so each open session has a
/// distinct `generation`, and an open that finishes after a newer open or close in its slot is
/// dropped.
#[derive(Default)]
pub struct Simulators(Mutex<Shown>);

struct SlotState<S = Session> {
    generation: u64,
    udid: Option<String>,
    open: Option<Open<S>>,
    /// Cancels a `simulator_open` still under way in this slot when a newer open or a close comes.
    opening: Cancel,
    /// Last device attached via `simulator_open` in this slot (preserved across `simulator_close`,
    /// cleared on explicit `simulator_detach` or matching `simulator_shutdown`) so switching
    /// booted devices detaches the previous device on the daemon even when React's effect cleanup
    /// calls `simulator_close` before the next `simulator_open`.
    last_attached_udid: Option<String>,
}

impl<S> Default for SlotState<S> {
    fn default() -> Self {
        Self {
            generation: 0,
            udid: None,
            open: None,
            opening: Cancel::default(),
            last_attached_udid: None,
        }
    }
}

/// The pane's viewport slots (`S`, a stand-in in tests) and their shared generation counter.
struct Shown<S = Session> {
    next_generation: u64,
    primary: SlotState<S>,
    secondary: SlotState<S>,
}

impl<S> Default for Shown<S> {
    fn default() -> Self {
        Self {
            next_generation: 0,
            primary: SlotState::default(),
            secondary: SlotState::default(),
        }
    }
}

/// The session the pane shows. `cancel` ends its work that is still waiting when the pane
/// closes or shows another device: an input on its way, a rotation (`devicectl` on iOS, which
/// nothing else ends), or a connect to a device still starting.
struct Open<S = Session> {
    generation: u64,
    session: Arc<S>,
    cancel: Cancel,
}

/// What `simulator_open` returns: the screen, and the generation the pane's inputs name, so an
/// input queued for a session the pane has since closed or replaced never reaches another.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Opened {
    #[serde(flatten)]
    screen: Screen,
    generation: u64,
}

struct BeginOpen<S = Session> {
    generation: u64,
    opening: Cancel,
    displaced: Option<Open<S>>,
    previous_udid: Option<String>,
}

impl<S> Shown<S> {
    fn slot(&self, slot: Slot) -> &SlotState<S> {
        match slot {
            Slot::Primary => &self.primary,
            Slot::Secondary => &self.secondary,
        }
    }

    fn slot_mut(&mut self, slot: Slot) -> &mut SlotState<S> {
        match slot {
            Slot::Primary => &mut self.primary,
            Slot::Secondary => &mut self.secondary,
        }
    }

    #[cfg(test)]
    fn end(&mut self) -> (u64, Cancel, Option<Open<S>>) {
        self.end_slot(Slot::Primary)
    }

    /// Ends `slot` (preserving `last_attached_udid`) and returns the new generation, its fresh
    /// opening `Cancel`, and any displaced session for the caller to close off the lock.
    fn end_slot(&mut self, slot: Slot) -> (u64, Cancel, Option<Open<S>>) {
        self.next_generation += 1;
        let generation = self.next_generation;
        let target = self.slot_mut(slot);
        target.generation = generation;
        target.udid = None;
        std::mem::take(&mut target.opening).cancel();
        let displaced = target.open.take();
        if let Some(open) = &displaced {
            open.cancel.cancel();
        }
        (generation, target.opening.clone(), displaced)
    }

    fn end_all(&mut self) -> Vec<Option<Open<S>>> {
        let (_, _, first) = self.end_slot(Slot::Primary);
        let (_, _, second) = self.end_slot(Slot::Secondary);
        vec![first, second]
    }

    fn end_udid(&mut self, udid: &str) -> Vec<(u64, Option<Open<S>>)> {
        let mut out = Vec::new();
        for slot in [Slot::Primary, Slot::Secondary] {
            if self
                .slot(slot)
                .udid
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(udid))
            {
                let (generation, _, displaced) = self.end_slot(slot);
                out.push((generation, displaced));
            }
        }
        out
    }

    fn session(&self, generation: u64) -> Result<(Arc<S>, Cancel), String> {
        for slot in [Slot::Primary, Slot::Secondary] {
            if let Some(open) = self.slot(slot).open.as_ref()
                && open.generation == generation
            {
                return Ok((Arc::clone(&open.session), open.cancel.clone()));
            }
        }
        Err("that simulator session is no longer open in this window".into())
    }

    #[cfg(test)]
    fn begin_open(&mut self, udid: &str) -> BeginOpen<S> {
        self.begin_open_slot(Slot::Primary, udid)
            .expect("single-slot begin_open")
    }

    /// Starts opening `udid` in `slot`, refusing if the opposite side-by-side slot is already
    /// streaming `udid`, and returning the previously attached UDID in `slot` when it named a
    /// different device that the opposite slot is not currently streaming.
    fn begin_open_slot(&mut self, slot: Slot, udid: &str) -> Result<BeginOpen<S>, String> {
        let other_slot = slot.other();
        if self
            .slot(other_slot)
            .udid
            .as_deref()
            .is_some_and(|other| other.eq_ignore_ascii_case(udid))
        {
            return Err(format!(
                "simulator {udid} is already open in the other side-by-side view"
            ));
        }
        if self
            .slot(other_slot)
            .last_attached_udid
            .as_deref()
            .is_some_and(|prev| prev.eq_ignore_ascii_case(udid))
        {
            self.slot_mut(other_slot).last_attached_udid = None;
        }
        let other_active = self.slot(other_slot).udid.clone();
        let (generation, opening, displaced) = self.end_slot(slot);
        let target = self.slot_mut(slot);
        target.udid = Some(udid.to_owned());
        let previous_udid = target
            .last_attached_udid
            .replace(udid.to_owned())
            .filter(|prev| {
                !prev.eq_ignore_ascii_case(udid)
                    && !other_active
                        .as_deref()
                        .is_some_and(|other| other.eq_ignore_ascii_case(prev))
            });
        Ok(BeginOpen {
            generation,
            opening,
            displaced,
            previous_udid,
        })
    }

    fn clear_attached(&mut self, udid: Option<&str>) {
        self.clear_attached_slot(udid, None);
    }

    fn clear_attached_slot(&mut self, udid: Option<&str>, only_slot: Option<Slot>) {
        let slots: &[Slot] = match only_slot {
            Some(Slot::Primary) => &[Slot::Primary],
            Some(Slot::Secondary) => &[Slot::Secondary],
            None => &[Slot::Primary, Slot::Secondary],
        };
        for &slot in slots {
            let entry = self.slot_mut(slot);
            match udid {
                Some(target) => {
                    if entry
                        .last_attached_udid
                        .as_deref()
                        .is_some_and(|prev| prev.eq_ignore_ascii_case(target))
                    {
                        entry.last_attached_udid = None;
                    }
                }
                None => entry.last_attached_udid = None,
            }
        }
    }
}

/// How many times the pane's connect asks a device for its input service before it reports the
/// failure; each asks for most of a minute, so this covers a slow boot.
const CONNECT_ROUNDS: usize = 3;

/// The fewest and most frames a second the pane may ask a session for; without a rate it
/// streams at `StreamOptions`'s default.
const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 60;

/// The event that tells the pane its session's screen changed (it turned, or a foldable switched
/// displays), so it draws and maps touches to the new one.
const SCREEN_EVENT: &str = "simulator-screen";

/// What `SCREEN_EVENT` carries: the session's generation and its screen now.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScreenChanged {
    generation: u64,
    screen: Screen,
}

/// The screen the pane was last told of, so it is told again only when the screen changes.
struct Told(Mutex<Screen>);

/// What the pane is told when a frame of the session of `generation` comes with the screen
/// `now`: nothing when it was told of that screen last. It names the session, so the pane takes
/// it for that session only.
fn screen_change(told: &Told, generation: u64, now: Screen) -> Option<ScreenChanged> {
    told.changed(&now).then_some(ScreenChanged {
        generation,
        screen: now,
    })
}

/// What each frame of the pane's session of `generation` does: a screen that turned, or a fold
/// that switched displays, here or in another session (an agent's), is told to the pane
/// (`emit`), under that generation, before the frame that shows it goes to the pane (`send`).
/// `screen` reads the session's screen, `None` once the session is gone.
fn frames_for_pane(
    generation: u64,
    told: Told,
    screen: impl Fn() -> Option<Screen> + Send + Sync + 'static,
    emit: impl Fn(ScreenChanged) + Send + Sync + 'static,
    send: impl Fn(Vec<u8>) + Send + Sync + 'static,
) -> Box<dyn Fn(Frame) + Send + Sync> {
    Box::new(move |frame| {
        if let Some(changed) = screen().and_then(|now| screen_change(&told, generation, now)) {
            emit(changed);
        }
        send(frame.jpeg);
    })
}

impl Told {
    /// Whether `now` is not what the pane was told last; then `now` is what it is told.
    fn changed(&self, now: &Screen) -> bool {
        let mut told = self.0.lock().expect("simulator screen lock");
        let changed = *told != *now;
        if changed {
            told.clone_from(now);
        }
        changed
    }
}

/// How a session streams for the pane: frames at most `max_width` pixels wide (full size
/// without one), at `fps` a second within `MIN_FPS` and `MAX_FPS`, or at the default rate.
fn stream_options(max_width: Option<u32>, fps: Option<u32>) -> StreamOptions {
    let defaults = StreamOptions::default();
    StreamOptions {
        max_width,
        fps: fps.map_or(defaults.fps, |fps| fps.clamp(MIN_FPS, MAX_FPS)),
        ..defaults
    }
}

/// What `simulator_fold` returns: the hinge angle, and the screen the fold shows.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Folded {
    angle: f64,
    screen: Screen,
}

fn text(error: impl std::fmt::Display) -> String {
    format!("{error:#}")
}

/// Whether this host can run local simulators (Xcode on macOS, or the Android SDK on macOS or
/// Linux), so the window offers the Simulator view.
#[tauri::command]
pub fn simulator_available() -> bool {
    simulator::tool::available()
}

#[tauri::command]
pub async fn simulator_devices() -> Result<Vec<Device>, String> {
    // Not waited for: finding the daemon can take a while the first time.
    tauri::async_runtime::spawn(share_folds());
    tauri::async_runtime::spawn_blocking(simulator::devices)
        .await
        .map_err(text)?
        .map_err(text)
}

/// Whether the window's daemon runs as this user on this computer and enforces simulator consent
/// (verified via `LocalProbe` + `Request::SimulatorConsent` `"local_check"`). Returns `false` for
/// remote daemons and older daemons without `CONSENT_CAPABILITY`.
#[tauri::command]
pub async fn simulator_is_local_daemon(app: AppHandle) -> bool {
    is_local_daemon(&HubDaemon::of(&app)).await
}

/// Reads the daemon's global agent-tool switch and per-device consent for `udid`, or `None` when
/// the connected daemon is remote or does not support `CONSENT_CAPABILITY`.
#[tauri::command]
pub async fn simulator_consent_state(
    udid: String,
    app: AppHandle,
) -> Option<permissions::ConsentState> {
    consent_state(&HubDaemon::of(&app), udid).await
}

/// Grants or revokes agent access to `udid` on the connected local daemon. Refused when the
/// daemon does not support `CONSENT_CAPABILITY` or is on another machine.
#[tauri::command]
pub async fn simulator_set_consent(
    udid: String,
    allowed: bool,
    app: AppHandle,
) -> Result<permissions::ConsentState, String> {
    set_consent(&HubDaemon::of(&app), udid, allowed).await
}

/// Enables or disables agent access to the `simulator` tool on the connected local daemon.
/// Refused when the daemon does not support `CONSENT_CAPABILITY` or is on another machine.
#[tauri::command]
pub async fn simulator_set_agent_enabled(
    enabled: bool,
    app: AppHandle,
) -> Result<permissions::ConsentState, String> {
    set_agent_enabled(&HubDaemon::of(&app), enabled).await
}

#[tauri::command]
pub async fn simulator_set_isolation(
    isolated: bool,
    udid: Option<String>,
    app: AppHandle,
) -> Result<permissions::ConsentState, String> {
    set_isolation(&HubDaemon::of(&app), isolated, udid).await
}

#[tauri::command]
pub async fn simulator_set_device_shared(
    udid: String,
    shared: bool,
    app: AppHandle,
) -> Result<permissions::ConsentState, String> {
    set_device_shared(&HubDaemon::of(&app), udid, shared).await
}

#[tauri::command]
pub async fn simulator_owners(app: AppHandle) -> Option<BTreeMap<String, DeviceOwnership>> {
    list_owners(&HubDaemon::of(&app)).await
}

#[tauri::command]
pub async fn simulator_release_thread(
    udid: String,
    thread_id: Option<String>,
    app: AppHandle,
) -> Result<(), String> {
    release_thread_owner(&HubDaemon::of(&app), udid, thread_id).await
}

#[tauri::command]
pub async fn simulator_claim_thread(
    udid: String,
    thread_id: String,
    app: AppHandle,
) -> Result<(), String> {
    claim_thread_owner(&HubDaemon::of(&app), udid, thread_id).await
}

/// Shares this window's folds with its daemon's, where that daemon is on this computer: a
/// session follows them from its next look at its fold on.
async fn share_folds() {
    if let Some(root) = local_daemon().await {
        simulator::share_folds_in(&root);
    }
}

/// Boots `udid` for the pane: through the window's daemon, which records it as this window's,
/// shut down once the user quits the app or detaches from it; where the daemon does not keep the
/// lifecycle, here, as something River Pilot never shuts down on its own.
#[tauri::command]
pub async fn simulator_boot(
    udid: String,
    thread_id: Option<String>,
    app: AppHandle,
) -> Result<(), String> {
    if lifecycle_with_thread(
        &HubDaemon::of(&app),
        "boot",
        Some(udid.clone()),
        None,
        thread_id,
    )
    .await
    .map_err(|error| one_line(&error))?
    {
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || simulator::boot(&udid, &Cancel::default()))
        .await
        .map_err(text)?
        .map(drop)
        .map_err(|error| one_line(&text(error)))
}

/// The pane's Off: ends any pane slot streaming `udid` and shuts `udid` down, through the
/// window's daemon, which forgets it, else here.
#[tauri::command]
pub async fn simulator_shutdown(
    udid: String,
    app: AppHandle,
    simulators: State<'_, Simulators>,
) -> Result<(), String> {
    let displaced = {
        let mut shown = simulators.0.lock().expect("simulator lock");
        shown.clear_attached(Some(&udid));
        shown.end_udid(&udid)
    };
    for (_, open) in displaced {
        close_in_background(open);
    }
    if lifecycle(&HubDaemon::of(&app), "shutdown", Some(udid.clone()), None).await? {
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || simulator::shutdown(&udid, &Cancel::default()))
        .await
        .map_err(text)?
        .map_err(text)
}

/// The pane's Detach: ends `slot`'s session (or the slot streaming `udid`), leaving the device on,
/// and tells the window's daemon, which shuts the device down `DETACH_SHUTDOWN_DELAY` later where
/// this window booted it and nobody else uses it meanwhile.
#[tauri::command]
pub async fn simulator_detach(
    udid: Option<String>,
    slot: Option<Slot>,
    app: AppHandle,
    simulators: State<'_, Simulators>,
) -> Result<bool, String> {
    let generation = {
        let mut shown = simulators.0.lock().expect("simulator lock");
        shown.clear_attached_slot(udid.as_deref(), slot);
        match (slot, udid.as_deref()) {
            (Some(slot), _) => {
                let (ended_gen, _, displaced) = shown.end_slot(slot);
                close_in_background(displaced);
                Some(ended_gen)
            }
            (None, Some(raw)) => {
                let ended = shown.end_udid(raw);
                if ended.is_empty() {
                    let (ended_gen, _, displaced) = shown.end_slot(Slot::Primary);
                    close_in_background(displaced);
                    Some(ended_gen)
                } else {
                    let mut latest = None;
                    for (ended_gen, displaced) in ended {
                        close_in_background(displaced);
                        latest = Some(ended_gen);
                    }
                    latest
                }
            }
            (None, None) => {
                for displaced in shown.end_all() {
                    close_in_background(displaced);
                }
                None
            }
        }
    };
    match udid {
        Some(udid) => lifecycle(&HubDaemon::of(&app), "detach", Some(udid), generation).await,
        None => Ok(false),
    }
}

/// The pane's attach as it opens a device, asked of the window's daemon and waited for: the
/// window joins the owners of a device River Pilot booted that it shows, so another owner letting go
/// never shuts it down under the pane, and a Detach timer stops. What the app's log says where it
/// was not taken (the daemon failed it, or a daemon on this computer is not connected to be
/// asked): an error with no thread behind it goes to the debug log only, and the window is not
/// told. Nothing where the daemon keeps no lifecycle to attach to.
async fn attach(daemon: &impl Daemon, udid: String, generation: u64) -> Option<String> {
    match lifecycle(daemon, "attach", Some(udid), Some(generation)).await {
        Ok(true) => None,
        Ok(false) if daemon.unreached().await => Some(
            "The Simulator view could not tell the daemon it shows this device: the daemon is not \
             connected. Until the view opens the device again, River Pilot may shut it down as if the \
             view had left it."
                .to_owned(),
        ),
        Ok(false) => None,
        Err(error) => Some(format!(
            "The Simulator view could not tell the daemon it shows this device: {error}"
        )),
    }
}

/// The one line the pane reports of a boot that failed (to the window's debug log, as every
/// error with no thread). An emulator that exits while it starts fails with the end of its
/// output, many lines (the agent's tool gets all of it); the pane reports what failed, from the
/// error's first line, and why, from the output's last line (the emulator's `FATAL | …`).
fn one_line(error: &str) -> String {
    let mut lines = error.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return String::new();
    };
    match lines.next_back() {
        Some(last) => {
            let what = first.split_once(": ").map_or(first, |(what, _)| what);
            format!("{what}: {last}")
        }
        None => first.to_owned(),
    }
}

/// Closes and drops an ended session on a blocking thread: an Android session's close and drop
/// wait on its gRPC stream and encoder.
fn close_in_background(open: Option<Open>) {
    if let Some(open) = open {
        tauri::async_runtime::spawn_blocking(move || {
            open.session.close();
            drop(open);
        });
    }
}

/// Streams `udid` to `frames`, replacing the session the pane had. Each message is one JPEG,
/// at most `max_width` pixels wide (full resolution without one), at most `fps` a second.
#[tauri::command]
pub async fn simulator_open(
    udid: String,
    slot: Option<Slot>,
    max_width: Option<u32>,
    fps: Option<u32>,
    frames: Channel<InvokeResponseBody>,
    app: AppHandle,
    simulators: State<'_, Simulators>,
) -> Result<Opened, String> {
    let slot = slot.unwrap_or_default();
    // The old session in `slot` stops before the new one starts; opening the same device in both
    // side-by-side slots is refused so one device never streams twice.
    let BeginOpen {
        generation,
        opening,
        displaced,
        previous_udid,
    } = simulators
        .0
        .lock()
        .expect("simulator lock")
        .begin_open_slot(slot, &udid)?;
    // Switching to a different device detaches the previous one on the daemon so its idle timer
    // can run instead of leaking ownership until the window quits (even when `simulator_close`
    // ended the previous stream first).
    let daemon = HubDaemon::of(&app);
    if let Some(previous_udid) = previous_udid
        && let Err(error) = lifecycle(
            &daemon,
            "detach",
            Some(previous_udid.clone()),
            Some(generation),
        )
        .await
    {
        tracing::debug!(udid = %previous_udid, %error, "could not detach displaced simulator");
    }
    // Before the session opens: the device is the window's to show from then on.
    if let Some(unattached) = attach(&daemon, udid.clone(), generation).await {
        tracing::warn!(udid = %udid, "{unattached}");
    }
    tauri::async_runtime::spawn(share_folds());
    if let Some(old) = displaced {
        let _ = tauri::async_runtime::spawn_blocking(move || {
            old.session.close();
            drop(old);
        })
        .await;
    }
    let clear_failed_slot = || {
        let mut shown = simulators.0.lock().expect("simulator lock");
        let entry = shown.slot_mut(slot);
        if entry.generation == generation && entry.open.is_none() {
            entry.udid = None;
        }
    };
    if opening.check().is_err()
        || simulators
            .0
            .lock()
            .expect("simulator lock")
            .slot(slot)
            .generation
            != generation
    {
        clear_failed_slot();
        return Err("simulator open was superseded".into());
    }
    let opened = tauri::async_runtime::spawn_blocking(move || {
        Session::open_with_cancel(&udid, stream_options(max_width, fps), &opening)
    })
    .await;
    let session = match opened {
        Ok(Ok(session)) => session,
        Ok(Err(err)) => {
            clear_failed_slot();
            return Err(text(err));
        }
        Err(err) => {
            clear_failed_slot();
            return Err(text(err));
        }
    };
    let screen = session.screen();
    let session = Arc::new(session);
    let stale = {
        let mut shown = simulators.0.lock().expect("simulator lock");
        if shown.slot(slot).generation == generation {
            // Weak, so the session's own frames never keep it open.
            let watched = Arc::downgrade(&session);
            session.subscribe(frames_for_pane(
                generation,
                Told(Mutex::new(screen.clone())),
                move || watched.upgrade().map(|session| session.screen()),
                move |changed| {
                    if let Err(error) = app.emit(SCREEN_EVENT, changed) {
                        tracing::debug!(%error, "cannot tell the pane its screen changed");
                    }
                },
                // A pane that closed its channel takes no more; the session ends when it is
                // replaced.
                move |jpeg| {
                    let _ = frames.send(InvokeResponseBody::Raw(jpeg));
                },
            ));
            shown.slot_mut(slot).open = Some(Open {
                generation,
                session: Arc::clone(&session),
                cancel: Cancel::default(),
            });
            None
        } else {
            Some(session)
        }
    };
    if let Some(session) = stale {
        // A newer open or a close came first: this session is closed and dropped off the lock
        // and off the async worker, and the pane ignores what this returns.
        tauri::async_runtime::spawn_blocking(move || {
            session.close();
            drop(session);
        });
    }
    Ok(Opened { screen, generation })
}

/// Connects the shown session's input and returns once the device takes it: `false` when its
/// Xcode has no input service this build drives, so the pane only shows the screen. The screen
/// streams meanwhile: a device reports Booted before its input service is up. The pane sends
/// touches only after this, so none waits behind the connect and lands late.
#[tauri::command]
pub async fn simulator_connect_input(
    generation: u64,
    simulators: State<'_, Simulators>,
) -> Result<bool, String> {
    let (session, cancel) = simulators
        .0
        .lock()
        .expect("simulator lock")
        .session(generation)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut round = 1;
        loop {
            match session.connect_input(&cancel) {
                Ok(()) => return Ok(true),
                Err(simulator::Error::InputUnavailable) => return Ok(false),
                Err(error @ simulator::Error::Canceled) => return Err(error),
                Err(error) if round < CONNECT_ROUNDS => {
                    tracing::warn!(%error, round, "the simulator's input is not up yet");
                    round += 1;
                }
                Err(error) => return Err(error),
            }
        }
    })
    .await
    .map_err(text)?
    .map_err(text)
}

#[tauri::command]
pub fn simulator_close(slot: Option<Slot>, simulators: State<'_, Simulators>) {
    let mut shown = simulators.0.lock().expect("simulator lock");
    match slot {
        Some(slot) => {
            let (_, _, displaced) = shown.end_slot(slot);
            close_in_background(displaced);
        }
        None => {
            for displaced in shown.end_all() {
                close_in_background(displaced);
            }
        }
    }
}

/// Turns the shown device a quarter turn.
#[tauri::command]
pub async fn simulator_rotate(
    generation: u64,
    direction: RotationDirection,
    simulators: State<'_, Simulators>,
) -> Result<(), String> {
    rotate_shown(&simulators.0, generation, direction).await
}

/// What the pane's rotation asks of a session: `Session`, or a stand-in in tests.
trait Rotates: Send + Sync + 'static {
    fn rotate(&self, direction: RotationDirection, cancel: &Cancel) -> simulator::Result<()>;
}

impl Rotates for Session {
    fn rotate(&self, direction: RotationDirection, cancel: &Cancel) -> simulator::Result<()> {
        Session::rotate(self, direction, cancel)
    }
}

/// Turns the session of `generation` a quarter turn on a blocking thread, ended by the
/// session's cancel: a rotation (`devicectl` on iOS, which nothing else ends) ends when the pane
/// closes or shows another device.
async fn rotate_shown<S: Rotates>(
    shown: &Mutex<Shown<S>>,
    generation: u64,
    direction: RotationDirection,
) -> Result<(), String> {
    let (session, cancel) = shown.lock().expect("simulator lock").session(generation)?;
    tauri::async_runtime::spawn_blocking(move || session.rotate(direction, &cancel))
        .await
        .map_err(text)?
        .map_err(text)
}

/// Folds the shown foldable to `pose`, or to `angle` degrees, which wins, and returns the
/// screen it then shows.
#[tauri::command]
pub async fn simulator_fold(
    generation: u64,
    pose: Option<FoldPose>,
    angle: Option<f64>,
    simulators: State<'_, Simulators>,
) -> Result<Folded, String> {
    let angle = resolve_hinge_angle(pose, angle)?;
    let (session, cancel) = simulators
        .0
        .lock()
        .expect("simulator lock")
        .session(generation)?;
    tauri::async_runtime::spawn_blocking(move || {
        session.fold(angle, &cancel)?;
        Ok::<_, simulator::Error>(Folded {
            angle,
            screen: session.screen(),
        })
    })
    .await
    .map_err(text)?
    .map_err(text)
}

/// Saves the shown device's screen, at full resolution, as a JPEG on the Desktop (the home
/// folder where there is none) and returns its path. It asks nothing of the device's input, so
/// it also saves a screen that only shows (Xcode before 27).
#[tauri::command]
pub async fn simulator_save_screenshot(
    generation: u64,
    device_name: Option<String>,
    app: AppHandle,
    simulators: State<'_, Simulators>,
) -> Result<String, String> {
    let (session, cancel) = simulators
        .0
        .lock()
        .expect("simulator lock")
        .session(generation)?;
    let folder = app
        .path()
        .desktop_dir()
        .or_else(|_| app.path().home_dir())
        .map_err(|error| format!("no Desktop or home folder to save the screenshot in: {error}"))?;
    tauri::async_runtime::spawn_blocking(move || {
        let frame = session.capture_screen(&cancel).map_err(text)?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        save_screenshot(&folder, device_name.as_deref(), &stamp, &frame.jpeg)
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|error| format!("saving the screenshot in {}: {error}", folder.display()))
    })
    .await
    .map_err(text)?
}

/// Writes `jpeg` in `folder` as `Simulator-<device>-<stamp>.jpg`, the device's name kept to
/// letters, digits, `-` and `_`, numbering it rather than replacing a file of that name.
fn save_screenshot(
    folder: &Path,
    device_name: Option<&str>,
    stamp: &str,
    jpeg: &[u8],
) -> std::io::Result<PathBuf> {
    let device: String = device_name
        .unwrap_or("Simulator")
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let mut number = 0u32;
    loop {
        let name = if number == 0 {
            format!("Simulator-{device}-{stamp}.jpg")
        } else {
            format!("Simulator-{device}-{stamp}-{number}.jpg")
        };
        let path = folder.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(jpeg)?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
        }
    }
}

/// One input from the pane, in the device's points.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Input {
    Touch { phase: Phase, x: f64, y: f64 },
    Text { text: String },
    Key { key: Key },
    Button { button: Button },
}

#[tauri::command]
pub async fn simulator_input(
    generation: u64,
    input: Input,
    simulators: State<'_, Simulators>,
) -> Result<(), String> {
    let (session, cancel) = simulators
        .0
        .lock()
        .expect("simulator lock")
        .session(generation)?;
    // Off the window's lock, so opening or closing the pane never waits on an input; closing
    // cancels it.
    tauri::async_runtime::spawn_blocking(move || match input {
        Input::Touch { phase, x, y } => session.touch(phase, x, y, &cancel),
        Input::Text { text } => session.text(&text, &cancel),
        Input::Key { key } => session.key(key, &cancel),
        Input::Button { button } => session.button(button, &cancel),
    })
    .await
    .map_err(text)?
    .map_err(text)
}

#[cfg(test)]
#[path = "simulator_tests.rs"]
mod tests;
