use std::net::IpAddr;

use crate::{
    config::Phones,
    phones::{Kind, classify, link, parse_tailscale, private, qr_svg, qr_text, wanted},
};

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

#[test]
fn nothing_listens_until_phones_are_on_and_an_address_is_chosen() {
    assert_eq!(
        wanted(&Phones::default(), None, false),
        None,
        "off by default"
    );
    let on_without_address = Phones {
        enabled: true,
        ..Phones::default()
    };
    assert_eq!(wanted(&on_without_address, None, false), None);
    let address_while_off = Phones {
        address: "100.101.102.103".into(),
        ..Phones::default()
    };
    assert_eq!(wanted(&address_while_off, None, false), None);
    let on = Phones {
        enabled: true,
        address: " ada-mac.tail1234.ts.net ".into(),
        port: 8722,
    };
    let listen = wanted(&on, None, false).expect("on with an address");
    assert_eq!(listen.address, "ada-mac.tail1234.ts.net");
    assert_eq!(listen.port, 8722);
    assert_eq!(
        wanted(
            &Phones {
                port: 0,
                ..on.clone()
            },
            None,
            false
        ),
        None
    );
    // Once connections.toml exists, its switch decides for both paths: the
    // older path never runs while phones are off there.
    let off = river_pilot_net::settings::Connections::default();
    assert_eq!(
        wanted(&on, Some(&off), true),
        None,
        "off in connections.toml"
    );
    let allowed = river_pilot_net::settings::Connections {
        phones: true,
        ..Default::default()
    };
    assert_eq!(wanted(&on, Some(&allowed), true), Some(listen.clone()));
    // A computer that never served wss:// (no move's marker): the
    // phones.toml written for a rollback is never served here.
    assert_eq!(
        wanted(&on, Some(&allowed), false),
        None,
        "a phones.toml provided for a rollback"
    );
}

#[test]
fn a_rollback_fallback_names_only_an_address_the_user_chose() {
    use crate::phones::{Tailscale, fallback_address};
    let tailscale = Tailscale {
        dns_name: Some("ada-mac.tail1234.ts.net.".into()),
        addresses: vec![ip("100.101.102.103"), ip("fd7a:115c:a1e0::1")],
    };
    // Exactly this machine's Tailscale addresses: its MagicDNS name, which
    // stands for those and no other.
    assert_eq!(
        fallback_address(
            &[ip("fd7a:115c:a1e0::1"), ip("100.101.102.103")],
            Some(&tailscale)
        )
        .as_deref(),
        Some("ada-mac.tail1234.ts.net")
    );
    // Only one of them: that address, never the name, which stands for both.
    assert_eq!(
        fallback_address(&[ip("100.101.102.103")], Some(&tailscale)).as_deref(),
        Some("100.101.102.103")
    );
    // Tailscale and a LAN address: the first IPv4.
    assert_eq!(
        fallback_address(
            &[
                ip("fd7a:115c:a1e0::1"),
                ip("192.168.1.5"),
                ip("100.101.102.103")
            ],
            Some(&tailscale)
        )
        .as_deref(),
        Some("192.168.1.5")
    );
    // One address of either family: itself.
    assert_eq!(
        fallback_address(&[ip("2001:db8::5")], None).as_deref(),
        Some("2001:db8::5")
    );
    // Several, none IPv4: the first.
    assert_eq!(
        fallback_address(&[ip("2001:db8::5"), ip("2001:db8::6")], None).as_deref(),
        Some("2001:db8::5")
    );
    // A link-local address needs an interface the older build cannot name.
    assert_eq!(fallback_address(&[ip("fe80::1")], None), None);
    assert_eq!(
        fallback_address(&[ip("fe80::1"), ip("10.0.0.7")], None).as_deref(),
        Some("10.0.0.7")
    );
    assert_eq!(fallback_address(&[], Some(&tailscale)), None);
}

#[test]
fn a_pairing_link_carries_the_url_pin_code_and_host() {
    let pairing = link(
        "ada-mac.tail1234.ts.net.",
        8722,
        "cGlu",
        "Y29kZQ",
        "host-1",
        "Ada's Mac & co",
    );
    assert_eq!(
        pairing,
        "river-pilot://pair?v=1&url=wss%3A%2F%2Fada-mac.tail1234.ts.net%3A8722%2Fclient&pin=cGlu&code=Y29kZQ&host=host-1&name=Ada%27s%20Mac%20%26%20co"
    );
    assert!(
        link("fd7a:115c:a1e0::1", 8722, "p", "c", "h", "n")
            .contains("url=wss%3A%2F%2F%5Bfd7a%3A115c%3Aa1e0%3A%3A1%5D%3A8722%2Fclient"),
        "an IPv6 address is bracketed"
    );
    assert!(link("192.168.1.20", 9000, "p", "c", "h", "n").contains("192.168.1.20%3A9000"));
}

#[test]
fn a_pairing_link_fits_a_qr_code_for_the_screen_and_the_terminal() {
    let pairing = link(
        "ada-macbook-pro.tail1234.ts.net",
        8722,
        &"p".repeat(43),
        &"c".repeat(43),
        &"h".repeat(36),
        &"n".repeat(64),
    );
    let svg = qr_svg(&pairing).unwrap();
    assert!(svg.starts_with("<?xml") && svg.contains("<svg"), "{svg}");
    let text = qr_text(&pairing).unwrap();
    assert!(text.lines().count() > 10, "{text}");
}

#[test]
fn addresses_are_classed_by_the_network_that_reaches_them() {
    let tailscale = [ip("100.101.102.103"), ip("fd7a:115c:a1e0::1")];
    assert_eq!(
        classify(ip("100.101.102.103"), "utun4", &tailscale),
        Kind::Tailscale
    );
    assert_eq!(
        classify(ip("fd7a:115c:a1e0::1"), "utun4", &tailscale),
        Kind::Tailscale
    );
    assert_eq!(
        classify(ip("100.80.1.2"), "tailscale0", &[]),
        Kind::Tailscale,
        "Tailscale's own interface, when its CLI did not answer"
    );
    assert_eq!(
        classify(ip("100.80.1.2"), "utun3", &[]),
        Kind::Vpn,
        "100.64.0.0/10 is shared with other VPNs"
    );
    assert_eq!(classify(ip("10.8.0.2"), "wg0", &[]), Kind::Vpn);
    assert_eq!(classify(ip("192.168.1.20"), "en0", &[]), Kind::Lan);
    assert_eq!(classify(ip("fd12:3456::1"), "en0", &[]), Kind::Lan);
    assert_eq!(classify(ip("203.0.113.9"), "en0", &[]), Kind::Public);
    assert_eq!(classify(ip("2001:db8::1"), "en0", &[]), Kind::Public);
}

#[test]
fn only_private_networks_count_as_private() {
    for address in [
        "10.0.0.1",
        "172.16.0.1",
        "192.168.0.1",
        "100.64.0.1",
        "100.127.255.254",
        "169.254.1.1",
        "127.0.0.1",
        "fd7a:115c:a1e0::1",
        "fe80::1",
        "::1",
    ] {
        assert!(private(ip(address)), "{address}");
    }
    for address in ["8.8.8.8", "100.128.0.1", "172.32.0.1", "2001:db8::1"] {
        assert!(!private(ip(address)), "{address}");
    }
}

#[test]
fn tailscale_status_gives_the_magicdns_name_and_addresses_while_running() {
    let running = br#"{
        "BackendState": "Running",
        "Self": {"DNSName": "ada-mac.tail1234.ts.net.", "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1"]}
    }"#;
    let status = parse_tailscale(running).expect("running");
    assert_eq!(status.dns_name.as_deref(), Some("ada-mac.tail1234.ts.net"));
    assert_eq!(
        status.addresses,
        [ip("100.101.102.103"), ip("fd7a:115c:a1e0::1")]
    );
    let stopped = br#"{"BackendState": "Stopped", "Self": {"DNSName": "", "TailscaleIPs": []}}"#;
    assert_eq!(parse_tailscale(stopped), None);
    let no_magicdns = br#"{"BackendState": "Running", "Self": {"DNSName": "", "TailscaleIPs": ["100.101.102.103"]}}"#;
    assert_eq!(
        parse_tailscale(no_magicdns).and_then(|status| status.dns_name),
        None
    );
    assert_eq!(parse_tailscale(b"not json"), None);
}

#[tokio::test]
async fn only_an_address_typed_as_one_listens_on_every_interface() {
    use crate::phones::resolve;
    assert_eq!(resolve("0.0.0.0").await.unwrap(), [ip("0.0.0.0")]);
    assert_eq!(resolve("[::1]").await.unwrap(), [ip("::1")]);
    let error = resolve("0").await.unwrap_err();
    #[cfg(unix)]
    assert!(
        format!("{error:#}").contains("no address"),
        "a name that resolves to 0.0.0.0 stands for no address: {error:#}"
    );
    #[cfg(windows)]
    assert!(
        format!("{error:#}").contains("no address")
            || format!("{error:#}").contains("looking up 0"),
        "a name that resolves to 0.0.0.0 or fails lookup must be rejected: {error:#}"
    );
    let error = resolve("fe80::1").await.unwrap_err();
    assert!(format!("{error:#}").contains("link-local"), "{error:#}");
    let local = resolve("localhost").await.unwrap();
    assert!(
        !local.is_empty() && local.iter().all(|address| address.is_loopback()),
        "{local:?}"
    );
}

#[tokio::test]
async fn a_reset_closes_every_open_code_and_makes_a_new_key() -> anyhow::Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    use river_pilot_relay_protocol::direct::{CLOSE_CODE_REFUSED, NONCE_BYTES};

    use crate::{
        phone_identity::Identity,
        phone_pairing::admit,
        phone_pairing_tests::{Phone, claim},
    };
    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    crate::phones::own_core_for_test(&core);
    let old = Identity::load_or_create(root.path())?;
    let offers = crate::phones::offers();
    let nonce = [9u8; NONCE_BYTES];
    let pair = |code: &str, pin: &[u8; 32], name: &str| {
        let hello = Phone::new()?.hello(&nonce, Some(pin), claim(code, name))?;
        anyhow::Ok(admit(
            &core.state.store.lock(),
            &offers,
            hello,
            &nonce,
            Some(pin),
            "Ada's Mac",
        ))
    };
    let first = offers.open()?;
    assert!(pair(&first.code, old.pin(), "Ada's iPhone")?.is_ok());
    let stolen = offers.open()?;

    crate::phones::backend(&core, "phone_reset", &serde_json::json!({})).await?;

    let new = Identity::load_or_create(root.path())?;
    assert_ne!(old.pin(), new.pin(), "a reset makes a new key");
    assert!(core.state.store.lock().paired_phones()?.is_empty());
    // A code open before the reset pairs no phone, whichever key the
    // phone signs for.
    for pin in [old.pin(), new.pin()] {
        let refused = pair(&stolen.code, pin, "Thief")?.unwrap_err();
        assert_eq!(refused.code, CLOSE_CODE_REFUSED, "{refused}");
    }
    assert!(core.state.store.lock().paired_phones()?.is_empty());
    Ok(())
}

/// The direct protocol as the phone apps read it: Rust's frames, a pairing
/// link, and a hello Rust signed, in `apps/ios/Fixtures/direct.json`. The
/// Swift and Kotlin tests decode the frames and link, build the same signed
/// bytes, and verify the signature with their platform's crypto.
/// `RIVER_PILOT_UPDATE_FIXTURES=1` rewrites it; otherwise every part but the
/// signature, which differs on each signing, must match, and the signature
/// must verify.
#[test]
fn the_phone_apps_direct_fixture_matches_the_protocol() -> anyhow::Result<()> {
    use anyhow::Context;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use river_pilot_relay_protocol::{
        HostInfo, PROTOCOL,
        direct::{DIRECT_PROTOCOL, DaemonFrame, PhoneFrame, signed_message},
    };
    use serde_json::{Value, json};

    let nonce: [u8; 32] = std::array::from_fn(|i| i as u8);
    let pin: [u8; 32] = std::array::from_fn(|i| 0xA0 ^ i as u8);
    let code = URL_SAFE_NO_PAD.encode([0x5C; 32]);
    let host = HostInfo {
        id: "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f".into(),
        name: "Ada's MacBook Pro".into(),
        protocol: PROTOCOL,
        version: "0.1.0".into(),
    };
    let expected = |hello: Value| -> anyhow::Result<Value> {
        Ok(json!({
            "challenge": serde_json::to_value(DaemonFrame::Challenge {
                protocol: DIRECT_PROTOCOL,
                nonce: URL_SAFE_NO_PAD.encode(nonce),
            })?,
            "welcome": serde_json::to_value(DaemonFrame::Welcome {
                device: "9bda95bda1ef8f1b61f6d47223f4a119".into(),
                host: host.clone(),
                iroh: None,
            })?,
            // The same welcome from a computer that also serves phones over
            // Iroh: the frozen offer both apps read.
            "welcomeWithIroh": serde_json::to_value(DaemonFrame::Welcome {
                device: "9bda95bda1ef8f1b61f6d47223f4a119".into(),
                host: host.clone(),
                iroh: Some(river_pilot_relay_protocol::direct::IrohOffer {
                    endpoint: "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6".into(),
                    relays: vec![
                        "https://relay-a.example./".into(),
                        "https://relay-b.example./".into(),
                    ],
                    lookup: "public".into(),
                    addrs: vec!["192.168.1.20:8722".into(), "[fd7a:115c:a1e0::1]:8722".into()],
                }),
            })?,
            "nonce": URL_SAFE_NO_PAD.encode(nonce),
            "pin": URL_SAFE_NO_PAD.encode(pin),
            "code": code,
            "signedMessage": hex::encode(signed_message(&nonce, Some(&pin))),
            "link": link(
                "ada-mac.tail1234.ts.net",
                8722,
                &URL_SAFE_NO_PAD.encode(pin),
                &code,
                &host.id,
                &host.name,
            ),
            "hello": hello,
        }))
    };
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/ios/Fixtures/direct.json");
    if std::env::var_os("RIVER_PILOT_UPDATE_FIXTURES").is_some() {
        let phone = crate::phone_pairing_tests::Phone::new()?;
        let hello = phone.hello(
            &nonce,
            Some(&pin),
            crate::phone_pairing_tests::claim(&code, "Ada's iPhone"),
        )?;
        let mut fixture = expected(serde_json::to_value(hello)?)?;
        fixture.sort_all_objects();
        fs_err::write(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&fixture)?),
        )?;
    }
    let fixture: Value = serde_json::from_str(&fs_err::read_to_string(&path)?)?;
    let hello = fixture["hello"].clone();
    let mut want = expected(hello.clone())?;
    want.sort_all_objects();
    assert_eq!(
        fixture, want,
        "apps/ios/Fixtures/direct.json is stale: run with RIVER_PILOT_UPDATE_FIXTURES=1 and commit it"
    );
    let PhoneFrame::Hello {
        public_key,
        signature,
        pairing,
    } = serde_json::from_value(hello)?;
    assert_eq!(pairing.context("the fixture hello pairs")?.code, code);
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, URL_SAFE_NO_PAD.decode(public_key)?)
        .verify(
            &signed_message(&nonce, Some(&pin)),
            &URL_SAFE_NO_PAD.decode(signature)?,
        )
        .map_err(|_| anyhow::anyhow!("the fixture hello's signature does not verify"))?;
    Ok(())
}

/// The list Settings and `river-pilot-daemon phones` show: each field from where
/// it comes, the address this computer saw apart from the one the phone
/// reports, a relay's name never taken for a phone's address, and nothing
/// else of the row, its public key included.
#[tokio::test]
async fn the_devices_list_has_its_own_shape() -> anyhow::Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    use river_pilot_relay_protocol::direct::Platform;

    use crate::phone_pairing::PairedPhone;
    let root = tempfile::tempdir()?;
    let core = crate::projector_tests::core(root.path())?;
    crate::phones::own_core_for_test(&core);
    let row = |id: &str, path: Option<&str>, ip: Option<&str>, active: &str| PairedPhone {
        id: id.into(),
        name: format!("phone {id}"),
        platform: Platform::Ios,
        public_key: "SENTINEL-PUBLIC-KEY".into(),
        paired_at: "2026-11-01T00:00:00.000Z".into(),
        last_path: path.map(str::to_owned),
        last_ip: ip.map(str::to_owned),
        last_active_at: Some(active.into()),
        reported_ip: Some(river_pilot_relay_protocol::phone::ReportedIp(
            std::net::IpAddr::from([203, 0, 113, 9]),
        )),
        model: Some("iPhone 17 Pro".into()),
        ..Default::default()
    };
    {
        let store = core.state.store.lock();
        store.pair_phone(&row(
            "a",
            Some("relayed"),
            Some("euc1-1.relay.example"),
            "2026-11-28T00:00:00.000Z",
        ))?;
        store.pair_phone(&row(
            "b",
            Some("direct"),
            Some("192.168.1.30"),
            "2026-11-29T00:00:00.000Z",
        ))?;
        store.pair_phone(&row(
            "c",
            Some("wss"),
            Some("100.64.1.2"),
            "2026-11-27T00:00:00.000Z",
        ))?;
    }
    let listed = crate::phones::phones(&core)?;
    let ids: Vec<&str> = listed.iter().map(|phone| phone.id.as_str()).collect();
    assert_eq!(ids, ["b", "a", "c"], "most recently active first");
    let relayed = &listed[1];
    assert_eq!(relayed.path.as_deref(), Some("relayed"));
    assert_eq!(relayed.relay.as_deref(), Some("euc1-1.relay.example"));
    assert_eq!(relayed.ip, None, "a relay is never a phone's address");
    assert_eq!(relayed.reported_ip.as_deref(), Some("203.0.113.9"));
    assert_eq!(listed[0].ip.as_deref(), Some("192.168.1.30"));
    assert_eq!(listed[0].ip_kind, Some(crate::phones::Kind::Lan));
    assert_eq!(listed[0].relay, None);
    assert_eq!(listed[2].ip.as_deref(), Some("100.64.1.2"));
    assert_eq!(listed[2].ip_kind, Some(crate::phones::Kind::Tailscale));
    assert_eq!(
        relayed.ip_kind, None,
        "a relayed phone's address is unknown here"
    );
    let json = serde_json::to_value(&listed)?;
    assert!(!json.to_string().contains("SENTINEL-PUBLIC-KEY"), "{json}");
    assert_eq!(json[1]["reportedIp"], "203.0.113.9");
    assert!(json[1].get("reportedIpKind").is_none() && json[1].get("ipKind").is_none());
    assert_eq!(json[0]["ipKind"], "lan");
    for (ip, kind) in [
        ("100.101.102.103", crate::phones::Kind::Tailscale),
        ("fd7a:115c:a1e0::1", crate::phones::Kind::Tailscale),
        ("192.168.1.30", crate::phones::Kind::Lan),
        ("::ffff:192.168.1.30", crate::phones::Kind::Lan),
        ("203.0.113.9", crate::phones::Kind::Public),
        ("2001:db8::1", crate::phones::Kind::Public),
    ] {
        assert_eq!(crate::phones::peer_kind(ip.parse()?), kind, "{ip}");
    }
    assert_eq!(json[1]["model"], "iPhone 17 Pro");
    Ok(())
}

/// If a phone test panics after dirtying process-global hooks, flags, gates,
/// or phone config files, dropping its `PhoneTestGuard` still unblocks any
/// parked gate and resets every global before the next test starts.
#[tokio::test]
async fn phone_test_guard_resets_global_state_even_after_a_panic() -> anyhow::Result<()> {
    use std::sync::{Arc, atomic::Ordering};

    let resume = Arc::new(tokio::sync::Notify::new());
    // Enable the waiter before spawning the panicking task so `notify_waiters()`
    // on guard drop cannot fire before registration on any runtime flavor.
    let notified = resume.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    let panicked = tokio::spawn({
        let resume = resume.clone();
        async move {
            let _guard = crate::phones::lock_for_test().await;
            crate::phones::HOLD_MIGRATION.store(true, Ordering::SeqCst);
            crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
            river_pilot_net::log_filter::mark_duplicate_key();
            *crate::phone_endpoint::PUSH_GATE.lock() =
                Some((Arc::new(tokio::sync::Notify::new()), resume));
            let file = crate::config::file();
            fs_err::create_dir_all(crate::config::directory()).unwrap();
            fs_err::write(crate::config::connections_path(&file), "phones = true\n").unwrap();
            fs_err::write(crate::config::moved_marker_path(&file), "moved\n").unwrap();
            panic!("simulated phone test failure");
        }
    })
    .await;
    assert!(panicked.is_err(), "inner task panicked");

    // The parked gate was notified on drop, so the waiter finishes at once.
    tokio::time::timeout(std::time::Duration::from_secs(5), notified)
        .await
        .expect("parked gate unblocked on guard drop");

    // The next phone test acquires the lock cleanly with every global reset.
    let _guard = crate::phones::lock_for_test().await;
    assert!(!crate::phones::HOLD_MIGRATION.load(Ordering::SeqCst));
    assert!(!crate::phone_endpoint::DIRECT_ONLY.load(Ordering::SeqCst));
    assert!(!river_pilot_net::log_filter::duplicate_key());
    assert!(crate::phone_endpoint::PUSH_GATE.lock().is_none());
    let file = crate::config::file();
    assert!(!crate::config::connections_path(&file).exists());
    assert!(!crate::config::moved_marker_path(&file).exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn interfaces_returns_up_loopback_address() {
    let found = crate::phones::interfaces();
    assert!(
        found
            .iter()
            .any(|(name, ip)| !name.is_empty() && ip.is_loopback()),
        "expected an up loopback interface in {found:?}"
    );
}
