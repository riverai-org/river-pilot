use anyhow::{Context, Result, bail};
use river_pilot_core::config;
use river_pilot_daemon::{install, ssh::Target, steps::Steps};

/// The signed build and optional monotonic build timestamp of the app bundle
/// this binary runs from, which carries no `build-id` file beside it.
fn bundle_build() -> Option<(String, Option<u64>)> {
    let executable = std::env::current_exe().ok()?;
    let bundle = river_pilot_installer::bundle_of(&executable).ok()?;
    let id = river_pilot_installer::bundle_build(&bundle)
        .ok()?
        .to_string();
    let timestamp = river_pilot_installer::bundle_build_timestamp(&bundle);
    Some((id, timestamp))
}

/// How `river-pilot daemon run` stopped, for the status the process exits with
/// once its runtime is gone (`exit_code`).
static STOPPED: std::sync::OnceLock<river_pilot_daemon::run::Stopped> = std::sync::OnceLock::new();

/// The status `river-pilot daemon …` exits with: the one the daemon asked for when
/// it stopped to be started again, success otherwise.
pub fn exit_code() -> std::process::ExitCode {
    STOPPED
        .get()
        .map_or(std::process::ExitCode::SUCCESS, |stopped| {
            stopped.exit_code()
        })
}

/// `river-pilot daemon <command> <host>`, run before any window exists.
/// Without a host, `run`, `start`, `stop`, `status`, and `attach` act on
/// the daemon on this machine, run from this binary, and so do `send` and
/// `cli`, the CLI `river-pilot-daemon cli` runs elsewhere.
/// `retire-mac-store` has the daemon on this machine set aside the store
/// its app kept before the daemon.
pub fn main(args: &[String]) -> Result<()> {
    // The build this app is, named before any command runs: every request
    // one sends names it (`river_pilot_harness::build`), and `install` names it
    // on the host (`install::published_build`).
    if let Some((build, timestamp)) = bundle_build() {
        let _ = river_pilot_core::app::BUILD.set(build);
        if let Some(timestamp) = timestamp {
            let _ = river_pilot_core::app::BUILD_TIMESTAMP.set(timestamp);
        }
    }
    if let [command, rest @ ..] = args
        && command == "iroh-proxy"
    {
        return river_pilot_daemon::iroh_proxy::run_from_args(rest);
    }
    if let [command, rest @ ..] = args
        && command == "hosts"
    {
        return river_pilot_daemon::hosts::run_from_args(rest);
    }
    if let [command, rest @ ..] = args
        && command == "send"
    {
        return river_pilot_daemon::cli::send_command(rest);
    }
    if let [command, rest @ ..] = args
        && command == "cli"
    {
        // Its ssh to each target runs in a group of its own, and a session of
        // its own at a terminal, which a Ctrl-C no longer reaches: held for
        // the whole command, it is passed on, and the command ends by it.
        let forwarding = river_pilot_harness::environment::forward_interrupts()
            .context("forwarding interrupts to the ssh this command runs")?;
        let exe = river_pilot_core::flavor::current()
            .installer
            .executable_name;
        let args = std::iter::once(exe).chain(rest.iter().map(String::as_str));
        let code = river_pilot_daemon::client::main(args.map(Into::into));
        // Let go of before the exit, which runs no drop: interrupted, the
        // command ends by the interrupt, not by its own exit code.
        drop(forwarding);
        std::process::exit(code.into());
    }
    if let [command, rest @ ..] = args
        && command == "import-provider-keys"
    {
        return river_pilot_daemon::cli::import_provider_keys_command(rest);
    }
    if let [command, rest @ ..] = args
        && command == "retire-mac-store"
    {
        if !rest.is_empty() {
            bail!(USAGE);
        }
        let dirs = river_pilot_daemon::Dirs::from_env()?;
        println!("{}", river_pilot_daemon::control::retire_mac_store(&dirs)?);
        return Ok(());
    }
    if let Some((first, rest)) = args.split_first()
        && first == "supervise"
    {
        // Internal restart supervisor invoked by `daemon start` on Windows:
        // `river-pilot daemon supervise --log <path> [--stop-event <name>] [--daemon-stop-event <name>] -- <program> [args...]`
        let mut log: Option<std::path::PathBuf> = None;
        let mut stop_event: Option<String> = None;
        let mut daemon_stop_event: Option<String> = None;
        let mut i = 0;
        let mut command: Option<Vec<String>> = None;
        while i < rest.len() {
            match rest[i].as_str() {
                "--log" => {
                    let val = rest.get(i + 1).ok_or_else(|| anyhow::anyhow!(USAGE))?;
                    log = Some(std::path::PathBuf::from(val));
                    i += 2;
                }
                "--stop-event" => {
                    let val = rest.get(i + 1).ok_or_else(|| anyhow::anyhow!(USAGE))?;
                    stop_event = Some(val.clone());
                    i += 2;
                }
                "--daemon-stop-event" => {
                    let val = rest.get(i + 1).ok_or_else(|| anyhow::anyhow!(USAGE))?;
                    daemon_stop_event = Some(val.clone());
                    i += 2;
                }
                "--" => {
                    command = Some(rest[i + 1..].to_vec());
                    break;
                }
                _ => bail!(USAGE),
            }
        }
        let log = log.ok_or_else(|| anyhow::anyhow!(USAGE))?;
        let command = command
            .filter(|c| !c.is_empty())
            .ok_or_else(|| anyhow::anyhow!(USAGE))?;
        return river_pilot_daemon::control::supervise(
            &log,
            stop_event.as_deref(),
            daemon_stop_event.as_deref(),
            &command,
        );
    }
    if let [command] = args
        && matches!(
            command.as_str(),
            "run" | "attach" | "link" | "start" | "stop" | "status" | "dirs"
        )
    {
        let dirs = river_pilot_daemon::Dirs::from_env()?;
        let print = |value: serde_json::Value| {
            println!("{value}");
            Ok(())
        };
        return match command.as_str() {
            "start" => print(river_pilot_daemon::control::start(
                &dirs,
                &["daemon", "run"],
            )?),
            "stop" => print(river_pilot_daemon::control::stop(&dirs)?),
            "status" => print(river_pilot_daemon::control::status(&dirs)),
            // Where the window that links through `daemon link` follows this
            // daemon's deletion of local history (`hub::Bound`).
            "dirs" => print(river_pilot_daemon::control::dirs_report(&dirs)),
            "run" => {
                // To the end of this process: its runtime dropped, then what
                // an ssh given up on let go by killed (`run_daemon_to_its_end`).
                let stopped = river_pilot_daemon::run::run_daemon_to_its_end(
                    &dirs,
                    river_pilot_harness::isolation::ToolIsolation::for_the_daemon(),
                    "river-pilot-daemon-local",
                )?;
                let _ = STOPPED.set(stopped);
                Ok(())
            }
            _ => tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("river-pilot-daemon-local")
                .build()
                .context("starting the tokio runtime")?
                .block_on(river_pilot_daemon::control::attach(&dirs, None)),
        };
    }
    let force_protocol = args.iter().any(|arg| arg == "--force-protocol");
    let args: Vec<&String> = args
        .iter()
        .filter(|arg| *arg != "--force-protocol")
        .collect();
    let [command, host] = args.as_slice() else {
        bail!(USAGE);
    };
    let (command, host) = (*command, *host);
    let config = config::load(&config::file())?;
    let target = target(host)?;
    // Each of these runs ssh to the host (and `install` may also invoke a
    // child process for optional private-repo fallback) in a process group of
    // its own, which a Ctrl-C no longer reaches: a Ctrl-C here ends them too.
    // Held for the whole command: interrupted, it ends by the signal however
    // the command returns.
    let _forwarding = river_pilot_harness::environment::forward_interrupts()
        .context("forwarding interrupts to the child processes this command runs")?;
    match command.as_str() {
        "install" => runtime()?.block_on(install(host, &target, &config, force_protocol)),
        command => runtime()?.block_on(control(host, &target, command)),
    }
}

const USAGE: &str = "usage: river-pilot daemon install <ssh host> [--force-protocol] | start|stop|status <ssh host>, or river-pilot daemon run|start|stop|status|link, or river-pilot daemon hosts <command>, or river-pilot daemon send --thread <id> [TEXT], or river-pilot daemon cli <command>, or river-pilot daemon retire-mac-store";

/// How to reach `host` over ssh, as the hosts in this Mac's config are.
fn target(host: &str) -> Result<Target> {
    Target::for_host(host)
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("river-pilot-daemon-cli")
        .build()
        .context("starting the tokio runtime")
}

/// Installs the daemon on `host` as numbered, timed steps.
async fn install(
    host: &str,
    target: &Target,
    config: &config::Config,
    force_protocol: bool,
) -> Result<()> {
    let steps = Steps::new(install::INSTALL_STEPS);
    let installed = install::install(
        target,
        &install::binaries()?,
        config,
        install::Guard::Published {
            force: force_protocol,
        },
        &steps,
    )
    .await?;
    steps.finish(&format!("Installed river-pilot-daemon on {host}"));
    println!("{}", installed.status);
    Ok(())
}

/// Runs `river-pilot-daemon start|stop|status` on `host` as one timed step and
/// prints the status it reports.
async fn control(host: &str, target: &Target, command: &str) -> Result<()> {
    let steps = Steps::new(1);
    let label = match command {
        "status" => format!("Asking river-pilot-daemon on {host} for its status"),
        command => format!("Asking river-pilot-daemon on {host} to {command}"),
    };
    let status = steps
        .step(
            &label,
            install::command(target, command, &steps.host_reporter(host)),
            |status| {
                if status["running"] == true {
                    format!(
                        "river-pilot-daemon running on {host}, pid {}, {}",
                        status["pid"],
                        status["version"].as_str().unwrap_or("unknown version")
                    )
                } else if let Some(to) = status["movedTo"]["host"].as_str() {
                    format!("river-pilot-daemon idle on {host}: its store is moved to {to}")
                } else {
                    format!("river-pilot-daemon not running on {host}")
                }
            },
        )
        .await?;
    steps.finish("Done");
    println!("{status}");
    Ok(())
}
