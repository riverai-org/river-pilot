//! Reads the file a sign-in's session is saved in, in either of two forms:
//! the session as it is, or encrypted with a key kept where this profile's
//! API keys are (`crate::api_keys::SystemSecrets`), so the file alone signs
//! nobody in.
//!
//! This version saves only the first form. It reads the second so that
//! someone who comes back to it from a version that saves it stays signed in;
//! the next save here writes the first form again.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, anyhow, ensure};
use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::api_keys::Secrets;

/// The encrypted form. A saved session has no `sealed`.
#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
struct Sealed {
    /// The version of this form.
    sealed: u32,
    /// The secret that holds the key (`api_keys::session_account_for`).
    #[serde(default)]
    key: String,
    /// The nonce, then the session encrypted with AES-256-GCM and bound to
    /// the file's name.
    #[serde(default)]
    data: String,
}

const VERSION: u32 = 1;

/// The session saved at `path`, decrypted if need be, or `None` when there is
/// none. Errors never quote the file.
pub(crate) fn read(path: &Path, label: &str) -> Result<Option<Vec<u8>>> {
    let Some(bytes) = crate::private_file::read(path, label)? else {
        return Ok(None);
    };
    match serde_json::from_slice::<Sealed>(&bytes) {
        Ok(sealed) => open(&sealed, path)
            .map(Some)
            .with_context(|| format!("Decrypt {label}")),
        Err(_) => Ok(Some(bytes)),
    }
}

fn open(sealed: &Sealed, path: &Path) -> Result<Vec<u8>> {
    ensure!(sealed.sealed == VERSION, "Saved by a later version");
    ensure!(
        crate::api_keys::is_session_account(&sealed.key),
        "The file names no session key"
    );
    let key = secrets(path)
        .read_optional(&sealed.key)
        .context("Read the session key")?
        .map(Zeroizing::new)
        .context("The session key is not on this computer")?;
    let key = STANDARD
        .decode(key.as_str())
        .ok()
        .map(Zeroizing::new)
        .and_then(|key| RandomizedNonceKey::new(&AES_256_GCM, &key).ok())
        .context("The session key is damaged")?;
    let mut data = STANDARD
        .decode(&sealed.data)
        .map_err(|_| anyhow!("The file is damaged"))?;
    ensure!(data.len() > NONCE_LEN, "The file is damaged");
    let mut text = data.split_off(NONCE_LEN);
    let nonce =
        Nonce::try_assume_unique_for_key(&data).map_err(|_| anyhow!("The file is damaged"))?;
    let length = key
        .open_in_place(nonce, bound_to(path), &mut text)
        .map_err(|_| anyhow!("The key does not open the file"))?
        .len();
    text.truncate(length);
    Ok(text)
}

fn bound_to(path: &Path) -> Aad<Vec<u8>> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Aad::from(format!("river-pilot:session:v{VERSION}:{name}").into_bytes())
}

/// The store that holds the key of the session saved at `path`.
#[cfg_attr(
    not(test),
    expect(unused_variables, reason = "tests give each directory a store")
)]
fn secrets(path: &Path) -> Arc<dyn Secrets> {
    #[cfg(test)]
    {
        tests::secrets(path)
    }
    #[cfg(not(test))]
    {
        Arc::new(crate::api_keys::SystemSecrets::for_config(
            &crate::config::file(),
        ))
    }
}

#[cfg(test)]
#[path = "saved_session_tests.rs"]
pub(crate) mod tests;
