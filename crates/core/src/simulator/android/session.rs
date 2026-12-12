//! A live Android Emulator session over `EmulatorController` gRPC: a scaled JPEG frame stream,
//! full-resolution snapshots, touches, hardware keyboard input, Android's navigation and volume
//! buttons (`Back`, `Home`, `Lock`, `VolumeUp`, `VolumeDown`), rotation, and a foldable's hinge.

use std::io::Cursor;
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use parking_lot::{Condvar, Mutex};
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

use super::grpc::{
    Client, EndpointInfo, IMG_FORMAT_PNG, IMG_FORMAT_RGB888, IMG_FORMAT_RGBA8888, Image,
    ImageFormat, KEY_EVENT_KEYPRESS, KeyboardEvent, PHYSICAL_MODEL_HINGE_ANGLE0,
    PHYSICAL_MODEL_ROTATION, Touch, TouchEvent,
};
use super::{
    Sdk, keyboard_from_config, pid_alive, press_key, resolve_running, resolve_running_with_sdk,
    screen_from_config,
};
use crate::simulator::{
    Button, Cancel, Error, Frame, Key, Phase, Result, RotationDirection, Screen, StreamOptions,
};

/// The pressure of a finger that is down (`Touch.pressure`); 0 lifts it.
const TOUCH_PRESSURE_DOWN: i32 = 1024;
const TOUCH_SLOT: i32 = 0;

/// The fewest and most frames a second a stream sends; `StreamOptions::fps` is clamped to
/// them.
/// Confirmed by the maintainer, Nov 30, 2026.
const MIN_FPS: u32 = 1;
const MAX_FPS: u32 = 60;

/// The lowest and highest JPEG quality a stream encodes at; `StreamOptions::quality` (0 to 1)
/// is scaled to them and clamped.
/// Confirmed by the maintainer, Nov 30, 2026.
const MIN_QUALITY: f32 = 1.0;
const MAX_QUALITY: f32 = 100.0;

/// The JPEG quality of a full-resolution snapshot, as the tool's screenshots take.
/// Confirmed by the maintainer, Nov 30, 2026.
const SNAPSHOT_QUALITY: u8 = 85;

/// The width of the one small screenshot an opening session probes the orientation with, when
/// the caller names no width.
const PROBE_WIDTH: u32 = 240;

/// The shortest side, in pixels, of a picture whose size is taken as the display's own: a
/// full-resolution screenshot's. A smaller one only says which way the display is turned.
const NATIVE_MIN_SIDE: u32 = 32;

/// How far a streamed frame's aspect ratio may stray from the screen's, either way round, before
/// the display is taken to have changed (a foldable switching between its cover and inner
/// displays) and its size is read again.
const ASPECT_TOLERANCE: f64 = 0.12;

/// The most characters one typed chunk carries: longer text is split into several, never cut,
/// so the emulator's input buffer is never overrun.
/// Confirmed by the maintainer, Nov 30, 2026.
const MAX_CHUNK: usize = 128;

/// Where a session presses Android's own keys: the SDK's `adb` and the emulator's serial.
#[derive(Debug, Clone)]
pub(crate) struct KeyTarget {
    pub sdk: Sdk,
    pub serial: String,
}

/// The verified process and AVD a session opened on, checked before a kept session is used
/// again, so a port reused after an AVD restart can never send actions to another emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionIdentity {
    pub udid: String,
    pub avd_name: String,
    pub pid: Option<u32>,
    pub port: u16,
    pub authenticated: bool,
}

/// The process-wide Tokio runtime of Android Emulator gRPC connections and frame streams.
/// Sharing one runtime means dropping a [`Session`] from any thread (an async Tokio worker
/// included) never drops a `tokio::runtime::Runtime` and cannot panic.
pub(crate) fn shared_runtime() -> Result<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<std::result::Result<tokio::runtime::Runtime, String>> =
        OnceLock::new();
    let result = RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            // Sizing: the frame streams and the calls of a few sessions at once.
            .worker_threads(2)
            .thread_name("android-sim-grpc")
            .enable_all()
            .build()
            .map_err(|error| format!("starting Android simulator runtime: {error}"))
    });
    result
        .as_ref()
        .map_err(|message| Error::Framework(message.clone()))
}

type Callback = Arc<dyn Fn(Frame) + Send + Sync>;

#[derive(Default)]
struct StreamState {
    latest: Option<Image>,
    callback: Option<Callback>,
    stopped: Option<Error>,
}

#[derive(Default)]
struct StreamShared {
    state: Mutex<StreamState>,
    changed: Condvar,
}

impl StreamShared {
    fn stop(&self, reason: Error) {
        let mut state = self.state.lock();
        if state.stopped.is_none() {
            if reason != Error::Canceled {
                tracing::warn!(%reason, "Android display stream stopped");
            }
            state.stopped = Some(reason);
            state.callback = None;
            state.latest = None;
            self.changed.notify_all();
        }
    }

    fn publish(&self, image: Image) -> bool {
        let mut state = self.state.lock();
        if state.stopped.is_some() {
            return false;
        }
        state.latest = Some(image);
        self.changed.notify_all();
        true
    }
}

struct ActiveStream {
    stop_tx: Option<oneshot::Sender<()>>,
    task: AbortHandle,
    encoder: JoinHandle<()>,
}

pub struct Session {
    runtime: &'static tokio::runtime::Runtime,
    client: Client,
    identity: Option<SessionIdentity>,
    /// Where Back, Home and Lock are pressed when keyboard input is off; none for a session
    /// opened on an endpoint alone.
    keys: Option<KeyTarget>,
    #[cfg(all(test, unix))]
    helper_override: Option<super::a11y::HelperTarget>,
    /// Whether the emulator takes keys over gRPC: its AVD's keyboard input is on
    /// (`hw.keyboard`), as it is unless its settings turn it off.
    keyboard: bool,
    options: StreamOptions,
    /// The native display in its current orientation, turned as frames or snapshots turn.
    screen: Arc<Mutex<Screen>>,
    shared: Arc<StreamShared>,
    /// Started on the first [`Session::subscribe`], so a tool's kept session never holds a
    /// `streamScreenshot` call it does not read.
    active_stream: Mutex<Option<ActiveStream>>,
    /// Where the finger is, in pixels, while one is down, so `close` or a canceled drag always
    /// lifts it.
    finger: Mutex<Option<(i32, i32)>>,
}

impl Session {
    pub fn open(udid: &str, options: StreamOptions, cancel: &Cancel) -> Result<Self> {
        cancel.check()?;
        let (running, sdk) = resolve_running_with_sdk(udid, cancel)?;
        let keys = KeyTarget {
            sdk,
            serial: running.serial.clone(),
        };
        let authenticated = running.endpoint.token.is_some() || running.endpoint.jwks_dir.is_some();
        let identity = SessionIdentity {
            udid: udid.to_owned(),
            avd_name: running.avd_name.clone(),
            pid: Some(running.pid),
            port: running.endpoint.port,
            authenticated,
        };
        Self::open_endpoint_with_identity(
            &running.endpoint,
            running.screen,
            running.keyboard,
            Some(identity),
            Some(keys),
            options,
            cancel,
        )
    }

    #[cfg(test)]
    pub(crate) fn open_endpoint(
        endpoint: &EndpointInfo,
        fallback_screen: Option<Screen>,
        options: StreamOptions,
        cancel: &Cancel,
    ) -> Result<Self> {
        Self::open_endpoint_with_identity(
            endpoint,
            fallback_screen,
            None,
            None,
            None,
            options,
            cancel,
        )
    }

    pub(crate) fn open_endpoint_with_identity(
        endpoint: &EndpointInfo,
        fallback_screen: Option<Screen>,
        fallback_keyboard: Option<bool>,
        identity: Option<SessionIdentity>,
        keys: Option<KeyTarget>,
        options: StreamOptions,
        cancel: &Cancel,
    ) -> Result<Self> {
        cancel.check()?;
        let runtime = shared_runtime()?;
        let client = runtime.block_on(Client::connect(endpoint, cancel))?;
        let status = runtime.block_on(client.get_status(cancel))?;
        if let Some(id) = &identity {
            verify_status_avd(&status, &id.avd_name)?;
        }
        // A default phone screen when neither the emulator nor the AVD config names one.
        let mut screen = screen_from_status(&status)
            .or(fallback_screen)
            .unwrap_or_else(|| Screen::from_pixels(1080, 2400, 2.625));
        // Read as the screen is: the running emulator's settings, then its AVD's config; on
        // when neither says, as the emulator's own default is.
        let keyboard = keyboard_from_status(&status)
            .or(fallback_keyboard)
            .unwrap_or(true);

        // One small screenshot finds the orientation, where a stream would run before anyone
        // subscribes.
        let (probe_w, probe_h) =
            stream_target_size(&screen, Some(options.max_width.unwrap_or(PROBE_WIDTH)));
        if let Ok(first) = runtime.block_on(client.get_screenshot(
            ImageFormat {
                format: IMG_FORMAT_RGB888,
                rotation: None,
                width: probe_w,
                height: probe_h,
                display: 0,
            },
            cancel,
        )) {
            let (w, h) = first.dimensions();
            if w > 0 && h > 0 && !first.image.is_empty() {
                apply_frame_orientation(&mut screen, &first);
            }
        } else {
            cancel.check()?;
        }

        Ok(Self {
            runtime,
            client,
            identity,
            keys,
            #[cfg(all(test, unix))]
            helper_override: None,
            keyboard,
            options,
            screen: Arc::new(Mutex::new(screen)),
            shared: Arc::new(StreamShared::default()),
            active_stream: Mutex::new(None),
            finger: Mutex::new(None),
        })
    }

    pub fn screen(&self) -> Screen {
        self.screen.lock().clone()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn set_helper_target_for_test(&mut self, target: super::a11y::HelperTarget) {
        self.helper_override = Some(target);
    }

    /// Queries the emulator's current framebuffer geometry without JPEG encoding so accessibility
    /// tree normalization, selector bounds, and directional swipes stay accurate immediately after
    /// portrait/landscape rotation or foldable display switches even when no screenshot stream is
    /// active and no `snapshot()` was requested in between.
    pub(crate) fn refresh_screen(&self, cancel: &Cancel) -> Result<Screen> {
        cancel.check()?;
        if let Ok(image) = self.runtime.block_on(self.client.get_screenshot(
            ImageFormat {
                format: IMG_FORMAT_RGB888,
                rotation: None,
                width: 0,
                height: 0,
                display: 0,
            },
            cancel,
        )) {
            let (width, height) = image.dimensions();
            if width > 0 && height > 0 && !image.image.is_empty() {
                let mut guard = self.screen.lock();
                if width.min(height) >= NATIVE_MIN_SIDE {
                    take_native_size(&mut guard, width, height);
                } else {
                    apply_frame_orientation(&mut guard, &image);
                }
                return Ok(guard.clone());
            }
        } else {
            cancel.check()?;
        }
        Ok(self.screen())
    }

    pub fn subscribe(&self, callback: Box<dyn Fn(Frame) + Send + Sync>) {
        let mut active = self.active_stream.lock();
        {
            let mut state = self.shared.state.lock();
            if state.stopped.is_some() {
                return;
            }
            state.callback = Some(callback.into());
            self.shared.changed.notify_all();
        }
        if active.is_some() {
            return;
        }
        let screen = self.screen();
        let (stream_width, stream_height) = stream_target_size(&screen, self.options.max_width);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let stream_handle = self.runtime.spawn(run_frame_stream(
            self.client.clone(),
            Arc::clone(&self.shared),
            Arc::clone(&self.screen),
            stream_width,
            stream_height,
            stop_rx,
        ));
        let abort_handle = stream_handle.abort_handle();

        let delivery_shared = Arc::clone(&self.shared);
        let quality = jpeg_quality(self.options.quality);
        let interval = frame_interval(self.options.fps);
        match thread::Builder::new()
            .name("android-sim-jpeg".into())
            .spawn(move || encode_loop(&delivery_shared, quality, interval))
        {
            Ok(encoder) => {
                *active = Some(ActiveStream {
                    stop_tx: Some(stop_tx),
                    task: abort_handle,
                    encoder,
                });
            }
            Err(error) => {
                let _ = stop_tx.send(());
                abort_handle.abort();
                self.shared.stop(Error::Framework(format!(
                    "starting Android JPEG encoder thread: {error}"
                )));
            }
        }
    }

    pub fn snapshot(&self, cancel: &Cancel) -> Result<Frame> {
        self.ensure_live(cancel)?;
        let image = self.runtime.block_on(self.client.get_screenshot(
            ImageFormat {
                format: IMG_FORMAT_RGB888,
                rotation: None,
                width: 0,
                height: 0,
                display: 0,
            },
            cancel,
        ))?;
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 || image.image.is_empty() {
            return Err(Error::Device(
                "Android emulator display is inactive and returned an empty frame".into(),
            ));
        }
        if width.min(height) >= NATIVE_MIN_SIDE {
            // A full-resolution screenshot has the display's own size, also after a foldable
            // switched displays in another session.
            take_native_size(&mut self.screen.lock(), width, height);
        } else {
            apply_frame_orientation(&mut self.screen.lock(), &image);
        }
        encode_image(&image, SNAPSHOT_QUALITY)
    }

    pub fn connect_input(&self, cancel: &Cancel) -> Result<()> {
        self.check_input(cancel)
    }

    pub fn check_input(&self, cancel: &Cancel) -> Result<()> {
        self.check_stopped()?;
        cancel.check()?;
        if let Some(id) = &self.identity
            && let Some(pid) = id.pid
        {
            if !pid_alive(pid) {
                let err = Error::Device(format!("Android emulator {} (pid {pid}) exited", id.udid));
                self.shared.stop(err.clone());
                return Err(err);
            }
            let current = resolve_running(&id.udid, cancel)?;
            if current.pid != pid || current.endpoint.port != id.port {
                let err = Error::Device(format!(
                    "Android emulator {} restarted on a new process or port",
                    id.udid
                ));
                self.shared.stop(err.clone());
                return Err(err);
            }
        }
        let status = self.runtime.block_on(self.client.get_status(cancel))?;
        if let Some(id) = &self.identity
            && let Err(err) = verify_status_avd(&status, &id.avd_name)
        {
            self.shared.stop(err.clone());
            return Err(err);
        }
        if !status.booted {
            return Err(Error::Device(
                "Android emulator has not finished booting yet".into(),
            ));
        }
        Ok(())
    }

    fn check_stopped(&self) -> Result<()> {
        if let Some(error) = self.shared.state.lock().stopped.as_ref() {
            return Err(error.clone());
        }
        Ok(())
    }

    /// Guards every input and snapshot, the pane's (`simulator_input`) included, so a
    /// disconnected stream, an exited emulator, or another AVD on a reused unauthenticated port
    /// is refused before any input reaches the gRPC channel.
    fn ensure_live(&self, cancel: &Cancel) -> Result<()> {
        cancel.check()?;
        self.check_stopped()?;
        if let Some(id) = &self.identity {
            if let Some(pid) = id.pid
                && !pid_alive(pid)
            {
                let err = Error::Device(format!("Android emulator {} (pid {pid}) exited", id.udid));
                self.shared.stop(err.clone());
                return Err(err);
            }
            // Without a token or JWK of its own, the endpoint must still serve the same AVD, so
            // a reused port cannot send the pane's clicks or text to another emulator.
            if !id.authenticated {
                let status = self.runtime.block_on(self.client.get_status(cancel))?;
                if let Err(err) = verify_status_avd(&status, &id.avd_name) {
                    self.shared.stop(err.clone());
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    pub fn close(&self) {
        if let Some(active) = self.active_stream.lock().as_mut() {
            if let Some(stop) = active.stop_tx.take() {
                let _ = stop.send(());
            }
            active.task.abort();
        }
        self.shared.stop(Error::Canceled);
        if let Some((x, y)) = self.finger.lock().take() {
            // Lifted on the shared runtime, so `close` never calls `block_on` and never panics
            // on an async Tokio worker.
            let client = self.client.clone();
            let event = touch_event(x, y, 0);
            self.runtime.spawn(async move {
                let _ = client.send_touch(event, &Cancel::default()).await;
            });
        }
    }

    pub fn touch(&self, phase: Phase, x: f64, y: f64, cancel: &Cancel) -> Result<()> {
        self.ensure_live(cancel)?;
        let screen = self.screen();
        let (px, py) = points_to_pixels(&screen, x, y);
        let mut finger = self.finger.lock();
        let was_down = finger.is_some();
        *finger = (phase != Phase::Up).then_some((px, py));
        let pressure = match phase {
            Phase::Down | Phase::Move => TOUCH_PRESSURE_DOWN,
            Phase::Up => 0,
        };
        let sent = self.send_touch_raw(px, py, pressure, cancel);
        if sent.is_err() {
            // The gesture is lost: a finger that may be down is lifted where it was.
            if was_down || phase != Phase::Up {
                let _ = self.send_touch_raw(px, py, 0, &Cancel::default());
            }
            *finger = None;
        }
        sent
    }

    pub fn text(&self, text: &str, cancel: &Cancel) -> Result<()> {
        self.text_with_outcome(text, cancel).map(|_| ())
    }

    pub(crate) fn text_with_outcome(
        &self,
        text: &str,
        cancel: &Cancel,
    ) -> Result<Option<super::a11y::PasteOutcome>> {
        self.ensure_live(cancel)?;
        if self.keyboard && validate_android_text(text).is_ok() {
            for chunk in text_chunks(text) {
                self.ensure_live(cancel)?;
                let (key, text) = match chunk {
                    TextChunk::Key(key) => (key.to_owned(), String::new()),
                    TextChunk::Text(slice) => (String::new(), slice.to_owned()),
                };
                self.runtime.block_on(self.client.send_key(
                    KeyboardEvent {
                        code_type: 0,
                        event_type: KEY_EVENT_KEYPRESS,
                        key_code: 0,
                        key,
                        text,
                    },
                    cancel,
                ))?;
            }
            return Ok(None);
        }
        if let Some(target) = self.helper_target()? {
            let outcome = super::a11y::paste_text_ephemeral(&target, text, cancel)?;
            return Ok(Some(outcome));
        }
        self.check_keyboard()?;
        validate_android_text(text)?;
        Ok(None)
    }

    pub(crate) fn helper_target(&self) -> Result<Option<super::a11y::HelperTarget>> {
        #[cfg(all(test, unix))]
        if let Some(ref target) = self.helper_override {
            return Ok(Some(target.clone()));
        }
        let (Some(id), Some(keys)) = (&self.identity, &self.keys) else {
            return Ok(None);
        };
        Ok(Some(super::a11y::HelperTarget::with_sdk_and_serial(
            &id.udid,
            &keys.serial,
            id.pid,
            Some(keys.sdk.clone()),
        )?))
    }

    pub(crate) fn verify_interaction_hash(
        &self,
        expected_hash: &str,
        cancel: &Cancel,
    ) -> Result<()> {
        self.ensure_live(cancel)?;
        let screen = self.refresh_screen(cancel)?;
        self.verify_interaction_hash_with_screen(&screen, expected_hash, cancel)
    }

    pub(crate) fn verify_interaction_hash_with_screen(
        &self,
        screen: &Screen,
        expected_hash: &str,
        cancel: &Cancel,
    ) -> Result<()> {
        self.ensure_live(cancel)?;
        let target = self.helper_target()?.ok_or_else(|| {
            Error::Device(
                "this Android session has no ADB target for interactionHash verification".into(),
            )
        })?;
        super::a11y::verify_interaction_hash_with_target(&target, screen, expected_hash, cancel)
    }

    #[cfg(test)]
    pub(crate) fn inspect_tree(
        &self,
        interactive_only: bool,
        diff: bool,
        query: Option<&str>,
        cancel: &Cancel,
    ) -> Result<super::a11y_tree::NormalizedSnapshot> {
        self.inspect_tree_for_caller("", interactive_only, diff, query, cancel)
    }

    pub(crate) fn inspect_tree_for_caller(
        &self,
        caller: &str,
        interactive_only: bool,
        diff: bool,
        query: Option<&str>,
        cancel: &Cancel,
    ) -> Result<super::a11y_tree::NormalizedSnapshot> {
        self.ensure_live(cancel)?;
        let screen = self.refresh_screen(cancel)?;
        let target = self.helper_target()?.ok_or_else(|| {
            Error::Device("this Android session has no ADB target for accessibility inspect".into())
        })?;
        super::a11y::inspect_with_target_for_caller(
            &target,
            &screen,
            caller,
            interactive_only,
            diff,
            query,
            cancel,
        )
    }

    pub(crate) fn resolve_selector_element(
        &self,
        selector: &super::a11y_tree::SelectorQuery<'_>,
        perform_click: bool,
        cancel: &Cancel,
    ) -> Result<(super::a11y_tree::ElementSummary, bool)> {
        self.ensure_live(cancel)?;
        let screen = self.refresh_screen(cancel)?;
        self.resolve_selector_element_with_screen(&screen, selector, perform_click, cancel)
    }

    pub(crate) fn resolve_selector_element_with_screen(
        &self,
        screen: &Screen,
        selector: &super::a11y_tree::SelectorQuery<'_>,
        perform_click: bool,
        cancel: &Cancel,
    ) -> Result<(super::a11y_tree::ElementSummary, bool)> {
        self.ensure_live(cancel)?;
        let target = self.helper_target()?.ok_or_else(|| {
            Error::Device(
                "this Android session has no ADB target for accessibility selectors".into(),
            )
        })?;
        super::a11y::resolve_and_optionally_click(&target, screen, selector, perform_click, cancel)
    }

    pub(crate) fn paste_with_selector(
        &self,
        text: &str,
        clear: bool,
        selector: Option<&super::a11y_tree::SelectorQuery<'_>>,
        cancel: &Cancel,
    ) -> Result<(
        Option<super::a11y_tree::ElementSummary>,
        super::a11y::PasteOutcome,
    )> {
        self.ensure_live(cancel)?;
        let screen = self.refresh_screen(cancel)?;
        let target = self.helper_target()?.ok_or_else(|| {
            Error::Device("this Android session has no ADB target for clipboard paste".into())
        })?;
        super::a11y::paste_text_with_target(&target, &screen, text, clear, selector, cancel)
    }

    pub fn key(&self, key: Key, cancel: &Cancel) -> Result<()> {
        self.ensure_live(cancel)?;
        self.check_keyboard()?;
        self.press_named(w3c_key(key), cancel)
    }

    /// Presses Back, Home, Lock or a volume button: over gRPC while the AVD's keyboard input is
    /// on, else through Android's own key events (`press_key`), since the emulator then drops
    /// every gRPC key.
    pub fn button(&self, button: Button, cancel: &Cancel) -> Result<()> {
        self.ensure_live(cancel)?;
        if self.keyboard {
            return self.press_named(w3c_button(button), cancel);
        }
        let Some(keys) = &self.keys else {
            return Err(Error::Device(
                "this Android session has no adb to press its buttons with".into(),
            ));
        };
        press_key(&keys.sdk, &keys.serial, android_keycode(button), cancel)
    }

    /// Refuses typing at once on an AVD whose keyboard input is off, where the emulator would
    /// drop every key without a word.
    fn check_keyboard(&self) -> Result<()> {
        if self.keyboard {
            return Ok(());
        }
        let avd = self
            .identity
            .as_ref()
            .map_or("this AVD", |id| id.avd_name.as_str());
        Err(Error::Device(format!(
            "Android emulator {avd} has keyboard input off (hw.keyboard=no in its config.ini), \
             so it drops typed keys; set hw.keyboard=yes there (Android Studio: Device Manager, \
             Edit, Enable keyboard input) and restart the emulator"
        )))
    }

    fn press_named(&self, key: &str, cancel: &Cancel) -> Result<()> {
        self.runtime.block_on(self.client.send_key(
            KeyboardEvent {
                code_type: 0,
                event_type: KEY_EVENT_KEYPRESS,
                key_code: 0,
                key: key.to_owned(),
                text: String::new(),
            },
            cancel,
        ))
    }

    /// Turns the device a quarter turn, through the emulator's rotation sensor: from the turn
    /// it has now, or upright when the emulator cannot say.
    pub fn rotate(&self, direction: RotationDirection, cancel: &Cancel) -> Result<()> {
        self.ensure_live(cancel)?;
        let current = self
            .runtime
            .block_on(
                self.client
                    .get_physical_model(PHYSICAL_MODEL_ROTATION, cancel),
            )?
            .and_then(|model| model.value)
            .map(|value| value.data)
            .unwrap_or_default();
        let current_z = current.get(2).copied().unwrap_or(0.0);
        self.runtime.block_on(self.client.set_physical_model(
            PHYSICAL_MODEL_ROTATION,
            vec![0.0, 0.0, next_android_rotation_z(current_z, direction)],
            cancel,
        ))?;
        let _ = self.refresh_screen(cancel)?;
        Ok(())
    }

    /// Opens a foldable's hinge to `angle` degrees, then reads the display's size again: a
    /// foldable can switch between displays of different sizes.
    pub fn fold(&self, angle: f64, cancel: &Cancel) -> Result<()> {
        self.ensure_live(cancel)?;
        self.runtime.block_on(self.client.set_physical_model(
            PHYSICAL_MODEL_HINGE_ANGLE0,
            vec![angle as f32],
            cancel,
        ))?;
        if let Some((width, height)) = self.runtime.block_on(native_size(&self.client, cancel)) {
            take_native_size(&mut self.screen.lock(), width, height);
        }
        Ok(())
    }

    fn send_touch_raw(&self, x: i32, y: i32, pressure: i32, cancel: &Cancel) -> Result<()> {
        self.runtime
            .block_on(self.client.send_touch(touch_event(x, y, pressure), cancel))
    }
}

/// The display's own size, from a full-resolution screenshot; `None` when it cannot be read.
async fn native_size(client: &Client, cancel: &Cancel) -> Option<(u32, u32)> {
    let image = client
        .get_screenshot(
            ImageFormat {
                format: IMG_FORMAT_RGB888,
                rotation: None,
                width: 0,
                height: 0,
                display: 0,
            },
            cancel,
        )
        .await
        .ok()?;
    let (width, height) = image.dimensions();
    (width > 0 && height > 0 && !image.image.is_empty()).then_some((width, height))
}

/// Takes `width` by `height` pixels as the display's own size, keeping its scale.
fn take_native_size(screen: &mut Screen, width: u32, height: u32) {
    if (screen.width_px, screen.height_px) != (width, height) {
        *screen = Screen::from_pixels(width, height, screen.scale);
    }
}

fn touch_event(x: i32, y: i32, pressure: i32) -> TouchEvent {
    TouchEvent {
        touches: vec![Touch {
            x,
            y,
            identifier: TOUCH_SLOT,
            pressure,
            touch_major: 0,
            touch_minor: 0,
            expiration: 0,
            orientation: 0,
        }],
        display: 0,
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
        // A frame callback that drops the last hold on the session runs on the encoder thread,
        // which must not join itself.
        if let Some(active) = self.active_stream.get_mut().take()
            && active.encoder.thread().id() != thread::current().id()
        {
            let _ = active.encoder.join();
        }
    }
}

// Session is Send + Sync through its Mutex and Arc fields; this keeps it that way.
const _: fn() = || {
    fn assert<T: Send + Sync>() {}
    assert::<Session>();
};

/// The JPEG quality a stream with `quality` (0 to 1) encodes at.
pub(crate) fn jpeg_quality(quality: f32) -> u8 {
    (quality.clamp(0.0, 1.0) * 100.0)
        .round()
        .clamp(MIN_QUALITY, MAX_QUALITY) as u8
}

/// The least time between two frames a stream at `fps` sends.
pub(crate) fn frame_interval(fps: u32) -> Duration {
    Duration::from_secs_f64(1.0 / f64::from(fps.clamp(MIN_FPS, MAX_FPS)))
}

async fn run_frame_stream(
    client: Client,
    shared: Arc<StreamShared>,
    screen: Arc<Mutex<Screen>>,
    width: u32,
    height: u32,
    mut stop_rx: oneshot::Receiver<()>,
) {
    let stream = tokio::select! {
        _ = &mut stop_rx => return,
        opened = client.stream_screenshot(ImageFormat {
            format: IMG_FORMAT_RGB888,
            rotation: None,
            width,
            height,
            display: 0,
        }) => match opened {
            Ok(stream) => stream,
            Err(error) => {
                shared.stop(error);
                return;
            }
        }
    };
    tokio::pin!(stream);
    let mut last_frame_size: Option<(u32, u32)> = None;
    loop {
        tokio::select! {
            _ = &mut stop_rx => break,
            next = stream.next() => match next {
                Some(Ok(image)) => {
                    let (w, h) = image.dimensions();
                    if w == 0 || h == 0 || image.image.is_empty() {
                        continue;
                    }
                    let resized = last_frame_size
                        .is_some_and(|(pw, ph)| (pw, ph) != (w, h) && (ph, pw) != (w, h));
                    let reshaped = {
                        let screen = screen.lock();
                        w.min(h) >= NATIVE_MIN_SIDE
                            && screen.width_px > 0
                            && screen.height_px > 0
                            && !aspect_matches(w, h, screen.width_px, screen.height_px)
                            && !aspect_matches(w, h, screen.height_px, screen.width_px)
                    };
                    last_frame_size = Some((w, h));
                    if resized || reshaped {
                        // The display changed, not only turned: a foldable (folded here or
                        // elsewhere) switched between displays of different sizes. Its own size
                        // is read again, so the screen and touches stay exact.
                        if let Some((width, height)) =
                            native_size(&client, &Cancel::default()).await
                        {
                            take_native_size(&mut screen.lock(), width, height);
                        }
                    } else {
                        apply_frame_orientation(&mut screen.lock(), &image);
                    }
                    if !shared.publish(image) {
                        break;
                    }
                }
                Some(Err(status)) => {
                    shared.stop(Error::Device(format!(
                        "Android emulator frame stream ended ({}): {}",
                        status.code(),
                        status.message()
                    )));
                    break;
                }
                None => {
                    shared.stop(Error::Device("Android emulator frame stream closed".into()));
                    break;
                }
            }
        }
    }
}

fn encode_loop(shared: &StreamShared, quality: u8, interval: Duration) {
    let mut next_tick = Instant::now();
    loop {
        let (image, callback) = {
            let mut state = shared.state.lock();
            loop {
                if state.stopped.is_some() {
                    return;
                }
                if let (Some(_), Some(callback)) = (&state.latest, &state.callback) {
                    if Instant::now() < next_tick {
                        shared.changed.wait_until(&mut state, next_tick);
                        continue;
                    }
                    let callback = Arc::clone(callback);
                    let Some(image) = state.latest.take() else {
                        continue;
                    };
                    break (image, callback);
                }
                shared.changed.wait(&mut state);
            }
        };
        next_tick = Instant::now() + interval;
        match encode_image(&image, quality) {
            Ok(frame) => {
                if shared.state.lock().stopped.is_some() {
                    return;
                }
                callback(frame);
            }
            Err(error) => {
                tracing::warn!(%error, "encoding Android emulator frame failed");
            }
        }
    }
}

pub(crate) fn encode_image(image: &Image, quality: u8) -> Result<Frame> {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Err(Error::Device(
            "Android emulator returned a 0x0 frame".into(),
        ));
    }
    let pixels = |channels: usize| {
        (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(channels))
            .ok_or_else(|| Error::Framework("Android frame dimensions overflow".into()))
    };
    let mut jpeg = Vec::new();
    match image.pixel_format() {
        IMG_FORMAT_RGB888 => {
            let expected = pixels(3)?;
            if image.image.len() != expected {
                return Err(Error::Framework(format!(
                    "Android RGB888 frame size mismatch: got {}, expected {expected}",
                    image.image.len()
                )));
            }
            JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode(&image.image, width, height, ExtendedColorType::Rgb8)
                .map_err(|error| {
                    Error::Framework(format!("encoding Android RGB888 frame: {error}"))
                })?;
        }
        IMG_FORMAT_RGBA8888 => {
            let expected = pixels(4)?;
            if image.image.len() != expected {
                return Err(Error::Framework(format!(
                    "Android RGBA8888 frame size mismatch: got {}, expected {expected}",
                    image.image.len()
                )));
            }
            let mut rgb = Vec::with_capacity(pixels(3)?);
            for rgba in image.image.chunks_exact(4) {
                rgb.extend_from_slice(&rgba[..3]);
            }
            JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode(&rgb, width, height, ExtendedColorType::Rgb8)
                .map_err(|error| {
                    Error::Framework(format!("encoding Android RGBA8888 frame: {error}"))
                })?;
        }
        IMG_FORMAT_PNG => {
            let decoded =
                image::ImageReader::with_format(Cursor::new(&image.image), image::ImageFormat::Png)
                    .decode()
                    .map_err(|error| {
                        Error::Framework(format!("decoding Android PNG frame: {error}"))
                    })?;
            let rgb = decoded.to_rgb8();
            JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    ExtendedColorType::Rgb8,
                )
                .map_err(|error| {
                    Error::Framework(format!("encoding Android PNG frame: {error}"))
                })?;
            return Ok(Frame {
                jpeg,
                width: rgb.width(),
                height: rgb.height(),
            });
        }
        other => {
            return Err(Error::Framework(format!(
                "unsupported Android image format {other}"
            )));
        }
    }
    Ok(Frame {
        jpeg,
        width,
        height,
    })
}

pub(crate) fn stream_target_size(screen: &Screen, max_width: Option<u32>) -> (u32, u32) {
    let Some(limit) = max_width.filter(|&limit| limit > 0) else {
        return (0, 0);
    };
    if screen.width_px <= limit {
        return (screen.width_px, screen.height_px);
    }
    let scale = f64::from(limit) / f64::from(screen.width_px);
    let height = ((f64::from(screen.height_px) * scale).round() as u32).max(2);
    (limit, height)
}

pub(crate) fn points_to_pixels(screen: &Screen, x_pt: f64, y_pt: f64) -> (i32, i32) {
    let max_x = f64::from(screen.width_px.saturating_sub(1));
    let max_y = f64::from(screen.height_px.saturating_sub(1));
    let px = (x_pt * screen.scale).round().clamp(0.0, max_x) as i32;
    let py = (y_pt * screen.scale).round().clamp(0.0, max_y) as i32;
    (px, py)
}

pub(crate) fn w3c_key(key: Key) -> &'static str {
    match key {
        Key::Return => "Enter",
        Key::Delete => "Backspace",
        Key::Escape => "Escape",
        Key::Tab => "Tab",
        Key::Left => "ArrowLeft",
        Key::Right => "ArrowRight",
        Key::Up => "ArrowUp",
        Key::Down => "ArrowDown",
    }
}

pub(crate) fn w3c_button(button: Button) -> &'static str {
    match button {
        Button::Home => "GoHome",
        Button::Lock => "Power",
        Button::Back => "GoBack",
        Button::VolumeUp => "AudioVolumeUp",
        Button::VolumeDown => "AudioVolumeDown",
    }
}

/// The Android key a button presses through adb (`KeyEvent.KEYCODE_…`).
pub(crate) fn android_keycode(button: Button) -> &'static str {
    match button {
        Button::Home => "KEYCODE_HOME",
        Button::Lock => "KEYCODE_POWER",
        Button::Back => "KEYCODE_BACK",
        Button::VolumeUp => "KEYCODE_VOLUME_UP",
        Button::VolumeDown => "KEYCODE_VOLUME_DOWN",
    }
}

/// The emulator's rotation about z, in degrees (0, 90, 180 or -90), a quarter turn on from
/// `current_z` (snapped to the nearest quarter): `Right` clockwise, `Left` counter-clockwise.
pub(crate) fn next_android_rotation_z(current_z: f32, direction: RotationDirection) -> f32 {
    let snapped = ((current_z / 90.0).round() as i32).rem_euclid(4);
    let turn = match direction {
        RotationDirection::Right => 1,
        RotationDirection::Left => 3,
    };
    match (snapped + turn) % 4 {
        0 => 0.0,
        1 => 90.0,
        2 => 180.0,
        _ => -90.0,
    }
}

/// Whether a `w1` by `h1` picture has, within `ASPECT_TOLERANCE`, the aspect of `w2` by `h2`.
fn aspect_matches(w1: u32, h1: u32, w2: u32, h2: u32) -> bool {
    if w1 == 0 || h1 == 0 || w2 == 0 || h2 == 0 {
        return true;
    }
    let a1 = f64::from(w1) / f64::from(h1);
    let a2 = f64::from(w2) / f64::from(h2);
    (a1 - a2).abs() / a2 <= ASPECT_TOLERANCE
}

fn validate_android_text(text: &str) -> Result<()> {
    for (offset, ch) in text.chars().enumerate() {
        if !((' '..='~').contains(&ch) || ch == '\n' || ch == '\t') {
            return Err(Error::Input(format!(
                "character {ch:?} at offset {offset} cannot be typed on the US keyboard"
            )));
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TextChunk<'a> {
    Text(&'a str),
    Key(&'static str),
}

/// `text` as the events that type it: runs of at most `MAX_CHUNK` characters, and newline and
/// tab as the Enter and Tab keys.
pub(crate) fn text_chunks(text: &str) -> Vec<TextChunk<'_>> {
    let mut chunks = Vec::new();
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        let special = match ch {
            '\n' => Some("Enter"),
            '\t' => Some("Tab"),
            _ => None,
        };
        if let Some(key) = special {
            if start < index {
                push_bounded_text(&mut chunks, &text[start..index]);
            }
            chunks.push(TextChunk::Key(key));
            start = index + ch.len_utf8();
        }
    }
    if start < text.len() {
        push_bounded_text(&mut chunks, &text[start..]);
    }
    chunks
}

/// Splits `slice` into runs of at most `MAX_CHUNK` characters, each ending on a character's
/// boundary, so nothing is dropped.
fn push_bounded_text<'a>(out: &mut Vec<TextChunk<'a>>, mut slice: &'a str) {
    while !slice.is_empty() {
        let split = slice
            .char_indices()
            .nth(MAX_CHUNK)
            .map_or(slice.len(), |(index, _)| index);
        let (head, rest) = slice.split_at(split);
        out.push(TextChunk::Text(head));
        slice = rest;
    }
}

fn verify_status_avd(status: &super::grpc::EmulatorStatus, expected_avd: &str) -> Result<()> {
    let Some(entries) = status.hardware_config.as_ref() else {
        return Ok(());
    };
    for key in ["AvdId", "avd.id", "avd.name"] {
        if let Some(entry) = entries.entry.iter().find(|entry| entry.key == key)
            && !entry.value.is_empty()
            && entry.value != expected_avd
        {
            return Err(Error::Device(format!(
                "Android emulator endpoint now serves AVD {:?} instead of {expected_avd:?}",
                entry.value
            )));
        }
    }
    Ok(())
}

fn keyboard_from_status(status: &super::grpc::EmulatorStatus) -> Option<bool> {
    let entries = status.hardware_config.as_ref()?;
    let map = entries
        .entry
        .iter()
        .map(|entry| (entry.key.as_str(), entry.value.as_str()))
        .collect();
    keyboard_from_config(&map)
}

fn screen_from_status(status: &super::grpc::EmulatorStatus) -> Option<Screen> {
    let entries = status.hardware_config.as_ref()?;
    let map = entries
        .entry
        .iter()
        .map(|entry| (entry.key.as_str(), entry.value.as_str()))
        .collect();
    screen_from_config(&map)
}

pub(crate) fn apply_frame_orientation(screen: &mut Screen, image: &Image) {
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 || w == h {
        return;
    }
    let frame_landscape = w > h;
    let screen_landscape = screen.width_px > screen.height_px;
    if frame_landscape != screen_landscape {
        *screen = Screen::from_pixels(screen.height_px, screen.width_px, screen.scale);
    }
}
