#![cfg(unix)]
//! `river-pilot-daemon phones` on a computer whose move from `phones.toml` to
//! `connections.toml` waits for its address to resolve: a change of the new
//! settings is refused, with what it waits for, and writes nothing, phones
//! on or off; turning phones off still works and leaves the move waiting;
//! `phone_migrate` runs it with a chosen address and port mapping off.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    process::{Command, Output, Stdio},
    time::Duration,
};

use anyhow::{Result, ensure};
use common::run;
use river_pilot_daemon::{Dirs, control};

mod common;

const WAIT: Duration = Duration::from_secs(30);

fn cli(args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?)
}

fn ok(args: &[&str]) -> Result<String> {
    let output = cli(args)?;
    ensure!(
        output.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

fn refused(args: &[&str]) -> Result<String> {
    let output = cli(args)?;
    ensure!(
        !output.status.success(),
        "{args:?} succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(String::from_utf8(output.stderr)?)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_waits_for_the_move_and_phone_migrate_runs_it() -> Result<()> {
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
    // A computer that let phones in before Iroh, at a name that does not
    // resolve now (`.invalid` never does).
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port();
    fs_err::write(
        dirs.config.with_file_name("phones.toml"),
        format!("enabled = true\naddress = \"pending.invalid\"\nport = {port}\n"),
    )?;
    let connections_file = dirs.config.with_file_name("connections.toml");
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

    let dirs_for_calls = dirs.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let dirs = dirs_for_calls;
        let error = refused(&["phones", "enable", "--relays", "none"])?;
        ensure!(
            error.contains("still moving to the new connection")
                && error.contains("pending.invalid")
                && error.contains("older app keep working"),
            "enable while the move waits answered {error}"
        );
        ensure!(
            !connections_file.exists(),
            "nothing written from the defaults"
        );

        let disabled = ok(&["phones", "disable"])?;
        ensure!(disabled.contains("no longer connect"), "{disabled}");
        // With phones off the move still waits for the address: nothing
        // falls back to every interface.
        ensure!(!connections_file.exists(), "nothing written with phones off");
        let error = refused(&["phones", "enable", "--relays", "none"])?;
        ensure!(
            error.contains("still moving") && error.contains("Turning phones on uses the older connection"),
            "with phones off, the refusal says how they come back: {error}"
        );
        // Turned on again with no choice of the new settings, phones use the
        // older path from phones.toml, and the move still waits.
        let enabled = ok(&["phones", "enable"])?;
        ensure!(!connections_file.exists(), "phones on by phones.toml alone: {enabled}");
        let phones: toml::Value =
            toml::from_str(&fs_err::read_to_string(dirs.config.with_file_name("phones.toml"))?)?;
        ensure!(
            phones["enabled"].as_bool() == Some(true)
                && phones["address"].as_str() == Some("pending.invalid"),
            "phones on, at the address they had: {phones}"
        );
        ok(&["phones", "disable"])?;

        // For an address gone for good, the move runs now with one chosen,
        // and router port mapping off.
        control::session_call(
            &dirs,
            serde_json::json!({"request": "backend", "method": "phone_migrate", "params": {"listen": ["127.0.0.1"]}}),
            "phone_migrate",
            WAIT,
        )?;
        let moved: toml::Value = toml::from_str(&fs_err::read_to_string(&connections_file)?)?;
        ensure!(
            moved["phones"].as_bool() == Some(false)
                && moved["port"].as_integer() == Some(i64::from(port))
                && moved["portMapping"].as_bool() == Some(false)
                && moved["relays"].as_str() == Some("public")
                && moved["listen"].as_array().is_some_and(|listen| listen.len() == 1 && listen[0].as_str() == Some("127.0.0.1")),
            "the move took the chosen address, phones as they were, the same port, port mapping off: {moved}"
        );

        // From now on the new settings change as any do, port mapping too.
        // Direct only, on loopback: never n0's relays from a test.
        let enabled = ok(&[
            "phones", "enable", "--relays", "none", "--lookup", "none", "--listen", "127.0.0.1",
            "--port-mapping", "on",
        ])?;
        ensure!(enabled.contains("Phones may connect over Iroh"), "{enabled}");
        let changed: toml::Value = toml::from_str(&fs_err::read_to_string(&connections_file)?)?;
        ensure!(changed["portMapping"].as_bool() == Some(true), "{changed}");
        ok(&["phones", "disable"])?;
        Ok(())
    })
    .await??;
    daemon.abort();
    Ok(())
}
