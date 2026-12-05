use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::{
    ffi::OsString,
    path::Path,
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::Result;
#[cfg(unix)]
use anyhow::{Context, bail};
use tokio::process::Command;
#[cfg(unix)]
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::OnceCell,
    time::timeout,
};
#[cfg(unix)]
use tracing::debug;

#[cfg(unix)]
static LOGIN_SHELL: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static SUBPROCESS_PATH: OnceCell<OsString> = OnceCell::const_new();
#[cfg(unix)]
const PATH_MARKER: &[u8] = b"\0RIVER_PILOT_PATH\0";

/// Resolve the login shell's PATH lazily for GUI-launched subprocesses.
/// On Windows, GUI processes inherit the user+system PATH directly.
pub fn enable_login_shell() {
    #[cfg(unix)]
    LOGIN_SHELL.store(true, Ordering::Release);
}

/// Build a subprocess, asynchronously resolving PATH when enabled for a GUI
/// launch: then named by the file found along that PATH
/// (`command_with_path`), whose PATH must not be set again after.
pub async fn command(program: impl AsRef<OsStr>) -> Result<Command> {
    Ok(command_with_path(
        program.as_ref(),
        subprocess_path().await?,
    ))
}

/// The login shell's PATH when that is enabled; `None` for the inherited
/// one.
async fn subprocess_path() -> Result<Option<&'static OsStr>> {
    #[cfg(unix)]
    {
        if !LOGIN_SHELL.load(Ordering::Acquire) {
            return Ok(None);
        }
        let path = SUBPROCESS_PATH
            .get_or_try_init(|| async {
                let shell = std::env::var_os("SHELL")
                    .context("SHELL is not set; cannot load the login shell PATH")?;
                let inherited = std::env::var_os("PATH").unwrap_or_default();
                let path =
                    resolve_path(Path::new(&shell), &inherited, Duration::from_secs(5)).await?;
                debug!(shell = ?shell, "loaded subprocess PATH");
                Ok::<_, anyhow::Error>(path)
            })
            .await?;
        Ok(Some(path.as_os_str()))
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

/// `program` with `path`, when there is one, as its PATH, named by the file
/// found along it (`river_pilot_process::program::find`), with `program` still
/// its `argv[0]`: std starts a command that sets PATH by posix_spawn only
/// when its program is a path, and by fork otherwise, which costs a large
/// process tens of milliseconds. Its PATH must not be set again after: the
/// program was found along this one.
fn command_with_path(program: &OsStr, path: Option<&OsStr>) -> Command {
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: environment::command's own constructor; each caller carries its own exception"
    )]
    let Some(path) = path else {
        return Command::new(program);
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "helper: environment::command's own constructor; each caller carries its own exception"
    )]
    let mut command = match river_pilot_process::program::find(program, path) {
        Some(found) => {
            #[cfg(unix)]
            {
                let mut command = Command::new(found);
                command.arg0(program);
                command
            }
            #[cfg(not(unix))]
            {
                Command::new(found)
            }
        }
        None => Command::new(program),
    };
    command.env("PATH", path);
    command
}

#[cfg(unix)]
async fn resolve_path(shell: &Path, inherited: &OsStr, deadline: Duration) -> Result<OsString> {
    if !shell.is_absolute() {
        bail!("Login shell path must be absolute: {}", shell.display());
    }
    // A group of its own, and a session of its own when River Pilot has a
    // terminal (`Grouped`): a startup file that asks the terminal
    // (`ssh-add`, `keychain`, a `read`) fails at once rather than stopping
    // the shell until the deadline, which a failed lookup would pay again
    // at every command. Its group goes with it (`Leftovers::Kill`): past the
    // deadline, or on an error, the shell is ended with everything it
    // started, killed until the group is empty, then reaped.
    let mut shell_command = Grouped::new(shell);
    shell_command
        .args(["-lc", "printf '\\0RIVER_PILOT_PATH\\0%s\\0' \"$PATH\""])
        .env("PATH", inherited)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = shell_command
        .spawn(Leftovers::Kill)
        .with_context(|| format!("starting login shell {} to load PATH", shell.display()))?;
    let stdout = child
        .take_stdout()
        .context("login shell stdout is not piped")?;
    let stderr = child
        .take_stderr()
        .context("login shell stderr is not piped")?;
    let output = timeout(deadline, async {
        tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .map_err(anyhow::Error::from)
                    .context("waiting for login shell")
            },
            read_output(stdout),
            read_output(stderr),
        )
    })
    .await;
    let output = match output {
        Ok(Ok(output)) => output,
        failed => {
            // The shell and what it started end before the error goes up.
            let _ = child.end().await;
            let (status, stdout, stderr) = failed
                .with_context(|| format!("login shell {} did not provide PATH within {deadline:?}; check shell startup files", shell.display()))?
                .with_context(|| format!("reading PATH from login shell {}", shell.display()))?;
            (status, stdout, stderr)
        }
    };
    let (status, stdout, stderr) = output;
    if !status.success() {
        bail!(
            "Login shell {} failed with {status} while loading PATH: {}",
            shell.display(),
            String::from_utf8_lossy(&stderr)
        );
    }
    let start = stdout
        .windows(PATH_MARKER.len())
        .rposition(|part| part == PATH_MARKER)
        .with_context(|| {
            format!(
                "login shell {} did not return the PATH marker",
                shell.display()
            )
        })?
        + PATH_MARKER.len();
    let tail = &stdout[start..];
    let end = tail
        .iter()
        .position(|byte| *byte == 0)
        .context("login shell returned an incomplete PATH")?;
    if end == 0 {
        bail!("Login shell {} returned an empty PATH", shell.display());
    }
    let shell_path = OsString::from_vec(tail[..end].to_vec());
    let mut directories = Vec::new();
    for directory in std::env::split_paths(&shell_path).chain(std::env::split_paths(inherited)) {
        if !directory.as_os_str().is_empty() && !directories.contains(&directory) {
            directories.push(directory);
        }
    }
    std::env::join_paths(directories).context("joining login shell and inherited PATH")
}

#[cfg(unix)]
async fn read_output(stream: impl AsyncRead + Unpin) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream.take(65_537).read_to_end(&mut bytes).await?;
    if bytes.len() > 65_536 {
        bail!("Login shell output exceeded 64 KiB while loading PATH; check shell startup files");
    }
    Ok(bytes)
}

pub use river_pilot_process::{
    Forwarding, GroupChild, GroupSignal, Grouped, Leftovers, Owned, SIGHUP, SIGINT, SIGKILL,
    SIGTERM, SpawnsForbidden, exit_unless_interrupted, forbid_spawns, forward_interrupts,
    kill_shared_leaders, may_spawn, own_group, signal_live_groups,
};

/// `program` in a process group of its own (`Grouped`), through the login
/// shell's PATH when that is enabled (`command`), named by the file found
/// along it (`Grouped::with_path`), whose PATH must not be set again after:
/// every git and gh River Pilot runs for itself that can await starts here.
pub async fn grouped(program: impl AsRef<OsStr>) -> Result<Grouped> {
    Ok(match subprocess_path().await? {
        Some(path) => Grouped::with_path(program, path),
        None => Grouped::new(program),
    })
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn script(path: &Path, body: &str) -> Result<()> {
        crate::fixture::executable(path, format!("#!/bin/sh\n{body}\n"))
    }

    #[tokio::test]
    async fn login_path_finds_programs_and_their_helpers_with_a_minimal_parent_path() -> Result<()>
    {
        if std::env::var_os("RIVER_PILOT_TEST_PATH_CHILD").is_some() {
            enable_login_shell();
            // Named by the file found along the login shell's PATH, so std
            // starts it by posix_spawn rather than fork.
            let mut probe = command("probe").await?;
            let program = Path::new(probe.as_std().get_program());
            assert!(
                program.is_absolute() && program.ends_with("probe"),
                "{program:?}"
            );
            let output = probe.output().await?;
            assert!(output.status.success());
            assert_eq!(output.stdout, b"resolved");
            let mut grouped = grouped("probe").await?;
            let program = Path::new(grouped.as_std_mut().get_program()).to_owned();
            assert!(
                program.is_absolute() && program.ends_with("probe"),
                "{program:?}"
            );
            let output = grouped.output(None, Leftovers::Kill).await?;
            assert!(output.status.success());
            assert_eq!(output.stdout, b"resolved");
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        let bin = root.path().join("tools with spaces");
        fs_err::create_dir(&bin)?;
        script(&bin.join("probe"), "exec helper")?;
        script(&bin.join("helper"), "printf resolved")?;
        let baseline = Command::new(bin.join("probe"))
            .env("PATH", "/usr/bin:/bin")
            .output()
            .await?;
        assert!(!baseline.status.success());
        let shell = root.path().join("shell");
        script(
            &shell,
            &format!(
                "printf 'startup noise\\n'; printf '\\0RIVER_PILOT_PATH\\0%s\\0' '{}:/usr/bin:/bin'",
                bin.display()
            ),
        )?;
        let path = resolve_path(
            &shell,
            OsStr::new("/usr/bin:/bin:/extra"),
            Duration::from_secs(2),
        )
        .await?;
        assert_eq!(
            std::env::split_paths(&path).collect::<Vec<_>>(),
            vec![bin, "/usr/bin".into(), "/bin".into(), "/extra".into()]
        );
        let output = timeout(Duration::from_secs(10), Command::new(std::env::current_exe()?)
            .args(["--exact", "environment::tests::login_path_finds_programs_and_their_helpers_with_a_minimal_parent_path", "--nocapture"])
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", shell)
            .env("RIVER_PILOT_TEST_PATH_CHILD", "1")
            .kill_on_drop(true)
            .output()).await??;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    /// A command named by the file found along the login shell's PATH keeps
    /// the name it was given as its `$0`.
    #[tokio::test]
    async fn a_found_program_keeps_its_name_as_its_zeroth_argument() -> Result<()> {
        let mut shell = command_with_path(OsStr::new("sh"), Some(OsStr::new("/bin:/usr/bin")));
        assert!(Path::new(shell.as_std().get_program()).is_absolute());
        let output = shell.args(["-c", "printf %s \"$0\""]).output().await?;
        assert_eq!(output.stdout, b"sh");
        Ok(())
    }

    #[tokio::test]
    async fn inherited_path_does_not_start_a_login_shell() -> Result<()> {
        if std::env::var_os("RIVER_PILOT_TEST_INHERITED_PATH_CHILD").is_some() {
            let output = command("probe").await?.output().await?;
            assert!(output.status.success());
            assert_eq!(output.stdout, b"inherited");
            return Ok(());
        }
        let root = tempfile::tempdir()?;
        script(&root.path().join("probe"), "printf inherited")?;
        let output = timeout(
            Duration::from_secs(2),
            Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "environment::tests::inherited_path_does_not_start_a_login_shell",
                    "--nocapture",
                ])
                .env("PATH", root.path())
                .env("SHELL", root.path().join("missing-shell"))
                .env("RIVER_PILOT_TEST_INHERITED_PATH_CHILD", "1")
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn login_path_skips_interactive_shell_startup() -> Result<()> {
        let root = tempfile::tempdir()?;
        let shell = root.path().join("shell");
        script(
            &shell,
            &format!(
                "export ZDOTDIR='{}'; exec /bin/zsh \"$@\"",
                root.path().display()
            ),
        )?;
        fs_err::write(
            root.path().join(".zprofile"),
            "export PATH=/login/tools:/usr/bin:/bin\n",
        )?;
        fs_err::write(
            root.path().join(".zshrc"),
            "touch \"$ZDOTDIR/interactive\"; sleep 30\n",
        )?;
        let path =
            resolve_path(&shell, OsStr::new("/usr/bin:/bin"), Duration::from_secs(2)).await?;
        assert!(std::env::split_paths(&path).any(|entry| entry == Path::new("/login/tools")));
        assert!(!root.path().join("interactive").exists());
        Ok(())
    }

    #[tokio::test]
    async fn shell_failure_and_missing_or_empty_path_are_errors() -> Result<()> {
        let root = tempfile::tempdir()?;
        let shell = root.path().join("shell");
        for body in [
            "printf broken >&2; exit 7",
            "printf banner",
            "head -c 131072 /dev/zero",
            "printf '\\0RIVER_PILOT_PATH\\0\\0'",
        ] {
            script(&shell, body)?;
            assert!(
                resolve_path(&shell, OsStr::new("/usr/bin:/bin"), Duration::from_secs(2))
                    .await
                    .is_err()
            );
        }
        Ok(())
    }

    /// The login shell runs in a session of its own (`own_group`): a
    /// startup file that asks the terminal fails at once, and the PATH comes
    /// back, even when River Pilot was started from a terminal. In a group of its
    /// own in the terminal's session it would be stopped until the deadline.
    #[test]
    fn a_startup_file_that_asks_the_terminal_does_not_stop_the_login_shell() -> Result<()> {
        const CASE: &str = "environment::tests::a_startup_file_that_asks_the_terminal_does_not_stop_the_login_shell";
        const IN_TERMINAL: &str = "RIVER_PILOT_TEST_LOGIN_SHELL_IN_TERMINAL";
        let deadline = Duration::from_secs(10);
        if std::env::var_os(IN_TERMINAL).is_some() {
            // Only meaningful with a controlling terminal here.
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/tty")
                .context("no controlling terminal")?;
            let root = tempfile::tempdir()?;
            let shell = root.path().join("shell");
            script(
                &shell,
                "read answer < /dev/tty; printf '\\0RIVER_PILOT_PATH\\0%s\\0' /login/tools",
            )?;
            let started = std::time::Instant::now();
            let path = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(resolve_path(&shell, OsStr::new("/usr/bin"), deadline))?;
            assert!(started.elapsed() < deadline / 2, "{:?}", started.elapsed());
            assert!(std::env::split_paths(&path).any(|entry| entry == Path::new("/login/tools")));
            return Ok(());
        }
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command
            .args(["--exact", CASE, "--nocapture"])
            .env(IN_TERMINAL, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let terminal = river_pilot_process::in_terminal(&mut command)?;
        let child = command.spawn()?;
        // Waited on until it exits; the test holds the terminal meanwhile.
        let (sender, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(child.wait_with_output());
        });
        let output = done
            .recv_timeout(deadline * 2)
            .context("the login shell lookup in a terminal never ended")??;
        drop(terminal);
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    #[tokio::test]
    async fn shell_startup_timeout_is_bounded() -> Result<()> {
        let root = tempfile::tempdir()?;
        let shell = root.path().join("shell");
        script(&shell, "sleep 30 & wait")?;
        let started = std::time::Instant::now();
        let result = resolve_path(
            &shell,
            OsStr::new("/usr/bin:/bin"),
            Duration::from_millis(50),
        )
        .await;
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        Ok(())
    }
}
