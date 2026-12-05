//! Async local IPC shared by `river-pilot-daemon` and the desktop app.
//!
//! - On Unix: wraps `tokio::net::{UnixListener, UnixStream}` with zero overhead
//!   and identical socket-path / peer-UID checks.
//! - On Windows: wraps `tokio::net::windows::named_pipe::{ServerOptions, ClientOptions,
//!   NamedPipeServer, NamedPipeClient}` with a protected current-user + SYSTEM DACL,
//!   `PIPE_REJECT_REMOTE_CLIENTS`, and `FILE_FLAG_FIRST_PIPE_INSTANCE`.

use std::{io, path::Path};

use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(unix)]
mod imp {
    use std::{
        io,
        path::Path,
        pin::Pin,
        task::{Context, Poll},
    };

    use tokio::{
        io::{AsyncRead, AsyncWrite, ReadBuf, ReadHalf, WriteHalf},
        net::{UnixListener, UnixStream},
    };

    pub struct AsyncLocalListener(UnixListener);

    impl AsyncLocalListener {
        pub fn bind(socket: &Path) -> io::Result<Self> {
            UnixListener::bind(socket).map(Self)
        }

        pub fn from_std(listener: std::os::unix::net::UnixListener) -> io::Result<Self> {
            UnixListener::from_std(listener).map(Self)
        }

        pub fn into_std(self) -> io::Result<std::os::unix::net::UnixListener> {
            self.0.into_std()
        }

        pub async fn accept(&mut self) -> io::Result<AsyncLocalStream> {
            let (stream, _) = self.0.accept().await?;
            Ok(AsyncLocalStream(stream))
        }
    }

    pub struct AsyncLocalStream(UnixStream);

    impl AsyncLocalStream {
        pub async fn connect(socket: &Path) -> io::Result<Self> {
            crate::dirs::connect_unix_async_raw(socket).await.map(Self)
        }

        pub fn into_split(self) -> (ReadHalf<Self>, WriteHalf<Self>) {
            tokio::io::split(self)
        }

        pub fn peer_uid_matches_self(&self) -> io::Result<bool> {
            let peer = self.0.peer_cred()?;
            let own = rustix::process::geteuid().as_raw();
            Ok(peer.uid() == own)
        }

        pub fn peer_pid(&self) -> Option<i32> {
            self.0.peer_cred().ok().and_then(|cred| cred.pid())
        }

        pub fn try_read(&self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.try_read(buf)
        }
    }

    impl AsyncRead for AsyncLocalStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for AsyncLocalStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::{
        io,
        os::windows::io::{AsRawHandle, IntoRawHandle, OwnedHandle},
        path::Path,
        pin::Pin,
        task::{Context, Poll},
        time::{Duration, Instant},
    };

    use river_pilot_installer::ipc::{
        UserOnlySecurity, create_overlapped_pipe_server_raw, pipe_name_for_path,
        refuse_reparse_point, verify_connected_pipe_server,
    };
    use tokio::{
        io::{AsyncRead, AsyncWrite, ReadBuf, ReadHalf, WriteHalf},
        net::windows::named_pipe::{
            ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
        },
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_BUSY},
        Storage::FileSystem::SECURITY_IDENTIFICATION,
        System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
    };

    const CONNECT_BUSY_WAIT: Duration = Duration::from_secs(5);

    fn create_server_instance(pipe_name: &str, first: bool) -> io::Result<NamedPipeServer> {
        let mut security = UserOnlySecurity::for_kernel_object()?;
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first).reject_remote_clients(true);
        // SAFETY: `security` holds a valid `SECURITY_ATTRIBUTES` with a protected
        // current-user + SYSTEM DACL for the duration of this synchronous Win32 call.
        unsafe { opts.create_with_security_attributes_raw(pipe_name, security.as_mut_ptr()) }
    }

    /// A Windows Named Pipe listener whose first `FILE_FLAG_FIRST_PIPE_INSTANCE`
    /// handle has been created synchronously but has **not** yet been registered
    /// with any Tokio IOCP reactor. Call [`Self::into_async`] inside the target
    /// runtime (`SessionRuntime`) so the first accepted client runs on that
    /// runtime's reactor rather than the main runtime's.
    pub struct UnboundLocalListener {
        pipe_name: String,
        first: OwnedHandle,
    }

    impl UnboundLocalListener {
        pub fn bind(socket: &Path) -> io::Result<Self> {
            refuse_reparse_point(socket)?;
            let pipe_name = pipe_name_for_path(socket);
            let first = create_overlapped_pipe_server_raw(&pipe_name, true)?;
            Ok(Self { pipe_name, first })
        }

        pub fn into_async(self) -> io::Result<AsyncLocalListener> {
            let raw = self.first.into_raw_handle();
            // SAFETY: `raw` is a fresh overlapped Named Pipe server handle created by
            // `create_overlapped_pipe_server_raw` and not yet associated with any IOCP.
            // `NamedPipeServer::from_raw_handle` takes ownership (and closes it on error).
            let waiting = unsafe { NamedPipeServer::from_raw_handle(raw) }?;
            Ok(AsyncLocalListener {
                pipe_name: self.pipe_name,
                waiting,
            })
        }
    }

    pub struct AsyncLocalListener {
        pipe_name: String,
        waiting: NamedPipeServer,
    }

    impl AsyncLocalListener {
        pub fn bind(socket: &Path) -> io::Result<Self> {
            UnboundLocalListener::bind(socket)?.into_async()
        }

        pub async fn accept(&mut self) -> io::Result<AsyncLocalStream> {
            loop {
                match self.waiting.connect().await {
                    Ok(()) => {
                        let next = create_server_instance(&self.pipe_name, false)?;
                        let connected = std::mem::replace(&mut self.waiting, next);
                        return Ok(AsyncLocalStream(Inner::Server(connected)));
                    }
                    Err(error)
                        if matches!(
                            error.raw_os_error().map(|c| c as u32),
                            Some(ERROR_NO_DATA | ERROR_BROKEN_PIPE)
                        ) =>
                    {
                        // A client connected and disconnected before `connect()` completed;
                        // replace this pipe instance and wait for the next client rather than
                        // failing the listener loop.
                        self.waiting = create_server_instance(&self.pipe_name, false)?;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }

    enum Inner {
        Server(NamedPipeServer),
        Client(NamedPipeClient),
    }

    pub struct AsyncLocalStream(Inner);

    impl AsyncLocalStream {
        pub async fn connect(socket: &Path) -> io::Result<Self> {
            refuse_reparse_point(socket)?;
            let pipe_name = pipe_name_for_path(socket);
            let deadline = Instant::now() + CONNECT_BUSY_WAIT;
            loop {
                match ClientOptions::new()
                    .security_qos_flags(SECURITY_IDENTIFICATION)
                    .open(&pipe_name)
                {
                    Ok(client) => {
                        // Authenticate the pipe object owner/DACL and the server process's
                        // user SID before returning so another local account cannot squat
                        // on the predictable global pipe name.
                        verify_connected_pipe_server(client.as_raw_handle(), &pipe_name)?;
                        return Ok(Self(Inner::Client(client)));
                    }
                    Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                        if Instant::now() >= deadline {
                            return Err(io::Error::new(
                                io::ErrorKind::TimedOut,
                                format!("timed out waiting for busy named pipe {pipe_name}"),
                            ));
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(error) => return Err(error),
                }
            }
        }

        pub fn into_split(self) -> (ReadHalf<Self>, WriteHalf<Self>) {
            tokio::io::split(self)
        }

        /// On Windows, the named pipe DACL (`UserOnlySecurity::for_kernel_object`)
        /// and `PIPE_REJECT_REMOTE_CLIENTS` enforce same-user local access at
        /// connection time in the kernel.
        pub fn peer_uid_matches_self(&self) -> io::Result<bool> {
            Ok(true)
        }

        pub fn peer_pid(&self) -> Option<i32> {
            let mut pid: u32 = 0;
            let ok = match &self.0 {
                // SAFETY: querying the client PID of an accepted server pipe handle.
                Inner::Server(server) => unsafe {
                    GetNamedPipeClientProcessId(server.as_raw_handle() as _, &raw mut pid)
                },
                // SAFETY: querying the server PID of a connected client pipe handle.
                Inner::Client(client) => unsafe {
                    GetNamedPipeServerProcessId(client.as_raw_handle() as _, &raw mut pid)
                },
            };
            (ok != 0 && pid > 0)
                .then(|| i32::try_from(pid).ok())
                .flatten()
        }

        pub fn try_read(&self, buf: &mut [u8]) -> io::Result<usize> {
            match &self.0 {
                Inner::Server(server) => server.try_read(buf),
                Inner::Client(client) => client.try_read(buf),
            }
        }
    }

    impl AsyncRead for AsyncLocalStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            match &mut self.0 {
                Inner::Server(server) => Pin::new(server).poll_read(cx, buf),
                Inner::Client(client) => Pin::new(client).poll_read(cx, buf),
            }
        }
    }

    impl AsyncWrite for AsyncLocalStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            match &mut self.0 {
                Inner::Server(server) => Pin::new(server).poll_write(cx, buf),
                Inner::Client(client) => Pin::new(client).poll_write(cx, buf),
            }
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match &mut self.0 {
                Inner::Server(server) => Pin::new(server).poll_flush(cx),
                Inner::Client(client) => Pin::new(client).poll_flush(cx),
            }
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            match &mut self.0 {
                Inner::Server(server) => Pin::new(server).poll_shutdown(cx),
                Inner::Client(client) => Pin::new(client).poll_shutdown(cx),
            }
        }
    }
}

#[cfg(windows)]
pub use imp::UnboundLocalListener;
pub use imp::{AsyncLocalListener, AsyncLocalStream};

/// Connects synchronously to the local daemon control endpoint.
pub fn connect_sync(socket: &Path) -> io::Result<river_pilot_installer::ipc::LocalStream> {
    #[cfg(unix)]
    {
        crate::dirs::connect_unix_raw(socket)
            .map(river_pilot_installer::ipc::LocalStream::from_unix)
    }
    #[cfg(windows)]
    {
        river_pilot_installer::ipc::LocalStream::connect(socket)
    }
}

/// Connects asynchronously to the local daemon control endpoint.
pub async fn connect_async(socket: &Path) -> io::Result<AsyncLocalStream> {
    AsyncLocalStream::connect(socket).await
}

/// Ensure `AsyncLocalStream` always satisfies `AsyncRead + AsyncWrite + Unpin + Send`.
fn _assert_traits() {
    fn check<T: AsyncRead + AsyncWrite + Unpin + Send>() {}
    check::<AsyncLocalStream>();
}

/// Length-prefixed stream framing (`[u32_be len][payload]`, with `len == 0`
/// marking an explicit half-close EOF) used on Windows between `iroh-proxy` and
/// `serve_iroh_proxy` over local Named Pipes, which lack a native `SHUT_WR`
/// half-close primitive. Both endpoints live in the same local binary.
#[cfg(any(windows, test))]
pub(crate) async fn write_framed_copy<R, W>(mut src: R, mut dst: W) -> io::Result<u64>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut buf = vec![0u8; 32 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = src.read(&mut buf).await?;
        if n == 0 {
            dst.write_all(&0u32.to_be_bytes()).await?;
            dst.flush().await?;
            return Ok(total);
        }
        let len = u32::try_from(n)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))?;
        dst.write_all(&len.to_be_bytes()).await?;
        dst.write_all(&buf[..n]).await?;
        dst.flush().await?;
        total += n as u64;
    }
}

/// Reads length-prefixed frames written by [`write_framed_copy`] until the
/// explicit zero-length half-close frame (or transport EOF) and copies payload
/// bytes into `dst`.
#[cfg(any(windows, test))]
pub(crate) async fn read_framed_copy<R, W>(mut src: R, mut dst: W) -> io::Result<u64>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    const MAX_FRAME: usize = 64 * 1024;
    let mut buf = Vec::new();
    let mut total: u64 = 0;
    loop {
        let mut header = [0u8; 4];
        match src.read_exact(&mut header).await {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(total),
            Err(err) => return Err(err),
        }
        let len = u32::from_be_bytes(header) as usize;
        if len == 0 {
            dst.flush().await?;
            return Ok(total);
        }
        if len > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("framed proxy chunk too large: {len}"),
            ));
        }
        buf.resize(len, 0);
        src.read_exact(&mut buf).await?;
        dst.write_all(&buf).await?;
        dst.flush().await?;
        total += len as u64;
    }
}

#[cfg(test)]
mod framed_proxy_tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::{read_framed_copy, write_framed_copy};

    #[tokio::test]
    async fn local_first_eof_propagates_half_close_while_remote_keeps_sending() {
        let (client_pipe, server_pipe) = tokio::io::duplex(4096);
        let (c_read, c_write) = tokio::io::split(client_pipe);
        let (s_read, s_write) = tokio::io::split(server_pipe);

        let (mut stdin_tx, stdin_rx) = tokio::io::duplex(1024);
        let (stdout_tx, mut stdout_rx) = tokio::io::duplex(1024);

        let server = tokio::spawn(async move {
            let mut from_client = Vec::new();
            let n = read_framed_copy(s_read, &mut from_client).await.unwrap();
            assert_eq!(n, 5);
            assert_eq!(from_client, b"hello");
            // Reply ONLY after observing local-first half-close EOF.
            let reply = std::io::Cursor::new(b"world".to_vec());
            let m = write_framed_copy(reply, s_write).await.unwrap();
            assert_eq!(m, 5);
        });

        let client = tokio::spawn(async move {
            let up = write_framed_copy(stdin_rx, c_write);
            let down = read_framed_copy(c_read, stdout_tx);
            let (u, d) = tokio::join!(up, down);
            u.unwrap();
            d.unwrap();
        });

        stdin_tx.write_all(b"hello").await.unwrap();
        drop(stdin_tx);

        let mut out = Vec::new();
        stdout_rx.read_to_end(&mut out).await.unwrap();
        assert_eq!(out, b"world");
        server.await.unwrap();
        client.await.unwrap();
    }

    #[tokio::test]
    async fn remote_error_cancels_idle_local_reader_via_try_join() {
        // Simulate remote QUIC failing with an error while local stdin remains
        // open and idle: `try_join!` cancels `unix_to_quic` and drops the pipe
        // so the local proxy sees closure immediately instead of hanging.
        struct FailingReader;
        impl tokio::io::AsyncRead for FailingReader {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
                _buf: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "quic reset",
                )))
            }
        }

        let (client_pipe, server_pipe) = tokio::io::duplex(4096);
        let (c_read, _c_write_held_open_idle) = tokio::io::split(client_pipe);
        let (s_read, s_write) = tokio::io::split(server_pipe);

        let server = tokio::spawn(async move {
            let unix_to_quic = read_framed_copy(s_read, tokio::io::sink());
            let quic_to_unix = write_framed_copy(FailingReader, s_write);
            let res = tokio::try_join!(unix_to_quic, quic_to_unix);
            assert!(res.is_err());
        });

        // Client reader observes EOF once server drops both pipe halves on error.
        let mut out = Vec::new();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            read_framed_copy(c_read, &mut out),
        )
        .await
        .expect("client must not hang after remote QUIC error")
        .unwrap();
        assert_eq!(n, 0);
        server.await.unwrap();
    }
}
