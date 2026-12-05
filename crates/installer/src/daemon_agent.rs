//! The LaunchAgent that keeps `river-pilot daemon run` alive on a Mac: the
//! daemon owns this machine's threads, so it outlives the window and
//! every app restart, and launchd restarts it after an update kicks it.
//! launchd restarts it only when it fails: a daemon that finds another
//! app's daemon serving the shared store exits cleanly and stays down
//! (`river_pilot_daemon::run`) until this app starts it again.

use std::{path::Path, process::Command, time::Duration};

use anyhow::{Context, Result};
use tracing::info;

use crate::{
    process,
    state::{Paths, write_atomic},
};

#[cfg(test)]
pub const LABEL: &str = "ai.river.pilot.daemon";

pub fn label() -> &'static str {
    crate::flavor::current().daemon_launch_agent
}

/// What `ensure` found or did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loaded {
    /// launchd already had the agent as it is: its daemon is whatever
    /// build it last started, and only a kickstart moves it.
    Already,
    /// launchd loaded the agent just now, here or in another process at the
    /// same moment: its `RunAtLoad` starts the daemon from the plist's
    /// binary, and a kickstart as well would kill that daemon as it starts.
    Now,
}

/// Writes the agent for the app at `app` and loads it, or reloads it when
/// its plist changed. A daemon in the middle of copying the Mac app's
/// older store (`migrating`) is left alone: replacing it would throw the
/// copy away and start it over, so the switch is refused with a message
/// and the caller retries later.
pub fn ensure(paths: &Paths, app: &Path) -> Result<Loaded> {
    anyhow::ensure!(
        !app.components().any(|part| part.as_os_str() == "target"),
        "{} is a build tree's app, not an installed River Pilot; the login daemon's agent never points into a build tree",
        app.display()
    );
    if let Some(other) = crate::bundle::foreign(app) {
        anyhow::bail!(
            "{} is another app ({other}); this River Pilot's daemon agent never points at it",
            app.display()
        );
    }
    let plist = plist(paths, app);
    let path = plist_path(paths);
    let changed = fs_err::read_to_string(&path).ok().as_deref() != Some(plist.as_str());
    // A Mac that ran `river-pilot-switch old` has this label turned off, which
    // launchd keeps across a drag-over and a reboot: on again first, or the
    // bootstrap below fails and the agent never loads at login.
    crate::agent::enable(label())?;
    let service = service();
    let loaded = launchctl(&["print", &service]).is_ok();
    if loaded && !changed {
        return Ok(Loaded::Already);
    }
    if loaded && let Some(progress) = migrating(&paths.home) {
        anyhow::bail!(
            "the River Pilot daemon is still copying the conversations from before the daemon ({progress}); it keeps running until the copy is done. The switch happens the next time River Pilot launches or an update activates after that"
        );
    }
    if changed {
        write_atomic(&path, plist.as_bytes())?;
    }
    if loaded {
        launchctl(&["bootout", &service])?;
    }
    let bootstrap = launchctl(&["bootstrap", &domain(), &path.to_string_lossy()]);
    bootstrapped(bootstrap, || loaded_within(&service, BOOTSTRAP_SETTLE))
        .with_context(|| format!("Loading the River Pilot daemon agent {}", path.display()))?;
    info!(agent = %path.display(), "scheduled the River Pilot daemon");
    Ok(Loaded::Now)
}

/// How long a failed bootstrap waits for launchd to show the agent that
/// another process's bootstrap, under way at the same moment, is loading.
const BOOTSTRAP_SETTLE: Duration = Duration::from_secs(2);

/// What a `bootstrap` came to. One that failed while launchd has the agent
/// loaded after all (`loaded`) lost a race with another process that
/// loaded the same plist at the same moment ("37: Operation already in
/// progress", or "5: Input/output error" once it is in): the agent is
/// loaded, which is all this asked for, and its `RunAtLoad` starts the
/// daemon.
fn bootstrapped(result: Result<Vec<u8>>, loaded: impl FnOnce() -> bool) -> Result<()> {
    match result {
        Ok(_) => Ok(()),
        Err(error) if loaded() => {
            info!(
                error = format!("{error:#}"),
                "the River Pilot daemon agent was loaded at the same moment by another process"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// Whether launchd has `service` loaded, looking for up to `wait`.
fn loaded_within(service: &str, wait: Duration) -> bool {
    let started = std::time::Instant::now();
    loop {
        if launchctl(&["print", service]).is_ok() {
            return true;
        }
        if started.elapsed() >= wait {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Points the agent at `app` (`ensure`) and makes it run `app`'s daemon:
/// an agent launchd loaded just now starts it by itself, and one it
/// already had is kickstarted into it (`kickstart`).
pub fn start(paths: &Paths, app: &Path) -> Result<Loaded> {
    let loaded = ensure(paths, app)?;
    if loaded == Loaded::Already {
        kickstart()?;
    }
    Ok(loaded)
}

/// Whether launchd has this app's daemon agent loaded running the daemon
/// of the app at `app`: then that agent owns the daemon, and nothing else
/// may start one beside it.
pub fn runs(app: &Path) -> bool {
    crate::agent::job(label())
        .ok()
        .flatten()
        .is_some_and(|job| job.command == crate::stale::daemon(app))
}

/// Restarts the daemon so it runs the binary the agent now points at,
/// unless it is copying the older store (`migrating`).
pub fn kickstart() -> Result<()> {
    if let Some(progress) = migrating(&home()?) {
        anyhow::bail!(
            "the River Pilot daemon is still copying the conversations from before the daemon ({progress}); it keeps running until the copy is done. The new build takes over the next time River Pilot launches or an update activates after that"
        );
    }
    launchctl(&["kickstart", "-k", &service()])
        .map(|_| ())
        .context("Restarting the River Pilot daemon")
}

fn home() -> Result<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from)
        .context("HOME is required to find the Mac app's older store")
}

/// The progress of a copy of the Mac app's older store a daemon is running
/// right now, as a short description, or `None`. The daemon records it in
/// `store.migration.json` beside the store's lock while it holds that
/// lock; a file a stopped copy left behind means nothing. This mirrors
/// `river_pilot_core::snapshot::legacy_migration` without the core crate, which
/// the installer does not link.
pub fn migrating(home: &Path) -> Option<String> {
    let bundle_id = crate::flavor::current().bundle_id;
    migrating_in(&home.join(format!("Library/Application Support/{bundle_id}")))
}

/// A store lock taken shared, given back by unlocking before the file
/// closes, as the core's `store::HeldLock` does (the installer does not link
/// the core): a child another thread forks meanwhile shares the open file
/// until its exec, and a close alone would leave the lock held with it.
struct HeldShared(std::fs::File);

impl HeldShared {
    /// Takes `file`'s lock shared; `None` while another holds it exclusive.
    fn take(file: std::fs::File) -> std::io::Result<Option<Self>> {
        match file.try_lock_shared() {
            Ok(()) => Ok(Some(Self(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

impl Drop for HeldShared {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Whether some process holds the lock `file` is open on, as the core's
/// `store::lock_held` asks.
fn lock_held(file: std::fs::File) -> Option<bool> {
    match HeldShared::take(file) {
        Ok(Some(_asking)) => Some(false),
        Ok(None) => Some(true),
        Err(_) => None,
    }
}

fn migrating_in(old: &Path) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let progress = fs_err::read_to_string(old.join("store.migration.json")).ok()?;
    let lock = std::fs::File::open(old.join("store.lock")).ok()?;
    if lock_held(lock) != Some(true) {
        return None;
    }
    let state: serde_json::Value = serde_json::from_str(&progress).ok()?;
    // The lock must be the copying daemon's: its text names the pid the
    // progress file records, not another River Pilot's that took the lock after
    // a stopped copy left the file behind.
    // A file from a daemon before copies recorded their pid cannot be told
    // apart from a live one, and counts: replacing a live copy costs more
    // than deferring a switch.
    if let Some(pid) = state["pid"].as_u64() {
        let holder = fs_err::read_to_string(old.join("store.lock")).ok()?;
        let held: u64 = holder
            .split_once("(pid ")?
            .1
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()?;
        if held != pid {
            return None;
        }
    }
    Some(format!(
        "{}: {} of {} files",
        state["phase"].as_str().unwrap_or("copying"),
        state["files_done"].as_u64().unwrap_or(0),
        state["files_total"].as_u64().unwrap_or(0)
    ))
}

pub fn remove(paths: &Paths) -> Result<()> {
    let service = service();
    if launchctl(&["print", &service]).is_ok() {
        launchctl(&["bootout", &service])?;
    }
    let path = plist_path(paths);
    if path.exists() {
        fs_err::remove_file(&path)?;
    }
    Ok(())
}

fn plist_path(paths: &Paths) -> std::path::PathBuf {
    paths
        .home
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", label()))
}

fn plist(paths: &Paths, app: &Path) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let flavor = crate::flavor::current();
    let label = flavor.daemon_launch_agent;
    let bundle_id = flavor.bundle_id;
    let river_pilot = escape(
        &app.join(format!("Contents/MacOS/{}", flavor.executable_name))
            .to_string_lossy(),
    );
    let log = escape(
        &paths
            .home
            .join(format!(".local/state/{}/daemon.log", flavor.slug))
            .to_string_lossy(),
    );
    let home = escape(&paths.home.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>AssociatedBundleIdentifiers</key>
	<array>
		<string>{bundle_id}</string>
	</array>
	<key>ProgramArguments</key>
	<array>
		<string>{river_pilot}</string>
		<string>daemon</string>
		<string>run</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>HOME</key>
		<string>{home}</string>
		<key>PATH</key>
		<string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
    )
}

fn domain() -> String {
    #[cfg(unix)]
    {
        format!("gui/{}", rustix::process::getuid().as_raw())
    }
    #[cfg(not(unix))]
    {
        "gui/0".to_owned()
    }
}

fn service() -> String {
    format!("{}/{}", domain(), label())
}

fn launchctl(args: &[&str]) -> Result<Vec<u8>> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: launchctl manages the daemon's launch agent; it starts no process itself"
    )]
    let mut command = Command::new("/bin/launchctl");
    command.args(args);
    process::output(command, Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asking about a free lock takes it shared for a moment; a child
    /// forked meanwhile shares that open file until its exec, and the lock
    /// must not stay held through it.
    #[test]
    fn asking_about_the_lock_leaves_it_free_for_a_child_sharing_the_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("store.lock");
        fs_err::write(&path, "")?;
        let asking = std::fs::File::open(&path)?;
        let child = asking.try_clone()?;
        assert_eq!(lock_held(asking), Some(false));
        let daemon = std::fs::OpenOptions::new().write(true).open(&path)?;
        daemon
            .try_lock()
            .expect("the lock is free though a child shares the asking file");
        assert_eq!(lock_held(std::fs::File::open(&path)?), Some(true));
        drop(child);
        Ok(())
    }

    /// The agent runs the daemon from wherever the app is, under whatever
    /// name, and restarts it only after a failure: a clean exit (another
    /// app's daemon holds the store) stays down instead of looping.
    #[cfg(unix)]
    #[test]
    fn the_agent_restarts_the_daemon_only_after_a_failure() {
        let paths = Paths::app("/Users/ada".into());
        let text = plist(&paths, Path::new("/Applications/River Pilot Next.app"));
        assert!(
            text.contains(
                "\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/Applications/River Pilot Next.app/Contents/MacOS/river-pilot</string>\n\t\t<string>daemon</string>\n\t\t<string>run</string>\n\t</array>\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("\t<key>Label</key>\n\t<string>ai.river.pilot.daemon</string>\n"),
            "{text}"
        );
        assert!(
            text.contains("<string>/Users/ada/.local/state/river-pilot/daemon.log</string>"),
            "the daemon's log stays in the shared state folder: {text}"
        );
    }

    #[test]
    fn the_login_daemon_agent_never_points_at_another_app() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::app(root.path().join("home"));
        let app = root.path().join("Applications/River Pilot.app");
        let record = if cfg!(target_os = "macos") {
            app.join("Contents/Info.plist")
        } else {
            app.join(crate::bundle::LINUX_INFO)
        };
        fs_err::create_dir_all(record.parent().unwrap()).unwrap();
        fs_err::write(
            &record,
            if cfg!(target_os = "macos") {
                "<dict><key>CFBundleIdentifier</key><string>org.example.other</string></dict>"
            } else {
                r#"{"CFBundleIdentifier":"org.example.other"}"#
            },
        )
        .unwrap();
        let error = ensure(&paths, &app).unwrap_err();
        assert!(format!("{error:#}").contains("another app"), "{error:#}");
        assert!(!plist_path(&paths).exists(), "no agent is written for it");
    }

    #[test]
    fn the_login_daemon_agent_never_points_into_a_build_tree() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::new(root.path().join("home"));
        let app = root
            .path()
            .join("code/river-pilot/target/debug/bundle/macos/River Pilot.app");
        let error = ensure(&paths, &app).unwrap_err();
        assert!(format!("{error:#}").contains("build tree"), "{error:#}");
        assert!(
            !plist_path(&paths).exists(),
            "no agent is written for a build tree"
        );
    }

    /// A bootstrap that fails while launchd has the agent after all (another
    /// process loaded it at the same moment) is a load; one that fails with
    /// nothing loaded is still the error, and a success never asks.
    #[test]
    fn a_bootstrap_another_process_won_counts_as_loaded() {
        let failed = || {
            Err(anyhow::anyhow!(
                "Bootstrap failed: 37: Operation already in progress"
            ))
        };
        assert!(bootstrapped(failed(), || true).is_ok());
        let error = bootstrapped(failed(), || false).unwrap_err();
        assert!(
            format!("{error:#}").contains("already in progress"),
            "{error:#}"
        );
        assert!(bootstrapped(Ok(Vec::new()), || panic!("a success asks nothing")).is_ok());
    }

    #[test]
    fn a_migration_counts_only_while_its_daemon_holds_the_store_lock() -> Result<()> {
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        let old = tempfile::tempdir()?;
        assert!(migrating_in(old.path()).is_none(), "no store");
        fs_err::write(
            old.path().join("store.migration.json"),
            format!(
                r#"{{"phase":"copying","files_done":120000,"files_total":296181,"bytes_done":1,"bytes_total":2,"startedAt":"x","pid":{}}}"#,
                std::process::id()
            ),
        )?;
        assert!(
            migrating_in(old.path()).is_none(),
            "a progress file a stopped copy left behind means nothing"
        );
        let lock = fs_err::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(old.path().join("store.lock"))?;
        lock.file()
            .try_lock()
            .expect("the test holds the lock as the daemon would");
        use std::io::Write as _;
        writeln!(lock.file(), "River Pilot (pid 1)")?;
        assert!(
            migrating_in(old.path()).is_none(),
            "another River Pilot took the lock after the copy stopped: no copy runs"
        );
        lock.file().set_len(0)?;
        writeln!(
            lock.file(),
            "river-pilot-daemon (pid {}), copying",
            std::process::id()
        )?;
        assert_eq!(
            migrating_in(old.path()).as_deref(),
            Some("copying: 120000 of 296181 files")
        );
        // A daemon from before copies recorded their pid: its file names
        // none, and a held lock with it still counts as a live copy.
        fs_err::write(
            old.path().join("store.migration.json"),
            r#"{"phase":"copying","files_done":5,"files_total":9,"bytes_done":1,"bytes_total":2,"startedAt":"x"}"#,
        )?;
        lock.file().set_len(0)?;
        writeln!(lock.file(), "River Pilot (pid 1)")?;
        assert_eq!(
            migrating_in(old.path()).as_deref(),
            Some("copying: 5 of 9 files")
        );
        // The daemon releases the lock by unlocking it, not only by closing
        // its file (the core's `store::Exclusive`): a child another thread
        // spawns meanwhile shares the open file until its exec, and a close
        // alone leaves the lock held through it. `shared` stands in for that
        // child's copy, as this test's siblings spawn processes all along.
        let shared = lock.file().try_clone()?;
        lock.file().unlock()?;
        drop(lock);
        assert!(
            migrating_in(old.path()).is_none(),
            "released lock: no copy runs, though a child still shares the file"
        );
        drop(shared);
        Ok(())
    }
}
