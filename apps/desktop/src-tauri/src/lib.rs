#![cfg_attr(
    all(test, windows),
    allow(
        dead_code,
        unused_imports,
        reason = "Unix-only test hooks whose test suites are gated under #[cfg(all(test, unix))]"
    )
)]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
mod app;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod browser;
#[cfg(not(target_os = "macos"))]
mod browser;
mod compose;
mod daemon;
mod dev_server;
mod dock_icon;
#[cfg(target_os = "macos")]
mod dock_menu;
mod file_dialog;
#[cfg(target_os = "linux")]
mod file_drop;
mod frame_keys;
mod hub;
mod licenses;
mod links;
#[cfg(any(target_os = "linux", test))]
mod linux_resize;
mod lookup;
mod media_protocol;
#[cfg(feature = "desktop-test")]
mod notification_fixture;
#[cfg(target_os = "macos")]
mod notifications;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod page_preview;
#[cfg(not(target_os = "macos"))]
mod page_preview;
#[cfg(target_os = "linux")]
mod pinch;
mod platform;
mod retired_shared_profiles;
mod simulator;
mod single_instance;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod startup;
#[cfg(feature = "desktop-test")]
mod test_phone;
mod themes;
#[cfg(test)]
mod thread_references;
mod tray;
mod update;
mod usage;
mod window_events;
mod window_fit;

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use app::EditMenu;
pub use app::run_with_context;
