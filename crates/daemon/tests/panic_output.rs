//! `river-pilot-daemon` prints a panic through its own hook whatever command it
//! runs, not only `run`: the hook is in place before it reads its arguments.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::process::{Command, Stdio};

use anyhow::{Result, ensure};
use river_pilot_daemon::panic_hook::PANICKED_AT;

/// `licenses`, printing to a pipe nobody reads, panics as `print!` fails
/// ("failed printing to stdout"). Its stderr is the hook's one line, and
/// Rust's own report of the panic, which names the thread, never runs.
#[test]
fn a_command_other_than_run_prints_its_panic_through_the_hook() -> Result<()> {
    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .arg("licenses")
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    // A panic on the main thread, unwound: not an abort.
    ensure!(output.status.code() == Some(101), "{output:?}");
    let lines: Vec<&str> = stderr.lines().collect();
    let [line] = lines.as_slice() else {
        anyhow::bail!("{stderr}");
    };
    ensure!(line.starts_with(PANICKED_AT), "{stderr}");
    ensure!(line.contains(": failed printing to stdout"), "{stderr}");
    Ok(())
}
