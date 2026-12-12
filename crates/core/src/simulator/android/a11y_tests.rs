//! Tier 1 (pure-Rust tree, ref, diff, hash, and selector tests) and Tier 2 (hermetic fake-ADB
//! protocol, security, slow/failed backend fault injection, and idle `UiAutomation` release tests).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::a11y::{
    HELPER_START_TIMEOUT, HelperClient, HelperSecret, HelperTarget, inspect_with_target,
    paste_text_ephemeral, paste_text_with_target, release_device, resolve_and_optionally_click,
    set_slot_idle_timeout, verify_interaction_hash_with_target,
};
use super::a11y_tree::{
    RawCapture, RawNode, RawWindow, RefTracker, SelectorError, SelectorQuery, resolve_selector,
};
use super::adb_client::{AdbClient, AdbEndpoint};
use crate::simulator::{Cancel, Error, Screen};

fn sample_screen() -> Screen {
    Screen::from_pixels(1080, 2400, 2.5) // 432 x 960 dp
}

fn make_window(id: i32, kind: i32, layer: i32, pkg: &str, b: [i32; 4]) -> RawWindow {
    RawWindow {
        id,
        kind,
        layer,
        active: kind == 1,
        focused: kind == 1,
        pkg: Some(pkg.to_owned()),
        title: None,
        b,
    }
}

#[allow(clippy::too_many_arguments)]
fn make_node(
    w: i32,
    p: i32,
    sn: i64,
    pkg: &str,
    cls: &str,
    rid: Option<&str>,
    txt: Option<&str>,
    b: [i32; 4],
    f: &str,
) -> RawNode {
    RawNode {
        w,
        p,
        sn,
        pkg: Some(pkg.to_owned()),
        cls: Some(cls.to_owned()),
        rid: rid.map(ToOwned::to_owned),
        txt: txt.map(ToOwned::to_owned),
        txt_len: txt.map(|s| s.chars().count()),
        desc: None,
        hint: None,
        st: None,
        rd: None,
        b,
        f: f.to_owned(),
        a: Vec::new(),
        rng: None,
    }
}

#[test]
fn container_label_absorption_and_compose_role_promotion() {
    let screen = sample_screen();
    // Node 0: root layout
    // Node 1: clickable unlabeled Settings row containing inert title (2), subtitle (3), AND a
    //         separate actionable Compose Switch (4) whose child (5) carries `rd: "Switch"`.
    let mut compose_switch = make_node(
        10,
        1,
        500,
        "com.android.settings",
        "android.view.View",
        Some("com.android.settings:id/dark_toggle"),
        None,
        [850, 220, 1020, 340],
        "Veck",
    );
    compose_switch.st = Some("Off".into());
    let mut switch_role_child = make_node(
        10,
        4,
        501,
        "com.android.settings",
        "android.view.View",
        None,
        None,
        [850, 220, 1020, 340],
        "Ve",
    );
    switch_role_child.rd = Some("Switch".into());

    let raw = RawCapture {
        ok: true,
        error: None,
        windows: vec![
            // Top status bar chrome (should be stripped)
            make_window(1, 3, 10, "com.android.systemui", [0, 0, 1080, 60]),
            make_window(10, 1, 5, "com.android.settings", [0, 0, 1080, 2400]),
        ],
        nodes: vec![
            make_node(
                10,
                -1,
                100,
                "com.android.settings",
                "android.widget.FrameLayout",
                None,
                None,
                [0, 60, 1080, 2400],
                "Ve",
            ),
            make_node(
                10,
                0,
                200,
                "com.android.settings",
                "android.widget.LinearLayout",
                Some("com.android.settings:id/display_row"),
                None,
                [0, 200, 1080, 360],
                "Vec",
            ),
            make_node(
                10,
                1,
                201,
                "com.android.settings",
                "android.widget.TextView",
                None,
                Some("Display & touch"),
                [40, 220, 600, 280],
                "Ve",
            ),
            make_node(
                10,
                1,
                202,
                "com.android.settings",
                "android.widget.TextView",
                None,
                Some("Dark theme, font size"),
                [40, 285, 700, 340],
                "Ve",
            ),
            compose_switch,
            switch_role_child,
            // Status bar clock in window 1 (must be stripped)
            make_node(
                1,
                -1,
                999,
                "com.android.systemui",
                "android.widget.TextView",
                None,
                Some("9:41"),
                [20, 10, 140, 50],
                "Ve",
            ),
        ],
    };

    let mut tracker = RefTracker::default();
    let snap = tracker.normalize(&raw, &screen, Some(42), false, false, None);

    assert_eq!(snap.foreground_app.as_deref(), Some("com.android.settings"));
    assert_eq!(snap.elements.len(), 2, "{:#?}", snap.elements);

    let row = &snap.elements[0];
    assert_eq!(row.ref_id, "@e1");
    assert_eq!(row.role, "button");
    assert_eq!(row.label.as_deref(), Some("Display & touch"));
    assert_eq!(row.hint.as_deref(), Some("Dark theme, font size"));

    let sw = &snap.elements[1];
    assert_eq!(sw.ref_id, "@e2");
    assert_eq!(sw.role, "switch");
    assert!(!sw.checked);
    assert_eq!(sw.value.as_deref(), Some("Off"));
}

#[test]
fn ime_occlusion_strips_keys_and_refuses_tap_under_keyboard() {
    let screen = sample_screen();
    let mut nodes = vec![
        make_node(
            10,
            -1,
            1,
            "ai.river.pilot.sample",
            "android.widget.LinearLayout",
            None,
            None,
            [0, 0, 1080, 2400],
            "Ve",
        ),
        make_node(
            10,
            0,
            2,
            "ai.river.pilot.sample",
            "android.widget.EditText",
            Some("ai.river.pilot.sample:id/email_input"),
            Some("alice@example.com"),
            [50, 200, 1030, 340],
            "VeEfF",
        ),
        // Bottom Submit button sits at y=1800..1950 px, which is covered by IME (y=1500..2400 px).
        // Note: Android clears 'V' on covered nodes, so test that without 'V' it is still kept as underKeyboard!
        make_node(
            10,
            0,
            3,
            "ai.river.pilot.sample",
            "android.widget.Button",
            Some("ai.river.pilot.sample:id/submit_btn"),
            Some("Submit"),
            [100, 1800, 980, 1950],
            "ec",
        ),
    ];
    // Add 30 IME key buttons in window 20 (TYPE_INPUT_METHOD = 2).
    nodes.push(make_node(
        20,
        -1,
        50,
        "com.google.android.inputmethod.latin",
        "android.inputmethodservice.SoftInputWindow",
        None,
        None,
        [0, 1500, 1080, 2400],
        "Ve",
    ));
    for i in 0..30 {
        nodes.push(make_node(
            20,
            3,
            60 + i,
            "com.google.android.inputmethod.latin",
            "android.widget.Button",
            None,
            Some(&format!("k{i}")),
            [
                (i as i32 % 10) * 100,
                1600 + (i as i32 / 10) * 200,
                ((i as i32 % 10) + 1) * 100,
                1780 + (i as i32 / 10) * 200,
            ],
            "Vec",
        ));
    }

    let raw = RawCapture {
        ok: true,
        error: None,
        windows: vec![
            make_window(
                20,
                2,
                20,
                "com.google.android.inputmethod.latin",
                [0, 1500, 1080, 2400],
            ),
            make_window(10, 1, 5, "ai.river.pilot.sample", [0, 0, 1080, 2400]),
        ],
        nodes,
    };

    let mut tracker = RefTracker::default();
    let snap = tracker.normalize(&raw, &screen, Some(7), false, false, None);
    assert!(snap.keyboard_shown);
    assert_eq!(
        snap.elements.len(),
        2,
        "IME keys must not bloat elements: {:#?}",
        snap.elements
    );
    assert!(!snap.elements[0].under_keyboard);
    assert!(snap.elements[1].under_keyboard);

    let err = resolve_selector(
        &SelectorQuery {
            resource_id: Some("submit_btn"),
            require_enabled: true,
            ..Default::default()
        },
        &snap,
        tracker.last_elements(),
    )
    .unwrap_err();
    assert!(
        matches!(err, SelectorError::UnderKeyboard(_)),
        "expected UnderKeyboard refusal, got {err:?}"
    );
}

#[test]
fn permission_alert_surfaces_in_alerts_and_preserves_app_package() {
    let screen = sample_screen();
    let raw = RawCapture {
        ok: true,
        error: None,
        windows: vec![
            make_window(
                30,
                1,
                15,
                "com.google.android.permissioncontroller",
                [80, 800, 1000, 1600],
            ),
            make_window(10, 1, 5, "ai.river.pilot.sample", [0, 0, 1080, 2400]),
        ],
        nodes: vec![
            make_node(
                30,
                -1,
                1,
                "com.google.android.permissioncontroller",
                "android.widget.LinearLayout",
                None,
                None,
                [80, 800, 1000, 1600],
                "Ve",
            ),
            make_node(
                30,
                0,
                2,
                "com.google.android.permissioncontroller",
                "android.widget.TextView",
                Some("com.android.permissioncontroller:id/permission_message"),
                Some("Allow Sample\u{200A}App to record audio?"),
                [120, 860, 960, 980],
                "Ve",
            ),
            make_node(
                30,
                0,
                3,
                "com.google.android.permissioncontroller",
                "android.widget.Button",
                Some("com.android.permissioncontroller:id/permission_deny_button"),
                Some("Don\u{2019}t allow"),
                [120, 1300, 960, 1440],
                "Vec",
            ),
            make_node(
                10,
                -1,
                10,
                "ai.river.pilot.sample",
                "android.widget.FrameLayout",
                None,
                Some("Home Screen"),
                [0, 0, 1080, 2400],
                "Ve",
            ),
        ],
    };

    let mut tracker = RefTracker::default();
    let snap = tracker.normalize(&raw, &screen, Some(99), false, false, None);
    assert_eq!(
        snap.foreground_app.as_deref(),
        Some("ai.river.pilot.sample")
    );
    assert_eq!(snap.alerts.len(), 1);
    assert_eq!(snap.alerts[0].title, "Allow Sample App to record audio?");

    // Curly apostrophe + case-insensitive selector matches "Don’t allow".
    let deny = resolve_selector(
        &SelectorQuery {
            text: Some("don't allow"),
            exact: true,
            require_enabled: true,
            ..Default::default()
        },
        &snap,
        tracker.last_elements(),
    )
    .unwrap();
    assert_eq!(
        deny.resource_id.as_deref(),
        Some("com.android.permissioncontroller:id/permission_deny_button")
    );
}

#[test]
fn recyclerview_scroll_recycling_mints_new_refs_while_dual_hashes_ignore_tickers() {
    let screen = sample_screen();
    let make_list_tree =
        |ticker: &str, row_label: &str, row_y: i32, toggle_checked: bool| RawCapture {
            ok: true,
            error: None,
            windows: vec![make_window(
                10,
                1,
                5,
                "ai.river.pilot.sample",
                [0, 0, 1080, 2400],
            )],
            nodes: vec![
                make_node(
                    10,
                    -1,
                    1,
                    "ai.river.pilot.sample",
                    "android.widget.LinearLayout",
                    None,
                    None,
                    [0, 0, 1080, 2400],
                    "Ve",
                ),
                // Inert live stopwatch ticker
                make_node(
                    10,
                    0,
                    2,
                    "ai.river.pilot.sample",
                    "android.widget.TextView",
                    Some("ai.river.pilot.sample:id/live_timer"),
                    Some(ticker),
                    [40, 80, 400, 150],
                    "Ve",
                ),
                // Stable switch outside list
                make_node(
                    10,
                    0,
                    3,
                    "ai.river.pilot.sample",
                    "android.widget.Switch",
                    Some("ai.river.pilot.sample:id/wifi_switch"),
                    Some("Wi-Fi"),
                    [40, 180, 1000, 300],
                    if toggle_checked { "VeckK" } else { "Veck" },
                ),
                // Scrollable RecyclerView
                make_node(
                    10,
                    0,
                    4,
                    "ai.river.pilot.sample",
                    "androidx.recyclerview.widget.RecyclerView",
                    Some("ai.river.pilot.sample:id/items_list"),
                    None,
                    [0, 350, 1080, 2200],
                    "VeS",
                ),
                // Recycled row reusing sourceNodeId = 777!
                make_node(
                    10,
                    3,
                    777,
                    "ai.river.pilot.sample",
                    "android.widget.Button",
                    Some("ai.river.pilot.sample:id/row_cell"),
                    Some(row_label),
                    [40, row_y, 1040, row_y + 160],
                    "Vec",
                ),
            ],
        };

    let mut tracker = RefTracker::default();
    let s1 = tracker.normalize(
        &make_list_tree("00:01", "Item 1", 400, false),
        &screen,
        Some(123),
        false,
        false,
        None,
    );
    let row1_ref = s1
        .elements
        .iter()
        .find(|e| e.label.as_deref() == Some("Item 1"))
        .unwrap()
        .ref_id
        .clone();
    let switch_ref = s1
        .elements
        .iter()
        .find(|e| e.role == "switch")
        .unwrap()
        .ref_id
        .clone();

    // Ticker ticks "00:01" -> "00:02": content_hash MUST change, interaction_hash MUST stay identical!
    let s2 = tracker.normalize(
        &make_list_tree("00:02", "Item 1", 400, false),
        &screen,
        Some(123),
        false,
        true,
        None,
    );
    assert_ne!(s1.content_hash, s2.content_hash);
    assert_eq!(s1.interaction_hash, s2.interaction_hash);
    assert_eq!(s2.format, "diff");

    // Toggle switch: <60% churn emits compact diff with `checked: false -> true` and new interactionHash.
    let s3 = tracker.normalize(
        &make_list_tree("00:03", "Item 1", 400, true),
        &screen,
        Some(123),
        true,
        true,
        None,
    );
    assert_ne!(s2.interaction_hash, s3.interaction_hash);
    let diff = s3.diff.as_ref().expect("expected diff");
    assert_eq!(diff.changed.len(), 1);
    assert_eq!(diff.changed[0].ref_id, switch_ref);
    assert_eq!(diff.changed[0].changes, vec!["checked: false -> true"]);

    // Stale `if_interaction` fails closed and returns the fresh snapshot.
    let stale_err = resolve_selector(
        &SelectorQuery {
            ref_id: Some(&switch_ref),
            if_interaction: Some(&s1.interaction_hash),
            require_enabled: true,
            ..Default::default()
        },
        &s3,
        tracker.last_elements(),
    )
    .unwrap_err();
    assert!(matches!(stale_err, SelectorError::StaleInteraction { .. }));

    // RecyclerView scroll recycles `sourceNodeId = 777` for `"Item 28"` at a new Y position:
    // `"Item 28"` MUST receive a brand-new `@eN` ref instead of keeping `row1_ref`!
    let s4 = tracker.normalize(
        &make_list_tree("00:04", "Item 28", 900, true),
        &screen,
        Some(123),
        false,
        false,
        None,
    );
    let row28_ref = s4
        .elements
        .iter()
        .find(|e| e.label.as_deref() == Some("Item 28"))
        .unwrap()
        .ref_id
        .clone();
    assert_ne!(
        row1_ref, row28_ref,
        "recycled RecyclerView row must not reuse {row1_ref}"
    );

    // Recycled child controls inside a non-clickable row with a nested action bar
    // (`RowGroup` -> inert sibling `TextView` `"Order 1"` -> `"Order 28"` + nested `ActionBar`
    // containing unchanged `"Delete"` (`sn = 888`) and `"Archive"` (`sn = 889`) buttons at
    // identical bounds): BOTH nested buttons MUST mint fresh `@eN` refs AND invalidate
    // `interactionHash` so neither `ref_id` nor `if_interaction` can act on the rebound order!
    let make_child_btn_row_tree =
        |order_title: &str, row_y: i32, list_flags: &str, action_bar_cls: &str, bar_flags: &str| {
            RawCapture {
                ok: true,
                error: None,
                windows: vec![make_window(
                    10,
                    1,
                    5,
                    "ai.river.pilot.sample",
                    [0, 0, 1080, 2400],
                )],
                nodes: vec![
                    make_node(
                        10,
                        -1,
                        1,
                        "ai.river.pilot.sample",
                        "androidx.recyclerview.widget.RecyclerView",
                        Some("ai.river.pilot.sample:id/orders_list"),
                        None,
                        [0, 100, 1080, 2200],
                        list_flags,
                    ),
                    make_node(
                        10,
                        0,
                        880,
                        "ai.river.pilot.sample",
                        "android.widget.LinearLayout",
                        Some("ai.river.pilot.sample:id/order_row"),
                        None,
                        [0, row_y, 1080, row_y + 160],
                        "Ve",
                    ),
                    make_node(
                        10,
                        1,
                        881,
                        "ai.river.pilot.sample",
                        "android.widget.TextView",
                        Some("ai.river.pilot.sample:id/order_title"),
                        Some(order_title),
                        [40, row_y + 20, 520, row_y + 140],
                        "Ve",
                    ),
                    make_node(
                        10,
                        1,
                        882,
                        "ai.river.pilot.sample",
                        action_bar_cls,
                        Some("ai.river.pilot.sample:id/action_bar"),
                        None,
                        [540, row_y + 20, 1040, row_y + 140],
                        bar_flags,
                    ),
                    make_node(
                        10,
                        3,
                        888,
                        "ai.river.pilot.sample",
                        "android.widget.Button",
                        Some("ai.river.pilot.sample:id/delete_btn"),
                        Some("Delete"),
                        [550, row_y + 20, 780, row_y + 140],
                        "Vec",
                    ),
                    make_node(
                        10,
                        3,
                        889,
                        "ai.river.pilot.sample",
                        "android.widget.Button",
                        Some("ai.river.pilot.sample:id/archive_btn"),
                        Some("Archive"),
                        [800, row_y + 20, 1030, row_y + 140],
                        "Vec",
                    ),
                ],
            }
        };

    // Verify scrollable/non-scrollable outer `RecyclerView`s AND nested `HorizontalScrollView`
    // action bars (both non-scrollable `"Ve"` when buttons fit the viewport and scrollable `"VeS"`).
    for (list_flags, bar_cls, bar_flags) in [
        ("VeS", "android.widget.LinearLayout", "Ve"),
        ("Ve", "android.widget.LinearLayout", "Ve"),
        ("VeS", "android.widget.HorizontalScrollView", "Ve"),
        ("Ve", "android.widget.HorizontalScrollView", "Ve"),
        ("VeS", "android.widget.HorizontalScrollView", "VeS"),
    ] {
        let mut row_tracker = RefTracker::default();
        let r_order1 = row_tracker.normalize(
            &make_child_btn_row_tree("Order 1", 300, list_flags, bar_cls, bar_flags),
            &screen,
            Some(123),
            true,
            false,
            None,
        );
        let delete_order1_ref = r_order1
            .elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Delete"))
            .unwrap()
            .ref_id
            .clone();
        let archive_order1_ref = r_order1
            .elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Archive"))
            .unwrap()
            .ref_id
            .clone();

        // Pure scroll of the SAME item ("Order 1" moves from y=300 to y=360) keeps `@eN` stable.
        let r_order1_scrolled = row_tracker.normalize(
            &make_child_btn_row_tree("Order 1", 360, list_flags, bar_cls, bar_flags),
            &screen,
            Some(123),
            true,
            false,
            None,
        );
        let delete_order1_scrolled_ref = r_order1_scrolled
            .elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Delete"))
            .unwrap()
            .ref_id
            .clone();
        let archive_order1_scrolled_ref = r_order1_scrolled
            .elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Archive"))
            .unwrap()
            .ref_id
            .clone();
        assert_eq!(
            delete_order1_ref, delete_order1_scrolled_ref,
            "scrolling the same Order 1 row should preserve its Delete button ref ({list_flags},{bar_cls},{bar_flags})"
        );
        assert_eq!(
            archive_order1_ref, archive_order1_scrolled_ref,
            "scrolling the same Order 1 row should preserve its Archive button ref ({list_flags},{bar_cls},{bar_flags})"
        );

        // Rebinding the same ViewHolder (`sn = 888` / `889`, identical bounds `y=360`) to `"Order 28"`
        // MUST mint new `@eN` refs for BOTH nested action-bar buttons AND change `interactionHash`!
        let r_order28 = row_tracker.normalize(
            &make_child_btn_row_tree("Order 28", 360, list_flags, bar_cls, bar_flags),
            &screen,
            Some(123),
            true,
            false,
            None,
        );
        let delete_order28_ref = r_order28
            .elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Delete"))
            .unwrap()
            .ref_id
            .clone();
        let archive_order28_ref = r_order28
            .elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Archive"))
            .unwrap()
            .ref_id
            .clone();
        assert_ne!(
            delete_order1_ref, delete_order28_ref,
            "rebound nested Delete button must not retain Order 1's ref ({list_flags},{bar_cls},{bar_flags})"
        );
        assert_ne!(
            archive_order1_ref, archive_order28_ref,
            "rebound nested Archive button must not retain Order 1's ref ({list_flags},{bar_cls},{bar_flags})"
        );
        assert_ne!(
            r_order1_scrolled.interaction_hash, r_order28.interaction_hash,
            "rebinding inert sibling row label Order 1 -> Order 28 must invalidate interactionHash ({list_flags},{bar_cls},{bar_flags})"
        );
        let rebound_guard_err = resolve_selector(
            &SelectorQuery {
                resource_id: Some("delete_btn"),
                if_interaction: Some(&r_order1_scrolled.interaction_hash),
                ..Default::default()
            },
            &r_order28,
            row_tracker.last_elements(),
        )
        .unwrap_err();
        assert!(matches!(
            rebound_guard_err,
            SelectorError::StaleInteraction { .. }
        ));
    }

    // Interleaved multi-thread `inspect` on a shared device: Thread B inspecting after an inert
    // status label changes ("Syncing..." -> "Synced") MUST NOT advance or overwrite Thread A's
    // `inspect(diff: true)` baseline!
    let mut shared_tracker = RefTracker::default();
    let _a_init = shared_tracker.normalize_for_caller(
        &make_list_tree("Syncing...", "Item 1", 400, false),
        &screen,
        Some(123),
        "thread-a",
        false,
        false,
        None,
    );
    let b_full = shared_tracker.normalize_for_caller(
        &make_list_tree("Synced", "Item 1", 400, false),
        &screen,
        Some(123),
        "thread-b",
        false,
        true,
        None,
    );
    assert_eq!(
        b_full.format, "full",
        "thread-b has no prior baseline of its own, so its first inspect(diff: true) must return full"
    );
    let a_diff = shared_tracker.normalize_for_caller(
        &make_list_tree("Synced", "Item 1", 400, false),
        &screen,
        Some(123),
        "thread-a",
        false,
        true,
        None,
    );
    assert_eq!(a_diff.format, "diff");
    let a_changes = &a_diff
        .diff
        .as_ref()
        .expect("thread-a must still receive its unseen inert status change")
        .changed;
    assert_eq!(a_changes.len(), 1);
    assert_eq!(
        a_changes[0].changes,
        vec!["label: \"Syncing...\" -> \"Synced\""]
    );
}

#[test]
fn adb_endpoint_and_serial_guards_reject_non_loopback_and_physical_devices() {
    assert!(AdbEndpoint::from_vars(Some("tcp:127.0.0.1:5037"), None).is_ok());
    assert!(AdbEndpoint::from_vars(Some("tcp:localhost:15037"), None).is_ok());
    assert!(AdbEndpoint::from_vars(None, Some("5038")).is_ok());
    assert!(AdbEndpoint::from_vars(Some("tcp:192.168.1.50:5037"), None).is_err());
    assert!(AdbEndpoint::from_vars(Some("tcp:10.0.0.1:5037"), None).is_err());
    assert!(AdbEndpoint::from_vars(Some("usb:1234"), None).is_err());

    let secret = HelperSecret::generate().unwrap();
    let dbg = format!("{secret:?}");
    assert_eq!(dbg, "HelperSecret(<redacted>)");
    assert!(!dbg.contains(&*secret.hex_token()));

    assert!(
        HelperTarget::with_sdk_and_serial("android:Pixel_10", "65291FDDV007QU", None, None)
            .is_err()
    );
    assert!(
        HelperTarget::with_sdk_and_serial("android:Pixel_10", "192.168.1.2:5555", None, None)
            .is_err()
    );
}

// ---------------- Tier 2: Hermetic Fake ADB + Fake Helper Server ----------------

#[derive(Default)]
struct FakeHelperState {
    files: HashMap<String, Vec<u8>>,
    stat_calls: usize,
    send_calls: usize,
    app_process_starts: usize,
    last_launch_cmd: String,
    active_secret: Option<String>,
    stdin_open: Arc<AtomicBool>,
    ui_automation_conflict: bool,
    sibling_helper_running: bool,
    hang_tree_rpc: bool,
    drop_mid_rpc: bool,
    drop_action_rpc: bool,
    action_vanished_error: bool,
    drop_quit_rpc: bool,
    fail_quit_rpc: bool,
    save_btn_label: Option<String>,
    custom_tree_response: Option<Value>,
    quit_delay: Duration,
    quit_completed: Arc<AtomicBool>,
    pasted_texts: Vec<(String, bool)>,
    clicked_nodes: Vec<(i32, i64)>,
    rejected_auth_attempts: AtomicUsize,
}

struct FakeAdbServer {
    addr: SocketAddr,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for FakeAdbServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl FakeAdbServer {
    fn start(state: Arc<Mutex<FakeHelperState>>) -> Self {
        let rt = super::session::shared_runtime().unwrap();
        let listener = rt.block_on(async {
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .await
                .unwrap()
        });
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let st = Arc::clone(&state);
                        tokio::spawn(handle_fake_adb_conn(stream, st));
                    }
                }
            }
        });
        Self {
            addr,
            shutdown_tx: Some(tx),
        }
    }

    fn target(&self, udid: &str, pid: Option<u32>) -> HelperTarget {
        HelperTarget {
            udid: udid.to_owned(),
            serial: "emulator-5554".to_owned(),
            pid,
            adb: AdbClient::new(
                AdbEndpoint {
                    addr: self.addr,
                    explicit_socket: true,
                },
                None,
            ),
        }
    }
}

async fn read_adb_req(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut hex_len = [0u8; 4];
    stream.read_exact(&mut hex_len).await?;
    let len = usize::from_str_radix(std::str::from_utf8(&hex_len).unwrap_or("0"), 16).unwrap_or(0);
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

async fn handle_fake_adb_conn(mut stream: TcpStream, state: Arc<Mutex<FakeHelperState>>) {
    let Ok(first) = read_adb_req(&mut stream).await else {
        return;
    };
    if first != "host:transport:emulator-5554" {
        let msg = b"device offline or rejected";
        let _ = stream
            .write_all(format!("FAIL{:04x}", msg.len()).as_bytes())
            .await;
        let _ = stream.write_all(msg).await;
        return;
    }
    if stream.write_all(b"OKAY").await.is_err() {
        return;
    }

    let Ok(service) = read_adb_req(&mut stream).await else {
        return;
    };
    if service == "sync:" {
        let _ = stream.write_all(b"OKAY").await;
        handle_fake_sync(stream, state).await;
    } else if let Some(cmd) = service.strip_prefix("shell,v2,raw:") {
        let _ = stream.write_all(b"OKAY").await;
        handle_fake_shell_v2(stream, cmd.to_owned(), state).await;
    } else if let Some(_sock) = service.strip_prefix("localabstract:") {
        let _ = stream.write_all(b"OKAY").await;
        handle_fake_helper_rpc(stream, state).await;
    }
}

async fn handle_fake_sync(mut stream: TcpStream, state: Arc<Mutex<FakeHelperState>>) {
    loop {
        let mut id = [0u8; 4];
        if stream.read_exact(&mut id).await.is_err() {
            return;
        }
        let mut len_b = [0u8; 4];
        if stream.read_exact(&mut len_b).await.is_err() {
            return;
        }
        let len = u32::from_le_bytes(len_b) as usize;
        match &id {
            b"STAT" => {
                let mut path_b = vec![0u8; len];
                if stream.read_exact(&mut path_b).await.is_err() {
                    return;
                }
                let path = String::from_utf8_lossy(&path_b).into_owned();
                let (mode, size) = {
                    let mut st = state.lock();
                    st.stat_calls += 1;
                    match st.files.get(&path) {
                        Some(bytes) => (0o100444u32, bytes.len() as u32),
                        None => (0u32, 0u32),
                    }
                };
                let mut reply = [0u8; 16];
                reply[0..4].copy_from_slice(b"STAT");
                reply[4..8].copy_from_slice(&mode.to_le_bytes());
                reply[8..12].copy_from_slice(&size.to_le_bytes());
                let _ = stream.write_all(&reply).await;
            }
            b"SEND" => {
                let mut spec_b = vec![0u8; len];
                if stream.read_exact(&mut spec_b).await.is_err() {
                    return;
                }
                let spec = String::from_utf8_lossy(&spec_b).into_owned();
                let path = spec.split(',').next().unwrap_or("").to_owned();
                let mut data = Vec::new();
                loop {
                    let mut cid = [0u8; 4];
                    let mut clen_b = [0u8; 4];
                    if stream.read_exact(&mut cid).await.is_err()
                        || stream.read_exact(&mut clen_b).await.is_err()
                    {
                        return;
                    }
                    let clen = u32::from_le_bytes(clen_b) as usize;
                    if &cid == b"DATA" {
                        let mut chunk = vec![0u8; clen];
                        if stream.read_exact(&mut chunk).await.is_err() {
                            return;
                        }
                        data.extend_from_slice(&chunk);
                    } else if &cid == b"DONE" {
                        break;
                    }
                }
                {
                    let mut st = state.lock();
                    st.send_calls += 1;
                    st.files.insert(path, data);
                }
                let _ = stream.write_all(b"OKAY\0\0\0\0").await;
            }
            b"QUIT" => return,
            _ => return,
        }
    }
}

async fn write_shell_packet(stream: &mut TcpStream, id: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut hdr = [0u8; 5];
    hdr[0] = id;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    stream.write_all(&hdr).await?;
    stream.write_all(payload).await?;
    stream.flush().await
}

async fn handle_fake_shell_v2(
    mut stream: TcpStream,
    cmd: String,
    state: Arc<Mutex<FakeHelperState>>,
) {
    if cmd.contains("app_process") {
        // Read stdin secret packet.
        let mut hdr = [0u8; 5];
        if stream.read_exact(&mut hdr).await.is_err() || hdr[0] != 0 {
            return;
        }
        let plen = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        let mut secret_b = vec![0u8; plen];
        if stream.read_exact(&mut secret_b).await.is_err() {
            return;
        }
        let secret = String::from_utf8_lossy(&secret_b).trim().to_owned();

        let (conflict, stdin_flag) = {
            let mut st = state.lock();
            st.app_process_starts += 1;
            st.last_launch_cmd = cmd;
            st.active_secret = Some(secret);
            let flag = Arc::new(AtomicBool::new(true));
            st.stdin_open = Arc::clone(&flag);
            (st.ui_automation_conflict, flag)
        };

        if conflict {
            let _ = write_shell_packet(
                &mut stream,
                2,
                b"connecting UiAutomation failed: java.lang.IllegalStateException: UiAutomationService android.accessibilityservice.IAccessibilityServiceClient$Stub$Proxy already registered!\n\tat android.os.Parcel.createException(Parcel.java:2071)\n",
            )
            .await;
            let _ = write_shell_packet(&mut stream, 3, &[3]).await;
            let _ = stream.shutdown().await;
            let mut drain = [0u8; 32];
            let _ = tokio::time::timeout(Duration::from_millis(50), stream.read(&mut drain)).await;
            stdin_flag.store(false, Ordering::SeqCst);
            return;
        }

        if write_shell_packet(&mut stream, 1, b"RIVER_PILOT_A11Y_READY 1\n")
            .await
            .is_err()
        {
            stdin_flag.store(false, Ordering::SeqCst);
            return;
        }

        // Hold shell stream until client drops or closes stdin.
        let mut buf = [0u8; 64];
        while let Ok(n) = stream.read(&mut buf).await {
            if n == 0 {
                break;
            }
        }
        stdin_flag.store(false, Ordering::SeqCst);
        return;
    }

    // Handle sibling-helper `pkill` / `pgrep` preemption shell commands.
    if cmd.contains("pkill -TERM -f") {
        let killed = {
            let mut st = state.lock();
            if st.sibling_helper_running {
                st.sibling_helper_running = false;
                st.ui_automation_conflict = false;
                true
            } else {
                false
            }
        };
        let out_line: &[u8] = if killed { b"KILLED\n" } else { b"NONE\n" };
        let _ = write_shell_packet(&mut stream, 1, out_line).await;
        let _ = write_shell_packet(&mut stream, 3, &[0]).await;
        let _ = stream.shutdown().await;
        let mut drain = [0u8; 32];
        let _ = tokio::time::timeout(Duration::from_millis(50), stream.read(&mut drain)).await;
        return;
    }
    if cmd.contains("pgrep -f") {
        let alive = state.lock().sibling_helper_running;
        let code = u8::from(!alive);
        let _ = write_shell_packet(&mut stream, 3, &[code]).await;
        let _ = stream.shutdown().await;
        let mut drain = [0u8; 32];
        let _ = tokio::time::timeout(Duration::from_millis(50), stream.read(&mut drain)).await;
        return;
    }

    // Handle `mv` and `rm` staging shell commands.
    if let Some((_, rest)) = cmd.split_once("mv -f '")
        && let Some((src, tail)) = rest.split_once("' '")
        && let Some((dst, _)) = tail.split_once('\'')
    {
        let mut st = state.lock();
        if let Some(bytes) = st.files.remove(src) {
            st.files.insert(dst.to_owned(), bytes);
        }
    }
    let _ = write_shell_packet(&mut stream, 3, &[0]).await;
    let _ = stream.shutdown().await;
    let mut drain = [0u8; 32];
    let _ = tokio::time::timeout(Duration::from_millis(50), stream.read(&mut drain)).await;
}

async fn handle_fake_helper_rpc(mut stream: TcpStream, state: Arc<Mutex<FakeHelperState>>) {
    // 2s pre-auth read deadline, matching Protocol.java.
    let auth_frame = tokio::time::timeout(Duration::from_millis(500), async {
        let mut len_b = [0u8; 4];
        stream.read_exact(&mut len_b).await?;
        let len = u32::from_be_bytes(len_b) as usize;
        if len == 0 || len > 256 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bad len",
            ));
        }
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).await?;
        Ok(body)
    })
    .await;

    let Ok(Ok(auth_bytes)) = auth_frame else {
        state
            .lock()
            .rejected_auth_attempts
            .fetch_add(1, Ordering::SeqCst);
        return;
    };
    let Ok(auth_json) = serde_json::from_slice::<Value>(&auth_bytes) else {
        state
            .lock()
            .rejected_auth_attempts
            .fetch_add(1, Ordering::SeqCst);
        return;
    };
    let expected = state.lock().active_secret.clone().unwrap_or_default();
    let provided = auth_json.get("token").and_then(Value::as_str).unwrap_or("");
    if auth_json.get("op").and_then(Value::as_str) != Some("auth")
        || expected.is_empty()
        || provided != expected
    {
        state
            .lock()
            .rejected_auth_attempts
            .fetch_add(1, Ordering::SeqCst);
        return;
    }

    let send_json = async |stream: &mut TcpStream, val: &Value| -> std::io::Result<()> {
        let b = serde_json::to_vec(val).unwrap();
        stream.write_all(&(b.len() as u32).to_be_bytes()).await?;
        stream.write_all(&b).await?;
        stream.flush().await
    };

    if send_json(&mut stream, &json!({"ok": true})).await.is_err() {
        return;
    }

    loop {
        let mut len_b = [0u8; 4];
        if stream.read_exact(&mut len_b).await.is_err() {
            return;
        }
        let len = u32::from_be_bytes(len_b) as usize;
        let mut req_b = vec![0u8; len];
        if stream.read_exact(&mut req_b).await.is_err() {
            return;
        }
        let Ok(req) = serde_json::from_slice::<Value>(&req_b) else {
            return;
        };
        let op = req.get("op").and_then(Value::as_str).unwrap_or("");
        if op == "quit" {
            let (delay, done_flag, drop_quit, fail_quit) = {
                let mut st = state.lock();
                let dq = st.drop_quit_rpc;
                let fq = st.fail_quit_rpc;
                st.drop_quit_rpc = false;
                st.fail_quit_rpc = false;
                (st.quit_delay, Arc::clone(&st.quit_completed), dq, fq)
            };
            if drop_quit {
                return;
            }
            if fail_quit {
                let _ = send_json(
                    &mut stream,
                    &json!({"ok": false, "error": "disconnecting UiAutomation failed: java.lang.IllegalStateException: not connected"}),
                )
                .await;
                return;
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            done_flag.store(true, Ordering::SeqCst);
            let _ = send_json(&mut stream, &json!({"ok": true})).await;
            return;
        }
        if op == "ping" {
            if send_json(&mut stream, &json!({"ok": true})).await.is_err() {
                return;
            }
            continue;
        }
        let (hang, drop_now) = {
            let mut st = state.lock();
            let d = st.drop_mid_rpc;
            st.drop_mid_rpc = false;
            (st.hang_tree_rpc, d)
        };
        if drop_now {
            return;
        }
        if hang && op == "tree" {
            tokio::time::sleep(Duration::from_secs(30)).await;
            return;
        }

        let response = match op {
            "tree" => {
                let (custom, save_label) = {
                    let st = state.lock();
                    (st.custom_tree_response.clone(), st.save_btn_label.clone())
                };
                custom.unwrap_or_else(|| {
                    json!({
                        "ok": true,
                        "sdkInt": 36,
                        "windows": [{
                            "id": 5,
                            "type": 1,
                            "layer": 1,
                            "active": true,
                            "focused": true,
                            "pkg": "ai.river.pilot.proof",
                            "b": [0, 0, 1080, 2400]
                        }],
                        "nodes": [
                            {
                                "w": 5, "p": -1, "sn": 10,
                                "pkg": "ai.river.pilot.proof",
                                "cls": "android.widget.LinearLayout",
                                "b": [0, 0, 1080, 2400], "f": "Ve"
                            },
                            {
                                "w": 5, "p": 0, "sn": 11,
                                "pkg": "ai.river.pilot.proof",
                                "cls": "android.widget.EditText",
                                "rid": "ai.river.pilot.proof:id/note_field",
                                "hint": "Write note",
                                "b": [50, 200, 1030, 360], "f": "VeEfF", "a": [16, 32768, 2097152]
                            },
                            {
                                "w": 5, "p": 0, "sn": 12,
                                "pkg": "ai.river.pilot.proof",
                                "cls": "android.widget.Button",
                                "rid": "ai.river.pilot.proof:id/save_btn",
                                "txt": save_label.unwrap_or_else(|| "Save Note".into()),
                                "b": [50, 420, 500, 560], "f": "Vec", "a": [16]
                            }
                        ]
                    })
                })
            }
            "action" => {
                let (drop_act, vanished) = {
                    let mut st = state.lock();
                    let da = st.drop_action_rpc;
                    let va = st.action_vanished_error;
                    st.drop_action_rpc = false;
                    st.action_vanished_error = false;
                    (da, va)
                };
                if drop_act {
                    return;
                }
                if vanished {
                    json!({"ok": false, "error": "target accessibility node is no longer present"})
                } else {
                    let win = req.get("windowId").and_then(Value::as_i64).unwrap_or(-1) as i32;
                    let sn = req.get("sourceNodeId").and_then(Value::as_i64).unwrap_or(0);
                    state.lock().clicked_nodes.push((win, sn));
                    json!({"ok": true, "performed": true})
                }
            }
            "paste" => {
                let txt = req
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let clr = req.get("clear").and_then(Value::as_bool).unwrap_or(false);
                let len = txt.chars().count();
                state.lock().pasted_texts.push((txt, clr));
                json!({"ok": true, "method": "action_paste", "verified": true, "observedLength": len})
            }
            _ => json!({"ok": false, "error": "unknown"}),
        };
        if send_json(&mut stream, &response).await.is_err() {
            return;
        }
    }
}

fn slot_test_lock() -> &'static parking_lot::ReentrantMutex<()> {
    super::a11y::test_slot_lock()
}

#[test]
fn authenticated_helper_deploys_dex_verifies_stdin_secret_and_serves_inspect_and_paste() {
    let _serial_guard = slot_test_lock().lock();
    let state = Arc::new(Mutex::new(FakeHelperState::default()));
    let server = FakeAdbServer::start(Arc::clone(&state));
    let udid = "android:test_auth_deploy_paste";
    let my_pid = Some(std::process::id());
    let target = server.target(udid, my_pid);
    let screen = sample_screen();
    let cancel = Cancel::default();

    // 1. Cold inspect: pushes .dex once, delivers secret via stdin (never argv!), returns @e1/@e2.
    let snap = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    assert_eq!(snap.foreground_app.as_deref(), Some("ai.river.pilot.proof"));
    assert_eq!(snap.elements.len(), 2);
    assert_eq!(snap.elements[0].ref_id, "@e1");
    assert_eq!(snap.elements[1].ref_id, "@e2");

    {
        let st = state.lock();
        assert_eq!(st.send_calls, 1, "cold deploy should push .dex once");
        assert_eq!(st.app_process_starts, 1);
        let active_secret = st.active_secret.as_ref().unwrap();
        assert_eq!(active_secret.len(), 64);
        assert!(
            !st.last_launch_cmd.contains(active_secret),
            "secret must NEVER appear in app_process argv: {}",
            st.last_launch_cmd
        );
    }

    // 2. Selector click + Unicode paste reuse the warm authenticated connection (0 extra pushes/starts).
    let (clicked_el, clicked) = resolve_and_optionally_click(
        &target,
        &screen,
        &SelectorQuery {
            resource_id: Some("save_btn"),
            if_interaction: Some(&snap.interaction_hash),
            require_enabled: true,
            ..Default::default()
        },
        true,
        &cancel,
    )
    .unwrap();
    assert!(clicked);
    assert_eq!(clicked_el.ref_id, "@e2");

    let unicode = "River Pilot 🚀 café 日本語";
    let (field_el, paste_out) = paste_text_with_target(
        &target,
        &screen,
        unicode,
        true,
        Some(&SelectorQuery {
            ref_id: Some("@e1"),
            if_interaction: Some(&snap.interaction_hash),
            require_enabled: true,
            ..Default::default()
        }),
        &cancel,
    )
    .unwrap();
    assert!(paste_out.verified);
    assert_eq!(field_el.unwrap().ref_id, "@e1");
    {
        let st = state.lock();
        assert_eq!(st.send_calls, 1);
        assert_eq!(st.app_process_starts, 1);
        assert_eq!(st.clicked_nodes, vec![(5, 12)]);
        assert_eq!(st.pasted_texts, vec![(unicode.to_owned(), true)]);
    }

    super::a11y::forget_device(udid);
}

#[test]
fn unauthenticated_and_wrong_token_abstract_socket_connections_are_rejected() {
    let _serial_guard = slot_test_lock().lock();
    let state = Arc::new(Mutex::new(FakeHelperState::default()));
    let server = FakeAdbServer::start(Arc::clone(&state));
    let udid = "android:test_rogue_socket";
    let target = server.target(udid, Some(std::process::id()));
    let screen = sample_screen();
    let cancel = Cancel::default();

    inspect_with_target(&target, &screen, false, false, None, &cancel).unwrap();

    // Simulate an untrusted app inside the emulator connecting to localabstract: with a bad token
    // and with a missing auth op.
    let rt = super::session::shared_runtime().unwrap();
    rt.block_on(async {
        for bad in [
            json!({"op": "tree"}),
            json!({"op": "auth", "token": "0000000000000000000000000000000000000000000000000000000000000000"}),
        ] {
            let mut rogue = target
                .adb
                .connect_abstract("emulator-5554", "river-pilot-a11y-probe", &cancel)
                .await
                .unwrap();
            let raw = serde_json::to_vec(&bad).unwrap();
            rogue.write_all(&(raw.len() as u32).to_be_bytes()).await.unwrap();
            rogue.write_all(&raw).await.unwrap();
            rogue.flush().await.unwrap();
            let mut buf = [0u8; 16];
            let n = rogue.read(&mut buf).await.unwrap();
            assert_eq!(n, 0, "rogue connection must receive zero bytes");
        }
    });
    assert_eq!(
        state.lock().rejected_auth_attempts.load(Ordering::SeqCst),
        2
    );
    super::a11y::forget_device(udid);
}

#[test]
fn ui_automation_conflict_mid_rpc_drop_cancellation_and_idle_release() {
    let _serial_guard = slot_test_lock().lock();
    let state = Arc::new(Mutex::new(FakeHelperState {
        ui_automation_conflict: true,
        ..Default::default()
    }));
    let server = FakeAdbServer::start(Arc::clone(&state));
    let udid = "android:test_faults_and_idle";
    let target = server.target(udid, Some(std::process::id()));
    let screen = sample_screen();
    let cancel = Cancel::default();

    // 1. UiAutomation conflict surfaces a clear Espresso/instrumentation message without Java stack frames.
    let rt = super::session::shared_runtime().unwrap();
    let conflict_msg = rt
        .block_on(HelperClient::connect(&target, &cancel))
        .err()
        .expect("must fail on UiAutomation conflict")
        .to_string();
    assert!(conflict_msg.contains("UiAutomation"), "{conflict_msg}");
    assert!(conflict_msg.contains("Espresso"), "{conflict_msg}");
    assert!(
        !conflict_msg.contains("Parcel.createException"),
        "{conflict_msg}"
    );

    // 2. Clear conflict, set short 60ms idle timeout, run inspect, and verify stdin closes on idle!
    state.lock().ui_automation_conflict = false;
    set_slot_idle_timeout(udid, Duration::from_millis(60));
    let snap1 = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    assert_eq!(snap1.elements[0].ref_id, "@e1");
    let stdin_flag = Arc::clone(&state.lock().stdin_open);

    let deadline = Instant::now() + Duration::from_secs(2);
    while stdin_flag.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        !stdin_flag.load(Ordering::SeqCst),
        "idle timer must close helper stdin and release UiAutomation"
    );

    // 3. Next inspect transparently reconnects (0 .dex re-uploads because STAT matches!) AND keeps @e1!
    set_slot_idle_timeout(udid, Duration::from_secs(30));
    let snap2 = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    assert_eq!(snap2.elements[0].ref_id, "@e1");
    assert_eq!(
        state.lock().send_calls,
        1,
        "warm STAT must skip .dex re-push"
    );
    assert_eq!(state.lock().app_process_starts, 3); // 1 failed conflict + 2 successful starts

    // 4. Explicit `release_a11y` disconnects immediately (`true` first time, `false` when already released).
    let stdin_flag2 = Arc::clone(&state.lock().stdin_open);
    assert!(stdin_flag2.load(Ordering::SeqCst));
    assert!(release_device(udid, &cancel).unwrap());
    let deadline2 = Instant::now() + Duration::from_secs(2);
    while stdin_flag2.load(Ordering::SeqCst) && Instant::now() < deadline2 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!stdin_flag2.load(Ordering::SeqCst));
    assert!(!release_device(udid, &cancel).unwrap());

    // 5. Mid-RPC drop fails cleanly and recovers on the following call.
    let _ = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    state.lock().drop_mid_rpc = true;
    assert!(inspect_with_target(&target, &screen, true, false, None, &cancel).is_err());
    let recovered = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    assert_eq!(recovered.elements[0].ref_id, "@e1");

    // 6. Hung helper RPC cancels within <250ms when `Cancel` fires (e.g. ConsentWatcher revocation).
    state.lock().hang_tree_rpc = true;
    let call_cancel = Cancel::default();
    let stopper = call_cancel.clone();
    let t_clone = target.clone();
    let s_clone = screen.clone();
    let started = Instant::now();
    let handle = std::thread::spawn(move || {
        inspect_with_target(&t_clone, &s_clone, true, false, None, &call_cancel)
    });
    std::thread::sleep(Duration::from_millis(60));
    stopper.cancel();
    let res = handle.join().unwrap();
    assert_eq!(res, Err(Error::Canceled));
    assert!(
        started.elapsed() < HELPER_START_TIMEOUT,
        "cancel took too long: {:?}",
        started.elapsed()
    );

    super::a11y::forget_device(udid);
}

#[test]
fn reviewer_regressions_labels_nested_controls_diff_baseline_geometry_and_password_wire() {
    let screen = sample_screen();

    // Finding 4: Clickable row -> inert LinearLayout wrapper -> [inert TextView label + nested actionable Switch].
    let raw_nested = RawCapture {
        ok: true,
        error: None,
        windows: vec![make_window(
            10,
            1,
            5,
            "ai.river.pilot.sample",
            [0, 0, 1080, 2400],
        )],
        nodes: vec![
            make_node(
                10,
                -1,
                1,
                "ai.river.pilot.sample",
                "android.widget.FrameLayout",
                None,
                None,
                [0, 0, 1080, 2400],
                "Ve",
            ),
            make_node(
                10,
                0,
                2,
                "ai.river.pilot.sample",
                "android.widget.LinearLayout",
                Some("ai.river.pilot.sample:id/row"),
                None,
                [0, 100, 1080, 300],
                "Vec",
            ),
            make_node(
                10,
                1,
                3,
                "ai.river.pilot.sample",
                "android.widget.LinearLayout",
                None,
                None,
                [20, 110, 1060, 290],
                "Ve",
            ),
            make_node(
                10,
                2,
                4,
                "ai.river.pilot.sample",
                "android.widget.TextView",
                None,
                Some("Airplane mode"),
                [40, 140, 500, 240],
                "Ve",
            ),
            make_node(
                10,
                2,
                5,
                "ai.river.pilot.sample",
                "android.widget.Switch",
                Some("ai.river.pilot.sample:id/airplane_sw"),
                None,
                [860, 140, 1020, 240],
                "Veck",
            ),
        ],
    };
    let mut tracker = RefTracker::default();
    let nested_snap = tracker.normalize(&raw_nested, &screen, Some(1), false, false, None);
    assert_eq!(nested_snap.elements.len(), 2, "{:#?}", nested_snap.elements);
    assert_eq!(
        nested_snap.elements[0].label.as_deref(),
        Some("Airplane mode")
    );
    assert_eq!(nested_snap.elements[1].role, "switch");
    assert_eq!(
        nested_snap.elements[1].resource_id.as_deref(),
        Some("ai.river.pilot.sample:id/airplane_sw")
    );

    // Finding 3: Same resource_id + same bounds + changed actionable label MUST change interactionHash.
    let make_btn_tree = |label: &str, y: i32, focused: bool| RawCapture {
        ok: true,
        error: None,
        windows: vec![make_window(
            10,
            1,
            5,
            "ai.river.pilot.sample",
            [0, 0, 1080, 2400],
        )],
        nodes: vec![
            make_node(
                10,
                -1,
                1,
                "ai.river.pilot.sample",
                "android.widget.FrameLayout",
                None,
                None,
                [0, 0, 1080, 2400],
                "Ve",
            ),
            make_node(
                10,
                0,
                2,
                "ai.river.pilot.sample",
                "android.widget.Button",
                Some("ai.river.pilot.sample:id/primary_action"),
                Some(label),
                [100, y, 600, y + 140],
                if focused { "VecfF" } else { "Vecf" },
            ),
        ],
    };
    let mut t2 = RefTracker::default();
    let b1 = t2.normalize(
        &make_btn_tree("Archive", 200, false),
        &screen,
        Some(2),
        true,
        false,
        None,
    );
    let b2 = t2.normalize(
        &make_btn_tree("Delete permanently", 200, false),
        &screen,
        Some(2),
        true,
        false,
        None,
    );
    assert_ne!(
        b1.interaction_hash, b2.interaction_hash,
        "actionable label change with identical resourceId must change interactionHash"
    );

    // Finding 5 & 6: Internal selector capture must NOT advance inspect(diff: true) baseline, and
    // geometry (bounds) + focus changes must appear in compact diffs.
    let moved_focused = make_btn_tree("Delete permanently", 950, true);
    let _internal = t2.normalize_for_selector(&moved_focused, &screen, Some(2));
    let diff_snap = t2.normalize(&moved_focused, &screen, Some(2), true, true, None);
    assert_eq!(diff_snap.format, "diff");
    let changes = &diff_snap.diff.as_ref().unwrap().changed;
    assert_eq!(changes.len(), 1, "{changes:#?}");
    assert!(
        changes[0].changes.iter().any(|c| c.starts_with("bounds: ")),
        "expected bounds diff in {:?}",
        changes[0].changes
    );
    assert!(
        changes[0]
            .changes
            .iter()
            .any(|c| c == "focused: false -> true"),
        "expected focus diff in {:?}",
        changes[0].changes
    );

    // Finding 7: JSON wire format `txtLen` from Java (`A11yReader.java`) maps non-empty password fields to `"•••"`.
    let wire_json = r#"{
        "ok": true,
        "sdkInt": 36,
        "windows": [{"id": 1, "type": 1, "layer": 1, "active": true, "focused": true, "pkg": "ai.app", "b": [0,0,1080,2400]}],
        "nodes": [
            {"w": 1, "p": -1, "sn": 1, "pkg": "ai.app", "cls": "android.widget.EditText", "rid": "ai.app:id/pwd", "txtLen": 10, "b": [40,200,900,340], "f": "VeEp"}
        ]
    }"#;
    let parsed_wire: RawCapture = serde_json::from_str(wire_json).unwrap();
    let mut t3 = RefTracker::default();
    let pwd_snap = t3.normalize(&parsed_wire, &screen, Some(3), false, false, None);
    assert_eq!(pwd_snap.elements.len(), 1);
    assert!(pwd_snap.elements[0].password);
    assert_eq!(pwd_snap.elements[0].value.as_deref(), Some("•••"));
}

#[test]
fn failed_or_dropped_semantic_click_propagates_error_and_release_awaits_quit_ack() {
    let _serial_guard = slot_test_lock().lock();
    let quit_done = Arc::new(AtomicBool::new(false));
    let state = Arc::new(Mutex::new(FakeHelperState {
        quit_delay: Duration::from_millis(120),
        quit_completed: Arc::clone(&quit_done),
        ..Default::default()
    }));
    let server = FakeAdbServer::start(Arc::clone(&state));
    let udid = "android:test_click_errors_and_sync_release";
    let target = server.target(udid, Some(std::process::id()));
    let screen = sample_screen();
    let cancel = Cancel::default();

    // Finding 2a: Dropped click RPC must return Err (never Ok((_, false)) that triggers coordinate tap!).
    state.lock().drop_action_rpc = true;
    let dropped_res = resolve_and_optionally_click(
        &target,
        &screen,
        &SelectorQuery {
            resource_id: Some("save_btn"),
            require_enabled: true,
            ..Default::default()
        },
        true,
        &cancel,
    );
    assert!(
        dropped_res.is_err(),
        "dropped action RPC must fail closed rather than returning false for touch fallback: {dropped_res:?}"
    );

    // Finding 2b: Vanished target on action RPC must return Err (never coordinate fallback!).
    state.lock().action_vanished_error = true;
    let vanished_res = resolve_and_optionally_click(
        &target,
        &screen,
        &SelectorQuery {
            resource_id: Some("save_btn"),
            require_enabled: true,
            ..Default::default()
        },
        true,
        &cancel,
    );
    assert!(
        vanished_res.is_err(),
        "vanished target error must fail closed rather than falling back to stale coordinates: {vanished_res:?}"
    );

    // Finding 8 / Re-review Should 2:
    // (a) Slow 2.8s teardown: `release_device` waits the full 2.8s and returns `Ok(true)` ONLY
    //     after `quit_done` is true (previously timed out at 2s and returned `Ok(true)` early!).
    state.lock().quit_delay = Duration::from_millis(2_800);
    let _ = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    quit_done.store(false, Ordering::SeqCst);
    assert!(release_device(udid, &cancel).unwrap());
    assert!(
        quit_done.load(Ordering::SeqCst),
        "release_device returned before 2.8s helper UiAutomation teardown completed"
    );

    // (b) Dropped/EOF quit RPC: explicit `release_device` MUST return `Err(...)`, never `Ok(true)`.
    state.lock().quit_delay = Duration::ZERO;
    let _ = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    state.lock().drop_quit_rpc = true;
    let dropped_quit = release_device(udid, &cancel);
    assert!(
        dropped_quit.is_err(),
        "release_device must propagate EOF/unconfirmed teardown as Err, got {dropped_quit:?}"
    );

    // (c) Helper reports failed `UiAutomation.disconnect()` (`{"ok": false, "error": ...}`):
    //     explicit `release_device` MUST return `Err(...)`, never `Ok(true)`.
    let _ = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    state.lock().fail_quit_rpc = true;
    let failed_quit = release_device(udid, &cancel);
    assert!(
        failed_quit.is_err(),
        "release_device must propagate helper disconnect error as Err, got {failed_quit:?}"
    );

    // Re-review Should 3: `inspect` -> UI change -> rejected guarded non-selector call
    // (`verify_interaction_hash_with_target`, used by `type`/`tap`/`swipe` without a selector)
    // -> `inspect(diff: true)` MUST still report the unseen UI change!
    state.lock().save_btn_label = Some("Save Note".into());
    let base_snap = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    state.lock().save_btn_label = Some("Delete Forever".into());
    let guard_err =
        verify_interaction_hash_with_target(&target, &screen, &base_snap.interaction_hash, &cancel);
    assert!(guard_err.is_err(), "stale interactionHash must be rejected");
    let post_diff = inspect_with_target(&target, &screen, true, true, None, &cancel).unwrap();
    assert_eq!(post_diff.format, "diff");
    let diff_changes = &post_diff.diff.as_ref().unwrap().changed;
    assert_eq!(diff_changes.len(), 1, "{diff_changes:#?}");
    assert!(
        diff_changes[0]
            .changes
            .iter()
            .any(|c| c.contains("Save Note") && c.contains("Delete Forever")),
        "guarded non-selector rejection must not swallow inspect diff baseline: {diff_changes:#?}"
    );

    // Filter-change diff baseline & non-visible wrapper descendants:
    // (1) Invisible wrapper (`f: "e"`, no `'V'`) containing a visible button (`f: "Vec"`) + inert
    //     text (`f: "Ve"`) preserves its visible children!
    // (2) `inspect(query: Some(...))` followed by unqueried `inspect(diff: true)` returns `"full"`,
    //     and `inspect(interactive_only: true)` followed by `inspect(interactive_only: false, diff: true)`
    //     ALSO returns `"full"` instead of omitting never-delivered non-interactive elements!
    let raw_filter_and_invisible = RawCapture {
        ok: true,
        error: None,
        windows: vec![make_window(10, 1, 5, "ai.app", [0, 0, 1080, 2400])],
        nodes: vec![
            // Non-visible wrapper (`f: "e"`, missing `'V'`) holding visible children!
            make_node(
                10,
                -1,
                1,
                "ai.app",
                "android.widget.FrameLayout",
                None,
                None,
                [0, 0, 1080, 2400],
                "e",
            ),
            make_node(
                10,
                0,
                2,
                "ai.app",
                "android.widget.TextView",
                None,
                Some("Header Status"),
                [40, 80, 900, 160],
                "Ve",
            ),
            make_node(
                10,
                0,
                3,
                "ai.app",
                "android.widget.Button",
                Some("ai.app:id/save"),
                Some("Save"),
                [40, 220, 500, 340],
                "Vec",
            ),
        ],
    };
    let mut filter_tracker = RefTracker::default();
    let queried = filter_tracker.normalize(
        &raw_filter_and_invisible,
        &screen,
        Some(99),
        false,
        false,
        Some("Save"),
    );
    assert_eq!(queried.elements.len(), 1);
    let after_query = filter_tracker.normalize(
        &raw_filter_and_invisible,
        &screen,
        Some(99),
        false,
        true,
        None,
    );
    assert_eq!(
        after_query.format, "full",
        "unqueried inspect(diff: true) after query-filtered inspect must return full snapshot"
    );
    assert_eq!(
        after_query.elements.len(),
        2,
        "visible children under non-visible wrapper must be preserved"
    );

    let inter_only = filter_tracker.normalize(
        &raw_filter_and_invisible,
        &screen,
        Some(99),
        true,
        false,
        None,
    );
    assert_eq!(inter_only.elements.len(), 1);
    let broadened = filter_tracker.normalize(
        &raw_filter_and_invisible,
        &screen,
        Some(99),
        false,
        true,
        None,
    );
    assert_eq!(
        broadened.format, "full",
        "broadening interactive_only true -> false must return full snapshot, not empty diff"
    );
    assert_eq!(broadened.elements.len(), 2);

    // Well-framed application-level `{"ok":false}` error (e.g. vanished target) must preserve
    // the warm `HelperClient` without restarting `app_process`!
    let starts_before = state.lock().app_process_starts;
    state.lock().action_vanished_error = true;
    let _ = resolve_and_optionally_click(
        &target,
        &screen,
        &SelectorQuery {
            resource_id: Some("save_btn"),
            require_enabled: true,
            ..Default::default()
        },
        true,
        &cancel,
    )
    .unwrap_err();
    let _ = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    assert_eq!(
        state.lock().app_process_starts,
        starts_before,
        "application-level ok:false must keep warm HelperClient alive without re-spawning app_process"
    );

    // Revoking per-device consent (`set_device_allowed(..., false)`) or global agent consent (`set_agent_tools_enabled(..., false)`) while the helper is warm and idle MUST
    // tear down the helper immediately without waiting out the 30s idle timer!
    let temp_consent = tempfile::tempdir().unwrap();
    crate::simulator::permissions::set_agent_tools_enabled(temp_consent.path(), true).unwrap();
    crate::simulator::permissions::set_device_allowed(temp_consent.path(), udid, true).unwrap();

    let warm_stdin_1 = Arc::clone(&state.lock().stdin_open);
    assert!(warm_stdin_1.load(Ordering::SeqCst));
    crate::simulator::permissions::set_device_allowed(temp_consent.path(), udid, false).unwrap();
    let revoke_deadline_1 = Instant::now() + Duration::from_secs(2);
    while warm_stdin_1.load(Ordering::SeqCst) && Instant::now() < revoke_deadline_1 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !warm_stdin_1.load(Ordering::SeqCst),
        "set_device_allowed(..., false) must tear down idle helper immediately"
    );

    // Reconnect and verify `set_agent_tools_enabled(..., false)` tears down all idle helpers too.
    crate::simulator::permissions::set_device_allowed(temp_consent.path(), udid, true).unwrap();
    let _ = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    let warm_stdin_2 = Arc::clone(&state.lock().stdin_open);
    assert!(warm_stdin_2.load(Ordering::SeqCst));
    crate::simulator::permissions::set_agent_tools_enabled(temp_consent.path(), false).unwrap();
    let revoke_deadline_2 = Instant::now() + Duration::from_secs(2);
    while warm_stdin_2.load(Ordering::SeqCst) && Instant::now() < revoke_deadline_2 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !warm_stdin_2.load(Ordering::SeqCst),
        "set_agent_tools_enabled(..., false) must tear down idle helpers immediately"
    );

    // 1. Inert text inside a `ScrollView` must NOT promote to the `ScrollView`'s bounds; inert
    //    text inside an actual clickable row DOES promote to the clickable row; and >512-char
    //    labels match `target_text` + `exact: true` and change hashes beyond char 512!
    let long_prefix = "A".repeat(540);
    let long_a = format!("{long_prefix}_TAIL_ONE");
    let long_b = format!("{long_prefix}_TAIL_TWO");
    let raw_scroll_and_long = RawCapture {
        ok: true,
        error: None,
        windows: vec![make_window(10, 1, 5, "ai.app", [0, 0, 1080, 2400])],
        nodes: vec![
            // ScrollView (index 0): scrollable (`S`), NOT clickable!
            make_node(
                10,
                -1,
                1,
                "ai.app",
                "android.widget.ScrollView",
                Some("ai.app:id/scroller"),
                None,
                [0, 0, 1080, 2200],
                "VeS",
            ),
            // Inert text directly inside ScrollView (index 1): bounds at y=100..180 (center y=53dp, whereas ScrollView center is y=419dp!).
            make_node(
                10,
                0,
                2,
                "ai.app",
                "android.widget.TextView",
                None,
                Some("Section Header"),
                [40, 100, 600, 180],
                "Ve",
            ),
            // Long >512-char clickable button (index 2).
            make_node(
                10,
                0,
                3,
                "ai.app",
                "android.widget.Button",
                Some("ai.app:id/long_btn"),
                Some(&long_a),
                [40, 300, 900, 440],
                "Vec",
            ),
        ],
    };
    let mut scroll_tracker = RefTracker::default();
    let scroll_snap =
        scroll_tracker.normalize(&raw_scroll_and_long, &screen, Some(77), false, false, None);
    let header_match = resolve_selector(
        &SelectorQuery {
            text: Some("Section Header"),
            exact: true,
            require_enabled: true,
            ..Default::default()
        },
        &scroll_snap,
        scroll_tracker.last_elements(),
    )
    .unwrap();
    assert_eq!(
        header_match.role, "text",
        "inert text inside ScrollView must not promote to ScrollView: {header_match:#?}"
    );
    assert!(
        header_match.bounds.height < 100.0,
        "matched bounds must remain the label's own bounds, not the ScrollView's: {:?}",
        header_match.bounds
    );

    let long_match = resolve_selector(
        &SelectorQuery {
            text: Some(&long_a),
            exact: true,
            require_enabled: true,
            ..Default::default()
        },
        &scroll_snap,
        scroll_tracker.last_elements(),
    )
    .unwrap();
    assert_eq!(
        long_match.resource_id.as_deref(),
        Some("ai.app:id/long_btn")
    );
    assert!(
        long_match.label.as_deref().unwrap().contains("…(+"),
        "wire JSON label should remain truncated while full text matched"
    );
    let mut raw_long_b = raw_scroll_and_long.clone();
    raw_long_b.nodes[2].txt = Some(long_b);
    let scroll_snap_b =
        scroll_tracker.normalize(&raw_long_b, &screen, Some(77), false, false, None);
    assert_ne!(
        scroll_snap.interaction_hash, scroll_snap_b.interaction_hash,
        "text changes past char 512 must still update interactionHash"
    );

    // 2. Cross-process coordination:
    //    (a) `paste_text_ephemeral` (used by `Session::text` / desktop `SimulatorPane`) disconnects
    //        immediately after pasting (`stdin_open` becomes `false` with zero idle hold).
    super::a11y::forget_device(udid);
    let eph = paste_text_ephemeral(&target, " Café 🚀", &cancel).unwrap();
    assert!(eph.verified);
    let eph_stdin = Arc::clone(&state.lock().stdin_open);
    let eph_deadline = Instant::now() + Duration::from_secs(2);
    while eph_stdin.load(Ordering::SeqCst) && Instant::now() < eph_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !eph_stdin.load(Ordering::SeqCst),
        "ephemeral Session::text paste must release UiAutomation immediately on completion"
    );

    //    (b) When a sibling River Pilot process holds a warm helper (`sibling_helper_running` +
    //        `ui_automation_conflict`), `inspect` preempts ONLY our helper class and succeeds, and
    //        `release_device` can also release a sibling helper directly once live PID/serial match!
    super::a11y::set_test_live_target(
        udid,
        Some(super::a11y::TestLiveTarget {
            target: target.clone(),
            alive: true,
        }),
    );
    {
        let mut st = state.lock();
        st.sibling_helper_running = true;
        st.ui_automation_conflict = true;
    }
    let preempted = inspect_with_target(&target, &screen, true, false, None, &cancel).unwrap();
    assert!(!preempted.elements.is_empty());
    assert!(release_device(udid, &cancel).unwrap());
    state.lock().sibling_helper_running = true;
    assert!(
        release_device(udid, &cancel).unwrap(),
        "release_device must also release a sibling River Pilot helper on the same emulator"
    );

    //    (c) Cached serial reuse safety: if AVD A (`pid = 1111` on `emulator-5554`) exits and AVD B
    //        (`pid = 2222`) reuses `emulator-5554`, `forget_device(AVD_A)` and `release_device(AVD_A)`
    //        must NEVER send `pkill` to AVD B's helper!
    let udid_a = "android:Reuse_AVD_A";
    let udid_b = "android:Reuse_AVD_B";
    let mut target_a = target.clone();
    target_a.udid = udid_a.into();
    target_a.pid = Some(1111);
    let mut target_b = target.clone();
    target_b.udid = udid_b.into();
    target_b.pid = Some(2222);

    super::a11y::set_test_live_target(
        udid_a,
        Some(super::a11y::TestLiveTarget {
            target: target_a.clone(),
            alive: true,
        }),
    );
    let _ = inspect_with_target(&target_a, &screen, true, false, None, &cancel).unwrap();
    assert!(release_device(udid_a, &cancel).unwrap());
    // Re-populate remembered target for A, then simulate A exiting and B taking `emulator-5554`!
    let _ = inspect_with_target(&target_a, &screen, true, false, None, &cancel).unwrap();
    super::a11y::set_test_live_target(
        udid_a,
        Some(super::a11y::TestLiveTarget {
            target: target_a.clone(),
            alive: false,
        }),
    );
    super::a11y::set_test_live_target(
        udid_b,
        Some(super::a11y::TestLiveTarget {
            target: target_b.clone(),
            alive: true,
        }),
    );
    state.lock().sibling_helper_running = true;
    super::a11y::forget_device(udid_a);
    assert!(
        state.lock().sibling_helper_running,
        "forget_device on exited AVD A must not terminate AVD B's helper on reused serial"
    );
    assert!(
        !release_device(udid_a, &cancel).unwrap(),
        "release_device on exited AVD A must not terminate AVD B's helper on reused serial"
    );
    assert!(state.lock().sibling_helper_running);
    assert!(
        release_device(udid_b, &cancel).unwrap(),
        "release_device on live AVD B must terminate AVD B's helper"
    );
    assert!(!state.lock().sibling_helper_running);
    super::a11y::set_test_live_target(udid_a, None);
    super::a11y::set_test_live_target(udid_b, None);
    super::a11y::set_test_live_target(udid, None);
    super::a11y::forget_device(udid);

    // 3. Input focus in `interactionHash`: moving input focus from editable field A to editable
    //    field B (with unchanged labels, bounds, and keyboard visibility) MUST flip
    //    `interactionHash` so selector-less guarded `type` rejects the stale guard!
    let udid_focus = "android:Focus_Guard_AVD";
    let mut target_focus = target.clone();
    target_focus.udid = udid_focus.into();
    state.lock().custom_tree_response = Some(json!({
        "ok": true,
        "sdkInt": 36,
        "windows": [{
            "id": 1, "type": 1, "layer": 1, "active": true, "focused": true,
            "pkg": "ai.app", "b": [0, 0, 1080, 2400]
        }],
        "nodes": [
            {
                "w": 1, "p": -1, "sn": 30,
                "pkg": "ai.app", "cls": "android.widget.LinearLayout",
                "b": [0, 0, 1080, 2400], "f": "Ve"
            },
            {
                "w": 1, "p": 0, "sn": 31,
                "pkg": "ai.app", "cls": "android.widget.EditText",
                "rid": "ai.app:id/field_a", "hint": "First field",
                "b": [40, 200, 1000, 340], "f": "VeEfF", "a": [16, 32768, 2097152]
            },
            {
                "w": 1, "p": 0, "sn": 32,
                "pkg": "ai.app", "cls": "android.widget.EditText",
                "rid": "ai.app:id/field_b", "hint": "Second field",
                "b": [40, 400, 1000, 540], "f": "VeEf", "a": [16, 32768, 2097152]
            }
        ]
    }));
    let snap_focus_a =
        inspect_with_target(&target_focus, &screen, true, false, None, &cancel).unwrap();
    // Move focus from `field_a` (`VeEfF` -> `VeEf`) to `field_b` (`VeEf` -> `VeEfF`) without
    // changing labels, bounds, or keyboard visibility!
    state.lock().custom_tree_response = Some(json!({
        "ok": true,
        "sdkInt": 36,
        "windows": [{
            "id": 1, "type": 1, "layer": 1, "active": true, "focused": true,
            "pkg": "ai.app", "b": [0, 0, 1080, 2400]
        }],
        "nodes": [
            {
                "w": 1, "p": -1, "sn": 30,
                "pkg": "ai.app", "cls": "android.widget.LinearLayout",
                "b": [0, 0, 1080, 2400], "f": "Ve"
            },
            {
                "w": 1, "p": 0, "sn": 31,
                "pkg": "ai.app", "cls": "android.widget.EditText",
                "rid": "ai.app:id/field_a", "hint": "First field",
                "b": [40, 200, 1000, 340], "f": "VeEf", "a": [16, 32768, 2097152]
            },
            {
                "w": 1, "p": 0, "sn": 32,
                "pkg": "ai.app", "cls": "android.widget.EditText",
                "rid": "ai.app:id/field_b", "hint": "Second field",
                "b": [40, 400, 1000, 540], "f": "VeEfF", "a": [16, 32768, 2097152]
            }
        ]
    }));
    let stale_focus_err = super::a11y::verify_interaction_hash_with_target(
        &target_focus,
        &screen,
        &snap_focus_a.interaction_hash,
        &cancel,
    )
    .unwrap_err()
    .to_string();
    assert!(
        stale_focus_err.contains("stale_interaction"),
        "focus change between editable fields must invalidate interactionHash: {stale_focus_err}"
    );
    let snap_focus_b =
        inspect_with_target(&target_focus, &screen, true, false, None, &cancel).unwrap();
    assert_ne!(snap_focus_a.interaction_hash, snap_focus_b.interaction_hash);
    super::a11y::forget_device(udid_focus);

    // 4. Portrait `inspect` -> `rotate(Right)` -> landscape `inspect` & right-edge selector WITHOUT
    //    any intervening `snapshot()` call (Unix-only since `simulator::android::tests` is `#[cfg(unix)]`).
    #[cfg(unix)]
    {
        let udid_rot = "android:Rotate_AVD";
        let mut target_rot = target.clone();
        target_rot.udid = udid_rot.into();
        let mut ms = super::tests::MockState::default();
        ms.booted = true;
        ms.rotation = Some(vec![0.0, 0.0, 0.0]);
        ms.rotates_landscape = true;
        let mock_grpc_state = Arc::new(Mutex::new(ms));
        let grpc_server = super::tests::start_mock_server(Arc::clone(&mock_grpc_state));
        let mut rot_session = super::session::Session::open_endpoint(
            &super::tests::plain_endpoint(grpc_server.port),
            None,
            crate::simulator::StreamOptions::default(),
            &cancel,
        )
        .unwrap();
        rot_session.set_helper_target_for_test(target_rot);

        // Portrait initial `inspect` (`1080x2400`, `360x800` pt):
        state.lock().custom_tree_response = None;
        assert_eq!(
            (
                rot_session.screen().width_px,
                rot_session.screen().height_px
            ),
            (1080, 2400)
        );
        let portrait_snap = rot_session
            .inspect_tree(true, false, None, &cancel)
            .unwrap();
        assert!(!portrait_snap.elements.is_empty());

        // Now rotate to landscape (`2400x1080`, `800x360` pt) and place a button on the far right
        // (`x = 1800..2200` px = `600..733.3` pt, completely outside portrait `width_px = 1080`!).
        state.lock().custom_tree_response = Some(json!({
            "ok": true,
            "sdkInt": 36,
            "windows": [{
                "id": 1,
                "type": 1,
                "layer": 1,
                "active": true,
                "focused": true,
                "pkg": "ai.app",
                "title": "Landscape",
                "b": [0, 0, 2400, 1080]
            }],
            "nodes": [
                {
                    "w": 1, "p": -1, "sn": 20,
                    "pkg": "ai.app", "cls": "android.widget.FrameLayout",
                    "b": [0, 0, 2400, 1080], "f": "Ve"
                },
                {
                    "w": 1, "p": 0, "sn": 21,
                    "pkg": "ai.app", "cls": "android.widget.Button",
                    "rid": "ai.app:id/landscape_right_btn",
                    "txt": "Right Edge Action",
                    "b": [1800, 200, 2200, 320], "f": "Vec", "a": [16]
                }
            ]
        }));

        rot_session
            .rotate(crate::simulator::RotationDirection::Right, &cancel)
            .unwrap();
        // NO `rot_session.snapshot(...)` in between!
        let landscape_snap = rot_session
            .inspect_tree(true, false, None, &cancel)
            .unwrap();
        assert_eq!(
            (
                rot_session.screen().width_px,
                rot_session.screen().height_px
            ),
            (2400, 1080)
        );
        assert_eq!(
            landscape_snap.elements.len(),
            1,
            "right-edge landscape control at x=1800..2200px must not be clipped to stale portrait 1080px width"
        );
        assert!(
            landscape_snap.elements[0].bounds.x >= 599.0
                && landscape_snap.elements[0].bounds.width >= 130.0
        );

        // Selector resolution and `verify_interaction_hash` also refresh screen geometry even when
        // rotation happened asynchronously after `rotate()` returned!
        mock_grpc_state.lock().landscape_snapshot = false;
        let _ = rot_session
            .inspect_tree(true, false, None, &cancel)
            .unwrap();
        assert_eq!(rot_session.screen().width_px, 1080);
        // Flip emulator orientation externally without calling `rotate()` or `snapshot()`!
        mock_grpc_state.lock().landscape_snapshot = true;
        let (resolved_right, clicked_right) = rot_session
            .resolve_selector_element(
                &SelectorQuery {
                    text: Some("Right Edge Action"),
                    ..Default::default()
                },
                true,
                &cancel,
            )
            .unwrap();
        assert!(clicked_right);
        assert_eq!(
            resolved_right.resource_id.as_deref(),
            Some("ai.app:id/landscape_right_btn")
        );
        rot_session
            .verify_interaction_hash(&landscape_snap.interaction_hash, &cancel)
            .unwrap();
        rot_session.close();
        super::a11y::forget_device(udid_rot);
    }
}
