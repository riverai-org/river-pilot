//! The display an iOS session shows and the screen it maps touches on, as the device turns or a
//! foldable (iPhone Duo) switches between its cover and inner displays; and the fold last set on
//! each foldable, shared by the processes that drive it. Kept apart from the macOS code so it is
//! tested everywhere.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::{Frame, Screen, canonical_udid};

pub(crate) type FrameCallback = Arc<dyn Fn(Frame) + Send + Sync>;
pub(crate) type NativeSizeReader = Arc<dyn Fn() -> Option<(u32, u32)> + Send + Sync>;

/// Which of a device's displays a session shows: a foldable's cover or inner display. A device
/// that does not fold has only its main display, the `Cover`; so has a foldable's device type,
/// whose main screen is its cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FoldDisplay {
    Cover,
    Inner,
}

/// The display a fold to `angle` degrees shows: the cover while the device is all but closed.
pub(crate) fn display_for(angle: f64) -> FoldDisplay {
    if angle <= COVER_MAX_ANGLE {
        FoldDisplay::Cover
    } else {
        FoldDisplay::Inner
    }
}

/// The widest hinge angle, in degrees, at which a foldable still shows its cover display
/// (matches iPhone Duo SpringBoard's `closed: 0.00→0.20` threshold: 20% of 180° = 36°).
const COVER_MAX_ANGLE: f64 = 36.0;

/// What a session reads of one of a device's display ports (`-[SimDevice io].ioPorts`) to pick
/// the one it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DisplayPort {
    /// CoreSimulator's `displayClass`: 0 for a display built into the device, else a slot for
    /// an external display. On iPhone Duo (Xcode 27.2) the cover and the inner display are both
    /// class 0, and its class-1 ports are external slots with no framebuffer.
    pub class: u16,
    /// Its framebuffer's size in pixels, else the port's default size.
    pub size: Option<(u32, u32)>,
    /// Whether it has a framebuffer now.
    pub surface: bool,
    /// Its `powerState`, where it says one.
    pub power: Option<i32>,
}

impl DisplayPort {
    fn built_in(&self) -> bool {
        self.class == 0
    }
}

/// The index in `ports` of the port that shows `which` display of a device whose main screen,
/// from its device type, is `main` pixels.
///
/// - The cover (a device's main display) is the built-in port of the main screen's size, else
///   the first built-in port, else the first port with a framebuffer.
/// - A foldable's inner display is the other built-in port, else an external port with a
///   framebuffer (a foldable that lists its inner display apart from its built-in one).
///
/// A built-in port is taken before its framebuffer arrives, as it starts; an external slot
/// without one never shows anything, so it is never taken.
pub(crate) fn pick_port(
    ports: &[DisplayPort],
    which: FoldDisplay,
    main: Option<(u32, u32)>,
) -> Option<usize> {
    let main_sized = |port: &DisplayPort| {
        main.zip(port.size).is_some_and(|((width, height), size)| {
            size == (width, height) || size == (height, width)
        })
    };
    let cover = ports
        .iter()
        .position(|port| port.built_in() && main_sized(port))
        .or_else(|| ports.iter().position(DisplayPort::built_in))
        .or_else(|| ports.iter().position(|port| port.surface));
    match which {
        FoldDisplay::Cover => cover,
        FoldDisplay::Inner => {
            let other = |index: &usize| Some(*index) != cover;
            (0..ports.len())
                .filter(other)
                .find(|&index| ports[index].built_in())
                .or_else(|| {
                    (0..ports.len())
                        .filter(other)
                        .find(|&index| ports[index].surface)
                })
        }
    }
}

/// The display a session opened to show `wanted` shows, and the index of its port: the cover
/// where `wanted` has no port (an inner display not there yet), so the session says it shows the
/// cover, and a later look at the fold switches it to the inner display once it is there.
pub(crate) fn display_to_open(
    ports: &[DisplayPort],
    wanted: FoldDisplay,
    main: Option<(u32, u32)>,
) -> Option<(FoldDisplay, usize)> {
    pick_port(ports, wanted, main)
        .map(|index| (wanted, index))
        .or_else(|| {
            pick_port(ports, FoldDisplay::Cover, main).map(|index| (FoldDisplay::Cover, index))
        })
}

/// Which display of a foldable is on, from its two ports' `powerState`: `None` when they say the
/// same, or either says nothing, or it has no inner display. On Xcode 27.2 every port of iPhone
/// Duo says it is on, so this never tells them apart there.
pub(crate) fn powered_display(
    ports: &[DisplayPort],
    main: Option<(u32, u32)>,
) -> Option<FoldDisplay> {
    let cover = ports[pick_port(ports, FoldDisplay::Cover, main)?].power?;
    let inner = ports[pick_port(ports, FoldDisplay::Inner, main)?].power?;
    match inner.cmp(&cover) {
        std::cmp::Ordering::Greater => Some(FoldDisplay::Inner),
        std::cmp::Ordering::Less => Some(FoldDisplay::Cover),
        std::cmp::Ordering::Equal => None,
    }
}

struct ScreenState {
    screen: Screen,
    /// The stream generation the screen belongs to; frames of an older stream are ignored.
    generation: u64,
    /// Set after opening, or switching to, a display whose framebuffer had not arrived yet:
    /// the screen still holds the other display's size until that display's size is seen.
    needs_native_refresh: bool,
}

/// The session's screen as its display turns and as a foldable switches displays, including a
/// display whose framebuffer arrives after its stream started.
pub(crate) struct ScreenMetrics {
    state: Mutex<ScreenState>,
}

impl ScreenMetrics {
    pub(crate) fn new(screen: Screen, needs_native_refresh: bool) -> Self {
        Self {
            state: Mutex::new(ScreenState {
                screen,
                generation: 1,
                needs_native_refresh,
            }),
        }
    }

    pub(crate) fn get(&self) -> Screen {
        self.state.lock().screen.clone()
    }

    pub(crate) fn needs_native_refresh(&self) -> bool {
        self.state.lock().needs_native_refresh
    }

    /// Moves to the stream of `generation` after a display switch: its screen at once when its
    /// framebuffer's `native_size` is known, else once a frame or snapshot shows it.
    pub(crate) fn on_display_switch(&self, generation: u64, native_size: Option<(u32, u32)>) {
        let mut state = self.state.lock();
        state.generation = generation;
        if let Some((width, height)) = native_size.filter(|&(w, h)| w > 0 && h > 0) {
            state.screen = resized(&state.screen, width, height);
            state.needs_native_refresh = false;
        } else {
            state.needs_native_refresh = true;
        }
    }

    /// Takes the framebuffer size seen for `generation` (a stream's `native_size`, or a
    /// full-resolution snapshot): the whole size while a refresh is due, else only its
    /// orientation. A size from an older generation is ignored.
    pub(crate) fn apply_native_size(&self, generation: u64, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        let mut state = self.state.lock();
        if state.generation != generation {
            return;
        }
        if state.needs_native_refresh {
            state.screen = resized(&state.screen, width, height);
            state.needs_native_refresh = false;
            return;
        }
        turn_to(&mut state.screen, width, height);
    }

    /// Takes a (possibly scaled-down) frame of `generation`: the framebuffer's `native_size`
    /// while a refresh is due, and the frame's orientation. Whether the frame is of the stream
    /// shown now: one of an older stream, still on its way after a display switch, is ignored.
    pub(crate) fn on_frame(
        &self,
        generation: u64,
        native_size: Option<(u32, u32)>,
        frame_width: u32,
        frame_height: u32,
    ) -> bool {
        let mut state = self.state.lock();
        if state.generation != generation {
            return false;
        }
        if state.needs_native_refresh
            && let Some((width, height)) = native_size.filter(|&(w, h)| w > 0 && h > 0)
        {
            state.screen = resized(&state.screen, width, height);
            state.needs_native_refresh = false;
        }
        if frame_width > 0 && frame_height > 0 {
            turn_to(&mut state.screen, frame_width, frame_height);
        }
        true
    }
}

/// `screen` at another pixel size, keeping its scale and corner radius.
fn resized(screen: &Screen, width: u32, height: u32) -> Screen {
    Screen {
        corner_radius_pt: screen.corner_radius_pt,
        ..Screen::from_pixels(width, height, screen.scale)
    }
}

/// Turns `screen` a quarter when a `width` by `height` picture of it is the other way round.
fn turn_to(screen: &mut Screen, width: u32, height: u32) {
    if width != height && (width > height) != (screen.width_px > screen.height_px) {
        *screen = resized(screen, screen.height_px, screen.width_px);
    }
}

/// Calls `callback` with each frame of the stream of `generation`, after `screen` has taken it.
/// A frame of a stream a display switch has replaced is dropped: it shows the display the
/// session no longer shows, and would turn the pane's picture back to it.
pub(crate) fn wrap_aspect_callback(
    generation: u64,
    screen: Arc<ScreenMetrics>,
    native_size: NativeSizeReader,
    callback: FrameCallback,
) -> FrameCallback {
    Arc::new(move |frame| {
        if screen.on_frame(generation, native_size(), frame.width, frame.height) {
            callback(frame);
        }
    })
}

struct StreamState<S> {
    stream: S,
    generation: u64,
    subscribers: Vec<FrameCallback>,
    closed: bool,
}

/// The stream a session shows, replaced when a foldable switches displays. Subscribing and
/// replacing take one lock, so a subscriber is never lost to a switch; a replaced stream is
/// handed back to be stopped and dropped off the lock, since dropping one joins the threads
/// that call the subscribers.
pub(crate) struct StreamSlot<S> {
    state: Mutex<StreamState<S>>,
}

impl<S> StreamSlot<S> {
    pub(crate) fn new(stream: S) -> Self {
        Self {
            state: Mutex::new(StreamState {
                stream,
                generation: 1,
                subscribers: Vec::new(),
                closed: false,
            }),
        }
    }

    /// Keeps `callback` for every later stream and has `attach` subscribe it to this one;
    /// `false` once the slot is closed.
    pub(crate) fn subscribe_with(
        &self,
        callback: FrameCallback,
        attach: impl FnOnce(u64, &S, FrameCallback),
    ) -> bool {
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }
        state.subscribers.push(Arc::clone(&callback));
        attach(state.generation, &state.stream, callback);
        true
    }

    /// Puts `new_stream` in under the next generation, after `on_swap` and after `attach` has
    /// subscribed every kept callback to it, and returns the stream it replaced for the caller
    /// to stop and drop off every lock. A closed slot hands `new_stream` back instead.
    pub(crate) fn replace_with(
        &self,
        new_stream: S,
        on_swap: impl FnOnce(u64, &S),
        mut attach: impl FnMut(u64, &S, FrameCallback),
    ) -> std::result::Result<S, S> {
        let mut state = self.state.lock();
        if state.closed {
            return Err(new_stream);
        }
        state.generation += 1;
        let generation = state.generation;
        on_swap(generation, &new_stream);
        for callback in &state.subscribers {
            attach(generation, &new_stream, Arc::clone(callback));
        }
        Ok(std::mem::replace(&mut state.stream, new_stream))
    }

    pub(crate) fn with_stream<T>(&self, f: impl FnOnce(u64, &S) -> T) -> T {
        let state = self.state.lock();
        f(state.generation, &state.stream)
    }

    /// Closes the slot: no callback is kept or attached again, and `stop` ends the stream.
    pub(crate) fn close_with(&self, stop: impl FnOnce(&S)) {
        let mut state = self.state.lock();
        state.closed = true;
        state.subscribers.clear();
        stop(&state.stream);
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.state.lock().closed
    }
}

/// A fold set on a foldable: the hinge angle and the display it shows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Fold {
    pub angle: f64,
    pub display: FoldDisplay,
}

/// A fold as the shared file keeps it: the boot of the device it was set in (`ios-boot:<seconds>`,
/// `simulator::boot_instance_id`), so a device shut down and started again since never shows
/// the fold of an earlier boot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SharedFold {
    #[serde(flatten)]
    fold: Fold,
    boot_instance: String,
}

/// The last fold set on each foldable iOS simulator. CoreSimulator's displays say which display
/// is on, which every process sees, where their power states tell the displays apart; on Xcode
/// 27.2 every display of iPhone Duo says it is on, and this stands in. A fold is kept in this
/// process, under the boot it was set in, and in one file shared by the processes that drive
/// simulators (`simulator::FOLD_FILE`, in the daemon's data directory, through
/// `private_file`), each device's under its canonical UDID: so the window and the daemon its
/// agents run in each follow the other's folds. A fold of an earlier boot of the device is never
/// followed, and a listing that sees the device off, or in another boot, forgets it. A fold made
/// in Xcode or Device Hub is in neither, and is not followed where the power states do not say.
#[derive(Default)]
pub(crate) struct Folds(Mutex<HashMap<String, (Fold, Option<String>)>>);

#[cfg(target_os = "macos")]
pub(crate) fn folds() -> &'static Folds {
    static FOLDS: std::sync::OnceLock<Folds> = std::sync::OnceLock::new();
    FOLDS.get_or_init(Folds::default)
}

/// What a file of folds says names it in errors.
const FOLD_LABEL: &str = "simulator folds";

fn read_shared(file: &Path) -> BTreeMap<String, SharedFold> {
    match crate::private_file::read(file, FOLD_LABEL) {
        Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            tracing::debug!(%error, "the shared simulator folds do not read; starting afresh");
            BTreeMap::new()
        }),
        Ok(None) => BTreeMap::new(),
        Err(error) => {
            tracing::debug!(
                error = format!("{error:#}"),
                "cannot read the shared simulator folds"
            );
            BTreeMap::new()
        }
    }
}

fn write_shared(file: &Path, shared: &BTreeMap<String, SharedFold>) {
    let written = if shared.is_empty() {
        crate::private_file::remove(file, FOLD_LABEL)
    } else {
        serde_json::to_vec(shared)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| crate::private_file::write(file, &bytes, FOLD_LABEL))
    };
    if let Err(error) = written {
        tracing::warn!(
            error = format!("{error:#}"),
            "cannot share the simulator's fold"
        );
    }
}

impl Folds {
    /// Keeps `fold`, set on `udid` in its boot `instance`, here and, where `file` is given and the
    /// boot is known, for the other processes too.
    #[cfg(target_os = "macos")]
    pub(crate) fn remember(&self, udid: &str, fold: Fold, instance: Option<&str>) {
        self.remember_in(super::fold_file().as_deref(), udid, fold, instance);
    }

    pub(crate) fn remember_in(
        &self,
        file: Option<&Path>,
        udid: &str,
        fold: Fold,
        instance: Option<&str>,
    ) {
        let key = canonical_udid(udid);
        let mut memory = self.0.lock();
        memory.insert(key.clone(), (fold, instance.map(str::to_owned)));
        if let (Some(file), Some(instance)) = (file, instance) {
            let mut shared = read_shared(file);
            shared.insert(
                key,
                SharedFold {
                    fold,
                    boot_instance: instance.to_owned(),
                },
            );
            write_shared(file, &shared);
        }
    }

    /// The last fold set on `udid` in its boot `instance`, by any process that shares them, else
    /// by this one; none set in another boot.
    #[cfg(target_os = "macos")]
    pub(crate) fn get(&self, udid: &str, instance: Option<&str>) -> Option<Fold> {
        self.get_in(super::fold_file().as_deref(), udid, instance)
    }

    pub(crate) fn get_in(
        &self,
        file: Option<&Path>,
        udid: &str,
        instance: Option<&str>,
    ) -> Option<Fold> {
        let key = canonical_udid(udid);
        let memory = self.0.lock();
        if let (Some(file), Some(instance)) = (file, instance)
            && let Some(shared) = read_shared(file).remove(&key)
            && shared.boot_instance == instance
        {
            return Some(shared.fold);
        }
        memory
            .get(&key)
            .filter(|(_, set_in)| set_in.as_deref() == instance)
            .map(|(fold, _)| *fold)
    }

    /// What a listing saw: a booted device's fold in the boot it is in (`instance`, asked only
    /// where a fold is kept), while a device that is off, or in another boot, forgets its own.
    #[cfg(target_os = "macos")]
    pub(crate) fn seen(
        &self,
        udid: &str,
        booted: bool,
        instance: impl FnOnce() -> Option<String>,
    ) -> Option<Fold> {
        self.seen_in(super::fold_file().as_deref(), udid, booted, instance)
    }

    pub(crate) fn seen_in(
        &self,
        file: Option<&Path>,
        udid: &str,
        booted: bool,
        instance: impl FnOnce() -> Option<String>,
    ) -> Option<Fold> {
        let key = canonical_udid(udid);
        let kept = self.0.lock().contains_key(&key)
            || file.is_some_and(|file| read_shared(file).contains_key(&key));
        if !kept {
            return None;
        }
        // The boot it is in now, read with no lock held, so a fold set or followed meanwhile
        // never waits on CoreSimulator.
        let now = if booted { instance() } else { None };
        let mut memory = self.0.lock();
        let mut shared = file.map(read_shared).unwrap_or_default();
        // Another boot's, known for certain: the device is off, or in a boot other than the one
        // it was set in. A boot that cannot be told now forgets nothing.
        let stale = |set_in: Option<&str>| {
            !booted
                || matches!((set_in, now.as_deref()), (Some(set_in), Some(now)) if set_in != now)
        };
        if memory
            .get(&key)
            .is_some_and(|(_, set_in)| stale(set_in.as_deref()))
        {
            memory.remove(&key);
        }
        if let Some(file) = file
            && shared
                .get(&key)
                .is_some_and(|saved| stale(Some(&saved.boot_instance)))
        {
            shared.remove(&key);
            write_shared(file, &shared);
        }
        let in_file = shared
            .get(&key)
            .filter(|saved| now.as_deref() == Some(saved.boot_instance.as_str()))
            .map(|saved| saved.fold);
        let in_memory = memory
            .get(&key)
            .filter(|(_, set_in)| booted && set_in.as_deref() == now.as_deref())
            .map(|(fold, _)| *fold);
        in_file.or(in_memory)
    }
}
