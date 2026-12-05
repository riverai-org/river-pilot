#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
fn main() {
    std::process::exit(river_pilot_installer::main());
}
