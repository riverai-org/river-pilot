use serde_json::json;

use crate::phones::{REPORTED, describe, endpoint_settled};

#[test]
fn status_says_how_phones_connect_and_lists_the_paired_ones() {
    let ready = json!({
        "connections": {"phones": true, "relays": "public", "lookup": "public", "listen": "all", "port": 7842},
        "endpoint": {"state": "ready", "id": "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6",
            "port": 7842, "homeRelay": "https://relay-b.example./", "addrs": [], "missing": []},
        "listener": {"state": "listening", "address": "ada-mac.tail1234.ts.net", "port": 8722,
            "bound": ["100.101.102.103"], "private": true},
        "duplicateKey": false,
        "phones": [
            {"id": "0123456789abcdef0123456789abcdef", "name": "Ada's iPhone", "platform": "ios",
                "pairedAt": "2026-11-23T20:00:00.000Z", "model": "iPhone 17 Pro", "os": "iOS 27.1",
                "appVersion": "1.4", "connected": true, "path": "relayed",
                "relay": "relay-b.example", "reportedIp": "203.0.113.9"},
            {"id": "fedcba9876543210fedcba9876543210", "name": "Pixel", "platform": "android",
                "pairedAt": "2026-11-20T20:00:00.000Z", "connected": false, "path": "wss",
                "ip": "100.64.1.2", "ipKind": "tailscale", "lastActiveAt": "2026-11-29T08:00:00.000Z"},
        ],
    });
    let text = describe(&ready);
    assert!(
        text.contains("Phones may connect over Iroh: endpoint ae58ff88"),
        "{text}"
    );
    assert!(text.contains("n0.computer's public relays"), "{text}");
    assert!(text.contains("never content"), "{text}");
    assert!(
        text.contains("Phones paired with an older app still connect at ada-mac.tail1234.ts.net port 8722 (wss://)"),
        "{text}"
    );
    let lines: Vec<&str> = text.lines().collect();
    let header = lines
        .iter()
        .position(|line| line.starts_with("ID"))
        .expect("a table");
    assert!(lines[header].contains("CONNECTION"), "{text}");
    let ada = lines[header + 1];
    assert!(ada.starts_with("01234567  Ada's iPhone"), "{text}");
    assert!(
        ada.contains("iPhone 17 Pro · iOS 27.1 · River Pilot 1.4"),
        "{text}"
    );
    assert!(ada.contains("Iroh, relayed via relay-b.example"), "{text}");
    assert!(ada.contains("connected now"), "{text}");
    let pixel = lines[header + 2];
    assert!(pixel.contains("Android · older River Pilot app"), "{text}");
    assert!(pixel.contains("older app (wss://)"), "{text}");
    assert!(pixel.contains("100.64.1.2 (Tailscale)"), "{text}");
    assert!(pixel.contains("2026-11-29T08:00:00.000Z"), "{text}");
}

/// Wherever the address a phone reports for itself is shown, it says it is
/// the phone's word: the table marks every one, and the JSON names it
/// `reportedIp`, apart from the address this computer saw.
#[test]
fn a_reported_address_is_always_marked_as_the_phones_word() {
    let status = json!({
        "endpoint": {"state": "ready", "id": "e", "port": 1, "missing": []},
        "listener": {"state": "off"},
        "phones": [
            {"id": "0123456789abcdef0123456789abcdef", "name": "A", "platform": "ios",
                "pairedAt": "2026-11-23T20:00:00.000Z", "connected": true, "path": "relayed",
                "relay": "relay.example", "reportedIp": "203.0.113.9"},
            {"id": "1123456789abcdef0123456789abcdef", "name": "B", "platform": "ios",
                "pairedAt": "2026-11-23T20:00:00.000Z", "connected": false, "path": "direct",
                "ip": "192.168.1.30", "ipKind": "lan", "reportedIp": "2001:db8::7"},
        ],
    });
    let text = describe(&status);
    for reported in ["203.0.113.9", "2001:db8::7"] {
        let at = text.find(reported).expect("shown");
        assert!(
            text[at..].starts_with(&format!("{reported} ({REPORTED})")),
            "{text}"
        );
        assert_eq!(text.matches(reported).count(), 1, "{text}");
    }
    assert!(
        text.contains("192.168.1.30 (local network), 2001:db8::7 (reported by the phone)"),
        "the address this computer saw comes first, with its network: {text}"
    );
}

#[test]
fn status_says_why_phones_cannot_connect() {
    let taken = json!({
        "connections": {"phones": true},
        "endpoint": {"state": "failed", "port": 7842, "error": "binding: address in use", "portInUse": true},
        "listener": {"state": "off"},
        "phones": [],
    });
    let text = describe(&taken);
    assert!(text.contains("UDP port 7842 is in use"), "{text}");
    assert!(text.contains("--port"), "{text}");
    assert!(text.contains("No phones are paired"), "{text}");

    let copied = json!({
        "endpoint": {"state": "ready", "id": "e", "port": 1, "missing": []},
        "listener": {"state": "off"},
        "duplicateKey": true,
        "phones": [],
    });
    assert!(
        describe(&copied).contains("another computer is using this computer's connection key"),
        "{}",
        describe(&copied)
    );

    let waiting = json!({
        "endpoint": {"state": "off"},
        "listener": {"state": "waiting", "error": "listening on 100.101.102.103:8722: address not available"},
        "phones": [],
    });
    assert!(
        describe(&waiting).contains("cannot listen yet: listening on 100.101.102.103:8722"),
        "{}",
        describe(&waiting)
    );
    let off = json!({"endpoint": {"state": "off"}, "listener": {"state": "off"}, "phones": []});
    assert!(
        describe(&off).contains("`river-pilot-daemon phones enable` allows them"),
        "{}",
        describe(&off)
    );
    assert!(
        !describe(&off).contains("dismiss-notice"),
        "no migration notice when notice is absent"
    );

    let with_notice = json!({
        "connections": {"phones": true, "relays": "public"},
        "endpoint": {"state": "ready", "id": "e", "port": 7842, "missing": []},
        "listener": {"state": "off"},
        "notice": "relays",
        "phones": [],
    });
    let text = describe(&with_notice);
    assert!(text.contains("--relays none"), "{text}");
    assert!(text.contains("dismiss-notice"), "{text}");
}

#[test]
fn oversized_phone_fields_are_truncated_in_cli_table() {
    let huge = "A".repeat(100_000);
    let status = json!({
        "endpoint": {"state": "ready", "id": "e", "port": 7842, "missing": []},
        "listener": {"state": "off"},
        "phones": [
            {
                "id": "0123456789abcdef0123456789abcdef",
                "name": huge,
                "platform": "ios",
                "model": "M".repeat(100_000),
                "pairedAt": "2026-11-23T20:00:00.000Z",
                "connected": true,
                "path": "direct",
                "ip": "192.168.1.30",
                "ipKind": "lan"
            },
            {
                "id": "fedcba9876543210fedcba9876543210",
                "name": "Short",
                "platform": "android",
                "pairedAt": "2026-11-23T20:00:00.000Z",
                "connected": false,
                "path": "direct",
                "ip": "192.168.1.31",
                "ipKind": "lan"
            }
        ],
    });
    let text = describe(&status);
    assert!(
        text.len() < 4_096,
        "oversized phone fields flooded CLI table ({} bytes)",
        text.len()
    );
    assert!(
        text.contains('…'),
        "truncated cell should end with ellipsis"
    );
}

#[test]
fn endpoint_settled_requires_matching_revisions_and_allows_legacy_daemons_without_them() {
    assert!(endpoint_settled(&json!({
        "wantedRevision": 2,
        "endpointRevision": 2
    })));
    assert!(!endpoint_settled(&json!({
        "wantedRevision": 2,
        "endpointRevision": 1
    })));
    assert!(endpoint_settled(&json!({
        "endpoint": {"state": "ready"}
    })));
    assert!(!endpoint_settled(&json!({
        "wantedRevision": 2
    })));
}
