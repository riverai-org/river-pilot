#![cfg(unix)]
//! Reconfiguring an already-enabled Iroh endpoint via `river-pilot-daemon phones
//! enable ...` must not return on the previous endpoint's stale `ready` state:
//! `settle` waits until `endpointRevision == wantedRevision`, and an immediate
//! `river-pilot-daemon pair --json` emits only the new endpoint's settings and dials
//! cleanly on the first try.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

mod common;

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use common::run;
use river_pilot_daemon::{Dirs, control};
use river_pilot_phone_client::{
    DeviceInfo, DialEvent, EndpointConfig, PairingClaim, PairingLink, PhoneClient, Signer,
    SignerError, parse_pairing_link,
};
use river_pilot_relay_protocol::direct::Platform;
use serde_json::{Value, json};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(30);

struct ChipKey(aws_lc_rs::signature::EcdsaKeyPair);

impl ChipKey {
    fn new() -> Result<Self> {
        Ok(Self(aws_lc_rs::signature::EcdsaKeyPair::generate(
            &aws_lc_rs::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
        )?))
    }
}

impl Signer for ChipKey {
    fn public_key(&self) -> Result<Vec<u8>, SignerError> {
        use aws_lc_rs::signature::KeyPair;
        Ok(self.0.public_key().as_ref().to_vec())
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, SignerError> {
        self.0
            .sign(&aws_lc_rs::rand::SystemRandom::new(), &message)
            .map(|signature| signature.as_ref().to_vec())
            .map_err(|_| SignerError::Failed {
                reason: "the test key did not sign".into(),
            })
    }
}

/// `river-pilot-daemon pair --json` with bounded line reading and a `Drop` guard so
/// early `?` returns never leak a live child process.
struct Pairing {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
}

impl Pairing {
    fn start() -> Result<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
            .args(["pair", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = Some(child.stdin.take().context("pair's stdin")?);
        let stdout = child.stdout.take().context("pair's stdout")?;
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if let Ok(value) = serde_json::from_str(&line)
                    && tx.send(value).is_err()
                {
                    return;
                }
            }
        });
        Ok(Self {
            child: Some(child),
            stdin,
            lines,
        })
    }

    fn next(&self) -> Result<Value> {
        self.lines
            .recv_timeout(WAIT)
            .context("pair --json printed nothing more within WAIT")
    }

    fn until(&self, state: &str) -> Result<Value> {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            ensure!(!left.is_zero(), "pair --json never reached state {state}");
            let line = self
                .lines
                .recv_timeout(left)
                .with_context(|| format!("pair --json stopped before state {state}"))?;
            if line["state"] == state {
                return Ok(line);
            }
        }
    }

    fn answer(&mut self, answer: &str) -> Result<()> {
        let stdin = self.stdin.as_mut().context("pair's stdin closed")?;
        writeln!(stdin, "{answer}")?;
        stdin.flush()?;
        Ok(())
    }

    fn finish(mut self) -> Result<(bool, String)> {
        self.stdin = None;
        let child = self.child.take().context("pair child already reaped")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        let output = rx
            .recv_timeout(WAIT)
            .context("pair --json did not exit within WAIT")??;
        Ok((output.status.success(), String::from_utf8(output.stderr)?))
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.stdin = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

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

/// Runs both the deterministic fake-daemon `settle` revision test and the real
/// daemon reconfigure-then-pair test sequentially inside this isolated binary.
#[test]
fn phones_enable_reconfigure_waits_for_new_revision_and_pairs_cleanly() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    // SAFETY: single test in this binary, sealed BEFORE any Tokio runtime or
    // worker threads are spawned.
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

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        // 1. Deterministic fake-daemon test: `settle()` must NOT return on a
        //    stale `endpoint.state == "ready"` when `endpointRevision !=
        //    wantedRevision`.
        {
            let fake_home = tempfile::Builder::new().tempdir_in("/tmp")?;
            let run_dir = fake_home.path().join("run");
            fs_err::create_dir_all(&run_dir)?;
            let sock_path = run_dir.join("daemon.sock");
            let listener = UnixListener::bind(&sock_path)?;
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_srv = stop.clone();

            let server = std::thread::spawn(move || -> Result<usize> {
                let mut phone_polls = 0usize;
                loop {
                    let (mut stream, _) = listener.accept()?;
                    if stop_srv.load(std::sync::atomic::Ordering::Acquire) {
                        return Ok(phone_polls);
                    }
                    stream.set_read_timeout(Some(WAIT))?;
                    let mut line = String::new();
                    if BufReader::new(stream.try_clone()?).read_line(&mut line)? == 0 {
                        continue;
                    }
                    let req: Value = serde_json::from_str(&line)?;
                    let reply = if req["request"] == "act" {
                        json!({"id": 1, "ok": {}})
                    } else if req["method"] == "phones" {
                        phone_polls += 1;
                        let (port, applied) = if phone_polls <= 2 {
                            (37326u64, 1u64)
                        } else {
                            (41160u64, 2u64)
                        };
                        json!({
                            "id": 1,
                            "ok": {
                                "connections": {
                                    "phones": true,
                                    "relays": "none",
                                    "lookup": "none",
                                    "listen": ["127.0.0.1"],
                                    "port": port
                                },
                                "endpoint": {
                                    "state": "ready",
                                    "id": "ce39151f19c5c1310de506cf70c15ff2d38282f99978945e55f244d7977d0bbf",
                                    "port": port,
                                    "addrs": [format!("127.0.0.1:{port}")],
                                    "missing": [],
                                    "relays": []
                                },
                                "wantedRevision": 2,
                                "endpointRevision": applied,
                                "listener": {"state": "off"},
                                "moving": null,
                                "notice": null,
                                "duplicateKey": false,
                                "phones": []
                            }
                        })
                    } else {
                        bail!("unexpected request on fake daemon: {req}");
                    };
                    stream.write_all(format!("{reply}\n").as_bytes())?;
                    if phone_polls >= 3 {
                        return Ok(phone_polls);
                    }
                }
            });

            let fake_home_path = fake_home.path().to_path_buf();
            let output = tokio::task::spawn_blocking(move || -> Result<std::process::Output> {
                let mut cmd = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
                river_pilot_harness::fixture::without_profile(&mut cmd);
                Ok(cmd
                    .args([
                        "phones",
                        "enable",
                        "--relays",
                        "none",
                        "--lookup",
                        "none",
                        "--listen",
                        "127.0.0.1",
                        "--port",
                        "0",
                    ])
                    .env_remove("XDG_STATE_HOME")
                    .env_remove("XDG_RUNTIME_DIR")
                    .env_remove("DBUS_SESSION_BUS_ADDRESS")
                    .env("HOME", &fake_home_path)
                    .env("RIVER_PILOT_HOME", &fake_home_path)
                    .output()?)
            })
            .await??;
            stop.store(true, std::sync::atomic::Ordering::Release);
            let _ = std::os::unix::net::UnixStream::connect(&sock_path);
            let polls = server
                .join()
                .map_err(|_| anyhow::anyhow!("fake daemon panicked"))??;
            ensure!(
                output.status.success(),
                "phones enable against fake daemon failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout)?;
            ensure!(
                polls == 3 && stdout.contains("UDP port 41160"),
                "settle returned on stale revision before poll 3 (polls={polls}): {stdout}"
            );
        }

        // 2. Real daemon reconfigure sequence: enable with custom loopback
        //    relay + lookup hints, then immediately reconfigure to `--relays
        //    none --lookup none --listen 127.0.0.1 --port 0`, then immediately
        //    run `pair --json` and dial with a real `PhoneClient`.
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

        let first_out = tokio::task::spawn_blocking(|| {
            ok(&[
                "phones",
                "enable",
                "--relays",
                "https://127.0.0.1:9/",
                "--lookup",
                "https://127.0.0.1:9/",
                "--listen",
                "127.0.0.1",
                "--port",
                "0",
            ])
        })
        .await??;
        ensure!(
            first_out.contains("Phones may connect over Iroh"),
            "first enable: {first_out}"
        );
        let first_status: Value = serde_json::from_str(
            &tokio::task::spawn_blocking(|| ok(&["phones", "--json"])).await??,
        )?;
        let first_port = first_status["endpoint"]["port"]
            .as_u64()
            .context("first port")?;

        let second_out = tokio::task::spawn_blocking(|| {
            ok(&[
                "phones",
                "enable",
                "--relays",
                "none",
                "--lookup",
                "none",
                "--listen",
                "127.0.0.1",
                "--port",
                "0",
            ])
        })
        .await??;
        let second_status: Value = serde_json::from_str(
            &tokio::task::spawn_blocking(|| ok(&["phones", "--json"])).await??,
        )?;
        let second_port = second_status["endpoint"]["port"]
            .as_u64()
            .context("second port")?;
        ensure!(
            second_status["endpointRevision"] == second_status["wantedRevision"],
            "reconfigured status not settled: {second_status}"
        );
        ensure!(
            second_out.contains(&format!("UDP port {second_port}")),
            "second enable printed stale port (first={first_port}, second={second_port}): {second_out}"
        );

        let mut pairing = Pairing::start()?;
        let offer = pairing.next()?;
        let link = offer["link"].as_str().context("pair --json link")?;
        ensure!(
            !link.contains("relay=") && !link.contains("lookup=") && !link.contains("n0.iroh.link"),
            "immediate pair --json leaked stale relay/lookup hints: {link}"
        );
        ensure!(
            link.contains(&format!("addr=127.0.0.1%3A{second_port}")),
            "immediate pair --json did not advertise new port {second_port}: {link}"
        );

        let PairingLink::V2 {
            code,
            daemon: target,
            ..
        } = parse_pairing_link(link)?
        else {
            bail!("expected V2 link: {link}");
        };
        let phone = PhoneClient::new(
            river_pilot_phone_client::new_transport_secret(),
            Arc::new(ChipKey::new()?),
            DeviceInfo {
                platform: Platform::Ios,
                model: "iPhone 17 Pro".into(),
                os: "iOS 27.1".into(),
                app_version: "1.4".into(),
            },
            EndpointConfig {
                port_mapping: false,
            },
            tokio::runtime::Handle::current(),
        )?;
        let dial = phone.connect(
            target,
            Some(PairingClaim {
                code,
                name: "Reconfig Phone".into(),
            }),
        );
        let phone_digits = match timeout(WAIT, dial.next()).await?? {
            DialEvent::AwaitingApproval { digits } => digits,
            DialEvent::Welcomed { .. } => bail!("welcomed without Allow"),
        };
        let state = pairing.until("awaitingApproval")?;
        ensure!(
            state["digits"] == phone_digits,
            "unexpected pair digits: {state}"
        );
        pairing.answer("allow")?;
        let _session = match timeout(WAIT, dial.next()).await?? {
            DialEvent::Welcomed { session, .. } => session,
            DialEvent::AwaitingApproval { .. } => bail!("second AwaitingApproval"),
        };
        let (ok_exit, stderr) = pairing.finish()?;
        ensure!(ok_exit, "pair --json failed: {stderr}");

        phone.shutdown();
        daemon.abort();
        Ok(())
    })
}
