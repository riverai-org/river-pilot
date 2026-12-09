use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use river_pilot_core::{config::Config, host_install::Stoppable};
use river_pilot_harness::Credential;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use tracing::{debug, info};

use crate::{
    ssh::{Build, Builds, Progress, Target, ssh},
    steps::{Steps, human_bytes, rate},
};

/// How long a script `run` gives a deadline to may run on the host, from
/// when it starts there (`river_pilot_core::ssh::READY`): ssh's own setup before
/// that takes what it takes.
const SCRIPT_DEADLINE: Duration = Duration::from_secs(90);
/// How long the first ssh of a command waits for the host, a Tailscale SSH
/// check in a browser included.
pub const PROBE_DEADLINE: Duration = Duration::from_secs(300);
/// The pause before ssh connects again after giving up on a pending
/// Tailscale SSH check.
const CHECK_RETRY_PAUSE: Duration = Duration::from_secs(1);
#[cfg(test)]
const DATA: &str =
    r#"d="${RIVER_PILOT_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/river-pilot}""#;

fn remote_data() -> String {
    remote_data_for(river_pilot_core::flavor::current().installer.slug)
}

fn remote_data_for(slug: &str) -> String {
    format!(r#"d="${{RIVER_PILOT_DATA_DIR:-${{XDG_DATA_HOME:-$HOME/.local/share}}/{slug}}}""#)
}

fn remote_config() -> String {
    let slug = river_pilot_core::flavor::current().installer.slug;
    format!(
        r#"c="${{RIVER_PILOT_CONFIG_DIR:-${{XDG_CONFIG_HOME:-$HOME/.config}}/{slug}}}/config.toml""#
    )
}

fn daemon_control() -> String {
    let unit = river_pilot_core::flavor::current()
        .installer
        .systemd_daemon_unit;
    format!(
        r#"unit=""
user_runtime="${{RIVER_PILOT_TEST_USER_RUNTIME_DIR:-/run/user/$(id -u)}}"
units() {{ XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-$user_runtime}}" systemctl --user "$@"; }}
if command -v systemctl >/dev/null 2>&1 && units show -p ExecStart --value {unit} 2>/dev/null | grep -qF "=$b "; then
  unit=1
  export XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-$user_runtime}}"
fi
stop() {{
  if [ -n "$unit" ]; then units stop {unit} || return 1; fi
  if [ -x "$b" ]; then "$b" stop >/dev/null || return 1; fi
}}
start() {{
  if [ "${{1:-}}" != idle ] && [ -f "$d/moved-to" ]; then
    start idle || return 1
    printf '{{"running":false,"movedTo":%s}}\n' "$(tr -d '\n' < "$d/moved-to")"
    return 0
  fi
  if [ "${{1:-}}" = idle ]; then if [ -n "$unit" ]; then units start {unit} || return 1; fi; return 0; fi
  if [ -n "$unit" ]; then units start {unit} || return 1; else "$b" start >/dev/null || return 1; fi
  i=0
  while [ $i -lt 60 ]; do
    out=$("$b" status 2>/dev/null || true)
    case "$out" in *'"running":true'*) echo "$out"; return 0;; esac
    i=$((i+1)); sleep 1
  done
  echo "$out"; return 1
}}
"#
    )
}

/// What one install did; every step is skipped when the host already has
/// its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub platform: String,
    pub hash: String,
    /// Bytes sent for the binary; zero when the host already had this build.
    pub uploaded: u64,
    pub config_written: bool,
    pub host_id: String,
    /// The daemon's status after `start`, as `river-pilot-daemon status` prints.
    pub status: Value,
}

/// The number of steps `install` reports.
pub const INSTALL_STEPS: usize = 3;

/// The labels of `install`'s steps on `host`, in order.
pub fn install_labels(host: &str) -> [String; INSTALL_STEPS] {
    [
        format!("Connecting to {host}"),
        format!("Uploading river-pilot-daemon to {host}"),
        format!("Starting river-pilot-daemon on {host}"),
    ]
}

/// What a host has of River Pilot, as `check` found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RiverPilot {
    /// No `river-pilot-daemon` is installed there.
    Missing,
    /// It runs another build than the one this machine would install.
    Old,
    /// It runs the build this machine would install.
    Current,
}

/// What `check` found on a host.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub river_pilot: RiverPilot,
    pub platform: String,
    /// The build `install` would put there: the hash of this machine's
    /// `river-pilot-daemon` for the host's platform.
    pub build: String,
    /// The hash of the `river-pilot-daemon` the host's `daemon/current` holds,
    /// when it has one.
    pub installed: Option<String>,
}

/// Checks what `target` has of River Pilot, as `install`'s first step does and
/// with its label: one round trip, waiting through a Tailscale SSH check
/// for up to `PROBE_DEADLINE`. Changes nothing on the host.
pub async fn check(target: &Target, binaries: &Path, steps: &Steps) -> Result<Found> {
    let builds = scan(binaries)?;
    let probe = connect(target, &builds, steps).await?;
    let installed = probe.current.clone();
    Ok(Found {
        river_pilot: match installed.as_deref() {
            None => RiverPilot::Missing,
            Some(current) if current == probe.hash => RiverPilot::Current,
            Some(_) => RiverPilot::Old,
        },
        platform: probe.platform,
        build: probe.hash,
        installed,
    })
}

fn scan(binaries: &Path) -> Result<Builds> {
    Builds::scan(
        binaries,
        river_pilot_core::flavor::current().installer.daemon_name,
    )
    .context("the daemon binaries are missing; build them with `just daemon`")
}

/// `install`'s first step: probes the host in one round trip, waiting
/// through a Tailscale SSH check.
async fn connect(target: &Target, builds: &Builds, steps: &Steps) -> Result<Probe> {
    let host = target.name.as_str();
    let [label, ..] = install_labels(host);
    steps
        .step(
            &label,
            async {
                steps.detail("checking its platform and what it has installed");
                probe(target, builds, PROBE_DEADLINE, &steps.host_reporter(host)).await
            },
            |probe| {
                if probe.installed {
                    format!(
                        "{host} runs {}; it has river-pilot-daemon {}",
                        probe.platform, probe.hash
                    )
                } else {
                    format!(
                        "{host} runs {}; river-pilot-daemon {} is new there",
                        probe.platform, probe.hash
                    )
                }
            },
        )
        .await
}

/// What must still link to a host once its daemon is replaced: client
/// first, never daemon first. A daemon refuses every client below its link
/// level, so a new build may raise a host's level only once those that link
/// to it speak the new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guard {
    /// `river-pilot daemon install`: the desktop published on
    /// `swap_guard::DEFAULT_CHANNEL` must speak the build's level, as `gh`
    /// reads it from the release; `force` installs anyway.
    Published { force: bool },
    /// Settings → Hosts, which installs the daemon of the desktop asking,
    /// a client that speaks its level, and never runs `gh`. A published
    /// desktop's level is published, so whoever links to the host runs a
    /// published desktop no older than the build's. A development build
    /// (`published` false) may install where it raises the host's level by
    /// nothing: on a host with no daemon, or one whose daemon already needs
    /// as much.
    ThisDesktop { published: bool },
}

/// Installs or updates the daemon on `target` and starts it, as
/// `INSTALL_STEPS` numbered steps on `steps`: probes the host in one round
/// trip, waiting through a Tailscale SSH check; uploads the binary only when
/// its hash is absent; checks `guard`; then starts it with `start`.
pub async fn install(
    target: &Target,
    binaries: &Path,
    config: &Config,
    guard: Guard,
    steps: &Steps,
) -> Result<Installed> {
    install_stoppable(
        target,
        binaries,
        config,
        guard,
        steps,
        &Stoppable::default(),
    )
    .await
}

/// `install`, opening `stoppable` while it uploads: the host is untouched
/// until the upload's verified rename, so a caller may stop the install
/// then. A stopped install goes no further.
pub async fn install_stoppable(
    target: &Target,
    binaries: &Path,
    config: &Config,
    guard: Guard,
    steps: &Steps,
    stoppable: &Stoppable,
) -> Result<Installed> {
    let named = published_build(guard);
    let named_timestamp = published_build_timestamp(guard);
    install_named(
        target,
        binaries,
        config,
        guard,
        steps,
        stoppable,
        named.as_ref(),
        named_timestamp,
    )
    .await
}

/// The published build the daemon builds an install under `guard` takes
/// are, when they are this process's own: a published desktop installing
/// its bundled builds (`Guard::ThisDesktop`, or `river-pilot daemon install` with
/// no `RIVER_PILOT_DAEMON_DIR`, `bundled_builds_published`). None for any other
/// builds, a development build's among them.
pub fn published_build(guard: Guard) -> Option<river_pilot_installer::BuildId> {
    let own = match guard {
        Guard::ThisDesktop { published } => published,
        Guard::Published { .. } => bundled_builds_published(),
    };
    own.then(|| river_pilot_core::app::BUILD.get())
        .flatten()
        .and_then(|build| river_pilot_installer::BuildId::parse(build).ok())
}

/// The monotonic UTC Unix epoch build timestamp of [`published_build`], when
/// this process runs a published build that carries one. Always `None` when
/// [`published_build`] is `None`.
pub fn published_build_timestamp(guard: Guard) -> Option<u64> {
    published_build(guard)?;
    river_pilot_core::app::BUILD_TIMESTAMP
        .get()
        .copied()
        .filter(|&ts| ts > 0)
}

/// `install_stoppable`, naming the build installed `named` (and optional
/// monotonic `named_timestamp`) on the host: its id goes in a `build-id` file
/// beside the daemon (`run::installed_build`), and when present its timestamp
/// goes in `build-timestamp` so same-day downgrade protection applies to
/// desktop-uploaded daemons too. `None` writes none, and leaves files a
/// published install wrote for the same binary.
#[expect(
    clippy::too_many_arguments,
    reason = "install_named carries SSH target, binaries, config, guard, UI hooks, and optional published build identity + timestamp"
)]
pub async fn install_named(
    target: &Target,
    binaries: &Path,
    config: &Config,
    guard: Guard,
    steps: &Steps,
    stoppable: &Stoppable,
    named: Option<&river_pilot_installer::BuildId>,
    named_timestamp: Option<u64>,
) -> Result<Installed> {
    let host = target.name.as_str();
    let [_, uploading, starting] = install_labels(host);
    let builds = scan(binaries)?;
    let probe = connect(target, &builds, steps).await?;
    let build = builds.get(&probe.platform)?;
    let started = Instant::now();
    let uploaded = steps
        .step(
            &uploading,
            async {
                if probe.installed {
                    debug!(remote = %host, hash = %build.hash, "river-pilot-daemon build already installed");
                    return Ok(0);
                }
                // A stop and the upload's end each claim `stoppable`: the
                // build goes in place only if the end wins.
                stoppable.open();
                crate::ssh::upload_unless_stopped(
                    target,
                    build,
                    &crate::ssh::data_root(),
                    "daemon",
                    "755",
                    &|| stoppable.close(),
                    &steps.transfer_reporter(host),
                )
                .await
            },
            |sent| match sent {
                0 => format!("{host} already has river-pilot-daemon {}; nothing to upload", build.hash),
                sent => format!(
                    "Uploaded river-pilot-daemon ({}) at {}, checksum verified",
                    human_bytes(*sent),
                    rate(*sent, started)
                ),
            },
        )
        .await?;
    swap_check(target, build, guard, &steps.host_reporter(host))
        .await
        .with_context(|| {
            format!(
                "refusing to install river-pilot-daemon {} on {host}",
                build.hash
            )
        })?;
    steps
        .step(
            &starting,
            async {
                steps.detail(&format!(
                    "starting river-pilot-daemon {} and waiting for it to answer",
                    build.hash
                ));
                start(
                    target,
                    build,
                    named,
                    named_timestamp,
                    &probe,
                    uploaded,
                    config,
                    &steps.host_reporter(host),
                )
                .await
            },
            |installed| {
                if let Some(to) = installed.status["movedTo"]["host"].as_str() {
                    return format!(
                        "river-pilot-daemon {} installed on {host}; it stays idle while its store is moved to {to}",
                        installed.hash
                    );
                }
                format!(
                    "river-pilot-daemon {} running on {host}, pid {}; its config {}",
                    installed.hash,
                    installed.status["pid"],
                    if installed.config_written {
                        "seeded from this Mac's"
                    } else {
                        "kept"
                    },
                )
            },
        )
        .await
}

struct Probe {
    platform: String,
    hash: String,
    installed: bool,
    /// The hash of the `river-pilot-daemon` in `daemon/current`, as `hash` is
    /// one, when there is one: whoever installed it, `river-pilot daemon install`
    /// or the host's own updater, which names its directories by release.
    current: Option<String>,
    host_id: Option<String>,
    config_present: bool,
}

/// Starts the daemon from `build`, which must be on the host: seeds
/// `config.toml` from `config` only when the host has none, so settings made
/// on the host survive reinstalls and upgrades, mints the host id and token
/// once, restarts the daemon only when the binary changed, and fails unless
/// the daemon then reports running `build` or idles on a store marked moved.
/// Client first, never daemon first: this desktop asks the uploaded build
/// for its link level (`river-pilot-daemon swap-check --level`), and the host's
/// current daemon for its own, then checks that this desktop speaks the
/// build's level and that `guard` admits it. A build from before the guard
/// needs no newer client; a current daemon from before it, or one whose
/// level cannot be read, counts as level 0.
async fn swap_check(
    target: &Target,
    build: &Build,
    guard: Guard,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<()> {
    let data = remote_data();
    let daemon = river_pilot_core::flavor::current().installer.daemon_name;
    let script = format!(
        r#"{data}
level() {{ if "$1" help swap-check >/dev/null 2>&1; then "$1" swap-check --level; else echo '{{"linkLevel":0}}'; fi; }}
c="$d/daemon/current/{daemon}"
if [ -x "$c" ]; then printf 'RIVER_PILOT_CURRENT_LEVEL %s\n' "$(level "$c")"; fi
level "$d/daemon/{hash}/{daemon}"
"#,
        hash = build.hash,
    );
    let output = run(target, &script, None, Some(SCRIPT_DEADLINE), report).await?;
    let read = |json: &Value, what: &str| -> Result<u32> {
        let level = json["linkLevel"]
            .as_u64()
            .with_context(|| format!("{what} printed no linkLevel"))?;
        u32::try_from(level).context("linkLevel out of range")
    };
    let level = read(
        &last_json(&output).context("reading the uploaded build's link level")?,
        "the uploaded build",
    )?;
    // A host daemon whose level cannot be read counts as level 0, the
    // lowest: whatever links to it may be that old.
    let current = output
        .lines()
        .find_map(|line| line.strip_prefix("RIVER_PILOT_CURRENT_LEVEL"))
        .map(|json| {
            serde_json::from_str::<Value>(json.trim())
                .map_err(anyhow::Error::from)
                .and_then(|json| read(&json, "the host's daemon"))
                .unwrap_or(0)
        });
    if level == 0 {
        return Ok(());
    }
    let force = matches!(guard, Guard::Published { force: true });
    if level > crate::swap_guard::LOCAL_LEVEL && !force {
        bail!(
            "river-pilot-daemon {} needs link level {level}, and this River Pilot speaks level {}; update River Pilot on this machine first",
            build.hash,
            crate::swap_guard::LOCAL_LEVEL
        );
    }
    match guard {
        Guard::ThisDesktop { published } => {
            crate::swap_guard::this_desktop(&target.name, level, current, published)
        }
        Guard::Published { force } => {
            let channel = crate::swap_guard::default_channel();
            let channel_for_task = channel.clone();
            // `gh` may take a while: off the runtime, which a daemon serves on.
            let published = tokio::task::spawn_blocking(move || {
                crate::swap_guard::published_level(&channel_for_task)
            })
            .await
            .context("the task reading the published link level failed")?;
            crate::swap_guard::check(level, published, &channel, force)
        }
    }
}

/// Validates a remote host id read from `remote-control-host-id`:
/// non-empty, ASCII `[A-Za-z0-9._-]+` only, so it can never inject shell
/// syntax or control characters.
fn validate_host_id(id: &str) -> Result<()> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        bail!("invalid remote host id {id:?}; expected non-empty [A-Za-z0-9._-]+");
    }
    Ok(())
}

/// Validates a snapshot file name under `$d/snapshots/`: non-empty, no
/// path separators or traversal (`/` or `..`), and no control characters.
fn validate_snapshot_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        bail!("invalid snapshot name {name:?}");
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "remote start carries target, build, optional build id + timestamp, probe, upload size, config, and progress reporter"
)]
async fn start(
    target: &Target,
    build: &Build,
    named: Option<&river_pilot_installer::BuildId>,
    named_timestamp: Option<u64>,
    probe: &Probe,
    uploaded: u64,
    config: &Config,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<Installed> {
    let host_id = probe
        .host_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    validate_host_id(&host_id)?;
    let config = seed(config)?;
    let config_written = !probe.config_present;
    let named_timestamp_str = named
        .and(named_timestamp.filter(|&ts| ts > 0))
        .map(|ts| ts.to_string())
        .unwrap_or_default();
    let prep = format!(
        r#"[ -s "$d/remote-control-host-id" ] || printf '%s' {host_id_quoted} > "$d/remote-control-host-id"
if [ '{write}' = 1 ]; then (umask 077; rm -f "$c.tmp" && cat > "$c.tmp"); mv -f "$c.tmp" "$c"; fi
if [ -n '{named}' ]; then
  printf '%s\n' '{named}' > "$d/daemon/{hash}/build-id.tmp"
  mv -f "$d/daemon/{hash}/build-id.tmp" "$d/daemon/{hash}/build-id"
fi
if [ -n '{named_timestamp}' ]; then
  printf '%s\n' '{named_timestamp}' > "$d/daemon/{hash}/build-timestamp.tmp"
  mv -f "$d/daemon/{hash}/build-timestamp.tmp" "$d/daemon/{hash}/build-timestamp"
fi"#,
        host_id_quoted = crate::ssh::quote(&host_id),
        hash = build.hash,
        write = u8::from(config_written),
        // An id the installer parsed: digits, letters and a dash, nothing
        // the shell reads apart.
        named = named.map_or("", river_pilot_installer::BuildId::as_str),
        // Pure decimal u64 digits (or empty); safe to interpolate inside single quotes.
        named_timestamp = named_timestamp_str,
    );
    let activate = format!(
        r#"prev=$(readlink "$d/daemon/current" 2>/dev/null || true)
swapped=0
if [ "$prev" != "$d/daemon/{hash}" ]; then
  if [ -x "$b" ]; then
    if stop; then
      :
    else
      rc=$?
      start >/dev/null 2>&1 || true
      exit $rc
    fi
  fi
  if ln -sfn "$d/daemon/{hash}" "$d/daemon/current"; then
    swapped=1
  else
    rc=$?
    if [ -n "$prev" ]; then
      ln -sfn "$prev" "$d/daemon/current" 2>/dev/null || true
      start >/dev/null 2>&1 || true
    fi
    exit $rc
  fi
fi
if start; then
  :
else
  rc=$?
  if [ "$swapped" = 1 ] && [ -n "$prev" ]; then
    ln -sfn "$prev" "$d/daemon/current" 2>/dev/null || true
    start >/dev/null 2>&1 || true
  fi
  exit $rc
fi"#,
        hash = build.hash,
    );
    let stdin = config_written.then(|| config.as_bytes().to_vec());
    let output = if target.iroh_proxy.is_some() {
        // Stopping the old daemon cuts its `river-pilot/ssh/1` tunnel mid-script:
        // run stop -> symlink swap -> start detached from SSH stdio/SIGHUP, then
        // reconnect/poll for the atomic status marker once the new daemon is up.
        run_detached_over_iroh(target, &prep, &activate, stdin, SCRIPT_DEADLINE, report).await?
    } else {
        let data = remote_data();
        let config_var = remote_config();
        let control = daemon_control();
        let daemon = river_pilot_core::flavor::current().installer.daemon_name;
        let script = format!(
            r#"set -e
{data}
{config_var}
b="$d/daemon/current/{daemon}"
{control}
mkdir -p "$d/daemon" "$(dirname "$c")"
{prep}
{activate}
"#
        );
        run(target, &script, stdin, Some(SCRIPT_DEADLINE), report).await?
    };
    let status = last_json(&output).context("reading the daemon's status after start")?;
    let expected = format!("daemon {}", build.hash);
    let idle = status["movedTo"].is_object();
    if !idle && (status["running"] != true || status["version"] != expected.as_str()) {
        bail!(
            "river-pilot-daemon on {} should report running {expected} after start, but reported: {status}",
            target.name
        );
    }
    info!(remote = %target.name, platform = %build.platform, hash = %build.hash, config_written, "installed river-pilot-daemon");
    Ok(Installed {
        platform: probe.platform.clone(),
        hash: build.hash.clone(),
        uploaded,
        config_written,
        host_id,
        status,
    })
}

/// Runs a remote stop-and-restart operation (`start` during an upgrade or
/// `restore_uploaded`) safely over an Iroh-proxied target where stopping the
/// remote daemon terminates its `river-pilot/ssh/1` tunnel.
///
/// Phase 1 runs `prep` synchronously (consuming `stdin`), prints
/// `RIVER_PILOT_DETACHED <id>`, and spawns `detached_body` in a `SIGHUP`-immune
/// background subshell detached from SSH stdio that atomically writes its final
/// output or error code to `$d/daemon/.op-<id>.json`. Phase 2 polls that marker
/// via `target` (automatically reconnecting over Iroh once the restarted daemon
/// is up, or falling back to direct SSH if `fallback_ssh = true`).
async fn run_detached_over_iroh(
    target: &Target,
    prep: &str,
    detached_body: &str,
    stdin: Option<Vec<u8>>,
    deadline: Duration,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<String> {
    let op_id = uuid::Uuid::new_v4().simple().to_string();
    let data = remote_data();
    let config_var = remote_config();
    let control = daemon_control();
    let daemon = river_pilot_core::flavor::current().installer.daemon_name;
    let delay_secs = CHECK_RETRY_PAUSE.as_secs().max(1);
    let launch_script = format!(
        r#"set -e
{data}
{config_var}
b="$d/daemon/current/{daemon}"
{control}
mkdir -p "$d/daemon" "$(dirname "$c")"
{prep}
marker="$d/daemon/.op-{op_id}.json"
errlog="$d/daemon/.op-{op_id}.log"
printf 'RIVER_PILOT_DETACHED %s\n' '{op_id}'
trap '' HUP
(
  trap '' HUP
  umask 077
  sleep {delay_secs}
  set +e
  out=$(
    exec 2>"$errlog"
    set -e
    {detached_body}
  )
  rc=$?
  if [ "$rc" -eq 0 ]; then
    printf '%s\n' "$out" > "$marker.tmp"
  else
    if [ -n "$out" ]; then
      printf '%s\n' "$out" >> "$errlog"
    fi
    printf '{{"riverPilotDetachedError":true,"op":"{op_id}","code":%d}}\n' "$rc" > "$marker.tmp"
  fi
  mv -f "$marker.tmp" "$marker"
) </dev/null >/dev/null 2>&1 &
"#
    );
    let launch_out = run(target, &launch_script, stdin, Some(SCRIPT_DEADLINE), report).await?;
    let expected_marker = format!("RIVER_PILOT_DETACHED {op_id}");
    if !launch_out
        .lines()
        .any(|line| line.trim() == expected_marker)
    {
        bail!(
            "detached remote operation on {} did not confirm launch: {}",
            target.name,
            launch_out.trim()
        );
    }

    let pending_marker = format!("RIVER_PILOT_DETACHED_PENDING {op_id}");
    // Strictly read-only / idempotent: never deletes `$m` or `$l` here so if a
    // poll drops after printing the result, the next poll still retrieves it.
    let poll_script = format!(
        r#"{data}
m="$d/daemon/.op-{op_id}.json"
l="$d/daemon/.op-{op_id}.log"
if [ -f "$m" ]; then
  cat "$m"
  if grep -q '"riverPilotDetachedError":true' "$m" 2>/dev/null && [ -f "$l" ]; then
    cat "$l"
  fi
  exit 0
fi
echo "{pending_marker}"
"#
    );
    let cleanup_script = format!(
        r#"{data}
rm -f "$d/daemon/.op-{op_id}.json" "$d/daemon/.op-{op_id}.log"
"#
    );
    let until = Instant::now() + deadline;
    let mut last_err: Option<String> = None;
    let final_output = loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let detail = last_err
                .as_deref()
                .unwrap_or("remote daemon did not finish restarting");
            bail!(
                "timed out after {}s waiting for restarted daemon on {}: {detail}",
                deadline.as_secs(),
                target.name
            );
        }
        let poll_result = match timeout(
            remaining,
            run(target, &poll_script, None, Some(remaining), report),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => {
                let detail = last_err
                    .as_deref()
                    .unwrap_or("remote daemon did not finish restarting");
                bail!(
                    "timed out after {}s waiting for restarted daemon on {}: {detail}",
                    deadline.as_secs(),
                    target.name
                );
            }
        };
        match poll_result {
            Ok(output) => {
                if output.lines().any(|line| line.trim() == pending_marker) {
                    let pause =
                        CHECK_RETRY_PAUSE.min(until.saturating_duration_since(Instant::now()));
                    if !pause.is_zero() {
                        tokio::time::sleep(pause).await;
                    }
                    continue;
                }
                break output;
            }
            Err(error) => {
                let msg = format!("{error:#}");
                if river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&msg) {
                    return Err(error);
                }
                debug!(
                    remote = %target.name,
                    error = %msg,
                    "waiting for remote daemon to come back after detached restart"
                );
                last_err = Some(msg);
                let pause = CHECK_RETRY_PAUSE.min(until.saturating_duration_since(Instant::now()));
                if !pause.is_zero() {
                    tokio::time::sleep(pause).await;
                }
            }
        }
    };

    // Best-effort post-receipt cleanup now that the final result is safely received.
    let cleanup_remaining = until
        .saturating_duration_since(Instant::now())
        .min(CHECK_RETRY_PAUSE * 5);
    if !cleanup_remaining.is_zero() {
        let _ = timeout(
            cleanup_remaining,
            run(
                target,
                &cleanup_script,
                None,
                Some(cleanup_remaining),
                report,
            ),
        )
        .await;
    }

    let lines: Vec<&str> = final_output.lines().collect();
    if let Some((idx, code)) = lines.iter().enumerate().find_map(|(idx, line)| {
        let parsed = serde_json::from_str::<Value>(line.trim()).ok()?;
        (parsed["riverPilotDetachedError"] == true && parsed["op"].as_str() == Some(op_id.as_str()))
            .then(|| (idx, parsed["code"].as_i64().unwrap_or(1)))
    }) {
        let detail = lines[idx + 1..].join("\n");
        bail!(
            "a script on {} failed (exit status: {code}): {}",
            target.name,
            detail.trim()
        );
    }
    Ok(final_output)
}

/// The variables a dev build or a test sets for itself, which an ssh
/// session's own login files may export too: never what picks the daemon a
/// link reaches. `RIVER_PILOT_DEV_DAEMON` is the launcher's, and an older River Pilot's.
const DAEMON_BRIDGE_DEV_UNSET: &str = "unset RIVER_PILOT_DEV RIVER_PILOT_DEV_DAEMON RIVER_PILOT_TEST_MODE RIVER_PILOT_INSTANCE_ID RIVER_PILOT_INSTANCE_NAME RIVER_PILOT_INSTANCE_HOME";

/// With those, the variables that point a daemon at another installation's
/// data and settings: a default installation is the one in the default
/// directories. Where its daemon listens (`XDG_RUNTIME_DIR`,
/// `XDG_STATE_HOME`) the script finds out (`reach`).
const DAEMON_BRIDGE_UNSET: &str = "unset RIVER_PILOT_DEV RIVER_PILOT_DEV_DAEMON RIVER_PILOT_TEST_MODE RIVER_PILOT_HOME RIVER_PILOT_DATA_DIR RIVER_PILOT_CONFIG_DIR RIVER_PILOT_INSTANCE_ID RIVER_PILOT_INSTANCE_NAME RIVER_PILOT_INSTANCE_HOME XDG_DATA_HOME XDG_CONFIG_HOME";

/// Shell that execs the installed daemon with `args`: what a peer link runs
/// at the far end (`run.rs`, through `river_pilot_core::ssh::bridge`). It finds
/// the daemon the far end's own installation runs, whatever the ssh
/// session's environment says, in this order:
///
/// 1. The daemon `systemctl --user` runs as `river-pilot-daemon.service`: its
///    binary, with only the directories the unit's own `Environment=` names.
/// 2. A default installation: `river-pilot daemon install`'s
///    `~/.local/share/river-pilot/daemon/current`, else the app's `~/.local/bin/river-pilot`
///    launcher, else the macOS app, with every inherited dev, test and
///    directory override cleared.
/// 3. An installation in another data directory (`RIVER_PILOT_DATA_DIR`,
///    `XDG_DATA_HOME`), with the dev and test overrides cleared.
///
/// Else it prints `RIVER_PILOT_MISSING` and exits 0. In 2 and 3 the daemon is the
/// one on the default socket, unless the installation's own daemon (by its
/// host id) answers only on the socket the session's `XDG_RUNTIME_DIR` or
/// `XDG_STATE_HOME` names, as one started from such a session does; in 3 a
/// default socket another daemon answers on is refused. An installation
/// with no host id to check its daemon by (`remote-control-host-id`, which
/// an install and a daemon's first start write) is reached where the
/// session's own `XDG_RUNTIME_DIR` and `XDG_STATE_HOME` say, as every
/// River Pilot before this one reached it.
pub fn daemon_script(args: &str) -> String {
    daemon_script_for_flavor(args, river_pilot_core::flavor::current().installer, true)
}

/// Like [`daemon_script`], but omits any rolling-upgrade
/// `fallback_remote_daemon` branch so commands that require the active
/// distribution's own daemon (such as `hosts reach` Iroh bootstrap over
/// `river-pilot/ssh/1`) never fall back to a legacy daemon.
pub(crate) fn daemon_script_no_fallback(args: &str) -> String {
    daemon_script_for_flavor(args, river_pilot_core::flavor::current().installer, false)
}

fn daemon_script_for_flavor(
    args: &str,
    flavor: river_pilot_installer::InstallerFlavor,
    allow_fallback: bool,
) -> String {
    let app_bin = format!(
        "/Applications/{}/Contents/MacOS/{}",
        flavor.macos_app_name, flavor.executable_name
    );
    daemon_script_with_fallback(
        args,
        &app_bin,
        // Where systemd makes the user's runtime directory, or a test's own
        // (`river_pilot_harness::isolation::user_runtime_dir`).
        r#"${RIVER_PILOT_TEST_USER_RUNTIME_DIR:-/run/user/$(id -u)}"#,
        flavor,
        allow_fallback,
    )
}

/// `daemon_script` with the macOS app at `app_bin` and the user's runtime
/// directory, where `systemctl --user` finds the user manager, at
/// `user_runtime` (shell text, in double quotes).
#[cfg(test)]
fn daemon_script_with(args: &str, app_bin: &str, user_runtime: &str) -> String {
    daemon_script_with_fallback(
        args,
        app_bin,
        user_runtime,
        river_pilot_core::flavor::current().installer,
        true,
    )
}

fn daemon_script_with_fallback(
    args: &str,
    app_bin: &str,
    user_runtime: &str,
    flavor: river_pilot_installer::InstallerFlavor,
    allow_fallback: bool,
) -> String {
    let unit = flavor.systemd_daemon_unit;
    let daemon = flavor.daemon_name;
    let cli = flavor.executable_name;
    let slug = flavor.slug;
    let data = remote_data_for(slug);
    let fallback = match allow_fallback
        .then_some(flavor.fallback_remote_daemon)
        .flatten()
    {
        Some(fb) => format!(
            r#"
if command -v systemctl >/dev/null 2>&1; then
  fb_exec=$(XDG_RUNTIME_DIR="$user_runtime" systemctl --user show -p ExecStart --value {fb_unit} 2>/dev/null || true)
  fb_bin=""
  case "$fb_exec" in
    *path=*)
      fb_bin="${{fb_exec#*path=}}"
      fb_bin="${{fb_bin%% ;*}}"
      ;;
  esac
  case "$fb_bin" in */{fb_daemon}) ;; *) fb_bin="" ;; esac
  if [ -n "$fb_bin" ] && [ -x "$fb_bin" ]; then
    {DAEMON_BRIDGE_UNSET}
    unset XDG_RUNTIME_DIR XDG_STATE_HOME
    exec "$fb_bin" {args}
  fi
fi
fb_b="$HOME/.local/share/{fb_slug}/daemon/current/{fb_daemon}"
if [ -x "$fb_b" ]; then {DAEMON_BRIDGE_UNSET}; reach default "$HOME/.local/share/{fb_slug}" "$fb_b"; fi"#,
            fb_unit = fb.systemd_unit,
            fb_daemon = fb.daemon_name,
            fb_slug = fb.slug,
        ),
        None => String::new(),
    };
    format!(
        r#"user_runtime="{user_runtime}"
top_field() {{
  awk -v key="$1" '
    BEGIN {{ d=0; ins=0; esc=0; tok=""; want=0 }}
    {{
      n = length($0)
      for (i = 1; i <= n; i++) {{
        c = substr($0, i, 1)
        if (ins) {{
          if (esc) {{ tok = tok c; esc = 0 }}
          else if (c == "\\") {{ esc = 1 }}
          else if (c == "\"") {{
            ins = 0
            if (d == 1 && want == 2) {{ print tok; exit }}
            if (d == 1 && want == 0 && tok == key) {{ want = 1 }}
            tok = ""
          }} else {{ tok = tok c }}
        }} else {{
          if (c == "\"") {{ ins = 1; tok = "" }}
          else if (c == "{{" || c == "[") {{
            if (d == 1 && want == 2) {{ want = 0 }}
            d++
          }} else if (c == "}}" || c == "]") {{
            d--
            if (d == 1) {{ want = 0 }}
          }} else if (d == 1 && want == 1 && c == ":") {{
            want = 2
          }} else if (d == 1 && want == 2 && c != " " && c != "\t") {{
            if (substr($0, i, 4) == "true") {{ print "true"; exit }}
            if (substr($0, i, 5) == "false") {{ print "false"; exit }}
            want = 0
          }} else if (d == 1 && want == 1 && c != " " && c != "\t") {{
            want = 0
          }}
        }}
      }}
    }}
  '
}}
reach() {{
  strict=$1
  root=$2
  shift 2
  expected=$(tr -d '[:space:]' < "$root/remote-control-host-id" 2>/dev/null || true)
  if [ -z "$expected" ]; then exec "$@" {args}; fi
  own=""
  if [ -n "${{XDG_STATE_HOME:-}}" ]; then own=1; fi
  if [ -n "${{XDG_RUNTIME_DIR:-}}" ] && [ "$XDG_RUNTIME_DIR" != "$user_runtime" ]; then own=1; fi
  if [ -n "$own" ] || [ "$strict" = strict ]; then
    st_clean=$(unset XDG_RUNTIME_DIR XDG_STATE_HOME; "$@" status 2>/dev/null || true)
    if [ "$(printf '%s\n' "$st_clean" | top_field host)" = "$expected" ]; then
      unset XDG_RUNTIME_DIR XDG_STATE_HOME
      exec "$@" {args}
    fi
    if [ -n "$own" ]; then
      st_env=$("$@" status 2>/dev/null || true)
      if [ "$(printf '%s\n' "$st_env" | top_field host)" = "$expected" ]; then
        exec "$@" {args}
      fi
    fi
    if [ "$strict" = strict ] && [ "$(printf '%s\n' "$st_clean" | top_field running)" = true ]; then
      echo "{daemon} at $root does not match the running daemon on the default socket" >&2
      exit 1
    fi
  fi
  unset XDG_RUNTIME_DIR XDG_STATE_HOME
  exec "$@" {args}
}}
for pf in "${{XDG_STATE_HOME:-$HOME/.local/state}}/{slug}/migration-progress.json" "$HOME/.local/state/{slug}/migration-progress.json"; do
  if [ -f "$pf" ]; then
    pj=$(tr '\r\n' '  ' < "$pf" 2>/dev/null || true)
    case "$pj" in
      *'"phase":"needs_recovery"'*|*'"phase": "needs_recovery"'*)
        printf 'RIVER_PILOT_MIGRATING %s\n' "$pj"
        exit 0
        ;;
    esac
  fi
done
if command -v systemctl >/dev/null 2>&1; then
  s_exec=$(XDG_RUNTIME_DIR="$user_runtime" systemctl --user show -p ExecStart --value {unit} 2>/dev/null || true)
  u_bin=""
  case "$s_exec" in
    *path=*)
      u_bin="${{s_exec#*path=}}"
      u_bin="${{u_bin%% ;*}}"
      ;;
  esac
  case "$u_bin" in */{daemon}) ;; *) u_bin="" ;; esac
  if [ -n "$u_bin" ] && [ -x "$u_bin" ]; then
    s_env=$(XDG_RUNTIME_DIR="$user_runtime" systemctl --user show -p Environment --value {unit} 2>/dev/null || true)
    {DAEMON_BRIDGE_UNSET}
    unset XDG_RUNTIME_DIR XDG_STATE_HOME
    if [ -n "$s_env" ]; then
      rest="$s_env "
      tok=""
      in_q=0
      esc=0
      while [ -n "$rest" ]; do
        ch="${{rest%"${{rest#?}}"}}"
        rest="${{rest#?}}"
        if [ "$esc" = 1 ]; then
          tok="$tok$ch"
          esc=0
        elif [ "$ch" = '\' ]; then
          esc=1
        elif [ "$ch" = '"' ]; then
          if [ "$in_q" = 1 ]; then in_q=0; else in_q=1; fi
        elif [ "$in_q" = 0 ] && {{ [ "$ch" = ' ' ] || [ "$ch" = '	' ]; }}; then
          case "$tok" in
            RIVER_PILOT_HOME=*|RIVER_PILOT_DATA_DIR=*|RIVER_PILOT_CONFIG_DIR=*|XDG_DATA_HOME=*|XDG_CONFIG_HOME=*|XDG_STATE_HOME=*|XDG_RUNTIME_DIR=*)
              export "$tok"
              ;;
          esac
          tok=""
        else
          tok="$tok$ch"
        fi
      done
    fi
    exec "$u_bin" {args}
  fi
fi
b="$HOME/.local/share/{slug}/daemon/current/{daemon}"
if [ -x "$b" ]; then {DAEMON_BRIDGE_UNSET}; reach default "$HOME/.local/share/{slug}" "$b"; fi
if [ -x "$HOME/.local/bin/{cli}" ]; then {DAEMON_BRIDGE_UNSET}; reach default "$HOME/.local/share/{slug}" "$HOME/.local/bin/{cli}" daemon; fi
if [ -x "{app_bin}" ]; then {DAEMON_BRIDGE_UNSET}; reach default "$HOME/.local/share/{slug}" "{app_bin}" daemon; fi
{data}
b="$d/daemon/current/{daemon}"
if [ -x "$b" ]; then {DAEMON_BRIDGE_DEV_UNSET}; reach strict "$d" "$b"; fi
for pf in "${{XDG_STATE_HOME:-$HOME/.local/state}}/{slug}/migration-progress.json" "$HOME/.local/state/{slug}/migration-progress.json"; do
  if [ -f "$pf" ]; then
    pj=$(tr '\r\n' '  ' < "$pf" 2>/dev/null || true)
    if [ -n "$pj" ]; then
      case "$pj" in
        *'"phase":"needs_recovery"'*|*'"phase": "needs_recovery"'*)
          printf 'RIVER_PILOT_MIGRATING %s\n' "$pj"
          exit 0
          ;;
      esac
      if [ -n "$(find "$pf" -mmin -2 2>/dev/null)" ]; then
        printf 'RIVER_PILOT_MIGRATING %s\n' "$pj"
        exit 0
      fi
    fi
  fi
done{fallback}
echo "RIVER_PILOT_MISSING"
exit 0
"#
    )
}

/// Shell, after `DAEMON_CONTROL`, that stops the daemon, prints its status,
/// and fails unless it then reports stopped.
const STOP_AND_CHECK: &str = r#"stop || exit 1
out=$("$b" status)
echo "$out"
case "$out" in *'"running":true'*) echo "river-pilot-daemon still reports running after stop" >&2; exit 1;; esac
"#;

/// Shell that stops the daemon at `$b` through the systemd unit the
/// installer writes when that unit runs `$b`, else through its own restart
/// loop, and starts it the same way. `systemctl` always gets a default
/// `XDG_RUNTIME_DIR`, and `$b` gets it only when the unit runs it, since the
/// unit's daemon listens there; otherwise `$b` keeps the session's
/// environment, so a daemon an older `river-pilot-daemon` started over ssh is
/// found on the socket it chose. `stop` fails when either way of stopping
/// fails. A unit serving another data directory
/// is left alone. `river-pilot-daemon stop` alone would be undone by
/// `Restart=always`, and a restart loop beside the unit's daemon would only
/// fight it for the store. `stop` also ends a restart loop an earlier
/// install left beside the unit. `start idle` is for a store just marked
/// moved: the unit is started so it serves again once a move clears the
/// marker, and a restart-loop daemon is left stopped, since `river-pilot-daemon
/// start` waits for a status an idling daemon never gives. `start` without
/// `idle` does the same for a store marked moved and prints
/// `{"running":false,"movedTo":<marker>}`; otherwise it waits up to 60 s for
/// the daemon to report running and prints its status.
#[cfg(test)]
const DAEMON_CONTROL: &str = r#"unit=""
user_runtime="${RIVER_PILOT_TEST_USER_RUNTIME_DIR:-/run/user/$(id -u)}"
units() { XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-$user_runtime}" systemctl --user "$@"; }
if command -v systemctl >/dev/null 2>&1 && units show -p ExecStart --value river-pilot-daemon.service 2>/dev/null | grep -qF "=$b "; then
  unit=1
  export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-$user_runtime}"
fi
stop() {
  if [ -n "$unit" ]; then units stop river-pilot-daemon.service || return 1; fi
  if [ -x "$b" ]; then "$b" stop >/dev/null || return 1; fi
}
start() {
  if [ "${1:-}" != idle ] && [ -f "$d/moved-to" ]; then
    start idle
    printf '{"running":false,"movedTo":%s}\n' "$(tr -d '\n' < "$d/moved-to")"
    return 0
  fi
  if [ "${1:-}" = idle ]; then if [ -n "$unit" ]; then units start river-pilot-daemon.service; fi; return 0; fi
  if [ -n "$unit" ]; then units start river-pilot-daemon.service; else "$b" start >/dev/null; fi
  i=0
  while [ $i -lt 60 ]; do
    out=$("$b" status 2>/dev/null || true)
    case "$out" in *'"running":true'*) echo "$out"; return 0;; esac
    i=$((i+1)); sleep 1
  done
  echo "$out"; return 1
}
"#;

/// A host that can take a move, as `probe_move_support` found it.
pub struct MoveHost {
    /// The daemon's data directory there, as an absolute path.
    pub data: String,
}

/// Checks in one round trip that the host can take a move: `river-pilot-daemon`
/// is installed there and has `restore --replace` and `snapshot
/// --without-branch-push`, and `rsync` is on its PATH; and that rsync can
/// run this target's ssh command. Creates `<data>/snapshots` and returns
/// the absolute data directory. Gives up after `deadline`; each line ssh
/// writes to stderr goes to `report`.
pub async fn probe_move_support(
    target: &Target,
    deadline: Duration,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<MoveHost> {
    crate::ssh::check_rsync_ssh(target)?;
    let data = remote_data();
    let daemon = river_pilot_core::flavor::current().installer.daemon_name;
    let script = format!(
        r#"set -e
{data}
mkdir -p "$d/snapshots"
echo "RIVER_PILOT_DATA $(cd "$d" && pwd -P)"
command -v rsync >/dev/null 2>&1 || echo "RIVER_PILOT_NO_RSYNC"
b="$d/daemon/current/{daemon}"
if [ ! -x "$b" ]; then echo "RIVER_PILOT_MISSING"; exit 0; fi
"$b" restore --help
"$b" snapshot --help
"#
    );
    let output = first_contact(target, &script, deadline, report).await?;
    let data = output
        .lines()
        .find_map(|line| line.strip_prefix("RIVER_PILOT_DATA "))
        .with_context(|| {
            format!(
                "probing {} printed no data directory: {}",
                target.name,
                output.trim()
            )
        })?
        .to_owned();
    crate::ssh::check_rsync_path(target, &format!("{data}/snapshots"))?;
    if output.lines().any(|line| line == "RIVER_PILOT_MISSING") {
        bail!(
            "river-pilot-daemon is not installed on {}; run `river-pilot daemon install {}` first",
            target.name,
            target.name
        );
    }
    if !output.contains("--replace") || !output.contains("--without-branch-push") {
        bail!(
            "river-pilot-daemon on {} predates moves; run `river-pilot daemon install {}` to update it first",
            target.name,
            target.name
        );
    }
    if output.lines().any(|line| line == "RIVER_PILOT_NO_RSYNC") {
        bail!(
            "{} has no rsync on its PATH; install it there (for example `sudo apt-get install rsync`)",
            target.name
        );
    }
    Ok(MoveHost { data })
}

/// Uploads `archive` to `<data>/snapshots/<name>` on the host with rsync,
/// resuming whatever an earlier attempt left there.
pub async fn upload_snapshot(
    target: &Target,
    host: &MoveHost,
    archive: &Path,
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<u64> {
    let name = archive
        .file_name()
        .context("snapshot path has no file name")?
        .to_string_lossy();
    validate_snapshot_name(&name)?;
    let bytes = fs_err::metadata(archive)?.len();
    crate::ssh::rsync(
        target,
        crate::ssh::Direction::Upload,
        archive,
        &format!("{}/snapshots/{name}", host.data),
        bytes,
        crate::ssh::IDLE,
        progress,
    )
    .await
    .with_context(|| format!("uploading {name} to {}", target.name))?;
    Ok(bytes)
}

/// Stops the daemon, restores the uploaded `<data>/snapshots/<name>` over
/// its store with `river-pilot-daemon restore --replace`, and starts the daemon
/// again, also after a failed restore. When the host's store already came
/// from move `move_id` (a retry after the restore went through but the
/// connection did not), the store is left alone and the daemon is only
/// made sure to be running; if a move back has since begun there, the
/// retry refuses and says to finish that instead. Returns the daemon's
/// status.
pub async fn restore_uploaded(
    target: &Target,
    name: &str,
    move_id: &str,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<Value> {
    validate_snapshot_name(name)?;
    let body = format!(
        r#"if [ "$(cat "$d/moved-id" 2>/dev/null)" = {move_id} ]; then
  if [ -f "$d/moved-to" ]; then
    echo "this store already came from this move and a move back has begun; finish it with \`river-pilot move back\`" >&2
    exit 3
  fi
  start
  exit 0
fi
stop
if "$b" restore --replace "$d/snapshots/"{name} >/dev/null; then
  start
else
  rc=$?
  start >/dev/null 2>&1 || true
  exit $rc
fi"#,
        move_id = crate::ssh::quote(move_id),
        name = crate::ssh::quote(name),
    );
    let output = if target.iroh_proxy.is_some() {
        run_detached_over_iroh(target, "", &body, None, PROBE_DEADLINE, report).await?
    } else {
        let data = remote_data();
        let control = daemon_control();
        let daemon = river_pilot_core::flavor::current().installer.daemon_name;
        let script = format!(
            r#"set -e
{data}
b="$d/daemon/current/{daemon}"
{control}
{body}
"#
        );
        run(target, &script, None, None, report).await?
    };
    last_json(&output).context("reading the daemon's status after restore")
}

/// What `snapshot_on_host` wrote, as the host's `river-pilot-daemon snapshot`
/// printed it.
pub struct HostSnapshot {
    pub name: String,
    pub bytes: u64,
    pub threads: u64,
    /// Worktrees on the host with uncommitted changes, which stay there.
    pub dirty_worktrees: Vec<String>,
}

/// Stops the daemon on the host, snapshots its store after checking it was
/// restored by move `expect` and has no live team state, marks the host's
/// store as moved to `moved.host`, and starts the daemon again without
/// waiting for it to report running (it idles on the marker).
pub async fn snapshot_on_host(
    target: &Target,
    moved: &river_pilot_core::migrate::MovedTo,
    expect: &str,
    name: &str,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<HostSnapshot> {
    validate_snapshot_name(name)?;
    let active_target = match &target.iroh_proxy {
        Some(proxy) if proxy.fallback_ssh => target.without_iroh(),
        Some(_) => bail!(
            "cannot snapshot and idle the daemon on {} over its own Iroh tunnel when direct-SSH fallback is disabled (stopping the daemon terminates river-pilot/ssh/1); enable direct-SSH fallback first",
            target.name
        ),
        None => target.clone(),
    };
    let marker = river_pilot_core::migrate::MovedTo {
        snapshot: format!("$d/snapshots/{name}"),
        ..moved.clone()
    };
    let data = remote_data();
    let control = daemon_control();
    let daemon = river_pilot_core::flavor::current().installer.daemon_name;
    let script = format!(
        r#"set -e
{data}
b="$d/daemon/current/{daemon}"
{control}
stop
mkdir -p "$d/snapshots"
if "$b" snapshot --without-branch-push --move-id {move_id} --expect-move-id {expect} "$d/snapshots/"{name}; then
  printf '%s' {marker} > "$d/moved-to.tmp"
  mv -f "$d/moved-to.tmp" "$d/moved-to"
  start idle
else
  rc=$?
  start >/dev/null 2>&1 || true
  exit $rc
fi
"#,
        marker = crate::ssh::quote(&serde_json::to_string(&marker)?),
        move_id = crate::ssh::quote(&moved.id),
        expect = crate::ssh::quote(expect),
        name = crate::ssh::quote(name),
    );
    let output = run(&active_target, &script, None, None, report).await?;
    let written = last_json(&output).context("reading the snapshot the host wrote")?;
    let bytes = written["bytes"]
        .as_u64()
        .context("the host's snapshot has no size")?;
    Ok(HostSnapshot {
        name: name.to_owned(),
        bytes,
        threads: written["threads"].as_u64().unwrap_or_default(),
        dirty_worktrees: written["dirtyWorktrees"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|path| path.as_str().map(str::to_owned))
            .collect(),
    })
}

/// Downloads `<data>/snapshots/<name>` from the host to `to` with rsync.
pub async fn download_snapshot(
    target: &Target,
    host: &MoveHost,
    snapshot: &HostSnapshot,
    to: &Path,
    progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<()> {
    validate_snapshot_name(&snapshot.name)?;
    if let Some(parent) = to.parent() {
        fs_err::create_dir_all(parent)?;
    }
    crate::ssh::rsync(
        target,
        crate::ssh::Direction::Download,
        to,
        &format!("{}/snapshots/{}", host.data, snapshot.name),
        snapshot.bytes,
        crate::ssh::IDLE,
        progress,
    )
    .await
    .with_context(|| format!("downloading {} from {}", snapshot.name, target.name))
}

/// Starts or stops the daemon on the host the way `DAEMON_CONTROL` does, or
/// asks for its status, and returns the status it then reports. Waits up
/// to `PROBE_DEADLINE` for the host, a Tailscale SSH check included; each
/// line ssh writes to stderr goes to `report`.
pub async fn command(
    target: &Target,
    command: &str,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<Value> {
    let daemon = river_pilot_core::flavor::current().installer.daemon_name;
    let active_target = if command == "stop" {
        match &target.iroh_proxy {
            Some(proxy) if proxy.fallback_ssh => target.without_iroh(),
            Some(_) => bail!(
                "cannot stop {daemon} on {} over its own Iroh tunnel when direct-SSH fallback is disabled (stopping the daemon terminates river-pilot/ssh/1); enable direct-SSH fallback or stop it directly on the host",
                target.name
            ),
            None => target.clone(),
        }
    } else {
        target.clone()
    };
    let action = match command {
        "start" => "start",
        "stop" => STOP_AND_CHECK,
        "status" => "\"$b\" status",
        command => bail!("river-pilot-daemon has no {command} command; use start, stop, or status"),
    };
    let data = remote_data();
    let control = daemon_control();
    let script = format!(
        r#"{data}
b="$d/daemon/current/{daemon}"
if [ ! -x "$b" ]; then echo "RIVER_PILOT_MISSING"; exit 0; fi
{control}
{action}
"#
    );
    let output = first_contact(&active_target, &script, PROBE_DEADLINE, report).await?;
    if output.trim() == "RIVER_PILOT_MISSING" {
        bail!(
            "river-pilot-daemon is not installed on {}; run `river-pilot daemon install {}`",
            target.name,
            target.name
        );
    }
    last_json(&output)
        .with_context(|| format!("reading the answer to river-pilot-daemon {command}"))
}

/// Finds in one round trip the host's platform, whether it has the build
/// for it, the build it runs, its host id, token, and config. Gives up
/// after `deadline`, waiting through a Tailscale SSH check; each line ssh
/// writes to stderr goes to `report`.
async fn probe(
    target: &Target,
    builds: &Builds,
    deadline: Duration,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<Probe> {
    let data = remote_data();
    let config_var = remote_config();
    let daemon = river_pilot_core::flavor::current().installer.daemon_name;
    let script = format!(
        r#"{case}{data}
{config_var}
if [ -x "$d/daemon/$h/{daemon}" ]; then echo "RIVER_PILOT_HAVE $p $h"; else echo "RIVER_PILOT_MISSING $p $h"; fi
b="$d/daemon/current/{daemon}"
if [ -x "$b" ]; then echo "RIVER_PILOT_CURRENT $( (sha256sum "$b" 2>/dev/null || shasum -a 256 "$b") | cut -c1-16)"; fi
printf 'RIVER_PILOT_HOST_ID %s\n' "$(tr '\n\r' '  ' < "$d/remote-control-host-id" 2>/dev/null || true)"
if [ -f "$c" ]; then echo "RIVER_PILOT_CONFIG"; fi
"#,
        case = builds.platform_case()
    );
    let output = first_contact(target, &script, deadline, report).await?;
    let mut probe = Probe {
        platform: String::new(),
        hash: String::new(),
        installed: false,
        current: None,
        host_id: None,
        config_present: false,
    };
    let value = |line: &str| {
        line.split_once(' ')
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    for line in output.lines() {
        if let Some(platform) = line.strip_prefix("RIVER_PILOT_UNSUPPORTED ") {
            bail!(
                "{} runs {platform}; River Pilot ships river-pilot-daemon for {}",
                target.name,
                builds.names()
            );
        } else if let Some(rest) = line
            .strip_prefix("RIVER_PILOT_HAVE ")
            .or_else(|| line.strip_prefix("RIVER_PILOT_MISSING "))
        {
            let (platform, hash) = rest
                .split_once(' ')
                .with_context(|| format!("unreadable probe line {line:?}"))?;
            probe.platform = platform.to_owned();
            probe.hash = hash.to_owned();
            probe.installed = line.starts_with("RIVER_PILOT_HAVE ");
        } else if line.starts_with("RIVER_PILOT_CURRENT") {
            // A hash that could not be read is no build this machine has.
            probe.current = Some(value(line).unwrap_or_else(|| "unknown".to_owned()));
        } else if line == "RIVER_PILOT_HOST_ID" {
            probe.host_id = None;
        } else if let Some(rest) = line.strip_prefix("RIVER_PILOT_HOST_ID ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                validate_host_id(trimmed)
                    .with_context(|| format!("invalid host id reported by {}", target.name))?;
                probe.host_id = Some(trimmed.to_owned());
            }
        } else if line.starts_with("RIVER_PILOT_CONFIG") {
            probe.config_present = true;
        }
    }
    if probe.platform.is_empty() {
        bail!(
            "probing {} printed no platform line; output was: {}",
            target.name,
            output.trim()
        );
    }
    Ok(probe)
}

/// Runs `script` on the host and returns its stdout. Each line ssh writes
/// to stderr, its own and the script's, goes to `report` as it arrives, so
/// a login check's URL reaches the user while River Pilot waits on it. With a
/// `deadline`, a script that has not finished that long after it started
/// on the host is killed with its ssh and the error names what it was
/// waiting for; ssh's setup before the script starts is not counted, as
/// ssh bounds it itself. Without one, ssh's keepalive still drops a dead
/// link within 30 s.
async fn run(
    target: &Target,
    script: &str,
    stdin: Option<Vec<u8>>,
    deadline: Option<Duration>,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<String> {
    let mut active_target = target.clone();
    loop {
        let tail = Mutex::new(Vec::new());
        let require_ack = active_target
            .iroh_proxy
            .as_ref()
            .is_some_and(|proxy| proxy.fallback_ssh);
        let (status, output, auth_or_host_key, started_script) = match deadline {
            Some(deadline) => {
                let saw_ready = Arc::new(AtomicBool::new(false));
                let (ready, started) = tokio::sync::oneshot::channel();
                let running = attempt(
                    &active_target,
                    script,
                    stdin.clone(),
                    &tail,
                    report,
                    Some(ReadyGate {
                        saw_ready: saw_ready.clone(),
                        notify: ready,
                        require_ack,
                    }),
                );
                let mut running = std::pin::pin!(running);
                // An ssh that ends before its script starts says why itself.
                let ended = tokio::select! {
                    ended = &mut running => Some(ended),
                    res = started => match res {
                        Ok(()) => None,
                        Err(_) => Some(running.as_mut().await),
                    },
                };
                match ended {
                    Some(ended) => {
                        let (status, output, auth_or_host_key) = ended?;
                        // Read `saw_ready` even when `running` won `tokio::select!`
                        // so a fast script that printed READY and immediately
                        // exited 255 can never be replayed over direct SSH.
                        (
                            status,
                            output,
                            auth_or_host_key,
                            saw_ready.load(Ordering::Acquire),
                        )
                    }
                    None => {
                        let (status, output, auth_or_host_key) = timeout(deadline, running)
                            .await
                            .map_err(|_| unfinished(&active_target, deadline, &tail.lock()))??;
                        (status, output, auth_or_host_key, true)
                    }
                }
            }
            None if active_target.iroh_proxy.is_some() => {
                // Wire `ready` (with `GO` ACK when fallback is armed) even with
                // no deadline so a non-idempotent script cannot execute if
                // `READY` itself is lost before direct-SSH fallback.
                let saw_ready = Arc::new(AtomicBool::new(false));
                let (ready, _started) = tokio::sync::oneshot::channel();
                let (status, output, auth_or_host_key) = attempt(
                    &active_target,
                    script,
                    stdin.clone(),
                    &tail,
                    report,
                    Some(ReadyGate {
                        saw_ready: saw_ready.clone(),
                        notify: ready,
                        require_ack,
                    }),
                )
                .await?;
                (
                    status,
                    output,
                    auth_or_host_key,
                    saw_ready.load(Ordering::Acquire),
                )
            }
            None => {
                let (status, output, auth_or_host_key) =
                    attempt(&active_target, script, stdin.clone(), &tail, report, None).await?;
                (status, output, auth_or_host_key, true)
            }
        };
        if status.success() {
            return Ok(output);
        }
        if status.code() == Some(255)
            && !started_script
            && !auth_or_host_key
            && active_target
                .iroh_proxy
                .as_ref()
                .is_some_and(|proxy| proxy.fallback_ssh)
        {
            debug!(
                remote = %target.name,
                %status,
                "ssh over Iroh failed before script started; falling back to direct ssh"
            );
            active_target = active_target.without_iroh();
            continue;
        }
        bail!(failed(&active_target, status, &tail.lock()));
    }
}

/// Runs `script`, the first ssh of a command, waiting up to `deadline` for
/// the host. Tailscale SSH's check holds the login until someone approves
/// it in a browser, and ssh gives up on a held login on its own (`Connection
/// to … timed out`, exit 255), so while a check is pending ssh starts again
/// until the script runs or `deadline` passes. A pending check means the
/// script never ran, so starting again cannot run it twice.
async fn first_contact(
    target: &Target,
    script: &str,
    deadline: Duration,
    report: &(dyn Fn(&str) + Send + Sync),
) -> Result<String> {
    let tail = Mutex::new(Vec::new());
    let mut active_target = target.clone();
    let attempts = async {
        loop {
            let checking = AtomicBool::new(false);
            let (saw_ready, ready) = if active_target.iroh_proxy.is_some() {
                let flag = Arc::new(AtomicBool::new(false));
                let (tx, _rx) = tokio::sync::oneshot::channel();
                (
                    Some(flag.clone()),
                    Some(ReadyGate {
                        saw_ready: flag,
                        notify: tx,
                        require_ack: false,
                    }),
                )
            } else {
                (None, None)
            };
            let (status, output, auth_or_host_key) = attempt(
                &active_target,
                script,
                None,
                &tail,
                &|line| {
                    if crate::ssh::tailscale_check_url(line).is_some() {
                        checking.store(true, Ordering::Relaxed);
                    }
                    report(line);
                },
                ready,
            )
            .await?;
            let started_script = saw_ready
                .as_ref()
                .is_none_or(|flag| flag.load(Ordering::Acquire));
            if status.success() {
                return Ok(output);
            }
            if status.code() == Some(255)
                && !started_script
                && !checking.load(Ordering::Relaxed)
                && !auth_or_host_key
                && active_target
                    .iroh_proxy
                    .as_ref()
                    .is_some_and(|proxy| proxy.fallback_ssh)
            {
                debug!(
                    remote = %target.name,
                    %status,
                    "first_contact over Iroh failed before script started; falling back to direct ssh"
                );
                active_target = active_target.without_iroh();
                continue;
            }
            if status.code() != Some(255) || !checking.load(Ordering::Relaxed) {
                bail!(failed(&active_target, status, &tail.lock()));
            }
            debug!(remote = %target.name, %status, "ssh gave up while the Tailscale SSH check was pending; connecting again");
            tokio::time::sleep(CHECK_RETRY_PAUSE).await;
        }
    };
    timeout(deadline, attempts)
        .await
        .map_err(|_| unfinished(&active_target, deadline, &tail.lock()))?
}

struct ReadyGate {
    saw_ready: Arc<AtomicBool>,
    notify: tokio::sync::oneshot::Sender<()>,
    require_ack: bool,
}

/// Runs `script` over one ssh, feeding it `stdin`, and returns ssh's exit
/// status, the script's stdout, and whether any stderr line reported an SSH
/// host-key or authentication failure (checked per line before `tail` caps at
/// 20 lines). With `ready`, the script prints `river_pilot_core::ssh::READY`
/// first, which is left out of its stdout, marks `saw_ready`, and rings
/// `notify`. When `require_ack` is true, the script waits on stdin for `GO\n`
/// before running so a dropped `READY` cannot execute a mutation before fallback.
async fn attempt(
    target: &Target,
    script: &str,
    stdin: Option<Vec<u8>>,
    tail: &Mutex<Vec<String>>,
    report: &(dyn Fn(&str) + Send + Sync),
    ready: Option<ReadyGate>,
) -> Result<(std::process::ExitStatus, String, bool)> {
    let require_ack = ready.as_ref().is_some_and(|gate| gate.require_ack);
    let mut child = match &ready {
        Some(gate) if gate.require_ack => {
            ssh(target, &river_pilot_core::ssh::ready_with_ack(script)).await?
        }
        Some(_) => ssh(target, &river_pilot_core::ssh::ready(script)).await?,
        None => ssh(target, script).await?,
    };
    let mut input = child.take_stdin().context("ssh stdin is not piped")?;
    let mut stdout =
        tokio::io::BufReader::new(child.take_stdout().context("ssh stdout is not piped")?);
    let stderr = child.take_stderr().context("ssh stderr is not piped")?;
    let auth_or_host_key = AtomicBool::new(false);
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<()>();
    let feeding = async move {
        if require_ack {
            if ack_rx.await.is_err() {
                drop(input);
                return Ok(());
            }
            input
                .write_all(format!("{}\n", river_pilot_core::ssh::READY_ACK).as_bytes())
                .await?;
        }
        if let Some(bytes) = stdin {
            input.write_all(&bytes).await?;
        }
        input.flush().await?;
        input.shutdown().await
    };
    let reading = async {
        let mut lines = tokio::io::BufReader::new(stderr).lines();
        while let Some(line) = lines.next_line().await? {
            debug!(remote = %target.name, "ssh: {line}");
            if river_pilot_core::ssh::is_ssh_auth_or_host_key_error(&line) {
                auth_or_host_key.store(true, Ordering::Relaxed);
            }
            report(line.trim());
            let mut tail = tail.lock();
            tail.push(line);
            if tail.len() > 20 {
                tail.remove(0);
            }
        }
        Ok::<_, std::io::Error>(())
    };
    let mut output = String::new();
    let status = async {
        let mut reading = std::pin::pin!(reading);
        let reading_output = async {
            if let Some(gate) = ready {
                let (saw_ready, before) = crate::ssh::read_ready_flag(&mut stdout).await?;
                output = before;
                if saw_ready {
                    gate.saw_ready.store(true, Ordering::Release);
                    let _ = gate.notify.send(());
                    let _ = ack_tx.send(());
                } else {
                    drop(ack_tx);
                }
            } else {
                drop(ack_tx);
            }
            stdout.read_to_string(&mut output).await?;
            anyhow::Ok(())
        };
        let work = async {
            let (fed, read) = tokio::join!(feeding, reading_output);
            if let Err(err) = fed
                && err.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(err).context("writing the script's input");
            }
            read.context("reading the script's output")?;
            child.wait().await.context("waiting for ssh")
        };
        let mut work = std::pin::pin!(work);
        let mut read_errors = false;
        let status = loop {
            tokio::select! {
                status = &mut work => break status,
                errors = &mut reading, if !read_errors => {
                    read_errors = true;
                    errors.context("reading ssh's errors")?;
                }
            }
        };
        if !read_errors {
            let _ = timeout(crate::ssh::STDERR_DRAIN, &mut reading).await;
        }
        status
    }
    .await
    .with_context(|| format!("running a script on {}", target.name))?;
    Ok((status, output, auth_or_host_key.load(Ordering::Relaxed)))
}

fn failed(target: &Target, status: std::process::ExitStatus, tail: &[String]) -> anyhow::Error {
    anyhow::anyhow!(
        "a script on {} failed ({status}): {}",
        target.name,
        tail.join("\n").trim()
    )
}

fn unfinished(target: &Target, deadline: Duration, tail: &[String]) -> anyhow::Error {
    anyhow::anyhow!(
        "ssh to {} did not finish within {}s while waiting for {}",
        target.name,
        deadline.as_secs(),
        waited_for(tail)
    )
}

/// What an ssh that never finished was waiting for, from what it last
/// wrote to stderr.
fn waited_for(tail: &[String]) -> String {
    if let Some(url) = tail
        .iter()
        .rev()
        .find_map(|line| crate::ssh::tailscale_check_url(line))
    {
        return format!(
            "the Tailscale SSH check at {url}; approve it in a browser, then run the command again"
        );
    }
    match tail.last() {
        Some(line) => format!("ssh, which last printed: {}", line.trim()),
        None => "the host to answer; ssh printed nothing".to_owned(),
    }
}

fn last_json(output: &str) -> Result<Value> {
    let line = output
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .with_context(|| format!("no JSON in the output: {}", output.trim()))?;
    Ok(serde_json::from_str(line)?)
}

/// The `config.toml` a daemon starts with: the Mac's model providers and
/// defaults, minus secrets, with remote control on. A provider keeps an
/// `env:`, `file:` or `session:` credential, or none; a key stored on the
/// Mac never leaves it and becomes `env:<ID>_API_KEY` (the provider's id in
/// capitals, `-` as `_`), so set that variable on the host. A signed-in
/// account does not travel either: the host signs in for itself.
pub fn seed(config: &Config) -> Result<String> {
    let providers: Vec<Value> = config
        .providers
        .iter()
        .map(|provider| {
            let mut provider = provider.clone();
            if let Credential::Token(_) = provider.credential {
                provider.credential = Credential::Env(key_variable(&provider.id));
            }
            serde_json::to_value(provider)
        })
        .collect::<Result<_, _>>()?;
    let seed = json!({
        "defaultModel": config.default_model,
        "defaultEffort": config.default_effort,
        "providers": providers,
        "signIns": config.sign_ins,
        "keepAwake": false,
    });
    Ok(toml::to_string_pretty(&seed)?)
}

/// The environment variable a seeded provider reads the key it had stored
/// on the Mac from.
fn key_variable(id: &str) -> String {
    format!("{}_API_KEY", id.to_ascii_uppercase().replace('-', "_"))
}

/// Whether the daemon builds `binaries` finds are a published desktop's
/// own: this process runs a published build (`app::BUILD`, from its bundle
/// or its installer's `build-id`), and no `RIVER_PILOT_DAEMON_DIR` names others.
pub fn bundled_builds_published() -> bool {
    river_pilot_core::app::BUILD.get().is_some()
        && std::env::var_os("RIVER_PILOT_DAEMON_DIR").is_none()
}

/// Where the desktop's `river-pilot` binary finds the daemon builds:
/// `RIVER_PILOT_DAEMON_DIR`, else `daemon/` in the app bundle's resources on
/// macOS, or beside the executable in a Linux bundle.
pub fn binaries() -> Result<std::path::PathBuf> {
    if let Some(directory) = std::env::var_os("RIVER_PILOT_DAEMON_DIR") {
        return Ok(directory.into());
    }
    let exe = std::env::current_exe().context("locating the river-pilot binary")?;
    let resources = if cfg!(target_os = "macos") {
        exe.parent()
            .and_then(Path::parent)
            .map(|contents| contents.join("Resources").join("daemon"))
    } else {
        exe.parent().map(|bundle| bundle.join("daemon"))
    }
    .context("the river-pilot binary is not inside an app bundle")?;
    if !resources.is_dir() {
        bail!(
            "no daemon binaries in {}; build them with `just daemon` and set RIVER_PILOT_DAEMON_DIR",
            resources.display()
        );
    }
    Ok(resources)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn install_scripts_use_the_data_root_staged_imports_go_to() {
        assert_eq!(
            DATA,
            format!("d=\"{}\"", crate::ssh::DATA_ROOT),
            "install and staged imports must agree on the daemon's data directory"
        );
        let resolve = |envs: &[(&str, &str)]| {
            let output = std::process::Command::new("sh")
                .args(["-c", &format!("{DATA}; printf '%s' \"$d\"")])
                .env_clear()
                .env("HOME", "/home/ada")
                .envs(envs.iter().copied())
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        assert_eq!(resolve(&[]), "/home/ada/.local/share/river-pilot");
        assert_eq!(resolve(&[("XDG_DATA_HOME", "/data")]), "/data/river-pilot");
        assert_eq!(
            resolve(&[
                ("XDG_DATA_HOME", "/data"),
                ("RIVER_PILOT_DATA_DIR", "/srv/river-pilot")
            ]),
            "/srv/river-pilot"
        );
    }

    #[test]
    fn daemon_control_gives_river_pilot_daemon_the_runtime_dir_only_under_the_unit() -> Result<()> {
        let bin = tempfile::tempdir()?;
        let systemctl = bin.path().join("systemctl");
        river_pilot_harness::fixture::executable(
            &systemctl,
            "#!/bin/sh\ncase \"$2\" in show) if [ -n \"$UNIT_EXE\" ]; then echo \"{ path=$UNIT_EXE ; argv[]=$UNIT_EXE run ; }\"; fi;; *) printf '%s' \"$XDG_RUNTIME_DIR\";; esac\n",
        )?;
        let seen = |unit_exe: &str| -> Result<String> {
            let script = format!(
                "b=/srv/river-pilot/daemon/current/river-pilot-daemon\nd=/srv/river-pilot\n{DAEMON_CONTROL}printf '%s|' \"${{XDG_RUNTIME_DIR-unset}}\"; units is-active river-pilot-daemon.service"
            );
            let output = std::process::Command::new("sh")
                .args(["-c", &script])
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display()))
                .env("UNIT_EXE", unit_exe)
                .output()?;
            Ok(String::from_utf8(output.stdout)?)
        };
        let runtime = format!("/run/user/{}", rustix::process::getuid());
        assert_eq!(
            seen("/srv/river-pilot/daemon/current/river-pilot-daemon")?,
            format!("{runtime}|{runtime}"),
            "river-pilot-daemon looks where the unit's daemon listens"
        );
        assert_eq!(
            seen("")?,
            format!("unset|{runtime}"),
            "without the unit, river-pilot-daemon keeps the session's environment, so an older restart-loop daemon's socket stays where it chose"
        );
        assert_eq!(
            seen("/home/ada/.local/share/river-pilot/daemon/current/river-pilot-daemon")?,
            format!("unset|{runtime}"),
            "a unit for another data directory is not this daemon's"
        );
        Ok(())
    }

    #[test]
    fn seeds_keep_providers_and_drop_secrets() {
        // Every default provider, whatever this environment sets up.
        let mut config = Config {
            providers: river_pilot_core::provider::defaults_where(|_| true),
            ..Config::default()
        };
        let stored = |id: &str| {
            let mut provider = river_pilot_core::provider::Provider::new(
                id,
                river_pilot_core::provider::Api::Chat,
                "https://example.com/v1",
                Credential::Token("sk-secret".into()),
            );
            provider.name = id.to_owned();
            provider
        };
        config.providers.push(stored("my-local"));
        config.providers.push(river_pilot_core::provider::Provider {
            credential: Credential::Env("MY_KEY".into()),
            ..stored("env-keyed")
        });
        config.providers.push(river_pilot_core::provider::Provider {
            credential: Credential::Session("svc".into()),
            ..stored("signed-in")
        });
        let seed = seed(&config).unwrap();
        assert!(!seed.contains("sk-secret"), "{seed}");
        let parsed: Config = toml::from_str(&seed).unwrap();
        let credential = |id: &str| {
            parsed
                .providers
                .iter()
                .find(|provider| provider.id == id)
                .unwrap()
                .credential
                .clone()
        };
        assert_eq!(
            credential("my-local"),
            Credential::Env("MY_LOCAL_API_KEY".into())
        );
        assert_eq!(credential("env-keyed"), Credential::Env("MY_KEY".into()));
        assert_eq!(credential("signed-in"), Credential::Session("svc".into()));
        assert_eq!(
            credential("openai"),
            Credential::Env("OPENAI_API_KEY".into())
        );
        assert_eq!(parsed.providers.len(), config.providers.len());
        assert!(!parsed.keep_awake);
    }

    /// A stand-in for ssh that takes `setup` seconds before it runs the
    /// remote script, the last argument, as sshd's login shell does.
    fn slow_ssh(dir: &std::path::Path, setup: Duration) -> Result<Target> {
        let path = dir.join("slow-ssh");
        river_pilot_harness::fixture::executable(
            &path,
            format!(
                "#!/bin/sh\n{}sleep {}\nfor last; do :; done\nexec sh -c \"$last\"\n",
                river_pilot_harness::fixture::SSH_SETTINGS,
                setup.as_secs_f32()
            ),
        )?;
        Ok(Target {
            name: "box".into(),
            program: path,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: None,
        })
    }

    /// A script's deadline counts from when it starts on the host: an ssh
    /// slower to set up than the deadline still runs it, and its `READY`
    /// stays out of the output; a script that runs past the deadline once
    /// started is cut then.
    #[tokio::test]
    async fn a_script_s_deadline_starts_when_it_runs_on_the_host() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let deadline = Duration::from_millis(500);
        let setup = deadline * 4;
        let target = slow_ssh(dir.path(), setup)?;
        let output = run(&target, "echo ran", None, Some(deadline), &|_| {}).await?;
        assert_eq!(output, "ran\n");
        let started = std::time::Instant::now();
        let error = run(&target, "exec sleep 30", None, Some(deadline), &|_| {})
            .await
            .expect_err("a script past its deadline is cut");
        let took = started.elapsed();
        assert!(format!("{error:#}").contains("did not finish"), "{error:#}");
        assert!(took >= setup + deadline, "{took:?}");
        assert!(took < setup + deadline + Duration::from_secs(5), "{took:?}");
        Ok(())
    }

    /// The variables `daemon_script` decides, as a daemon stand-in prints
    /// them (`u` for unset): the dev and test ones, then the directories.
    const DUMP: &str = r#"env_check="${RIVER_PILOT_DEV-u},${RIVER_PILOT_DEV_DAEMON-u},${RIVER_PILOT_TEST_MODE-u},${RIVER_PILOT_HOME-u},${RIVER_PILOT_DATA_DIR-u},${RIVER_PILOT_CONFIG_DIR-u},${XDG_DATA_HOME-u},${XDG_CONFIG_HOME-u},${XDG_STATE_HOME-u},${XDG_RUNTIME_DIR-u}""#;
    const ALL_UNSET: &str = "u,u,u,u,u,u,u,u,u,u";
    /// Every one unset but the session's own sockets' directories, which
    /// an installation with no host id to check its daemon by follows.
    const SESSION_SOCKETS: &str = "u,u,u,u,u,u,u,u,/elsewhere/xdg-state,/elsewhere/xdg-run";

    /// `script` run by `sh` in a session that holds only `HOME`, a `PATH`
    /// with `bin` first, and `envs`.
    fn session(
        script: &str,
        home: &Path,
        bin: &Path,
        envs: &[(&str, &std::ffi::OsStr)],
    ) -> Result<std::process::Output> {
        Ok(std::process::Command::new("sh")
            .args(["-c", script])
            .env_clear()
            .env("HOME", home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .envs(envs.iter().copied())
            .output()?)
    }

    /// A folder of stand-ins for the service managers that answer as a
    /// machine with no user manager does: no test reaches this machine's
    /// own (`river_pilot_harness::fixture::service_manager_stand_ins`).
    fn no_user_manager(root: &Path) -> Result<std::path::PathBuf> {
        let bin = root.join("no-user-manager");
        river_pilot_harness::fixture::service_manager_stand_ins(&bin, &root.join("calls"))?;
        Ok(bin)
    }

    #[test]
    fn daemon_script_supports_standalone_and_app_bundled_layouts() -> Result<()> {
        let home = tempfile::tempdir()?;
        let bin = no_user_manager(home.path())?;
        let app_bin = home
            .path()
            .join("Applications/River Pilot.app/Contents/MacOS/river-pilot");
        let user_runtime = home.path().join("run-user");
        let script = daemon_script_with(
            "link",
            &app_bin.to_string_lossy(),
            &user_runtime.to_string_lossy(),
        );
        let inherited: [(&str, &std::ffi::OsStr); 10] = [
            ("RIVER_PILOT_DEV", "1".as_ref()),
            ("RIVER_PILOT_DEV_DAEMON", "1".as_ref()),
            ("RIVER_PILOT_TEST_MODE", "1".as_ref()),
            ("RIVER_PILOT_HOME", "/elsewhere/profile".as_ref()),
            ("RIVER_PILOT_DATA_DIR", "/elsewhere/data".as_ref()),
            ("RIVER_PILOT_CONFIG_DIR", "/elsewhere/config".as_ref()),
            ("XDG_DATA_HOME", "/elsewhere/xdg-data".as_ref()),
            ("XDG_CONFIG_HOME", "/elsewhere/xdg-config".as_ref()),
            ("XDG_STATE_HOME", "/elsewhere/xdg-state".as_ref()),
            ("XDG_RUNTIME_DIR", "/elsewhere/xdg-run".as_ref()),
        ];
        let run_in = || -> Result<String> {
            let output = session(&script, home.path(), &bin, &inherited)?;
            assert!(output.status.success(), "{output:?}");
            Ok(String::from_utf8(output.stdout)?)
        };

        assert_eq!(run_in()?.trim(), "RIVER_PILOT_MISSING");

        fs_err::create_dir_all(app_bin.parent().unwrap())?;
        river_pilot_harness::fixture::executable(
            &app_bin,
            format!("#!/bin/sh\n{DUMP}\nprintf 'bundle:%s|%s' \"$*\" \"$env_check\"\n"),
        )?;
        assert_eq!(run_in()?, format!("bundle:daemon link|{SESSION_SOCKETS}"));

        let launcher = home.path().join(".local/bin/river-pilot");
        fs_err::create_dir_all(launcher.parent().unwrap())?;
        river_pilot_harness::fixture::executable(
            &launcher,
            format!("#!/bin/sh\n{DUMP}\nprintf 'launcher:%s|%s' \"$*\" \"$env_check\"\n"),
        )?;
        assert_eq!(run_in()?, format!("launcher:daemon link|{SESSION_SOCKETS}"));

        let standalone = home
            .path()
            .join(".local/share/river-pilot/daemon/current/river-pilot-daemon");
        fs_err::create_dir_all(standalone.parent().unwrap())?;
        river_pilot_harness::fixture::executable(
            &standalone,
            format!("#!/bin/sh\n{DUMP}\nprintf 'standalone:%s|%s' \"$*\" \"$env_check\"\n"),
        )?;
        // An installation with no host id to check its daemon by (one not
        // yet started, say) is reached where the session's own sockets
        // are, as before.
        assert_eq!(run_in()?, format!("standalone:link|{SESSION_SOCKETS}"));
        // With one, the default socket, unless only the session's answers
        // as its daemon: here neither answers.
        fs_err::write(
            home.path()
                .join(".local/share/river-pilot/remote-control-host-id"),
            "default-id\n",
        )?;
        assert_eq!(run_in()?, format!("standalone:link|{ALL_UNSET}"));

        // Where systemd runs `river-pilot-daemon.service` (even stopped), the
        // unit's binary runs, with only the directories its own
        // `Environment=` names, spaces in them kept.
        let systemd = home.path().join("systemd");
        fs_err::create_dir_all(&systemd)?;
        let systemd_root = home.path().join("service data with spaces");
        let systemd_rt = home.path().join("service runtime with spaces");
        let systemd_bin = systemd_root.join("daemon/current/river-pilot-daemon");
        fs_err::create_dir_all(systemd_bin.parent().unwrap())?;
        river_pilot_harness::fixture::executable(
            &systemd_bin,
            format!("#!/bin/sh\n{DUMP}\nprintf 'systemd:%s|%s' \"$*\" \"$env_check\"\n"),
        )?;
        let unit = |exec: &Path| -> Result<()> {
            river_pilot_harness::fixture::executable(
                &systemd.join("systemctl"),
                format!(
                    r#"#!/bin/sh
[ "$XDG_RUNTIME_DIR" = '{runtime}' ] || exit 1
case "$*" in
  *"-p ExecStart"*)
    printf '{{ path={exec} ; argv[]={exec} run ; ignore_errors=no ; start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }}\n'
    ;;
  *"-p Environment"*)
    printf '"RIVER_PILOT_DATA_DIR={root}" "XDG_RUNTIME_DIR={rt}" "IGNORED_SECRET=with spaces"\n'
    ;;
esac
"#,
                    runtime = user_runtime.display(),
                    exec = exec.display(),
                    root = systemd_root.display(),
                    rt = systemd_rt.display(),
                ),
            )
        };
        unit(&systemd_bin)?;
        let output = session(&script, home.path(), &systemd, &inherited)?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!(
                "systemd:link|u,u,u,u,{},u,u,u,u,{}",
                systemd_root.display(),
                systemd_rt.display()
            )
        );
        // A unit that runs another program, such as the app, takes no
        // `link` argument meant for `river-pilot-daemon`: the default one runs.
        unit(&app_bin)?;
        let output = session(&script, home.path(), &systemd, &inherited)?;
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("standalone:link|{ALL_UNSET}")
        );

        // A session's `RIVER_PILOT_DATA_DIR` naming another installation is no
        // reason to leave the default one.
        let other_root = home.path().join("other-installation");
        let other_bin = other_root.join("daemon/current/river-pilot-daemon");
        fs_err::create_dir_all(other_bin.parent().unwrap())?;
        river_pilot_harness::fixture::executable(&other_bin, "#!/bin/sh\nprintf 'OTHER'\n")?;
        let output = session(
            &script,
            home.path(),
            &bin,
            &[("RIVER_PILOT_DATA_DIR", other_root.as_os_str())],
        )?;
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("standalone:link|{ALL_UNSET}")
        );

        // With no default installation, one in another data directory is
        // still reached through `RIVER_PILOT_DATA_DIR`, the dev and test
        // overrides cleared.
        let custom_home = tempfile::tempdir()?;
        let custom_script = daemon_script_with(
            "link",
            &custom_home
                .path()
                .join("Applications/River Pilot.app/Contents/MacOS/river-pilot")
                .to_string_lossy(),
            &custom_home.path().join("run-user").to_string_lossy(),
        );
        let custom_root = custom_home.path().join("srv-river-pilot");
        let custom_bin = custom_root.join("daemon/current/river-pilot-daemon");
        fs_err::create_dir_all(custom_bin.parent().unwrap())?;
        river_pilot_harness::fixture::executable(
            &custom_bin,
            format!("#!/bin/sh\n{DUMP}\nprintf 'custom:%s|%s' \"$*\" \"$env_check\"\n"),
        )?;
        let output = session(
            &custom_script,
            custom_home.path(),
            &bin,
            &[
                ("RIVER_PILOT_DEV", "1".as_ref()),
                ("RIVER_PILOT_DEV_DAEMON", "1".as_ref()),
                ("RIVER_PILOT_TEST_MODE", "1".as_ref()),
                ("RIVER_PILOT_DATA_DIR", custom_root.as_os_str()),
            ],
        )?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("custom:link|u,u,u,u,{},u,u,u,u,u", custom_root.display())
        );

        let public = daemon_script("link");
        assert!(
            public.contains("$HOME/.local/share/river-pilot/daemon/current/river-pilot-daemon")
        );
        assert!(public.contains("$HOME/.local/bin/river-pilot"));
        assert!(public.contains("/Applications/River Pilot.app/Contents/MacOS/river-pilot"));
        assert!(public.contains("$d/daemon/current/river-pilot-daemon"));
        assert!(public.contains(
            r#"user_runtime="${RIVER_PILOT_TEST_USER_RUNTIME_DIR:-/run/user/$(id -u)}""#
        ));
        Ok(())
    }

    /// The link's own command, `river_pilot_core::ssh::bridge(daemon_script(…))`,
    /// reaches the installed daemon whatever the host's login shell, which
    /// sshd runs it through (`<shell> -c <command>`), under each one
    /// installed here. Under fish, the script's test for a backslash
    /// (`'\'`) once left the command unparsed, so no link to a host whose
    /// login shell is fish came up; under csh and tcsh, any newline did.
    #[test]
    fn the_link_reaches_the_daemon_whatever_the_host_s_login_shell() -> Result<()> {
        let home = tempfile::tempdir()?;
        let bin = no_user_manager(home.path())?;
        let script = daemon_script_with(
            "link",
            &home.path().join("no-app/river-pilot").to_string_lossy(),
            &home.path().join("run-user").to_string_lossy(),
        );
        let standalone = home
            .path()
            .join(".local/share/river-pilot/daemon/current/river-pilot-daemon");
        fs_err::create_dir_all(standalone.parent().unwrap())?;
        river_pilot_harness::fixture::executable(
            &standalone,
            format!("#!/bin/sh\n{DUMP}\nprintf 'standalone:%s|%s' \"$*\" \"$env_check\"\n"),
        )?;
        let command = river_pilot_core::ssh::bridge(&script);
        // One argument of the login shell's, well under the 128 KiB Linux
        // takes in one.
        let linked = river_pilot_core::ssh::bridge(&daemon_script("link")).len();
        assert!(linked < 32 << 10, "the link's command is {linked} bytes");
        let expected = format!(
            "\n{}\nstandalone:link|{ALL_UNSET}",
            river_pilot_core::ssh::READY
        );
        for (name, shell) in river_pilot_harness::fixture::login_shells()? {
            let output = std::process::Command::new(&shell)
                .args(["-c", &command])
                .env_clear()
                .env("HOME", home.path())
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()?;
            assert!(
                output.status.success(),
                "under {name} ({}): {output:?}",
                shell.display()
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "under {name} ({}): {}",
                shell.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    #[test]
    fn daemon_script_isolates_nondefault_root_from_conflicting_socket_overrides() -> Result<()> {
        let home = tempfile::tempdir()?;
        let bin = no_user_manager(home.path())?;
        let script = daemon_script_with(
            "link",
            &home
                .path()
                .join("Applications/River Pilot.app/Contents/MacOS/river-pilot")
                .to_string_lossy(),
            &home.path().join("run-user").to_string_lossy(),
        );
        let custom_root = home.path().join("srv-river-pilot");
        let custom_bin = custom_root.join("daemon/current/river-pilot-daemon");
        fs_err::create_dir_all(custom_bin.parent().unwrap())?;
        fs_err::write(custom_root.join("remote-control-host-id"), "custom-team-id")?;
        river_pilot_harness::fixture::executable(
            &custom_bin,
            r#"#!/bin/sh
if [ "$1" = "status" ]; then
  if [ -n "${XDG_RUNTIME_DIR:-}" ]; then
    printf '%s\n' "${TEST_ENV_STATUS:-{\"running\":false}}"
  else
    printf '%s\n' "${TEST_CLEAN_STATUS:-{\"running\":false}}"
  fi
  exit 0
fi
printf 'exec:%s|rt=%s|st=%s|data=%s' "$*" "${XDG_RUNTIME_DIR-unset}" "${XDG_STATE_HOME-unset}" "${RIVER_PILOT_DATA_DIR-unset}"
"#,
        )?;
        let run_case = |clean_status: &str, env_status: &str| {
            session(
                &script,
                home.path(),
                &bin,
                &[
                    ("RIVER_PILOT_DATA_DIR", custom_root.as_os_str()),
                    ("XDG_RUNTIME_DIR", "/elsewhere/run".as_ref()),
                    ("XDG_STATE_HOME", "/elsewhere/state".as_ref()),
                    ("TEST_CLEAN_STATUS", clean_status.as_ref()),
                    ("TEST_ENV_STATUS", env_status.as_ref()),
                ],
            )
        };
        let cleared = format!("exec:link|rt=unset|st=unset|data={}", custom_root.display());

        // The default socket answers as this installation's daemon while the
        // session's runtime directory holds another: the default one.
        let out = run_case(
            r#"{"running":true,"host":"custom-team-id"}"#,
            r#"{"running":true,"host":"other-personal-id"}"#,
        )?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout)?, cleared);

        // This installation's daemon is stopped and the session's names
        // another, running: never the other one.
        let out = run_case(
            r#"{"running":false}"#,
            r#"{"running":true,"host":"other-personal-id"}"#,
        )?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout)?, cleared);

        // Another daemon on the default socket, another on the session's:
        // refused.
        let out = run_case(
            r#"{"running":true,"host":"other-default-id"}"#,
            r#"{"running":true,"host":"other-personal-id"}"#,
        )?;
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("does not match"),
            "{out:?}"
        );

        // This installation's daemon answers only on the session's socket:
        // the session's directories are kept.
        let out = run_case(
            r#"{"running":false}"#,
            r#"{"running":true,"host":"custom-team-id"}"#,
        )?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stdout)?,
            format!(
                "exec:link|rt=/elsewhere/run|st=/elsewhere/state|data={}",
                custom_root.display()
            )
        );

        // Only the top-level `host` counts, never one nested in a list.
        let nested = r#"{"clients":[{"host":"custom-team-id","note":"\"host\":\"custom-team-id\""}],"host":"personal-hub-id","hosts":[{"id":"custom-team-id","host":"custom-team-id","shared":true}],"name":"host","running":true}"#;
        let out = run_case(r#"{"running":false}"#, nested)?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout)?, cleared);
        let out = run_case(nested, nested)?;
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("does not match"),
            "{out:?}"
        );
        Ok(())
    }

    #[test]
    fn daemon_script_no_fallback_omits_fallback_remote_daemon_branch() -> Result<()> {
        let mut custom = river_pilot_installer::InstallerFlavor::OSS;
        custom.slug = "river-pilot-custom";
        custom.executable_name = "river-pilot-custom";
        custom.daemon_name = "river-pilot-custom-daemon";
        custom.systemd_daemon_unit = "river-pilot-custom-daemon.service";
        custom.fallback_remote_daemon = Some(river_pilot_installer::RemoteDaemonFallback {
            systemd_unit: "legacy-remote-daemon.service",
            daemon_name: "legacy-remote-daemon",
            slug: "legacy-remote",
            event_prefix: "legacy-remote-",
        });

        let with_fb = daemon_script_for_flavor("link", custom, true);
        assert!(
            with_fb.contains("legacy-remote-daemon.service")
                && with_fb
                    .contains(".local/share/legacy-remote/daemon/current/legacy-remote-daemon"),
            "rolling-upgrade daemon_script must keep fallback_remote_daemon: {with_fb}"
        );

        let without_fb = daemon_script_for_flavor("hosts allow peer --json", custom, false);
        assert!(
            !without_fb.contains("legacy-remote-daemon")
                && !without_fb.contains("legacy-remote")
                && !without_fb.contains("fb_exec")
                && !without_fb.contains("fb_b="),
            "daemon_script_no_fallback must omit fallback_remote_daemon: {without_fb}"
        );
        assert!(
            without_fb.contains("river-pilot-custom-daemon.service")
                && without_fb.contains(
                    ".local/share/river-pilot-custom/daemon/current/river-pilot-custom-daemon"
                )
                && without_fb.contains("RIVER_PILOT_MISSING"),
            "daemon_script_no_fallback must still discover the active flavor's daemon: {without_fb}"
        );

        // Execute against a remote home containing ONLY the legacy fallback
        // daemon: `without_fb` must print RIVER_PILOT_MISSING rather than
        // executing the legacy daemon.
        let home = tempfile::tempdir()?;
        let bin = no_user_manager(home.path())?;
        let legacy_bin = home
            .path()
            .join(".local/share/legacy-remote/daemon/current/legacy-remote-daemon");
        fs_err::create_dir_all(legacy_bin.parent().unwrap())?;
        river_pilot_harness::fixture::executable(&legacy_bin, "#!/bin/sh\necho LEGACY_RAN\n")?;
        let script_exec = daemon_script_with_fallback(
            "hosts allow peer --json",
            &home.path().join("no-app").to_string_lossy(),
            &home.path().join("run-user").to_string_lossy(),
            custom,
            false,
        );
        let out = session(&script_exec, home.path(), &bin, &[])?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8(out.stdout)?.trim(),
            "RIVER_PILOT_MISSING",
            "unmigrated host with only legacy fallback daemon must report RIVER_PILOT_MISSING"
        );

        let current_no_fb = daemon_script_no_fallback("hosts allow peer --json");
        assert!(!current_no_fb.contains("fb_exec") && !current_no_fb.contains("fb_b="));
        Ok(())
    }

    #[test]
    fn daemon_script_reports_fresh_migration_progress_and_ignores_stale() -> Result<()> {
        let home = tempfile::tempdir()?;
        let bin = no_user_manager(home.path())?;
        let flavor = river_pilot_installer::InstallerFlavor::OSS;
        let script = daemon_script_with_fallback(
            "link",
            &home.path().join("no-app").to_string_lossy(),
            &home.path().join("run-user").to_string_lossy(),
            flavor,
            false,
        );

        // Fresh migration-progress.json -> emits RIVER_PILOT_MIGRATING <json>.
        let progress = home
            .path()
            .join(".local/state")
            .join(flavor.slug)
            .join("migration-progress.json");
        fs_err::create_dir_all(progress.parent().unwrap())?;
        fs_err::write(
            &progress,
            r#"{"version":1,"phase":"migrating_captures","phaseLabel":"Linking captures","percent":47,"reason":"Large history"}"#,
        )?;
        let out = session(&script, home.path(), &bin, &[])?;
        assert!(out.status.success(), "{out:?}");
        let stdout = String::from_utf8(out.stdout)?;
        let line = stdout.trim();
        assert!(
            line.starts_with("RIVER_PILOT_MIGRATING "),
            "fresh migration-progress.json must emit RIVER_PILOT_MIGRATING, got: {line:?}"
        );
        let parsed: serde_json::Value =
            serde_json::from_str(line.strip_prefix("RIVER_PILOT_MIGRATING ").unwrap())?;
        assert_eq!(parsed["phase"], "migrating_captures");
        assert_eq!(parsed["percent"], 47);

        // Empty migration-progress.json (or TOCTOU race) must fall through cleanly!
        fs_err::write(&progress, "")?;
        let out_empty = session(&script, home.path(), &bin, &[])?;
        assert!(out_empty.status.success(), "{out_empty:?}");
        assert_eq!(
            String::from_utf8(out_empty.stdout)?.trim(),
            "RIVER_PILOT_MISSING",
            "empty migration-progress.json must fall through to RIVER_PILOT_MISSING"
        );

        // Stale migration-progress.json (mtime > 2 minutes old) must be ignored!
        fs_err::write(
            &progress,
            r#"{"version":1,"phase":"migrating_captures","phaseLabel":"Stale","percent":99}"#,
        )?;
        let stale_touch = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(&progress)
            .status()?;
        assert!(stale_touch.success(), "touch -d failed");
        let out_stale = session(&script, home.path(), &bin, &[])?;
        assert!(out_stale.status.success(), "{out_stale:?}");
        assert_eq!(
            String::from_utf8(out_stale.stdout)?.trim(),
            "RIVER_PILOT_MISSING",
            "stale (>2m) migration-progress.json must fall through to RIVER_PILOT_MISSING"
        );

        // Aged `needs_recovery` status (mtime > 2 minutes old) MUST stay visible
        // through the discovery script even when a target executable is already
        // installed on disk (e.g. target activation failed after publishing
        // `daemon/current`), so remote clients surface recovery instructions
        // instead of executing a broken target or showing "click Update to install"!
        let installed_bin = home
            .path()
            .join(".local/share")
            .join(flavor.slug)
            .join("daemon/current")
            .join(flavor.daemon_name);
        fs_err::create_dir_all(installed_bin.parent().unwrap())?;
        fs_err::write(
            &installed_bin,
            "#!/bin/sh\necho BROKEN_TARGET_EXECUTED\nexit 1\n",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs_err::set_permissions(&installed_bin, std::fs::Permissions::from_mode(0o755))?;
        }
        fs_err::write(
            &progress,
            r#"{"version":1,"phase":"needs_recovery","phaseLabel":"Manual recovery required","reason":"Legacy store is already claimed","detail":"See NEEDS-RECOVERY.txt"}"#,
        )?;
        let aged_recovery_touch = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(&progress)
            .status()?;
        assert!(aged_recovery_touch.success(), "touch -t failed");
        let out_aged_recovery = session(&script, home.path(), &bin, &[])?;
        assert!(out_aged_recovery.status.success(), "{out_aged_recovery:?}");
        let recovery_line = String::from_utf8(out_aged_recovery.stdout)?;
        let recovery_line = recovery_line.trim();
        assert!(
            recovery_line.starts_with("RIVER_PILOT_MIGRATING "),
            "aged needs_recovery must emit RIVER_PILOT_MIGRATING even with installed target bin, got: {recovery_line:?}"
        );
        let parsed_recovery: serde_json::Value = serde_json::from_str(
            recovery_line
                .strip_prefix("RIVER_PILOT_MIGRATING ")
                .unwrap(),
        )?;
        assert_eq!(parsed_recovery["phase"], "needs_recovery");
        fs_err::remove_file(&installed_bin)?;

        // Once migration-progress.json is removed and daemon still absent -> RIVER_PILOT_MISSING.
        fs_err::remove_file(&progress)?;
        let out_missing = session(&script, home.path(), &bin, &[])?;
        assert!(out_missing.status.success(), "{out_missing:?}");
        assert_eq!(
            String::from_utf8(out_missing.stdout)?.trim(),
            "RIVER_PILOT_MISSING"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_with_no_deadline_does_not_rerun_started_script_over_direct_ssh() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let counter = dir.path().join("runs.log");
        let fake_ssh = dir.path().join("fake-install-ssh");
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "-G" ]; then exit 1; fi
done
printf '\nRIVER_PILOT_READY\n'
echo "ran" >> '{counter}'
echo "network dropped mid-restore" >&2
exit 255
"#,
                counter = counter.display(),
            ),
        )?;
        let target = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
        };
        let err = run(&target, "echo side-effect", None, None, &|_| {}).await;
        assert!(err.is_err(), "mid-script exit 255 must fail");
        let runs = fs_err::read_to_string(&counter)?;
        assert_eq!(
            runs.lines().count(),
            1,
            "non-idempotent script that already printed RIVER_PILOT_READY must NOT re-run over direct SSH: {runs:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_and_first_contact_fall_back_to_direct_ssh_when_iroh_exits_255_before_ready()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("fallback-calls.log");
        let fake_ssh = dir.path().join("fake-fallback-ssh");
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) has_proxy=1 ;;
    -G) exit 1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then
  echo "iroh" >> '{log}'
  echo "iroh-proxy: connection failed before ready" >&2
  exit 255
fi
echo "direct" >> '{log}'
for last; do :; done
exec sh -c "$last"
"#,
                log = log.display(),
            ),
        )?;
        let target = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
        };

        // 1. `run` with `Some(deadline)` falls back cleanly on pre-READY exit 255.
        let out_deadline = run(
            &target,
            "echo fallback-ok",
            None,
            Some(Duration::from_secs(10)),
            &|_| {},
        )
        .await?;
        assert_eq!(out_deadline.trim(), "fallback-ok");

        // 2. `run` with `None` deadline falls back cleanly on pre-READY exit 255.
        let out_no_deadline = run(&target, "echo fallback-ok", None, None, &|_| {}).await?;
        assert_eq!(out_no_deadline.trim(), "fallback-ok");

        // 3. `first_contact` falls back cleanly on pre-READY exit 255.
        let out_first = first_contact(
            &target,
            "echo fallback-ok",
            Duration::from_secs(10),
            &|_| {},
        )
        .await?;
        assert_eq!(out_first.trim(), "fallback-ok");

        let calls: Vec<String> = fs_err::read_to_string(&log)?
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            calls,
            vec!["iroh", "direct", "iroh", "direct", "iroh", "direct"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_with_deadline_never_replays_immediate_exit_255_after_ready() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let counter = dir.path().join("runs.log");
        let fake_ssh = dir.path().join("fake-fast-255-ssh");
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "-G" ]; then exit 1; fi
done
printf '\nRIVER_PILOT_READY\n'
echo "ran" >> '{counter}'
exit 255
"#,
                counter = counter.display(),
            ),
        )?;
        let target = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
        };
        // Repeat 20 times to exercise both tokio::select! winner orderings.
        for i in 1..=20usize {
            let err = run(
                &target,
                "echo side-effect",
                None,
                Some(Duration::from_secs(10)),
                &|_| {},
            )
            .await;
            assert!(err.is_err(), "iteration {i}: exit 255 must fail");
            let runs = fs_err::read_to_string(&counter)?.lines().count();
            assert_eq!(
                runs, i,
                "iteration {i}: immediate post-READY exit 255 must NEVER replay over direct SSH"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn run_and_first_contact_never_fall_back_on_ssh_host_key_or_auth_errors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (label, stderr_msg) in [
            (
                "host-key",
                "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nHost key verification failed.",
            ),
            ("auth", "Permission denied (publickey)."),
        ] {
            let log = dir.path().join(format!("{label}.log"));
            let fake_ssh = dir.path().join(format!("fake-auth-ssh-{label}"));
            river_pilot_harness::fixture::executable(
                &fake_ssh,
                format!(
                    r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    -G) exit 1 ;;
    ProxyCommand=*) has_proxy=1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then echo "iroh" >> '{log}'; else echo "direct" >> '{log}'; fi
cat >&2 <<'EOF'
{stderr_msg}
EOF
exit 255
"#,
                    log = log.display(),
                ),
            )?;
            let target = Target {
                name: "box".into(),
                program: fake_ssh,
                destination: "box".into(),
                forward_agent: false,
                ssh_options: Vec::new(),
                iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                    endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                        .into(),
                    command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                    fallback_ssh: true,
                }),
            };
            assert!(
                run(
                    &target,
                    "echo hi",
                    None,
                    Some(Duration::from_secs(10)),
                    &|_| {}
                )
                .await
                .is_err()
            );
            assert!(run(&target, "echo hi", None, None, &|_| {}).await.is_err());
            assert!(
                first_contact(&target, "echo hi", Duration::from_secs(10), &|_| {})
                    .await
                    .is_err()
            );
            let calls: Vec<String> = fs_err::read_to_string(&log)?
                .lines()
                .map(str::to_owned)
                .collect();
            assert_eq!(
                calls,
                vec!["iroh", "iroh", "iroh"],
                "{label}: run and first_contact must NEVER fall back on SSH auth/host-key error: {calls:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn start_over_iroh_completes_detached_swap_when_stopping_old_daemon_cuts_tunnel()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let remote_home = dir.path().join("remote-home");
        let tunnel_state = dir.path().join("daemon-running");
        fs_err::create_dir_all(&remote_home)?;
        fs_err::write(&tunnel_state, "old-running\n")?;

        let old_hash = "1111111111111111";
        let new_hash = "2222222222222222";
        let daemon_root = remote_home.join(".local/share/river-pilot/daemon");
        let old_dir = daemon_root.join(old_hash);
        let new_dir = daemon_root.join(new_hash);
        fs_err::create_dir_all(&old_dir)?;
        fs_err::create_dir_all(&new_dir)?;

        // Old daemon: `stop` deletes `tunnel_state` (simulating the old daemon
        // tearing down its `river-pilot/ssh/1` endpoint so Iroh connections fail
        // until the new daemon starts).
        river_pilot_harness::fixture::executable(
            &old_dir.join("river-pilot-daemon"),
            format!(
                r#"#!/bin/sh
case "$1" in
  stop)
    rm -f '{state}'
    sleep 1
    echo '{{"running":false}}'
    ;;
  status)
    if [ -f '{state}' ]; then
      echo '{{"running":true,"version":"daemon {old_hash}","pid":101}}'
    else
      echo '{{"running":false}}'
    fi
    ;;
esac
"#,
                state = tunnel_state.display(),
            ),
        )?;

        // New daemon: `start` recreates `tunnel_state` (bringing `river-pilot/ssh/1`
        // back up) and `status` reports the new build hash.
        let new_bin_path = new_dir.join("river-pilot-daemon");
        river_pilot_harness::fixture::executable(
            &new_bin_path,
            format!(
                r#"#!/bin/sh
case "$1" in
  start)
    echo "new-running" > '{state}'
    ;;
  stop)
    rm -f '{state}'
    echo '{{"running":false}}'
    ;;
  status)
    if [ -f '{state}' ]; then
      echo '{{"running":true,"version":"daemon {new_hash}","pid":202}}'
    else
      echo '{{"running":false}}'
    fi
    ;;
esac
"#,
                state = tunnel_state.display(),
            ),
        )?;
        std::os::unix::fs::symlink(&old_dir, daemon_root.join("current"))?;

        let no_systemd = no_user_manager(dir.path())?;
        let tunnel_log = dir.path().join("tunnel.log");
        let fake_ssh = dir.path().join("iroh-tunnel-ssh");
        // Simulates an Iroh-only SSH tunnel: refuses connections with exit 255
        // whenever `tunnel_state` is absent (while the old daemon is stopped
        // and the new daemon has not started yet).
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
{settings}
has_proxy=0
for arg in "$@"; do
  case "$arg" in ProxyCommand=*) has_proxy=1 ;; esac
done
if [ "$has_proxy" = "1" ] && [ ! -f '{state}' ]; then
  echo "tunnel-down" >> '{tlog}'
  echo "iroh-proxy: remote endpoint unavailable" >&2
  exit 255
fi
if [ "$has_proxy" = "1" ]; then echo "iroh-ok" >> '{tlog}'; else echo "direct-ok" >> '{tlog}'; fi
for last; do :; done
export HOME='{home}' PATH='{bin}':"$PATH"
unset RIVER_PILOT_DATA_DIR RIVER_PILOT_CONFIG_DIR XDG_DATA_HOME XDG_CONFIG_HOME
exec sh -c "$last"
"#,
                settings = river_pilot_harness::fixture::SSH_SETTINGS,
                state = tunnel_state.display(),
                tlog = tunnel_log.display(),
                home = remote_home.display(),
                bin = no_systemd.display(),
            ),
        )?;

        let build = Build {
            platform: "linux-x86_64".into(),
            hash: new_hash.into(),
            size: fs_err::metadata(&new_bin_path)?.len(),
            path: new_bin_path,
        };
        let probe = Probe {
            platform: "linux-x86_64".into(),
            hash: new_hash.into(),
            installed: true,
            current: Some(old_hash.into()),
            host_id: Some("valid-host-iroh".into()),
            config_present: false,
        };
        // Pure-Iroh target (`fallback_ssh: false`): proves the detached upgrade
        // survives stopping the old daemon and reconnects over Iroh once the
        // new daemon starts, with zero direct-SSH fallback!
        let pure_iroh = Target {
            name: "box".into(),
            program: fake_ssh.clone(),
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: false,
            }),
        };
        let installed = start(
            &pure_iroh,
            &build,
            None,
            None,
            &probe,
            0,
            &Config::default(),
            &|_| {},
        )
        .await?;
        assert_eq!(installed.status["running"], true);
        assert_eq!(installed.status["version"], format!("daemon {new_hash}"));
        assert_eq!(installed.status["pid"], 202);
        // Temporary detached marker/log files must be cleaned up.
        let leftover: Vec<_> = fs_err::read_dir(&daemon_root)?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".op-"))
            .collect();
        assert!(
            leftover.is_empty(),
            "detached op markers must be removed: {leftover:?}"
        );
        // Must have observed at least one `tunnel-down` poll (proving the tunnel
        // actually dropped mid-swap!) and never used direct SSH.
        let tlog = fs_err::read_to_string(&tunnel_log)?;
        assert!(
            !tlog.contains("direct-ok"),
            "pure-Iroh upgrade must not use direct SSH: {tlog}"
        );

        // `command("stop")` on a pure-Iroh target must refuse clearly, while
        // `command("stop")` with `fallback_ssh: true` routes over direct SSH.
        let stop_err = command(&pure_iroh, "stop", &|_| {})
            .await
            .expect_err("stop over pure-Iroh tunnel without fallback must be refused");
        assert!(
            format!("{stop_err:#}").contains("direct-SSH fallback is disabled"),
            "{stop_err:#}"
        );
        let fallback_iroh = Target {
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                fallback_ssh: true,
                ..pure_iroh.iroh_proxy.clone().unwrap()
            }),
            ..pure_iroh
        };
        let stopped = command(&fallback_iroh, "stop", &|_| {}).await?;
        assert_eq!(stopped["running"], false);
        let tlog_after = fs_err::read_to_string(&tunnel_log)?;
        assert!(
            tlog_after.contains("direct-ok"),
            "stop with fallback_ssh=true must run over direct SSH: {tlog_after}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn detached_iroh_upgrade_rolls_back_on_failed_start_and_survives_login_chatter()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let remote_home = dir.path().join("remote-home");
        let tunnel_state = dir.path().join("daemon-running");
        fs_err::create_dir_all(&remote_home)?;
        fs_err::write(&tunnel_state, "old-running\n")?;

        let old_hash = "aaaaaaaaaaaaaaaa";
        let bad_hash = "bbbbbbbbbbbbbbbb";
        let daemon_root = remote_home.join(".local/share/river-pilot/daemon");
        let old_dir = daemon_root.join(old_hash);
        let bad_dir = daemon_root.join(bad_hash);
        fs_err::create_dir_all(&old_dir)?;
        fs_err::create_dir_all(&bad_dir)?;

        // Previous working daemon: `stop` cuts the tunnel, `start` brings it back.
        river_pilot_harness::fixture::executable(
            &old_dir.join("river-pilot-daemon"),
            format!(
                r#"#!/bin/sh
case "$1" in
  stop)
    rm -f '{state}'
    echo '{{"running":false}}'
    ;;
  start)
    echo "old-restored" > '{state}'
    ;;
  status)
    if [ -f '{state}' ]; then
      echo '{{"running":true,"version":"daemon {old_hash}","pid":101}}'
    else
      echo '{{"running":false}}'
    fi
    ;;
esac
"#,
                state = tunnel_state.display(),
            ),
        )?;

        // Broken new daemon: `start` emits a diagnostic to stderr and a status
        // line to stdout, then fails with exit 1 without bringing up the tunnel.
        let bad_bin_path = bad_dir.join("river-pilot-daemon");
        river_pilot_harness::fixture::executable(
            &bad_bin_path,
            r#"#!/bin/sh
if [ "$1" = "start" ]; then
  echo "bad-daemon-stderr-reason" >&2
  echo "bad-daemon-stdout-reason"
  exit 1
fi
echo '{"running":false}'
"#,
        )?;
        std::os::unix::fs::symlink(&old_dir, daemon_root.join("current"))?;

        let no_systemd = no_user_manager(dir.path())?;
        let fake_ssh = dir.path().join("iroh-chatter-ssh");
        // Emits login-shell banner chatter on stdout BEFORE running the remote
        // command, and refuses connections when `tunnel_state` is absent.
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
{settings}
if [ ! -f '{state}' ]; then
  echo "iroh-proxy: remote endpoint unavailable" >&2
  exit 255
fi
printf 'Welcome to my noisy login shell!\n'
for last; do :; done
export HOME='{home}' PATH='{bin}':"$PATH"
unset RIVER_PILOT_DATA_DIR RIVER_PILOT_CONFIG_DIR XDG_DATA_HOME XDG_CONFIG_HOME
exec sh -c "$last"
"#,
                settings = river_pilot_harness::fixture::SSH_SETTINGS,
                state = tunnel_state.display(),
                home = remote_home.display(),
                bin = no_systemd.display(),
            ),
        )?;

        let pure_iroh = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: false,
            }),
        };
        let build = Build {
            platform: "linux-x86_64".into(),
            hash: bad_hash.into(),
            size: fs_err::metadata(&bad_bin_path)?.len(),
            path: bad_bin_path,
        };
        let probe = Probe {
            platform: "linux-x86_64".into(),
            hash: bad_hash.into(),
            installed: true,
            current: Some(old_hash.into()),
            host_id: Some("valid-host-iroh".into()),
            config_present: true,
        };

        let err = start(
            &pure_iroh,
            &build,
            None,
            None,
            &probe,
            0,
            &Config::default(),
            &|_| {},
        )
        .await
        .expect_err("failed new daemon start must surface an error");
        let err_text = format!("{err:#}");
        // Must have captured stderr inside $(...) AND preserved stdout AND
        // parsed the op-keyed error marker despite login-shell stdout chatter.
        assert!(
            err_text.contains("bad-daemon-stderr-reason"),
            "detached stderr must be captured (even under bash-as-/bin/sh): {err_text}"
        );
        // Symlink must have been rolled back to the previous working daemon and
        // restarted so the pure-Iroh host is not stranded!
        assert_eq!(
            fs_err::read_link(daemon_root.join("current"))?,
            old_dir,
            "current symlink must roll back to previous daemon on failed start"
        );
        assert_eq!(
            fs_err::read_to_string(&tunnel_state)?.trim(),
            "old-restored",
            "previous daemon must be restarted on failed upgrade"
        );

        // Also verify `restore_uploaded` surfaces detached errors cleanly even
        // when the remote login shell prints stdout chatter before the marker.
        let data_dir = remote_home.join(".local/share/river-pilot");
        fs_err::write(data_dir.join("moved-id"), "move-1")?;
        fs_err::write(data_dir.join("moved-to"), r#"{"host":"mac"}"#)?;
        let restore_err = restore_uploaded(&pure_iroh, "snap.tar.zst", "move-1", &|_| {})
            .await
            .expect_err("restore_uploaded on already-moved-back store must fail");
        let restore_text = format!("{restore_err:#}");
        assert!(
            restore_text.contains("exit status: 3")
                && restore_text.contains("already came from this move"),
            "login-shell chatter must not mask detached restore_uploaded failure: {restore_text}"
        );

        // Also verify both stdout and stderr from a failing detached body are
        // preserved when `rc != 0` under login-shell chatter.
        let both_err = run_detached_over_iroh(
            &pure_iroh,
            "",
            "echo detached-stdout-detail; echo detached-stderr-detail >&2; exit 7",
            None,
            Duration::from_secs(15),
            &|_| {},
        )
        .await
        .expect_err("detached body exiting 7 must fail");
        let both_text = format!("{both_err:#}");
        assert!(
            both_text.contains("exit status: 7")
                && both_text.contains("detached-stderr-detail")
                && both_text.contains("detached-stdout-detail")
                && !both_text.contains("Welcome to my noisy login shell"),
            "detached failure must preserve both stderr and stdout and exclude login chatter: {both_text}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_detects_auth_error_even_past_verbose_ssh_stderr_tail_cap() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("verbose-auth.log");
        let fake_ssh = dir.path().join("fake-verbose-ssh");
        // Emit Permission denied early, followed by 35 trailing debug lines
        // that push the auth line out of the 20-line `tail` ring buffer.
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    -G) exit 1 ;;
    ProxyCommand=*) has_proxy=1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then echo "iroh" >> '{log}'; else echo "direct" >> '{log}'; fi
echo "Permission denied (publickey)." >&2
i=0
while [ $i -lt 35 ]; do
  echo "debug3: trailing verbose line $i" >&2
  i=$((i + 1))
done
exit 255
"#,
                log = log.display(),
            ),
        )?;
        let target = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
        };
        assert!(
            run(
                &target,
                "echo hi",
                None,
                Some(Duration::from_secs(10)),
                &|_| {}
            )
            .await
            .is_err()
        );
        assert_eq!(
            fs_err::read_to_string(&log)?.lines().collect::<Vec<_>>(),
            vec!["iroh"],
            "verbose trailing stderr must not evict an earlier auth error and trigger fallback"
        );
        Ok(())
    }

    #[tokio::test]
    async fn snapshot_on_host_over_iroh_refuses_without_fallback_and_uses_direct_ssh_with_fallback()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("snap-calls.log");
        let fake_ssh = dir.path().join("fake-snap-ssh");
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
{settings}
has_proxy=0
for arg in "$@"; do
  case "$arg" in ProxyCommand=*) has_proxy=1 ;; esac
done
if [ "$has_proxy" = "1" ]; then echo "iroh" >> '{log}'; else echo "direct" >> '{log}'; fi
printf '\nRIVER_PILOT_READY\n'
printf '{{"bytes":42,"threads":1,"dirtyWorktrees":[]}}\n'
"#,
                settings = river_pilot_harness::fixture::SSH_SETTINGS,
                log = log.display(),
            ),
        )?;
        let moved = river_pilot_core::migrate::MovedTo {
            id: "move-1".into(),
            host: "mac".into(),
            at: "2026-12-03T00:00:00Z".into(),
            snapshot: String::new(),
        };
        let pure_iroh = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: false,
            }),
        };
        let err = snapshot_on_host(&pure_iroh, &moved, "move-0", "snap.tar.zst", &|_| {})
            .await
            .err()
            .expect("snapshot_on_host must refuse pure-Iroh target without fallback");
        assert!(
            format!("{err:#}").contains("direct-SSH fallback is disabled"),
            "{err:#}"
        );
        assert!(
            !log.exists(),
            "refused snapshot_on_host must not invoke ssh"
        );

        let fallback_iroh = Target {
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                fallback_ssh: true,
                ..pure_iroh.iroh_proxy.clone().unwrap()
            }),
            ..pure_iroh
        };
        let snap =
            snapshot_on_host(&fallback_iroh, &moved, "move-0", "snap.tar.zst", &|_| {}).await?;
        assert_eq!(snap.bytes, 42);
        assert_eq!(
            fs_err::read_to_string(&log)?.lines().collect::<Vec<_>>(),
            vec!["direct"],
            "snapshot_on_host with fallback_ssh=true must route over direct SSH"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_with_iroh_fallback_never_executes_mutation_when_ready_marker_is_lost() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let counter = dir.path().join("mutated.log");
        let payload_out = dir.path().join("payload.out");
        let fake_ssh = dir.path().join("lost-ready-run-ssh");
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
{settings}
has_proxy=0
for arg in "$@"; do
  case "$arg" in ProxyCommand=*) has_proxy=1 ;; esac
done
for last; do :; done
if [ "$has_proxy" = "1" ]; then
  # Actually execute the remote command (printing RIVER_PILOT_READY and
  # waiting on the client's GO ACK), but swallow stdout and close stdin so the
  # client never observes RIVER_PILOT_READY and never sends GO.
  sh -c "$last" </dev/null >/dev/null 2>/dev/null
  exit 255
fi
exec sh -c "$last"
"#,
                settings = river_pilot_harness::fixture::SSH_SETTINGS,
            ),
        )?;
        let target = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
        };
        let script = format!(
            "echo ran >> '{}'; cat > '{}'; echo ok",
            counter.display(),
            payload_out.display(),
        );
        let out = run(
            &target,
            &script,
            Some(b"seeded-config-payload\n".to_vec()),
            Some(Duration::from_secs(10)),
            &|_| {},
        )
        .await?;
        assert_eq!(out.trim(), "ok");
        assert_eq!(
            fs_err::read_to_string(&counter)?.lines().count(),
            1,
            "lost-READY Iroh attempt must NOT execute mutation without GO ACK; fallback runs once"
        );
        assert_eq!(
            fs_err::read_to_string(&payload_out)?,
            "seeded-config-payload\n",
            "stdin payload must arrive intact on fallback"
        );

        // Also verify happy-path Iroh with `fallback_ssh = true` + `stdin`:
        // `GO\n` is consumed by the ACK gate and the exact stdin payload reaches `cat`.
        let happy_ssh = dir.path().join("happy-ack-ssh");
        let happy_payload = dir.path().join("happy.out");
        river_pilot_harness::fixture::executable(
            &happy_ssh,
            format!(
                "#!/bin/sh\n{}for last; do :; done\nexec sh -c \"$last\"\n",
                river_pilot_harness::fixture::SSH_SETTINGS,
            ),
        )?;
        let happy_target = Target {
            program: happy_ssh,
            ..target
        };
        let happy_script = format!("cat > '{}'; echo ack-ok", happy_payload.display());
        let happy_out = run(
            &happy_target,
            &happy_script,
            Some(b"line1\nline2\n".to_vec()),
            Some(Duration::from_secs(10)),
            &|_| {},
        )
        .await?;
        assert_eq!(happy_out.trim(), "ack-ok");
        assert_eq!(fs_err::read_to_string(&happy_payload)?, "line1\nline2\n");
        Ok(())
    }

    #[tokio::test]
    async fn detached_iroh_poll_is_idempotent_when_first_result_poll_drops() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let remote_home = dir.path().join("remote-home");
        let daemon_root = remote_home.join(".local/share/river-pilot/daemon");
        fs_err::create_dir_all(&daemon_root)?;
        let drop_once = dir.path().join("dropped-once");
        let no_systemd = no_user_manager(dir.path())?;
        let fake_ssh = dir.path().join("drop-first-result-poll-ssh");
        // Runs every script normally, EXCEPT the very first time a poll script
        // produces a non-pending result (marker exists on disk): runs the poll
        // script to completion and then drops with exit 255 before returning
        // stdout, proving poll #1 did NOT delete the marker and poll #2 still
        // retrieves the exact result (after which cleanup deletes the marker).
        river_pilot_harness::fixture::executable(
            &fake_ssh,
            format!(
                r#"#!/bin/sh
{settings}
for last; do :; done
export HOME='{home}' PATH='{bin}':"$PATH"
unset RIVER_PILOT_DATA_DIR RIVER_PILOT_CONFIG_DIR XDG_DATA_HOME XDG_CONFIG_HOME
out=$(sh -c "$last")
rc=$?
if [ "$rc" -eq 0 ] && ! [ -f '{drop_once}' ]; then
  case "$out" in
    *'"idempotentResult":true'*)
      touch '{drop_once}'
      echo "iroh-proxy: connection dropped after result" >&2
      exit 255
      ;;
  esac
fi
printf '%s\n' "$out"
exit $rc
"#,
                settings = river_pilot_harness::fixture::SSH_SETTINGS,
                home = remote_home.display(),
                bin = no_systemd.display(),
                drop_once = drop_once.display(),
            ),
        )?;
        let target = Target {
            name: "box".into(),
            program: fake_ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: Some(river_pilot_core::link::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: false,
            }),
        };
        let out = run_detached_over_iroh(
            &target,
            "",
            r#"echo '{"idempotentResult":true,"value":42}'"#,
            None,
            Duration::from_secs(15),
            &|_| {},
        )
        .await?;
        assert!(
            drop_once.exists(),
            "test must have exercised the dropped first result poll"
        );
        let json = last_json(&out)?;
        assert_eq!(json["idempotentResult"], true);
        assert_eq!(json["value"], 42);
        // Post-receipt cleanup must have removed `.op-*`.
        let leftover: Vec<_> = fs_err::read_dir(&daemon_root)?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".op-"))
            .collect();
        assert!(
            leftover.is_empty(),
            "post-receipt cleanup must remove detached markers: {leftover:?}"
        );
        Ok(())
    }

    /// A host left by the legacy standalone installer layout: its daemon in
    /// `$d/daemon/<build>`, with an absolute `current` link to it
    /// (`ln -sfn "$d/daemon/{hash}"`), the host id and token beside it, and
    /// the systemd user unit it writes. Its `river-pilot-daemon` stands in for
    /// the legacy one: `link` and `status` reach the socket the legacy
    /// `Dirs::resolve` names, the runtime directory (`XDG_RUNTIME_DIR`, else
    /// the user's, `/run/user/<uid>`, here `user_runtime`) when it is a
    /// directory, else the state one; a socket a test binds there is a running
    /// daemon, its host id beside it.
    struct LegacyHost {
        root: tempfile::TempDir,
        home: std::path::PathBuf,
        user_runtime: std::path::PathBuf,
        data: std::path::PathBuf,
    }

    const LEGACY_HOST_ID: &str = "0b7d5c9e-legacy-host";

    const LEGACY_UNIT: &str = "\
[Unit]
Description=River Pilot daemon
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=%h/.local/share/river-pilot/daemon/current/river-pilot-daemon run
Restart=always
RestartSec=2
OOMPolicy=continue
TimeoutStopSec=120

[Install]
WantedBy=default.target
";

    impl LegacyHost {
        /// With its systemd unit when `unit`, and its host id file when
        /// `id`: an install writes it, and its daemon at its first start,
        /// so an install not yet started may have none.
        fn new(unit: bool, id: bool) -> Result<Self> {
            let root = tempfile::tempdir()?;
            let home = root.path().join("h");
            let data = home.join(".local/share/river-pilot");
            let build = data.join("daemon/261130-ac5ca101");
            fs_err::create_dir_all(&build)?;
            river_pilot_harness::fixture::executable(
                &build.join("river-pilot-daemon"),
                r#"#!/bin/sh
folder=river-pilot
if [ "${RIVER_PILOT_DEV:-}" = 1 ]; then folder=river-pilot-dev; fi
rt=${XDG_RUNTIME_DIR:-$LEGACY_USER_RUNTIME}
if [ -d "$rt" ]; then sock="$rt/$folder-daemon.sock"; else sock="${XDG_STATE_HOME:-$HOME/.local/state}/$folder/daemon.sock"; fi
case "$1" in
  status)
    if [ -S "$sock" ]; then printf '{"host":"%s","name":"legacy-box","running":true,"version":"daemon 261130-ac5ca101"}\n' "$(cat "$sock.host")"
    else printf '{"running":false,"detail":"connecting to %s"}\n' "$sock"; fi ;;
  link)
    if [ -S "$sock" ]; then printf 'linked %s|%s' "$(cat "$sock.host")" "$sock"
    else echo "connecting to $sock; is river-pilot-daemon running?" >&2; exit 1; fi ;;
  *) exit 2 ;;
esac
"#,
            )?;
            std::os::unix::fs::symlink(&build, data.join("daemon/current"))?;
            if id {
                fs_err::write(data.join("remote-control-host-id"), LEGACY_HOST_ID)?;
            }
            fs_err::write(data.join("daemon-token"), "0123456789abcdef")?;
            fs_err::create_dir_all(home.join(".config/river-pilot"))?;
            fs_err::write(
                home.join(".config/river-pilot/config.toml"),
                "keepAwake = false\n",
            )?;
            if unit {
                let units = home.join(".config/systemd/user");
                fs_err::create_dir_all(&units)?;
                fs_err::write(units.join("river-pilot-daemon.service"), LEGACY_UNIT)?;
            }
            let user_runtime = root.path().join("u");
            Ok(Self {
                root,
                home,
                user_runtime,
                data,
            })
        }

        /// A `systemctl --user` whose user manager loaded the units in
        /// `~/.config/systemd/user`, answering `show -p … --value` as
        /// systemd does, only through the user's runtime directory.
        fn user_manager(&self) -> Result<std::path::PathBuf> {
            let bin = self.root.path().join("user-manager");
            fs_err::create_dir_all(&bin)?;
            river_pilot_harness::fixture::executable(
                &bin.join("systemctl"),
                format!(
                    r#"#!/bin/sh
printf '%s|%s\n' "${{XDG_RUNTIME_DIR-unset}}" "$*" >> '{calls}'
[ "${{XDG_RUNTIME_DIR-}}" = '{runtime}' ] || {{ echo 'Failed to connect to bus' >&2; exit 1; }}
unit="$HOME/.config/systemd/user/$6"
[ -f "$unit" ] || exit 0
case "$4" in
  ExecStart)
    line=$(sed -n 's/^ExecStart=//p' "$unit" | sed "s|%h|$HOME|g")
    printf '{{ path=%s ; argv[]=%s ; ignore_errors=no ; start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }}\n' "${{line%% *}}" "$line" ;;
  Environment)
    sed -n 's/^Environment=//p' "$unit" | tr '\n' ' '; echo ;;
esac
"#,
                    calls = self.calls().display(),
                    runtime = self.user_runtime.display(),
                ),
            )?;
            Ok(bin)
        }

        fn calls(&self) -> std::path::PathBuf {
            self.root.path().join("systemctl-calls")
        }

        /// Starts a daemon listening at `socket` as `host`.
        fn listen(socket: &Path, host: &str) -> Result<std::os::unix::net::UnixListener> {
            fs_err::create_dir_all(socket.parent().unwrap())?;
            let listener = std::os::unix::net::UnixListener::bind(socket)?;
            fs_err::write(format!("{}.host", socket.display()), host)?;
            Ok(listener)
        }

        /// `daemon_script("link")` run over ssh to this host, by a session
        /// holding `envs`, with `bin` first on its `PATH`.
        fn link(
            &self,
            bin: &Path,
            envs: &[(&str, &std::ffi::OsStr)],
        ) -> Result<std::process::Output> {
            let script = daemon_script_with(
                "link",
                &self
                    .root
                    .path()
                    .join("no-app/river-pilot")
                    .to_string_lossy(),
                &self.user_runtime.to_string_lossy(),
            );
            let mut envs = envs.to_vec();
            envs.push(("LEGACY_USER_RUNTIME", self.user_runtime.as_os_str()));
            // As ssh runs it at the far end: through `sh`, after the line
            // that says the far end runs (`river_pilot_core::ssh::READY`).
            let mut output = session(
                &river_pilot_core::ssh::bridge(&script),
                &self.home,
                bin,
                &envs,
            )?;
            let ready = format!("\n{}\n", river_pilot_core::ssh::READY);
            assert!(output.stdout.starts_with(ready.as_bytes()), "{output:?}");
            output.stdout.drain(..ready.len());
            Ok(output)
        }
    }

    #[test]
    fn a_legacy_daemon_under_its_systemd_unit_is_linked() -> Result<()> {
        let host = LegacyHost::new(true, true)?;
        let bin = host.user_manager()?;
        let socket = host.user_runtime.join("river-pilot-daemon.sock");
        let _daemon = LegacyHost::listen(&socket, LEGACY_HOST_ID)?;
        let linked = format!("linked {LEGACY_HOST_ID}|{}", socket.display());
        // A session with the runtime directory logind gives it, one with
        // none, and one whose login files point every override elsewhere,
        // with another daemon in its own runtime directory.
        let elsewhere = host.home.join("elsewhere");
        let (data, xdg_data, state, run) = (
            elsewhere.join("data"),
            elsewhere.join("xdg-data"),
            elsewhere.join("state"),
            elsewhere.join("run"),
        );
        let _decoy = LegacyHost::listen(&run.join("river-pilot-daemon.sock"), "another-daemon")?;
        let _dev = LegacyHost::listen(&run.join("river-pilot-dev-daemon.sock"), "a-dev-daemon")?;
        for envs in [
            vec![("XDG_RUNTIME_DIR", host.user_runtime.as_os_str())],
            vec![],
            vec![
                ("RIVER_PILOT_DEV", "1".as_ref()),
                ("RIVER_PILOT_DEV_DAEMON", "1".as_ref()),
                ("RIVER_PILOT_TEST_MODE", "1".as_ref()),
                ("RIVER_PILOT_DATA_DIR", data.as_os_str()),
                ("XDG_DATA_HOME", xdg_data.as_os_str()),
                ("XDG_STATE_HOME", state.as_os_str()),
                ("XDG_RUNTIME_DIR", run.as_os_str()),
            ],
        ] {
            let _ = fs_err::remove_file(host.calls());
            let output = host.link(&bin, &envs)?;
            assert!(output.status.success(), "{envs:?}: {output:?}");
            assert_eq!(String::from_utf8(output.stdout)?, linked, "{envs:?}");
            // Through the unit, read from the user manager the service runs
            // under, whatever runtime directory the session has.
            let runtime = host.user_runtime.display();
            assert_eq!(
                fs_err::read_to_string(host.calls())?,
                format!(
                    "{runtime}|--user show -p ExecStart --value river-pilot-daemon.service\n\
                     {runtime}|--user show -p Environment --value river-pilot-daemon.service\n"
                ),
                "{envs:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_legacy_daemon_without_a_user_manager_is_linked_where_it_listens() -> Result<()> {
        let host = LegacyHost::new(false, true)?;
        let bin = no_user_manager(host.root.path())?;
        // No runtime directory: the legacy installer's `river-pilot-daemon start`
        // listens in the state directory, and so does the link.
        let state = host.home.join(".local/state/river-pilot/daemon.sock");
        let daemon = LegacyHost::listen(&state, LEGACY_HOST_ID)?;
        let output = host.link(&bin, &[])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("linked {LEGACY_HOST_ID}|{}", state.display())
        );
        drop(daemon);
        fs_err::remove_file(&state)?;
        // A session with a runtime directory of its own, as a container's
        // may set: the daemon it started listens there, and the link finds
        // it there by its host id, the default socket answering nothing.
        let session_run = host.home.join("session-run");
        let socket = session_run.join("river-pilot-daemon.sock");
        let _daemon = LegacyHost::listen(&socket, LEGACY_HOST_ID)?;
        let output = host.link(&bin, &[("XDG_RUNTIME_DIR", session_run.as_os_str())])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("linked {LEGACY_HOST_ID}|{}", socket.display())
        );
        // While the default socket is this installation's daemon, another
        // daemon in the session's runtime directory is passed over.
        fs_err::create_dir_all(&host.user_runtime)?;
        let default = host.user_runtime.join("river-pilot-daemon.sock");
        let _default = LegacyHost::listen(&default, LEGACY_HOST_ID)?;
        fs_err::write(format!("{}.host", socket.display()), "another-daemon")?;
        let output = host.link(&bin, &[("XDG_RUNTIME_DIR", session_run.as_os_str())])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("linked {LEGACY_HOST_ID}|{}", default.display())
        );
        assert!(host.data.join("daemon/current/river-pilot-daemon").exists());
        Ok(())
    }

    /// With no host id to check its daemon by, an installation, a legacy
    /// standalone one included, is linked where the ssh session's own
    /// runtime and state directories say, as every River Pilot before this one
    /// linked it; under its unit it is the unit's daemon, as with one.
    #[test]
    fn a_daemon_with_no_host_id_file_is_linked_where_its_session_says() -> Result<()> {
        let host = LegacyHost::new(false, false)?;
        assert!(!host.data.join("remote-control-host-id").exists());
        let bin = no_user_manager(host.root.path())?;
        // A session with a runtime directory of its own, whose daemon
        // listens there, while another daemon listens on the default socket.
        fs_err::create_dir_all(&host.user_runtime)?;
        let default = host.user_runtime.join("river-pilot-daemon.sock");
        let _default = LegacyHost::listen(&default, "another-daemon")?;
        let session_run = host.home.join("session-run");
        let socket = session_run.join("river-pilot-daemon.sock");
        let _daemon = LegacyHost::listen(&socket, "session-daemon")?;
        let output = host.link(&bin, &[("XDG_RUNTIME_DIR", session_run.as_os_str())])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("linked session-daemon|{}", socket.display())
        );
        // A session with no runtime directory: the default one.
        let output = host.link(&bin, &[])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("linked another-daemon|{}", default.display())
        );
        // A session that names its state directory, with no runtime one to
        // reach: the daemon there.
        let state = host.home.join("session-state");
        let in_state = state.join("river-pilot/daemon.sock");
        let _in_state = LegacyHost::listen(&in_state, "state-daemon")?;
        let output = host.link(
            &bin,
            &[
                ("XDG_RUNTIME_DIR", host.home.join("no-such-dir").as_os_str()),
                ("XDG_STATE_HOME", state.as_os_str()),
            ],
        )?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("linked state-daemon|{}", in_state.display())
        );

        // Under its unit, the unit's daemon, in the user's runtime directory.
        let host = LegacyHost::new(true, false)?;
        let bin = host.user_manager()?;
        fs_err::create_dir_all(&host.user_runtime)?;
        let unit_socket = host.user_runtime.join("river-pilot-daemon.sock");
        let _unit = LegacyHost::listen(&unit_socket, "unit-daemon")?;
        let session_run = host.home.join("session-run");
        let _other = LegacyHost::listen(
            &session_run.join("river-pilot-daemon.sock"),
            "session-daemon",
        )?;
        let output = host.link(&bin, &[("XDG_RUNTIME_DIR", session_run.as_os_str())])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("linked unit-daemon|{}", unit_socket.display())
        );
        Ok(())
    }

    #[test]
    fn validate_host_id_accepts_safe_ids_and_rejects_shell_metacharacters() {
        for good in [
            "mac-1",
            "550e8400-e29b-41d4-a716-446655440000",
            "host_1.local",
            "A0._-z",
        ] {
            validate_host_id(good).unwrap_or_else(|e| panic!("{good:?} should be valid: {e:#}"));
        }
        for bad in [
            "",
            "id with spaces",
            "id'; touch /tmp/pwned; '",
            "id$(whoami)",
            "id`id`",
            "id\nRIVER_PILOT_CONFIG",
            "id/slash",
            "id\"quote",
        ] {
            assert!(
                validate_host_id(bad).is_err(),
                "{bad:?} must be rejected as host_id"
            );
        }
    }

    #[test]
    fn validate_snapshot_name_rejects_traversal_and_separators() {
        for good in [
            "river-pilot-test.tar.zst",
            "back-2026-12-02.tar.zst",
            "snap_1",
        ] {
            validate_snapshot_name(good)
                .unwrap_or_else(|e| panic!("{good:?} should be valid: {e:#}"));
        }
        for bad in [
            "",
            ".",
            "..",
            "../evil.tar.zst",
            "a/b.tar.zst",
            "a\\b.tar.zst",
            "foo..bar.tar.zst",
            "snap\nnewline",
        ] {
            assert!(
                validate_snapshot_name(bad).is_err(),
                "{bad:?} must be rejected as snapshot name"
            );
        }
    }

    #[tokio::test]
    async fn probe_rejects_malicious_river_pilot_host_id() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bins = dir.path().join("bins");
        for plat in ["linux-x86_64", "linux-aarch64", "darwin-aarch64"] {
            fs_err::create_dir_all(bins.join(plat))?;
            fs_err::write(bins.join(plat).join("river-pilot-daemon"), b"fake")?;
        }
        let builds = Builds::scan(&bins, "river-pilot-daemon")?;
        for payload in ["'; id; echo '", "$(id)", "a b", "ok\nRIVER_PILOT_CONFIG"] {
            let ssh = dir.path().join("bad-host-id-ssh");
            river_pilot_harness::fixture::executable(
                &ssh,
                format!(
                    "#!/bin/sh\n{settings}printf 'RIVER_PILOT_HAVE linux-x86_64 0123456789abcdef\\nRIVER_PILOT_HOST_ID %s\\n' {payload}\n",
                    settings = river_pilot_harness::fixture::SSH_SETTINGS,
                    payload = crate::ssh::quote(&payload.replace('\n', " ")),
                ),
            )?;
            let target = Target {
                name: "box".into(),
                program: ssh,
                destination: "box".into(),
                forward_agent: false,
                ssh_options: Vec::new(),
                iroh_proxy: None,
            };
            let error = probe(&target, &builds, Duration::from_secs(10), &|_| {})
                .await
                .err()
                .unwrap_or_else(|| {
                    panic!("malicious RIVER_PILOT_HOST_ID {payload:?} must be rejected")
                });
            assert!(
                format!("{error:#}").contains("invalid host id"),
                "{payload:?}: {error:#}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn restore_uploaded_and_snapshot_on_host_reject_invalid_snapshot_names() -> Result<()> {
        let target = Target {
            name: "box".into(),
            program: Path::new("/nonexistent/ssh").to_path_buf(),
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: None,
        };
        let moved = river_pilot_core::migrate::MovedTo {
            id: "move-1".into(),
            host: "mac".into(),
            at: "2026-12-02T00:00:00Z".into(),
            snapshot: String::new(),
        };
        for bad in ["", "..", "../escape.tar.zst", "sub/snap.tar.zst"] {
            let err = restore_uploaded(&target, bad, "move-1", &|_| {})
                .await
                .expect_err("invalid snapshot name must fail before ssh");
            assert!(
                format!("{err:#}").contains("invalid snapshot name"),
                "{err:#}"
            );
            let err = snapshot_on_host(&target, &moved, "move-1", bad, &|_| {})
                .await
                .err()
                .expect("invalid snapshot name must fail before ssh");
            assert!(
                format!("{err:#}").contains("invalid snapshot name"),
                "{err:#}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn start_creates_remote_config_with_mode_0600() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let remote_home = dir.path().join("remote-home");
        fs_err::create_dir_all(&remote_home)?;
        let bin_path = dir.path().join("river-pilot-daemon");
        fs_err::write(&bin_path, b"fake-daemon")?;
        let build = Build {
            platform: "linux-x86_64".into(),
            hash: "0123456789abcdef".into(),
            size: 11,
            path: bin_path,
        };
        let daemon_dir = remote_home
            .join(".local/share/river-pilot/daemon")
            .join(&build.hash);
        fs_err::create_dir_all(&daemon_dir)?;
        river_pilot_harness::fixture::executable(
            &daemon_dir.join("river-pilot-daemon"),
            format!(
                "#!/bin/sh\nif [ \"$1\" = status ]; then echo '{{\"running\":true,\"version\":\"daemon {}\",\"pid\":1}}'; fi\n",
                build.hash
            ),
        )?;
        let no_systemd = no_user_manager(dir.path())?;
        let ssh = dir.path().join("run-ssh");
        river_pilot_harness::fixture::executable(
            &ssh,
            format!(
                "#!/bin/sh\n{settings}for last; do :; done\nexport HOME='{home}' PATH='{bin}':\"$PATH\"\nunset RIVER_PILOT_DATA_DIR RIVER_PILOT_CONFIG_DIR XDG_DATA_HOME XDG_CONFIG_HOME\numask 022\nexec sh -c \"$last\"\n",
                settings = river_pilot_harness::fixture::SSH_SETTINGS,
                home = remote_home.display(),
                bin = no_systemd.display(),
            ),
        )?;
        let target = Target {
            name: "box".into(),
            program: ssh,
            destination: "box".into(),
            forward_agent: false,
            ssh_options: Vec::new(),
            iroh_proxy: None,
        };
        let probe = Probe {
            platform: "linux-x86_64".into(),
            hash: build.hash.clone(),
            installed: true,
            current: None,
            host_id: Some("valid-host-1".into()),
            config_present: false,
        };
        let installed = start(
            &target,
            &build,
            None,
            None,
            &probe,
            0,
            &Config::default(),
            &|_| {},
        )
        .await?;
        assert!(installed.config_written);
        let config_path = remote_home.join(".config/river-pilot/config.toml");
        let mode = fs_err::metadata(&config_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "remote config.toml must be mode 0600");
        assert_eq!(
            fs_err::read_to_string(
                remote_home.join(".local/share/river-pilot/remote-control-host-id")
            )?,
            "valid-host-1"
        );
        Ok(())
    }
}
