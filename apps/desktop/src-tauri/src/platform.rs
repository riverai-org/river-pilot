use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use river_pilot_core::{
    app::{Events, Platform},
    compose::Compose,
    notify::NotificationTarget,
};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_notification::NotificationExt;
use tracing::debug;

pub const MODE_UNKNOWN: u8 = 0;
pub const MODE_PERSONAL: u8 = 1;
pub const MODE_SHARED: u8 = 2;

pub struct TauriEvents {
    app: AppHandle,
    daemon_mode: Arc<AtomicU8>,
}

impl TauriEvents {
    pub fn new(app: AppHandle, daemon_mode: Arc<AtomicU8>) -> Self {
        Self { app, daemon_mode }
    }
}

fn note_handshake_mode(daemon_mode: &AtomicU8, shared: bool) {
    let next = if shared { MODE_SHARED } else { MODE_PERSONAL };
    // Only promote from UNKNOWN on handshake; periodic river-pilot-attach pongs
    // carry the initial handshake flag and must not overwrite a live
    // river-pilot-config flip in either direction.
    let _ = daemon_mode.compare_exchange(MODE_UNKNOWN, next, Ordering::AcqRel, Ordering::Acquire);
}

fn apply_live_mode(daemon_mode: &AtomicU8, shared: bool) {
    daemon_mode.store(
        if shared { MODE_SHARED } else { MODE_PERSONAL },
        Ordering::Release,
    );
}

fn track_shared_event(daemon_mode: &AtomicU8, name: &str, payload: &Value) {
    if name == "river-pilot-attach" {
        if payload["state"] != "connected" {
            daemon_mode.store(MODE_UNKNOWN, Ordering::Release);
        } else if let Some(shared) = payload["daemon"]["shared"].as_bool() {
            note_handshake_mode(daemon_mode, shared);
        } else {
            note_handshake_mode(daemon_mode, false);
        }
    } else if name == "river-pilot-config"
        && let Some(shared) = payload["sharedDaemon"]["enabled"].as_bool()
    {
        apply_live_mode(daemon_mode, shared);
    }
}

fn is_open_path_restricted(client_only: bool, daemon_mode: &AtomicU8) -> bool {
    client_only || daemon_mode.load(Ordering::Acquire) != MODE_PERSONAL
}

fn is_open_url_restricted(client_only: bool, daemon_mode: &AtomicU8) -> bool {
    !client_only && daemon_mode.load(Ordering::Acquire) != MODE_PERSONAL
}

fn check_open_url(client_only: bool, daemon_mode: &AtomicU8, url: &str) -> Result<()> {
    river_pilot_core::link::serve::validate_open_url(url)?;
    if is_open_url_restricted(client_only, daemon_mode) {
        bail!("Opening browser URLs automatically from a shared daemon is disabled");
    }
    Ok(())
}

impl Events for TauriEvents {
    fn emit(&self, name: &str, mut payload: Value) -> Result<()> {
        track_shared_event(&self.daemon_mode, name, &payload);
        if name == "river-pilot-config" {
            crate::hub::follow_config(&payload);
        }
        if name == "river-pilot-attach"
            && crate::hub::client_only()
            && let Some(object) = payload.as_object_mut()
        {
            object.insert("clientOnly".to_owned(), Value::Bool(true));
        }
        if matches!(name, "river-pilot-attach" | "river-pilot-hosts")
            && let Some(compose) = self.app.try_state::<Arc<Compose>>()
        {
            compose.wake();
        }
        self.app
            .emit(name, payload)
            .with_context(|| format!("Emitting {name}"))
    }
}

/// Shows `count` on the dock icon. The window sets it to its Inbox count,
/// the questions and approvals waiting on the user across every host it
/// shows; the daemon's own count is not used.
pub fn set_badge(app: &AppHandle, count: Option<i64>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Err(error) = window.set_badge_count(count) {
        debug!(%error, count, "setting badge");
    }
}

/// Aligns WebKitGTK's `ui-monospace` / `monospace` family with the desktop's
/// `org.gnome.desktop.interface` `monospace-font-name` setting when present and
/// installed, matching how WebKitGTK already maps `system-ui` to `gtk-font-name`.
#[cfg(target_os = "linux")]
pub fn sync_linux_webview_fonts(window: &tauri::WebviewWindow) -> Result<()> {
    use gtk::{
        gio::{self, prelude::SettingsExt as _},
        pango,
        prelude::WidgetExt as _,
    };
    use webkit2gtk::SettingsExt as _;

    window
        .with_webview(|webview| {
            let Some(web_settings) = webkit2gtk::WebViewExt::settings(&webview.inner()) else {
                return;
            };
            let Some(source) = gio::SettingsSchemaSource::default() else {
                return;
            };
            let Some(schema) = source.lookup("org.gnome.desktop.interface", true) else {
                return;
            };
            if schema.path().is_none() || !schema.has_key("monospace-font-name") {
                return;
            }
            let desktop = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
            let value = desktop.string("monospace-font-name");
            let desc = pango::FontDescription::from_string(&value);
            let family = desc.family();
            if let Some(name) = family.as_deref().and_then(preferred_linux_monospace_family) {
                let target = name.to_lowercase();
                if let Some(installed) = pango_font_families(&webview.inner().pango_context())
                    .into_iter()
                    .find(|candidate| candidate.to_lowercase() == target)
                {
                    web_settings.set_monospace_font_family(&installed);
                }
            }
        })
        .context("Reaching the main webview to configure Linux fonts")
}

/// Enumerate on the desktop, even when its threads run on a remote host.
#[cfg(target_os = "macos")]
#[tauri::command]
pub async fn installed_font_families(app: AppHandle) -> Result<Vec<String>, String> {
    let (send, receive) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        drop(send.send(macos_font_families()));
    })
    .map_err(|error| error.to_string())?;
    receive.await.map_err(|error| error.to_string())?
}

#[cfg(target_os = "linux")]
#[tauri::command]
pub async fn installed_font_families(app: AppHandle) -> Result<Vec<String>, String> {
    let handle = app.clone();
    let (send, receive) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        drop(send.send(linux_font_families(&handle)));
    })
    .map_err(|error| error.to_string())?;
    receive.await.map_err(|error| error.to_string())?
}

#[cfg(windows)]
#[tauri::command]
pub async fn installed_font_families() -> Result<Vec<String>, String> {
    tokio::task::spawn_blocking(windows_font_families)
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
#[tauri::command]
pub async fn installed_font_families() -> Result<Vec<String>, String> {
    Ok(Vec::new())
}

#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
fn normalize_font_families<I>(families: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut names: Vec<String> = families
        .into_iter()
        .filter(|name| {
            let trimmed = name.trim();
            !trimmed.is_empty() && !trimmed.starts_with('.')
        })
        .collect();
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    names.dedup_by(|left, right| left.to_lowercase() == right.to_lowercase());
    names
}

#[cfg(any(target_os = "linux", test))]
fn is_pango_generic_family(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "sans"
            | "sans-serif"
            | "serif"
            | "monospace"
            | "system-ui"
            | "ui-sans-serif"
            | "ui-serif"
            | "ui-monospace"
            | "ui-rounded"
            | "cursive"
            | "fantasy"
            | "emoji"
            | "math"
    )
}

#[cfg(any(target_os = "linux", test))]
fn preferred_linux_monospace_family(family: &str) -> Option<&str> {
    let candidate = family
        .split(',')
        .next()?
        .trim()
        .trim_matches(['"', '\''])
        .trim();
    if candidate.is_empty() || candidate.starts_with('.') || is_pango_generic_family(candidate) {
        return None;
    }
    Some(candidate)
}

#[cfg(target_os = "linux")]
fn pango_font_families(context: &gtk::pango::Context) -> Vec<String> {
    use gtk::pango::prelude::FontFamilyExt as _;

    let raw = context
        .list_families()
        .into_iter()
        .map(|family| family.name().as_str().to_owned())
        .filter(|name| !is_pango_generic_family(name));
    normalize_font_families(raw)
}

#[cfg(target_os = "linux")]
fn linux_font_families(app: &AppHandle) -> Result<Vec<String>, String> {
    use gtk::prelude::WidgetExt as _;

    if !gtk::is_initialized_main_thread() {
        return Err("GTK is not initialized on the main thread".into());
    }
    let context = app
        .get_webview_window("main")
        .and_then(|window| window.gtk_window().ok())
        .map(|window| window.pango_context())
        .unwrap_or_else(|| gtk::Label::new(None).pango_context());
    Ok(pango_font_families(&context))
}

#[cfg(any(windows, test))]
fn decode_windows_face_name(face: &[u16]) -> Option<String> {
    let end = face
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(face.len());
    let decoded = String::from_utf16(&face[..end]).ok()?;
    let trimmed = decoded.trim();
    // Win32 GDI synthesizes `@`-prefixed vertical-writing aliases (e.g. `@Yu Gothic`)
    // alongside the normal horizontal family; editors only offer horizontal families.
    if trimmed.is_empty() || trimmed.starts_with('@') || trimmed.starts_with('.') {
        return None;
    }
    Some(decoded)
}

#[cfg(windows)]
fn windows_font_families() -> Result<Vec<String>, String> {
    use windows_sys::Win32::{
        Foundation::LPARAM,
        Graphics::Gdi::{
            CreateCompatibleDC, DEFAULT_CHARSET, DeleteDC, EnumFontFamiliesExW, HDC, LOGFONTW,
            TEXTMETRICW,
        },
    };

    struct MemoryDc(HDC);
    impl Drop for MemoryDc {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null memory DC created by `CreateCompatibleDC`.
            unsafe {
                DeleteDC(self.0);
            }
        }
    }

    unsafe extern "system" fn collect_font_family(
        logfont: *const LOGFONTW,
        _metric: *const TEXTMETRICW,
        _font_type: u32,
        lparam: LPARAM,
    ) -> i32 {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if logfont.is_null() || lparam == 0 {
                return 1;
            }
            // SAFETY: GDI passes a valid `LOGFONTW` pointer for the duration of
            // this callback, and `lparam` points to the caller's `Vec<String>`
            // on the same thread during synchronous `EnumFontFamiliesExW`.
            let face = unsafe { &(*logfont).lfFaceName };
            if let Some(name) = decode_windows_face_name(face) {
                // SAFETY: `lparam` was cast from `&mut names` below and is
                // accessed exclusively by this synchronous callback.
                let names = unsafe { &mut *(lparam as *mut Vec<String>) };
                names.push(name);
            }
            1
        }));
        result.unwrap_or(0)
    }

    // SAFETY: Passing null creates a memory DC compatible with the application's current screen.
    let hdc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
    if hdc.is_null() {
        return Err("Could not create a device context to enumerate installed fonts".into());
    }
    let _dc = MemoryDc(hdc);

    let query = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..LOGFONTW::default()
    };
    let mut names = Vec::new();
    // SAFETY: `hdc` is valid for `_dc`'s lifetime, `query` and `names` live on this
    // stack frame for the entire synchronous `EnumFontFamiliesExW` call, and `dwflags` must be 0.
    unsafe {
        EnumFontFamiliesExW(
            hdc,
            &query,
            Some(collect_font_family),
            std::ptr::from_mut(&mut names) as LPARAM,
            0,
        );
    }
    Ok(normalize_font_families(names))
}

#[cfg(target_os = "macos")]
fn macos_font_families() -> Result<Vec<String>, String> {
    use std::ffi::CStr;

    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};

    // SAFETY: called on the main thread. NSFontManager's shared manager and
    // availableFontFamilies return non-null objects, retained for this call.
    let families: Retained<AnyObject> = unsafe {
        let manager: Retained<AnyObject> = msg_send![class!(NSFontManager), sharedFontManager];
        msg_send![&manager, availableFontFamilies]
    };
    // SAFETY: families is an NSArray<NSString *>; count returns NSUInteger.
    let count: usize = unsafe { msg_send![&families, count] };
    let mut names = Vec::with_capacity(count);
    for index in 0..count {
        // SAFETY: index is in bounds and families owns each NSString. Its
        // UTF8String is NUL-terminated and copied before the array is dropped.
        let name = unsafe {
            let family: *mut AnyObject = msg_send![&families, objectAtIndex: index];
            let utf8: *const std::ffi::c_char = msg_send![family, UTF8String];
            if utf8.is_null() {
                return Err("Could not read an installed font family name".into());
            }
            CStr::from_ptr(utf8)
                .to_str()
                .map_err(|error| error.to_string())?
                .to_owned()
        };
        names.push(name);
    }
    Ok(normalize_font_families(names))
}

pub struct TauriPlatform {
    app: AppHandle,
    client_only: bool,
    daemon_mode: Arc<AtomicU8>,
}

impl TauriPlatform {
    pub fn new(app: AppHandle, daemon_mode: Arc<AtomicU8>) -> Self {
        Self {
            app,
            client_only: crate::hub::client_only(),
            daemon_mode,
        }
    }

    fn open_path_restricted(&self) -> bool {
        is_open_path_restricted(self.client_only, &self.daemon_mode)
    }
}

impl Platform for TauriPlatform {
    fn show_notification(
        &self,
        title: &str,
        body: &str,
        sound: &str,
        target: Option<&NotificationTarget>,
    ) {
        // A hands-off process never registers the notification plugin; a
        // notification an attached daemon forwards is dropped there.
        if river_pilot_core::agent::hands_off() {
            #[cfg(feature = "desktop-test")]
            crate::notification_fixture::record(&self.app, title, body, sound, target);
            debug!(title, "notification dropped in a hands-off process");
            return;
        }
        // Once River Pilot is the notification center's delegate, every alert goes
        // through it: the plugin would install its own delegate, and later
        // clicks would no longer open their targets.
        #[cfg(target_os = "macos")]
        if crate::notifications::installed() {
            let target = target.and_then(|target| {
                serde_json::to_string(target)
                    .inspect_err(|error| debug!(%error, "encoding a notification target"))
                    .ok()
            });
            let (title, body, sound) = (title.to_owned(), body.to_owned(), sound.to_owned());
            if let Err(error) = self.app.run_on_main_thread(move || {
                crate::notifications::show(&title, &body, &sound, target.as_deref());
            }) {
                debug!(%error, "showing notification");
            }
            return;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = target;
        // A daemon on a Mac names macOS system sounds; a Linux desktop
        // plays its sound theme's message sound for a name it lacks.
        #[cfg(target_os = "linux")]
        let sound = if sound.is_empty()
            || river_pilot_core::notify::sounds()
                .iter()
                .any(|s| s == sound)
        {
            sound
        } else {
            "message-new-instant"
        };
        let mut notification = self.app.notification().builder().title(title).body(body);
        if !sound.is_empty() {
            notification = notification.sound(sound);
        }
        if let Err(err) = notification.show() {
            debug!(%err, "showing notification");
        }
    }

    /// The window sets the dock badge itself (`attach_badge`), counting
    /// across every host it shows; a daemon's count is one host's.
    fn set_badge(&self, _count: Option<i64>) {}

    /// A Mac's daemon holds the sleep assertion itself, window or no
    /// window; on Linux the window, which is in the graphical session that
    /// logind grants inhibitors to, holds it while its daemon's agents work.
    fn keep_awake(&self, busy: bool, enabled: bool) {
        if !river_pilot_core::agent::test_mode() {
            river_pilot_core::keep_awake::hold_for_window(
                tauri::async_runtime::handle().inner(),
                busy,
                enabled,
            );
        }
    }

    fn open_url(&self, url: &str) -> Result<()> {
        check_open_url(self.client_only, &self.daemon_mode, url)?;
        tauri_plugin_opener::open_url(url, None::<&str>).with_context(|| format!("Opening {url}"))
    }

    fn open_path(&self, path: &Path) -> Result<()> {
        if self.open_path_restricted() {
            bail!("Opening local paths from a shared daemon is disabled");
        }
        tauri_plugin_opener::open_path(path, None::<&str>)
            .with_context(|| format!("Opening {}", path.display()))
    }

    fn is_focused(&self) -> bool {
        crate::window_events::is_focused(&self.app)
    }

    fn window_focused(&self) -> bool {
        self.app
            .get_webview_window("main")
            .and_then(|window| window.is_focused().ok())
            .unwrap_or(false)
    }

    fn set_shared_daemon(&self, shared: bool) {
        // Called only on a fresh data-connection Hello (never on periodic
        // river-pilot-attach pongs), so a data reconnect after a missed river-pilot-config
        // event restores the daemon's current mode.
        apply_live_mode(&self.daemon_mode, shared);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn shared_restriction_blocks_until_personal_and_survives_stale_attach_pongs() {
        let daemon_mode = AtomicU8::new(MODE_UNKNOWN);
        // Unknown mode fails closed for normal windows; isolated shared-client
        // windows allow browser open_url for OAuth while blocking open_path.
        assert!(is_open_path_restricted(false, &daemon_mode));
        assert!(is_open_url_restricted(false, &daemon_mode));
        assert!(is_open_path_restricted(true, &daemon_mode));
        assert!(!is_open_url_restricted(true, &daemon_mode));

        // Personal handshake unblocks a normal window, while a client-only
        // window keeps open_path blocked.
        note_handshake_mode(&daemon_mode, false);
        assert!(!is_open_path_restricted(false, &daemon_mode));
        assert!(!is_open_url_restricted(false, &daemon_mode));
        assert!(is_open_path_restricted(true, &daemon_mode));
        assert!(!is_open_url_restricted(true, &daemon_mode));

        // Live river-pilot-config flip to shared restricts normal windows immediately,
        // and a later periodic river-pilot-attach pong carrying the old handshake
        // shared=false must not re-enable callbacks.
        track_shared_event(
            &daemon_mode,
            "river-pilot-config",
            &json!({"sharedDaemon": {"enabled": true}}),
        );
        assert!(is_open_path_restricted(false, &daemon_mode));
        assert!(is_open_url_restricted(false, &daemon_mode));
        track_shared_event(
            &daemon_mode,
            "river-pilot-attach",
            &json!({"state": "connected", "daemon": {"shared": false}}),
        );
        assert!(is_open_path_restricted(false, &daemon_mode));
        assert!(is_open_url_restricted(false, &daemon_mode));

        // Live river-pilot-config flip back to personal unblocks again, and a later
        // periodic river-pilot-attach pong carrying an earlier shared=true handshake
        // must not re-restrict callbacks.
        track_shared_event(
            &daemon_mode,
            "river-pilot-config",
            &json!({"sharedDaemon": {"enabled": false}}),
        );
        assert!(!is_open_path_restricted(false, &daemon_mode));
        assert!(!is_open_url_restricted(false, &daemon_mode));
        track_shared_event(
            &daemon_mode,
            "river-pilot-attach",
            &json!({"state": "connected", "daemon": {"shared": true}}),
        );
        assert!(!is_open_path_restricted(false, &daemon_mode));
        assert!(!is_open_url_restricted(false, &daemon_mode));

        // Disconnect resets back to UNKNOWN (restricted for normal windows).
        track_shared_event(
            &daemon_mode,
            "river-pilot-attach",
            &json!({"state": "reconnecting"}),
        );
        assert!(is_open_path_restricted(false, &daemon_mode));
        assert!(is_open_url_restricted(false, &daemon_mode));

        // Fresh data reconnect after a missed river-pilot-config flip (control stayed
        // connected with shared=true) refreshes mode directly via apply_live_mode,
        // and a subsequent stale river-pilot-attach pong does not re-restrict it.
        apply_live_mode(&daemon_mode, true);
        assert!(is_open_path_restricted(false, &daemon_mode));
        apply_live_mode(&daemon_mode, false);
        assert!(!is_open_path_restricted(false, &daemon_mode));
        assert!(!is_open_url_restricted(false, &daemon_mode));
        track_shared_event(
            &daemon_mode,
            "river-pilot-attach",
            &json!({"state": "connected", "daemon": {"shared": true}}),
        );
        assert!(!is_open_path_restricted(false, &daemon_mode));
        assert!(!is_open_url_restricted(false, &daemon_mode));
    }

    #[test]
    fn open_url_enforces_http_https_in_personal_and_client_only_shared_windows() {
        let personal = AtomicU8::new(MODE_PERSONAL);
        let shared = AtomicU8::new(MODE_SHARED);

        for (client_only, mode) in [(false, &personal), (true, &shared)] {
            assert!(check_open_url(client_only, mode, "https://example.com/oauth").is_ok());
            assert!(check_open_url(client_only, mode, "http://127.0.0.1:8080/cb").is_ok());
            for disallowed in [
                "file:///etc/passwd",
                "smb://evil.example/share/app",
                "ssh://evil.example",
                "javascript:alert(1)",
                "river-pilot://open",
                "https://example.com/bad\nline",
                "https://example.com/bad\rline",
                "https://example.com/\x00",
            ] {
                assert!(
                    check_open_url(client_only, mode, disallowed).is_err(),
                    "client_only={client_only} must reject {disallowed:?}"
                );
            }
        }
        // Standard window connected to a shared daemon still rejects even https.
        assert!(check_open_url(false, &shared, "https://example.com/oauth").is_err());
    }

    #[test]
    fn font_family_normalization_sorts_deduplicates_and_filters_hidden_names() {
        let families = normalize_font_families(
            [
                "zlib Mono",
                "Cascadia Mono",
                "cascadia mono",
                "Arial",
                "",
                "   ",
                ".AppleSystemUIFont",
                ".LastResort",
                "Ubuntu Sans Mono",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert_eq!(
            families,
            vec!["Arial", "Cascadia Mono", "Ubuntu Sans Mono", "zlib Mono",]
        );
    }

    #[test]
    fn linux_font_helpers_reject_generic_aliases_and_extract_desktop_monospace() {
        for generic in [
            "Sans",
            "sans-serif",
            "Serif",
            "Monospace",
            "System-ui",
            "ui-monospace",
        ] {
            assert!(is_pango_generic_family(generic), "{generic}");
            assert_eq!(preferred_linux_monospace_family(generic), None, "{generic}");
        }
        assert!(!is_pango_generic_family("Ubuntu Sans"));
        assert!(!is_pango_generic_family("Ubuntu Sans Mono"));
        assert_eq!(
            preferred_linux_monospace_family("Ubuntu Sans Mono"),
            Some("Ubuntu Sans Mono")
        );
        assert_eq!(
            preferred_linux_monospace_family("'JetBrains Mono', Noto Color Emoji"),
            Some("JetBrains Mono")
        );
        assert_eq!(preferred_linux_monospace_family(".HiddenMono"), None);
        assert_eq!(preferred_linux_monospace_family("   "), None);
    }

    #[test]
    fn windows_face_decoder_handles_nul_termination_and_skips_vertical_aliases() {
        let mut padded = [0u16; 32];
        for (slot, unit) in padded.iter_mut().zip("Consolas".encode_utf16()) {
            *slot = unit;
        }
        padded[10] = b'X' as u16;
        assert_eq!(
            decode_windows_face_name(&padded).as_deref(),
            Some("Consolas")
        );

        let full: Vec<u16> = "A".repeat(32).encode_utf16().collect();
        assert_eq!(
            decode_windows_face_name(&full).as_deref(),
            Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
        );

        let vertical: Vec<u16> = "@Yu Gothic\0".encode_utf16().collect();
        assert_eq!(decode_windows_face_name(&vertical), None);

        let hidden: Vec<u16> = ".System\0".encode_utf16().collect();
        assert_eq!(decode_windows_face_name(&hidden), None);

        assert_eq!(decode_windows_face_name(&[0u16; 32]), None);
        assert_eq!(decode_windows_face_name(&[0xD800, 0]), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_enumerates_sorted_unique_font_families() {
        // NSFontManager requires the main thread; off-main-thread libtest workers
        // defer live enumeration coverage to the native settings desktop spec.
        if objc2::MainThreadMarker::new().is_none() {
            return;
        }
        let families = macos_font_families().expect("macOS font enumeration succeeds");
        assert!(families.iter().any(|name| name == "Menlo"));
        assert!(
            families
                .iter()
                .all(|name| !name.is_empty() && !name.starts_with('.'))
        );
        let mut expected = families.clone();
        expected.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
        expected.dedup_by(|left, right| left.to_lowercase() == right.to_lowercase());
        assert_eq!(families, expected);
    }

    #[cfg(windows)]
    #[test]
    fn windows_enumerates_sorted_unique_font_families() {
        let families = windows_font_families().expect("Windows font enumeration succeeds");
        assert!(!families.is_empty());
        assert!(families.iter().any(|name| matches!(
            name.as_str(),
            "Arial" | "Consolas" | "Courier New" | "Segoe UI"
        )));
        assert!(
            families
                .iter()
                .all(|name| !name.is_empty() && !name.starts_with('@') && !name.starts_with('.'))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_enumerates_non_generic_font_families_when_gtk_initializes() {
        use gtk::prelude::WidgetExt as _;

        if gtk::init().is_err() {
            return;
        }
        let families = pango_font_families(&gtk::Label::new(None).pango_context());
        assert!(families.iter().all(|name| !name.is_empty()
            && !name.starts_with('.')
            && !is_pango_generic_family(name)));
        let mut expected = families.clone();
        expected.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
        expected.dedup_by(|left, right| left.to_lowercase() == right.to_lowercase());
        assert_eq!(families, expected);
    }
}
