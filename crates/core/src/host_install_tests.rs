//! Settings' checks and installs of River Pilot on a host, run through a stand-in
//! for the daemon's installer: each operation's steps go out as events and
//! come back in its answer, one operation runs on a host at a time, a check
//! can be stopped and an install only while it uploads, and only the user
//! starts one.

use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    host_install::{EVENT, Installer, Show, Stoppable, Work},
    session::{self, Request},
    store::Store,
};

#[derive(Default)]
struct Recorded(Mutex<Vec<(String, Value)>>);

impl Events for Recorded {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

fn core_at(root: &Path, events: Arc<Recorded>) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_owned(),
            resource_dir: root.to_owned(),
            system_config_dir: root.to_owned(),
            version: "test".into(),
        },
        Store::open(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(Arc::new(state), events, Arc::new(NoopPlatform)))
}

/// A stand-in installer: each operation shows a running step, then waits
/// for `gate` when one is set, then shows the step done and answers
/// `answer`, or fails with `error`. With `uploading`, an install waits
/// at the gate as one still uploading, which may be stopped.
#[derive(Default)]
struct StandIn {
    gate: Option<Arc<Notify>>,
    started: Arc<Notify>,
    error: Option<&'static str>,
    configs: Arc<Mutex<Vec<String>>>,
    uploading: bool,
}

impl StandIn {
    fn work(&self, host: &str, show: Show, answer: Value) -> Work {
        let label = format!("Connecting to {host}");
        let (gate, started, error) = (self.gate.clone(), self.started.clone(), self.error);
        Box::pin(async move {
            show(json!([{"label": label, "state": "running"}]));
            // Waiting on the gate before saying it started, so the test's
            // `notify_waiters` that follows cannot miss it.
            let opened = gate.as_ref().map(|gate| gate.notified());
            tokio::pin!(opened);
            if let Some(opened) = opened.as_mut().as_pin_mut() {
                opened.enable();
            }
            started.notify_one();
            if let Some(opened) = opened.as_pin_mut() {
                opened.await;
            }
            if let Some(error) = error {
                show(json!([{"label": label, "state": "failed"}]));
                bail!("{error}");
            }
            show(json!([{"label": label, "state": "done"}]));
            Ok(answer)
        })
    }
}

impl Installer for StandIn {
    fn check(&self, host: &str, show: Show) -> Work {
        self.work(host, show, json!({"riverPilot": "missing"}))
    }

    fn install(&self, host: &str, config: Config, show: Show, stoppable: Arc<Stoppable>) -> Work {
        self.configs.lock().push(config.default_model);
        if self.uploading {
            stoppable.open();
        }
        self.work(host, show, json!({"build": "abc"}))
    }
}

async fn call(core: &Core, actor: Actor, method: &str, params: Value) -> Result<Value> {
    session::handle(
        core,
        actor,
        Request::Backend {
            method: method.to_owned(),
            params,
        },
    )
    .await
}

async fn user(core: &Core, method: &str, params: Value) -> Result<Value> {
    call(core, Actor::User, method, params).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_sends_its_steps_and_answers_with_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let events = Arc::new(Recorded::default());
    let core = core_at(root.path(), events.clone())?;
    crate::host_install::register(&core, Arc::new(StandIn::default()));
    let found = user(&core, "host_check", json!({"host": "box", "id": "op-1"})).await?;
    assert_eq!(found["riverPilot"], "missing");
    assert_eq!(
        found["steps"],
        json!([{"label": "Connecting to box", "state": "done"}]),
        "the answer carries the steps as they ended"
    );
    let sent: Vec<Value> = events
        .0
        .lock()
        .iter()
        .filter(|(name, _)| name == EVENT)
        .map(|(_, payload)| payload.clone())
        .collect();
    assert_eq!(
        sent,
        [
            json!({"id": "op-1", "host": "box", "steps": [{"label": "Connecting to box", "state": "running"}]}),
            json!({"id": "op-1", "host": "box", "steps": [{"label": "Connecting to box", "state": "done"}]}),
        ]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn one_operation_runs_on_a_host_and_a_canceled_check_frees_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path(), Arc::default())?;
    let gate = Arc::new(Notify::new());
    let installer = Arc::new(StandIn {
        gate: Some(gate.clone()),
        ..StandIn::default()
    });
    crate::host_install::register(&core, installer.clone());
    let checking = {
        let core = core.clone();
        tokio::spawn(
            async move { user(&core, "host_check", json!({"host": "box", "id": "a"})).await },
        )
    };
    installer.started.notified().await;
    for method in ["host_check", "host_install"] {
        let refused = user(&core, method, json!({"host": "box", "id": "b"}))
            .await
            .expect_err("the host is busy");
        assert_eq!(
            format!("{refused:#}"),
            "River Pilot is checking box already; wait for it to finish"
        );
    }
    // Another host is not held up.
    let other = core.clone();
    let elsewhere = tokio::spawn(async move {
        user(&other, "host_check", json!({"host": "devbox", "id": "c"})).await
    });
    installer.started.notified().await;

    // A cancel of another operation, one that ended, say, stops nothing:
    // the check still holds the host.
    user(
        &core,
        "host_install_cancel",
        json!({"host": "box", "id": "b"}),
    )
    .await?;
    let held = user(&core, "host_check", json!({"host": "box", "id": "b"}))
        .await
        .expect_err("the check runs on");
    assert_eq!(
        format!("{held:#}"),
        "River Pilot is checking box already; wait for it to finish"
    );
    user(
        &core,
        "host_install_cancel",
        json!({"host": "box", "id": "a"}),
    )
    .await?;
    let canceled = tokio::time::timeout(Duration::from_secs(10), checking)
        .await??
        .expect_err("a canceled check fails");
    assert_eq!(format!("{canceled:#}"), "Checking box was canceled");
    assert!(!elsewhere.is_finished(), "the other host's check runs on");

    // Freed, the host takes the next operation.
    let next = {
        let core = core.clone();
        tokio::spawn(
            async move { user(&core, "host_check", json!({"host": "box", "id": "d"})).await },
        )
    };
    installer.started.notified().await;
    gate.notify_waiters();
    assert_eq!(next.await??["riverPilot"], "missing");
    assert_eq!(elsewhere.await??["riverPilot"], "missing");
    Ok(())
}

/// An install still uploading, which has changed nothing on the host, stops
/// on a cancel and frees the host.
#[tokio::test(flavor = "multi_thread")]
async fn an_install_stops_on_a_cancel_while_it_uploads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path(), Arc::default())?;
    let gate = Arc::new(Notify::new());
    let installer = Arc::new(StandIn {
        gate: Some(gate.clone()),
        uploading: true,
        ..StandIn::default()
    });
    crate::host_install::register(&core, installer.clone());
    let installing = {
        let core = core.clone();
        tokio::spawn(
            async move { user(&core, "host_install", json!({"host": "box", "id": "a"})).await },
        )
    };
    installer.started.notified().await;
    user(
        &core,
        "host_install_cancel",
        json!({"host": "box", "id": "a"}),
    )
    .await?;
    let canceled = tokio::time::timeout(Duration::from_secs(10), installing)
        .await??
        .expect_err("a canceled install fails");
    assert_eq!(
        format!("{canceled:#}"),
        "Installing River Pilot on box was canceled"
    );
    // Freed, the host takes the next operation.
    let next = {
        let core = core.clone();
        tokio::spawn(
            async move { user(&core, "host_check", json!({"host": "box", "id": "b"})).await },
        )
    };
    installer.started.notified().await;
    gate.notify_waiters();
    assert_eq!(next.await??["riverPilot"], "missing");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_install_runs_to_its_end_with_this_daemons_config() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path(), Arc::default())?;
    core.state.config.lock().default_model = "seeded-model".to_owned();
    let gate = Arc::new(Notify::new());
    let installer = Arc::new(StandIn {
        gate: Some(gate.clone()),
        ..StandIn::default()
    });
    crate::host_install::register(&core, installer.clone());
    let installing = {
        let core = core.clone();
        tokio::spawn(
            async move { user(&core, "host_install", json!({"host": "box", "id": "a"})).await },
        )
    };
    installer.started.notified().await;
    let refused = user(
        &core,
        "host_install_cancel",
        json!({"host": "box", "id": "a"}),
    )
    .await
    .expect_err("an install is not stopped half-way");
    assert_eq!(
        format!("{refused:#}"),
        "River Pilot is being installed on box; past its upload an install runs to its end"
    );
    gate.notify_waiters();
    let installed = installing.await??;
    assert_eq!(installed["build"], "abc");
    assert_eq!(*installer.configs.lock(), ["seeded-model"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_install_answers_the_installers_error_and_frees_the_host() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path(), Arc::default())?;
    crate::host_install::register(
        &core,
        Arc::new(StandIn {
            error: Some("a script on box failed (exit status: 1): disk full"),
            ..StandIn::default()
        }),
    );
    for id in ["a", "b"] {
        let failed = user(&core, "host_install", json!({"host": "box", "id": id}))
            .await
            .expect_err("the install fails");
        assert_eq!(
            format!("{failed:#}"),
            "a script on box failed (exit status: 1): disk full"
        );
    }
    assert!(
        crate::config::Hosts::load()?.host("box").is_none(),
        "an install adds no host; the window does once it went through"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_installs_and_only_where_an_installer_is() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path(), Arc::default())?;
    let missing = user(&core, "host_check", json!({"host": "box", "id": "a"}))
        .await
        .expect_err("no installer");
    assert_eq!(
        format!("{missing:#}"),
        "This daemon cannot install River Pilot on other hosts"
    );
    crate::host_install::register(&core, Arc::new(StandIn::default()));
    for actor in [
        Actor::Peer("vm".into()),
        Actor::Agent("thread".into()),
        Actor::RemoteControl,
    ] {
        for method in crate::host_install::METHODS {
            let refused = call(
                &core,
                actor.clone(),
                method,
                json!({"host": "box", "id": "a"}),
            )
            .await
            .expect_err("only the user");
            assert_eq!(
                format!("{refused:#}"),
                "Only this computer's user may install River Pilot on its hosts"
            );
        }
    }
    let bad = user(
        &core,
        "host_check",
        json!({"host": "-oProxyCommand=x", "id": "a"}),
    )
    .await
    .expect_err("not an ssh destination");
    assert!(format!("{bad:#}").contains("must be one word"), "{bad:#}");
    Ok(())
}

/// A stop and the installer's close each claim the window, so exactly one
/// wins: a stop that lost refuses, and an install that lost goes no further.
#[test]
fn a_stop_and_an_uploads_end_never_both_win() {
    let stopped = Stoppable::default();
    assert!(
        !stopped.stop(),
        "nothing stops an install before its upload"
    );
    stopped.open();
    assert!(stopped.stop());
    assert!(!stopped.close(), "a stopped install goes no further");
    let finished = Stoppable::default();
    finished.open();
    assert!(finished.close());
    assert!(!finished.stop(), "nothing stops an install past its upload");
    let skipped = Stoppable::default();
    assert!(skipped.close(), "an install with nothing to upload goes on");
}

/// An installer whose install opens its stop window and then waits for
/// `proceed`, handing the test its window so the test can claim the
/// upload's end itself: a stop and the end race on the one claim.
#[derive(Default)]
struct Racing {
    window: Mutex<Option<Arc<Stoppable>>>,
    started: Arc<Notify>,
    proceed: Arc<Notify>,
}

impl Installer for Racing {
    fn check(&self, _: &str, _: Show) -> Work {
        Box::pin(async { Ok(json!({"riverPilot": "missing"})) })
    }

    fn install(&self, _: &str, _: Config, _: Show, stoppable: Arc<Stoppable>) -> Work {
        stoppable.open();
        *self.window.lock() = Some(stoppable.clone());
        let (started, proceed) = (self.started.clone(), self.proceed.clone());
        Box::pin(async move {
            let proceeding = proceed.notified();
            tokio::pin!(proceeding);
            proceeding.as_mut().enable();
            started.notify_one();
            proceeding.await;
            if !stoppable.close() {
                bail!("canceled at the end of its upload");
            }
            Ok(json!({"build": "abc"}))
        })
    }
}

/// A cancel and the upload's end at once, the cancel claiming first: the
/// cancel is taken, and the end, losing, goes no further.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_that_claims_before_the_uploads_end_stops_the_install() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path(), Arc::default())?;
    let installer = Arc::new(Racing::default());
    crate::host_install::register(&core, installer.clone());
    let installing = {
        let core = core.clone();
        tokio::spawn(
            async move { user(&core, "host_install", json!({"host": "box", "id": "a"})).await },
        )
    };
    installer.started.notified().await;
    let window = installer
        .window
        .lock()
        .clone()
        .expect("the install opened its window");
    user(
        &core,
        "host_install_cancel",
        json!({"host": "box", "id": "a"}),
    )
    .await?;
    assert!(!window.close(), "the upload's end loses to the cancel");
    let canceled = tokio::time::timeout(Duration::from_secs(10), installing)
        .await??
        .expect_err("a canceled install fails");
    assert_eq!(
        format!("{canceled:#}"),
        "Installing River Pilot on box was canceled"
    );
    Ok(())
}

/// A cancel and the upload's end at once, the end claiming first: the
/// cancel is refused, and the install runs to its end.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_that_claims_after_the_uploads_end_is_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path(), Arc::default())?;
    let installer = Arc::new(Racing::default());
    crate::host_install::register(&core, installer.clone());
    let installing = {
        let core = core.clone();
        tokio::spawn(
            async move { user(&core, "host_install", json!({"host": "box", "id": "a"})).await },
        )
    };
    installer.started.notified().await;
    let window = installer
        .window
        .lock()
        .clone()
        .expect("the install opened its window");
    assert!(window.close(), "the upload's end claims first");
    let refused = user(
        &core,
        "host_install_cancel",
        json!({"host": "box", "id": "a"}),
    )
    .await
    .expect_err("a cancel past the upload is refused");
    assert_eq!(
        format!("{refused:#}"),
        "River Pilot is being installed on box; past its upload an install runs to its end"
    );
    installer.proceed.notify_one();
    let installed = tokio::time::timeout(Duration::from_secs(10), installing).await???;
    assert_eq!(installed["build"], "abc");
    Ok(())
}
