//! Per-device agent consent, global agent-tool toggle, and same-machine local-daemon probe for
//! local simulators.
//!
//! Consent is stored in `<data_dir>/simulator-consent.json` ([`CONSENT_FILE`]), owned and written
//! solely by the daemon through `crate::private_file` (mode 0600, atomic rename, never following
//! symlinks) and serialized with an in-process mutex.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Daemon capability advertised when the connected `river-pilot-daemon` enforces `simulator-consent.json`
/// and answers `Request::SimulatorConsent` (and verifies `local_probe` on
/// `Request::SimulatorLifecycle`).
pub const CONSENT_CAPABILITY: &str = "simulator_consent";

/// Per-device agent consent and global agent-tool switch, in the daemon's data directory.
/// Kept when deleting local history; removed on a full reset.
pub const CONSENT_FILE: &str = "simulator-consent.json";

const LABEL: &str = "simulator consent";
const PROBE_LABEL: &str = "local simulator probe";

/// Directory shared across local processes on the same OS kernel (including macOS GUI apps,
/// `launchd`, Linux `systemd`, and `river-pilot .`), never NFS-mounted across SSH hosts.
fn probe_dir() -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from("/tmp")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir()
    }
}

fn valid_probe_uuid(part: &str) -> bool {
    part.len() == 36
        && uuid::Uuid::try_parse(part).is_ok()
        && part.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn parse_probe_token(token: &str) -> Option<(&str, &str)> {
    let (id, secret) = token.split_once(':')?;
    if valid_probe_uuid(id) && valid_probe_uuid(secret) && id != secret {
        Some((id, secret))
    } else {
        None
    }
}

/// Short-lived local-machine proof file created by the desktop window and verified by the
/// connected daemon inside `Request::SimulatorConsent` and `Request::SimulatorLifecycle`, proving
/// both processes run as the same user on the same machine regardless of `RIVER_PILOT_HUB_COMMAND` or
/// `RIVER_PILOT_CONFIG_DIR`.
///
/// The filename under `/tmp` carries only a random `<id>` UUID; the separate `<secret>` UUID lives
/// exclusively inside the mode-`0600` file body, so `readdir("/tmp")` by another local user never
/// exposes the verification secret.
pub struct LocalProbe {
    token: String,
    path: PathBuf,
}

impl LocalProbe {
    pub fn create() -> Result<Self> {
        Self::create_in(&probe_dir())
    }

    pub(crate) fn create_in(dir: &Path) -> Result<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        let mut secret = uuid::Uuid::new_v4().to_string();
        while secret == id {
            secret = uuid::Uuid::new_v4().to_string();
        }
        let token = format!("{id}:{secret}");
        let path = dir.join(format!("river-pilot-sim-local-{id}"));
        let mut opts = fs_err::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use fs_err::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&path)
            .with_context(|| format!("creating local simulator probe {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
                drop(file);
                let _ = crate::private_file::remove_ephemeral(&path, PROBE_LABEL);
                return Err(error).with_context(|| {
                    format!(
                        "setting mode 0600 on local simulator probe {}",
                        path.display()
                    )
                });
            }
        }
        if let Err(error) = file.write_all(secret.as_bytes()) {
            drop(file);
            let _ = crate::private_file::remove_ephemeral(&path, PROBE_LABEL);
            return Err(error)
                .with_context(|| format!("writing local simulator probe {}", path.display()));
        }
        Ok(Self { token, path })
    }

    /// Wire token (`"<id>:<secret>"`) sent to the daemon.
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for LocalProbe {
    fn drop(&mut self) {
        let _ = crate::private_file::remove_ephemeral(&self.path, PROBE_LABEL);
    }
}

/// Verifies that `token` (`"<id>:<secret>"`) names an existing non-symlink regular local probe
/// file `river-pilot-sim-local-<id>` owned by the current effective user with mode `0600` whose body is
/// exactly `<secret>`.
pub fn verify_local_probe(token: &str) -> bool {
    verify_local_probe_in(&probe_dir(), token)
}

pub(crate) fn verify_local_probe_in(dir: &Path, token: &str) -> bool {
    verify_local_probe_in_with_hook(dir, token, || {})
}

fn verify_local_probe_in_with_hook(dir: &Path, token: &str, after_stat: impl FnOnce()) -> bool {
    let Some((id, secret)) = parse_probe_token(token) else {
        return false;
    };
    let path = dir.join(format!("river-pilot-sim-local-{id}"));
    // Inspect without following links first so a FIFO at `path` is rejected before open.
    let Ok(link_meta) = fs_err::symlink_metadata(&path) else {
        return false;
    };
    if !probe_meta_ok(&link_meta, secret.len()) {
        return false;
    }
    after_stat();
    let mut opts = fs_err::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use fs_err::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let Ok(file) = opts.open(&path) else {
        return false;
    };
    verify_probe_fd(file, secret)
}

fn verify_probe_fd(file: fs_err::File, secret: &str) -> bool {
    // Re-verify on the open descriptor to close the metadata-to-open TOCTOU window.
    let Ok(open_meta) = file.metadata() else {
        return false;
    };
    if !probe_meta_ok(&open_meta, secret.len()) {
        return false;
    }
    let mut body = String::with_capacity(secret.len() + 1);
    file.take((secret.len() + 1) as u64)
        .read_to_string(&mut body)
        .is_ok()
        && body == secret
}

fn probe_meta_ok(meta: &std::fs::Metadata, expected_len: usize) -> bool {
    if !meta.file_type().is_file() || meta.len() != expected_len as u64 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != rustix::process::geteuid().as_raw() {
            return false;
        }
        if meta.permissions().mode() & 0o777 != 0o600 {
            return false;
        }
    }
    true
}

fn default_true() -> bool {
    true
}

/// Whether running simulators default to exclusive single-thread ownership or shared access.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IsolationMode {
    #[default]
    Isolated,
    Shared,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ConsentFile {
    /// Whether agents may use the `simulator` tool at all. When false, the Simulator pane stays
    /// interactive for the user while agent tool calls are refused.
    #[serde(default = "default_true")]
    agent_tools_enabled: bool,
    /// Simulator UDIDs the user has allowed agents to view and control.
    #[serde(default)]
    allowed_devices: BTreeSet<String>,
    /// Default thread-isolation policy across simulators on this host (`Isolated` by default).
    #[serde(default)]
    isolation_mode: IsolationMode,
    /// Simulator UDIDs explicitly shared across threads even when `isolation_mode` is `Isolated`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    shared_devices: BTreeSet<String>,
}

impl Default for ConsentFile {
    fn default() -> Self {
        Self {
            agent_tools_enabled: true,
            allowed_devices: BTreeSet::new(),
            isolation_mode: IsolationMode::Isolated,
            shared_devices: BTreeSet::new(),
        }
    }
}

impl ConsentFile {
    /// Fail-closed state used when an existing `simulator-consent.json` cannot be read or parsed.
    fn fail_closed() -> Self {
        Self {
            agent_tools_enabled: false,
            allowed_devices: BTreeSet::new(),
            isolation_mode: IsolationMode::Isolated,
            shared_devices: BTreeSet::new(),
        }
    }

    fn state_for(&self, canonical_udid: Option<&str>) -> ConsentState {
        let device_allowed = canonical_udid.is_some_and(|key| self.allowed_devices.contains(key));
        let device_shared_override =
            canonical_udid.is_some_and(|key| self.shared_devices.contains(key));
        let device_isolated =
            self.isolation_mode == IsolationMode::Isolated && !device_shared_override;
        ConsentState {
            agent_tools_enabled: self.agent_tools_enabled,
            device_allowed,
            isolation_mode: Some(self.isolation_mode),
            device_isolated,
            device_shared_override,
        }
    }
}

/// Snapshot of consent and thread-isolation state for one simulator device, returned to the
/// Simulator pane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConsentState {
    pub agent_tools_enabled: bool,
    pub device_allowed: bool,
    /// `Some(...)` when the connected daemon supports per-thread simulator isolation; `None` when
    /// deserialized from an older daemon that predates isolation controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation_mode: Option<IsolationMode>,
    #[serde(default = "default_true")]
    pub device_isolated: bool,
    #[serde(default)]
    pub device_shared_override: bool,
}

fn consent_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn consent_path(root: &Path) -> PathBuf {
    root.join(CONSENT_FILE)
}

/// Reads `simulator-consent.json`, returning `(state, corrupted)`. A missing file defaults to
/// `agent_tools_enabled: true` with no allowed devices; an unreadable or corrupt file fails closed.
fn read_file(root: &Path) -> (ConsentFile, bool) {
    let path = consent_path(root);
    match crate::private_file::read(&path, LABEL) {
        Ok(Some(bytes)) => match serde_json::from_slice::<ConsentFile>(&bytes) {
            Ok(state) => (state, false),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "the simulator consent record does not parse; denying agent simulator access"
                );
                (ConsentFile::fail_closed(), true)
            }
        },
        Ok(None) => (ConsentFile::default(), false),
        Err(error) => {
            tracing::warn!(
                error = format!("{error:#}"),
                "cannot read the simulator consent record; denying agent simulator access"
            );
            (ConsentFile::fail_closed(), true)
        }
    }
}

fn write_file(root: &Path, state: &ConsentFile) -> Result<()> {
    let path = consent_path(root);
    let body = serde_json::to_vec_pretty(state)?;
    crate::private_file::write(&path, &body, LABEL)
}

fn with_locked_read<T>(root: &Path, read: impl FnOnce(&ConsentFile) -> T) -> T {
    let _guard = consent_lock().lock();
    let (state, _) = read_file(root);
    read(&state)
}

fn with_locked_write<T>(root: &Path, update: impl FnOnce(&mut ConsentFile) -> T) -> Result<T> {
    let _guard = consent_lock().lock();
    let (mut state, corrupted) = read_file(root);
    let before = state.clone();
    let output = update(&mut state);
    if state != before || corrupted {
        write_file(root, &state)?;
    }
    Ok(output)
}

/// Whether agents are currently allowed to use the `simulator` tool on this host.
pub fn agent_tools_enabled(root: &Path) -> bool {
    with_locked_read(root, |state| state.agent_tools_enabled)
}

/// Enables or disables agent access to the `simulator` tool while keeping the pane interactive.
pub fn set_agent_tools_enabled(root: &Path, enabled: bool) -> Result<ConsentState> {
    let res = with_locked_write(root, |state| {
        state.agent_tools_enabled = enabled;
        state.state_for(None)
    })?;
    if !enabled {
        super::android::a11y::forget_all_devices();
    }
    Ok(res)
}

/// Whether the user has consented to agent control and screenshots on `udid`.
/// Invalid/selector IDs (such as `"booted"` or `"all"`) always return `false`.
pub fn is_device_allowed(root: &Path, udid: &str) -> bool {
    let Ok(key) = super::validate_device_id(udid) else {
        return false;
    };
    with_locked_read(root, |state| state.allowed_devices.contains(&key))
}

/// Returns both the global agent-tool switch, isolation mode, and per-device consent for `udid`.
pub fn consent_state(root: &Path, udid: &str) -> ConsentState {
    let key = super::validate_device_id(udid).ok();
    with_locked_read(root, |state| state.state_for(key.as_deref()))
}

/// Grants or revokes agent access for `udid`. Rejects non-concrete selectors (such as `"booted"`).
pub fn set_device_allowed(root: &Path, udid: &str, allowed: bool) -> Result<ConsentState> {
    let key = super::validate_device_id(udid).map_err(anyhow::Error::from)?;
    let res = with_locked_write(root, |state| {
        if allowed {
            state.allowed_devices.insert(key.clone());
        } else {
            state.allowed_devices.remove(&key);
        }
        state.state_for(Some(&key))
    })?;
    if !allowed && super::is_android(&key) {
        super::android::a11y::forget_device(&key);
    }
    Ok(res)
}

/// Current host-wide default simulator thread-isolation mode.
pub fn isolation_mode(root: &Path) -> IsolationMode {
    with_locked_read(root, |state| state.isolation_mode)
}

/// Updates the host-wide default simulator thread-isolation mode (`Isolated` or `Shared`),
/// returning the updated [`ConsentState`] for `udid` when supplied.
pub fn set_isolation_mode(
    root: &Path,
    mode: IsolationMode,
    udid: Option<&str>,
) -> Result<ConsentState> {
    let key = match udid {
        Some(raw) => Some(super::validate_device_id(raw).map_err(anyhow::Error::from)?),
        None => None,
    };
    with_locked_write(root, |state| {
        state.isolation_mode = mode;
        state.state_for(key.as_deref())
    })
}

/// Whether `udid` currently enforces exclusive per-thread simulator ownership.
pub fn is_device_isolated(root: &Path, udid: &str) -> bool {
    let Ok(key) = super::validate_device_id(udid) else {
        return true;
    };
    with_locked_read(root, |state| {
        state.isolation_mode == IsolationMode::Isolated && !state.shared_devices.contains(&key)
    })
}

/// Marks `udid` as explicitly shared across threads (`shared = true`) or restores it to follow the
/// host isolation mode (`shared = false`).
pub fn set_device_shared(root: &Path, udid: &str, shared: bool) -> Result<ConsentState> {
    let key = super::validate_device_id(udid).map_err(anyhow::Error::from)?;
    with_locked_write(root, |state| {
        if shared {
            state.shared_devices.insert(key.clone());
        } else {
            state.shared_devices.remove(&key);
        }
        state.state_for(Some(&key))
    })
}

/// Whether interactive simulator consent prompts should be enforced in this process.
/// Automated desktop tests bypass interactive consent unless `RIVER_PILOT_SIMULATOR_CONSENT_TEST` is set.
pub fn enforce_interactive_prompts() -> bool {
    !crate::agent::test_mode() || std::env::var_os("RIVER_PILOT_SIMULATOR_CONSENT_TEST").is_some()
}

/// Human-readable approval card text for first-time per-device consent.
pub fn device_consent_card(device_label: &str, udid: &str) -> String {
    format!(
        "Allow agents to control and screenshot {device_label} ({udid})?\n\
         This permission applies once per simulator device across sessions. \
         Screenshots are sent to your configured model provider, so avoid signing in to real accounts."
    )
}

/// Human-readable approval card text for `install`, `launch`, or `open_url`.
pub fn action_approval_card(operation: &super::tool::Operation) -> Option<String> {
    match operation {
        super::tool::Operation::Install { udid, app_path } => Some(format!(
            "simulator\n{}",
            serde_json::json!({
                "action": "install",
                "udid": udid,
                "app_path": app_path,
            })
        )),
        super::tool::Operation::Launch { udid, bundle_id } => Some(format!(
            "simulator\n{}",
            serde_json::json!({
                "action": "launch",
                "udid": udid,
                "bundle_id": bundle_id,
            })
        )),
        super::tool::Operation::OpenUrl { udid, url } => Some(format!(
            "simulator\n{}",
            serde_json::json!({
                "action": "open_url",
                "udid": udid,
                "url": url,
            })
        )),
        _ => None,
    }
}

#[cfg(all(test, unix))]
#[path = "permissions_tests.rs"]
mod tests;
