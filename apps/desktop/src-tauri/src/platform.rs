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

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub async fn installed_font_families() -> Result<Vec<String>, String> {
    // Non-macOS targets fall back cleanly to the default system monospace font
    // without displaying an error banner in Settings → Editor.
    Ok(Vec::new())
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
        if !name.is_empty() {
            names.push(name);
        }
    }
    names.sort_unstable();
    names.dedup();
    names.sort_by_cached_key(|name| name.to_lowercase());
    Ok(names)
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
}
