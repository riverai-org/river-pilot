//! Web pages in the workspace pane. Each browser tab's page is a borderless
//! window of its own, a child of the app window that shows the tab, laid over the place the
//! window gives it in the pane, so it moves with the window and stays above
//! it. A page is anyone's code, so it gets none of the window's commands (no
//! capability names its window, or a remote origin, and `app.rs` refuses every
//! command a page's window sends), nor the scripts the window's plugins would
//! put into every web view (`WindowScripts`), it keeps its cookies and
//! storage apart from the window's, it loads only `http` and `https`, and it
//! is refused the microphone and the camera (`make`). The
//! window hears where a page is and what it is called through `PAGE_EVENT`,
//! and nothing else from it.
//!
//! Making a page takes a while, and the window may leave or close its tab
//! meanwhile. `Pages` holds what the window last asked of each tab, so a page
//! that has just been made is shown only if that is still wanted.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, PhysicalPosition, RunEvent, Runtime,
    Url, Webview, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window,
    ipc::Invoke,
    plugin::Plugin,
    webview::{NewWindowResponse, PageLoadEvent, PageLoadPayload, PermissionResponse},
};

const PAGE_EVENT: &str = "river-pilot-browser-page";
/// What the label of every page starts with.
const PAGE: &str = "browser-";
/// The pages' own cookie and storage jar, apart from the window's (macOS 14 and later).
#[cfg(test)]
const DATA_STORE: [u8; 16] = *b"river-pilot-web\0";
/// What a tab shows before it is given an address.
const BLANK: &str = "about:blank";

/// What changed in tab `id`'s page; a field that did not change is left out.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PageChange {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loading: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<Steps>,
}

/// Whether a page has one to go back and one to go forward to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Steps {
    back: bool,
    forward: bool,
}

/// Where a tab's page is now, and what it is called.
#[derive(Serialize)]
pub struct Seen {
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    /// None where the web view does not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<Steps>,
}

/// Where the window puts a page: logical pixels from the window's top left.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub struct Frame {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// What the window wants of a tab's page.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wanted {
    Shown(Frame),
    Hidden,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingUrl {
    /// Initial or updated URL from `browser_show`. Replaced by newer
    /// `browser_show` calls until superseded by an accepted `browser_navigate`.
    FromShow(Url),
    /// Authoritative URL accepted by a deferred `browser_navigate`; preserved
    /// across queued `browser_show` frame updates until the tab is closed.
    FromNavigate(Url),
}

impl PendingUrl {
    fn url(&self) -> &Url {
        match self {
            Self::FromShow(url) | Self::FromNavigate(url) => url,
        }
    }
}

struct Page {
    turn: u64,
    wanted: Wanted,
    /// Validated URL from the latest `browser_show` (or deferred
    /// `browser_navigate`) for this tab, kept so a tab whose initial creation
    /// was suppressed while the main window was hidden is created when the
    /// main window is shown again.
    requested_url: Option<PendingUrl>,
}

/// Every app window's browser tabs. Two windows may show the same thread, and so
/// the same tabs: each has a page of its own for one.
#[derive(Default)]
pub struct AllPages {
    windows: crate::windows::PerWindow<Pages>,
    data_dir: Mutex<Option<PathBuf>>,
    instance_id: Mutex<Option<String>>,
}

impl AllPages {
    /// Configures isolated browser storage for the windows' tabs (`Pages::configure`).
    pub fn configure(&self, data_dir: Option<PathBuf>, instance_id: Option<String>) {
        *self.data_dir.lock() = data_dir;
        *self.instance_id.lock() = instance_id;
    }

    fn of(&self, window: &str) -> Arc<Pages> {
        self.windows.of(window, || {
            let pages = Pages::default();
            pages.configure(
                self.data_dir.lock().clone(),
                self.instance_id.lock().clone(),
            );
            pages
        })
    }
}

/// The browser tabs of the app window labelled `window`.
fn pages_of(app: &AppHandle, window: &str) -> Arc<Pages> {
    app.state::<AllPages>().of(window)
}

/// What the window last asked of each browser tab. The window numbers what it asks (`turn`),
/// so asks that arrive out of order settle on the last one made. A closed tab's entry stays,
/// so a show heard late does not reopen its page; one asked after the close does, as when
/// history brings the tab back.
#[derive(Default)]
pub struct Pages {
    asked: Mutex<HashMap<String, Page>>,
    /// Each page's title as it last was, for a window that was not listening when it changed.
    titles: Mutex<HashMap<String, String>>,
    /// Each tab's last requested or loaded address, so Reload can retry after a failed initial
    /// provisional load leaves the webview with no current URL.
    urls: Mutex<HashMap<String, Url>>,
    /// Held while a page is brought to what the window wants of it, one tab at a time: an
    /// ask heard meanwhile is acted on after, never between the reading and the doing.
    settling: tokio::sync::Mutex<()>,
    /// Isolated WebView data directory (Linux WebKitGTK) when running in an
    /// isolated profile or renamed side-by-side instance.
    data_dir: Mutex<Option<PathBuf>>,
    /// Renamed side-by-side instance ID used to derive an isolated macOS
    /// `WKWebsiteDataStore` identifier for browser tabs.
    instance_id: Mutex<Option<String>>,
    /// Whether the app window is currently hidden (for example via Close `×`).
    /// While true, browser tab pages are kept hidden so no remote page floats
    /// without the app window.
    main_hidden: AtomicBool,
}

impl Pages {
    /// Configures isolated browser storage for this window. Default instances
    /// leave both unset so existing browser tabs keep their storage unchanged.
    pub fn configure(&self, data_dir: Option<PathBuf>, instance_id: Option<String>) {
        *self.data_dir.lock() = data_dir;
        *self.instance_id.lock() = instance_id;
    }

    /// 16-byte `WKWebsiteDataStore` identifier for embedded browser tabs:
    /// unchanged for the default app, isolated per renamed instance.
    pub fn data_store_identifier(&self) -> [u8; 16] {
        match self.instance_id.lock().as_deref() {
            Some(id) if !id.is_empty() => river_pilot_core::instance::browser_data_store_id(id),
            _ => river_pilot_core::flavor::current().browser_data_store_id,
        }
    }

    /// Isolated browser WebView directory on Linux, if configured.
    pub fn data_directory(&self) -> Option<PathBuf> {
        self.data_dir.lock().clone()
    }
    /// Records that the window wants `wanted` of tab `id` as of `turn`, unless it has asked
    /// something later.
    fn want(&self, id: &str, turn: u64, wanted: Wanted) {
        let mut asked = self.asked.lock();
        let page = asked.entry(id.to_owned()).or_insert(Page {
            turn,
            wanted,
            requested_url: None,
        });
        if turn >= page.turn {
            page.turn = turn;
            page.wanted = wanted;
            if wanted == Wanted::Closed {
                page.requested_url = None;
            }
        }
    }

    /// Records that the window wants tab `id` shown at `frame` with validated
    /// `url` as of `turn`, unless it has asked something later. Updates a
    /// `FromShow` URL on newer turns, while preserving an accepted deferred
    /// `FromNavigate` URL across queued frame updates until the tab is closed.
    fn want_shown(&self, id: &str, turn: u64, frame: Frame, url: Url) {
        let mut asked = self.asked.lock();
        let page = asked.entry(id.to_owned()).or_insert_with(|| Page {
            turn,
            wanted: Wanted::Shown(frame),
            requested_url: Some(PendingUrl::FromShow(url.clone())),
        });
        if turn >= page.turn {
            page.turn = turn;
            page.wanted = Wanted::Shown(frame);
            if !matches!(page.requested_url, Some(PendingUrl::FromNavigate(_))) {
                page.requested_url = Some(PendingUrl::FromShow(url));
            }
        }
    }

    /// Updates the pending URL for a tab whose page has not been created yet
    /// (whether the main window is still hidden or has just reopened ahead of
    /// the restore task). Returns `false` if the tab is not currently wanted on
    /// screen.
    fn update_pending_url(&self, id: &str, url: Url) -> bool {
        let mut asked = self.asked.lock();
        let Some(page) = asked.get_mut(id) else {
            return false;
        };
        if !matches!(page.wanted, Wanted::Shown(_)) {
            return false;
        }
        page.requested_url = Some(PendingUrl::FromNavigate(url));
        true
    }

    /// The authoritative URL for creating tab `id`'s page if it has none yet.
    fn requested_url(&self, id: &str) -> Option<Url> {
        self.asked
            .lock()
            .get(id)
            .and_then(|page| page.requested_url.as_ref().map(|u| u.url().clone()))
    }

    /// Whether tab `id` is wanted on screen and has a URL ready for page creation.
    fn has_pending_creation(&self, id: &str) -> bool {
        self.asked.lock().get(id).is_some_and(|page| {
            matches!(page.wanted, Wanted::Shown(_)) && page.requested_url.is_some()
        })
    }

    /// What the window wants of tab `id` now.
    fn wanted(&self, id: &str) -> Option<Wanted> {
        self.asked.lock().get(id).map(|page| page.wanted)
    }

    /// What tab `id`'s page should do right now: while the main window is
    /// hidden, no page is shown on screen so a browser tab never floats on its
    /// own without the app window.
    fn effective_wanted(&self, id: &str) -> Option<Wanted> {
        match self.wanted(id)? {
            Wanted::Shown(_) if self.main_hidden.load(Ordering::Acquire) => Some(Wanted::Hidden),
            wanted => Some(wanted),
        }
    }

    /// Tabs whose last window request is `Wanted::Shown(_)`.
    fn tabs_to_restore(&self) -> Vec<String> {
        self.asked
            .lock()
            .iter()
            .filter_map(|(id, page)| match page.wanted {
                Wanted::Shown(_) => Some(id.clone()),
                Wanted::Hidden | Wanted::Closed => None,
            })
            .collect()
    }

    fn remember_url(&self, id: &str, url: Url) {
        if url.as_str() != BLANK {
            self.urls.lock().insert(id.to_owned(), url);
        }
    }

    fn last_url(&self, id: &str) -> Option<Url> {
        self.urls.lock().get(id).cloned()
    }

    fn forget_if_closed(&self, id: &str) {
        let asked = self.asked.lock();
        if asked
            .get(id)
            .is_some_and(|page| page.wanted == Wanted::Closed)
        {
            self.titles.lock().remove(id);
            self.urls.lock().remove(id);
        }
    }
}

/// Platform operations on browser tab page windows, abstracted only so async
/// settle/restore/navigate/step ordering can be tested deterministically.
trait PageOps {
    fn has_page(&self, id: &str) -> Result<bool, String>;
    async fn create(&self, id: &str, url: Url) -> Result<(), String>;
    fn place_and_show(&self, id: &str, frame: Frame) -> Result<(), String>;
    fn hide(&self, id: &str) -> Result<(), String>;
    fn destroy(&self, id: &str) -> Result<(), String>;
    fn navigate(&self, id: &str, url: Url) -> Result<(), String>;
    async fn reload(&self, id: &str, fallback: Option<Url>) -> Result<(), String>;
    /// Goes `steps` through the page's history; whether it had a page there.
    async fn go(&self, id: &str, steps: i32) -> Result<bool, String>;
}

/// The pages of the app window labelled `.1`.
struct TauriPageOps<'a>(&'a AppHandle, &'a str);

impl PageOps for TauriPageOps<'_> {
    fn has_page(&self, id: &str) -> Result<bool, String> {
        Ok(tab(self.0, self.1, id)?.is_some())
    }

    async fn create(&self, id: &str, url: Url) -> Result<(), String> {
        let _ = make(self.0, self.1, id, url).await?;
        Ok(())
    }

    fn place_and_show(&self, id: &str, frame: Frame) -> Result<(), String> {
        let Some(page) = tab(self.0, self.1, id)? else {
            return Err("that browser tab has no page".to_owned());
        };
        place(self.0, self.1, &page, frame)?;
        show(self.0, self.1, &page)
    }

    fn hide(&self, id: &str) -> Result<(), String> {
        let Some(page) = tab(self.0, self.1, id)? else {
            return Ok(());
        };
        page.hide().map_err(|error| error.to_string())
    }

    fn destroy(&self, id: &str) -> Result<(), String> {
        let Some(page) = tab(self.0, self.1, id)? else {
            return Ok(());
        };
        page.destroy().map_err(|error| error.to_string())
    }

    fn navigate(&self, id: &str, url: Url) -> Result<(), String> {
        let webview =
            tab(self.0, self.1, id)?.ok_or_else(|| "that browser tab has no page".to_owned())?;
        webview.navigate(url).map_err(|error| error.to_string())
    }

    async fn reload(&self, id: &str, fallback: Option<Url>) -> Result<(), String> {
        let webview =
            tab(self.0, self.1, id)?.ok_or_else(|| "that browser tab has no page".to_owned())?;
        // When an initial provisional load fails, WKWebView.URL stays nil and
        // `reload()` is a no-op; retry the last requested address instead.
        if current_url(&webview).await.is_none()
            && let Some(url) = fallback
        {
            return webview.navigate(url).map_err(|error| error.to_string());
        }
        webview.reload().map_err(|error| error.to_string())
    }

    async fn go(&self, id: &str, steps: i32) -> Result<bool, String> {
        let webview =
            tab(self.0, self.1, id)?.ok_or_else(|| "that browser tab has no page".to_owned())?;
        #[cfg(target_os = "macos")]
        {
            Ok(macos::step(&webview, steps).await)
        }
        // The window offers no browser tabs here, so nothing asks whether there was a page.
        #[cfg(not(target_os = "macos"))]
        {
            webview
                .eval(format!("history.go({steps})"))
                .map_err(|error| error.to_string())?;
            Ok(true)
        }
    }
}

/// Brings tab `id`'s page to what the window wants of it now, making it at its
/// authoritative requested URL if it is wanted on screen and has no page yet.
/// Every ask ends here, in turn, so the page is left as the last ask has it
/// however long a page took to make.
async fn settle(app: &AppHandle, window: &str, pages: &Pages, id: &str) -> Result<(), String> {
    let _settling = pages.settling.lock().await;
    settle_locked(&TauriPageOps(app, window), pages, id).await
}

/// Inner `settle` called with `pages.settling` already held.
async fn settle_locked(ops: &impl PageOps, pages: &Pages, id: &str) -> Result<(), String> {
    let has_page = ops.has_page(id)?;
    match (
        pages.effective_wanted(id),
        has_page,
        pages.requested_url(id),
    ) {
        (Some(Wanted::Shown(frame)), true, _) => ops.place_and_show(id, frame),
        (Some(Wanted::Shown(_)), false, Some(url)) => {
            ops.create(id, url).await?;
            // Making a page takes a while, and the window may have asked again meanwhile:
            // what it wants now decides, not what it wanted when the making began.
            match pages.effective_wanted(id) {
                Some(Wanted::Shown(frame)) => ops.place_and_show(id, frame),
                Some(Wanted::Closed) => {
                    pages.forget_if_closed(id);
                    ops.destroy(id)
                }
                Some(Wanted::Hidden) | None => ops.hide(id),
            }
        }
        (Some(Wanted::Hidden), true, _) => ops.hide(id),
        (Some(Wanted::Closed), true, _) => {
            pages.forget_if_closed(id);
            ops.destroy(id)
        }
        (Some(Wanted::Closed), false, _) => {
            pages.forget_if_closed(id);
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn show_with(
    ops: &impl PageOps,
    pages: &Pages,
    id: &str,
    turn: u64,
    url: &str,
    frame: Frame,
) -> Result<(), String> {
    let url = page(url)?;
    pages.want_shown(id, turn, frame, url);
    let _settling = pages.settling.lock().await;
    settle_locked(ops, pages, id).await
}

async fn navigate_locked(
    ops: &impl PageOps,
    pages: &Pages,
    id: &str,
    url: Url,
) -> Result<(), String> {
    if ops.has_page(id)? {
        pages.remember_url(id, url.clone());
        return ops.navigate(id, url);
    }
    if pages.update_pending_url(id, url.clone()) {
        pages.remember_url(id, url);
        if !pages.main_hidden.load(Ordering::Acquire) {
            return settle_locked(ops, pages, id).await;
        }
        return Ok(());
    }
    Err("that browser tab has no page".to_owned())
}

async fn step_locked(
    ops: &impl PageOps,
    pages: &Pages,
    id: &str,
    steps: i32,
) -> Result<bool, String> {
    if !ops.has_page(id)? {
        if pages.has_pending_creation(id) {
            if !pages.main_hidden.load(Ordering::Acquire) {
                settle_locked(ops, pages, id).await?;
                if steps == 0 {
                    return Ok(true);
                }
            } else if steps == 0 {
                return Ok(true);
            } else {
                return Err("that browser tab has no page".to_owned());
            }
        } else {
            return Err("that browser tab has no page".to_owned());
        }
    }
    if steps == 0 {
        ops.reload(id, pages.last_url(id)).await?;
        Ok(true)
    } else {
        ops.go(id, steps).await
    }
}

/// The webview label of tab `id` in the app window labelled `window`: `browser-<id>` in the
/// first, and `browser-<window>:<id>` in any other, which `owner` reads back. The id is the window's, so it is held to what a label allows.
fn label(window: &str, id: &str) -> Result<String, String> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err(format!("{id:?} is not a browser tab id"));
    }
    Ok(if window == crate::windows::MAIN {
        format!("{PAGE}{id}")
    } else {
        format!("{PAGE}{window}:{id}")
    })
}

/// A page a tab may load: `http` or `https`, or the blank page.
fn page(url: &str) -> Result<Url, String> {
    let parsed = Url::parse(url).map_err(|error| format!("{url:?} is not an address: {error}"))?;
    if allowed(&parsed) {
        Ok(parsed)
    } else {
        Err(format!(
            "a browser tab opens http and https pages, not {}",
            parsed.scheme()
        ))
    }
}

fn allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") || url.as_str() == BLANK
}

/// Whether the window labelled `label` is a browser tab's page.
pub fn is_page(label: &str) -> bool {
    label.starts_with(PAGE)
}

/// The app window that `label` is, or whose browser tab's page it is.
pub fn owner(label: &str) -> &str {
    match label.strip_prefix(PAGE) {
        Some(tab) => tab
            .split_once(':')
            .map_or(crate::windows::MAIN, |(window, _)| window),
        None => label,
    }
}

/// Keeps browser tab page windows aligned with the visibility of their app
/// window, the one labelled `window`.
///
/// When that window hides (for example on Close `×`), every browser page
/// window over it is hidden immediately so no remote web page remains on
/// screen without the app chrome. When it is shown again, any tab still
/// wanted on screen is placed and re-shown.
pub fn set_hidden(app: &AppHandle, window: &str, hidden: bool) {
    if app.try_state::<AllPages>().is_none() {
        return;
    }
    let pages = pages_of(app, window);
    let changed = pages.main_hidden.swap(hidden, Ordering::AcqRel) != hidden;
    if hidden {
        hide_pages(app, window);
    }
    if !changed && !hidden {
        return;
    }
    let app = app.clone();
    let window = window.to_owned();
    tauri::async_runtime::spawn(async move {
        let _settling = pages.settling.lock().await;
        if pages.main_hidden.load(Ordering::Acquire) {
            hide_pages(&app, &window);
        } else {
            let ops = TauriPageOps(&app, &window);
            for id in pages.tabs_to_restore() {
                if pages.main_hidden.load(Ordering::Acquire) {
                    break;
                }
                if let Err(error) = settle_locked(&ops, &pages, &id).await {
                    tracing::error!(%error, id, "restoring browser page window");
                }
            }
        }
    });
}

/// The browser pages over the app window labelled `window`.
fn pages_over(app: &AppHandle, window: &str) -> Vec<WebviewWindow> {
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| is_page(label) && owner(label) == window)
        .map(|(_, page)| page)
        .collect()
}

fn hide_pages(app: &AppHandle, window: &str) {
    for page in pages_over(app, window) {
        if let Err(error) = page.hide() {
            tracing::error!(%error, label = page.label(), "hiding browser page window");
        }
    }
}

/// Closes every browser page of the app window labelled `window`, which ends.
/// A page still being made finds its window gone, or ends with it.
pub fn forget_window(app: &AppHandle, window: &str) {
    if let Some(all) = app.try_state::<AllPages>() {
        all.windows.remove(window);
    }
    for page in pages_over(app, window) {
        if let Err(error) = page.destroy() {
            tracing::error!(%error, label = page.label(), "closing browser page window");
        }
    }
}

fn tab(app: &AppHandle, window: &str, id: &str) -> Result<Option<WebviewWindow>, String> {
    Ok(app.get_webview_window(&label(window, id)?))
}

/// The app window labelled `window`, which its tabs' pages lie over.
fn parent(app: &AppHandle, window: &str) -> Result<WebviewWindow, String> {
    app.get_webview_window(window)
        .ok_or_else(|| "the window is closed".to_owned())
}

fn tell(app: &AppHandle, window: &str, change: PageChange) {
    if let Err(error) = app.emit_to(window, PAGE_EVENT, change) {
        tracing::error!(%error, "telling the window about a browser tab's page");
    }
}

/// Where a page over `frame` of a window goes, and how large it is: the window's content starts
/// at `origin` on a display of `scale`. In points, as macOS lays windows out, kept to that
/// display's whole pixels. Pixels would be read at the scale of the display the page was last
/// on, which is not the window's once the window has moved to another.
fn placement(
    origin: PhysicalPosition<i32>,
    scale: f64,
    frame: Frame,
) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let pixels = |length: f64| (length * scale).round();
    (
        LogicalPosition::new(
            (f64::from(origin.x) + pixels(frame.x)) / scale,
            (f64::from(origin.y) + pixels(frame.y)) / scale,
        ),
        LogicalSize::new(
            pixels(frame.width).max(1.0) / scale,
            pixels(frame.height).max(1.0) / scale,
        ),
    )
}

/// Lays `page` over `frame` of the main window.
fn place(app: &AppHandle, window: &str, page: &WebviewWindow, frame: Frame) -> Result<(), String> {
    let main = parent(app, window)?;
    let scale = main.scale_factor().map_err(|error| error.to_string())?;
    let origin = main.inner_position().map_err(|error| error.to_string())?;
    let (position, size) = placement(origin, scale, frame);
    page.set_size(size)
        .and_then(|()| page.set_position(position))
        .map_err(|error| error.to_string())
}

/// Puts `page` on screen above the main window. A window taken off screen stops being its
/// parent's child on macOS, so showing it makes it one again; that also brings it forward
/// without taking the keyboard.
fn show(app: &AppHandle, window: &str, page: &WebviewWindow) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use objc2::{msg_send, runtime::AnyObject};
        let parent = parent(app, window)?
            .ns_window()
            .map_err(|error| error.to_string())? as usize;
        let child = page.ns_window().map_err(|error| error.to_string())? as usize;
        page.run_on_main_thread(move || {
            // SAFETY: both are live NSWindows of this app, used on the main thread; 1 is
            // NSWindowAbove.
            unsafe {
                let parent = parent as *mut AnyObject;
                let child = child as *mut AnyObject;
                let _: () = msg_send![parent, addChildWindow: child, ordered: 1isize];
            }
        })
        .map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, window);
        page.show().map_err(|error| error.to_string())
    }
}

/// Reads `page`'s active URL without calling `WebviewWindow::url()`, which panics in
/// `wry`/`tauri-runtime-wry` when a webview has no active URL yet (for example on macOS
/// when `WKWebView.URL == nil` after a failed initial provisional load, or on Linux when
/// `WebKitWebView::uri()` returns `None`).
async fn current_url(page: &WebviewWindow) -> Option<Url> {
    #[cfg(target_os = "macos")]
    {
        macos::url(page).await
    }
    #[cfg(target_os = "linux")]
    {
        use webkit2gtk::WebViewExt;
        let (send, receive) = tokio::sync::oneshot::channel();
        page.with_webview(move |webview| {
            let current = webview
                .inner()
                .uri()
                .and_then(|uri| Url::parse(uri.as_str()).ok());
            drop(send.send(current));
        })
        .ok()?;
        receive.await.ok().flatten()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        page.url().ok()
    }
}

/// Which ways `page` can step through its history, on macOS, the one platform the window offers
/// browser tabs on; elsewhere no one says.
async fn steps_of(page: &WebviewWindow) -> Option<Steps> {
    #[cfg(target_os = "macos")]
    {
        macos::steps(page).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::future::ready(page).await;
        None
    }
}

/// Shows tab `id`'s page in `frame`, opening it at `url` if the tab has no page yet. A page
/// that takes a while to make is shown only if the window still wants it shown by then.
#[tauri::command]
pub async fn browser_show(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
    turn: u64,
    url: String,
    frame: Frame,
) -> Result<Option<Seen>, String> {
    let window = window.label();
    let pages = pages_of(&app, window);
    show_with(&TauriPageOps(&app, window), &pages, &id, turn, &url, frame).await?;
    // The page may have gone elsewhere while its tab was out of the window, where no one
    // heard: the window is told where the page is now.
    let seen = match tab(&app, window, &id)? {
        Some(page) => match current_url(&page).await {
            Some(url) => {
                let steps = steps_of(&page).await;
                Some(Seen {
                    url: url.to_string(),
                    title: pages.titles.lock().get(&id).cloned(),
                    steps,
                })
            }
            None => None,
        },
        None => None,
    };
    Ok(seen)
}

/// Makes tab `id`'s page at `url`, off screen.
async fn make(app: &AppHandle, window: &str, id: &str, url: Url) -> Result<WebviewWindow, String> {
    let id = id.to_owned();
    let events = app.clone();
    let titles = app.clone();
    let opener = app.clone();
    let page_id = id.clone();
    let title_id = id.clone();
    let tab_label = label(window, &id)?;
    let opened_label = tab_label.clone();
    let opened_id = id.clone();
    let parent = parent(app, window)?;
    let pages = pages_of(app, window);
    let (opened_pages, loaded_pages, titled_pages) = (pages.clone(), pages.clone(), pages.clone());
    let (loaded_in, titled_in) = (window.to_owned(), window.to_owned());
    pages.remember_url(&id, url.clone());
    let store_id = pages.data_store_identifier();
    let data_dir = pages.data_directory();
    let mut builder = WebviewWindowBuilder::new(app, tab_label, WebviewUrl::External(url))
        .parent(&parent)
        .map_err(|error| error.to_string())?
        .decorations(false)
        .resizable(false)
        .shadow(false)
        .skip_taskbar(true)
        .focused(false)
        .visible(false)
        // A web view with no answer of its app's grants a page's request to
        // capture audio or video, and macOS gives the microphone to River Pilot
        // as a whole: the page would hear it with nothing asked. River Pilot
        // has no way yet for the user to say yes to one site, so every request
        // the web view puts to the app is refused; on macOS those are the ones
        // for the microphone and the camera. The main window has its own web
        // view and is not affected.
        .on_permission_request(|_page, _kind| PermissionResponse::Deny)
        .on_navigation(allowed)
        // A link that asks for a window of its own opens in its tab instead.
        .on_new_window(move |url, _features| {
            if allowed(&url)
                && let Some(page) = opener.get_webview_window(&opened_label)
            {
                opened_pages.remember_url(&opened_id, url.clone());
                if let Err(error) = page.navigate(url) {
                    tracing::error!(%error, "opening a browser tab's link in the tab");
                }
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_page, payload| {
            loaded_pages.remember_url(&page_id, payload.url().clone());
            tell(
                &events,
                &loaded_in,
                PageChange {
                    id: page_id.clone(),
                    url: Some(payload.url().to_string()),
                    title: None,
                    loading: Some(matches!(payload.event(), PageLoadEvent::Started)),
                    steps: None,
                },
            );
        })
        .on_document_title_changed(move |_page, title| {
            titled_pages
                .titles
                .lock()
                .insert(title_id.clone(), title.clone());
            tell(
                &titles,
                &titled_in,
                PageChange {
                    id: title_id.clone(),
                    url: None,
                    title: Some(title),
                    loading: None,
                    steps: None,
                },
            );
        });
    if let Some(dir) = data_dir {
        builder = builder.data_directory(dir);
    }
    #[cfg(target_os = "macos")]
    let builder =
        builder.with_webview_configuration(macos::configuration(app, store_id).await?.into_inner());
    #[cfg(not(target_os = "macos"))]
    let builder = builder.data_store_identifier(store_id);
    let page = builder.build().map_err(|error| error.to_string())?;
    #[cfg(target_os = "macos")]
    {
        let app = app.clone();
        let window = window.to_owned();
        let followed = macos::follow_history(&page, move |steps| {
            tell(
                &app,
                &window,
                PageChange {
                    id: id.clone(),
                    url: None,
                    title: None,
                    loading: None,
                    steps: Some(steps),
                },
            );
        });
        if let Err(error) = followed {
            tracing::error!(%error, "following a browser tab's history");
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    if let Err(error) = crate::frame_keys::forward_browser(&page) {
        tracing::error!(
            error = %format!("{error:#}"),
            "tab shortcuts pressed in a browser tab go unheard"
        );
    }
    #[cfg(target_os = "linux")]
    if let Err(error) = crate::file_dialog::install_linux_file_chooser(&page) {
        tracing::error!(
            error = %format!("{error:#}"),
            "Linux portal file chooser unavailable for browser tab"
        );
    }
    #[cfg(target_os = "macos")]
    if let Err(error) = crate::startup::suppress_writing_tools_affordance(&page) {
        tracing::error!(
            error = %format!("{error:#}"),
            "macOS Writing Tools affordance suppression unavailable for browser tab"
        );
    }
    Ok(page)
}

/// A picture of tab `id`'s page as it looks now, as a JPEG `data:` address, for the window to
/// show in the page's place while a menu or dialog of its own lies over the pane. `None` where
/// there is no page, or no way to picture one.
#[tauri::command]
pub async fn browser_snapshot(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
) -> Result<Option<String>, String> {
    let Some(page) = tab(&app, window.label(), &id)? else {
        return Ok(None);
    };
    #[cfg(target_os = "macos")]
    {
        use base64::Engine;
        let (send, receive) = tokio::sync::oneshot::channel();
        macos::snapshot(&page, send)?;
        let jpeg = receive.await.map_err(|error| error.to_string())?;
        Ok(jpeg.map(|bytes| {
            format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )
        }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        drop(page);
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use macos::{wkwebview_url, wkwebview_url_from_ptr};

#[cfg(target_os = "macos")]
mod macos {
    use std::{cell::RefCell, collections::HashMap, ffi::c_void};

    use block2::RcBlock;
    use objc2::{
        DefinedClass, MainThreadOnly, class, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject},
    };
    use objc2_foundation::{
        NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration, NSObjectProtocol,
        NSString, ns_string,
    };
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration};
    use parking_lot::Mutex;
    use tauri::{AppHandle, Url, WebviewWindow};
    use tokio::sync::oneshot::Sender;
    use uuid::Uuid;

    /// Reads the active URL of a live `WKWebView` on the main thread, returning `None`
    /// when `WKWebView.URL` is `nil`, has no `absoluteString`, or is not a valid URL.
    ///
    /// Unlike `WebviewWindow::url` (which calls `wry::wkwebview::url_from_webview` and
    /// panics on `webview.URL().unwrap()`), this never panics after a failed initial
    /// provisional load.
    pub fn wkwebview_url(webview: &WKWebView) -> Option<Url> {
        // SAFETY: `webview` is a live `WKWebView` accessed on the main thread
        // (`WKWebView` is `MainThreadOnly`). `URL` and `absoluteString` are public
        // APIs returning nullable Objective-C objects.
        let url = unsafe { webview.URL() }?;
        let text = url.absoluteString()?.to_string();
        Url::parse(&text).ok()
    }

    /// Reads the active URL from a raw `WKWebView` pointer on the main thread,
    /// returning `None` for a null pointer or a webview whose `URL` is `nil`.
    ///
    /// # Safety
    /// When non-null, `webview` must point to a live `WKWebView` (or subclass)
    /// accessed on the main thread.
    pub unsafe fn wkwebview_url_from_ptr(webview: *mut c_void) -> Option<Url> {
        // SAFETY: Checked non-null by `as_ref()`; caller upholds liveness and
        // main-thread affinity.
        let view = unsafe { webview.cast::<WKWebView>().as_ref() }?;
        wkwebview_url(view)
    }

    /// Reads `page`'s active URL on the main thread via `with_webview`.
    pub async fn url(page: &WebviewWindow) -> Option<Url> {
        let (send, receive) = tokio::sync::oneshot::channel();
        page.with_webview(move |webview| {
            // SAFETY: `inner()` is the page's live `WKWebView` (or null) and
            // `with_webview` runs this closure on the main thread that owns it.
            let current = unsafe { wkwebview_url_from_ptr(webview.inner()) };
            drop(send.send(current));
        })
        .ok()?;
        receive.await.ok().flatten()
    }

    /// Which ways `page` can step through its history now.
    pub async fn steps(page: &WebviewWindow) -> Option<super::Steps> {
        let (send, receive) = tokio::sync::oneshot::channel();
        page.with_webview(move |webview| {
            // SAFETY: `inner()` is the page's live `WKWebView` (or null) and `with_webview` runs
            // this closure on the main thread that owns it.
            let view = unsafe { webview.inner().cast::<WKWebView>().as_ref() };
            let _ = send.send(view.map(steps_now));
        })
        .ok()?;
        receive.await.ok().flatten()
    }

    /// Goes a page back or forward in `page`'s history; whether it had one there. Asked and gone
    /// at once, so the answer is about the step itself.
    pub async fn step(page: &WebviewWindow, steps: i32) -> bool {
        let (send, receive) = tokio::sync::oneshot::channel();
        let asked = page.with_webview(move |webview| {
            // SAFETY: `inner()` is the page's live `WKWebView` (or null) and `with_webview` runs
            // this closure on the main thread that owns it.
            let view = unsafe { webview.inner().cast::<WKWebView>().as_ref() };
            let went = view.is_some_and(|view| {
                // SAFETY: public methods of a live `WKWebView`, called on the main thread. Each
                // answers nil where there is no page to go to.
                unsafe {
                    if steps < 0 {
                        view.goBack().is_some()
                    } else {
                        view.goForward().is_some()
                    }
                }
            });
            let _ = send.send(went);
        });
        asked.is_ok() && receive.await.unwrap_or(false)
    }

    fn steps_now(view: &WKWebView) -> super::Steps {
        // SAFETY: public properties of a live `WKWebView`, read on the main thread.
        unsafe {
            super::Steps {
                back: view.canGoBack(),
                forward: view.canGoForward(),
            }
        }
    }

    /// The key paths that say which ways a page can step; WebKit documents both as observable.
    fn history_paths() -> [&'static NSString; 2] {
        [ns_string!("canGoBack"), ns_string!("canGoForward")]
    }

    struct HistoryIvars {
        view: Retained<WKWebView>,
        changed: Box<dyn Fn(super::Steps)>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements. `Drop` only ends the observation the
        // object itself began.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RiverPilotPageHistory"]
        #[ivars = HistoryIvars]
        struct PageHistory;

        impl PageHistory {
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn observe(
                &self,
                _path: *mut AnyObject,
                _object: *mut AnyObject,
                _change: *mut AnyObject,
                _context: *mut c_void,
            ) {
                let HistoryIvars { view, changed } = self.ivars();
                changed(steps_now(view));
            }
        }

        // SAFETY: NSObjectProtocol has no safety requirements.
        unsafe impl NSObjectProtocol for PageHistory {}
    );

    impl PageHistory {
        fn follow(view: Retained<WKWebView>, changed: Box<dyn Fn(super::Steps)>) -> Retained<Self> {
            let this = Self::alloc(view.mtm()).set_ivars(HistoryIvars { view, changed });
            // SAFETY: NSObject's `init`.
            let this: Retained<Self> = unsafe { msg_send![super(this), init] };
            for path in history_paths() {
                // SAFETY: the observer answers `observeValueForKeyPath:…`, uses no context, and
                // stops observing before it goes (`Drop`).
                unsafe {
                    this.ivars().view.addObserver_forKeyPath_options_context(
                        &this,
                        path,
                        NSKeyValueObservingOptions::New,
                        std::ptr::null_mut(),
                    );
                }
            }
            this
        }
    }

    impl Drop for PageHistory {
        fn drop(&mut self) {
            for path in history_paths() {
                // SAFETY: `follow` added this observer for each path.
                unsafe { self.ivars().view.removeObserver_forKeyPath(self, path) };
            }
        }
    }

    thread_local! {
        /// The history each open page's window follows, by the window's label. On the main
        /// thread, where its web view lives.
        static FOLLOWED: RefCell<HashMap<String, Retained<PageHistory>>> = RefCell::default();
    }

    /// Tells `changed` each time the ways `page` can step change, until its window closes, and
    /// lets a two-finger swipe step it, as in Safari, where the system setting allows that.
    pub fn follow_history(
        page: &WebviewWindow,
        changed: impl Fn(super::Steps) + Send + 'static,
    ) -> Result<(), String> {
        let label = page.label().to_owned();
        let closed = label.clone();
        page.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                let last = FOLLOWED.with_borrow_mut(|followed| followed.remove(&closed));
                drop(last);
            }
        });
        page.with_webview(move |webview| {
            // SAFETY: `inner()` is the page's live `WKWebView` (or null), on the main thread.
            let Some(view) = (unsafe { Retained::retain(webview.inner().cast::<WKWebView>()) })
            else {
                return;
            };
            // SAFETY: a public property of a live `WKWebView`, set on the main thread.
            unsafe { view.setAllowsBackForwardNavigationGestures(true) };
            let history = PageHistory::follow(view, Box::new(changed));
            FOLLOWED.with_borrow_mut(|followed| followed.insert(label, history));
        })
        .map_err(|error| error.to_string())
    }

    pub struct MainThreadConfig(Retained<WKWebViewConfiguration>);

    // SAFETY: Constructed on the main thread and handed straight to Tauri's
    // `WebviewWindowBuilder::with_webview_configuration`, which stores it in
    // `WebviewAttributes` (already `Send`) and passes it back to the main
    // thread for `WKWebView` creation.
    unsafe impl Send for MainThreadConfig {}

    impl MainThreadConfig {
        pub fn into_inner(self) -> Retained<WKWebViewConfiguration> {
            self.0
        }
    }

    /// Builds a browser tab's `WKWebViewConfiguration` on the main thread with
    /// `store_id` as its isolated website data store and Writing Tools disabled.
    pub async fn configuration(
        app: &AppHandle,
        store_id: [u8; 16],
    ) -> Result<MainThreadConfig, String> {
        let (send, receive) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || {
            let result = crate::startup::webview_configuration(Some(Uuid::from_bytes(store_id)))
                .map(MainThreadConfig)
                .map_err(|error| format!("{error:#}"));
            drop(send.send(result));
        })
        .map_err(|error| error.to_string())?;
        receive.await.map_err(|error| error.to_string())?
    }

    /// Asks `page`'s WKWebView for a picture of itself and sends it on as JPEG bytes.
    pub fn snapshot(page: &WebviewWindow, send: Sender<Option<Vec<u8>>>) -> Result<(), String> {
        page.with_webview(move |webview| {
            // WebKit calls the handler once; the lock is what lets a `Fn` block give the sender away.
            let send = Mutex::new(Some(send));
            let done = RcBlock::new(move |image: *mut AnyObject, _error: *mut AnyObject| {
                // SAFETY: WebKit hands the handler a live NSImage, or nil with an error.
                let bytes = unsafe { jpeg(image) };
                if let Some(send) = send.lock().take() {
                    drop(send.send(bytes));
                }
            });
            // SAFETY: `inner` is the page's live WKWebView and `with_webview` runs this on the
            // main thread that owns it. `takeSnapshotWithConfiguration:completionHandler:` is
            // public API; a nil configuration pictures the visible page.
            unsafe {
                let view: &AnyObject = &*webview.inner().cast::<AnyObject>();
                let _: () = msg_send![
                    view,
                    takeSnapshotWithConfiguration: std::ptr::null::<AnyObject>(),
                    completionHandler: &*done
                ];
            }
        })
        .map_err(|error| error.to_string())
    }

    /// `image` (an NSImage, or nil) as JPEG bytes.
    ///
    /// # Safety
    /// `image` is nil or a live NSImage, on the main thread.
    unsafe fn jpeg(image: *mut AnyObject) -> Option<Vec<u8>> {
        if image.is_null() {
            return None;
        }
        // SAFETY: public AppKit API on live objects; 3 is NSBitmapImageFileTypeJPEG. Each result
        // is checked for nil before it is used, and the bytes are copied before `data` is freed.
        unsafe {
            let tiff: *mut AnyObject = msg_send![image, TIFFRepresentation];
            if tiff.is_null() {
                return None;
            }
            let bitmap: *mut AnyObject =
                msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff];
            if bitmap.is_null() {
                return None;
            }
            let properties: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
            let data: *mut AnyObject =
                msg_send![bitmap, representationUsingType: 3usize, properties: properties];
            if data.is_null() {
                return None;
            }
            let length: usize = msg_send![data, length];
            let bytes: *const u8 = msg_send![data, bytes];
            (!bytes.is_null()).then(|| std::slice::from_raw_parts(bytes, length).to_vec())
        }
    }
}

/// Takes tab `id`'s page off the window; the page stays loaded.
#[tauri::command]
pub async fn browser_hide(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
    turn: u64,
) -> Result<(), String> {
    let pages = pages_of(&app, window.label());
    pages.want(&id, turn, Wanted::Hidden);
    settle(&app, window.label(), &pages, &id).await
}

/// Sends tab `id` to `url`.
#[tauri::command]
pub async fn browser_navigate(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
    url: String,
) -> Result<(), String> {
    let url = page(&url)?;
    let pages = pages_of(&app, window.label());
    let _settling = pages.settling.lock().await;
    navigate_locked(&TauriPageOps(&app, window.label()), &pages, &id, url).await
}

/// Moves tab `id` through its history: back for a negative `steps`, forward for a positive, and
/// a reload for none. Answers whether there was a page to go to.
#[tauri::command]
pub async fn browser_step(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
    steps: i32,
) -> Result<bool, String> {
    let pages = pages_of(&app, window.label());
    let _settling = pages.settling.lock().await;
    step_locked(&TauriPageOps(&app, window.label()), &pages, &id, steps).await
}

/// Closes tab `id`'s page. A page still being made is closed as soon as it is.
#[tauri::command]
pub async fn browser_close(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
    turn: u64,
) -> Result<(), String> {
    let pages = pages_of(&app, window.label());
    pages.want(&id, turn, Wanted::Closed);
    settle(&app, window.label(), &pages, &id).await
}

/// Opens `url` in the default browser instead of a browser tab, where the user chose it
/// (`web-links.toml`).
#[tauri::command]
pub async fn browser_open_external(url: String) -> Result<(), String> {
    open_external(&url, |url| {
        tauri_plugin_opener::open_url(url, None::<&str>).map_err(|error| error.to_string())
    })
}

/// Hands `url` to `open` only where `validate_open_url` takes it: an `http` or `https` address
/// with a host, and nothing a shell or another app's handler could read differently.
fn open_external(url: &str, open: impl FnOnce(&str) -> Result<(), String>) -> Result<(), String> {
    river_pilot_core::link::serve::validate_open_url(url)
        .map_err(|error| format!("Refused to open a link in the default browser: {error:#}"))?;
    open(url)
}

/// The scripts of the window's plugins, which run in the window alone (`keep`).
#[derive(Default)]
pub struct WindowScripts(Vec<(String, bool)>);

impl WindowScripts {
    /// `plugin`, with the script Tauri would run in every web view taken out to run in the
    /// window alone (`add`). A browser tab's page may call none of the plugins' commands,
    /// so their scripts only fail there: the notification plugin's asks whether
    /// notifications are allowed as each page loads and leaves the refusal unhandled, in
    /// the page's own error reports; the dialog plugin's makes `alert` do nothing and
    /// `confirm` return a promise, which a page takes for yes; and the opener plugin's
    /// swallows each click on a link that opens a window of its own.
    pub fn keep<R: Runtime, P: Plugin<R>>(&mut self, plugin: P) -> WindowOnly<P> {
        if let Some(script) = plugin.initialization_script_2() {
            // Wrapped as Tauri wraps a plugin's script.
            self.0.push((
                format!("(function () {{ {} }})();", script.script),
                script.for_main_frame_only,
            ));
        }
        WindowOnly(plugin)
    }

    /// `window`, the app's own, with the scripts `keep` took.
    pub fn add<'a, R: Runtime, M: Manager<R>>(
        &self,
        window: WebviewWindowBuilder<'a, R, M>,
    ) -> WebviewWindowBuilder<'a, R, M> {
        self.0
            .iter()
            .fold(window, |window, (script, main_frame_only)| {
                if *main_frame_only {
                    window.initialization_script(script)
                } else {
                    window.initialization_script_for_all_frames(script)
                }
            })
    }
}

/// A plugin whose script runs in the window alone (`WindowScripts::keep`); it is the
/// plugin in everything else.
pub struct WindowOnly<P>(P);

impl<R: Runtime, P: Plugin<R>> Plugin<R> for WindowOnly<P> {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn initialize(
        &mut self,
        app: &AppHandle<R>,
        config: serde_json::Value,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.0.initialize(app, config)
    }

    fn window_created(&mut self, window: Window<R>) {
        self.0.window_created(window);
    }

    fn webview_created(&mut self, webview: Webview<R>) {
        self.0.webview_created(webview);
    }

    fn on_navigation(&mut self, webview: &Webview<R>, url: &Url) -> bool {
        self.0.on_navigation(webview, url)
    }

    fn on_page_load(&mut self, webview: &Webview<R>, payload: &PageLoadPayload<'_>) {
        self.0.on_page_load(webview, payload);
    }

    fn on_event(&mut self, app: &AppHandle<R>, event: &RunEvent) {
        self.0.on_event(app, event);
    }

    fn extend_api(&mut self, invoke: Invoke<R>) -> bool {
        self.0.extend_api(invoke)
    }
}

#[cfg(test)]
mod tests {
    use tauri::{Manager, plugin::Plugin};

    use super::{Frame, Pages, Wanted, WindowScripts, label, open_external, page};

    #[test]
    fn a_tab_loads_only_web_pages() {
        assert!(page("https://example.com/a?b#c").is_ok());
        assert!(page("http://127.0.0.1:3000/").is_ok());
        assert!(page("about:blank").is_ok());
        for url in [
            "file:///etc/passwd",
            "tauri://localhost/",
            "javascript:alert(1)",
            "about:config",
            "example.com",
        ] {
            assert!(page(url).is_err(), "{url}");
        }
    }

    #[test]
    fn only_a_web_address_reaches_the_default_browser() {
        let mut opened = Vec::new();
        for url in ["https://example.com/a?b#c", "http://127.0.0.1:3000/"] {
            assert!(
                open_external(url, |url| {
                    opened.push(url.to_owned());
                    Ok(())
                })
                .is_ok(),
                "{url}"
            );
        }
        assert_eq!(
            opened,
            ["https://example.com/a?b#c", "http://127.0.0.1:3000/"]
        );
        for url in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:someone@example.com",
            "smb://server/share",
            "about:blank",
            "example.com",
            "https://example.com/a b",
            "https://example.com/\n",
        ] {
            let refused = open_external(url, |url| panic!("{url:?} reached the opener"));
            assert!(refused.is_err(), "{url:?}");
        }
        // The opener's own failure is the caller's to report.
        assert_eq!(
            open_external("https://example.com", |_| Err("no browser".to_owned())),
            Err("no browser".to_owned())
        );
    }

    #[test]
    fn a_tab_id_is_held_to_a_webview_label() {
        assert_eq!(label("main", "3f2a-9b").as_deref(), Ok("browser-3f2a-9b"));
        for id in ["", "main", "a/b", "a b", "../x", &"a".repeat(65)] {
            if id != "main" {
                assert!(label("main", id).is_err(), "{id}");
            }
        }
        // Every label carries the prefix, so no id names the window's own webview.
        assert_eq!(label("main", "main").as_deref(), Ok("browser-main"));
        let other = label("window-7", "main").unwrap();
        assert_eq!(other, "browser-window-7:main");
        assert_eq!(super::owner(&other), "window-7");
        assert_eq!(super::owner("browser-main"), "main");
        assert_eq!(super::owner("window-7"), "window-7");
    }

    #[test]
    fn a_page_last_on_a_display_of_another_scale_is_laid_over_its_frame() {
        let frame = Frame {
            x: 900.0,
            y: 84.5,
            width: 420.0,
            height: 700.0,
        };
        // The window's content starts 100 points in and 50 down, whatever its display's scale.
        for (window, origin) in [(1.0, (100, 50)), (2.0, (200, 100))] {
            let (position, size) = super::placement(origin.into(), window, frame);
            let top = if window == 1.0 { 135.0 } else { 134.5 };
            for page in [1.0, 2.0] {
                // The page's window reads what it is given at the scale it has itself.
                let position = tauri::Position::from(position).to_logical::<f64>(page);
                let size = tauri::Size::from(size).to_logical::<f64>(page);
                assert_eq!(
                    (position.x, position.y, size.width, size.height),
                    (1000.0, top, 420.0, 700.0),
                    "a window at {window}x, its page at {page}x"
                );
            }
        }
    }

    const FRAME: Frame = Frame {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 300.0,
    };

    #[derive(Default)]
    struct FakePage {
        url: String,
        visible: bool,
        frame: Option<Frame>,
        reloads: usize,
        history_steps: Vec<i32>,
    }

    #[derive(Default)]
    struct FakePageOps {
        pages: super::Mutex<std::collections::HashMap<String, FakePage>>,
        events: super::Mutex<Vec<String>>,
        /// Optional gate to suspend `create` until a test releases it, allowing
        /// hide/close interleaving mid-creation.
        create_gate: Option<(
            std::sync::Arc<tokio::sync::Notify>,
            std::sync::Arc<tokio::sync::Notify>,
        )>,
    }

    impl FakePageOps {
        fn with_create_gate() -> (
            Self,
            std::sync::Arc<tokio::sync::Notify>,
            std::sync::Arc<tokio::sync::Notify>,
        ) {
            let entered = std::sync::Arc::new(tokio::sync::Notify::new());
            let release = std::sync::Arc::new(tokio::sync::Notify::new());
            let ops = Self {
                create_gate: Some((entered.clone(), release.clone())),
                ..Self::default()
            };
            (ops, entered, release)
        }

        fn snapshot(&self, id: &str) -> Option<(String, bool, Option<Frame>, usize)> {
            self.pages
                .lock()
                .get(id)
                .map(|p| (p.url.clone(), p.visible, p.frame, p.reloads))
        }
    }

    impl super::PageOps for FakePageOps {
        fn has_page(&self, id: &str) -> Result<bool, String> {
            Ok(self.pages.lock().contains_key(id))
        }

        async fn create(&self, id: &str, url: super::Url) -> Result<(), String> {
            if let Some((entered, release)) = &self.create_gate {
                entered.notify_one();
                release.notified().await;
            }
            let url = url.to_string();
            self.pages.lock().insert(
                id.to_owned(),
                FakePage {
                    url: url.clone(),
                    visible: false,
                    frame: None,
                    reloads: 0,
                    history_steps: Vec::new(),
                },
            );
            self.events.lock().push(format!("create:{id}:{url}"));
            Ok(())
        }

        fn place_and_show(&self, id: &str, frame: Frame) -> Result<(), String> {
            let mut map = self.pages.lock();
            let entry = map
                .get_mut(id)
                .ok_or_else(|| "that browser tab has no page".to_owned())?;
            entry.frame = Some(frame);
            entry.visible = true;
            self.events.lock().push(format!("show:{id}"));
            Ok(())
        }

        fn hide(&self, id: &str) -> Result<(), String> {
            if let Some(entry) = self.pages.lock().get_mut(id) {
                entry.visible = false;
            }
            self.events.lock().push(format!("hide:{id}"));
            Ok(())
        }

        fn destroy(&self, id: &str) -> Result<(), String> {
            self.pages.lock().remove(id);
            self.events.lock().push(format!("destroy:{id}"));
            Ok(())
        }

        fn navigate(&self, id: &str, url: super::Url) -> Result<(), String> {
            let mut map = self.pages.lock();
            let entry = map
                .get_mut(id)
                .ok_or_else(|| "that browser tab has no page".to_owned())?;
            entry.url = url.to_string();
            self.events.lock().push(format!("navigate:{id}:{url}"));
            Ok(())
        }

        async fn reload(&self, id: &str, _fallback: Option<super::Url>) -> Result<(), String> {
            let mut map = self.pages.lock();
            let entry = map
                .get_mut(id)
                .ok_or_else(|| "that browser tab has no page".to_owned())?;
            entry.reloads += 1;
            self.events.lock().push(format!("reload:{id}"));
            Ok(())
        }

        async fn go(&self, id: &str, steps: i32) -> Result<bool, String> {
            let mut map = self.pages.lock();
            let entry = map
                .get_mut(id)
                .ok_or_else(|| "that browser tab has no page".to_owned())?;
            entry.history_steps.push(steps);
            self.events.lock().push(format!("go:{id}:{steps}"));
            Ok(true)
        }
    }

    #[test]
    fn hidden_main_window_suppresses_page_show_until_restored() {
        let pages = Pages::default();
        pages.want_shown("open", 1, FRAME, page("https://open.example/").unwrap());
        pages.want("background", 1, Wanted::Hidden);
        pages.want("closed", 1, Wanted::Closed);

        assert_eq!(pages.effective_wanted("open"), Some(Wanted::Shown(FRAME)));
        assert_eq!(pages.effective_wanted("background"), Some(Wanted::Hidden));
        assert_eq!(pages.effective_wanted("closed"), Some(Wanted::Closed));

        pages.main_hidden.store(true, super::Ordering::Release);
        assert_eq!(pages.effective_wanted("open"), Some(Wanted::Hidden));
        assert_eq!(pages.effective_wanted("background"), Some(Wanted::Hidden));
        assert_eq!(pages.effective_wanted("closed"), Some(Wanted::Closed));
        assert_eq!(pages.tabs_to_restore(), vec!["open".to_owned()]);

        pages.main_hidden.store(false, super::Ordering::Release);
        assert_eq!(pages.effective_wanted("open"), Some(Wanted::Shown(FRAME)));
        assert_eq!(pages.effective_wanted("background"), Some(Wanted::Hidden));
        assert_eq!(pages.effective_wanted("closed"), Some(Wanted::Closed));
    }

    #[tokio::test]
    async fn invalid_initial_show_does_not_poison_corrected_show() {
        let pages = Pages::default();
        let ops = FakePageOps::default();

        // Invalid initial show fails without caching the invalid address.
        assert!(
            super::show_with(&ops, &pages, "tab-1", 1, "https://", FRAME)
                .await
                .is_err()
        );
        assert!(ops.snapshot("tab-1").is_none());

        // Subsequent corrected show creates and displays the page.
        super::show_with(&ops, &pages, "tab-1", 2, "https://fixed.example/", FRAME)
            .await
            .unwrap();
        assert_eq!(
            ops.snapshot("tab-1"),
            Some(("https://fixed.example/".to_owned(), true, Some(FRAME), 0))
        );

        // Same recovery works when main window is hidden during the bad show.
        pages.main_hidden.store(true, super::Ordering::Release);
        assert!(
            super::show_with(&ops, &pages, "tab-2", 1, "file:///etc/passwd", FRAME)
                .await
                .is_err()
        );
        super::show_with(&ops, &pages, "tab-2", 2, "https://later.example/", FRAME)
            .await
            .unwrap();
        assert!(ops.snapshot("tab-2").is_none());
        pages.main_hidden.store(false, super::Ordering::Release);
        for id in pages.tabs_to_restore() {
            super::settle_locked(&ops, &pages, &id).await.unwrap();
        }
        assert_eq!(
            ops.snapshot("tab-2"),
            Some(("https://later.example/".to_owned(), true, Some(FRAME), 0))
        );
    }

    #[tokio::test]
    async fn queued_browser_show_after_reopen_uses_deferred_navigate_url() {
        let pages = Pages::default();
        let ops = FakePageOps::default();
        pages.main_hidden.store(true, super::Ordering::Release);

        // Initial browser_show(A) arrives while hidden -> no page created.
        super::show_with(&ops, &pages, "tab-1", 1, "https://a.example/", FRAME)
            .await
            .unwrap();
        assert!(ops.snapshot("tab-1").is_none());

        // Deferred browser_navigate(B) succeeds while still hidden.
        super::navigate_locked(&ops, &pages, "tab-1", page("https://b.example/").unwrap())
            .await
            .unwrap();
        assert!(ops.snapshot("tab-1").is_none());

        // Main window reopens; a queued frame update carrying stale A reaches
        // settle before the restore task runs. Page must be created at B.
        pages.main_hidden.store(false, super::Ordering::Release);
        let moved = Frame { x: 24.0, ..FRAME };
        super::show_with(&ops, &pages, "tab-1", 2, "https://a.example/", moved)
            .await
            .unwrap();
        assert_eq!(
            ops.snapshot("tab-1"),
            Some(("https://b.example/".to_owned(), true, Some(moved), 0))
        );

        // Subsequent restore pass finds the existing page and keeps B.
        for id in pages.tabs_to_restore() {
            super::settle_locked(&ops, &pages, &id).await.unwrap();
        }
        assert_eq!(
            ops.snapshot("tab-1"),
            Some(("https://b.example/".to_owned(), true, Some(moved), 0))
        );
    }

    #[tokio::test]
    async fn navigate_acquiring_settling_before_restore_creates_page_at_new_url() {
        let pages = Pages::default();
        let ops = FakePageOps::default();
        pages.main_hidden.store(true, super::Ordering::Release);

        super::show_with(&ops, &pages, "tab-1", 1, "https://a.example/", FRAME)
            .await
            .unwrap();
        assert!(ops.snapshot("tab-1").is_none());

        // Main window flips visible, and browser_navigate(B) acquires `settling`
        // BEFORE the spawned restore task runs.
        pages.main_hidden.store(false, super::Ordering::Release);
        super::navigate_locked(&ops, &pages, "tab-1", page("https://b.example/").unwrap())
            .await
            .unwrap();
        assert_eq!(
            ops.snapshot("tab-1"),
            Some(("https://b.example/".to_owned(), true, Some(FRAME), 0))
        );

        // Restore task runs afterward and preserves B without recreating.
        for id in pages.tabs_to_restore() {
            super::settle_locked(&ops, &pages, &id).await.unwrap();
        }
        assert_eq!(
            ops.snapshot("tab-1"),
            Some(("https://b.example/".to_owned(), true, Some(FRAME), 0))
        );
        assert_eq!(
            *ops.events.lock(),
            vec![
                "create:tab-1:https://b.example/".to_owned(),
                "show:tab-1".to_owned(),
                "show:tab-1".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn step_reload_acquiring_settling_before_restore_creates_deferred_page() {
        let pages = Pages::default();
        let ops = FakePageOps::default();
        pages.main_hidden.store(true, super::Ordering::Release);

        super::show_with(&ops, &pages, "tab-1", 1, "https://a.example/", FRAME)
            .await
            .unwrap();
        assert!(ops.snapshot("tab-1").is_none());

        // Reload while still hidden is accepted without creating a page.
        super::step_locked(&ops, &pages, "tab-1", 0).await.unwrap();
        assert!(ops.snapshot("tab-1").is_none());

        // Main window flips visible, and browser_step(0) acquires `settling`
        // BEFORE the restore task runs -> creates and displays the deferred page.
        pages.main_hidden.store(false, super::Ordering::Release);
        super::step_locked(&ops, &pages, "tab-1", 0).await.unwrap();
        assert_eq!(
            ops.snapshot("tab-1"),
            Some(("https://a.example/".to_owned(), true, Some(FRAME), 0))
        );
    }

    #[tokio::test]
    async fn hiding_or_closing_mid_creation_keeps_newly_built_page_off_screen() {
        let pages = std::sync::Arc::new(Pages::default());
        let (ops, entered, release) = FakePageOps::with_create_gate();
        let ops = std::sync::Arc::new(ops);

        // Case 1: main window hides while `create` is in flight -> page is hidden, never shown.
        pages.want_shown("hide-me", 1, FRAME, page("https://a.example/").unwrap());
        let p1 = pages.clone();
        let o1 = ops.clone();
        let task = tokio::spawn(async move {
            let _settling = p1.settling.lock().await;
            super::settle_locked(o1.as_ref(), &p1, "hide-me").await
        });
        entered.notified().await;
        pages.main_hidden.store(true, super::Ordering::Release);
        release.notify_one();
        task.await.unwrap().unwrap();
        assert_eq!(
            ops.snapshot("hide-me"),
            Some(("https://a.example/".to_owned(), false, None, 0))
        );

        // Case 2: tab closes while `create` is in flight -> page is destroyed immediately.
        pages.main_hidden.store(false, super::Ordering::Release);
        pages.want_shown("close-me", 1, FRAME, page("https://b.example/").unwrap());
        let p2 = pages.clone();
        let o2 = ops.clone();
        let task = tokio::spawn(async move {
            let _settling = p2.settling.lock().await;
            super::settle_locked(o2.as_ref(), &p2, "close-me").await
        });
        entered.notified().await;
        pages.want("close-me", 2, Wanted::Closed);
        release.notify_one();
        task.await.unwrap().unwrap();
        assert!(ops.snapshot("close-me").is_none());
    }

    #[tokio::test]
    async fn closing_or_hiding_deferred_tab_while_main_hidden_cancels_restore() {
        let pages = Pages::default();
        let ops = FakePageOps::default();
        pages.main_hidden.store(true, super::Ordering::Release);

        super::show_with(
            &ops,
            &pages,
            "closing",
            1,
            "https://closing.example/",
            FRAME,
        )
        .await
        .unwrap();
        super::show_with(&ops, &pages, "hiding", 1, "https://hiding.example/", FRAME)
            .await
            .unwrap();
        pages.want("closing", 2, Wanted::Closed);
        pages.want("hiding", 2, Wanted::Hidden);
        // Out-of-order stale show must not resurrect the closed tab.
        super::show_with(&ops, &pages, "closing", 1, "https://stale.example/", FRAME)
            .await
            .unwrap();

        assert!(pages.tabs_to_restore().is_empty());
        assert!(
            super::navigate_locked(&ops, &pages, "closing", page("https://x.example/").unwrap())
                .await
                .is_err()
        );
        assert!(
            super::navigate_locked(&ops, &pages, "hiding", page("https://y.example/").unwrap())
                .await
                .is_err()
        );
    }

    #[test]
    fn a_page_made_after_its_tab_was_left_or_closed_is_not_shown() {
        let pages = Pages::default();
        pages.want("a", 1, Wanted::Shown(FRAME));
        // The window leaves the tab while its page is being made: that is what is found
        // when the making is over.
        pages.want("a", 2, Wanted::Hidden);
        assert_eq!(pages.wanted("a"), Some(Wanted::Hidden));

        pages.want("b", 3, Wanted::Shown(FRAME));
        pages.want("b", 4, Wanted::Closed);
        assert_eq!(pages.wanted("b"), Some(Wanted::Closed));
    }

    #[test]
    fn asks_that_arrive_out_of_order_settle_on_the_last_one_made() {
        let pages = Pages::default();
        let moved = Frame { x: 10.0, ..FRAME };
        pages.want("a", 5, Wanted::Hidden);
        // An earlier show, heard late, does not bring the page back.
        pages.want("a", 4, Wanted::Shown(FRAME));
        assert_eq!(pages.wanted("a"), Some(Wanted::Hidden));
        pages.want("a", 6, Wanted::Shown(moved));
        assert_eq!(pages.wanted("a"), Some(Wanted::Shown(moved)));
        // A show heard after the close it was asked before does not reopen the page.
        pages.want("a", 8, Wanted::Closed);
        pages.want("a", 7, Wanted::Shown(FRAME));
        assert_eq!(pages.wanted("a"), Some(Wanted::Closed));
        // One asked after the close does: history brought the tab back.
        pages.want("a", 9, Wanted::Shown(FRAME));
        assert_eq!(pages.wanted("a"), Some(Wanted::Shown(FRAME)));
    }

    #[test]
    fn browser_tabs_keep_default_store_when_unconfigured_and_isolate_when_renamed() {
        let default_pages = Pages::default();
        assert_eq!(default_pages.data_store_identifier(), super::DATA_STORE);
        assert_eq!(default_pages.data_directory(), None);

        let a = Pages::default();
        a.configure(
            Some(std::path::PathBuf::from("/isolated/a/browser-webview")),
            Some(river_pilot_core::instance::derive_id("River Pilot 1")),
        );
        let b = Pages::default();
        b.configure(
            Some(std::path::PathBuf::from("/isolated/b/browser-webview")),
            Some(river_pilot_core::instance::derive_id("River-Pilot-1")),
        );
        assert_ne!(a.data_store_identifier(), super::DATA_STORE);
        assert_ne!(a.data_store_identifier(), b.data_store_identifier());
        assert_eq!(
            a.data_directory(),
            Some(std::path::PathBuf::from("/isolated/a/browser-webview"))
        );
        assert_ne!(a.data_directory(), b.data_directory());
    }

    #[test]
    fn pages_tracks_last_url_and_clears_it_only_on_effective_close() {
        let pages = Pages::default();
        assert_eq!(pages.last_url("a"), None);

        let first = page("http://192.0.2.10:5174/").unwrap();
        pages.want("a", 11, Wanted::Shown(FRAME));
        pages.remember_url("a", first.clone());
        assert_eq!(pages.last_url("a"), Some(first.clone()));

        // `about:blank` does not overwrite a real address remembered for retry.
        pages.remember_url("a", page("about:blank").unwrap());
        assert_eq!(pages.last_url("a"), Some(first.clone()));

        let next = page("https://example.com/docs").unwrap();
        pages.remember_url("a", next.clone());
        assert_eq!(pages.last_url("a"), Some(next.clone()));

        pages
            .titles
            .lock()
            .insert("a".to_owned(), "Docs".to_owned());

        // A stale close arriving after a newer reopen is ignored and must preserve
        // the current tab's retry URL and title.
        pages.want("a", 10, Wanted::Closed);
        pages.forget_if_closed("a");
        assert_eq!(pages.wanted("a"), Some(Wanted::Shown(FRAME)));
        assert_eq!(pages.last_url("a"), Some(next));
        assert_eq!(
            pages.titles.lock().get("a").map(String::as_str),
            Some("Docs")
        );

        // An effective close clears both the retry URL and cached title.
        pages.want("a", 12, Wanted::Closed);
        pages.forget_if_closed("a");
        assert_eq!(pages.wanted("a"), Some(Wanted::Closed));
        assert_eq!(pages.last_url("a"), None);
        assert_eq!(pages.titles.lock().get("a"), None);
    }

    #[test]
    fn the_plugins_scripts_run_in_the_window_and_in_no_page() {
        type R = tauri::test::MockRuntime;
        let mut scripts = WindowScripts::default();
        let kept: Vec<Box<dyn Plugin<R>>> = vec![
            Box::new(scripts.keep(tauri_plugin_clipboard_manager::init())),
            Box::new(scripts.keep(tauri_plugin_dialog::init())),
            Box::new(scripts.keep(tauri_plugin_opener::init())),
            Box::new(scripts.keep(tauri_plugin_notification::init())),
        ];
        // Tauri runs every plugin's script in every web view, a browser tab's page too:
        // a kept plugin gives it none.
        for plugin in &kept {
            assert!(
                plugin.initialization_script_2().is_none(),
                "{}",
                plugin.name()
            );
        }
        // The window is given each script the plugins have, as Tauri would run it.
        let own: Vec<_> = [
            tauri_plugin_clipboard_manager::init::<R>().initialization_script_2(),
            tauri_plugin_dialog::init::<R>().initialization_script_2(),
            tauri_plugin_opener::init::<R>().initialization_script_2(),
            tauri_plugin_notification::init::<R>().initialization_script_2(),
        ]
        .into_iter()
        .flatten()
        .collect();
        assert!(!own.is_empty());
        assert_eq!(scripts.0.len(), own.len());
        for ((script, main_frame_only), own) in scripts.0.iter().zip(&own) {
            assert!(script.contains(&own.script));
            assert_eq!(*main_frame_only, own.for_main_frame_only);
        }

        // In everything else a kept plugin is the plugin: it sets itself up in the app.
        let app = tauri::test::mock_builder()
            .plugin(WindowScripts::default().keep(tauri_plugin_notification::init()))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        assert!(
            app.try_state::<tauri_plugin_notification::Notification<R>>()
                .is_some()
        );
    }

    #[test]
    fn macos_info_plists_allow_web_content_http_without_disabling_app_ats() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for file in ["Info.plist", "Info.plist.tpl"] {
            let path = manifest_dir.join(file);
            let value = plist::Value::from_file(&path)
                .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
            let root = value
                .as_dictionary()
                .unwrap_or_else(|| panic!("{} root must be a dict", path.display()));
            let ats = root
                .get("NSAppTransportSecurity")
                .and_then(plist::Value::as_dictionary)
                .unwrap_or_else(|| {
                    panic!("{} must define NSAppTransportSecurity dict", path.display())
                });
            assert_eq!(
                ats.get("NSAllowsArbitraryLoadsInWebContent")
                    .and_then(plist::Value::as_boolean),
                Some(true),
                "{} must set NSAllowsArbitraryLoadsInWebContent = true",
                path.display()
            );
            assert!(
                ats.get("NSAllowsArbitraryLoads").is_none(),
                "{} must not weaken non-web ATS via NSAllowsArbitraryLoads",
                path.display()
            );
            assert!(
                ats.get("NSAllowsLocalNetworking").is_none(),
                "{} must not broaden app-wide ATS via NSAllowsLocalNetworking",
                path.display()
            );
        }
    }
}
