use tauri::{AppHandle, Manager};
use tokio::sync::watch;

struct FocusEvents(watch::Sender<bool>);

pub fn start(app: &AppHandle) {
    let (sender, _) = watch::channel(river_pilot_core::agent::test_mode());
    app.manage(FocusEvents(sender));
}

pub fn is_focused(app: &AppHandle) -> bool {
    *app.state::<FocusEvents>().0.borrow()
}

pub fn focused(app: &AppHandle, focused: bool) {
    app.state::<FocusEvents>().0.send_replace(focused);
}
