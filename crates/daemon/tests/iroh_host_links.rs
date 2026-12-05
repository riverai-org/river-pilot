//! Real end-to-end OpenSSH + two isolated `river-pilot-daemon` integration tests for
//! host-to-host links over Iroh (`river-pilot/ssh/1`).
//!
//! Spins up:
//! - a private unprivileged `/usr/sbin/sshd` on `127.0.0.1:<sshd_port>`,
//! - Daemon A (client/dialer) in its own `RIVER_PILOT_HOME`,
//! - Daemon B (server/target) in its own `RIVER_PILOT_HOME` with `sshPort = <sshd_port>`,
//!
//! All loopback-only (`relays = "none"`, `lookup = "none"`, `listen = ["127.0.0.1"]`,
//! `phones = false`) and sealed from the user's real River Pilot data and systemd manager.
//!
//! Proves end-to-end:
//! 1. Direct SSH baseline link (`transport: "ssh"`).
//! 2. `river-pilot-daemon hosts reach peer-b --json`: SSH-proven `hosts allow` on B,
//!    live `river-pilot/ssh/1` SSH-2.0 banner probe against real `sshd`, rollback-safe
//!    `hosts.toml` untouched, and switchover to `transport: "iroh"` (`irohPath: "direct"`).
//! 3. Live thread replication + `river-pilot-daemon cli exec --host peer-b` over Iroh.
//! 4. `phones status` remains `Off` on both daemons while only host links use Iroh.
//! 5. Live revocation (`hosts disallow` on B) cuts QUIC immediately AND Daemon A
//!    automatically falls back to direct SSH (`transport: "ssh_fallback"`) with
//!    `cli exec` still succeeding (zero lockout).
//! 6. Re-allowing Daemon A on B + `reconnect_host` heals back to `transport: "iroh"`.
//! 7. `--no-fallback` refuses direct-SSH fallback when Daemon B disallows Daemon A.
#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use river_pilot_daemon::{Dirs, control};
use serde_json::{Value, json};

mod common;

const WAIT: Duration = Duration::from_secs(30);

/// Private unprivileged `sshd` bound to `127.0.0.1`, killed on drop.
struct PrivateSshd {
    dir: tempfile::TempDir,
    port: u16,
    child: Child,
    ssh_config: PathBuf,
}

/// Secondary unprivileged `sshd` bound to `127.0.0.1` (for reproducing setups
/// where local loopback `sshd` differs from the direct/Tailscale SSH path in
/// `authorized_keys` or host key), killed on drop.
struct AuxiliarySshd {
    _dir: tempfile::TempDir,
    port: u16,
    child: Child,
}

impl AuxiliarySshd {
    fn start(
        host_key: Option<&Path>,
        authorized_keys_src: Option<&Path>,
        force_command: &Path,
    ) -> Result<Self> {
        let sshd = ["/usr/sbin/sshd", "/usr/local/sbin/sshd"]
            .into_iter()
            .find(|path| Path::new(path).exists())
            .context("install OpenSSH server (/usr/sbin/sshd) to run iroh_host_links tests")?;
        let dir = tempfile::Builder::new()
            .prefix("river-pilot-iroh-aux-sshd-")
            .tempdir()?;
        let path = dir.path();

        let host_key_path = match host_key {
            Some(existing) => existing.to_path_buf(),
            None => {
                let generated = path.join("aux_host_key");
                let status = Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", ""])
                    .arg("-f")
                    .arg(&generated)
                    .status()?;
                ensure!(status.success(), "ssh-keygen failed for aux_host_key");
                generated
            }
        };
        let auth_keys = path.join("authorized_keys");
        match authorized_keys_src {
            Some(src) => {
                fs_err::copy(src, &auth_keys)?;
            }
            None => {
                fs_err::write(&auth_keys, "")?;
            }
        }

        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        fs_err::write(
            path.join("sshd_config"),
            format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {host_key}\n\
                 AuthorizedKeysFile {auth_keys}\n\
                 PidFile none\n\
                 UsePAM no\n\
                 StrictModes no\n\
                 PasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\n\
                 LogLevel ERROR\n\
                 ForceCommand {dispatch}\n",
                host_key = host_key_path.display(),
                auth_keys = auth_keys.display(),
                dispatch = force_command.display(),
            ),
        )?;

        let child = Command::new(sshd)
            .args(["-D", "-e", "-f"])
            .arg(path.join("sshd_config"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawning auxiliary sshd")?;

        let this = Self {
            _dir: dir,
            port,
            child,
        };
        let deadline = Instant::now() + WAIT;
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            ensure!(Instant::now() < deadline, "auxiliary sshd never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(this)
    }
}

impl Drop for AuxiliarySshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PrivateSshd {
    fn start(sealed_home: &Path, daemon_b_home: &Path) -> Result<Self> {
        let sshd = ["/usr/sbin/sshd", "/usr/local/sbin/sshd"]
            .into_iter()
            .find(|path| Path::new(path).exists())
            .context("install OpenSSH server (/usr/sbin/sshd) to run iroh_host_links tests")?;
        let dir = tempfile::Builder::new()
            .prefix("river-pilot-iroh-sshd-")
            .tempdir()?;
        let path = dir.path();

        for key in ["host_key", "client_key"] {
            let status = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", ""])
                .arg("-f")
                .arg(path.join(key))
                .status()?;
            ensure!(status.success(), "ssh-keygen failed for {key}");
        }
        fs_err::copy(path.join("client_key.pub"), path.join("authorized_keys"))?;

        // Fake remote HOME for `daemon_script` so SSH commands reach Daemon B's
        // isolated RIVER_PILOT_HOME without ever touching the host user's live River Pilot.
        let fake_b_home = path.join("b-remote-home");
        let wrapper_dir = fake_b_home.join(".local/share/river-pilot/daemon/current");
        fs_err::create_dir_all(&wrapper_dir)?;
        let wrapper = wrapper_dir.join("river-pilot-daemon");
        fs_err::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport RIVER_PILOT_HOME='{}'\nexport RIVER_PILOT_TEST_HOME='{}'\nexport RIVER_PILOT_TEST_USER_RUNTIME_DIR='{}'\nexec '{}' \"$@\"\n",
                daemon_b_home.display(),
                sealed_home.display(),
                sealed_home.join("user-runtime").display(),
                env!("CARGO_BIN_EXE_river-pilot-daemon"),
            ),
        )?;
        fs_err::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))?;

        let dispatch = path.join("remote-dispatch.sh");
        let orig_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        fs_err::write(
            &dispatch,
            format!(
                "#!/bin/sh\nexport HOME='{}'\nexport RIVER_PILOT_TEST_HOME='{}'\nexport RIVER_PILOT_TEST_USER_RUNTIME_DIR='{}'\nexport PATH='{}:{}'\nunset DBUS_SESSION_BUS_ADDRESS\nexec /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n",
                fake_b_home.display(),
                sealed_home.display(),
                sealed_home.join("user-runtime").display(),
                sealed_home.join("service-managers").display(),
                orig_path,
            ),
        )?;
        fs_err::set_permissions(&dispatch, std::fs::Permissions::from_mode(0o755))?;

        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        fs_err::write(
            path.join("sshd_config"),
            format!(
                "Port {port}\n\
                 ListenAddress 127.0.0.1\n\
                 HostKey {dir}/host_key\n\
                 AuthorizedKeysFile {dir}/authorized_keys\n\
                 PidFile none\n\
                 UsePAM no\n\
                 StrictModes no\n\
                 PasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\n\
                 LogLevel ERROR\n\
                 ForceCommand {dispatch}\n",
                dir = path.display(),
                dispatch = dispatch.display(),
            ),
        )?;

        let host_pub = fs_err::read_to_string(path.join("host_key.pub"))?;
        let known_hosts = path.join("known_hosts");
        fs_err::write(&known_hosts, format!("peer-b {}\n", host_pub.trim()))?;
        let ssh_config = path.join("ssh_config");
        fs_err::write(
            &ssh_config,
            format!(
                "Host peer-b\n\
                   HostName 127.0.0.1\n\
                   HostKeyAlias peer-b\n\
                   Port {port}\n\
                   IdentityFile {dir}/client_key\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {known_hosts}\n\
                   StrictHostKeyChecking accept-new\n\
                   BatchMode yes\n\
                   LogLevel ERROR\n",
                dir = path.display(),
                known_hosts = known_hosts.display(),
            ),
        )?;

        let child = Command::new(sshd)
            .args(["-D", "-e", "-f"])
            .arg(path.join("sshd_config"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawning private sshd")?;

        let this = Self {
            dir,
            port,
            child,
            ssh_config,
        };
        let deadline = Instant::now() + WAIT;
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            ensure!(Instant::now() < deadline, "private sshd never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(this)
    }

    fn write_ssh_wrapper(&self) -> Result<PathBuf> {
        self.write_ssh_wrapper_for(&self.ssh_config, "test-ssh")
    }

    fn write_ssh_wrapper_for(&self, config: &Path, name: &str) -> Result<PathBuf> {
        let wrapper = self.dir.path().join(name);
        fs_err::write(
            &wrapper,
            format!("#!/bin/sh\nexec ssh -F '{}' \"$@\"\n", config.display()),
        )?;
        fs_err::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))?;
        Ok(wrapper)
    }

    /// Writes an `ssh_config` with permissive ambient `StrictHostKeyChecking no`
    /// and a pinned `known_hosts` (`HostKeyAlias peer-b`) so the test proves
    /// River Pilot's own `-o StrictHostKeyChecking=yes` override enforces strict
    /// host-key verification regardless of permissive user SSH settings.
    fn write_permissive_ssh_wrapper(&self) -> Result<PathBuf> {
        let known_hosts = self.dir.path().join("known_hosts");
        let permissive_config = self.dir.path().join("ssh_config_permissive");
        fs_err::write(
            &permissive_config,
            format!(
                "Host peer-b\n\
                   HostName 127.0.0.1\n\
                   HostKeyAlias peer-b\n\
                   Port {port}\n\
                   IdentityFile {dir}/client_key\n\
                   IdentitiesOnly yes\n\
                   UserKnownHostsFile {known_hosts}\n\
                   StrictHostKeyChecking no\n\
                   BatchMode yes\n\
                   LogLevel ERROR\n",
                port = self.port,
                dir = self.dir.path().display(),
                known_hosts = known_hosts.display(),
            ),
        )?;
        self.write_ssh_wrapper_for(&permissive_config, "test-ssh-permissive")
    }

    fn host_key_path(&self) -> PathBuf {
        self.dir.path().join("host_key")
    }

    fn authorized_keys_path(&self) -> PathBuf {
        self.dir.path().join("authorized_keys")
    }

    fn dispatch_path(&self) -> PathBuf {
        self.dir.path().join("remote-dispatch.sh")
    }
}

impl Drop for PrivateSshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One isolated `river-pilot-daemon run` process in its own `RIVER_PILOT_HOME`, killed on drop.
struct IsolatedDaemon {
    home: PathBuf,
    dirs: Dirs,
    ssh_wrapper: Option<PathBuf>,
    sealed_home: PathBuf,
    child: Child,
}

impl IsolatedDaemon {
    fn start(home: PathBuf, sealed_home: PathBuf, ssh_wrapper: Option<PathBuf>) -> Result<Self> {
        fs_err::create_dir_all(home.join("config"))?;
        // Loopback-only Iroh config with phones OFF so zero external relays or
        // lookup services are contacted and phone endpoints stay Off.
        fs_err::write(
            home.join("config/connections.toml"),
            "phones = false\nrelays = \"none\"\nlookup = \"none\"\nlisten = [\"127.0.0.1\"]\nport = 0\nportMapping = false\n",
        )?;

        let dirs = Dirs::resolve(
            |key| match key {
                "RIVER_PILOT_HOME" => Some(home.as_os_str().to_owned()),
                _ => None,
            },
            &sealed_home.join("user-runtime"),
            river_pilot_core::config::dev_build(),
        )?;

        let stderr_log = fs_err::File::create(home.join("daemon.stderr.log"))?.into_file();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
        cmd.arg("run")
            .env("RIVER_PILOT_HOME", &home)
            .env("RIVER_PILOT_TEST_HOME", &sealed_home)
            .env(
                "RIVER_PILOT_TEST_USER_RUNTIME_DIR",
                sealed_home.join("user-runtime"),
            )
            .env("RIVER_PILOT_DAEMON_LOG", "info,river_pilot_core=info")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_log));
        if let Some(ssh) = &ssh_wrapper {
            cmd.env("RIVER_PILOT_SSH", ssh);
        }
        let child = cmd
            .spawn()
            .context("spawning isolated river-pilot-daemon")?;

        let deadline = Instant::now() + WAIT;
        while control::call(&dirs.socket, "status").is_err() {
            ensure!(
                Instant::now() < deadline,
                "isolated river-pilot-daemon at {} never became ready",
                home.display()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(Self {
            home,
            dirs,
            ssh_wrapper,
            sealed_home,
            child,
        })
    }

    fn cli(&self, args: &[&str]) -> Result<Output> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_river-pilot-daemon"));
        cmd.args(args)
            .env("RIVER_PILOT_HOME", &self.home)
            .env("RIVER_PILOT_TEST_HOME", &self.sealed_home)
            .env(
                "RIVER_PILOT_TEST_USER_RUNTIME_DIR",
                self.sealed_home.join("user-runtime"),
            )
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(ssh) = &self.ssh_wrapper {
            cmd.env("RIVER_PILOT_SSH", ssh);
        }
        Ok(cmd.output()?)
    }

    fn cli_ok(&self, args: &[&str]) -> Result<String> {
        let output = self.cli(args)?;
        ensure!(
            output.status.success(),
            "{args:?} failed ({}):\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    fn cli_json(&self, args: &[&str]) -> Result<Value> {
        let out = self.cli_ok(args)?;
        serde_json::from_str(out.trim())
            .with_context(|| format!("decoding JSON from {args:?}: {out:?}"))
    }

    fn backend(&self, method: &str, params: Value) -> Result<Value> {
        control::session_call(
            &self.dirs,
            json!({ "request": "backend", "method": method, "params": params }),
            method,
            WAIT,
        )
    }

    fn wait_peer(&self, name: &str, pred: impl Fn(&Value) -> bool) -> Result<Value> {
        let deadline = Instant::now() + WAIT;
        let mut last = Value::Null;
        while Instant::now() < deadline {
            if let Ok(hosts) = self.backend("hosts", json!({}))
                && let Some(list) = hosts["hosts"].as_array()
                && let Some(peer) = list.iter().find(|h| h["name"] == name)
            {
                if pred(peer) {
                    return Ok(peer.clone());
                }
                last = peer.clone();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        anyhow::bail!("timed out waiting for peer {name}; last state: {last}")
    }
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn live_openssh_over_iroh_links_exec_sync_revoke_fallback_and_heal() -> Result<()> {
    let root = tempfile::Builder::new()
        .prefix("river-pilot-iroh-e2e-")
        .tempdir()?;
    let sealed_home = root.path().join("sealed");
    fs_err::create_dir_all(&sealed_home)?;
    // SAFETY: single-test integration binary; sets isolated test paths before
    // spawning child processes.
    unsafe {
        common::seal(&sealed_home);
        std::env::set_var("HOME", &sealed_home);
        std::env::set_var("XDG_RUNTIME_DIR", sealed_home.join("user-runtime"));
        std::env::set_var("XDG_DATA_HOME", sealed_home.join("data"));
        std::env::set_var("XDG_STATE_HOME", sealed_home.join("state"));
        std::env::set_var("XDG_CONFIG_HOME", sealed_home.join("config"));
    }
    common::assert_isolated(&Dirs::from_env()?, &sealed_home);

    let home_a = root.path().join("daemon-a");
    let home_b = root.path().join("daemon-b");
    fs_err::create_dir_all(home_a.join("config"))?;
    fs_err::create_dir_all(home_b.join("config"))?;

    // Start private real OpenSSH sshd forwarding commands into Daemon B.
    let sshd = PrivateSshd::start(&sealed_home, &home_b)?;
    let ssh_wrapper = sshd.write_ssh_wrapper()?;

    // Configure Daemon B's `iroh-hosts.toml` with our private sshd's loopback port.
    fs_err::write(
        home_b.join("config/iroh-hosts.toml"),
        format!("sshPort = {}\n", sshd.port),
    )?;

    // Seed a bogus retired `[remotes.peer-b]` entry in Daemon A's `config.toml`
    // to prove `hosts reach` verifies the live link's `peer-b` target and never
    // imports retired `[remotes]` destinations or options!
    fs_err::write(
        home_a.join("config/config.toml"),
        "[remotes.peer-b]\ndestination = \"wrong-retired-host\"\nsshOptions = [\"-o\", \"User=wrong-retired-user\"]\n",
    )?;

    // Configure Daemon A's `hosts.toml` to dial `peer-b` over real OpenSSH.
    let hosts_toml_path = home_a.join("config/hosts.toml");
    fs_err::write(
        &hosts_toml_path,
        "defaultHost = \"\"\n\n[[hosts]]\nname = \"peer-b\"\nworkspace = \"\"\n",
    )?;
    let hosts_toml_before = fs_err::read(&hosts_toml_path)?;

    let daemon_b = IsolatedDaemon::start(home_b.clone(), sealed_home.clone(), None)?;
    let daemon_a = IsolatedDaemon::start(home_a.clone(), sealed_home.clone(), Some(ssh_wrapper))?;

    // 1. Baseline: Daemon A links to Daemon B over direct SSH (`transport: "ssh"`).
    let baseline = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh"
    })?;
    assert_eq!(baseline["transport"], "ssh");

    // 2. 1-command safe switchover: `river-pilot-daemon hosts reach peer-b --json`!
    //    Runs `hosts allow` on B over real direct SSH, probes real `sshd` over
    //    Iroh `river-pilot/ssh/1` (reading `SSH-2.0-OpenSSH_...`), writes `[[dial]]`,
    //    and redials `peer-b` over Iroh!
    let reached = daemon_a.cli_json(&["hosts", "reach", "peer-b", "--json"])?;
    assert_eq!(reached["ok"], true, "reach result: {reached}");
    assert!(
        reached["banner"]
            .as_str()
            .is_some_and(|b| b.starts_with("SSH-2.0-OpenSSH")),
        "expected real OpenSSH banner, got: {reached}"
    );
    assert_eq!(reached["path"], "direct", "reach result: {reached}");
    // `hosts.toml` MUST stay byte-for-byte identical (rollback safe!).
    assert_eq!(
        fs_err::read(&hosts_toml_path)?,
        hosts_toml_before,
        "hosts.toml must never be modified by Iroh host links"
    );

    // 3. Daemon A's live link to Daemon B is now over Iroh (`transport: "iroh"`).
    let linked_iroh = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "iroh" && p["synced"] == true
    })?;
    assert_eq!(linked_iroh["transport"], "iroh");
    assert_eq!(linked_iroh["irohPath"], "direct");

    // Both daemons' `phones status` MUST remain `endpoint: off` (phones = false).
    for daemon in [&daemon_a, &daemon_b] {
        let phones = daemon.cli_json(&["phones", "status", "--json"])?;
        assert_eq!(
            phones["endpoint"]["state"], "off",
            "phones status must stay Off while only host links use Iroh: {phones}"
        );
    }

    // Prove thread sync over the Iroh-backed link: create a thread on Daemon B
    // and verify it replicates to Daemon A!
    let thread_id = uuid::Uuid::new_v4().to_string();
    let created = control::session_call(
        &daemon_b.dirs,
        json!({
            "request": "workflow",
            "threadId": thread_id,
            "operation": "create",
            "input": { "title": "Synced over Iroh", "cwd": home_b.to_string_lossy() },
        }),
        "create",
        WAIT,
    )?;
    assert_eq!(created["id"], thread_id);
    let deadline = Instant::now() + WAIT;
    loop {
        let state = control::session_call(
            &daemon_a.dirs,
            json!({ "request": "snapshot" }),
            "snapshot",
            WAIT,
        )?;
        let synced = state["threads"]
            .as_array()
            .is_some_and(|threads| threads.iter().any(|t| t["id"] == thread_id));
        if synced {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "thread created on Daemon B never replicated to Daemon A over Iroh"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // Allow Daemon A's host ID in Daemon B's `hostAccess` (default-off since #628),
    // then prove `river-pilot-daemon cli exec --host peer-b` runs over the Iroh link!
    let host_a = daemon_a.backend("hosts", json!({}))?["self"]["id"]
        .as_str()
        .context("Daemon A host id")?
        .to_owned();
    control::session_call(
        &daemon_b.dirs,
        json!({
            "request": "act",
            "action": {
                "action": "set_config",
                "patch": { "hostAccess": { "hosts": { host_a: "allow" } } },
            },
        }),
        "set_config",
        WAIT,
    )?;
    let exec_iroh = daemon_a.cli_ok(&[
        "cli",
        "exec",
        "--host",
        "peer-b",
        "--",
        "echo",
        "hello-over-iroh",
    ])?;
    assert_eq!(exec_iroh.trim(), "hello-over-iroh");

    // Verify `hosts status --json` on both daemons reports endpoint & livePath.
    let status_a = daemon_a.cli_json(&["hosts", "status", "--json"])?;
    let id_a = status_a["endpoint"]["id"]
        .as_str()
        .context("Daemon A endpoint id")?
        .to_owned();
    assert_eq!(status_a["endpoint"]["state"], "ready");
    assert_eq!(status_a["dial"][0]["livePath"]["path"], "direct");

    let status_b = daemon_b.cli_json(&["hosts", "status", "--json"])?;
    let id_b = status_b["endpoint"]["id"]
        .as_str()
        .context("Daemon B endpoint id")?
        .to_owned();
    assert_eq!(status_b["allow"][0]["endpoint"], id_a);

    // 3b. Verify `control.sock` security invariants:
    //     - unconfigured endpoint rejected;
    //     - mismatched host/endpoint rejected;
    //     - caller-supplied relays/addrs rejected (`deny_unknown_fields`);
    //     - oversized (>1 MiB) first line rejected cleanly without harming daemon;
    //     - shared daemon refuses `irohProxy` on `control.sock`.
    let raw_control_line = |socket: &Path, line: &[u8]| -> Result<Value> {
        use std::io::{BufRead, BufReader, Write};
        let mut sock = std::os::unix::net::UnixStream::connect(socket)?;
        sock.set_read_timeout(Some(WAIT))?;
        sock.set_write_timeout(Some(WAIT))?;
        sock.write_all(line)?;
        sock.flush()?;
        let mut response = String::new();
        BufReader::new(sock).read_line(&mut response)?;
        serde_json::from_str(response.trim())
            .with_context(|| format!("decoding control response: {response:?}"))
    };
    let unlisted = river_pilot_net::SecretKey::generate().public().to_string();
    let r1 = raw_control_line(
        &daemon_a.dirs.socket,
        format!("{}\n", json!({"irohProxy": unlisted})).as_bytes(),
    )?;
    assert!(
        r1["error"].as_str().is_some(),
        "unlisted endpoint must fail: {r1}"
    );
    let r2 = raw_control_line(
        &daemon_a.dirs.socket,
        format!("{}\n", json!({"irohProxy": id_b, "host": "wrong-host"})).as_bytes(),
    )?;
    assert!(
        r2["error"].as_str().is_some(),
        "mismatched host must fail: {r2}"
    );
    let r3 = raw_control_line(
        &daemon_a.dirs.socket,
        format!(
            "{}\n",
            json!({"irohProxy": id_b, "relays": ["https://evil.example"]})
        )
        .as_bytes(),
    )?;
    assert!(
        r3["error"].as_str().is_some(),
        "caller-supplied relays must be rejected: {r3}"
    );
    let mut oversized = vec![b'a'; (1024 * 1024) + 128];
    oversized.push(b'\n');
    let r4 = raw_control_line(&daemon_a.dirs.socket, &oversized)?;
    assert!(
        r4["error"].as_str().is_some(),
        "oversized first line must be rejected: {r4}"
    );
    // Start a temporary shared daemon with a pre-existing [[dial]] entry and
    // verify `control.sock` refuses `irohProxy` in shared mode too.
    let home_shared = root.path().join("daemon-shared");
    fs_err::create_dir_all(home_shared.join("config"))?;
    fs_err::write(
        home_shared.join("config/shared-daemon.toml"),
        "enabled = true\n",
    )?;
    fs_err::write(
        home_shared.join("config/iroh-hosts.toml"),
        format!("[[dial]]\nhost = \"peer-b\"\nendpoint = \"{id_b}\"\n"),
    )?;
    let daemon_shared = IsolatedDaemon::start(home_shared, sealed_home.clone(), None)?;
    let r5 = raw_control_line(
        &daemon_shared.dirs.socket,
        format!("{}\n", json!({"irohProxy": id_b, "host": "peer-b"})).as_bytes(),
    )?;
    assert!(
        r5["error"]
            .as_str()
            .is_some_and(|msg| msg.contains("shared mode")),
        "shared daemon must refuse irohProxy on control.sock: {r5}"
    );
    drop(daemon_shared);

    // 3c. Startup race regression: stop and restart Daemon A fresh with its
    //     pre-existing `[[dial]]` entry in `iroh-hosts.toml` — must link
    //     directly over `transport: "iroh"` without getting stuck on fallback!
    let ssh_wrapper_for_restart = daemon_a.ssh_wrapper.clone();
    drop(daemon_a);
    let daemon_a =
        IsolatedDaemon::start(home_a.clone(), sealed_home.clone(), ssh_wrapper_for_restart)?;
    let restarted_iroh = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "iroh" && p["synced"] == true
    })?;
    assert_eq!(restarted_iroh["transport"], "iroh");
    assert_eq!(restarted_iroh["irohPath"], "direct");

    // 4. Live revocation + automatic direct-SSH fallback:
    //    Daemon B disallows Daemon A -> live QUIC connection severed immediately ->
    //    Daemon A automatically falls back to direct SSH (`transport: "ssh_fallback"`)!
    let disallowed = daemon_b.cli_json(&["hosts", "disallow", &id_a, "--json"])?;
    assert_eq!(disallowed["removed"], true);

    let fallback = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh_fallback"
    })?;
    assert_eq!(fallback["transport"], "ssh_fallback");
    assert!(
        fallback["irohError"].as_str().is_some(),
        "expected irohError on fallback: {fallback}"
    );

    // Zero lockout: `cli exec` STILL succeeds over direct SSH fallback!
    let exec_fallback = daemon_a.cli_ok(&[
        "cli",
        "exec",
        "--host",
        "peer-b",
        "--",
        "echo",
        "survived-fallback",
    ])?;
    assert_eq!(exec_fallback.trim(), "survived-fallback");

    // 5. Heal back to Iroh: re-allow Daemon A on Daemon B and `reconnect_host`.
    let reallowed =
        daemon_b.cli_json(&["hosts", "allow", &id_a, "--name", "daemon-a", "--json"])?;
    assert_eq!(reallowed["endpoint"]["state"], "ready");
    let addr_b_new = reallowed["endpoint"]["addrs"][0]
        .as_str()
        .context("Daemon B rebound addr")?
        .to_owned();
    // Update B's new ephemeral loopback port hint on A (since B had port = 0 and
    // restarted its endpoint when disallow emptied its allowlist).
    daemon_a.cli_json(&[
        "hosts",
        "enable",
        "peer-b",
        "--endpoint",
        &id_b,
        "--addr",
        &addr_b_new,
        "--json",
    ])?;
    let healed = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "iroh"
    })?;
    assert_eq!(healed["transport"], "iroh");
    assert_eq!(healed["irohPath"], "direct");

    // 6. `--no-fallback` must NOT fall back to direct SSH when Daemon B disallows Daemon A!
    //    Keep a dummy peer allowed on B so B's endpoint stays up and rejects A
    //    immediately with CloseCode::REVOKED on each retry.
    let dummy_ep = river_pilot_net::SecretKey::generate().public().to_string();
    daemon_b.cli_json(&["hosts", "allow", &dummy_ep, "--name", "other-box", "--json"])?;
    daemon_b.cli_json(&["hosts", "disallow", &id_a, "--json"])?;
    daemon_a.cli_json(&[
        "hosts",
        "enable",
        "peer-b",
        "--endpoint",
        &id_b,
        "--addr",
        &addr_b_new,
        "--no-fallback",
        "--json",
    ])?;
    let no_fb = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "reconnecting" && p["attempts"].as_u64().unwrap_or(0) >= 2
    })?;
    assert_eq!(no_fb["transport"], "iroh");
    assert_ne!(no_fb["state"], "connected");
    // Clean up dummy peer on B as well.
    daemon_b.cli_json(&["hosts", "disallow", &dummy_ep, "--json"])?;

    // 7. `hosts disable peer-b` returns `peer-b` cleanly to direct SSH (`transport: "ssh"`).
    let disabled = daemon_a.cli_json(&["hosts", "disable", "peer-b", "--json"])?;
    assert_eq!(disabled["removed"], true);
    let back_to_ssh = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh"
    })?;
    assert_eq!(back_to_ssh["transport"], "ssh");

    drop(daemon_a);
    drop(daemon_b);
    drop(sshd);

    // 8. Regression: reproduce the Tailscale-SSH / local-sshd split where the
    //    real direct path authenticates cleanly, while local `127.0.0.1:<sshPort>`
    //    serves an `SSH-2.0` banner and then rejects auth (`Permission denied`)
    //    or presents a mismatched host key (`Host key verification failed`).
    run_tailscale_style_local_sshd_mismatch_regression(&sealed_home)?;

    Ok(())
}

fn run_tailscale_style_local_sshd_mismatch_regression(sealed_home: &Path) -> Result<()> {
    let sub = tempfile::Builder::new()
        .prefix("river-pilot-iroh-tailscale-repro-")
        .tempdir()?;
    let home_a = sub.path().join("daemon-a");
    let home_b = sub.path().join("daemon-b");
    fs_err::create_dir_all(home_a.join("config"))?;
    fs_err::create_dir_all(home_b.join("config"))?;

    // Direct SSH path (`sshd_direct`): accepts `client_key` with pinned host key
    // (simulating Tailscale SSH on the direct path) under permissive ambient
    // `StrictHostKeyChecking no` so tests prove production enforces strict
    // host-key checking itself!
    let sshd_direct = PrivateSshd::start(sealed_home, &home_b)?;
    let permissive_ssh_wrapper = sshd_direct.write_permissive_ssh_wrapper()?;

    // Case A: local loopback `sshd` answers `SSH-2.0-OpenSSH_...` banner with
    // the same host key, but has empty `authorized_keys` -> `Permission denied`.
    let sshd_no_auth = AuxiliarySshd::start(
        Some(&sshd_direct.host_key_path()),
        None,
        &sshd_direct.dispatch_path(),
    )?;
    // Case B: local loopback `sshd` has valid `authorized_keys`, but presents a
    // different host key -> `Host key verification failed` under strict
    // `known_hosts`.
    let sshd_wrong_host_key = AuxiliarySshd::start(
        None,
        Some(&sshd_direct.authorized_keys_path()),
        &sshd_direct.dispatch_path(),
    )?;

    fs_err::write(
        home_b.join("config/iroh-hosts.toml"),
        format!("sshPort = {}\n", sshd_no_auth.port),
    )?;
    let hosts_toml_path = home_a.join("config/hosts.toml");
    fs_err::write(
        &hosts_toml_path,
        "defaultHost = \"\"\n\n[[hosts]]\nname = \"peer-b\"\nworkspace = \"\"\n",
    )?;
    let hosts_toml_before = fs_err::read(&hosts_toml_path)?;

    let daemon_b = IsolatedDaemon::start(home_b.clone(), sealed_home.to_path_buf(), None)?;
    let daemon_a = IsolatedDaemon::start(
        home_a.clone(),
        sealed_home.to_path_buf(),
        Some(permissive_ssh_wrapper),
    )?;

    // Allow Daemon A to run `cli exec` on Daemon B so we can prove zero disruption.
    let host_a = daemon_a.backend("hosts", json!({}))?["self"]["id"]
        .as_str()
        .context("Daemon A host id")?
        .to_owned();
    control::session_call(
        &daemon_b.dirs,
        json!({
            "request": "act",
            "action": {
                "action": "set_config",
                "patch": { "hostAccess": { "hosts": { host_a: "allow" } } },
            },
        }),
        "set_config",
        WAIT,
    )?;

    // Baseline connects over the direct path.
    let baseline = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh"
    })?;
    assert_eq!(baseline["transport"], "ssh");

    // A1: `hosts reach peer-b` MUST fail full SSH verification (despite the
    //     valid SSH-2.0 banner!), leave `iroh-hosts.toml` and `hosts.toml`
    //     untouched, and keep the working direct link connected!
    let reach_auth_fail = daemon_a.cli(&["hosts", "reach", "peer-b", "--json"])?;
    assert!(
        !reach_auth_fail.status.success(),
        "hosts reach must refuse switchover when local sshd rejects auth:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&reach_auth_fail.stdout),
        String::from_utf8_lossy(&reach_auth_fail.stderr),
    );
    let auth_stderr = String::from_utf8_lossy(&reach_auth_fail.stderr);
    assert!(
        auth_stderr.contains("Permission denied")
            && auth_stderr.contains("Tailscale SSH")
            && auth_stderr.contains("Existing SSH link left untouched"),
        "expected actionable auth refusal error, got: {auth_stderr}"
    );
    assert!(
        !home_a.join("config/iroh-hosts.toml").exists(),
        "failed hosts reach must not create iroh-hosts.toml on dialer"
    );
    assert_eq!(fs_err::read(&hosts_toml_path)?, hosts_toml_before);
    let still_direct = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh"
    })?;
    assert_eq!(still_direct["transport"], "ssh");
    assert_eq!(
        daemon_a
            .cli_ok(&["cli", "exec", "--host", "peer-b", "--", "echo", "still-up"])?
            .trim(),
        "still-up"
    );

    let status_b = daemon_b.cli_json(&["hosts", "status", "--json"])?;
    let id_b = status_b["endpoint"]["id"]
        .as_str()
        .context("Daemon B endpoint id")?
        .to_owned();
    let addr_b = status_b["endpoint"]["addrs"][0]
        .as_str()
        .context("Daemon B addr")?
        .to_owned();

    // After failed `hosts reach`, `control.sock` MUST reject `irohProxy` for
    // `(peer-b, id_b)` (proving `PendingReachGuard` cleaned up!).
    {
        use std::io::{BufRead, BufReader, Write};
        let mut sock = std::os::unix::net::UnixStream::connect(&daemon_a.dirs.socket)?;
        sock.set_read_timeout(Some(WAIT))?;
        sock.set_write_timeout(Some(WAIT))?;
        sock.write_all(format!("{}\n", json!({"irohProxy": id_b, "host": "peer-b"})).as_bytes())?;
        sock.flush()?;
        let mut resp = String::new();
        BufReader::new(sock).read_line(&mut resp)?;
        let parsed: Value = serde_json::from_str(resp.trim())?;
        assert!(
            parsed["error"].as_str().is_some(),
            "control.sock must reject irohProxy after failed hosts reach: {parsed}"
        );
    }

    // A2: If Iroh is enabled anyway (`hosts enable`) and local sshd rejects
    //     auth, the link MUST immediately fall back to the trusted direct path
    //     with a clear `irohError` instead of looping on Iroh!
    daemon_a.cli_json(&[
        "hosts",
        "enable",
        "peer-b",
        "--endpoint",
        &id_b,
        "--addr",
        &addr_b,
        "--json",
    ])?;
    let auth_fb = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh_fallback" && p["synced"] == true
    })?;
    assert!(
        auth_fb["irohError"]
            .as_str()
            .is_some_and(|e| e.contains("Permission denied")),
        "expected Permission denied in irohError on fallback: {auth_fb}"
    );
    assert_eq!(
        daemon_a
            .cli_ok(&[
                "cli",
                "exec",
                "--host",
                "peer-b",
                "--",
                "echo",
                "auth-fb-ok"
            ])?
            .trim(),
        "auth-fb-ok"
    );
    daemon_a.cli_json(&["hosts", "disable", "peer-b", "--json"])?;
    daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh"
    })?;

    // B1: Point Daemon B's `sshPort` at `sshd_wrong_host_key` (different host
    //     key than `known_hosts`). `hosts reach` MUST fail host-key
    //     verification without touching `iroh-hosts.toml` or breaking direct SSH!
    let id_a = daemon_a.cli_json(&["hosts", "status", "--json"])?["endpoint"]["id"]
        .as_str()
        .context("Daemon A endpoint id")?
        .to_owned();
    fs_err::write(
        home_b.join("config/iroh-hosts.toml"),
        format!(
            "sshPort = {}\n\n[[allow]]\nendpoint = \"{id_a}\"\nname = \"daemon-a\"\n",
            sshd_wrong_host_key.port
        ),
    )?;
    // Wait until Daemon B reloads the updated `sshPort`.
    let port_deadline = Instant::now() + WAIT;
    loop {
        let st = daemon_b.cli_json(&["hosts", "status", "--json"])?;
        if st["sshPort"].as_u64() == Some(u64::from(sshd_wrong_host_key.port)) {
            break;
        }
        ensure!(
            Instant::now() < port_deadline,
            "Daemon B never reloaded sshPort: {st}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let known_hosts_path = sshd_direct.dir.path().join("known_hosts");
    let known_hosts_before = fs_err::read(&known_hosts_path)?;

    let reach_host_key_fail = daemon_a.cli(&["hosts", "reach", "peer-b", "--json"])?;
    assert!(
        !reach_host_key_fail.status.success(),
        "hosts reach must refuse switchover when local sshd fails host-key verification"
    );
    let hk_stderr = String::from_utf8_lossy(&reach_host_key_fail.stderr);
    assert!(
        hk_stderr.contains("host-key verification failed")
            && hk_stderr.contains("known_hosts")
            && hk_stderr.contains("Existing SSH link left untouched"),
        "expected actionable host-key refusal error, got: {hk_stderr}"
    );
    assert!(!home_a.join("config/iroh-hosts.toml").exists());
    assert_eq!(fs_err::read(&hosts_toml_path)?, hosts_toml_before);
    assert_eq!(
        fs_err::read(&known_hosts_path)?,
        known_hosts_before,
        "failed hosts reach must never modify known_hosts"
    );

    // B2: Post-switchover host-key mismatch on Iroh (`hosts enable`) keeps the
    //     Iroh path hard-refused (NEVER accepting the new host key!) while
    //     falling back to the trusted direct path!
    daemon_a.cli_json(&[
        "hosts",
        "enable",
        "peer-b",
        "--endpoint",
        &id_b,
        "--addr",
        &addr_b,
        "--json",
    ])?;
    let hk_fb = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh_fallback" && p["synced"] == true
    })?;
    assert!(
        hk_fb["irohError"]
            .as_str()
            .is_some_and(|e| e.contains("host-key") || e.contains("REMOTE HOST IDENTIFICATION")),
        "expected host-key refusal in irohError: {hk_fb}"
    );
    assert_eq!(
        fs_err::read(&known_hosts_path)?,
        known_hosts_before,
        "fallback must never accept a new host key into known_hosts"
    );
    assert_eq!(
        daemon_a
            .cli_ok(&["cli", "exec", "--host", "peer-b", "--", "echo", "hk-fb-ok"])?
            .trim(),
        "hk-fb-ok"
    );

    // B3: Once Daemon B's `sshPort` points at the matching `sshd_direct`, an
    //     explicit `reconnect_host` clears the refusal and heals onto Iroh!
    fs_err::write(
        home_b.join("config/iroh-hosts.toml"),
        format!(
            "sshPort = {}\n\n[[allow]]\nendpoint = \"{id_a}\"\nname = \"daemon-a\"\n",
            sshd_direct.port
        ),
    )?;
    let port_deadline = Instant::now() + WAIT;
    loop {
        let st = daemon_b.cli_json(&["hosts", "status", "--json"])?;
        if st["sshPort"].as_u64() == Some(u64::from(sshd_direct.port)) {
            break;
        }
        ensure!(
            Instant::now() < port_deadline,
            "Daemon B never reloaded sshPort: {st}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    daemon_a.backend("reconnect_host", json!({ "host": "peer-b" }))?;
    let healed = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected"
            && p["data"] == "up"
            && p["transport"] == "iroh"
            && p["synced"] == true
    })?;
    assert_eq!(healed["transport"], "iroh");
    assert_eq!(healed["irohPath"], "direct");
    assert_eq!(
        daemon_a
            .cli_ok(&[
                "cli",
                "exec",
                "--host",
                "peer-b",
                "--",
                "echo",
                "healed-iroh"
            ])?
            .trim(),
        "healed-iroh"
    );

    // C: Clear `known_hosts` (unknown host key!) while ambient `ssh_config`
    //    still has permissive `StrictHostKeyChecking no` (plus a second pass
    //    with `LogLevel QUIET` suppressing SSH stderr diagnostics!).
    //    Production's own `-o StrictHostKeyChecking=yes` override MUST block
    //    BOTH `hosts reach` AND direct-SSH fallback from auto-trusting the
    //    unknown key regardless of stderr visibility!
    daemon_a.cli_json(&["hosts", "disable", "peer-b", "--json"])?;
    daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "connected" && p["transport"] == "ssh"
    })?;
    fs_err::write(&known_hosts_path, "")?;

    let reach_unknown = daemon_a.cli(&["hosts", "reach", "peer-b", "--json"])?;
    assert!(
        !reach_unknown.status.success(),
        "hosts reach must refuse unknown host key even under ambient StrictHostKeyChecking=no"
    );
    let unknown_stderr = String::from_utf8_lossy(&reach_unknown.stderr);
    assert!(
        unknown_stderr
            .to_ascii_lowercase()
            .contains("host key verification failed"),
        "expected host key verification failure for unknown key, got: {unknown_stderr}"
    );
    assert_eq!(
        fs_err::read(&known_hosts_path)?,
        b"",
        "hosts reach must never auto-accept an unknown key into known_hosts"
    );

    // Switch the ambient SSH config to `LogLevel QUIET` + `StrictHostKeyChecking no`
    // so OpenSSH suppresses all stderr diagnostics on host-key rejection (`iroh_refused`
    // cannot be inferred from stderr), proving fallback trust enforcement never depends
    // on stderr parsing!
    let permissive_config_path = sshd_direct.dir.path().join("ssh_config_permissive");
    let quiet_config = fs_err::read_to_string(&permissive_config_path)?
        .replace("LogLevel ERROR", "LogLevel QUIET");
    fs_err::write(&permissive_config_path, quiet_config)?;

    daemon_a.cli_json(&[
        "hosts",
        "enable",
        "peer-b",
        "--endpoint",
        &id_b,
        "--addr",
        &addr_b,
        "--json",
    ])?;
    let refused_fallback = daemon_a.wait_peer("peer-b", |p| {
        p["state"] == "reconnecting" && p["attempts"].as_u64().unwrap_or(0) >= 3
    })?;
    assert_ne!(
        refused_fallback["state"], "connected",
        "fallback must reject unknown direct host key even with LogLevel QUIET + ambient StrictHostKeyChecking=no: {refused_fallback}"
    );
    assert_eq!(
        fs_err::read(&known_hosts_path)?,
        b"",
        "fallback with suppressed stderr must never auto-accept an unknown host key into known_hosts"
    );

    Ok(())
}
