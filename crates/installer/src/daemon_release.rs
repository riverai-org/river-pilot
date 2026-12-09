//! Where a Linux daemon finds its channel's build: the channel's GitHub
//! release in [`release::REPOSITORY`], fetched directly over HTTPS (falling
//! back to `GITHUB_TOKEN` or `gh` only when accessing a private repository).
//! The transport is not trusted: every archive is checked against the updater
//! signature in the channel's manifest, and the installer against its own
//! signature.

use std::{collections::BTreeMap, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::{
    release,
    state::{Build, Channel, Target},
};

#[cfg(test)]
pub const INSTALLER: &str = if cfg!(target_os = "windows") {
    "river-pilot-installer-windows-x86_64.exe"
} else if cfg!(target_arch = "x86_64") {
    "river-pilot-installer-linux-x86_64"
} else {
    "river-pilot-installer-linux-aarch64"
};

/// The daemon build a channel's pointer publishes, with its updater signature.
#[derive(Debug)]
pub struct Release {
    pub build: Build,
    /// Optional monotonic UTC Unix epoch build timestamp (seconds), absent on
    /// legacy releases published before this field was added.
    pub build_timestamp: Option<u64>,
    /// The link level of the desktop published with this build.
    pub link_level: Option<u32>,
    /// Optional direct public download URL tried first (zero GitHub API calls).
    direct_archive: Option<String>,
    /// The archive's release asset, as `release::asset_path` gives it, or empty
    /// when served from a registered [`crate::flavor::DaemonMirror`] or direct URL.
    archive: String,
    signature: String,
    from_mirror: bool,
}

#[cfg(all(test, unix))]
impl Release {
    pub fn unsigned(build: Build) -> Self {
        Self {
            build,
            build_timestamp: None,
            link_level: Some(2),
            direct_archive: None,
            archive: String::new(),
            signature: String::new(),
            from_mirror: false,
        }
    }

    pub fn unsigned_with_timestamp(build: Build, build_timestamp: Option<u64>) -> Self {
        Self {
            build_timestamp: build_timestamp.filter(|&ts| ts > 0),
            ..Self::unsigned(build)
        }
    }
}

pub fn published(channel: Channel) -> Result<Release> {
    if let Some(mirror) = crate::flavor::daemon_mirror() {
        match mirror.published(channel) {
            Ok(found) => {
                return Ok(Release {
                    build: found.build,
                    build_timestamp: found.build_timestamp.filter(|&ts| ts > 0),
                    link_level: found.link_level,
                    direct_archive: None,
                    archive: String::new(),
                    signature: found.signature,
                    from_mirror: true,
                });
            }
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "daemon mirror unavailable; falling back to GitHub releases"
                );
            }
        }
    }
    let pointer = release::pointer(channel)?;
    let bytes = release::manifest_bytes(&pointer, channel).with_context(|| {
        format!(
            "Reading the River Pilot {} manifest for {}",
            channel.name(),
            pointer.build
        )
    })?;
    let mut release = parse_manifest(&bytes, channel)
        .with_context(|| format!("Parsing the River Pilot {} manifest", pointer.build))?;
    ensure!(
        release.build.id == pointer.build,
        "The {} channel points at {} but its manifest describes {}",
        channel.name(),
        pointer.build,
        release.build.id
    );
    if let (Some(pointer_ts), Some(manifest_ts)) =
        (pointer.build_timestamp, release.build_timestamp)
    {
        ensure!(
            pointer_ts == manifest_ts,
            "The {} channel pointer for {} records build_timestamp {pointer_ts} but its manifest records {manifest_ts}",
            channel.name(),
            pointer.build
        );
    }
    release.build_timestamp = release.build_timestamp.or(pointer.build_timestamp);
    Ok(release)
}

/// Downloads the daemon archive into `directory` and returns its verified bytes.
pub fn download(
    release: &Release,
    directory: &Path,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<u8>> {
    if release.from_mirror
        && let Some(mirror) = crate::flavor::daemon_mirror()
    {
        let mirror_release = crate::flavor::MirrorRelease {
            build: release.build.clone(),
            build_timestamp: release.build_timestamp,
            link_level: release.link_level,
            signature: release.signature.clone(),
        };
        let bytes = mirror.download_archive(&mirror_release, directory, progress)?;
        release::verify(&bytes, &release.signature).with_context(|| {
            format!(
                "Verifying {} {}",
                crate::flavor::current().daemon_name,
                release.build.id
            )
        })?;
        return Ok(bytes);
    }
    fs_err::create_dir_all(directory)?;
    let path = directory.join(format!(
        "{}.{}.tar.gz",
        release.build.id,
        std::process::id()
    ));
    let daemon_name = crate::flavor::current().daemon_name;
    let api_path = (!release.archive.is_empty()).then_some(release.archive.as_str());
    let bytes = release::download_asset_sources(
        release.direct_archive.as_deref(),
        api_path,
        &path,
        &format!("{daemon_name} {}", release.build.id),
        &mut |received, _| progress(received),
    )
    .with_context(|| format!("Downloading {daemon_name} {}", release.build.id))?;
    release::verify(&bytes, &release.signature)
        .with_context(|| format!("Verifying {daemon_name} {}", release.build.id))?;
    Ok(bytes)
}

/// Downloads the installer published beside `build` and returns its verified bytes.
pub fn download_installer(build: &Build, directory: &Path) -> Result<Vec<u8>> {
    const INSTALLER_SIG_MAX_BYTES: u64 = 64 * 1024;
    const INSTALLER_BIN_MAX_BYTES: u64 = 256 * 1024 * 1024;
    const INSTALLER_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

    if let Some(mirror) = crate::flavor::daemon_mirror() {
        match mirror.download_installer(build, directory) {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "daemon mirror installer download failed; falling back to GitHub releases"
                );
            }
        }
    }
    let tag = release_tag(build);
    let installer = crate::flavor::current().linux_installer_asset();
    let sig_name = format!("{installer}.sig");

    // Fast path: direct public CDN downloads (zero GitHub REST API calls).
    if let Some(signature) = release::try_direct_release_file(
        &tag,
        &sig_name,
        release::API_TIMEOUT,
        INSTALLER_SIG_MAX_BYTES,
        &mut |_, _| {},
    )
    .with_context(|| format!("Downloading {sig_name} from {tag}"))?
        && let Some(bytes) = release::try_direct_release_file(
            &tag,
            installer,
            INSTALLER_DOWNLOAD_TIMEOUT,
            INSTALLER_BIN_MAX_BYTES,
            &mut |_, _| {},
        )
        .with_context(|| format!("Downloading {installer} from {tag}"))?
    {
        release::verify(&bytes, &String::from_utf8_lossy(&signature)).with_context(|| {
            format!(
                "Verifying {} {}",
                crate::flavor::current().installer_name,
                build.id
            )
        })?;
        return Ok(bytes);
    }

    // Fallback for private repositories: resolve asset IDs via GitHub API
    // (direct HTTPS with token / optional `gh` CLI).
    let assets = release::assets(&tag)?;
    let asset = |name: &str| {
        assets
            .get(name)
            .with_context(|| format!("The {tag} release has no {name}"))
    };
    let signature = release::asset(asset(&sig_name)?)
        .with_context(|| format!("Downloading {sig_name} from {tag}"))?;
    fs_err::create_dir_all(directory)?;
    let path = directory.join(format!("{installer}.{}.{}", build.id, std::process::id()));
    let bytes = release::download_asset_sources(
        None,
        Some(asset(installer)?),
        &path,
        &format!("{installer} from {tag}"),
        &mut |_, _| {},
    )
    .with_context(|| format!("Downloading {installer} from {tag}"))?;
    release::verify(&bytes, &String::from_utf8_lossy(&signature)).with_context(|| {
        format!(
            "Verifying {} {}",
            crate::flavor::current().installer_name,
            build.id
        )
    })?;
    Ok(bytes)
}

/// The tag of the release that publishes `build`'s files, as
/// `scripts/release.sh` creates it.
fn release_tag(build: &Build) -> String {
    crate::flavor::current().build_release_tag(build)
}

fn parse_manifest(bytes: &[u8], channel: Channel) -> Result<Release> {
    #[derive(Deserialize)]
    struct Archive {
        signature: String,
        url: String,
        #[serde(default)]
        download_url: Option<String>,
    }
    #[derive(Deserialize)]
    struct Body {
        version: String,
        build_id: String,
        #[serde(default)]
        build_timestamp: Option<u64>,
        #[serde(default)]
        link_level: Option<u32>,
        platforms: BTreeMap<String, Archive>,
    }
    let repo = release::repository();
    let body: Body = serde_json::from_slice(bytes)?;
    let build = Build::from_version(&body.version)?;
    ensure!(
        body.build_id == build.id.as_str(),
        "Version {} names build {} but build_id is {}",
        body.version,
        build.id,
        body.build_id
    );
    ensure!(
        build.channel == channel,
        "The {} channel published a {} build",
        channel.name(),
        build.channel.name()
    );
    let platform = Target::Daemon.platform();
    let archive = body.platforms.get(platform).with_context(|| {
        format!(
            "River Pilot {} has no {platform} build; it publishes {:?}",
            build.id,
            body.platforms.keys().collect::<Vec<_>>()
        )
    })?;
    let (mut direct_archive, api_archive) = match release::parse_asset_target(&archive.url, repo)? {
        release::AssetTarget::Api(path) => (None, path),
        release::AssetTarget::Direct(url) => (Some(url), String::new()),
    };
    if let Some(download_url) = archive.download_url.as_deref() {
        direct_archive = Some(release::validate_direct_download_url(download_url, repo)?);
    } else if direct_archive.is_none() {
        direct_archive = release::default_direct_archive_url(&build, platform);
    }
    Ok(Release {
        build,
        build_timestamp: body.build_timestamp.filter(|&ts| ts > 0),
        link_level: body.link_level,
        direct_archive,
        archive: api_archive,
        signature: archive.signature.clone(),
        from_mirror: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::BuildId;

    const MANIFEST: &str = r#"{
        "version": "0.0.0+261002-bbbbbbbb.main",
        "build_id": "261002-bbbbbbbb",
        "notes": "notes",
        "platforms": {
            "darwin-aarch64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/11",
                "signature": "mac"
            },
            "linux-aarch64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/22",
                "signature": "linux-aarch64"
            },
            "linux-x86_64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/23",
                "signature": "linux-x86_64"
            },
            "windows-x86_64": {
                "url": "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/24",
                "signature": "windows-x86_64"
            }
        }
    }"#;

    #[test]
    fn the_manifest_names_the_build_and_carries_the_daemon_archive_and_signature() {
        let release = parse_manifest(MANIFEST.as_bytes(), Channel::Main).unwrap();
        let (asset, signature, installer) = if cfg!(target_os = "windows") {
            (
                "24",
                "windows-x86_64",
                "river-pilot-installer-windows-x86_64.exe",
            )
        } else if cfg!(target_arch = "x86_64") {
            ("23", "linux-x86_64", "river-pilot-installer-linux-x86_64")
        } else {
            ("22", "linux-aarch64", "river-pilot-installer-linux-aarch64")
        };
        assert_eq!(Target::Daemon.platform(), signature);
        assert_eq!(INSTALLER, installer);
        assert_eq!(
            release.build,
            Build {
                id: BuildId::parse("261002-bbbbbbbb").unwrap(),
                channel: Channel::Main,
            }
        );
        assert_eq!(release.signature, signature);
        assert_eq!(
            release.archive,
            format!("repos/riverai-org/river-pilot/releases/assets/{asset}")
        );
        assert_eq!(
            release_tag(&release.build),
            "river-pilot/main-261002-bbbbbbbb"
        );
    }

    #[test]
    fn each_channel_reads_its_own_builds() {
        let error = parse_manifest(MANIFEST.as_bytes(), Channel::Release)
            .unwrap_err()
            .to_string();
        assert!(error.contains("published a main build"), "{error}");
        let release = Build {
            id: BuildId::parse("261002-bbbbbbbb").unwrap(),
            channel: Channel::Release,
        };
        assert_eq!(release_tag(&release), "river-pilot/261002-bbbbbbbb");
    }

    #[test]
    fn a_manifest_whose_build_id_disagrees_with_its_version_is_rejected() {
        let forged = MANIFEST.replace(
            r#""build_id": "261002-bbbbbbbb""#,
            r#""build_id": "261003-cccccccc""#,
        );
        assert!(parse_manifest(forged.as_bytes(), Channel::Main).is_err());
    }

    #[test]
    fn a_manifest_without_the_daemon_names_what_it_publishes() {
        let platform = Target::Daemon.platform();
        let without_daemon = MANIFEST.replace(platform, "linux-riscv64");
        let error = parse_manifest(without_daemon.as_bytes(), Channel::Main)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("no {platform} build")), "{error}");
        assert!(error.contains("linux-riscv64"), "{error}");
    }

    #[test]
    fn credentials_only_go_to_our_asset_api() {
        let elsewhere = MANIFEST.replace(
            "https://api.github.com/repos/riverai-org/river-pilot/releases/assets/",
            "https://example.com/assets/",
        );
        assert!(parse_manifest(elsewhere.as_bytes(), Channel::Main).is_err());
    }

    #[test]
    fn manifest_parses_optional_build_timestamp() {
        let legacy = parse_manifest(MANIFEST.as_bytes(), Channel::Main).unwrap();
        assert_eq!(legacy.build_timestamp, None);

        let with_ts = MANIFEST.replace(
            r#""build_id": "261002-bbbbbbbb","#,
            r#""build_id": "261002-bbbbbbbb", "build_timestamp": 1790980000,"#,
        );
        let parsed = parse_manifest(with_ts.as_bytes(), Channel::Main).unwrap();
        assert_eq!(parsed.build_timestamp, Some(1_790_980_000));
    }
}
