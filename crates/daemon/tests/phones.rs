#![cfg(unix)]
//! `river-pilot-daemon phones` and `river-pilot-daemon pair` against a running daemon
//! with its own home, data directory and socket, as a user runs them on a
//! headless host. The listener binds loopback only.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    process::{Command, Output, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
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

/// A phone's device key, as the chip would hold it.
struct ChipKey(aws_lc_rs::signature::EcdsaKeyPair);

impl ChipKey {
    fn new() -> Result<Self> {
        Ok(Self(aws_lc_rs::signature::EcdsaKeyPair::generate(
            &aws_lc_rs::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
        )?))
    }
}

impl river_pilot_phone_client::Signer for ChipKey {
    fn public_key(&self) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        use aws_lc_rs::signature::KeyPair;
        Ok(self.0.public_key().as_ref().to_vec())
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        self.0
            .sign(&aws_lc_rs::rand::SystemRandom::new(), &message)
            .map(|signature| signature.as_ref().to_vec())
            .map_err(|_| river_pilot_phone_client::SignerError::Failed {
                reason: "the test key did not sign".into(),
            })
    }
}

/// An updated phone app: its own transport key and chip key.
fn phone() -> Result<std::sync::Arc<river_pilot_phone_client::PhoneClient>> {
    Ok(river_pilot_phone_client::PhoneClient::new(
        river_pilot_phone_client::new_transport_secret(),
        std::sync::Arc::new(ChipKey::new()?),
        river_pilot_phone_client::DeviceInfo {
            platform: river_pilot_relay_protocol::direct::Platform::Ios,
            model: "iPhone 17 Pro".into(),
            os: "iOS 27.1".into(),
            app_version: "1.4".into(),
        },
        river_pilot_phone_client::EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
    )?)
}

/// `river-pilot-daemon pair --json`, its standard input and its lines.
struct Pairing {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    lines: std::sync::mpsc::Receiver<serde_json::Value>,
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
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if let Ok(value) = serde_json::from_str(&line)
                    && tx.send(value).is_err()
                {
                    return;
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            lines,
        })
    }

    /// The next line it prints.
    fn next(&self) -> Result<serde_json::Value> {
        self.lines
            .recv_timeout(WAIT)
            .context("pair --json printed nothing more")
    }

    /// The first line whose `state` is `state`.
    fn until(&self, state: &str) -> Result<serde_json::Value> {
        loop {
            let line = self.next()?;
            if line["state"] == state {
                return Ok(line);
            }
        }
    }

    fn answer(&mut self, answer: &str) -> Result<()> {
        use std::io::Write;
        let stdin = self.stdin.as_mut().context("pair's input has ended")?;
        writeln!(stdin, "{answer}")?;
        stdin.flush()?;
        Ok(())
    }

    /// Ends pair's input, as a script that has nothing more to say.
    fn end_input(&mut self) {
        self.stdin = None;
    }

    /// Whether it exited successfully, and what it printed to stderr.
    fn finish(self) -> Result<(bool, String)> {
        let output = self.child.wait_with_output()?;
        Ok((output.status.success(), String::from_utf8(output.stderr)?))
    }
}

/// The daemon's status, as `phones --json` prints it.
fn status() -> Result<serde_json::Value> {
    Ok(serde_json::from_str(&ok(&["phones", "--json"])?)?)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phones_commands_pair_a_phone_over_iroh_on_a_headless_host() -> Result<()> {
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
    let connections_file = dirs.config.with_file_name("connections.toml");

    let blocking = |work: Box<dyn FnOnce() -> Result<()> + Send>| tokio::task::spawn_blocking(work);
    blocking(Box::new(|| {
        let printed = ok(&["phones"])?;
        ensure!(
            printed.contains("Phones may not connect") && printed.contains("No phones are paired"),
            "off by default, but status printed {printed}"
        );
        let error = refused(&["pair", "--json"])?;
        ensure!(
            error.contains("Allow phones to connect"),
            "pair with phones off answered {error}"
        );
        // Never n0's relays in a test: direct only, on loopback.
        let enabled = ok(&[
            "phones",
            "enable",
            "--relays",
            "none",
            "--lookup",
            "none",
            "--listen",
            "127.0.0.1",
        ])?;
        ensure!(
            enabled.contains("Phones may connect over Iroh"),
            "enable printed {enabled}"
        );
        Ok(())
    }))
    .await??;
    let file = fs_err::read_to_string(&connections_file)?;
    ensure!(
        file.contains("phones = true") && file.contains("relays = \"none\""),
        "connections.toml holds {file}"
    );
    let saved: toml::Value = toml::from_str(&file)?;
    ensure!(
        saved["port"].as_integer().is_some_and(|port| port > 0),
        "the port the first start picked is kept: {file}"
    );

    // A phone pairs: the command shows the attempt and its digits, the same
    // the phone shows, and pairs it once allowed.
    let mut pairing = blocking_pairing().await?;
    let offer = pairing.next()?;
    let link = offer["link"].as_str().context("no link")?.to_owned();
    ensure!(
        link.starts_with("river-pilot://pair?v=2&node=")
            && !link.contains("relay=")
            && link.contains("&addr=127.0.0.1"),
        "pair printed {link}"
    );
    let river_pilot_phone_client::PairingLink::V2 {
        daemon: address,
        code,
        ..
    } = river_pilot_phone_client::parse_pairing_link(&link)?
    else {
        anyhow::bail!("not a version 2 link");
    };
    let ada = phone()?;
    let dial = ada.connect(
        address.clone(),
        Some(river_pilot_phone_client::PairingClaim {
            code: code.clone(),
            name: "Ada's iPhone".into(),
        }),
    );
    let river_pilot_phone_client::DialEvent::AwaitingApproval { digits } =
        tokio::time::timeout(WAIT, dial.next()).await??
    else {
        anyhow::bail!("not asked to wait for Allow");
    };
    let asked = tokio::task::block_in_place(|| pairing.until("awaitingApproval"))?;
    ensure!(asked["digits"] == digits.as_str(), "{asked} for {digits}");
    ensure!(
        asked["name"] == "Ada's iPhone" && asked["model"] == "iPhone 17 Pro",
        "{asked}"
    );
    pairing.answer("allow")?;
    let river_pilot_phone_client::DialEvent::Welcomed { session, welcome } =
        tokio::time::timeout(WAIT, dial.next()).await??
    else {
        anyhow::bail!("not welcomed");
    };
    ensure!(welcome.wss.is_none(), "this computer serves no wss://");
    let paired = tokio::task::block_in_place(|| pairing.until("paired"))?;
    ensure!(paired["device"] == welcome.device.as_str(), "{paired}");
    let (succeeded, stderr) = tokio::task::block_in_place(|| pairing.finish())?;
    ensure!(succeeded, "pair --json failed: {stderr}");

    // The list shows it, as the plan says, and never the code.
    let device = welcome.device.clone();
    let listed = tokio::task::block_in_place(status)?;
    ensure!(
        !listed.to_string().contains(&code),
        "the status names the code"
    );
    let phone_row = listed["phones"][0].clone();
    ensure!(
        phone_row["id"] == device.as_str()
            && phone_row["connected"] == true
            && phone_row["path"] == "direct"
            && phone_row["ip"] == "127.0.0.1"
            && phone_row["model"] == "iPhone 17 Pro"
            && phone_row.get("publicKey").is_none(),
        "{phone_row}"
    );
    let table = tokio::task::block_in_place(|| ok(&["phones"]))?;
    ensure!(
        table.contains("Iroh, direct") && table.contains("connected now"),
        "{table}"
    );

    // A second phone is denied: it hears so, and the command fails.
    let mut pairing = blocking_pairing().await?;
    let offer = pairing.next()?;
    let river_pilot_phone_client::PairingLink::V2 {
        daemon: address,
        code,
        ..
    } = river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("no link")?)?
    else {
        anyhow::bail!("not a version 2 link");
    };
    let intruder = phone()?;
    let dial = intruder.connect(
        address,
        Some(river_pilot_phone_client::PairingClaim {
            code,
            name: "Not Ada's".into(),
        }),
    );
    tokio::time::timeout(WAIT, dial.next()).await??;
    tokio::task::block_in_place(|| pairing.until("awaitingApproval"))?;
    pairing.answer("deny")?;
    match tokio::time::timeout(WAIT, dial.next()).await? {
        Err(river_pilot_phone_client::PhoneError::Closed { code, reason }) => {
            ensure!(code == 4005 && reason == "denied", "{code} {reason}");
        }
        Err(other) => anyhow::bail!("a denied phone got {other:?}"),
        Ok(_) => anyhow::bail!("a denied phone got in"),
    }
    let (succeeded, _) = tokio::task::block_in_place(|| pairing.finish())?;
    ensure!(!succeeded, "pair succeeded though the phone was refused");

    // A phone that cancels while it waits: the command says so at once,
    // with nothing typed.
    let pairing = blocking_pairing().await?;
    let offer = pairing.next()?;
    let river_pilot_phone_client::PairingLink::V2 {
        daemon: address,
        code,
        ..
    } = river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("no link")?)?
    else {
        anyhow::bail!("not a version 2 link");
    };
    let claim = |code: &str| river_pilot_phone_client::PairingClaim {
        code: code.to_owned(),
        name: "Ada's iPhone".into(),
    };
    let dial = intruder.connect(address.clone(), Some(claim(&code)));
    tokio::time::timeout(WAIT, dial.next()).await??;
    tokio::task::block_in_place(|| pairing.until("awaitingApproval"))?;
    dial.cancel();
    tokio::task::block_in_place(|| pairing.until("cancelled"))?;
    let (succeeded, stderr) = tokio::task::block_in_place(|| pairing.finish())?;
    ensure!(!succeeded && stderr.contains("cancelled"), "{stderr}");

    // Two phones on one code while the first waits: leaked, said at once.
    let pairing = blocking_pairing().await?;
    let offer = pairing.next()?;
    let river_pilot_phone_client::PairingLink::V2 {
        daemon: address,
        code,
        ..
    } = river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("no link")?)?
    else {
        anyhow::bail!("not a version 2 link");
    };
    let first = intruder.connect(address.clone(), Some(claim(&code)));
    tokio::time::timeout(WAIT, first.next()).await??;
    tokio::task::block_in_place(|| pairing.until("awaitingApproval"))?;
    let other = phone()?;
    let second = other.connect(address, Some(claim(&code)));
    match tokio::time::timeout(WAIT, second.next()).await? {
        Err(river_pilot_phone_client::PhoneError::Closed { code, reason }) => {
            ensure!(code == 4005 && reason == "leaked", "{code} {reason}");
        }
        Err(error) => anyhow::bail!("the second phone got {error:?}"),
        Ok(_) => anyhow::bail!("the second phone got in"),
    }
    tokio::task::block_in_place(|| pairing.until("leaked"))?;
    let (succeeded, stderr) = tokio::task::block_in_place(|| pairing.finish())?;
    ensure!(!succeeded && stderr.contains("Two phones"), "{stderr}");
    other.shutdown();

    // Without --json, pair asks y/N in a terminal only: a script's input
    // (`yes | river-pilot-daemon pair`) is refused before any code is made.
    tokio::task::block_in_place(|| -> Result<()> {
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
            .arg("pair")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().context("pair's stdin")?;
        writeln!(stdin, "y")?;
        drop(stdin);
        // A pair that took the script would wait for a phone: one wait,
        // then it is stopped.
        let pid = child.id();
        let (done, output) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(child.wait_with_output()));
        let Ok(output) = output.recv_timeout(WAIT) else {
            let pid = rustix::process::Pid::from_raw(i32::try_from(pid)?).context("pid")?;
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            anyhow::bail!("a script's pair waited for a phone");
        };
        let output = output?;
        let stderr = String::from_utf8(output.stderr)?;
        ensure!(!output.status.success(), "a script's pair ran");
        ensure!(
            stderr.contains("Use --json to answer from a script"),
            "{stderr}"
        );
        ensure!(
            !String::from_utf8(output.stdout)?.contains("river-pilot://pair"),
            "a code was made for a script"
        );
        Ok(())
    })?;

    // In a terminal, nothing typed before the prompt answers it, the
    // second line typed ahead no more than the first; input that ends then
    // refuses the phone.
    let (mut child, terminal, link) = tokio::task::block_in_place(|| -> Result<_> {
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        use std::{
            io::{BufRead, Write},
            os::unix::ffi::OsStrExt,
        };
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        // Kept from pair, so dropping it here ends pair's input.
        rustix::io::fcntl_setfd(&controller, rustix::io::FdFlags::CLOEXEC)?;
        grantpt(&controller)?;
        unlockpt(&controller)?;
        let name = ptsname(&controller, Vec::new())?;
        let input = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(std::ffi::OsStr::from_bytes(name.as_bytes()))?;
        let mut child = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"))
            .arg("pair")
            .stdin(Stdio::from(input))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut terminal = std::fs::File::from(controller);
        let mut stdout = std::io::BufReader::new(child.stdout.take().context("pair's stdout")?);
        let mut line = String::new();
        let link = loop {
            line.clear();
            ensure!(stdout.read_line(&mut line)? > 0, "pair printed no link");
            if line.trim().starts_with("river-pilot://pair") {
                break line.trim().to_owned();
            }
        };
        std::thread::spawn(move || std::io::copy(&mut stdout, &mut std::io::sink()));
        // Typed before any phone asks: two lines, so one waits behind the
        // other as the prompt shows.
        terminal.write_all(b"y\ny\n")?;
        terminal.flush()?;
        Ok((child, terminal, link))
    })?;
    let river_pilot_phone_client::PairingLink::V2 {
        daemon: address,
        code,
        ..
    } = river_pilot_phone_client::parse_pairing_link(&link)?
    else {
        anyhow::bail!("not a version 2 link");
    };
    let typed = phone()?;
    let waiting = typed.connect(address, Some(claim(&code)));
    tokio::time::timeout(WAIT, waiting.next()).await??;
    // The terminal goes away: input ends.
    drop(terminal);
    match tokio::time::timeout(WAIT, waiting.next()).await? {
        Err(river_pilot_phone_client::PhoneError::Closed { code, reason }) => {
            ensure!(code == 4005 && reason == "denied", "{code} {reason}");
        }
        Err(error) => anyhow::bail!("the phone got {error:?}"),
        Ok(_) => anyhow::bail!("a \"y\" typed before the prompt let the phone in"),
    }
    tokio::task::block_in_place(|| child.wait())?;
    typed.shutdown();

    // With --json, a line written before an attempt's state line never
    // answers it unless it names the attempt, and one that names another
    // attempt never does.
    let mut pairing = blocking_pairing().await?;
    let offer = pairing.next()?;
    pairing.answer("allow")?;
    let river_pilot_phone_client::PairingLink::V2 {
        daemon: address,
        code,
        ..
    } = river_pilot_phone_client::parse_pairing_link(offer["link"].as_str().context("no link")?)?
    else {
        anyhow::bail!("not a version 2 link");
    };
    let scripted = phone()?;
    let waiting = scripted.connect(address, Some(claim(&code)));
    tokio::time::timeout(WAIT, waiting.next()).await??;
    tokio::task::block_in_place(|| pairing.until("awaitingApproval"))?;
    pairing.answer("allow some-other-attempt")?;
    pairing.end_input();
    match tokio::time::timeout(WAIT, waiting.next()).await? {
        Err(river_pilot_phone_client::PhoneError::Closed { code, reason }) => {
            ensure!(code == 4005 && reason == "denied", "{code} {reason}");
        }
        Err(error) => anyhow::bail!("the phone got {error:?}"),
        Ok(_) => anyhow::bail!("an answer not for this attempt let the phone in"),
    }
    let (succeeded, _) = tokio::task::block_in_place(|| pairing.finish())?;
    ensure!(!succeeded, "pair succeeded though the phone was refused");
    scripted.shutdown();

    // Rename, then revoke: the phone's session ends with 4001 at once.
    let short = device[..8].to_owned();
    tokio::task::block_in_place(|| -> Result<()> {
        let renamed = ok(&["phones", "rename", &short, "Ada's\u{202e} work phone"])?;
        ensure!(renamed.contains("to Ada's work phone"), "{renamed}");
        let error = refused(&["phones", "revoke", "0123"])?;
        ensure!(error.contains("No paired phone"), "{error}");
        for empty in ["", " "] {
            let error = refused(&["phones", "revoke", empty])?;
            ensure!(error.contains("Give the id"), "{error}");
        }
        let revoked = ok(&["phones", "revoke", &short])?;
        ensure!(revoked.contains("Removed Ada's work phone"), "{revoked}");
        Ok(())
    })?;
    loop {
        match tokio::time::timeout(WAIT, session.recv()).await? {
            Ok(_) => {}
            Err(river_pilot_phone_client::PhoneError::Closed { code, reason }) => {
                ensure!(code == 4001 && reason == "revoked", "{code} {reason}");
                break;
            }
            Err(other) => anyhow::bail!("a revoked phone got {other:?}"),
        }
    }
    ensure!(tokio::task::block_in_place(status)?["phones"] == serde_json::json!([]));

    tokio::task::block_in_place(|| -> Result<()> {
        let disabled = ok(&["phones", "disable"])?;
        ensure!(disabled.contains("no longer connect"), "{disabled}");
        let printed = ok(&["phones"])?;
        ensure!(printed.contains("Phones may not connect"), "{printed}");
        Ok(())
    })?;
    ada.shutdown();
    intruder.shutdown();
    daemon.abort();
    Ok(())
}

/// Starts `pair --json` from a blocking thread.
async fn blocking_pairing() -> Result<Pairing> {
    tokio::task::spawn_blocking(Pairing::start).await?
}
