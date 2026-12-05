//! Live headless `WKWebView` regression test for safe macOS browser URL reads.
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
        io::ErrorKind,
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    use objc2::{
        DeclaredClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, Bool, NSObject},
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
    use objc2_web_kit::WKWebView;
    use river_pilot_lib::{
        browser::{wkwebview_url, wkwebview_url_from_ptr},
        startup::webview_configuration,
    };
    use tauri::Url;

    const TEST_NAME: &str = "live_wkwebview_url_returns_none_without_panicking_when_nil";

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

    struct NavState {
        provisional_failed: Cell<bool>,
        finished: Cell<bool>,
    }

    define_class!(
        // SAFETY: `NSObject` has no subclassing requirements and `NavDelegate` has no `Drop`.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RiverPilotTestBrowserUrlNavDelegate"]
        #[ivars = NavState]
        struct NavDelegate;

        impl NavDelegate {
            #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
            fn did_fail_provisional(
                &self,
                _web_view: *mut AnyObject,
                _navigation: *mut AnyObject,
                _error: *mut AnyObject,
            ) {
                self.ivars().provisional_failed.set(true);
            }

            #[unsafe(method(webView:didFinishNavigation:))]
            fn did_finish(&self, _web_view: *mut AnyObject, _navigation: *mut AnyObject) {
                self.ivars().finished.set(true);
            }
        }
    );

    fn pump_once() {
        let run_loop: *mut AnyObject = unsafe { msg_send![class!(NSRunLoop), currentRunLoop] };
        let mode = NSString::from_str("kCFRunLoopDefaultMode");
        let slice: *mut AnyObject =
            unsafe { msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.02f64] };
        let _: Bool = unsafe { msg_send![run_loop, runMode: &*mode, beforeDate: slice] };
    }

    fn wait_until(timeout: Duration, description: &str, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return;
            }
            pump_once();
        }
        assert!(predicate(), "timed out waiting for {description}");
    }

    fn run() {
        let mtm = MainThreadMarker::new()
            .expect("browser_url_macos test binary must run on the main thread");

        // Keep the test headless and non-intrusive: prohibited activation policy
        // avoids a Dock icon, menu bar takeover, or focus steal.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            // NSApplicationActivationPolicyProhibited = 2
            let _: Bool = msg_send![app, setActivationPolicy: 2isize];
            let _: () = msg_send![app, finishLaunching];
        }

        // 1. Null pointer returns None cleanly.
        assert_eq!(
            unsafe { wkwebview_url_from_ptr(std::ptr::null_mut()) },
            None
        );

        // 2. Fresh WKWebView before any navigation has `URL == nil`: must return
        //    `None` rather than panicking inside `wry::wkwebview::url_from_webview`.
        let config = webview_configuration(None).expect("building webview configuration");
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 300.0));
        let webview: Retained<WKWebView> = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config)
        };

        assert!(
            unsafe { webview.URL() }.is_none(),
            "fresh WKWebView should have nil URL"
        );
        assert_eq!(wkwebview_url(&webview), None);
        assert_eq!(
            unsafe { wkwebview_url_from_ptr(Retained::as_ptr(&webview).cast_mut().cast()) },
            None
        );

        let delegate: Retained<NavDelegate> = {
            let this = mtm.alloc::<NavDelegate>().set_ivars(NavState {
                provisional_failed: Cell::new(false),
                finished: Cell::new(false),
            });
            unsafe { msg_send![super(this), init] }
        };
        unsafe {
            let _: () = msg_send![&*webview, setNavigationDelegate: &*delegate];
        }

        // 3. A failed initial provisional load (peer closes immediately on
        //    loopback) leaves `WKWebView.URL == nil`: reading the URL must still
        //    return `None` without panicking.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let port = listener.local_addr().expect("listener address").port();
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_server = Arc::clone(&stop);
        let server = thread::spawn(move || {
            while !stop_server.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => drop(stream),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let failing_url =
            NSURL::URLWithString(&NSString::from_str(&format!("http://127.0.0.1:{port}/")))
                .expect("construct loopback NSURL");
        let request = NSURLRequest::requestWithURL(&failing_url);
        unsafe {
            let _ = webview.loadRequest(&request);
        }
        wait_until(
            Duration::from_secs(10),
            "provisional navigation failure",
            || delegate.ivars().provisional_failed.get(),
        );
        stop.store(true, Ordering::Relaxed);
        server.join().expect("join loopback server thread");

        assert!(
            unsafe { webview.URL() }.is_none(),
            "failed initial provisional load should leave WKWebView.URL == nil"
        );
        assert_eq!(wkwebview_url(&webview), None);

        // 4. Once a document commits with a real URL, `wkwebview_url` returns it.
        let expected = Url::parse("https://example.com/loaded").expect("valid URL");
        let html = NSString::from_str("<!doctype html><html><body>ok</body></html>");
        let base_url =
            NSURL::URLWithString(&NSString::from_str(expected.as_str())).expect("construct NSURL");
        unsafe {
            let _ = webview.loadHTMLString_baseURL(&html, Some(&base_url));
        }
        wait_until(Duration::from_secs(10), "committed HTML navigation", || {
            delegate.ivars().finished.get()
        });
        assert_eq!(wkwebview_url(&webview), Some(expected));

        unsafe {
            let _: () = msg_send![&*webview, setNavigationDelegate: std::ptr::null::<AnyObject>()];
        }
    }
}
