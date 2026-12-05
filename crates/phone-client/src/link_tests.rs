use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use river_pilot_net::SecretKey;

use crate::{DaemonAddress, Lookup, PairingLink, PhoneError, parse_pairing_link};

fn invalid(text: &str) -> bool {
    matches!(
        parse_pairing_link(text),
        Err(PhoneError::InvalidInput { .. })
    )
}

#[test]
fn a_version_2_link_names_the_computer_and_its_hints() {
    let node = SecretKey::generate().public().to_string();
    let link = format!(
        "river-pilot://pair?v=2&node={node}&relay=https%3A%2F%2Frelay.example%2F&relay=https%3A%2F%2Fother.example%2F&addr=192.168.1.20%3A8722&addr=%5B2001%3Adb8%3A%3A1%5D%3A8722&code=c0de&host=h1&name=Ada%27s%20Mac"
    );
    let PairingLink::V2 {
        daemon,
        code,
        host,
        name,
    } = parse_pairing_link(&link).unwrap()
    else {
        panic!("expected version 2");
    };
    assert_eq!(
        daemon,
        DaemonAddress {
            endpoint_id: node.clone(),
            relays: vec![
                "https://relay.example/".into(),
                "https://other.example/".into()
            ],
            lookup: Lookup::None,
            addrs: vec!["192.168.1.20:8722".into(), "[2001:db8::1]:8722".into()],
        }
    );
    assert_eq!(
        (code.as_str(), host.as_str(), name.as_str()),
        ("c0de", "h1", "Ada's Mac")
    );

    let with_lookup =
        format!("river-pilot://pair?v=2&node={node}&lookup=public&code=c&host=h&name=n");
    match parse_pairing_link(&with_lookup).unwrap() {
        PairingLink::V2 { daemon, .. } => assert_eq!(daemon.lookup, Lookup::Public),
        PairingLink::V1 { .. } => panic!("expected version 2"),
    }
}

#[test]
fn a_version_1_link_still_reads() {
    let pin = URL_SAFE_NO_PAD.encode([7u8; 32]);
    let code = URL_SAFE_NO_PAD.encode([2u8; 32]);
    let link = format!(
        "river-pilot://pair?v=1&url=wss%3A%2F%2F127.0.0.1%3A8722%2Fclient&pin={pin}&code={code}&host=h&name=n"
    );
    match parse_pairing_link(&link).unwrap() {
        PairingLink::V1 { url, pin, .. } => {
            assert_eq!(url, "wss://127.0.0.1:8722/client");
            assert_eq!(pin, vec![7u8; 32]);
        }
        PairingLink::V2 { .. } => panic!("expected version 1"),
    }
}

#[test]
fn a_link_that_cannot_be_used_is_refused() {
    let node = SecretKey::generate().public().to_string();
    let pin = URL_SAFE_NO_PAD.encode([7u8; 32]);
    assert!(invalid("https://example.com/?v=2"));
    assert!(invalid("river-pilot://pair?v=3&code=c&host=h&name=n"));
    assert!(
        invalid(&format!("river-pilot://pair?v=2&node={node}&code=c&host=h")),
        "no name"
    );
    assert!(invalid(
        "river-pilot://pair?v=2&node=nonsense&code=c&host=h&name=n"
    ));
    assert!(
        invalid(&format!(
            "river-pilot://pair?v=2&node={node}&relay=http%3A%2F%2Frelay.example%2F&code=c&host=h&name=n"
        )),
        "relays are https only"
    );
    assert!(invalid(&format!(
        "river-pilot://pair?v=2&node={node}&addr=nowhere&code=c&host=h&name=n"
    )));
    assert!(invalid(&format!(
        "river-pilot://pair?v=2&node={node}&lookup=ftp%3A%2F%2Fx&code=c&host=h&name=n"
    )));
    assert!(
        invalid(&format!(
            "river-pilot://pair?v=2&node={node}&code=a&code=b&host=h&name=n"
        )),
        "two codes"
    );
    let code = URL_SAFE_NO_PAD.encode([2u8; 32]);
    assert!(invalid(&format!(
        "river-pilot://pair?v=1&url=wss%3A%2F%2Fh%2Fclient&pin=short&code={code}&host=h&name=n"
    )));
    // Everything else in it is good, so only the scheme refuses it.
    assert!(invalid(&format!(
        "river-pilot://pair?v=1&url=http%3A%2F%2Fh%2Fclient&pin={pin}&code={code}&host=h&name=n"
    )));
}

#[test]
fn no_code_is_ever_printed() {
    let node = SecretKey::generate().public().to_string();
    let link = parse_pairing_link(&format!(
        "river-pilot://pair?v=2&node={node}&code=s3cret-code&host=h&name=n"
    ))
    .unwrap();
    assert!(!format!("{link:?}").contains("s3cret-code"));
    let claim = crate::PairingClaim {
        code: "s3cret-code".into(),
        name: "n".into(),
    };
    assert!(!format!("{claim:?}").contains("s3cret-code"));
    let refused =
        parse_pairing_link("river-pilot://pair?v=2&node=bad&code=s3cret-code&host=h&name=n")
            .unwrap_err();
    assert!(!refused.to_string().contains("s3cret-code"));
}

/// The version 1 links both apps' own tests read, and the ways they read
/// them, so this reader can stand in for theirs (`DirectTests.swift`'s and
/// `DirectTest.kt`'s `aMalformedPairingLinkIsRefused`).
#[test]
fn a_version_1_link_reads_as_both_apps_read_it() {
    let pin = URL_SAFE_NO_PAD.encode([1u8; 32]);
    let code = URL_SAFE_NO_PAD.encode([2u8; 32]);
    let url = "wss%3A%2F%2F192.168.1.20%3A8722%2Fclient";
    let cases: Vec<(String, bool)> = vec![
        // Both apps' cases.
        (
            format!("river-pilot://pair?v=1&url={url}&pin={pin}&code={code}&host=h&name=n"),
            true,
        ),
        ("https://example.com/?v=1".into(), false),
        (
            format!(
                "river-pilot://pair?v=1&url=ws%3A%2F%2Fh%3A1%2Fclient&pin={pin}&code={code}&host=h"
            ),
            false,
        ),
        (
            format!("river-pilot://pair?v=1&url={url}&pin=AAAA&code={code}&host=h"),
            false,
        ),
        (
            format!("river-pilot://pair?v=1&url={url}&pin={pin}&code=bad!&host=h"),
            false,
        ),
        (
            format!("river-pilot://pair?v=1&url={url}&pin={pin}&code={code}"),
            false,
        ),
        ("river-pilot://pair?v=1&url=%".into(), false),
        (format!("river-pilot://pair?v=1&url=%zz&pin={pin}"), false),
        ("river-pilot://pair?v=1&name=%E2%8".into(), false),
        // How they read the rest.
        (
            format!("river-pilot://pair?v=1&url={url}&pin={pin}&code={code}&host=h"),
            true,
        ),
        (
            format!("RIVER-PILOT://PAIR?v=1&url={url}&pin={pin}&code={code}&host=h&name=n"),
            true,
        ),
        (
            format!(
                "river-pilot://pair?v=1&url=wss%3A%2F%2Fh%3A1%2Fother&pin={pin}&code={code}&host=h"
            ),
            false,
        ),
        (
            format!("river-pilot://pair?v=1&url=wss%3A%2F%2Fh%3A1&pin={pin}&code={code}&host=h"),
            false,
        ),
        (
            format!(
                "river-pilot://pair?v=1&url=WSS%3A%2F%2Fh%3A1%2Fclient&pin={pin}&code={code}&host=h"
            ),
            false,
        ),
        (
            format!(
                "river-pilot://pair?v=1&url={url}&pin={pin}&code={}&host=h",
                URL_SAFE_NO_PAD.encode([2u8; 16])
            ),
            false,
        ),
        (
            format!("river-pilot://pair?v=1&url={url}&pin={pin}=&code={code}&host=h"),
            false,
        ),
        (
            format!("river-pilot://pair?v=1&url={url}&pin={pin}&code={code}&host="),
            false,
        ),
        (
            format!("river-pilot://pair?url={url}&pin={pin}&code={code}&host=h"),
            false,
        ),
        (
            format!("river-pilot://pair?v=1&url={url}&pin={pin}&code={code}&host=h&host=other"),
            true,
        ),
    ];
    for (link, accepted) in cases {
        let read = parse_pairing_link(&link);
        assert_eq!(read.is_ok(), accepted, "{link}: {read:?}");
        if let Err(PhoneError::InvalidInput { reason }) = &read {
            assert!(
                !reason.contains(&code),
                "the reason names no code: {reason}"
            );
            assert!(
                !reason.contains('%'),
                "the reason repeats no link: {reason}"
            );
        }
    }
    // A field given twice is read as its first, and `name` may be absent.
    let PairingLink::V1 { host, name, .. } = parse_pairing_link(&format!(
        "river-pilot://pair?v=1&url={url}&pin={pin}&code={code}&host=h&host=other"
    ))
    .unwrap() else {
        panic!("expected version 1");
    };
    assert_eq!((host.as_str(), name.as_str()), ("h", ""));
}

/// The link the apps' fixture carries (`apps/ios/Fixtures/direct.json`,
/// which both apps' tests read), with the white space a scan may add.
#[test]
fn the_apps_fixture_link_reads_with_every_field() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/ios/Fixtures/direct.json");
    let fixture: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let text = |key: &str| fixture[key].as_str().unwrap().to_owned();
    let PairingLink::V1 {
        url,
        pin,
        code,
        host,
        name,
    } = parse_pairing_link(&format!(" {}\n", text("link"))).unwrap()
    else {
        panic!("expected version 1");
    };
    assert_eq!(url, "wss://ada-mac.tail1234.ts.net:8722/client");
    assert_eq!(pin, URL_SAFE_NO_PAD.decode(text("pin")).unwrap());
    assert_eq!(code, text("code"));
    assert_eq!(host, "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f");
    assert_eq!(name, "Ada's MacBook Pro");
}

#[test]
fn a_version_2_link_names_its_lookup_once() {
    let node = river_pilot_net::SecretKey::generate().public().to_string();
    let link =
        |lookups: &str| format!("river-pilot://pair?v=2&node={node}{lookups}&code=c&host=h&name=n");
    assert!(parse_pairing_link(&link("&lookup=public")).is_ok());
    assert!(parse_pairing_link(&link("")).is_ok());
    assert!(parse_pairing_link(&link("&lookup=public&lookup=none")).is_err());
    assert!(parse_pairing_link(&link("&lookup=public&lookup=public")).is_err());
}

/// What the shared reader makes of each probe the iOS and Android apps'
/// own readers were compared on, link by link: a refusal, or the link as
/// read, its URL as the URL parser normalised it (what the phone dials).
fn probe(text: &str) -> String {
    match parse_pairing_link(text) {
        Ok(PairingLink::V1 {
            url,
            pin,
            code,
            host,
            name,
        }) => format!(
            "ok url={url} pin={} code={} host={host} name={}",
            pin.len(),
            code.len(),
            name.escape_debug()
        ),
        Ok(PairingLink::V2 { .. }) => "v2".into(),
        Err(_) => "refused".into(),
    }
}

/// The apps' probe links: every edge their readers were compared on.
fn probes() -> Vec<(&'static str, String)> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let b64 = |byte: u8, count: usize| URL_SAFE_NO_PAD.encode(vec![byte; count]);
    let pin = b64(7, 32);
    let code = b64(9, 32);
    let url = "wss%3A%2F%2F192.0.2.1%3A7842%2Fclient";
    let link = |fields: &str| format!("river-pilot://pair?{fields}");
    let base = format!("v=1&url={url}&pin={pin}&code={code}&host=h1&name=Desk");
    let with_url = |u: &str| link(&base.replace(url, u));
    let with_name = |n: &str| link(&base.replace("name=Desk", n));
    let pin_nonzero = format!("{}B", &pin[..pin.len() - 1]);
    let standard = base64::engine::general_purpose::STANDARD_NO_PAD
        .encode([0xFB; 32])
        .replace('+', "%2B")
        .replace('/', "%2F");
    let escaped_code = format!("{}%{:02X}{}", &code[..10], code.as_bytes()[10], &code[11..]);
    vec![
        ("baseline", link(&base)),
        ("name plus", with_name("name=Ada+Mac")),
        ("name %2B", with_name("name=Ada%2BMac")),
        ("name raw space", with_name("name=Ada Mac")),
        ("name hash", with_name("name=Desk#x")),
        ("name raw unicode", with_name("name=Désk")),
        ("name %FF", with_name("name=%FF")),
        ("name %zz", with_name("name=%zz")),
        ("name a=b", with_name("name=a=b")),
        ("name missing", link(&base.replace("&name=Desk", ""))),
        ("name empty", with_name("name=")),
        ("name no =", with_name("name")),
        ("name twice", link(&format!("{base}&name=Other"))),
        ("field name encoded", with_name("n%61me=Desk")),
        ("v twice", link(&format!("{base}&v=2"))),
        ("v encoded", link(&base.replace("v=1", "v=%31"))),
        ("v empty", link(&base.replace("v=1", "v="))),
        ("host missing", link(&base.replace("&host=h1", ""))),
        ("host plus", link(&base.replace("host=h1", "host=h+1"))),
        ("unknown field", link(&format!("{base}&extra=1"))),
        ("empty pairs", link(&base.replace("&host", "&&host"))),
        ("prefix upper", format!("RIVER-PILOT://PAIR?{base}")),
        ("whitespace", format!("  \n{}\n ", link(&base))),
        ("url raw", with_url("wss://192.0.2.1:7842/client")),
        (
            "url trailing slash",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%2F"),
        ),
        (
            "url path escaped",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2F%2563lient"),
        ),
        (
            "url scheme upper",
            with_url("WSS%3A%2F%2F192.0.2.1%3A7842%2Fclient"),
        ),
        ("url no host", with_url("wss%3A%2F%2F%2Fclient")),
        (
            "url port 99999",
            with_url("wss%3A%2F%2F192.0.2.1%3A99999%2Fclient"),
        ),
        ("url no port", with_url("wss%3A%2F%2F192.0.2.1%2Fclient")),
        (
            "url query",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%3Fx%3D1"),
        ),
        (
            "url fragment",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%23x"),
        ),
        (
            "url userinfo",
            with_url("wss%3A%2F%2Fu%40192.0.2.1%3A7842%2Fclient"),
        ),
        (
            "url ipv6",
            with_url("wss%3A%2F%2F%5B%3A%3A1%5D%3A7842%2Fclient"),
        ),
        (
            "url host name",
            with_url("wss%3A%2F%2Fmac.local%3A7842%2Fclient"),
        ),
        (
            "url host unicode",
            with_url("wss%3A%2F%2Fb%C3%BCcher.local%3A7842%2Fclient"),
        ),
        (
            "url space",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2Fcli%20ent"),
        ),
        (
            "url backslash",
            with_url("wss%3A%5C%5C192.0.2.1%3A7842%2Fclient"),
        ),
        (
            "pin padded",
            link(&base.replace(&format!("pin={pin}"), &format!("pin={pin}%3D"))),
        ),
        (
            "pin nonzero bits",
            link(&base.replace(&format!("pin={pin}"), &format!("pin={pin_nonzero}"))),
        ),
        (
            "pin standard alphabet",
            link(&base.replace(&format!("pin={pin}"), &format!("pin={standard}"))),
        ),
        (
            "pin 31",
            link(&base.replace(&format!("pin={pin}"), &format!("pin={}", b64(7, 31)))),
        ),
        (
            "code 31",
            link(&base.replace(&format!("code={code}"), &format!("code={}", b64(9, 31)))),
        ),
        (
            "code 33",
            link(&base.replace(&format!("code={code}"), &format!("code={}", b64(9, 33)))),
        ),
        (
            "code escaped letters",
            link(&base.replace(&format!("code={code}"), &format!("code={escaped_code}"))),
        ),
        (
            "river-pilot: magicdns",
            with_url("wss%3A%2F%2Fada-mac.tail1234.ts.net%3A8722%2Fclient")
                .replace("name=Desk", "name=Ada%27s%20Mac%20%26%20co"),
        ),
        (
            "river-pilot: ipv6",
            with_url("wss%3A%2F%2F%5Bfd7a%3A115c%3Aa1e0%3A%3A1%5D%3A8722%2Fclient"),
        ),
        (
            "river-pilot: lan ipv4",
            with_url("wss%3A%2F%2F192.168.1.20%3A8722%2Fclient"),
        ),
        (
            "river-pilot: emoji name",
            with_name("name=%F0%9F%9A%A2%20Desk"),
        ),
        (
            "river-pilot: host name with underscore",
            with_url("wss%3A%2F%2Fmy_box.local%3A8722%2Fclient"),
        ),
        (
            "river-pilot: host name with digits first",
            with_url("wss%3A%2F%2F3com.example%3A8722%2Fclient"),
        ),
        (
            "river-pilot: single-label host",
            with_url("wss%3A%2F%2Fdevbox%3A8722%2Fclient"),
        ),
        ("name %+1", with_name("name=%+1")),
        ("name overlong", with_name("name=%C0%AF")),
        ("name nul", with_name("name=a%00b")),
        (
            "url dot segment",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2F.%2Fclient"),
        ),
        (
            "url trailing space",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2Fclient%20"),
        ),
        (
            "url tab in path",
            with_url("wss%3A%2F%2F192.0.2.1%3A7842%2Fcli%09ent"),
        ),
        (
            "url host trailing dot",
            with_url("wss%3A%2F%2Fmac.local.%3A7842%2Fclient"),
        ),
        (
            "url idn punycode",
            with_url("wss%3A%2F%2Fxn--bcher-kva.local%3A7842%2Fclient"),
        ),
        ("lead U+001C", format!("\u{1C}{}", link(&base))),
        ("trail U+0085", format!("{}\u{85}", link(&base))),
        ("lead NBSP", format!("\u{A0}{}", link(&base))),
    ]
}

/// The probes' answers, frozen: the shared reader the apps move to answers
/// these, so a change to any of them is seen here first.
#[test]
fn the_apps_link_probes_read_as_frozen() {
    let answers: Vec<String> = probes()
        .iter()
        .map(|(name, text)| format!("{name}: {}", probe(text)))
        .collect();
    if std::env::var_os("RIVER_PILOT_PRINT_PROBES").is_some() {
        for answer in &answers {
            println!("{answer:?},");
        }
    }
    assert_eq!(answers, FROZEN_PROBES);
}

const FROZEN_PROBES: &[&str] = &[
    "baseline: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "name plus: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Ada Mac",
    "name %2B: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Ada+Mac",
    "name raw space: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Ada Mac",
    "name hash: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk#x",
    "name raw unicode: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Désk",
    "name %FF: refused",
    "name %zz: refused",
    "name a=b: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=a=b",
    "name missing: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=",
    "name empty: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=",
    "name no =: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=",
    "name twice: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "field name encoded: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=",
    "v twice: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "v encoded: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "v empty: refused",
    "host missing: refused",
    "host plus: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h 1 name=Desk",
    "unknown field: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "empty pairs: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "prefix upper: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "whitespace: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "url raw: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "url trailing slash: refused",
    "url path escaped: refused",
    "url scheme upper: refused",
    "url no host: refused",
    "url port 99999: refused",
    "url no port: ok url=wss://192.0.2.1/client pin=32 code=43 host=h1 name=Desk",
    "url query: ok url=wss://192.0.2.1:7842/client?x=1 pin=32 code=43 host=h1 name=Desk",
    "url fragment: ok url=wss://192.0.2.1:7842/client#x pin=32 code=43 host=h1 name=Desk",
    "url userinfo: ok url=wss://u@192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "url ipv6: ok url=wss://[::1]:7842/client pin=32 code=43 host=h1 name=Desk",
    "url host name: ok url=wss://mac.local:7842/client pin=32 code=43 host=h1 name=Desk",
    "url host unicode: ok url=wss://xn--bcher-kva.local:7842/client pin=32 code=43 host=h1 name=Desk",
    "url space: refused",
    "url backslash: refused",
    "pin padded: refused",
    "pin nonzero bits: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "pin standard alphabet: refused",
    "pin 31: refused",
    "code 31: refused",
    "code 33: refused",
    "code escaped letters: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "river-pilot: magicdns: ok url=wss://ada-mac.tail1234.ts.net:8722/client pin=32 code=43 host=h1 name=Ada\\'s Mac & co",
    "river-pilot: ipv6: ok url=wss://[fd7a:115c:a1e0::1]:8722/client pin=32 code=43 host=h1 name=Desk",
    "river-pilot: lan ipv4: ok url=wss://192.168.1.20:8722/client pin=32 code=43 host=h1 name=Desk",
    "river-pilot: emoji name: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=🚢 Desk",
    "river-pilot: host name with underscore: ok url=wss://my_box.local:8722/client pin=32 code=43 host=h1 name=Desk",
    "river-pilot: host name with digits first: ok url=wss://3com.example:8722/client pin=32 code=43 host=h1 name=Desk",
    "river-pilot: single-label host: ok url=wss://devbox:8722/client pin=32 code=43 host=h1 name=Desk",
    "name %+1: refused",
    "name overlong: refused",
    "name nul: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=a\\0b",
    "url dot segment: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "url trailing space: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "url tab in path: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "url host trailing dot: ok url=wss://mac.local.:7842/client pin=32 code=43 host=h1 name=Desk",
    "url idn punycode: ok url=wss://xn--bcher-kva.local:7842/client pin=32 code=43 host=h1 name=Desk",
    "lead U+001C: refused",
    "trail U+0085: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
    "lead NBSP: ok url=wss://192.0.2.1:7842/client pin=32 code=43 host=h1 name=Desk",
];
