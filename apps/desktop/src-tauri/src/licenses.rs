//! The third-party notices a release bundle carries
//! (`scripts/third-party-notices.py`), which Settings' About page shows:
//! the bundle's file, else the copy a release build embeds
//! (`river_pilot_installer::notices`).

use std::path::{Path, PathBuf};

/// The file's name in a bundle.
pub const NOTICES: &str = "THIRD-PARTY-NOTICES.txt";

/// Where a bundle keeps the notices: in the macOS app's
/// `Contents/Resources`, or beside the executable in a Linux bundle, as it
/// keeps the daemon builds (`river_pilot_daemon::install::binaries`).
pub fn bundled(executable: &Path, macos: bool) -> Option<PathBuf> {
    let directory = executable.parent()?;
    Some(if macos {
        directory.parent()?.join("Resources").join(NOTICES)
    } else {
        directory.join(NOTICES)
    })
}

/// The notices the file at `path` holds, or `None` when there is none.
pub async fn read(path: &Path) -> Result<Option<String>, String> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "Reading the third-party notices at {}: {error}",
            path.display()
        )),
    }
}

/// The notices this build carries, or `None` from one that carries none,
/// such as a development build.
#[tauri::command]
pub async fn third_party_notices() -> Result<Option<String>, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("Locating the River Pilot executable: {error}"))?;
    let bundled = match bundled(&executable, cfg!(target_os = "macos")) {
        Some(path) => read(&path).await?,
        None => None,
    };
    Ok(bundled.or_else(|| river_pilot_installer::notices::embedded().map(str::to_owned)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_notices_where_each_bundle_keeps_them() {
        assert_eq!(
            bundled(
                Path::new("/Applications/River Pilot.app/Contents/MacOS/river-pilot"),
                true
            ),
            Some(PathBuf::from(
                "/Applications/River Pilot.app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
            ))
        );
        assert_eq!(
            bundled(
                Path::new("/home/me/.local/lib/river-pilot/River Pilot/river-pilot"),
                false
            ),
            Some(PathBuf::from(
                "/home/me/.local/lib/river-pilot/River Pilot/THIRD-PARTY-NOTICES.txt"
            ))
        );
    }

    #[tokio::test]
    async fn reads_the_notices_and_reports_none_when_a_build_has_none() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join(NOTICES);
        assert_eq!(read(&path).await, Ok(None));
        fs_err::write(&path, "PART 1. RUST CRATES\n")?;
        assert_eq!(
            read(&path).await,
            Ok(Some("PART 1. RUST CRATES\n".to_owned()))
        );
        fs_err::create_dir(directory.path().join("directory"))?;
        let error = read(&directory.path().join("directory"))
            .await
            .expect_err("a directory is not readable as notices");
        assert!(
            error.starts_with("Reading the third-party notices at "),
            "{error}"
        );
        Ok(())
    }
}
