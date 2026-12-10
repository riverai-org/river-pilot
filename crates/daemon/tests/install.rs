#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Result, ensure};
use river_pilot_core::config::Config;
use river_pilot_daemon::install::{
    Guard, INSTALL_STEPS, PROBE_DEADLINE, command, download_snapshot, install, install_named,
    probe_move_support, published_build, restore_uploaded, seed, snapshot_on_host, upload_snapshot,
};
use river_pilot_daemon::ssh::{
    Direction, IDLE, Progress, Target, is_rsync_error, parse_progress, rsync, tailscale_check_url,
};
use river_pilot_daemon::steps::{Steps, TestClock};
use river_pilot_harness::fixture::executable;

fn platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-aarch64",
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("linux", "riscv64") => "linux-riscv64",
        other => panic!("no river-pilot-daemon platform for {other:?}"),
    }
}

/// A stand-in for ssh: the destination is a directory that serves as the
/// remote HOME, `head` optionally truncates what reaches the remote command.
fn fake_ssh(root: &Path, name: &str, head: Option<usize>) -> Result<PathBuf> {
    let path = root.join(name);
    let pipe = head.map_or(String::new(), |bytes| format!("head -c {bytes} | "));
    executable(
        &path,
        format!(
            r#"#!/bin/sh
{settings}for arg; do destination=$command; command=$arg; done
printf '%s\n' "$@" >> "$destination/argv"
{seal}
mkdir -p "$XDG_RUNTIME_DIR" "$RIVER_PILOT_TEST_USER_RUNTIME_DIR"
if [ -f "$destination/env" ]; then . "$destination/env"; fi
{refuse}{pipe}sh -c "$command"
"#,
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            seal = seal(root, "\"$destination\"")?,
            refuse = river_pilot_harness::fixture::refuse_unsealed(root),
        ),
    )?;
    Ok(path)
}

/// Where a test machine's sessions record each call to a service manager
/// (`river_pilot_harness::fixture::service_manager_stand_ins`).
fn service_manager_calls(root: &Path) -> PathBuf {
    root.join("service-manager-calls")
}

/// Shell that makes a session on the test machine under `root`, whose
/// remote home is `home` (shell text), its own: its HOME and runtime
/// directories, no session bus, and stand-ins for the service managers
/// ahead of this machine's own, so nothing it runs reaches this machine's
/// daemon or user manager. It marks the session as a test's, its home the
/// test machine's `root` (`river_pilot_harness::isolation::TEST_HOME`): a daemon
/// it starts then reaches no user manager but those stand-ins.
fn seal(root: &Path, home: &str) -> Result<String> {
    let bin = root.join("service-managers");
    if !bin.exists() {
        river_pilot_harness::fixture::service_manager_stand_ins(
            &bin,
            &service_manager_calls(root),
        )?;
    }
    Ok(format!(
        r#"unset XDG_DATA_HOME XDG_STATE_HOME XDG_CONFIG_HOME DBUS_SESSION_BUS_ADDRESS
{profile}
export HOME={home} XDG_RUNTIME_DIR={home}/run RIVER_PILOT_TEST_USER_RUNTIME_DIR={home}/user-runtime {test_home}='{root}' PATH='{bin}':"$PATH""#,
        profile = river_pilot_harness::fixture::unset_profile_shell(),
        test_home = river_pilot_harness::isolation::TEST_HOME,
        root = root.display(),
        bin = bin.display()
    ))
}

/// The app's daemon binaries, this build's alone: a link to the daemon
/// cargo built, which the installer reads through, rather than a copy of it
/// per test. A debug daemon is about 180 MB, and the tests run at once, each
/// already writing what it uploads, on a disk the hosted runner has little
/// of to spare.
fn binaries(root: &Path) -> Result<PathBuf> {
    let directory = root.join("binaries");
    fs_err::create_dir_all(directory.join(platform()))?;
    fs_err::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_river-pilot-daemon"),
        directory.join(platform()).join("river-pilot-daemon"),
    )?;
    Ok(directory)
}

fn target(program: PathBuf, home: &Path) -> Target {
    Target {
        name: "box".into(),
        program,
        destination: home.to_string_lossy().into_owned(),
        forward_agent: false,
        ssh_options: Vec::new(),
        iroh_proxy: None,
    }
}

/// Stops whatever the install started, even when an assertion fails first.
struct Cleanup(Target);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let target = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(command(&target, "stop", &|_| {}))
        })
        .join();
    }
}

/// Steps that print nowhere and open no browser.
fn quiet() -> Steps {
    Steps::plain(INSTALL_STEPS, Box::new(std::io::sink()), None)
}

/// A writer whose output a test reads back.
#[derive(Clone, Default)]
struct Capture(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock()).into_owned()
    }
}

fn test_config() -> Config {
    Config::default()
}

/// The CLI's guard as `--force-protocol` sets it: the tests read no
/// published desktop's level with `gh`.
const FORCED: Guard = Guard::Published { force: true };

/// The remote reports a riscv64 Linux host, and the only build is its
/// `linux-riscv64` one. The file is this machine's daemon, so the fake remote
/// can run it; what the test checks is that install picks that build, and
/// fails cleanly with a clear message when `linux-riscv64` is absent.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn install_picks_the_linux_riscv64_build_for_a_riscv64_host() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let fakebin = root.path().join("fakebin");
    fs_err::create_dir_all(&fakebin)?;
    executable(
        &fakebin.join("uname"),
        "#!/bin/sh\ncase \"$1\" in -s) echo Linux;; -m) echo riscv64;; *) command -p uname \"$@\";; esac\n",
    )?;
    fs_err::write(
        home.join("env"),
        format!("PATH=\"{}:$PATH\"\nexport PATH\n", fakebin.display()),
    )?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());

    // Without a `linux-riscv64` binary (as in releases shipping only x86_64/aarch64),
    // install fails cleanly once with the remote platform and available builds.
    let without_riscv = root.path().join("binaries-without-riscv64");
    fs_err::create_dir_all(without_riscv.join("linux-x86_64"))?;
    fs_err::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_river-pilot-daemon"),
        without_riscv
            .join("linux-x86_64")
            .join("river-pilot-daemon"),
    )?;
    let error = install(&target, &without_riscv, &test_config(), FORCED, &quiet())
        .await
        .expect_err("riscv64 host without linux-riscv64 binary should fail clearly");
    let message = format!("{error:#}");
    assert!(
        message
            .contains("runs Linux-riscv64; River Pilot ships river-pilot-daemon for linux-x86_64"),
        "{message}"
    );
    assert_eq!(
        fs_err::read_to_string(home.join("argv"))?
            .matches("BatchMode=yes\n")
            .count(),
        1,
        "unsupported riscv64 host must fail in a single probe attempt without retrying"
    );
    assert!(
        !home.join(".local/share/river-pilot").exists(),
        "unsupported riscv64 host must not create remote daemon state"
    );

    let binaries = root.path().join("binaries");
    fs_err::create_dir_all(binaries.join("linux-riscv64"))?;
    fs_err::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_river-pilot-daemon"),
        binaries.join("linux-riscv64").join("river-pilot-daemon"),
    )?;

    let installed = install(&target, &binaries, &test_config(), FORCED, &quiet()).await?;
    assert_eq!(installed.platform, "linux-riscv64");
    assert!(installed.uploaded > 0, "{installed:?}");
    assert_eq!(installed.status["running"], true, "{installed:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn install_uploads_once_and_a_second_run_transfers_nothing() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let binaries = binaries(root.path())?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let config = test_config();

    let first = install(&target, &binaries, &config, FORCED, &quiet()).await?;
    assert_eq!(first.platform, platform());
    assert!(first.uploaded > 0, "{first:?}");
    assert!(first.config_written, "{first:?}");
    assert_eq!(first.status["running"], true, "{first:?}");
    assert_eq!(first.status["host"], first.host_id, "{first:?}");
    let data = home.join(".local/share/river-pilot");
    assert_eq!(
        fs_err::read_to_string(data.join("remote-control-host-id"))?,
        first.host_id
    );
    assert!(
        !data.join("daemon-token").exists(),
        "no relay token is minted"
    );
    assert_eq!(
        fs_err::read_link(data.join("daemon/current"))?,
        data.join("daemon").join(&first.hash)
    );
    assert_eq!(
        fs_err::read_to_string(home.join(".config/river-pilot/config.toml"))?,
        seed(&config)?
    );
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs_err::metadata(home.join(".config/river-pilot/config.toml"))?
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "seeded remote config.toml must be owner-only"
        );
    }
    let pid = first.status["pid"].clone();

    let config_path = home.join(".config/river-pilot/config.toml");
    let edited = format!(
        "# keys set on the host\n{}",
        fs_err::read_to_string(&config_path)?
    );
    fs_err::write(&config_path, &edited)?;
    let mut upgraded = test_config();
    upgraded.default_model = "another-model".to_owned();
    let second = install(&target, &binaries, &upgraded, FORCED, &quiet()).await?;
    assert_eq!(second.uploaded, 0, "{second:?}");
    assert!(!second.config_written, "{second:?}");
    assert_eq!(
        fs_err::read_to_string(&config_path)?,
        edited,
        "a reinstall overwrote settings made on the host"
    );
    assert_eq!(second.host_id, first.host_id);
    assert_eq!(second.status["pid"], pid, "the daemon kept running");

    let status = command(&target, "status", &|_| {}).await?;
    assert_eq!(status["running"], true, "{status}");
    assert_eq!(status["pid"], pid);
    let stopped = command(&target, "stop", &|_| {}).await?;
    assert_eq!(stopped["running"], false, "{stopped}");
    let status = command(&target, "status", &|_| {}).await?;
    assert_eq!(status["running"], false, "{status}");
    assert!(!data.join("daemon.sock").exists());

    let argv = fs_err::read_to_string(home.join("argv"))?;
    assert!(argv.contains("BatchMode=yes\n"), "{argv}");
    assert!(
        argv.contains(&format!("--\n{}\n", home.display())),
        "ssh must pass -- before destination: {argv}"
    );
    Ok(())
}

/// A published desktop's install names its build beside the daemon on the
/// host, and the daemon goes by it (its label, and its requests'
/// `User-Agent`); any other install names none, and the daemon goes by its
/// hash. This test process runs no published build.
#[tokio::test(flavor = "multi_thread")]
async fn a_published_install_names_its_build_beside_the_daemon() -> Result<()> {
    assert!(published_build(FORCED).is_none(), "no build is named here");
    assert!(published_build(Guard::ThisDesktop { published: true }).is_none());
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let binaries = binaries(root.path())?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let build = river_pilot_installer::BuildId::parse("261127-8d8b83e8")?;

    let installed = install_named(
        &target,
        &binaries,
        &test_config(),
        FORCED,
        &quiet(),
        &Default::default(),
        Some(&build),
        Some(1_795_780_000),
    )
    .await?;
    let build_dir = home
        .join(".local/share/river-pilot/daemon")
        .join(&installed.hash);
    assert_eq!(
        fs_err::read_to_string(build_dir.join("build-id"))?,
        "261127-8d8b83e8\n"
    );
    assert_eq!(
        fs_err::read_to_string(build_dir.join("build-timestamp"))?,
        "1795780000\n"
    );
    let status = command(&target, "status", &|_| {}).await?;
    assert_eq!(status["build"], "daemon 261127-8d8b83e8", "{status}");
    command(&target, "stop", &|_| {}).await?;

    // Another host, installed by a build that names none.
    let other = root.path().join("other-home");
    fs_err::create_dir_all(&other)?;
    let target = crate::target(fake_ssh(root.path(), "other-ssh", None)?, &other);
    let _cleanup = Cleanup(target.clone());
    let installed = install(&target, &binaries, &test_config(), FORCED, &quiet()).await?;
    let unnamed_dir = other
        .join(".local/share/river-pilot/daemon")
        .join(&installed.hash);
    assert!(
        !unnamed_dir.join("build-id").exists(),
        "a build that names none writes none"
    );
    assert!(
        !unnamed_dir.join("build-timestamp").exists(),
        "a build that names none writes no timestamp"
    );
    let status = command(&target, "status", &|_| {}).await?;
    assert_eq!(status["build"], status["version"], "{status}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_upload_leaves_nothing_in_place() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let binaries = binaries(root.path())?;
    let truncating = target(fake_ssh(root.path(), "truncating-ssh", Some(4096))?, &home);
    let config = test_config();
    let error = install(&truncating, &binaries, &config, FORCED, &quiet())
        .await
        .expect_err("a truncated upload fails");
    assert!(
        format!("{error:#}").contains("upload truncated"),
        "{error:#}"
    );
    let daemon = home.join(".local/share/river-pilot/daemon");
    let leftovers: Vec<_> = walk(&daemon)?;
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let installed = install(&target, &binaries, &config, FORCED, &quiet()).await?;
    assert_eq!(
        installed.uploaded,
        fs_err::metadata(binaries.join(platform()).join("river-pilot-daemon"))?.len()
    );
    assert_eq!(installed.status["running"], true);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn install_honors_the_daemons_configured_data_and_config_directories() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let data = home.join("srv-river-pilot");
    let config_dir = home.join("etc-river-pilot");
    fs_err::write(
        home.join("env"),
        format!(
            "export RIVER_PILOT_DATA_DIR='{}' RIVER_PILOT_CONFIG_DIR='{}'\n",
            data.display(),
            config_dir.display()
        ),
    )?;
    let binaries = binaries(root.path())?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let installed = install(&target, &binaries, &test_config(), FORCED, &quiet()).await?;
    assert_eq!(installed.status["running"], true, "{installed:?}");
    assert!(
        data.join("daemon")
            .join(&installed.hash)
            .join("river-pilot-daemon")
            .is_file(),
        "the binary was not uploaded under RIVER_PILOT_DATA_DIR"
    );
    assert!(!home.join(".local/share/river-pilot/daemon").exists());
    assert_eq!(
        fs_err::read_to_string(config_dir.join("config.toml"))?,
        seed(&test_config())?,
        "the config was not seeded where the daemon reads it"
    );
    assert!(!home.join(".config/river-pilot/config.toml").exists());
    assert!(installed.config_written);
    Ok(())
}

fn walk(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let entries = match fs_err::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(files),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walk(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

/// What the stand-in ssh for rsync does to the first connections that
/// carry an rsync server.
#[derive(Clone, Copy)]
enum Fault {
    None,
    /// The first `times` connections drop after `after` bytes of input:
    /// the server is killed and both directions close, as a lost ssh
    /// connection closes them.
    Drop {
        times: usize,
        after: usize,
    },
    /// Every connection prints a line on stderr, then is quiet for
    /// `seconds` before the server starts.
    Banner {
        seconds: u64,
    },
}

/// A stand-in for ssh to `testhost` whose remote HOME is `home`. It takes
/// its command the way ssh does, as every word after the destination, so
/// rsync can run its server through it, and applies `fault`.
fn rsync_ssh(root: &Path, home: &Path, fault: Fault) -> Result<PathBuf> {
    let fault = match fault {
        Fault::None => String::new(),
        Fault::Drop { times, after } => {
            let relay = root.join("relay");
            fs_err::write(&relay, RELAY)?;
            format!(
                r#"limit=0; if [ "$n" -lt {times} ]; then limit={after}; fi
    exec perl '{relay}' "$limit" "$*""#,
                relay = relay.display(),
            )
        }
        Fault::Banner { seconds } => format!(
            "printf '%s\\n' '# Tailscale SSH requires an additional check.' '# To authenticate, visit: https://login.tailscale.com/a/rsync123' >&2; sleep {seconds}"
        ),
    };
    let path = root.join("rsync-ssh");
    executable(
        &path,
        format!(
            r#"#!/bin/sh
{settings}while [ $# -gt 0 ]; do case "$1" in testhost) shift; break;; esac; shift; done
{seal}
mkdir -p "$XDG_RUNTIME_DIR" "$RIVER_PILOT_TEST_USER_RUNTIME_DIR"
{refuse}case "$*" in
  *'rsync --server'*)
    n=$(cat "$HOME/connections" 2>/dev/null || echo 0)
    echo $((n + 1)) > "$HOME/connections"
    {fault}
    ;;
esac
exec sh -c "$*"
"#,
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            seal = seal(root, &format!("'{}'", home.display()))?,
            refuse = river_pilot_harness::fixture::refuse_unsealed(root),
        ),
    )?;
    Ok(path)
}

/// Runs the server command `$ARGV[1]` and relays both directions between
/// it and this ssh stand-in's stdin and stdout. After `$ARGV[0]` bytes of
/// input (0 for no limit) it kills the server and exits 255, closing both
/// directions at once.
const RELAY: &str = r#"use strict;
use IPC::Open2;
$SIG{PIPE} = 'IGNORE';
my ($limit, $command) = @ARGV;
my $pid = open2(my $from, my $to, 'sh', '-c', "exec $command");
my $received = 0;
my $dropped = 0;
my $watch = '';
vec($watch, fileno(STDIN), 1) = 1;
vec($watch, fileno($from), 1) = 1;
while (1) {
    select(my $ready = $watch, undef, undef, undef);
    if (vec($ready, fileno($from), 1)) {
        my $count = sysread($from, my $bytes, 65536);
        last unless $count;
        syswrite(STDOUT, $bytes);
    }
    if (vec($ready, fileno(STDIN), 1)) {
        my $want = 65536;
        $want = $limit - $received if $limit && $limit - $received < $want;
        my $count = sysread(STDIN, my $bytes, $want);
        if (!$count) { close($to); vec($watch, fileno(STDIN), 1) = 0; next; }
        syswrite($to, $bytes);
        $received += $count;
        if ($limit && $received >= $limit) { $dropped = 1; last; }
    }
}
if ($dropped) { kill 'KILL', $pid; exit 255; }
waitpid($pid, 0);
exit($? >> 8);
"#;

fn rsync_target(program: PathBuf) -> Target {
    Target {
        name: "box".into(),
        program,
        destination: "testhost".into(),
        forward_agent: false,
        ssh_options: Vec::new(),
        iroh_proxy: None,
    }
}

fn payload(bytes: u32) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    (0..bytes)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 56) as u8
        })
        .collect()
}

#[tokio::test]
async fn rsync_resumes_a_partial_copy_and_skips_a_finished_one() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("home");
    fs_err::create_dir_all(home.join("up"))?;
    let file = root.path().join("payload.bin");
    let bytes = payload(3_000_000);
    fs_err::write(&file, &bytes)?;
    fs_err::write(home.join("up").join("payload.bin"), &bytes[..1_000_000])?;
    let target = rsync_target(rsync_ssh(root.path(), &home, Fault::None)?);
    let remote = format!("{}/up/payload.bin", home.display());
    let reached = std::sync::atomic::AtomicU64::new(0);
    let report = |progress| {
        if let Progress::Uploading { sent, total } = progress {
            assert_eq!(total, bytes.len() as u64);
            reached.fetch_max(sent, std::sync::atomic::Ordering::SeqCst);
        }
    };
    rsync(
        &target,
        Direction::Upload,
        &file,
        &remote,
        bytes.len() as u64,
        IDLE,
        &report,
    )
    .await?;
    assert_eq!(fs_err::read(home.join("up").join("payload.bin"))?, bytes);
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        bytes.len() as u64,
        "progress reaches the total"
    );

    let back = root.path().join("back.bin");
    rsync(
        &target,
        Direction::Download,
        &back,
        &remote,
        bytes.len() as u64,
        IDLE,
        &|_| {},
    )
    .await?;
    assert_eq!(fs_err::read(&back)?, bytes);

    rsync(
        &target,
        Direction::Upload,
        &file,
        &remote,
        bytes.len() as u64,
        IDLE,
        &|_| {},
    )
    .await?;
    assert_eq!(fs_err::read(home.join("up").join("payload.bin"))?, bytes);
    Ok(())
}

#[tokio::test]
async fn rsync_resumes_after_the_connection_drops() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("home");
    fs_err::create_dir_all(home.join("up"))?;
    let file = root.path().join("payload.bin");
    let bytes = payload(4_000_000);
    fs_err::write(&file, &bytes)?;
    let target = rsync_target(rsync_ssh(
        root.path(),
        &home,
        Fault::Drop {
            times: 2,
            after: 1_500_000,
        },
    )?);
    let drops = std::sync::atomic::AtomicUsize::new(0);
    let report = |progress| {
        if matches!(progress, Progress::Disconnected(_)) {
            drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    };
    rsync(
        &target,
        Direction::Upload,
        &file,
        &format!("{}/up/payload.bin", home.display()),
        bytes.len() as u64,
        IDLE,
        &report,
    )
    .await?;
    assert_eq!(fs_err::read(home.join("up").join("payload.bin"))?, bytes);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 2);
    Ok(())
}

/// openrsync logs its I/O timeout and then waits on ssh forever. A stand-in
/// rsync on `PATH` does exactly that on its first run and succeeds on its
/// second, so the copy is cut by the hang rule once and then resumes. It runs
/// in its own process because it changes `PATH`.
#[tokio::test]
async fn an_rsync_that_reports_an_error_and_hangs_is_killed_and_resumed() -> Result<()> {
    const NAME: &str = "an_rsync_that_reports_an_error_and_hangs_is_killed_and_resumed";
    let Some(root) = std::env::var_os("RIVER_PILOT_TEST_HANGING_RSYNC").map(PathBuf::from) else {
        let root = tempfile::Builder::new().tempdir_in("/tmp")?;
        let bin = root.path().join("bin");
        fs_err::create_dir_all(&bin)?;
        executable(
            &bin.join("rsync"),
            format!(
                r#"#!/bin/sh
n=$(cat '{root}/attempts' 2>/dev/null || echo 0)
echo $((n + 1)) > '{root}/attempts'
if [ "$n" -eq 0 ]; then echo 'rsync(4242): error: poll: timeout' >&2; exec sleep 600; fi
"#,
                root = root.path().display()
            ),
        )?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([NAME, "--exact", "--nocapture"])
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH")?),
            )
            .env("RIVER_PILOT_TEST_HANGING_RSYNC", root.path())
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        ensure!(
            output.status.success() && stdout.contains("1 passed"),
            "{NAME} failed in its own process:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    };
    let file = root.join("payload.bin");
    fs_err::write(&file, b"payload")?;
    let reasons = parking_lot::Mutex::new(Vec::new());
    rsync(
        &rsync_target(PathBuf::from("/bin/false")),
        Direction::Upload,
        &file,
        "/tmp/river-pilot-never-written/payload.bin",
        7,
        std::time::Duration::from_secs(2),
        &|progress| {
            if let Progress::Disconnected(reason) = progress {
                reasons.lock().push(reason);
            }
        },
    )
    .await?;
    let reasons = reasons.into_inner();
    assert!(
        matches!(reasons.as_slice(), [reason] if reason.contains("reported an error and then hung") && reason.contains("poll: timeout")),
        "one cut, by the hang rule: {reasons:#?}"
    );
    assert_eq!(fs_err::read_to_string(root.join("attempts"))?.trim(), "2");
    Ok(())
}

#[tokio::test]
async fn ssh_chatter_before_a_quiet_phase_does_not_cut_a_transfer() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("home");
    fs_err::create_dir_all(home.join("up"))?;
    let file = root.path().join("payload.bin");
    let bytes = payload(1_000_000);
    fs_err::write(&file, &bytes)?;
    let target = rsync_target(rsync_ssh(root.path(), &home, Fault::Banner { seconds: 3 })?);
    let drops = std::sync::atomic::AtomicUsize::new(0);
    let messages = parking_lot::Mutex::new(Vec::new());
    let report = |progress| match progress {
        Progress::Disconnected(_) => {
            drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Progress::Message(line) => messages.lock().push(line),
        _ => {}
    };
    rsync(
        &target,
        Direction::Upload,
        &file,
        &format!("{}/up/payload.bin", home.display()),
        bytes.len() as u64,
        std::time::Duration::from_secs(4),
        &report,
    )
    .await?;
    assert_eq!(fs_err::read(home.join("up").join("payload.bin"))?, bytes);
    assert_eq!(
        drops.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a quiet phase after harmless stderr is not a hang"
    );
    assert!(
        messages
            .lock()
            .iter()
            .any(|line| tailscale_check_url(line).is_some()),
        "ssh's login check reaches the caller: {:?}",
        messages.lock()
    );
    Ok(())
}

#[test]
fn only_rsync_error_diagnostics_count_as_errors() {
    assert!(is_rsync_error("rsync(69960): error: poll: timeout"));
    assert!(is_rsync_error(
        "rsync error: timeout in data send/receive (code 30) at io.c(201)"
    ));
    assert!(!is_rsync_error("rsync(69960): warning: something"));
    assert!(!is_rsync_error("Welcome to testhost"));
    assert!(!is_rsync_error("rsync(): error: x"));
    assert!(!is_rsync_error(""));
}

#[tokio::test]
async fn rsync_refuses_a_remote_path_the_shell_would_reinterpret() {
    let target = rsync_target(PathBuf::from("ssh"));
    for remote in ["relative/path", "/has space/x", "/$HOME/x", "/a;rm -rf b"] {
        let refused = rsync(
            &target,
            Direction::Upload,
            Path::new("/x"),
            remote,
            1,
            IDLE,
            &|_| {},
        )
        .await;
        assert!(refused.is_err(), "{remote}");
    }
}

#[test]
fn rsync_progress_lines_parse_from_rsync_3_and_openrsync() {
    // rsync 3.0-3.4
    assert_eq!(
        parse_progress("    425,984,000  31%  101.53MB/s    0:00:09  "),
        Some(425_984_000)
    );
    assert_eq!(
        parse_progress("1,360,000,000 100%   79.09MB/s    0:00:17 (xfr#1, to-chk=0/1)"),
        Some(1_360_000_000)
    );
    // openrsync (no commas)
    assert_eq!(
        parse_progress("       10289152  21%    4.88MB/s   00:00:07"),
        Some(10_289_152)
    );
    // rsync 3.5+ (upstream #459 adds a trailing `B` unit suffix)
    assert_eq!(
        parse_progress("         32,768B   1%       0B/s    0:00:00  "),
        Some(32_768)
    );
    assert_eq!(
        parse_progress("      3,000,000B 100%    495MB/s    0:00:00 (xfr#1, to-chk=0/1)"),
        Some(3_000_000)
    );
    assert_eq!(
        parse_progress("              0B   0%       0B/s    0:00:00  "),
        Some(0)
    );
    assert_eq!(
        parse_progress("       10289152B  21%   4.88MB/s   00:00:07"),
        Some(10_289_152)
    );
    // Non-progress and malformed lines must stay None
    assert_eq!(parse_progress("river-pilot-20261031T000000Z.tar.zst"), None);
    assert_eq!(parse_progress("sent 1,024 bytes  received 35 bytes"), None);
    assert_eq!(parse_progress(""), None);
    assert_eq!(
        parse_progress("      3,000,000BB 100%   495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("      3,000,000b 100%    495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("      3,000,000KB 100%   495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("         3.00MB 100%     495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("              B 100%     495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("             ,B 100%     495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("        ,3,000B 100%     495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("         3,000,B 100%    495MB/s   0:00:00"),
        None
    );
    assert_eq!(
        parse_progress("     +3,000,000B 100%    495MB/s   0:00:00"),
        None
    );
    assert_eq!(parse_progress("      3,000,000B"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_round_trips_through_rsync_and_a_restore_retry_is_a_no_op() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let binaries = binaries(root.path())?;
    let target = rsync_target(rsync_ssh(root.path(), &home, Fault::None)?);
    let _cleanup = Cleanup(target.clone());
    install(&target, &binaries, &test_config(), FORCED, &quiet()).await?;

    let mac = root.path().join("mac");
    let mut store = river_pilot_core::store::Store::open(&mac)?;
    store.create(
        &uuid::Uuid::new_v4().to_string(),
        "Moved",
        river_pilot_core::model::Workspace {
            cwd: "/work".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    drop(store);
    fs_err::create_dir_all(mac.join("snapshots"))?;
    let archive = mac.join("snapshots").join("river-pilot-test.tar.zst");
    let move_id = uuid::Uuid::new_v4().to_string();
    river_pilot_core::snapshot::write_from_root(
        &mac,
        &mac.join("config.toml"),
        "test",
        "/Users/someone",
        &move_id,
        &archive,
        &mut |_| {},
    )?;

    let host = probe_move_support(&target, PROBE_DEADLINE, &|_| {}).await?;
    assert_eq!(
        Path::new(&host.data),
        fs_err::canonicalize(home.join(".local/share/river-pilot"))?
    );
    upload_snapshot(&target, &host, &archive, &|_| {}).await?;
    let status = restore_uploaded(&target, "river-pilot-test.tar.zst", &move_id, &|_| {}).await?;
    assert_eq!(status["running"], true, "{status}");
    assert_eq!(status["threads"]["total"], 1, "{status}");
    let pid = status["pid"].clone();
    let again = restore_uploaded(&target, "river-pilot-test.tar.zst", &move_id, &|_| {}).await?;
    assert_eq!(again["running"], true, "{again}");
    assert_eq!(
        again["pid"], pid,
        "a retry leaves the restored store running"
    );

    let refused = ssh_output(
        &target,
        &format!(
            "d=\"$HOME/.local/share/river-pilot\"; \"$d/daemon/current/river-pilot-daemon\" snapshot --move-id x --expect-move-id {move_id} \"$d/snapshots/legacy.tar.zst\""
        ),
    )
    .await?;
    assert!(
        !refused.status.success(),
        "a desktop that expects branch pushes is refused"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("no longer pushes branches"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    let data = home.join(".local/share/river-pilot");
    assert!(!data.join("moved-to").exists());
    assert!(!data.join("snapshots").join("legacy.tar.zst").exists());

    let back = river_pilot_core::migrate::MovedTo {
        host: "mac".into(),
        at: "2026-10-31T00:00:00Z".into(),
        snapshot: String::new(),
        id: uuid::Uuid::new_v4().to_string(),
    };
    let reported = parking_lot::Mutex::new(Vec::new());
    let snapshot = snapshot_on_host(&target, &back, &move_id, "back-test.tar.zst", &|line| {
        reported.lock().push(line.to_owned());
    })
    .await?;
    assert_eq!(snapshot.threads, 1);
    assert!(
        reported.lock().iter().any(|line| line.contains("snapshot")),
        "the host's progress reaches the caller: {:?}",
        reported.lock()
    );
    let to = root.path().join("back").join("back-test.tar.zst");
    download_snapshot(&target, &host, &snapshot, &to, &|_| {}).await?;
    assert_eq!(river_pilot_core::snapshot::inspect(&to)?.move_id, back.id);

    let reinstalled = install(&target, &binaries, &test_config(), FORCED, &quiet()).await?;
    assert_eq!(
        reinstalled.status["movedTo"]["host"], "mac",
        "an install on a host whose store moved back succeeds and says the daemon idles: {reinstalled:?}"
    );
    let started = command(&target, "start", &|_| {}).await?;
    assert_eq!(started["movedTo"]["host"], "mac", "{started}");
    Ok(())
}

#[tokio::test]
async fn a_data_directory_rsync_cannot_reach_fails_the_probe() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    for directory in ["my river-pilot", "river-pilot "] {
        fs_err::write(
            home.join("env"),
            format!(
                "export RIVER_PILOT_DATA_DIR='{}'\n",
                home.join(directory).display()
            ),
        )?;
        let error = probe_move_support(&target, PROBE_DEADLINE, &|_| {})
            .await
            .err()
            .unwrap_or_else(|| panic!("{directory:?} fails the probe"));
        assert!(
            format!("{error:#}").contains(&format!("{directory}/snapshots\"")),
            "the error names the exact directory: {error:#}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_ssh_program_rsync_cannot_run_fails_the_probe() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let spaced = root.path().join("my tools");
    fs_err::create_dir_all(&spaced)?;
    let target = target(fake_ssh(&spaced, "fake-ssh", None)?, &home);
    let error = probe_move_support(&target, PROBE_DEADLINE, &|_| {})
        .await
        .err()
        .expect("an ssh path with a space fails the probe");
    assert!(format!("{error:#}").contains("my tools"), "{error:#}");
    assert!(
        !home.join(".local/share/river-pilot/snapshots").exists(),
        "the probe fails before it reaches the host"
    );
    Ok(())
}

/// A stand-in for ssh that prints Tailscale SSH's check and then waits, as
/// the real one does until someone opens the URL.
fn tailscale_check_ssh(root: &Path) -> Result<PathBuf> {
    let path = root.join("check-ssh");
    executable(
        &path,
        format!(
            "#!/bin/sh\n{}printf '%s\\n' '# Tailscale SSH requires an additional check.' '# To authenticate, visit:' '#' '#     https://login.tailscale.com/a/abc123' >&2\nexec sleep 600\n",
            river_pilot_harness::fixture::SSH_SETTINGS
        ),
    )?;
    Ok(path)
}

#[tokio::test]
async fn a_pending_tailscale_check_is_shown_and_the_probe_gives_up_naming_it() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let target = target(tailscale_check_ssh(root.path())?, root.path());
    let shown = parking_lot::Mutex::new(None);
    let started = std::time::Instant::now();
    let error = probe_move_support(&target, std::time::Duration::from_secs(2), &|line| {
        if let Some(url) = tailscale_check_url(line) {
            shown
                .lock()
                .get_or_insert((url.to_owned(), started.elapsed()));
        }
    })
    .await
    .err()
    .expect("a check nobody completes fails the probe");
    let (url, at) = shown.lock().clone().unwrap_or_else(|| {
        panic!("the check's URL reaches the caller; the probe failed with: {error:#}")
    });
    assert_eq!(url, "https://login.tailscale.com/a/abc123");
    assert!(
        at < std::time::Duration::from_secs(2),
        "shown while waiting: {at:?}"
    );
    let message = format!("{error:#}");
    assert!(
        message.contains("within 2s") && message.contains(&url),
        "the error names the deadline and the check: {message}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the deadline holds: {:?}",
        started.elapsed()
    );
    Ok(())
}

#[test]
fn tailscale_check_urls_are_found_only_on_tailscale_login() {
    assert_eq!(
        tailscale_check_url("#     https://login.tailscale.com/a/abc123"),
        Some("https://login.tailscale.com/a/abc123")
    );
    assert_eq!(
        tailscale_check_url("# To authenticate, visit: https://login.tailscale.com/a/x"),
        Some("https://login.tailscale.com/a/x")
    );
    assert_eq!(
        tailscale_check_url("see https://example.com/login.tailscale.com"),
        None
    );
    assert_eq!(
        tailscale_check_url("https://login.tailscale.com.evil.example/a"),
        None
    );
    assert_eq!(
        tailscale_check_url("# Tailscale SSH requires an additional check."),
        None
    );
}

/// A stand-in for ssh in front of `fake_ssh`: the first connection prints
/// Tailscale SSH's check, waits, and gives up the way ssh does; the second
/// prints the same check and goes through once it is approved a second
/// later; later connections go straight through.
fn approved_check_ssh(root: &Path, fake: &Path) -> Result<PathBuf> {
    let path = root.join("approved-check-ssh");
    executable(
        &path,
        format!(
            r#"#!/bin/sh
{settings}n=$(cat '{root}/connections' 2>/dev/null || echo 0)
echo $((n + 1)) > '{root}/connections'
if [ "$n" -lt 2 ]; then
  printf '%s\n' '# Tailscale SSH requires an additional check.' '# To authenticate, visit:' '#' '#     https://login.tailscale.com/a/abc123' >&2
fi
if [ "$n" -eq 0 ]; then sleep 2; echo 'Connection to 100.64.0.1 port 22 timed out' >&2; exit 255; fi
if [ "$n" -eq 1 ]; then sleep 1; fi
exec '{fake}' "$@"
"#,
            settings = river_pilot_harness::fixture::SSH_SETTINGS,
            root = root.display(),
            fake = fake.display(),
        ),
    )?;
    Ok(path)
}

/// A stand-in for `open` that records each URL it is given.
fn fake_opener(root: &Path) -> Result<PathBuf> {
    let path = root.join("fake-open");
    executable(
        &path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}/opened'\n",
            root.display()
        ),
    )?;
    Ok(path)
}

#[tokio::test(flavor = "multi_thread")]
async fn install_waits_through_a_tailscale_check_and_connects_again_after_ssh_gives_up()
-> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let binaries = binaries(root.path())?;
    let fake = fake_ssh(root.path(), "fake-ssh", None)?;
    let target = target(approved_check_ssh(root.path(), &fake)?, &home);
    let _cleanup = Cleanup(target.clone());
    let capture = Capture::default();
    // A step that goes 10 s without a line says it is still waiting, so on
    // the system's clock how many lines there are depends on how long the
    // steps take here: starting the daemon under heavy CPU load can exceed
    // 10 s and write a line more than this test counts. On a clock that
    // stands still, the lines are those the install writes, at any load.
    let steps = Steps::plain_on(
        INSTALL_STEPS,
        Box::new(capture.clone()),
        Some(fake_opener(root.path())?),
        TestClock::default(),
    );

    let installed = install(&target, &binaries, &test_config(), FORCED, &steps).await?;
    assert_eq!(installed.status["running"], true, "{installed:?}");
    let url = "https://login.tailscale.com/a/abc123";
    let output = capture.text();
    let notes: Vec<_> = output.lines().filter(|line| line.contains(url)).collect();
    assert_eq!(
        notes,
        [format!(
            "[1/3] box asks for a Tailscale SSH check; opened {url} in your browser"
        )],
        "the URL is shown once, though ssh printed it twice:\n{output}"
    );
    assert!(
        output.contains("✓ [1/3] box runs ") && output.contains("✓ [3/3] river-pilot-daemon "),
        "every step finishes:\n{output}"
    );
    assert!(
        output.lines().count() <= 3 * 2 + 1 + 9,
        "a start and an end per step, the check, and a line per tenth of the upload at most:\n{output}"
    );
    let opened = wait_for_file(&root.path().join("opened")).await?;
    assert_eq!(
        opened,
        format!("{url}\n"),
        "the browser opens the check once"
    );
    assert!(
        fs_err::read_to_string(root.path().join("connections"))?
            .trim()
            .parse::<u32>()?
            >= 4,
        "the probe connected again after ssh gave up on the check"
    );
    Ok(())
}

async fn wait_for_file(path: &Path) -> Result<String> {
    for _ in 0..50 {
        if let Ok(text) = fs_err::read_to_string(path) {
            return Ok(text);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    anyhow::bail!("{} never appeared", path.display())
}

/// A stand-in for `systemctl --user` with the installer's
/// `river-pilot-daemon.service` unit: `start` runs `current/river-pilot-daemon run`
/// under a restart loop, as `Restart=always` does, and `stop` ends both.
fn fake_systemctl(root: &Path) -> Result<PathBuf> {
    let bin = root.join("systemd-bin");
    fs_err::create_dir_all(&bin)?;
    let path = bin.join("systemctl");
    executable(
        &path,
        r#"#!/bin/sh
exe="$HOME/.local/share/river-pilot/daemon/current/river-pilot-daemon"
[ "$1" = --user ] || exit 1
shift
echo "$*" >> "$HOME/systemctl.log"
case "$1" in
  show) echo "{ path=$exe ; argv[]=$exe run ; ignore_errors=no ; start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }";;
  start)
    if [ -f "$HOME/unit.pid" ] && kill -0 "$(cat "$HOME/unit.pid")" 2>/dev/null; then exit 0; fi
    nohup sh -c 'while :; do "$1" run >> "$HOME/unit.log" 2>&1; sleep 0.2; done' unit "$exe" >/dev/null 2>&1 &
    echo $! > "$HOME/unit.pid";;
  stop)
    if [ -f "$HOME/fail-stop" ]; then echo "Failed to stop river-pilot-daemon.service: Access denied" >&2; exit 1; fi
    [ -f "$HOME/unit.pid" ] || exit 0
    loop=$(cat "$HOME/unit.pid"); rm -f "$HOME/unit.pid"
    child=$(pgrep -P "$loop" || true)
    kill "$loop" 2>/dev/null || true
    if [ -n "$child" ]; then kill $child 2>/dev/null || true; fi
    while [ -n "$child" ] && kill -0 $child 2>/dev/null; do sleep 0.1; done;;
esac
"#,
    )?;
    Ok(bin)
}

/// Daemon builds whose hash differs from `binaries(root)`'s.
fn other_binaries(root: &Path) -> Result<PathBuf> {
    let directory = root.join("other-binaries");
    fs_err::create_dir_all(directory.join(platform()))?;
    let mut bytes = fs_err::read(env!("CARGO_BIN_EXE_river-pilot-daemon"))?;
    bytes.extend_from_slice(b"another build");
    let path = directory.join(platform()).join("river-pilot-daemon");
    executable(&path, bytes)?;
    Ok(directory)
}

#[tokio::test(flavor = "multi_thread")]
async fn install_restarts_the_systemd_unit_instead_of_starting_a_daemon_beside_it() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    fs_err::write(
        home.join("env"),
        format!(
            "export PATH='{}':\"$PATH\"\n",
            fake_systemctl(root.path())?.display()
        ),
    )?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let pidfile = home.join(".local/state/river-pilot/daemon.pid");

    let first = install(
        &target,
        &binaries(root.path())?,
        &test_config(),
        FORCED,
        &quiet(),
    )
    .await?;
    assert_eq!(
        first.status["version"],
        format!("daemon {}", first.hash),
        "{first:?}"
    );
    assert!(home.join("unit.pid").is_file(), "the unit runs the daemon");
    assert!(!pidfile.exists(), "no restart loop beside the unit");

    let second = install(
        &target,
        &other_binaries(root.path())?,
        &test_config(),
        FORCED,
        &quiet(),
    )
    .await?;
    assert_ne!(second.hash, first.hash);
    assert_eq!(
        second.status["version"],
        format!("daemon {}", second.hash),
        "the unit's daemon was replaced by the new build: {second:?}"
    );
    assert_ne!(second.status["pid"], first.status["pid"]);
    assert!(!pidfile.exists(), "no restart loop beside the unit");
    let log = fs_err::read_to_string(home.join("systemctl.log"))?;
    assert!(
        log.lines().any(|line| line.starts_with("stop "))
            && log
                .lines()
                .filter(|line| line.starts_with("start "))
                .count()
                >= 2,
        "{log}"
    );

    let status = command(&target, "status", &|_| {}).await?;
    assert_eq!(status["pid"], second.status["pid"], "{status}");
    fs_err::write(home.join("fail-stop"), "")?;
    let error = command(&target, "stop", &|_| {})
        .await
        .expect_err("a unit that fails to stop fails `river-pilot daemon stop`");
    assert!(format!("{error:#}").contains("Access denied"), "{error:#}");
    fs_err::remove_file(home.join("fail-stop"))?;
    let stopped = command(&target, "stop", &|_| {}).await?;
    assert_eq!(stopped["running"], false, "{stopped}");
    assert!(
        !home.join("unit.pid").exists(),
        "`river-pilot daemon stop` stops the unit, so Restart=always cannot undo it"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_a_runtime_dir_finds_the_daemon_from_every_script() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    // The session sets no runtime directory, so the daemon and every script
    // fall back to the one systemd makes for the user: on this test machine
    // its own (`seal`), never /run/user/<uid>, where this machine's daemon
    // may listen.
    fs_err::write(home.join("env"), "unset XDG_RUNTIME_DIR\n")?;
    let user_runtime = home.join("user-runtime");
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let installed = install(
        &target,
        &binaries(root.path())?,
        &test_config(),
        FORCED,
        &quiet(),
    )
    .await?;
    let status = command(&target, "status", &|_| {}).await?;
    assert_eq!(status["pid"], installed.status["pid"], "{status}");
    let output = ssh_output(
        &target,
        &river_pilot_daemon::install::daemon_script("status"),
    )
    .await?;
    let plain: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        plain["pid"], installed.status["pid"],
        "the script `river-pilot attach` runs, which sets no runtime dir, reaches the same daemon: {plain}"
    );
    // A test session is no dev build, whatever the machine running the
    // tests is (`river_pilot_harness::fixture::unset_profile_shell`).
    let folder = river_pilot_core::config::folder(false);
    assert!(
        user_runtime.join(format!("{folder}-daemon.sock")).exists(),
        "the daemon listens in the user's runtime directory"
    );
    // The scripts' unit probe and the daemon's tool slice both looked for
    // the user manager in that directory too.
    let asked = fs_err::read_to_string(service_manager_calls(root.path()))?;
    assert!(asked.contains("|--user show "), "{asked}");
    // Only Linux runs tool commands in a slice of the user manager.
    #[cfg(target_os = "linux")]
    assert!(
        asked.contains("|--user set-property --runtime river-pilot-tools.slice "),
        "{asked}"
    );
    for line in asked.lines() {
        assert!(
            line.starts_with(&format!("systemctl|{}|", user_runtime.display())),
            "a service manager was asked about another runtime directory than the user's: {line}"
        );
    }
    Ok(())
}

/// The machine running these tests, as a developer's or a VM's is, in
/// `machine`, outside the test machine: a session bus and a runtime
/// directory that reach its own user manager and daemon, a profile and
/// directories of its own (`river_pilot_harness::fixture::PROFILE_VARIABLES`,
/// under `machine/state`), a dev build, and its own service managers on
/// PATH, which record each call they get in `machine/calls`. A test session
/// must reach none of it.
fn polluted_ssh(machine: &Path, ssh: &Path) -> Result<PathBuf> {
    let machine_bin = machine.join("bin");
    fs_err::create_dir_all(&machine_bin)?;
    for program in river_pilot_harness::fixture::SERVICE_MANAGERS {
        executable(
            &machine_bin.join(program),
            format!(
                "#!/bin/sh\nprintf '%s|%s\\n' '{program}' \"$*\" >> '{}'\nexit 1\n",
                machine.join("calls").display()
            ),
        )?;
    }
    let uid = rustix::process::getuid().as_raw();
    let state = machine.join("state");
    let profile: String = river_pilot_harness::fixture::PROFILE_VARIABLES
        .iter()
        .map(|name| match *name {
            "RIVER_PILOT_DEV" => " RIVER_PILOT_DEV=1".to_owned(),
            "RIVER_PILOT_HUB_COMMAND" => {
                format!(
                    " RIVER_PILOT_HUB_COMMAND='[\"{}\"]'",
                    state.join("hub").display()
                )
            }
            name => format!(" {name}='{}'", state.join(name).display()),
        })
        .collect();
    let path = machine.join("polluted-ssh");
    executable(
        &path,
        format!(
            "#!/bin/sh\nexport DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus XDG_RUNTIME_DIR=/run/user/{uid}{profile} PATH='{}':\"$PATH\"\nexec '{}' \"$@\"\n",
            machine_bin.display(),
            ssh.display()
        ),
    )?;
    Ok(path)
}

/// The guard on every test above: a session on the test machine, and the
/// daemon and scripts it runs, reach nothing of the machine running the
/// tests, its session bus, runtime directory and service managers included,
/// and a session left pointing at any of it refuses to run.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_session_reaches_nothing_of_the_machine_running_the_tests() -> Result<()> {
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let machine = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let ssh = polluted_ssh(machine.path(), &fake_ssh(root.path(), "fake-ssh", None)?)?;
    let target = target(ssh.clone(), &home);

    // What a session sees.
    let seen = std::process::Command::new(&ssh)
        .arg(&home)
        .arg(format!(
            "printf '%s\\n' \"HOME=$HOME\" \"XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR\" \"RIVER_PILOT_TEST_USER_RUNTIME_DIR=$RIVER_PILOT_TEST_USER_RUNTIME_DIR\" \"DBUS=${{DBUS_SESSION_BUS_ADDRESS-unset}}\" \"systemctl=$(command -v systemctl)\"{}",
            river_pilot_harness::fixture::PROFILE_VARIABLES
                .iter()
                .map(|name| format!(" \"{name}=${{{name}-unset}}\""))
                .collect::<String>()
        ))
        .output()?;
    let seen = String::from_utf8_lossy(&seen.stdout).into_owned();
    let inside = |name: &str| {
        seen.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
            .is_some_and(|value| Path::new(value).starts_with(root.path()))
    };
    assert!(
        seen.lines().any(|line| line == "DBUS=unset"),
        "the session keeps the machine's session bus:\n{seen}"
    );
    for name in river_pilot_harness::fixture::PROFILE_VARIABLES {
        assert!(
            seen.lines().any(|line| line == format!("{name}=unset")),
            "the session keeps the machine's {name}:\n{seen}"
        );
    }
    for name in [
        "HOME",
        "XDG_RUNTIME_DIR",
        "RIVER_PILOT_TEST_USER_RUNTIME_DIR",
        "systemctl",
    ] {
        assert!(
            inside(name),
            "the session's {name} is the machine's:\n{seen}"
        );
    }

    // What the daemon it installs, and the scripts that drive it, reach.
    let _cleanup = Cleanup(target.clone());
    install(
        &target,
        &binaries(root.path())?,
        &test_config(),
        FORCED,
        &quiet(),
    )
    .await?;
    command(&target, "status", &|_| {}).await?;
    command(&target, "stop", &|_| {}).await?;
    let reached = fs_err::read_to_string(machine.path().join("calls")).unwrap_or_default();
    assert!(
        reached.is_empty(),
        "the test machine reached this machine's service managers:\n{reached}"
    );
    assert!(
        !machine.path().join("state").exists(),
        "the test machine's daemon wrote to this machine's profile or directories"
    );
    let asked = fs_err::read_to_string(service_manager_calls(root.path()))?;
    assert!(
        asked.lines().any(|line| line.starts_with("systemctl|")),
        "the stand-ins answered the session's service-manager calls: {asked}"
    );

    // A session left pointing at the machine refuses to run.
    for leak in [
        "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/0/bus".to_owned(),
        format!("export HOME='{}'", machine.path().display()),
        "export XDG_RUNTIME_DIR=/run/user/0".to_owned(),
        format!("export RIVER_PILOT_HOME='{}'", machine.path().display()),
        format!(
            "export RIVER_PILOT_TEST_USER_RUNTIME_DIR='{}'",
            machine.path().display()
        ),
        format!(
            "export PATH='{}':\"$PATH\"",
            machine.path().join("bin").display()
        ),
    ] {
        fs_err::write(home.join("env"), format!("{leak}\n"))?;
        let refused = std::process::Command::new(&ssh)
            .arg(&home)
            .arg("echo ran")
            .output()?;
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(refused.status.code(), Some(97), "{leak}: {stderr}");
        assert!(stderr.contains("refusing to run"), "{leak}: {stderr}");
        assert!(refused.stdout.is_empty(), "{leak}: the command ran");
    }
    // The cleanup's stop runs in a sealed session again.
    fs_err::remove_file(home.join("env"))?;
    Ok(())
}

/// What Settings → Hosts runs through this machine's daemon
/// (`river_pilot_daemon::host_install::Installer`) for a host reached as `target`,
/// with the daemon builds `chosen` names, and the step views it shows.
fn settings_installer(
    target: &Target,
    chosen: &Arc<parking_lot::Mutex<PathBuf>>,
) -> (
    river_pilot_daemon::host_install::Installer,
    river_pilot_core::host_install::Show,
    Arc<parking_lot::Mutex<Vec<serde_json::Value>>>,
) {
    let (target, chosen) = (target.clone(), chosen.clone());
    let installer = river_pilot_daemon::host_install::Installer::with(
        move |host| {
            ensure!(host == "box", "Settings asked for {host}");
            Ok(target.clone())
        },
        move || Ok(chosen.lock().clone()),
    );
    let shown = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let show: river_pilot_core::host_install::Show = {
        let shown = shown.clone();
        Arc::new(move |steps| shown.lock().push(steps))
    };
    (installer, show, shown)
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_checks_a_host_then_installs_with_the_steps_the_cli_prints() -> Result<()> {
    use river_pilot_core::host_install::Installer as _;
    use river_pilot_daemon::install::install_labels;
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let built = binaries(root.path())?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let chosen = Arc::new(parking_lot::Mutex::new(built.clone()));
    let (installer, show, shown) = settings_installer(&target, &chosen);
    let labels = install_labels("box");
    let states = |view: &serde_json::Value| -> Vec<(String, String)> {
        view.as_array()
            .into_iter()
            .flatten()
            .map(|step| {
                (
                    step["label"].as_str().unwrap_or_default().to_owned(),
                    step["state"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    };

    let found = installer.check("box", show.clone()).await?;
    assert_eq!(found["riverPilot"], "missing", "{found}");
    assert_eq!(found["platform"], platform(), "{found}");
    assert_eq!(found["installed"], serde_json::Value::Null, "{found}");
    let checked = shown.lock().last().cloned().unwrap_or_default();
    assert_eq!(
        states(&checked),
        [(labels[0].clone(), "done".to_owned())],
        "the check is the install's first step: {checked}"
    );
    assert!(
        checked[0]["summary"]
            .as_str()
            .is_some_and(|summary| summary.ends_with(" is new there")),
        "{checked}"
    );
    assert!(
        !home.join(".local/share/river-pilot").exists(),
        "a check changes nothing on the host"
    );

    shown.lock().clear();
    let installed = installer
        .install("box", test_config(), show.clone(), Default::default())
        .await?;
    assert_eq!(installed["status"]["running"], true, "{installed}");
    let views = shown.lock().clone();
    assert_eq!(
        states(&views[0]),
        [
            (labels[0].clone(), "running".to_owned()),
            (labels[1].clone(), "pending".to_owned()),
            (labels[2].clone(), "pending".to_owned()),
        ],
        "every step is listed from the start"
    );
    assert_eq!(
        states(views.last().unwrap_or(&serde_json::Value::Null)),
        labels
            .iter()
            .map(|label| (label.clone(), "done".to_owned()))
            .collect::<Vec<_>>(),
        "{views:#?}"
    );
    assert!(
        views.iter().any(|view| view[1]["state"] == "running"
            && view[1]["size"].as_u64().is_some_and(|size| size > 0)),
        "the upload shows its bytes: {views:#?}"
    );
    assert!(
        views.len() <= 3 * 4 + 101,
        "a transfer changes the view once per percent at most: {} views",
        views.len()
    );

    // The CLI prints the same steps for the same install.
    let capture = Capture::default();
    let steps = Steps::plain_on(
        INSTALL_STEPS,
        Box::new(capture.clone()),
        None,
        TestClock::default(),
    );
    install(&target, &built, &test_config(), FORCED, &steps).await?;
    let printed = capture.text();
    for (at, label) in labels.iter().enumerate() {
        assert!(
            printed.contains(&format!("[{}/{INSTALL_STEPS}] {label}\n", at + 1)),
            "{printed}"
        );
    }

    let found = installer.check("box", show.clone()).await?;
    assert_eq!(found["riverPilot"], "current", "{found}");
    assert_eq!(found["installed"], installed["build"], "{found}");

    *chosen.lock() = other_binaries(root.path())?;
    let found = installer.check("box", show).await?;
    assert_eq!(found["riverPilot"], "old", "{found}");
    assert_eq!(found["installed"], installed["build"], "{found}");
    assert_ne!(found["build"], installed["build"], "{found}");
    Ok(())
}

#[tokio::test]
async fn settings_shows_why_a_host_it_cannot_reach_failed() -> Result<()> {
    use river_pilot_core::host_install::Installer as _;
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let unreachable = root.path().join("unreachable-ssh");
    executable(
        &unreachable,
        "#!/bin/sh\necho 'ssh: Could not resolve hostname box: Name or service not known' >&2\nexit 255\n",
    )?;
    let chosen = Arc::new(parking_lot::Mutex::new(binaries(root.path())?));
    let (installer, show, shown) = settings_installer(&target(unreachable, root.path()), &chosen);
    let error = installer
        .check("box", show)
        .await
        .expect_err("an unreachable host fails the check");
    assert_eq!(
        format!("{error:#}"),
        "a script on box failed (exit status: 255): ssh: Could not resolve hostname box: Name or service not known"
    );
    let failed = shown.lock().last().cloned().unwrap_or_default();
    assert_eq!(failed[0]["state"], "failed", "{failed}");
    assert_eq!(failed[0]["summary"], "Connecting to box failed", "{failed}");
    Ok(())
}

/// Settings installs with no `gh` to read the published desktop's level:
/// run again with a recording `gh` first on PATH, Settings' install goes
/// through without ever running it.
#[tokio::test(flavor = "multi_thread")]
async fn settings_installs_without_gh_and_never_runs_it() -> Result<()> {
    use river_pilot_core::host_install::Installer as _;
    if let Some(calls) = std::env::var_os("RIVER_PILOT_TEST_SIGNED_OUT_GH") {
        let calls = PathBuf::from(calls);

        let root = tempfile::Builder::new().tempdir_in("/tmp")?;
        let home = root.path().join("remote-home");
        fs_err::create_dir_all(&home)?;
        // The host is another machine: its sessions, and the daemon the
        // install starts there, which asks its own `gh` for its accounts,
        // run a silent `gh` of their own, never this machine's recorder.
        let stand_in = calls.with_file_name("bin");
        let remote_bin = root.path().join("remote-bin");
        fs_err::create_dir_all(&remote_bin)?;
        executable(&remote_bin.join("gh"), "#!/bin/sh\nexit 4\n")?;
        fs_err::write(
            home.join("env"),
            format!(
                "PATH='{}':$(printf '%s' \"$PATH\" | tr ':' '\\n' | grep -vxF '{}' | paste -sd: -); export PATH\n",
                remote_bin.display(),
                stand_in.display()
            ),
        )?;
        let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
        let _cleanup = Cleanup(target.clone());
        let chosen = Arc::new(parking_lot::Mutex::new(binaries(root.path())?));
        // A development build, which reads no published level either.
        let (installer, show, _) = settings_installer(&target, &chosen);
        let installed = installer
            .install("box", test_config(), show, Default::default())
            .await?;
        ensure!(installed["status"]["running"] == true, "{installed}");
        ensure!(
            !calls.exists(),
            "Settings ran gh: {}",
            fs_err::read_to_string(&calls)?
        );
        return Ok(());
    }
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let bin = root.path().join("bin");
    let calls = root.path().join("gh-calls");
    fs_err::create_dir_all(&bin)?;
    executable(
        &bin.join("gh"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf '%s\\n' 'To get started with GitHub CLI, please run:  gh auth login' >&2\nexit 4\n",
            calls.display()
        ),
    )?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "settings_installs_without_gh_and_never_runs_it",
            "--exact",
            "--nocapture",
        ])
        .env(
            "PATH",
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)))?,
        )
        .env("RIVER_PILOT_TEST_SIGNED_OUT_GH", &calls)
        .output()?;
    ensure!(
        output.status.success(),
        "the install with gh signed out failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "the run with gh signed out ran the test: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(())
}

/// A daemon stand-in whose `swap-check --level` prints `level`, that stops
/// when asked; installed as the host's `daemon/current`.
fn stand_in_daemon(home: &Path, level: &str) -> Result<PathBuf> {
    let directory = home.join(".local/share/river-pilot/daemon/1111111111111111");
    fs_err::create_dir_all(&directory)?;
    executable(
        &directory.join("river-pilot-daemon"),
        format!(
            "#!/bin/sh\ncase \"$1 ${{2:-}}\" in\n  'help swap-check') exit 0;;\n  'swap-check --level') echo '{level}';;\n  'status '*) echo '{{\"running\":false}}';;\nesac\nexit 0\n"
        ),
    )?;
    std::os::unix::fs::symlink(
        &directory,
        home.join(".local/share/river-pilot/daemon/current"),
    )?;
    Ok(directory)
}

/// A development build may not raise a host's link level from Settings:
/// the machines that link to it run the published app. A published
/// desktop may, and a development build may where it raises nothing.
#[tokio::test(flavor = "multi_thread")]
async fn settings_refuses_a_development_build_that_raises_a_hosts_link_level() -> Result<()> {
    use river_pilot_core::host_install::Installer as _;
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    let old = stand_in_daemon(&home, r#"{"linkLevel":1}"#)?;
    let current = home.join(".local/share/river-pilot/daemon/current");
    let chosen = Arc::new(parking_lot::Mutex::new(binaries(root.path())?));
    let (installer, show, shown) = settings_installer(&target, &chosen);

    let refused = installer
        .install("box", test_config(), show.clone(), Default::default())
        .await
        .expect_err("a development build may not raise the host's level");
    let message = format!("{refused:#}");
    assert!(
        message.ends_with(&format!(
            "this development build of River Pilot raises box's link level from 1 to {}, and machines running the published River Pilot would be cut off. Install it from a terminal with `river-pilot daemon install box`, which checks the published app",
            river_pilot_core::link::wire::LINK_LEVEL
        )),
        "{message}"
    );
    assert_eq!(fs_err::read_link(&current)?, old, "the host's daemon stays");
    let states: Vec<_> = shown
        .lock()
        .last()
        .cloned()
        .unwrap_or_default()
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| step["state"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(states, ["done", "done", "pending"], "nothing was started");

    // A published desktop's level is the published one.
    let (published, show, _) = settings_installer(&target, &chosen);
    let installed = published
        .published(true)
        .install("box", test_config(), show, Default::default())
        .await?;
    assert_eq!(installed["status"]["running"], true, "{installed}");

    // Now that the host needs this level, a development build of the same
    // level raises nothing.
    *chosen.lock() = other_binaries(root.path())?;
    let (development, show, _) = settings_installer(&target, &chosen);
    let reinstalled = development
        .install("box", test_config(), show, Default::default())
        .await?;
    assert_ne!(reinstalled["build"], installed["build"]);
    assert_eq!(reinstalled["status"]["running"], true, "{reinstalled}");
    Ok(())
}

/// A host daemon whose level cannot be read counts as level 0: it holds a
/// development build back from Settings, and never refuses the CLI.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_daemon_whose_level_cannot_be_read_counts_as_the_lowest() -> Result<()> {
    use river_pilot_core::host_install::Installer as _;
    let root = tempfile::Builder::new().tempdir_in("/tmp")?;
    let home = root.path().join("remote-home");
    fs_err::create_dir_all(&home)?;
    let target = target(fake_ssh(root.path(), "fake-ssh", None)?, &home);
    let _cleanup = Cleanup(target.clone());
    stand_in_daemon(&home, "not a level")?;
    let built = binaries(root.path())?;
    let chosen = Arc::new(parking_lot::Mutex::new(built.clone()));
    let (installer, show, _) = settings_installer(&target, &chosen);
    let refused = installer
        .install("box", test_config(), show, Default::default())
        .await
        .expect_err("a development build may not raise an unreadable level");
    assert!(
        format!("{refused:#}").contains(&format!(
            "raises box's link level from 0 to {}",
            river_pilot_core::link::wire::LINK_LEVEL
        )),
        "{refused:#}"
    );
    let installed = install(&target, &built, &test_config(), FORCED, &quiet()).await?;
    assert_eq!(installed.status["running"], true, "{installed:?}");
    Ok(())
}

/// Runs `script` on `target` (`river_pilot_daemon::ssh::ssh`), its stdin closed,
/// and collects what it writes as it exits.
async fn ssh_output(
    target: &river_pilot_daemon::ssh::Target,
    script: &str,
) -> Result<std::process::Output> {
    use tokio::io::AsyncReadExt;
    let mut child = river_pilot_daemon::ssh::ssh(target, script).await?;
    drop(child.take_stdin());
    let mut stdout = child.take_stdout().expect("ssh's stdout is piped");
    let mut stderr = child.take_stderr().expect("ssh's stderr is piped");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (read_out, read_err, status) = tokio::join!(
        stdout.read_to_end(&mut out),
        stderr.read_to_end(&mut err),
        child.wait()
    );
    read_out?;
    read_err?;
    Ok(std::process::Output {
        status: status?,
        stdout: out,
        stderr: err,
    })
}
