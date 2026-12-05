//! Files the tests exec.

#[cfg(unix)]
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// Writes the executable test fixture `path` (mode 755) through a child
/// `sh`, so this test binary never holds a writable descriptor to it. A
/// child that another test's thread is spawning keeps a copy of every
/// descriptor until its own exec, and exec of a file still open for writing
/// fails with ETXTBSY ("Text file busy").
#[cfg(unix)]
pub fn executable(path: &Path, contents: impl AsRef<[u8]>) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "fixture"])
        .arg(path)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(contents.as_ref())
        .unwrap();
    let output = writer.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "writing {} failed ({}): {}",
        path.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}
