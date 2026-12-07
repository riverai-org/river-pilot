//! Select the process-wide Rustls crypto provider before any TLS config is built.
//!
//! The workspace standardizes on AWS-LC, but Ring is also linked through
//! dependencies held back deliberately (`webrtc`'s `dtls`, `hf-hub`'s `ureq`).
//! Rustls refuses to guess when both providers are compiled in and panics on the
//! first `ClientConfig::builder()`. Cargo only unifies features across the
//! crates in one build, so a binary built alone may link one provider and work
//! by luck; a workspace or Bazel build links both. Every binary that can open a
//! TLS connection calls [`install_default`] first thing in `main`.
//!
//! Every HTTP client starts from [`http_client`], which reads the system's
//! root certificates once per process rather than once per client.
#![cfg_attr(
    test,
    allow(
        clippy::disallowed_methods,
        reason = "tests start the programs they test directly"
    )
)]

/// Install AWS-LC as the process-wide provider. A lost race with another caller
/// is not an error: the first install wins and either provider is equivalent.
pub fn install_default() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// A reqwest client builder whose TLS trusts the system's roots, read once per
/// process. Every HTTP client River Pilot builds starts here.
///
/// reqwest's default verifier on Linux reads every root the system has each
/// time a client is built: the CA bundle and each file of the certificate
/// directory, hundreds of opens and a parse of every certificate, for each
/// client, and the connection check builds clients for each provider it
/// probes. Here they are read the first time and handed to each later client
/// with `tls_certs_only`, which verifies with the same WebPKI verifier over
/// the same roots. Where reqwest asks the operating system instead (macOS,
/// iOS, Windows, Android), there is nothing to share and the builder is
/// reqwest's own.
pub fn http_client() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    match system_roots() {
        Some(roots) => builder.tls_certs_only(roots),
        None => builder,
    }
}

/// The system's root certificates, read the first time they are asked for, for
/// a client builder [`http_client`] does not make (a blocking one). `None`
/// where the platform verifies with the operating system, or when no root
/// could be read: the builder then keeps reqwest's own verifier, which reports
/// the missing roots as it always has. A failed read is not kept, so a later
/// client reads again. Clients built at once (the connection check probes
/// every provider together) wait for the one read rather than each reading.
pub fn system_roots() -> Option<Vec<reqwest::Certificate>> {
    #[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
    {
        static ROOTS: std::sync::Mutex<Option<Vec<reqwest::Certificate>>> =
            std::sync::Mutex::new(None);
        let mut roots = ROOTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if roots.is_none() {
            let read = read_system_roots();
            if read.is_empty() {
                return None;
            }
            *roots = Some(read);
        }
        roots.clone()
    }
    #[cfg(not(all(unix, not(target_os = "android"), not(target_vendor = "apple"))))]
    {
        None
    }
}

/// The roots reqwest's platform verifier would load: the same files
/// (`SSL_CERT_FILE` and `SSL_CERT_DIR` included), keeping only those it
/// accepts, as it ignores the others.
#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
fn read_system_roots() -> Vec<reqwest::Certificate> {
    rustls_native_certs::load_native_certs()
        .certs
        .into_iter()
        .filter(|der| rustls::RootCertStore::empty().add(der.clone()).is_ok())
        .filter_map(|der| reqwest::Certificate::from_der(&der).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn installed_provider_supports_client_config_construction() {
        super::install_default();
        super::install_default();

        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
        drop(rustls::ClientConfig::builder());
    }
}
