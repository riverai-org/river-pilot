//! `river-pilot://` links (docs/daemon-and-cli.md, "Links into River Pilot"). The system hands the app a
//! link it registered for: macOS as an Apple Event to the running app (or
//! the one it launches for the link), Linux as an argument to a new process,
//! which the single-instance plugin passes to the running one. Either way
//! the link waits here until the window takes it: it can arrive before the
//! window loads, or launch River Pilot. The window parses it and goes where it
//! points; a link only ever navigates.

use parking_lot::Mutex;
use tauri::Emitter;
use tracing::{error, info};

/// The link the system opened last, until the window takes it. A later
/// link replaces one not taken yet: the window would go to it last anyway.
static OPENED: Mutex<Option<String>> = Mutex::new(None);

/// Keeps `link` for the window, brings the window forward, and tells it the
/// link came. A window still loading shows itself, focused, once it is
/// ready, and takes the link then.
pub fn open(app: &tauri::AppHandle, link: &str) {
    remember(link);
    crate::app::focus(app);
    if let Err(error) = app.emit("river-pilot-open-link", ()) {
        error!(%error, "announcing an opened link");
    }
}

/// Keeps `link` for the window to take, as one that arrives before the
/// window loads.
pub fn remember(link: &str) {
    info!(link, "a river-pilot link was opened");
    *OPENED.lock() = Some(link.to_owned());
}

#[tauri::command]
pub fn take_link() -> Option<String> {
    OPENED.lock().take()
}

/// The `river-pilot:` links among the URLs macOS opened the app with.
#[cfg(any(target_os = "macos", test))]
pub fn river_pilot_links<'a>(urls: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    urls.into_iter()
        .filter(|url| river_pilot_core::app::is_river_pilot_link(url))
        .collect()
}

/// Opens `link` as the system would; with `announce` false it is only
/// kept, as one that arrives before the window loads.
#[cfg(feature = "desktop-test")]
#[tauri::command]
pub fn test_open_link(app: tauri::AppHandle, link: String, announce: bool) {
    if announce {
        open(&app, &link);
    } else {
        remember(&link);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_river_pilot_links_are_taken_from_what_macos_opens() {
        assert_eq!(
            river_pilot_links([
                "file:///Users/ada/notes.md",
                "river-pilot://thread/7d3c?question=q1",
                "RIVER-PILOT://thread/x",
                "https://example.com",
            ]),
            [
                "river-pilot://thread/7d3c?question=q1",
                "RIVER-PILOT://thread/x"
            ]
        );
    }

    #[test]
    fn the_window_takes_the_last_link_once() {
        remember("river-pilot://thread/a");
        remember("river-pilot://thread/b");
        assert_eq!(take_link().as_deref(), Some("river-pilot://thread/b"));
        assert_eq!(take_link(), None);
    }
}
