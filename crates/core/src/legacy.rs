use anyhow::{Result, bail};
use serde_json::Value;

pub(crate) fn is_windows_local_path(cwd: &str) -> bool {
    // Verbatim Windows paths: `\\?\C:\...` or `\\?\UNC\server\share...`
    if let Some(rest) = cwd.strip_prefix(r"\\?\UNC\") {
        return has_unc_server_and_share(rest);
    }
    if let Some(rest) = cwd.strip_prefix(r"\\?\") {
        return has_windows_drive_root(rest);
    }
    // Standard UNC path: `\\server\share` (non-empty server without `:` + non-empty share).
    if let Some(rest) = cwd.strip_prefix(r"\\") {
        return has_unc_server_and_share(rest);
    }
    // Drive-rooted path: `C:\...` or `C:/...` (rejects drive-relative `C:` or `C:foo`).
    has_windows_drive_root(cwd)
}

fn has_windows_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn has_unc_server_and_share(rest: &str) -> bool {
    let Some((server, tail)) = rest.split_once('\\') else {
        return false;
    };
    if server.is_empty() || server.contains(':') || server.contains('/') {
        return false;
    }
    let share = tail.split('\\').next().unwrap_or("");
    !share.is_empty() && !share.contains(':')
}

/// A working directory from a build with per-thread ssh remotes:
/// `<remote>:<path>`. Every path here is local, so such a directory is
/// refused rather than read as the local path after the colon.
pub fn reject_remote_cwd(cwd: &str) -> Result<()> {
    if !cwd.starts_with('/')
        && !is_windows_local_path(cwd)
        && let Some((remote, _)) = cwd.split_once(':')
    {
        bail!(
            "{cwd} is on {remote}, which this River Pilot no longer reaches over ssh; change the thread's workspace to a folder on this machine, or attach River Pilot to {remote}"
        );
    }
    Ok(())
}

/// A thread an earlier build ran over ssh: its `cwd` is on that machine,
/// so nothing here may act on it as a local path until the user rebinds
/// the workspace, which clears the marker.
pub fn require_local(thread: &crate::model::Thread, what: &str) -> Result<()> {
    if let Some(remote) = &thread.remote {
        bail!(
            "{what} needs a workspace on this machine, but {} ran on {remote} over ssh in an earlier River Pilot; change its workspace to a folder here first",
            thread.title
        );
    }
    Ok(())
}

/// A workflow input from an earlier client or a saved setup intent that
/// still names a `remote`. Honouring the paths while ignoring the host would
/// run the work on the wrong machine, so the request is refused outright.
pub fn reject_remote_input(input: &Value, what: &str) -> Result<()> {
    if let Some(remote) = input.get("remote").and_then(Value::as_str)
        && !remote.is_empty()
    {
        bail!(
            "{what} asked for ssh remote {remote}, which this River Pilot no longer supports; use a folder on this machine, or attach River Pilot to {remote}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn windows_local_path_accepts_rooted_and_unc_and_rejects_drive_relative_or_malformed_unc() {
        for valid in [
            r"C:\Users\ada\repo",
            "C:/Users/ada/repo",
            r"\\server\share",
            r"\\server\share\dir",
            r"\\?\C:\Users\ada\repo",
            r"\\?\UNC\server\share\repo",
        ] {
            assert!(is_windows_local_path(valid), "expected valid: {valid}");
            assert!(reject_remote_cwd(valid).is_ok(), "should accept {valid}");
        }
        for invalid in [
            "C:",
            "C:relative",
            r"\\",
            r"\\server",
            r"\\server\",
            r"\\host:path\share",
            "box:/home/ada/repo",
        ] {
            assert!(
                !is_windows_local_path(invalid),
                "expected invalid Windows local path: {invalid}"
            );
        }
        assert!(reject_remote_cwd("box:/home/ada/repo").is_err());
        assert!(reject_remote_cwd("C:relative").is_err());
    }
}
