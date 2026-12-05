use std::{
    io::{ErrorKind, Write},
    path::Path,
};

use anyhow::{Context, Result};
use uuid::Uuid;

pub fn webview_id(path: &Path) -> Result<Uuid> {
    match fs_err::read_to_string(path) {
        Ok(text) => Uuid::parse_str(text.trim()).with_context(|| {
            format!("Invalid webview ID in {}. The file was preserved. Restore its original UUID from backup, or move it aside to explicitly create a new webview store on restart", path.display())
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let id = Uuid::new_v4();
            let temporary = path.with_file_name(format!(".webview-id-{}", Uuid::new_v4()));
            let result = (|| -> Result<()> {
                let mut file = fs_err::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
                file.write_all(id.to_string().as_bytes())?;
                file.sync_all()?;
                fs_err::hard_link(&temporary, path)?;
                Ok(())
            })();
            let cleanup = fs_err::remove_file(&temporary);
            result.with_context(|| format!("Creating webview ID {} atomically; existing webview data was preserved", path.display()))?;
            cleanup.with_context(|| format!("Removing temporary webview ID {}", temporary.display()))?;
            Ok(id)
        }
        Err(error) => Err(error).with_context(|| format!("Reading webview ID {}; file was not changed", path.display())),
    }
}

/// Lets WebKit's own back-forward swipe traverse the page's history, as in
/// Safari: it honors the system "Swipe between pages" setting and yields to
/// a scroller that can still move. The page mirrors its navigation into that
/// history (`navigation.ts`).
#[cfg(target_os = "macos")]
pub fn swipe_between_pages(window: &tauri::WebviewWindow) -> Result<()> {
    use objc2::{msg_send, runtime::AnyObject};
    window
        .with_webview(|webview| {
            // SAFETY: `inner` is the window's live WKWebView, and `with_webview`
            // runs this closure on the main thread that owns it.
            let view: &AnyObject = unsafe { &*webview.inner().cast::<AnyObject>() };
            // SAFETY: `setAllowsBackForwardNavigationGestures:` is public WKWebView
            // API taking one BOOL.
            let () = unsafe { msg_send![view, setAllowsBackForwardNavigationGestures: true] };
        })
        .context("Reaching the main webview to enable swipe between pages")
}

#[cfg(target_os = "macos")]
const NS_WRITING_TOOLS_BEHAVIOR_NONE: isize = -1;

/// The main window's WebKit configuration: the persistent website data store
/// named `store`, or a temporary one when there is none, with Writing Tools
/// off. macOS would otherwise float its Writing Tools button over every text
/// selection, next to the transcript's own quote button.
#[cfg(target_os = "macos")]
pub fn webview_configuration(
    store: Option<Uuid>,
) -> Result<objc2::rc::Retained<objc2_web_kit::WKWebViewConfiguration>> {
    use objc2::{MainThreadMarker, msg_send, sel};
    use objc2_foundation::{NSObjectProtocol, NSUUID};
    use objc2_web_kit::{WKWebViewConfiguration, WKWebsiteDataStore};
    let mtm = MainThreadMarker::new()
        .context("Building the webview configuration off the main thread")?;
    // SAFETY: these are WebKit's own constructors and setter, called on the
    // main thread; `dataStoreForIdentifier:` (macOS 14, River Pilot's minimum)
    // takes a nonzero UUID, and `webview_id` writes random v4 UUIDs.
    let config = unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let data_store = match store {
            Some(id) => {
                WKWebsiteDataStore::dataStoreForIdentifier(&NSUUID::from_bytes(*id.as_bytes()), mtm)
            }
            None => WKWebsiteDataStore::nonPersistentDataStore(mtm),
        };
        config.setWebsiteDataStore(&data_store);
        config
    };
    // macOS 14 has no Writing Tools, and no setter for them.
    if config.respondsToSelector(sel!(setWritingToolsBehavior:)) {
        // SAFETY: the selector exists on this configuration and takes an
        // NSWritingToolsBehavior, an NSInteger.
        let () =
            unsafe { msg_send![&config, setWritingToolsBehavior: NS_WRITING_TOOLS_BEHAVIOR_NONE] };
    }
    Ok(config)
}

/// Makes wry's `WKWebView` subclass honor `NSWritingToolsBehaviorNone` in
/// `allowsWritingToolsAffordance`.
///
/// Setting `WKWebViewConfiguration.writingToolsBehavior =
/// NSWritingToolsBehaviorNone` disables Writing Tools inside WebKit, so
/// `-[WKWebView writingToolsBehavior]` returns `NSWritingToolsBehaviorNone`
/// (`-1`). However, WebKit's `-[WKWebView allowsWritingToolsAffordance]`
/// (`WebViewImpl::shouldAllowWritingToolsAffordance`) inspects the selection
/// and element type without checking `writingToolsBehavior`, and AppKit's
/// `-[NSTextInputContext _shouldSuppressWritingToolsAffordanceWithCompletionHandler:]`
/// queries `allowsWritingToolsAffordance` (not `writingToolsBehavior`) before
/// showing the floating Apple Intelligence / Writing Tools button over text
/// selections. Overriding `allowsWritingToolsAffordance` on wry's own
/// `WKWebView` subclass closes that gap without touching `WKWebView` itself.
#[cfg(target_os = "macos")]
pub fn suppress_writing_tools_affordance(window: &tauri::WebviewWindow) -> Result<()> {
    window
        .with_webview(|webview| {
            // SAFETY: `webview.inner()` is the window's live `WKWebView`, and
            // `with_webview` executes this closure on the main thread.
            if let Err(error) = unsafe { writing_tools_affordance::install(webview.inner()) } {
                tracing::error!(
                    error = %format!("{error:#}"),
                    "macOS Writing Tools affordance suppression unavailable"
                );
            }
        })
        .context("Reaching the webview to suppress the Writing Tools affordance")
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub fn install_writing_tools_affordance_hook(
    is_target: fn(&objc2::runtime::AnyClass) -> bool,
    web_view: &objc2::runtime::AnyObject,
    _mtm: objc2::MainThreadMarker,
) -> Result<()> {
    writing_tools_affordance::hook(is_target, web_view)
}

#[cfg(target_os = "macos")]
mod writing_tools_affordance {
    use std::{collections::HashMap, ffi::c_void, panic::AssertUnwindSafe, sync::LazyLock};

    use anyhow::{Result, bail};
    use objc2::{
        Encode, ffi, msg_send,
        runtime::{AnyClass, AnyObject, Bool, Imp, Sel},
        sel,
    };
    use parking_lot::Mutex;

    use super::NS_WRITING_TOOLS_BEHAVIOR_NONE;

    type AllowsAffordance = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool;

    /// Previous `allowsWritingToolsAffordance` implementation per hooked class
    /// address, so a web view that did not disable Writing Tools keeps WebKit's
    /// original behavior and repeated calls on the same class are idempotent.
    static ORIGINALS: LazyLock<Mutex<HashMap<usize, AllowsAffordance>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    /// Overrides `allowsWritingToolsAffordance` on wry's `WKWebView` subclass
    /// for `web_view`.
    ///
    /// # Safety
    /// `web_view` must be either null or a valid pointer to a live Objective-C
    /// object accessed on its owning (main) thread.
    pub unsafe fn install(web_view: *mut c_void) -> Result<()> {
        anyhow::ensure!(!web_view.is_null(), "The web view pointer is null");
        // SAFETY: Checked non-null above; caller upholds liveness and thread affinity.
        let view: &AnyObject = unsafe { &*web_view.cast::<AnyObject>() };
        hook(wry_web_view, view)
    }

    /// Whether `class` is wry's own `WKWebView` subclass: a direct subclass of
    /// `WKWebView` whose name contains `WryWebView` (`objc2` includes the module
    /// path and crate version). Never `WKWebView` itself.
    fn wry_web_view(class: &AnyClass) -> bool {
        const NAME: &[u8] = b"WryWebView";
        let named = class
            .name()
            .to_bytes()
            .windows(NAME.len())
            .any(|part| part == NAME);
        named
            && AnyClass::get(c"WKWebView").is_some_and(|wk| {
                class
                    .superclass()
                    .is_some_and(|parent| std::ptr::eq(parent, wk))
            })
    }

    /// Replaces `allowsWritingToolsAffordance` on the Objective-C class of
    /// `view` when `is_target` accepts that class. Uses `-class` rather than
    /// `object_getClass` so a KVO-observed web view (`NSKVONotifying_*`)
    /// resolves to its real class. No-ops cleanly on macOS versions whose
    /// `WKWebView` does not implement `allowsWritingToolsAffordance`.
    pub(super) fn hook(is_target: fn(&AnyClass) -> bool, view: &AnyObject) -> Result<()> {
        // SAFETY: `-[NSObject class]` returns the object's class, unwrapping
        // any dynamic KVO subclass (`NSKVONotifying_*`).
        let class_ptr: *const AnyClass = unsafe { msg_send![view, class] };
        anyhow::ensure!(!class_ptr.is_null(), "The web view has no class");
        // SAFETY: `class_ptr` is a non-null Objective-C Class returned by `-class`.
        let class: &AnyClass = unsafe { &*class_ptr };
        if !is_target(class) {
            bail!("The web view is a {:?}, not wry's web view", class.name());
        }
        let selector = sel!(allowsWritingToolsAffordance);
        let Some(method) = class.instance_method(selector) else {
            // macOS 14 and early macOS 15 have no `allowsWritingToolsAffordance`.
            return Ok(());
        };
        anyhow::ensure!(
            method.arguments_count() == 2,
            "Unexpected argument count ({}) for allowsWritingToolsAffordance",
            method.arguments_count()
        );
        let expected_return = Bool::ENCODING.to_string();
        let actual_return = method.return_type();
        anyhow::ensure!(
            actual_return.to_bytes() == expected_return.as_bytes(),
            "Unexpected return type ({actual_return:?}) for allowsWritingToolsAffordance"
        );
        // SAFETY: `method` is a valid Objective-C Method from `instance_method`.
        let types = unsafe { ffi::method_getTypeEncoding(method) };
        anyhow::ensure!(
            !types.is_null(),
            "allowsWritingToolsAffordance has no type encoding"
        );

        let key = std::ptr::from_ref(class) as usize;
        let mut originals = ORIGINALS.lock();
        if originals.contains_key(&key) {
            return Ok(());
        }
        // SAFETY: Verified above that the method takes `(self, _cmd)` and
        // returns `BOOL` (`Bool`).
        let original =
            unsafe { std::mem::transmute::<Imp, AllowsAffordance>(method.implementation()) };
        originals.insert(key, original);
        // SAFETY: Replacing the method on the subclass (`is_target`) leaves
        // `WKWebView` itself untouched. The replacement has the exact same
        // signature and encoding, and delegates to `original` whenever Writing
        // Tools is not disabled.
        unsafe {
            ffi::class_replaceMethod(
                std::ptr::from_ref(class).cast_mut(),
                selector,
                std::mem::transmute::<AllowsAffordance, Imp>(allows_writing_tools_affordance),
                types,
            );
        }
        Ok(())
    }

    /// Returns `NO` when `self.writingToolsBehavior == NSWritingToolsBehaviorNone`,
    /// and delegates to the class's previous implementation otherwise.
    unsafe extern "C-unwind" fn allows_writing_tools_affordance(
        this: *mut AnyObject,
        cmd: Sel,
    ) -> Bool {
        let suppressed = std::panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: AppKit invokes this on a live Objective-C receiver on the
            // main thread.
            let Some(view) = (unsafe { this.as_ref() }) else {
                return false;
            };
            // SAFETY: `respondsToSelector:` takes a selector and returns BOOL.
            let responds: Bool =
                unsafe { msg_send![view, respondsToSelector: sel!(writingToolsBehavior)] };
            if responds.as_bool() {
                // SAFETY: `writingToolsBehavior` is public `NSTextInputTraits`
                // / `WKWebView` API returning `NSWritingToolsBehavior` (`NSInteger`).
                let behavior: isize = unsafe { msg_send![view, writingToolsBehavior] };
                if behavior == NS_WRITING_TOOLS_BEHAVIOR_NONE {
                    return true;
                }
            }
            false
        }));
        match suppressed {
            Ok(true) => return Bool::NO,
            Ok(false) => {}
            Err(payload) => {
                std::mem::forget(payload);
            }
        }

        let original = std::panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `this` is a live Objective-C object when non-null.
            let view = unsafe { this.as_ref()? };
            // SAFETY: `-[NSObject class]` returns the unwrapped class.
            let class_ptr: *const AnyClass = unsafe { msg_send![view, class] };
            let mut current = (!class_ptr.is_null()).then(|| unsafe { &*class_ptr });
            let originals = ORIGINALS.lock();
            while let Some(class) = current {
                if let Some(&imp) = originals.get(&(std::ptr::from_ref(class) as usize)) {
                    return Some(imp);
                }
                current = class.superclass();
            }
            None
        }));
        match original {
            Ok(Some(imp)) => {
                // SAFETY: `imp` is the class's previous implementation of this
                // selector, invoked with the same arguments it received and
                // without holding `ORIGINALS`.
                unsafe { imp(this, cmd) }
            }
            Ok(None) => Bool::NO,
            Err(payload) => {
                std::mem::forget(payload);
                Bool::NO
            }
        }
    }
}

/// Keeps the test window's WebKit page rendering while it sits behind other
/// windows. Test windows stay at the bottom so they never cover the user's
/// work, and an occluded page otherwise reports itself hidden and stalls
/// animation frames, transitions, and timers.
#[cfg(target_os = "macos")]
pub fn render_while_occluded(window: &tauri::WebviewWindow) -> Result<()> {
    use objc2::{msg_send, runtime::AnyObject, sel};
    window
        .with_webview(|webview| {
            // SAFETY: `inner` is the window's live WKWebView, and `with_webview`
            // runs this closure on the main thread that owns it.
            let view: &AnyObject = unsafe { &*webview.inner().cast::<AnyObject>() };
            let setter = sel!(_setWindowOcclusionDetectionEnabled:);
            // SAFETY: `respondsToSelector:` is an NSObject method taking a selector
            // and returning BOOL.
            let supported: bool = unsafe { msg_send![view, respondsToSelector: setter] };
            if !supported {
                tracing::error!(
                    "this WebKit has no _setWindowOcclusionDetectionEnabled:, so background test windows stall rendering"
                );
                return;
            }
            // SAFETY: the selector exists on this WKWebView and takes one BOOL.
            let () = unsafe { msg_send![view, _setWindowOcclusionDetectionEnabled: false] };
        })
        .context("Reaching the test webview to disable occlusion throttling")
}

/// Keeps this process's timers on schedule for its lifetime. A background
/// app is never active, so App Nap would otherwise stretch its timers to
/// seconds and stall spinners, elapsed clocks, debounced saves, and an
/// attached session's link. `latency_critical` also opts out of timer
/// coalescing, for test runs.
#[cfg(target_os = "macos")]
pub fn prevent_app_nap(reason: &std::ffi::CStr, latency_critical: bool) {
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    const USER_INITIATED_ALLOWING_IDLE_SYSTEM_SLEEP: u64 = 0x00EF_FFFF;
    const LATENCY_CRITICAL: u64 = 0xFF_0000_0000;
    let options = if latency_critical {
        USER_INITIATED_ALLOWING_IDLE_SYSTEM_SLEEP | LATENCY_CRITICAL
    } else {
        USER_INITIATED_ALLOWING_IDLE_SYSTEM_SLEEP
    };
    // SAFETY: `processInfo` and `stringWithUTF8String:` are class methods that
    // return non-null objects; `reason` is a NUL-terminated UTF-8 C string.
    let (info, reason): (*mut AnyObject, *mut AnyObject) = unsafe {
        (
            msg_send![class!(NSProcessInfo), processInfo],
            msg_send![class!(NSString), stringWithUTF8String: reason.as_ptr()],
        )
    };
    // SAFETY: `beginActivityWithOptions:reason:` takes an NSActivityOptions
    // bitmask and an NSString and returns an autoreleased activity object.
    let activity: Retained<AnyObject> = unsafe {
        msg_send![
            info,
            beginActivityWithOptions: options,
            reason: reason
        ]
    };
    std::mem::forget(activity);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webview_id_is_persisted_without_temporary_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webview-id");
        let id = webview_id(&path).unwrap();
        assert_eq!(webview_id(&path).unwrap(), id);
        assert_eq!(fs_err::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_webview_id_is_preserved_for_explicit_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webview-id");
        for invalid in ["", "truncated-id", "garbage\n"] {
            fs_err::write(&path, invalid).unwrap();
            let error = webview_id(&path).unwrap_err();
            assert!(format!("{error:#}").contains(&path.display().to_string()));
            assert_eq!(fs_err::read_to_string(&path).unwrap(), invalid);
        }
    }

    #[test]
    fn unreadable_webview_id_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webview-id");
        fs_err::create_dir(&path).unwrap();
        assert!(webview_id(&path).is_err());
        assert!(path.is_dir());
    }

    #[test]
    fn failed_creation_leaves_no_partial_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing/webview-id");
        assert!(webview_id(&path).is_err());
        assert!(!path.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn writing_tools_affordance_hook_honors_behavior_and_rejects_unknown_classes() {
        use std::{
            ffi::c_void,
            sync::atomic::{AtomicIsize, AtomicUsize, Ordering},
        };

        use objc2::{
            AnyThread, define_class, msg_send,
            rc::Retained,
            runtime::{AnyClass, AnyObject, Bool, NSObject},
        };

        static BEHAVIOR: AtomicIsize = AtomicIsize::new(NS_WRITING_TOOLS_BEHAVIOR_NONE);
        static ORIGINAL_CALLS: AtomicUsize = AtomicUsize::new(0);

        define_class!(
            // SAFETY: NSObject has no subclassing requirements and this type has no Drop.
            #[unsafe(super(NSObject))]
            #[name = "RiverPilotTestAffordanceView"]
            struct StandInView;

            impl StandInView {
                #[unsafe(method(writingToolsBehavior))]
                fn writing_tools_behavior(&self) -> isize {
                    BEHAVIOR.load(Ordering::SeqCst)
                }

                #[unsafe(method(allowsWritingToolsAffordance))]
                fn allows_writing_tools_affordance(&self) -> Bool {
                    ORIGINAL_CALLS.fetch_add(1, Ordering::SeqCst);
                    Bool::YES
                }
            }
        );

        let view: Retained<StandInView> = {
            let this = StandInView::alloc().set_ivars(());
            // SAFETY: NSObject's designated initializer.
            unsafe { msg_send![super(this), init] }
        };
        let view_obj: &AnyObject = &view;
        let ptr: *mut c_void = Retained::as_ptr(&view).cast_mut().cast();

        // Rejects null pointers and classes the predicate does not accept.
        assert!(unsafe { writing_tools_affordance::install(std::ptr::null_mut()) }.is_err());
        assert!(unsafe { writing_tools_affordance::install(ptr) }.is_err());
        // Untouched before installation: still returns YES even when behavior is None.
        let before: Bool = unsafe { msg_send![&*view, allowsWritingToolsAffordance] };
        assert!(before.as_bool());
        assert_eq!(ORIGINAL_CALLS.load(Ordering::SeqCst), 1);

        let stand_in = |class: &AnyClass| class.name() == c"RiverPilotTestAffordanceView";
        writing_tools_affordance::hook(stand_in, view_obj).expect("hook installs cleanly");
        // Repeated installation on the same class is idempotent and must not recurse.
        writing_tools_affordance::hook(stand_in, view_obj).expect("hook is idempotent");

        // NSWritingToolsBehaviorNone (-1) suppresses the affordance without calling original.
        BEHAVIOR.store(NS_WRITING_TOOLS_BEHAVIOR_NONE, Ordering::SeqCst);
        let calls_before = ORIGINAL_CALLS.load(Ordering::SeqCst);
        let suppressed: Bool = unsafe { msg_send![&*view, allowsWritingToolsAffordance] };
        assert!(!suppressed.as_bool());
        assert_eq!(ORIGINAL_CALLS.load(Ordering::SeqCst), calls_before);

        // NSWritingToolsBehaviorLimited (2) delegates to the original implementation.
        BEHAVIOR.store(2, Ordering::SeqCst);
        let allowed: Bool = unsafe { msg_send![&*view, allowsWritingToolsAffordance] };
        assert!(allowed.as_bool());
        assert_eq!(ORIGINAL_CALLS.load(Ordering::SeqCst), calls_before + 1);
    }
}
