#![cfg_attr(not(target_os = "linux"), allow(dead_code))]
//! What the Linux desktop app has outside its bundle: the hourly heal as a
//! systemd user timer, the app menu entry and icon, and the `river-pilot`
//! launcher in `~/.local/bin`. Each is rewritten only when it changed.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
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
const ICON_CACHE_FILE: &str = "icon-theme.cache";
const ICON_CACHE_TOOLS: [&str; 2] = ["gtk-update-icon-cache", "gtk4-update-icon-cache"];
const ICON_CACHE_TIMEOUT: Duration = Duration::from_secs(10);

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
    install_icon(&app, &paths.home)?;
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

fn icon_theme(home: &Path) -> PathBuf {
    home.join(".local/share/icons/hicolor")
}

fn icon_path(home: &Path) -> PathBuf {
    let bundle_id = crate::flavor::current().bundle_id;
    icon_theme(home).join(format!("256x256/apps/{bundle_id}.png"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IconCacheRefresh {
    Rebuilt,
    Unavailable,
}

fn install_icon(app: &Path, home: &Path) -> Result<()> {
    install_icon_with(app, home, index_icons)
}

fn install_icon_with(
    app: &Path,
    home: &Path,
    mut index: impl FnMut(&Path) -> IconCacheRefresh,
) -> Result<()> {
    let icon = app.join("icon.png");
    if !icon.is_file() {
        return Ok(());
    }
    let installed = icon_path(home);
    let bytes = fs_err::read(&icon)?;
    let wrote = if fs_err::read(&installed).ok().as_deref() != Some(bytes.as_slice()) {
        write_atomic(&installed, &bytes)?;
        true
    } else {
        false
    };
    refresh_icon_theme(&icon_theme(home), &installed, wrote, &mut index);
    Ok(())
}

/// Ensures GTK / GNOME sees `installed` inside `theme` (`~/.local/share/icons/hicolor`).
///
/// When `icon-theme.cache` already exists and GTK still treats it as current
/// (`theme.st_mtime <= cache.st_mtime` in whole seconds), rebuilds it when the
/// PNG was just written or the cache does not postdate the PNG. If no cache
/// tool is installed or rebuilding fails, bumps `theme`'s mtime past `cache`
/// so GTK ignores the stale cache and scans the directory instead.
///
/// When `icon-theme.cache` does not exist, never creates one (creating a
/// user-level cache breaks other apps that drop icons under `hicolor` without
/// running `gtk-update-icon-cache`). Instead bumps `theme`'s mtime per the
/// Freedesktop Icon Theme Specification so a running desktop rescans.
fn refresh_icon_theme(
    theme: &Path,
    installed: &Path,
    wrote: bool,
    index: &mut impl FnMut(&Path) -> IconCacheRefresh,
) {
    let installed_mtime = modified(installed);
    let theme_mtime = modified(theme);
    let cache = theme.join(ICON_CACHE_FILE);
    match fs_err::metadata(&cache) {
        Ok(meta) => {
            let cache_mtime = meta.modified().ok();
            let gtk_ignores_cache = whole_seconds_gt(theme_mtime, cache_mtime);
            let needs_refresh = if wrote {
                true
            } else if gtk_ignores_cache {
                !mtime_covers(theme_mtime, installed_mtime)
            } else {
                !cache_covers(cache_mtime, installed_mtime)
            };
            if !needs_refresh {
                return;
            }
            if index(theme) == IconCacheRefresh::Rebuilt {
                ensure_rebuilt_theme_mtime_changed(theme, &cache, theme_mtime, installed_mtime);
            } else {
                bump_theme_mtime(theme, theme_mtime, installed_mtime, cache_mtime);
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if wrote || !mtime_covers(theme_mtime, installed_mtime) {
                bump_theme_mtime(theme, theme_mtime, installed_mtime, None);
            }
        }
        Err(error) => {
            if wrote {
                warn!(
                    cache = %cache.display(),
                    %error,
                    "could not inspect the icon cache; updating the icon theme directory timestamp instead"
                );
            }
            if wrote || !mtime_covers(theme_mtime, installed_mtime) {
                bump_theme_mtime(theme, theme_mtime, installed_mtime, None);
            }
        }
    }
}

/// Rebuilds an existing `icon-theme.cache` in `theme`, trying GTK 3's tool
/// first and GTK 4's tool if that binary is absent. Returns `Unavailable`
/// quietly when neither tool is installed so the caller can fall back to
/// bumping the theme directory timestamp without log noise.
fn index_icons(theme: &Path) -> IconCacheRefresh {
    index_icons_with_tools(theme, &ICON_CACHE_TOOLS)
}

fn index_icons_with_tools(theme: &Path, tools: &[&str]) -> IconCacheRefresh {
    for tool in tools {
        let mut command = river_pilot_process::Grouped::new(tool);
        command
            .args(["--quiet", "--force", "--ignore-theme-index"])
            .arg(theme);
        match process::finish_grouped(command, ICON_CACHE_TIMEOUT) {
            Ok(output) if output.status.success() => return IconCacheRefresh::Rebuilt,
            Ok(output) => {
                warn!(
                    tool,
                    theme = %theme.display(),
                    status = %output.status,
                    stderr = %String::from_utf8_lossy(&output.stderr).trim(),
                    "icon cache refresh failed; falling back to updating the theme directory timestamp"
                );
                return IconCacheRefresh::Unavailable;
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == ErrorKind::NotFound) => {}
            Err(error) => {
                warn!(
                    tool,
                    theme = %theme.display(),
                    error = format!("{error:#}"),
                    "could not refresh the icon cache; falling back to updating the theme directory timestamp"
                );
                return IconCacheRefresh::Unavailable;
            }
        }
    }
    IconCacheRefresh::Unavailable
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs_err::metadata(path).ok()?.modified().ok()
}

fn whole_seconds(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// GTK compares `st_mtime` in whole seconds (`time_t`) when deciding whether a
/// theme directory changed (`rescan_if_needed`) or invalidated
/// `icon-theme.cache` (`st_mtime > cache_st.st_mtime`).
fn whole_seconds_gt(a: Option<SystemTime>, b: Option<SystemTime>) -> bool {
    match (a.and_then(whole_seconds), b.and_then(whole_seconds)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

fn next_whole_second(time: SystemTime) -> Option<SystemTime> {
    let secs = whole_seconds(time)?;
    UNIX_EPOCH.checked_add(Duration::from_secs(secs.checked_add(1)?))
}

fn mtime_covers(newer: Option<SystemTime>, older: Option<SystemTime>) -> bool {
    matches!((newer, older), (Some(newer), Some(older)) if newer >= older)
}

fn cache_covers(cache: Option<SystemTime>, installed: Option<SystemTime>) -> bool {
    matches!((cache, installed), (Some(cache), Some(installed)) if cache > installed)
}

/// After a successful cache rebuild, ensures `theme`'s whole-second mtime
/// advanced past `previous_theme_mtime` so a running GTK/GNOME desktop's
/// `rescan_if_needed()` actually reloads the rebuilt cache, while keeping
/// `cache`'s mtime at least as new as `theme` (valid) and strictly newer than
/// `installed_mtime` (fresh on the next launch).
///
/// Updates `cache` before `theme` so a concurrent reader never observes
/// `theme.st_mtime > cache.st_mtime` and discards the freshly built cache.
fn ensure_rebuilt_theme_mtime_changed(
    theme: &Path,
    cache: &Path,
    previous_theme_mtime: Option<SystemTime>,
    installed_mtime: Option<SystemTime>,
) {
    let after_theme_mtime = modified(theme);
    let after_cache_mtime = modified(cache);
    let theme_changed = whole_seconds_gt(after_theme_mtime, previous_theme_mtime);
    let cache_valid_and_fresh = !whole_seconds_gt(after_theme_mtime, after_cache_mtime)
        && cache_covers(after_cache_mtime, installed_mtime);
    if theme_changed && cache_valid_and_fresh {
        return;
    }

    let mut target = SystemTime::now();
    if let Some(cache_mtime) = after_cache_mtime {
        target = target.max(cache_mtime);
    }
    if let Some(installed) = installed_mtime
        && target <= installed
    {
        target = next_whole_second(installed).unwrap_or(installed);
    }
    for floor in [previous_theme_mtime, after_theme_mtime]
        .into_iter()
        .flatten()
    {
        if !whole_seconds_gt(Some(target), Some(floor))
            && let Some(next) = next_whole_second(floor)
        {
            target = target.max(next);
        }
    }

    if let Err(error) =
        fs_err::File::open(cache).and_then(|file| file.into_file().set_modified(target))
    {
        warn!(
            cache = %cache.display(),
            %error,
            "could not update the rebuilt icon cache timestamp; falling back to updating the theme directory timestamp"
        );
        bump_theme_mtime(
            theme,
            after_theme_mtime.or(previous_theme_mtime),
            installed_mtime,
            after_cache_mtime,
        );
        return;
    }
    if let Err(error) =
        fs_err::File::open(theme).and_then(|dir| dir.into_file().set_modified(target))
    {
        warn!(
            theme = %theme.display(),
            %error,
            "could not update the icon theme directory timestamp; the desktop may keep its old River Pilot icon"
        );
    }
}

fn bump_theme_mtime(
    theme: &Path,
    theme_mtime: Option<SystemTime>,
    installed_mtime: Option<SystemTime>,
    cache_mtime: Option<SystemTime>,
) {
    let mut target = SystemTime::now();
    if let Some(installed) = installed_mtime {
        target = target.max(installed);
    }
    for floor in [theme_mtime, cache_mtime].into_iter().flatten() {
        if !whole_seconds_gt(Some(target), Some(floor))
            && let Some(next) = next_whole_second(floor)
        {
            target = target.max(next);
        }
    }
    if let Err(error) =
        fs_err::File::open(theme).and_then(|dir| dir.into_file().set_modified(target))
    {
        warn!(
            theme = %theme.display(),
            %error,
            "could not update the icon theme directory timestamp; the desktop may keep its old River Pilot icon"
        );
    }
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
Exec={starter} %U
Icon={bundle_id}
Terminal=false
Categories=Development;
MimeType=x-scheme-handler/{url_scheme};
StartupWMClass={wm_class}
Actions=new-window;

[Desktop Action new-window]
Name=New Window
Exec={starter} --new-window
",
                starter = desktop_quote(&starter.to_string_lossy())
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
if [ \"${{1:-}}\" = --new-window ]; then
  shift
  if [ -d \"${{1:-}}\" ]; then
    project=$(cd \"$1\" && pwd)
    shift
    set -- --new-window \"$project\" \"$@\"
  else
    set -- --new-window \"$@\"
  fi
else
  project=$(cd \"${{1:-.}}\" && pwd)
  set -- \"$project\"
fi
umask 077
log_dir=\"${{XDG_STATE_HOME:-$HOME/.local/state}}/{slug}\"
mkdir -p \"$log_dir\"
date -u >> \"$log_dir/launch.log\"
(RIVER_PILOT_CLI=1 RUST_BACKTRACE=1 setsid {quoted} \"$@\" >> \"$log_dir/launch.log\" 2>&1 &)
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
        // The launcher starts the window in the background and names its log.
        let log = home.path().join(".local/state/river-pilot/launch.log");
        for (args, handed) in [
            (&["--new-window"][..], "window --new-window|"),
            (&["--new-window", "/usr"], "window --new-window /usr|"),
            (
                &["--new-window", "river-pilot://thread/a"],
                "window --new-window river-pilot://thread/a|",
            ),
            (&["/usr"], "window /usr|"),
        ] {
            run(&launcher, args);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !fs_err::read_to_string(&log).unwrap().contains(handed) {
                assert!(std::time::Instant::now() < until, "{args:?}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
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

    #[cfg(target_os = "linux")]
    fn set_mtime(path: &Path, time: std::time::SystemTime) {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    /// Minimal valid 1×1 PNG so `gtk-update-icon-cache` indexes it when present.
    #[cfg(target_os = "linux")]
    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, b'I', b'D', b'A', b'T', 0x08, 0xd7, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ];

    #[cfg(target_os = "linux")]
    #[test]
    fn ensure_refreshes_a_stale_icon_cache_even_when_the_png_is_unchanged() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        let app = paths.default_app();
        fs_err::create_dir_all(&app).unwrap();
        fs_err::write(app.join("icon.png"), TINY_PNG).unwrap();

        let installed = icon_path(home.path());
        fs_err::create_dir_all(installed.parent().unwrap()).unwrap();
        fs_err::write(&installed, TINY_PNG).unwrap();

        let theme = icon_theme(home.path());
        let cache = theme.join(ICON_CACHE_FILE);
        fs_err::write(&cache, b"stale-cache").unwrap();

        let now = SystemTime::now();
        let installed_mtime = now - Duration::from_secs(10);
        let stale_dir = now - Duration::from_secs(60);
        let stale_cache = now - Duration::from_secs(59);
        set_mtime(&installed, installed_mtime);
        set_mtime(&cache, stale_cache);
        set_mtime(&theme, stale_dir);

        ensure(&paths).unwrap();

        let cache_after = modified(&cache).unwrap();
        let theme_after = modified(&theme).unwrap();
        let cache_rebuilt = cache_after > installed_mtime;
        let cache_invalidated = whole_seconds_gt(Some(theme_after), Some(cache_after))
            && theme_after >= installed_mtime;
        assert!(
            cache_rebuilt || cache_invalidated,
            "stale icon cache was neither rebuilt nor invalidated (installed={installed_mtime:?}, cache={cache_after:?}, theme={theme_after:?})"
        );
        if cache_rebuilt {
            assert_ne!(fs_err::read(&cache).unwrap(), b"stale-cache");
        }

        // Second launch is a stat-only no-op.
        ensure(&paths).unwrap();
        assert_eq!(modified(&cache).unwrap(), cache_after);
        assert_eq!(modified(&theme).unwrap(), theme_after);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ensure_bumps_hicolor_mtime_without_creating_a_cache_when_none_exists() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        let app = paths.default_app();
        fs_err::create_dir_all(&app).unwrap();
        fs_err::write(app.join("icon.png"), TINY_PNG).unwrap();

        let installed = icon_path(home.path());
        fs_err::create_dir_all(installed.parent().unwrap()).unwrap();
        let theme = icon_theme(home.path());
        let old_dir = SystemTime::now() - Duration::from_secs(60);
        set_mtime(&theme, old_dir);

        ensure(&paths).unwrap();

        assert_eq!(fs_err::read(&installed).unwrap(), TINY_PNG);
        assert!(
            !theme.join(ICON_CACHE_FILE).exists(),
            "must never create icon-theme.cache where none existed"
        );
        let installed_mtime = modified(&installed).unwrap();
        let theme_after = modified(&theme).unwrap();
        assert!(
            whole_seconds_gt(Some(theme_after), Some(old_dir)),
            "hicolor mtime must advance in whole seconds (old={old_dir:?}, after={theme_after:?})"
        );
        assert!(theme_after >= installed_mtime);

        // Second launch is a no-op and leaves the mtime untouched.
        ensure(&paths).unwrap();
        assert_eq!(modified(&theme).unwrap(), theme_after);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stale_icon_cache_rebuilds_once_even_when_the_png_is_unchanged() {
        let home = tempfile::tempdir().unwrap();
        let app = home.path().join("bundle");
        fs_err::create_dir_all(&app).unwrap();
        fs_err::write(app.join("icon.png"), TINY_PNG).unwrap();

        let installed = icon_path(home.path());
        fs_err::create_dir_all(installed.parent().unwrap()).unwrap();
        fs_err::write(&installed, TINY_PNG).unwrap();

        let theme = icon_theme(home.path());
        let cache = theme.join(ICON_CACHE_FILE);
        fs_err::write(&cache, b"stale").unwrap();
        let installed_mtime = modified(&installed).unwrap();
        set_mtime(&cache, installed_mtime - Duration::from_secs(30));
        set_mtime(&theme, installed_mtime - Duration::from_secs(31));

        let mut calls = Vec::new();
        for _ in 0..2 {
            install_icon_with(&app, home.path(), |dir| {
                calls.push(dir.to_owned());
                set_mtime(
                    &dir.join(ICON_CACHE_FILE),
                    installed_mtime + Duration::from_secs(1),
                );
                set_mtime(dir, installed_mtime + Duration::from_secs(1));
                IconCacheRefresh::Rebuilt
            })
            .unwrap();
        }
        assert_eq!(calls, [theme]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn same_second_icon_cache_rebuild_advances_theme_mtime_and_keeps_cache_valid() {
        let home = tempfile::tempdir().unwrap();
        let app = home.path().join("bundle");
        fs_err::create_dir_all(&app).unwrap();
        fs_err::write(app.join("icon.png"), TINY_PNG).unwrap();

        let installed = icon_path(home.path());
        fs_err::create_dir_all(installed.parent().unwrap()).unwrap();
        fs_err::write(&installed, TINY_PNG).unwrap();

        let theme = icon_theme(home.path());
        let cache = theme.join(ICON_CACHE_FILE);
        fs_err::write(&cache, b"stale").unwrap();

        // Pin theme, stale cache, and installed PNG inside the current whole
        // second, and simulate `gtk-update-icon-cache` finishing in that same
        // whole second (which leaves `hicolor`'s whole-second mtime unchanged).
        let base = UNIX_EPOCH + Duration::from_secs(whole_seconds(SystemTime::now()).unwrap());
        let stale_dir = base;
        let stale_cache = base + Duration::from_millis(100);
        let installed_mtime = base + Duration::from_millis(500);
        set_mtime(&installed, installed_mtime);
        set_mtime(&cache, stale_cache);
        set_mtime(&theme, stale_dir);

        let mut calls = 0;
        install_icon_with(&app, home.path(), |dir| {
            calls += 1;
            set_mtime(
                &dir.join(ICON_CACHE_FILE),
                base + Duration::from_millis(600),
            );
            set_mtime(dir, stale_dir);
            IconCacheRefresh::Rebuilt
        })
        .unwrap();
        assert_eq!(calls, 1);

        let theme_after = modified(&theme).unwrap();
        let cache_after = modified(&cache).unwrap();
        assert!(
            whole_seconds_gt(Some(theme_after), Some(stale_dir)),
            "theme mtime must advance in whole seconds so GTK rescans (before={stale_dir:?}, after={theme_after:?})"
        );
        assert!(
            !whole_seconds_gt(Some(theme_after), Some(cache_after)),
            "rebuilt cache must stay valid relative to theme mtime (theme={theme_after:?}, cache={cache_after:?})"
        );
        assert!(
            cache_after > installed_mtime,
            "rebuilt cache must postdate the installed icon (installed={installed_mtime:?}, cache={cache_after:?})"
        );

        // Second launch is a stat-only no-op.
        install_icon_with(&app, home.path(), |_| {
            calls += 1;
            IconCacheRefresh::Rebuilt
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(modified(&cache).unwrap(), cache_after);
        assert_eq!(modified(&theme).unwrap(), theme_after);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_icon_cache_tool_falls_back_to_bumping_theme_mtime_once() {
        let home = tempfile::tempdir().unwrap();
        let app = home.path().join("bundle");
        fs_err::create_dir_all(&app).unwrap();
        fs_err::write(app.join("icon.png"), TINY_PNG).unwrap();

        let installed = icon_path(home.path());
        fs_err::create_dir_all(installed.parent().unwrap()).unwrap();
        fs_err::write(&installed, TINY_PNG).unwrap();

        let theme = icon_theme(home.path());
        let cache = theme.join(ICON_CACHE_FILE);
        fs_err::write(&cache, b"stale").unwrap();
        // Pin both the stale cache and the installed PNG inside the current
        // whole second so the fallback must advance `theme` past `cache`'s
        // whole second even when `SystemTime::now()` shares that second.
        let base = UNIX_EPOCH + Duration::from_secs(whole_seconds(SystemTime::now()).unwrap());
        let stale_cache = base + Duration::from_millis(100);
        let installed_mtime = base + Duration::from_millis(500);
        set_mtime(&installed, installed_mtime);
        set_mtime(&cache, stale_cache);
        set_mtime(&theme, stale_cache);

        let mut calls = 0;
        install_icon_with(&app, home.path(), |_| {
            calls += 1;
            IconCacheRefresh::Unavailable
        })
        .unwrap();
        assert_eq!(calls, 1);

        let theme_after = modified(&theme).unwrap();
        assert!(
            whole_seconds_gt(Some(theme_after), Some(stale_cache)),
            "theme mtime must strictly exceed stale cache in whole seconds (cache={stale_cache:?}, theme={theme_after:?})"
        );
        assert!(theme_after >= installed_mtime);

        // Second launch sees GTK already ignores the stale cache and is a no-op.
        install_icon_with(&app, home.path(), |_| {
            calls += 1;
            IconCacheRefresh::Unavailable
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(modified(&theme).unwrap(), theme_after);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn absent_icon_cache_with_unchanged_png_bumps_stale_theme_mtime_once() {
        let home = tempfile::tempdir().unwrap();
        let app = home.path().join("bundle");
        fs_err::create_dir_all(&app).unwrap();
        fs_err::write(app.join("icon.png"), TINY_PNG).unwrap();

        let installed = icon_path(home.path());
        fs_err::create_dir_all(installed.parent().unwrap()).unwrap();
        fs_err::write(&installed, TINY_PNG).unwrap();

        let theme = icon_theme(home.path());
        let installed_mtime = modified(&installed).unwrap();
        let old_dir = installed_mtime - Duration::from_secs(60);
        set_mtime(&theme, old_dir);

        let mut calls = 0;
        install_icon_with(&app, home.path(), |_| {
            calls += 1;
            IconCacheRefresh::Rebuilt
        })
        .unwrap();
        assert_eq!(calls, 0);
        assert!(!theme.join(ICON_CACHE_FILE).exists());
        let theme_after = modified(&theme).unwrap();
        assert!(whole_seconds_gt(Some(theme_after), Some(old_dir)));
        assert!(theme_after >= installed_mtime);

        // Second launch is a no-op.
        install_icon_with(&app, home.path(), |_| {
            calls += 1;
            IconCacheRefresh::Rebuilt
        })
        .unwrap();
        assert_eq!(calls, 0);
        assert_eq!(modified(&theme).unwrap(), theme_after);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fresh_icon_cache_is_rebuilt_when_the_png_changes() {
        let home = tempfile::tempdir().unwrap();
        let app = home.path().join("bundle");
        fs_err::create_dir_all(&app).unwrap();
        fs_err::write(app.join("icon.png"), b"new-icon").unwrap();

        let installed = icon_path(home.path());
        fs_err::create_dir_all(installed.parent().unwrap()).unwrap();
        fs_err::write(&installed, b"old-icon").unwrap();

        let theme = icon_theme(home.path());
        let cache = theme.join(ICON_CACHE_FILE);
        fs_err::write(&cache, b"fresh-for-old-icon").unwrap();
        let old_mtime = modified(&installed).unwrap() - Duration::from_secs(30);
        set_mtime(&installed, old_mtime);
        set_mtime(&cache, old_mtime + Duration::from_secs(10));
        set_mtime(&theme, old_mtime + Duration::from_secs(10));

        let mut calls = 0;
        install_icon_with(&app, home.path(), |_| {
            calls += 1;
            IconCacheRefresh::Rebuilt
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(fs_err::read(&installed).unwrap(), b"new-icon");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn index_icons_falls_back_across_tools_and_handles_missing_and_failing_tools() {
        let dir = tempfile::tempdir().unwrap();
        let theme = dir.path().join("hicolor");
        fs_err::create_dir_all(&theme).unwrap();

        let missing = dir.path().join("no-such-tool");
        let missing_str = missing.to_str().unwrap();
        assert_eq!(
            index_icons_with_tools(&theme, &[missing_str]),
            IconCacheRefresh::Unavailable
        );

        let args_log = dir.path().join("args.txt");
        let ok_tool = dir.path().join("ok-cache-tool");
        crate::fixture::executable(
            &ok_tool,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                args_log.display()
            ),
        );
        let ok_str = ok_tool.to_str().unwrap();
        assert_eq!(
            index_icons_with_tools(&theme, &[missing_str, ok_str]),
            IconCacheRefresh::Rebuilt
        );
        assert_eq!(
            fs_err::read_to_string(&args_log).unwrap(),
            format!(
                "--quiet\n--force\n--ignore-theme-index\n{}\n",
                theme.display()
            )
        );

        // When the first tool exists and fails, do not invoke the fallback tool.
        let fail_tool = dir.path().join("fail-cache-tool");
        crate::fixture::executable(&fail_tool, "#!/bin/sh\necho boom >&2\nexit 1\n");
        let second_marker = dir.path().join("second-ran");
        let second_tool = dir.path().join("second-tool");
        crate::fixture::executable(
            &second_tool,
            format!("#!/bin/sh\ntouch '{}'\n", second_marker.display()),
        );
        assert_eq!(
            index_icons_with_tools(
                &theme,
                &[fail_tool.to_str().unwrap(), second_tool.to_str().unwrap()]
            ),
            IconCacheRefresh::Unavailable
        );
        assert!(!second_marker.exists());
    }
}
