//! Notifications that open what they are about when clicked. The
//! notification plugin's notifications only bring River Pilot forward; these
//! carry their target and hand it back when the user clicks one.
//!
//! `NSUserNotification` is deprecated, but it is what the plugin posts with
//! too, so alerts keep their look, sound, and permission.
//!
//! macOS keeps one notification center per bundle identifier, which every
//! renamed copy of River Pilot shares (`river_pilot_core::instance`), and
//! hands a click to any one of the copies. So a notification also names the
//! app that posted it, and a copy that gets another's click hands it over.
#![allow(deprecated)]

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::{
    NSBundle, NSDictionary, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol,
    NSString, NSUserNotification, NSUserNotificationCenter, NSUserNotificationCenterDelegate,
};
use tracing::{info, warn};

/// The `userInfo` key holding a notification's target, as JSON.
const TARGET_KEY: &str = "riverPilotTarget";
/// The `userInfo` key holding the path of the app that posted a notification.
const APP_KEY: &str = "riverPilotApp";
/// The `userInfo` key of an app started on a profile of the user's choosing
/// (`PROFILE_OVERRIDES`): closed, it is not opened for a click, since it
/// would come up on another profile.
const RUNNING_ONLY_KEY: &str = "riverPilotRunningOnly";
/// What starts an app on another profile than its name gives it.
const PROFILE_OVERRIDES: [&str; 7] = [
    "RIVER_PILOT_HOME",
    "RIVER_PILOT_DATA_DIR",
    "RIVER_PILOT_CONFIG_DIR",
    "RIVER_PILOT_HUB_COMMAND",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
];
/// AppKit's `NSApplicationLaunchUserNotificationKey`: the notification a
/// click launched the app with, in the finished launch's `userInfo`.
const LAUNCH_KEY: &str = "NSApplicationLaunchUserNotificationKey";

/// Whether `install` made River Pilot the notification center's delegate. Until
/// then notifications go through the plugin.
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Opens a clicked notification's target in this app, from any thread.
type Open = Arc<dyn Fn(String) + Send + Sync>;
/// Quits this app, from any thread.
type Quit = Arc<dyn Fn() + Send + Sync>;

struct Ivars {
    open: Open,
    quit: Quit,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Delegate`
    // does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RiverPilotNotificationDelegate"]
    #[ivars = Ivars]
    struct Delegate;

    impl Delegate {
        /// A click on a notification that launched River Pilot reaches no
        /// delegate: AppKit hands it to the finished launch instead. A copy
        /// launched for another's notification quits once that one has it.
        #[unsafe(method(launched:))]
        fn launched(&self, launch: &NSNotification) {
            let notification = launch
                .userInfo()
                .and_then(|info| info.objectForKey(&NSString::from_str(LAUNCH_KEY)))
                .and_then(|value| value.downcast::<NSUserNotification>().ok());
            if let Some(notification) = notification {
                clicked(&notification, &self.ivars().open, Some(&self.ivars().quit));
            }
        }
    }

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didActivateNotification:))]
        fn did_activate(
            &self,
            _center: &NSUserNotificationCenter,
            notification: &NSUserNotification,
        ) {
            clicked(notification, &self.ivars().open, None);
        }

        /// Alerts show while River Pilot is frontmost too: the core already
        /// skipped the one about the thread the focused window shows.
        #[unsafe(method(userNotificationCenter:shouldPresentNotification:))]
        fn should_present(
            &self,
            _center: &NSUserNotificationCenter,
            _notification: &NSUserNotification,
        ) -> bool {
            true
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, open: Open, quit: Quit) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { open, quit });
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Makes River Pilot the notification center's delegate, so a click on a
/// notification `show` posted calls `open` with its target, also when the
/// click launches River Pilot. A click on another copy's notification goes to
/// that copy instead, and this one calls `quit` if it was launched only for
/// that click. Call before the app finishes launching. Does nothing in a
/// process outside an app bundle, which has no notification center.
pub fn install(
    mtm: MainThreadMarker,
    open: impl Fn(String) + Send + Sync + 'static,
    quit: impl Fn() + Send + Sync + 'static,
) {
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    let delegate = Delegate::new(mtm, Arc::new(open), Arc::new(quit));
    // SAFETY: neither center retains the delegate. This one is never
    // released, so it outlives every notification the app posts. `launched:`
    // takes the `NSNotification` the observer is sent.
    unsafe {
        NSUserNotificationCenter::defaultUserNotificationCenter()
            .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &delegate,
            sel!(launched:),
            Some(&NSString::from_str(
                "NSApplicationDidFinishLaunchingNotification",
            )),
            None,
        );
    }
    std::mem::forget(delegate);
    INSTALLED.store(true, Ordering::Release);
}

/// Whether `show` can post: `install` ran in a bundled app.
pub fn installed() -> bool {
    INSTALLED.load(Ordering::Acquire)
}

/// Posts a notification; a click on it hands `target` to `install`'s
/// callback. Without a target a click only brings River Pilot forward.
pub fn show(title: &str, body: &str, sound: &str, target: Option<&str>) {
    NSUserNotificationCenter::defaultUserNotificationCenter()
        .deliverNotification(&notification(title, body, sound, target));
}

fn notification(
    title: &str,
    body: &str,
    sound: &str,
    target: Option<&str>,
) -> Retained<NSUserNotification> {
    let notification = NSUserNotification::new();
    notification.setTitle(Some(&NSString::from_str(title)));
    notification.setInformativeText(Some(&NSString::from_str(body)));
    if !sound.is_empty() {
        notification.setSoundName(Some(&NSString::from_str(sound)));
    }
    if let Some(target) = target {
        let target = NSString::from_str(target);
        let app = NSBundle::mainBundle().bundlePath();
        let (target, app): (&AnyObject, &AnyObject) = (&target, &app);
        let mut keys = vec![NSString::from_str(TARGET_KEY), NSString::from_str(APP_KEY)];
        let mut values = vec![target, app];
        if PROFILE_OVERRIDES
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            keys.push(NSString::from_str(RUNNING_ONLY_KEY));
            values.push(app);
        }
        let keys: Vec<&NSString> = keys.iter().map(|key| &**key).collect();
        let info = NSDictionary::from_slices(&keys, &values);
        // SAFETY: `userInfo` must hold property-list values; this holds
        // strings under string keys.
        unsafe { notification.setUserInfo(Some(&info)) };
    }
    notification
}

/// Clicks a notification as the center would: builds the one `show` posts
/// and sends a delegate like the installed one the messages the center
/// sends, through the Objective-C runtime. Answers whether the delegate
/// lets the alert present while River Pilot is frontmost.
#[cfg(feature = "desktop-test")]
pub fn click(
    mtm: MainThreadMarker,
    title: &str,
    body: &str,
    sound: &str,
    target: Option<&str>,
    open: impl Fn(String) + Send + Sync + 'static,
) -> bool {
    let notification = notification(title, body, sound, target);
    let delegate = Delegate::new(mtm, Arc::new(open), Arc::new(|| {}));
    // A process outside an app bundle has no notification center; the
    // delegate never reads the one it is passed, so any object stands in.
    let center = NSObject::new();
    // SAFETY: both selectors are the delegate's own, with these argument
    // and return types.
    unsafe {
        let presents: bool = msg_send![&*delegate, userNotificationCenter: &*center, shouldPresentNotification: &*notification];
        let () = msg_send![&*delegate, userNotificationCenter: &*center, didActivateNotification: &*notification];
        presents
    }
}

/// Opens a clicked notification's target in the app that posted it: here, or
/// in the copy the notification names. One that names none, as an older
/// build posts them, opens here. `quit` is for an app launched by the click.
fn clicked(notification: &NSUserNotification, open: &Open, quit: Option<&Quit>) {
    let Some(target) = user_info(notification, TARGET_KEY) else {
        return;
    };
    let own = NSBundle::mainBundle();
    let own_id = own.bundleIdentifier().map(|id| id.to_string());
    let poster = user_info(notification, APP_KEY)
        .filter(|app| another_copy(app, &own.bundlePath().to_string(), own_id.as_deref()))
        .filter(|app| user_info(notification, RUNNING_ONLY_KEY).is_none() || running(app));
    match poster {
        Some(app) => hand_over(app, target, open.clone(), quit.cloned()),
        None => open(target),
    }
}

/// Whether the app at `app` is another copy of this one, which is at `own`
/// with the bundle identifier `own_id`. A copy that is gone, or that another
/// app replaced, is none.
fn another_copy(app: &str, own: &str, own_id: Option<&str>) -> bool {
    !same_path(app, own)
        && own_id.is_some()
        && river_pilot_installer::info_string(Path::new(app), "CFBundleIdentifier")
            .ok()
            .flatten()
            .as_deref()
            == own_id
}

/// Whether `a` and `b` lead to one place, however each is written.
fn same_path(a: &str, b: &str) -> bool {
    match (fs_err::canonicalize(a), fs_err::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Whether a copy of this app runs from the bundle at `app`.
fn running(app: &str) -> bool {
    let Some(id) = NSBundle::mainBundle().bundleIdentifier() else {
        return false;
    };
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&id)
        .iter()
        .filter_map(|copy| copy.bundleURL()?.path())
        .any(|path| same_path(&path.to_string(), app))
}

/// Hands a click to the copy at `app` as a link only that copy is sent
/// (`links::notification_target`): macOS brings its window forward, or
/// launches it. Then `quit` runs, if any; `open` takes the target here when
/// macOS cannot.
fn hand_over(app: String, target: String, open: Open, quit: Option<Quit>) {
    let Some(link) = crate::links::notification_link(&target) else {
        return open(target);
    };
    info!(%app, "a notification of another copy of River Pilot was clicked; opening it there");
    tauri::async_runtime::spawn(async move {
        #[expect(
            clippy::disallowed_methods,
            reason = "run to completion: open asks macOS to launch the other copy; it starts no process itself"
        )]
        let mut command = tokio::process::Command::new("/usr/bin/open");
        // `open` launches a closed copy with its own environment: none, so
        // that copy never takes this one's profile (`RIVER_PILOT_HOME`).
        command.env_clear().arg("-a").arg(&app).arg(link);
        let failed = match command.output().await {
            Ok(output) if output.status.success() => {
                if let Some(quit) = quit {
                    quit();
                }
                return;
            }
            Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            Err(error) => error.to_string(),
        };
        warn!(%app, %failed, "could not open a notification in the copy that posted it; opening it here");
        open(target);
    });
}

fn user_info(notification: &NSUserNotification, key: &str) -> Option<String> {
    let value = notification
        .userInfo()?
        .objectForKey(&NSString::from_str(key))?;
    Some(value.downcast::<NSString>().ok()?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notification_names_the_app_that_posted_it() {
        let posted = notification("Done", "", "", Some("{}"));
        assert_eq!(
            user_info(&posted, APP_KEY),
            Some(NSBundle::mainBundle().bundlePath().to_string())
        );
    }

    /// Closed, an app the user started on another profile would come up on
    /// its own, so its alerts say to pass clicks on only while it runs.
    #[test]
    fn an_app_on_a_chosen_profile_gets_clicks_only_while_it_runs() {
        const MARKED: &str = "RIVER_PILOT_TEST_RUNNING_ONLY";
        if let Ok(marked) = std::env::var(MARKED) {
            let posted = notification("Done", "", "", Some("{}"));
            let found = user_info(&posted, RUNNING_ONLY_KEY).is_some();
            assert_eq!(found, marked == "yes");
            return;
        }
        for (name, marked) in [
            ("UNRELATED", "no"),
            ("RIVER_PILOT_HOME", "yes"),
            ("RIVER_PILOT_DATA_DIR", "yes"),
            ("RIVER_PILOT_CONFIG_DIR", "yes"),
            ("RIVER_PILOT_HUB_COMMAND", "yes"),
            ("XDG_DATA_HOME", "yes"),
            ("XDG_CONFIG_HOME", "yes"),
            ("XDG_STATE_HOME", "yes"),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("notifications::tests::an_app_on_a_chosen_profile_gets_clicks_only_while_it_runs")
                .env_clear()
                .env(name, "/elsewhere")
                .env(MARKED, marked)
                .output()
                .unwrap();
            assert!(output.status.success(), "{name}: {output:?}");
            let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
            assert!(ran, "{name}: {output:?}");
        }
    }

    /// A copy from before alerts named their app reads only this key.
    #[test]
    fn an_older_copy_still_reads_a_newer_alerts_target() {
        let posted = notification("Done", "", "", Some("{}"));
        assert_eq!(
            user_info(&posted, "riverPilotTarget").as_deref(),
            Some("{}")
        );
    }

    /// An alert a copy from before then posted names no app.
    #[test]
    fn an_older_copys_alert_opens_where_it_was_clicked() {
        let posted = NSUserNotification::new();
        let target = NSString::from_str("{}");
        let target: &AnyObject = &target;
        let info =
            NSDictionary::from_slices(&[&*NSString::from_str("riverPilotTarget")], &[target]);
        // SAFETY: a string under a string key, as `notification` sets them.
        unsafe { posted.setUserInfo(Some(&info)) };
        let (sender, opened) = std::sync::mpsc::channel();
        let open: Open = Arc::new(move |target| sender.send(target).unwrap());
        clicked(&posted, &open, None);
        assert_eq!(opened.try_recv().as_deref(), Ok("{}"));
    }

    #[test]
    fn a_click_goes_only_to_another_copy_of_this_app() {
        let apps = tempfile::tempdir().unwrap();
        let app = |name: &str, id: &str| {
            let app = apps.path().join(name);
            fs_err::create_dir_all(app.join("Contents")).unwrap();
            fs_err::write(
                app.join("Contents/Info.plist"),
                format!("<dict><key>CFBundleIdentifier</key><string>{id}</string></dict>"),
            )
            .unwrap();
            app.to_str().unwrap().to_owned()
        };
        let own = app("River Pilot.app", "ai.river.pilot");
        let renamed = app("River Pilot Test.app", "ai.river.pilot");
        let other = app("Notes.app", "org.example.notes");
        let gone = apps.path().join("Gone.app");
        let id = Some("ai.river.pilot");
        assert!(another_copy(&renamed, &own, id));
        assert!(!another_copy(&own, &own, id), "this app opens its own");
        let link = apps.path().join("Link");
        std::os::unix::fs::symlink(apps.path(), &link).unwrap();
        let linked = link.join("River Pilot.app");
        assert!(
            !another_copy(linked.to_str().unwrap(), &own, id),
            "by any path to it"
        );
        assert!(!another_copy(&other, &own, id), "never another app");
        assert!(!another_copy(gone.to_str().unwrap(), &own, id));
        assert!(!another_copy(&other, &own, None));
    }
}
