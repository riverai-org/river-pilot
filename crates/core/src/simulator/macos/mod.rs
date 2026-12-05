//! macOS implementation over CoreSimulator, loaded at run time.
//! Selectors follow idb's class-dumped headers (MIT, Meta Platforms):
//! PrivateHeaders/CoreSimulator/SimServiceContext.h, SimDevice.h, SimDeviceType.h, SimRuntime.h.

mod objc;
mod screen;
mod xpc;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use parking_lot::Mutex;

use self::objc::{Obj, send};
use super::display::{
    Fold, FoldDisplay, FrameCallback, ScreenMetrics, StreamSlot, display_for, folds,
    wrap_aspect_callback,
};
use super::hid::{self, Contact, Keystroke};
use super::{
    Button, Cancel, Device, Error, FoldableInfo, Frame, Phase, Result, RotationDirection, Screen,
    StreamOptions,
};

/// `SimDeviceState.booted`.
const BOOTED: u64 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct Size {
    width: f64,
    height: f64,
}

/// The default device set's devices, as CoreSimulator objects valid within the caller's
/// autorelease pool.
fn device_objects() -> Result<Vec<*mut AnyObject>> {
    let developer_dir = objc::nsstring(&objc::developer_dir().to_string_lossy())?;
    let mut error: *mut AnyObject = std::ptr::null_mut();
    let error_out: *mut *mut AnyObject = &mut error;
    let context = send!(objc::class(c"SimServiceContext")?, "sharedServiceContextForDeveloperDir:error:" => *mut AnyObject;
        developer_dir.ptr() => *mut AnyObject, error_out => *mut *mut AnyObject)?;
    if context.is_null() {
        return Err(Error::XcodeMissing(format!(
            "CoreSimulator did not start: {}",
            objc::error_text(error)
        )));
    }
    let set = send!(context, "defaultDeviceSetWithError:" => *mut AnyObject; error_out => *mut *mut AnyObject)?;
    if set.is_null() {
        return Err(Error::Framework(format!(
            "no simulator device set: {}",
            objc::error_text(error)
        )));
    }
    objc::array(send!(set, "devices" => *mut AnyObject)?)
}

/// The UDID CoreSimulator gives `device`.
fn device_udid(device: *mut AnyObject) -> Result<String> {
    let udid = send!(device, "UDID" => *mut AnyObject)?;
    objc::string(send!(udid, "UUIDString" => *mut AnyObject)?)
}

/// The boot iOS simulator `udid` is in, as CoreSimulator keeps it in this process: when it last
/// booted (`lastBootedAt`, to the whole second), `ios-boot:<seconds since 1970>`, read while the
/// device is booted. It changes on every boot (through River Pilot, `simctl`, Xcode's own
/// `bootWithOptions:`, a shutdown and boot in a row) and never while one boot runs; while the
/// device is off it still says the last boot, so it is not read then. No program is started.
pub(crate) fn boot_identity(udid: &str) -> Result<(String, SystemTime)> {
    objc::load()?;
    let wanted = udid.to_ascii_uppercase();
    autoreleasepool(|_| {
        for device in device_objects()? {
            if device_udid(device)? != wanted {
                continue;
            }
            if send!(device, "state" => u64)? != BOOTED {
                return Err(Error::Device("it is not booted".into()));
            }
            let booted_at = send!(device, "lastBootedAt" => *mut AnyObject)?;
            if booted_at.is_null() {
                return Err(Error::Device(
                    "CoreSimulator keeps no time for its boot".into(),
                ));
            }
            let seconds = send!(booted_at, "timeIntervalSince1970" => f64)?;
            return super::ios_boot_from_secs(seconds);
        }
        Err(Error::Device("CoreSimulator does not list it".into()))
    })
}

/// The default device set's devices, each with its CoreSimulator object.
fn all_devices() -> Result<Vec<(Obj, Device)>> {
    objc::load()?;
    autoreleasepool(|_| {
        device_objects()?
            .into_iter()
            .filter_map(Obj::retain)
            .map(|object| {
                let device = describe(&object)?;
                Ok((object, device))
            })
            .collect()
    })
}

fn describe(object: &Obj) -> Result<Device> {
    let device = object.ptr();
    let udid = device_udid(device)?;
    let runtime = send!(device, "runtime" => *mut AnyObject)?;
    let booted = send!(device, "state" => u64)? == BOOTED;
    let screen = if booted { device_screen(device)? } else { None };
    let mut foldable = device_foldable(device)?;
    if let Some(info) = foldable.as_mut() {
        info.angle = folds()
            .seen(&udid, booted, || super::boot_instance_id(&udid))
            .map(|fold| fold.angle)
            .or_else(|| {
                if !booted {
                    return None;
                }
                let main = screen.as_ref().map(|s| (s.width_px, s.height_px));
                let orientation = screen::built_in_ui_orientation(object, main)?;
                Some(if matches!(orientation, 3 | 4) {
                    180.0
                } else {
                    0.0
                })
            });
    }
    Ok(Device {
        udid,
        name: objc::string(send!(device, "name" => *mut AnyObject)?)?,
        runtime: if runtime.is_null() {
            String::new()
        } else {
            objc::string(send!(runtime, "name" => *mut AnyObject)?)?
        },
        state: objc::string(send!(device, "stateString" => *mut AnyObject)?)?,
        screen,
        uptime_secs: None,
        foldable,
        owner_thread_ids: None,
        isolated: None,
        usage_state: None,
        active_thread_id: None,
    })
}

/// A hinge for a foldable device type: iPhone Duo (`…iPhone-Duo…`, or the `V68` model), from
/// Xcode 27.1.
fn device_foldable(device: *mut AnyObject) -> Result<Option<FoldableInfo>> {
    let device_type = send!(device, "deviceType" => *mut AnyObject)?;
    if device_type.is_null() {
        return Ok(None);
    }
    let identifier = objc::string(send!(device_type, "identifier" => *mut AnyObject)?)?;
    Ok(
        (identifier.contains("iPhone-Duo") || identifier.ends_with(".V68"))
            .then(FoldableInfo::flat),
    )
}

/// The display a foldable shows now, for a device whose main screen is `main` pixels, in its
/// boot `instance`: what CoreSimulator's displays say where their power states tell them apart,
/// which follows a fold made anywhere; else the last fold set in this boot by this process or
/// another that shares folds (`Folds`); else the cover, as the device starts.
fn active_display(
    device: &Obj,
    udid: &str,
    main: Option<(u32, u32)>,
    instance: Option<&str>,
) -> FoldDisplay {
    let (powered, orientation) = autoreleasepool(|_| screen::foldable_display_state(device, main));
    if let Some(display) = powered {
        return display;
    }
    if let Some(fold) = folds().get(udid, instance) {
        return fold.display;
    }
    match orientation {
        Some(3 | 4) => FoldDisplay::Inner,
        _ => FoldDisplay::Cover,
    }
}

/// The main screen from the device type: its pixel size and scale.
fn device_screen(device: *mut AnyObject) -> Result<Option<Screen>> {
    let device_type = send!(device, "deviceType" => *mut AnyObject)?;
    if device_type.is_null() {
        return Ok(None);
    }
    let size = send!(device_type, "mainScreenSize" => Size)?;
    // `float` in CoreSimulator (idb's SimDeviceType.h), unlike `mainScreenSize`'s CGFloats: read
    // as a 64-bit CGFloat it would come back as 0 on arm64, and no device would have a screen.
    let scale = send!(device_type, "mainScreenScale" => f32)?;
    if size.width <= 0.0 || scale <= 0.0 {
        return Ok(None);
    }
    let bundle = send!(device_type, "bundle" => *mut AnyObject)?;
    let corner = if bundle.is_null() {
        None
    } else {
        corner_radius(&objc::string(
            send!(bundle, "bundlePath" => *mut AnyObject)?,
        )?)
    };
    Ok(Some(Screen {
        corner_radius_pt: corner,
        ..Screen::from_pixels(size.width as u32, size.height as u32, f64::from(scale))
    }))
}

/// The display corner radius of the device type at `bundle` (a `.simdevicetype`), in points:
/// its chrome's outer corner less the bezel around the screen. Read once per device type.
fn corner_radius(bundle: &str) -> Option<f64> {
    static RADII: std::sync::OnceLock<Mutex<std::collections::HashMap<String, Option<f64>>>> =
        std::sync::OnceLock::new();
    let radii = RADII.get_or_init(Mutex::default);
    if let Some(radius) = radii.lock().get(bundle) {
        return *radius;
    }
    let radius = (|| {
        let profile = std::path::Path::new(bundle).join("Contents/Resources/profile.plist");
        #[expect(
            clippy::disallowed_methods,
            clippy::disallowed_types,
            reason = "run to completion: plutil, which starts nothing"
        )]
        let output = std::process::Command::new("/usr/bin/plutil")
            .args(["-extract", "chromeIdentifier", "raw", "-o", "-"])
            .arg(&profile)
            .output()
            .ok()?;
        let chrome = String::from_utf8(output.stdout).ok()?;
        let name = chrome.trim().rsplit('.').next()?;
        let json = std::fs::read(format!(
            "/Library/Developer/DeviceKit/Chrome/{name}.devicechrome/Contents/Resources/chrome.json"
        ))
        .ok()?;
        chrome_corner_radius(&serde_json::from_slice(&json).ok()?)
    })();
    radii.lock().insert(bundle.to_owned(), radius);
    radius
}

/// The screen's corner radius from a device chrome: the outside border's corner less the bezel.
pub(super) fn chrome_corner_radius(chrome: &serde_json::Value) -> Option<f64> {
    let outer = chrome["paths"]["simpleOutsideBorder"]["cornerRadiusX"].as_f64()?;
    let bezel = chrome["images"]["sizing"]["leftWidth"]
        .as_f64()
        .unwrap_or(0.0);
    (outer > bezel).then_some(outer - bezel)
}

pub fn devices() -> Result<Vec<Device>> {
    let uptimes = uptimes();
    Ok(all_devices()?
        .into_iter()
        .map(|(_, mut device)| {
            device.uptime_secs = uptimes.get(&device.udid.to_ascii_uppercase()).copied();
            device
        })
        .collect())
}

/// Each booted device's uptime by UDID, from the age of its `launchd_sim`, whose arguments name
/// the device's folder.
fn uptimes() -> std::collections::HashMap<String, u64> {
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: ps, which starts nothing"
    )]
    let Ok(output) = std::process::Command::new("/bin/ps")
        .args(["-axo", "etime=,command="])
        .output()
    else {
        return Default::default();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("launchd_sim"))
        .filter_map(|line| {
            let (elapsed, command) = line.trim().split_once(' ')?;
            let udid = command.split("/Devices/").nth(1)?.split('/').next()?;
            Some((
                udid.to_ascii_uppercase(),
                super::hid::elapsed_secs(elapsed)?,
            ))
        })
        .collect()
}

const CONNECTING_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// How often a foldable's session looks at which display is on, so it follows a fold made by
/// another session, another process, Xcode or Device Hub.
const FOLD_SYNC_POLL: Duration = Duration::from_millis(350);

/// What a session shares with its foldable's display watcher: the stream of the display it
/// shows, replaced as the device folds, and the screen it maps touches on.
struct Shown {
    udid: String,
    options: StreamOptions,
    screen: Arc<ScreenMetrics>,
    slot: StreamSlot<screen::Stream>,
    /// The display the slot's stream shows; held across a switch, so two never race.
    display: Mutex<FoldDisplay>,
    /// The device type's main screen in pixels, which tells a foldable's cover from its inner
    /// display.
    main_size: Option<(u32, u32)>,
    /// The boot a foldable was in as the session opened (`boot_instance_id`), which its folds
    /// are kept under: a session lasts one boot.
    instance: Option<String>,
    closed: AtomicBool,
    device: Obj,
}

/// Subscribes `callback` to `stream` of `generation`, `screen` taking each frame first.
fn attach_aspect_callback(
    generation: u64,
    stream: &screen::Stream,
    screen: Arc<ScreenMetrics>,
    callback: FrameCallback,
) {
    let wrapped = wrap_aspect_callback(generation, screen, stream.native_size_reader(), callback);
    stream.subscribe(Box::new(move |frame| wrapped(frame)));
}

impl Shown {
    /// Syncs `ScreenMetrics` with the current stream's upright framebuffer size (including
    /// `uiOrientation` updates from `propertiesChangedCallback` between frames or on unsubscribed
    /// sessions). Only calls into CoreSimulator when no surface has been cached yet.
    fn refresh_native_screen(&self) {
        let needs_objc = self.screen.needs_native_refresh();
        let (generation, native_size) = self.slot.with_stream(|generation, stream| {
            let size = if needs_objc {
                stream.native_size()
            } else {
                stream.cached_native_size()
            };
            (generation, size)
        });
        if let Some((width, height)) = native_size {
            self.screen.apply_native_size(generation, width, height);
        }
    }

    /// Shows the `desired` display, moving every subscriber to its stream.
    fn switch_display(&self, desired: FoldDisplay) -> Result<()> {
        if self.closed.load(Ordering::Acquire) || self.slot.is_closed() {
            return Err(Error::Canceled);
        }
        let mut shown = self.display.lock();
        if *shown == desired {
            drop(shown);
            self.refresh_native_screen();
            return Ok(());
        }
        let Some(display) =
            autoreleasepool(|_| screen::display_for(&self.device, desired, self.main_size))?
        else {
            return Ok(());
        };
        let new_stream = autoreleasepool(|_| screen::Stream::start(display, self.options))?;
        let screen = Arc::clone(&self.screen);
        let replaced = self.slot.replace_with(
            new_stream,
            |generation, stream| screen.on_display_switch(generation, stream.native_size()),
            |generation, stream, callback| {
                attach_aspect_callback(generation, stream, Arc::clone(&screen), callback);
            },
        );
        let old_stream = match replaced {
            Ok(old) => {
                *shown = desired;
                old
            }
            Err(rejected) => {
                drop(shown);
                rejected.stop();
                return Err(Error::Canceled);
            }
        };
        // Off both locks: dropping a stream joins the threads that call the subscribers.
        drop(shown);
        old_stream.stop();
        drop(old_stream);
        Ok(())
    }
}

pub struct Session {
    foldable: bool,
    shown: Arc<Shown>,
    /// Connected on first use: a device can report Booted before its HID service is up, and
    /// the screen should stream meanwhile. Once connected it is kept, even after it breaks, so
    /// a restart shows as an error and the caller reopens the session.
    hid: Mutex<Option<Arc<xpc::Connection>>>,
    /// The vendor-defined HID service a foldable's hinge turns through, connected on the first
    /// fold.
    vendor_hid: Mutex<Option<Arc<xpc::Connection>>>,
    /// The finger's state and where it last was, so a gesture that is cut short is let go there.
    contact: Mutex<(Contact, f64, f64)>,
}

impl Session {
    pub fn open(udid: &str, options: StreamOptions) -> Result<Self> {
        let (object, device) = all_devices()?
            .into_iter()
            .find(|(_, device)| device.udid.eq_ignore_ascii_case(udid))
            .ok_or_else(|| Error::Device(format!("no simulator has the UDID {udid}")))?;
        let mut screen = device.screen.ok_or_else(|| {
            Error::Device(format!(
                "simulator {udid} is not booted (state: {})",
                device.state
            ))
        })?;
        let foldable = device.foldable.is_some();
        let main_size = Some((screen.width_px, screen.height_px));
        let instance = foldable
            .then(|| super::boot_instance_id(&device.udid))
            .flatten();
        let wanted = if foldable {
            active_display(&object, &device.udid, main_size, instance.as_deref())
        } else {
            FoldDisplay::Cover
        };
        // A foldable whose inner display is not there yet shows its cover, and says so, so a
        // later look at its fold switches to the inner display once it is.
        let (shown_display, display) =
            autoreleasepool(|_| screen::display_to_open(&object, wanted, main_size))?.ok_or_else(
                || Error::Framework("the device exposes no display framebuffer".to_owned()),
            )?;
        let stream = autoreleasepool(|_| screen::Stream::start(display, options))?;
        // A foldable's screen is the one of the display it streams, from its framebuffer, now
        // or once it arrives; a non-foldable device also takes its stream's initial orientation
        // so an unsubscribed session opened on a rotated screen starts with matching coordinates.
        let native = stream.native_size();
        if let Some((width, height)) = native {
            if foldable {
                screen = Screen {
                    corner_radius_pt: screen.corner_radius_pt,
                    ..Screen::from_pixels(width, height, screen.scale)
                };
            } else if (width > height) != (screen.width_px > screen.height_px) {
                screen = Screen {
                    corner_radius_pt: screen.corner_radius_pt,
                    ..Screen::from_pixels(screen.height_px, screen.width_px, screen.scale)
                };
            }
        }
        let shown = Arc::new(Shown {
            udid: device.udid,
            options,
            screen: Arc::new(ScreenMetrics::new(screen, foldable && native.is_none())),
            slot: StreamSlot::new(stream),
            display: Mutex::new(shown_display),
            main_size,
            instance,
            closed: AtomicBool::new(false),
            device: object,
        });
        if foldable {
            // Follows a fold made by another session or process, or in Xcode or Device Hub,
            // until the session closes or goes.
            let watched = Arc::downgrade(&shown);
            let watcher = std::thread::Builder::new()
                .name("simulator-fold-sync".into())
                .spawn(move || {
                    while let Some(shown) = watched.upgrade() {
                        if shown.closed.load(Ordering::Acquire) {
                            break;
                        }
                        let desired = active_display(
                            &shown.device,
                            &shown.udid,
                            shown.main_size,
                            shown.instance.as_deref(),
                        );
                        if let Err(error) = shown.switch_display(desired) {
                            tracing::debug!(%error, "could not follow the simulator's fold");
                        }
                        drop(shown);
                        std::thread::sleep(FOLD_SYNC_POLL);
                    }
                });
            if let Err(error) = watcher {
                tracing::warn!(%error, "cannot watch the simulator's fold");
            }
        }
        Ok(Self {
            foldable,
            shown,
            hid: Mutex::new(None),
            vendor_hid: Mutex::new(None),
            contact: Mutex::new((Contact::default(), 0.0, 0.0)),
        })
    }

    /// Shows the display a foldable has on now, before an input or a screenshot.
    fn sync_fold_display(&self) {
        if !self.foldable {
            return;
        }
        let desired = active_display(
            &self.shown.device,
            &self.shown.udid,
            self.shown.main_size,
            self.shown.instance.as_deref(),
        );
        if let Err(error) = self.shown.switch_display(desired) {
            tracing::debug!(%error, "could not follow the simulator's fold");
        }
    }

    fn hid(&self, cancel: &Cancel) -> Result<Arc<xpc::Connection>> {
        cancel.check()?;
        // Another caller may be connecting, for as long as the device takes to start its
        // service: wait for it only until this caller is canceled.
        let mut hid = loop {
            if let Some(hid) = self.hid.try_lock() {
                break hid;
            }
            cancel.sleep(CONNECTING_POLL)?;
        };
        if let Some(connection) = hid.as_ref() {
            return Ok(Arc::clone(connection));
        }
        let connection = Arc::new(xpc::Connection::digitizer(&self.shown.device, cancel)?);
        *hid = Some(Arc::clone(&connection));
        Ok(connection)
    }

    fn vendor_hid(&self, cancel: &Cancel) -> Result<Arc<xpc::Connection>> {
        cancel.check()?;
        let mut vendor_hid = self.vendor_hid.lock();
        if let Some(connection) = vendor_hid.as_ref() {
            return Ok(Arc::clone(connection));
        }
        let connection = Arc::new(xpc::Connection::vendor_defined(&self.shown.device, cancel)?);
        *vendor_hid = Some(Arc::clone(&connection));
        Ok(connection)
    }

    pub fn screen(&self) -> Screen {
        self.shown.refresh_native_screen();
        self.shown.screen.get()
    }

    pub fn subscribe(&self, callback: Box<dyn Fn(Frame) + Send + Sync>) {
        let screen = Arc::clone(&self.shown.screen);
        self.shown
            .slot
            .subscribe_with(callback.into(), |generation, stream, callback| {
                attach_aspect_callback(generation, stream, screen, callback);
            });
    }

    pub fn connect_input(&self, cancel: &Cancel) -> Result<()> {
        self.hid(cancel).map(drop)
    }

    pub fn check_input(&self, cancel: &Cancel) -> Result<()> {
        self.hid(cancel)?.check(cancel)
    }

    /// Sends `message` through the connection the session already has, whatever was canceled:
    /// what lets go of a finger, key or button must reach the device. Without a connection
    /// nothing was pressed.
    fn release(&self, message: &hid::XpcValue) {
        let Some(hid) = self.hid.lock().clone() else {
            return;
        };
        if let Err(error) = hid.send(message, &Cancel::default()) {
            tracing::debug!(%error, "could not let go on the simulator");
        }
    }

    pub fn close(&self) {
        self.shown.closed.store(true, Ordering::Release);
        // No subscriber is kept or moved to another display after this.
        self.shown.slot.close_with(screen::Stream::stop);
        // A pane closed mid-drag leaves no finger down on the device.
        let mut contact = self.contact.lock();
        let (ref mut state, x, y) = *contact;
        if state.touching() {
            let end = state.event(Phase::Up);
            let (screen, target, exif) = self.touch_routing();
            self.release(&hid::touch_message(end, &screen, target, exif, x, y));
        }
    }

    /// Reads `(screen, target, exif_orientation)` consistently for routing a touch, syncing
    /// `ScreenMetrics` against the stream's cached size & `uiOrientation` first so normalization
    /// and EXIF un-rotation never disagree.
    fn touch_routing(&self) -> (Screen, u64, i32) {
        let is_inner = self.foldable && *self.shown.display.lock() == FoldDisplay::Inner;
        let (generation, native_size, target, exif) =
            self.shown.slot.with_stream(|generation, stream| {
                let (native_size, target, exif) = stream.touch_routing(is_inner);
                (generation, native_size, target, exif)
            });
        if let Some((width, height)) = native_size {
            self.shown
                .screen
                .apply_native_size(generation, width, height);
        }
        (self.shown.screen.get(), target, exif)
    }

    pub fn snapshot(&self, cancel: &Cancel) -> Result<Frame> {
        // After a restart the display still hands out its last surface; the input connection is
        // what notices the device went away, so a stale picture is an error, not a screenshot.
        self.hid(cancel)?.check(cancel)?;
        self.capture_screen()
    }

    /// The current screen at full resolution, without asking the input service first.
    pub fn capture_screen(&self) -> Result<Frame> {
        self.sync_fold_display();
        let (generation, frame) = self
            .shown
            .slot
            .with_stream(|generation, stream| Ok::<_, Error>((generation, stream.snapshot()?)))?;
        self.shown
            .screen
            .apply_native_size(generation, frame.width, frame.height);
        Ok(frame)
    }

    pub fn touch(&self, phase: Phase, x: f64, y: f64, cancel: &Cancel) -> Result<()> {
        self.sync_fold_display();
        let (screen, target, exif) = self.touch_routing();
        let mut contact = self.contact.lock();
        let was_touching = contact.0.touching();
        let event = contact.0.event(phase);
        contact.1 = x;
        contact.2 = y;
        let sent = self.hid(cancel).and_then(|hid| {
            hid.send(
                &hid::touch_message(event, &screen, target, exif, x, y),
                cancel,
            )
        });
        if sent.is_err() {
            // The gesture is lost; a finger that may be down is lifted where it was, and the
            // next touch starts a new one.
            if was_touching || phase != Phase::Up {
                let mut lift = Contact::default();
                lift.event(Phase::Down);
                self.release(&hid::touch_message(
                    lift.event(Phase::Up),
                    &screen,
                    target,
                    exif,
                    x,
                    y,
                ));
            }
            contact.0 = Contact::default();
        }
        sent
    }

    pub fn press(&self, stroke: Keystroke, cancel: &Cancel) -> Result<()> {
        let connection = self.hid(cancel)?;
        // A stroke cut short lets go of each key it may have put down.
        hid::press(
            stroke,
            |usage, down| connection.send(&hid::key_message(usage, down), cancel),
            |usage| self.release(&hid::key_message(usage, false)),
        )?;
        std::thread::sleep(std::time::Duration::from_millis(10));
        Ok(())
    }

    pub fn button(&self, button: Button, cancel: &Cancel) -> Result<()> {
        let (Some(down), Some(up)) = (
            hid::button_message(button, true),
            hid::button_message(button, false),
        ) else {
            return Err(Error::Input(
                "Back is only available on Android emulators".into(),
            ));
        };
        let hid = self.hid(cancel)?;
        // The press may have gone out even when its send failed or was canceled, so the button
        // is always let go.
        let pressed = hid
            .send(&down, cancel)
            .and_then(|()| cancel.sleep(hid::TAP_HOLD));
        hid.send(&up, &Cancel::default())?;
        pressed
    }

    /// Turns the device a quarter turn with `devicectl`; its frames then come turned, and the
    /// screen turns with them. iPhone Duo is refused: it turns with its fold.
    pub fn rotate(&self, direction: RotationDirection, cancel: &Cancel) -> Result<()> {
        super::rotate_ios(
            std::path::Path::new(super::XCRUN),
            &self.shown.udid,
            self.foldable,
            direction,
            cancel,
        )
    }

    /// Opens an iPhone Duo's hinge to `angle` degrees through its vendor-defined HID service,
    /// and shows the display that angle turns on.
    pub fn fold(&self, angle: f64, cancel: &Cancel) -> Result<()> {
        if !self.foldable {
            return Err(Error::Input(
                "folding is only supported on foldable devices such as iPhone Duo".into(),
            ));
        }
        let message = hid::vendor_defined_message(
            hid::DUO_HINGE_USAGE_PAGE,
            hid::DUO_HINGE_USAGE,
            0,
            xpc::serialize_duo_hinge_payload(angle)?,
        );
        self.vendor_hid(cancel)?.send(&message, cancel)?;
        let display = display_for(angle);
        folds().remember(
            &self.shown.udid,
            Fold { angle, display },
            self.shown.instance.as_deref(),
        );
        self.shown.switch_display(display)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

// Session is Send + Sync through its parts; this keeps it that way.
const _: fn() = || {
    fn assert<T: Send + Sync>() {}
    assert::<Session>();
};
