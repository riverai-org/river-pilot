//! Windows counterpart to `tool_parent.rs`.
//!
//! Windows has no POSIX `kill $PPID` / `pkill -f` parent-chain signal hazard
//! and manages child process trees via Win32 Job Objects in `river-pilot-process`,
//! so tool commands do not need an intermediary Unix `setsid` / subreaper parent.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub const FLAG: &str = "--river-pilot-tool-parent";

pub fn run_or_enable() {}

pub fn set_program(_program: PathBuf) {}

pub fn program() -> Option<&'static Path> {
    None
}

pub fn wrap(_command: &mut tokio::process::Command, _argv: &[&OsStr]) {}

pub fn record(_pid: u32) {}

pub fn is_tool_session(_pid: i32) -> bool {
    false
}
