//! Standalone configuration (`team-sharing.toml`) for core team sharing.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const CONFIG_FILE: &str = "team-sharing.toml";

/// Single pre-activation gate for hosted team sharing.
/// Deleted by `3b-2c-clear` once periodic background reconciliation and atomic
/// paused-write publish (`PUT /shares` `writes_paused`) are implemented and tested.
pub const HOSTED_DIRECTORY_ACTIVATION_READY: bool = false;

/// Plain status/error message shown while [`HOSTED_DIRECTORY_ACTIVATION_READY`] is `false`.
pub const HOSTED_DIRECTORY_UNAVAILABLE_MSG: &str =
    "Hosted team sharing isn't available in this version";

/// Core team-sharing settings (`team-sharing.toml`), off by default.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct TeamSharingConfig {
    /// `None` = Automatic (off until shares/peers exist), `Some(false)` = Off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iroh_enabled: Option<bool>,
    pub hosted_directory_enabled: bool,
    pub require_approval: bool,
    /// Set only on `load()` when `team-sharing.toml` had `hostedDirectoryEnabled = true`
    /// while [`HOSTED_DIRECTORY_ACTIVATION_READY`] is `false`; clamped off fail-safe so the
    /// rest of config and Iroh peer sharing keep loading cleanly while status explains why.
    #[serde(skip)]
    pub hosted_directory_gated: bool,
}

impl Default for TeamSharingConfig {
    fn default() -> Self {
        Self {
            iroh_enabled: None,
            hosted_directory_enabled: false,
            require_approval: true,
            hosted_directory_gated: false,
        }
    }
}

impl TeamSharingConfig {
    pub fn path(config_path: &Path) -> PathBuf {
        config_path.with_file_name(CONFIG_FILE)
    }

    pub fn validate_hosted_directory_activation(&self) -> Result<()> {
        if self.hosted_directory_enabled && !HOSTED_DIRECTORY_ACTIVATION_READY {
            anyhow::bail!("{HOSTED_DIRECTORY_UNAVAILABLE_MSG}");
        }
        Ok(())
    }

    pub fn load(config_path: &Path) -> Result<Self> {
        let path = Self::path(config_path);
        match fs_err::read_to_string(&path) {
            Ok(text) => {
                let mut cfg: Self =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                if cfg.hosted_directory_enabled && !HOSTED_DIRECTORY_ACTIVATION_READY {
                    tracing::warn!(
                        path = %path.display(),
                        "{HOSTED_DIRECTORY_UNAVAILABLE_MSG}; ignoring hostedDirectoryEnabled=true on load"
                    );
                    cfg.hosted_directory_enabled = false;
                    cfg.hosted_directory_gated = true;
                }
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, config_path: &Path) -> Result<()> {
        self.validate_hosted_directory_activation()?;
        let text = toml::to_string_pretty(self).context("encoding team-sharing.toml")?;
        crate::config::write_side_file_or_remove(&Self::path(config_path), Some(&text))
    }

    pub fn iroh_active(&self, has_shares_or_peers: bool) -> bool {
        self.iroh_enabled.unwrap_or(has_shares_or_peers)
    }
}
