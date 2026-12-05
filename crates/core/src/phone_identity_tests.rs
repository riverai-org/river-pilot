use std::os::unix::fs::PermissionsExt;

use anyhow::Result;
use aws_lc_rs::digest;
use rcgen::PublicKeyData;

use crate::phone_identity::{Identity, reset};

#[test]
fn the_key_is_made_once_kept_private_and_pinned_by_its_public_half() -> Result<()> {
    let root = tempfile::tempdir()?;
    let first = Identity::load_or_create(root.path())?;
    let file = root.path().join("phone-tls-key.der");
    assert_eq!(
        fs_err::metadata(&file)?.permissions().mode() & 0o777,
        0o600,
        "only this user reads the key"
    );

    let again = Identity::load_or_create(root.path())?;
    assert_eq!(again.pin(), first.pin(), "a restart keeps every pairing");
    assert_eq!(again.key(), first.key());
    assert_eq!(first.pin_text().len(), 43, "base64url of 32 bytes");

    let key = rcgen::KeyPair::try_from(first.key())?;
    assert_eq!(
        digest::digest(&digest::SHA256, &key.subject_public_key_info()).as_ref(),
        first.pin(),
    );
    let spki = key.subject_public_key_info();
    assert!(
        first
            .certificate()
            .windows(spki.len())
            .any(|window| window == spki.as_slice()),
        "the certificate carries the pinned key"
    );
    Ok(())
}

#[test]
fn a_reset_makes_a_new_key_no_paired_phone_accepts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let first = Identity::load_or_create(root.path())?;
    reset(root.path())?;
    reset(root.path())?;
    let second = Identity::load_or_create(root.path())?;
    assert_ne!(second.pin(), first.pin());
    Ok(())
}

#[test]
fn a_key_another_user_can_read_is_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    Identity::load_or_create(root.path())?;
    let file = root.path().join("phone-tls-key.der");
    fs_err::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
    let Err(error) = Identity::load_or_create(root.path()) else {
        anyhow::bail!("a readable key was used");
    };
    assert!(format!("{error:#}").contains("mode 0600"), "{error:#}");
    Ok(())
}
