#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
use anyhow::Result;

fn main() -> Result<std::process::ExitCode> {
    // First, before this process reads its arguments or anything else can
    // panic, whatever it then runs: Rust's own hook would print a panic's
    // message as it is (`panic_hook`).
    river_pilot_daemon::panic_hook::install();
    // A tool command's own parent, or a binary whose tools run under one.
    river_pilot_harness::tool_parent::run_or_enable();
    river_pilot_daemon::main()
}
