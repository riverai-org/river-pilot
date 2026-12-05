use std::{path::PathBuf, time::Duration};

use tokio::runtime::Handle;

use crate::keep_awake::{KeepAwake, caffeinate_args};

fn fake(dir: &std::path::Path) -> PathBuf {
    let program = dir.join("caffeinate");
    river_pilot_harness::fixture::executable(
        &program,
        format!(
            "#!/bin/sh\necho \"$@\" >> {}\nexec sleep 600\n",
            dir.join("calls").display()
        ),
    )
    .unwrap();
    program
}

fn calls(dir: &std::path::Path) -> Vec<String> {
    fs_err::read_to_string(dir.join("calls"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    for _ in 0..100 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what} within 5 seconds");
}

#[tokio::test]
async fn holds_one_assertion_across_overlapping_work_and_lingers() {
    let dir = tempfile::tempdir().unwrap();
    let awake = KeepAwake::new(
        fake(dir.path()),
        caffeinate_args(),
        Duration::from_secs(1),
        Handle::current(),
    );
    awake.set(true, true);
    awake.set(true, true);
    eventually("caffeinate starts", || calls(dir.path()).len() == 1).await;
    assert_eq!(calls(dir.path()), [format!("-i -w {}", std::process::id())]);
    awake.set(false, true);
    assert!(awake.held(), "the assertion lingers after work stops");
    awake.set(true, true);
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    assert!(awake.held(), "new work cancels the pending release");
    assert_eq!(calls(dir.path()).len(), 1);
    awake.set(false, true);
    eventually("the assertion is released", || !awake.held()).await;
}

#[tokio::test]
async fn turning_the_setting_off_releases_at_once_and_blocks_new_assertions() {
    let dir = tempfile::tempdir().unwrap();
    let awake = KeepAwake::new(
        fake(dir.path()),
        caffeinate_args(),
        Duration::from_secs(30),
        Handle::current(),
    );
    awake.set(true, true);
    eventually("caffeinate starts", || calls(dir.path()).len() == 1).await;
    awake.set(true, false);
    assert!(!awake.held());
    awake.set(true, false);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!awake.held());
    assert_eq!(calls(dir.path()).len(), 1);
}

#[tokio::test]
async fn a_missing_program_is_tried_once_and_never_again() {
    let dir = tempfile::tempdir().unwrap();
    let awake = KeepAwake::new(
        dir.path().join("no-such-caffeinate"),
        caffeinate_args(),
        Duration::from_secs(30),
        Handle::current(),
    );
    for _ in 0..50 {
        awake.set(true, true);
        awake.set(false, true);
    }
    assert!(!awake.held());
    assert_eq!(awake.attempts(), 1, "one spawn attempt, then none");
}

#[tokio::test]
async fn a_program_that_fails_on_its_own_is_not_restarted() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("systemd-inhibit");
    river_pilot_harness::fixture::executable(
        &program,
        format!(
            "#!/bin/sh\necho \"$@\" >> {}\nexit 1\n",
            dir.path().join("calls").display()
        ),
    )
    .unwrap();
    let awake = KeepAwake::new(
        program,
        vec!["--mode=block".into()],
        Duration::from_secs(30),
        Handle::current(),
    );
    awake.set(true, true);
    eventually("the program runs", || calls(dir.path()).len() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for _ in 0..20 {
        awake.set(true, true);
    }
    assert!(!awake.held(), "a failed assertion is dropped");
    assert_eq!(awake.attempts(), 1, "one spawn, then none after it failed");
    assert_eq!(calls(dir.path()), ["--mode=block"]);
}

#[tokio::test]
async fn a_failure_seen_only_on_idle_is_still_not_retried() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("systemd-inhibit");
    river_pilot_harness::fixture::executable(&program, "#!/bin/sh\nexit 1\n").unwrap();
    let awake = KeepAwake::new(
        program,
        Vec::new(),
        Duration::from_secs(30),
        Handle::current(),
    );
    awake.set(true, true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    awake.set(false, true);
    awake.set(true, true);
    assert_eq!(awake.attempts(), 1, "the idle update saw the failure");
}

/// A settings reload reports agents' activity from the config watcher's own
/// thread, which runs no runtime (the FSEvents callback on macOS, where a
/// panic aborts the process). The release a linger ends in runs on the
/// runtime the assertion was made with: nothing panics, the assertion
/// lingers, and it is released once the linger is over.
#[tokio::test]
async fn a_thread_without_a_runtime_releases_after_the_linger() {
    let dir = tempfile::tempdir().unwrap();
    let awake = KeepAwake::new(
        fake(dir.path()),
        caffeinate_args(),
        Duration::from_secs(1),
        Handle::current(),
    );
    awake.set(true, true);
    eventually("caffeinate starts", || calls(dir.path()).len() == 1).await;
    let idle = awake.clone();
    std::thread::spawn(move || idle.set(false, true))
        .join()
        .expect("reporting idle from a thread without a runtime panicked");
    assert!(awake.held(), "the assertion lingers after work stops");
    eventually("the assertion is released", || !awake.held()).await;
    assert_eq!(calls(dir.path()).len(), 1, "one assertion throughout");
}

/// The daemon's platform as far as keep-awake goes: a sleep assertion,
/// over a fake program here.
struct Holding(std::sync::Arc<KeepAwake>);

impl crate::app::Platform for Holding {
    fn show_notification(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&crate::notify::NotificationTarget>,
    ) {
    }
    fn set_badge(&self, _: Option<i64>) {}
    fn keep_awake(&self, busy: bool, enabled: bool) {
        self.0.set(busy, enabled);
    }
    fn open_url(&self, url: &str) -> anyhow::Result<()> {
        anyhow::bail!("No desktop to open {url} in")
    }
    fn open_path(&self, path: &std::path::Path) -> anyhow::Result<()> {
        anyhow::bail!("No desktop to open {} in", path.display())
    }
    fn is_focused(&self) -> bool {
        false
    }
    fn window_focused(&self) -> bool {
        false
    }
}

/// The settings reload itself, as the config watcher runs it on its own
/// thread with no runtime, while the assertion an agent's turn took is
/// held: it applies, and the assertion lingers and is then released.
#[tokio::test(flavor = "multi_thread")]
async fn a_settings_reload_without_a_runtime_lingers_and_releases() {
    let dir = tempfile::tempdir().unwrap();
    let awake = KeepAwake::new(
        fake(dir.path()),
        caffeinate_args(),
        Duration::from_secs(1),
        Handle::current(),
    );
    let (_root, base) = crate::session_tests::core().unwrap();
    let core = crate::app::Core::new(
        base.state.clone(),
        base.events.clone(),
        std::sync::Arc::new(Holding(awake.clone())),
    );
    assert!(core.state.config.lock().keep_awake, "keep-awake is on");
    // An agent worked: the assertion is held, and nothing releases it yet.
    awake.set(true, true);
    eventually("caffeinate starts", || calls(dir.path()).len() == 1).await;
    let path = dir.path().join("config.toml");
    fs_err::write(&path, "defaultEffort = \"low\"\n").unwrap();
    let reloading = core.clone();
    std::thread::spawn(move || crate::config::reload_at(&reloading, &path))
        .join()
        .expect("a settings reload on a thread without a runtime panicked");
    assert_eq!(
        core.state.config.lock().default_effort,
        "low",
        "the reload applied"
    );
    assert!(awake.held(), "the assertion lingers after the reload");
    // Only the reload said no agent works: its release ends the linger.
    eventually("the assertion is released", || !awake.held()).await;
    assert_eq!(calls(dir.path()).len(), 1, "one assertion throughout");
}
