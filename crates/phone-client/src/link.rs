//! Pairing links: `river-pilot://pair?…`, shown on the computer as a QR code.
//!
//! - **Version 2** names the computer's endpoint id (`node`), relay and
//!   address hints for the first dial (`relay`, `addr`, each repeatable;
//!   relays https only), the code, and the computer (`host`, `name`).
//!   An optional `lookup` (`public`, `none`, or an https URL) is read when
//!   present; without it the first dial uses the hints alone. After the
//!   welcome the phone keeps the computer's own settings, never the link's.
//! - **Version 1** is the `wss://` link of computers not yet on Iroh:
//!   `url`, `pin` (base64url SHA-256 of the certificate key), `code`,
//!   `host`, `name`.

use base64::Engine;
use url::Url;

use crate::{
    error::PhoneError,
    records::{DaemonAddress, Lookup},
};

/// A pairing link, read.
#[derive(Clone, PartialEq, Eq)]
pub enum PairingLink {
    V1 {
        url: String,
        pin: Vec<u8>,
        code: String,
        host: String,
        name: String,
    },
    V2 {
        daemon: DaemonAddress,
        code: String,
        host: String,
        name: String,
    },
}

impl std::fmt::Debug for PairingLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::V1 {
                url, host, name, ..
            } => f
                .debug_struct("V1")
                .field("url", url)
                .field("code", &"<redacted>")
                .field("host", host)
                .field("name", name)
                .finish_non_exhaustive(),
            Self::V2 {
                daemon, host, name, ..
            } => f
                .debug_struct("V2")
                .field("daemon", daemon)
                .field("code", &"<redacted>")
                .field("host", host)
                .field("name", name)
                .finish(),
        }
    }
}

/// The SHA-256 a v1 link pins.
pub(crate) const PIN_BYTES: usize = 32;

/// The bytes of a v1 link's code.
const CODE_BYTES: usize = 32;

/// Reads a pairing link. Every refusal is [`PhoneError::InvalidInput`],
/// and names no code.
///
/// A version 1 link is read exactly as the iOS and Android apps read it
/// today, so this reader can stand in for theirs: the prefix in any case;
/// the first of a field given twice; `url` a `wss` address with a host and
/// the path `/client`; `pin` and `code` base64url (nothing but its
/// letters) of 32 bytes each; `host` required and `name` not. A version 2
/// link refuses a field given twice instead.
pub fn parse_pairing_link(text: &str) -> Result<PairingLink, PhoneError> {
    let link = text.trim();
    let prefix = river_pilot_relay_protocol::direct::LINK_PREFIX;
    let query = link
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .and_then(|_| link.get(prefix.len()..))
        .ok_or_else(|| PhoneError::invalid("not a River Pilot pairing link"))?;
    let pairs = read_query(query)?;
    let first = |key: &str| -> Option<&str> {
        pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    match first("v") {
        None => Err(PhoneError::invalid("the link has no version")),
        Some("1") => version_1(&first),
        Some("2") => version_2(&pairs),
        Some(version) => Err(PhoneError::invalid(format!(
            "this pairing link is version {version}; update the River Pilot app"
        ))),
    }
}

/// A link's fields in order: split on `&`, each `name=value` with its value
/// decoded as a form encodes it (`+` a space, `%` and two hex digits a
/// byte), into UTF-8. A malformed escape refuses the link.
fn read_query(query: &str) -> Result<Vec<(String, String)>, PhoneError> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            Ok((name.to_owned(), decode(value)?))
        })
        .collect()
}

fn decode(value: &str) -> Result<String, PhoneError> {
    let malformed = || PhoneError::invalid("the link is malformed");
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.bytes();
    while let Some(byte) = rest.next() {
        match byte {
            b'+' => bytes.push(b' '),
            b'%' => {
                let high = rest.next().and_then(hex).ok_or_else(malformed)?;
                let low = rest.next().and_then(hex).ok_or_else(malformed)?;
                bytes.push(high << 4 | low);
            }
            other => bytes.push(other),
        }
    }
    String::from_utf8(bytes).map_err(|_| malformed())
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

/// Base64url of exactly `length` bytes, written with nothing but its
/// letters (no padding), as both apps take it.
fn base64url(text: &str, length: usize) -> Option<Vec<u8>> {
    let letters = text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    letters
        .then(|| LENIENT.decode(text).ok())
        .flatten()
        .filter(|bytes| bytes.len() == length)
}

/// Base64url without padding that, like both apps' decoders, does not
/// insist the last letter's unused bits be zero.
const LENIENT: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    base64::engine::GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone),
);

fn version_1<'a>(first: &impl Fn(&str) -> Option<&'a str>) -> Result<PairingLink, PhoneError> {
    let field = |key: &str| -> Result<String, PhoneError> {
        first(key)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| PhoneError::invalid(format!("the link has no {key}")))
    };
    let url = field("url")?;
    // The URL as the parser normalised it is what was checked, so it is
    // what the phone dials: a tab the parser dropped from the path, say,
    // never reaches the dial, and a host outside ASCII is dialled as its
    // punycode, as on iOS.
    let Some(url) = url
        .starts_with("wss://")
        .then(|| Url::parse(&url).ok())
        .flatten()
        .filter(|parsed| {
            parsed.host_str().is_some_and(|host| !host.is_empty()) && parsed.path() == "/client"
        })
        .map(String::from)
    else {
        return Err(PhoneError::invalid(
            "a version 1 link's address is not a wss:// address",
        ));
    };
    let pin = base64url(&field("pin")?, PIN_BYTES)
        .ok_or_else(|| PhoneError::invalid("the link's pin is not a SHA-256"))?;
    let code = field("code")?;
    if base64url(&code, CODE_BYTES).is_none() {
        return Err(PhoneError::invalid("the link's code is malformed"));
    }
    Ok(PairingLink::V1 {
        url,
        pin,
        code,
        host: field("host")?,
        name: first("name").unwrap_or_default().to_owned(),
    })
}

fn version_2(pairs: &[(String, String)]) -> Result<PairingLink, PhoneError> {
    let one = |key: &str| -> Result<String, PhoneError> {
        let mut found = pairs.iter().filter(|(name, _)| name == key);
        match (found.next(), found.next()) {
            (Some((_, value)), None) if !value.is_empty() => Ok(value.clone()),
            (Some(_), Some(_)) => Err(PhoneError::invalid(format!("the link names {key} twice"))),
            _ => Err(PhoneError::invalid(format!("the link has no {key}"))),
        }
    };
    let all = |key: &str| -> Vec<String> {
        pairs
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .collect()
    };
    let lookups = all("lookup");
    let lookup = match lookups.as_slice() {
        [] => Lookup::None,
        [text] if text.parse::<river_pilot_net::settings::Lookup>().is_ok() => {
            Lookup::from_wire(text)
        }
        [_] => return Err(PhoneError::invalid("the link's lookup does not read")),
        _ => return Err(PhoneError::invalid("the link names lookup twice")),
    };
    let daemon = DaemonAddress {
        endpoint_id: one("node")?,
        relays: all("relay"),
        lookup,
        addrs: all("addr"),
    };
    // Checked here, so a link that cannot be dialled is refused as it is
    // scanned.
    daemon.check()?;
    Ok(PairingLink::V2 {
        daemon,
        code: one("code")?,
        host: one("host")?,
        name: one("name")?,
    })
}
