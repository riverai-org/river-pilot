//! Direct loopback client for the host's ADB server (`127.0.0.1:5037`).
//!
//! Used by the authenticated on-device accessibility helper (`super::a11y`) to push its `.dex`,
//! hold a `shell,v2,raw:` lifecycle stream open with `stdin` secret delivery, and tunnel directly
//! to `localabstract:<socket>` inside a local Android Emulator without spawning per-call `adb`
//! subprocesses or allocating `adb forward` host TCP ports.
//!
//! Strictly refuses non-loopback ADB server addresses and non-emulator device serials
//! (`!super::is_local_emulator_serial`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use river_pilot_harness::environment::Grouped;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::{DISCOVERY_CMD_TIMEOUT, Sdk, is_local_emulator_serial, run_command};
use crate::simulator::{Cancel, Error, Result};

/// Connect and handshake timeout on the loopback ADB server (`127.0.0.1:5037`).
pub(crate) const ADB_SOCKET_TIMEOUT: Duration = Duration::from_secs(5);

const DEFAULT_ADB_PORT: u16 = 5037;
const CANCEL_POLL: Duration = Duration::from_millis(25);
const SYNC_DATA_MAX: usize = 64 * 1024;
const MAX_FAIL_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_SHELL_PACKET_BYTES: usize = 1024 * 1024;
const READY_DIAGNOSTIC_CAP: usize = 8 * 1024;

const SHELL_ID_STDIN: u8 = 0;
const SHELL_ID_STDOUT: u8 = 1;
const SHELL_ID_STDERR: u8 = 2;
const SHELL_ID_EXIT: u8 = 3;
const SHELL_ID_CLOSE_STDIN: u8 = 4;

/// Resolves the loopback ADB server endpoint, honoring `ADB_SERVER_SOCKET` (`tcp:<loopback>:<port>`)
/// and `ANDROID_ADB_SERVER_PORT`. Any non-loopback target is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdbEndpoint {
    pub addr: SocketAddr,
    /// `true` when `ADB_SERVER_SOCKET` explicitly set the address; cold `adb start-server` is
    /// skipped so a custom socket is never masked by starting the default server.
    pub explicit_socket: bool,
}

impl AdbEndpoint {
    pub(crate) fn from_env() -> Result<Self> {
        Self::from_vars(
            std::env::var("ADB_SERVER_SOCKET").ok().as_deref(),
            std::env::var("ANDROID_ADB_SERVER_PORT").ok().as_deref(),
        )
    }

    pub(crate) fn from_vars(
        server_socket: Option<&str>,
        server_port: Option<&str>,
    ) -> Result<Self> {
        if let Some(raw) = server_socket.map(str::trim).filter(|s| !s.is_empty()) {
            let addr = parse_loopback_adb_socket(raw)?;
            return Ok(Self {
                addr,
                explicit_socket: true,
            });
        }
        if let Some(raw_port) = server_port.map(str::trim).filter(|s| !s.is_empty()) {
            let port: u16 = raw_port.parse().ok().filter(|&p| p > 0).ok_or_else(|| {
                Error::Input(format!(
                    "invalid ANDROID_ADB_SERVER_PORT {raw_port:?}; expected 1..=65535"
                ))
            })?;
            return Ok(Self {
                addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                explicit_socket: false,
            });
        }
        Ok(Self {
            addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_ADB_PORT),
            explicit_socket: false,
        })
    }
}

fn parse_loopback_adb_socket(raw: &str) -> Result<SocketAddr> {
    let rest = raw.strip_prefix("tcp:").ok_or_else(|| {
        Error::Input(format!(
            "unsupported ADB_SERVER_SOCKET {raw:?}; expected tcp:127.0.0.1:<port>"
        ))
    })?;
    if let Ok(port) = rest.parse::<u16>()
        && port > 0
    {
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }
    if let Ok(sock) = rest.parse::<SocketAddr>() {
        if !sock.ip().is_loopback() {
            return Err(Error::Input(format!(
                "refusing non-loopback ADB_SERVER_SOCKET {raw:?}"
            )));
        }
        if sock.port() == 0 {
            return Err(Error::Input(format!(
                "invalid port 0 in ADB_SERVER_SOCKET {raw:?}"
            )));
        }
        return Ok(sock);
    }
    if let Some((host, port_str)) = rest.rsplit_once(':')
        && host.eq_ignore_ascii_case("localhost")
    {
        let port: u16 = port_str.parse().ok().filter(|&p| p > 0).ok_or_else(|| {
            Error::Input(format!(
                "invalid port in ADB_SERVER_SOCKET {raw:?}; expected 1..=65535"
            ))
        })?;
        return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    }
    Err(Error::Input(format!(
        "refusing non-loopback or malformed ADB_SERVER_SOCKET {raw:?}"
    )))
}

fn ensure_emulator_serial(serial: &str) -> Result<()> {
    if !is_local_emulator_serial(serial) {
        return Err(Error::Device(format!(
            "refusing non-emulator adb serial {serial:?}"
        )));
    }
    Ok(())
}

async fn wait_canceled(cancel: &Cancel) {
    loop {
        if cancel.check().is_err() {
            return;
        }
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

pub(crate) async fn with_deadline<T>(
    cancel: &Cancel,
    timeout: Duration,
    label: &str,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    cancel.check()?;
    tokio::select! {
        biased;
        () = wait_canceled(cancel) => Err(Error::Canceled),
        timed = tokio::time::timeout(timeout, fut) => match timed {
            Ok(result) => result,
            Err(_) => Err(Error::Framework(format!(
                "{label} timed out after {}ms",
                timeout.as_millis()
            ))),
        },
    }
}

/// Loopback ADB client bound to a verified endpoint and optional SDK `adb` binary (for one-time
/// cold `adb start-server` bootstrap when `127.0.0.1:5037` is not yet listening).
#[derive(Debug, Clone)]
pub(crate) struct AdbClient {
    endpoint: AdbEndpoint,
    sdk: Option<Sdk>,
}

impl AdbClient {
    pub(crate) fn new(endpoint: AdbEndpoint, sdk: Option<Sdk>) -> Self {
        Self { endpoint, sdk }
    }

    pub(crate) fn from_env(sdk: Option<Sdk>) -> Result<Self> {
        Ok(Self::new(AdbEndpoint::from_env()?, sdk))
    }

    async fn connect_server(&self, cancel: &Cancel) -> Result<TcpStream> {
        if !self.endpoint.addr.ip().is_loopback() {
            return Err(Error::Input(format!(
                "refusing non-loopback ADB server address {}",
                self.endpoint.addr
            )));
        }
        match self.dial_once(cancel).await {
            Ok(stream) => Ok(stream),
            Err(Error::Canceled) => Err(Error::Canceled),
            Err(first_err) => {
                let Some(sdk) = self.sdk.clone().filter(|_| !self.endpoint.explicit_socket) else {
                    return Err(first_err);
                };
                let start_cancel = cancel.clone();
                let port = self.endpoint.addr.port();
                let started = tokio::task::spawn_blocking(move || {
                    let mut command = Grouped::new(&sdk.adb);
                    if port != DEFAULT_ADB_PORT {
                        command.args(["-P", &port.to_string()]);
                    }
                    command.arg("start-server");
                    run_command(
                        command,
                        &start_cancel,
                        DISCOVERY_CMD_TIMEOUT,
                        "adb start-server",
                    )
                })
                .await
                .map_err(|err| Error::Framework(format!("joining adb start-server task: {err}")))?;
                started?;
                self.dial_once(cancel).await
            }
        }
    }

    async fn dial_once(&self, cancel: &Cancel) -> Result<TcpStream> {
        let addr = self.endpoint.addr;
        with_deadline(
            cancel,
            ADB_SOCKET_TIMEOUT,
            "connecting to ADB server",
            async move {
                let stream = TcpStream::connect(addr).await.map_err(|err| {
                    Error::Device(format!("connecting to local ADB server at {addr}: {err}"))
                })?;
                let _ = stream.set_nodelay(true);
                Ok(stream)
            },
        )
        .await
    }

    async fn open_transport(&self, serial: &str, cancel: &Cancel) -> Result<TcpStream> {
        ensure_emulator_serial(serial)?;
        let mut stream = self.connect_server(cancel).await?;
        let req = format!("host:transport:{serial}");
        send_adb_request(&mut stream, &req, cancel).await?;
        Ok(stream)
    }

    /// Queries the byte size of `remote_path` on `serial` via ADB `sync:` `STAT`. Returns
    /// `Ok(None)` when the file does not exist (`mode == 0`).
    pub(crate) async fn stat_size(
        &self,
        serial: &str,
        remote_path: &str,
        cancel: &Cancel,
    ) -> Result<Option<u32>> {
        validate_remote_path(remote_path)?;
        let mut stream = self.open_transport(serial, cancel).await?;
        send_adb_request(&mut stream, "sync:", cancel).await?;
        let path_bytes = remote_path.as_bytes();
        let path_len = u32::try_from(path_bytes.len())
            .map_err(|_| Error::Input("remote path is too long for ADB sync".into()))?;
        with_deadline(cancel, ADB_SOCKET_TIMEOUT, "ADB sync STAT", async {
            stream
                .write_all(b"STAT")
                .await
                .map_err(|e| Error::Device(format!("writing ADB STAT header: {e}")))?;
            stream
                .write_all(&path_len.to_le_bytes())
                .await
                .map_err(|e| Error::Device(format!("writing ADB STAT length: {e}")))?;
            stream
                .write_all(path_bytes)
                .await
                .map_err(|e| Error::Device(format!("writing ADB STAT path: {e}")))?;
            stream
                .flush()
                .await
                .map_err(|e| Error::Device(format!("flushing ADB STAT: {e}")))?;
            let mut reply = [0u8; 16];
            stream
                .read_exact(&mut reply)
                .await
                .map_err(|e| Error::Device(format!("reading ADB STAT reply: {e}")))?;
            if &reply[0..4] != b"STAT" {
                return Err(Error::Framework(format!(
                    "unexpected ADB STAT reply tag {:?}",
                    &reply[0..4]
                )));
            }
            let mode = u32::from_le_bytes([reply[4], reply[5], reply[6], reply[7]]);
            let size = u32::from_le_bytes([reply[8], reply[9], reply[10], reply[11]]);
            let _ = stream.write_all(b"QUIT\0\0\0\0").await;
            Ok((mode != 0).then_some(size))
        })
        .await
    }

    /// Pushes `data` directly from memory to `remote_path` on `serial` via ADB `sync:` `SEND`.
    pub(crate) async fn push_bytes(
        &self,
        serial: &str,
        remote_path: &str,
        mode: u32,
        data: &[u8],
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<()> {
        validate_remote_path(remote_path)?;
        let mut stream = self.open_transport(serial, cancel).await?;
        send_adb_request(&mut stream, "sync:", cancel).await?;
        let full_mode = 0o100000 | (mode & 0o777);
        let spec = format!("{remote_path},{full_mode}");
        let spec_bytes = spec.as_bytes();
        let spec_len = u32::try_from(spec_bytes.len())
            .map_err(|_| Error::Input("ADB sync destination spec is too long".into()))?;
        with_deadline(cancel, timeout, "ADB sync SEND", async {
            stream
                .write_all(b"SEND")
                .await
                .map_err(|e| Error::Device(format!("writing ADB SEND header: {e}")))?;
            stream
                .write_all(&spec_len.to_le_bytes())
                .await
                .map_err(|e| Error::Device(format!("writing ADB SEND spec length: {e}")))?;
            stream
                .write_all(spec_bytes)
                .await
                .map_err(|e| Error::Device(format!("writing ADB SEND spec: {e}")))?;
            for chunk in data.chunks(SYNC_DATA_MAX) {
                let len = chunk.len() as u32;
                stream
                    .write_all(b"DATA")
                    .await
                    .map_err(|e| Error::Device(format!("writing ADB DATA header: {e}")))?;
                stream
                    .write_all(&len.to_le_bytes())
                    .await
                    .map_err(|e| Error::Device(format!("writing ADB DATA length: {e}")))?;
                stream
                    .write_all(chunk)
                    .await
                    .map_err(|e| Error::Device(format!("writing ADB DATA chunk: {e}")))?;
            }
            stream
                .write_all(b"DONE")
                .await
                .map_err(|e| Error::Device(format!("writing ADB DONE header: {e}")))?;
            stream
                .write_all(&0u32.to_le_bytes())
                .await
                .map_err(|e| Error::Device(format!("writing ADB DONE mtime: {e}")))?;
            stream
                .flush()
                .await
                .map_err(|e| Error::Device(format!("flushing ADB SEND: {e}")))?;

            let mut status = [0u8; 8];
            stream
                .read_exact(&mut status)
                .await
                .map_err(|e| Error::Device(format!("reading ADB SEND status: {e}")))?;
            let msg_len = u32::from_le_bytes([status[4], status[5], status[6], status[7]]) as usize;
            match &status[0..4] {
                b"OKAY" => {
                    let _ = stream.write_all(b"QUIT\0\0\0\0").await;
                    Ok(())
                }
                b"FAIL" => {
                    let capped = msg_len.min(MAX_FAIL_MESSAGE_BYTES);
                    let mut buf = vec![0u8; capped];
                    let _ = stream.read_exact(&mut buf).await;
                    let detail = String::from_utf8_lossy(&buf);
                    Err(Error::Device(format!(
                        "ADB sync push to {remote_path} failed: {}",
                        detail.trim()
                    )))
                }
                other => Err(Error::Framework(format!(
                    "unexpected ADB sync status {:?}",
                    String::from_utf8_lossy(other)
                ))),
            }
        })
        .await
    }

    /// Opens a `shell,v2,raw:<command>` stream on `serial`. Dropping the returned [`ShellStream`]
    /// closes the underlying TCP socket so `adbd` terminates the remote process.
    pub(crate) async fn open_shell_v2(
        &self,
        serial: &str,
        command: &str,
        cancel: &Cancel,
    ) -> Result<ShellStream> {
        if command.is_empty() || command.contains('\0') {
            return Err(Error::Input("invalid ADB shell command".into()));
        }
        let mut stream = self.open_transport(serial, cancel).await?;
        let service = format!("shell,v2,raw:{command}");
        send_adb_request(&mut stream, &service, cancel).await?;
        Ok(ShellStream { stream })
    }

    /// Executes a bounded `shell,v2,raw:` command with closed `stdin` and returns
    /// `(exit_code, stdout, stderr)`.
    pub(crate) async fn exec_shell(
        &self,
        serial: &str,
        command: &str,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<(u8, String, String)> {
        let deadline = Instant::now() + timeout;
        let mut shell = self.open_shell_v2(serial, command, cancel).await?;
        shell.close_stdin(cancel).await?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_code = 0u8;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::Framework(format!(
                    "ADB shell command timed out after {}ms",
                    timeout.as_millis()
                )));
            }
            match shell.read_packet(remaining, cancel).await? {
                Some(ShellPacket::Stdout(bytes)) => {
                    append_bounded(&mut stdout, &bytes, MAX_SHELL_PACKET_BYTES);
                }
                Some(ShellPacket::Stderr(bytes)) => {
                    append_bounded(&mut stderr, &bytes, MAX_SHELL_PACKET_BYTES);
                }
                Some(ShellPacket::Exit(code)) => {
                    exit_code = code;
                    break;
                }
                None => break,
            }
        }
        Ok((
            exit_code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ))
    }

    /// Opens a direct tunnel to `localabstract:<socket_name>` on `serial` through `adbd`, with no
    /// host `adb forward` port created.
    pub(crate) async fn connect_abstract(
        &self,
        serial: &str,
        socket_name: &str,
        cancel: &Cancel,
    ) -> Result<TcpStream> {
        if socket_name.is_empty()
            || socket_name.contains(['\0', '/', ':'])
            || socket_name.chars().any(char::is_whitespace)
        {
            return Err(Error::Input(format!(
                "invalid Android abstract socket name {socket_name:?}"
            )));
        }
        let mut stream = self.open_transport(serial, cancel).await?;
        let service = format!("localabstract:{socket_name}");
        send_adb_request(&mut stream, &service, cancel).await?;
        Ok(stream)
    }
}

fn validate_remote_path(remote_path: &str) -> Result<()> {
    if !remote_path.starts_with("/data/local/tmp/")
        || remote_path.contains('\0')
        || remote_path.contains("..")
    {
        return Err(Error::Input(format!(
            "refusing unexpected Android remote path {remote_path:?}"
        )));
    }
    Ok(())
}

async fn send_adb_request(stream: &mut TcpStream, service: &str, cancel: &Cancel) -> Result<()> {
    let len = u16::try_from(service.len())
        .map_err(|_| Error::Input("ADB request exceeds 65535 bytes".into()))?;
    let framed = format!("{len:04x}{service}");
    with_deadline(cancel, ADB_SOCKET_TIMEOUT, "ADB request", async {
        stream
            .write_all(framed.as_bytes())
            .await
            .map_err(|e| Error::Device(format!("writing ADB request: {e}")))?;
        stream
            .flush()
            .await
            .map_err(|e| Error::Device(format!("flushing ADB request: {e}")))?;
        let mut status = [0u8; 4];
        stream
            .read_exact(&mut status)
            .await
            .map_err(|e| Error::Device(format!("reading ADB status: {e}")))?;
        match &status {
            b"OKAY" => Ok(()),
            b"FAIL" => {
                let mut len_hex = [0u8; 4];
                stream
                    .read_exact(&mut len_hex)
                    .await
                    .map_err(|e| Error::Device(format!("reading ADB failure length: {e}")))?;
                let hex_str = std::str::from_utf8(&len_hex)
                    .map_err(|_| Error::Framework("invalid hex in ADB FAIL length".into()))?;
                let fail_len = usize::from_str_radix(hex_str, 16)
                    .map_err(|_| Error::Framework("invalid hex in ADB FAIL length".into()))?
                    .min(MAX_FAIL_MESSAGE_BYTES);
                let mut msg = vec![0u8; fail_len];
                stream
                    .read_exact(&mut msg)
                    .await
                    .map_err(|e| Error::Device(format!("reading ADB failure detail: {e}")))?;
                Err(Error::Device(format!(
                    "ADB refused request: {}",
                    String::from_utf8_lossy(&msg).trim()
                )))
            }
            other => Err(Error::Framework(format!(
                "unexpected ADB response status {:?}",
                String::from_utf8_lossy(other)
            ))),
        }
    })
    .await
}

pub(crate) enum ShellPacket {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exit(u8),
}

/// Active `shell,v2,raw:` stream. Dropping this value closes the TCP stream to `adbd`, delivering
/// EOF to the remote process's `stdin` and tearing down the helper.
pub(crate) struct ShellStream {
    stream: TcpStream,
}

impl ShellStream {
    pub(crate) async fn write_stdin(&mut self, bytes: &[u8], cancel: &Cancel) -> Result<()> {
        let len = u32::try_from(bytes.len())
            .map_err(|_| Error::Input("stdin payload too large for shell,v2".into()))?;
        with_deadline(
            cancel,
            ADB_SOCKET_TIMEOUT,
            "writing ADB shell stdin",
            async {
                let mut header = [0u8; 5];
                header[0] = SHELL_ID_STDIN;
                header[1..5].copy_from_slice(&len.to_le_bytes());
                self.stream
                    .write_all(&header)
                    .await
                    .map_err(|e| Error::Device(format!("writing shell,v2 stdin header: {e}")))?;
                self.stream
                    .write_all(bytes)
                    .await
                    .map_err(|e| Error::Device(format!("writing shell,v2 stdin payload: {e}")))?;
                self.stream
                    .flush()
                    .await
                    .map_err(|e| Error::Device(format!("flushing shell,v2 stdin: {e}")))
            },
        )
        .await
    }

    pub(crate) async fn close_stdin(&mut self, cancel: &Cancel) -> Result<()> {
        with_deadline(
            cancel,
            ADB_SOCKET_TIMEOUT,
            "closing ADB shell stdin",
            async {
                let header = [SHELL_ID_CLOSE_STDIN, 0, 0, 0, 0];
                self.stream
                    .write_all(&header)
                    .await
                    .map_err(|e| Error::Device(format!("closing shell,v2 stdin: {e}")))?;
                self.stream
                    .flush()
                    .await
                    .map_err(|e| Error::Device(format!("flushing shell,v2 close_stdin: {e}")))
            },
        )
        .await
    }

    pub(crate) async fn read_packet(
        &mut self,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<Option<ShellPacket>> {
        with_deadline(cancel, timeout, "reading ADB shell,v2 packet", async {
            loop {
                let mut header = [0u8; 5];
                match self.stream.read_exact(&mut header).await {
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                        return Ok(None);
                    }
                    Err(err) => {
                        return Err(Error::Device(format!(
                            "reading shell,v2 packet header: {err}"
                        )));
                    }
                }
                let id = header[0];
                let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
                if len > MAX_SHELL_PACKET_BYTES {
                    return Err(Error::Framework(format!(
                        "ADB shell,v2 packet length {len} exceeds {MAX_SHELL_PACKET_BYTES}"
                    )));
                }
                let mut payload = vec![0u8; len];
                self.stream.read_exact(&mut payload).await.map_err(|err| {
                    Error::Device(format!("reading shell,v2 packet payload: {err}"))
                })?;
                match id {
                    SHELL_ID_STDOUT => return Ok(Some(ShellPacket::Stdout(payload))),
                    SHELL_ID_STDERR => return Ok(Some(ShellPacket::Stderr(payload))),
                    SHELL_ID_EXIT => {
                        let code = payload.first().copied().unwrap_or(0);
                        return Ok(Some(ShellPacket::Exit(code)));
                    }
                    _ => continue,
                }
            }
        })
        .await
    }

    /// Waits up to `timeout` for `expected_line` on `stdout`. If the remote process exits or
    /// closes before printing `expected_line`, returns `(exit_code, stdout, stderr)` as `Err`
    /// through [`ReadyWaitError`].
    pub(crate) async fn wait_for_ready_line(
        &mut self,
        expected_line: &str,
        timeout: Duration,
        cancel: &Cancel,
    ) -> std::result::Result<(), ReadyWaitError> {
        let deadline = Instant::now() + timeout;
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ReadyWaitError::Timeout {
                    stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
                    stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
                });
            }
            match self.read_packet(remaining, cancel).await {
                Ok(Some(ShellPacket::Stdout(chunk))) => {
                    append_bounded(&mut stdout_buf, &chunk, READY_DIAGNOSTIC_CAP);
                    let text = String::from_utf8_lossy(&stdout_buf);
                    if text.lines().any(|line| line.trim() == expected_line) {
                        return Ok(());
                    }
                }
                Ok(Some(ShellPacket::Stderr(chunk))) => {
                    append_bounded(&mut stderr_buf, &chunk, READY_DIAGNOSTIC_CAP);
                }
                Ok(Some(ShellPacket::Exit(code))) => {
                    return Err(ReadyWaitError::Exited {
                        code: Some(code),
                        stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
                        stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
                    });
                }
                Ok(None) => {
                    return Err(ReadyWaitError::Exited {
                        code: None,
                        stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
                        stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
                    });
                }
                Err(Error::Framework(_)) if Instant::now() >= deadline => {
                    return Err(ReadyWaitError::Timeout {
                        stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
                        stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
                    });
                }
                Err(other) => return Err(ReadyWaitError::Transport(other)),
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum ReadyWaitError {
    Exited {
        code: Option<u8>,
        stdout: String,
        stderr: String,
    },
    Timeout {
        stdout: String,
        stderr: String,
    },
    Transport(Error),
}

fn append_bounded(target: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    if target.len() >= cap {
        return;
    }
    let take = (cap - target.len()).min(chunk.len());
    target.extend_from_slice(&chunk[..take]);
}
