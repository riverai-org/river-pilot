//! `river-pilot/phone/1`: a phone and a River Pilot daemon over Iroh.
//!
//! The phone dials the daemon's endpoint id with ALPN [`ALPN`]. QUIC's TLS
//! 1.3 handshake authenticates both endpoint keys; the phone's is only a
//! transport key. Then the phone opens one bidirectional stream and sends
//! [`PhoneControl::Hello`]: its device key's public half (the P-256 key in
//! its Secure Enclave or Keystore, which authorizes every connection), a
//! signature over [`hello_message`], what device it is, and, on a first
//! pairing, the pairing link's code.
//!
//! The signature covers [`EKM_BYTES`] of the connection's TLS exporter
//! under [`HELLO_EXPORTER_LABEL`]: both ends of one connection derive the
//! same bytes, and no other connection does, so a hello replayed anywhere
//! else fails. The daemon never acts on data sent before the handshake
//! finished (0-RTT), and needs no nonce of its own.
//!
//! A hello that pairs waits for the computer's Allow: the daemon answers
//! [`DaemonControl::AwaitingApproval`], and both ends show the six digits of
//! [`check_digits`], which belong to this connection. The daemon answers
//! [`DaemonControl::Welcome`] once the phone is let in, or closes the
//! connection with a code, and for 4001, 4002 and 4005 one of the reason
//! tokens `river_pilot_net::close::token` names.
//!
//! Frames on the stream are JSON, each prefixed with its length as a QUIC
//! variable-length integer. After the welcome the stream carries the
//! relay's client frames ([`crate::ClientFrame`], [`crate::RelayToClient`])
//! beside the control messages here, whose `type` names never collide with
//! theirs.
//!
//! Binary values are base64url without padding.

use serde::{Deserialize, Serialize};

use crate::{HostInfo, direct::Platform};

/// The ALPN phones dial a daemon with.
pub const ALPN: &[u8] = b"river-pilot/phone/1";

/// What every hello signature starts with, before a zero byte: a signature
/// made for this protocol means nothing anywhere else.
pub const HELLO_CONTEXT: &[u8] = b"river-pilot-phone-v1";

/// The TLS exporter label of the bytes a hello signs.
pub const HELLO_EXPORTER_LABEL: &[u8] = b"EXPORTER-river-pilot-phone-v1";

/// The TLS exporter label of the bytes the six-digit check is made from.
pub const CHECK_EXPORTER_LABEL: &[u8] = b"EXPORTER-river-pilot-pair-check-v1";

/// The exporter bytes a hello signs.
pub const EKM_BYTES: usize = 32;

/// The exporter bytes the six-digit check reads: a 32-bit value.
pub const CHECK_BYTES: usize = 4;

/// The bytes a hello signs: [`HELLO_CONTEXT`], a zero byte, then the
/// connection's exporter bytes under [`HELLO_EXPORTER_LABEL`].
pub fn hello_message(ekm: &[u8; EKM_BYTES]) -> Vec<u8> {
    let mut message = Vec::with_capacity(HELLO_CONTEXT.len() + 1 + EKM_BYTES);
    message.extend_from_slice(HELLO_CONTEXT);
    message.push(0);
    message.extend_from_slice(ekm);
    message
}

/// The six digits both ends show while a pairing waits for Allow: the
/// connection's exporter bytes under [`CHECK_EXPORTER_LABEL`], as a
/// big-endian 32-bit value modulo 10^6, with leading zeros.
pub fn check_digits(exporter: &[u8; CHECK_BYTES]) -> String {
    format!("{:06}", u32::from_be_bytes(*exporter) % 1_000_000)
}

/// What the phone says about itself on every connection, shown in the
/// computer's list of paired devices as reported.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct DeviceInfo {
    /// Such as "iPhone 17 Pro".
    pub model: String,
    /// Such as "iOS 27.1".
    pub os: String,
    /// Such as "1.4".
    pub app_version: String,
    /// The public address the phone's own network check found for it, when
    /// it found one. A value that is not an IP address reads as none.
    #[serde(
        deserialize_with = "reported_ip_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub reported_ip: Option<ReportedIp>,
}

/// An IP address a phone reports for itself: its public address as its
/// own network check saw it, which a computer that reaches the phone
/// through a relay cannot see.
///
/// It is the phone's word only. Nothing checks it, and nothing uses it but
/// the computer's list of devices, which always marks it "reported by the
/// phone"; it is kept apart from the address the computer saw itself, and
/// never takes part in admission or any other decision.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ReportedIp(pub std::net::IpAddr);

impl std::fmt::Display for ReportedIp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Reads a reported address leniently: anything but a string holding an
/// IP address is none, so a bad value never costs the phone its hello, nor
/// a stored row its reading.
pub fn reported_ip_or_none<'de, D>(deserializer: D) -> Result<Option<ReportedIp>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .and_then(|text| text.parse().ok())
        .map(ReportedIp))
}

/// Reads a `wss://` address leniently: anything but an object with a
/// string `url` and `pin` is none.
pub fn wss_or_none<'de, D>(deserializer: D) -> Result<Option<Box<WssDetails>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

/// What a phone pairing for the first time adds to its hello. Its `Debug`
/// leaves the code out.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairingClaim {
    /// The pairing link's code, base64url.
    pub code: String,
    /// How the computer lists the phone, such as "Ada's iPhone".
    pub name: String,
    #[serde(default)]
    pub platform: Platform,
}

impl std::fmt::Debug for PairingClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingClaim")
            .field("code", &"<redacted>")
            .field("name", &self.name)
            .field("platform", &self.platform)
            .finish()
    }
}

/// Phone to daemon. Its `Debug` leaves the hello's signature out, and the
/// pairing code with it ([`PairingClaim`]).
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PhoneControl {
    /// The first frame. `public_key` is the device key's uncompressed P-256
    /// point (65 bytes, X9.63); `signature` its DER-encoded ECDSA SHA-256
    /// signature over [`hello_message`].
    Hello {
        public_key: String,
        signature: String,
        #[serde(default)]
        device: DeviceInfo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pairing: Option<PairingClaim>,
    },
    /// After the welcome: answered with [`DaemonControl::Pong`] of the same
    /// `id`.
    Ping { id: u64 },
    /// After the welcome: this connection's transport key (its endpoint id,
    /// which the handshake authenticated) is now this phone's. Sent when the
    /// welcome says the daemon does not know it.
    TransportKey {},
    /// After the welcome: the phone's own network check found another public
    /// address for it, or none ([`DeviceInfo::reported_ip`]). Sent when it
    /// changes.
    ReportedIp {
        #[serde(default, deserialize_with = "reported_ip_or_none")]
        ip: Option<ReportedIp>,
    },
}

impl std::fmt::Debug for PhoneControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Hello {
                public_key,
                signature: _,
                device,
                pairing,
            } => f
                .debug_struct("Hello")
                .field("public_key", public_key)
                .field("signature", &"<redacted>")
                .field("device", device)
                .field("pairing", pairing)
                .finish(),
            Self::Ping { id } => f.debug_struct("Ping").field("id", id).finish(),
            Self::TransportKey {} => f.write_str("TransportKey"),
            Self::ReportedIp { ip } => f.debug_struct("ReportedIp").field("ip", ip).finish(),
        }
    }
}

/// How a computer's lookup setting travels: `"public"`, `"none"`, or an
/// https URL.
pub type LookupSetting = String;

/// The `wss://` path a computer still serves during the move to Iroh.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WssDetails {
    pub url: String,
    /// The SHA-256 of the certificate key's SubjectPublicKeyInfo, base64url.
    pub pin: String,
}

/// Daemon to phone.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DaemonControl {
    /// The pairing waits for Allow on the computer. Both ends show
    /// [`check_digits`] of this connection. The attempt's id stays on the
    /// computer, where an Allow names it: the phone never learns it.
    AwaitingApproval {},
    /// The phone is let in as `device`. `relays`, `lookup` and `addrs` are
    /// the computer's settings and direct addresses, which the phone adopts
    /// from here and from [`DaemonControl::Settings`], never from a pairing
    /// link. `wss` is set while the computer still serves `wss://`.
    Welcome {
        device: String,
        host: HostInfo,
        relays: Vec<String>,
        lookup: LookupSetting,
        #[serde(default)]
        addrs: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wss: Option<WssDetails>,
        /// Where a build of this computer from before Iroh would serve
        /// `wss://` after a rollback, which this build does not serve: kept
        /// with the pairing and dialled only when Iroh fails. Read
        /// leniently: anything unreadable is none, and the welcome stands.
        /// Boxed, as few welcomes carry one, so every control message stays
        /// as small as before.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "wss_or_none"
        )]
        fallback: Option<Box<WssDetails>>,
        /// Whether this connection's transport key is the one the computer
        /// has for this phone; when not, the phone sends
        /// [`PhoneControl::TransportKey`].
        #[serde(default)]
        transport_known: bool,
    },
    Pong {
        id: u64,
    },
    /// The computer's relays, lookup or direct addresses changed.
    Settings {
        relays: Vec<String>,
        lookup: LookupSetting,
        #[serde(default)]
        addrs: Vec<String>,
    },
}

/// The `type` of a JSON frame, to tell control messages from client frames
/// without parsing either first.
pub fn frame_type(frame: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Typed {
        #[serde(rename = "type")]
        kind: String,
    }
    serde_json::from_slice::<Typed>(frame)
        .ok()
        .map(|typed| typed.kind)
}

/// Whether a frame of `type` is a [`PhoneControl`] message after the
/// welcome, rather than a client frame.
pub fn is_phone_control(kind: &str) -> bool {
    matches!(kind, "ping" | "transport_key" | "reported_ip")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_hello_signs_its_context_a_zero_and_the_exporter_bytes() {
        let ekm = [7u8; EKM_BYTES];
        let message = hello_message(&ekm);
        assert_eq!(&message[..HELLO_CONTEXT.len()], b"river-pilot-phone-v1");
        assert_eq!(message[HELLO_CONTEXT.len()], 0);
        assert_eq!(&message[HELLO_CONTEXT.len() + 1..], &ekm);
        assert_eq!(message.len(), HELLO_CONTEXT.len() + 1 + EKM_BYTES);
    }

    #[test]
    fn the_check_is_a_32_bit_value_modulo_a_million_with_leading_zeros() {
        assert_eq!(check_digits(&[0, 0, 0, 0]), "000000");
        assert_eq!(check_digits(&1_000_123u32.to_be_bytes()), "000123");
        assert_eq!(check_digits(&u32::MAX.to_be_bytes()), "967295");
        assert_eq!(check_digits(&418_207u32.to_be_bytes()), "418207");
    }

    #[test]
    fn control_messages_use_snake_case_tags_and_camel_case_fields() {
        let hello: PhoneControl = serde_json::from_value(json!({
            "type": "hello", "publicKey": "k", "signature": "s",
            "device": {"model": "iPhone 17 Pro", "os": "iOS 27.1", "appVersion": "1.4"},
            "pairing": {"code": "c", "name": "Ada's iPhone", "platform": "ios"}
        }))
        .unwrap();
        assert_eq!(
            hello,
            PhoneControl::Hello {
                public_key: "k".into(),
                signature: "s".into(),
                device: DeviceInfo {
                    model: "iPhone 17 Pro".into(),
                    os: "iOS 27.1".into(),
                    app_version: "1.4".into(),
                    reported_ip: None,
                },
                pairing: Some(PairingClaim {
                    code: "c".into(),
                    name: "Ada's iPhone".into(),
                    platform: Platform::Ios,
                }),
            }
        );
        let bare: PhoneControl =
            serde_json::from_value(json!({"type": "hello", "publicKey": "k", "signature": "s"}))
                .unwrap();
        assert!(matches!(
            bare,
            PhoneControl::Hello { device, pairing: None, .. } if device == DeviceInfo::default()
        ));
        assert_eq!(
            serde_json::to_value(PhoneControl::Ping { id: 3 }).unwrap(),
            json!({"type": "ping", "id": 3})
        );
        assert_eq!(
            serde_json::to_value(PhoneControl::TransportKey {}).unwrap(),
            json!({"type": "transport_key"})
        );
        assert_eq!(
            serde_json::to_value(DaemonControl::AwaitingApproval {}).unwrap(),
            json!({"type": "awaiting_approval"})
        );
        let welcome = DaemonControl::Welcome {
            device: "d1".into(),
            host: HostInfo {
                id: "h1".into(),
                name: "Ada's Mac".into(),
                protocol: crate::PROTOCOL,
                version: "dev".into(),
            },
            relays: vec!["https://relay.example.com/".into()],
            lookup: "none".into(),
            addrs: vec!["100.101.102.103:8722".into()],
            wss: Some(WssDetails {
                url: "wss://100.101.102.103:8722/client".into(),
                pin: "cGlu".into(),
            }),
            fallback: Some(Box::new(WssDetails {
                url: "wss://ada.tail1234.ts.net:7843/client".into(),
                pin: "cGlu".into(),
            })),
            transport_known: false,
        };
        assert_eq!(
            serde_json::to_value(&welcome).unwrap(),
            json!({
                "type": "welcome", "device": "d1",
                "host": {"id": "h1", "name": "Ada's Mac", "protocol": 1, "version": "dev"},
                "relays": ["https://relay.example.com/"], "lookup": "none",
                "addrs": ["100.101.102.103:8722"],
                "wss": {"url": "wss://100.101.102.103:8722/client", "pin": "cGlu"},
                "fallback": {"url": "wss://ada.tail1234.ts.net:7843/client", "pin": "cGlu"},
                "transportKnown": false
            })
        );
        assert_eq!(
            serde_json::from_value::<DaemonControl>(serde_json::to_value(&welcome).unwrap())
                .unwrap(),
            welcome
        );
        // An unreadable fallback is none, and the welcome stands.
        for fallback in [
            json!("wss://ada.tail1234.ts.net:7843/client"),
            json!({"url": 7843, "pin": "cGlu"}),
            json!({"url": "wss://ada.tail1234.ts.net:7843/client"}),
            json!(null),
        ] {
            let mut read = serde_json::to_value(&welcome).unwrap();
            read["fallback"] = fallback.clone();
            match serde_json::from_value::<DaemonControl>(read) {
                Ok(DaemonControl::Welcome {
                    fallback: None,
                    wss: Some(_),
                    ..
                }) => {}
                other => panic!("{fallback} read as {other:?}"),
            }
        }
        assert_eq!(
            serde_json::to_value(DaemonControl::Settings {
                relays: vec![],
                lookup: "public".into(),
                addrs: vec![],
            })
            .unwrap(),
            json!({"type": "settings", "relays": [], "lookup": "public", "addrs": []})
        );
    }

    #[test]
    fn control_messages_never_share_a_type_with_client_frames() {
        let client = crate::ClientFrame::Call {
            host: "h".into(),
            id: 1,
            call: "send".into(),
            args: json!({}),
        };
        let client = serde_json::to_vec(&client).unwrap();
        assert_eq!(frame_type(&client).as_deref(), Some("call"));
        assert!(!is_phone_control("call"));
        for control in [
            serde_json::to_vec(&PhoneControl::Ping { id: 1 }).unwrap(),
            serde_json::to_vec(&PhoneControl::TransportKey {}).unwrap(),
        ] {
            assert!(is_phone_control(&frame_type(&control).unwrap()));
        }
        for daemon in ["awaiting_approval", "welcome", "pong", "settings"] {
            assert!(!["hosts", "result", "error", "event"].contains(&daemon));
        }
        assert_eq!(frame_type(b"not json"), None);
    }

    #[test]
    fn six_digits_are_the_exporter_value_mod_a_million() {
        assert_eq!(check_digits(&[0, 0, 0, 0]), "000000");
        assert_eq!(check_digits(&[0, 0, 0, 7]), "000007", "kept to six digits");
        assert_eq!(check_digits(&[0x00, 0x0F, 0x42, 0x3F]), "999999");
        assert_eq!(
            check_digits(&[0x00, 0x0F, 0x42, 0x40]),
            "000000",
            "a million"
        );
        assert_eq!(
            check_digits(&[0xFF, 0xFF, 0xFF, 0xFF]),
            "967295",
            "big-endian"
        );
    }

    #[test]
    fn a_reported_address_is_an_ip_address_or_nothing() {
        let hello = |device: serde_json::Value| {
            serde_json::from_value::<PhoneControl>(json!({
                "type": "hello",
                "publicKey": "k",
                "signature": "s",
                "device": device,
            }))
            .expect("the hello reads")
        };
        let reported = |control: PhoneControl| match control {
            PhoneControl::Hello { device, .. } => device.reported_ip,
            other => panic!("expected a hello, got {other:?}"),
        };
        let ip = ReportedIp("203.0.113.7".parse().unwrap());
        assert_eq!(
            reported(hello(json!({"model": "m", "reportedIp": "203.0.113.7"}))),
            Some(ip)
        );
        assert_eq!(
            reported(hello(json!({"reportedIp": "2001:db8::1"}))),
            Some(ReportedIp("2001:db8::1".parse().unwrap()))
        );
        for bad in [
            json!("not an address"),
            json!(42),
            json!(null),
            json!({"a": 1}),
        ] {
            assert_eq!(
                reported(hello(json!({"model": "m", "reportedIp": bad}))),
                None,
                "{bad}: none, and the hello still reads"
            );
        }
        assert_eq!(reported(hello(json!({"model": "m"}))), None);
        let none = DeviceInfo::default();
        assert!(
            !serde_json::to_string(&none).unwrap().contains("reportedIp"),
            "none is left out"
        );

        let update: PhoneControl =
            serde_json::from_value(json!({"type": "reported_ip", "ip": "198.51.100.2"})).unwrap();
        assert_eq!(
            update,
            PhoneControl::ReportedIp {
                ip: Some(ReportedIp("198.51.100.2".parse().unwrap()))
            }
        );
        let cleared: PhoneControl =
            serde_json::from_value(json!({"type": "reported_ip", "ip": "nonsense"})).unwrap();
        assert_eq!(cleared, PhoneControl::ReportedIp { ip: None });
        assert!(is_phone_control("reported_ip"));
    }

    #[test]
    fn a_claim_never_prints_its_code_nor_a_hello_its_signature() {
        let claim = PairingClaim {
            code: "c0de-secret".into(),
            name: "Ada's iPhone".into(),
            platform: Platform::Ios,
        };
        let hello = PhoneControl::Hello {
            public_key: "k".into(),
            signature: "MEUCIQ-signature-secret".into(),
            device: DeviceInfo::default(),
            pairing: Some(claim.clone()),
        };
        for shown in [format!("{claim:?}"), format!("{hello:?}")] {
            assert!(!shown.contains("c0de-secret"), "{shown}");
            assert!(!shown.contains("signature-secret"), "{shown}");
        }
    }
}
