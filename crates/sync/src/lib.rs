#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
pub mod cache;
#[cfg(test)]
mod cache_tests;
pub mod client;
#[cfg(test)]
mod fixtures_tests;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod sim_tests;
pub mod wire;
