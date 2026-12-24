//! The daemon's Iroh endpoint key: the Ed25519 secret behind the endpoint
//! id phones pin. Made the first time it is needed and kept in the data
//! directory as a private file (mode 0600, `crate::private_file`), excluded
//! from Time Machine on macOS. `crate::snapshot` copies only what it names,
//! so the key never travels in a snapshot archive: a restored host makes its
//! own.
//!
//! The key is 32 random bytes, any of which is a valid Ed25519 secret. Its
//! value is never logged or shown; [`EndpointKey`]'s `Debug` leaves it out.
//! A key file that is not exactly 32 bytes is refused rather than replaced,
//! since a new key would cut off every phone.
//!
//! Beside it, [`HOST_FILE`] names the host the key was made for
//! (`Store::host`, from `remote-control-host-id`). A Full reset mints a new
//! host id; one run by a build from before Iroh, which never knew the key,
//! leaves both files behind, and the record naming another host is how this
//! build tells (`crate::phones::forget_an_older_reset`). A key whose record
//! names another host is never used.

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use parking_lot::Mutex;
use zeroize::{Zeroize, Zeroizing};

/// Serializes in-process key and host-record operations so concurrent startup
/// callers (e.g. `phone_endpoint` and team directory registration) never race
/// `iroh.key` or `iroh.key.host`. A single leaf mutex avoids path-aliasing
/// pitfalls (symlinks, relative paths, `/tmp` vs `/private/tmp`) and holds no
/// other locks.
static KEY_LOCK: Mutex<()> = Mutex::new(());

/// Names the key in errors, never its value.
const LABEL: &str = "River Pilot connection key";

/// The key file's name in the data directory.
pub const FILE: &str = "iroh.key";

/// The file naming the host the key was made for, beside it.
pub const HOST_FILE: &str = "iroh.key.host";

/// Names the host record in errors.
const HOST_LABEL: &str = "River Pilot connection key's host";

/// The bytes in a key.
pub const KEY_BYTES: usize = 32;

/// The endpoint's secret key, as its 32 bytes, wiped from memory when it
/// drops.
pub struct EndpointKey([u8; KEY_BYTES]);

impl Drop for EndpointKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl EndpointKey {
    /// The secret's bytes, for building the endpoint.
    pub fn bytes(&self) -> &[u8; KEY_BYTES] {
        &self.0
    }
}

impl std::fmt::Debug for EndpointKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EndpointKey(<redacted>)")
    }
}

/// Where the key lives under `root`.
pub fn path(root: &Path) -> PathBuf {
    root.join(FILE)
}

/// The host the key under `root` was made for, as recorded beside it.
pub fn recorded_host(root: &Path) -> Result<Option<String>> {
    let _guard = KEY_LOCK.lock();
    recorded_host_unlocked(root)
}

fn recorded_host_unlocked(root: &Path) -> Result<Option<String>> {
    crate::private_file::read(&root.join(HOST_FILE), HOST_LABEL)?
        .map(|bytes| {
            String::from_utf8(bytes)
                .map(|host| host.trim().to_owned())
                .map_err(|_| anyhow::anyhow!("{HOST_FILE} is not text"))
        })
        .transpose()
}

/// Records `host` as the one the key under `root` is for.
pub fn record_host(root: &Path, host: &str) -> Result<()> {
    let _guard = KEY_LOCK.lock();
    crate::private_file::write(&root.join(HOST_FILE), host.as_bytes(), HOST_LABEL)
}

fn verify_recorded_host(root: &Path, recorded: &str, host: &str) -> Result<()> {
    ensure!(
        recorded == host,
        "{} was made for this computer before a Full reset, and could not be removed; Reset connection key makes a new one",
        path(root).display()
    );
    Ok(())
}

/// Publishes `host` to `root/iroh.key.host` without clobbering any existing
/// host record, then re-reads and checks that the on-disk record matches
/// `host`.
pub(crate) fn publish_and_verify_host_unlocked(root: &Path, host: &str) -> Result<()> {
    let host_path = root.join(HOST_FILE);
    crate::private_file::write_if_absent(&host_path, host.as_bytes(), HOST_LABEL)?;
    let recorded = recorded_host_unlocked(root)?
        .ok_or_else(|| anyhow::anyhow!("{} disappeared after creation", host_path.display()))?;
    verify_recorded_host(root, &recorded, host)
}

fn ensure_recorded_host_unlocked(root: &Path, host: &str) -> Result<()> {
    match recorded_host_unlocked(root)? {
        Some(recorded) => verify_recorded_host(root, &recorded, host),
        // A key from before the record: this host's, as nothing reset it
        // since this build first started. Use no-clobber creation so two
        // processes racing first startup never overwrite each other's record.
        None => publish_and_verify_host_unlocked(root, host),
    }
}

fn read_key_unlocked(key_path: &Path) -> Result<Option<EndpointKey>> {
    let Some(bytes) = crate::private_file::read(key_path, LABEL)?.map(Zeroizing::new) else {
        return Ok(None);
    };
    ensure!(
        bytes.len() == KEY_BYTES,
        "{} is not a {KEY_BYTES}-byte key; Reset connection key makes a new one",
        key_path.display()
    );
    let mut key = EndpointKey([0u8; KEY_BYTES]);
    key.0.copy_from_slice(&bytes);
    Ok(Some(key))
}

/// Publishes `candidate` to `root/iroh.key` without clobbering any existing
/// key file, then re-reads and validates whatever is actually on disk.
pub(crate) fn publish_and_read_key_unlocked(
    root: &Path,
    candidate: &[u8; KEY_BYTES],
) -> Result<EndpointKey> {
    let key_path = path(root);
    crate::private_file::write_if_absent(&key_path, candidate, LABEL)?;
    read_key_unlocked(&key_path)?
        .ok_or_else(|| anyhow::anyhow!("{} disappeared after creation", key_path.display()))
}

/// The key kept under `root` for `host`, made on first use. Each call also
/// makes sure the file is excluded from Time Machine; a file system that
/// will not take the exclusion leaves the key usable and logs why. A key
/// recorded for another host is refused: a Full reset by an older build ran
/// here, and the start that saw it could not remove what it left.
pub fn load_or_create(root: &Path, host: &str) -> Result<EndpointKey> {
    let _guard = KEY_LOCK.lock();
    ensure_recorded_host_unlocked(root, host)?;
    let key_path = path(root);
    let key = match read_key_unlocked(&key_path)? {
        Some(key) => key,
        None => {
            let mut candidate = Zeroizing::new([0u8; KEY_BYTES]);
            aws_lc_rs::rand::fill(&mut *candidate)
                .map_err(|_| anyhow::anyhow!("drawing a new {LABEL}"))?;
            publish_and_read_key_unlocked(root, &candidate)?
        }
    };
    if let Err(error) = exclude_from_backups(&key_path) {
        tracing::warn!(error = %format!("{error:#}"), "could not exclude the connection key from backups");
    }
    Ok(key)
}

/// Reads the existing key under `root` for `host`, without creating one if
/// absent. Returns `None` when no key file exists or when the recorded host
/// names another host (after an older Full reset).
pub fn load_existing(root: &Path, host: &str) -> Result<Option<EndpointKey>> {
    let _guard = KEY_LOCK.lock();
    if let Some(recorded) = recorded_host_unlocked(root)?
        && recorded != host
    {
        return Ok(None);
    }
    read_key_unlocked(&path(root))
}

/// Removes the key under `root` and its record, for Reset connection key:
/// the next [`load_or_create`] makes a new one, which no phone paired
/// before knows, and records this host for it. The record goes too, so a
/// key refused for another host's record is cleared by this reset.
pub fn reset(root: &Path) -> Result<()> {
    let _guard = KEY_LOCK.lock();
    remove_key_unlocked(root)?;
    crate::private_file::remove(&root.join(HOST_FILE), HOST_LABEL)
}

/// Removes the key under `root` and keeps its record: a start that finds a
/// Full reset by an older build removes the key first and writes the record
/// last, so one that stops part way is retried at the next start and the
/// key is refused meanwhile.
pub fn remove_key(root: &Path) -> Result<()> {
    let _guard = KEY_LOCK.lock();
    remove_key_unlocked(root)
}

fn remove_key_unlocked(root: &Path) -> Result<()> {
    crate::private_file::remove(&path(root), LABEL)
}

/// The value of the sticky Time Machine exclusion, as `tmutil addexclusion`
/// writes it: a binary property list holding the string
/// `com.apple.backupd`.
pub fn backup_exclusion_value() -> Vec<u8> {
    const OWNER: &[u8] = b"com.apple.backupd";
    let mut plist = b"bplist00".to_vec();
    let object = plist.len() as u8;
    // An ASCII string of 17 bytes: its length follows as a one-byte integer.
    plist.extend_from_slice(&[0x5f, 0x10, OWNER.len() as u8]);
    plist.extend_from_slice(OWNER);
    let offsets = plist.len() as u64;
    // The offset table: object 0 sits at `object`.
    plist.push(object);
    // The trailer: six unused bytes, one-byte offsets and object references,
    // one object, the top object 0, and where the offset table starts.
    plist.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 1]);
    plist.extend_from_slice(&1u64.to_be_bytes());
    plist.extend_from_slice(&0u64.to_be_bytes());
    plist.extend_from_slice(&offsets.to_be_bytes());
    plist
}

/// The extended attribute Time Machine reads its sticky exclusion from.
pub const BACKUP_EXCLUSION: &str = "com.apple.metadata:com_apple_backup_excludeItem";

#[cfg(target_os = "macos")]
pub(crate) fn exclude_from_backups(path: &Path) -> Result<()> {
    use anyhow::Context as _;
    rustix::fs::setxattr(
        path,
        BACKUP_EXCLUSION,
        &backup_exclusion_value(),
        rustix::fs::XattrFlags::empty(),
    )
    .with_context(|| format!("marking {} as excluded from Time Machine", path.display()))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn exclude_from_backups(_path: &Path) -> Result<()> {
    Ok(())
}
