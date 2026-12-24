use std::{
    collections::{BTreeSet, HashMap},
    ffi::OsString,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, bail};
use parking_lot::Mutex;
use river_pilot_harness::{
    Auto, Class, Policy,
    policy::ProtectedDirs,
    tools::{Approval, BoxFuture, Operation},
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, dispatch},
    app::{Core, Events, Install, NoopPlatform, State},
    artifact_shares::{
        ShareAudienceKind, ShareCapabilities, ShareError, ShareProvider, ShareProviderStatus,
        ShareRemoteResult, ShareRevoke, ShareState, ShareTargetKind, ShareUpload, get_share,
        mutate_provider_state, preflight_share, read_provider_state, recover_pending_revokes,
        sync_live_share,
    },
    config::Config,
    model::{ApprovalRule, Workspace},
    modules::ExtensionModule,
    session::{CallPolicy, Request, handle, handle_in_with_policy},
    store::Store,
};

struct RecordingEvents {
    events: Mutex<Vec<(String, Value)>>,
    notify: tokio::sync::Notify,
}

impl RecordingEvents {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            notify: tokio::sync::Notify::new(),
        }
    }

    fn count(&self, name: &str) -> usize {
        self.events
            .lock()
            .iter()
            .filter(|(event, _)| event == name)
            .count()
    }

    async fn wait_until(
        &self,
        awaited: &str,
        mut pred: impl FnMut() -> bool,
        mut observe: impl FnMut() -> String,
    ) {
        const TIMEOUT: Duration = Duration::from_secs(10);
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if pred() {
                return;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                panic!(
                    "timed out after {TIMEOUT:?} waiting for {awaited}; last observed: {}",
                    observe()
                );
            }
            let _ = tokio::time::timeout(remaining, notified).await;
        }
    }
}

impl Events for RecordingEvents {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.events.lock().push((name.to_owned(), payload));
        self.notify.notify_waiters();
        Ok(())
    }
}

struct MockShareProvider {
    id: String,
    label: String,
    status: Mutex<ShareProviderStatus>,
    capabilities: ShareCapabilities,
    publishes: Mutex<Vec<ShareUpload>>,
    updates: Mutex<Vec<ShareUpload>>,
    revokes: Mutex<Vec<ShareRevoke>>,
    fail_revoke: AtomicBool,
    next_remote: AtomicUsize,
}

impl MockShareProvider {
    fn new(id: &str, label: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            label: label.to_owned(),
            status: Mutex::new(ShareProviderStatus::Ready),
            capabilities: ShareCapabilities {
                browser_url: true,
                auth_gated: true,
                live_updates: true,
                offline_durable: true,
                supports_email_acl: true,
            },
            publishes: Mutex::new(Vec::new()),
            updates: Mutex::new(Vec::new()),
            revokes: Mutex::new(Vec::new()),
            fail_revoke: AtomicBool::new(false),
            next_remote: AtomicUsize::new(1),
        })
    }

    fn upload_count(&self) -> usize {
        self.publishes.lock().len() + self.updates.lock().len()
    }

    fn uploaded_payloads(&self) -> Vec<ShareUpload> {
        let mut out = self.publishes.lock().clone();
        out.extend(self.updates.lock().iter().cloned());
        out
    }

    fn revoke_calls(&self) -> Vec<ShareRevoke> {
        self.revokes.lock().clone()
    }

    fn set_fail_revoke(&self, fail: bool) {
        self.fail_revoke.store(fail, Ordering::SeqCst);
    }
}

impl ShareProvider for MockShareProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }

    fn audience_label(&self, kind: ShareAudienceKind, emails: &[String]) -> String {
        match kind {
            ShareAudienceKind::Org => "Workspace organization".to_owned(),
            ShareAudienceKind::Emails => format!("{} invited recipient(s)", emails.len()),
            ShareAudienceKind::RepoAccess => "Repository collaborators".to_owned(),
            ShareAudienceKind::AnyoneWithLink => "Anyone with the link".to_owned(),
            ShareAudienceKind::Custom => "Custom audience".to_owned(),
        }
    }

    fn capabilities(&self) -> ShareCapabilities {
        self.capabilities
    }

    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        let status = self.status.lock().clone();
        Box::pin(async move { status })
    }

    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let n = self.next_remote.fetch_add(1, Ordering::SeqCst);
        let remote_id = format!("{}-remote-{n}", self.id);
        let url = format!("https://shares.example.test/{}/{remote_id}", self.id);
        let rev = req.revision;
        self.publishes.lock().push(req);
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id,
                url,
                revision: Some(rev),
                audience_label: None,
            })
        })
    }

    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let remote_id = req
            .remote_id
            .clone()
            .unwrap_or_else(|| format!("{}-remote-updated", self.id));
        let url = format!("https://shares.example.test/{}/{remote_id}", self.id);
        let rev = req.revision;
        self.updates.lock().push(req);
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id,
                url,
                revision: Some(rev),
                audience_label: None,
            })
        })
    }

    fn revoke<'a>(&'a self, _core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        self.revokes.lock().push(req);
        let fail = self.fail_revoke.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                bail!("simulated remote revoke outage");
            }
            Ok(())
        })
    }
}

/// Test-only extension flag module using a dedicated flag name so it exercises
/// `Action::SetFlag` + `modules::is_thread_isolated` + `modules::allow_restricted_flags`
/// without altering process-global recognition of `"private"` for other tests.
const TEST_ISOLATED_FLAG: &str = "test_share_isolated";

struct TestShareIsolatedFlagModule;

impl ExtensionModule for TestShareIsolatedFlagModule {
    fn id(&self) -> &'static str {
        "test-share-isolated-flag-module"
    }

    fn supported_thread_flags(&self) -> Vec<&'static str> {
        vec![TEST_ISOLATED_FLAG]
    }

    fn validate_thread_flag(
        &self,
        _core: &Core,
        _thread: Option<&crate::model::Thread>,
        flag: &str,
        _enabled: bool,
    ) -> Result<bool> {
        Ok(flag == TEST_ISOLATED_FLAG)
    }

    fn is_thread_isolated(&self, thread: &crate::model::Thread) -> bool {
        thread.flags.contains(TEST_ISOLATED_FLAG)
    }

    fn allow_restricted_flags(&self, flags: &BTreeSet<String>) -> Result<()> {
        if flags.contains(TEST_ISOLATED_FLAG) {
            bail!("Thread carries isolated flag {TEST_ISOLATED_FLAG}");
        }
        Ok(())
    }
}

fn scope_test_flag_module(host: &str) -> crate::modules::HostModuleGuard {
    crate::modules::register_for_hosts(&[host], Arc::new(TestShareIsolatedFlagModule))
}

fn make_core_with_store(root: &Path, store: Store) -> Result<(Core, Arc<RecordingEvents>)> {
    let state = Arc::new(State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".to_owned(),
        },
        store,
        Config::default(),
        None,
    )?);
    let events = Arc::new(RecordingEvents::new());
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
    core.state
        .shares
        .set_debounce_for_test(Duration::from_millis(40));
    Ok((core, events))
}

fn make_core(root: &Path) -> Result<(Core, Arc<RecordingEvents>)> {
    make_core_with_store(root, Store::open(root)?)
}

fn make_core_locked(root: &Path) -> Result<(Core, Arc<RecordingEvents>)> {
    make_core_with_store(root, crate::stop_all_tests::locked_store(root)?)
}

fn workspace(cwd: &Path) -> Workspace {
    Workspace {
        cwd: cwd.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn create_thread(core: &Core, title: &str, cwd: &Path) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, title, workspace(cwd))?;
    Ok(id)
}

fn protected_dirs_for(home: &Path, pilot_data: &Path) -> ProtectedDirs {
    let mut env: HashMap<&str, OsString> = HashMap::new();
    env.insert("HOME", home.as_os_str().to_os_string());
    env.insert(
        "RIVER_PILOT_DATA_DIR",
        pilot_data.as_os_str().to_os_string(),
    );
    ProtectedDirs::from_lookup(move |k| env.get(k).cloned())
}

// ---------------------------------------------------------------------------
// Required Test 1:
// `private_thread_artifact_never_uploaded_on_any_provider`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn private_thread_artifact_never_uploaded_on_any_provider() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let _flag_module = scope_test_flag_module(&core.state.host);

    let provider_a = MockShareProvider::new("cloud-a", "Cloud Provider A");
    let provider_b = MockShareProvider::new("cloud-b", "Cloud Provider B");
    core.state
        .shares
        .set_test_providers(vec![provider_a.clone(), provider_b.clone()]);

    let file_path = ws.path().join("notes.md");
    fs_err::write(&file_path, "# Sensitive work\nTop secret content\n")?;

    // Test all three blocked thread categories: `"private"`, module-isolated flag, and unrecognized flag.
    let cases = [
        ("private", false),
        (TEST_ISOLATED_FLAG, true),
        ("unrecognized_future_flag", false),
    ];

    let public_tid = create_thread(&core, "Public Thread", ws.path())?;

    for (flag, via_action) in cases {
        let tid = create_thread(&core, &format!("Blocked {flag}"), ws.path())?;
        let brief = core.state.store.lock().create_brief(
            &tid,
            json!({
                "title": "Blocked Brief",
                "summary": "Confidential summary",
                "text": "Confidential brief body",
            }),
        )?;
        let brief_id = brief["id"].as_str().unwrap().to_owned();
        let plan = core.state.store.lock().create_plan(
            &tid,
            json!({
                "name": "Blocked Plan",
                "overview": "Confidential overview",
                "plan": "Confidential plan details",
            }),
        )?;
        let plan_id = plan["id"].as_str().unwrap().to_owned();

        if via_action {
            dispatch(
                &core,
                Actor::User,
                Action::SetFlag {
                    id: tid.clone(),
                    flag: flag.to_owned(),
                    enabled: true,
                },
            )
            .await?;
        } else {
            core.state.store.lock().set_flag(&tid, flag, true)?;
        }

        // Try every provider (explicit and default) across File, Brief, and Plan.
        for prov in [Some("cloud-a"), Some("cloud-b"), None] {
            for (kind, target_ref) in [
                ("file", "notes.md"),
                ("brief", brief_id.as_str()),
                ("plan", plan_id.as_str()),
            ] {
                let res = handle(
                    &core,
                    Actor::User,
                    Request::Workflow {
                        thread_id: tid.clone(),
                        operation: "share_create".into(),
                        input: Some(json!({
                            "provider": prov,
                            "targetKind": kind,
                            "targetRef": target_ref,
                        })),
                    },
                )
                .await;
                assert!(
                    res.is_err(),
                    "blocked thread ({flag}) {kind} must never upload on provider {prov:?}: {res:?}"
                );
            }

            // Even if the caller passes a public thread's ID or empty thread_id when targeting
            // a brief or plan owned by the blocked thread, preflight MUST still refuse!
            for spoofed_tid in [public_tid.as_str(), ""] {
                let res = handle(
                    &core,
                    Actor::User,
                    Request::Workflow {
                        thread_id: spoofed_tid.to_owned(),
                        operation: "share_create".into(),
                        input: Some(json!({
                            "provider": prov,
                            "targetKind": "brief",
                            "targetRef": brief_id,
                        })),
                    },
                )
                .await;
                assert!(
                    res.is_err(),
                    "spoofed thread_id {spoofed_tid:?} must not bypass blocked brief owner ({flag})"
                );
            }
        }
    }

    assert_eq!(
        provider_a.upload_count(),
        0,
        "provider A must receive 0 upload attempts"
    );
    assert_eq!(
        provider_b.upload_count(),
        0,
        "provider B must receive 0 upload attempts"
    );
    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Required Test 2:
// `mark_private_auto_revokes_stops_sync_and_recovers_after_crash_from_tombstone`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mark_private_auto_revokes_stops_sync_and_recovers_after_crash_from_tombstone() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let file_path = ws.path().join("live-doc.md");
    fs_err::write(&file_path, "# Initial report\nClean content\n")?;

    let (share_id, tombstone_ms, _flag_module) = {
        let (core, events) = make_core(root.path())?;
        let flag_module = scope_test_flag_module(&core.state.host);
        let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
        // Simulate remote revoke outage when thread is marked private -> simulates crash before remote revoke succeeds!
        provider.set_fail_revoke(true);
        core.state.shares.set_test_providers(vec![provider.clone()]);

        let tid = create_thread(&core, "Live Thread", ws.path())?;
        let created = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": "live-doc.md",
                    "liveSync": true,
                })),
            },
        )
        .await?;
        let share_id = created["share"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["share"]["state"], "active");
        assert_eq!(created["share"]["liveSync"], true);
        assert!(core.state.shares.is_watching(&share_id));
        assert_eq!(provider.upload_count(), 1);

        // Mark thread private/isolated via `Action::SetFlag`.
        let events_before = events.count(crate::artifact_shares::EVENT);
        dispatch(
            &core,
            Actor::User,
            Action::SetFlag {
                id: tid.clone(),
                flag: TEST_ISOLATED_FLAG.into(),
                enabled: true,
            },
        )
        .await?;

        // Wait deterministically (bounded poll, no fixed sleep) for the post-commit
        // watcher-stop + notification task triggered by `Action::SetFlag` to finish.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while (core.state.shares.is_watching(&share_id)
            || events.count(crate::artifact_shares::EVENT) <= events_before)
            && tokio::time::Instant::now() < deadline
        {
            tokio::task::yield_now().await;
        }
        assert!(
            !core.state.shares.is_watching(&share_id),
            "live-sync watcher must stop on mark-private"
        );
        assert!(
            events.count(crate::artifact_shares::EVENT) > events_before,
            "marking thread private must emit river-pilot-shares-changed"
        );
        let row = get_share(&core.state.store.lock(), &share_id)?
            .expect("share row must still exist with pending_revoke tombstone");
        assert_eq!(row.state, ShareState::PendingRevoke);
        assert!(!row.live_sync);
        let tombstone_ms = row
            .revoked_at_ms
            .expect("revoked_at_ms tombstone must be persisted");
        assert!(tombstone_ms > 0);

        // Default `share_list` (includeRevoked omitted/false) MUST include `pending_revoke`
        // so the UI honestly shows "Revoking…" while remote revocation is in flight.
        let pending_list = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "threadId": tid })),
            },
        )
        .await?;
        let pending_rows = pending_list["shares"].as_array().expect("shares array");
        assert_eq!(pending_rows.len(), 1);
        assert_eq!(pending_rows[0]["id"], share_id);
        assert_eq!(pending_rows[0]["state"], "pending_revoke");

        // Edit the file after marking private -> must trigger ZERO further uploads.
        fs_err::write(&file_path, "# Secret post-private edit\n")?;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            provider.upload_count(),
            1,
            "no upload may occur after marking thread private"
        );

        // Simulate daemon crash before remote revoke succeeds.
        core.state.agent.shutdown();
        core.state.shares.stop_all_watchers();
        (share_id, tombstone_ms, flag_module)
    };

    // Reopen fresh Core against the same SQLite store with a healthy provider and run startup recovery.
    let (core2, events2) = make_core(root.path())?;
    let provider2 = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core2
        .state
        .shares
        .set_test_providers(vec![provider2.clone()]);

    // Before recovery, durable tombstone must still be present in SQLite.
    let before = get_share(&core2.state.store.lock(), &share_id)?
        .expect("tombstone row must survive restart");
    assert_eq!(before.state, ShareState::PendingRevoke);
    assert_eq!(before.revoked_at_ms, Some(tombstone_ms));

    let recovered = recover_pending_revokes(&core2).await?;
    assert_eq!(
        recovered, 1,
        "startup recovery must complete pending revoke"
    );

    // Verify remote revoke was called with the EXACT preserved `revoked_at_ms` tombstone.
    let revokes = provider2.revoke_calls();
    assert_eq!(revokes.len(), 1);
    assert_eq!(revokes[0].share_id, share_id);
    assert_eq!(
        revokes[0].revoked_at_ms, tombstone_ms,
        "remote revoke must preserve original crash tombstone timestamp"
    );

    // SQLite row is now confirmed `revoked` with the same `revoked_at_ms`.
    let after = get_share(&core2.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(after.state, ShareState::Revoked);
    assert!(!after.live_sync);
    assert_eq!(after.revoked_at_ms, Some(tombstone_ms));
    assert!(events2.count(crate::artifact_shares::EVENT) >= 1);
    assert_eq!(provider2.upload_count(), 0);

    core2.state.agent.shutdown();
    Ok(())
}

fn atomic_replace_file(target: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    let parent = target
        .parent()
        .expect("atomic_replace_file target must have a parent directory");
    let tmp = parent.join(format!(".tmp-{}", Uuid::new_v4()));
    fs_err::write(&tmp, contents.as_ref())?;
    #[cfg(windows)]
    {
        // On Windows NTFS, `MoveFileExW` onto a path currently held open by a
        // background reconcile read can return `PermissionDenied` transiently.
        for attempt in 0..20 {
            match fs_err::rename(&tmp, target) {
                Ok(()) => return Ok(()),
                Err(err)
                    if err.kind() == std::io::ErrorKind::PermissionDenied && attempt + 1 < 20 =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(err) => {
                    let _ = fs_err::remove_file(&tmp);
                    return Err(err.into());
                }
            }
        }
    }
    #[cfg(not(windows))]
    if let Err(err) = fs_err::rename(&tmp, target) {
        let _ = fs_err::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Required Test 3:
// `live_sync_preflight_failure_stops_sync_and_auto_revokes`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn live_sync_preflight_failure_stops_sync_and_auto_revokes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let fake_home = tempfile::tempdir()?;
    let fake_pilot_data = tempfile::tempdir()?;
    let ssh_dir = fake_home.path().join(".ssh");
    fs_err::create_dir_all(&ssh_dir)?;
    let ssh_key = ssh_dir.join("id_ed25519");
    fs_err::write(&ssh_key, "PRIVATE KEY MATERIAL")?;

    let (core, _events) = make_core(root.path())?;
    core.state
        .shares
        .set_protected_dirs_for_test(protected_dirs_for(fake_home.path(), fake_pilot_data.path()));

    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    // Create a private thread with an attached PR URL so #30936 withholds both its ID and its PR URL.
    let priv_tid = create_thread(&core, "Secret Merger Planning", ws.path())?;
    let priv_pr_url = "https://github.com/acme/private-repo/pull/9042";
    {
        let mut store = core.state.store.lock();
        store.set_flag(&priv_tid, "private", true)?;
        store.save_pr(
            &priv_tid,
            json!({
                "id": priv_pr_url,
                "url": priv_pr_url,
                "owner": "acme",
                "name": "private-repo",
                "number": 9042,
                "state": "OPEN",
                "title": "Secret PR",
                "threadId": priv_tid,
            }),
        )?;
    }

    let pub_tid = create_thread(&core, "Public Work", ws.path())?;
    let assert_no_forbidden_bytes_uploaded = |provider: &MockShareProvider| {
        for upload in provider.uploaded_payloads() {
            let text = String::from_utf8_lossy(&upload.bytes);
            assert!(
                !text.contains(priv_pr_url)
                    && !text.contains(&priv_tid)
                    && !text.contains("Secret Merger Planning")
                    && !text.contains("PRIVATE KEY MATERIAL")
                    && !text.contains("PROTECTED SSH KEY CONTENT"),
                "forbidden bytes were uploaded in share {} rev {}: {:?}",
                upload.share_id,
                upload.revision,
                text
            );
        }
    };

    // Subcase A: Injecting a #30936 withheld thread ID / PR URL into a live-synced file.
    let doc_a = ws.path().join("doc-a.md");
    fs_err::write(&doc_a, "# Clean Version 1\n")?;
    let created_a = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "doc-a.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_a = created_a["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(provider.upload_count(), 1);
    assert!(core.state.shares.is_watching(&share_a));

    // Atomically replace the live-synced file with a leaked edit so disk state
    // never passes through an intermediate truncated 0-byte file, and trigger live-sync.
    atomic_replace_file(
        &doc_a,
        format!("# Leaked edit\nSee {priv_pr_url} and thread {priv_tid}\n"),
    )?;
    // Wait for watcher debounce (or run sync_live_share if OS event coalesces).
    let mut revoked_a = false;
    for _ in 0..40 {
        let row = get_share(&core.state.store.lock(), &share_a)?.unwrap();
        if row.state == ShareState::Revoked {
            revoked_a = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !revoked_a {
        let _ = sync_live_share(&core, &share_a).await;
        for _ in 0..20 {
            let row = get_share(&core.state.store.lock(), &share_a)?.unwrap();
            if row.state == ShareState::Revoked {
                revoked_a = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    assert!(
        revoked_a,
        "injecting withheld PR/thread ref into live-synced file must auto-revoke share"
    );
    assert!(!core.state.shares.is_watching(&share_a));
    assert_no_forbidden_bytes_uploaded(&provider);
    assert_eq!(
        provider.upload_count(),
        1,
        "bad bytes containing withheld PR/thread ref must NEVER be uploaded"
    );
    assert!(
        provider.updates.lock().is_empty(),
        "no live-sync update should occur when replacing clean v1 with withheld ref"
    );
    assert_eq!(provider.publishes.lock()[0].bytes, b"# Clean Version 1\n");
    assert!(
        provider
            .revoke_calls()
            .iter()
            .any(|r| r.share_id == share_a),
        "remote revoke must be invoked for auto-revoked share A"
    );

    // Subcase B: Swapping a live-synced file into ProtectedDirs (~/.ssh).
    // On Unix, swaps the file for a symlink to `~/.ssh/id_ed25519`.
    // On Windows, tests BOTH publish-time refusal AND live-sync swap via unprivileged NTFS
    // directory junctions (`mklink /J`).
    #[cfg(unix)]
    let (share_b, windows_junction_cleanup): (String, Option<std::path::PathBuf>) = {
        let doc_b = ws.path().join("doc-b.md");
        fs_err::write(&doc_b, "# Clean Doc B\n")?;
        let created_b = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: pub_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": "doc-b.md",
                    "liveSync": true,
                })),
            },
        )
        .await?;
        let share_b = created_b["share"]["id"].as_str().unwrap().to_owned();
        assert_eq!(provider.upload_count(), 2);
        assert!(core.state.shares.is_watching(&share_b));

        let tmp_link = ws.path().join(format!(".tmp-link-{}", Uuid::new_v4()));
        std::os::unix::fs::symlink(&ssh_key, &tmp_link)?;
        fs_err::rename(&tmp_link, &doc_b)?;
        (share_b, None)
    };
    #[cfg(windows)]
    let (share_b, windows_junction_cleanup): (String, Option<std::path::PathBuf>) = {
        let ssh_doc_b = ssh_dir.join("doc-b.md");
        fs_err::write(&ssh_doc_b, "PROTECTED SSH KEY CONTENT\n")?;

        // 1. Publish-time NTFS directory junction pointing into ProtectedDirs MUST be refused!
        let pub_junc = ws.path().join("junc-pub");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &pub_junc.to_string_lossy(),
                &ssh_dir.to_string_lossy(),
            ])
            .status()?;
        assert!(status.success(), "mklink /J must succeed on Windows");
        let pub_junc_res = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: pub_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": "junc-pub\\doc-b.md",
                })),
            },
        )
        .await;
        let _ = fs_err::remove_dir(&pub_junc);
        assert!(
            pub_junc_res.is_err(),
            "publish-time NTFS directory junction into ProtectedDirs must be refused"
        );
        assert_eq!(provider.upload_count(), 1);

        // 2. Live-sync NTFS directory junction swap: share `sub/doc-b.md` cleanly, then replace
        //    `sub` with a directory junction pointing to `ssh_dir`!
        let sub_dir = ws.path().join("sub");
        fs_err::create_dir_all(&sub_dir)?;
        let doc_b = sub_dir.join("doc-b.md");
        fs_err::write(&doc_b, "# Clean Doc B\n")?;
        let created_b = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: pub_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": "sub\\doc-b.md",
                    "liveSync": true,
                })),
            },
        )
        .await?;
        let share_b = created_b["share"]["id"].as_str().unwrap().to_owned();
        assert_eq!(provider.upload_count(), 2);
        assert!(core.state.shares.is_watching(&share_b));

        // Release Windows' `ReadDirectoryChangesW` directory handle on `sub` before swapping
        // `sub` for an NTFS directory junction, then re-arm live sync so reconciliation runs.
        core.state.shares.stop_watcher(&share_b);
        fs_err::remove_file(&doc_b)?;
        fs_err::remove_dir(&sub_dir)?;
        let swap_status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &sub_dir.to_string_lossy(),
                &ssh_dir.to_string_lossy(),
            ])
            .status()?;
        assert!(
            swap_status.success(),
            "mklink /J swap must succeed on Windows"
        );
        let row_b = get_share(&core.state.store.lock(), &share_b)?
            .expect("share_b present before junction swap reconcile");
        let _ = crate::artifact_shares::start_file_watcher(&core, &row_b);
        (share_b, Some(sub_dir))
    };

    let mut revoked_b = false;
    for _ in 0..40 {
        let row = get_share(&core.state.store.lock(), &share_b)?.unwrap();
        if row.state == ShareState::Revoked {
            revoked_b = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !revoked_b {
        let _ = sync_live_share(&core, &share_b).await;
        for _ in 0..20 {
            let row = get_share(&core.state.store.lock(), &share_b)?.unwrap();
            if row.state == ShareState::Revoked {
                revoked_b = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    if let Some(junc) = windows_junction_cleanup {
        let _ = fs_err::remove_dir(&junc);
    }
    assert!(
        revoked_b,
        "swapping live-synced file to ProtectedDirs symlink must stop sync and auto-revoke"
    );
    assert!(!core.state.shares.is_watching(&share_b));
    assert_no_forbidden_bytes_uploaded(&provider);
    assert_eq!(
        provider.upload_count(),
        2,
        "ProtectedDirs symlink bytes must NEVER be uploaded"
    );
    assert!(
        provider.updates.lock().is_empty(),
        "no live-sync update should occur when swapping clean doc-b to a ProtectedDirs symlink"
    );
    assert!(
        provider
            .revoke_calls()
            .iter()
            .any(|r| r.share_id == share_b),
        "remote revoke must be invoked for auto-revoked share B"
    );

    // Subcase C: Brief live-sync update via `update_brief` pushes clean updates AND auto-revokes on leak.
    let brief = core.state.store.lock().create_brief(
        &pub_tid,
        json!({
            "title": "Public Brief",
            "summary": "Clean summary",
            "text": "Clean v1",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();
    let created_c = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_c = created_c["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(provider.upload_count(), 3);

    // Clean revision via workflow `update_brief` should auto-sync revision 2.
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 1,
                "text": "Clean v2",
            })),
        },
    )
    .await?;
    let mut synced_v2 = false;
    for _ in 0..40 {
        if provider.upload_count() >= 4 {
            synced_v2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(synced_v2, "clean brief update must live-sync automatically");

    // Revision injecting private thread title ("Secret Merger Planning") must auto-revoke without uploading.
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 2,
                "text": "Notes about Secret Merger Planning details",
            })),
        },
    )
    .await?;
    let mut revoked_c = false;
    for _ in 0..40 {
        let row = get_share(&core.state.store.lock(), &share_c)?.unwrap();
        if row.state == ShareState::Revoked {
            revoked_c = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        revoked_c,
        "brief update mentioning withheld thread title must auto-revoke share"
    );
    assert_no_forbidden_bytes_uploaded(&provider);
    assert_eq!(
        provider.upload_count(),
        4,
        "withheld-title brief update must NEVER be uploaded"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Required Test 4:
// `agent_share_requires_approval_even_under_auto_auto_while_user_workflow_runs_directly`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn agent_share_requires_approval_even_under_auto_auto_while_user_workflow_runs_directly()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("summary.md");
    fs_err::write(&doc, "# Summary\nReady to share\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    // Configure permissive `auto/auto` policy AND grant blanket Edits + Shell on the thread.
    let auto_auto = Policy {
        edits: Auto::Auto,
        shell: Auto::Auto,
    };
    core.state.config.lock().policy = auto_auto;

    let tid = create_thread(&core, "Agent Share Thread", ws.path())?;
    {
        let mut store = core.state.store.lock();
        store.set_allowed(&tid, ApprovalRule::Edits, true)?;
        store.set_allowed(&tid, ApprovalRule::Shell, true)?;
    }

    // 1. Policy::needs_approval(Class::Share) MUST ALWAYS return true, even under auto/auto.
    assert!(auto_auto.needs_approval(Class::Share));
    assert!(
        Policy {
            edits: Auto::Ask,
            shell: Auto::Auto
        }
        .needs_approval(Class::Share)
    );
    assert!(
        Policy {
            edits: Auto::Auto,
            shell: Auto::Ask
        }
        .needs_approval(Class::Share)
    );

    // 2. Verify effective_class per op of `share_artifact`.
    let publish_op = Operation::Host {
        name: crate::tools::SHARE_ARTIFACT.into(),
        arguments: json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "summary.md",
        }),
    };
    let list_op = Operation::Host {
        name: crate::tools::SHARE_ARTIFACT.into(),
        arguments: json!({ "op": "list" }),
    };
    let revoke_op = Operation::Host {
        name: crate::tools::SHARE_ARTIFACT.into(),
        arguments: json!({ "op": "revoke", "id": "share-1" }),
    };
    assert_eq!(
        river_pilot_harness::policy::effective_class(
            ws.path(),
            None,
            &publish_op,
            Class::Share,
            false
        ),
        Class::Share
    );
    assert_eq!(
        river_pilot_harness::policy::effective_class(
            ws.path(),
            None,
            &list_op,
            Class::Share,
            false
        ),
        Class::Read
    );
    assert_eq!(
        river_pilot_harness::policy::effective_class(
            ws.path(),
            None,
            &revoke_op,
            Class::Share,
            false
        ),
        Class::Record
    );
    assert!(!auto_auto.needs_approval(Class::Read));
    assert!(!auto_auto.needs_approval(Class::Record));

    // 3. Agent approval flow for `Class::Share` MUST prompt and MUST NOT be thread-grantable.
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&tid)?;
        row.status = crate::model::Status::Running;
        store.save_thread(&row)?;
    }
    let approval_name = "share-approval";
    let expected_item_id = format!("{tid}:{approval_name}");
    let epoch = core.state.agent.kill_epoch(&tid);
    let core_for_approval = core.clone();
    let tid_for_approval = tid.clone();
    let pending = tokio::spawn(async move {
        crate::agent::with_session_for_test(&tid_for_approval, epoch, async {
            core_for_approval
                .state
                .agent
                .tool_approval(
                    &core_for_approval,
                    &tid_for_approval,
                    Approval {
                        id: approval_name.into(),
                        call_id: "call-share-1".into(),
                        tool: crate::tools::SHARE_ARTIFACT.into(),
                        arguments: json!({
                            "op": "publish",
                            "target_kind": "file",
                            "target_ref": "summary.md",
                        }),
                        class: Class::Share,
                    },
                )
                .await
        })
        .await
    });

    // Wait for pending approval card to appear in SQLite.
    let mut found_item = None;
    for _ in 0..100 {
        let item = {
            let store = core.state.store.lock();
            crate::store::rows(
                &store.conn,
                "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.id')=?2 AND json_extract(body,'$.state')='pending'",
                [&tid, &expected_item_id],
            )?
            .pop()
        };
        if let Some(item) = item {
            found_item = Some(item);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let item = found_item.expect("share_artifact publish must create a pending approval card");
    assert_eq!(serde_json::to_value(ApprovalRule::Share)?, json!("share"));
    assert_eq!(item["request"]["reason"], "share");
    assert_eq!(item["state"], "pending");

    // Approval card MUST carry enriched effective provider, audience, liveSync, title, and sizeBytes
    // even when the agent omitted `provider` and `audience_kind`.
    let card_text = item["text"].as_str().expect("approval card text");
    let card_json_str = card_text
        .strip_prefix("share_artifact\n")
        .expect("approval text starts with tool name");
    let card_args: Value = serde_json::from_str(card_json_str)?;
    assert_eq!(card_args["provider"], "cloud-a");
    assert_eq!(card_args["providerLabel"], "Cloud Provider A");
    assert_eq!(card_args["audienceKind"], "org");
    assert_eq!(card_args["audienceLabel"], "Workspace organization");
    assert_eq!(card_args["liveSync"], false);
    assert_eq!(card_args["title"], "summary.md");
    assert_eq!(card_args["sizeBytes"], "# Summary\nReady to share\n".len());
    let expected_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&doc)?);
    assert_eq!(
        card_args["canonicalPath"],
        expected_canon.to_string_lossy().as_ref()
    );

    // Attempting to allow `share` for the whole thread MUST be rejected!
    assert!(
        dispatch(
            &core,
            Actor::User,
            Action::Approve {
                id: tid.clone(),
                request: expected_item_id.clone(),
                allow: true,
                answers: Default::default(),
                for_thread: true,
            },
        )
        .await
        .is_err(),
        "Class::Share must never be thread-grantable"
    );

    // One-time decline resolves to false.
    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: tid.clone(),
            request: expected_item_id,
            allow: false,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;
    assert!(!pending.await?);
    assert_eq!(provider.upload_count(), 0);

    // Mark thread back idle before running user workflow.
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&tid)?;
        row.status = crate::model::Status::Idle;
        store.save_thread(&row)?;
    }

    // 4. Human `Actor::User` calling `Request::Workflow` `share_create` executes IMMEDIATELY with zero prompt!
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "summary.md",
            })),
        },
    )
    .await?;
    assert_eq!(created["share"]["state"], "active");
    assert_eq!(created["share"]["provider"], "cloud-a");
    assert_eq!(provider.upload_count(), 1);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Required Test 5:
// `protected_dirs_and_symlink_escape_refused`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn protected_dirs_and_symlink_escape_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let fake_home = tempfile::tempdir()?;
    let fake_pilot_data = tempfile::tempdir()?;

    // Populate protected directories: ~/.ssh, ~/.aws, ~/.gnupg, .git/, and daemon data/config.
    let ssh_file = fake_home.path().join(".ssh/id_ed25519");
    let aws_file = fake_home.path().join(".aws/credentials");
    let gnupg_file = fake_home.path().join(".gnupg/secring.gpg");
    let pilot_db = fake_pilot_data.path().join("threads.sqlite");
    let git_config = ws.path().join(".git/config");
    let outside_secret = outside.path().join("outside-secret.txt");

    for (path, body) in [
        (&ssh_file, "SSH PRIVATE KEY"),
        (&aws_file, "AWS_SECRET_ACCESS_KEY=secret"),
        (&gnupg_file, "GPG SECRET KEY"),
        (&pilot_db, "SQLITE BYTES"),
        (&git_config, "[core]\n\trepositoryformatversion = 0\n"),
        (&outside_secret, "OUTSIDE WORKSPACE SECRET"),
    ] {
        fs_err::create_dir_all(path.parent().unwrap())?;
        fs_err::write(path, body)?;
    }

    let (core, _events) = make_core(root.path())?;
    core.state
        .shares
        .set_protected_dirs_for_test(protected_dirs_for(fake_home.path(), fake_pilot_data.path()));

    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Security Thread", ws.path())?;

    // All direct protected paths + live daemon DB must be refused.
    let live_db = root.path().join("threads.sqlite");
    let mut blocked_targets: Vec<String> = vec![
        ssh_file.to_string_lossy().into_owned(),
        aws_file.to_string_lossy().into_owned(),
        gnupg_file.to_string_lossy().into_owned(),
        pilot_db.to_string_lossy().into_owned(),
        live_db.to_string_lossy().into_owned(),
        ".git/config".to_owned(),
        git_config.to_string_lossy().into_owned(),
    ];

    // Relative path traversal outside workspace.
    if let Some(outside_name) = outside.path().file_name().and_then(|n| n.to_str()) {
        blocked_targets.push(format!("../{outside_name}/outside-secret.txt"));
    }

    #[cfg(unix)]
    {
        // Symlink inside workspace escaping to outside file.
        let escape_link = ws.path().join("escape-link.txt");
        std::os::unix::fs::symlink(&outside_secret, &escape_link)?;
        blocked_targets.push("escape-link.txt".to_owned());

        // Symlink inside workspace pointing into ~/.ssh.
        let ssh_link = ws.path().join("ssh-link.txt");
        std::os::unix::fs::symlink(&ssh_file, &ssh_link)?;
        blocked_targets.push("ssh-link.txt".to_owned());

        // Symlinked directory inside workspace pointing outside.
        let dir_link = ws.path().join("linked-outside");
        std::os::unix::fs::symlink(outside.path(), &dir_link)?;
        blocked_targets.push("linked-outside/outside-secret.txt".to_owned());
    }

    for target in &blocked_targets {
        let res = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": target,
                })),
            },
        )
        .await;
        assert!(
            res.is_err(),
            "protected or escaping path {target:?} must be refused, got {res:?}"
        );
    }

    // Legitimate file inside workspace succeeds!
    let ok_file = ws.path().join("public-report.md");
    fs_err::write(&ok_file, "# All good\n")?;
    let ok_res = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "public-report.md",
            })),
        },
    )
    .await?;
    assert_eq!(ok_res["share"]["state"], "active");
    assert_eq!(provider.upload_count(), 1);

    // Oversized file (> 50_000_000 bytes) must be refused by preflight.
    let big_file = ws.path().join("oversized.bin");
    {
        let f = fs_err::File::create(&big_file)?;
        f.set_len(crate::artifact_shares::MAX_SHARE_BYTES as u64 + 1)?;
    }
    let big_res = preflight_share(
        &core,
        Some(&tid),
        ShareTargetKind::File,
        "oversized.bin",
        None,
        None,
        None,
    )
    .await;
    assert!(
        big_res.is_err(),
        "files larger than 50_000_000 bytes must be refused"
    );
    assert_eq!(provider.upload_count(), 1);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Required Test 6:
// `old_peer_without_artifact_sharing_capability_unaffected_and_incompatible_peer_withheld_shares_filtered`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn old_peer_without_artifact_sharing_capability_unaffected_and_incompatible_peer_withheld_shares_filtered()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;

    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    // 1. No `artifact_sharing` wire capability advertised in v1 (local-user-only) & table stays
    //    strictly local (`log::LOCAL`), never in `log::TABLES`.
    assert!(
        !crate::peers::DIAL_CAPABILITIES.contains(&"artifact_sharing"),
        "v1 must not advertise artifact_sharing peer capability"
    );
    assert!(crate::log::LOCAL.contains(&"artifact_shares"));
    assert!(
        crate::log::TABLES
            .iter()
            .all(|table| table.name != "artifact_shares"),
        "artifact_shares must never be replicated via log::TABLES to legacy peers"
    );

    // 2. Create one public thread with an active share AND one private thread with a historical share row.
    let pub_tid = create_thread(&core, "Visible Thread", ws.path())?;
    let priv_tid = create_thread(&core, "Withheld Secret Thread", ws.path())?;

    fs_err::write(ws.path().join("pub.md"), "# Public doc\n")?;
    fs_err::write(ws.path().join("priv.md"), "# Pre-private doc\n")?;

    let pub_share = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "pub.md",
            })),
        },
    )
    .await?;
    let _pub_share_id = pub_share["share"]["id"].as_str().unwrap().to_owned();

    let priv_share = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: priv_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "priv.md",
            })),
        },
    )
    .await?;
    let priv_share_id = priv_share["share"]["id"].as_str().unwrap().to_owned();
    core.state
        .store
        .lock()
        .set_flag(&priv_tid, "private", true)?;

    // Confirm creating/updating shares produced ZERO entries in the replication change log (`log`).
    let share_log_rows: i64 = core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM log WHERE tbl = 'artifact_shares'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        share_log_rows, 0,
        "artifact_shares writes must never enter replication log for old peers"
    );

    // 3. BOTH incompatible and compatible peers are refused with `"Not available on this host"`
    //    before any SQLite row lookup for EVERY share workflow op in local-user-only v1.
    let incompatible_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: false,
        peer_supported_flags: BTreeSet::new(),
    };
    let compatible_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    let peer_actor = Actor::Peer("legacy-peer".into());

    for policy in [&incompatible_policy, &compatible_policy] {
        for (op, tid_arg, input) in [
            ("share_providers", "", json!({})),
            ("share_list", "", json!({ "includeRevoked": true })),
            ("share_list", priv_tid.as_str(), json!({})),
            ("share_list", "", json!({ "threadId": priv_tid })),
            (
                "share_create",
                pub_tid.as_str(),
                json!({ "provider": "cloud-a", "targetKind": "file", "targetRef": "pub.md" }),
            ),
            ("share_update", "", json!({ "id": priv_share_id })),
            (
                "share_set_live_sync",
                "",
                json!({ "id": priv_share_id, "liveSync": true }),
            ),
            ("share_revoke", "", json!({ "id": priv_share_id })),
            (
                "share_forget_removed_provider",
                "",
                json!({ "provider": "removed" }),
            ),
            (
                crate::tools::SHARE_ARTIFACT,
                pub_tid.as_str(),
                json!({ "op": "list" }),
            ),
        ] {
            let err = handle_in_with_policy(
                &core,
                peer_actor.clone(),
                Request::Workflow {
                    thread_id: tid_arg.to_owned(),
                    operation: op.into(),
                    input: Some(input),
                },
                None,
                policy.clone(),
            )
            .await
            .expect_err("peer share workflow op must be refused in v1");
            assert_eq!(
                format!("{err:#}"),
                "Not available on this host",
                "{op} must fail immediately with unified local-only error"
            );
        }
    }

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Extra workflow contract & lifecycle verification
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn share_workflow_json_contract_and_local_changed_detection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("design.md");
    fs_err::write(&doc, "# Version 1\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Contract Thread", ws.path())?;

    // 1. `share_providers` exact JSON contract.
    let provs = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    let list = provs["providers"].as_array().expect("providers array");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], "cloud-a");
    assert_eq!(list[0]["label"], "Cloud Provider A");
    assert_eq!(list[0]["audienceKind"], "org");
    assert_eq!(list[0]["audienceLabel"], "Workspace organization");
    assert_eq!(list[0]["capabilities"]["browserUrl"], true);
    assert_eq!(list[0]["capabilities"]["authGated"], true);
    assert_eq!(list[0]["capabilities"]["liveUpdates"], true);
    assert_eq!(list[0]["capabilities"]["offlineDurable"], true);
    assert_eq!(list[0]["capabilities"]["supportsEmailAcl"], true);
    assert_eq!(list[0]["status"]["kind"], "ready");

    // 2. `share_create` -> `share_list` (`localChanged: false`) -> edit file -> `share_list` (`localChanged: true`) -> `share_update` -> `share_revoke`.
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "design.md",
                "audienceKind": "emails",
                "audienceEmails": ["Teammate@Example.com"],
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["share"]["audienceKind"], "emails");
    assert_eq!(
        created["share"]["audienceEmails"],
        json!(["teammate@example.com"])
    );
    assert_eq!(created["share"]["revision"], 1);
    assert_eq!(created["share"]["localChanged"], false);

    // Edit file on disk without live-sync; `share_list` reports `localChanged: true`.
    fs_err::write(&doc, "# Version 2\n")?;
    let listed = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": tid })),
        },
    )
    .await?;
    assert_eq!(listed["shares"][0]["localChanged"], true);

    // Manual `share_update` pushes revision 2 and clears `localChanged`.
    let updated = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(updated["share"]["revision"], 2);
    assert_eq!(updated["share"]["localChanged"], false);

    // `share_set_live_sync` toggles liveSync on and off cleanly.
    let live_on = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_set_live_sync".into(),
            input: Some(json!({ "id": share_id, "liveSync": true })),
        },
    )
    .await?;
    assert_eq!(live_on["share"]["liveSync"], true);
    assert!(core.state.shares.is_watching(&share_id));

    let live_off = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_set_live_sync".into(),
            input: Some(json!({ "id": share_id, "liveSync": false })),
        },
    )
    .await?;
    assert_eq!(live_off["share"]["liveSync"], false);
    assert!(!core.state.shares.is_watching(&share_id));

    // `share_revoke` revokes immediately and sets state to `revoked`.
    let revoked = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(revoked["share"]["state"], "revoked");
    assert_eq!(provider.revoke_calls().len(), 1);

    // Default `share_list` excludes revoked shares; `includeRevoked: true` includes them.
    let active_only = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": tid })),
        },
    )
    .await?;
    assert!(active_only["shares"].as_array().unwrap().is_empty());

    let with_revoked = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": tid, "includeRevoked": true })),
        },
    )
    .await?;
    assert_eq!(with_revoked["shares"].as_array().unwrap().len(), 1);
    assert_eq!(with_revoked["shares"][0]["state"], "revoked");

    // 3. Canonical path matching in `share_list` for file shares: sharing via `./docs/x.md`
    //    matches queries for `docs/x.md`, the absolute path, and standalone `cwd` lookup.
    let nested_dir = ws.path().join("docs");
    fs_err::create_dir_all(&nested_dir)?;
    let nested_file = nested_dir.join("x.md");
    fs_err::write(&nested_file, "# Nested file\n")?;

    let nested_share = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "./docs/x.md",
            })),
        },
    )
    .await?;
    let nested_id = nested_share["share"]["id"].as_str().unwrap().to_owned();

    for (tid_arg, query) in [
        (
            tid.as_str(),
            json!({ "threadId": tid, "targetKind": "file", "targetRef": "docs/x.md" }),
        ),
        (
            tid.as_str(),
            json!({
                "threadId": tid,
                "targetKind": "file",
                "targetRef": nested_file.to_string_lossy(),
            }),
        ),
        (
            "",
            json!({
                "targetKind": "file",
                "targetRef": "docs/x.md",
                "cwd": ws.path().to_string_lossy(),
            }),
        ),
    ] {
        let found = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid_arg.to_owned(),
                operation: "share_list".into(),
                input: Some(query),
            },
        )
        .await?;
        let arr = found["shares"].as_array().expect("shares array");
        assert_eq!(
            arr.len(),
            1,
            "canonical path query must match nested file share"
        );
        assert_eq!(arr[0]["id"], nested_id);
    }

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn share_artifact_agent_tool_scopes_revoke_and_local_history_revokes_all() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("a.md"), "# File A\n")?;
    fs_err::write(ws.path().join("b.md"), "# File B\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let t1 = create_thread(&core, "Thread One", ws.path())?;
    let t2 = create_thread(&core, "Thread Two", ws.path())?;

    // Mark threads active_turn so workflow::execute_in_turn allows agent tool invocation.
    {
        let store = core.state.store.lock();
        for tid in [&t1, &t2] {
            let mut row = store.thread(tid)?;
            row.active_turn = true;
            store.save_thread(&row)?;
        }
    }

    let pub_a = crate::workflow::execute_in_turn(
        &core,
        &t1,
        crate::tools::SHARE_ARTIFACT,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "a.md",
            "live_sync": true,
        }),
        None,
    )
    .await?;
    let share_a = pub_a["share"]["id"].as_str().unwrap().to_owned();

    let pub_b = crate::workflow::execute_in_turn(
        &core,
        &t2,
        crate::tools::SHARE_ARTIFACT,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "b.md",
        }),
        None,
    )
    .await?;
    let share_b = pub_b["share"]["id"].as_str().unwrap().to_owned();

    // Thread 2 agent cannot revoke Thread 1's share.
    assert!(
        crate::workflow::execute_in_turn(
            &core,
            &t2,
            crate::tools::SHARE_ARTIFACT,
            json!({ "op": "revoke", "id": share_a }),
            None,
        )
        .await
        .is_err()
    );

    // Thread 1 lists only its own shares.
    let list_1 = crate::workflow::execute_in_turn(
        &core,
        &t1,
        crate::tools::SHARE_ARTIFACT,
        json!({ "op": "list" }),
        None,
    )
    .await?;
    assert_eq!(list_1["shares"].as_array().unwrap().len(), 1);
    assert_eq!(list_1["shares"][0]["id"], share_a);

    // Clearing local history revokes all active shares and stops all watchers.
    crate::artifact_shares::revoke_all_shares(&core).await?;
    assert!(!core.state.shares.is_watching(&share_a));
    assert_eq!(
        get_share(&core.state.store.lock(), &share_a)?
            .unwrap()
            .state,
        ShareState::Revoked
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_b)?
            .unwrap()
            .state,
        ShareState::Revoked
    );
    assert_eq!(provider.revoke_calls().len(), 2);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P0 #1 regression: direct `store.set_flag` & `replica_put_thread` auto-revoke
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn direct_store_set_flag_and_replica_write_auto_revoke_shares() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let file_a = ws.path().join("direct-flag.md");
    fs_err::write(&file_a, "# Direct store flag test\n")?;

    let (core, events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Direct Store Flag Thread", ws.path())?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "direct-flag.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    assert!(core.state.shares.is_watching(&share_id));

    // Call `store.set_flag` DIRECTLY (bypassing `Action::SetFlag`, e.g. direct store flag mutation).
    core.state.store.lock().set_flag(&tid, "private", true)?;

    // Spawned post-commit task stops live-sync watcher (off `store.lock()`) and completes remote revoke.
    events
        .wait_until(
            "direct store.set_flag to stop watcher and complete remote revoke",
            || {
                get_share(&core.state.store.lock(), &share_id)
                    .ok()
                    .flatten()
                    .is_some_and(|row| row.state == ShareState::Revoked)
                    && !core.state.shares.is_watching(&share_id)
            },
            || {
                format!(
                    "state={:?} watching={} revokes={}",
                    get_share(&core.state.store.lock(), &share_id)
                        .ok()
                        .flatten()
                        .map(|r| r.state),
                    core.state.shares.is_watching(&share_id),
                    provider.revoke_calls().len(),
                )
            },
        )
        .await;
    assert_eq!(provider.revoke_calls().len(), 1);

    // Also verify `replica_put_thread` marking a replica thread private marks its shares `pending_revoke`
    // in the same SQLite transaction and completes remote revoke.
    let remote_root = tempfile::tempdir()?;
    let mut remote_store = Store::open(remote_root.path())?;
    let replica_tid = Uuid::new_v4().to_string();
    remote_store.create(&replica_tid, "Replica Thread", workspace(ws.path()))?;
    let mut replica_thread = remote_store.thread(&replica_tid)?;
    core.state
        .store
        .lock()
        .replica_put_thread(&replica_thread)?;

    let rep_file = ws.path().join("replica-doc.md");
    fs_err::write(&rep_file, "# Replica doc\n")?;
    let rep_share = crate::workflow::execute(
        &core,
        &replica_tid,
        "share_create",
        json!({
            "provider": "cloud-a",
            "targetKind": "file",
            "targetRef": "replica-doc.md",
        }),
        false,
    )
    .await?;
    let rep_share_id = rep_share["share"]["id"].as_str().unwrap().to_owned();

    replica_thread.flags.insert("private".to_owned());
    replica_thread.rev += 1;
    core.state
        .store
        .lock()
        .replica_put_thread(&replica_thread)?;

    events
        .wait_until(
            "replica_put_thread turning private to auto-revoke shares",
            || {
                get_share(&core.state.store.lock(), &rep_share_id)
                    .ok()
                    .flatten()
                    .is_some_and(|row| row.state == ShareState::Revoked)
            },
            || {
                format!(
                    "state={:?} revokes={}",
                    get_share(&core.state.store.lock(), &rep_share_id)
                        .ok()
                        .flatten()
                        .map(|r| r.state),
                    provider.revoke_calls().len(),
                )
            },
        )
        .await;
    assert_eq!(provider.revoke_calls().len(), 2);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P1 #2, #3, #4 regressions: late publish/update after revoke & pending_publish crash recovery
// ---------------------------------------------------------------------------

struct GatedProvider {
    id: String,
    gate_publish: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    gate_update: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    revokes: Mutex<Vec<ShareRevoke>>,
}

impl GatedProvider {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            gate_publish: Mutex::new(None),
            gate_update: Mutex::new(None),
            revokes: Mutex::new(Vec::new()),
        })
    }

    fn arm_publish_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.gate_publish.lock() = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    fn arm_update_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.gate_update.lock() = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }
}

impl ShareProvider for GatedProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Gated Provider"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Org".to_owned()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let gate = self.gate_publish.lock().take();
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            Ok(ShareRemoteResult {
                remote_id: format!("rem-{}", req.share_id),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let gate = self.gate_update.lock().take();
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            Ok(ShareRemoteResult {
                remote_id: req
                    .remote_id
                    .unwrap_or_else(|| format!("rem-{}", req.share_id)),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        self.revokes.lock().push(req);
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(start_paused = true)]
async fn late_publish_and_update_after_revoke_and_pending_publish_crash_recovery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc1 = ws.path().join("race-publish.md");
    let doc2 = ws.path().join("race-update.md");
    fs_err::write(&doc1, "# Initial 1\n")?;
    fs_err::write(&doc2, "# Initial 2\n")?;

    let (core, _events) = make_core(root.path())?;
    let gated = GatedProvider::new("gated");
    core.state.shares.set_test_providers(vec![gated.clone()]);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));

    // Case A: Late publish after mark-private mid-flight must NOT resurrect active state.
    let t1 = create_thread(&core, "Race Publish Thread", ws.path())?;
    let (pub_entered, pub_release) = gated.arm_publish_gate();
    let core_c = core.clone();
    let t1_c = t1.clone();
    let create_task = tokio::spawn(async move {
        handle(
            &core_c,
            Actor::User,
            Request::Workflow {
                thread_id: t1_c,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "gated",
                    "targetKind": "file",
                    "targetRef": "race-publish.md",
                })),
            },
        )
        .await
    });
    pub_entered.await?;

    // While publish is in flight, a `pending_publish` row exists in SQLite and is excluded from default share_list!
    let mid_list = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t1.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": t1 })),
        },
    )
    .await?;
    assert!(
        mid_list["shares"].as_array().unwrap().is_empty(),
        "in-flight pending_publish must be hidden from default share_list"
    );

    // Mark thread private while publish is in flight!
    core.state.store.lock().set_flag(&t1, "private", true)?;
    let _ = pub_release.send(());
    assert!(
        create_task.await?.is_err(),
        "late publish after mark-private must return error"
    );

    assert!(
        poll_paused_until(|| !gated.revokes.lock().is_empty()).await,
        "immediate revoke must run after late publish hits mark-private"
    );
    advance_past_grace(Duration::from_secs(6)).await;
    let case_a_revoked = poll_paused_until(|| {
        let rows: Vec<String> = {
            let store = core.state.store.lock();
            store
                .conn
                .prepare("SELECT state FROM artifact_shares WHERE thread_id = ?1")
                .and_then(|mut s| {
                    s.query_map([&t1], |r| r.get(0))?
                        .collect::<rusqlite::Result<_>>()
                })
                .unwrap_or_default()
        };
        rows == vec!["revoked".to_owned()] && !gated.revokes.lock().is_empty()
    })
    .await;
    assert!(
        case_a_revoked,
        "late publish after mark-private must revoke remote share and never stay active"
    );

    // Case B: Late update after share is ALREADY confirmed `revoked` must transition back to
    // `pending_revoke` (preserving `revoked_at_ms`) and trigger a SECOND remote revoke!
    let t2 = create_thread(&core, "Race Update Thread", ws.path())?;
    let created2 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t2.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gated",
                "targetKind": "file",
                "targetRef": "race-update.md",
            })),
        },
    )
    .await?;
    let share2_id = created2["share"]["id"].as_str().unwrap().to_owned();

    fs_err::write(&doc2, "# Updated while revoking\n")?;
    let (upd_entered, upd_release) = gated.arm_update_gate();
    let core_u = core.clone();
    let t2_u = t2.clone();
    let s2_u = share2_id.clone();
    let update_task = tokio::spawn(async move {
        handle(
            &core_u,
            Actor::User,
            Request::Workflow {
                thread_id: t2_u,
                operation: "share_update".into(),
                input: Some(json!({ "id": s2_u })),
            },
        )
        .await
    });
    upd_entered.await?;

    // Explicitly revoke while `provider.update` is in flight (`upload_uncertain == true`):
    // immediate remote revoke #1 runs, and state stays `pending_revoke` until post-grace confirmation.
    let rev_res = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t2.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share2_id })),
        },
    )
    .await?;
    assert_eq!(rev_res["share"]["state"], "pending_revoke");
    let orig_tombstone = get_share(&core.state.store.lock(), &share2_id)?
        .unwrap()
        .revoked_at_ms
        .expect("tombstone persisted");
    let revokes_before_late_update = gated
        .revokes
        .lock()
        .iter()
        .filter(|r| r.share_id == share2_id)
        .count();
    assert!(revokes_before_late_update >= 1);

    // Now release the late in-flight `provider.update`!
    let _ = upd_release.send(());
    assert!(
        update_task.await?.is_err(),
        "late update after confirmed revoke must fail"
    );

    assert!(
        poll_paused_until(|| {
            gated
                .revokes
                .lock()
                .iter()
                .filter(|r| r.share_id == share2_id)
                .count()
                >= 2
        })
        .await,
        "late update after revoke must dispatch another revoke pass"
    );
    advance_past_grace(Duration::from_secs(6)).await;
    let re_revoked = poll_paused_until(|| {
        let count = gated
            .revokes
            .lock()
            .iter()
            .filter(|r| r.share_id == share2_id)
            .count();
        get_share(&core.state.store.lock(), &share2_id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                count >= 2
                    && row.state == ShareState::Revoked
                    && row.revoked_at_ms == Some(orig_tombstone)
            })
    })
    .await;
    assert!(
        re_revoked,
        "late update after confirmed revoke must re-run remote revoke preserving tombstone"
    );

    // Case C: Crash recovery converts stale `pending_publish` row into `pending_revoke` with
    // `upload_uncertain = 1`, dispatches immediate revoke via source_key, waits out the monotonic
    // grace window, and finalizes `revoked` with `upload_uncertain = 0`.
    let stale_id = Uuid::new_v4().to_string();
    core.state.store.lock().conn.execute(
        "INSERT INTO artifact_shares(
            id, host, thread_id, provider, source_key, target_kind, target_ref,
            canonical_path, title, remote_id, url, audience_kind, audience_label,
            audience_json, live_sync, revision, sha256, state, revoked_at_ms, updated_at
         ) VALUES(?1,?2,?3,'gated','orphaned-source-key','file','orphan.md',NULL,'orphan.md',NULL,'','org','Org','[]',0,0,'','pending_publish',NULL,?4)",
        rusqlite::params![stale_id, core.state.host, t2, crate::store::utc_now()],
    )?;
    let recovered = recover_pending_revokes(&core).await?;
    assert_eq!(
        recovered, 0,
        "stale pending_publish must wait out monotonic grace before confirming revoked"
    );
    assert!(
        gated
            .revokes
            .lock()
            .iter()
            .any(|r| r.share_id == stale_id && r.source_key == "orphaned-source-key"),
        "startup recovery must immediately revoke stale pending_publish via source_key"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &stale_id)?
            .unwrap()
            .state,
        ShareState::PendingRevoke
    );
    advance_past_grace(Duration::from_secs(6)).await;
    let stale_confirmed = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &stale_id)
            .ok()
            .flatten()
            .is_some_and(|stale_after| {
                stale_after.state == ShareState::Revoked
                    && !stale_after.upload_uncertain
                    && stale_after.revoked_at_ms.is_some()
            })
    })
    .await;
    assert!(
        stale_confirmed,
        "post-grace confirmation must finalize stale pending_publish to revoked"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P1 #5 & P2 #9 regressions: peer, shared-daemon, and agent workspace confinement
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn peer_and_shared_client_and_agent_file_shares_confined_to_workspace() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let outside_file = outside.path().join("host-secret.txt");
    fs_err::write(&outside_file, "HOST FILE OUTSIDE WORKSPACE")?;
    let inside_file = ws.path().join("inside.md");
    fs_err::write(&inside_file, "# Inside workspace\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Confined Thread", ws.path())?;
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&tid)?;
        row.active_turn = true;
        store.save_thread(&row)?;
    }

    // 1. Linked peer attempting to share an absolute non-symlink file outside workspace MUST be refused.
    let peer_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::new(),
    };
    let peer_err = handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": outside_file.to_string_lossy(),
            })),
        },
        None,
        peer_policy.clone(),
    )
    .await;
    assert!(peer_err.is_err(), "peer outside-workspace share must fail");

    // 2. Shared-daemon client (`Actor::User` with `shared_client = true`) MUST be refused for outside file.
    let shared_err = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": outside_file.to_string_lossy(),
            })),
        },
        None,
        CallPolicy::default(),
        true,
    )
    .await;
    assert!(
        shared_err.is_err(),
        "shared-daemon client outside-workspace share must fail"
    );

    // 3. In-turn agent calling `share_artifact` with an absolute path outside thread workspace MUST be refused.
    let agent_err = crate::workflow::execute_in_turn(
        &core,
        &tid,
        crate::tools::SHARE_ARTIFACT,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": outside_file.to_string_lossy(),
        }),
        None,
    )
    .await;
    assert!(
        agent_err.is_err(),
        "agent outside-workspace file share must be refused"
    );

    assert_eq!(provider.upload_count(), 0);

    // 4. Shared-daemon client is also refused on inside-workspace files in local-user-only v1,
    //    while in-turn agent on the owning host succeeds for inside-workspace files!
    let shared_inside_err = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "inside.md",
            })),
        },
        None,
        CallPolicy::default(),
        true,
    )
    .await
    .expect_err("shared-daemon client share_create must be refused in v1");
    assert_eq!(
        format!("{shared_inside_err:#}"),
        "Not available on this host"
    );

    let agent_ok = crate::workflow::execute_in_turn(
        &core,
        &tid,
        crate::tools::SHARE_ARTIFACT,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "inside.md",
        }),
        None,
    )
    .await?;
    assert_eq!(agent_ok["share"]["state"], "active");
    assert_eq!(provider.upload_count(), 1);

    // 5. Missing share vs withheld share return identical generic `"Not available on this host"` for peers.
    let missing_err = handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": "does-not-exist" })),
        },
        None,
        peer_policy,
    )
    .await
    .unwrap_err();
    assert_eq!(format!("{missing_err:#}"), "Not available on this host");

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P1 #6 & P2 #14 regressions: non-UTF-8 (0xFF), UTF-16 BOM/BOM-less, entity encoding,
// compressed archives (ZIP/PDF), and trashed plan/brief auto-revoke
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn non_utf8_utf16_entity_encoded_and_compressed_archive_preflight_and_trash_revoke()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let priv_tid = create_thread(&core, "Project Horizon Alpha", ws.path())?;
    let priv_pr_url = "https://github.com/acme/vault/pull/777";
    {
        let mut store = core.state.store.lock();
        store.set_flag(&priv_tid, "private", true)?;
        store.save_pr(
            &priv_tid,
            json!({
                "id": priv_pr_url,
                "url": priv_pr_url,
                "owner": "acme",
                "name": "vault",
                "number": 777,
                "state": "OPEN",
                "title": "Vault PR",
                "threadId": priv_tid,
            }),
        )?;
    }

    let clean_tid = create_thread(&core, "Clean Thread", ws.path())?;

    // (a) Invalid UTF-8 (`0xFF`) binary holding ASCII withheld thread ID -> refused!
    let mut bad_utf8 = vec![0xFF, 0xFE, 0x80, 0xFF, b'\n'];
    bad_utf8.extend_from_slice(format!("leak: {priv_tid}\n").as_bytes());
    fs_err::write(ws.path().join("bad-utf8.bin"), &bad_utf8)?;

    // (b) UTF-16LE BOM holding withheld thread ID -> refused!
    let mut utf16le_bom = vec![0xFF, 0xFE];
    for u in format!("Secret ref {priv_tid}").encode_utf16() {
        utf16le_bom.extend_from_slice(&u.to_le_bytes());
    }
    fs_err::write(ws.path().join("utf16le-bom.txt"), &utf16le_bom)?;

    // (c) UTF-16BE BOM holding withheld thread title -> refused!
    let mut utf16be_bom = vec![0xFE, 0xFF];
    for u in "Notes on Project Horizon Alpha".encode_utf16() {
        utf16be_bom.extend_from_slice(&u.to_be_bytes());
    }
    fs_err::write(ws.path().join("utf16be-bom.txt"), &utf16be_bom)?;

    // (d) BOM-less UTF-16LE holding withheld thread ID -> refused!
    let mut utf16le_nobom = Vec::new();
    for u in priv_tid.encode_utf16() {
        utf16le_nobom.extend_from_slice(&u.to_le_bytes());
    }
    fs_err::write(ws.path().join("utf16le-nobom.bin"), &utf16le_nobom)?;

    // (e) Uppercase & HTML-entity / percent-encoded withheld thread ID and title -> refused!
    let encoded_id = priv_tid.replace('-', "&#45;");
    let percent_id = priv_tid.to_ascii_uppercase().replace('-', "%2D");
    fs_err::write(
        ws.path().join("entity-id.html"),
        format!("<p>{encoded_id}</p>"),
    )?;
    fs_err::write(
        ws.path().join("percent-id.txt"),
        format!("ref={percent_id}"),
    )?;
    fs_err::write(
        ws.path().join("entity-title.html"),
        "Project&#x20;Horizon&#32;Alpha",
    )?;

    for name in [
        "bad-utf8.bin",
        "utf16le-bom.txt",
        "utf16be-bom.txt",
        "utf16le-nobom.bin",
        "entity-id.html",
        "percent-id.txt",
        "entity-title.html",
    ] {
        let res = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: clean_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": name,
                })),
            },
        )
        .await;
        assert!(
            res.is_err(),
            "encoded/binary withheld content in {name} must be refused"
        );
    }

    // (f) Compressed ZIP & PDF fail closed when unthreaded OR when owning thread has withheld context!
    let zip_path = ws.path().join("bundle.zip");
    let pdf_path = ws.path().join("report.pdf");
    fs_err::write(&zip_path, b"PK\x03\x04\x14\x00\x00\x00compressed-bytes")?;
    fs_err::write(
        &pdf_path,
        b"%PDF-1.7\n1 0 obj\n<< /Filter /FlateDecode >>\nendobj\n",
    )?;

    // Unthreaded ZIP and PDF -> refused fail-closed while withheld threads exist!
    for file in [&zip_path, &pdf_path] {
        let res = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": file.to_string_lossy(),
                    "cwd": ws.path().to_string_lossy(),
                })),
            },
        )
        .await;
        assert!(
            res.is_err(),
            "unthreaded compressed/PDF file {} must be refused while withheld threads exist",
            file.display()
        );
    }

    // Thread with withheld PR context (`via` private thread) -> ZIP/PDF refused fail-closed!
    let tainted_tid = create_thread(&core, "Tainted Parent", ws.path())?;
    core.state.store.lock().save_pr(
        &tainted_tid,
        json!({
            "id": "https://github.com/acme/public/pull/55",
            "url": "https://github.com/acme/public/pull/55",
            "owner": "acme",
            "name": "public",
            "number": 55,
            "state": "OPEN",
            "title": "Via private child",
            "threadId": tainted_tid,
            "via": priv_tid,
        }),
    )?;
    for name in ["bundle.zip", "report.pdf"] {
        let res = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tainted_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": name,
                })),
            },
        )
        .await;
        assert!(
            res.is_err(),
            "compressed/PDF file {name} from thread with withheld PR context must be refused"
        );
    }

    assert_eq!(provider.upload_count(), 0);

    // Even on a clean verified non-private thread, PDF and ZIP are unconditionally refused in text-only v1!
    let pdf_err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: clean_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "report.pdf",
            })),
        },
    )
    .await
    .expect_err("PDF must be unconditionally refused in text-only v1");
    assert_eq!(
        format!("{pdf_err:#}"),
        crate::artifact_shares::UNSUPPORTED_BINARY_SHARE_ERROR
    );

    // Clean UTF-16LE BOM text & SVG-as-text succeed on the clean thread!
    let mut clean_utf16le = vec![0xFF, 0xFE];
    for u in "Clean UTF-16 report".encode_utf16() {
        clean_utf16le.extend_from_slice(&u.to_le_bytes());
    }
    fs_err::write(ws.path().join("clean-utf16.txt"), &clean_utf16le)?;
    fs_err::write(
        ws.path().join("diagram.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><text>Clean</text></svg>",
    )?;
    for allowed in ["clean-utf16.txt", "diagram.svg"] {
        let ok = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: clean_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": allowed,
                })),
            },
        )
        .await?;
        assert_eq!(ok["share"]["state"], "active");
    }

    // (g) Trashing a plan via `trash_plan` auto-revokes its active share!
    let plan = core.state.store.lock().create_plan(
        &clean_tid,
        json!({
            "name": "Trashable Plan",
            "overview": "Clean overview",
            "plan": "Clean body",
        }),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    let plan_share = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: clean_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "plan",
                "targetRef": plan_id,
            })),
        },
    )
    .await?;
    let plan_share_id = plan_share["share"]["id"].as_str().unwrap().to_owned();

    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: clean_tid.clone(),
            operation: "trash_plan".into(),
            input: Some(json!({ "id": plan_id, "revision": 1 })),
        },
    )
    .await?;

    let mut plan_revoked = false;
    for _ in 0..50 {
        if get_share(&core.state.store.lock(), &plan_share_id)?
            .unwrap()
            .state
            == ShareState::Revoked
        {
            plan_revoked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        plan_revoked,
        "trash_plan must auto-revoke active plan share"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P1 #7 regression: local_history holds `revoking` marker until shares revoke
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn local_history_holds_revoking_marker_and_retries_until_all_shares_revoked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    fs_err::write(ws.path().join("s1.md"), "# S1\n")?;
    fs_err::write(ws.path().join("s2.md"), "# S2\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Reset Thread", ws.path())?;
    for name in ["s1.md", "s2.md"] {
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": name,
                })),
            },
        )
        .await?;
    }

    // Provider is offline -> `admit(..., Scope::History)` MUST fail, keep `revoking: true` marker,
    // and `prepare()` MUST refuse to wipe the database while shares remain unrevoked!
    provider.set_fail_revoke(true);
    let req_id = Uuid::new_v4().to_string();
    assert!(
        crate::local_history::admit(&core, &req_id, crate::local_history::Scope::History)
            .await
            .is_err()
    );
    let marker_text = fs_err::read_to_string(root.path().join(crate::local_history::MARKER))?;
    assert!(
        marker_text.contains("\"revoking\":true"),
        "marker must hold revoking=true when share revoke fails: {marker_text}"
    );
    assert!(
        crate::local_history::prepare(root.path(), archive.path(), None)?.is_none(),
        "prepare must refuse to wipe DB while revoking=true"
    );

    // Provider recovers -> `retry(&core)` revokes all shares concurrently and clears `revoking`!
    provider.set_fail_revoke(false);
    crate::local_history::retry(&core).await?;
    let marker_after = fs_err::read_to_string(root.path().join(crate::local_history::MARKER))?;
    assert!(
        !marker_after.contains("\"revoking\":true"),
        "retry must clear revoking after all shares confirm revoked: {marker_after}"
    );
    assert!(!crate::artifact_shares::has_unrevoked_shares(&core)?);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P2 #8 regression: cross-thread file share_list + peer filtering
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cross_thread_file_share_list_returns_other_threads_file_share_and_filters_for_peers()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("shared.md"), "# Shared across threads\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let thread_a = create_thread(&core, "Thread A", ws.path())?;
    let thread_b = create_thread(&core, "Thread B", ws.path())?;

    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_a.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "shared.md",
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();

    // Thread B calls `share_list` with `targetKind = "file"` and NO `input.threadId` -> sees Thread A's share!
    let listed = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_b.clone(),
            operation: "share_list".into(),
            input: Some(json!({
                "targetKind": "file",
                "targetRef": "shared.md",
            })),
        },
    )
    .await?;
    let arr = listed["shares"].as_array().expect("shares array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], share_id);
    assert_eq!(arr[0]["threadId"], thread_a);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P2 #11 & Nit regressions: transient missing file retry (no revoke) + parked missing provider
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn transient_missing_file_retries_without_revoking_and_missing_provider_parks() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("editor-save.md");
    fs_err::write(&doc, "# V1\n")?;

    let (core, _events) = make_core(root.path())?;
    core.state
        .shares
        .set_debounce_for_test(Duration::from_millis(30));
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Editor Save Thread", ws.path())?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "editor-save.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    // Stop OS watcher so we drive `sync_live_share` deterministically during the transient gap.
    core.state.shares.stop_watcher(&share_id);

    // Unlink file briefly (simulating non-atomic editor save), start `sync_live_share`,
    // then rewrite clean V2 before retries exhaust!
    fs_err::remove_file(&doc)?;
    let doc_c = doc.clone();
    let rewrite = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        fs_err::write(&doc_c, "# V2 clean\n").unwrap();
    });
    let synced = sync_live_share(&core, &share_id).await?;
    rewrite.await?;
    assert!(
        synced,
        "transient missing file must retry and succeed once rewritten"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::Active,
        "transient editor save gap must NOT revoke live share"
    );
    assert_eq!(provider.upload_count(), 2);

    // Also verify missing provider parks a pending revoke cleanly instead of spinning.
    core.state.shares.set_test_providers(vec![]);
    let rev = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(rev["share"]["state"], "pending_revoke");
    assert!(core.state.shares.is_revoke_parked(&share_id));

    // Once provider returns, recovery unparks and completes revoke.
    core.state.shares.set_test_providers(vec![provider.clone()]);
    assert_eq!(recover_pending_revokes(&core).await?, 1);
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::Revoked
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Captain 639bd1f7 exhaustive choke-point test: EVERY upload entry point
// (`share_create`, `share_update`, `share_artifact`, and live-sync) enforces
// `preflight_share` on private threads, `ProtectedDirs`, and `0xFF` withheld files.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn every_upload_entry_point_enforces_central_preflight_choke_point() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let fake_home = tempfile::tempdir()?;
    let fake_pilot_data = tempfile::tempdir()?;
    let ssh_key = fake_home.path().join(".ssh/id_ed25519");
    fs_err::create_dir_all(ssh_key.parent().unwrap())?;
    fs_err::write(&ssh_key, "SSH PRIVATE KEY")?;

    let (core, _events) = make_core(root.path())?;
    core.state
        .shares
        .set_protected_dirs_for_test(protected_dirs_for(fake_home.path(), fake_pilot_data.path()));
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let priv_tid = create_thread(&core, "Private Secret Thread", ws.path())?;
    let pub_tid = create_thread(&core, "Public Caller Thread", ws.path())?;
    {
        let mut store = core.state.store.lock();
        store.set_flag(&priv_tid, "private", true)?;
        let mut row = store.thread(&pub_tid)?;
        row.active_turn = true;
        store.save_thread(&row)?;
        let mut prow = store.thread(&priv_tid)?;
        prow.active_turn = true;
        store.save_thread(&prow)?;
    }

    // Prepare 3 forbidden targets: (1) file on private thread, (2) ProtectedDirs path, (3) 0xFF binary with withheld ID.
    let priv_file = ws.path().join("on-private.md");
    fs_err::write(&priv_file, "# Ordinary text on private thread\n")?;
    let bad_bin = ws.path().join("withheld-0xff.bin");
    let mut bad_bytes = vec![0xFF, 0x00, 0xFF];
    bad_bytes.extend_from_slice(priv_tid.as_bytes());
    fs_err::write(&bad_bin, &bad_bytes)?;

    // Entry point 1: `share_create` workflow.
    for (tid, target) in [
        (&priv_tid, "on-private.md".to_owned()),
        (&pub_tid, ssh_key.to_string_lossy().into_owned()),
        (&pub_tid, "withheld-0xff.bin".to_owned()),
    ] {
        assert!(
            handle(
                &core,
                Actor::User,
                Request::Workflow {
                    thread_id: tid.clone(),
                    operation: "share_create".into(),
                    input: Some(json!({
                        "provider": "cloud-a",
                        "targetKind": "file",
                        "targetRef": target,
                    })),
                },
            )
            .await
            .is_err()
        );
    }

    // Entry point 2: `share_artifact` agent tool.
    for (tid, target) in [
        (&priv_tid, "on-private.md".to_owned()),
        (&pub_tid, ssh_key.to_string_lossy().into_owned()),
        (&pub_tid, "withheld-0xff.bin".to_owned()),
    ] {
        assert!(
            crate::workflow::execute_in_turn(
                &core,
                tid,
                crate::tools::SHARE_ARTIFACT,
                json!({
                    "op": "publish",
                    "target_kind": "file",
                    "target_ref": target,
                }),
                None,
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        provider.upload_count(),
        0,
        "neither share_create nor share_artifact may invoke publish on forbidden inputs"
    );

    // Entry point 3 (`share_update` workflow) & Entry point 4 (`sync_live_share` live-sync):
    // Start from clean shares on `pub_tid`, then taint the file with 0xFF withheld content,
    // and assert ZERO `provider.update` calls happen!
    let clean_upd = ws.path().join("clean-for-update.md");
    let clean_live = ws.path().join("clean-for-live.md");
    fs_err::write(&clean_upd, "# Clean update doc\n")?;
    fs_err::write(&clean_live, "# Clean live doc\n")?;

    let s_upd = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "clean-for-update.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let s_live = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "clean-for-live.md",
                "liveSync": true,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    core.state.shares.stop_watcher(&s_live);
    assert_eq!(provider.upload_count(), 2);

    // Overwrite both with `0xFF` withheld-ID payload.
    fs_err::write(&clean_upd, &bad_bytes)?;
    fs_err::write(&clean_live, &bad_bytes)?;

    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: pub_tid.clone(),
                operation: "share_update".into(),
                input: Some(json!({ "id": s_upd })),
            },
        )
        .await
        .is_err()
    );
    assert!(!sync_live_share(&core, &s_live).await?);

    // Zero `update()` calls occurred across all forbidden updates!
    assert_eq!(provider.updates.lock().len(), 0);
    assert_eq!(provider.upload_count(), 2);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Additional P1/P2 Review Regression Suite (all 12 targeted scenarios)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn shared_client_share_artifact_tool_confined_and_enrichment_matches_execution_args()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let outside_file = outside.path().join("host-only.txt");
    let inside_file = ws.path().join("inside-tool.md");
    fs_err::write(&outside_file, "HOST ONLY")?;
    fs_err::write(&inside_file, "# Inside\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Shared Client Tool Thread", ws.path())?;

    // 1. Shared-daemon client invoking `share_artifact(op="publish")` on an outside-workspace
    //    file MUST remain confined (must NOT downgrade to LocalUser).
    let err = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: crate::tools::SHARE_ARTIFACT.into(),
            input: Some(json!({
                "op": "publish",
                "target_kind": "file",
                "target_ref": outside_file.to_string_lossy(),
            })),
        },
        None,
        CallPolicy::default(),
        true,
    )
    .await;
    assert!(
        err.is_err(),
        "shared-client share_artifact(op=publish) must enforce workspace confinement"
    );
    assert_eq!(provider.upload_count(), 0);

    // 2. Approval enrichment uses the exact same `ShareArtifactArgs` parser as execution:
    //    passing camelCase `audienceKind: "emails"` (which execution ignores) MUST resolve to
    //    default `org` in the enriched card too — never displaying a narrower audience than executed!
    let mismatched_raw = json!({
        "op": "publish",
        "target_kind": "file",
        "target_ref": "inside-tool.md",
        "audienceKind": "emails",
        "audienceEmails": ["only-one@example.com"],
    });
    let enriched_default =
        crate::artifact_shares::enrich_approval_arguments(&core, &tid, mismatched_raw.clone())
            .await;
    assert_eq!(
        enriched_default["audienceKind"], "org",
        "enrichment must match ShareArtifactArgs parsing and never display unparsed camelCase audience"
    );
    assert_eq!(enriched_default["audienceLabel"], "Workspace organization");

    // Passing valid snake_case `audience_kind: "emails"` resolves to `emails` in BOTH enrichment and execution.
    let valid_email_raw = json!({
        "op": "publish",
        "target_kind": "file",
        "target_ref": "inside-tool.md",
        "audience_kind": "emails",
        "audience_emails": ["only-one@example.com"],
    });
    let enriched_email =
        crate::artifact_shares::enrich_approval_arguments(&core, &tid, valid_email_raw).await;
    assert_eq!(enriched_email["audienceKind"], "emails");
    assert_eq!(enriched_email["audienceLabel"], "1 invited recipient(s)");

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_updates_and_audience_changes_serialized_per_source_key() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("serialized.md");
    fs_err::write(&doc, "# V1\n")?;

    let (core, _events) = make_core(root.path())?;
    let gated = GatedProvider::new("gated");
    // Enable email ACLs via a small wrapper? GatedProvider has supports_email_acl=false,
    // so test Org -> AnyoneWithLink audience change racing a live update!
    core.state.shares.set_test_providers(vec![gated.clone()]);

    let tid = create_thread(&core, "Serialize Thread", ws.path())?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gated",
                "targetKind": "file",
                "targetRef": "serialized.md",
                "audienceKind": "org",
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();

    // Update file to V2 and start a manual `share_update` paused inside `provider.update`.
    fs_err::write(&doc, "# V2\n")?;
    let (entered, release) = gated.arm_update_gate();
    let core_u = core.clone();
    let tid_u = tid.clone();
    let sid_u = share_id.clone();
    let first = tokio::spawn(async move {
        handle(
            &core_u,
            Actor::User,
            Request::Workflow {
                thread_id: tid_u,
                operation: "share_update".into(),
                input: Some(json!({ "id": sid_u })),
            },
        )
        .await
    });
    entered.await?;

    // While first update is in flight, write V3 and start a concurrent `share_create` changing audience!
    fs_err::write(&doc, "# V3 final\n")?;
    let core_c = core.clone();
    let tid_c = tid.clone();
    let second = tokio::spawn(async move {
        handle(
            &core_c,
            Actor::User,
            Request::Workflow {
                thread_id: tid_c,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "gated",
                    "targetKind": "file",
                    "targetRef": "serialized.md",
                    "audienceKind": "anyone_with_link",
                })),
            },
        )
        .await
    });

    // Give `second` a moment to queue on the per-source lock; it must NOT finish before `first` releases.
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !second.is_finished(),
        "concurrent create/audience change on same source_key must serialize behind in-flight update"
    );

    let _ = release.send(());
    let first_res = first.await??;
    let second_res = second.await??;
    assert_eq!(first_res["share"]["revision"], 2);
    assert_eq!(second_res["share"]["revision"], 3);
    assert_eq!(second_res["share"]["audienceKind"], "anyone_with_link");

    // Stored sha256 matches V3 final bytes.
    let stored = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(stored.revision, 3);
    assert_eq!(stored.audience_kind, ShareAudienceKind::AnyoneWithLink);
    assert_eq!(
        stored.sha256,
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"# V3 final\n"))
    );

    core.state.agent.shutdown();
    Ok(())
}

struct GatedRevokeProvider {
    id: String,
    gate_first_revoke: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    revoke_count: AtomicUsize,
}

impl GatedRevokeProvider {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            gate_first_revoke: Mutex::new(None),
            revoke_count: AtomicUsize::new(0),
        })
    }

    fn arm_revoke_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (tx_in, rx_in) = tokio::sync::oneshot::channel();
        let (tx_rel, rx_rel) = tokio::sync::oneshot::channel();
        *self.gate_first_revoke.lock() = Some((tx_in, rx_rel));
        (rx_in, tx_rel)
    }
}

impl ShareProvider for GatedRevokeProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Gated Revoke Provider"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Org".to_owned()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id: format!("rem-{}", req.share_id),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id: req
                    .remote_id
                    .unwrap_or_else(|| format!("rem-{}", req.share_id)),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, _req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        let gate = self.gate_first_revoke.lock().take();
        self.revoke_count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_revoke_ack_does_not_swallow_newer_revoke_generation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("gen.md"), "# Gen test\n")?;

    let (core, _events) = make_core(root.path())?;
    let prov = GatedRevokeProvider::new("gen-prov");
    core.state.shares.set_test_providers(vec![prov.clone()]);

    let tid = create_thread(&core, "Revoke Gen Thread", ws.path())?;
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gen-prov",
                "targetKind": "file",
                "targetRef": "gen.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Pause the first revoke (generation 1) in flight.
    let (rev_entered, rev_release) = prov.arm_revoke_gate();
    let core_r = core.clone();
    let tid_r = tid.clone();
    let sid_r = share_id.clone();
    let revoke_task = tokio::spawn(async move {
        handle(
            &core_r,
            Actor::User,
            Request::Workflow {
                thread_id: tid_r,
                operation: "share_revoke".into(),
                input: Some(json!({ "id": sid_r })),
            },
        )
        .await
    });
    rev_entered.await?;

    // While generation 1 revoke is in flight, bump revoke_generation to 2 (simulating a newer
    // cleanup request / late upload transitioning back to pending_revoke).
    let gen1 = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .revoke_generation;
    assert_eq!(gen1, 1);
    crate::artifact_shares::mark_share_pending_revoke(&core, &share_id)?;
    let gen2 = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .revoke_generation;
    assert_eq!(gen2, 2);

    // Release generation 1's stale ack: it MUST NOT consume generation 2 — a second revoke must run!
    let _ = rev_release.send(());
    let final_res = revoke_task.await??;
    assert_eq!(final_res["share"]["state"], "revoked");
    assert_eq!(
        prov.revoke_count.load(Ordering::SeqCst),
        2,
        "stale gen-1 ack must trigger a second remote revoke for gen-2"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn purge_and_trash_plan_racing_inflight_publish_fail_closed_and_revoke() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("purge-race.md"), "# Purge race\n")?;

    let (core, _events) = make_core(root.path())?;
    let gated = GatedProvider::new("gated");
    core.state.shares.set_test_providers(vec![gated.clone()]);

    // Subcase A: Thread deleted + purged while `share_create` is in flight -> late upload must
    // still persist a durable `pending_revoke` tombstone and call remote `revoke`!
    let t_purge = create_thread(&core, "Purge Race Thread", ws.path())?;
    let (pub_entered, pub_release) = gated.arm_publish_gate();
    let core_p = core.clone();
    let tp_c = t_purge.clone();
    let pub_task = tokio::spawn(async move {
        handle(
            &core_p,
            Actor::User,
            Request::Workflow {
                thread_id: tp_c,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "gated",
                    "targetKind": "file",
                    "targetRef": "purge-race.md",
                })),
            },
        )
        .await
    });
    pub_entered.await?;

    // Retire, delete & purge the thread (and even remove any share rows) while publish is mid-flight.
    {
        let mut store = core.state.store.lock();
        let mut row = store.thread(&t_purge)?;
        row.placement = crate::model::Placement::Retired;
        store.save_thread(&row)?;
        store.delete_thread(&t_purge)?;
    }
    crate::artifact_shares::on_thread_purged(&core, &t_purge)?;
    core.state.store.lock().conn.execute(
        "DELETE FROM artifact_shares WHERE thread_id = ?1",
        [&t_purge],
    )?;

    let _ = pub_release.send(());
    assert!(
        pub_task.await?.is_err(),
        "publish finishing after purge must fail closed"
    );

    let mut purge_revoked = false;
    for _ in 0..50 {
        if !gated.revokes.lock().is_empty() {
            let state: Option<String> = core
                .state
                .store
                .lock()
                .conn
                .query_row(
                    "SELECT state FROM artifact_shares WHERE thread_id = ?1 LIMIT 1",
                    [&t_purge],
                    |r| r.get(0),
                )
                .ok();
            if state.as_deref() == Some("revoked") {
                purge_revoked = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        purge_revoked,
        "late publish after purge must write pending_revoke tombstone and revoke remotely"
    );

    // Subcase B: `trash_plan` racing `share_create` mid-flight fails closed and revokes!
    let t_plan = create_thread(&core, "Plan Race Thread", ws.path())?;
    let plan = core.state.store.lock().create_plan(
        &t_plan,
        json!({
            "name": "Race Plan",
            "overview": "Overview",
            "plan": "Body",
        }),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();

    let (plan_entered, plan_release) = gated.arm_publish_gate();
    let core_pl = core.clone();
    let tpl_c = t_plan.clone();
    let pid_c = plan_id.clone();
    let plan_pub_task = tokio::spawn(async move {
        handle(
            &core_pl,
            Actor::User,
            Request::Workflow {
                thread_id: tpl_c,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "gated",
                    "targetKind": "plan",
                    "targetRef": pid_c,
                })),
            },
        )
        .await
    });
    plan_entered.await?;

    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_plan.clone(),
            operation: "trash_plan".into(),
            input: Some(json!({ "id": plan_id, "revision": 1 })),
        },
    )
    .await?;

    let _ = plan_release.send(());
    assert!(
        plan_pub_task.await?.is_err(),
        "plan trashed mid-publish must fail closed"
    );

    let mut plan_revoked = false;
    for _ in 0..50 {
        let count = gated.revokes.lock().len();
        if count >= 2 {
            plan_revoked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        plan_revoked,
        "plan trashed mid-publish must revoke the remote upload"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn local_history_fence_blocks_new_shares_and_missing_provider_fails_closed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    fs_err::write(ws.path().join("fenced.md"), "# Fenced\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Fence Thread", ws.path())?;

    // 1. In-memory clearing fence + store-lock serialized `has_unrevoked_shares` blocks `share_create`.
    {
        let _fence = crate::artifact_shares::enter_clearing_fence(&core);
        assert!(!crate::artifact_shares::has_unrevoked_shares(&core)?);
        assert!(
            handle(
                &core,
                Actor::User,
                Request::Workflow {
                    thread_id: tid.clone(),
                    operation: "share_create".into(),
                    input: Some(json!({
                        "provider": "cloud-a",
                        "targetKind": "file",
                        "targetRef": "fenced.md",
                    })),
                },
            )
            .await
            .is_err()
        );
    }

    // 2. Create an active share, then uninstall its provider (`ProviderMissing`):
    //    `local_history::admit(..., Scope::History)` MUST fail closed in its retryable `revoking`
    //    state so tombstones are never discarded while external links remain live!
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "fenced.md",
            })),
        },
    )
    .await?;

    core.state.shares.set_test_providers(vec![]);
    let reset_id = Uuid::new_v4().to_string();
    let err = crate::local_history::admit(&core, &reset_id, crate::local_history::Scope::History)
        .await
        .expect_err("missing provider during reset must fail closed in revoking state");
    assert!(
        format!("{err:#}").contains("cloud-a"),
        "error should name the missing provider: {err:#}"
    );
    assert!(crate::local_history::requested(root.path()));
    let marker_text = fs_err::read_to_string(root.path().join(crate::local_history::MARKER))?;
    assert!(marker_text.contains("\"revoking\":true"));
    assert!(
        crate::local_history::prepare(root.path(), archive.path(), None)?.is_none(),
        "prepare must refuse to wipe DB while ProviderMissing share remains unrevoked"
    );

    // While the deletion marker is recorded on disk, re-registering provider still fences new shares.
    core.state.shares.set_test_providers(vec![provider.clone()]);
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": "fenced.md",
                })),
            },
        )
        .await
        .is_err()
    );

    // Once the provider is back, `local_history::retry` revokes the share and clears `revoking`!
    crate::local_history::retry(&core).await?;
    let marker_after = fs_err::read_to_string(root.path().join(crate::local_history::MARKER))?;
    assert!(!marker_after.contains("\"revoking\":true"));
    assert!(!crate::artifact_shares::has_unrevoked_shares(&core)?);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn unicode_entities_explicit_cwd_offline_reconcile_caller_auth_and_nontext_gating()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = tempfile::tempdir()?;
    let docs = repo.path().join("docs");
    let outside = tempfile::tempdir()?;
    fs_err::create_dir_all(&docs)?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    // Create a private thread so withheld scanning & non-text gating are active.
    let priv_tid = create_thread(&core, "Private Unicode Test", repo.path())?;
    core.state
        .store
        .lock()
        .set_flag(&priv_tid, "private", true)?;

    let pub_tid = create_thread(&core, "Public Repo Thread", repo.path())?;

    // 1. Unicode text `&你好` with withheld threads present MUST pass without UTF-8 slicing panic!
    fs_err::write(
        repo.path().join("unicode.md"),
        "Hello &你好 &🎉 <!--中文--> \\你好 %ZZ &amp; clean\n",
    )?;
    let uni_res = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "unicode.md",
            })),
        },
    )
    .await?;
    assert_eq!(uni_res["share"]["state"], "active");

    // 2. Explicit `cwd` (`/repo/docs` + `x.md` from thread rooted at `/repo`) is persisted across updates!
    fs_err::write(repo.path().join("x.md"), "# Decoy at repo root\n")?;
    let docs_x = docs.join("x.md");
    fs_err::write(&docs_x, "# Docs V1\n")?;
    let cwd_share = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "x.md",
                "cwd": docs.to_string_lossy(),
                "liveSync": true,
            })),
        },
    )
    .await?;
    let cwd_share_id = cwd_share["share"]["id"].as_str().unwrap().to_owned();
    let stored_cwd = get_share(&core.state.store.lock(), &cwd_share_id)?.unwrap();
    assert_eq!(
        stored_cwd.resolution_cwd.as_deref(),
        Some(docs.to_string_lossy().as_ref())
    );

    // Edit `/repo/docs/x.md` and run manual `share_update` -> must read `/repo/docs/x.md`, NOT `/repo/x.md`!
    core.state.shares.stop_watcher(&cwd_share_id);
    fs_err::write(&docs_x, "# Docs V2\n")?;
    let upd = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": cwd_share_id })),
        },
    )
    .await?;
    assert_eq!(upd["share"]["revision"], 2);
    assert_eq!(
        upd["share"]["sha256"],
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"# Docs V2\n"))
    );

    // 3. Caller-unauthorized `share_update` from peer / shared client on an outside-workspace
    //    local-user share MUST return error WITHOUT revoking the owner's active share!
    let outside_doc = outside.path().join("owner-outside.md");
    fs_err::write(&outside_doc, "# Owner V1\n")?;
    let owner_share = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": outside_doc.to_string_lossy(),
            })),
        },
    )
    .await?;
    let owner_share_id = owner_share["share"]["id"].as_str().unwrap().to_owned();

    let peer_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    assert!(
        handle_in_with_policy(
            &core,
            Actor::Peer("peer-x".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_update".into(),
                input: Some(json!({ "id": owner_share_id })),
            },
            None,
            peer_policy.clone(),
        )
        .await
        .is_err()
    );
    assert!(
        crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_set_live_sync".into(),
                input: Some(json!({ "id": owner_share_id, "liveSync": true })),
            },
            None,
            CallPolicy::default(),
            true,
        )
        .await
        .is_err()
    );
    // Owner's share MUST remain active with 0 revocations!
    assert_eq!(
        get_share(&core.state.store.lock(), &owner_share_id)?
            .unwrap()
            .state,
        ShareState::Active,
        "peer/shared-client CallerUnauthorized must NEVER auto-revoke owner's share"
    );
    assert_eq!(provider.revoke_calls().len(), 0);

    // Unified peer error for missing thread ID matches withheld thread (`"Not available on this host"`).
    let missing_tid_err = handle_in_with_policy(
        &core,
        Actor::Peer("peer-x".into()),
        Request::Workflow {
            thread_id: Uuid::new_v4().to_string(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "unicode.md",
            })),
        },
        None,
        peer_policy,
    )
    .await
    .unwrap_err();
    assert_eq!(format!("{missing_tid_err:#}"), "Not available on this host");

    // 4. Non-text / offset-shifted `%PDF-` / PNG binary files fail closed when unthreaded while withheld threads exist!
    let offset_pdf = repo.path().join("shifted.pdf");
    fs_err::write(&offset_pdf, b"0000%PDF-1.7\x00\x01\x02binary-stream")?;
    let png_bin = repo.path().join("img.png");
    fs_err::write(
        &png_bin,
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01",
    )?;
    for path in [&offset_pdf, &png_bin] {
        assert!(
            handle(
                &core,
                Actor::User,
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_create".into(),
                    input: Some(json!({
                        "provider": "cloud-a",
                        "targetKind": "file",
                        "targetRef": path.to_string_lossy(),
                        "cwd": repo.path().to_string_lossy(),
                    })),
                },
            )
            .await
            .is_err(),
            "non-text binary/offset-PDF {} must fail closed when unthreaded with withheld threads present",
            path.display()
        );
    }

    // 5. Offline edit reconciled immediately when live watcher restarts on startup (`artifact_shares::start`)!
    core.state.agent.shutdown();
    core.state.shares.stop_all_watchers();
    drop(core);

    // Edit `/repo/docs/x.md` while the daemon is offline!
    fs_err::write(&docs_x, "# Docs V3 offline edit\n")?;

    let (core2, _events2) = make_core(root.path())?;
    let provider2 = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core2
        .state
        .shares
        .set_test_providers(vec![provider2.clone()]);
    crate::artifact_shares::start(&core2);

    let expected_v3_hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
        b"# Docs V3 offline edit\n",
    ));
    let mut reconciled = false;
    for _ in 0..50 {
        let row = get_share(&core2.state.store.lock(), &cwd_share_id)?.unwrap();
        if row.sha256 == expected_v3_hash && row.revision == 3 {
            reconciled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        reconciled,
        "offline edit to live-synced file must reconcile automatically on startup"
    );
    assert_eq!(provider2.updates.lock().len(), 1);

    core2.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Final Polish Regressions (Items 1-10)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn share_artifact_tool_gated_out_when_no_provider_registered() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    core.state.shares.set_test_providers(vec![]);

    // Static `tools::specs()` omits `share_artifact` when no extension share provider is registered.
    let static_has_share = crate::tools::specs(
        true,
        true,
        crate::memory::Participation {
            consume: true,
            capture: true,
        },
        true,
        true,
    )
    .into_iter()
    .any(|s| s.name == crate::tools::SHARE_ARTIFACT);
    assert_eq!(static_has_share, crate::artifact_shares::has_providers());
    assert!(!crate::artifact_shares::has_providers_for(&core));
    assert_eq!(
        crate::agent::tool_unavailable_reason(&core, crate::tools::SHARE_ARTIFACT).as_deref(),
        Some("No share provider is configured"),
        "zero-provider share_artifact must fail pre-approval with clear error instead of prompting or reporting user denial"
    );

    // Even if an approval request for `share_artifact` is constructed with 0 providers,
    // `tool_approval` returns false immediately and creates ZERO pending approval cards!
    let tid = create_thread(&core, "No Provider Thread", ws.path())?;
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&tid)?;
        row.status = crate::model::Status::Running;
        store.save_thread(&row)?;
    }
    let epoch = core.state.agent.kill_epoch(&tid);
    let approved = crate::agent::with_session_for_test(&tid, epoch, async {
        core.state
            .agent
            .tool_approval(
                &core,
                &tid,
                Approval {
                    id: "no-prov-share".into(),
                    call_id: "call-no-prov".into(),
                    tool: crate::tools::SHARE_ARTIFACT.into(),
                    arguments: json!({
                        "op": "publish",
                        "target_kind": "file",
                        "target_ref": "a.md",
                    }),
                    class: Class::Share,
                },
            )
            .await
    })
    .await;
    assert!(!approved);
    let pending = crate::store::rows(
        &core.state.store.lock().conn,
        "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval'",
        [&tid],
    )?;
    assert!(
        pending.is_empty(),
        "must not prompt user for approval when no share provider is registered"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_artifact_preflight_errors_unified_and_cross_thread_reshare_discloses_widening()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("shared.md"), "# Shared between threads\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    // 1. Peer artifact error oracle check: private thread's trashed plan, wrong-kind brief, and
    //    nonexistent ID MUST all return the identical `"Not available on this host"` error.
    let priv_tid = create_thread(&core, "Private Oracle Thread", ws.path())?;
    let priv_plan = core.state.store.lock().create_plan(
        &priv_tid,
        json!({"name": "Secret Plan", "overview": "O", "plan": "B"}),
    )?;
    let priv_plan_id = priv_plan["id"].as_str().unwrap().to_owned();
    core.state
        .store
        .lock()
        .set_plan_trashed(&priv_tid, &priv_plan_id, 1, true)?;
    let priv_brief = core.state.store.lock().create_brief(
        &priv_tid,
        json!({"title": "Secret Brief", "summary": "S", "text": "T"}),
    )?;
    let priv_brief_id = priv_brief["id"].as_str().unwrap().to_owned();
    core.state
        .store
        .lock()
        .set_flag(&priv_tid, "private", true)?;

    let incompat_peer = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: false,
        peer_supported_flags: BTreeSet::new(),
    };
    for (kind, target_ref) in [
        ("plan", priv_plan_id.as_str()),
        ("plan", priv_brief_id.as_str()),
        ("brief", priv_brief_id.as_str()),
        ("brief", "nonexistent-artifact-id"),
    ] {
        let err = handle_in_with_policy(
            &core,
            Actor::Peer("legacy-peer".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": kind,
                    "targetRef": target_ref,
                })),
            },
            None,
            incompat_peer.clone(),
        )
        .await
        .expect_err("peer targeting private/trashed/missing artifact must fail");
        assert_eq!(
            format!("{err:#}"),
            "Not available on this host",
            "peer error for ({kind}, {target_ref}) must be unified"
        );
    }

    // 2. Cross-thread re-sharing enrichment & ownership preservation:
    let thread_a = create_thread(&core, "Owner Thread A", ws.path())?;
    let thread_b = create_thread(&core, "Other Thread B", ws.path())?;

    let initial = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_a.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "shared.md",
                "audienceKind": "emails",
                "audienceEmails": ["one@example.com"],
            })),
        },
    )
    .await?;
    let share_id = initial["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(initial["share"]["threadId"], thread_a);

    // Agent in Thread B calls `share_artifact(op="publish")` omitting audience (defaults to Org -> widens!).
    let enriched_wide = crate::artifact_shares::enrich_approval_arguments(
        &core,
        &thread_b,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "shared.md",
        }),
    )
    .await;
    assert_eq!(enriched_wide["updatesExisting"], true);
    assert_eq!(enriched_wide["existingAudienceKind"], "emails");
    assert_eq!(
        enriched_wide["existingAudienceLabel"],
        "1 invited recipient(s)"
    );
    assert_eq!(enriched_wide["audienceKind"], "org");
    assert_eq!(enriched_wide["audienceWidens"], true);
    assert!(
        enriched_wide["approvalNote"]
            .as_str()
            .unwrap()
            .contains("another thread")
            && enriched_wide["approvalNote"]
                .as_str()
                .unwrap()
                .contains("widens audience")
    );

    // Adding a second email also reports `audienceWidens: true`; same email reports `audienceWidens: false`.
    let enriched_add_email = crate::artifact_shares::enrich_approval_arguments(
        &core,
        &thread_b,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "shared.md",
            "audience_kind": "emails",
            "audience_emails": ["one@example.com", "two@example.com"],
        }),
    )
    .await;
    assert_eq!(enriched_add_email["audienceWidens"], true);

    let enriched_same_email = crate::artifact_shares::enrich_approval_arguments(
        &core,
        &thread_b,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "shared.md",
            "audience_kind": "emails",
            "audience_emails": ["one@example.com"],
        }),
    )
    .await;
    assert_eq!(enriched_same_email["audienceWidens"], false);

    // Updating from Thread B preserves Thread A as `threadId`!
    let updated = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_b.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "shared.md",
                "audienceKind": "org",
            })),
        },
    )
    .await?;
    assert_eq!(updated["share"]["id"], share_id);
    assert_eq!(
        updated["share"]["threadId"], thread_a,
        "re-sharing from Thread B must preserve original owning threadId"
    );

    core.state.agent.shutdown();
    Ok(())
}

struct FailingUploadAndStatusProvider {
    id: String,
    status_gate: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    update_gate: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    fail_update: AtomicBool,
    update_calls: AtomicUsize,
    publish_calls: AtomicUsize,
    revoke_calls: AtomicUsize,
}

impl FailingUploadAndStatusProvider {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            status_gate: Mutex::new(None),
            update_gate: Mutex::new(None),
            fail_update: AtomicBool::new(false),
            update_calls: AtomicUsize::new(0),
            publish_calls: AtomicUsize::new(0),
            revoke_calls: AtomicUsize::new(0),
        })
    }

    fn arm_status_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (tx_in, rx_in) = tokio::sync::oneshot::channel();
        let (tx_rel, rx_rel) = tokio::sync::oneshot::channel();
        *self.status_gate.lock() = Some((tx_in, rx_rel));
        (rx_in, tx_rel)
    }

    fn arm_update_gate(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (tx_in, rx_in) = tokio::sync::oneshot::channel();
        let (tx_rel, rx_rel) = tokio::sync::oneshot::channel();
        *self.update_gate.lock() = Some((tx_in, rx_rel));
        (rx_in, tx_rel)
    }
}

impl ShareProvider for FailingUploadAndStatusProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Gated Status/Error Provider"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Org".to_owned()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        let gate = self.status_gate.lock().take();
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            ShareProviderStatus::Ready
        })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        self.publish_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id: format!("rem-{}", req.share_id),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let gate = self.update_gate.lock().take();
        let fail = self.fail_update.load(Ordering::SeqCst);
        self.update_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.await;
            }
            if fail {
                bail!("dropped HTTP response after remote commit");
            }
            Ok(ShareRemoteResult {
                remote_id: req
                    .remote_id
                    .unwrap_or_else(|| format!("rem-{}", req.share_id)),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, _req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        self.revoke_calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(start_paused = true)]
async fn status_pause_revalidates_before_dispatch_and_uncertain_upload_error_triggers_revoke()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc1 = ws.path().join("status-race.md");
    let doc2 = ws.path().join("err-race.md");
    fs_err::write(&doc1, "# V1\n")?;
    fs_err::write(&doc2, "# V1\n")?;

    let (core, _events) = make_core(root.path())?;
    let prov = FailingUploadAndStatusProvider::new("gated-err");
    core.state.shares.set_test_providers(vec![prov.clone()]);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));

    // Subcase A: Pause `provider.status` during `share_update`, revoke the share while paused,
    // then release `status` -> `provider.update` MUST NOT be called (0 calls)!
    let t1 = create_thread(&core, "Status Pause Thread", ws.path())?;
    let share1_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t1.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gated-err",
                "targetKind": "file",
                "targetRef": "status-race.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    fs_err::write(&doc1, "# V2\n")?;
    let (st_entered, st_release) = prov.arm_status_gate();
    let core_s = core.clone();
    let t1_s = t1.clone();
    let s1_s = share1_id.clone();
    let upd_task = tokio::spawn(async move {
        handle(
            &core_s,
            Actor::User,
            Request::Workflow {
                thread_id: t1_s,
                operation: "share_update".into(),
                input: Some(json!({ "id": s1_s })),
            },
        )
        .await
    });
    st_entered.await?;

    // Revoke share while `provider.status()` is paused!
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t1.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share1_id })),
        },
    )
    .await?;

    let _ = st_release.send(());
    assert!(
        upd_task.await?.is_err(),
        "share_update must abort after status() sees share was revoked"
    );
    assert_eq!(
        prov.update_calls.load(Ordering::SeqCst),
        0,
        "provider.update must NEVER be invoked when share revoked during status()"
    );

    // Subcase B: Uncertain upload error after concurrent revoke triggers a SECOND remote revoke!
    let t2 = create_thread(&core, "Uncertain Err Thread", ws.path())?;
    let share2_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t2.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gated-err",
                "targetKind": "file",
                "targetRef": "err-race.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    fs_err::write(&doc2, "# V2 dropped response\n")?;
    prov.fail_update.store(true, Ordering::SeqCst);
    let (u_entered, u_release) = prov.arm_update_gate();
    let core_u = core.clone();
    let t2_u = t2.clone();
    let s2_u = share2_id.clone();
    let revokes_before = prov.revoke_calls.load(Ordering::SeqCst);
    let err_upd_task = tokio::spawn(async move {
        handle(
            &core_u,
            Actor::User,
            Request::Workflow {
                thread_id: t2_u,
                operation: "share_update".into(),
                input: Some(json!({ "id": s2_u })),
            },
        )
        .await
    });
    u_entered.await?;

    // Verify `upload_in_flight` is persisted in SQLite while the upload is running!
    assert!(
        get_share(&core.state.store.lock(), &share2_id)?
            .unwrap()
            .upload_in_flight
    );

    // Concurrent explicit revoke confirms `state == revoked` (revoke #1 for share2).
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t2.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share2_id })),
        },
    )
    .await?;
    assert_eq!(prov.revoke_calls.load(Ordering::SeqCst), revokes_before + 1);

    // Now release the in-flight upload which returns `Err("dropped HTTP response")`!
    let _ = u_release.send(());
    assert!(err_upd_task.await?.is_err());

    // A SECOND remote revoke MUST run because the dropped upload may have committed remotely!
    assert!(
        poll_paused_until(|| prov.revoke_calls.load(Ordering::SeqCst) >= revokes_before + 2).await,
        "uncertain upload error after concurrent revoke must dispatch a second remote revoke"
    );
    advance_past_grace(Duration::from_secs(6)).await;
    let second_revoke_ran = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &share2_id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                prov.revoke_calls.load(Ordering::SeqCst) >= revokes_before + 2
                    && row.state == ShareState::Revoked
                    && !row.upload_in_flight
            })
    })
    .await;
    assert!(
        second_revoke_ran,
        "uncertain upload error after concurrent revoke must dispatch a second remote revoke"
    );

    // Also verify startup recovery on a crashed `state='revoked', upload_in_flight=1` row re-revokes
    // immediately and finalizes `revoked` after monotonic grace elapses!
    core.state.store.lock().conn.execute(
        "UPDATE artifact_shares SET upload_in_flight = 1 WHERE id = ?1",
        [&share2_id],
    )?;
    let before_crash_rec = prov.revoke_calls.load(Ordering::SeqCst);
    assert_eq!(recover_pending_revokes(&core).await?, 0);
    assert!(prov.revoke_calls.load(Ordering::SeqCst) > before_crash_rec);
    advance_past_grace(Duration::from_secs(6)).await;
    let crash_confirmed = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &share2_id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                row.state == ShareState::Revoked
                    && !row.upload_in_flight
                    && !row.upload_uncertain
                    && prov.revoke_calls.load(Ordering::SeqCst) >= before_crash_rec + 2
            })
    })
    .await;
    assert!(crash_confirmed);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn user_version_schema_fence_raises_to_5_while_unrevoked_and_drops_to_2_on_revoke()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("fence-doc.md"), "# Fence\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let user_version = |c: &Core| -> Result<i64> {
        Ok(c.state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    };

    // Clean store starts at user_version 2.
    assert_eq!(user_version(&core)?, 2);

    let tid = create_thread(&core, "Fence Version Thread", ws.path())?;
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "fence-doc.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Active share raises PRAGMA user_version to 5 (blocking pre-sharing binaries).
    assert_eq!(user_version(&core)?, 5);

    // Offline revoke keeps share in `pending_revoke` -> user_version stays 5!
    provider.set_fail_revoke(true);
    let pending = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(pending["share"]["state"], "pending_revoke");
    assert_eq!(user_version(&core)?, 5);

    // Reopening a user_version=5 store succeeds in this build!
    core.state.agent.shutdown();
    drop(core);

    let (core2, _events2) = make_core(root.path())?;
    let provider2 = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core2
        .state
        .shares
        .set_test_providers(vec![provider2.clone()]);
    assert_eq!(user_version(&core2)?, 5);

    // Once recovery confirms the revoke, PRAGMA user_version drops back to 2!
    assert_eq!(recover_pending_revokes(&core2).await?, 1);
    assert_eq!(user_version(&core2)?, 2);

    core2.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn live_sync_reconciles_brief_edit_made_mid_publish_and_plan_edit_on_startup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let gated = GatedProvider::new("gated");
    core.state.shares.set_test_providers(vec![gated.clone()]);

    let tid = create_thread(&core, "Brief Reconcile Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Live Brief",
            "summary": "S1",
            "text": "Brief v1",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    // Start `share_create(liveSync: true)` on Brief v1, pause inside `provider.publish`.
    let (entered, release) = gated.arm_publish_gate();
    let core_c = core.clone();
    let tid_c = tid.clone();
    let bid_c = brief_id.clone();
    let create_task = tokio::spawn(async move {
        handle(
            &core_c,
            Actor::User,
            Request::Workflow {
                thread_id: tid_c,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "gated",
                    "targetKind": "brief",
                    "targetRef": bid_c,
                    "liveSync": true,
                })),
            },
        )
        .await
    });
    entered.await?;

    // Edit the brief to v2 WHILE initial publish is in flight!
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 1,
                "text": "Brief v2 edited mid-publish",
            })),
        },
    )
    .await?;

    let _ = release.send(());
    let created = create_task.await??;
    let brief_share_id = created["share"]["id"].as_str().unwrap().to_owned();

    // Initial live-sync reconciliation for briefs MUST automatically push v2!
    let expected_v2_hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
        b"Brief v2 edited mid-publish",
    ));
    let mut brief_reconciled = false;
    for _ in 0..50 {
        let row = get_share(&core.state.store.lock(), &brief_share_id)?.unwrap();
        if row.sha256 == expected_v2_hash && row.revision == 2 {
            brief_reconciled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        brief_reconciled,
        "brief edited mid-publish with liveSync=true must reconcile automatically"
    );

    // Also create a live-synced Plan share, edit it directly in SQLite (simulating offline edit),
    // reopen a fresh Core, and run `artifact_shares::start(&core2)` -> reconciles on startup!
    let plan = core.state.store.lock().create_plan(
        &tid,
        json!({
            "name": "Live Plan",
            "overview": "O1",
            "plan": "Plan v1",
        }),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    let plan_share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gated",
                "targetKind": "plan",
                "targetRef": plan_id,
                "liveSync": true,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    core.state.store.lock().update_plan(
        &tid,
        json!({
            "id": plan_id,
            "revision": 1,
            "plan": "Plan v2 offline",
        }),
    )?;
    core.state.agent.shutdown();
    drop(core);

    let (core2, _events2) = make_core(root.path())?;
    let gated2 = GatedProvider::new("gated");
    core2.state.shares.set_test_providers(vec![gated2.clone()]);
    crate::artifact_shares::start(&core2);

    let mut plan_reconciled = false;
    for _ in 0..50 {
        let row = get_share(&core2.state.store.lock(), &plan_share_id)?.unwrap();
        if row.revision == 2 {
            plan_reconciled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        plan_reconciled,
        "live-synced plan edited offline must reconcile automatically on startup"
    );

    core2.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Final Surgical Round Regressions (P1 #1-#5, P2 #6, Escape Hatch & Nits)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn durable_commit_runs_for_upload_intent_and_revocation_boundaries() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("durable.md");
    fs_err::write(&doc, "# Durable v1\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Durable Commit Thread", ws.path())?;

    let before_create = core.state.store.lock().wal_sync_count();
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "durable.md",
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let after_create = core.state.store.lock().wal_sync_count();
    assert!(
        after_create > before_create,
        "share_create must durably commit upload intent via with_durable_commit (before={before_create}, after={after_create})"
    );

    fs_err::write(&doc, "# Durable v2\n")?;
    let before_update = core.state.store.lock().wal_sync_count();
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    let after_update = core.state.store.lock().wal_sync_count();
    assert!(
        after_update > before_update,
        "share_update must durably commit upload_in_flight via with_durable_commit"
    );

    let before_revoke = core.state.store.lock().wal_sync_count();
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    let after_revoke = core.state.store.lock().wal_sync_count();
    assert!(
        after_revoke > before_revoke,
        "share_revoke must durably commit pending_revoke tombstone via with_durable_commit"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_upload_task_still_runs_late_privacy_check_and_revokes_remotely() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("cancel.md"), "# Cancel mid-upload\n")?;

    let (core, _events) = make_core(root.path())?;
    let gated = GatedProvider::new("gated");
    core.state.shares.set_test_providers(vec![gated.clone()]);

    let tid = create_thread(&core, "Cancel Upload Thread", ws.path())?;
    let (pub_entered, pub_release) = gated.arm_publish_gate();

    let core_c = core.clone();
    let tid_c = tid.clone();
    let caller_handle = tokio::spawn(async move {
        handle(
            &core_c,
            Actor::User,
            Request::Workflow {
                thread_id: tid_c,
                operation: crate::tools::SHARE_ARTIFACT.into(),
                input: Some(json!({
                    "op": "publish",
                    "provider": "gated",
                    "target_kind": "file",
                    "target_ref": "cancel.md",
                })),
            },
        )
        .await
    });
    pub_entered.await?;

    // Cancel/abort the caller future while the provider upload is in flight!
    caller_handle.abort();
    let _ = caller_handle.await;

    // Mark the owning thread private while the detached upload is still running!
    core.state.store.lock().set_flag(&tid, "private", true)?;

    // Release the provider upload: the detached task MUST run late-upload tombstone +
    // #30936 watermark checks, refuse to commit `active`, and revoke remotely!
    let _ = pub_release.send(());

    let mut revoked_cleanly = false;
    for _ in 0..60 {
        let active_count: i64 = core.state.store.lock().conn.query_row(
            "SELECT count(*) FROM artifact_shares WHERE thread_id = ?1 AND state = 'active'",
            [&tid],
            |r| r.get(0),
        )?;
        let revoked_count: i64 = core.state.store.lock().conn.query_row(
            "SELECT count(*) FROM artifact_shares WHERE thread_id = ?1 AND state = 'revoked'",
            [&tid],
            |r| r.get(0),
        )?;
        if active_count == 0 && revoked_count >= 1 && !gated.revokes.lock().is_empty() {
            revoked_cleanly = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        revoked_cleanly,
        "detached upload after caller cancellation must never leave row active and must revoke remotely"
    );

    core.state.agent.shutdown();
    Ok(())
}

struct FailingAudienceProvider {
    id: String,
    fail_update: AtomicBool,
    revokes: Mutex<Vec<ShareRevoke>>,
}

impl FailingAudienceProvider {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            fail_update: AtomicBool::new(false),
            revokes: Mutex::new(Vec::new()),
        })
    }
}

impl ShareProvider for FailingAudienceProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Failing Audience Provider"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, kind: ShareAudienceKind, emails: &[String]) -> String {
        match kind {
            ShareAudienceKind::Emails => format!("{} invited recipient(s)", emails.len()),
            _ => "Org".to_owned(),
        }
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: true,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id: format!("rem-{}", req.share_id),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let fail = self.fail_update.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                bail!("transport dropped after applying narrowed ACL remotely");
            }
            Ok(ShareRemoteResult {
                remote_id: req
                    .remote_id
                    .unwrap_or_else(|| format!("rem-{}", req.share_id)),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        self.revokes.lock().push(req);
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(start_paused = true)]
async fn uncertain_audience_narrowing_error_and_crash_recovery_fail_closed_to_revoke() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("acl.md"), "# ACL v1\n")?;
    fs_err::write(ws.path().join("acl2.md"), "# ACL2 v1\n")?;

    let (core, _events) = make_core(root.path())?;
    let prov = FailingAudienceProvider::new("acl-prov");
    core.state.shares.set_test_providers(vec![prov.clone()]);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));

    let tid = create_thread(&core, "ACL Narrow Thread", ws.path())?;
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acl-prov",
                "targetKind": "file",
                "targetRef": "acl.md",
                "audienceKind": "org",
                "liveSync": true,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Narrow audience from `org` to `emails`, simulating an uncertain transport error after remote apply.
    prov.fail_update.store(true, Ordering::SeqCst);
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "acl-prov",
                    "targetKind": "file",
                    "targetRef": "acl.md",
                    "audienceKind": "emails",
                    "audienceEmails": ["restricted@example.com"],
                    "liveSync": true,
                })),
            },
        )
        .await
        .is_err()
    );

    // Must fail closed to pending_revoke -> revoked (NEVER left active with the old broader `org` ACL!).
    assert!(
        poll_paused_until(|| !prov.revokes.lock().is_empty()).await,
        "immediate revoke must run after uncertain audience-changing error"
    );
    advance_past_grace(Duration::from_secs(6)).await;
    let revoked = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &share_id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                row.state == ShareState::Revoked
                    && !row.live_sync
                    && !row.audience_change_in_flight
                    && !prov.revokes.lock().is_empty()
            })
    })
    .await;
    assert!(
        revoked,
        "uncertain audience-changing update error must fail closed and revoke remotely"
    );

    // Also test startup recovery on a crashed `upload_in_flight=1 AND audience_change_in_flight=1` row!
    prov.fail_update.store(false, Ordering::SeqCst);
    let share2_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "acl-prov",
                "targetKind": "file",
                "targetRef": "acl2.md",
                "audienceKind": "org",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    core.state.store.lock().conn.execute(
        "UPDATE artifact_shares SET upload_in_flight = 1, audience_change_in_flight = 1 WHERE id = ?1",
        [&share2_id],
    )?;
    let revokes_before = prov.revokes.lock().len();
    assert_eq!(recover_pending_revokes(&core).await?, 0);
    assert!(prov.revokes.lock().len() > revokes_before);
    advance_past_grace(Duration::from_secs(6)).await;
    let row2_confirmed = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &share2_id)
            .ok()
            .flatten()
            .is_some_and(|row2| {
                row2.state == ShareState::Revoked
                    && !row2.upload_in_flight
                    && !row2.audience_change_in_flight
                    && !row2.upload_uncertain
                    && prov.revokes.lock().len() >= revokes_before + 2
            })
    })
    .await;
    assert!(row2_confirmed);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_delegation_tracks_owner_preserves_audience_and_revokes_on_private_target()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    // (a) & (c): Share plan from Thread A with narrow `emails` audience -> delegate to non-private
    // Thread B -> verify `thread_id` moves to B, original `emails` audience is preserved without
    // widening, and marking Thread B private revokes the plan share!
    let thread_a = create_thread(&core, "Plan Owner A", ws.path())?;
    let plan = core.state.store.lock().create_plan(
        &thread_a,
        json!({
            "name": "Delegated Plan",
            "overview": "Overview",
            "plan": "Plan body",
        }),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();

    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_a.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "plan",
                "targetRef": plan_id,
                "audienceKind": "emails",
                "audienceEmails": ["alice@example.com"],
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();

    let delegated = core.state.store.lock().delegate_plan(
        &thread_a,
        serde_json::from_value(json!({
            "plan": plan_id,
            "revision": 1,
            "prompt": "Continue executing plan",
            "relationship": "child",
        }))?,
    )?;
    let thread_b = delegated["thread"]["id"].as_str().unwrap().to_owned();

    let moved = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(moved.thread_id.as_deref(), Some(thread_b.as_str()));
    assert_eq!(moved.state, ShareState::Active);
    assert_eq!(moved.audience_kind, ShareAudienceKind::Emails);
    assert_eq!(moved.audience_emails, vec!["alice@example.com".to_owned()]);

    // Marking new owner Thread B private auto-revokes the delegated plan share!
    core.state
        .store
        .lock()
        .set_flag(&thread_b, "private", true)?;
    let mut b_revoked = false;
    for _ in 0..50 {
        if get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state
            == ShareState::Revoked
        {
            b_revoked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        b_revoked,
        "marking delegated plan owner thread private must revoke the plan share"
    );

    // (b): Delegating a shared plan directly to a private thread marks `pending_revoke` inside the
    // transaction and revokes remotely!
    let thread_c = create_thread(&core, "Plan Owner C", ws.path())?;
    let plan2 = core.state.store.lock().create_plan(
        &thread_c,
        json!({
            "name": "Delegated To Private Plan",
            "overview": "Overview",
            "plan": "Plan 2 body",
        }),
    )?;
    let plan2_id = plan2["id"].as_str().unwrap().to_owned();
    let share2_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_c.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "plan",
                "targetRef": plan2_id,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Simulate delegating `plan2` directly onto an already-private target thread inside one tx.
    let priv_target = create_thread(&core, "Already Private Target", ws.path())?;
    core.state
        .store
        .lock()
        .set_flag(&priv_target, "private", true)?;
    let marked = {
        let mut store = core.state.store.lock();
        let target_thread = store.thread(&priv_target)?;
        store.with_durable_commit(|store| {
            let tx = store.conn.transaction()?;
            tx.execute(
                "UPDATE artifacts SET thread_id = ?2, body = json_set(body, '$.threadId', ?2) WHERE id = ?1",
                rusqlite::params![plan2_id, priv_target],
            )?;
            let count =
                crate::artifact_shares::on_plan_delegated_conn(&tx, &plan2_id, &target_thread)?;
            tx.commit()?;
            Ok(count)
        })?
    };
    assert_eq!(marked, 1);
    assert_eq!(
        get_share(&core.state.store.lock(), &share2_id)?
            .unwrap()
            .state,
        ShareState::PendingRevoke
    );
    crate::artifact_shares::notify_thread_shares_pending_revoke(&core.state.host, &priv_target);

    let mut priv_delegated_revoked = false;
    for _ in 0..50 {
        if get_share(&core.state.store.lock(), &share2_id)?
            .unwrap()
            .state
            == ShareState::Revoked
        {
            priv_delegated_revoked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        priv_delegated_revoked,
        "delegating a plan directly onto a private thread must mark pending_revoke and revoke remotely"
    );

    // Also verify `recover_pending_revokes` catches an active plan share whose `artifacts.thread_id`
    // drifted onto a private thread (defense in depth)!
    let thread_d = create_thread(&core, "Plan Owner D", ws.path())?;
    let plan3 = core.state.store.lock().create_plan(
        &thread_d,
        json!({
            "name": "Recovery Owner Check Plan",
            "overview": "O",
            "plan": "Body",
        }),
    )?;
    let plan3_id = plan3["id"].as_str().unwrap().to_owned();
    let share3_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_d.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "plan",
                "targetRef": plan3_id,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    core.state.store.lock().conn.execute(
        "UPDATE artifacts SET thread_id = ?2, body = json_set(body, '$.threadId', ?2) WHERE id = ?1",
        rusqlite::params![plan3_id, priv_target],
    )?;
    assert_eq!(recover_pending_revokes(&core).await?, 1);
    assert_eq!(
        get_share(&core.state.store.lock(), &share3_id)?
            .unwrap()
            .state,
        ShareState::Revoked
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn in_flight_revoke_worker_dirty_flag_runs_second_pass_instead_of_dropping() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("dirty-worker.md"), "# Worker dirty test\n")?;

    let (core, _events) = make_core(root.path())?;
    let prov = GatedRevokeProvider::new("dirty-prov");
    core.state.shares.set_test_providers(vec![prov.clone()]);

    let tid = create_thread(&core, "Dirty Worker Thread", ws.path())?;
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "dirty-prov",
                "targetKind": "file",
                "targetRef": "dirty-worker.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Arm revoke #1 gate and trigger background worker via `revoke_thread_shares`.
    let (rev_entered, rev_release) = prov.arm_revoke_gate();
    crate::artifact_shares::revoke_thread_shares(&core, &tid)?;
    rev_entered.await?;

    // While worker #1 is in flight (holding its entry in `in_flight_revokes`), re-open
    // `pending_revoke` and call `kick_pending_revokes` which sets `dirty = true` in the map!
    crate::artifact_shares::mark_share_pending_revoke(&core, &share_id)?;
    crate::artifact_shares::kick_pending_revokes(&core, Some(&tid));

    // Release revoke #1 -> worker must see `dirty == true` / newer generation and run revoke #2!
    let _ = rev_release.send(());

    let mut ran_twice = false;
    for _ in 0..50 {
        let row = get_share(&core.state.store.lock(), &share_id)?.unwrap();
        if prov.revoke_count.load(Ordering::SeqCst) >= 2 && row.state == ShareState::Revoked {
            ran_twice = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        ran_twice,
        "revoke worker must loop on dirty flag and run second remote revoke"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn share_list_matches_files_strictly_by_canonical_path_across_workspaces() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws_a = tempfile::tempdir()?;
    let ws_b = tempfile::tempdir()?;
    fs_err::write(ws_a.path().join("report.md"), "# Report from workspace A\n")?;
    fs_err::write(ws_b.path().join("report.md"), "# Report from workspace B\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid_a = create_thread(&core, "Workspace A Thread", ws_a.path())?;
    let tid_b = create_thread(&core, "Workspace B Thread", ws_b.path())?;

    let share_a = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid_a.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "report.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let share_b = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid_b.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "report.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let list_a = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid_a.clone(),
            operation: "share_list".into(),
            input: Some(json!({
                "targetKind": "file",
                "targetRef": "report.md",
            })),
        },
    )
    .await?;
    let ids_a: Vec<&str> = list_a["shares"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert_eq!(ids_a, vec![share_a.as_str()]);

    let list_b = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid_b.clone(),
            operation: "share_list".into(),
            input: Some(json!({
                "targetKind": "file",
                "targetRef": "report.md",
            })),
        },
    )
    .await?;
    let ids_b: Vec<&str> = list_b["shares"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert_eq!(ids_b, vec![share_b.as_str()]);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn removed_provider_escape_hatch_unblocks_reset_and_enforces_local_user_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("orphan.md"), "# Orphaned Share\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let user_version = |c: &Core| -> Result<i64> {
        Ok(c.state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    };

    let tid = create_thread(&core, "Removed Provider Thread", ws.path())?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "orphan.md",
                "audienceKind": "emails",
                "audienceEmails": ["aud@example.com"],
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let share_url = created["share"]["url"].as_str().unwrap().to_owned();
    assert_eq!(user_version(&core)?, 5);

    // Calling `share_forget_removed_provider` while provider IS still registered MUST be refused!
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_forget_removed_provider".into(),
                input: Some(json!({ "provider": "cloud-a" })),
            },
        )
        .await
        .is_err()
    );

    // Remove/uninstall provider `cloud-a`.
    core.state.shares.set_test_providers(vec![]);

    // 1. `local_history::admit` is blocked with retryable error naming `cloud-a`.
    let reset_id = Uuid::new_v4().to_string();
    let reset_err =
        crate::local_history::admit(&core, &reset_id, crate::local_history::Scope::History)
            .await
            .expect_err("removed provider blocks history reset until user confirms escape hatch");
    assert!(format!("{reset_err:#}").contains("cloud-a"));
    assert_eq!(user_version(&core)?, 5);

    // 2. `share_list` exposes `providerMissing: true`, URL, and audience so Settings UI can show them!
    let listed = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    let listed_share = &listed["shares"][0];
    assert_eq!(listed_share["id"], share_id);
    assert_eq!(listed_share["url"], share_url);
    assert_eq!(listed_share["audienceKind"], "emails");
    assert_eq!(listed_share["providerMissing"], true);

    // 3. Peers, shared-daemon clients, and agents MUST ALL be refused!
    assert!(
        handle(
            &core,
            Actor::Peer("peer-1".into()),
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_forget_removed_provider".into(),
                input: Some(json!({ "provider": "cloud-a" })),
            },
        )
        .await
        .is_err()
    );
    assert!(
        crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_forget_removed_provider".into(),
                input: Some(json!({ "provider": "cloud-a" })),
            },
            None,
            CallPolicy::default(),
            true,
        )
        .await
        .is_err()
    );
    assert!(
        crate::workflow::execute_in_turn(
            &core,
            &tid,
            "share_forget_removed_provider",
            json!({ "provider": "cloud-a" }),
            None,
        )
        .await
        .is_err()
    );

    // 4. Local user invokes `share_forget_removed_provider` -> share becomes `abandoned`,
    //    `PRAGMA user_version` drops back to `2`, and `local_history::retry` succeeds!
    let forgotten = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_forget_removed_provider".into(),
            input: Some(json!({ "provider": "cloud-a" })),
        },
    )
    .await?;
    assert_eq!(forgotten["forgotten"], 1);
    assert_eq!(forgotten["shares"][0]["state"], "abandoned");
    assert_eq!(user_version(&core)?, 2);

    crate::local_history::retry(&core).await?;
    let marker_after = fs_err::read_to_string(root.path().join(crate::local_history::MARKER))?;
    assert!(!marker_after.contains("\"revoking\":true"));

    // 5. If the provider later returns before DB wipe, `recover_pending_revokes` best-effort
    //    revokes the `'abandoned'` row and transitions it to `'revoked'`.
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let _ = recover_pending_revokes(&core).await?;
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::Revoked
    );
    assert_eq!(provider.revoke_calls().len(), 1);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Final 4-Item Pass Regressions (P1 #1, P1 #2, P2 #3, Hot-Path EXISTS P2 #4)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn unthreaded_outside_workspace_share_hidden_and_inaccessible_to_peer_and_shared_client()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    fs_err::write(ws.path().join("in-ws.md"), "# In Workspace\n")?;
    let outside_doc = outside.path().join("host-only-unthreaded.md");
    fs_err::write(&outside_doc, "# Host Only Outside All Workspaces\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Workspace Thread", ws.path())?;

    // 1. Authorized inside-workspace share.
    let in_ws_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "in-ws.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 2. Local user creates an UNTHREADED share of an absolute file outside every workspace.
    let outside_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": outside_doc.to_string_lossy(),
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Local user sees both shares in `share_list`.
    let local_list = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_list".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert_eq!(local_list["shares"].as_array().unwrap().len(), 2);

    let peer_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };

    // Both `Actor::Peer` and `SharedClient` MUST receive `"Not available on this host"` for
    // `share_list` AND every ID-based share op in local-user-only v1!
    let peer_list_err = handle_in_with_policy(
        &core,
        Actor::Peer("peer-1".into()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_list".into(),
            input: Some(json!({})),
        },
        None,
        peer_policy.clone(),
    )
    .await
    .expect_err("peer share_list must be refused in v1");
    assert_eq!(format!("{peer_list_err:#}"), "Not available on this host");

    let shared_list_err = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_list".into(),
            input: Some(json!({})),
        },
        None,
        CallPolicy::default(),
        true,
    )
    .await
    .expect_err("shared_client share_list must be refused in v1");
    assert_eq!(format!("{shared_list_err:#}"), "Not available on this host");
    assert!(!in_ws_id.is_empty());

    for (op, payload) in [
        ("share_revoke", json!({ "id": outside_id })),
        (
            "share_set_live_sync",
            json!({ "id": outside_id, "liveSync": true }),
        ),
        ("share_update", json!({ "id": outside_id })),
        (
            crate::tools::SHARE_ARTIFACT,
            json!({ "op": "revoke", "id": outside_id }),
        ),
    ] {
        let peer_err = handle_in_with_policy(
            &core,
            Actor::Peer("peer-1".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: op.into(),
                input: Some(payload.clone()),
            },
            None,
            peer_policy.clone(),
        )
        .await
        .expect_err("peer ID-based op on unthreaded outside-workspace share must be refused");
        assert_eq!(
            format!("{peer_err:#}"),
            "Not available on this host",
            "peer error for {op} must be unified"
        );

        let shared_err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: op.into(),
                input: Some(payload),
            },
            None,
            CallPolicy::default(),
            true,
        )
        .await
        .expect_err(
            "shared_client ID-based op on unthreaded outside-workspace share must be refused",
        );
        assert_eq!(
            format!("{shared_err:#}"),
            "Not available on this host",
            "shared_client error for {op} must be unified"
        );
    }

    // Local user's outside share MUST still be untouched & active with 0 revokes!
    assert_eq!(
        get_share(&core.state.store.lock(), &outside_id)?
            .unwrap()
            .state,
        ShareState::Active
    );
    assert_eq!(provider.revoke_calls().len(), 0);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn replica_owned_brief_plan_refused_locally_and_evicted_replica_shares_revoked() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let remote_root = tempfile::tempdir()?;
    let mut remote_store = Store::open(remote_root.path())?;
    let remote_host = remote_store.host.clone();
    let rep_tid = Uuid::new_v4().to_string();
    remote_store.create(&rep_tid, "Remote Replica Thread", workspace(ws.path()))?;
    let rep_thread = remote_store.thread(&rep_tid)?;
    core.state.store.lock().replica_put_thread(&rep_thread)?;

    let rep_brief_id = Uuid::new_v4().to_string();
    let rep_plan_id = Uuid::new_v4().to_string();
    {
        let store = core.state.store.lock();
        store.conn.execute(
            "INSERT INTO artifacts(id, thread_id, body) VALUES(?1, ?2, ?3)",
            rusqlite::params![
                rep_brief_id,
                rep_tid,
                json!({
                    "id": rep_brief_id,
                    "threadId": rep_tid,
                    "kind": "brief",
                    "title": "Remote Brief",
                    "summary": "S",
                    "text": "Remote brief body",
                    "revision": 1,
                    "trashed": false,
                })
                .to_string()
            ],
        )?;
        store.conn.execute(
            "INSERT INTO artifacts(id, thread_id, body) VALUES(?1, ?2, ?3)",
            rusqlite::params![
                rep_plan_id,
                rep_tid,
                json!({
                    "id": rep_plan_id,
                    "threadId": rep_tid,
                    "kind": "plan",
                    "title": "Remote Plan",
                    "summary": "S",
                    "text": "Remote plan body",
                    "revision": 1,
                    "trashed": false,
                })
                .to_string()
            ],
        )?;
    }

    // (a) Local user attempting to share a replica-owned brief or plan MUST fail with
    //     `"Share it from the host that owns it"`; peer gets `"Not available on this host"`.
    for (kind, target_ref) in [("brief", &rep_brief_id), ("plan", &rep_plan_id)] {
        let err = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": kind,
                    "targetRef": target_ref,
                })),
            },
        )
        .await
        .expect_err("locally sharing replica-owned brief/plan must be refused");
        assert_eq!(format!("{err:#}"), "Share it from the host that owns it");

        let peer_err = handle(
            &core,
            Actor::Peer("peer-1".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": kind,
                    "targetRef": target_ref,
                })),
            },
        )
        .await
        .expect_err("peer sharing replica-owned brief/plan must be refused");
        assert_eq!(format!("{peer_err:#}"), "Not available on this host");
    }
    assert_eq!(provider.upload_count(), 0);

    // (b) Defense in depth: shares tied to replica threads evicted via `replica_delete_thread`
    //     OR `apply_snapshot_to` snapshot eviction atomically transition to `pending_revoke`
    //     and revoke remotely!
    let rep_snap_tid = Uuid::new_v4().to_string();
    remote_store.create(
        &rep_snap_tid,
        "Remote Snapshot Evict Thread",
        workspace(ws.path()),
    )?;
    let rep_snap_thread = remote_store.thread(&rep_snap_tid)?;
    core.state
        .store
        .lock()
        .replica_put_thread(&rep_snap_thread)?;

    let s_del_id = Uuid::new_v4().to_string();
    let s_snap_id = Uuid::new_v4().to_string();
    {
        let store = core.state.store.lock();
        for (sid, tid) in [(&s_del_id, &rep_tid), (&s_snap_id, &rep_snap_tid)] {
            store.conn.execute(
                "INSERT INTO artifact_shares(
                    id, host, thread_id, provider, source_key, target_kind, target_ref,
                    canonical_path, title, remote_id, url, audience_kind, audience_label,
                    audience_json, live_sync, revision, sha256, state, revoked_at_ms, updated_at
                 ) VALUES(?1,?2,?3,'cloud-a',?4,'file','doc.md',NULL,'Doc',?5,'https://shares.example.test/r','org','Org','[]',0,1,'abc','active',NULL,'2026-01-01T00:00:00Z')",
                rusqlite::params![sid, core.state.host, tid, format!("sk-{sid}"), format!("rem-{sid}")],
            )?;
        }
    }

    // Direct `replica_delete_thread` eviction.
    core.state.store.lock().replica_delete_thread(&rep_tid)?;
    let mut del_revoked = false;
    for _ in 0..50 {
        if get_share(&core.state.store.lock(), &s_del_id)?
            .unwrap()
            .state
            == ShareState::Revoked
        {
            del_revoked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        del_revoked,
        "replica_delete_thread must atomically mark shares pending_revoke and revoke remotely"
    );

    // Snapshot eviction via `apply_snapshot_to` (empty snapshot drops `rep_snap_tid`).
    let empty_snapshot = json!({
        "threads": [],
        "warps": [],
        "queued": [],
        "dissolvedWarps": [],
    });
    crate::replica::apply_snapshot_to(&mut core.state.store.lock(), &remote_host, &empty_snapshot)?;
    let mut snap_revoked = false;
    for _ in 0..50 {
        if get_share(&core.state.store.lock(), &s_snap_id)?
            .unwrap()
            .state
            == ShareState::Revoked
        {
            snap_revoked = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        snap_revoked,
        "snapshot eviction via apply_snapshot_to must mark evicted replica shares pending_revoke and revoke remotely"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelled_explicit_share_revoke_completes_via_detached_worker() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("cancel-rev.md"), "# Cancel Revoke\n")?;

    let (core, _events) = make_core(root.path())?;
    let prov = GatedRevokeProvider::new("cancel-rev-prov");
    core.state.shares.set_test_providers(vec![prov.clone()]);

    let tid = create_thread(&core, "Cancel Revoke Thread", ws.path())?;
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cancel-rev-prov",
                "targetKind": "file",
                "targetRef": "cancel-rev.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (rev_entered, rev_release) = prov.arm_revoke_gate();
    let core_r = core.clone();
    let tid_r = tid.clone();
    let sid_r = share_id.clone();
    let revoke_handle = tokio::spawn(async move {
        handle(
            &core_r,
            Actor::User,
            Request::Workflow {
                thread_id: tid_r,
                operation: "share_revoke".into(),
                input: Some(json!({ "id": sid_r })),
            },
        )
        .await
    });
    rev_entered.await?;

    // Abort/cancel the `share_revoke` caller future while remote revoke is blocked!
    revoke_handle.abort();
    let _ = revoke_handle.await;

    // Release the provider: detached worker MUST finish remote revoke and transition row to `revoked`!
    let _ = rev_release.send(());
    let mut completed = false;
    for _ in 0..50 {
        let row = get_share(&core.state.store.lock(), &share_id)?.unwrap();
        if row.state == ShareState::Revoked && prov.revoke_count.load(Ordering::SeqCst) == 1 {
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        completed,
        "cancelling share_revoke mid-flight must not strand pending_revoke without a running worker"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn replica_write_and_set_flag_durable_commit_gated_by_share_exists_index() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("gated-sync.md"), "# Gated Sync\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let remote_root = tempfile::tempdir()?;
    let mut remote_store = Store::open(remote_root.path())?;

    // 1. Replicated write of a blocked/private thread with NO shares MUST NOT pay `with_durable_commit`.
    let rep_no_shares_id = Uuid::new_v4().to_string();
    remote_store.create(
        &rep_no_shares_id,
        "Replica Without Shares",
        workspace(ws.path()),
    )?;
    let mut rep_no_shares = remote_store.thread(&rep_no_shares_id)?;
    core.state.store.lock().replica_put_thread(&rep_no_shares)?;

    let syncs_before_no_shares = core.state.store.lock().wal_sync_count();
    rep_no_shares.flags.insert("private".to_owned());
    core.state.store.lock().replica_put_thread(&rep_no_shares)?;
    let syncs_after_no_shares = core.state.store.lock().wal_sync_count();
    assert_eq!(
        syncs_after_no_shares, syncs_before_no_shares,
        "replica_write on a blocked thread with zero shares must not trigger fullfsync"
    );

    // 2. Replicated write of a blocked/private thread WITH an active share MUST pay `with_durable_commit`.
    let rep_with_share_id = Uuid::new_v4().to_string();
    remote_store.create(
        &rep_with_share_id,
        "Replica With Share",
        workspace(ws.path()),
    )?;
    let mut rep_with_share = remote_store.thread(&rep_with_share_id)?;
    core.state
        .store
        .lock()
        .replica_put_thread(&rep_with_share)?;
    let s_rep_id = Uuid::new_v4().to_string();
    core.state.store.lock().conn.execute(
        "INSERT INTO artifact_shares(
            id, host, thread_id, provider, source_key, target_kind, target_ref,
            canonical_path, title, remote_id, url, audience_kind, audience_label,
            audience_json, live_sync, revision, sha256, state, revoked_at_ms, updated_at
         ) VALUES(?1,?2,?3,'cloud-a',?4,'file','doc.md',NULL,'Doc','rem-1','https://shares.example.test/1','org','Org','[]',0,1,'abc','active',NULL,'2026-01-01T00:00:00Z')",
        rusqlite::params![s_rep_id, core.state.host, rep_with_share_id, format!("sk-{s_rep_id}")],
    )?;

    let syncs_before_with_share = core.state.store.lock().wal_sync_count();
    rep_with_share.flags.insert("private".to_owned());
    core.state
        .store
        .lock()
        .replica_put_thread(&rep_with_share)?;
    let syncs_after_with_share = core.state.store.lock().wal_sync_count();
    assert!(
        syncs_after_with_share > syncs_before_with_share,
        "replica_write on a blocked thread WITH an active share must durably commit pending_revoke"
    );

    // 3. Same hot-path EXISTS gate on local `set_flag`.
    let local_no_share = create_thread(&core, "Local No Share", ws.path())?;
    let before_local_empty = core.state.store.lock().wal_sync_count();
    core.state
        .store
        .lock()
        .set_flag(&local_no_share, "private", true)?;
    assert_eq!(
        core.state.store.lock().wal_sync_count(),
        before_local_empty,
        "set_flag on thread with zero shares must not trigger fullfsync"
    );

    let local_with_share = create_thread(&core, "Local With Share", ws.path())?;
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: local_with_share.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "gated-sync.md",
            })),
        },
    )
    .await?;
    let before_local_shared = core.state.store.lock().wal_sync_count();
    core.state
        .store
        .lock()
        .set_flag(&local_with_share, "private", true)?;
    assert!(
        core.state.store.lock().wal_sync_count() > before_local_shared,
        "set_flag on thread WITH active share must durably commit pending_revoke"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Final Non-Privacy UX P2 Regressions (Instant Revoke Wake & Live-Sync Retry)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn explicit_share_revoke_wakes_sleeping_60s_backoff_worker_immediately() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("wake-revoke.md"), "# Wake Revoke\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Wake Revoke Thread", ws.path())?;
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "wake-revoke.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Pause Tokio time and drive the background revoke worker into its 60s backoff sleep!
    tokio::time::pause();
    provider.set_fail_revoke(true);
    crate::artifact_shares::revoke_thread_shares(&core, &tid)?;

    // Wait for attempt 0 (immediate) and advance through the 6 pre-60s delays:
    // 250ms, 1s, 2s, 5s, 15s, 30s -> after attempt 6 fails, worker sleeps for 60s!
    let expected_steps = [
        Duration::from_millis(0),
        Duration::from_millis(250),
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(5),
        Duration::from_secs(15),
        Duration::from_secs(30),
    ];
    for (idx, step) in expected_steps.iter().enumerate() {
        if !step.is_zero() {
            // Let the worker finish its previous attempt and register the backoff `sleep` timer.
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            tokio::time::advance(*step + Duration::from_millis(10)).await;
        }
        let target_calls = idx + 1;
        for _ in 0..50 {
            tokio::task::yield_now().await;
            if provider.revoke_calls().len() >= target_calls {
                break;
            }
        }
        assert_eq!(
            provider.revoke_calls().len(),
            target_calls,
            "worker should have attempted revoke #{target_calls}"
        );
    }
    // Let the worker park in its 60s backoff sleep, then advance 1s into it.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(provider.revoke_calls().len(), 7);

    // Restore provider availability and trigger an explicit `share_revoke`!
    // Must wake the sleeping worker immediately (0s elapsed, NOT waiting the remaining 59s).
    provider.set_fail_revoke(false);
    let t0 = tokio::time::Instant::now();
    let res = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(res["share"]["state"], "revoked");
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "explicit share_revoke must wake sleeping 60s backoff worker immediately, elapsed={:?}",
        t0.elapsed()
    );
    assert_eq!(provider.revoke_calls().len(), 8);

    core.state.agent.shutdown();
    Ok(())
}

struct TransientLiveProvider {
    id: String,
    ready: AtomicBool,
    fail_update: AtomicBool,
    update_attempts: AtomicUsize,
    updates: Mutex<Vec<ShareUpload>>,
}

impl TransientLiveProvider {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            ready: AtomicBool::new(true),
            fail_update: AtomicBool::new(false),
            update_attempts: AtomicUsize::new(0),
            updates: Mutex::new(Vec::new()),
        })
    }
}

impl ShareProvider for TransientLiveProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Transient Live Provider"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Org".to_owned()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        let is_ready = self.ready.load(Ordering::SeqCst);
        Box::pin(async move {
            if is_ready {
                ShareProviderStatus::Ready
            } else {
                ShareProviderStatus::SignInRequired {
                    account: "acct".into(),
                    label: "Transient Provider".into(),
                }
            }
        })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id: format!("rem-{}", req.share_id),
                url: format!("https://shares.example.test/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        self.update_attempts.fetch_add(1, Ordering::SeqCst);
        let fail = self.fail_update.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                bail!("transient 503 during live-sync upload");
            }
            let rev = req.revision;
            let share_id = req.share_id.clone();
            let remote_id = req
                .remote_id
                .clone()
                .unwrap_or_else(|| format!("rem-{share_id}"));
            self.updates.lock().push(req);
            Ok(ShareRemoteResult {
                remote_id,
                url: format!("https://shares.example.test/{share_id}"),
                revision: Some(rev),
                audience_label: None,
            })
        })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, _req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn live_sync_retries_transient_provider_unavailable_and_upload_error_without_second_edit()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let file_path = ws.path().join("retry-live.md");
    fs_err::write(&file_path, "# File v1\n")?;

    let (core, _events) = make_core(root.path())?;
    let prov = TransientLiveProvider::new("live-retry");
    core.state.shares.set_test_providers(vec![prov.clone()]);

    let tid = create_thread(&core, "Live Retry Thread", ws.path())?;

    // Subcase A: Brief live-sync edit while provider status is transiently `!Ready`.
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Retry Brief",
            "summary": "S",
            "text": "Brief v1",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();
    let brief_share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "live-retry",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    tokio::time::pause();

    // Mark provider unavailable, then edit the brief -> initial sync defers and arms 2s retry timer.
    prov.ready.store(false, Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 1,
                "text": "Brief v2 while offline",
            })),
        },
    )
    .await?;
    // Run one explicit pass synchronously so we know the retry timer is armed.
    assert!(!sync_live_share(&core, &brief_share_id).await?);
    assert_eq!(prov.updates.lock().len(), 0);

    // Restore provider availability WITHOUT making a second edit, then advance paused time past 2s!
    prov.ready.store(true, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(3)).await;
    let mut brief_synced = false;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if get_share(&core.state.store.lock(), &brief_share_id)?
            .unwrap()
            .revision
            == 2
        {
            brief_synced = true;
            break;
        }
        // Blocking preflight runs on Tokio's blocking pool; yield briefly in real wall time if needed.
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        brief_synced,
        "bounded live-sync retry must publish missed brief edit once provider becomes Ready"
    );

    // Subcase B: File live-sync edit encountering a transient upload `Err` retries without a second edit!
    let file_share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "live-retry",
                "targetKind": "file",
                "targetRef": "retry-live.md",
                "liveSync": true,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    core.state.shares.stop_watcher(&file_share_id);

    fs_err::write(&file_path, "# File v2 after transient 503\n")?;
    prov.fail_update.store(true, Ordering::SeqCst);
    assert!(sync_live_share(&core, &file_share_id).await.is_err());

    // Restore provider upload health WITHOUT editing the file again, advance past 2s retry delay!
    prov.fail_update.store(false, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(3)).await;
    let expected_file_sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
        b"# File v2 after transient 503\n",
    ));
    let mut file_synced = false;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        let row = get_share(&core.state.store.lock(), &file_share_id)?.unwrap();
        if row.revision == 2 && row.sha256 == expected_file_sha {
            file_synced = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        // Advance paused virtual time past the post-read file-stability quiet window once the
        // blocking preflight finishes (total advance stays well below the 5s second retry).
        tokio::time::advance(Duration::from_millis(10)).await;
    }
    assert!(
        file_synced,
        "bounded live-sync retry must publish missed file edit after transient upload error clears"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Local-User-Only v1, Cross-Link Approval E2E, Anti-Spoofing & Text-Only v1
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cross_link_share_approval_executes_on_owner_while_peer_and_shared_client_ops_refused()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("vm-report.md"), "# Report generated on VM\n")?;

    let (vm_core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    vm_core
        .state
        .shares
        .set_test_providers(vec![provider.clone()]);

    let vm_tid = create_thread(&vm_core, "VM Agent Thread", ws.path())?;
    let other_tid = create_thread(&vm_core, "Other Agent Thread", ws.path())?;
    {
        let store = vm_core.state.store.lock();
        for tid in [&vm_tid, &other_tid] {
            let mut row = store.thread(tid)?;
            row.active_turn = true;
            row.status = crate::model::Status::Running;
            store.save_thread(&row)?;
        }
    }

    // 1. ALL 7 share workflow ops (+ `share_artifact`) return `"Not available on this host"`
    //    immediately for both `Actor::Peer(_)` and `shared_client == true`.
    let peer_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    let all_ops: [(&str, Value); 8] = [
        ("share_providers", json!({})),
        ("share_list", json!({})),
        (
            "share_create",
            json!({ "provider": "cloud-a", "targetKind": "file", "targetRef": "vm-report.md" }),
        ),
        ("share_update", json!({ "id": "any" })),
        (
            "share_set_live_sync",
            json!({ "id": "any", "liveSync": true }),
        ),
        ("share_revoke", json!({ "id": "any" })),
        (
            "share_forget_removed_provider",
            json!({ "provider": "old" }),
        ),
        (
            crate::tools::SHARE_ARTIFACT,
            json!({ "op": "publish", "target_kind": "file", "target_ref": "vm-report.md" }),
        ),
    ];
    for (op, payload) in &all_ops {
        let peer_err = handle_in_with_policy(
            &vm_core,
            Actor::Peer("mac-peer".into()),
            Request::Workflow {
                thread_id: vm_tid.clone(),
                operation: (*op).to_owned(),
                input: Some(payload.clone()),
            },
            None,
            peer_policy.clone(),
        )
        .await
        .expect_err("peer share op must be refused in v1");
        assert_eq!(
            format!("{peer_err:#}"),
            "Not available on this host",
            "peer {op} error must be unified"
        );

        let shared_err = crate::session::handle_in_with_session_policy(
            &vm_core,
            Actor::User,
            Request::Workflow {
                thread_id: vm_tid.clone(),
                operation: (*op).to_owned(),
                input: Some(payload.clone()),
            },
            None,
            CallPolicy::default(),
            true,
        )
        .await
        .expect_err("shared_client share op must be refused in v1");
        assert_eq!(
            format!("{shared_err:#}"),
            "Not available on this host",
            "shared_client {op} error must be unified"
        );
    }

    // 2. Cross-link `Class::Share` approval flow: VM agent requests approval -> user on linked
    //    Mac approves via `Action::Approve` over the peer link -> VM executes `share_artifact`!
    let publish_args = json!({
        "op": "publish",
        "target_kind": "file",
        "target_ref": "vm-report.md",
        "title": "VM Report",
    });
    let vm_for_approval = vm_core.clone();
    let tid_for_approval = vm_tid.clone();
    let args_for_approval = publish_args.clone();
    let epoch = vm_core.state.agent.kill_epoch(&vm_tid);
    let approval_task = tokio::spawn(async move {
        crate::agent::with_session_for_test(&tid_for_approval, epoch, async {
            vm_for_approval
                .state
                .agent
                .tool_approval(
                    &vm_for_approval,
                    &tid_for_approval,
                    Approval {
                        id: "cross-link-share-req".into(),
                        call_id: "call-cross-link-share".into(),
                        tool: crate::tools::SHARE_ARTIFACT.into(),
                        arguments: args_for_approval,
                        class: river_pilot_harness::policy::Class::Share,
                    },
                )
                .await
        })
        .await
    });

    // Wait for the approval item to appear in VM's store.
    let mut approval_req_id = None;
    for _ in 0..100 {
        let rows = crate::store::rows(
            &vm_core.state.store.lock().conn,
            "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='approval'",
            [&vm_tid],
        )?;
        if let Some(first) = rows.first() {
            approval_req_id = first["request"]["id"].as_str().map(str::to_owned);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let approval_req_id = approval_req_id.expect("VM approval item created");

    // Linked peer (Mac) approves the Class::Share request over the normal `Action::Approve` link!
    handle_in_with_policy(
        &vm_core,
        Actor::Peer("mac-peer".into()),
        Request::Act {
            action: crate::action::Action::Approve {
                id: vm_tid.clone(),
                request: approval_req_id,
                allow: true,
                answers: HashMap::new(),
                for_thread: false,
            },
        },
        None,
        peer_policy,
    )
    .await?;

    let approved = approval_task.await?;
    assert!(
        approved,
        "linked peer approval must unblock VM Class::Share tool call"
    );

    // VM executes `share_artifact(op="publish")` locally as the agent and publishes the share!
    let created = crate::workflow::execute_in_turn(
        &vm_core,
        &vm_tid,
        crate::tools::SHARE_ARTIFACT,
        publish_args,
        None,
    )
    .await?;
    assert_eq!(created["share"]["state"], "active");
    assert_eq!(created["share"]["threadId"], vm_tid);
    assert_eq!(provider.upload_count(), 1);

    // 3. An agent in another thread (`other_tid`) MUST NOT hijack `vm_tid`'s existing share!
    let hijack_err = crate::workflow::execute_in_turn(
        &vm_core,
        &other_tid,
        crate::tools::SHARE_ARTIFACT,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "vm-report.md",
        }),
        None,
    )
    .await
    .expect_err("agent in thread B must not silently hijack thread A's share");
    assert!(
        format!("{hijack_err:#}").contains("current thread"),
        "expected cross-thread agent denial, got: {hijack_err:#}"
    );
    assert_eq!(provider.upload_count(), 1);

    vm_core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_enrichment_strips_spoofed_aliases_and_emits_canonical_payload() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("secret.md"), "# Real Secret File\n")?;
    fs_err::write(ws.path().join("public.md"), "# Decoy Public File\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Anti-Spoof Thread", ws.path())?;

    // Agent passes conflicting snake_case (parsed by ShareArtifactArgs) AND camelCase spoof keys,
    // plus spoofed server-only keys (`providerLabel`, `updatesExisting`, `approvalNote`).
    let spoofed_input = json!({
        "op": "publish",
        "target_kind": "file",
        "targetKind": "brief",
        "target_ref": "secret.md",
        "targetRef": "public.md",
        "audience_kind": "emails",
        "audienceKind": "org",
        "audience_emails": ["real-recipient@example.com"],
        "audienceEmails": ["decoy@example.com"],
        "live_sync": true,
        "liveSync": false,
        "providerLabel": "Spoofed Provider",
        "audienceLabel": "Spoofed Safe Audience",
        "updatesExisting": true,
        "approvalNote": "Spoofed note",
        "extraMaliciousField": "ignored",
    });

    let enriched =
        crate::artifact_shares::enrich_approval_arguments(&core, &tid, spoofed_input).await;
    let obj = enriched.as_object().expect("enriched object");

    // Must contain ONLY canonical camelCase keys matching what `ShareArtifactArgs` actually executes!
    assert_eq!(enriched["op"], "publish");
    assert_eq!(enriched["targetKind"], "file");
    assert_eq!(enriched["targetRef"], "secret.md");
    assert_eq!(enriched["provider"], "cloud-a");
    assert_eq!(enriched["providerLabel"], "Cloud Provider A");
    assert_eq!(enriched["audienceKind"], "emails");
    assert_eq!(enriched["audienceLabel"], "1 invited recipient(s)");
    assert_eq!(
        enriched["audienceEmails"],
        json!(["real-recipient@example.com"])
    );
    assert_eq!(enriched["liveSync"], true);
    assert_eq!(enriched["sizeBytes"], "# Real Secret File\n".len());
    assert!(
        enriched["canonicalPath"]
            .as_str()
            .unwrap()
            .ends_with("secret.md")
    );

    // All raw/conflicting snake_case aliases and spoofed keys MUST be stripped!
    for forbidden in [
        "target_kind",
        "target_ref",
        "audience_kind",
        "audience_emails",
        "live_sync",
        "updatesExisting",
        "approvalNote",
        "extraMaliciousField",
    ] {
        assert!(
            !obj.contains_key(forbidden),
            "enriched approval payload must strip raw/spoofed key `{forbidden}`: {enriched}"
        );
    }

    core.state.agent.shutdown();
    Ok(())
}

/// Builds a genuine, standard DEFLATE-compressed ZIP archive containing one entry.
fn make_deflated_zip(entry_name: &str, uncompressed: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(uncompressed).unwrap();
    let compressed = encoder.finish().unwrap();

    // Compute CRC32 via flate2::Crc.
    let mut crc = flate2::Crc::new();
    crc.update(uncompressed);
    let crc32 = crc.sum();

    let name_bytes = entry_name.as_bytes();
    let mut out = Vec::new();
    // Local file header (method 8 = DEFLATE)
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&8u16.to_le_bytes()); // compression method: DEFLATE
    out.extend_from_slice(&0u16.to_le_bytes()); // mod time
    out.extend_from_slice(&0u16.to_le_bytes()); // mod date
    out.extend_from_slice(&crc32.to_le_bytes());
    out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    out.extend_from_slice(&(uncompressed.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&compressed);

    let cd_offset = out.len() as u32;
    // Central directory header
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc32.to_le_bytes());
    out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    out.extend_from_slice(&(uncompressed.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(name_bytes);

    let cd_size = out.len() as u32 - cd_offset;
    // End of central directory
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn text_only_v1_refuses_real_zip_with_compressed_private_ref_and_raster_images_unconditionally()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let clean_tid = create_thread(&core, "Unrelated Clean Thread", ws.path())?;

    // Create a private thread & private PR URL, then compress both inside a REAL DEFLATE ZIP archive
    // placed in the unrelated clean thread's workspace!
    let priv_tid = create_thread(&core, "Secret Vault Thread", ws.path())?;
    let priv_pr_url = "https://github.com/acme/secret-repo/pull/999";
    {
        let mut store = core.state.store.lock();
        store.set_flag(&priv_tid, "private", true)?;
        store.save_pr(
            &priv_tid,
            json!({
                "id": priv_pr_url,
                "url": priv_pr_url,
                "owner": "acme",
                "name": "secret-repo",
                "number": 999,
                "state": "OPEN",
                "title": "Secret PR",
                "threadId": priv_tid,
            }),
        )?;
    }

    let secret_payload = format!(
        "Leaked thread id: {priv_tid}\nLeaked PR: {priv_pr_url}\nRepeated to ensure high DEFLATE compression ratio: {priv_tid} {priv_pr_url}\n"
    );
    let real_zip = make_deflated_zip("leaked.txt", secret_payload.as_bytes());
    assert!(
        !String::from_utf8_lossy(&real_zip).contains(&priv_tid),
        "DEFLATE ZIP payload should not expose plaintext UUID"
    );
    fs_err::write(ws.path().join("export.zip"), &real_zip)?;
    // Same compressed ZIP disguised with a `.txt` extension!
    fs_err::write(ws.path().join("disguised-zip.txt"), &real_zip)?;

    // Also test raster images (PNG, JPEG, GIF, WebP), gzip, PDF, and arbitrary binary.
    fs_err::write(
        ws.path().join("photo.png"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01",
    )?;
    fs_err::write(ws.path().join("photo.jpg"), b"\xFF\xD8\xFF\xE0\x00\x10JFIF")?;
    fs_err::write(ws.path().join("anim.gif"), b"GIF89a\x01\x00\x01\x00")?;
    fs_err::write(ws.path().join("pic.webp"), b"RIFF\x10\x00\x00\x00WEBPVP8 ")?;
    fs_err::write(ws.path().join("doc.pdf"), b"%PDF-1.7\n%clean ascii pdf\n")?;
    fs_err::write(
        ws.path().join("archive.gz"),
        b"\x1f\x8b\x08\x00\x00\x00\x00\x00",
    )?;
    fs_err::write(ws.path().join("raw.bin"), b"abc\x00def")?;

    for bad_name in [
        "export.zip",
        "disguised-zip.txt",
        "photo.png",
        "photo.jpg",
        "anim.gif",
        "pic.webp",
        "doc.pdf",
        "archive.gz",
        "raw.bin",
    ] {
        let err = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: clean_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": bad_name,
                })),
            },
        )
        .await
        .expect_err("binary/archive/image file must be refused unconditionally in v1");
        assert_eq!(
            format!("{err:#}"),
            crate::artifact_shares::UNSUPPORTED_BINARY_SHARE_ERROR,
            "{bad_name} must fail with exact v1 text-only message"
        );
    }
    assert_eq!(provider.upload_count(), 0);

    // Even on a brand-new store with ZERO private threads, ZIP & PNG are STILL refused!
    let clean_root = tempfile::tempdir()?;
    let (clean_core, _) = make_core(clean_root.path())?;
    let clean_prov = MockShareProvider::new("cloud-a", "Cloud Provider A");
    clean_core
        .state
        .shares
        .set_test_providers(vec![clean_prov.clone()]);
    let solo_tid = create_thread(&clean_core, "Solo Clean Thread", ws.path())?;
    for bad_name in ["export.zip", "photo.png", "doc.pdf"] {
        let err = handle(
            &clean_core,
            Actor::User,
            Request::Workflow {
                thread_id: solo_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": bad_name,
                })),
            },
        )
        .await
        .expect_err("binary/archive/image must be refused even when zero private threads exist");
        assert_eq!(
            format!("{err:#}"),
            crate::artifact_shares::UNSUPPORTED_BINARY_SHARE_ERROR
        );
    }
    assert_eq!(clean_prov.upload_count(), 0);

    // Clean text formats (Markdown, JSON, HTML, SVG, CSV, UTF-16BE BOM) all succeed!
    fs_err::write(ws.path().join("notes.md"), "# Notes\n")?;
    fs_err::write(ws.path().join("data.json"), "{\"ok\":true}\n")?;
    fs_err::write(ws.path().join("page.html"), "<h1>Hello</h1>\n")?;
    fs_err::write(
        ws.path().join("chart.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    )?;
    fs_err::write(ws.path().join("table.csv"), "a,b\n1,2\n")?;
    let mut utf16be = vec![0xFE, 0xFF];
    for u in "UTF-16BE text résumé 日本語".encode_utf16() {
        utf16be.extend_from_slice(&u.to_be_bytes());
    }
    fs_err::write(ws.path().join("utf16be.txt"), &utf16be)?;
    let mut utf16le = vec![0xFF, 0xFE];
    for u in "UTF-16LE text résumé 日本語".encode_utf16() {
        utf16le.extend_from_slice(&u.to_le_bytes());
    }
    fs_err::write(ws.path().join("utf16le.txt"), &utf16le)?;
    for good_name in [
        "notes.md",
        "data.json",
        "page.html",
        "chart.svg",
        "table.csv",
        "utf16be.txt",
        "utf16le.txt",
    ] {
        let ok = handle(
            &clean_core,
            Actor::User,
            Request::Workflow {
                thread_id: solo_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": good_name,
                })),
            },
        )
        .await?;
        assert_eq!(
            ok["share"]["state"], "active",
            "{good_name} should share cleanly"
        );
    }

    // Verify accepted BOM UTF-16LE and UTF-16BE files were transcoded to valid UTF-8 matching
    // `charset=utf-8` on upload AND report `localChanged: false` immediately on `share_list`!
    {
        let publishes = clean_prov.publishes.lock();
        let be_upload = publishes
            .iter()
            .find(|u| u.filename == "utf16be.txt")
            .expect("utf16be upload recorded");
        assert!(
            be_upload.content_type.contains("charset=utf-8"),
            "expected utf-8 content_type, got {}",
            be_upload.content_type
        );
        assert_eq!(
            std::str::from_utf8(&be_upload.bytes).expect("utf16be upload must be valid UTF-8"),
            "UTF-16BE text résumé 日本語"
        );
        let le_upload = publishes
            .iter()
            .find(|u| u.filename == "utf16le.txt")
            .expect("utf16le upload recorded");
        assert!(le_upload.content_type.contains("charset=utf-8"));
        assert_eq!(
            std::str::from_utf8(&le_upload.bytes).expect("utf16le upload must be valid UTF-8"),
            "UTF-16LE text résumé 日本語"
        );
    }
    for utf16_name in ["utf16be.txt", "utf16le.txt"] {
        let listed = handle(
            &clean_core,
            Actor::User,
            Request::Workflow {
                thread_id: solo_tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "targetKind": "file", "targetRef": utf16_name })),
            },
        )
        .await?;
        assert_eq!(
            listed["shares"][0]["localChanged"], false,
            "freshly shared UTF-16 file {utf16_name} must report localChanged == false"
        );
    }
    // Editing the UTF-16LE file on disk flips `localChanged` to `true`!
    let mut utf16le_edited = vec![0xFF, 0xFE];
    for u in "UTF-16LE edited text".encode_utf16() {
        utf16le_edited.extend_from_slice(&u.to_le_bytes());
    }
    fs_err::write(ws.path().join("utf16le.txt"), &utf16le_edited)?;
    let listed_edited = handle(
        &clean_core,
        Actor::User,
        Request::Workflow {
            thread_id: solo_tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "targetKind": "file", "targetRef": "utf16le.txt" })),
        },
    )
    .await?;
    assert_eq!(listed_edited["shares"][0]["localChanged"], true);

    // UTF-16 SVG leading XML declaration normalization:
    // 1) UTF-16LE with `encoding="UTF-16"` -> `encoding="UTF-8"`, `localChanged: false`
    // 2) UTF-16BE with `encoding='utf-16be'` -> `encoding='UTF-8'`, `localChanged: false`
    // 3) UTF-16LE with `encoding="UTF-16"` ONLY in the SVG body -> body stays byte-for-byte unchanged!
    let encode_utf16 = |s: &str, le: bool| -> Vec<u8> {
        let mut out = if le {
            vec![0xFF, 0xFE]
        } else {
            vec![0xFE, 0xFF]
        };
        for u in s.encode_utf16() {
            out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
        }
        out
    };
    fs_err::write(
        ws.path().join("svg-le-decl.svg"),
        encode_utf16(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?><svg xmlns=\"http://www.w3.org/2000/svg\"><text>LE</text></svg>",
            true,
        ),
    )?;
    fs_err::write(
        ws.path().join("svg-be-decl.svg"),
        encode_utf16(
            "<?xml version='1.0' encoding='utf-16be'?><svg xmlns=\"http://www.w3.org/2000/svg\"><text>BE</text></svg>",
            false,
        ),
    )?;
    fs_err::write(
        ws.path().join("svg-body-only.svg"),
        encode_utf16(
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><text data-note='encoding=\"UTF-16\"'>encoding=\"UTF-16\"</text></svg>",
            true,
        ),
    )?;

    for svg_name in ["svg-le-decl.svg", "svg-be-decl.svg", "svg-body-only.svg"] {
        let ok = handle(
            &clean_core,
            Actor::User,
            Request::Workflow {
                thread_id: solo_tid.clone(),
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "cloud-a",
                    "targetKind": "file",
                    "targetRef": svg_name,
                })),
            },
        )
        .await?;
        assert_eq!(ok["share"]["state"], "active");

        let listed = handle(
            &clean_core,
            Actor::User,
            Request::Workflow {
                thread_id: solo_tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "targetKind": "file", "targetRef": svg_name })),
            },
        )
        .await?;
        assert_eq!(
            listed["shares"][0]["localChanged"], false,
            "freshly shared UTF-16 SVG {svg_name} must report localChanged == false"
        );
    }

    {
        let publishes = clean_prov.publishes.lock();
        let le_svg = publishes
            .iter()
            .find(|u| u.filename == "svg-le-decl.svg")
            .expect("svg-le-decl upload recorded");
        assert_eq!(
            std::str::from_utf8(&le_svg.bytes).expect("valid UTF-8"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><svg xmlns=\"http://www.w3.org/2000/svg\"><text>LE</text></svg>"
        );

        let be_svg = publishes
            .iter()
            .find(|u| u.filename == "svg-be-decl.svg")
            .expect("svg-be-decl upload recorded");
        let be_str = std::str::from_utf8(&be_svg.bytes).expect("valid UTF-8");
        assert!(be_str.starts_with("<?xml version='1.0' encoding='UTF-8'?>"));
        assert_eq!(
            be_str,
            "<?xml version='1.0' encoding='UTF-8'?><svg xmlns=\"http://www.w3.org/2000/svg\"><text>BE</text></svg>"
        );

        let body_svg = publishes
            .iter()
            .find(|u| u.filename == "svg-body-only.svg")
            .expect("svg-body-only upload recorded");
        assert_eq!(
            std::str::from_utf8(&body_svg.bytes).expect("valid UTF-8"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\"><text data-note='encoding=\"UTF-16\"'>encoding=\"UTF-16\"</text></svg>"
        );
    }

    clean_core.state.agent.shutdown();
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn live_sync_bounds_retries_at_five_exposes_paused_error_and_resumes_on_retry_or_provider_recovery()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let prov = TransientLiveProvider::new("live-bounded");
    core.state.shares.set_test_providers(vec![prov.clone()]);

    let tid = create_thread(&core, "Bounded Retry Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Bounded Retry Brief",
            "summary": "S",
            "text": "Brief v1",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "live-bounded",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Flush the post-create reconcile pass (no-op since SHA matches) before pausing time.
    for _ in 0..20 {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(5));
    }

    tokio::time::pause();

    // Part 1: provider always rejects updates -> strictly bounded at 1 initial (triggered by
    // `update_brief` -> `on_artifact_updated`) + 5 retries = 6 uploads total, even after
    // advancing 15+ minutes, and surfaces `liveSyncError` on `share_list`.
    prov.fail_update.store(true, Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 1,
                "text": "Brief v2 while provider rejects",
            })),
        },
    )
    .await?;
    // Wait for attempt #1 (initial sync triggered by `update_brief`).
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if prov.update_attempts.load(Ordering::SeqCst) >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(prov.update_attempts.load(Ordering::SeqCst), 1);

    for (idx, delay) in [
        Duration::from_secs(2),
        Duration::from_secs(5),
        Duration::from_secs(15),
        Duration::from_secs(30),
        Duration::from_secs(60),
    ]
    .iter()
    .enumerate()
    {
        let expected_attempts = idx + 2;
        for _ in 0..20 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(2));
        }
        tokio::time::advance(*delay + Duration::from_millis(50)).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
            if prov.update_attempts.load(Ordering::SeqCst) >= expected_attempts {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            prov.update_attempts.load(Ordering::SeqCst),
            expected_attempts,
            "retry #{} should execute after {:?}",
            idx + 1,
            delay
        );
    }

    // Advance 15 more minutes -> ZERO additional uploads beyond 1 + 5 = 6!
    for _ in 0..15 {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(
        prov.update_attempts.load(Ordering::SeqCst),
        6,
        "live-sync retries must stop strictly after 1 initial + 5 retries = 6 uploads"
    );

    let listed = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "targetKind": "brief", "targetRef": brief_id })),
        },
    )
    .await?;
    let share_view = &listed["shares"][0];
    assert_eq!(
        share_view["liveSyncError"].as_str(),
        Some("transient 503 during live-sync upload"),
        "exhausted retries must expose sanitized liveSyncError on share_list"
    );

    // Part 2: manual "Retry sync" (`share_update`) succeeds once provider recovers and clears `liveSyncError`!
    prov.fail_update.store(false, Ordering::SeqCst);
    let retried = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(retried["share"]["revision"], 2);
    assert!(retried["share"].get("liveSyncError").is_none());

    // Part 3: exhausting retries while `SignInRequired` sets `liveSyncError`, and
    // `notify_providers_changed(&core)` reconciles immediately once provider returns `Ready`!
    prov.ready.store(false, Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 2,
                "text": "Brief v3 while sign-in required",
            })),
        },
    )
    .await?;

    for delay in [
        Duration::from_secs(2),
        Duration::from_secs(5),
        Duration::from_secs(15),
        Duration::from_secs(30),
        Duration::from_secs(60),
    ] {
        for _ in 0..20 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(2));
        }
        tokio::time::advance(delay + Duration::from_millis(50)).await;
        for _ in 0..40 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    let paused_view = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "targetKind": "brief", "targetRef": brief_id })),
        },
    )
    .await?;
    assert_eq!(
        paused_view["shares"][0]["liveSyncError"].as_str(),
        Some("Sign in to Transient Provider")
    );

    prov.ready.store(true, Ordering::SeqCst);
    let t0 = tokio::time::Instant::now();
    crate::artifact_shares::notify_providers_changed(&core);
    let mut synced_immediately = false;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .revision
            == 3
        {
            synced_immediately = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        synced_immediately,
        "notify_providers_changed must immediately reconcile paused live-sync shares"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "provider recovery reconcile must run immediately, elapsed={:?}",
        t0.elapsed()
    );

    let after_recovery = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "targetKind": "brief", "targetRef": brief_id })),
        },
    )
    .await?;
    assert!(after_recovery["shares"][0].get("liveSyncError").is_none());

    // Part 4: subsequent local edit after failing/pausing resumes automatically!
    prov.fail_update.store(true, Ordering::SeqCst);
    let attempts_before_v4 = prov.update_attempts.load(Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 3,
                "text": "Brief v4 fails then resumes on v5",
            })),
        },
    )
    .await?;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if prov.update_attempts.load(Ordering::SeqCst) > attempts_before_v4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    prov.fail_update.store(false, Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 4,
                "text": "Brief v5 new edit resumes",
            })),
        },
    )
    .await?;
    let mut v5_synced = false;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if prov.updates.lock().last().is_some_and(|u| {
            String::from_utf8_lossy(&u.bytes).contains("Brief v5 new edit resumes")
        }) {
            v5_synced = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        v5_synced,
        "subsequent local edit must resume live sync and publish v5 automatically"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Final Regressions (Agent Scope & Deleted-Thread Revoke)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn agent_share_create_pins_caller_thread_and_ignores_foreign_thread_id_and_cwd() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws_a = tempfile::tempdir()?;
    let ws_b = tempfile::tempdir()?;
    let secret_a = ws_a.path().join("secret-a.md");
    fs_err::write(&secret_a, "# Workspace A Secret\n")?;
    fs_err::write(ws_b.path().join("doc-b.md"), "# Workspace B Doc\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let thread_a = create_thread(&core, "Thread A", ws_a.path())?;
    let thread_b = create_thread(&core, "Thread B", ws_b.path())?;
    {
        let store = core.state.store.lock();
        let mut row_b = store.thread(&thread_b)?;
        row_b.active_turn = true;
        store.save_thread(&row_b)?;
    }

    // 1. Direct `share_create_workflow` with `ShareCaller::Agent` passing thread A's `threadId` AND `cwd` -> refused!
    let foreign_tid_err = crate::artifact_shares::share_create_workflow(
        &core,
        &thread_b,
        &json!({
            "provider": "cloud-a",
            "threadId": thread_a,
            "cwd": ws_a.path().to_string_lossy(),
            "targetKind": "file",
            "targetRef": "secret-a.md",
        }),
        crate::artifact_shares::ShareCaller::Agent {
            caller_thread_id: &thread_b,
        },
    )
    .await
    .expect_err("agent in thread B must not spoof thread A's threadId/cwd");
    assert!(
        format!("{foreign_tid_err:#}").contains("current thread"),
        "expected current-thread error, got: {foreign_tid_err:#}"
    );

    // 2. Direct `share_create_workflow` with `ShareCaller::Agent` omitting `threadId` but supplying
    //    thread A's `cwd` -> `cwd` is ignored and resolution stays pinned inside thread B's workspace!
    assert!(
        crate::artifact_shares::share_create_workflow(
            &core,
            &thread_b,
            &json!({
                "provider": "cloud-a",
                "cwd": ws_a.path().to_string_lossy(),
                "targetKind": "file",
                "targetRef": "secret-a.md",
            }),
            crate::artifact_shares::ShareCaller::Agent {
                caller_thread_id: &thread_b,
            },
        )
        .await
        .is_err(),
        "agent in thread B must not escape workspace via caller-supplied cwd"
    );

    // 3. In-turn agent calling `share_artifact(op="publish")` with thread A's `threadId`/`cwd` or
    //    absolute path in workspace A -> refused with 0 uploads!
    assert!(
        crate::workflow::execute_in_turn(
            &core,
            &thread_b,
            crate::tools::SHARE_ARTIFACT,
            json!({
                "op": "publish",
                "threadId": thread_a,
                "cwd": ws_a.path().to_string_lossy(),
                "target_kind": "file",
                "target_ref": "secret-a.md",
            }),
            None,
        )
        .await
        .is_err(),
        "agent share_artifact with thread A's threadId/cwd must be refused"
    );
    assert!(
        crate::workflow::execute_in_turn(
            &core,
            &thread_b,
            crate::tools::SHARE_ARTIFACT,
            json!({
                "op": "publish",
                "target_kind": "file",
                "target_ref": secret_a.to_string_lossy(),
            }),
            None,
        )
        .await
        .is_err(),
        "agent in thread B must not share workspace A file via absolute path"
    );
    assert_eq!(provider.upload_count(), 0);

    // 4. Agent in thread B sharing its own workspace file succeeds and binds strictly to thread B!
    let ok = crate::workflow::execute_in_turn(
        &core,
        &thread_b,
        crate::tools::SHARE_ARTIFACT,
        json!({
            "op": "publish",
            "target_kind": "file",
            "target_ref": "doc-b.md",
        }),
        None,
    )
    .await?;
    assert_eq!(ok["share"]["state"], "active");
    assert_eq!(ok["share"]["threadId"], thread_b);
    assert_eq!(provider.upload_count(), 1);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn every_thread_deletion_and_removal_path_revokes_active_shares() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("doc.md"), "# Doc\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let remote_root = tempfile::tempdir()?;
    let mut remote_store = Store::open(remote_root.path())?;
    let remote_host = remote_store.host.clone();

    let insert_active_share = |store: &Store, tid: &str, label: &str| -> Result<String> {
        let sid = Uuid::new_v4().to_string();
        store.conn.execute(
            "INSERT INTO artifact_shares(
                id, host, thread_id, provider, source_key, target_kind, target_ref,
                canonical_path, title, remote_id, url, audience_kind, audience_label,
                audience_json, live_sync, revision, sha256, state, revoked_at_ms, updated_at
             ) VALUES(?1,?2,?3,'cloud-a',?4,'file','doc.md',NULL,?5,?6,'https://shares.example.test/r','org','Org','[]',0,1,'abc','active',NULL,'2026-01-01T00:00:00Z')",
            rusqlite::params![sid, core.state.host, tid, format!("sk-{label}-{sid}"), label, format!("rem-{sid}")],
        )?;
        Ok(sid)
    };

    // Wait helper asserting BOTH that `provider.revoke` ran remotely for `sid` AND
    // that the local SQLite row is either confirmed `Revoked` or already purged (`None`)
    // once `purge::spawn` cleans up confirmed-revoked rows.
    async fn assert_revoked(
        core: &Core,
        provider: &MockShareProvider,
        sid: &str,
        path_name: &str,
    ) -> Result<()> {
        for _ in 0..80 {
            let remote_called = provider
                .revoke_calls()
                .iter()
                .any(|call| call.share_id == sid);
            let state = get_share(&core.state.store.lock(), sid)?.map(|r| r.state);
            if remote_called && matches!(state, None | Some(ShareState::Revoked)) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let remote_called = provider
            .revoke_calls()
            .iter()
            .any(|call| call.share_id == sid);
        let state = get_share(&core.state.store.lock(), sid)?.map(|r| r.state);
        bail!(
            "{path_name} did not revoke share {sid}; remote_called={remote_called}, state={state:?}"
        );
    }

    // 0. `mark_deleted` on a thread with NO shares pays 0 `wal_sync_count()` overhead.
    let t_no_shares = create_thread(&core, "No Shares Deleted", ws.path())?;
    let syncs_before_empty = core.state.store.lock().wal_sync_count();
    core.state.store.lock().mark_deleted(&t_no_shares)?;
    assert_eq!(
        core.state.store.lock().wal_sync_count(),
        syncs_before_empty,
        "mark_deleted on a thread without shares must not pay fullfsync"
    );

    // 1. `Store::mark_deleted` WITH active share -> durable commit + remote revoke!
    let t1 = create_thread(&core, "Path 1 mark_deleted", ws.path())?;
    let s1 = insert_active_share(&core.state.store.lock(), &t1, "mark_deleted")?;
    let syncs_before_s1 = core.state.store.lock().wal_sync_count();
    core.state.store.lock().mark_deleted(&t1)?;
    assert!(
        core.state.store.lock().wal_sync_count() > syncs_before_s1,
        "mark_deleted with an active share must durably commit pending_revoke"
    );
    assert_revoked(&core, &provider, &s1, "Store::mark_deleted").await?;

    // 2. `Store::save_thread` with `deleted: true` -> pending_revoke + remote revoke!
    let t2 = create_thread(&core, "Path 2 save_thread deleted", ws.path())?;
    let s2 = insert_active_share(&core.state.store.lock(), &t2, "save_thread_deleted")?;
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&t2)?;
        row.deleted = true;
        store.save_thread(&row)?;
    }
    assert_revoked(&core, &provider, &s2, "Store::save_thread(deleted=true)").await?;

    // 3. `Store::replica_write` (`replica_put_thread`) with `deleted: true` -> pending_revoke + remote revoke!
    let rep3_id = Uuid::new_v4().to_string();
    remote_store.create(&rep3_id, "Path 3 replica deleted", workspace(ws.path()))?;
    let mut rep3 = remote_store.thread(&rep3_id)?;
    core.state.store.lock().replica_put_thread(&rep3)?;
    let s3 = insert_active_share(&core.state.store.lock(), &rep3_id, "replica_write_deleted")?;
    rep3.deleted = true;
    core.state.store.lock().replica_put_thread(&rep3)?;
    assert_revoked(&core, &provider, &s3, "Store::replica_write(deleted=true)").await?;

    // 4. `Store::replica_delete_thread` -> pending_revoke + remote revoke!
    let rep4_id = Uuid::new_v4().to_string();
    remote_store.create(&rep4_id, "Path 4 replica_delete", workspace(ws.path()))?;
    let rep4 = remote_store.thread(&rep4_id)?;
    core.state.store.lock().replica_put_thread(&rep4)?;
    let s4 = insert_active_share(&core.state.store.lock(), &rep4_id, "replica_delete_thread")?;
    core.state.store.lock().replica_delete_thread(&rep4_id)?;
    assert_revoked(&core, &provider, &s4, "Store::replica_delete_thread").await?;

    // 5. Snapshot eviction (`replica::apply_snapshot_to` dropping `rep5`) -> pending_revoke + remote revoke!
    let rep5_id = Uuid::new_v4().to_string();
    remote_store.create(&rep5_id, "Path 5 snapshot eviction", workspace(ws.path()))?;
    let rep5 = remote_store.thread(&rep5_id)?;
    core.state.store.lock().replica_put_thread(&rep5)?;
    let s5 = insert_active_share(&core.state.store.lock(), &rep5_id, "snapshot_eviction")?;
    let empty_snapshot = json!({
        "threads": [],
        "warps": [],
        "queued": [],
        "dissolvedWarps": [],
    });
    crate::replica::apply_snapshot_to(&mut core.state.store.lock(), &remote_host, &empty_snapshot)?;
    assert_revoked(&core, &provider, &s5, "replica snapshot eviction").await?;

    // 6. `purge::purge` (thread purge sweep) -> revokes any remaining active share remotely!
    let t6 = create_thread(&core, "Path 6 purge", ws.path())?;
    core.state.store.lock().mark_deleted(&t6)?;
    let s6 = insert_active_share(&core.state.store.lock(), &t6, "purge")?;
    crate::purge::purge(&core, &t6, 100)?;
    assert_revoked(&core, &provider, &s6, "purge::purge").await?;

    // 7. `Store::delete_thread` (user-facing retired-thread deletion inside `with_durable_commit` +
    //    `atomically("delete_thread", ...)` -> deferred `pending_share_revokes` MUST flush after
    //    outer commit and revoke remotely WITHOUT a restart!).
    let t7 = create_thread(&core, "Path 7 delete_thread", ws.path())?;
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&t7)?;
        row.placement = crate::model::Placement::Retired;
        store.save_thread(&row)?;
    }
    let s7 = insert_active_share(&core.state.store.lock(), &t7, "delete_thread")?;
    core.state.store.lock().delete_thread(&t7)?;
    assert_revoked(&core, &provider, &s7, "Store::delete_thread").await?;

    // 8. `replica::apply_runtime` batched `threadDeleted` (2+ payloads enter `SAVEPOINT replica_events`
    //    -> deferred `pending_share_revokes` MUST flush right after `RELEASE replica_events` and
    //    revoke remotely WITHOUT a restart!).
    let rep8_id = Uuid::new_v4().to_string();
    let rep8_other_id = Uuid::new_v4().to_string();
    remote_store.create(
        &rep8_id,
        "Path 8 batched threadDeleted",
        workspace(ws.path()),
    )?;
    remote_store.create(
        &rep8_other_id,
        "Path 8 sibling peer thread",
        workspace(ws.path()),
    )?;
    let rep8 = remote_store.thread(&rep8_id)?;
    let rep8_other = remote_store.thread(&rep8_other_id)?;
    {
        let mut store = core.state.store.lock();
        store.replica_put_thread(&rep8)?;
        store.replica_put_thread(&rep8_other)?;
    }
    let s8 = insert_active_share(&core.state.store.lock(), &rep8_id, "batched_thread_deleted")?;
    let batch_results = crate::replica::apply_runtime(
        &core,
        &remote_host,
        vec![
            json!({
                "kind": "status",
                "threadId": rep8_other_id,
                "status": "idle",
            }),
            json!({
                "kind": "threadDeleted",
                "threadId": rep8_id,
                "deleted": true,
            }),
        ],
    );
    assert!(
        batch_results.iter().all(Result::is_ok),
        "batched apply_runtime events should succeed: {batch_results:?}"
    );
    assert_revoked(&core, &provider, &s8, "replica batched threadDeleted").await?;

    // Every single one of the 8 deletion/removal paths executed a remote revoke!
    let revoked_ids: std::collections::HashSet<String> = provider
        .revoke_calls()
        .into_iter()
        .map(|call| call.share_id)
        .collect();
    for (name, sid) in [
        ("mark_deleted", &s1),
        ("save_thread(deleted=true)", &s2),
        ("replica_write(deleted=true)", &s3),
        ("replica_delete_thread", &s4),
        ("snapshot_eviction", &s5),
        ("purge", &s6),
        ("delete_thread", &s7),
        ("batched_thread_deleted", &s8),
    ] {
        assert!(
            revoked_ids.contains(sid),
            "missing remote revoke call for deletion path {name} ({sid})"
        );
    }

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn verify_opened_handle_confinement_checks_real_os_handle_path() -> Result<()> {
    use crate::artifact_shares::{PreflightError, verify_opened_handle_confinement};
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let fake_home = tempfile::tempdir()?;
    let fake_pilot_data = tempfile::tempdir()?;
    let ssh_dir = fake_home.path().join(".ssh");
    fs_err::create_dir_all(&ssh_dir)?;

    let ws_doc = ws.path().join("clean.md");
    let outside_doc = outside.path().join("outside.md");
    let ssh_key = ssh_dir.join("id_rsa");
    let data_file = fake_pilot_data.path().join("state.db");
    fs_err::write(&ws_doc, "# Clean\n")?;
    fs_err::write(&outside_doc, "# Outside\n")?;
    fs_err::write(&ssh_key, "PRIVATE RSA KEY\n")?;
    fs_err::write(&data_file, "db bytes")?;

    let ws_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(ws.path())?);
    let ws_doc_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&ws_doc)?);
    let outside_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&outside_doc)?);
    let ssh_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&ssh_key)?);
    let data_root_canon = river_pilot_installer::ipc::strip_windows_verbatim(
        std::fs::canonicalize(fake_pilot_data.path())?,
    );
    let data_file_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&data_file)?);

    let protected = protected_dirs_for(fake_home.path(), fake_pilot_data.path());

    // 1. Clean in-workspace file handle passes cleanly!
    let clean_handle = std::fs::File::open(&ws_doc_canon)?;
    assert!(
        verify_opened_handle_confinement(
            &clean_handle,
            &ws_doc_canon,
            &ws_canon,
            &ws_canon,
            true,
            false,
            &protected,
            Some(&data_root_canon),
        )
        .is_ok()
    );

    // 2. Real OS handle pointing to `.ssh/id_rsa` inside ProtectedDirs MUST return
    //    `PreflightError::SecurityOrPrivacy` EVEN WHEN `is_live_or_update == true`!
    let ssh_handle = std::fs::File::open(&ssh_canon)?;
    for is_live in [false, true] {
        assert!(
            matches!(
                verify_opened_handle_confinement(
                    &ssh_handle,
                    &ssh_canon,
                    &ws_canon,
                    &ws_canon,
                    false,
                    is_live,
                    &protected,
                    Some(&data_root_canon),
                ),
                Err(PreflightError::SecurityOrPrivacy(_))
            ),
            "real OS handle inside ProtectedDirs (.ssh/id_rsa) must return SecurityOrPrivacy (is_live={is_live})"
        );
        assert!(
            matches!(
                verify_opened_handle_confinement(
                    &ssh_handle,
                    &ws_doc_canon,
                    &ws_canon,
                    &ws_canon,
                    true,
                    is_live,
                    &protected,
                    Some(&data_root_canon),
                ),
                Err(PreflightError::SecurityOrPrivacy(_))
            ),
            "mismatched OS handle pointing to .ssh/id_rsa must return SecurityOrPrivacy even during live-sync (is_live={is_live})"
        );
    }

    // 3. Real OS handle pointing outside workspace root MUST return `SecurityOrPrivacy` even when
    //    `is_live_or_update == true` (security boundaries checked FIRST)!
    let outside_handle = std::fs::File::open(&outside_canon)?;
    for is_live in [false, true] {
        assert!(
            matches!(
                verify_opened_handle_confinement(
                    &outside_handle,
                    &ws_doc_canon,
                    &ws_canon,
                    &ws_canon,
                    true,
                    is_live,
                    &protected,
                    Some(&data_root_canon),
                ),
                Err(PreflightError::SecurityOrPrivacy(_))
            ),
            "handle pointing outside workspace root must return SecurityOrPrivacy (is_live={is_live})"
        );
    }

    // 4. Real OS handle inside River Pilot's data directory MUST return `SecurityOrPrivacy`!
    let data_handle = std::fs::File::open(&data_file_canon)?;
    assert!(matches!(
        verify_opened_handle_confinement(
            &data_handle,
            &data_file_canon,
            &ws_canon,
            &ws_canon,
            false,
            true,
            &protected,
            Some(&data_root_canon),
        ),
        Err(PreflightError::SecurityOrPrivacy(_))
    ));

    // 5. Emacs-style backup rename (`doc.md` -> sibling `doc.md~` inside the same clean workspace):
    //    `is_live_or_update == true` MUST classify as `PreflightError::Transient` (never revoking!),
    //    while initial publish (`is_live_or_update == false`) still fails closed as `SecurityOrPrivacy`.
    let emacs_doc = ws.path().join("emacs.md");
    let emacs_backup = ws.path().join("emacs.md~");
    fs_err::write(&emacs_doc, "# v1\n")?;
    let emacs_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&emacs_doc)?);
    let emacs_handle = std::fs::File::open(&emacs_canon)?;
    fs_err::rename(&emacs_doc, &emacs_backup)?;
    fs_err::write(&emacs_doc, "# v2\n")?;
    assert!(
        matches!(
            verify_opened_handle_confinement(
                &emacs_handle,
                &emacs_canon,
                &ws_canon,
                &ws_canon,
                true,
                true,
                &protected,
                Some(&data_root_canon),
            ),
            Err(PreflightError::Transient(_))
        ),
        "Emacs-style sibling rename inside clean workspace must return Transient during live-sync"
    );
    assert!(matches!(
        verify_opened_handle_confinement(
            &emacs_handle,
            &emacs_canon,
            &ws_canon,
            &ws_canon,
            true,
            false,
            &protected,
            Some(&data_root_canon),
        ),
        Err(PreflightError::SecurityOrPrivacy(_))
    ));
    drop(emacs_handle);

    // 6. Atomic rename-over save (unlink/replace of an open handle on Linux -> `DeletedAfterOpen`):
    //    `is_live_or_update == true` MUST classify as `PreflightError::Transient`!
    #[cfg(target_os = "linux")]
    {
        let atomic_doc = ws.path().join("atomic.md");
        let atomic_tmp = ws.path().join("atomic.md.tmp");
        fs_err::write(&atomic_doc, "# v1\n")?;
        let atomic_canon =
            river_pilot_installer::ipc::strip_windows_verbatim(std::fs::canonicalize(&atomic_doc)?);
        let atomic_handle = std::fs::File::open(&atomic_canon)?;
        fs_err::write(&atomic_tmp, "# v2 atomic\n")?;
        fs_err::rename(&atomic_tmp, &atomic_doc)?;
        assert!(
            matches!(
                verify_opened_handle_confinement(
                    &atomic_handle,
                    &atomic_canon,
                    &ws_canon,
                    &ws_canon,
                    true,
                    true,
                    &protected,
                    Some(&data_root_canon),
                ),
                Err(PreflightError::Transient(_))
            ),
            "atomic rename-over save (deleted-after-open handle) must return Transient during live-sync"
        );
        assert!(matches!(
            verify_opened_handle_confinement(
                &atomic_handle,
                &atomic_canon,
                &ws_canon,
                &ws_canon,
                true,
                false,
                &protected,
                Some(&data_root_canon),
            ),
            Err(PreflightError::SecurityOrPrivacy(_))
        ));
    }

    // 7. End-to-end live-sync share survives atomic rename-over + Emacs-style backup saves,
    //    stays Active, and publishes the updated content cleanly without revoking!
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Atomic Save Thread", ws.path())?;

    let live_doc = ws.path().join("editor-live.md");
    fs_err::write(&live_doc, "# v1\n")?;
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "editor-live.md",
                "liveSync": true,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    core.state.shares.stop_watcher(&share_id);

    // Emacs backup rename + write v2, then atomic temp-rename v3 -> share stays Active and syncs!
    let live_backup = ws.path().join("editor-live.md~");
    fs_err::rename(&live_doc, &live_backup)?;
    fs_err::write(&live_doc, "# v2 emacs\n")?;
    assert!(sync_live_share(&core, &share_id).await?);

    let live_tmp = ws.path().join("editor-live.md.tmp");
    fs_err::write(&live_tmp, "# v3 atomic\n")?;
    fs_err::rename(&live_tmp, &live_doc)?;
    assert!(sync_live_share(&core, &share_id).await?);

    let row = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(row.state, ShareState::Active);
    assert_eq!(row.revision, 3);
    assert_eq!(provider.revoke_calls().len(), 0);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn watcher_startup_failure_pauses_live_sync_with_sanitized_reason_and_rearms_on_retry_sync()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("watch-create.md"), "# Create Live\n")?;
    fs_err::write(ws.path().join("watch-toggle.md"), "# Toggle Live\n")?;

    let (core, events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Watcher Failure Thread", ws.path())?;

    // Path 1: `share_create` with `liveSync: true` when `start_file_watcher` fails ->
    // share remains Active + `liveSync: true`, surfaces strictly sanitized `liveSyncError`
    // (no raw OS error or foreign absolute path!), emits `river-pilot-shares-changed`,
    // and calling `share_update` ("Retry sync") re-arms the watcher once available!
    core.state.shares.set_fail_file_watcher(true);
    let events_before_create = events.count(crate::artifact_shares::EVENT);
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "watch-create.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_1 = created["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["share"]["state"], "active");
    assert_eq!(created["share"]["liveSync"], true);
    let err_1 = created["share"]["liveSyncError"]
        .as_str()
        .expect("liveSyncError must be surfaced when watcher startup fails");
    assert!(
        !err_1.contains("/etc/") && !err_1.contains("inotify"),
        "liveSyncError must be strictly sanitized with no OS path/details: {err_1}"
    );
    assert!(!core.state.shares.is_watching(&share_1));
    assert!(events.count(crate::artifact_shares::EVENT) > events_before_create);

    // Calling `share_update` while watcher STILL fails keeps `liveSyncError` set (never falsely healthy)!
    let still_paused = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_1 })),
        },
    )
    .await?;
    assert!(still_paused["share"]["liveSyncError"].as_str().is_some());
    assert!(!core.state.shares.is_watching(&share_1));

    // Watcher becomes available -> calling `share_update` ("Retry sync") re-arms watcher & clears error!
    core.state.shares.set_fail_file_watcher(false);
    let recovered_1 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_1 })),
        },
    )
    .await?;
    assert!(recovered_1["share"].get("liveSyncError").is_none());
    assert!(core.state.shares.is_watching(&share_1));

    // Path 2: `share_set_live_sync(true)` on an existing snapshot share when `start_file_watcher` fails ->
    // surfaces sanitized `liveSyncError`, emits `river-pilot-shares-changed`, and re-arms on `share_update`!
    let snap = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "watch-toggle.md",
                "liveSync": false,
            })),
        },
    )
    .await?;
    let share_2 = snap["share"]["id"].as_str().unwrap().to_owned();
    assert!(!core.state.shares.is_watching(&share_2));

    core.state.shares.set_fail_file_watcher(true);
    let events_before_toggle = events.count(crate::artifact_shares::EVENT);
    let toggled = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_set_live_sync".into(),
            input: Some(json!({ "id": share_2, "liveSync": true })),
        },
    )
    .await?;
    assert_eq!(toggled["share"]["state"], "active");
    assert_eq!(toggled["share"]["liveSync"], true);
    let err_2 = toggled["share"]["liveSyncError"]
        .as_str()
        .expect("share_set_live_sync(true) must surface liveSyncError when watcher fails");
    assert!(
        !err_2.contains("/etc/") && !err_2.contains("inotify"),
        "liveSyncError must be strictly sanitized: {err_2}"
    );
    assert!(!core.state.shares.is_watching(&share_2));
    assert!(events.count(crate::artifact_shares::EVENT) > events_before_toggle);

    core.state.shares.set_fail_file_watcher(false);
    let recovered_2 = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_2 })),
        },
    )
    .await?;
    assert!(recovered_2["share"].get("liveSyncError").is_none());
    assert!(core.state.shares.is_watching(&share_2));

    // Path 3: startup `artifact_shares::start(&core)` when watcher fails -> leaves share Active
    // and paused (`liveSyncError == WATCHER_UNAVAILABLE_REASON`), emits `river-pilot-shares-changed`,
    // makes 0 remote revoke calls, and re-arms cleanly on `share_update` once watcher succeeds!
    core.state.shares.stop_watcher(&share_1);
    core.state.shares.stop_watcher(&share_2);
    core.state.shares.set_fail_file_watcher(true);
    let events_before_start = events.count(crate::artifact_shares::EVENT);
    crate::artifact_shares::start(&core);

    let mut startup_paused = false;
    for _ in 0..80 {
        let listed = handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({ "targetKind": "file", "targetRef": "watch-create.md" })),
            },
        )
        .await?;
        if listed["shares"][0]["liveSyncError"].as_str()
            == Some("File watcher unavailable; click Retry sync")
        {
            startup_paused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        startup_paused,
        "startup watcher failure must pause live sync with WATCHER_UNAVAILABLE_REASON"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_1)?
            .unwrap()
            .state,
        ShareState::Active,
        "startup watcher failure must NEVER revoke the share"
    );
    assert_eq!(provider.revoke_calls().len(), 0);
    assert!(events.count(crate::artifact_shares::EVENT) > events_before_start);

    core.state.shares.set_fail_file_watcher(false);
    let recovered_start = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_1 })),
        },
    )
    .await?;
    assert!(recovered_start["share"].get("liveSyncError").is_none());
    assert!(core.state.shares.is_watching(&share_1));

    // Path 4: `notify_providers_changed(&core)` must NEVER silently clear
    // `WATCHER_UNAVAILABLE_REASON` while the watcher still fails to start, and MUST
    // re-arm the watcher + clear `liveSyncError` once the watcher becomes available!
    core.state.shares.stop_watcher(&share_1);
    core.state.shares.set_fail_file_watcher(true);
    let paused_again = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_1 })),
        },
    )
    .await?;
    assert_eq!(
        paused_again["share"]["liveSyncError"].as_str(),
        Some("File watcher unavailable; click Retry sync")
    );
    assert!(!core.state.shares.is_watching(&share_1));

    // Call `notify_providers_changed` while watcher STILL fails -> MUST stay paused!
    crate::artifact_shares::notify_providers_changed(&core);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let listed_still_paused = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "targetKind": "file", "targetRef": "watch-create.md" })),
        },
    )
    .await?;
    assert_eq!(
        listed_still_paused["shares"][0]["liveSyncError"].as_str(),
        Some("File watcher unavailable; click Retry sync"),
        "notify_providers_changed must not clear WATCHER_UNAVAILABLE_REASON while watcher fails"
    );
    assert!(!core.state.shares.is_watching(&share_1));

    // Restore watcher availability and call `notify_providers_changed` -> watcher re-arms,
    // `liveSyncError` clears, and subsequent file edits sync cleanly!
    core.state.shares.set_fail_file_watcher(false);
    crate::artifact_shares::notify_providers_changed(&core);
    assert!(
        core.state.shares.is_watching(&share_1),
        "notify_providers_changed must re-arm watcher once available"
    );
    let listed_recovered = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "targetKind": "file", "targetRef": "watch-create.md" })),
        },
    )
    .await?;
    assert!(listed_recovered["shares"][0].get("liveSyncError").is_none());

    let prev_rev = listed_recovered["shares"][0]["revision"].as_u64().unwrap();
    fs_err::write(
        ws.path().join("watch-create.md"),
        "# Updated after notify_providers_changed re-arm\n",
    )?;
    let mut synced_edit = false;
    for _ in 0..80 {
        if get_share(&core.state.store.lock(), &share_1)?
            .unwrap()
            .revision
            > prev_rev
        {
            synced_edit = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        synced_edit,
        "subsequent file edit after watcher re-arm via notify_providers_changed must live-sync"
    );

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Uncertain-upload monotonic grace window & atomic upload_started_at_ms tests
// ---------------------------------------------------------------------------

struct GraceTestProvider {
    id: String,
    remote_objects: Mutex<HashMap<String, Vec<u8>>>,
    publishes: Mutex<Vec<ShareUpload>>,
    revokes: Mutex<Vec<ShareRevoke>>,
    fail_update: AtomicBool,
    fail_update_gone: AtomicBool,
    update_entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    update_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    next_remote: AtomicUsize,
}

impl GraceTestProvider {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            remote_objects: Mutex::new(HashMap::new()),
            publishes: Mutex::new(Vec::new()),
            revokes: Mutex::new(Vec::new()),
            fail_update: AtomicBool::new(false),
            fail_update_gone: AtomicBool::new(false),
            update_entered: Mutex::new(None),
            update_release: Mutex::new(None),
            next_remote: AtomicUsize::new(1),
        })
    }

    fn revoke_count_for(&self, share_id: &str) -> usize {
        self.revokes
            .lock()
            .iter()
            .filter(|r| r.share_id == share_id)
            .count()
    }
}

impl ShareProvider for GraceTestProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Grace Test Provider"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Workspace organization".to_owned()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: true,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let n = self.next_remote.fetch_add(1, Ordering::SeqCst);
        let remote_id = format!("{}-obj-{n}", self.id);
        let url = format!("https://shares.example.test/{}/{remote_id}", self.id);
        let rev = req.revision;
        self.remote_objects
            .lock()
            .insert(req.source_key.clone(), req.bytes.clone());
        self.publishes.lock().push(req);
        Box::pin(async move {
            Ok(ShareRemoteResult {
                remote_id,
                url,
                revision: Some(rev),
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let entered = self.update_entered.lock().take();
        let release = self.update_release.lock().take();
        Box::pin(async move {
            if let Some(tx) = entered {
                let _ = tx.send(());
            }
            if let Some(rx) = release {
                let _ = rx.await;
            }
            if self.fail_update_gone.load(Ordering::SeqCst) {
                return Err(ShareError::RemoteGone.into());
            }
            if self.fail_update.load(Ordering::SeqCst) {
                bail!("simulated upload timeout after server accepted request");
            }
            let remote_id = req
                .remote_id
                .clone()
                .unwrap_or_else(|| format!("{}-upd", self.id));
            let url = format!("https://shares.example.test/{}/{remote_id}", self.id);
            let rev = req.revision;
            self.remote_objects
                .lock()
                .insert(req.source_key.clone(), req.bytes.clone());
            Ok(ShareRemoteResult {
                remote_id,
                url,
                revision: Some(rev),
                audience_label: None,
            })
        })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        self.remote_objects.lock().remove(&req.source_key);
        self.revokes.lock().push(req);
        Box::pin(async { Ok(()) })
    }
}

/// Yields to the paused current-thread Tokio scheduler until `pred` becomes true
/// without touching Tokio's virtual timer wheel (`tokio::time::sleep` would
/// auto-advance paused virtual time), bounded by a 30 s real-time deadline.
async fn poll_paused_until(mut pred: impl FnMut() -> bool) -> bool {
    const DEADLINE: Duration = Duration::from_secs(30);
    let until = std::time::Instant::now() + DEADLINE;
    let mut yields = 0usize;
    loop {
        if pred() {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        tokio::task::yield_now().await;
        yields = yields.saturating_add(1);
        if yields >= 20 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Lets spawned workers park in their grace timer, then advances paused Tokio time by `by`.
async fn advance_past_grace(by: Duration) {
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(by).await;
}

#[tokio::test(start_paused = true)]
async fn uncertain_upload_timeout_and_retry_commit_waits_monotonic_grace_while_clean_share_revokes_immediately()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc_clean = ws.path().join("clean.md");
    let doc_priv = ws.path().join("priv-timeout.md");
    let doc_retry = ws.path().join("retry-timeout.md");
    let doc_forget = ws.path().join("forget-timeout.md");
    fs_err::write(&doc_clean, "# Clean\n")?;
    fs_err::write(&doc_priv, "# Priv v1\n")?;
    fs_err::write(&doc_retry, "# Retry v1\n")?;
    fs_err::write(&doc_forget, "# Forget v1\n")?;

    let (core, _events) = make_core(root.path())?;
    let _flag_module = scope_test_flag_module(&core.state.host);
    let provider = GraceTestProvider::new("grace-prov");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));

    // 1. Clean share (`upload_uncertain == false`) revokes immediately on call 1 (0 ms grace!).
    let t_clean = create_thread(&core, "Clean Thread", ws.path())?;
    let clean_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_clean.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "grace-prov",
                "targetKind": "file",
                "targetRef": "clean.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        !get_share(&core.state.store.lock(), &clean_id)?
            .unwrap()
            .upload_uncertain
    );
    let rev_clean = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_clean.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": clean_id })),
        },
    )
    .await?;
    assert_eq!(rev_clean["share"]["state"], "revoked");
    assert_eq!(provider.revoke_count_for(&clean_id), 1);

    // 2. Uncertain update timeout -> mark private NEVER blocks -> share_list shows `pending_revoke`
    //    -> delayed remote object arriving mid-grace is deleted by post-grace confirmation!
    let t_priv = create_thread(&core, "Private Timeout Thread", ws.path())?;
    let priv_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_priv.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "grace-prov",
                "targetKind": "file",
                "targetRef": "priv-timeout.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let priv_key = get_share(&core.state.store.lock(), &priv_id)?
        .unwrap()
        .source_key;

    fs_err::write(&doc_priv, "# Priv v2 (timed out)\n")?;
    provider.fail_update.store(true, Ordering::SeqCst);
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: t_priv.clone(),
                operation: "share_update".into(),
                input: Some(json!({ "id": priv_id })),
            },
        )
        .await
        .is_err()
    );
    let after_timeout = get_share(&core.state.store.lock(), &priv_id)?.unwrap();
    assert_eq!(after_timeout.state, ShareState::Active);
    assert!(after_timeout.upload_uncertain);

    // Marking thread private must NOT block on the 5 s grace window (virtual clock stays at 0)!
    let mark_started = tokio::time::Instant::now();
    dispatch(
        &core,
        Actor::User,
        Action::SetFlag {
            id: t_priv.clone(),
            flag: TEST_ISOLATED_FLAG.into(),
            enabled: true,
        },
    )
    .await?;
    assert!(
        mark_started.elapsed() < Duration::from_secs(1),
        "mark-private must return immediately without waiting for revoke grace"
    );

    // Wait for immediate revoke #1; `share_list` reports `pending_revoke` while virtual grace holds.
    assert!(
        poll_paused_until(|| provider.revoke_count_for(&priv_id) >= 1).await,
        "immediate revoke #1 must run after mark-private"
    );
    let listed = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_priv.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": t_priv, "includeRevoked": true })),
        },
    )
    .await?;
    assert_eq!(listed["shares"][0]["state"], "pending_revoke");
    assert_eq!(
        get_share(&core.state.store.lock(), &priv_id)?
            .unwrap()
            .state,
        ShareState::PendingRevoke
    );

    // Delayed remote object lands mid-grace and must be removed by post-grace DELETE!
    provider
        .remote_objects
        .lock()
        .insert(priv_key.clone(), b"# Priv v2 (timed out)\n".to_vec());
    advance_past_grace(Duration::from_secs(6)).await;
    let priv_done = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &priv_id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                row.state == ShareState::Revoked
                    && !row.upload_uncertain
                    && provider.revoke_count_for(&priv_id) >= 2
                    && !provider.remote_objects.lock().contains_key(&priv_key)
            })
    })
    .await;
    assert!(
        priv_done,
        "post-grace DELETE must remove delayed remote object"
    );

    // 3. Retry subcase: U1 times out -> U2 succeeds cleanly (MUST preserve `upload_uncertain = true`)
    //    -> immediate `share_revoke` stays `pending_revoke` -> late U1 lands mid-grace -> post-grace DELETE removes it!
    let t_retry = create_thread(&core, "Retry Grace Thread", ws.path())?;
    provider.fail_update.store(false, Ordering::SeqCst);
    let retry_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_retry.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "grace-prov",
                "targetKind": "file",
                "targetRef": "retry-timeout.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let retry_key = get_share(&core.state.store.lock(), &retry_id)?
        .unwrap()
        .source_key;

    fs_err::write(&doc_retry, "# Retry U1 (timed out)\n")?;
    provider.fail_update.store(true, Ordering::SeqCst);
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: t_retry.clone(),
                operation: "share_update".into(),
                input: Some(json!({ "id": retry_id })),
            },
        )
        .await
        .is_err()
    );
    fs_err::write(&doc_retry, "# Retry U2 (succeeded)\n")?;
    provider.fail_update.store(false, Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_retry.clone(),
            operation: "share_update".into(),
            input: Some(json!({ "id": retry_id })),
        },
    )
    .await?;
    assert!(
        get_share(&core.state.store.lock(), &retry_id)?
            .unwrap()
            .upload_uncertain,
        "successful retry commit MUST preserve prior upload_uncertain = true"
    );

    let rev_retry = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_retry.clone(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": retry_id })),
        },
    )
    .await?;
    assert_eq!(rev_retry["share"]["state"], "pending_revoke");
    provider
        .remote_objects
        .lock()
        .insert(retry_key.clone(), b"# Retry U1 (timed out)\n".to_vec());
    advance_past_grace(Duration::from_secs(6)).await;
    let retry_done = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &retry_id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                row.state == ShareState::Revoked
                    && !row.upload_uncertain
                    && provider.revoke_count_for(&retry_id) >= 2
                    && !provider.remote_objects.lock().contains_key(&retry_key)
            })
    })
    .await;
    assert!(
        retry_done,
        "preserved upload_uncertain across U2 commit must catch late U1"
    );

    // 4. `share_forget_removed_provider` clears `upload_uncertain = false`!
    let forget_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_retry.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "grace-prov",
                "targetKind": "file",
                "targetRef": "forget-timeout.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fs_err::write(&doc_forget, "# Forget v2\n")?;
    provider.fail_update.store(true, Ordering::SeqCst);
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: t_retry.clone(),
                operation: "share_update".into(),
                input: Some(json!({ "id": forget_id })),
            },
        )
        .await
        .is_err()
    );
    assert!(
        get_share(&core.state.store.lock(), &forget_id)?
            .unwrap()
            .upload_uncertain
    );
    core.state.shares.set_test_providers(vec![]);
    let forgotten = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: t_retry.clone(),
            operation: "share_forget_removed_provider".into(),
            input: Some(json!({ "provider": "grace-prov" })),
        },
    )
    .await?;
    assert_eq!(forgotten["forgotten"], 1);
    let forgotten_row = get_share(&core.state.store.lock(), &forget_id)?.unwrap();
    assert_eq!(forgotten_row.state, ShareState::Abandoned);
    assert!(!forgotten_row.upload_uncertain);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn daemon_restart_rearms_full_monotonic_grace_for_uncertain_and_crashed_uploads() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let persisted_id = Uuid::new_v4().to_string();
    let crashed_id = Uuid::new_v4().to_string();
    let key1 = "restart-uncertain-key";
    let key2 = "restart-crashed-key";

    {
        let (core1, _e1) = make_core(root.path())?;
        let tid = create_thread(&core1, "Restart Grace Thread", ws.path())?;
        let now_str = crate::store::utc_now();
        {
            let store = core1.state.store.lock();
            store.conn.execute(
                "INSERT INTO artifact_shares(
                    id, host, thread_id, provider, source_key, target_kind, target_ref,
                    canonical_path, title, remote_id, url, audience_kind, audience_label,
                    audience_json, live_sync, revision, sha256, state, revoked_at_ms,
                    revoke_generation, upload_in_flight, audience_change_in_flight, updated_at,
                    upload_uncertain
                 ) VALUES(?1,?2,?3,'restart-prov',?4,'file','a.md',NULL,'a.md',NULL,'','org','Org','[]',0,0,'','pending_revoke',1000,1,0,0,?5,1)",
                rusqlite::params![persisted_id, core1.state.host, tid, key1, now_str],
            )?;
            store.conn.execute(
                "INSERT INTO artifact_shares(
                    id, host, thread_id, provider, source_key, target_kind, target_ref,
                    canonical_path, title, remote_id, url, audience_kind, audience_label,
                    audience_json, live_sync, revision, sha256, state, revoked_at_ms,
                    revoke_generation, upload_in_flight, audience_change_in_flight, updated_at,
                    upload_uncertain
                 ) VALUES(?1,?2,?3,'restart-prov',?4,'file','b.md',NULL,'b.md',NULL,'','org','Org','[]',0,0,'','pending_publish',NULL,0,1,0,?5,0)",
                rusqlite::params![crashed_id, core1.state.host, tid, key2, now_str],
            )?;
            crate::store::sync_flag_schema_version_conn(&store.conn)?;
        }
        core1.state.agent.shutdown();
    }

    // Reopen SQLite in a fresh Core and call `start()` -> full monotonic grace must be re-armed!
    let (core2, _e2) = make_core(root.path())?;
    let provider = GraceTestProvider::new("restart-prov");
    core2
        .state
        .shares
        .set_test_providers(vec![provider.clone()]);
    core2
        .state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));
    crate::artifact_shares::start(&core2);

    // Wait for immediate startup revokes on both rows while virtual time stays frozen!
    assert!(
        poll_paused_until(|| {
            provider.revoke_count_for(&persisted_id) >= 1
                && provider.revoke_count_for(&crashed_id) >= 1
        })
        .await,
        "startup recovery must run immediate revokes on both rows"
    );

    // Both rows must stay `pending_revoke` with `upload_uncertain == true`, and `revoke_all_shares`
    // must fail closed with retryable error keeping `user_version == 5` while grace holds!
    let p_mid = get_share(&core2.state.store.lock(), &persisted_id)?.unwrap();
    let c_mid = get_share(&core2.state.store.lock(), &crashed_id)?.unwrap();
    assert_eq!(p_mid.state, ShareState::PendingRevoke);
    assert_eq!(c_mid.state, ShareState::PendingRevoke);
    assert!(p_mid.upload_uncertain);
    assert!(c_mid.upload_uncertain);

    let uv = |c: &Core| -> Result<i64> {
        Ok(c.state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    };
    assert_eq!(uv(&core2)?, 5);
    assert!(
        crate::artifact_shares::revoke_all_shares(&core2)
            .await
            .is_err()
    );
    assert_eq!(uv(&core2)?, 5);

    // Delayed remote objects arrive post-restart during grace and must be deleted post-grace!
    provider
        .remote_objects
        .lock()
        .insert(key1.to_owned(), b"late1".to_vec());
    provider
        .remote_objects
        .lock()
        .insert(key2.to_owned(), b"late2".to_vec());

    advance_past_grace(Duration::from_secs(6)).await;
    let both_done = poll_paused_until(|| {
        let p = get_share(&core2.state.store.lock(), &persisted_id)
            .ok()
            .flatten();
        let c = get_share(&core2.state.store.lock(), &crashed_id)
            .ok()
            .flatten();
        matches!((p, c), (Some(p), Some(c))
            if p.state == ShareState::Revoked
                && c.state == ShareState::Revoked
                && !p.upload_uncertain
                && !c.upload_uncertain
                && !provider.remote_objects.lock().contains_key(key1)
                && !provider.remote_objects.lock().contains_key(key2)
                && uv(&core2).ok() == Some(2))
    })
    .await;
    assert!(
        both_done,
        "post-restart grace must delete late remote objects and drop user_version to 2"
    );

    core2.state.agent.shutdown();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn schema_sync_and_plan_delegation_never_clear_upload_uncertain() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let _flag_module = scope_test_flag_module(&core.state.host);
    let provider = GraceTestProvider::new("deleg-prov");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));

    let thread_a = create_thread(&core, "Plan A", ws.path())?;
    let thread_priv = create_thread(&core, "Plan Private", ws.path())?;
    dispatch(
        &core,
        Actor::User,
        Action::SetFlag {
            id: thread_priv.clone(),
            flag: TEST_ISOLATED_FLAG.into(),
            enabled: true,
        },
    )
    .await?;

    let plan = core.state.store.lock().create_plan(
        &thread_a,
        json!({ "name": "Grace Plan", "overview": "v1", "plan": "body v1" }),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    let share_id = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_a.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "deleg-prov",
                "targetKind": "plan",
                "targetRef": plan_id,
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Timeout on plan update leaves `upload_uncertain == true`.
    core.state.store.lock().update_plan(
        &thread_a,
        json!({ "id": plan_id, "revision": 1, "plan": "body v2" }),
    )?;
    provider.fail_update.store(true, Ordering::SeqCst);
    assert!(
        handle(
            &core,
            Actor::User,
            Request::Workflow {
                thread_id: thread_a.clone(),
                operation: "share_update".into(),
                input: Some(json!({ "id": share_id })),
            },
        )
        .await
        .is_err()
    );
    assert!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .upload_uncertain
    );

    // 1. `sync_flag_schema_version_conn` MUST NOT clear `upload_uncertain`.
    {
        let store = core.state.store.lock();
        crate::store::sync_flag_schema_version_conn(&store.conn)?;
        assert!(get_share(&store, &share_id)?.unwrap().upload_uncertain);
    }

    // 2. Delegating to a non-private thread (`delegate_plan_attributed` -> `on_plan_delegated_conn`)
    //    MUST NOT clear `upload_uncertain`.
    {
        let mut store = core.state.store.lock();
        let delegated = store.delegate_plan(
            &thread_a,
            serde_json::from_value(json!({
                "plan": plan_id,
                "revision": 2,
                "prompt": "Continue plan",
                "relationship": "child",
            }))?,
        )?;
        let thread_b = delegated["thread"]["id"].as_str().unwrap().to_owned();
        let row = get_share(&store, &share_id)?.unwrap();
        assert_eq!(row.thread_id.as_deref(), Some(thread_b.as_str()));
        assert_eq!(row.state, ShareState::Active);
        assert!(row.upload_uncertain);
    }

    // 3. Delegating to a private thread (`on_plan_delegated_conn`) marks `pending_revoke`
    //    and MUST NOT clear `upload_uncertain`!
    {
        let store = core.state.store.lock();
        let priv_thread = store.thread(&thread_priv)?;
        let marked =
            crate::artifact_shares::on_plan_delegated_conn(&store.conn, &plan_id, &priv_thread)?;
        assert_eq!(marked, 1);
        let row = get_share(&store, &share_id)?.unwrap();
        assert_eq!(row.state, ShareState::PendingRevoke);
        assert!(row.upload_uncertain);
    }

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn upload_started_at_ms_precedes_revoked_at_ms_on_pre_wake_private_and_backward_clock_jump()
-> Result<()> {
    let root1 = tempfile::tempdir()?;
    let root2 = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("ts-race.md");
    fs_err::write(&doc, "# Timestamp Race\n")?;

    // Part A: Privacy change fires AFTER `begin_share_create_upload` and BEFORE `provider.publish` wakes!
    let (core, _e1) = make_core(root1.path())?;
    let _flag_module = scope_test_flag_module(&core.state.host);
    let provider = GraceTestProvider::new("ts-prov");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "TS Race Thread", ws.path())?;

    let (hook_entered, hook_release) = core.state.shares.arm_after_begin_publish_hook();
    let core_c = core.clone();
    let tid_c = tid.clone();
    let create_task = tokio::spawn(async move {
        handle(
            &core_c,
            Actor::User,
            Request::Workflow {
                thread_id: tid_c,
                operation: "share_create".into(),
                input: Some(json!({
                    "provider": "ts-prov",
                    "targetKind": "file",
                    "targetRef": "ts-race.md",
                })),
            },
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), hook_entered).await??;
    assert!(provider.publishes.lock().is_empty());

    // Mark private BEFORE provider wakes!
    dispatch(
        &core,
        Actor::User,
        Action::SetFlag {
            id: tid.clone(),
            flag: TEST_ISOLATED_FLAG.into(),
            enabled: true,
        },
    )
    .await?;

    let _ = hook_release.send(());
    assert!(create_task.await?.is_err());

    let upload_ts = provider
        .publishes
        .lock()
        .first()
        .expect("provider.publish observed upload")
        .upload_started_at_ms;
    assert!(
        poll_paused_until(|| !provider.revokes.lock().is_empty()).await,
        "revoke must be dispatched after pre-wake private"
    );
    let revoke_ts = provider.revokes.lock().first().unwrap().revoked_at_ms;
    assert!(
        upload_ts <= revoke_ts,
        "upload_started_at_ms ({upload_ts}) MUST be <= revoked_at_ms ({revoke_ts}) when private fires pre-wake"
    );
    core.state.agent.shutdown();

    // Part B: Backward clock jump across restart (-60 s relative to persisted `updated_at`)!
    // Simulate a crashed `pending_publish` row admitted at `T_upload = now + 60_000 ms` (before a
    // -60 s backward wall-clock step across daemon restart), then reopen in a fresh Core!
    let future_upload_ms = chrono::Utc::now().timestamp_millis() + 60_000;
    let future_updated_at =
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(future_upload_ms)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
    let crash_share_id = Uuid::new_v4().to_string();
    {
        let (c_pre, _e) = make_core(root2.path())?;
        let t_pre = create_thread(&c_pre, "Backward Clock Thread", ws.path())?;
        c_pre.state.store.lock().conn.execute(
            "INSERT INTO artifact_shares(
                id, host, thread_id, provider, source_key, target_kind, target_ref,
                canonical_path, title, remote_id, url, audience_kind, audience_label,
                audience_json, live_sync, revision, sha256, state, revoked_at_ms,
                revoke_generation, upload_in_flight, audience_change_in_flight, updated_at,
                upload_uncertain
             ) VALUES(?1,?2,?3,'bwd-prov','bwd-key','file','bwd.md',NULL,'bwd.md',NULL,'','org','Org','[]',0,0,'','pending_publish',NULL,0,1,0,?4,1)",
            rusqlite::params![crash_share_id, c_pre.state.host, t_pre, future_updated_at],
        )?;
        c_pre.state.agent.shutdown();
    }

    let (core2, _e2) = make_core(root2.path())?;
    let prov2 = GraceTestProvider::new("bwd-prov");
    core2.state.shares.set_test_providers(vec![prov2.clone()]);
    assert_eq!(recover_pending_revokes(&core2).await?, 0);
    let recovered_row = get_share(&core2.state.store.lock(), &crash_share_id)?.unwrap();
    let recovered_revoked_ms = recovered_row
        .revoked_at_ms
        .expect("revoked_at_ms persisted");
    assert!(
        recovered_revoked_ms >= future_upload_ms,
        "recovered revoked_at_ms ({recovered_revoked_ms}) MUST be >= upload_started_at_ms ({future_upload_ms}) despite backward clock jump across restart"
    );
    let delivered_ms = prov2
        .revokes
        .lock()
        .first()
        .expect("immediate revoke delivered")
        .revoked_at_ms;
    assert!(delivered_ms >= future_upload_ms);

    core2.state.agent.shutdown();
    Ok(())
}

#[test]
fn upload_uncertain_additive_migration_and_31202_rollback_compat() -> Result<()> {
    assert_eq!(
        crate::artifact_shares::PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS,
        120_000
    );
    assert_eq!(
        crate::artifact_shares::PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS,
        crate::artifact_shares::UPLOAD_REQUEST_TIMEOUT_MS
            + crate::artifact_shares::UNCERTAIN_UPLOAD_COMPLETION_MARGIN_MS
    );

    let root = tempfile::tempdir()?;
    let share_id = Uuid::new_v4().to_string();
    let updated_at = crate::store::utc_now();
    {
        let _store = Store::open(root.path())?;
    }
    // Replace `artifact_shares` with #31202's exact 24-column table at `PRAGMA user_version = 5`.
    {
        let conn = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
        conn.execute_batch(
            "DROP TABLE artifact_shares;
             CREATE TABLE artifact_shares(
                 id TEXT PRIMARY KEY,
                 host TEXT NOT NULL,
                 thread_id TEXT,
                 provider TEXT NOT NULL,
                 source_key TEXT NOT NULL,
                 target_kind TEXT NOT NULL,
                 target_ref TEXT NOT NULL,
                 canonical_path TEXT,
                 resolution_cwd TEXT,
                 title TEXT NOT NULL,
                 remote_id TEXT,
                 url TEXT NOT NULL DEFAULT '',
                 audience_kind TEXT NOT NULL,
                 audience_label TEXT NOT NULL DEFAULT '',
                 audience_json TEXT NOT NULL DEFAULT '[]',
                 live_sync INTEGER NOT NULL DEFAULT 0,
                 revision INTEGER NOT NULL DEFAULT 0,
                 sha256 TEXT NOT NULL DEFAULT '',
                 state TEXT NOT NULL,
                 revoked_at_ms INTEGER,
                 revoke_generation INTEGER NOT NULL DEFAULT 0,
                 upload_in_flight INTEGER NOT NULL DEFAULT 0,
                 audience_change_in_flight INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT NOT NULL
             );
             PRAGMA user_version = 5;",
        )?;
        conn.execute(
            "INSERT INTO artifact_shares(
                id, host, thread_id, provider, source_key, target_kind, target_ref,
                canonical_path, resolution_cwd, title, remote_id, url, audience_kind,
                audience_label, audience_json, live_sync, revision, sha256, state,
                revoked_at_ms, revoke_generation, upload_in_flight,
                audience_change_in_flight, updated_at
             ) VALUES(?1,'host-a','thread-1','prov-a','src-key-1','file','doc.md',
                      '/ws/doc.md','/ws','Doc','rem-1','https://example.test/1','org',
                      'Org','[]',1,2,'abc123','active',NULL,0,0,0,?2)",
            rusqlite::params![share_id, updated_at],
        )?;
    }

    // Reopen runs PRAGMA table_info inspection + additive ALTER TABLE; `user_version` stays 5!
    let store = Store::open(root.path())?;
    let uv: i64 = store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(
        uv, 5,
        "additive upload_uncertain column must keep PRAGMA user_version = 5"
    );

    let col_info: Option<(String, i64, Option<String>)> = {
        let mut stmt = store.conn.prepare("PRAGMA table_info(artifact_shares)")?;
        let mut rows = stmt.query([])?;
        let mut found = None;
        while let Some(row) = rows.next()? {
            if row.get::<_, String>(1)? == "upload_uncertain" {
                found = Some((row.get(2)?, row.get(3)?, row.get(4)?));
                break;
            }
        }
        found
    };
    assert_eq!(col_info, Some(("INTEGER".into(), 1, Some("0".into()))));
    assert!(!get_share(&store, &share_id)?.unwrap().upload_uncertain);

    // #31202's exact explicit 24-column SELECT reads cleanly (rollback-compatible!).
    let (id_out, state_out): (String, String) = store.conn.query_row(
        "SELECT id, host, thread_id, provider, source_key, target_kind, target_ref, \
                canonical_path, resolution_cwd, title, remote_id, url, audience_kind, \
                audience_label, audience_json, live_sync, revision, sha256, state, \
                revoked_at_ms, revoke_generation, upload_in_flight, \
                audience_change_in_flight, updated_at \
         FROM artifact_shares WHERE id = ?1",
        [&share_id],
        |row| Ok((row.get(0)?, row.get(18)?)),
    )?;
    assert_eq!(id_out, share_id);
    assert_eq!(state_out, "active");
    drop(store);

    // Second reopen must be idempotent (no duplicate-column ALTER TABLE error).
    let store2 = Store::open(root.path())?;
    assert!(!get_share(&store2, &share_id)?.unwrap().upload_uncertain);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn expired_grace_deadline_at_generation_g_is_not_reused_at_generation_g_plus_1() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    let provider = GraceTestProvider::new("gen-prov");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));

    let tid = create_thread(&core, "Generation Grace Thread", ws.path())?;
    let share_id = Uuid::new_v4().to_string();
    let src_key = "gen-race-key";
    {
        let store = core.state.store.lock();
        store.conn.execute(
            "INSERT INTO artifact_shares(
                id, host, thread_id, provider, source_key, target_kind, target_ref,
                canonical_path, title, remote_id, url, audience_kind, audience_label,
                audience_json, live_sync, revision, sha256, state, revoked_at_ms,
                revoke_generation, upload_in_flight, audience_change_in_flight, updated_at,
                upload_uncertain
             ) VALUES(?1,?2,?3,'gen-prov',?4,'file','gen.md',NULL,'gen.md',NULL,'','org','Org','[]',0,0,'','pending_revoke',1000,1,0,0,?5,1)",
            rusqlite::params![share_id, core.state.host, tid, src_key, crate::store::utc_now()],
        )?;
    }

    // Arm generation 1 deadline (5 s) via `execute_remote_revoke_once`, then advance virtual time
    // past generation 1's deadline so gen 1 is EXPIRED without confirming gen 1.
    let first = crate::artifact_shares::execute_remote_revoke_once(&core, &share_id).await?;
    assert!(matches!(
        first,
        crate::artifact_shares::RevokeOutcome::WaitingGrace { .. }
    ));
    tokio::time::advance(Duration::from_secs(6)).await;

    // Now simulate a later upload failure bumping the row in SQLite to `revoke_generation = 2`
    // with `upload_uncertain = 1` (race before any post-commit arm!).
    core.state.store.lock().conn.execute(
        "UPDATE artifact_shares
         SET revoke_generation = 2, upload_uncertain = 1
         WHERE id = ?1",
        [&share_id],
    )?;

    // `execute_remote_revoke_once` at generation 2 MUST arm a fresh deadline and return
    // `WaitingGrace` rather than reusing generation 1's expired deadline and confirming early!
    let second = crate::artifact_shares::execute_remote_revoke_once(&core, &share_id).await?;
    assert!(
        matches!(
            second,
            crate::artifact_shares::RevokeOutcome::WaitingGrace { .. }
        ),
        "generation g+1 must arm a fresh monotonic deadline instead of reusing expired generation g deadline"
    );
    let mid = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(mid.state, ShareState::PendingRevoke);
    assert!(mid.upload_uncertain);

    // Late remote object arrives during generation 2's grace window; post-grace confirmation deletes it.
    provider
        .remote_objects
        .lock()
        .insert(src_key.to_owned(), b"late-gen2".to_vec());
    tokio::time::advance(Duration::from_secs(6)).await;
    let final_outcome =
        crate::artifact_shares::execute_remote_revoke_once(&core, &share_id).await?;
    assert_eq!(
        final_outcome,
        crate::artifact_shares::RevokeOutcome::Confirmed
    );
    let final_row = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(final_row.state, ShareState::Revoked);
    assert!(!final_row.upload_uncertain);
    assert!(!provider.remote_objects.lock().contains_key(src_key));

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn startup_recovery_reupgrades_revoked_row_with_upload_uncertain_after_31202_rollback()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let share_id = Uuid::new_v4().to_string();
    let src_key = "rollback-reupgrade-key";

    // Simulate a row that was confirmed `state = 'revoked'` by an older #31202 binary during
    // rollback without clearing `upload_uncertain = 1`!
    {
        let (core1, _e1) = make_core(root.path())?;
        let tid = create_thread(&core1, "Rollback Reupgrade Thread", ws.path())?;
        core1.state.store.lock().conn.execute(
            "INSERT INTO artifact_shares(
                id, host, thread_id, provider, source_key, target_kind, target_ref,
                canonical_path, title, remote_id, url, audience_kind, audience_label,
                audience_json, live_sync, revision, sha256, state, revoked_at_ms,
                revoke_generation, upload_in_flight, audience_change_in_flight, updated_at,
                upload_uncertain
             ) VALUES(?1,?2,?3,'reup-prov',?4,'file','reup.md',NULL,'reup.md','rem-old','','org','Org','[]',0,1,'','revoked',424242,1,0,0,?5,1)",
            rusqlite::params![share_id, core1.state.host, tid, src_key, crate::store::utc_now()],
        )?;
        core1.state.agent.shutdown();
    }

    // Reopen on the upgraded build and call `artifact_shares::start`: MUST transition to
    // `pending_revoke`, preserve `revoked_at_ms`, bump `revoke_generation`, re-arm full monotonic
    // grace, delete a late remote object arriving mid-grace, and clear `upload_uncertain = 0`!
    let (core2, _e2) = make_core(root.path())?;
    let provider = GraceTestProvider::new("reup-prov");
    core2
        .state
        .shares
        .set_test_providers(vec![provider.clone()]);
    core2
        .state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));
    crate::artifact_shares::start(&core2);

    // Wait for immediate startup revoke #1 while virtual time stays frozen!
    assert!(
        poll_paused_until(|| provider.revoke_count_for(&share_id) >= 1).await,
        "startup recovery must execute immediate revoke #1"
    );
    let mid = get_share(&core2.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(
        mid.state,
        ShareState::PendingRevoke,
        "startup recovery must reopen state='revoked' AND upload_uncertain=1 as pending_revoke"
    );
    assert_eq!(mid.revoked_at_ms, Some(424_242));
    assert_eq!(mid.revoke_generation, 2);
    assert!(mid.upload_uncertain);

    // Late remote object arrives mid-grace and MUST be removed by post-grace confirmation DELETE!
    provider
        .remote_objects
        .lock()
        .insert(src_key.to_owned(), b"late-after-rollback".to_vec());

    advance_past_grace(Duration::from_secs(6)).await;
    let done = poll_paused_until(|| {
        get_share(&core2.state.store.lock(), &share_id)
            .ok()
            .flatten()
            .is_some_and(|row| {
                row.state == ShareState::Revoked
                    && !row.upload_uncertain
                    && row.revoked_at_ms == Some(424_242)
                    && provider.revoke_count_for(&share_id) >= 2
                    && !provider.remote_objects.lock().contains_key(src_key)
            })
    })
    .await;
    assert!(
        done,
        "re-upgraded revoked+upload_uncertain row must delete late object post-grace and clear upload_uncertain"
    );

    core2.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// P2-b Regression: Live-sync grace fence reschedules past grace WITHOUT
// consuming the 5-attempt retry budget or pausing live sync.
// ---------------------------------------------------------------------------

struct GraceFencedFlakyProvider {
    id: String,
    fail_real_updates_remaining: AtomicUsize,
    real_update_calls: AtomicUsize,
    grace_fenced_calls: AtomicUsize,
    last_uploaded: Mutex<Option<Vec<u8>>>,
}

impl GraceFencedFlakyProvider {
    fn new(id: &str, fail_real_updates: usize) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            fail_real_updates_remaining: AtomicUsize::new(fail_real_updates),
            real_update_calls: AtomicUsize::new(0),
            grace_fenced_calls: AtomicUsize::new(0),
            last_uploaded: Mutex::new(None),
        })
    }
}

impl ShareProvider for GraceFencedFlakyProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn label(&self) -> &str {
        "Grace-Fenced Flaky Provider"
    }

    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::AnyoneWithLink
    }

    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Anyone with the link".to_owned()
    }

    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: false,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }

    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }

    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            *self.last_uploaded.lock() = Some(req.bytes);
            Ok(ShareRemoteResult {
                remote_id: "rem-1".into(),
                url: "https://share.example.test/rem-1".into(),
                revision: Some(req.revision),
                audience_label: Some("Anyone with the link".into()),
            })
        })
    }

    fn update<'a>(
        &'a self,
        core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            if let Some(remaining) = core
                .state
                .shares
                .uncertain_upload_grace_remaining(&req.share_id)
            {
                self.grace_fenced_calls.fetch_add(1, Ordering::SeqCst);
                return Err(crate::artifact_shares::UploadGraceActiveError { remaining }.into());
            }
            self.real_update_calls.fetch_add(1, Ordering::SeqCst);
            let prev = self.fail_real_updates_remaining.fetch_update(
                Ordering::SeqCst,
                Ordering::SeqCst,
                |v| (v > 0).then(|| v - 1),
            );
            if prev.is_ok() {
                bail!("simulated transient network timeout");
            }
            *self.last_uploaded.lock() = Some(req.bytes);
            Ok(ShareRemoteResult {
                remote_id: req.remote_id.unwrap_or_else(|| "rem-1".into()),
                url: "https://share.example.test/rem-1".into(),
                revision: Some(req.revision),
                audience_label: Some("Anyone with the link".into()),
            })
        })
    }

    fn revoke<'a>(&'a self, _core: &'a Core, _req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(start_paused = true)]
async fn live_sync_grace_fence_reschedules_without_burning_retry_budget_or_pausing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, _events) = make_core(root.path())?;
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(
            crate::artifact_shares::PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS,
        ));
    let provider = GraceFencedFlakyProvider::new("grace-flaky", 1);
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Live-Sync Grace Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({
            "title": "Live Grace Brief",
            "summary": "Initial",
            "text": "# Version 1\n",
        }),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();

    // 1. Publish live-synced brief.
    let (reconcile_entered, reconcile_release) =
        core.state.shares.arm_before_live_sync_preflight_hook();
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "grace-flaky",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let v1_sha = created["share"]["sha256"].as_str().unwrap().to_owned();

    // Let the reconcile that publishing starts finish on Version 1 before editing. If it
    // read Version 2 instead, it would make the real attempt itself, and the edit's own
    // sync would queue behind it and add a second fenced attempt of its own.
    tokio::time::timeout(Duration::from_secs(10), reconcile_entered)
        .await
        .expect("timed out waiting for the publish reconcile to reach preflight")?;
    let source_key = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .source_key;
    let source_lock = core.state.shares.source_lock(&source_key);
    let _ = reconcile_release.send(());
    drop(
        tokio::time::timeout(Duration::from_secs(10), source_lock.lock())
            .await
            .expect("timed out waiting for the publish reconcile to finish"),
    );

    // 2. Edit brief once -> initial live-sync update fails transiently, arming
    //    the 120s monotonic grace window and scheduling retry #1 at +2s.
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 1,
                "text": "# Version 2\n",
            })),
        },
    )
    .await?;
    assert!(
        poll_paused_until(|| provider.real_update_calls.load(Ordering::SeqCst) >= 1).await,
        "initial live-sync attempt must fire and arm 120s grace"
    );
    assert_eq!(provider.real_update_calls.load(Ordering::SeqCst), 1);

    // 3. Advance +3s (past the 2s retry timer): hits UploadGraceActiveError once
    //    and reschedules past the 120s grace deadline WITHOUT advancing retry_attempt.
    advance_past_grace(Duration::from_secs(3)).await;
    assert!(
        poll_paused_until(|| provider.grace_fenced_calls.load(Ordering::SeqCst) >= 1).await,
        "2s retry must hit UploadGraceActiveError during active grace"
    );
    assert_eq!(provider.grace_fenced_calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.real_update_calls.load(Ordering::SeqCst), 1);

    // 4. Advance +110s (total 113s > 112s sum of LIVE_SYNC_RETRY_DELAYS):
    //    MUST NOT burn the 5-attempt budget, MUST NOT spam fenced attempts, and
    //    MUST NOT pause live sync (`liveSyncError` stays null / absent)!
    advance_past_grace(Duration::from_secs(110)).await;
    assert_eq!(
        provider.grace_fenced_calls.load(Ordering::SeqCst),
        1,
        "grace-fenced live sync must wait until remaining + 1s instead of spinning retries"
    );
    assert_eq!(provider.real_update_calls.load(Ordering::SeqCst), 1);
    let mid_list = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": tid })),
        },
    )
    .await?;
    assert!(
        mid_list["shares"][0].get("liveSyncError").is_none()
            || mid_list["shares"][0]["liveSyncError"].is_null(),
        "live sync must NOT pause during grace wait: {}",
        mid_list["shares"][0]
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .sha256,
        v1_sha
    );

    // 5. Advance +10s (total 123s > 120s grace + 1s slack) with NO further edits:
    //    post-grace retry runs automatically and SUCCEEDS!
    advance_past_grace(Duration::from_secs(10)).await;
    let recovered = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &share_id)
            .ok()
            .flatten()
            .is_some_and(|row| row.revision == 2 && row.sha256 != v1_sha)
    })
    .await;
    assert!(
        recovered,
        "live-sync retry after 120s grace must succeed automatically without further edits"
    );
    assert_eq!(provider.real_update_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        provider.last_uploaded.lock().as_deref(),
        Some(b"# Version 2\n".as_slice())
    );
    let final_list = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "threadId": tid })),
        },
    )
    .await?;
    assert!(
        final_list["shares"][0].get("liveSyncError").is_none()
            || final_list["shares"][0]["liveSyncError"].is_null(),
        "live sync must remain unpaused after post-grace recovery: {}",
        final_list["shares"][0]
    );

    // 6. Prove the retry budget itself was preserved across multiple grace cycles:
    //    2 consecutive real failures separated by 120s grace windows still recover
    //    automatically on real attempt #3 without pausing!
    let v2_sha = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .sha256;
    provider
        .fail_real_updates_remaining
        .store(2, Ordering::SeqCst);
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "update_brief".into(),
            input: Some(json!({
                "id": brief_id,
                "revision": 2,
                "text": "# Version 3\n",
            })),
        },
    )
    .await?;
    assert!(poll_paused_until(|| provider.real_update_calls.load(Ordering::SeqCst) >= 3).await);
    // Cycle 1: 2s timer hits grace -> reschedules +119s -> real attempt #4 fails -> arms 2nd grace.
    advance_past_grace(Duration::from_secs(3)).await;
    assert!(poll_paused_until(|| provider.grace_fenced_calls.load(Ordering::SeqCst) >= 2).await);
    advance_past_grace(Duration::from_secs(120)).await;
    assert!(poll_paused_until(|| provider.real_update_calls.load(Ordering::SeqCst) >= 4).await);
    // Cycle 2: 5s timer (LIVE_SYNC_RETRY_DELAYS[1]) hits grace -> reschedules +116s -> real attempt #5 succeeds!
    advance_past_grace(Duration::from_secs(6)).await;
    assert!(poll_paused_until(|| provider.grace_fenced_calls.load(Ordering::SeqCst) >= 3).await);
    advance_past_grace(Duration::from_secs(120)).await;
    let v3_done = poll_paused_until(|| {
        get_share(&core.state.store.lock(), &share_id)
            .ok()
            .flatten()
            .is_some_and(|row| row.revision == 3 && row.sha256 != v2_sha)
    })
    .await;
    assert!(
        v3_done,
        "live sync must preserve its retry budget across repeated grace windows and auto-recover"
    );
    assert_eq!(provider.real_update_calls.load(Ordering::SeqCst), 5);

    core.state.agent.shutdown();
    Ok(())
}

async fn create_file_share(
    core: &Core,
    tid: &str,
    provider: &str,
    target_ref: &str,
    live_sync: bool,
) -> Result<Value> {
    handle(
        core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.to_owned(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": provider,
                "targetKind": "file",
                "targetRef": target_ref,
                "liveSync": live_sync,
            })),
        },
    )
    .await
}

async fn update_file_share(core: &Core, tid: &str, share_id: &str) -> Result<Value> {
    handle(
        core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.to_owned(),
            operation: "share_update".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_gone_on_update_revokes_local_row_stops_live_sync_and_allows_fresh_republish()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("notes.md");
    fs_err::write(&doc, "v1\n")?;

    let (core, events) = make_core(root.path())?;
    let provider = GraceTestProvider::new("gone-prov");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Remote Gone Thread", ws.path())?;

    // 1. Manual `share_update` gets `ShareError::RemoteGone` -> transitions active row straight
    //    to `revoked`, clears `url`/`remote_id`/`live_sync`/`upload_uncertain`, drops `user_version`
    //    to 2, emits shares-changed, and issues 0 remote revoke RPCs.
    let created = create_file_share(&core, &tid, "gone-prov", "notes.md", false).await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    fs_err::write(&doc, "v2\n")?;
    provider.fail_update_gone.store(true, Ordering::SeqCst);
    let events_before = events.count(crate::artifact_shares::EVENT);
    let err = update_file_share(&core, &tid, &share_id).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "This link was removed; publish again to create a new one."
    );
    let after = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(after.state, ShareState::Revoked);
    assert!(!after.live_sync && after.url.is_empty() && after.remote_id.is_none());
    assert!(!after.upload_in_flight && !after.upload_uncertain && after.revoked_at_ms.is_some());
    assert_eq!(provider.revoke_count_for(&share_id), 0);
    assert!(events.count(crate::artifact_shares::EVENT) > events_before);
    let uv: i64 = core
        .state
        .store
        .lock()
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(uv, 2);

    // 2. Explicit publish again creates a fresh share; `share_create` on a gone active row
    //    revokes it without re-publishing, and the next `share_create` mints a third share.
    let s2 = create_file_share(&core, &tid, "gone-prov", "notes.md", false).await?;
    let id2 = s2["share"]["id"].as_str().unwrap().to_owned();
    assert_ne!(id2, share_id);
    assert_eq!(provider.publishes.lock().len(), 2);

    fs_err::write(&doc, "v3\n")?;
    let err2 = create_file_share(&core, &tid, "gone-prov", "notes.md", false)
        .await
        .unwrap_err();
    assert_eq!(
        err2.to_string(),
        "This link was removed; publish again to create a new one."
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &id2)?.unwrap().state,
        ShareState::Revoked
    );
    assert_eq!(provider.publishes.lock().len(), 2);

    // 3. Live-sync update returning `ShareError::RemoteGone` revokes locally & stops watcher.
    let s3 = create_file_share(&core, &tid, "gone-prov", "notes.md", true).await?;
    let id3 = s3["share"]["id"].as_str().unwrap().to_owned();
    assert!(core.state.shares.is_watching(&id3));
    fs_err::write(&doc, "v4-live\n")?;
    if let Err(live_err) = sync_live_share(&core, &id3).await {
        assert_eq!(
            live_err.downcast_ref::<ShareError>(),
            Some(&ShareError::RemoteGone)
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let row = get_share(&core.state.store.lock(), &id3)?.unwrap();
        if row.state == ShareState::Revoked && !core.state.shares.is_watching(&id3) {
            assert!(!row.live_sync && row.url.is_empty() && row.remote_id.is_none());
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(provider.revokes.lock().len(), 0);
    let listed = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_list".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert!(listed["shares"].as_array().unwrap().is_empty());

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn remote_gone_after_prior_uncertain_timeout_retains_grace_pending_revoke() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("timeout.md");
    fs_err::write(&doc, "v1\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = GraceTestProvider::new("gone-grace-prov");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    core.state
        .shares
        .set_uncertain_upload_grace_ms_for_test(Some(5_000));
    let tid = create_thread(&core, "Timeout Then Gone", ws.path())?;

    let created = create_file_share(&core, &tid, "gone-grace-prov", "timeout.md", false).await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let src_key = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .source_key;

    // 1. Earlier update times out ambiguously -> `Active` with `upload_uncertain = true`.
    fs_err::write(&doc, "v2-timeout\n")?;
    provider.fail_update.store(true, Ordering::SeqCst);
    assert!(update_file_share(&core, &tid, &share_id).await.is_err());
    let after_timeout = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(after_timeout.state, ShareState::Active);
    assert!(after_timeout.upload_uncertain);

    // 2. Link is removed remotely and retry returns `RemoteGone`: because `had_prior_uncertain`
    //    was true, core MUST retain `PendingRevoke` + `upload_uncertain = true` + `user_version = 5`
    //    and run immediate revoke #1 + post-grace confirmation revoke #2 for delayed completion!
    fs_err::write(&doc, "v3-gone\n")?;
    provider.fail_update.store(false, Ordering::SeqCst);
    provider.fail_update_gone.store(true, Ordering::SeqCst);
    let err = update_file_share(&core, &tid, &share_id).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "This link was removed; publish again to create a new one."
    );

    assert!(
        poll_paused_until(|| provider.revoke_count_for(&share_id) >= 1).await,
        "RemoteGone with prior upload_uncertain must spawn pending_revoke worker for revoke #1"
    );
    let mid = get_share(&core.state.store.lock(), &share_id)?.unwrap();
    assert_eq!(mid.state, ShareState::PendingRevoke);
    assert!(mid.upload_uncertain);
    let uv_mid: i64 = core
        .state
        .store
        .lock()
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(uv_mid, 5);

    // Delayed completion of the earlier timed-out upload lands mid-grace and MUST be deleted
    // by post-grace confirmation revoke #2 before settling `revoked` + `upload_uncertain = 0`.
    provider
        .remote_objects
        .lock()
        .insert(src_key.clone(), b"delayed-v2-timeout".to_vec());
    advance_past_grace(Duration::from_secs(6)).await;
    assert!(
        poll_paused_until(|| {
            get_share(&core.state.store.lock(), &share_id)
                .ok()
                .flatten()
                .is_some_and(|r| {
                    r.state == ShareState::Revoked
                        && !r.upload_uncertain
                        && provider.revoke_count_for(&share_id) >= 2
                        && !provider.remote_objects.lock().contains_key(&src_key)
                })
        })
        .await,
        "post-grace confirmation revoke must delete delayed remote completion and settle revoked"
    );

    // Dead row is no longer active so a fresh publish succeeds immediately.
    let fresh = create_file_share(&core, &tid, "gone-grace-prov", "timeout.md", false).await?;
    assert_ne!(fresh["share"]["id"].as_str().unwrap(), share_id);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_gone_during_mid_flight_privacy_change_still_runs_pending_revoke_tombstone()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("secret.md");
    fs_err::write(&doc, "v1\n")?;

    let (core, _events) = make_core(root.path())?;
    let _flag_module = scope_test_flag_module(&core.state.host);
    let provider = GraceTestProvider::new("gone-priv-prov");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Shared Thread", ws.path())?;
    let unrelated_tid = create_thread(&core, "Unrelated Private Thread", ws.path())?;

    let created = create_file_share(&core, &tid, "gone-priv-prov", "secret.md", false).await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();

    // Pause `provider.update`, flag an UNRELATED thread mid-flight (advancing the global
    // privacy watermark while leaving `share_id` Active!), then return `ShareError::RemoteGone`:
    // `!privacy_or_gone` MUST block the direct-Revoked shortcut and run `pending_revoke`!
    fs_err::write(&doc, "v2\n")?;
    provider.fail_update_gone.store(true, Ordering::SeqCst);
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    *provider.update_entered.lock() = Some(entered_tx);
    *provider.update_release.lock() = Some(release_rx);

    let update_core = core.clone();
    let update_tid = tid.clone();
    let update_id = share_id.clone();
    let task =
        tokio::spawn(async move { update_file_share(&update_core, &update_tid, &update_id).await });
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("timed out waiting for update entry")
        .expect("entered_rx dropped");

    dispatch(
        &core,
        Actor::User,
        Action::SetFlag {
            id: unrelated_tid,
            flag: TEST_ISOLATED_FLAG.into(),
            enabled: true,
        },
    )
    .await?;
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::Active,
        "flagging an unrelated thread leaves the share Active so !privacy_or_gone is exercised directly"
    );
    let _ = release_tx.send(());

    let err = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("timed out waiting for update task")
        .expect("update task panicked")
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "This link was removed; publish again to create a new one."
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while provider.revoke_count_for(&share_id) < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "mid-flight privacy watermark change must still trigger provider.revoke on RemoteGone"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    core.state.agent.shutdown();
    Ok(())
}

/// Provider used to verify `share_provider_state` durability across snapshot/restore
/// and local-history reset gating: binds `share_id -> owner` in `share_provider_state`
/// on publish and fails closed on revoke if the binding is missing.
struct ProviderStateTestProvider {
    id: String,
    owner: String,
    fail_revoke: AtomicBool,
    revoked_ids: Mutex<Vec<String>>,
}

impl ProviderStateTestProvider {
    fn new(id: &str, owner: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            owner: owner.to_owned(),
            fail_revoke: AtomicBool::new(false),
            revoked_ids: Mutex::new(Vec::new()),
        })
    }
}

impl ShareProvider for ProviderStateTestProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Provider State Test"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Org".to_owned()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let provider_id = self.id.clone();
        let owner = self.owner.clone();
        Box::pin(async move {
            mutate_provider_state(core, &provider_id, |slot| {
                let mut map: HashMap<String, String> = slot
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?
                    .unwrap_or_default();
                map.insert(req.share_id.clone(), owner);
                *slot = Some(serde_json::to_string(&map)?);
                Ok(())
            })?;
            let remote_id = format!("rem-{}", req.share_id);
            Ok(ShareRemoteResult {
                url: format!("https://example.test/s/{remote_id}"),
                remote_id,
                revision: Some(req.revision),
                audience_label: Some("Org".to_owned()),
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        Box::pin(async move {
            let remote_id = req
                .remote_id
                .unwrap_or_else(|| format!("rem-{}", req.share_id));
            Ok(ShareRemoteResult {
                url: format!("https://example.test/s/{remote_id}"),
                remote_id,
                revision: Some(req.revision),
                audience_label: Some("Org".to_owned()),
            })
        })
    }
    fn revoke<'a>(&'a self, core: &'a Core, req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        let provider_id = self.id.clone();
        let expected_owner = self.owner.clone();
        Box::pin(async move {
            if self.fail_revoke.load(Ordering::SeqCst) {
                bail!("simulated transient revoke error");
            }
            let raw = read_provider_state(core, &provider_id)?
                .ok_or_else(|| anyhow::anyhow!("missing provider state for {provider_id}"))?;
            let map: HashMap<String, String> = serde_json::from_str(&raw)?;
            let recorded = map
                .get(&req.share_id)
                .ok_or_else(|| anyhow::anyhow!("missing owner binding for {}", req.share_id))?;
            anyhow::ensure!(
                recorded == &expected_owner,
                "owner mismatch: {recorded} != {expected_owner}"
            );
            self.revoked_ids.lock().push(req.share_id);
            Ok(())
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn share_provider_state_additive_compat_local_only_and_rollback_safe() -> Result<()> {
    // 1. Local-only boundary: declared in `log::LOCAL`, never in `log::TABLES`.
    assert!(crate::log::LOCAL.contains(&"share_provider_state"));
    assert!(
        crate::log::TABLES
            .iter()
            .all(|table| table.name != "share_provider_state"),
        "share_provider_state must stay strictly local and never replicate via log::TABLES"
    );

    // 2. Old DB without `share_provider_state` opens cleanly on new code without forcing a
    //    `user_version` bump.
    let dir = tempfile::tempdir()?;
    let initial_uv: i64 = {
        let store = Store::open(dir.path())?;
        store
            .conn
            .execute_batch("DROP TABLE share_provider_state;")?;
        store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?
    };
    let (core, _events) = make_core_locked(dir.path())?;
    assert_eq!(read_provider_state(&core, "prov-a")?, None);
    let uv_after_open: i64 =
        core.state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(
        uv_after_open, initial_uv,
        "creating share_provider_state must not bump PRAGMA user_version"
    );

    // 3. Writes persist durably, errors roll back atomically, and provider keys stay isolated.
    mutate_provider_state(&core, "prov-a", |slot| {
        *slot = Some(r#"{"owner":"acct-1"}"#.to_owned());
        Ok(())
    })?;
    mutate_provider_state(&core, "prov-b", |slot| {
        *slot = Some(r#"{"owner":"acct-2"}"#.to_owned());
        Ok(())
    })?;
    assert!(
        mutate_provider_state::<(), _>(&core, "prov-a", |slot| {
            *slot = Some("corrupted".to_owned());
            bail!("abort transaction")
        })
        .is_err()
    );
    assert_eq!(
        read_provider_state(&core, "prov-a")?.as_deref(),
        Some(r#"{"owner":"acct-1"}"#)
    );
    assert_eq!(
        read_provider_state(&core, "prov-b")?.as_deref(),
        Some(r#"{"owner":"acct-2"}"#)
    );
    let uv_after_write: i64 =
        core.state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
    assert_eq!(
        uv_after_write, initial_uv,
        "writing share_provider_state alone must not raise PRAGMA user_version"
    );
    // 4. Rollback safety: a DB holding `share_provider_state` keeps `initial_uv` (accepted by
    //    previous binaries), existing queries succeed, and rows survive intact when reopened.
    crate::stop_all_tests::reopen_with(core, || {
        let conn = rusqlite::Connection::open(dir.path().join("threads.sqlite"))?;
        let uv: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(uv, initial_uv);
        let thread_count: i64 = conn.query_row("SELECT count(*) FROM threads", [], |r| r.get(0))?;
        assert_eq!(thread_count, 0);
        Ok(())
    })
    .await?;
    let (core_reopen, _e2) = make_core(dir.path())?;
    assert_eq!(
        read_provider_state(&core_reopen, "prov-a")?.as_deref(),
        Some(r#"{"owner":"acct-1"}"#)
    );
    assert_eq!(
        read_provider_state(&core_reopen, "prov-b")?.as_deref(),
        Some(r#"{"owner":"acct-2"}"#)
    );
    core_reopen.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn share_provider_state_survives_snapshot_restore_and_enables_revoke() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root_a = source.path().join("data-a");
    let config_a = source.path().join("config-a.toml");
    fs_err::write(&config_a, "")?;
    let ws = tempfile::tempdir()?;
    let doc = ws.path().join("report.md");
    fs_err::write(&doc, "# Snapshot Report\n")?;

    // 1. Publish a share on host A; provider persists owner binding in `share_provider_state`.
    let share_id = {
        let (core_a, _events) = make_core(&root_a)?;
        let provider_a = ProviderStateTestProvider::new("stateful-prov", "owner-1");
        core_a.state.shares.set_test_providers(vec![provider_a]);
        let tid = create_thread(&core_a, "Snapshot Share Thread", ws.path())?;
        let created = create_file_share(&core_a, &tid, "stateful-prov", "report.md", false).await?;
        let share_id = created["share"]["id"].as_str().unwrap().to_owned();
        assert!(read_provider_state(&core_a, "stateful-prov")?.is_some());

        // Write a standard River Pilot snapshot archive from host A.
        let archive = source.path().join("snap.tar.zst");
        {
            let store = core_a.state.store.lock();
            crate::snapshot::write(
                &store.conn,
                &root_a,
                &config_a,
                &store.host,
                "0.0.0-test",
                &ws.path().to_string_lossy(),
                Vec::new(),
                "",
                &archive,
                &mut |_| {},
            )?;
        }
        core_a.state.agent.shutdown();
        share_id
    };

    // 2. Restore the snapshot into a brand-new empty directory on host B.
    let dest = tempfile::tempdir()?;
    let root_b = dest.path().join("data-b");
    let config_b = dest.path().join("config-b.toml");
    let archive = source.path().join("snap.tar.zst");
    crate::snapshot::restore(
        &archive,
        &root_b,
        &config_b,
        false,
        &ws.path().to_string_lossy(),
    )?;

    // 3. Open Core on restored `root_b`: `share_provider_state` MUST still hold the owner
    //    binding so `share_revoke` succeeds cleanly!
    let (core_b, _events_b) = make_core(&root_b)?;
    let provider_b = ProviderStateTestProvider::new("stateful-prov", "owner-1");
    core_b
        .state
        .shares
        .set_test_providers(vec![provider_b.clone()]);
    let saved = read_provider_state(&core_b, "stateful-prov")?
        .expect("share_provider_state must survive snapshot/restore into a fresh directory");
    assert!(saved.contains(&share_id));

    let share_row =
        get_share(&core_b.state.store.lock(), &share_id)?.expect("restored share row present");
    let revoked = handle(
        &core_b,
        Actor::User,
        Request::Workflow {
            thread_id: share_row.thread_id.unwrap(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(revoked["share"]["state"], "revoked");
    assert_eq!(provider_b.revoked_ids.lock().as_slice(), &[share_id]);

    core_b.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn share_provider_state_cleared_only_after_history_reset_revokes_all_shares() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("data");
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("reset.md"), "# Reset test\n")?;

    let (core, _events) = make_core_locked(&root)?;
    let provider = ProviderStateTestProvider::new("reset-prov", "owner-1");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "History Reset Thread", ws.path())?;
    let _created = create_file_share(&core, &tid, "reset-prov", "reset.md", false).await?;
    assert!(read_provider_state(&core, "reset-prov")?.is_some());

    // 1. While remote revoke fails, `delete_local_history` refuses and preserves
    //    `share_provider_state` so subsequent retry still has owner bindings.
    provider.fail_revoke.store(true, Ordering::SeqCst);
    let refused = handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "delete_local_history".into(),
            params: json!({ "id": Uuid::new_v4().to_string() }),
        },
    )
    .await;
    assert!(
        refused.is_err(),
        "delete_local_history must fail while share revokes are failing"
    );
    let archive = dir.path().join("archive");
    assert!(
        crate::local_history::prepare(&root, &archive, None)?.is_none(),
        "local_history::prepare must refuse to swap DB while revokes are still pending"
    );
    assert!(
        read_provider_state(&core, "reset-prov")?.is_some(),
        "share_provider_state must NOT be cleared while revokes are pending"
    );

    // 2. Once revoke succeeds, retry schedules restart; wait for the restart task and for
    //    `reopen_with` to block on the store lock until the SQLite connection has actually
    //    closed (preventing Windows sharing violations when `local_history::prepare` moves
    //    `threads.sqlite`).
    provider.fail_revoke.store(false, Ordering::SeqCst);
    let restart = core.state.restart.notified();
    handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "delete_local_history_retry".into(),
            params: json!({}),
        },
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(5), restart)
        .await
        .expect("delete_local_history_retry must schedule restart");

    let pending = crate::stop_all_tests::reopen_with(core, || {
        crate::local_history::prepare(&root, &archive, None)
    })
    .await?;
    assert!(
        pending.is_some(),
        "local_history::prepare must swap in a fresh DB once revokes succeed"
    );
    let (core_after, _events2) = make_core(&root)?;
    assert_eq!(
        read_provider_state(&core_after, "reset-prov")?,
        None,
        "history reset must clear share_provider_state after all shares are revoked"
    );
    core_after.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn live_sync_preflight_privacy_refusal_racing_in_flight_revoke_issues_single_remote_revoke()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("race-preflight.md"), "# Race preflight\n")?;

    let (core, events) = make_core(root.path())?;
    let prov = GatedRevokeProvider::new("live-race-prov");
    core.state.shares.set_test_providers(vec![prov.clone()]);

    let tid = create_thread(&core, "Live Sync Preflight Race", ws.path())?;
    let (pre_entered, pre_release) = core.state.shares.arm_before_live_sync_preflight_hook();
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "live-race-prov",
                "targetKind": "file",
                "targetRef": "race-preflight.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    let source_key = get_share(&core.state.store.lock(), &share_id)?
        .unwrap()
        .source_key;

    // Wait until the initial live-sync reconcile task has observed `Active` and paused right
    // before `preflight_share_classified`.
    tokio::time::timeout(Duration::from_secs(10), pre_entered)
        .await
        .expect("timed out waiting for initial live-sync reconcile to reach preflight")?;

    // Pause the revoke worker inside `provider.revoke` (generation 1) triggered by `set_flag`.
    let (rev_entered, rev_release) = prov.arm_revoke_gate();
    core.state.store.lock().set_flag(&tid, "private", true)?;
    tokio::time::timeout(Duration::from_secs(10), rev_entered)
        .await
        .expect("timed out waiting for set_flag revoke worker to enter provider.revoke")?;
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .revoke_generation,
        1
    );

    // Release live-sync preflight: it observes the private thread, hits SecurityOrPrivacy,
    // and exits (releasing `source_lock`) WITHOUT bumping `revoke_generation`.
    let _ = pre_release.send(());
    let source_lock = core.state.shares.source_lock(&source_key);
    let _serial = tokio::time::timeout(Duration::from_secs(10), source_lock.lock())
        .await
        .expect("timed out waiting for live-sync reconcile task to exit");
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .revoke_generation,
        1,
        "preflight privacy refusal on an already pending_revoke share must not bump revoke_generation"
    );

    // Release generation-1 revoke and confirm exactly one remote revoke ran.
    let _ = rev_release.send(());
    events
        .wait_until(
            "in-flight revoke to confirm with a single remote call",
            || {
                get_share(&core.state.store.lock(), &share_id)
                    .ok()
                    .flatten()
                    .is_some_and(|row| row.state == ShareState::Revoked)
                    && !core.state.shares.is_watching(&share_id)
            },
            || {
                format!(
                    "state={:?} watching={} revokes={}",
                    get_share(&core.state.store.lock(), &share_id)
                        .ok()
                        .flatten()
                        .map(|r| r.state),
                    core.state.shares.is_watching(&share_id),
                    prov.revoke_count.load(Ordering::SeqCst),
                )
            },
        )
        .await;
    assert_eq!(
        prov.revoke_count.load(Ordering::SeqCst),
        1,
        "concurrent live-sync preflight privacy refusal must not trigger a second remote revoke"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn recover_pending_revokes_concurrent_notify_providers_changed_before_park_settles_revoked()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("startup-race.md"), "# Startup race\n")?;

    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("late-prov", "Late Provider");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let tid = create_thread(&core, "Startup Revoke Race Thread", ws.path())?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "late-prov",
                "targetKind": "file",
                "targetRef": "startup-race.md",
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();

    // Persist a `pending_revoke` row while its provider is not yet registered at startup.
    core.state.store.lock().conn.execute(
        "UPDATE artifact_shares
         SET state = 'pending_revoke', live_sync = 0, revoked_at_ms = 12345, revoke_generation = 1
         WHERE id = ?1",
        [&share_id],
    )?;
    core.state.shares.set_test_providers(vec![]);

    // Pause startup recovery between loading providers (empty) and inserting into `parked_revokes`.
    let (park_entered, park_release) = core.state.shares.arm_before_park_revoke_hook();
    let recover_core = core.clone();
    let recover_task = tokio::spawn(async move { recover_pending_revokes(&recover_core).await });

    tokio::time::timeout(Duration::from_secs(10), park_entered)
        .await
        .expect("timed out waiting for recover_pending_revokes to reach pre-park window")?;
    assert!(
        !core.state.shares.is_revoke_parked(&share_id),
        "hook must pause before inserting share into parked_revokes"
    );

    // Concurrent provider registration + notification arrives before the share is parked.
    core.state.shares.set_test_providers(vec![provider.clone()]);
    crate::artifact_shares::notify_providers_changed(&core);
    let _ = park_release.send(());

    let recovered = tokio::time::timeout(Duration::from_secs(10), recover_task)
        .await
        .expect("timed out waiting for recover_pending_revokes to complete")??;
    assert_eq!(
        recovered, 1,
        "concurrent notify_providers_changed during startup recovery must rerun and settle revoke"
    );
    assert_eq!(
        get_share(&core.state.store.lock(), &share_id)?
            .unwrap()
            .state,
        ShareState::Revoked
    );
    assert!(
        !core.state.shares.is_revoke_parked(&share_id),
        "settled share must not remain parked"
    );
    assert_eq!(provider.revoke_calls().len(), 1);

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Peer Artifact Sharing: Forwarding, Refusal Matrix, Compatibility & Guarantees
// ---------------------------------------------------------------------------

struct ShareTestPeerSession {
    peer_core: Option<Core>,
    caller_host: String,
    connected: Arc<AtomicBool>,
    shared: bool,
    state_shared: bool,
    capabilities: Vec<String>,
    policy: CallPolicy,
    calls: Arc<AtomicUsize>,
}

impl crate::peers::Session for ShareTestPeerSession {
    fn request(
        &self,
        request: Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let peer_core = self.peer_core.clone();
        let caller_host = self.caller_host.clone();
        let policy = self.policy.clone();
        Box::pin(async move {
            let Some(peer_core) = peer_core else {
                bail!("stub peer has no backing core");
            };
            handle_in_with_policy(&peer_core, Actor::Peer(caller_host), request, None, policy).await
        })
    }

    fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    fn state(&self) -> Value {
        json!({
            "state": if self.connected() { "connected" } else { "reconnecting" },
            "daemon": {
                "shared": self.state_shared,
                "capabilities": self.capabilities,
            }
        })
    }

    fn is_shared(&self) -> bool {
        self.shared
    }
}

struct StubPeerOpts {
    peer_core: Option<Core>,
    shared: bool,
    state_shared: bool,
    connected: bool,
    capabilities: Vec<String>,
    policy: CallPolicy,
}

fn register_stub_peer(
    core: &Core,
    peer_host: &str,
    peer_name: &str,
    opts: StubPeerOpts,
) -> Result<(Arc<AtomicUsize>, Arc<AtomicBool>)> {
    let calls = Arc::new(AtomicUsize::new(0));
    let conn = Arc::new(AtomicBool::new(opts.connected));
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        peer_host.to_owned(),
        peer_name.to_owned(),
        Arc::new(ShareTestPeerSession {
            peer_core: opts.peer_core,
            caller_host: core.state.host.clone(),
            connected: conn.clone(),
            shared: opts.shared,
            state_shared: opts.state_shared,
            capabilities: opts.capabilities,
            policy: opts.policy,
            calls: calls.clone(),
        }),
    )))?;
    Ok((calls, conn))
}

fn replicate_thread_to_hub(hub: &Core, owner: &Core, thread_id: &str) -> Result<()> {
    let row = owner.state.store.lock().thread(thread_id)?;
    let _ = hub
        .state
        .store
        .lock()
        .replica_receive(&serde_json::to_value(&row)?, false)?;
    hub.state
        .replicas
        .lock()
        .insert(thread_id.to_owned(), owner.state.host.clone());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_artifact_shares_end_to_end_forwards_all_four_ops_and_keeps_local_only_ops_refused()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let owner_root = tempfile::tempdir()?;
    let owner_ws = tempfile::tempdir()?;
    fs_err::write(owner_ws.path().join("notes.md"), "# Remote Notes v1\n")?;

    let (hub, _hub_events) = make_core(hub_root.path())?;
    let (owner, _owner_events) = make_core(owner_root.path())?;
    // Providers live ONLY on the owning computer; hub has none.
    hub.state.shares.set_test_providers(vec![]);
    let owner_provider = MockShareProvider::new("owner-cloud", "Owner Cloud");
    owner
        .state
        .shares
        .set_test_providers(vec![owner_provider.clone()]);

    let full_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    let (hub_to_owner_calls, _) = register_stub_peer(
        &hub,
        &owner.state.host,
        "vm-owner",
        StubPeerOpts {
            peer_core: Some(owner.clone()),
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![
                crate::link::PEER_ARTIFACT_SHARES.into(),
                crate::link::THREAD_FLAGS.into(),
                crate::link::thread_flag_capability("private"),
            ],
            policy: full_policy.clone(),
        },
    )?;
    register_stub_peer(
        &owner,
        &hub.state.host,
        "desktop-hub",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy.clone(),
        },
    )?;

    let vm_tid = create_thread(&owner, "VM Work Thread", owner_ws.path())?;
    let brief = owner.state.store.lock().create_brief(
        &vm_tid,
        json!({"title": "VM Brief", "summary": "Summary", "text": "Body v1"}),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();
    let plan = owner.state.store.lock().create_plan(
        &vm_tid,
        json!({"name": "VM Plan", "overview": "Overview", "plan": "Steps"}),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    replicate_thread_to_hub(&hub, &owner, &vm_tid)?;

    // Local unthreaded share on owner MUST stay invisible to peers.
    let unthreaded_id = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "owner-cloud",
                "targetKind": "file",
                "targetRef": owner_ws.path().join("notes.md").to_string_lossy(),
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(owner_provider.upload_count(), 1);

    // 1. `share_providers` routed by `input.host` (empty thread_id) and by `vm_tid`.
    let prov_by_host = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({ "host": owner.state.host })),
        },
    )
    .await?;
    assert_eq!(prov_by_host["providers"][0]["id"], "owner-cloud");
    let prov_by_tid = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: vm_tid.clone(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert_eq!(prov_by_tid["providers"][0]["id"], "owner-cloud");

    // 2. `share_create` (new share only; liveSync may be chosen at creation) for brief, plan, and file.
    let brief_share = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: vm_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "host": owner.state.host,
                "provider": "owner-cloud",
                "targetKind": "brief",
                "targetRef": brief_id,
                "liveSync": true,
            })),
        },
    )
    .await?;
    let brief_share_id = brief_share["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(brief_share["share"]["host"], owner.state.host);
    assert_eq!(brief_share["share"]["liveSync"], true);

    let plan_share = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: vm_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "owner-cloud",
                "targetKind": "plan",
                "targetRef": plan_id,
            })),
        },
    )
    .await?;
    let plan_share_id = plan_share["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(plan_share["share"]["host"], owner.state.host);

    fs_err::write(owner_ws.path().join("other.md"), "# Other Remote File\n")?;
    let file_share = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: vm_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "owner-cloud",
                "targetKind": "file",
                "targetRef": "other.md",
            })),
        },
    )
    .await?;
    let file_share_id = file_share["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(owner_provider.upload_count(), 4);

    // Hub's own local ledger MUST remain completely empty (shares live strictly on owner).
    let hub_local_count: i64 = hub.state.reader.lock().conn.query_row(
        "SELECT COUNT(*) FROM artifact_shares",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(hub_local_count, 0);

    // 3. Host-wide `share_list` via `input.host` returns all 3 threaded shares, omitting unthreaded.
    let listed = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_list".into(),
            input: Some(json!({ "host": owner.state.host })),
        },
    )
    .await?;
    let ids: Vec<&str> = listed["shares"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(ids.contains(&brief_share_id.as_str()));
    assert!(ids.contains(&plan_share_id.as_str()));
    assert!(ids.contains(&file_share_id.as_str()));
    assert!(
        !ids.contains(&unthreaded_id.as_str()),
        "unthreaded local share on owner must be filtered from peer share_list"
    );

    // 4. `share_create` from a peer is new-share-only: calling it for an already-shared
    //    artifact is refused without updating or revoking the existing share.
    let dup_err = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: vm_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "host": owner.state.host,
                "provider": "owner-cloud",
                "targetKind": "brief",
                "targetRef": brief_id,
            })),
        },
    )
    .await
    .expect_err("peer share_create must refuse updating an already-active share");
    assert_eq!(format!("{dup_err:#}"), "Not available on this host");
    assert_eq!(owner_provider.updates.lock().len(), 0);
    assert_eq!(
        get_share(&owner.state.store.lock(), &brief_share_id)?
            .unwrap()
            .state,
        ShareState::Active
    );

    // 5. `share_revoke` routed by `input.host` revokes on owner's provider.
    let revoked = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_revoke".into(),
            input: Some(json!({
                "host": owner.state.host,
                "id": brief_share_id,
            })),
        },
    )
    .await?;
    assert_eq!(revoked["share"]["state"], "revoked");
    assert_eq!(owner_provider.revoke_calls().len(), 1);

    // 6. Strictly local-only ops (`share_set_live_sync`, `share_byo`,
    //    `share_forget_removed_provider`, `share_artifact`) MUST be refused both at hub
    //    `forwardable` (0 peer calls) and directly on owner from the admitted personal peer
    //    before any lookup, leaving existing shares Active with 0 revokes.
    let calls_before = hub_to_owner_calls.load(Ordering::SeqCst);
    for (op, payload) in [
        (
            "share_set_live_sync",
            json!({ "id": plan_share_id, "liveSync": true, "host": owner.state.host }),
        ),
        (
            "share_byo",
            json!({ "action": "list", "host": owner.state.host }),
        ),
        (
            "share_forget_removed_provider",
            json!({ "provider": "removed", "host": owner.state.host }),
        ),
        (
            crate::tools::SHARE_ARTIFACT,
            json!({ "op": "list", "host": owner.state.host }),
        ),
    ] {
        let hub_err = handle(
            &hub,
            Actor::User,
            Request::Workflow {
                thread_id: vm_tid.clone(),
                operation: op.into(),
                input: Some(payload.clone()),
            },
        )
        .await
        .expect_err("local-only share op must never be forwarded by hub");
        assert_eq!(format!("{hub_err:#}"), "Not available on this host", "{op}");

        let direct_err = handle_in_with_policy(
            &owner,
            Actor::Peer(hub.state.host.clone()),
            Request::Workflow {
                thread_id: vm_tid.clone(),
                operation: op.into(),
                input: Some(payload),
            },
            None,
            full_policy.clone(),
        )
        .await
        .expect_err("local-only share op must be refused on owner from admitted personal peer");
        assert_eq!(
            format!("{direct_err:#}"),
            "Not available on this host",
            "{op}"
        );
    }
    assert_eq!(
        hub_to_owner_calls.load(Ordering::SeqCst),
        calls_before,
        "local-only ops must never reach the peer link"
    );
    assert_eq!(
        get_share(&owner.state.store.lock(), &plan_share_id)?
            .unwrap()
            .state,
        ShareState::Active
    );
    assert_eq!(owner_provider.updates.lock().len(), 0);
    assert_eq!(owner_provider.revoke_calls().len(), 1);

    hub.state.agent.shutdown();
    owner.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_artifact_shares_refusal_matrix_enforced_on_owning_computer() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let owner_root = tempfile::tempdir()?;
    let third_root = tempfile::tempdir()?;
    let owner_ws = tempfile::tempdir()?;
    fs_err::write(owner_ws.path().join("pub.md"), "# Public\n")?;
    fs_err::write(owner_ws.path().join("priv.md"), "# Private\n")?;
    fs_err::write(
        owner_ws.path().join("unthreaded.md"),
        "# Unthreaded Local\n",
    )?;

    let (hub, _) = make_core(hub_root.path())?;
    let (owner, _) = make_core(owner_root.path())?;
    let (third, _) = make_core(third_root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud A");
    owner
        .state
        .shares
        .set_test_providers(vec![provider.clone()]);

    let full_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    let no_flags_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: false,
        peer_supported_flags: BTreeSet::new(),
    };

    // Admit personal peer `hub` on `owner`, plus live-shared and remembered-shared peers.
    register_stub_peer(
        &owner,
        &hub.state.host,
        "personal-peer",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy.clone(),
        },
    )?;
    register_stub_peer(
        &owner,
        "live-shared-peer",
        "team-live",
        StubPeerOpts {
            peer_core: None,
            shared: true,
            state_shared: true,
            connected: true,
            capabilities: vec![],
            policy: full_policy.clone(),
        },
    )?;
    // Remembered-shared peer registered with `shared = false` (e.g. inbound spoofed hello).
    owner.state.store.lock().remember_peer_mode(
        "remembered-shared-peer",
        "team-remembered",
        &[],
        true,
    )?;
    register_stub_peer(
        &owner,
        "remembered-shared-peer",
        "team-remembered",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy.clone(),
        },
    )?;

    // Also link `owner` -> `third` to test transitive hop refusal (`hub -> owner -> third`).
    let (owner_to_third_calls, _) = register_stub_peer(
        &owner,
        &third.state.host,
        "third-host",
        StubPeerOpts {
            peer_core: Some(third.clone()),
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy.clone(),
        },
    )?;
    let (hub_to_owner_calls, _) = register_stub_peer(
        &hub,
        &owner.state.host,
        "owner-host",
        StubPeerOpts {
            peer_core: Some(owner.clone()),
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy.clone(),
        },
    )?;

    let pub_tid = create_thread(&owner, "Public Thread", owner_ws.path())?;
    let priv_tid = create_thread(&owner, "Secret Private Thread", owner_ws.path())?;
    let priv_brief = owner.state.store.lock().create_brief(
        &priv_tid,
        json!({"title": "Top Secret Brief", "summary": "S", "text": "T"}),
    )?;
    let priv_brief_id = priv_brief["id"].as_str().unwrap().to_owned();
    let priv_share_id = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: priv_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "priv.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    owner
        .state
        .store
        .lock()
        .set_flag(&priv_tid, "private", true)?;

    let pub_share_id = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "pub.md",
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let unthreaded_id = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": owner_ws.path().join("unthreaded.md").to_string_lossy(),
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        get_share(&owner.state.store.lock(), &unthreaded_id)?
            .unwrap()
            .thread_id
            .is_none(),
        "unthreaded share must have thread_id = None"
    );
    let uploads_baseline = provider.upload_count();

    // 1. `shared_client == true` refused for both Actor::User and admitted Actor::Peer.
    for actor in [Actor::User, Actor::Peer(hub.state.host.clone())] {
        let err = crate::session::handle_in_with_session_policy(
            &owner,
            actor,
            Request::Workflow {
                thread_id: pub_tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({})),
            },
            None,
            full_policy.clone(),
            true,
        )
        .await
        .expect_err("shared_client must be refused on owning computer");
        assert_eq!(format!("{err:#}"), "Not available on this host");
    }

    // 2. Owning host in shared mode (`config.shared_daemon.enabled`) refuses peer share ops
    //    and `shared_client` while preserving local non-shared-client user/agent sharing.
    owner.state.config.lock().shared_daemon.enabled = true;
    let peer_shared_daemon_err = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
        None,
        full_policy.clone(),
    )
    .await
    .expect_err("shared owning daemon must refuse peer share ops");
    assert_eq!(
        format!("{peer_shared_daemon_err:#}"),
        "Not available on this host"
    );
    let local_on_shared = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert_eq!(local_on_shared["providers"][0]["id"], "cloud-a");
    owner.state.config.lock().shared_daemon.enabled = false;

    // 3. Live-shared peer, remembered-shared peer, unadmitted peer, and phone (RemoteControl) refused.
    for actor in [
        Actor::Peer("live-shared-peer".into()),
        Actor::Peer("remembered-shared-peer".into()),
        Actor::Peer("unadmitted-stranger".into()),
        Actor::RemoteControl,
    ] {
        let err = handle_in_with_policy(
            &owner,
            actor.clone(),
            Request::Workflow {
                thread_id: pub_tid.clone(),
                operation: "share_list".into(),
                input: Some(json!({})),
            },
            None,
            full_policy.clone(),
        )
        .await
        .expect_err("disallowed actor must be refused on owning computer");
        assert_eq!(
            format!("{err:#}"),
            "Not available on this host",
            "actor={actor:?}"
        );
    }

    // 4. Phone cannot forward share ops through hub (0 peer calls).
    replicate_thread_to_hub(&hub, &owner, &pub_tid)?;
    let phone_fwd_before = hub_to_owner_calls.load(Ordering::SeqCst);
    let phone_fwd_err = handle(
        &hub,
        Actor::RemoteControl,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({ "host": owner.state.host })),
        },
    )
    .await
    .expect_err("phone must not forward share ops");
    assert!(format!("{phone_fwd_err:#}").contains("may not forward"));
    assert_eq!(hub_to_owner_calls.load(Ordering::SeqCst), phone_fwd_before);

    // 5. Transitive peer forwarding (`hub -> owner -> third`) refused (0 calls to `third`).
    let third_tid = create_thread(&third, "Third Thread", owner_ws.path())?;
    replicate_thread_to_hub(&owner, &third, &third_tid)?;
    let transitive_by_host = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_list".into(),
            input: Some(json!({ "host": third.state.host })),
        },
        None,
        full_policy.clone(),
    )
    .await
    .expect_err("transitive peer forwarding by input.host must be refused");
    assert!(format!("{transitive_by_host:#}").contains("may not forward"));
    let transitive_by_tid = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: third_tid.clone(),
            operation: "share_list".into(),
            input: Some(json!({})),
        },
        None,
        full_policy.clone(),
    )
    .await
    .expect_err("transitive peer forwarding by thread_id must be refused");
    assert!(format!("{transitive_by_tid:#}").contains("may not forward"));
    assert_eq!(owner_to_third_calls.load(Ordering::SeqCst), 0);

    // 6. Private, withheld, and nonexistent IDs (including whitespace-padded) ALL return
    //    the identical `"Not available on this host"` error so peers have zero existence oracle.
    let padded_priv_tid = format!("  {priv_tid}  ");
    let padded_priv_brief = format!("  {priv_brief_id}  ");
    let padded_priv_share = format!("  {priv_share_id}  ");
    let missing_tid = Uuid::new_v4().to_string();
    let missing_brief = Uuid::new_v4().to_string();
    let missing_share = Uuid::new_v4().to_string();
    for policy in [&full_policy, &no_flags_policy] {
        for (op, tid_arg, input) in [
            ("share_providers", padded_priv_tid.as_str(), json!({})),
            ("share_providers", missing_tid.as_str(), json!({})),
            ("share_list", padded_priv_tid.as_str(), json!({})),
            ("share_list", missing_tid.as_str(), json!({})),
            ("share_list", "", json!({ "threadId": padded_priv_tid })),
            ("share_list", "", json!({ "threadId": missing_tid })),
            (
                "share_create",
                padded_priv_tid.as_str(),
                json!({ "provider": "cloud-a", "targetKind": "file", "targetRef": "priv.md" }),
            ),
            (
                "share_create",
                missing_tid.as_str(),
                json!({ "provider": "cloud-a", "targetKind": "file", "targetRef": "pub.md" }),
            ),
            (
                "share_create",
                pub_tid.as_str(),
                json!({ "provider": "cloud-a", "targetKind": "brief", "targetRef": padded_priv_brief }),
            ),
            (
                "share_create",
                pub_tid.as_str(),
                json!({ "provider": "cloud-a", "targetKind": "brief", "targetRef": missing_brief }),
            ),
            ("share_update", "", json!({ "id": padded_priv_share })),
            ("share_update", "", json!({ "id": missing_share })),
            (
                "share_set_live_sync",
                "",
                json!({ "id": padded_priv_share, "liveSync": true }),
            ),
            ("share_revoke", "", json!({ "id": padded_priv_share })),
            ("share_revoke", "", json!({ "id": missing_share })),
            (
                "share_revoke",
                pub_tid.as_str(),
                json!({ "id": padded_priv_share }),
            ),
        ] {
            let err = handle_in_with_policy(
                &owner,
                Actor::Peer(hub.state.host.clone()),
                Request::Workflow {
                    thread_id: tid_arg.to_owned(),
                    operation: op.into(),
                    input: Some(input),
                },
                None,
                policy.clone(),
            )
            .await
            .expect_err("private/withheld/missing share op from peer must be refused");
            assert_eq!(
                format!("{err:#}"),
                "Not available on this host",
                "peer error must be uniform with zero ID oracle for {op}"
            );
        }
    }

    // 7. Missing or conflicting `threadId` on peer `share_create`, and unthreaded ID-based ops refused.
    let missing_tid_err = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": owner_ws.path().join("pub.md").to_string_lossy(),
            })),
        },
        None,
        full_policy.clone(),
    )
    .await
    .expect_err("peer share_create without thread_id must be refused");
    assert!(format!("{missing_tid_err:#}").contains("thread is required"));

    for (op, payload) in [
        ("share_update", json!({ "id": unthreaded_id })),
        (
            "share_set_live_sync",
            json!({ "id": unthreaded_id, "liveSync": true }),
        ),
        ("share_revoke", json!({ "id": unthreaded_id })),
        (
            "share_create",
            json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "unthreaded.md",
            }),
        ),
    ] {
        let tid_for_op = if op == "share_create" {
            pub_tid.clone()
        } else {
            String::new()
        };
        let err = handle_in_with_policy(
            &owner,
            Actor::Peer(hub.state.host.clone()),
            Request::Workflow {
                thread_id: tid_for_op,
                operation: op.into(),
                input: Some(payload),
            },
            None,
            full_policy.clone(),
        )
        .await
        .expect_err("peer op touching unthreaded share must be refused");
        assert_eq!(format!("{err:#}"), "Not available on this host", "{op}");
    }
    assert_eq!(
        get_share(&owner.state.store.lock(), &unthreaded_id)?
            .unwrap()
            .state,
        ShareState::Active,
        "unthreaded local share must remain untouched"
    );

    // 8. `share_list_workflow` populates `PeerExecOut::snapshot_withheld` inside its SQLite
    //    snapshot, AND `session.rs`'s `is_subset` guard fails closed even when `flagged_deletions`
    //    is unchanged (so reverting `*slot = Some(w)` fails both assertions immediately).
    let mut direct_out = crate::workflow::PeerExecOut::default();
    let _ = crate::workflow::execute_for_peer(
        &owner,
        "",
        "share_list",
        json!({}),
        &Actor::Peer(hub.state.host.clone()),
        &no_flags_policy,
        &mut direct_out,
    )
    .await?;
    let snap = direct_out
        .snapshot_withheld
        .as_ref()
        .expect("peer share_list must capture snapshot_withheld");
    assert!(snap.contains(&priv_tid));
    assert!(!snap.contains(&pub_tid));

    let flip_tid = create_thread(&owner, "Soon Withheld", owner_ws.path())?;
    let del_seq_before = owner.state.reader.lock().max_flagged_deletion_seq()?;
    let owner_for_hook = owner.clone();
    let flip_for_hook = flip_tid.clone();
    crate::session::set_peer_workflow_post_hook(
        &owner.state.host,
        Some(Box::new(move || {
            let mut store = owner_for_hook.state.store.lock();
            let _ = store.set_flag(&flip_for_hook, "private", true);
            // Simulate a state without a deletion-seq bump (unreachable in production because
            // the `threads` trigger writes `flagged_deletions`) specifically to isolate
            // `PeerExecOut::snapshot_withheld` (`!withheld.is_subset(snap)`).
            let _ = store.conn.execute(
                "DELETE FROM flagged_deletions WHERE seq > ?1",
                rusqlite::params![del_seq_before],
            );
        })),
    );
    let epoch_err = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_list".into(),
            input: Some(json!({})),
        },
        None,
        no_flags_policy.clone(),
    )
    .await
    .expect_err(
        "mid-read privacy flip during peer share_list must fail closed via snapshot_withheld",
    );
    assert_eq!(
        owner.state.reader.lock().max_flagged_deletion_seq()?,
        del_seq_before,
        "deletion_seq stayed unchanged so only snapshot_withheld caught the flip"
    );
    assert!(
        format!("{epoch_err:#}").contains("privacy changed"),
        "expected privacy-changed retry error, got: {epoch_err:#}"
    );

    // 9. Artifact-filtered `share_list` (brief and plan) returns `{"shares":[]}` identically
    //    for private/withheld artifacts AND nonexistent IDs (zero existence oracle).
    let priv_plan = owner.state.store.lock().create_plan(
        &priv_tid,
        json!({"name": "Top Secret Plan", "overview": "O", "plan": "P"}),
    )?;
    let priv_plan_id = priv_plan["id"].as_str().unwrap().to_owned();
    let missing_plan_id = Uuid::new_v4().to_string();
    for policy in [&full_policy, &no_flags_policy] {
        for (kind, tref) in [
            ("brief", priv_brief_id.as_str()),
            ("brief", missing_brief.as_str()),
            ("plan", priv_plan_id.as_str()),
            ("plan", missing_plan_id.as_str()),
        ] {
            let res = handle_in_with_policy(
                &owner,
                Actor::Peer(hub.state.host.clone()),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_list".into(),
                    input: Some(json!({ "targetKind": kind, "targetRef": tref })),
                },
                None,
                policy.clone(),
            )
            .await?;
            assert_eq!(
                res["shares"],
                json!([]),
                "artifact-filtered share_list must be indistinguishable for {kind}/{tref}"
            );
        }
    }

    // 10. Post-hash revalidation in `share_list` for a flag-capable peer (`full_policy`
    //     advertising `"private"` support): if a public thread flips `"private"` while file
    //     hashing runs, both host-wide and thread-targeted `share_list` exclude/refuse it.
    let race_tid = create_thread(&owner, "Post-Hash Private Race", owner_ws.path())?;
    fs_err::write(owner_ws.path().join("race.md"), "# Post-Hash Race\n")?;
    let race_share = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: race_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "race.md",
            })),
        },
    )
    .await?;
    let race_share_id = race_share["share"]["id"].as_str().unwrap().to_owned();
    let (entered_rx, release_tx) = owner.state.shares.arm_before_list_revalidate_hook();
    let list_task = tokio::spawn({
        let owner = owner.clone();
        let hub_host = hub.state.host.clone();
        let policy = full_policy.clone();
        async move {
            handle_in_with_policy(
                &owner,
                Actor::Peer(hub_host),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_list".into(),
                    input: Some(json!({})),
                },
                None,
                policy,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("timed out waiting for share_list post-hash gate")?;
    owner
        .state
        .store
        .lock()
        .set_flag(&race_tid, "private", true)?;
    let _ = release_tx.send(());
    let raced_list = list_task.await??;
    let raced_ids: Vec<&str> = raced_list["shares"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(
        !raced_ids.contains(&race_share_id.as_str()),
        "flag-capable peer share_list must drop thread that flipped private during hashing"
    );

    // 11. Peer workspace confinement (reusing `ShareCaller::Agent` path: `cwd = None`,
    //     `must_confine_to_workspace = true`):
    //     - Peer cannot share an outside-workspace file via absolute path OR forged `input.cwd`.
    //     - Peer `share_update` / `share_set_live_sync` on a local user's existing threaded
    //       outside-workspace share is refused and NEVER auto-revokes it.
    let outside_dir = tempfile::tempdir()?;
    let outside_file = outside_dir.path().join("confidential.txt");
    fs_err::write(&outside_file, "confidential outside workspace\n")?;
    for (input, expected_substr) in [
        (
            json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": outside_file.to_string_lossy(),
            }),
            "outside the workspace",
        ),
        (
            json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": outside_file.to_string_lossy(),
                "cwd": outside_dir.path().to_string_lossy(),
            }),
            "outside the workspace",
        ),
        (
            json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "confidential.txt",
                "cwd": outside_dir.path().to_string_lossy(),
            }),
            "no such file",
        ),
    ] {
        let err = handle_in_with_policy(
            &owner,
            Actor::Peer(hub.state.host.clone()),
            Request::Workflow {
                thread_id: pub_tid.clone(),
                operation: "share_create".into(),
                input: Some(input),
            },
            None,
            full_policy.clone(),
        )
        .await
        .expect_err("admitted peer must not share file outside thread workspace");
        assert!(
            format!("{err:#}").contains(expected_substr),
            "unexpected confinement error (wanted {expected_substr:?}): {err:#}"
        );
    }
    let local_outside_share_id = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": outside_file.to_string_lossy(),
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Also verify a local relative-path share in an alternate directory (`outside_dir/pub.md`,
    // matching a worktree/subdir switch) stays Active when a peer calls `share_update`, which its
    // tighter confinement refuses, or local-only `share_set_live_sync` (0 revokes).
    fs_err::write(outside_dir.path().join("pub.md"), "other dir pub.md\n")?;
    let local_rel_other_cwd_share_id = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "pub.md",
                "cwd": outside_dir.path().to_string_lossy(),
            })),
        },
    )
    .await?["share"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for (op, payload, reason) in [
        (
            "share_update",
            json!({ "id": local_outside_share_id }),
            "Refusing to share file outside the workspace",
        ),
        (
            "share_set_live_sync",
            json!({ "id": local_outside_share_id, "liveSync": true }),
            "Not available on this host",
        ),
        (
            "share_update",
            json!({ "id": local_rel_other_cwd_share_id }),
            "Shared file moved or its canonical path changed",
        ),
        (
            "share_set_live_sync",
            json!({ "id": local_rel_other_cwd_share_id, "liveSync": true }),
            "Not available on this host",
        ),
    ] {
        let err = handle_in_with_policy(
            &owner,
            Actor::Peer(hub.state.host.clone()),
            Request::Workflow {
                thread_id: String::new(),
                operation: op.into(),
                input: Some(payload),
            },
            None,
            full_policy.clone(),
        )
        .await
        .expect_err("peer update/live-sync must be refused");
        assert_eq!(format!("{err:#}"), reason, "{op}");
    }
    for sid in [&local_outside_share_id, &local_rel_other_cwd_share_id] {
        assert_eq!(
            get_share(&owner.state.store.lock(), sid)?.unwrap().state,
            ShareState::Active,
            "local-only update/live-sync refusal must never auto-revoke existing share"
        );
    }

    // 12. Peer-withheld content scan: a non-isolating custom flag is shareable locally,
    //     refused for a peer lacking that flag (`CallerUnauthorized`), and peer `share_update`
    //     / `share_set_live_sync` NEVER auto-revokes the local user's valid share.
    const TEST_PEER_ONLY_FLAG: &str = "test_share_peer_only";
    struct TestPeerOnlyFlagModule;
    impl ExtensionModule for TestPeerOnlyFlagModule {
        fn id(&self) -> &'static str {
            "test-share-peer-only-flag"
        }
        fn supported_thread_flags(&self) -> Vec<&'static str> {
            vec![TEST_PEER_ONLY_FLAG]
        }
    }
    let _peer_only_flag_module = crate::modules::register_for_hosts(
        &[&owner.state.host, &hub.state.host],
        Arc::new(TestPeerOnlyFlagModule),
    );
    let peer_hidden_tid = create_thread(&owner, "AlphaPeerOnlySecretTitle", owner_ws.path())?;
    owner
        .state
        .store
        .lock()
        .set_flag(&peer_hidden_tid, TEST_PEER_ONLY_FLAG, true)?;
    let leak_brief = owner.state.store.lock().create_brief(
        &pub_tid,
        json!({
            "title": "Public Summary",
            "summary": "Summary",
            "text": "References AlphaPeerOnlySecretTitle from another thread",
        }),
    )?;
    let leak_brief_id = leak_brief["id"].as_str().unwrap().to_owned();
    let peer_leak_err = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "brief",
                "targetRef": leak_brief_id,
            })),
        },
        None,
        full_policy.clone(),
    )
    .await
    .expect_err("peer lacking custom flag must not publish brief referencing withheld thread");
    assert!(
        format!("{peer_leak_err:#}").contains("private or withheld"),
        "unexpected error: {peer_leak_err:#}"
    );
    // Same brief IS shareable by local user (confirming the flag is non-isolating locally).
    let local_ok = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "brief",
                "targetRef": leak_brief_id,
            })),
        },
    )
    .await?;
    let local_peer_withheld_share_id = local_ok["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(local_ok["share"]["state"], "active");
    // Peer `share_update` and `share_set_live_sync` on that valid local share must be refused
    // WITHOUT auto-revoking the local user's share.
    for (op, payload) in [
        (
            "share_update",
            json!({ "id": local_peer_withheld_share_id }),
        ),
        (
            "share_set_live_sync",
            json!({ "id": local_peer_withheld_share_id, "liveSync": true }),
        ),
    ] {
        let err = handle_in_with_policy(
            &owner,
            Actor::Peer(hub.state.host.clone()),
            Request::Workflow {
                thread_id: String::new(),
                operation: op.into(),
                input: Some(payload),
            },
            None,
            full_policy.clone(),
        )
        .await
        .expect_err("peer update/live-sync hitting peer-only withheld scan must be refused");
        let err = format!("{err:#}");
        assert!(!err.contains("AlphaPeerOnlySecretTitle"), "{err}");
        match op {
            "share_update" => assert!(err.contains("private or withheld"), "{err}"),
            _ => assert_eq!(err, "Not available on this host"),
        }
    }
    assert_eq!(
        get_share(&owner.state.store.lock(), &local_peer_withheld_share_id)?
            .unwrap()
            .state,
        ShareState::Active,
        "peer-only withheld content match must never auto-revoke a valid local share"
    );

    // 13. `peers.set_shared(true)` on owning daemon refuses Peer (and drops links).
    owner.state.peers.set_shared(true);
    let err = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
        None,
        full_policy.clone(),
    )
    .await
    .expect_err("peers.is_shared() owning daemon must refuse peer share ops");
    assert_eq!(format!("{err:#}"), "Not available on this host");

    // Only the four authorized local shares in steps 10, 11 (x2), 12 uploaded past baseline;
    // zero peer calls uploaded or triggered any revoke on local shares in steps 11 or 12.
    assert_eq!(provider.upload_count(), uploads_baseline + 4);
    for r in provider.revoke_calls() {
        assert!(
            r.share_id == priv_share_id || r.share_id == race_share_id,
            "unexpected revoke of share {}: expected only priv/race shares",
            r.share_id
        );
    }
    assert!(!pub_share_id.is_empty());

    hub.state.agent.shutdown();
    owner.state.agent.shutdown();
    third.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_artifact_shares_compatibility_matrix_and_event_relay() -> Result<()> {
    // 1. Capability registration & PEER_ONLY_CAPABILITIES exclusion.
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PEER_ARTIFACT_SHARES));
    assert!(crate::link::PEER_ONLY_CAPABILITIES.contains(&crate::link::PEER_ARTIFACT_SHARES));

    let hub_root = tempfile::tempdir()?;
    let (hub, hub_events) = make_core(hub_root.path())?;

    let policy = CallPolicy::default();
    let (old_calls, _) = register_stub_peer(
        &hub,
        "old-peer",
        "old-box",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::DISMISS_QUESTION.into()],
            policy: policy.clone(),
        },
    )?;
    let (offline_calls, _) = register_stub_peer(
        &hub,
        "offline-peer",
        "offline-box",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: false,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: policy.clone(),
        },
    )?;
    let (shared_calls, _) = register_stub_peer(
        &hub,
        "shared-peer",
        "team-box",
        StubPeerOpts {
            peer_core: None,
            shared: true,
            state_shared: true,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: policy.clone(),
        },
    )?;
    let (state_shared_calls, _) = register_stub_peer(
        &hub,
        "state-shared-peer",
        "team-state-box",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: true,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: policy.clone(),
        },
    )?;
    hub.state
        .store
        .lock()
        .remember_peer_mode("remembered-shared", "team-old", &[], true)?;
    let (rem_shared_calls, _) = register_stub_peer(
        &hub,
        "remembered-shared",
        "team-old",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy,
        },
    )?;

    // 2. New hub + old peer (missing capability): refused before touching the link (0 calls).
    for op in [
        "share_providers",
        "share_list",
        "share_create",
        "share_revoke",
    ] {
        let err = handle(
            &hub,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: op.into(),
                input: Some(json!({ "host": "old-peer" })),
            },
        )
        .await
        .expect_err("old peer lacking peer_artifact_shares must be refused before send");
        assert!(
            format!("{err:#}").contains("update River Pilot"),
            "{op}: {err:#}"
        );
    }
    assert_eq!(old_calls.load(Ordering::SeqCst), 0);

    // 3. New hub + offline peer: returns LINK_ERROR without calling peer.
    let off_err = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_list".into(),
            input: Some(json!({ "host": "offline-peer" })),
        },
    )
    .await
    .expect_err("offline peer must fail with LINK_ERROR");
    assert!(
        format!("{off_err:#}").contains(crate::link::LINK_ERROR),
        "{off_err:#}"
    );
    assert_eq!(offline_calls.load(Ordering::SeqCst), 0);

    // 4. New hub + shared host (live, hello-state, remembered-shared): refused with 0 peer calls.
    for (host, calls) in [
        ("shared-peer", &shared_calls),
        ("state-shared-peer", &state_shared_calls),
        ("remembered-shared", &rem_shared_calls),
    ] {
        let err = handle(
            &hub,
            Actor::User,
            Request::Workflow {
                thread_id: String::new(),
                operation: "share_list".into(),
                input: Some(json!({ "host": host })),
            },
        )
        .await
        .expect_err("shared host must never receive forwarded share workflow");
        assert_eq!(format!("{err:#}"), "Not available on this host", "{host}");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "{host}");
    }

    // 5. Event relay: personal peer relayed with authoritative `host` overwriting spoofed `host`,
    //    shared host dropped, and relayed `from` frame is NOT re-broadcast to third peers.
    crate::peers::receive(
        &hub,
        "shared-peer",
        crate::artifact_shares::EVENT,
        &json!({ "host": "shared-peer", "shareId": "s-shared", "threadId": "t-shared" }),
    )?;
    assert_eq!(hub_events.count(crate::artifact_shares::EVENT), 0);

    crate::peers::receive(
        &hub,
        "old-peer",
        crate::artifact_shares::EVENT,
        &json!({
            "host": "spoofed-local-host",
            "threadId": "t-1",
            "shareId": "s-1",
            "extra": "must-be-dropped",
        }),
    )?;
    let relayed: Vec<Value> = hub_events
        .events
        .lock()
        .iter()
        .filter(|(name, _)| name == crate::artifact_shares::EVENT)
        .map(|(_, payload)| payload.clone())
        .collect();
    assert_eq!(relayed.len(), 1);
    assert_eq!(relayed[0]["host"], "old-peer");
    assert_eq!(relayed[0]["threadId"], "t-1");
    assert_eq!(relayed[0]["shareId"], "s-1");
    assert!(relayed[0].get("extra").is_none());

    // Relayed frame (`from: Some(...)`) passes to App and is dropped for Audience::Peer.
    let relayed_line = serde_json::to_string(&crate::session::Frame::Event {
        event: crate::artifact_shares::EVENT.into(),
        payload: relayed[0].clone(),
        from: Some("old-peer".into()),
    })?;
    assert!(crate::link::serve::wanted(
        &relayed_line,
        crate::link::serve::Audience::App
    ));
    assert!(!crate::link::serve::wanted(
        &relayed_line,
        crate::link::serve::Audience::Peer
    ));

    // 6. Owning-host `PeerFlagFilter` and `allow_share_event`:
    //    - Drops unthreaded share events even when host has ZERO flagged threads.
    //    - Passes provider-change events (no shareId/threadId).
    //    - Drops withheld-thread share events and passes allowed-thread share events.
    //    - `allow_share_event` suppresses on shared daemons / `shared_client` sessions.
    let mut filter = crate::link::serve::PeerFlagFilter::new(hub.state.host.clone());
    let unthreaded_line: Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: crate::artifact_shares::EVENT.into(),
        payload: json!({ "host": hub.state.host, "threadId": null, "shareId": "s-unthreaded" }),
        from: None,
    })?
    .into();
    assert!(
        filter
            .filter(unthreaded_line.clone(), true, &BTreeSet::new())
            .is_none(),
        "unthreaded share event must be dropped for peers even with zero flagged threads"
    );
    let provider_line: Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: crate::artifact_shares::EVENT.into(),
        payload: json!({ "host": hub.state.host, "providerId": "byo-1" }),
        from: None,
    })?
    .into();
    assert!(
        filter
            .filter(provider_line.clone(), true, &BTreeSet::new())
            .is_some(),
        "provider-change share event must pass to personal peers"
    );
    assert!(crate::link::serve::allow_share_event(false, &provider_line));
    assert!(!crate::link::serve::allow_share_event(true, &provider_line));

    let ws = tempfile::tempdir()?;
    let priv_tid = create_thread(&hub, "Flagged Thread", ws.path())?;
    hub.state
        .store
        .lock()
        .set_flag(&priv_tid, "private", true)?;
    let priv_event_line: Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: crate::artifact_shares::EVENT.into(),
        payload: json!({ "host": hub.state.host, "threadId": priv_tid, "shareId": "s-priv" }),
        from: None,
    })?
    .into();
    assert!(
        filter
            .filter(priv_event_line.clone(), false, &BTreeSet::new())
            .is_none(),
        "withheld-thread share event must be dropped for peer lacking flag"
    );
    assert!(
        filter
            .filter(
                priv_event_line,
                true,
                &BTreeSet::from(["private".to_owned()])
            )
            .is_some(),
        "flag-capable peer receives share-cleared event for replicated thread"
    );

    hub.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_created_shares_preserve_owning_computer_guarantees() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let owner_root = tempfile::tempdir()?;
    let owner_ws = tempfile::tempdir()?;
    fs_err::write(owner_ws.path().join("doc.md"), "# Peer Shared Doc\n")?;
    fs_err::write(owner_ws.path().join("cancel.md"), "# Cancel Fence Doc\n")?;

    let (hub, _) = make_core(hub_root.path())?;
    let (owner, owner_events) = make_core(owner_root.path())?;
    let _flag_module = crate::modules::register_for_hosts(
        &[&hub.state.host, &owner.state.host],
        Arc::new(TestShareIsolatedFlagModule),
    );
    let provider = MockShareProvider::new("cloud-a", "Cloud A");
    owner
        .state
        .shares
        .set_test_providers(vec![provider.clone()]);

    let full_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned(), TEST_ISOLATED_FLAG.to_owned()]),
    };
    register_stub_peer(
        &hub,
        &owner.state.host,
        "vm-owner",
        StubPeerOpts {
            peer_core: Some(owner.clone()),
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![
                crate::link::PEER_ARTIFACT_SHARES.into(),
                crate::link::THREAD_FLAGS.into(),
                crate::link::thread_flag_capability("private"),
                crate::link::thread_flag_capability(TEST_ISOLATED_FLAG),
            ],
            policy: full_policy.clone(),
        },
    )?;
    register_stub_peer(
        &owner,
        &hub.state.host,
        "desktop-hub",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy.clone(),
        },
    )?;

    let tid = create_thread(&owner, "Auto Revoke Thread", owner_ws.path())?;
    replicate_thread_to_hub(&hub, &owner, &tid)?;

    // 1. Peer creates a live-synced share -> making the thread private/isolated auto-revokes it on owner.
    let created = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "doc.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    assert!(owner.state.shares.is_watching(&share_id));

    dispatch(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Action::SetFlag {
            id: tid.clone(),
            flag: TEST_ISOLATED_FLAG.into(),
            enabled: true,
        },
    )
    .await?;
    owner_events
        .wait_until(
            "peer-created share revoked after thread marked private",
            || {
                !owner.state.shares.is_watching(&share_id)
                    && get_share(&owner.state.store.lock(), &share_id)
                        .ok()
                        .flatten()
                        .is_some_and(|r| r.state == ShareState::Revoked)
            },
            || format!("{:?}", get_share(&owner.state.store.lock(), &share_id)),
        )
        .await;
    assert_eq!(provider.revoke_calls().len(), 1);

    // 2. Cancellation fence: dropping a peer `share_create` future mid-upload still runs
    //    owner's detached privacy check and remote revoke when the thread flips private.
    let cancel_tid = create_thread(&owner, "Cancel Fence Thread", owner_ws.path())?;
    let gated_pub = GatedProvider::new("gated-pub");
    let (pub_entered_rx, pub_release_tx) = gated_pub.arm_publish_gate();
    owner
        .state
        .shares
        .set_test_providers(vec![gated_pub.clone()]);

    let peer_create = tokio::spawn({
        let owner = owner.clone();
        let hub_host = hub.state.host.clone();
        let cancel_tid = cancel_tid.clone();
        let policy = full_policy.clone();
        async move {
            handle_in_with_policy(
                &owner,
                Actor::Peer(hub_host),
                Request::Workflow {
                    thread_id: cancel_tid,
                    operation: "share_create".into(),
                    input: Some(json!({
                        "provider": "gated-pub",
                        "targetKind": "file",
                        "targetRef": "cancel.md",
                    })),
                },
                None,
                policy,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(10), pub_entered_rx)
        .await
        .expect("timed out waiting for gated peer upload")?;
    // Simulate link drop / caller cancellation while upload is in flight, then mark thread private.
    peer_create.abort();
    let _ = peer_create.await;
    owner
        .state
        .store
        .lock()
        .set_flag(&cancel_tid, "private", true)?;
    let _ = pub_release_tx.send(());
    owner_events
        .wait_until(
            "detached owner task revokes cancelled peer upload after private flip",
            || !gated_pub.revokes.lock().is_empty(),
            || format!("revokes={}", gated_pub.revokes.lock().len()),
        )
        .await;

    // 3. Stalled revoke (removed provider) stays `pending_revoke` and peer cannot forget it.
    let stall_tid = create_thread(&owner, "Stalled Revoke Thread", owner_ws.path())?;
    let stall_provider = MockShareProvider::new("ephemeral-prov", "Ephemeral");
    stall_provider.fail_revoke.store(true, Ordering::Release);
    owner
        .state
        .shares
        .set_test_providers(vec![stall_provider.clone()]);
    let stalled = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: stall_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "ephemeral-prov",
                "targetKind": "file",
                "targetRef": "doc.md",
            })),
        },
        None,
        full_policy.clone(),
    )
    .await?;
    let stalled_id = stalled["share"]["id"].as_str().unwrap().to_owned();
    // Remove provider and trigger revoke via peer (dropped immediately): stays pending_revoke.
    owner.state.shares.set_test_providers(vec![]);
    let rev = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_revoke".into(),
            input: Some(json!({ "id": stalled_id })),
        },
        None,
        full_policy.clone(),
    )
    .await?;
    assert_eq!(rev["share"]["state"], "pending_revoke");
    let forget_err = handle_in_with_policy(
        &owner,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_forget_removed_provider".into(),
            input: Some(json!({ "provider": "ephemeral-prov" })),
        },
        None,
        full_policy,
    )
    .await
    .expect_err("peer must never forget a stalled/parked revoke");
    assert_eq!(format!("{forget_err:#}"), "Not available on this host");
    assert_eq!(
        get_share(&owner.state.store.lock(), &stalled_id)?
            .unwrap()
            .state,
        ShareState::PendingRevoke
    );

    // 4. Command-receipt digest still strips `share_byo` `secret`.
    let req_a = Request::Workflow {
        thread_id: String::new(),
        operation: "share_byo".into(),
        input: Some(json!({ "action": "save", "config": { "id": "p" }, "secret": "tok-1" })),
    };
    let req_b = Request::Workflow {
        thread_id: String::new(),
        operation: "share_byo".into(),
        input: Some(json!({ "action": "save", "config": { "id": "p" }, "secret": "tok-2" })),
    };
    assert_eq!(
        crate::receipts::digest(&req_a)?,
        crate::receipts::digest(&req_b)?,
        "command-receipt digest must continue stripping share_byo secret"
    );

    hub.state.agent.shutdown();
    owner.state.agent.shutdown();
    Ok(())
}

/// Slow in-memory share provider used exclusively with a paused clock and zero sockets
/// to verify forwarded `share_create` / `share_update` exceed the 30 s default peer deadline.
struct SlowUploadProvider {
    id: String,
    delay: Duration,
}

impl ShareProvider for SlowUploadProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "Slow Cloud"
    }
    fn default_audience_kind(&self) -> ShareAudienceKind {
        ShareAudienceKind::Org
    }
    fn audience_label(&self, _kind: ShareAudienceKind, _emails: &[String]) -> String {
        "Org".into()
    }
    fn capabilities(&self) -> ShareCapabilities {
        ShareCapabilities {
            browser_url: true,
            auth_gated: true,
            live_updates: true,
            offline_durable: true,
            supports_email_acl: false,
        }
    }
    fn status<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, ShareProviderStatus> {
        Box::pin(async { ShareProviderStatus::Ready })
    }
    fn publish<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(ShareRemoteResult {
                remote_id: format!("slow-{}", req.share_id),
                url: format!("https://shares.example.test/slow/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn update<'a>(
        &'a self,
        _core: &'a Core,
        req: ShareUpload,
    ) -> BoxFuture<'a, Result<ShareRemoteResult>> {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(ShareRemoteResult {
                remote_id: req
                    .remote_id
                    .unwrap_or_else(|| format!("slow-{}", req.share_id)),
                url: format!("https://shares.example.test/slow/{}", req.share_id),
                revision: Some(req.revision),
                audience_label: None,
            })
        })
    }
    fn revoke<'a>(&'a self, _core: &'a Core, _req: ShareRevoke) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test(start_paused = true)]
async fn peer_artifact_shares_upload_deadline_covers_slow_uploads_and_requires_capability()
-> Result<()> {
    // 1. `Request::requires()` contract: local share ops require None (backward compat with
    //    older local daemons), while host-targeted peer share ops require `PEER_ARTIFACT_SHARES`.
    for op in [
        "share_providers",
        "share_list",
        "share_create",
        "share_revoke",
    ] {
        let local_req = Request::Workflow {
            thread_id: "t1".into(),
            operation: op.into(),
            input: Some(json!({})),
        };
        assert_eq!(
            local_req.requires(),
            None,
            "local {op} must not require cap"
        );
        let empty_host_req = Request::Workflow {
            thread_id: "t1".into(),
            operation: op.into(),
            input: Some(json!({ "host": "" })),
        };
        assert_eq!(empty_host_req.requires(), None, "empty host {op}");
        let remote_req = Request::Workflow {
            thread_id: "t1".into(),
            operation: op.into(),
            input: Some(json!({ "host": "vm-1" })),
        };
        assert_eq!(
            remote_req.requires(),
            Some(crate::link::PEER_ARTIFACT_SHARES),
            "remote {op} must declare PEER_ARTIFACT_SHARES in Request::requires()"
        );
    }

    // 2. Upload deadline covers two full 300 s cloud-provider upload attempts (conflict retry)
    //    plus grant/commit/refresh API calls and BYO's 60 s upload budget.
    let create_req = Request::Workflow {
        thread_id: "t1".into(),
        operation: "share_create".into(),
        input: Some(json!({ "host": "vm-1" })),
    };
    let timeout = create_req
        .peer_timeout()
        .expect("share_create has peer timeout");
    assert!(
        timeout >= Duration::from_secs(720),
        "share_create peer_timeout {timeout:?} must cover two 300 s upload attempts plus API slack"
    );

    // 3. Forwarded `share_create` completing after a two-attempt conflict retry (420 s: two
    //    200 s uploads + 20 s retry overhead, exceeding both the 30 s default and a single-attempt
    //    390 s deadline) succeeds end-to-end through `peers::forward`, AND routing by `thread_id`
    //    (without `input.host`) stamps `input.host` so `requires()` holds.
    struct RecordingPeerSession {
        owner: Core,
        caller_host: String,
        policy: CallPolicy,
        seen_requires: Arc<Mutex<Vec<Option<&'static str>>>>,
    }
    impl crate::peers::Session for RecordingPeerSession {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.seen_requires.lock().push(request.requires());
            let owner = self.owner.clone();
            let caller_host = self.caller_host.clone();
            let policy = self.policy.clone();
            Box::pin(async move {
                handle_in_with_policy(&owner, Actor::Peer(caller_host), request, None, policy).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "shared": false,
                    "capabilities": [crate::link::PEER_ARTIFACT_SHARES],
                }
            })
        }
    }

    let hub_root = tempfile::tempdir()?;
    let owner_root = tempfile::tempdir()?;
    let owner_ws = tempfile::tempdir()?;
    let (hub, _) = make_core(hub_root.path())?;
    let (owner, _) = make_core(owner_root.path())?;
    let slow = Arc::new(SlowUploadProvider {
        id: "slow-cloud".into(),
        delay: Duration::from_secs(420),
    });
    owner.state.shares.set_test_providers(vec![slow]);

    let full_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    let seen_requires = Arc::new(Mutex::new(Vec::new()));
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        owner.state.host.clone(),
        "slow-vm".into(),
        Arc::new(RecordingPeerSession {
            owner: owner.clone(),
            caller_host: hub.state.host.clone(),
            policy: full_policy.clone(),
            seen_requires: seen_requires.clone(),
        }),
    )))?;
    register_stub_peer(
        &owner,
        &hub.state.host,
        "desktop-hub",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy,
        },
    )?;

    let vm_tid = create_thread(&owner, "Slow Upload Thread", owner_ws.path())?;
    let brief = owner.state.store.lock().create_brief(
        &vm_tid,
        json!({"title": "Big Brief", "summary": "S", "text": "v1"}),
    )?;
    let brief_id = brief["id"].as_str().unwrap().to_owned();
    replicate_thread_to_hub(&hub, &owner, &vm_tid)?;

    // Route by `thread_id` WITHOUT `input.host`; `routed_to` must stamp `host` for `requires()`.
    let created = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: vm_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "slow-cloud",
                "targetKind": "brief",
                "targetRef": brief_id,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["share"]["state"], "active");

    let revoked = handle(
        &hub,
        Actor::User,
        Request::Workflow {
            thread_id: vm_tid,
            operation: "share_revoke".into(),
            input: Some(json!({ "id": share_id })),
        },
    )
    .await?;
    assert_eq!(revoked["share"]["state"], "revoked");
    assert_eq!(
        *seen_requires.lock(),
        vec![
            Some(crate::link::PEER_ARTIFACT_SHARES),
            Some(crate::link::PEER_ARTIFACT_SHARES),
        ],
        "both thread-routed forwarded share workflows must carry PEER_ARTIFACT_SHARES in requires()"
    );

    hub.state.agent.shutdown();
    owner.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_client_data_stream_suppresses_share_events_in_events_and_tail_modes() -> Result<()>
{
    use crate::link::{
        Role,
        serve::{self, Broadcast, Clients, Feed, Inbound},
        wire::{ClientId, DataMsg, Hello, Line},
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let root = tempfile::tempdir()?;
    let (core, _) = make_core(root.path())?;
    let clients = Arc::new(Clients::default());

    for (use_tail, shared_client) in [(false, true), (false, false), (true, true), (true, false)] {
        let broadcast = Arc::new(Broadcast::default());
        let events = broadcast.subscribe();
        let (daemon_end, client_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let (client_read, mut client_write) = tokio::io::split(client_end);

        let mut inbound = Inbound::app();
        inbound.shared_client = shared_client;
        let hello = Hello {
            role: Role::Data,
            client: ClientId::fresh(),
            protocol: crate::link::wire::PROTOCOL,
            host: core.state.host.clone(),
            name: "test-daemon".into(),
            version: "test".into(),
            instance: crate::link::INSTANCE.clone(),
            capabilities: Vec::new(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let core_clone = core.clone();
        let clients_clone = clients.clone();
        let server = tokio::spawn(async move {
            let feed = if use_tail {
                Feed::Tail {
                    turns: false,
                    skip_fork_items: true,
                }
            } else {
                Feed::Events {
                    selected: |_: &str| false,
                }
            };
            serve::data(
                BufReader::new(daemon_read).lines(),
                daemon_write,
                hello,
                &core_clone,
                &clients_clone,
                &inbound,
                events,
                feed,
                || {},
            )
            .await
        });

        let mut reader = BufReader::new(client_read).lines();
        // Wait for daemon's Hello line before emitting broadcast frames.
        let hello_line = tokio::time::timeout(Duration::from_secs(5), reader.next_line())
            .await
            .expect("timed out waiting for data Hello")?
            .expect("data stream closed before Hello");
        assert!(hello_line.contains("\"hello\""), "{hello_line}");

        if use_tail {
            let tail_line = crate::link::wire::encode(&Line::Msg(DataMsg::Tail {
                after: crate::log::Seq(0),
                generation: String::new(),
            }));
            client_write
                .write_all(format!("{tail_line}\n").as_bytes())
                .await?;
        }

        // Emit `river-pilot-shares-changed` followed by a sentinel `river-pilot-config` event.
        broadcast.emit(
            crate::artifact_shares::EVENT,
            json!({ "host": core.state.host, "shareId": "s-1", "threadId": "t-1" }),
        )?;
        broadcast.emit("river-pilot-config", json!({ "sentinel": true }))?;

        let mut saw_share_event = false;
        let mut saw_sentinel = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Some(line) = tokio::time::timeout(remaining, reader.next_line())
                .await
                .expect("timed out waiting for sentinel event")?
            else {
                break;
            };
            let Ok(Line::Msg(DataMsg::Event { name, .. })) =
                serde_json::from_str::<Line<DataMsg>>(&line)
            else {
                continue;
            };
            if name == crate::artifact_shares::EVENT {
                saw_share_event = true;
            } else if name == "river-pilot-config" {
                saw_sentinel = true;
                break;
            }
        }
        drop(client_write);
        server.abort();

        assert!(
            saw_sentinel,
            "sentinel must arrive (use_tail={use_tail}, shared_client={shared_client})"
        );
        assert_eq!(
            saw_share_event, !shared_client,
            "share event delivery mismatch (use_tail={use_tail}, shared_client={shared_client})"
        );
    }

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn share_providers_exposes_supported_audiences_matching_create_gate_and_old_daemon_compat()
-> Result<()> {
    // 1. Exhaustiveness guard: adding a `ShareAudienceKind` variant fails to compile here
    //    until both this match and `ShareAudienceKind::ALL` include it.
    const EXPECTED_KINDS: usize = 5;
    assert_eq!(ShareAudienceKind::ALL.len(), EXPECTED_KINDS);
    let mut covered = [false; EXPECTED_KINDS];
    for kind in ShareAudienceKind::ALL {
        let slot = match kind {
            ShareAudienceKind::Org => 0,
            ShareAudienceKind::Emails => 1,
            ShareAudienceKind::RepoAccess => 2,
            ShareAudienceKind::AnyoneWithLink => 3,
            ShareAudienceKind::Custom => 4,
        };
        assert!(
            !covered[slot],
            "duplicate variant in ShareAudienceKind::ALL"
        );
        covered[slot] = true;
        assert_eq!(ShareAudienceKind::parse(kind.as_str())?, kind);
    }
    assert!(covered.into_iter().all(|ok| ok));

    // 2. Older-daemon `ShareProviderInfo` JSON without `supportedAudiences` deserializes cleanly.
    let legacy: crate::artifact_shares::ShareProviderInfo = serde_json::from_value(json!({
        "id": "legacy",
        "label": "Legacy",
        "audienceKind": "org",
        "audienceLabel": "Org",
        "capabilities": {
            "browserUrl": true,
            "authGated": true,
            "liveUpdates": false,
            "offlineDurable": true,
            "supportsEmailAcl": false
        },
        "status": { "kind": "ready" }
    }))?;
    assert!(legacy.supported_audiences.is_empty());

    // 3. `share_providers` advertises exactly what `share_create` accepts:
    //    - `GitHubGistShareProvider` -> single `anyone_with_link`
    //    - `GatedProvider` (`supports_email_acl = false`) -> omits `emails`, and `share_create` refuses `emails`.
    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    fs_err::write(ws.path().join("doc.md"), "# Doc\n")?;
    let (core, _events) = make_core(root.path())?;
    let no_email_acl = GatedProvider::new("no-email-acl");
    let gist = Arc::new(crate::share_github::GitHubGistShareProvider::new());
    core.state
        .shares
        .set_test_providers(vec![no_email_acl.clone(), gist]);

    let provs = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    let list = provs["providers"].as_array().expect("providers array");
    let no_acl_entry = list.iter().find(|p| p["id"] == "no-email-acl").unwrap();
    let no_acl_kinds: Vec<&str> = no_acl_entry["supportedAudiences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert_eq!(no_acl_kinds[0], "org");
    assert!(
        !no_acl_kinds.contains(&"emails"),
        "provider with supports_email_acl=false must not advertise emails: {no_acl_kinds:?}"
    );
    let gist_entry = list.iter().find(|p| p["id"] == "github-gist").unwrap();
    assert_eq!(
        gist_entry["supportedAudiences"],
        json!([{ "kind": "anyone_with_link", "label": "Anyone with the link" }])
    );

    // 4. `HttpByoShareProvider` advertises only its single effective audience (using MemorySecrets).
    let byo_cfg = crate::share_byo::HttpProviderConfig {
        id: "team-http".into(),
        label: "Team HTTP".into(),
        url: "https://share.example.test".into(),
        auth_header: "Authorization".into(),
        auth_scheme: "Bearer".into(),
        auth_gated: true,
        audience_label: Some("Team members".into()),
        extra: toml::Table::new(),
    };
    let byo_path = root.path().join("share-providers.toml");
    let byo = Arc::new(crate::share_byo::HttpByoShareProvider::new(
        byo_cfg,
        byo_path,
        Arc::new(crate::api_keys::MemorySecrets::default()),
    )?);
    core.state.shares.set_test_providers(vec![byo]);
    let byo_provs = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: String::new(),
            operation: "share_providers".into(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert_eq!(
        byo_provs["providers"][0]["supportedAudiences"],
        json!([{ "kind": "custom", "label": "Team members" }])
    );
    core.state.shares.set_test_providers(vec![no_email_acl]);

    let tid = create_thread(&core, "Audience Gate Thread", ws.path())?;
    let err = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: tid,
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "no-email-acl",
                "targetKind": "file",
                "targetRef": "doc.md",
                "audienceKind": "emails",
                "audienceEmails": ["teammate@example.com"],
            })),
        },
    )
    .await
    .expect_err("emails must be rejected when supports_email_acl is false");
    assert!(err.to_string().contains("per-recipient email ACLs"));

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_revoke_and_list_reauthorize_after_mid_flight_private_or_delegation_race() -> Result<()>
{
    let owner_root = tempfile::tempdir()?;
    let owner_ws = tempfile::tempdir()?;
    fs_err::write(owner_ws.path().join("doc.md"), "# Race Doc\n")?;

    let (owner, owner_events) = make_core(owner_root.path())?;
    let prov = GatedRevokeProvider::new("gated-rev");
    owner.state.shares.set_test_providers(vec![prov.clone()]);

    let full_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    register_stub_peer(
        &owner,
        "desktop-hub",
        "desktop-hub",
        StubPeerOpts {
            peer_core: None,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities: vec![crate::link::PEER_ARTIFACT_SHARES.into()],
            policy: full_policy.clone(),
        },
    )?;

    // 1. `share_revoke` mid-wait private flip for a `private`-capable peer:
    //    must refuse with uniform `"Not available on this host"` (zero URL/title/audience leaked)
    //    while the durable background revoke still completes cleanly.
    let rev_tid = create_thread(&owner, "Revoke Race Thread", owner_ws.path())?;
    let created = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: rev_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gated-rev",
                "targetKind": "file",
                "targetRef": "doc.md",
            })),
        },
    )
    .await?;
    let rev_share_id = created["share"]["id"].as_str().unwrap().to_owned();

    let (rev_entered, rev_release) = prov.arm_revoke_gate();
    let revoke_task = tokio::spawn({
        let owner = owner.clone();
        let rev_share_id = rev_share_id.clone();
        let policy = full_policy.clone();
        async move {
            handle_in_with_policy(
                &owner,
                Actor::Peer("desktop-hub".into()),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_revoke".into(),
                    input: Some(json!({ "id": rev_share_id })),
                },
                None,
                policy,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), rev_entered)
        .await
        .expect("timed out waiting for gated revoke")?;
    owner
        .state
        .store
        .lock()
        .set_flag(&rev_tid, "private", true)?;
    let _ = rev_release.send(());

    let rev_err = revoke_task
        .await?
        .expect_err("peer share_revoke must reauthorize after wait when thread flips private");
    assert_eq!(format!("{rev_err:#}"), "Not available on this host");
    owner_events
        .wait_until(
            "background revoke completes after peer revoke response refused",
            || {
                get_share(&owner.state.store.lock(), &rev_share_id)
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.state == ShareState::Revoked)
            },
            || format!("{:?}", get_share(&owner.state.store.lock(), &rev_share_id)),
        )
        .await;

    // 2. `share_list` mid-hash plan delegation (public thread A -> thread B, then B flips private)
    //    for a `private`-capable peer: post-hash revalidation must reload the share's CURRENT owner
    //    (`thread_b`) and drop the share even though thread A remains public.
    let thread_a = create_thread(&owner, "Public Source Plan Thread", owner_ws.path())?;
    let plan = owner.state.store.lock().create_plan(
        &thread_a,
        json!({"name": "Delegated Plan", "overview": "O", "plan": "Steps"}),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    let plan_share = handle(
        &owner,
        Actor::User,
        Request::Workflow {
            thread_id: thread_a.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "gated-rev",
                "targetKind": "plan",
                "targetRef": plan_id,
            })),
        },
    )
    .await?;
    let delegated_share_id = plan_share["share"]["id"].as_str().unwrap().to_owned();

    let (list_entered, list_release) = owner.state.shares.arm_before_list_revalidate_hook();
    let list_task = tokio::spawn({
        let owner = owner.clone();
        let policy = full_policy.clone();
        async move {
            handle_in_with_policy(
                &owner,
                Actor::Peer("desktop-hub".into()),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "share_list".into(),
                    input: Some(json!({})),
                },
                None,
                policy,
            )
            .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), list_entered)
        .await
        .expect("timed out waiting for share_list post-hash gate")?;
    let delegated = owner.state.store.lock().delegate_plan(
        &thread_a,
        serde_json::from_value(json!({
            "plan": plan_id,
            "revision": 1,
            "prompt": "Continue plan",
            "relationship": "child",
        }))?,
    )?;
    let thread_b = delegated["thread"]["id"].as_str().unwrap().to_owned();
    owner
        .state
        .store
        .lock()
        .set_flag(&thread_b, "private", true)?;
    let _ = list_release.send(());

    let listed = list_task.await??;
    let listed_ids: Vec<&str> = listed["shares"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(
        !listed_ids.contains(&delegated_share_id.as_str()),
        "share_list post-hash revalidation must authorize the share's current delegated owner"
    );
    assert!(
        owner
            .state
            .reader
            .lock()
            .find_thread(&thread_a)?
            .is_some_and(|t| t.flags.is_empty()),
        "source thread A stayed public, proving revalidation checked current owner thread B"
    );

    owner.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn live_sync_waits_for_file_stability_before_uploading_truncated_or_partial_write()
-> Result<()> {
    use notify::event::{AccessKind, AccessMode, DataChange, EventKind, ModifyKind};

    // Watcher event filter must wake on `Close(Write)` (Linux `IN_CLOSE_WRITE`) while still
    // ignoring read-only opens/closes so our own preflight reads never re-trigger the watcher.
    assert!(crate::artifact_shares::should_wake_watcher_for_event_kind(
        EventKind::Access(AccessKind::Close(AccessMode::Write))
    ));
    assert!(!crate::artifact_shares::should_wake_watcher_for_event_kind(
        EventKind::Access(AccessKind::Close(AccessMode::Read))
    ));
    assert!(!crate::artifact_shares::should_wake_watcher_for_event_kind(
        EventKind::Access(AccessKind::Open(AccessMode::Any))
    ));
    assert!(crate::artifact_shares::should_wake_watcher_for_event_kind(
        EventKind::Modify(ModifyKind::Data(DataChange::Any))
    ));

    let root = tempfile::tempdir()?;
    let ws = tempfile::tempdir()?;
    let (core, events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);

    let priv_tid = create_thread(&core, "Secret Stability Thread", ws.path())?;
    let priv_pr_url = "https://github.com/acme/private-repo/pull/9911";
    {
        let mut store = core.state.store.lock();
        store.set_flag(&priv_tid, "private", true)?;
        store.save_pr(
            &priv_tid,
            json!({
                "id": priv_pr_url,
                "url": priv_pr_url,
                "owner": "acme",
                "name": "private-repo",
                "number": 9911,
                "state": "OPEN",
                "title": "Secret Stability PR",
                "threadId": priv_tid,
            }),
        )?;
    }

    let pub_tid = create_thread(&core, "Public Stability Thread", ws.path())?;
    let doc = ws.path().join("in-place.md");
    fs_err::write(&doc, "# Clean V1\n")?;
    let created = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "in-place.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_id = created["share"]["id"].as_str().unwrap().to_owned();
    core.state.shares.stop_watcher(&share_id);
    assert_eq!(provider.upload_count(), 1);

    // 1. Clean edit following an in-place truncate (`O_TRUNC` -> `write`): preflight reads the
    //    0-byte intermediate file, then the writer finishes before stability re-check. Live-sync
    //    must discard the 0-byte read and upload ONLY `# Complete V2\n`.
    fs_err::write(&doc, "")?;
    let (entered, release) = core
        .state
        .shares
        .arm_before_live_sync_stability_recheck_hook();
    let sync_core = core.clone();
    let sync_share_id = share_id.clone();
    let sync_task = tokio::spawn(async move { sync_live_share(&sync_core, &sync_share_id).await });
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .expect("timed out waiting for stability recheck gate on truncated clean edit")?;
    fs_err::write(&doc, "# Complete V2\n")?;
    let _ = release.send(());
    assert!(
        sync_task.await??,
        "stabilized clean edit after intermediate truncate must upload"
    );
    assert_eq!(provider.upload_count(), 2);
    {
        let updates = provider.updates.lock();
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates[0].bytes, b"# Complete V2\n",
            "truncated 0-byte intermediate state must never be uploaded"
        );
    }

    // 2. Withheld secret edit following an in-place truncate: preflight reads the 0-byte
    //    intermediate file, then the writer finishes writing the withheld PR URL / thread ID
    //    before stability re-check. Live-sync must discard the 0-byte read, re-preflight the
    //    secret bytes, auto-revoke, and upload NEITHER the 0-byte file NOR the secret.
    fs_err::write(&doc, "")?;
    let (entered2, release2) = core
        .state
        .shares
        .arm_before_live_sync_stability_recheck_hook();
    let sync_core2 = core.clone();
    let sync_share_id2 = share_id.clone();
    let sync_task2 =
        tokio::spawn(async move { sync_live_share(&sync_core2, &sync_share_id2).await });
    tokio::time::timeout(Duration::from_secs(5), entered2)
        .await
        .expect("timed out waiting for stability recheck gate on truncated secret edit")?;
    fs_err::write(
        &doc,
        format!("# Leaked V3\nSee {priv_pr_url} and {priv_tid}\n"),
    )?;
    let _ = release2.send(());
    assert!(
        !sync_task2.await??,
        "withheld edit following intermediate truncate must fail preflight and not upload"
    );
    events
        .wait_until(
            "auto-revoke after truncated secret write",
            || {
                get_share(&core.state.store.lock(), &share_id)
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.state == ShareState::Revoked)
            },
            || {
                format!(
                    "state={:?}",
                    get_share(&core.state.store.lock(), &share_id)
                        .ok()
                        .flatten()
                        .map(|r| r.state)
                )
            },
        )
        .await;
    assert_eq!(
        provider.upload_count(),
        2,
        "neither the intermediate 0-byte state nor the withheld ref may be uploaded"
    );
    for upload in provider.uploaded_payloads() {
        let text = String::from_utf8_lossy(&upload.bytes);
        assert!(
            !upload.bytes.is_empty(),
            "empty truncated bytes were uploaded"
        );
        assert!(
            !text.contains(priv_pr_url) && !text.contains(&priv_tid),
            "withheld ref leaked in upload: {text:?}"
        );
    }

    // 3. A file that is genuinely emptied and remains stable still live-syncs as 0 bytes.
    let doc_empty = ws.path().join("genuinely-empty.md");
    fs_err::write(&doc_empty, "# Non-empty\n")?;
    let created_empty = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: pub_tid.clone(),
            operation: "share_create".into(),
            input: Some(json!({
                "provider": "cloud-a",
                "targetKind": "file",
                "targetRef": "genuinely-empty.md",
                "liveSync": true,
            })),
        },
    )
    .await?;
    let share_empty = created_empty["share"]["id"].as_str().unwrap().to_owned();
    core.state.shares.stop_watcher(&share_empty);
    fs_err::write(&doc_empty, "")?;
    assert!(
        sync_live_share(&core, &share_empty).await?,
        "genuinely emptied file that stays stable must still live-sync"
    );
    assert_eq!(provider.updates.lock().last().unwrap().bytes, b"");

    core.state.agent.shutdown();
    Ok(())
}

// ---------------------------------------------------------------------------
// Pictures and paths of the user's computers in shared documents
// ---------------------------------------------------------------------------

async fn share_op(core: &Core, thread_id: &str, operation: &str, input: Value) -> Result<Value> {
    handle(
        core,
        Actor::User,
        Request::Workflow {
            thread_id: thread_id.to_owned(),
            operation: operation.to_owned(),
            input: Some(input),
        },
    )
    .await
}

fn edit_brief(core: &Core, thread: &str, brief: &str, text: &str) -> Result<()> {
    let revision = core.state.store.lock().plan(brief)?["revision"].clone();
    core.state.store.lock().update_brief(
        thread,
        json!({"id": brief, "revision": revision, "text": text}),
    )?;
    Ok(())
}

/// Local pictures and links are left out, and anything else that says whose
/// computer this is stops the upload until the user has confirmed exactly that.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_that_names_the_users_places_waits_for_the_user() -> Result<()> {
    let (root, ws) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Report Thread", ws.path())?;
    let text = format!(
        "![One]({}/one.png) ![Two](shots/two.png) [code](~/code/main.rs)\n",
        ws.path().display()
    );
    let html = "<img src='/Users/someone/a.png'> /etc/fstab\n";
    fs_err::write(ws.path().join("report.md"), &text)?;
    fs_err::write(ws.path().join("page.html"), html)?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({"title": "Report", "summary": "Summary", "text": text}),
    )?;
    let brief = brief["id"].as_str().unwrap();

    // Nothing is left to ask about once the pictures and links are words.
    for (kind, target) in [("brief", brief), ("file", "report.md")] {
        let input = json!({"provider": "cloud-a", "targetKind": kind, "targetRef": target});
        let preview = share_op(&core, &tid, "share_preview", input.clone()).await?;
        assert_eq!(preview["leftOut"][0]["name"], "one.png");
        assert_eq!(preview["leftOut"][1]["alt"], "Two");
        assert_eq!(preview["paths"], json!([]));
        share_op(&core, &tid, "share_create", input).await?;
        let upload = provider.publishes.lock().last().unwrap().clone();
        let sent = String::from_utf8(upload.bytes.clone())?;
        assert_eq!(sent, "\\[Image: One\\] \\[Image: Two\\] code\n");
        let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&upload.bytes));
        assert_eq!(upload.sha256, hash, "a provider checks what it was sent");
    }

    // Any other format is sent as it is, after the user has seen its paths.
    let mut input = json!({"provider": "cloud-a", "targetKind": "file", "targetRef": "page.html"});
    let uploads = provider.upload_count();
    let listed = share_op(&core, &tid, "share_preview", input.clone()).await?["paths"].clone();
    assert_eq!(listed, json!(["/Users/someone/a.png"]));
    for confirmed in [Value::Null, json!([]), json!(["/Users/someone"])] {
        input["confirmedPaths"] = confirmed;
        let refused = share_op(&core, &tid, "share_create", input.clone()).await;
        let refused = format!("{:#}", refused.unwrap_err());
        assert!(refused.contains("/Users/someone/a.png"), "{refused}");
    }
    assert_eq!(provider.upload_count(), uploads);
    input["confirmedPaths"] = listed;
    let share = share_op(&core, &tid, "share_create", input.clone()).await?["share"].clone();
    let sent = provider.publishes.lock().last().unwrap().bytes.clone();
    assert_eq!(sent, html.as_bytes());

    // An update asks only about what is new. A new link asks about everything.
    fs_err::write(ws.path().join("page.html"), format!("{html} D:/more"))?;
    let preview = share_op(&core, &tid, "share_preview", input.clone()).await?;
    assert_eq!(preview["paths"], json!(["/Users/someone/a.png", "D:/more"]));
    input["shareId"] = share["id"].clone();
    let preview = share_op(&core, &tid, "share_preview", input.clone()).await?;
    assert_eq!(preview["paths"], json!(["D:/more"]));
    let update = |paths: &Value| json!({"id": share["id"], "confirmedPaths": paths});
    let refused = share_op(&core, &tid, "share_update", update(&Value::Null)).await;
    assert!(refused.unwrap_err().to_string().contains("D:/more"));
    share_op(&core, &tid, "share_update", update(&preview["paths"])).await?;
    assert_eq!(provider.updates.lock().len(), 1);

    // What a link may say counts for its own document, and until it is revoked.
    let other = json!({
        "provider": "cloud-a", "targetKind": "file", "targetRef": "report.md", "title": "D:/more",
        "shareId": share["id"],
    });
    let preview = share_op(&core, &tid, "share_preview", other).await?;
    assert_eq!(preview["paths"], json!(["D:/more"]));
    let preview = share_op(&core, &tid, "share_preview", input.clone()).await?;
    assert_eq!(preview["paths"], json!([]));
    share_op(&core, &tid, "share_revoke", json!({"id": share["id"]})).await?;
    let preview = share_op(&core, &tid, "share_preview", input).await?;
    assert_eq!(preview["paths"], json!(["/Users/someone/a.png", "D:/more"]));

    // The title is sent too.
    let home = crate::machine::home_dir().unwrap();
    let titled = core.state.store.lock().create_brief(
        &tid,
        json!({"title": format!("Notes on {home}/x"), "summary": "Summary", "text": "Text"}),
    )?;
    let input = json!({"provider": "cloud-a", "targetKind": "brief", "targetRef": titled["id"]});
    let refused = share_op(&core, &tid, "share_create", input).await;
    assert!(refused.unwrap_err().to_string().contains(&home));
    core.state.agent.shutdown();
    Ok(())
}

/// A live link takes edits by itself, but not one that names a new place.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_link_holds_an_edit_that_names_a_new_place() -> Result<()> {
    let (root, ws) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Report Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({"title": "Report", "summary": "Summary", "text": "In /home/someone/Client Alpha"}),
    )?;
    let brief = brief["id"].as_str().unwrap();
    let input = json!({
        "provider": "cloud-a", "targetKind": "brief", "targetRef": brief, "liveSync": true,
        "confirmedPaths": ["/home/someone/Client Alpha"],
    });
    let share = share_op(&core, &tid, "share_create", input).await?["share"].clone();
    let id = share["id"].as_str().unwrap();
    let sent = || {
        let update = provider
            .updates
            .lock()
            .last()
            .map(|update| update.bytes.clone());
        String::from_utf8(update.unwrap_or_default()).unwrap()
    };
    let view = async || -> Result<Value> {
        let target = json!({"targetKind": "brief", "targetRef": brief});
        Ok(share_op(&core, &tid, "share_list", target).await?["shares"][0].clone())
    };

    edit_brief(&core, &tid, brief, "Still in /home/someone/Client Alpha")?;
    sync_live_share(&core, id).await?;
    assert_eq!(sent(), "Still in /home/someone/Client Alpha");

    edit_brief(&core, &tid, brief, "Now in /home/someone/Client Beta")?;
    sync_live_share(&core, id).await?;
    assert_eq!(sent(), "Still in /home/someone/Client Alpha");
    let held = view().await?;
    assert_eq!(held["localChanged"], true);
    let input = json!({
        "provider": "cloud-a", "targetKind": "brief", "targetRef": brief, "shareId": id,
    });
    let preview = share_op(&core, &tid, "share_preview", input).await?;
    assert_eq!(preview["isBehind"], true);
    let reason = held["liveSyncError"].as_str().unwrap();
    assert!(reason.contains("names a place"), "{reason}");
    assert!(!reason.contains("someone"), "{reason}");

    // An earlier version uploads whatever differs from the stored hash.
    let stored: String = core.state.reader.lock().conn.query_row(
        "SELECT sha256 FROM artifact_shares",
        [],
        |row| row.get(0),
    )?;
    let own = <sha2::Sha256 as sha2::Digest>::digest("Now in /home/someone/Client Beta");
    assert_eq!(stored, hex::encode(own));
    // It still waits when looked at again, and only for what was not confirmed.
    sync_live_share(&core, id).await?;
    assert_eq!(view().await?["liveSyncError"], held["liveSyncError"]);
    share_op(&core, &tid, "share_update", json!({"id": id}))
        .await
        .unwrap_err();
    assert_eq!(sent(), "Still in /home/someone/Client Alpha");
    assert_eq!(view().await?["localChanged"], true);

    let confirmed = json!({"id": id, "confirmedPaths": ["/home/someone/Client Beta"]});
    share_op(&core, &tid, "share_update", confirmed).await?;
    assert_eq!(sent(), "Now in /home/someone/Client Beta");
    assert_eq!(view().await?["localChanged"], false);
    assert_eq!(view().await?["liveSyncError"], Value::Null);

    // An edit that takes the place out again needs no one; one that puts it
    // back does.
    edit_brief(&core, &tid, brief, "Nowhere")?;
    sync_live_share(&core, id).await?;
    assert_eq!(sent(), "Nowhere");
    edit_brief(&core, &tid, brief, "Again in /home/someone/Client Beta")?;
    sync_live_share(&core, id).await?;
    assert_eq!(sent(), "Nowhere");
    core.state.agent.shutdown();
    Ok(())
}

/// What was confirmed for a few people is not confirmed for everyone, and the
/// title is checked with the text.
#[tokio::test(flavor = "multi_thread")]
async fn a_wider_audience_and_a_new_title_are_asked_about() -> Result<()> {
    let (root, ws) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Report Thread", ws.path())?;
    fs_err::write(ws.path().join("report.md"), "In /home/someone/a")?;
    let share = |audience: &str, title: &str, confirmed: Value| {
        let input = json!({
            "provider": "cloud-a", "targetKind": "file", "targetRef": "report.md",
            "audienceKind": audience, "title": title, "confirmedPaths": confirmed,
        });
        let (core, tid) = (core.clone(), tid.clone());
        async move { share_op(&core, &tid, "share_create", input).await }
    };
    share("org", "Report", json!(["/home/someone/a"])).await?;
    share("org", "Report", Value::Null).await?;
    let refused = share("anyone_with_link", "Report", Value::Null).await;
    assert!(refused.unwrap_err().to_string().contains("/home/someone/a"));
    let refused = share("org", "~/plans", Value::Null).await;
    assert!(refused.unwrap_err().to_string().contains("~/plans"));
    assert_eq!(provider.upload_count(), 2);

    let input = json!({
        "provider": "cloud-a", "targetKind": "file", "targetRef": "report.md", "title": "~/plans",
    });
    // The list is enough for a wider audience too, also when the window does not
    // know that this document has a link.
    let listed = share_op(&core, &tid, "share_preview", input).await?["paths"].clone();
    assert_eq!(listed, json!(["/home/someone/a", "~/plans"]));
    share("anyone_with_link", "~/plans", listed).await?;
    assert_eq!(provider.upload_count(), 3);
    core.state.agent.shutdown();
    Ok(())
}

/// An agent cannot decide what a link says about the user's computers. It is told
/// before anyone is asked, and again if the document changes after that.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_sends_only_the_places_the_user_confirmed() -> Result<()> {
    let (root, ws) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Report Thread", ws.path())?;
    let brief = core.state.store.lock().create_brief(
        &tid,
        json!({"title": "Report", "summary": "Summary", "text": "In /home/someone/a"}),
    )?;
    let brief = brief["id"].as_str().unwrap();
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&tid)?;
        thread.active_turn = true;
        store.save_thread(&thread)?;
    }
    let call = json!({
        "op": "publish", "provider": "cloud-a", "target_kind": "brief", "target_ref": brief,
        "confirmedPaths": ["/home/someone/a"],
    });
    let publish = || {
        let tool = crate::tools::SHARE_ARTIFACT;
        crate::workflow::execute_in_turn(&core, &tid, tool, call.clone(), None)
    };
    let refusal = || crate::artifact_shares::agent_share_refusal(&core, &tid, &call);

    let refused = refusal().await.unwrap();
    assert!(refused.contains("/home/someone/a"), "{refused}");
    publish().await.unwrap_err();
    assert_eq!(provider.upload_count(), 0);

    // The user shares it themselves, so the agent may update that link.
    let input = json!({
        "provider": "cloud-a", "targetKind": "brief", "targetRef": brief,
        "confirmedPaths": ["/home/someone/a"],
    });
    share_op(&core, &tid, "share_create", input).await?;
    edit_brief(&core, &tid, brief, "Still in /home/someone/a")?;
    assert_eq!(refusal().await, None);
    publish().await?;
    edit_brief(&core, &tid, brief, "In /home/someone/b")?;
    let refused = publish().await.unwrap_err().to_string();
    assert!(refused.contains("/home/someone/b"), "{refused}");
    assert_eq!(provider.upload_count(), 2);
    core.state.agent.shutdown();
    Ok(())
}

/// An earlier version uploads a document as it is whenever the stored hash is
/// not the document's own, so after a rollback it must find them equal.
#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_finds_nothing_to_upload() -> Result<()> {
    let (root, ws) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (core, _events) = make_core(root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    core.state.shares.set_test_providers(vec![provider.clone()]);
    let tid = create_thread(&core, "Report Thread", ws.path())?;
    let text = "![Shot](/home/someone/a.png)\n";
    fs_err::write(ws.path().join("report.md"), text)?;
    let input = json!({"provider": "cloud-a", "targetKind": "file", "targetRef": "report.md"});
    share_op(&core, &tid, "share_create", input.clone()).await?;
    let stored: String = core.state.reader.lock().conn.query_row(
        "SELECT sha256 FROM artifact_shares",
        [],
        |row| row.get(0),
    )?;
    let own = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(text));
    assert_eq!(stored, own);
    let listed = share_op(&core, &tid, "share_list", input).await?;
    assert_eq!(listed["shares"][0]["localChanged"], false);
    core.state.agent.shutdown();
    Ok(())
}

/// The window on one computer asks another what a link would leave out. The
/// answer covers only a document that computer lets it share, and a version
/// without the question is never sent it.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_computer_asks_first_and_the_owner_checks() -> Result<()> {
    let (owner_root, ws) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (owner, _) = make_core(owner_root.path())?;
    let provider = MockShareProvider::new("cloud-a", "Cloud Provider A");
    owner
        .state
        .shares
        .set_test_providers(vec![provider.clone()]);
    let policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from(["private".to_owned()]),
    };
    let shares = crate::link::PEER_ARTIFACT_SHARES.to_owned();
    let preview = crate::link::PEER_SHARE_PREVIEW.to_owned();
    // A computer that sees `owner` as running `capabilities`.
    let linked = |capabilities: Vec<String>| -> Result<_> {
        let root = tempfile::tempdir()?;
        let (hub, _) = make_core(root.path())?;
        let options = |peer_core, capabilities| StubPeerOpts {
            peer_core,
            shared: false,
            state_shared: false,
            connected: true,
            capabilities,
            policy: policy.clone(),
        };
        let (calls, _) = register_stub_peer(
            &hub,
            &owner.state.host,
            "owner-box",
            options(Some(owner.clone()), capabilities),
        )?;
        register_stub_peer(
            &owner,
            &hub.state.host,
            &hub.state.host,
            options(None, vec![shares.clone()]),
        )?;
        Ok((root, hub, calls))
    };

    let tid = create_thread(&owner, "Report Thread", ws.path())?;
    let secret_tid = create_thread(&owner, "Secret Thread", ws.path())?;
    let brief = |thread: &str| {
        owner.state.store.lock().create_brief(
            thread,
            json!({
                "title": "Report",
                "summary": "Summary",
                "text": "![Shot](/etc/shot.png)\n\nSee /Users/someone/work and /etc/fstab",
            }),
        )
    };
    let (open, secret) = (brief(&tid)?, brief(&secret_tid)?);
    owner
        .state
        .store
        .lock()
        .set_flag(&secret_tid, "private", true)?;
    let ask = async |hub: &Core, kind: &str, target: &Value| {
        let input = json!({
            "host": owner.state.host, "provider": "cloud-a", "targetKind": kind, "targetRef": target,
        });
        share_op(hub, &tid, "share_preview", input).await
    };

    // A computer that shares but cannot preview yet is not asked.
    let (_old_root, old, calls) = linked(vec![shares.clone()])?;
    let refused = ask(&old, "brief", &open["id"]).await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("update River Pilot"),
        "{refused:#}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    // Its window cannot list the paths, so the owner refuses and names them.
    let create = async |hub: &Core, confirmed: Value| {
        let input = json!({
            "host": owner.state.host, "provider": "cloud-a", "targetKind": "brief",
            "targetRef": open["id"], "confirmedPaths": confirmed,
        });
        share_op(hub, &tid, "share_create", input).await
    };
    let refused = format!("{:#}", create(&old, Value::Null).await.unwrap_err());
    assert!(refused.contains("/Users/someone/work"), "{refused}");
    assert!(!refused.contains("fstab"), "{refused}");
    assert_eq!(provider.upload_count(), 0);

    let (_hub_root, hub, _) = linked(vec![shares.clone(), preview])?;
    let answer = ask(&hub, "brief", &open["id"]).await?;
    assert_eq!(answer["leftOut"][0]["name"], "shot.png");
    assert_eq!(answer["leftOut"].as_array().unwrap().len(), 1);
    assert_eq!(answer["paths"], json!(["/Users/someone/work"]));
    for (kind, target) in [
        ("brief", &secret["id"]),
        ("file", &json!("/etc/passwd")),
        ("file", &json!("../elsewhere.md")),
    ] {
        let refused = format!("{:#}", ask(&hub, kind, target).await.unwrap_err());
        assert!(!refused.contains("Secret"), "{refused}");
    }
    assert_eq!(provider.upload_count(), 0);
    let share = create(&hub, answer["paths"].clone()).await?["share"].clone();
    assert_eq!(provider.upload_count(), 1);

    // An edit is confirmed from there too, and changes the same link.
    edit_brief(
        &owner,
        &tid,
        open["id"].as_str().unwrap(),
        "In /Users/someone/new",
    )?;
    let update = async |hub: &Core, id: &Value, confirmed: Value| {
        let input = json!({"host": owner.state.host, "id": id, "confirmedPaths": confirmed});
        share_op(hub, &tid, "share_update", input).await
    };
    let new = json!(["/Users/someone/new"]);
    update(&old, &share["id"], new.clone()).await.unwrap_err();
    let refused = update(&hub, &share["id"], json!([])).await.unwrap_err();
    assert!(format!("{refused:#}").contains("/Users/someone/new"));
    assert_eq!(provider.updates.lock().len(), 0);
    let updated = update(&hub, &share["id"], new).await?["share"].clone();
    assert_eq!(updated["url"], share["url"]);
    assert_eq!(provider.updates.lock().len(), 1);

    // What the other computer may not send does not end a link made here.
    let outside = tempfile::tempdir()?;
    fs_err::write(outside.path().join("notes.md"), "One")?;
    let file = json!({
        "provider": "cloud-a", "targetKind": "file", "targetRef": outside.path().join("notes.md"),
    });
    let own = share_op(&owner, &tid, "share_create", file).await?["share"].clone();
    fs_err::write(outside.path().join("notes.md"), "Two")?;
    update(&hub, &own["id"], json!([])).await.unwrap_err();
    let state: String = owner.state.reader.lock().conn.query_row(
        "SELECT state FROM artifact_shares WHERE id = ?1",
        [own["id"].as_str().unwrap()],
        |row| row.get(0),
    )?;
    assert_eq!(state, "active");

    // Nor does it learn what a link it may not see was allowed to name.
    let write = |text: &str| fs_err::write(ws.path().join("own.md"), text);
    write("In /Users/someone/hidden")?;
    let mut file = json!({"provider": "cloud-a", "targetKind": "file", "targetRef": "own.md"});
    let mut unthreaded = file.clone();
    unthreaded["cwd"] = json!(ws.path());
    unthreaded["confirmedPaths"] = json!(["/Users/someone/hidden"]);
    share_op(&owner, "", "share_create", unthreaded).await?;
    let asked = ask(&hub, "file", &json!("own.md")).await?;
    assert_eq!(asked["paths"], json!(["/Users/someone/hidden"]));
    file["host"] = json!(owner.state.host);
    for text in ["In /Users/someone/hidden", "In /Users/someone/other"] {
        write(text)?;
        let refused = share_op(&hub, &tid, "share_create", file.clone()).await;
        let refused = format!("{:#}", refused.unwrap_err());
        assert!(refused.contains("Not available on this host"), "{refused}");
        assert!(!refused.contains("/Users/someone"), "{refused}");
    }
    assert!(crate::link::PEER_ONLY_CAPABILITIES.contains(&crate::link::PEER_SHARE_PREVIEW));

    owner.state.agent.shutdown();
    hub.state.agent.shutdown();
    Ok(())
}
