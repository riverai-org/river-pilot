//! JSON text frames between River Pilot hosts and phones.
//!
//! A phone connects straight to a River Pilot daemon and opens with the
//! handshake in [`direct`] (`wss://`) or in [`phone`] (Iroh). Then it sends [`ClientFrame`]s and the host
//! sends [`RelayToClient`]s. Call arguments, results, and event payloads
//! are raw JSON. Fields only ever get added, and every added field is
//! defaultable.
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]

pub mod direct;
mod frames;
pub mod phone;

pub use frames::*;
