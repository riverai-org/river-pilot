use std::path::Path;
#[cfg(unix)]
use std::{
    io::{Read, Write},
    process::Stdio,
};

#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, ensure};

#[cfg(all(test, unix))]
#[path = "fixture_tests.rs"]
mod tests;

/// The variables that point River Pilot at state other than a test's own: a
/// profile (`RIVER_PILOT_HOME`, which outranks every directory below), the data
/// and config directories, the daemon binaries, a dev build's folders, and
/// the program a window links through. A test that builds a root of its own
/// removes them first, from its process (`unset_profile`) and from every
/// command it starts (`without_profile`), then sets the directories it
/// means; the shell of a test machine unsets them too
/// (`unset_profile_shell`).
pub const PROFILE_VARIABLES: &[&str] = &[
    "RIVER_PILOT_HOME",
    "RIVER_PILOT_DATA_DIR",
    "RIVER_PILOT_CONFIG_DIR",
    "RIVER_PILOT_DAEMON_DIR",
    "RIVER_PILOT_DEV",
    "RIVER_PILOT_HUB_COMMAND",
    "RIVER_PILOT_INSTANCE_ID",
    "RIVER_PILOT_INSTANCE_NAME",
    "RIVER_PILOT_INSTANCE_HOME",
];

/// Removes `PROFILE_VARIABLES` from this process.
///
/// # Safety
///
/// As `std::env::remove_var`: no other thread may read the environment
/// while it runs. Call it before the test sets its own directories.
pub unsafe fn unset_profile() {
    for name in PROFILE_VARIABLES {
        // SAFETY: the caller's.
        unsafe { std::env::remove_var(name) };
    }
}

/// `command` without `PROFILE_VARIABLES`, whatever this process has: give
/// it the directories it should use after this.
pub fn without_profile(command: &mut std::process::Command) -> &mut std::process::Command {
    for name in PROFILE_VARIABLES {
        command.env_remove(name);
    }
    command
}

/// Shell that unsets `PROFILE_VARIABLES`.
pub fn unset_profile_shell() -> String {
    format!("unset {}", PROFILE_VARIABLES.join(" "))
}

/// Shell for the top of a stand-in for ssh. River Pilot runs `ssh -G` before each
/// ssh to read the destination's `ConnectTimeout`
/// (`river_pilot_core::ssh::options`); this answers it as ssh does for a
/// configuration that sets none, and runs nothing else for it.
pub const SSH_SETTINGS: &str = "for river_pilot_arg; do if [ \"$river_pilot_arg\" = -G ]; then echo 'connecttimeout none'; exit 0; fi; done\n";

/// Writes the executable test fixture `path` through a child `sh`, so the
/// calling process never holds a writable descriptor to it. A child that
/// another thread is spawning keeps a copy of every descriptor until its
/// exec, and exec of a file still open for writing fails with ETXTBSY.
///
/// When the writer stops reading, as `cat` does when the disk fills, the
/// write here ends with a broken pipe; the writer's own error, which says
/// why, is what the failure reports.
pub fn executable(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    #[cfg(windows)]
    {
        fs_err::write(path, contents.as_ref())?;
        Ok(())
    }
    #[cfg(unix)]
    {
        // In a process group of its own, killed and reaped with it.
        let mut writer = river_pilot_process::Grouped::new("/bin/sh");
        writer
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "fixture"])
            .arg(path)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped());
        let mut writer = writer
            .spawn_owned(river_pilot_process::Leftovers::Kill)
            .with_context(|| format!("starting the writer for {}", path.display()))?;
        // Its input closes at the end of this statement, so it sees the end.
        let written = writer
            .take_stdin()
            .context("the fixture writer's stdin is not piped")?
            .write_all(contents.as_ref());
        let mut stderr = Vec::new();
        if let Some(mut pipe) = writer.take_stderr() {
            pipe.read_to_end(&mut stderr)
                .with_context(|| format!("reading the writer's errors for {}", path.display()))?;
        }
        // Reaped only once it has exited, as `Owned::reap` needs: the end of its
        // errors comes with it, but its exit is what the reap waits on.
        writer.wait_exited()?;
        let status = writer.reap()?;
        let sent = match &written {
            Ok(()) => String::new(),
            Err(error) => format!(" (sending it the contents: {error})"),
        };
        ensure!(
            status.success() && written.is_ok(),
            "writing executable fixture {} failed ({}): {}{sent}",
            path.display(),
            status,
            String::from_utf8_lossy(&stderr).trim()
        );
        Ok(())
    }
}

/// The login shells a command River Pilot sends over ssh must run under, as sshd
/// runs it: `<shell> -c <command>` (`river_pilot_core::ssh::remote`). A test runs
/// it under each one installed (`login_shells`).
pub const LOGIN_SHELLS: [&str; 11] = [
    "sh", "dash", "bash", "zsh", "ksh", "mksh", "fish", "csh", "tcsh", "nu", "elvish",
];

/// The variable that names, comma-separated, the `LOGIN_SHELLS` a run has
/// installed on purpose, as CI does: one of them missing fails the test
/// rather than skipping it.
pub const REQUIRED_LOGIN_SHELLS: &str = "RIVER_PILOT_TEST_LOGIN_SHELLS";

/// Each of `LOGIN_SHELLS` installed on `PATH`, with its path. One that is
/// not is skipped and said so on stderr, unless `REQUIRED_LOGIN_SHELLS`
/// names it: then it fails, as does a name there that is not a login shell.
pub fn login_shells() -> Result<Vec<(&'static str, std::path::PathBuf)>> {
    let required = std::env::var(REQUIRED_LOGIN_SHELLS).unwrap_or_default();
    let required: Vec<&str> = required
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if let Some(unknown) = required.iter().find(|name| !LOGIN_SHELLS.contains(name)) {
        anyhow::bail!(
            "{REQUIRED_LOGIN_SHELLS} names {unknown:?}, which is none of {LOGIN_SHELLS:?}"
        );
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut found = Vec::new();
    for name in LOGIN_SHELLS {
        let program = std::env::split_paths(&path)
            .map(|folder| folder.join(name))
            .find(|program| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    program
                        .metadata()
                        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                }
                #[cfg(not(unix))]
                {
                    program.metadata().is_ok_and(|meta| meta.is_file())
                }
            });
        match program {
            Some(program) => found.push((name, program)),
            None => {
                ensure!(
                    !required.contains(&name),
                    "{name} is not on PATH, and {REQUIRED_LOGIN_SHELLS} says this run has it"
                );
                eprintln!("skipped under {name}: it is not installed (not on PATH)");
            }
        }
    }
    Ok(found)
}

/// The service-manager programs a test machine must never reach on the
/// machine running the test: its `systemctl --user` stops and signals the
/// user's own daemon, and `systemd-run` and `launchctl` start units there.
pub const SERVICE_MANAGERS: [&str; 5] = [
    "systemctl",
    "systemd-run",
    "launchctl",
    "loginctl",
    "busctl",
];

/// Writes into `bin` a stand-in for each of `SERVICE_MANAGERS` that answers
/// as a machine without a user manager does, so what a test starts falls
/// back to running without one, and records each call (where it would have
/// looked, `XDG_RUNTIME_DIR`, then its arguments) as a line of `calls`.
pub fn service_manager_stand_ins(bin: &Path, calls: &Path) -> Result<()> {
    fs_err::create_dir_all(bin)?;
    for program in SERVICE_MANAGERS {
        executable(
            &bin.join(program),
            format!(
                "#!/bin/sh\nprintf '%s|%s|%s\\n' '{program}' \"${{XDG_RUNTIME_DIR-unset}}\" \"$*\" >> '{}'\necho 'Failed to connect to bus: No such file or directory (a test machine has no user manager)' >&2\nexit 1\n",
                calls.display()
            ),
        )?;
    }
    Ok(())
}

/// Shell that seals a test machine whose files all lie under `root` before
/// anything runs in it, and refuses to run (exit 97) when something still
/// points outside: `HOME`, the runtime directory a session has or falls back
/// to (`XDG_RUNTIME_DIR`, `RIVER_PILOT_TEST_USER_RUNTIME_DIR`), the session bus
/// that reaches this machine's user manager whatever the runtime directory,
/// a profile (`RIVER_PILOT_HOME`, which outranks every other directory), and the
/// `systemctl` on `PATH`. Run it after the session's own settings.
pub fn refuse_unsealed(root: &Path) -> String {
    format!(
        r#"river_pilot_root='{root}'
river_pilot_refuse() {{ echo "test machine: refusing to run: $1 (it would reach this machine's own daemon or user manager)" >&2; exit 97; }}
case "$HOME/" in "$river_pilot_root"/*) ;; *) river_pilot_refuse "HOME=$HOME is outside $river_pilot_root";; esac
if [ -n "${{XDG_RUNTIME_DIR+x}}" ]; then case "$XDG_RUNTIME_DIR/" in "$river_pilot_root"/*) ;; *) river_pilot_refuse "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR is outside $river_pilot_root";; esac; fi
case "${{RIVER_PILOT_TEST_USER_RUNTIME_DIR:-}}/" in "$river_pilot_root"/*) ;; *) river_pilot_refuse "RIVER_PILOT_TEST_USER_RUNTIME_DIR=${{RIVER_PILOT_TEST_USER_RUNTIME_DIR:-}} is outside $river_pilot_root";; esac
[ -z "${{DBUS_SESSION_BUS_ADDRESS+x}}" ] || river_pilot_refuse "DBUS_SESSION_BUS_ADDRESS is set"
[ -z "${{RIVER_PILOT_HOME+x}}" ] || river_pilot_refuse "RIVER_PILOT_HOME=$RIVER_PILOT_HOME is set"
case "$(command -v systemctl 2>/dev/null || echo none)" in "$river_pilot_root"/*|none) ;; *) river_pilot_refuse "systemctl is $(command -v systemctl)";; esac
unset river_pilot_root
"#,
        root = root.display()
    )
}
