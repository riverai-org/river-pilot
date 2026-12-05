#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
#[cfg(any(target_os = "android", feature = "jvm-host"))]
mod android;
mod client;
#[cfg(test)]
mod client_tests;
mod phone;
#[cfg(test)]
mod phone_tests;

pub use client::{Limits, Request, Row, SyncClient, SyncError};
pub use phone::*;

uniffi::setup_scaffolding!();
