//! End-to-end process tests for side-by-side renamed River Pilot instances.
//!
//! Spawns the real compiled `river-pilot` desktop binary under isolated temp `$HOME`
//! directories to verify default-name compatibility, renamed-instance detection,
//! collision-free slugs, macOS 104-byte socket bounds, explicit `RIVER_PILOT_HOME`
//! precedence, and simultaneous isolated daemons with clean independent shutdown.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Places a runnable copy of the compiled `river-pilot` binary at `destination`
/// (hard-linked when on the same filesystem, copied otherwise).
fn install_binary(destination: &Path) {
    let source = Path::new(env!("CARGO_BIN_EXE_river-pilot"));
    fs_err::create_dir_all(destination.parent().unwrap()).unwrap();
    if fs_err::hard_link(source, destination).is_err() {
        fs_err::copy(source, destination).unwrap();
    }
}

/// Creates a runnable app path for `name` inside `dir`:
/// - macOS: `<dir>/<name>.app/Contents/MacOS/river-pilot` with `Info.plist` (`CFBundleName = "River Pilot"`)
/// - Linux: `<dir>/<name>`
fn make_instance_exe(dir: &Path, name: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        let bundle = dir.join(format!("{name}.app"));
        let contents = bundle.join("Contents");
        let exe = contents.join("MacOS/river-pilot");
        fs_err::create_dir_all(exe.parent().unwrap()).unwrap();
        fs_err::write(
            contents.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>River Pilot</string>
    <key>CFBundleIdentifier</key>
    <string>ai.river.pilot</string>
    <key>CFBundleExecutable</key>
    <string>river-pilot</string>
</dict>
</plist>
"#,
        )
        .unwrap();
        install_binary(&exe);
        exe
    } else {
        let exe = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        install_binary(&exe);
        exe
    }
}

fn default_data_dir(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("AppData").join("Local").join("river-pilot")
    } else {
        home.join(".local/share/river-pilot")
    }
}

fn instances_base_dir(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("AppData")
            .join("Local")
            .join("river-pilot-instances")
    } else {
        home.join(".local/share/river-pilot-instances")
    }
}

fn default_config_dir(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("AppData").join("Roaming").join("river-pilot")
    } else {
        home.join(".config/river-pilot")
    }
}

fn isolated_cmd(exe: &Path, home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(exe);
    river_pilot_harness::fixture::without_profile(&mut cmd);
    cmd.args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", home.join("AppData").join("Local"))
        .env("APPDATA", home.join("AppData").join("Roaming"))
        .env("RIVER_PILOT_TEST_MODE", "1")
        .env("RIVER_PILOT_TEST_HOME", home)
        .env("RIVER_PILOT_TEST_USER_RUNTIME_DIR", home.join("no-runtime"))
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("APPIMAGE");
    cmd
}

fn run_json(mut cmd: Command) -> Value {
    let output: Output = cmd.output().expect("running river-pilot binary");
    assert!(
        output.status.success(),
        "command failed ({}): stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON ({error}): stdout={}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

/// Ensures any daemon started by a test is stopped even on assertion failure.
struct StopOnDrop {
    exe: PathBuf,
    home: PathBuf,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = isolated_cmd(&self.exe, &self.home, &["daemon", "stop"]).output();
    }
}

/// SHA-256 digest of every regular file under `dir` (sorted by relative path).
/// When `skip_sqlite_wal_files` is true, skips SQLite database files whose
/// background startup WAL checkpoints/read marks (`threads.sqlite*`) can settle
/// asynchronously while the daemon is live.
fn tree_digests(dir: &Path, skip_sqlite_wal_files: bool) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    if !dir.exists() {
        return out;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs_err::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs_err::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                if skip_sqlite_wal_files
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("threads.sqlite"))
                {
                    continue;
                }
                let rel = path.strip_prefix(dir).unwrap().to_path_buf();
                let bytes = fs_err::read(&path).unwrap_or_default();
                out.insert(rel, Sha256::digest(&bytes).to_vec());
            }
        }
    }
    out
}

#[test]
fn default_and_renamed_instances_resolve_isolated_dirs_and_respect_explicit_river_pilot_home() {
    let sandbox = tempfile::tempdir().unwrap();
    let apps = sandbox.path().join("apps");
    let home = sandbox.path().join("home");
    fs_err::create_dir_all(&home).unwrap();

    let default_name = if cfg!(target_os = "macos") {
        "River Pilot"
    } else {
        "river-pilot"
    };
    let default_exe = make_instance_exe(&apps, default_name);
    let test_exe = make_instance_exe(&apps, "River Pilot Test");
    let space_exe = make_instance_exe(&apps, "River Pilot 1");
    let dash_exe = make_instance_exe(&apps, "River-Pilot-1");

    let default_dirs = run_json(isolated_cmd(&default_exe, &home, &["daemon", "dirs"]));
    let test_dirs = run_json(isolated_cmd(&test_exe, &home, &["daemon", "dirs"]));
    let space_dirs = run_json(isolated_cmd(&space_exe, &home, &["daemon", "dirs"]));
    let dash_dirs = run_json(isolated_cmd(&dash_exe, &home, &["daemon", "dirs"]));

    // Default keeps the standard data layout untouched.
    assert_eq!(
        Path::new(default_dirs["root"].as_str().unwrap()),
        default_data_dir(&home)
    );

    // Case-insensitive macOS default name (`river-pilot.app`) stays default too.
    #[cfg(target_os = "macos")]
    {
        let lower_dir = sandbox.path().join("lower");
        let lower_exe = make_instance_exe(&lower_dir, "river-pilot");
        let lower_dirs = run_json(isolated_cmd(&lower_exe, &home, &["daemon", "dirs"]));
        assert_eq!(lower_dirs["root"], default_dirs["root"]);
        assert_eq!(lower_dirs["socket"], default_dirs["socket"]);
    }

    // Renamed instances isolate under `<data_base>/river-pilot-instances/<id>/data`
    // and never collide with default or with each other (`River Pilot 1` vs `River-Pilot-1`).
    let test_root = Path::new(test_dirs["root"].as_str().unwrap());
    let space_root = Path::new(space_dirs["root"].as_str().unwrap());
    let dash_root = Path::new(dash_dirs["root"].as_str().unwrap());
    assert!(
        test_root.starts_with(instances_base_dir(&home)),
        "unexpected test_root: {}",
        test_root.display()
    );
    assert_ne!(test_root, default_data_dir(&home));
    assert_ne!(
        space_root, dash_root,
        "River Pilot 1 and River-Pilot-1 must not collide"
    );
    assert_ne!(
        space_dirs["socket"], dash_dirs["socket"],
        "River Pilot 1 and River-Pilot-1 sockets must not collide"
    );

    // Linux $APPIMAGE override detects renamed AppImage stems even when the
    // inner binary is named `river-pilot`.
    #[cfg(target_os = "linux")]
    {
        let mut appimage_cmd = isolated_cmd(&default_exe, &home, &["daemon", "dirs"]);
        appimage_cmd.env("APPIMAGE", "/tmp/downloads/River-Pilot-AppImg.AppImage");
        let appimage_dirs = run_json(appimage_cmd);
        let appimage_root = Path::new(appimage_dirs["root"].as_str().unwrap());
        assert!(
            appimage_root.starts_with(home.join(".local/share/river-pilot-instances")),
            "AppImage should isolate: {}",
            appimage_root.display()
        );
        assert_ne!(appimage_root, test_root);

        // Default-named AppImage stays default.
        let mut default_appimage = isolated_cmd(&default_exe, &home, &["daemon", "dirs"]);
        default_appimage.env("APPIMAGE", "/tmp/downloads/River-Pilot.AppImage");
        let default_appimage_dirs = run_json(default_appimage);
        assert_eq!(default_appimage_dirs["root"], default_dirs["root"]);
    }

    // Long $HOME + 100+ char renamed instance name still produces a socket
    // strictly within macOS's 104-byte sockaddr_un.sun_path limit on Unix
    // (Windows Named Pipes hash the path into a fixed 57-byte pipe name).
    #[cfg(unix)]
    {
        let long_home = sandbox
            .path()
            .join("very-long-home-directory-for-sun-path-check-0123456789")
            .join("nested-home-segment-0123456789");
        fs_err::create_dir_all(&long_home).unwrap();
        let long_name = format!("River Pilot {}", "LongSideBySideName".repeat(6));
        assert!(long_name.len() > 100);
        let long_exe = make_instance_exe(&apps, &long_name);
        let long_dirs = run_json(isolated_cmd(&long_exe, &long_home, &["daemon", "dirs"]));
        let long_socket = long_dirs["socket"].as_str().unwrap();
        assert!(
            long_socket.len() <= river_pilot_core::instance::MACOS_SUN_PATH_MAX,
            "socket {long_socket} ({} bytes) exceeds 103-byte sun_path limit",
            long_socket.len()
        );
    }

    // Explicit RIVER_PILOT_HOME ALWAYS takes precedence over renamed auto-isolation.
    let explicit = sandbox.path().join("explicit-profile");
    let mut explicit_cmd = isolated_cmd(&test_exe, &home, &["daemon", "dirs"]);
    explicit_cmd.env("RIVER_PILOT_HOME", &explicit);
    let explicit_dirs = run_json(explicit_cmd);
    assert_eq!(
        Path::new(explicit_dirs["root"].as_str().unwrap()),
        explicit.join("data")
    );

    // Explicit RIVER_PILOT_DATA_DIR also takes precedence over RIVER_PILOT_INSTANCE_HOME.
    let explicit_data = sandbox.path().join("explicit-data");
    let mut data_cmd = isolated_cmd(&test_exe, &home, &["daemon", "dirs"]);
    data_cmd.env("RIVER_PILOT_DATA_DIR", &explicit_data);
    let data_dirs = run_json(data_cmd);
    assert_eq!(
        Path::new(data_dirs["root"].as_str().unwrap()),
        explicit_data
    );

    // Explicit RIVER_PILOT_HUB_COMMAND prevents auto-exporting RIVER_PILOT_INSTANCE_HOME.
    let mut hub_cmd = isolated_cmd(&test_exe, &home, &["daemon", "dirs"]);
    hub_cmd.env("RIVER_PILOT_HUB_COMMAND", "echo stub");
    let hub_dirs = run_json(hub_cmd);
    assert_eq!(
        Path::new(hub_dirs["root"].as_str().unwrap()),
        default_data_dir(&home),
        "RIVER_PILOT_HUB_COMMAND must prevent RIVER_PILOT_INSTANCE_HOME override"
    );

    // Inheriting RIVER_PILOT_INSTANCE_* from one renamed instance must never hijack
    // a differently renamed binary when launched.
    let inherited_home = test_root.parent().unwrap();
    let mut other_with_inherited = isolated_cmd(&space_exe, &home, &["daemon", "dirs"]);
    other_with_inherited
        .env(
            river_pilot_core::instance::INSTANCE_ID_ENV,
            "river-pilot-test-460156cd",
        )
        .env(
            river_pilot_core::instance::INSTANCE_NAME_ENV,
            "River Pilot Test",
        )
        .env(
            river_pilot_core::instance::INSTANCE_HOME_ENV,
            inherited_home,
        );
    let other_dirs = run_json(other_with_inherited);
    assert_eq!(
        Path::new(other_dirs["root"].as_str().unwrap()),
        space_root,
        "a differently renamed binary must replace inherited RIVER_PILOT_INSTANCE_HOME"
    );
}

#[test]
fn default_and_renamed_daemons_run_simultaneously_without_conflict() {
    let sandbox = tempfile::tempdir().unwrap();
    let apps = sandbox.path().join("apps");
    let home = sandbox.path().join("home");
    fs_err::create_dir_all(&home).unwrap();

    let default_name = if cfg!(target_os = "macos") {
        "River Pilot"
    } else {
        "river-pilot"
    };
    let default_exe = make_instance_exe(&apps, default_name);
    let renamed_exe = make_instance_exe(&apps, "River Pilot Test");

    // Seed an identifiable config file for the default instance.
    let default_cfg_dir = default_config_dir(&home);
    fs_err::create_dir_all(&default_cfg_dir).unwrap();
    fs_err::write(
        default_cfg_dir.join("config.toml"),
        "defaultEffort = \"low\"\n",
    )
    .unwrap();

    let _stop_default = StopOnDrop {
        exe: default_exe.clone(),
        home: home.clone(),
    };
    let _stop_renamed = StopOnDrop {
        exe: renamed_exe.clone(),
        home: home.clone(),
    };

    // Start both daemons simultaneously under the same $HOME.
    let default_start = run_json(isolated_cmd(&default_exe, &home, &["daemon", "start"]));
    let renamed_start = run_json(isolated_cmd(&renamed_exe, &home, &["daemon", "start"]));

    assert_eq!(default_start["running"], true, "{default_start}");
    assert_eq!(renamed_start["running"], true, "{renamed_start}");

    let default_pid = default_start["pid"].as_u64().unwrap();
    let renamed_pid = renamed_start["pid"].as_u64().unwrap();
    assert_ne!(default_pid, renamed_pid, "must run distinct daemon PIDs");
    assert_ne!(
        default_start["host"], renamed_start["host"],
        "must have distinct daemon host identities"
    );
    assert!(
        renamed_start["name"]
            .as_str()
            .is_some_and(|name| name.contains("(River Pilot Test)")),
        "renamed daemon name should include display name: {renamed_start}"
    );
    assert!(
        !default_start["name"]
            .as_str()
            .unwrap_or_default()
            .contains("(River Pilot Test)"),
        "default daemon name must stay unchanged: {default_start}"
    );

    let default_cfg_before = tree_digests(&default_cfg_dir, false);
    let default_data_before = tree_digests(&default_data_dir(&home), true);

    // Create a thread AND change settings in the renamed daemon through its
    // live control socket, and verify the default daemon sees 0 threads while
    // its config and data stay byte-identical.
    let renamed_dirs = run_json(isolated_cmd(&renamed_exe, &home, &["daemon", "dirs"]));
    let renamed_socket = Path::new(renamed_dirs["socket"].as_str().unwrap());
    let renamed_client_dirs = river_pilot_daemon::Dirs {
        root: PathBuf::from(renamed_dirs["root"].as_str().unwrap()),
        config: PathBuf::new(),
        hosts: PathBuf::new(),
        state: PathBuf::new(),
        socket: renamed_socket.to_path_buf(),
    };
    let created = river_pilot_daemon::control::session_call(
        &renamed_client_dirs,
        serde_json::json!({
            "request": "workflow",
            "threadId": uuid::Uuid::new_v4().to_string(),
            "operation": "create",
            "input": {
                "title": "Renamed-only thread",
                "cwd": sandbox.path(),
            },
        }),
        "creating a thread in renamed instance",
        std::time::Duration::from_secs(10),
    )
    .expect("create thread in renamed daemon");
    assert_eq!(created["title"], "Renamed-only thread");

    let updated_cfg = river_pilot_daemon::control::session_call(
        &renamed_client_dirs,
        serde_json::json!({
            "request": "act",
            "action": {
                "action": "set_config",
                "patch": { "defaultEffort": "high" },
            },
        }),
        "changing settings in renamed instance",
        std::time::Duration::from_secs(10),
    )
    .expect("set_config in renamed daemon");
    assert!(updated_cfg.is_null(), "expected null ack: {updated_cfg}");

    assert_eq!(
        tree_digests(&default_cfg_dir, false),
        default_cfg_before,
        "default config must remain byte-identical"
    );
    assert_eq!(
        tree_digests(&default_data_dir(&home), true),
        default_data_before,
        "default data metadata/identity files must remain byte-identical"
    );
    assert_eq!(
        fs_err::read_to_string(default_cfg_dir.join("config.toml")).unwrap(),
        "defaultEffort = \"low\"\n"
    );

    let default_status_mid = run_json(isolated_cmd(&default_exe, &home, &["daemon", "status"]));
    let renamed_status_mid = run_json(isolated_cmd(&renamed_exe, &home, &["daemon", "status"]));
    assert_eq!(default_status_mid["threads"]["total"], 0);
    assert_eq!(renamed_status_mid["threads"]["total"], 1);

    let renamed_profile = Path::new(renamed_dirs["root"].as_str().unwrap())
        .parent()
        .unwrap();
    let renamed_cfg_text = fs_err::read_to_string(renamed_profile.join("config/config.toml"))
        .expect("renamed config written");
    assert!(
        renamed_cfg_text.contains("high"),
        "expected renamed config to save defaultEffort=high: {renamed_cfg_text}"
    );

    // Stop the renamed instance's daemon and prove it shuts down cleanly while
    // the default daemon stays alive with the exact same PID.
    let stopped = run_json(isolated_cmd(&renamed_exe, &home, &["daemon", "stop"]));
    assert_eq!(stopped["running"], false, "{stopped}");
    assert_eq!(stopped["stopped"], true, "{stopped}");

    let renamed_after = run_json(isolated_cmd(&renamed_exe, &home, &["daemon", "status"]));
    assert_eq!(renamed_after["running"], false, "{renamed_after}");

    let default_after = run_json(isolated_cmd(&default_exe, &home, &["daemon", "status"]));
    assert_eq!(default_after["running"], true, "{default_after}");
    assert_eq!(default_after["pid"].as_u64(), Some(default_pid));
}

#[test]
fn long_home_and_long_renamed_app_binds_and_stops_cleanly() {
    let sandbox = tempfile::tempdir().unwrap();
    let apps = sandbox.path().join("apps");
    let long_home = sandbox
        .path()
        .join("very-long-home-directory-for-live-socket-bind-0123456789")
        .join("nested-home-segment-0123456789");
    fs_err::create_dir_all(&long_home).unwrap();

    let long_name = format!("River Pilot {}", "LongLiveSocketCheck".repeat(6));
    assert!(long_name.len() > 110);
    let long_exe = make_instance_exe(&apps, &long_name);
    let _stop = StopOnDrop {
        exe: long_exe.clone(),
        home: long_home.clone(),
    };

    let dirs = run_json(isolated_cmd(&long_exe, &long_home, &["daemon", "dirs"]));
    let socket = dirs["socket"].as_str().unwrap();
    #[cfg(unix)]
    assert!(
        socket.len() <= river_pilot_core::instance::MACOS_SUN_PATH_MAX,
        "socket {socket} ({} bytes) exceeds 103-byte sun_path limit",
        socket.len()
    );
    #[cfg(windows)]
    {
        let pipe = river_pilot_installer::ipc::pipe_name_for_path(Path::new(socket));
        assert!(
            pipe.len() <= 256,
            "pipe {pipe} ({} bytes) exceeds 256-byte Windows pipe name limit",
            pipe.len()
        );
    }

    let started = run_json(isolated_cmd(&long_exe, &long_home, &["daemon", "start"]));
    assert_eq!(started["running"], true, "{started}");

    let stopped = run_json(isolated_cmd(&long_exe, &long_home, &["daemon", "stop"]));
    assert_eq!(stopped["running"], false, "{stopped}");
    assert_eq!(stopped["stopped"], true, "{stopped}");
}
