//! The Dock icon's menu on macOS. It offers New Thread, the one item the
//! menu-bar status item had that the Dock lacks: the Dock already opens the
//! window and quits.
//!
//! Tauri builds no Dock menu, and tao's app delegate does not answer
//! `applicationDockMenu:`, so `install` adds that method, and the action its
//! item sends, to the delegate's class.

use std::{
    ffi::c_char,
    panic::AssertUnwindSafe,
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicPtr, Ordering},
    },
};

use objc2::{
    MainThreadMarker, class, ffi, msg_send,
    runtime::{AnyClass, AnyObject, Imp, Sel},
    sel,
};
use objc2_foundation::NSString;
use tauri::AppHandle;
use tracing::debug;

type DockMenu = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject;
type Action = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);

static APP: OnceLock<AppHandle> = OnceLock::new();
/// The menu `applicationDockMenu:` returns: built once, never released.
static MENU: AtomicPtr<AnyObject> = AtomicPtr::new(ptr::null_mut());

/// Gives the Dock icon its menu. Call on the main thread once the app's
/// delegate is set (`RunEvent::Ready`); later calls do nothing. A hands-off
/// instance has no Dock icon and gets none.
pub(crate) fn install(app: &AppHandle) {
    if river_pilot_core::agent::hands_off() {
        return;
    }
    if MainThreadMarker::new().is_none() {
        debug!("skipping the Dock menu: not on the main thread");
        return;
    }
    if APP.set(app.clone()).is_err() {
        return;
    }
    // SAFETY: on the main thread, where AppKit is used. `sharedApplication`
    // returns the live NSApplication and `delegate` its delegate or nil.
    // `class_addMethod` gets the delegate's own class, a selector, a function
    // whose signature matches its type encoding (`@@:@` for an object-taking
    // method returning an object, `v@:@` for an action), and a NUL-terminated
    // encoding; it refuses a selector the class already implements. The
    // menu item and menu come from `alloc` + `init…`, so this code owns them:
    // `addItem:` retains the item, whose reference is released here, and the
    // menu is kept for the life of the process.
    unsafe {
        let nsapp: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let delegate: *mut AnyObject = msg_send![nsapp, delegate];
        let Some(delegate) = delegate.as_ref() else {
            debug!("skipping the Dock menu: the app has no delegate");
            return;
        };
        let delegate_class = ptr::from_ref::<AnyClass>(delegate.class()).cast_mut();
        let added_menu = ffi::class_addMethod(
            delegate_class,
            sel!(applicationDockMenu:),
            std::mem::transmute::<DockMenu, Imp>(dock_menu),
            c"@@:@".as_ptr().cast::<c_char>(),
        );
        let added_action = ffi::class_addMethod(
            delegate_class,
            sel!(riverPilotNewThread:),
            std::mem::transmute::<Action, Imp>(new_thread),
            c"v@:@".as_ptr().cast::<c_char>(),
        );
        if !added_menu.as_bool() || !added_action.as_bool() {
            debug!("skipping the Dock menu: the app delegate already answers its selectors");
            return;
        }

        let item: *mut AnyObject = msg_send![class!(NSMenuItem), alloc];
        let item: *mut AnyObject = msg_send![
            item,
            initWithTitle: &*NSString::from_str("New Thread"),
            action: sel!(riverPilotNewThread:),
            keyEquivalent: &*NSString::from_str(""),
        ];
        let () = msg_send![item, setTarget: ptr::from_ref(delegate)];
        let menu: *mut AnyObject = msg_send![class!(NSMenu), alloc];
        let menu: *mut AnyObject = msg_send![menu, initWithTitle: &*NSString::from_str("")];
        let () = msg_send![menu, addItem: item];
        let () = msg_send![item, release];
        MENU.store(menu, Ordering::Release);
    }
}

unsafe extern "C-unwind" fn dock_menu(
    _delegate: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) -> *mut AnyObject {
    MENU.load(Ordering::Acquire)
}

/// A panic here is caught: it never unwinds into AppKit.
unsafe extern "C-unwind" fn new_thread(
    _delegate: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) {
    let started = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if let Some(app) = APP.get() {
            crate::app::new_thread(app);
        }
    }));
    if let Err(payload) = started {
        // The panic hook has reported it; dropping the payload could panic
        // again outside this guard.
        std::mem::forget(payload);
    }
}
