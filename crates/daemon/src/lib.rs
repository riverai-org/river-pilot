#![cfg_attr(
    all(test, windows),
    allow(
        dead_code,
        unused_imports,
        reason = "Unix-only test hooks whose test suites are gated under #[cfg(all(test, unix))]"
    )
)]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
pub mod bg_verify_sweep;
pub mod cli;
#[cfg(test)]
mod cli_tests;
pub mod client;
pub mod control;
#[cfg(test)]
mod control_calls_tests;
pub mod dirs;
pub mod host_install;
pub mod hosts;
pub mod install;
pub mod ipc;
pub mod iroh_proxy;
pub mod iroh_reach;
pub mod onboarding;
pub mod owner;
pub mod panic_hook;
#[cfg(test)]
mod panic_hook_tests;
pub mod phones;
#[cfg(test)]
mod phones_tests;
pub mod run;
#[cfg(all(test, unix))]
mod run_tests;
pub mod sign_in;
pub mod ssh;
pub mod steps;
pub mod swap_guard;
#[cfg(test)]
mod swap_guard_tests;
#[cfg(windows)]
mod unstarted;

pub use cli::main;
pub use dirs::Dirs;
