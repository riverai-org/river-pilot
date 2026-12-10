use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use river_pilot_harness::environment::{GroupChild, Leftovers};
use sha2::Digest;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    time::timeout,
};
use tracing::debug;

pub use river_pilot_core::ssh::quote;

/// How long a transfer over ssh may move nothing before it gives up:
/// rsync's own I/O timeout for a move (either end gives up after this long
/// without any protocol traffic, checksum exchange included), and how long
/// ssh may accept no byte of an upload (`upload`). Neither bounds a whole
/// transfer: a slow link that keeps moving just takes longer.
pub const IDLE: Duration = Duration::from_secs(60);
/// Attempts in a row that get no further before a transfer gives up.
const RSYNC_ATTEMPTS: usize = 5;
const STDERR_TAIL: usize = 4096;
/// How long remaining ssh stderr is drained once the ssh/rsync process exits,
/// bounded because a daemon a script starts may keep stderr open.
pub(crate) const STDERR_DRAIN: Duration = Duration::from_millis(200);

pub fn sha256_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// How to reach one host over ssh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The host's name in River Pilot's config, used in messages.
    pub name: String,
    /// The ssh program, normally `ssh` from PATH.
    pub program: PathBuf,
    /// An ssh destination: an alias from `~/.ssh/config` or `user@host`.
    pub destination: String,
    pub forward_agent: bool,
    pub ssh_options: Vec<String>,
    /// Optional Iroh `river-pilot/ssh/1` tunnel (`-o ProxyCommand=… -o ProxyJump=none`).
    pub iroh_proxy: Option<river_pilot_core::link::IrohProxy>,
}

impl Target {
    /// How this machine reaches `host` over direct SSH only (never attaching
    /// an Iroh proxy). Used by `host_iroh_reach` for SSH-proven bootstrap.
    pub fn direct_for_host(host: &str) -> Result<Self> {
        river_pilot_core::config::validate_ssh_destination(host)?;
        let retired =
            river_pilot_core::config::retired_remote(&river_pilot_core::config::file(), host)?
                .unwrap_or_default();
        Ok(Self {
            name: host.to_owned(),
            program: std::env::var_os("RIVER_PILOT_SSH")
                .map(Into::into)
                .unwrap_or_else(|| "ssh".into()),
            destination: retired.destination.unwrap_or_else(|| host.to_owned()),
            forward_agent: false,
            ssh_options: retired.ssh_options,
            iroh_proxy: None,
        })
    }

    /// How this machine reaches `host`, an ssh destination, as its daemon's
    /// links do: `RIVER_PILOT_SSH` or `ssh`, with a retired remote's destination
    /// and options from `config.toml` when it names one, and an Iroh
    /// `ProxyCommand` when `iroh-hosts.toml` configures a `[[dial]]` route for
    /// `host` and the local daemon is running with Iroh ready.
    pub fn for_host(host: &str) -> Result<Self> {
        let mut target = Self::direct_for_host(host)?;
        let Ok(iroh_hosts) = river_pilot_core::iroh_hosts::IrohHosts::load() else {
            return Ok(target);
        };
        let Some(dial) = iroh_hosts.dial_for(host) else {
            return Ok(target);
        };
        let dirs = crate::Dirs::from_env().ok();
        let ready = dirs
            .as_ref()
            .and_then(|dirs| crate::hosts::local_daemon_iroh_ready(dirs).ok())
            .unwrap_or(false);
        if ready {
            let socket = dirs.as_ref().map(|dirs| dirs.socket.as_path());
            match river_pilot_core::ssh::iroh_proxy_command(&dial.endpoint, host, socket) {
                Ok(command) => {
                    target.iroh_proxy = Some(river_pilot_core::link::IrohProxy {
                        endpoint: dial.endpoint.clone(),
                        command,
                        fallback_ssh: dial.fallback_ssh,
                    });
                }
                Err(error) if !dial.fallback_ssh => return Err(error),
                Err(error) => {
                    debug!(
                        host,
                        error = %format!("{error:#}"),
                        "could not build iroh-proxy command; falling back to direct ssh"
                    );
                }
            }
        } else if !dial.fallback_ssh {
            bail!(
                "{host} is configured for Iroh without SSH fallback, and the local River Pilot daemon's Iroh endpoint is not ready"
            );
        }
        Ok(target)
    }

    /// Returns a copy of `self` without its Iroh proxy (for direct-SSH fallback).
    pub fn without_iroh(&self) -> Self {
        Self {
            iroh_proxy: None,
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Uploading {
        sent: u64,
        total: u64,
    },
    Disconnected(String),
    /// A line ssh, or the command it runs, wrote to stderr: a login check
    /// such as Tailscale SSH's prints its URL here and waits.
    Message(String),
}

/// One platform's build of a binary River Pilot ships for other hosts.
#[derive(Clone, Debug)]
pub struct Build {
    pub platform: String,
    pub path: PathBuf,
    /// The first 16 hex digits of the file's SHA-256; the install directory
    /// on the remote is named after it.
    pub hash: String,
    pub size: u64,
}

/// The builds of one binary found under `<binaries>/<platform>/<name>`.
pub struct Builds {
    name: String,
    builds: Vec<Build>,
}

impl Builds {
    pub fn scan(binaries: &Path, name: &str) -> Result<Self> {
        let mut builds = Vec::new();
        for platform in [
            "linux-x86_64",
            "linux-aarch64",
            "linux-riscv64",
            "darwin-aarch64",
        ] {
            let path = binaries.join(platform).join(name);
            let bytes = match fs_err::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            builds.push(Build {
                platform: platform.to_owned(),
                hash: sha256_hex(&bytes)[..16].to_owned(),
                size: bytes.len() as u64,
                path,
            });
        }
        if builds.is_empty() {
            bail!("no {name} binaries in {}", binaries.display());
        }
        Ok(Self {
            name: name.to_owned(),
            builds,
        })
    }

    pub fn names(&self) -> String {
        self.builds
            .iter()
            .map(|build| build.platform.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn get(&self, platform: &str) -> Result<&Build> {
        self.builds
            .iter()
            .find(|build| build.platform == platform)
            .with_context(|| format!("no {} build for {platform}", self.name))
    }

    /// Shell that sets `p` to the remote's platform name and `h` to the
    /// hash of the build for it, or prints `RIVER_PILOT_UNSUPPORTED` and exits.
    pub fn platform_case(&self) -> String {
        let mut cases = String::new();
        for build in &self.builds {
            let pattern = match build.platform.as_str() {
                "linux-x86_64" => "Linux-x86_64|Linux-amd64",
                "linux-aarch64" => "Linux-aarch64|Linux-arm64",
                "linux-riscv64" => "Linux-riscv64",
                "darwin-aarch64" => "Darwin-arm64|Darwin-aarch64",
                other => unreachable!("unknown platform {other}"),
            };
            cases.push_str(&format!(
                "{pattern}) p={}; h={};;\n",
                build.platform, build.hash
            ));
        }
        format!(
            r#"u="$(uname -s)-$(uname -m)"
case "$u" in
{cases}*) echo "RIVER_PILOT_UNSUPPORTED $u"; exit 0;;
esac
"#
        )
    }
}

/// Runs `script` with `sh -c` on the target over ssh, with every pipe open,
/// whatever the target's login shell (`river_pilot_core::ssh::remote`).
/// A script built with `river_pilot_core::ssh::ready` says on stdout when it
/// starts (`read_ready`). ssh runs in a group of its own whose leader alone
/// is ever signalled (`Leftovers::Shared`): a shared master it made, which
/// the user's ssh configuration may ask for, carries its connection over a
/// proxy in that group. Given up on, ssh is asked to stop: once connected,
/// it passes that on to a proxy of its own; while it connects or signs in,
/// it ends at once, and a proxy of its own runs on until its connection
/// ends, as a killed ssh's would.
pub async fn ssh(target: &Target, script: &str) -> Result<GroupChild> {
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: ssh runs a script on a host for install and move, with every pipe open, in batch mode so it never prompts, in a group of its own that `GroupChild::adopt` owns, whose leader alone it ever signals (`Leftovers::Shared`)"
    )]
    let mut command = river_pilot_harness::environment::command(&target.program)
        .await
        .with_context(|| format!("loading SSH environment for {}", target.name))?;
    if target.iroh_proxy.is_some() {
        // OpenSSH runs `ProxyCommand` via `$SHELL -c`: force POSIX `/bin/sh` so
        // non-POSIX login shells (like `fish`) interpret POSIX single quotes.
        command.env("SHELL", "/bin/sh");
    }
    command
        .args(ssh_options_for_exec(target).await)
        .arg("--")
        .arg(&target.destination)
        .arg(river_pilot_core::ssh::remote(script))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    debug!(remote = %target.name, destination = %target.destination, "starting ssh");
    let mut command = command.into_std();
    river_pilot_harness::environment::own_group(&mut command);
    GroupChild::adopt(command, Leftovers::Shared)
        .with_context(|| format!("starting {} for {}", target.program.display(), target.name))
}

/// Reads `stdout` up to the line `river_pilot_core::ssh::READY`, returning
/// `(saw_ready, lines_before)`. `saw_ready` is `false` if stdout closed before
/// the remote script ran (e.g. ssh or its ProxyCommand failed).
pub(crate) async fn read_ready_flag(
    stdout: &mut BufReader<tokio::process::ChildStdout>,
) -> Result<(bool, String)> {
    let mut before = String::new();
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line).await? == 0 {
            return Ok((false, before));
        }
        match line.trim_end_matches(['\r', '\n']) {
            river_pilot_core::ssh::READY => return Ok((true, before)),
            "" => {}
            _ => before.push_str(&line),
        }
    }
}

/// Reads `stdout` up to the line `river_pilot_core::ssh::READY`, which says the
/// script runs on the host: what ssh's setup took is behind it, so a
/// deadline on the script may start. Returns the lines before it (a login
/// file's chatter) but the blank ones, or everything to the end when none
/// came.
pub async fn read_ready(stdout: &mut BufReader<tokio::process::ChildStdout>) -> Result<String> {
    Ok(read_ready_flag(stdout).await?.1)
}

/// The options every ssh to a target runs with, before its destination:
/// River Pilot's shared ones (`river_pilot_core::ssh::options`, which leave out
/// `ConnectTimeout` when the user's configuration sets one), then these.
async fn ssh_options(target: &Target) -> Vec<String> {
    let leading = river_pilot_core::ssh::options(
        target.program.as_os_str(),
        &target.ssh_options,
        &target.destination,
    )
    .await;
    options_after(target, leading)
}

/// `ssh_options`, placing `-o ProxyCommand=… -o ProxyJump=none` FIRST (ahead
/// of `target.ssh_options`, matching OpenSSH's first-option-wins precedence)
/// when `target` uses an Iroh proxy.
async fn ssh_options_for_exec(target: &Target) -> Vec<String> {
    let mut options = Vec::new();
    if let Some(proxy) = &target.iroh_proxy {
        options.extend([
            "-o".to_owned(),
            format!("ProxyCommand={}", proxy.command),
            "-o".to_owned(),
            "ProxyJump=none".to_owned(),
            "-o".to_owned(),
            "ControlMaster=no".to_owned(),
            "-o".to_owned(),
            "ControlPath=none".to_owned(),
        ]);
    }
    options.extend(ssh_options(target).await);
    options
}

/// `leading`, then the options of an ssh to a target, its user's own last.
fn options_after(target: &Target, leading: Vec<String>) -> Vec<String> {
    let mut options = leading;
    options.extend(
        [
            "-o",
            "ServerAliveInterval=10",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            if target.forward_agent {
                "ForwardAgent=yes"
            } else {
                "ForwardAgent=no"
            },
        ]
        .map(str::to_owned),
    );
    options.extend(target.ssh_options.iter().cloned());
    options
}

/// The shell expression for the daemon's data directory on a host, as
/// `Dirs::from_env` resolves it: `RIVER_PILOT_DATA_DIR`, else `$XDG_DATA_HOME/river-pilot`,
/// else `~/.local/share/river-pilot`.
pub const DATA_ROOT: &str =
    "${RIVER_PILOT_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/river-pilot}";

/// Flavor-aware shell expression for the daemon's data directory on a remote host.
pub fn data_root() -> String {
    let slug = river_pilot_core::flavor::current().installer.slug;
    format!("${{RIVER_PILOT_DATA_DIR:-${{XDG_DATA_HOME:-$HOME/.local/share}}/{slug}}}")
}

/// Streams `build` over ssh into `<root>/<directory>/<hash>/<name>`, where
/// `root` is a shell expression the host expands, such as `DATA_ROOT`.
/// The remote writes to `.upload.$$` beside it and renames only after the
/// size and SHA-256 match, so an interrupted upload leaves nothing in place
/// and the next probe uploads again. Gives up once the transfer has made no
/// progress for `IDLE` after the script started: ssh taking no byte, and
/// the host reporting no more bytes received. ssh's setup before that, a
/// slow link that keeps moving, and the host's own checks after it, take
/// as long as they take. Returns the bytes sent.
pub async fn upload(
    target: &Target,
    build: &Build,
    root: &str,
    directory: &str,
    mode: &str,
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<u64> {
    upload_within(
        target,
        build,
        root,
        directory,
        mode,
        IDLE,
        &|| true,
        progress,
    )
    .await
}

/// `upload`, asking `rename` once the host has the whole build and checked
/// it whether it may go in place: when it answers `false`, it does not, the
/// partial file goes with ssh, and the upload fails as canceled. A caller
/// that may stop an upload claims its end there (`host_install::Stoppable`).
pub async fn upload_unless_stopped(
    target: &Target,
    build: &Build,
    root: &str,
    directory: &str,
    mode: &str,
    rename: &(dyn Fn() -> bool + Send + Sync),
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<u64> {
    upload_within(target, build, root, directory, mode, IDLE, rename, progress).await
}

/// The line the upload script prints with the bytes the host has received.
const RECEIVED: &str = "RIVER_PILOT_RECEIVED";
/// The line the upload script prints once it has received the whole build,
/// before it checks it.
const RECEIVED_ALL: &str = "RIVER_PILOT_RECEIVED_ALL";
/// The line the upload script prints once it has checked the build, before
/// it asks whether to put it in place.
const VERIFIED: &str = "RIVER_PILOT_VERIFIED";
/// The line that tells the upload script to put the build in place.
const RENAME: &str = "rename";

/// `upload_unless_stopped`, giving up after `idle` without progress.
#[allow(clippy::too_many_arguments)]
pub async fn upload_within(
    target: &Target,
    build: &Build,
    root: &str,
    directory: &str,
    mode: &str,
    idle: Duration,
    rename: &(dyn Fn() -> bool + Send + Sync),
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<u64> {
    let name = build
        .path
        .file_name()
        .context("build path has no file name")?
        .to_string_lossy();
    // `head` takes exactly the build, through fd 3 (a background job's own
    // stdin is /dev/null), as its own process the exit trap can end. A
    // reporter beside it prints the bytes on disk each second: once ssh
    // holds the last of the build, those reports are the only sign the
    // host still takes it. The second is how often it reports, not a
    // limit: nothing waits on one report. (A test's idle bound shorter than
    // four seconds has it report four times in one.) Its `sleep` holds
    // neither of ssh's pipes, and it ends on its own once the partial file
    // or the script is gone. It is stopped with SIGKILL, which runs no
    // handler: a job just forked still holds the script's traps, and a
    // TERM then could run its exit trap, removing the build, or be lost,
    // leaving the reporter holding ssh's stdout. Once the host has it all, the transfer is
    // over and so is its idle bound: the host's own checks take what they
    // take there, ending, as the upload does, with its caller or with ssh,
    // should the connection die. Then the script asks on stdin whether to
    // put the build in place, and does so only on `RENAME`. However the
    // script ends otherwise, its partial file goes.
    let beat = Duration::from_secs(1).min(idle / 4).as_secs_f32();
    let script = format!(
        r#"set -e
d="{root}/{directory}/{hash}"
mkdir -p "$d"
t="$d/.upload.$$"
r=
w=
trap 'for p in $w $r; do kill -9 "$p" 2>/dev/null || true; done; rm -f "$t"' EXIT
trap 'exit 1' HUP INT TERM PIPE
( umask 077; : > "$t" )
( while [ -e "$t" ] && kill -0 $$ 2>/dev/null; do echo "{RECEIVED} $(wc -c < "$t" 2>/dev/null | tr -d ' ')"; sleep {beat} >/dev/null 2>&1; done ) &
r=$!
exec 3<&0
head -c {size} <&3 > "$t" &
w=$!
exec 3<&-
wait "$w"
w=
kill -9 "$r" 2>/dev/null || true
wait "$r" 2>/dev/null || true
r=
echo {RECEIVED_ALL}
s=$(wc -c < "$t" | tr -d ' ')
if [ "$s" != "{size}" ]; then echo "upload truncated: $s of {size} bytes" >&2; exit 1; fi
h=$( (sha256sum "$t" 2>/dev/null || shasum -a 256 "$t") | cut -c1-16)
if [ "$h" != "{hash}" ]; then echo "upload corrupted: sha256 $h, expected {hash}" >&2; exit 1; fi
chmod {mode} "$t"
echo {VERIFIED}
answer=
read -r answer || true
if [ "$answer" != {RENAME} ]; then echo "upload canceled" >&2; exit 1; fi
mv -f "$t" "$d/{name}"
"#,
        hash = build.hash,
        size = build.size,
    );
    let mut active_target = target.clone();
    let (mut child, stderr, stdin, mut stdout) = loop {
        let mut child = ssh(&active_target, &river_pilot_core::ssh::ready(&script)).await?;
        let stderr = Arc::new(Mutex::new(String::new()));
        let auth_or_host_key = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stderr_task = tail_stderr_task(
            &active_target.name,
            child.take_stderr(),
            stderr.clone(),
            Some(auth_or_host_key.clone()),
        );
        let stdin = child.take_stdin().context("ssh stdin is not piped")?;
        let mut stdout = BufReader::new(child.take_stdout().context("ssh stdout is not piped")?);
        progress(Progress::Uploading {
            sent: 0,
            total: build.size,
        });
        // The idle bound starts once the script runs: ssh's own setup is
        // behind its `READY`. An ssh that fails before `READY` over Iroh with
        // `fallback_ssh = true` has uploaded zero bytes, so fall back cleanly
        // to direct SSH once — unless stderr indicates an SSH host-key or
        // authentication error, which must never silently fall back.
        let (saw_ready, _) = read_ready_flag(&mut stdout)
            .await
            .with_context(|| format!("uploading {name} to {}", active_target.name))?;
        if !saw_ready && active_target.iroh_proxy.is_some() {
            drop(stdin);
            let status = child
                .wait()
                .await
                .with_context(|| format!("uploading {name} to {}", active_target.name))?;
            if let Some(task) = stderr_task {
                let _ = timeout(STDERR_DRAIN, task).await;
            }
            let stderr_text = stderr.lock().clone();
            let saw_auth_or_host_key = auth_or_host_key.load(std::sync::atomic::Ordering::Acquire)
                || river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&stderr_text);
            if status.code() == Some(255)
                && !saw_auth_or_host_key
                && active_target
                    .iroh_proxy
                    .as_ref()
                    .is_some_and(|proxy| proxy.fallback_ssh)
            {
                debug!(
                    remote = %target.name,
                    "upload over Iroh ended before READY; falling back to direct ssh"
                );
                active_target = active_target.without_iroh();
                continue;
            }
            bail!(
                "uploading {name} to {}: the remote rejected the upload ({status}): {}",
                active_target.name,
                stderr_text.trim()
            );
        }
        break (child, stderr, stdin, stdout);
    };
    let mut file = fs_err::tokio::File::open(&build.path).await?;
    let sent = std::sync::atomic::AtomicU64::new(0);
    let moved = Mutex::new(tokio::time::Instant::now());
    // Set once the host has the whole build and checked it; rung then, or
    // when the script's output ends without it.
    let verified = std::sync::atomic::AtomicBool::new(false);
    // Set once the host has the whole build: the transfer, and its idle
    // bound, are over.
    let received_all = std::sync::atomic::AtomicBool::new(false);
    let answer = tokio::sync::Notify::new();
    let refused = std::sync::atomic::AtomicBool::new(false);
    let writing = async {
        // Owned here, so the host sees its stdin end once it has its answer.
        let mut stdin = stdin;
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let read = file.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            let mut left = &buffer[..read];
            while !left.is_empty() {
                let wrote = stdin.write(left).await?;
                if wrote == 0 {
                    return Err(std::io::ErrorKind::WriteZero.into());
                }
                *moved.lock() = tokio::time::Instant::now();
                left = &left[wrote..];
                let sent = sent.fetch_add(wrote as u64, std::sync::atomic::Ordering::Relaxed)
                    + wrote as u64;
                progress(Progress::Uploading {
                    sent,
                    total: build.size,
                });
            }
        }
        answer.notified().await;
        if verified.load(std::sync::atomic::Ordering::SeqCst) {
            if rename() {
                stdin.write_all(format!("{RENAME}\n").as_bytes()).await?;
            } else {
                refused.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        stdin.shutdown().await
    };
    let receiving = async {
        let mut received = 0u64;
        let mut line = String::new();
        let read = async {
            while stdout.read_line(&mut line).await? > 0 {
                // At the end of the line: a reporter killed mid-write may
                // have left the start of one before it.
                if line.trim().ends_with(RECEIVED_ALL) {
                    received_all.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if line.trim().ends_with(VERIFIED) {
                    verified.store(true, std::sync::atomic::Ordering::SeqCst);
                    answer.notify_one();
                }
                if let Some(bytes) = line
                    .trim()
                    .strip_prefix(RECEIVED)
                    .and_then(|bytes| bytes.trim().parse::<u64>().ok())
                    && bytes > received
                {
                    received = bytes;
                    *moved.lock() = tokio::time::Instant::now();
                }
                line.clear();
            }
            std::io::Result::Ok(())
        }
        .await;
        // An end without `VERIFIED` answers nothing; one with it was rung.
        if !verified.load(std::sync::atomic::Ordering::SeqCst) {
            answer.notify_one();
        }
        read
    };
    // Its time is up only once the progress already waiting is read: a
    // daemon stopped and let go (Ctrl-Z, a debugger), or not run for longer
    // than `idle`, wakes with the timer due and the host's reports of what
    // it received, `RECEIVED_ALL` among them, still unread in the pipe. So
    // past the bound it yields once, the reader, polled first (`biased`),
    // takes what is there, and the bound is looked at again from the top.
    let stalled = async {
        let mut looked = false;
        loop {
            if received_all.load(std::sync::atomic::Ordering::SeqCst) {
                return std::future::pending().await;
            }
            let until = *moved.lock() + idle;
            if tokio::time::Instant::now() >= until {
                if looked {
                    return;
                }
                looked = true;
                tokio::task::yield_now().await;
                continue;
            }
            looked = false;
            tokio::time::sleep_until(until).await;
        }
    };
    let finished = async {
        let (written, _) = tokio::join!(writing, receiving);
        if refused.load(std::sync::atomic::Ordering::SeqCst) {
            // Its stdin ended without `RENAME`: the script drops its partial
            // file, and so does it once ssh is gone, which nothing waits for.
            return (written, None);
        }
        (written, Some(child.wait().await))
    };
    let finished = tokio::select! {
        biased;
        finished = finished => Some(finished),
        // Outside tokio's budget of work per task: a reader polled first
        // that never runs out of lines (a host that writes and takes
        // nothing) would use it all, and the bound's sleep would never end.
        () = tokio::task::unconstrained(stalled) => None,
    };
    // Given up on, stalled or canceled, ssh is asked alone to stop as it is
    // dropped, on the way out, and reaped when it exits, on a thread of its
    // own (`Leftovers::Shared`): nothing here waits for it.
    let Some((written, status)) = finished else {
        bail!(
            "uploading {name} to {}: it made no progress for {idle:?}, after {} of {} bytes",
            target.name,
            sent.load(std::sync::atomic::Ordering::Relaxed),
            build.size
        );
    };
    let Some(status) = status else {
        bail!("uploading {name} to {} was canceled", target.name);
    };
    let status = status?;
    if !status.success() {
        bail!(
            "uploading {name} to {}: the remote rejected the upload ({status}): {}",
            target.name,
            stderr.lock().trim()
        );
    }
    written.with_context(|| format!("uploading {name} to {}: writing to ssh", target.name))?;
    debug!(remote = %target.name, platform = %build.platform, "uploaded {name}");
    Ok(sent.into_inner())
}

/// Which way `rsync` copies a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

/// Fails unless this machine has a working `rsync`.
pub async fn local_rsync() -> Result<()> {
    // In a process group of its own, which ends with it past the limit.
    let mut command = river_pilot_harness::environment::grouped("rsync").await?;
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let output = command
        .output(
            Some(Duration::from_secs(10)),
            river_pilot_harness::environment::Leftovers::Kill,
        )
        .await;
    match output {
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            bail!("`rsync --version` took longer than 10s")
        }
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => bail!("`rsync --version` failed ({})", output.status),
        Err(error) => Err(error).context(
            "rsync is not installed on this machine; it ships with macOS, or install it with `brew install rsync`",
        ),
    }
}

/// Copies one file between `local` and the absolute path `remote` on the
/// target with `rsync --partial` over ssh, using flags both rsync 3 and
/// macOS's openrsync accept. rsync verifies the whole file's checksum, and
/// a retry uses what `--partial` kept as the basis, so it sends only what is
/// missing; a destination that already matches is skipped. rsync gives up
/// after `io_timeout` without protocol traffic. openrsync, the rsync macOS
/// ships, then logs the timeout and waits on ssh forever, so an rsync that
/// has reported an error (`is_rsync_error`) and neither moved bytes nor
/// exited for half of `io_timeout` since is killed. An attempt cut either way, or by a lost
/// connection, is retried until `RSYNC_ATTEMPTS` attempts in a row get no
/// further. There is no total deadline: a slow link that keeps moving just
/// takes longer. `progress` gets the byte count rsync reports.
pub async fn rsync(
    target: &Target,
    direction: Direction,
    local: &Path,
    remote: &str,
    total: u64,
    io_timeout: Duration,
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<()> {
    check_rsync_path(target, remote)?;
    let (_, host) = rsync_destination(target)?;
    let remote = format!("{host}:{remote}");
    let (source, destination) = match direction {
        Direction::Upload => (local.as_os_str().to_owned(), remote.into()),
        Direction::Download => (remote.into(), local.as_os_str().to_owned()),
    };
    let mut active_target = target.clone();
    let mut best = 0u64;
    let mut stuck = 0usize;
    loop {
        let reached = Mutex::new(0u64);
        let attempt = rsync_once(
            &active_target,
            &source,
            &destination,
            io_timeout,
            &|sent| {
                *reached.lock() = sent;
                progress(Progress::Uploading { sent, total });
            },
            &|line| progress(Progress::Message(line)),
        )
        .await?;
        let Some(failure) = attempt else {
            return Ok(());
        };
        if failure.auth_or_host_key {
            bail!("rsync with {} failed: {}", target.name, failure.reason);
        }
        let reason = failure.reason;
        let reached = *reached.lock();
        // If an Iroh-proxied rsync failed to connect (exit 255) before moving
        // any bytes and fallbackSsh is enabled (and not due to an SSH host-key
        // or authentication failure), fall back to direct SSH cleanly.
        if reached == 0
            && best == 0
            && reason.contains("rsync exit 255")
            && active_target
                .iroh_proxy
                .as_ref()
                .is_some_and(|proxy| proxy.fallback_ssh)
        {
            debug!(
                remote = %target.name,
                %reason,
                "rsync over Iroh failed before moving bytes; falling back to direct ssh"
            );
            active_target = active_target.without_iroh();
            continue;
        }
        if reached > best {
            best = reached;
            stuck = 0;
        } else {
            stuck += 1;
        }
        if stuck >= RSYNC_ATTEMPTS {
            bail!(
                "rsync with {} got no further in {RSYNC_ATTEMPTS} attempts in a row: {reason}",
                target.name
            );
        }
        debug!(remote = %target.name, best, stuck, "rsync interrupted, resuming: {reason}");
        progress(Progress::Disconnected(reason));
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Fails unless `path` is absolute and safe to pass through the remote
/// shell unquoted, as rsync does with a remote path.
pub fn check_rsync_path(target: &Target, path: &str) -> Result<()> {
    if path.starts_with('/')
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._+-@".contains(&byte))
    {
        return Ok(());
    }
    bail!(
        "the path {path:?} on {} is not an absolute path rsync can pass through the remote shell unquoted; use a data directory of letters, digits and /._+-@",
        target.name
    )
}

/// Splits `-F <file>` / `-F<file>` options out of `options`, returning
/// `(last_user_config_file, remaining_options)` matching OpenSSH's
/// last-`-F`-wins semantics so `TempIrohSshConfig` can `Include` only the
/// winning user `-F` file without OpenSSH overriding the generated Iroh config.
fn split_user_ssh_configs(options: &[String]) -> (Option<String>, Vec<String>) {
    let mut last_config = None;
    let mut rest = Vec::with_capacity(options.len());
    let mut iter = options.iter();
    while let Some(arg) = iter.next() {
        if arg == "-F" {
            if let Some(path) = iter.next() {
                last_config = Some(path.clone());
            }
        } else if let Some(path) = arg.strip_prefix("-F")
            && !path.is_empty()
        {
            last_config = Some(path.to_owned());
        } else {
            rest.push(arg.clone());
        }
    }
    (last_config, rest)
}

/// Resolves a user `-F <path>` value against `std::env::current_dir()` when
/// relative, because OpenSSH `Include` resolves relative paths under `~/.ssh`
/// whereas `-F` resolves them against the caller's working directory.
fn resolve_user_ssh_config_path(cfg: &str) -> Result<String> {
    if Path::new(cfg).is_absolute() || cfg.starts_with("~/") || cfg == "~" {
        return Ok(cfg.to_owned());
    }
    let abs = std::env::current_dir()
        .context("resolving relative ssh -F config path")?
        .join(cfg);
    abs.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("SSH config path {} is not valid UTF-8", abs.display()))
}

/// Temporary private OpenSSH config file (`-F <path>`) used so `rsync -e`
/// can apply an Iroh `ProxyCommand` without introducing whitespace into
/// rsync's word-split `-e` string.
struct TempIrohSshConfig {
    path: PathBuf,
}

impl TempIrohSshConfig {
    fn create(
        proxy: &river_pilot_core::link::IrohProxy,
        user_config: Option<&str>,
    ) -> Result<Self> {
        use std::io::Write;
        if proxy.command.chars().any(char::is_control) {
            bail!("Iroh ProxyCommand must not contain control characters or newlines");
        }
        let resolved_user_config = match user_config {
            None => None,
            Some(cfg) if cfg.eq_ignore_ascii_case("none") => Some(String::new()),
            Some(cfg) => {
                if cfg.is_empty()
                    || cfg.chars().any(char::is_control)
                    || cfg.contains('"')
                    || cfg.ends_with('\\')
                {
                    bail!("SSH config path {cfg:?} contains disallowed characters");
                }
                let resolved = resolve_user_ssh_config_path(cfg)?;
                if resolved.is_empty()
                    || resolved.chars().any(char::is_control)
                    || resolved.contains('"')
                    || resolved.ends_with('\\')
                {
                    bail!("SSH config path {resolved:?} contains disallowed characters");
                }
                Some(resolved)
            }
        };
        let path = std::env::temp_dir().join(format!(
            "river-pilot-iroh-ssh-{}.conf",
            uuid::Uuid::new_v4()
        ));
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .with_context(|| format!("creating {}", path.display()))?
        };
        #[cfg(windows)]
        let mut file = river_pilot_installer::ipc::UserOnlySecurity::for_private_path()
            .and_then(|sec| sec.create_new_file(&path))
            .with_context(|| format!("creating {}", path.display()))?;
        writeln!(file, "ProxyCommand {}", proxy.command)?;
        writeln!(file, "ProxyJump none")?;
        writeln!(file, "ControlMaster no")?;
        writeln!(file, "ControlPath none")?;
        match resolved_user_config.as_deref() {
            None => {
                writeln!(file, "Include ~/.ssh/config")?;
                writeln!(file, "Include /etc/ssh/ssh_config")?;
            }
            Some("") => {
                // OpenSSH `-F none` disables reading any user or system config file.
            }
            Some(cfg) => {
                writeln!(file, "Include \"{cfg}\"")?;
            }
        }
        file.flush()?;
        Ok(Self { path })
    }
}

impl Drop for TempIrohSshConfig {
    fn drop(&mut self) {
        let _ = fs_err::remove_file(&self.path);
    }
}

struct RsyncFailure {
    reason: String,
    auth_or_host_key: bool,
}

struct RsyncStreamResult {
    status: Option<std::process::ExitStatus>,
    tail: Vec<String>,
    saw_auth_or_host_key: bool,
}

fn consume_rsync_progress(
    chunk: &[u8],
    line: &mut Vec<u8>,
    last: &mut Option<u64>,
    progress: &(dyn Fn(u64) + Send + Sync),
) -> bool {
    let mut advanced = false;
    for &byte in chunk {
        if byte != b'\r' && byte != b'\n' {
            line.push(byte);
            continue;
        }
        if let Some(sent) = parse_progress(&String::from_utf8_lossy(line))
            && *last != Some(sent)
        {
            *last = Some(sent);
            progress(sent);
            advanced = true;
        }
        line.clear();
    }
    advanced
}

fn flush_rsync_progress(
    line: &mut Vec<u8>,
    last: &mut Option<u64>,
    progress: &(dyn Fn(u64) + Send + Sync),
) {
    if !line.is_empty()
        && let Some(sent) = parse_progress(&String::from_utf8_lossy(line))
        && *last != Some(sent)
    {
        *last = Some(sent);
        progress(sent);
    }
    line.clear();
}

/// Reads rsync's `stdout` progress and `stderr` diagnostics alongside `wait`
/// until either `wait` resolves or rsync stays silent for `hang` after an
/// rsync error diagnostic. Once `wait` resolves, drains any remaining buffered
/// `stdout` and `stderr` concurrently up to `STDERR_DRAIN` so progress lines
/// written right before exit are never dropped when `wait` wins `select!`.
async fn read_rsync_streams<O, E, W>(
    target_name: &str,
    mut stdout: O,
    stderr: E,
    wait: W,
    hang: Duration,
    progress: &(dyn Fn(u64) + Send + Sync),
    messages: &(dyn Fn(String) + Send + Sync),
) -> Result<RsyncStreamResult>
where
    O: tokio::io::AsyncRead + Unpin,
    E: tokio::io::AsyncRead + Unpin,
    W: std::future::Future<Output = std::io::Result<std::process::ExitStatus>>,
{
    let mut errors = BufReader::new(stderr).lines();
    let mut tail = Vec::new();
    let mut saw_auth_or_host_key = false;
    let mut buffer = [0u8; 4096];
    let mut line = Vec::new();
    let mut last = None;
    let mut errored_at = None;
    let mut eof = false;
    let mut errors_eof = false;
    let mut wait = std::pin::pin!(wait);
    let status = loop {
        tokio::select! {
            error = errors.next_line(), if !errors_eof => {
                match error.context("reading rsync's errors")? {
                    Some(error) => {
                        debug!(remote = %target_name, "rsync: {error}");
                        messages(error.clone());
                        if river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&error) {
                            saw_auth_or_host_key = true;
                        }
                        if is_rsync_error(&error) {
                            errored_at = Some(tokio::time::Instant::now());
                        }
                        tail.push(error);
                        if tail.len() > 10 {
                            tail.remove(0);
                        }
                    }
                    None => errors_eof = true,
                }
            }
            read = stdout.read(&mut buffer), if !eof => {
                let read = read.context("reading rsync's progress")?;
                if read == 0 {
                    flush_rsync_progress(&mut line, &mut last, progress);
                    eof = true;
                } else if consume_rsync_progress(&buffer[..read], &mut line, &mut last, progress) {
                    errored_at = None;
                }
            }
            status = &mut wait => {
                break Some(status.context("waiting for rsync")?);
            }
            () = tokio::time::sleep_until(errored_at.unwrap_or_else(tokio::time::Instant::now) + hang), if errored_at.is_some() => {
                break None;
            }
        }
    };
    if status.is_some() && (!eof || !errors_eof) {
        let drain_stdout = async {
            if eof {
                return;
            }
            while let Ok(read) = stdout.read(&mut buffer).await {
                if read == 0 {
                    flush_rsync_progress(&mut line, &mut last, progress);
                    break;
                }
                consume_rsync_progress(&buffer[..read], &mut line, &mut last, progress);
            }
        };
        let drain_stderr = async {
            if errors_eof {
                return;
            }
            while let Ok(Some(error)) = errors.next_line().await {
                debug!(remote = %target_name, "rsync: {error}");
                messages(error.clone());
                if river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&error) {
                    saw_auth_or_host_key = true;
                }
                tail.push(error);
                if tail.len() > 10 {
                    tail.remove(0);
                }
            }
        };
        let _ = timeout(STDERR_DRAIN, async {
            tokio::join!(drain_stdout, drain_stderr);
        })
        .await;
    }
    Ok(RsyncStreamResult {
        status,
        tail,
        saw_auth_or_host_key,
    })
}

/// One rsync run. Returns `None` when it finished, the failure details when it
/// was cut in a way a retry can resume (or with `auth_or_host_key = true` when
/// SSH rejected the host key or credentials), and an error otherwise.
async fn rsync_once(
    target: &Target,
    source: &std::ffi::OsStr,
    destination: &std::ffi::OsStr,
    io_timeout: Duration,
    progress: &(dyn Fn(u64) + Send + Sync),
    messages: &(dyn Fn(String) + Send + Sync),
) -> Result<Option<RsyncFailure>> {
    let (user_config, _) = split_user_ssh_configs(&target.ssh_options);
    let iroh_config = match &target.iroh_proxy {
        Some(proxy) => {
            let cfg = TempIrohSshConfig::create(proxy, user_config.as_deref())?;
            if cfg.path.to_string_lossy().contains(char::is_whitespace) {
                if proxy.fallback_ssh {
                    None
                } else {
                    bail!(
                        "temporary ssh config path {} contains whitespace; rsync cannot pass it for {}",
                        cfg.path.display(),
                        target.name
                    );
                }
            } else {
                Some(cfg)
            }
        }
        None => None,
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "run to completion: rsync copies to a host for install and move, in a group of its own that `GroupChild::adopt` owns and ends with it; its ssh runs in batch mode"
    )]
    let mut command = river_pilot_harness::environment::command("rsync").await?;
    if iroh_config.is_some() {
        // Ensure OpenSSH executes the temp config's `ProxyCommand` under POSIX
        // `/bin/sh` even when the user's login shell is `fish` or `csh`.
        command.env("SHELL", "/bin/sh");
    }
    command
        .args(["--partial", "--times", "--progress"])
        .arg(format!("--timeout={}", io_timeout.as_secs().max(1)))
        .arg("-e")
        .arg(ssh_command_with(target, iroh_config.as_ref().map(|cfg| cfg.path.as_path())).await?)
        .arg("--")
        .arg(source)
        .arg(destination)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    debug!(remote = %target.name, ?source, ?destination, "starting rsync");
    // rsync and its ssh in a group of their own, which `river_pilot_process` owns
    // and ends: dropped, as when the caller gives up, the group is killed
    // until it is empty, then rsync reaped.
    let mut child = GroupChild::adopt(command.into_std(), Leftovers::Kill)
        .context("starting rsync; it ships with macOS, or install it with `brew install rsync`")?;
    let stdout = child.take_stdout().context("rsync stdout is not piped")?;
    let stderr = child.take_stderr().context("rsync stderr is not piped")?;
    let hang = io_timeout / 2;
    let signaller = child.signaller();
    let RsyncStreamResult {
        status,
        tail,
        saw_auth_or_host_key,
    } = read_rsync_streams(
        &target.name,
        stdout,
        stderr,
        child.wait(),
        hang,
        progress,
        messages,
    )
    .await?;
    let Some(status) = status else {
        // SIGTERM first, and a moment for rsync to leave by itself, then the
        // group ended, rsync and its ssh killed until none is left, and rsync
        // reaped (`GroupChild::end`).
        signaller.send(river_pilot_harness::environment::SIGTERM);
        let _ = timeout(Duration::from_secs(10), child.wait()).await;
        let _ = child.end().await;
        return Ok(Some(RsyncFailure {
            reason: format!(
                "rsync reported an error and then hung for {}s: {}",
                hang.as_secs(),
                tail.last().map_or("", String::as_str)
            ),
            auth_or_host_key: saw_auth_or_host_key,
        }));
    };
    if status.success() {
        return Ok(None);
    }
    let tail = tail.join("\n");
    let Some(code) = status.code() else {
        bail!("rsync with {} was killed ({status}): {tail}", target.name);
    };
    let meaning = match code {
        10 => "socket I/O error",
        12 => "the connection broke",
        30 => "no data moved within the I/O timeout",
        35 => "timed out waiting for the connection",
        255 => "ssh failed",
        other => bail!("rsync with {} failed (exit {other}): {tail}", target.name),
    };
    let detail = if saw_auth_or_host_key {
        tail.as_str()
    } else {
        tail.lines().last().unwrap_or_default()
    };
    Ok(Some(RsyncFailure {
        reason: format!("{meaning} (rsync exit {code}): {detail}"),
        auth_or_host_key: saw_auth_or_host_key,
    }))
}

/// Whether an rsync stderr line is one of its error diagnostics:
/// `rsync(<pid>): error: …` from openrsync, `rsync error: …` from rsync 3.
/// Warnings and anything ssh prints do not count.
pub fn is_rsync_error(line: &str) -> bool {
    if line.starts_with("rsync error:") {
        return true;
    }
    line.strip_prefix("rsync(")
        .and_then(|rest| rest.split_once("): "))
        .is_some_and(|(pid, rest)| {
            !pid.is_empty()
                && pid.bytes().all(|byte| byte.is_ascii_digit())
                && rest.starts_with("error:")
        })
}

/// The bytes done in an rsync `--progress` line: `1,234,567  45% 1.2MB/s
/// 0:00:12` from rsync 3.0–3.4, `1,234,567B  45% 1.2MB/s 0:00:12` from
/// rsync 3.5+ (upstream #459), and the same without commas from openrsync.
pub fn parse_progress(line: &str) -> Option<u64> {
    let mut fields = line.split_whitespace();
    let raw = fields.next()?;
    let digits = raw.strip_suffix('B').unwrap_or(raw);
    if !digits.bytes().all(|b| b.is_ascii_digit() || b == b',')
        || !digits.starts_with(|c: char| c.is_ascii_digit())
        || !digits.ends_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    let bytes = digits.replace(',', "").parse().ok()?;
    fields.next()?.strip_suffix('%')?.parse::<u32>().ok()?;
    Some(bytes)
}

/// The URL in a line of ssh's stderr when the line is Tailscale SSH's
/// check, which holds the connection until someone opens the URL in a
/// browser.
pub fn tailscale_check_url(line: &str) -> Option<&str> {
    line.split_whitespace().find(|word| {
        word.strip_prefix("https://")
            .is_some_and(|rest| rest.split('/').next() == Some("login.tailscale.com"))
    })
}

/// Splits `target.destination` into `(optional user, host)` for rsync and
/// rejects values that could be read as ssh/rsync options or split on
/// whitespace. Passing `-l <user> --` in `ssh_command` and `<host>:<path>`
/// to rsync keeps `--` immediately before the destination host even for
/// `user@host` targets (otherwise rsync inserts `-l <user>` after `-e`).
fn rsync_destination(target: &Target) -> Result<(Option<&str>, &str)> {
    let (user, host) = match target.destination.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, target.destination.as_str()),
    };
    let safe = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && !part.contains([':', '"', '\''])
            && !part.contains(char::is_whitespace)
    };
    if !safe(host) || user.is_some_and(|user| !safe(user)) {
        bail!(
            "the ssh destination {:?} for {} cannot be passed to rsync safely",
            target.destination,
            target.name
        );
    }
    Ok((user, host))
}

/// Fails unless rsync can run the ssh command for `target`. River Pilot's own
/// leading options hold no whitespace, so they are left out here.
pub fn check_rsync_ssh(target: &Target) -> Result<()> {
    let (user, _) = rsync_destination(target)?;
    let mut options = options_after(target, Vec::new());
    if let Some(user) = user {
        options.push("-l".to_owned());
        options.push(user.to_owned());
    }
    options.push("--".to_owned());
    rsync_words(target, options).map(drop)
}

/// The `-e` program rsync runs ssh with: the same options as `ssh`, after
/// `ControlMaster=no`, ending with `--` (after `-l <user>` when
/// `target.destination` carries a username) so the destination host rsync
/// appends can never be parsed as an ssh option. rsync and its ssh run in a
/// group of their own that ends with rsync (`Leftovers::Kill`). An ssh that
/// made a shared master (`ControlMaster` and `ControlPersist` in the user's
/// configuration) leaves its proxy (`ProxyCommand`, `ProxyJump`) in that
/// group, and the master, which detaches from it, carries its connection
/// over that proxy: the end of the group would end the master, and every
/// session over it. With `ControlMaster=no`, first so it wins over the
/// user's own, it uses a master already there and never makes one.
#[cfg(test)]
async fn ssh_command(target: &Target) -> Result<String> {
    ssh_command_with(target, None).await
}

/// Removes CLI proxy override flags (`-J <jump>`, `-J<jump>`,
/// `-o ProxyJump=...`, `-o ProxyCommand=...`, `-oProxyJump=...`,
/// `-oProxyCommand=...`) from user `ssh_options` so they cannot override
/// `-F <TempIrohSshConfig>` in rsync's `-e` command.
fn strip_user_proxy_options(options: &[String]) -> Vec<String> {
    let is_proxy_opt = |value: &str| {
        let key = value
            .split(['=', ' ', '\t'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        key == "proxyjump" || key == "proxycommand"
    };
    let mut out = Vec::with_capacity(options.len());
    let mut iter = options.iter();
    while let Some(arg) = iter.next() {
        if arg == "-J" {
            let _ = iter.next();
        } else if arg.starts_with("-J") && arg.len() > 2 {
            // Skip attached -J<jump>.
        } else if arg == "-o" {
            if let Some(value) = iter.next()
                && !is_proxy_opt(value)
            {
                out.push(arg.clone());
                out.push(value.clone());
            }
        } else if let Some(value) = arg.strip_prefix("-o")
            && !value.is_empty()
        {
            if !is_proxy_opt(value) {
                out.push(arg.clone());
            }
        } else {
            out.push(arg.clone());
        }
    }
    out
}

async fn ssh_command_with(target: &Target, iroh_config: Option<&Path>) -> Result<String> {
    let (user, _) = rsync_destination(target)?;
    let mut options = vec!["-o".to_owned(), "ControlMaster=no".to_owned()];
    if let Some(config) = iroh_config {
        // When routing rsync over Iroh, never reuse an existing direct-SSH
        // ControlMaster, and strip user `-F` and CLI proxy flags (`-o ProxyJump`/
        // `ProxyCommand`/`-J`) so OpenSSH's option precedence cannot override
        // `TempIrohSshConfig` (which sets `ProxyCommand` first, followed by
        // `ProxyJump none` ahead of `Include ...`). Never pass `-o ProxyJump=none`
        // on the CLI: OpenSSH translates CLI `ProxyJump=none` into
        // `ProxyCommand=none` with CLI precedence, suppressing `-F`'s `ProxyCommand`.
        options.extend(["-o".to_owned(), "ControlPath=none".to_owned()]);
        options.push("-F".to_owned());
        options.push(config.to_string_lossy().into_owned());
        let (_, remaining_ssh_options) = split_user_ssh_configs(&target.ssh_options);
        let remaining_ssh_options = strip_user_proxy_options(&remaining_ssh_options);
        let stripped = Target {
            ssh_options: remaining_ssh_options,
            ..target.clone()
        };
        options.extend(ssh_options(&stripped).await);
    } else {
        options.extend(ssh_options(target).await);
    }
    if let Some(user) = user {
        options.push("-l".to_owned());
        options.push(user.to_owned());
    }
    options.push("--".to_owned());
    rsync_words(target, options)
}

/// `target`'s ssh program and `options` as one `-e` word list. rsync
/// splits it on whitespace, so none of its words may contain any.
fn rsync_words(target: &Target, options: Vec<String>) -> Result<String> {
    let mut words = vec![target.program.to_string_lossy().into_owned()];
    words.extend(options);
    if let Some(word) = words.iter().find(|word| word.contains(char::is_whitespace)) {
        bail!(
            "rsync cannot pass the ssh argument {word:?} for {}; it contains whitespace",
            target.name
        );
    }
    Ok(words.join(" "))
}

/// Logs ssh's stderr and keeps its last 4 KiB in `tail` for error messages.
pub fn tail_stderr(
    name: &str,
    stderr: Option<tokio::process::ChildStderr>,
    tail: Arc<Mutex<String>>,
) {
    let _ = tail_stderr_task(name, stderr, tail, None);
}

fn tail_stderr_task(
    name: &str,
    stderr: Option<tokio::process::ChildStderr>,
    tail: Arc<Mutex<String>>,
    auth_or_host_key: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Option<tokio::task::JoinHandle<()>> {
    let stderr = stderr?;
    let name = name.to_owned();
    Some(tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            debug!(remote = %name, "ssh: {line}");
            if let Some(flag) = &auth_or_host_key
                && river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&line)
            {
                flag.store(true, std::sync::atomic::Ordering::Release);
            }
            let mut tail = tail.lock();
            tail.push_str(&line);
            tail.push('\n');
            if tail.len() > STDERR_TAIL {
                let mut cut = tail.len() - STDERR_TAIL;
                while !tail.is_char_boundary(cut) {
                    cut += 1;
                }
                tail.drain(..cut);
            }
        }
    }))
}

#[cfg(all(test, unix))]
#[path = "ssh_tests.rs"]
mod tests;
