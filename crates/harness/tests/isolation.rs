#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
#![cfg(target_os = "linux")]

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use river_pilot_harness::{
    isolation::{self, Isolation, Manager},
    ops::{Executor, LocalExecutor},
    tools::Operation,
};

/// Removes the test's slice even when an assertion fails.
struct Slice(Arc<Isolation>);

impl Drop for Slice {
    fn drop(&mut self) {
        if let Err(error) = self.0.remove() {
            eprintln!("removing the test slice: {error:#}");
        }
    }
}

fn shell(command: &str) -> Operation {
    Operation::Shell {
        command: command.to_owned(),
        max_output: 10_000,
        timeout_secs: 60,
    }
}

fn own_cgroup() -> Result<String> {
    let cgroup = fs_err::read_to_string("/proc/self/cgroup")?;
    cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::to_owned)
        .context("this process is not in a cgroup v2 hierarchy")
}

fn own_oom_kills() -> Result<u64> {
    let events = fs_err::read_to_string(
        Path::new("/sys/fs/cgroup")
            .join(own_cgroup()?.trim_start_matches('/'))
            .join("memory.events"),
    )?;
    events
        .lines()
        .find_map(|line| line.strip_prefix("oom_kill "))
        .context("memory.events has no oom_kill")?
        .parse()
        .context("parsing oom_kill")
}

/// What `systemctl --user args` prints, trimmed; an error when it fails.
fn systemctl(manager: &Manager, args: &[&str]) -> Result<String> {
    Ok(manager.systemctl_blocking(args)?.trim().to_owned())
}

fn state(manager: &Manager, unit: &str) -> Result<String> {
    systemctl(manager, &["show", "-p", "ActiveState", "--value", unit])
}

#[tokio::test]
async fn a_command_past_its_memory_limit_is_oom_killed_alone_and_says_so() -> Result<()> {
    let Some(manager) = Manager::for_real_manager_tests()? else {
        return Ok(());
    };
    let slice = format!("riverpilottest{}.slice", uuid::Uuid::new_v4().simple());
    let isolation = Arc::new(Isolation::setup(
        manager.clone(),
        &slice,
        "infinity",
        "64M",
    )?);
    let slice_guard = Slice(isolation.clone());
    let dir = tempfile::tempdir()?;
    let executor = LocalExecutor::new(
        dir.path().join("captures"),
        Vec::new(),
        vec![("RIVER_PILOT_TEST_MARK".to_owned(), "kept".to_owned())],
    )
    .isolated(Some(isolation));
    let before = own_oom_kills()?;

    let ok = executor
        .execute(
            dir.path(),
            "fits",
            shell(
                "printf '%s %s\\n' \"$RIVER_PILOT_TEST_MARK\" \"$PWD\"; cat /proc/self/cgroup; \
                 systemctl --user show -p BindsTo \"$(basename \"$(cut -d: -f3 /proc/self/cgroup)\")\"",
            ),
        )
        .await;
    assert!(!ok.is_error, "{}", ok.output);
    assert!(
        ok.output
            .contains(&format!("kept {}", dir.path().display())),
        "the scope keeps the executor's environment and directory: {}",
        ok.output
    );
    let stem = slice.trim_end_matches(".slice");
    assert!(
        ok.output.lines().any(|line| {
            line.split_once(&format!("/{slice}/{stem}-"))
                .and_then(|(_, below)| below.split_once(".slice/river-pilot-tool-"))
                .is_some_and(|(_, scope)| scope.ends_with(".scope") && !scope.contains('/'))
        }),
        "the command runs in its own scope, in a slice of its own under the slice: {}",
        ok.output
    );
    let own = own_cgroup()?;
    if own.contains("/user@") {
        let owner = own.rsplit('/').next().unwrap_or_default();
        assert!(
            ok.output.contains(&format!("BindsTo={owner}")),
            "the scope stops with this process's unit {owner}: {}",
            ok.output
        );
    }

    let oom = executor
        .execute(
            dir.path(),
            "grows",
            shell("echo started; head -c 1G /dev/zero | tail"),
        )
        .await;
    assert!(oom.is_error, "{}", oom.output);
    assert!(
        oom.output.contains("started") && oom.output.contains("killed by OOM (memory limit 0.1 GB"),
        "{}",
        oom.output
    );

    let trapped = executor
        .execute(
            dir.path(),
            "trapped",
            shell("trap '' TERM; head -c 1G /dev/zero | tail; exit 0"),
        )
        .await;
    assert!(trapped.is_error, "{}", trapped.output);
    assert!(
        trapped
            .output
            .contains("killed by OOM (memory limit 0.1 GB"),
        "an OOM kill is reported when the shell ignores the scope's SIGTERM: {}",
        trapped.output
    );
    assert_eq!(
        own_oom_kills()?,
        before,
        "the OOM kills stayed out of the test process's cgroup"
    );

    let after = executor
        .execute(dir.path(), "after", shell("echo alive"))
        .await;
    assert_eq!(after.output.trim(), "alive");

    drop(slice_guard);
    Ok(())
}

/// Stops the stand-in daemon's service and removes its drop-in even when
/// an assertion fails.
struct Service(String, Manager);

impl Drop for Service {
    fn drop(&mut self) {
        if let Err(error) = systemctl(&self.1, &["stop", &self.0]) {
            eprintln!("stopping {}: {error:#}", self.0);
        }
        if let Ok(path) = isolation::sweep_dropin(&self.0)
            && let Some(dir) = path.parent()
            && dir.exists()
        {
            if let Err(error) = fs_err::remove_dir_all(dir) {
                eprintln!("removing {}: {error:#}", dir.display());
            }
            if let Err(error) = systemctl(&self.1, &["daemon-reload"]) {
                eprintln!("reloading the user manager: {error:#}");
            }
        }
    }
}

/// A call canceled while its command runs: the coordinator drops the
/// call's future, so `oom_killed` never runs, and then kills the command's
/// process group. The scope goes, and its slice is stopped after it, not
/// left for the next start's sweep.
#[tokio::test]
async fn a_canceled_command_leaves_no_slice_behind() -> Result<()> {
    let Some(manager) = Manager::for_real_manager_tests()? else {
        return Ok(());
    };
    let slice = format!("riverpilottest{}.slice", uuid::Uuid::new_v4().simple());
    let isolation = Arc::new(Isolation::setup(manager.clone(), &slice, "infinity", "1G")?);
    let _slice_guard = Slice(isolation.clone());
    let dir = tempfile::tempdir()?;
    let executor = Arc::new(
        LocalExecutor::new(dir.path().join("captures"), Vec::new(), Vec::new())
            .isolated(Some(isolation)),
    );
    let task = {
        let executor = executor.clone();
        let cwd = dir.path().to_owned();
        tokio::spawn(async move { executor.execute(&cwd, "canceled", shell("sleep 300")).await })
    };
    let stem = slice.trim_end_matches(".slice");
    let deadline = Instant::now() + Duration::from_secs(20);
    let command_slice = loop {
        let listed = systemctl(
            &manager,
            &[
                "list-units",
                "--plain",
                "--no-legend",
                "--state=active",
                "river-pilot-tool-*.scope",
            ],
        )?;
        let mut found = None;
        for unit in listed
            .lines()
            .filter_map(|line| line.split_whitespace().next())
        {
            let in_slice = systemctl(&manager, &["show", "-p", "Slice", "--value", unit])?;
            if in_slice.starts_with(&format!("{stem}-")) {
                found = Some(in_slice);
            }
        }
        if let Some(found) = found {
            break found;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the command never started in a slice under {slice}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    task.abort();
    let _ = task.await;
    executor.kill("canceled");
    while state(&manager, &command_slice)? == "active" {
        anyhow::ensure!(
            Instant::now() < deadline,
            "{command_slice} is still active after its canceled command was killed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

/// A detached server that ignores SIGTERM, as a build server may. The
/// command waits until the server leads its own session, so the command's
/// process-group cleanup cannot reach it.
const DETACHED: &str = "setsid sh -c 'trap \"\" TERM; exec sleep 300' >/dev/null 2>&1 &
until [ \"$(ps -o sid= -p $! | tr -d ' ')\" = \"$!\" ]; do sleep 0.05; done";

/// The stand-in daemon the tests below run in another process: starts a
/// command that leaves `DETACHED` behind, then a command that keeps
/// running, and never stops either itself.
async fn stand_in_daemon(slice: &str, sweep: bool) -> Result<()> {
    let Some(manager) = Manager::for_real_manager_tests()? else {
        anyhow::bail!("the stand-in daemon runs only where its test may reach a user manager");
    };
    let isolation = Arc::new(Isolation::setup(manager, slice, "infinity", "1G")?);
    if sweep {
        isolation.sweep_on_start()?;
    }
    let dir = tempfile::tempdir()?;
    let executor = LocalExecutor::new(dir.path().join("captures"), Vec::new(), Vec::new())
        .isolated(Some(isolation));
    let left = executor
        .execute(dir.path(), "detached", shell(DETACHED))
        .await;
    anyhow::ensure!(!left.is_error, "{}", left.output);
    executor
        .execute(dir.path(), "running", shell("sleep 300"))
        .await;
    Ok(())
}

/// The two scopes a stand-in daemon started, read from the units in
/// `slice`, once both exist.
async fn stand_in_scopes(manager: &Manager, slice: &str) -> Result<Vec<String>> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let listed = systemctl(
            manager,
            &[
                "list-units",
                "--plain",
                "--no-legend",
                "--state=active",
                "river-pilot-tool-*.scope",
            ],
        )?;
        let mut scopes = Vec::new();
        for unit in listed
            .lines()
            .filter_map(|line| line.split_whitespace().next())
        {
            // Each command's scope is in a slice of its own under `slice`.
            let in_slice = systemctl(manager, &["show", "-p", "Slice", "--value", unit])?;
            if in_slice.starts_with(&format!("{}-", slice.trim_end_matches(".slice"))) {
                scopes.push(unit.to_owned());
            }
        }
        if scopes.len() == 2 {
            return Ok(scopes);
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the stand-in daemon never started both commands in {slice}: {scopes:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_restarted_daemon_starts_only_after_its_old_commands_are_gone() -> Result<()> {
    if let Ok(slice) = std::env::var("RIVER_PILOT_ISOLATION_SERVICE_SLICE") {
        return stand_in_daemon(&slice, true).await;
    }
    let Some(manager) = Manager::for_real_manager_tests()? else {
        return Ok(());
    };
    let id = uuid::Uuid::new_v4().simple().to_string();
    let slice = format!("riverpilottest{id}.slice");
    let _slice_guard = Slice(Arc::new(Isolation::setup(
        manager.clone(),
        &slice,
        "infinity",
        "1G",
    )?));
    let service = Service(
        format!("riverpilottest-daemon-{id}.service"),
        manager.clone(),
    );
    let bin = tempfile::tempdir()?;
    let block = bin.path().join("block");
    let real = systemctl_path()?;
    let fake = bin.path().join("systemctl");
    river_pilot_harness::fixture::executable(
        &fake,
        format!(
            "#!/bin/sh\ncase \"$*\" in *BoundBy*) [ -e '{}' ] && exit 1;; esac\nexec '{}' \"$@\"\n",
            block.display(),
            real.display()
        ),
    )?;
    let started = manager
        .command("systemd-run")?
        .args(["--user", "--quiet", "--collect"])
        .arg(format!("--unit={}", service.0))
        .arg(format!(
            "--setenv=PATH={}:{}",
            bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        ))
        .arg(format!(
            "--setenv=RIVER_PILOT_ISOLATION_SERVICE_SLICE={slice}"
        ))
        // A service has the manager's environment, not this test's.
        .arg("--setenv=RIVER_PILOT_TEST_REAL_USER_MANAGER=1")
        .arg("--")
        .arg(std::env::current_exe()?)
        .args([
            "--exact",
            "a_restarted_daemon_starts_only_after_its_old_commands_are_gone",
            "--nocapture",
        ])
        .output()?;
    assert!(
        started.status.success(),
        "starting the stand-in daemon: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let restart_sweeps = |scopes: &[String]| -> Result<()> {
        systemctl(&manager, &["restart", &service.0])?;
        for unit in scopes {
            let now = state(&manager, unit)?;
            assert!(
                !matches!(now.as_str(), "active" | "deactivating"),
                "{unit} is {now} when `systemctl restart {}` has started the replacement",
                service.0
            );
        }
        assert_eq!(
            state(&manager, &service.0)?,
            "active",
            "the replacement runs"
        );
        Ok(())
    };
    restart_sweeps(&stand_in_scopes(&manager, &slice).await?)?;

    let unloaded = stand_in_scopes(&manager, &slice).await?;
    let dropin = isolation::sweep_dropin(&service.0)?;
    let hook = fs_err::read_to_string(&dropin)?;
    fs_err::remove_file(&dropin)?;
    systemctl(&manager, &["daemon-reload"])?;
    for unit in &unloaded {
        systemctl(&manager, &["stop", unit])?;
    }
    fs_err::write(&dropin, hook)?;
    systemctl(&manager, &["restart", &service.0])?;
    restart_sweeps(&stand_in_scopes(&manager, &slice).await?)?;

    fs_err::write(&block, "")?;
    let blocked = systemctl(&manager, &["restart", &service.0]);
    assert!(
        blocked.is_err(),
        "a start whose sweep cannot list the old scopes fails"
    );
    assert_ne!(
        state(&manager, &service.0)?,
        "active",
        "no replacement runs beside commands the sweep could not list"
    );
    Ok(())
}

fn systemctl_path() -> Result<std::path::PathBuf> {
    let found = std::process::Command::new("sh")
        .args(["-c", "command -v systemctl"])
        .output()?;
    anyhow::ensure!(found.status.success(), "systemctl is not on PATH");
    Ok(String::from_utf8_lossy(&found.stdout).trim().into())
}

#[tokio::test]
async fn a_killed_daemon_takes_its_commands_and_their_servers_with_it() -> Result<()> {
    if let Ok(slice) = std::env::var("RIVER_PILOT_ISOLATION_PROCESS_SLICE") {
        return stand_in_daemon(&slice, false).await;
    }
    let Some(manager) = Manager::for_real_manager_tests()? else {
        return Ok(());
    };
    let slice = format!("riverpilottest{}.slice", uuid::Uuid::new_v4().simple());
    let _slice_guard = Slice(Arc::new(Isolation::setup(
        manager.clone(),
        &slice,
        "infinity",
        "1G",
    )?));
    let mut daemon = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "a_killed_daemon_takes_its_commands_and_their_servers_with_it",
            "--nocapture",
        ])
        .env("RIVER_PILOT_ISOLATION_PROCESS_SLICE", &slice)
        .spawn()?;
    let scopes = match stand_in_scopes(&manager, &slice).await {
        Ok(scopes) => scopes,
        Err(error) => {
            daemon.kill()?;
            return Err(error);
        }
    };
    daemon.kill()?;
    daemon.wait()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    for unit in &scopes {
        while matches!(state(&manager, unit)?.as_str(), "active" | "deactivating") {
            assert!(
                Instant::now() < deadline,
                "{unit} still runs 8s after the daemon that started it was SIGKILLed; this process runs in {}:\n{}",
                own_cgroup()?,
                systemctl(&manager, &["status", "--no-pager", unit])?
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    Ok(())
}
