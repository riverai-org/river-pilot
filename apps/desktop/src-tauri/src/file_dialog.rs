//! Native file and folder dialogs for River Pilot desktop.
//!
//! On Linux, both `rfd`'s default GTK3 backend (`tauri-plugin-dialog`) and
//! WebKitGTK's default `<input type="file">` handler fall back outside Flatpak
//! to the legacy GTK3 `GtkFileChooserDialog`, which restores oversized
//! `org.gtk.Settings.FileChooser` geometry and renders unparented legacy chrome.
//!
//! This module routes every Linux open, folder-pick, save, and WebKitGTK
//! `<input type="file">` request through `org.freedesktop.portal.FileChooser`
//! over the session D-Bus with the main window's Wayland (`xdg_foreign`) or X11
//! (`XID`) parent handle so the desktop opens its modern native picker (GNOME
//! Files / Nautilus on GNOME, Dolphin on KDE) properly attached and sized.
//! When no portal daemon is running (for example, Xvfb CI or minimal WMs), it
//! falls back to a parented, modal, bounded-size `gtk::FileChooserDialog` on
//! Tauri's main GTK thread.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickPathOptions {
    pub title: Option<String>,
    pub default_path: Option<PathBuf>,
    #[serde(default)]
    pub directory: bool,
    #[serde(default)]
    pub multiple: bool,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum PickResult {
    Single(Option<String>),
    Multiple(Option<Vec<String>>),
}

/// Opens a native file or folder picker parented to `window`.
///
/// The frontend invokes this command on Linux; non-Linux callers continue to use
/// `@tauri-apps/plugin-dialog` directly, though this command also delegates to
/// `tauri-plugin-dialog` if invoked on another platform.
#[tauri::command]
pub async fn pick_path(
    window: tauri::WebviewWindow,
    options: PickPathOptions,
) -> Result<PickResult, String> {
    #[cfg(target_os = "linux")]
    {
        linux::pick_path(&window, options).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        non_linux::pick_path(&window, options).await
    }
}

#[cfg(target_os = "linux")]
pub async fn save_file(
    app: &tauri::AppHandle,
    name: &str,
    directory: Option<PathBuf>,
) -> Result<Option<PathBuf>, String> {
    linux::save_file(app, name, directory).await
}

#[cfg(target_os = "linux")]
pub fn install_linux_file_chooser(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    linux::install_file_chooser(window)
}

#[cfg(not(target_os = "linux"))]
mod non_linux {
    use tauri::Manager;
    use tauri_plugin_dialog::DialogExt;

    use super::{PickPathOptions, PickResult};

    pub async fn pick_path(
        window: &tauri::WebviewWindow,
        options: PickPathOptions,
    ) -> Result<PickResult, String> {
        let mut dialog = window.app_handle().dialog().file().set_parent(window);
        if let Some(title) = options.title {
            dialog = dialog.set_title(title);
        }
        if let Some(default_path) = options.default_path {
            if default_path.is_dir() {
                dialog = dialog.set_directory(default_path);
            } else if let Some(parent) = default_path.parent().filter(|p| !p.as_os_str().is_empty())
            {
                dialog = dialog.set_directory(parent);
            }
        }
        if options.directory {
            if options.multiple {
                let (tx, rx) = tokio::sync::oneshot::channel();
                dialog.pick_folders(move |paths| {
                    let _ = tx.send(paths);
                });
                let picked = rx
                    .await
                    .map_err(|_| "The folder picker closed without an answer")?;
                Ok(PickResult::Multiple(picked.map(|list| {
                    list.into_iter()
                        .filter_map(|p| p.into_path().ok())
                        .map(|p| p.display().to_string())
                        .collect()
                })))
            } else {
                let (tx, rx) = tokio::sync::oneshot::channel();
                dialog.pick_folder(move |path| {
                    let _ = tx.send(path);
                });
                let picked = rx
                    .await
                    .map_err(|_| "The folder picker closed without an answer")?;
                Ok(PickResult::Single(
                    picked
                        .and_then(|p| p.into_path().ok())
                        .map(|p| p.display().to_string()),
                ))
            }
        } else if options.multiple {
            let (tx, rx) = tokio::sync::oneshot::channel();
            dialog.pick_files(move |paths| {
                let _ = tx.send(paths);
            });
            let picked = rx
                .await
                .map_err(|_| "The file picker closed without an answer")?;
            Ok(PickResult::Multiple(picked.map(|list| {
                list.into_iter()
                    .filter_map(|p| p.into_path().ok())
                    .map(|p| p.display().to_string())
                    .collect()
            })))
        } else {
            let (tx, rx) = tokio::sync::oneshot::channel();
            dialog.pick_file(move |path| {
                let _ = tx.send(path);
            });
            let picked = rx
                .await
                .map_err(|_| "The file picker closed without an answer")?;
            Ok(PickResult::Single(
                picked
                    .and_then(|p| p.into_path().ok())
                    .map(|p| p.display().to_string()),
            ))
        }
    }
}

#[cfg(any(target_os = "linux", test))]
mod pure {
    use std::path::{Path, PathBuf};

    /// Portal filter entry matching D-Bus signature `(sa(us))`:
    /// `(label, [(kind, pattern), ...])` where `kind == 0` is glob and `kind == 1` is MIME type.
    pub type PortalFilter = (String, Vec<(u32, String)>);

    /// Converts a D-Bus unique bus name (e.g. `:1.42`) into the request path
    /// segment specified by `org.freedesktop.portal.Request`.
    pub fn sanitize_sender_name(unique_name: &str) -> String {
        unique_name.trim_start_matches(':').replace('.', "_")
    }

    /// Builds the predicted `org.freedesktop.portal.Request` object path so the
    /// caller can subscribe to `Response` before invoking the portal method.
    pub fn request_object_path(unique_name: &str, token: &str) -> String {
        format!(
            "/org/freedesktop/portal/desktop/request/{}/{}",
            sanitize_sender_name(unique_name),
            token
        )
    }

    /// Encodes a filesystem path as a NUL-terminated byte array (`ay`) as
    /// required by `org.freedesktop.portal.FileChooser`'s `current_folder`.
    #[cfg(unix)]
    pub fn encode_portal_path(path: &Path) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = path.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        bytes
    }

    /// Resolves `default_path` into an existing starting directory, falling back
    /// to its parent directory when `default_path` is a file or does not exist.
    pub fn resolve_starting_directory(default_path: Option<&Path>) -> Option<PathBuf> {
        let path = default_path?;
        if path.as_os_str().is_empty() {
            return None;
        }
        if path.is_dir() {
            return Some(path.to_path_buf());
        }
        let parent = path.parent()?;
        if !parent.as_os_str().is_empty() && parent.is_dir() {
            Some(parent.to_path_buf())
        } else {
            None
        }
    }

    /// Converts MIME types from a WebKitGTK `FileChooserRequest` into portal
    /// filter tuples, appending an "All files" fallback filter.
    pub fn mime_types_to_portal_filters(mime_types: &[String]) -> Vec<PortalFilter> {
        let rules: Vec<(u32, String)> = mime_types
            .iter()
            .map(|mime| mime.trim())
            .filter(|mime| !mime.is_empty())
            .map(|mime| (1u32, mime.to_owned()))
            .collect();
        if rules.is_empty() {
            return Vec::new();
        }
        let label = if rules.iter().all(|(_, mime)| mime.starts_with("image/")) {
            "Images".to_owned()
        } else {
            "Supported files".to_owned()
        };
        vec![
            (label, rules),
            ("All files".to_owned(), vec![(0u32, "*".to_owned())]),
        ]
    }

    /// Parses `file://` URIs returned by `org.freedesktop.portal.FileChooser`
    /// into local filesystem paths.
    #[cfg(target_os = "linux")]
    pub fn parse_portal_uris(uris: &[String]) -> Vec<PathBuf> {
        uris.iter()
            .filter_map(|uri| url::Url::parse(uri).ok())
            .filter_map(|parsed| parsed.to_file_path().ok())
            .collect()
    }

    /// Computes bounded modal dimensions for the GTK3 fallback dialog so stale
    /// `org.gtk.Settings.FileChooser` sizes cannot expand it to fill the screen.
    pub fn fallback_dialog_size(parent_width: i32, parent_height: i32) -> (i32, i32) {
        const MIN_WIDTH: i32 = 640;
        const MAX_WIDTH: i32 = 960;
        const MIN_HEIGHT: i32 = 440;
        const MAX_HEIGHT: i32 = 640;
        const MARGIN: i32 = 80;

        let width = if parent_width > 0 {
            (parent_width - MARGIN).clamp(MIN_WIDTH, MAX_WIDTH)
        } else {
            860
        };
        let height = if parent_height > 0 {
            (parent_height - MARGIN).clamp(MIN_HEIGHT, MAX_HEIGHT)
        } else {
            580
        };
        (width, height)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::{CStr, c_char, c_ulong, c_void};
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::time::Duration;

    use anyhow::{Context, Result, anyhow};
    use futures_util::StreamExt;
    use gtk::glib;
    use gtk::prelude::*;
    use tauri::Manager;
    use tracing::debug;
    use uuid::Uuid;
    use webkit2gtk::{FileChooserRequestExt, WebViewExt};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::pure::{
        PortalFilter, encode_portal_path, fallback_dialog_size, mime_types_to_portal_filters,
        parse_portal_uris, request_object_path, resolve_starting_directory,
    };
    use super::{PickPathOptions, PickResult};

    const PORTAL_BUS_NAME: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
    const PORTAL_FILE_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";
    const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
    const DBUS_BUS_NAME: &str = "org.freedesktop.DBus";
    const DBUS_IFACE: &str = "org.freedesktop.DBus";
    const WAYLAND_EXPORT_TIMEOUT: Duration = Duration::from_millis(500);
    const PORTAL_SETUP_TIMEOUT: Duration = Duration::from_secs(5);

    type WaylandExportedCallback = unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void);
    type GdkWaylandExportFn = unsafe extern "C" fn(
        *mut c_void,
        WaylandExportedCallback,
        *mut c_void,
        Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> glib::ffi::gboolean;
    type GdkWaylandUnexportFn = unsafe extern "C" fn(*mut c_void);
    type GdkX11GetXidFn = unsafe extern "C" fn(*mut c_void) -> c_ulong;

    struct OpenSpec {
        title: String,
        default_dir: Option<PathBuf>,
        directory: bool,
        multiple: bool,
        mime_types: Vec<String>,
    }

    struct SaveSpec {
        title: String,
        file_name: String,
        default_dir: Option<PathBuf>,
    }

    /// Balances a successful `gdk_wayland_window_export_handle` call when the
    /// portal dialog finishes.
    struct WaylandExportGuard {
        app: tauri::AppHandle,
        label: String,
        exported: bool,
    }

    impl Drop for WaylandExportGuard {
        fn drop(&mut self) {
            if !self.exported {
                return;
            }
            let app = self.app.clone();
            let label = self.label.clone();
            let _ = self.app.run_on_main_thread(move || {
                let Some(window) = app.get_webview_window(&label) else {
                    return;
                };
                let Ok(gtk_window) = window.gtk_window() else {
                    return;
                };
                if let Some(gdk_window) = gtk_window.window() {
                    unexport_wayland_handle(&gdk_window);
                }
            });
        }
    }

    /// Resolves a GDK backend symbol from the already-loaded `libgdk-3` library
    /// so River Pilot links cleanly on Wayland-only and X11-only GTK3 builds.
    unsafe fn lookup_gdk_symbol(name: &CStr) -> Option<*mut c_void> {
        let ptr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        (!ptr.is_null()).then_some(ptr)
    }

    fn unexport_wayland_handle(gdk_window: &gtk::gdk::Window) {
        if gdk_window.type_().name() != "GdkWaylandWindow" {
            return;
        }
        // SAFETY: `gdk_wayland_window_unexport_handle` is a standard GTK3
        // symbol in `libgdk-3` taking `GdkWindow*`, and we verified the
        // runtime GType is `GdkWaylandWindow` on the GTK main thread.
        unsafe {
            let Some(symbol) = lookup_gdk_symbol(c"gdk_wayland_window_unexport_handle") else {
                return;
            };
            let unexport: GdkWaylandUnexportFn = std::mem::transmute(symbol);
            unexport(gdk_window.as_ptr().cast::<c_void>());
        }
    }

    /// Starts exporting a portal parent window identifier from `gtk_window` on
    /// the GTK main thread. Returns `(receiver, exported_wayland_handle)`.
    fn begin_export_parent_on_gtk_thread(
        gtk_window: &gtk::ApplicationWindow,
    ) -> (tokio::sync::oneshot::Receiver<String>, bool) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let Some(gdk_window) = gtk_window.window() else {
            let _ = tx.send(String::new());
            return (rx, false);
        };
        let type_name = gdk_window.type_().name();
        if type_name == "GdkX11Window" {
            // SAFETY: Runtime GType is verified as `GdkX11Window` and we are on
            // the GTK main thread.
            let id = unsafe {
                lookup_gdk_symbol(c"gdk_x11_window_get_xid")
                    .map(|symbol| {
                        let get_xid: GdkX11GetXidFn = std::mem::transmute(symbol);
                        format!("x11:{:x}", get_xid(gdk_window.as_ptr().cast::<c_void>()))
                    })
                    .unwrap_or_default()
            };
            let _ = tx.send(id);
            return (rx, false);
        }
        if type_name == "GdkWaylandWindow" {
            unsafe extern "C" fn on_exported(
                _window: *mut c_void,
                handle: *const c_char,
                user_data: *mut c_void,
            ) {
                let slot = unsafe {
                    &mut *user_data.cast::<Option<tokio::sync::oneshot::Sender<String>>>()
                };
                if let Some(sender) = slot.take() {
                    let identifier = if handle.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(handle) }
                            .to_str()
                            .map(|value| format!("wayland:{value}"))
                            .unwrap_or_default()
                    };
                    let _ = sender.send(identifier);
                }
            }

            unsafe extern "C" fn destroy_sender(user_data: *mut c_void) {
                if !user_data.is_null() {
                    let _ = unsafe {
                        Box::from_raw(
                            user_data.cast::<Option<tokio::sync::oneshot::Sender<String>>>(),
                        )
                    };
                }
            }

            // SAFETY: Runtime GType is verified as `GdkWaylandWindow` and we
            // are on the GTK main thread. `destroy_sender` frees the boxed
            // sender once GTK releases the callback.
            let started = unsafe {
                if let Some(symbol) = lookup_gdk_symbol(c"gdk_wayland_window_export_handle") {
                    let export: GdkWaylandExportFn = std::mem::transmute(symbol);
                    let boxed = Box::into_raw(Box::new(Some(tx))).cast::<c_void>();
                    let ok = export(
                        gdk_window.as_ptr().cast::<c_void>(),
                        on_exported,
                        boxed,
                        Some(destroy_sender),
                    ) != 0;
                    if !ok {
                        // When GTK returns FALSE it does not invoke destroy_func.
                        let mut slot = Box::from_raw(
                            boxed.cast::<Option<tokio::sync::oneshot::Sender<String>>>(),
                        );
                        if let Some(sender) = slot.take() {
                            let _ = sender.send(String::new());
                        }
                    }
                    ok
                } else {
                    let _ = tx.send(String::new());
                    false
                }
            };
            return (rx, started);
        }

        let _ = tx.send(String::new());
        (rx, false)
    }

    async fn export_parent_window(
        app: &tauri::AppHandle,
        label: &str,
    ) -> (String, WaylandExportGuard) {
        let (setup_tx, setup_rx) = tokio::sync::oneshot::channel();
        let app_clone = app.clone();
        let label_owned = label.to_owned();
        if app
            .run_on_main_thread(move || {
                let result = app_clone
                    .get_webview_window(&label_owned)
                    .and_then(|window| window.gtk_window().ok())
                    .map(|gtk_window| begin_export_parent_on_gtk_thread(&gtk_window));
                let _ = setup_tx.send(result);
            })
            .is_err()
        {
            return (
                String::new(),
                WaylandExportGuard {
                    app: app.clone(),
                    label: label.to_owned(),
                    exported: false,
                },
            );
        }

        let Ok(Some((handle_rx, exported))) = setup_rx.await else {
            return (
                String::new(),
                WaylandExportGuard {
                    app: app.clone(),
                    label: label.to_owned(),
                    exported: false,
                },
            );
        };
        let guard = WaylandExportGuard {
            app: app.clone(),
            label: label.to_owned(),
            exported,
        };
        let identifier = tokio::time::timeout(WAYLAND_EXPORT_TIMEOUT, handle_rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        (identifier, guard)
    }

    async fn subscribe_portal_response(
        conn: &zbus::Connection,
        path: &str,
    ) -> Result<zbus::MessageStream> {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(PORTAL_BUS_NAME)?
            .interface(PORTAL_REQUEST_IFACE)?
            .member("Response")?
            .path(path)?
            .build();
        Ok(zbus::MessageStream::for_match_rule(rule, conn, Some(1)).await?)
    }

    async fn subscribe_portal_owner_changes(
        conn: &zbus::Connection,
    ) -> Result<zbus::MessageStream> {
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(DBUS_BUS_NAME)?
            .interface(DBUS_IFACE)?
            .member("NameOwnerChanged")?
            .arg(0, PORTAL_BUS_NAME)?
            .build();
        Ok(zbus::MessageStream::for_match_rule(rule, conn, Some(8)).await?)
    }

    pub(super) fn extract_portal_uris(results: &HashMap<String, OwnedValue>) -> Vec<PathBuf> {
        let uris: Vec<String> = results
            .get("uris")
            .cloned()
            .and_then(|value| Vec::<String>::try_from(value).ok())
            .unwrap_or_default();
        parse_portal_uris(&uris)
    }

    /// Maps an `org.freedesktop.portal.Request::Response` status code:
    /// `0` = success, `1` = user cancelled, `2`+ = backend/other failure (which
    /// must return `Err` so the bounded GTK fallback runs).
    pub(super) fn decode_portal_response(
        code: u32,
        results: &HashMap<String, OwnedValue>,
    ) -> Result<Vec<PathBuf>> {
        match code {
            0 => Ok(extract_portal_uris(results)),
            1 => Ok(Vec::new()),
            _ => Err(anyhow!("FileChooser portal failed with response {code}")),
        }
    }

    pub(super) fn is_portal_owner_lost(
        active_owner: &str,
        old_owner: &str,
        new_owner: &str,
    ) -> bool {
        !active_owner.is_empty() && old_owner == active_owner && new_owner != active_owner
    }

    async fn await_portal_uris(
        mut response_stream: zbus::MessageStream,
        mut owner_stream: zbus::MessageStream,
        active_owner: &str,
    ) -> Result<Vec<PathBuf>> {
        loop {
            tokio::select! {
                biased;
                maybe_msg = response_stream.next() => {
                    let message = maybe_msg
                        .ok_or_else(|| anyhow!("Portal request stream ended before responding"))??;
                    let (code, results): (u32, HashMap<String, OwnedValue>) = message
                        .body()
                        .deserialize()
                        .context("Decoding portal FileChooser response")?;
                    return decode_portal_response(code, &results);
                }
                maybe_owner = owner_stream.next() => {
                    let Some(owner_msg) = maybe_owner else {
                        return Err(anyhow!("D-Bus NameOwnerChanged stream ended before portal responded"));
                    };
                    let owner_msg = owner_msg
                        .context("Reading D-Bus NameOwnerChanged signal")?;
                    let (_name, old_owner, new_owner): (String, String, String) = owner_msg
                        .body()
                        .deserialize()
                        .context("Decoding D-Bus NameOwnerChanged signal")?;
                    if is_portal_owner_lost(active_owner, &old_owner, &new_owner) {
                        return Err(anyhow!(
                            "FileChooser portal owner {active_owner} disconnected before responding"
                        ));
                    }
                }
            }
        }
    }

    pub(super) async fn portal_request_on(
        conn: &zbus::Connection,
        method: &str,
        parent_window: &str,
        title: &str,
        mut options: HashMap<&str, Value<'_>>,
    ) -> Result<Vec<PathBuf>> {
        let unique_name = conn
            .unique_name()
            .ok_or_else(|| anyhow!("Session D-Bus connection has no unique name"))?
            .as_str()
            .to_owned();
        let token = format!("river_pilot_{}", Uuid::new_v4().simple());
        let expected_path = request_object_path(&unique_name, &token);
        options.insert("handle_token", Value::from(token.as_str()));

        // Subscribe to both Request::Response and NameOwnerChanged before
        // invoking the portal so neither fast responses nor sudden portal exit
        // can be missed. Bound setup/invocation, never user selection.
        let (response_stream, owner_stream, active_owner) =
            tokio::time::timeout(PORTAL_SETUP_TIMEOUT, async {
                let owner_stream = subscribe_portal_owner_changes(conn).await?;
                let response_stream = subscribe_portal_response(conn, &expected_path).await?;
                let proxy = zbus::Proxy::new(
                    conn,
                    PORTAL_BUS_NAME,
                    PORTAL_OBJECT_PATH,
                    PORTAL_FILE_CHOOSER_IFACE,
                )
                .await
                .context("Creating FileChooser portal proxy")?;
                let reply = proxy
                    .call_method(method, &(parent_window, title, options))
                    .await
                    .with_context(|| format!("Calling {PORTAL_FILE_CHOOSER_IFACE}.{method}"))?;
                let active_owner = reply
                    .header()
                    .sender()
                    .map(|sender| sender.as_str().to_owned())
                    .unwrap_or_default();
                let returned_path: OwnedObjectPath =
                    reply.body().deserialize().with_context(|| {
                        format!("Decoding {PORTAL_FILE_CHOOSER_IFACE}.{method} handle")
                    })?;
                let response_stream = if returned_path.as_str() == expected_path {
                    response_stream
                } else {
                    subscribe_portal_response(conn, returned_path.as_str()).await?
                };
                Ok::<_, anyhow::Error>((response_stream, owner_stream, active_owner))
            })
            .await
            .map_err(|_| anyhow!("Timed out invoking {PORTAL_FILE_CHOOSER_IFACE}.{method}"))??;

        await_portal_uris(response_stream, owner_stream, &active_owner).await
    }

    async fn connect_session_bus() -> Result<zbus::Connection> {
        tokio::time::timeout(PORTAL_SETUP_TIMEOUT, zbus::Connection::session())
            .await
            .map_err(|_| anyhow!("Timed out connecting to session D-Bus"))?
            .context("Connecting to session D-Bus for FileChooser portal")
    }

    async fn portal_open(parent_window: &str, spec: &OpenSpec) -> Result<Vec<PathBuf>> {
        let conn = connect_session_bus().await?;

        let mut options: HashMap<&str, Value<'_>> = HashMap::new();
        options.insert("modal", Value::from(true));
        options.insert("multiple", Value::from(spec.multiple));
        options.insert("directory", Value::from(spec.directory));

        let encoded_folder = spec.default_dir.as_deref().map(encode_portal_path);
        if let Some(folder) = encoded_folder.as_ref() {
            options.insert("current_folder", Value::from(folder.as_slice()));
        }

        let filters: Vec<PortalFilter> = if spec.directory {
            Vec::new()
        } else {
            mime_types_to_portal_filters(&spec.mime_types)
        };
        if !filters.is_empty() {
            options.insert("filters", Value::from(filters));
        }

        portal_request_on(&conn, "OpenFile", parent_window, &spec.title, options).await
    }

    async fn portal_save(parent_window: &str, spec: &SaveSpec) -> Result<Option<PathBuf>> {
        let conn = connect_session_bus().await?;

        let mut options: HashMap<&str, Value<'_>> = HashMap::new();
        options.insert("modal", Value::from(true));
        if !spec.file_name.is_empty() {
            options.insert("current_name", Value::from(spec.file_name.as_str()));
        }
        let encoded_folder = spec.default_dir.as_deref().map(encode_portal_path);
        if let Some(folder) = encoded_folder.as_ref() {
            options.insert("current_folder", Value::from(folder.as_slice()));
        }

        Ok(
            portal_request_on(&conn, "SaveFile", parent_window, &spec.title, options)
                .await?
                .into_iter()
                .next(),
        )
    }

    fn apply_bounded_size(
        dialog: &gtk::FileChooserDialog,
        parent: Option<&gtk::ApplicationWindow>,
    ) {
        let (parent_w, parent_h) = parent.map(|window| window.size()).unwrap_or((0, 0));
        let (width, height) = fallback_dialog_size(parent_w, parent_h);
        dialog.set_resizable(true);
        dialog.set_default_size(width, height);
        // Override any oversized geometry restored from org.gtk.Settings.FileChooser.
        dialog.connect_realize(move |chooser| {
            chooser.resize(width, height);
        });
    }

    async fn gtk_open_fallback(
        app: &tauri::AppHandle,
        label: &str,
        spec: OpenSpec,
    ) -> Result<Vec<PathBuf>, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let app_clone = app.clone();
        let label_owned = label.to_owned();
        app.run_on_main_thread(move || {
            let parent = app_clone
                .get_webview_window(&label_owned)
                .and_then(|window| window.gtk_window().ok());
            let action = if spec.directory {
                gtk::FileChooserAction::SelectFolder
            } else {
                gtk::FileChooserAction::Open
            };
            let accept_label = if spec.directory { "Select" } else { "Open" };
            let dialog = gtk::FileChooserDialog::with_buttons(
                Some(&spec.title),
                parent.as_ref(),
                action,
                &[
                    ("Cancel", gtk::ResponseType::Cancel),
                    (accept_label, gtk::ResponseType::Accept),
                ],
            );
            dialog.set_modal(true);
            dialog.set_select_multiple(spec.multiple);
            if let Some(dir) = &spec.default_dir {
                let _ = dialog.set_current_folder(dir);
            }
            if !spec.directory && !spec.mime_types.is_empty() {
                let filter = gtk::FileFilter::new();
                filter.set_name(Some(
                    if spec.mime_types.iter().all(|m| m.starts_with("image/")) {
                        "Images"
                    } else {
                        "Supported files"
                    },
                ));
                for mime in &spec.mime_types {
                    filter.add_mime_type(mime);
                }
                dialog.add_filter(filter);

                let all = gtk::FileFilter::new();
                all.set_name(Some("All files"));
                all.add_pattern("*");
                dialog.add_filter(all);
            }
            apply_bounded_size(&dialog, parent.as_ref());

            let sender = Rc::new(RefCell::new(Some(tx)));
            let response_sender = sender.clone();
            dialog.connect_response(move |chooser, response| {
                let paths = if response == gtk::ResponseType::Accept {
                    if chooser.selects_multiple() {
                        chooser.filenames()
                    } else {
                        chooser.filename().into_iter().collect()
                    }
                } else {
                    Vec::new()
                };
                if let Some(tx) = response_sender.borrow_mut().take() {
                    let _ = tx.send(paths);
                }
                chooser.close();
            });
            dialog.connect_destroy(move |_| {
                if let Some(tx) = sender.borrow_mut().take() {
                    let _ = tx.send(Vec::new());
                }
            });
            dialog.show();
        })
        .map_err(|error| format!("Opening GTK file chooser fallback: {error}"))?;

        rx.await
            .map_err(|_| "The file picker closed without an answer".to_owned())
    }

    async fn gtk_save_fallback(
        app: &tauri::AppHandle,
        label: &str,
        spec: SaveSpec,
    ) -> Result<Option<PathBuf>, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let app_clone = app.clone();
        let label_owned = label.to_owned();
        app.run_on_main_thread(move || {
            let parent = app_clone
                .get_webview_window(&label_owned)
                .and_then(|window| window.gtk_window().ok());
            let dialog = gtk::FileChooserDialog::with_buttons(
                Some(&spec.title),
                parent.as_ref(),
                gtk::FileChooserAction::Save,
                &[
                    ("Cancel", gtk::ResponseType::Cancel),
                    ("Save", gtk::ResponseType::Accept),
                ],
            );
            dialog.set_modal(true);
            dialog.set_do_overwrite_confirmation(true);
            if let Some(dir) = &spec.default_dir {
                let _ = dialog.set_current_folder(dir);
            }
            if !spec.file_name.is_empty() {
                dialog.set_current_name(&spec.file_name);
            }
            apply_bounded_size(&dialog, parent.as_ref());

            let sender = Rc::new(RefCell::new(Some(tx)));
            let response_sender = sender.clone();
            dialog.connect_response(move |chooser, response| {
                let path = if response == gtk::ResponseType::Accept {
                    chooser.filename()
                } else {
                    None
                };
                if let Some(tx) = response_sender.borrow_mut().take() {
                    let _ = tx.send(path);
                }
                chooser.close();
            });
            dialog.connect_destroy(move |_| {
                if let Some(tx) = sender.borrow_mut().take() {
                    let _ = tx.send(None);
                }
            });
            dialog.show();
        })
        .map_err(|error| format!("Opening GTK save dialog fallback: {error}"))?;

        rx.await
            .map_err(|_| "The save dialog closed without an answer".to_owned())
    }

    async fn open_paths(
        app: &tauri::AppHandle,
        label: &str,
        spec: OpenSpec,
    ) -> Result<Vec<PathBuf>, String> {
        let (parent_id, guard) = export_parent_window(app, label).await;
        let portal_result = portal_open(&parent_id, &spec).await;
        drop(guard);
        match portal_result {
            Ok(paths) => Ok(paths),
            Err(error) => {
                debug!(
                    error = %format!("{error:#}"),
                    "xdg-desktop-portal FileChooser unavailable; falling back to bounded GTK dialog"
                );
                gtk_open_fallback(app, label, spec).await
            }
        }
    }

    pub async fn pick_path(
        window: &tauri::WebviewWindow,
        options: PickPathOptions,
    ) -> Result<PickResult, String> {
        let default_title = if options.directory {
            "Select folder"
        } else {
            "Open file"
        };
        let spec = OpenSpec {
            title: options
                .title
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| default_title.to_owned()),
            default_dir: resolve_starting_directory(options.default_path.as_deref()),
            directory: options.directory,
            multiple: options.multiple,
            mime_types: Vec::new(),
        };
        let multiple = spec.multiple;
        let paths = open_paths(window.app_handle(), window.label(), spec).await?;
        if multiple {
            if paths.is_empty() {
                Ok(PickResult::Multiple(None))
            } else {
                Ok(PickResult::Multiple(Some(
                    paths.into_iter().map(|p| p.display().to_string()).collect(),
                )))
            }
        } else {
            Ok(PickResult::Single(
                paths.into_iter().next().map(|p| p.display().to_string()),
            ))
        }
    }

    pub async fn save_file(
        app: &tauri::AppHandle,
        name: &str,
        directory: Option<PathBuf>,
    ) -> Result<Option<PathBuf>, String> {
        let spec = SaveSpec {
            title: "Save file".to_owned(),
            file_name: name.to_owned(),
            default_dir: resolve_starting_directory(directory.as_deref()),
        };
        let (parent_id, guard) = export_parent_window(app, "main").await;
        let portal_result = portal_save(&parent_id, &spec).await;
        drop(guard);
        match portal_result {
            Ok(path) => Ok(path),
            Err(error) => {
                debug!(
                    error = %format!("{error:#}"),
                    "xdg-desktop-portal SaveFile unavailable; falling back to bounded GTK dialog"
                );
                gtk_save_fallback(app, "main", spec).await
            }
        }
    }

    /// Intercepts WebKitGTK's `<input type="file">` requests on `window` so
    /// chat/question attachments and embedded browser file inputs use the same
    /// `xdg-desktop-portal` + bounded-GTK fallback picker instead of WebKitGTK's
    /// legacy GTK3 `GtkFileChooserDialog`.
    pub fn install_file_chooser(window: &tauri::WebviewWindow) -> Result<()> {
        let app = window.app_handle().clone();
        let label = window.label().to_owned();
        window
            .with_webview(move |webview| {
                webview
                    .inner()
                    .connect_run_file_chooser(move |_view, request| {
                        let request = request.clone();
                        let multiple = request.selects_multiple();
                        let mime_types: Vec<String> = request
                            .mime_types()
                            .into_iter()
                            .map(|mime| mime.to_string())
                            .collect();
                        let title = if multiple {
                            "Choose files"
                        } else {
                            "Choose file"
                        };
                        let spec = OpenSpec {
                            title: title.to_owned(),
                            default_dir: None,
                            directory: false,
                            multiple,
                            mime_types,
                        };
                        let app = app.clone();
                        let label = label.clone();
                        // Keep the non-Send `WebKitFileChooserRequest` on the GTK
                        // main loop while awaiting the portal call on Tokio.
                        glib::MainContext::default().spawn_local(async move {
                            let result = tauri::async_runtime::spawn(async move {
                                open_paths(&app, &label, spec).await
                            })
                            .await;
                            match result {
                                Ok(Ok(paths)) if !paths.is_empty() => {
                                    let strings: Vec<String> = paths
                                        .into_iter()
                                        .filter_map(|path| path.into_os_string().into_string().ok())
                                        .collect();
                                    if strings.is_empty() {
                                        request.cancel();
                                    } else {
                                        let refs: Vec<&str> =
                                            strings.iter().map(String::as_str).collect();
                                        request.select_files(&refs);
                                    }
                                }
                                Ok(Ok(_)) => request.cancel(),
                                Ok(Err(error)) => {
                                    debug!(%error, "WebKit file chooser failed");
                                    request.cancel();
                                }
                                Err(error) => {
                                    debug!(%error, "WebKit file chooser task cancelled");
                                    request.cancel();
                                }
                            }
                        });
                        true
                    });
            })
            .context("Installing Linux WebKitGTK file chooser handler")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::pure::{
        fallback_dialog_size, mime_types_to_portal_filters, request_object_path,
        resolve_starting_directory, sanitize_sender_name,
    };

    #[test]
    fn sanitizes_dbus_unique_name_for_portal_request_path() {
        assert_eq!(sanitize_sender_name(":1.423"), "1_423");
        assert_eq!(
            request_object_path(":1.423", "river_pilot_abc"),
            "/org/freedesktop/portal/desktop/request/1_423/river_pilot_abc"
        );
    }

    #[cfg(unix)]
    #[test]
    fn encodes_portal_path_with_trailing_nul() {
        use super::pure::encode_portal_path;
        let bytes = encode_portal_path(Path::new("/home/user/My Docs"));
        assert_eq!(bytes, b"/home/user/My Docs\0");
    }

    #[test]
    fn resolves_starting_directory_from_existing_dir_or_file_parent() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.md");
        std::fs::write(&file, "hello").unwrap();

        assert_eq!(
            resolve_starting_directory(Some(dir.path())),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(
            resolve_starting_directory(Some(&file)),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(
            resolve_starting_directory(Some(&dir.path().join("missing.txt"))),
            Some(dir.path().to_path_buf())
        );
        assert_eq!(
            resolve_starting_directory(Some(Path::new("/nonexistent/deep/path/file.txt"))),
            None
        );
        assert_eq!(resolve_starting_directory(None), None);
    }

    #[test]
    fn converts_mime_types_to_portal_filters_with_all_files_fallback() {
        assert!(mime_types_to_portal_filters(&[]).is_empty());

        let image_filters = mime_types_to_portal_filters(&[
            "image/png".to_owned(),
            "image/jpeg".to_owned(),
            " ".to_owned(),
        ]);
        assert_eq!(
            image_filters,
            vec![
                (
                    "Images".to_owned(),
                    vec![(1, "image/png".to_owned()), (1, "image/jpeg".to_owned()),],
                ),
                ("All files".to_owned(), vec![(0, "*".to_owned())]),
            ]
        );

        let mixed_filters =
            mime_types_to_portal_filters(&["image/png".to_owned(), "application/pdf".to_owned()]);
        assert_eq!(mixed_filters[0].0, "Supported files");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_file_uris_including_spaces_and_unicode() {
        use super::pure::parse_portal_uris;
        let parsed = parse_portal_uris(&[
            "file:///home/user/My%20Docs/caf%C3%A9.txt".to_owned(),
            "https://example.com/ignored".to_owned(),
            "not a url".to_owned(),
        ]);
        assert_eq!(parsed, vec![Path::new("/home/user/My Docs/café.txt")]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn encodes_portal_options_with_spec_dbus_signatures_and_decodes_response_uris() {
        use std::collections::HashMap;
        use zbus::zvariant::{OwnedValue, Value};

        use super::linux::extract_portal_uris;
        use super::pure::encode_portal_path;

        let folder = encode_portal_path(Path::new("/home/user/docs"));
        let folder_val = Value::from(folder.as_slice());
        assert_eq!(folder_val.value_signature().to_string(), "ay");

        let filters = mime_types_to_portal_filters(&["image/png".to_owned()]);
        let filters_val = Value::from(filters);
        assert_eq!(filters_val.value_signature().to_string(), "a(sa(us))");

        let mut results: HashMap<String, OwnedValue> = HashMap::new();
        let uris_val: OwnedValue = Value::from(vec![
            "file:///home/user/My%20Docs/photo.png".to_owned(),
            "file:///tmp/second.txt".to_owned(),
        ])
        .try_into()
        .unwrap();
        results.insert("uris".to_owned(), uris_val);
        assert_eq!(
            extract_portal_uris(&results),
            vec![
                Path::new("/home/user/My Docs/photo.png"),
                Path::new("/tmp/second.txt"),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decode_portal_response_distinguishes_success_cancel_and_backend_failure() {
        use std::collections::HashMap;
        use zbus::zvariant::{OwnedValue, Value};

        use super::linux::{decode_portal_response, is_portal_owner_lost};

        let mut results: HashMap<String, OwnedValue> = HashMap::new();
        let uris_val: OwnedValue = Value::from(vec!["file:///tmp/chosen.rs".to_owned()])
            .try_into()
            .unwrap();
        results.insert("uris".to_owned(), uris_val);

        assert_eq!(
            decode_portal_response(0, &results).unwrap(),
            vec![Path::new("/tmp/chosen.rs")]
        );
        assert!(decode_portal_response(1, &results).unwrap().is_empty());
        assert!(decode_portal_response(2, &results).is_err());
        assert!(decode_portal_response(99, &HashMap::new()).is_err());

        assert!(!is_portal_owner_lost(":1.5", "", ":1.5"));
        assert!(!is_portal_owner_lost(":1.5", ":1.4", ":1.5"));
        assert!(is_portal_owner_lost(":1.5", ":1.5", ""));
        assert!(is_portal_owner_lost(":1.5", ":1.5", ":1.6"));
        assert!(!is_portal_owner_lost("", ":1.5", ""));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn portal_request_private_bus_handles_response_codes_and_owner_disconnect() {
        use std::collections::HashMap;
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};
        use std::time::Duration;

        use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

        use super::linux::portal_request_on;

        struct DaemonGuard(Child);
        impl Drop for DaemonGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let mut child = match Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("failed to spawn private dbus-daemon: {error}"),
        };
        let stdout = child.stdout.take().unwrap();
        let mut address = String::new();
        BufReader::new(stdout).read_line(&mut address).unwrap();
        let address = address.trim().to_owned();
        let _daemon = DaemonGuard(child);

        #[derive(Clone)]
        struct FakePortal {
            runtime: tokio::runtime::Handle,
            drop_signal: tokio::sync::mpsc::UnboundedSender<()>,
        }

        #[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
        impl FakePortal {
            async fn open_file(
                &self,
                #[zbus(header)] header: zbus::message::Header<'_>,
                #[zbus(connection)] conn: &zbus::Connection,
                _parent_window: String,
                title: String,
                options: HashMap<String, OwnedValue>,
            ) -> OwnedObjectPath {
                let sender = header.sender().unwrap().as_str();
                let token = options
                    .get("handle_token")
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .unwrap_or_else(|| "token".to_owned());
                let path = request_object_path(sender, &token);
                let owned_path = OwnedObjectPath::try_from(path.as_str()).unwrap();

                match title.as_str() {
                    "ok" | "cancel" | "fail" => {
                        let code: u32 = match title.as_str() {
                            "ok" => 0,
                            "cancel" => 1,
                            _ => 2,
                        };
                        let conn = conn.clone();
                        let emit_path = path.clone();
                        self.runtime.spawn(async move {
                            let mut results: HashMap<&str, Value<'_>> = HashMap::new();
                            if code == 0 {
                                results.insert(
                                    "uris",
                                    Value::from(vec!["file:///tmp/picked%20file.txt"]),
                                );
                            }
                            let signal = zbus::Message::signal(
                                ObjectPath::try_from(emit_path.as_str()).unwrap(),
                                "org.freedesktop.portal.Request",
                                "Response",
                            )
                            .unwrap()
                            .build(&(code, results))
                            .unwrap();
                            let _ = conn.send(&signal).await;
                        });
                    }
                    "crash" => {
                        let drop_signal = self.drop_signal.clone();
                        // Let the OpenFile reply flush to the client so it enters
                        // await_portal_uris before the portal drops off the bus.
                        self.runtime.spawn(async move {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                            let _ = drop_signal.send(());
                        });
                    }
                    _ => {}
                }

                owned_path
            }
        }

        let (drop_tx, mut drop_rx) = tokio::sync::mpsc::unbounded_channel();
        let server = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .name("org.freedesktop.portal.Desktop")
            .unwrap()
            .serve_at(
                "/org/freedesktop/portal/desktop",
                FakePortal {
                    runtime: tokio::runtime::Handle::current(),
                    drop_signal: drop_tx,
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();

        let ok = portal_request_on(&client, "OpenFile", "", "ok", HashMap::new())
            .await
            .unwrap();
        assert_eq!(ok, vec![Path::new("/tmp/picked file.txt")]);

        let cancelled = portal_request_on(&client, "OpenFile", "", "cancel", HashMap::new())
            .await
            .unwrap();
        assert!(cancelled.is_empty());

        let failed = portal_request_on(&client, "OpenFile", "", "fail", HashMap::new()).await;
        assert!(failed.is_err());

        // Drop the portal server connection right after OpenFile returns its handle
        // without emitting Response; NameOwnerChanged must abort waiting promptly.
        let crash_task = tokio::spawn(async move {
            drop_rx.recv().await;
            drop(server);
        });
        let crashed = tokio::time::timeout(
            Duration::from_secs(2),
            portal_request_on(&client, "OpenFile", "", "crash", HashMap::new()),
        )
        .await
        .expect("portal disconnect must not hang waiting for Response");
        let err = crashed.expect_err("portal disconnect must return Err so GTK fallback runs");
        assert!(
            err.to_string().contains("disconnected before responding"),
            "expected NameOwnerChanged disconnect error, got: {err:#}"
        );
        crash_task.await.unwrap();
    }

    /// Regression test ensuring the shared `zbus` crate remains on its default
    /// `async-io` backend (no Tokio reactor required) so Linux tray
    /// initialization via `tray-icon`/`ksni` cannot panic at startup.
    #[cfg(target_os = "linux")]
    #[test]
    fn zbus_runs_without_tokio_reactor_for_ksni_tray_compatibility() {
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};

        struct DaemonGuard(Child);
        impl Drop for DaemonGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let mut child = match Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("failed to spawn private dbus-daemon: {error}"),
        };
        let stdout = child.stdout.take().unwrap();
        let mut address = String::new();
        BufReader::new(stdout).read_line(&mut address).unwrap();
        let address = address.trim().to_owned();
        let _daemon = DaemonGuard(child);

        // No Tokio runtime exists on this synchronous test thread; `zbus` must
        // complete connection setup purely on its `async-io` reactor.
        let conn = zbus::blocking::connection::Builder::address(address.as_str())
            .unwrap()
            .build()
            .expect("zbus must connect without a Tokio reactor");
        assert!(conn.unique_name().is_some());
    }

    #[test]
    fn fallback_dialog_size_clamps_oversized_and_small_parents() {
        // Large display (e.g., 1472x920) clamps to a comfortable modal size.
        assert_eq!(fallback_dialog_size(1472, 920), (960, 640));
        // Medium window keeps an 80px margin.
        assert_eq!(fallback_dialog_size(900, 620), (820, 540));
        // Very small window stays usable.
        assert_eq!(fallback_dialog_size(420, 400), (640, 440));
        // Unknown parent size falls back to sensible defaults.
        assert_eq!(fallback_dialog_size(0, 0), (860, 580));
    }
}
