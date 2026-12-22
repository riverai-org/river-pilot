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

/// The parameter of a thread's link that holds a clicked notification's
/// target.
#[cfg(any(target_os = "macos", test))]
const NOTIFICATION: &str = "notification";

/// The link that hands a clicked notification's `target` to the copy of
/// River Pilot that posted it (`notifications::hand_over`): its thread's
/// link, which a copy from before this follows to the thread, with the
/// whole target beside it. Like any link it only navigates.
#[cfg(any(target_os = "macos", test))]
pub fn notification_link(target: &str) -> Option<String> {
    let opens: river_pilot_core::notify::NotificationTarget = serde_json::from_str(target).ok()?;
    let scheme = river_pilot_core::flavor::current().installer.url_scheme;
    let mut link = tauri::Url::parse(&format!("{scheme}://thread")).ok()?;
    link.path_segments_mut().ok()?.push(&opens.thread_id);
    link.query_pairs_mut().append_pair(NOTIFICATION, target);
    Some(link.into())
}

/// The target a `notification_link` holds; `None` for every other link.
#[cfg(any(target_os = "macos", test))]
pub fn notification_target(link: &str) -> Option<String> {
    if !river_pilot_core::app::is_river_pilot_link(link) {
        return None;
    }
    let link = tauri::Url::parse(link).ok()?;
    if link.host_str() != Some("thread") {
        return None;
    }
    link.query_pairs()
        .find(|(name, _)| name == NOTIFICATION)
        .map(|(_, target)| target.into_owned())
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
    fn a_notification_link_carries_its_target_to_another_copy() {
        let target = r#"{"threadId":"7d3c","itemId":"a&b=c d#é"}"#;
        let link = notification_link(target).unwrap();
        assert_eq!(river_pilot_links([link.as_str()]), [link.as_str()]);
        assert_eq!(notification_target(&link).as_deref(), Some(target));
        for other in [
            "river-pilot://thread/7d3c?question=q1",
            "https://thread/7d3c?notification=x",
            "river-pilot://pair?notification=x",
        ] {
            assert_eq!(notification_target(other), None, "{other}");
        }
        assert_eq!(notification_link("not a target"), None);
    }

    /// `apps/desktop/tests/river-pilot-links.test.ts` holds the window's
    /// parser, which older copies share, to this link.
    #[test]
    fn a_notification_link_is_its_threads_link_to_an_older_copy() {
        assert_eq!(
            notification_link(r#"{"threadId":"7d3c"}"#).as_deref(),
            Some("river-pilot://thread/7d3c?notification=%7B%22threadId%22%3A%227d3c%22%7D")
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
