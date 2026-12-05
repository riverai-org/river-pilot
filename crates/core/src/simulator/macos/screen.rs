//! The device's framebuffer IOSurface, its per-frame callbacks, and JPEG encoding.
//!
//! Display discovery and callback registration are ported from idb (MIT, Meta Platforms):
//! FBSimulatorControl/Framebuffer/FramebufferSurface.swift. Walk `-[SimDevice io].ioPorts`, take
//! a display's descriptor (`display::pick_port` says which: a foldable's two displays are both
//! `displayClass` 0 on Xcode 27.2, told apart by size), and register the new-style `SimScreen`
//! callbacks, or the old-style damage-rectangle callback where those are missing. Frames are
//! encoded with CoreImage, loaded at run time.

use std::ffi::{CStr, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use block2::{ManualBlockEncoding, RcBlock};
use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use parking_lot::{Condvar, Mutex};

use super::objc::{self, Obj, send};
use crate::simulator::display::{self, DisplayPort, FoldDisplay, pick_port, powered_display};
use crate::simulator::hid::jpeg_size;
use crate::simulator::{Error, Frame, Result, StreamOptions};

unsafe extern "C" {
    fn dispatch_queue_create(
        label: *const std::ffi::c_char,
        attributes: *mut c_void,
    ) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

// SPDX-SnippetBegin
// SPDX-SnippetCopyrightText: Copyright (c) Meta Platforms, Inc. and affiliates.
// SPDX-License-Identifier: MIT
/// The device's framebuffer display ports: each one's descriptor (a CoreSimulator proxy) and
/// what picking the one to show reads of it.
fn display_ports(device: &Obj) -> Result<Vec<(Obj, DisplayPort)>> {
    let io = send!(device.ptr(), "io" => *mut AnyObject)?;
    if io.is_null() {
        return Err(Error::Device(
            "the device has no IO client; is it booted?".to_owned(),
        ));
    }
    let ports = objc::array(send!(io, "ioPorts" => *mut AnyObject)?)?;
    let mut displays = Vec::new();
    for port in ports {
        let Some(descriptor) = Obj::retain(send!(port, "descriptor" => *mut AnyObject)?) else {
            continue;
        };
        if !descriptor.responds_to(c"framebufferSurface") || !descriptor.responds_to(c"state") {
            continue;
        }
        let Some(state) = Obj::retain(send!(descriptor.ptr(), "state" => *mut AnyObject)?) else {
            continue;
        };
        if !state.responds_to(c"displayClass") {
            continue;
        }
        let class = send!(state.ptr(), "displayClass" => u16)?;
        let surface = current_surface(&descriptor)?;
        let size = surface.as_ref().and_then(surface_size).or_else(|| {
            // What `simctl io enumerate` says is its default size.
            if !state.responds_to(c"defaultWidthForDisplay")
                || !state.responds_to(c"defaultHeightForDisplay")
            {
                return None;
            }
            let width = send!(state.ptr(), "defaultWidthForDisplay" => u32).ok()?;
            let height = send!(state.ptr(), "defaultHeightForDisplay" => u32).ok()?;
            (width > 0 && height > 0).then_some((width, height))
        });
        let power = if state.responds_to(c"powerState") {
            send!(state.ptr(), "powerState" => i32).ok()
        } else {
            None
        };
        displays.push((
            descriptor,
            DisplayPort {
                class,
                size,
                surface: surface.is_some(),
                power,
            },
        ));
    }
    Ok(displays)
}

/// The display's current framebuffer IOSurface.
fn current_surface(display: &Obj) -> Result<Option<Obj>> {
    let surface = send!(display.ptr(), "framebufferSurface" => *mut AnyObject)?;
    if !surface.is_null() {
        return Ok(Obj::retain(surface));
    }
    // An older display answers `ioSurface`; one still starting up has neither yet, and its
    // surface-changed callback brings the first frame.
    if !display.responds_to(c"ioSurface") {
        return Ok(None);
    }
    Ok(Obj::retain(
        send!(display.ptr(), "ioSurface" => *mut AnyObject)?,
    ))
}
// SPDX-SnippetEnd

/// The descriptor (a CoreSimulator proxy) of the port that shows `which` display of a device
/// whose main screen is `main` pixels (`display::pick_port`).
pub(crate) fn display_for(
    device: &Obj,
    which: FoldDisplay,
    main: Option<(u32, u32)>,
) -> Result<Option<Obj>> {
    let ports = display_ports(device)?;
    let infos: Vec<DisplayPort> = ports.iter().map(|(_, info)| *info).collect();
    Ok(pick_port(&infos, which, main).map(|index| ports[index].0.clone()))
}

/// The display a session opened to show `wanted` shows, and its port's descriptor
/// (`display::display_to_open`).
pub(crate) fn display_to_open(
    device: &Obj,
    wanted: FoldDisplay,
    main: Option<(u32, u32)>,
) -> Result<Option<(FoldDisplay, Obj)>> {
    let ports = display_ports(device)?;
    let infos: Vec<DisplayPort> = ports.iter().map(|(_, info)| *info).collect();
    Ok(display::display_to_open(&infos, wanted, main)
        .map(|(shown, index)| (shown, ports[index].0.clone())))
}

/// Which display of a foldable is powered on now (`powered_display`) and its built-in
/// `uiOrientation`, read in one `display_ports` pass so callers do not enumerate ports twice.
pub(crate) fn foldable_display_state(
    device: &Obj,
    main: Option<(u32, u32)>,
) -> (Option<FoldDisplay>, Option<i64>) {
    let Ok(ports) = display_ports(device) else {
        return (None, None);
    };
    let infos: Vec<DisplayPort> = ports.iter().map(|(_, info)| *info).collect();
    let powered = powered_display(&infos, main);
    let orientation = orientation_from_ports(&ports, &infos, main);
    (powered, orientation)
}

/// `uiOrientation` of the built-in display of `device`, checking the inner foldable port first
/// (when present) and falling back to any built-in (`class == 0`) port reporting an orientation.
pub(crate) fn built_in_ui_orientation(device: &Obj, main: Option<(u32, u32)>) -> Option<i64> {
    let ports = display_ports(device).ok()?;
    let infos: Vec<DisplayPort> = ports.iter().map(|(_, info)| *info).collect();
    orientation_from_ports(&ports, &infos, main)
}

fn orientation_from_ports(
    ports: &[(Obj, DisplayPort)],
    infos: &[DisplayPort],
    main: Option<(u32, u32)>,
) -> Option<i64> {
    if let Some(index) = pick_port(infos, FoldDisplay::Inner, main) {
        let orientation = display_ui_orientation(&ports[index].0);
        if orientation > 0 {
            return Some(orientation);
        }
    }
    ports
        .iter()
        .filter(|(_, info)| info.class == 0)
        .map(|(descriptor, _)| display_ui_orientation(descriptor))
        .find(|&orientation| orientation > 0)
}

/// An IOSurface's pixel size, when it has one.
fn surface_size(surface: &Obj) -> Option<(u32, u32)> {
    let width = u32::try_from(send!(surface.ptr(), "width" => isize).ok()?).ok()?;
    let height = u32::try_from(send!(surface.ptr(), "height" => isize).ok()?).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

/// Reads `SimScreenProperties.uiOrientation` (1 = Portrait, 2 = Upside Down,
/// 3 = Landscape Left, 4 = Landscape Right).
fn read_ui_orientation(properties: *mut AnyObject) -> Option<i64> {
    if properties.is_null() {
        return None;
    }
    let props = Obj::retain(properties)?;
    if !props.responds_to(c"uiOrientation") {
        return None;
    }
    send!(props.ptr(), "uiOrientation" => i64).ok()
}

/// The display's current `screenProperties.uiOrientation`, or `0` when unavailable.
fn display_ui_orientation(display: &Obj) -> i64 {
    if !display.responds_to(c"screenProperties") {
        return 0;
    }
    let Ok(props) = send!(display.ptr(), "screenProperties" => *mut AnyObject) else {
        return 0;
    };
    read_ui_orientation(props).unwrap_or(0)
}

/// EXIF orientation (`CGImagePropertyOrientation`) needed to display a raw `raw_width` by
/// `raw_height` IOSurface upright given CoreSimulator's `uiOrientation`.
///
/// Only rotates 90° when the raw surface is still portrait (`raw_width < raw_height`), so a
/// framebuffer CoreSimulator already rotated is never double-rotated.
fn exif_orientation_for(raw_width: isize, raw_height: isize, ui_orientation: i64) -> i32 {
    if raw_width < raw_height {
        match ui_orientation {
            3 => 6, // Landscape Left -> rotate 90° CW
            4 => 8, // Landscape Right -> rotate 90° CCW
            2 => 3, // Portrait Upside Down -> rotate 180°
            _ => 1,
        }
    } else if ui_orientation == 2 {
        3
    } else {
        1
    }
}

/// Pixel dimensions after applying `ui_orientation` to a raw IOSurface size.
fn oriented_size(size: (u32, u32), ui_orientation: i64) -> (u32, u32) {
    let (w, h) = size;
    if w < h && matches!(ui_orientation, 3 | 4) {
        (h, w)
    } else {
        (w, h)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AffineTransform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

/// CoreImage JPEG encoding of IOSurfaces. CIContext is thread-safe.
pub(crate) struct Encoder {
    context: Obj,
    color_space: *mut c_void,
    options: Obj,
}

// SAFETY: CIContext, a CGColorSpace and an immutable NSDictionary are safe to share.
unsafe impl Send for Encoder {}
// SAFETY: as above.
unsafe impl Sync for Encoder {}

impl Encoder {
    pub(crate) fn new(quality: f32) -> Result<Self> {
        let context = Obj::retain(send!(objc::class(c"CIContext")?, "context" => *mut AnyObject)?)
            .ok_or_else(|| Error::Framework("CoreImage returned no context".to_owned()))?;
        type CreateWithName = unsafe extern "C" fn(*const c_void) -> *mut c_void;
        // SAFETY: CGColorSpaceCreateWithName(CFStringRef) and the kCGColorSpaceSRGB and
        // kCGImageDestinationLossyCompressionQuality constants are CFStringRef variables.
        let (color_space, quality_key) = unsafe {
            let create: CreateWithName =
                std::mem::transmute(objc::symbol(c"CGColorSpaceCreateWithName")?);
            let srgb = *objc::symbol(c"kCGColorSpaceSRGB")?.cast::<*const c_void>();
            let key = *objc::symbol(c"kCGImageDestinationLossyCompressionQuality")?
                .cast::<*mut AnyObject>();
            (create(srgb), key)
        };
        if color_space.is_null() {
            return Err(Error::Framework(
                "CoreGraphics returned no sRGB color space".to_owned(),
            ));
        }
        let number = send!(objc::class(c"NSNumber")?, "numberWithDouble:" => *mut AnyObject;
            f64::from(quality.clamp(0.0, 1.0)) => f64)?;
        let options = Obj::retain(
            send!(objc::class(c"NSDictionary")?, "dictionaryWithObject:forKey:" => *mut AnyObject;
            number => *mut AnyObject, quality_key => *mut AnyObject)?,
        )
        .ok_or_else(|| Error::Framework("could not build JPEG options".to_owned()))?;
        Ok(Self {
            context,
            color_space,
            options,
        })
    }

    /// Encodes `surface`, rotated upright by `ui_orientation` and scaled down to `max_width`
    /// pixels wide when it is wider.
    pub(crate) fn encode(
        &self,
        surface: &Obj,
        max_width: Option<u32>,
        ui_orientation: i64,
    ) -> Result<Frame> {
        autoreleasepool(|_| {
            let raw_width = send!(surface.ptr(), "width" => isize)?;
            let raw_height = send!(surface.ptr(), "height" => isize)?;
            let mut image = send!(objc::class(c"CIImage")?, "imageWithIOSurface:" => *mut AnyObject;
                surface.ptr() => *mut AnyObject)?;
            let exif = exif_orientation_for(raw_width, raw_height, ui_orientation);
            if exif != 1 {
                image = send!(image, "imageByApplyingOrientation:" => *mut AnyObject; exif => i32)?;
            }
            let width = if matches!(exif, 6 | 8) {
                raw_height
            } else {
                raw_width
            };
            if let Some(max_width) =
                max_width.filter(|max| isize::try_from(*max).is_ok_and(|max| max < width))
            {
                let scale = f64::from(max_width) / width as f64;
                let transform = AffineTransform {
                    a: scale,
                    b: 0.0,
                    c: 0.0,
                    d: scale,
                    tx: 0.0,
                    ty: 0.0,
                };
                image = send!(image, "imageByApplyingTransform:" => *mut AnyObject; transform => AffineTransform)?;
            }
            let data = send!(self.context.ptr(), "JPEGRepresentationOfImage:colorSpace:options:" => *mut AnyObject;
                image => *mut AnyObject, self.color_space => *mut c_void, self.options.ptr() => *mut AnyObject)?;
            if data.is_null() {
                return Err(Error::Framework(
                    "CoreImage could not encode the frame".to_owned(),
                ));
            }
            let length = send!(data, "length" => usize)?;
            let bytes = send!(data, "bytes" => *const u8)?;
            // SAFETY: NSData's bytes are valid for `length` while the data is alive (this pool).
            let jpeg = unsafe { std::slice::from_raw_parts(bytes, length) }.to_vec();
            let (width, height) = jpeg_size(&jpeg)
                .ok_or_else(|| Error::Framework("CoreImage wrote an unreadable JPEG".to_owned()))?;
            Ok(Frame {
                jpeg,
                width,
                height,
            })
        })
    }
}

type Callback = Box<dyn Fn(Frame) + Send + Sync>;

/// One subscriber: a slot holding only the newest undelivered frame, drained by its own thread.
struct Subscriber {
    slot: Mutex<Option<Frame>>,
    ready: Condvar,
}

#[derive(Default)]
struct Pending {
    dirty: bool,
    /// Set by the first subscriber. Until then nothing is encoded: a session used only for
    /// input and snapshots costs no JPEG work.
    watched: bool,
    stopped: bool,
}

struct Shared {
    surface: Mutex<Option<Obj>>,
    /// The raw pixel size of `surface`, set with it.
    surface_size: Mutex<Option<(u32, u32)>>,
    /// `SimScreenProperties.uiOrientation` last reported for this display.
    ui_orientation: Mutex<i64>,
    pending: Mutex<Pending>,
    wake: Condvar,
    stopped: AtomicBool,
    subscribers: Mutex<Vec<Arc<Subscriber>>>,
}

impl Shared {
    fn mark_dirty(&self) {
        self.pending.lock().dirty = true;
        self.wake.notify_one();
    }

    fn publish(&self, frame: &Frame) {
        for subscriber in self.subscribers.lock().iter() {
            *subscriber.slot.lock() = Some(frame.clone());
            subscriber.ready.notify_one();
        }
    }
}

/// The live stream: callbacks registered on the display, an encoder thread, and subscriber
/// threads. Dropping it unregisters the callbacks and joins every thread.
pub(crate) struct Stream {
    display: Obj,
    token: Obj,
    queue: *mut c_void,
    new_style: bool,
    screen_id: Option<u64>,
    shared: Arc<Shared>,
    encoder: Arc<Encoder>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

// SAFETY: the dispatch queue is thread-safe; everything else is Send + Sync already.
unsafe impl Send for Stream {}
// SAFETY: as above.
unsafe impl Sync for Stream {}

// SPDX-SnippetBegin
// SPDX-SnippetCopyrightText: Copyright (c) Meta Platforms, Inc. and affiliates.
// SPDX-License-Identifier: MIT
// CoreSimulator remotes these callbacks to its service, which needs each block's type signature.
struct NoArguments;
// SAFETY: `void (^)(void)`.
unsafe impl ManualBlockEncoding for NoArguments {
    type Arguments = ();
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v8@?0";
}

struct OneObject;
// SAFETY: `void (^)(id)`.
unsafe impl ManualBlockEncoding for OneObject {
    type Arguments = (*mut AnyObject,);
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v16@?0@8";
}

struct TwoObjects;
// SAFETY: `void (^)(id, id)`.
unsafe impl ManualBlockEncoding for TwoObjects {
    type Arguments = (*mut AnyObject, *mut AnyObject);
    type Return = ();
    const ENCODING_CSTR: &'static CStr = c"v24@?0@8@16";
}

const REGISTER_SCREEN: &std::ffi::CStr =
    c"registerScreenCallbacksWithUUID:callbackQueue:frameCallback:surfacesChangedCallback:propertiesChangedCallback:";
// SPDX-SnippetEnd

impl Stream {
    pub(crate) fn start(display: Obj, options: StreamOptions) -> Result<Self> {
        let encoder = Arc::new(Encoder::new(options.quality)?);
        let token = Obj::retain(send!(objc::class(c"NSUUID")?, "UUID" => *mut AnyObject)?)
            .ok_or_else(|| Error::Framework("NSUUID returned nil".to_owned()))?;
        let surface = current_surface(&display)?;
        let size = surface.as_ref().and_then(surface_size);
        let ui_orientation = display_ui_orientation(&display);
        let screen_id = display
            .responds_to(c"screenID")
            .then(|| send!(display.ptr(), "screenID" => u64).ok())
            .flatten()
            .filter(|&id| id > 0);
        let shared = Arc::new(Shared {
            surface: Mutex::new(surface),
            surface_size: Mutex::new(size),
            ui_orientation: Mutex::new(ui_orientation),
            pending: Mutex::new(Pending {
                dirty: true,
                ..Pending::default()
            }),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
            subscribers: Mutex::new(Vec::new()),
        });
        // SAFETY: creates a serial queue; released in Drop.
        let queue = unsafe {
            dispatch_queue_create(
                c"river-pilot.simulator.frames".as_ptr(),
                std::ptr::null_mut(),
            )
        };
        let mut stream = Self {
            display,
            token,
            queue,
            new_style: false,
            screen_id,
            shared,
            encoder,
            threads: Mutex::new(Vec::new()),
        };
        stream.register()?;
        let interval = Duration::from_secs_f64(1.0 / f64::from(options.fps.max(1)));
        let (shared, encoder) = (Arc::clone(&stream.shared), Arc::clone(&stream.encoder));
        let max_width = options.max_width;
        let thread = std::thread::Builder::new()
            .name("simulator-frames".to_owned())
            .spawn(move || encode_loop(&shared, &encoder, interval, max_width))
            .map_err(|error| Error::Framework(format!("cannot start the frame thread: {error}")))?;
        stream.threads.lock().push(thread);
        Ok(stream)
    }

    // SPDX-SnippetBegin
    // SPDX-SnippetCopyrightText: Copyright (c) Meta Platforms, Inc. and affiliates.
    // SPDX-License-Identifier: MIT
    fn register(&mut self) -> Result<()> {
        let frame_shared = Arc::downgrade(&self.shared);
        let frame = RcBlock::with_encoding::<_, _, _, NoArguments>(move || {
            if let Some(shared) = frame_shared.upgrade() {
                shared.mark_dirty();
            }
        });
        let surface_shared = Arc::downgrade(&self.shared);
        let surface_changed = move |surface: *mut AnyObject| {
            if let (Some(shared), Some(surface)) = (surface_shared.upgrade(), Obj::retain(surface))
            {
                let size = surface_size(&surface);
                *shared.surface.lock() = Some(surface);
                *shared.surface_size.lock() = size;
                shared.mark_dirty();
            }
        };
        if self.display.responds_to(REGISTER_SCREEN) {
            let surfaces = RcBlock::with_encoding::<_, _, _, TwoObjects>(
                move |framebuffer: *mut AnyObject, _masked: *mut AnyObject| {
                    surface_changed(framebuffer);
                },
            );
            let props_shared = Arc::downgrade(&self.shared);
            let properties =
                RcBlock::with_encoding::<_, _, _, OneObject>(move |properties: *mut AnyObject| {
                    if let (Some(shared), Some(orientation)) =
                        (props_shared.upgrade(), read_ui_orientation(properties))
                    {
                        let mut current = shared.ui_orientation.lock();
                        if *current != orientation {
                            *current = orientation;
                            drop(current);
                            shared.mark_dirty();
                        }
                    }
                });
            send!(self.display.ptr(),
                "registerScreenCallbacksWithUUID:callbackQueue:frameCallback:surfacesChangedCallback:propertiesChangedCallback:" => ();
                self.token.ptr() => *mut AnyObject,
                self.queue => *mut c_void,
                RcBlock::as_ptr(&frame).cast::<c_void>() => *mut c_void,
                RcBlock::as_ptr(&surfaces).cast::<c_void>() => *mut c_void,
                RcBlock::as_ptr(&properties).cast::<c_void>() => *mut c_void)?;
            self.new_style = true;
            return Ok(());
        }
        let surfaces =
            RcBlock::with_encoding::<_, _, _, OneObject>(move |surface: *mut AnyObject| {
                surface_changed(surface)
            });
        let damage =
            RcBlock::with_encoding::<_, _, _, OneObject>(move |_rectangles: *mut AnyObject| {
                frame.call(())
            });
        send!(self.display.ptr(), "registerCallbackWithUUID:ioSurfacesChangeCallback:" => ();
            self.token.ptr() => *mut AnyObject, RcBlock::as_ptr(&surfaces).cast::<c_void>() => *mut c_void)?;
        send!(self.display.ptr(), "registerCallbackWithUUID:damageRectanglesCallback:" => ();
            self.token.ptr() => *mut AnyObject, RcBlock::as_ptr(&damage).cast::<c_void>() => *mut c_void)?;
        Ok(())
    }
    // SPDX-SnippetEnd

    /// Ends encoding and every subscriber's frames now; dropping the stream then only joins
    /// its threads. A session something still holds can be stopped this way.
    pub(crate) fn stop(&self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.pending.lock().stopped = true;
        self.shared.wake.notify_all();
        for subscriber in self.shared.subscribers.lock().iter() {
            subscriber.ready.notify_all();
        }
    }

    pub(crate) fn subscribe(&self, callback: Callback) {
        let subscriber = Arc::new(Subscriber {
            slot: Mutex::new(None),
            ready: Condvar::new(),
        });
        let shared = Arc::clone(&self.shared);
        self.shared.subscribers.lock().push(Arc::clone(&subscriber));
        // Start encoding, and start the new viewer from the current picture rather than the
        // next change.
        {
            let mut pending = self.shared.pending.lock();
            pending.watched = true;
            pending.dirty = true;
        }
        self.shared.wake.notify_one();
        let spawned = std::thread::Builder::new()
            .name("simulator-subscriber".to_owned())
            .spawn(move || {
                loop {
                    let frame = {
                        let mut slot = subscriber.slot.lock();
                        while slot.is_none() && !shared.stopped.load(Ordering::Acquire) {
                            subscriber
                                .ready
                                .wait_for(&mut slot, Duration::from_millis(250));
                        }
                        if shared.stopped.load(Ordering::Acquire) {
                            return;
                        }
                        slot.take()
                    };
                    if let Some(frame) = frame {
                        callback(frame);
                    }
                }
            });
        match spawned {
            Ok(thread) => self.threads.lock().push(thread),
            Err(error) => tracing::warn!(%error, "cannot start a simulator subscriber thread"),
        }
    }

    /// The upright pixel size of the display's framebuffer once it has one, looking for it on the
    /// display when no surface has arrived yet.
    pub(crate) fn native_size(&self) -> Option<(u32, u32)> {
        let orientation = *self.shared.ui_orientation.lock();
        if let Some(size) = *self.shared.surface_size.lock() {
            return Some(oriented_size(size, orientation));
        }
        let surface = autoreleasepool(|_| current_surface(&self.display).ok().flatten())?;
        let size = surface_size(&surface)?;
        self.keep_surface(surface, Some(size));
        Some(oriented_size(size, orientation))
    }

    /// The upright pixel size last cached on this stream without calling into CoreSimulator.
    pub(crate) fn cached_native_size(&self) -> Option<(u32, u32)> {
        let size = (*self.shared.surface_size.lock())?;
        let orientation = *self.shared.ui_orientation.lock();
        Some(oriented_size(size, orientation))
    }

    /// Reads the upright framebuffer size last seen, cheaply enough for every frame's callback.
    pub(crate) fn native_size_reader(&self) -> Arc<dyn Fn() -> Option<(u32, u32)> + Send + Sync> {
        let shared = Arc::clone(&self.shared);
        Arc::new(move || {
            let size = (*shared.surface_size.lock())?;
            let orientation = *shared.ui_orientation.lock();
            Some(oriented_size(size, orientation))
        })
    }

    /// Reads `(cached_native_size, digitizer_target, applied_exif_orientation)` consistently
    /// without Objective-C calls so `touch()` normalizes and un-rotates against the same state.
    pub(crate) fn touch_routing(&self, is_inner: bool) -> (Option<(u32, u32)>, u64, i32) {
        let target = if is_inner {
            // CoreSimulator assigns screenID 3 (`0x103`) to iPhone Duo's inner LCD-1.
            self.screen_id.unwrap_or(3)
        } else {
            0
        };
        let Some((w, h)) = *self.shared.surface_size.lock() else {
            return (None, target, 1);
        };
        let orientation = *self.shared.ui_orientation.lock();
        let size = oriented_size((w, h), orientation);
        let exif = exif_orientation_for(w as isize, h as isize, orientation);
        (Some(size), target, exif)
    }

    fn keep_surface(&self, surface: Obj, size: Option<(u32, u32)>) {
        *self.shared.surface.lock() = Some(surface);
        *self.shared.surface_size.lock() = size;
    }

    /// The current screen at full resolution, rotated upright by its `uiOrientation`.
    pub(crate) fn snapshot(&self) -> Result<Frame> {
        let surface = self.shared.surface.lock().clone();
        let surface = match surface {
            Some(surface) => surface,
            None => {
                let surface = current_surface(&self.display)?.ok_or_else(|| {
                    Error::Framework("the display has no framebuffer yet".to_owned())
                })?;
                let size = surface_size(&surface);
                self.keep_surface(surface.clone(), size);
                surface
            }
        };
        let orientation = *self.shared.ui_orientation.lock();
        self.encoder.encode(&surface, None, orientation)
    }
}

fn encode_loop(shared: &Shared, encoder: &Encoder, interval: Duration, max_width: Option<u32>) {
    let mut last = Instant::now()
        .checked_sub(interval)
        .unwrap_or_else(Instant::now);
    loop {
        {
            let mut pending = shared.pending.lock();
            while !(pending.dirty && pending.watched) && !pending.stopped {
                shared.wake.wait(&mut pending);
            }
            if pending.stopped {
                return;
            }
        }
        // Cap the rate; changes that land while waiting fold into this one frame.
        let due = last + interval;
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        shared.pending.lock().dirty = false;
        last = Instant::now();
        let Some(surface) = shared.surface.lock().clone() else {
            continue;
        };
        let orientation = *shared.ui_orientation.lock();
        match encoder.encode(&surface, max_width, orientation) {
            Ok(frame) => shared.publish(&frame),
            Err(error) => tracing::warn!(%error, "simulator frame encoding failed"),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SPDX-SnippetBegin
        // SPDX-SnippetCopyrightText: Copyright (c) Meta Platforms, Inc. and affiliates.
        // SPDX-License-Identifier: MIT
        let token = self.token.ptr();
        let display = self.display.ptr();
        let unregister = if self.new_style {
            send!(display, "unregisterScreenCallbacksWithUUID:" => (); token => *mut AnyObject)
        } else {
            send!(display, "unregisterIOSurfacesChangeCallbackWithUUID:" => (); token => *mut AnyObject)
                .and_then(|()| send!(display, "unregisterDamageRectanglesCallbackWithUUID:" => (); token => *mut AnyObject))
        };
        // SPDX-SnippetEnd
        if let Err(error) = unregister {
            tracing::warn!(%error, "cannot unregister the simulator screen callbacks");
        }
        self.stop();
        let current = std::thread::current().id();
        for thread in self.threads.lock().drain(..) {
            // A subscriber callback that drops the session must not join itself.
            if thread.thread().id() != current {
                let _ = thread.join();
            }
        }
        // SAFETY: the queue was created in `start` and nothing registers on it any more.
        unsafe { dispatch_release(self.queue) };
    }
}

#[cfg(test)]
mod tests {
    use super::{exif_orientation_for, oriented_size};

    #[test]
    fn rotates_portrait_iosurface_for_landscape_ui_orientation() {
        // iPhone Duo's unfolded inner display delivers a 2007x2853 IOSurface with Landscape Left (3).
        assert_eq!(exif_orientation_for(2007, 2853, 3), 6);
        assert_eq!(oriented_size((2007, 2853), 3), (2853, 2007));

        assert_eq!(exif_orientation_for(2007, 2853, 4), 8);
        assert_eq!(oriented_size((2007, 2853), 4), (2853, 2007));

        assert_eq!(exif_orientation_for(1398, 2034, 1), 1);
        assert_eq!(oriented_size((1398, 2034), 1), (1398, 2034));

        assert_eq!(exif_orientation_for(1398, 2034, 2), 3);
        assert_eq!(oriented_size((1398, 2034), 2), (1398, 2034));

        // Never double-rotate a surface that is already landscape.
        assert_eq!(exif_orientation_for(2853, 2007, 3), 1);
        assert_eq!(oriented_size((2853, 2007), 3), (2853, 2007));
    }
}
