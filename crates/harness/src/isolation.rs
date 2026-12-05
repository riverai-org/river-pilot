//! Runs each local tool command in its own systemd scope under a
//! memory-limited slice, so an out-of-memory kill takes that command and
//! never the daemon that started it. Each scope sits in a slice of its own
//! below the limited one, which keeps counting the OOM kills in it after the
//! scope is gone, until the daemon has read the count and stops it.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Command as StdCommand,
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use tokio::process::Command;
use tracing::{debug, info, warn};

/// Reads the effective UID of the connected Unix domain socket peer portably
/// across Linux (`SO_PEERCRED`) and macOS (`getpeereid`).
pub fn unix_peer_uid(stream: &std::os::unix::net::UnixStream) -> std::io::Result<u32> {
    use std::os::unix::io::AsRawFd;

    #[cfg(target_os = "macos")]
    {
        let mut uid: nix::libc::uid_t = 0;
        let mut gid: nix::libc::gid_t = 0;
        // SAFETY: valid file descriptor and writable out-pointers for getpeereid.
        let rc = unsafe { nix::libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(uid)
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `ucred` is plain-old-data and filled by the kernel on success.
        let mut cred: nix::libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<nix::libc::ucred>() as nix::libc::socklen_t;
        // SAFETY: valid file descriptor and sized `ucred` buffer for SO_PEERCRED.
        let rc = unsafe {
            nix::libc::getsockopt(
                stream.as_raw_fd(),
                nix::libc::SOL_SOCKET,
                nix::libc::SO_PEERCRED,
                (&raw mut cred).cast::<nix::libc::c_void>(),
                &raw mut len,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = stream.as_raw_fd();
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "peer UID inspection is unsupported on this target",
        ))
    }
}

/// The slice of the user's systemd manager that holds every tool command.
const SLICE: &str = "river-pilot-tools.slice";
/// Above this share of RAM the kernel reclaims and throttles tool commands.
const MEMORY_HIGH: &str = "80%";
/// At this share of RAM the kernel OOM-kills inside the slice.
const MEMORY_MAX: &str = "90%";
/// How long a scope systemd stops after an OOM kill may take to die.
const STOP_TIMEOUT: &str = "3s";
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(10);
const SETTLE: Duration = Duration::from_secs(5);

/// A memory-limited slice of the user's systemd manager that tool commands
/// run under, one transient scope per command.
#[derive(Debug)]
pub struct Isolation {
    slice: String,
    memory_max: u64,
    /// This daemon's tag in the names of its commands' slices
    /// (`command_slice`): the same for every run of a daemon on the same
    /// data, so it can find the slices a run before it left, and tell them
    /// from another daemon's (`sweep_command_slices`).
    key: String,
    /// The user unit this process runs in, which every scope binds to.
    owner: Option<String>,
    /// This process, whose exit stops every scope it started.
    pid: u32,
    /// Whether the `systemd-run` that starts scopes takes
    /// `--expand-environment`: one that does may expand `$` in the command
    /// it runs unless told not to. Asked of that same executable, in the
    /// environment it runs in, before the first scope.
    verbatim: tokio::sync::OnceCell<bool>,
    /// The leave to reach the user manager that every call to it takes.
    manager: Manager,
}

/// Runs `$4...` in place of this shell, beside a watcher in its own
/// session, out of reach of the command's process-group cleanup: the
/// shell runs the command only once the watcher, already in its own
/// session, says so on a pipe, as the executor kills the command's group
/// as soon as the command exits, and would take a watcher still in it. A
/// watcher that fails before it says so closes the pipe, and the command
/// runs regardless. The
/// watcher SIGKILLs scope `$2` once process `$1`, the daemon, is gone,
/// however it went. Once it is the scope's last process, or systemd stops
/// the scope, it exits, first writing the scope's `oom_kill` count to `$3`
/// when it is not zero: the cgroup that holds the count goes with the
/// watcher, and systemd may end the scope without recording an OOM kill in
/// its `Result`. `systemd-run` may expand `$` in the arguments it runs, as
/// `ExecStart=` does, turning `$$` into `$`, so the script holds neither
/// `$$` nor `${`: the watcher reads its own pid from `/proc/self/stat`.
/// The command runs with an `oom_score_adj` 100 above the watcher's, at
/// most 1000, which raising needs no privilege for: the OOM killer then
/// prefers the command's processes to the watcher, whose kill would lose
/// the record, by a tenth of the memory limit, less when the watcher's own
/// score is within 100 of the cap.
const WATCH: &str = r#"{ setsid sh -c '
echo >&3
exec 3>&-
owner=$1 unit=$2 record=$3
read -r self rest < /proc/self/stat
cgroup=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
leave() {
  kills=$(sed -n "s/^oom_kill //p" "$cgroup/memory.events" 2>/dev/null)
  [ -n "$kills" ] && [ "$kills" -gt 0 ] && echo "$kills" > "$record.part" && mv -f "$record.part" "$record"
  exit 0
}
trap leave TERM
while kill -0 "$owner" 2>/dev/null; do
  others=
  while read -r pid; do [ "$pid" = "$self" ] || others=1; done < "$cgroup/cgroup.procs"
  [ -n "$others" ] || leave
  sleep 0.5
done
systemctl --user kill --signal=SIGKILL "$unit"
' river-pilot-tool-watch "$1" "$2" "$3" 3>&1 </dev/null >/dev/null 2>&1 & } | read -r ready
shift 3
read -r adj < /proc/self/oom_score_adj
adj=$((adj + 100))
[ "$adj" -le 1000 ] || adj=1000
{ echo "$adj" > /proc/self/oom_score_adj; } 2>/dev/null
exec "$@""#;

/// The drop-in, in the user manager's runtime directory, that makes each
/// start of a unit first stop the tool scopes bound to it, and fails the
/// start when it cannot list them or one still holds a cgroup after the
/// stop. Neither the stop's status nor a scope's state is the verdict: the
/// stop fails on a scope that unloaded after the listing, and a scope that
/// outlives its stop timeout ends `failed` with processes left.
const SWEEP: &str = r#"[Service]
ExecStartPre=/bin/sh -c 'bound=$$(systemctl --user show -p BoundBy --value %n) || exit 1; set --; for unit in $$bound; do case $$unit in river-pilot-tool-*) set -- "$$@" "$$unit";; esac; done; [ $$# -eq 0 ] && exit 0; systemctl --user stop "$$@"; cgroups=$$(systemctl --user show -p ControlGroup --value "$$@") || exit 1; for cgroup in $$cgroups; do echo "river-pilot-tool scopes still hold $$cgroups after stopping $$*" >&2; exit 1; done; systemctl --user reset-failed "$$@" 2>/dev/null; true'
"#;

static SHARED: OnceLock<Option<Arc<Isolation>>> = OnceLock::new();

/// Leave to reach the user's systemd manager: every call that runs
/// `systemctl` or `systemd-run` takes one (`Manager::systemctl`,
/// `Isolation::setup`), so nothing reaches a manager without it. Only two
/// things make one: the daemon's own entry points (`for_the_daemon`) and the
/// tests that run tool scopes in this machine's manager on purpose
/// (`for_real_manager_tests`). A library, any other test, and anything else
/// that never asks has no isolation and never runs either command, so no
/// test reaches a user manager by forgetting to mark itself.
#[derive(Clone, Debug)]
pub struct Manager(());

impl Manager {
    /// For the daemon's own entry points only, through
    /// `ToolIsolation::for_the_daemon`: `river-pilot-daemon run`, and the app's own
    /// daemon. `None` in a test's process (`TEST_HOME`) unless the test
    /// stands in for the user manager in its own home (`manager_program`): a
    /// daemon a test starts then runs its tool commands in its own cgroup,
    /// and reaches no user manager.
    fn for_the_daemon() -> Option<Self> {
        let env = |name: &str| std::env::var_os(name);
        for program in ["systemctl", "systemd-run"] {
            if let Err(error) = manager_program_in(program, env) {
                info!(
                    error = format!("{error:#}"),
                    "tool commands run in River Pilot's own cgroup"
                );
                return None;
            }
        }
        Some(Self(()))
    }

    /// For the tests that run tool scopes in this machine's own user
    /// manager on purpose, and only where asked to, with
    /// `RIVER_PILOT_TEST_REAL_USER_MANAGER=1`, as CI's throwaway runner is:
    /// `None` everywhere else, a developer's machine or a VM, where they
    /// skip, saying why. Even when asked, an error rather than a manager
    /// beside a live River Pilot (`real_manager_tests_allowed`), decided from the
    /// cgroup filesystem without a call to any manager, so setting the
    /// variable by accident where agents run cannot touch them.
    pub fn for_real_manager_tests() -> Result<Option<Self>> {
        let uid = nix::unistd::getuid();
        let cgroup = PathBuf::from(format!(
            "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service"
        ));
        let env = |name: &str| std::env::var_os(name);
        let me = Me {
            pid: std::process::id(),
            uid: uid.as_raw(),
        };
        let allowed =
            real_manager_tests_allowed(env, &cgroup, Path::new("/proc"), me, |path: &Path| {
                std::fs::read_link(path)
            })?;
        Ok(allowed.then_some(Self(())))
    }

    /// The executable `program` (`systemctl`, `systemd-run`) names for this
    /// process (`manager_program`).
    pub fn program(&self, program: &str) -> Result<PathBuf> {
        manager_program(program)
    }

    /// `program` (`systemctl`, `systemd-run`) as a command that reaches the
    /// user manager (`manager_program`), with the runtime directory it
    /// finds the manager in (`runtime_dir`). Any other program is refused:
    /// this builds the user manager's own programs and nothing else.
    pub fn command(&self, program: &str) -> Result<StdCommand> {
        ensure!(
            matches!(program, "systemctl" | "systemd-run"),
            "{program} is not one of the user manager's programs"
        );
        #[expect(
            clippy::disallowed_methods,
            reason = "tool machinery: the user manager's own programs, systemctl and systemd-run, which manage the systemd scopes tool commands run in"
        )]
        let mut command = StdCommand::new(self.program(program)?);
        if let Some(dir) = runtime_dir() {
            command.env("XDG_RUNTIME_DIR", dir);
        }
        Ok(command)
    }

    /// What `systemctl --user args` prints; an error when it fails.
    pub fn systemctl_blocking<I: IntoIterator<Item = S>, S: AsRef<OsStr>>(
        &self,
        args: I,
    ) -> Result<String> {
        let mut command = self.command("systemctl")?;
        command.arg("--user").args(args);
        let output = command
            .output()
            .with_context(|| format!("running {command:?}"))?;
        if !output.status.success() {
            bail!(
                "{command:?} failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// `systemctl_blocking`, without blocking the runtime, and within
    /// `SYSTEMCTL_TIMEOUT`.
    pub async fn systemctl<I: IntoIterator<Item = S>, S: AsRef<OsStr>>(
        &self,
        args: I,
    ) -> Result<String> {
        let mut command = Command::from(self.command("systemctl")?);
        command.arg("--user").args(args).kill_on_drop(true);
        let output = tokio::time::timeout(SYSTEMCTL_TIMEOUT, command.output())
            .await
            .with_context(|| format!("{command:?} did not finish within {SYSTEMCTL_TIMEOUT:?}"))?
            .with_context(|| format!("running {command:?}"))?;
        if !output.status.success() {
            bail!(
                "{command:?} failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Sets up this process's tool slice before any command runs, and makes
/// every later start of the service this process runs in wait until the
/// tool commands of the process before it are gone. Fails only when that
/// cannot be arranged; without a user manager, tool commands run in this
/// process's own cgroup. Only the daemon's own entry points can call it,
/// with the `Manager` only they make.
///
/// `key` names this daemon in its commands' slices: the same for every run
/// on the same data, and lowercase letters and digits only.
pub fn init(key: &str, manager: Manager) -> Result<()> {
    let isolation = start(Some(key), manager)?;
    if let Some(isolation) = &isolation {
        isolation.sweep_on_start()?;
    }
    let _ = SHARED.set(isolation);
    Ok(())
}

/// This process's tool slice, `SLICE` limited to `MEMORY_HIGH` and
/// `MEMORY_MAX` of RAM, as `init` set it up. `None` without it: in any
/// process but the daemon, as a test's is, and where there is no systemd
/// user manager, such as macOS or a container. Tool commands then run in
/// this process's own cgroup.
pub fn shared() -> Option<Arc<Isolation>> {
    SHARED.get().cloned().flatten()
}

/// What marks a process as a test's: the test's own home, which a stand-in
/// for the user manager must be in (`manager_program`). A test run also
/// marks its processes with `RIVER_PILOT_TEST_MODE=1` (the desktop scenarios) or
/// `RIVER_PILOT_TEST_USER_RUNTIME_DIR` (a sealed test machine); a process marked
/// only so has no home to stand one in, and reaches no user manager at all.
pub const TEST_HOME: &str = "RIVER_PILOT_TEST_HOME";

/// The program a call to the user manager runs (`systemctl`,
/// `systemd-run`): by name outside a test. In a test's process, only the
/// stand-in for it on PATH inside the test's home, by its path, and only
/// with no session bus; otherwise the call fails and reaches nothing.
fn manager_program(program: &str) -> Result<PathBuf> {
    manager_program_in(program, |name| std::env::var_os(name))
}

/// `manager_program` for the environment `env` reads.
fn manager_program_in(program: &str, env: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.is_empty());
    let home = set(TEST_HOME).map(PathBuf::from);
    let test = home.is_some()
        || set("RIVER_PILOT_TEST_MODE").is_some_and(|mode| mode == "1")
        || set("RIVER_PILOT_TEST_USER_RUNTIME_DIR").is_some();
    if !test {
        return Ok(PathBuf::from(program));
    }
    let Some(home) = home else {
        bail!(
            "this is a test's process, which reaches no user manager: it names no home of its own ({TEST_HOME}) to stand one in"
        );
    };
    if let Some(bus) = set("DBUS_SESSION_BUS_ADDRESS") {
        bail!(
            "this is a test's process with the session bus {}, which reaches this machine's user manager",
            bus.to_string_lossy()
        );
    }
    let path = env("PATH").unwrap_or_default();
    let Some(found) = std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
    else {
        bail!(
            "this is a test's process, and nothing on its PATH stands in for `{program}` in its home {}",
            home.display()
        );
    };
    // Symlinks and `..` resolved: a stand-in is a file of the test's own.
    let real = fs_err::canonicalize(&found)?;
    let home = fs_err::canonicalize(&home)?;
    if !real.starts_with(&home) {
        bail!(
            "this is a test's process, and `{program}` on its PATH is {}, outside its home {}: it would reach this machine's user manager",
            real.display(),
            home.display()
        );
    }
    // What was checked, not `found`: a relative PATH entry names another
    // file once a command runs in another directory.
    Ok(real)
}

/// Where a daemon runs its tool commands (`run_daemon` takes one): in the
/// user's systemd manager, with the `Manager` only the daemon's own entry
/// points make (`for_the_daemon`), or, for a test, in its own cgroup
/// (`none`), which only a test build can name. A production caller cannot
/// drop isolation by choosing a different entry point: every one takes this.
#[derive(Debug)]
pub struct ToolIsolation(Option<Manager>);

impl ToolIsolation {
    /// The daemon's own entry points' (`river-pilot-daemon run`, the app's own
    /// daemon): tool commands in the user's manager, unless this is a
    /// test's process (`Manager::for_the_daemon`).
    pub fn for_the_daemon() -> Self {
        Self(Manager::for_the_daemon())
    }

    /// For a test: tool commands in the test's own cgroup. Only a test build
    /// has it (`cfg(test)`, or the `testing` feature that only
    /// dev-dependencies enable), so a production build cannot name the
    /// unisolated path.
    #[cfg(any(test, feature = "testing"))]
    pub fn none() -> Self {
        Self(None)
    }

    /// The `Manager`, when tool commands run in the user's manager.
    pub fn into_manager(self) -> Option<Manager> {
        self.0
    }
}

/// What asks for the tests that run tool scopes in this machine's own user
/// manager (`Manager::for_real_manager_tests`). Set on CI's throwaway
/// runner only.
const REAL_MANAGER_TESTS: &str = "RIVER_PILOT_TEST_REAL_USER_MANAGER";

/// The units of a live River Pilot: a daemon, and the slice its tools run in.
const LIVE_RIVER_PILOT: [&str; 3] = [
    "river-pilot-daemon.service",
    "river-pilot-dev-daemon.service",
    SLICE,
];

/// The programs a live River Pilot daemon runs as: the daemon's own
/// (`river-pilot-daemon run`, or a dev build's), and the app's, which runs its own
/// daemon as `<app> daemon run` (`River Pilot`, or `river-pilot` built by cargo).
const RIVER_PILOT_PROGRAMS: [&str; 3] = [
    "river-pilot-daemon",
    "river-pilot-dev-daemon",
    "river-pilot",
];

fn extra_live_units() -> &'static RwLock<Vec<&'static str>> {
    static UNITS: OnceLock<RwLock<Vec<&'static str>>> = OnceLock::new();
    UNITS.get_or_init(|| RwLock::new(Vec::new()))
}

fn extra_live_programs() -> &'static RwLock<Vec<&'static str>> {
    static PROGRAMS: OnceLock<RwLock<Vec<&'static str>>> = OnceLock::new();
    PROGRAMS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Registers additional daemon program names and `systemd --user` units for a
/// pluggable distribution flavor so real-manager isolation tests never run
/// beside a live daemon of that flavor.
pub fn register_flavor_programs(programs: &[&'static str], units: &[&'static str]) {
    let mut pg = extra_live_programs()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    for &program in programs {
        if !RIVER_PILOT_PROGRAMS.contains(&program) && !pg.contains(&program) {
            pg.push(program);
        }
    }
    let mut ug = extra_live_units()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    for &unit in units {
        if !LIVE_RIVER_PILOT.contains(&unit) && !ug.contains(&unit) {
            ug.push(unit);
        }
    }
}

/// The test process asking (`real_manager_tests_allowed`): it and its
/// descendants are the test's own, never a live River Pilot.
#[derive(Clone, Copy, Debug)]
struct Me {
    pid: u32,
    uid: u32,
}

/// Whether a process whose executable is `exe` and whose arguments are
/// `argv` runs a River Pilot daemon: a River Pilot program (`RIVER_PILOT_PROGRAMS`), by its
/// executable or its `argv[0]`, wherever it lives, whose arguments, after
/// the app's `daemon`, start with `run`. Its link clients and tool parents
/// (`river-pilot-daemon link`, `--river-pilot-tool-parent`) run beside a daemon, which
/// this finds on its own.
fn runs_a_river_pilot_daemon(exe: Option<&str>, argv: &[String]) -> bool {
    let named = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        // A daemon whose executable an upgrade replaced still runs it.
        let name = name.strip_suffix(" (deleted)").unwrap_or(name);
        let extra = extra_live_programs()
            .read()
            .unwrap_or_else(|e| e.into_inner());
        RIVER_PILOT_PROGRAMS
            .iter()
            .chain(extra.iter())
            .any(|program| name.eq_ignore_ascii_case(program))
    };
    let river_pilot = exe.is_some_and(named) || argv.first().is_some_and(|argv0| named(argv0));
    let mut args = argv.iter().skip(1).map(String::as_str);
    let runs = match args.next() {
        Some("run") => true,
        Some("daemon") => args.next() == Some("run"),
        _ => false,
    };
    river_pilot && runs
}

/// The longest command name the kernel keeps for a process (`comm`, taken
/// from its executable's file name): `TASK_COMM_LEN` less its terminator.
const COMM_LEN: usize = 15;

/// Whether `comm`, a process's command name as the kernel keeps it, names
/// a River Pilot program (`RIVER_PILOT_PROGRAMS` or a registered flavor program),
/// each cut to `COMM_LEN` as the kernel cuts names (`river-pilot-dev-daemon`
/// is `river-pilot-dev`).
fn names_a_river_pilot_program(comm: &str) -> bool {
    let extra = extra_live_programs()
        .read()
        .unwrap_or_else(|e| e.into_inner());
    RIVER_PILOT_PROGRAMS
        .iter()
        .chain(extra.iter())
        .any(|program| comm.eq_ignore_ascii_case(&program[..program.len().min(COMM_LEN)]))
}

/// Whether the tests that run tool scopes in a real user manager may run,
/// in the environment `env` reads, beside the user manager whose cgroup is
/// `cgroup`, with the processes `proc` lists: only when
/// `REAL_MANAGER_TESTS` is `1`, and then an error, not a yes, where a live
/// River Pilot runs, or where that cannot be told. A live River Pilot is a unit of one
/// active in the manager (`LIVE_RIVER_PILOT`, whose cgroups exist while they
/// are), a process under its tool slice, or a River Pilot daemon of this user
/// that is not the test's own (`runs_a_river_pilot_daemon`), however it was
/// started and whatever profile (`RIVER_PILOT_HOME`) it serves. Decided from the
/// environment, the cgroup filesystem and `/proc` alone: nothing here calls
/// a manager.
fn real_manager_tests_allowed(
    env: impl Fn(&str) -> Option<OsString>,
    cgroup: &Path,
    proc: &Path,
    me: Me,
    read_exe: impl Fn(&Path) -> std::io::Result<PathBuf>,
) -> Result<bool> {
    if env(REAL_MANAGER_TESTS).as_deref() != Some(OsStr::new("1")) {
        eprintln!(
            "skipping: tests run tool scopes in this machine's user manager only with {REAL_MANAGER_TESTS}=1"
        );
        return Ok(false);
    }
    let mut pending = vec![cgroup.to_owned()];
    while let Some(dir) = pending.pop() {
        let entries = fs_err::read_dir(&dir).with_context(|| {
            format!(
                "{REAL_MANAGER_TESTS}=1, but whether a live River Pilot runs in this user manager cannot be told from {}",
                cgroup.display()
            )
        })?;
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let extra_units = extra_live_units().read().unwrap_or_else(|e| e.into_inner());
            if let Some(unit) = LIVE_RIVER_PILOT
                .iter()
                .chain(extra_units.iter())
                .find(|unit| name == **unit)
            {
                bail!(
                    "{unit} is active in this user manager ({}): a live River Pilot runs here, and tests never run tool scopes beside it",
                    entry.path().display()
                );
            }
            pending.push(entry.path());
        }
    }
    // A tool command of a live River Pilot, under its own slice, wherever the
    // cgroup tree above sits. A test's own scopes are under its `riverpilottest`
    // slices, never this one, so tests running beside each other do not
    // refuse each other. And a daemon the app launches, which runs in none
    // of those units, with no tool slice while no tool command runs: by its
    // process.
    let live_slice = format!("/{SLICE}/");
    let processes = fs_err::read_dir(proc).with_context(|| {
        format!(
            "{REAL_MANAGER_TESTS}=1, but whether a live River Pilot runs here cannot be told from {}",
            proc.display()
        )
    })?;
    let mut parents = std::collections::HashMap::new();
    let mut daemons = Vec::new();
    for entry in processes {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        // Each look at a process: `None` when it has gone since the
        // listing, and an error, refusing, when it cannot be told.
        let look = |what: &str, result: std::io::Result<Vec<u8>>| -> Result<Option<Vec<u8>>> {
            match result {
                Ok(found) => Ok(Some(found)),
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32) =>
                {
                    Ok(None)
                }
                Err(error) => Err(anyhow::Error::new(error).context(format!(
                    "{REAL_MANAGER_TESTS}=1, but whether process {pid} is a live River Pilot cannot be told: reading its {what}"
                ))),
            }
        };
        let read = |name: &str| look(name, std::fs::read(dir.join(name)));
        // Its owner first: another user's process is no live River Pilot of this
        // user's, and is not looked into further.
        let Some(owner) = look(
            "owner",
            std::fs::metadata(&dir).map(|metadata| {
                std::os::unix::fs::MetadataExt::uid(&metadata)
                    .to_ne_bytes()
                    .to_vec()
            }),
        )?
        else {
            continue;
        };
        let owner = u32::from_ne_bytes(owner.try_into().unwrap_or_default());
        let Some(cgroups) = read("cgroup")? else {
            continue;
        };
        let cgroups = String::from_utf8_lossy(&cgroups);
        if cgroups.contains(&live_slice) {
            bail!(
                "process {pid} runs a live River Pilot's tool command ({}): a live River Pilot runs here, and tests never run tool scopes beside it",
                cgroups.trim()
            );
        }
        if owner != me.uid || pid == me.pid {
            continue;
        }
        let Some(status) = read("status")? else {
            continue;
        };
        let parent = String::from_utf8_lossy(&status)
            .lines()
            .find_map(|line| line.strip_prefix("PPid:"))
            .and_then(|ppid| ppid.trim().parse::<u32>().ok());
        if let Some(parent) = parent {
            parents.insert(pid, parent);
        }
        let Some(cmdline) = read("cmdline")? else {
            continue;
        };
        let argv: Vec<String> = cmdline
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        // What this guards against is a test run by accident beside a live
        // River Pilot, not an adversary renaming its processes. A process of this
        // user whose executable link it may not read is one that changed
        // credentials on its way to this user, and so is not dumpable: the
        // user manager itself (`systemd --user`), its `(sd-pam)`, and agents
        // that make themselves undumpable, such as ssh-agent. Every machine
        // with a user manager has some. A River Pilot daemon never is one: the user
        // manager or the app starts it by a plain fork and exec of a binary
        // that is not setuid, so its executable link is readable. Such a
        // process is judged by what any process may read instead: the command
        // name the kernel took from its executable's file name (`comm`, at
        // most `COMM_LEN` of it) and its arguments. Any other error looking
        // into it refuses.
        let exe = match read_exe(&dir.join("exe")) {
            Ok(exe) => match exe.into_os_string().into_string() {
                Ok(exe) => Some(exe),
                Err(_) => bail!(
                    "{REAL_MANAGER_TESTS}=1, but whether process {pid} is a live River Pilot cannot be told: its executable's path is not UTF-8"
                ),
            },
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => None,
            Err(error) => {
                // Refused unless the process has gone.
                look("executable", Err(error))?;
                continue;
            }
        };
        match exe {
            Some(exe) => {
                if runs_a_river_pilot_daemon(Some(&exe), &argv) {
                    daemons.push((pid, argv.join(" ")));
                }
            }
            None => {
                let Some(stat) = read("stat")? else {
                    continue;
                };
                let stat = String::from_utf8_lossy(&stat);
                let comm = stat
                    .split_once('(')
                    .and_then(|(_, rest)| rest.rsplit_once(')'))
                    .map_or("", |(comm, _)| comm);
                if names_a_river_pilot_program(comm) || runs_a_river_pilot_daemon(None, &argv) {
                    daemons.push((
                        pid,
                        format!(
                            "{}, named {comm} by the kernel, its executable unreadable",
                            argv.join(" ")
                        ),
                    ));
                }
            }
        }
    }
    // The test's own daemons are its descendants.
    let descends_from_me = |mut pid: u32| {
        for _ in 0..=parents.len() {
            if pid == me.pid {
                return true;
            }
            match parents.get(&pid) {
                Some(&parent) if parent != pid => pid = parent,
                _ => return false,
            }
        }
        false
    };
    if let Some((pid, command)) = daemons.iter().find(|(pid, _)| !descends_from_me(*pid)) {
        bail!(
            "process {pid} is a River Pilot daemon ({command}): a live River Pilot runs here, and tests never run tool scopes beside it"
        );
    }
    let runtime = env("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(user_runtime_dir, PathBuf::from);
    if !runtime.join("systemd/private").exists() {
        eprintln!("skipping: no systemd user manager to run tool scopes under");
        return Ok(false);
    }
    Ok(true)
}

/// Stops the empty command slices a run of this daemon before it left
/// (`Isolation::sweep_command_slices`). Call it once this daemon holds its
/// store, so no other run with the same key still runs; failures are
/// logged.
pub fn sweep_command_slices() {
    let Some(Some(isolation)) = SHARED.get() else {
        return;
    };
    if let Err(error) = isolation.sweep_command_slices() {
        warn!(
            error = format!("{error:#}"),
            "stopping the empty tool command slices a run before this one left"
        );
    }
}

fn start(key: Option<&str>, manager: Manager) -> Result<Option<Arc<Isolation>>> {
    if !cfg!(target_os = "linux") {
        info!(
            "tool commands run in River Pilot's own process tree: per-command memory isolation needs systemd on Linux"
        );
        return Ok(None);
    }
    let isolation = match Isolation::setup(manager, SLICE, MEMORY_HIGH, MEMORY_MAX) {
        Ok(mut isolation) => {
            if let Some(key) = key.filter(|key| valid_key(key)) {
                key.clone_into(&mut isolation.key);
            }
            isolation
        }
        Err(error) => {
            warn!(
                error = format!("{error:#}"),
                "tool commands run in River Pilot's own cgroup: an out-of-memory kill or memory pressure from one can stop or stall River Pilot"
            );
            return Ok(None);
        }
    };
    info!(
        slice = %isolation.slice,
        memory_max = isolation.memory_max,
        owner = ?isolation.owner,
        "tool commands run in their own systemd scopes"
    );
    Ok(Some(Arc::new(isolation)))
}

/// The runtime directory systemd makes for this user, `/run/user/<uid>`,
/// where its user manager listens: what a process without
/// `XDG_RUNTIME_DIR`, as one started over ssh often is, falls back to. A
/// test beside a real daemon names its own (`RIVER_PILOT_TEST_USER_RUNTIME_DIR`),
/// so nothing it starts reaches this machine's user manager or daemon.
pub fn user_runtime_dir() -> PathBuf {
    std::env::var_os("RIVER_PILOT_TEST_USER_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || PathBuf::from(format!("/run/user/{}", nix::unistd::getuid())),
            PathBuf::from,
        )
}

/// Where `sweep_on_start` puts its drop-in for `unit`.
pub fn sweep_dropin(unit: &str) -> Result<PathBuf> {
    Ok(user_runtime_dir().join(format!(
        "systemd/user/{unit}.d/50-river-pilot-tool-scopes.conf"
    )))
}

impl Isolation {
    /// Limits `slice` of the user's systemd manager to `memory_high` and
    /// `memory_max` (systemd sizes: bytes, `64M`, `90%`, `infinity`) until
    /// the next reboot. Fails when there is no reachable user manager.
    /// Each scope stops when this process exits, and binds to the user unit
    /// this process runs in.
    pub fn setup(
        manager: Manager,
        slice: &str,
        memory_high: &str,
        memory_max: &str,
    ) -> Result<Self> {
        manager.systemctl_blocking([
            "set-property",
            "--runtime",
            slice,
            &format!("MemoryHigh={memory_high}"),
            &format!("MemoryMax={memory_max}"),
        ])?;
        let shown = manager.systemctl_blocking(["show", "-p", "MemoryMax", "--value", slice])?;
        let memory_max = shown.trim().parse().with_context(|| {
            format!("{slice} reports MemoryMax={shown:?}, not a byte count, after setting it to {memory_max}")
        })?;
        let cgroup = fs_err::read_to_string("/proc/self/cgroup")?;
        let mut key = uuid::Uuid::new_v4().simple().to_string();
        key.truncate(12);
        Ok(Self {
            slice: slice.to_owned(),
            memory_max,
            key,
            owner: owner_unit(&cgroup),
            pid: std::process::id(),
            verbatim: tokio::sync::OnceCell::new(),
            manager,
        })
    }

    /// Makes every start of the service this process runs in first stop,
    /// and wait for, the tool scopes bound to it, whichever build that start
    /// runs: `systemctl restart` does not stop bound units, and a replaced
    /// or rolled-back daemon must not resume work beside them. The drop-in
    /// lives in the user manager's runtime directory, which a reboot clears
    /// along with every scope.
    pub fn sweep_on_start(&self) -> Result<()> {
        let Some(owner) = self
            .owner
            .as_deref()
            .filter(|owner| owner.ends_with(".service"))
        else {
            return Ok(());
        };
        let path = sweep_dropin(owner)?;
        if fs_err::read_to_string(&path).ok().as_deref() != Some(SWEEP) {
            if let Some(dir) = path.parent() {
                fs_err::create_dir_all(dir)?;
            }
            fs_err::write(&path, SWEEP)?;
        }
        if hook_loaded(&self.manager, owner, &path)? {
            return Ok(());
        }
        self.manager
            .systemctl_blocking(["daemon-reload"])
            .with_context(|| {
                format!(
                    "Reloading the user manager after writing {}",
                    path.display()
                )
            })?;
        if !hook_loaded(&self.manager, owner, &path)? {
            bail!(
                "{owner} has not loaded {} after daemon-reload",
                path.display()
            );
        }
        info!(owner, path = %path.display(), "each start of the owner unit stops its leftover tool scopes first");
        Ok(())
    }

    /// Stops the slice, killing whatever still runs in it, and drops its
    /// limits.
    pub fn remove(&self) -> Result<()> {
        self.manager
            .systemctl_blocking(["kill", "--signal=SIGKILL", &self.slice])?;
        self.manager.systemctl_blocking(["stop", &self.slice])?;
        self.manager.systemctl_blocking(["revert", &self.slice])?;
        Ok(())
    }

    /// A command that starts `program` in a new scope of the slice, and
    /// the scope's unit name. `systemd-run --scope` and `WATCH` exec
    /// `program`, so the process keeps its pid, process group,
    /// environment, and directory.
    pub(crate) async fn command(&self, program: &OsStr) -> Result<(Command, String)> {
        self.command_with(program, &[]).await
    }

    /// `command`, with the scope's unit given the systemd `properties` too.
    async fn command_with(
        &self,
        program: &OsStr,
        properties: &[&str],
    ) -> Result<(Command, String)> {
        let unit = format!("river-pilot-tool-{}.scope", uuid::Uuid::new_v4().simple());
        // This daemon's own, for the stop signals it takes from its tools.
        crate::stop_signal::record_scope(&unit);
        let systemd_run = self.manager.program("systemd-run")?;
        #[expect(
            clippy::disallowed_methods,
            reason = "tool machinery: systemd-run starts a tool command in a memory-limited scope, which owns it"
        )]
        let mut command = crate::environment::command(&systemd_run).await?;
        command
            .args(["--user", "--scope", "--quiet"])
            .arg(format!("--slice={}", self.command_slice(&unit)))
            .arg(format!("--unit={unit}"))
            .arg(format!("--property=TimeoutStopSec={STOP_TIMEOUT}"));
        let verbatim = *self
            .verbatim
            .get_or_init(|| async {
                // A probe, in a process group of its own, with no limit, as
                // before.
                let Ok(mut probe) = crate::environment::grouped(&systemd_run).await else {
                    return false;
                };
                probe
                    .arg("--help")
                    .output(None, crate::environment::Leftovers::Kill)
                    .await
                    .is_ok_and(|help| {
                        String::from_utf8_lossy(&help.stdout).contains("--expand-environment")
                    })
            })
            .await;
        if verbatim {
            // Newer `systemd-run` expands `$$` and `${NAME}` in the command
            // it runs by default, which would rewrite the tool command.
            command.arg("--expand-environment=no");
        }
        if let Some(owner) = &self.owner {
            command
                .arg(format!("--property=BindsTo={owner}"))
                .arg(format!("--property=After={owner}"));
        }
        for property in properties {
            command.arg(format!("--property={property}"));
        }
        command
            .args(["--", "sh", "-c", WATCH, "river-pilot-tool-watch"])
            .arg(self.pid.to_string())
            .arg(&unit)
            .arg(record_path(&unit)?)
            .arg(program);
        if let Some(dir) = runtime_dir() {
            command.env("XDG_RUNTIME_DIR", dir);
        }
        Ok((command, unit))
    }

    /// Whether the kernel OOM-killed a process of `unit`. Its command's
    /// slice (`command_slice`) says, in its `memory.events`, which counts
    /// the kills in the scope and outlives it until this stops the slice.
    /// The scope's own `memory.events`, the count its watcher recorded on
    /// leaving, and the scope's `Result` say too, for a slice that is gone.
    /// Those three all fail together when a second OOM kill, or systemd's
    /// stop on the first, takes the watcher before it leaves: the scope then
    /// empties at once, and systemd, whose OOM notice the kernel delays by
    /// up to 20 ms, ends it as a success. A kill seen once stays seen. A
    /// scope that failed is reset so it does not linger. Processes the
    /// command left behind, such as a build server, keep the scope running
    /// and are left alone; the slice is stopped, and the record their
    /// watcher writes on leaving removed, once they are gone.
    pub(crate) async fn oom_killed(&self, unit: &str) -> Result<bool> {
        let record = record_path(unit)?;
        let slice = self.command_slice(unit);
        let deadline = Instant::now() + SETTLE;
        let mut seen = false;
        // The scope's and the slice's cgroups once known, and whether the
        // scope may still run when this answers, so its watcher's record is
        // yet to come and its slice not yet empty.
        let mut cgroup = None;
        let mut slice_cgroup = None;
        let mut running = false;
        let outcome = loop {
            let shown = match self
                .manager
                .systemctl([
                    "show",
                    "-p",
                    "ActiveState",
                    "-p",
                    "Result",
                    "-p",
                    "ControlGroup",
                    unit,
                    slice.as_str(),
                ])
                .await
            {
                Ok(shown) => shown,
                Err(error) => break Err(error),
            };
            // One block of properties per unit, in the order asked.
            let (scope_shown, slice_shown) = shown.split_once("\n\n").unwrap_or((&shown, ""));
            let scope = match Scope::parse(scope_shown) {
                Ok(scope) => scope,
                Err(error) => break Err(error),
            };
            let counting = control_group(slice_shown);
            // What systemd says is kept before the cgroup is read, which can
            // fail on its own.
            if !scope.cgroup.is_empty() {
                cgroup = Some(scope.cgroup.to_owned());
            }
            if !counting.is_empty() {
                slice_cgroup = Some(counting.to_owned());
            }
            seen = seen || scope.result == "oom-kill";
            let live = match oom_kills(scope.cgroup).await {
                Ok(live) => live,
                Err(error) => break Err(error),
            };
            // Read after the scope's state: a scope seen gone has made every
            // kill it will, and the slice has counted them.
            let counted = match oom_kills(counting).await {
                Ok(counted) => counted,
                Err(error) => break Err(error),
            };
            seen = seen
                || live.is_some_and(|kills| kills > 0)
                || counted.is_some_and(|kills| kills > 0);
            if scope.state == "failed"
                && let Err(error) = self.manager.systemctl(["reset-failed", unit]).await
            {
                debug!(
                    error = format!("{error:#}"),
                    unit, "resetting a failed tool scope"
                );
            }
            if live.is_none() || matches!(scope.state, "failed" | "inactive") {
                break Ok(seen || recorded(&record).await);
            }
            if !seen || Instant::now() >= deadline {
                if seen {
                    debug!(
                        unit,
                        state = scope.state,
                        "OOM-killed tool scope did not settle"
                    );
                }
                running = true;
                break Ok(seen);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let killed = match outcome {
            Ok(killed) => Ok(killed),
            // Systemd or the cgroup could not be read, as while the cgroup is
            // removed. The scope may still run, so its watcher's record may
            // be yet to come; a kill already seen, or recorded, stands.
            Err(error) => {
                running = true;
                if seen || recorded(&record).await {
                    debug!(
                        error = format!("{error:#}"),
                        unit, "reading an OOM-killed tool scope"
                    );
                    Ok(true)
                } else {
                    Err(error)
                }
            }
        };
        remove_record(&record).await;
        if !running {
            // The scope is gone, and its slice empty.
            tokio::spawn(stop_slice(self.manager.clone(), slice));
        } else if slice_cgroup.is_some() || cgroup.is_some() {
            tokio::spawn(clean_up_once_gone(
                self.manager.clone(),
                cgroup,
                slice_cgroup,
                record,
                slice,
            ));
        }
        killed
    }

    /// For a scope whose `oom_killed` never ran (`ScopeGuard`): once the
    /// scope is gone, removes its watcher's record and stops its slice. A
    /// scope systemd never started has neither, and leaves nothing.
    async fn release(&self, unit: &str) {
        let slice = self.command_slice(unit);
        let record = match record_path(unit) {
            Ok(record) => record,
            Err(error) => {
                debug!(
                    error = format!("{error:#}"),
                    unit, "finding a tool scope's OOM record"
                );
                return;
            }
        };
        let shown = match self
            .manager
            .systemctl(["show", "-p", "ControlGroup", unit, slice.as_str()])
            .await
        {
            Ok(shown) => shown,
            Err(error) => {
                debug!(
                    error = format!("{error:#}"),
                    unit, "reading a canceled tool scope"
                );
                return;
            }
        };
        let (scope_shown, slice_shown) = shown.split_once("\n\n").unwrap_or((&shown, ""));
        let known = |cgroup: &str| (!cgroup.is_empty()).then(|| cgroup.to_owned());
        clean_up_once_gone(
            self.manager.clone(),
            known(control_group(scope_shown)),
            known(control_group(slice_shown)),
            record,
            slice,
        )
        .await;
    }

    /// The slice the command of scope `unit` runs in: a slice of its own
    /// below this one, named for this daemon's key and the scope's id. The
    /// memory limit stays on this slice, shared by every command.
    fn command_slice(&self, unit: &str) -> String {
        let stem = self.slice.strip_suffix(".slice").unwrap_or(&self.slice);
        let id = unit
            .strip_prefix("river-pilot-tool-")
            .and_then(|unit| unit.strip_suffix(".scope"))
            .unwrap_or(unit);
        format!("{stem}-{}{id}.slice", self.key)
    }

    /// Stops the empty command slices of this daemon's key: what a run of
    /// this daemon before it left when it stopped between a command's end
    /// and the stop of its slice, or while the command still ran. Another
    /// daemon's slices, with another key, are never touched, nor one that
    /// still holds a process.
    fn sweep_command_slices(&self) -> Result<()> {
        let stem = self.slice.strip_suffix(".slice").unwrap_or(&self.slice);
        let prefix = format!("{stem}-{}", self.key);
        let listed = self.manager.systemctl_blocking([
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--type=slice",
            &format!("{prefix}*.slice"),
        ])?;
        let slices: Vec<&str> = listed
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|unit| unit.starts_with(&prefix) && unit.ends_with(".slice"))
            .collect();
        if slices.is_empty() {
            return Ok(());
        }
        let shown = self.manager.systemctl_blocking(
            ["show", "-p", "Id", "-p", "ControlGroup"]
                .into_iter()
                .chain(slices.iter().copied()),
        )?;
        let empty: Vec<&str> = shown
            .split("\n\n")
            .filter_map(|block| {
                let id = block
                    .lines()
                    .find_map(|line| line.strip_prefix("Id="))?
                    .trim();
                let cgroup = control_group(block);
                (slices.contains(&id) && !cgroup.is_empty() && !populated(cgroup)).then_some(id)
            })
            .collect();
        if empty.is_empty() {
            return Ok(());
        }
        info!(
            slices = empty.len(),
            "stopping empty tool command slices a run before this one left"
        );
        self.manager
            .systemctl_blocking(["stop", "--no-block"].into_iter().chain(empty))?;
        Ok(())
    }

    /// The line a tool result ends with when the kernel OOM-killed it.
    pub(crate) fn oom_message(&self) -> String {
        format!(
            "Error: killed by OOM (memory limit {:.1} GB, shared by every tool command in {}). Use less memory: fewer parallel jobs, smaller inputs.",
            self.memory_max as f64 / 1e9,
            self.slice
        )
    }
}

struct Scope<'a> {
    state: &'a str,
    result: &'a str,
    cgroup: &'a str,
}

impl<'a> Scope<'a> {
    fn parse(text: &'a str) -> Result<Self> {
        let mut state = None;
        let mut result = None;
        let mut cgroup = "";
        for line in text.lines() {
            match line.split_once('=') {
                Some(("ActiveState", value)) => state = Some(value.trim()),
                Some(("Result", value)) => result = Some(value.trim()),
                Some(("ControlGroup", value)) => cgroup = value.trim(),
                _ => {}
            }
        }
        match (state, result) {
            (Some(state), Some(result)) => Ok(Self {
                state,
                result,
                cgroup,
            }),
            _ => bail!("systemctl show did not report ActiveState and Result: {text:?}"),
        }
    }
}

/// The `oom_kill` count of a cgroup: `None` when there is no cgroup or it
/// is gone (a file of a cgroup being removed reads `ENODEV`), 0 when it
/// counts none.
async fn oom_kills(cgroup: &str) -> Result<Option<u64>> {
    if cgroup.is_empty() {
        return Ok(None);
    }
    let path = Path::new("/sys/fs/cgroup")
        .join(cgroup.trim_start_matches('/'))
        .join("memory.events");
    // `tokio::fs`, not `fs_err`, whose wrapping hides the errno `gone` reads.
    let events = match tokio::fs::read_to_string(&path).await {
        Ok(events) => events,
        Err(error) if gone(&error) => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let Some(count) = events
        .lines()
        .find_map(|line| line.strip_prefix("oom_kill "))
    else {
        return Ok(Some(0));
    };
    count
        .trim()
        .parse()
        .map(Some)
        .with_context(|| format!("{} has oom_kill {count:?}", path.display()))
}

/// Whether reading a cgroup's file failed because the cgroup is gone: it
/// no longer exists, or it is being removed and reads `ENODEV`.
fn gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
        || error.raw_os_error() == Some(nix::errno::Errno::ENODEV as i32)
}

/// Where the watcher of scope `unit` records its `oom_kill` count on
/// leaving: the user manager's runtime directory, which a reboot clears.
fn record_path(unit: &str) -> Result<PathBuf> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => user_runtime_dir(),
    };
    Ok(dir.join(format!("{unit}.oom")))
}

async fn remove_record(record: &Path) {
    match fs_err::tokio::remove_file(record).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            debug!(error = %error, "removing a tool scope's OOM record");
        }
        _ => {}
    }
}

/// Cleans up after a command's scope whose `oom_killed` never runs, as when
/// the call's future is dropped on cancel: once the scope is gone, removes
/// its watcher's record and stops its slice. `disarm` it once
/// `oom_killed` has run, which cleans up itself.
pub(crate) struct ScopeGuard {
    isolation: Arc<Isolation>,
    unit: String,
    armed: bool,
}

impl ScopeGuard {
    pub(crate) fn new(isolation: Arc<Isolation>, unit: String) -> Self {
        Self {
            isolation,
            unit,
            armed: true,
        }
    }

    pub(crate) fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let isolation = self.isolation.clone();
        let unit = std::mem::take(&mut self.unit);
        runtime.spawn(async move { isolation.release(&unit).await });
    }
}

/// Once the scope `oom_killed` answered for while it still ran is gone,
/// removes `record`, which its watcher, the last process to leave, writes
/// before the scope's cgroup can go and nothing reads, and stops `slice`.
/// The slice's cgroup, `slice_cgroup`, says when it holds no process; else
/// the scope's, `cgroup`, when it is gone. With neither known the slice is
/// kept, for the next run's `sweep_command_slices`.
async fn clean_up_once_gone(
    manager: Manager,
    cgroup: Option<String>,
    slice_cgroup: Option<String>,
    record: PathBuf,
    slice: String,
) {
    let dir = |cgroup: &str| Path::new("/sys/fs/cgroup").join(cgroup.trim_start_matches('/'));
    match (&slice_cgroup, &cgroup) {
        (Some(slice_cgroup), _) => {
            while populated_now(slice_cgroup).await {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        (None, Some(cgroup)) => {
            while fs_err::tokio::metadata(dir(cgroup)).await.is_ok() {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
        (None, None) => return,
    }
    remove_record(&record).await;
    if slice_cgroup.is_some() {
        stop_slice(manager, slice).await;
    }
}

/// Stops a command's `slice`, empty once its scope is gone.
async fn stop_slice(manager: Manager, slice: String) {
    if let Err(error) = manager
        .systemctl(["stop", "--no-block", slice.as_str()])
        .await
    {
        debug!(
            error = format!("{error:#}"),
            slice, "stopping a tool command's slice"
        );
    }
}

/// Whether `cgroup` holds a process: its `cgroup.events` says `populated 1`.
/// A cgroup that cannot be read is taken to be gone, and so empty.
fn populated(cgroup: &str) -> bool {
    let events = Path::new("/sys/fs/cgroup")
        .join(cgroup.trim_start_matches('/'))
        .join("cgroup.events");
    std::fs::read_to_string(events)
        .is_ok_and(|events| events.lines().any(|line| line.trim() == "populated 1"))
}

/// `populated`, read without blocking the runtime.
async fn populated_now(cgroup: &str) -> bool {
    let events = Path::new("/sys/fs/cgroup")
        .join(cgroup.trim_start_matches('/'))
        .join("cgroup.events");
    tokio::fs::read_to_string(events)
        .await
        .is_ok_and(|events| events.lines().any(|line| line.trim() == "populated 1"))
}

/// The `ControlGroup` of one unit's block of `systemctl show` output,
/// empty when it has none.
fn control_group(shown: &str) -> &str {
    shown
        .lines()
        .find_map(|line| line.strip_prefix("ControlGroup="))
        .map_or("", str::trim)
}

/// Whether `key` can name a daemon in its commands' slices: lowercase
/// letters and digits, which a unit name keeps as written.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 32
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// The `oom_kill` count a scope's watcher recorded, 0 when it recorded none.
async fn recorded_kills(record: &Path) -> Result<u64> {
    let text = match fs_err::tokio::read_to_string(record).await {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    text.trim()
        .parse()
        .with_context(|| format!("{} records {text:?}", record.display()))
}

/// Whether the watcher recorded an OOM kill; an unreadable record says no.
async fn recorded(record: &Path) -> bool {
    recorded_kills(record).await.unwrap_or_else(|error| {
        debug!(
            error = format!("{error:#}"),
            "reading a tool scope's OOM record"
        );
        0
    }) > 0
}

/// Whether the user manager runs `owner` with the drop-in at `path` as
/// written, rather than the file merely existing on disk.
fn hook_loaded(manager: &Manager, owner: &str, path: &Path) -> Result<bool> {
    let shown = manager.systemctl_blocking([
        "show",
        "-p",
        "DropInPaths",
        "-p",
        "NeedDaemonReload",
        owner,
    ])?;
    let mut dropins = "";
    let mut stale = true;
    for line in shown.lines() {
        match line.split_once('=') {
            Some(("DropInPaths", value)) => dropins = value,
            Some(("NeedDaemonReload", value)) => stale = value.trim() != "no",
            _ => {}
        }
    }
    let path = path.to_string_lossy();
    Ok(!stale && dropins.split_whitespace().any(|loaded| loaded == path))
}

/// The user unit a process in `cgroup` (the text of `/proc/<pid>/cgroup`)
/// runs in, when it runs under a user manager: the last component of a
/// cgroup v2 path below `user@<uid>.service`.
fn owner_unit(cgroup: &str) -> Option<String> {
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let (_, below) = path.split_once("/user@")?.1.split_once(".service/")?;
    let unit = below.rsplit('/').next()?;
    (unit.ends_with(".service") || unit.ends_with(".scope")).then(|| unit.to_owned())
}

/// `XDG_RUNTIME_DIR` for reaching the user manager: the inherited one, else
/// `user_runtime_dir`, where systemd puts it; a daemon started over ssh
/// often has none.
fn runtime_dir() -> Option<PathBuf> {
    if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
        return None;
    }
    Some(user_runtime_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test's process reaches a user manager only through stand-ins in
    /// its own home, by their paths, and never with a session bus; outside
    /// a test every call runs the program by name, as before.
    #[test]
    fn a_tests_process_reaches_only_a_stand_in_manager_in_its_own_home() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let bin = home.path().join("service-managers");
        fs_err::create_dir_all(&bin).unwrap();
        for program in ["systemctl", "systemd-run"] {
            crate::fixture::executable(&bin.join(program), "#!/bin/sh\nexit 1\n").unwrap();
            crate::fixture::executable(&elsewhere.path().join(program), "#!/bin/sh\nexit 1\n")
                .unwrap();
        }
        // A symlink in the home to a program outside it is no stand-in.
        let linked = home.path().join("linked");
        fs_err::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("systemctl"), linked.join("systemctl"))
            .unwrap();
        let path = |dirs: &[&Path]| std::env::join_paths(dirs).unwrap();
        let run = |vars: Vec<(&str, OsString)>| {
            manager_program_in("systemctl", move |name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.clone())
            })
        };
        let home_var = (TEST_HOME, home.path().as_os_str().to_owned());
        let live_bus = (
            "DBUS_SESSION_BUS_ADDRESS",
            OsString::from("unix:path=/run/user/1000/bus"),
        );

        // Outside a test: by name, whatever PATH and the bus say.
        assert_eq!(
            run(vec![("PATH", path(&[elsewhere.path()])), live_bus.clone()]).unwrap(),
            PathBuf::from("systemctl")
        );
        // A test's stand-in, by the canonical path that was checked, even
        // where the temporary directory sits below a symlink.
        let stand_in = fs_err::canonicalize(bin.join("systemctl")).unwrap();
        assert_eq!(
            run(vec![
                home_var.clone(),
                ("PATH", path(&[&bin, elsewhere.path()]))
            ])
            .unwrap(),
            stand_in
        );
        // A home and a PATH named through a symlinked parent: the stand-in
        // runs by its canonical path, not the name it was found under,
        // which another working directory or a changed link could point
        // elsewhere.
        let aliases = tempfile::tempdir().unwrap();
        let alias = aliases.path().join("home");
        std::os::unix::fs::symlink(home.path(), &alias).unwrap();
        let found = run(vec![
            (TEST_HOME, alias.as_os_str().to_owned()),
            ("PATH", path(&[&alias.join("service-managers")])),
        ])
        .unwrap();
        assert_eq!(found, stand_in);
        assert!(found.is_absolute() && !found.starts_with(&alias));
        let refused = [
            // The first `systemctl` on PATH is outside the home.
            vec![home_var.clone(), ("PATH", path(&[elsewhere.path(), &bin]))],
            // A symlink out of the home.
            vec![home_var.clone(), ("PATH", path(&[&linked, &bin]))],
            // A session bus, whatever stands in.
            vec![home_var.clone(), ("PATH", path(&[&bin])), live_bus.clone()],
            // Nothing stands in.
            vec![home_var.clone(), ("PATH", OsString::new())],
            // Marked a test's, with no home to stand one in.
            vec![
                ("RIVER_PILOT_TEST_MODE", "1".into()),
                ("PATH", path(&[&bin])),
            ],
            vec![
                (
                    "RIVER_PILOT_TEST_USER_RUNTIME_DIR",
                    elsewhere.path().as_os_str().to_owned(),
                ),
                ("PATH", path(&[&bin])),
            ],
        ];
        for vars in refused {
            let shown = format!("{vars:?}");
            assert!(run(vars).is_err(), "reached a manager with {shown}");
        }
    }

    /// Nothing but the daemon's own entry points sets up isolation: in any
    /// other process, a test's among them, there is none, and no tool
    /// command reaches a user manager.
    #[test]
    fn a_process_that_never_set_up_isolation_has_none() {
        assert!(shared().is_none());
    }

    /// Newer `systemd-run` expands `$` in the command it runs as
    /// `ExecStart=` does: `$$` would become `$`, and the watcher would never
    /// find itself alone in its scope, keeping every scope until the daemon
    /// exits.
    #[test]
    fn the_watcher_holds_nothing_systemd_run_expands() {
        assert!(!WATCH.contains("$$"), "{WATCH}");
        assert!(!WATCH.contains("${"), "{WATCH}");
    }

    #[test]
    fn a_cgroup_being_removed_counts_as_gone() {
        let errno = |code: nix::errno::Errno| std::io::Error::from_raw_os_error(code as i32);
        assert!(gone(&errno(nix::errno::Errno::ENODEV)));
        assert!(gone(&errno(nix::errno::Errno::ENOENT)));
        assert!(!gone(&errno(nix::errno::Errno::EACCES)));
    }

    #[tokio::test]
    async fn a_missing_cgroup_has_no_count() -> Result<()> {
        let missing = format!(
            "/river-pilot-test-missing-{}.scope",
            uuid::Uuid::new_v4().simple()
        );
        assert_eq!(oom_kills(&missing).await?, None);
        assert_eq!(oom_kills("").await?, None);
        Ok(())
    }

    #[test]
    fn systemctl_show_output_is_parsed() {
        let scope =
            Scope::parse("Result=oom-kill\nControlGroup=/a/b.scope\nActiveState=failed\n").unwrap();
        assert_eq!(
            (scope.state, scope.result, scope.cgroup),
            ("failed", "oom-kill", "/a/b.scope")
        );
        let gone = Scope::parse("ActiveState=inactive\nResult=success\nControlGroup=\n").unwrap();
        assert_eq!((gone.state, gone.cgroup), ("inactive", ""));
        assert!(Scope::parse("ActiveState=active\n").is_err());
    }

    /// Runs the drop-in's `ExecStartPre` as systemd would for `unit`, with
    /// a `systemctl` on `PATH` that binds `unit` to the scopes in `bound`,
    /// says `not loaded` when told to stop a scope in `gone`, and reports
    /// every scope in `alive` still holding its cgroup after the stop.
    /// Returns whether the start may go ahead and every `systemctl` call it
    /// made.
    fn sweep(bound: &str, gone: &str, alive: &str) -> (bool, String) {
        let unit = "river-pilot-daemon.service";
        let line = SWEEP
            .lines()
            .find_map(|line| line.strip_prefix("ExecStartPre=/bin/sh -c '"))
            .and_then(|line| line.strip_suffix('\''))
            .expect("the drop-in runs one /bin/sh -c ExecStartPre");
        let script = line.replace("$$", "$").replace("%n", unit);
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        crate::fixture::executable(
            &dir.path().join("systemctl"),
            format!(
                r#"#!/bin/sh
echo "$*" >> '{log}'
case "$*" in
*"-p BoundBy"*) echo '{bound}';;
*"-p ControlGroup"*) shift 5; for unit; do case " {alive} " in *" $unit "*) echo "/river-pilot-tools.slice/$unit";; *) echo;; esac; echo; done;;
*" stop "*) shift 2; status=0; for unit; do case " {gone} " in *" $unit "*) echo "Failed to stop $unit: Unit $unit not loaded." >&2; status=5;; esac; done; exit $status;;
esac
"#,
                log = log.display(),
            ),
        )
        .unwrap();
        let path = format!(
            "{}:{}",
            dir.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let status = StdCommand::new("/bin/sh")
            .args(["-c", &script])
            .env("PATH", path)
            .status()
            .unwrap();
        let calls = fs_err::read_to_string(&log).unwrap_or_default();
        (status.success(), calls)
    }

    #[test]
    fn a_start_stops_the_bound_scopes_and_tolerates_ones_already_gone() {
        let bound = "river-pilot-tool-a.scope river-pilot-tool-b.scope other.service";
        let (started, calls) = sweep(bound, "river-pilot-tool-b.scope", "");
        assert!(started, "{calls}");
        assert!(
            calls.contains("stop river-pilot-tool-a.scope river-pilot-tool-b.scope\n"),
            "{calls}"
        );
        assert!(!calls.contains("other.service\n"), "{calls}");

        let (started, calls) = sweep(bound, "", "river-pilot-tool-a.scope");
        assert!(
            !started,
            "a scope still holding its cgroup after the stop must fail the start: {calls}"
        );

        let (started, calls) = sweep("other.service", "", "");
        assert!(started, "{calls}");
        assert!(!calls.contains("stop"), "{calls}");
    }

    /// The tests that run tool scopes in a real user manager run only where
    /// asked to, and never beside a live River Pilot, which they tell from its
    /// units' cgroups, its tool slice and its daemon's process, without
    /// calling a manager; where they cannot tell, they refuse too.
    #[test]
    fn real_manager_tests_never_run_beside_a_live_river_pilot() -> Result<()> {
        let root = tempfile::tempdir()?;
        let uid = std::os::unix::fs::MetadataExt::uid(&fs_err::metadata(root.path())?);
        let me = Me { pid: 100, uid };
        // A stand-in `/proc`: this test (100) under its shell, its own
        // daemons below it, and processes that are no live River Pilot. Each runs
        // the executable its `argv[0]` names unless it says otherwise.
        let proc = root.path().join("proc");
        // An executable link that only the process itself may read, as the
        // user manager's and `(sd-pam)`'s are.
        const UNREADABLE: &str = "<unreadable>";
        let read_exe = |path: &Path| -> std::io::Result<PathBuf> {
            let target = std::fs::read_link(path)?;
            if target == Path::new(UNREADABLE) {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            Ok(target)
        };
        let process_named = |pid: u32,
                             parent: u32,
                             comm: &str,
                             argv: &[&str],
                             exe: Option<&str>|
         -> Result<()> {
            let dir = proc.join(pid.to_string());
            fs_err::create_dir_all(&dir)?;
            fs_err::write(dir.join("status"), format!("Name:\tx\nPPid:\t{parent}\n"))?;
            fs_err::write(
                dir.join("stat"),
                format!("{pid} ({comm}) S {parent} {pid} {pid} 0\n"),
            )?;
            fs_err::write(
                dir.join("cmdline"),
                argv.iter()
                    .map(|arg| format!("{arg}\0"))
                    .collect::<String>(),
            )?;
            fs_err::write(
                dir.join("cgroup"),
                format!(
                    "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/test-{pid}.scope\n"
                ),
            )?;
            std::os::unix::fs::symlink(exe.unwrap_or(argv[0]), dir.join("exe"))?;
            Ok(())
        };
        let process = |pid: u32, parent: u32, argv: &[&str], exe: Option<&str>| {
            let name = argv[0].rsplit('/').next().unwrap_or(argv[0]);
            process_named(pid, parent, &name[..name.len().min(COMM_LEN)], argv, exe)
        };
        process(1, 0, &["/sbin/init"], None)?;
        process(90, 1, &["/bin/bash"], None)?;
        process(
            100,
            90,
            &["/work/target/debug/deps/isolation-0123", "--exact"],
            None,
        )?;
        // The test's own daemons, a child and a grandchild: not live.
        process(
            101,
            100,
            &["/work/target/debug/river-pilot-daemon", "run"],
            None,
        )?;
        process(
            102,
            101,
            &["/work/target/debug/river-pilot", "daemon", "run"],
            None,
        )?;
        // Beside a daemon, but no daemon: a link client, a tool parent, and
        // another program that runs.
        process(200, 1, &["/x/river-pilot-daemon", "link"], None)?;
        process(
            201,
            1,
            &["/x/river-pilot-daemon", "--river-pilot-tool-parent"],
            None,
        )?;
        process(202, 1, &["/usr/bin/python3", "run"], None)?;
        // One gone since the listing (nothing left to read in it), and a
        // name that is no process.
        fs_err::create_dir_all(proc.join("300"))?;
        fs_err::create_dir_all(proc.join("self"))?;
        let cgroup = root.path().join("user@1000.service");
        fs_err::create_dir_all(cgroup.join("app.slice/riverpilottest1.slice"))?;
        let runtime = root.path().join("runtime");
        fs_err::create_dir_all(runtime.join("systemd"))?;
        fs_err::write(runtime.join("systemd/private"), "")?;
        let asked = |asked: bool| {
            let runtime = runtime.clone();
            move |name: &str| match name {
                "RIVER_PILOT_TEST_REAL_USER_MANAGER" if asked => Some(OsString::from("1")),
                "XDG_RUNTIME_DIR" => Some(runtime.clone().into_os_string()),
                _ => None,
            }
        };
        let allowed = |asked_for: bool, cgroup: &Path, me: Me| {
            real_manager_tests_allowed(asked(asked_for), cgroup, &proc, me, read_exe)
        };
        assert!(allowed(true, &cgroup, me)?);
        assert!(!allowed(false, &cgroup, me)?);
        for unit in [
            "app.slice/river-pilot-daemon.service",
            "app.slice/deeper.slice/river-pilot-dev-daemon.service",
            "river-pilot-tools.slice",
        ] {
            let live = cgroup.join(unit);
            fs_err::create_dir_all(&live)?;
            let refused = allowed(true, &cgroup, me).expect_err("ran beside a live River Pilot");
            assert!(
                format!("{refused:#}").contains("a live River Pilot runs here"),
                "{refused:#}"
            );
            // Not asked: no look at all, and no run.
            assert!(!allowed(false, &cgroup, me)?);
            fs_err::remove_dir(&live)?;
        }
        let unknown = root.path().join("no-such-manager");
        let refused = allowed(true, &unknown, me)
            .expect_err("ran where a live River Pilot could not be ruled out");
        assert!(
            format!("{refused:#}").contains("cannot be told"),
            "{refused:#}"
        );
        // A process running a live River Pilot's tool command, under its own slice.
        process(400, 1, &["sh"], None)?;
        fs_err::write(
            proc.join("400/cgroup"),
            "0::/user.slice/user-1000.slice/user@1000.service/river-pilot.slice/river-pilot-tools.slice/river-pilot-tools-k2x.slice/river-pilot-tool-2.scope\n",
        )?;
        let refused =
            allowed(true, &cgroup, me).expect_err("ran beside a live River Pilot's tool command");
        assert!(
            format!("{refused:#}").contains("runs a live River Pilot's tool command"),
            "{refused:#}"
        );
        fs_err::remove_dir_all(proc.join("400"))?;
        // Live daemons in none of those units: wherever they live and
        // whatever profile they serve, by their program and arguments.
        for (argv, exe) in [
            // A profile daemon (`RIVER_PILOT_HOME=/srv/ada`), started by hand.
            (vec!["/srv/ada/bin/river-pilot-daemon", "run"], None),
            // The app's own daemon.
            (
                vec![
                    "/home/ada/.local/lib/river-pilot/River Pilot/river-pilot",
                    "daemon",
                    "run",
                ],
                None,
            ),
            // A dev build's.
            (vec!["river-pilot-dev-daemon", "run"], None),
            // One whose executable an upgrade replaced, under another argv[0].
            (
                vec!["daemon", "run"],
                Some("/home/ada/.local/share/river-pilot/daemon/abc/river-pilot-daemon (deleted)"),
            ),
        ] {
            process(500, 1, &argv, exe)?;
            let refused =
                allowed(true, &cgroup, me).expect_err("ran beside a live River Pilot daemon");
            assert!(
                format!("{refused:#}").contains("process 500 is a River Pilot daemon"),
                "{argv:?}: {refused:#}"
            );
            // Another user's daemon is not this user's manager's.
            let stranger = Me {
                pid: 100,
                uid: uid + 1,
            };
            assert!(allowed(true, &cgroup, stranger)?, "{argv:?}");
            fs_err::remove_dir_all(proc.join("500"))?;
        }
        assert!(allowed(true, &cgroup, me)?, "the stand-in daemons are gone");
        // A process of this user that cannot be looked into is no proof
        // that no live River Pilot runs: refused, naming it. (Root reads anything.)
        if !nix::unistd::geteuid().is_root() {
            process(600, 1, &["/opt/something"], None)?;
            fs_err::set_permissions(
                proc.join("600/cmdline"),
                std::os::unix::fs::PermissionsExt::from_mode(0o000),
            )?;
            let refused =
                allowed(true, &cgroup, me).expect_err("ran beside a process it could not read");
            assert!(
                format!("{refused:#}")
                    .contains("whether process 600 is a live River Pilot cannot be told"),
                "{refused:#}"
            );
            // Another user's process is not looked into.
            let stranger = Me {
                pid: 100,
                uid: uid + 1,
            };
            assert!(allowed(true, &cgroup, stranger)?);
            fs_err::remove_dir_all(proc.join("600"))?;
        }
        // Processes of this user whose executable it may not read, as the
        // user manager and its `(sd-pam)` are on every machine that has one:
        // judged by the command name the kernel gave them and their
        // arguments, and no live River Pilot.
        process_named(
            700,
            1,
            "systemd",
            &["/usr/lib/systemd/systemd", "--user"],
            Some(UNREADABLE),
        )?;
        process_named(701, 700, "(sd-pam)", &["(sd-pam)"], Some(UNREADABLE))?;
        assert!(
            allowed(true, &cgroup, me)?,
            "the user manager is no live River Pilot"
        );
        for (comm, argv) in [
            ("river-pilot-dae", vec!["river-pilot-daemon", "run"]),
            // The kernel cuts a name to `COMM_LEN` (15 bytes).
            ("river-pilot-dev", vec!["/x/river-pilot-dev-daemon", "run"]),
            // Named River Pilot by the kernel, whatever its arguments say.
            ("river-pilot-dae", vec!["something-else"]),
            // Run as a River Pilot daemon, whatever the kernel named it.
            ("worker", vec!["/x/river-pilot", "daemon", "run"]),
        ] {
            process_named(702, 1, comm, &argv, Some(UNREADABLE))?;
            let refused =
                allowed(true, &cgroup, me).expect_err("ran beside a live River Pilot daemon");
            assert!(
                format!("{refused:#}").contains("process 702 is a River Pilot daemon"),
                "{comm} {argv:?}: {refused:#}"
            );
            fs_err::remove_dir_all(proc.join("702"))?;
        }
        // Neither its executable nor its arguments readable: refused.
        if !nix::unistd::geteuid().is_root() {
            process_named(
                703,
                1,
                "river-pilot-daemon",
                &["river-pilot-daemon", "run"],
                Some(UNREADABLE),
            )?;
            fs_err::set_permissions(
                proc.join("703/cmdline"),
                std::os::unix::fs::PermissionsExt::from_mode(0o000),
            )?;
            let refused =
                allowed(true, &cgroup, me).expect_err("ran beside a process it could not read");
            assert!(
                format!("{refused:#}")
                    .contains("whether process 703 is a live River Pilot cannot be told"),
                "{refused:#}"
            );
            fs_err::remove_dir_all(proc.join("703"))?;
        }
        let refused = real_manager_tests_allowed(
            asked(true),
            &cgroup,
            &root.path().join("no-proc"),
            me,
            read_exe,
        )
        .expect_err("ran where processes could not be read");
        assert!(
            format!("{refused:#}").contains("cannot be told"),
            "{refused:#}"
        );
        fs_err::remove_file(runtime.join("systemd/private"))?;
        assert!(!allowed(true, &cgroup, me)?);
        Ok(())
    }

    /// A memory-limited slice for one test, removed when dropped; `None`,
    /// with the reason printed, without a user manager to run scopes under.
    #[cfg(target_os = "linux")]
    struct TestSlice(Isolation);

    #[cfg(target_os = "linux")]
    impl TestSlice {
        /// Only where this machine's user manager is asked for
        /// (`Manager::for_real_manager_tests`): `None`, saying why,
        /// everywhere else.
        fn new() -> Result<Option<Self>> {
            let Some(manager) = Manager::for_real_manager_tests()? else {
                return Ok(None);
            };
            let slice = format!("riverpilottest{}.slice", uuid::Uuid::new_v4().simple());
            Ok(Some(Self(Isolation::setup(
                manager, &slice, "infinity", "64M",
            )?)))
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for TestSlice {
        fn drop(&mut self) {
            if let Err(error) = self.0.remove() {
                eprintln!("removing the test slice: {error:#}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn oom_score_adj(pid: &str) -> Result<i32> {
        let text = fs_err::read_to_string(format!("/proc/{pid}/oom_score_adj"))?;
        Ok(text.trim().parse()?)
    }

    /// What `unit` holds and how systemd sees it, for a failure message.
    #[cfg(target_os = "linux")]
    async fn scope_report(manager: &Manager, unit: &str) -> String {
        let cgroup = manager
            .systemctl(["show", "-p", "ControlGroup", "--value", unit])
            .await
            .unwrap_or_default();
        let procs = fs_err::read_to_string(
            Path::new("/sys/fs/cgroup")
                .join(cgroup.trim().trim_start_matches('/'))
                .join("cgroup.procs"),
        )
        .unwrap_or_default();
        let processes: Vec<String> = procs
            .split_whitespace()
            .map(|pid| {
                let args = fs_err::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                format!(
                    "{pid}: {}",
                    String::from_utf8_lossy(&args).replace('\0', " ")
                )
            })
            .collect();
        let shown = manager
            .systemctl(["show", unit])
            .await
            .unwrap_or_else(|error| format!("{error:#}"));
        let shown: Vec<&str> = shown
            .lines()
            .filter(|line| {
                [
                    "ActiveState=",
                    "SubState=",
                    "Result=",
                    "ControlGroup=",
                    "OOMPolicy=",
                ]
                .iter()
                .any(|key| line.starts_with(key))
            })
            .collect();
        format!(
            "{}\nprocesses in {}:\n{}\nrecord: {:?}",
            shown.join("\n"),
            cgroup.trim(),
            processes.join("\n"),
            record_path(unit)
                .ok()
                .and_then(|path| fs_err::read_to_string(path).ok())
        )
    }

    /// The race `oom_killed` must not lose: the command's last process exits
    /// right after an OOM kill, and systemd removes the scope without an
    /// `oom-kill` result, as it does when it handles the scope going empty
    /// before the kill. `OOMPolicy=continue` makes systemd keep no such
    /// result every time, and the check waits until the scope is gone.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_oom_kill_is_reported_after_systemd_removed_its_scope_without_a_result() -> Result<()>
    {
        let Some(slice) = TestSlice::new()? else {
            return Ok(());
        };
        let isolation = &slice.0;
        for (command, killed) in [
            ("echo started; head -c 1G /dev/zero | tail; exit 0", true),
            ("echo started", false),
        ] {
            let (mut launcher, unit) = isolation
                .command_with("sh".as_ref(), &["OOMPolicy=continue"])
                .await?;
            let status = launcher.args(["-c", command]).status().await?;
            // The OOM killer may take the shell as well as `tail`.
            assert!(killed || status.success(), "the shell exits 0: {command}");
            let deadline = Instant::now() + Duration::from_secs(10);
            let result = loop {
                let shown = isolation
                    .manager
                    .systemctl([
                        "show",
                        "-p",
                        "ActiveState",
                        "-p",
                        "Result",
                        "-p",
                        "ControlGroup",
                        unit.as_str(),
                    ])
                    .await?;
                let scope = Scope::parse(&shown)?;
                if matches!(scope.state, "inactive" | "failed") {
                    break scope.result.to_owned();
                }
                assert!(
                    Instant::now() < deadline,
                    "{unit} was never removed:\n{}",
                    scope_report(&isolation.manager, &unit).await
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            assert_ne!(result, "oom-kill", "systemd kept no OOM result for {unit}");
            assert_eq!(isolation.oom_killed(&unit).await?, killed, "{command}");
            assert!(
                !record_path(&unit)?.exists(),
                "the watcher's record is removed once read"
            );
        }
        Ok(())
    }

    /// The race CI lost: a second OOM kill, or systemd's stop on the first,
    /// takes the watcher before it leaves, so it records nothing; the scope
    /// empties at once, and systemd, told of the kill late, ends it without
    /// an `oom-kill` result, and removes it. Here the watcher is killed
    /// before the command runs out of memory, `OOMPolicy=continue` keeps
    /// systemd from recording a result, and the check waits until the scope
    /// is gone: only the command's slice is left to count the kill. Without
    /// a kill it counts none, so a killed watcher alone says nothing.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_oom_kill_is_reported_after_it_took_the_watcher_before_it_left() -> Result<()> {
        let Some(slice) = TestSlice::new()? else {
            return Ok(());
        };
        let isolation = &slice.0;
        let dir = tempfile::tempdir()?;
        for (index, (command, killed)) in [
            ("head -c 1G /dev/zero | tail", true),
            ("echo started", false),
        ]
        .into_iter()
        .enumerate()
        {
            let gate = dir.path().join(format!("gate{index}"));
            let (mut launcher, unit) = isolation
                .command_with("sh".as_ref(), &["OOMPolicy=continue"])
                .await?;
            let script = format!(
                "while [ ! -e '{}' ]; do sleep 0.02; done; {command}; exit 0",
                gate.display()
            );
            let mut child = launcher.args(["-c", &script]).spawn()?;
            // The watcher leads a session of its own.
            let deadline = Instant::now() + Duration::from_secs(10);
            let watcher = loop {
                let cgroup = isolation
                    .manager
                    .systemctl(["show", "-p", "ControlGroup", "--value", unit.as_str()])
                    .await?;
                let procs = std::fs::read_to_string(
                    Path::new("/sys/fs/cgroup")
                        .join(cgroup.trim().trim_start_matches('/'))
                        .join("cgroup.procs"),
                )
                .unwrap_or_default();
                let found = procs.split_whitespace().find(|pid| {
                    let leads = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                        .ok()
                        .and_then(|stat| {
                            let fields = stat
                                .rsplit_once(')')?
                                .1
                                .split_whitespace()
                                .nth(3)?
                                .to_owned();
                            Some(fields == **pid)
                        })
                        .unwrap_or(false);
                    leads
                        && std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|args| {
                            String::from_utf8_lossy(&args).contains("river-pilot-tool-watch")
                        })
                });
                if let Some(found) = found {
                    break found.parse::<i32>()?;
                }
                assert!(
                    Instant::now() < deadline,
                    "no watcher in {unit}:\n{}",
                    scope_report(&isolation.manager, &unit).await
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(watcher),
                nix::sys::signal::Signal::SIGKILL,
            )?;
            fs_err::write(&gate, "")?;
            let status = child.wait().await?;
            // The OOM killer may take the shell as well as `tail`.
            assert!(killed || status.success(), "the shell exits 0: {command}");
            let result = loop {
                let shown = isolation
                    .manager
                    .systemctl([
                        "show",
                        "-p",
                        "ActiveState",
                        "-p",
                        "Result",
                        "-p",
                        "ControlGroup",
                        unit.as_str(),
                    ])
                    .await?;
                let scope = Scope::parse(&shown)?;
                if matches!(scope.state, "inactive" | "failed") {
                    break scope.result.to_owned();
                }
                assert!(
                    Instant::now() < deadline,
                    "{unit} was never removed:\n{}",
                    scope_report(&isolation.manager, &unit).await
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            assert_ne!(result, "oom-kill", "systemd kept no OOM result for {unit}");
            assert!(
                !record_path(&unit)?.exists(),
                "the killed watcher recorded nothing for {unit}"
            );
            assert_eq!(isolation.oom_killed(&unit).await?, killed, "{command}");
        }
        Ok(())
    }

    /// No record outlives its use: a command without an OOM kill leaves
    /// none, and one with a kill whose leftover process kept the scope
    /// running past `oom_killed` has its late record removed once the scope
    /// is gone. The leftover process waits for a file until the test has
    /// checked `oom_killed` answered while the scope still ran; it runs with
    /// the watcher's `oom_score_adj`, so the OOM killer leaves it be while a
    /// process of the command is left to take.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn no_oom_record_outlives_its_use() -> Result<()> {
        let Some(slice) = TestSlice::new()? else {
            return Ok(());
        };
        let isolation = &slice.0;
        let base = oom_score_adj("self")?;
        let dir = tempfile::tempdir()?;
        let state = |unit: &str| {
            let unit = unit.to_owned();
            async move {
                Ok::<_, anyhow::Error>(
                    isolation
                        .manager
                        .systemctl(["show", "-p", "ActiveState", "--value", unit.as_str()])
                        .await?
                        .trim()
                        .to_owned(),
                )
            }
        };
        for (name, command, killed) in [
            ("quiet", "", false),
            ("killed", "head -c 1G /dev/zero | tail; ", true),
        ] {
            let gate = dir.path().join(name);
            let ready = dir.path().join(format!("{name}.ready"));
            let (mut launcher, unit) = isolation
                .command_with("sh".as_ref(), &["OOMPolicy=continue"])
                .await?;
            // The waiting process lowers its score before the command goes on.
            let script = format!(
                "(echo {base} > /proc/self/oom_score_adj; : > '{ready}'; while [ ! -e '{gate}' ]; do sleep 0.05; done) >/dev/null 2>&1 & while [ ! -e '{ready}' ]; do sleep 0.01; done; {command}exit 0",
                ready = ready.display(),
                gate = gate.display()
            );
            let status = launcher.args(["-c", &script]).status().await?;
            assert!(killed || status.success(), "{script}");
            assert_eq!(isolation.oom_killed(&unit).await?, killed, "{script}");
            assert_eq!(
                state(&unit).await?,
                "active",
                "the waiting process keeps the scope running past oom_killed:\n{}",
                scope_report(&isolation.manager, &unit).await
            );
            fs_err::write(&gate, "")?;
            let deadline = Instant::now() + Duration::from_secs(20);
            while state(&unit).await? == "active" || record_path(&unit)?.exists() {
                assert!(
                    Instant::now() < deadline,
                    "{unit} was never removed, or its record outlived it:\n{}",
                    scope_report(&isolation.manager, &unit).await
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        Ok(())
    }

    /// The command runs 100 above its watcher's `oom_score_adj`, and the
    /// watcher keeps this process's, so in an OOM kill the kernel takes a
    /// process of the command before the watcher.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_oom_killer_takes_the_command_before_its_watcher() -> Result<()> {
        let Some(slice) = TestSlice::new()? else {
            return Ok(());
        };
        let isolation = &slice.0;
        let base = oom_score_adj("self")?;
        let dir = tempfile::tempdir()?;
        let gate = dir.path().join("gate");
        let (mut launcher, unit) = isolation.command("sh".as_ref()).await?;
        let script = format!(
            "cat /proc/self/oom_score_adj; (while [ ! -e '{}' ]; do sleep 0.05; done) >/dev/null 2>&1 &",
            gate.display()
        );
        let output = launcher.args(["-c", &script]).output().await?;
        assert!(output.status.success(), "{script}");
        let command: i32 = String::from_utf8_lossy(&output.stdout).trim().parse()?;
        assert_eq!(
            command,
            (base + 100).min(1000),
            "the command's oom_score_adj"
        );
        let cgroup = isolation
            .manager
            .systemctl(["show", "-p", "ControlGroup", "--value", unit.as_str()])
            .await?;
        let procs = fs_err::read_to_string(
            Path::new("/sys/fs/cgroup")
                .join(cgroup.trim().trim_start_matches('/'))
                .join("cgroup.procs"),
        )?;
        let watcher = procs.split_whitespace().find(|pid| {
            fs_err::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|args| String::from_utf8_lossy(&args).contains("river-pilot-tool-watch"))
        });
        let Some(watcher) = watcher else {
            panic!(
                "no watcher in {unit}:\n{}",
                scope_report(&isolation.manager, &unit).await
            );
        };
        assert_eq!(oom_score_adj(watcher)?, base, "the watcher's oom_score_adj");
        fs_err::write(&gate, "")?;
        Ok(())
    }

    /// The executor kills the command's process group as soon as the
    /// command exits. A watcher still in that group then, as it is until
    /// `setsid` has run, dies with it, and the scope of a command that left
    /// a server behind outlives its daemon. So no process but the command
    /// may share the command's group by the time the command starts: the
    /// command, a shell whose pid is its group (`process_group(0)`), finds
    /// every other process of its scope in a group of its own.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_watcher_has_left_the_commands_group_before_the_command_starts() -> Result<()> {
        let Some(slice) = TestSlice::new()? else {
            return Ok(());
        };
        let isolation = &slice.0;
        let script = r#"read -r line < /proc/self/cgroup
shared=
while read -r pid; do
  [ "$pid" = "$$" ] && continue
  read -r _ _ _ _ group _ < "/proc/$pid/stat" 2>/dev/null || continue
  [ "$group" = "$$" ] && shared="$shared $pid"
done < "/sys/fs/cgroup${line#0::}/cgroup.procs"
echo "shared:$shared""#;
        for _ in 0..10 {
            let (mut launcher, _unit) = isolation.command("sh".as_ref()).await?;
            launcher.process_group(0);
            let output = launcher.args(["-c", script]).output().await?;
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{said}");
            assert_eq!(
                said.trim(),
                "shared:",
                "processes in the command's group when it starts"
            );
        }
        Ok(())
    }

    /// The command reaches its shell as written: `systemd-run` that expands
    /// `$$` and `${NAME}` in what it runs is told not to.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_command_reaches_its_shell_verbatim() -> Result<()> {
        let Some(slice) = TestSlice::new()? else {
            return Ok(());
        };
        let (mut launcher, _unit) = slice.0.command("sh".as_ref()).await?;
        let output = launcher
            .env("RIVER_PILOT_PROBE", "expanded")
            .args(["-c", r#"printf '%s ${RIVER_PILOT_PROBE}' "$$""#])
            .output()
            .await?;
        let text = String::from_utf8_lossy(&output.stdout);
        let (pid, rest) = text.split_once(' ').context("printf printed two words")?;
        assert!(pid.parse::<u32>().is_ok(), "$$ reached the shell: {text}");
        assert_eq!(
            rest, "${RIVER_PILOT_PROBE}",
            "${{RIVER_PILOT_PROBE}} reached the shell: {text}"
        );
        Ok(())
    }

    #[test]
    fn scopes_bind_to_the_user_unit_this_process_runs_in() {
        assert_eq!(
            owner_unit(
                "0::/user.slice/user-2000.slice/user@2000.service/app.slice/river-pilot-daemon.service\n"
            )
            .as_deref(),
            Some("river-pilot-daemon.service")
        );
        assert_eq!(
            owner_unit("0::/user.slice/user-2000.slice/user@2000.service/river-pilot.slice/river-pilot-tools.slice/river-pilot-tool-1.scope\n").as_deref(),
            Some("river-pilot-tool-1.scope")
        );
        assert_eq!(
            owner_unit("0::/user.slice/user-2000.slice/session-3.scope\n"),
            None
        );
        assert_eq!(owner_unit("0::/system.slice/docker-1.scope\n"), None);
        assert_eq!(owner_unit("0::/\n"), None);
    }
}
