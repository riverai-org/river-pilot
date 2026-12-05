#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]
fn main() -> std::process::ExitCode {
    // First, before this process reads its arguments or anything else can
    // panic, whatever it then runs (the window, `river-pilot daemon …`, the CLI, a
    // tool parent): Rust's own hook would print a panic's message as it is
    // (`river_pilot_daemon::panic_hook`).
    river_pilot_daemon::panic_hook::install();
    river_pilot_lib::run_with_context(|| tauri::generate_context!())
}
