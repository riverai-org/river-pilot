#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
//! `river-pilot-daemon` names its build before any of its commands runs, not only
//! when it serves: the model listing `onboard provider` sends to check a
//! provider carries it, from the `build-id` beside the binary.

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::Arc,
};

use anyhow::Result;

/// A provider that answers every request with one model, and the
/// `User-Agent` of each request it got.
fn provider() -> Result<(String, Arc<parking_lot::Mutex<Vec<String>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let agents = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Ok(read) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(read);
            let mut agent = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("user-agent")
                {
                    agent = value.trim().to_owned();
                }
            }
            agents.lock().push(agent);
            let body = r#"{"object":"list","data":[{"id":"gpt-test","object":"model","owned_by":"test"}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok((url, seen))
}

/// What `river-pilot-daemon onboard provider` run from `daemon` sends: the
/// `User-Agent` of every request it made, in a profile of its own.
fn onboard(daemon: &Path) -> Result<Vec<String>> {
    let (url, seen) = provider()?;
    let profile = tempfile::tempdir()?;
    let mut command = Command::new(daemon);
    river_pilot_harness::fixture::without_profile(&mut command);
    let output = command
        .args([
            "onboard",
            "provider",
            "openai",
            "--no-key",
            "--base-url",
            &url,
        ])
        .env("RIVER_PILOT_HOME", profile.path())
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "onboard failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let seen = seen.lock().clone();
    anyhow::ensure!(!seen.is_empty(), "onboard checked no models");
    Ok(seen)
}

#[test]
fn a_published_daemons_commands_name_its_build() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let daemon = dir.path().join(format!(
        "river-pilot-daemon{}",
        std::env::consts::EXE_SUFFIX
    ));
    river_pilot_harness::fixture::executable(
        &daemon,
        fs_err::read(env!("CARGO_BIN_EXE_river-pilot-daemon"))?,
    )?;
    fs_err::write(dir.path().join("build-id"), "261127-8d8b83e8\n")?;
    for agent in onboard(&daemon)? {
        assert_eq!(agent, "river-pilot/261127-8d8b83e8");
    }
    Ok(())
}

#[test]
fn a_daemon_beside_no_build_id_says_dev() -> Result<()> {
    let daemon = Path::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
    assert!(!daemon.with_file_name("build-id").exists());
    for agent in onboard(daemon)? {
        assert_eq!(agent, "river-pilot/dev");
    }
    Ok(())
}
