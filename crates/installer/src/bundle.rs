use std::{
    io::Cursor,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
#[cfg(unix)]
use rustix::{
    fs::{CWD, RenameFlags, renameat_with},
    process::{Pid, Signal, kill_process, test_kill_process},
};

use crate::{
    process,
    state::{Build, BuildId},
};

#[cfg(test)]
pub const BUNDLE_ID: &str = "ai.river.pilot";

/// Active bundle identifier for the current distribution flavor.
pub fn bundle_id() -> &'static str {
    crate::flavor::current().bundle_id
}
/// The Apple Developer ID team whose signature an installed bundle must
/// carry, set at build time by `RIVER_PILOT_APPLE_TEAM_ID` (docs/releasing.md). A
/// build without it refuses every bundle.
const TEAM: Option<&str> = option_env!("RIVER_PILOT_APPLE_TEAM_ID");
/// What a Linux bundle records about itself, as `Info.plist` does in a
/// macOS one, under the same keys.
pub const LINUX_INFO: &str = "bundle.json";
/// Bundle metadata key naming the system package manager (for example `"deb"`
/// or `"rpm"`) that owns this installation. When set, the in-app updater and
/// `river-pilot-installer` leave the bundle alone so `dpkg`/`rpm` owns upgrades.
pub const PACKAGE_MANAGER_KEY: &str = "RiverPilotPackageManager";

/// The bundle's window executable: `Contents/MacOS/river-pilot` in a macOS
/// `.app`, `river-pilot.exe` on Windows, or `river-pilot` at the top of a
/// Linux bundle directory.
pub fn executable(bundle: &Path) -> PathBuf {
    let exe = crate::flavor::current().executable_name;
    if cfg!(target_os = "macos") {
        bundle.join("Contents/MacOS").join(exe)
    } else if cfg!(target_os = "windows") {
        bundle.join(format!("{exe}.exe"))
    } else {
        bundle.join(exe)
    }
}

/// The installer the bundle carries, beside its executable.
pub fn installer(bundle: &Path) -> PathBuf {
    let name = crate::flavor::current().installer_name;
    if cfg!(target_os = "windows") {
        executable(bundle).with_file_name(format!("{name}.exe"))
    } else {
        executable(bundle).with_file_name(name)
    }
}

/// Effects on the machine outside the app bundle's files, including
/// removing the launch agents another app left (`stale::Manager`).
pub trait Platform: crate::stale::Manager {
    fn verify_signature(&self, bundle: &Path) -> Result<()>;
    /// Processes running the bundle's main executable.
    fn running(&self, app: &Path) -> Result<Vec<u32>>;
    fn launch(&self, app: &Path) -> Result<()>;
    /// Runs the bundle's executable just far enough to prove it loads.
    fn launch_check(&self, app: &Path) -> Result<()>;
    /// Whether `pid` is alive and still running `app`'s executable, so a
    /// reused PID is never mistaken for River Pilot.
    fn alive(&self, pid: u32, app: &Path) -> bool;
    fn kill(&self, pid: u32);
    /// Points the daemon's LaunchAgent at `app` and loads it, or reloads it
    /// when its plist changed (`daemon_agent::ensure`). Every launchd effect
    /// of the installer goes through here, so a test double never reaches
    /// launchd.
    fn ensure_daemon_agent(&self, paths: &crate::state::Paths, app: &Path) -> Result<()>;
    /// Points the daemon's LaunchAgent at `app` and restarts the daemon
    /// into its binary (`daemon_agent::start`): kickstarted when launchd
    /// already had the agent, started by launchd itself when it loads the
    /// agent just now.
    fn start_daemon_agent(&self, paths: &crate::state::Paths, app: &Path) -> Result<()>;
    /// The progress of a copy of the Mac app's older store a daemon is
    /// running right now (`daemon_agent::migrating`), or `None`.
    fn migrating(&self, paths: &crate::state::Paths) -> Option<String>;
    /// Loads the self-healing installer's own LaunchAgent (`agent::ensure`).
    fn ensure_installer_agent(&self, paths: &crate::state::Paths) -> Result<()>;
    /// Unloads it (`agent::remove`).
    fn remove_installer_agent(&self, paths: &crate::state::Paths) -> Result<()>;
    /// Verifies that the staged bundle's updater can fetch future updates on
    /// this host (`supports direct-https`, or authenticated `gh` access to the
    /// repository for legacy rollbacks).
    fn verify_updater_transport(
        &self,
        _bundle: &Path,
        _build: &crate::state::BuildId,
    ) -> Result<()> {
        Ok(())
    }
    /// Verifies that the staged bundle updates renamed copies (`supports
    /// instance-home`). A build from before that never records a renamed
    /// copy's launch, so the installer would take it for one that did not
    /// start and swap it out while it runs.
    fn verify_instance_updates(
        &self,
        _bundle: &Path,
        _build: &crate::state::BuildId,
    ) -> Result<()> {
        Ok(())
    }
}

pub struct System;

/// The executable process `pid` runs on macOS, by the path it started from,
/// also after an update moved that file.
#[cfg(not(target_os = "windows"))]
pub fn executable_by_ps(pid: u32) -> Option<PathBuf> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: ps, which starts nothing, names a process's executable on macOS"
    )]
    let output = Command::new("/bin/ps")
        // Without a UTF-8 locale, which an app opened from Finder lacks, ps
        // garbles the accents in a renamed app's path.
        .env("LC_ALL", "en_US.UTF-8")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && path.starts_with('/')).then(|| PathBuf::from(path))
}

impl Platform for System {
    fn verify_signature(&self, bundle: &Path) -> Result<()> {
        if !cfg!(target_os = "macos") {
            return verify_linux_bundle(bundle);
        }
        let Some(team) = TEAM.filter(|team| !team.is_empty()) else {
            bail!(
                "this build has no Apple team to verify {} against; build it with RIVER_PILOT_APPLE_TEAM_ID set (docs/releasing.md)",
                bundle.display()
            );
        };
        let id = bundle_id();
        let requirement = format!(
            "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
             and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
             and certificate leaf[subject.OU] = \"{team}\" and identifier \"{id}\""
        );
        #[expect(
            clippy::disallowed_methods,
            reason = "run to completion: codesign, which starts nothing, verifies an update's signature"
        )]
        let mut command = Command::new("/usr/bin/codesign");
        command
            .args(["--verify", "--deep", "--strict", "--test-requirement"])
            .arg(requirement)
            .arg(bundle);
        process::output(command, Duration::from_secs(300)).with_context(|| {
            format!(
                "{} is not signed by the Developer ID of team {team}",
                bundle.display()
            )
        })?;
        Ok(())
    }

    /// Every window process of `app`; the daemon the same binary runs
    /// (`river-pilot daemon run`) is launchd's and is not listed.
    fn running(&self, app: &Path) -> Result<Vec<u32>> {
        let executable = executable(app);
        #[cfg(target_os = "windows")]
        {
            Ok(windows_processes(&executable))
        }
        #[cfg(not(target_os = "windows"))]
        {
            if !cfg!(target_os = "macos") {
                return Ok(linux_processes(&executable)
                    .into_iter()
                    .filter(|(_, args)| args.get(1).map(String::as_str) != Some("daemon"))
                    .map(|(pid, _)| pid)
                    .collect());
            }
            let pattern = format!("^{}( |$)", regex_escape(&executable.to_string_lossy()));
            #[expect(
                clippy::disallowed_methods,
                reason = "run to completion: pgrep, which starts nothing, finds the app's running processes"
            )]
            let output = Command::new("/usr/bin/pgrep")
                .args(["-f", "-l", &pattern])
                .output()
                .context("Running pgrep to find a running River Pilot")?;
            match output.status.code() {
                Some(0) => Ok(String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter(|line| !line.contains(" daemon "))
                    .filter_map(|line| line.split_whitespace().next()?.parse().ok())
                    .collect()),
                Some(1) => Ok(Vec::new()),
                _ => bail!(
                    "pgrep failed with {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            }
        }
    }

    fn launch(&self, app: &Path) -> Result<()> {
        #[cfg(target_os = "windows")]
        {
            launch_windows(app)
        }
        #[cfg(not(target_os = "windows"))]
        {
            if !cfg!(target_os = "macos") {
                return launch_linux(app);
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "detached: open launches the updated app, which outlives the installer"
            )]
            let mut command = Command::new("/usr/bin/open");
            command.arg(app);
            process::output(command, Duration::from_secs(60))?;
            Ok(())
        }
    }

    fn launch_check(&self, app: &Path) -> Result<()> {
        #[expect(
            clippy::disallowed_methods,
            reason = "run to completion: the staged app proves it launches (`--river-pilot-launch-check`) and exits, starting nothing"
        )]
        let mut command = Command::new(executable(app));
        command.arg("--river-pilot-launch-check");
        process::output(command, Duration::from_secs(60))?;
        Ok(())
    }

    fn alive(&self, pid: u32, app: &Path) -> bool {
        #[cfg(target_os = "windows")]
        {
            windows_alive(pid, &executable(app))
        }
        #[cfg(not(target_os = "windows"))]
        {
            let Some(raw) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
                return false;
            };
            if matches!(test_kill_process(raw), Err(rustix::io::Errno::SRCH)) {
                return false;
            }
            if !cfg!(target_os = "macos") {
                return linux_processes(&executable(app))
                    .iter()
                    .any(|(running, _)| *running == pid);
            }
            executable_by_ps(pid).is_some_and(|running| running == executable(app))
        }
    }

    fn kill(&self, pid: u32) {
        #[cfg(target_os = "windows")]
        {
            windows_kill(pid);
        }
        #[cfg(not(target_os = "windows"))]
        {
            if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "detached: the running app, which another launch started, by its own pid, made from a u32 so never negative"
                )]
                let _ = kill_process(pid, Signal::KILL);
            }
        }
    }

    /// On Linux the window starts its daemon itself and replaces one that
    /// runs another build (`hub::ensure_running`), so there is no agent to
    /// point at the new build.
    fn ensure_daemon_agent(&self, paths: &crate::state::Paths, app: &Path) -> Result<()> {
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        crate::daemon_agent::ensure(paths, app).map(|_| ())
    }

    fn start_daemon_agent(&self, paths: &crate::state::Paths, app: &Path) -> Result<()> {
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        crate::daemon_agent::start(paths, app).map(|_| ())
    }

    /// Only a Mac has a store from before the daemon to copy.
    fn migrating(&self, paths: &crate::state::Paths) -> Option<String> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        crate::daemon_agent::migrating(&paths.home)
    }

    /// The hourly heal: a LaunchAgent on macOS; on Linux a systemd user
    /// timer, with the app's menu entry and `river-pilot` launcher; a no-op
    /// on Windows where upgrades run on demand.
    fn ensure_installer_agent(&self, paths: &crate::state::Paths) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            crate::agent::ensure(paths)
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            crate::linux_app::ensure(paths)
        }
        #[cfg(windows)]
        {
            let _ = paths;
            Ok(())
        }
    }

    fn remove_installer_agent(&self, paths: &crate::state::Paths) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            crate::agent::remove(paths)
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            crate::linux_app::remove_timer(paths)
        }
        #[cfg(windows)]
        {
            let _ = paths;
            Ok(())
        }
    }

    fn verify_updater_transport(&self, bundle: &Path, build: &crate::state::BuildId) -> Result<()> {
        crate::install::verify_bundled_updater_transport(
            bundle,
            build,
            crate::release::gh_can_read_repository,
        )
    }

    fn verify_instance_updates(&self, bundle: &Path, build: &crate::state::BuildId) -> Result<()> {
        crate::install::verify_bundled_instance_updates(bundle, build)
    }
}

/// launchd. Linux has no launch agents, and nothing asks it there.
impl crate::stale::Manager for System {
    fn plist(&self, file: &Path) -> Result<serde_json::Value> {
        ensure!(cfg!(target_os = "macos"), "only macOS has launch agents");
        crate::agent::read_plist(file)
    }

    fn unload(&self, label: &str, file: &Path, command: &crate::stale::Command) -> Result<()> {
        ensure!(cfg!(target_os = "macos"), "only macOS has launch agents");
        crate::agent::bootout(label, file, command)
    }
}

#[cfg(any(unix, test))]
fn regex_escape(text: &str) -> String {
    text.chars()
        .flat_map(|character| {
            let escape = !character.is_ascii_alphanumeric() && character != '/';
            escape.then_some('\\').into_iter().chain([character])
        })
        .collect()
}

/// Every process whose first argument is `executable`, with its
/// arguments: how macOS's `pgrep -f` and `ps -o comm=` name a process, so a
/// window started before an update swapped its bundle still counts.
#[cfg(unix)]
fn linux_processes(executable: &Path) -> Vec<(u32, Vec<String>)> {
    let Ok(entries) = fs_err::read_dir("/proc") else {
        return Vec::new();
    };
    let executable = executable.to_string_lossy();
    entries
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
            let args: Vec<String> = cmdline
                .split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect();
            (args.first().map(String::as_str) == Some(&*executable)).then_some((pid, args))
        })
        .collect()
}

/// Starts the Linux window detached from the installer, in its own session,
/// logging where the `river-pilot` launcher does.
#[cfg(unix)]
fn launch_linux(app: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt;

    let home = std::env::var_os("HOME").context("HOME is not set")?;
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(|| Path::new(&home).join(".local/state"), PathBuf::from)
        .join(crate::flavor::current().slug);
    fs_err::create_dir_all(&state)?;
    let log = fs_err::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join("launch.log"))?
        .into_parts()
        .0;
    // The starter, when the installer wrote one, picks the daemon the
    // window attaches to (`linux_app::files`).
    let starter = crate::linux_app::window(app);
    let program = if starter.is_file() {
        starter
    } else {
        executable(app)
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: the updated Linux app, in a group of its own, outlives the installer"
    )]
    Command::new(&program)
        .arg(&home)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .with_context(|| format!("Starting {}", program.display()))?;
    Ok(())
}

/// A Linux bundle has no operating-system signature: the installer checks
/// every archive's minisign signature against the updater key as it
/// downloads it (`release::download`), as `install.sh` does for the first.
/// At rest it checks the bundle is whole: its record names this app and
/// both executables are there.
fn verify_linux_bundle(bundle: &Path) -> Result<()> {
    ensure!(
        info_string(bundle, "CFBundleIdentifier")?.as_deref() == Some(bundle_id()),
        "{} is not a {} bundle",
        bundle.display(),
        crate::flavor::current().product_name
    );
    for file in [executable(bundle), installer(bundle)] {
        ensure!(
            file.is_file(),
            "{} is missing {}",
            bundle.display(),
            file.display()
        );
    }
    Ok(())
}

/// The build ID recorded in a bundle's `Info.plist`, or a Linux bundle's
/// `bundle.json`.
pub fn build(bundle: &Path) -> Result<BuildId> {
    let id = info_string(bundle, "RiverPilotBuildID")?
        .with_context(|| format!("{} has no RiverPilotBuildID", bundle.display()))?;
    BuildId::parse(&id)
}

/// The published release build (ID and channel) recorded in a bundle's
/// `Info.plist` or `bundle.json` under `RiverPilotVersion`.
///
/// Fails closed when `RiverPilotVersion` is missing, is a development version
/// (such as `0.0.0-dev`), or disagrees with `RiverPilotBuildID`.
pub fn release_build(bundle: &Path) -> Result<Build> {
    let version = info_string(bundle, "RiverPilotVersion")?
        .with_context(|| format!("{} has no RiverPilotVersion", bundle.display()))?;
    let parsed = Build::from_version(&version)
        .with_context(|| format!("{} has non-release RiverPilotVersion", bundle.display()))?;
    if let Some(raw_id) = info_string(bundle, "RiverPilotBuildID")? {
        let id = BuildId::parse(&raw_id)?;
        ensure!(
            id == parsed.id,
            "{} RiverPilotBuildID ({id}) disagrees with RiverPilotVersion ({version})",
            bundle.display()
        );
    }
    Ok(parsed)
}

/// The monotonic UTC Unix epoch build timestamp (seconds) recorded in a
/// bundle's `Info.plist` or `bundle.json` under `RiverPilotBuildTimestamp`,
/// or `None` for older builds that predate the field.
pub fn build_timestamp(bundle: &Path) -> Option<u64> {
    if !cfg!(target_os = "macos") {
        let path = bundle.join(LINUX_INFO);
        let bytes = fs_err::read(&path).ok()?;
        let info: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&bytes).ok()?;
        return match info.get("RiverPilotBuildTimestamp") {
            Some(serde_json::Value::Number(n)) => n.as_u64().filter(|&ts| ts > 0),
            Some(serde_json::Value::String(s)) => parse_positive_timestamp(s),
            _ => None,
        };
    }
    plist_timestamp(bundle, "RiverPilotBuildTimestamp")
}

fn parse_positive_timestamp(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok().filter(|&ts| ts > 0)
}

fn plist_timestamp(bundle: &Path, key: &str) -> Option<u64> {
    if let Ok(Some(value)) = plist_string(bundle, key) {
        return parse_positive_timestamp(&value);
    }
    let path = bundle.join("Contents/Info.plist");
    let text = fs_err::read_to_string(&path).ok()?;
    let (_, rest) = text.split_once(&format!("<key>{key}</key>"))?;
    let value = rest
        .trim_start()
        .strip_prefix("<integer>")
        .and_then(|rest| rest.split_once("</integer>"))
        .map(|(value, _)| value)?;
    parse_positive_timestamp(value)
}

/// Where a bundle records what it is: `Contents/Info.plist` in a macOS
/// one, `bundle.json` in a Linux one.
fn record(bundle: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        bundle.join("Contents/Info.plist")
    } else {
        bundle.join(LINUX_INFO)
    }
}

/// The bundle identifier the app at `app` records, as XML or, on macOS, a
/// binary property list (`plutil`); `None` when none can be read.
pub fn identifier(app: &Path) -> Option<String> {
    if let Ok(Some(id)) = info_string(app, "CFBundleIdentifier") {
        return Some(id);
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    // In a process group of its own, with no limit, as before.
    let output = river_pilot_process::Grouped::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
        .arg(record(app))
        .output_blocking(None, river_pilot_process::Leftovers::Kill)
        .ok()?;
    let id = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !id.is_empty()).then_some(id)
}

/// Why the app at `app` is another app's, when it is: its record names
/// another bundle identifier, or names none that can be read. Only an
/// install path with no record at all (nothing there, or a copy of this
/// app damaged past its `Info.plist`) and one naming this build's
/// identifier are this app's to install, update and repair. Another
/// River Pilot dragged over this one (a build with another identifier) is the
/// case this guards: its heal must not put this app back over it.
pub fn foreign(app: &Path) -> Option<String> {
    match record(app).symlink_metadata() {
        Ok(_) => {}
        // Only a record that is not there; one that cannot even be looked
        // at is not this app's.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some("a bundle River Pilot cannot read".to_owned()),
    }
    match identifier(app) {
        Some(id) => (id != bundle_id()).then_some(id),
        None => Some("a bundle whose identifier cannot be read".to_owned()),
    }
}

/// The bundle's build, or `None` when nothing readable is there.
pub fn installed(app: &Path) -> Option<BuildId> {
    build(app).ok()
}

/// The system package manager that owns `bundle` (for example `"deb"` or
/// `"rpm"`), read from `RiverPilotPackageManager` in `bundle.json` (or
/// `Info.plist` on macOS). `None` for self-updating tarball/DMG/NSIS installs.
pub fn package_manager(bundle: &Path) -> Option<String> {
    info_string(bundle, PACKAGE_MANAGER_KEY)
        .ok()
        .flatten()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// A string the bundle records about itself under `key`: from
/// `Contents/Info.plist` on macOS, from `bundle.json` on Linux.
pub fn info_string(bundle: &Path, key: &str) -> Result<Option<String>> {
    if !cfg!(target_os = "macos") {
        let path = bundle.join(LINUX_INFO);
        let info: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&fs_err::read(&path)?)
                .with_context(|| format!("Parsing {}", path.display()))?;
        return match info.get(key) {
            None => Ok(None),
            Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => bail!("{key} in {} is not a string", path.display()),
        };
    }
    plist_string(bundle, key)
}

fn plist_string(bundle: &Path, key: &str) -> Result<Option<String>> {
    let path = bundle.join("Contents/Info.plist");
    let text = fs_err::read_to_string(&path)?;
    let Some((_, rest)) = text.split_once(&format!("<key>{key}</key>")) else {
        return Ok(None);
    };
    let value = rest
        .trim_start()
        .strip_prefix("<string>")
        .and_then(|rest| rest.split_once("</string>"))
        .map(|(value, _)| value)
        .with_context(|| format!("{key} in {} is not a string", path.display()))?;
    Ok(Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    ))
}

pub(crate) fn remove_entry(path: &Path) -> std::io::Result<()> {
    match fs_err::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => fs_err::remove_dir_all(path),
        Ok(_) => fs_err::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Creates (or replaces) the staging parent directory for `staging` (and
/// ensures `staging_root`, when given, is an owner-only `0700` real directory)
/// with owner-only permissions (`0700` on Unix) and verifies it is a real
/// directory owned by the current effective user before anything is unpacked
/// or moved into it.
pub(crate) fn prepare_staging_dir(staging: &Path, staging_root: Option<&Path>) -> Result<PathBuf> {
    let directory = staging
        .parent()
        .with_context(|| format!("{} has no parent", staging.display()))?;
    if let Some(root) = staging_root {
        ensure_private_dir(root)?;
    } else if let Some(parent) = directory.parent()
        && !parent.as_os_str().is_empty()
    {
        fs_err::create_dir_all(parent)?;
    }
    remove_entry(directory).context("Removing previous update staging files")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(directory)
            .with_context(|| format!("Creating staging directory {}", directory.display()))?;
        verify_private_unix_dir(directory)?;
    }
    #[cfg(windows)]
    {
        crate::ipc::UserOnlySecurity::for_private_path()
            .and_then(|sec| sec.create_dir_all(directory))
            .with_context(|| {
                format!(
                    "Creating and protecting staging directory {}",
                    directory.display()
                )
            })?;
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs_err::create_dir(directory)?;
    }
    Ok(directory.to_owned())
}

#[cfg(unix)]
fn verify_private_unix_dir(directory: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = fs_err::symlink_metadata(directory)?;
    ensure!(
        !meta.file_type().is_symlink() && meta.file_type().is_dir(),
        "Staging path {} is not a real directory",
        directory.display()
    );
    let euid = rustix::process::geteuid().as_raw();
    ensure!(
        meta.uid() == euid,
        "Staging directory {} is owned by uid {}, expected {euid}",
        directory.display(),
        meta.uid()
    );
    fs_err::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn ensure_private_dir(directory: &Path) -> Result<()> {
    match fs_err::symlink_metadata(directory) {
        Ok(meta) => {
            ensure!(
                !meta.file_type().is_symlink() && meta.file_type().is_dir(),
                "Staging path {} is not a real directory",
                directory.display()
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = directory.parent()
                && !parent.as_os_str().is_empty()
            {
                fs_err::create_dir_all(parent)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(directory) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("Creating staging directory {}", directory.display())
                        });
                    }
                }
            }
            #[cfg(windows)]
            crate::ipc::UserOnlySecurity::for_private_path()
                .and_then(|sec| sec.create_dir_all(directory))
                .with_context(|| {
                    format!(
                        "Creating and protecting staging directory {}",
                        directory.display()
                    )
                })?;
            #[cfg(not(any(unix, windows)))]
            fs_err::create_dir_all(directory)?;
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Inspecting staging directory {}", directory.display()));
        }
    }
    #[cfg(windows)]
    crate::ipc::UserOnlySecurity::for_private_path()
        .and_then(|sec| sec.create_dir_all(directory))
        .with_context(|| format!("Protecting staging directory {}", directory.display()))?;
    #[cfg(unix)]
    verify_private_unix_dir(directory)?;
    Ok(())
}

/// Extracts a verified archive to `staging` (`Paths::staging`), replacing
/// anything there. The running app is never touched.
pub fn extract(bytes: &[u8], staging: &Path, staging_root: Option<&Path>) -> Result<()> {
    let directory = prepare_staging_dir(staging, staging_root)?;
    let extracted = (|| -> Result<()> {
        tar::Archive::new(GzDecoder::new(Cursor::new(bytes)))
            .unpack(&directory)
            .context("Extracting the verified River Pilot update")?;
        let mut entries = fs_err::read_dir(&directory)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.retain(|entry| !entry.file_name().as_encoded_bytes().starts_with(b"._"));
        ensure!(
            entries.len() == 1 && entries[0].path() == staging,
            "The River Pilot update must contain exactly one {}",
            staging.file_name().unwrap_or_default().to_string_lossy()
        );
        let staging_meta = fs_err::symlink_metadata(staging)?;
        ensure!(
            !staging_meta.file_type().is_symlink() && staging_meta.file_type().is_dir(),
            "The River Pilot update does not contain a real app bundle directory"
        );
        let exe_meta = fs_err::symlink_metadata(executable(staging)).ok();
        ensure!(
            exe_meta.is_some_and(|meta| meta.file_type().is_file()),
            "The River Pilot update does not contain a valid app bundle"
        );
        Ok(())
    })();
    if extracted.is_err() {
        let _ = remove_entry(&directory);
    }
    extracted
}

#[cfg(target_os = "windows")]
fn windows_executable_of(pid: u32) -> Option<PathBuf> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    };

    // SAFETY: opening a process for read-only image path inspection.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: `handle` is valid and `buf` holds `len` UTF-16 code units.
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &raw mut len) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    (ok != 0 && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

#[cfg(target_os = "windows")]
pub(crate) fn windows_paths_equal(a: &Path, b: &Path) -> bool {
    let normalize = |path: &Path| {
        let canon = crate::state::canonicalize_parent_and_name(path);
        let text = canon.to_string_lossy();
        let trimmed = text
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .or_else(|| text.strip_prefix(r"\\?\").map(str::to_owned))
            .unwrap_or_else(|| text.into_owned());
        trimmed.replace('/', "\\").to_ascii_lowercase()
    };
    normalize(a) == normalize(b)
}

#[cfg(target_os = "windows")]
fn windows_processes(executable: &Path) -> Vec<u32> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };

    // SAFETY: enumerating processes via Toolhelp32 snapshot.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return Vec::new();
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut pids = Vec::new();
    let mut ok = unsafe { Process32FirstW(snapshot, &raw mut entry) };
    while ok != 0 {
        let pid = entry.th32ProcessID;
        if let Some(image) = windows_executable_of(pid)
            && windows_paths_equal(&image, executable)
        {
            pids.push(pid);
        }
        ok = unsafe { Process32NextW(snapshot, &raw mut entry) };
    }
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    pids
}

#[cfg(target_os = "windows")]
fn windows_alive(pid: u32, executable: &Path) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, STILL_ACTIVE},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut exit_code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &raw mut exit_code) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok == 0 || exit_code != STILL_ACTIVE as u32 {
        return false;
    }
    windows_executable_of(pid).is_some_and(|image| windows_paths_equal(&image, executable))
}

#[cfg(target_os = "windows")]
fn windows_kill(pid: u32) {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess},
    };

    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if !handle.is_null() {
        unsafe {
            let _ = TerminateProcess(handle, 1);
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(target_os = "windows")]
fn launch_windows(app: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

    let program = executable(app);
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: the updated Windows app outlives the installer"
    )]
    Command::new(&program)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
        .spawn()
        .with_context(|| format!("Starting {}", program.display()))?;
    Ok(())
}

/// Deterministic hidden backup sibling used by the 3-rename non-Unix swap.
/// Placed beside `app` (same filesystem) with a fixed name derived solely from
/// `app` so crash recovery never trusts paths from an untrusted sidecar file.
pub fn swap_backup_path(app: &Path) -> Result<PathBuf> {
    let name = app
        .file_name()
        .with_context(|| format!("{} has no file name", app.display()))?;
    let mut backup_name = std::ffi::OsString::from(".");
    backup_name.push(name);
    backup_name.push(".swap-backup");
    Ok(app.with_file_name(backup_name))
}

/// Whether `app` has an unresolved non-Unix swap backup waiting for
/// [`recover_interrupted_swap`].
pub fn has_pending_swap_recovery(app: &Path) -> bool {
    swap_backup_path(app).is_ok_and(|backup| backup.symlink_metadata().is_ok())
}

/// Whether `path` positively identifies as a River Pilot bundle belonging to
/// this distribution flavor (carries valid River Pilot build metadata and is
/// not a foreign bundle or symlink). Unlike `foreign(path).is_none()`, this
/// returns `false` for unmarked/unrelated user directories so destructive
/// cleanup can never touch unidentified data.
#[cfg(any(not(unix), test))]
fn is_verified_ours(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
        && installed(path).is_some()
        && foreign(path).is_none()
}

/// Recovers any interrupted 3-rename non-Unix swap using ONLY trusted inputs
/// (`app`, its deterministic sibling [`swap_backup_path`], the installer's own
/// `trusted_staging` path, and optional durable transaction build ID):
/// - Refuses symlinks and foreign bundles on `app` or `backup`.
/// - Interrupted after Rename 1 (`!app` and `backup` exists): restores
///   `backup -> app` so the installed app is never left missing.
/// - Interrupted after Rename 2 (`app` exists, `backup` exists, `!trusted_staging`):
///   completes Rename 3 (`backup -> trusted_staging`) so the rollback bundle
///   sits in its recognized staging slot.
/// - Leftover backup when both `app` and `trusted_staging` exist: positively
///   verifies River Pilot bundle identity (`is_verified_ours`) before any
///   destructive removal — refusing foreign or unidentified contents untouched.
#[cfg(any(not(unix), test))]
pub fn recover_interrupted_swap(
    app: &Path,
    trusted_staging: &Path,
    expected_from: Option<&BuildId>,
) -> Result<()> {
    let backup = swap_backup_path(app)?;
    let Ok(backup_meta) = backup.symlink_metadata() else {
        return Ok(());
    };
    ensure!(
        !backup_meta.file_type().is_symlink(),
        "Refusing to recover symlinked swap backup {}",
        backup.display()
    );
    if let Some(other) = foreign(&backup) {
        bail!(
            "Refusing to recover foreign app ({other}) at swap backup {}",
            backup.display()
        );
    }

    let app_exists = app.symlink_metadata().is_ok();
    if app_exists && let Some(other) = foreign(app) {
        bail!(
            "Refusing to recover swap while foreign app ({other}) sits at {}",
            app.display()
        );
    }

    if !app_exists {
        fs_err::rename(&backup, app).with_context(|| {
            format!(
                "Recovering interrupted swap by restoring {} to {}",
                backup.display(),
                app.display()
            )
        })?;
        return Ok(());
    }

    let staging_exists = trusted_staging.symlink_metadata().is_ok();
    if !staging_exists {
        if let Some(parent) = trusted_staging.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = fs_err::create_dir_all(parent);
        }
        fs_err::rename(&backup, trusted_staging).with_context(|| {
            format!(
                "Completing interrupted swap by moving rollback {} to {}",
                backup.display(),
                trusted_staging.display()
            )
        })?;
        return Ok(());
    }

    // Both `app` and `trusted_staging` exist alongside `backup`. Positively
    // establish bundle ownership before any destructive removal so foreign or
    // unidentified user directories are never modified or deleted.
    if let Some(from) = expected_from
        && installed(&backup).as_ref() == Some(from)
        && installed(trusted_staging).as_ref() != Some(from)
    {
        ensure!(
            is_verified_ours(trusted_staging),
            "Refusing to replace unidentified or foreign directory at staging {}",
            trusted_staging.display()
        );
        fs_err::remove_dir_all(trusted_staging).with_context(|| {
            format!(
                "Clearing stale staging {} before restoring rollback {}",
                trusted_staging.display(),
                backup.display()
            )
        })?;
        fs_err::rename(&backup, trusted_staging).with_context(|| {
            format!(
                "Moving rollback {} to {}",
                backup.display(),
                trusted_staging.display()
            )
        })?;
    } else {
        ensure!(
            is_verified_ours(&backup),
            "Refusing to remove unidentified or foreign directory at swap backup {}",
            backup.display()
        );
        fs_err::remove_dir_all(&backup)
            .with_context(|| format!("Removing redundant swap backup {}", backup.display()))?;
    }
    Ok(())
}

/// Preserves NSIS's generated `uninstall.exe` inside the installed Windows
/// directory across in-place directory-replacement updates so Windows
/// Add/Remove Programs continues to find the uninstaller after an update or
/// rollback. Never follows symlinks or overwrites an existing staged file.
#[cfg(any(not(unix), test))]
fn preserve_windows_uninstaller(app: &Path, staged: &Path) -> Result<()> {
    let src = app.join("uninstall.exe");
    let dst = staged.join("uninstall.exe");
    if dst.symlink_metadata().is_ok() {
        return Ok(());
    }
    let Ok(meta) = src.symlink_metadata() else {
        return Ok(());
    };
    if !meta.file_type().is_file() {
        return Ok(());
    }
    let mut reader = std::fs::File::open(&src)
        .with_context(|| format!("Opening existing uninstaller {}", src.display()))?;
    if !reader.metadata()?.file_type().is_file() {
        return Ok(());
    }
    static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = staged.join(format!(
        "uninstall.exe.preserve-{}-{seq}",
        std::process::id()
    ));
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("Creating temporary uninstaller copy {}", tmp.display()))?;
    let copy_and_sync = std::io::copy(&mut reader, &mut writer)
        .and_then(|_| writer.sync_all())
        .with_context(|| format!("Copying {} to {}", src.display(), tmp.display()));
    drop(writer);
    if let Err(error) = copy_and_sync {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&tmp, &dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| {
            format!(
                "Committing preserved uninstaller {} -> {}",
                tmp.display(),
                dst.display()
            )
        });
    }
    Ok(())
}

/// Performs the recoverable 3-rename swap using `rename_fn` (injected in tests
/// to simulate failures/interruptions at any step).
#[cfg(any(not(unix), test))]
fn swap_three_step_with<F>(staged: &Path, app: &Path, mut rename_fn: F) -> Result<()>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    recover_interrupted_swap(app, staged, None)?;
    let backup = swap_backup_path(app)?;
    ensure!(
        backup.symlink_metadata().is_err(),
        "Cannot swap {} while unresolved swap backup {} still exists",
        app.display(),
        backup.display()
    );
    preserve_windows_uninstaller(app, staged)?;

    // Rename 1: move existing app aside to deterministic backup sibling.
    if let Err(error) = rename_fn(app, &backup) {
        return Err(anyhow::Error::from(error))
            .with_context(|| format!("Moving {} aside for swap", app.display()));
    }

    // Rename 2: move staged build into app. If this fails, explicitly restore
    // backup -> app and propagate any restore error while leaving `backup`
    // intact for `recover_interrupted_swap`.
    if let Err(swap_error) = rename_fn(staged, app) {
        match rename_fn(&backup, app) {
            Ok(()) => {
                return Err(anyhow::Error::from(swap_error)).with_context(|| {
                    format!("Moving {} into {}", staged.display(), app.display())
                });
            }
            Err(restore_error) => {
                bail!(
                    "Moving {} into {} failed ({swap_error}); restoring {} also failed ({restore_error}); backup retained at {} for recovery",
                    staged.display(),
                    app.display(),
                    app.display(),
                    backup.display()
                );
            }
        }
    }

    // Rename 3: move previous build from backup into staging rollback slot.
    // If this fails, `app` already holds the new build; `backup` stays at its
    // deterministic path so `recover_interrupted_swap` moves `backup -> staged`
    // on the next `settle`.
    if let Err(error) = rename_fn(&backup, staged) {
        return Err(anyhow::Error::from(error)).with_context(|| {
            format!(
                "Moving previous {} to {} (new app is installed; rollback retained at {} for recovery)",
                app.display(),
                staged.display(),
                backup.display()
            )
        });
    }

    Ok(())
}

/// Atomically exchanges two bundles: each path names the other's contents.
///
/// On Unix, uses `renameatx_np(RENAME_SWAP)` / `renameat2(RENAME_EXCHANGE)`.
/// On Windows, uses a recoverable 3-rename sequence backed by deterministic
/// [`swap_backup_path`] and [`recover_interrupted_swap`] so interruption or
/// failure at any rename never loses the installed app or rollback bundle.
/// Each rename waits up to ten seconds for a program Windows still holds.
pub fn swap(staged: &Path, app: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        renameat_with(CWD, staged, CWD, app, RenameFlags::EXCHANGE)
            .with_context(|| format!("Swapping {} with {}", staged.display(), app.display()))
    }
    #[cfg(not(unix))]
    {
        swap_three_step_with(staged, app, crate::state::move_folder)
    }
}

/// Moves a bundle into an empty app path, creating missing parent directories
/// when needed.
pub fn place(staged: &Path, app: &Path) -> Result<()> {
    ensure!(
        app.symlink_metadata().is_err(),
        "{} already exists",
        app.display()
    );
    if let Some(parent) = app.parent()
        && !parent.as_os_str().is_empty()
    {
        fs_err::create_dir_all(parent)?;
    }
    fs_err::rename(staged, app)?;
    Ok(())
}

/// The bundle `executable` runs from: the `.app` three levels up on macOS,
/// or on Linux the directory holding it and a `bundle.json`.
pub fn bundle_of(executable: &Path) -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        let bundle = executable
            .parent()
            .filter(|bundle| bundle.join(LINUX_INFO).is_file())
            .with_context(|| {
                format!(
                    "{} is not inside a River Pilot bundle",
                    executable.display()
                )
            })?;
        return Ok(bundle.to_owned());
    }
    let bundle = executable
        .ancestors()
        .nth(3)
        .filter(|bundle| {
            bundle
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
        .with_context(|| format!("{} is not inside an app bundle", executable.display()))?;
    Ok(bundle.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_values_are_read_from_the_bundle() {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("River Pilot.app");
        fs_err::create_dir_all(bundle.join("Contents")).unwrap();
        fs_err::write(
            bundle.join("Contents/Info.plist"),
            "<dict>\n\t<key>RiverPilotBuildID</key>\n\t<string>261002-deadbeef</string>\n\
             \t<key>Odd</key><string>a &amp; b</string>\n</dict>",
        )
        .unwrap();
        assert_eq!(
            plist_string(&bundle, "RiverPilotBuildID")
                .unwrap()
                .as_deref(),
            Some("261002-deadbeef")
        );
        assert_eq!(
            plist_string(&bundle, "Odd").unwrap().as_deref(),
            Some("a & b")
        );
        assert_eq!(plist_string(&bundle, "Missing").unwrap(), None);
        assert_eq!(plist_timestamp(&bundle, "RiverPilotBuildTimestamp"), None);

        fs_err::write(
            bundle.join("Contents/Info.plist"),
            "<dict>\n\t<key>RiverPilotBuildTimestamp</key>\n\t<string>1796740000</string>\n</dict>",
        )
        .unwrap();
        assert_eq!(
            plist_timestamp(&bundle, "RiverPilotBuildTimestamp"),
            Some(1_796_740_000)
        );

        fs_err::write(
            bundle.join("Contents/Info.plist"),
            "<dict>\n\t<key>RiverPilotBuildTimestamp</key>\n\t<integer>1796740123</integer>\n</dict>",
        )
        .unwrap();
        assert_eq!(
            plist_timestamp(&bundle, "RiverPilotBuildTimestamp"),
            Some(1_796_740_123)
        );

        fs_err::write(
            bundle.join("Contents/Info.plist"),
            "<dict>\n\t<key>RiverPilotBuildTimestamp</key>\n\t<string>0</string>\n</dict>",
        )
        .unwrap();
        assert_eq!(plist_timestamp(&bundle, "RiverPilotBuildTimestamp"), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn bundle_timestamp_reads_string_or_integer_and_handles_legacy_bundles() {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("River Pilot");
        fs_err::create_dir_all(&bundle).unwrap();
        fs_err::write(
            bundle.join(LINUX_INFO),
            serde_json::json!({
                "CFBundleIdentifier": BUNDLE_ID,
                "RiverPilotBuildID": "261204-138e26ef",
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(build_timestamp(&bundle), None);

        fs_err::write(
            bundle.join(LINUX_INFO),
            serde_json::json!({
                "CFBundleIdentifier": BUNDLE_ID,
                "RiverPilotBuildID": "261208-2a6597da",
                "RiverPilotBuildTimestamp": "1796740000",
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(build_timestamp(&bundle), Some(1_796_740_000));

        fs_err::write(
            bundle.join(LINUX_INFO),
            serde_json::json!({
                "CFBundleIdentifier": BUNDLE_ID,
                "RiverPilotBuildID": "261208-2a6597da",
                "RiverPilotBuildTimestamp": 1_796_740_999u64,
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(build_timestamp(&bundle), Some(1_796_740_999));

        fs_err::write(
            bundle.join(LINUX_INFO),
            serde_json::json!({
                "CFBundleIdentifier": BUNDLE_ID,
                "RiverPilotBuildID": "261208-2a6597da",
                "RiverPilotBuildTimestamp": 0,
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(build_timestamp(&bundle), None);
    }

    #[test]
    fn pgrep_patterns_match_only_the_bundle_executable() {
        let input = "/Applications/River Pilot.app/Contents/MacOS/river-pilot";
        assert_eq!(
            regex_escape(input),
            input
                .replace(' ', "\\ ")
                .replace('.', "\\.")
                .replace('-', "\\-")
        );
        assert_eq!(regex_escape("/a b+(c)"), "/a\\ b\\+\\(c\\)");
    }

    #[cfg(target_os = "linux")]
    fn linux_bundle(root: &Path, identifier: &str) -> PathBuf {
        let bundle = root.join("River Pilot");
        fs_err::create_dir_all(&bundle).unwrap();
        fs_err::write(
            bundle.join(LINUX_INFO),
            serde_json::json!({
                "CFBundleIdentifier": identifier,
                "RiverPilotBuildID": "261002-deadbeef",
                "RiverPilotVersion": "0.261002.0+deadbeef",
            })
            .to_string(),
        )
        .unwrap();
        bundle
    }

    /// A bundle is this app's to repair only when its record names this
    /// app, or it has no record at all.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_bundle_is_another_apps_only_by_its_identifier() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(foreign(&root.path().join("missing")), None);
        let ours = linux_bundle(&root.path().join("ours"), BUNDLE_ID);
        assert_eq!(foreign(&ours), None);
        let theirs = linux_bundle(&root.path().join("theirs"), "org.example.other");
        assert_eq!(foreign(&theirs).as_deref(), Some("org.example.other"));
        let unnamed = root.path().join("unnamed");
        fs_err::create_dir_all(&unnamed).unwrap();
        assert_eq!(foreign(&unnamed), None, "a bundle without its record");
        fs_err::write(unnamed.join(LINUX_INFO), "{}").unwrap();
        assert!(
            foreign(&unnamed).is_some(),
            "a record naming no identifier is not this app's"
        );
        fs_err::write(unnamed.join(LINUX_INFO), [0xff, 0xfe]).unwrap();
        assert!(foreign(&unnamed).is_some(), "nor one that does not read");
        // A bundle that cannot be looked into (unless this test runs as
        // root, which reads it anyway).
        use std::os::unix::fs::PermissionsExt;
        fs_err::set_permissions(&theirs, std::fs::Permissions::from_mode(0o000)).unwrap();
        if fs_err::metadata(theirs.join(LINUX_INFO)).is_err() {
            assert!(foreign(&theirs).is_some(), "an unsearchable bundle");
        }
        fs_err::set_permissions(&theirs, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_bundle_records_itself_in_bundle_json() {
        let root = tempfile::tempdir().unwrap();
        let bundle = linux_bundle(root.path(), BUNDLE_ID);
        assert_eq!(build(&bundle).unwrap().as_str(), "261002-deadbeef");
        assert_eq!(info_string(&bundle, "Missing").unwrap(), None);
        assert_eq!(
            bundle_of(&bundle.join("river-pilot-installer")).unwrap(),
            bundle
        );
        assert!(bundle_of(Path::new("/usr/bin/river-pilot-installer")).is_err());

        assert!(verify_linux_bundle(&bundle).is_err(), "no executables yet");
        for file in ["river-pilot", "river-pilot-installer"] {
            fs_err::write(bundle.join(file), "").unwrap();
        }
        verify_linux_bundle(&bundle).unwrap();
        let other = tempfile::tempdir().unwrap();
        let foreign = linux_bundle(other.path(), "com.example.other");
        for file in ["river-pilot", "river-pilot-installer"] {
            fs_err::write(foreign.join(file), "").unwrap();
        }
        assert!(verify_linux_bundle(&foreign).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_process_is_found_by_its_first_argument() {
        let executable = Path::new("/bin/sleep");
        let mut child = Command::new(executable).arg("30").spawn().unwrap();
        let found = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            linux_processes(executable)
                .iter()
                .any(|(pid, args)| *pid == child.id() && args[1] == "30")
        });
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(found);
    }

    #[cfg(unix)]
    #[test]
    fn extract_creates_an_owner_only_real_staging_directory() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let root = tempfile::tempdir().unwrap();
        let paths = crate::state::Paths::app(root.path().join("home"));
        let app = root.path().join(if cfg!(target_os = "macos") {
            "River Pilot.app"
        } else {
            "River Pilot"
        });
        let staging = paths.staging(&app);
        let staging_root = paths.staging_root();
        let staging_parent = staging.parent().unwrap();
        fs_err::create_dir_all(&staging_root).unwrap();

        // Pre-plant a symlink at the slot directory pointing to a decoy directory:
        // extract must remove the symlink without touching the target and create
        // a real 0700 directory owned by geteuid().
        let decoy = root.path().join("decoy");
        fs_err::create_dir_all(&decoy).unwrap();
        fs_err::write(decoy.join("keep"), "untouched").unwrap();
        fs_err::os::unix::fs::symlink(&decoy, staging_parent).unwrap();

        let source_root = root.path().join("src");
        let root_name = staging.file_name().unwrap().to_owned();
        let source_bundle = source_root.join(&root_name);
        let exe = executable(&source_bundle);
        fs_err::create_dir_all(exe.parent().unwrap()).unwrap();
        fs_err::write(&exe, "bin").unwrap();
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        tar.append_dir_all(&root_name, &source_bundle).unwrap();
        let archive = tar.into_inner().unwrap().finish().unwrap();

        extract(&archive, &staging, Some(&staging_root)).unwrap();
        let meta = fs_err::symlink_metadata(staging_parent).unwrap();
        assert!(!meta.file_type().is_symlink());
        assert!(meta.file_type().is_dir());
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        assert_eq!(meta.uid(), rustix::process::geteuid().as_raw());
        assert_eq!(
            fs_err::read_to_string(decoy.join("keep")).unwrap(),
            "untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prepare_staging_dir_hardens_root_rejects_symlinked_root_and_replaces_non_dirs() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let root = tempfile::tempdir().unwrap();
        let bundle_name = crate::state::staging_bundle_name();

        // 1. Symlinked staging_root (pointing to an existing dir) is refused without
        // modifying or tightening permissions on the target.
        let target = root.path().join("target");
        fs_err::create_dir_all(&target).unwrap();
        fs_err::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        fs_err::write(target.join("keep"), "untouched").unwrap();
        let symlink_root = root.path().join("symlink-root");
        fs_err::os::unix::fs::symlink(&target, &symlink_root).unwrap();
        let err = prepare_staging_dir(
            &symlink_root.join("slot").join(bundle_name),
            Some(&symlink_root),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("not a real directory"),
            "{err:#}"
        );
        assert_eq!(
            fs_err::symlink_metadata(&target)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert_eq!(
            fs_err::read_to_string(target.join("keep")).unwrap(),
            "untouched"
        );

        // 2. Dangling symlink at staging_root is also refused.
        let dangling_root = root.path().join("dangling-root");
        fs_err::os::unix::fs::symlink(root.path().join("missing-target"), &dangling_root).unwrap();
        let err = prepare_staging_dir(
            &dangling_root.join("slot").join(bundle_name),
            Some(&dangling_root),
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("not a real directory"),
            "{err:#}"
        );

        // 3. Existing 0755 staging_root is tightened to 0700, and a regular file
        // at the slot path is replaced with a 0700 real directory owned by euid.
        let real_root = root.path().join("real-root");
        fs_err::create_dir_all(&real_root).unwrap();
        fs_err::set_permissions(&real_root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let slot_dir = real_root.join("slot");
        fs_err::write(&slot_dir, b"stale file").unwrap();
        let staging = slot_dir.join(bundle_name);
        prepare_staging_dir(&staging, Some(&real_root)).unwrap();

        let root_meta = fs_err::symlink_metadata(&real_root).unwrap();
        assert_eq!(root_meta.permissions().mode() & 0o777, 0o700);
        let slot_meta = fs_err::symlink_metadata(&slot_dir).unwrap();
        assert!(!slot_meta.file_type().is_symlink());
        assert!(slot_meta.file_type().is_dir());
        assert_eq!(slot_meta.permissions().mode() & 0o777, 0o700);
        assert_eq!(slot_meta.uid(), rustix::process::geteuid().as_raw());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn executables_resolve_to_their_bundle() {
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/River Pilot.app/Contents/MacOS/river-pilot-installer"
            ))
            .unwrap(),
            Path::new("/Applications/River Pilot.app")
        );
        assert!(bundle_of(Path::new("/Users/me/.local/bin/river-pilot-installer")).is_err());
    }

    #[test]
    fn recoverable_three_step_swap_handles_every_interruption_without_sidecar_paths() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("River Pilot");
        let staged = dir.path().join("slot").join("River Pilot");
        let write_bundle = |path: &Path, identifier: &str, build_id: &str| {
            let version = format!("0.0.0+{build_id}.release");
            fs_err::create_dir_all(path.join("Contents/MacOS")).unwrap();
            fs_err::write(path.join("Contents/MacOS/river-pilot"), build_id).unwrap();
            fs_err::write(path.join("river-pilot"), build_id).unwrap();
            fs_err::write(path.join("river-pilot.exe"), build_id).unwrap();
            fs_err::write(
                path.join("Contents/Info.plist"),
                format!(
                    "<dict><key>CFBundleIdentifier</key><string>{identifier}</string>\
                     <key>RiverPilotBuildID</key><string>{build_id}</string>\
                     <key>RiverPilotVersion</key><string>{version}</string></dict>"
                ),
            )
            .unwrap();
            fs_err::write(
                path.join(LINUX_INFO),
                serde_json::json!({
                    "CFBundleIdentifier": identifier,
                    "RiverPilotBuildID": build_id,
                    "RiverPilotVersion": version,
                })
                .to_string(),
            )
            .unwrap();
        };
        let write_ver = |path: &Path, build_id: &str| write_bundle(path, BUNDLE_ID, build_id);
        let setup = |app_id: &str, staged_id: &str| {
            let _ = fs_err::remove_dir_all(&app);
            let _ = fs_err::remove_dir_all(&staged);
            if let Ok(b) = swap_backup_path(&app) {
                let _ = fs_err::remove_dir_all(b);
            }
            write_ver(&app, app_id);
            write_ver(&staged, staged_id);
        };
        let old = BuildId::parse("261120-aaaaaaaa").unwrap();
        let new = BuildId::parse("261121-bbbbbbbb").unwrap();

        // 1. Happy path: swaps cleanly, leaves no backup, and preserves NSIS `uninstall.exe`.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        fs_err::write(app.join("uninstall.exe"), b"nsis-uninstaller").unwrap();
        swap_three_step_with(&staged, &app, |from, to| std::fs::rename(from, to)).unwrap();
        assert_eq!(installed(&app), Some(new.clone()));
        assert_eq!(installed(&staged), Some(old.clone()));
        assert_eq!(
            fs_err::read(app.join("uninstall.exe")).unwrap(),
            b"nsis-uninstaller",
            "in-app update must preserve existing NSIS uninstall.exe in target"
        );
        assert_eq!(
            fs_err::read(staged.join("uninstall.exe")).unwrap(),
            b"nsis-uninstaller",
            "rollback slot retains previous uninstall.exe too"
        );
        assert!(!has_pending_swap_recovery(&app));

        // 2. Interruption after Rename 1 (app missing, backup holds old, staged holds new):
        //    recovery restores `app` using only trusted `(app, staged)` paths.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        let backup = swap_backup_path(&app).unwrap();
        fs_err::rename(&app, &backup).unwrap();
        assert!(!app.exists());
        assert!(has_pending_swap_recovery(&app));
        recover_interrupted_swap(&app, &staged, Some(&old)).unwrap();
        assert_eq!(installed(&app), Some(old.clone()));
        assert_eq!(installed(&staged), Some(new.clone()));
        assert!(!has_pending_swap_recovery(&app));

        // 3. Failure at Rename 2 where restore succeeds: app restored, no backup left.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        let mut step = 0usize;
        let err = swap_three_step_with(&staged, &app, |from, to| {
            step += 1;
            if step == 2 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "locked",
                ));
            }
            std::fs::rename(from, to)
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("locked"), "{err:#}");
        assert_eq!(installed(&app), Some(old.clone()));
        assert_eq!(installed(&staged), Some(new.clone()));
        assert!(!has_pending_swap_recovery(&app));

        // 4. Failure at Rename 2 AND restore fails: error reports BOTH failures,
        //    backup stays on disk, and later recovery restores `app`.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        let mut step = 0usize;
        let err = swap_three_step_with(&staged, &app, |from, to| {
            step += 1;
            if step == 2 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "swap-blocked",
                ));
            }
            if step == 3 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "restore-blocked",
                ));
            }
            std::fs::rename(from, to)
        })
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("swap-blocked") && msg.contains("restore-blocked"),
            "{msg}"
        );
        assert!(has_pending_swap_recovery(&app));
        recover_interrupted_swap(&app, &staged, Some(&old)).unwrap();
        assert_eq!(installed(&app), Some(old.clone()));
        assert!(!has_pending_swap_recovery(&app));

        // 5. Failure at Rename 3 / interruption after Rename 2 (app has new, backup has old,
        //    staged absent): recovery moves `backup -> staged`.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        let mut step = 0usize;
        let err = swap_three_step_with(&staged, &app, |from, to| {
            step += 1;
            if step == 3 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "rename3-blocked",
                ));
            }
            std::fs::rename(from, to)
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("rename3-blocked"), "{err:#}");
        assert_eq!(installed(&app), Some(new.clone()));
        assert!(has_pending_swap_recovery(&app));
        recover_interrupted_swap(&app, &staged, Some(&old)).unwrap();
        assert_eq!(installed(&app), Some(new.clone()));
        assert_eq!(installed(&staged), Some(old.clone()));
        assert!(!has_pending_swap_recovery(&app));

        // 6. Backup + both `app` and `staged` present (no journal needed):
        //    reconciles transaction rollback or clears redundant ours-only backup so
        //    subsequent swaps are never blocked.
        setup("261121-bbbbbbbb", "261122-cccccccc");
        write_ver(&backup, "261120-aaaaaaaa");
        recover_interrupted_swap(&app, &staged, Some(&old)).unwrap();
        assert_eq!(installed(&staged), Some(old.clone()));
        assert!(!has_pending_swap_recovery(&app));

        // Redundant backup when no transaction needs it is removed so next swap succeeds.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        write_ver(&backup, "261119-99999999");
        swap_three_step_with(&staged, &app, |from, to| std::fs::rename(from, to)).unwrap();
        assert_eq!(installed(&app), Some(new));
        assert_eq!(installed(&staged), Some(old.clone()));
        assert!(!has_pending_swap_recovery(&app));

        // Foreign app at `backup` is refused without moving or deleting anything.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        write_bundle(&backup, "com.example.other-app", "261120-aaaaaaaa");
        assert!(recover_interrupted_swap(&app, &staged, None).is_err());
        assert!(backup.exists(), "foreign backup must not be modified");

        // Unidentified/unmarked directory at `backup` is refused and NOT deleted.
        setup("261120-aaaaaaaa", "261121-bbbbbbbb");
        fs_err::create_dir_all(&backup).unwrap();
        fs_err::write(backup.join("user-data.txt"), "keep me").unwrap();
        assert!(recover_interrupted_swap(&app, &staged, None).is_err());
        assert_eq!(
            fs_err::read_to_string(backup.join("user-data.txt")).unwrap(),
            "keep me",
            "unidentified backup directory must never be deleted"
        );

        // Foreign bundle at `trusted_staging` is refused and NOT deleted even when
        // `backup` holds `expected_from`.
        setup("261121-bbbbbbbb", "261122-cccccccc");
        let _ = fs_err::remove_dir_all(&staged);
        write_bundle(&staged, "com.example.foreign", "261122-cccccccc");
        fs_err::write(staged.join("user-data.txt"), "foreign data").unwrap();
        write_ver(&backup, "261120-aaaaaaaa");
        assert!(recover_interrupted_swap(&app, &staged, Some(&old)).is_err());
        assert_eq!(
            fs_err::read_to_string(staged.join("user-data.txt")).unwrap(),
            "foreign data",
            "foreign staging directory must never be deleted"
        );
    }

    #[test]
    fn package_manager_reads_marker_and_ignores_missing_or_blank() {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("river-pilot");
        if cfg!(target_os = "macos") {
            fs_err::create_dir_all(bundle.join("Contents")).unwrap();
            assert_eq!(package_manager(&bundle), None);
            fs_err::write(
                bundle.join("Contents/Info.plist"),
                "<dict>\n\t<key>RiverPilotPackageManager</key>\n\t<string>   </string>\n</dict>",
            )
            .unwrap();
            assert_eq!(package_manager(&bundle), None);
            fs_err::write(
                bundle.join("Contents/Info.plist"),
                "<dict>\n\t<key>RiverPilotPackageManager</key>\n\t<string>deb</string>\n</dict>",
            )
            .unwrap();
            assert_eq!(package_manager(&bundle).as_deref(), Some("deb"));
        } else {
            fs_err::create_dir_all(&bundle).unwrap();
            assert_eq!(package_manager(&bundle), None);
            fs_err::write(
                bundle.join(LINUX_INFO),
                r#"{"CFBundleIdentifier":"ai.river.pilot","RiverPilotPackageManager":"   "}"#,
            )
            .unwrap();
            assert_eq!(package_manager(&bundle), None);
            fs_err::write(
                bundle.join(LINUX_INFO),
                r#"{"CFBundleIdentifier":"ai.river.pilot","RiverPilotPackageManager":"rpm"}"#,
            )
            .unwrap();
            assert_eq!(package_manager(&bundle).as_deref(), Some("rpm"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn extract_rejects_corrupt_truncated_and_symlinked_archives_without_leaving_staging() {
        use flate2::{Compression, write::GzEncoder};

        let root = tempfile::tempdir().unwrap();
        let staging_root = root.path().join("staging-root");
        let slot = staging_root.join("slot");
        let bundle_dir_name = if cfg!(target_os = "macos") {
            "River Pilot.app"
        } else {
            "River Pilot"
        };
        let staging = slot.join(bundle_dir_name);

        for bad in [&b""[..], &b"not-gzip"[..], &[0x1f, 0x8b, 0x08, 0x00, 0x00]] {
            assert!(extract(bad, &staging, Some(&staging_root)).is_err());
            assert!(
                fs_err::symlink_metadata(&slot).is_err(),
                "failed extract must remove half-extracted staging dir"
            );
        }

        let mut tar_buf = Vec::new();
        {
            let gz = GzEncoder::new(&mut tar_buf, Compression::fast());
            let mut builder = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_cksum();
            let exe_rel = executable(Path::new(bundle_dir_name));
            builder
                .append_link(&mut header, exe_rel, "/bin/sh")
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }
        assert!(extract(&tar_buf, &staging, Some(&staging_root)).is_err());
        assert!(fs_err::symlink_metadata(&slot).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn seeded_chaos_swap_failure_injection_preserves_recovery_invariants() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
        }

        let write_ver = |dir: &Path, id: &str| {
            fs_err::create_dir_all(dir).unwrap();
            if cfg!(target_os = "macos") {
                fs_err::create_dir_all(dir.join("Contents")).unwrap();
                fs_err::write(
                    dir.join("Contents/Info.plist"),
                    format!(
                        "<dict><key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string><key>RiverPilotBuildID</key><string>{id}</string></dict>"
                    ),
                )
                .unwrap();
            } else {
                fs_err::write(
                    dir.join(LINUX_INFO),
                    format!(r#"{{"CFBundleIdentifier":"{BUNDLE_ID}","RiverPilotBuildID":"{id}"}}"#),
                )
                .unwrap();
            }
        };

        let mut rng = Rng(0xbadc_0ffe_e123_4567);
        let old_id = BuildId::parse("261120-aaaaaaaa").unwrap();
        let new_id = BuildId::parse("261121-bbbbbbbb").unwrap();
        for round in 0..30usize {
            let root = tempfile::tempdir().unwrap();
            let app = root.path().join("river-pilot");
            let staged = root.path().join("staging").join("river-pilot");
            write_ver(&app, old_id.as_str());
            write_ver(&staged, new_id.as_str());

            let fail_at = ((rng.next() as usize) % 4) + 1;
            let calls = std::cell::Cell::new(0usize);
            let swapped = swap_three_step_with(&staged, &app, |from, to| {
                let n = calls.get() + 1;
                calls.set(n);
                if n == fail_at {
                    return Err(std::io::Error::other(format!("injected fail {round}/{n}")));
                }
                fs_err::rename(from, to)
            });

            if swapped.is_ok() {
                assert_eq!(installed(&app).as_ref(), Some(&new_id));
            } else {
                recover_interrupted_swap(&app, &staged, Some(&old_id)).unwrap();
                let current = installed(&app);
                assert!(
                    current.as_ref() == Some(&old_id) || current.as_ref() == Some(&new_id),
                    "round {round} (fail_at={fail_at}): unexpected app build {current:?}"
                );
                assert!(!has_pending_swap_recovery(&app));
            }
        }
    }

    #[test]
    fn release_build_parses_channel_and_rejects_dev_or_mismatched_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let write_meta = |app: &Path, version: &str, build_id: Option<&str>| {
            fs_err::create_dir_all(app).unwrap();
            if cfg!(target_os = "macos") {
                fs_err::create_dir_all(app.join("Contents")).unwrap();
                let id_xml = build_id
                    .map(|id| format!("<key>RiverPilotBuildID</key><string>{id}</string>"))
                    .unwrap_or_default();
                fs_err::write(
                    app.join("Contents/Info.plist"),
                    format!(
                        "<dict><key>RiverPilotVersion</key><string>{version}</string>{id_xml}</dict>"
                    ),
                )
                .unwrap();
            } else {
                let mut map = serde_json::Map::new();
                map.insert(
                    "RiverPilotVersion".to_owned(),
                    serde_json::Value::String(version.to_owned()),
                );
                if let Some(id) = build_id {
                    map.insert(
                        "RiverPilotBuildID".to_owned(),
                        serde_json::Value::String(id.to_owned()),
                    );
                }
                fs_err::write(
                    app.join(LINUX_INFO),
                    serde_json::Value::Object(map).to_string(),
                )
                .unwrap();
            }
        };

        let rel_app = dir.path().join("release.app");
        write_meta(&rel_app, "0.0.0+261231-c0f2653b", Some("261231-c0f2653b"));
        let rel = release_build(&rel_app).unwrap();
        assert_eq!(rel.id, BuildId::parse("261231-c0f2653b").unwrap());
        assert_eq!(rel.channel, crate::state::Channel::Release);

        let main_app = dir.path().join("main.app");
        write_meta(
            &main_app,
            "0.0.0+261231-c0f2653b.main",
            Some("261231-c0f2653b"),
        );
        let main = release_build(&main_app).unwrap();
        assert_eq!(main.id, BuildId::parse("261231-c0f2653b").unwrap());
        assert_eq!(main.channel, crate::state::Channel::Main);

        let dev_app = dir.path().join("dev.app");
        write_meta(&dev_app, "0.0.0-dev", None);
        assert!(release_build(&dev_app).is_err());

        let mismatch_app = dir.path().join("mismatch.app");
        write_meta(
            &mismatch_app,
            "0.0.0+261231-c0f2653b",
            Some("261231-aaaaaaaa"),
        );
        let err = release_build(&mismatch_app).unwrap_err().to_string();
        assert!(err.contains("disagrees"), "{err}");
    }
}
