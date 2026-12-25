//! Windows regression test ensuring `search` spawns `rg` without allocating a
//! visible console window when called from a console-less parent (`DETACHED_PROCESS`,
//! matching GUI-subsystem `river-pilot.exe daemon run`).

use std::{
    os::windows::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde_json::json;
use windows_sys::Win32::System::{Console::GetConsoleWindow, Threading::DETACHED_PROCESS};

use super::{Args, run};

const ROLE_ENV: &str = "RIVER_PILOT_SEARCH_NO_CONSOLE_ROLE";
const EXE_ENV: &str = "RIVER_PILOT_SEARCH_NO_CONSOLE_EXE";
const OUT_ENV: &str = "RIVER_PILOT_SEARCH_NO_CONSOLE_OUT";
const WRAPPER_ENV: &str = "RIVER_PILOT_SEARCH_NO_CONSOLE_WRAPPER";
const WORKDIR_ENV: &str = "RIVER_PILOT_SEARCH_NO_CONSOLE_WORKDIR";
const TEST_NAME: &str = "search::windows_tests::search_spawns_rg_without_console_window";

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

#[tokio::test]
async fn search_spawns_rg_without_console_window() -> Result<()> {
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
            let wrapper =
                PathBuf::from(std::env::var_os(WRAPPER_ENV).context("missing wrapper path")?);
            let workdir =
                PathBuf::from(std::env::var_os(WORKDIR_ENV).context("missing workdir path")?);

            // Positive control: spawning the wrapper from a console-less parent
            // without CREATE_NO_WINDOW allocates a console window.
            let control = Command::new(&wrapper)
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

            // Production search path must suppress console window allocation.
            let args: Args =
                serde_json::from_value(json!({"query": "needle", "timeout_secs": 30}))?;
            run(&workdir, args, wrapper.as_os_str()).await?;
            assert!(
                !read_probe(&out)?,
                "search::run allocated a visible console window on Windows"
            );
            return Ok(());
        }
        Some(other) => bail!("unexpected {ROLE_ENV}={other:?}"),
        None => {}
    }

    let dir = tempfile::tempdir()?;
    let exe = std::env::current_exe()?;
    let out = dir.path().join("probe.txt");
    let wrapper = dir.path().join("fake-rg.cmd");
    // Redirect libtest output to NUL so `search::run` sees only the ripgrep
    // JSON summary line on stdout.
    fs_err::write(
        &wrapper,
        format!(
            "@echo off\r\nset \"{ROLE_ENV}=probe\"\r\n\"%{EXE_ENV}%\" --exact {TEST_NAME} --nocapture >NUL 2>&1\r\nif not \"%ERRORLEVEL%\"==\"0\" exit /b 1\r\necho {{\"type\":\"summary\",\"data\":{{}}}}\r\n"
        ),
    )?;

    let output = Command::new(&exe)
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(ROLE_ENV, "parent")
        .env(EXE_ENV, &exe)
        .env(OUT_ENV, &out)
        .env(WRAPPER_ENV, &wrapper)
        .env(WORKDIR_ENV, dir.path())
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
