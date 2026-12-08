//! River Pilot's Iroh endpoint: the QUIC transport phones (and, later, linked
//! hosts) reach a River Pilot daemon over, with direct paths where they can and
//! relays otherwise.
//!
//! - [`settings`]: `connections.toml`, and what it means for relays,
//!   lookup and listening.
//! - [`Endpoint`]: the one endpoint a daemon runs, which admits each
//!   connection ([`admission`]) and hands it to its protocol by ALPN until
//!   the protocol welcomes or refuses it.
//! - [`frame`]: length-prefixed frames on a QUIC stream.
//! - [`close`]: the codes a connection is closed with.
//! - [`paths`]: the path each connection takes, and what it carried.
//! - [`log_filter`]: what iroh may write to the daemon's log.
//!
//! Nothing here reads or writes keys: the endpoint's secret key comes from
//! its caller, and none is ever logged.

pub mod admission;
pub mod close;
pub mod endpoint;
pub mod frame;
pub mod log_filter;
pub mod paths;
pub mod settings;

#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod endpoint_tests;
#[cfg(test)]
mod frame_tests;
#[cfg(test)]
mod log_filter_tests;
#[cfg(test)]
mod settings_tests;

pub use close::{Close, CloseCode};
pub use endpoint::{
    Dialer, Endpoint, LINK_ALPN, Options, Protocol, Unwelcomed, Welcomed, alpn_unserved,
    closed_with,
};
/// The iroh this crate is built on, so its callers name the same types.
pub use iroh;
pub use iroh::{EndpointAddr, EndpointId, RelayUrl, SecretKey};
pub use paths::PathKind;
pub use settings::Connections;
