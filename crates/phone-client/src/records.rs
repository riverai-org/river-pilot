//! The plain values a phone app hands the client and gets back.

use std::{fmt, net::SocketAddr, str::FromStr};

use river_pilot_net::iroh::{EndpointAddr, EndpointId, RelayUrl};
use river_pilot_relay_protocol::direct::Platform;

use crate::error::PhoneError;

/// What the phone says about itself on every connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub platform: Platform,
    /// Such as "iPhone 17 Pro".
    pub model: String,
    /// Such as "iOS 27.1".
    pub os: String,
    /// Such as "1.4".
    pub app_version: String,
}

/// What a first pairing presents: the pairing link's code, and the name
/// the computer lists the phone under. Its `Debug` leaves the code out.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingClaim {
    pub code: String,
    pub name: String,
}

impl fmt::Debug for PairingClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingClaim")
            .field("code", &"<redacted>")
            .field("name", &self.name)
            .finish()
    }
}

/// How a computer is looked up by its endpoint id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// n0's DNS service.
    Public,
    /// No lookup: only the relays and addresses given.
    None,
    /// The computer owner's own `iroh-dns-server`, by its pkarr URL.
    Custom { url: String },
}

impl Lookup {
    /// As the protocol sends it: `"public"`, `"none"`, or the URL.
    pub(crate) fn wire(&self) -> String {
        match self {
            Self::Public => "public".into(),
            Self::None => "none".into(),
            Self::Custom { url } => url.clone(),
        }
    }

    /// From the protocol's text; anything that does not read is none.
    pub(crate) fn from_wire(text: &str) -> Self {
        match river_pilot_net::settings::Lookup::from_str(text) {
            Ok(river_pilot_net::settings::Lookup::Public) => Self::Public,
            Ok(river_pilot_net::settings::Lookup::Custom(url)) => Self::Custom {
                url: url.to_string(),
            },
            _ => Self::None,
        }
    }

    pub(crate) fn settings(&self) -> Result<river_pilot_net::settings::Lookup, PhoneError> {
        river_pilot_net::settings::Lookup::from_str(&self.wire())
            .map_err(|error| PhoneError::invalid(error.to_string()))
    }
}

/// Where a computer is: its endpoint id, its relays (https only), its
/// lookup, and direct addresses (`ip:port`) to try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonAddress {
    pub endpoint_id: String,
    pub relays: Vec<String>,
    pub lookup: Lookup,
    pub addrs: Vec<String>,
}

/// A [`DaemonAddress`] checked and ready to dial.
pub(crate) struct Checked {
    pub(crate) id: EndpointId,
    pub(crate) relays: Vec<RelayUrl>,
    pub(crate) lookup: river_pilot_net::settings::Lookup,
    pub(crate) addrs: Vec<SocketAddr>,
}

impl DaemonAddress {
    pub(crate) fn check(&self) -> Result<Checked, PhoneError> {
        let id = EndpointId::from_str(&self.endpoint_id)
            .map_err(|_| PhoneError::invalid("the computer's endpoint id does not read"))?;
        let relays = if self.relays.is_empty() {
            Vec::new()
        } else {
            match river_pilot_net::settings::Relays::custom(&self.relays)
                .map_err(|error| PhoneError::invalid(error.to_string()))?
            {
                river_pilot_net::settings::Relays::Custom(urls) => urls,
                _ => Vec::new(),
            }
        };
        let addrs = self
            .addrs
            .iter()
            .map(|addr| {
                addr.parse::<SocketAddr>()
                    .map_err(|_| PhoneError::invalid(format!("{addr:?} is not ip:port")))
            })
            .collect::<Result<_, _>>()?;
        Ok(Checked {
            id,
            relays,
            lookup: self.lookup.settings()?,
            addrs,
        })
    }
}

/// Keeps only valid `https://` relay URLs with a host, deduplicated by parsed
/// [`RelayUrl`] in first-seen order, so a computer's `Welcome` or `Settings`
/// message can never hand an app an undialable relay list.
pub(crate) fn sanitize_relays(relays: Vec<String>) -> Vec<String> {
    let mut seen: Vec<RelayUrl> = Vec::with_capacity(relays.len());
    for raw in relays {
        if let Ok(river_pilot_net::settings::Relays::Custom(urls)) =
            river_pilot_net::settings::Relays::custom(&[raw.as_str()])
            && let Some(url) = urls.into_iter().next()
            && !seen.contains(&url)
        {
            seen.push(url);
        }
    }
    seen.into_iter().map(|url| url.to_string()).collect()
}

/// Keeps only valid `ip:port` [`SocketAddr`] strings, deduplicated by parsed
/// address in first-seen order, so a computer's `Welcome` or `Settings`
/// message can never hand an app an undialable address list.
pub(crate) fn sanitize_addrs(addrs: Vec<String>) -> Vec<String> {
    let mut seen: Vec<SocketAddr> = Vec::with_capacity(addrs.len());
    for raw in addrs {
        if let Ok(addr) = raw.parse::<SocketAddr>()
            && !seen.contains(&addr)
        {
            seen.push(addr);
        }
    }
    seen.into_iter().map(|addr| addr.to_string()).collect()
}

impl Checked {
    pub(crate) fn endpoint_addr(&self) -> EndpointAddr {
        let mut addr = EndpointAddr::new(self.id);
        for relay in &self.relays {
            addr = addr.with_relay_url(relay.clone());
        }
        for ip in &self.addrs {
            addr = addr.with_ip_addr(*ip);
        }
        addr
    }
}

/// A `wss://` path of the computer: its URL, and the SHA-256 of its
/// certificate key's SubjectPublicKeyInfo (32 bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WssAddress {
    pub url: String,
    pub pin: Vec<u8>,
}

/// What a welcome tells the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    /// This phone's device id on the computer.
    pub device: String,
    pub host_id: String,
    pub host_name: String,
    /// The computer's relays, lookup and current direct addresses, which
    /// the phone keeps from here on.
    pub relays: Vec<String>,
    pub lookup: Lookup,
    pub addrs: Vec<String>,
    /// The `wss://` path the computer serves now, beside Iroh.
    pub wss: Option<WssAddress>,
    /// The `wss://` path a build of this computer from before Iroh would
    /// serve after a rollback, which this one does not serve: the app keeps
    /// it with the pairing and dials it only when Iroh fails.
    pub fallback: Option<WssAddress>,
}

/// How a session reaches the computer now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    Direct,
    Relayed,
    None,
}

/// A session's path: its kind, and the remote end (`ip:port`, or the
/// relay's URL); empty with none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathInfo {
    pub kind: PathKind,
    pub remote: String,
}

impl PathInfo {
    pub(crate) fn of(path: Option<&river_pilot_net::PathKind>) -> Self {
        match path {
            Some(river_pilot_net::PathKind::Direct(addr)) => Self {
                kind: PathKind::Direct,
                remote: addr.to_string(),
            },
            Some(river_pilot_net::PathKind::Relay(url)) => Self {
                kind: PathKind::Relayed,
                remote: url.to_string(),
            },
            None => Self {
                kind: PathKind::None,
                remote: String::new(),
            },
        }
    }
}

/// How the phone's endpoint is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndpointConfig {
    /// Whether the endpoint asks the network's router to forward its port
    /// (UPnP, NAT-PMP, PCP).
    pub port_mapping: bool,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self { port_mapping: true }
    }
}

/// What the client can say about itself, with no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostics {
    pub transport_id: String,
    pub home_relay: Option<String>,
    pub last_error: Option<String>,
}
