use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Where the daemon keeps its files, all under XDG directories so a devbox
/// user owns them without any setup.
#[derive(Clone, Debug)]
pub struct Dirs {
    /// `$XDG_DATA_HOME/river-pilot`, or `river-pilot-dev` for a dev build: the
    /// database, archive, and identity files. `RIVER_PILOT_DATA_DIR` overrides it.
    pub root: PathBuf,
    /// `config.toml`, from `river_pilot_core::config::file()`.
    pub config: PathBuf,
    /// `hosts.toml` beside it: the daemons this one links to.
    pub hosts: PathBuf,
    /// `$XDG_STATE_HOME/river-pilot`, or `river-pilot-dev`: the log and pidfile.
    pub state: PathBuf,
    /// The control socket: `river-pilot-daemon.sock` (`river-pilot-dev-daemon.sock`)
    /// in the runtime directory when it exists, else `daemon.sock` under
    /// `state`. The runtime
    /// directory is `$XDG_RUNTIME_DIR`, else `/run/user/<uid>`, where
    /// systemd puts it for a user service; an ssh session often has no
    /// `XDG_RUNTIME_DIR`, and must still find the socket of a daemon the
    /// systemd unit runs.
    pub socket: PathBuf,
}

impl Dirs {
    pub fn from_env() -> Result<Self> {
        // Where systemd makes the user's runtime directory, or a test's own.
        let user_runtime = river_pilot_harness::isolation::user_runtime_dir();
        Self::resolve(
            |name| std::env::var_os(name),
            &user_runtime,
            river_pilot_core::config::dev_build(),
        )
    }

    fn for_profile_home(
        home: PathBuf,
        env: &impl Fn(&str) -> Option<std::ffi::OsString>,
        user_runtime: &Path,
    ) -> Self {
        #[cfg(windows)]
        let socket = {
            let _ = (env, user_runtime);
            // Windows Named Pipes hash any logical path into a fixed-length
            // `\\.\pipe\river-pilot-<slug>-<32hex>` and have no 104-byte
            // `sun_path` limit; keep the logical socket path anchored directly
            // under `home` so processes with different `%TEMP%` or CWD never
            // diverge on pipe names.
            home.join("run").join("daemon.sock")
        };
        #[cfg(not(windows))]
        let socket = {
            let runtime = env("XDG_RUNTIME_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|dir| dir.is_dir())
                .or_else(|| user_runtime.is_dir().then(|| user_runtime.to_owned()));
            let uid = current_uid();
            river_pilot_core::instance::socket_path_for_profile(
                &home,
                "daemon.sock",
                "d",
                runtime.as_deref(),
                uid,
            )
        };
        Self {
            root: home.join("data"),
            config: home.join("config/config.toml"),
            hosts: home.join("config/hosts.toml"),
            state: home.join("state"),
            socket,
        }
    }

    /// The directories for an environment that `env` reads, with
    /// `user_runtime` as the runtime directory when it sets none, under a
    /// dev build's `river-pilot-dev` names when `dev`.
    pub fn resolve(
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
        user_runtime: &Path,
        dev: bool,
    ) -> Result<Self> {
        let folder = river_pilot_core::config::folder(dev);
        if let Some(home) = env("RIVER_PILOT_HOME").filter(|value| !value.is_empty()) {
            return Ok(Self::for_profile_home(
                PathBuf::from(home),
                &env,
                user_runtime,
            ));
        }
        let has_explicit_override = env("RIVER_PILOT_DATA_DIR")
            .is_some_and(|value| !value.is_empty())
            || env("RIVER_PILOT_CONFIG_DIR").is_some_and(|value| !value.is_empty());
        if !has_explicit_override
            && let Some(home) =
                env(river_pilot_core::instance::INSTANCE_HOME_ENV).filter(|value| !value.is_empty())
        {
            return Ok(Self::for_profile_home(
                PathBuf::from(home),
                &env,
                user_runtime,
            ));
        }
        #[cfg(windows)]
        let home = env("USERPROFILE")
            .filter(|value| !value.is_empty())
            .or_else(|| {
                let mut drive = env("HOMEDRIVE").filter(|v| !v.is_empty())?;
                let path = env("HOMEPATH").filter(|v| !v.is_empty())?;
                drive.push(path);
                Some(drive)
            })
            .or_else(|| env("HOME").filter(|value| !value.is_empty()))
            .map(PathBuf::from)
            .context("USERPROFILE (or HOME) is not set")?;
        #[cfg(not(windows))]
        let home = PathBuf::from(env("HOME").context("HOME is not set")?);
        #[cfg(windows)]
        let (root, state, socket) = {
            let local_app_data = env("LOCALAPPDATA")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Local"));
            let root = match env("RIVER_PILOT_DATA_DIR").filter(|v| !v.is_empty()) {
                Some(path) => PathBuf::from(path),
                None => local_app_data.join(folder),
            };
            let state = local_app_data.join(folder).join("state");
            let socket = state.join("daemon.sock");
            (root, state, socket)
        };
        #[cfg(not(windows))]
        let (root, state, socket) = {
            let xdg = |name: &str, fallback: &str| {
                env(name)
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(fallback))
                    .join(folder)
            };
            let root = match env("RIVER_PILOT_DATA_DIR") {
                Some(path) => PathBuf::from(path),
                None => xdg("XDG_DATA_HOME", ".local/share"),
            };
            let state = xdg("XDG_STATE_HOME", ".local/state");
            let socket = env("XDG_RUNTIME_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| user_runtime.to_owned());
            let socket = if socket.is_dir() {
                socket.join(format!("{folder}-daemon.sock"))
            } else {
                state.join("daemon.sock")
            };
            (root, state, socket)
        };
        Ok(Self {
            root,
            config: river_pilot_core::config::file(),
            hosts: river_pilot_core::config::Hosts::file(),
            state,
            socket,
        })
    }

    pub fn pidfile(&self) -> PathBuf {
        self.state.join("daemon.pid")
    }

    pub fn log(&self) -> PathBuf {
        self.state.join("daemon.log")
    }
}

#[cfg(not(windows))]
fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        rustix::process::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Computes the single-instance lock socket path for a profile root
/// (`RIVER_PILOT_HOME`), guaranteed to stay within macOS's 104-byte `sun_path`
/// limit even when `profile_home` is long.
pub fn single_instance_socket(profile_home: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        // Named Pipes hash the path directly and have no `sun_path` cap.
        profile_home.join("run").join("si.sock")
    }
    #[cfg(not(windows))]
    {
        let user_runtime = river_pilot_harness::isolation::user_runtime_dir();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
            .or_else(|| user_runtime.is_dir().then_some(user_runtime));
        let uid = current_uid();
        river_pilot_core::instance::socket_path_for_profile(
            profile_home,
            "si.sock",
            "s",
            runtime.as_deref(),
            uid,
        )
    }
}

/// Creates and validates the parent directory for a local control socket.
pub fn ensure_socket_parent(socket: &Path) -> Result<()> {
    let Some(parent) = socket.parent() else {
        return Ok(());
    };
    #[cfg(unix)]
    {
        let uid = rustix::process::geteuid().as_raw();
        if parent == river_pilot_core::instance::private_tmp_runtime_dir(uid) {
            return ensure_private_dir(parent, uid);
        }
    }
    fs_err::create_dir_all(parent)?;
    Ok(())
}

/// Creates and validates a private `0700` directory owned by `uid`, refusing
/// symlinks and directories owned by another user.
#[cfg(unix)]
pub fn ensure_private_dir(dir: &Path, uid: u32) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("creating {}", dir.display()));
        }
    }
    let meta = fs_err::symlink_metadata(dir)?;
    anyhow::ensure!(
        !meta.file_type().is_symlink() && meta.is_dir(),
        "{} is not a private runtime directory",
        dir.display()
    );
    anyhow::ensure!(
        meta.uid() == uid,
        "{} is owned by uid {}, not {uid}",
        dir.display(),
        meta.uid()
    );
    if (meta.mode() & 0o7777) != 0o700 {
        fs_err::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Validates a socket path before connecting: refuses symlinked sockets and,
/// on Unix when the socket sits in `/tmp/river-pilot-run-<uid>`, verifies the
/// directory is a real `0700` directory owned by the current effective UID.
pub fn verify_socket_path(socket: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let uid = rustix::process::geteuid().as_raw();
        if let Some(parent) = socket.parent()
            && parent == river_pilot_core::instance::private_tmp_runtime_dir(uid)
        {
            match fs_err::symlink_metadata(parent) {
                Ok(meta) => {
                    if meta.file_type().is_symlink()
                        || !meta.is_dir()
                        || meta.uid() != uid
                        || (meta.mode() & 0o7777) != 0o700
                    {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            format!(
                                "refusing untrusted runtime socket directory {}",
                                parent.display()
                            ),
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        match fs_err::symlink_metadata(socket) {
            Ok(meta) if meta.file_type().is_symlink() => Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing symlinked socket {}", socket.display()),
            )),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
    #[cfg(windows)]
    {
        river_pilot_installer::ipc::refuse_reparse_point(socket)
    }
}

#[cfg(unix)]
pub(crate) fn connect_unix_raw(socket: &Path) -> std::io::Result<std::os::unix::net::UnixStream> {
    verify_socket_path(socket)?;
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    let own_uid = rustix::process::geteuid().as_raw();
    let peer_uid = river_pilot_harness::isolation::unix_peer_uid(&stream)?;
    if peer_uid != own_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing Unix socket {} owned by uid {peer_uid}, not {own_uid}",
                socket.display()
            ),
        ));
    }
    Ok(stream)
}

#[cfg(unix)]
pub(crate) async fn connect_unix_async_raw(
    socket: &Path,
) -> std::io::Result<tokio::net::UnixStream> {
    verify_socket_path(socket)?;
    let stream = tokio::net::UnixStream::connect(socket).await?;
    let own_uid = rustix::process::geteuid().as_raw();
    let peer_uid = stream.peer_cred()?.uid();
    if peer_uid != own_uid {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing Unix socket {} owned by uid {peer_uid}, not {own_uid}",
                socket.display()
            ),
        ));
    }
    Ok(stream)
}

/// Connects synchronously to the local River Pilot daemon control endpoint
/// (Unix domain socket on Unix, user-DACL Named Pipe on Windows).
pub fn connect_unix(socket: &Path) -> std::io::Result<river_pilot_installer::ipc::LocalStream> {
    crate::ipc::connect_sync(socket)
}

/// Async counterpart to [`connect_unix`].
pub async fn connect_unix_async(socket: &Path) -> std::io::Result<crate::ipc::AsyncLocalStream> {
    crate::ipc::connect_async(socket).await
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn env<'a>(vars: &'a [(&str, &Path)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_os_str().to_owned())
        }
    }

    #[test]
    fn an_ssh_session_without_a_runtime_dir_finds_the_systemd_daemons_socket() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let runtime = root.path().join("run-user-2000");
        fs_err::create_dir_all(&runtime)?;
        let daemon = Dirs::resolve(
            env(&[("HOME", &home), ("XDG_RUNTIME_DIR", &runtime)]),
            Path::new("/nonexistent"),
            false,
        )?;
        let session = Dirs::resolve(env(&[("HOME", &home)]), &runtime, false)?;
        assert_eq!(daemon.socket, runtime.join("river-pilot-daemon.sock"));
        assert_eq!(session.socket, daemon.socket);
        Ok(())
    }

    #[test]
    fn without_any_runtime_dir_the_socket_is_in_the_state_dir() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let dirs = Dirs::resolve(env(&[("HOME", &home)]), &root.path().join("missing"), false)?;
        assert_eq!(
            dirs.socket,
            home.join(".local/state/river-pilot/daemon.sock")
        );
        Ok(())
    }

    #[test]
    fn river_pilot_home_keeps_a_complete_profile_under_one_directory() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("profile");
        let daemon = Dirs::resolve(
            env(&[("RIVER_PILOT_HOME", &home)]),
            Path::new("/missing"),
            false,
        )?;
        assert_eq!(daemon.root, home.join("data"));
        assert_eq!(daemon.config, home.join("config/config.toml"));
        assert_eq!(daemon.hosts, home.join("config/hosts.toml"));
        assert_eq!(daemon.state, home.join("state"));
        assert_eq!(daemon.socket, home.join("run/daemon.sock"));
        Ok(())
    }

    #[test]
    fn a_dev_build_keeps_every_path_apart_from_the_installed_river_pilot() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let runtime = root.path().join("run");
        fs_err::create_dir_all(&runtime)?;
        let installed = Dirs::resolve(env(&[("HOME", &home)]), &runtime, false)?;
        assert_eq!(installed.root, home.join(".local/share/river-pilot"));
        assert_eq!(installed.state, home.join(".local/state/river-pilot"));
        assert_eq!(installed.socket, runtime.join("river-pilot-daemon.sock"));
        let dev = Dirs::resolve(env(&[("HOME", &home)]), &runtime, true)?;
        assert_eq!(dev.root, home.join(".local/share/river-pilot-dev"));
        assert_eq!(dev.state, home.join(".local/state/river-pilot-dev"));
        assert_eq!(dev.socket, runtime.join("river-pilot-dev-daemon.sock"));
        let pinned = root.path().join("pinned");
        let overridden = Dirs::resolve(
            env(&[("HOME", &home), ("RIVER_PILOT_DATA_DIR", &pinned)]),
            &runtime,
            true,
        )?;
        assert_eq!(overridden.root, pinned);
        Ok(())
    }

    #[test]
    fn long_river_pilot_home_uses_a_short_socket_under_the_macos_sun_path_limit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let long_home = root
            .path()
            .join("very-long-home-directory-segment-".repeat(3))
            .join("river-pilot-super-long-renamed-instance-a1b2c3d4");
        let daemon = Dirs::resolve(
            env(&[("RIVER_PILOT_HOME", &long_home)]),
            Path::new("/nonexistent"),
            false,
        )?;
        let len = daemon.socket.as_os_str().as_encoded_bytes().len();
        assert!(
            len <= river_pilot_core::instance::MACOS_SUN_PATH_MAX,
            "socket path {} ({len} bytes) exceeds sun_path limit",
            daemon.socket.display()
        );
        assert_ne!(daemon.socket, long_home.join("run/daemon.sock"));
        let si = single_instance_socket(&long_home);
        assert!(
            si.as_os_str().as_encoded_bytes().len()
                <= river_pilot_core::instance::MACOS_SUN_PATH_MAX
        );
        assert_ne!(daemon.socket, si);
        Ok(())
    }

    #[test]
    fn ensure_private_dir_refuses_symlinks_and_enforces_0700() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir()?;
        let uid = rustix::process::geteuid().as_raw();
        let target = root.path().join("target");
        fs_err::create_dir(&target)?;
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link)?;
        assert!(ensure_private_dir(&link, uid).is_err());

        let private = root.path().join("private");
        fs_err::create_dir(&private)?;
        fs_err::set_permissions(&private, std::fs::Permissions::from_mode(0o755))?;
        ensure_private_dir(&private, uid)?;
        assert_eq!(
            fs_err::symlink_metadata(&private)?.permissions().mode() & 0o7777,
            0o700
        );

        let real_sock = root.path().join("real.sock");
        fs_err::write(&real_sock, b"")?;
        let link_sock = root.path().join("link.sock");
        std::os::unix::fs::symlink(&real_sock, &link_sock)?;
        let err = verify_socket_path(&link_sock).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        let inst = root.path().join("instance");
        let explicit = root.path().join("explicit");
        let from_inst = Dirs::resolve(
            env(&[(river_pilot_core::instance::INSTANCE_HOME_ENV, &inst)]),
            Path::new("/nonexistent"),
            false,
        )?;
        assert_eq!(from_inst.root, inst.join("data"));
        let overridden = Dirs::resolve(
            env(&[
                ("RIVER_PILOT_HOME", &explicit),
                (river_pilot_core::instance::INSTANCE_HOME_ENV, &inst),
            ]),
            Path::new("/nonexistent"),
            false,
        )?;
        assert_eq!(overridden.root, explicit.join("data"));
        let data_overridden = Dirs::resolve(
            env(&[
                ("HOME", root.path()),
                ("RIVER_PILOT_DATA_DIR", &explicit),
                (river_pilot_core::instance::INSTANCE_HOME_ENV, &inst),
            ]),
            Path::new("/nonexistent"),
            false,
        )?;
        assert_eq!(data_overridden.root, explicit);
        Ok(())
    }
}
