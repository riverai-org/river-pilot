//! Nothing reaches a service manager but the code whose job it is: tool
//! isolation, through a `Manager` only the daemon's entry points and the
//! tests asked to run in a real user manager may make, and the installer,
//! which installs the daemon's own units, through its `Host` and `Platform`
//! traits, with fakes in every test of it. A new call anywhere else fails
//! here before it can reach the user manager of the machine its tests run
//! on. And only a test names a daemon without tool isolation
//! (`ToolIsolation::none`), which no production build has.

use std::path::{Path, PathBuf};

use anyhow::Result;

/// The programs that reach a service manager or the session bus.
const MANAGER_PROGRAMS: [&str; 5] = [
    "systemctl",
    "systemd-run",
    "busctl",
    "loginctl",
    "systemd-inhibit",
];

/// The installer's own units, which it manages with `systemctl --user`.
const INSTALLER: [&str; 2] = [
    "crates/installer/src/systemd.rs",
    "crates/installer/src/linux_app.rs",
];

/// This test's own source, whose patterns would otherwise match themselves.
const THIS: &str = "crates/harness/tests/service_manager_reach.rs";

/// Every Rust source of the workspace but this one, by its path from the
/// workspace root, with its whitespace removed, so a call split across lines
/// still matches.
fn sources() -> Result<Vec<(String, String)>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut pending: Vec<PathBuf> = ["crates", "apps"]
        .iter()
        .map(|dir| root.join(dir))
        .collect();
    let mut sources = Vec::new();
    while let Some(dir) = pending.pop() {
        for entry in fs_err::read_dir(&dir)? {
            let path = entry?.path();
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if path.is_dir() {
                if !matches!(name, "target" | "node_modules" | ".git") {
                    pending.push(path);
                }
            } else if name.ends_with(".rs") {
                let relative = path
                    .strip_prefix(&root)?
                    .to_string_lossy()
                    .replace('\\', "/");
                if relative == THIS {
                    continue;
                }
                let text: String = fs_err::read_to_string(&path)?
                    .chars()
                    .filter(|character| !character.is_whitespace())
                    .collect();
                sources.push((relative, text));
            }
        }
    }
    assert!(
        sources
            .iter()
            .any(|(path, _)| path == "crates/harness/src/isolation.rs"),
        "the workspace's sources were not found from {}",
        root.display()
    );
    Ok(sources)
}

#[test]
fn only_tool_isolation_and_the_installer_reach_a_service_manager() -> Result<()> {
    let mut reached = Vec::new();
    for (path, text) in sources()? {
        if INSTALLER.contains(&path.as_str()) {
            continue;
        }
        for program in MANAGER_PROGRAMS {
            if text.contains(&format!("::new(\"{program}\")")) {
                reached.push(format!("{path} runs {program}"));
            }
        }
    }
    assert!(
        reached.is_empty(),
        "these reach a service manager outside the code whose job it is; tool isolation calls one through `isolation::Manager`:\n{}",
        reached.join("\n")
    );
    Ok(())
}

#[test]
fn only_the_daemon_and_the_real_manager_tests_make_a_manager() -> Result<()> {
    let allowed = |path: &str, made: &str| match made {
        "ToolIsolation::for_the_daemon(" => {
            matches!(
                path,
                "crates/daemon/src/cli.rs" | "apps/desktop/src-tauri/src/daemon.rs"
            )
        }
        "Manager::for_real_manager_tests(" => {
            matches!(
                path,
                "crates/harness/src/isolation.rs" | "crates/harness/tests/isolation.rs"
            )
        }
        _ => matches!(
            path,
            "crates/harness/src/isolation.rs" | "crates/harness/src/isolation_windows.rs"
        ),
    };
    let mut made = Vec::new();
    for (path, text) in sources()? {
        for constructor in [
            "ToolIsolation::for_the_daemon(",
            "Manager::for_the_daemon(",
            "Manager::for_real_manager_tests(",
            "Manager(())",
        ] {
            if text.contains(constructor) && !allowed(&path, constructor) {
                made.push(format!("{path} makes a Manager with {constructor}"));
            }
        }
    }
    assert!(
        made.is_empty(),
        "only the daemon's entry points and the tests asked to run in a real user manager make an `isolation::Manager`:\n{}",
        made.join("\n")
    );
    Ok(())
}

/// Whether `path` (from the workspace root) is a test's source: an
/// integration test's, or a module of unit tests.
fn test_source(path: &str) -> bool {
    path.contains("/tests/") || path.ends_with("_tests.rs")
}

#[test]
fn only_a_test_names_a_daemon_without_tool_isolation() -> Result<()> {
    let named: Vec<String> = sources()?
        .into_iter()
        .filter(|(path, text)| text.contains("ToolIsolation::none(") && !test_source(path))
        .map(|(path, _)| path)
        .collect();
    assert!(
        named.is_empty(),
        "only a test runs a daemon without tool isolation (`ToolIsolation::none`); these are not tests:\n{}",
        named.join("\n")
    );
    // `none` exists only in a test build: `cfg(test)`, or the harness's
    // `testing` feature, which only a dev-dependency may enable, so no
    // production build of any crate has it.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut pending: Vec<PathBuf> = vec![
        root.join("Cargo.toml"),
        root.join("crates"),
        root.join("apps"),
    ];
    let mut enabled = Vec::new();
    let mut manifests = 0;
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if matches!(name, "target" | "node_modules" | ".git") {
                continue;
            }
            for entry in fs_err::read_dir(&path)? {
                let entry = entry?.path();
                if entry.is_dir() || entry.file_name().is_some_and(|name| name == "Cargo.toml") {
                    pending.push(entry);
                }
            }
            continue;
        }
        manifests += 1;
        let relative = path.strip_prefix(&root)?.display().to_string();
        let mut section = String::new();
        for line in fs_err::read_to_string(&path)?.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.to_owned();
                continue;
            }
            let enables = (line.starts_with("river-pilot-harness") && line.contains("\"testing\""))
                || line.contains("river-pilot-harness/testing");
            if enables && !section.ends_with("dev-dependencies]") {
                enabled.push(format!("{relative} {section}: {line}"));
            }
        }
    }
    assert!(
        manifests > 5,
        "found only {manifests} manifests under {}",
        root.display()
    );
    assert!(
        enabled.is_empty(),
        "the harness's `testing` feature names a daemon without tool isolation; only a dev-dependency may enable it:\n{}",
        enabled.join("\n")
    );
    Ok(())
}
