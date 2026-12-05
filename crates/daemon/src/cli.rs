use std::io::Read;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use river_pilot_core::delegation::{MAX_EVENT_BYTES, PeerKind};
use tracing_subscriber::{EnvFilter, util::SubscriberInitExt};

use crate::{Dirs, control};

#[derive(Debug, Parser)]
#[command(
    version,
    subcommand_required = false,
    arg_required_else_help = true,
    args_conflicts_with_subcommands = true,
    about = "Headless River Pilot for a Linux server; the desktop app installs and drives it with `river-pilot daemon …`",
    after_help = "`river-pilot-daemon cli …` drives River Pilot from a shell; see `river-pilot-daemon cli --help`."
)]
struct Args {
    /// Prints this binary's supported capabilities as JSON and exits.
    #[arg(long, hide = true, exclusive = true)]
    capabilities: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Runs in the foreground until stopped; `start` runs this under a
    /// restart loop.
    Run,
    /// Internal restart supervisor used on Windows (`start` spawns this).
    #[command(hide = true)]
    Supervise {
        #[arg(long)]
        log: std::path::PathBuf,
        #[arg(long)]
        stop_event: Option<String>,
        #[arg(long)]
        daemon_stop_event: Option<String>,
        #[arg(trailing_var_arg = true, required = true)]
        command: Vec<String>,
    },
    /// Starts the restart loop in the background and prints the status.
    Start,
    /// Ends the restart loop and the daemon it runs with SIGTERM.
    Stop,
    /// Prints the running daemon's status as JSON.
    Status,
    /// Makes the running daemon refuse new agent turns until this command
    /// ends, so an upgrade can restart it between turns: prints the daemon's
    /// answer, then holds the drain until its stdin closes or the daemon
    /// goes away. The installer's heal runs it. A refused turn stays queued
    /// and the next launch resumes it.
    #[command(hide = true)]
    Drain,
    /// Bridges stdin and stdout to a session on the running daemon, for a
    /// River Pilot on another machine to drive this one over ssh.
    Attach,
    /// Bridges stdin and stdout to the running daemon's socket byte for
    /// byte: one connection of a split link, which opens with its own hello.
    Link,
    /// Bridges stdin and stdout to a remote host's `river-pilot/ssh/1` tunnel
    /// through the local daemon's control socket, for OpenSSH `ProxyCommand`.
    #[command(hide = true, name = "iroh-proxy")]
    IrohProxy(crate::iroh_proxy::IrohProxyArgs),
    /// Prints, as JSON, the control socket and data directory this program
    /// resolves in its environment, and this machine's name: a window that
    /// links through `link` follows its daemon's deletion of local history
    /// at that socket and directory, never the default ones.
    #[command(hide = true)]
    Dirs,
    /// Posts an event into a thread from a script on this host, the way
    /// `warp send` messages one thread from another.
    #[command(long_about = SEND_ABOUT)]
    Send(SendArgs),
    /// Signs this host in to a provider's account, as Settings → Providers
    /// does in a window on this host.
    #[command(long_about = crate::sign_in::ABOUT)]
    SignIn(crate::sign_in::SignInArgs),
    /// Shows a one-time QR code that pairs a phone with this host, as
    /// Settings → Phones → Pair a phone does.
    #[command(long_about = crate::phones::PAIR_ABOUT)]
    Pair(crate::phones::PairArgs),
    /// Shows and changes which phones may connect to this host, as
    /// Settings → Phones does.
    #[command(long_about = crate::phones::PHONES_ABOUT)]
    Phones(crate::phones::PhonesArgs),
    /// Shows and manages host-to-host SSH links over Iroh (`river-pilot/ssh/1`).
    #[command(long_about = crate::hosts::HOSTS_ABOUT)]
    Hosts(crate::hosts::HostsArgs),
    /// Writes a compressed copy of this host's store to a file. Stop the
    /// daemon first. `--move-id` names the move the snapshot is for, and
    /// `--expect-move-id` refuses unless this store was restored by that
    /// move. `--without-branch-push` is required: it is how a caller says it
    /// knows the snapshot pushes no branches.
    Snapshot {
        out: std::path::PathBuf,
        #[arg(long, default_value = "")]
        move_id: String,
        #[arg(long)]
        expect_move_id: Option<String>,
        #[arg(long)]
        without_branch_push: bool,
    },
    /// Unpacks a snapshot into this host's data directory. Stop the daemon
    /// first; `--replace` moves an existing store aside.
    Restore {
        archive: std::path::PathBuf,
        #[arg(long)]
        replace: bool,
    },
    /// Refuses, exiting non-zero, unless the desktop published on
    /// `--channel` speaks the link level this binary needs. Run it with the
    /// new binary before it replaces a running daemon: client first, never
    /// daemon first. `--force-protocol` passes anyway, with a warning;
    /// `--level` only prints this binary's level. Prints `{"linkLevel": N}`.
    SwapCheck {
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        level: bool,
        #[arg(long)]
        force_protocol: bool,
    },
    /// Imports provider API keys from JSON on stdin into this profile's secret
    /// store (macOS Keychain under this binary's code-signing ACL, or 0600 files
    /// on Linux). Used for prompt-free credential migration without writing keys
    /// to disk.
    #[command(hide = true)]
    ImportProviderKeys {
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    },
    /// Guides first-run setup: providers, GitHub, workspace, and demo state.
    Onboard(crate::onboarding::OnboardArgs),
    /// Prints this binary's supported capabilities as JSON and exits.
    #[command(hide = true)]
    Capabilities,
    /// Prints the licenses and notices of the third-party software this
    /// build carries.
    Licenses,
}

pub fn main() -> Result<std::process::ExitCode> {
    // The build this binary is, named before any command runs: every
    // request one sends names it (`river_pilot_harness::build`), a check of a
    // provider's models during `onboard` as much as the daemon's own.
    crate::run::name_this_build();
    // `river-pilot-daemon cli …`: the CLI, before the daemon's own commands.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|command| command == "cli")
    {
        // Each ssh to a target runs in a group of its own, and a session of
        // its own at a terminal (`Leftovers::Shared`), which a terminal's
        // Ctrl-C and a session's hang-up no longer reach: held for the whole
        // command, they are passed on to its leader, and the command ends by
        // them however it returns.
        let forwarding = river_pilot_harness::environment::forward_interrupts()
            .context("forwarding interrupts to the ssh this command runs")?;
        let exe = river_pilot_core::flavor::current()
            .installer
            .executable_name;
        let args = std::iter::once(exe.into()).chain(std::env::args_os().skip(2));
        let code = crate::client::main(args);
        // Let go of before the exit, which runs no drop: interrupted, the
        // command ends by the interrupt, not by its own exit code.
        drop(forwarding);
        std::process::exit(code.into());
    }
    let args = Args::parse();
    if args.capabilities || matches!(args.command, Some(Command::Capabilities)) {
        println!("{}", crate::bg_verify_sweep::CAPABILITIES_JSON);
        return Ok(std::process::ExitCode::SUCCESS);
    }
    let Some(command) = args.command else {
        unreachable!("clap arg_required_else_help ensures either --capabilities or a subcommand")
    };
    if let Command::Licenses = command {
        print!("{}", river_pilot_installer::notices::text());
        return Ok(std::process::ExitCode::SUCCESS);
    }
    if let Command::IrohProxy(proxy_args) = command {
        return crate::iroh_proxy::run(proxy_args).map(|()| std::process::ExitCode::SUCCESS);
    }
    rustls_provider::install_default();
    logger().init();
    let dirs = Dirs::from_env()?;
    // Held for the whole command: interrupted, it ends by the signal
    // however the command returns.
    let _forwarding = if forwards_interrupts(&command) {
        Some(
            river_pilot_harness::environment::forward_interrupts()
                .context("forwarding interrupts to the git and gh this command runs")?,
        )
    } else {
        None
    };
    let done: Result<()> = match command {
        Command::Run => {
            match std::env::var_os("SHELL") {
                Some(_) => river_pilot_harness::environment::enable_login_shell(),
                None => tracing::warn!("SHELL is not set; subprocesses use the inherited PATH"),
            }
            // The runtime is dropped, and every task it ran with it, before
            // the process exits with the status the daemon asked for.
            let stopped = crate::run::run_daemon_to_its_end(
                &dirs,
                river_pilot_harness::isolation::ToolIsolation::for_the_daemon(),
                "river-pilot-daemon",
            )?;
            return Ok(stopped.exit_code());
        }
        Command::Supervise {
            log,
            stop_event,
            daemon_stop_event,
            command,
        } => control::supervise(
            &log,
            stop_event.as_deref(),
            daemon_stop_event.as_deref(),
            &command,
        ),
        Command::Start => print(control::start(&dirs, &["run"])?),
        Command::Stop => print(control::stop(&dirs)?),
        Command::Status => print(control::status(&dirs)),
        Command::Dirs => print(control::dirs_report(&dirs)),
        Command::Drain => control::hold_drain(&dirs),
        Command::Send(args) => send(&dirs, args),
        Command::SignIn(args) => crate::sign_in::run(&dirs, args),
        Command::Pair(args) => crate::phones::pair(&dirs, args),
        Command::Phones(args) => crate::phones::phones(&dirs, args),
        Command::Hosts(args) => crate::hosts::run(&dirs, args),
        Command::IrohProxy(_) => unreachable!("handled before daemon setup"),
        Command::Onboard(args) => crate::onboarding::run(&dirs, args),
        Command::SwapCheck {
            channel,
            level,
            force_protocol,
        } => {
            if !level {
                let channel = channel.unwrap_or_else(crate::swap_guard::default_channel);
                crate::swap_guard::ensure(&channel, force_protocol)?;
            }
            print(serde_json::json!({ "linkLevel": river_pilot_core::link::wire::LINK_LEVEL }))
        }
        Command::ImportProviderKeys { stdin, config } => {
            if !stdin {
                bail!("pass --stdin to read provider keys from standard input");
            }
            let config_path = config.unwrap_or_else(|| dirs.config.clone());
            let mut input = String::new();
            std::io::stdin()
                .read_to_string(&mut input)
                .context("reading provider keys from stdin")?;
            let report = import_provider_keys_json(&config_path, &input)?;
            print(report)
        }
        Command::Attach => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("river-pilot-daemon-attach")
            .build()
            .context("starting the tokio runtime")?
            .block_on(control::attach(
                &dirs,
                Some(river_pilot_core::session::ATTACH),
            )),
        Command::Link => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("river-pilot-daemon-link")
            .build()
            .context("starting the tokio runtime")?
            .block_on(control::attach(&dirs, None)),
        Command::Snapshot {
            out,
            move_id,
            expect_move_id,
            without_branch_push,
        } => {
            if !without_branch_push {
                anyhow::bail!(
                    "this river-pilot-daemon no longer pushes branches before a snapshot, and the River Pilot that asked expects it to; update River Pilot on that machine and run `river-pilot move back` again"
                );
            }
            let _exclusive =
                river_pilot_core::store::Exclusive::acquire(&dirs.root, "snapshotting its store")?;
            if let Some(expected) = expect_move_id {
                let actual = river_pilot_core::migrate::moved_id(&dirs.root)?;
                if actual.as_deref() != Some(expected.as_str()) {
                    anyhow::bail!(
                        "this host's store was not restored by move {expected} (it has {}); it is not the store that moved here",
                        actual.as_deref().unwrap_or("no move id")
                    );
                }
            }
            river_pilot_core::migrate::forget_stale_team_conversations(&dirs.root)?;
            let team = river_pilot_core::migrate::team_state(&dirs.root)?;
            if !team.is_empty() {
                anyhow::bail!(
                    "this store has live team state ({}) that cannot follow it; finish those conversations on this host first",
                    team.join(", ")
                );
            }
            let written = control::snapshot(&dirs, &out, env!("CARGO_PKG_VERSION"), &move_id)?;
            print(serde_json::to_value(written)?)
        }
        Command::Restore { archive, replace } => {
            let _exclusive = river_pilot_core::store::Exclusive::acquire(
                &dirs.root,
                "restoring a snapshot over its store",
            )?;
            let home = river_pilot_core::instance::home_dir();
            let home = home
                .to_str()
                .filter(|value| !value.is_empty())
                .context("HOME (or USERPROFILE) is not set")?;
            let manifest = river_pilot_core::snapshot::restore(
                &archive,
                &dirs.root,
                &dirs.config,
                replace,
                home,
            )?;
            print(serde_json::to_value(manifest)?)
        }
        Command::Capabilities => unreachable!("printed before the daemon's setup"),
        Command::Licenses => unreachable!("printed before the daemon's setup"),
    };
    done.map(|()| std::process::ExitCode::SUCCESS)
}

/// Whether `command`, run in the foreground, starts git or gh in process
/// groups of their own (`river_pilot_harness::environment::Grouped`), which a
/// terminal's Ctrl-C or a session's hang-up no longer reaches, so this
/// process forwards them (`forward_interrupts`). `run`, the daemon, which
/// handles its own signals, never does.
fn forwards_interrupts(command: &Command) -> bool {
    matches!(
        command,
        Command::SwapCheck { .. }
            | Command::Onboard(_)
            | Command::Snapshot { .. }
            | Command::Restore { .. }
    )
}

/// The daemon's logger: `RIVER_PILOT_DAEMON_LOG`, else `info,river_pilot_core=info`, to
/// stderr without colors. The Linux `river-pilot-daemon` and the Mac's
/// `river-pilot daemon …` both log through it.
pub fn logger() -> tracing::Dispatch {
    logger_to(std::io::stderr)
}

/// The WebSocket and TLS libraries' log targets. Below info they log what
/// a socket carries, a phone's pairing code among it, so no
/// `RIVER_PILOT_DAEMON_LOG` lets them past info.
const PAYLOAD_TARGETS: [&str; 3] = ["tungstenite", "tokio_tungstenite", "rustls"];

/// Whether the daemon's log may record an event from `metadata`.
pub(crate) fn loggable(metadata: &tracing::Metadata<'_>) -> bool {
    *metadata.level() <= tracing::Level::INFO
        || !PAYLOAD_TARGETS.iter().any(|target| {
            metadata
                .target()
                .strip_prefix(target)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
        })
}

/// What the daemon logs when `RIVER_PILOT_DAEMON_LOG` names nothing.
pub(crate) const DEFAULT_LOG: &str = "info,river_pilot_core=info";

/// `logger`, writing to `writer`.
fn logger_to<W>(writer: W) -> tracing::Dispatch
where
    W: for<'writer> tracing_subscriber::fmt::MakeWriter<'writer> + Send + Sync + 'static,
{
    logger_with(
        writer,
        log_filter(std::env::var("RIVER_PILOT_DAEMON_LOG").ok().as_deref()),
    )
}

/// The daemon's log filter when `RIVER_PILOT_DAEMON_LOG` holds `value`: what it
/// says, read as `EnvFilter::try_from_env` reads it; `DEFAULT_LOG` when it is
/// unset, not Unicode, or does not parse.
pub(crate) fn log_filter(value: Option<&str>) -> EnvFilter {
    value
        .and_then(|value| EnvFilter::builder().parse(value).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT_LOG))
}

/// `logger`, writing to `writer` what `filter` and `loggable` let through,
/// and of iroh's stack what [`river_pilot_net::log_filter::IrohLogFilter`] does:
/// at the log's usual level its warnings without the routine ones, all of
/// its lines once the log runs at debug. Beside it, the relays' word on
/// this daemon's connection key ([`river_pilot_net::log_filter::RelayHealth`]).
pub(crate) fn logger_with<W>(writer: W, filter: EnvFilter) -> tracing::Dispatch
where
    W: for<'writer> tracing_subscriber::fmt::MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing::Dispatch::new(subscriber_with(writer, filter))
}

/// The subscriber `logger_with` dispatches to.
///
/// The log records what both `filter` and `loggable` let through, and
/// tracing takes a filtered layer's level hint from its outermost filter
/// alone; `filter_fn` gives none. So `filter` goes outermost, and its most
/// verbose level becomes the hint: a `trace!` or `debug!` below it stops at
/// its callsite's level check, rather than staying enabled and running both
/// filters on every call while the log records none of them.
///
/// Except when `filter` picks events by span or field (`[...]` directives).
/// Then `loggable` stays outermost, and there is no hint, as before: the
/// hint would skip a span below it whose events `filter` asks for, and
/// `filter` would see the socket libraries' spans that `loggable` keeps from
/// it, and enable what is logged inside them.
///
/// Iroh's own filter is part of `loggable`, one filter with it, so the log
/// keeps these two filters, in the order above.
///
/// Beside the log, the relay-health layer reads the relay client's lines at
/// info and above ([`river_pilot_net::log_filter::RelayHealth`]): the subscriber's
/// hint is never quieter than info, even when the log asks for less.
pub(crate) fn subscriber_with<W>(
    writer: W,
    filter: EnvFilter,
) -> Box<dyn tracing::Subscriber + Send + Sync + 'static>
where
    W: for<'writer> tracing_subscriber::fmt::MakeWriter<'writer> + Send + Sync + 'static,
{
    use river_pilot_net::log_filter::{IrohLogFilter, RelayHealth};
    use tracing_subscriber::{
        Layer,
        filter::{FilterExt, LevelFilter, filter_fn},
        layer::SubscriberExt,
    };
    let iroh = if filter
        .max_level_hint()
        .is_some_and(|level| level >= LevelFilter::DEBUG)
    {
        IrohLogFilter::debug()
    } else {
        IrohLogFilter::default()
    };
    let format = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        // A failed log write is otherwise reported with `eprintln!`, which
        // panics when stderr fails too (a full disk), killing whichever task
        // logged: a link supervisor that dies that way never reconnects.
        .log_internal_errors(false);
    let loggable = filter_fn(loggable).and(iroh);
    // `EnvFilter` writes each directive back as it parsed it, one on spans
    // or fields with its `[`; no target or level holds one.
    if filter.to_string().contains('[') {
        let format = format.with_filter(filter).with_filter(loggable);
        return Box::new(
            tracing_subscriber::registry()
                .with(format)
                .with(RelayHealth.with_filter(RelayHealth::filter_with_spans())),
        );
    }
    let format = format.with_filter(loggable).with_filter(filter);
    Box::new(
        tracing_subscriber::registry()
            .with(format)
            .with(RelayHealth.with_filter(RelayHealth::filter())),
    )
}

const SEND_ABOUT: &str = "Posts an event into a thread from a script on this host, the way `warp send` messages one thread from another.

The thread reads it at its next model call as a peer event from `script:<label>`, and an idle or persistent thread wakes for it. It is not a user message: it starts no request and carries no user authorization.

The thread is one this host's daemon owns, or one it shows from a linked host, which gets the event once that link is up. Prints the delivered event as JSON; exits non-zero when the daemon is not running or the thread is missing or retired.";

/// `river-pilot daemon send`: posts a peer event into a thread on this host's
/// running daemon, for a script such as a cron job or a systemd timer.
#[derive(Debug, clap::Args)]
pub struct SendArgs {
    /// The thread's full id.
    #[arg(long)]
    thread: String,
    /// `blocker` for something the thread must deal with before going on.
    #[arg(long, value_enum, default_value_t = SendKind::Message)]
    kind: SendKind,
    /// Names the script: the event comes from `script:<label>`.
    #[arg(long, value_name = "LABEL")]
    from: Option<String>,
    /// The event text, at most 64 KiB; `-` or none reads stdin.
    text: Option<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SendKind {
    Message,
    Blocker,
}

/// `river-pilot daemon send …` from the desktop binary: the arguments after
/// `send`, as `river-pilot-daemon send` takes them.
pub fn send_command(args: &[String]) -> Result<()> {
    #[derive(Parser)]
    #[command(name = "river-pilot daemon send", long_about = SEND_ABOUT)]
    struct Command {
        #[command(flatten)]
        send: SendArgs,
    }
    let command = Command::parse_from(
        std::iter::once("river-pilot daemon send").chain(args.iter().map(String::as_str)),
    );
    send(&Dirs::from_env()?, command.send)
}

fn send(dirs: &Dirs, args: SendArgs) -> Result<()> {
    let text = match args.text {
        Some(text) if text != "-" => text,
        _ => {
            let mut text = String::new();
            std::io::stdin()
                .take(MAX_EVENT_BYTES as u64 + 1)
                .read_to_string(&mut text)
                .context("reading the event text from stdin")?;
            text
        }
    };
    if text.len() > MAX_EVENT_BYTES {
        bail!(
            "the event text is over {MAX_EVENT_BYTES} bytes; send a summary and the path of a file that holds the rest"
        );
    }
    if text.trim().is_empty() {
        bail!("the event text is empty; pass it as an argument or on stdin");
    }
    let kind = match args.kind {
        SendKind::Message => PeerKind::Message,
        SendKind::Blocker => PeerKind::Blocker,
    };
    print(control::send(
        dirs,
        &args.thread,
        args.from.as_deref(),
        kind,
        &text,
    )?)
}

fn print(value: serde_json::Value) -> Result<()> {
    println!("{value}");
    Ok(())
}

/// `river-pilot daemon import-provider-keys --stdin [--config PATH]` from the
/// desktop binary: stores provider API keys in this binary's own Keychain ACL
/// (macOS) or private 0600 files (Linux) without ever writing secrets to disk
/// or passing them on argv.
pub fn import_provider_keys_command(args: &[String]) -> Result<()> {
    #[derive(Parser)]
    #[command(name = "river-pilot daemon import-provider-keys")]
    struct ImportArgs {
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    }
    let parsed = ImportArgs::parse_from(
        std::iter::once("river-pilot daemon import-provider-keys")
            .chain(args.iter().map(String::as_str)),
    );
    if !parsed.stdin {
        bail!("pass --stdin to read provider keys from standard input");
    }
    let dirs = Dirs::from_env()?;
    let config_path = parsed.config.unwrap_or(dirs.config);
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("reading provider keys from stdin")?;
    print(import_provider_keys_json(&config_path, &input)?)
}

#[derive(serde::Deserialize)]
struct ImportedKeyEntry {
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    key: String,
}

fn import_provider_keys_json(
    config_path: &std::path::Path,
    input: &str,
) -> Result<serde_json::Value> {
    let secrets = river_pilot_core::api_keys::SystemSecrets::for_config(config_path);
    import_provider_keys_into(&secrets, config_path, input)
}

fn import_provider_keys_into(
    secrets: &dyn river_pilot_core::api_keys::Secrets,
    config_path: &std::path::Path,
    input: &str,
) -> Result<serde_json::Value> {
    let entries: Vec<ImportedKeyEntry> =
        serde_json::from_str(input.trim()).context("parsing provider key import JSON array")?;
    let mut handles = serde_json::Map::new();
    for entry in entries {
        let key = entry.key.trim();
        if key.is_empty() {
            bail!("provider key entry cannot have an empty key");
        }
        if let Some(account) = entry.account.filter(|a| !a.trim().is_empty()) {
            let account = account.trim();
            secrets
                .save(account, key)
                .with_context(|| format!("saving imported key for account {account:?}"))?;
            handles.insert(
                account.to_owned(),
                serde_json::Value::String(format!("session:{account}")),
            );
        } else if let Some(provider) = entry.provider.filter(|p| !p.trim().is_empty()) {
            let provider = provider.trim();
            let handle = river_pilot_core::api_keys::store(secrets, config_path, provider, key)?;
            handles.insert(provider.to_owned(), serde_json::Value::String(handle));
        } else {
            bail!("each provider key entry must name either \"account\" or \"provider\"");
        }
    }
    Ok(serde_json::json!({
        "imported": handles.len(),
        "handles": handles,
    }))
}

#[cfg(test)]
mod tests {
    /// The foreground commands that run grouped git or gh forward
    /// interrupts to them; the daemon, and every other command, keeps the
    /// signal handling it had.
    #[test]
    fn only_the_commands_that_run_grouped_git_or_gh_forward_interrupts() {
        let forwards = |args: &[&str]| {
            let args = Args::try_parse_from(
                std::iter::once("river-pilot-daemon").chain(args.iter().copied()),
            )
            .unwrap();
            super::forwards_interrupts(args.command.as_ref().unwrap())
        };
        for args in [
            &["swap-check"][..],
            &["onboard"],
            &["onboard", "doctor"],
            &["snapshot", "/tmp/out", "--without-branch-push"],
            &["restore", "/tmp/archive"],
        ] {
            assert!(forwards(args), "{args:?}");
        }
        for args in [
            &["run"][..],
            &["start"],
            &["stop"],
            &["status"],
            &["attach"],
            &["link"],
            &["drain"],
            &["dirs"],
        ] {
            assert!(!forwards(args), "{args:?}");
        }
    }

    use clap::error::ErrorKind;

    use super::*;

    #[test]
    fn version_is_the_installer_health_check() {
        let error = Args::try_parse_from(["river-pilot-daemon", "--version"]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::DisplayVersion);
        assert_eq!(error.exit_code(), 0);
    }

    #[test]
    fn capabilities_flag_and_subcommand_parse_without_other_args() {
        let flag = Args::try_parse_from(["river-pilot-daemon", "--capabilities"]).unwrap();
        assert!(flag.capabilities);
        assert!(flag.command.is_none());

        let sub = Args::try_parse_from(["river-pilot-daemon", "capabilities"]).unwrap();
        assert!(!sub.capabilities);
        assert!(matches!(sub.command, Some(Command::Capabilities)));

        let combined = Args::try_parse_from(["river-pilot-daemon", "--capabilities", "run"]);
        assert!(combined.is_err());

        let missing = Args::try_parse_from(["river-pilot-daemon"]).unwrap_err();
        assert_eq!(
            missing.kind(),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
        assert_eq!(missing.exit_code(), 2);

        let parsed: serde_json::Value =
            serde_json::from_str(crate::bg_verify_sweep::CAPABILITIES_JSON).unwrap();
        let caps: Vec<&str> = parsed["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            caps,
            vec![
                "bg_verify_sweep",
                "migration_recovery",
                "river_pilot_events"
            ]
        );
    }

    #[test]
    fn import_provider_keys_stores_account_and_provider_entries() {
        use std::collections::BTreeMap;
        use std::sync::Mutex;

        struct MemorySecrets(Mutex<BTreeMap<String, String>>);
        impl river_pilot_core::api_keys::Secrets for MemorySecrets {
            fn save(&self, account: &str, key: &str) -> Result<()> {
                self.0
                    .lock()
                    .unwrap()
                    .insert(account.to_owned(), key.to_owned());
                Ok(())
            }
            fn read(&self, account: &str) -> Result<String> {
                self.0
                    .lock()
                    .unwrap()
                    .get(account)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("missing"))
            }
            fn delete(&self, account: &str) -> Result<()> {
                self.0.lock().unwrap().remove(account);
                Ok(())
            }
        }

        let secrets = MemorySecrets(Mutex::new(BTreeMap::new()));
        let config = std::path::Path::new("/tmp/test-profile/config.toml");
        let payload = r#"[
            {"account": "key-12345678-openai", "key": "sk-direct-1"},
            {"provider": "anthropic", "key": "sk-ant-2"}
        ]"#;
        let report = import_provider_keys_into(&secrets, config, payload).unwrap();
        assert_eq!(report["imported"], 2);
        assert_eq!(
            secrets
                .0
                .lock()
                .unwrap()
                .get("key-12345678-openai")
                .map(String::as_str),
            Some("sk-direct-1")
        );
        let derived = river_pilot_core::api_keys::account_for(config, "anthropic");
        assert_eq!(
            secrets.0.lock().unwrap().get(&derived).map(String::as_str),
            Some("sk-ant-2")
        );
        assert!(
            import_provider_keys_into(&secrets, config, r#"[{"provider":"x","key":"   "}]"#)
                .is_err()
        );
        assert!(import_provider_keys_into(&secrets, config, r#"[{"key":"sk-only"}]"#).is_err());
    }
}
