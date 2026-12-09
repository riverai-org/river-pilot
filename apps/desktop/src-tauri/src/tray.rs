//! The system tray icon on Windows and Linux (`StatusNotifierItem`).
//!
//! Closing the main window hides it so turns and links keep running. There it
//! leaves no taskbar entry, so the tray icon is the way back: it shows that
//! River Pilot is still active, displays a notification dot when Needs-you
//! items or unread threads are waiting, surfaces Needs-you items and the 3
//! most recent threads in its menu, opens or focuses the window, starts a new
//! thread, and quits cleanly. macOS has none (`has_tray`).

use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager,
    image::Image,
    menu::{Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent, TrayIconId},
};
use tracing::{debug, error};

/// Monochrome black + alpha River Pilot mark (`72×72`), rendered as white
/// with a subtle dark hairline outline on a transparent background
/// (`outline_template_icon`) so it stays legible across dark, light,
/// translucent, accent-colored, and high-contrast taskbars and panels.
const TRAY_TEMPLATE_ICON: &[u8] = include_bytes!("../icons/tray-template.png");

/// Emitted to the window when the user selects a Needs-you item or recent
/// thread from the system tray menu.
pub(crate) const TRAY_OPEN_EVENT: &str = "river-pilot-tray-open";

const SHOW_ID: &str = "tray:show";
const NEW_THREAD_ID: &str = "tray:new-thread";
const QUIT_ID: &str = "tray:quit";
const NEEDS_HEADER_ID: &str = "tray:header:needs";
const RECENT_HEADER_ID: &str = "tray:header:recent";
const NEEDS_MORE_ID: &str = "tray:more:needs";
const RECENT_MORE_ID: &str = "tray:more:recent";
const NEED_ID_PREFIX: &str = "tray:need:";
const THREAD_ID_PREFIX: &str = "tray:thread:";

/// Maximum Needs-you items shown inline before rolling the remainder into a
/// `More` submenu.
const INLINE_NEEDS_LIMIT: usize = 5;
/// Maximum recent threads shown inline before rolling the remainder into a
/// `More` submenu.
const INLINE_RECENT_LIMIT: usize = 3;
/// Soft character limit for single-line native tray menu labels.
const MAX_MENU_LABEL_CHARS: usize = 48;

/// River Pilot's `--needs-you` amber (`#eeb02e`) for Needs-you tray badges.
const NEEDS_YOU_DOT_RGB: [u8; 3] = [238, 176, 46];
/// Crisp blue (`#3b82f6`, matching `--unread`) for unread-only tray badges.
const UNREAD_DOT_RGB: [u8; 3] = [59, 130, 246];

/// Bounded wait when tearing down the tray icon on the main thread from an
/// async shutdown task.
const TEARDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TrayBadge {
    #[default]
    None,
    Unread,
    NeedsYou,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrayNeedItem {
    pub id: String,
    pub label: String,
    pub thread_id: String,
    #[serde(default)]
    pub item_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrayThreadItem {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TraySnapshot {
    #[serde(default)]
    pub badge: TrayBadge,
    #[serde(default)]
    pub needs_count: usize,
    #[serde(default)]
    pub unread_count: usize,
    #[serde(default)]
    pub needs: Vec<TrayNeedItem>,
    #[serde(default)]
    pub recent: Vec<TrayThreadItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrayOpenPayload {
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub need_id: Option<String>,
}

/// Maps generated `tray:need:<gen>:<idx>` menu IDs back to their target payload,
/// retaining the previous generation so a click racing with a menu rebuild still
/// resolves to the item the user clicked.
#[derive(Default)]
struct NeedTargets {
    generation: u64,
    current: HashMap<String, TrayOpenPayload>,
    previous: HashMap<String, TrayOpenPayload>,
}

impl NeedTargets {
    fn record_generation(&mut self, needs: &[TrayNeedItem]) -> Vec<String> {
        self.generation = self.generation.wrapping_add(1);
        self.previous = std::mem::take(&mut self.current);
        let mut ids = Vec::with_capacity(needs.len());
        for (index, item) in needs.iter().enumerate() {
            let menu_id = format!("{NEED_ID_PREFIX}{}:{index}", self.generation);
            self.current.insert(
                menu_id.clone(),
                TrayOpenPayload {
                    thread_id: item.thread_id.clone(),
                    item_id: item.item_id.clone(),
                    need_id: Some(item.id.clone()),
                },
            );
            ids.push(menu_id);
        }
        ids
    }

    fn resolve(&self, menu_id: &str) -> Option<TrayOpenPayload> {
        self.current
            .get(menu_id)
            .or_else(|| self.previous.get(menu_id))
            .cloned()
    }
}

struct TrayState {
    id: TrayIconId,
    display_name: String,
    dev_profile: bool,
    installed: AtomicBool,
    worker_running: AtomicBool,
    desired: Mutex<TraySnapshot>,
    applied: Mutex<TraySnapshot>,
    need_targets: Mutex<NeedTargets>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TrayMenuAction {
    Show,
    NewThread,
    Quit,
    OpenNeed(String),
    OpenThread(String),
}

/// Whether River Pilot shows a tray icon on the OS named `os`
/// (`std::env::consts::OS`). macOS shows none: its Dock icon already says the
/// app runs, a click on it brings the window back (`RunEvent::Reopen`), and
/// its Dock menu starts a thread (`dock_menu`). Windows and Linux keep one: a
/// hidden window leaves no taskbar entry there.
pub(crate) fn has_tray(os: &str) -> bool {
    os != "macos"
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

pub(crate) fn tooltip_for(
    app_display_name: &str,
    dev_profile: bool,
    needs_count: usize,
    unread_count: usize,
) -> String {
    let base = if dev_profile {
        format!("{app_display_name} (Dev)")
    } else {
        app_display_name.to_owned()
    };
    if needs_count > 0 {
        let verb = if needs_count == 1 { "needs" } else { "need" };
        format!("{base} — {needs_count} {verb} you")
    } else if unread_count > 0 {
        format!("{base} — {unread_count} unread")
    } else {
        base
    }
}

/// Maps the resolved label onto `(title, tooltip)` per platform:
/// - Linux (`StatusNotifierItem`): sets `title` (`StatusNotifierItem.Title` and
///   `ToolTip.title`) without duplicating the same string in `ToolTip.description`.
/// - Windows: sets `tooltip` only.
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

/// Formats a dynamic menu label: collapses whitespace/control characters,
/// truncates cleanly to `MAX_MENU_LABEL_CHARS` scalar values, and escapes `&`
/// to `&&` so `muda` renders literal ampersands instead of mnemonics across
/// Windows and Linux (`ksni`).
pub(crate) fn format_menu_label(raw: &str, fallback: &str) -> String {
    let mut collapsed = String::new();
    let mut in_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            collapsed.push(ch);
            in_space = false;
        }
    }
    let trimmed = collapsed.trim();
    let base = if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    };
    let truncated = if base.chars().count() > MAX_MENU_LABEL_CHARS {
        let prefix: String = base.chars().take(MAX_MENU_LABEL_CHARS - 1).collect();
        format!("{}…", prefix.trim_end())
    } else {
        base.to_owned()
    };
    truncated.replace('&', "&&")
}

pub(crate) fn parse_menu_action(id: &str) -> Option<TrayMenuAction> {
    match id {
        SHOW_ID => Some(TrayMenuAction::Show),
        NEW_THREAD_ID => Some(TrayMenuAction::NewThread),
        QUIT_ID => Some(TrayMenuAction::Quit),
        _ => {
            if let Some(thread_id) = id.strip_prefix(THREAD_ID_PREFIX)
                && !thread_id.is_empty()
            {
                return Some(TrayMenuAction::OpenThread(thread_id.to_owned()));
            }
            if let Some(rest) = id.strip_prefix(NEED_ID_PREFIX)
                && !rest.is_empty()
            {
                return Some(TrayMenuAction::OpenNeed(id.to_owned()));
            }
            None
        }
    }
}

/// Left-click restores and focuses the main window; right-click opens the
/// context menu.
pub(crate) fn should_focus_on_tray_event(event: &TrayIconEvent) -> bool {
    matches!(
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

/// Composites an anti-aliased notification dot with a dark contrast ring in the
/// top-right corner of the `72×72` icon.
fn overlay_notification_dot(base: &Image<'_>, color: [u8; 3]) -> Image<'static> {
    const CX: f32 = 57.5;
    const CY: f32 = 14.5;
    const DOT_R: f32 = 10.5;
    const HALO_R: f32 = 13.5;
    const HALO_ALPHA: f32 = 0.90;

    let width = base.width() as usize;
    let height = base.height() as usize;
    let mut out = base.rgba().to_vec();

    for y in 0..height {
        let dy = (y as f32 + 0.5) - CY;
        if dy.abs() > HALO_R + 1.0 {
            continue;
        }
        for x in 0..width {
            let dx = (x as f32 + 0.5) - CX;
            let dist = dx.hypot(dy);
            if dist > HALO_R + 1.0 {
                continue;
            }
            let halo_cov = (HALO_R + 0.5 - dist).clamp(0.0, 1.0) * HALO_ALPHA;
            let dot_cov = (DOT_R + 0.5 - dist).clamp(0.0, 1.0);
            let fg_a = dot_cov + halo_cov * (1.0 - dot_cov);
            if fg_a <= 0.0 {
                continue;
            }
            let fg_r = (f32::from(color[0]) * dot_cov) / fg_a;
            let fg_g = (f32::from(color[1]) * dot_cov) / fg_a;
            let fg_b = (f32::from(color[2]) * dot_cov) / fg_a;

            let idx = (y * width + x) * 4;
            let bg_a = f32::from(out[idx + 3]) / 255.0;
            let out_a = fg_a + bg_a * (1.0 - fg_a);
            if out_a > 0.0 {
                let bg_factor = bg_a * (1.0 - fg_a);
                let r = (fg_r * fg_a + f32::from(out[idx]) * bg_factor) / out_a;
                let g = (fg_g * fg_a + f32::from(out[idx + 1]) * bg_factor) / out_a;
                let b = (fg_b * fg_a + f32::from(out[idx + 2]) * bg_factor) / out_a;
                out[idx] = r.round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    Image::new_owned(out, base.width(), base.height())
}

fn decode_icon(badge: TrayBadge) -> Result<Image<'static>> {
    let template =
        Image::from_bytes(TRAY_TEMPLATE_ICON).context("Decoding embedded system tray icon")?;
    let outlined = outline_template_icon(&template);
    match badge {
        TrayBadge::None => Ok(outlined),
        TrayBadge::NeedsYou => Ok(overlay_notification_dot(&outlined, NEEDS_YOU_DOT_RGB)),
        TrayBadge::Unread => Ok(overlay_notification_dot(&outlined, UNREAD_DOT_RGB)),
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
        worker_running: AtomicBool::new(false),
        desired: Mutex::new(TraySnapshot::default()),
        applied: Mutex::new(TraySnapshot::default()),
        need_targets: Mutex::new(NeedTargets::default()),
    });
}

/// Installs the system tray icon once the native event loop is running
/// (`RunEvent::Ready`), on an OS that has one (`has_tray`). Degrades cleanly
/// with a debug log if hands-off mode is active or if the desktop session
/// provides no system tray host.
pub(crate) fn install(app: &AppHandle) {
    if !has_tray(std::env::consts::OS) {
        return;
    }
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
        return;
    }
    // Reconcile any snapshot that arrived while `build_tray` was running.
    let stale = {
        let desired = state.desired.lock().unwrap_or_else(|e| e.into_inner());
        let applied = state.applied.lock().unwrap_or_else(|e| e.into_inner());
        *desired != *applied
    };
    if stale {
        schedule_apply(app, &state);
    }
}

/// Records a new tray snapshot from the window and reconciles the OS tray icon,
/// tooltip, and menu asynchronously off the main thread.
pub(crate) fn update(app: &AppHandle, snapshot: TraySnapshot) {
    if !has_tray(std::env::consts::OS) {
        return;
    }
    let Some(state) = app.try_state::<TrayState>() else {
        return;
    };
    {
        let mut desired = state.desired.lock().unwrap_or_else(|e| e.into_inner());
        if *desired == snapshot {
            return;
        }
        *desired = snapshot;
    }
    if !state.installed.load(Ordering::Acquire) {
        return;
    }
    schedule_apply(app, &state);
}

fn schedule_apply(app: &AppHandle, state: &TrayState) {
    if state.worker_running.swap(true, Ordering::AcqRel) {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || apply_pending_loop(&handle));
}

fn apply_pending_loop(app: &AppHandle) {
    let Some(state) = app.try_state::<TrayState>() else {
        return;
    };
    let linux = cfg!(target_os = "linux");

    loop {
        if !state.installed.load(Ordering::Acquire) {
            state.worker_running.store(false, Ordering::Release);
            return;
        }
        let next = state
            .desired
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let prev = state
            .applied
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        if next == prev {
            state.worker_running.store(false, Ordering::Release);
            let changed = {
                let desired = state.desired.lock().unwrap_or_else(|e| e.into_inner());
                *desired != prev
            };
            if changed && !state.worker_running.swap(true, Ordering::AcqRel) {
                continue;
            }
            return;
        }

        let Some(tray) = app.tray_by_id(&state.id) else {
            state.worker_running.store(false, Ordering::Release);
            return;
        };

        if next.badge != prev.badge {
            match decode_icon(next.badge) {
                Ok(icon) => {
                    if let Err(error) = tray.set_icon(Some(icon)) {
                        debug!(error = %format!("{error:#}"), "updating tray icon badge");
                    }
                }
                Err(error) => {
                    debug!(error = %format!("{error:#}"), "decoding badged tray icon");
                }
            }
        }

        if next.needs_count != prev.needs_count || next.unread_count != prev.unread_count {
            let label = tooltip_for(
                &state.display_name,
                state.dev_profile,
                next.needs_count,
                next.unread_count,
            );
            let (title, tooltip) = label_placement(linux, label);
            if let Some(title) = title
                && let Err(error) = tray.set_title(Some(title))
            {
                debug!(error = %format!("{error:#}"), "updating tray title");
            }
            if let Some(tooltip) = tooltip
                && let Err(error) = tray.set_tooltip(Some(tooltip))
            {
                debug!(error = %format!("{error:#}"), "updating tray tooltip");
            }
        }

        if next.needs != prev.needs || next.recent != prev.recent {
            match build_menu(app, &state, &next) {
                Ok(menu) => {
                    if let Err(error) = tray.set_menu(Some(menu)) {
                        debug!(error = %format!("{error:#}"), "updating tray menu");
                    }
                }
                Err(error) => {
                    debug!(error = %format!("{error:#}"), "building updated tray menu");
                }
            }
        }

        *state.applied.lock().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

fn build_menu(
    app: &AppHandle,
    state: &TrayState,
    snapshot: &TraySnapshot,
) -> Result<Menu<tauri::Wry>> {
    let (show_label, new_thread_label, quit_label) = menu_labels(&state.display_name);
    let need_ids = state
        .need_targets
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_generation(&snapshot.needs);

    let mut builder = MenuBuilder::new(app);

    if !snapshot.needs.is_empty() {
        let header = MenuItemBuilder::with_id(NEEDS_HEADER_ID, "Needs you")
            .enabled(false)
            .build(app)
            .context("Building tray Needs you header")?;
        builder = builder.item(&header);

        let inline_count = snapshot.needs.len().min(INLINE_NEEDS_LIMIT);
        for (need, menu_id) in snapshot.needs[..inline_count]
            .iter()
            .zip(&need_ids[..inline_count])
        {
            let label = format_menu_label(&need.label, "Needs you");
            let item = MenuItemBuilder::with_id(menu_id.clone(), label)
                .build(app)
                .context("Building tray Needs you item")?;
            builder = builder.item(&item);
        }

        if snapshot.needs.len() > INLINE_NEEDS_LIMIT {
            let mut more = SubmenuBuilder::with_id(app, NEEDS_MORE_ID, "More");
            for (need, menu_id) in snapshot.needs[INLINE_NEEDS_LIMIT..]
                .iter()
                .zip(&need_ids[INLINE_NEEDS_LIMIT..])
            {
                let label = format_menu_label(&need.label, "Needs you");
                let item = MenuItemBuilder::with_id(menu_id.clone(), label)
                    .build(app)
                    .context("Building tray overflow Needs you item")?;
                more = more.item(&item);
            }
            let more_menu = more
                .build()
                .context("Building tray Needs you More submenu")?;
            builder = builder.item(&more_menu);
        }
        builder = builder.separator();
    }

    if !snapshot.recent.is_empty() {
        let header = MenuItemBuilder::with_id(RECENT_HEADER_ID, "Recent")
            .enabled(false)
            .build(app)
            .context("Building tray Recent header")?;
        builder = builder.item(&header);

        let inline_count = snapshot.recent.len().min(INLINE_RECENT_LIMIT);
        for thread in &snapshot.recent[..inline_count] {
            let label = format_menu_label(&thread.label, "New thread");
            let item = MenuItemBuilder::with_id(format!("{THREAD_ID_PREFIX}{}", thread.id), label)
                .build(app)
                .context("Building tray recent thread item")?;
            builder = builder.item(&item);
        }

        if snapshot.recent.len() > INLINE_RECENT_LIMIT {
            let mut more = SubmenuBuilder::with_id(app, RECENT_MORE_ID, "More");
            for thread in &snapshot.recent[INLINE_RECENT_LIMIT..] {
                let label = format_menu_label(&thread.label, "New thread");
                let item =
                    MenuItemBuilder::with_id(format!("{THREAD_ID_PREFIX}{}", thread.id), label)
                        .build(app)
                        .context("Building tray overflow recent thread item")?;
                more = more.item(&item);
            }
            let more_menu = more.build().context("Building tray Recent More submenu")?;
            builder = builder.item(&more_menu);
        }
        builder = builder.separator();
    }

    let new_thread = MenuItemBuilder::with_id(NEW_THREAD_ID, new_thread_label)
        .build(app)
        .context("Building tray New Thread item")?;
    let show = MenuItemBuilder::with_id(SHOW_ID, show_label)
        .build(app)
        .context("Building tray Show item")?;
    let quit = MenuItemBuilder::with_id(QUIT_ID, quit_label)
        .build(app)
        .context("Building tray Quit item")?;

    builder
        .item(&new_thread)
        .separator()
        .item(&show)
        .separator()
        .item(&quit)
        .build()
        .context("Building system tray menu")
}

fn build_tray(app: &AppHandle, state: &TrayState) -> Result<()> {
    let snapshot = state
        .desired
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let icon = decode_icon(snapshot.badge)?;
    let (title, tooltip) = label_placement(
        cfg!(target_os = "linux"),
        tooltip_for(
            &state.display_name,
            state.dev_profile,
            snapshot.needs_count,
            snapshot.unread_count,
        ),
    );
    let menu = build_menu(app, state, &snapshot)?;

    // Drop the returned `TrayIcon` handle immediately so Tauri's resource table
    // holds the sole reference, allowing `remove_tray_by_id` to drop it cleanly.
    let mut builder = TrayIconBuilder::with_id(state.id.clone())
        .icon(icon)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| handle_menu_event(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if should_focus_on_tray_event(&event) {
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
    *state.applied.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;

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
        TrayMenuAction::NewThread => crate::app::new_thread(app),
        TrayMenuAction::Quit => {
            crate::app::request_quit(app);
        }
        TrayMenuAction::OpenThread(thread_id) => {
            crate::app::focus(app);
            let payload = TrayOpenPayload {
                thread_id,
                item_id: None,
                need_id: None,
            };
            if let Err(error) = app.emit(TRAY_OPEN_EVENT, payload) {
                error!(%error, "emitting tray open-thread action");
            }
        }
        TrayMenuAction::OpenNeed(menu_id) => {
            crate::app::focus(app);
            let payload = app.try_state::<TrayState>().and_then(|state| {
                state
                    .need_targets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .resolve(&menu_id)
            });
            if let Some(payload) = payload
                && let Err(error) = app.emit(TRAY_OPEN_EVENT, payload)
            {
                error!(%error, "emitting tray open-need action");
            }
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
/// `Shell_NotifyIconW(NIM_DELETE)` / `DestroyWindow` and Linux
/// `StatusNotifierItem` teardown always run on the owner thread.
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
    fn the_tray_icon_is_the_template_mark_outlined() {
        let template =
            Image::from_bytes(TRAY_TEMPLATE_ICON).expect("template tray PNG must decode");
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
            "template icon must use pure black RGB channels with alpha mask"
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

        let outlined = decode_icon(TrayBadge::None).expect("outlined tray icon must decode");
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
    fn notification_badge_dots_render_in_top_right_corner() {
        for (badge, expected_rgb) in [
            (TrayBadge::NeedsYou, NEEDS_YOU_DOT_RGB),
            (TrayBadge::Unread, UNREAD_DOT_RGB),
        ] {
            let icon = decode_icon(badge).expect("badged tray icon must decode");
            assert_eq!(icon.width(), 72);
            assert_eq!(icon.height(), 72);

            // All four outer corners remain transparent (dot halo fits inside canvas).
            for (x, y) in [(0, 0), (71, 0), (0, 71), (71, 71)] {
                let idx = (y * 72 + x) * 4;
                assert_eq!(
                    &icon.rgba()[idx..idx + 4],
                    &[0, 0, 0, 0],
                    "corner ({x}, {y}) stays transparent for {badge:?}"
                );
            }

            // Dot center pixel `(57, 14)` matches the badge color at full opacity.
            let center = (14 * 72 + 57) * 4;
            assert_eq!(
                &icon.rgba()[center..center + 4],
                &[expected_rgb[0], expected_rgb[1], expected_rgb[2], 255],
                "dot center pixel must carry the notification color for {badge:?}"
            );
        }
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

        assert_eq!(tooltip_for("River Pilot", false, 0, 0), "River Pilot");
        assert_eq!(tooltip_for("River Pilot", true, 0, 0), "River Pilot (Dev)");
        assert_eq!(
            tooltip_for("River Pilot", false, 1, 3),
            "River Pilot — 1 needs you"
        );
        assert_eq!(
            tooltip_for("River Pilot", true, 4, 0),
            "River Pilot (Dev) — 4 need you"
        );
        assert_eq!(
            tooltip_for("River Pilot", false, 0, 2),
            "River Pilot — 2 unread"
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
            "Windows sets the tooltip only"
        );
    }

    #[test]
    fn dynamic_menu_labels_collapse_whitespace_truncate_and_escape_mnemonics() {
        assert_eq!(format_menu_label("   \n\t ", "Fallback"), "Fallback");
        assert_eq!(
            format_menu_label("Fix A & B\nnow", "Fallback"),
            "Fix A && B now"
        );
        let long = "a".repeat(60);
        let formatted = format_menu_label(&long, "Fallback");
        assert_eq!(formatted.chars().count(), MAX_MENU_LABEL_CHARS);
        assert!(formatted.ends_with('…'));
    }

    #[test]
    fn menu_ids_are_namespaced_away_from_menubar_items() {
        assert_eq!(parse_menu_action("tray:show"), Some(TrayMenuAction::Show));
        assert_eq!(
            parse_menu_action("tray:new-thread"),
            Some(TrayMenuAction::NewThread)
        );
        assert_eq!(parse_menu_action("tray:quit"), Some(TrayMenuAction::Quit));
        assert_eq!(
            parse_menu_action("tray:thread:abc-123"),
            Some(TrayMenuAction::OpenThread("abc-123".to_owned()))
        );
        assert_eq!(
            parse_menu_action("tray:need:2:0"),
            Some(TrayMenuAction::OpenNeed("tray:need:2:0".to_owned()))
        );
        assert_eq!(parse_menu_action("tray:thread:"), None);
        assert_eq!(parse_menu_action("tray:need:"), None);
        assert_eq!(parse_menu_action("tray:header:needs"), None);
        assert_eq!(parse_menu_action("new-thread"), None);
        assert_eq!(parse_menu_action("quit"), None);
    }

    #[test]
    fn need_targets_keep_previous_generation_to_prevent_click_races() {
        let mut targets = NeedTargets::default();
        let gen1 = targets.record_generation(&[TrayNeedItem {
            id: "n1".to_owned(),
            label: "Approve tool".to_owned(),
            thread_id: "t1".to_owned(),
            item_id: Some("i1".to_owned()),
        }]);
        assert_eq!(gen1, vec!["tray:need:1:0"]);

        let gen2 = targets.record_generation(&[TrayNeedItem {
            id: "n2".to_owned(),
            label: "Merge PR".to_owned(),
            thread_id: "t2".to_owned(),
            item_id: None,
        }]);
        assert_eq!(gen2, vec!["tray:need:2:0"]);

        // Both current and immediately previous generation resolve accurately.
        assert_eq!(
            targets.resolve("tray:need:1:0"),
            Some(TrayOpenPayload {
                thread_id: "t1".to_owned(),
                item_id: Some("i1".to_owned()),
                need_id: Some("n1".to_owned()),
            })
        );
        assert_eq!(
            targets.resolve("tray:need:2:0"),
            Some(TrayOpenPayload {
                thread_id: "t2".to_owned(),
                item_id: None,
                need_id: Some("n2".to_owned()),
            })
        );

        // A third generation evicts generation 1 while retaining generation 2.
        let _ = targets.record_generation(&[]);
        assert_eq!(targets.resolve("tray:need:1:0"), None);
        assert!(targets.resolve("tray:need:2:0").is_some());
    }

    #[test]
    fn only_macos_goes_without_a_tray() {
        assert!(!has_tray("macos"));
        assert!(has_tray("windows"));
        assert!(has_tray("linux"));
        assert!(has_tray("freebsd"));
    }

    #[test]
    fn left_click_focuses_window_on_button_release() {
        let left_down = click_event(MouseButton::Left, MouseButtonState::Down);
        let left_up = click_event(MouseButton::Left, MouseButtonState::Up);
        let right_up = click_event(MouseButton::Right, MouseButtonState::Up);
        let middle_up = click_event(MouseButton::Middle, MouseButtonState::Up);

        assert!(!should_focus_on_tray_event(&left_down));
        assert!(should_focus_on_tray_event(&left_up));
        assert!(!should_focus_on_tray_event(&right_up));
        assert!(!should_focus_on_tray_event(&middle_up));
    }
}
