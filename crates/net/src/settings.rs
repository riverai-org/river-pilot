//! `connections.toml`: whether phones may connect, which relays and lookup
//! service the endpoint uses, and where it listens. The daemon keeps the
//! file beside its other settings and hands the parsed value to
//! [`crate::Endpoint::bind`].
//!
//! ```toml
//! phones = true
//! relays = "public"        # "public", "none", or ["https://relay.example.com"]
//! lookup = "public"        # "public", "none", or "https://dns.example.com/pkarr"
//! listen = "all"           # "all", or addresses such as ["100.101.102.103"]
//! port = 0                 # UDP; 0 picks one at the first start, saved here
//! portMapping = false      # absent: off; set true to ask the router to forward the port with listen = "all"
//! ```
//!
//! Every value is checked as it is read, so an endpoint is only ever built
//! from settings it can honour: a relay or lookup URL is `https`, and a
//! listen address is a concrete IP address.

use std::{fmt, net::IpAddr, str::FromStr};

use iroh::{RelayConfig, RelayMap, RelayUrl, address_lookup::pkarr::N0_DNS_PKARR_RELAY_PROD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use url::Url;

/// Whether a fresh install with `portMapping` absent asks the router to
/// forward its UDP port while listening on every interface.
///
/// Off by default so router port mapping is explicit opt-in
/// (`portMapping = true`) on both fresh and migrated installs.
pub const DEFAULT_PORT_MAPPING: bool = false;

/// `connections.toml`. Its defaults are a fresh install's: phones off,
/// n0's public relays and lookup once they are turned on, every interface,
/// a port picked at the first start, and router port mapping off until
/// opted in.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Connections {
    /// Whether phones may connect. While it is off, and no host is linked
    /// over Iroh, the daemon runs no endpoint and contacts no relay.
    pub phones: bool,
    pub relays: Relays,
    /// Absent: [`Lookup::Public`] with public relays, [`Lookup::None`]
    /// otherwise ([`Connections::lookup`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lookup: Option<Lookup>,
    pub listen: Listen,
    /// The UDP port every listen address binds. 0 lets the first start pick
    /// one, which the daemon then saves here ([`Connections::port_to_save`]),
    /// so phones that dial addresses directly, and firewall rules, keep
    /// working across restarts.
    pub port: u16,
    /// Whether the endpoint may ask the router to forward its port while
    /// it listens on every interface (UPnP, NAT-PMP, PCP). Absent: off by
    /// default ([`DEFAULT_PORT_MAPPING`]), matching migrated installs,
    /// until the user opts in with `portMapping = true`.
    #[serde(rename = "portMapping", skip_serializing_if = "Option::is_none")]
    pub port_mapping: Option<bool>,
}

impl Connections {
    /// The lookup service in effect: the one set, or the default that goes
    /// with the relays.
    pub fn lookup(&self) -> Lookup {
        self.lookup.clone().unwrap_or(match self.relays {
            Relays::Public => Lookup::Public,
            Relays::None | Relays::Custom(_) => Lookup::None,
        })
    }

    /// The port to write back to `connections.toml` after the endpoint
    /// bound `bound`: only when the settings left the choice to the first
    /// start. A saved port is never changed here, even when it was taken.
    pub fn port_to_save(&self, bound: u16) -> Option<u16> {
        (self.port == 0 && bound != 0).then_some(bound)
    }

    /// Checks what parsing checks, for settings built in code rather than
    /// read: relay and lookup URLs are https, listen addresses concrete and
    /// listed once.
    pub fn validate(&self) -> Result<(), Invalid> {
        if let Relays::Custom(urls) = &self.relays {
            let texts: Vec<String> = urls.iter().map(ToString::to_string).collect();
            Relays::custom(&texts)?;
        }
        if let Some(Lookup::Custom(url)) = &self.lookup {
            https(url.as_str(), "lookup")?;
        }
        if let Listen::Addresses(addresses) = &self.listen {
            let texts: Vec<String> = addresses.iter().map(ToString::to_string).collect();
            Listen::addresses(&texts)?;
        }
        Ok(())
    }

    /// Whether the endpoint asks the router to forward its port (UPnP,
    /// NAT-PMP, PCP): only while it listens on every interface and port
    /// mapping is enabled (`portMapping = true`, or [`DEFAULT_PORT_MAPPING`]
    /// when absent). An endpoint limited to chosen addresses keeps its port
    /// off the router too.
    pub fn maps_router_port(&self) -> bool {
        matches!(self.listen, Listen::All) && self.port_mapping.unwrap_or(DEFAULT_PORT_MAPPING)
    }
}

/// Which relays the endpoint uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Relays {
    /// n0.computer's public relays, named here rather than taken from
    /// iroh's own default, which switches to n0's staging relays whenever
    /// `IROH_FORCE_STAGING_RELAYS` is set.
    #[default]
    Public,
    /// No relay: phones reach the endpoint only on a path they can dial
    /// directly (the same network, or a VPN).
    None,
    /// The user's own `iroh-relay` servers, at least one.
    Custom(Vec<RelayUrl>),
}

impl Relays {
    /// The relay map the endpoint uses, or `None` for no relay.
    pub fn map(&self) -> Option<RelayMap> {
        match self {
            Self::Public => Some(iroh::defaults::prod::default_relay_map()),
            Self::None => None,
            Self::Custom(urls) => Some(RelayMap::from_iter(
                urls.iter().cloned().map(RelayConfig::from),
            )),
        }
    }

    /// The relay URLs: custom ones in the order the settings name them.
    pub fn urls(&self) -> Vec<RelayUrl> {
        match self {
            Self::Public => iroh::defaults::prod::default_relay_map().urls(),
            Self::None => Vec::new(),
            Self::Custom(urls) => urls.clone(),
        }
    }
}

/// Where the endpoint publishes its home relay, and where it looks other
/// endpoints up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// n0's DNS service (pkarr), at its production address.
    Public,
    /// No lookup: peers dial the relays and addresses they were given.
    None,
    /// The user's own `iroh-dns-server`, by its pkarr URL.
    Custom(Url),
}

impl Lookup {
    /// The pkarr relay this lookup publishes to and resolves from, if any.
    pub fn pkarr_url(&self) -> Option<Url> {
        match self {
            Self::Public => Some(
                N0_DNS_PKARR_RELAY_PROD
                    .parse()
                    .expect("iroh's pkarr address is a URL"),
            ),
            Self::None => None,
            Self::Custom(url) => Some(url.clone()),
        }
    }
}

/// Where the endpoint listens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Listen {
    /// Every interface (`0.0.0.0` and `::`).
    #[default]
    All,
    /// Only these addresses, such as this machine's Tailscale address, so
    /// the port stays off networks the user does not want it on. Relays
    /// keep working whatever this says.
    Addresses(Vec<IpAddr>),
}

/// Why a value in `connections.toml` is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(String);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Invalid {}

fn https(text: &str, what: &str) -> Result<Url, Invalid> {
    let url = Url::parse(text).map_err(|error| Invalid(format!("{what} {text:?}: {error}")))?;
    if url.scheme() != "https" || url.host().is_none() {
        return Err(Invalid(format!("{what} {text:?} must be an https URL")));
    }
    Ok(url)
}

impl FromStr for Relays {
    type Err = Invalid;

    fn from_str(word: &str) -> Result<Self, Invalid> {
        match word {
            "public" => Ok(Self::Public),
            "none" => Ok(Self::None),
            other => Err(Invalid(format!(
                "relays must be \"public\", \"none\" or a list of https URLs, not {other:?}"
            ))),
        }
    }
}

impl Relays {
    /// Custom relays from their URLs: at least one, each `https`, none
    /// twice.
    pub fn custom<S: AsRef<str>>(urls: &[S]) -> Result<Self, Invalid> {
        if urls.is_empty() {
            return Err(Invalid(
                "relays lists no relay; use \"none\" for no relay".into(),
            ));
        }
        let mut relays: Vec<RelayUrl> = Vec::with_capacity(urls.len());
        for text in urls {
            let url = RelayUrl::from(https(text.as_ref(), "relay")?);
            if relays.contains(&url) {
                return Err(Invalid(format!("relay {url} is listed twice")));
            }
            relays.push(url);
        }
        Ok(Self::Custom(relays))
    }
}

impl FromStr for Lookup {
    type Err = Invalid;

    fn from_str(text: &str) -> Result<Self, Invalid> {
        match text {
            "public" => Ok(Self::Public),
            "none" => Ok(Self::None),
            url => https(url, "lookup").map(Self::Custom),
        }
    }
}

impl FromStr for Listen {
    type Err = Invalid;

    fn from_str(word: &str) -> Result<Self, Invalid> {
        match word {
            "all" => Ok(Self::All),
            other => Err(Invalid(format!(
                "listen must be \"all\" or a list of addresses, not {other:?}"
            ))),
        }
    }
}

impl Listen {
    /// Chosen addresses: at least one, each a concrete IP address, none
    /// twice. "Every interface" is spelled `"all"`, never `0.0.0.0`, so
    /// that router port mapping follows one setting.
    pub fn addresses<S: AsRef<str>>(addresses: &[S]) -> Result<Self, Invalid> {
        if addresses.is_empty() {
            return Err(Invalid(
                "listen lists no address; use \"all\" for every interface".into(),
            ));
        }
        let mut parsed: Vec<IpAddr> = Vec::with_capacity(addresses.len());
        for text in addresses {
            let text = text.as_ref();
            let address: IpAddr = text
                .parse()
                .map_err(|_| Invalid(format!("listen address {text:?} is not an IP address")))?;
            if address.is_unspecified() {
                return Err(Invalid(format!(
                    "listen address {text:?} means every interface; use \"all\""
                )));
            }
            if address.is_multicast() {
                return Err(Invalid(format!(
                    "listen address {text:?} is a multicast address"
                )));
            }
            if parsed.contains(&address) {
                return Err(Invalid(format!("listen address {text:?} is listed twice")));
            }
            parsed.push(address);
        }
        Ok(Self::Addresses(parsed))
    }
}

/// A word, or a list of strings: how `relays` and `listen` are written.
#[derive(Deserialize)]
#[serde(untagged)]
enum WordOrList {
    Word(String),
    List(Vec<String>),
}

impl<'de> Deserialize<'de> for Relays {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match WordOrList::deserialize(deserializer)
            .map_err(|_| de::Error::custom("relays must be a word or a list of URLs"))?
        {
            WordOrList::Word(word) => word.parse(),
            WordOrList::List(urls) => Self::custom(&urls),
        }
        .map_err(de::Error::custom)
    }
}

impl Serialize for Relays {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Public => serializer.serialize_str("public"),
            Self::None => serializer.serialize_str("none"),
            Self::Custom(urls) => serializer.collect_seq(urls.iter().map(ToString::to_string)),
        }
    }
}

impl<'de> Deserialize<'de> for Lookup {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

impl Serialize for Lookup {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Public => serializer.serialize_str("public"),
            Self::None => serializer.serialize_str("none"),
            Self::Custom(url) => serializer.serialize_str(url.as_str()),
        }
    }
}

impl<'de> Deserialize<'de> for Listen {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match WordOrList::deserialize(deserializer)
            .map_err(|_| de::Error::custom("listen must be a word or a list of addresses"))?
        {
            WordOrList::Word(word) => word.parse(),
            WordOrList::List(addresses) => Self::addresses(&addresses),
        }
        .map_err(de::Error::custom)
    }
}

impl Serialize for Listen {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::All => serializer.serialize_str("all"),
            Self::Addresses(addresses) => {
                serializer.collect_seq(addresses.iter().map(ToString::to_string))
            }
        }
    }
}
