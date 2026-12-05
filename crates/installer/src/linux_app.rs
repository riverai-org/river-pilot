#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
//! What the Linux desktop app has outside its bundle: the hourly heal as a
//! systemd user timer, the app menu entry and icon, and the `river-pilot`
//! launcher in `~/.local/bin`. Each is rewritten only when it changed.

use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result};
use tracing::{info, warn};

use crate::{
    bundle, process,
    state::{self, Paths, write_atomic},
};

#[cfg(test)]
pub const HEAL_SERVICE: &str = "river-pilot-desktop-heal.service";

fn heal_service_name() -> &'static str {
    crate::flavor::current().systemd_desktop_heal_service
}

fn heal_timer_name() -> &'static str {
    crate::flavor::current().systemd_desktop_heal_timer
}

/// The line that marks a `river-pilot` launcher as this installer's. A launcher
/// without it is another build's (`just install-cli`), unless it still names
/// this app's executable as the installer quotes it, as one written before
/// the line was does.
const OWN_LAUNCHER: &str = "# Written by river-pilot-installer, which keeps it current.";

/// Schedules the heal and writes the app's menu entry and launcher for the
/// app the state names.
pub fn ensure(paths: &Paths) -> Result<()> {
    let app = state::read(paths)?
        .app
        .unwrap_or_else(|| paths.default_app());
    let installer = paths.installer();
    if installer.is_file() {
        ensure_timer(paths, &installer)?;
    } else {
        warn!(installer = %installer.display(), "no self-healing installer to schedule");
    }
    let executable = shell_quote(&bundle::executable(&app).to_string_lossy());
    let launcher = launcher(&paths.home);
    let entry = menu_entry(&paths.home);
    for (path, text, mode) in files(&paths.home, &app) {
        let current = fs_err::read_to_string(&path).ok();
        // A `river-pilot` launcher another build wrote (`just install-cli`) stays.
        // The window starter and the menu entry are only ever this
        // installer's, so they follow the app wherever it was adopted.
        if path == launcher {
            // Another River Pilot app's launcher, which opens its own bundle,
            // stays, even with this installer's line in it.
            if let Some((other, id)) = crate::launcher::foreign(&path) {
                warn!(
                    launcher = %path.display(),
                    app = %other.display(),
                    bundle = %id,
                    "left the river-pilot launcher alone: it opens another app"
                );
                continue;
            }
            if current.as_ref().is_some_and(|current| {
                !current.contains(OWN_LAUNCHER) && !current.contains(&executable)
            }) {
                continue;
            }
        }
        if current.as_deref() != Some(text.as_str()) {
            write_atomic(&path, text.as_bytes())?;
            info!(path = %path.display(), "wrote a River Pilot desktop file");
            if path == entry {
                index_menu_entries(&path);
            }
        }
        set_mode(&path, mode)?;
    }
    let icon = app.join("icon.png");
    let installed = icon_path(&paths.home);
    if icon.is_file() && fs_err::read(&icon).ok() != fs_err::read(&installed).ok() {
        write_atomic(&installed, &fs_err::read(&icon)?)?;
    }
    Ok(())
}

/// Stops the hourly heal and removes its units; the app and its menu entry
/// stay.
pub fn remove_timer(paths: &Paths) -> Result<()> {
    let heal_timer = heal_timer_name();
    let heal_service = heal_service_name();
    if paths.systemd_unit(heal_timer).is_file() {
        systemctl(&["disable", "--now", heal_timer])?;
    }
    for name in [heal_timer, heal_service] {
        let path = paths.systemd_unit(name);
        if path.exists() {
            fs_err::remove_file(&path)?;
        }
    }
    systemctl(&["daemon-reload"])
}

fn ensure_timer(paths: &Paths, installer: &Path) -> Result<()> {
    let mut changed = false;
    for (name, text) in units(installer, heal_second(&paths.home)) {
        let path = paths.systemd_unit(name);
        if fs_err::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            write_atomic(&path, text.as_bytes())?;
            changed = true;
        }
    }
    if changed {
        systemctl(&["daemon-reload"])?;
    }
    let heal_timer = heal_timer_name();
    systemctl(&["enable", "--now", heal_timer])
        .with_context(|| format!("Scheduling the hourly {heal_timer}"))
}

/// A second of the hour fixed for this home, so machines that update
/// together do not all check in the same second.
fn heal_second(home: &Path) -> u32 {
    let hash = home
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    (hash % 3600) as u32
}

pub fn units(installer: &Path, second: u32) -> [(&'static str, String); 2] {
    let installer = installer.to_string_lossy();
    [
        (
            heal_service_name(),
            format!(
                "\
[Unit]
Description=Update or repair {}

[Service]
Type=oneshot
ExecStart={installer} heal
",
                crate::flavor::current().product_name
            ),
        ),
        (
            heal_timer_name(),
            format!(
                "\
[Unit]
Description=Hourly {} update

[Timer]
OnStartupSec=5min
OnCalendar=*-*-* *:{:02}:{:02}
Persistent=true

[Install]
WantedBy=timers.target
",
                crate::flavor::current().product_name,
                second / 60,
                second % 60
            ),
        ),
    ]
}

fn icon_path(home: &Path) -> PathBuf {
    let bundle_id = crate::flavor::current().bundle_id;
    home.join(format!(
        ".local/share/icons/hicolor/256x256/apps/{bundle_id}.png"
    ))
}

/// The app's menu entry, which also registers it for `river-pilot://` links
/// (`x-scheme-handler/river-pilot`).
fn menu_entry(home: &Path) -> PathBuf {
    let bundle_id = crate::flavor::current().bundle_id;
    home.join(format!(".local/share/applications/{bundle_id}.desktop"))
}

/// Indexes the menu entries in `entry`'s folder again, so the desktop finds
/// the `river-pilot://` links the entry registers: GLib and `xdg-open` read a
/// folder's `mimeinfo.cache`, not its entries, once one exists. A desktop
/// without `update-desktop-database` reads the entries themselves.
fn index_menu_entries(entry: &Path) {
    let Some(folder) = entry.parent() else {
        return;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: update-desktop-database, which starts nothing, indexes the Linux app's menu entry"
    )]
    let indexed = Command::new("update-desktop-database").arg(folder).output();
    match indexed {
        Ok(output) if output.status.success() => {}
        Ok(output) => warn!(
            folder = %folder.display(),
            status = %output.status,
            stderr = %String::from_utf8_lossy(&output.stderr).trim(),
            "update-desktop-database failed; river-pilot:// links may not open River Pilot"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn!(
            folder = %folder.display(),
            %error,
            "could not run update-desktop-database; river-pilot:// links may not open River Pilot"
        ),
    }
}

/// The `river-pilot` launcher on `PATH`.
fn launcher(home: &Path) -> PathBuf {
    crate::launcher::path(home)
}

/// Where the window starter sits: beside the app, so an update, which
/// swaps the bundle, keeps it.
pub fn window(app: &Path) -> PathBuf {
    app.with_file_name(format!("{}-window", crate::flavor::current().slug))
}

/// The window starter, the menu entry, and the `river-pilot` launcher, with their
/// file modes.
///
/// A machine can also run river-pilot-daemon as a systemd service
/// (`river-pilot-installer install --daemon`), which owns this machine's daemon
/// socket and store and cannot be replaced by a window. The starter then
/// attaches the window to that daemon, as a source build's launcher does,
/// and the launcher sends this machine's daemon commands to it; otherwise
/// the window starts and supervises its own daemon from the app.
pub fn files(home: &Path, app: &Path) -> [(PathBuf, String, u32); 3] {
    let flavor = crate::flavor::current();
    let executable = shell_quote(&bundle::executable(app).to_string_lossy());
    let starter = window(app);
    let quoted = shell_quote(&starter.to_string_lossy());
    let slug = flavor.slug;
    let daemon_name = flavor.daemon_name;
    let bundle_id = flavor.bundle_id;
    let product = flavor.product_name;
    let url_scheme = flavor.url_scheme;
    let wm_class = flavor.executable_name;
    let daemon = format!("\"$HOME/.local/share/{slug}/daemon/current/{daemon_name}\"");
    [
        (
            starter.clone(),
            format!(
                "\
#!/bin/sh
daemon={daemon}
if [ -z \"${{RIVER_PILOT_HUB_COMMAND:-}}\" ] && [ -x \"$daemon\" ]; then
  RIVER_PILOT_HUB_COMMAND=\"[\\\"$(printf %s \"$daemon\" | sed 's/[\\\\\"]/\\\\&/g')\\\",\\\"link\\\"]\"
  export RIVER_PILOT_HUB_COMMAND
fi
exec {executable} \"$@\"
"
            ),
            0o755,
        ),
        (
            menu_entry(home),
            format!(
                "\
[Desktop Entry]
Type=Application
Name={product}
Comment=Run coding agents on your projects
Exec={} %U
Icon={bundle_id}
Terminal=false
Categories=Development;
MimeType=x-scheme-handler/{url_scheme};
StartupWMClass={wm_class}
",
                desktop_quote(&starter.to_string_lossy())
            ),
            0o644,
        ),
        (
            launcher(home),
            format!(
                "\
#!/bin/sh
{OWN_LAUNCHER}
set -eu
daemon={daemon}
if [ \"${{1:-}}\" = daemon ] && [ -x \"$daemon\" ]; then
  case \"$#:${{2:-}}\" in
    2:run | 2:start | 2:stop | 2:status | 2:attach | 2:link | *:send | *:cli) shift; exec \"$daemon\" \"$@\";;
  esac
fi
case \"${{1:-}}\" in daemon|move) exec {executable} \"$@\";; esac
project=$(cd \"${{1:-.}}\" && pwd)
umask 077
log_dir=\"${{XDG_STATE_HOME:-$HOME/.local/state}}/{slug}\"
mkdir -p \"$log_dir\"
date -u >> \"$log_dir/launch.log\"
(RIVER_PILOT_CLI=1 RUST_BACKTRACE=1 setsid {quoted} \"$project\" >> \"$log_dir/launch.log\" 2>&1 &)
echo \"{product} startup log: $log_dir/launch.log\"
"
            ),
            0o755,
        ),
    ]
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// An `Exec` argument as the Desktop Entry Specification quotes one.
fn desktop_quote(text: &str) -> String {
    let escaped: String = text
        .chars()
        .flat_map(|character| {
            let escape = matches!(character, '"' | '`' | '$' | '\\');
            escape.then_some('\\').into_iter().chain([character])
        })
        .collect();
    format!("\"{escaped}\"")
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs_err::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: systemctl manages the Linux app's user units; it starts no process itself"
    )]
    let mut command = Command::new("systemctl");
    command.arg("--user").args(args);
    process::output(command, Duration::from_secs(60))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_heal_runs_hourly_at_a_second_fixed_per_home() {
        let [service, timer] = units(
            Path::new("/home/ada/.local/lib/river-pilot/river-pilot-installer"),
            754,
        );
        assert_eq!(service.0, HEAL_SERVICE);
        assert!(
            service.1.contains(
                "ExecStart=/home/ada/.local/lib/river-pilot/river-pilot-installer heal\n"
            )
        );
        assert!(
            !service.1.contains("--daemon"),
            "the app's heal, not the daemon's"
        );
        assert!(timer.1.contains("OnCalendar=*-*-* *:12:34\n"));
        assert_eq!(
            heal_second(Path::new("/home/ada")),
            heal_second(Path::new("/home/ada"))
        );
        assert!(heal_second(Path::new("/home/ada")) < 3600);
    }

    /// The menu entry registers `river-pilot://` links, which reach the window as
    /// its argument.
    #[test]
    fn the_menu_entry_opens_river_pilot_links() {
        let home = Path::new("/home/ada");
        let [_, (path, entry, _), _] =
            files(home, &home.join(".local/lib/river-pilot/River Pilot"));
        assert_eq!(path, menu_entry(home));
        assert!(
            entry.contains("\nMimeType=x-scheme-handler/river-pilot;\n"),
            "{entry}"
        );
        assert!(entry.contains("river-pilot-window\" %U\n"), "{entry}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_window_attaches_to_a_daemon_service_on_this_machine() {
        let home = tempfile::tempdir().unwrap();
        let app = home
            .path()
            .join("o'neil/.local/lib/river-pilot/River Pilot");
        fs_err::create_dir_all(&app).unwrap();
        // The starter and the launcher exec these, so they are written where
        // no child of this test binary can hold them open.
        let executable = |path: &Path, body: &str| {
            fs_err::create_dir_all(path.parent().unwrap()).unwrap();
            crate::fixture::executable(path, format!("#!/bin/sh\n{body}\n"));
        };
        executable(
            &bundle::executable(&app),
            r#"printf 'window %s|%s' "$*" "${RIVER_PILOT_HUB_COMMAND:-}""#,
        );
        let starter = window(&app);
        let launcher = home.path().join(".local/bin/river-pilot");
        for (path, text, mode) in files(home.path(), &app) {
            if path == starter || path == launcher {
                assert_eq!(
                    (mode, text.lines().next()),
                    (0o755, Some("#!/bin/sh")),
                    "{}",
                    path.display()
                );
            }
            fs_err::create_dir_all(path.parent().unwrap()).unwrap();
            fs_err::write(&path, text).unwrap();
            set_mode(&path, mode).unwrap();
        }
        // The starter and the launcher run through the `sh` their first line
        // names, as exec would: this binary just wrote them, and a child
        // another test is spawning can still hold them open for writing.
        let run = |script: &Path, args: &[&str]| {
            let output = Command::new("/bin/sh")
                .arg(script)
                .args(args)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", home.path())
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(run(&starter, &["/work"]), "window /work|");
        let entry = home
            .path()
            .join(".local/share/applications/ai.river.pilot.desktop");
        assert!(
            fs_err::read_to_string(entry)
                .unwrap()
                .contains("river-pilot-window\" %U")
        );

        let daemon = home
            .path()
            .join(".local/share/river-pilot/daemon/current/river-pilot-daemon");
        executable(&daemon, r#"printf 'daemon %s' "$*""#);
        let attached = run(&starter, &["/work"]);
        let (_, hub) = attached.split_once('|').unwrap();
        let hub: Vec<String> = serde_json::from_str(hub).unwrap();
        assert_eq!(hub, [daemon.to_string_lossy().into_owned(), "link".into()]);

        assert_eq!(run(&launcher, &["daemon", "status"]), "daemon status");
        assert!(
            run(&launcher, &["daemon", "status", "vm-ada"])
                .starts_with("window daemon status vm-ada")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_launcher_another_build_wrote_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        let launcher = home.path().join(".local/bin/river-pilot");
        fs_err::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs_err::write(&launcher, "#!/bin/sh\nexec /src/target/debug/river-pilot\n").unwrap();
        ensure(&paths).unwrap();
        assert!(
            fs_err::read_to_string(&launcher)
                .unwrap()
                .contains("/src/target")
        );
        let entry = home
            .path()
            .join(".local/share/applications/ai.river.pilot.desktop");
        assert!(
            fs_err::read_to_string(entry)
                .unwrap()
                .contains(".local/lib/river-pilot/river-pilot-window")
        );

        // Its own launcher is kept current.
        fs_err::remove_file(&launcher).unwrap();
        ensure(&paths).unwrap();
        assert!(
            fs_err::read_to_string(&launcher)
                .unwrap()
                .contains(".local/lib/river-pilot/river-pilot-window")
        );
    }

    /// Another River Pilot app's launcher, opening its own bundle under another
    /// identifier, stays even though it carries this installer's line.
    #[cfg(target_os = "linux")]
    #[test]
    fn another_apps_launcher_is_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        let other = home.path().join("Other/River Pilot");
        fs_err::create_dir_all(&other).unwrap();
        fs_err::write(
            other.join(bundle::LINUX_INFO),
            r#"{"CFBundleIdentifier":"org.example.other"}"#,
        )
        .unwrap();
        let [_, _, (path, theirs, _)] = files(home.path(), &other);
        assert!(theirs.contains(OWN_LAUNCHER));
        fs_err::create_dir_all(path.parent().unwrap()).unwrap();
        fs_err::write(&path, &theirs).unwrap();
        adopt_at(
            &paths,
            &home.path().join(".local/lib/river-pilot/River Pilot"),
        );
        assert_eq!(fs_err::read_to_string(&path).unwrap(), theirs);
    }

    /// Records `app` as adoption does, then writes the desktop files for it.
    #[cfg(target_os = "linux")]
    fn adopt_at(paths: &Paths, app: &Path) {
        let locked = state::Locked::require(paths, Duration::ZERO).unwrap();
        locked
            .save(&state::State {
                app: Some(app.to_owned()),
                ..Default::default()
            })
            .unwrap();
        drop(locked);
        ensure(paths).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_renamed_app_gets_a_starter_and_launcher_for_its_new_name() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        let lib = home.path().join(".local/lib/river-pilot");
        adopt_at(&paths, &lib.join("River Pilot"));
        adopt_at(&paths, &lib.join("River Pilot Main"));
        let starter = fs_err::read_to_string(lib.join("river-pilot-window")).unwrap();
        assert!(
            starter.contains("/River Pilot Main/river-pilot'"),
            "{starter}"
        );
        let launcher = fs_err::read_to_string(launcher(home.path())).unwrap();
        assert!(
            launcher.contains("/River Pilot Main/river-pilot'"),
            "{launcher}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_moved_app_gets_a_menu_entry_for_its_new_starter() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        adopt_at(
            &paths,
            &home.path().join(".local/lib/river-pilot/River Pilot"),
        );
        let moved = home.path().join("Apps/River Pilot");
        adopt_at(&paths, &moved);
        let entry = fs_err::read_to_string(home.path().join(format!(
            ".local/share/applications/{}.desktop",
            crate::bundle::bundle_id()
        )))
        .unwrap();
        assert!(
            entry.contains(&format!("{}\" %U", window(&moved).display())),
            "{entry}"
        );
        assert!(window(&moved).is_file());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_launcher_written_before_the_marker_follows_a_moved_app() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        // A quote in the path, which the launcher holds shell-quoted.
        let app = home.path().join("Apps/o'neil/River Pilot");
        let [_, _, (path, text, _)] = files(home.path(), &app);
        fs_err::create_dir_all(path.parent().unwrap()).unwrap();
        fs_err::write(&path, text.replace(&format!("{OWN_LAUNCHER}\n"), "")).unwrap();
        adopt_at(&paths, &app);
        let moved = home.path().join("Other/River Pilot");
        adopt_at(&paths, &moved);
        let launcher = fs_err::read_to_string(&path).unwrap();
        assert!(
            launcher.contains("/Other/river-pilot-window'"),
            "{launcher}"
        );
    }

    #[test]
    fn exec_arguments_escape_what_the_spec_reserves() {
        assert_eq!(desktop_quote("/a b/$x\"y"), "\"/a b/\\$x\\\"y\"");
    }
}
