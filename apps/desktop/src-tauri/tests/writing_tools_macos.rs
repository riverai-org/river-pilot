//! Live headless `WKWebView` regression test for macOS Writing Tools affordance
//! suppression.
//!
//! Uses `harness = false` so `main` runs on the real OS main thread, which
//! `WKWebView`, `WKWebViewConfiguration`, and AppKit require. Speaks the
//! minimal `--list` protocol so `cargo nextest` discovers zero tests on
//! non-macOS hosts and one test on macOS.

fn main() {
    #[cfg(target_os = "macos")]
    macos::entry();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        cell::Cell,
        ffi::c_void,
        rc::Rc,
        time::{Duration, Instant},
    };

    use block2::RcBlock;
    use objc2::{
        AnyThread, MainThreadMarker, class, define_class, ffi, msg_send,
        rc::{Allocated, Retained},
        runtime::{AnyClass, AnyObject, Bool, ClassBuilder, NSObject, Sel},
        sel,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    use objc2_web_kit::WKWebViewConfiguration;
    use river_pilot_lib::startup::{install_writing_tools_affordance_hook, webview_configuration};

    const TEST_NAME: &str = "live_wkwebview_suppresses_writing_tools_affordance";
    const NS_WRITING_TOOLS_BEHAVIOR_NONE: isize = -1;

    pub fn entry() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let ignored_only = args.iter().any(|arg| arg == "--ignored");
        let exact = args.iter().any(|arg| arg == "--exact");
        let filters: Vec<&str> = args
            .iter()
            .enumerate()
            .filter(|(i, arg)| {
                !arg.starts_with('-')
                    && i.checked_sub(1)
                        .and_then(|prev| args.get(prev))
                        .is_none_or(|prev| {
                            !matches!(
                                prev.as_str(),
                                "--format" | "--color" | "--test-threads" | "--skip" | "--logfile"
                            )
                        })
            })
            .map(|(_, arg)| arg.as_str())
            .collect();
        let skipped = args.windows(2).any(|w| {
            w[0] == "--skip"
                && if exact {
                    TEST_NAME == w[1]
                } else {
                    TEST_NAME.contains(w[1].as_str())
                }
        });
        let matches = !ignored_only
            && !skipped
            && (filters.is_empty()
                || filters.iter().any(|filter| {
                    if exact {
                        TEST_NAME == *filter
                    } else {
                        TEST_NAME.contains(filter)
                    }
                }));
        if args.iter().any(|arg| arg == "--list") {
            if matches {
                println!("{TEST_NAME}: test");
            }
            return;
        }
        if matches {
            run();
        }
    }

    fn run() {
        let mtm = MainThreadMarker::new()
            .expect("writing_tools_macos test binary must run on the main thread");

        // Keep the test completely headless and non-intrusive: prohibited
        // activation policy ensures no Dock icon, no menu bar takeover, and no
        // focus stolen from the user.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            // NSApplicationActivationPolicyProhibited = 2
            let _: Bool = msg_send![app, setActivationPolicy: 2isize];
            let _: () = msg_send![app, finishLaunching];
        }

        // Borderless NSWindow subclass that can hold firstResponder offscreen.
        let keyable_window_cls: &'static AnyClass = {
            if let Some(existing) = AnyClass::get(c"RiverPilotTestKeyableWindow") {
                existing
            } else {
                let ns_window = AnyClass::get(c"NSWindow").expect("NSWindow class");
                let mut builder = ClassBuilder::new(c"RiverPilotTestKeyableWindow", ns_window)
                    .expect("window class");
                unsafe extern "C-unwind" fn can_become_key(
                    _this: *mut AnyObject,
                    _cmd: Sel,
                ) -> Bool {
                    Bool::YES
                }
                // SAFETY: `canBecomeKeyWindow` takes no arguments and returns BOOL.
                unsafe {
                    builder.add_method(
                        sel!(canBecomeKeyWindow),
                        can_become_key as unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool,
                    );
                }
                builder.register()
            }
        };

        // Direct WKWebView subclass, mirroring wry's `WryWebView`.
        let wk_webview_cls = AnyClass::get(c"WKWebView").expect("WKWebView class");
        let sub_webview_cls: &'static AnyClass = {
            if let Some(existing) = AnyClass::get(c"RiverPilotTestLiveWKWebView") {
                existing
            } else {
                ClassBuilder::new(c"RiverPilotTestLiveWKWebView", wk_webview_cls)
                    .expect("WKWebView subclass")
                    .register()
            }
        };

        // Minimal KVO observer so we also verify hooking through `NSKVONotifying_*`.
        define_class!(
            // SAFETY: NSObject has no subclassing requirements and no Drop.
            #[unsafe(super(NSObject))]
            #[name = "RiverPilotTestKvoObserver"]
            struct KvoObserver;

            impl KvoObserver {
                #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
                fn observe(
                    &self,
                    _key_path: *mut AnyObject,
                    _object: *mut AnyObject,
                    _change: *mut AnyObject,
                    _context: *mut c_void,
                ) {
                }
            }
        );

        let pump_once = || {
            let run_loop: *mut AnyObject = unsafe { msg_send![class!(NSRunLoop), currentRunLoop] };
            let mode = NSString::from_str("kCFRunLoopDefaultMode");
            let slice: *mut AnyObject =
                unsafe { msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.02f64] };
            let _: Bool = unsafe { msg_send![run_loop, runMode: &*mode, beforeDate: slice] };
        };

        let wait_until =
            |timeout: Duration, description: &str, mut predicate: Box<dyn FnMut() -> bool>| {
                let deadline = Instant::now() + timeout;
                while Instant::now() < deadline {
                    if predicate() {
                        return;
                    }
                    pump_once();
                }
                assert!(predicate(), "timed out waiting for {description}");
            };

        let eval_js_bool = |wv: &AnyObject, js: &str| -> bool {
            let result = Rc::new(Cell::new(None));
            let result_cb = Rc::clone(&result);
            let block = RcBlock::new(move |res: *mut AnyObject, _err: *mut AnyObject| {
                let value = if res.is_null() {
                    false
                } else {
                    let b: Bool = unsafe { msg_send![res, boolValue] };
                    b.as_bool()
                };
                result_cb.set(Some(value));
            });
            let script = NSString::from_str(js);
            unsafe {
                let _: () = msg_send![wv, evaluateJavaScript: &*script, completionHandler: &*block];
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while result.get().is_none() && Instant::now() < deadline {
                pump_once();
            }
            result.get().expect("evaluateJavaScript timed out")
        };

        let eval_js = |wv: &AnyObject, js: &str| {
            let done = Rc::new(Cell::new(false));
            let done_cb = Rc::clone(&done);
            let block = RcBlock::new(move |_res: *mut AnyObject, _err: *mut AnyObject| {
                done_cb.set(true);
            });
            let script = NSString::from_str(js);
            unsafe {
                let _: () = msg_send![wv, evaluateJavaScript: &*script, completionHandler: &*block];
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done.get() && Instant::now() < deadline {
                pump_once();
            }
            assert!(done.get(), "evaluateJavaScript timed out");
        };

        // Presentation-update barrier independent of Writing Tools: flushes
        // layout and editorState IPC from the WebContent process to WebPageProxy
        // on both pre-fix and post-fix WebKit builds.
        let sync_presentation = |wv: &AnyObject| {
            eval_js(
                wv,
                "window.__rafDone = false; requestAnimationFrame(() => requestAnimationFrame(() => { window.__rafDone = true; }));",
            );
            let wv_ptr: *const AnyObject = std::ptr::from_ref(wv);
            wait_until(
                Duration::from_secs(5),
                "WebKit animation frames after selection",
                Box::new(move || eval_js_bool(unsafe { &*wv_ptr }, "window.__rafDone === true")),
            );
            let selector = sel!(_doAfterNextPresentationUpdate:);
            let responds: Bool = unsafe { msg_send![wv, respondsToSelector: selector] };
            if responds.as_bool() {
                let done = Rc::new(Cell::new(false));
                let done_cb = Rc::clone(&done);
                let block = RcBlock::new(move || {
                    done_cb.set(true);
                });
                unsafe {
                    let _: () = msg_send![wv, _doAfterNextPresentationUpdate: &*block];
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                while !done.get() && Instant::now() < deadline {
                    pump_once();
                }
                assert!(done.get(), "_doAfterNextPresentationUpdate: timed out");
            }
        };

        let should_suppress_via_appkit = |wv: &AnyObject| -> Option<bool> {
            let tic_cls = AnyClass::get(c"NSTextInputContext")?;
            let tic: Retained<AnyObject> = unsafe {
                let alloc: Allocated<AnyObject> = msg_send![tic_cls, alloc];
                msg_send![alloc, initWithClient: wv]
            };
            let selector = sel!(_shouldSuppressWritingToolsAffordanceWithCompletionHandler:);
            let responds: Bool = unsafe { msg_send![&*tic, respondsToSelector: selector] };
            if !responds.as_bool() {
                return None;
            }
            let result = Rc::new(Cell::new(None));
            let result_cb = Rc::clone(&result);
            let block = RcBlock::new(move |suppress: Bool| {
                result_cb.set(Some(suppress.as_bool()));
            });
            unsafe {
                let _: () = msg_send![
                    &*tic,
                    _shouldSuppressWritingToolsAffordanceWithCompletionHandler: &*block
                ];
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while result.get().is_none() && Instant::now() < deadline {
                pump_once();
            }
            result.get()
        };

        let make_live_webview =
            |config: &WKWebViewConfiguration| -> (Retained<AnyObject>, Retained<AnyObject>) {
                let rect = NSRect::new(
                    NSPoint::new(-20_000.0, -20_000.0),
                    NSSize::new(600.0, 400.0),
                );
                let win: Retained<AnyObject> = unsafe {
                    let alloc: Allocated<AnyObject> = msg_send![keyable_window_cls, alloc];
                    // styleMask = 0 (Borderless), backing = 2 (NSBackingStoreBuffered), defer = false
                    msg_send![
                        alloc,
                        initWithContentRect: rect,
                        styleMask: 0usize,
                        backing: 2usize,
                        defer: false
                    ]
                };
                let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(600.0, 400.0));
                let wv: Retained<AnyObject> = unsafe {
                    let alloc: Allocated<AnyObject> = msg_send![sub_webview_cls, alloc];
                    msg_send![alloc, initWithFrame: frame, configuration: config]
                };
                unsafe {
                    let _: () = msg_send![&*win, setReleasedWhenClosed: false];
                    let _: () = msg_send![&*win, setAlphaValue: 0.0f64];
                    let _: () = msg_send![&*win, setIgnoresMouseEvents: true];
                    let occlusion = sel!(_setWindowOcclusionDetectionEnabled:);
                    let has_occlusion: Bool = msg_send![&*wv, respondsToSelector: occlusion];
                    if has_occlusion.as_bool() {
                        let _: () = msg_send![&*wv, _setWindowOcclusionDetectionEnabled: false];
                    }
                    let _: () = msg_send![&*win, setContentView: &*wv];
                    let _: () = msg_send![&*win, orderBack: std::ptr::null::<AnyObject>()];
                    let _: Bool = msg_send![&*win, makeFirstResponder: &*wv];
                }
                let html = NSString::from_str(
                    r#"<!doctype html><html><body>
                    <script>
                      window.__iframeReady = false;
                      window.__iframeSelected = false;
                      window.addEventListener('message', (e) => {
                        if (e.data === 'ready') window.__iframeReady = true;
                        if (e.data === 'selected') window.__iframeSelected = true;
                      });
                    </script>
                    <p id="p">Hello world this is selectable non-editable transcript text in River Pilot for Writing Tools verification.</p>
                    <textarea id="ta">Hello world this is editable textarea text in River Pilot composer for Writing Tools verification.</textarea>
                    <iframe id="f" sandbox="allow-scripts" srcdoc="<html><body><p id='ip'>Hello world this is sandboxed preview iframe text in River Pilot for Writing Tools verification.</p><script>window.addEventListener('message', () => { window.focus(); const p = document.getElementById('ip'); const r = document.createRange(); r.selectNodeContents(p); const s = getSelection(); s.removeAllRanges(); s.addRange(r); requestAnimationFrame(() => parent.postMessage('selected', '*')); }); parent.postMessage('ready', '*');</script></body></html>"></iframe>
                    </body></html>"#,
                );
                unsafe {
                    let _: *mut AnyObject = msg_send![
                        &*wv,
                        loadHTMLString: &*html,
                        baseURL: std::ptr::null::<AnyObject>()
                    ];
                }
                let wv_ptr: *const AnyObject = Retained::as_ptr(&wv);
                wait_until(
                    Duration::from_secs(10),
                    "main document and sandboxed iframe to finish loading",
                    Box::new(move || {
                        let wv_ref = unsafe { &*wv_ptr };
                        eval_js_bool(
                            wv_ref,
                            "document.readyState === 'complete' && window.__iframeReady === true",
                        )
                    }),
                );
                (win, wv)
            };

        let select_p = "(() => { document.activeElement?.blur?.(); const p = document.getElementById('p'); const r = document.createRange(); r.selectNodeContents(p); const s = getSelection(); s.removeAllRanges(); s.addRange(r); })()";
        let select_ta =
            "(() => { const ta = document.getElementById('ta'); ta.focus(); ta.select(); })()";
        let select_iframe = "(() => { window.__iframeSelected = false; const f = document.getElementById('f'); f.focus(); f.contentWindow.postMessage('select', '*'); })()";

        let select_and_sync = |wv: &AnyObject, js: &str, is_iframe: bool| {
            eval_js(wv, js);
            if is_iframe {
                let wv_ptr: *const AnyObject = std::ptr::from_ref(wv);
                wait_until(
                    Duration::from_secs(5),
                    "sandboxed iframe selection ack",
                    Box::new(move || {
                        eval_js_bool(unsafe { &*wv_ptr }, "window.__iframeSelected === true")
                    }),
                );
            }
            sync_presentation(wv);
        };

        // 1. Build configuration via River Pilot's `webview_configuration(None)`.
        let disabled_cfg = webview_configuration(None).expect("building webview configuration");
        let has_wtb: Bool =
            unsafe { msg_send![&*disabled_cfg, respondsToSelector: sel!(writingToolsBehavior)] };
        if has_wtb.as_bool() {
            let cfg_behavior: isize = unsafe { msg_send![&*disabled_cfg, writingToolsBehavior] };
            assert_eq!(cfg_behavior, NS_WRITING_TOOLS_BEHAVIOR_NONE);
        }

        let (disabled_win, disabled_wv) = make_live_webview(&disabled_cfg);

        // Verify WKWebView preserved `NSWritingToolsBehaviorNone`.
        if has_wtb.as_bool() {
            let wv_cfg: Retained<AnyObject> = unsafe { msg_send![&*disabled_wv, configuration] };
            let wv_cfg_behavior: isize = unsafe { msg_send![&*wv_cfg, writingToolsBehavior] };
            assert_eq!(wv_cfg_behavior, NS_WRITING_TOOLS_BEHAVIOR_NONE);
            let wv_behavior: isize = unsafe { msg_send![&*disabled_wv, writingToolsBehavior] };
            assert_eq!(wv_behavior, NS_WRITING_TOOLS_BEHAVIOR_NONE);
        }

        let is_test_subclass = |class: &AnyClass| class.name() == c"RiverPilotTestLiveWKWebView";
        if wk_webview_cls
            .instance_method(sel!(allowsWritingToolsAffordance))
            .is_none()
        {
            // macOS 14 / early 15 without `allowsWritingToolsAffordance`: hook is a clean no-op.
            install_writing_tools_affordance_hook(is_test_subclass, &disabled_wv, mtm)
                .expect("hook no-ops when selector is absent");
            unsafe {
                let _: () = msg_send![&*disabled_win, orderOut: std::ptr::null::<AnyObject>()];
            }
            return;
        }

        // 2. BEFORE hook: on WebKit builds predating upstream fix
        //    WebKit/WebKit@92c99b29d3a64dd7c5243c5b104c66a7141c103e, unhooked
        //    `allowsWritingToolsAffordance` returns YES despite
        //    `NSWritingToolsBehaviorNone`. On newer WebKit builds that already
        //    suppress it, pre-hook returns NO and must not fail this test
        //    (synthetic `StandInView` in `startup.rs` always covers the YES->NO
        //    transition unconditionally).
        select_and_sync(&disabled_wv, select_ta, false);
        let before_ta: Bool = unsafe { msg_send![&*disabled_wv, allowsWritingToolsAffordance] };
        if before_ta.as_bool()
            && let Some(suppressed_before) = should_suppress_via_appkit(&disabled_wv)
        {
            assert!(
                !suppressed_before,
                "expected AppKit NOT to suppress Writing Tools affordance before hook when WebKit allows it"
            );
        }

        // 3. Attach KVO observer (mirroring wry's DocumentTitleChangedObserver) to
        //    verify our hook unwraps `NSKVONotifying_*` via `-class` cleanly.
        let observer: Retained<KvoObserver> = {
            let this = KvoObserver::alloc().set_ivars(());
            unsafe { msg_send![super(this), init] }
        };
        let title_key = NSString::from_str("title");
        unsafe {
            let _: () = msg_send![
                &*disabled_wv,
                addObserver: &*observer,
                forKeyPath: &*title_key,
                options: 1usize,
                context: std::ptr::null_mut::<c_void>()
            ];
            let isa: *const AnyClass = ffi::object_getClass(Retained::as_ptr(&disabled_wv).cast());
            assert!(
                (*isa).name().to_bytes().starts_with(b"NSKVONotifying_"),
                "expected KVO dynamic subclass, got {:?}",
                (*isa).name()
            );
        }

        // Install the hook on the live KVO-observed WKWebView subclass (and twice for idempotency).
        install_writing_tools_affordance_hook(is_test_subclass, &disabled_wv, mtm)
            .expect("hook installs on KVO-observed WKWebView subclass");
        install_writing_tools_affordance_hook(is_test_subclass, &disabled_wv, mtm)
            .expect("hook is idempotent on live WKWebView subclass");

        // 4. AFTER hook: affordance is suppressed for <p>, <textarea>, and sandboxed <iframe>.
        for (label, js, is_iframe) in [
            ("<p>", select_p, false),
            ("<textarea>", select_ta, false),
            ("sandboxed <iframe>", select_iframe, true),
        ] {
            select_and_sync(&disabled_wv, js, is_iframe);
            let after: Bool = unsafe { msg_send![&*disabled_wv, allowsWritingToolsAffordance] };
            assert!(
                !after.as_bool(),
                "expected allowsWritingToolsAffordance == NO after hook for {label}"
            );
            if let Some(suppressed_after) = should_suppress_via_appkit(&disabled_wv) {
                assert!(
                    suppressed_after,
                    "expected AppKit to suppress Writing Tools affordance after hook for {label}"
                );
            }
        }

        // 5. A default-configured WKWebView of the same hooked subclass still
        //    delegates to WebKit's original implementation when text is selected.
        let default_cfg = unsafe { WKWebViewConfiguration::new(mtm) };
        let (default_win, default_wv) = make_live_webview(&default_cfg);
        select_and_sync(&default_wv, select_p, false);
        let default_ptr: *const AnyObject = Retained::as_ptr(&default_wv);
        wait_until(
            Duration::from_secs(5),
            "default-configured WKWebView selection to activate Writing Tools",
            Box::new(move || {
                let wv_ref = unsafe { &*default_ptr };
                let behavior: isize = unsafe { msg_send![wv_ref, writingToolsBehavior] };
                behavior != NS_WRITING_TOOLS_BEHAVIOR_NONE
            }),
        );
        let default_affordance: Bool =
            unsafe { msg_send![&*default_wv, allowsWritingToolsAffordance] };
        assert!(
            default_affordance.as_bool(),
            "hook must preserve original allowsWritingToolsAffordance when Writing Tools is enabled"
        );

        // Clean up KVO observer and offscreen windows before dropping.
        unsafe {
            let _: () =
                msg_send![&*disabled_wv, removeObserver: &*observer, forKeyPath: &*title_key];
            let _: () = msg_send![&*disabled_win, orderOut: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&*default_win, orderOut: std::ptr::null::<AnyObject>()];
        }
    }
}
