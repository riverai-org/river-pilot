//! API keys captured during onboarding/provider setup.
//!
//! The config file already has a non-secret credential handle, `session:<account>`.
//! API-key onboarding uses that existing handle and keeps the key itself in the
//! operating system's secret store on macOS, or in a private 0600 file on other
//! development platforms until their native secret-store integration is added.
// Its one change of the disk, the fallback store's directory, is built off
// macOS only, where the keychain holds the keys instead.
#![cfg_attr(
    not(target_os = "macos"),
    expect(
        clippy::disallowed_methods,
        reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
    )
)]

#[cfg(all(unix, not(target_os = "macos")))]
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;
use std::{
    collections::BTreeSet,
    future::Future,
    io::{ErrorKind, Read as _},
    path::Path,
    pin::Pin,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use river_pilot_harness::{SessionAuth, SessionCredentials};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::{
    provider::Provider,
    providers::{Account, Accounts},
};

const PREFIX: &str = "key";
const SHARE_PREFIX: &str = "share";
const SESSION_PREFIX: &str = "session";
#[cfg(target_os = "macos")]
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
#[cfg(not(target_os = "macos"))]
const LABEL: &str = "River Pilot model provider API key";

/// Keychain service name for provider API keys on macOS.
///
/// The default open-source installation uses `"ai.river.pilot.provider-key"`;
/// distinct flavors use their own base service, and renamed side-by-side
/// instances namespace the service by their instance ID.
pub fn keychain_service(instance_id: Option<&str>) -> String {
    crate::flavor::current().keychain_service_for(instance_id)
}

fn prefixed_account_for(prefix: &str, config_path: &Path, id: &str) -> String {
    let profile = config_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .to_string_lossy();
    let hash = Sha256::digest(profile.as_bytes());
    let digest = hex::encode(&hash[..4]);
    let room = 64usize.saturating_sub(prefix.len() + 1 + digest.len() + 1);
    let trimmed = id.chars().take(room).collect::<String>();
    format!("{prefix}-{digest}-{trimmed}")
}

/// The deterministic `session:<account>` handle for a provider id in this
/// profile. It is valid under `provider::valid_id` and changes with the config
/// directory, so rehearsal profiles do not share API-key handles.
pub fn account_for(config_path: &Path, provider_id: &str) -> String {
    prefixed_account_for(PREFIX, config_path, provider_id)
}

/// Deterministic profile-scoped secret slot for a BYO share provider
/// (`share-{hash}-{id}`), strictly disjoint from model provider `key-{hash}-*` slots.
pub(crate) fn share_account_for(config_path: &Path, provider_id: &str) -> String {
    prefixed_account_for(SHARE_PREFIX, config_path, provider_id)
}

/// The secret that holds the key a profile's sign-ins are saved with
/// (`crate::saved_session`), apart from the `key-` and `share-` ones.
pub(crate) fn session_account_for(config_path: &Path) -> String {
    prefixed_account_for(SESSION_PREFIX, config_path, "key")
}

/// Whether `account` is one `session_account_for` gives, in any profile:
/// a settings folder may be reached by another path than when it was saved.
pub(crate) fn is_session_account(account: &str) -> bool {
    account
        .strip_prefix(SESSION_PREFIX)
        .and_then(|rest| rest.strip_prefix('-')?.strip_suffix("-key"))
        .is_some_and(|profile| {
            profile.len() == 8
                && profile
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Where a profile keeps its API keys: [`SystemSecrets`], the operating
/// system's store, or in tests one that holds them in memory.
pub trait Secrets: Send + Sync {
    /// Saves `key` for `account`, replacing any key it had.
    fn save(&self, account: &str, key: &str) -> Result<()>;
    /// The key saved for `account`.
    fn read(&self, account: &str) -> Result<String>;
    /// Reads `account`, returning `Ok(None)` only when absent and failing closed
    /// on store errors. The default fails closed by delegating to [`Self::read`];
    /// concrete stores override it to map genuine not-found to `Ok(None)`.
    fn read_optional(&self, account: &str) -> Result<Option<String>> {
        self.read(account).map(Some)
    }
    /// Deletes any key saved for `account`; a missing entry is not an error.
    fn delete(&self, account: &str) -> Result<()>;
}

/// Stores `key` for `provider_id` in `secrets` and returns the
/// `session:<account>` handle that should be written to the config file.
pub fn store(
    secrets: &dyn Secrets,
    config_path: &Path,
    provider_id: &str,
    key: &str,
) -> Result<String> {
    let key = key.trim();
    if key.is_empty() {
        bail!("Paste the API key before continuing");
    }
    let account = account_for(config_path, provider_id);
    secrets
        .save(&account, key)
        .context("Save the API key in this profile's secret store")?;
    Ok(format!("session:{account}"))
}

/// Registers key-backed session accounts for providers that use an onboarding
/// account. Other `session:` providers keep using their OAuth sign-in drivers.
pub struct ApiKeys {
    accounts: Accounts,
    secrets: Arc<dyn Secrets>,
    registered: Mutex<BTreeSet<String>>,
}

impl ApiKeys {
    pub fn open(config_path: &Path, accounts: Accounts) -> Self {
        Self::with_secrets(accounts, Arc::new(SystemSecrets::for_config(config_path)))
    }

    /// `open`, reading the keys from `secrets`.
    pub fn with_secrets(accounts: Accounts, secrets: Arc<dyn Secrets>) -> Self {
        Self {
            accounts,
            secrets,
            registered: Mutex::new(BTreeSet::new()),
        }
    }

    pub(crate) fn secrets(&self) -> Arc<dyn Secrets> {
        self.secrets.clone()
    }

    pub(crate) fn registered(&self, account: &str) -> bool {
        self.registered.lock().contains(account)
    }

    /// Registers active key-backed session accounts and returns any previously
    /// registered accounts that were removed.
    pub fn configure(&self, config_path: &Path, providers: &[Provider]) -> Vec<String> {
        self.configure_using(config_path, providers, &self.secrets)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn configure_with_secrets(
        &self,
        config_path: &Path,
        providers: &[Provider],
        secrets: &Arc<dyn Secrets>,
    ) -> Vec<String> {
        self.configure_using(config_path, providers, secrets)
    }

    fn configure_using(
        &self,
        config_path: &Path,
        providers: &[Provider],
        secrets: &Arc<dyn Secrets>,
    ) -> Vec<String> {
        let wanted: BTreeSet<String> = providers
            .iter()
            .filter_map(|provider| provider.account().map(|account| (provider, account)))
            .filter(|(provider, account)| *account == account_for(config_path, &provider.id))
            .map(|(provider, account)| {
                self.accounts.register(
                    account,
                    Arc::new(ApiKeyAccount {
                        account: account.to_owned(),
                        label: format!("{} API key", provider.display_name()),
                        secrets: secrets.clone(),
                    }),
                );
                account.to_owned()
            })
            .collect();
        let mut registered = self.registered.lock();
        let removed: Vec<String> = registered.difference(&wanted).cloned().collect();
        for stale in &removed {
            self.accounts.unregister(stale);
        }
        *registered = wanted;
        removed
    }
}

struct ApiKeyAccount {
    account: String,
    label: String,
    secrets: Arc<dyn Secrets>,
}

impl Account for ApiKeyAccount {
    fn ready(&self) -> bool {
        self.secrets.read(&self.account).is_ok()
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn pins(&self) -> bool {
        true
    }

    // Pinned to the key stored now: a key the user replaces meanwhile is not
    // the one this request sends. The identity is a digest of the key, so the
    // key itself is compared nowhere else.
    fn pinned(self: Arc<Self>) -> Option<(Arc<dyn SessionAuth>, String)> {
        let key = self.secrets.read(&self.account).ok()?;
        let identity = key_identity(&key);
        Some((Arc::new(PinnedKey(key)), identity))
    }

    fn identity(&self) -> Option<String> {
        self.secrets
            .read(&self.account)
            .ok()
            .map(|key| key_identity(&key))
    }
}

/// A digest of an API key, to tell keys apart without keeping the key.
fn key_identity(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// An API key read once, for one request (`ApiKeyAccount::pinned`).
struct PinnedKey(String);

impl SessionAuth for PinnedKey {
    fn credentials<'a>(
        &'a self,
        _rejected: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionCredentials>> + Send + 'a>> {
        Box::pin(async move {
            Ok(SessionCredentials {
                access_token: self.0.clone(),
                headers: Vec::new(),
            })
        })
    }

    fn rejected(
        &self,
        _status: reqwest::StatusCode,
        _headers: &reqwest::header::HeaderMap,
    ) -> bool {
        false
    }
}

impl SessionAuth for ApiKeyAccount {
    fn credentials<'a>(
        &'a self,
        _rejected: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<SessionCredentials>> + Send + 'a>> {
        Box::pin(async move {
            Ok(SessionCredentials {
                access_token: self
                    .secrets
                    .read(&self.account)
                    .context("Read the API key from this profile's secret store")?,
                headers: Vec::new(),
            })
        })
    }

    fn rejected(
        &self,
        _status: reqwest::StatusCode,
        _headers: &reqwest::header::HeaderMap,
    ) -> bool {
        false
    }
}

/// The operating system's secret store: the login Keychain on macOS, a
/// private 0600 file per key beside the config elsewhere.
pub struct SystemSecrets {
    #[cfg(target_os = "macos")]
    service: String,
    #[cfg(not(target_os = "macos"))]
    fallback_dir: PathBuf,
}

impl SystemSecrets {
    pub fn for_config(config_path: &Path) -> Self {
        #[cfg(not(target_os = "macos"))]
        {
            let fallback_dir = config_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("api-keys");
            Self { fallback_dir }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = config_path;
            Self {
                service: keychain_service(crate::instance::current_id().as_deref()),
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn ensure_fallback_dir(&self) -> Result<()> {
        if let Some(parent) = self
            .fallback_dir
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs_err::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        {
            match std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&self.fallback_dir)
            {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "Create private API keys directory {}",
                            self.fallback_dir.display()
                        )
                    });
                }
            }
            let dir = open_real_dir_if_exists(&self.fallback_dir)?.with_context(|| {
                format!("Open API keys directory {}", self.fallback_dir.display())
            })?;
            let metadata = dir.metadata().with_context(|| {
                format!("Inspect API keys directory {}", self.fallback_dir.display())
            })?;
            if metadata.permissions().mode() & 0o777 != 0o700 {
                dir.set_permissions(std::fs::Permissions::from_mode(0o700))
                    .with_context(|| {
                        format!(
                            "Tighten permissions on API keys directory {}",
                            self.fallback_dir.display()
                        )
                    })?;
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
                .with_context(|| {
                    format!(
                        "Build DACL for private API keys directory {}",
                        self.fallback_dir.display()
                    )
                })?;
            security
                .create_dir_all(&self.fallback_dir)
                .with_context(|| {
                    format!(
                        "Create and protect private API keys directory {}",
                        self.fallback_dir.display()
                    )
                })?;
            Ok(())
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_real_dir_if_exists(path: &Path) -> Result<Option<std::fs::File>> {
    match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(path)
    {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error)
            if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
                || error.raw_os_error() == Some(rustix::io::Errno::NOTDIR.raw_os_error()) =>
        {
            bail!(
                "API keys directory must be a real directory, not a symlink or file: {}",
                path.display()
            );
        }
        Err(error) => {
            Err(error).with_context(|| format!("Open API keys directory {}", path.display()))
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn validate_account_filename(account: &str) -> Result<()> {
    if account.is_empty() || matches!(account, "." | "..") || account.contains(['/', '\\', '\0']) {
        bail!("Invalid API key account name: {account:?}");
    }
    Ok(())
}

impl Secrets for SystemSecrets {
    fn read(&self, account: &str) -> Result<String> {
        self.read_optional(account)?
            .context("No API key is saved for this provider")
    }

    #[cfg(target_os = "macos")]
    fn save(&self, account: &str, key: &str) -> Result<()> {
        security_framework::passwords::set_generic_password(
            &self.service,
            account,
            key.as_bytes(),
        )?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn read_optional(&self, account: &str) -> Result<Option<String>> {
        match security_framework::passwords::get_generic_password(&self.service, account) {
            Ok(bytes) => Ok(Some(
                String::from_utf8(bytes).context("API key in Keychain is not UTF-8")?,
            )),
            Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(target_os = "macos")]
    fn delete(&self, account: &str) -> Result<()> {
        match security_framework::passwords::delete_generic_password(&self.service, account) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn save(&self, account: &str, key: &str) -> Result<()> {
        validate_account_filename(account)?;
        self.ensure_fallback_dir()?;
        crate::private_file::write(&self.fallback_dir.join(account), key.as_bytes(), LABEL)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn read_optional(&self, account: &str) -> Result<Option<String>> {
        validate_account_filename(account)?;
        let Some(dir) = open_real_dir_if_exists(&self.fallback_dir)? else {
            return Ok(None);
        };
        let fd = match rustix::fs::openat(
            &dir,
            account,
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::CLOEXEC
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(rustix::io::Errno::LOOP) => {
                bail!("{LABEL} file must be a regular file with mode 0600");
            }
            Err(error) => {
                return Err(std::io::Error::from(error))
                    .with_context(|| format!("Inspect {LABEL}"));
            }
        };
        let mut file = std::fs::File::from(fd);
        let metadata = file
            .metadata()
            .with_context(|| format!("Inspect {LABEL}"))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
            bail!("{LABEL} file must be a regular file with mode 0600");
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .with_context(|| format!("Read {LABEL}"))?;
        Ok(Some(
            String::from_utf8(bytes).context("API key file is not UTF-8")?,
        ))
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn delete(&self, account: &str) -> Result<()> {
        validate_account_filename(account)?;
        let Some(dir) = open_real_dir_if_exists(&self.fallback_dir)? else {
            return Ok(());
        };
        match rustix::fs::unlinkat(&dir, account, rustix::fs::AtFlags::empty()) {
            Ok(()) => dir
                .sync_all()
                .with_context(|| format!("Sync {LABEL} directory")),
            Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(error) => {
                Err(std::io::Error::from(error)).with_context(|| format!("Remove {LABEL}"))
            }
        }
    }

    #[cfg(windows)]
    fn save(&self, account: &str, key: &str) -> Result<()> {
        validate_account_filename(account)?;
        self.ensure_fallback_dir()?;
        let entropy = dpapi_entropy(account);
        let protected =
            dpapi_protect(key.as_bytes(), &entropy).context("Encrypting API key with DPAPI")?;
        crate::private_file::write(&self.fallback_dir.join(account), &protected, LABEL)
    }

    #[cfg(windows)]
    fn read_optional(&self, account: &str) -> Result<Option<String>> {
        validate_account_filename(account)?;
        if !verify_fallback_dir_windows(&self.fallback_dir, true)? {
            return Ok(None);
        }
        let Some(ciphertext) = crate::private_file::read(&self.fallback_dir.join(account), LABEL)?
        else {
            return Ok(None);
        };
        let entropy = dpapi_entropy(account);
        let plaintext = dpapi_unprotect(&ciphertext, &entropy)
            .context("Decrypting API key with Windows DPAPI")?;
        Ok(Some(
            String::from_utf8(plaintext).context("API key file is not UTF-8")?,
        ))
    }

    #[cfg(windows)]
    fn delete(&self, account: &str) -> Result<()> {
        validate_account_filename(account)?;
        if !verify_fallback_dir_windows(&self.fallback_dir, true)? {
            return Ok(());
        }
        crate::private_file::remove(&self.fallback_dir.join(account), LABEL)
    }
}

#[cfg(windows)]
fn verify_fallback_dir_windows(dir: &Path, allow_missing: bool) -> Result<bool> {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if allow_missing && error.kind() == ErrorKind::NotFound => {
            return Ok(false);
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Inspecting API keys directory {}", dir.display()));
        }
    };
    let attrs = meta.file_attributes();
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        bail!(
            "API keys directory must be a real directory, not a symlink or junction: {}",
            dir.display()
        );
    }
    if (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        bail!(
            "API keys path must be a directory, not a regular file: {}",
            dir.display()
        );
    }
    let security = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
        .context("Building Windows DACL for API keys directory")?;
    security.create_dir_all(dir).with_context(|| {
        format!(
            "Verifying API keys directory ownership and permissions: {}",
            dir.display()
        )
    })?;
    Ok(true)
}

#[cfg(windows)]
struct DpapiBlobGuard {
    ptr: *mut u8,
    len: usize,
    scrub: bool,
}

#[cfg(windows)]
impl Drop for DpapiBlobGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            if self.scrub && self.len > 0 {
                // SAFETY: `self.ptr` points to `self.len` writable bytes allocated by DPAPI.
                let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };
                for byte in slice.iter_mut() {
                    // SAFETY: volatile zeroization prevents dead-store elimination.
                    unsafe { std::ptr::write_volatile(byte, 0) };
                }
            }
            // SAFETY: freeing the DPAPI-allocated output buffer once via `LocalFree`.
            unsafe {
                let _ = windows_sys::Win32::Foundation::LocalFree(self.ptr.cast());
            }
        }
    }
}

#[cfg(windows)]
fn dpapi_entropy(account: &str) -> Vec<u8> {
    let mut entropy = Vec::with_capacity(b"river-pilot:api-key:v1:".len() + account.len());
    entropy.extend_from_slice(b"river-pilot:api-key:v1:");
    entropy.extend_from_slice(account.as_bytes());
    entropy
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8], entropy: &[u8]) -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len()).map_err(std::io::Error::other)?,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(entropy.len()).map_err(std::io::Error::other)?,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: DPAPI encrypts `input` with the current Windows user's master key
    // and account-bound optional entropy; `DpapiBlobGuard` always calls `LocalFree`.
    let ok = unsafe {
        CryptProtectData(
            &raw const input,
            std::ptr::null(),
            &raw const entropy_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _guard = DpapiBlobGuard {
        ptr: output.pbData,
        len: output.cbData as usize,
        scrub: false,
    };
    let bytes = if output.cbData == 0 || output.pbData.is_null() {
        Vec::new()
    } else {
        // SAFETY: `output.pbData` is non-null and holds `output.cbData` valid bytes.
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() }
    };
    Ok(bytes)
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8], entropy: &[u8]) -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len()).map_err(std::io::Error::other)?,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(entropy.len()).map_err(std::io::Error::other)?,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: DPAPI decrypts `input` for the current Windows user with matching
    // optional entropy; `DpapiBlobGuard` always scrubs and calls `LocalFree`.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const input,
            std::ptr::null_mut(),
            &raw const entropy_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut output,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _guard = DpapiBlobGuard {
        ptr: output.pbData,
        len: output.cbData as usize,
        scrub: true,
    };
    let bytes = if output.cbData == 0 || output.pbData.is_null() {
        Vec::new()
    } else {
        // SAFETY: `output.pbData` is non-null and holds `output.cbData` valid bytes.
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() }
    };
    Ok(bytes)
}

/// Deletes every provider API key that could belong to `config_path` (and
/// optionally an un-canonicalized `alias_config_path` resolving to the same
/// settings directory) from `secrets`, for a full reset before settings are
/// removed. Unexpected errors are logged and skipped so a locked secret store
/// or single bad entry does not block resetting the rest.
pub(crate) fn clear_for_config(
    secrets: &dyn Secrets,
    config_path: &Path,
    alias_config_path: Option<&Path>,
) {
    for account in accounts_to_clear(config_path, alias_config_path) {
        if let Err(error) = secrets.delete(&account) {
            warn!(
                %account,
                error = %format!("{error:#}"),
                "deleting a provider API key for a full reset failed"
            );
        }
    }
    crate::share_byo::reset_secret_accounts(config_path, secrets);
    if let Some(alias) = alias_config_path {
        crate::share_byo::reset_secret_accounts(alias, secrets);
    }
}

fn accounts_to_clear(config_path: &Path, alias_config_path: Option<&Path>) -> BTreeSet<String> {
    let mut provider_ids = BTreeSet::new();
    let mut accounts = BTreeSet::from([session_account_for(config_path)]);
    accounts.extend(alias_config_path.map(session_account_for));

    for preset in crate::provider::presets() {
        for provider in &preset.providers {
            provider_ids.insert(provider.id.clone());
        }
    }

    if let Some(text) = read_config_for_reset(config_path) {
        match toml::from_str::<toml::Value>(&text) {
            Ok(value) => {
                let key_prefix = format!("{PREFIX}-");
                if let Some(providers) = value.get("providers").and_then(toml::Value::as_array) {
                    for provider in providers {
                        if let Some(id) = provider.get("id").and_then(toml::Value::as_str)
                            && crate::provider::valid_id(id)
                        {
                            provider_ids.insert(id.to_owned());
                        }
                        if let Some(account) = provider
                            .get("credential")
                            .and_then(toml::Value::as_str)
                            .and_then(|cred| cred.strip_prefix("session:"))
                            && account.starts_with(&key_prefix)
                            && crate::provider::valid_id(account)
                        {
                            accounts.insert(account.to_owned());
                        }
                    }
                }
            }
            Err(error) => {
                warn!(
                    path = %config_path.display(),
                    error = %format!("{error:#}"),
                    "reading config.toml for provider API key cleanup during full reset failed"
                );
            }
        }
    }

    for id in &provider_ids {
        accounts.insert(account_for(config_path, id));
        if let Some(alias) = alias_config_path {
            accounts.insert(account_for(alias, id));
        }
    }

    accounts
}

pub(crate) fn read_config_for_reset(path: &Path) -> Option<String> {
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            Err(error) if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => {
                warn!(
                    path = %path.display(),
                    "skipping symlinked config.toml during full reset API key cleanup"
                );
                return None;
            }
            Err(error) => {
                warn!(
                    path = %path.display(),
                    error = %format!("{error:#}"),
                    "opening config.toml for full reset API key cleanup failed"
                );
                return None;
            }
        }
    };
    #[cfg(windows)]
    let mut file = {
        match river_pilot_installer::ipc::open_disk_file_nofollow(path, true, false, false) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            Err(error) if river_pilot_installer::ipc::is_nofollow_refused(&error) => {
                warn!(
                    path = %path.display(),
                    "skipping symlinked or non-regular config.toml during full reset API key cleanup"
                );
                return None;
            }
            Err(error) => {
                warn!(
                    path = %path.display(),
                    error = %format!("{error:#}"),
                    "opening config.toml for full reset API key cleanup failed"
                );
                return None;
            }
        }
    };
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            warn!(
                path = %path.display(),
                error = %format!("{error:#}"),
                "inspecting config.toml for full reset API key cleanup failed"
            );
            return None;
        }
    };
    if !metadata.is_file() {
        return None;
    }
    let mut text = String::new();
    if let Err(error) = file.read_to_string(&mut text) {
        warn!(
            path = %path.display(),
            error = %format!("{error:#}"),
            "reading config.toml for full reset API key cleanup failed"
        );
        return None;
    }
    Some(text)
}

/// API keys held in memory, for tests that save one: the system store
/// would write to the real login Keychain on macOS.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemorySecrets(Mutex<std::collections::BTreeMap<String, String>>);

#[cfg(test)]
impl Secrets for MemorySecrets {
    fn save(&self, account: &str, key: &str) -> Result<()> {
        self.0.lock().insert(account.to_owned(), key.to_owned());
        Ok(())
    }

    fn read(&self, account: &str) -> Result<String> {
        self.read_optional(account)?
            .context("No API key is saved for this provider")
    }

    fn read_optional(&self, account: &str) -> Result<Option<String>> {
        Ok(self.0.lock().get(account).cloned())
    }

    fn delete(&self, account: &str) -> Result<()> {
        self.0.lock().remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(config: &Path, id: &str) -> Provider {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "api": "chat",
            "baseUrl": "https://api.example/v1",
            "credential": format!("session:{}", account_for(config, id)),
        }))
        .unwrap()
    }

    /// A saved key serves its provider's account, read back through the
    /// store it was saved in; a provider with no key saved is not ready.
    /// In memory, so it runs anywhere, an ssh session on a Mac included.
    #[tokio::test]
    async fn a_saved_key_serves_its_providers_account() {
        let config = Path::new("/profiles/a/config.toml");
        let secrets = Arc::new(MemorySecrets::default());
        let handle = store(&*secrets, config, "keyed", "  sk-typed-0123\n").unwrap();
        assert_eq!(handle, format!("session:{}", account_for(config, "keyed")));
        let error = store(&*secrets, config, "blank", "  ").unwrap_err();
        assert!(
            format!("{error:#}").contains("Paste the API key"),
            "{error:#}"
        );

        let accounts = Accounts::default();
        let keys = ApiKeys::with_secrets(accounts.clone(), secrets.clone());
        keys.configure(
            config,
            &[provider(config, "keyed"), provider(config, "unsaved")],
        );
        let keyed = accounts.get(&account_for(config, "keyed")).unwrap();
        assert!(keyed.ready());
        assert_eq!(keyed.label(), "keyed API key");
        let credentials = keyed.credentials(None).await.unwrap();
        assert_eq!(credentials.access_token, "sk-typed-0123", "saved trimmed");
        let unsaved = accounts.get(&account_for(config, "unsaved")).unwrap();
        assert!(!unsaved.ready());
        let error = unsaved.credentials(None).await.unwrap_err();
        assert!(format!("{error:#}").contains("secret store"), "{error:#}");

        // A provider dropped from the config takes its account with it.
        keys.configure(config, &[provider(config, "keyed")]);
        assert!(accounts.get(&account_for(config, "unsaved")).is_none());
    }

    /// The operating system's store itself: a private file off macOS, where
    /// it always runs, and on macOS the login Keychain, which only a session
    /// with it unlocked can use without a password prompt. There it runs
    /// only when asked for, from Terminal in a logged-in GUI session:
    /// `cargo test -p river-pilot-core --lib -- --ignored
    /// api_keys::tests::the_system_store_keeps_a_saved_key`.
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "needs an unlockable login Keychain (GUI session)"
    )]
    fn the_system_store_keeps_a_saved_key() {
        // A locked Keychain then fails the test rather than ask for its
        // password.
        #[cfg(target_os = "macos")]
        let _no_prompt =
            security_framework::os::macos::keychain::SecKeychain::disable_user_interaction()
                .expect("turning off Keychain prompts");
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let id = format!("test-{}", uuid::Uuid::new_v4().simple());
        let secrets = SystemSecrets::for_config(&config);
        let handle = store(&secrets, &config, &id, " sk-system-0123 ").unwrap_or_else(|error| {
            panic!(
                "{error:#}\nOn macOS, run this test from a GUI session with the login Keychain unlocked."
            )
        });
        let account = handle.strip_prefix("session:").unwrap().to_owned();
        // Elsewhere the key file goes with the test's directory.
        #[cfg(target_os = "macos")]
        let _forget = Forget {
            service: secrets.service.clone(),
            account: account.clone(),
        };
        assert_eq!(secrets.read(&account).unwrap(), "sk-system-0123");
        secrets.save(&account, "sk-system-4567").unwrap();
        assert_eq!(
            secrets.read(&account).unwrap(),
            "sk-system-4567",
            "a new key replaces the one saved"
        );
        let other = account_for(&config, &format!("{id}-other"));
        assert!(secrets.read(&other).is_err(), "no key saved for it");
        secrets.delete(&other).unwrap();
        secrets.delete(&account).unwrap();
        assert!(secrets.read(&account).is_err(), "deleted key is gone");
        secrets.delete(&account).unwrap();
    }

    /// Deletes the test's Keychain item, however the test ends.
    #[cfg(target_os = "macos")]
    struct Forget {
        service: String,
        account: String,
    }

    #[cfg(target_os = "macos")]
    impl Drop for Forget {
        fn drop(&mut self) {
            let _ = security_framework::passwords::delete_generic_password(
                &self.service,
                &self.account,
            );
        }
    }

    #[test]
    fn keychain_service_is_unchanged_for_default_and_isolated_for_renamed_instances() {
        assert_eq!(keychain_service(None), "ai.river.pilot.provider-key");
        assert_eq!(keychain_service(Some("")), "ai.river.pilot.provider-key");
        let a = crate::instance::derive_id("River Pilot 1");
        let b = crate::instance::derive_id("River-Pilot-1");
        let svc_a = keychain_service(Some(&a));
        let svc_b = keychain_service(Some(&b));
        assert_eq!(svc_a, format!("ai.river.pilot.provider-key.{a}"));
        assert_ne!(svc_a, "ai.river.pilot.provider-key");
        assert_ne!(svc_a, svc_b);
    }

    #[test]
    fn account_is_valid_and_profile_scoped() {
        let first = account_for(Path::new("/tmp/a/config.toml"), "openai");
        let second = account_for(Path::new("/tmp/b/config.toml"), "openai");
        assert_ne!(first, second);
        assert!(crate::provider::valid_id(&first));
        assert!(crate::provider::valid_id(&account_for(
            Path::new("/tmp/a/config.toml"),
            "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijkl"
        )));
    }

    /// A key pinned for one Tab suggestion stays the key it was pinned to
    /// when the user replaces it, and the account's identity, a digest that
    /// holds no key, tells the replaced key apart.
    #[tokio::test]
    async fn a_pinned_key_keeps_the_key_it_was_pinned_to() {
        let config = Path::new("/profiles/a/config.toml");
        let secrets = Arc::new(MemorySecrets::default());
        store(&*secrets, config, "keyed", "first-key").unwrap();
        let accounts = Accounts::default();
        let keys = ApiKeys::with_secrets(accounts.clone(), secrets.clone());
        keys.configure(config, &[provider(config, "keyed")]);
        let account = accounts.get(&account_for(config, "keyed")).unwrap();
        assert!(account.pins());
        let (pinned, identity) = account.clone().pinned().unwrap();
        assert_eq!(account.identity().as_deref(), Some(identity.as_str()));
        assert!(!identity.contains("first-key"), "{identity}");
        store(&*secrets, config, "keyed", "second-key").unwrap();
        assert_eq!(
            pinned.credentials(None).await.unwrap().access_token,
            "first-key"
        );
        assert_ne!(account.identity(), Some(identity));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn fallback_dir_is_created_and_tightened_to_0700_without_following_symlinks() {
        use std::os::unix::fs::symlink;

        // Fresh directory is created with mode 0700.
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let fallback_dir = dir.path().join("api-keys");
        let secrets = SystemSecrets::for_config(&config);
        let handle = store(&secrets, &config, "openai", "sk-fresh-1234").unwrap();
        let account = handle.strip_prefix("session:").unwrap();
        let mode = fs_err::symlink_metadata(&fallback_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "api-keys dir mode was {mode:o}");

        // Existing directory with looser permissions (0755) remains readable
        // before the next save tightens it to 0700.
        fs_err::set_permissions(&fallback_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(secrets.read(account).unwrap(), "sk-fresh-1234");
        secrets.save(account, "sk-updated-5678").unwrap();
        let tightened = fs_err::symlink_metadata(&fallback_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(tightened, 0o700, "loosened dir was not tightened");
        assert_eq!(secrets.read(account).unwrap(), "sk-updated-5678");

        // Deleting removes the key and ignores missing keys.
        secrets.delete(account).unwrap();
        assert!(secrets.read(account).is_err());
        secrets.delete(account).unwrap();

        // A symlink at fallback_dir must be refused for read, save, and delete
        // without touching the symlink target's permissions or contents.
        let outside = tempfile::tempdir().unwrap();
        fs_err::set_permissions(outside.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let outside_file = outside.path().join(account);
        fs_err::write(&outside_file, "keep-me").unwrap();
        fs_err::set_permissions(&outside_file, std::fs::Permissions::from_mode(0o600)).unwrap();

        let linked_profile = tempfile::tempdir().unwrap();
        let linked_config = linked_profile.path().join("config.toml");
        symlink(outside.path(), linked_profile.path().join("api-keys")).unwrap();
        let linked_secrets = SystemSecrets::for_config(&linked_config);

        assert!(linked_secrets.read(account).is_err());
        assert!(linked_secrets.save(account, "sk-nope").is_err());
        assert!(linked_secrets.delete(account).is_err());
        assert_eq!(
            fs_err::symlink_metadata(outside.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755,
            "symlink target permissions must stay untouched"
        );
        assert_eq!(
            fs_err::read_to_string(&outside_file).unwrap(),
            "keep-me",
            "symlink target file must stay untouched"
        );
    }

    #[test]
    fn clear_for_config_removes_preset_and_configured_keys_and_tolerates_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let other_config = Path::new("/other/profile/config.toml");
        let alias_config = Path::new("/symlinked/profile/config.toml");
        let alias_custom = account_for(alias_config, "aliased-provider");
        fs_err::write(
            &config,
            format!(
                "[[providers]]\nid = \"custom-one\"\napi = \"chat\"\nbaseUrl = \"https://api.example/v1\"\ncredential = \"session:{}\"\n\n\
                 [[providers]]\nid = \"aliased-provider\"\napi = \"chat\"\nbaseUrl = \"https://api.example/v1\"\ncredential = \"session:{alias_custom}\"\n",
                account_for(&config, "custom-one"),
            ),
        )
        .unwrap();

        struct FlakySecrets {
            inner: MemorySecrets,
            fail_account: String,
        }
        impl Secrets for FlakySecrets {
            fn save(&self, account: &str, key: &str) -> Result<()> {
                self.inner.save(account, key)
            }
            fn read(&self, account: &str) -> Result<String> {
                self.inner.read(account)
            }
            fn delete(&self, account: &str) -> Result<()> {
                if account == self.fail_account {
                    bail!("simulated keychain lock");
                }
                self.inner.delete(account)
            }
        }

        let failing_account = account_for(&config, "anthropic");
        let secrets = FlakySecrets {
            inner: MemorySecrets::default(),
            fail_account: failing_account.clone(),
        };
        let preset_account = account_for(&config, "openai");
        let alias_preset_account = account_for(alias_config, "openai");
        let custom_account = account_for(&config, "custom-one");
        let other_account = account_for(other_config, "openai");
        secrets.save(&preset_account, "sk-openai").unwrap();
        secrets
            .save(&alias_preset_account, "sk-openai-alias")
            .unwrap();
        secrets.save(&failing_account, "sk-anthropic").unwrap();
        secrets.save(&custom_account, "sk-custom").unwrap();
        secrets.save(&alias_custom, "sk-alias").unwrap();
        secrets.save(&other_account, "sk-other").unwrap();

        clear_for_config(&secrets, &config, Some(alias_config));

        assert!(secrets.read(&preset_account).is_err(), "preset key cleared");
        assert!(
            secrets.read(&alias_preset_account).is_err(),
            "alias preset key cleared"
        );
        assert!(secrets.read(&custom_account).is_err(), "custom key cleared");
        assert!(
            secrets.read(&alias_custom).is_err(),
            "explicit session:key-... handle cleared"
        );
        assert_eq!(
            secrets.read(&failing_account).unwrap(),
            "sk-anthropic",
            "failed account remains, did not block clearing others"
        );
        assert_eq!(
            secrets.read(&other_account).unwrap(),
            "sk-other",
            "other profile key untouched"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_dpapi_secrets_encrypt_at_rest_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let secrets = SystemSecrets::for_config(&config);
        let account = account_for(&config, "openai");
        let secret_value = "sk-windows-dpapi-test-value-12345";

        secrets.save(&account, secret_value).unwrap();
        let stored_path = dir.path().join("api-keys").join(&account);
        let raw_on_disk = fs_err::read(&stored_path).unwrap();
        assert_ne!(
            raw_on_disk,
            secret_value.as_bytes(),
            "DPAPI ciphertext on disk must not match plaintext"
        );
        assert_eq!(secrets.read(&account).unwrap(), secret_value);

        // Wrong-account entropy MUST fail to decrypt ciphertext copied to another account.
        let other_account = account_for(&config, "anthropic");
        crate::private_file::write(
            &dir.path().join("api-keys").join(&other_account),
            &raw_on_disk,
            LABEL,
        )
        .unwrap();
        assert!(
            secrets.read(&other_account).is_err(),
            "DPAPI account-bound entropy must reject cross-account ciphertext"
        );
        // Corrupted/empty ciphertext must fail cleanly.
        crate::private_file::write(
            &dir.path().join("api-keys").join(&other_account),
            b"not-valid-dpapi",
            LABEL,
        )
        .unwrap();
        assert!(secrets.read(&other_account).is_err());

        // Empty plaintext round-trips safely.
        secrets.save(&other_account, "").unwrap();
        assert_eq!(secrets.read(&other_account).unwrap(), "");
        secrets.delete(&other_account).unwrap();

        secrets.delete(&account).unwrap();
        assert!(secrets.read(&account).is_err());

        // Junction at `api-keys` must be refused on read, save, and delete without
        // touching the junction target.
        let outside = dir.path().join("outside");
        fs_err::create_dir_all(&outside).unwrap();
        let victim = outside.join(&account);
        fs_err::write(&victim, b"do-not-delete").unwrap();
        fs_err::remove_dir_all(dir.path().join("api-keys")).unwrap();
        let status = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(dir.path().join("api-keys"))
            .arg(&outside)
            .status()
            .expect("mklink /J");
        assert!(status.success(), "mklink /J failed");
        assert!(secrets.read(&account).is_err());
        assert!(secrets.save(&account, "x").is_err());
        assert!(secrets.delete(&account).is_err());
        assert_eq!(
            fs_err::read(&victim).unwrap(),
            b"do-not-delete",
            "delete through junction must not touch target"
        );
    }
}
