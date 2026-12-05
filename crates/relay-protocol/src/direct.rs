//! A phone connected straight to a River Pilot daemon, with no relay between
//! them (`crates/core/src/phones`).
//!
//! The daemon serves `wss://<address>:<port>/client` with its own
//! self-signed certificate. The phone learns the address, the SHA-256 of
//! that certificate's SubjectPublicKeyInfo (the pin) and a one-time pairing
//! code from a pairing link (`river-pilot://pair?…`, [`LINK_PREFIX`]), shown on
//! the desktop as a QR code. It refuses any certificate whose key does not
//! hash to the pin.
//!
//! After the WebSocket opens, the daemon sends [`DaemonFrame::Challenge`].
//! The phone answers [`PhoneFrame::Hello`] with its device key's public
//! half and an ECDSA P-256 SHA-256 signature over [`signed_message`]: the
//! challenge's nonce and the pin. A hello that carries a [`PairingClaim`]
//! pairs the device, spending the code; one without must come from a device
//! paired before. The daemon answers [`DaemonFrame::Welcome`], and from
//! then on the socket carries the relay's client frames
//! ([`crate::ClientFrame`], [`crate::RelayToClient`]) as `/client` on the
//! relay does. A refused hello is closed with one of the `CLOSE_` codes,
//! whose reason says why.
//!
//! Binary values are base64url without padding.

use serde::{Deserialize, Serialize};

use crate::HostInfo;

/// Bumped when a phone or a daemon must change to keep working.
pub const DIRECT_PROTOCOL: u32 = 1;

/// What every signature starts with, so a signature made for this
/// protocol means nothing anywhere else.
pub const SIGNED_CONTEXT: &[u8] = b"river-pilot-direct-v1";

/// The bytes in a challenge nonce.
pub const NONCE_BYTES: usize = 32;

/// The bytes in a pairing code.
pub const CODE_BYTES: usize = 32;

/// The device is not paired with this daemon, or was removed from it:
/// the phone asks its user to pair again and stops retrying.
pub const CLOSE_NOT_PAIRED: u16 = 4001;

/// The pairing code was unknown, expired or already spent.
pub const CLOSE_CODE_REFUSED: u16 = 4002;

/// The hello was malformed, its signature did not verify, or it did not
/// come in time.
pub const CLOSE_BAD_HELLO: u16 = 4003;

/// This River Pilot stopped taking phones, or moved to another address: the
/// phone stops retrying and says so.
pub const CLOSE_OFF: u16 = 4004;

/// The scheme and host of a pairing link: `river-pilot://pair?…`.
pub const LINK_PREFIX: &str = "river-pilot://pair?";

/// Daemon to phone, before the phone is admitted.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DaemonFrame {
    /// The first frame on every socket. `nonce` is [`NONCE_BYTES`] random
    /// bytes, never sent twice.
    Challenge { protocol: u32, nonce: String },
    /// The phone is admitted as `device`. The relay's client frames follow.
    /// `iroh` is set while the computer also serves phones over Iroh: an
    /// app that knows it dials there beside this socket and moves once it
    /// is welcomed ([`IrohOffer`]). An app from before it ignores it.
    Welcome {
        device: String,
        host: HostInfo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        iroh: Option<IrohOffer>,
    },
}

/// Where a phone welcomed over `wss://` finds the same computer over Iroh,
/// told inside the pinned TLS after the phone's chip-key hello, so no one
/// on the path can substitute another endpoint. Its JSON is frozen: both
/// apps read it, and one they cannot read changes nothing.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IrohOffer {
    /// The computer's endpoint id, as iroh prints it.
    pub endpoint: String,
    /// The relay URLs it uses.
    pub relays: Vec<String>,
    /// `"public"`, `"none"`, or an https pkarr URL.
    pub lookup: String,
    /// Its direct addresses, `ip:port`.
    pub addrs: Vec<String>,
}

/// Phone to daemon, before it is admitted.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum PhoneFrame {
    /// Answers [`DaemonFrame::Challenge`]. `public_key` is the device key's
    /// uncompressed P-256 point (65 bytes, X9.63); `signature` is its
    /// DER-encoded ECDSA SHA-256 signature over [`signed_message`].
    Hello {
        public_key: String,
        signature: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pairing: Option<PairingClaim>,
    },
}

/// What a phone pairing for the first time adds to its hello. Its `Debug`
/// leaves the code out, so logging one never spends it for someone else.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairingClaim {
    /// The pairing link's code.
    pub code: String,
    /// How the desktop lists the phone, such as "Ada's iPhone".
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

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Ios,
    Android,
    #[default]
    #[serde(other)]
    Other,
}

/// The bytes a hello signs: [`SIGNED_CONTEXT`], a zero byte, the nonce,
/// and the pin of the certificate the phone accepted (32 zero bytes over a
/// connection without TLS). A signature is good for one socket only, and
/// only through a server that holds the pinned key. A server passes the
/// nonce it drew for the socket and the pin of the certificate it served,
/// never values a phone sent; a phone signs only this message, built from
/// a challenge whose nonce is [`NONCE_BYTES`] long.
pub fn signed_message(nonce: &[u8; NONCE_BYTES], pin: Option<&[u8; 32]>) -> Vec<u8> {
    let mut message = Vec::with_capacity(SIGNED_CONTEXT.len() + 1 + NONCE_BYTES + 32);
    message.extend_from_slice(SIGNED_CONTEXT);
    message.push(0);
    message.extend_from_slice(nonce);
    message.extend_from_slice(pin.unwrap_or(&[0; 32]));
    message
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn handshake_frames_use_snake_case_tags_and_camel_case_fields() {
        let challenge = DaemonFrame::Challenge {
            protocol: DIRECT_PROTOCOL,
            nonce: "bm9uY2U".into(),
        };
        assert_eq!(
            serde_json::to_value(&challenge).unwrap(),
            json!({"type":"challenge","protocol":1,"nonce":"bm9uY2U"})
        );
        let welcome = DaemonFrame::Welcome {
            device: "d1".into(),
            host: HostInfo {
                id: "h1".into(),
                name: "Ada's Mac".into(),
                protocol: crate::PROTOCOL,
                version: "dev".into(),
            },
            iroh: None,
        };
        assert_eq!(
            serde_json::to_value(&welcome).unwrap(),
            json!({"type":"welcome","device":"d1","host":{"id":"h1","name":"Ada's Mac","protocol":1,"version":"dev"}})
        );
        let hello: PhoneFrame = serde_json::from_value(json!({
            "type":"hello","publicKey":"k","signature":"s",
            "pairing":{"code":"c","name":"Ada's iPhone","platform":"ios"}
        }))
        .unwrap();
        assert_eq!(
            hello,
            PhoneFrame::Hello {
                public_key: "k".into(),
                signature: "s".into(),
                pairing: Some(PairingClaim {
                    code: "c".into(),
                    name: "Ada's iPhone".into(),
                    platform: Platform::Ios,
                }),
            }
        );
        let hello = PhoneFrame::Hello {
            public_key: "k".into(),
            signature: "s".into(),
            pairing: None,
        };
        assert_eq!(
            serde_json::to_value(&hello).unwrap(),
            json!({"type":"hello","publicKey":"k","signature":"s"})
        );
    }

    #[test]
    fn a_claim_never_prints_its_code() {
        let claim = PairingClaim {
            code: "secret-code".into(),
            name: "Ada's iPhone".into(),
            platform: Platform::Ios,
        };
        let printed = format!(
            "{claim:?} {:?}",
            PhoneFrame::Hello {
                public_key: "k".into(),
                signature: "s".into(),
                pairing: Some(claim.clone()),
            }
        );
        assert!(!printed.contains("secret-code"), "{printed}");
        assert!(printed.contains("Ada's iPhone"), "{printed}");
    }

    #[test]
    fn an_unknown_platform_is_other() {
        let claim: PairingClaim =
            serde_json::from_value(json!({"code":"c","name":"n","platform":"watch"})).unwrap();
        assert_eq!(claim.platform, Platform::Other);
        let claim: PairingClaim = serde_json::from_value(json!({"code":"c","name":"n"})).unwrap();
        assert_eq!(claim.platform, Platform::Other);
    }

    #[test]
    fn a_signature_covers_the_context_the_nonce_and_the_pin() {
        let nonce = [1u8; NONCE_BYTES];
        let pin = [2u8; 32];
        let message = signed_message(&nonce, Some(&pin));
        assert_eq!(&message[..SIGNED_CONTEXT.len()], SIGNED_CONTEXT);
        assert_eq!(message[SIGNED_CONTEXT.len()], 0);
        assert_eq!(&message[SIGNED_CONTEXT.len() + 1..][..NONCE_BYTES], &nonce);
        assert_eq!(&message[message.len() - 32..], &pin);
        assert_eq!(message.len(), SIGNED_CONTEXT.len() + 1 + NONCE_BYTES + 32);
        let plain = signed_message(&nonce, None);
        assert_eq!(&plain[plain.len() - 32..], &[0u8; 32]);
        assert_ne!(plain, message);
    }

    /// The `iroh` offer's JSON, exactly as both apps read it: frozen.
    #[test]
    fn the_iroh_offer_in_the_welcome_is_this_json() {
        let welcome = DaemonFrame::Welcome {
            device: "d1".into(),
            host: HostInfo {
                id: "h1".into(),
                name: "Ada's Mac".into(),
                protocol: crate::PROTOCOL,
                version: "dev".into(),
            },
            iroh: Some(IrohOffer {
                endpoint: "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6".into(),
                relays: vec!["https://relay.example/".into()],
                lookup: "public".into(),
                addrs: vec!["192.168.1.20:8722".into(), "[2001:db8::1]:8722".into()],
            }),
        };
        let text = serde_json::to_string(&welcome).unwrap();
        assert_eq!(
            text,
            r#"{"type":"welcome","device":"d1","host":{"id":"h1","name":"Ada's Mac","protocol":1,"version":"dev"},"iroh":{"endpoint":"ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6","relays":["https://relay.example/"],"lookup":"public","addrs":["192.168.1.20:8722","[2001:db8::1]:8722"]}}"#
        );
        assert_eq!(serde_json::from_str::<DaemonFrame>(&text).unwrap(), welcome);
        // A welcome from before Iroh, or after a rollback, has none.
        let old: DaemonFrame = serde_json::from_value(json!({
            "type":"welcome","device":"d1",
            "host":{"id":"h1","name":"Ada's Mac","protocol":1,"version":"dev"}
        }))
        .unwrap();
        assert!(matches!(old, DaemonFrame::Welcome { iroh: None, .. }));
    }
}
