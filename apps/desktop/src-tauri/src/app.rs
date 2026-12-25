use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use river_pilot_core::app::Launch;
#[cfg(target_os = "macos")]
use river_pilot_core::keybindings;
use river_pilot_core::{
    action::Action, link::Link, log::Seq, notify::NotificationTarget, session::Request,
};
use serde_json::{Value, json};
#[cfg(target_os = "macos")]
use tauri::menu::{
    AboutMetadata, MenuBuilder, MenuItem, MenuItemBuilder, PredefinedMenuItem, Submenu,
    SubmenuBuilder,
};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tracing::{debug, error, info, warn};
use tracing_subscriber::util::SubscriberInitExt;

use crate::platform::{TauriEvents, TauriPlatform};

/// The window's session with the daemon on this machine, which answers
/// every request: for its own threads itself, for a peer's by forwarding.
pub struct Hub(pub Arc<Link>);

/// How long the desktop waits for the browser to finish a sign-in it relays
/// to an attached daemon.
///
/// Kept under the no-artificial-limits rule (confirmed by the maintainer,
/// 2026-11-24): a browser sign-in left unfinished expires after 10 minutes, so
/// a stale one cannot complete later.
const SIGN_IN_RELAY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(600);

/// ChatGPT's sign-in relay, in a build with that sign-in
/// (`RIVER_PILOT_PROVIDER_SIGNIN`).
#[cfg(river_pilot_chatgpt_sign_in)]
static CHATGPT_RELAY: std::sync::LazyLock<river_pilot_core::chatgpt::Relay> =
    std::sync::LazyLock::new(river_pilot_core::chatgpt::Relay::default);

/// The OAuth sign-ins this desktop relays, one per account.
static SIGN_IN_RELAYS: std::sync::LazyLock<river_pilot_core::oauth::Relays> =
    std::sync::LazyLock::new(river_pilot_core::oauth::Relays::default);

struct StartupFailed;

/// Set once the process has committed to exiting so destroying its windows
/// during teardown does not re-trigger `ExitRequested`'s draft-save prompt.
#[derive(Default)]
struct Quitting(AtomicBool);

fn is_quitting(app: &tauri::AppHandle) -> bool {
    app.try_state::<Quitting>()
        .is_some_and(|quitting| quitting.0.load(Ordering::Acquire))
}

fn should_hide_on_close(quitting: bool) -> bool {
    !quitting
}

/// On Linux and Windows (where the frameless window has no native menu bar), closing before
/// `App` has mounted exits cleanly instead of hiding an unrecoverable startup shell.
#[cfg(any(not(target_os = "macos"), test))]
fn should_quit_unloaded_on_close(quitting: bool, loaded: bool) -> bool {
    !quitting && !loaded
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExitDecision {
    /// Let Tauri proceed with exit (for example `app.exit(code)`).
    Allow,
    /// Keep the event loop alive while `exit_cleanly` finishes tearing down
    /// windows before calling `app.exit(code)`.
    HoldForTeardown,
    /// Ask the window to flush drafts and confirm before invoking `quit`.
    PromptWindow,
}

fn exit_decision(quitting: bool, has_hub: bool, loaded: bool, code: Option<i32>) -> ExitDecision {
    if code.is_some() {
        return ExitDecision::Allow;
    }
    if quitting {
        return ExitDecision::HoldForTeardown;
    }
    if has_hub && loaded {
        ExitDecision::PromptWindow
    } else {
        ExitDecision::Allow
    }
}

struct StartupWindow {
    ready: Mutex<bool>,
    loaded: Mutex<bool>,
    started: std::time::Instant,
    launch_path: Mutex<Option<PathBuf>>,
    /// The backend's start, once it succeeded: a start that failed is tried
    /// again at the next ask, as after a deletion of local history that held
    /// the daemon up.
    initialized: tokio::sync::OnceCell<u64>,
}

#[tauri::command]
fn frontend_ready(app: tauri::AppHandle, dark: bool) -> Result<u64, String> {
    let startup = app.state::<StartupWindow>();
    *startup.loaded.lock() = false;
    crate::frame_keys::set_listener_ready(false);
    let mut ready = startup.ready.lock();
    if *ready || app.try_state::<StartupFailed>().is_some() {
        return Ok(startup.started.elapsed().as_millis() as u64);
    }
    let window = app
        .get_webview_window("main")
        .ok_or("Main window is missing")?;
    let shade = if dark { 28 } else { 255 };
    window
        .set_background_color(Some(tauri::window::Color(shade, shade, shade, 255)))
        .map_err(|error| format!("Setting startup window background: {error}"))?;
    window
        .show()
        .map_err(|error| format!("Showing startup window: {error}"))?;
    *ready = true;
    debug!(
        elapsed_ms = startup.started.elapsed().as_millis(),
        "startup UI committed; window revealed"
    );
    drop(ready);
    if !river_pilot_core::agent::hands_off() {
        focus(&app);
    }
    Ok(startup.started.elapsed().as_millis() as u64)
}

#[tauri::command]
fn startup_migration() -> Option<serde_json::Value> {
    crate::hub::legacy_migration()
}

/// Whether a two-finger sideways scroll goes Back or Forward: the system
/// "Swipe between pages" setting, as AppKit reads it. The window does the
/// swipe itself (`swipeNavigation.ts`). WebKit's own back-forward gesture
/// stays off, as WKWebView has it by default: it slides
/// the whole page aside to a picture of the page before, which River Pilot's
/// history, all in one page, never has, so it showed a blank sheet and could
/// stop halfway. A swipe over a preview frame reaches the window through the
/// preview's isolated world (`page_preview.rs`).
#[tauri::command]
fn swipe_between_pages() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_app_kit::NSEvent::isSwipeTrackingFromScrollEventsEnabled()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[tauri::command]
fn startup_daemon_starting() -> bool {
    crate::hub::daemon_starting()
}

/// What the window's daemon, starting, waits for (`hub::daemon_waiting`).
#[tauri::command]
async fn daemon_waiting() -> Option<String> {
    crate::hub::daemon_waiting().await
}

/// Starts this machine's daemon if none answers, as at launch.
#[tauri::command]
async fn ensure_daemon() -> Result<(), String> {
    crate::hub::ensure()
        .await
        .map_err(|error| format!("{error:#}"))
}

/// The deletion of local history's record, and whether the daemon answers
/// (`hub::history_state`).
#[tauri::command]
async fn history_state() -> Result<serde_json::Value, String> {
    crate::hub::history_state()
        .await
        .map_err(|error| format!("{error:#}"))
}

/// Asks the daemon to go on with the deletion recorded.
#[tauri::command]
async fn history_retry() -> Result<(), String> {
    crate::hub::history_retry()
        .await
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn frontend_loaded(app: tauri::AppHandle) {
    let startup = app.state::<StartupWindow>();
    *startup.loaded.lock() = true;
    debug!(
        elapsed_ms = startup.started.elapsed().as_millis(),
        "startup interface loaded"
    );
}

#[tauri::command]
async fn initialize(app: tauri::AppHandle) -> Result<u64, String> {
    let startup = app.state::<StartupWindow>();
    startup
        .initialized
        .get_or_try_init(|| async {
            let worker = app.clone();
            let result = tokio::task::spawn_blocking(move || initialize_state(&worker))
                .await
                .context("Joining River Pilot initialization")
                .and_then(|result| result)
                .map_err(|error| format!("{error:#}"));
            if let Err(error) = &result {
                error!(%error, "River Pilot initialization failed; existing data was not reset");
            }
            result.map(|()| {
                let elapsed = startup.started.elapsed().as_millis() as u64;
                debug!(elapsed_ms = elapsed, "startup backend ready");
                elapsed
            })
        })
        .await
        .copied()
}

#[cfg(feature = "desktop-test")]
fn wait_for_test_gate() -> Result<()> {
    if !river_pilot_core::agent::test_mode() {
        return Ok(());
    }
    let Some(path) = std::env::var_os("RIVER_PILOT_TEST_STARTUP_GATE") else {
        return Ok(());
    };
    let path = Path::new(&path);
    let started = std::time::Instant::now();
    loop {
        match fs_err::metadata(path) {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("Reading startup fixture gate"),
        }
        anyhow::ensure!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "Startup fixture gate {} was not released within 60 seconds",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn initialize_state(app: &tauri::AppHandle) -> Result<()> {
    let startup = app.state::<StartupWindow>();
    #[cfg(feature = "desktop-test")]
    wait_for_test_gate()?;
    let daemon_mode = Arc::new(std::sync::atomic::AtomicU8::new(
        crate::platform::MODE_UNKNOWN,
    ));
    let client = tauri::async_runtime::block_on(crate::hub::connect(
        TauriEvents::new(app.clone(), daemon_mode.clone()),
        TauriPlatform::new(app.clone(), daemon_mode),
    ))?;
    info!("attached to this machine's river-pilot-daemon");
    app.manage(Hub(client));
    app.manage(crate::update::Updates::default());
    app.manage(crate::simulator::Simulators::default());
    if let Some(path) = startup.launch_path.lock().take() {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            open_launch_project(&app, &path).await;
        });
    }
    crate::update::start(app);
    Ok(())
}

fn startup_failed(app: &tauri::AppHandle, message: String) {
    error!(%message, "River Pilot failed to initialize");
    eprintln!("River Pilot failed to initialize: {message}");
    crate::tray::remove_on_main_thread(app);
    if river_pilot_core::agent::hands_off() {
        crate::hub::stop_owned_daemon();
        crate::single_instance::destroy(app);
        std::process::exit(1);
    }
    app.manage(StartupFailed);
    let exit_app = app.clone();
    app.dialog()
        .message(format!("River Pilot could not start.\n\n{message}\n\nExisting data was not reset. Resolve this error before reopening River Pilot."))
        .title("River Pilot could not start")
        .kind(MessageDialogKind::Error)
        .show(move |_| {
            crate::hub::stop_owned_daemon();
            crate::single_instance::destroy(&exit_app);
            std::process::exit(1);
        });
}

/// `RIVER_PILOT_DEV` for an app with `identifier`: set for the dev identity and
/// cleared for every other, whatever the launching shell passed down.
fn dev_env(identifier: &str) -> Option<&'static str> {
    (identifier == river_pilot_core::config::dev_identifier()).then_some("1")
}

/// Whether this build shows the dev-only Debug surfaces, its Debug menu and
/// `next_message_debug`: only a build that is not a signed release
/// (`update::development_version`), so no release, of any channel, does.
fn is_dev_build(app: &tauri::AppHandle) -> bool {
    crate::update::development_version(&app.package_info().version.to_string())
}

/// The logger for this binary run as the daemon (`river-pilot daemon …`, which
/// launchd runs on the Mac, and `river-pilot cli …`) or as the window.
fn logger(daemon: bool) -> tracing::Dispatch {
    if daemon {
        return river_pilot_daemon::cli::logger();
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,river_pilot_lib=debug,river_pilot_harness=debug".into()),
        )
        // A failed log write is otherwise reported with `eprintln!`, which
        // panics when stderr fails too (a full disk), killing whichever task
        // logged: a link supervisor that dies that way never reconnects.
        .log_internal_errors(false)
        .finish()
        .into()
}

/// Resolved side-by-side renamed-instance context for this process.
struct ResolvedInstance {
    instance: Option<river_pilot_core::instance::Instance>,
    /// Auto-assigned `RIVER_PILOT_INSTANCE_HOME` for a renamed instance when no
    /// explicit `RIVER_PILOT_HOME` / `RIVER_PILOT_DATA_DIR` / `RIVER_PILOT_CONFIG_DIR` /
    /// `RIVER_PILOT_HUB_COMMAND` override was set.
    auto_profile_home: Option<PathBuf>,
    /// Isolated profile root for window-local storage (`root`) whenever this
    /// process is a renamed instance and `HOME` is set, even when an explicit
    /// `RIVER_PILOT_CONFIG_DIR` or `RIVER_PILOT_HUB_COMMAND` prevents exporting
    /// `RIVER_PILOT_INSTANCE_HOME`.
    window_profile_home: Option<PathBuf>,
    /// True when the caller explicitly passed a profile/hub override, opting
    /// out of single-instance handoff (preserving existing behavior).
    explicit_profile_opt_out: bool,
    /// Compiled product name from `tauri.conf.json` / `CARGO_PKG_NAME`.
    default_product_name: String,
}

/// Detects whether this process runs from a renamed bundle/binary/AppImage and
/// configures `RIVER_PILOT_INSTANCE_ID`, `RIVER_PILOT_INSTANCE_NAME`, and (when no explicit
/// directory/hub override is set) `RIVER_PILOT_INSTANCE_HOME`.
///
/// # Safety
/// Must be called on the main thread before any background threads are spawned.
unsafe fn resolve_and_apply_instance(
    product_name: Option<&str>,
    bundle: Option<&Path>,
    is_daemon_subcommand: bool,
) -> ResolvedInstance {
    let default_binary_stem = river_pilot_core::flavor::current()
        .installer
        .executable_name;
    let default_product_name = product_name
        .filter(|name| !name.is_empty())
        .unwrap_or(river_pilot_core::flavor::current().installer.product_name)
        .to_owned();
    let bundle_default_name = bundle.and_then(|dir| {
        river_pilot_installer::info_string(dir, "CFBundleName")
            .ok()
            .flatten()
    });
    let explicit_profile_opt_out = std::env::var_os("RIVER_PILOT_HOME").is_some()
        || std::env::var_os("RIVER_PILOT_DATA_DIR").is_some()
        || std::env::var_os("RIVER_PILOT_CONFIG_DIR").is_some_and(|v| !v.is_empty())
        || std::env::var_os("RIVER_PILOT_HUB_COMMAND").is_some_and(|v| !v.is_empty());
    let explicit_dir_override = std::env::var_os("RIVER_PILOT_HOME").is_some_and(|v| !v.is_empty())
        || std::env::var_os("RIVER_PILOT_DATA_DIR").is_some_and(|v| !v.is_empty())
        || std::env::var_os("RIVER_PILOT_CONFIG_DIR").is_some_and(|v| !v.is_empty())
        || std::env::var_os("RIVER_PILOT_HUB_COMMAND").is_some_and(|v| !v.is_empty());

    let detected = std::env::current_exe().ok().and_then(|exe| {
        let argv0 = std::env::args_os().next();
        let cwd = std::env::current_dir().ok();
        let appimage = std::env::var_os("APPIMAGE");
        let appdir = std::env::var_os("APPDIR");
        river_pilot_core::instance::detect(&river_pilot_core::instance::DetectInput {
            macos: cfg!(target_os = "macos"),
            exe: &exe,
            argv0: argv0.as_deref(),
            cwd: cwd.as_deref(),
            appimage: appimage.as_deref(),
            appdir: appdir.as_deref(),
            default_product_name: &default_product_name,
            default_binary_stem,
            bundle_default_name: bundle_default_name.as_deref(),
            linux_bundle_dir: if cfg!(target_os = "macos") {
                None
            } else {
                bundle
            },
        })
    });

    // When a symlinked renamed bundle spawns `<current_exe()> daemon ...`,
    // `current_exe()` may resolve the symlink back to the default path, while
    // the parent already passed `RIVER_PILOT_INSTANCE_*`. Keep those for daemon
    // subcommands, and clear stale inherited instance vars for default GUI
    // launches.
    let instance = match detected {
        Some(instance) => Some(instance),
        None if is_daemon_subcommand => river_pilot_core::instance::current(),
        None => None,
    };

    let mut auto_profile_home = None;
    let mut window_profile_home = None;
    match &instance {
        Some(instance) => {
            // SAFETY: caller guarantees single-threaded startup.
            unsafe {
                std::env::set_var(river_pilot_core::instance::INSTANCE_ID_ENV, &instance.id);
                std::env::set_var(
                    river_pilot_core::instance::INSTANCE_NAME_ENV,
                    &instance.display_name,
                );
            }
            if explicit_dir_override {
                // SAFETY: caller guarantees single-threaded startup.
                unsafe {
                    std::env::remove_var(river_pilot_core::instance::INSTANCE_HOME_ENV);
                }
            }
            let home = river_pilot_core::instance::home_dir();
            if !home.as_os_str().is_empty() {
                let xdg_data_home = std::env::var_os("XDG_DATA_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from);
                let product_folder = river_pilot_core::flavor::current().installer.slug;
                let profile_home = river_pilot_core::instance::instance_home(
                    &home,
                    xdg_data_home.as_deref(),
                    product_folder,
                    &instance.id,
                );
                window_profile_home = Some(profile_home.clone());
                if !explicit_dir_override {
                    // SAFETY: caller guarantees single-threaded startup.
                    unsafe {
                        std::env::set_var(
                            river_pilot_core::instance::INSTANCE_HOME_ENV,
                            &profile_home,
                        );
                    }
                    auto_profile_home = Some(profile_home);
                }
            }
        }
        None => {
            // SAFETY: caller guarantees single-threaded startup.
            unsafe {
                std::env::remove_var(river_pilot_core::instance::INSTANCE_ID_ENV);
                std::env::remove_var(river_pilot_core::instance::INSTANCE_NAME_ENV);
                std::env::remove_var(river_pilot_core::instance::INSTANCE_HOME_ENV);
            }
        }
    }

    ResolvedInstance {
        instance,
        auto_profile_home,
        window_profile_home,
        explicit_profile_opt_out,
        default_product_name,
    }
}

fn handle_second_instance(app: &tauri::AppHandle, argv: Vec<String>, cwd: String) {
    if app.try_state::<StartupFailed>().is_some() {
        return;
    }
    // The launch that found this window running already took only
    // a folder, a file or a link to hand over (`launch`).
    let (path, link) = match river_pilot_core::app::launch(
        argv.get(1..).unwrap_or_default(),
        Some(Path::new(&cwd)),
    ) {
        Launch::Window { project, link } => (project, link),
        _ => (None, None),
    };
    // A link opened while River Pilot runs, as Linux hands it over: a new
    // process with the link as its argument.
    if let Some(link) = link {
        crate::links::open(app, &link);
        return;
    }
    let Some(path) = path else {
        focus(app);
        return;
    };
    if app.try_state::<Hub>().is_none() {
        if let Some(startup) = app.try_state::<StartupWindow>() {
            *startup.launch_path.lock() = Some(path);
        }
        focus(app);
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        open_launch_project(&app, &path).await;
        focus(&app);
    });
}

pub(crate) async fn shutdown_isolated_daemon(app: &tauri::AppHandle) {
    if !crate::hub::owns_isolated_daemon() {
        return;
    }
    if let Some(hub) = app.try_state::<Hub>() {
        hub.0.stop();
        hub.0.ended().await;
    }
    let _ = tokio::task::spawn_blocking(crate::hub::stop_owned_daemon).await;
    crate::single_instance::destroy(app);
}

pub fn run_with_context<F>(make_context: F) -> std::process::ExitCode
where
    F: FnOnce() -> tauri::Context,
{
    // A tool command's own parent, or a binary whose tools run under one.
    river_pilot_harness::tool_parent::run_or_enable();
    if std::env::args().any(|arg| arg == "--river-pilot-launch-check") {
        return std::process::ExitCode::SUCCESS;
    }
    let mut raw_args = std::env::args().skip(1);
    if raw_args.next().as_deref() == Some("--capabilities") && raw_args.next().is_none() {
        println!("{}", river_pilot_daemon::bg_verify_sweep::CAPABILITIES_JSON);
        return std::process::ExitCode::SUCCESS;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(feature = "desktop-test")]
    if args.first().map(String::as_str) == Some("test-phone") {
        rustls_provider::install_default();
        return crate::test_phone::main(&args[1..]);
    }
    // Arguments are a subcommand, a folder or file, or a `river-pilot:` link;
    // anything else is refused here, never handed to a running window.
    let launch = river_pilot_core::app::launch(&args, std::env::current_dir().ok().as_deref());
    #[cfg(windows)]
    {
        let should_attach = match &launch {
            Launch::Help | Launch::Refused(_) => true,
            Launch::Daemon(daemon_args) => !matches!(
                daemon_args.first().map(String::as_str),
                Some("run" | "link" | "attach" | "supervise")
            ),
            Launch::Window { .. } => false,
        };
        if should_attach {
            use windows_sys::Win32::{
                Foundation::INVALID_HANDLE_VALUE,
                System::Console::{
                    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
                    STD_OUTPUT_HANDLE,
                },
            };
            // Only attach to a parent terminal console when stdout/stderr are
            // not already redirected to valid pipe/file handles, and never for
            // long-lived background daemon or JSON-RPC stdio commands.
            let has_valid_handle = |kind: u32| -> bool {
                // SAFETY: querying standard handle returns null / INVALID_HANDLE_VALUE or valid handle.
                let h = unsafe { GetStdHandle(kind) };
                !h.is_null() && h != INVALID_HANDLE_VALUE
            };
            if !(has_valid_handle(STD_OUTPUT_HANDLE) && has_valid_handle(STD_ERROR_HANDLE)) {
                // SAFETY: safe Win32 call; fails harmlessly if there is no parent console.
                unsafe {
                    let _ = AttachConsole(ATTACH_PARENT_PROCESS);
                }
            }
        }
    }
    match &launch {
        Launch::Help => {
            print!("{}", river_pilot_core::app::USAGE);
            return std::process::ExitCode::SUCCESS;
        }
        Launch::Refused(message) => {
            eprintln!("river-pilot: {message}\n\n{}", river_pilot_core::app::USAGE);
            return std::process::ExitCode::from(2);
        }
        Launch::Daemon(_) | Launch::Window { .. } => {}
    }
    let bundle = std::env::current_exe()
        .ok()
        .and_then(|executable| river_pilot_installer::bundle_of(&executable).ok());
    let context = make_context();
    // SAFETY: nothing has started a thread yet, so no other thread can read
    // the environment while it changes.
    let resolved = unsafe {
        match dev_env(&context.config().identifier) {
            Some(value) => std::env::set_var(river_pilot_core::config::DEV_BUILD, value),
            None => std::env::remove_var(river_pilot_core::config::DEV_BUILD),
        }
        resolve_and_apply_instance(
            context.config().product_name.as_deref(),
            bundle.as_deref(),
            matches!(launch, Launch::Daemon(_)),
        )
    };
    crate::hub::set_auto_isolated_profile(resolved.auto_profile_home.is_some());
    // `river-pilot cli …` becomes `river-pilot daemon cli …` itself, the process every
    // scan for running windows passes over (the installer's before an
    // update, the dev launchers'), rather than one that reads as a window.
    #[cfg(unix)]
    if args.first().map(String::as_str) == Some("cli")
        && let Ok(executable) = std::env::current_exe()
    {
        use std::os::unix::process::CommandExt;
        #[expect(
            clippy::disallowed_methods,
            reason = "exec: `river-pilot cli` replaces this process with `river-pilot daemon cli`, its own binary"
        )]
        let error = std::process::Command::new(executable)
            .arg("daemon")
            .args(&args)
            .exec();
        // Only a failed exec returns: the CLI runs here instead.
        eprintln!(
            "river-pilot: running `river-pilot daemon cli` in place of `river-pilot cli`: {error}"
        );
    }
    if let Some(notice) = crate::retired_shared_profiles::retired_launch_notice(bundle.as_deref()) {
        eprintln!("{notice}");
        return std::process::ExitCode::FAILURE;
    }
    let started = std::time::Instant::now();
    rustls_provider::install_default();
    logger(matches!(launch, Launch::Daemon(_))).init();
    if let Some(instance) = &resolved.instance {
        if matches!(launch, Launch::Daemon(_)) {
            debug!(
                instance_name = %instance.display_name,
                instance_id = %instance.id,
                instance_home = ?std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV),
                "running daemon subcommand for isolated renamed side-by-side instance"
            );
        } else {
            info!(
                instance_name = %instance.display_name,
                instance_id = %instance.id,
                instance_home = ?std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV),
                "running as isolated renamed side-by-side instance"
            );
        }
    }
    let (launch_path, link) = match launch {
        Launch::Daemon(args) => {
            return match crate::daemon::main(&args) {
                Ok(()) => crate::daemon::exit_code(),
                Err(error) => {
                    eprintln!("river-pilot daemon: {error:#}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
        Launch::Window { project, link } => (project, link),
        Launch::Help | Launch::Refused(_) => unreachable!("answered above"),
    };
    #[cfg(target_os = "macos")]
    crate::update::recover_own_copy(&context.package_info().version.to_string());
    // A link Linux launched River Pilot with waits for the window, as one that
    // arrives while it loads.
    if let Some(link) = link {
        crate::links::remember(&link);
    }
    let builder = tauri::Builder::default()
        .manage(crate::browser::Pages::default())
        .manage(crate::page_preview::PagePreviews::default())
        .manage(crate::media_protocol::MediaStreams::default())
        .register_asynchronous_uri_scheme_protocol(
            crate::page_preview::scheme(),
            crate::page_preview::protocol,
        )
        .register_asynchronous_uri_scheme_protocol(
            crate::media_protocol::scheme(),
            crate::media_protocol::protocol,
        );
    #[cfg(target_os = "macos")]
    let builder = builder.activate_ignoring_other_apps(!river_pilot_core::agent::hands_off());
    let builder = if resolved.explicit_profile_opt_out || river_pilot_core::agent::test_mode() {
        builder
    } else if let Some(profile_home) = resolved.auto_profile_home.clone() {
        let socket = river_pilot_daemon::dirs::single_instance_socket(&profile_home);
        let lock = profile_home.join("state/window.lock");
        builder.plugin(crate::single_instance::init(
            socket,
            lock,
            handle_second_instance,
        ))
    } else if resolved.instance.is_some() {
        builder
    } else {
        builder.plugin(tauri_plugin_single_instance::init(handle_second_instance))
    };
    // The plugins are the window's: their scripts run in it, not in a browser tab's page.
    let mut window_scripts = crate::browser::WindowScripts::default();
    let builder = if river_pilot_core::agent::hands_off() {
        builder
    } else {
        builder
            .plugin(window_scripts.keep(tauri_plugin_clipboard_manager::init()))
            .plugin(window_scripts.keep(tauri_plugin_dialog::init()))
            .plugin(window_scripts.keep(tauri_plugin_opener::init()))
            .plugin(window_scripts.keep(tauri_plugin_notification::init()))
    };
    #[cfg(feature = "desktop-test")]
    let builder = builder
        .plugin(tauri_plugin_wdio::init())
        .plugin(tauri_plugin_wdio_webdriver::init());
    let instance_for_setup = resolved.instance.clone();
    let window_profile_home_for_setup = resolved.window_profile_home.clone();
    let default_product_name_for_setup = resolved.default_product_name.clone();
    let app = builder
        .setup(move |app| {
            app.manage(Quitting::default());
            app.manage(crate::update::record_launch());
            crate::window_events::start(app.handle());
            if cfg!(unix) || instance_for_setup.is_some() {
                let signal_app = app.handle().clone();
                let is_renamed = instance_for_setup.is_some();
                tauri::async_runtime::spawn(async move {
                    let Ok(mut stops) = river_pilot_harness::stop_signal::listen() else {
                        return;
                    };
                    let Ok(stop) = stops.next().await else {
                        return;
                    };
                    if is_renamed {
                        info!(
                            signal = %stop.signal,
                            "received stop signal on renamed instance; shutting down isolated daemon"
                        );
                    } else {
                        info!(signal = %stop.signal, "received stop signal; shutting down");
                    }
                    tauri::async_runtime::spawn(async move {
                        crate::simulator::quitting(&signal_app).await;
                        shutdown_isolated_daemon(&signal_app).await;
                        exit_cleanly(&signal_app, 0).await;
                    });
                    if stops.next().await.is_ok() {
                        warn!("received second stop signal during shutdown; exiting immediately");
                        std::process::exit(130);
                    }
                });
            }
            let result: Result<()> = (|| {
            if std::env::var_os("RIVER_PILOT_CLI").is_none() {
                river_pilot_harness::environment::enable_login_shell();
            }
            let root = match std::env::var_os("RIVER_PILOT_HOME") {
                Some(path) if !path.is_empty() => PathBuf::from(path).join("data"),
                _ => match std::env::var_os("RIVER_PILOT_DATA_DIR") {
                    Some(path) if !path.is_empty() => PathBuf::from(path),
                    _ => match std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV)
                        .filter(|path| !path.is_empty())
                        .map(PathBuf::from)
                        .or_else(|| window_profile_home_for_setup.clone())
                    {
                        Some(path) => path.join("data"),
                        None => match std::env::var_os("XDG_DATA_HOME") {
                            Some(path) => PathBuf::from(path)
                                .join(river_pilot_core::config::folder(river_pilot_core::config::dev_build())),
                            None => app.path().app_data_dir()?,
                        },
                    },
                },
            };
            fs_err::create_dir_all(&root)
                .with_context(|| format!("Creating River Pilot data directory {}", root.display()))?;
            let usage =
                crate::usage::Usage::open(&root, &app.package_info().version.to_string());
            app.manage(usage.clone());
            usage.track(crate::usage::UsageEvent::AppOpened);
            tauri::async_runtime::spawn(usage.run());
            if let Err(error) = app
                .state::<crate::page_preview::PagePreviews>()
                .configure_storage(root.join("page-storage.sqlite"))
            {
                error!(error = %format!("{error:#}"), "HTML preview localStorage unavailable");
            }
            let isolated_browser_dir = if instance_for_setup.is_some()
                || std::env::var_os("RIVER_PILOT_HOME").is_some_and(|v| !v.is_empty())
                || std::env::var_os("RIVER_PILOT_DATA_DIR").is_some_and(|v| !v.is_empty())
                || std::env::var_os(river_pilot_core::instance::INSTANCE_HOME_ENV)
                    .is_some_and(|v| !v.is_empty())
            {
                Some(root.join("browser-webview"))
            } else {
                None
            };
            app.state::<crate::browser::Pages>().configure(
                isolated_browser_dir,
                instance_for_setup
                    .as_ref()
                    .map(|instance| instance.id.clone()),
            );
            let app_display_name = instance_for_setup
                .as_ref()
                .map(|instance| instance.display_name.as_str())
                .unwrap_or(&default_product_name_for_setup);
            crate::tray::configure(
                app.handle(),
                app_display_name,
                instance_for_setup
                    .as_ref()
                    .map(|instance| instance.id.as_str()),
            );
            #[cfg(target_os = "macos")]
            let edit = menu(app, app_display_name)?;
            let background = river_pilot_core::agent::hands_off();
            let webview_data = root.join("webview");
            app.manage(crate::brief_pdf::WebviewData(webview_data.clone()));
            let mut window = window_scripts.add(
                tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
                    .focused(!background)
                    .focusable(!background)
                    .always_on_bottom(background)
                    .data_directory(webview_data)
                    .on_navigation(crate::page_preview::allow_main_navigation),
            );
            if let Some(instance) = &instance_for_setup {
                window = window.title(&instance.display_name);
            }
            #[cfg(not(target_os = "macos"))]
            {
                window = window.decorations(false);
            }
            #[cfg(target_os = "windows")]
            {
                window = window.initialization_script_for_all_frames(
                    crate::page_preview::local_storage_shim_script(),
                );
            }
            app.manage(AppNotices::default());
            #[cfg(target_os = "macos")]
            let window = {
                let store = match &instance_for_setup {
                    Some(instance) => {
                        let id = river_pilot_core::instance::webview_store_uuid(&instance.id);
                        info!(
                            instance = %instance.id,
                            webview_store = %id,
                            "using deterministic isolated WKWebsiteDataStore for renamed instance"
                        );
                        Some(id)
                    }
                    None => {
                        let path = root.join("webview-id");
                        crate::startup::webview_id(&path)
                            .inspect_err(|error| {
                                error!(error = %format!("{error:#}"), "webview storage unavailable; using temporary web storage");
                                let (bad, reason) = river_pilot_core::errors::diagnose(&path);
                                app_notice(
                                    app.handle(),
                                    "River Pilot could not keep this window's storage",
                                    &format!(
                                        "{} {reason}. River Pilot uses temporary storage instead, so the window forgets its layout and drafts when it closes. Fix or move it, then restart River Pilot; the details are in the log.",
                                        bad.display()
                                    ),
                                );
                            })
                            .ok()
                    }
                };
                let config = crate::startup::webview_configuration(store)?;
                if let Err(error) = crate::page_preview::install_macos(&config, app.handle().clone())
                {
                    error!(error = %format!("{error:#}"), "HTML preview links and selection quote unavailable");
                }
                window.with_webview_configuration(config)
            };
            let compose = Arc::new(
                river_pilot_core::compose::Compose::open(&root)
                    .context("Opening the composer drafts and outbox")?,
            );
            app.manage(compose.clone());
            crate::compose::start(app.handle(), compose);
            app.manage(ReloadAsks::default());
            #[cfg(target_os = "linux")]
            app.manage(crate::file_drop::DroppedFiles::default());
            app.manage(StartupWindow {
                ready: Mutex::new(false),
                loaded: Mutex::new(false),
                started,
                launch_path: Mutex::new(launch_path),
                initialized: tokio::sync::OnceCell::new(),
            });
            let window = window.build()?;
            #[cfg(target_os = "macos")]
            app.manage(EditMenu::new(edit, window.ns_window()?));
            #[cfg(target_os = "macos")]
            if let Err(error) = crate::startup::suppress_writing_tools_affordance(&window) {
                error!(
                    error = %format!("{error:#}"),
                    "macOS Writing Tools affordance suppression unavailable"
                );
            }
            #[cfg(target_os = "linux")]
            if let Err(error) = crate::platform::sync_linux_webview_fonts(&window) {
                error!(error = %format!("{error:#}"), "Linux webview font sync unavailable");
            }
            #[cfg(target_os = "linux")]
            if let Err(error) = crate::linux_resize::install(&window) {
                error!(error = %format!("{error:#}"), "Linux webview resize resync unavailable");
            }
            #[cfg(target_os = "linux")]
            if let Err(error) = crate::pinch::forward(&window) {
                error!(error = %format!("{error:#}"), "touchpad pinches magnify the window");
            }
            #[cfg(target_os = "linux")]
            if let Err(error) = crate::file_drop::forward(&window) {
                error!(error = %format!("{error:#}"), "Linux file drag-and-drop unavailable");
            }
            #[cfg(target_os = "linux")]
            if let Err(error) = crate::page_preview::install_linux(&window) {
                error!(error = %format!("{error:#}"), "HTML preview links and selection quote unavailable");
            }
            #[cfg(target_os = "linux")]
            if let Err(error) = crate::file_dialog::install_linux_file_chooser(&window) {
                error!(error = %format!("{error:#}"), "Linux portal file chooser unavailable");
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            if let Err(error) = crate::frame_keys::forward(&window) {
                error!(error = %format!("{error:#}"), "keys pressed in a preview go unheard");
            }
            #[cfg(target_os = "macos")]
            crate::window_fit::install(&window)?;
            #[cfg(target_os = "macos")]
            if river_pilot_core::agent::test_mode() {
                crate::startup::render_while_occluded(&window)?;
                crate::startup::prevent_app_nap(c"River Pilot desktop test run", true);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = window;
            let startup_window = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                let handle = startup_window.clone();
                if let Err(error) = startup_window.run_on_main_thread(move || {
                    let startup = handle.state::<StartupWindow>();
                    if !*startup.ready.lock() && handle.try_state::<StartupFailed>().is_none() {
                        startup_failed(&handle, "The interface did not finish loading within 15 seconds. Check the application logs for frontend or connection errors.".to_owned());
                    }
                }) {
                    error!(%error, "checking startup window deadline");
                }
            });
            Ok(())
            })();
            if let Err(error) = result {
                startup_failed(app.handle(), format!("{error:#}"));
            }
            Ok(())
        })
        .invoke_handler({
            let commands: Box<dyn Fn(tauri::ipc::Invoke) -> bool + Send + Sync> =
                Box::new(tauri::generate_handler![
            snapshot,
            rows,
            views,
            tail_from,
            transcript_page,
            transcript_range,
            suggest_next_message,
            next_message_debug,
            set_next_message_prefetch,
            pull,
            frontend_ready,
            take_notification_target,
            app_notices,
            crate::links::take_link,
            #[cfg(feature = "desktop-test")]
            crate::links::test_open_link,
            #[cfg(all(target_os = "linux", feature = "desktop-test"))]
            crate::pinch::test_gdk_input,
            #[cfg(target_os = "linux")]
            crate::file_drop::read_dropped_file,
            #[cfg(target_os = "linux")]
            crate::file_drop::discard_dropped_files,
            #[cfg(target_os = "linux")]
            crate::file_drop::set_linux_file_drop_accepted,
            frontend_loaded,
            startup_migration,
            startup_daemon_starting,
            swipe_between_pages,
            daemon_waiting,
            ensure_daemon,
            history_state,
            history_retry,
            initialize,
            act,
            workflow,
            backend,
            list_workspace_files,
            resolve_workspace_basenames,
            read_document,
            read_image,
            read_attachment_preview,
            preview_document,
            prepare_default_workspace,
            classify_path,
            file_remote_url,
            path_hash,
            cancel_path_hash,
            open_external_file,
            open_image_file,
            crate::dev_server::dev_server_here,
            write_document,
            rename_document,
            watch_document,
            unwatch_document,
            save_attachment,
            open_attachment,
            save_attachment_as,
            copy_image,
            save_file,
            crate::brief_pdf::brief_pdf,
            crate::brief_pdf::clean_image,
            crate::file_dialog::pick_path,
            open_config,
            attach_resumed,
            attach_badge,
            reload_window,
            reload_heard,
            reload_save_failed,
            execute_edit_command,
            attach_sync_progress,
            reconnect_now,
            retired_shared_profiles,
            set_menu_keys,
            set_frame_keys_ready,
            set_thread_menu,
            set_placement_undo,
            set_tray_state,
            crate::usage::usage_track,
            crate::usage::usage_state,
            crate::usage::usage_set,
            crate::usage::usage_reset,
            crate::platform::installed_font_families,
            crate::browser::browser_show,
            crate::browser::browser_hide,
            crate::browser::browser_snapshot,
            crate::browser::browser_navigate,
            crate::browser::browser_step,
            crate::browser::browser_close,
            crate::browser::browser_open_external,
            crate::page_preview::page_preview_open,
            crate::page_preview::pdf_preview_open,
            crate::page_preview::page_preview_close,
            crate::page_preview::page_preview_delete_thread,
            crate::media_protocol::open_media_stream,
            open_media_file,
            save_media_as,
            save_pdf_as,
            crate::themes::user_themes,
            crate::themes::open_themes_folder,
            crate::dock_icon::set_dock_icon,
            crate::licenses::third_party_notices,
            crate::lookup::look_up_text,
            crate::window_fit::window_fit,
            crate::window_fit::set_edge_to_edge_full_screen,
            crate::compose::compose_load,
            crate::compose::compose_save_draft,
            crate::compose::compose_send,
            crate::compose::compose_answer,
            crate::compose::compose_dismiss_answer,
            crate::compose::compose_retry,
            crate::compose::compose_dismiss,
            crate::compose::compose_discard_draft,
            crate::simulator::simulator_available,
            crate::simulator::simulator_devices,
            crate::simulator::simulator_boot,
            crate::simulator::simulator_shutdown,
            crate::simulator::simulator_detach,
            crate::simulator::simulator_is_local_daemon,
            crate::simulator::simulator_consent_state,
            crate::simulator::simulator_set_consent,
            crate::simulator::simulator_set_agent_enabled,
            crate::simulator::simulator_set_isolation,
            crate::simulator::simulator_set_device_shared,
            crate::simulator::simulator_owners,
            crate::simulator::simulator_release_thread,
            crate::simulator::simulator_claim_thread,
            crate::simulator::simulator_open,
            crate::simulator::simulator_connect_input,
            crate::simulator::simulator_close,
            crate::simulator::simulator_input,
            crate::simulator::simulator_rotate,
            crate::simulator::simulator_fold,
            crate::simulator::simulator_save_screenshot,
            crate::compose::compose_clear,
            crate::compose::compose_seal,
            crate::compose::compose_unseal,
            update_status,
            launch_committed,
            vendor_sign_ins,
            extension_metadata,
            #[cfg(river_pilot_chatgpt_sign_in)]
            chatgpt_status,
            #[cfg(river_pilot_chatgpt_sign_in)]
            chatgpt_begin,
            #[cfg(river_pilot_chatgpt_sign_in)]
            chatgpt_cancel,
            #[cfg(river_pilot_chatgpt_sign_in)]
            chatgpt_sign_out,
            #[cfg(river_pilot_chatgpt_sign_in)]
            chatgpt_retry,
            sign_in_status,
            sign_in_begin,
            sign_in_code_begin,
            sign_in_code_finish,
            sign_in_cancel,
            sign_in_sign_out,
            check_update,
            go_back_update,
            cancel_go_back,
            set_update_channel,
            install_update,
            restart_drain,
            restart_turns,
            release_restart,
            quit
                ]);
            // A browser tab's page is anyone's code. Tauri already refuses a remote origin
            // every command no capability names for it; this refuses the page's window
            // whatever address it shows, the dev server's and `tauri.localhost` included. A
            // brief being printed can be anyone's page too.
            move |invoke| {
                let view = invoke.message.webview();
                let label = view.label();
                if crate::browser::is_page(label) || crate::brief_pdf::is_page(label) {
                    invoke.resolver.reject("this page cannot call River Pilot");
                    return true;
                }
                commands(invoke)
            }
        })
        .on_window_event(|window, event| match event {
            _ if window.app_handle().try_state::<StartupFailed>().is_some() => {},
            // A browser tab owns its own window, but shares the app's Edit menu.
            #[cfg(target_os = "macos")]
            tauri::WindowEvent::Focused(_) if crate::browser::is_page(window.label()) => {
                refresh_edit_menu(window.app_handle(), None);
            }
            _ if crate::browser::is_page(window.label()) => {},
            _ if crate::brief_pdf::is_page(window.label()) => {},
            tauri::WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let quitting = is_quitting(window.app_handle());
                if !should_hide_on_close(quitting) {
                    return;
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let loaded = window
                        .app_handle()
                        .try_state::<StartupWindow>()
                        .is_some_and(|startup| *startup.loaded.lock());
                    if should_quit_unloaded_on_close(quitting, loaded) {
                        let handle = window.app_handle().clone();
                        tauri::async_runtime::spawn(async move {
                            quit(handle).await;
                        });
                        return;
                    }
                }
                crate::browser::set_main_hidden(window.app_handle(), true);
                // A hidden window must not keep the menu bar and Dock hidden.
                #[cfg(target_os = "macos")]
                if let Some(window) = window.app_handle().get_webview_window(window.label()) {
                    crate::window_fit::leave_edge_to_edge(&window);
                }
                if let Err(err) = window.hide() {
                    error!(%err, "hiding window");
                }
            }
            #[cfg(target_os = "macos")]
            tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Moved(_) => {
                if let Some(window) = window.app_handle().get_webview_window(window.label()) {
                    crate::window_fit::fit_window_corners(&window);
                }
            }
            tauri::WindowEvent::Focused(focused) => {
                if *focused {
                    crate::browser::set_main_hidden(window.app_handle(), false);
                }
                #[cfg(target_os = "macos")]
                refresh_edit_menu(window.app_handle(), None);
                crate::window_events::focused(window.app_handle(), *focused);
                if let Some(hub) = window.app_handle().try_state::<Hub>() {
                    hub.0.focused(*focused);
                }
            }
            _ => {}
        })
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            error!(%error, "River Pilot failed to initialize");
            eprintln!("River Pilot failed to initialize: {error}");
            std::process::exit(1);
        }
    };
    // Before the launch finishes, so a click that launched River Pilot is seen.
    // The plugin attributes a development build's alerts to Terminal, so
    // only a bundled build opens their targets.
    #[cfg(target_os = "macos")]
    if !river_pilot_core::agent::hands_off()
        && !tauri::is_dev()
        && let Some(mtm) = objc2::MainThreadMarker::new()
    {
        let handle = app.handle().clone();
        let quitting = handle.clone();
        crate::notifications::install(
            mtm,
            move |target| open_notification(&handle, &target),
            move || {
                let app = quitting.clone();
                tauri::async_runtime::spawn(async move {
                    crate::update::forget_launch(&app).await;
                    quit(app).await;
                });
            },
        );
    }
    #[cfg(target_os = "macos")]
    let app = {
        let mut app = app;
        if river_pilot_core::agent::hands_off() {
            // WebKit activates on creation even when the window is not focusable.
            app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
        }
        app
    };
    app.run(|handle, event| {
        if handle.try_state::<StartupFailed>().is_some() {
            if matches!(event, tauri::RunEvent::ExitRequested { .. }) {
                crate::tray::remove_on_main_thread(handle);
                crate::hub::stop_owned_daemon();
                crate::single_instance::destroy(handle);
                std::process::exit(1);
            }
            return;
        }
        if matches!(event, tauri::RunEvent::Ready) {
            crate::tray::install(handle);
            #[cfg(target_os = "macos")]
            crate::dock_menu::install(handle);
        }
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            focus(handle);
        }
        // A `river-pilot://` link, which macOS sends the running app (or the one it
        // launched for the link) as an Apple Event; or a click on this copy's
        // notification, which another copy got and handed over.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Opened { urls } = &event {
            for link in crate::links::river_pilot_links(urls.iter().map(tauri::Url::as_str)) {
                match crate::links::notification_target(link) {
                    Some(target) => open_notification(handle, &target),
                    None => crate::links::open(handle, link),
                }
            }
        }
        if matches!(event, tauri::RunEvent::Exit) {
            crate::tray::remove_on_main_thread(handle);
            if crate::hub::owns_isolated_daemon() {
                if let Some(hub) = handle.try_state::<Hub>() {
                    hub.0.stop();
                }
                crate::hub::stop_owned_daemon();
            }
            crate::single_instance::destroy(handle);
            return;
        }
        if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
            let has_hub = handle.try_state::<Hub>().is_some();
            let loaded = handle
                .try_state::<StartupWindow>()
                .is_some_and(|startup| *startup.loaded.lock());
            match exit_decision(is_quitting(handle), has_hub, loaded, code) {
                ExitDecision::Allow => {}
                ExitDecision::HoldForTeardown => {
                    api.prevent_exit();
                }
                ExitDecision::PromptWindow => {
                    api.prevent_exit();
                    let _ = handle.emit("river-pilot-quit", ());
                }
            }
            return;
        }
        let Some(hub) = handle.try_state::<Hub>() else {
            return;
        };
        if matches!(event, tauri::RunEvent::Resumed) {
            hub.0.reconnect_now();
        }
    });
    std::process::ExitCode::SUCCESS
}

/// Saved profiles left on disk by the retired separate shared-client window,
/// so Settings → Hosts can guide users who had them.
#[tauri::command]
async fn retired_shared_profiles() -> Vec<crate::retired_shared_profiles::RetiredSharedProfile> {
    tauri::async_runtime::spawn_blocking(crate::retired_shared_profiles::list)
        .await
        .unwrap_or_default()
}

async fn open_launch_project(app: &tauri::AppHandle, path: &Path) {
    let result = app
        .state::<Hub>()
        .0
        .request(Request::Backend {
            method: "open_project".to_owned(),
            params: json!({"path": path}),
        })
        .await;
    if let Err(error) = result {
        error!(path = %path.display(), error = %format!("{error:#}"), "opening the launch project");
    }
}

/// Brings the window forward and asks it to start a new thread: the tray's
/// and the Dock menu's New Thread.
pub(crate) fn new_thread(app: &tauri::AppHandle) {
    focus(app);
    if let Err(error) = app.emit("river-pilot-file-action", "new-thread") {
        error!(%error, "emitting New Thread");
    }
}

pub(crate) fn focus(app: &tauri::AppHandle) {
    if app.try_state::<StartupFailed>().is_some()
        || !app
            .try_state::<StartupWindow>()
            .is_some_and(|startup| *startup.ready.lock())
    {
        return;
    }
    if river_pilot_core::agent::hands_off() {
        error!("refusing to take focus: this instance runs hands-off (test or background)");
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        #[cfg(target_os = "macos")]
        let _ = app.show();
        #[cfg(target_os = "linux")]
        {
            let linux_window = window.clone();
            if app
                .run_on_main_thread(move || {
                    use gtk::prelude::{GtkWindowExt, WidgetExt};
                    if let Ok(gtk_win) = linux_window.gtk_window() {
                        gtk_win.deiconify();
                        gtk_win.show_all();
                        gtk_win.present();
                    } else {
                        if linux_window.is_minimized().unwrap_or(false) {
                            let _ = linux_window.unminimize();
                        }
                        let _ = linux_window.show();
                        let _ = linux_window.set_focus();
                    }
                })
                .is_err()
            {
                if window.is_minimized().unwrap_or(false) {
                    let _ = window.unminimize();
                }
                let _ = window.show();
                let _ = window.set_focus();
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            if window.is_minimized().unwrap_or(false) {
                let _ = window.unminimize();
            }
            let _ = window.show();
            let _ = window.set_focus();
        }
        crate::browser::set_main_hidden(app, false);
    }
}

/// What the last clicked notification is about, until the window takes it:
/// a click can arrive before the window loads, or launch River Pilot.
static CLICKED: Mutex<Option<NotificationTarget>> = Mutex::new(None);

/// Shows the window and tells it a notification was clicked; the window
/// takes the target with `take_notification_target` once it can open it.
#[cfg(any(target_os = "macos", feature = "desktop-test"))]
pub(crate) fn open_notification(app: &tauri::AppHandle, target: &str) {
    if !remember_notification(target) {
        return;
    }
    focus(app);
    if let Err(error) = app.emit("river-pilot-open-notification", ()) {
        error!(%error, "announcing a clicked notification");
    }
}

/// Keeps a clicked notification's target for the window to take; false
/// when it does not decode.
#[cfg(any(target_os = "macos", feature = "desktop-test"))]
pub(crate) fn remember_notification(target: &str) -> bool {
    match serde_json::from_str(target) {
        Ok(target) => {
            *CLICKED.lock() = Some(target);
            true
        }
        Err(error) => {
            error!(%error, "decoding a notification target");
            false
        }
    }
}

/// Needs-you cards the app itself raised, for the window to show until
/// dismissed: what it reads when it loads (`app_notices`), and after that
/// what it hears (`river-pilot-app-notice`).
#[derive(Default)]
pub(crate) struct AppNotices(Mutex<Vec<Value>>);

/// Raises a Needs-you card the app holds: `text` says what to do, never the error.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn app_notice(app: &tauri::AppHandle, title: &str, text: &str) {
    let notice = json!({ "title": title, "text": text });
    if let Some(held) = app.try_state::<AppNotices>() {
        held.0.lock().push(notice.clone());
    }
    if let Err(error) = app.emit("river-pilot-app-notice", notice) {
        error!(
            error = format!("{error:#}"),
            "telling the window of a notice"
        );
    }
}

/// The cards the app raised before the window was listening.
#[tauri::command]
fn app_notices(held: tauri::State<'_, AppNotices>) -> Vec<Value> {
    held.0.lock().clone()
}

#[tauri::command]
fn take_notification_target() -> Option<NotificationTarget> {
    CLICKED.lock().take()
}

/// Native menu items whose accelerators follow `keybindings.toml`.
#[cfg(target_os = "macos")]
struct MenuKeys(Vec<(&'static str, MenuItem<tauri::Wry>)>);

/// Takes the bindings `keybindings.toml` sets, for the menu's accelerators
/// and for the keys pressed in a preview the window hears (`frame_keys`).
#[cfg(target_os = "macos")]
#[tauri::command]
fn set_menu_keys(
    app: tauri::AppHandle,
    bindings: BTreeMap<String, Vec<String>>,
) -> Result<(), String> {
    crate::frame_keys::bind(&bindings);
    let Some(items) = app.try_state::<MenuKeys>() else {
        return Ok(());
    };
    let errors: Vec<String> = items
        .0
        .iter()
        .filter_map(|(action, item)| {
            let accelerator = bindings.get(*action).and_then(|keys| {
                keys.iter()
                    .find_map(|chord| keybindings::accelerator(chord))
            });
            item.set_accelerator(accelerator.as_deref())
                .err()
                .map(|error| format!("Setting the {action} menu shortcut: {error:#}"))
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

#[tauri::command]
fn set_frame_keys_ready(ready: bool) {
    crate::frame_keys::set_listener_ready(ready);
}

/// On Linux and Windows, River Pilot draws its menu bar in the window rather than
/// through a native OS menu bar, so `set_menu_keys` only forwards the bindings to `frame_keys`.
#[cfg(not(target_os = "macos"))]
#[tauri::command]
fn set_menu_keys(bindings: BTreeMap<String, Vec<String>>) -> Result<(), String> {
    crate::frame_keys::bind(&bindings);
    Ok(())
}

/// The Edit menu is app-wide. A browser tab has its own key window, but
/// changing windows need not change the main document's active element.
#[cfg(target_os = "macos")]
pub struct EditMenu<R: tauri::Runtime = tauri::Wry> {
    menu: Submenu<R>,
    // Identity only, never dereferenced. Closing the main window hides it.
    main: usize,
    available: AtomicBool,
}

#[cfg(target_os = "macos")]
impl<R: tauri::Runtime> EditMenu<R> {
    pub fn new(menu: Submenu<R>, main: *const std::ffi::c_void) -> Self {
        Self {
            menu,
            main: main.addr(),
            available: AtomicBool::new(false),
        }
    }

    fn owns_undo(&self) -> bool {
        self.available.load(Ordering::Relaxed)
            && objc2::MainThreadMarker::new()
                .and_then(|mtm| objc2_app_kit::NSApplication::sharedApplication(mtm).keyWindow())
                .is_some_and(|key| objc2::rc::Retained::as_ptr(&key).addr() == self.main)
    }

    /// Only a message from the main webview changes availability. On focus
    /// transitions keep that choice and change who owns ⌘Z synchronously.
    pub fn update(&self, available: Option<bool>) -> tauri::Result<()> {
        if let Some(available) = available {
            self.available.store(available, Ordering::Relaxed);
        }
        let enabled = self.owns_undo();
        let menu = &self.menu;
        if menu.get("undo-placement").is_some() != enabled {
            if enabled {
                let item = MenuItemBuilder::with_id("undo-placement", "Undo Thread Move")
                    .accelerator("Cmd+Z")
                    .build(menu.app_handle())?;
                menu.prepend(&item)?;
            } else {
                menu.prepend(&PredefinedMenuItem::undo(menu.app_handle(), None)?)?;
            }
            menu.remove_at(1)?;
        }
        Ok(())
    }

    pub fn dispatch(&self) -> tauri::Result<()> {
        if self.owns_undo() {
            return self
                .menu
                .app_handle()
                .emit_to("main", "river-pilot-undo-placement", ());
        }
        // Tauri queues menu events. If ownership changed meanwhile, use the
        // same nil-target action as the predefined item, never the main DOM.
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
            if app.keyWindow().is_some() {
                // SAFETY: undo: is AppKit's standard single-sender action.
                unsafe { app.sendAction_to_from(objc2::sel!(undo:), None, None) };
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn refresh_edit_menu(app: &tauri::AppHandle, available: Option<bool>) {
    if let Some(edit) = app.try_state::<EditMenu>()
        && let Err(err) = edit.update(available)
    {
        error!(%err, "updating Edit → Undo");
    }
}

#[cfg(target_os = "macos")]
#[tauri::command]
fn set_placement_undo(app: tauri::AppHandle, enabled: bool) -> tauri::Result<()> {
    let handle = app.clone();
    app.run_on_main_thread(move || refresh_edit_menu(&handle, Some(enabled)))
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
fn set_placement_undo() {}

/// The Thread menu of the menu bar, which the window fills for the thread on
/// screen.
#[cfg(target_os = "macos")]
struct ThreadMenu(Submenu<tauri::Wry>);

/// One action of the Thread menu, as the window's thread menu lists it.
#[cfg(target_os = "macos")]
#[derive(serde::Deserialize)]
struct ThreadMenuItem {
    id: String,
    label: String,
    enabled: bool,
    group: String,
}

/// The id of a Thread menu item is this and the window's id for the action.
#[cfg(target_os = "macos")]
const THREAD_ITEM: &str = "thread:";
/// The id of a View or Go item is this and the shortcut action it runs.
#[cfg(target_os = "macos")]
const KEY_ITEM: &str = "key:";
/// The id of a Go item that opens a view is this and the view's action.
#[cfg(target_os = "macos")]
const VIEW_ITEM: &str = "view:";
/// The id of a dev-only Debug menu item is this and its debug action.
#[cfg(target_os = "macos")]
const DEBUG_ITEM: &str = "debug:";

/// Replaces the Thread menu's items with the actions the window lists for the
/// thread on screen, a separator between groups. The menu is disabled while
/// no thread is on screen.
#[cfg(target_os = "macos")]
#[tauri::command]
fn set_thread_menu(app: tauri::AppHandle, items: Vec<ThreadMenuItem>) -> Result<(), String> {
    let Some(menu) = app.try_state::<ThreadMenu>() else {
        return Ok(());
    };
    fill_thread_menu(&app, &menu.0, &items)
        .map_err(|error| format!("Setting the Thread menu: {error:#}"))
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
fn set_thread_menu() -> Result<(), String> {
    Ok(())
}

#[cfg(any(not(target_os = "macos"), test))]
fn edit_command_name(command: &str) -> Option<&'static str> {
    match command {
        "undo" => Some("Undo"),
        "redo" => Some("Redo"),
        "cut" => Some("Cut"),
        "copy" => Some("Copy"),
        "paste" => Some("Paste"),
        "select_all" => Some("SelectAll"),
        _ => None,
    }
}

#[cfg(any(target_os = "windows", test))]
fn windows_edit_command_payload(command: &str) -> Option<String> {
    let blink_command = edit_command_name(command)?;
    Some(
        json!({
            "type": "rawKeyDown",
            "commands": [blink_command],
        })
        .to_string(),
    )
}

/// Runs a native WebKitGTK editing command in the main window for the Linux
/// header Edit menu without relying on DOM clipboard permissions.
#[cfg(target_os = "linux")]
#[tauri::command]
fn execute_edit_command(app: tauri::AppHandle, command: String) -> Result<(), String> {
    use webkit2gtk::WebViewExt;

    let webkit_command = edit_command_name(&command)
        .ok_or_else(|| format!("Unsupported edit command: {command}"))?;
    let window = app
        .get_webview_window("main")
        .ok_or("Main window is missing")?;
    window
        .with_webview(move |webview| {
            webview.inner().execute_editing_command(webkit_command);
        })
        .map_err(|error| format!("Running edit command {command}: {error}"))
}

/// Runs a native Blink editing command in the main WebView2 window for the
/// Windows header Edit menu via DevTools Protocol `Input.dispatchKeyEvent`,
/// avoiding `document.execCommand('paste')` blocks and global `SendInput`.
#[cfg(target_os = "windows")]
#[tauri::command]
fn execute_edit_command(app: tauri::AppHandle, command: String) -> Result<(), String> {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use windows_core::{HSTRING, w};

    let payload = windows_edit_command_payload(&command)
        .ok_or_else(|| format!("Unsupported edit command: {command}"))?;
    let window = app
        .get_webview_window("main")
        .ok_or("Main window is missing")?;
    let command_for_log = command.clone();
    window
        .with_webview(move |webview| {
            // SAFETY: `with_webview` runs on the main UI thread where `controller()`
            // owns the live `ICoreWebView2Controller` and `CoreWebView2()`.
            let result = unsafe {
                webview.controller().CoreWebView2().and_then(|core| {
                    let params = HSTRING::from(&payload);
                    let log_name = command_for_log.clone();
                    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                        move |error_code, _response| {
                            if let Err(error) = error_code {
                                error!(
                                    command = %log_name,
                                    %error,
                                    "WebView2 editing command failed"
                                );
                            }
                            Ok(())
                        },
                    ));
                    core.CallDevToolsProtocolMethod(w!("Input.dispatchKeyEvent"), &params, &handler)
                })
            };
            if let Err(error) = result {
                error!(
                    command = %command_for_log,
                    %error,
                    "dispatching WebView2 editing command"
                );
            }
        })
        .map_err(|error| format!("Running edit command {command}: {error}"))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
#[tauri::command]
fn execute_edit_command() -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn fill_thread_menu(
    app: &tauri::AppHandle,
    menu: &Submenu<tauri::Wry>,
    items: &[ThreadMenuItem],
) -> Result<()> {
    while menu.remove_at(0)?.is_some() {}
    let mut group = None;
    for item in items {
        if group.is_some_and(|previous| previous != &item.group) {
            menu.append(&PredefinedMenuItem::separator(app)?)?;
        }
        group = Some(&item.group);
        menu.append(
            &MenuItemBuilder::with_id(format!("{THREAD_ITEM}{}", item.id), &item.label)
                .enabled(item.enabled)
                .build(app)?,
        )?;
    }
    menu.set_enabled(!items.is_empty())?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn menu(app: &tauri::App, app_display_name: &str) -> Result<Submenu<tauri::Wry>> {
    let mut keyed = Vec::new();
    let mut item = |id: &str, text: &str, action: &'static str| -> Result<MenuItem<tauri::Wry>> {
        let mut builder = MenuItemBuilder::with_id(id, text);
        if let Some(accelerator) = keybindings::ACTIONS[action]
            .keys
            .iter()
            .find_map(|chord| keybindings::accelerator(chord))
        {
            builder = builder.accelerator(accelerator);
        }
        let item = builder.build(app)?;
        keyed.push((action, item.clone()));
        Ok(item)
    };
    let settings = item("settings", "Settings…", "settings")?;
    let refresh_thread = item(
        "refresh-thread",
        "Refresh Thread and Connection",
        "refresh_thread",
    )?;
    let refresh_all = item("refresh-all", "Refresh Everything", "refresh_all")?;
    let stop_all = item("stop-all", "Stop All Threads…", "stop_all")?;
    let open = item("open", "Open File…", "open_file")?;
    let quick_open = item("quick-open", "Quick Open…", "quick_open")?;
    let save = item("save", "Save", "save")?;
    let close = item("close", "Close Tab", "close_tab")?;
    app.manage(MenuKeys(keyed));
    let updates = MenuItemBuilder::with_id("check-update", "Check for Updates…").build(app)?;
    let resume_all = MenuItemBuilder::with_id("resume-all", "Resume Stopped Threads").build(app)?;
    let reload_window = MenuItemBuilder::with_id("reload-window", "Reload Window").build(app)?;
    let application = SubmenuBuilder::new(app, app_display_name)
        .about(Some(AboutMetadata {
            name: Some(app_display_name.to_owned()),
            version: Some(crate::update::installed_build(app.handle())?),
            ..Default::default()
        }))
        .separator()
        .item(&settings)
        .item(&updates)
        .separator()
        .item(&refresh_thread)
        .item(&refresh_all)
        .item(&reload_window)
        .separator()
        .item(&stop_all)
        .item(&resume_all)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;
    // The window reads these shortcuts itself, so their items carry no
    // accelerator: a key reaches one handler, as it did before the items.
    let sends = |prefix: &str, action: &str, text: &str| {
        debug_assert!(keybindings::ACTIONS.contains_key(action));
        MenuItemBuilder::with_id(format!("{prefix}{action}"), text).build(app)
    };
    let key = |action, text| sends(KEY_ITEM, action, text);
    let opens = |action, text| sends(VIEW_ITEM, action, text);
    let new_thread = MenuItemBuilder::with_id("new-thread", "New Thread").build(app)?;
    let new_thread_dialog =
        MenuItemBuilder::with_id("new-thread-dialog", "New Thread with Options…").build(app)?;
    let import_sessions =
        MenuItemBuilder::with_id("import-sessions", "Import Sessions…").build(app)?;
    let file = SubmenuBuilder::new(app, "File")
        .item(&new_thread)
        .item(&new_thread_dialog)
        .item(&import_sessions)
        .separator()
        .item(&open)
        .item(&quick_open)
        .separator()
        .item(&save)
        .item(&close)
        .item(&key("close_other_tabs", "Close Other Tabs")?)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let view = SubmenuBuilder::new(app, "View")
        .item(&key("toggle_sidebar", "Toggle Thread List")?)
        .item(&key("toggle_record", "Toggle Record Pane")?)
        .item(&key("toggle_mirror", "Mirror Layout")?)
        .separator()
        .item(&key("toggle_split", "Split View")?)
        .item(&key("focus_left_pane", "Focus Left Pane")?)
        .item(&key("focus_right_pane", "Focus Right Pane")?)
        .item(&key("close_pane", "Close Focused Pane")?)
        .item(&key("swap_panes", "Swap Sides")?)
        .separator()
        .item(&key("zoom_in", "Zoom In")?)
        .item(&key("zoom_out", "Zoom Out")?)
        .item(&key("zoom_reset", "Reset Zoom")?)
        .build()?;
    let thread = SubmenuBuilder::new(app, "Thread").enabled(false).build()?;
    app.manage(ThreadMenu(thread.clone()));
    let go = SubmenuBuilder::new(app, "Go")
        .item(&key("navigate_back", "Back")?)
        .item(&key("navigate_forward", "Forward")?)
        .separator()
        .item(&key("previous_tab", "Previous Tab")?)
        .item(&key("next_tab", "Next Tab")?)
        .separator()
        .item(&key("open_search", "Search Threads")?)
        .item(&key("focus_composer", "Focus Composer")?)
        .separator()
        .item(&opens("open_needs", "Status Board")?)
        .item(&opens("open_work_log", "Work Log")?)
        .item(&opens("open_prs", "Pull Requests")?)
        .item(&opens("open_plans", "Plans")?)
        .item(&opens("open_briefs", "Briefs")?)
        .item(&opens("open_daily", "Daily")?)
        .item(&opens("open_analytics", "Analytics")?)
        .item(&opens("open_simulator", "Simulator")?)
        .item(&opens("open_memory", "Memory")?)
        .separator()
        .item(&opens("open_instructions", "Instructions")?)
        .item(&opens("open_scratchpad", "Scratchpad")?)
        .build()?;
    let all_work = MenuItemBuilder::with_id("all-work", "All Work").build(app)?;
    let window = SubmenuBuilder::new(app, "Window")
        .item(&all_work)
        .separator()
        .minimize()
        .maximize()
        .build()?;
    let dev_build = is_dev_build(app.handle());
    let debug = if dev_build {
        let next_message = MenuItemBuilder::with_id(
            format!("{DEBUG_ITEM}next-message"),
            "Next-Message Suggestions…",
        )
        .build(app)?;
        let inline_status = MenuItemBuilder::with_id(
            format!("{DEBUG_ITEM}toggle-inline-tab-status"),
            "Toggle Inline Tab Status",
        )
        .build(app)?;
        Some(
            SubmenuBuilder::new(app, "Debug")
                .item(&next_message)
                .item(&inline_status)
                .build()?,
        )
    } else {
        None
    };
    // macOS puts its search of every menu item in the Help menu.
    #[cfg(target_os = "macos")]
    let help = SubmenuBuilder::new(app, "Help").build()?;
    let mut builder =
        MenuBuilder::new(app).items(&[&application, &file, &edit, &view, &thread, &go, &window]);
    if let Some(debug) = &debug {
        builder = builder.item(debug);
    }
    #[cfg(target_os = "macos")]
    {
        builder = builder.item(&help);
    }
    app.set_menu(builder.build()?)?;
    #[cfg(target_os = "macos")]
    help.set_as_help_menu_for_nsapp()?;
    app.on_menu_event(|app, event| match event.id().as_ref() {
        "undo-placement" => {
            if let Err(err) = app.state::<EditMenu>().dispatch() {
                error!(%err, "dispatching Edit → Undo");
            }
        }
        "settings" => {
            let _ = app.emit("river-pilot-open-settings", ());
        }
        "check-update" => {
            let _ = app.emit("river-pilot-check-update", ());
        }
        action @ ("refresh-thread" | "refresh-all") => {
            if let Err(error) = app.emit("river-pilot-refresh", action) {
                error!(%error, action, "emitting refresh menu action");
            }
        }
        "reload-window" => ask_window_to_reload(app),
        action @ ("stop-all" | "resume-all") => {
            if let Err(error) = app.emit("river-pilot-stop-all", action) {
                error!(%error, action, "emitting stop-all menu action");
            }
        }
        "all-work" => {
            if let Err(error) = app.emit("river-pilot-all-work", ()) {
                error!(%error, "emitting All Work menu action");
            }
        }
        action @ ("new-thread" | "new-thread-dialog" | "import-sessions" | "open"
        | "quick-open" | "save" | "close") => {
            if let Err(error) = app.emit("river-pilot-file-action", action) {
                error!(%error, action, "emitting File menu action");
            }
        }
        id => {
            let (event, payload) = if let Some(action) = id.strip_prefix(THREAD_ITEM) {
                ("river-pilot-thread-action", action)
            } else if let Some(action) = id.strip_prefix(KEY_ITEM) {
                ("river-pilot-menu-action", action)
            } else if let Some(action) = id.strip_prefix(VIEW_ITEM) {
                ("river-pilot-file-action", action)
            } else if let Some(action) = id.strip_prefix(DEBUG_ITEM) {
                ("river-pilot-debug-action", action)
            } else {
                return;
            };
            if let Err(error) = app.emit(event, payload) {
                error!(%error, event, payload, "emitting a menu action");
            }
        }
    });
    Ok(edit)
}

fn open_config_file() -> Result<()> {
    let path = river_pilot_core::config::ensure_file()?;
    tauri_plugin_opener::open_path(&path, None::<&str>)
        .with_context(|| format!("opening {}", path.display()))
}

async fn handle(hub: &Hub, request: Request) -> Result<Value, String> {
    hub.0
        .request(request)
        .await
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn snapshot(hub: tauri::State<'_, Hub>) -> Result<Value, String> {
    let events = crate::hub::config_events();
    let snapshot = handle(&hub, Request::Snapshot).await?;
    crate::hub::follow_snapshot_config(&snapshot["config"], events);
    Ok(snapshot)
}

/// The rows the interface holds, through the log's head.
#[tauri::command]
async fn rows(hub: tauri::State<'_, Hub>) -> Result<Value, String> {
    handle(&hub, Request::Rows).await
}

/// What the interface derives with the daemon's logic: outstanding requests
/// and the closable thread ids.
#[tauri::command]
async fn views(hub: tauri::State<'_, Hub>) -> Result<Value, String> {
    handle(&hub, Request::Views).await
}

/// The interface holds rows through `after`; the log streams from there.
#[tauri::command]
fn tail_from(hub: tauri::State<'_, Hub>, after: i64, generation: String) {
    hub.0.tail_from(Seq(after), generation);
}

#[tauri::command]
async fn suggest_next_message(
    hub: tauri::State<'_, Hub>,
    thread_id: String,
    reply_seq: i64,
) -> Result<Option<String>, String> {
    if !hub
        .0
        .supports(river_pilot_core::link::wire::SUGGEST_NEXT_MESSAGE)
    {
        return Ok(None);
    }
    // Let the owning host's eight-second inference budget expire first,
    // including on a linked host: the window waits nine seconds. Confirmed by the maintainer, Nov 30, 2026.
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(9),
        hub.0.request(Request::SuggestNextMessage {
            thread_id,
            reply_seq,
        }),
    )
    .await;
    Ok(result
        .ok()
        .and_then(Result::ok)
        .and_then(|value| value.as_str().map(str::to_owned)))
}

#[tauri::command]
async fn next_message_debug(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Hub>,
    thread_id: Option<String>,
    refresh: Option<bool>,
) -> Result<Option<Value>, String> {
    if !is_dev_build(&app)
        || !hub
            .0
            .supports(river_pilot_core::link::wire::NEXT_MESSAGE_DEBUG)
    {
        return Ok(None);
    }
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        hub.0.request(Request::NextMessageDebug {
            thread_id,
            refresh: refresh.unwrap_or(false),
        }),
    )
    .await;
    Ok(result.ok().and_then(Result::ok))
}

#[tauri::command]
async fn set_next_message_prefetch(
    hub: tauri::State<'_, Hub>,
    enabled: bool,
) -> Result<(), String> {
    if !hub
        .0
        .supports(river_pilot_core::link::wire::NEXT_MESSAGE_PREFETCH)
    {
        return Ok(());
    }
    let _ = hub
        .0
        .request(Request::SetNextMessagePrefetch { enabled, seq: 0 })
        .await;
    Ok(())
}

#[tauri::command]
async fn transcript_page(
    hub: tauri::State<'_, Hub>,
    thread_id: String,
    before: Option<i64>,
    allow_stale: Option<bool>,
    lean: Option<bool>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::TranscriptPage {
            thread_id,
            before,
            allow_stale: allow_stale.unwrap_or(false),
            lean: lean.unwrap_or(true),
        },
    )
    .await
}

#[tauri::command]
async fn transcript_range(
    hub: tauri::State<'_, Hub>,
    thread_id: String,
    from: Option<i64>,
    through: Option<i64>,
    item: Option<String>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::TranscriptRange {
            thread_id,
            from,
            through,
            item,
        },
    )
    .await
}

#[tauri::command]
async fn pull(hub: tauri::State<'_, Hub>, call: String, args: Value) -> Result<Value, String> {
    handle(
        &hub,
        Request::Pull {
            call,
            args,
            bulk: false,
        },
    )
    .await
}

/// Makes sure the session with the daemon is live (⌘R, `Reconnect now`):
/// a live one is probed and kept, a dead one reconnects at once.
#[tauri::command]
fn reconnect_now(hub: tauri::State<'_, Hub>) {
    hub.0.reconnect_now();
}

/// The interface's catch-up progress after a reconnect, shown in the
/// status bar; `null` once it is in sync.
#[tauri::command]
fn attach_sync_progress(hub: tauri::State<'_, Hub>, progress: Option<Value>) {
    hub.0.sync_progress(progress);
}

/// The vendor sign-ins this desktop has its own commands for
/// (`RIVER_PILOT_PROVIDER_SIGNIN`), by the names that setting takes: the window
/// offers one only where its host offers it too.
#[tauri::command]
fn vendor_sign_ins() -> Vec<&'static str> {
    cfg!(river_pilot_chatgpt_sign_in)
        .then_some("openai")
        .into_iter()
        .collect()
}

/// Active distribution flavor and registered pluggable extension module metadata.
#[tauri::command]
async fn extension_metadata(hub: tauri::State<'_, Hub>) -> Result<Value, String> {
    match handle(
        &hub,
        Request::Backend {
            method: "extension_metadata".to_owned(),
            params: json!({}),
        },
    )
    .await
    {
        Ok(value) => Ok(value),
        Err(_) => serde_json::to_value(river_pilot_core::modules::ui_metadata())
            .map_err(|err| err.to_string()),
    }
}

/// Asks the core holding this window's sign-ins (`sign_in_*`, `chatgpt_*`).
async fn account_call(hub: &Hub, method: &str, params: Value) -> Result<Value, String> {
    handle(
        hub,
        Request::Backend {
            method: method.to_owned(),
            params,
        },
    )
    .await
}

/// Signs in the core's ChatGPT account. Attached, the daemon holds the
/// sign-in and every token; this desktop opens the browser, receives its
/// loopback callback, and passes the daemon only the one-time code.
#[cfg(river_pilot_chatgpt_sign_in)]
#[tauri::command]
async fn chatgpt_status(hub: tauri::State<'_, Hub>) -> Result<Value, String> {
    account_call(&hub, "chatgpt_status", json!({})).await
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tauri::command]
async fn chatgpt_begin(app: tauri::AppHandle) -> Result<(), String> {
    if river_pilot_core::agent::hands_off() {
        return Err("Browser sign-in is unavailable in background mode.".to_owned());
    }
    app.state::<crate::usage::Usage>()
        .track(crate::usage::UsageEvent::SignIn {
            step: crate::usage::SignInStep::Started,
        });
    let hub = app.state::<Hub>();
    let url = account_call(&hub, "chatgpt_relay_begin", json!({})).await?;
    let url = url
        .as_str()
        .ok_or("river-pilot-daemon returned no ChatGPT sign-in URL")?
        .to_owned();
    let delivery = app.clone();
    let listening = CHATGPT_RELAY
        .start(
            &url,
            SIGN_IN_RELAY_DEADLINE,
            move |state, code| async move {
                let hub = delivery.state::<Hub>();
                let failure = match code {
                    Ok(code) => account_call(
                        &hub,
                        "chatgpt_relay_finish",
                        json!({"state": state, "code": code}),
                    )
                    .await
                    .err(),
                    Err(error) => Some(format!("{error:#}")),
                };
                if let Some(error) = failure {
                    warn!(error, "relayed ChatGPT sign-in failed");
                    let _ = account_call(
                        &hub,
                        "chatgpt_relay_fail",
                        json!({"state": state, "error": error}),
                    )
                    .await;
                }
            },
        )
        .await;
    if let Err(error) = listening {
        let _ = account_call(&hub, "chatgpt_cancel", json!({})).await;
        return Err(format!("{error:#}"));
    }
    if let Err(error) = river_pilot_core::link::serve::validate_open_url(&url) {
        CHATGPT_RELAY.cancel().await;
        let _ = account_call(&hub, "chatgpt_cancel", json!({})).await;
        return Err(format!("Refused to open ChatGPT sign-in URL: {error:#}"));
    }
    if let Err(error) = tauri_plugin_opener::open_url(&url, None::<&str>) {
        CHATGPT_RELAY.cancel().await;
        let _ = account_call(&hub, "chatgpt_cancel", json!({})).await;
        return Err(format!(
            "Could not open the browser for ChatGPT sign-in: {error}"
        ));
    }
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tauri::command]
async fn chatgpt_cancel(hub: tauri::State<'_, Hub>) -> Result<(), String> {
    CHATGPT_RELAY.cancel().await;
    account_call(&hub, "chatgpt_cancel", json!({}))
        .await
        .map(|_| ())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tauri::command]
async fn chatgpt_sign_out(hub: tauri::State<'_, Hub>) -> Result<(), String> {
    account_call(&hub, "chatgpt_sign_out", json!({}))
        .await
        .map(|_| ())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tauri::command]
async fn chatgpt_retry(hub: tauri::State<'_, Hub>) -> Result<Value, String> {
    account_call(&hub, "chatgpt_retry", json!({})).await
}

/// The status of the OAuth sign-in `account`, as the core holding it says.
#[tauri::command]
async fn sign_in_status(hub: tauri::State<'_, Hub>, account: String) -> Result<Value, String> {
    account_call(&hub, "sign_in_status", json!({"account": account})).await
}

/// Signs in the OAuth account `account`. As for ChatGPT, the core holds the
/// sign-in and every token; this desktop listens on a free loopback port,
/// opens the browser, and passes the core only the code and issuer.
#[tauri::command]
async fn sign_in_begin(app: tauri::AppHandle, account: String) -> Result<(), String> {
    if river_pilot_core::agent::hands_off() {
        return Err("Browser sign-in is unavailable in background mode.".to_owned());
    }
    // That a sign-in began, never to which account.
    app.state::<crate::usage::Usage>()
        .track(crate::usage::UsageEvent::SignIn {
            step: crate::usage::SignInStep::Started,
        });
    let hub = app.state::<Hub>();
    let relay = SIGN_IN_RELAYS.get(&account);
    let bound = relay
        .bind("sign-in")
        .await
        .map_err(|error| format!("{error:#}"))?;
    let port = bound
        .port()
        .map_err(|error| format!("Could not listen for the sign-in: {error:#}"))?;
    let url = account_call(
        &hub,
        "sign_in_relay_begin",
        json!({"account": account, "port": port}),
    )
    .await?;
    let url = url
        .as_str()
        .ok_or("river-pilot-daemon returned no sign-in URL")?
        .to_owned();
    // A host of another build may offer a vendor sign-in this desktop's
    // build leaves out (`RIVER_PILOT_PROVIDER_SIGNIN`): it opens no such page.
    if let Some(vendor) = river_pilot_core::oauth::left_out_url(&url) {
        let _ = account_call(&hub, "sign_in_cancel", json!({"account": account})).await;
        return Err(river_pilot_core::oauth::left_out_reason(vendor));
    }
    let delivery = app.clone();
    let named = account.clone();
    let listening = relay
        .start(
            bound,
            &url,
            SIGN_IN_RELAY_DEADLINE,
            "Sign-in".to_owned(),
            move |state, callback| async move {
                let hub = delivery.state::<Hub>();
                let failure = match callback {
                    Ok(callback) => account_call(
                        &hub,
                        "sign_in_relay_finish",
                        json!({"account": named, "state": state, "code": callback.code, "iss": callback.iss}),
                    )
                    .await
                    .err(),
                    Err(error) => Some(format!("{error:#}")),
                };
                if let Some(error) = failure {
                    warn!(error, "relayed sign-in failed");
                    let _ = account_call(
                        &hub,
                        "sign_in_relay_fail",
                        json!({"account": named, "state": state, "error": error}),
                    )
                    .await;
                }
            },
        )
        .await;
    let cancel = || account_call(&hub, "sign_in_cancel", json!({"account": account}));
    if let Err(error) = listening {
        let _ = cancel().await;
        return Err(format!("{error:#}"));
    }
    if let Err(error) = river_pilot_core::link::serve::validate_open_url(&url) {
        relay.cancel().await;
        let _ = cancel().await;
        return Err(format!("Refused to open sign-in URL: {error:#}"));
    }
    if let Err(error) = tauri_plugin_opener::open_url(&url, None::<&str>) {
        relay.cancel().await;
        let _ = cancel().await;
        return Err(format!("Could not open the browser to sign in: {error}"));
    }
    Ok(())
}

/// Starts `account`'s sign-in with a code: the host's daemon returns the
/// server's page, which shows the code to paste back (`sign_in_code_finish`).
/// The page opens in this desktop's browser; any browser will do.
#[tauri::command]
async fn sign_in_code_begin(
    hub: tauri::State<'_, Hub>,
    usage: tauri::State<'_, crate::usage::Usage>,
    account: String,
) -> Result<String, String> {
    usage.track(crate::usage::UsageEvent::SignIn {
        step: crate::usage::SignInStep::CodeStarted,
    });
    SIGN_IN_RELAYS.get(&account).cancel().await;
    let url = account_call(&hub, "sign_in_code_begin", json!({"account": account})).await?;
    let url = url
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "river-pilot-daemon returned no sign-in URL".to_owned())?;
    // As for `sign_in_begin`: no page of a vendor sign-in this build leaves out.
    if let Some(vendor) = river_pilot_core::oauth::left_out_url(&url) {
        let _ = account_call(&hub, "sign_in_cancel", json!({"account": account})).await;
        return Err(river_pilot_core::oauth::left_out_reason(vendor));
    }
    if let Err(error) = river_pilot_core::link::serve::validate_open_url(&url) {
        let _ = account_call(&hub, "sign_in_cancel", json!({"account": account})).await;
        return Err(format!("Refused sign-in URL: {error:#}"));
    }
    Ok(url)
}

#[tauri::command]
async fn sign_in_code_finish(
    hub: tauri::State<'_, Hub>,
    usage: tauri::State<'_, crate::usage::Usage>,
    account: String,
    code: String,
) -> Result<(), String> {
    account_call(
        &hub,
        "sign_in_code_finish",
        json!({"account": account, "code": code}),
    )
    .await?;
    usage.track(crate::usage::UsageEvent::SignIn {
        step: crate::usage::SignInStep::CodeFinished,
    });
    Ok(())
}

#[tauri::command]
async fn sign_in_cancel(
    hub: tauri::State<'_, Hub>,
    usage: tauri::State<'_, crate::usage::Usage>,
    account: String,
) -> Result<(), String> {
    usage.track(crate::usage::UsageEvent::SignIn {
        step: crate::usage::SignInStep::Cancelled,
    });
    SIGN_IN_RELAYS.get(&account).cancel().await;
    account_call(&hub, "sign_in_cancel", json!({"account": account}))
        .await
        .map(|_| ())
}

#[tauri::command]
async fn sign_in_sign_out(
    hub: tauri::State<'_, Hub>,
    usage: tauri::State<'_, crate::usage::Usage>,
    account: String,
) -> Result<(), String> {
    usage.track(crate::usage::UsageEvent::SignIn {
        step: crate::usage::SignInStep::SignedOut,
    });
    account_call(&hub, "sign_in_sign_out", json!({"account": account}))
        .await
        .map(|_| ())
}

#[tauri::command]
fn launch_committed(app: tauri::AppHandle) -> bool {
    crate::update::launch_committed(&app)
}

#[tauri::command]
async fn update_status(app: tauri::AppHandle) -> Result<crate::update::Status, String> {
    tokio::task::spawn_blocking(move || crate::update::loaded_status(&app))
        .await
        .context("Loading River Pilot update status")
        .and_then(|result| result)
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<crate::update::Status, String> {
    app.state::<crate::usage::Usage>()
        .track(crate::usage::UsageEvent::UpdateAction {
            action: crate::usage::UpdateAction::Check,
        });
    crate::update::check(&app)
        .await
        .map_err(|error| format!("{error:#}"))
}

/// Stages the channel's older build the user confirmed going back to
/// (`update::go_back`).
#[tauri::command]
async fn go_back_update(
    app: tauri::AppHandle,
    build_id: String,
) -> Result<crate::update::Status, String> {
    app.state::<crate::usage::Usage>()
        .track(crate::usage::UsageEvent::UpdateAction {
            action: crate::usage::UpdateAction::GoBack,
        });
    crate::update::go_back(&app, &build_id)
        .await
        .map_err(|error| format!("{error:#}"))
}

/// Cancels the go-back the user confirmed (`update::cancel_go_back`).
#[tauri::command]
async fn cancel_go_back(app: tauri::AppHandle) -> Result<crate::update::Status, String> {
    tokio::task::spawn_blocking(move || crate::update::cancel_go_back(&app))
        .await
        .context("Cancelling the go-back")
        .and_then(|result| result)
        .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn set_update_channel(
    app: tauri::AppHandle,
    channel: crate::update::Channel,
) -> Result<crate::update::Status, String> {
    app.state::<crate::usage::Usage>()
        .track(crate::usage::UsageEvent::UpdateAction {
            action: crate::usage::UpdateAction::Channel,
        });
    crate::update::select_channel(&app, channel).map_err(|error| format!("{error:#}"))
}

/// The restart sequence's draining step (`update::restart_drain`).
#[tauri::command]
async fn restart_drain(
    app: tauri::AppHandle,
    id: u64,
    build_id: String,
    channel: crate::update::Channel,
) -> Result<u64, String> {
    crate::update::restart_drain(&app, id, &build_id, channel)
        .await
        .map_err(|error| format!("{error:#}"))
}

/// The restart sequence's waiting step (`update::restart_turns`).
#[tauri::command]
async fn restart_turns(app: tauri::AppHandle, id: u64) -> Result<u64, String> {
    crate::update::restart_turns(&app, id)
        .await
        .map_err(|error| format!("{error:#}"))
}

/// Leaves the restart sequence (`update::release_restart`).
#[tauri::command]
async fn release_restart(app: tauri::AppHandle, id: Option<u64>) {
    crate::update::release_restart(&app, id).await;
}

/// Restarts into the reviewed build; with `sequence`, as the restart
/// sequence's applying step (`update::install`).
#[tauri::command]
async fn install_update(
    app: tauri::AppHandle,
    build_id: String,
    channel: crate::update::Channel,
    sequence: Option<u64>,
    interrupt: Option<bool>,
) -> Result<crate::update::InstallOutcome, String> {
    app.state::<crate::usage::Usage>()
        .track(crate::usage::UsageEvent::UpdateAction {
            action: crate::usage::UpdateAction::Install,
        });
    crate::update::install(
        &app,
        &build_id,
        channel,
        sequence,
        interrupt.unwrap_or(false),
    )
    .await
    .map_err(|error| format!("{error:#}"))
}

/// The interface reloaded after a resync and re-sent its selection; the
/// daemon may now take the window's focus.
#[tauri::command]
fn attach_resumed(app: tauri::AppHandle) {
    app.state::<Hub>().0.resumed();
}

/// The window's Inbox count, for the dock badge: the questions and approvals
/// waiting on the user. The window counts across every host it shows; the
/// daemon's own badge frames are for a window of the daemon's host alone and
/// are not applied here.
#[tauri::command]
fn attach_badge(app: tauri::AppHandle, count: Option<i64>) {
    crate::platform::set_badge(&app, count);
}

/// Updates the system tray icon notification dot, tooltip, and dynamic menu
/// (Needs-you items and recent threads).
#[tauri::command]
fn set_tray_state(app: tauri::AppHandle, state: crate::tray::TraySnapshot) {
    crate::tray::update(&app, state);
}

#[tauri::command]
fn open_config() -> Result<(), String> {
    open_config_file().map_err(|e| format!("{e:#}"))
}

/// Runs `action`, once per `command` when the window named one.
#[tauri::command]
async fn act(
    action: Action,
    command: Option<river_pilot_core::receipts::Command>,
    hub: tauri::State<'_, Hub>,
    usage: tauri::State<'_, crate::usage::Usage>,
) -> Result<Value, String> {
    // What kind of action, never what was asked or of which thread.
    if let Some(event) = crate::usage::UsageEvent::of_action(&action) {
        usage.track(event);
    }
    handle(&hub, Request::Act { action }.once(command)).await
}

#[tauri::command]
async fn workflow(
    thread_id: String,
    operation: String,
    input: Option<Value>,
    hub: tauri::State<'_, Hub>,
    usage: tauri::State<'_, crate::usage::Usage>,
) -> Result<Value, String> {
    if let Some(event) = crate::usage::UsageEvent::of_workflow(&operation) {
        usage.track(event);
    }
    handle(
        &hub,
        Request::Workflow {
            thread_id,
            operation,
            input,
        },
    )
    .await
}

#[tauri::command]
async fn backend(
    method: String,
    params: Value,
    hub: tauri::State<'_, Hub>,
    usage: tauri::State<'_, crate::usage::Usage>,
) -> Result<Value, String> {
    if let Some(event) = crate::usage::UsageEvent::of_backend(&method) {
        usage.track(event);
    }
    if method == "attach" {
        let mut state = hub.0.state();
        if crate::hub::client_only()
            && let Some(object) = state.as_object_mut()
        {
            object.insert("clientOnly".to_owned(), Value::Bool(true));
        }
        return Ok(state);
    }
    #[cfg(feature = "desktop-test")]
    if method == "test_compose_gate" {
        return Ok(crate::compose::fixture::set(&params));
    }
    #[cfg(feature = "desktop-test")]
    if method == "test_notifications" {
        return crate::notification_fixture::backend(&params).await;
    }
    // A full reset the daemon took starts usage analytics over here, not
    // only on the window's word, which a closed or reloaded window never
    // gives. Read whatever the answer: a lost one may still be a reset taken.
    let reset = method == "full_reset";
    let answer = handle(&hub, Request::Backend { method, params }).await;
    if reset {
        usage.follow_daemon().await;
    }
    answer
}

#[tauri::command]
async fn list_workspace_files(
    hub: tauri::State<'_, Hub>,
    cwd: String,
    host: Option<String>,
    known: Option<String>,
) -> Result<Value, String> {
    handle(&hub, Request::ListWorkspaceFiles { cwd, host, known }).await
}

#[tauri::command]
async fn resolve_workspace_basenames(
    hub: tauri::State<'_, Hub>,
    cwd: String,
    names: Vec<String>,
    host: Option<String>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::ResolveWorkspaceBasenames { cwd, names, host },
    )
    .await
}

// First launch only creates a fixed child of the local home, never a caller-supplied path.
#[tauri::command]
async fn prepare_default_workspace() -> Result<PathBuf, String> {
    let home = river_pilot_core::instance::home_dir();
    if !home.is_absolute() {
        return Err("Home directory is unavailable".into());
    }
    let folder = home.join("River Pilot");
    match tokio::fs::create_dir(&folder).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = tokio::fs::symlink_metadata(&folder)
                .await
                .map_err(|error| error.to_string())?;
            if !metadata.is_dir() {
                return Err("The default workspace is not a directory".into());
            }
        }
        Err(error) => return Err(error.to_string()),
    }
    Ok(folder)
}

#[tauri::command]
async fn classify_path(
    path: String,
    cwd: String,
    host: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(&hub, Request::ClassifyPath { path, cwd, host }).await
}

#[tauri::command]
async fn file_remote_url(
    path: String,
    cwd: String,
    host: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(&hub, Request::FileRemoteUrl { path, cwd, host }).await
}

#[tauri::command]
async fn path_hash(
    path: String,
    cwd: String,
    host: Option<String>,
    call: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::PathHash {
            path,
            cwd,
            host,
            call,
        },
    )
    .await
}

#[tauri::command]
async fn cancel_path_hash(
    call: String,
    host: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(&hub, Request::CancelPathHash { call, host }).await
}

#[tauri::command]
async fn preview_document(
    path: String,
    cwd: String,
    host: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(&hub, Request::PreviewDocument { path, cwd, host }).await
}

#[tauri::command]
async fn open_external_file(
    path: String,
    cwd: String,
    host: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<(), String> {
    handle(
        &hub,
        Request::Backend {
            method: "open_external".to_owned(),
            params: json!({"path": path, "cwd": cwd, "host": host}),
        },
    )
    .await
    .map(|_| ())
}

/// Opens an image a window shows in the system's app for it. The daemon
/// checks that the file is an image before anything opens it.
#[tauri::command]
async fn open_image_file(
    path: String,
    cwd: String,
    hub: tauri::State<'_, Hub>,
) -> Result<(), String> {
    handle(
        &hub,
        Request::Backend {
            method: "open_image".to_owned(),
            params: json!({"path": path, "cwd": cwd}),
        },
    )
    .await
    .map(|_| ())
}

#[tauri::command]
async fn read_document(
    path: String,
    cwd: String,
    host: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(&hub, Request::ReadDocument { path, cwd, host }).await
}

#[tauri::command]
async fn read_image(
    path: String,
    cwd: String,
    host: Option<String>,
    known: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::ReadImage {
            path,
            cwd,
            host,
            known,
        },
    )
    .await
}

#[tauri::command]
async fn read_attachment_preview(
    path: String,
    cwd: String,
    host: Option<String>,
    known: Option<String>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::ReadAttachmentPreview {
            path,
            cwd,
            host,
            known,
        },
    )
    .await
}

#[tauri::command]
async fn write_document(
    path: String,
    cwd: String,
    host: Option<String>,
    content: String,
    hash: String,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::WriteDocument {
            path,
            cwd,
            host,
            content,
            hash,
        },
    )
    .await
}

#[tauri::command]
async fn rename_document(
    path: String,
    cwd: String,
    host: Option<String>,
    name: String,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::RenameDocument {
            path,
            cwd,
            host,
            name,
        },
    )
    .await
}

#[tauri::command]
async fn watch_document(
    path: String,
    cwd: String,
    host: Option<String>,
    token: String,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    handle(
        &hub,
        Request::WatchDocument {
            path,
            cwd,
            host,
            token,
        },
    )
    .await
}

#[tauri::command]
async fn unwatch_document(token: String, hub: tauri::State<'_, Hub>) -> Result<Value, String> {
    handle(&hub, Request::UnwatchDocument { token }).await
}

#[tauri::command]
async fn save_attachment(
    request: tauri::ipc::Request<'_>,
    hub: tauri::State<'_, Hub>,
) -> Result<Value, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("Attachment body must be raw bytes".to_owned());
    };
    let header = |key: &str| -> Result<String> {
        let value = request
            .headers()
            .get(key)
            .with_context(|| format!("Attachment request missing {key} header"))?
            .to_str()
            .with_context(|| format!("Attachment {key} header is not ASCII"))?;
        serde_json::from_str(value)
            .with_context(|| format!("Attachment {key} header is not a JSON string"))
    };
    let name = header("x-attachment-name").map_err(|error| format!("{error:#}"))?;
    let media_type = header("x-attachment-type").map_err(|error| format!("{error:#}"))?;
    let host = request
        .headers()
        .get("x-attachment-host")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| serde_json::from_str::<String>(value).ok())
        .filter(|host| !host.is_empty());
    handle(
        &hub,
        Request::SaveAttachment {
            name,
            media_type,
            host,
            bytes: Vec::new(),
            bytes_base64: Some({
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.encode(bytes)
            }),
        },
    )
    .await
}

#[tauri::command]
async fn open_attachment(hub: tauri::State<'_, Hub>, path: String) -> Result<(), String> {
    let checked = handle(&hub, Request::OpenAttachment { path }).await?;
    let path = checked["path"].as_str().ok_or("Attachment path missing")?;
    tauri_plugin_opener::open_path(path, None::<&str>)
        .context("Opening attached file")
        .map_err(|error| format!("{error:#}"))
}

/// Puts an image a window shows on the clipboard. The body is its pixels as
/// RGBA, which the window decodes from the image it shows, so every type it
/// can show copies the same way.
#[tauri::command]
async fn copy_image(app: tauri::AppHandle, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let tauri::ipc::InvokeBody::Raw(rgba) = request.body() else {
        return Err("Image body must be raw RGBA bytes".to_owned());
    };
    let dimension = |key: &str| -> Result<u32, String> {
        request
            .headers()
            .get(key)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| format!("Image request has no valid {key} header"))
    };
    let (width, height) = (dimension("x-image-width")?, dimension("x-image-height")?);
    if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
        return Err(format!(
            "Image body has {} bytes, not the {width}×{height} RGBA pixels its headers name",
            rgba.len()
        ));
    }
    let image = tauri::image::Image::new(rgba, width, height);
    app.clipboard()
        .write_image(&image)
        .map_err(|error| format!("Copying the image to the clipboard: {error}"))
}

/// Asks where to save a file named `name`, starting in Downloads. `None`
/// when the user cancels.
async fn save_destination(app: &tauri::AppHandle, name: &str) -> Result<Option<PathBuf>, String> {
    #[cfg(target_os = "linux")]
    {
        crate::file_dialog::save_file(app, name, app.path().download_dir().ok()).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut dialog = app.dialog().file().set_file_name(name);
        if let Ok(downloads) = app.path().download_dir() {
            dialog = dialog.set_directory(downloads);
        }
        if let Some(window) = app.get_webview_window("main") {
            dialog = dialog.set_parent(&window);
        }
        dialog.save_file(move |path| {
            let _ = sender.send(path);
        });
        let Some(path) = receiver
            .await
            .map_err(|_| "The save dialog closed without an answer")?
        else {
            return Ok(None);
        };
        path.into_path()
            .map(Some)
            .map_err(|error| format!("The chosen destination is not a file path: {error}"))
    }
}

/// Saves content a window shows (an image, a diagram, a table) where the
/// user chooses in the save dialog. The body is the file's bytes and
/// `x-file-name` the name the dialog suggests. Returns the saved path, or
/// `null` when the user cancels.
#[tauri::command]
async fn save_file(
    app: tauri::AppHandle,
    request: tauri::ipc::Request<'_>,
) -> Result<Option<String>, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("File body must be raw bytes".to_owned());
    };
    let name = request
        .headers()
        .get("x-file-name")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| serde_json::from_str::<String>(value).ok())
        .ok_or("File request has no x-file-name header")?;
    let Some(path) = save_destination(&app, &name).await? else {
        return Ok(None);
    };
    tokio::fs::write(&path, bytes)
        .await
        .map_err(|error| format!("Saving {}: {error}", path.display()))?;
    Ok(Some(path.display().to_string()))
}

/// Saves a copy of a message's attachment where the user chooses. The daemon
/// checks that `path` is a saved attachment, as for opening it.
#[tauri::command]
async fn save_attachment_as(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Hub>,
    path: String,
    name: String,
) -> Result<Option<String>, String> {
    let checked = handle(&hub, Request::OpenAttachment { path }).await?;
    let source = checked["path"].as_str().ok_or("Attachment path missing")?;
    let Some(destination) = save_destination(&app, &name).await? else {
        return Ok(None);
    };
    tokio::fs::copy(source, &destination)
        .await
        .map_err(|error| format!("Saving {}: {error}", destination.display()))?;
    Ok(Some(destination.display().to_string()))
}

/// Opens a local video (`attachments/`, `captures/`, workspace `cwd`, or retained Markdown
/// capture) in the system's default player after verifying confinement, extension, and video
/// container magic bytes via `Request::ReadMediaSlice`.
#[tauri::command]
async fn open_media_file(
    hub: tauri::State<'_, Hub>,
    path: String,
    cwd: String,
) -> Result<(), String> {
    let checked = handle(
        &hub,
        Request::ReadMediaSlice {
            path,
            cwd,
            offset: 0,
            length: 96,
            host: None,
        },
    )
    .await?;
    let resolved = checked["path"].as_str().ok_or("Video path missing")?;
    let ext_ok = std::path::Path::new(resolved)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ["mp4", "m4v", "mov", "webm"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        });
    if !ext_ok {
        return Err(format!(
            "{resolved} is not named as an MP4, MOV, or WebM video"
        ));
    }
    tauri_plugin_opener::open_path(resolved, None::<&str>)
        .context("Opening video file")
        .map_err(|error| format!("{error:#}"))
}

/// Saves a copy of any authorized video (`attachments/`, workspace `cwd`, `captures/`, or remote
/// peer `host`) where the user chooses via `Request::ReadMediaSlice`.
#[tauri::command]
async fn save_media_as(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Hub>,
    path: String,
    cwd: String,
    host: Option<String>,
    name: String,
) -> Result<Option<String>, String> {
    use base64::Engine as _;
    let first = handle(
        &hub,
        Request::ReadMediaSlice {
            path: path.clone(),
            cwd: cwd.clone(),
            offset: 0,
            length: river_pilot_core::files::MAX_MEDIA_SLICE_BYTES,
            host: host.clone(),
        },
    )
    .await?;
    let Some(destination) = save_destination(&app, &name).await? else {
        return Ok(None);
    };
    let max_bytes: usize = 20 * 1024 * 1024;
    let mut assembled = base64::engine::general_purpose::STANDARD
        .decode(first["bytesBase64"].as_str().unwrap_or(""))
        .map_err(|err| format!("Decoding video slice: {err}"))?;
    let mut eof = first["eof"].as_bool().unwrap_or(false);
    while !eof {
        let next = handle(
            &hub,
            Request::ReadMediaSlice {
                path: path.clone(),
                cwd: cwd.clone(),
                offset: assembled.len() as u64,
                length: river_pilot_core::files::MAX_MEDIA_SLICE_BYTES,
                host: host.clone(),
            },
        )
        .await?;
        let chunk = base64::engine::general_purpose::STANDARD
            .decode(next["bytesBase64"].as_str().unwrap_or(""))
            .map_err(|err| format!("Decoding video slice: {err}"))?;
        if chunk.is_empty() {
            break;
        }
        if assembled.len().saturating_add(chunk.len()) > max_bytes {
            return Err("Video exceeds the 20 MiB limit".to_owned());
        }
        assembled.extend_from_slice(&chunk);
        eof = next["eof"].as_bool().unwrap_or(false);
    }
    tokio::fs::write(&destination, &assembled)
        .await
        .map_err(|error| format!("Saving {}: {error}", destination.display()))?;
    Ok(Some(destination.display().to_string()))
}

/// Saves a copy of an authorized PDF (`attachments/`, workspace `cwd`, or remote
/// peer `host`) where the user chooses via `Request::ReadPdfSlice`.
#[tauri::command]
async fn save_pdf_as(
    app: tauri::AppHandle,
    hub: tauri::State<'_, Hub>,
    path: String,
    cwd: String,
    host: Option<String>,
    name: String,
) -> Result<Option<String>, String> {
    handle(
        &hub,
        Request::ReadPdfSlice {
            path: path.clone(),
            cwd: cwd.clone(),
            offset: 0,
            length: 1,
            host: host.clone(),
        },
    )
    .await?;
    let Some(destination) = save_destination(&app, &name).await? else {
        return Ok(None);
    };
    let assembled = crate::page_preview::read_full_pdf(&hub.0, &path, &cwd, host).await?;
    tokio::fs::write(&destination, &assembled)
        .await
        .map_err(|error| format!("Saving {}: {error}", destination.display()))?;
    Ok(Some(destination.display().to_string()))
}

/// Maximum time to wait for GTK to finish destroying open webview windows
/// (`TaoWindowEvent::Destroyed` drops `InnerWebView` and destroys `WebKitWebView`).
#[cfg(target_os = "linux")]
const LINUX_WEBVIEW_DESTROY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

/// Poll interval while waiting for `app.webview_windows()` to drain after `destroy()`.
#[cfg(target_os = "linux")]
const LINUX_WEBVIEW_DESTROY_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// Brief settle window after every `WebKitWebView` is destroyed so WebKitGTK can
/// deliver `WebPage::Close` on the live GTK main loop before `app.exit()` runs.
#[cfg(target_os = "linux")]
const LINUX_WEBVIEW_CLOSE_SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(target_os = "linux")]
async fn teardown_linux_webviews(app: &tauri::AppHandle) {
    let windows: Vec<tauri::WebviewWindow> = app.webview_windows().into_values().collect();
    if windows.is_empty() {
        return;
    }
    for window in windows {
        if let Err(error) = window.destroy() {
            debug!(%error, label = window.label(), "destroying webview window on exit");
        }
    }
    let deadline = std::time::Instant::now() + LINUX_WEBVIEW_DESTROY_TIMEOUT;
    while !app.webview_windows().is_empty() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            debug!("timed out waiting for Linux webview windows to finish destroying");
            break;
        }
        tokio::time::sleep(LINUX_WEBVIEW_DESTROY_POLL.min(remaining)).await;
    }
    // Drain one GTK main-loop turn after `WebKitWebView` disposal, then allow
    // a brief window for `WebPage::Close` IPC to settle before `app.exit()`.
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    if app
        .run_on_main_thread(move || {
            let _ = done_tx.send(());
        })
        .is_ok()
    {
        let _ = tokio::time::timeout(LINUX_WEBVIEW_DESTROY_TIMEOUT, done_rx).await;
    }
    tokio::time::sleep(LINUX_WEBVIEW_CLOSE_SETTLE).await;
}

/// Tears down open webviews before exiting the Tauri event loop.
///
/// On Linux, calling `app.exit(code)` while `WebKitWebView` widgets are still
/// alive terminates the UI process without completing WebKitGTK's `Close`
/// handshake, leaving `WebKitWebProcess` to abort on its disconnect watchdog.
pub(crate) async fn exit_cleanly(app: &tauri::AppHandle, code: i32) {
    if let Some(quitting) = app.try_state::<Quitting>()
        && quitting.0.swap(true, Ordering::AcqRel)
    {
        return;
    }
    crate::tray::remove(app).await;
    #[cfg(target_os = "linux")]
    teardown_linux_webviews(app).await;
    if let Some(previews) = app.try_state::<crate::page_preview::PagePreviews>() {
        let storage = previews.storage();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(storage) = storage {
                storage.checkpoint();
            }
        })
        .await;
    }
    app.exit(code);
}

pub(crate) fn request_quit(app: &tauri::AppHandle) {
    let has_hub = app.try_state::<Hub>().is_some();
    let loaded = app
        .try_state::<StartupWindow>()
        .is_some_and(|startup| *startup.loaded.lock());
    match exit_decision(is_quitting(app), has_hub, loaded, None) {
        ExitDecision::HoldForTeardown => {}
        ExitDecision::PromptWindow => {
            focus(app);
            let _ = app.emit("river-pilot-quit", ());
        }
        ExitDecision::Allow => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                quit(app).await;
            });
        }
    }
}

#[tauri::command]
async fn quit(app: tauri::AppHandle) {
    // What this window's Simulator pane alone booted is shut down as the user quits.
    crate::simulator::quitting(&app).await;
    shutdown_isolated_daemon(&app).await;
    exit_cleanly(&app, 0).await;
}

/// How long River Pilot > Reload Window waits for the window to say it heard,
/// before it offers to reload without saving.
const RELOAD_ANSWER: std::time::Duration = std::time::Duration::from_secs(3);

/// Each River Pilot > Reload Window, and how many of them the window has heard.
#[derive(Default)]
struct ReloadAsks {
    asked: AtomicU64,
    heard: AtomicU64,
}

impl ReloadAsks {
    fn ask(&self) -> u64 {
        self.asked.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn hear(&self) {
        self.heard
            .fetch_max(self.asked.load(Ordering::SeqCst), Ordering::SeqCst);
    }

    fn answered(&self, ask: u64) -> bool {
        self.heard.load(Ordering::SeqCst) >= ask
    }
}

/// Asks the window to save its drafts and reload, as the native Reload Window
/// menu item does.
#[tauri::command]
fn reload_window(app: tauri::AppHandle) {
    ask_window_to_reload(&app);
}

/// The window heard River Pilot > Reload Window and is saving its drafts before
/// it reloads itself.
#[tauri::command]
fn reload_heard(app: tauri::AppHandle) {
    if let Some(asks) = app.try_state::<ReloadAsks>() {
        asks.hear();
    }
}

/// The window heard River Pilot > Reload Window but could not save its drafts,
/// so it stayed. The host asks whether to reload anyway, since after a
/// render failure the window may have nowhere left to say so itself.
#[tauri::command]
fn reload_save_failed(app: tauri::AppHandle) {
    offer_reload_discarding_drafts(
        &app,
        "River Pilot could not save your drafts, so it did not reload the window.",
    );
}

/// Asks the window to save its drafts and reload, as quitting does. A
/// window that does not answer has stopped running its code, so the host
/// offers to reload it anyway, losing what was not yet saved.
fn ask_window_to_reload(app: &tauri::AppHandle) {
    let Some(asks) = app.try_state::<ReloadAsks>() else {
        return;
    };
    let ask = asks.ask();
    if let Err(error) = app.emit("river-pilot-reload", ()) {
        error!(%error, "asking the window to reload");
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(RELOAD_ANSWER).await;
        if !app.state::<ReloadAsks>().answered(ask) {
            offer_reload_discarding_drafts(
                &app,
                "The window did not answer, so River Pilot could not save your drafts before reloading it.",
            );
        }
    });
}

/// Asks, after `why`, whether to reload the window without saving drafts,
/// and reloads it only if the user says so.
fn offer_reload_discarding_drafts(app: &tauri::AppHandle, why: &str) {
    let reload = app.clone();
    app.dialog()
        .message(format!(
            "{why}\n\nReload anyway? Text typed since a draft was last saved will be lost."
        ))
        .title("Reload Window")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Reload Anyway".to_owned(),
            "Cancel".to_owned(),
        ))
        .show(move |confirmed| {
            if confirmed
                && let Some(window) = reload.get_webview_window("main")
                && let Err(error) = window.reload()
            {
                error!(%error, "reloading the window");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{
        ExitDecision, ReloadAsks, dev_env, edit_command_name, exit_decision, logger,
        should_hide_on_close, should_quit_unloaded_on_close, windows_edit_command_payload,
    };

    #[test]
    fn close_requested_hides_unless_quitting() {
        assert!(should_hide_on_close(false));
        assert!(!should_hide_on_close(true));
        assert!(should_quit_unloaded_on_close(false, false));
        assert!(!should_quit_unloaded_on_close(false, true));
        assert!(!should_quit_unloaded_on_close(true, false));
    }

    #[test]
    fn exit_requested_holds_event_loop_during_teardown_until_exit_code_arrives() {
        assert_eq!(
            exit_decision(true, true, true, None),
            ExitDecision::HoldForTeardown
        );
        assert_eq!(
            exit_decision(true, false, false, None),
            ExitDecision::HoldForTeardown
        );
        assert_eq!(
            exit_decision(true, true, true, Some(0)),
            ExitDecision::Allow
        );
        assert_eq!(
            exit_decision(false, true, true, None),
            ExitDecision::PromptWindow
        );
        assert_eq!(exit_decision(false, true, false, None), ExitDecision::Allow);
        assert_eq!(exit_decision(false, false, true, None), ExitDecision::Allow);
    }

    #[test]
    fn edit_command_name_maps_only_known_editing_actions() {
        assert_eq!(edit_command_name("undo"), Some("Undo"));
        assert_eq!(edit_command_name("redo"), Some("Redo"));
        assert_eq!(edit_command_name("cut"), Some("Cut"));
        assert_eq!(edit_command_name("copy"), Some("Copy"));
        assert_eq!(edit_command_name("paste"), Some("Paste"));
        assert_eq!(edit_command_name("select_all"), Some("SelectAll"));
        assert_eq!(edit_command_name("delete"), None);
        assert_eq!(edit_command_name(""), None);
    }

    #[test]
    fn windows_edit_command_payload_formats_blink_dispatch_key_event() {
        let paste: serde_json::Value =
            serde_json::from_str(&windows_edit_command_payload("paste").expect("paste payload"))
                .expect("valid JSON");
        assert_eq!(
            paste,
            serde_json::json!({ "type": "rawKeyDown", "commands": ["Paste"] })
        );
        assert!(windows_edit_command_payload("delete").is_none());
    }

    #[test]
    fn a_reload_is_answered_only_once_the_window_hears_it() {
        let asks = ReloadAsks::default();
        let first = asks.ask();
        assert!(!asks.answered(first), "nothing heard yet");
        asks.hear();
        assert!(asks.answered(first));
        let second = asks.ask();
        assert!(
            !asks.answered(second),
            "hearing the first ask does not answer a later one"
        );
        asks.hear();
        assert!(asks.answered(second));
    }

    #[test]
    fn only_the_dev_identity_runs_against_the_dev_daemon() {
        assert_eq!(dev_env(river_pilot_core::config::DEV_IDENTIFIER), Some("1"));
        assert_eq!(
            dev_env("ai.river.pilot"),
            None,
            "an installed or Bazel bundle clears a RIVER_PILOT_DEV its shell passed down"
        );
    }

    #[test]
    fn river_pilot_daemon_logs_river_pilot_core_as_the_linux_daemon_does() {
        let logs_peer_sync = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            let daemon = matches!(
                river_pilot_core::app::launch(&args, None),
                river_pilot_core::app::Launch::Daemon(_)
            );
            tracing::dispatcher::with_default(
                &logger(daemon),
                || tracing::enabled!(target: "river_pilot_core::link::sync", tracing::Level::INFO),
            )
        };
        assert!(
            logs_peer_sync(&["daemon", "run"]),
            "the Mac daemon logs `peer synced` and the other river_pilot_core info lines"
        );
        assert!(
            logs_peer_sync(&["cli", "status"]),
            "`river-pilot cli` logs as `river-pilot daemon cli` does"
        );
        assert!(
            !logs_peer_sync(&[]),
            "the window keeps its own filter, river_pilot_core at warn"
        );
    }
}
