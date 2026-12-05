//! How the main window fits a display whose shape intrudes on it: rounded
//! corners and a camera housing, as on the MacBook Pro with PROLED XDR
//! Display.
//!
//! macOS full screen keeps a window below the band beside the camera and
//! fills that band with black. River Pilot uses macOS full screen unless
//! `set_edge_to_edge_full_screen(true)` opts in to "edge to edge" on such a
//! display: the window covers the whole screen, the menu bar and Dock
//! hide, and the interface draws its title bar in the band around the
//! camera. That full screen has no Space of its own.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

/// Whether full screen goes edge to edge on a display with a camera
/// housing. Off until the interface applies its saved preference at
/// startup.
static EDGE_TO_EDGE: AtomicBool = AtomicBool::new(false);

#[tauri::command]
pub fn set_edge_to_edge_full_screen(enabled: bool) {
    EDGE_TO_EDGE.store(enabled, Ordering::Relaxed);
}

/// What the interface needs to lay itself out around the display's shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowFit {
    corners: DisplayCorners,
    full_screen: FullScreen,
    /// The band beside the camera, while the window covers it.
    band: Option<Band>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum FullScreen {
    #[default]
    None,
    /// macOS full screen, in its own Space.
    Native,
    /// The window covers the whole screen, band included.
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "only macOS goes edge to edge")
    )]
    Edge,
}

/// The radius, in points, of the rounded display corner each bottom corner
/// of the window sits in, or 0 where it sits anywhere else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
struct DisplayCorners {
    left: f64,
    right: f64,
}

/// The band at the top of the display beside the camera housing, in points
/// from the window's top left corner.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Band {
    height: f64,
    /// Where the camera housing starts and ends.
    island_left: f64,
    island_right: f64,
}

#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(
        dead_code,
        reason = "only macOS reports display corners and camera housings"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}

#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(
        dead_code,
        reason = "only macOS reports display corners and camera housings"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct Size {
    width: f64,
    height: f64,
}

#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(
        dead_code,
        reason = "only macOS reports display corners and camera housings"
    )
)]
/// A Cocoa rectangle: origin at the bottom left, y increasing upward, in
/// the global coordinates that window and screen frames share.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct Rect {
    origin: Point,
    size: Size,
}

#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(
        dead_code,
        reason = "only macOS reports display corners and camera housings"
    )
)]
impl Rect {
    fn max_x(self) -> f64 {
        self.origin.x + self.size.width
    }

    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "only macOS measures the menu bar")
    )]
    fn max_y(self) -> f64 {
        self.origin.y + self.size.height
    }
}

#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(
        dead_code,
        reason = "only macOS reports display corners and camera housings"
    )
)]
fn bottom_corners(window: Rect, screen: Rect, radius: f64) -> DisplayCorners {
    // Frames are in points; a zoomed or full-screen window lands exactly on
    // the screen's edges, and a hand-placed one rarely within a point.
    let near = |a: f64, b: f64| (a - b).abs() < 1.0;
    if radius <= 0.0 || !near(window.origin.y, screen.origin.y) {
        return DisplayCorners::default();
    }
    let corner = |at: bool| if at { radius } else { 0.0 };
    DisplayCorners {
        left: corner(near(window.origin.x, screen.origin.x)),
        right: corner(near(window.max_x(), screen.max_x())),
    }
}

#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(
        dead_code,
        reason = "only macOS reports display corners and camera housings"
    )
)]
/// The band of `height` points whose usable areas beside the camera are
/// `left` and `right`, relative to `window`. Without both areas the camera
/// position is unknown, so the band is reported with no island at its
/// middle.
fn band(window: Rect, height: f64, left: Rect, right: Rect) -> Band {
    let (island_left, island_right) = if left.size.width > 0.0 && right.size.width > 0.0 {
        (left.max_x(), right.origin.x)
    } else {
        let middle = window.origin.x + window.size.width / 2.0;
        (middle, middle)
    };
    Band {
        height,
        island_left: island_left - window.origin.x,
        island_right: island_right - window.origin.x,
    }
}

#[cfg(target_os = "macos")]
pub use macos::{fit_window_corners, install, leave_edge_to_edge};

#[cfg(target_os = "macos")]
#[tauri::command]
pub async fn window_fit(window: tauri::WebviewWindow) -> Result<WindowFit, String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    let target = window.clone();
    window
        .run_on_main_thread(move || {
            drop(send.send(macos::fit(&target)));
        })
        .map_err(|error| error.to_string())?;
    receive.await.map_err(|error| error.to_string())?
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub async fn window_fit(window: tauri::WebviewWindow) -> Result<WindowFit, String> {
    let full_screen = if window.is_fullscreen().map_err(|error| error.to_string())? {
        FullScreen::Native
    } else {
        FullScreen::None
    };
    Ok(WindowFit {
        full_screen,
        ..WindowFit::default()
    })
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    };

    use anyhow::{Context, Result, bail};
    use objc2::{
        Encode, Encoding, ffi,
        runtime::{AnyClass, AnyObject, Imp, Sel},
        sel,
    };
    use tracing::error;

    use super::{EDGE_TO_EDGE, FullScreen, Point, Rect, Size, WindowFit, band, bottom_corners};

    // SAFETY: these match the layout and encoding of CGPoint, CGSize,
    // CGRect, and NSEdgeInsets.
    unsafe impl Encode for Point {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    // SAFETY: see `Point`.
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }
    // SAFETY: see `Point`.
    unsafe impl Encode for Rect {
        const ENCODING: Encoding = Encoding::Struct("CGRect", &[Point::ENCODING, Size::ENCODING]);
    }

    #[derive(Clone, Copy)]
    #[repr(C)]
    struct EdgeInsets {
        top: f64,
        left: f64,
        bottom: f64,
        right: f64,
    }

    // SAFETY: see `Point`.
    unsafe impl Encode for EdgeInsets {
        const ENCODING: Encoding = Encoding::Struct("NSEdgeInsets", &[f64::ENCODING; 4]);
    }

    /// `NSWindowStyleMaskFullScreen`.
    const FULL_SCREEN_STYLE: u64 = 1 << 14;

    /// The main window, whose `toggleFullScreen:` goes edge to edge, and
    /// the address of its NSWindow.
    static MAIN: OnceLock<(tauri::WebviewWindow, usize)> = OnceLock::new();
    /// `toggleFullScreen:` as the window's class had it before `install`.
    static ORIGINAL: OnceLock<ToggleFullScreen> = OnceLock::new();

    type ToggleFullScreen = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
    /// The main window covers the screen edge to edge.
    static EDGE: AtomicBool = AtomicBool::new(false);
    /// The height, in points, of the menu bar on the display the window
    /// went edge to edge on, read just before the menu bar auto-hid. The
    /// system centers the camera's island in it, which can be taller than
    /// the camera housing (45 pt beside a 40 pt housing on the MacBook Pro
    /// with PROLED XDR Display).
    static MENU_BAR_HEIGHT: AtomicU64 = AtomicU64::new(0);
    /// The window's own corner radius before `fit_window_corners` changed it.
    static DEFAULT_CORNER_RADIUS: AtomicU64 = AtomicU64::new(0);

    /// Routes the main window's `toggleFullScreen:` — sent by the green
    /// window button, the Enter Full Screen menu item, and its shortcut —
    /// through `toggle_full_screen`. Call once, on the main thread.
    pub fn install(window: &tauri::WebviewWindow) -> Result<()> {
        let ns_window = window.ns_window().context("Reaching the main NSWindow")?;
        // SAFETY: `ns_window` is the live main window, so its class is live.
        let class: &AnyClass =
            unsafe { &*ffi::object_getClass(ns_window.cast::<AnyObject>().cast_const()) };
        let selector = sel!(toggleFullScreen:);
        let Some(method) = class.instance_method(selector) else {
            bail!("The main window has no toggleFullScreen:");
        };
        // SAFETY: `toggleFullScreen:` takes the window, its selector, and the
        // sender, and returns nothing.
        let original =
            unsafe { std::mem::transmute::<Imp, ToggleFullScreen>(method.implementation()) };
        if ORIGINAL.set(original).is_err() {
            bail!("The full-screen override is already installed");
        }
        // SAFETY: replacing the method on the window's own class (tao's
        // NSWindow subclass) leaves NSWindow untouched. The replacement has
        // the same signature and calls `original` for everything it does
        // not handle.
        unsafe {
            ffi::class_replaceMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                std::mem::transmute::<ToggleFullScreen, Imp>(toggle_full_screen),
                c"v@:@".as_ptr(),
            );
        }
        // SAFETY: `ns_window` is the live main window.
        let ns: &AnyObject = unsafe { &*ns_window.cast::<AnyObject>() };
        if let Some(radius) = window_corner_radius(ns) {
            DEFAULT_CORNER_RADIUS.store(radius.to_bits(), Ordering::Relaxed);
        }
        if MAIN.set((window.clone(), ns_window as usize)).is_err() {
            bail!("The main window is already registered");
        }
        Ok(())
    }

    unsafe extern "C-unwind" fn toggle_full_screen(
        this: *mut AnyObject,
        cmd: Sel,
        sender: *mut AnyObject,
    ) {
        if let Some(window) = main_window(this)
            // SAFETY: `this` is the live main window receiving this message
            // on the main thread.
            && toggle_edge_to_edge(window, unsafe { &*this })
        {
            return;
        }
        if let Some(original) = ORIGINAL.get() {
            // SAFETY: `original` is the class's previous implementation of
            // this very selector, called with the arguments it received.
            unsafe { original(this, cmd, sender) };
        }
    }

    /// Leaves or enters edge-to-edge full screen; false leaves the toggle
    /// to macOS.
    fn toggle_edge_to_edge(window: &tauri::WebviewWindow, ns_window: &AnyObject) -> bool {
        if EDGE.load(Ordering::Relaxed) {
            leave_edge_to_edge(window);
            return true;
        }
        if !EDGE_TO_EDGE.load(Ordering::Relaxed) || native_full_screen(ns_window) {
            return false;
        }
        let Some(screen) = screen(ns_window) else {
            return false;
        };
        if safe_area(screen).top <= 0.0 {
            return false;
        }
        // The menu bar is still showing; it auto-hides once edge to edge.
        let menu_bar = frame(screen).max_y() - visible_frame(screen).max_y();
        MENU_BAR_HEIGHT.store(menu_bar.max(0.0).to_bits(), Ordering::Relaxed);
        // Set first: the resize this causes has the interface read `fit`.
        EDGE.store(true, Ordering::Relaxed);
        if let Err(error) = window.set_simple_fullscreen(true) {
            EDGE.store(false, Ordering::Relaxed);
            error!(%error, "entering edge-to-edge full screen");
            return false;
        }
        hide_menu_bar();
        true
    }

    /// `NSApplicationPresentationHideDock | NSApplicationPresentationHideMenuBar`.
    const HIDE_DOCK_AND_MENU_BAR: u64 = (1 << 1) | (1 << 3);

    /// Keeps the menu bar hidden while the window covers the band it lives
    /// in. Simple full screen only auto-hides it, and on a display with a
    /// camera housing the pointer anywhere in the band brings it back over
    /// the title bar, which then takes no clicks. Leaving full screen
    /// restores the options simple full screen saved.
    fn hide_menu_bar() {
        // SAFETY: `sharedApplication` returns the live NSApplication;
        // `setPresentationOptions:` takes NSApplicationPresentationOptions
        // (NSUInteger), and hiding the menu bar requires hiding the Dock.
        unsafe {
            let app: *mut AnyObject =
                objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
            let () = objc2::msg_send![app, setPresentationOptions: HIDE_DOCK_AND_MENU_BAR];
        }
    }

    /// Returns the window from edge-to-edge full screen to its saved frame.
    pub fn leave_edge_to_edge(window: &tauri::WebviewWindow) {
        if !EDGE.swap(false, Ordering::Relaxed) {
            return;
        }
        if let Err(error) = window.set_simple_fullscreen(false) {
            error!(%error, "leaving edge-to-edge full screen");
        }
    }

    /// The window's corner radius, from NSWindow's private `_cornerRadius`;
    /// AppKit has no public API for it.
    fn window_corner_radius(ns_window: &AnyObject) -> Option<f64> {
        let getter = sel!(_cornerRadius);
        let setter = sel!(_setCornerRadius:);
        // SAFETY: `respondsToSelector:` takes a selector and returns BOOL.
        let supported: bool = unsafe {
            objc2::msg_send![ns_window, respondsToSelector: getter]
                && objc2::msg_send![ns_window, respondsToSelector: setter]
        };
        // SAFETY: `_cornerRadius` exists on this NSWindow and returns CGFloat.
        supported.then(|| unsafe { objc2::msg_send![ns_window, _cornerRadius] })
    }

    /// Rounds the main window's corners like the display's while its bottom
    /// corners sit in the display's rounded corners, so its outline follows
    /// the screen's edge instead of being cut off by it; restores its own
    /// radius elsewhere. Call on the main thread when the window moves or
    /// resizes.
    pub fn fit_window_corners(window: &tauri::WebviewWindow) {
        let Ok(ns_window) = window.ns_window() else {
            return;
        };
        if main_window(ns_window.cast()).is_none() {
            return;
        }
        // SAFETY: `ns_window` is the live main window, on the main thread.
        let ns_window: &AnyObject = unsafe { &*ns_window.cast::<AnyObject>() };
        let (Some(current), Some(screen)) = (window_corner_radius(ns_window), screen(ns_window))
        else {
            return;
        };
        let display = corner_radius(screen);
        let corners = bottom_corners(frame(ns_window), frame(screen), display);
        let wanted = if corners.left > 0.0 && corners.right > 0.0 {
            // The display's own radius (31 pt on the MacBook Pro with
            // PROLED XDR Display), as calibrated on the device.
            display
        } else {
            f64::from_bits(DEFAULT_CORNER_RADIUS.load(Ordering::Relaxed))
        };
        if wanted >= 0.0 && (wanted - current).abs() > f64::EPSILON {
            // SAFETY: `_setCornerRadius:` exists on this NSWindow and takes
            // CGFloat.
            let () = unsafe { objc2::msg_send![ns_window, _setCornerRadius: wanted] };
        }
    }

    /// The registered main window, when `ns_window` is it.
    fn main_window(ns_window: *const AnyObject) -> Option<&'static tauri::WebviewWindow> {
        MAIN.get()
            .filter(|(_, main)| *main == ns_window as usize)
            .map(|(window, _)| window)
    }

    fn native_full_screen(ns_window: &AnyObject) -> bool {
        // SAFETY: `styleMask` returns NSWindowStyleMask (NSUInteger).
        let style: u64 = unsafe { objc2::msg_send![ns_window, styleMask] };
        style & FULL_SCREEN_STYLE != 0
    }

    fn screen(ns_window: &AnyObject) -> Option<&AnyObject> {
        // SAFETY: `screen` returns the NSScreen the window is mostly on, or
        // nil; a non-null one is live while the window holds it.
        unsafe {
            let screen: *mut AnyObject = objc2::msg_send![ns_window, screen];
            screen.as_ref()
        }
    }

    fn safe_area(screen: &AnyObject) -> EdgeInsets {
        // SAFETY: `safeAreaInsets` returns NSEdgeInsets.
        unsafe { objc2::msg_send![screen, safeAreaInsets] }
    }

    fn visible_frame(screen: &AnyObject) -> Rect {
        // SAFETY: `visibleFrame` on NSScreen returns CGRect.
        unsafe { objc2::msg_send![screen, visibleFrame] }
    }

    fn frame(object: &AnyObject) -> Rect {
        // SAFETY: `frame` on NSWindow and NSScreen returns CGRect.
        unsafe { objc2::msg_send![object, frame] }
    }

    /// The display corner radius; AppKit has no public API for it, so this
    /// reads NSScreen's private `_cornerRadius` (0 on rectangular displays).
    fn corner_radius(screen: &AnyObject) -> f64 {
        let selector = sel!(_cornerRadius);
        // SAFETY: `respondsToSelector:` takes a selector and returns BOOL.
        let supported: bool = unsafe { objc2::msg_send![screen, respondsToSelector: selector] };
        if !supported {
            return 0.0;
        }
        // SAFETY: `_cornerRadius` exists on this NSScreen and returns CGFloat.
        unsafe { objc2::msg_send![screen, _cornerRadius] }
    }

    pub fn fit(window: &tauri::WebviewWindow) -> Result<WindowFit, String> {
        let ns_window = window.ns_window().map_err(|error| error.to_string())?;
        // SAFETY: `ns_window` is this window's live NSWindow, and this runs
        // on the main thread that owns it.
        let ns_window: &AnyObject = unsafe { &*ns_window.cast::<AnyObject>() };
        let edge = EDGE.load(Ordering::Relaxed) && main_window(ns_window).is_some();
        let full_screen = if edge {
            FullScreen::Edge
        } else if native_full_screen(ns_window) {
            FullScreen::Native
        } else {
            FullScreen::None
        };
        let Some(screen) = screen(ns_window) else {
            return Ok(WindowFit {
                full_screen,
                ..WindowFit::default()
            });
        };
        let window_frame = frame(ns_window);
        let corners = bottom_corners(window_frame, frame(screen), corner_radius(screen));
        // A window can leave the camera's display while edge to edge, as
        // when the lid closes on an external monitor; then it has no band.
        let top = safe_area(screen).top;
        let band = (edge && top > 0.0).then(|| {
            // SAFETY: both return CGRect, the zero rectangle on a display
            // with no camera housing.
            let (left, right): (Rect, Rect) = unsafe {
                (
                    objc2::msg_send![screen, auxiliaryTopLeftArea],
                    objc2::msg_send![screen, auxiliaryTopRightArea],
                )
            };
            let menu_bar = f64::from_bits(MENU_BAR_HEIGHT.load(Ordering::Relaxed));
            band(window_frame, top.max(menu_bar), left, right)
        });
        Ok(WindowFit {
            corners,
            full_screen,
            band,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            origin: Point { x, y },
            size: Size { width, height },
        }
    }

    #[test]
    fn full_screen_is_native_until_edge_to_edge_is_chosen() {
        assert!(!EDGE_TO_EDGE.load(Ordering::Relaxed));
    }

    #[test]
    fn full_screen_window_sits_in_both_bottom_corners() {
        let screen = rect(0.0, 0.0, 1736.0, 1133.0);
        let window = rect(0.0, 0.0, 1736.0, 1093.0);
        let corners = bottom_corners(window, screen, 31.0);
        assert_eq!(
            corners,
            DisplayCorners {
                left: 31.0,
                right: 31.0
            }
        );
    }

    #[test]
    fn window_tiled_to_one_side_sits_in_one_corner() {
        let screen = rect(1736.0, -307.0, 2560.0, 1440.0);
        let window = rect(3016.0, -307.0, 1280.0, 1440.0);
        let corners = bottom_corners(window, screen, 12.0);
        assert_eq!(
            corners,
            DisplayCorners {
                left: 0.0,
                right: 12.0
            }
        );
    }

    #[test]
    fn window_above_the_bottom_edge_or_on_a_square_display_is_clear() {
        let screen = rect(0.0, 0.0, 1736.0, 1133.0);
        let above_dock = rect(0.0, 70.0, 1736.0, 1018.0);
        assert_eq!(
            bottom_corners(above_dock, screen, 31.0),
            DisplayCorners::default()
        );
        assert_eq!(
            bottom_corners(screen, screen, 0.0),
            DisplayCorners::default()
        );
    }

    #[test]
    fn band_places_the_island_relative_to_the_window() {
        // The PROLED panel: 838.5 pt usable on each side of a 59 pt island.
        let window = rect(0.0, 0.0, 1736.0, 1133.0);
        let left = rect(0.0, 1093.0, 838.5, 40.0);
        let right = rect(897.5, 1093.0, 838.5, 40.0);
        let measured = band(window, 40.0, left, right);
        assert_eq!(
            measured,
            Band {
                height: 40.0,
                island_left: 838.5,
                island_right: 897.5,
            }
        );
        let on_second_display = rect(1736.0, 0.0, 1736.0, 1133.0);
        let shifted = |r: Rect| rect(r.origin.x + 1736.0, r.origin.y, r.size.width, r.size.height);
        assert_eq!(
            band(on_second_display, 40.0, shifted(left), shifted(right)),
            measured
        );
    }

    #[test]
    fn band_without_camera_areas_has_no_island() {
        let window = rect(0.0, 0.0, 1000.0, 800.0);
        let none = rect(0.0, 0.0, 0.0, 0.0);
        let measured = band(window, 24.0, none, none);
        assert_eq!(measured.island_left, 500.0);
        assert_eq!(measured.island_right, 500.0);
    }
}
