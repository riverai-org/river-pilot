//! One connection of a link from the client's side: the transport child,
//! its chunked reader, and its liveness.

use std::{
    collections::{HashMap, VecDeque},
    process::Stdio,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, ChildStderr, ChildStdin, ChildStdout},
};

/// Outbound `river-pilot/ssh/1` tunnel configuration for a [`Transport::Ssh`] link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrohProxy {
    /// Target daemon's Iroh `EndpointId`.
    pub endpoint: String,
    /// Pre-quoted OpenSSH `ProxyCommand` invoking `iroh-proxy`.
    pub command: String,
    /// When `true`, an Iroh failure before `ssh::READY` automatically falls
    /// back to direct SSH on the next reconnect attempt.
    pub fallback_ssh: bool,
}

/// How a client reaches its daemon. Each connection of a link is one
/// independent run of the transport, so each has its own TCP queue.
#[derive(Clone, Debug)]
pub enum Transport {
    /// `<program> -T <destination> <link>`, where `program` is `ssh` or
    /// `RIVER_PILOT_SSH`, `link` the remote command that bridges stdio to the
    /// daemon's socket (`river-pilot-daemon link`) and `attach` the one a daemon
    /// that predates the split serves. Both are built with `ssh::bridge`,
    /// so the remote prints `ssh::READY` once it runs them.
    Ssh {
        program: std::ffi::OsString,
        destination: String,
        link: String,
        attach: String,
        iroh_proxy: Option<IrohProxy>,
    },
    /// A program whose stdio is the connection; tests and isolated daemons.
    /// A trailing `attach` or `link` word of the last argument names the
    /// subcommand and is swapped for the one the connection needs.
    Command { argv: Vec<String> },
}

impl Transport {
    /// Returns the Iroh proxy configuration when this is an Iroh-enabled SSH
    /// transport.
    pub(crate) fn iroh_proxy(&self) -> Option<&IrohProxy> {
        match self {
            Transport::Ssh { iroh_proxy, .. } => iroh_proxy.as_ref(),
            Transport::Command { .. } => None,
        }
    }
    /// Whether a connection's hello deadline waits for `ssh::READY`. Over
    /// ssh it starts only once the remote runs the bridge: ssh's own setup
    /// (connect, key exchange, authentication, the login shell) can take
    /// many seconds on a slow link that works, and ssh bounds it itself
    /// (`ssh::options`). A command is a local program, a second daemon on
    /// this machine or a test (`config::Host::command`), with no setup of
    /// its own to wait out, so its deadline starts when it starts and a
    /// wedged daemon there is still given up on and dialed again.
    pub(crate) fn readies(&self) -> bool {
        matches!(self, Transport::Ssh { .. })
    }

    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "held: the link's transport runs as long as its connection, which kills it alone (`kill_on_drop`); an ssh is never signalled as a group (#405), and a group of its own is #448"
    )]
    async fn command(
        &self,
        legacy: bool,
        use_iroh: bool,
        strict_host_key: bool,
    ) -> Result<tokio::process::Command> {
        river_pilot_harness::environment::may_spawn();
        match self {
            Transport::Command { argv } => {
                let mut argv = argv.clone();
                if let Some(last) = argv.last_mut() {
                    let want = if legacy { "attach" } else { "link" };
                    for named in ["attach", "link"] {
                        if let Some(rest) = last
                            .strip_suffix(named)
                            .filter(|rest| rest.is_empty() || rest.ends_with(' '))
                        {
                            *last = format!("{rest}{want}");
                            break;
                        }
                    }
                }
                let (program, args) = argv.split_first().context("the link command is empty")?;
                let mut command = tokio::process::Command::new(program);
                command.args(args);
                Ok(command)
            }
            Transport::Ssh {
                program,
                destination,
                link,
                attach,
                iroh_proxy,
            } => {
                let remote = if legacy { attach } else { link };
                let mut command = tokio::process::Command::new(program);
                command.args(crate::ssh::options(program, &[], destination).await);
                // Nothing of this machine's goes with the link: no agent,
                // no X11, and none of the forwardings `~/.ssh/config` may
                // name for the host. The link's own pings decide when a
                // connection is dead; ssh's alive checks are only a
                // backstop. No connection sharing: each connection must be
                // its own TCP stream.
                command.args([
                    "-o",
                    "ForwardAgent=no",
                    "-o",
                    "ForwardX11=no",
                    "-o",
                    "ClearAllForwardings=yes",
                    "-o",
                    "ServerAliveInterval=15",
                    "-o",
                    "ServerAliveCountMax=4",
                    "-o",
                    "TCPKeepAlive=yes",
                    "-o",
                    "Compression=yes",
                    "-o",
                    "ControlMaster=no",
                    "-o",
                    "ControlPath=none",
                ]);
                if strict_host_key {
                    // Override any permissive ambient `StrictHostKeyChecking=no`
                    // or `accept-new` in `~/.ssh/config` so Iroh links and
                    // direct-SSH fallback after an Iroh security refusal never
                    // silently trust an unknown or changed host key.
                    command.args(["-o", "StrictHostKeyChecking=yes"]);
                }
                if use_iroh && let Some(proxy) = iroh_proxy {
                    // OpenSSH runs `ProxyCommand` through `$SHELL -c`: force
                    // POSIX `/bin/sh` so non-POSIX login shells (like `fish`)
                    // interpret `river_pilot_core::ssh::quote`'s single quotes cleanly.
                    command.env("SHELL", "/bin/sh");
                    // OpenSSH first-option-wins: passing ProxyCommand and
                    // ProxyJump=none before destination overrides any
                    // ProxyJump/ProxyCommand in ~/.ssh/config cleanly.
                    command.args([
                        "-o",
                        &format!("ProxyCommand={}", proxy.command),
                        "-o",
                        "ProxyJump=none",
                    ]);
                }
                command.arg("--").arg(destination).arg(remote);
                Ok(command)
            }
        }
    }

    /// Starts one connection's child with piped stdio; `legacy` dials a
    /// daemon that predates the split, `use_iroh` selects whether an attached
    /// [`IrohProxy`] is passed to `ssh`, and `strict_host_key` enforces
    /// `-o StrictHostKeyChecking=yes` ahead of `~/.ssh/config`.
    pub async fn spawn(
        &self,
        label: &str,
        legacy: bool,
        use_iroh: bool,
        strict_host_key: bool,
    ) -> Result<(Child, ChildStdin, ChildStdout, ChildStderr)> {
        let mut command = self.command(legacy, use_iroh, strict_host_key).await?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .with_context(|| format!("starting a connection to {label}"))?;
        let stdin = child.stdin.take().context("the connection has no stdin")?;
        let stdout = child
            .stdout
            .take()
            .context("the connection has no stdout")?;
        let stderr = child
            .stderr
            .take()
            .context("the connection has no stderr")?;
        Ok((child, stdin, stdout, stderr))
    }
}

/// Reads `stdout` in chunks until it ends: every chunk counts as heard,
/// even mid-line, and each complete line goes to `line`. Stops early when
/// either returns `false`.
pub async fn read_lines(
    mut stdout: ChildStdout,
    mut current: impl FnMut() -> bool,
    mut arriving: impl FnMut(bool),
    mut line: impl FnMut(&str) -> bool,
) -> Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = stdout.read(&mut chunk).await?;
        if read == 0 || !current() {
            return Ok(());
        }
        let start = buffer.len();
        buffer.extend_from_slice(&chunk[..read]);
        let mut consumed = 0;
        let mut from = start;
        while let Some(end) = buffer[from..].iter().position(|&b| b == b'\n') {
            let end = from + end;
            if !line(&String::from_utf8_lossy(&buffer[consumed..end])) {
                return Ok(());
            }
            consumed = end + 1;
            from = consumed;
        }
        buffer.drain(..consumed);
        arriving(!buffer.is_empty());
    }
}

/// Keeps the last 4 KB `stderr` printed, which names why ssh or the remote
/// command gave up, and records the first SSH host-key or authentication error
/// line in `auth_or_host_key` before the 4 KB cap can truncate it.
pub async fn keep_stderr(
    stderr: ChildStderr,
    label: String,
    kept: std::sync::Arc<parking_lot::Mutex<String>>,
    auth_or_host_key: std::sync::Arc<parking_lot::Mutex<Option<String>>>,
) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::warn!(host = %label, "ssh: {line}");
        if crate::ssh::is_ssh_auth_or_host_key_error(&line) {
            let is_host_key = crate::ssh::is_ssh_host_key_error(&line);
            let mut slot = auth_or_host_key.lock();
            if slot.is_none()
                || (is_host_key
                    && slot
                        .as_deref()
                        .is_some_and(|prev| !crate::ssh::is_ssh_host_key_error(prev)))
            {
                *slot = Some(line.clone());
            }
        }
        let mut kept = kept.lock();
        if !kept.is_empty() {
            kept.push('\n');
        }
        kept.push_str(&line);
        if kept.len() > 4096 {
            let cut = (kept.len() - 4096..kept.len())
                .find(|index| kept.is_char_boundary(*index))
                .unwrap_or(kept.len());
            kept.drain(..cut);
        }
    }
}

const RTT_SAMPLES: usize = 60;
/// Unanswered pings remembered at once; a connection silent this long is
/// replaced well before the oldest is forgotten.
const PINGS_KEPT: usize = 64;
/// The shown round trip is the smallest of this many recent ones, one a
/// second: the link's own latency without a moment a pong waited behind
/// data, and a link that slows shows it within these seconds.
const RTT_WINDOW: usize = 5;

/// What one connection's bytes say about whether it is alive.
#[derive(Default)]
pub struct Liveness {
    samples: VecDeque<u32>,
    answered: u64,
    pings: HashMap<u64, Instant>,
    /// When the first ping since the last pong or reply went out.
    silent_since: Option<Instant>,
    /// When the connection must have answered or be replaced.
    deadline: Option<Instant>,
    /// The silence limit of the last ping.
    limit: Duration,
    /// When the last bytes of a line still arriving came in: a pong waits
    /// behind that line, so its progress excuses the silence.
    arriving: Option<Instant>,
}

impl Liveness {
    pub fn ping(&mut self, seq: u64, limit: Duration) {
        let now = Instant::now();
        if self.pings.len() >= PINGS_KEPT
            && let Some(oldest) = self.pings.keys().min().copied()
        {
            self.pings.remove(&oldest);
        }
        self.pings.insert(seq, now);
        self.silent_since.get_or_insert(now);
        self.limit = limit;
        let deadline = now + limit;
        self.deadline = Some(self.deadline.map_or(deadline, |old| old.min(deadline)));
    }

    /// When ping `seq` went out, while it waits for its pong.
    pub fn sent_at(&self, seq: u64) -> Option<Instant> {
        self.pings.get(&seq).copied()
    }

    /// A pong or a reply came back: the connection carries round trips.
    pub fn replied(&mut self) {
        self.silent_since = None;
        self.deadline = None;
    }

    /// Bytes came in; `partial` while they end inside a line.
    pub fn arriving(&mut self, partial: bool) {
        self.arriving = partial.then(Instant::now);
    }

    /// Bytes of a line came in within the last ping's silence limit.
    pub fn receiving(&self) -> bool {
        self.arriving.is_some_and(|at| at.elapsed() < self.limit)
    }

    pub fn is_ping(&self, seq: u64) -> bool {
        self.pings.contains_key(&seq)
    }

    /// Records a pong; `true` when the shown round trip changed.
    pub fn pong(&mut self, seq: u64) -> bool {
        let Some(sent) = self.pings.remove(&seq) else {
            return false;
        };
        let before = self.shown();
        self.samples
            .push_back(u32::try_from(sent.elapsed().as_millis()).unwrap_or(u32::MAX));
        self.answered += 1;
        while self.samples.len() > RTT_SAMPLES {
            self.samples.pop_front();
        }
        before != self.shown()
    }

    /// How long the connection has gone unanswered past a ping's deadline,
    /// unless a line still arriving or an upload until `excused` explains it.
    pub fn silent_past_deadline(&self, excused: Instant) -> Option<Duration> {
        let deadline = self.deadline?;
        let since = self.silent_since?;
        let now = Instant::now();
        (now >= deadline && now >= excused && !self.receiving()).then(|| since.elapsed())
    }

    /// How long the oldest unanswered ping has waited.
    pub fn quiet_for(&self) -> Option<Duration> {
        self.silent_since.map(|since| since.elapsed())
    }

    pub fn shown(&self) -> Option<u32> {
        self.samples.iter().rev().take(RTT_WINDOW).min().copied()
    }

    pub fn samples(&self) -> Vec<u32> {
        self.samples.iter().copied().collect()
    }

    pub fn answered(&self) -> u64 {
        self.answered
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::Liveness;

    fn answer(live: &mut Liveness, seq: u64, millis: u64) {
        live.pings
            .insert(seq, Instant::now() - Duration::from_millis(millis));
        live.pong(seq);
    }

    /// What `program` is asked to run for each kind of connection.
    async fn ssh_arguments(program: &str) -> Vec<Vec<String>> {
        let transport = super::Transport::Ssh {
            program: program.into(),
            destination: "team@team-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: None,
        };
        let mut all = Vec::new();
        for legacy in [false, true] {
            let command = transport.command(legacy, true, false).await.unwrap();
            all.push(
                command
                    .as_std()
                    .get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
            );
        }
        all
    }

    #[tokio::test]
    async fn an_iroh_ssh_link_emits_proxy_command_and_proxy_jump_none_before_destination() {
        let proxy_cmd = crate::ssh::iroh_proxy_command_for(
            std::path::Path::new(
                "/Applications/River Pilot 100% Test.app/Contents/MacOS/river-pilot",
            ),
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "vm-box",
            Some(std::path::Path::new(
                "/tmp/river-pilot 50% test/daemon.sock",
            )),
        )
        .expect("valid proxy command");
        // `%` must be escaped to `%%` so OpenSSH's `percent_expand()` never expands tokens.
        // Unix quotes every argument with POSIX single quotes; Windows leaves non-empty
        // arguments without spaces/tabs/quotes unquoted and double-quotes the rest.
        let quote = |s: &str| {
            if cfg!(windows) {
                if s.is_empty() || s.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
                    format!("\"{s}\"")
                } else {
                    s.to_owned()
                }
            } else {
                format!("'{s}'")
            }
        };
        assert!(
            proxy_cmd.contains(&format!(
                "{} daemon iroh-proxy",
                quote("/Applications/River Pilot 100%% Test.app/Contents/MacOS/river-pilot")
            )),
            "{proxy_cmd}"
        );
        assert!(
            proxy_cmd.contains(&quote("/tmp/river-pilot 50%% test/daemon.sock")),
            "{proxy_cmd}"
        );
        // Daemon binaries (default or downstream flavors) emit direct `iroh-proxy`,
        // while desktop app binaries emit `daemon iroh-proxy`.
        let oss_daemon_cmd = crate::ssh::iroh_proxy_command_for(
            std::path::Path::new("/usr/local/bin/river-pilot-daemon"),
            "0123",
            "vm-box",
            None,
        )
        .expect("oss daemon");
        assert!(
            oss_daemon_cmd.starts_with(&format!(
                "{} iroh-proxy ",
                quote("/usr/local/bin/river-pilot-daemon")
            )),
            "{oss_daemon_cmd}"
        );
        let custom_daemon_cmd = crate::ssh::iroh_proxy_command_for(
            std::path::Path::new("/usr/local/bin/river-pilot-custom-daemon"),
            "0123",
            "vm-box",
            None,
        )
        .expect("custom daemon");
        assert!(
            custom_daemon_cmd.starts_with(&format!(
                "{} iroh-proxy ",
                quote("/usr/local/bin/river-pilot-custom-daemon")
            )),
            "{custom_daemon_cmd}"
        );
        let custom_desktop_cmd = crate::ssh::iroh_proxy_command_for(
            std::path::Path::new(
                "/Applications/River Pilot Custom.app/Contents/MacOS/river-pilot-custom",
            ),
            "0123",
            "vm-box",
            None,
        )
        .expect("custom desktop");
        assert!(
            custom_desktop_cmd.contains(&format!(
                "{} daemon iroh-proxy ",
                quote("/Applications/River Pilot Custom.app/Contents/MacOS/river-pilot-custom")
            )),
            "{custom_desktop_cmd}"
        );
        // Control characters / newlines must be rejected.
        assert!(
            crate::ssh::iroh_proxy_command_for(
                std::path::Path::new("/tmp/bad\npath"),
                "0123",
                "vm-box",
                None
            )
            .is_err()
        );
        assert!(
            crate::ssh::iroh_proxy_command_for(
                std::path::Path::new("/usr/bin/river-pilot-daemon"),
                "0123",
                "vm-box",
                Some(std::path::Path::new("/tmp/bad\r\nsock"))
            )
            .is_err()
        );

        let transport = super::Transport::Ssh {
            program: "/nonexistent/ssh".into(),
            destination: "vm-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: Some(super::IrohProxy {
                endpoint: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                command: proxy_cmd.clone(),
                fallback_ssh: true,
            }),
        };

        // With use_iroh = true, strict_host_key = true: SHELL=/bin/sh is forced,
        // and StrictHostKeyChecking=yes, ProxyCommand, and ProxyJump=none appear
        // before destination.
        let iroh_cmd = transport.command(false, true, true).await.unwrap();
        let has_posix_shell = iroh_cmd
            .as_std()
            .get_envs()
            .any(|(k, v)| k == "SHELL" && v == Some(std::ffi::OsStr::new("/bin/sh")));
        assert!(has_posix_shell, "iroh ssh must set SHELL=/bin/sh");
        let iroh_args: Vec<String> = iroh_cmd
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let dest_idx = iroh_args
            .iter()
            .position(|arg| arg == "vm-box")
            .expect("destination present");
        let strict_idx = iroh_args
            .windows(2)
            .position(|pair| pair[0] == "-o" && pair[1] == "StrictHostKeyChecking=yes")
            .expect("StrictHostKeyChecking=yes option present");
        let proxy_idx = iroh_args
            .windows(2)
            .position(|pair| pair[0] == "-o" && pair[1] == format!("ProxyCommand={proxy_cmd}"))
            .expect("ProxyCommand option present");
        let jump_idx = iroh_args
            .windows(2)
            .position(|pair| pair[0] == "-o" && pair[1] == "ProxyJump=none")
            .expect("ProxyJump=none option present");
        assert!(strict_idx < dest_idx, "{iroh_args:?}");
        assert!(proxy_idx < dest_idx, "{iroh_args:?}");
        assert!(jump_idx < dest_idx, "{iroh_args:?}");

        // With use_iroh = false, strict_host_key = true (fallback after Iroh
        // security refusal): omits ProxyCommand/ProxyJump=none while still
        // enforcing StrictHostKeyChecking=yes before destination.
        let strict_fallback_args: Vec<String> = transport
            .command(false, false, true)
            .await
            .unwrap()
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            !strict_fallback_args
                .iter()
                .any(|arg| arg.starts_with("ProxyCommand=") || arg == "ProxyJump=none"),
            "direct fallback must omit Iroh proxy options: {strict_fallback_args:?}"
        );
        assert!(
            strict_fallback_args
                .windows(2)
                .any(|pair| pair[0] == "-o" && pair[1] == "StrictHostKeyChecking=yes"),
            "post-refusal fallback must enforce StrictHostKeyChecking=yes: {strict_fallback_args:?}"
        );

        // With use_iroh = false, strict_host_key = false (transient direct SSH
        // fallback): neither ProxyCommand nor StrictHostKeyChecking override is passed.
        let direct_args: Vec<String> = transport
            .command(false, false, false)
            .await
            .unwrap()
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            !direct_args.iter().any(|arg| {
                arg.starts_with("ProxyCommand=")
                    || arg == "ProxyJump=none"
                    || arg == "StrictHostKeyChecking=yes"
            }),
            "direct fallback without security refusal must omit overrides: {direct_args:?}"
        );
    }

    #[tokio::test]
    async fn an_ssh_link_forwards_no_agent_x11_or_port_and_shares_no_connection() {
        // No ssh answers `ssh -G` here, so only River Pilot's own options are read.
        for args in ssh_arguments("/nonexistent/ssh").await {
            for option in [
                "BatchMode=yes",
                "ForwardAgent=no",
                "ForwardX11=no",
                "ClearAllForwardings=yes",
                "ControlMaster=no",
                "ControlPath=none",
            ] {
                assert!(
                    args.windows(2)
                        .any(|pair| pair[0] == "-o" && pair[1] == option),
                    "missing -o {option} in {args:?}"
                );
            }
            assert_eq!(args[args.len() - 3], "--", "{args:?}");
            assert_eq!(args[args.len() - 2], "team@team-box", "{args:?}");
        }
    }

    #[test]
    fn the_shown_round_trip_follows_a_link_that_slows_within_seconds() {
        let mut live = Liveness::default();
        for seq in 0..30 {
            answer(&mut live, seq, 1);
        }
        answer(&mut live, 30, 2_000);
        assert!(
            live.shown().unwrap() < 100,
            "one pong held behind data is not the link's latency"
        );
        for seq in 31..36 {
            answer(&mut live, seq, 2_000);
        }
        assert!(
            live.shown().unwrap() >= 1_500,
            "six slow round trips in a row are the link's latency: {:?}",
            live.shown()
        );
    }
}
