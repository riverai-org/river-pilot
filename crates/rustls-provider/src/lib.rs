//! Select the process-wide Rustls crypto provider before any TLS config is built.
//!
//! The workspace standardizes on AWS-LC, but Ring is also linked through
//! dependencies held back deliberately (`webrtc`'s `dtls`, `hf-hub`'s `ureq`).
//! Rustls refuses to guess when both providers are compiled in and panics on the
//! first `ClientConfig::builder()`. Cargo only unifies features across the
//! crates in one build, so a binary built alone may link one provider and work
//! by luck; a workspace or Bazel build links both. Every binary that can open a
//! TLS connection calls [`install_default`] first thing in `main`.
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
