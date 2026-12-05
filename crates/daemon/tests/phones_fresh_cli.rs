#![cfg(unix)]
//! Bare `river-pilot-daemon phones enable` and `river-pilot-daemon phones disable` on a
//! fresh install (`RIVER_PILOT_HOME` with neither `phones.toml` nor
//! `connections.toml`).
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

mod common;

use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use common::run;
use river_pilot_daemon::{Dirs, control};

const WAIT: Duration = Duration::from_secs(30);

fn cli(args: &[&str]) -> Result<std::process::Output> {
    Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .args(args)
        .output()
        .with_context(|| format!("running river-pilot-daemon {}", args.join(" ")))
}

fn ok(args: &[&str]) -> Result<String> {
    let output = cli(args)?;
    ensure!(
        output.status.success(),
        "river-pilot-daemon {} failed ({}): {}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn status() -> Result<serde_json::Value> {
    Ok(serde_json::from_str(&ok(&["phones", "--json"])?)?)
}

#[tokio::test(flavor = "multi_thread")]
async fn bare_phones_enable_and_disable_on_a_fresh_install_never_wedge_phones_toml() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; neither the daemon nor the commands it starts may
    // touch the user's directories.
    unsafe {
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, home.path());
    fs_err::create_dir_all(&dirs.root)?;
    fs_err::write(
        &dirs.config,
        format!(
            "keepAwake = false\ndefaultWorkspace = {:?}\n",
            workspace.display()
        ),
    )?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };
    let deadline = tokio::time::Instant::now() + WAIT;
    while control::call(&dirs.socket, "status").is_err() {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "the daemon did not start"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let phones_file = dirs.config.with_file_name("phones.toml");
    let connections_file = dirs.config.with_file_name("connections.toml");

    tokio::task::spawn_blocking(move || -> Result<()> {
        let initial = status()?;
        ensure!(initial["connections"].is_null(), "fresh: {initial}");
        ensure!(initial["moving"].is_null(), "fresh: {initial}");

        // 1. Bare `phones disable` on a fresh install is a clean no-op:
        //    neither phones.toml nor connections.toml is created.
        let disabled = ok(&["phones", "disable"])?;
        ensure!(
            disabled.contains("no longer connect"),
            "disable printed {disabled}"
        );
        ensure!(
            !phones_file.exists(),
            "disable on a fresh install created phones.toml"
        );
        ensure!(
            !connections_file.exists(),
            "disable on a fresh install created connections.toml"
        );
        let after_disable = status()?;
        ensure!(
            after_disable["moving"].is_null(),
            "fresh install wedged into moving after disable: {after_disable}"
        );

        // 2. Bare `phones enable` on a fresh install writes connections.toml
        //    directly and never touches phones.toml.
        let enabled = ok(&["phones", "enable"])?;
        ensure!(
            enabled.contains("Phones may connect over Iroh"),
            "bare enable printed {enabled}"
        );
        ensure!(
            !phones_file.exists(),
            "bare enable on a fresh install created phones.toml"
        );
        let connections = fs_err::read_to_string(&connections_file)?;
        ensure!(
            connections.contains("phones = true"),
            "connections.toml holds {connections}"
        );
        let after_enable = status()?;
        ensure!(
            after_enable["moving"].is_null(),
            "fresh install should not be moving: {after_enable}"
        );
        ensure!(
            after_enable["connections"]["phones"] == true,
            "connections.phones not true: {after_enable}"
        );

        // 3. Disabling after enabling turns connections.toml off cleanly.
        let disabled = ok(&["phones", "disable"])?;
        ensure!(disabled.contains("no longer connect"), "{disabled}");
        let connections = fs_err::read_to_string(&connections_file)?;
        ensure!(
            connections.contains("phones = false"),
            "connections.toml after disable holds {connections}"
        );
        ensure!(
            !phones_file.exists(),
            "disable after enable created phones.toml"
        );
        Ok(())
    })
    .await??;

    daemon.abort();
    Ok(())
}
