//! Windows regression tests verifying background subprocess spawns in
//! `river-pilot-core` pass `CREATE_NO_WINDOW` so a console-less daemon does not
//! flash console windows.

use std::{
    os::windows::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::System::{Console::GetConsoleWindow, Threading::DETACHED_PROCESS};

use crate::link::conn::{Running, Transport};

const ROLE_ENV: &str = "RIVER_PILOT_CORE_NO_CONSOLE_ROLE";
const EXE_ENV: &str = "RIVER_PILOT_CORE_NO_CONSOLE_EXE";
const OUT_ENV: &str = "RIVER_PILOT_CORE_NO_CONSOLE_OUT";
const PLAIN_WRAPPER_ENV: &str = "RIVER_PILOT_CORE_NO_CONSOLE_PLAIN";
const HOSTNAME_WRAPPER_ENV: &str = "RIVER_PILOT_CORE_NO_CONSOLE_HOSTNAME";
const TAILSCALE_WRAPPER_ENV: &str = "RIVER_PILOT_CORE_NO_CONSOLE_TAILSCALE";
const TEST_NAME: &str =
    "windows_no_console_tests::core_background_spawns_do_not_allocate_console_windows";

fn has_console_window() -> bool {
    // SAFETY: Win32 query taking no pointers; returns NULL when no console window exists.
    unsafe { !GetConsoleWindow().is_null() }
}

fn read_probe(path: &Path) -> Result<bool> {
    let raw = fs_err::read_to_string(path)?;
    match raw.trim() {
        "1" => Ok(true),
        "0" => Ok(false),
        other => bail!("unexpected console probe output {other:?}"),
    }
}

fn wrapper_script(extra_echo: Option<&str>) -> String {
    let mut script = format!(
        "@echo off\r\nset \"{ROLE_ENV}=probe\"\r\n\"%{EXE_ENV}%\" --exact {TEST_NAME} --nocapture >NUL 2>&1\r\nif not \"%ERRORLEVEL%\"==\"0\" exit /b 1\r\n"
    );
    if let Some(line) = extra_echo {
        script.push_str(&format!("echo {line}\r\n"));
    }
    script
}

#[tokio::test]
async fn core_background_spawns_do_not_allocate_console_windows() -> Result<()> {
    match std::env::var(ROLE_ENV).ok().as_deref() {
        Some("probe") => {
            let out = PathBuf::from(std::env::var_os(OUT_ENV).context("missing probe output")?);
            fs_err::write(&out, if has_console_window() { "1" } else { "0" })?;
            return Ok(());
        }
        Some("parent") => {
            assert!(
                !has_console_window(),
                "DETACHED_PROCESS parent should not have a console window"
            );
            let out = PathBuf::from(std::env::var_os(OUT_ENV).context("missing probe output")?);
            let plain =
                PathBuf::from(std::env::var_os(PLAIN_WRAPPER_ENV).context("missing plain")?);
            let hostname =
                PathBuf::from(std::env::var_os(HOSTNAME_WRAPPER_ENV).context("missing hostname")?);
            let tailscale = PathBuf::from(
                std::env::var_os(TAILSCALE_WRAPPER_ENV).context("missing tailscale")?,
            );

            // Positive control: raw spawn without CREATE_NO_WINDOW allocates a console window.
            let control = Command::new(&plain)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()?;
            assert!(
                control.status.success(),
                "positive control failed: {control:?}"
            );
            assert!(
                read_probe(&out)?,
                "expected console-less parent spawning without CREATE_NO_WINDOW to allocate a console window"
            );
            fs_err::remove_file(&out)?;

            // 1. Video poster helper (`files::run_poster_helper_with_deadline`).
            let plain_str = plain.to_str().context("plain wrapper path is not UTF-8")?;
            assert!(
                crate::files::run_poster_helper_with_deadline(
                    plain_str,
                    &[],
                    Duration::from_secs(30)
                ),
                "run_poster_helper_with_deadline failed"
            );
            assert!(
                !read_probe(&out)?,
                "files::run_poster_helper_with_deadline allocated a console window"
            );
            fs_err::remove_file(&out)?;

            // 2. Hostname lookup (`remote_control::run_name_command`).
            let hostname_str = hostname
                .to_str()
                .context("hostname wrapper path is not UTF-8")?;
            let host = crate::remote_control::run_name_command(hostname_str, &[]);
            assert_eq!(host.as_deref(), Some("test-host"));
            assert!(
                !read_probe(&out)?,
                "remote_control::run_name_command allocated a console window"
            );
            fs_err::remove_file(&out)?;

            // 3. Tailscale status probe (`phones::tailscale_from`).
            let tailscale_str = tailscale
                .to_str()
                .context("tailscale wrapper path is not UTF-8")?;
            let ts = crate::phones::tailscale_from(tailscale_str, Duration::from_secs(30))
                .await
                .context("tailscale_from returned None")?;
            assert_eq!(ts.dns_name.as_deref(), Some("box.tail.ts.net"));
            assert!(
                !read_probe(&out)?,
                "phones::tailscale_from allocated a console window"
            );
            fs_err::remove_file(&out)?;

            // 4. Link transport spawn (`link::conn::Transport::Command`).
            let opened = Transport::Command {
                argv: vec![plain_str.to_owned()],
            }
            .spawn("test-link", false, false, false)
            .await?;
            drop(opened.stdin);
            match opened.running {
                Running::Child(mut child) => {
                    let status = child.wait().await?;
                    assert!(status.success(), "link transport child failed: {status}");
                }
                Running::Native(_) => bail!("expected child transport"),
            }
            assert!(
                !read_probe(&out)?,
                "link::conn::Transport::spawn allocated a console window"
            );
            return Ok(());
        }
        Some(other) => bail!("unexpected {ROLE_ENV}={other:?}"),
        None => {}
    }

    let dir = tempfile::tempdir()?;
    let exe = std::env::current_exe()?;
    let out = dir.path().join("probe.txt");
    let plain = dir.path().join("plain.cmd");
    let hostname = dir.path().join("hostname.cmd");
    let tailscale = dir.path().join("tailscale.cmd");
    fs_err::write(&plain, wrapper_script(None))?;
    fs_err::write(&hostname, wrapper_script(Some("test-host")))?;
    fs_err::write(
        &tailscale,
        wrapper_script(Some(
            r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net.","TailscaleIPs":["100.64.0.1"]}}"#,
        )),
    )?;

    let output = Command::new(&exe)
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(ROLE_ENV, "parent")
        .env(EXE_ENV, &exe)
        .env(OUT_ENV, &out)
        .env(PLAIN_WRAPPER_ENV, &plain)
        .env(HOSTNAME_WRAPPER_ENV, &hostname)
        .env(TAILSCALE_WRAPPER_ENV, &tailscale)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(DETACHED_PROCESS)
        .output()?;
    assert!(
        output.status.success(),
        "detached parent test failed ({}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        !read_probe(&out)?,
        "detached parent did not leave a passing no-console probe result"
    );
    Ok(())
}
