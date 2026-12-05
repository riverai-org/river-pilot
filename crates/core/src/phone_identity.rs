//! The TLS identity phones pin: a P-256 key this daemon makes the first
//! time phones may connect, kept in its data directory as a private file
//! (mode 0600, `crate::private_file`), and a self-signed certificate for
//! it, made again from the key each time the daemon starts.
//!
//! A phone pins the SHA-256 of the key's SubjectPublicKeyInfo, not the
//! certificate, so a new certificate for the same key keeps every pairing.
//! Removing the key ([`reset`]) gives the next start a new one, which no
//! paired phone accepts until it pairs again.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use aws_lc_rs::digest;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{Datelike, Utc};
use rcgen::{
    CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair,
    PKCS_ECDSA_P256_SHA256, PublicKeyData,
};

/// Names the key file in errors, never its contents.
const LABEL: &str = "River Pilot phone TLS key";

/// How long each certificate is valid: the most Apple's platforms accept
/// for a server certificate a system trust store anchors. Phones check the
/// pin rather than dates; the daemon makes a new one on every start.
const VALID_DAYS: i64 = 825;

pub struct Identity {
    /// PKCS #8 DER.
    key: Vec<u8>,
    /// DER.
    certificate: Vec<u8>,
    /// SHA-256 of the key's SubjectPublicKeyInfo DER.
    pin: [u8; 32],
}

impl Identity {
    /// The identity kept under `root`, made on first use.
    pub fn load_or_create(root: &Path) -> Result<Self> {
        let path = file(root);
        let key = match crate::private_file::read(&path, LABEL)? {
            Some(der) => KeyPair::try_from(der.as_slice())
                .with_context(|| format!("reading {}", path.display()))?,
            None => {
                let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
                    .context("making the phone TLS key")?;
                crate::private_file::write(&path, &key.serialize_der(), LABEL)?;
                key
            }
        };
        if let Err(error) = crate::iroh_key::exclude_from_backups(&path) {
            tracing::warn!(
                error = %format!("{error:#}"),
                "could not exclude the phone TLS key from backups"
            );
        }
        anyhow::ensure!(
            key.algorithm() == &PKCS_ECDSA_P256_SHA256,
            "{} is not a P-256 key; remove it to make a new one",
            path.display()
        );
        let mut pin = [0; 32];
        pin.copy_from_slice(
            digest::digest(&digest::SHA256, &key.subject_public_key_info()).as_ref(),
        );
        Ok(Self {
            certificate: certificate(&key)?,
            key: key.serialize_der(),
            pin,
        })
    }

    /// SHA-256 of the key's SubjectPublicKeyInfo: what a phone pins.
    pub fn pin(&self) -> &[u8; 32] {
        &self.pin
    }

    /// The pin as a pairing link carries it, base64url.
    pub fn pin_text(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.pin)
    }

    /// The certificate, DER.
    pub fn certificate(&self) -> &[u8] {
        &self.certificate
    }

    /// The private key, PKCS #8 DER.
    pub fn key(&self) -> &[u8] {
        &self.key
    }
}

/// Removes the key, so the next [`Identity::load_or_create`] makes another.
/// Every paired phone must pair again.
pub fn reset(root: &Path) -> Result<()> {
    match fs_err::remove_file(file(root)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("removing the phone TLS key"),
    }
}

fn file(root: &Path) -> PathBuf {
    root.join("phone-tls-key.der")
}

fn certificate(key: &KeyPair) -> Result<Vec<u8>> {
    // The name is for the record only: phones check the pin, not names.
    let mut params = CertificateParams::new(vec!["river-pilot.invalid".to_owned()])
        .context("describing the phone TLS certificate")?;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "River Pilot");
    params.distinguished_name = name;
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let day = |offset: i64| {
        let date = (Utc::now() + chrono::Duration::days(offset)).date_naive();
        rcgen::date_time_ymd(date.year(), date.month() as u8, date.day() as u8)
    };
    params.not_before = day(-1);
    params.not_after = day(VALID_DAYS - 1);
    Ok(params
        .self_signed(key)
        .context("signing the phone TLS certificate")?
        .der()
        .to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_or_create_makes_private_key_and_excludes_from_backups() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path()).unwrap();
        let key_path = file(dir.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs_err::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        #[cfg(not(unix))]
        assert!(key_path.is_file());
        #[cfg(target_os = "macos")]
        {
            let mut buf = vec![0u8; 128];
            let n = rustix::fs::getxattr(&key_path, crate::iroh_key::BACKUP_EXCLUSION, &mut buf)
                .unwrap();
            assert_eq!(&buf[..n], crate::iroh_key::backup_exclusion_value());
        }
        let second = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(first.pin(), second.pin());
    }
}
