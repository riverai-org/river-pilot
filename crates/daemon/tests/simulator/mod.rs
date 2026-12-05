//! What the simulator lifecycle's daemon tests share: a test machine of its
//! own whose simulators are a fake Android SDK's (one emulator, announced as
//! this test's own process, whose `adb` writes down every command it is
//! given), River Pilot's record that it booted that emulator, a window's control
//! connection, and a daemon started and stopped. Each test runs in a binary
//! of its own: a daemon's store stays held by this process after it stops.

#![allow(dead_code, reason = "each test binary uses only some of it")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use river_pilot_core::link::{
    Role,
    wire::{ClientId, ControlMsg, Hello, Line, Outcome, PROTOCOL},
};
use river_pilot_core::simulator::lifecycle::{LIFECYCLE_CAPABILITY, OWNED_FILE};
use river_pilot_daemon::{Dirs, control, run};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::common;

/// The longest these tests wait for any one thing.
pub const WAIT: Duration = Duration::from_secs(5);

pub const DEVICE: &str = "android:Fake_AVD";

/// A fake Android SDK in `home`, where River Pilot looks for one, whose `adb` writes each command
/// it is given to `adb.log` (and, told `emu kill`, ends the process `emulator.pid` names, where
/// a test gave one); and the emulator of `Fake_AVD` announced as running, as this process.
pub fn fake_android(home: &Path, runtime: &Path) -> Result<PathBuf> {
    let sdk = if cfg!(target_os = "macos") {
        home.join("Library/Android/sdk")
    } else {
        home.join("Android/Sdk")
    };
    let log = home.join("adb.log");
    let script = |path: PathBuf, body: String| -> Result<()> {
        fs_err::create_dir_all(path.parent().context("a script's folder")?)?;
        fs_err::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    };
    script(
        sdk.join("emulator/emulator"),
        "if [ \"$1\" = -list-avds ]; then echo Fake_AVD; fi".to_owned(),
    )?;
    script(
        sdk.join("platform-tools/adb"),
        format!(
            "echo \"$*\" >> '{}'\ncase \"$*\" in *'emu kill'*) [ -f '{pid}' ] && kill \"$(cat '{pid}')\";; esac\nexit 1",
            log.display(),
            pid = home.join("emulator.pid").display()
        ),
    )?;
    let discovery = discovery(home, runtime);
    fs_err::create_dir_all(&discovery)?;
    // A port nothing listens on: a gRPC shutdown fails at once, and `adb emu kill` is next.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    fs_err::write(
        discovery.join(format!("pid_{}.ini", std::process::id())),
        format!("port.serial=5554\ngrpc.port={closed}\navd.id=Fake_AVD\n"),
    )?;
    Ok(log)
}

/// Where a running emulator announces itself (`pid_<pid>.ini`).
fn discovery(home: &Path, runtime: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/TemporaryItems/avd/running")
    } else {
        runtime.join("avd/running")
    }
}

/// What the fake `adb` was asked.
pub fn adb(log: &Path) -> String {
    fs_err::read_to_string(log).unwrap_or_default()
}

/// A control connection, as a window opens one: `capabilities` in its hello.
pub struct Window {
    lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    writer: tokio::net::unix::OwnedWriteHalf,
    pub hello: Value,
}

impl Window {
    pub async fn open(dirs: &Dirs, capabilities: &[&str]) -> Result<Self> {
        let deadline = Instant::now() + WAIT;
        let stream = loop {
            match UnixStream::connect(&dirs.socket).await {
                Ok(stream) => break stream,
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(error) => return Err(error).context("the daemon never answered"),
            }
        };
        let (reader, mut writer) = stream.into_split();
        let hello = Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: String::new(),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let line = serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?;
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut window = Self {
            lines: BufReader::new(reader).lines(),
            writer,
            hello: Value::Null,
        };
        let answer = window.next().await?;
        ensure!(answer.get("hello").is_some(), "no hello first: {answer}");
        window.hello = answer["hello"].clone();
        Ok(window)
    }

    async fn next(&mut self) -> Result<Value> {
        let line = tokio::time::timeout(WAIT, self.lines.next_line())
            .await
            .context("waiting for a line")??
            .context("the daemon closed the connection")?;
        serde_json::from_str(&line).with_context(|| format!("decoding {line}"))
    }

    pub async fn call(&mut self, id: u64, request: Value) -> Result<Value> {
        let call = json!({"msg": {"call": {"id": id, "request": request}}});
        self.writer
            .write_all(format!("{call}\n").as_bytes())
            .await?;
        loop {
            let line = self.next().await?;
            if line["msg"]["reply"]["id"] == id {
                let outcome: Outcome =
                    serde_json::from_value(line["msg"]["reply"]["outcome"].clone())?;
                return match outcome {
                    Outcome::Ok(raw) => Ok(serde_json::from_str(raw.get())?),
                    Outcome::Refused(error) => bail!("call {id} failed: {error}"),
                };
            }
        }
    }
}

pub async fn started(dirs: &Dirs) -> Result<tokio::task::JoinHandle<Result<run::Stopped>>> {
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move {
            run::run_daemon(&dirs, river_pilot_harness::isolation::ToolIsolation::none()).await
        })
    };
    let deadline = Instant::now() + WAIT;
    while control::status(dirs)["running"] != true {
        if daemon.is_finished() {
            bail!("the daemon ended as it started: {:?}", daemon.await?);
        }
        ensure!(
            Instant::now() < deadline,
            "the daemon never started: {}",
            control::status(dirs)
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(daemon)
}

/// How the daemon stopped, once it has.
pub async fn stopped(
    daemon: tokio::task::JoinHandle<Result<run::Stopped>>,
) -> Result<run::Stopped> {
    tokio::time::timeout(WAIT, daemon)
        .await
        .context("the daemon's stop took over its wait: something held it up")??
}

/// A machine of its own for one test: its home, its daemon's directories, the fake `adb`'s
/// log, the record River Pilot keeps of the emulator it booted (for a window, unless the test names
/// other owners), and what that record says.
pub struct Machine {
    pub home: tempfile::TempDir,
    pub dirs: Dirs,
    pub log: PathBuf,
    pub record: PathBuf,
    pub booted: Value,
}

impl Machine {
    /// # Safety
    ///
    /// As `std::env::set_var`: call it first, before anything reads the environment.
    pub unsafe fn new() -> Result<Self> {
        let window = format!("pane:{}", uuid::Uuid::new_v4());
        // SAFETY: the caller's.
        unsafe { Self::owned_by(&[window.as_str()]) }
    }

    /// `new`, where River Pilot booted the emulator for `owners` (threads' ids, `pane:<uuid>`s).
    ///
    /// # Safety
    ///
    /// As `new`.
    pub unsafe fn owned_by(owners: &[&str]) -> Result<Self> {
        let home = tempfile::Builder::new().tempdir_in("/tmp")?;
        let config_dir = home.path().join("config");
        fs_err::create_dir_all(&config_dir)?;
        let runtime = home.path().join("run");
        fs_err::create_dir_all(&runtime)?;
        // SAFETY: the caller's; the daemon must not touch the user's directories.
        unsafe {
            common::seal(home.path());
            std::env::set_var("HOME", home.path());
            std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
            std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
            std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
            std::env::set_var("XDG_RUNTIME_DIR", &runtime);
            std::env::remove_var("ANDROID_HOME");
            std::env::remove_var("ANDROID_SDK_ROOT");
        }
        let dirs = Dirs::from_env()?;
        common::assert_isolated(&dirs, home.path());
        fs_err::create_dir_all(&dirs.root)?;
        fs_err::write(&dirs.config, "keepAwake = false\n")?;
        let log = fake_android(home.path(), &runtime)?;

        // River Pilot booted the emulator for its owners, in the boot it is in now. Not a thread:
        // the daemon's first sweep would let go for one this store does not have.
        let record = dirs.root.join(OWNED_FILE);
        let booted = json!({"devices": {DEVICE: {
            "owners": owners,
            "bootInstance": format!("android-pid:{}", std::process::id()),
        }}});
        fs_err::write(&record, serde_json::to_vec_pretty(&booted)?)?;
        fs_err::set_permissions(&record, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            home,
            dirs,
            log,
            record,
            booted,
        })
    }

    /// The record now; fails where the boot it names changed.
    pub fn saved(&self, what: &str) -> Result<Value> {
        ensure!(
            self.record.exists(),
            "{what} let go of the emulator River Pilot booted, to shut it down: the record of it is gone"
        );
        let record: Value = serde_json::from_slice(&fs_err::read(&self.record)?)?;
        ensure!(
            record["devices"][DEVICE]["bootInstance"]
                == self.booted["devices"][DEVICE]["bootInstance"],
            "{what}: the record of the boot changed: {record}"
        );
        Ok(record)
    }

    /// How `daemon` stopped, once it has, and that it shut no simulator down meanwhile:
    /// `what` names the stop.
    pub async fn stopped_shutting_nothing_down(
        &self,
        daemon: tokio::task::JoinHandle<Result<run::Stopped>>,
        what: &str,
    ) -> Result<run::Stopped> {
        let stopped = stopped(daemon).await;
        // Said first: a shutdown at the stop also holds the stop up past its wait.
        self.not_shut_down(what)?;
        stopped
    }

    /// Fails where the fake `adb` was asked to shut the emulator down.
    pub fn not_shut_down(&self, what: &str) -> Result<()> {
        ensure!(
            !adb(&self.log).contains("emu kill"),
            "{what} shut down the emulator: {}",
            adb(&self.log)
        );
        ensure!(
            self.saved(what)? == self.booted,
            "{what} changed the record: {}",
            self.saved(what)?
        );
        Ok(())
    }

    /// Announces process `pid` as the emulator, in place of this test's process, and records the
    /// boot River Pilot started as its: a shutdown then waits for that process alone to end, which
    /// `adb emu kill` makes it do.
    pub fn emulator_is(&mut self, pid: u32) -> Result<()> {
        let running = discovery(self.home.path(), &self.home.path().join("run"));
        let announced = running.join(format!("pid_{}.ini", std::process::id()));
        let ini = fs_err::read_to_string(&announced)?;
        fs_err::remove_file(&announced)?;
        fs_err::write(running.join(format!("pid_{pid}.ini")), ini)?;
        fs_err::write(self.home.path().join("emulator.pid"), pid.to_string())?;
        self.booted["devices"][DEVICE]["bootInstance"] = json!(format!("android-pid:{pid}"));
        fs_err::write(&self.record, serde_json::to_vec_pretty(&self.booted)?)?;
        Ok(())
    }

    /// A window of this version's: it reports what its pane shows.
    pub async fn window(&self) -> Result<Window> {
        Window::open(
            &self.dirs,
            &[
                river_pilot_core::session::HOSTS_CAPABILITY,
                LIFECYCLE_CAPABILITY,
            ],
        )
        .await
    }
}

/// Waits until `done`, at most `WAIT`; `what` names it for the failure.
pub async fn until(what: &str, done: impl Fn() -> bool) -> Result<()> {
    let deadline = Instant::now() + WAIT;
    while !done() {
        ensure!(Instant::now() < deadline, "never {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}
