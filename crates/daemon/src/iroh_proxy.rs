//! Hidden `iroh-proxy` subcommand for OpenSSH `ProxyCommand`.
//!
//! Connects to the local River Pilot daemon's `control.sock`, asks it to open a
//! `river-pilot/ssh/1` QUIC stream over the daemon's single Iroh endpoint, and then
//! pipes raw stdin/stdout byte-for-byte with clean half-close.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Parser;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::Dirs;

#[derive(Debug, clap::Args)]
pub struct IrohProxyArgs {
    /// Target daemon's Iroh endpoint ID.
    #[arg(long)]
    pub endpoint: String,
    /// Optional host name from `iroh-hosts.toml` for relay/address hints.
    #[arg(long)]
    pub host: Option<String>,
    /// Explicit path to the local daemon's `control.sock`. Defaults to
    /// `Dirs::from_env()?.socket`.
    #[arg(long)]
    pub socket: Option<PathBuf>,
}

#[derive(Debug, Parser)]
#[command(name = "river-pilot daemon iroh-proxy")]
struct Standalone {
    #[command(flatten)]
    args: IrohProxyArgs,
}

/// Entry point for `river-pilot daemon iroh-proxy …` from the desktop binary.
pub fn run_from_args(args: &[String]) -> Result<()> {
    let exe = river_pilot_core::flavor::current()
        .installer
        .executable_name;
    let name = format!("{exe} daemon iroh-proxy");
    let parsed = Standalone::parse_from(
        std::iter::once(name.as_str()).chain(args.iter().map(String::as_str)),
    );
    run(parsed.args)
}

/// Connects through `control.sock` and pipes stdin/stdout to the remote
/// `river-pilot/ssh/1` stream.
pub fn run(args: IrohProxyArgs) -> Result<()> {
    let socket = match args.socket {
        Some(socket) => socket,
        None => Dirs::from_env()?.socket,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the iroh-proxy runtime")?;
    let result = runtime.block_on(proxy_async(socket, args.endpoint, args.host));
    // Never hang process exit on Tokio's blocking stdin reader thread once the
    // remote SSH stream has closed.
    runtime.shutdown_background();
    result
}

async fn proxy_async(socket: PathBuf, endpoint: String, host: Option<String>) -> Result<()> {
    let stream = crate::dirs::connect_unix_async(&socket)
        .await
        .with_context(|| {
            format!(
                "connecting to local River Pilot control socket {} for iroh-proxy",
                socket.display()
            )
        })?;
    let (read_half, mut write_half) = stream.into_split();
    let request = match host {
        Some(host) => json!({ "irohProxy": endpoint, "host": host }),
        None => json!({ "irohProxy": endpoint }),
    };
    write_half
        .write_all(format!("{request}\n").as_bytes())
        .await
        .context("sending irohProxy request to local daemon")?;
    write_half
        .flush()
        .await
        .context("flushing irohProxy request to local daemon")?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .await
        .context("reading irohProxy response from local daemon")?;
    if n == 0 {
        bail!("local River Pilot daemon closed control socket without answering irohProxy");
    }
    let answer: Value = serde_json::from_str(line.trim()).with_context(|| {
        format!(
            "decoding irohProxy response from local daemon: {:?}",
            line.trim()
        )
    })?;
    if let Some(error) = answer["error"].as_str() {
        bail!("{error}");
    }
    if answer["ok"] != true {
        bail!("unexpected irohProxy response from local daemon: {answer}");
    }

    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();

    let stdin_to_unix = async {
        #[cfg(unix)]
        let result = {
            let res = tokio::io::copy(&mut stdin, &mut write_half).await;
            let _ = write_half.shutdown().await;
            res
        };
        #[cfg(windows)]
        let result = crate::ipc::write_framed_copy(&mut stdin, &mut write_half).await;
        result
    };
    let unix_to_stdout = async {
        #[cfg(unix)]
        let result = tokio::io::copy(&mut reader, &mut stdout).await;
        #[cfg(windows)]
        let result = crate::ipc::read_framed_copy(&mut reader, &mut stdout).await;
        let _ = stdout.flush().await;
        result
    };

    // Wait for the remote stream to finish; if stdin closes first, half-close
    // the Unix socket and keep draining stdout until the remote closes.
    tokio::pin!(stdin_to_unix);
    tokio::pin!(unix_to_stdout);
    let mut stdin_done = false;
    loop {
        tokio::select! {
            res = &mut unix_to_stdout => {
                res.context("reading from iroh-proxy stream")?;
                return Ok(());
            }
            res = &mut stdin_to_unix, if !stdin_done => {
                stdin_done = true;
                if let Err(error) = res {
                    // BrokenPipe when the remote closed just before stdin flushed.
                    if error.kind() != std::io::ErrorKind::BrokenPipe {
                        return Err(error).context("writing to iroh-proxy stream");
                    }
                }
            }
        }
    }
}
