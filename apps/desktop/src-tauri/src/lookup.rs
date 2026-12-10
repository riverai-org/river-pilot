//! Native macOS Look Up popover (`-[NSView showDefinitionForAttributedString:atPoint:]`).
//!
//! Invoked from the custom `ContentContextMenu` on macOS when text is selected.
//! Converts CSS viewport coordinates into the `WKWebView`'s `NSView` coordinate
//! space (accounting for WebView zoom and `isFlipped`) so the system dictionary
//! popover anchors right on the selected word/phrase. Falls back to `dict://`
//! only if the native view call cannot run. Non-macOS targets sanitize input
//! and return `Ok(())` as a no-op.

const MAX_LOOKUP_CHARS: usize = 200;

/// Normalizes selected text for macOS Look Up: replaces control characters and
/// whitespace runs with single spaces, trims leading/trailing whitespace, and
/// caps length cleanly on a Unicode scalar boundary. Returns `None` when no
/// visible characters remain.
pub fn sanitize_lookup_text(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut pending_space = false;
    let mut count = 0usize;

    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count + 1 >= MAX_LOOKUP_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= MAX_LOOKUP_CHARS {
            break;
        }
        out.push(ch);
        count += 1;
    }

    if out.is_empty() { None } else { Some(out) }
}

/// Percent-encodes `query` into a `dict://` URL for fallback when the native
/// `NSView` popover cannot be presented.
#[cfg(any(target_os = "macos", test))]
pub fn dict_url(query: &str) -> String {
    let mut url = String::from("dict://");
    for byte in query.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            url.push(*byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            url.push('%');
            url.push(HEX[(byte >> 4) as usize] as char);
            url.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    url
}

/// Converts a top-left CSS viewport point `(x, y)` into `NSView` local points
/// inside `bounds`, scaling by `bounds / viewport` for WebView page zoom,
/// clamping within `bounds`, and flipping vertically when `is_flipped` is false.
#[cfg(any(target_os = "macos", test))]
#[allow(clippy::too_many_arguments)]
pub fn view_point_from_dom(
    x: f64,
    y: f64,
    viewport_width: f64,
    viewport_height: f64,
    bounds_origin_x: f64,
    bounds_origin_y: f64,
    bounds_width: f64,
    bounds_height: f64,
    is_flipped: bool,
) -> (f64, f64) {
    let x = if x.is_finite() { x } else { 0.0 };
    let y = if y.is_finite() { y } else { 0.0 };
    let bounds_w = if bounds_width.is_finite() && bounds_width > 0.0 {
        bounds_width
    } else {
        0.0
    };
    let bounds_h = if bounds_height.is_finite() && bounds_height > 0.0 {
        bounds_height
    } else {
        0.0
    };
    let origin_x = if bounds_origin_x.is_finite() {
        bounds_origin_x
    } else {
        0.0
    };
    let origin_y = if bounds_origin_y.is_finite() {
        bounds_origin_y
    } else {
        0.0
    };
    let scale_x = if viewport_width.is_finite() && viewport_width > 0.0 && bounds_w > 0.0 {
        bounds_w / viewport_width
    } else {
        1.0
    };
    let scale_y = if viewport_height.is_finite() && viewport_height > 0.0 && bounds_h > 0.0 {
        bounds_h / viewport_height
    } else {
        1.0
    };
    let clamped_x = (x * scale_x).clamp(0.0, bounds_w);
    let clamped_y = (y * scale_y).clamp(0.0, bounds_h);
    let view_x = origin_x + clamped_x;
    let view_y = if is_flipped {
        origin_y + clamped_y
    } else {
        origin_y + (bounds_h - clamped_y)
    };
    (view_x, view_y)
}

#[tauri::command]
pub fn look_up_text(
    window: tauri::WebviewWindow,
    text: String,
    x: f64,
    y: f64,
    viewport_width: Option<f64>,
    viewport_height: Option<f64>,
) -> Result<(), String> {
    let Some(clean) = sanitize_lookup_text(&text) else {
        return Ok(());
    };
    #[cfg(target_os = "macos")]
    {
        show_definition(
            &window,
            &clean,
            x,
            y,
            viewport_width.unwrap_or(0.0),
            viewport_height.unwrap_or(0.0),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, clean, x, y, viewport_width, viewport_height);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn open_dict_fallback(query: &str) -> Result<(), String> {
    let url = dict_url(query);
    tauri_plugin_opener::open_url(&url, None::<&str>).map_err(|error| error.to_string())
}

#[cfg(target_os = "macos")]
fn show_definition(
    window: &tauri::WebviewWindow,
    text: &str,
    x: f64,
    y: f64,
    viewport_width: f64,
    viewport_height: f64,
) -> Result<(), String> {
    let owned = text.to_owned();
    let fallback_text = owned.clone();
    let scheduled = window.with_webview(move |webview| {
        // SAFETY: `with_webview` runs on the main AppKit thread and `inner()`
        // returns the live `WKWebView` pointer (an `NSView` subclass), or null.
        let shown = unsafe {
            macos::show_definition_in_view(
                webview.inner(),
                &owned,
                x,
                y,
                viewport_width,
                viewport_height,
            )
        };
        if !shown && let Err(error) = open_dict_fallback(&owned) {
            tracing::warn!(%error, "dict:// Look Up fallback failed");
        }
    });
    if scheduled.is_err() {
        return open_dict_fallback(&fallback_text);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;

    use objc2_app_kit::NSView;
    use objc2_foundation::{NSAttributedString, NSPoint, NSString};

    use super::view_point_from_dom;

    /// Presents macOS's native Look Up popover for `text` anchored at the DOM
    /// viewport point `(x, y)` inside `webview_ptr`.
    ///
    /// # Safety
    /// Must run on the main AppKit thread with `webview_ptr` either null or
    /// pointing to a live `WKWebView` / `NSView`.
    pub unsafe fn show_definition_in_view(
        webview_ptr: *mut c_void,
        text: &str,
        x: f64,
        y: f64,
        viewport_width: f64,
        viewport_height: f64,
    ) -> bool {
        // SAFETY: Caller guarantees `webview_ptr` is null or a live `NSView`
        // accessed on the main thread.
        let Some(view) = (unsafe { webview_ptr.cast::<NSView>().as_ref() }) else {
            return false;
        };
        let bounds = view.bounds();
        let is_flipped = view.isFlipped();
        let (vx, vy) = view_point_from_dom(
            x,
            y,
            viewport_width,
            viewport_height,
            bounds.origin.x,
            bounds.origin.y,
            bounds.size.width,
            bounds.size.height,
            is_flipped,
        );
        let ns_string = NSString::from_str(text);
        let attr_string = NSAttributedString::from_nsstring(&ns_string);
        view.showDefinitionForAttributedString_atPoint(Some(&attr_string), NSPoint::new(vx, vy));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_collapses_whitespace_strips_controls_and_caps_unicode_cleanly() {
        assert_eq!(sanitize_lookup_text("   \n\t  "), None);
        assert_eq!(sanitize_lookup_text("\u{0000}\u{0007}"), None);
        assert_eq!(
            sanitize_lookup_text("  scheduler\n\tretry\u{0007}loop  "),
            Some("scheduler retry loop".to_owned())
        );

        let long = "é".repeat(MAX_LOOKUP_CHARS + 50);
        let capped = sanitize_lookup_text(&long).expect("non-empty");
        assert_eq!(capped.chars().count(), MAX_LOOKUP_CHARS);
        assert!(capped.chars().all(|ch| ch == 'é'));
    }

    #[test]
    fn dict_url_percent_encodes_spaces_symbols_and_utf8() {
        assert_eq!(dict_url("scheduler"), "dict://scheduler");
        assert_eq!(
            dict_url("scheduler retry loop"),
            "dict://scheduler%20retry%20loop"
        );
        assert_eq!(dict_url("café & tea"), "dict://caf%C3%A9%20%26%20tea");
    }

    #[test]
    fn view_point_converts_flipped_and_unflipped_coords_with_zoom_and_clamping() {
        // Flipped NSView at 100% zoom keeps top-left origin.
        assert_eq!(
            view_point_from_dom(120.0, 240.0, 1200.0, 800.0, 0.0, 0.0, 1200.0, 800.0, true),
            (120.0, 240.0)
        );
        // Unflipped NSView inverts Y from bottom-left origin.
        assert_eq!(
            view_point_from_dom(120.0, 240.0, 1200.0, 800.0, 0.0, 0.0, 1200.0, 800.0, false),
            (120.0, 560.0)
        );
        // 125% page zoom: CSS viewport is 960x640 inside a 1200x800 WKWebView.
        assert_eq!(
            view_point_from_dom(100.0, 200.0, 960.0, 640.0, 10.0, 20.0, 1200.0, 800.0, false),
            (135.0, 570.0)
        );
        // Out-of-bounds and non-finite inputs clamp cleanly inside bounds.
        assert_eq!(
            view_point_from_dom(-50.0, 9999.0, 1200.0, 800.0, 0.0, 0.0, 1200.0, 800.0, true),
            (0.0, 800.0)
        );
        assert_eq!(
            view_point_from_dom(
                f64::NAN,
                f64::INFINITY,
                0.0,
                -1.0,
                0.0,
                0.0,
                1200.0,
                800.0,
                false
            ),
            (0.0, 800.0)
        );
    }
}
