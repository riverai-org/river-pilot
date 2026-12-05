//! Read-only discovery of profiles saved by the retired separate shared-client
//! window (`~/.local/share/river-pilot-shared-clients/v1/<key>/endpoint.json`).
//!
//! Nothing here writes, modifies, or deletes user files: local drafts and
//! history in those profiles stay intact, while Settings → Connections → Hosts
//! can guide users who had saved SSH or Tailscale SSH shared-client profiles
//! to add those hosts directly over SSH as one-way shared hosts.

use std::{
    ffi::OsStr,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tracing::debug;

const PROFILES_SUBPATH: &str = ".local/share/river-pilot-shared-clients/v1";
const ENDPOINT_FILE: &str = "endpoint.json";
const MARKER_FILE: &str = "shared-client.json";
const PROFILE_ENV: &str = "RIVER_PILOT_SHARED_PROFILE";

/// One saved shared-client endpoint left on disk from before shared daemons
/// unified into Settings → Connections → Hosts.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RetiredSharedProfile {
    pub destination: String,
    pub transport: String,
}

#[derive(Deserialize)]
struct RawEndpoint {
    destination: String,
    transport: String,
}

/// Lists saved shared-client profiles under `$HOME/.local/share/river-pilot-shared-clients/v1`.
/// Returns an empty list if `$HOME` is unset, the folder does not exist, or no
/// valid profile is found.
pub fn list() -> Vec<RetiredSharedProfile> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    list_under(Path::new(&home))
}

/// `list`, rooted at `home`.
pub fn list_under(home: &Path) -> Vec<RetiredSharedProfile> {
    if !home.is_absolute() {
        return Vec::new();
    }
    let root = home.join(PROFILES_SUBPATH);
    let Ok(meta) = fs::symlink_metadata(&root) else {
        return Vec::new();
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        debug!(path = %root.display(), "ignoring non-directory shared-clients root");
        return Vec::new();
    }
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                debug!(%error, path = %root.display(), "reading retired shared-client profiles");
            }
            return Vec::new();
        }
    };
    let mut profiles = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        if let Some(profile) = read_endpoint(&path.join(ENDPOINT_FILE)) {
            profiles.push(profile);
        }
    }
    // Sort deterministically by destination (case-insensitively), ordering
    // `tailscale` ahead of `ssh` so dedup collapses the same destination saved
    // under both transports into one `tailscale` entry.
    profiles.sort_by(|a, b| {
        a.destination
            .to_ascii_lowercase()
            .cmp(&b.destination.to_ascii_lowercase())
            .then_with(|| (a.transport != "tailscale").cmp(&(b.transport != "tailscale")))
            .then_with(|| a.destination.cmp(&b.destination))
    });
    profiles.dedup_by(|later, kept| later.destination.eq_ignore_ascii_case(&kept.destination));
    profiles
}

fn read_endpoint(path: &Path) -> Option<RetiredSharedProfile> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                debug!(%error, path = %path.display(), "stating retired shared-client endpoint");
            }
            return None;
        }
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        debug!(path = %path.display(), "ignoring non-regular retired endpoint file");
        return None;
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            debug!(%error, path = %path.display(), "reading retired shared-client endpoint");
            return None;
        }
    };
    let raw: RawEndpoint = match serde_json::from_slice(&bytes) {
        Ok(raw) => raw,
        Err(error) => {
            debug!(%error, path = %path.display(), "parsing retired shared-client endpoint");
            return None;
        }
    };
    let destination = raw.destination.trim().to_owned();
    if destination.is_empty() || destination.chars().any(char::is_control) {
        return None;
    }
    let transport = raw.transport.trim().to_ascii_lowercase();
    if transport != "ssh" && transport != "tailscale" {
        return None;
    }
    Some(RetiredSharedProfile {
        destination,
        transport,
    })
}

/// If River Pilot is launched via an old shared-client app copy (`shared-client.json`
/// beside the bundle) or with `RIVER_PILOT_SHARED_PROFILE` in its environment, fails
/// closed with a clear message instead of opening the personal store.
pub fn retired_launch_notice(bundle: Option<&Path>) -> Option<String> {
    retired_launch_notice_from(bundle, std::env::var_os(PROFILE_ENV).as_deref())
}

fn retired_launch_notice_from(
    bundle: Option<&Path>,
    profile_env: Option<&OsStr>,
) -> Option<String> {
    let marker = bundle
        .and_then(Path::parent)
        .map(|parent| parent.join(MARKER_FILE));
    let marked = marker
        .as_ref()
        .is_some_and(|path| fs::symlink_metadata(path).is_ok());
    if !marked && profile_env.is_none() {
        return None;
    }
    let endpoint = marker.as_deref().and_then(read_endpoint).or_else(|| {
        profile_env.and_then(|dir| read_endpoint(&PathBuf::from(dir).join(ENDPOINT_FILE)))
    });
    Some(format_retired_launch_notice(endpoint.as_ref()))
}

fn format_retired_launch_notice(endpoint: Option<&RetiredSharedProfile>) -> String {
    let target = match endpoint {
        Some(profile) => format!("add `{}`", profile.destination),
        None => "add your shared daemon's SSH destination".to_owned(),
    };
    let tailscale_note = if endpoint.is_some_and(|profile| profile.transport == "tailscale") {
        " Tailscale SSH is no longer a separate transport option; connect over ordinary `ssh` (configured in `~/.ssh/config` or via Tailscale SSH on the host)."
    } else {
        " If you previously used Tailscale SSH, connect over ordinary `ssh` (configured in `~/.ssh/config` or via Tailscale SSH on the host)."
    };
    format!(
        "The separate River Pilot shared-client window has been retired. Open River Pilot and {target} in Settings → Connections → Hosts to connect one way over SSH.{tailscale_note} Existing profile files under ~/.local/share/river-pilot-shared-clients/v1 were left untouched."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_endpoint(home: &Path, key: &str, body: &str) -> PathBuf {
        let dir = home.join(PROFILES_SUBPATH).join(key);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(ENDPOINT_FILE);
        fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn missing_directory_returns_empty() {
        let home = tempfile::tempdir().unwrap();
        assert!(list_under(home.path()).is_empty());
    }

    #[test]
    fn lists_ssh_and_tailscale_profiles_sorted_and_deduped() {
        let home = tempfile::tempdir().unwrap();
        write_endpoint(
            home.path(),
            "aaa",
            r#"{"destination":"team@tailnet-box","transport":"tailscale"}"#,
        );
        write_endpoint(
            home.path(),
            "bbb",
            r#"{"destination":"team@alpha-box","transport":"ssh"}"#,
        );
        // Duplicate destination+transport in another key collapses cleanly.
        write_endpoint(
            home.path(),
            "ccc",
            r#"{"destination":" team@tailnet-box ","transport":"TAILSCALE"}"#,
        );
        // Same destination saved under both ssh and tailscale (even with
        // different casing) collapses to one tailscale entry.
        write_endpoint(
            home.path(),
            "ddd",
            r#"{"destination":"team@both-box","transport":"ssh"}"#,
        );
        write_endpoint(
            home.path(),
            "eee",
            r#"{"destination":"TEAM@BOTH-BOX","transport":"tailscale"}"#,
        );

        assert_eq!(
            list_under(home.path()),
            vec![
                RetiredSharedProfile {
                    destination: "team@alpha-box".into(),
                    transport: "ssh".into(),
                },
                RetiredSharedProfile {
                    destination: "TEAM@BOTH-BOX".into(),
                    transport: "tailscale".into(),
                },
                RetiredSharedProfile {
                    destination: "team@tailnet-box".into(),
                    transport: "tailscale".into(),
                },
            ]
        );
    }

    #[test]
    fn reads_all_profiles_without_arbitrary_count_or_length_caps() {
        let home = tempfile::tempdir().unwrap();
        for index in 0..70 {
            write_endpoint(
                home.path(),
                &format!("profile-{index:03}"),
                &format!(r#"{{"destination":"team@box-{index:03}","transport":"ssh"}}"#),
            );
        }
        let long_dest = format!("team@{}.example", "host".repeat(100));
        assert!(long_dest.len() > 320);
        // Also exceed 4 KiB in endpoint.json via whitespace padding.
        let padded = format!(
            "{}{{\"destination\":\"{long_dest}\",\"transport\":\"tailscale\"}}",
            " ".repeat(5000)
        );
        assert!(padded.len() > 4096);
        write_endpoint(home.path(), "profile-long", &padded);

        let profiles = list_under(home.path());
        assert_eq!(profiles.len(), 71);
        assert!(profiles.contains(&RetiredSharedProfile {
            destination: long_dest,
            transport: "tailscale".into(),
        }));
    }

    #[test]
    fn skips_malformed_unknown_and_symlinked_entries() {
        let home = tempfile::tempdir().unwrap();
        write_endpoint(
            home.path(),
            "good",
            r#"{"destination":"team@shared-box","transport":"tailscale"}"#,
        );
        write_endpoint(home.path(), "corrupt", "{not json");
        write_endpoint(
            home.path(),
            "empty-dest",
            r#"{"destination":"   ","transport":"ssh"}"#,
        );
        write_endpoint(
            home.path(),
            "control-char",
            r#"{"destination":"team@bad\nhost","transport":"ssh"}"#,
        );
        write_endpoint(
            home.path(),
            "unknown-transport",
            r#"{"destination":"team@other","transport":"mosh"}"#,
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = home.path().join("outside-endpoint.json");
            fs::write(
                &outside,
                r#"{"destination":"team@symlink-file","transport":"ssh"}"#,
            )
            .unwrap();
            let sym_dir = home.path().join(PROFILES_SUBPATH).join("sym-file");
            fs::create_dir_all(&sym_dir).unwrap();
            symlink(&outside, sym_dir.join(ENDPOINT_FILE)).unwrap();

            let outside_dir = home.path().join("outside-dir");
            fs::create_dir_all(&outside_dir).unwrap();
            fs::write(
                outside_dir.join(ENDPOINT_FILE),
                r#"{"destination":"team@symlink-dir","transport":"ssh"}"#,
            )
            .unwrap();
            symlink(
                &outside_dir,
                home.path().join(PROFILES_SUBPATH).join("sym-dir"),
            )
            .unwrap();
        }

        assert_eq!(
            list_under(home.path()),
            vec![RetiredSharedProfile {
                destination: "team@shared-box".into(),
                transport: "tailscale".into(),
            }]
        );
    }

    #[test]
    fn retired_launch_notice_stays_silent_normally_and_guides_old_launches() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("River Pilot.app");
        fs::create_dir_all(&bundle).unwrap();
        assert_eq!(retired_launch_notice_from(Some(&bundle), None), None);
        assert_eq!(retired_launch_notice_from(None, None), None);

        // Old RIVER_PILOT_SHARED_PROFILE env pointing at a Tailscale SSH profile.
        let profile_dir = dir.path().join("profile");
        fs::create_dir_all(&profile_dir).unwrap();
        fs::write(
            profile_dir.join(ENDPOINT_FILE),
            r#"{"destination":"team@tailnet-box","transport":"tailscale"}"#,
        )
        .unwrap();
        let from_env =
            retired_launch_notice_from(Some(&bundle), Some(profile_dir.as_os_str())).unwrap();
        assert!(from_env.contains("team@tailnet-box"), "{from_env}");
        assert!(
            from_env.contains("Settings → Connections → Hosts"),
            "{from_env}"
        );
        assert!(from_env.contains("Tailscale SSH"), "{from_env}");
        assert!(from_env.contains("~/.ssh/config"), "{from_env}");

        // Copied bundle with shared-client.json marker beside it.
        fs::write(
            dir.path().join(MARKER_FILE),
            r#"{"destination":"team@shared-box","transport":"ssh"}"#,
        )
        .unwrap();
        let from_marker = retired_launch_notice_from(Some(&bundle), None).unwrap();
        assert!(from_marker.contains("team@shared-box"), "{from_marker}");
        assert!(
            from_marker.contains("Settings → Connections → Hosts"),
            "{from_marker}"
        );
        assert!(
            from_marker.contains("~/.local/share/river-pilot-shared-clients/v1"),
            "{from_marker}"
        );
    }
}
