use std::net::IpAddr;

use crate::settings::{Connections, Listen, Lookup, Relays};

fn parse(text: &str) -> Result<Connections, String> {
    toml::from_str(text).map_err(|error| error.to_string())
}

#[test]
fn an_empty_file_is_a_fresh_install() {
    let fresh = parse("").unwrap();
    assert_eq!(fresh, Connections::default());
    assert!(!fresh.phones, "phones are off by default");
    assert_eq!(fresh.relays, Relays::Public);
    assert_eq!(fresh.lookup(), Lookup::Public);
    assert_eq!(fresh.listen, Listen::All);
    assert_eq!(fresh.port, 0);
}

#[test]
fn every_form_reads_and_writes_back_unchanged() {
    for text in [
        "phones = true\nrelays = \"public\"\nlookup = \"public\"\nlisten = \"all\"\nport = 0\n",
        "phones = true\nrelays = \"none\"\nlisten = [\"100.101.102.103\", \"fd7a:115c:a1e0::1\"]\nport = 8722\n",
        "phones = false\nrelays = [\"https://relay.example.com/\", \"https://relay2.example.com/\"]\nlookup = \"https://dns.example.com/pkarr\"\nlisten = \"all\"\nport = 4433\n",
    ] {
        let parsed = parse(text).unwrap();
        let written = toml::to_string(&parsed).unwrap();
        assert_eq!(parse(&written).unwrap(), parsed, "{written}");
    }
}

#[test]
fn lookup_follows_the_relays_unless_it_is_set() {
    let with = |text: &str| parse(text).unwrap().lookup();
    assert_eq!(with("relays = \"public\""), Lookup::Public);
    assert_eq!(with("relays = \"none\""), Lookup::None);
    assert_eq!(
        with("relays = [\"https://relay.example.com\"]"),
        Lookup::None
    );
    assert_eq!(
        with("relays = \"none\"\nlookup = \"public\""),
        Lookup::Public
    );
    assert_eq!(with("relays = \"public\"\nlookup = \"none\""), Lookup::None);
    assert_eq!(
        with("lookup = \"https://dns.example.com/pkarr\"")
            .pkarr_url()
            .unwrap()
            .as_str(),
        "https://dns.example.com/pkarr"
    );
    assert!(parse("").unwrap().lookup.is_none(), "unset stays unset");
    let written = toml::to_string(&parse("relays = \"none\"").unwrap()).unwrap();
    assert!(!written.contains("lookup"), "{written}");
}

#[test]
fn public_relays_and_lookup_are_n0s_production_services() {
    let urls: Vec<String> = Relays::Public
        .urls()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(urls.len(), 4, "{urls:?}");
    for url in &urls {
        assert!(url.starts_with("https://"), "{url}");
        assert!(url.contains(".relay.n0.iroh.link"), "{url}");
        assert!(!url.contains("staging"), "{url}");
    }
    assert_eq!(
        Lookup::Public.pkarr_url().unwrap().as_str(),
        "https://dns.iroh.link/pkarr"
    );
    assert!(Relays::None.map().is_none());
    assert!(Lookup::None.pkarr_url().is_none());
}

#[test]
fn the_endpoint_never_takes_irohs_environment_dependent_defaults() {
    // iroh's own defaults switch to n0's staging services whenever
    // IROH_FORCE_STAGING_RELAYS is set, and its N0 preset brings them.
    for (file, source) in [
        ("settings.rs", include_str!("settings.rs")),
        ("endpoint.rs", include_str!("endpoint.rs")),
    ] {
        for forbidden in [
            "default_relay_mode",
            "n0_dns()",
            "presets::N0",
            "RelayMode::Default",
            "RelayMode::Staging",
        ] {
            assert!(!source.contains(forbidden), "{file} uses {forbidden}");
        }
    }
}

#[test]
fn custom_relays_are_https_listed_once_and_at_least_one() {
    let relays = parse("relays = [\"https://relay.example.com\"]")
        .unwrap()
        .relays;
    assert_eq!(relays.urls().len(), 1);
    assert!(relays.map().unwrap().contains(&relays.urls()[0]));
    for (text, says) in [
        ("relays = [\"http://relay.example.com\"]", "https"),
        ("relays = [\"relay.example.com\"]", "relay"),
        ("relays = []", "none"),
        (
            "relays = [\"https://a.example.com\", \"https://a.example.com\"]",
            "twice",
        ),
        ("relays = \"staging\"", "public"),
        ("relays = 3", "relays"),
    ] {
        let error = parse(text).unwrap_err();
        assert!(error.contains(says), "{text}: {error}");
    }
}

#[test]
fn custom_lookup_is_https() {
    for text in [
        "lookup = \"http://dns.example.com/pkarr\"",
        "lookup = \"dns.example.com\"",
        "lookup = \"n0\"",
    ] {
        assert!(parse(text).is_err(), "{text}");
    }
}

#[test]
fn listen_addresses_are_concrete_ip_addresses() {
    let listen = parse("listen = [\"127.0.0.1\", \"::1\"]").unwrap().listen;
    assert_eq!(
        listen,
        Listen::Addresses(vec![
            "127.0.0.1".parse::<IpAddr>().unwrap(),
            "::1".parse().unwrap()
        ])
    );
    for (text, says) in [
        ("listen = [\"0.0.0.0\"]", "all"),
        ("listen = [\"::\"]", "all"),
        ("listen = []", "all"),
        ("listen = [\"my-mac.tailnet.ts.net\"]", "not an IP address"),
        ("listen = [\"224.0.0.1\"]", "multicast"),
        ("listen = [\"10.0.0.1\", \"10.0.0.1\"]", "twice"),
        ("listen = \"everywhere\"", "all"),
    ] {
        let error = parse(text).unwrap_err();
        assert!(error.contains(says), "{text}: {error}");
    }
}

#[test]
fn an_unknown_setting_is_refused() {
    assert!(parse("relay = \"public\"").is_err());
}

#[test]
fn the_first_start_saves_the_port_it_bound_and_never_changes_a_saved_one() {
    let fresh = Connections::default();
    assert_eq!(fresh.port_to_save(51_820), Some(51_820));
    assert_eq!(fresh.port_to_save(0), None);
    let saved = Connections {
        port: 8722,
        ..Connections::default()
    };
    assert_eq!(saved.port_to_save(51_820), None);
}

#[test]
fn router_port_mapping_only_while_listening_everywhere() {
    assert!(
        !Connections::default().maps_router_port(),
        "a fresh install leaves router port mapping off until opted in"
    );
    let chosen = parse("listen = [\"100.101.102.103\"]").unwrap();
    assert!(!chosen.maps_router_port());
    let off = parse("portMapping = false").unwrap();
    assert_eq!(off.port_mapping, Some(false));
    assert!(
        !off.maps_router_port(),
        "turned off, even on every interface"
    );
    let on = parse("portMapping = true\nlisten = [\"100.101.102.103\"]").unwrap();
    assert!(!on.maps_router_port(), "never past the chosen addresses");
    assert!(parse("portMapping = true").unwrap().maps_router_port());
    assert!(
        !toml::to_string(&Connections::default())
            .unwrap()
            .contains("portMapping"),
        "absent stays absent"
    );
}
