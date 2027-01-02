#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]
use anyhow::{Result, anyhow, bail};

/// The machine that holds a thread's workspace: the one this core runs on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Machine;

pub struct Stat {
    pub exists: bool,
    pub is_dir: bool,
    pub size: u64,
}

impl Machine {
    /// Runs `program` in `cwd`; fails with its stderr on a nonzero exit.
    /// Its configuration's reading (`crate::credentials`) is `operation`'s.
    pub async fn run(
        &self,
        operation: &crate::credentials::Operation,
        program: &str,
        cwd: &str,
        args: &[&str],
    ) -> Result<String> {
        crate::workflow::run(operation, program, cwd, args).await
    }

    /// `run` within `limit` instead of the default 30 seconds.
    pub async fn run_within(
        &self,
        operation: &crate::credentials::Operation,
        limit: std::time::Duration,
        program: &str,
        cwd: &str,
        args: &[&str],
    ) -> Result<String> {
        crate::workflow::run_within(operation, limit, program, cwd, args).await
    }

    /// `run_within` with explicit environment variable overrides.
    pub(crate) async fn run_within_env(
        &self,
        operation: &crate::credentials::Operation,
        limit: std::time::Duration,
        program: &str,
        cwd: &str,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> Result<String> {
        crate::workflow::run_within_env(operation, limit, program, cwd, args, envs).await
    }

    pub async fn stat(&self, path: &str) -> Result<Stat> {
        Ok(match fs_err::metadata(expand_home(path)) {
            Ok(metadata) => Stat {
                exists: true,
                is_dir: metadata.is_dir(),
                size: metadata.len(),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Stat {
                exists: false,
                is_dir: false,
                size: 0,
            },
            Err(error) => return Err(error.into()),
        })
    }

    pub async fn create_dir_all(&self, path: &str) -> Result<()> {
        let path = expand_home(path);
        Ok(fs_err::create_dir_all(path)?)
    }

    /// The absolute form of `path`, which must be a directory. A leading
    /// `~` is this machine's home: an attached desktop types paths for the
    /// host, not for itself.
    pub async fn directory(&self, path: &str) -> Result<String> {
        let path = expand_home(path);
        let canonical =
            fs_err::canonicalize(&path).map_err(|error| directory_io_error(&path, error))?;
        let resolved = river_pilot_installer::ipc::strip_windows_verbatim(canonical)
            .to_string_lossy()
            .into_owned();
        let metadata =
            fs_err::metadata(&resolved).map_err(|error| directory_io_error(&path, error))?;
        if !metadata.is_dir() {
            bail!("Workspace is not a directory: {resolved}");
        }
        Ok(resolved)
    }

    pub fn label(&self, path: &str) -> String {
        path.to_owned()
    }
}

/// Turns user-actionable workspace lookup failures into plain refusals so
/// `errors::refusal` surfaces them instead of collapsing them into a store
/// error; unexpected I/O failures keep their `std::io::Error` cause.
fn directory_io_error(path: &str, error: std::io::Error) -> anyhow::Error {
    match error.kind() {
        std::io::ErrorKind::NotFound => anyhow!("opening workspace {path}: no such folder"),
        std::io::ErrorKind::PermissionDenied => {
            anyhow!("opening workspace {path}: permission denied")
        }
        std::io::ErrorKind::NotADirectory => anyhow!("Workspace is not a directory: {path}"),
        _ => anyhow::Error::new(error).context(format!("opening workspace {path}")),
    }
}

/// Whether `path` is `~` or `~/…` (or `~\…` on Windows): in the home of the machine that reads it.
pub fn names_home(path: &str) -> bool {
    #[cfg(windows)]
    {
        path == "~" || path.starts_with("~/") || path.starts_with(r"~\")
    }
    #[cfg(not(windows))]
    {
        path == "~" || path.starts_with("~/")
    }
}

/// This machine's home directory, when set and non-empty (`$HOME` on Unix,
/// `USERPROFILE` / `HOMEDRIVE`+`HOMEPATH` / `HOME` on Windows).
pub fn home_dir() -> Option<String> {
    #[cfg(unix)]
    {
        std::env::var("HOME").ok().filter(|home| !home.is_empty())
    }
    #[cfg(windows)]
    {
        let home = crate::instance::home_dir();
        let text = home.to_string_lossy().into_owned();
        (!text.is_empty()).then_some(text)
    }
}

/// `~` and `~/…` as this machine's home directory; any other path as is.
pub fn expand_home(path: &str) -> String {
    if !names_home(path) {
        return path.to_owned();
    }
    match home_dir() {
        Some(home) => format!("{home}{}", &path[1..]),
        None => path.to_owned(),
    }
}

#[cfg(test)]
mod expand_home_tests {
    use super::expand_home;

    #[test]
    fn tilde_is_home_and_nothing_else_changes() {
        let home = super::home_dir().unwrap();
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("~/code/webapp"), format!("{home}/code/webapp"));
        assert_eq!(expand_home("~ada/code"), "~ada/code");
        assert_eq!(expand_home("/abs/path"), "/abs/path");
        assert_eq!(expand_home("rel/~/x"), "rel/~/x");
    }
}
