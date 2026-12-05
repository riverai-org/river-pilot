//! Notifications that open what they are about when clicked. The
//! notification plugin's notifications only bring River Pilot forward; these
//! carry their target and hand it back when the user clicks one.
//!
//! `NSUserNotification` is deprecated, but it is what the plugin posts with
//! too, so alerts keep their look, sound, and permission.
#![allow(deprecated)]

use std::sync::atomic::{AtomicBool, Ordering};

use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_foundation::{
    NSBundle, NSDictionary, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol,
    NSString, NSUserNotification, NSUserNotificationCenter, NSUserNotificationCenterDelegate,
};

/// The `userInfo` key holding a notification's target, as JSON.
const TARGET_KEY: &str = "riverPilotTarget";
/// AppKit's `NSApplicationLaunchUserNotificationKey`: the notification a
/// click launched the app with, in the finished launch's `userInfo`.
const LAUNCH_KEY: &str = "NSApplicationLaunchUserNotificationKey";

/// Whether `install` made River Pilot the notification center's delegate. Until
/// then notifications go through the plugin.
static INSTALLED: AtomicBool = AtomicBool::new(false);

struct Ivars {
    open: Box<dyn Fn(String)>,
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
        /// delegate: AppKit hands it to the finished launch instead.
        #[unsafe(method(launched:))]
        fn launched(&self, launch: &NSNotification) {
            let notification = launch
                .userInfo()
                .and_then(|info| info.objectForKey(&NSString::from_str(LAUNCH_KEY)))
                .and_then(|value| value.downcast::<NSUserNotification>().ok());
            if let Some(target) = notification.as_deref().and_then(target) {
                (self.ivars().open)(target);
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
            if let Some(target) = target(notification) {
                (self.ivars().open)(target);
            }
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
    fn new(mtm: MainThreadMarker, open: Box<dyn Fn(String)>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { open });
        // SAFETY: NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Makes River Pilot the notification center's delegate, so a click on a
/// notification `show` posted calls `open` with its target, also when the
/// click launches River Pilot. Call before the app finishes launching. Does
/// nothing in a process outside an app bundle, which has no notification
/// center.
pub fn install(mtm: MainThreadMarker, open: impl Fn(String) + 'static) {
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    let delegate = Delegate::new(mtm, Box::new(open));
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
        let value = NSString::from_str(target);
        let value: &AnyObject = &value;
        let info = NSDictionary::from_slices(&[&*NSString::from_str(TARGET_KEY)], &[value]);
        // SAFETY: `userInfo` must hold property-list values; this holds a
        // string under a string key.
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
    open: impl Fn(String) + 'static,
) -> bool {
    let notification = notification(title, body, sound, target);
    let delegate = Delegate::new(mtm, Box::new(open));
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

fn target(notification: &NSUserNotification) -> Option<String> {
    let value = notification
        .userInfo()?
        .objectForKey(&NSString::from_str(TARGET_KEY))?;
    Some(value.downcast::<NSString>().ok()?.to_string())
}
