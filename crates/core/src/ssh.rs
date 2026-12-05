//! What every ssh River Pilot starts has in common: a peer link's
//! (`link::Transport::Ssh`), the CLI's to a remote daemon, and the
//! installer's, rsync's and `river-pilot daemon …`'s on a host.
//!
//! River Pilot puts no clock of its own on ssh's setup, which on a slow link can
//! take many seconds and still work. ssh bounds its own phases: its
//! `ConnectTimeout` the TCP connect and the protocol handshake, and its
//! `ServerAlive*` options a connection that dies once the session is up.
//! Authentication and the remote login shell take as long as they take. A
//! River Pilot deadline on the far end's work starts only once the script River Pilot
//! sent is running, which the script says by printing `READY` before
//! anything else (`ready`).
//!
//! sshd runs the remote command through the remote account's login shell,
//! `<shell> -c <command>`, and that shell may be any: sh, bash, zsh, fish,
//! csh or tcsh, nushell. They agree on little: fish reads `\'` and `\\` as
//! escapes inside single quotes, csh refuses a newline inside them, nushell
//! and elvish have quoting of their own. So no script goes to the login
//! shell as text. It gets only `remote`'s command: `sh`, a fixed decoder,
//! and the script's base64, in characters every one of those shells reads
//! the same.

use std::{ffi::OsStr, path::Path, time::Duration};

use base64::Engine;

use crate::credentials::{ssh_g_printed, ssh_g_printed_blocking, ssh_setting};

/// The `ConnectTimeout` River Pilot gives ssh for a destination whose own ssh
/// configuration sets none. A value the user's configuration sets, or one
/// of the user's own `-o` options, always applies instead (`options`). It
/// bounds only ssh's TCP connect and key exchange, never authentication or
/// the login shell. It is generous, so a slow but working link connects,
/// and still lets a host that never answers fail, for a link to dial again.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The line a script River Pilot runs over ssh prints first, once the remote's
/// login shell has started it: the remote end is running from here on, so
/// a deadline on its own work may start. A reader consumes it before
/// anything parses the script's output. Only a script built by `ready`
/// prints it, so a reader from before it never sees it.
pub const READY: &str = "RIVER_PILOT_READY";

/// `script` printing `READY` before it does anything else, on a line of
/// its own: the newline before it ends any line a login file left open.
pub fn ready(script: &str) -> String {
    format!("printf '\\n%s\\n' {READY}\n{script}")
}

/// The acknowledgment token a client sends on stdin after observing [`READY`]
/// when running a script wrapped by [`ready_with_ack`].
pub const READY_ACK: &str = "GO";

/// Like [`ready`], but waits for the client to acknowledge [`READY`] by
/// writing [`READY_ACK`] (`GO\n`) on stdin before running `script`.
///
/// Used when direct-SSH fallback is armed on an Iroh-proxied attempt: if the
/// tunnel drops after the remote prints [`READY`] but before the client
/// observes it, the client never writes `GO\n`, `read` receives EOF and exits
/// non-zero without executing `script`, so fallback cannot replay mutations.
pub fn ready_with_ack(script: &str) -> String {
    format!(
        "printf '\\n%s\\n' {READY}\nIFS= read -r _river_pilot_go && [ \"$_river_pilot_go\" = {READY_ACK} ] || exit 1\n{script}"
    )
}

/// The remote command that runs `script` with `sh` whatever the remote's
/// login shell is, printing `READY` first: what a peer link runs at the
/// far end (`link::Transport::Ssh`).
pub fn bridge(script: &str) -> String {
    remote(&ready(script))
}

/// The first line of every script `remote` sends, a comment to `sh`. The
/// far end runs only what decodes to text that starts with it, so a
/// decoder that reads the flag as something else is passed over, never
/// run: an older Mac's `base64 -d` is `--debug`, and encodes.
pub const SCRIPT_MARK: &str = "# river-pilot";

/// The remote command that runs `script` with `sh` whatever the remote's
/// login shell is: `exec sh -c '<decoder>' sh '<base64>'`, the base64 of
/// `SCRIPT_MARK`, a newline and `script`. Outside its two single-quoted
/// words it is only `exec sh -c` and `sh`; inside them there is no `'`,
/// `\`, `!`, backtick or newline. So sh, bash, zsh, ksh, fish, csh, tcsh,
/// nushell and elvish all run `sh` with the same arguments, and nothing of
/// the script reaches the login shell, whatever a later script holds.
///
/// The decoder (`decoder`) runs the script as `sh -c <script>`, as the far
/// end always ran it: `$0` is `sh`, there are no arguments, stdin is ssh's
/// untouched. It needs `sh` and `base64` or `openssl` there, which every
/// Linux and macOS has. The command is one argument of the login shell's,
/// a third longer than the script: the link's is under 7 KiB, against
/// the 128 KiB Linux takes in one argument.
pub fn remote(script: &str) -> String {
    let (before, after) = remote_frame();
    format!(
        "{before}{}{after}",
        base64::engine::general_purpose::STANDARD.encode(format!("{SCRIPT_MARK}\n{script}"))
    )
}

/// The text `remote` puts before a script's base64 and after it, for a
/// script that encodes its own command where it runs (`cli setup`'s
/// wrapper).
pub fn remote_frame() -> (String, &'static str) {
    (format!("exec sh -c '{}' sh '", decoder()), "'")
}

/// What `sh` runs at the far end with the script's base64 as `$1`. It
/// decodes it with the first decoder there that gives back a script, one
/// that starts with `SCRIPT_MARK`: `base64 -d` (GNU, uutils, BusyBox,
/// toybox, a recent macOS), `base64 -D` (every macOS), else
/// `openssl base64 -d -A`. It runs the script with `sh -c`, so the script
/// sees nothing of the decoder's. With no decoder that works it says so on
/// stderr and exits 127, as a missing command does.
fn decoder() -> String {
    format!(
        r#"for d in "base64 -d" "base64 -D" "openssl base64 -d -A"; do s=$(printf %s "$1" | $d 2>/dev/null) && case $s in "{SCRIPT_MARK}"*) exec sh -c "$s";; esac; done; echo river-pilot: cannot decode the script here, with neither base64 nor openssl >&2; exit 127"#
    )
}

/// Single-quotes `text` for `sh`: a word in a script `sh` runs, never a
/// command for a remote login shell, which may be fish or csh (`remote`).
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Builds the OpenSSH `ProxyCommand` that tunnels an SSH connection to
/// `endpoint` (for `host`) through this daemon's `iroh-proxy` subcommand on
/// `socket`. Detects whether the current executable is a daemon binary
/// (`river-pilot-daemon`, a downstream `<flavor>-daemon`, etc.) or the desktop
/// app binary (`river-pilot`, a downstream `<flavor>`, etc.).
pub fn iroh_proxy_command(
    endpoint: &str,
    host: &str,
    socket: Option<&Path>,
) -> anyhow::Result<String> {
    let exe = std::env::current_exe()
        .map_err(|error| anyhow::anyhow!("resolving current executable for iroh-proxy: {error}"))?;
    iroh_proxy_command_for(&exe, endpoint, host, socket)
}

/// [`iroh_proxy_command`] for an explicit executable path.
///
/// Quotes a single argument for Win32-OpenSSH's `ProxyCommand` (`CreateProcessW`
/// / `CommandLineToArgvW` double-quote rules, not POSIX single quotes).
fn quote_windows_proxy_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Rejects control characters (`\n`, `\r`, `\0`, etc.) in every argument and
/// escapes `%` as `%%` so OpenSSH's `percent_expand()` passes literal `%`
/// characters through unchanged. On Unix, callers spawning `ssh` with this
/// command should also set `SHELL=/bin/sh` so non-POSIX login shells (such as
/// `fish`) interpret the POSIX single quotes consistently; on Windows, uses
/// native `CreateProcessW` double-quoting for Win32-OpenSSH.
pub fn iroh_proxy_command_for(
    exe: &Path,
    endpoint: &str,
    host: &str,
    socket: Option<&Path>,
) -> anyhow::Result<String> {
    iroh_proxy_command_with_platform(exe, endpoint, host, socket, cfg!(windows))
}

fn iroh_proxy_command_with_platform(
    exe: &Path,
    endpoint: &str,
    host: &str,
    socket: Option<&Path>,
    windows: bool,
) -> anyhow::Result<String> {
    let exe_text = exe.to_string_lossy();
    let reject_control = |label: &str, value: &str| -> anyhow::Result<()> {
        if value.chars().any(char::is_control) {
            anyhow::bail!("iroh-proxy {label} must not contain control characters");
        }
        Ok(())
    };
    reject_control("executable path", &exe_text)?;
    reject_control("endpoint", endpoint)?;
    reject_control("host", host)?;
    let daemon_name = crate::flavor::current().installer.daemon_name;
    let file_name = if windows {
        exe_text
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
    } else {
        exe.file_name().and_then(|name| name.to_str())
    };
    let is_daemon = file_name.is_some_and(|raw| {
        let raw_bytes = raw.as_bytes();
        let name_bytes = if windows
            && raw_bytes.len() >= 4
            && raw_bytes[raw_bytes.len() - 4..].eq_ignore_ascii_case(b".exe")
        {
            &raw_bytes[..raw_bytes.len() - 4]
        } else {
            raw_bytes
        };
        let daemon_bytes = daemon_name.as_bytes();
        name_bytes.eq_ignore_ascii_case(daemon_bytes)
            || (name_bytes.len() >= b"-daemon".len()
                && name_bytes[name_bytes.len() - b"-daemon".len()..]
                    .eq_ignore_ascii_case(b"-daemon"))
            || (name_bytes.len() >= b"river-pilot-daemon-".len()
                && name_bytes[..b"river-pilot-daemon-".len()]
                    .eq_ignore_ascii_case(b"river-pilot-daemon-"))
            || (name_bytes.len() > daemon_bytes.len()
                && name_bytes[..daemon_bytes.len()].eq_ignore_ascii_case(daemon_bytes)
                && name_bytes[daemon_bytes.len()] == b'-')
    });
    let subcommand = if is_daemon {
        "iroh-proxy"
    } else {
        "daemon iroh-proxy"
    };
    let q = |value: &str| -> String {
        if windows {
            quote_windows_proxy_arg(value)
        } else {
            quote(value)
        }
    };
    let mut cmd = format!(
        "{} {subcommand} --endpoint {} --host {}",
        q(&exe_text),
        q(endpoint),
        q(host),
    );
    if let Some(socket) = socket {
        let socket_text = socket.to_string_lossy();
        reject_control("socket path", &socket_text)?;
        cmd.push_str(&format!(" --socket {}", q(&socket_text)));
    }
    // OpenSSH runs `percent_expand()` over the entire `ProxyCommand` string:
    // doubling `%` prevents `%h`/`%r`/etc. expansion or unknown-key errors.
    Ok(cmd.replace('%', "%%"))
}

/// Whether `text` (SSH stderr or error message) indicates an SSH host-key
/// verification failure.
pub fn is_ssh_host_key_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
        || lower.contains("offending ")
}

/// Whether `text` (SSH stderr or error message) indicates an SSH authentication
/// failure.
pub fn is_ssh_auth_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("too many authentication failures")
        || lower.contains("no more authentication methods")
}

/// Whether `text` (SSH stderr or error message) indicates an SSH host-key or
/// authentication failure rather than an Iroh transport failure.
pub fn is_ssh_auth_or_host_key_error(text: &str) -> bool {
    is_ssh_host_key_error(text) || is_ssh_auth_error(text)
}

/// The options every ssh River Pilot starts to `destination` with `program`
/// begins with, ahead of its own and of `user`, the user's own options for
/// it: `-T`, `BatchMode=yes`, and `ConnectTimeout=DEFAULT_CONNECT_TIMEOUT`
/// unless ssh's configuration for `destination` already sets one. A value
/// on ssh's command line overrides the configuration's, so River Pilot passes
/// its default only when the user set none. `ssh -G` reads that, with
/// `user`, so a `-F` or `-o ConnectTimeout` there counts. It runs for each
/// connection, so an edited configuration applies to the next one; one
/// that fails or outlasts `credentials::SSH_LIMIT` leaves River Pilot's default.
pub async fn options(program: &OsStr, user: &[String], destination: &str) -> Vec<String> {
    with_connect_timeout(ssh_g_printed(program, &settings_args(user, destination)).await)
}

/// `options` for a caller that cannot await.
pub fn options_blocking(program: &OsStr, user: &[String], destination: &str) -> Vec<String> {
    with_connect_timeout(ssh_g_printed_blocking(
        program,
        &settings_args(user, destination),
    ))
}

/// The arguments of the `ssh -G` that reads `destination`'s configuration.
fn settings_args(user: &[String], destination: &str) -> Vec<String> {
    let mut args = user.to_vec();
    args.extend(["-G".to_owned(), "--".to_owned(), destination.to_owned()]);
    args
}

/// The leading options, given what `ssh -G` printed (`None` when it did
/// not run to the end). `connecttimeout none` is ssh's own unset.
fn with_connect_timeout(printed: Option<Vec<u8>>) -> Vec<String> {
    let set = printed.is_some_and(|printed| {
        ssh_setting(&String::from_utf8_lossy(&printed), "connecttimeout")
            .is_some_and(|value| !value.eq_ignore_ascii_case("none"))
    });
    let mut options: Vec<String> = ["-T", "-o", "BatchMode=yes"].map(str::to_owned).into();
    if !set {
        options.extend([
            "-o".to_owned(),
            format!("ConnectTimeout={}", DEFAULT_CONNECT_TIMEOUT.as_secs()),
        ]);
    }
    options
}

#[cfg(test)]
mod iroh_proxy_command_tests {
    use std::path::Path;

    use super::iroh_proxy_command_with_platform;

    #[test]
    fn windows_proxy_command_recognizes_exe_daemon_and_uses_windows_quoting() {
        let daemon_cmd = iroh_proxy_command_with_platform(
            Path::new(r"C:\Program Files\River Pilot\river-pilot-daemon.exe"),
            "endpoint-id",
            "dev-vm",
            Some(Path::new(
                r"C:\Users\Ada Lovelace\AppData\Local\river-pilot\run\daemon.sock",
            )),
            true,
        )
        .unwrap();
        assert_eq!(
            daemon_cmd,
            r#""C:\Program Files\River Pilot\river-pilot-daemon.exe" iroh-proxy --endpoint endpoint-id --host dev-vm --socket "C:\Users\Ada Lovelace\AppData\Local\river-pilot\run\daemon.sock""#
        );

        let app_cmd = iroh_proxy_command_with_platform(
            Path::new(r"C:\Program Files\River Pilot\river-pilot.exe"),
            "endpoint-id",
            "dev-vm",
            None,
            true,
        )
        .unwrap();
        assert_eq!(
            app_cmd,
            r#""C:\Program Files\River Pilot\river-pilot.exe" daemon iroh-proxy --endpoint endpoint-id --host dev-vm"#
        );

        // `%` is doubled so OpenSSH's percent_expand preserves it literally.
        let pct_cmd = iroh_proxy_command_with_platform(
            Path::new(r"C:\Users\100%dev\river-pilot-daemon.EXE"),
            "ep",
            "h",
            None,
            true,
        )
        .unwrap();
        assert_eq!(
            pct_cmd,
            r"C:\Users\100%%dev\river-pilot-daemon.EXE iroh-proxy --endpoint ep --host h"
        );
        // Multi-byte UTF-8 executable names must never panic on ASCII suffix/prefix checks.
        let utf8_cmd = iroh_proxy_command_with_platform(
            Path::new(r"C:\apps\日本語ab.exe"),
            "ep",
            "h",
            None,
            true,
        )
        .unwrap();
        assert_eq!(
            utf8_cmd,
            r"C:\apps\日本語ab.exe daemon iroh-proxy --endpoint ep --host h"
        );
        let utf8_no_ext =
            iroh_proxy_command_with_platform(Path::new(r"C:\apps\日本語ab"), "ep", "h", None, true)
                .unwrap();
        assert_eq!(
            utf8_no_ext,
            r"C:\apps\日本語ab daemon iroh-proxy --endpoint ep --host h"
        );
    }

    #[test]
    fn unix_proxy_command_preserves_posix_single_quoting() {
        let cmd = iroh_proxy_command_with_platform(
            Path::new("/opt/my apps/river-pilot-daemon"),
            "ep",
            "dev-vm",
            Some(Path::new("/tmp/my sock/daemon.sock")),
            false,
        )
        .unwrap();
        assert_eq!(
            cmd,
            "'/opt/my apps/river-pilot-daemon' iroh-proxy --endpoint 'ep' --host 'dev-vm' --socket '/tmp/my sock/daemon.sock'"
        );
    }
}
