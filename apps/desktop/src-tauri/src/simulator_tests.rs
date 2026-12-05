use super::*;

/// A boot whose emulator exited fails with the end of its output; the pane reports what failed
/// and the output's last line, on one line.
#[test]
fn a_failed_boot_reaches_the_pane_as_one_line() {
    let error = "Android emulator river_pilot_broken exited while starting: \
                 INFO         | Android emulator version 37.3.10.0 (build_id 16970787)\n\
                 INFO         | Graphics backend: gfxstream\n\
                 WARNING      | emulator has searched the above paths but found no valid sdk root \
                 directory.\n\
                 FATAL        | Broken AVD system path. Check your ANDROID_SDK_ROOT value [/sdk]!\n";
    assert_eq!(
        one_line(error),
        "Android emulator river_pilot_broken exited while starting: \
         FATAL        | Broken AVD system path. Check your ANDROID_SDK_ROOT value [/sdk]!"
    );
}

/// An error that is one line already reaches the pane as it is.
#[test]
fn a_one_line_boot_error_reaches_the_pane_as_it_is() {
    for error in [
        "Android emulator Pixel exited while starting: FATAL | no system image",
        "Android emulator Pixel did not finish booting within 180s",
    ] {
        assert_eq!(one_line(error), error);
    }
}

/// A saved screenshot is named for its device and time, kept to safe characters, and never
/// replaces one already there.
#[test]
fn a_saved_screenshot_never_replaces_another() {
    let folder = tempfile::tempdir().unwrap();
    let first = save_screenshot(
        folder.path(),
        Some("iPhone 17 Pro / Max"),
        "20261201-101500",
        b"one",
    )
    .unwrap();
    assert_eq!(
        first,
        folder
            .path()
            .join("Simulator-iPhone-17-Pro---Max-20261201-101500.jpg")
    );
    let second = save_screenshot(
        folder.path(),
        Some("iPhone 17 Pro / Max"),
        "20261201-101500",
        b"two",
    )
    .unwrap();
    assert_eq!(
        second,
        folder
            .path()
            .join("Simulator-iPhone-17-Pro---Max-20261201-101500-1.jpg")
    );
    assert_eq!(std::fs::read(&first).unwrap(), b"one");
    assert_eq!(std::fs::read(&second).unwrap(), b"two");
    let unnamed = save_screenshot(folder.path(), None, "20261201-101501", b"three").unwrap();
    assert_eq!(
        unnamed.file_name().unwrap(),
        "Simulator-Simulator-20261201-101501.jpg"
    );
    // A folder that is not there is an error, not a file somewhere else.
    assert!(save_screenshot(&folder.path().join("gone"), None, "x", b"four").is_err());
}

/// The pane streams at the rate it asks for, within 1 to 60 frames a second, and at the default
/// rate when it names none.
#[test]
fn the_pane_streams_at_the_rate_it_asks_within_1_to_60() {
    assert_eq!(
        stream_options(Some(900), None),
        StreamOptions {
            max_width: Some(900),
            ..StreamOptions::default()
        }
    );
    assert_eq!(stream_options(None, None).fps, 30);
    assert_eq!(stream_options(None, Some(15)).fps, 15);
    assert_eq!(stream_options(None, Some(5)).fps, 5);
    assert_eq!(stream_options(None, Some(0)).fps, 1);
    assert_eq!(stream_options(None, Some(240)).fps, 60);
    assert_eq!(stream_options(None, Some(60)).max_width, None);
}

/// The pane is told of a screen once each time it changes, not with every frame.
#[test]
fn the_pane_is_told_of_its_screen_only_when_it_changes() {
    let cover = Screen::from_pixels(1398, 2034, 3.0);
    let inner = Screen::from_pixels(2853, 2007, 3.0);
    let told = Told(Mutex::new(cover.clone()));
    assert!(!told.changed(&cover));
    assert!(told.changed(&inner));
    assert!(!told.changed(&inner));
    assert!(told.changed(&cover));
}

/// A screen change names the session it is of, so the pane takes it for that session only.
#[test]
fn a_screen_change_names_its_own_session() {
    let cover = Screen::from_pixels(1398, 2034, 3.0);
    let inner = Screen::from_pixels(2007, 2853, 3.0);
    let told = Told(Mutex::new(cover.clone()));
    assert!(screen_change(&told, 7, cover).is_none());
    let changed = screen_change(&told, 7, inner.clone()).unwrap();
    let said = serde_json::to_value(&changed).unwrap();
    assert_eq!(said["generation"], 7);
    assert_eq!(said["screen"]["widthPx"], 2007);
    assert!(screen_change(&told, 7, inner).is_none());
}

/// A rotation the pane asked for is handed the session's cancel, which closing the pane or
/// showing another device in it sets: the rotation (`devicectl`, which nothing else ends) ends
/// then.
#[test]
fn closing_or_replacing_the_session_cancels_a_rotation_under_way() {
    use std::sync::mpsc;
    use std::time::Duration;

    /// A rotation that says it started, then waits on nothing but its cancel.
    struct Turning(mpsc::Sender<()>);

    impl Rotates for Turning {
        fn rotate(&self, _: RotationDirection, cancel: &Cancel) -> simulator::Result<()> {
            let _ = self.0.send(());
            cancel.sleep(Duration::from_secs(60))
        }
    }

    for replace in [false, true] {
        let shown = Arc::new(Mutex::new(Shown::<Turning>::default()));
        let (started, turning) = mpsc::channel();
        let generation = {
            let mut shown = shown.lock().unwrap();
            let (generation, ..) = shown.end();
            shown.primary.open = Some(Open {
                generation,
                session: Arc::new(Turning(started.clone())),
                cancel: Cancel::default(),
            });
            generation
        };
        let (done, rotated) = mpsc::channel();
        let rotating = Arc::clone(&shown);
        std::thread::spawn(move || {
            let _ = done.send(tauri::async_runtime::block_on(rotate_shown(
                &rotating,
                generation,
                RotationDirection::Right,
            )));
        });
        turning
            .recv_timeout(Duration::from_secs(5))
            .expect("the rotation never started");
        // Both `simulator_close` and a newer `simulator_open` end the shown session.
        {
            let mut shown = shown.lock().unwrap();
            let (next, _, ended) = shown.end();
            assert!(ended.is_some());
            if replace {
                shown.primary.open = Some(Open {
                    generation: next,
                    session: Arc::new(Turning(started)),
                    cancel: Cancel::default(),
                });
            }
        }
        assert_eq!(
            rotated.recv_timeout(Duration::from_secs(5)),
            Ok(Err(text(simulator::Error::Canceled))),
            "a rotation of the ended session went on (replaced: {replace})"
        );
        assert!(shown.lock().unwrap().session(generation).is_err());
    }
}

/// Each frame tells the pane first of a screen that changed, naming the session it is of, and
/// then goes to the pane; once the session is gone, frames still on their way only go to it.
#[test]
fn a_frame_tells_the_pane_of_its_sessions_screen_before_showing_it() {
    let cover = Screen::from_pixels(1398, 2034, 3.0);
    let inner = Screen::from_pixels(2007, 2853, 3.0);
    let now = Arc::new(Mutex::new(Some(cover.clone())));
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let (reading, emitted, sent) = (Arc::clone(&now), Arc::clone(&said), Arc::clone(&said));
    let on_frame = frames_for_pane(
        7,
        Told(Mutex::new(cover)),
        move || reading.lock().unwrap().clone(),
        move |changed| {
            emitted.lock().unwrap().push(format!(
                "screen {} {}",
                changed.generation, changed.screen.width_px
            ));
        },
        move |jpeg| sent.lock().unwrap().push(format!("frame {}", jpeg.len())),
    );
    let frame = |size: usize| Frame {
        jpeg: vec![0; size],
        width: 1,
        height: 1,
    };
    on_frame(frame(1));
    *now.lock().unwrap() = Some(inner);
    on_frame(frame(2));
    on_frame(frame(3));
    *now.lock().unwrap() = None;
    on_frame(frame(4));
    assert_eq!(
        *said.lock().unwrap(),
        ["frame 1", "screen 7 2007", "frame 2", "frame 3", "frame 4"]
    );
}

/// The window's daemon as a test drives it: whether it keeps the simulators' lifecycle, whether
/// it supports `CONSENT_CAPABILITY`, what it was asked, and how it answers.
struct FakeDaemon {
    answers_lifecycle: std::sync::atomic::AtomicBool,
    supports_consent: std::sync::atomic::AtomicBool,
    /// A daemon on this computer that is not connected now.
    unreached: bool,
    /// Checks whether the `local_probe` file actually exists on disk while `ask` runs.
    probe_verified_during_call: Mutex<Vec<bool>>,
    asked: Mutex<Vec<Value>>,
    reply: Reply,
}

enum Reply {
    Done,
    Json(Value),
    Fails,
    /// Fails, the link having gone to a daemon from before the lifecycle/consent.
    FailsOlder,
    Never,
}

impl FakeDaemon {
    fn new(answers_lifecycle: bool, reply: Reply) -> Self {
        Self {
            answers_lifecycle: answers_lifecycle.into(),
            supports_consent: false.into(),
            unreached: false,
            probe_verified_during_call: Mutex::default(),
            asked: Mutex::default(),
            reply,
        }
    }

    fn with_consent(supports_consent: bool, reply: Reply) -> Self {
        Self {
            answers_lifecycle: supports_consent.into(),
            supports_consent: supports_consent.into(),
            unreached: false,
            probe_verified_during_call: Mutex::default(),
            asked: Mutex::default(),
            reply,
        }
    }

    fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }
}

impl Daemon for FakeDaemon {
    async fn answers_lifecycle(&self) -> bool {
        self.answers_lifecycle
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn supports_consent(&self) -> bool {
        self.supports_consent
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn unreached(&self) -> bool {
        self.unreached
    }

    async fn ask(&self, request: Request) -> anyhow::Result<Value> {
        let serialized = serde_json::to_value(&request).unwrap();
        if let Some(nonce) = serialized.get("localProbe").and_then(Value::as_str) {
            self.probe_verified_during_call
                .lock()
                .unwrap()
                .push(permissions::verify_local_probe(nonce));
        }
        self.asked.lock().unwrap().push(serialized);
        match &self.reply {
            Reply::Done => Ok(serde_json::json!({})),
            Reply::Json(value) => Ok(value.clone()),
            Reply::Fails => anyhow::bail!("the device is gone"),
            Reply::FailsOlder => {
                self.answers_lifecycle
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                self.supports_consent
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("the daemon does not run simulator_lifecycle")
            }
            Reply::Never => std::future::pending().await,
        }
    }
}

const UDID: &str = "6F1D3E52-8E3C-4C5D-9F00-ABCDEF012345";

/// A daemon from before the lifecycle, or one on another computer, is asked nothing, and
/// nothing waits on it: the pane boots and shuts down devices itself, and River Pilot shuts none of
/// them down on its own.
#[tokio::test]
async fn a_daemon_that_does_not_keep_the_lifecycle_is_asked_nothing() {
    let older = FakeDaemon::new(false, Reply::Never);
    for (op, udid, generation) in [
        ("boot", Some(UDID), None),
        ("shutdown", Some(UDID), None),
        ("attach", Some(UDID), Some(3)),
        ("detach", Some(UDID), Some(4)),
        ("window_exit", None, None),
    ] {
        let done = tokio::time::timeout(
            Duration::from_secs(5),
            lifecycle(&older, op, udid.map(str::to_owned), generation),
        )
        .await
        .unwrap_or_else(|_| panic!("{op} waited on a daemon from before the lifecycle"));
        assert_eq!(done, Ok(false), "{op}");
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        window_exit(&older, WINDOW_EXIT_TIMEOUT),
    )
    .await
    .expect("quitting waited on a daemon from before the lifecycle");
    assert!(older.asked().is_empty());
}

/// A daemon that keeps the lifecycle is asked for this window, as `pane:<uuid>`; a call the
/// link no longer has it for (it went to an older daemon) is done here; any other failure is
/// the pane's to report.
#[tokio::test]
async fn a_daemon_that_keeps_the_lifecycle_is_asked_for_this_window() {
    let daemon = FakeDaemon::new(true, Reply::Done);
    assert_eq!(
        lifecycle(&daemon, "detach", Some(UDID.to_owned()), Some(7)).await,
        Ok(true)
    );
    let asked = daemon.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["request"], "simulator_lifecycle");
    assert_eq!(asked[0]["op"], "detach");
    assert_eq!(asked[0]["udid"], UDID);
    assert_eq!(asked[0]["generation"], 7);
    let owner = asked[0]["owner"].as_str().unwrap();
    assert_eq!(owner, window_owner());
    assert!(
        owner
            .strip_prefix("pane:")
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        "{owner}"
    );

    let older = FakeDaemon::new(true, Reply::FailsOlder);
    assert_eq!(
        lifecycle(&older, "boot", Some(UDID.to_owned()), None).await,
        Ok(false)
    );
    let failing = FakeDaemon::new(true, Reply::Fails);
    assert_eq!(
        lifecycle(&failing, "boot", Some(UDID.to_owned()), None).await,
        Err("the device is gone".to_owned())
    );
}

/// Quitting waits for the daemon at most `WINDOW_EXIT_TIMEOUT`.
#[tokio::test(start_paused = true)]
async fn quitting_waits_for_the_daemon_only_so_long() {
    let stuck = FakeDaemon::new(true, Reply::Never);
    let started = tokio::time::Instant::now();
    window_exit(&stuck, WINDOW_EXIT_TIMEOUT).await;
    assert_eq!(started.elapsed(), WINDOW_EXIT_TIMEOUT);
    assert_eq!(stuck.asked().len(), 1);
    assert_eq!(stuck.asked()[0]["op"], "window_exit");
}

/// Only a daemon on this computer that says it keeps the lifecycle keeps it: one on another
/// computer never does, whatever it says, and one that has not said hello yet does not yet.
#[test]
fn only_a_local_daemon_that_says_so_keeps_the_lifecycle() {
    assert!(keeps_lifecycle(Some(true), true));
    assert!(!keeps_lifecycle(Some(true), false));
    assert!(!keeps_lifecycle(Some(false), true));
    assert!(!keeps_lifecycle(None, true));
}

/// The pane's attach is asked and waited for, for this window and the pane's generation; one
/// that could not be asked or was failed is said, never dropped; a daemon that keeps no
/// lifecycle is asked nothing and nothing is said.
#[tokio::test]
async fn the_panes_attach_is_waited_for_and_said_when_not_taken() {
    let daemon = FakeDaemon::new(true, Reply::Done);
    assert_eq!(attach(&daemon, UDID.to_owned(), 5).await, None);
    let asked = daemon.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["op"], "attach");
    assert_eq!(asked[0]["udid"], UDID);
    assert_eq!(asked[0]["generation"], 5);
    assert_eq!(asked[0]["owner"], window_owner());

    let older = FakeDaemon::new(false, Reply::Never);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), attach(&older, UDID.to_owned(), 6))
            .await
            .expect("an attach waited on a daemon that keeps no lifecycle"),
        None
    );
    assert!(older.asked().is_empty());

    let mut unreached = FakeDaemon::new(false, Reply::Never);
    unreached.unreached = true;
    let said = attach(&unreached, UDID.to_owned(), 7).await;
    assert!(
        said.as_deref()
            .is_some_and(|said| said.contains("not connected")),
        "{said:?}"
    );

    let failing = FakeDaemon::new(true, Reply::Fails);
    let said = attach(&failing, UDID.to_owned(), 8).await;
    assert!(
        said.as_deref()
            .is_some_and(|said| said.contains("the device is gone")),
        "{said:?}"
    );
}

/// Older daemon (without `CONSENT_CAPABILITY`) + newer window:
/// - refuses `set_consent` and `set_agent_enabled` with a clear error asking to update/restart;
/// - returns `None` from `consent_state` (never reports `deviceAllowed: true` or
///   `agentToolsEnabled: true`);
/// - returns `false` from `is_local_daemon`;
/// - asks nothing over the link and never writes `simulator-consent.json`.
#[tokio::test]
async fn older_daemon_without_consent_capability_denies_consent_and_never_writes_disk() {
    let older = FakeDaemon::with_consent(false, Reply::Never);
    assert!(!is_local_daemon(&older).await);
    assert_eq!(consent_state(&older, UDID.to_owned()).await, None);
    assert_eq!(
        set_consent(&older, UDID.to_owned(), true).await,
        Err(CONSENT_UNSUPPORTED.to_owned())
    );
    assert_eq!(
        set_agent_enabled(&older, true).await,
        Err(CONSENT_UNSUPPORTED.to_owned())
    );
    assert!(older.asked().is_empty());

    // Part-2 daemon (`LIFECYCLE_CAPABILITY` without `CONSENT_CAPABILITY`) receives
    // `SimulatorLifecycle` without a `local_probe` field for backwards compatibility.
    let part2 = FakeDaemon::new(true, Reply::Done);
    assert_eq!(
        lifecycle(&part2, "attach", Some(UDID.to_owned()), Some(3)).await,
        Ok(true)
    );
    let asked = part2.asked();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].get("localProbe").is_none(),
        "Part-2 daemon must not receive localProbe: {}",
        asked[0]
    );
}

/// Part-3 local daemon (`CONSENT_CAPABILITY`) receives a live `LocalProbe` during consent and
/// lifecycle calls (which is removed on Drop as soon as the call finishes).
#[tokio::test]
async fn consent_and_lifecycle_calls_send_live_local_probe_and_clean_up_on_drop() {
    let local_check =
        FakeDaemon::with_consent(true, Reply::Json(serde_json::json!({ "supported": true })));
    assert!(is_local_daemon(&local_check).await);
    assert_eq!(
        *local_check.probe_verified_during_call.lock().unwrap(),
        vec![true]
    );
    let token = local_check.asked()[0]["localProbe"]
        .as_str()
        .unwrap()
        .to_owned();
    let (id, secret) = token
        .split_once(':')
        .expect("probe token must separate filename id from secret");
    assert_ne!(id, secret);
    assert!(
        !permissions::verify_local_probe(&token),
        "probe must be removed on Drop"
    );

    let get_daemon = FakeDaemon::with_consent(
        true,
        Reply::Json(serde_json::json!({
            "supported": true,
            "state": { "agentToolsEnabled": true, "deviceAllowed": false }
        })),
    );
    assert_eq!(
        consent_state(&get_daemon, UDID.to_owned()).await,
        Some(permissions::ConsentState {
            agent_tools_enabled: true,
            device_allowed: false,
            isolation_mode: None,
            device_isolated: true,
            device_shared_override: false,
        })
    );
    assert_eq!(
        *get_daemon.probe_verified_during_call.lock().unwrap(),
        vec![true]
    );

    let set_dev = FakeDaemon::with_consent(
        true,
        Reply::Json(serde_json::json!({
            "supported": true,
            "state": { "agentToolsEnabled": true, "deviceAllowed": true }
        })),
    );
    assert_eq!(
        set_consent(&set_dev, UDID.to_owned(), true).await,
        Ok(permissions::ConsentState {
            agent_tools_enabled: true,
            device_allowed: true,
            isolation_mode: None,
            device_isolated: true,
            device_shared_override: false,
        })
    );
    assert_eq!(
        *set_dev.probe_verified_during_call.lock().unwrap(),
        vec![true]
    );

    let set_global = FakeDaemon::with_consent(
        true,
        Reply::Json(serde_json::json!({
            "supported": true,
            "state": { "agentToolsEnabled": false, "deviceAllowed": false }
        })),
    );
    assert_eq!(
        set_agent_enabled(&set_global, false).await,
        Ok(permissions::ConsentState {
            agent_tools_enabled: false,
            device_allowed: false,
            isolation_mode: None,
            device_isolated: true,
            device_shared_override: false,
        })
    );
    assert_eq!(
        *set_global.probe_verified_during_call.lock().unwrap(),
        vec![true]
    );

    let life =
        FakeDaemon::with_consent(true, Reply::Json(serde_json::json!({ "supported": true })));
    assert_eq!(
        lifecycle(&life, "boot", Some(UDID.to_owned()), None).await,
        Ok(true)
    );
    assert_eq!(*life.probe_verified_during_call.lock().unwrap(), vec![true]);
}

#[test]
fn switching_devices_after_close_returns_previous_attached_udid() {
    let mut shown: Shown<()> = Shown::default();
    let prev = shown.begin_open("device-a").previous_udid;
    assert_eq!(prev, None);
    // `simulator_close` ends the stream without detaching; opening the same device (any case)
    // does not detach it, whereas opening another device returns the previous UDID to detach.
    let _ = shown.end();
    let prev = shown.begin_open("DEVICE-A").previous_udid;
    assert_eq!(prev, None);
    let _ = shown.end();
    let prev = shown.begin_open("device-b").previous_udid;
    assert_eq!(prev.as_deref(), Some("DEVICE-A"));
    // Explicit detach / matching shutdown clears tracking.
    shown.clear_attached(Some("device-b"));
    let prev = shown.begin_open("device-c").previous_udid;
    assert_eq!(prev, None);
}

/// A remote Part-3 daemon fails the local probe and replies `{"supported": false}` (or refuses
/// `local_check`): the window reports non-local, `None` consent, `Ok(false)` lifecycle, and
/// refuses consent mutations.
#[tokio::test]
async fn remote_daemon_is_treated_as_non_local_and_refuses_consent_changes() {
    let remote =
        FakeDaemon::with_consent(true, Reply::Json(serde_json::json!({ "supported": false })));
    assert!(!is_local_daemon(&remote).await);
    assert_eq!(consent_state(&remote, UDID.to_owned()).await, None);
    assert_eq!(
        set_consent(&remote, UDID.to_owned(), true).await,
        Err(REMOTE_DAEMON.to_owned())
    );
    assert_eq!(
        set_agent_enabled(&remote, true).await,
        Err(REMOTE_DAEMON.to_owned())
    );
    assert_eq!(
        lifecycle(&remote, "boot", Some(UDID.to_owned()), None).await,
        Ok(false)
    );

    let refused = FakeDaemon::with_consent(true, Reply::Fails);
    assert!(!is_local_daemon(&refused).await);
    assert_eq!(consent_state(&refused, UDID.to_owned()).await, None);
}

#[test]
fn side_by_side_slots_keep_independent_sessions_and_refuse_duplicate_device() {
    #[derive(Debug)]
    struct Dummy(&'static str);

    let mut shown = Shown::<Dummy>::default();
    let BeginOpen {
        generation: gen_ios,
        displaced,
        previous_udid: prev,
        ..
    } = shown.begin_open_slot(Slot::Primary, UDID).unwrap();
    assert!(displaced.is_none());
    assert_eq!(prev, None);
    shown.primary.open = Some(Open {
        generation: gen_ios,
        session: Arc::new(Dummy("ios")),
        cancel: Cancel::default(),
    });

    assert!(shown.begin_open_slot(Slot::Secondary, UDID).is_err());

    let android = "android:Pixel_10";
    let BeginOpen {
        generation: gen_android,
        displaced: displaced_sec,
        previous_udid: prev_sec,
        ..
    } = shown.begin_open_slot(Slot::Secondary, android).unwrap();
    assert!(displaced_sec.is_none());
    assert_eq!(prev_sec, None);
    assert_ne!(gen_ios, gen_android);
    shown.secondary.open = Some(Open {
        generation: gen_android,
        session: Arc::new(Dummy("android")),
        cancel: Cancel::default(),
    });

    assert_eq!(shown.session(gen_ios).unwrap().0.0, "ios");
    assert_eq!(shown.session(gen_android).unwrap().0.0, "android");

    // Closing Secondary on `android`, moving Primary to `android`, then opening `device-c` in
    // Secondary must NOT return `android` as `previous_udid` to detach while Primary streams it!
    let _ = shown.end_slot(Slot::Secondary);
    let _ = shown.begin_open_slot(Slot::Primary, android).unwrap();
    let reopened_sec = shown.begin_open_slot(Slot::Secondary, "device-c").unwrap();
    assert_eq!(reopened_sec.previous_udid, None);
}
