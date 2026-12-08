//! SSH bootstrap implementation of [`river_pilot_core::iroh_hosts::HostReacher`]
//! for `host_iroh_reach` (`river-pilot-daemon hosts reach <host>`).

use std::{future::Future, path::Path, pin::Pin, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use river_pilot_core::{
    delegation::MAX_EVENT_BYTES,
    iroh_hosts::{
        DEFAULT_SSH_PORT, HostReacher, RemoteAllowed, parse_addr_hints, parse_endpoint_id,
        parse_relay_hints,
    },
    ssh::{
        DEFAULT_CONNECT_TIMEOUT, is_ssh_auth_error, is_ssh_auth_or_host_key_error,
        is_ssh_host_key_error,
    },
};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tracing::debug;

use crate::ssh::{STDERR_DRAIN, Target, quote, read_ready, read_ready_flag, ssh, tail_stderr};

/// Runs `<daemon> hosts allow <my-id> --name=<my-name> --json` on the target
/// host over direct SSH (via the flavor-driven [`crate::install::daemon_script_no_fallback`]
/// discovery script, matching the active distribution flavor's daemon path and
/// data root without falling back to a legacy daemon) and parses the target's
/// Iroh endpoint details.
pub struct Reacher;

impl HostReacher for Reacher {
    fn allow_on_remote(
        &self,
        host: &str,
        my_endpoint: &str,
        my_name: &str,
    ) -> Pin<Box<dyn Future<Output = Result<RemoteAllowed>> + Send>> {
        let host = host.to_owned();
        let my_endpoint = my_endpoint.to_owned();
        let my_name = my_name.to_owned();
        Box::pin(async move { allow_once(&host, &my_endpoint, &my_name, None).await })
    }

    fn grant_native_on_remote(
        &self,
        host: &str,
        my_endpoint: &str,
        my_name: &str,
        my_host: &str,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
        let host = host.to_owned();
        let my_endpoint = my_endpoint.to_owned();
        let my_name = my_name.to_owned();
        let my_host = my_host.to_owned();
        Box::pin(async move {
            match allow_once(&host, &my_endpoint, &my_name, Some(&my_host)).await {
                Ok(_) => Ok(()),
                // A River Pilot from before native links refuses `--native`:
                // it keeps the SSH-only allowance it just gave.
                Err(error) if error.is::<RemoteRefused>() => {
                    debug!(%host, error = %format!("{error:#}"), "the host grants no native links");
                    Ok(())
                }
                Err(error) => Err(error),
            }
        })
    }

    fn verify_ssh_over_iroh(
        &self,
        host: &str,
        endpoint: &str,
        control_socket: Option<&Path>,
        banner: &str,
        remote_ssh_port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send>> {
        let host = host.to_owned();
        let endpoint = endpoint.to_owned();
        let control_socket = control_socket.map(Path::to_path_buf);
        let banner = banner.to_owned();
        Box::pin(async move {
            let target = verification_target_for_host(&host, &endpoint, control_socket.as_deref())?;
            let mut child = ssh(&target, &river_pilot_core::ssh::ready("true")).await?;
            let stderr = Arc::new(Mutex::new(String::new()));
            let auth_or_host_key_line = Arc::new(Mutex::new(None));
            let mut stderr_task = tail_stderr_with_auth_line(
                &target.name,
                child.take_stderr(),
                stderr.clone(),
                auth_or_host_key_line.clone(),
            )
            .map(|handle| AbortHandleGuard(Some(handle)));
            drop(child.take_stdin());
            let mut stdout =
                BufReader::new(child.take_stdout().context("ssh stdout is not piped")?);

            // Follow River Pilot's SSH setup policy (`core/src/ssh.rs`): put no
            // application deadline on SSH setup, authentication, or login-shell
            // startup before `RIVER_PILOT_READY`; OpenSSH bounds connect/KEX via
            // its configured `ConnectTimeout` and dead links via `ServerAlive*`.
            let saw_ready = match read_ready_flag(&mut stdout).await {
                Ok((saw_ready, _)) => saw_ready,
                Err(error) => {
                    terminate_child_bounded(&mut child).await;
                    drain_stderr(&mut stderr_task).await;
                    let stderr_text = stderr.lock().clone();
                    let matched_line = auth_or_host_key_line.lock().clone();
                    let err_text = format!("{error:#}");
                    let detail =
                        verification_detail(&stderr_text, matched_line.as_deref(), &err_text);
                    bail!(
                        "Iroh SSH verification to {host} failed before switchover ({detail}); existing SSH link left untouched"
                    );
                }
            };

            // Start the application deadline only once the remote script is running
            // (or wait briefly for the exiting ssh child if stdout closed early).
            let status = match tokio::time::timeout(DEFAULT_CONNECT_TIMEOUT, child.wait()).await {
                Ok(Ok(status)) => status,
                Ok(Err(error)) => {
                    terminate_child_bounded(&mut child).await;
                    drain_stderr(&mut stderr_task).await;
                    return Err(error).with_context(|| {
                        format!("waiting for SSH verification over Iroh to {host}")
                    });
                }
                Err(_) => {
                    terminate_child_bounded(&mut child).await;
                    drain_stderr(&mut stderr_task).await;
                    let stderr_text = stderr.lock().clone();
                    let matched_line = auth_or_host_key_line.lock().clone();
                    let detail =
                        verification_detail(&stderr_text, matched_line.as_deref(), "timed out");
                    bail!(
                        "Iroh SSH verification to {host} timed out after {}s ({detail}); existing SSH link left untouched",
                        DEFAULT_CONNECT_TIMEOUT.as_secs()
                    );
                }
            };

            drain_stderr(&mut stderr_task).await;
            if saw_ready && status.success() {
                return Ok(());
            }

            let stderr_text = stderr.lock().clone();
            let matched_line = auth_or_host_key_line.lock().clone();
            let fallback_status = status.to_string();
            let detail =
                verification_detail(&stderr_text, matched_line.as_deref(), &fallback_status);
            let is_host_key = matched_line.as_deref().is_some_and(is_ssh_host_key_error)
                || is_ssh_host_key_error(&stderr_text);
            let is_auth = matched_line.as_deref().is_some_and(is_ssh_auth_error)
                || is_ssh_auth_error(&stderr_text);
            if is_host_key {
                bail!(
                    "Iroh reached {host}'s local SSH server (127.0.0.1:{remote_ssh_port}, {banner}), but SSH host-key verification failed ({detail}). {host}'s local SSH server may present a different host key than your direct SSH path (such as Tailscale SSH) or is not yet trusted in ~/.ssh/known_hosts. Existing SSH link left untouched."
                );
            }
            if is_auth {
                bail!(
                    "Iroh reached {host}'s local SSH server (127.0.0.1:{remote_ssh_port}, {banner}), but SSH authentication failed ({detail}). Iroh connects to {host}'s local SSH server, which requires standard SSH key authentication (for example in ~/.ssh/authorized_keys on {host}); Tailscale SSH alone does not authenticate Iroh links. Existing SSH link left untouched."
                );
            }
            bail!(
                "Iroh SSH verification to {host} failed before switchover ({detail}); existing SSH link left untouched"
            );
        })
    }
}

/// `hosts allow` ran on the far host and refused: an older daemon, for one,
/// refuses `--native`.
#[derive(Debug)]
struct RemoteRefused;

impl std::fmt::Display for RemoteRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the far host refused `hosts allow`")
    }
}

/// Runs `<daemon> hosts allow <my-id> --name=<my-name> --json` on `host`
/// once, as [`Reacher::allow_on_remote`] describes, with `--native
/// --link-host=<host id>` when `native` names this daemon's host id.
async fn allow_once(
    host: &str,
    my_endpoint: &str,
    my_name: &str,
    native: Option<&str>,
) -> Result<RemoteAllowed> {
    let flavor = river_pilot_core::flavor::current().installer;
    let daemon = flavor.daemon_name;
    let cli = flavor.executable_name;
    let my_id = parse_endpoint_id(my_endpoint)?.to_string();
    let target = direct_link_target(host)?;
    let name_flag = format!("--name={my_name}");
    let native_flag = native.map_or_else(String::new, |my_host| {
        format!(" --native {}", quote(&format!("--link-host={my_host}")))
    });
    let args = format!(
        "hosts allow {} {}{native_flag} --json",
        quote(&my_id),
        quote(&name_flag)
    );
    let script = crate::install::daemon_script_no_fallback(&args);
    let mut child = ssh(&target, &river_pilot_core::ssh::ready(&script)).await?;
    let stderr = Arc::new(Mutex::new(String::new()));
    tail_stderr(&target.name, child.take_stderr(), stderr.clone());
    // Drop stdin immediately so the remote command never waits for input.
    drop(child.take_stdin());
    let mut stdout = BufReader::new(child.take_stdout().context("ssh stdout is not piped")?);
    let _ = read_ready(&mut stdout).await?;
    // Bound post-READY remote output to MAX_EVENT_BYTES and
    // DEFAULT_CONNECT_TIMEOUT (30s, matching `hosts.rs::WAIT` so a
    // remote `host_iroh_allow` waiting up to STEP_DEADLINE for a home
    // relay on a firewalled LAN never races this timeout).
    let (output, status) = tokio::time::timeout(DEFAULT_CONNECT_TIMEOUT, async {
        let mut raw = Vec::new();
        stdout
            .take(MAX_EVENT_BYTES as u64 + 1)
            .read_to_end(&mut raw)
            .await
            .with_context(|| format!("reading hosts allow output from {host}"))?;
        ensure!(
            raw.len() <= MAX_EVENT_BYTES,
            "`{daemon} hosts allow` on {host} exceeded {MAX_EVENT_BYTES} bytes of output"
        );
        let output = String::from_utf8(raw)
            .with_context(|| format!("non-UTF-8 hosts allow output from {host}"))?;
        let status = child
            .wait()
            .await
            .with_context(|| format!("waiting for ssh to {host}"))?;
        Ok::<_, anyhow::Error>((output, status))
    })
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "`{daemon} hosts allow` on {host} timed out after {}s",
            DEFAULT_CONNECT_TIMEOUT.as_secs()
        )
    })??;
    let stderr_text = stderr.lock().clone();
    if output.trim() == "RIVER_PILOT_MISSING" {
        bail!("{daemon} is not installed on {host}; install it with `{cli} daemon install {host}`");
    }
    if !status.success() {
        let detail = stderr_text
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("ssh command failed");
        // The command ran there and refused (ssh's own failures exit 255):
        // an older daemon, for one, takes no `--native`.
        // Exit 2 is a usage error: an older daemon refusing `--native`.
        // Any other failure there is an error of its own.
        if native.is_some() && status.code() == Some(2) {
            return Err(anyhow::anyhow!(
                "`{daemon} hosts allow --native` on {host} failed ({status}): {detail}"
            )
            .context(RemoteRefused));
        }
        if stderr_text.contains("unrecognized subcommand")
            || stderr_text.contains(&format!("usage: {cli} daemon"))
            || stderr_text.contains("usage: river-pilot daemon")
        {
            bail!(
                "{daemon} on {host} does not support `hosts allow` yet; update it with `{cli} daemon install {host}`"
            );
        }
        bail!("`{daemon} hosts allow` on {host} failed ({status}): {detail}");
    }
    let json_line = output
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .with_context(|| {
            format!(
                "unexpected output from `{daemon} hosts allow` on {host}: {:?}",
                output.trim()
            )
        })?;
    let parsed: Value = serde_json::from_str(json_line)
        .with_context(|| format!("decoding hosts allow JSON from {host}: {json_line:?}"))?;
    parse_remote_allowed(host, &parsed)
}

/// Builds a direct SSH [`Target`] matching the live peer link
/// (`river_pilot_core::peers::transport`): uses `host` as the SSH destination
/// directly without importing retired `[remotes.<host>]` overrides from
/// `config.toml`, and enforces `StrictHostKeyChecking=yes` so permissive
/// ambient SSH settings cannot auto-trust an unknown host key.
fn direct_link_target(host: &str) -> Result<Target> {
    river_pilot_core::config::validate_ssh_destination(host)?;
    Ok(Target {
        name: host.to_owned(),
        program: std::env::var_os("RIVER_PILOT_SSH")
            .map(Into::into)
            .unwrap_or_else(|| "ssh".into()),
        destination: host.to_owned(),
        forward_agent: false,
        ssh_options: vec!["-o".to_owned(), "StrictHostKeyChecking=yes".to_owned()],
        iroh_proxy: None,
    })
}

/// Builds the verification [`Target`] matching the live peer link
/// (`river_pilot_core::peers::transport`): uses `host` as the SSH destination
/// directly without importing retired `[remotes.<host>]` overrides from
/// `config.toml`, enforces `StrictHostKeyChecking=yes` so permissive ambient
/// SSH settings cannot auto-trust an unknown key, disables agent/X11/port
/// forwardings, and routes through `iroh-proxy` with `fallback_ssh: false`.
fn verification_target_for_host(
    host: &str,
    endpoint: &str,
    control_socket: Option<&Path>,
) -> Result<Target> {
    let mut target = direct_link_target(host)?;
    let command = river_pilot_core::ssh::iroh_proxy_command(endpoint, host, control_socket)?;
    target.ssh_options.extend([
        "-o".to_owned(),
        "ForwardX11=no".to_owned(),
        "-o".to_owned(),
        "ClearAllForwardings=yes".to_owned(),
    ]);
    target.iroh_proxy = Some(river_pilot_core::link::IrohProxy {
        endpoint: endpoint.to_owned(),
        command,
        fallback_ssh: false,
    });
    Ok(target)
}

struct AbortHandleGuard(Option<tokio::task::JoinHandle<()>>);

impl Drop for AbortHandleGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

async fn drain_stderr(task: &mut Option<AbortHandleGuard>) {
    struct AbortOnDrop(tokio::task::AbortHandle);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    if let Some(mut guard) = task.take()
        && let Some(handle) = guard.0.take()
    {
        let _abort = AbortOnDrop(handle.abort_handle());
        let _ = tokio::time::timeout(STDERR_DRAIN, handle).await;
    }
}

async fn terminate_child_bounded(child: &mut river_pilot_harness::environment::GroupChild) {
    child
        .signaller()
        .send(river_pilot_harness::environment::SIGTERM);
    if tokio::time::timeout(std::time::Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        child
            .signaller()
            .send(river_pilot_harness::environment::SIGKILL);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await;
    }
}

fn tail_stderr_with_auth_line(
    name: &str,
    stderr: Option<tokio::process::ChildStderr>,
    tail: Arc<Mutex<String>>,
    auth_or_host_key_line: Arc<Mutex<Option<String>>>,
) -> Option<tokio::task::JoinHandle<()>> {
    const STDERR_CAP: usize = 4096;
    let stderr = stderr?;
    let name = name.to_owned();
    Some(tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            debug!(remote = %name, "ssh (iroh verify): {line}");
            if is_ssh_auth_or_host_key_error(&line) {
                let is_host_key = is_ssh_host_key_error(&line);
                let mut slot = auth_or_host_key_line.lock();
                if slot.is_none()
                    || (is_host_key
                        && slot
                            .as_deref()
                            .is_some_and(|prev| !is_ssh_host_key_error(prev)))
                {
                    *slot = Some(line.clone());
                }
            }
            let mut tail = tail.lock();
            tail.push_str(&line);
            tail.push('\n');
            if tail.len() > STDERR_CAP {
                let mut cut = tail.len() - STDERR_CAP;
                while !tail.is_char_boundary(cut) {
                    cut += 1;
                }
                tail.drain(..cut);
            }
        }
    }))
}

fn verification_detail<'a>(
    stderr: &'a str,
    matched_line: Option<&'a str>,
    fallback: &'a str,
) -> &'a str {
    if let Some(line) = matched_line.map(str::trim).filter(|line| !line.is_empty()) {
        return line;
    }
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(fallback)
}

fn parse_remote_allowed(host: &str, value: &Value) -> Result<RemoteAllowed> {
    let ep_obj = &value["endpoint"];
    let raw_id = ep_obj["id"].as_str().with_context(|| {
        format!(
            "remote host {host} did not report an Iroh endpoint ID (state: {:?})",
            ep_obj["state"]
        )
    })?;
    let endpoint = parse_endpoint_id(raw_id)?;

    let mut raw_relays: Vec<String> = Vec::new();
    if let Some(home) = ep_obj["homeRelay"].as_str() {
        raw_relays.push(home.to_owned());
    }
    if let Some(relays) = ep_obj["relays"].as_array() {
        for relay in relays {
            if let Some(url) = relay["url"].as_str() {
                raw_relays.push(url.to_owned());
            } else if let Some(url) = relay.as_str() {
                raw_relays.push(url.to_owned());
            }
        }
    }
    let relays = parse_relay_hints(&raw_relays).unwrap_or_default();

    let raw_addrs: Vec<String> = ep_obj["addrs"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let addrs = parse_addr_hints(&raw_addrs).unwrap_or_default();

    let ssh_port = value["sshPort"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|&port| port != 0)
        .unwrap_or(DEFAULT_SSH_PORT);

    Ok(RemoteAllowed {
        endpoint,
        relays,
        addrs,
        ssh_port,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parse_remote_allowed_handles_missing_invalid_and_custom_ssh_port() -> Result<()> {
        let ep = river_pilot_net::SecretKey::generate().public();
        let ep_str = ep.to_string();

        // Older remote daemon omitting sshPort defaults to 22.
        let omitted = parse_remote_allowed("vm-old", &json!({ "endpoint": { "id": ep_str } }))?;
        assert_eq!(omitted.endpoint, ep);
        assert_eq!(omitted.ssh_port, DEFAULT_SSH_PORT);

        // Zero or out-of-range sshPort defaults safely to 22.
        for bad in [json!(0), json!(70000), json!("2222")] {
            let parsed = parse_remote_allowed(
                "vm-bad",
                &json!({ "sshPort": bad, "endpoint": { "id": ep_str } }),
            )?;
            assert_eq!(parsed.ssh_port, DEFAULT_SSH_PORT);
        }

        // Valid custom sshPort is preserved.
        let custom = parse_remote_allowed(
            "vm-custom",
            &json!({ "sshPort": 2222, "endpoint": { "id": ep_str } }),
        )?;
        assert_eq!(custom.ssh_port, 2222);
        Ok(())
    }

    #[test]
    fn verification_target_matches_live_link_and_ignores_retired_remotes() -> Result<()> {
        let ep = river_pilot_net::SecretKey::generate().public().to_string();
        let target = verification_target_for_host("vm-live", &ep, None)?;
        assert_eq!(target.name, "vm-live");
        assert_eq!(target.destination, "vm-live");
        assert!(!target.forward_agent);
        assert_eq!(
            target.ssh_options,
            vec![
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ForwardX11=no",
                "-o",
                "ClearAllForwardings=yes",
            ]
        );
        let proxy = target.iroh_proxy.expect("iroh proxy attached");
        assert_eq!(proxy.endpoint, ep);
        assert!(!proxy.fallback_ssh);
        assert!(proxy.command.contains("iroh-proxy"));
        Ok(())
    }
}
