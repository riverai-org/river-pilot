#![cfg(unix)]
//! Headless CLI relay migration notice: `river-pilot-daemon phones` prints it with
//! `--relays none` and `dismiss-notice` instructions; `dismiss-notice` and an
//! explicit `enable --relays ...` each clear it.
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

fn ok(args: &[&str]) -> Result<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
        .args(args)
        .output()
        .with_context(|| format!("running river-pilot-daemon {}", args.join(" ")))?;
    ensure!(
        output.status.success(),
        "river-pilot-daemon {} failed ({}): {}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[tokio::test(flavor = "multi_thread")]
async fn phones_cli_shows_and_dismisses_the_relay_migration_notice() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet.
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
    // Seed an existing connections.toml (with loopback/no-relays so tests
    // never contact public relays) plus the migration notice marker file.
    fs_err::write(
        dirs.config.with_file_name("connections.toml"),
        "phones = true\nrelays = \"none\"\nlookup = \"none\"\nlisten = [\"127.0.0.1\"]\nport = 0\n",
    )?;
    let notice = dirs.root.join("phones-relays-notice");
    fs_err::write(&notice, "relays\n")?;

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

    let notice_check = notice.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        // 1. `river-pilot-daemon phones` prints the notice with --relays none and
        //    dismiss-notice instructions.
        let shown = ok(&["phones"])?;
        ensure!(
            shown.contains("--relays none") && shown.contains("dismiss-notice"),
            "expected migration notice in CLI output: {shown}"
        );

        // 2. `river-pilot-daemon phones dismiss-notice` clears it.
        let dismissed = ok(&["phones", "dismiss-notice"])?;
        ensure!(dismissed.contains("Dismissed"), "{dismissed}");
        ensure!(
            !notice_check.exists(),
            "dismiss-notice did not remove notice marker"
        );
        let after = ok(&["phones"])?;
        ensure!(
            !after.contains("dismiss-notice"),
            "notice still printed after dismiss-notice: {after}"
        );

        // 3. Re-seed the notice and verify explicit `--relays none` also
        //    clears it cleanly.
        fs_err::write(&notice_check, "relays\n")?;
        let shown2 = ok(&["phones"])?;
        ensure!(shown2.contains("dismiss-notice"), "{shown2}");
        ok(&["phones", "enable", "--relays", "none"])?;
        ensure!(
            !notice_check.exists(),
            "explicit --relays change did not clear the migration notice"
        );
        Ok(())
    })
    .await??;

    daemon.abort();
    Ok(())
}
