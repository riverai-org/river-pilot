//! A test phone driven by the desktop end-to-end scenarios (`fake-phone.mjs`):
//! speaks `river-pilot/phone/1` over Iroh through `river-pilot-phone-client`, using the
//! same pairing link parser, signed hello, six-digit check, and session loop
//! the phone apps use.
//!
//! Compiled only under `desktop-test`; never part of a build that ships.
//!
//! Protocol over standard input and output, one JSON object per line:
//! - Input line 1 (secret-bearing, so it never sits in argv):
//!   `{"link": "river-pilot://pair?v=2&...", "name": "...", "model": "...", "os": "...", "appVersion": "...", "platform": "other"}`
//! - Output while pairing:
//!   `{"type": "awaiting_approval", "digits": "123456"}`
//!   `{"type": "welcomed", "device": "...", "host": {"id": "...", "name": "..."}}`
//!   or `{"type": "error", "code": 4001, "reason": "denied", "error": "..."}`
//! - After welcome:
//!   - Each stdin line is sent verbatim as one relay frame on the session.
//!   - Each relay frame from the daemon prints `{"type": "frame", "frame": <json>}`.
//!   - A closed session prints `{"type": "closed", "code": ..., "reason": ...}` and exits.
//!   - Closing stdin shuts down the dial or session cleanly and exits 0.

use std::{
    io::{self, Write},
    process::ExitCode,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use river_pilot_phone_client::{
    DeviceInfo, DialEvent, EndpointConfig, PairingClaim, PairingLink, PhoneClient, PhoneError,
    SessionEvent, Signer, SignerError, new_transport_secret, parse_pairing_link,
};
use river_pilot_relay_protocol::direct::Platform;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Init {
    link: String,
    #[serde(default = "default_name")]
    name: String,
    #[serde(default = "default_model")]
    model: String,
    #[serde(default = "default_os")]
    os: String,
    #[serde(default = "default_app_version")]
    app_version: String,
    #[serde(default)]
    platform: Platform,
}

fn default_name() -> String {
    "E2E phone".to_owned()
}

fn default_model() -> String {
    "E2E Phone".to_owned()
}

fn default_os() -> String {
    "TestOS 1".to_owned()
}

fn default_app_version() -> String {
    "1.4".to_owned()
}

struct TestSigner {
    key: EcdsaKeyPair,
    rng: SystemRandom,
}

impl TestSigner {
    fn generate() -> Result<Self> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|error| anyhow::anyhow!("generating test phone key: {error}"))?;
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref())
            .map_err(|error| anyhow::anyhow!("loading test phone key: {error}"))?;
        Ok(Self { key, rng })
    }
}

impl Signer for TestSigner {
    fn public_key(&self) -> Result<Vec<u8>, SignerError> {
        Ok(self.key.public_key().as_ref().to_vec())
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, SignerError> {
        self.key
            .sign(&self.rng, &message)
            .map(|signature| signature.as_ref().to_vec())
            .map_err(|error| SignerError::Failed {
                reason: error.to_string(),
            })
    }
}

fn emit(value: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn error_frame(kind: &str, error: &PhoneError) -> Value {
    match error {
        PhoneError::Closed { code, reason } => json!({
            "type": kind,
            "code": code,
            "reason": reason,
            "error": error.to_string(),
        }),
        other => json!({
            "type": kind,
            "reason": other.to_string(),
            "error": other.to_string(),
        }),
    }
}

pub fn main(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        eprintln!("river-pilot test-phone takes no arguments; send one JSON init line on stdin");
        return ExitCode::from(2);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("river-pilot test-phone: starting runtime: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run());
    // `tokio::io::stdin()` uses an uncancellable blocking read thread; do not
    // let an open stdin hold exit after the dial or session has already closed.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("river-pilot test-phone: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let first = lines
        .next_line()
        .await
        .context("reading init line from stdin")?
        .context("stdin ended before the init line")?;
    let init: Init = serde_json::from_str(&first).context("parsing init JSON")?;
    let PairingLink::V2 { daemon, code, .. } =
        parse_pairing_link(&init.link).map_err(|error| anyhow::anyhow!("{error}"))?
    else {
        bail!("river-pilot test-phone expects a version 2 Iroh pairing link");
    };

    let signer = Arc::new(TestSigner::generate()?);
    let device = DeviceInfo {
        platform: init.platform,
        model: init.model,
        os: init.os,
        app_version: init.app_version,
    };
    let client = PhoneClient::new(
        new_transport_secret(),
        signer,
        device,
        EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
    )
    .map_err(|error| anyhow::anyhow!("{error}"))?;

    let dial = client.connect(
        daemon,
        Some(PairingClaim {
            code,
            name: init.name,
        }),
    );

    let session = loop {
        tokio::select! {
            biased;
            line = lines.next_line() => {
                match line {
                    Ok(None) | Err(_) => {
                        dial.cancel();
                        client.shutdown();
                        client.closed().await;
                        return Ok(());
                    }
                    Ok(Some(_)) => {}
                }
            }
            next = dial.next() => match next {
                Ok(DialEvent::AwaitingApproval { digits }) => {
                    emit(&json!({
                        "type": "awaiting_approval",
                        "digits": digits,
                    }))?;
                }
                Ok(DialEvent::Welcomed { session, welcome }) => {
                    emit(&json!({
                        "type": "welcomed",
                        "device": welcome.device,
                        "host": {
                            "id": welcome.host_id,
                            "name": welcome.host_name,
                        },
                    }))?;
                    break session;
                }
                Err(error) => {
                    emit(&error_frame("error", &error))?;
                    client.shutdown();
                    client.closed().await;
                    return Ok(());
                }
            }
        }
    };

    loop {
        tokio::select! {
            biased;
            line = lines.next_line() => match line {
                Ok(Some(text)) => {
                    if text.trim().is_empty() {
                        continue;
                    }
                    if let Err(error) = session.send(text).await {
                        emit(&error_frame("closed", &error))?;
                        break;
                    }
                }
                Ok(None) | Err(_) => {
                    session.shutdown();
                    break;
                }
            },
            received = session.recv() => match received {
                Ok(SessionEvent::Frame { text }) => {
                    let frame: Value = serde_json::from_str(&text)
                        .with_context(|| format!("daemon sent non-JSON frame: {text}"))?;
                    emit(&json!({ "type": "frame", "frame": frame }))?;
                }
                Ok(SessionEvent::PathChanged { .. } | SessionEvent::SettingsChanged { .. }) => {}
                Err(error) => {
                    emit(&error_frame("closed", &error))?;
                    break;
                }
            }
        }
    }

    client.shutdown();
    client.closed().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};

    use super::*;

    #[test]
    fn init_uses_default_device_metadata_when_omitted() {
        let parsed: Init = serde_json::from_str(r#"{"link":"river-pilot://pair?v=2"}"#).unwrap();
        assert_eq!(parsed.name, "E2E phone");
        assert_eq!(parsed.model, "E2E Phone");
        assert_eq!(parsed.os, "TestOS 1");
        assert_eq!(parsed.app_version, "1.4");
        assert_eq!(parsed.platform, Platform::Other);
    }

    #[test]
    fn signer_produces_valid_p256_public_key_and_der_signature() {
        let signer = TestSigner::generate().unwrap();
        let public = signer.public_key().unwrap();
        assert_eq!(public.len(), 65);
        assert_eq!(public[0], 0x04);
        let message = b"river-pilot-phone-v1\0check";
        let signature = signer.sign(message.to_vec()).unwrap();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &public)
            .verify(message, &signature)
            .unwrap();
    }

    #[test]
    fn error_frame_keeps_close_code_and_reason() {
        let frame = error_frame(
            "error",
            &PhoneError::Closed {
                code: 4001,
                reason: "denied".to_owned(),
            },
        );
        assert_eq!(frame["type"], "error");
        assert_eq!(frame["code"], 4001);
        assert_eq!(frame["reason"], "denied");
    }

    #[test]
    fn shutdown_background_does_not_block_on_pending_stdin_reader() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        runtime.spawn_blocking(move || {
            let _ = started_tx.send(());
            let _ = hold_rx.recv();
        });
        started_rx.recv().unwrap();
        // Mirrors `main()`: shutting down the runtime returns immediately even
        // while a blocking thread (like `tokio::io::stdin()`) is still parked.
        runtime.shutdown_background();
        drop(hold_tx);
    }
}
