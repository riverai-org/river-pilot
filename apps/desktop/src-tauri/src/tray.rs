//! Persistent system tray / menu bar icon for the desktop app across macOS,
//! Windows, and Linux (`StatusNotifierItem`).
//!
//! Closing the main window hides it so turns and links keep running; the tray
//! icon shows that River Pilot is still active, opens or focuses the window,
//! starts a new thread, and quits cleanly.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use tauri::{
    AppHandle, Emitter, Manager,
    image::Image,
    menu::{MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent, TrayIconId},
};
use tracing::{debug, error};

/// Monochrome black + alpha River Pilot mark (`72×72`, `4×` of macOS's `18pt`
/// status-item height), shared across macOS, Windows, and Linux.
///
/// macOS passes it with `icon_as_template(true)` so AppKit tints it
/// automatically; Windows and Linux render the same monochrome mark as white
/// with a subtle dark hairline outline on a transparent background so it
/// matches macOS without a colored box while staying legible across dark,
/// light, translucent, accent-colored, and high-contrast taskbars and panels.
const TRAY_TEMPLATE_ICON: &[u8] = include_bytes!("../icons/tray-template.png");

const SHOW_ID: &str = "tray:show";
const NEW_THREAD_ID: &str = "tray:new-thread";
const QUIT_ID: &str = "tray:quit";

/// Bounded wait when tearing down the tray icon on the main thread from an
/// async shutdown task.
const TEARDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

struct TrayState {
    id: TrayIconId,
    display_name: String,
    dev_profile: bool,
    installed: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayMenuAction {
    Show,
    NewThread,
    Quit,
}

pub(crate) fn tray_id(base_slug: &str, instance_id: Option<&str>) -> String {
    match instance_id.filter(|id| !id.is_empty()) {
        Some(id) => format!("{base_slug}-{id}"),
        None => base_slug.to_owned(),
    }
}

pub(crate) fn display_name<'a>(configured: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
}

pub(crate) fn tooltip_for(app_display_name: &str, dev_profile: bool) -> String {
    if dev_profile {
        format!("{app_display_name} (Dev)")
    } else {
        app_display_name.to_owned()
    }
}

/// Maps the resolved label onto `(title, tooltip)` per platform:
/// - Linux (`StatusNotifierItem`): sets `title` (`StatusNotifierItem.Title` and
///   `ToolTip.title`) without duplicating the same string in `ToolTip.description`.
/// - macOS & Windows: sets `tooltip` only, leaving `title` unset so macOS does
///   not draw text beside the menu-bar icon.
pub(crate) fn label_placement(linux: bool, label: String) -> (Option<String>, Option<String>) {
    if linux {
        (Some(label), None)
    } else {
        (None, Some(label))
    }
}

pub(crate) fn menu_labels(app_display_name: &str) -> (String, &'static str, String) {
    (
        format!("Show {app_display_name}"),
        "New Thread",
        format!("Quit {app_display_name}"),
    )
}

pub(crate) fn parse_menu_action(id: &str) -> Option<TrayMenuAction> {
    match id {
        SHOW_ID => Some(TrayMenuAction::Show),
        NEW_THREAD_ID => Some(TrayMenuAction::NewThread),
        QUIT_ID => Some(TrayMenuAction::Quit),
        _ => None,
    }
}

/// On macOS, clicking a menu-bar status item opens its menu (`show_menu_on_left_click(true)`).
/// On Windows and Linux, left-click restores and focuses the main window while
/// right-click opens the context menu.
pub(crate) fn should_focus_on_tray_event(macos: bool, event: &TrayIconEvent) -> bool {
    !macos
        && matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        )
}

/// Renders the monochrome template mark as pure white over a subtle dark
/// hairline halo (`3 px` radius at `72×72`, `85%` opacity) on a transparent
/// background so it stays crisp and legible on dark, light, translucent,
/// accent-colored, and high-contrast Windows/Linux taskbars and panels.
fn outline_template_icon(image: &Image<'_>) -> Image<'static> {
    const RADIUS: i32 = 3;
    const RADIUS_SQ: i32 = RADIUS * RADIUS;
    const HALO_NUMERATOR: u32 = 17;
    const HALO_DENOMINATOR: u32 = 20;

    let width = image.width() as usize;
    let height = image.height() as usize;
    let src = image.rgba();
    let mut out = vec![0u8; src.len()];

    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) * 4;
            let fg_alpha = src[idx + 3];
            let mut max_neighbor_alpha = fg_alpha;
            for dy in -RADIUS..=RADIUS {
                let ny = y as i32 + dy;
                if ny < 0 || ny >= height as i32 {
                    continue;
                }
                for dx in -RADIUS..=RADIUS {
                    if dx * dx + dy * dy > RADIUS_SQ {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    if nx < 0 || nx >= width as i32 {
                        continue;
                    }
                    let neighbor_alpha = src[(ny as usize * width + nx as usize) * 4 + 3];
                    if neighbor_alpha > max_neighbor_alpha {
                        max_neighbor_alpha = neighbor_alpha;
                    }
                }
            }
            if max_neighbor_alpha == 0 {
                continue;
            }
            // Composite straight-alpha white foreground over an 85%-opacity black halo.
            let fa = f32::from(fg_alpha) / 255.0;
            let ba = f32::from(
                ((u32::from(max_neighbor_alpha) * HALO_NUMERATOR) / HALO_DENOMINATOR) as u8,
            ) / 255.0;
            let out_alpha = fa + ba * (1.0 - fa);
            if out_alpha > 0.0 {
                let gray = (255.0 * fa / out_alpha).round().clamp(0.0, 255.0) as u8;
                out[idx] = gray;
                out[idx + 1] = gray;
                out[idx + 2] = gray;
                out[idx + 3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    Image::new_owned(out, image.width(), image.height())
}

fn decode_icon(macos: bool) -> Result<Image<'static>> {
    let template =
        Image::from_bytes(TRAY_TEMPLATE_ICON).context("Decoding embedded system tray icon")?;
    if macos {
        Ok(template)
    } else {
        Ok(outline_template_icon(&template))
    }
}

/// Records the resolved identity for this process's tray icon during `setup`.
pub(crate) fn configure(app: &AppHandle, app_display_name: &str, instance_id: Option<&str>) {
    let flavor = river_pilot_core::flavor::current();
    let dev_profile = river_pilot_core::config::dev_build();
    let resolved_name = display_name(app_display_name, flavor.installer.product_name);
    let id = TrayIconId::new(tray_id(flavor.xdg_folder(dev_profile), instance_id));
    app.manage(TrayState {
        id,
        display_name: resolved_name.to_owned(),
        dev_profile,
        installed: AtomicBool::new(false),
    });
}

/// Installs the system tray icon once the native event loop is running
/// (`RunEvent::Ready`). Degrades cleanly with a debug log if hands-off mode is
/// active or if the desktop session provides no system tray host.
pub(crate) fn install(app: &AppHandle) {
    if river_pilot_core::agent::hands_off() {
        debug!("skipping system tray icon in hands-off mode");
        return;
    }
    let Some(state) = app.try_state::<TrayState>() else {
        return;
    };
    if state.installed.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(error) = build_tray(app, &state) {
        state.installed.store(false, Ordering::Release);
        debug!(
            error = %format!("{error:#}"),
            "system tray icon unavailable; continuing without tray icon"
        );
    }
}

fn build_tray(app: &AppHandle, state: &TrayState) -> Result<()> {
    let macos = cfg!(target_os = "macos");
    let icon = decode_icon(macos)?;
    let (show_label, new_thread_label, quit_label) = menu_labels(&state.display_name);
    let (title, tooltip) = label_placement(
        cfg!(target_os = "linux"),
        tooltip_for(&state.display_name, state.dev_profile),
    );

    let show = MenuItemBuilder::with_id(SHOW_ID, show_label)
        .build(app)
        .context("Building tray Show item")?;
    let new_thread = MenuItemBuilder::with_id(NEW_THREAD_ID, new_thread_label)
        .build(app)
        .context("Building tray New Thread item")?;
    let quit = MenuItemBuilder::with_id(QUIT_ID, quit_label)
        .build(app)
        .context("Building tray Quit item")?;
    let menu = MenuBuilder::new(app)
        .item(&show)
        .item(&new_thread)
        .separator()
        .item(&quit)
        .build()
        .context("Building system tray menu")?;

    // Drop the returned `TrayIcon` handle immediately so Tauri's resource table
    // holds the sole reference, allowing `remove_tray_by_id` to drop it cleanly.
    let mut builder = TrayIconBuilder::with_id(state.id.clone())
        .icon(icon)
        .icon_as_template(macos)
        .menu(&menu)
        .show_menu_on_left_click(macos)
        .on_menu_event(|app, event| handle_menu_event(app, event.id().as_ref()))
        .on_tray_icon_event(move |tray, event| {
            if should_focus_on_tray_event(macos, &event) {
                crate::app::focus(tray.app_handle());
            }
        });
    if let Some(title) = title {
        builder = builder.title(title);
    }
    if let Some(tooltip) = tooltip {
        builder = builder.tooltip(tooltip);
    }
    let _ = builder.build(app).context("Registering system tray icon")?;

    Ok(())
}

fn handle_menu_event(app: &AppHandle, id: &str) {
    let Some(action) = parse_menu_action(id) else {
        return;
    };
    match action {
        TrayMenuAction::Show => {
            crate::app::focus(app);
        }
        TrayMenuAction::NewThread => {
            crate::app::focus(app);
            if let Err(error) = app.emit("river-pilot-file-action", "new-thread") {
                error!(%error, "emitting tray New Thread action");
            }
        }
        TrayMenuAction::Quit => {
            crate::app::request_quit(app);
        }
    }
}

/// Removes the tray icon when already running on the main thread (such as
/// `RunEvent::Exit` or `startup_failed`).
pub(crate) fn remove_on_main_thread(app: &AppHandle) {
    let Some(state) = app.try_state::<TrayState>() else {
        return;
    };
    if !state.installed.swap(false, Ordering::AcqRel) {
        return;
    }
    drop(app.remove_tray_by_id(&state.id));
}

/// Dispatches tray removal onto the main thread before `app.exit` so Win32
/// `Shell_NotifyIconW(NIM_DELETE)` / `DestroyWindow`, AppKit `NSStatusBar`,
/// and Linux `StatusNotifierItem` teardown always run on the owner thread.
pub(crate) async fn remove(app: &AppHandle) {
    let Some(state) = app.try_state::<TrayState>() else {
        return;
    };
    if !state.installed.load(Ordering::Acquire) {
        return;
    }
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = app.clone();
    if app
        .run_on_main_thread(move || {
            remove_on_main_thread(&handle);
            let _ = done_tx.send(());
        })
        .is_ok()
    {
        let _ = tokio::time::timeout(TEARDOWN_TIMEOUT, done_rx).await;
    }
}

#[cfg(test)]
mod tests {
    use tauri::{PhysicalPosition, PhysicalSize, Rect};

    use super::*;

    fn click_event(button: MouseButton, button_state: MouseButtonState) -> TrayIconEvent {
        TrayIconEvent::Click {
            id: TrayIconId::new("river-pilot"),
            position: PhysicalPosition::new(10.0, 10.0),
            rect: Rect {
                position: PhysicalPosition::new(0.0, 0.0).into(),
                size: PhysicalSize::new(18, 18).into(),
            },
            button,
            button_state,
        }
    }

    #[test]
    fn monochrome_tray_icons_decode_cleanly_for_macos_and_windows_linux() {
        let template = decode_icon(true).expect("macOS template tray PNG must decode");
        assert_eq!(template.width(), 72);
        assert_eq!(template.height(), 72);
        assert_eq!(template.rgba().len(), 72 * 72 * 4);
        // Corner pixel is transparent; every pixel keeps monochrome black RGB (0, 0, 0).
        assert_eq!(&template.rgba()[0..4], &[0, 0, 0, 0]);
        assert!(
            template
                .rgba()
                .chunks_exact(4)
                .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0),
            "macOS template icon must use pure black RGB channels with alpha mask"
        );
        let opaque_pixels = template
            .rgba()
            .chunks_exact(4)
            .filter(|px| px[3] > 200)
            .count();
        assert!(
            opaque_pixels > 400,
            "template mark must have crisp visible coverage, got {opaque_pixels}"
        );

        let outlined = decode_icon(false).expect("Windows/Linux monochrome tray icon must decode");
        assert_eq!(outlined.width(), 72);
        assert_eq!(outlined.height(), 72);
        assert_eq!(outlined.rgba().len(), template.rgba().len());
        // Outer corners stay transparent (no colored badge background).
        assert_eq!(&outlined.rgba()[0..4], &[0, 0, 0, 0]);
        let last = outlined.rgba().len() - 4;
        assert_eq!(&outlined.rgba()[last..], &[0, 0, 0, 0]);

        let mut white_core_pixels = 0usize;
        let mut dark_halo_pixels = 0usize;
        for (src_px, out_px) in template
            .rgba()
            .chunks_exact(4)
            .zip(outlined.rgba().chunks_exact(4))
        {
            assert_eq!(out_px[0], out_px[1], "outlined mark must stay monochrome");
            assert_eq!(out_px[1], out_px[2], "outlined mark must stay monochrome");
            if src_px[3] == 255 {
                assert_eq!(
                    out_px,
                    &[255, 255, 255, 255],
                    "opaque mark interior must be pure white"
                );
                white_core_pixels += 1;
            } else if src_px[3] == 0 && out_px[3] > 0 {
                assert_eq!(
                    &out_px[0..3],
                    &[0, 0, 0],
                    "halo pixels outside the mark must be dark for light-bar contrast"
                );
                dark_halo_pixels += 1;
            }
        }
        assert!(
            white_core_pixels > 400,
            "outlined mark must preserve crisp white core, got {white_core_pixels}"
        );
        assert!(
            dark_halo_pixels > 200,
            "outlined mark must include a dark contrast halo, got {dark_halo_pixels}"
        );
    }

    #[test]
    fn tray_id_and_labels_respect_flavor_dev_and_renamed_instances() {
        assert_eq!(tray_id("river-pilot", None), "river-pilot");
        assert_eq!(tray_id("river-pilot-dev", Some("")), "river-pilot-dev");
        assert_eq!(
            tray_id("river-pilot", Some("next-1234")),
            "river-pilot-next-1234"
        );

        assert_eq!(display_name("", "River Pilot"), "River Pilot");
        assert_eq!(
            display_name("  ", "River Pilot Custom"),
            "River Pilot Custom"
        );
        assert_eq!(
            display_name("River Pilot Next", "River Pilot"),
            "River Pilot Next"
        );

        assert_eq!(tooltip_for("River Pilot", false), "River Pilot");
        assert_eq!(tooltip_for("River Pilot", true), "River Pilot (Dev)");
        assert_eq!(
            tooltip_for("River Pilot Custom", false),
            "River Pilot Custom"
        );
        assert_eq!(
            tooltip_for("River Pilot Custom", true),
            "River Pilot Custom (Dev)"
        );

        let (show, new_thread, quit) = menu_labels("River Pilot Custom");
        assert_eq!(show, "Show River Pilot Custom");
        assert_eq!(new_thread, "New Thread");
        assert_eq!(quit, "Quit River Pilot Custom");

        assert_eq!(
            label_placement(true, "River Pilot".to_owned()),
            (Some("River Pilot".to_owned()), None),
            "Linux sets StatusNotifierItem Title without duplicating ToolTip.description"
        );
        assert_eq!(
            label_placement(false, "River Pilot".to_owned()),
            (None, Some("River Pilot".to_owned())),
            "macOS and Windows set tooltip only so macOS draws no text beside the icon"
        );
    }

    #[test]
    fn menu_ids_are_namespaced_away_from_menubar_items() {
        assert_eq!(parse_menu_action("tray:show"), Some(TrayMenuAction::Show));
        assert_eq!(
            parse_menu_action("tray:new-thread"),
            Some(TrayMenuAction::NewThread)
        );
        assert_eq!(parse_menu_action("tray:quit"), Some(TrayMenuAction::Quit));
        assert_eq!(parse_menu_action("new-thread"), None);
        assert_eq!(parse_menu_action("quit"), None);
    }

    #[test]
    fn left_click_focuses_window_only_on_windows_and_linux_button_release() {
        let left_down = click_event(MouseButton::Left, MouseButtonState::Down);
        let left_up = click_event(MouseButton::Left, MouseButtonState::Up);
        let right_up = click_event(MouseButton::Right, MouseButtonState::Up);
        let middle_up = click_event(MouseButton::Middle, MouseButtonState::Up);

        // macOS opens the status-item menu on click instead of focusing directly.
        assert!(!should_focus_on_tray_event(true, &left_down));
        assert!(!should_focus_on_tray_event(true, &left_up));
        assert!(!should_focus_on_tray_event(true, &right_up));

        // Windows & Linux focus on left-button release, leaving right-click for the context menu.
        assert!(!should_focus_on_tray_event(false, &left_down));
        assert!(should_focus_on_tray_event(false, &left_up));
        assert!(!should_focus_on_tray_event(false, &right_up));
        assert!(!should_focus_on_tray_event(false, &middle_up));
    }
}
