//! `river-pilot-daemon dirs`, run as the program a window links through: it names
//! the control socket and data directory this program resolves in its own
//! environment, which the window follows a deletion of local history at.
#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::process::Command;

use anyhow::{Result, ensure};
use river_pilot_daemon::Dirs;

#[test]
fn dirs_names_what_the_daemon_resolves_in_its_environment() -> Result<()> {
    let home = tempfile::tempdir()?;
    let runtime = home.path().join("runtime");
    fs_err::create_dir_all(&runtime)?;
    let data = home.path().join("data-home");
    let output = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .arg("dirs")
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_DATA_HOME", &data)
        .output()?;
    ensure!(output.status.success(), "dirs: {output:?}");
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let env = |name: &str| match name {
        "HOME" => Some(home.path().as_os_str().to_owned()),
        "XDG_RUNTIME_DIR" => Some(runtime.as_os_str().to_owned()),
        "XDG_DATA_HOME" => Some(data.as_os_str().to_owned()),
        _ => None,
    };
    let dirs = Dirs::resolve(env, &runtime, false)?;
    ensure!(
        answer["socket"] == serde_json::json!(dirs.socket),
        "{answer}"
    );
    ensure!(answer["root"] == serde_json::json!(dirs.root), "{answer}");
    ensure!(
        answer["root"] == serde_json::json!(data.join("river-pilot")),
        "{answer}"
    );
    ensure!(
        answer["host"] == serde_json::json!(river_pilot_core::remote_control::host_name()),
        "{answer}"
    );
    Ok(())
}
