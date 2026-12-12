use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::*;
use crate::action::{Action, Actor, dispatch};
use crate::app::{Core, Events};
use crate::model::{ApprovalRule, Workspace};
use crate::session::{CallPolicy, Request, handle, handle_in_with_policy};
use crate::simulator::lifecycle::{self, Booted, LIFECYCLE_CAPABILITY, Machine};
use crate::simulator::tool::{self, Operation};
use crate::simulator::{Cancel, Error};
use crate::workflow;

/// Deadlock guard for event-driven waits and spawned test tasks under heavy CI load.
const WAIT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct RecordedEvents {
    events: Mutex<Vec<(String, Value)>>,
    notify: Notify,
}

impl Events for RecordedEvents {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.events.lock().push((name.to_owned(), payload));
        self.notify.notify_waiters();
        Ok(())
    }
}

impl RecordedEvents {
    fn pending_approvals(&self, thread_id: &str) -> Vec<(String, Option<String>)> {
        self.events
            .lock()
            .iter()
            .filter_map(|(name, payload)| {
                if name != "river-pilot-event" {
                    return None;
                }
                let item = payload.get("item")?;
                if item.get("threadId")?.as_str()? != thread_id {
                    return None;
                }
                if item.get("kind")?.as_str()? != "approval" {
                    return None;
                }
                if item.get("state")?.as_str()? != "pending" {
                    return None;
                }
                let req = item.get("request")?;
                let id = req.get("id")?.as_str()?.to_owned();
                let reason = req.get("reason").and_then(Value::as_str).map(str::to_owned);
                Some((id, reason))
            })
            .collect()
    }

    fn opened_documents(&self, thread_id: &str) -> usize {
        self.events
            .lock()
            .iter()
            .filter(|(name, payload)| {
                name == "river-pilot-open-document" && payload.as_str() == Some(thread_id)
            })
            .count()
    }
}

fn core_with_thread() -> Result<(tempfile::TempDir, Core, Arc<RecordedEvents>, String)> {
    let root = tempfile::tempdir()?;
    let events = Arc::new(RecordedEvents::default());
    let core = crate::session_tests::core_with(root.path(), events.clone())?;
    let thread_id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &thread_id,
        "Simulator test",
        Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok((root, core, events, thread_id))
}

async fn wait_for_approval(
    events: &RecordedEvents,
    thread_id: &str,
    index: usize,
) -> (String, Option<String>) {
    tokio::time::timeout(WAIT, async {
        loop {
            let notified = events.notify.notified();
            tokio::pin!(notified);
            // Register before reading `events` so an `emit()` racing with the check cannot be lost.
            notified.as_mut().enable();
            if let Some(found) = events.pending_approvals(thread_id).get(index) {
                return found.clone();
            }
            notified.await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let pending = events.pending_approvals(thread_id);
        panic!("timed out after {WAIT:?} waiting for approval #{index}; seen {pending:?}")
    })
}

async fn await_call(
    label: &str,
    handle: tokio::task::JoinHandle<Result<Value>>,
) -> Result<Result<Value>> {
    tokio::time::timeout(WAIT, handle)
        .await
        .with_context(|| format!("timed out after {WAIT:?} waiting for {label}"))?
        .with_context(|| format!("{label} task panicked"))
}

type ReleaseGate = Arc<(parking_lot::Mutex<bool>, parking_lot::Condvar)>;

struct FakeMachine {
    boots: AtomicUsize,
    shutdowns: AtomicUsize,
    installs: AtomicUsize,
    launches: AtomicUsize,
    open_urls: AtomicUsize,
    boot_started: AtomicBool,
    gate: Mutex<Option<(mpsc::Sender<()>, ReleaseGate)>>,
    instance_gate: Mutex<Option<(mpsc::Sender<()>, ReleaseGate)>>,
    sleep_until_cancel: AtomicBool,
    entered: Mutex<Option<mpsc::Sender<()>>>,
}

impl FakeMachine {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            boots: AtomicUsize::new(0),
            shutdowns: AtomicUsize::new(0),
            installs: AtomicUsize::new(0),
            launches: AtomicUsize::new(0),
            open_urls: AtomicUsize::new(0),
            boot_started: AtomicBool::new(true),
            gate: Mutex::new(None),
            instance_gate: Mutex::new(None),
            sleep_until_cancel: AtomicBool::new(false),
            entered: Mutex::new(None),
        })
    }

    fn arm_boot_gate(&self) -> (mpsc::Receiver<()>, ReleaseGate) {
        let (tx, rx) = mpsc::channel();
        let release = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
        *self.gate.lock() = Some((tx, Arc::clone(&release)));
        (rx, release)
    }

    fn arm_instance_gate(&self) -> (mpsc::Receiver<()>, ReleaseGate) {
        let (tx, rx) = mpsc::channel();
        let release = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
        *self.instance_gate.lock() = Some((tx, Arc::clone(&release)));
        (rx, release)
    }

    fn arm_sleep_until_cancel(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        *self.entered.lock() = Some(tx);
        self.sleep_until_cancel.store(true, Ordering::SeqCst);
        rx
    }
}

impl Machine for FakeMachine {
    fn boot(&self, _udid: &str, cancel: &Cancel) -> crate::simulator::Result<bool> {
        self.boots.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = self.entered.lock().take() {
            let _ = tx.send(());
        }
        if self.sleep_until_cancel.load(Ordering::SeqCst) {
            cancel.sleep(Duration::from_secs(60))?;
            return Ok(true);
        }
        if let Some((tx, release)) = self.gate.lock().take() {
            let _ = tx.send(());
            let (lock, cv) = &*release;
            let mut open = lock.lock();
            while !*open {
                cv.wait(&mut open);
            }
        }
        cancel.check()?;
        Ok(self.boot_started.load(Ordering::SeqCst))
    }

    fn shutdown(&self, _udid: &str, cancel: &Cancel) -> crate::simulator::Result<()> {
        self.shutdowns.fetch_add(1, Ordering::SeqCst);
        cancel.check()
    }

    fn instance(&self, udid: &str) -> std::result::Result<Booted, String> {
        if let Some((tx, release)) = self.instance_gate.lock().take() {
            let _ = tx.send(());
            let (lock, cv) = &*release;
            let mut open = lock.lock();
            while !*open {
                cv.wait(&mut open);
            }
        }
        Ok(Booted {
            id: format!("fake-boot-{udid}"),
            at: None,
        })
    }

    fn is_off(&self, _udid: &str, _cancel: &Cancel) -> bool {
        false
    }

    fn wait(&self, delay: Duration, cancel: &Cancel) -> crate::simulator::Result<()> {
        cancel.sleep(delay)
    }

    fn devices(&self, cancel: &Cancel) -> crate::simulator::Result<Vec<crate::simulator::Device>> {
        cancel.check()?;
        Ok(Vec::new())
    }

    fn install(
        &self,
        _udid: &str,
        _app_path: &str,
        cancel: &Cancel,
    ) -> crate::simulator::Result<()> {
        cancel.check()?;
        self.installs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn launch(
        &self,
        _udid: &str,
        _bundle_id: &str,
        cancel: &Cancel,
    ) -> crate::simulator::Result<()> {
        cancel.check()?;
        self.launches.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn open_url(&self, _udid: &str, _url: &str, cancel: &Cancel) -> crate::simulator::Result<()> {
        cancel.check()?;
        self.open_urls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn consent_persists_per_device_and_global_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let ios_upper = "11111111-2222-3333-4444-555555555555";
    let ios_lower = "11111111-2222-3333-4444-555555555555".to_ascii_lowercase();
    let ios_other = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE";

    assert!(agent_tools_enabled(dir.path()));
    assert!(!is_device_allowed(dir.path(), "android:Pixel_10"));

    let granted = set_device_allowed(dir.path(), "android:Pixel_10", true).unwrap();
    assert!(granted.device_allowed);
    assert!(granted.agent_tools_enabled);
    assert!(is_device_allowed(dir.path(), "android:Pixel_10"));
    assert!(!is_device_allowed(dir.path(), ios_upper));

    // Stored as mode 0600 private file.
    let meta = fs_err::symlink_metadata(dir.path().join(CONSENT_FILE)).unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);

    // Case-insensitive iOS UUID canonicalization.
    set_device_allowed(dir.path(), &ios_lower, true).unwrap();
    assert!(is_device_allowed(dir.path(), ios_upper));
    assert!(!is_device_allowed(dir.path(), ios_other));

    // simctl selectors like "booted" / "all" are rejected and cannot bypass consent or
    // revocation when switching devices.
    assert!(set_device_allowed(dir.path(), "booted", true).is_err());
    assert!(set_device_allowed(dir.path(), "all", true).is_err());
    assert!(!is_device_allowed(dir.path(), "booted"));
    assert!(!is_device_allowed(dir.path(), "all"));
    assert!(!consent_state(dir.path(), "booted").device_allowed);

    let mut booted_op = Operation::Shutdown {
        udid: "booted".into(),
    };
    assert!(booted_op.normalize_udid().is_err());

    let mut concrete_op = Operation::Shutdown {
        udid: ios_lower.clone(),
    };
    assert_eq!(
        concrete_op.normalize_udid().unwrap().as_deref(),
        Some(ios_upper)
    );

    // Revoking the concrete UUID immediately revokes consent for that device.
    set_device_allowed(dir.path(), ios_upper, false).unwrap();
    assert!(!is_device_allowed(dir.path(), &ios_lower));
    assert!(!is_device_allowed(dir.path(), "booted"));

    let disabled = set_agent_tools_enabled(dir.path(), false).unwrap();
    assert!(!disabled.agent_tools_enabled);
    assert!(!agent_tools_enabled(dir.path()));
    // Device consent stays preserved even when globally toggled off and back on.
    assert!(consent_state(dir.path(), "android:Pixel_10").device_allowed);

    let revoked = set_device_allowed(dir.path(), "android:Pixel_10", false).unwrap();
    assert!(!revoked.device_allowed);
    assert!(!is_device_allowed(dir.path(), "android:Pixel_10"));
}

#[test]
fn corrupt_or_unreadable_consent_file_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CONSENT_FILE);
    fs_err::write(&path, b"{not json").unwrap();
    fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!agent_tools_enabled(dir.path()));
    assert!(!is_device_allowed(dir.path(), "android:Pixel_10"));

    // Wrong mode (0644) is also refused and fails closed.
    fs_err::write(
        &path,
        br#"{"agentToolsEnabled":true,"allowedDevices":["android:Pixel_10"]}"#,
    )
    .unwrap();
    fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!agent_tools_enabled(dir.path()));
    assert!(!is_device_allowed(dir.path(), "android:Pixel_10"));

    // An explicit user toggle rewrites a clean mode-0600 file.
    let enabled = set_agent_tools_enabled(dir.path(), true).unwrap();
    assert!(enabled.agent_tools_enabled);
    assert!(agent_tools_enabled(dir.path()));
    let meta = fs_err::symlink_metadata(&path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
}

#[test]
fn local_probe_verifies_same_machine_and_rejects_invalid_symlinks_modes_and_content() {
    assert!(!verify_local_probe("../etc/passwd"));
    assert!(!verify_local_probe("too-short"));
    assert!(!verify_local_probe("00000000-0000-0000-0000-000000000000"));
    assert!(!verify_local_probe(
        "00000000-0000-0000-0000-000000000000:00000000-0000-0000-0000-000000000000"
    ));
    assert!(!verify_local_probe(
        "00000000-0000-0000-0000-../000000000:11111111-1111-4111-8111-111111111111"
    ));

    let token = {
        let probe = LocalProbe::create().unwrap();
        let (id, secret) = probe
            .token()
            .split_once(':')
            .expect("probe token must be <id>:<secret>");
        assert_ne!(id, secret, "filename id must be distinct from file secret");
        assert!(verify_local_probe(probe.token()));
        // Another local user reading `/tmp` sees only `<id>`, never `<secret>`.
        assert!(!verify_local_probe(&format!("{id}:{id}")));
        assert!(!verify_local_probe(id));
        probe.token().to_owned()
    };
    // Removed automatically on Drop.
    assert!(!verify_local_probe(&token));

    // Detailed rejections in an isolated probe directory.
    let dir = tempfile::tempdir().unwrap();
    let probe = LocalProbe::create_in(dir.path()).unwrap();
    let (probe_id, probe_secret) = probe.token().split_once(':').unwrap();
    let probe_path = dir.path().join(format!("river-pilot-sim-local-{probe_id}"));
    assert_eq!(fs_err::read_to_string(&probe_path).unwrap(), probe_secret);
    assert!(verify_local_probe_in(dir.path(), probe.token()));
    assert!(!verify_local_probe_in(
        dir.path(),
        &format!("{probe_id}:{probe_id}")
    ));
    drop(probe);
    assert!(!probe_path.exists());

    // 1. Symlink to a valid file with the matching secret is rejected.
    let symlink_id = uuid::Uuid::new_v4().to_string();
    let symlink_secret = uuid::Uuid::new_v4().to_string();
    let symlink_token = format!("{symlink_id}:{symlink_secret}");
    let target = dir.path().join("target-probe");
    fs_err::write(&target, &symlink_secret).unwrap();
    fs_err::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(
        &target,
        dir.path()
            .join(format!("river-pilot-sim-local-{symlink_id}")),
    )
    .unwrap();
    assert!(!verify_local_probe_in(dir.path(), &symlink_token));

    // 2. Non-regular file (directory) is rejected.
    let dir_id = uuid::Uuid::new_v4().to_string();
    let dir_secret = uuid::Uuid::new_v4().to_string();
    let dir_token = format!("{dir_id}:{dir_secret}");
    let dir_probe = dir.path().join(format!("river-pilot-sim-local-{dir_id}"));
    fs_err::create_dir(&dir_probe).unwrap();
    fs_err::set_permissions(&dir_probe, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!verify_local_probe_in(dir.path(), &dir_token));

    // 3. Wrong mode (0644 instead of 0600) is rejected.
    let mode_id = uuid::Uuid::new_v4().to_string();
    let mode_secret = uuid::Uuid::new_v4().to_string();
    let mode_token = format!("{mode_id}:{mode_secret}");
    let mode_probe = dir.path().join(format!("river-pilot-sim-local-{mode_id}"));
    fs_err::write(&mode_probe, &mode_secret).unwrap();
    fs_err::set_permissions(&mode_probe, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!verify_local_probe_in(dir.path(), &mode_token));

    // 4. Mismatched or oversized content is rejected.
    let content_id = uuid::Uuid::new_v4().to_string();
    let content_secret = uuid::Uuid::new_v4().to_string();
    let content_token = format!("{content_id}:{content_secret}");
    let content_probe = dir
        .path()
        .join(format!("river-pilot-sim-local-{content_id}"));
    fs_err::write(&content_probe, "00000000-0000-0000-0000-000000000000").unwrap();
    fs_err::set_permissions(&content_probe, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!verify_local_probe_in(dir.path(), &content_token));
    fs_err::write(&content_probe, format!("{content_secret}extra")).unwrap();
    assert!(!verify_local_probe_in(dir.path(), &content_token));
}

#[test]
fn verify_local_probe_rejects_toctou_swap_after_initial_stat() {
    let dir = tempfile::tempdir().unwrap();
    let probe = LocalProbe::create_in(dir.path()).unwrap();
    let (id, secret) = probe.token().split_once(':').unwrap();
    let path = dir.path().join(format!("river-pilot-sim-local-{id}"));

    // Swap mode from 0600 to 0644 right between `symlink_metadata` and `open`: the post-open
    // `fstat` check (`verify_probe_fd`) must still reject it.
    let verified = verify_local_probe_in_with_hook(dir.path(), probe.token(), || {
        fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    });
    assert!(
        !verified,
        "post-open fstat re-check must reject mode change after symlink_metadata"
    );

    // Direct descriptor verification also rejects wrong mode and oversized bodies.
    let wrong_mode = dir.path().join("fd-wrong-mode");
    fs_err::write(&wrong_mode, secret).unwrap();
    fs_err::set_permissions(&wrong_mode, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!verify_probe_fd(
        fs_err::File::open(&wrong_mode).unwrap(),
        secret
    ));

    let oversized = dir.path().join("fd-oversized");
    fs_err::write(&oversized, format!("{secret}!")).unwrap();
    fs_err::set_permissions(&oversized, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!verify_probe_fd(
        fs_err::File::open(&oversized).unwrap(),
        secret
    ));
}

#[test]
fn verify_local_probe_rejects_fifo_and_symlinked_consent_file_fails_closed() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Real Unix FIFO at probe path fails closed immediately without blocking.
    let fifo_id = uuid::Uuid::new_v4().to_string();
    let fifo_secret = uuid::Uuid::new_v4().to_string();
    let fifo_path = dir.path().join(format!("river-pilot-sim-local-{fifo_id}"));
    let c_path = std::ffi::CString::new(fifo_path.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated path string read by `mkfifo`.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");
    assert!(!verify_local_probe_in(
        dir.path(),
        &format!("{fifo_id}:{fifo_secret}")
    ));

    // 2. Symlinked `simulator-consent.json` pointing at a valid mode-0600 file fails closed.
    let udid = "11111111-2222-3333-4444-555555555555";
    let real_consent = dir.path().join("real-consent.json");
    fs_err::write(
        &real_consent,
        format!(r#"{{"agentToolsEnabled":true,"allowedDevices":["{udid}"]}}"#),
    )
    .unwrap();
    fs_err::set_permissions(&real_consent, std::fs::Permissions::from_mode(0o600)).unwrap();
    let root = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(&real_consent, root.path().join(CONSENT_FILE)).unwrap();
    assert!(!agent_tools_enabled(root.path()));
    assert!(!is_device_allowed(root.path(), udid));
}

#[test]
fn simulator_rpc_requests_require_consent_capability_for_rollback_safety() {
    let consent_req = Request::SimulatorConsent {
        op: "get".into(),
        udid: Some("11111111-2222-3333-4444-555555555555".into()),
        allowed: None,
        enabled: None,
        local_probe: "00000000-0000-0000-0000-000000000000".into(),
    };
    let lifecycle_with_probe = Request::SimulatorLifecycle {
        op: "boot".into(),
        udid: Some("11111111-2222-3333-4444-555555555555".into()),
        owner: "pane:00000000-0000-4000-8000-000000000000".into(),
        generation: Some(1),
        local_probe: Some("00000000-0000-0000-0000-000000000000".into()),
        thread: None,
    };
    let lifecycle_legacy = Request::SimulatorLifecycle {
        op: "boot".into(),
        udid: Some("11111111-2222-3333-4444-555555555555".into()),
        owner: "pane:00000000-0000-4000-8000-000000000000".into(),
        generation: Some(1),
        local_probe: None,
        thread: None,
    };
    assert_eq!(consent_req.requires(), Some(CONSENT_CAPABILITY));
    assert!(consent_req.only_while_connected());
    assert_eq!(lifecycle_with_probe.requires(), Some(CONSENT_CAPABILITY));
    assert_eq!(lifecycle_legacy.requires(), Some(LIFECYCLE_CAPABILITY));

    for rule in [ApprovalRule::SimulatorAction, ApprovalRule::SimulatorDevice] {
        let bare = Request::Act {
            action: Action::RevokeGrant {
                id: "thread-1".into(),
                rule,
            },
        };
        assert_eq!(bare.requires(), Some(CONSENT_CAPABILITY));
        let wrapped = Request::Command {
            command: crate::receipts::Command {
                id: "cmd-1".into(),
                at: 0,
            },
            run: Box::new(bare),
        };
        assert_eq!(wrapped.requires(), Some(CONSENT_CAPABILITY));
    }

    let legacy_revoke = Request::Act {
        action: Action::RevokeGrant {
            id: "thread-1".into(),
            rule: ApprovalRule::Shell,
        },
    };
    assert_eq!(
        legacy_revoke.requires(),
        Some(crate::link::APPROVE_FOR_THREAD)
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&CONSENT_CAPABILITY));
}

#[tokio::test(flavor = "multi_thread")]
async fn request_simulator_consent_refuses_peers_and_invalid_probes() -> Result<()> {
    let (_root, core, _events, _thread_id) = core_with_thread()?;
    let udid = "11111111-2222-3333-4444-555555555555";
    let probe = LocalProbe::create()?;

    // Remote / linked peer, phone, and agent actors are refused even with a valid local probe.
    for actor in [
        Actor::Peer("remote-host".into()),
        Actor::RemoteControl,
        Actor::Agent("thread-1".into()),
    ] {
        for req in [
            Request::SimulatorConsent {
                op: "local_check".into(),
                udid: None,
                allowed: None,
                enabled: None,
                local_probe: probe.token().to_owned(),
            },
            Request::SimulatorConsent {
                op: "get".into(),
                udid: Some(udid.into()),
                allowed: None,
                enabled: None,
                local_probe: probe.token().to_owned(),
            },
            Request::SimulatorConsent {
                op: "set_device".into(),
                udid: Some(udid.into()),
                allowed: Some(true),
                enabled: None,
                local_probe: probe.token().to_owned(),
            },
            Request::SimulatorConsent {
                op: "set_enabled".into(),
                udid: None,
                allowed: None,
                enabled: Some(false),
                local_probe: probe.token().to_owned(),
            },
        ] {
            assert!(
                handle(&core, actor.clone(), req).await.is_err(),
                "{actor:?} must be refused on SimulatorConsent"
            );
        }
    }

    // Actor::User with an invalid / missing / traversal / wrong-content probe is refused.
    for bad in ["", "../etc/passwd", "00000000-0000-0000-0000-000000000000"] {
        let get = handle(
            &core,
            Actor::User,
            Request::SimulatorConsent {
                op: "get".into(),
                udid: Some(udid.into()),
                allowed: None,
                enabled: None,
                local_probe: bad.into(),
            },
        )
        .await?;
        assert_eq!(get, json!({ "supported": false }));

        for req in [
            Request::SimulatorConsent {
                op: "local_check".into(),
                udid: None,
                allowed: None,
                enabled: None,
                local_probe: bad.into(),
            },
            Request::SimulatorConsent {
                op: "set_device".into(),
                udid: Some(udid.into()),
                allowed: Some(true),
                enabled: None,
                local_probe: bad.into(),
            },
            Request::SimulatorConsent {
                op: "set_enabled".into(),
                udid: None,
                allowed: None,
                enabled: Some(false),
                local_probe: bad.into(),
            },
        ] {
            assert!(
                handle(&core, Actor::User, req).await.is_err(),
                "bad probe {bad:?} must be refused"
            );
        }
    }
    assert!(!is_device_allowed(&core.state.root, udid));

    // Actor::User with a valid local probe succeeds for all ops.
    assert_eq!(
        handle(
            &core,
            Actor::User,
            Request::SimulatorConsent {
                op: "local_check".into(),
                udid: None,
                allowed: None,
                enabled: None,
                local_probe: probe.token().to_owned(),
            },
        )
        .await?,
        json!({ "supported": true })
    );
    assert_eq!(
        handle(
            &core,
            Actor::User,
            Request::SimulatorConsent {
                op: "get".into(),
                udid: Some(udid.into()),
                allowed: None,
                enabled: None,
                local_probe: probe.token().to_owned(),
            },
        )
        .await?,
        json!({
            "supported": true,
            "state": {
                "agentToolsEnabled": true,
                "deviceAllowed": false,
                "isolationMode": "isolated",
                "deviceIsolated": true,
                "deviceSharedOverride": false,
            }
        })
    );
    assert_eq!(
        handle(
            &core,
            Actor::User,
            Request::SimulatorConsent {
                op: "set_device".into(),
                udid: Some(udid.into()),
                allowed: Some(true),
                enabled: None,
                local_probe: probe.token().to_owned(),
            },
        )
        .await?,
        json!({
            "supported": true,
            "state": {
                "agentToolsEnabled": true,
                "deviceAllowed": true,
                "isolationMode": "isolated",
                "deviceIsolated": true,
                "deviceSharedOverride": false,
            }
        })
    );
    assert!(is_device_allowed(&core.state.root, udid));
    assert_eq!(
        handle(
            &core,
            Actor::User,
            Request::SimulatorConsent {
                op: "set_enabled".into(),
                udid: None,
                allowed: None,
                enabled: Some(false),
                local_probe: probe.token().to_owned(),
            },
        )
        .await?,
        json!({
            "supported": true,
            "state": {
                "agentToolsEnabled": false,
                "deviceAllowed": false,
                "isolationMode": "isolated",
                "deviceIsolated": true,
                "deviceSharedOverride": false,
            }
        })
    );
    assert!(!agent_tools_enabled(&core.state.root));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn request_simulator_lifecycle_preserves_part2_compat_and_checks_local_probe() -> Result<()> {
    let (_root, core, _events, _thread_id) = core_with_thread()?;
    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let udid = "11111111-2222-3333-4444-555555555555";
    let owner = format!("pane:{}", uuid::Uuid::new_v4());

    // Part-2 wire payload omits `local_probe`: deserializes cleanly and succeeds.
    let part2_request: Request = serde_json::from_value(json!({
        "request": "simulator_lifecycle",
        "op": "boot",
        "udid": udid,
        "owner": owner,
    }))?;
    assert_eq!(
        handle(&core, Actor::User, part2_request).await?,
        json!({ "supported": true })
    );
    assert_eq!(fake.boots.load(Ordering::SeqCst), 1);

    // Part-3 payload with a mismatched/foreign `local_probe` returns `{"supported": false}`
    // without touching the device.
    let bad_probe_req = Request::SimulatorLifecycle {
        op: "boot".into(),
        udid: Some(udid.into()),
        owner: owner.clone(),
        generation: None,
        local_probe: Some("00000000-0000-0000-0000-000000000000".into()),
        thread: None,
    };
    assert_eq!(
        handle(&core, Actor::User, bad_probe_req).await?,
        json!({ "supported": false })
    );
    assert_eq!(fake.boots.load(Ordering::SeqCst), 1);

    // Part-3 payload with a valid `local_probe` runs normally.
    let probe = LocalProbe::create()?;
    let valid_probe_req = Request::SimulatorLifecycle {
        op: "shutdown".into(),
        udid: Some(udid.into()),
        owner: owner.clone(),
        generation: None,
        local_probe: Some(probe.token().to_owned()),
        thread: None,
    };
    assert_eq!(
        handle(&core, Actor::User, valid_probe_req).await?,
        json!({ "supported": true })
    );
    assert_eq!(fake.shutdowns.load(Ordering::SeqCst), 1);

    // Peer actors are refused even with a valid local probe.
    let peer_req = Request::SimulatorLifecycle {
        op: "boot".into(),
        udid: Some(udid.into()),
        owner,
        generation: None,
        local_probe: Some(probe.token().to_owned()),
        thread: None,
    };
    assert!(
        handle(&core, Actor::Peer("remote".into()), peer_req)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_denies_unconsented_device_persists_approval_and_auto_opens_pane() -> Result<()> {
    let (_root, core, events, thread_id) = core_with_thread()?;
    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let udid = "22222222-3333-4444-5555-666666666666";

    // 1. Declining first-time device consent aborts without booting or opening the pane.
    let decline_call = {
        let core = core.clone();
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            workflow::execute_simulator(
                &core,
                &thread_id,
                &json!({"action": "boot", "udid": udid}),
                true,
            )
            .await
        })
    };
    let (req_id, reason) = wait_for_approval(&events, &thread_id, 0).await;
    assert_eq!(reason.as_deref(), Some("simulator_device"));
    assert_eq!(fake.boots.load(Ordering::SeqCst), 0);

    // Per-device consent cannot be granted for a whole thread via `for_thread: true`.
    assert!(
        dispatch(
            &core,
            Actor::User,
            Action::Approve {
                id: thread_id.clone(),
                request: req_id.clone(),
                allow: true,
                answers: Default::default(),
                for_thread: true,
            },
        )
        .await
        .is_err()
    );

    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: thread_id.clone(),
            request: req_id,
            allow: false,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;
    let err = await_call("declined device consent call", decline_call)
        .await?
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("declined agent access"),
        "{err:#}"
    );
    assert_eq!(fake.boots.load(Ordering::SeqCst), 0);
    assert!(!is_device_allowed(&core.state.root, udid));
    assert_eq!(events.opened_documents(&thread_id), 0);

    // 2. Approving first-time device consent persists it, boots the device, and opens the pane.
    let allow_call = {
        let core = core.clone();
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            workflow::execute_simulator(
                &core,
                &thread_id,
                &json!({"action": "boot", "udid": udid}),
                true,
            )
            .await
        })
    };
    let (req_id2, reason2) = wait_for_approval(&events, &thread_id, 1).await;
    assert_eq!(reason2.as_deref(), Some("simulator_device"));
    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: thread_id.clone(),
            request: req_id2,
            allow: true,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;
    let outcome = await_call("approved device consent call", allow_call).await??;
    assert_eq!(outcome, json!({"booted": udid}));
    assert_eq!(fake.boots.load(Ordering::SeqCst), 1);
    assert!(is_device_allowed(&core.state.root, udid));
    assert_eq!(events.opened_documents(&thread_id), 1);
    assert_eq!(
        core.state.store.lock().thread(&thread_id)?.document,
        "simulator"
    );

    // 3. Subsequent calls on the same device need no second consent prompt; shutdown does not
    // auto-open the pane again.
    let shut = workflow::execute_simulator(
        &core,
        &thread_id,
        &json!({"action": "shutdown", "udid": udid}),
        true,
    )
    .await?;
    assert_eq!(shut, json!({"shutdown": udid}));
    assert_eq!(events.pending_approvals(&thread_id).len(), 2);
    assert_eq!(events.opened_documents(&thread_id), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_serializes_concurrent_device_consent_prompts() -> Result<()> {
    let (_root, core, events, thread_id) = core_with_thread()?;
    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let udid = "33333333-4444-5555-6666-777777777777";

    let first = {
        let core = core.clone();
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            workflow::execute_simulator(
                &core,
                &thread_id,
                &json!({"action": "boot", "udid": udid}),
                true,
            )
            .await
        })
    };
    let second = {
        let core = core.clone();
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            workflow::execute_simulator(
                &core,
                &thread_id,
                &json!({"action": "boot", "udid": udid.to_ascii_lowercase()}),
                true,
            )
            .await
        })
    };

    let (req_id, reason) = wait_for_approval(&events, &thread_id, 0).await;
    assert_eq!(reason.as_deref(), Some("simulator_device"));
    tokio::task::yield_now().await;
    assert_eq!(events.pending_approvals(&thread_id).len(), 1);

    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: thread_id.clone(),
            request: req_id,
            allow: true,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;

    let (r1, r2) = tokio::time::timeout(WAIT, async { tokio::join!(first, second) })
        .await
        .with_context(|| {
            format!("timed out after {WAIT:?} waiting for serialized device consent calls")
        })?;
    r1??;
    r2??;
    assert_eq!(events.pending_approvals(&thread_id).len(), 1);
    assert_eq!(fake.boots.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_refuses_all_calls_when_agent_tools_disabled() -> Result<()> {
    let (_root, core, events, thread_id) = core_with_thread()?;
    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let udid = "44444444-5555-6666-7777-888888888888";

    set_device_allowed(&core.state.root, udid, true)?;
    set_agent_tools_enabled(&core.state.root, false)?;

    for input in [
        json!({"action": "list"}),
        json!({"action": "boot", "udid": udid}),
        json!({"action": "shutdown", "udid": udid}),
    ] {
        let err = workflow::execute_simulator(&core, &thread_id, &input, true)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("Agent simulator access is disabled"),
            "{err:#}"
        );
    }
    assert_eq!(fake.boots.load(Ordering::SeqCst), 0);
    assert_eq!(fake.shutdowns.load(Ordering::SeqCst), 0);
    assert!(events.pending_approvals(&thread_id).is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_prompts_simulator_action_and_supports_thread_grant_and_revoke() -> Result<()> {
    let (_root, core, events, thread_id) = core_with_thread()?;
    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let udid = "55555555-6666-7777-8888-999999999999";
    set_device_allowed(&core.state.root, udid, true)?;

    // Install, Launch, and OpenUrl each prompt `simulator_action` and abort when declined.
    for (idx, input) in [
        json!({"action": "install", "udid": udid, "app_path": "/tmp/app.app"}),
        json!({"action": "launch", "udid": udid, "bundle_id": "ai.example.app"}),
        json!({"action": "open_url", "udid": udid, "url": "https://example.com"}),
    ]
    .into_iter()
    .enumerate()
    {
        let call = {
            let core = core.clone();
            let thread_id = thread_id.clone();
            tokio::spawn(async move {
                workflow::execute_simulator(&core, &thread_id, &input, true).await
            })
        };
        let (req_id, reason) = wait_for_approval(&events, &thread_id, idx).await;
        assert_eq!(reason.as_deref(), Some("simulator_action"));
        dispatch(
            &core,
            Actor::User,
            Action::Approve {
                id: thread_id.clone(),
                request: req_id,
                allow: false,
                answers: Default::default(),
                for_thread: false,
            },
        )
        .await?;
        let err = await_call(&format!("declined simulator action #{idx}"), call)
            .await?
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("declined this simulator action"),
            "{err:#}"
        );
    }
    assert_eq!(fake.installs.load(Ordering::SeqCst), 0);
    assert_eq!(fake.launches.load(Ordering::SeqCst), 0);
    assert_eq!(fake.open_urls.load(Ordering::SeqCst), 0);

    // Granting `simulator_action` for the thread persists in `thread.allowed` and skips prompting
    // on the next action until revoked via `Action::RevokeGrant`.
    let grant_call = {
        let core = core.clone();
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            workflow::execute_simulator(
                &core,
                &thread_id,
                &json!({"action": "open_url", "udid": udid, "url": "https://example.com"}),
                true,
            )
            .await
        })
    };
    let (req_id, reason) = wait_for_approval(&events, &thread_id, 3).await;
    assert_eq!(reason.as_deref(), Some("simulator_action"));
    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: thread_id.clone(),
            request: req_id,
            allow: true,
            answers: Default::default(),
            for_thread: true,
        },
    )
    .await?;
    let after_grant = await_call("granted open_url action", grant_call).await??;
    assert_eq!(after_grant, json!({"opened": "https://example.com"}));
    assert_eq!(fake.open_urls.load(Ordering::SeqCst), 1);
    assert_eq!(
        core.state.store.lock().thread(&thread_id)?.allowed,
        vec![ApprovalRule::SimulatorAction]
    );

    // With the grant held, the next `launch` passes approval without emitting a new card.
    let before = events.pending_approvals(&thread_id).len();
    let launched = workflow::execute_simulator(
        &core,
        &thread_id,
        &json!({"action": "launch", "udid": udid, "bundle_id": "ai.example.app"}),
        true,
    )
    .await?;
    assert_eq!(launched, json!({"launched": "ai.example.app"}));
    assert_eq!(fake.launches.load(Ordering::SeqCst), 1);
    assert_eq!(events.pending_approvals(&thread_id).len(), before);
    assert_eq!(events.opened_documents(&thread_id), 1);

    // Revoking `SimulatorAction` makes the next action prompt again.
    dispatch(
        &core,
        Actor::User,
        Action::RevokeGrant {
            id: thread_id.clone(),
            rule: ApprovalRule::SimulatorAction,
        },
    )
    .await?;
    assert!(
        core.state
            .store
            .lock()
            .thread(&thread_id)?
            .allowed
            .is_empty()
    );

    let after_revoke = {
        let core = core.clone();
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            workflow::execute_simulator(
                &core,
                &thread_id,
                &json!({"action": "launch", "udid": udid, "bundle_id": "ai.example.app"}),
                true,
            )
            .await
        })
    };
    let (req_id2, reason2) = wait_for_approval(&events, &thread_id, before).await;
    assert_eq!(reason2.as_deref(), Some("simulator_action"));
    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: thread_id.clone(),
            request: req_id2,
            allow: false,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;
    let err = await_call("post-revoke declined launch", after_revoke)
        .await?
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("declined this simulator action"),
        "{err:#}"
    );
    assert_eq!(fake.launches.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn consent_watcher_cancels_inflight_operation_on_device_or_global_revocation() -> Result<()> {
    for revoke_globally in [false, true] {
        let root = tempfile::tempdir()?;
        let fake = FakeMachine::new();
        let entered = fake.arm_sleep_until_cancel();
        let _lifecycle = lifecycle::install(root.path(), fake.clone());
        let udid = "66666666-7777-8888-9999-AAAAAAAAAAAA";
        set_device_allowed(root.path(), udid, true)?;

        let root_path = root.path().to_path_buf();
        let validate = move || -> crate::simulator::Result<()> {
            if !agent_tools_enabled(&root_path) {
                return Err(Error::Input("agent tools disabled".into()));
            }
            if !is_device_allowed(&root_path, udid) {
                return Err(Error::Input("device revoked".into()));
            }
            Ok(())
        };

        let running = tokio::spawn(tool::run_authorized(
            Operation::Boot {
                udid: udid.to_owned(),
            },
            root.path().to_path_buf(),
            "thread-1".to_owned(),
            validate,
        ));
        entered
            .recv_timeout(WAIT)
            .expect("boot never started in fake machine");

        if revoke_globally {
            set_agent_tools_enabled(root.path(), false)?;
        } else {
            set_device_allowed(root.path(), udid, false)?;
        }

        let err = tokio::time::timeout(WAIT, running)
            .await
            .expect("ConsentWatcher did not cancel in-flight boot in time")?
            .unwrap_err();
        let msg = format!("{err:#}");
        if revoke_globally {
            assert!(msg.contains("agent tools disabled"), "{msg}");
        } else {
            assert!(msg.contains("device revoked"), "{msg}");
        }
    }
    Ok(())
}

#[test]
fn checked_lifecycle_wrappers_revalidate_consent_inside_device_lock() {
    let udid = "77777777-8888-9999-AAAA-BBBBBBBBBBBB";

    // 1. `boot_checked`: consent revoked while waiting for the device lock -> never boots.
    {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeMachine::new();
        let (entered, release) = fake.arm_boot_gate();
        let lifecycle = lifecycle::install(root.path(), fake.clone());
        let holder = {
            let lifecycle = Arc::clone(&lifecycle);
            std::thread::spawn(move || lifecycle.boot(udid, "thread-a", &Cancel::default()))
        };
        entered.recv_timeout(WAIT).unwrap();

        let (started_tx, started_rx) = mpsc::channel();
        let allowed = Arc::new(AtomicBool::new(true));
        let waiter = {
            let lifecycle = Arc::clone(&lifecycle);
            let allowed = Arc::clone(&allowed);
            std::thread::spawn(move || {
                let _ = started_tx.send(());
                lifecycle.boot_checked(udid, "thread-b", &Cancel::default(), || {
                    if allowed.load(Ordering::SeqCst) {
                        Ok(())
                    } else {
                        Err(Error::Input("revoked before boot".into()))
                    }
                })
            })
        };
        started_rx.recv_timeout(WAIT).unwrap();
        allowed.store(false, Ordering::SeqCst);
        {
            let (lock, cv) = &*release;
            *lock.lock() = true;
            cv.notify_all();
        }
        holder.join().unwrap().unwrap();
        let err = waiter.join().unwrap().unwrap_err();
        assert_eq!(err, Error::Input("revoked before boot".into()));
        assert_eq!(fake.boots.load(Ordering::SeqCst), 1);
    }

    // 2. `shutdown_checked`: consent revoked while waiting for the device lock -> never shuts down.
    {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeMachine::new();
        let (entered, release) = fake.arm_boot_gate();
        let lifecycle = lifecycle::install(root.path(), fake.clone());
        let holder = {
            let lifecycle = Arc::clone(&lifecycle);
            std::thread::spawn(move || lifecycle.boot(udid, "thread-a", &Cancel::default()))
        };
        entered.recv_timeout(WAIT).unwrap();

        let (started_tx, started_rx) = mpsc::channel();
        let allowed = Arc::new(AtomicBool::new(true));
        let waiter = {
            let lifecycle = Arc::clone(&lifecycle);
            let allowed = Arc::clone(&allowed);
            std::thread::spawn(move || {
                let _ = started_tx.send(());
                lifecycle.shutdown_checked(udid, &Cancel::default(), || {
                    if allowed.load(Ordering::SeqCst) {
                        Ok(())
                    } else {
                        Err(Error::Input("revoked before shutdown".into()))
                    }
                })
            })
        };
        started_rx.recv_timeout(WAIT).unwrap();
        allowed.store(false, Ordering::SeqCst);
        {
            let (lock, cv) = &*release;
            *lock.lock() = true;
            cv.notify_all();
        }
        holder.join().unwrap().unwrap();
        let err = waiter.join().unwrap().unwrap_err();
        assert_eq!(err, Error::Input("revoked before shutdown".into()));
        assert_eq!(fake.shutdowns.load(Ordering::SeqCst), 0);
    }

    // 3. `acquire_checked`: consent revoked while waiting for the device lock -> never joins owners.
    {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeMachine::new();
        let (entered, release) = fake.arm_boot_gate();
        let lifecycle = lifecycle::install(root.path(), fake.clone());
        let holder = {
            let lifecycle = Arc::clone(&lifecycle);
            std::thread::spawn(move || lifecycle.boot(udid, "thread-a", &Cancel::default()))
        };
        entered.recv_timeout(WAIT).unwrap();

        let (started_tx, started_rx) = mpsc::channel();
        let allowed = Arc::new(AtomicBool::new(true));
        let waiter = {
            let lifecycle = Arc::clone(&lifecycle);
            let allowed = Arc::clone(&allowed);
            std::thread::spawn(move || {
                let _ = started_tx.send(());
                lifecycle.acquire_checked(udid, "thread-b", &Cancel::default(), || {
                    if allowed.load(Ordering::SeqCst) {
                        Ok(())
                    } else {
                        Err(Error::Input("revoked before acquire".into()))
                    }
                })
            })
        };
        started_rx.recv_timeout(WAIT).unwrap();
        allowed.store(false, Ordering::SeqCst);
        {
            let (lock, cv) = &*release;
            *lock.lock() = true;
            cv.notify_all();
        }
        holder.join().unwrap().unwrap();
        let err = waiter.join().unwrap().unwrap_err();
        assert_eq!(err, Error::Input("revoked before acquire".into()));
        // Only `thread-a` owns the device in `simulator-owned.json`, never `thread-b`.
        let owned = fs_err::read_to_string(root.path().join(lifecycle::OWNED_FILE)).unwrap();
        assert!(owned.contains("thread-a"), "{owned}");
        assert!(!owned.contains("thread-b"), "{owned}");
    }
}

#[test]
fn simulator_device_is_not_grantable_while_simulator_action_is() {
    assert!(!ApprovalRule::SimulatorDevice.grantable());
    assert!(ApprovalRule::SimulatorAction.grantable());
    assert!(ApprovalRule::Edits.grantable());
    assert!(ApprovalRule::Shell.grantable());
}

/// Older window (without `CONSENT_CAPABILITY` / `LIFECYCLE_CAPABILITY`) connected to a newer
/// daemon never bypasses per-device consent: unconsented devices stay blocked on approval and
/// are denied if declined.
#[tokio::test(flavor = "multi_thread")]
async fn older_window_connected_never_bypasses_daemon_consent() -> Result<()> {
    let (_root, core, events, thread_id) = core_with_thread()?;
    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let _legacy_window = lifecycle::legacy_window(&core.state.root);
    let udid = "88888888-9999-AAAA-BBBB-CCCCCCCCCCCC";

    let call = {
        let core = core.clone();
        let thread_id = thread_id.clone();
        tokio::spawn(async move {
            workflow::execute_simulator(
                &core,
                &thread_id,
                &json!({"action": "boot", "udid": udid}),
                true,
            )
            .await
        })
    };
    let (req_id, reason) = wait_for_approval(&events, &thread_id, 0).await;
    assert_eq!(reason.as_deref(), Some("simulator_device"));
    assert_eq!(fake.boots.load(Ordering::SeqCst), 0);

    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: thread_id.clone(),
            request: req_id,
            allow: false,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;
    let err = await_call("declined older-window consent call", call)
        .await?
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("declined agent access"),
        "{err:#}"
    );
    assert_eq!(fake.boots.load(Ordering::SeqCst), 0);
    assert!(!is_device_allowed(&core.state.root, udid));
    Ok(())
}

/// P1-1: revoking consent (or canceling) during `boot_checked`'s unlocked `machine.instance` read
/// shuts down the newly-started simulator, clears `simulator-owned.json`, and returns the error.
#[test]
fn boot_checked_revoked_during_unlocked_instance_read_shuts_down_and_clears_ownership() {
    let root = tempfile::tempdir().unwrap();
    let fake = FakeMachine::new();
    let (in_instance, release_instance) = fake.arm_instance_gate();
    let lifecycle = lifecycle::install(root.path(), fake.clone());
    let udid = "99999999-AAAA-BBBB-CCCC-DDDDDDDDDDDD";
    set_device_allowed(root.path(), udid, true).unwrap();

    let boot_thread = {
        let lifecycle = Arc::clone(&lifecycle);
        let root_path = root.path().to_path_buf();
        std::thread::spawn(move || {
            lifecycle.boot_checked(udid, "thread-revoked-in-gap", &Cancel::default(), || {
                if !is_device_allowed(&root_path, udid) {
                    return Err(Error::Input("device revoked".into()));
                }
                Ok(())
            })
        })
    };

    in_instance
        .recv_timeout(WAIT)
        .expect("boot_checked never reached unlocked instance()");
    set_device_allowed(root.path(), udid, false).unwrap();
    {
        let (lock, cv) = &*release_instance;
        *lock.lock() = true;
        cv.notify_all();
    }

    let err = boot_thread.join().unwrap().unwrap_err();
    assert_eq!(err, Error::Input("device revoked".into()));
    assert_eq!(fake.boots.load(Ordering::SeqCst), 1);
    assert_eq!(
        fake.shutdowns.load(Ordering::SeqCst),
        1,
        "revoked boot must shut down the newly-started simulator"
    );
    let owned_path = root.path().join(lifecycle::OWNED_FILE);
    assert!(
        !owned_path.exists()
            || !fs_err::read_to_string(&owned_path)
                .unwrap()
                .contains("thread-revoked-in-gap"),
        "revoked thread must not remain recorded in simulator-owned.json"
    );
}

/// P1-1: when another live owner (e.g. the Simulator pane) joins during `boot_checked`'s unlocked
/// `machine.instance` read and the agent loses consent in that gap, the simulator stays running
/// owned exclusively by the live owner while the agent still receives the revocation error.
#[tokio::test(flavor = "multi_thread")]
async fn boot_checked_revoked_during_unlocked_instance_read_keeps_device_when_other_owner_joined()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let fake = FakeMachine::new();
    let (in_instance, release_instance) = fake.arm_instance_gate();
    let lifecycle = lifecycle::install(root.path(), fake.clone());
    let udid = "99999999-AAAA-BBBB-CCCC-EEEEEEEEEEEE";
    let pane_owner = format!("pane:{}", uuid::Uuid::new_v4());
    set_device_allowed(root.path(), udid, true)?;

    let boot_thread = {
        let lifecycle = Arc::clone(&lifecycle);
        let root_path = root.path().to_path_buf();
        std::thread::spawn(move || {
            lifecycle.boot_checked(
                udid,
                "thread-revoked-pane-joined",
                &Cancel::default(),
                || {
                    if !is_device_allowed(&root_path, udid) {
                        return Err(Error::Input("device revoked".into()));
                    }
                    Ok(())
                },
            )
        })
    };

    in_instance
        .recv_timeout(WAIT)
        .expect("boot_checked never reached unlocked instance()");

    // Another live owner attaches to the pending entry while `instance()` is unlocked.
    lifecycle::answer(
        root.path(),
        "attach".into(),
        Some(udid.into()),
        pane_owner.clone(),
        Some(1),
        None,
        Arc::new(|_| true),
    )
    .await?;

    // Agent consent is revoked before `instance()` finishes.
    set_device_allowed(root.path(), udid, false)?;
    {
        let (lock, cv) = &*release_instance;
        *lock.lock() = true;
        cv.notify_all();
    }

    let err = boot_thread.join().unwrap().unwrap_err();
    assert_eq!(err, Error::Input("device revoked".into()));
    assert_eq!(
        fake.shutdowns.load(Ordering::SeqCst),
        0,
        "simulator must stay running for the other live owner"
    );
    let owned: Value = serde_json::from_str(&fs_err::read_to_string(
        root.path().join(lifecycle::OWNED_FILE),
    )?)?;
    assert_eq!(owned["devices"][udid]["owners"], json!([pane_owner]));
    assert_eq!(
        owned["devices"][udid]["bootInstance"],
        json!(format!("fake-boot-{udid}"))
    );
    Ok(())
}

/// P1-1: on the `!started` branch (device already booted), `boot_checked` re-validates consent
/// before joining the device's owners.
#[test]
fn boot_checked_already_booted_rechecks_consent_before_joining() {
    let root = tempfile::tempdir().unwrap();
    let fake = FakeMachine::new();
    let lifecycle = lifecycle::install(root.path(), fake.clone());
    let udid = "99999999-AAAA-BBBB-CCCC-FFFFFFFFFFFF";

    // First owner boots and owns the device.
    lifecycle
        .boot(udid, "thread-a", &Cancel::default())
        .unwrap();
    assert_eq!(fake.boots.load(Ordering::SeqCst), 1);

    // Next boot observes `!started` (already booted) while consent is revoked mid-call.
    fake.boot_started.store(false, Ordering::SeqCst);
    let (entered, release) = fake.arm_boot_gate();
    let allowed = Arc::new(AtomicBool::new(true));
    let joiner = {
        let lifecycle = Arc::clone(&lifecycle);
        let allowed = Arc::clone(&allowed);
        std::thread::spawn(move || {
            lifecycle.boot_checked(udid, "thread-b", &Cancel::default(), || {
                if allowed.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(Error::Input("revoked before join".into()))
                }
            })
        })
    };
    entered.recv_timeout(WAIT).unwrap();
    allowed.store(false, Ordering::SeqCst);
    {
        let (lock, cv) = &*release;
        *lock.lock() = true;
        cv.notify_all();
    }

    let err = joiner.join().unwrap().unwrap_err();
    assert_eq!(err, Error::Input("revoked before join".into()));
    let owned = fs_err::read_to_string(root.path().join(lifecycle::OWNED_FILE)).unwrap();
    assert!(owned.contains("thread-a"), "{owned}");
    assert!(
        !owned.contains("thread-b"),
        "revoked caller must not join existing owned simulator: {owned}"
    );
}

/// P1-2: `Request::SimulatorLifecycle` refuses `local_probe: None` on a shared daemon and on any
/// connection advertising `CONSENT_CAPABILITY` or `SHARED_CLIENT`, while still allowing a Part-2
/// local window (non-shared daemon, neither capability).
#[tokio::test(flavor = "multi_thread")]
async fn simulator_lifecycle_without_probe_refused_on_shared_daemon_and_consent_or_shared_client_links()
-> Result<()> {
    let udid = "11111111-2222-3333-4444-555555555556";
    let owner = format!("pane:{}", uuid::Uuid::new_v4());
    let legacy_boot = || Request::SimulatorLifecycle {
        op: "boot".into(),
        udid: Some(udid.into()),
        owner: owner.clone(),
        generation: None,
        local_probe: None,
        thread: None,
    };

    // 1. Capability classification in `link::serve::requires_simulator_probe`.
    assert!(crate::link::serve::requires_simulator_probe(&[
        CONSENT_CAPABILITY.to_owned()
    ]));
    assert!(crate::link::serve::requires_simulator_probe(&[
        crate::link::SHARED_CLIENT.to_owned()
    ]));
    assert!(!crate::link::serve::requires_simulator_probe(&[
        LIFECYCLE_CAPABILITY.to_owned()
    ]));

    // 2. Shared daemon rejects `local_probe: None` even for `Actor::User` with default policy.
    {
        let (_root, core, _events, _thread_id) = core_with_thread()?;
        let fake = FakeMachine::new();
        let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
        core.state.config.lock().shared_daemon.enabled = true;
        let reply = handle(&core, Actor::User, legacy_boot()).await?;
        assert_eq!(reply, json!({ "supported": false }));
        assert_eq!(fake.boots.load(Ordering::SeqCst), 0);
    }

    // 3. Non-shared daemon rejects `local_probe: None` when connection policy requires a probe
    //    (Part-3 window advertising `CONSENT_CAPABILITY` or `SHARED_CLIENT`).
    {
        let (_root, core, _events, _thread_id) = core_with_thread()?;
        let fake = FakeMachine::new();
        let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
        let policy = CallPolicy {
            require_simulator_probe: true,
            ..Default::default()
        };
        let reply = handle_in_with_policy(&core, Actor::User, legacy_boot(), None, policy).await?;
        assert_eq!(reply, json!({ "supported": false }));
        assert_eq!(fake.boots.load(Ordering::SeqCst), 0);

        // With `require_simulator_probe: false` (Part-2 local window), `local_probe: None` works.
        let legacy_reply = handle_in_with_policy(
            &core,
            Actor::User,
            legacy_boot(),
            None,
            CallPolicy {
                require_simulator_probe: false,
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(legacy_reply, json!({ "supported": true }));
        assert_eq!(fake.boots.load(Ordering::SeqCst), 1);
    }
    Ok(())
}

/// P2-5 (`c04`): `agent::granted()` ignores non-grantable `ApprovalRule::SimulatorDevice` even if
/// persisted in `thread.allowed`, while honoring grantable `ApprovalRule::SimulatorAction`.
#[tokio::test(flavor = "multi_thread")]
async fn agent_granted_ignores_non_grantable_simulator_device_in_thread_allowed() -> Result<()> {
    let (root, core, _events, thread_id) = core_with_thread()?;
    {
        let mut store = core.state.store.lock();
        assert!(
            store
                .set_allowed(&thread_id, ApprovalRule::SimulatorDevice, true)
                .is_err()
        );
        store.set_allowed(&thread_id, ApprovalRule::SimulatorAction, true)?;
    }
    // Inject `simulator_device` directly into the stored thread row (simulating a corrupt or
    // replicated row) to verify `agent::granted()` still filters on `rule.grantable()`.
    let conn = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
    conn.execute(
        "UPDATE threads SET body = json_set(body, '$.allowed', json('[\"simulator_device\",\"simulator_action\"]')) WHERE id = ?1",
        rusqlite::params![&thread_id],
    )?;
    drop(conn);
    assert!(
        core.state
            .store
            .lock()
            .thread(&thread_id)?
            .allowed
            .contains(&ApprovalRule::SimulatorDevice)
    );
    assert!(
        !crate::agent::granted(&core, &thread_id, Some(ApprovalRule::SimulatorDevice)),
        "SimulatorDevice must never be treated as thread-granted even if present in thread.allowed"
    );
    assert!(crate::agent::granted(
        &core,
        &thread_id,
        Some(ApprovalRule::SimulatorAction)
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_isolation_preflights_before_approval_cards_and_supports_rpc_toggles() -> Result<()>
{
    let (_root, core, events, thread_a) = core_with_thread()?;
    let thread_b = uuid::Uuid::new_v4().to_string();
    let child_c = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let ws = Workspace {
            cwd: core.state.root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        let warp = store.create_warp("Mobile")?;
        store.assign_warp(&thread_a, Some(&warp.id))?;
        store.create(&thread_b, "Sibling thread", ws.clone())?;
        store.create(&child_c, "Reviewer child", ws)?;
        store.assign_warp(&child_c, Some(&warp.id))?;
        store.delegate(&child_c, &thread_a)?;
    }

    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let udid = "44444444-5555-6666-7777-888888888888";
    set_device_allowed(&core.state.root, udid, true)?;

    // Thread A is actively running a turn (`in_use`) and boots the simulator in default Isolated mode.
    core.state.store.lock().event(&json!({
        "threadId": thread_a,
        "kind": "status",
        "status": "running",
        "turn": true
    }))?;
    let booted = workflow::execute_simulator(
        &core,
        &thread_a,
        &json!({"action": "boot", "udid": udid}),
        true,
    )
    .await?;
    assert_eq!(booted, json!({"booted": udid}));

    // Unrelated Thread B attempting `launch` while Thread A is running fails fast at preflight
    // WITHOUT emitting an approval card.
    let err = workflow::execute_simulator(
        &core,
        &thread_b,
        &json!({"action": "launch", "udid": udid, "bundle_id": "ai.example.app"}),
        true,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains(&thread_a), "{err:#}");
    assert!(
        events.pending_approvals(&thread_b).is_empty(),
        "preflight must reject isolated conflict before emitting SimulatorAction approval cards"
    );

    // Delegated child C (`parent = thread_a`) is allowed to borrow A's simulator (`boot` succeeds)
    // but refused on `shutdown`.
    let child_boot = workflow::execute_simulator(
        &core,
        &child_c,
        &json!({"action": "boot", "udid": udid}),
        true,
    )
    .await?;
    assert_eq!(child_boot, json!({"booted": udid}));
    let child_shut = workflow::execute_simulator(
        &core,
        &child_c,
        &json!({"action": "shutdown", "udid": udid}),
        true,
    )
    .await
    .unwrap_err();
    assert!(child_shut.to_string().contains(&thread_a), "{child_shut:#}");

    // `list_owners`, `set_device_shared`, `set_isolation`, and `release_thread` work over session RPCs.
    let probe = LocalProbe::create()?;
    let pane = format!("pane:{}", uuid::Uuid::new_v4());
    let owners_reply = handle(
        &core,
        Actor::User,
        Request::SimulatorLifecycle {
            op: "list_owners".into(),
            udid: None,
            owner: pane.clone(),
            generation: None,
            local_probe: Some(probe.token().to_owned()),
            thread: None,
        },
    )
    .await?;
    assert_eq!(
        owners_reply["owners"][udid]["threadOwners"],
        json!([thread_a])
    );

    // Sharing just this device allows Thread B to boot/join it without turning off global isolation.
    let shared_state = handle(
        &core,
        Actor::User,
        Request::SimulatorConsent {
            op: "set_device_shared".into(),
            udid: Some(udid.into()),
            allowed: Some(true),
            enabled: None,
            local_probe: probe.token().to_owned(),
        },
    )
    .await?;
    assert_eq!(shared_state["state"]["deviceIsolated"], json!(false));
    assert_eq!(shared_state["state"]["deviceSharedOverride"], json!(true));
    workflow::execute_simulator(
        &core,
        &thread_b,
        &json!({"action": "boot", "udid": udid}),
        true,
    )
    .await?;

    // Restoring isolation and releasing all threads leaves `threadOwners` empty while keeping sim on.
    handle(
        &core,
        Actor::User,
        Request::SimulatorConsent {
            op: "set_device_shared".into(),
            udid: Some(udid.into()),
            allowed: Some(false),
            enabled: None,
            local_probe: probe.token().to_owned(),
        },
    )
    .await?;
    handle(
        &core,
        Actor::User,
        Request::SimulatorLifecycle {
            op: "release_thread".into(),
            udid: Some(udid.into()),
            owner: pane,
            generation: None,
            local_probe: Some(probe.token().to_owned()),
            thread: None,
        },
    )
    .await?;
    assert_eq!(fake.shutdowns.load(Ordering::SeqCst), 0);
    let after_release = lifecycle::at(&core.state.root).snapshot(|_| true);
    assert!(after_release[udid].thread_owners.is_empty());
    assert!(
        after_release[udid].booted_by_pilot,
        "releasing a simulator booted by River Pilot must preserve boot_instance tracking"
    );

    // Auto-takeover when the owning thread is completely idle (`Status::Idle` and no active child
    // or top-level reviewer): `thread_b` is `Idle`, so `thread_d` takes it over automatically;
    // then spawning a running top-level `Role::Reviewer { author: thread_d }` marks `thread_d`
    // busy (`in_use`) so `thread_b` is refused while the reviewer runs, and the reviewer itself can
    // borrow `thread_d`'s simulator!
    let thread_d = uuid::Uuid::new_v4().to_string();
    let top_reviewer = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let ws = Workspace {
            cwd: core.state.root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        store.create(&thread_d, "Idle takeover thread", ws.clone())?;
        store.create(&top_reviewer, "Review: simulator", ws)?;
        let mut rev_thread = store.thread(&top_reviewer)?;
        rev_thread.role = Some(crate::model::Role::Reviewer {
            author: thread_d.clone(),
        });
        store.save_thread(&rev_thread)?;
    }
    workflow::execute_simulator(
        &core,
        &thread_b,
        &json!({"action": "boot", "udid": udid}),
        true,
    )
    .await?;
    let takeover = workflow::execute_simulator(
        &core,
        &thread_d,
        &json!({"action": "boot", "udid": udid}),
        true,
    )
    .await?;
    assert_eq!(
        takeover,
        json!({"booted": udid, "tookOverFrom": [thread_b]})
    );
    assert_eq!(
        lifecycle::at(&core.state.root).snapshot(|_| true)[udid].thread_owners,
        vec![thread_d.clone()]
    );

    // Top-level reviewer (`parent = None`, `role = Reviewer { author: thread_d }`) running a turn:
    // 1) Reviewer borrows `thread_d`'s simulator cleanly without stealing ownership;
    // 2) Unrelated `thread_b` is blocked because `thread_d`'s active reviewer makes `thread_d` busy!
    core.state.store.lock().event(&json!({
        "threadId": top_reviewer,
        "kind": "status",
        "status": "running",
        "turn": true
    }))?;
    workflow::execute_simulator(
        &core,
        &top_reviewer,
        &json!({"action": "boot", "udid": udid}),
        true,
    )
    .await?;
    assert_eq!(
        lifecycle::at(&core.state.root).snapshot(|_| true)[udid].thread_owners,
        vec![thread_d.clone()]
    );
    assert!(
        workflow::execute_simulator(
            &core,
            &thread_b,
            &json!({"action": "boot", "udid": udid}),
            true,
        )
        .await
        .is_err(),
        "unrelated thread must not take over while a top-level reviewer is actively reviewing"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn inspect_and_release_a11y_enforce_consent_and_thread_isolation() -> Result<()> {
    let (_root, core, _events, thread_a) = core_with_thread()?;
    let thread_b = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let ws = Workspace {
            cwd: core.state.root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        store.create(&thread_b, "Competing Android thread", ws)?;
    }
    let fake = FakeMachine::new();
    let _lifecycle = lifecycle::install(&core.state.root, fake.clone());
    let udid = "android:Pixel_10";
    set_device_allowed(&core.state.root, udid, true)?;

    core.state.store.lock().event(&json!({
        "threadId": thread_a,
        "kind": "status",
        "status": "running",
        "turn": true
    }))?;
    workflow::execute_simulator(
        &core,
        &thread_a,
        &json!({"action": "boot", "udid": udid}),
        true,
    )
    .await?;

    // Owner thread_a can call `release_a11y`.
    let rel = workflow::execute_simulator(
        &core,
        &thread_a,
        &json!({"action": "release_a11y", "udid": udid}),
        true,
    )
    .await?;
    assert_eq!(rel, json!({"released": udid, "wasConnected": false}));

    // Competing thread_b is rejected by isolation on both `inspect` and `release_a11y`.
    for action in ["inspect", "release_a11y"] {
        let err = workflow::execute_simulator(
            &core,
            &thread_b,
            &json!({"action": action, "udid": udid}),
            true,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains(&thread_a), "{action}: {err:#}");
    }

    // Revoking device consent blocks owner thread_a on `release_a11y` when agent tools are disabled.
    set_agent_tools_enabled(&core.state.root, false)?;
    let disabled_err = workflow::execute_simulator(
        &core,
        &thread_a,
        &json!({"action": "release_a11y", "udid": udid}),
        true,
    )
    .await
    .unwrap_err();
    assert!(
        disabled_err.to_string().contains("disabled"),
        "{disabled_err:#}"
    );
    Ok(())
}
