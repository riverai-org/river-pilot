use std::path::Path;

use river_pilot_daemon::Dirs;

/// Makes the rest of this test process a machine of its own under `home`:
/// no profile or directories of the machine running it
/// (`river_pilot_harness::fixture::PROFILE_VARIABLES`), no session bus (which
/// reaches this machine's user manager whatever the runtime directory says),
/// its own fallback runtime directory, and stand-ins for the service
/// managers ahead of this machine's own on `PATH`. It marks the process as
/// a test's with `home` (`river_pilot_harness::isolation::TEST_HOME`): a daemon
/// it starts then reaches no user manager but those stand-ins. The test
/// sets its own directories after it.
///
/// # Safety
///
/// As `std::env::set_var`: no other thread may read the environment while
/// it runs. Call it first where the test sets its environment.
pub unsafe fn seal(home: &Path) {
    let bin = home.join("service-managers");
    river_pilot_harness::fixture::service_manager_stand_ins(
        &bin,
        &home.join("service-manager-calls"),
    )
    .expect("writing the service-manager stand-ins");
    let user_runtime = home.join("user-runtime");
    fs_err::create_dir_all(&user_runtime).expect("creating the user runtime directory");
    let path = std::env::var("PATH").unwrap_or_default();
    // SAFETY: the caller's.
    unsafe {
        river_pilot_harness::fixture::unset_profile();
        std::env::remove_var("DBUS_SESSION_BUS_ADDRESS");
        std::env::set_var("RIVER_PILOT_TEST_USER_RUNTIME_DIR", &user_runtime);
        std::env::set_var(river_pilot_harness::isolation::TEST_HOME, home);
        std::env::set_var("PATH", format!("{}:{path}", bin.display()));
    }
}

/// Panics unless every path `dirs` resolves to lies inside `home`, and
/// nothing this process starts can reach this machine's user manager
/// (`seal`), so a test daemon can never reach the user's store, settings,
/// pidfile, control socket, or service.
pub fn assert_isolated(dirs: &Dirs, home: &Path) {
    for path in [
        &dirs.root,
        &dirs.config,
        &dirs.hosts,
        &dirs.state,
        &dirs.socket,
        &dirs.pidfile(),
    ] {
        assert!(
            path.starts_with(home),
            "{} is outside the test's home {}; the test would reach a real river-pilot-daemon",
            path.display(),
            home.display()
        );
    }
    assert!(
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none(),
        "DBUS_SESSION_BUS_ADDRESS is set; the test would reach this machine's user manager"
    );
    assert_eq!(
        std::env::var_os(river_pilot_harness::isolation::TEST_HOME).as_deref(),
        Some(home.as_os_str()),
        "the process is not marked as this test's (`seal`); a daemon it starts could reach this machine's user manager"
    );
    assert!(
        std::env::var_os("RIVER_PILOT_HOME").is_none(),
        "RIVER_PILOT_HOME is set; a daemon the test starts would run on that profile"
    );
    for name in ["XDG_RUNTIME_DIR", "RIVER_PILOT_TEST_USER_RUNTIME_DIR"] {
        let value = std::env::var_os(name).unwrap_or_default();
        assert!(
            Path::new(&value).starts_with(home),
            "{name}={} is outside the test's home {}",
            Path::new(&value).display(),
            home.display()
        );
    }
    let systemctl = std::process::Command::new("sh")
        .args(["-c", "command -v systemctl || true"])
        .output()
        .expect("looking up systemctl");
    let systemctl = String::from_utf8_lossy(&systemctl.stdout).trim().to_owned();
    assert!(
        systemctl.is_empty() || Path::new(&systemctl).starts_with(home),
        "systemctl is {systemctl}, outside the test's home {}",
        home.display()
    );
}

/// A test's daemon (`river_pilot_daemon::run::run_daemon`), its tool commands in
/// this process's own cgroup (`ToolIsolation::none`, which only a test build
/// can name), until it stops.
#[allow(
    dead_code,
    reason = "not every test that seals itself runs a daemon this way"
)]
pub async fn run(dirs: &Dirs) -> anyhow::Result<()> {
    river_pilot_daemon::run::run_daemon(dirs, river_pilot_harness::isolation::ToolIsolation::none())
        .await
        .map(|_| ())
}

/// The log lines this test process's tracing writes, kept to print when a
/// test fails (`capture_log`).
#[allow(
    dead_code,
    reason = "only the tests that print the daemon's log on a failure keep it"
)]
#[derive(Clone, Default)]
pub struct Log(std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);

#[allow(
    dead_code,
    reason = "only the tests that print the daemon's log on a failure keep it"
)]
impl Log {
    /// Everything written so far.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock()).into_owned()
    }
}

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Keeps this test process's tracing at `filter` (`EnvFilter` syntax) in a
/// `Log`, as this process's global subscriber: call once, before the
/// daemon starts.
#[allow(
    dead_code,
    reason = "only the tests that print the daemon's log on a failure keep it"
)]
pub fn capture_log(filter: &str) -> anyhow::Result<Log> {
    let log = Log::default();
    let writer = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    )?;
    Ok(log)
}

/// Where each thread of this process is, as `sample` shows it on macOS, so
/// a stop that never came says what held it up; why there is none when
/// `sample` cannot look. Elsewhere, nothing.
#[allow(
    dead_code,
    reason = "only the tests that print the daemon's log on a failure keep it"
)]
pub fn stack_sample() -> String {
    if !cfg!(target_os = "macos") {
        return String::new();
    }
    let pid = std::process::id().to_string();
    let sampled = std::process::Command::new("/usr/bin/sample")
        .args([pid.as_str(), "2"])
        .stdin(std::process::Stdio::null())
        .output();
    match sampled {
        Ok(output) if !output.stdout.is_empty() => {
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        Ok(output) => format!(
            "no sample ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => format!("no sample: {error}"),
    }
}
