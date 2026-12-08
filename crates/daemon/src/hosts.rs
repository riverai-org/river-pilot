//! `river-pilot-daemon hosts` and `river-pilot daemon hosts`: inspect and manage
//! host-to-host Iroh (`river-pilot/ssh/1`) links on the running daemon.

use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use crate::{Dirs, control};

/// Wait bound for quick host-link control calls (`status`, `allow`, `probe`, etc.).
const WAIT: Duration = river_pilot_core::ssh::DEFAULT_CONNECT_TIMEOUT;

/// Wait bound for `hosts reach`, which runs an SSH bootstrap command, a live
/// Iroh banner probe, and a full non-interactive SSH verification over Iroh.
const REACH_WAIT: Duration = Duration::from_secs(120);

pub const HOSTS_ABOUT: &str = "Shows and manages host-to-host SSH links over Iroh (`river-pilot/ssh/1`).

`allow` permits another computer's Iroh endpoint ID to reach this machine's local SSH server over Iroh (`river-pilot/ssh/1`), and with `--native` also to link to this daemon natively (`river-pilot/link/1`, without SSH authentication); `disallow` revokes both immediately. `reach <host>` bootstraps an existing SSH-reachable host in one step (allowing this computer there over SSH, with native links where that host's River Pilot has them, probing `river-pilot/ssh/1` and verifying a full non-interactive SSH session first, and only then switching `<host>` to Iroh with direct-SSH fallback).";

#[derive(Debug, clap::Args)]
pub struct HostsArgs {
    /// Prints JSON output.
    #[arg(long)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Option<HostsCommand>,
}

#[derive(Debug, Subcommand)]
pub enum HostsCommand {
    /// Prints this daemon's Iroh endpoint status, allowed inbound computers,
    /// and configured outbound Iroh host routes.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Allows `endpoint` to reach this machine's local `sshd` over `river-pilot/ssh/1`.
    Allow {
        endpoint: String,
        #[arg(long)]
        name: Option<String>,
        /// Also grants native links (`river-pilot/link/1`), which reach this
        /// daemon without SSH authentication, to the daemon whose host id is
        /// `--link-host`.
        #[arg(long, requires = "link_host")]
        native: bool,
        /// The host id the computer's daemon links as, for `--native`.
        #[arg(long)]
        link_host: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Disallows `endpoint` and immediately closes its live `river-pilot/ssh/1` connections.
    Disallow {
        endpoint: String,
        #[arg(long)]
        json: bool,
    },
    /// Probes a remote `river-pilot/ssh/1` endpoint and reads its SSH-2.0 banner
    /// without changing `iroh-hosts.toml` or existing host links.
    Probe {
        endpoint: String,
        #[arg(long = "relay")]
        relays: Vec<String>,
        #[arg(long = "addr")]
        addrs: Vec<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// One-command safe switchover for an existing SSH-reachable host: allows
    /// this computer on `<host>` over SSH, probes `river-pilot/ssh/1` and
    /// verifies a full non-interactive SSH session over Iroh, and switches
    /// `<host>` to Iroh (with direct-SSH fallback) only if verification succeeds.
    Reach {
        host: String,
        #[arg(long)]
        json: bool,
    },
    /// Configures an outbound Iroh route for `<host>` manually and redials it.
    Enable {
        host: String,
        #[arg(long)]
        endpoint: String,
        #[arg(long = "relay")]
        relays: Vec<String>,
        #[arg(long = "addr")]
        addrs: Vec<String>,
        /// Disable automatic fallback to direct SSH if Iroh fails before ready.
        #[arg(long)]
        no_fallback: bool,
        #[arg(long)]
        json: bool,
    },
    /// Removes `<host>`'s outbound Iroh route and returns it to direct SSH.
    Disable {
        host: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Parser)]
#[command(name = "river-pilot daemon hosts", long_about = HOSTS_ABOUT)]
struct Standalone {
    #[command(flatten)]
    args: HostsArgs,
}

/// Entry point for `river-pilot daemon hosts …` from the desktop binary.
pub fn run_from_args(args: &[String]) -> Result<()> {
    let exe = river_pilot_core::flavor::current()
        .installer
        .executable_name;
    let name = format!("{exe} daemon hosts");
    let parsed = Standalone::parse_from(
        std::iter::once(name.as_str()).chain(args.iter().map(String::as_str)),
    );
    let dirs = Dirs::from_env()?;
    run(&dirs, parsed.args)
}

fn backend(dirs: &Dirs, method: &str, params: Value, wait: Duration) -> Result<Value> {
    let call = json!({
        "request": "backend",
        "method": method,
        "params": params,
    });
    control::session_call(dirs, call, method, wait).map_err(|error| {
        let daemon = river_pilot_core::flavor::current().installer.daemon_name;
        match error.downcast_ref::<control::Refused>() {
            Some(refused) if refused.unknown_call() => anyhow::anyhow!(
                "the running {daemon} is older than `hosts` Iroh links; restart it on the installed build and try again ({refused})"
            ),
            _ => error,
        }
    })
}

pub fn run(dirs: &Dirs, args: HostsArgs) -> Result<()> {
    let top_json = args.json;
    match args
        .command
        .unwrap_or(HostsCommand::Status { json: top_json })
    {
        HostsCommand::Status { json } => {
            let status = backend(dirs, "host_iroh_status", json!({}), WAIT)?;
            if json || top_json {
                println!("{status}");
            } else {
                print!("{}", format_status(&status));
            }
            Ok(())
        }
        HostsCommand::Allow {
            endpoint,
            name,
            native,
            link_host,
            json,
        } => {
            let mut params = json!({ "endpoint": endpoint });
            // Only when asked: a daemon from before native links refuses the
            // parameter, and `allow` without it means what it always did.
            if native {
                params["native"] = json!(true);
                params["linkHost"] = json!(link_host);
            }
            if let Some(name) = name {
                params["name"] = json!(name);
            }
            let answer = backend(dirs, "host_iroh_allow", params, WAIT)?;
            if json || top_json {
                println!("{answer}");
            } else {
                let id = answer["endpoint"]["id"].as_str().unwrap_or("unknown");
                let state = answer["endpoint"]["state"].as_str().unwrap_or("unknown");
                println!(
                    "Allowed {} ({}). This daemon's Iroh endpoint: {id} ({state}).",
                    answer["allowed"]["name"].as_str().unwrap_or("computer"),
                    answer["allowed"]["endpoint"].as_str().unwrap_or(""),
                );
            }
            Ok(())
        }
        HostsCommand::Disallow { endpoint, json } => {
            let answer = backend(
                dirs,
                "host_iroh_disallow",
                json!({ "endpoint": endpoint }),
                WAIT,
            )?;
            if json || top_json {
                println!("{answer}");
            } else if answer["removed"] == true {
                println!(
                    "Disallowed {endpoint} and closed any live river-pilot/ssh/1 connections."
                );
            } else {
                println!("{endpoint} was not in the allowlist.");
            }
            Ok(())
        }
        HostsCommand::Probe {
            endpoint,
            relays,
            addrs,
            host,
            json,
        } => {
            let mut params = json!({
                "endpoint": endpoint,
                "relays": relays,
                "addrs": addrs,
            });
            if let Some(host) = host {
                params["host"] = json!(host);
            }
            let answer = backend(dirs, "host_iroh_probe", params, WAIT)?;
            if json || top_json {
                println!("{answer}");
            } else {
                let banner = answer["banner"].as_str().unwrap_or("");
                let path = answer["path"].as_str().unwrap_or("unknown");
                // A native link answers with no SSH banner; its protocol says it.
                let answered = if banner.is_empty() {
                    answer["protocol"].as_str().unwrap_or("")
                } else {
                    banner
                };
                println!("Reachable over Iroh ({path}): {answered}");
            }
            Ok(())
        }
        HostsCommand::Reach { host, json } => {
            let answer = backend(dirs, "host_iroh_reach", json!({ "host": host }), REACH_WAIT)?;
            if json || top_json {
                println!("{answer}");
            } else {
                let ep = answer["endpoint"].as_str().unwrap_or("");
                let path = answer["path"].as_str().unwrap_or("unknown");
                let banner = answer["banner"].as_str().unwrap_or("");
                println!(
                    "Switched {host} to Iroh ({ep}, {path}, {banner}; direct-SSH fallback enabled)."
                );
            }
            Ok(())
        }
        HostsCommand::Enable {
            host,
            endpoint,
            relays,
            addrs,
            no_fallback,
            json,
        } => {
            let answer = backend(
                dirs,
                "host_iroh_enable",
                json!({
                    "host": host,
                    "endpoint": endpoint,
                    "relays": relays,
                    "addrs": addrs,
                    "fallbackSsh": !no_fallback,
                }),
                WAIT,
            )?;
            if json || top_json {
                println!("{answer}");
            } else {
                println!(
                    "Enabled Iroh route for {host} -> {endpoint} (fallback SSH: {}).",
                    if no_fallback { "off" } else { "on" }
                );
            }
            Ok(())
        }
        HostsCommand::Disable { host, json } => {
            let answer = backend(dirs, "host_iroh_disable", json!({ "host": host }), WAIT)?;
            if json || top_json {
                println!("{answer}");
            } else if answer["removed"] == true {
                println!("Disabled Iroh route for {host}; returned to direct SSH.");
            } else {
                println!("{host} had no Iroh route configured.");
            }
            Ok(())
        }
    }
}

fn format_status(status: &Value) -> String {
    let mut out = String::new();
    let ep = &status["endpoint"];
    let state = ep["state"].as_str().unwrap_or("off");
    let id = ep["id"].as_str().unwrap_or("none");
    let ssh_port = status["sshPort"].as_u64().unwrap_or(22);
    out.push_str(&format!("Endpoint: {state} (id: {id}"));
    if let Some(port) = ep["port"].as_u64() {
        out.push_str(&format!(", udp port: {port}"));
    }
    if let Some(relay) = ep["homeRelay"].as_str() {
        out.push_str(&format!(", relay: {relay}"));
    }
    out.push_str(&format!(", local ssh port: {ssh_port})\n"));

    let allow = status["allow"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    out.push_str(&format!("\nAllowed inbound computers ({}):\n", allow.len()));
    if allow.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for entry in allow {
            let name = entry["name"].as_str().unwrap_or("");
            let ep = entry["endpoint"].as_str().unwrap_or("");
            out.push_str(&format!("  - {name} ({ep})\n"));
        }
    }

    let dial = status["dial"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    out.push_str(&format!("\nOutbound Iroh host routes ({}):\n", dial.len()));
    if dial.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for entry in dial {
            let host = entry["host"].as_str().unwrap_or("");
            let ep = entry["endpoint"].as_str().unwrap_or("");
            let fallback = entry["fallbackSsh"].as_bool().unwrap_or(true);
            let live = entry["livePath"]["path"].as_str().unwrap_or("idle");
            out.push_str(&format!(
                "  - {host} -> {ep} (path: {live}, fallback ssh: {})\n",
                if fallback { "on" } else { "off" }
            ));
        }
    }
    out
}

/// Helper used by `ssh::Target::for_host` to check whether the local daemon's
/// Iroh endpoint is `ready` without starting one. When running inside the
/// daemon process itself (`host_install`), reads in-process state directly
/// instead of making a blocking Unix-socket IPC call back to our own socket.
pub(crate) fn local_daemon_iroh_ready(dirs: &Dirs) -> Result<bool> {
    if river_pilot_core::phone_endpoint::is_ready() {
        return Ok(true);
    }
    if crate::run::is_in_daemon() {
        return Ok(false);
    }
    if !dirs.socket.exists() {
        return Ok(false);
    }
    let status = backend(
        dirs,
        "host_iroh_status",
        json!({}),
        river_pilot_net::endpoint::STEP_DEADLINE,
    )
    .context("checking local daemon Iroh status")?;
    Ok(status["endpoint"]["state"] == "ready")
}
