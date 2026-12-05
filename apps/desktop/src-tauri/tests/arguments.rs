//! The app's binary answers the arguments it does not open a window for
//! itself, before any window, and never hands them to a running one.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::process::{Command, Output};

fn river_pilot(args: &[&str], cwd: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_river-pilot"))
        .args(args)
        .current_dir(cwd)
        // No window and no daemon of this machine's: each case here exits
        // before either would start.
        .env("RIVER_PILOT_TEST_MODE", "1")
        .env_remove("RIVER_PILOT_DEV")
        .output()
        .expect("running the app's binary")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn help_prints_the_usage_and_succeeds() {
    let cwd = tempfile::tempdir().unwrap();
    for help in ["--help", "-h", "help"] {
        let output = river_pilot(&[help], cwd.path());
        assert!(output.status.success(), "{help}: {output:?}");
        assert!(
            text(&output.stdout).starts_with("usage: river-pilot"),
            "{help}"
        );
        assert!(
            text(&output.stdout).contains("river-pilot cli <command>"),
            "{help}"
        );
    }
}

#[test]
fn an_unknown_command_option_or_path_is_an_error_on_stderr() {
    let cwd = tempfile::tempdir().unwrap();
    for (args, said) in [
        (&["backend", "models"][..], "unknown command \"backend\""),
        (&["--verbose"], "unknown option \"--verbose\""),
        (&["./missing"], "no such folder or file: "),
    ] {
        let output = river_pilot(args, cwd.path());
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = text(&output.stderr);
        assert!(stderr.starts_with("river-pilot: "), "{args:?}: {stderr}");
        assert!(stderr.contains(said), "{args:?}: {stderr}");
        assert!(stderr.contains("usage: river-pilot"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn cli_runs_as_daemon_cli_does() {
    let cwd = tempfile::tempdir().unwrap();
    let direct = river_pilot(&["cli", "--help"], cwd.path());
    let through_daemon = river_pilot(&["daemon", "cli", "--help"], cwd.path());
    assert!(direct.status.success(), "{direct:?}");
    assert_eq!(direct.status.code(), through_daemon.status.code());
    assert_eq!(text(&direct.stdout), text(&through_daemon.stdout));
    assert!(!direct.stdout.is_empty());
    // A command it does not know fails as `river-pilot daemon cli` does.
    let direct = river_pilot(&["cli", "no-such-command"], cwd.path());
    let through_daemon = river_pilot(&["daemon", "cli", "no-such-command"], cwd.path());
    assert!(!direct.status.success());
    assert_eq!(direct.status.code(), through_daemon.status.code());
}

/// `river-pilot cli …` runs as `river-pilot daemon cli …`, the process scans for
/// running windows pass over, as they pass over the daemon.
#[cfg(target_os = "linux")]
#[test]
fn cli_runs_as_the_daemon_cli_process() {
    use std::io::Write;
    let cwd = tempfile::tempdir().unwrap();
    // `call -` reads its call from stdin first: the process waits there.
    let mut child = Command::new(env!("CARGO_BIN_EXE_river-pilot"))
        .args(["cli", "call", "-"])
        .current_dir(cwd.path())
        .env("RIVER_PILOT_TEST_MODE", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let cmdline = format!("/proc/{}/cmdline", child.id());
    let executable = std::fs::canonicalize(env!("CARGO_BIN_EXE_river-pilot")).unwrap();
    let expected: Vec<String> = [
        executable.to_string_lossy().as_ref(),
        "daemon",
        "cli",
        "call",
        "-",
    ]
    .map(str::to_owned)
    .to_vec();
    // The exec replaces the process's arguments once it has run.
    let mut seen = Vec::new();
    for _ in 0..500 {
        seen = std::fs::read(&cmdline)
            .unwrap_or_default()
            .split(|byte| *byte == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect();
        if seen == expected {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.stdin.take().unwrap().write_all(b"not json").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(seen, expected);
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("not JSON"), "{output:?}");
}

/// An argument that is not Unicode makes reading the arguments panic, with
/// the argument in the panic's message, before the app has told what it is
/// to run. The panic hook is in place before that: stderr is its one line,
/// the argument in it with its URL credentials taken out, and Rust's own
/// report of the panic, which would print the argument as it is, never runs.
#[cfg(unix)]
#[test]
fn a_panic_reading_the_arguments_prints_only_its_scrubbed_line() {
    use std::os::unix::ffi::OsStrExt;
    let cwd = tempfile::tempdir().unwrap();
    let mut bytes =
        b"https://review:REVIEW_ONLY_SECRET@example.invalid/repo?access_token=QUERY_ONLY_SECRET"
            .to_vec();
    bytes.push(0xff);
    let argument = std::ffi::OsStr::from_bytes(&bytes);
    let scrubbed = river_pilot_core::credentials::scrub(&format!("{argument:?}"));
    assert!(scrubbed.contains("example.invalid/repo"), "{scrubbed}");
    assert!(!scrubbed.contains("ONLY_SECRET"), "{scrubbed}");
    // As a window's launch, and as the daemon's.
    for before in [&[][..], &["daemon"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_river-pilot"))
            .args(before)
            .arg(argument)
            .current_dir(cwd.path())
            .env("RIVER_PILOT_TEST_MODE", "1")
            .env_remove("RIVER_PILOT_DEV")
            .output()
            .expect("running the app's binary");
        // A panic on the main thread, unwound: not an abort.
        assert_eq!(output.status.code(), Some(101), "{before:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{before:?}: {output:?}");
        let stderr = text(&output.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        let [line] = lines.as_slice() else {
            panic!("{before:?}: {stderr}");
        };
        assert!(
            line.starts_with(river_pilot_daemon::panic_hook::PANICKED_AT),
            "{before:?}: {stderr}"
        );
        assert!(line.ends_with(&scrubbed), "{before:?}: {stderr}");
        assert!(!stderr.contains("ONLY_SECRET"), "{before:?}: {stderr}");
    }
}
