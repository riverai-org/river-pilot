//! An `iroh-relay` server for the network-namespace tests: runs in its own
//! namespace, on `--ip`, with the certificate (DER) and PKCS #8 key (DER) a
//! test made for that address. Prints one line of JSON naming its HTTPS
//! and QUIC addresses, then serves until its standard input ends.
//!
//! Built with `cargo build -p river-pilot-net --example test_relay`; never part of
//! a build that ships.

use std::{io::Read as _, net::IpAddr, sync::Arc};

use anyhow::{Context, Result, bail};
use iroh_relay::server::{CertConfig, QuicConfig, RelayConfig, Server, ServerConfig, TlsConfig};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

fn main() -> Result<()> {
    let mut ip = None;
    let mut cert = None;
    let mut key = None;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .with_context(|| format!("{flag} takes a value"))?;
        match flag.as_str() {
            "--ip" => ip = Some(value.parse::<IpAddr>()?),
            "--cert" => cert = Some(std::fs::read(&value)?),
            "--key" => key = Some(std::fs::read(&value)?),
            other => bail!("unknown flag {other}"),
        }
    }
    let ip = ip.context("--ip")?;
    let cert = CertificateDer::from(cert.context("--cert")?);
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.context("--key")?));
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let mut relay = RelayConfig::new((ip, 0));
        relay.tls = Some(TlsConfig::new(
            (ip, 0),
            CertConfig::Manual { server_config: tls },
        ));
        let mut config = ServerConfig::default();
        config.relay = Some(relay);
        // QUIC address discovery on the port a relay named by its URL alone
        // is taken to serve it on, as a production relay does.
        config.quic = Some(QuicConfig::new((
            ip,
            iroh_relay::defaults::DEFAULT_RELAY_QUIC_PORT,
        )));
        let server = Server::spawn(config).await?;
        let https = server.https_addr().context("no HTTPS address")?;
        let quic = server.quic_addr().context("no QUIC address")?;
        println!("{{\"https\":\"https://{https}\",\"quic\":{}}}", quic.port());
        // Serves until the test closes this process's input.
        tokio::task::spawn_blocking(|| {
            let mut sink = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut sink);
        })
        .await?;
        server.shutdown().await?;
        anyhow::Ok(())
    })
}
