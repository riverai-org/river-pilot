#![cfg(windows)]
//! Windows-native integration tests for local Named Pipe IPC and per-instance
//! Win32 Stop Event graceful shutdown.

use std::time::Duration;

use anyhow::{Context as _, Result};
use river_pilot_daemon::ipc::{AsyncLocalListener, connect_async};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn async_named_pipe_round_trip_and_side_by_side_isolation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sock_a = dir.path().join("instance-a").join("daemon.sock");
    let sock_b = dir.path().join("instance-b").join("daemon.sock");

    let mut listener_a = AsyncLocalListener::bind(&sock_a)?;
    let mut listener_b = AsyncLocalListener::bind(&sock_b)?;

    let task_a = tokio::spawn(async move {
        let stream = listener_a.accept().await?;
        assert!(stream.peer_uid_matches_self()?);
        assert_eq!(stream.peer_pid(), Some(std::process::id() as i32));
        let (read_half, mut write_half) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read_half).read_line(&mut line).await?;
        assert_eq!(line.trim(), "status");
        write_half.write_all(b"{\"instance\":\"a\"}\n").await?;
        write_half.flush().await?;
        Ok::<(), anyhow::Error>(())
    });

    let task_b = tokio::spawn(async move {
        let stream = listener_b.accept().await?;
        let (read_half, mut write_half) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read_half).read_line(&mut line).await?;
        assert_eq!(line.trim(), "status");
        write_half.write_all(b"{\"instance\":\"b\"}\n").await?;
        write_half.flush().await?;
        Ok::<(), anyhow::Error>(())
    });

    let mut client_a = connect_async(&sock_a).await?;
    client_a.write_all(b"status\n").await?;
    client_a.flush().await?;
    let mut reply_a = String::new();
    BufReader::new(client_a).read_line(&mut reply_a).await?;
    assert_eq!(reply_a.trim(), r#"{"instance":"a"}"#);

    let mut client_b = connect_async(&sock_b).await?;
    client_b.write_all(b"status\n").await?;
    client_b.flush().await?;
    let mut reply_b = String::new();
    BufReader::new(client_b).read_line(&mut reply_b).await?;
    assert_eq!(reply_b.trim(), r#"{"instance":"b"}"#);

    task_a.await??;
    task_b.await??;
    Ok(())
}

#[tokio::test]
async fn stop_event_wakes_windows_stop_signal_listener() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sock = dir.path().join("daemon.sock");
    let event_name = river_pilot_installer::ipc::stop_event_name_for_path(&sock);
    let mut stops = river_pilot_harness::stop_signal::listen_with_event(&event_name)?;

    assert!(river_pilot_installer::ipc::signal_stop_event(&sock)?);

    let stop = tokio::time::timeout(Duration::from_secs(5), stops.next()).await??;
    assert_eq!(
        stop.signal,
        river_pilot_harness::stop_signal::Signal::SIGTERM
    );
    assert!(stop.sender.stops());
    Ok(())
}

#[tokio::test]
async fn async_named_pipe_rejects_duplicate_bind() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sock = dir.path().join("dup.sock");
    let _first = AsyncLocalListener::bind(&sock)?;
    let second = AsyncLocalListener::bind(&sock);
    assert!(
        second.is_err(),
        "FILE_FLAG_FIRST_PIPE_INSTANCE must reject a second listener on the same pipe"
    );
    Ok(())
}

#[tokio::test]
async fn async_named_pipe_accept_survives_immediate_client_drop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sock = dir.path().join("drop-probe.sock");
    let mut listener = AsyncLocalListener::bind(&sock)?;

    // Connect and drop immediately before the server calls `accept()`.
    let dropped = connect_async(&sock).await?;
    drop(dropped);

    let server = tokio::spawn(async move {
        let mut stream = listener.accept().await?;
        let mut line = String::new();
        let (read_half, mut write_half) = stream.into_split();
        BufReader::new(read_half).read_line(&mut line).await?;
        if line.is_empty() {
            // If the dropped probe arrived first as a 0-byte EOF stream, accept the real client next.
            stream = listener.accept().await?;
            let (read_half, mut write_half) = stream.into_split();
            let mut second = String::new();
            BufReader::new(read_half).read_line(&mut second).await?;
            assert_eq!(second.trim(), "ping");
            write_half.write_all(b"pong\n").await?;
            write_half.flush().await?;
        } else {
            assert_eq!(line.trim(), "ping");
            write_half.write_all(b"pong\n").await?;
            write_half.flush().await?;
        }
        Ok::<(), anyhow::Error>(())
    });

    let mut client = connect_async(&sock).await?;
    client.write_all(b"ping\n").await?;
    client.flush().await?;
    let mut reply = String::new();
    BufReader::new(client).read_line(&mut reply).await?;
    assert_eq!(reply.trim(), "pong");
    server.await??;
    Ok(())
}

#[tokio::test]
async fn connect_async_rejects_permissive_dacl_pipe() -> Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let dir = tempfile::tempdir()?;
    let sock = dir.path().join("squatter.sock");
    let pipe_name = river_pilot_installer::ipc::pipe_name_for_path(&sock);

    // Default `ServerOptions::create` uses the inherited/default DACL (granting
    // Everyone/World read access) rather than `UserOnlySecurity::for_kernel_object()`.
    let squatter = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe_name)?;
    let _accept = tokio::spawn(async move {
        let _ = squatter.connect().await;
    });

    let err = match connect_async(&sock).await {
        Ok(_) => panic!("connect_async must refuse a pipe whose DACL allows non-owners"),
        Err(err) => err,
    };
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied,
        "expected PermissionDenied for permissive pipe DACL, got: {err:?}"
    );
    Ok(())
}

#[test]
fn local_stream_shutdown_both_is_sticky_before_and_during_read() -> Result<()> {
    use river_pilot_installer::ipc::{LocalListener, LocalStream};
    use std::io::Read as _;

    let dir = tempfile::tempdir()?;
    let sock = dir.path().join("sticky-shutdown.sock");
    let listener = LocalListener::bind(&sock)?;

    let server = std::thread::spawn(move || {
        // Hold the accepted stream open and silent so client reads would block forever
        // unless `shutdown_both()` cancels them.
        let _accepted = listener.accept().unwrap();
        std::thread::sleep(Duration::from_secs(5));
    });

    let client = LocalStream::connect(&sock)?;
    let mut clone_before = client.try_clone()?;
    let mut clone_during = client.try_clone()?;

    // Spawn a thread that blocks in `read()` against the silent peer.
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let _ = entered_tx.send(());
        let mut buf = [0u8; 64];
        clone_during.read(&mut buf)
    });
    entered_rx.recv_timeout(Duration::from_secs(2))?;
    std::thread::sleep(Duration::from_millis(50));

    // Shutdown must wake the blocked reader AND immediately return EOF for any
    // subsequent read submitted after `shutdown_both()`.
    client.shutdown_both()?;
    let n_during = reader.join().expect("reader thread panicked")?;
    assert_eq!(
        n_during, 0,
        "blocked read must return EOF after shutdown_both"
    );

    let mut late_buf = [0u8; 64];
    let n_after = clone_before.read(&mut late_buf)?;
    assert_eq!(
        n_after, 0,
        "read submitted after shutdown_both must return EOF immediately"
    );
    drop(client);
    drop(clone_before);
    let _ = server.join();
    Ok(())
}

const SUPERVISE_HELPER_MARKER: &str = "__river_pilot_supervise_child_helper__";
const SUPERVISE_HELPER_PID_PREFIX: &str = "SUPERVISE_CHILD_PID=";

#[test]
#[ignore = "helper child process invoked by supervise_terminates_and_reaps_slow_starting_child_on_stop_event"]
fn supervise_slow_starting_child_helper() {
    use std::io::Write as _;

    let args: Vec<String> = std::env::args().collect();
    let invoked = args
        .windows(2)
        .any(|pair| pair[0] == "--skip" && pair[1] == SUPERVISE_HELPER_MARKER);
    if !invoked {
        return;
    }
    // Leading newline separates our marker from libtest's inline test-name output.
    println!("\n{SUPERVISE_HELPER_PID_PREFIX}{}", std::process::id());
    let _ = std::io::stdout().flush();
    std::thread::sleep(Duration::from_secs(60));
}

fn parse_helper_pid(log_text: &str) -> Option<u32> {
    // Accept only complete newline-terminated lines so a concurrent partial
    // write to the supervisor log cannot yield a truncated PID.
    let mut rest = log_text;
    while let Some((line, tail)) = rest.split_once('\n') {
        rest = tail;
        let line = line.trim_end_matches('\r');
        if let Some(pid) = line.strip_prefix(SUPERVISE_HELPER_PID_PREFIX)
            && let Ok(pid) = pid.parse::<u32>()
        {
            return Some(pid);
        }
    }
    None
}

#[test]
fn supervise_terminates_and_reaps_slow_starting_child_on_stop_event() -> Result<()> {
    struct SupervisorGuard {
        stop_event: String,
        handle: Option<std::thread::JoinHandle<Result<()>>>,
    }

    impl SupervisorGuard {
        fn finish(mut self) -> Result<()> {
            self.handle
                .take()
                .expect("supervisor handle present")
                .join()
                .expect("supervise thread panicked")
        }
    }

    impl Drop for SupervisorGuard {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let _ = river_pilot_installer::ipc::signal_named_event(&self.stop_event);
                let _ = handle.join();
            }
        }
    }

    let dir = tempfile::tempdir()?;
    let log = dir.path().join("daemon.log");
    let stop_event = river_pilot_installer::ipc::supervisor_stop_event_name_for_path(
        &dir.path().join("daemon.sock"),
    );
    let daemon_stop_event =
        river_pilot_installer::ipc::stop_event_name_for_path(&dir.path().join("daemon.sock"));

    // Spawn the already-loaded test binary as a lightweight child that logs its
    // PID and sleeps for 60s without ever creating `daemon_stop_event`
    // (simulating a daemon stuck in slow startup), avoiding cold-starting
    // legacy Windows PowerShell 5.1 (`powershell.exe` / .NET Framework 4.8).
    let exe = std::env::current_exe()?
        .to_str()
        .context("current_exe path is not valid UTF-8")?
        .to_owned();
    let cmd = vec![
        exe,
        "--ignored".to_owned(),
        "--exact".to_owned(),
        "supervise_slow_starting_child_helper".to_owned(),
        "--skip".to_owned(),
        SUPERVISE_HELPER_MARKER.to_owned(),
        "--nocapture".to_owned(),
        "--test-threads=1".to_owned(),
    ];
    let log_for_sup = log.clone();
    let stop_for_sup = stop_event.clone();
    let daemon_stop_for_sup = daemon_stop_event.clone();
    let sup = SupervisorGuard {
        stop_event: stop_event.clone(),
        handle: Some(std::thread::spawn(move || {
            river_pilot_daemon::control::supervise_with_grace(
                &log_for_sup,
                Some(&stop_for_sup),
                Some(&daemon_stop_for_sup),
                &cmd,
                Duration::from_secs(2),
            )
        })),
    };

    // Wait for the child to emit its PID to the supervisor log.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let child_pid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(&log)
            && let Some(pid) = parse_helper_pid(&text)
        {
            break pid;
        }
        if sup
            .handle
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            sup.finish()?;
            let logged = std::fs::read_to_string(&log).unwrap_or_default();
            anyhow::bail!("supervise exited before child logged its PID; log:\n{logged}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "child did not log its PID in time; log:\n{}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    };

    // Signal the supervisor stop event and confirm `supervise` exits cleanly
    // (after its 2s grace window + kill + wait) with the child terminated.
    assert!(river_pilot_installer::ipc::signal_named_event(&stop_event)?);
    sup.finish()?;
    assert!(
        !river_pilot_daemon::owner::running(child_pid),
        "supervise must terminate and reap child pid {child_pid} before returning"
    );
    Ok(())
}

#[test]
fn local_stream_clones_share_timeout_updates() -> Result<()> {
    use river_pilot_installer::ipc::{LocalListener, LocalStream};
    use std::io::{Read as _, Write as _};

    let dir = tempfile::tempdir()?;
    let sock = dir.path().join("shared-timeout.sock");
    let listener = LocalListener::bind(&sock)?;

    let server = std::thread::spawn(move || {
        let mut accepted = listener.accept().unwrap();
        // Reply after 300ms — longer than the initial 50ms timeout set before
        // `try_clone()`, proving clearing the timeout on the original handle
        // updates the cloned reader (matching `hold_drain` semantics).
        std::thread::sleep(Duration::from_millis(300));
        accepted.write_all(b"held\n").unwrap();
    });

    let stream = LocalStream::connect(&sock)?;
    stream.set_read_timeout(Some(Duration::from_millis(50)))?;
    let mut reader = stream.try_clone()?;
    stream.set_read_timeout(None)?;

    let mut buf = [0u8; 16];
    let n = reader.read(&mut buf)?;
    assert_eq!(&buf[..n], b"held\n");
    server.join().expect("server thread panicked");
    Ok(())
}
