//! Windows counterpart to `isolation.rs`.
//!
//! Linux uses per-command `systemd --user` memory-limited cgroup scopes;
//! macOS and Windows have no systemd user manager and instead isolate child
//! process trees via `river-pilot-process` (Win32 Job Objects on Windows).

use std::{ffi::OsStr, path::PathBuf, sync::Arc};

use anyhow::Result;
use tokio::process::Command;

/// Placeholder isolation handle on Windows (`shared()` always returns `None`).
#[derive(Debug)]
pub struct Isolation;

impl Isolation {
    pub async fn command(&self, _program: &OsStr) -> Result<(Command, String)> {
        anyhow::bail!("systemd scope isolation is unavailable on Windows")
    }

    pub async fn oom_killed(&self, _unit: &str) -> Result<bool> {
        Ok(false)
    }

    pub fn oom_message(&self) -> String {
        String::new()
    }
}

/// Drop guard matching the Unix `ScopeGuard` API (unused when `shared()` is `None`).
pub struct ScopeGuard;

impl ScopeGuard {
    pub fn new(_isolation: Arc<Isolation>, _unit: String) -> Self {
        Self
    }

    pub fn disarm(&self) {}
}

/// Token permitting access to a service manager (no-op on Windows).
#[derive(Clone, Debug)]
pub struct Manager(());

/// Environment variable used by Unix isolation tests.
pub const TEST_HOME: &str = "RIVER_PILOT_TEST_HOME";

/// Where tool commands run for a daemon (`for_the_daemon` vs test `none`).
#[derive(Debug)]
pub struct ToolIsolation(Option<Manager>);

impl ToolIsolation {
    pub fn for_the_daemon() -> Self {
        Self(Some(Manager(())))
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn none() -> Self {
        Self(None)
    }

    pub fn into_manager(self) -> Option<Manager> {
        self.0
    }
}

pub fn init(_key: &str, _manager: Manager) -> Result<()> {
    Ok(())
}

pub fn shared() -> Option<Arc<Isolation>> {
    None
}

pub fn sweep_command_slices() {}

/// No-op on Windows (Linux uses this to register flavor-specific executable
/// and systemd unit names for cgroup scope cleanup).
pub fn register_flavor_programs(_programs: &[&'static str], _units: &[&'static str]) {}

pub fn user_runtime_dir() -> PathBuf {
    std::env::var_os("RIVER_PILOT_TEST_USER_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub fn sweep_dropin(_unit: &str) -> Result<PathBuf> {
    anyhow::bail!("systemd drop-ins are unavailable on Windows")
}
