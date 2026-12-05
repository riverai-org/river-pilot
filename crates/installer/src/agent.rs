#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use tracing::{info, warn};

use crate::{
    process, stale,
    state::{Paths, write_atomic},
};

#[cfg(test)]
pub const LABEL: &str = "ai.river.pilot.installer";
const INTERVAL_SECS: u32 = 60 * 60;

pub fn label() -> &'static str {
    crate::flavor::current().installer_launch_agent
}

/// Installs the LaunchAgent that runs `river-pilot-installer heal` at login and
/// hourly, and loads it if launchd does not already have it.
pub fn ensure(paths: &Paths) -> Result<()> {
    let installer = paths.installer();
    if !installer.is_file() {
        warn!(installer = %installer.display(), "no self-healing installer to schedule");
        return Ok(());
    }
    let plist = plist(paths);
    let path = paths.launch_agent();
    let changed = fs_err::read_to_string(&path).ok().as_deref() != Some(plist.as_str());
    if changed {
        write_atomic(&path, plist.as_bytes())?;
    }
    enable(label())?;
    let service = service();
    let loaded = launchctl(&["print", &service]).is_ok();
    if loaded && !changed {
        return Ok(());
    }
    if loaded {
        launchctl(&["bootout", &service])?;
    }
    launchctl(&["bootstrap", &domain(), &path.to_string_lossy()])
        .with_context(|| format!("Loading the River Pilot installer agent {}", path.display()))?;
    info!(agent = %path.display(), "scheduled the River Pilot self-healing installer");
    Ok(())
}

pub fn remove(paths: &Paths) -> Result<()> {
    let service = service();
    if launchctl(&["print", &service]).is_ok() {
        launchctl(&["bootout", &service])?;
    }
    let path = paths.launch_agent();
    if path.exists() {
        fs_err::remove_file(&path)?;
    }
    Ok(())
}

/// Turns `label` on again in this user's session when launchd has it turned
/// off (`launchctl disable`, as `river-pilot-switch old` does to the app it stops),
/// so the agent loads now and at the next login: launchd refuses to load a
/// disabled label ("Bootstrap failed: 5"). Only this app's own agents come
/// here, and only when this app is to run them. A label launchd has no
/// override for, or one turned on, is left as it is.
pub(crate) fn enable(label: &str) -> Result<()> {
    let overrides = launchctl(&["print-disabled", &domain()])
        .with_context(|| format!("Asking launchd whether {label} is turned off"))?;
    if !disabled(&String::from_utf8_lossy(&overrides), label) {
        return Ok(());
    }
    let service = format!("{}/{label}", domain());
    launchctl(&["enable", &service]).with_context(|| format!("Turning {service} on again"))?;
    info!(%service, "turned on the agent that `launchctl disable` had turned off");
    Ok(())
}

/// Whether `launchctl print-disabled` lists `label` as turned off: macOS 27
/// prints `"<label>" => disabled`, older releases `"<label>" => true`.
fn disabled(overrides: &str, label: &str) -> bool {
    let quoted = format!("\"{label}\"");
    overrides.lines().any(|line| {
        let mut parts = line.trim().splitn(2, "=>");
        parts.next().map(str::trim) == Some(quoted.as_str())
            && matches!(parts.next().map(str::trim), Some("disabled" | "true"))
    })
}

/// The property list at `file` as JSON, converted by the system's own
/// parser, which reads XML and binary property lists alike.
pub fn read_plist(file: &Path) -> Result<serde_json::Value> {
    // In a process group of its own (`process::output_grouped`).
    let mut command = river_pilot_process::Grouped::new("/usr/bin/plutil");
    command.args(["-convert", "json", "-o", "-"]).arg(file);
    let json = process::output_grouped(command, Duration::from_secs(30))?;
    serde_json::from_slice(&json)
        .with_context(|| format!("Reading {} as plutil converts it", file.display()))
}

/// Boots the launch agent `label` out of this user's session, one another
/// app left (`stale`), when launchd has it loaded: only if launchd loaded it
/// from `file` and it runs `command`, since otherwise it is not the agent
/// that was judged stale. A label launchd does not have is left as it is;
/// any other failure to ask is an error, so the file stays. launchd ends
/// the agent's process before `bootout` returns.
pub fn bootout(label: &str, file: &Path, command: &stale::Command) -> Result<()> {
    let service = format!("{}/{label}", domain());
    let Some(job) = job(label)? else {
        return Ok(());
    };
    ensure!(
        same_file(&job.path, file),
        "launchd loaded {service} from {}, not {}",
        job.path.display(),
        file.display()
    );
    ensure!(
        job.command == *command,
        "launchd's {service} runs {}, not {command}",
        job.command
    );
    launchctl(&["bootout", &service])?;
    Ok(())
}

/// What launchd has loaded as `label` in this user's session, or `None`
/// when it has no such label. Any other failure to ask is an error.
pub(crate) fn job(label: &str) -> Result<Option<Job>> {
    let service = format!("{}/{label}", domain());
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: launchctl asks about the installer's launch agent; it starts no process itself"
    )]
    let mut print = Command::new("/bin/launchctl");
    print.args(["print", &service]);
    let print = process::finish(print, Duration::from_secs(30))?;
    if !print.status.success() {
        let stderr = String::from_utf8_lossy(&print.stderr);
        if not_loaded(print.status.code(), &stderr) {
            return Ok(None);
        }
        bail!(
            "launchctl print {service} failed with {}: {}",
            print.status,
            stderr.trim()
        );
    }
    Job::from_print(&String::from_utf8_lossy(&print.stdout))
        .map(Some)
        .with_context(|| format!("launchctl print {service} names no file and command"))
}

/// Whether `launchctl print` failed because launchd has no such label: it
/// exits 113 saying it could not find the service.
fn not_loaded(code: Option<i32>, stderr: &str) -> bool {
    code == Some(113) && stderr.contains("Could not find service")
}

/// Whether two paths name the same file: the same path, or both resolving
/// to one.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (fs_err::canonicalize(a), fs_err::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// What launchd has loaded under a label, from its `launchctl print`: the
/// property list it came from and the command it runs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Job {
    pub path: PathBuf,
    pub command: stale::Command,
}

impl Job {
    /// Reads the top-level `path`, `program` and `arguments` of a `launchctl
    /// print`; none when one is missing or the arguments do not close.
    fn from_print(print: &str) -> Option<Self> {
        let mut path = None;
        let mut program = None;
        let mut arguments = None;
        let mut lines = print.lines();
        while let Some(line) = lines.next() {
            if let Some(value) = line.strip_prefix("\tpath = ") {
                path.get_or_insert_with(|| PathBuf::from(value));
            } else if let Some(value) = line.strip_prefix("\tprogram = ") {
                program.get_or_insert_with(|| PathBuf::from(value));
            } else if line == "\targuments = {" && arguments.is_none() {
                let mut list = Vec::new();
                let mut closed = false;
                for line in lines.by_ref() {
                    if line == "\t}" {
                        closed = true;
                        break;
                    }
                    list.push(line.strip_prefix("\t\t")?.to_owned());
                }
                if !closed {
                    return None;
                }
                arguments = Some(list);
            }
        }
        Some(Self {
            path: path?,
            command: stale::Command {
                program: program?,
                args: arguments?.into_iter().skip(1).collect(),
            },
        })
    }
}

fn plist(paths: &Paths) -> String {
    let escape = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let label = label();
    let bundle_id = crate::flavor::current().bundle_id;
    let installer = escape(&paths.installer().to_string_lossy());
    let log = escape(&paths.log().to_string_lossy());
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
		<string>{installer}</string>
		<string>heal</string>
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
	<key>StartInterval</key>
	<integer>{INTERVAL_SECS}</integer>
	<key>ProcessType</key>
	<string>Background</string>
	<key>LowPriorityIO</key>
	<true/>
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
        reason = "run to completion: launchctl manages the installer's launch agent; it starts no process itself"
    )]
    let mut command = Command::new("/bin/launchctl");
    command.args(args);
    process::output(command, Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heal runs this app's own installer, against its own state.
    #[test]
    fn the_heal_runs_this_apps_own_installer() {
        let paths = Paths::app("/Users/ada".into());
        let text = plist(&paths);
        assert!(
            text.contains("\t<key>Label</key>\n\t<string>ai.river.pilot.installer</string>\n"),
            "{text}"
        );
        if cfg!(target_os = "macos") {
            assert!(
                text.contains(
                    "\t\t<string>/Users/ada/.local/bin/river-pilot-installer-ai.river.pilot</string>\n\t\t<string>heal</string>\n"
                ),
                "{text}"
            );
            assert!(
                text.contains(
                    "<string>/Users/ada/.local/state/river-pilot/installer-ai.river.pilot/installer.log</string>"
                ),
                "{text}"
            );
        }
    }

    /// A `launchctl print` of an agent, as macOS 27 prints one.
    const PRINT: &str = "gui/501/org.example.river-pilot.daemon = {
\tactive count = 1
\tpath = /Users/ada/Library/LaunchAgents/org.example.river-pilot.daemon.plist
\ttype = LaunchAgent
\tstate = running

\tprogram = /Applications/River Pilot.app/Contents/MacOS/river-pilot
\targuments = {
\t\t/Applications/River Pilot.app/Contents/MacOS/river-pilot
\t\tdaemon
\t\trun
\t}

\tenvironment = {
\t\tPATH => /usr/bin:/bin
\t}

\tendpoints = {
\t\tpath = /tmp/not-this-one
\t}
}
";

    #[test]
    fn a_jobs_file_and_command_are_read_from_its_launchctl_print() {
        assert_eq!(
            Job::from_print(PRINT),
            Some(Job {
                path: "/Users/ada/Library/LaunchAgents/org.example.river-pilot.daemon.plist".into(),
                command: stale::Command::new(
                    "/Applications/River Pilot.app/Contents/MacOS/river-pilot",
                    &["daemon", "run"]
                ),
            })
        );
        for missing in ["\tpath = ", "\tprogram = ", "\targuments = {"] {
            let print: String = PRINT
                .lines()
                .filter(|line| !line.starts_with(missing))
                .map(|line| format!("{line}\n"))
                .collect();
            assert_eq!(Job::from_print(&print), None, "without {missing:?}");
        }
        let unclosed = PRINT.split("\t}").next().unwrap();
        assert_eq!(
            Job::from_print(unclosed),
            None,
            "arguments that never close"
        );
    }

    /// A `launchctl print-disabled` of this user's session, as macOS 27 prints it.
    const OVERRIDES: &str = "
\tdisabled services = {
\t\t\"com.apple.Siri.agent\" => disabled
\t\t\"ai.river.pilot.daemon\" => disabled
\t\t\"ai.river.pilot.installer\" => enabled
\t\t\"ai.river.pilot.daemon.old\" => enabled
\t}
";

    #[test]
    fn only_a_label_launchd_lists_as_turned_off_is_disabled() {
        assert!(disabled(OVERRIDES, "ai.river.pilot.daemon"));
        assert!(!disabled(OVERRIDES, "ai.river.pilot.installer"));
        assert!(
            !disabled(OVERRIDES, "ai.river.pilot"),
            "a prefix of a label is not it"
        );
        assert!(
            !disabled(OVERRIDES, "org.example.other.daemon"),
            "no override"
        );
        assert!(!disabled("", "ai.river.pilot.daemon"));
        let older = "\tdisabled services = {\n\t\t\"ai.river.pilot.daemon\" => true\n\t\t\"ai.river.pilot.installer\" => false\n\t}\n";
        assert!(
            disabled(older, "ai.river.pilot.daemon"),
            "older macOS prints true"
        );
        assert!(!disabled(older, "ai.river.pilot.installer"));
    }

    /// Boots the test's label out and turns it on again when dropped, a
    /// panic included, so a run leaves of it only launchd's one override for
    /// it, turned on, which launchd keeps for every label ever turned off.
    #[cfg(target_os = "macos")]
    struct TestLabel {
        service: String,
    }

    #[cfg(target_os = "macos")]
    impl Drop for TestLabel {
        fn drop(&mut self) {
            if launchctl(&["print", &self.service]).is_ok()
                && let Err(error) = launchctl(&["bootout", &self.service])
            {
                eprintln!("booting out {}: {error:#}", self.service);
            }
            if let Err(error) = launchctl(&["enable", &self.service]) {
                eprintln!("turning {} on again: {error:#}", self.service);
            }
        }
    }

    /// Against this Mac's own launchd, with a label of the test's own that
    /// nothing else uses: a label turned off with `launchctl disable`, as
    /// `river-pilot-switch old` leaves this app's agents, refuses to load until
    /// `enable` turns it on again, and then loads.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_label_river_pilot_switch_turned_off_loads_once_enabled() {
        use rustix::fs::{FlockOperation, flock};
        // One fixed label: launchd keeps an override for every label ever
        // turned off or on, so a label per run would leave one per run.
        let label = "ai.river.pilot.test-enable";
        let service = format!("{}/{label}", domain());
        if launchctl(&["print", &domain()]).is_err() {
            eprintln!(
                "no GUI session for this user (an ssh login without one); nothing to load into"
            );
            return;
        }
        // Runs of this test in other worktrees share the label in this
        // user's one launchd: one at a time, through a lock in the user's
        // own temporary folder, held until the label is cleaned up.
        let lock = fs_err::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(std::env::temp_dir().join(format!("{label}.lock")))
            .unwrap();
        flock(&lock, FlockOperation::LockExclusive).unwrap();
        let _label = TestLabel {
            service: service.clone(),
        };
        let root = tempfile::tempdir().unwrap();
        let plist = root.path().join(format!("{label}.plist"));
        fs_err::write(
            &plist,
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>/bin/sleep</string>
		<string>600</string>
	</array>
</dict>
</plist>
"#
            ),
        )
        .unwrap();
        let bootstrap = || launchctl(&["bootstrap", &domain(), &plist.to_string_lossy()]);
        launchctl(&["disable", &service]).unwrap();
        assert!(bootstrap().is_err(), "launchd loaded a disabled label");
        enable(label).unwrap();
        let overrides = launchctl(&["print-disabled", &domain()]).unwrap();
        assert!(!disabled(&String::from_utf8_lossy(&overrides), label));
        bootstrap().expect("the enabled label loads");
        assert!(launchctl(&["print", &service]).is_ok(), "launchd lists it");
        enable(label).expect("a label already on is left as it is");
    }

    #[test]
    fn only_launchds_answer_for_a_missing_label_means_not_loaded() {
        let missing =
            "Bad request.\nCould not find service \"org.example.x\" in domain for user gui: 501\n";
        assert!(not_loaded(Some(113), missing));
        assert!(!not_loaded(Some(113), "Bad request.\n"));
        assert!(!not_loaded(Some(5), missing));
        assert!(!not_loaded(None, missing), "killed, as on a timeout");
    }

    #[cfg(unix)]
    #[test]
    fn two_paths_name_one_file_only_when_both_resolve_to_it() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a.plist");
        fs_err::write(&file, "").unwrap();
        let alias = root.path().join("alias.plist");
        std::os::unix::fs::symlink(&file, &alias).unwrap();
        assert!(same_file(&file, &file));
        assert!(same_file(&alias, &file));
        assert!(!same_file(&file, &root.path().join("b.plist")));
        assert!(
            !same_file(&root.path().join("gone"), &root.path().join("also-gone")),
            "two missing files are not one"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plutil_reads_xml_and_binary_property_lists_alike() {
        let root = tempfile::tempdir().unwrap();
        let xml = root.path().join("org.example.agent.plist");
        fs_err::write(
            &xml,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>org.example.agent</string>
	<key>ProgramArguments</key>
	<array>
		<string>/Applications/River Pilot &amp; Co.app/Contents/MacOS/river-pilot</string>
		<string>daemon</string>
		<string>run</string>
	</array>
	<key>KeepAlive</key>
	<true/>
</dict>
</plist>
"#,
        )
        .unwrap();
        let expected = serde_json::json!({
            "Label": "org.example.agent",
            "ProgramArguments": ["/Applications/River Pilot & Co.app/Contents/MacOS/river-pilot", "daemon", "run"],
            "KeepAlive": true,
        });
        assert_eq!(read_plist(&xml).unwrap(), expected);
        let binary = root.path().join("binary.plist");
        let mut convert = Command::new("/usr/bin/plutil");
        convert
            .args(["-convert", "binary1", "-o"])
            .arg(&binary)
            .arg(&xml);
        process::output(convert, Duration::from_secs(30)).unwrap();
        assert!(fs_err::read(&binary).unwrap().starts_with(b"bplist00"));
        assert_eq!(read_plist(&binary).unwrap(), expected);
        let broken = root.path().join("broken.plist");
        fs_err::write(&broken, "<plist><dict><key>").unwrap();
        assert!(read_plist(&broken).is_err());
    }
}
