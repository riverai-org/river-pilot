#![cfg(unix)]
//! An ssh River Pilot runs against a real sshd, with a proxy and a shared master
//! as a user's ssh configuration may set them (`ProxyCommand`,
//! `ControlMaster`, `ControlPersist`): the proxy stays in the group of the
//! ssh that started it, and the master, detached into a session of its own,
//! carries its connection over that proxy. So an ssh's group is never
//! signalled (`Leftovers::Shared`), and rsync's ssh, whose group ends with
//! rsync, never makes a master.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::ssh::{Direction, Target};
use river_pilot_harness::environment::{Grouped, Leftovers};

/// The test's own bound on what it waits for, never a limit of the code.
const WAIT: Duration = Duration::from_secs(20);

/// A private sshd on 127.0.0.1, run by this test as its own user, with a
/// host key, a client key and an ssh configuration of its own in a folder
/// only this user can read. Ended when dropped, after every master that
/// reaches it.
struct Sshd {
    dir: tempfile::TempDir,
    port: u16,
    sshd: std::process::Child,
}

impl Sshd {
    fn start() -> Result<Self> {
        let sshd = ["/usr/sbin/sshd", "/usr/local/sbin/sshd"]
            .into_iter()
            .find(|path| Path::new(path).exists())
            .context("these tests run a private sshd: install OpenSSH's server")?;
        // In /tmp: a shared master's socket path must stay short.
        let dir = tempfile::Builder::new().tempdir_in("/tmp")?;
        let path = dir.path();
        for key in ["host_key", "client_key"] {
            let made = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", ""])
                .arg("-f")
                .arg(path.join(key))
                .status()?;
            ensure!(made.success(), "ssh-keygen made no {key}");
        }
        fs_err::copy(path.join("client_key.pub"), path.join("authorized_keys"))?;
        for _ in 0..5 {
            let port = std::net::TcpListener::bind("127.0.0.1:0")?
                .local_addr()?
                .port();
            fs_err::write(
                path.join("sshd_config"),
                format!(
                    "Port {port}\nListenAddress 127.0.0.1\nHostKey {dir}/host_key\nAuthorizedKeysFile {dir}/authorized_keys\nPidFile none\nUsePAM no\nStrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nLogLevel INFO\n",
                    dir = path.display()
                ),
            )?;
            let mut sshd = Command::new(sshd)
                .args(["-D", "-e", "-f"])
                .arg(path.join("sshd_config"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            let stderr = sshd.stderr.take().context("piped sshd stderr")?;
            let expected = format!("Server listening on 127.0.0.1 port {port}.");
            let (ready_tx, ready_rx) = mpsc::sync_channel(1);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                let mut listened = false;
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                    if line.contains(&expected) {
                        listened = true;
                        let _ = ready_tx.send(true);
                        break;
                    }
                    line.clear();
                }
                if !listened {
                    let _ = ready_tx.send(false);
                }
                let _ = std::io::copy(&mut reader, &mut std::io::sink());
            });
            match ready_rx.recv_timeout(WAIT) {
                Ok(true) => return Ok(Self { dir, port, sshd }),
                Ok(false) => {
                    // Port bind race with another process: reap and pick a fresh port.
                    let _ = sshd.kill();
                    let _ = sshd.wait();
                }
                Err(_) => {
                    let _ = sshd.kill();
                    let _ = sshd.wait();
                    anyhow::bail!("the private sshd never listened");
                }
            }
        }
        anyhow::bail!("the private sshd failed to bind a port after 5 attempts")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// An ssh configuration naming this sshd `probe`, reached through
    /// `proxy` (`%p` is this sshd's port), with `extra` lines.
    fn config(&self, name: &str, proxy: &str, extra: &str) -> Result<PathBuf> {
        let path = self.path(name);
        fs_err::write(
            &path,
            format!(
                "Host probe\n  HostName 127.0.0.1\n  Port {port}\n  IdentityFile {dir}/client_key\n  IdentitiesOnly yes\n  UserKnownHostsFile /dev/null\n  StrictHostKeyChecking no\n  BatchMode yes\n  LogLevel ERROR\n  ProxyCommand {proxy}\n  ControlPath {dir}/cm-%C\n{extra}",
                port = self.port,
                dir = self.dir.path().display(),
            ),
        )?;
        Ok(path)
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        // Every master this test made, asked to leave first.
        if let Ok(entries) = fs_err::read_dir(self.dir.path()) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with("cm-") {
                    let _ = Command::new("ssh")
                        .args([
                            "-F",
                            "/dev/null",
                            "-o",
                            "BatchMode=yes",
                            "-o",
                            "ControlMaster=no",
                            "-o",
                            "ControlPersist=no",
                            "-o",
                            "ProxyCommand=false",
                            "-o",
                        ])
                        .arg(format!("ControlPath={}", entry.path().display()))
                        .args(["-O", "exit", "probe"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
        }
        let _ = self.sshd.kill();
        let _ = self.sshd.wait();
    }
}

/// The ssh `target` River Pilot runs against `probe` with `config`.
fn target(config: &Path) -> Target {
    Target {
        name: "probe".into(),
        program: PathBuf::from("ssh"),
        destination: "probe".into(),
        forward_agent: false,
        ssh_options: vec!["-F".into(), config.display().to_string()],
        iroh_proxy: None,
    }
}

/// Whether a shared master for `probe` answers.
///
/// Overrides `ControlMaster`, `ControlPersist`, and `ProxyCommand` from
/// `config`: OpenSSH's `muxclient()` calls `fatal()` when `connect()` fails
/// for `-O check`, but if `connect()` races a dying master and
/// `mux_client_hello_exchange()` fails mid-teardown, `muxclient()` returns
/// `-1` and `ssh` falls through to open a fresh connection—which with
/// `ControlMaster auto` + `ControlPersist` spawns a brand-new shared master
/// in the test's own process group.
fn master_answers(config: &Path) -> bool {
    Command::new("ssh")
        .arg("-F")
        .arg(config)
        .args([
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPersist=no",
            "-o",
            "ProxyCommand=false",
            "-O",
            "check",
            "probe",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// What a command run through the shared master alone says: with no master,
/// its own connection fails (`ProxyCommand=false`).
fn through_the_master(config: &Path) -> String {
    Command::new("ssh")
        .arg("-F")
        .arg(config)
        .args([
            "-o",
            "ControlMaster=no",
            "-o",
            "ProxyCommand=false",
            "probe",
            "echo via-master",
        ])
        .stdin(Stdio::null())
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// `ps`'s state for `pid`: empty once it is gone and reaped.
fn state(pid: i32) -> String {
    Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn runs(pid: i32) -> bool {
    let state = state(pid);
    !state.is_empty() && !state.starts_with('Z')
}

/// Waits, up to the test's own bound, for `pid` to be gone or a zombie.
fn ended(pid: i32) -> bool {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if !runs(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Waits, up to the test's own bound, for a shared master to answer.
fn master_started(config: &Path) -> bool {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if master_answers(config) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The premise: an ssh that made a shared master keeps its proxy in its own
/// group, so the end of that group ends the master, which carries its
/// connection over it.
#[tokio::test(flavor = "multi_thread")]
async fn ending_an_sshs_group_ends_the_shared_master_it_made() -> Result<()> {
    let sshd = Sshd::start()?;
    let config = sshd.config(
        "config",
        "nc 127.0.0.1 %p",
        "  ControlMaster auto\n  ControlPersist 10m\n",
    )?;
    let mut command = Grouped::new("ssh");
    command
        .arg("-F")
        .arg(&config)
        .args(["probe", "cat >/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let owned = command.spawn_owned(Leftovers::Kill)?;
    ensure!(master_started(&config), "the ssh made no shared master");
    // Its group killed until it is empty, the ssh with it.
    drop(owned);
    let deadline = Instant::now() + WAIT;
    while master_answers(&config) {
        ensure!(
            Instant::now() < deadline,
            "the shared master outlived its ssh's group: the proxy is out of it"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// An ssh River Pilot gives up on (`river_pilot_daemon::ssh::ssh`, `Leftovers::Shared`)
/// is asked alone to stop: the shared master it made, and the proxy it
/// carries its connection over, work on.
#[tokio::test(flavor = "multi_thread")]
async fn an_ssh_given_up_on_leaves_the_shared_master_it_made_working() -> Result<()> {
    let sshd = Sshd::start()?;
    let config = sshd.config(
        "config",
        "nc 127.0.0.1 %p",
        "  ControlMaster auto\n  ControlPersist 10m\n",
    )?;
    let child = river_pilot_daemon::ssh::ssh(&target(&config), "cat >/dev/null").await?;
    let ssh = i32::try_from(child.id().context("a started ssh")?)?;
    ensure!(master_started(&config), "the ssh made no shared master");
    drop(child);
    ensure!(ended(ssh), "the ssh given up on never ended");
    ensure!(
        master_answers(&config),
        "the shared master ended with its ssh"
    );
    let said = through_the_master(&config);
    ensure!(
        said == "via-master",
        "a command through the master said {said:?}"
    );
    Ok(())
}

/// An ssh River Pilot gives up on, with no shared master, passes the stop on to
/// its proxy, which ends with it even when it would run on by itself.
#[tokio::test(flavor = "multi_thread")]
async fn an_ssh_given_up_on_ends_a_proxy_of_its_own() -> Result<()> {
    let sshd = Sshd::start()?;
    let proxy_pid = sshd.path("proxy.pid");
    let config = sshd.config(
        "config",
        &format!(
            "sh -c 'echo $$ > {}; nc 127.0.0.1 %p; exec sleep 300'",
            proxy_pid.display()
        ),
        "  ControlMaster no\n",
    )?;
    let child = river_pilot_daemon::ssh::ssh(
        &target(&config),
        &river_pilot_core::ssh::ready("cat >/dev/null"),
    )
    .await?;
    let mut child = child;
    let mut stdout = tokio::io::BufReader::new(child.take_stdout().context("piped stdout")?);
    river_pilot_daemon::ssh::read_ready(&mut stdout).await?;
    let proxy: i32 = fs_err::read_to_string(&proxy_pid)?.trim().parse()?;
    ensure!(runs(proxy), "the proxy is not running: {}", state(proxy));
    drop(stdout);
    drop(child);
    let gone = ended(proxy);
    if !gone {
        // The proxy is this test's: its own kill, once it looked.
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_raw(proxy).context("a pid")?,
            rustix::process::Signal::KILL,
        );
    }
    ensure!(gone, "the proxy outlived its ssh");
    Ok(())
}

/// rsync's ssh, whose group ends with rsync, never makes a shared master,
/// even when the user's configuration asks for one: none is left after it,
/// though its proxy leaves rsync's group, so a master it made would live on.
/// And with a master already there, rsync runs alongside it, and the master
/// works on after it.
#[tokio::test(flavor = "multi_thread")]
async fn rsyncs_ssh_never_makes_a_shared_master_and_leaves_one_working() -> Result<()> {
    let sshd = Sshd::start()?;
    let config = sshd.config(
        "config",
        "perl -e 'setpgrp(0, 0); exec @ARGV' nc 127.0.0.1 %p",
        "  ControlMaster auto\n  ControlPersist 10m\n",
    )?;
    let source = sshd.path("source");
    fs_err::write(&source, "x".repeat(1000))?;
    let copy = |name: &str| sshd.path(name).display().to_string();
    let rsync = |remote: String| {
        let target = target(&config);
        let source = source.clone();
        async move {
            river_pilot_daemon::ssh::rsync(
                &target,
                Direction::Upload,
                &source,
                &remote,
                1000,
                Duration::from_secs(60),
                &|_| {},
            )
            .await
        }
    };
    rsync(copy("first")).await?;
    ensure!(sshd.path("first").exists(), "rsync copied nothing");
    ensure!(!master_answers(&config), "rsync's ssh made a shared master");

    // A master made first, by an ssh River Pilot gives up on.
    let made = river_pilot_daemon::ssh::ssh(&target(&config), "cat >/dev/null").await?;
    ensure!(master_started(&config), "the ssh made no shared master");
    drop(made);
    rsync(copy("second")).await?;
    ensure!(sshd.path("second").exists(), "rsync copied nothing");
    ensure!(
        master_answers(&config),
        "the shared master ended with rsync"
    );
    let said = through_the_master(&config);
    ensure!(
        said == "via-master",
        "a command through the master said {said:?}"
    );
    Ok(())
}
