//! A phone's side of `river-pilot/phone/1` (`river_pilot_relay_protocol::phone`): its
//! Iroh endpoint, the dial and the signed hello, pairing with Allow on the
//! computer, the session, and coming back to the front. Plain async Rust;
//! `river-pilot-mobile-ffi` hands it to the phone apps.
//!
//! - **One endpoint per transport key** ([`PhoneClient`]): a newer client
//!   of the same key closes the older one first.
//! - **The device key signs** ([`Signer`]): once per hello, over that
//!   connection's TLS exporter, never after the dial was cancelled.
//! - **Nothing has a deadline of its own:** a dial, pairing included, is
//!   bounded by QUIC's idle timeout or by `cancel`.
//! - **Every object ends at once:** `cancel()` and `shutdown()` never block,
//!   and once they return, nothing more happens; dropping the last
//!   reference does the same.

mod cancel;
mod client;
mod dial;
mod error;
mod link;
mod race;
mod records;
mod session;
mod signer;

#[cfg(feature = "test-support")]
pub use client::trust_test_relay_root;
pub use client::{PhoneClient, TRANSPORT_SECRET_BYTES, new_transport_secret};
pub use dial::{Dial, DialEvent};
pub use error::PhoneError;
pub use link::{PairingLink, parse_pairing_link};
pub use race::{Race, RaceOutcome};
pub use records::{
    DaemonAddress, DeviceInfo, Diagnostics, EndpointConfig, Lookup, PairingClaim, PathInfo,
    PathKind, Welcome, WssAddress,
};
pub use session::{Session, SessionEvent};
pub use signer::{Signer, SignerError};

#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod link_tests;
#[cfg(test)]
mod session_tests;
