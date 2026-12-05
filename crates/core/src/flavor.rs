//! Process-wide distribution flavor identity (`AppFlavor`).
//!
//! Open-source River Pilot runs with [`AppFlavor::OSS`] (`River Pilot`,
//! `ai.river.pilot`, `~/.{config,local/share,local/state}/river-pilot`,
//! Keychain `ai.river.pilot.provider-key`, `river-pilot://`).
//!
//! Pluggable distribution modules register a distinct [`AppFlavor`] at startup
//! via [`register`] (or through [`crate::modules::register`]). Every
//! config/data/state directory, Unix socket, macOS Keychain service,
//! LaunchAgent, systemd unit, WebView data store, URL scheme, and renamed
//! side-by-side instance namespace derives from [`current`], so multiple
//! distributions run side-by-side on the same machine with zero shared state
//! or conflict.

use std::sync::OnceLock;

use anyhow::Result;
use river_pilot_installer::InstallerFlavor;
use serde::Serialize;

/// Complete identity of a River Pilot distribution flavor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppFlavor {
    /// Installer, bundle, LaunchAgent, systemd, and CLI identity.
    pub installer: InstallerFlavor,
    /// Bundle identifier for unsigned development builds of this flavor.
    pub dev_bundle_id: &'static str,
    /// XDG directory/socket slug for unsigned development builds of this flavor.
    pub dev_slug: &'static str,
    /// Base macOS Keychain service name for provider API keys.
    /// Renamed side-by-side copies append `.<instance_id>`.
    pub keychain_service: &'static str,
    /// Isolated HTML preview URI scheme (`"river-pilot-page"` or a downstream scheme).
    pub page_scheme: &'static str,
    /// Local Vite dev server port allowed by main-window navigation in dev builds.
    pub dev_port: u16,
    /// Default 16-byte `WKWebsiteDataStore` identifier for embedded browser tabs
    /// (renamed instances derive a distinct per-flavor v5 UUID on top of this).
    pub browser_data_store_id: [u8; 16],
    /// Optional short UI badge label shown for non-default distributions.
    pub badge: Option<&'static str>,
}

/// JSON-serializable summary of the active flavor, exposed to the desktop UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlavorSummary {
    pub id: &'static str,
    pub product_name: &'static str,
    pub bundle_id: &'static str,
    pub slug: &'static str,
    pub url_scheme: &'static str,
    pub page_scheme: &'static str,
    pub dev_port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<&'static str>,
}

impl AppFlavor {
    /// Open-source River Pilot flavor (`ai.river.pilot`).
    pub const OSS: Self = Self {
        installer: InstallerFlavor::OSS,
        dev_bundle_id: "ai.river.pilot.dev",
        dev_slug: "river-pilot-dev",
        keychain_service: "ai.river.pilot.provider-key",
        page_scheme: "river-pilot-page",
        dev_port: 1420,
        browser_data_store_id: *b"river-pilot-web\0",
        badge: None,
    };

    /// Folder name under `$XDG_CONFIG_HOME`, `$XDG_DATA_HOME`, and `$XDG_STATE_HOME`.
    pub const fn xdg_folder(&self, dev: bool) -> &'static str {
        if dev {
            self.dev_slug
        } else {
            self.installer.slug
        }
    }

    /// Keychain service name for this flavor and optional side-by-side renamed instance ID.
    pub fn keychain_service_for(&self, instance_id: Option<&str>) -> String {
        match instance_id.filter(|id| !id.is_empty()) {
            Some(id) => format!("{}.{id}", self.keychain_service),
            None => self.keychain_service.to_owned(),
        }
    }

    /// Compact summary sent to frontend clients.
    pub const fn summary(&self) -> FlavorSummary {
        FlavorSummary {
            id: self.installer.flavor_id,
            product_name: self.installer.product_name,
            bundle_id: self.installer.bundle_id,
            slug: self.installer.slug,
            url_scheme: self.installer.url_scheme,
            page_scheme: self.page_scheme,
            dev_port: self.dev_port,
            badge: self.badge,
        }
    }

    /// Validates that two flavors can run side-by-side on the same machine
    /// with zero shared bundle ID, directories, sockets, Keychain, service
    /// managers, URL schemes, dev ports, or WebView data stores.
    pub fn assert_isolated_from(&self, other: &Self) -> Result<()> {
        anyhow::ensure!(
            self.installer.flavor_id != other.installer.flavor_id,
            "flavors share flavor_id {:?}",
            self.installer.flavor_id
        );
        anyhow::ensure!(
            self.installer.product_name != other.installer.product_name,
            "flavors share product_name {:?}",
            self.installer.product_name
        );
        anyhow::ensure!(
            self.installer.bundle_id != other.installer.bundle_id,
            "flavors share bundle_id {:?}",
            self.installer.bundle_id
        );
        anyhow::ensure!(
            self.dev_bundle_id != other.dev_bundle_id,
            "flavors share dev_bundle_id {:?}",
            self.dev_bundle_id
        );
        anyhow::ensure!(
            self.installer.slug != other.installer.slug,
            "flavors share slug {:?}",
            self.installer.slug
        );
        anyhow::ensure!(
            self.dev_slug != other.dev_slug,
            "flavors share dev_slug {:?}",
            self.dev_slug
        );
        anyhow::ensure!(
            self.installer.macos_app_name != other.installer.macos_app_name,
            "flavors share macos_app_name {:?}",
            self.installer.macos_app_name
        );
        anyhow::ensure!(
            self.installer.executable_name != other.installer.executable_name,
            "flavors share executable_name {:?}",
            self.installer.executable_name
        );
        anyhow::ensure!(
            self.installer.daemon_name != other.installer.daemon_name,
            "flavors share daemon_name {:?}",
            self.installer.daemon_name
        );
        anyhow::ensure!(
            self.installer.installer_name != other.installer.installer_name,
            "flavors share installer_name {:?}",
            self.installer.installer_name
        );
        anyhow::ensure!(
            self.installer.daemon_launch_agent != other.installer.daemon_launch_agent,
            "flavors share daemon_launch_agent {:?}",
            self.installer.daemon_launch_agent
        );
        anyhow::ensure!(
            self.installer.installer_launch_agent != other.installer.installer_launch_agent,
            "flavors share installer_launch_agent {:?}",
            self.installer.installer_launch_agent
        );
        anyhow::ensure!(
            self.installer.systemd_daemon_unit != other.installer.systemd_daemon_unit,
            "flavors share systemd_daemon_unit {:?}",
            self.installer.systemd_daemon_unit
        );
        anyhow::ensure!(
            self.installer.systemd_heal_service != other.installer.systemd_heal_service,
            "flavors share systemd_heal_service {:?}",
            self.installer.systemd_heal_service
        );
        anyhow::ensure!(
            self.installer.systemd_heal_timer != other.installer.systemd_heal_timer,
            "flavors share systemd_heal_timer {:?}",
            self.installer.systemd_heal_timer
        );
        anyhow::ensure!(
            self.installer.systemd_desktop_heal_service
                != other.installer.systemd_desktop_heal_service,
            "flavors share systemd_desktop_heal_service {:?}",
            self.installer.systemd_desktop_heal_service
        );
        anyhow::ensure!(
            self.installer.systemd_desktop_heal_timer != other.installer.systemd_desktop_heal_timer,
            "flavors share systemd_desktop_heal_timer {:?}",
            self.installer.systemd_desktop_heal_timer
        );
        anyhow::ensure!(
            self.installer.url_scheme != other.installer.url_scheme,
            "flavors share url_scheme {:?}",
            self.installer.url_scheme
        );
        anyhow::ensure!(
            self.page_scheme != other.page_scheme,
            "flavors share page_scheme {:?}",
            self.page_scheme
        );
        anyhow::ensure!(
            self.dev_port != other.dev_port,
            "flavors share dev_port {}",
            self.dev_port
        );
        anyhow::ensure!(
            self.keychain_service != other.keychain_service,
            "flavors share keychain_service {:?}",
            self.keychain_service
        );
        anyhow::ensure!(
            self.browser_data_store_id != other.browser_data_store_id,
            "flavors share browser_data_store_id"
        );
        Ok(())
    }
}

static ACTIVE: OnceLock<AppFlavor> = OnceLock::new();

/// Validates that `flavor` can be registered without conflicting with any
/// already-active core or installer flavor.
pub fn validate_registration(flavor: &AppFlavor) -> Result<()> {
    river_pilot_installer::flavor::validate_registration(&flavor.installer)?;
    if let Some(existing) = ACTIVE.get()
        && existing != flavor
    {
        anyhow::bail!(
            "app flavor is already set to {:?}, cannot replace with {:?}",
            existing.installer.flavor_id,
            flavor.installer.flavor_id
        );
    }
    Ok(())
}

/// Registers the active [`AppFlavor`] across core, installer, and harness
/// protection/isolation registries. Must be called once during process startup
/// before reading directories, Keychain items, or service managers.
pub fn register(flavor: AppFlavor) -> Result<()> {
    validate_registration(&flavor)?;
    river_pilot_installer::flavor::register(flavor.installer)?;
    river_pilot_harness::policy::register_protected_flavor(
        flavor.installer.slug,
        flavor.dev_slug,
        flavor.installer.bundle_id,
        flavor.dev_bundle_id,
    );
    river_pilot_harness::isolation::register_flavor_programs(
        &[
            flavor.installer.daemon_name,
            flavor.installer.executable_name,
        ],
        &[flavor.installer.systemd_daemon_unit],
    );
    match ACTIVE.set(flavor) {
        Ok(()) => Ok(()),
        Err(existing) if existing == *current() => Ok(()),
        Err(_) => anyhow::bail!(
            "app flavor is already set to {:?}, cannot replace with {:?}",
            current().installer.flavor_id,
            flavor.installer.flavor_id
        ),
    }
}

/// Active [`AppFlavor`] for this process ([`AppFlavor::OSS`] by default).
pub fn current() -> &'static AppFlavor {
    ACTIVE.get().unwrap_or(&AppFlavor::OSS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oss_flavor_and_custom_flavor_are_fully_isolated() {
        let custom = AppFlavor {
            installer: InstallerFlavor {
                flavor_id: "custom",
                product_name: "River Pilot Custom",
                bundle_id: "ai.river.pilot.custom",
                slug: "river-pilot-custom",
                macos_app_name: "River Pilot Custom.app",
                executable_name: "river-pilot-custom",
                daemon_name: "river-pilot-custom-daemon",
                installer_name: "river-pilot-custom-installer",
                daemon_launch_agent: "ai.river.pilot.custom.daemon",
                installer_launch_agent: "ai.river.pilot.custom.installer",
                systemd_daemon_unit: "river-pilot-custom-daemon.service",
                systemd_heal_service: "river-pilot-custom-installer-heal.service",
                systemd_heal_timer: "river-pilot-custom-installer-heal.timer",
                systemd_desktop_heal_service: "river-pilot-custom-desktop-heal.service",
                systemd_desktop_heal_timer: "river-pilot-custom-desktop-heal.timer",
                url_scheme: "river-pilot-custom",
                repository: "riverai-org/river-pilot",
                tag_prefix: "river-pilot-custom",
                linux_installer_x86_64: "river-pilot-custom-installer-linux-x86_64",
                linux_installer_aarch64: "river-pilot-custom-installer-linux-aarch64",
                updater_public_key: None,
                fallback_remote_daemon: None,
            },
            dev_bundle_id: "ai.river.pilot.custom.dev",
            dev_slug: "river-pilot-custom-dev",
            keychain_service: "ai.river.pilot.custom.provider-key",
            page_scheme: "river-pilot-custom-page",
            dev_port: 1421,
            browser_data_store_id: *b"rp-custom-web!!\0",
            badge: Some("Custom"),
        };
        AppFlavor::OSS.assert_isolated_from(&custom).unwrap();
        assert!(
            AppFlavor::OSS
                .assert_isolated_from(&AppFlavor::OSS)
                .is_err()
        );

        assert_eq!(AppFlavor::OSS.xdg_folder(false), "river-pilot");
        assert_eq!(AppFlavor::OSS.xdg_folder(true), "river-pilot-dev");
        assert_eq!(custom.xdg_folder(false), "river-pilot-custom");
        assert_eq!(custom.xdg_folder(true), "river-pilot-custom-dev");
        assert_eq!(
            AppFlavor::OSS.keychain_service_for(Some("test-1234")),
            "ai.river.pilot.provider-key.test-1234"
        );
        assert_eq!(
            custom.keychain_service_for(Some("test-1234")),
            "ai.river.pilot.custom.provider-key.test-1234"
        );
    }
}
