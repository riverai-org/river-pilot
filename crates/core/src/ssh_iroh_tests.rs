//! Unit tests for inbound `river-pilot/ssh/1` and `river-pilot/link/1`
//! (`crate::ssh_iroh`): stranger refusal without touching loopback TCP or the
//! daemon's socket, concurrent multi-stream forwarding with half-close,
//! unidirectional stream blocking, a link's control and data connections as
//! two streams of one connection, and immediate revocation of live
//! connections without socket leaks.

use std::{
    collections::{HashMap, HashSet},
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use river_pilot_net::{
    Close, CloseCode, Endpoint, EndpointAddr, Options, SecretKey,
    settings::{Connections, Listen, Lookup, Relays},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

use crate::ssh_iroh::{
    ALPN, AllowedHosts, LINK_ALPN, LINK_PROBE, LinkProtocol, NOT_A_LINK, SshLines, SshProtocol,
};

const WAIT: Duration = Duration::from_secs(15);

fn loopback_connections(port: u16) -> Connections {
    Connections {
        phones: false,
        relays: Relays::None,
        lookup: Some(Lookup::None),
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port,
        port_mapping: Some(false),
    }
}

fn direct_addr(endpoint: &Endpoint) -> EndpointAddr {
    EndpointAddr::new(endpoint.id())
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port())))
}

#[tokio::test(flavor = "multi_thread")]
async fn stranger_endpoint_is_refused_with_revoked_without_touching_loopback_tcp() -> Result<()> {
    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let tcp_port = tcp_listener.local_addr()?.port();
    let accepted_tcp = Arc::new(AtomicUsize::new(0));
    let accepted_counter = accepted_tcp.clone();
    let tcp_task = tokio::spawn(async move {
        while let Ok((_stream, _)) = tcp_listener.accept().await {
            accepted_counter.fetch_add(1, Ordering::SeqCst);
        }
    });

    let allowed = Arc::new(AllowedHosts::new(HashSet::new(), tcp_port));
    let lines = Arc::new(SshLines::default());
    let server = Endpoint::bind(
        Options::new(loopback_connections(0), SecretKey::generate())
            .protocol(SshProtocol::new(allowed, lines.clone())),
    )
    .await?;

    let stranger =
        Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;

    let conn = timeout(WAIT, stranger.connect(direct_addr(&server), ALPN)).await??;
    let err = timeout(WAIT, conn.closed()).await?;
    assert_eq!(
        CloseCode::of(&err),
        Some(CloseCode::REVOKED),
        "stranger must be refused with CloseCode::REVOKED, got {err:?}"
    );
    assert_eq!(
        accepted_tcp.load(Ordering::SeqCst),
        0,
        "stranger must never cause a TCP connection to loopback sshd"
    );
    assert_eq!(lines.live_count(&stranger.id()), 0);

    tcp_task.abort();
    stranger.shut(Close::restarting()).await;
    server.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn allowed_endpoint_forwards_concurrent_bidi_streams_with_half_close_and_blocks_uni()
-> Result<()> {
    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let tcp_port = tcp_listener.local_addr()?.port();
    // Echo server that reads until client FIN (half-close!), then writes
    // everything back plus a `|DONE` trailer before closing its write half.
    let tcp_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp_listener.accept().await {
            tokio::spawn(async move {
                let mut received = Vec::new();
                if stream.read_to_end(&mut received).await.is_ok() {
                    received.extend_from_slice(b"|DONE");
                    let _ = stream.write_all(&received).await;
                    let _ = stream.shutdown().await;
                }
            });
        }
    });

    let client =
        Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;

    let mut set = HashSet::new();
    set.insert(client.id());
    let allowed = Arc::new(AllowedHosts::new(set, tcp_port));
    let lines = Arc::new(SshLines::default());
    let server = Endpoint::bind(
        Options::new(loopback_connections(0), SecretKey::generate())
            .protocol(SshProtocol::new(allowed, lines.clone())),
    )
    .await?;

    let conn = timeout(WAIT, client.connect(direct_addr(&server), ALPN)).await??;

    // Open 4 concurrent bidirectional streams on ONE warm QUIC connection.
    let mut handles = Vec::new();
    for i in 0..4usize {
        let conn = conn.clone();
        handles.push(tokio::spawn(async move {
            let (mut send, mut recv) = conn.open_bi().await?;
            let payload = format!("stream-{i}-payload");
            send.write_all(payload.as_bytes()).await?;
            // Half-close QUIC send -> must propagate TCP FIN to echo server.
            send.finish()?;
            let reply = recv.read_to_end(1024).await?;
            anyhow::Ok((payload, reply))
        }));
    }
    for handle in handles {
        let (payload, reply) = timeout(WAIT, handle).await???;
        assert_eq!(reply, format!("{payload}|DONE").as_bytes());
    }

    // Unidirectional streams are disallowed (`after_welcome_uni_streams == 0`).
    assert!(
        timeout(Duration::from_millis(300), conn.open_uni())
            .await
            .is_err(),
        "unidirectional streams must be blocked on river-pilot/ssh/1"
    );

    tcp_task.abort();
    conn.close(0u32.into(), b"done");
    client.shut(Close::restarting()).await;
    server.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_allowed_endpoint_immediately_cuts_live_connection_and_frees_port() -> Result<()> {
    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let tcp_port = tcp_listener.local_addr()?.port();
    // Long-lived echo server keeping TCP streams open until closed.
    let tcp_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                while let Ok(n @ 1..) = stream.read(&mut buf).await {
                    if stream.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let client =
        Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;

    let mut set = HashSet::new();
    set.insert(client.id());
    let allowed = Arc::new(AllowedHosts::new(set, tcp_port));
    let lines = Arc::new(SshLines::default());
    // Reserve a dedicated port below every OS's ephemeral range (Linux 32768,
    // macOS 49152) with a cross-process file lock so parallel tests binding
    // port 0 cannot steal `server_port` between `server.shut()` and the bind
    // probe below.
    let server_port = crate::phones_live_tests::free_port_below_ephemeral()?;
    let server = Endpoint::bind(
        Options::new(loopback_connections(server_port), SecretKey::generate())
            .protocol(SshProtocol::new(allowed.clone(), lines.clone())),
    )
    .await?;
    assert_eq!(server.port(), server_port);

    let conn = timeout(WAIT, client.connect(direct_addr(&server), ALPN)).await??;
    let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
    send.write_all(b"ping").await?;
    let mut got = [0u8; 4];
    timeout(WAIT, recv.read_exact(&mut got)).await??;
    assert_eq!(&got, b"ping");
    assert_eq!(lines.live_count(&client.id()), 1);

    // Revoke: remove from allowlist AND close live connections.
    allowed.remove(&client.id());
    lines.revoke(
        &client.id(),
        &Close::new(CloseCode::REVOKED, "computer disallowed"),
    );

    let err = timeout(WAIT, conn.closed()).await?;
    assert_eq!(
        CloseCode::of(&err),
        Some(CloseCode::REVOKED),
        "live connection must close immediately with REVOKED, got {err:?}"
    );
    // The active stream also terminates immediately.
    let mut extra = [0u8; 4];
    assert!(timeout(WAIT, recv.read(&mut extra)).await?.is_err());

    // Subsequent dial from the revoked peer is immediately refused too.
    let second = timeout(WAIT, client.connect(direct_addr(&server), ALPN)).await??;
    let second_err = timeout(WAIT, second.closed()).await?;
    assert_eq!(CloseCode::of(&second_err), Some(CloseCode::REVOKED));

    drop((send, recv, conn, second));
    tcp_task.abort();
    client.shut(Close::restarting()).await;
    server.shut(Close::restarting()).await;

    // Server UDP port must be free after `shut` (no leaked `Connection` or
    // detached stream forwarder). Because `server_port` is reserved below every
    // OS's ephemeral range, `AddrInUse` here means our own process still holds
    // the socket; retry briefly to tolerate iroh's asynchronous `actor_task`
    // unwind when its 100 ms internal close timeout fires under load, while
    // still failing on any real socket leak.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let rebound = loop {
        match std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, server_port)) {
            Ok(sock) => break Ok(sock),
            Err(err)
                if err.kind() == std::io::ErrorKind::AddrInUse
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(err) => break Err(err),
        }
    };
    assert!(
        rebound.is_ok(),
        "server port {server_port} leaked after shut: {rebound:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn banner_is_delivered_when_local_sshd_closes_with_rst_after_writing() -> Result<()> {
    // Regression for macOS/BSD TCP RST after banner: when a local TCP peer
    // writes an SSH-2.0 banner and immediately drops/resets the socket while
    // client probe bytes remain unread (`ECONNRESET`), `forward_to_sshd` must
    // finish the QUIC stream rather than calling `reset()` so the banner is
    // still delivered intact.
    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let tcp_port = tcp_listener.local_addr()?.port();
    let rst_sent = Arc::new(tokio::sync::Notify::new());
    let rst_sent_server = rst_sent.clone();
    let tcp_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp_listener.accept().await {
            let rst_sent = rst_sent_server.clone();
            tokio::spawn(async move {
                let _ = stream
                    .write_all(b"SSH-2.0-OpenSSH_9.6p1 RST-test\r\n")
                    .await;
                let _ = stream.flush().await;
                // Wait briefly so `forward_to_sshd` forwards the banner to QUIC
                // and the client's probe bytes arrive unread in our recv queue,
                // then close with SO_LINGER(0) to force TCP RST deterministically
                // on both Linux and macOS.
                tokio::time::sleep(Duration::from_millis(20)).await;
                #[expect(
                    deprecated,
                    reason = "test forces deterministic TCP RST via SO_LINGER(0) on drop"
                )]
                let _ = stream.set_linger(Some(Duration::ZERO));
                drop(stream);
                rst_sent.notify_one();
            });
        }
    });

    let client =
        Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
    let mut set = HashSet::new();
    set.insert(client.id());
    let allowed = Arc::new(AllowedHosts::new(set, tcp_port));
    let server = Endpoint::bind(
        Options::new(loopback_connections(0), SecretKey::generate())
            .protocol(SshProtocol::new(allowed, Arc::default())),
    )
    .await?;

    let conn = timeout(WAIT, client.connect(direct_addr(&server), ALPN)).await??;
    let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
    send.write_all(b"SSH-2.0-River_Pilot_Probe\r\n").await?;
    // Wait until the TCP RST has been sent before draining `recv`, then read
    // all the way to clean QUIC EOF (`Ok(None)`) so a regressing `reset(0)`
    // deterministically surfaces as `ReadError::Reset(0)`.
    timeout(WAIT, rst_sent.notified()).await?;
    let mut got = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        match timeout(WAIT, recv.read(&mut buf)).await? {
            Ok(Some(n)) => got.extend_from_slice(&buf[..n]),
            Ok(None) => break,
            Err(error) => return Err(error.into()),
        }
    }
    assert_eq!(got, b"SSH-2.0-OpenSSH_9.6p1 RST-test\r\n");

    drop((send, recv, conn));
    tcp_task.abort();
    client.shut(Close::restarting()).await;
    server.shut(Close::restarting()).await;
    Ok(())
}

/// `river-pilot/link/1`, whose daemon here is a Unix socket stand-in.
#[cfg(unix)]
pub(crate) mod link {
    use super::*;

    /// A stand-in for a daemon's control socket that serves link connections:
    /// each connection's first line is recorded, a hello is answered with the
    /// daemon's hello for the same role, and pings with pongs.
    pub(crate) struct FakeDaemon {
        pub(crate) socket: std::path::PathBuf,
        /// Connections the socket accepted.
        accepted: tokio::sync::watch::Receiver<usize>,
        /// Connections that ended: this end saw the other close or break.
        closed: tokio::sync::watch::Receiver<usize>,
        /// The first line of each connection that sent one.
        pub(crate) first_lines: Arc<parking_lot::Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    impl Drop for FakeDaemon {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl FakeDaemon {
        /// Connections the socket has accepted so far.
        pub(crate) fn accepted(&self) -> usize {
            *self.accepted.borrow()
        }

        /// Waits until the socket has accepted `count` connections.
        pub(crate) async fn accepted_reaches(&self, count: usize) -> Result<()> {
            timeout(WAIT, self.accepted.clone().wait_for(|n| *n >= count)).await??;
            Ok(())
        }

        /// Waits until `count` connections have ended.
        pub(crate) async fn closed_reaches(&self, count: usize) -> Result<()> {
            timeout(WAIT, self.closed.clone().wait_for(|n| *n >= count)).await??;
            Ok(())
        }

        /// Connections that have ended so far.
        pub(crate) fn closed(&self) -> usize {
            *self.closed.borrow()
        }
    }

    pub(crate) fn fake_daemon() -> Result<FakeDaemon> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("d.sock");
        let listener = tokio::net::UnixListener::bind(&socket)?;
        let (accepting, accepted) = tokio::sync::watch::channel(0usize);
        let (closing, closed) = tokio::sync::watch::channel(0usize);
        let closing = Arc::new(closing);
        let first_lines = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let lines = first_lines.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                accepting.send_modify(|n| *n += 1);
                let lines = lines.clone();
                let closing = closing.clone();
                tokio::spawn(async move {
                    serve_fake_link(stream, lines).await;
                    closing.send_modify(|n| *n += 1);
                });
            }
        });
        Ok(FakeDaemon {
            socket,
            accepted,
            closed,
            first_lines,
            task,
            _dir: dir,
        })
    }

    /// One fake link connection, until the other end closes or breaks it.
    async fn serve_fake_link(
        stream: tokio::net::UnixStream,
        lines: Arc<parking_lot::Mutex<Vec<String>>>,
    ) {
        use tokio::io::AsyncBufReadExt;
        let (read, mut write) = stream.into_split();
        let mut read = tokio::io::BufReader::new(read).lines();
        let Ok(Some(first)) = read.next_line().await else {
            return;
        };
        let role = if first.contains(r#""role":"data""#) {
            "data"
        } else {
            "control"
        };
        lines.lock().push(first);
        let hello = format!(
            r#"{{"hello":{{"role":"{role}","client":"c","protocol":1,"host":"peer-1","name":"peer-box","version":"test","instance":"inst-1","capabilities":["hosts"],"link_level":2,"shared":false}}}}"#
        );
        if write
            .write_all(format!("{hello}\n").as_bytes())
            .await
            .is_err()
        {
            return;
        }
        while let Ok(Some(line)) = read.next_line().await {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if let Some(seq) = value["ping"]["seq"].as_u64() {
                let pong = format!("{{\"pong\":{{\"seq\":{seq}}}}}\n");
                if write.write_all(pong.as_bytes()).await.is_err() {
                    return;
                }
            }
        }
    }

    /// A client's hello for `role`, as `Link` sends it.
    pub(crate) fn client_hello(role: &str) -> String {
        format!(
            r#"{{"hello":{{"role":"{role}","client":"c","protocol":1,"host":"hub-1","name":"hub","version":"test","capabilities":[],"link_level":2}}}}"#
        )
    }

    /// Reads one line from `recv`.
    pub(crate) async fn read_line(
        recv: &mut river_pilot_net::iroh::endpoint::RecvStream,
    ) -> Result<String> {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        while timeout(WAIT, recv.read(&mut byte)).await??.is_some() {
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        Ok(String::from_utf8(line)?)
    }

    fn link_server(
        allowed: Arc<AllowedHosts>,
        lines: Arc<SshLines>,
        daemon: &FakeDaemon,
    ) -> Options {
        Options::new(loopback_connections(0), SecretKey::generate()).protocol(LinkProtocol::new(
            allowed,
            lines,
            {
                let socket = daemon.socket.clone();
                move || Some(socket.clone())
            },
        ))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stranger_is_refused_river_pilot_link_before_any_stream_reaches_the_daemon()
    -> Result<()> {
        let daemon = fake_daemon()?;
        let lines = Arc::new(SshLines::default());
        let server = Endpoint::bind(link_server(
            Arc::new(AllowedHosts::default()),
            lines.clone(),
            &daemon,
        ))
        .await?;
        let stranger =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;

        let conn = timeout(WAIT, stranger.connect(direct_addr(&server), LINK_ALPN)).await??;
        // Even a stream with a valid hello written at once is never read.
        if let Ok(Ok((mut send, _recv))) = timeout(WAIT, conn.open_bi()).await {
            let _ = send
                .write_all(format!("{}\n", client_hello("control")).as_bytes())
                .await;
        }
        let err = timeout(WAIT, conn.closed()).await?;
        assert_eq!(CloseCode::of(&err), Some(CloseCode::REVOKED), "{err:?}");
        assert_eq!(daemon.accepted(), 0);
        assert_eq!(lines.live_count(&stranger.id()), 0);

        stranger.shut(Close::restarting()).await;
        server.shut(Close::restarting()).await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn control_and_data_are_two_streams_of_one_link_connection_to_the_daemon() -> Result<()> {
        let daemon = fake_daemon()?;
        let client =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
        let allowed = Arc::new(AllowedHosts::new(HashSet::from([client.id()]), 22));
        allowed.grant_link(client.id(), "hub-1");
        let lines = Arc::new(SshLines::default());
        let server = Endpoint::bind(link_server(allowed, lines.clone(), &daemon)).await?;

        let conn = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let mut streams = Vec::new();
        for role in ["control", "data"] {
            let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
            send.write_all(format!("{}\n", client_hello(role)).as_bytes())
                .await?;
            let hello: serde_json::Value = serde_json::from_str(&read_line(&mut recv).await?)?;
            assert_eq!(hello["hello"]["role"], role, "{hello}");
            streams.push((send, recv));
        }
        // Both stay live: each answers its own ping.
        for (seq, (send, recv)) in streams.iter_mut().enumerate() {
            send.write_all(format!("{{\"ping\":{{\"seq\":{seq}}}}}\n").as_bytes())
                .await?;
            let pong: serde_json::Value = serde_json::from_str(&read_line(recv).await?)?;
            assert_eq!(pong["pong"]["seq"], seq, "{pong}");
        }
        assert_eq!(daemon.accepted(), 2);
        assert_eq!(lines.live_count(&client.id()), 1, "one QUIC connection");
        let first = daemon.first_lines.lock().clone();
        assert_eq!(first, vec![client_hello("control"), client_hello("data")]);

        // A probe is answered once the daemon's socket takes a connection.
        let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
        send.write_all(format!("{LINK_PROBE}\n").as_bytes()).await?;
        let answer: serde_json::Value = serde_json::from_str(&read_line(&mut recv).await?)?;
        assert_eq!(answer["ok"], true, "{answer}");
        daemon.accepted_reaches(3).await?;

        // Anything else the control socket serves never reaches it.
        for line in [
            r#"{"id":1,"request":"status"}"#,
            "status",
            r#" {"hello":{"role":"control","client":"c","protocol":1,"host":"hub-1"}}"#,
            // A hello naming no host is a window's, served as the user.
            r#"{"hello":{"role":"control","client":"c","protocol":1}}"#,
            // Nor may a computer granted native links as one host say it is
            // another: the daemon takes a hello's word for which host it is.
            r#"{"hello":{"role":"control","client":"c","protocol":1,"host":"other-host"}}"#,
        ] {
            let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
            send.write_all(format!("{line}\n").as_bytes()).await?;
            let mut byte = [0u8; 1];
            let read = timeout(WAIT, recv.read(&mut byte)).await?;
            assert!(
                matches!(
                    read,
                    Err(river_pilot_net::iroh::endpoint::ReadError::Reset(code))
                        if code == NOT_A_LINK.into()
                ),
                "{line:?} must be reset, got {read:?}"
            );
        }
        assert_eq!(daemon.accepted(), 3);

        drop(streams);
        conn.close(0u32.into(), b"done");
        client.shut(Close::restarting()).await;
        server.shut(Close::restarting()).await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_stream_reset_ends_its_daemon_session_while_its_sibling_lives() -> Result<()> {
        let daemon = fake_daemon()?;
        let client =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
        let allowed = Arc::new(AllowedHosts::new(HashSet::from([client.id()]), 22));
        allowed.grant_link(client.id(), "hub-1");
        let server = Endpoint::bind(link_server(allowed, Arc::default(), &daemon)).await?;

        let conn = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let mut streams = Vec::new();
        for role in ["control", "data"] {
            let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
            send.write_all(format!("{}\n", client_hello(role)).as_bytes())
                .await?;
            read_line(&mut recv).await?;
            streams.push((send, recv));
        }
        let (mut data_send, mut data_recv) = streams.pop().expect("data");
        let (mut control_send, mut control_recv) = streams.pop().expect("control");

        // The client gives up on its control stream, as a link that found it
        // silent does: the daemon's session for it ends, though the QUIC
        // connection and the data stream on it carry on.
        control_send.reset(0u32.into())?;
        control_recv.stop(0u32.into())?;
        daemon.closed_reaches(1).await?;
        assert_eq!(daemon.closed(), 1);
        data_send.write_all(b"{\"ping\":{\"seq\":7}}\n").await?;
        let pong: serde_json::Value = serde_json::from_str(&read_line(&mut data_recv).await?)?;
        assert_eq!(pong["pong"]["seq"], 7, "{pong}");
        assert!(conn.close_reason().is_none());

        // A client that finishes sending ends its session at the daemon,
        // which closes the stream back.
        data_send.finish()?;
        daemon.closed_reaches(2).await?;
        let mut byte = [0u8; 1];
        assert!(matches!(
            timeout(WAIT, data_recv.read(&mut byte)).await?,
            Ok(None)
        ));

        conn.close(0u32.into(), b"done");
        client.shut(Close::restarting()).await;
        server.shut(Close::restarting()).await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_computer_allowed_ssh_alone_is_refused_native_links_but_reaches_ssh() -> Result<()> {
        let daemon = fake_daemon()?;
        let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let tcp_port = tcp_listener.local_addr()?.port();
        let tcp_task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = tcp_listener.accept().await {
                let _ = stream.write_all(b"SSH-2.0-OpenSSH_9.6\r\n").await;
            }
        });
        let client =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
        // Allowed as an older build allowed it: `river-pilot/ssh/1` alone.
        let allowed = Arc::new(AllowedHosts::new(HashSet::from([client.id()]), tcp_port));
        let link_lines = Arc::new(SshLines::default());
        let server = Endpoint::bind(
            link_server(allowed.clone(), link_lines.clone(), &daemon)
                .protocol(SshProtocol::new(allowed.clone(), Arc::default())),
        )
        .await?;

        let refused = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let err = timeout(WAIT, refused.closed()).await?;
        assert_eq!(CloseCode::of(&err), Some(CloseCode::NOT_LINKED), "{err:?}");
        assert_eq!(daemon.accepted(), 0);

        let ssh = timeout(WAIT, client.connect(direct_addr(&server), ALPN)).await??;
        let (mut send, mut recv) = timeout(WAIT, ssh.open_bi()).await??;
        send.write_all(b"SSH-2.0-probe\r\n").await?;
        assert!(read_line(&mut recv).await?.starts_with("SSH-2.0-OpenSSH"));

        // Granted native links, the same computer links natively; withdrawn,
        // its native connection closes as not linked.
        allowed.grant_link(client.id(), "hub-1");
        let conn = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
        send.write_all(format!("{}\n", client_hello("control")).as_bytes())
            .await?;
        read_line(&mut recv).await?;
        assert_eq!(allowed.replace_links(HashMap::new()), vec![client.id()]);
        link_lines.revoke(
            &client.id(),
            &Close::new(CloseCode::NOT_LINKED, "native links withdrawn"),
        );
        let err = timeout(WAIT, conn.closed()).await?;
        assert_eq!(CloseCode::of(&err), Some(CloseCode::NOT_LINKED), "{err:?}");
        assert!(ssh.close_reason().is_none(), "SSH over Iroh carries on");

        tcp_task.abort();
        drop((send, recv, conn, ssh, refused));
        client.shut(Close::restarting()).await;
        server.shut(Close::restarting()).await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_hello_on_a_new_connection_closes_the_computers_older_one() -> Result<()> {
        let daemon = fake_daemon()?;
        let client =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
        let allowed = Arc::new(AllowedHosts::new(HashSet::from([client.id()]), 22));
        allowed.grant_link(client.id(), "hub-1");
        let lines = Arc::new(SshLines::default());
        let server = Endpoint::bind(link_server(allowed, lines.clone(), &daemon)).await?;

        // The link a daemon left when it was killed: nothing ever closes it.
        let old = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let (mut old_send, mut old_recv) = timeout(WAIT, old.open_bi()).await??;
        old_send
            .write_all(format!("{}\n", client_hello("control")).as_bytes())
            .await?;
        read_line(&mut old_recv).await?;

        // A probe on another connection leaves it be.
        let probe = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let (mut send, mut recv) = timeout(WAIT, probe.open_bi()).await??;
        send.write_all(format!("{LINK_PROBE}\n").as_bytes()).await?;
        read_line(&mut recv).await?;
        assert!(old.close_reason().is_none());

        // The daemon, restarted, links again: its old connection closes, and
        // with it the old session at the daemon.
        let new = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let (mut send, mut recv) = timeout(WAIT, new.open_bi()).await??;
        send.write_all(format!("{}\n", client_hello("control")).as_bytes())
            .await?;
        read_line(&mut recv).await?;
        let err = timeout(WAIT, old.closed()).await?;
        assert_eq!(CloseCode::of(&err), Some(CloseCode::RESTARTING), "{err:?}");
        daemon.closed_reaches(1).await?;
        assert!(new.close_reason().is_none());
        assert_eq!(
            lines.live_count(&client.id()),
            1,
            "the new link's alone: the probe's went with the old"
        );

        drop((old_send, old_recv, send, recv, old, probe, new));
        client.shut(Close::restarting()).await;
        server.shut(Close::restarting()).await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn revoking_a_computer_closes_its_live_link_connection_at_once() -> Result<()> {
        let daemon = fake_daemon()?;
        let client =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
        let allowed = Arc::new(AllowedHosts::new(HashSet::from([client.id()]), 22));
        allowed.grant_link(client.id(), "hub-1");
        let lines = Arc::new(SshLines::default());
        let server = Endpoint::bind(link_server(allowed.clone(), lines.clone(), &daemon)).await?;

        let conn = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
        send.write_all(format!("{}\n", client_hello("control")).as_bytes())
            .await?;
        read_line(&mut recv).await?;
        assert_eq!(lines.live_count(&client.id()), 1);

        allowed.remove(&client.id());
        lines.revoke(
            &client.id(),
            &Close::new(CloseCode::REVOKED, "computer disallowed"),
        );
        let err = timeout(WAIT, conn.closed()).await?;
        assert_eq!(CloseCode::of(&err), Some(CloseCode::REVOKED), "{err:?}");
        let mut byte = [0u8; 1];
        assert!(timeout(WAIT, recv.read(&mut byte)).await?.is_err());

        // A new connection is refused before any stream.
        let again = timeout(WAIT, client.connect(direct_addr(&server), LINK_ALPN)).await??;
        let err = timeout(WAIT, again.closed()).await?;
        assert_eq!(CloseCode::of(&err), Some(CloseCode::REVOKED));
        assert_eq!(daemon.accepted(), 1);

        drop((send, recv, conn, again));
        client.shut(Close::restarting()).await;
        server.shut(Close::restarting()).await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn impersonating_an_offline_command_enabled_host_is_refused() -> Result<()> {
        let daemon = fake_daemon()?;
        let attacker =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
        let victim =
            Endpoint::bind(Options::new(loopback_connections(0), SecretKey::generate())).await?;
        let allowed = Arc::new(AllowedHosts::new(
            HashSet::from([attacker.id(), victim.id()]),
            22,
        ));
        allowed.grant_link(attacker.id(), "attacker-host");
        allowed.grant_link(victim.id(), "victim-host");
        let lines = Arc::new(SshLines::default());
        let server = Endpoint::bind(link_server(allowed.clone(), lines.clone(), &daemon)).await?;

        let conn = timeout(WAIT, attacker.connect(direct_addr(&server), LINK_ALPN)).await??;
        let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
        let impersonation_hello = r#"{"hello":{"role":"control","client":"c","protocol":1,"host":"victim-host","name":"victim","version":"test","capabilities":[],"link_level":2}}"#;
        send.write_all(format!("{impersonation_hello}\n").as_bytes())
            .await?;
        let mut byte = [0u8; 1];
        let read = timeout(WAIT, recv.read(&mut byte)).await?;
        assert!(
            matches!(
                read,
                Err(river_pilot_net::iroh::endpoint::ReadError::Reset(code))
                    if code == NOT_A_LINK.into()
            ),
            "impersonation of an offline command-enabled host must be reset, got {read:?}"
        );
        assert_eq!(
            daemon.accepted(),
            0,
            "the impersonation never reaches the daemon"
        );

        drop((send, recv, conn));
        attacker.shut(Close::restarting()).await;
        victim.shut(Close::restarting()).await;
        server.shut(Close::restarting()).await;
        Ok(())
    }
}
