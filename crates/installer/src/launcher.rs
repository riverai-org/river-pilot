//! Whose `river-pilot` launcher is in `~/.local/bin`. Another River Pilot app can sit
//! beside this one under another bundle identifier, and its launcher is
//! its own: neither this installer nor `install.sh` overwrites a launcher
//! that opens another app, and this app says once that it left it alone.

use std::path::{Path, PathBuf};

use crate::bundle;

/// The launcher on `PATH`.
pub fn path(home: &Path) -> PathBuf {
    home.join(".local/bin")
        .join(crate::flavor::current().executable_name)
}

/// The executable a launcher hands `daemon` and `move` to: the word after
/// `daemon|move) exec` in the script, single-quoted as this installer
/// writes it or double-quoted as `install.sh` does.
pub fn target(text: &str) -> Option<PathBuf> {
    let rest = text
        .lines()
        .find_map(|line| line.split_once("daemon|move) exec ").map(|(_, rest)| rest))?;
    let word = if let Some(mut rest) = rest.strip_prefix('\'') {
        let mut word = String::new();
        loop {
            let (part, after) = rest.split_once('\'')?;
            word.push_str(part);
            match after.strip_prefix("\\''") {
                Some(more) => {
                    word.push('\'');
                    rest = more;
                }
                None => break,
            }
        }
        word
    } else {
        rest.strip_prefix('"')?.split_once('"')?.0.to_owned()
    };
    Some(PathBuf::from(word))
}

/// The app the launcher at `path` opens, and its bundle identifier, when
/// that app is there and is another app (`bundle::foreign`).
pub fn foreign(path: &Path) -> Option<(PathBuf, String)> {
    let text = fs_err::read_to_string(path).ok()?;
    let app = bundle::bundle_of(&target(&text)?).ok()?;
    let other = bundle::foreign(&app)?;
    Some((app, other))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_is_read_as_each_writer_quotes_it() {
        assert_eq!(
            target(
                "#!/bin/sh\ncase \"${1:-}\" in daemon|move) exec \"/Applications/River Pilot.app/Contents/MacOS/river-pilot\" \"$@\";; esac\n"
            ),
            Some(PathBuf::from(
                "/Applications/River Pilot.app/Contents/MacOS/river-pilot"
            ))
        );
        assert_eq!(
            target(
                "case \"${1:-}\" in daemon|move) exec '/home/o'\\''neil/.local/lib/river-pilot/River Pilot/river-pilot' \"$@\";; esac\n"
            ),
            Some(PathBuf::from(
                "/home/o'neil/.local/lib/river-pilot/River Pilot/river-pilot"
            ))
        );
        assert_eq!(
            target("#!/bin/sh\nexec /src/target/debug/river-pilot\n"),
            None
        );
        assert_eq!(target("daemon|move) exec '/unterminated\n"), None);
    }

    /// Another app's launcher (its bundle there, under another identifier)
    /// is foreign; one opening this app, or an app no longer there, is not.
    #[test]
    fn a_launcher_opening_another_apps_bundle_is_foreign() {
        let root = tempfile::tempdir().unwrap();
        let bundle = |name: &str, id: &str| {
            let app = root.path().join(name);
            let executable = bundle::executable(&app);
            fs_err::create_dir_all(executable.parent().unwrap()).unwrap();
            fs_err::write(&executable, "").unwrap();
            if cfg!(target_os = "macos") {
                fs_err::write(
                    app.join("Contents/Info.plist"),
                    format!("<dict><key>CFBundleIdentifier</key><string>{id}</string></dict>"),
                )
                .unwrap();
            } else {
                fs_err::write(
                    app.join(bundle::LINUX_INFO),
                    format!("{{\"CFBundleIdentifier\":\"{id}\"}}"),
                )
                .unwrap();
            }
            executable
        };
        let launcher = root.path().join("river-pilot");
        let write = |executable: &Path| {
            fs_err::write(
                &launcher,
                format!(
                    "#!/bin/sh\ncase \"${{1:-}}\" in daemon|move) exec \"{}\" \"$@\";; esac\n",
                    executable.display()
                ),
            )
            .unwrap();
        };
        write(&bundle("Old.app", "org.example.other"));
        assert_eq!(
            foreign(&launcher),
            Some((root.path().join("Old.app"), "org.example.other".to_owned()))
        );
        write(&bundle("River Pilot Next.app", bundle::BUNDLE_ID));
        assert_eq!(foreign(&launcher), None, "this app's own");
        write(&root.path().join("Gone.app/Contents/MacOS/river-pilot"));
        assert_eq!(foreign(&launcher), None, "an app no longer there");
        assert_eq!(foreign(&root.path().join("missing")), None);
    }
}
