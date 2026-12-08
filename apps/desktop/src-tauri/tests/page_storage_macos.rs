//! Live headless `WKWebView` integration test verifying that
//! `sandbox="allow-scripts"` + `DocumentStart` `WKUserScript` `localStorage`
//! shim (sync XHR `POST`) + SQLite `page-storage.sqlite` persists plain
//! `window.localStorage` across two completely separate `WKWebView` +
//! `PagePreviews` lifecycles (simulating full app quit and relaunch on macOS).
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
        cell::RefCell,
        ptr::NonNull,
        rc::Rc,
        sync::Arc,
        time::{Duration, Instant},
    };

    use objc2::{
        AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject},
    };
    use objc2_foundation::{
        NSData, NSDictionary, NSHTTPURLResponse, NSPoint, NSRect, NSSize, NSString, NSURL,
    };
    use objc2_web_kit::{
        WKScriptMessage, WKScriptMessageHandler, WKURLSchemeHandler, WKURLSchemeTask,
        WKUserContentController, WKWebView,
    };
    use river_pilot_core::page_storage::StorageScope;
    use river_pilot_lib::{
        page_preview::{PagePreviews, install_macos_storage_shim, scheme},
        startup::webview_configuration,
    };
    use serde_json::Value;
    use tauri::{Url, http::Method};

    const TEST_NAME: &str = "live_wkwebview_persists_preview_local_storage_across_full_quit";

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

    struct SchemeIvars {
        previews: Arc<PagePreviews>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and no custom Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RiverPilotTestPageStorageSchemeHandler"]
        #[ivars = SchemeIvars]
        struct TestSchemeHandler;

        unsafe impl NSObjectProtocol for TestSchemeHandler {}

        unsafe impl WKURLSchemeHandler for TestSchemeHandler {
            #[unsafe(method(webView:startURLSchemeTask:))]
            unsafe fn start_url_scheme_task(
                &self,
                _web_view: &WKWebView,
                url_scheme_task: &ProtocolObject<dyn WKURLSchemeTask>,
            ) {
                let req = unsafe { url_scheme_task.request() };
                let Some(ns_url) = req.URL() else {
                    return;
                };
                let raw_url = ns_url
                    .absoluteString()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let Ok(parsed) = Url::parse(&raw_url) else {
                    return;
                };
                let method = req
                    .HTTPMethod()
                    .and_then(|m| Method::from_bytes(m.to_string().as_bytes()).ok())
                    .unwrap_or(Method::GET);

                let mut body = Vec::new();
                if let Some(data) = req.HTTPBody() {
                    body = data.to_vec();
                } else if let Some(stream) = req.HTTPBodyStream() {
                    stream.open();
                    let mut buf = [0u8; 1024];
                    while stream.hasBytesAvailable() {
                        let ptr = NonNull::new(buf.as_mut_ptr()).expect("stack buffer non-null");
                        let read = unsafe { stream.read_maxLength(ptr, buf.len()) };
                        if read <= 0 {
                            break;
                        }
                        body.extend_from_slice(&buf[..read as usize]);
                    }
                    stream.close();
                }

                let host = parsed.host_str().unwrap_or_default();
                let response = self.ivars().previews.handle_state_or_html_sync(
                    &method,
                    host,
                    parsed.path(),
                    &body,
                );

                let mut key_strings = Vec::new();
                let mut val_strings = Vec::new();
                for (name, value) in response.headers() {
                    if let Ok(text) = value.to_str() {
                        key_strings.push(NSString::from_str(name.as_str()));
                        val_strings.push(NSString::from_str(text));
                    }
                }
                let key_refs: Vec<&NSString> = key_strings.iter().map(|s| &**s).collect();
                let val_refs: Vec<&NSString> = val_strings.iter().map(|s| &**s).collect();
                let headers = NSDictionary::from_slices(&key_refs, &val_refs);
                let http_resp = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
                    NSHTTPURLResponse::alloc(),
                    &ns_url,
                    response.status().as_u16() as isize,
                    Some(&NSString::from_str("HTTP/1.1")),
                    Some(&headers),
                )
                .expect("construct NSHTTPURLResponse");
                let data = NSData::with_bytes(response.body());
                unsafe {
                    url_scheme_task.didReceiveResponse(&http_resp);
                    url_scheme_task.didReceiveData(&data);
                    url_scheme_task.didFinish();
                }
            }

            #[unsafe(method(webView:stopURLSchemeTask:))]
            unsafe fn stop_url_scheme_task(
                &self,
                _web_view: &WKWebView,
                _url_scheme_task: &ProtocolObject<dyn WKURLSchemeTask>,
            ) {
            }
        }
    );

    struct ReportIvars {
        messages: Rc<RefCell<Vec<Value>>>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and no custom Drop.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RiverPilotTestPageStorageReportHandler"]
        #[ivars = ReportIvars]
        struct ReportHandler;

        unsafe impl NSObjectProtocol for ReportHandler {}

        unsafe impl WKScriptMessageHandler for ReportHandler {
            #[unsafe(method(userContentController:didReceiveScriptMessage:))]
            fn did_receive(
                &self,
                _controller: &WKUserContentController,
                message: &WKScriptMessage,
            ) {
                let body = unsafe { message.body() };
                if let Ok(text) = body.downcast::<NSString>()
                    && let Ok(parsed) = serde_json::from_str::<Value>(&text.to_string())
                {
                    self.ivars().messages.borrow_mut().push(parsed);
                }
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

    fn wait_for_report(messages: &Rc<RefCell<Vec<Value>>>, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(value) = messages.borrow().last().cloned() {
                return value;
            }
            pump_once();
        }
        panic!("timed out waiting for WKWebView test report");
    }

    fn run_iframe_session(
        mtm: MainThreadMarker,
        previews: Arc<PagePreviews>,
        iframe_url: &str,
    ) -> Value {
        let config = webview_configuration(None).expect("building webview configuration");
        install_macos_storage_shim(&config).expect("installing macOS localStorage shim");

        let scheme_handler: Retained<TestSchemeHandler> = {
            let alloc = TestSchemeHandler::alloc(mtm).set_ivars(SchemeIvars { previews });
            unsafe { msg_send![super(alloc), init] }
        };
        let messages = Rc::new(RefCell::new(Vec::new()));
        let report_handler: Retained<ReportHandler> = {
            let alloc = ReportHandler::alloc(mtm).set_ivars(ReportIvars {
                messages: Rc::clone(&messages),
            });
            unsafe { msg_send![super(alloc), init] }
        };
        unsafe {
            config.setURLSchemeHandler_forURLScheme(
                Some(ProtocolObject::from_ref(&*scheme_handler)),
                &NSString::from_str(scheme()),
            );
            let controller = config.userContentController();
            controller.addScriptMessageHandler_name(
                ProtocolObject::from_ref(&*report_handler),
                &NSString::from_str("testReport"),
            );
        }

        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(500.0, 400.0));
        let webview: Retained<WKWebView> = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config)
        };
        let parent_html = format!(
            r#"<!doctype html><html><body><div id="mount"></div><script>
const mount = document.getElementById('mount');
const iframe = document.createElement('iframe');
iframe.setAttribute('sandbox', 'allow-scripts');
window.addEventListener('message', (ev) => {{
  if (ev.source !== iframe.contentWindow) return;
  if (ev.data && ev.data.__macReport) {{
    if (ev.data.unmountAfter) {{
      mount.innerHTML = '';
      setTimeout(() => window.webkit.messageHandlers.testReport.postMessage(JSON.stringify(ev.data)), 300);
    }} else {{
      window.webkit.messageHandlers.testReport.postMessage(JSON.stringify(ev.data));
    }}
  }}
}});
iframe.src = {url};
mount.appendChild(iframe);
</script></body></html>"#,
            url = serde_json::to_string(iframe_url).unwrap()
        );
        // macOS 27 WebKit blocks custom-scheme subframes from `https://`
        // top-level origins (`startURLSchemeTask:` is never invoked); use
        // `http://localhost/`, matching dev mode's app shell origin.
        let base_url = NSURL::URLWithString(&NSString::from_str("http://localhost/"))
            .expect("valid base NSURL");
        unsafe {
            let _ =
                webview.loadHTMLString_baseURL(&NSString::from_str(&parent_html), Some(&base_url));
        }

        let report = wait_for_report(&messages, Duration::from_secs(15));
        // Clean up handlers before dropping WKWebView.
        unsafe {
            config
                .userContentController()
                .removeScriptMessageHandlerForName(&NSString::from_str("testReport"));
        }
        drop(webview);
        report
    }

    fn run() {
        let mtm = MainThreadMarker::new()
            .expect("page_storage_macos test binary must run on the main thread");

        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            // NSApplicationActivationPolicyProhibited = 2
            let _: Bool = msg_send![app, setActivationPolicy: 2isize];
            let _: () = msg_send![app, finishLaunching];
        }

        let dir = tempfile::tempdir().expect("create temp page-storage dir");
        let db_path = dir.path().join("page-storage.sqlite");
        let scope_a = StorageScope {
            host: None,
            thread_id: "thread-a".to_owned(),
            canonical_path: "/ws/dashboard.html".to_owned(),
        };
        let scope_other_file = StorageScope {
            host: None,
            thread_id: "thread-a".to_owned(),
            canonical_path: "/ws/other.html".to_owned(),
        };
        let scope_other_thread = StorageScope {
            host: None,
            thread_id: "thread-b".to_owned(),
            canonical_path: "/ws/dashboard.html".to_owned(),
        };

        // Lifecycle 1: write plain localStorage (committed via microtask sync XHR POST),
        // verify opaque origin, untouched sessionStorage, QuotaExceededError on > 64 KiB,
        // blocked workspace fetch, then checkpoint and drop WKWebView & PagePreviews.
        {
            let previews = Arc::new(PagePreviews::default());
            previews
                .configure_storage(db_path.clone())
                .expect("open page-storage.sqlite");
            let write_html = r#"<!doctype html><html><head><script>
window.__early = {
  origin: self.origin,
  initialTheme: localStorage.getItem('theme'),
  initialLen: localStorage.length,
};
</script></head><body><script>
(async () => {
  let sessionErr = 'allowed';
  try { void sessionStorage.length; } catch (e) { sessionErr = e.name; }
  localStorage.setItem('theme', 'dark');
  localStorage.count = '7';
  let quotaErr = 'none';
  try { localStorage.setItem('huge', 'x'.repeat(70000)); } catch (e) { quotaErr = e.name; }
  let fetchDoc = 'allowed';
  try { await fetch('/__doc__/ws/secret.png'); } catch (e) { fetchDoc = 'BLOCKED:' + e.name; }
  parent.postMessage({
    __macReport: true,
    unmountAfter: true,
    early: window.__early,
    sessionErr,
    quotaErr,
    fetchDoc,
    afterWrite: { theme: localStorage.getItem('theme'), count: localStorage.count, len: localStorage.length },
  }, '*');
})();
</script></body></html>"#;
            let opened = previews.open_with_images(
                write_html.to_owned(),
                Some("/ws".to_owned()),
                None,
                true,
                true,
                Some(scope_a.clone()),
            );
            let r1 = run_iframe_session(mtm, Arc::clone(&previews), &opened.url);
            previews.close(&opened.session);
            previews.storage().expect("storage configured").checkpoint();
            assert_eq!(r1["early"]["origin"], "null");
            assert_eq!(r1["early"]["initialTheme"], Value::Null);
            assert_eq!(r1["early"]["initialLen"], 0);
            assert_eq!(r1["sessionErr"], "SecurityError");
            assert_eq!(r1["quotaErr"], "QuotaExceededError");
            assert!(
                r1["fetchDoc"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("BLOCKED:")),
                "unexpected fetchDoc: {r1}"
            );
            assert_eq!(r1["afterWrite"]["theme"], "dark");
            assert_eq!(r1["afterWrite"]["count"], "7");
            assert_eq!(r1["afterWrite"]["len"], 2);
        }

        // Lifecycle 2: brand new PagePreviews + PageStorage reopened from SQLite + brand new WKWebView.
        let previews2 = Arc::new(PagePreviews::default());
        previews2
            .configure_storage(db_path)
            .expect("reopen page-storage.sqlite");
        let read_html = r#"<!doctype html><html><head><script>
window.__earlyRead = {
  origin: self.origin,
  theme: localStorage.getItem('theme'),
  count: localStorage.count ?? null,
  len: localStorage.length,
  keys: Object.keys(localStorage),
};
</script></head><body><script>
parent.postMessage({ __macReport: true, early: window.__earlyRead }, '*');
</script></body></html>"#;

        let opened_a = previews2.open_with_images(
            read_html.to_owned(),
            Some("/ws".to_owned()),
            None,
            true,
            true,
            Some(scope_a.clone()),
        );
        let r2 = run_iframe_session(mtm, Arc::clone(&previews2), &opened_a.url);
        assert_eq!(r2["early"]["origin"], "null");
        assert_eq!(r2["early"]["theme"], "dark");
        assert_eq!(r2["early"]["count"], "7");
        assert_eq!(r2["early"]["len"], 2);

        // Cross-file and cross-thread scopes must be strictly empty.
        for isolated_scope in [scope_other_file, scope_other_thread] {
            let opened_iso = previews2.open_with_images(
                read_html.to_owned(),
                Some("/ws".to_owned()),
                None,
                true,
                true,
                Some(isolated_scope),
            );
            let r_iso = run_iframe_session(mtm, Arc::clone(&previews2), &opened_iso.url);
            assert_eq!(r_iso["early"]["theme"], Value::Null);
            assert_eq!(r_iso["early"]["len"], 0);
        }

        // Thread deletion removes persisted data on disk.
        previews2.delete_thread("thread-a").unwrap();
        let opened_after_del = previews2.open_with_images(
            read_html.to_owned(),
            Some("/ws".to_owned()),
            None,
            true,
            true,
            Some(scope_a),
        );
        let r_del = run_iframe_session(mtm, Arc::clone(&previews2), &opened_after_del.url);
        assert_eq!(r_del["early"]["theme"], Value::Null);
        assert_eq!(r_del["early"]["len"], 0);
    }
}
