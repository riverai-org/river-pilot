use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tracing::{debug, info};

use crate::{
    process,
    state::{Paths, write_atomic},
};

#[cfg(test)]
pub const DAEMON_UNIT: &str = "river-pilot-daemon.service";

pub fn daemon_unit_name() -> &'static str {
    crate::flavor::current().systemd_daemon_unit
}

pub fn heal_service_name() -> &'static str {
    crate::flavor::current().systemd_heal_service
}

pub fn heal_timer_name() -> &'static str {
    crate::flavor::current().systemd_heal_timer
}
/// How long a restarted daemon must stay `active (running)` without a
/// restart before the installer keeps its build.
pub const STARTUP_WINDOW: Duration = Duration::from_secs(30);
/// The unit's `TimeoutStopSec`: how long systemd lets the daemon stop
/// before it sends SIGKILL.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(120);
/// How long `restart_daemon` waits for `systemctl restart`: the whole stop
/// systemd allows, then the start.
pub const RESTART_TIMEOUT: Duration = Duration::from_secs(STOP_TIMEOUT.as_secs() + 30);

/// What systemd reported about the daemon across a startup window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Startup {
    Running,
    /// Why the daemon is not up, in words that follow "river-pilot-daemon <build>".
    Failed(String),
}

/// Writes the daemon unit and the hourly heal timer, reloads systemd when
/// they changed, and enables them. The daemon itself is (re)started by
/// `restart_daemon` once a build is in place.
pub fn ensure(paths: &Paths, installer: &Path) -> Result<()> {
    let hostname = fs_err::read_to_string("/proc/sys/kernel/hostname")?;
    let offset = heal_offset(&format!("{}\n{}", hostname.trim(), paths.home.display()));
    let mut changed = false;
    for (name, text) in units(installer, offset) {
        let path = paths.systemd_unit(name);
        if fs_err::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            write_atomic(&path, text.as_bytes())?;
            changed = true;
        }
    }
    if changed {
        systemctl(&["daemon-reload"])?;
        info!(directory = %paths.systemd_unit("").display(), "wrote the river-pilot-daemon systemd units");
    }
    let daemon_unit = daemon_unit_name();
    let heal_timer = heal_timer_name();
    systemctl(&["enable", daemon_unit])?;
    systemctl(&["enable", "--now", heal_timer])
        .with_context(|| format!("Scheduling the hourly {heal_timer}"))?;
    Ok(())
}

/// Stops the hourly heal and removes its units; the daemon keeps running.
pub fn remove(paths: &Paths) -> Result<()> {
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

/// What this user's systemd knows of the daemon's unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonUnit {
    /// Loaded, enabled or not, linked or not: systemd runs the daemon.
    Managed,
    /// Masked: nothing may start it, outside systemd either.
    Masked,
    /// No such unit, or no systemd for this user.
    Absent,
}

/// What this user's systemd knows of the daemon's unit, by its load state.
pub fn daemon_unit() -> DaemonUnit {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: systemctl reads the daemon's systemd user unit; it starts no process itself"
    )]
    let output = Command::new("systemctl")
        .args([
            "--user",
            "show",
            "-p",
            "LoadState",
            "--value",
            daemon_unit_name(),
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => unit_of(&String::from_utf8_lossy(&output.stdout)),
        _ => DaemonUnit::Absent,
    }
}

fn unit_of(load_state: &str) -> DaemonUnit {
    match load_state.trim() {
        "loaded" => DaemonUnit::Managed,
        "masked" => DaemonUnit::Masked,
        _ => DaemonUnit::Absent,
    }
}

/// Starts the daemon's unit if it is not running: nothing for one that runs.
pub fn start_daemon() -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: systemctl asks systemd to start the daemon's user unit; it starts no process itself"
    )]
    let mut command = Command::new("systemctl");
    command.args(["--user", "start", daemon_unit_name()]);
    process::output(command, RESTART_TIMEOUT).context("Starting river-pilot-daemon")?;
    Ok(())
}

pub fn restart_daemon() -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: systemctl asks systemd to restart the daemon's user unit; it starts no process itself"
    )]
    let mut command = Command::new("systemctl");
    command.args(["--user", "restart", daemon_unit_name()]);
    process::output(command, RESTART_TIMEOUT).context("Restarting river-pilot-daemon")?;
    Ok(())
}

/// Polls the unit once a second for `window`. `Restart=always` turns a
/// crashing daemon into `activating (auto-restart)` with a rising
/// `NRestarts`, so any sample that is not `active (running)` at the first
/// sample's restart count fails the startup.
pub fn observe(window: Duration) -> Result<Startup> {
    let started = Instant::now();
    let baseline = show()?;
    let mut sample = baseline.clone();
    loop {
        debug!(
            ?sample,
            elapsed = started.elapsed().as_secs(),
            "river-pilot-daemon startup sample"
        );
        if sample.active != "active"
            || sample.sub != "running"
            || sample.restarts != baseline.restarts
        {
            return Ok(Startup::Failed(format!(
                "is {} ({}) with {} restarts {}s after starting",
                sample.active,
                sample.sub,
                sample.restarts,
                started.elapsed().as_secs()
            )));
        }
        if started.elapsed() >= window {
            return Ok(Startup::Running);
        }
        std::thread::sleep(Duration::from_secs(1));
        sample = show()?;
    }
}

/// Whether the unit is `active (running)` now.
pub fn running() -> Result<bool> {
    let sample = show()?;
    Ok(sample.active == "active" && sample.sub == "running")
}

/// The executable of the unit's main process, symlinks resolved; none
/// while the unit has no main process.
pub fn main_executable() -> Result<Option<PathBuf>> {
    let daemon_unit = daemon_unit_name();
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: systemctl reads the daemon unit's main process; it starts no process itself"
    )]
    let mut command = Command::new("systemctl");
    command.args(["--user", "show", "-p", "MainPID", "--value", daemon_unit]);
    let output = process::output(command, Duration::from_secs(60))?;
    let text = String::from_utf8_lossy(&output);
    let pid: u32 = text
        .trim()
        .parse()
        .with_context(|| format!("MainPID of {daemon_unit} is not a number: {text:?}"))?;
    if pid == 0 {
        return Ok(None);
    }
    executable(pid)
        .with_context(|| format!("Reading the executable of {daemon_unit}'s main process"))
}

/// The executable of process `pid`; none once it has exited.
fn executable(pid: u32) -> Result<Option<PathBuf>> {
    match fs_err::read_link(format!("/proc/{pid}/exe")) {
        Ok(executable) => Ok(Some(executable)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    active: String,
    sub: String,
    restarts: u32,
}

fn show() -> Result<Snapshot> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: systemctl reads the daemon's systemd user unit; it starts no process itself"
    )]
    let mut command = Command::new("systemctl");
    command.args([
        "--user",
        "show",
        "-p",
        "ActiveState,SubState,NRestarts",
        daemon_unit_name(),
    ]);
    let output = process::output(command, Duration::from_secs(60))?;
    parse_show(&String::from_utf8_lossy(&output))
}

fn parse_show(text: &str) -> Result<Snapshot> {
    let daemon_unit = daemon_unit_name();
    let mut active = None;
    let mut sub = None;
    let mut restarts = None;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("ActiveState", value)) => active = Some(value.trim().to_owned()),
            Some(("SubState", value)) => sub = Some(value.trim().to_owned()),
            Some(("NRestarts", value)) => {
                restarts = Some(value.trim().parse().with_context(|| {
                    format!("NRestarts of {daemon_unit} is not a number: {value:?}")
                })?);
            }
            _ => {}
        }
    }
    match (active, sub, restarts) {
        (Some(active), Some(sub), Some(restarts)) => Ok(Snapshot {
            active,
            sub,
            restarts,
        }),
        _ => bail!(
            "systemctl show {daemon_unit} did not report ActiveState, SubState, and NRestarts: {text:?}"
        ),
    }
}

// FNV-1a, not std's hasher: a host's offset must not move between builds.
fn heal_offset(host: &str) -> u32 {
    let hash = host.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    (hash % 3600) as u32
}

pub fn units(installer: &Path, offset: u32) -> [(&'static str, String); 3] {
    let flavor = crate::flavor::current();
    let installer = installer.to_string_lossy();
    let product = flavor.product_name;
    let slug = flavor.slug;
    let daemon_name = flavor.daemon_name;
    [
        (
            flavor.systemd_daemon_unit,
            format!(
                "\
[Unit]
Description={product} daemon
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=%h/.local/share/{slug}/daemon/current/{daemon_name} run
Restart=always
RestartSec=2
OOMPolicy=continue
TimeoutStopSec={}

[Install]
WantedBy=default.target
",
                STOP_TIMEOUT.as_secs()
            ),
        ),
        (
            flavor.systemd_heal_service,
            format!(
                "\
[Unit]
Description=Update or repair {daemon_name}

[Service]
Type=oneshot
ExecStart={installer} heal --daemon
"
            ),
        ),
        (
            flavor.systemd_heal_timer,
            format!(
                "\
[Unit]
Description=Hourly {daemon_name} update

[Timer]
OnCalendar=*-*-* *:{:02}:{:02}
Persistent=true

[Install]
WantedBy=timers.target
",
                offset / 60,
                offset % 60
            ),
        ),
    ]
}

fn systemctl(args: &[&str]) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: systemctl manages the daemon's systemd user unit; it starts no process itself"
    )]
    let mut command = Command::new("systemctl");
    command.arg("--user").args(args);
    process::output(command, Duration::from_secs(60))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn a_unit_is_the_daemons_by_its_load_state() {
        assert_eq!(unit_of("loaded\n"), DaemonUnit::Managed);
        assert_eq!(unit_of("masked\n"), DaemonUnit::Masked);
        assert_eq!(unit_of("not-found\n"), DaemonUnit::Absent);
        assert_eq!(unit_of(""), DaemonUnit::Absent);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_exited_has_no_executable() {
        let mut child = Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        assert_eq!(executable(child.id()).unwrap(), None);
        assert!(executable(std::process::id()).unwrap().is_some());
    }

    #[test]
    fn the_units_render_exactly() {
        let [daemon, service, timer] =
            units(Path::new("/usr/local/bin/river-pilot-installer"), 754);
        assert_eq!(daemon.0, "river-pilot-daemon.service");
        assert_eq!(
            daemon.1,
            "[Unit]\n\
             Description=River Pilot daemon\n\
             After=network-online.target\n\
             Wants=network-online.target\n\
             \n\
             [Service]\n\
             ExecStart=%h/.local/share/river-pilot/daemon/current/river-pilot-daemon run\n\
             Restart=always\n\
             RestartSec=2\n\
             OOMPolicy=continue\n\
             TimeoutStopSec=120\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n"
        );
        assert_eq!(service.0, "river-pilot-installer-heal.service");
        assert_eq!(
            service.1,
            "[Unit]\n\
             Description=Update or repair river-pilot-daemon\n\
             \n\
             [Service]\n\
             Type=oneshot\n\
             ExecStart=/usr/local/bin/river-pilot-installer heal --daemon\n"
        );
        assert_eq!(timer.0, "river-pilot-installer-heal.timer");
        assert_eq!(
            timer.1,
            "[Unit]\n\
             Description=Hourly river-pilot-daemon update\n\
             \n\
             [Timer]\n\
             OnCalendar=*-*-* *:12:34\n\
             Persistent=true\n\
             \n\
             [Install]\n\
             WantedBy=timers.target\n"
        );
    }

    #[test]
    fn each_host_heals_at_its_own_fixed_second_of_the_hour() {
        let host = "vm-ada\n/home/ada";
        assert_eq!(heal_offset(host), heal_offset(host));
        assert_ne!(
            heal_offset("vm-cleo\n/home/cleo"),
            heal_offset("vm-finn\n/home/finn")
        );
        let offsets: Vec<u32> = (0..200)
            .map(|n| heal_offset(&format!("vm-{n}\n/home/user{n}")))
            .collect();
        assert!(offsets.iter().all(|offset| *offset < 3600), "{offsets:?}");
        let minutes: BTreeSet<u32> = offsets.iter().map(|offset| offset / 60).collect();
        assert!(
            minutes.len() >= 50,
            "200 hosts heal in only {} distinct minutes: {minutes:?}",
            minutes.len()
        );
    }

    #[test]
    fn systemctl_show_output_is_parsed() {
        assert_eq!(
            parse_show("ActiveState=active\nSubState=running\nNRestarts=0\n").unwrap(),
            Snapshot {
                active: "active".to_owned(),
                sub: "running".to_owned(),
                restarts: 0,
            }
        );
        assert_eq!(
            parse_show("NRestarts=3\nActiveState=activating\nSubState=auto-restart\n").unwrap(),
            Snapshot {
                active: "activating".to_owned(),
                sub: "auto-restart".to_owned(),
                restarts: 3,
            }
        );
        assert!(parse_show("ActiveState=active\nSubState=running\n").is_err());
        assert!(parse_show("ActiveState=active\nSubState=running\nNRestarts=many\n").is_err());
    }

    #[test]
    fn units_land_under_the_user_systemd_directory() {
        let paths = Paths::new("/home/ada".into());
        assert_eq!(
            paths.systemd_unit(DAEMON_UNIT),
            Path::new("/home/ada/.config/systemd/user/river-pilot-daemon.service")
        );
    }
}
