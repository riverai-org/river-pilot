use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
pub use river_pilot_installer::Channel;
use river_pilot_installer::{Build, BuildId, Event, GoBack, Paths, Staged};
use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{debug, error, warn};

const CHECK_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const FIRST_CHECK: Duration = Duration::from_secs(20);
const AFTER_WAKE: Duration = Duration::from_secs(30);
const SCHEDULE_TICK: Duration = Duration::from_secs(60);
const APPLY_READY_TIMEOUT: Duration = Duration::from_secs(150);
/// How long the restart sequence's applying step waits for an update check
/// that runs just then.
const OPERATION_WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Updates {
    operation: tokio::sync::Mutex<()>,
    progress: Mutex<Progress>,
    loaded: AtomicBool,
    committed: AtomicBool,
    /// The status the window last got (`publish`), as JSON, so `refresh`
    /// sends only a change.
    published: Mutex<Option<String>>,
    /// The window's restart sequence's drain of its daemon (`restart_drain`),
    /// by the sequence's id: `install` takes it, `release_restart` drops
    /// it. `None` in the drain means no daemon runs to drain.
    held: tokio::sync::Mutex<Option<(u64, Option<crate::hub::RestartDrain>)>>,
}

#[derive(Default)]
struct Progress {
    phase: Phase,
    received: u64,
    total: Option<u64>,
    error: Option<String>,
    /// What failed with `error`.
    failed: Option<Failed>,
    /// Whether the check in progress has started downloading a build.
    downloading: bool,
}

/// What an update error is about, so the window can say so: the channel
/// check, the download or staging of a build it found, a restart into a
/// build, or something the installer recorded, such as a build that did
/// not start and was rolled back.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Failed {
    Check,
    Download,
    Restart,
    Install,
}

#[derive(Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    Staging,
    Ready,
    Installing,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Available {
    channel: Channel,
    build_id: String,
    notes: Option<String>,
    /// When the update was staged, in seconds since the epoch.
    staged_at: Option<u64>,
    /// An older build the user confirmed going back to (`go_back`).
    back: bool,
}

/// The selected channel's build, which a check left alone because it is
/// older than this one (`river_pilot_installer::Behind`): the window offers to go
/// back to it.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Behind {
    build_id: String,
}

/// When the installer moved the staged bundle into its directory on this
/// machine; the bundle's own times come from the archive.
fn staged_at(paths: &Paths, state: &river_pilot_installer::State) -> Option<u64> {
    let staged = state.staged.as_ref()?;
    let staging = paths.find_staged(&state.app(), &staged.build.id)?;
    let written = fs_err::metadata(staging.parent()?).ok()?.modified().ok()?;
    Some(
        written
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?
            .as_secs(),
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    current_build_id: String,
    development: bool,
    client_only: bool,
    /// Display name of a renamed side-by-side instance (for example `"River Pilot Test"`),
    /// omitted for the default installation.
    #[serde(skip_serializing_if = "Option::is_none")]
    instance_name: Option<String>,
    /// True when running from a renamed app bundle/binary that does not update
    /// itself (`own_copy`), so the main installation cannot be overwritten.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    renamed_instance: bool,
    /// System package manager owning this installation (for example `"deb"` or
    /// `"rpm"`), omitted for self-updating bundles.
    #[serde(skip_serializing_if = "Option::is_none")]
    package_manager: Option<String>,
    installed_channel: &'static str,
    channel: Channel,
    available: Option<Available>,
    /// The channel's older build, when nothing is staged.
    behind: Option<Behind>,
    phase: Phase,
    received: u64,
    total: Option<u64>,
    error: Option<String>,
    /// What `error` is about.
    failed: Option<Failed>,
}

/// Whether a build of `version` is a development build, never a signed
/// release (`0.0.0+<id>`, or `0.0.0+<id>.main` on the main channel): the
/// only kind that shows the dev-only Debug surfaces (`app::is_dev_build`).
pub(crate) fn development_version(version: &str) -> bool {
    Build::from_version(version).is_err()
}

/// This build, when it is a signed release; `None` for development builds.
fn signed(app: &AppHandle) -> Option<Build> {
    Build::from_version(&app.package_info().version.to_string()).ok()
}

pub fn installed_build(app: &AppHandle) -> Result<String> {
    Ok(signed(app).map_or_else(|| "Development".to_owned(), |build| build.id.to_string()))
}

/// Whether this process runs on a profile of its own whose app the
/// installer does not update: never the main app's, nor a renamed copy's
/// that updates itself (`own_copy`).
pub(crate) fn isolated_profile() -> bool {
    own_copy().is_none()
        && (std::env::var_os("RIVER_PILOT_HOME").is_some()
            || std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV).is_some()
            || river_pilot_core::instance::is_renamed())
}

/// A renamed copy that updates itself: its profile and its app bundle.
#[derive(Debug, PartialEq)]
struct OwnCopy {
    profile: PathBuf,
    app: PathBuf,
}

/// This process's renamed copy, when it updates itself: on a Mac, on the
/// profile its name gives it.
fn own_copy() -> Option<OwnCopy> {
    // After an update macOS opens the copy without this process's variables,
    // so on the profile its name alone gives it, never on one of these.
    let elsewhere = std::env::var_os("RIVER_PILOT_HOME").is_some()
        || std::env::var_os("XDG_DATA_HOME").is_some_and(|folder| !folder.is_empty());
    if !cfg!(target_os = "macos") || elsewhere {
        return None;
    }
    // Unset when a folder or hub override took the copy off its profile.
    let profile = std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV)
        .filter(|profile| !profile.is_empty())?;
    let name = river_pilot_core::instance::current_name()?;
    let app = copy_named(&std::env::current_exe().ok()?, &name)?;
    Some(OwnCopy {
        profile: profile.into(),
        app,
    })
}

/// The app bundle `executable` runs from, when that bundle itself carries
/// the copy's `name`. A copy that is a link has another app's bundle, which
/// is not the copy's to update.
fn copy_named(executable: &Path, name: &str) -> Option<PathBuf> {
    let app = river_pilot_installer::bundle_of(executable).ok()?;
    let real = fs_err::symlink_metadata(&app).is_ok_and(|app| app.is_dir());
    (real && app.file_stem()? == name).then_some(app)
}

/// The installer paths of the app this process runs from: a renamed copy's
/// own, or the main app's.
pub(crate) fn installer_paths() -> Result<Paths> {
    match own_copy() {
        Some(copy) => Paths::instance_from_env(&copy.profile, &copy.app),
        None => {
            ensure!(
                !isolated_profile(),
                "This River Pilot has no installer state of its own"
            );
            Paths::from_env()
        }
    }
}

/// The flags that keep the installer to this renamed copy; none for the
/// main app.
fn copy_flags() -> Vec<std::ffi::OsString> {
    own_copy().map_or_else(Vec::new, |copy| {
        vec![
            "--instance-home".into(),
            copy.profile.into(),
            "--app".into(),
            copy.app.into(),
        ]
    })
}

/// As a renamed copy starts, as `version`: settles an update left without
/// its installer (`river_pilot_installer::recover`). When that put the
/// previous build back, macOS opens it and this process ends.
#[cfg(target_os = "macos")]
pub(crate) fn recover_own_copy(version: &str) {
    if river_pilot_core::agent::hands_off() {
        return;
    }
    let (Some(copy), Ok(own)) = (own_copy(), Build::from_version(version)) else {
        return;
    };
    match installer_paths().and_then(|paths| river_pilot_installer::recover(&paths, &own.id)) {
        Ok(false) => return,
        Ok(true) => {}
        Err(error) => {
            error!(
                error = format!("{error:#}"),
                "looking for an update this copy did not finish"
            );
            return;
        }
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: open asks macOS to launch the restored build; it starts no process itself"
    )]
    let mut open = std::process::Command::new("/usr/bin/open");
    // A new instance: this process still counts as the one running.
    open.arg("-n").arg(&copy.app);
    let mut arguments = std::env::args_os().skip(1).peekable();
    if arguments.peek().is_some() {
        open.arg("--args").args(arguments);
    }
    let opened = open.status();
    let succeeded = opened.as_ref().is_ok_and(std::process::ExitStatus::success);
    if !succeeded {
        error!(?opened, "opening the restored River Pilot build");
    }
    // Also when that failed: the files here are the restored build's now.
    std::process::exit(i32::from(!succeeded))
}

/// System package manager owning the running bundle (`RiverPilotPackageManager`
/// in `bundle.json`), or `None` for self-updating bundles and dev builds.
fn package_manager() -> Option<String> {
    let executable = std::env::current_exe().ok()?;
    let bundle = river_pilot_installer::bundle_of(&executable).ok()?;
    river_pilot_installer::package_manager(&bundle)
}

fn enabled(app: &AppHandle) -> bool {
    signed(app).is_some()
        && !river_pilot_core::agent::hands_off()
        && !isolated_profile()
        && !crate::hub::client_only()
        && package_manager().is_none()
}

/// The `river-pilot-installer` beside this executable. Every run of the installer
/// starts here, so a client-only window never reaches one.
fn installer_program() -> Result<PathBuf> {
    ensure_local_installation()?;
    let executable = std::env::current_exe().context("Locating the River Pilot executable")?;
    let name = format!(
        "{}{}",
        river_pilot_core::flavor::current().installer.installer_name,
        std::env::consts::EXE_SUFFIX
    );
    Ok(executable.with_file_name(name))
}

/// The installer, for a run the window waits for (`adopt`, `stage`): in a
/// process group of its own, through the login PATH or, when that cannot
/// load, the inherited one. Adopting or staging an update must not depend
/// on working shell startup files.
async fn installer() -> Result<river_pilot_harness::environment::Grouped> {
    let program = installer_program()?;
    Ok(river_pilot_harness::environment::grouped(&program)
        .await
        .unwrap_or_else(|error| {
            warn!(
                error = format!("{error:#}"),
                "loading updater PATH failed; using inherited environment"
            );
            river_pilot_harness::environment::Grouped::new(program)
        }))
}

/// On Windows, copies `bundled` to the promoted installer path outside
/// `default_app()` (`%LOCALAPPDATA%\<slug>\installer\river-pilot-installer.exe`)
/// so `apply` can rename `River Pilot\` without hitting `ERROR_ACCESS_DENIED`
/// on its own executing binary image.
///
/// Hardened with `UserOnlySecurity`, nofollow reads, owner-only DACL checks,
/// random `CREATE_NEW` staging with `sync_all()`, and temp cleanup on failure.
#[cfg(windows)]
fn promoted_windows_installer(bundled: &Path) -> Result<PathBuf> {
    use river_pilot_installer::ipc::{
        UserOnlySecurity, is_nofollow_refused, open_disk_file_nofollow,
    };
    use std::io::{Read, Write};

    let target = Paths::from_env()?.installer();
    let parent = target
        .parent()
        .context("Promoted installer path has no parent directory")?;
    let security = UserOnlySecurity::for_private_path()
        .context("Building owner-only ACL for Windows installer directory")?;
    security.create_dir_all(parent).with_context(|| {
        format!(
            "Creating private Windows installer directory {}",
            parent.display()
        )
    })?;

    let mut src_file = open_disk_file_nofollow(bundled, true, false, false)
        .with_context(|| format!("Reading bundled installer {}", bundled.display()))?;
    let mut src = Vec::new();
    src_file
        .read_to_end(&mut src)
        .with_context(|| format!("Reading bundled installer {}", bundled.display()))?;

    let needs_copy = match open_disk_file_nofollow(&target, true, false, false) {
        Ok(mut dst_file) => {
            if UserOnlySecurity::verify_file_owner_only(&dst_file, &target).is_err() {
                // Earlier `adopt` (`state::write_atomic`) may have written this
                // file with inherited `%LOCALAPPDATA%` permissions (including
                // BUILTIN\Administrators). Never execute an unhardened copy;
                // replace it atomically below with a `UserOnlySecurity` file.
                true
            } else {
                let mut dst = Vec::new();
                dst_file
                    .read_to_end(&mut dst)
                    .with_context(|| format!("Reading promoted installer {}", target.display()))?;
                dst != src
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) if is_nofollow_refused(&error) => {
            return Err(error).with_context(|| {
                format!(
                    "Refusing symlinked or non-disk promoted installer {}",
                    target.display()
                )
            });
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Checking promoted installer {}", target.display()));
        }
    };

    if needs_copy {
        let mut temp_name = target
            .file_name()
            .context("Promoted installer path has no file name")?
            .to_os_string();
        temp_name.push(format!(".tmp-{}", uuid::Uuid::new_v4()));
        let temp = target.with_file_name(temp_name);
        let written = (|| -> Result<()> {
            let mut file = security
                .create_new_file(&temp)
                .with_context(|| format!("Creating staged Windows installer {}", temp.display()))?;
            file.write_all(&src)
                .with_context(|| format!("Writing staged Windows installer {}", temp.display()))?;
            file.sync_all()
                .with_context(|| format!("Syncing staged Windows installer {}", temp.display()))?;
            drop(file);
            fs_err::rename(&temp, &target).with_context(|| {
                format!(
                    "Promoting Windows installer {} to {}",
                    temp.display(),
                    target.display()
                )
            })?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs_err::remove_file(&temp);
        }
        written?;
    }
    Ok(target)
}

/// Stable working directory for `detached_installer`: on Windows, keep the
/// detached installer's CWD outside `default_app()` (in the promoted
/// installer's own directory) so an inherited "Start in" shortcut folder
/// inside `River Pilot\` cannot hold a directory handle that blocks the
/// update swap.
#[cfg(any(windows, test))]
fn detached_installer_working_dir(program: &Path) -> Option<PathBuf> {
    program.parent().map(Path::to_path_buf)
}

/// The installer for `apply`, which restarts River Pilot after the window exits,
/// so it outlives the window, in a process group of its own that nothing of
/// the window's ends: through the login PATH or, when that cannot load, the
/// inherited one.
async fn detached_installer() -> Result<tokio::process::Command> {
    let bundled = installer_program()?;
    #[cfg(windows)]
    let program = tokio::task::spawn_blocking(move || promoted_windows_installer(&bundled))
        .await
        .context("Joining Windows installer promotion task")??;
    #[cfg(not(windows))]
    let program = bundled;
    #[expect(
        clippy::disallowed_methods,
        reason = "detached: river-pilot-installer applies an update after the window exits, so it must outlive the window"
    )]
    let through_login = river_pilot_harness::environment::command(&program).await;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = through_login.unwrap_or_else(|error| {
        warn!(
            error = format!("{error:#}"),
            "loading updater PATH failed; using inherited environment"
        );
        detached_installer_inheriting_path(program.clone())
    });
    #[cfg(windows)]
    if let Some(dir) = detached_installer_working_dir(&program) {
        command.current_dir(dir);
    }
    Ok(command)
}

/// `detached_installer`'s command with this process's own PATH, for when the
/// login one cannot load.
#[expect(
    clippy::disallowed_methods,
    reason = "detached: river-pilot-installer applies an update after the window exits, so it must outlive the window"
)]
fn detached_installer_inheriting_path(program: PathBuf) -> tokio::process::Command {
    tokio::process::Command::new(program)
}

/// This launch's record while it is written. The lock is held until what
/// follows the record is written too, so the two never overlap.
pub struct LaunchRecord(tokio::sync::Mutex<Option<tauri::async_runtime::JoinHandle<()>>>);

/// Records this launch in the background before it can be marked healthy.
pub fn record_launch() -> LaunchRecord {
    if crate::hub::client_only()
        || river_pilot_core::agent::hands_off()
        || isolated_profile()
        || package_manager().is_some()
    {
        return LaunchRecord(tokio::sync::Mutex::new(None));
    }
    LaunchRecord::spawn(|| {
        let result = (|| {
            let executable = std::env::current_exe()?;
            let Ok(bundle) = river_pilot_installer::bundle_of(&executable) else {
                return Ok(());
            };
            let Ok(build) = river_pilot_installer::bundle_build(&bundle) else {
                return Ok(());
            };
            river_pilot_installer::record_launch(&installer_paths()?, &build, std::process::id())
        })();
        if let Err(error) = result {
            error!(
                error = format!("{error:#}"),
                "recording the River Pilot launch"
            );
        }
    })
}

impl LaunchRecord {
    fn spawn(record: impl FnOnce() + Send + 'static) -> Self {
        Self(tokio::sync::Mutex::new(Some(
            tauri::async_runtime::spawn_blocking(record),
        )))
    }

    /// Takes this launch of `build` back once its record is written
    /// (`river_pilot_installer::forget_launch`), for an app about to quit
    /// before its update controls load. One whose controls are loading is
    /// marked healthy instead: this returns once that is written.
    #[cfg(any(target_os = "macos", test))]
    async fn forget(&self, paths: Paths, build: BuildId) -> Result<()> {
        let mut record = self.0.lock().await;
        let Some(launch) = record.take() else {
            return Ok(());
        };
        launch
            .await
            .context("Waiting for the River Pilot launch record")?;
        tokio::task::spawn_blocking(move || {
            river_pilot_installer::forget_launch(&paths, &build, std::process::id())
        })
        .await
        .context("Taking the River Pilot launch back")?
    }

    /// Marks this launch of `build`, run from `bundle`, healthy once its
    /// record is written, however long that write takes, and returns whether
    /// it did. The record goes first, or it would overwrite the mark; and the
    /// wait has no deadline: a full fsync on a loaded Mac or a slow disk can
    /// take longer than any deadline, and a launch that gave up waiting would
    /// never be marked healthy, so the installer would roll a good build back
    /// (`river_pilot_installer::decide`). A mark that comes after the installer
    /// rolled this build back is dropped
    /// (`river_pilot_installer::mark_healthy_if_current`).
    async fn mark_healthy(&self, paths: Paths, bundle: PathBuf, build: BuildId) -> Result<bool> {
        let mut record = self.0.lock().await;
        let launch = record
            .take()
            .context("River Pilot launch health was already requested")?;
        launch
            .await
            .context("Waiting for the River Pilot launch record")?;
        tokio::task::spawn_blocking(move || {
            river_pilot_installer::mark_healthy_if_current(
                &paths,
                &bundle,
                &build,
                std::process::id(),
            )
        })
        .await
        .context("Writing the River Pilot launch health")?
    }
}

/// Takes this launch back before the app quits on purpose (`LaunchRecord::forget`).
#[cfg(target_os = "macos")]
pub async fn forget_launch(app: &AppHandle) {
    // As in `record_launch`: there is nothing to take back.
    if isolated_profile() {
        return;
    }
    let (Some(launch), Some(build)) = (app.try_state::<LaunchRecord>(), signed(app)) else {
        return;
    };
    let forgotten = async { launch.forget(installer_paths()?, build.id.clone()).await };
    if let Err(error) = forgotten.await {
        warn!(
            error = format!("{error:#}"),
            "taking back a River Pilot launch that only passed on a notification"
        );
    }
}

/// Whether the installer can no longer roll this launch back to an older
/// build. Until then the composer takes no edits: an older build cannot
/// read drafts saved in this build's format.
pub fn launch_committed(app: &AppHandle) -> bool {
    !enabled(app)
        || app
            .try_state::<Updates>()
            .is_some_and(|updates| updates.committed.load(Ordering::SeqCst))
}

fn commit_launch(app: &AppHandle) {
    app.state::<Updates>()
        .committed
        .store(true, Ordering::SeqCst);
    if let Err(error) = app.emit("river-pilot-launch-committed", ()) {
        error!(
            error = format!("{error:#}"),
            "announcing the committed launch"
        );
    }
}

/// The update controls loaded, which proves this build can update itself.
/// The installer keeps a new build only after this.
fn mark_loaded(app: &AppHandle) {
    let updates = app.state::<Updates>();
    if !enabled(app) || updates.loaded.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(build) = signed(app) else {
        return;
    };
    let configured = configured_channel();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let marked = async {
            let bundle = river_pilot_installer::bundle_of(&std::env::current_exe()?)?;
            let marked = app
                .state::<LaunchRecord>()
                .mark_healthy(installer_paths()?, bundle.clone(), build.id.clone())
                .await?;
            anyhow::Ok(marked.then_some(bundle))
        }
        .await;
        let bundle = match marked {
            Ok(Some(bundle)) => bundle,
            Ok(None) => {
                warn!(
                    build = %build.id,
                    "the installer rolled this River Pilot build back before its launch was recorded; the composer stays read-only"
                );
                return;
            }
            Err(error) => {
                error!(
                    error = format!("{error:#}"),
                    "writing the River Pilot launch health; the composer stays read-only until the installer settles this launch"
                );
                return;
            }
        };
        commit_launch(&app);
        let result = async {
            // Adoption may load a new self-healing agent, which checks at
            // once: unless the daemon's config is known to have automatic
            // updates on, adoption disables updates first, and the daemon
            // enables them again once it holds the setting
            // (`river_pilot_core::update_setting`). A renamed copy has no
            // agent to load.
            let copy = copy_flags();
            let disable = copy.is_empty() && disable_before_adopting(settled_setting().await);
            let mut command = installer().await?;
            command
                .arg("adopt")
                .args(&copy)
                .args(["--version", &build.version()]);
            if copy.is_empty() {
                command.arg("--app").arg(&bundle);
            }
            if disable {
                command.args(["--updates", "off"]);
            }
            if let Some(channel) = configured {
                command.args(["--channel", channel.name()]);
            }
            // Kept past its end: adopting may start a daemon.
            let output = match command
                .stdin(Stdio::null())
                .output(
                    Some(Duration::from_secs(300)),
                    river_pilot_harness::environment::Leftovers::Keep,
                )
                .await
            {
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                    bail!("river-pilot-installer adopt did not finish within 300s")
                }
                output => output?,
            };
            ensure!(
                output.status.success(),
                "river-pilot-installer adopt failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            error!(
                error = format!("{error:#}"),
                "setting up River Pilot self-healing updates"
            );
        }
        refresh(&app);
        report_foreign_launcher(&app);
    });
}

/// Says once, as a Needs-you card (`app::app_notice`), that the `river-pilot` command opens another
/// River Pilot app beside this one: `install.sh` and the installer leave it as it
/// is, so it does not open this one.
fn report_foreign_launcher(app: &AppHandle) {
    // The command is the main app's, never a renamed copy's.
    #[cfg(unix)]
    if own_copy().is_none() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let launcher = river_pilot_installer::launcher_path(std::path::Path::new(&home));
        if let Some((other, _)) = river_pilot_installer::foreign_launcher(&launcher) {
            warn!(launcher = %launcher.display(), app = %other.display(), "the river-pilot command opens another app");
            crate::app::app_notice(
                app,
                "The river-pilot command opens another app",
                &format!(
                    "{} opens {}, not this River Pilot, so River Pilot left it alone. If river-pilot should open this app, delete that file and run River Pilot's install script again.",
                    launcher.display(),
                    other.display()
                ),
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = app;
    }
}

/// The channel in `config.toml`.
fn configured_channel() -> Option<Channel> {
    river_pilot_core::config::load(&river_pilot_core::config::file())
        .ok()
        .and_then(|config| config.update_channel)
}

fn resolve_channel(
    installed: Option<&Build>,
    state_channel: Option<Channel>,
    configured: Option<Channel>,
) -> Channel {
    state_channel
        .filter(|_| installed.is_some())
        .or(configured)
        .or_else(|| installed.map(|build| build.channel))
        .unwrap_or_default()
}

fn selected_channel(app: &AppHandle, state: &river_pilot_installer::State) -> Channel {
    let installed = signed(app);
    resolve_channel(installed.as_ref(), state.channel, configured_channel())
}

fn installer_state(app: &AppHandle) -> Result<river_pilot_installer::State> {
    if crate::hub::client_only()
        || signed(app).is_none()
        || isolated_profile()
        || package_manager().is_some()
    {
        return Ok(river_pilot_installer::State::default());
    }
    river_pilot_installer::read_state(&installer_paths()?)
}

pub fn select_channel(app: &AppHandle, channel: Channel) -> Result<Status> {
    ensure_local_installation()?;
    let updates = app.state::<Updates>();
    {
        let _operation = updates
            .operation
            .try_lock()
            .context("Wait for the current update operation before switching channels")?;
        ensure!(
            updates.progress.lock().phase != Phase::Installing,
            "River Pilot is restarting to finish the update"
        );
        river_pilot_core::config::patch_file(
            &river_pilot_core::config::file(),
            json!({"updateChannel": channel}),
        )?;
        if signed(app).is_some() && !isolated_profile() {
            river_pilot_installer::set_channel(&installer_paths()?, channel)?;
        }
        *updates.progress.lock() = Progress::default();
    }
    publish(app)
}

pub fn status(app: &AppHandle) -> Result<Status> {
    let state = installer_state(app)?;
    let channel = selected_channel(app, &state);
    let current = signed(app);
    let client_only = crate::hub::client_only();
    let package_manager = package_manager();
    let staged_at =
        if client_only || current.is_none() || isolated_profile() || package_manager.is_some() {
            None
        } else {
            installer_paths()
                .ok()
                .and_then(|paths| staged_at(&paths, &state))
        };
    let go_back = state.go_back.clone();
    let available = state
        .staged
        .filter(|staged| {
            staged.build.channel == channel
                && Some(&staged.build) != current.as_ref()
                && installable(staged, go_back.as_ref(), channel, current.as_ref())
        })
        .map(|staged| Available {
            channel,
            build_id: staged.build.id.to_string(),
            notes: staged.notes,
            staged_at,
            back: go_back
                .as_ref()
                .is_some_and(|back| back.build == staged.build),
        });
    let behind = state
        .behind
        .filter(|behind| {
            available.is_none()
                && behind.channel.channel == channel
                && current
                    .as_ref()
                    .is_some_and(|current| current.id == behind.installed.id)
        })
        .map(|behind| Behind {
            build_id: behind.channel.id.to_string(),
        });
    let updates = app.state::<Updates>();
    let progress = updates.progress.lock();
    let phase = match progress.phase {
        Phase::Idle if available.is_some() => Phase::Ready,
        phase => phase,
    };
    let instance = river_pilot_core::instance::current();
    Ok(Status {
        current_build_id: installed_build(app)?,
        development: current.is_none(),
        client_only,
        instance_name: instance.as_ref().map(|i| i.display_name.clone()),
        renamed_instance: instance.is_some() && own_copy().is_none(),
        package_manager,
        installed_channel: current.map_or("dev", |build| build.channel.name()),
        channel,
        available,
        behind,
        phase,
        received: progress.received,
        total: progress.total,
        failed: if progress.error.is_some() {
            progress.failed
        } else if state.error.is_some() {
            Some(Failed::Install)
        } else {
            state.failed_check.as_ref().map(|_| Failed::Check)
        },
        error: progress
            .error
            .clone()
            .or(state.error)
            .or(state.failed_check),
    })
}

/// Whether the installer would install `staged` over `current`, so the
/// window offers it: a check found it newer than exactly this build, or
/// the user confirmed going back to it (`river_pilot_installer::Staged::over`,
/// `State::go_back`). Another build, such as an older one an earlier
/// installer staged, is never offered.
fn installable(
    staged: &Staged,
    go_back: Option<&GoBack>,
    channel: Channel,
    current: Option<&Build>,
) -> bool {
    current.is_some_and(|current| {
        staged.over.as_ref() == Some(&current.id)
            || go_back.is_some_and(|back| {
                back.build == staged.build
                    && back.build.channel == channel
                    && back.from == current.id
            })
    })
}

/// Cancels the go-back the user confirmed (`river_pilot_installer::cancel_go_back`):
/// the update dialog's **Stay on**.
pub fn cancel_go_back(app: &AppHandle) -> Result<Status> {
    ensure_enabled(app)?;
    let updates = app.state::<Updates>();
    {
        let _operation = updates
            .operation
            .try_lock()
            .context("Wait for the current update operation before cancelling the go-back")?;
        ensure!(
            updates.progress.lock().phase != Phase::Installing,
            "River Pilot is restarting to finish the update"
        );
        river_pilot_installer::cancel_go_back(&installer_paths()?)?;
    }
    publish(app)
}

/// `update_status` from the frontend: the update controls are on screen.
pub fn loaded_status(app: &AppHandle) -> Result<Status> {
    mark_loaded(app);
    status(app)
}

fn publish(app: &AppHandle) -> Result<Status> {
    let status = status(app)?;
    *app.state::<Updates>().published.lock() = serde_json::to_string(&status).ok();
    app.emit("river-pilot-update", &status)?;
    Ok(status)
}

/// Sends the window the update status when it changed since the window
/// last got it: the hourly heal stages builds too, and a build it staged
/// while this window is open reaches the window within a minute, as does
/// an error the installer recorded. The window shows a background failure
/// (`Status::failed`).
fn refresh(app: &AppHandle) {
    let status = match status(app) {
        Ok(status) => status,
        Err(error) => {
            debug!(
                error = format!("{error:#}"),
                "reading the River Pilot update status"
            );
            return;
        }
    };
    let json = serde_json::to_string(&status).ok();
    let updates = app.state::<Updates>();
    let changed = *updates.published.lock() != json;
    if changed {
        *updates.published.lock() = json;
        if let Err(error) = app.emit("river-pilot-update", &status) {
            debug!(%error, "publishing the River Pilot update status");
        }
    }
}

/// Checks the channel 20 seconds after launch, 30 seconds after the machine
/// wakes, and every `CHECK_INTERVAL` plus jitter, while the user has
/// automatic updates on (Settings → Privacy); off, it looks again each
/// minute and contacts nothing, and only **Check for updates** checks.
/// Consecutive failures back off up to `MAX_CHECK_INTERVAL`. A check stages
/// a new build; installing it always waits for **Restart**.
pub fn start(app: &AppHandle) {
    if !enabled(app) {
        return;
    }
    // The app's installer follows the automatic-update setting from here
    // too: on Linux this window may attach to a systemd daemon, which runs
    // from no app bundle and so keeps only its own installer in step.
    if let Ok(executable) = std::env::current_exe() {
        river_pilot_core::update_setting::follow(
            tauri::async_runtime::handle().inner(),
            executable,
        );
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        refresh(&app);
        let mut failures = 0;
        let mut due = Instant::now() + FIRST_CHECK;
        loop {
            let (wall, monotonic) = (SystemTime::now(), Instant::now());
            tokio::time::sleep(SCHEDULE_TICK.min(due.saturating_duration_since(monotonic))).await;
            let wall = SystemTime::now().duration_since(wall).unwrap_or_default();
            let monotonic = monotonic.elapsed();
            if slept(wall, monotonic) {
                debug!(
                    slept_s = (wall - monotonic).as_secs(),
                    "woke from sleep; checking for River Pilot updates soon"
                );
                due = due.min(Instant::now() + AFTER_WAKE);
            }
            refresh(&app);
            if Instant::now() < due {
                continue;
            }
            let checked = scheduled(crate::hub::automatic_updates(), || async {
                match check_automatic(&app).await {
                    Ok(CheckOutcome::Ok) => app.state::<Updates>().progress.lock().error.is_some(),
                    Ok(CheckOutcome::RateLimited) => true,
                    Err(error) => {
                        debug!(
                            error = format!("{error:#}"),
                            "automatic update check failed"
                        );
                        true
                    }
                }
            })
            .await;
            let Some(failed) = checked else {
                due = Instant::now() + SCHEDULE_TICK;
                continue;
            };
            failures = if failed { failures + 1 } else { 0 };
            let delay = next_check(failures, jitter());
            debug!(
                failures,
                next_s = delay.as_secs(),
                "scheduled the next River Pilot update check"
            );
            due = Instant::now() + delay;
        }
    });
}

/// The daemon's update setting once its config arrives, waiting at most a
/// minute; `None` if it has not arrived by then.
async fn settled_setting() -> Option<bool> {
    let mut wanted = river_pilot_core::update_setting::wanted();
    tokio::time::timeout(Duration::from_secs(60), wanted.wait_for(Option::is_some))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|setting| *setting)
}

/// Whether to disable the app's installer before adopting it: unless the
/// setting is known to be on.
fn disable_before_adopting(setting: Option<bool>) -> bool {
    setting != Some(true)
}

/// Runs a due automatic `check` only while the daemon's config, as it was
/// last sent (`automatic`), has automatic updates on; `None` when it did not
/// run, as before any config arrives. Returns whether the check failed.
async fn scheduled<F, C>(automatic: Option<bool>, check: C) -> Option<bool>
where
    C: FnOnce() -> F,
    F: std::future::Future<Output = bool>,
{
    if automatic != Some(true) {
        return None;
    }
    Some(check().await)
}

/// The delay before the next automatic check: `CHECK_INTERVAL`, doubled per
/// consecutive failure up to `MAX_CHECK_INTERVAL`, plus `jitter` (0..1) of a
/// fifth of that so a fleet does not read the channel at once.
fn next_check(failures: u32, jitter: f64) -> Duration {
    let base = CHECK_INTERVAL
        .saturating_mul(1 << failures.min(16))
        .min(MAX_CHECK_INTERVAL);
    base + base.mul_f64(jitter.clamp(0.0, 1.0) / 5.0)
}

/// Monotonic time stops while the machine sleeps; wall time does not.
fn slept(wall: Duration, monotonic: Duration) -> bool {
    wall > monotonic + SCHEDULE_TICK
}

fn jitter() -> f64 {
    uuid::Uuid::new_v4().as_u128() as f64 / u128::MAX as f64
}

enum CheckOutcome {
    Ok,
    RateLimited,
}

async fn check_automatic(app: &AppHandle) -> Result<CheckOutcome> {
    ensure_enabled(app)?;
    let updates = app.state::<Updates>();
    let Ok(_operation) = updates.operation.try_lock() else {
        return Ok(CheckOutcome::Ok);
    };
    let (_, outcome) = staging(app, None, true).await?;
    Ok(outcome)
}

pub async fn check(app: &AppHandle) -> Result<Status> {
    ensure_enabled(app)?;
    let updates = app.state::<Updates>();
    let Ok(_operation) = updates.operation.try_lock() else {
        return status(app);
    };
    let (status, _) = staging(app, None, false).await?;
    Ok(status)
}

/// Stages `build`, the selected channel's build older than this one, once
/// the user confirmed going back to it in the update dialog
/// (`stage --back`). Like any update, it installs only on **Restart**.
pub async fn go_back(app: &AppHandle, build: &str) -> Result<Status> {
    ensure_enabled(app)?;
    let build = BuildId::parse(build)?;
    let updates = app.state::<Updates>();
    let _operation = updates
        .operation
        .try_lock()
        .context("An update check is running; go back once it finishes")?;
    let (status, _) = staging(app, Some(&build), false).await?;
    Ok(status)
}

struct StageError {
    error: anyhow::Error,
    rate_limited: bool,
}

/// Computes the settled `Progress` and scheduler outcome for a finished check.
/// Automatic background checks skip quietly on GitHub rate limits (clearing
/// `error`/`failed` to avoid UI spam while signaling backoff to the scheduler);
/// manual checks surface the clean rate-limit message.
fn settle_check_progress(
    result: std::result::Result<(), StageError>,
    downloading: bool,
    automatic: bool,
) -> (Progress, CheckOutcome) {
    match result {
        Ok(()) => (Progress::default(), CheckOutcome::Ok),
        Err(stage_error) if automatic && stage_error.rate_limited => {
            debug!(
                error = format!("{:#}", stage_error.error),
                "automatic update check hit GitHub rate limit; skipping quietly and backing off"
            );
            (Progress::default(), CheckOutcome::RateLimited)
        }
        Err(stage_error) => {
            debug!(
                error = format!("{:#}", stage_error.error),
                "checking for River Pilot updates failed"
            );
            (
                Progress {
                    failed: Some(failed_in(downloading)),
                    error: Some(format!("{:#}", stage_error.error)),
                    ..Progress::default()
                },
                CheckOutcome::Ok,
            )
        }
    }
}

/// `check`, or `go_back` to `back`, under the caller's update operation.
async fn staging(
    app: &AppHandle,
    back: Option<&BuildId>,
    automatic: bool,
) -> Result<(Status, CheckOutcome)> {
    let updates = app.state::<Updates>();
    let channel = selected_channel(app, &installer_state(app)?);
    *updates.progress.lock() = Progress {
        phase: Phase::Checking,
        ..Progress::default()
    };
    publish(app)?;
    let result = match tokio::time::timeout(CHECK_TIMEOUT, stage(app, channel, back)).await {
        Ok(inner) => inner,
        Err(_) => Err(StageError {
            error: anyhow::anyhow!(
                "Checking for updates did not finish within {} minutes",
                CHECK_TIMEOUT.as_secs() / 60
            ),
            rate_limited: false,
        }),
    };
    let downloading = updates.progress.lock().downloading;
    let (progress, outcome) = settle_check_progress(result, downloading, automatic);
    *updates.progress.lock() = progress;
    Ok((publish(app)?, outcome))
}

/// What a failed check failed at: the download, or staging, of a build it
/// found once it had started downloading one; the channel check before.
fn failed_in(downloading: bool) -> Failed {
    if downloading {
        Failed::Download
    } else {
        Failed::Check
    }
}

async fn stage(
    app: &AppHandle,
    channel: Channel,
    back: Option<&BuildId>,
) -> std::result::Result<(), StageError> {
    let wrap = |error: anyhow::Error| StageError {
        error,
        rate_limited: false,
    };
    let mut command = installer().await.map_err(wrap)?;
    command
        .args(["stage", "--channel", channel.name()])
        .args(copy_flags());
    if let Some(back) = back {
        command.args(["--back", back.as_str()]);
    }
    // Its group is killed with it, however the window stops waiting.
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn(river_pilot_harness::environment::Leftovers::Kill)
        .context("Starting river-pilot-installer stage")
        .map_err(wrap)?;
    let stderr = child
        .take_stderr()
        .context("river-pilot-installer has no stderr")
        .map_err(wrap)?;
    let logs = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut last = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            debug!(line, "river-pilot-installer");
            last = line;
        }
        last
    });
    let stdout = child
        .take_stdout()
        .context("river-pilot-installer has no stdout")
        .map_err(wrap)?;
    let mut lines = BufReader::new(stdout).lines();
    let updates = app.state::<Updates>();
    let mut failure: Option<(String, bool)> = None;
    while let Some(line) = lines.next_line().await.map_err(|e| wrap(e.into()))? {
        let Ok(event) = serde_json::from_str::<Event>(&line) else {
            continue;
        };
        let phase = match event {
            Event::Checking => Phase::Checking,
            Event::Downloading { received, total } => {
                let mut progress = updates.progress.lock();
                progress.received = received;
                progress.total = total;
                progress.downloading = true;
                drop(progress);
                let _ = app.emit(
                    "river-pilot-update-progress",
                    json!({"received": received, "total": total}),
                );
                Phase::Downloading
            }
            Event::Staging => Phase::Staging,
            Event::Ready { .. } | Event::Current { .. } | Event::Behind { .. } => Phase::Idle,
            // The check stays where it was until `check` records the
            // failure with it, so the window never sees a settled status
            // without the error in between.
            Event::Failed {
                error,
                rate_limited,
            } => {
                failure = Some((error, rate_limited));
                continue;
            }
        };
        let changed = {
            let mut progress = updates.progress.lock();
            let changed = progress.phase != phase;
            progress.phase = phase;
            changed
        };
        if changed {
            publish(app).map_err(wrap)?;
        }
    }
    let status = child.wait().await.map_err(|e| wrap(e.into()))?;
    let last = logs.await.unwrap_or_default();
    if !status.success() {
        let (message, rate_limited) = failure.unwrap_or_else(|| {
            (
                format!("river-pilot-installer stage failed with {status}: {last}"),
                false,
            )
        });
        return Err(StageError {
            error: anyhow::anyhow!("{message}"),
            rate_limited,
        });
    }
    Ok(())
}

/// What `install` came to: handed the restart to the installer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum InstallOutcome {
    Restarting,
}

/// Fails unless `reviewed_build` on `reviewed_channel` is the staged update.
fn ensure_reviewed(app: &AppHandle, reviewed_build: &str, reviewed_channel: Channel) -> Result<()> {
    let current = status(app)?;
    ensure!(
        current.channel == reviewed_channel,
        "The update channel changed; check and review the update again"
    );
    let available = current
        .available
        .context("No staged update is available; check for updates again")?;
    ensure!(
        available.build_id == reviewed_build,
        "The available update changed from {reviewed_build} to {}; review it before installing",
        available.build_id
    );
    Ok(())
}

/// The draining step of the window's restart sequence (`restartSequence.ts`):
/// drains the window's daemon, so it starts no new turn, holds that drain
/// for sequence `id` until `install` takes it or `release_restart` drops
/// it, and says how many turns run under it. Fails, holding nothing, when
/// a daemon is there but cannot be drained.
pub async fn restart_drain(
    app: &AppHandle,
    id: u64,
    reviewed_build: &str,
    reviewed_channel: Channel,
) -> Result<u64> {
    ensure_enabled(app)?;
    ensure_reviewed(app, reviewed_build, reviewed_channel)?;
    let updates = app.state::<Updates>();
    let mut held = updates.held.lock().await;
    // A sequence the window ended without letting go, as when it reloaded.
    held.take();
    let drain = crate::hub::drain_for_restart().await?;
    let turns = drain.as_ref().map_or(0, |drain| drain.turns);
    *held = Some((id, drain));
    Ok(turns)
}

/// The waiting step: counts the turns running under sequence `id`'s drain
/// again, failing, and letting go, once that drain no longer holds.
pub async fn restart_turns(app: &AppHandle, id: u64) -> Result<u64> {
    let updates = app.state::<Updates>();
    let mut held = updates.held.lock().await;
    let Some((owner, drain)) = held.as_mut() else {
        bail!("The restart no longer holds new turns; restart again");
    };
    ensure!(
        *owner == id,
        "Another restart holds new turns; restart again"
    );
    let Some(drain) = drain else {
        return Ok(0);
    };
    let counted = drain.count().await;
    if counted.is_err() {
        held.take();
    }
    counted
}

/// Leaving the sequence: lets go of sequence `id`'s drain, or of any with
/// no `id` (a window that loaded holds no sequence), so the daemon starts
/// turns again.
pub async fn release_restart(app: &AppHandle, id: Option<u64>) {
    let updates = app.state::<Updates>();
    let mut held = updates.held.lock().await;
    if id.is_none() || held.as_ref().is_some_and(|(owner, _)| Some(*owner) == id) {
        held.take();
    }
}

/// Restarts into the reviewed build. With `sequence`, the applying step of
/// the window's restart sequence: it takes that sequence's drain and passes
/// it to an installer that holds its own drain before the window quits
/// (`apply`), counting the turns under it unless `interrupt` (Restart now)
/// skipped the wait. Without `sequence` (the update dialog's Restart),
/// running turns are interrupted, as the dialog says.
pub async fn install(
    app: &AppHandle,
    reviewed_build: &str,
    reviewed_channel: Channel,
    sequence: Option<u64>,
    interrupt: bool,
) -> Result<InstallOutcome> {
    ensure_enabled(app)?;
    let updates = app.state::<Updates>();
    // The sequence's restart waits out a background check that runs just
    // then; Restart in the dialog, which the user can press again, does not.
    let _operation = match sequence {
        Some(_) => tokio::time::timeout(OPERATION_WAIT, updates.operation.lock())
            .await
            .context("An update check is still running; restart again once it finishes")?,
        None => updates
            .operation
            .try_lock()
            .context("An update operation is already running")?,
    };
    let drain = match sequence {
        None => None,
        Some(id) => {
            let mut held = updates.held.lock().await;
            let (owner, drain) = held
                .take()
                .context("The restart no longer holds new turns; restart again")?;
            ensure!(
                owner == id,
                "Another restart holds new turns; restart again"
            );
            drain
        }
    };
    let mut drain = drain;
    ensure_reviewed(app, reviewed_build, reviewed_channel)?;
    if !interrupt && let Some(drain) = drain.as_mut() {
        let turns = drain.count().await?;
        ensure!(
            turns == 0,
            "{turns} turns started on river-pilot-daemon before the restart; restart again"
        );
    }
    updates.progress.lock().phase = Phase::Installing;
    publish(app)?;
    let result = apply(
        reviewed_build,
        drain.as_ref().map(|drain| drain.socket.as_path()),
        interrupt,
    )
    .await;
    if let Err(error) = result {
        *updates.progress.lock() = Progress {
            error: Some(format!("{error:#}")),
            failed: Some(Failed::Restart),
            ..Progress::default()
        };
        publish(app)?;
        return Err(error);
    }
    debug!(
        build_id = reviewed_build,
        "river-pilot-installer is restarting River Pilot"
    );
    // The installer holds its own drain from here (`apply`).
    drop(drain);
    // A renamed copy's daemon ends with its window; the new build starts its
    // own.
    crate::app::shutdown_isolated_daemon(app).await;
    crate::app::exit_cleanly(app, 0).await;
    Ok(InstallOutcome::Restarting)
}

/// Hands the restart to `river-pilot-installer apply`, which outlives this process,
/// and returns once it has taken over. With `drain`, the daemon's control
/// socket, the installer drains the daemon before it takes over, or fails
/// without taking over, and holds that drain until the daemon restarts or
/// it finishes; `interrupt` skips its running-turn count while keeping the
/// drain held.
async fn apply(build: &str, drain: Option<&Path>, interrupt: bool) -> Result<()> {
    let paths = installer_paths()?;
    #[cfg(windows)]
    river_pilot_installer::ipc::UserOnlySecurity::for_private_path()?
        .create_dir_all(&paths.root)?;
    #[cfg(not(windows))]
    fs_err::create_dir_all(&paths.root)?;
    let log = fs_err::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.log())?;
    let mut command = detached_installer().await?;
    command.args([
        "apply",
        "--pid",
        &std::process::id().to_string(),
        "--build",
        build,
    ]);
    command.args(copy_flags());
    if let Some(socket) = drain {
        command.arg("--drain").arg(socket);
    }
    if interrupt {
        command.arg("--interrupt");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log.into_file());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .context("Starting river-pilot-installer apply")?;
    let stdout = child
        .stdout
        .take()
        .context("river-pilot-installer has no stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    let line = tokio::time::timeout(APPLY_READY_TIMEOUT, lines.next_line())
        .await
        .with_context(|| {
            format!(
                "river-pilot-installer did not take over the restart within {}s",
                APPLY_READY_TIMEOUT.as_secs()
            )
        });
    match line {
        Ok(Ok(Some(line))) if line == "ready" => Ok(()),
        other => {
            let _ = child.start_kill();
            let status = child.wait().await?;
            bail!(
                "river-pilot-installer apply failed with {status} before restarting ({other:?}); details in {}",
                paths.log().display()
            )
        }
    }
}

fn ensure_local_installation() -> Result<()> {
    ensure!(
        !crate::hub::client_only(),
        "Client-only windows do not manage the local River Pilot installation"
    );
    ensure!(
        !river_pilot_core::instance::is_renamed() || own_copy().is_some(),
        "Updates are disabled on this renamed side-by-side instance so it cannot overwrite the main installation"
    );
    if let Some(pm) = package_manager() {
        bail!("Updates are managed by the system package manager ({pm})");
    }
    Ok(())
}

fn ensure_enabled(app: &AppHandle) -> Result<()> {
    ensure_local_installation()?;
    ensure!(
        !river_pilot_core::agent::hands_off() && !isolated_profile(),
        "Updates are disabled in test, background, and isolated-profile instances"
    );
    ensure!(
        signed(app).is_some(),
        "Development builds do not install release updates"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        future::{Future, poll_fn},
        sync::mpsc,
        task::Poll,
        time::{Duration, Instant},
    };

    use river_pilot_installer::{Build, BuildId, GoBack, Health, Paths, Staged};
    use tokio::{sync::oneshot, time::timeout};

    use super::{
        CHECK_INTERVAL, Channel, Failed, InstallOutcome, LaunchRecord, MAX_CHECK_INTERVAL,
        SCHEDULE_TICK, disable_before_adopting, failed_in, installable, next_check,
        resolve_channel, scheduled, slept,
    };

    /// The active update channel prefers the installer's persisted channel for
    /// signed builds, then `config.toml`, then the running build's channel, so
    /// installing a release-packaged DMG while configured on Main still tracks
    /// and reports Main.
    #[test]
    fn resolve_channel_prefers_persisted_channel_over_installed_build_channel() {
        let release_build = Build {
            id: BuildId::parse("261204-3289ca67").unwrap(),
            channel: Channel::Release,
        };
        let main_build = Build {
            id: BuildId::parse("261204-3289ca67").unwrap(),
            channel: Channel::Main,
        };
        // Exact DMG-replace mismatch: Release DMG installed while user tracks Main.
        assert_eq!(
            resolve_channel(
                Some(&release_build),
                Some(Channel::Main),
                Some(Channel::Main)
            ),
            Channel::Main
        );
        assert_eq!(
            resolve_channel(Some(&release_build), None, Some(Channel::Main)),
            Channel::Main
        );
        assert_eq!(
            resolve_channel(Some(&release_build), Some(Channel::Main), None),
            Channel::Main
        );
        // Reverse mismatch: Main build installed while user switched to Release.
        assert_eq!(
            resolve_channel(
                Some(&main_build),
                Some(Channel::Release),
                Some(Channel::Release)
            ),
            Channel::Release
        );
        // Unconfigured signed builds inherit their own channel.
        assert_eq!(
            resolve_channel(Some(&main_build), None, None),
            Channel::Main
        );
        assert_eq!(
            resolve_channel(Some(&release_build), None, None),
            Channel::Release
        );
        // Development builds ignore installer state and read config.toml (default Release).
        assert_eq!(
            resolve_channel(None, Some(Channel::Main), Some(Channel::Release)),
            Channel::Release
        );
        assert_eq!(
            resolve_channel(None, Some(Channel::Release), Some(Channel::Main)),
            Channel::Main
        );
        assert_eq!(
            resolve_channel(None, Some(Channel::Main), None),
            Channel::Release
        );
    }

    /// Only a build that is not a signed release shows the dev-only Debug
    /// surfaces: never a release, of either channel.
    #[test]
    fn only_a_development_build_shows_the_debug_surfaces() {
        assert!(super::development_version("0.0.0"));
        assert!(super::development_version("0.1.0-dev"));
        assert!(
            !super::development_version("0.0.0+261124-3f9c2a1e"),
            "a signed release never shows them"
        );
        assert!(
            !super::development_version("0.0.0+261124-3f9c2a1e.main"),
            "nor a main-channel release"
        );
    }

    /// The window offers a staged build only when the installer would
    /// install it over the running one.
    #[test]
    fn only_a_build_the_installer_would_install_is_offered() {
        let build = |id: &str, channel| Build {
            id: BuildId::parse(id).unwrap(),
            channel,
        };
        let running = build("261125-eb355e68", Channel::Main);
        let older = build("261120-5afec96b", Channel::Release);
        let staged = |over: Option<&str>| Staged {
            build: older.clone(),
            notes: None,
            directory: None,
            over: over.map(|over| BuildId::parse(over).unwrap()),
        };
        assert!(installable(
            &staged(Some("261125-eb355e68")),
            None,
            Channel::Release,
            Some(&running)
        ));
        assert!(!installable(
            &staged(None),
            None,
            Channel::Release,
            Some(&running)
        ));
        assert!(!installable(
            &staged(Some("261001-aaaaaaaa")),
            None,
            Channel::Release,
            Some(&running)
        ));
        let back = |build: Build, from: &str| GoBack {
            build,
            from: BuildId::parse(from).unwrap(),
        };
        assert!(installable(
            &staged(None),
            Some(&back(older.clone(), "261125-eb355e68")),
            Channel::Release,
            Some(&running)
        ));
        // A confirmation for another channel, or over another build, is not one.
        assert!(!installable(
            &staged(None),
            Some(&back(
                build("261120-5afec96b", Channel::Main),
                "261125-eb355e68"
            )),
            Channel::Release,
            Some(&running)
        ));
        assert!(!installable(
            &staged(None),
            Some(&back(older.clone(), "261001-aaaaaaaa")),
            Channel::Release,
            Some(&running)
        ));
        // Nor one once another channel is selected.
        assert!(!installable(
            &staged(None),
            Some(&back(older.clone(), "261125-eb355e68")),
            Channel::Main,
            Some(&running)
        ));
    }

    /// The window reads what a restart came to by these names
    /// (`RestartOutcome` in `updateInstall.ts`).
    #[test]
    fn install_outcomes_reach_the_window_by_name() {
        assert_eq!(
            serde_json::to_value(InstallOutcome::Restarting).unwrap(),
            serde_json::json!({"outcome": "restarting"})
        );
    }

    /// A check that failed before it started a download failed at the
    /// channel check; one that failed after, at the download or staging. The
    /// window reads which by these names (`UpdateStatus.failed`).
    #[test]
    fn a_failed_check_says_whether_it_failed_downloading() {
        assert_eq!(failed_in(false), Failed::Check);
        assert_eq!(failed_in(true), Failed::Download);
        assert_eq!(
            serde_json::to_value([
                Failed::Check,
                Failed::Download,
                Failed::Restart,
                Failed::Install
            ])
            .unwrap(),
            serde_json::json!(["check", "download", "restart", "install"])
        );
    }

    #[tokio::test]
    async fn a_client_only_launch_never_records_or_opens_the_installer() -> anyhow::Result<()> {
        if std::env::var_os("RIVER_PILOT_TEST_CLIENT_ONLY").is_some() {
            assert!(crate::hub::client_only());
            assert!(super::record_launch().0.try_lock().unwrap().is_none());
            assert!(super::ensure_local_installation().is_err());
            assert!(super::installer().await.is_err());
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        for command in [
            Some("[\"ssh\",\"shared-host\",\"river-pilot-daemon\",\"link\"]"),
            Some(""),
            None,
        ] {
            let mut child = tokio::process::Command::new(std::env::current_exe()?);
            child
                .args([
                    "--exact",
                    "update::tests::a_client_only_launch_never_records_or_opens_the_installer",
                    "--nocapture",
                ])
                .env_clear()
                .env("HOME", root.path())
                .env("RIVER_PILOT_CLIENT_ONLY", "1")
                .env("RIVER_PILOT_TEST_CLIENT_ONLY", "1")
                .kill_on_drop(true);
            if let Some(command) = command {
                child.env("RIVER_PILOT_HUB_COMMAND", command);
            }
            let output = child.output().await?;
            assert!(output.status.success(), "{output:?}");
        }
        assert_eq!(fs_err::read_dir(root.path())?.count(), 0);
        Ok(())
    }

    /// Only a bundle that carries the copy's own name is the copy's to
    /// update: never the app a link of that name leads to.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_renamed_copy_updates_only_its_own_bundle() {
        let root = tempfile::tempdir().unwrap();
        let executable = |app: &str| root.path().join(app).join("Contents/MacOS/river-pilot");
        let copy = executable("River Pilot Test.app");
        fs_err::create_dir_all(copy.parent().unwrap()).unwrap();
        let link = root.path().join("River Pilot Link.app");
        std::os::unix::fs::symlink(root.path().join("River Pilot Test.app"), &link).unwrap();
        assert_eq!(
            super::copy_named(&copy, "River Pilot Test"),
            Some(root.path().join("River Pilot Test.app"))
        );
        assert_eq!(super::copy_named(&copy, "River Pilot Link"), None);
        let linked = executable("River Pilot Link.app");
        assert_eq!(super::copy_named(&linked, "River Pilot Link"), None);
        assert_eq!(
            super::copy_named(&root.path().join("river-pilot"), "river-pilot"),
            None
        );
    }

    /// Run from its own bundle, a renamed copy updates itself on the profile
    /// its name gives it, and on no other.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_renamed_copy_updates_itself_only_on_its_own_profile() {
        const UPDATES: &str = "RIVER_PILOT_TEST_COPY_UPDATES";
        const PROFILE: &str = river_pilot_core::instance::INSTANCE_HOME_ENV;
        if let Ok(updates) = std::env::var(UPDATES) {
            let updates = updates == "yes";
            assert_eq!(super::own_copy().is_some(), updates);
            assert_eq!(super::isolated_profile(), !updates);
            assert_eq!(super::installer_paths().is_ok(), updates);
            assert_eq!(super::copy_flags().is_empty(), !updates);
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("River Pilot Test.app");
        let executable = app.join("Contents/MacOS/river-pilot");
        fs_err::create_dir_all(executable.parent().unwrap()).unwrap();
        fs_err::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let link = root.path().join("River Pilot Link.app");
        std::os::unix::fs::symlink(&app, &link).unwrap();
        for (name, profile, other, updates) in [
            ("River Pilot Test", PROFILE, "UNUSED", "yes"),
            ("River Pilot Test", PROFILE, "RIVER_PILOT_HOME", "no"),
            ("River Pilot Test", PROFILE, "XDG_DATA_HOME", "no"),
            // As the app leaves it when another override moved the profile.
            ("River Pilot Test", "UNUSED", "UNUSED", "no"),
            ("River Pilot Link", PROFILE, "UNUSED", "no"),
        ] {
            let from = root.path().join(format!("{name}.app"));
            let output = std::process::Command::new(from.join("Contents/MacOS/river-pilot"))
                .args(["--exact", "--nocapture"])
                .arg("update::tests::a_renamed_copy_updates_itself_only_on_its_own_profile")
                .env_clear()
                .env("HOME", root.path())
                .env(
                    river_pilot_core::instance::INSTANCE_ID_ENV,
                    river_pilot_core::instance::derive_id(name),
                )
                .env(river_pilot_core::instance::INSTANCE_NAME_ENV, name)
                .env(profile, root.path().join("profile"))
                .env(other, root.path().join("other"))
                .env(UPDATES, updates)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{name} {profile} {other}: {output:?}"
            );
            let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
            assert!(ran, "{name} {profile} {other}: {output:?}");
        }
    }

    #[tokio::test]
    async fn a_renamed_instance_never_records_or_opens_the_installer() -> anyhow::Result<()> {
        if std::env::var_os("RIVER_PILOT_TEST_RENAMED_INSTANCE").is_some() {
            assert!(river_pilot_core::instance::is_renamed());
            assert!(super::isolated_profile());
            assert!(super::record_launch().0.try_lock().unwrap().is_none());
            let error = super::ensure_local_installation().unwrap_err();
            assert!(
                format!("{error:#}").contains("renamed side-by-side"),
                "{error:#}"
            );
            assert!(super::installer().await.is_err());
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let id = river_pilot_core::instance::derive_id("River Pilot Test");
        let output = tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "update::tests::a_renamed_instance_never_records_or_opens_the_installer",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", root.path())
            .env(river_pilot_core::instance::INSTANCE_ID_ENV, &id)
            .env(
                river_pilot_core::instance::INSTANCE_NAME_ENV,
                "River Pilot Test",
            )
            .env("RIVER_PILOT_TEST_RENAMED_INSTANCE", "1")
            .kill_on_drop(true)
            .output()
            .await?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(fs_err::read_dir(root.path())?.count(), 0);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn installer_inherits_tool_path_for_gui_and_cli_launches() -> anyhow::Result<()> {
        use river_pilot_harness::fixture::executable;
        use tokio::process::Command;

        if let Ok(mode) = std::env::var("RIVER_PILOT_TEST_UPDATER_PATH") {
            if mode == "gui-local-stdio" {
                // The shipped Linux starter attaches over stdio to the local
                // systemd daemon, but still owns its app's installation.
                assert!(std::env::var_os("RIVER_PILOT_HUB_COMMAND").is_some());
                assert!(!crate::hub::client_only());
                super::ensure_local_installation()?;
            }
            if mode != "cli" {
                river_pilot_harness::environment::enable_login_shell();
            }
            let mut command = super::installer().await?;
            let output = command
                .args(["stage", "--channel", "release"])
                .output(None, river_pilot_harness::environment::Leftovers::Kill)
                .await?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout, b"stage\n--channel\nrelease\n");
            return Ok(());
        }

        let root = tempfile::tempdir()?;
        let app = root.path().join("river-pilot");
        // Relocate the test binary so the production lookup finds a fixture installer.
        assert!(
            Command::new("/bin/cp")
                .arg(std::env::current_exe()?)
                .arg(&app)
                .status()
                .await?
                .success()
        );
        executable(
            &root.path().join("river-pilot-installer"),
            "#!/bin/sh\nexec gh \"$@\"\n",
        )?;
        let bin = root.path().join("user tools");
        fs_err::create_dir(&bin)?;
        executable(&bin.join("gh"), "#!/bin/sh\nexec gh-helper \"$@\"\n")?;
        executable(&bin.join("gh-helper"), "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")?;
        let shell = root.path().join("shell");
        executable(
            &shell,
            "#!/bin/sh\nprintf '\\0RIVER_PILOT_PATH\\0%s\\0' \"$RIVER_PILOT_TEST_UPDATER_BIN:/usr/bin:/bin\"\n",
        )?;
        let missing_shell = root.path().join("missing-shell");
        let broken_shell = root.path().join("broken-shell");
        executable(&broken_shell, "#!/bin/sh\nexit 7\n")?;
        for (mode, path, shell) in [
            (
                "gui",
                std::ffi::OsStr::new("/usr/bin:/bin"),
                shell.as_os_str(),
            ),
            (
                "gui-local-stdio",
                std::ffi::OsStr::new("/usr/bin:/bin"),
                shell.as_os_str(),
            ),
            ("cli", bin.as_os_str(), missing_shell.as_os_str()),
            (
                "gui-missing-shell",
                bin.as_os_str(),
                missing_shell.as_os_str(),
            ),
            (
                "gui-broken-shell",
                bin.as_os_str(),
                broken_shell.as_os_str(),
            ),
        ] {
            let mut child = Command::new(&app);
            child
                .args([
                    "--exact",
                    "update::tests::installer_inherits_tool_path_for_gui_and_cli_launches",
                    "--nocapture",
                ])
                .env_clear()
                .env("HOME", root.path())
                .env("PATH", path)
                .env("SHELL", shell)
                .env("RIVER_PILOT_TEST_UPDATER_PATH", mode)
                .env("RIVER_PILOT_TEST_UPDATER_BIN", &bin)
                .kill_on_drop(true);
            if mode == "gui-local-stdio" {
                child.env(
                    "RIVER_PILOT_HUB_COMMAND",
                    "[\"/home/test/.local/share/river-pilot/daemon/current/river-pilot-daemon\",\"link\"]",
                );
            }
            let output = timeout(Duration::from_secs(15), child.output()).await??;
            assert!(
                output.status.success(),
                "{mode}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    /// Adoption never schedules a checking agent unless the setting is known
    /// to be on.
    #[test]
    fn the_installer_is_disabled_before_adoption_unless_checks_are_known_on() {
        assert!(disable_before_adopting(None));
        assert!(disable_before_adopting(Some(false)));
        assert!(!disable_before_adopting(Some(true)));
    }

    /// Off, or before the daemon's config arrives, a due automatic check
    /// contacts nothing; on, it runs.
    #[tokio::test]
    async fn no_automatic_check_runs_while_automatic_updates_are_off() {
        for automatic in [None, Some(false)] {
            let skipped = scheduled(automatic, || async {
                panic!("an automatic check ran with automatic updates {automatic:?}")
            })
            .await;
            assert_eq!(skipped, None);
        }
        assert_eq!(scheduled(Some(true), || async { true }).await, Some(true));
    }

    #[test]
    fn checks_every_fifteen_minutes_with_up_to_a_fifth_of_jitter() {
        assert_eq!(next_check(0, 0.0), CHECK_INTERVAL);
        assert_eq!(next_check(0, 0.5), Duration::from_secs(15 * 60 + 90));
        assert_eq!(next_check(0, 1.0), Duration::from_secs(18 * 60));
        assert_eq!(next_check(0, 7.0), next_check(0, 1.0));
        assert_eq!(next_check(0, -1.0), next_check(0, 0.0));
    }

    #[test]
    fn failures_back_off_to_four_hours() {
        let minutes: Vec<u64> = (0..6)
            .map(|failures| next_check(failures, 0.0).as_secs() / 60)
            .collect();
        assert_eq!(minutes, [15, 30, 60, 120, 240, 240]);
        assert_eq!(next_check(u32::MAX, 0.0), MAX_CHECK_INTERVAL);
        assert_eq!(next_check(u32::MAX, 1.0), MAX_CHECK_INTERVAL.mul_f64(1.2));
    }

    #[test]
    fn automatic_rate_limited_check_skips_quietly_and_signals_backoff() {
        let rate_limited = || {
            Err(super::StageError {
                error: anyhow::anyhow!("GitHub API rate limit exceeded; try again later"),
                rate_limited: true,
            })
        };
        // Automatic background check: zero UI error spam, but signals backoff
        // so the scheduler stretches the interval up to 4 hours.
        let (auto_progress, auto_outcome) =
            super::settle_check_progress(rate_limited(), false, true);
        assert_eq!(auto_progress.error, None);
        assert_eq!(auto_progress.failed, None);
        assert!(matches!(auto_outcome, super::CheckOutcome::RateLimited));

        // Manual "Check for updates": surfaces the clean one-line error.
        let (manual_progress, _) = super::settle_check_progress(rate_limited(), false, false);
        assert!(
            manual_progress
                .error
                .as_deref()
                .is_some_and(|e| e.contains("rate limit")),
            "{:?}",
            manual_progress.error
        );
        assert_eq!(manual_progress.failed, Some(Failed::Check));
    }

    #[test]
    fn a_wall_clock_jump_past_monotonic_time_is_a_wake() {
        let tick = SCHEDULE_TICK;
        assert!(!slept(tick, tick));
        assert!(!slept(tick + Duration::from_secs(5), tick));
        assert!(slept(Duration::from_secs(3 * 60 * 60), tick));
        assert!(!slept(Duration::ZERO, tick));
    }

    /// An app bundle of `build` in `root`, laid out for macOS and Linux both.
    fn bundle_of(root: &std::path::Path, build: &BuildId) -> std::path::PathBuf {
        let bundle = root.join("River Pilot.app");
        fs_err::create_dir_all(bundle.join("Contents")).unwrap();
        fs_err::write(
            bundle.join("Contents/Info.plist"),
            format!("<dict><key>RiverPilotBuildID</key><string>{build}</string></dict>"),
        )
        .unwrap();
        fs_err::write(
            bundle.join("bundle.json"),
            serde_json::json!({ "RiverPilotBuildID": build.to_string() }).to_string(),
        )
        .unwrap();
        bundle
    }

    #[tokio::test]
    async fn blocked_launch_record_returns_promptly_and_precedes_healthy_write() {
        for sample in 0..5 {
            let home = tempfile::tempdir().unwrap();
            let paths = Paths::new(home.path().to_owned());
            let build = BuildId::parse("261006-aaaaaaaa").unwrap();
            river_pilot_installer::record_launch(&paths, &build, std::process::id()).unwrap();
            let record_paths = paths.clone();
            let record_build = build.clone();
            let (release, blocked) = mpsc::channel();
            let (started, recording) = oneshot::channel();
            let before = Instant::now();
            let launch = LaunchRecord::spawn(move || {
                started.send(()).unwrap();
                blocked.recv().unwrap();
                river_pilot_installer::record_launch(
                    &record_paths,
                    &record_build,
                    std::process::id(),
                )
                .unwrap();
            });
            let dispatch = before.elapsed();
            recording.await.unwrap();
            let bundle = bundle_of(home.path(), &build);
            let mut healthy = Box::pin(launch.mark_healthy(paths.clone(), bundle, build.clone()));
            assert!(poll_fn(|cx| Poll::Ready(healthy.as_mut().poll(cx).is_pending())).await);
            let pending: Health =
                serde_json::from_slice(&fs_err::read(paths.health()).unwrap()).unwrap();
            assert!(!pending.healthy);
            assert_eq!(pending.launches, 1);
            release.send(()).unwrap();
            assert!(healthy.await.unwrap());
            let health: Health =
                serde_json::from_slice(&fs_err::read(paths.health()).unwrap()).unwrap();
            assert!(health.healthy);
            assert_eq!(health.launches, 2);
            assert_eq!(health.build, build);
            assert_eq!(health.pid, std::process::id());
            eprintln!(
                "launch_record sample={sample} dispatch_us={}",
                dispatch.as_micros()
            );
        }
    }

    /// A launch record whose write outlasts any deadline (a full fsync on a
    /// loaded Mac or a slow disk) still ends in the health mark, once it is
    /// written: the installer rolls back a build that never marks itself
    /// healthy, so a slow write may delay the mark but never lose it. An
    /// hour of paused time passes while the record is still being written.
    #[tokio::test(start_paused = true)]
    async fn a_slow_launch_record_still_marks_the_launch_healthy() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::new(home.path().to_owned());
        let build = BuildId::parse("261006-aaaaaaaa").unwrap();
        let record_paths = paths.clone();
        let record_build = build.clone();
        let (release, blocked) = mpsc::channel::<()>();
        let launch = LaunchRecord::spawn(move || {
            blocked.recv().unwrap();
            river_pilot_installer::record_launch(&record_paths, &record_build, std::process::id())
                .unwrap();
        });
        let healthy =
            launch.mark_healthy(paths.clone(), bundle_of(home.path(), &build), build.clone());
        tokio::pin!(healthy);
        tokio::select! {
            result = &mut healthy => panic!("the health mark ended before the launch was recorded: {result:?}"),
            () = tokio::time::sleep(Duration::from_secs(60 * 60)) => {}
        }
        assert!(
            !paths.health().exists(),
            "nothing is marked before the record"
        );
        release.send(()).unwrap();
        assert!(healthy.await.unwrap());
        let health: Health =
            serde_json::from_slice(&fs_err::read(paths.health()).unwrap()).unwrap();
        assert!(health.healthy);
        assert_eq!(health.launches, 1);
        assert_eq!(health.build, build);
    }

    /// A launch whose bundle no longer holds its build (the installer rolled
    /// it back before the launch was recorded) is not marked healthy, and
    /// the window does not commit it.
    #[tokio::test]
    async fn a_launch_rolled_back_before_its_mark_is_not_marked() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::new(home.path().to_owned());
        let build = BuildId::parse("261006-aaaaaaaa").unwrap();
        let previous = BuildId::parse("261005-ffffffff").unwrap();
        let bundle = bundle_of(home.path(), &previous);
        let record_paths = paths.clone();
        let record_build = build.clone();
        let launch = LaunchRecord::spawn(move || {
            river_pilot_installer::record_launch(&record_paths, &record_build, std::process::id())
                .unwrap();
        });
        assert!(
            !launch
                .mark_healthy(paths.clone(), bundle, build)
                .await
                .unwrap()
        );
        let health: Health =
            serde_json::from_slice(&fs_err::read(paths.health()).unwrap()).unwrap();
        assert!(!health.healthy);
    }

    #[tokio::test]
    async fn a_launch_taken_back_leaves_no_record() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::new(home.path().to_owned());
        let build = BuildId::parse("261006-aaaaaaaa").unwrap();
        let launch = {
            let (paths, build) = (paths.clone(), build.clone());
            LaunchRecord::spawn(move || {
                river_pilot_installer::record_launch(&paths, &build, std::process::id()).unwrap();
            })
        };
        launch.forget(paths.clone(), build).await.unwrap();
        assert!(!paths.health().exists());
    }

    /// The app quits once `forget` returns, so a mark under way lands first.
    #[tokio::test]
    async fn taking_a_launch_back_waits_for_the_mark_under_way() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::new(home.path().to_owned());
        let build = BuildId::parse("261006-aaaaaaaa").unwrap();
        let bundle = bundle_of(home.path(), &build);
        let (write, record) = std::sync::mpsc::channel();
        let launch = {
            let (paths, build) = (paths.clone(), build.clone());
            LaunchRecord::spawn(move || {
                record.recv().unwrap();
                river_pilot_installer::record_launch(&paths, &build, std::process::id()).unwrap();
            })
        };
        let (marked, healthy, ()) = tokio::join!(
            launch.mark_healthy(paths.clone(), bundle, build.clone()),
            async {
                launch.forget(paths.clone(), build.clone()).await.unwrap();
                let health = fs_err::read(paths.health()).unwrap_or_default();
                serde_json::from_slice::<serde_json::Value>(&health)
                    .is_ok_and(|health| health["healthy"] == true)
            },
            async { write.send(()).unwrap() },
        );
        assert!(marked.unwrap());
        assert!(healthy, "forget returned before the mark was written");
    }

    #[tokio::test]
    async fn failed_launch_task_does_not_write_healthy_state() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::new(home.path().to_owned());
        let build = BuildId::parse("261006-aaaaaaaa").unwrap();
        let launch = LaunchRecord::spawn(|| panic!("launch worker failed"));
        let result = launch
            .mark_healthy(paths.clone(), bundle_of(home.path(), &build), build)
            .await;
        assert!(result.is_err());
        assert!(!paths.health().exists());
    }

    #[test]
    fn detached_installer_working_dir_stays_outside_default_app() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::app(home.path().to_owned());
        let promoted = paths.installer();
        let cwd =
            super::detached_installer_working_dir(&promoted).expect("installer has a parent dir");
        assert_eq!(cwd, promoted.parent().unwrap());
        assert!(
            !cwd.starts_with(paths.default_app()),
            "detached installer CWD ({}) must not sit inside default_app ({})",
            cwd.display(),
            paths.default_app().display()
        );
    }
}
