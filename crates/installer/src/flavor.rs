//! Distribution flavor identity for the installer, updater, and service
//! managers (`launchd` on macOS, `systemd --user` on Linux).
//!
//! Open-source builds run with [`InstallerFlavor::OSS`] (`ai.river.pilot`,
//! `River Pilot.app`, `~/.local/state/river-pilot`, `ai.river.pilot.{daemon,installer}`).
//! Downstream distributions register their own [`InstallerFlavor`] once at
//! process startup (via [`register`]) before reading paths or touching service
//! managers, allowing multiple distributions to install, update, and run
//! side-by-side on the same machine with zero shared state or lock files.

use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

use anyhow::Result;

use crate::state::{Build, Channel};

/// Optional fallback remote daemon coordinates probed by the SSH link bridge
/// during a rolling migration from an older distribution name (`None` in OSS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteDaemonFallback {
    /// Legacy `systemd --user` unit name (for example, `"example-daemon.service"`).
    pub systemd_unit: &'static str,
    /// Legacy daemon binary name (for example, `"example-daemon"`).
    pub daemon_name: &'static str,
    /// Legacy XDG data folder slug (for example, `"example"`).
    pub slug: &'static str,
    /// Legacy wire event name prefix (for example, `"example-"`), translated
    /// bidirectionally to `"river-pilot-"` when talking to a peer whose hello
    /// predates `river_pilot_events`.
    pub event_prefix: &'static str,
}

/// Published daemon release metadata read from a pluggable [`DaemonMirror`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorRelease {
    pub build: Build,
    pub build_timestamp: Option<u64>,
    pub link_level: Option<u32>,
    pub signature: String,
}

/// Optional mirror transport for daemon updates (for example, an object-storage
/// mirror readable by cloud VMs without GitHub credentials).
///
/// Open-source builds leave this unregistered and download directly from GitHub
/// Releases. Mirrors are transport-only: every downloaded archive and installer
/// is still verified against the active flavor's minisign updater public key.
pub trait DaemonMirror: Send + Sync + 'static {
    /// Reads the latest published daemon release for `channel` from the mirror.
    fn published(&self, channel: Channel) -> Result<MirrorRelease>;

    /// Downloads and returns the raw (signature-verified) daemon archive bytes.
    fn download_archive(
        &self,
        release: &MirrorRelease,
        directory: &Path,
        progress: &mut dyn FnMut(u64),
    ) -> Result<Vec<u8>>;

    /// Downloads and returns the raw (signature-verified) installer binary bytes.
    fn download_installer(&self, build: &Build, directory: &Path) -> Result<Vec<u8>>;
}

/// Distribution-level identity for bundle verification, installer state,
/// release channels, LaunchAgents, systemd units, and CLI launchers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallerFlavor {
    /// Short stable identifier (`"oss"` or a downstream distribution id).
    pub flavor_id: &'static str,
    /// Human-readable product name (`"River Pilot"` or a downstream name).
    pub product_name: &'static str,
    /// Reverse-DNS bundle identifier (`"ai.river.pilot"` or a downstream bundle id).
    pub bundle_id: &'static str,
    /// Directory/socket/prefix slug under XDG dirs (`"river-pilot"` or a downstream slug).
    pub slug: &'static str,
    /// Desktop app bundle display stem on macOS (`"River Pilot.app"` or a downstream bundle).
    pub macos_app_name: &'static str,
    /// Main desktop / CLI executable name (`"river-pilot"` or a downstream executable).
    pub executable_name: &'static str,
    /// Daemon executable name (`"river-pilot-daemon"` or a downstream daemon executable).
    pub daemon_name: &'static str,
    /// Self-healing installer executable name (`"river-pilot-installer"` or a downstream installer).
    pub installer_name: &'static str,
    /// macOS LaunchAgent label for the login daemon.
    pub daemon_launch_agent: &'static str,
    /// macOS LaunchAgent label for the hourly self-healing installer.
    pub installer_launch_agent: &'static str,
    /// Linux `systemd --user` unit name for the daemon.
    pub systemd_daemon_unit: &'static str,
    /// Linux `systemd --user` service name for daemon hourly heal.
    pub systemd_heal_service: &'static str,
    /// Linux `systemd --user` timer name for daemon hourly heal.
    pub systemd_heal_timer: &'static str,
    /// Linux `systemd --user` service name for desktop hourly heal.
    pub systemd_desktop_heal_service: &'static str,
    /// Linux `systemd --user` timer name for desktop hourly heal.
    pub systemd_desktop_heal_timer: &'static str,
    /// Custom URL scheme (`"river-pilot"` or a downstream scheme).
    pub url_scheme: &'static str,
    /// GitHub repository (`owner/repo`) that publishes releases for this flavor.
    pub repository: &'static str,
    /// Release tag prefix (`"river-pilot"` -> `"river-pilot/latest"`, `"river-pilot/main"`).
    pub tag_prefix: &'static str,
    /// Linux installer release asset name for x86_64.
    pub linux_installer_x86_64: &'static str,
    /// Linux installer release asset name for aarch64.
    pub linux_installer_aarch64: &'static str,
    /// Optional base64-encoded minisign updater public key overriding
    /// `crates/installer/src/updater.pub` (`None` uses the OSS embedded key).
    pub updater_public_key: Option<&'static str>,
    /// Optional legacy remote daemon fallback probed during rolling upgrades
    /// (`None` in OSS).
    pub fallback_remote_daemon: Option<RemoteDaemonFallback>,
}

impl InstallerFlavor {
    /// Default open-source River Pilot distribution identity.
    pub const OSS: Self = Self {
        flavor_id: "oss",
        product_name: "River Pilot",
        bundle_id: "ai.river.pilot",
        slug: "river-pilot",
        macos_app_name: "River Pilot.app",
        executable_name: "river-pilot",
        daemon_name: "river-pilot-daemon",
        installer_name: "river-pilot-installer",
        daemon_launch_agent: "ai.river.pilot.daemon",
        installer_launch_agent: "ai.river.pilot.installer",
        systemd_daemon_unit: "river-pilot-daemon.service",
        systemd_heal_service: "river-pilot-installer-heal.service",
        systemd_heal_timer: "river-pilot-installer-heal.timer",
        systemd_desktop_heal_service: "river-pilot-desktop-heal.service",
        systemd_desktop_heal_timer: "river-pilot-desktop-heal.timer",
        url_scheme: "river-pilot",
        repository: "riverai-org/river-pilot",
        tag_prefix: "river-pilot",
        linux_installer_x86_64: "river-pilot-installer-linux-x86_64",
        linux_installer_aarch64: "river-pilot-installer-linux-aarch64",
        updater_public_key: None,
        fallback_remote_daemon: None,
    };

    /// Release pointer tag for the `release` channel (`<tag_prefix>/latest`).
    pub fn release_pointer_tag(&self) -> String {
        format!("{}/latest", self.tag_prefix)
    }

    /// Release pointer tag for the `main` channel (`<tag_prefix>/main`).
    pub fn main_pointer_tag(&self) -> String {
        format!("{}/main", self.tag_prefix)
    }

    /// Build release tag for `build` (`<tag_prefix>/<id>` or `<tag_prefix>/main-<id>`).
    pub fn build_release_tag(&self, build: &Build) -> String {
        match build.channel {
            Channel::Release => format!("{}/{}", self.tag_prefix, build.id),
            Channel::Main => format!("{}/main-{}", self.tag_prefix, build.id),
        }
    }

    /// Linux installer release asset name for the compiled target architecture.
    pub const fn linux_installer_asset(&self) -> &'static str {
        if cfg!(target_arch = "x86_64") {
            self.linux_installer_x86_64
        } else {
            self.linux_installer_aarch64
        }
    }
}

static ACTIVE: OnceLock<InstallerFlavor> = OnceLock::new();
static MIRROR: OnceLock<Arc<dyn DaemonMirror>> = OnceLock::new();

/// Checks whether `flavor` can be registered without conflicting with an
/// already-active flavor.
pub fn validate_registration(flavor: &InstallerFlavor) -> Result<()> {
    if let Some(existing) = ACTIVE.get()
        && existing != flavor
    {
        anyhow::bail!(
            "installer flavor is already set to {:?}, cannot replace with {:?}",
            existing.flavor_id,
            flavor.flavor_id
        );
    }
    Ok(())
}

/// Registers the process-wide [`InstallerFlavor`]. Must be called once during
/// startup before any installer path or service-manager call reads [`current`].
///
/// Re-registering the exact same flavor is a no-op; registering a conflicting
/// flavor returns `Err`.
pub fn register(flavor: InstallerFlavor) -> Result<()> {
    validate_registration(&flavor)?;
    match ACTIVE.set(flavor) {
        Ok(()) => Ok(()),
        Err(existing) if existing == *current() => Ok(()),
        Err(_) => anyhow::bail!(
            "installer flavor is already set to {:?}, cannot replace with {:?}",
            current().flavor_id,
            flavor.flavor_id
        ),
    }
}

/// Active [`InstallerFlavor`] for this process (`InstallerFlavor::OSS` unless
/// a distribution module registered another at startup).
pub fn current() -> &'static InstallerFlavor {
    ACTIVE.get().unwrap_or(&InstallerFlavor::OSS)
}

/// Registers an optional [`DaemonMirror`] transport for daemon updates.
pub fn register_daemon_mirror(mirror: Arc<dyn DaemonMirror>) -> Result<()> {
    MIRROR
        .set(mirror)
        .map_err(|_| anyhow::anyhow!("daemon mirror is already registered"))
}

/// Returns the registered [`DaemonMirror`], if a distribution module supplied one.
pub fn daemon_mirror() -> Option<&'static Arc<dyn DaemonMirror>> {
    MIRROR.get()
}

#[cfg(test)]
mod tests {
    use crate::state::BuildId;

    use super::*;

    #[test]
    fn oss_flavor_uses_clean_river_pilot_identities() {
        let oss = InstallerFlavor::OSS;
        assert_eq!(oss.flavor_id, "oss");
        assert_eq!(oss.product_name, "River Pilot");
        assert_eq!(oss.bundle_id, "ai.river.pilot");
        assert_eq!(oss.slug, "river-pilot");
        assert_eq!(oss.macos_app_name, "River Pilot.app");
        assert_eq!(oss.executable_name, "river-pilot");
        assert_eq!(oss.daemon_name, "river-pilot-daemon");
        assert_eq!(oss.installer_name, "river-pilot-installer");
        assert_eq!(oss.daemon_launch_agent, "ai.river.pilot.daemon");
        assert_eq!(oss.installer_launch_agent, "ai.river.pilot.installer");
        assert_eq!(oss.systemd_daemon_unit, "river-pilot-daemon.service");
        assert_eq!(oss.repository, "riverai-org/river-pilot");
        assert_eq!(oss.release_pointer_tag(), "river-pilot/latest");
        assert_eq!(oss.main_pointer_tag(), "river-pilot/main");
        assert_eq!(oss.updater_public_key, None);
        assert_eq!(oss.fallback_remote_daemon, None);
        let rel = Build {
            id: BuildId::parse("261002-bbbbbbbb").unwrap(),
            channel: Channel::Release,
        };
        let main = Build {
            id: BuildId::parse("261002-bbbbbbbb").unwrap(),
            channel: Channel::Main,
        };
        assert_eq!(oss.build_release_tag(&rel), "river-pilot/261002-bbbbbbbb");
        assert_eq!(
            oss.build_release_tag(&main),
            "river-pilot/main-261002-bbbbbbbb"
        );
    }
}
