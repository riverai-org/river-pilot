//! Records the notifications a hands-off desktop scenario suppresses and
//! clicks them, so a scenario can follow one from the agent that raised it
//! to what its click opens.

use std::sync::OnceLock;

use parking_lot::Mutex;
use river_pilot_core::notify::NotificationTarget;
use serde::Serialize;
use serde_json::{Value, json};
use tauri::AppHandle;

#[derive(Clone, Serialize)]
struct Shown {
    title: String,
    body: String,
    sound: String,
    target: Option<NotificationTarget>,
}

static SHOWN: Mutex<Vec<Shown>> = Mutex::new(Vec::new());
static APP: OnceLock<AppHandle> = OnceLock::new();

pub fn record(
    app: &AppHandle,
    title: &str,
    body: &str,
    sound: &str,
    target: Option<&NotificationTarget>,
) {
    APP.get_or_init(|| app.clone());
    SHOWN.lock().push(Shown {
        title: title.to_owned(),
        body: body.to_owned(),
        sound: sound.to_owned(),
        target: target.cloned(),
    });
}

/// `{}` lists the notifications so far; `{"click": index}` clicks one. On
/// macOS the click goes through the delegate the app installs, which also
/// says whether the alert may present while River Pilot is frontmost. With
/// `"announce": false` the click is only kept for the window to take, as
/// one that arrives before the window loads.
pub async fn backend(params: &Value) -> Result<Value, String> {
    let Some(index) = params["click"].as_u64() else {
        return Ok(json!({"shown": *SHOWN.lock()}));
    };
    let shown = SHOWN
        .lock()
        .get(index as usize)
        .cloned()
        .ok_or_else(|| format!("No notification {index} was shown"))?;
    let app = APP.get().ok_or("No notification was shown")?.clone();
    let main_thread = app.clone();
    let target = shown
        .target
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| error.to_string())?;
    let announce = params["announce"].as_bool().unwrap_or(true);
    let open = move |target: String| {
        if announce {
            crate::app::open_notification(&app, &target);
        } else {
            crate::app::remember_notification(&target);
        }
    };
    let (send, receive) = tokio::sync::oneshot::channel();
    main_thread
        .run_on_main_thread(move || drop(send.send(click(open, &shown, target))))
        .map_err(|error| error.to_string())?;
    receive.await.map_err(|error| error.to_string())?
}

#[cfg(target_os = "macos")]
fn click(
    open: impl Fn(String) + Send + Sync + 'static,
    shown: &Shown,
    target: Option<String>,
) -> Result<Value, String> {
    let mtm = objc2::MainThreadMarker::new().ok_or("Clicking off the main thread")?;
    let presents = crate::notifications::click(
        mtm,
        &shown.title,
        &shown.body,
        &shown.sound,
        target.as_deref(),
        open,
    );
    Ok(json!({"delegate": true, "presents": presents}))
}

/// Without macOS's notification center, a click hands its target straight
/// to what the delegate would call.
#[cfg(not(target_os = "macos"))]
fn click(open: impl Fn(String), shown: &Shown, target: Option<String>) -> Result<Value, String> {
    open(target.ok_or_else(|| format!("{:?} opens nothing", shown.title))?);
    Ok(json!({"delegate": false}))
}
