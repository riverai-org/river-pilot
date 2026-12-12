use super::hid::{
    Contact, ContactEvent, DIGITIZER_SERVICE, DUO_HINGE_USAGE, DUO_HINGE_USAGE_PAGE, Keystroke,
    VENDOR_DEFINED_SERVICE, XpcValue, button_message, jpeg_size, key_message, keystrokes,
    liveness_message, press, swipe_points, touch_message, vendor_defined_message,
};
use super::{Button, Error, FoldPose, Key, Phase, RotationDirection, Screen, resolve_hinge_angle};

fn iphone() -> Screen {
    Screen::from_pixels(1206, 2622, 3.0)
}

fn payload(message: &XpcValue) -> &XpcValue {
    message.get("payload").expect("every message has a payload")
}

#[test]
fn simulator_messages_share_the_dtuhid_envelope() {
    for message in [
        key_message(0x04, true),
        button_message(Button::Home, true).unwrap(),
        touch_message(ContactEvent::Start, &iphone(), 0, 1, 1.0, 1.0),
    ] {
        assert_eq!(
            message.get("featureIdentifier"),
            Some(&XpcValue::Str(DIGITIZER_SERVICE))
        );
        assert_eq!(message.get("isBarrier"), Some(&XpcValue::Bool(false)));
    }
    assert_eq!(
        liveness_message().get("isBarrier"),
        Some(&XpcValue::Bool(true))
    );
    // The probe must not press a key: usage 0 is "no event".
    assert_eq!(
        payload(&liveness_message()).get("usageCode"),
        Some(&XpcValue::U64(0))
    );
}

#[test]
fn simulator_touch_points_are_normalized_and_clamped() {
    let screen = iphone();
    let message = touch_message(ContactEvent::Position, &screen, 0, 1, 201.0, 874.0 / 4.0);
    let point = payload(&message).get("pointOne").unwrap();
    assert_eq!(point.get("x"), Some(&XpcValue::F64(0.5)));
    assert_eq!(point.get("y"), Some(&XpcValue::F64(0.25)));
    assert_eq!(payload(&message).get("eventType"), Some(&XpcValue::U64(1)));
    assert_eq!(payload(&message).get("target"), Some(&XpcValue::U64(0)));

    // EXIF 6 (90° CW display rotation, e.g. iPhone Duo unfolded inner display) maps upright
    // (ux, uy) back to raw portrait (uy, 1 - ux) on target 3.
    let inner = touch_message(
        ContactEvent::Start,
        &screen,
        3,
        6,
        402.0 * 0.2,
        874.0 * 0.75,
    );
    let inner_point = payload(&inner).get("pointOne").unwrap();
    assert_eq!(payload(&inner).get("target"), Some(&XpcValue::U64(3)));
    let XpcValue::F64(ix) = inner_point.get("x").unwrap() else {
        panic!("expected f64 x");
    };
    let XpcValue::F64(iy) = inner_point.get("y").unwrap() else {
        panic!("expected f64 y");
    };
    assert!((ix - 0.75).abs() < 1e-9);
    assert!((iy - 0.8).abs() < 1e-9);

    let outside = touch_message(ContactEvent::End, &screen, 0, 1, -10.0, 5000.0);
    let point = payload(&outside).get("pointOne").unwrap();
    assert_eq!(point.get("x"), Some(&XpcValue::F64(0.0)));
    assert_eq!(point.get("y"), Some(&XpcValue::F64(1.0)));
}

#[test]
fn simulator_button_states_are_one_based() {
    let down = button_message(Button::Lock, true).unwrap();
    let up = button_message(Button::Home, false).unwrap();
    // An iOS simulator has no Back: Android's alone.
    assert!(button_message(Button::Back, true).is_none());
    assert_eq!(payload(&down).get("state"), Some(&XpcValue::U64(1)));
    assert_eq!(payload(&down).get("usageCode"), Some(&XpcValue::U64(0x30)));
    assert_eq!(payload(&up).get("state"), Some(&XpcValue::U64(2)));
    assert_eq!(payload(&up).get("usageCode"), Some(&XpcValue::U64(0x40)));
    assert_eq!(payload(&up).get("usagePage"), Some(&XpcValue::U64(0x0C)));
    assert_eq!(
        super::tool::sanitize_capture_prefix("android:Pixel_10"),
        "android_Pixel_10"
    );
}

#[test]
fn simulator_contact_knows_when_a_finger_is_down() {
    let mut contact = Contact::default();
    assert!(!contact.touching());
    contact.event(Phase::Down);
    assert!(contact.touching());
    contact.event(Phase::Move);
    assert!(contact.touching());
    contact.event(Phase::Up);
    assert!(!contact.touching());
}

/// Presses a shifted stroke whose send fails at `failing` (an index into its four events) and
/// returns the keys let go, in order. `None` presses it through.
fn released_when_press_fails(failing: Option<usize>) -> (Vec<u32>, bool) {
    let stroke = Keystroke {
        usage: 0x04,
        shift: true,
    };
    let mut sent = 0;
    let mut released = Vec::new();
    let pressed = press(
        stroke,
        |_, _| {
            sent += 1;
            if Some(sent - 1) == failing {
                return Err(Error::Canceled);
            }
            Ok(())
        },
        |usage| released.push(usage),
    );
    (released, pressed.is_ok())
}

#[test]
fn simulator_a_cut_short_stroke_lets_go_of_each_key_until_its_up_went_out() {
    const SHIFT: u32 = 0xE1;
    // Shift down, A down, A up, shift up.
    assert_eq!(released_when_press_fails(None), (vec![], true));
    // The shift's own down may have gone out.
    assert_eq!(released_when_press_fails(Some(0)), (vec![SHIFT], false));
    assert_eq!(
        released_when_press_fails(Some(1)),
        (vec![0x04, SHIFT], false)
    );
    // A key-up that fails leaves its key held: it is let go too.
    assert_eq!(
        released_when_press_fails(Some(2)),
        (vec![0x04, SHIFT], false)
    );
    assert_eq!(released_when_press_fails(Some(3)), (vec![SHIFT], false));
}

#[test]
fn simulator_contact_starts_once_per_gesture() {
    let mut contact = Contact::default();
    assert_eq!(contact.event(Phase::Down), ContactEvent::Start);
    assert_eq!(contact.event(Phase::Move), ContactEvent::Position);
    assert_eq!(contact.event(Phase::Down), ContactEvent::Position);
    assert_eq!(contact.event(Phase::Up), ContactEvent::End);
    // A drag that begins with a move still begins with a start.
    assert_eq!(contact.event(Phase::Move), ContactEvent::Start);
}

#[test]
fn simulator_keystrokes_follow_the_us_layout() {
    let strokes = keystrokes("aZ1 0!\n").unwrap();
    let expected = [
        (0x04, false),
        (0x1D, true),
        (0x1E, false),
        (0x2C, false),
        (0x27, false),
        (0x1E, true),
        (0x28, false),
    ];
    let actual: Vec<_> = strokes
        .iter()
        .map(|stroke| (stroke.usage, stroke.shift))
        .collect();
    assert_eq!(actual, expected);

    let error = keystrokes("ok é").unwrap_err();
    assert!(error.contains("offset 3"), "{error}");
}

#[test]
fn simulator_shift_wraps_the_key() {
    let events = Keystroke {
        usage: 0x04,
        shift: true,
    }
    .events();
    assert_eq!(
        events,
        [(0xE1, true), (0x04, true), (0x04, false), (0xE1, false)]
    );
    assert_eq!(
        Keystroke {
            usage: 0x28,
            shift: false
        }
        .events(),
        [(0x28, true), (0x28, false)]
    );
    assert_eq!(Key::Delete.usage(), 0x2A);
    assert_eq!(Key::Up.usage(), 0x52);
}

#[test]
fn simulator_swipe_samples_end_at_the_target() {
    let points = swipe_points((200.0, 700.0), (200.0, 200.0));
    assert_eq!(points.len(), 50);
    assert_eq!(points.last(), Some(&(200.0, 200.0)));
    assert!(points.windows(2).all(|pair| pair[1].1 < pair[0].1));
    assert_eq!(swipe_points((5.0, 5.0), (5.0, 5.0)).len(), 2);
}

#[test]
fn simulator_reads_the_jpeg_size() {
    // SOI, an APP0 segment to skip, then a baseline SOF0 for 600 x 1305.
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
    jpeg.extend([0xFF, 0xC0, 0x00, 0x11, 0x08, 0x05, 0x19, 0x02, 0x58, 0x03]);
    assert_eq!(jpeg_size(&jpeg), Some((600, 1305)));
    assert_eq!(jpeg_size(&[0x89, 0x50]), None);
    assert_eq!(jpeg_size(&jpeg[..8]), None);
}

#[test]
fn simulator_types_serialize_in_camel_case() {
    let screen = serde_json::to_value(iphone()).unwrap();
    assert_eq!(screen["widthPx"], 1206);
    assert_eq!(screen["heightPt"], 874.0);
    assert_eq!(serde_json::to_value(Phase::Move).unwrap(), "move");
    assert_eq!(
        serde_json::from_value::<Key>("return".into()).unwrap(),
        Key::Return
    );
    assert_eq!(
        serde_json::from_value::<Button>("lock".into()).unwrap(),
        Button::Lock
    );
    assert_eq!(
        serde_json::from_value::<Button>("volumeUp".into()).unwrap(),
        Button::VolumeUp
    );
    assert_eq!(
        serde_json::from_value::<Button>("volumeDown".into()).unwrap(),
        Button::VolumeDown
    );
    assert_eq!(
        serde_json::from_value::<RotationDirection>("left".into()).unwrap(),
        RotationDirection::Left
    );
    assert_eq!(
        serde_json::to_value(RotationDirection::Right).unwrap(),
        "right"
    );
    assert_eq!(
        serde_json::from_value::<FoldPose>("half_open".into()).unwrap(),
        FoldPose::HalfOpen
    );
    let foldable = super::FoldableInfo::flat();
    assert_eq!(
        serde_json::to_value(&foldable).unwrap(),
        serde_json::json!({"minAngle": 0.0, "maxAngle": 180.0})
    );
}

/// A fold names a pose (closed 0°, half open 110°, open 180°) or an angle from 0 to 180, which
/// wins; anything else is refused before it reaches a device.
#[test]
fn simulator_hinge_angles_come_from_a_pose_or_an_angle_within_0_to_180() {
    assert_eq!(resolve_hinge_angle(Some(FoldPose::Closed), None), Ok(0.0));
    assert_eq!(
        resolve_hinge_angle(Some(FoldPose::HalfOpen), None),
        Ok(110.0)
    );
    assert_eq!(resolve_hinge_angle(Some(FoldPose::Open), None), Ok(180.0));
    assert_eq!(resolve_hinge_angle(None, Some(95.0)), Ok(95.0));
    assert_eq!(
        resolve_hinge_angle(Some(FoldPose::Open), Some(0.0)),
        Ok(0.0)
    );
    assert_eq!(resolve_hinge_angle(None, Some(180.0)), Ok(180.0));
    for refused in [
        Some(180.5),
        Some(-1.0),
        Some(f64::NAN),
        Some(f64::INFINITY),
        None,
    ] {
        assert!(
            resolve_hinge_angle(None, refused).is_err(),
            "{refused:?} was taken"
        );
    }
    // An iPhone Duo shows its cover display until the hinge opens past 36° (0.20 * 180°).
    use super::display::{FoldDisplay, display_for};
    assert_eq!(display_for(0.0), FoldDisplay::Cover);
    assert_eq!(display_for(36.0), FoldDisplay::Cover);
    assert_eq!(display_for(37.0), FoldDisplay::Inner);
    assert_eq!(display_for(180.0), FoldDisplay::Inner);
}

#[test]
fn simulator_volume_buttons_press_the_consumer_volume_usages() {
    let up = button_message(Button::VolumeUp, true).unwrap();
    assert_eq!(payload(&up).get("usagePage"), Some(&XpcValue::U64(0x0C)));
    assert_eq!(payload(&up).get("usageCode"), Some(&XpcValue::U64(0xE9)));
    let down = button_message(Button::VolumeDown, false).unwrap();
    assert_eq!(payload(&down).get("usageCode"), Some(&XpcValue::U64(0xEA)));
    assert_eq!(payload(&down).get("state"), Some(&XpcValue::U64(2)));
}

/// The iPhone Duo's hinge goes to the vendor-defined HID service, not the digitizer.
#[test]
fn simulator_a_hinge_message_goes_to_the_vendor_defined_service() {
    let message = vendor_defined_message(DUO_HINGE_USAGE_PAGE, DUO_HINGE_USAGE, 0, vec![1, 2, 3]);
    assert_eq!(
        message.get("messageType"),
        Some(&XpcValue::Str("IndigoVendorDefinedEvent"))
    );
    assert_eq!(message.get("isBarrier"), Some(&XpcValue::Bool(false)));
    assert_eq!(
        message.get("featureIdentifier"),
        Some(&XpcValue::Str(VENDOR_DEFINED_SERVICE))
    );
    assert_eq!(
        payload(&message).get("usagePage"),
        Some(&XpcValue::U64(0xFF61))
    );
    assert_eq!(payload(&message).get("usage"), Some(&XpcValue::U64(0x5B)));
    assert_eq!(payload(&message).get("version"), Some(&XpcValue::U64(0)));
    assert_eq!(
        payload(&message).get("data"),
        Some(&XpcValue::Data(vec![1, 2, 3]))
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn simulator_is_unsupported_off_macos() {
    // Without the Android SDK nothing lists; an iOS device never opens off macOS.
    if !super::tool::available() {
        assert_eq!(super::devices(), Err(super::Error::Unsupported));
    }
    assert!(matches!(
        super::Session::open("any", super::StreamOptions::default()),
        Err(super::Error::Unsupported)
    ));
}

/// Off a Mac an iOS device's call, of any action, fails with a plain message rather than
/// running anything; without the Android SDK the tool is not offered, and a listing fails so too.
#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn simulator_calls_off_macos_fail_with_a_plain_message() {
    use serde_json::json;

    let android = super::android::available();
    assert_eq!(super::tool::available(), android);
    let captures = tempfile::tempdir().unwrap();
    let udid = "6F1D3E52-8E3C-4C5D-9F00-ABCDEF012345";
    let list = (!android).then(|| json!({"action": "list"}));
    for action in list.into_iter().chain([
        json!({"action": "boot", "udid": udid}),
        json!({"action": "shutdown", "udid": udid}),
        json!({"action": "install", "udid": udid, "app_path": "/tmp/App.app"}),
        json!({"action": "launch", "udid": udid, "bundle_id": "com.example.app"}),
        json!({"action": "open_url", "udid": udid, "url": "https://example.com"}),
        json!({"action": "screenshot", "udid": udid}),
        json!({"action": "tap", "udid": udid, "x": 1, "y": 2}),
        json!({"action": "swipe", "udid": udid, "x1": 1, "y1": 2, "x2": 3, "y2": 4}),
        json!({"action": "type", "udid": udid, "text": "hi"}),
        json!({"action": "key", "udid": udid, "key": "return"}),
        json!({"action": "button", "udid": udid, "button": "home"}),
        json!({"action": "rotate", "udid": udid}),
        json!({"action": "fold", "udid": udid, "pose": "open"}),
    ]) {
        let operation: super::tool::Operation = serde_json::from_value(action.clone())
            .unwrap_or_else(|error| panic!("{action}: {error}"));
        let error = super::tool::run_authorized(
            operation,
            captures.path().to_owned(),
            "thread".into(),
            || Ok(()),
        )
        .await
        .expect_err(&action.to_string());
        assert_eq!(
            error.to_string(),
            "local simulators are only supported on macOS (Xcode / Android SDK) and Linux (Android SDK)",
            "{action}"
        );
    }
    // A `simctl` selector is never one device, on any system.
    let selector: super::tool::Operation =
        serde_json::from_value(json!({"action": "boot", "udid": "booted"})).unwrap();
    let refused = super::tool::run_authorized(
        selector,
        captures.path().to_owned(),
        "thread".into(),
        || Ok(()),
    )
    .await
    .unwrap_err();
    assert!(refused.to_string().contains("\"booted\""), "{refused}");
    // Nothing was saved for a screenshot that could not be taken.
    assert_eq!(std::fs::read_dir(captures.path()).unwrap().count(), 0);
}

/// Creates a scratch device, boots it, opens a session, taps a Settings row, scrolls, presses
/// home, types into Spotlight, and checks the screen changed at each step. Needs Xcode with an
/// iOS runtime and an "iPhone 17" device type. Set `RIVER_PILOT_SIMULATOR_TEST_FRAMES` to a directory
/// to keep the frames it checked.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "boots a scratch iOS simulator"]
fn simulator_session_drives_a_scratch_device() {
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{Cancel, Frame, Session, StreamOptions};

    struct Scratch(String);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = super::shutdown(&self.0, &Cancel::default());
            let _ = Command::new("/usr/bin/xcrun")
                .args(["simctl", "delete", &self.0])
                .status();
        }
    }

    let simctl = |args: &[&str]| {
        let output = Command::new("/usr/bin/xcrun")
            .arg("simctl")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "simctl {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let name = format!("River Pilot Simulator Test {}", uuid::Uuid::new_v4());
    let scratch = Scratch(simctl(&["create", &name, "iPhone 17"]));
    super::boot(&scratch.0, &Cancel::default()).unwrap();
    simctl(&["bootstatus", &scratch.0, "-b"]);
    let device = super::devices()
        .unwrap()
        .into_iter()
        .find(|device| device.udid == scratch.0)
        .unwrap();
    assert!(
        device.screen.is_some(),
        "a booted device reports its screen"
    );

    let session = Session::open(
        &scratch.0,
        StreamOptions {
            max_width: Some(600),
            fps: 30,
            quality: 0.7,
        },
    )
    .unwrap();
    let frames: Arc<Mutex<Vec<(Instant, Frame)>>> = Arc::default();
    let sink = Arc::clone(&frames);
    session.subscribe(Box::new(move |frame| {
        sink.lock().unwrap().push((Instant::now(), frame))
    }));
    let wait_for = |count: usize| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while frames.lock().unwrap().len() < count && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        frames.lock().unwrap().len()
    };
    assert!(wait_for(1) >= 1, "a first frame arrives");
    assert_eq!(frames.lock().unwrap()[0].1.width, 600);

    // Waits until no new frame has arrived for two seconds (the screen has settled), or 20
    // seconds when something keeps animating, such as a blinking caret.
    let settle = || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut last = (frames.lock().unwrap().len(), Instant::now());
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
            let count = frames.lock().unwrap().len();
            if count != last.0 {
                last = (count, Instant::now());
            } else if last.1.elapsed() > Duration::from_secs(2) {
                return;
            }
        }
    };
    simctl(&["launch", &scratch.0, "com.apple.Preferences"]);
    std::thread::sleep(Duration::from_secs(2));
    settle();
    let before = session.snapshot(&Cancel::default()).unwrap();
    assert_eq!((before.width, before.height), (1206, 2622));
    let seen = frames.lock().unwrap().len();

    // The first row of the Settings list (General on iOS 27) opens a new page.
    let screen = session.screen();
    session
        .tap(
            screen.width_pt / 2.0,
            screen.height_pt * 0.465,
            &Cancel::default(),
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    settle();
    let after = session.snapshot(&Cancel::default()).unwrap();
    assert!(
        frames.lock().unwrap().len() > seen,
        "the tap produced new frames"
    );
    assert_ne!(before.jpeg, after.jpeg, "the tap changed the screen");
    // Scrolling: count the frames delivered while the list moves.
    let start = Instant::now();
    for _ in 0..2 {
        session
            .swipe(
                (screen.width_pt / 2.0, screen.height_pt * 0.8),
                (screen.width_pt / 2.0, screen.height_pt * 0.3),
                0.8,
                &Cancel::default(),
            )
            .unwrap();
        session
            .swipe(
                (screen.width_pt / 2.0, screen.height_pt * 0.3),
                (screen.width_pt / 2.0, screen.height_pt * 0.8),
                0.8,
                &Cancel::default(),
            )
            .unwrap();
    }
    let elapsed = start.elapsed();
    let stamps: Vec<Instant> = frames
        .lock()
        .unwrap()
        .iter()
        .map(|(at, _)| *at)
        .filter(|at| *at >= start)
        .collect();
    let peak = stamps
        .iter()
        .map(|from| {
            stamps
                .iter()
                .filter(|at| **at >= *from && at.duration_since(*from) < Duration::from_secs(1))
                .count()
        })
        .max()
        .unwrap_or(0);
    println!(
        "scrolling: {} frames in {:.2} s ({:.1} fps), peak one-second window {peak} fps",
        stamps.len(),
        elapsed.as_secs_f64(),
        stamps.len() as f64 / elapsed.as_secs_f64()
    );
    assert!(stamps.len() > 10, "scrolling streams frames");

    // Home, then Spotlight's search field from a pull down, then typing and deleting.
    session
        .button(super::Button::Home, &Cancel::default())
        .unwrap();
    settle();
    let home = session.snapshot(&Cancel::default()).unwrap();
    assert_ne!(after.jpeg, home.jpeg, "home left Settings");
    session
        .swipe(
            (screen.width_pt / 2.0, screen.height_pt * 0.35),
            (screen.width_pt / 2.0, screen.height_pt * 0.7),
            0.4,
            &Cancel::default(),
        )
        .unwrap();
    settle();
    let spotlight = session.snapshot(&Cancel::default()).unwrap();
    session.text("River Pilot 42!", &Cancel::default()).unwrap();
    settle();
    let typed = session.snapshot(&Cancel::default()).unwrap();
    assert_ne!(spotlight.jpeg, typed.jpeg, "typing changed the screen");
    for _ in 0..4 {
        session.key(super::Key::Delete, &Cancel::default()).unwrap();
    }
    settle();
    let deleted = session.snapshot(&Cancel::default()).unwrap();
    assert_ne!(typed.jpeg, deleted.jpeg, "delete changed the screen");

    if let Some(dir) = std::env::var_os("RIVER_PILOT_SIMULATOR_TEST_FRAMES") {
        let dir = std::path::PathBuf::from(dir);
        let streamed = frames
            .lock()
            .unwrap()
            .last()
            .map(|(_, frame)| frame.jpeg.clone())
            .unwrap_or_default();
        for (file, jpeg) in [
            ("1_settings.jpg", &before.jpeg),
            ("2_tap_general.jpg", &after.jpeg),
            ("3_home.jpg", &home.jpeg),
            ("4_spotlight.jpg", &spotlight.jpeg),
            ("5_typed.jpg", &typed.jpeg),
            ("6_deleted.jpg", &deleted.jpeg),
            ("7_last_streamed_600w.jpg", &streamed),
        ] {
            std::fs::write(dir.join(file), jpeg).unwrap();
        }
    }

    // A restart: the kept session's input must fail, not report success, and the agent tool's
    // cached session must reopen on its own.
    // Taps write nothing; the captures folder is only for screenshots.
    let captures = std::env::temp_dir();
    let tap = |x: f64, y: f64| super::tool::Operation::Tap {
        udid: scratch.0.clone(),
        x: Some(x),
        y: Some(y),
        ref_id: None,
        resource_id: None,
        target_text: None,
        exact: None,
        if_interaction: None,
    };
    super::tool::execute(tap(10.0, 10.0), &captures, &Cancel::default()).unwrap();
    super::shutdown(&scratch.0, &Cancel::default()).unwrap();
    super::boot(&scratch.0, &Cancel::default()).unwrap();
    simctl(&["bootstatus", &scratch.0, "-b"]);
    let stale = session.tap(10.0, 10.0, &Cancel::default());
    println!("tap on a session kept across a restart: {stale:?}");
    assert!(
        matches!(
            stale,
            Err(super::Error::Device(_) | super::Error::Framework(_))
        ),
        "a session kept across a restart reports {stale:?}"
    );
    let stale_snapshot = session
        .snapshot(&Cancel::default())
        .map(|frame| (frame.width, frame.height));
    println!("snapshot on that session: {stale_snapshot:?}");
    assert!(
        stale_snapshot.is_err(),
        "a stale session's snapshot is an error"
    );
    let reopened = super::tool::execute(tap(10.0, 10.0), &captures, &Cancel::default());
    println!("tool tap after the restart: {reopened:?}");
    reopened.unwrap();
    drop(session);
}

#[test]
fn ps_elapsed_times_read_as_seconds() {
    use super::hid::elapsed_secs;
    assert_eq!(elapsed_secs("03:46"), Some(226));
    assert_eq!(elapsed_secs("01:00:05"), Some(3605));
    assert_eq!(elapsed_secs("02-00:32:12"), Some(2 * 86_400 + 32 * 60 + 12));
    assert_eq!(elapsed_secs("soon"), None);
}

#[cfg(target_os = "macos")]
#[test]
fn a_chrome_gives_the_screen_corner_inside_its_bezel() {
    let chrome = serde_json::json!({
        "images": {"sizing": {"leftWidth": 18}},
        "paths": {"simpleOutsideBorder": {"cornerRadiusX": 80, "cornerRadiusY": 80}},
    });
    assert_eq!(super::macos::chrome_corner_radius(&chrome), Some(62.0));
    assert_eq!(
        super::macos::chrome_corner_radius(&serde_json::json!({})),
        None
    );
}

/// Stopping a tool call drops its future. The blocking work behind it must see the cancel and
/// have ended by the time that drop returns: nothing may reach the device after the stop.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_call_cancels_its_work_and_waits_for_it() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let (started, start) = tokio::sync::oneshot::channel();
    let ended = Arc::new(AtomicBool::new(false));
    let work_ended = Arc::clone(&ended);
    let call = tokio::spawn(super::tool::blocking(move |cancel| {
        started.send(()).expect("the test waits for the start");
        // A gesture or a connect in progress: it waits, and only a cancel ends the wait early.
        let waited = cancel.sleep(Duration::from_secs(60));
        // Work after the cancel still counts: the drop waits for all of it.
        std::thread::sleep(Duration::from_millis(50));
        work_ended.store(true, Ordering::Release);
        Ok(waited?)
    }));
    start.await.expect("the work started");
    let stopped = Instant::now();
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    assert!(ended.load(Ordering::Acquire), "the work was still running");
    assert!(
        stopped.elapsed() < Duration::from_secs(10),
        "the cancel did not end the wait"
    );
}

#[test]
fn a_cancel_fails_what_starts_after_it() {
    let cancel = super::Cancel::default();
    cancel.check().unwrap();
    cancel.clone().cancel();
    assert!(matches!(cancel.check(), Err(super::Error::Canceled)));
    assert!(matches!(
        cancel.sleep(std::time::Duration::from_secs(60)),
        Err(super::Error::Canceled)
    ));
    assert!(matches!(
        super::simctl(&["list"], &cancel),
        Err(super::Error::Canceled | super::Error::Unsupported)
    ));
}

mod once_on_live {
    use std::cell::{Cell, RefCell};

    use super::super::Error;
    use super::super::tool::once_on_live;

    /// A stand-in session: which one it is, and whether its device still answers.
    struct Fake {
        name: &'static str,
        live: bool,
    }

    #[test]
    fn simulator_an_action_that_fails_partway_is_not_replayed() {
        let typed = RefCell::new(Vec::new());
        let reopened = Cell::new(false);
        let result = once_on_live(
            Fake {
                name: "kept",
                live: true,
            },
            |session| {
                assert!(session.live);
                Ok(())
            },
            || {
                reopened.set(true);
                Ok(Fake {
                    name: "fresh",
                    live: true,
                })
            },
            |session| {
                // Half the text goes out, then the device stops answering.
                typed.borrow_mut().push((session.name, "hel"));
                Err::<(), _>(Error::Device("the HID service stopped answering".into()))
            },
        );
        assert!(result.is_err());
        assert_eq!(
            *typed.borrow(),
            [("kept", "hel")],
            "typed once, never again"
        );
        assert!(!reopened.get());
    }

    #[test]
    fn simulator_a_kept_session_whose_device_restarted_is_replaced_before_anything_is_sent() {
        let acted = RefCell::new(Vec::new());
        let result = once_on_live(
            Fake {
                name: "kept",
                live: false,
            },
            |session| {
                if session.live {
                    Ok(())
                } else {
                    Err(Error::Device(
                        "the simulator's HID connection closed".into(),
                    ))
                }
            },
            || {
                Ok(Fake {
                    name: "fresh",
                    live: true,
                })
            },
            |session| {
                acted.borrow_mut().push(session.name);
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(*acted.borrow(), ["fresh"]);
    }

    #[test]
    fn simulator_a_canceled_check_neither_reopens_nor_acts() {
        let acted = Cell::new(false);
        let result = once_on_live(
            Fake {
                name: "kept",
                live: true,
            },
            |_| Err(Error::Canceled),
            || -> anyhow::Result<Fake> { panic!("a canceled call opens nothing") },
            |_| {
                acted.set(true);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!acted.get());
    }
}

#[test]
fn a_sleep_lasts_its_whole_duration_through_wakes_meant_for_other_waiters() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let cancel = super::Cancel::default();
    let stop = Arc::new(AtomicBool::new(false));
    let waker = {
        let cancel = cancel.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                cancel.wake();
                std::thread::yield_now();
            }
        })
    };
    let started = Instant::now();
    let slept = cancel.sleep(Duration::from_millis(200));
    let elapsed = started.elapsed();
    stop.store(true, Ordering::SeqCst);
    waker.join().unwrap();
    slept.unwrap();
    assert!(
        elapsed >= Duration::from_millis(200),
        "woke after {elapsed:?}"
    );
}

mod display {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use parking_lot::Mutex;

    use super::super::display::{
        DisplayPort, Fold, FoldDisplay, Folds, FrameCallback, NativeSizeReader, ScreenMetrics,
        StreamSlot, display_to_open, pick_port, powered_display, wrap_aspect_callback,
    };
    use super::super::{Frame, Screen};

    /// A stand-in display stream: the callbacks subscribed to it, and its framebuffer's size.
    struct FakeStream {
        attached: Mutex<Vec<FrameCallback>>,
        native_size: Arc<Mutex<Option<(u32, u32)>>>,
    }

    impl FakeStream {
        fn new(native_size: Option<(u32, u32)>) -> Self {
            Self {
                attached: Mutex::new(Vec::new()),
                native_size: Arc::new(Mutex::new(native_size)),
            }
        }

        fn native_size(&self) -> Option<(u32, u32)> {
            *self.native_size.lock()
        }

        fn native_size_reader(&self) -> NativeSizeReader {
            let size = Arc::clone(&self.native_size);
            Arc::new(move || *size.lock())
        }

        fn set_native_size(&self, size: Option<(u32, u32)>) {
            *self.native_size.lock() = size;
        }

        /// Sends every subscriber a `width` by `height` frame.
        fn emit(&self, width: u32, height: u32) {
            let callbacks = self.attached.lock().clone();
            for callback in callbacks {
                callback(Frame {
                    jpeg: vec![1, 2, 3],
                    width,
                    height,
                });
            }
        }
    }

    /// Subscribes `callback` to `stream` as the macOS session does: `metrics` sees each frame
    /// first.
    fn attach(metrics: &Arc<ScreenMetrics>) -> impl FnMut(u64, &FakeStream, FrameCallback) + use<> {
        let metrics = Arc::clone(metrics);
        move |generation, stream, callback| {
            let wrapped = wrap_aspect_callback(
                generation,
                Arc::clone(&metrics),
                stream.native_size_reader(),
                callback,
            );
            stream.attached.lock().push(wrapped);
        }
    }

    fn counter() -> (FrameCallback, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&count);
        (
            Arc::new(move |_| {
                counted.fetch_add(1, Ordering::AcqRel);
            }),
            count,
        )
    }

    /// A subscriber stays on whichever display shows, however its subscribe and a fold's
    /// switch interleave; the stream switched away from is handed back with nothing more
    /// attached to it.
    #[test]
    fn simulator_a_subscriber_follows_the_display_a_fold_switches_to() {
        for subscribe_first in [true, false] {
            let slot = Arc::new(StreamSlot::new(FakeStream::new(Some((1179, 2556)))));
            let (callback, delivered) = counter();
            let subscribing = Arc::clone(&slot);
            let subscribe = move || {
                assert!(subscribing.subscribe_with(callback, |_, stream, callback| {
                    stream.attached.lock().push(callback);
                }));
            };
            let switching = Arc::clone(&slot);
            let switch = move || {
                switching
                    .replace_with(
                        FakeStream::new(Some((2208, 1948))),
                        |_, _| {},
                        |_, stream, callback| stream.attached.lock().push(callback),
                    )
                    .ok()
                    .expect("an open slot switches")
            };
            let old = if subscribe_first {
                std::thread::spawn(subscribe).join().unwrap();
                std::thread::spawn(switch).join().unwrap()
            } else {
                let old = std::thread::spawn(switch).join().unwrap();
                std::thread::spawn(subscribe).join().unwrap();
                old
            };
            slot.with_stream(|generation, stream| {
                assert_eq!(generation, 2);
                stream.emit(100, 200);
            });
            assert_eq!(delivered.load(Ordering::Acquire), 1, "{subscribe_first}");
            // A stream switched away from gets no subscriber after the switch.
            old.emit(100, 200);
            let expected = usize::from(subscribe_first) + 1;
            assert_eq!(
                delivered.load(Ordering::Acquire),
                expected,
                "{subscribe_first}"
            );
        }
    }

    /// A closed slot keeps no subscriber and refuses a switch, handing its stream back.
    #[test]
    fn simulator_a_closed_session_takes_no_subscriber_and_no_switch() {
        let slot = StreamSlot::new(FakeStream::new(None));
        let stopped = AtomicUsize::new(0);
        slot.close_with(|_| {
            stopped.fetch_add(1, Ordering::AcqRel);
        });
        assert_eq!(stopped.load(Ordering::Acquire), 1);
        assert!(slot.is_closed());
        let (callback, _) = counter();
        assert!(!slot.subscribe_with(callback, |_, _, _| panic!("attached to a closed slot")));
        assert!(
            slot.replace_with(
                FakeStream::new(None),
                |_, _| panic!("swapped"),
                |_, _, _| {}
            )
            .is_err()
        );
    }

    /// Unfolding onto a display whose framebuffer has not arrived keeps the old screen until
    /// that display's size shows; a late frame of the display switched away from changes
    /// nothing. Without a subscriber, reading the framebuffer's size refreshes it too.
    #[test]
    fn simulator_a_display_switched_to_takes_its_framebuffers_size_once_it_arrives() {
        let cover = Screen::from_pixels(1179, 2556, 3.0);
        let metrics = Arc::new(ScreenMetrics::new(cover, false));
        let slot = StreamSlot::new(FakeStream::new(Some((1179, 2556))));
        let seen: Arc<Mutex<Vec<Screen>>> = Arc::default();
        let (seen_by, measured) = (Arc::clone(&seen), Arc::clone(&metrics));
        let pane: FrameCallback = Arc::new(move |_| seen_by.lock().push(measured.get()));
        assert!(slot.subscribe_with(pane, attach(&metrics)));

        // Unfolded before the inner display has a framebuffer.
        let cover_stream = slot
            .replace_with(
                FakeStream::new(None),
                |generation, stream| metrics.on_display_switch(generation, stream.native_size()),
                attach(&metrics),
            )
            .ok()
            .unwrap();
        assert!(metrics.needs_native_refresh());
        assert_eq!(
            (metrics.get().width_px, metrics.get().height_px),
            (1179, 2556)
        );

        // A late frame of the cover's stream is ignored, and never reaches the pane: it would
        // turn the pane's picture back to the cover.
        seen.lock().clear();
        cover_stream.emit(360, 780);
        assert!(metrics.needs_native_refresh());
        assert!(
            seen.lock().is_empty(),
            "a frame of the display switched away from reached the pane"
        );

        // The inner display's framebuffer arrives, and its first (scaled) frame with it: the
        // subscriber already sees the inner display's own size.
        seen.lock().clear();
        slot.with_stream(|_, stream| {
            stream.set_native_size(Some((2208, 1948)));
            stream.emit(720, 635);
        });
        assert!(!metrics.needs_native_refresh());
        let seen = seen.lock().clone();
        assert_eq!(seen.len(), 1);
        assert_eq!((seen[0].width_px, seen[0].height_px), (2208, 1948));
        assert!((seen[0].width_pt - 736.0).abs() < 0.01);

        // Folded back without a subscriber's frame: the size read off the stream refreshes it.
        let inner_stream = slot
            .replace_with(
                FakeStream::new(None),
                |generation, stream| metrics.on_display_switch(generation, stream.native_size()),
                |_, _, _| {},
            )
            .ok()
            .unwrap();
        drop(inner_stream);
        assert!(metrics.needs_native_refresh());
        let (generation, size) = slot.with_stream(|generation, stream| {
            stream.set_native_size(Some((1179, 2556)));
            (generation, stream.native_size())
        });
        assert_eq!(generation, 3);
        let (width, height) = size.unwrap();
        // A size of an older generation changes nothing.
        metrics.apply_native_size(generation - 1, 1, 1);
        assert!(metrics.needs_native_refresh());
        metrics.apply_native_size(generation, width, height);
        assert!(!metrics.needs_native_refresh());
        assert_eq!(
            (metrics.get().width_px, metrics.get().height_px),
            (1179, 2556)
        );
    }

    /// A device that turns sends frames the other way round, and its screen turns with them,
    /// keeping its scale and corners; a square frame says nothing.
    #[test]
    fn simulator_the_screen_turns_with_its_frames() {
        let portrait = Screen {
            corner_radius_pt: Some(55.0),
            ..Screen::from_pixels(1206, 2622, 3.0)
        };
        let metrics = ScreenMetrics::new(portrait.clone(), false);
        metrics.on_frame(1, None, 900, 414);
        let landscape = metrics.get();
        assert_eq!((landscape.width_px, landscape.height_px), (2622, 1206));
        assert_eq!((landscape.width_pt, landscape.height_pt), (874.0, 402.0));
        assert_eq!(landscape.corner_radius_pt, Some(55.0));
        metrics.on_frame(1, None, 500, 500);
        assert_eq!(metrics.get(), landscape);
        metrics.apply_native_size(1, 1206, 2622);
        assert_eq!(metrics.get(), portrait);
        // A frame of another stream is not this one's.
        metrics.on_frame(2, None, 900, 414);
        assert_eq!(metrics.get(), portrait);
    }

    /// A display port as `simctl io enumerate` lists it: its class, size, whether it has a
    /// framebuffer, and its power state.
    fn port(class: u16, size: (u32, u32), surface: bool, power: Option<i32>) -> DisplayPort {
        DisplayPort {
            class,
            size: Some(size),
            surface,
            power,
        }
    }

    /// iPhone Duo's display ports on Xcode 27.2, in CoreSimulator's order: three external slots
    /// without a framebuffer, and two built-in displays of class 0, the inner one first; every
    /// one says it is on.
    fn duo_ports() -> Vec<DisplayPort> {
        vec![
            port(1, (7680, 4320), false, Some(1)),
            port(1, (720, 480), false, Some(1)),
            port(0, (2007, 2853), true, Some(1)),
            port(1, (720, 480), false, Some(1)),
            port(0, (1398, 2034), true, Some(1)),
        ]
    }

    /// The Duo's main screen, from its device type: the cover's.
    const DUO_MAIN: Option<(u32, u32)> = Some((1398, 2034));

    /// A foldable's cover is the built-in display of its main screen's size, whichever comes
    /// first, and its inner display the other built-in one; an external slot is never taken.
    #[test]
    fn simulator_a_duo_shows_its_cover_and_inner_displays_not_the_first_or_an_external_one() {
        let ports = duo_ports();
        assert_eq!(pick_port(&ports, FoldDisplay::Cover, DUO_MAIN), Some(4));
        assert_eq!(pick_port(&ports, FoldDisplay::Inner, DUO_MAIN), Some(2));
        // Its main screen turned the other way round names the same display.
        assert_eq!(
            pick_port(&ports, FoldDisplay::Cover, Some((2034, 1398))),
            Some(4)
        );
        // A cover whose framebuffer has not arrived is taken at its default size, and so is an
        // inner display: both are built in, and their framebuffers come as they start.
        let mut starting = duo_ports();
        starting[4].surface = false;
        assert_eq!(pick_port(&starting, FoldDisplay::Cover, DUO_MAIN), Some(4));
        let mut inner_starting = duo_ports();
        inner_starting[2].surface = false;
        assert_eq!(
            pick_port(&inner_starting, FoldDisplay::Inner, DUO_MAIN),
            Some(2)
        );
        // An external display of the main screen's size, even with a framebuffer and listed
        // first, is neither the cover nor the inner display.
        let mut external_first = duo_ports();
        external_first.insert(0, port(1, (1398, 2034), true, Some(1)));
        assert_eq!(
            pick_port(&external_first, FoldDisplay::Cover, DUO_MAIN),
            Some(5)
        );
        assert_eq!(
            pick_port(&external_first, FoldDisplay::Inner, DUO_MAIN),
            Some(3)
        );
        // Without a main screen to match, the first built-in display stands in.
        assert_eq!(pick_port(&ports, FoldDisplay::Cover, None), Some(2));
        assert_eq!(pick_port(&ports, FoldDisplay::Inner, None), Some(4));
    }

    /// A device with one built-in display shows it, and has no inner display to fold to: an
    /// external slot without a framebuffer never stands in for one; one with a framebuffer
    /// does (a foldable that lists its inner display apart from its built-in one).
    #[test]
    fn simulator_a_display_without_a_framebuffer_is_never_shown_in_place_of_an_inner_one() {
        let iphone = vec![
            port(1, (7680, 4320), false, None),
            port(0, (1206, 2622), true, None),
            port(1, (720, 480), false, None),
        ];
        let main = Some((1206, 2622));
        assert_eq!(pick_port(&iphone, FoldDisplay::Cover, main), Some(1));
        assert_eq!(pick_port(&iphone, FoldDisplay::Inner, main), None);
        let apart = vec![
            port(1, (720, 480), false, None),
            port(0, (1179, 2556), true, None),
            port(1, (2208, 1948), true, None),
        ];
        let main = Some((1179, 2556));
        assert_eq!(pick_port(&apart, FoldDisplay::Inner, main), Some(2));
        // No built-in display at all: the first with a framebuffer is the main one.
        let external = vec![
            port(1, (720, 480), false, None),
            port(1, (1179, 2556), true, None),
        ];
        assert_eq!(pick_port(&external, FoldDisplay::Cover, main), Some(1));
        assert_eq!(pick_port(&external, FoldDisplay::Inner, main), None);
    }

    /// A session opened on a display it cannot find shows the cover, and says so, so a later
    /// look at the fold still switches it to the inner display once that is there.
    #[test]
    fn simulator_a_session_that_falls_back_to_the_cover_says_it_shows_the_cover() {
        let ports = duo_ports();
        assert_eq!(
            display_to_open(&ports, FoldDisplay::Inner, DUO_MAIN),
            Some((FoldDisplay::Inner, 2))
        );
        assert_eq!(
            display_to_open(&ports, FoldDisplay::Cover, DUO_MAIN),
            Some((FoldDisplay::Cover, 4))
        );
        // The inner display not there yet.
        let starting: Vec<DisplayPort> = duo_ports()
            .into_iter()
            .filter(|port| port.size != Some((2007, 2853)))
            .collect();
        assert_eq!(
            display_to_open(&starting, FoldDisplay::Inner, DUO_MAIN),
            Some((FoldDisplay::Cover, 3))
        );
        assert_eq!(display_to_open(&[], FoldDisplay::Cover, DUO_MAIN), None);
    }

    /// Which display is on follows the two displays' power states where they differ; where they
    /// say the same (every port of a Duo on Xcode 27.2) or say nothing, they tell nothing.
    #[test]
    fn simulator_a_fold_is_followed_only_where_the_displays_power_states_differ() {
        assert_eq!(powered_display(&duo_ports(), DUO_MAIN), None);
        let mut folded = duo_ports();
        folded[2].power = Some(0);
        assert_eq!(powered_display(&folded, DUO_MAIN), Some(FoldDisplay::Cover));
        let mut open = duo_ports();
        open[4].power = Some(0);
        assert_eq!(powered_display(&open, DUO_MAIN), Some(FoldDisplay::Inner));
        let mut silent = folded;
        silent[4].power = None;
        assert_eq!(powered_display(&silent, DUO_MAIN), None);
        let iphone = vec![port(0, (1206, 2622), true, Some(1))];
        assert_eq!(powered_display(&iphone, Some((1206, 2622))), None);
    }

    /// The fold a process set is kept per device and boot, whatever the UDID's case, until a
    /// listing sees the device off.
    #[test]
    fn simulator_a_fold_is_forgotten_once_its_device_is_seen_off() {
        let udid = "0D8C2A5E-F01D-4E57-8000-000000000001";
        let fold = Fold {
            angle: 110.0,
            display: FoldDisplay::Inner,
        };
        let folds = Folds::default();
        let boot = Some("ios-boot:7");
        folds.remember_in(None, &udid.to_ascii_lowercase(), fold, boot);
        assert_eq!(folds.get_in(None, udid, boot), Some(fold));
        assert_eq!(
            folds.seen_in(None, udid, true, || boot.map(str::to_owned)),
            Some(fold)
        );
        assert_eq!(folds.get_in(None, udid, boot), Some(fold));
        assert_eq!(folds.seen_in(None, udid, false, || unreachable!()), None);
        assert_eq!(folds.get_in(None, udid, boot), None);
        assert_eq!(
            folds.seen_in(None, udid, true, || boot.map(str::to_owned)),
            None
        );
        // A fold set where its boot could not be told stands for whatever boot cannot be told.
        folds.remember_in(None, udid, fold, None);
        assert_eq!(folds.get_in(None, udid, None), Some(fold));
        assert_eq!(folds.get_in(None, udid, boot), None);
    }

    /// A fold one process sets is followed by another that shares folds (the window and the
    /// daemon its agents run in), through one private file keyed by canonical UDID, in the boot
    /// it was set in: never in a later boot, which forgets it.
    #[test]
    fn simulator_a_fold_is_shared_between_processes_for_its_boot() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(crate::simulator::FOLD_FILE);
        let (window, daemon) = (Folds::default(), Folds::default());
        let (duo, other) = (
            "0D8C2A5E-F01D-4E57-8000-000000000002",
            "0D8C2A5E-F01D-4E57-8000-000000000003",
        );
        let open = Fold {
            angle: 180.0,
            display: FoldDisplay::Inner,
        };
        let closed = Fold {
            angle: 0.0,
            display: FoldDisplay::Cover,
        };
        let boot = Some("ios-boot:41");
        window.remember_in(Some(&file), &duo.to_ascii_lowercase(), open, boot);
        daemon.remember_in(Some(&file), other, closed, Some("ios-boot:42"));
        assert_eq!(daemon.get_in(Some(&file), duo, boot), Some(open));
        assert_eq!(
            std::fs::symlink_metadata(&file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved[duo]["bootInstance"], "ios-boot:41");
        assert_eq!(saved[duo]["display"], "inner");
        // The daemon folds it closed: the window follows, over its own fold.
        daemon.remember_in(Some(&file), duo, closed, boot);
        assert_eq!(window.get_in(Some(&file), duo, boot), Some(closed));
        assert_eq!(
            window.seen_in(Some(&file), duo, true, || boot.map(str::to_owned)),
            Some(closed)
        );
        // Started again: neither the shared fold nor the window's own is followed, and a
        // listing forgets both.
        let again = Some("ios-boot:99");
        assert_eq!(window.get_in(Some(&file), duo, again), None);
        assert_eq!(daemon.get_in(Some(&file), duo, again), None);
        assert_eq!(
            window.seen_in(Some(&file), duo, true, || again.map(str::to_owned)),
            None
        );
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(saved.get(duo).is_none(), "{saved}");
        assert_eq!(saved[other]["angle"], 0.0);
        // A listing whose boot cannot be told forgets nothing; one that sees it off does, and
        // the file goes once it holds no fold.
        assert_eq!(daemon.seen_in(Some(&file), other, true, || None), None);
        assert!(file.exists());
        assert_eq!(daemon.seen_in(Some(&file), other, false, || None), None);
        assert!(!file.exists());
    }
}

/// `xcrun devicectl device orientation rotate`, run through a fake `xcrun` in a folder of its
/// own; each fake ends when its folder is gone.
mod rotate_ios {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::super::{Cancel, Error, FOLDABLE_ROTATION, RotationDirection, rotate_ios};
    use crate::simulator::android::tests::{EVENT_WAIT, ends, read_pid, wait_for};

    /// A fake `xcrun` running `body` (`$dir` is its folder), in a new folder.
    fn fake_xcrun(body: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let xcrun = dir.path().join("xcrun");
        std::fs::write(
            &xcrun,
            format!("#!/bin/sh\ndir=$(dirname \"$0\")\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&xcrun, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, xcrun)
    }

    fn args(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("args")).unwrap()
    }

    #[test]
    fn simulator_an_ios_device_rotates_through_devicectl() {
        let (dir, xcrun) = fake_xcrun("echo \"$@\" > \"$dir/args\"");
        let udid = "6F1D3E52-8E3C-4C5D-9F00-ABCDEF012345";
        rotate_ios(
            &xcrun,
            udid,
            false,
            RotationDirection::Right,
            &Cancel::default(),
        )
        .unwrap();
        assert_eq!(
            args(dir.path()),
            format!("devicectl device orientation rotate --device {udid} right\n")
        );
        rotate_ios(
            &xcrun,
            udid,
            false,
            RotationDirection::Left,
            &Cancel::default(),
        )
        .unwrap();
        assert!(args(dir.path()).ends_with(" left\n"));
    }

    /// iPhone Duo turns with its fold: rotating it says so, and runs nothing.
    #[test]
    fn simulator_a_foldable_ios_device_is_not_rotated() {
        let (dir, xcrun) = fake_xcrun("echo \"$@\" > \"$dir/args\"");
        for direction in [RotationDirection::Right, RotationDirection::Left] {
            assert_eq!(
                rotate_ios(&xcrun, "U", true, direction, &Cancel::default()),
                Err(Error::Input(FOLDABLE_ROTATION.into()))
            );
        }
        assert!(!dir.path().join("args").exists(), "devicectl ran");
        assert!(FOLDABLE_ROTATION.contains("turns with its fold"));
    }

    #[test]
    fn simulator_a_failed_rotation_says_what_devicectl_said() {
        let (_dir, xcrun) = fake_xcrun("echo 'orientation is not supported' >&2; exit 1");
        assert_eq!(
            rotate_ios(
                &xcrun,
                "U",
                false,
                RotationDirection::Right,
                &Cancel::default()
            ),
            Err(Error::Device(
                "xcrun devicectl device orientation rotate failed: orientation is not supported"
                    .into()
            ))
        );
        let canceled = Cancel::default();
        canceled.cancel();
        assert_eq!(
            rotate_ios(&xcrun, "U", false, RotationDirection::Right, &canceled),
            Err(Error::Canceled)
        );
    }

    /// A rotation that does not end is bounded by its cancel alone: the cancel ends it at once,
    /// and its whole group with it.
    #[test]
    fn simulator_a_canceled_rotation_kills_its_whole_group() {
        let (dir, xcrun) = fake_xcrun(
            "(while [ -d \"$dir\" ]; do sleep 0.05; done) &\n\
             echo $! > \"$dir/child.tmp\" && mv \"$dir/child.tmp\" \"$dir/child.pid\"\n\
             while [ -d \"$dir\" ]; do sleep 0.05; done",
        );
        let cancel = Cancel::default();
        let (done, rotated) = std::sync::mpsc::channel();
        let rotating = cancel.clone();
        std::thread::spawn(move || {
            let _ = done.send(rotate_ios(
                &xcrun,
                "U",
                false,
                RotationDirection::Left,
                &rotating,
            ));
        });
        let pid_file = dir.path().join("child.pid");
        wait_for("the rotation to start its background process", || {
            pid_file.exists()
        });
        cancel.cancel();
        assert_eq!(
            rotated.recv_timeout(EVENT_WAIT),
            Ok(Err(Error::Canceled)),
            "the cancel did not end the rotation"
        );
        assert!(
            ends(read_pid(&pid_file)),
            "the canceled rotation's background process lived on"
        );
        assert!(EVENT_WAIT <= Duration::from_secs(5));
    }

    /// A rotation is bounded by its cancel alone, so one whose cancel no thread can watch is not
    /// left to run: its group is killed at once, and it fails.
    #[test]
    fn simulator_a_rotation_whose_cancel_cannot_be_watched_is_not_left_running() {
        let (dir, xcrun) = fake_xcrun("while [ -d \"$dir\" ]; do sleep 0.05; done");
        let (done, rotated) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            crate::simulator::NO_CANCEL_WATCHER.with(|refused| refused.set(true));
            let _ = done.send(rotate_ios(
                &xcrun,
                "U",
                false,
                RotationDirection::Right,
                &Cancel::default(),
            ));
        });
        let result = rotated.recv_timeout(EVENT_WAIT);
        // Ends a rotation left running, so the thread above ends too.
        drop(dir);
        assert!(
            matches!(&result, Ok(Err(Error::Device(message)))
                if message.contains("no thread could start to watch for its cancel")),
            "{result:?}"
        );
    }

    /// A process devicectl leaves behind outside its group, holding the output devicectl was
    /// given, does not hold the rotation: devicectl's output goes nowhere. The fake devicectl
    /// ends only once that process has left its group, so killing the group cannot reach it.
    #[test]
    fn simulator_a_rotation_ends_with_devicectl_whatever_it_leaves_behind() {
        let (dir, xcrun) = fake_xcrun(
            "perl -MPOSIX -e 'setsid(); exec @ARGV' sh -c \
             ': > \"$0/left\"; while [ -d \"$0\" ]; do sleep 0.05; done' \"$dir\" 2>/dev/null &\n\
             echo $! > \"$dir/left.tmp\" && mv \"$dir/left.tmp\" \"$dir/left.pid\"\n\
             while [ -d \"$dir\" ] && [ ! -e \"$dir/left\" ]; do sleep 0.01; done",
        );
        let (done, rotated) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(rotate_ios(
                &xcrun,
                "U",
                false,
                RotationDirection::Right,
                &Cancel::default(),
            ));
        });
        let result = rotated.recv_timeout(EVENT_WAIT);
        let left = read_pid(&dir.path().join("left.pid"));
        // Ends what it left behind.
        drop(dir);
        assert_eq!(
            result,
            Ok(Ok(())),
            "the rotation waited on what devicectl left"
        );
        assert!(
            ends(left),
            "what devicectl left did not end with its folder"
        );
    }
}
