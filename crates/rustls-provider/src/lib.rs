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

/// A reqwest client builder whose TLS trusts the system's roots, read and
/// parsed once per process. Every standard HTTP client River Pilot builds
/// starts here.
///
/// reqwest's default verifier on Linux reads every root the system has each
/// time a client is built: the CA bundle and each file of the certificate
/// directory, hundreds of opens and a parse of every certificate, for each
/// client, and the connection check builds clients for each provider it
/// probes. Here they are read once, deduplicated by exact DER bytes, parsed
/// once into a shared `rustls::RootCertStore` / `rustls::ClientConfig`, and
/// handed to each client with `tls_backend_preconfigured` (with a fresh
/// per-client TLS resumption store, preserving WebPKI verification over the
/// exact same roots, TLS 1.2/1.3, SNI, ALPN `http/1.1`, proxies, redirects,
/// timeouts, and `https_only`).
///
/// Callers that need per-client TLS options must **not** start from
/// [`http_client`]: `reqwest`'s `tls_backend_preconfigured` silently ignores
/// builder TLS overrides (`min_tls_version`, `max_tls_version`,
/// `add_root_certificate`, `tls_certs_only`, `tls_certs_merge`,
/// `tls_crls_only`, `identity`, `tls_sni`, `tls_danger_accept_invalid_certs`,
/// `tls_danger_accept_invalid_hostnames`, `tls_sslkeylogfile`, `tls_info`,
/// and `http1_only`/`http2_prior_knowledge` ALPN overrides). Start from
/// `reqwest::Client::builder()` with [`system_roots`] instead (including for
/// blocking clients). Where reqwest asks the operating system instead (macOS,
/// iOS, Windows, Android), there is nothing to share and the builder is
/// reqwest's own.
pub fn http_client() -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    #[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
    {
        match cached_tls_config() {
            Some(tls) => builder.tls_backend_preconfigured(tls),
            None => builder,
        }
    }
    #[cfg(not(all(unix, not(target_os = "android"), not(target_vendor = "apple"))))]
    {
        builder
    }
}

/// The system's root certificates, read the first time they are asked for and
/// deduplicated by exact DER bytes, for a client builder [`http_client`] does
/// not make (a blocking one, or one with per-client TLS options). `None` where
/// the platform verifies with the operating system, or when no root could be
/// read: the builder then keeps reqwest's own verifier, which reports the
/// missing roots as it always has. A failed read is not kept, so a later
/// client reads again. Clients built at once (the connection check probes
/// every provider together) wait for the one read rather than each reading.
pub fn system_roots() -> Option<Vec<reqwest::Certificate>> {
    #[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
    {
        with_system_roots_cache(|cache| {
            cache
                .ders
                .iter()
                .filter_map(|der| reqwest::Certificate::from_der(der).ok())
                .collect()
        })
    }
    #[cfg(not(all(unix, not(target_os = "android"), not(target_vendor = "apple"))))]
    {
        None
    }
}

#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
struct SystemRootsCache {
    tls_config: rustls::ClientConfig,
    ders: Vec<rustls::pki_types::CertificateDer<'static>>,
}

#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
fn with_system_roots_cache<T>(f: impl FnOnce(&SystemRootsCache) -> T) -> Option<T> {
    static CACHE: std::sync::Mutex<Option<SystemRootsCache>> = std::sync::Mutex::new(None);
    let mut guard = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_none() {
        let (store, ders) = build_roots_from(rustls_native_certs::load_native_certs().certs);
        if store.is_empty() {
            return None;
        }
        let tls_config = build_client_config(store)?;
        *guard = Some(SystemRootsCache { tls_config, ders });
    }
    guard.as_ref().map(f)
}

#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
fn cached_tls_config() -> Option<rustls::ClientConfig> {
    with_system_roots_cache(|cache| {
        let mut tls = cache.tls_config.clone();
        // Keep TLS session resumption isolated per reqwest::Client while
        // sharing the underlying Arc<ServerCertVerifier> / RootCertStore.
        tls.resumption = rustls::client::Resumption::default();
        tls
    })
}

/// Deduplicates `certs` strictly by exact DER bytes and adds every valid root
/// once to a single `RootCertStore`, preserving the exact trust set reqwest's
/// platform verifier accepts (`SSL_CERT_FILE` and `SSL_CERT_DIR` included).
#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
fn build_roots_from(
    certs: Vec<rustls::pki_types::CertificateDer<'static>>,
) -> (
    rustls::RootCertStore,
    Vec<rustls::pki_types::CertificateDer<'static>>,
) {
    let mut store = rustls::RootCertStore::empty();
    let mut seen = std::collections::HashSet::with_capacity(certs.len());
    let mut valid = Vec::with_capacity(certs.len());
    for der in certs {
        if !seen.insert(der.clone()) {
            continue;
        }
        if store.add(der.clone()).is_ok() {
            valid.push(der);
        }
    }
    (store, valid)
}

/// Builds a `rustls::ClientConfig` matching reqwest's default rustls builder
/// (`ALL_VERSIONS` = TLS 1.2 + TLS 1.3, WebPKI verifier over `store`, SNI
/// enabled, ALPN `http/1.1`, no client auth).
#[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
fn build_client_config(store: rustls::RootCertStore) -> Option<rustls::ClientConfig> {
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider()));
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(rustls::ALL_VERSIONS)
        .ok()?
        .with_root_certificates(store)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Some(tls)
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

    #[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
    #[test]
    fn build_roots_from_deduplicates_exact_der_and_matches_legacy_trust_set() {
        use rustls::pki_types::CertificateDer;
        use std::collections::BTreeSet;

        let system_raw = rustls_native_certs::load_native_certs().certs;
        assert!(
            !system_raw.is_empty(),
            "expected system CA roots on Linux test host"
        );

        // Build a synthetic input with 3x duplicate copies of every real root
        // plus an unparseable DER entry so deduplication and invalid-cert
        // skipping are both exercised deterministically.
        let mut input = Vec::with_capacity(system_raw.len() * 3 + 1);
        input.extend(system_raw.iter().cloned());
        input.push(CertificateDer::from(vec![0x30, 0x00]));
        input.extend(system_raw.iter().cloned());
        input.extend(system_raw.iter().cloned());

        // Legacy algorithm: add each cert to an empty RootCertStore without dedup.
        let legacy_ders: Vec<Vec<u8>> = input
            .iter()
            .filter(|der| rustls::RootCertStore::empty().add((*der).clone()).is_ok())
            .map(|der| der.as_ref().to_vec())
            .collect();
        let legacy_set: BTreeSet<Vec<u8>> = legacy_ders.iter().cloned().collect();

        let (store, deduped) = super::build_roots_from(input);
        let new_set: BTreeSet<Vec<u8>> = deduped.iter().map(|der| der.as_ref().to_vec()).collect();

        // Exact DER trust set matches legacy byte-for-byte.
        assert_eq!(new_set, legacy_set);
        // No duplicate entries retained, and RootCertStore holds the exact count.
        assert_eq!(deduped.len(), legacy_set.len());
        assert_eq!(store.len(), legacy_set.len());
        assert!(
            legacy_ders.len() > deduped.len(),
            "test input must exercise duplicate elimination"
        );
    }

    #[cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]
    #[test]
    fn preconfigured_client_config_preserves_tls_defaults_and_builds_clients() {
        super::install_default();
        let tls1 = super::cached_tls_config().expect("expected cached ClientConfig on Linux");
        let tls2 = super::cached_tls_config().expect("expected second cached ClientConfig");

        assert!(tls1.enable_sni);
        assert_eq!(tls1.alpn_protocols, vec![b"http/1.1".to_vec()]);
        assert!(tls2.enable_sni);
        assert_eq!(tls2.alpn_protocols, vec![b"http/1.1".to_vec()]);

        // Both http_client() and custom builders using system_roots() build cleanly.
        let _c1 = super::http_client().build().expect("http_client builds");
        let roots = super::system_roots().expect("system_roots available");
        assert!(!roots.is_empty());
        let _c2 = reqwest::Client::builder()
            .tls_certs_only(roots)
            .build()
            .expect("custom tls_certs_only client builds");
    }
}
