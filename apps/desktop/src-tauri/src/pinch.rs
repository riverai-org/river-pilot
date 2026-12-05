//! A two-finger pinch on a Linux touchpad. WebKitGTK keeps it from the page
//! and magnifies the whole window with it instead, up to three times, so
//! the enlarged image and diagram (`ZoomLightbox.tsx`) never zoomed with
//! one. The web view takes each pinch before WebKit's own zoom gesture and
//! hands it to the page, which replays it as the gesture events WebKit sends
//! on macOS (`touchpadPinch.ts`). The window no longer magnifies, as it never
//! does on macOS.
//!
//! A pinch goes to the page in the web view's own pixels, with the web
//! view's width, and the page turns them into CSS pixels by its own width.
//! WebKitGTK scales CSS pixels by the window's zoom and by the desktop's font
//! DPI, which `zoom_level` leaves out, so only the page knows the whole scale.

use anyhow::{Context, Result};
use gtk::gdk;
use gtk::glib::{self, translate::ToGlibPtr};
use gtk::prelude::*;
use serde::Serialize;
use tauri::{Emitter, Manager};
use tracing::error;

/// The event the page replays (`touchpadPinch.ts`).
pub const EVENT: &str = "river-pilot-touchpad-pinch";

/// One step of a pinch, at the pointer, in the web view's own pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Pinch {
    phase: Phase,
    /// The scale since the fingers came down.
    scale: f64,
    x: f64,
    y: f64,
    /// The web view's width, which is the page's `innerWidth` in these pixels.
    width: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Begin,
    Update,
    End,
    Cancel,
}

impl Pinch {
    /// The pinch GDK reports: `phase` one of its touchpad gesture phases,
    /// and `x`, `y` in the pixels of a web view `width` of them wide. None
    /// for a phase GDK does not define.
    fn new(phase: i8, scale: f64, x: f64, y: f64, width: f64) -> Option<Pinch> {
        let phase = match i32::from(phase) {
            gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_BEGIN => Phase::Begin,
            gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_UPDATE => Phase::Update,
            gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_END => Phase::End,
            gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_CANCEL => Phase::Cancel,
            _ => return None,
        };
        Some(Pinch {
            phase,
            scale,
            x,
            y,
            width,
        })
    }
}

/// Hands every two-finger touchpad pinch over the main window's web view to
/// the page. GTK runs a widget's `event` handlers before the controllers in
/// its bubble phase, where WebKit's zoom gesture waits, so taking the pinch
/// there keeps it from WebKit.
pub fn forward(window: &tauri::WebviewWindow) -> Result<()> {
    let app = window.app_handle().clone();
    window
        .with_webview(move |webview| {
            webview.inner().connect_event(move |view, event| {
                let Some(touchpad) = event.downcast_ref::<gdk::EventTouchpadPinch>() else {
                    return glib::Propagation::Proceed;
                };
                // gdk-rs reads the phase as a bool, so it is read from GDK's own record.
                let raw: *const gdk::ffi::GdkEventTouchpadPinch = touchpad.to_glib_none().0;
                // SAFETY: `raw` points at the record of the touchpad pinch event
                // GTK is delivering, alive for this call.
                let phase = unsafe { (*raw).phase };
                let (x, y) = touchpad.position();
                if touchpad.n_fingers() == 2
                    && let Some(pinch) = Pinch::new(
                        phase,
                        touchpad.scale(),
                        x,
                        y,
                        f64::from(view.allocated_width()),
                    )
                    && let Err(error) = app.emit(EVENT, pinch)
                {
                    error!(%error, "forwarding a touchpad pinch to the page");
                }
                glib::Propagation::Stop
            });
        })
        .context("Reaching the main webview to forward touchpad pinches")
}

/// Input a desktop test delivers to the web view as GTK would from a
/// device, at `x`, `y` in the page's CSS pixels of a page `width` of them
/// wide (its `innerWidth`), so it reaches WebKit and the handlers above the
/// way a touchpad's, a mouse's or a keyboard's does. Or the desktop's font
/// DPI, which WebKitGTK scales the page by.
#[cfg(feature = "desktop-test")]
#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TestInput {
    /// A two-finger touchpad pinch step: `phase` is begin, update, end or cancel.
    Pinch {
        phase: String,
        scale: f64,
        x: f64,
        y: f64,
        width: f64,
    },
    /// A turn of a notched wheel by one notch (`smooth` false; `dy` gives its
    /// direction), or a two-finger touchpad scroll by `dy` (`smooth` true).
    Wheel {
        dy: f64,
        smooth: bool,
        ctrl: bool,
        x: f64,
        y: f64,
        width: f64,
    },
    /// GTK's `gtk-xft-dpi`, in dots per inch.
    FontDpi { dpi: f64 },
    /// A press of the primary mouse button at `x`, `y`, a drag to `toX`,
    /// `toY`, and its release there.
    #[serde(rename_all = "camelCase")]
    Drag {
        x: f64,
        y: f64,
        to_x: f64,
        to_y: f64,
        width: f64,
    },
    /// A press and release of the key GDK names `key` (`e`, `Return`),
    /// with Control and Shift held as asked, which GTK hands to the
    /// window's focus, the web view (`frame_keys.rs`).
    Key {
        key: String,
        ctrl: bool,
        shift: bool,
    },
}

#[cfg(feature = "desktop-test")]
#[tauri::command]
pub fn test_gdk_input(
    window: tauri::WebviewWindow,
    input: TestInput,
) -> std::result::Result<(), String> {
    window
        .with_webview(move |webview| {
            if let Err(error) = deliver(&webview.inner(), &input) {
                error!(error = %format!("{error:#}"), ?input, "delivering test input");
            }
        })
        .map_err(|error| error.to_string())
}

#[cfg(feature = "desktop-test")]
fn deliver(view: &webkit2gtk::WebView, input: &TestInput) -> Result<()> {
    use gtk::glib::translate::ToGlibPtrMut;

    let (x, y, width) = match input {
        TestInput::Pinch { x, y, width, .. } | TestInput::Wheel { x, y, width, .. } => {
            (*x, *y, *width)
        }
        TestInput::Drag {
            x,
            y,
            to_x,
            to_y,
            width,
        } => return deliver_drag(view, (*x, *y), (*to_x, *to_y), *width),
        TestInput::Key { key, ctrl, shift } => return deliver_key(view, key, *ctrl, *shift),
        TestInput::FontDpi { dpi } => {
            let settings = gtk::Settings::default().context("no GTK settings")?;
            // GTK counts it in 1024ths of a dot per inch.
            settings.set_gtk_xft_dpi((dpi * 1024.0).round() as i32);
            return Ok(());
        }
    };
    let target = view.window().context("the web view is not realized")?;
    let pointer = gdk::Display::default()
        .and_then(|display| display.default_seat())
        .and_then(|seat| seat.pointer())
        .context("no pointer device")?;
    anyhow::ensure!(width > 0.0, "a page {width} pixels wide");
    let pixels = f64::from(view.allocated_width()) / width;
    let (x, y) = (x * pixels, y * pixels);
    // Whole pixels: GDK reports a device's position as a double, but the
    // root origin only in whole pixels.
    let (root_x, root_y) = target.root_coords(x as i32, y as i32);
    let mut event = match input {
        TestInput::Pinch { phase, scale, .. } => {
            let phase = match phase.as_str() {
                "begin" => gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_BEGIN,
                "update" => gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_UPDATE,
                "end" => gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_END,
                "cancel" => gdk::ffi::GDK_TOUCHPAD_GESTURE_PHASE_CANCEL,
                other => anyhow::bail!("no pinch phase {other}"),
            };
            let mut event = gdk::Event::new(gdk::EventType::TouchpadPinch);
            let touchpad = event
                .downcast_mut::<gdk::EventTouchpadPinch>()
                .context("a new touchpad pinch event")?;
            let raw: *mut gdk::ffi::GdkEventTouchpadPinch = touchpad.to_glib_none_mut().0;
            // SAFETY: `raw` is the new event's own touchpad pinch record. The
            // window reference given here is the event's, which freeing it drops.
            unsafe {
                (*raw).window = target.to_glib_full();
                (*raw).phase = i8::try_from(phase).context("pinch phase")?;
                (*raw).n_fingers = 2;
                (*raw).time = gtk::current_event_time();
                (*raw).x = x;
                (*raw).y = y;
                (*raw).x_root = f64::from(root_x);
                (*raw).y_root = f64::from(root_y);
                (*raw).scale = *scale;
            }
            event
        }
        TestInput::Wheel {
            dy, smooth, ctrl, ..
        } => {
            let mut event = gdk::Event::new(gdk::EventType::Scroll);
            let scroll = event
                .downcast_mut::<gdk::EventScroll>()
                .context("a new scroll event")?;
            let raw: *mut gdk::ffi::GdkEventScroll = scroll.to_glib_none_mut().0;
            // SAFETY: `raw` is the new event's own scroll record. The window
            // reference given here is the event's, which freeing it drops.
            unsafe {
                (*raw).window = target.to_glib_full();
                (*raw).time = gtk::current_event_time();
                (*raw).x = x;
                (*raw).y = y;
                (*raw).x_root = f64::from(root_x);
                (*raw).y_root = f64::from(root_y);
                (*raw).state = if *ctrl { gdk::ffi::GDK_CONTROL_MASK } else { 0 };
                if *smooth {
                    (*raw).direction = gdk::ffi::GDK_SCROLL_SMOOTH;
                    (*raw).delta_y = *dy;
                } else {
                    (*raw).direction = if *dy < 0.0 {
                        gdk::ffi::GDK_SCROLL_UP
                    } else {
                        gdk::ffi::GDK_SCROLL_DOWN
                    };
                }
            }
            event
        }
        TestInput::FontDpi { .. } | TestInput::Drag { .. } | TestInput::Key { .. } => {
            anyhow::bail!("not a pinch or a wheel")
        }
    };
    event.set_device(Some(&pointer));
    event.set_source_device(Some(&pointer));
    // Queued, as a device's events are, so GTK's main loop dispatches it after
    // this closure returns, not inside tauri's handling of `with_webview`.
    event.put();
    Ok(())
}

/// A drag of the primary mouse button from `from` to `to`, in the page's
/// CSS pixels of a page `width` of them wide: a press, the pointer's moves
/// with the button held, and the release, queued as a mouse's are.
#[cfg(feature = "desktop-test")]
fn deliver_drag(
    view: &webkit2gtk::WebView,
    from: (f64, f64),
    to: (f64, f64),
    width: f64,
) -> Result<()> {
    use gtk::glib::translate::ToGlibPtrMut;

    /// The moves between the press and the release.
    const STEPS: u32 = 8;
    let target = view.window().context("the web view is not realized")?;
    let pointer = gdk::Display::default()
        .and_then(|display| display.default_seat())
        .and_then(|seat| seat.pointer())
        .context("no pointer device")?;
    anyhow::ensure!(width > 0.0, "a page {width} pixels wide");
    let pixels = f64::from(view.allocated_width()) / width;
    let at = |step: u32| {
        let share = f64::from(step) / f64::from(STEPS);
        let x = (from.0 + (to.0 - from.0) * share) * pixels;
        let y = (from.1 + (to.1 - from.1) * share) * pixels;
        let (root_x, root_y) = target.root_coords(x as i32, y as i32);
        (x, y, f64::from(root_x), f64::from(root_y))
    };
    let mut events = Vec::new();
    for (kind, step) in [
        (gdk::EventType::ButtonPress, 0),
        (gdk::EventType::ButtonRelease, STEPS),
    ] {
        let (x, y, x_root, y_root) = at(step);
        let mut event = gdk::Event::new(kind);
        let button = event
            .downcast_mut::<gdk::EventButton>()
            .context("a new button event")?;
        let raw: *mut gdk::ffi::GdkEventButton = button.to_glib_none_mut().0;
        // SAFETY: `raw` is the new event's own button record. The window
        // reference given here is the event's, which freeing it drops.
        unsafe {
            (*raw).window = target.to_glib_full();
            (*raw).time = gtk::current_event_time();
            (*raw).x = x;
            (*raw).y = y;
            (*raw).x_root = x_root;
            (*raw).y_root = y_root;
            (*raw).button = 1;
            (*raw).state = if step == 0 {
                0
            } else {
                gdk::ffi::GDK_BUTTON1_MASK
            };
        }
        events.push(event);
    }
    let release = events.pop().context("a release")?;
    for step in 1..=STEPS {
        let (x, y, x_root, y_root) = at(step);
        let mut event = gdk::Event::new(gdk::EventType::MotionNotify);
        let motion = event
            .downcast_mut::<gdk::EventMotion>()
            .context("a new motion event")?;
        let raw: *mut gdk::ffi::GdkEventMotion = motion.to_glib_none_mut().0;
        // SAFETY: `raw` is the new event's own motion record. The window
        // reference given here is the event's, which freeing it drops.
        unsafe {
            (*raw).window = target.to_glib_full();
            (*raw).time = gtk::current_event_time();
            (*raw).x = x;
            (*raw).y = y;
            (*raw).x_root = x_root;
            (*raw).y_root = y_root;
            (*raw).state = gdk::ffi::GDK_BUTTON1_MASK;
        }
        events.push(event);
    }
    events.push(release);
    for mut event in events {
        event.set_device(Some(&pointer));
        event.set_source_device(Some(&pointer));
        event.put();
    }
    Ok(())
}

/// A press and release of the key GDK names `name`, with Control and Shift
/// held as asked, queued as a keyboard's are.
#[cfg(feature = "desktop-test")]
fn deliver_key(view: &webkit2gtk::WebView, name: &str, ctrl: bool, shift: bool) -> Result<()> {
    use gtk::glib::translate::ToGlibPtrMut;

    let target = view.window().context("the web view is not realized")?;
    let display = gdk::Display::default().context("no display")?;
    let keyboard = display
        .default_seat()
        .and_then(|seat| seat.keyboard())
        .context("no keyboard device")?;
    let keyval = gdk::keys::Key::from_name(name);
    anyhow::ensure!(
        *keyval != 0 && keyval != gdk::keys::constants::VoidSymbol,
        "GDK names no key {name}"
    );
    let keycode = gdk::Keymap::for_display(&display)
        .context("no keymap")?
        .entries_for_keyval(*keyval)
        .first()
        .map(gdk::KeymapKey::keycode)
        .context("no key on the keyboard types it")?;
    let mut state = 0;
    if ctrl {
        state |= gdk::ffi::GDK_CONTROL_MASK;
    }
    if shift {
        state |= gdk::ffi::GDK_SHIFT_MASK;
    }
    for kind in [gdk::EventType::KeyPress, gdk::EventType::KeyRelease] {
        let mut event = gdk::Event::new(kind);
        let key = event
            .downcast_mut::<gdk::EventKey>()
            .context("a new key event")?;
        let raw: *mut gdk::ffi::GdkEventKey = key.to_glib_none_mut().0;
        // SAFETY: `raw` is the new event's own key record. The window
        // reference given here is the event's, which freeing it drops.
        unsafe {
            (*raw).window = target.to_glib_full();
            (*raw).time = gtk::current_event_time();
            (*raw).state = state;
            (*raw).keyval = *keyval;
            (*raw).hardware_keycode = u16::try_from(keycode).context("a key code")?;
        }
        event.set_device(Some(&keyboard));
        event.set_source_device(Some(&keyboard));
        event.put();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pinch_keeps_its_phase_and_the_web_views_pixels() {
        let begin = Pinch::new(0, 1.0, 300.0, 150.0, 1440.0).expect("a begin phase");
        assert_eq!(
            begin,
            Pinch {
                phase: Phase::Begin,
                scale: 1.0,
                x: 300.0,
                y: 150.0,
                width: 1440.0,
            }
        );
        let phases: Vec<_> = (1..=3)
            .map(|phase| Pinch::new(phase, 1.5, 10.0, 20.0, 800.0).map(|pinch| pinch.phase))
            .collect();
        assert_eq!(
            phases,
            [Some(Phase::Update), Some(Phase::End), Some(Phase::Cancel)]
        );
        assert_eq!(Pinch::new(4, 1.0, 0.0, 0.0, 800.0), None);
    }

    #[test]
    fn a_pinch_goes_to_the_page_as_named_fields() {
        let pinch = Pinch::new(1, 1.5, 100.0, 80.0, 1000.0).expect("an update phase");
        assert_eq!(
            serde_json::to_value(pinch).expect("serializes"),
            serde_json::json!({ "phase": "update", "scale": 1.5, "x": 100.0, "y": 80.0, "width": 1000.0 })
        );
    }
}
