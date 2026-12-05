//! Per-instance single-instance handoff for renamed side-by-side desktop apps.
//!
//! The default installation keeps `tauri-plugin-single-instance` untouched so
//! its lock socket/D-Bus name stays identical to existing installs. Renamed
//! copies share `CFBundleIdentifier` with the default app (which causes
//! `tauri-plugin-single-instance` on macOS to collide on `/tmp/<identifier>_si.sock`),
//! so each renamed instance uses its own Unix domain socket derived from its
//! isolated profile root (`river_pilot_daemon::dirs::single_instance_socket`).
//!
//! Multiple differently renamed instances therefore run simultaneously, while
//! launching the *same* renamed instance a second time forwards its arguments
//! and working directory to the running window and exits cleanly.

#[cfg(unix)]
use std::os::unix::{fs::PermissionsExt, net::UnixListener as StdUnixListener};
use std::{
    io::{BufWriter, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use tauri::{
    AppHandle, Manager, RunEvent, Runtime,
    plugin::{self, TauriPlugin},
};
#[cfg(unix)]
use tokio::{io::AsyncReadExt, net::UnixListener};
#[cfg(unix)]
use tracing::error;
use tracing::{debug, warn};

/// Callback invoked in the running primary instance when a second launch of
/// the same renamed instance hands off its `argv` and `cwd`.
type Callback<R> = Box<dyn FnMut(&AppHandle<R>, Vec<String>, String) + Send + Sync + 'static>;

/// Managed path of the bound single-instance socket so exit handlers remove it
/// at most once and only when this process bound it.
struct BoundSocket(Mutex<Option<PathBuf>>);

/// Result of attempting to acquire the per-instance single-instance lock.
enum Acquire {
    /// This process is the primary instance and owns `listener`.
    #[cfg(unix)]
    Primary(StdUnixListener),
    #[cfg(windows)]
    Primary(river_pilot_installer::ipc::LocalListener),
    /// An existing primary instance accepted the handoff.
    HandedOff,
}

/// Builds a Tauri plugin enforcing single-instance behavior on `socket_path`,
/// serialized with `lock_path`.
pub fn init<R, F>(socket_path: PathBuf, lock_path: PathBuf, callback: F) -> TauriPlugin<R>
where
    R: Runtime,
    F: FnMut(&AppHandle<R>, Vec<String>, String) + Send + Sync + 'static,
{
    let callback: Callback<R> = Box::new(callback);
    plugin::Builder::new("river-pilot-single-instance")
        .setup(move |app, _api| {
            let cwd = std::env::current_dir()
                .ok()
                .and_then(|dir| dir.to_str().map(str::to_owned))
                .unwrap_or_default();
            let argv: Vec<String> = std::env::args().collect();
            match acquire(&socket_path, &lock_path, &cwd, &argv) {
                Ok(Acquire::HandedOff) => {
                    std::process::exit(0);
                }
                Ok(Acquire::Primary(listener)) => {
                    app.manage(BoundSocket(Mutex::new(Some(socket_path.clone()))));
                    listen(listener, app.clone(), callback);
                }
                Err(error) => {
                    warn!(
                        socket = %socket_path.display(),
                        error = %format!("{error:#}"),
                        "per-instance single-instance lock unavailable; launching normally"
                    );
                }
            }
            Ok(())
        })
        .on_event(|app, event| {
            if let RunEvent::Exit = event {
                destroy(app);
            }
        })
        .build()
}

/// Removes this instance's single-instance socket if this process bound it.
/// Safe to call more than once (for example on SIGTERM and again on Exit).
pub fn destroy<R: Runtime, M: Manager<R>>(manager: &M) {
    if let Some(bound) = manager.try_state::<BoundSocket>()
        && let Some(socket) = bound.0.lock().take()
    {
        let _ = fs_err::remove_file(&socket);
    }
}

fn acquire(socket: &Path, lock_path: &Path, cwd: &str, argv: &[String]) -> Result<Acquire> {
    if let Some(parent) = lock_path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    let lock_file = fs_err::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock_file
        .file()
        .lock()
        .with_context(|| format!("locking {}", lock_path.display()))?;

    river_pilot_daemon::dirs::ensure_socket_parent(socket)?;
    river_pilot_daemon::dirs::verify_socket_path(socket)
        .with_context(|| format!("validating single-instance socket {}", socket.display()))?;

    match handoff(socket, cwd, argv) {
        Ok(()) => return Ok(Acquire::HandedOff),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) => {}
        Err(error) => {
            return Err(error).with_context(|| format!("probing {}", socket.display()));
        }
    }

    #[cfg(unix)]
    {
        if socket.symlink_metadata().is_ok() {
            let _ = fs_err::remove_file(socket);
        }
        let listener = StdUnixListener::bind(socket)
            .with_context(|| format!("binding single-instance socket {}", socket.display()))?;
        fs_err::set_permissions(socket, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting permissions on {}", socket.display()))?;
        listener
            .set_nonblocking(true)
            .context("configuring single-instance listener")?;
        Ok(Acquire::Primary(listener))
    }
    #[cfg(windows)]
    {
        let listener = river_pilot_installer::ipc::LocalListener::bind(socket)
            .with_context(|| format!("binding single-instance pipe {}", socket.display()))?;
        Ok(Acquire::Primary(listener))
    }
}

#[cfg(unix)]
fn encode_handoff(cwd: &str, argv: &[String]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(cwd.as_bytes());
    payload.extend_from_slice(b"\0\0");
    payload.extend_from_slice(argv.join("\0").as_bytes());
    payload
}

#[cfg(unix)]
fn decode_handoff(raw: &str) -> (String, Vec<String>) {
    let (cwd, args) = raw.split_once("\0\0").unwrap_or_default();
    let argv = if args.is_empty() {
        Vec::new()
    } else {
        args.split('\0').map(str::to_owned).collect()
    };
    (cwd.to_owned(), argv)
}

#[cfg(unix)]
fn handoff(socket: &Path, cwd: &str, argv: &[String]) -> std::io::Result<()> {
    let mut stream = river_pilot_daemon::dirs::connect_unix(socket)?;
    stream.set_read_timeout(Some(river_pilot_daemon::control::CALL_TIMEOUT))?;
    stream.set_write_timeout(Some(river_pilot_daemon::control::CALL_TIMEOUT))?;
    let payload = encode_handoff(cwd, argv);
    {
        let mut writer = BufWriter::new(&stream);
        writer.write_all(&payload)?;
        writer.flush()?;
    }
    let _ = stream.shutdown_write();
    // Wait for the primary to finish reading and close the connection so the
    // handoff is durable before this secondary process exits.
    let mut ack = [0u8; 1];
    let _ = stream.read(&mut ack);
    Ok(())
}

#[cfg(windows)]
fn handoff(socket: &Path, cwd: &str, argv: &[String]) -> std::io::Result<()> {
    let mut stream = river_pilot_daemon::dirs::connect_unix(socket)?;
    stream.set_read_timeout(Some(river_pilot_daemon::control::CALL_TIMEOUT))?;
    stream.set_write_timeout(Some(river_pilot_daemon::control::CALL_TIMEOUT))?;
    let line = serde_json::to_string(&(cwd, argv)).map_err(std::io::Error::other)?;
    {
        let mut writer = BufWriter::new(&stream);
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    let mut ack = [0u8; 1];
    let _ = stream.read(&mut ack);
    Ok(())
}

#[cfg(unix)]
fn listen<R: Runtime>(listener: StdUnixListener, app: AppHandle<R>, mut callback: Callback<R>) {
    let own_uid = rustix::process::geteuid().as_raw();
    tauri::async_runtime::spawn(async move {
        let listener = match UnixListener::from_std(listener) {
            Ok(listener) => listener,
            Err(error) => {
                error!(%error, "starting per-instance single-instance listener");
                return;
            }
        };
        loop {
            match listener.accept().await {
                Ok((mut stream, _)) => {
                    let peer_uid = stream.peer_cred().ok().map(|cred| cred.uid());
                    if peer_uid != Some(own_uid) {
                        warn!(
                            ?peer_uid,
                            own_uid, "refusing single-instance handoff from another user"
                        );
                        continue;
                    }
                    let mut raw = String::new();
                    match stream.read_to_string(&mut raw).await {
                        Ok(_) => {
                            let (cwd, argv) = decode_handoff(&raw);
                            drop(stream);
                            callback(app.app_handle(), argv, cwd);
                        }
                        Err(error) => {
                            debug!(%error, "reading single-instance handoff");
                        }
                    }
                }
                Err(error) => {
                    debug!(%error, "accepting single-instance handoff");
                }
            }
        }
    });
}

#[cfg(windows)]
fn listen<R: Runtime>(
    listener: river_pilot_installer::ipc::LocalListener,
    app: AppHandle<R>,
    mut callback: Callback<R>,
) {
    let _ = std::thread::Builder::new()
        .name("river-pilot-single-instance".into())
        .spawn(move || {
            use std::io::{BufRead, BufReader};
            loop {
                match listener.accept() {
                    Ok(mut stream) => {
                        let _ = stream
                            .set_read_timeout(Some(river_pilot_daemon::control::CALL_TIMEOUT));
                        let _ = stream
                            .set_write_timeout(Some(river_pilot_daemon::control::CALL_TIMEOUT));
                        let mut line = String::new();
                        let read = BufReader::new(&stream).read_line(&mut line);
                        let _ = stream.write_all(b"1");
                        let _ = stream.flush();
                        drop(stream);
                        match read {
                            Ok(_) => {
                                if let Ok((cwd, argv)) =
                                    serde_json::from_str::<(String, Vec<String>)>(line.trim())
                                {
                                    callback(app.app_handle(), argv, cwd);
                                }
                            }
                            Err(error) => {
                                debug!(%error, "reading single-instance handoff");
                            }
                        }
                    }
                    Err(error) => {
                        debug!(%error, "accepting single-instance handoff");
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
        });
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn primary_binds_and_secondary_hands_off_argv_and_cwd() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("run/si.sock");
        let lock = dir.path().join("state/window.lock");

        let Acquire::Primary(listener) = acquire(
            &socket,
            &lock,
            "/first",
            &["River Pilot Test".into(), "/proj".into()],
        )?
        else {
            panic!("first launch should become primary");
        };
        assert_eq!(
            fs_err::symlink_metadata(&socket)?.permissions().mode() & 0o777,
            0o600
        );

        listener.set_nonblocking(false)?;
        let (tx, rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = String::new();
            stream.read_to_string(&mut raw).unwrap();
            tx.send(decode_handoff(&raw)).unwrap();
        });

        let second = acquire(
            &socket,
            &lock,
            "/second/cwd",
            &["River Pilot Test".into(), "river-pilot://thread/abc".into()],
        )?;
        assert!(matches!(second, Acquire::HandedOff));
        server.join().unwrap();

        let (cwd, argv) = rx.recv().unwrap();
        assert_eq!(cwd, "/second/cwd");
        assert_eq!(argv, vec!["River Pilot Test", "river-pilot://thread/abc"]);
        Ok(())
    }

    #[test]
    fn two_distinct_renamed_instances_acquire_simultaneously() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home_a = dir.path().join("river-pilot-1-aaaa1111");
        let home_b = dir.path().join("river-pilot-1-bbbb2222");
        let sock_a = river_pilot_daemon::dirs::single_instance_socket(&home_a);
        let sock_b = river_pilot_daemon::dirs::single_instance_socket(&home_b);
        assert_ne!(sock_a, sock_b);

        let first = acquire(
            &sock_a,
            &home_a.join("state/window.lock"),
            "/a",
            &["River Pilot 1".into()],
        )?;
        let second = acquire(
            &sock_b,
            &home_b.join("state/window.lock"),
            "/b",
            &["River-Pilot-1".into()],
        )?;
        assert!(matches!(first, Acquire::Primary(_)));
        assert!(matches!(second, Acquire::Primary(_)));
        let _ = fs_err::remove_file(&sock_a);
        let _ = fs_err::remove_file(&sock_b);
        Ok(())
    }

    #[test]
    fn stale_socket_file_is_recovered() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("run/si.sock");
        let lock = dir.path().join("state/window.lock");
        fs_err::create_dir_all(socket.parent().unwrap())?;
        // Bind then drop a listener so the socket file stays behind dead.
        drop(StdUnixListener::bind(&socket)?);
        assert!(socket.exists());

        let recovered = acquire(&socket, &lock, "/work", &["River Pilot Test".into()])?;
        assert!(matches!(recovered, Acquire::Primary(_)));
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use std::{
        io::{BufRead, BufReader},
        sync::mpsc,
    };

    use super::*;

    #[test]
    fn windows_named_pipe_primary_and_secondary_handoff_and_side_by_side() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let sock_a = dir.path().join("inst-a").join("si.sock");
        let lock_a = dir.path().join("inst-a").join("window.lock");
        let sock_b = dir.path().join("inst-b").join("si.sock");
        let lock_b = dir.path().join("inst-b").join("window.lock");

        let Acquire::Primary(listener_a) =
            acquire(&sock_a, &lock_a, r"C:\first", &["River Pilot A".into()])?
        else {
            panic!("first launch of A should become primary");
        };

        // A distinct renamed instance B acquires simultaneously without colliding.
        let Acquire::Primary(_listener_b) =
            acquire(&sock_b, &lock_b, r"C:\other", &["River Pilot B".into()])?
        else {
            panic!("distinct instance B should become primary simultaneously");
        };

        let (tx, rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut stream = listener_a.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let _ = stream.write_all(b"1");
            let _ = stream.flush();
            let parsed: (String, Vec<String>) = serde_json::from_str(line.trim()).unwrap();
            tx.send(parsed).unwrap();
        });

        let second = acquire(
            &sock_a,
            &lock_a,
            r"C:\second",
            &["River Pilot A".into(), "river-pilot://thread/xyz".into()],
        )?;
        assert!(matches!(second, Acquire::HandedOff));
        server.join().unwrap();

        let (cwd, argv) = rx.recv().unwrap();
        assert_eq!(cwd, r"C:\second");
        assert_eq!(argv, vec!["River Pilot A", "river-pilot://thread/xyz"]);
        Ok(())
    }
}
