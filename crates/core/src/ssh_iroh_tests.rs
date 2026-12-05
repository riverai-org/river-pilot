//! Unit tests for inbound `river-pilot/ssh/1` (`crate::ssh_iroh`):
//! stranger refusal without touching loopback TCP, concurrent multi-stream
//! forwarding with half-close, unidirectional stream blocking, and immediate
//! revocation of live connections without socket leaks.

use std::{
    collections::HashSet,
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

use crate::ssh_iroh::{ALPN, AllowedHosts, SshLines, SshProtocol};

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
