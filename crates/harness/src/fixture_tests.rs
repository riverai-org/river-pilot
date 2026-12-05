use super::*;

/// More than a pipe holds, so a writer that stops reading leaves the write
/// here with a broken pipe rather than with everything buffered.
const LARGER_THAN_A_PIPE: usize = 1 << 20;

/// A fixture the disk has no room for fails naming the full disk, the
/// writer's own error, not only the broken pipe its exit leaves the write
/// with: `/dev/full` answers every write with ENOSPC.
#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_is_named_when_a_fixture_cannot_be_written() {
    let error = executable(Path::new("/dev/full"), vec![0u8; LARGER_THAN_A_PIPE])
        .expect_err("nothing can be written to /dev/full");
    let message = format!("{error:#}");
    assert!(message.contains("No space left on device"), "{message}");
    assert!(message.contains("/dev/full"), "{message}");
}

/// A writer that cannot create the fixture at all fails naming why, as the
/// shell says it, whatever became of the write here.
#[test]
fn a_writer_that_cannot_create_the_fixture_says_why() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("missing").join("fixture");
    let error =
        executable(&path, vec![0u8; LARGER_THAN_A_PIPE]).expect_err("the directory is missing");
    let message = format!("{error:#}");
    assert!(message.contains(&path.display().to_string()), "{message}");
    assert!(
        message.contains("nonexistent") || message.contains("No such file"),
        "{message}"
    );
    Ok(())
}

/// A fixture that fits is written whole and can be run.
#[test]
fn a_fixture_is_written_executable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("fixture");
    executable(&path, "#!/bin/sh\necho fixture\n")?;
    let output = std::process::Command::new(&path).output()?;
    assert_eq!(String::from_utf8_lossy(&output.stdout), "fixture\n");
    Ok(())
}
