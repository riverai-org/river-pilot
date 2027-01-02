use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, bail, ensure};
use river_pilot_harness::tools::BoxFuture;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    AudienceKind, DirectoryPeer, DirectoryShare, EXTERNAL_DTO_VERSION, ExternalBrief,
    ExternalCallerIdentity, ExternalContextKind, ExternalReadThreadResponse, ExternalTeamTransport,
    ExternalThreadRecords, ExternalTurnInput, HUMAN_ONLY_APPROVAL_PREFIX, LOCAL_ONLY_FLAG,
    RemoteRoute, SharePermission, ShareTargetKind, TeamDirectory, TeamSharingDb, UpsertShareInput,
    frame_read_brief, frame_read_thread, frame_share_listing, is_human_only_approval_id,
    resolve_external_route, rpcs, set_external_transport,
};
use crate::{
    action::{Action, Actor, dispatch as run_action, on_behalf_permits},
    app::Core,
    delegation::Authority,
    model::Workspace,
    modules::ExtensionModule,
    records::ThreadView,
    session::{self, Request},
    store::Store,
};

impl Store {
    pub fn assign_warp_first(&mut self, id: &str, w: &str) -> Result<Vec<crate::model::Thread>> {
        let (a, g) = super::tool::test_gate();
        self.set_thread_warp_first(id, w, (&a, &g))
    }
    pub fn create_in_with_flags(
        &mut self,
        id: &str,
        t: &str,
        ws: Workspace,
        w: Option<&str>,
        flags: std::collections::BTreeSet<String>,
    ) -> Result<crate::model::Thread> {
        let (a, g) = super::tool::test_gate();
        self.create_with_flags_and_warp(id, t, ws, w.map(|w| (w, (&a, &g))), flags)
    }
    pub fn restore_archives(&mut self, p: &std::path::Path) -> Result<Vec<crate::model::Thread>> {
        let (a, g) = super::tool::test_gate();
        self.restore_archives_authorized(p, (&a, &g))
    }
    pub fn restore_archive(&mut self, p: &std::path::Path) -> Result<crate::model::Thread> {
        let (a, g) = super::tool::test_gate();
        self.restore_archive_authorized(p, (&a, &g))
    }
}

fn arm_test_hook(point: &'static str, key: &str, f: impl FnOnce() + Send + 'static) {
    rpcs::TEST_HOOKS
        .lock()
        .push((point, key.to_owned(), Box::new(f)));
}

fn sample_workspace(dir: &std::path::Path) -> Workspace {
    Workspace {
        cwd: dir.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        remote: None,
        observed_at: "2026-12-16T00:00:00Z".into(),
    }
}

fn create_thread(store: &mut Store, dir: &std::path::Path, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    let ws_dir = dir.join("worktrees").join(&id);
    std::fs::create_dir_all(&ws_dir)?;
    store.create(&id, title, sample_workspace(&ws_dir))?;
    Ok(id)
}

fn mark_active_turn(core: &Core, id: &str) -> Result<()> {
    let store = core.state.store.lock();
    let mut thread = store.thread(id)?;
    thread.active_turn = true;
    store.save_thread(&thread)?;
    Ok(())
}

async fn run_team_share(core: &Core, thread_id: &str, args: Value) -> Result<Value> {
    let epoch = core.state.agent.kill_epoch(thread_id);
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(thread_id)?;
        thread.active_turn = true;
        thread.status = crate::model::Status::Running;
        store.save_thread(&thread)?;
    }
    crate::agent::with_session_for_test(
        thread_id,
        epoch,
        crate::workflow::execute_in_turn(core, thread_id, crate::tools::TEAM_SHARE, args, None),
    )
    .await
}

async fn run_team_share_with_human_decision(
    core: &Core,
    thread_id: &str,
    args: Value,
    allow: bool,
) -> (String, Result<Value>) {
    let c = core.clone();
    let t = thread_id.to_owned();
    let task = tokio::spawn(async move { run_team_share(&c, &t, args).await });
    let req_id = wait_for_pending_approval(core, thread_id).await;
    assert!(is_human_only_approval_id(&req_id));
    let prompt_text = core
        .state
        .store
        .lock()
        .pending_approval(thread_id)
        .expect("pending_approval")
        .expect("approval item")
        .text;
    run_action(
        core,
        Actor::User,
        Action::Approve {
            id: thread_id.to_owned(),
            request: req_id,
            allow,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await
    .expect("approve action");
    let res = task.await.expect("team_share task join");
    (prompt_text, res)
}

async fn wait_for_pending_approval(core: &Core, thread_id: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let mut wake = std::pin::pin!(crate::log::COMMITTED.notified());
        wake.as_mut().enable();
        if let Some(item) = core
            .state
            .store
            .lock()
            .pending_approval(thread_id)
            .expect("pending_approval")
        {
            return item.id;
        }
        tokio::time::timeout_at(deadline, wake)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for pending approval on {thread_id}"));
    }
}

struct TransportGuard(String);
impl Drop for TransportGuard {
    fn drop(&mut self) {
        set_external_transport(Some(self.0.clone()), None);
    }
}

#[derive(Default)]
struct MockTransport {
    sent: Mutex<Vec<(String, String, ExternalContextKind, String)>>,
    reader_lock_probe: Mutex<Option<Core>>,
    reader_free_during_read: Mutex<bool>,
}

impl ExternalTeamTransport for MockTransport {
    fn read_thread<'a>(
        &'a self,
        r: &'a RemoteRoute,
        _v: ThreadView,
        _b: Option<i64>,
    ) -> BoxFuture<'a, Result<ExternalReadThreadResponse>> {
        if let Some(core) = self.reader_lock_probe.lock().unwrap().as_ref() {
            // Proves `read_thread` does NOT hold the SQLite reader lock during async I/O.
            let _reader = core.state.reader.lock();
            *self.reader_free_during_read.lock().unwrap() = true;
        }
        let share_id = r.root_share_id.clone();
        let ver = r.version;
        let obj = r.object_id.clone();
        Box::pin(async move {
            Ok(ExternalReadThreadResponse::Records(ExternalThreadRecords {
                version: EXTERNAL_DTO_VERSION,
                share_id,
                share_set_version: ver,
                truncated: false,
                records: json!({
                    "thread": {
                        "id": obj,
                        "title": "Peer Remote Thread",
                        "status": "idle"
                    }
                }),
            }))
        })
    }

    fn read_brief<'a>(
        &'a self,
        r: &'a RemoteRoute,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<ExternalBrief>>> {
        let tid = r.object_id.clone();
        let share_id = r.root_share_id.clone();
        let share_ver = r.version;
        let bid = id.to_owned();
        Box::pin(async move {
            Ok(Some(ExternalBrief {
                version: EXTERNAL_DTO_VERSION,
                share_id,
                share_set_version: share_ver,
                id: bid,
                thread_id: tid,
                title: "Peer Brief Title".into(),
                summary: "Peer brief summary".into(),
                text: "Peer brief body content".into(),
                revision: 3,
                at: Some("2026-12-16T00:00:00Z".into()),
                truncated: false,
            }))
        })
    }

    fn warp_send<'a>(
        &'a self,
        r: &'a RemoteRoute,
        from: &'a str,
        req: &'a str,
        k: ExternalContextKind,
        text: &'a str,
    ) -> BoxFuture<'a, Result<Value>> {
        self.sent
            .lock()
            .unwrap()
            .push((r.object_id.clone(), from.to_owned(), k, text.to_owned()));
        let req = req.to_owned();
        Box::pin(async move { Ok(json!({"accepted": true, "remoteRequestId": req})) })
    }
}

struct StubDirectory {
    id: &'static str,
    label: &'static str,
    host_filter: String,
    result: Mutex<Option<Result<Vec<DirectoryShare>, String>>>,
}

impl TeamDirectory for StubDirectory {
    fn id(&self) -> &'static str {
        self.id
    }
    fn label(&self) -> &'static str {
        self.label
    }
    fn is_available(&self, core: &Core) -> bool {
        core.state.host == self.host_filter
    }
    fn list_peers<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, Result<Vec<DirectoryPeer>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn list_shares<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, Result<Vec<DirectoryShare>>> {
        let out = self.result.lock().unwrap().clone();
        Box::pin(async move {
            match out {
                Some(Ok(list)) => Ok(list),
                Some(Err(msg)) => bail!("{msg}"),
                None => Ok(Vec::new()),
            }
        })
    }
}

struct StubDirectoryModule {
    id: &'static str,
    dirs: Vec<Arc<dyn TeamDirectory>>,
}

impl ExtensionModule for StubDirectoryModule {
    fn id(&self) -> &'static str {
        self.id
    }
    fn team_directories(&self) -> Vec<Arc<dyn TeamDirectory>> {
        self.dirs.clone()
    }
}

fn enable_hosted_stub(core: &Core, id: &'static str) -> Result<()> {
    core.state
        .config
        .lock()
        .team_sharing
        .hosted_directory_enabled = true;
    crate::modules::register(Arc::new(StubDirectoryModule {
        id,
        dirs: vec![Arc::new(StubDirectory {
            id,
            label: "Test Hosted Directory",
            host_filter: core.state.host.clone(),
            result: Mutex::new(Some(Ok(Vec::new()))),
        })],
    }))?;
    Ok(())
}

#[tokio::test]
async fn team_share_tool_registration_actions_widening_and_delegate_cap() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    enable_hosted_stub(&core, "test-team-share-reg-dir")?;
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "Normal Thread")?;
    let delegate_tid = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "Acts For Me Thread",
    )?;
    core.state.store.lock().set_delegate(&delegate_tid, true)?;
    let local_only_tid = create_thread(&mut core.state.store.lock(), dir.path(), "Secret Thread")?;
    run_action(
        &core,
        Actor::User,
        Action::SetFlag {
            id: local_only_tid.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: true,
        },
    )
    .await?;

    // Registered in core tool definitions + specs + workflow::agent_may/REPLAY, NOT a modules::tool plugin, and NOT in external allowlist.
    assert!(crate::tools::definition(crate::tools::TEAM_SHARE).is_ok());
    assert!(crate::workflow::agent_may(crate::tools::TEAM_SHARE));
    assert_eq!(
        crate::workflow::replay(crate::tools::TEAM_SHARE),
        Some(crate::session::Replay::Unsafe)
    );
    assert!(crate::modules::tool(crate::tools::TEAM_SHARE).is_none());
    assert!(
        crate::tools::specs(
            false,
            false,
            crate::memory::Participation::default(),
            false,
            false
        )
        .iter()
        .any(|s| s.name == crate::tools::TEAM_SHARE)
    );
    assert!(!super::is_external_team_tool_allowed(
        crate::tools::TEAM_SHARE
    ));

    // 1. Agent-initiated read-only Emails share MUST prompt with plain copy naming the thread
    //    and recipients; refusing creates nothing (and keeps user_version == 2); approving succeeds.
    let (denied_prompt, denied_res) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": tid,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
        false,
    )
    .await;
    assert!(
        denied_prompt.contains("Normal Thread") && denied_prompt.contains("alice@example.com"),
        "approval prompt must name thread and recipients plainly: {denied_prompt}"
    );
    assert!(denied_res.is_err(), "declined read share must fail");
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .map(|db| db.get_share_by_target(ShareTargetKind::Thread, &tid))
            .transpose()?
            .flatten()
            .is_none(),
        "declined read share must create nothing"
    );
    let (approved_prompt, res) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": tid,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
        true,
    )
    .await;
    let res = res?;
    assert!(
        approved_prompt.contains("Normal Thread") && approved_prompt.contains("alice@example.com")
    );
    let share_id = res["share"]["id"].as_str().expect("share id").to_owned();
    assert_eq!(res["share"]["permission"], "read");

    // 1b. Adding a new read recipient MUST also prompt; declining leaves ACL unchanged; approving adds it.
    let (add_denied_prompt, add_denied_res) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "acl": [
                {"kind": "email", "id": "alice@example.com"},
                {"kind": "email", "id": "bob@example.com"}
            ]
        }),
        false,
    )
    .await;
    assert!(
        add_denied_prompt.contains("Normal Thread")
            && add_denied_prompt.contains("bob@example.com"),
        "adding a read recipient must name thread and new recipient: {add_denied_prompt}"
    );
    assert!(add_denied_res.is_err());
    assert_eq!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .expect("db")
            .get_share(&share_id)?
            .expect("share")
            .acl
            .len(),
        1,
        "declined ACL addition must leave existing recipients unchanged"
    );
    let (_, add_ok) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "acl": [
                {"kind": "email", "id": "alice@example.com"},
                {"kind": "email", "id": "bob@example.com"}
            ]
        }),
        true,
    )
    .await;
    assert_eq!(add_ok?["share"]["acl"].as_array().unwrap().len(), 2);

    // 1c. Narrowing back to [alice@example.com] requires NO human prompt.
    let narrowed_read = run_team_share(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
    )
    .await?;
    assert_eq!(narrowed_read["share"]["acl"].as_array().unwrap().len(), 1);

    // 1c2. Adding a new host to `host_ids` widens which owner daemon endpoints the Coordinator
    //      exposes (`pilot_team.rs:1358`), so it MUST prompt; declining keeps host_ids unchanged;
    //      approving adds it; narrowing host_ids back needs NO prompt.
    let (host_denied_prompt, host_denied_res) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "host_ids": [core.state.host, "host-mac-unshared"]
        }),
        false,
    )
    .await;
    assert!(
        host_denied_prompt.contains("host-mac-unshared"),
        "host_ids widening prompt must surface the new host ID: {host_denied_prompt}"
    );
    assert!(host_denied_res.is_err());
    assert_eq!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .expect("db")
            .get_share(&share_id)?
            .expect("share")
            .host_ids,
        vec![core.state.host.clone()],
        "declined host_ids addition must leave host_ids unchanged"
    );
    let (_, host_ok) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "host_ids": [core.state.host, "host-mac-unshared"]
        }),
        true,
    )
    .await;
    assert_eq!(host_ok?["share"]["hostIds"].as_array().unwrap().len(), 2);
    // Narrow to ONLY the remote host (excluding local host) — no prompt needed.
    let remote_only = run_team_share(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "host_ids": ["host-mac-unshared"]
        }),
    )
    .await?;
    assert_eq!(
        remote_only["share"]["hostIds"],
        json!(["host-mac-unshared"])
    );
    // Passing `host_ids: []` defaults to `[core.state.host]` BEFORE the widening check,
    // so adding the previously excluded local host MUST prompt and leave `["host-mac-unshared"]`
    // unchanged when declined!
    let (empty_host_prompt, empty_host_denied) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "host_ids": []
        }),
        false,
    )
    .await;
    assert!(
        empty_host_prompt.contains(&core.state.host),
        "empty host_ids default expansion must prompt with local host ID: {empty_host_prompt}"
    );
    assert!(empty_host_denied.is_err());
    assert_eq!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .expect("db")
            .get_share(&share_id)?
            .expect("share")
            .host_ids,
        vec!["host-mac-unshared".to_owned()],
        "declined empty host_ids update must not re-add excluded local host"
    );
    let (_, empty_host_ok) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "update",
            "id": share_id,
            "host_ids": []
        }),
        true,
    )
    .await;
    assert_eq!(
        empty_host_ok?["share"]["hostIds"],
        json!([core.state.host.clone()])
    );

    // 1d. Agent-initiated read-only Peers share (on a warp) MUST also prompt and create nothing if declined.
    let peer_warp = core.state.store.lock().create_warp("Peer Read Warp")?.id;
    let (peer_prompt, peer_denied) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "share",
            "target_kind": "warp",
            "target_id": peer_warp,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "peer99@example.com"}]
        }),
        false,
    )
    .await;
    assert!(
        peer_prompt.contains("Peer Read Warp") && peer_prompt.contains("peer99@example.com"),
        "emails warp prompt must name warp and recipient: {peer_prompt}"
    );
    assert!(peer_denied.is_err());
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .expect("db")
            .get_share_by_target(ShareTargetKind::Warp, &peer_warp)?
            .is_none(),
        "declined peers warp share must create nothing"
    );

    // 2. Delegate = true thread hard-capped to Read (Write refused, Read allowed with human approval).
    let err = run_team_share(
        &core,
        &tid,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": delegate_tid,
            "audience_kind": "emails",
            "permission": "write",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
    )
    .await
    .expect_err("delegate thread must refuse Write");
    assert!(err.to_string().contains("read-only"));

    let (_, ok_del) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": delegate_tid,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
        true,
    )
    .await;
    let ok_del = ok_del?;
    assert_eq!(ok_del["share"]["permission"], "read");

    // 3. local_only thread refused.
    assert!(
        run_team_share(
            &core,
            &tid,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": local_only_tid,
                "audience_kind": "emails",
                "permission": "read"
            }),
        )
        .await
        .is_err()
    );

    // 4. Widening to Company (org) or Write requires HUMAN-ONLY approval, explicitly blocking on_behalf_permits.
    let core_task = core.clone();
    let tid_task = tid.clone();
    let share_id_task = share_id.clone();
    let widen_task = tokio::spawn(async move {
        run_team_share(
            &core_task,
            &tid_task,
            json!({
                "op": "update",
                "id": share_id_task,
                "audience_kind": "company",
                "permission": "write"
            }),
        )
        .await
    });

    let pending_req = wait_for_pending_approval(&core, &tid).await;
    assert!(is_human_only_approval_id(&pending_req));
    assert!(pending_req.contains(HUMAN_ONLY_APPROVAL_PREFIX));

    // Acting-for-user agent MUST NOT be permitted by on_behalf_permits or action::dispatch!
    let approve_action = Action::Approve {
        id: tid.clone(),
        request: pending_req.clone(),
        allow: true,
        for_thread: false,
        answers: Default::default(),
    };
    assert!(!on_behalf_permits(Authority::ActsForUser, &approve_action));
    assert!(!on_behalf_permits(Authority::Parent, &approve_action));
    assert!(
        run_action(
            &core,
            Actor::OnBehalf {
                agent: delegate_tid.clone(),
                authority: Authority::ActsForUser,
            },
            approve_action.clone(),
        )
        .await
        .is_err()
    );

    // Human user approval succeeds and completes the widening update.
    run_action(&core, Actor::User, approve_action).await?;
    let updated = widen_task.await??;
    assert_eq!(updated["share"]["audienceKind"], "org");
    assert_eq!(updated["share"]["permission"], "write");

    // 5. pause_writes(true) requires NO approval; pause_writes(false) on Write requires human approval.
    let paused = run_team_share(
        &core,
        &tid,
        json!({"op": "pause_writes", "id": share_id, "paused": true}),
    )
    .await?;
    assert_eq!(paused["share"]["writesPaused"], true);

    let core_task2 = core.clone();
    let tid_task2 = tid.clone();
    let share_id_task2 = share_id.clone();
    let resume_task = tokio::spawn(async move {
        run_team_share(
            &core_task2,
            &tid_task2,
            json!({"op": "pause_writes", "id": share_id_task2, "paused": false}),
        )
        .await
    });
    let resume_req = wait_for_pending_approval(&core, &tid).await;
    assert!(is_human_only_approval_id(&resume_req));
    // Decline as human -> must stay paused!
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: tid.clone(),
            request: resume_req,
            allow: false,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assert!(resume_task.await?.is_err());

    // 6. Revoke requires NO approval.
    let rev = run_team_share(&core, &tid, json!({"op": "revoke", "id": share_id})).await?;
    assert_eq!(rev["revoked"]["targetId"], tid);
    Ok(())
}

#[tokio::test]
async fn team_share_list_filters_frames_and_reports_unreachable_peers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "My Local Thread")?;

    let dir_ok = Arc::new(StubDirectory {
        id: "test-dir-ok",
        label: "Reachable Peer Directory",
        host_filter: core.state.host.clone(),
        result: Mutex::new(Some(Ok(vec![
            DirectoryShare {
                share_id: "peer-share-1".into(),
                owner_id: "alice@company.com".into(),
                target_kind: ShareTargetKind::Thread,
                target_id: "alice-thread-99".into(),
                title: "Q4 Checkout Incident".into(),
                summary: Some("Root cause analysis and rollback plan".into()),
                audience_kind: Some(AudienceKind::Emails),
                host_ids: vec!["host-alice".into()],
                permission: SharePermission::Read,
                version: 2,
            },
            DirectoryShare {
                share_id: "peer-share-2".into(),
                owner_id: "bob@company.com".into(),
                target_kind: ShareTargetKind::Warp,
                target_id: "bob-warp-7".into(),
                title: "Company Infra Roadmap".into(),
                summary: Some("Annual cluster capacity".into()),
                audience_kind: Some(AudienceKind::Org),
                host_ids: vec!["host-bob".into()],
                permission: SharePermission::Write,
                version: 4,
            },
        ]))),
    });
    crate::modules::register(Arc::new(StubDirectoryModule {
        id: "test-team-share-list-dirs",
        dirs: vec![
            dir_ok.clone(),
            Arc::new(StubDirectory {
                id: "test-dir-offline",
                label: "Offline Peer Directory",
                host_filter: core.state.host.clone(),
                result: Mutex::new(Some(Err("peer dial timed out".into()))),
            }),
        ],
    }))?;
    core.state
        .config
        .lock()
        .team_sharing
        .hosted_directory_enabled = true;

    let (_, _) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": tid,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
        true,
    )
    .await;

    // Full list reports both local + remote framed listings (with zero raw remote fields) AND unreachableDirectories!
    let list = run_team_share(&core, &tid, json!({"op": "list"})).await?;
    assert_eq!(list["shares"].as_array().unwrap().len(), 3);
    let unreachable = list["unreachableDirectories"].as_array().unwrap();
    assert_eq!(unreachable.len(), 1);
    assert_eq!(unreachable[0]["directoryId"], "test-dir-offline");
    assert!(
        unreachable[0]["error"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
    let ext_item = list["shares"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["external"] == true)
        .expect("framed external listing");
    assert!(
        ext_item.get("share").is_none(),
        "raw DirectoryShare must never leak outside framedListing"
    );
    let framed = ext_item["framedListing"].as_str().unwrap();
    assert!(framed.contains("<external-team-context kind=\"share_listing\""));
    assert!(framed.contains("Q4 Checkout Incident"));

    // Filter by query matching title/summary (both local and remote), owner, scope=direct/company, and limit.
    let by_local_title = run_team_share(
        &core,
        &tid,
        json!({"op": "list", "query": "My Local Thread"}),
    )
    .await?;
    assert_eq!(by_local_title["shares"].as_array().unwrap().len(), 1);

    let by_remote_summary = run_team_share(
        &core,
        &tid,
        json!({"op": "list", "owner": "alice", "query": "rollback plan", "limit": 1}),
    )
    .await?;
    assert_eq!(by_remote_summary["shares"].as_array().unwrap().len(), 1);
    assert_eq!(by_remote_summary["truncated"], false);

    // Owner substring "e" must NOT falsely match local "me <host>" shares!
    let bad_owner = run_team_share(
        &core,
        &tid,
        json!({"op": "list", "scope": "mine", "owner": "e"}),
    )
    .await?;
    assert!(bad_owner["shares"].as_array().unwrap().is_empty());

    // scope=direct returns ONLY direct shares (emails/peers); scope=company returns ONLY org shares.
    let direct = run_team_share(&core, &tid, json!({"op": "list", "scope": "direct"})).await?;
    assert_eq!(direct["shares"].as_array().unwrap().len(), 1);
    assert!(
        direct["shares"][0]["framedListing"]
            .as_str()
            .unwrap()
            .contains("peer-share-1")
    );
    let company = run_team_share(&core, &tid, json!({"op": "list", "scope": "company"})).await?;
    assert_eq!(company["shares"].as_array().unwrap().len(), 1);
    assert!(
        company["shares"][0]["framedListing"]
            .as_str()
            .unwrap()
            .contains("peer-share-2")
    );

    // Scope = mine excludes remote shares and does not fail on offline directories.
    let mine = run_team_share(&core, &tid, json!({"op": "list", "scope": "mine"})).await?;
    assert_eq!(mine["shares"].as_array().unwrap().len(), 1);
    assert!(
        mine["unreachableDirectories"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // owner: "me" (case-insensitive) returns ONLY local shares and never matches `megan@example.com`.
    dir_ok
        .result
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .as_mut()
        .unwrap()
        .push(DirectoryShare {
            share_id: "peer-share-megan".into(),
            owner_id: "megan@example.com".into(),
            target_kind: ShareTargetKind::Thread,
            target_id: "megan-thread-1".into(),
            title: "Megan Design Notes".into(),
            summary: None,
            audience_kind: Some(AudienceKind::Emails),
            host_ids: vec!["host-megan".into()],
            permission: SharePermission::Read,
            version: 1,
        });
    for owner_me in ["me", "ME"] {
        let me_only = run_team_share(&core, &tid, json!({"op": "list", "owner": owner_me})).await?;
        let arr = me_only["shares"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr[0].get("external").is_none());
        assert!(
            me_only["unreachableDirectories"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    let megan = run_team_share(&core, &tid, json!({"op": "list", "owner": "megan"})).await?;
    assert_eq!(megan["shares"].as_array().unwrap().len(), 1);
    assert!(
        megan["shares"][0]["framedListing"]
            .as_str()
            .unwrap()
            .contains("megan@example.com")
    );
    Ok(())
}

#[tokio::test]
async fn session_rpcs_are_actor_user_only_and_withheld_from_shared_daemon() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "RPC Thread")?;
    let del_tid = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "Delegate RPC Thread",
    )?;
    core.state.store.lock().set_delegate(&del_tid, true)?;

    // Capability requirement check for every team-sharing RPC.
    for method in rpcs::METHODS {
        let req = Request::Backend {
            method: (*method).to_owned(),
            params: json!({}),
        };
        assert_eq!(req.requires(), Some(crate::link::TEAM_SHARING_MANAGEMENT));
    }

    // Non-User actors MUST be rejected for every RPC.
    for bad_actor in [
        Actor::Agent(tid.clone()),
        Actor::Peer("peer-1".into()),
        Actor::RemoteControl,
        Actor::OnBehalf {
            agent: del_tid.clone(),
            authority: Authority::ActsForUser,
        },
    ] {
        for method in rpcs::METHODS {
            assert!(
                session::handle(
                    &core,
                    bad_actor.clone(),
                    Request::Backend {
                        method: (*method).to_owned(),
                        params: json!({}),
                    },
                )
                .await
                .is_err(),
                "{method} must reject {bad_actor:?}"
            );
        }
    }

    // shared_client = true MUST be rejected.
    assert!(
        rpcs::handle(&core, &Actor::User, true, "team.shares.list", json!({}))
            .await
            .is_err()
    );

    // shared_daemon.enabled = true MUST be rejected.
    core.state.config.lock().shared_daemon.enabled = true;
    assert!(
        session::handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "team.shares.list".into(),
                params: json!({}),
            },
        )
        .await
        .is_err()
    );
    core.state.config.lock().shared_daemon.enabled = false;

    // Actor::User full CRUD + delegate cap + set_local_only revocation.
    assert!(
        session::handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "team.share.upsert".into(),
                params: json!({
                    "targetKind": "thread",
                    "targetId": del_tid,
                    "audienceKind": "org",
                    "permission": "write"
                }),
            },
        )
        .await
        .is_err()
    );

    let up = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "thread",
                "targetId": tid,
                "audienceKind": "org",
                "permission": "write"
            }),
        },
    )
    .await?;
    let sid = up["share"]["id"].as_str().unwrap().to_owned();

    let listed = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.shares.list".into(),
            params: Value::Null,
        },
    )
    .await?;
    assert_eq!(listed["shares"].as_array().unwrap().len(), 1);

    let paused = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.pause_writes".into(),
            params: json!({"id": sid, "paused": true}),
        },
    )
    .await?;
    assert_eq!(paused["share"]["writesPaused"], true);

    // team.thread.set_local_only revokes the active direct thread share and blocks re-sharing!
    let flagged = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.thread.set_local_only".into(),
            params: json!({"threadId": tid, "localOnly": true}),
        },
    )
    .await?;
    assert!(
        flagged["flags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == LOCAL_ONLY_FLAG)
    );
    let after_flag = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.shares.list".into(),
            params: json!({}),
        },
    )
    .await?;
    assert!(after_flag["shares"].as_array().unwrap().is_empty());

    // Re-sharing a local_only thread fails.
    assert!(
        session::handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "team.share.upsert".into(),
                params: json!({
                    "targetKind": "thread",
                    "targetId": tid,
                    "audienceKind": "emails",
                    "permission": "read"
                }),
            },
        )
        .await
        .is_err()
    );

    // Explicit revoke on an active share works too.
    let tid2 = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "Second RPC Thread",
    )?;
    let up2 = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "thread",
                "targetId": tid2,
                "audienceKind": "emails",
                "permission": "read",
                "acl": [{"kind": "email", "id": "alice@example.com"}]
            }),
        },
    )
    .await?;
    let sid2 = up2["share"]["id"].as_str().unwrap().to_owned();
    let rev = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.revoke".into(),
            params: json!({"id": sid2}),
        },
    )
    .await?;
    assert_eq!(rev["revoked"]["targetId"], tid2);
    Ok(())
}

#[tokio::test]
async fn warp_assign_and_spawn_widening_gate_respects_exclusions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let warp_id = {
        let mut st = core.state.store.lock();
        st.create_warp("Shared Warp")?.id
    };
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Caller")?;
    let normal = create_thread(&mut core.state.store.lock(), dir.path(), "Normal Thread")?;
    let local_only = create_thread(&mut core.state.store.lock(), dir.path(), "Local Only")?;
    run_action(
        &core,
        Actor::User,
        Action::SetFlag {
            id: local_only.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: true,
        },
    )
    .await?;

    // Share the warp actively.
    TeamSharingDb::open(dir.path(), &core.state.host)?.upsert_share(UpsertShareInput {
        id: Some("warp-share-1".into()),
        target_kind: ShareTargetKind::Warp,
        target_id: warp_id.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: Vec::new(),
    })?;
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .unwrap()
            .get_share_by_target(ShareTargetKind::Warp, &warp_id)?
            .is_some()
    );

    // 1. Moving a local_only thread into the shared warp does NOT widen -> NO approval prompt!
    crate::warps::execute(
        &core,
        &caller,
        json!({"op": "assign", "thread": local_only, "warp": warp_id}),
    )
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&local_only)?.warp.as_deref(),
        Some(warp_id.as_str())
    );

    // 2. Moving a non-excluded thread into the shared warp prompts for human-only approval.
    let c1 = core.clone();
    let caller1 = caller.clone();
    let normal1 = normal.clone();
    let wid1 = warp_id.clone();
    let assign_task = tokio::spawn(async move {
        crate::warps::execute(
            &c1,
            &caller1,
            json!({"op": "assign", "thread": normal1, "warp": wid1}),
        )
        .await
    });
    let req = wait_for_pending_approval(&core, &caller).await;
    assert!(is_human_only_approval_id(&req));
    // Decline -> warp unchanged!
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req,
            allow: false,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assert!(assign_task.await?.is_err());
    assert_eq!(core.state.store.lock().thread(&normal)?.warp, None);

    // Approve -> thread moves into shared warp!
    let c2 = core.clone();
    let caller2 = caller.clone();
    let normal2 = normal.clone();
    let wid2 = warp_id.clone();
    let assign_task2 = tokio::spawn(async move {
        crate::warps::execute(
            &c2,
            &caller2,
            json!({"op": "assign", "thread": normal2, "warp": wid2}),
        )
        .await
    });
    let req2 = wait_for_pending_approval(&core, &caller).await;
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req2,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assign_task2.await??;
    assert_eq!(
        core.state.store.lock().thread(&normal)?.warp.as_deref(),
        Some(warp_id.as_str())
    );

    // 3. Spawning from a non-excluded parent inside the shared warp prompts for human-only approval.
    let c3 = core.clone();
    let parent3 = normal.clone();
    let spawn_task = tokio::spawn(async move {
        crate::warps::execute(
            &c3,
            &parent3,
            json!({"op": "spawn", "title": "New Child", "prompt": "do work"}),
        )
        .await
    });
    let req3 = wait_for_pending_approval(&core, &normal).await;
    assert!(is_human_only_approval_id(&req3));
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: normal.clone(),
            request: req3,
            allow: false,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assert!(spawn_task.await?.is_err());

    // 4. Spawning from a local_only parent inside the shared warp inherits local_only -> NO widening prompt!
    let local_parent = core.state.store.lock().thread(&local_only)?;
    let local_spawn_ok = crate::team_sharing::tool::gate_warp_spawn(
        &core,
        &warp_id,
        "Local Child",
        &local_parent,
        None,
    )
    .await?;
    assert_eq!(
        local_spawn_ok,
        crate::team_sharing::tool::WarpWriteAuth::unshared_only()
    );
    Ok(())
}

#[tokio::test]
async fn external_routing_and_framing_for_read_thread_read_brief_and_warp_send() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Local Reader")?;
    let now = chrono::Utc::now().timestamp_millis();

    let mut db = TeamSharingDb::open(dir.path(), &core.state.host)?;
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-alice-1".into(),
        version: 5,
        object_kind: "thread".into(),
        object_id: "remote-thread-42".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-alice-1".into(),
        version: 5,
        object_kind: "brief".into(),
        object_id: "remote-brief-99".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;
    // Expired route must NOT resolve.
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-expired".into(),
        version: 9,
        object_kind: "thread".into(),
        object_id: "expired-thread-1".into(),
        owner_id: "bob@company.com".into(),
        host_id: "host-bob".into(),
        expires_at_ms: now - 1_000,
    })?;

    assert!(resolve_external_route(dir.path(), "thread", "remote-thread-42")?.is_some());
    assert!(resolve_external_route(dir.path(), "brief", "remote-brief-99")?.is_some());
    assert!(resolve_external_route(dir.path(), "thread", "expired-thread-1")?.is_none());

    let transport = Arc::new(MockTransport::default());
    *transport.reader_lock_probe.lock().unwrap() = Some(core.clone());
    let _guard = TransportGuard(core.state.host.clone());
    set_external_transport(Some(core.state.host.clone()), Some(transport.clone()));

    // 1. Async workflow::execute("details") resolves remote thread BEFORE reader snapshot without holding reader lock or leaking unframed peerId/shareId!
    mark_active_turn(&core, &caller)?;
    let out = crate::workflow::execute(
        &core,
        &caller,
        "details",
        json!({"id": "remote-thread-42", "view": "records"}),
        true,
    )
    .await?;
    assert!(*transport.reader_free_during_read.lock().unwrap());
    assert_eq!(out["external"], true);
    assert!(out.get("peerId").is_none());
    assert!(out.get("shareId").is_none());
    let ctx = out["context"].as_str().unwrap();
    assert!(ctx.contains("<external-team-context kind=\"read_thread\""));
    assert!(ctx.contains("alice@company.com"));
    assert!(ctx.contains("Peer Remote Thread"));

    // 2. briefs::read_for resolves remote brief BEFORE "No brief" and keeps ALL remote fields inside context!
    let brief_out =
        crate::briefs::read_for(&core, Some(&caller), json!({"id": "remote-brief-99"})).await?;
    assert_eq!(brief_out["external"], true);
    assert!(brief_out.get("peerId").is_none());
    assert!(brief_out.get("shareId").is_none());
    assert!(brief_out.get("id").is_none());
    let bctx = brief_out["context"].as_str().unwrap();
    assert!(bctx.contains("<external-team-context kind=\"read_brief\""));
    assert!(bctx.contains("remote-brief-99"));
    assert!(bctx.contains("Peer brief body content"));

    // 3. warp(op="send") resolves remote thread BEFORE local lookup for request & message, frames delivery, and rejects progress.
    let send_out = crate::warps::execute(
        &core,
        &caller,
        json!({
            "op": "send",
            "thread": "remote-thread-42",
            "kind": "request",
            "text": "Please check the CI failure"
        }),
    )
    .await?;
    assert_eq!(send_out["external"], true);
    assert!(send_out["requestId"].as_str().is_some());
    assert!(send_out.get("peerId").is_none());
    assert!(send_out.get("delivery").is_none());
    let sctx = send_out["context"].as_str().unwrap();
    assert!(sctx.contains("<external-team-context kind=\"reply\""));
    assert!(sctx.contains("alice@company.com"));
    assert!(sctx.contains("accepted"));
    assert_eq!(transport.sent.lock().unwrap().len(), 1);
    assert_eq!(
        transport.sent.lock().unwrap()[0].2,
        ExternalContextKind::Request
    );

    assert!(
        crate::warps::execute(
            &core,
            &caller,
            json!({
                "op": "send",
                "thread": "remote-thread-42",
                "kind": "progress",
                "text": "not allowed"
            }),
        )
        .await
        .is_err()
    );

    // 4. Production framing helpers wrap share listings, threads, and briefs cleanly.
    let listing = frame_share_listing(&DirectoryShare {
        share_id: "share-1".into(),
        owner_id: "alice@company.com".into(),
        target_kind: ShareTargetKind::Thread,
        target_id: "t1".into(),
        title: "Q4 Launch".into(),
        summary: Some("Status and open blockers".into()),
        audience_kind: Some(AudienceKind::Emails),
        host_ids: vec!["host-alice".into()],
        permission: SharePermission::Read,
        version: 1,
    })?;
    assert!(listing.contains("<external-team-context kind=\"share_listing\""));
    assert!(listing.contains("Q4 Launch"));
    assert!(listing.contains("Status and open blockers"));

    let rt = frame_read_thread(
        "alice@company.com",
        "share-1",
        &ExternalReadThreadResponse::Records(ExternalThreadRecords {
            version: EXTERNAL_DTO_VERSION,
            share_id: "share-1".into(),
            share_set_version: 1,
            truncated: false,
            records: json!({"thread": {"id": "t1", "title": "T"}}),
        }),
    )?;
    assert!(
        rt["context"]
            .as_str()
            .unwrap()
            .contains("<external-team-context kind=\"read_thread\"")
    );

    let rb = frame_read_brief(
        "alice@company.com",
        "share-1",
        &ExternalBrief {
            version: EXTERNAL_DTO_VERSION,
            share_id: "share-1".into(),
            share_set_version: 1,
            id: "b1".into(),
            thread_id: "t1".into(),
            title: "B".into(),
            summary: "S".into(),
            text: "Body".into(),
            revision: 1,
            at: Some("2026-12-16T00:00:00Z".into()),
            truncated: false,
        },
    )?;
    assert!(
        rb["context"]
            .as_str()
            .unwrap()
            .contains("<external-team-context kind=\"read_brief\"")
    );

    Ok(())
}

#[tokio::test]
async fn p1_move_thread_on_behalf_and_delegate_plan_enforce_shared_warp_gate() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let warp_id = core.state.store.lock().create_warp("Shared Warp")?.id;
    let acts_for = create_thread(&mut core.state.store.lock(), dir.path(), "Acts For User")?;
    core.state.store.lock().set_delegate(&acts_for, true)?;
    let normal = create_thread(&mut core.state.store.lock(), dir.path(), "Normal Thread")?;
    let local_only = create_thread(&mut core.state.store.lock(), dir.path(), "Local Only")?;
    run_action(
        &core,
        Actor::User,
        Action::SetFlag {
            id: local_only.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: true,
        },
    )
    .await?;

    TeamSharingDb::open(dir.path(), &core.state.host)?.upsert_share(UpsertShareInput {
        id: Some("ws-p1".into()),
        target_kind: ShareTargetKind::Warp,
        target_id: warp_id.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Write,
        writes_paused: false,
        acl: Vec::new(),
    })?;

    // Even when sharing is temporarily Off, OnBehalf MoveThread into an actively shared warp MUST be refused!
    core.state.config.lock().team_sharing.iroh_enabled = Some(false);
    let err = run_action(
        &core,
        Actor::OnBehalf {
            agent: acts_for.clone(),
            authority: Authority::ActsForUser,
        },
        Action::MoveThread {
            id: normal.clone(),
            position: 0,
            warp: Some(warp_id.clone()),
            raise_only: false,
        },
    )
    .await
    .expect_err("OnBehalf MoveThread into shared warp must be refused even when sharing is Off");
    assert!(err.to_string().contains("shared warp"));
    assert_eq!(core.state.store.lock().thread(&normal)?.warp, None);

    // OnBehalf moving a local_only thread into the shared warp does not widen -> allowed!
    run_action(
        &core,
        Actor::OnBehalf {
            agent: acts_for.clone(),
            authority: Authority::ActsForUser,
        },
        Action::MoveThread {
            id: local_only.clone(),
            position: 0,
            warp: Some(warp_id.clone()),
            raise_only: false,
        },
    )
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&local_only)?.warp.as_deref(),
        Some(warp_id.as_str())
    );

    // Actor::User MoveThread into the shared warp succeeds, and pure OnBehalf reorder inside the same warp succeeds.
    run_action(
        &core,
        Actor::User,
        Action::MoveThread {
            id: normal.clone(),
            position: 0,
            warp: Some(warp_id.clone()),
            raise_only: false,
        },
    )
    .await?;
    run_action(
        &core,
        Actor::OnBehalf {
            agent: acts_for.clone(),
            authority: Authority::ActsForUser,
        },
        Action::MoveThread {
            id: normal.clone(),
            position: 1,
            warp: Some(warp_id.clone()),
            raise_only: false,
        },
    )
    .await?;

    // Delegating a plan from a non-excluded thread inside the shared warp prompts for human-only approval (even with sharing Off)!
    let plan_res = crate::workflow::execute(
        &core,
        &normal,
        "create_plan",
        json!({
            "name": "Shared Plan",
            "overview": "overview",
            "plan": "step 1"
        }),
        false,
    )
    .await?;
    let plan_id = plan_res["id"].as_str().unwrap().to_owned();
    let plan_rev = plan_res["revision"].as_u64().unwrap();

    let c1 = core.clone();
    let n1 = normal.clone();
    let p1 = plan_id.clone();
    let del_decline = tokio::spawn(async move {
        crate::workflow::execute(
            &c1,
            &n1,
            "delegate",
            json!({
                "plan": p1,
                "revision": plan_rev,
                "prompt": "implement step 1"
            }),
            false,
        )
        .await
    });
    let req_del = wait_for_pending_approval(&core, &normal).await;
    assert!(is_human_only_approval_id(&req_del));
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: normal.clone(),
            request: req_del,
            allow: false,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assert!(del_decline.await?.is_err());

    // Approving lets delegate succeed!
    let c2 = core.clone();
    let n2 = normal.clone();
    let p2 = plan_id.clone();
    let del_approve = tokio::spawn(async move {
        crate::workflow::execute(
            &c2,
            &n2,
            "delegate",
            json!({
                "plan": p2,
                "revision": plan_rev,
                "prompt": "implement step 1"
            }),
            false,
        )
        .await
    });
    let req_del2 = wait_for_pending_approval(&core, &normal).await;
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: normal.clone(),
            request: req_del2,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let delegated = del_approve.await??;
    assert_eq!(delegated["thread"]["warp"], warp_id);

    // Delegating from a local_only thread in the shared warp inherits local_only -> NO approval prompt!
    let lo_plan = crate::workflow::execute(
        &core,
        &local_only,
        "create_plan",
        json!({
            "name": "Local Plan",
            "overview": "o",
            "plan": "p"
        }),
        false,
    )
    .await?;
    let lo_del = crate::workflow::execute(
        &core,
        &local_only,
        "delegate",
        json!({
            "plan": lo_plan["id"],
            "revision": lo_plan["revision"],
            "prompt": "local work"
        }),
        false,
    )
    .await?;
    assert_eq!(lo_del["thread"]["warp"], warp_id);
    Ok(())
}

#[tokio::test]
async fn p1_external_warp_send_enforces_sender_restrictions_and_allow_warp_send() -> Result<()> {
    struct BlockSenderModule {
        blocked_sender: String,
    }
    impl ExtensionModule for BlockSenderModule {
        fn id(&self) -> &'static str {
            "test-block-ext-warp-sender"
        }
        fn allow_warp_send(
            &self,
            _store: &Store,
            sender: &str,
            _target: &crate::model::Thread,
        ) -> Result<()> {
            if sender == self.blocked_sender {
                bail!("module blocked sender");
            }
            Ok(())
        }
    }

    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let local_only = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "Local Only Sender",
    )?;
    let mem_sender = create_thread(&mut core.state.store.lock(), dir.path(), "Memory Sender")?;
    let mod_blocked = create_thread(&mut core.state.store.lock(), dir.path(), "Module Blocked")?;
    run_action(
        &core,
        Actor::User,
        Action::SetFlag {
            id: local_only.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: true,
        },
    )
    .await?;
    // Mark `mem_sender` as having consumed personal memory without `memory_shared` consent.
    core.state.store.lock().journal(
        &mem_sender,
        crate::memory::MEMORY_EXPOSURE,
        "Memories injected",
        json!({}),
    )?;
    crate::modules::register(Arc::new(BlockSenderModule {
        blocked_sender: mod_blocked.clone(),
    }))?;

    let now = chrono::Utc::now().timestamp_millis();
    TeamSharingDb::open(dir.path(), &core.state.host)?.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-ext-1".into(),
        version: 1,
        object_kind: "thread".into(),
        object_id: "remote-target-1".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;
    let transport = Arc::new(MockTransport::default());
    let _guard = TransportGuard(core.state.host.clone());
    set_external_transport(Some(core.state.host.clone()), Some(transport.clone()));

    for sender in [&local_only, &mem_sender, &mod_blocked] {
        let res = crate::warps::execute(
            &core,
            sender,
            json!({
                "op": "send",
                "thread": "remote-target-1",
                "kind": "request",
                "text": "secret"
            }),
        )
        .await;
        assert!(res.is_err(), "restricted sender {sender} must be refused");
    }
    assert!(
        transport.sent.lock().unwrap().is_empty(),
        "no blocked sender may reach external transport"
    );
    Ok(())
}

#[tokio::test]
async fn p2_toctou_version_mismatch_and_peer_approval_refusal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    enable_hosted_stub(&core, "test-p2-toctou-dir")?;
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "TOCTOU Thread")?;

    let (_, created) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": tid,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
        true,
    )
    .await;
    let created = created?;
    let sid = created["share"]["id"].as_str().unwrap().to_owned();

    // Start a widening update that awaits human approval.
    let c1 = core.clone();
    let t1 = tid.clone();
    let s1 = sid.clone();
    let widen_task = tokio::spawn(async move {
        run_team_share(
            &c1,
            &t1,
            json!({
                "op": "update",
                "id": s1,
                "audience_kind": "org",
                "permission": "write",
                "paused": false
            }),
        )
        .await
    });
    let pending_req = wait_for_pending_approval(&core, &tid).await;

    // Approval prompt body MUST show writesPaused!
    let prompt_text = core
        .state
        .store
        .lock()
        .pending_approval(&tid)?
        .expect("pending approval item")
        .text;
    assert!(prompt_text.contains("\"writesPaused\""));

    // Actor::Peer approval matrix (rolling-upgrade & shared-daemon safety):
    // First register personal peer with TEAM_SHARING_HUMAN_APPROVAL, older peer without it,
    // offline peer, shared peer, state-shared peer, and remembered-shared peer!
    struct CapPeer {
        to: Option<crate::app::WeakCore>,
        from: String,
        caps: Vec<String>,
        shared: bool,
        state_shared: bool,
        connected: bool,
    }
    impl crate::peers::Session for CapPeer {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async move {
                let to = self
                    .to
                    .as_ref()
                    .and_then(crate::app::WeakCore::upgrade)
                    .ok_or_else(|| anyhow::anyhow!("peer gone"))?;
                session::handle(&to, Actor::Peer(self.from.clone()), request).await
            })
        }
        fn connected(&self) -> bool {
            self.connected
        }
        fn is_shared(&self) -> bool {
            self.shared
        }
        fn state(&self) -> Value {
            json!({
                "state": if self.connected { "connected" } else { "offline" },
                "daemon": {
                    "shared": self.state_shared,
                    "capabilities": self.caps,
                }
            })
        }
    }

    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::TEAM_SHARING_HUMAN_APPROVAL));
    assert!(
        crate::link::PEER_ONLY_CAPABILITIES.contains(&crate::link::TEAM_SHARING_HUMAN_APPROVAL)
    );
    let make_hello = |shared: bool| crate::link::wire::Hello {
        role: crate::link::Role::Control,
        client: crate::link::wire::ClientId("c1".into()),
        protocol: crate::link::wire::PROTOCOL,
        host: "h1".into(),
        name: "box".into(),
        version: "0.1.0".into(),
        instance: "inst".into(),
        capabilities: vec![
            crate::link::TEAM_SHARING.into(),
            crate::link::TEAM_SHARING_HUMAN_APPROVAL.into(),
            crate::link::PULL.into(),
        ],
        link_level: crate::link::wire::LINK_LEVEL,
        shared,
        os: None,
        home: None,
        iroh: None,
    };
    assert!(
        crate::link::serve::filter_hello_capabilities(make_hello(false), false)
            .capabilities
            .contains(&crate::link::TEAM_SHARING_HUMAN_APPROVAL.to_owned())
    );
    assert!(
        !crate::link::serve::filter_hello_capabilities(make_hello(false), true)
            .capabilities
            .contains(&crate::link::TEAM_SHARING_HUMAN_APPROVAL.to_owned())
    );
    assert!(
        !crate::link::serve::filter_hello_capabilities(make_hello(true), false)
            .capabilities
            .contains(&crate::link::TEAM_SHARING_HUMAN_APPROVAL.to_owned())
    );

    let full_caps: Vec<String> = crate::peers::DIAL_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let old_caps = vec![crate::link::PULL.to_owned()];
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "old-peer".into(),
        "old-mac".into(),
        Arc::new(CapPeer {
            to: None,
            from: core.state.host.clone(),
            caps: old_caps,
            shared: false,
            state_shared: false,
            connected: true,
        }),
    )))?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "offline-peer".into(),
        "offline-mac".into(),
        Arc::new(CapPeer {
            to: None,
            from: core.state.host.clone(),
            caps: full_caps.clone(),
            shared: false,
            state_shared: false,
            connected: false,
        }),
    )))?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "shared-peer".into(),
        "team-box".into(),
        Arc::new(CapPeer {
            to: None,
            from: core.state.host.clone(),
            caps: full_caps.clone(),
            shared: true,
            state_shared: true,
            connected: true,
        }),
    )))?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "state-shared-peer".into(),
        "team-state-box".into(),
        Arc::new(CapPeer {
            to: None,
            from: core.state.host.clone(),
            caps: full_caps.clone(),
            shared: false,
            state_shared: true,
            connected: true,
        }),
    )))?;
    core.state
        .store
        .lock()
        .remember_peer_mode("remembered-shared", "team-old", &[], true)?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "remembered-shared".into(),
        "team-old".into(),
        Arc::new(CapPeer {
            to: None,
            from: core.state.host.clone(),
            caps: full_caps.clone(),
            shared: false,
            state_shared: false,
            connected: true,
        }),
    )))?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "personal-mac".into(),
        "mac".into(),
        Arc::new(CapPeer {
            to: None,
            from: core.state.host.clone(),
            caps: full_caps,
            shared: false,
            state_shared: false,
            connected: true,
        }),
    )))?;

    // Every untrusted/older/offline/shared/unknown peer MUST be refused!
    for bad_peer in [
        "unknown-peer",
        "old-peer",
        "offline-peer",
        "shared-peer",
        "state-shared-peer",
        "remembered-shared",
    ] {
        assert!(
            run_action(
                &core,
                Actor::Peer(bad_peer.into()),
                Action::Approve {
                    id: tid.clone(),
                    request: pending_req.clone(),
                    allow: true,
                    for_thread: false,
                    answers: Default::default(),
                },
            )
            .await
            .is_err(),
            "{bad_peer} must be refused for human-only approval"
        );
    }

    // Concurrently revoke the share while approval is pending!
    session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.revoke".into(),
            params: json!({"id": sid}),
        },
    )
    .await?;

    // Actor::RemoteControl IS permitted to answer the human-only prompt,
    // and the stale write MUST abort cleanly without resurrecting the revoked share!
    run_action(
        &core,
        Actor::RemoteControl,
        Action::Approve {
            id: tid.clone(),
            request: pending_req,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let err = widen_task
        .await?
        .expect_err("stale approved update must abort after concurrent revoke");
    assert!(err.to_string().contains("changed or was revoked"));
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .unwrap()
            .get_share(&sid)?
            .is_none(),
        "revoked share must never be resurrected by stale approval"
    );

    // Personal linked Mac advertising TEAM_SHARING_HUMAN_APPROVAL CAN approve human-only prompts!
    let c2 = core.clone();
    let t2 = tid.clone();
    let mac_approve_task = tokio::spawn(async move {
        run_team_share(
            &c2,
            &t2,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": t2,
                "audience_kind": "org",
                "permission": "write"
            }),
        )
        .await
    });
    let mac_req = wait_for_pending_approval(&core, &tid).await;
    run_action(
        &core,
        Actor::Peer("personal-mac".into()),
        Action::Approve {
            id: tid.clone(),
            request: mac_req,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let approved = mac_approve_task.await??;
    assert_eq!(approved["share"]["audienceKind"], "org");
    assert_eq!(approved["share"]["permission"], "write");
    let approved_sid = approved["share"]["id"].as_str().unwrap().to_owned();
    // Clean up so pause_writes test below starts cleanly on tid.
    session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.revoke".into(),
            params: json!({"id": approved_sid}),
        },
    )
    .await?;

    // Declining a pending human-only prompt (`allow: false`) is NOT gated, so a non-human
    // actor releases the waiter cleanly without wedging the prompt or creating a share.
    let (c3, t3) = (core.clone(), tid.clone());
    let decline_task = tokio::spawn(async move {
        run_team_share(
            &c3,
            &t3,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": t3,
                "audience_kind": "org",
                "permission": "read"
            }),
        )
        .await
    });
    let decline_req = wait_for_pending_approval(&core, &tid).await;
    run_action(
        &core,
        Actor::OnBehalf {
            agent: "agent-decliner".into(),
            authority: Authority::ActsForUser,
        },
        Action::Approve {
            id: tid.clone(),
            request: decline_req,
            allow: false,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assert!(decline_task.await?.is_err());
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .unwrap()
            .get_share_by_target(ShareTargetKind::Thread, &tid)?
            .is_none()
    );

    // P3 check: team.share.pause_writes trims whitespace around `id`.
    let up2 = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "thread",
                "targetId": tid,
                "audienceKind": "emails",
                "permission": "write",
                "acl": [{"kind": "email", "id": "alice@example.com"}]
            }),
        },
    )
    .await?;
    let sid2 = up2["share"]["id"].as_str().unwrap().to_owned();
    let paused = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.pause_writes".into(),
            params: json!({"id": format!("  {sid2}  "), "paused": true}),
        },
    )
    .await?;
    assert_eq!(paused["share"]["writesPaused"], true);
    Ok(())
}

#[tokio::test]
async fn p2_ambiguous_remote_routes_sharing_off_and_indexed_after_change() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Caller")?;
    let now = chrono::Utc::now().timestamp_millis();

    let mut db = TeamSharingDb::open(dir.path(), &core.state.host)?;
    // Two routes for same object_id from DIFFERENT owners -> MUST fail closed!
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-alice".into(),
        version: 2,
        object_kind: "thread".into(),
        object_id: "contested-thread".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-mallory".into(),
        version: 999,
        object_kind: "thread".into(),
        object_id: "contested-thread".into(),
        owner_id: "mallory@company.com".into(),
        host_id: "host-mallory".into(),
        expires_at_ms: now + 60_000,
    })?;
    // Two routes from the SAME (owner, namespace) -> still resolves to highest version!
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-alice-a".into(),
        version: 1,
        object_kind: "thread".into(),
        object_id: "alice-only-thread".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-alice-b".into(),
        version: 3,
        object_kind: "thread".into(),
        object_id: "alice-only-thread".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;

    let ambig = resolve_external_route(dir.path(), "thread", "contested-thread")
        .expect_err("multi-owner route collision must fail closed");
    assert!(ambig.to_string().contains("Ambiguous"));
    let ok_same = resolve_external_route(dir.path(), "thread", "alice-only-thread")?
        .expect("same-owner multi-share route should resolve");
    assert_eq!(ok_same.version, 3);

    // Sharing Off stops BOTH external read_thread AND remote directory calls in list!
    let transport = Arc::new(MockTransport::default());
    let _guard = TransportGuard(core.state.host.clone());
    set_external_transport(Some(core.state.host.clone()), Some(transport.clone()));

    let dir_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    struct CountingDir {
        host: String,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TeamDirectory for CountingDir {
        fn id(&self) -> &'static str {
            "test-counting-dir-off"
        }
        fn is_available(&self, core: &Core) -> bool {
            core.state.host == self.host
        }
        fn list_peers<'a>(&'a self, _c: &'a Core) -> BoxFuture<'a, Result<Vec<DirectoryPeer>>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn list_shares<'a>(&'a self, _c: &'a Core) -> BoxFuture<'a, Result<Vec<DirectoryShare>>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(vec![]) })
        }
    }
    struct CountingDirMod(Arc<CountingDir>);
    impl ExtensionModule for CountingDirMod {
        fn id(&self) -> &'static str {
            "test-counting-dir-off-mod"
        }
        fn team_directories(&self) -> Vec<Arc<dyn TeamDirectory>> {
            vec![self.0.clone()]
        }
    }
    crate::modules::register(Arc::new(CountingDirMod(Arc::new(CountingDir {
        host: core.state.host.clone(),
        calls: dir_calls.clone(),
    }))))?;

    core.state.config.lock().team_sharing.iroh_enabled = Some(false);
    mark_active_turn(&core, &caller)?;
    // External read_thread MUST NOT route externally when sharing is Off (falls through to local not-found).
    let off_err = crate::workflow::execute(
        &core,
        &caller,
        "details",
        json!({"id": "alice-only-thread", "view": "records"}),
        true,
    )
    .await
    .expect_err("read_thread must not route externally when sharing is Off");
    assert!(
        !off_err.to_string().contains("No active turn"),
        "unexpected error: {off_err}"
    );
    // Turning sharing back On restores external read_thread routing.
    core.state.config.lock().team_sharing.iroh_enabled = Some(true);
    let on_ok = crate::workflow::execute(
        &core,
        &caller,
        "details",
        json!({"id": "alice-only-thread", "view": "records"}),
        true,
    )
    .await?;
    assert_eq!(on_ok["external"], true);
    core.state.config.lock().team_sharing.iroh_enabled = Some(false);
    // list MUST NOT contact remote directories when sharing is Off!
    let list_off = run_team_share(&core, &caller, json!({"op": "list"})).await?;
    assert_eq!(dir_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(
        list_off["unreachableDirectories"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Verify indexed after_change SQL hits partial indexes on requests (zero full scan!).
    let plan: Vec<String> = {
        let st = core.state.store.lock();
        let sql = format!("EXPLAIN QUERY PLAN {}", rpcs::SHARE_REQ_SQL);
        let mut stmt = st.conn.prepare(&sql)?;
        let rows = stmt.query_map(["share-1"], |r| r.get::<_, String>(3))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    assert!(
        plan.iter()
            .any(|p| p.contains("requests_external_team_caller_thread")),
        "expected requests_external_team_caller_thread index in {plan:?}"
    );
    assert!(
        plan.iter()
            .any(|p| p.contains("requests_external_team_resumable")),
        "expected requests_external_team_resumable index in {plan:?}"
    );
    Ok(())
}

#[tokio::test]
async fn p1_cross_host_on_behalf_and_peer_shared_warp_move_gate() -> Result<()> {
    struct LinkPeer {
        to: Option<crate::app::WeakCore>,
        from: String,
        caps: Vec<String>,
        shared: bool,
    }
    impl crate::peers::Session for LinkPeer {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async move {
                let to = self
                    .to
                    .as_ref()
                    .and_then(crate::app::WeakCore::upgrade)
                    .ok_or_else(|| anyhow::anyhow!("peer gone"))?;
                session::handle(&to, Actor::Peer(self.from.clone()), request).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn is_shared(&self) -> bool {
            self.shared
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "shared": self.shared,
                    "capabilities": self.caps,
                }
            })
        }
    }

    let (mac_dir, vm_dir) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let mac = crate::projector_tests::core(mac_dir.path())?;
    let vm = crate::projector_tests::core(vm_dir.path())?;
    let (mac_host, vm_host) = (mac.state.host.clone(), vm.state.host.clone());
    let full_caps: Vec<String> = crate::peers::DIAL_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    mac.state.peers.register(Arc::new(crate::peers::Peer::new(
        vm_host.clone(),
        "vm".into(),
        Arc::new(LinkPeer {
            to: Some(vm.downgrade()),
            from: mac_host.clone(),
            caps: full_caps.clone(),
            shared: false,
        }),
    )))?;
    vm.state.peers.register(Arc::new(crate::peers::Peer::new(
        mac_host.clone(),
        "mac".into(),
        Arc::new(LinkPeer {
            to: Some(mac.downgrade()),
            from: vm_host.clone(),
            caps: full_caps.clone(),
            shared: false,
        }),
    )))?;
    vm.state.peers.register(Arc::new(crate::peers::Peer::new(
        "old-mac".into(),
        "old-mac".into(),
        Arc::new(LinkPeer {
            to: None,
            from: vm_host.clone(),
            caps: vec![crate::link::PULL.into()],
            shared: false,
        }),
    )))?;
    vm.state.peers.register(Arc::new(crate::peers::Peer::new(
        "shared-box".into(),
        "shared-box".into(),
        Arc::new(LinkPeer {
            to: None,
            from: vm_host.clone(),
            caps: full_caps,
            shared: true,
        }),
    )))?;

    let mac_chief = create_thread(&mut mac.state.store.lock(), mac_dir.path(), "Mac Chief")?;
    mac.state.store.lock().set_delegate(&mac_chief, true)?;

    let vm_chief = create_thread(&mut vm.state.store.lock(), vm_dir.path(), "VM Chief")?;
    vm.state.store.lock().set_delegate(&vm_chief, true)?;
    let vm_thread = create_thread(&mut vm.state.store.lock(), vm_dir.path(), "VM Secret")?;
    let vm_local_only = create_thread(&mut vm.state.store.lock(), vm_dir.path(), "VM LocalOnly")?;
    run_action(
        &vm,
        Actor::User,
        Action::SetFlag {
            id: vm_local_only.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: true,
        },
    )
    .await?;
    let vm_shared_warp = vm.state.store.lock().create_warp("VM Shared Warp")?.id;

    // Share the warp on VM ONLY (Mac has NO TeamSharingDb knowledge of it).
    TeamSharingDb::open(vm_dir.path(), &vm_host)?.upsert_share(UpsertShareInput {
        id: Some("vm-warp-share".into()),
        target_kind: ShareTargetKind::Warp,
        target_id: vm_shared_warp.clone(),
        host_ids: vec![vm_host.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: Vec::new(),
    })?;

    crate::session_tests::catch_up(&mac, &vm).await?;

    // 1. OnBehalf agent on Mac moving VM-owned thread into VM-shared warp via warps::act MUST fail closed!
    let err = crate::warps::execute(
        &mac,
        &mac_chief,
        json!({
            "op": "act",
            "thread": vm_thread,
            "action": {"action": "move_thread", "position": 0, "warp": vm_shared_warp}
        }),
    )
    .await
    .expect_err(
        "Mac OnBehalf warps::act move_thread across warps on peer-owned thread must fail closed",
    );
    assert!(err.to_string().contains("peer-owned"));
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 2. Direct Action::MoveThread with Actor::OnBehalf on Mac for VM-owned thread MUST fail closed!
    assert!(
        run_action(
            &mac,
            Actor::OnBehalf {
                agent: mac_chief.clone(),
                authority: Authority::ActsForUser,
            },
            Action::MoveThread {
                id: vm_thread.clone(),
                position: 0,
                warp: Some(vm_shared_warp.clone()),
                raise_only: false,
            },
        )
        .await
        .is_err()
    );
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 3. OnBehalf agent on VM changing warp on a remote host sidebar (`host: "mac"`) MUST fail closed!
    assert!(
        crate::warps::execute(
            &vm,
            &vm_chief,
            json!({
                "op": "act",
                "thread": vm_thread,
                "host": "mac",
                "action": {"action": "move_thread", "position": 0, "warp": vm_shared_warp}
            }),
        )
        .await
        .is_err()
    );
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 4. Pure sidebar reorder on Mac (warp unchanged) by OnBehalf agent STILL succeeds!
    crate::warps::execute(
        &mac,
        &mac_chief,
        json!({
            "op": "act",
            "thread": vm_thread,
            "action": {"action": "move_thread", "position": 0}
        }),
    )
    .await?;
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 5. On owner VM, AssignWarp and MoveThread from older peer (lacking TEAM_SHARING_HUMAN_APPROVAL)
    //    or shared peer into the shared warp exposing non-excluded vm_thread MUST be refused!
    for bad_peer in ["old-mac", "shared-box", "unknown-peer"] {
        assert!(
            run_action(
                &vm,
                Actor::Peer(bad_peer.into()),
                Action::AssignWarp {
                    id: vm_thread.clone(),
                    warp: Some(vm_shared_warp.clone()),
                },
            )
            .await
            .is_err(),
            "AssignWarp from {bad_peer} into shared warp must be refused"
        );
        assert!(
            run_action(
                &vm,
                Actor::Peer(bad_peer.into()),
                Action::MoveThread {
                    id: vm_thread.clone(),
                    position: 0,
                    warp: Some(vm_shared_warp.clone()),
                    raise_only: false,
                },
            )
            .await
            .is_err(),
            "MoveThread from {bad_peer} into shared warp must be refused"
        );
    }
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 6. Older peer moving an excluded (`local_only`) thread into the shared warp does not widen -> allowed!
    run_action(
        &vm,
        Actor::Peer("old-mac".into()),
        Action::AssignWarp {
            id: vm_local_only.clone(),
            warp: Some(vm_shared_warp.clone()),
        },
    )
    .await?;
    assert_eq!(
        vm.state
            .store
            .lock()
            .thread(&vm_local_only)?
            .warp
            .as_deref(),
        Some(vm_shared_warp.as_str())
    );

    // 7. Human user (`Actor::User`) on Mac dragging VM thread into VM-shared warp forwards
    //    AssignWarp as Actor::Peer(mac_host) with TEAM_SHARING_HUMAN_APPROVAL -> succeeds!
    session::handle(
        &mac,
        Actor::User,
        Request::Act {
            action: Action::MoveThread {
                id: vm_thread.clone(),
                position: 0,
                warp: Some(vm_shared_warp.clone()),
                raise_only: false,
            },
        },
    )
    .await?;
    assert_eq!(
        vm.state.store.lock().thread(&vm_thread)?.warp.as_deref(),
        Some(vm_shared_warp.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn stale_replica_cross_host_agent_move_thread_cannot_reenter_shared_warp() -> Result<()> {
    struct LinkPeer {
        to: Option<crate::app::WeakCore>,
        from: String,
        caps: Vec<String>,
    }
    impl crate::peers::Session for LinkPeer {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async move {
                let to = self
                    .to
                    .as_ref()
                    .and_then(crate::app::WeakCore::upgrade)
                    .ok_or_else(|| anyhow::anyhow!("peer disconnected"))?;
                session::handle(&to, Actor::Peer(self.from.clone()), request).await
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
                    "capabilities": self.caps,
                }
            })
        }
    }

    let mac_dir = tempfile::tempdir()?;
    let vm_dir = tempfile::tempdir()?;
    let mac = crate::projector_tests::core(mac_dir.path())?;
    let vm = crate::projector_tests::core(vm_dir.path())?;
    let mac_host = mac.state.host.clone();
    let vm_host = vm.state.host.clone();
    let full_caps: Vec<String> = crate::peers::DIAL_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    mac.state.peers.register(Arc::new(crate::peers::Peer::new(
        vm_host.clone(),
        "vm".into(),
        Arc::new(LinkPeer {
            to: Some(vm.downgrade()),
            from: mac_host.clone(),
            caps: full_caps.clone(),
        }),
    )))?;
    mac.state.peers.register(Arc::new(crate::peers::Peer::new(
        "old-vm".into(),
        "old-vm".into(),
        Arc::new(LinkPeer {
            to: Some(vm.downgrade()),
            from: mac_host.clone(),
            caps: vec![crate::link::PULL.into(), crate::link::SIDEBAR_ORDER.into()],
        }),
    )))?;
    vm.state.peers.register(Arc::new(crate::peers::Peer::new(
        mac_host.clone(),
        "mac".into(),
        Arc::new(LinkPeer {
            to: Some(mac.downgrade()),
            from: vm_host.clone(),
            caps: full_caps,
        }),
    )))?;

    let mac_chief = create_thread(&mut mac.state.store.lock(), mac_dir.path(), "Mac Chief")?;
    mac.state.store.lock().set_delegate(&mac_chief, true)?;

    let vm_other = create_thread(&mut vm.state.store.lock(), vm_dir.path(), "VM Other")?;
    let vm_thread = create_thread(&mut vm.state.store.lock(), vm_dir.path(), "VM Secret")?;
    let vm_shared_warp = vm.state.store.lock().create_warp("VM Shared Warp")?.id;
    let vm_other_warp = vm.state.store.lock().create_warp("VM Other Warp")?.id;

    // Share vm_shared_warp on VM ONLY (Mac has no TeamSharingDb knowledge of it).
    TeamSharingDb::open(vm_dir.path(), &vm_host)?.upsert_share(UpsertShareInput {
        id: Some("vm-stale-warp-share".into()),
        target_kind: ShareTargetKind::Warp,
        target_id: vm_shared_warp.clone(),
        host_ids: vec![vm_host.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: Vec::new(),
    })?;

    // Keep vm_shared_warp alive with vm_other so moving vm_thread out does NOT auto-dissolve it!
    run_action(
        &vm,
        Actor::User,
        Action::AssignWarp {
            id: vm_other.clone(),
            warp: Some(vm_shared_warp.clone()),
        },
    )
    .await?;
    // Initially put vm_thread in vm_shared_warp and replicate to Mac.
    run_action(
        &vm,
        Actor::User,
        Action::AssignWarp {
            id: vm_thread.clone(),
            warp: Some(vm_shared_warp.clone()),
        },
    )
    .await?;
    crate::session_tests::catch_up(&mac, &vm).await?;
    assert_eq!(
        mac.state.store.lock().thread(&vm_thread)?.warp.as_deref(),
        Some(vm_shared_warp.as_str())
    );

    // Owner VM moves vm_thread OUT of vm_shared_warp WITHOUT catching Mac up!
    // Mac now holds a STALE replica still claiming vm_thread is in vm_shared_warp,
    // while vm_shared_warp remains live (held by vm_other) on VM.
    run_action(
        &vm,
        Actor::User,
        Action::AssignWarp {
            id: vm_thread.clone(),
            warp: None,
        },
    )
    .await?;
    assert!(
        vm.state.store.lock().warp(&vm_shared_warp).is_ok(),
        "vm_shared_warp must stay alive for a genuine counterfactual test"
    );
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);
    assert_eq!(
        mac.state.store.lock().thread(&vm_thread)?.warp.as_deref(),
        Some(vm_shared_warp.as_str())
    );

    // 1. Agent on Mac invoking move_thread with host="vm" and explicit warp=vm_shared_warp MUST be refused!
    let err1 = crate::warps::execute(
        &mac,
        &mac_chief,
        json!({
            "op": "act",
            "thread": vm_thread,
            "host": "vm",
            "action": {"action": "move_thread", "position": 0, "warp": vm_shared_warp}
        }),
    )
    .await
    .expect_err(
        "stale replica on Mac must not allow agent move_thread to re-enter shared warp on VM",
    );
    assert!(
        format!("{err1:#}")
            .contains("Only the human user can move a peer-owned thread across warps"),
        "unexpected step 1 error: {err1:#}"
    );
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 2. Direct Request::Warp to VM with explicit warp=vm_shared_warp is ALSO refused by VM itself!
    let err2 = session::handle(
        &vm,
        Actor::Peer(mac_host.clone()),
        Request::Warp {
            caller: mac_chief.clone(),
            input: json!({
                "op": "act",
                "thread": vm_thread,
                "action": {"action": "move_thread", "position": 0, "warp": vm_shared_warp}
            }),
        },
    )
    .await
    .expect_err(
        "VM must independently refuse agent move_thread into shared warp over Request::Warp",
    );
    assert!(
        format!("{err2:#}").contains("Only the human user can move into a shared warp"),
        "unexpected step 2 error: {err2:#}"
    );
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 3. Rolling-upgrade peer lacking TEAM_SHARING_HUMAN_APPROVAL: Mac must fail closed before
    //    forwarding Request::Act whenever a non-owned replica carries a non-None warp (explicit or omitted).
    for act_val in [
        json!({"action": "move_thread", "position": 0, "warp": vm_shared_warp}),
        json!({"action": "move_thread", "position": 0}),
    ] {
        let err3 = crate::warps::execute(
            &mac,
            &mac_chief,
            json!({
                "op": "act",
                "thread": vm_thread,
                "host": "old-vm",
                "action": act_val
            }),
        )
        .await
        .expect_err(
            "stale replica must never forward Request::Act MoveThread(Some(warp)) to older peer",
        );
        assert!(
            format!("{err3:#}").contains("position-only sidebar reorder"),
            "unexpected step 3 error: {err3:#}"
        );
    }
    assert_eq!(vm.state.store.lock().thread(&vm_thread)?.warp, None);

    // 4. Pure sidebar reorder OMITTING "warp" on host="vm" STILL works even while Mac's replica is stale,
    //    and leaves vm_thread's authoritative warp (None) untouched on VM!
    let vm_order = |c: &Core| -> Result<Vec<String>> {
        let mut threads = c.state.store.lock().threads()?;
        threads.retain(|t| t.placement == crate::model::Placement::Active && !t.deleted);
        threads.sort_by_key(|t| t.position);
        Ok(threads.into_iter().map(|t| t.id).collect())
    };
    run_action(
        &vm,
        Actor::User,
        Action::MoveThread {
            id: vm_other.clone(),
            position: 0,
            warp: Some(vm_shared_warp.clone()),
            raise_only: false,
        },
    )
    .await?;
    assert_eq!(vm_order(&vm)?[0], vm_other);

    crate::warps::execute(
        &mac,
        &mac_chief,
        json!({
            "op": "act",
            "thread": vm_thread,
            "host": "vm",
            "action": {"action": "move_thread", "position": 0}
        }),
    )
    .await?;
    assert_eq!(vm_order(&vm)?[0], vm_thread);
    assert_eq!(
        vm.state.store.lock().thread(&vm_thread)?.warp,
        None,
        "pure reorder omitting warp must not re-add thread to stale shared warp"
    );

    // 5. Pure reorder OMITTING "warp" also preserves VM's authoritative non-shared warp when Mac's replica is stale!
    run_action(
        &vm,
        Actor::User,
        Action::AssignWarp {
            id: vm_thread.clone(),
            warp: Some(vm_other_warp.clone()),
        },
    )
    .await?;
    crate::warps::execute(
        &mac,
        &mac_chief,
        json!({
            "op": "act",
            "thread": vm_thread,
            "host": "vm",
            "action": {"action": "move_thread", "position": 1}
        }),
    )
    .await?;
    assert_eq!(
        vm.state.store.lock().thread(&vm_thread)?.warp.as_deref(),
        Some(vm_other_warp.as_str()),
        "pure reorder omitting warp must preserve VM's authoritative warp membership"
    );
    Ok(())
}

#[tokio::test]
async fn p3_list_readable_threads_schema_completed_sql_and_atomic_tx() -> Result<()> {
    struct RestrictCallerModule {
        caller: String,
        allowed: std::collections::HashSet<String>,
    }
    impl ExtensionModule for RestrictCallerModule {
        fn id(&self) -> &'static str {
            "test-p3-restrict-list-caller"
        }
        fn readable_threads(
            &self,
            _store: &Store,
            caller: &str,
        ) -> Result<Option<std::collections::HashSet<String>>> {
            Ok((caller == self.caller).then(|| self.allowed.clone()))
        }
    }

    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let caller = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "Restricted Caller",
    )?;
    let allowed_t = create_thread(&mut core.state.store.lock(), dir.path(), "Allowed Thread")?;
    let hidden_t = create_thread(&mut core.state.store.lock(), dir.path(), "Hidden Thread")?;
    let warp_id = core.state.store.lock().create_warp("Hidden Warp")?.id;

    let mut db = TeamSharingDb::open(dir.path(), &core.state.host)?;
    let s_allowed = db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Thread,
        target_id: allowed_t.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Emails,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: vec![super::AclRecipient {
            kind: super::RecipientKind::Email,
            id: "a@example.com".into(),
        }],
    })?;
    db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Thread,
        target_id: hidden_t.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Emails,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: vec![super::AclRecipient {
            kind: super::RecipientKind::Email,
            id: "a@example.com".into(),
        }],
    })?;
    db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Warp,
        target_id: warp_id,
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: vec![],
    })?;

    // Atomic version checks inside BEGIN IMMEDIATE tx reject stale version and accept matching version.
    assert!(
        db.upsert_if(
            UpsertShareInput {
                id: Some(s_allowed.id.clone()),
                target_kind: ShareTargetKind::Thread,
                target_id: allowed_t.clone(),
                host_ids: vec![core.state.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Read,
                writes_paused: false,
                acl: vec![],
            },
            Some(Some((&s_allowed.id, s_allowed.version + 99))),
        )
        .is_err()
    );
    assert!(
        db.pause_if(&s_allowed.id, true, Some(s_allowed.version + 99))
            .is_err()
    );

    crate::modules::register(Arc::new(RestrictCallerModule {
        caller: caller.clone(),
        allowed: [caller.clone(), allowed_t.clone()].into_iter().collect(),
    }))?;

    // Give `allowed_t` an unauthorized parent thread and private warp to verify restricted
    // `op="members"` filters both out (never leaking unauthorized parent/warp IDs).
    let priv_warp = core.state.store.lock().create_warp("Secret Priv Warp")?.id;
    {
        let st = core.state.store.lock();
        let mut t = st.thread(&allowed_t)?;
        t.parent = Some(hidden_t.clone());
        t.warp = Some(priv_warp);
        st.save_thread(&t)?;
    }

    let res = run_team_share(&core, &caller, json!({"op": "list"})).await?;
    let listed = res["shares"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["targetId"], allowed_t);
    let allowed_sid = listed[0]["id"].as_str().unwrap().to_owned();
    let loc_m = run_team_share(&core, &caller, json!({"op": "members", "id": allowed_sid})).await?;
    assert_eq!(loc_m["external"], false);
    let loc_t = loc_m["threads"].as_array().unwrap();
    assert_eq!(loc_t.len(), 1);
    assert!(
        loc_t[0]["parent"].is_null(),
        "restricted op=members must omit unauthorized parent thread ID"
    );
    assert!(
        loc_t[0]["warp"].is_null(),
        "restricted op=members on Thread share must omit private warp ID"
    );
    let restr_ext = run_team_share(
        &core,
        &caller,
        json!({"op": "members", "id": "some-external-share"}),
    )
    .await
    .expect_err("restricted session must not inspect external teammate shares");
    assert!(
        restr_ext
            .to_string()
            .contains("Restricted sessions cannot inspect teammate shares")
    );
    // Published thread (`t.published = Some(...)`) MUST ALSO be blocked from external teammate
    // shares in both `op=list` and `op=members` (defense-in-depth parity with `routing.rs`),
    // even when no module restricts `readable_threads`!
    let pub_caller = create_thread(&mut core.state.store.lock(), dir.path(), "Published Caller")?;
    {
        let st = core.state.store.lock();
        let mut pt = st.thread(&pub_caller)?;
        pt.published = Some(crate::model::Published {
            agent: "helper".into(),
            conversation: "c-pub".into(),
            caller: crate::model::Caller {
                login: "teammate@example.test".into(),
                host: "peer-h".into(),
                host_name: "Peer".into(),
            },
        });
        st.save_thread(&pt)?;
    }
    {
        let now_p = chrono::Utc::now().timestamp_millis();
        let mut db = TeamSharingDb::open(dir.path(), &core.state.host)?;
        db.upsert_remote_route(&RemoteRoute {
            namespace: "dir:mock-pub".into(),
            root_share_id: "pub-ext-share".into(),
            version: 1,
            object_kind: "share".into(),
            object_id: "pub-ext-share".into(),
            owner_id: "alice@example.test".into(),
            host_id: "h1".into(),
            expires_at_ms: now_p + 600_000,
        })?;
    }
    let pub_list = super::tool::execute_tool(&core, &pub_caller, json!({"op": "list"})).await?;
    assert!(
        pub_list["shares"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s.get("external").is_none()),
        "published caller must never receive external teammate shares from op=list"
    );
    let pub_members_err = super::tool::execute_tool(
        &core,
        &pub_caller,
        json!({"op": "members", "id": "pub-ext-share"}),
    )
    .await
    .expect_err("published caller must not inspect external teammate shares via op=members");
    assert!(
        pub_members_err
            .to_string()
            .contains("Restricted sessions cannot inspect teammate shares")
    );

    // Typed scope + op enums and concise field doc comments in TeamShareArgs JSON schema.
    let schema = (crate::tools::definition(crate::tools::TEAM_SHARE)?.schema)();
    let schema_str = serde_json::to_string(&schema)?;
    for variant in [
        "\"all\"",
        "\"mine\"",
        "\"direct\"",
        "\"company\"",
        "\"members\"",
    ] {
        assert!(schema_str.contains(variant), "schema missing {variant}");
    }
    for field in ["id", "query", "owner", "scope", "limit"] {
        assert!(
            schema["properties"][field]["description"]
                .as_str()
                .is_some_and(|d| !d.is_empty()),
            "TeamShareArgs.{field} missing doc description"
        );
    }
    assert!(
        run_team_share(
            &core,
            &caller,
            json!({"op": "list", "scope": "invalid_scope"})
        )
        .await
        .is_err()
    );

    // SHARE_REQ_SQL skips completed requests in branch 1!
    {
        let st = core.state.store.lock();
        st.conn.execute(
            "INSERT INTO requests(id,thread_id,body) VALUES('req-done',?1,?2)",
            rusqlite::params![
                &allowed_t,
                json!({"id": "req-done", "state": "completed", "caller": {"kind": "external_team", "shareId": "s-done"}}).to_string()
            ],
        )?;
        st.conn.execute(
            "INSERT INTO requests(id,thread_id,body) VALUES('req-act',?1,?2)",
            rusqlite::params![
                &allowed_t,
                json!({"id": "req-act", "state": "active", "caller": {"kind": "external_team", "shareId": "s-done"}}).to_string()
            ],
        )?;
        let rows: Vec<String> = st
            .conn
            .prepare(rpcs::SHARE_REQ_SQL)?
            .query_map(["s-done"], |r| r.get(1))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(rows, vec!["req-act"]);
    }
    Ok(())
}

#[tokio::test]
async fn p1_workflow_wiring_and_p3_hardening() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Caller")?;
    let allowed_t = create_thread(&mut core.state.store.lock(), dir.path(), "Allowed")?;
    let hidden_t = create_thread(&mut core.state.store.lock(), dir.path(), "Hidden")?;
    let warp_id = core.state.store.lock().create_warp("Gated Warp")?.id;

    // 1. P1: team_share is a real workflow op; peer, shared_client, and non-active-turn calls are refused.
    assert!(crate::workflow::agent_may(crate::tools::TEAM_SHARE));
    assert_eq!(
        crate::workflow::replay(crate::tools::TEAM_SHARE),
        Some(crate::session::Replay::Unsafe)
    );
    assert!(crate::modules::tool(crate::tools::TEAM_SHARE).is_none());

    let wf_list = Request::Workflow {
        thread_id: caller.clone(),
        operation: crate::tools::TEAM_SHARE.into(),
        input: Some(json!({"op": "list"})),
    };
    assert!(
        session::handle_in(&core, Actor::Peer("peer-x".into()), wf_list.clone(), None)
            .await
            .is_err(),
        "Actor::Peer must not invoke team_share workflow"
    );
    assert!(
        session::handle_in_with_session_policy(
            &core,
            Actor::User,
            wf_list.clone(),
            None,
            session::CallPolicy::default(),
            true,
        )
        .await
        .is_err(),
        "shared_client session must not invoke team_share workflow"
    );
    assert!(
        crate::workflow::execute_for_session(
            &core,
            &caller,
            crate::tools::TEAM_SHARE,
            json!({"op": "list"}),
            false,
            true,
        )
        .await
        .is_err(),
        "execute_for_session(shared_client=true) must refuse team_share"
    );
    let mut peer_out = crate::workflow::PeerExecOut::default();
    assert!(
        crate::workflow::execute_for_peer(
            &core,
            &caller,
            crate::tools::TEAM_SHARE,
            json!({"op": "list"}),
            &Actor::Peer("peer-x".into()),
            &session::CallPolicy::default(),
            &mut peer_out,
        )
        .await
        .is_err(),
        "execute_for_peer must refuse team_share"
    );
    assert!(
        crate::workflow::execute_in_turn(
            &core,
            &caller,
            crate::tools::TEAM_SHARE,
            json!({"op": "list"}),
            None,
        )
        .await
        .is_err(),
        "execute_in_turn without active_turn must fail"
    );

    // 2. P3 #6: RiverPilotHost::specs omits team_share until hosted sharing, a paired peer,
    //    or an existing local share makes it actionable, and omits it when sharing is off or on a shared daemon.
    let caller_row = core.state.store.lock().thread(&caller)?;
    let has_team_share = |c: &Core| {
        crate::agent::test_river_pilot_host(c, &caller_row)
            .specs()
            .iter()
            .any(|s| s.name == crate::tools::TEAM_SHARE)
    };
    assert!(!has_team_share(&core));
    enable_hosted_stub(&core, "test-p1-workflow-dir")?;
    assert!(has_team_share(&core));
    core.state.config.lock().team_sharing.iroh_enabled = Some(false);
    assert!(!has_team_share(&core));
    core.state.config.lock().team_sharing.iroh_enabled = None;
    core.state.config.lock().shared_daemon.enabled = true;
    assert!(!has_team_share(&core));
    core.state.config.lock().shared_daemon.enabled = false;
    assert!(has_team_share(&core));

    // 3. P3 #3 + #7: `share` on an existing Write share omitting `permission` inherits Write (no silent Read downgrade),
    //    and switching to `org` clears ACL.
    let mut db = TeamSharingDb::open(dir.path(), &core.state.host)?;
    let existing = db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Thread,
        target_id: allowed_t.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Emails,
        permission: SharePermission::Write,
        writes_paused: false,
        acl: vec![
            super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "alice@example.com".into(),
            },
            super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "bob@example.com".into(),
            },
        ],
    })?;
    let hidden_share = db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Thread,
        target_id: hidden_t.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Emails,
        permission: SharePermission::Read,
        writes_paused: true,
        acl: vec![super::AclRecipient {
            kind: super::RecipientKind::Email,
            id: "alice@example.com".into(),
        }],
    })?;
    let warp_share = db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Warp,
        target_id: warp_id.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: vec![],
    })?;
    drop(db);

    // Narrow ACL via `op: "share"` omitting `permission`: must inherit Write (not downgrade to Read) and need no approval.
    let narrowed = run_team_share(
        &core,
        &caller,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": allowed_t,
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
    )
    .await?;
    assert_eq!(narrowed["share"]["id"], existing.id);
    assert_eq!(narrowed["share"]["permission"], "write");
    assert_eq!(narrowed["share"]["acl"].as_array().unwrap().len(), 1);

    // 4. P3 #2: PauseWrites(paused=false) always passes expected version to pause_live (preventing stale unpause race).
    let stale_err = rpcs::pause_live(
        &core,
        &hidden_share.id,
        false,
        Some(hidden_share.version - 1),
    )
    .await
    .expect_err("stale version unpause must be refused");
    assert!(stale_err.to_string().contains("changed or was revoked"));
    let unpaused_read = run_team_share(
        &core,
        &caller,
        json!({"op": "pause_writes", "id": hidden_share.id, "paused": false}),
    )
    .await?;
    assert_eq!(unpaused_read["share"]["writesPaused"], false);

    // 5. P3 #4: Share, Update, Revoke, and PauseWrites check target against readable_threads for restricted callers.
    let hidden_unshared_t =
        create_thread(&mut core.state.store.lock(), dir.path(), "Hidden Unshared")?;
    struct RestrictMod {
        caller: String,
        allowed: std::collections::HashSet<String>,
    }
    impl ExtensionModule for RestrictMod {
        fn id(&self) -> &'static str {
            "p3-restrict-revoke-pause"
        }
        fn readable_threads(
            &self,
            _store: &Store,
            who: &str,
        ) -> Result<Option<std::collections::HashSet<String>>> {
            Ok((who == self.caller).then(|| self.allowed.clone()))
        }
    }
    crate::modules::register(Arc::new(RestrictMod {
        caller: caller.clone(),
        allowed: [caller.clone(), allowed_t.clone()].into_iter().collect(),
    }))?;

    // Restricted caller MUST NOT share out-of-scope threads (even emails/read needing no human approval)
    // or update shares targeting out-of-scope threads or warps.
    for target_id in [&hidden_t, &hidden_unshared_t] {
        let err = run_team_share(
            &core,
            &caller,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": target_id,
                "audience_kind": "emails",
                "permission": "read",
                "acl": [{"kind": "email", "id": "bob@example.com"}]
            }),
        )
        .await
        .expect_err("restricted caller must not share out-of-scope thread");
        assert!(
            err.to_string().contains("Thread not found"),
            "unexpected error for share {target_id}: {err:#}"
        );
    }
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .expect("db")
            .get_share_by_target(ShareTargetKind::Thread, &hidden_unshared_t)?
            .is_none(),
        "out-of-scope share must not be created"
    );
    let upd_hidden_err = run_team_share(
        &core,
        &caller,
        json!({
            "op": "update",
            "id": hidden_share.id,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [
                {"kind": "email", "id": "alice@example.com"},
                {"kind": "email", "id": "bob@example.com"}
            ]
        }),
    )
    .await
    .expect_err("restricted caller must not update hidden_share");
    assert!(
        upd_hidden_err.to_string().contains("Thread not found"),
        "unexpected error for update hidden_share: {upd_hidden_err:#}"
    );
    assert_eq!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .expect("db")
            .get_share(&hidden_share.id)?
            .expect("hidden_share")
            .acl
            .len(),
        1,
        "hidden_share ACL must stay untouched"
    );
    let upd_warp_err = run_team_share(
        &core,
        &caller,
        json!({
            "op": "update",
            "id": warp_share.id,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "bob@example.com"}]
        }),
    )
    .await
    .expect_err("restricted caller must not update warp_share");
    assert!(
        upd_warp_err.to_string().contains("cannot share warps"),
        "unexpected error for update warp_share: {upd_warp_err:#}"
    );
    // Locked commit-time path (`upsert_live`) MUST also enforce `readable_threads` fail-closed.
    let commit_err = rpcs::upsert_live(
        &core,
        Some(&caller),
        UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: hidden_unshared_t.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "bob@example.com".into(),
            }],
        },
        None,
    )
    .await
    .expect_err("upsert_live must enforce readable_threads under store lock");
    assert!(commit_err.to_string().contains("Thread not found"));

    for bad_id in [&hidden_share.id, &warp_share.id] {
        assert!(
            run_team_share(
                &core,
                &caller,
                json!({"op": "pause_writes", "id": bad_id, "paused": true}),
            )
            .await
            .is_err(),
            "restricted caller must not pause share {bad_id}"
        );
        assert!(
            run_team_share(&core, &caller, json!({"op": "revoke", "id": bad_id}))
                .await
                .is_err(),
            "restricted caller must not revoke share {bad_id}"
        );
    }
    // Allowed target thread's share IS manageable (update, pause, revoke, re-share) by the restricted caller.
    let ok_upd = run_team_share(
        &core,
        &caller,
        json!({
            "op": "update",
            "id": existing.id,
            "permission": "read",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
    )
    .await?;
    assert_eq!(ok_upd["share"]["permission"], "read");
    let ok_pause = run_team_share(
        &core,
        &caller,
        json!({"op": "pause_writes", "id": existing.id, "paused": true}),
    )
    .await?;
    assert_eq!(ok_pause["share"]["writesPaused"], true);
    let ok_rev = run_team_share(&core, &caller, json!({"op": "revoke", "id": existing.id})).await?;
    assert_eq!(ok_rev["revoked"]["targetId"], allowed_t);
    let (_, ok_reshare) = run_team_share_with_human_decision(
        &core,
        &caller,
        json!({
            "op": "share",
            "target_kind": "thread",
            "target_id": allowed_t,
            "audience_kind": "emails",
            "permission": "read",
            "acl": [{"kind": "email", "id": "alice@example.com"}]
        }),
        true,
    )
    .await;
    let ok_reshare = ok_reshare?;
    assert_eq!(ok_reshare["share"]["targetId"], allowed_t);

    // 6. P3 #1: Non-approving Actor::Peer moving a peer-owned thread across warps is refused fail-closed.
    let remote_t = create_thread(&mut core.state.store.lock(), dir.path(), "Remote Owned")?;
    {
        let st = core.state.store.lock();
        let mut t = st.thread(&remote_t)?;
        t.host = "other-host".into();
        st.save_thread(&t)?;
    }
    let relay_err = run_action(
        &core,
        Actor::Peer("old-peer-no-cap".into()),
        Action::AssignWarp {
            id: remote_t.clone(),
            warp: Some(warp_id.clone()),
        },
    )
    .await
    .expect_err("non-approving peer must not move peer-owned thread across warps");
    assert!(relay_err.to_string().contains("peer-owned"));
    // Pure reorder within the same warp (None -> None) still succeeds!
    run_action(
        &core,
        Actor::Peer("old-peer-no-cap".into()),
        Action::MoveThread {
            id: remote_t,
            position: 0,
            warp: None,
            raise_only: false,
        },
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn warp_assign_revalidates_exposure_under_store_lock_and_fails_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let (caller, orig_warp, shared_warp, parent) = {
        let mut st = core.state.store.lock();
        let caller = create_thread(&mut st, dir.path(), "Caller")?;
        let orig = st.create_warp("Original Warp")?.id;
        let shared = st.create_warp("Shared Target Warp")?.id;
        let parent = create_thread(&mut st, dir.path(), "Parent Thread")?;
        st.assign_warp(&parent, Some(&orig))?;
        (caller, orig, shared, parent)
    };
    TeamSharingDb::open(dir.path(), &core.state.host)?.upsert_share(UpsertShareInput {
        id: Some("warp-reval-share".into()),
        target_kind: ShareTargetKind::Warp,
        target_id: shared_warp.clone(),
        host_ids: vec![core.state.host.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: Vec::new(),
    })?;

    // 1. Start warp assign; while human approval is pending, spawn a new child under `parent`
    // in `orig_warp`. Approving the stale prompt MUST fail closed so neither parent nor new
    // child enters `shared_warp`.
    let assign_task = {
        let c = core.clone();
        let who = caller.clone();
        let p = parent.clone();
        let w = shared_warp.clone();
        tokio::spawn(async move {
            crate::warps::execute(&c, &who, json!({"op": "assign", "thread": p, "warp": w})).await
        })
    };
    let req = wait_for_pending_approval(&core, &caller).await;
    assert!(is_human_only_approval_id(&req));
    let prompt_text = core
        .state
        .store
        .lock()
        .pending_approval(&caller)?
        .expect("pending approval")
        .text;
    assert!(prompt_text.contains(&parent));

    let new_child = {
        let mut st = core.state.store.lock();
        let child = create_thread(&mut st, dir.path(), "Spawned During Wait")?;
        st.assign_warp(&child, Some(&orig_warp))?;
        st.delegate(&child, &parent)?;
        child
    };
    assert!(!prompt_text.contains(&new_child));

    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;

    let err = assign_task
        .await?
        .expect_err("stale approval after new child spawn must fail closed");
    assert!(
        err.to_string().contains("fresh human approval"),
        "unexpected error: {err:#}"
    );
    {
        let st = core.state.store.lock();
        assert_eq!(
            st.thread(&parent)?.warp.as_deref(),
            Some(orig_warp.as_str())
        );
        assert_eq!(
            st.thread(&new_child)?.warp.as_deref(),
            Some(orig_warp.as_str())
        );
    }

    // Re-running now includes both parent and new_child in the prompt and succeeds on approval.
    let assign_task2 = {
        let c = core.clone();
        let who = caller.clone();
        let p = parent.clone();
        let w = shared_warp.clone();
        tokio::spawn(async move {
            crate::warps::execute(&c, &who, json!({"op": "assign", "thread": p, "warp": w})).await
        })
    };
    let req2 = wait_for_pending_approval(&core, &caller).await;
    let prompt2 = core
        .state
        .store
        .lock()
        .pending_approval(&caller)?
        .expect("pending approval 2")
        .text;
    assert!(prompt2.contains(&parent) && prompt2.contains(&new_child));
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req2,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assign_task2.await??;
    {
        let st = core.state.store.lock();
        assert_eq!(
            st.thread(&parent)?.warp.as_deref(),
            Some(shared_warp.as_str())
        );
        assert_eq!(
            st.thread(&new_child)?.warp.as_deref(),
            Some(shared_warp.as_str())
        );
    }

    // 2. Target warp was NOT shared during `gate_warp_assign`, then gains an active share
    // before commit -> `revalidate_warp_assign` under the store lock MUST fail closed.
    let (solo, later_warp) = {
        let mut st = core.state.store.lock();
        (
            create_thread(&mut st, dir.path(), "Solo Thread")?,
            st.create_warp("Later Shared Warp")?.id,
        )
    };
    let snapshot = super::gate_warp_assign(&core, &caller, &solo, &later_warp).await?;
    assert_eq!(snapshot, super::WarpWriteAuth::unshared_only());
    let gained =
        TeamSharingDb::open(dir.path(), &core.state.host)?.upsert_share(UpsertShareInput {
            id: Some("warp-gained-share".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: later_warp.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        })?;
    {
        let guard = rpcs::lock_share_mutations();
        assert!(
            core.state
                .store
                .lock()
                .set_thread_warp(&solo, Some(&later_warp), None, (&snapshot, &guard))
                .is_err(),
            "warp gaining an active share before commit must fail closed"
        );
    }
    TeamSharingDb::open(dir.path(), &core.state.host)?.revoke_share(&gained.id)?;
    {
        let guard = rpcs::lock_share_mutations();
        core.state.store.lock().set_thread_warp(
            &solo,
            Some(&later_warp),
            None,
            (&snapshot, &guard),
        )?;
    }
    Ok(())
}

#[tokio::test]
async fn team_sharing_management_capability_handshake_personal_vs_shared() -> Result<()> {
    use crate::link::{
        Role, TEAM_SHARING, TEAM_SHARING_HUMAN_APPROVAL, TEAM_SHARING_MANAGEMENT,
        serve::{self, Clients, Inbound},
        wire::{CallId, ClientId, ControlMsg, Hello, LINK_LEVEL, Line, Outcome, PROTOCOL, encode},
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    // Capability registration invariants: TEAM_SHARING_MANAGEMENT is advertised in
    // DIAL_CAPABILITIES and listed in PEER_ONLY_CAPABILITIES; TEAM_SHARING stays unadvertised.
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&TEAM_SHARING_MANAGEMENT));
    assert!(crate::link::PEER_ONLY_CAPABILITIES.contains(&TEAM_SHARING_MANAGEMENT));
    assert!(!crate::peers::DIAL_CAPABILITIES.contains(&TEAM_SHARING));

    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "Handshake Thread")?;
    let clients = Arc::new(Clients::default());

    let run_handshake = |core: Core,
                         clients: Arc<Clients>,
                         shared_daemon: bool,
                         shared_client: bool,
                         calls: Vec<(u64, Request)>| async move {
        let (client_end, daemon_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let hello = Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: core.state.host.clone(),
            name: "test-daemon".into(),
            version: "0.1.0".into(),
            instance: "inst-1".into(),
            capabilities: crate::peers::dial_capabilities(),
            link_level: LINK_LEVEL,
            shared: shared_daemon,
            os: None,
            home: None,
            iroh: None,
        };
        let serving = tokio::spawn(async move {
            let mut inbound = Inbound::app();
            inbound.shared_client = shared_client;
            serve::control(
                BufReader::new(daemon_read).lines(),
                daemon_write,
                hello,
                &core,
                &clients,
                &inbound,
                |_, _| {},
            )
            .await
        });
        let (client_read, mut client_write) = tokio::io::split(client_end);
        let mut lines = BufReader::new(client_read).lines();
        let hello_line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await??
            .expect("hello line");
        let Line::Hello(negotiated) = serde_json::from_str::<Line<ControlMsg>>(&hello_line)? else {
            bail!("expected Hello frame, got: {hello_line}");
        };
        let mut replies = Vec::new();
        for (id, request) in calls {
            let frame = encode(&Line::Msg(ControlMsg::Call {
                id: CallId(id),
                request,
                replay: false,
            }));
            client_write
                .write_all(format!("{frame}\n").as_bytes())
                .await?;
            let reply_line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
                .await??
                .expect("reply line");
            let Line::Msg(ControlMsg::Reply { outcome, .. }) =
                serde_json::from_str::<Line<ControlMsg>>(&reply_line)?
            else {
                bail!("expected Reply frame, got: {reply_line}");
            };
            replies.push(outcome);
        }
        drop(client_write);
        drop(lines);
        serving.abort();
        Ok::<(Hello, Vec<Outcome>), anyhow::Error>((negotiated, replies))
    };

    // 1. Personal app session: negotiates TEAM_SHARING_MANAGEMENT and all 5 RPCs succeed!
    let personal_calls = vec![
        (
            1,
            Request::Backend {
                method: "team.shares.list".into(),
                params: json!({}),
            },
        ),
        (
            2,
            Request::Backend {
                method: "team.share.upsert".into(),
                params: json!({
                    "id": "hs-share-1",
                    "targetKind": "thread",
                    "targetId": tid,
                    "audienceKind": "org",
                    "permission": "write",
                    "writesPaused": false,
                    "acl": []
                }),
            },
        ),
        (
            3,
            Request::Backend {
                method: "team.share.pause_writes".into(),
                params: json!({"id": "hs-share-1", "paused": true}),
            },
        ),
        (
            4,
            Request::Backend {
                method: "team.share.revoke".into(),
                params: json!({"id": "hs-share-1"}),
            },
        ),
        (
            5,
            Request::Backend {
                method: "team.thread.set_local_only".into(),
                params: json!({"threadId": tid, "localOnly": true}),
            },
        ),
    ];
    let (personal_hello, personal_replies) =
        run_handshake(core.clone(), clients.clone(), false, false, personal_calls).await?;
    assert!(
        personal_hello
            .capabilities
            .iter()
            .any(|c| c == TEAM_SHARING_MANAGEMENT)
    );
    assert!(
        !personal_hello
            .capabilities
            .iter()
            .any(|c| c == TEAM_SHARING)
    );
    for method in rpcs::METHODS {
        let req = Request::Backend {
            method: (*method).to_owned(),
            params: json!({}),
        };
        let needed = req.requires().expect("management RPC requires capability");
        assert_eq!(needed, TEAM_SHARING_MANAGEMENT);
        assert!(
            personal_hello.capabilities.iter().any(|c| c == needed),
            "personal handshake must satisfy {method}'s required capability {needed}"
        );
    }
    for (idx, outcome) in personal_replies.iter().enumerate() {
        assert!(
            matches!(outcome, Outcome::Ok(_)),
            "personal RPC #{idx} failed: {outcome:?}"
        );
    }

    // 2. shared_client = true: TEAM_SHARING_MANAGEMENT withheld in Hello and RPC refused on wire.
    let (sc_hello, sc_replies) = run_handshake(
        core.clone(),
        clients.clone(),
        false,
        true,
        vec![(
            1,
            Request::Backend {
                method: "team.shares.list".into(),
                params: json!({}),
            },
        )],
    )
    .await?;
    for withheld in [
        TEAM_SHARING,
        TEAM_SHARING_HUMAN_APPROVAL,
        TEAM_SHARING_MANAGEMENT,
    ] {
        assert!(
            !sc_hello.capabilities.iter().any(|c| c == withheld),
            "shared_client hello must withhold {withheld}"
        );
    }
    assert!(matches!(sc_replies[0], Outcome::Refused(_)));

    // 3. shared_daemon = true: TEAM_SHARING_MANAGEMENT withheld in Hello and RPC refused on wire.
    core.state.config.lock().shared_daemon.enabled = true;
    let (sd_hello, sd_replies) = run_handshake(
        core.clone(),
        clients.clone(),
        true,
        false,
        vec![(
            1,
            Request::Backend {
                method: "team.shares.list".into(),
                params: json!({}),
            },
        )],
    )
    .await?;
    for withheld in [
        TEAM_SHARING,
        TEAM_SHARING_HUMAN_APPROVAL,
        TEAM_SHARING_MANAGEMENT,
    ] {
        assert!(
            !sd_hello.capabilities.iter().any(|c| c == withheld),
            "shared_daemon hello must withhold {withheld}"
        );
    }
    assert!(matches!(sd_replies[0], Outcome::Refused(_)));
    Ok(())
}

#[tokio::test]
async fn warp_assign_binds_share_id_and_version_and_fails_closed_on_share_change() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let (caller, target, orig_warp, shared_warp) = {
        let mut st = core.state.store.lock();
        let orig = st.create_warp("Orig")?.id;
        let shared = st.create_warp("Shared")?.id;
        let caller = create_thread(&mut st, dir.path(), "Caller")?;
        let target = create_thread(&mut st, dir.path(), "Target")?;
        st.assign_warp(&target, Some(&orig))?;
        (caller, target, orig, shared)
    };
    let (share1, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("warp-share-v1".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_warp.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "alice@example.com".into(),
            }],
        },
        None,
    )
    .await?;

    // 1. Widening audience/permission on the warp share while approval is pending bumps version -> fail closed!
    let assign_v1 = {
        let (c, who, t, w) = (
            core.clone(),
            caller.clone(),
            target.clone(),
            shared_warp.clone(),
        );
        tokio::spawn(async move {
            crate::warps::execute(&c, &who, json!({"op": "assign", "thread": t, "warp": w})).await
        })
    };
    let req1 = wait_for_pending_approval(&core, &caller).await;
    let (share1_v2, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some(share1.id.clone()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_warp.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    assert!(share1_v2.version > share1.version);
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req1,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let err1 = assign_v1
        .await?
        .expect_err("assign must fail closed when share version changed during approval");
    assert!(err1.to_string().contains("exposure changed before commit"));
    assert_eq!(
        core.state.store.lock().thread(&target)?.warp.as_deref(),
        Some(orig_warp.as_str())
    );

    // 2. Revoking and recreating the warp share with a new share.id while approval is pending -> fail closed!
    let assign_recreate = {
        let (c, who, t, w) = (
            core.clone(),
            caller.clone(),
            target.clone(),
            shared_warp.clone(),
        );
        tokio::spawn(async move {
            crate::warps::execute(&c, &who, json!({"op": "assign", "thread": t, "warp": w})).await
        })
    };
    let req2 = wait_for_pending_approval(&core, &caller).await;
    rpcs::revoke_live(&core, &share1_v2.id).await?;
    let (share2, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("warp-share-recreated".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_warp.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    assert_ne!(share2.id, share1_v2.id);
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req2,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let err2 = assign_recreate
        .await?
        .expect_err("assign must fail closed when share was revoked and recreated during approval");
    assert!(err2.to_string().contains("exposure changed before commit"));
    assert_eq!(
        core.state.store.lock().thread(&target)?.warp.as_deref(),
        Some(orig_warp.as_str())
    );

    // 3. Fresh approval matching the current (share.id, share.version) succeeds!
    let assign_ok = {
        let (c, who, t, w) = (
            core.clone(),
            caller.clone(),
            target.clone(),
            shared_warp.clone(),
        );
        tokio::spawn(async move {
            crate::warps::execute(&c, &who, json!({"op": "assign", "thread": t, "warp": w})).await
        })
    };
    let req3 = wait_for_pending_approval(&core, &caller).await;
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req3,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assign_ok.await??;
    assert_eq!(
        core.state.store.lock().thread(&target)?.warp.as_deref(),
        Some(shared_warp.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn warp_spawn_and_delegate_revalidate_exposure_before_commit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let (parent, local_parent, warp_a, warp_b) = {
        let mut st = core.state.store.lock();
        let wa = st.create_warp("Warp A")?.id;
        let wb = st.create_warp("Warp B")?.id;
        let p = create_thread(&mut st, dir.path(), "Parent")?;
        let lp = create_thread(&mut st, dir.path(), "Local Parent")?;
        st.assign_warp(&p, Some(&wa))?;
        st.assign_warp(&lp, Some(&wa))?;
        (p, lp, wa, wb)
    };
    run_action(
        &core,
        Actor::User,
        Action::SetFlag {
            id: local_parent.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: true,
        },
    )
    .await?;

    // (a) Spawn where unshared warp becomes shared before commit -> create_with_flags_and_warp fails BEFORE insert!
    let parent_row = core.state.store.lock().thread(&parent)?;
    let unshared_snap = super::gate_warp_spawn(&core, &warp_a, "Child", &parent_row, None).await?;
    assert_eq!(unshared_snap, super::WarpWriteAuth::unshared_only());

    let (share_a, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("share-warp-a".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: warp_a.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "alice@example.com".into(),
            }],
        },
        None,
    )
    .await?;
    let ghost_id = uuid::Uuid::new_v4().to_string();
    let commit_err = {
        let guard = rpcs::lock_share_mutations();
        core.state.store.lock().create_with_flags_and_warp(
            &ghost_id,
            "Uncommitted Child",
            sample_workspace(dir.path()),
            Some((&warp_a, (&unshared_snap, &guard))),
            Default::default(),
        )
    }
    .expect_err("spawn create must fail closed before INSERT when unshared warp became shared");
    assert!(
        commit_err
            .to_string()
            .contains("exposure changed before commit")
    );
    assert!(
        core.state.store.lock().find_thread(&ghost_id)?.is_none(),
        "failed create_with_flags_and_warp must NEVER insert a ghost thread row"
    );
    // Newly excluded child is safe, whereas previously excluded becoming non-excluded fails closed.
    let excl_flags: std::collections::BTreeSet<String> = [LOCAL_ONLY_FLAG.to_owned()].into();
    {
        let guard = rpcs::lock_share_mutations();
        super::authorize_warp_write(
            &core.state.store.lock(),
            (&unshared_snap, &guard),
            super::WarpWriteTarget::Create(&excl_flags),
            Some(&warp_a),
        )?;
    }
    let lp_row = core.state.store.lock().thread(&local_parent)?;
    let excl_snap = super::gate_warp_spawn(&core, &warp_a, "Local Child", &lp_row, None).await?;
    assert_eq!(excl_snap, super::WarpWriteAuth::unshared_only());
    {
        let guard = rpcs::lock_share_mutations();
        let empty = std::collections::BTreeSet::new();
        assert!(
            super::authorize_warp_write(
                &core.state.store.lock(),
                (&excl_snap, &guard),
                super::WarpWriteTarget::Create(&empty),
                Some(&warp_a),
            )
            .is_err(),
            "previously excluded spawn becoming non-excluded must fail closed"
        );
    }

    // End-to-end warps::execute("spawn"): share changes version during approval wait -> fails closed & leaves no live child in warp_a!
    let live_before: usize = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .filter(|t| !t.deleted && t.warp.as_deref() == Some(warp_a.as_str()))
        .count();
    let spawn_task = {
        let (c, p, w) = (core.clone(), parent.clone(), warp_a.clone());
        tokio::spawn(async move {
            crate::warps::execute(
                &c,
                &p,
                json!({"op": "spawn", "warp": w, "title": "Drifted Child", "prompt": "hi"}),
            )
            .await
        })
    };
    let req_spawn = wait_for_pending_approval(&core, &parent).await;
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some(share_a.id.clone()),
            target_kind: ShareTargetKind::Warp,
            target_id: warp_a.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: parent.clone(),
            request: req_spawn,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let spawn_err = spawn_task
        .await?
        .expect_err("spawn must fail closed when warp share changed during approval wait");
    assert!(
        spawn_err
            .to_string()
            .contains("exposure changed before commit")
    );
    let live_after: usize = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .filter(|t| !t.deleted && t.warp.as_deref() == Some(warp_a.as_str()))
        .count();
    assert_eq!(live_after, live_before);

    // (b) delegate where source thread moves from shared warp A to shared warp B during approval wait -> fails closed!
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("share-warp-b".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: warp_b.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    let plan_res = crate::workflow::execute(
        &core,
        &parent,
        "create_plan",
        json!({"name": "Drift Plan", "overview": "ov", "plan": "step 1"}),
        false,
    )
    .await?;
    let plan_id = plan_res["id"].as_str().unwrap().to_owned();
    let plan_rev = plan_res["revision"].as_u64().unwrap();

    let del_task = {
        let (c, src, pid) = (core.clone(), parent.clone(), plan_id.clone());
        tokio::spawn(async move {
            crate::workflow::execute(
                &c,
                &src,
                "delegate",
                json!({"plan": pid, "revision": plan_rev, "prompt": "do it"}),
                false,
            )
            .await
        })
    };
    let req_del = wait_for_pending_approval(&core, &parent).await;
    // Move source from warp A into shared warp B while delegation approval for warp A is pending!
    core.state
        .store
        .lock()
        .assign_warp(&parent, Some(&warp_b))?;
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: parent.clone(),
            request: req_del,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let del_err = del_task
        .await?
        .expect_err("delegate must fail closed when source moved from warp A to shared warp B");
    assert!(
        del_err
            .to_string()
            .contains("exposure changed before commit")
    );
    // No delegated thread was committed into warp B (only parent itself is in warp B).
    let warp_b_members: Vec<String> = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .filter(|t| t.warp.as_deref() == Some(warp_b.as_str()))
        .map(|t| t.id)
        .collect();
    assert_eq!(warp_b_members, vec![parent.clone()]);
    Ok(())
}

#[tokio::test]
async fn cross_host_forwarded_warp_assign_and_spawn_widening_approval() -> Result<()> {
    // Isolate process-wide `SHARED_WORKSPACES` registration: the forwarded
    // spawn queues workspace setup on `core_b`, whose shared warp's threads
    // `load_sandboxed_git_check` registers once that setup is polled.
    if !super::tests::run_isolated_shared_ws_test(
        "team_sharing::tool_rpcs_routing_tests::cross_host_forwarded_warp_assign_and_spawn_widening_approval",
        "RIVER_PILOT_TEST_CROSS_HOST_SPAWN_WIDENING_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    struct LinkWire {
        to: Core,
        from_host: String,
    }
    impl crate::peers::Session for LinkWire {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async move {
                let wire = serde_json::to_value(&request)?;
                let request: Request = serde_json::from_value(wire)?;
                let answer =
                    crate::session::handle(&self.to, Actor::Peer(self.from_host.clone()), request)
                        .await?;
                Ok(serde_json::from_str(&serde_json::to_string(&answer)?)?)
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
        }
    }

    let dir_a = tempfile::tempdir()?;
    let dir_b = tempfile::tempdir()?;
    let core_a = crate::projector_tests::core(dir_a.path())?;
    let core_b = crate::projector_tests::core(dir_b.path())?;
    let host_a = core_a.state.host.clone();
    let host_b = core_b.state.host.clone();

    core_a
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            host_b.clone(),
            "host-b".into(),
            Arc::new(LinkWire {
                to: core_b.clone(),
                from_host: host_a.clone(),
            }),
        )))?;
    core_b
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            host_a.clone(),
            "host-a".into(),
            Arc::new(LinkWire {
                to: core_a.clone(),
                from_host: host_b.clone(),
            }),
        )))?;

    // Set up warps on both hosts (same warp IDs, matching peer replication) and threads on each host.
    let (orig_warp, shared_warp, shared_warp_2, unshared_warp) = {
        let mut stb = core_b.state.store.lock();
        let w_orig = stb.create_warp("Orig")?;
        let w_shared = stb.create_warp("Shared B")?;
        let w_shared2 = stb.create_warp("Shared B2")?;
        let w_unshared = stb.create_warp("Unshared B")?;
        let sta = core_a.state.store.lock();
        for w in [&w_orig, &w_shared, &w_shared2, &w_unshared] {
            sta.conn.execute(
                "INSERT INTO warps VALUES(?1,?2)",
                rusqlite::params![w.id, serde_json::to_string(w)?],
            )?;
        }
        (w_orig.id, w_shared.id, w_shared2.id, w_unshared.id)
    };
    let caller_a = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Caller A")?;
    let local_caller_a = create_thread(
        &mut core_a.state.store.lock(),
        dir_a.path(),
        "Local Caller A",
    )?;
    let target_b = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "Target B")?;
    {
        let mut sta = core_a.state.store.lock();
        sta.assign_warp(&caller_a, Some(&shared_warp))?;
        sta.assign_warp(&local_caller_a, Some(&shared_warp))?;
    }
    run_action(
        &core_a,
        Actor::User,
        Action::SetFlag {
            id: local_caller_a.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: true,
        },
    )
    .await?;
    core_b
        .state
        .store
        .lock()
        .assign_warp(&target_b, Some(&orig_warp))?;

    // Replicate caller_a & local_caller_a onto host B, and target_b onto host A.
    let replicate = |src: &Core, dst: &Core, tid: &str| -> Result<()> {
        let mut t = src.state.store.lock().thread(tid)?;
        t.host = src.state.host.clone();
        dst.state.store.lock().conn.execute(
            "INSERT OR REPLACE INTO threads(id,body) VALUES(?1,?2)",
            rusqlite::params![t.id, serde_json::to_string(&t)?],
        )?;
        Ok(())
    };
    replicate(&core_a, &core_b, &caller_a)?;
    replicate(&core_a, &core_b, &local_caller_a)?;
    replicate(&core_b, &core_a, &target_b)?;

    // Share shared_warp and shared_warp_2 on host B.
    for (sid, wid) in [
        ("host-b-share-1", &shared_warp),
        ("host-b-share-2", &shared_warp_2),
    ] {
        rpcs::upsert_live(
            &core_b,
            None,
            UpsertShareInput {
                id: Some(sid.into()),
                target_kind: ShareTargetKind::Warp,
                target_id: wid.clone(),
                host_ids: vec![host_b.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            },
            None,
        )
        .await?;
    }

    // 1. Cross-host forwarded `warp assign`: caller_a (on host A) assigns target_b (owned by host B)
    // into shared_warp (shared on host B). Approval MUST be recorded on locally owned target_b!
    let assign_decline = {
        let (ca, who, tb, w) = (
            core_a.clone(),
            caller_a.clone(),
            target_b.clone(),
            shared_warp.clone(),
        );
        tokio::spawn(async move {
            crate::warps::execute(&ca, &who, json!({"op": "assign", "thread": tb, "warp": w})).await
        })
    };
    let req_b1 = wait_for_pending_approval(&core_b, &target_b).await;
    assert!(is_human_only_approval_id(&req_b1));
    let prompt_b1 = core_b
        .state
        .store
        .lock()
        .pending_approval(&target_b)?
        .expect("pending approval on target_b")
        .text;
    assert!(prompt_b1.contains(&caller_a));
    run_action(
        &core_b,
        Actor::User,
        Action::Approve {
            id: target_b.clone(),
            request: req_b1,
            allow: false,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assert!(assign_decline.await?.is_err());
    assert_eq!(
        core_b.state.store.lock().thread(&target_b)?.warp.as_deref(),
        Some(orig_warp.as_str())
    );

    // 2. Approving cross-host `warp assign` (even via Actor::User on host A forwarded to host B!) succeeds!
    let assign_allow = {
        let (ca, who, tb, w) = (
            core_a.clone(),
            caller_a.clone(),
            target_b.clone(),
            shared_warp.clone(),
        );
        tokio::spawn(async move {
            crate::warps::execute(&ca, &who, json!({"op": "assign", "thread": tb, "warp": w})).await
        })
    };
    let req_b2 = wait_for_pending_approval(&core_b, &target_b).await;
    crate::session::handle(
        &core_a,
        Actor::User,
        Request::Act {
            action: Action::Approve {
                id: target_b.clone(),
                request: req_b2,
                allow: true,
                for_thread: false,
                answers: Default::default(),
            },
        },
    )
    .await?;
    assign_allow.await??;
    assert_eq!(
        core_b.state.store.lock().thread(&target_b)?.warp.as_deref(),
        Some(shared_warp.as_str())
    );

    // 3. Cross-host `warp assign` when target_b is busy returns clear actionable refusal (not silent decline).
    mark_active_turn(&core_b, &target_b)?;
    let busy_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({"op": "assign", "thread": target_b, "warp": shared_warp_2}),
    )
    .await
    .expect_err("cross-host assign while target_b is busy must fail with actionable refusal");
    assert!(busy_err.to_string().contains("target thread is busy"));
    assert_eq!(
        core_b.state.store.lock().thread(&target_b)?.warp.as_deref(),
        Some(shared_warp.as_str())
    );

    // 4. Cross-host forwarded `warp spawn` into a shared warp with non-excluded replica caller fails
    // closed with a clear actionable error and creates NO live thread on host B.
    let live_b_before = core_b.state.store.lock().threads()?.len();
    let spawn_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "spawn",
            "host": host_b,
            "warp": shared_warp,
            "cwd": dir_b.path().to_string_lossy(),
            "title": "Blocked Remote Spawn",
            "prompt": "hello"
        }),
    )
    .await
    .expect_err("cross-host spawn into shared warp must fail closed with actionable refusal");
    assert!(
        spawn_err
            .to_string()
            .contains("caller thread is owned by another host")
    );
    assert_eq!(core_b.state.store.lock().threads()?.len(), live_b_before);

    // 5. Cross-host `warp spawn` from a local_only caller is blocked from crossing hosts by handoff!
    let local_err = crate::warps::execute(
        &core_a,
        &local_caller_a,
        json!({
            "op": "spawn",
            "host": host_b,
            "warp": shared_warp,
            "cwd": dir_b.path().to_string_lossy(),
            "title": "Local Remote Spawn",
            "prompt": "hello"
        }),
    )
    .await
    .expect_err("local_only threads cannot be handed off to another host");
    assert!(local_err.to_string().contains("Local-only"));

    // 6. Cross-host `warp spawn` into an unshared warp succeeds without approval!
    core_a.state.store.lock().set_delegate(&caller_a, true)?;
    replicate(&core_a, &core_b, &caller_a)?;
    let spawned_unshared = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "spawn",
            "host": host_b,
            "warp": unshared_warp,
            "relationship": "top_level",
            "cwd": dir_b.path().to_string_lossy(),
            "title": "Unshared Remote Spawn",
            "prompt": "hello"
        }),
    )
    .await?;
    assert_eq!(
        core_b
            .state
            .store
            .lock()
            .thread(spawned_unshared["id"].as_str().unwrap())?
            .warp
            .as_deref(),
        Some(unshared_warp.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn team_thread_set_local_only_refuses_replica_and_moved_thread() -> Result<()> {
    let dir_a = tempfile::tempdir()?;
    let dir_b = tempfile::tempdir()?;
    let core_a = crate::projector_tests::core(dir_a.path())?;
    let core_b = crate::projector_tests::core(dir_b.path())?;
    let host_b = core_b.state.host.clone();

    let thread_b = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "Owned On B")?;
    let row_b = core_b.state.store.lock().thread(&thread_b)?;
    core_a.state.store.lock().replica_put_thread(&row_b)?;

    // 1. Replica host A MUST refuse `team.thread.set_local_only` (both enable and disable)
    // naming owning host B, without silently mutating the replica or leaving owner unchanged.
    for local_only in [true, false] {
        let err = session::handle(
            &core_a,
            Actor::User,
            Request::Backend {
                method: "team.thread.set_local_only".into(),
                params: json!({"threadId": thread_b, "localOnly": local_only}),
            },
        )
        .await
        .expect_err("replica host must refuse team.thread.set_local_only");
        assert!(
            err.to_string().contains(&host_b),
            "expected owning host {host_b} in error: {err:#}"
        );
    }
    assert!(
        !super::is_local_only(&core_b.state.store.lock().thread(&thread_b)?),
        "owner thread must remain unchanged"
    );
    assert!(
        !super::is_local_only(&core_a.state.store.lock().thread(&thread_b)?),
        "replica thread must not be silently mutated"
    );

    // 2. A locally created thread that moved to another host MUST also fail closed naming destination host.
    let moved_id = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Moved Away")?;
    {
        let st = core_a.state.store.lock();
        let mut t = st.thread(&moved_id)?;
        t.moved_to = Some(crate::model::MovedTo {
            host: host_b.clone(),
            name: "Host B".into(),
            at: "2026-01-01T00:00:00Z".into(),
            pending: false,
        });
        st.save_thread(&t)?;
    }
    let moved_err = session::handle(
        &core_a,
        Actor::User,
        Request::Backend {
            method: "team.thread.set_local_only".into(),
            params: json!({"threadId": moved_id, "localOnly": true}),
        },
    )
    .await
    .expect_err("moved-away thread must refuse team.thread.set_local_only");
    assert!(
        moved_err.to_string().contains(&host_b),
        "expected destination host {host_b} in error: {moved_err:#}"
    );
    assert!(!super::is_local_only(
        &core_a.state.store.lock().thread(&moved_id)?
    ));

    // 3. On the actual owning host B, `team.thread.set_local_only` succeeds.
    let ok = session::handle(
        &core_b,
        Actor::User,
        Request::Backend {
            method: "team.thread.set_local_only".into(),
            params: json!({"threadId": thread_b, "localOnly": true}),
        },
    )
    .await?;
    assert!(
        ok["flags"]
            .as_array()
            .unwrap()
            .contains(&json!("local_only"))
    );
    assert!(super::is_local_only(
        &core_b.state.store.lock().thread(&thread_b)?
    ));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn action_move_thread_and_assign_warp_atomic_with_share_upsert() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let acts_for = create_thread(&mut core.state.store.lock(), dir.path(), "ActsForUser")?;
    let move_actor = Actor::OnBehalf {
        agent: acts_for,
        authority: Authority::ActsForUser,
    };
    let assign_actor = Actor::Peer("old-peer-no-cap".into());

    // 1. Deterministic lock-ordering proof for BOTH `Action::MoveThread` and `Action::AssignWarp`:
    // Hold `SHARE_MUTATION_LOCK` while launching each action against an initially unshared warp.
    // While holding `SHARE_MUTATION_LOCK`, write the warp share (matching `team.share.upsert`),
    // then release the lock. Both actions MUST observe the share atomically with the store write
    // and fail closed without moving the thread!
    for is_move_thread in [true, false] {
        let tid = create_thread(&mut core.state.store.lock(), dir.path(), "Target Thread")?;
        let warp_id = core
            .state
            .store
            .lock()
            .create_warp(if is_move_thread {
                "Race MoveThread"
            } else {
                "Race AssignWarp"
            })?
            .id;

        let task = {
            let guard = rpcs::SHARE_MUTATION_LOCK.lock();
            let a = if is_move_thread {
                move_actor.clone()
            } else {
                assign_actor.clone()
            };
            let (c, t, w) = (core.clone(), tid.clone(), warp_id.clone());
            let handle = tokio::spawn(async move {
                let action = if is_move_thread {
                    Action::MoveThread {
                        id: t,
                        position: 0,
                        warp: Some(w),
                        raise_only: false,
                    }
                } else {
                    Action::AssignWarp {
                        id: t,
                        warp: Some(w),
                    }
                };
                crate::action::dispatch(&c, a, action).await
            });
            // Yield on the multi-thread runtime so the spawned task reaches the pre-lock check
            // (for MoveThread) and blocks on `SHARE_MUTATION_LOCK` before the share is committed.
            std::thread::sleep(std::time::Duration::from_millis(25));
            let mut db = TeamSharingDb::open(&core.state.root, &core.state.host)?;
            db.upsert_if(
                UpsertShareInput {
                    id: None,
                    target_kind: ShareTargetKind::Warp,
                    target_id: warp_id.clone(),
                    host_ids: vec![core.state.host.clone()],
                    audience_kind: AudienceKind::Org,
                    permission: SharePermission::Read,
                    writes_paused: false,
                    acl: Vec::new(),
                },
                None,
            )?;
            drop(guard);
            handle
        };
        let err = task
            .await?
            .expect_err("non-human MoveThread/AssignWarp racing with warp share must fail closed");
        assert!(
            err.to_string()
                .contains("Only the human user can move into a shared warp"),
            "unexpected error for is_move_thread={is_move_thread}: {err:#}"
        );
        assert!(
            core.state.store.lock().thread(&tid)?.warp.is_none(),
            "thread must not have been moved into shared warp"
        );
    }

    // 2. Concurrent `team.share.upsert` RPC racing with `Action::MoveThread` & `Action::AssignWarp`
    // must never leave a thread moved AFTER the share exists, and an offline `Actor::Peer` must
    // never deadlock on `store.lock()`.
    let offline_peer_tid = create_thread(&mut core.state.store.lock(), dir.path(), "Peer Check")?;
    let shared_w = core.state.store.lock().create_warp("Already Shared")?.id;
    session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "warp",
                "targetId": shared_w,
                "audienceKind": "org",
                "permission": "read",
                "writesPaused": false,
                "hostIds": [core.state.host],
                "acl": []
            }),
        },
    )
    .await?;
    let peer_err = crate::action::dispatch(
        &core,
        Actor::Peer("offline-unknown-peer".into()),
        Action::AssignWarp {
            id: offline_peer_tid.clone(),
            warp: Some(shared_w.clone()),
        },
    )
    .await
    .expect_err("offline peer must fail closed without deadlocking under store.lock()");
    assert!(
        peer_err
            .to_string()
            .contains("Only the human user can move into a shared warp")
    );
    assert!(
        core.state
            .store
            .lock()
            .thread(&offline_peer_tid)?
            .warp
            .is_none()
    );

    for round in 0..4 {
        let tid = create_thread(&mut core.state.store.lock(), dir.path(), "Concurrent Race")?;
        let warp_id = core
            .state
            .store
            .lock()
            .create_warp(&format!("Concurrent Warp {round}"))?
            .id;
        let (c1, c2, a2, t2, w1, w2) = (
            core.clone(),
            core.clone(),
            if round % 2 == 0 {
                move_actor.clone()
            } else {
                assign_actor.clone()
            },
            tid.clone(),
            warp_id.clone(),
            warp_id.clone(),
        );
        let upsert = tokio::spawn(async move {
            session::handle(
                &c1,
                Actor::User,
                Request::Backend {
                    method: "team.share.upsert".into(),
                    params: json!({
                        "targetKind": "warp",
                        "targetId": w1,
                        "audienceKind": "org",
                        "permission": "read",
                        "writesPaused": false,
                        "hostIds": [c1.state.host],
                        "acl": []
                    }),
                },
            )
            .await
        });
        let mover = tokio::spawn(async move {
            let act = if round % 2 == 0 {
                Action::MoveThread {
                    id: t2,
                    position: 0,
                    warp: Some(w2),
                    raise_only: false,
                }
            } else {
                Action::AssignWarp {
                    id: t2,
                    warp: Some(w2),
                }
            };
            crate::action::dispatch(&c2, a2, act).await
        });
        let (up_res, mv_res) = tokio::join!(upsert, mover);
        up_res??;
        if mv_res?.is_err() {
            assert!(core.state.store.lock().thread(&tid)?.warp.is_none());
        }
        // Once the share exists, every subsequent non-human move MUST fail closed.
        let post_tid = create_thread(&mut core.state.store.lock(), dir.path(), "Post Share")?;
        assert!(
            crate::action::dispatch(
                &core,
                move_actor.clone(),
                Action::MoveThread {
                    id: post_tid.clone(),
                    position: 0,
                    warp: Some(warp_id.clone()),
                    raise_only: false,
                },
            )
            .await
            .is_err()
        );
        assert!(
            crate::action::dispatch(
                &core,
                assign_actor.clone(),
                Action::AssignWarp {
                    id: post_tid.clone(),
                    warp: Some(warp_id),
                },
            )
            .await
            .is_err()
        );
        assert!(core.state.store.lock().thread(&post_tid)?.warp.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn team_share_approval_preserves_exact_warp_id_against_dissolve_and_rename() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    enable_hosted_stub(&core, "test-warp-id-dir")?;
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Warp Sharer")?;
    mark_active_turn(&core, &caller)?;

    let warp_a = core.state.store.lock().create_warp("Warp Alpha")?.id;

    // Start `team_share` on warp A (requires human approval because audience=org, permission=write).
    let task = {
        let (c, t, w) = (core.clone(), caller.clone(), warp_a.clone());
        tokio::spawn(async move {
            run_team_share(
                &c,
                &t,
                json!({
                    "op": "share",
                    "target_kind": "warp",
                    "target_id": w,
                    "audience_kind": "org",
                    "permission": "write"
                }),
            )
            .await
        })
    };
    let req_id = wait_for_pending_approval(&core, &caller).await;
    assert!(is_human_only_approval_id(&req_id));

    // While human approval for warp A is pending: dissolve warp A and create warp B
    // whose *name* is literally warp A's old UUID!
    let warp_b = {
        let mut st = core.state.store.lock();
        st.delete_warp(&warp_a)?;
        st.create_warp(&warp_a)?.id
    };
    assert_ne!(warp_a, warp_b);
    assert_eq!(core.state.store.lock().resolve_warp(&warp_a)?.id, warp_b);

    // Approve the pending prompt for warp A -> MUST fail closed and MUST NOT share warp B!
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: req_id,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let err = task
        .await?
        .expect_err("dissolved warp must fail closed even when another warp is named its old UUID");
    assert!(
        err.to_string().contains("Warp not found"),
        "expected exact warp ID lookup failure, got: {err:#}"
    );
    let shares = rpcs::ro(&core, |d| d.list_shares())?.unwrap_or_default();
    assert!(
        shares.is_empty(),
        "no share may be created for warp B: {shares:?}"
    );
    Ok(())
}

#[tokio::test]
async fn commit_spawn_rollback_emits_deleted_thread_and_purges() -> Result<()> {
    struct Rec(parking_lot::Mutex<Vec<(String, Value)>>);
    impl crate::app::Events for Rec {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let dir = tempfile::tempdir()?;
    let rec = Arc::new(Rec(Default::default()));
    let core = crate::projector_tests::core_with(dir.path(), rec.clone())?;
    let warp_a = core.state.store.lock().create_warp("Rollback Warp")?.id;
    let parent = create_thread(&mut core.state.store.lock(), dir.path(), "Parent")?;
    core.state
        .store
        .lock()
        .assign_warp(&parent, Some(&warp_a))?;

    let (share_a, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("rollback-share".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: warp_a.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "alice@example.com".into(),
            }],
        },
        None,
    )
    .await?;

    let existing: std::collections::HashSet<String> = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .map(|t| t.id)
        .collect();

    let spawn_task = {
        let (c, p, w) = (core.clone(), parent.clone(), warp_a.clone());
        tokio::spawn(async move {
            crate::warps::execute(
                &c,
                &p,
                json!({"op": "spawn", "warp": w, "title": "Ghost Candidate", "prompt": "hi"}),
            )
            .await
        })
    };
    let req = wait_for_pending_approval(&core, &parent).await;

    // Drift the share version while approval is pending so `commit_spawn` rolls back!
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some(share_a.id.clone()),
            target_kind: ShareTargetKind::Warp,
            target_id: warp_a.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: parent.clone(),
            request: req,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let err = spawn_task
        .await?
        .expect_err("spawn must fail closed when share drifted during approval");
    assert!(err.to_string().contains("exposure changed before commit"));

    // Because authorize_warp_write runs BEFORE INSERT INTO threads inside the transaction,
    // ZERO ghost thread row was ever inserted or emitted!
    let new_rows: Vec<String> = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .map(|t| t.id)
        .filter(|id| !existing.contains(id))
        .collect();
    assert!(
        new_rows.is_empty(),
        "failed spawn must leave zero ghost threads in threads.sqlite: {new_rows:?}"
    );
    let ghost_emitted: Vec<Value> = rec
        .0
        .lock()
        .iter()
        .filter(|(name, p)| {
            name == "river-pilot-event"
                && p["kind"] == "thread"
                && p["threadId"]
                    .as_str()
                    .is_some_and(|id| !existing.contains(id))
        })
        .map(|(_, p)| p.clone())
        .collect();
    assert!(
        ghost_emitted.is_empty(),
        "failed spawn must never emit a ghost thread event: {ghost_emitted:?}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upsert_racing_with_local_only_set_flag_never_leaves_live_share() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "Race LocalOnly")?;

    // Initialize team-sharing.sqlite so we can hold a SQLite write lock across `db.upsert_if`.
    drop(TeamSharingDb::open(&core.state.root, &core.state.host)?);

    // 1. Deterministic proof: hold a SQLite `BEGIN IMMEDIATE` write lock on `team-sharing.sqlite`
    // so `upsert_live` passes `validate_target` and pauses at `db.upsert_if`. `store.lock()` MUST
    // remain held across `db.upsert_if` so a concurrent `Action::SetFlag(local_only = true)`
    // cannot set `local_only` and finish `on_thread_blocked` in between!
    let blocker = rusqlite::Connection::open(super::db_path(&core.state.root))?;
    blocker.execute_batch("BEGIN IMMEDIATE;")?;

    let upsert_task = {
        let (c, t) = (core.clone(), tid.clone());
        tokio::spawn(async move {
            session::handle(
                &c,
                Actor::User,
                Request::Backend {
                    method: "team.share.upsert".into(),
                    params: json!({
                        "targetKind": "thread",
                        "targetId": t,
                        "audienceKind": "org",
                        "permission": "read",
                    }),
                },
            )
            .await
        })
    };

    // Wait until `upsert_live` holds `core.state.store` while blocked in `db.upsert_if`.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        assert!(
            !upsert_task.is_finished(),
            "upsert_task finished unexpectedly while SQLite write lock was held"
        );
        if core.state.store.try_lock().is_none() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "upsert_live did not keep store.lock() held across db.upsert_if"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    // Launch `Action::SetFlag(local_only = true)` while `upsert_live` is paused at `db.upsert_if`.
    let set_flag_task = {
        let (c, t) = (core.clone(), tid.clone());
        tokio::spawn(async move {
            crate::action::dispatch(
                &c,
                Actor::User,
                Action::SetFlag {
                    id: t,
                    flag: LOCAL_ONLY_FLAG.into(),
                    enabled: true,
                },
            )
            .await
        })
    };

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(
        core.state.store.try_lock().is_none(),
        "store.lock() must stay held through db.upsert_if"
    );
    assert!(
        !set_flag_task.is_finished(),
        "Action::SetFlag must serialize behind upsert_live's store.lock()"
    );

    // Release SQLite write lock: `upsert_live` commits and drops `store.lock()`, then
    // `Action::SetFlag` sets `local_only = true` and revokes the direct share.
    blocker.execute_batch("ROLLBACK;")?;
    drop(blocker);

    upsert_task.await??;
    set_flag_task.await??;

    assert!(super::is_local_only(&core.state.store.lock().thread(&tid)?));
    assert!(
        TeamSharingDb::open_if_exists_read_only(&core.state.root)?
            .expect("sidecar exists")
            .get_share_by_target(ShareTargetKind::Thread, &tid)?
            .is_none(),
        "live share must not survive Action::SetFlag(local_only = true)"
    );

    // Clearing `local_only` must NOT expose any unapproved/stale share.
    run_action(
        &core,
        Actor::User,
        Action::SetFlag {
            id: tid.clone(),
            flag: LOCAL_ONLY_FLAG.into(),
            enabled: false,
        },
    )
    .await?;
    assert!(!super::is_local_only(
        &core.state.store.lock().thread(&tid)?
    ));
    assert!(
        TeamSharingDb::open_if_exists_read_only(&core.state.root)?
            .expect("sidecar exists")
            .get_share_by_target(ShareTargetKind::Thread, &tid)?
            .is_none(),
        "clearing local_only must not reveal an unapproved share"
    );

    // 2. Unconstrained concurrent race loop: neither ordering may leave a live share on a
    // `local_only` thread (nor after `local_only` is later cleared).
    for i in 0..16 {
        let race_tid = create_thread(
            &mut core.state.store.lock(),
            dir.path(),
            &format!("Race {i}"),
        )?;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let u = {
            let (c, t, b) = (core.clone(), race_tid.clone(), barrier.clone());
            tokio::spawn(async move {
                b.wait().await;
                session::handle(
                    &c,
                    Actor::User,
                    Request::Backend {
                        method: "team.share.upsert".into(),
                        params: json!({
                            "targetKind": "thread",
                            "targetId": t,
                            "audienceKind": "org",
                            "permission": "read",
                        }),
                    },
                )
                .await
            })
        };
        let f = {
            let (c, t, b) = (core.clone(), race_tid.clone(), barrier.clone());
            tokio::spawn(async move {
                b.wait().await;
                crate::action::dispatch(
                    &c,
                    Actor::User,
                    Action::SetFlag {
                        id: t,
                        flag: LOCAL_ONLY_FLAG.into(),
                        enabled: true,
                    },
                )
                .await
            })
        };
        let (_upsert_res, flag_res) = tokio::join!(u, f);
        flag_res??;

        assert!(super::is_local_only(
            &core.state.store.lock().thread(&race_tid)?
        ));
        assert!(
            TeamSharingDb::open_if_exists_read_only(&core.state.root)?
                .expect("sidecar exists")
                .get_share_by_target(ShareTargetKind::Thread, &race_tid)?
                .is_none(),
            "iteration {i}: live share survived race with Action::SetFlag(local_only = true)"
        );

        run_action(
            &core,
            Actor::User,
            Action::SetFlag {
                id: race_tid.clone(),
                flag: LOCAL_ONLY_FLAG.into(),
                enabled: false,
            },
        )
        .await?;
        assert!(
            TeamSharingDb::open_if_exists_read_only(&core.state.root)?
                .expect("sidecar exists")
                .get_share_by_target(ShareTargetKind::Thread, &race_tid)?
                .is_none(),
            "iteration {i}: unapproved share existed after clearing local_only"
        );
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_writes_serializes_cancel_under_mutation_and_store_locks_against_resume_admission()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let tid = {
        let mut st = core.state.store.lock();
        let tid = create_thread(&mut st, dir.path(), "Pause Race Thread")?;
        let mut th = st.thread(&tid)?;
        th.queue_paused = true;
        st.save_thread(&th)?;
        tid
    };
    let caller = ExternalCallerIdentity {
        peer_id: "peer-alice".into(),
        email: Some("alice@example.com".into()),
        company_domain: Some("example.com".into()),
        verified_org: true,
    };

    let up = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "thread",
                "targetId": tid,
                "audienceKind": "emails",
                "permission": "write",
                "acl": [{"kind": "email", "id": "alice@example.com"}],
            }),
        },
    )
    .await?;
    let sid = up["share"]["id"].as_str().unwrap().to_owned();

    // 1. Deterministic proof: hold a SQLite `BEGIN IMMEDIATE` write lock so `pause_live(true)`
    // blocks inside `db.pause_if`. Both `SHARE_MUTATION_LOCK` and `store.lock()` MUST remain held
    // across commit + synchronous cancellation, so a concurrent `pause_writes(false)` cannot
    // commit early and a subsequent external request admitted after resume is never canceled by
    // the earlier pause's stale `writesPaused=true` snapshot.
    let hosted_session = super::HostedSession::new_for_test(core.state.root.clone());
    let pre_id = super::enqueue_hosted_external_turn(
        &core,
        &hosted_session,
        ExternalTurnInput {
            caller: &caller,
            share_id: &sid,
            thread_id: &tid,
            external_request_id: "det-pre-pause",
            kind: ExternalContextKind::Request,
            text: "before pause",
            min_share_set_version: None,
        },
    )?
    .expect("initial external request admitted");

    let blocker = rusqlite::Connection::open(super::db_path(&core.state.root))?;
    blocker.execute_batch("BEGIN IMMEDIATE;")?;

    let pause_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pause_task = {
        let (c, s, started) = (core.clone(), sid.clone(), pause_started.clone());
        tokio::spawn(async move {
            started.store(true, std::sync::atomic::Ordering::Release);
            session::handle(
                &c,
                Actor::User,
                Request::Backend {
                    method: "team.share.pause_writes".into(),
                    params: json!({"id": s, "paused": true}),
                },
            )
            .await
        })
    };

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut consecutive_held = 0u32;
    loop {
        assert!(
            !pause_task.is_finished(),
            "pause_writes(true) finished unexpectedly while SQLite write lock was held"
        );
        if pause_started.load(std::sync::atomic::Ordering::Acquire)
            && core.state.store.try_lock().is_none()
            && rpcs::SHARE_MUTATION_LOCK.try_lock().is_none()
        {
            consecutive_held += 1;
            if consecutive_held >= 3 {
                break;
            }
        } else {
            consecutive_held = 0;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pause_writes(true) did not hold SHARE_MUTATION_LOCK -> store.lock() across db.pause_if"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    let resume_task = {
        let (c, s) = (core.clone(), sid.clone());
        tokio::spawn(async move {
            session::handle(
                &c,
                Actor::User,
                Request::Backend {
                    method: "team.share.pause_writes".into(),
                    params: json!({"id": s, "paused": false}),
                },
            )
            .await
        })
    };

    std::thread::sleep(std::time::Duration::from_millis(25));
    assert!(
        !resume_task.is_finished(),
        "pause_writes(false) must serialize behind pause_writes(true)'s critical section"
    );

    blocker.execute_batch("ROLLBACK;")?;
    drop(blocker);

    // Wait for resume to commit, immediately admit a new external request, then wait for pause_task
    // to finish any post-lock async cleanup.
    resume_task.await??;
    let post_id = super::enqueue_hosted_external_turn(
        &core,
        &hosted_session,
        ExternalTurnInput {
            caller: &caller,
            share_id: &sid,
            thread_id: &tid,
            external_request_id: "det-post-resume",
            kind: ExternalContextKind::Request,
            text: "after resume",
            min_share_set_version: None,
        },
    )?
    .expect("post-resume external request must be admitted");
    pause_task.await??;

    {
        let st = core.state.store.lock();
        assert!(
            st.queued_or_delivered(&tid, &pre_id)?.is_none(),
            "pre-pause request must be removed from queue"
        );
        assert_eq!(
            st.external_team_caller_for_request(&tid, &pre_id)?
                .and_then(|m| m.outcome)
                .as_deref(),
            Some("canceled"),
            "pre-pause request must be marked canceled"
        );
        assert!(
            st.queued_or_delivered(&tid, &post_id)?.is_some(),
            "post-resume request must remain queued and never be canceled by the earlier pause"
        );
        assert_ne!(
            st.external_team_caller_for_request(&tid, &post_id)?
                .and_then(|m| m.outcome)
                .as_deref(),
            Some("canceled"),
            "post-resume request must not be marked canceled"
        );
    }

    // 2. Concurrent race loop: `pause_writes(true)` -> `pause_writes(false)` -> external admission.
    // As soon as the resume task observes `writes_paused == true` on a read-only connection, it
    // calls `pause_writes(false)` and immediately admits a fresh external request. The earlier
    // pause MUST have already completed synchronous cancellation under the locks so the newly
    // admitted request is never canceled.
    for i in 0..24 {
        let pre_req = format!("race-pre-{i}");
        let post_req = format!("race-post-{i}");
        let pre_id = super::enqueue_hosted_external_turn(
            &core,
            &hosted_session,
            ExternalTurnInput {
                caller: &caller,
                share_id: &sid,
                thread_id: &tid,
                external_request_id: &pre_req,
                kind: ExternalContextKind::Request,
                text: "pre-pause work",
                min_share_set_version: None,
            },
        )?
        .expect("pre-pause request admitted");

        let pause = {
            let (c, s) = (core.clone(), sid.clone());
            tokio::spawn(async move {
                session::handle(
                    &c,
                    Actor::User,
                    Request::Backend {
                        method: "team.share.pause_writes".into(),
                        params: json!({"id": s, "paused": true}),
                    },
                )
                .await
            })
        };
        let resume_and_admit = {
            let (c, hs, s, t, cal, req) = (
                core.clone(),
                hosted_session.clone(),
                sid.clone(),
                tid.clone(),
                caller.clone(),
                post_req.clone(),
            );
            tokio::spawn(async move {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
                loop {
                    let paused = TeamSharingDb::open_if_exists_read_only(&c.state.root)?
                        .and_then(|db| db.get_share(&s).ok().flatten())
                        .is_some_and(|sh| sh.writes_paused);
                    if paused {
                        break;
                    }
                    ensure!(
                        tokio::time::Instant::now() < deadline,
                        "timed out waiting for pause_writes(true) commit"
                    );
                    tokio::task::yield_now().await;
                }
                session::handle(
                    &c,
                    Actor::User,
                    Request::Backend {
                        method: "team.share.pause_writes".into(),
                        params: json!({"id": s, "paused": false}),
                    },
                )
                .await?;
                let post_id = super::enqueue_hosted_external_turn(
                    &c,
                    &hs,
                    ExternalTurnInput {
                        caller: &cal,
                        share_id: &s,
                        thread_id: &t,
                        external_request_id: &req,
                        kind: ExternalContextKind::Request,
                        text: "post-resume work",
                        min_share_set_version: None,
                    },
                )?
                .map_err(|reason| anyhow::anyhow!("post-resume enqueue denied: {reason:?}"))?;
                Ok::<String, anyhow::Error>(post_id)
            })
        };

        let (pause_res, resume_res) = tokio::join!(pause, resume_and_admit);
        pause_res??;
        let post_id = resume_res??;

        let st = core.state.store.lock();
        assert!(
            st.queued_or_delivered(&tid, &pre_id)?.is_none(),
            "iteration {i}: pre-pause request must be canceled"
        );
        assert!(
            st.queued_or_delivered(&tid, &post_id)?.is_some(),
            "iteration {i}: newly admitted post-resume request was erroneously canceled by earlier pause"
        );
        assert_ne!(
            st.external_team_caller_for_request(&tid, &post_id)?
                .and_then(|m| m.outcome)
                .as_deref(),
            Some("canceled"),
            "iteration {i}: post-resume request outcome must not be canceled"
        );
    }

    Ok(())
}

#[tokio::test]
async fn rollback_fence_and_sidecar_schema_version_protect_active_shares() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let host = core.state.host.clone();
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "Fenced Thread")?;
    let wid = core.state.store.lock().create_warp("Fenced Warp")?.id;

    let threads_uv = |c: &Core| -> Result<i64> {
        Ok(c.state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    };
    let sidecar_uv = |root: &std::path::Path| -> Result<i64> {
        let conn = rusqlite::Connection::open(super::db_path(root))?;
        Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    };
    // Rollback model against base `daeeaeb268d`:
    // - `daeeaeb268d`'s `threads.sqlite` reader (`Store::open`) accepts only `user_version` 2..=7,
    //   so raising `threads.sqlite` to `user_version = 8` while any share is active is the real
    //   rollback fence against `daeeaeb268d` (whose `team-sharing.sqlite` reader did not check
    //   `PRAGMA user_version`).
    // - `team-sharing.sqlite` `SCHEMA_VERSION = 2` is checked on both read-only and read-write
    //   open in this binary to fail closed on future (`v3+`) schema bumps.
    let daeeaeb268d_open_threads = |root: &std::path::Path| -> Result<()> {
        let conn = rusqlite::Connection::open(root.join("threads.sqlite"))?;
        let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(
            (2..=7).contains(&ver),
            "Unsupported thread database version {ver}; daeeaeb268d Store::open refuses to open"
        );
        Ok(())
    };

    assert_eq!(threads_uv(&core)?, 2);
    daeeaeb268d_open_threads(dir.path())?;

    // 1. Upgrade and forward-compat of team-sharing.sqlite: pre-existing v1 (or unversioned v0
    //    from daeeaeb268d) opens cleanly and upgrades to SCHEMA_VERSION (2), while a future v3
    //    sidecar fails closed on both read-only and read-write open.
    {
        let legacy_dir = tempfile::tempdir()?;
        {
            let conn = rusqlite::Connection::open(super::db_path(legacy_dir.path()))?;
            conn.execute_batch("PRAGMA user_version=1;")?;
        }
        let db = TeamSharingDb::open(legacy_dir.path(), &host)?;
        drop(db);
        assert_eq!(sidecar_uv(legacy_dir.path())?, super::SCHEMA_VERSION);

        // Future v4 sidecar (above HOST_CLEAR_FENCE_SCHEMA_VERSION = 3) fails closed on both RO and RW open!
        {
            let conn = rusqlite::Connection::open(super::db_path(legacy_dir.path()))?;
            conn.execute_batch(&format!(
                "PRAGMA user_version={};",
                super::db::HOST_CLEAR_FENCE_SCHEMA_VERSION + 1
            ))?;
        }
        assert!(TeamSharingDb::open_if_exists_read_only(legacy_dir.path()).is_err());
        assert!(TeamSharingDb::open_if_exists(legacy_dir.path()).is_err());
        assert!(TeamSharingDb::open(legacy_dir.path(), &host).is_err());
    }

    // 2. Failure injection: if bumping threads.sqlite user_version=8 fails, upsert_live fails and
    //    writes NO active share!
    crate::store::fail_next_flag_schema_sync(true);
    let failed_upsert = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "warp",
                "targetId": wid,
                "audienceKind": "org",
                "permission": "read",
            }),
        },
    )
    .await;
    assert!(failed_upsert.is_err());
    assert_eq!(threads_uv(&core)?, 2);
    assert!(
        !TeamSharingDb::open_if_exists_read_only(dir.path())?
            .is_some_and(|d| d.has_any_shares().unwrap_or(false))
    );

    // 3. Creating an active share raises threads.sqlite user_version to 8 (blocking rollback to
    //    daeeaeb268d's Store::open) and records team-sharing.sqlite SCHEMA_VERSION (2) for future bumps.
    let warp_share = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "warp",
                "targetId": wid,
                "audienceKind": "org",
                "permission": "read",
            }),
        },
    )
    .await?;
    let w_sid = warp_share["share"]["id"].as_str().unwrap().to_owned();
    assert_eq!(threads_uv(&core)?, 8);
    assert_eq!(sidecar_uv(dir.path())?, super::SCHEMA_VERSION);
    assert!(daeeaeb268d_open_threads(dir.path()).is_err());

    // Current binary reopens user_version=8 cleanly and unrelated store mutations keep user_version=8.
    drop(Store::open(dir.path())?);
    core.state.store.lock().sync_flag_schema_version()?;
    assert_eq!(threads_uv(&core)?, 8);

    // Add a second share (thread share): revoking the first share keeps user_version=8 while the
    // second share remains active.
    let thread_share = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "thread",
                "targetId": tid,
                "audienceKind": "org",
                "permission": "read",
            }),
        },
    )
    .await?;
    let t_sid = thread_share["share"]["id"].as_str().unwrap().to_owned();
    session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.revoke".into(),
            params: json!({"id": w_sid}),
        },
    )
    .await?;
    assert_eq!(threads_uv(&core)?, 8);

    // 4. Revoking the last active share drops threads.sqlite user_version cleanly back to 2!
    session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.revoke".into(),
            params: json!({"id": t_sid}),
        },
    )
    .await?;
    assert_eq!(threads_uv(&core)?, 2);
    daeeaeb268d_open_threads(dir.path())?;

    // 5. Deleting a shared warp OR marking the last shared thread local_only also clears the v8 fence!
    let _ = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "warp",
                "targetId": wid,
                "audienceKind": "org",
                "permission": "read",
            }),
        },
    )
    .await?;
    assert_eq!(threads_uv(&core)?, 8);
    run_action(&core, Actor::User, Action::DeleteWarp { warp: wid }).await?;
    assert_eq!(threads_uv(&core)?, 2);

    let _ = session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.share.upsert".into(),
            params: json!({
                "targetKind": "thread",
                "targetId": tid,
                "audienceKind": "org",
                "permission": "read",
            }),
        },
    )
    .await?;
    assert_eq!(threads_uv(&core)?, 8);
    session::handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "team.thread.set_local_only".into(),
            params: json!({"threadId": tid, "localOnly": true}),
        },
    )
    .await?;
    // Active share was revoked -> v8 fence dropped to v6 (local_only fence).
    assert_eq!(threads_uv(&core)?, 6);

    // 6. P3 self-healing: clear_blocking_move_state (used by migrate::forget_team) immediately
    //    clears team_shares_active and drops threads.sqlite user_version from 8 -> 2.
    {
        let move_dir = tempfile::tempdir()?;
        let move_core = crate::projector_tests::core(move_dir.path())?;
        let move_wid = move_core.state.store.lock().create_warp("Move Warp")?.id;
        session::handle(
            &move_core,
            Actor::User,
            Request::Backend {
                method: "team.share.upsert".into(),
                params: json!({
                    "targetKind": "warp",
                    "targetId": move_wid,
                    "audienceKind": "org",
                    "permission": "read",
                }),
            },
        )
        .await?;
        assert_eq!(threads_uv(&move_core)?, 8);
        drop(move_core);

        let cleared = super::clear_blocking_move_state(move_dir.path())?;
        assert!(!cleared.is_empty());
        let conn = rusqlite::Connection::open(move_dir.path().join("threads.sqlite"))?;
        let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(
            ver, 2,
            "clear_blocking_move_state must drop user_version back to 2"
        );
        daeeaeb268d_open_threads(move_dir.path())?;
    }

    // 7. P3 self-healing at Core startup:
    //    (a) stale team_shares_active with missing/empty sidecar drops 8 -> 2;
    //    (b) active share in sidecar with missing fence raises 2 -> 8;
    //    (c) host-identity mismatch removes stale sidecar in State::new and Core::new drops 8 -> 2.
    {
        let heal_dir = tempfile::tempdir()?;
        let c1 = crate::stop_all_tests::core(heal_dir.path())?;
        super::set_active_shares_fence(&c1.state.store.lock().conn, true)?;
        assert_eq!(threads_uv(&c1)?, 8);
        let c2 =
            crate::stop_all_tests::reopen_with(c1, || crate::stop_all_tests::core(heal_dir.path()))
                .await?;
        assert_eq!(
            threads_uv(&c2)?,
            2,
            "Core::new must self-heal stale team_shares_active when no shares exist"
        );
        let h = c2.state.host.clone();
        let wid2 = c2.state.store.lock().create_warp("Pre-fence Warp")?.id;
        let mut db = TeamSharingDb::open(heal_dir.path(), &h)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Warp,
            target_id: wid2,
            audience_kind: AudienceKind::Org,
            acl: Vec::new(),
            permission: SharePermission::Read,
            writes_paused: false,
            host_ids: vec![h],
        })?;
        assert_eq!(threads_uv(&c2)?, 2);
        drop(db);
        let c3 =
            crate::stop_all_tests::reopen_with(c2, || crate::stop_all_tests::core(heal_dir.path()))
                .await?;
        assert_eq!(
            threads_uv(&c3)?,
            8,
            "Core::new must raise user_version=8 when pre-existing sidecar has active shares"
        );
        // Replace sidecar host_id to simulate host-identity mismatch on restart.
        let sconn = rusqlite::Connection::open(super::db_path(heal_dir.path()))?;
        sconn.execute(
            "INSERT OR REPLACE INTO team_meta(key,value) VALUES('host_id','different-host')",
            [],
        )?;
        drop(sconn);
        let c4 =
            crate::stop_all_tests::reopen_with(c3, || crate::stop_all_tests::core(heal_dir.path()))
                .await?;
        assert!(!super::db_path(heal_dir.path()).exists());
        assert_eq!(
            threads_uv(&c4)?,
            2,
            "Core::new must clear stale team_shares_active after reconcile_host_identity wipes sidecar"
        );
    }
    Ok(())
}

#[tokio::test]
async fn forwarded_warp_assign_and_spawn_require_peer_team_sharing_human_approval() -> Result<()> {
    struct PeerGateStub {
        caps: Vec<String>,
        calls: Mutex<Vec<(String, Value)>>,
    }
    impl crate::peers::Session for PeerGateStub {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async move {
                match request {
                    Request::Warp { caller, input } => {
                        self.calls.lock().unwrap().push((caller, input));
                        Ok(json!({"id": "remote-ok"}))
                    }
                    other => anyhow::bail!("unexpected request: {}", other.name()),
                }
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {"capabilities": self.caps},
            })
        }
    }

    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Hub Caller")?;
    let wid = core.state.store.lock().create_warp("Team Warp")?.id;

    // Register three peers covering the rolling-upgrade matrix:
    //  1. legacy-peer: older pre-sharing build (neither TEAM_SHARING nor TEAM_SHARING_HUMAN_APPROVAL)
    //  2. old-peer: pre-gate sharing build (TEAM_SHARING WITHOUT TEAM_SHARING_HUMAN_APPROVAL)
    //  3. new-peer: current build (TEAM_SHARING + TEAM_SHARING_HUMAN_APPROVAL)
    let legacy_stub = Arc::new(PeerGateStub {
        caps: vec![crate::link::THREAD_FLAGS.into(), crate::link::PULL.into()],
        calls: Mutex::new(Vec::new()),
    });
    let old_stub = Arc::new(PeerGateStub {
        caps: vec![
            crate::link::THREAD_FLAGS.into(),
            crate::link::PULL.into(),
            crate::link::TEAM_SHARING.into(),
        ],
        calls: Mutex::new(Vec::new()),
    });
    let new_stub = Arc::new(PeerGateStub {
        caps: crate::peers::dial_capabilities(),
        calls: Mutex::new(Vec::new()),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "legacy-host".into(),
        "legacy-peer".into(),
        legacy_stub.clone(),
    )))?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "old-host".into(),
        "old-peer".into(),
        old_stub.clone(),
    )))?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "new-host".into(),
        "new-peer".into(),
        new_stub.clone(),
    )))?;

    // Replicate one thread owned by each peer.
    let legacy_remote_dir = tempfile::tempdir()?;
    let mut legacy_remote_store = Store::open(legacy_remote_dir.path())?;
    let legacy_tid = create_thread(
        &mut legacy_remote_store,
        legacy_remote_dir.path(),
        "Legacy Worker",
    )?;
    let mut legacy_thread = legacy_remote_store.thread(&legacy_tid)?;
    legacy_thread.host = "legacy-host".into();
    core.state.store.lock().replica_put_thread(&legacy_thread)?;

    let old_remote_dir = tempfile::tempdir()?;
    let mut old_remote_store = Store::open(old_remote_dir.path())?;
    let old_tid = create_thread(&mut old_remote_store, old_remote_dir.path(), "Old Worker")?;
    let mut old_thread = old_remote_store.thread(&old_tid)?;
    old_thread.host = "old-host".into();
    core.state.store.lock().replica_put_thread(&old_thread)?;

    let new_remote_dir = tempfile::tempdir()?;
    let mut new_remote_store = Store::open(new_remote_dir.path())?;
    let new_tid = create_thread(&mut new_remote_store, new_remote_dir.path(), "New Worker")?;
    let mut new_thread = new_remote_store.thread(&new_tid)?;
    new_thread.host = "new-host".into();
    core.state.store.lock().replica_put_thread(&new_thread)?;

    // 1. Wire capability contract (`Request::requires()`): ordinary spawn/assign do NOT
    //    unconditionally demand TEAM_SHARING_HUMAN_APPROVAL (so older pre-sharing peers keep
    //    working during rolling upgrades), while inheritedFlags/requiredFlags still require
    //    THREAD_FLAGS!
    assert_eq!(
        Request::Warp {
            caller: caller.clone(),
            input: json!({"op": "spawn", "title": "Child", "prompt": "hi", "warp": wid}),
        }
        .requires(),
        None
    );
    assert_eq!(
        Request::Warp {
            caller: caller.clone(),
            input: json!({"op": "assign", "thread": old_tid, "warp": wid}),
        }
        .requires(),
        None
    );
    assert_eq!(
        Request::Warp {
            caller: caller.clone(),
            input: json!({
                "op": "spawn",
                "title": "Flagged Child",
                "prompt": "hi",
                "warp": wid,
                "inheritedFlags": ["local_only"],
            }),
        }
        .requires(),
        Some(crate::link::THREAD_FLAGS)
    );
    assert_eq!(
        Request::Warp {
            caller: caller.clone(),
            input: json!({
                "op": "assign",
                "thread": old_tid,
                "warp": wid,
                "requiredFlags": ["private"],
            }),
        }
        .requires(),
        Some(crate::link::THREAD_FLAGS)
    );
    assert_eq!(
        Request::Warp {
            caller: caller.clone(),
            input: json!({"op": "assign", "thread": old_tid, "warp": null}),
        }
        .requires(),
        None
    );
    assert_eq!(
        Request::Warp {
            caller: caller.clone(),
            input: json!({"op": "list"}),
        }
        .requires(),
        None
    );

    // 2. Rolling-upgrade compatibility (a): an older pre-sharing peer (advertising neither
    //    TEAM_SHARING nor TEAM_SHARING_HUMAN_APPROVAL) STILL accepts forwarded Assign and Spawn!
    crate::warps::execute(
        &core,
        &caller,
        json!({"op": "assign", "thread": legacy_tid, "warp": wid}),
    )
    .await?;
    crate::warps::execute(
        &core,
        &caller,
        json!({
            "op": "spawn",
            "title": "Legacy Spawn",
            "prompt": "do work",
            "host": "legacy-peer",
            "warp": wid,
        }),
    )
    .await?;
    assert_eq!(
        legacy_stub.calls.lock().unwrap().len(),
        2,
        "pre-sharing peer must still accept forwarded warp assign and spawn"
    );

    // 3. Pre-gate sharing peer (b) advertising TEAM_SHARING WITHOUT TEAM_SHARING_HUMAN_APPROVAL:
    //    forwarding WarpOp::Assign (into a warp) and WarpOp::Spawn MUST be refused before forwarding!
    let assign_err = crate::warps::execute(
        &core,
        &caller,
        json!({"op": "assign", "thread": old_tid, "warp": wid}),
    )
    .await
    .expect_err("forwarding WarpOp::Assign into warp to pre-gate sharing peer must be refused");
    assert!(
        assign_err.to_string().contains("old-peer"),
        "expected error naming peer, got: {assign_err:#}"
    );
    assert!(
        old_stub.calls.lock().unwrap().is_empty(),
        "pre-gate sharing peer must never receive refused Assign"
    );

    let spawn_err = crate::warps::execute(
        &core,
        &caller,
        json!({
            "op": "spawn",
            "title": "Blocked Spawn",
            "prompt": "do work",
            "host": "old-peer",
            "warp": wid,
        }),
    )
    .await
    .expect_err("forwarding WarpOp::Spawn to pre-gate sharing peer must be refused");
    assert!(
        spawn_err.to_string().contains("old-peer"),
        "expected error naming peer, got: {spawn_err:#}"
    );
    assert!(
        old_stub.calls.lock().unwrap().is_empty(),
        "pre-gate sharing peer must never receive refused Spawn"
    );

    // 4. Unassigning (warp: null) on old-peer cannot widen exposure and remains allowed.
    crate::warps::execute(
        &core,
        &caller,
        json!({"op": "assign", "thread": old_tid, "warp": null}),
    )
    .await?;
    assert_eq!(old_stub.calls.lock().unwrap().len(), 1);

    // 5. Capable peer advertising TEAM_SHARING + TEAM_SHARING_HUMAN_APPROVAL accepts Assign & Spawn!
    crate::warps::execute(
        &core,
        &caller,
        json!({"op": "assign", "thread": new_tid, "warp": wid}),
    )
    .await?;
    crate::warps::execute(
        &core,
        &caller,
        json!({
            "op": "spawn",
            "title": "Allowed Spawn",
            "prompt": "do work",
            "host": "new-peer",
            "warp": wid,
        }),
    )
    .await?;
    assert_eq!(new_stub.calls.lock().unwrap().len(), 2);
    Ok(())
}

#[tokio::test]
async fn external_routing_refused_after_switching_to_shared_daemon_mode() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Personal Caller")?;
    let local_peer = create_thread(&mut core.state.store.lock(), dir.path(), "Local Thread")?;
    let now = chrono::Utc::now().timestamp_millis();

    // Cache active external thread & brief routes while in personal mode.
    let mut db = TeamSharingDb::open(dir.path(), &core.state.host)?;
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-mode-1".into(),
        version: 1,
        object_kind: "thread".into(),
        object_id: "ext-thread-shared-mode".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;
    db.upsert_remote_route(&RemoteRoute {
        namespace: "corp".into(),
        root_share_id: "share-mode-1".into(),
        version: 1,
        object_kind: "brief".into(),
        object_id: "ext-brief-shared-mode".into(),
        owner_id: "alice@company.com".into(),
        host_id: "host-alice".into(),
        expires_at_ms: now + 60_000,
    })?;

    let transport = Arc::new(MockTransport::default());
    let _guard = TransportGuard(core.state.host.clone());
    set_external_transport(Some(core.state.host.clone()), Some(transport.clone()));
    mark_active_turn(&core, &caller)?;

    // Baseline in personal mode: external read_thread, read_brief, and warp send all succeed.
    assert_eq!(
        crate::workflow::execute(
            &core,
            &caller,
            "details",
            json!({"id": "ext-thread-shared-mode", "view": "records"}),
            true,
        )
        .await?["external"],
        true
    );
    assert_eq!(
        crate::briefs::read_for(&core, Some(&caller), json!({"id": "ext-brief-shared-mode"}))
            .await?["external"],
        true
    );
    assert_eq!(
        crate::warps::execute(
            &core,
            &caller,
            json!({
                "op": "send",
                "thread": "ext-thread-shared-mode",
                "kind": "message",
                "text": "personal-mode hello",
            }),
        )
        .await?["external"],
        true
    );
    assert_eq!(transport.sent.lock().unwrap().len(), 1);

    // 1. Switch into shared-daemon mode via config (`shared_daemon.enabled = true`) while
    //    keeping `iroh_enabled` untouched, cached routes intact, and transport registered.
    core.state.config.lock().shared_daemon.enabled = true;
    assert!(
        crate::workflow::execute(
            &core,
            &caller,
            "details",
            json!({"id": "ext-thread-shared-mode", "view": "records"}),
            true,
        )
        .await
        .is_err(),
        "external read_thread must be refused when config.shared_daemon.enabled is true"
    );
    assert!(
        crate::briefs::read_for(&core, Some(&caller), json!({"id": "ext-brief-shared-mode"}))
            .await
            .is_err(),
        "external read_brief must be refused when config.shared_daemon.enabled is true"
    );
    assert!(
        crate::warps::execute(
            &core,
            &caller,
            json!({
                "op": "send",
                "thread": "ext-thread-shared-mode",
                "kind": "message",
                "text": "blocked under config shared_daemon",
            }),
        )
        .await
        .is_err(),
        "external warp send must be refused when config.shared_daemon.enabled is true"
    );
    assert_eq!(transport.sent.lock().unwrap().len(), 1);
    // Local read_thread still works normally in shared mode!
    let local_out = crate::workflow::execute(
        &core,
        &caller,
        "details",
        json!({"id": local_peer, "view": "records"}),
        true,
    )
    .await?;
    assert_eq!(local_out["thread"]["id"], local_peer);

    // 2. Restore config flag, then switch into shared-daemon mode via live `peers.set_shared(true)`.
    core.state.config.lock().shared_daemon.enabled = false;
    core.state.peers.set_shared(true);
    assert!(
        crate::workflow::execute(
            &core,
            &caller,
            "details",
            json!({"id": "ext-thread-shared-mode", "view": "records"}),
            true,
        )
        .await
        .is_err(),
        "external read_thread must be refused when peers.is_shared() is true"
    );
    assert!(
        crate::briefs::read_for(&core, Some(&caller), json!({"id": "ext-brief-shared-mode"}))
            .await
            .is_err(),
        "external read_brief must be refused when peers.is_shared() is true"
    );
    assert!(
        crate::warps::execute(
            &core,
            &caller,
            json!({
                "op": "send",
                "thread": "ext-thread-shared-mode",
                "kind": "request",
                "text": "blocked under live peers shared flag",
            }),
        )
        .await
        .is_err(),
        "external warp send must be refused when peers.is_shared() is true"
    );
    assert_eq!(transport.sent.lock().unwrap().len(), 1);

    // 3. Returning to personal mode restores external routing cleanly.
    core.state.peers.set_shared(false);
    assert_eq!(
        crate::workflow::execute(
            &core,
            &caller,
            "details",
            json!({"id": "ext-thread-shared-mode", "view": "records"}),
            true,
        )
        .await?["external"],
        true
    );
    Ok(())
}

#[tokio::test]
async fn assign_and_raise_never_moves_peer_owned_child_into_shared_warp() -> Result<()> {
    struct PeerLink {
        to: crate::app::WeakCore,
        from: String,
        caps: Vec<String>,
    }
    impl crate::peers::Session for PeerLink {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async move {
                let to = self
                    .to
                    .upgrade()
                    .ok_or_else(|| anyhow::anyhow!("peer disconnected"))?;
                session::handle(&to, Actor::Peer(self.from.clone()), request).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": { "shared": false, "capabilities": self.caps }
            })
        }
    }

    let dir_a = tempfile::tempdir()?;
    let dir_b = tempfile::tempdir()?;
    let core_a = crate::projector_tests::core(dir_a.path())?;
    let core_b = crate::projector_tests::core(dir_b.path())?;
    let host_a = core_a.state.host.clone();
    let host_b = core_b.state.host.clone();
    let full_caps: Vec<String> = crate::peers::DIAL_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    core_a
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            host_b.clone(),
            "host-b".into(),
            Arc::new(PeerLink {
                to: core_b.downgrade(),
                from: host_a.clone(),
                caps: full_caps.clone(),
            }),
        )))?;
    core_a
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            "old-b".into(),
            "old-b".into(),
            Arc::new(PeerLink {
                to: core_b.downgrade(),
                from: host_a.clone(),
                caps: vec![crate::link::PULL.into(), crate::link::SIDEBAR_ORDER.into()],
            }),
        )))?;
    core_a
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            "old-ts-b".into(),
            "old-ts-b".into(),
            Arc::new(PeerLink {
                to: core_b.downgrade(),
                from: host_a.clone(),
                caps: vec![
                    crate::link::PULL.into(),
                    crate::link::SIDEBAR_ORDER.into(),
                    crate::link::TEAM_SHARING.into(),
                ],
            }),
        )))?;
    core_b
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            host_a.clone(),
            "host-a".into(),
            Arc::new(PeerLink {
                to: core_a.downgrade(),
                from: host_b.clone(),
                caps: full_caps,
            }),
        )))?;

    // Host A owns parent P and caller_a.
    let caller_a = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Caller A")?;
    let parent_p = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Parent P")?;

    // Host B owns caller_b, b_anchor, and warp W (shared ONLY on B!).
    let caller_b = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "Caller B")?;
    let b_anchor = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "B Anchor")?;
    let shared_warp = core_b.state.store.lock().create_warp("B Shared Warp")?.id;
    run_action(
        &core_b,
        Actor::User,
        Action::AssignWarp {
            id: b_anchor.clone(),
            warp: Some(shared_warp.clone()),
        },
    )
    .await?;
    TeamSharingDb::open(dir_b.path(), &host_b)?.upsert_share(UpsertShareInput {
        id: Some("b-only-warp-share".into()),
        target_kind: ShareTargetKind::Warp,
        target_id: shared_warp.clone(),
        host_ids: vec![host_b.clone()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: Vec::new(),
    })?;

    // Replicate both ways so A sees W and B sees P (as replica), THEN create unseen
    // B-owned child C on B (parent = A's P) so A does not yet see C.
    crate::session_tests::catch_up(&core_a, &core_b).await?;
    crate::session_tests::catch_up(&core_b, &core_a).await?;
    let child_c = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "Child C")?;
    {
        let st = core_b.state.store.lock();
        let mut c = st.thread(&child_c)?;
        c.parent = Some(parent_p.clone());
        st.save_thread(&c)?;
    }
    assert_eq!(core_b.state.store.lock().thread(&child_c)?.warp, None);

    // 1. Remote branch: agent on A runs `warp assign` on P with `top: true, host: "host-b"`.
    //    P is assigned on A and raised in B's sidebar, but B's unseen locally owned child C
    //    MUST NOT be moved into B's shared warp W without human approval!
    crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": parent_p,
            "warp": shared_warp,
            "top": true,
            "host": "host-b",
        }),
    )
    .await?;
    assert_eq!(
        core_a.state.store.lock().thread(&parent_p)?.warp.as_deref(),
        Some(shared_warp.as_str())
    );
    assert_eq!(
        core_b.state.store.lock().thread(&child_c)?.warp,
        None,
        "remote assign_and_raise must NEVER move host B's owned child C into B's shared warp"
    );

    // Even after P's new warp replicates to B and C replicates to A, re-running remote
    // assign_and_raise for the SAME warp leaves C untouched on B!
    crate::session_tests::catch_up(&core_a, &core_b).await?;
    crate::session_tests::catch_up(&core_b, &core_a).await?;
    assert_eq!(
        core_b.state.store.lock().thread(&parent_p)?.warp.as_deref(),
        Some(shared_warp.as_str())
    );
    crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": parent_p,
            "warp": shared_warp,
            "top": true,
            "host": "host-b",
        }),
    )
    .await?;
    assert_eq!(
        core_b.state.store.lock().thread(&child_c)?.warp,
        None,
        "re-running remote assign_and_raise after catch_up must still leave C out of shared warp"
    );

    // Rolling-upgrade peers lacking TEAM_SHARING_HUMAN_APPROVAL must fail closed and leave C untouched!
    let old_b_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": parent_p,
            "warp": shared_warp,
            "top": true,
            "host": "old-b",
        }),
    )
    .await
    .expect_err("assign_and_raise to peer lacking TEAM_SHARING_HUMAN_APPROVAL must refuse when peer-owned child exists");
    assert!(
        format!("{old_b_err:#}").contains("position-only sidebar raise"),
        "unexpected old-b error: {old_b_err:#}"
    );
    let old_ts_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": parent_p,
            "warp": shared_warp,
            "top": true,
            "host": "old-ts-b",
        }),
    )
    .await
    .expect_err(
        "assign_and_raise to TEAM_SHARING peer lacking TEAM_SHARING_HUMAN_APPROVAL must refuse",
    );
    assert!(
        format!("{old_ts_err:#}").contains("cannot enforce team-sharing approval"),
        "unexpected old-ts-b error: {old_ts_err:#}"
    );
    assert_eq!(core_b.state.store.lock().thread(&child_c)?.warp, None);

    // Fresh thread not yet in W targeting old-b (legacy MoveThread fallback) must refuse BEFORE
    // executing assign, so no half-applied warp assignment is saved on host A!
    let fresh_parent = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Fresh Parent")?;
    let fresh_child = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "Fresh Child")?;
    {
        let st = core_b.state.store.lock();
        let mut c = st.thread(&fresh_child)?;
        c.parent = Some(fresh_parent.clone());
        st.save_thread(&c)?;
    }
    crate::session_tests::catch_up(&core_a, &core_b).await?;
    crate::session_tests::catch_up(&core_b, &core_a).await?;
    assert_eq!(core_a.state.store.lock().thread(&fresh_parent)?.warp, None);
    let fresh_old_b_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": fresh_parent,
            "warp": shared_warp,
            "top": true,
            "host": "old-b",
        }),
    )
    .await
    .expect_err("assign_and_raise to legacy old-b on fresh thread must refuse before assign");
    assert!(
        format!("{fresh_old_b_err:#}").contains("position-only sidebar raise"),
        "unexpected fresh old-b error: {fresh_old_b_err:#}"
    );
    assert_eq!(
        core_a.state.store.lock().thread(&fresh_parent)?.warp,
        None,
        "refused legacy fallback must NOT leave a half-applied warp assignment saved on host A"
    );
    assert_eq!(core_b.state.store.lock().thread(&fresh_child)?.warp, None);

    // 2. Local branch: agent on B runs `warp assign` on A's parent P with `top: true, host: host_b`.
    //    Step 1 forwards assign to A; step 2 raises locally on B without changing C's warp!
    crate::warps::execute(
        &core_b,
        &caller_b,
        json!({
            "op": "assign",
            "thread": parent_p,
            "warp": shared_warp,
            "top": true,
            "host": host_b,
        }),
    )
    .await?;
    assert_eq!(
        core_b.state.store.lock().thread(&child_c)?.warp,
        None,
        "local assign_and_raise branch must NEVER move host B's owned child C into B's shared warp"
    );

    // 3. Rolling-upgrade safety: remote sidebar raise (`top: true, host: "old-b"`) refuses
    //    un-upgraded peers lacking `TEAM_SHARING_HUMAN_APPROVAL` (since older decoders ignore
    //    `raise_only` and run membership-changing `Store::reorder`), while upgraded `host-b`
    //    assigns `solo` into `unshared_warp` and raises it to position 0 cleanly.
    let solo = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Solo Local")?;
    let unshared_warp = core_a
        .state
        .store
        .lock()
        .create_warp("Unshared Solo Warp")?
        .id;
    crate::session_tests::catch_up(&core_b, &core_a).await?;
    let old_solo_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": solo,
            "warp": unshared_warp,
            "top": true,
            "host": "old-b",
        }),
    )
    .await
    .expect_err("remote sidebar raise onto peer lacking TEAM_SHARING_HUMAN_APPROVAL must refuse");
    assert!(
        format!("{old_solo_err:#}").contains("position-only sidebar raise"),
        "unexpected old-b solo error: {old_solo_err:#}"
    );
    crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": solo,
            "warp": unshared_warp,
            "top": true,
            "host": "host-b",
        }),
    )
    .await?;
    assert_eq!(
        core_a.state.store.lock().thread(&solo)?.warp.as_deref(),
        Some(unshared_warp.as_str()),
        "all-local unshared solo thread must assign cleanly when raising on upgraded host-b"
    );
    assert_eq!(
        core_b.state.store.lock().thread(&solo)?.position,
        0,
        "all-local unshared solo thread must be raised to position 0 on upgraded host-b"
    );
    Ok(())
}

#[tokio::test]
async fn reviewer_cleanups_prefix_match_dissolved_warp_and_fence_clearing() -> Result<()> {
    // 1. is_human_only_approval_id accepts bare and thread-prefixed IDs, rejects substring injection.
    assert!(is_human_only_approval_id(&format!(
        "{HUMAN_ONLY_APPROVAL_PREFIX}1234"
    )));
    assert!(is_human_only_approval_id(&format!(
        "thread-uuid:{HUMAN_ONLY_APPROVAL_PREFIX}1234"
    )));
    assert!(!is_human_only_approval_id(&format!(
        "other:nested:{HUMAN_ONLY_APPROVAL_PREFIX}1234"
    )));
    assert!(!is_human_only_approval_id(&format!(
        "spoof-{HUMAN_ONLY_APPROVAL_PREFIX}1234"
    )));

    // 2. on_clear_local_history (both scopes) and reconcile_host_identity clear team_shares_active fence.
    let uv = |root: &std::path::Path| -> Result<i64> {
        let c = crate::store::connect(
            root.join("threads.sqlite"),
            rusqlite::OpenFlags::default(),
            None,
        )?;
        Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    };
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let host = core.state.host.clone();
    let tid = create_thread(&mut core.state.store.lock(), dir.path(), "Fence Thread")?;
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    assert_eq!(uv(dir.path())?, 8);
    crate::team_sharing::on_clear_local_history(dir.path(), true)?;
    assert_eq!(
        uv(dir.path())?,
        2,
        "keep_host_identity history clear must drop active-share fence"
    );

    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    assert_eq!(uv(dir.path())?, 8);
    crate::team_sharing::on_clear_local_history(dir.path(), false)?;
    assert_eq!(
        uv(dir.path())?,
        2,
        "full reset history clear must drop active-share fence"
    );

    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    assert_eq!(uv(dir.path())?, 8);
    assert!(crate::team_sharing::reconcile_host_identity(
        dir.path(),
        "replaced-host-id"
    )?);
    assert_eq!(
        uv(dir.path())?,
        2,
        "reconcile_host_identity wipe must drop active-share fence"
    );

    // 3. Target warp dissolved during human approval wait is caught inside the commit lock.
    let warp_id = core
        .state
        .store
        .lock()
        .create_warp("Ephemeral Shared Warp")?
        .id;
    let holder = create_thread(&mut core.state.store.lock(), dir.path(), "Warp Holder")?;
    run_action(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: holder.clone(),
            warp: Some(warp_id.clone()),
        },
    )
    .await?;
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Warp,
            target_id: warp_id.clone(),
            host_ids: vec![host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    let candidate = create_thread(&mut core.state.store.lock(), dir.path(), "Candidate")?;
    let core_task = core.clone();
    let cand_task = candidate.clone();
    let warp_task = warp_id.clone();
    let assign_task = tokio::spawn(async move {
        crate::warps::execute(
            &core_task,
            &cand_task,
            json!({"op": "assign", "thread": cand_task, "warp": warp_task}),
        )
        .await
    });
    let req_id = wait_for_pending_approval(&core, &candidate).await;
    // Dissolve the warp while approval is pending!
    run_action(
        &core,
        Actor::User,
        Action::DeleteWarp {
            warp: warp_id.clone(),
        },
    )
    .await?;
    // Approve after dissolution -> commit block must re-verify `store.warp(w)?` and fail!
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: candidate.clone(),
            request: req_id,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let assign_err = assign_task
        .await?
        .expect_err("assign into warp dissolved during approval wait must fail");
    assert!(
        format!("{assign_err:#}")
            .to_ascii_lowercase()
            .contains("warp"),
        "expected warp-not-found error, got: {assign_err:#}"
    );
    assert_eq!(core.state.store.lock().thread(&candidate)?.warp, None);
    Ok(())
}

#[tokio::test]
async fn raise_only_warp_requires_human_approval_and_refuses_unsent_on_reconnect() -> Result<()> {
    let plain_raise = Request::Warp {
        caller: "caller-1".into(),
        input: json!({
            "op": "assign",
            "thread": "thread-1",
            "warp": "warp-1",
            "top": true,
            "host": "peer-host",
            "raiseOnly": true,
        }),
    };
    let flagged_raise = Request::Warp {
        caller: "caller-1".into(),
        input: json!({
            "op": "assign",
            "thread": "thread-1",
            "warp": "warp-1",
            "top": true,
            "host": "peer-host",
            "raiseOnly": true,
            "requiredFlags": ["private"],
        }),
    };
    let non_raise = Request::Warp {
        caller: "caller-1".into(),
        input: json!({
            "op": "assign",
            "thread": "thread-1",
            "warp": "warp-1",
            "raiseOnly": false,
        }),
    };
    let flagged_assign = Request::Warp {
        caller: "caller-1".into(),
        input: json!({
            "op": "assign",
            "thread": "thread-1",
            "warp": "warp-1",
            "requiredFlags": ["private"],
        }),
    };
    let flagged_spawn = Request::Warp {
        caller: "caller-1".into(),
        input: json!({
            "op": "spawn",
            "title": "Child",
            "prompt": "hi",
            "inheritedFlags": ["local_only"],
        }),
    };

    let nested_move = Request::Warp {
        caller: "caller-1".into(),
        input: json!({
            "op": "act",
            "thread": "thread-1",
            "action": {
                "action": "move_thread",
                "position": 0,
                "warp": null,
                "raise_only": true,
            },
        }),
    };
    let top_level_raise_only = Request::Act {
        action: Action::MoveThread {
            id: "thread-1".into(),
            position: 0,
            warp: None,
            raise_only: true,
        },
    };

    assert_eq!(
        plain_raise.requires(),
        Some(crate::link::TEAM_SHARING_HUMAN_APPROVAL)
    );
    assert_eq!(
        flagged_raise.requires(),
        Some(crate::link::TEAM_SHARING_HUMAN_APPROVAL)
    );
    assert_eq!(
        nested_move.requires(),
        Some(crate::link::TEAM_SHARING_HUMAN_APPROVAL)
    );
    assert_eq!(
        top_level_raise_only.requires(),
        Some(crate::link::SIDEBAR_RAISE_ONLY)
    );
    assert_eq!(flagged_raise.required_thread_flags(), vec!["private"]);
    assert_eq!(non_raise.requires(), None);
    assert_eq!(flagged_assign.requires(), Some(crate::link::THREAD_FLAGS));
    assert_eq!(flagged_spawn.requires(), Some(crate::link::THREAD_FLAGS));

    #[cfg(unix)]
    {
        use crate::link::{Link, Role, Side, TEAM_SHARING_HUMAN_APPROVAL, Transport};

        struct SilentEvents;
        impl crate::app::Events for SilentEvents {
            fn emit(&self, _: &str, _: Value) -> Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir()?;
        let mode_file = dir.path().join("mode");
        let saw_hello = dir.path().join("saw_downgraded_hello");
        let release_file = dir.path().join("release");
        let received_log = dir.path().join("received.log");
        fs_err::write(&mode_file, "capable")?;

        let script = format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
mode=$(cat '{mode}')
if [ "$mode" = "capable" ]; then
  printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"peer-host","name":"peer-host","version":"","instance":"i-cap","capabilities":["hosts","data_calls","sidebar_order","team_sharing_human_approval","thread_flags","thread_flag:private"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
  while IFS= read -r _; do :; done
else
  if [ "$role" = "control" ]; then
    : > '{saw}'
    while [ ! -f '{release}' ]; do sleep 0.01; done
  fi
  printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"peer-host","name":"peer-host","version":"","instance":"i-old","capabilities":["hosts","data_calls","sidebar_order","thread_flags","thread_flag:private"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
  while IFS= read -r next; do
    printf '%s\n' "$next" >> '{received}'
  done
fi
"#,
            mode = mode_file.display(),
            saw = saw_hello.display(),
            release = release_file.display(),
            received = received_log.display(),
        );

        let link = Link::start(
            "peer-host".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), script],
            },
            Side {
                host: "hub-host".into(),
                name: "hub-host".into(),
                capabilities: crate::peers::dial_capabilities(),
                events: Arc::new(SilentEvents),
                platform: Arc::new(crate::app::NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !(link.connected() && link.supports(TEAM_SHARING_HUMAN_APPROVAL))
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            link.connected() && link.supports(TEAM_SHARING_HUMAN_APPROVAL),
            "initial link must connect with TEAM_SHARING_HUMAN_APPROVAL"
        );

        // Switch stub to a downgraded peer (no TEAM_SHARING_HUMAN_APPROVAL) held before Hello,
        // then drop the control connection so unsent raiseOnly calls queue across reconnect.
        fs_err::write(&mode_file, "downgraded")?;
        link.restart(Role::Control);
        let drop_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while link.connected() && tokio::time::Instant::now() < drop_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !link.connected(),
            "control connection must drop before queuing"
        );

        let plain_fut = link.request(plain_raise.clone());
        let flagged_fut = link.request_requiring_flags(
            flagged_raise.clone(),
            std::collections::BTreeSet::from(["private".to_owned()]),
        );
        let nested_fut = link.request(nested_move.clone());
        let act_raise_fut = link.request(top_level_raise_only.clone());
        tokio::pin!(plain_fut);
        tokio::pin!(flagged_fut);
        tokio::pin!(nested_fut);
        tokio::pin!(act_raise_fut);

        // Poll each future once while disconnected so all four calls are queued before reconnect completes.
        tokio::select! {
            biased;
            res = &mut plain_fut => bail!("plain raiseOnly settled before reconnect: {res:?}"),
            _ = std::future::ready(()) => {}
        }
        tokio::select! {
            biased;
            res = &mut flagged_fut => bail!("flagged raiseOnly settled before reconnect: {res:?}"),
            _ = std::future::ready(()) => {}
        }
        tokio::select! {
            biased;
            res = &mut nested_fut => bail!("nested act move_thread settled before reconnect: {res:?}"),
            _ = std::future::ready(()) => {}
        }
        tokio::select! {
            biased;
            res = &mut act_raise_fut => bail!("top-level MoveThread raise_only settled before reconnect: {res:?}"),
            _ = std::future::ready(()) => {}
        }

        // Let the downgraded replacement connection finish its Hello and flush queued calls.
        fs_err::write(&release_file, "go")?;
        let plain_err = tokio::time::timeout(Duration::from_secs(5), plain_fut)
            .await?
            .expect_err("unsent plain raiseOnly must be refused on downgraded reconnect");
        let flagged_err = tokio::time::timeout(Duration::from_secs(5), flagged_fut)
            .await?
            .expect_err("unsent flagged raiseOnly must be refused on downgraded reconnect");
        let nested_err = tokio::time::timeout(Duration::from_secs(5), nested_fut)
            .await?
            .expect_err("unsent nested act move_thread must be refused on downgraded reconnect");
        let act_raise_err = tokio::time::timeout(Duration::from_secs(5), act_raise_fut)
            .await?
            .expect_err("unsent MoveThread raise_only must be refused on downgraded reconnect");
        assert!(
            format!("{plain_err:#}").contains(TEAM_SHARING_HUMAN_APPROVAL),
            "expected capability name in plain reconnect refusal, got: {plain_err:#}"
        );
        assert!(
            format!("{flagged_err:#}").contains(TEAM_SHARING_HUMAN_APPROVAL),
            "expected capability name in flagged reconnect refusal, got: {flagged_err:#}"
        );
        assert!(
            format!("{nested_err:#}").contains(TEAM_SHARING_HUMAN_APPROVAL),
            "expected capability name in nested act move_thread reconnect refusal, got: {nested_err:#}"
        );
        assert!(
            format!("{act_raise_err:#}").contains(crate::link::SIDEBAR_RAISE_ONLY),
            "expected capability name in MoveThread raise_only reconnect refusal, got: {act_raise_err:#}"
        );

        // Direct send on the connected downgraded peer is also refused before hitting the wire.
        let direct_err = link
            .request(plain_raise)
            .await
            .expect_err("direct raiseOnly send on downgraded peer must be refused");
        assert!(
            format!("{direct_err:#}").contains(TEAM_SHARING_HUMAN_APPROVAL),
            "expected capability name in direct refusal, got: {direct_err:#}"
        );

        link.stop();
        link.ended().await;

        let received = fs_err::read_to_string(&received_log).unwrap_or_default();
        assert!(
            !received.contains("raiseOnly") && !received.contains("\"op\":\"assign\""),
            "downgraded peer must receive zero raiseOnly/assign frames on the wire: {received}"
        );
    }
    Ok(())
}

#[test]
fn structural_warp_membership_choke_point_has_no_unauthenticated_writes() -> Result<()> {
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Tok {
        Ident(String),
        Str(String),
        Punct(char),
    }

    fn lex_rust(src: &str) -> Vec<(usize, Tok)> {
        let b = src.as_bytes();
        let (mut i, mut line, mut out) = (0, 1, Vec::new());
        while i < b.len() {
            match b[i] {
                b'\n' => {
                    line += 1;
                    i += 1;
                }
                b' ' | b'\t' | b'\r' => i += 1,
                b'/' if i + 1 < b.len() && b[i + 1] == b'/' => {
                    while i < b.len() && b[i] != b'\n' {
                        i += 1;
                    }
                }
                b'/' if i + 1 < b.len() && b[i + 1] == b'*' => {
                    let mut depth = 1usize;
                    i += 2;
                    while i + 1 < b.len() && depth > 0 {
                        if b[i] == b'\n' {
                            line += 1;
                        }
                        if b[i] == b'/' && b[i + 1] == b'*' {
                            depth += 1;
                            i += 2;
                        } else if b[i] == b'*' && b[i + 1] == b'/' {
                            depth -= 1;
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                }
                b'r' if i + 1 < b.len() && (b[i + 1] == b'"' || b[i + 1] == b'#') => {
                    let start_line = line;
                    let mut j = i + 1;
                    let mut hashes = 0usize;
                    while j < b.len() && b[j] == b'#' {
                        hashes += 1;
                        j += 1;
                    }
                    if j < b.len() && b[j] == b'"' {
                        j += 1;
                        let content_start = j;
                        while j < b.len() {
                            if b[j] == b'\n' {
                                line += 1;
                            }
                            if b[j] == b'"'
                                && j + hashes < b.len()
                                && b[j + 1..=j + hashes].iter().all(|&c| c == b'#')
                            {
                                let s = String::from_utf8_lossy(&b[content_start..j]).into_owned();
                                out.push((start_line, Tok::Str(s)));
                                j += 1 + hashes;
                                break;
                            }
                            j += 1;
                        }
                        i = j;
                    } else {
                        out.push((line, Tok::Ident("r".into())));
                        i += 1;
                    }
                }
                b'"' => {
                    let start_line = line;
                    i += 1;
                    let mut s = String::new();
                    while i < b.len() {
                        if b[i] == b'\\' && i + 1 < b.len() {
                            if b[i + 1] == b'\n' {
                                line += 1;
                            }
                            s.push(b[i] as char);
                            s.push(b[i + 1] as char);
                            i += 2;
                            continue;
                        }
                        if b[i] == b'\n' {
                            line += 1;
                        }
                        if b[i] == b'"' {
                            i += 1;
                            break;
                        }
                        s.push(b[i] as char);
                        i += 1;
                    }
                    out.push((start_line, Tok::Str(s)));
                }
                b'\'' => {
                    // Skip char literals `'a'`, `'\n'`, `'\''` without eating lifetimes `'a`.
                    if i + 2 < b.len() && b[i + 1] == b'\\' {
                        i += 2;
                        while i < b.len() && b[i] != b'\'' {
                            i += 1;
                        }
                        if i < b.len() {
                            i += 1;
                        }
                    } else if i + 2 < b.len() && b[i + 2] == b'\'' {
                        i += 3;
                    } else {
                        out.push((line, Tok::Punct('\'')));
                        i += 1;
                    }
                }
                c if c.is_ascii_alphabetic() || c == b'_' => {
                    let start = i;
                    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                        i += 1;
                    }
                    out.push((line, Tok::Ident(src[start..i].to_owned())));
                }
                c => {
                    out.push((line, Tok::Punct(c as char)));
                    i += 1;
                }
            }
        }
        out
    }

    fn scan_source(rel_path: &str, src: &str) -> Vec<String> {
        let toks = lex_rust(src);
        let mut violations = Vec::new();
        let mut brace_depth: usize = 0;
        let mut skip_cfg_test_until: Option<usize> = None;
        let mut pending_cfg_test = false;
        let mut fn_stack: Vec<(String, usize)> = Vec::new();
        let mut pending_fn: Option<String> = None;
        let mut saw_authorize: std::collections::BTreeSet<String> = Default::default();

        let cur_fn = |stack: &[(String, usize)]| -> String {
            stack
                .last()
                .map_or_else(|| "<top>".to_owned(), |(n, _)| n.clone())
        };

        let mut i = 0;
        while i < toks.len() {
            let (line, tok) = &toks[i];
            // Detect `#[cfg(test)]` attributes on modules or items.
            if matches!(tok, Tok::Punct('#'))
                && i + 6 < toks.len()
                && toks[i + 1].1 == Tok::Punct('[')
                && toks[i + 2].1 == Tok::Ident("cfg".into())
                && toks[i + 3].1 == Tok::Punct('(')
                && toks[i + 4].1 == Tok::Ident("test".into())
                && toks[i + 5].1 == Tok::Punct(')')
                && toks[i + 6].1 == Tok::Punct(']')
            {
                pending_cfg_test = true;
                i += 7;
                continue;
            }
            if let Tok::Punct('{') = tok {
                brace_depth += 1;
                if pending_cfg_test {
                    skip_cfg_test_until = Some(brace_depth - 1);
                    pending_cfg_test = false;
                }
                if let Some(name) = pending_fn.take() {
                    fn_stack.push((name, brace_depth));
                }
                i += 1;
                continue;
            }
            if let Tok::Punct('}') = tok {
                brace_depth = brace_depth.saturating_sub(1);
                if fn_stack.last().is_some_and(|(_, d)| brace_depth < *d) {
                    fn_stack.pop();
                }
                if skip_cfg_test_until == Some(brace_depth) {
                    skip_cfg_test_until = None;
                }
                i += 1;
                continue;
            }
            if pending_cfg_test && matches!(tok, Tok::Punct(';')) {
                pending_cfg_test = false;
                i += 1;
                continue;
            }
            if skip_cfg_test_until.is_some() {
                i += 1;
                continue;
            }

            if let Tok::Ident(id) = tok {
                if id == "fn"
                    && let Some((_, Tok::Ident(name))) = toks.get(i + 1)
                {
                    pending_fn = Some(name.clone());
                }
                if id == "authorize_warp_write" {
                    saw_authorize.insert(cur_fn(&fn_stack));
                }

                // 1. Check `.warp = <rhs>` assignments (anything other than `None`!).
                if id == "warp"
                    && i >= 1
                    && toks[i - 1].1 == Tok::Punct('.')
                    && toks.get(i + 1).is_some_and(|(_, t)| *t == Tok::Punct('='))
                    && toks.get(i + 2).is_none_or(|(_, t)| *t != Tok::Punct('='))
                {
                    let fname = cur_fn(&fn_stack);
                    let rhs_is_none = toks
                        .get(i + 2)
                        .is_some_and(|(_, t)| *t == Tok::Ident("None".into()))
                        && toks.get(i + 3).is_some_and(|(_, t)| {
                            matches!(t, Tok::Punct(';') | Tok::Punct(',') | Tok::Punct('}'))
                        });
                    let receiver_is_filter = i >= 2
                        && toks[i - 2].1 == Tok::Ident("filter".into())
                        && rel_path == "core/src/workflow.rs";
                    let allowed_site = matches!(
                        (rel_path, fname.as_str()),
                        ("core/src/store.rs", "set_thread_warp" | "create_marked")
                            | ("core/src/plans.rs", "delegate_plan_attributed")
                    );
                    if rel_path == "core/src/store.rs"
                        && matches!(fname.as_str(), "reorder_positions" | "splice_order")
                    {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): reorder_positions/splice_order must NEVER write .warp"
                        ));
                    } else if !rhs_is_none && !allowed_site && !receiver_is_filter {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): unauthenticated non-None .warp assignment"
                        ));
                    }
                }

                // 1b. Check method-style `.warp.<mutator>(` calls AND `&mut <expr>.warp`.
                if id == "warp" && i >= 1 && toks[i - 1].1 == Tok::Punct('.') {
                    let fname = cur_fn(&fn_stack);
                    if toks.get(i + 1).is_some_and(|(_, t)| *t == Tok::Punct('.'))
                        && let Some((_, Tok::Ident(meth))) = toks.get(i + 2)
                        && (matches!(meth.as_str(), "replace" | "insert" | "take")
                            || meth.starts_with("get_or_insert"))
                    {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): unallowlisted .warp.{meth}() mutation"
                        ));
                    }
                    // Walk backwards through dotted/indexed receiver to detect `&mut <expr>.warp`.
                    let mut k = i - 1;
                    let mut mut_borrow = false;
                    while k > 0 {
                        match &toks[k - 1].1 {
                            Tok::Ident(prev) if prev == "mut" => {
                                if k >= 2 && toks[k - 2].1 == Tok::Punct('&') {
                                    mut_borrow = true;
                                }
                                break;
                            }
                            Tok::Ident(_)
                            | Tok::Punct('.')
                            | Tok::Punct('[')
                            | Tok::Punct(']')
                            | Tok::Punct('(')
                            | Tok::Punct(')')
                            | Tok::Punct('*') => {
                                k -= 1;
                            }
                            _ => break,
                        }
                    }
                    if mut_borrow {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): unallowlisted &mut borrow of .warp"
                        ));
                    }
                }

                // 1c. Check `insert_manifest`, `insert_manifest_unattributed`, `import_thread`
                //     callers and definitions in records.rs so every manifest write goes through
                //     `insert_manifest` -> `authorize_warp_write`.
                let is_call = toks.get(i + 1).is_some_and(|(_, t)| *t == Tok::Punct('('));
                let is_decl = i >= 1 && toks[i - 1].1 == Tok::Ident("fn".into());
                if id == "insert_manifest" && is_call && !is_decl {
                    let fname = cur_fn(&fn_stack);
                    if !matches!(
                        (rel_path, fname.as_str()),
                        (
                            "core/src/records.rs",
                            "restore_archive_authorized" | "import_thread_unatomic"
                        )
                    ) {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): unallowlisted insert_manifest caller"
                        ));
                    }
                }
                if id == "insert_manifest_unattributed" && is_call && !is_decl {
                    let fname = cur_fn(&fn_stack);
                    if !(rel_path == "core/src/records.rs" && fname == "insert_manifest") {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): unallowlisted insert_manifest_unattributed caller"
                        ));
                    }
                }
                if id == "import_thread_unatomic" && is_call && !is_decl {
                    let fname = cur_fn(&fn_stack);
                    if !(rel_path == "core/src/records.rs" && fname == "import_thread_authorized") {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): unallowlisted import_thread_unatomic caller"
                        ));
                    }
                }
                if rel_path == "core/src/records.rs" && id == "import_thread" && is_decl {
                    violations.push(format!(
                        "{rel_path}:{line}: ungated fn import_thread must not exist (use import_thread_authorized)"
                    ));
                }

                // 2. Check `Thread { ... }` AND path-qualified `module::Thread { ... }` struct
                //    literals (ignoring enum variants like `Caller::Thread { ... }` whose path
                //    prefix starts with an uppercase type identifier): reject non-None `warp` AND
                //    struct-update spreads (`..expr`) that omit an explicit `warp: None`.
                let is_enum_variant = i >= 3
                    && toks[i - 1].1 == Tok::Punct(':')
                    && toks[i - 2].1 == Tok::Punct(':')
                    && matches!(
                        &toks[i - 3].1,
                        Tok::Ident(prev) if prev.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    );
                let is_type_decl = i >= 1
                    && matches!(
                        &toks[i - 1].1,
                        Tok::Ident(prev) if prev == "enum" || prev == "struct"
                    );
                if id == "Thread"
                    && toks.get(i + 1).is_some_and(|(_, t)| *t == Tok::Punct('{'))
                    && !is_enum_variant
                    && !is_type_decl
                {
                    let mut depth = 0usize;
                    let mut j = i + 1;
                    let mut saw_warp_none = false;
                    let mut spread_line: Option<usize> = None;
                    while j < toks.len() {
                        match &toks[j].1 {
                            Tok::Punct('{') => depth += 1,
                            Tok::Punct('}') => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            Tok::Ident(f) if depth == 1 && f == "warp" => {
                                let prev_ok =
                                    matches!(&toks[j - 1].1, Tok::Punct('{') | Tok::Punct(','));
                                if prev_ok {
                                    let is_colon =
                                        toks.get(j + 1).is_some_and(|(_, t)| *t == Tok::Punct(':'));
                                    let val_is_none = is_colon
                                        && toks
                                            .get(j + 2)
                                            .is_some_and(|(_, t)| *t == Tok::Ident("None".into()))
                                        && toks.get(j + 3).is_some_and(|(_, t)| {
                                            matches!(t, Tok::Punct(',') | Tok::Punct('}'))
                                        });
                                    let is_shorthand = toks.get(j + 1).is_some_and(|(_, t)| {
                                        matches!(t, Tok::Punct(',') | Tok::Punct('}'))
                                    });
                                    if val_is_none {
                                        saw_warp_none = true;
                                    } else if is_colon || is_shorthand {
                                        violations.push(format!(
                                            "{rel_path}:{} ({}): Thread struct literal sets non-None warp",
                                            toks[j].0,
                                            cur_fn(&fn_stack)
                                        ));
                                    }
                                }
                            }
                            Tok::Punct('.')
                                if depth == 1
                                    && toks
                                        .get(j + 1)
                                        .is_some_and(|(_, t)| *t == Tok::Punct('.'))
                                    && toks
                                        .get(j + 2)
                                        .is_some_and(|(_, t)| *t != Tok::Punct('}')) =>
                            {
                                spread_line = Some(toks[j].0);
                                j += 1;
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    if let Some(sline) = spread_line
                        && !saw_warp_none
                    {
                        let fname = cur_fn(&fn_stack);
                        // Explicit documented allowlist ONLY for non-warp-mutating in-place
                        // status/view projections that preserve a thread's existing warp:
                        // - store.rs::open_with_options: startup crash-recovery status settle / interrupted check
                        // - store.rs::views: read-only closable view projection (never persisted)
                        let allowed_spread = matches!(
                            (rel_path, fname.as_str()),
                            ("core/src/store.rs", "open_with_options" | "views")
                        );
                        if !allowed_spread {
                            violations.push(format!(
                                "{rel_path}:{sline} ({fname}): Thread struct literal uses ..spread without explicit warp: None"
                            ));
                        }
                    }
                }
            }

            // 3. Check `["warp"] = <rhs>` JSON assignments (only Value::Null or explicitly
            //    documented non-store manifest / RPC payload serialization allowed).
            if matches!(tok, Tok::Punct('['))
                && toks
                    .get(i + 1)
                    .is_some_and(|(_, t)| *t == Tok::Str("warp".into()))
                && toks.get(i + 2).is_some_and(|(_, t)| *t == Tok::Punct(']'))
                && toks.get(i + 3).is_some_and(|(_, t)| *t == Tok::Punct('='))
                && toks.get(i + 4).is_none_or(|(_, t)| *t != Tok::Punct('='))
            {
                let rhs_is_null = toks
                    .get(i + 4)
                    .is_some_and(|(_, t)| *t == Tok::Ident("Value".into()))
                    && toks.get(i + 5).is_some_and(|(_, t)| *t == Tok::Punct(':'))
                    && toks.get(i + 6).is_some_and(|(_, t)| *t == Tok::Punct(':'))
                    && toks
                        .get(i + 7)
                        .is_some_and(|(_, t)| *t == Tok::Ident("Null".into()));
                let fname = cur_fn(&fn_stack);
                // Explicit documented allowlist ONLY for non-store manifest / outgoing RPC serialization:
                // - fork.rs::manifest_for_host: outgoing cross-host handoff manifest JSON (not written locally)
                // - remote_control.rs::create_for_phone / build_create_thread_input: workflow "create" RPC JSON
                // - warps.rs::act: Action::MoveThread JSON payload routed through action::dispatch
                let allowed_json = matches!(
                    (rel_path, fname.as_str()),
                    ("core/src/fork.rs", "manifest_for_host")
                        | (
                            "core/src/remote_control.rs",
                            "create_for_phone" | "build_create_thread_input"
                        )
                        | ("core/src/warps.rs", "act")
                );
                if !rhs_is_null && !allowed_json {
                    violations.push(format!(
                        "{rel_path}:{line} ({fname}): unallowlisted [\"warp\"] = JSON assignment"
                    ));
                }
            }

            // 4. Check SQL string literals writing `$.warp`, `UPDATE threads ... warp`, OR
            //    whole-row `INSERT [OR ...] INTO threads` / `UPDATE threads SET body = ?`.
            if let Tok::Str(s) = tok {
                let norm: String = s
                    .to_ascii_lowercase()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let fname = cur_fn(&fn_stack);
                for stmt in norm.split(';') {
                    let stmt = stmt.trim();
                    let writes_json_warp = stmt.contains("$.warp")
                        && (stmt.contains("json_set") || stmt.contains("json_replace"));
                    let updates_threads_warp = stmt.contains("update threads")
                        && stmt.contains("set")
                        && stmt.contains("warp");
                    if (writes_json_warp || updates_threads_warp)
                        && !(rel_path == "core/src/plans.rs" && fname == "delegate_plan_attributed")
                    {
                        violations.push(format!(
                            "{rel_path}:{line} ({fname}): unallowlisted SQL mutating threads warp: {s:?}"
                        ));
                    }
                    let inserts_threads = (stmt.starts_with("insert into threads")
                        || (stmt.starts_with("insert or ") && stmt.contains(" into threads")))
                        && !stmt.contains("threads_");
                    if inserts_threads {
                        let allowed_insert = matches!(
                            (rel_path, fname.as_str()),
                            ("core/src/store.rs", "create_marked")
                                | ("core/src/plans.rs", "delegate_plan_attributed")
                                | ("core/src/fork.rs", "place_fork")
                                | ("core/src/records.rs", "insert_manifest_unattributed")
                                | ("core/src/replica.rs", "replica_write")
                        );
                        if !allowed_insert {
                            violations.push(format!(
                                "{rel_path}:{line} ({fname}): unallowlisted SQL INSERT INTO threads: {s:?}"
                            ));
                        }
                    }
                    let whole_row_update = stmt
                        .find("update threads set body")
                        .map(|pos| {
                            let rest = stmt[pos + "update threads set body".len()..]
                                .trim_start()
                                .trim_start_matches('=')
                                .trim_start();
                            !rest.starts_with("json_set(") && !rest.starts_with("json_remove(")
                        })
                        .unwrap_or(false);
                    if whole_row_update {
                        let allowed_update = matches!(
                            (rel_path, fname.as_str()),
                            (
                                "core/src/store.rs",
                                "dismiss_error"
                                    | "mark_deleted"
                                    | "patch_inner"
                                    | "write_workspace"
                                    | "write_event"
                                    | "set_setup"
                                    | "set_unread"
                                    | "open_with_options"
                                    | "save"
                            ) | (
                                "core/src/delegation.rs",
                                "save_thread" | "settle_requests_in"
                            ) | ("core/src/sleep.rs", "wake_due" | "test_patch_thread")
                                | (
                                    "core/src/warps.rs",
                                    "forget_dissolved_warps_for_shared_with_ids"
                                        | "write_order_at"
                                        | "dissolve"
                                )
                        );
                        if !allowed_update {
                            violations.push(format!(
                                "{rel_path}:{line} ({fname}): unallowlisted whole-row UPDATE threads SET body: {s:?}"
                            ));
                        }
                    }
                }
            }

            i += 1;
        }

        // Verify allowlisted production choke points actually invoke `authorize_warp_write`.
        if rel_path == "core/src/store.rs" {
            for required_fn in ["set_thread_warp", "create_marked"] {
                if !saw_authorize.contains(required_fn) {
                    violations.push(format!(
                        "{rel_path} ({required_fn}): missing authorize_warp_write call!"
                    ));
                }
            }
        }
        if rel_path == "core/src/plans.rs" && !saw_authorize.contains("delegate_plan_attributed") {
            violations.push(format!(
                "{rel_path} (delegate_plan_attributed): missing authorize_warp_write call!"
            ));
        }
        if rel_path == "core/src/fork.rs" && !saw_authorize.contains("place_fork") {
            violations.push(format!(
                "{rel_path} (place_fork): missing authorize_warp_write call!"
            ));
        }
        if rel_path == "core/src/records.rs" && !saw_authorize.contains("insert_manifest") {
            violations.push(format!(
                "{rel_path} (insert_manifest): missing authorize_warp_write call!"
            ));
        }

        violations
    }

    // Walk EVERY non-test .rs file under crates/core/src and crates/daemon/src.
    let crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| anyhow::anyhow!("crates parent"))?;
    let mut stack = vec![crates_dir.join("core/src"), crates_dir.join("daemon/src")];
    let mut scanned = 0usize;
    let mut all_violations = Vec::new();
    let mut saw_reorder_positions = false;
    while let Some(dir) = stack.pop() {
        for entry in fs_err::read_dir(&dir)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if fname.ends_with("_tests.rs") || fname == "tests.rs" {
                continue;
            }
            let rel = path
                .strip_prefix(crates_dir)?
                .to_string_lossy()
                .replace('\\', "/");
            let src = fs_err::read_to_string(&path)?;
            if rel == "core/src/store.rs" && src.contains("pub fn reorder_positions(") {
                saw_reorder_positions = true;
            }
            scanned += 1;
            all_violations.extend(scan_source(&rel, &src));
        }
    }
    assert!(
        scanned >= 30,
        "expected to scan >=30 non-test .rs files, scanned {scanned}"
    );
    assert!(
        saw_reorder_positions,
        "core/src/store.rs must define pub fn reorder_positions"
    );
    assert!(
        all_violations.is_empty(),
        "structural warp-membership choke-point violations:\n{}",
        all_violations.join("\n")
    );

    // Self-tests proving the scanner FAILS on any synthetic bypass!
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread, w: String) { t.warp = Some(w); }"
        )
        .is_empty(),
        "scanner must reject non-None .warp = Some(...) assignment"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread, w: Option<String>) { t.warp = w; }"
        )
        .is_empty(),
        "scanner must reject variable .warp = w assignment"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(w: String) -> Thread { Thread { id: String::new(), warp: Some(w) } }"
        )
        .is_empty(),
        "scanner must reject Thread struct literal with non-None warp"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(w: String) -> crate::model::Thread { crate::model::Thread { id: String::new(), warp: Some(w) } }"
        )
        .is_empty(),
        "scanner must reject path-qualified ::Thread struct literal with non-None warp"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(base: Thread) -> Thread { Thread { title: String::new(), ..base } }"
        )
        .is_empty(),
        "scanner must reject Thread struct-update spread without explicit warp: None"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(base: model::Thread) -> model::Thread { model::Thread { title: String::new(), ..base } }"
        )
        .is_empty(),
        "scanner must reject path-qualified ::Thread struct-update spread without explicit warp: None"
    );
    assert!(
        scan_source(
            "core/src/ok.rs",
            "fn ok(base: Thread) -> Thread { Thread { warp: None, ..base } }"
        )
        .is_empty(),
        "scanner must allow Thread struct-update spread when warp: None is explicit"
    );
    assert!(
        scan_source(
            "core/src/ok.rs",
            "fn ok(c: Caller) { if let Caller::Thread { thread } = c { let _ = thread; } }"
        )
        .is_empty(),
        "scanner must ignore enum variants like Caller::Thread {{ .. }}"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(v: &mut Value, w: &str) { v[\"warp\"] = json!(w); }"
        )
        .is_empty(),
        "scanner must reject unallowlisted [\"warp\"] = JSON assignment"
    );
    assert!(
        scan_source(
            "core/src/ok.rs",
            "fn clear(v: &mut Value) { v[\"warp\"] = Value::Null; }"
        )
        .is_empty(),
        "scanner must allow clearing [\"warp\"] = Value::Null"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak() { let q = \"UPDATE threads SET body=json_set(body,'$.warp',?1) WHERE id=?2\"; }"
        )
        .is_empty(),
        "scanner must reject SQL mutating $.warp outside delegate_plan_attributed"
    );
    assert!(
        !scan_source(
            "core/src/store.rs",
            "impl Store { pub fn reorder_positions(&mut self) { m.warp = None; } fn set_thread_warp() { authorize_warp_write(); } fn create_marked() { authorize_warp_write(); } }"
        )
        .is_empty(),
        "scanner must reject ANY .warp write inside reorder_positions"
    );
    // Negative self-tests for newly caught forms (Opus 5.5 P2 #2):
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread, w: String) { t.warp.replace(w); }"
        )
        .is_empty(),
        "scanner must reject .warp.replace()"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread, w: String) { t.warp.insert(w); }"
        )
        .is_empty(),
        "scanner must reject .warp.insert()"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread, w: String) { t.warp.get_or_insert(w); }"
        )
        .is_empty(),
        "scanner must reject .warp.get_or_insert()"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread, w: String) { t.warp.get_or_insert_with(|| w); }"
        )
        .is_empty(),
        "scanner must reject .warp.get_or_insert_with()"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread) { let _ = t.warp.take(); }"
        )
        .is_empty(),
        "scanner must reject .warp.take()"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(t: &mut Thread) { let r = &mut t.warp; *r = None; }"
        )
        .is_empty(),
        "scanner must reject &mut t.warp borrow"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak() { let q = \"INSERT INTO threads VALUES(?1,?2)\"; }"
        )
        .is_empty(),
        "scanner must reject unallowlisted SQL INSERT INTO threads"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak() { let q = \"INSERT OR REPLACE INTO threads VALUES(?1,?2)\"; }"
        )
        .is_empty(),
        "scanner must reject unallowlisted SQL INSERT OR REPLACE INTO threads"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak() { let q = \"UPDATE threads SET body=?2 WHERE id=?1\"; }"
        )
        .is_empty(),
        "scanner must reject unallowlisted whole-row UPDATE threads SET body"
    );
    assert!(
        !scan_source(
            "core/src/evil.rs",
            "fn sneak(s: &mut Store) { s.insert_manifest(a, t); }"
        )
        .is_empty(),
        "scanner must reject unallowlisted insert_manifest caller"
    );
    assert!(
        !scan_source(
            "core/src/records.rs",
            "impl Store { fn insert_manifest(&mut self) {} }"
        )
        .is_empty(),
        "scanner must reject records.rs insert_manifest without authorize_warp_write"
    );
    assert!(
        !scan_source("core/src/records.rs", "impl Store { pub fn import_thread(&mut self) {} fn insert_manifest(&mut self) { authorize_warp_write(); } }")
            .is_empty(),
        "scanner must reject ungated fn import_thread in records.rs"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unshared_only_concurrent_serialization_with_team_share_upsert() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let warp_id = core.state.store.lock().create_warp("Race Warp")?.id;

    // 1. Deterministic lock-order proof: hold SHARE_MUTATION_LOCK while creating the share;
    //    spawn concurrent tasks calling all 3 choke points with `UnsharedOnly` -> all block on
    //    SHARE_MUTATION_LOCK -> store.lock() and fail closed once released!
    let t_move = create_thread(&mut core.state.store.lock(), dir.path(), "Move Candidate")?;
    let t_src = create_thread(&mut core.state.store.lock(), dir.path(), "Delegate Src")?;
    core.state
        .store
        .lock()
        .assign_warp(&t_src, Some(&warp_id))?;
    let plan = core.state.store.lock().create_plan(
        &t_src,
        json!({"name": "P", "overview": "O", "plan": "Body", "todos": []}),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    let plan_rev = plan["revision"].as_u64().unwrap();

    let (tx_ready, rx_ready) = std::sync::mpsc::channel();
    let (tx_release, rx_release) = std::sync::mpsc::channel();
    let (tx_locked, rx_locked) = std::sync::mpsc::channel();
    let (d_lock, h_lock, w_lock) = (
        dir.path().to_owned(),
        core.state.host.clone(),
        warp_id.clone(),
    );
    let holder = tokio::task::spawn_blocking(move || -> Result<()> {
        let held = rpcs::lock_share_mutations();
        TeamSharingDb::open(&d_lock, &h_lock)?.upsert_share(UpsertShareInput {
            id: Some("race-share".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: w_lock,
            host_ids: vec![h_lock],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        })?;
        let _ = tx_locked.send(());
        for _ in 0..3 {
            let _ = rx_ready.recv();
        }
        let _ = rx_release.recv();
        drop(held);
        Ok(())
    });
    rx_locked.recv()?;

    let c1 = core.clone();
    let (tm, w1, tx1) = (t_move.clone(), warp_id.clone(), tx_ready.clone());
    let h_move = tokio::task::spawn_blocking(move || {
        let _ = tx1.send(());
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        c1.state
            .store
            .lock()
            .set_thread_warp(&tm, Some(&w1), None, (&a, &g))
    });

    let c2 = core.clone();
    let (d2, w2, tx2) = (dir.path().to_owned(), warp_id.clone(), tx_ready.clone());
    let ghost_id = uuid::Uuid::new_v4().to_string();
    let gid = ghost_id.clone();
    let h_create = tokio::task::spawn_blocking(move || {
        let _ = tx2.send(());
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        c2.state.store.lock().create_with_flags_and_warp(
            &gid,
            "Race Child",
            sample_workspace(&d2),
            Some((&w2, (&a, &g))),
            Default::default(),
        )
    });

    let c3 = core.clone();
    let (ts, pid, tx3) = (t_src.clone(), plan_id.clone(), tx_ready);
    let h_del = tokio::task::spawn_blocking(move || {
        let _ = tx3.send(());
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        c3.state.store.lock().delegate_plan_authorized(
            &ts,
            crate::plans::DelegatePlan {
                plan: pid,
                revision: plan_rev,
                prompt: "Do work".into(),
                title: Some("Race Delegated".into()),
                relationship: crate::plans::DelegateRelationship::TopLevel,
                context_window: None,
            },
            (&a, &g),
        )
    });

    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let _ = tx_release.send(());
    holder.await??;

    assert!(
        h_move.await?.is_err(),
        "UnsharedOnly set_thread_warp must fail closed"
    );
    assert!(
        h_create.await?.is_err(),
        "UnsharedOnly create_with_flags_and_warp must fail closed"
    );
    assert!(
        h_del.await?.is_err(),
        "UnsharedOnly delegate_plan_authorized must fail closed"
    );
    {
        let st = core.state.store.lock();
        assert_eq!(st.thread(&t_move)?.warp, None);
        assert!(st.find_thread(&ghost_id)?.is_none());
        assert_eq!(
            st.threads()?
                .iter()
                .filter(|t| t.warp.as_deref() == Some(warp_id.as_str()))
                .count(),
            1,
            "only t_src should remain in shared warp"
        );
    }

    // 2. Deterministic hook/barrier proving `team.share.upsert` CANNOT interleave between
    //    `authorize_warp_write` and committing the thread row!
    let w_det = core.state.store.lock().create_warp("Det Barrier Warp")?.id;
    let t_det = create_thread(&mut core.state.store.lock(), dir.path(), "Det Move")?;
    let t_after = create_thread(&mut core.state.store.lock(), dir.path(), "Det After")?;
    let (tx_in, rx_in) = std::sync::mpsc::channel();
    let (tx_go, rx_go) = std::sync::mpsc::channel();
    arm_test_hook("after_authorize_warp_write", &t_det, move || {
        let _ = tx_in.send(());
        let _ = rx_go.recv();
    });
    let (cd, td, wd) = (core.clone(), t_det.clone(), w_det.clone());
    let move_det = tokio::task::spawn_blocking(move || {
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        cd.state
            .store
            .lock()
            .set_thread_warp(&td, Some(&wd), None, (&a, &g))
    });
    // Wait until `set_thread_warp` has passed `authorize_warp_write` and is paused BEFORE commit!
    rx_in.recv()?;
    let upsert_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (cu, wu, ud) = (core.clone(), w_det.clone(), upsert_done.clone());
    let upsert_det = tokio::spawn(async move {
        let res = rpcs::upsert_live(
            &cu,
            None,
            UpsertShareInput {
                id: Some("det-barrier-share".into()),
                target_kind: ShareTargetKind::Warp,
                target_id: wu,
                host_ids: vec![cu.state.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Read,
                writes_paused: false,
                acl: Vec::new(),
            },
            None,
        )
        .await;
        ud.store(true, std::sync::atomic::Ordering::SeqCst);
        res
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !upsert_done.load(std::sync::atomic::Ordering::SeqCst),
        "team.share.upsert must remain blocked while set_thread_warp is between authorize_warp_write and commit"
    );
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .and_then(|d| d
                .get_share_by_target(ShareTargetKind::Warp, &w_det)
                .ok()
                .flatten())
            .is_none(),
        "no share row may land while set_thread_warp holds SHARE_MUTATION_LOCK"
    );
    let _ = tx_go.send(());
    move_det.await??;
    upsert_det.await??;
    assert_eq!(
        core.state.store.lock().thread(&t_det)?.warp.as_deref(),
        Some(w_det.as_str())
    );
    {
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        assert!(
            core.state
                .store
                .lock()
                .set_thread_warp(&t_after, Some(&w_det), None, (&a, &g))
                .is_err(),
            "subsequent UnsharedOnly move after share upsert commits must fail closed"
        );
    }

    // 3. Repeated live concurrent races between rpcs::upsert_live and UnsharedOnly set_thread_warp.
    for round in 0..12 {
        let w = core
            .state
            .store
            .lock()
            .create_warp(&format!("Live Race {round}"))?
            .id;
        let t = create_thread(
            &mut core.state.store.lock(),
            dir.path(),
            &format!("T{round}"),
        )?;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let (cu, wu, bu) = (core.clone(), w.clone(), barrier.clone());
        let upsert_t = tokio::spawn(async move {
            bu.wait().await;
            rpcs::upsert_live(
                &cu,
                None,
                UpsertShareInput {
                    id: None,
                    target_kind: ShareTargetKind::Warp,
                    target_id: wu,
                    host_ids: vec![cu.state.host.clone()],
                    audience_kind: AudienceKind::Org,
                    permission: SharePermission::Read,
                    writes_paused: false,
                    acl: Vec::new(),
                },
                None,
            )
            .await
        });
        let (cm, tm, wm, bm) = (core.clone(), t.clone(), w.clone(), barrier.clone());
        let move_t = tokio::spawn(async move {
            bm.wait().await;
            let g = rpcs::lock_share_mutations();
            let a = super::WarpWriteAuth::unshared_only();
            cm.state
                .store
                .lock()
                .set_thread_warp(&tm, Some(&wm), None, (&a, &g))
        });
        let (up_res, mv_res) = tokio::join!(upsert_t, move_t);
        up_res??;
        let moved_ok = mv_res?.is_ok();
        let in_warp = core.state.store.lock().thread(&t)?.warp.as_deref() == Some(w.as_str());
        assert_eq!(
            moved_ok, in_warp,
            "round {round}: thread warp must match commit outcome"
        );
    }
    Ok(())
}

#[tokio::test]
async fn all_warp_membership_callers_enforce_choke_point_against_shared_warp() -> Result<()> {
    // Isolate process-wide `SHARED_WORKSPACES` registration: creating a thread
    // in the shared warp queues workspace setup, whose
    // `load_sandboxed_git_check` registers the shared warp's threads once
    // that setup is polled.
    if !super::tests::run_isolated_shared_ws_test(
        "team_sharing::tool_rpcs_routing_tests::all_warp_membership_callers_enforce_choke_point_against_shared_warp",
        "RIVER_PILOT_TEST_WARP_MEMBERSHIP_CHOKE_POINT_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let chief = create_thread(&mut core.state.store.lock(), dir.path(), "Chief")?;
    core.state.store.lock().set_delegate(&chief, true)?;
    let shared_w = core.state.store.lock().create_warp("Shared Matrix")?.id;
    let anchor = create_thread(&mut core.state.store.lock(), dir.path(), "Anchor")?;
    run_action(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: anchor.clone(),
            warp: Some(shared_w.clone()),
        },
    )
    .await?;
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("matrix-share".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_w.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;

    // 1. Action::CreateWarp (NewUnsharedWarp) succeeds on a brand-new unshared warp.
    let fresh_member = create_thread(&mut core.state.store.lock(), dir.path(), "Fresh")?;
    let created_w = run_action(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "Brand New".into(),
            threads: vec![fresh_member.clone()],
            color: None,
            budget_limit: None,
        },
    )
    .await?;
    assert_eq!(
        core.state
            .store
            .lock()
            .thread(&fresh_member)?
            .warp
            .as_deref(),
        created_w["id"].as_str()
    );

    // 2. workflow "create" into shared warp: non-human without humanCreated fails closed;
    //    local Actor::User (humanCreated: true) succeeds!
    let bad_create_id = uuid::Uuid::new_v4().to_string();
    assert!(
        crate::workflow::execute(
            &core,
            &bad_create_id,
            "create",
            json!({"title": "Sneaky", "cwd": dir.path(), "warp": shared_w}),
            false,
        )
        .await
        .is_err(),
        "non-human workflow create into shared warp must fail closed"
    );
    assert!(
        core.state
            .store
            .lock()
            .find_thread(&bad_create_id)?
            .is_none()
    );

    let ok_create_id = uuid::Uuid::new_v4().to_string();
    session::handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: ok_create_id.clone(),
            operation: "create".into(),
            input: Some(json!({"title": "Human Created", "cwd": dir.path(), "warp": shared_w})),
        },
    )
    .await?;
    assert_eq!(
        core.state
            .store
            .lock()
            .thread(&ok_create_id)?
            .warp
            .as_deref(),
        Some(shared_w.as_str())
    );

    // 3. Action::AssignWarp & Action::MoveThread: OnBehalf refused into shared warp,
    //    pure same-warp OnBehalf MoveThread uses reorder_positions and succeeds!
    let target = create_thread(&mut core.state.store.lock(), dir.path(), "Target")?;
    let ob = Actor::OnBehalf {
        agent: chief.clone(),
        authority: Authority::ActsForUser,
    };
    assert!(
        run_action(
            &core,
            ob.clone(),
            Action::AssignWarp {
                id: target.clone(),
                warp: Some(shared_w.clone())
            }
        )
        .await
        .is_err()
    );
    assert!(
        run_action(
            &core,
            ob.clone(),
            Action::MoveThread {
                id: target.clone(),
                position: 0,
                warp: Some(shared_w.clone()),
                raise_only: false,
            },
        )
        .await
        .is_err()
    );
    // Same-warp reorder of `anchor` (already in shared_w) succeeds via reorder_positions!
    run_action(
        &core,
        ob,
        Action::MoveThread {
            id: anchor.clone(),
            position: 0,
            warp: Some(shared_w.clone()),
            raise_only: false,
        },
    )
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&anchor)?.warp.as_deref(),
        Some(shared_w.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn active_share_fence_is_durable_on_disk_before_sidecar_and_clears_on_last_revoke()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let t1 = create_thread(&mut core.state.store.lock(), dir.path(), "Fence 1")?;
    let t2 = create_thread(&mut core.state.store.lock(), dir.path(), "Fence 2")?;
    let db_file = dir.path().join("threads.sqlite");

    let header_user_version = || -> Result<u32> {
        let bytes = fs_err::read(&db_file)?;
        anyhow::ensure!(bytes.len() >= 64, "threads.sqlite header too short");
        Ok(u32::from_be_bytes([
            bytes[60], bytes[61], bytes[62], bytes[63],
        ]))
    };
    let pragma_user_version = || -> Result<i64> {
        Ok(core
            .state
            .store
            .lock()
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    };

    assert_eq!(pragma_user_version()?, 2);

    // (a) Hook fires AFTER durable user_version = 8 fence + checkpoint on threads.sqlite
    //     and BEFORE db.upsert_if writes the share into team-sharing.sqlite!
    let saw_before_upsert = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let db_file_c = db_file.clone();
        let root_c = dir.path().to_path_buf();
        let flag = saw_before_upsert.clone();
        arm_test_hook("before_sidecar_upsert", &t1, move || {
            let bytes = fs_err::read(&db_file_c).expect("read threads.sqlite before upsert");
            let uv = u32::from_be_bytes([bytes[60], bytes[61], bytes[62], bytes[63]]);
            assert_eq!(
                uv, 8,
                "threads.sqlite header bytes 60..64 MUST already be durable 8 BEFORE db.upsert_if runs"
            );
            let has_shares = TeamSharingDb::open_if_exists_read_only(&root_c)
                .expect("open sidecar ro")
                .map(|d| d.has_any_shares().expect("has_any_shares"))
                .unwrap_or(false);
            assert!(
                !has_shares,
                "team-sharing.sqlite must still have 0 shares when before_sidecar_upsert fires"
            );
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }

    // Upsert first active share -> user_version = 8 MUST be checkpointed durably into the
    // on-disk threads.sqlite header (bytes 60..64) BEFORE Store is closed!
    let (s1, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("fence-s1".into()),
            target_kind: ShareTargetKind::Thread,
            target_id: t1,
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    assert!(saw_before_upsert.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(pragma_user_version()?, 8);
    assert_eq!(
        header_user_version()?,
        8,
        "threads.sqlite header bytes 60..64 on disk must be durable user_version = 8 while share is active"
    );

    // Second active share keeps fence at 8; revoking first keeps fence at 8; revoking last clears to 2!
    let (s2, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("fence-s2".into()),
            target_kind: ShareTargetKind::Thread,
            target_id: t2,
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    rpcs::revoke_live(&core, &s1.id).await?;
    assert_eq!(
        pragma_user_version()?,
        8,
        "fence must stay 8 while >= 1 share remains"
    );

    // (b) Hook fires AFTER durable sidecar revoke + wal_checkpoint(TRUNCATE) on
    //     team-sharing.sqlite and BEFORE threads.sqlite drops user_version 8 -> 2!
    let saw_before_lower = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let db_file_c = db_file.clone();
        let root_c = dir.path().to_path_buf();
        let flag = saw_before_lower.clone();
        arm_test_hook("before_fence_lower", &s2.id, move || {
            // Threads header MUST still be 8 right before lowering.
            let bytes = fs_err::read(&db_file_c).expect("read threads.sqlite before lower");
            let uv = u32::from_be_bytes([bytes[60], bytes[61], bytes[62], bytes[63]]);
            assert_eq!(
                uv, 8,
                "threads.sqlite header must still be 8 before fence is lowered"
            );
            // Sidecar WAL must be truncated to 0 bytes (or absent) and standalone copy of
            // team-sharing.sqlite (WITHOUT -wal/-shm) MUST already show 0 rows in team_shares!
            let wal = root_c.join("team-sharing.sqlite-wal");
            let wal_len = std::fs::metadata(&wal).map(|m| m.len()).unwrap_or(0);
            assert_eq!(
                wal_len, 0,
                "team-sharing.sqlite-wal must be checkpointed & truncated before lowering fence"
            );
            let isolated = tempfile::tempdir().expect("isolated tempdir");
            let copy_path = isolated.path().join("team-sharing.sqlite");
            fs_err::copy(root_c.join("team-sharing.sqlite"), &copy_path).expect("copy main db");
            let conn =
                rusqlite::Connection::open(&copy_path).expect("open standalone sidecar copy");
            let count: i64 = conn
                .query_row("SELECT count(*) FROM team_shares", [], |r| r.get(0))
                .expect("count team_shares");
            assert_eq!(
                count, 0,
                "standalone main team-sharing.sqlite file on disk must already have 0 shares BEFORE threads.sqlite drops user_version 8 -> 2"
            );
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }
    rpcs::revoke_live(&core, &s2.id).await?;
    assert!(saw_before_lower.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        pragma_user_version()?,
        2,
        "fence must clear back to 2 when last share is revoked"
    );
    // (c) On-disk threads.sqlite header bytes 60..64 must return to 2u32.to_be_bytes()!
    assert_eq!(
        header_user_version()?,
        2,
        "threads.sqlite header bytes 60..64 on disk must return to 2 after last share is revoked"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_threads_db_still_enforces_shared_warp_gate() -> Result<()> {
    let profile_dir = tempfile::tempdir()?;
    let local_db_dir = tempfile::tempdir()?;
    {
        // Initialize threads.sqlite on separate local disk target, then drop.
        let _init = Store::open(local_db_dir.path())?;
    }
    std::os::unix::fs::symlink(
        local_db_dir.path().join("threads.sqlite"),
        profile_dir.path().join("threads.sqlite"),
    )?;

    let core = crate::projector_tests::core(profile_dir.path())?;
    {
        let st = core.state.store.lock();
        assert_eq!(
            st.data_root(),
            profile_dir.path(),
            "Store::data_root() must stay at unresolved profile_dir, never canonicalized symlink target"
        );
        let conn_path = st.conn.path().expect("conn path");
        assert!(
            std::path::Path::new(conn_path).starts_with(fs_err::canonicalize(local_db_dir.path())?),
            "SQLite conn.path() canonicalizes into local_db_dir ({conn_path})"
        );
    }

    let chief = create_thread(&mut core.state.store.lock(), profile_dir.path(), "Chief")?;
    core.state.store.lock().set_delegate(&chief, true)?;
    let shared_w = core.state.store.lock().create_warp("Symlink Shared")?.id;
    let t_move = create_thread(&mut core.state.store.lock(), profile_dir.path(), "Move Me")?;
    let t_src = create_thread(&mut core.state.store.lock(), profile_dir.path(), "Plan Src")?;
    run_action(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: t_src.clone(),
            warp: Some(shared_w.clone()),
        },
    )
    .await?;
    let plan = core.state.store.lock().create_plan(
        &t_src,
        json!({"name": "P", "overview": "O", "plan": "Body", "todos": []}),
    )?;
    let plan_id = plan["id"].as_str().unwrap().to_owned();
    let plan_rev = plan["revision"].as_u64().unwrap();

    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("symlink-warp-share".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_w.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;
    assert!(profile_dir.path().join("team-sharing.sqlite").exists());
    assert!(!local_db_dir.path().join("team-sharing.sqlite").exists());

    // 1. OnBehalf Action::MoveThread MUST refuse!
    let ob = Actor::OnBehalf {
        agent: chief.clone(),
        authority: Authority::ActsForUser,
    };
    assert!(
        run_action(
            &core,
            ob,
            Action::MoveThread {
                id: t_move.clone(),
                position: 0,
                warp: Some(shared_w.clone()),
                raise_only: false,
            },
        )
        .await
        .is_err(),
        "OnBehalf MoveThread into shared warp must refuse when threads.sqlite is symlinked"
    );

    // 2. set_thread_warp (UnsharedOnly) MUST refuse!
    {
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        assert!(
            core.state
                .store
                .lock()
                .set_thread_warp(&t_move, Some(&shared_w), None, (&a, &g))
                .is_err(),
            "set_thread_warp must refuse when threads.sqlite is symlinked"
        );
    }

    // 3. create_with_flags_and_warp (UnsharedOnly) MUST refuse!
    let ghost_id = Uuid::new_v4().to_string();
    {
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        assert!(
            core.state
                .store
                .lock()
                .create_with_flags_and_warp(
                    &ghost_id,
                    "Ghost",
                    sample_workspace(profile_dir.path()),
                    Some((&shared_w, (&a, &g))),
                    Default::default(),
                )
                .is_err(),
            "create_with_flags_and_warp must refuse when threads.sqlite is symlinked"
        );
    }

    // 4. delegate_plan_authorized (UnsharedOnly) MUST refuse!
    {
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        assert!(
            core.state
                .store
                .lock()
                .delegate_plan_authorized(
                    &t_src,
                    crate::plans::DelegatePlan {
                        plan: plan_id,
                        revision: plan_rev,
                        prompt: "Do work".into(),
                        title: Some("Delegated".into()),
                        relationship: crate::plans::DelegateRelationship::TopLevel,
                        context_window: None,
                    },
                    (&a, &g),
                )
                .is_err(),
            "delegate_plan_authorized must refuse when threads.sqlite is symlinked"
        );
    }

    let st = core.state.store.lock();
    assert_eq!(st.thread(&t_move)?.warp, None);
    assert!(st.find_thread(&ghost_id)?.is_none());
    assert_eq!(
        st.threads()?
            .iter()
            .filter(|t| t.warp.as_deref() == Some(shared_w.as_str()))
            .count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn authorize_warp_write_refuses_non_human_cross_warp_move_with_peer_owned_or_moved_family_member()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let chief = create_thread(&mut core.state.store.lock(), dir.path(), "Chief")?;
    core.state.store.lock().set_delegate(&chief, true)?;
    let warp_a = core.state.store.lock().create_warp("Warp A")?.id;

    // Case A: locally owned parent with a peer-owned child in its family.
    let parent_peer = create_thread(&mut core.state.store.lock(), dir.path(), "Local Parent A")?;
    let child_peer = create_thread(&mut core.state.store.lock(), dir.path(), "Peer Child")?;
    {
        let st = core.state.store.lock();
        let mut c = st.thread(&child_peer)?;
        c.parent = Some(parent_peer.clone());
        c.host = "other-host".into();
        st.save_thread(&c)?;
    }

    // Case B: locally owned parent with a `moved_to` child in its family.
    let parent_moved = create_thread(&mut core.state.store.lock(), dir.path(), "Local Parent B")?;
    let child_moved = create_thread(&mut core.state.store.lock(), dir.path(), "Moved Child")?;
    {
        let st = core.state.store.lock();
        let mut c = st.thread(&child_moved)?;
        c.parent = Some(parent_moved.clone());
        c.moved_to = Some(crate::model::MovedTo {
            host: "other-host".into(),
            name: "Other".into(),
            at: "2026-12-16T00:00:00Z".into(),
            pending: false,
        });
        st.save_thread(&c)?;
    }

    let ob = Actor::OnBehalf {
        agent: chief.clone(),
        authority: Authority::ActsForUser,
    };
    for (pid, cid) in [(&parent_peer, &child_peer), (&parent_moved, &child_moved)] {
        // Opus 5.5 exact probe: agent calling warps::execute(chief, {"op": "assign", ...})
        // on a local parent with a peer-owned/moved child MUST fail and leave both .warp unchanged!
        let warp_err = crate::warps::execute(
            &core,
            &chief,
            json!({"op": "assign", "thread": pid, "warp": warp_a}),
        )
        .await
        .expect_err("agent warps::execute(assign) on parent with peer-owned/moved child must fail");
        assert!(
            warp_err
                .to_string()
                .contains("Only the human user can move a peer-owned thread across warps"),
            "unexpected warps::execute error: {warp_err:#}"
        );
        assert_eq!(core.state.store.lock().thread(pid)?.warp, None);
        assert_eq!(core.state.store.lock().thread(cid)?.warp, None);

        // Direct store choke point with UnsharedOnly MUST refuse!
        {
            let g = rpcs::lock_share_mutations();
            let a = super::WarpWriteAuth::unshared_only();
            let err = core
                .state
                .store
                .lock()
                .set_thread_warp(pid, Some(&warp_a), None, (&a, &g))
                .expect_err(
                    "non-human cross-warp move with peer-owned/moved family member must fail",
                );
            assert!(
                err.to_string()
                    .contains("Only the human user can move a peer-owned thread across warps"),
                "unexpected error: {err:#}"
            );
        }
        // OnBehalf Action::MoveThread and Action::AssignWarp MUST refuse!
        assert!(
            run_action(
                &core,
                ob.clone(),
                Action::MoveThread {
                    id: pid.clone(),
                    position: 0,
                    warp: Some(warp_a.clone()),
                    raise_only: false,
                },
            )
            .await
            .is_err()
        );
        assert!(
            run_action(
                &core,
                ob.clone(),
                Action::AssignWarp {
                    id: pid.clone(),
                    warp: Some(warp_a.clone()),
                },
            )
            .await
            .is_err()
        );
        assert_eq!(core.state.store.lock().thread(pid)?.warp, None);
        assert_eq!(core.state.store.lock().thread(cid)?.warp, None);

        // Local Actor::User (HumanDirect) CAN still move it!
        run_action(
            &core,
            Actor::User,
            Action::AssignWarp {
                id: pid.clone(),
                warp: Some(warp_a.clone()),
            },
        )
        .await?;
        assert_eq!(
            core.state.store.lock().thread(pid)?.warp.as_deref(),
            Some(warp_a.as_str())
        );
    }
    Ok(())
}

#[tokio::test]
async fn shared_client_human_create_preserves_human_attribution_while_gating_shared_warp()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let unshared_w = core.state.store.lock().create_warp("Unshared W")?.id;
    let shared_w = core.state.store.lock().create_warp("Shared W")?.id;
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("shared-client-share".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_w.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;

    // Shared-daemon human client (`agent = false`, `shared_client = true`, `humanCreated = true`)
    // into an UNSHARED warp preserves `userModelAt` and `JournalActor::Human`.
    let tid_ok = Uuid::new_v4().to_string();
    crate::workflow::execute_for_session(
        &core,
        &tid_ok,
        "create",
        json!({
            "title": "Shared Human Unshared Warp",
            "cwd": dir.path(),
            "warp": unshared_w,
            "humanCreated": true,
        }),
        false,
        true,
    )
    .await?;
    {
        let st = core.state.store.lock();
        let t = st.thread(&tid_ok)?;
        assert_eq!(t.warp.as_deref(), Some(unshared_w.as_str()));
        assert!(
            t.user_model_at.is_some(),
            "shared-daemon human client create must preserve userModelAt"
        );
        let created_data: String = st.conn.query_row(
            "SELECT data FROM journal WHERE thread_id=?1 AND kind='created' LIMIT 1",
            [&tid_ok],
            |r| r.get(0),
        )?;
        let parsed: Value = serde_json::from_str(&created_data)?;
        assert_eq!(
            parsed["actorKind"].as_str(),
            Some("human"),
            "shared-daemon human client create must record JournalActor::Human: {created_data}"
        );
    }

    // Same shared-daemon human client into a SHARED warp MUST STILL be gated!
    let tid_blocked = Uuid::new_v4().to_string();
    assert!(
        crate::workflow::execute_for_session(
            &core,
            &tid_blocked,
            "create",
            json!({
                "title": "Shared Human Blocked Shared Warp",
                "cwd": dir.path(),
                "warp": shared_w,
                "humanCreated": true,
            }),
            false,
            true,
        )
        .await
        .is_err(),
        "shared-daemon client create into shared warp must fail closed"
    );
    assert!(core.state.store.lock().find_thread(&tid_blocked)?.is_none());
    Ok(())
}

#[tokio::test]
async fn place_fork_and_restore_archive_enforce_authorize_warp_write() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let shared_w = core
        .state
        .store
        .lock()
        .create_warp("ForkRestore Shared")?
        .id;
    let src = create_thread(&mut core.state.store.lock(), dir.path(), "Source")?;
    run_action(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: src.clone(),
            warp: Some(shared_w.clone()),
        },
    )
    .await?;
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("fork-restore-share".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_w.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;

    // 1. Direct `place_fork` with UnsharedOnly MUST refuse forking into a shared warp!
    {
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        let mut st = core.state.store.lock();
        let mut prepared = st.prepare_fork(&src, None)?;
        assert!(
            st.place_fork(&mut prepared, (&a, &g)).is_err(),
            "place_fork with UnsharedOnly must refuse writing into a shared warp"
        );
        assert!(st.find_thread(&prepared.thread.id)?.is_none());
    }
    // `fork::execute` (default UnsharedOnly) MUST also refuse!
    assert!(
        crate::fork::execute(&core, src.clone(), None)
            .await
            .is_err(),
        "fork::execute without human actor must fail closed on a shared warp"
    );
    // `Actor::User` Action::ForkThread (HumanDirect) succeeds!
    let human_fork = run_action(
        &core,
        Actor::User,
        Action::ForkThread {
            id: src.clone(),
            item: None,
        },
    )
    .await?;
    let human_fork_id = human_fork["id"].as_str().unwrap().to_owned();
    assert_eq!(
        core.state
            .store
            .lock()
            .thread(&human_fork_id)?
            .warp
            .as_deref(),
        Some(shared_w.as_str())
    );

    // 2. Archive `src`, synthesize a fresh thread ID in its manifest (still targeting `shared_w`),
    //    and verify `restore_archive_authorized` + shared-client workflow "restore" refuse UnsharedOnly
    //    while HumanDirect succeeds!
    let _ = core.state.store.lock().archive_thread(&src)?;
    let raw_manifest = fs_err::read_to_string(
        core.state
            .store
            .lock()
            .archive_dir(&src)
            .join("manifest.json"),
    )?;
    let restore_id = Uuid::new_v4().to_string();
    let mut manifest: Value = serde_json::from_str(&raw_manifest)?;
    manifest["details"]["thread"]["id"] = json!(restore_id);
    manifest["details"]["thread"]["warp"] = json!(shared_w);
    let archive_dir = tempfile::tempdir()?;
    fs_err::write(
        archive_dir.path().join("manifest.json"),
        serde_json::to_string(&manifest)?,
    )?;

    {
        let g = rpcs::lock_share_mutations();
        let a = super::WarpWriteAuth::unshared_only();
        assert!(
            core.state
                .store
                .lock()
                .restore_archive_authorized(archive_dir.path(), (&a, &g))
                .is_err(),
            "restore_archive_authorized with UnsharedOnly must refuse restoring into a shared warp"
        );
        assert!(core.state.store.lock().find_thread(&restore_id)?.is_none());
    }
    assert!(
        crate::workflow::execute_for_session(
            &core,
            &src,
            "restore",
            json!({"path": archive_dir.path()}),
            false,
            true,
        )
        .await
        .is_err(),
        "shared-client workflow restore into shared warp must fail closed"
    );
    assert!(core.state.store.lock().find_thread(&restore_id)?.is_none());

    {
        let (a, g) = super::tool::test_gate();
        let restored = core
            .state
            .store
            .lock()
            .restore_archive_authorized(archive_dir.path(), (&a, &g))?;
        assert_eq!(restored.id, restore_id);
        assert_eq!(restored.warp.as_deref(), Some(shared_w.as_str()));
    }
    Ok(())
}

#[tokio::test]
async fn assign_and_raise_offline_to_upgraded_reconnect_and_agent_raise_only() -> Result<()> {
    struct DynamicPeerLink {
        to: crate::app::WeakCore,
        from: String,
        online: std::sync::atomic::AtomicBool,
        caps: Mutex<Vec<String>>,
        seen_kinds: Mutex<Vec<&'static str>>,
    }
    impl crate::peers::Session for DynamicPeerLink {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.seen_kinds.lock().unwrap().push(match &request {
                Request::Warp { .. } => "warp",
                Request::Act {
                    action:
                        Action::MoveThread {
                            raise_only: true, ..
                        },
                } => "move_thread_raise_only",
                Request::Act {
                    action:
                        Action::MoveThread {
                            raise_only: false, ..
                        },
                } => "move_thread_full",
                _ => "other",
            });
            Box::pin(async move {
                let to = self
                    .to
                    .upgrade()
                    .ok_or_else(|| anyhow::anyhow!("peer disconnected"))?;
                session::handle(&to, Actor::Peer(self.from.clone()), request).await
            })
        }
        fn connected(&self) -> bool {
            self.online.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn state(&self) -> Value {
            let online = self.connected();
            let caps = self.caps.lock().unwrap().clone();
            if online {
                json!({
                    "state": "connected",
                    "daemon": { "shared": false, "capabilities": caps }
                })
            } else {
                json!({
                    "state": "disconnected",
                    "daemon": { "shared": false }
                })
            }
        }
    }

    // Verify wire backward compatibility of `Action::MoveThread::raise_only`:
    // `false` omits `raise_only` on the wire, and JSON without `raise_only` decodes to `false`.
    let plain_move = Action::MoveThread {
        id: "t1".into(),
        position: 0,
        warp: Some("w1".into()),
        raise_only: false,
    };
    let wire = serde_json::to_value(&plain_move)?;
    assert!(
        wire.get("raise_only").is_none(),
        "raise_only: false must be omitted from wire JSON: {wire}"
    );
    let decoded: Action = serde_json::from_value(json!({
        "action": "move_thread",
        "id": "t1",
        "position": 0,
        "warp": "w1",
    }))?;
    assert!(matches!(
        decoded,
        Action::MoveThread {
            raise_only: false,
            ..
        }
    ));

    let dir_a = tempfile::tempdir()?;
    let dir_b = tempfile::tempdir()?;
    let core_a = crate::projector_tests::core(dir_a.path())?;
    let core_b = crate::projector_tests::core(dir_b.path())?;
    let host_a = core_a.state.host.clone();
    let host_b = core_b.state.host.clone();
    let full_caps: Vec<String> = crate::peers::DIAL_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let legacy_caps = vec![crate::link::PULL.into(), crate::link::SIDEBAR_ORDER.into()];

    let link_a_to_b = Arc::new(DynamicPeerLink {
        to: core_b.downgrade(),
        from: host_a.clone(),
        online: std::sync::atomic::AtomicBool::new(false),
        caps: Mutex::new(Vec::new()),
        seen_kinds: Mutex::new(Vec::new()),
    });
    core_a
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            host_b.clone(),
            "host-b".into(),
            link_a_to_b.clone(),
        )))?;
    core_b
        .state
        .peers
        .register(Arc::new(crate::peers::Peer::new(
            host_a.clone(),
            "host-a".into(),
            Arc::new(DynamicPeerLink {
                to: core_a.downgrade(),
                from: host_b.clone(),
                online: std::sync::atomic::AtomicBool::new(true),
                caps: Mutex::new(full_caps.clone()),
                seen_kinds: Mutex::new(Vec::new()),
            }),
        )))?;

    // Shared warp W exists on BOTH hosts and is actively shared on BOTH hosts!
    let caller_a = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Caller A")?;
    let parent_p = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Parent P")?;
    let anchor_a = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Anchor A")?;
    let b_anchor = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "Anchor B")?;
    let stale_t = create_thread(
        &mut core_b.state.store.lock(),
        dir_b.path(),
        "Stale B Thread",
    )?;
    let shared_w = core_b.state.store.lock().create_warp("Both Shared W")?.id;
    run_action(
        &core_b,
        Actor::User,
        Action::AssignWarp {
            id: b_anchor.clone(),
            warp: Some(shared_w.clone()),
        },
    )
    .await?;
    // Replicate W to A and P to B BEFORE creating unseen B-owned child C!
    crate::session_tests::catch_up(&core_a, &core_b).await?;
    crate::session_tests::catch_up(&core_b, &core_a).await?;
    run_action(
        &core_a,
        Actor::User,
        Action::AssignWarp {
            id: anchor_a.clone(),
            warp: Some(shared_w.clone()),
        },
    )
    .await?;
    for (dir, host, sid) in [
        (dir_a.path(), &host_a, "share-w-on-a"),
        (dir_b.path(), &host_b, "share-w-on-b"),
    ] {
        TeamSharingDb::open(dir, host)?.upsert_share(UpsertShareInput {
            id: Some(sid.into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_w.clone(),
            host_ids: vec![host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        })?;
    }
    // Create unseen B-owned child C on B (parent = A's P, NOT replicated to A!).
    let child_c = create_thread(&mut core_b.state.store.lock(), dir_b.path(), "Unseen C")?;
    {
        let st = core_b.state.store.lock();
        let mut c = st.thread(&child_c)?;
        c.parent = Some(parent_p.clone());
        st.save_thread(&c)?;
    }

    // 1. Offline peer B MUST fail closed upfront before awaiting approval or mutating P!
    let offline_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": parent_p,
            "warp": shared_w,
            "top": true,
            "host": "host-b",
        }),
    )
    .await
    .expect_err("assign_and_raise to offline peer must fail closed");
    assert!(
        format!("{offline_err:#}").contains("offline"),
        "expected offline error: {offline_err:#}"
    );
    assert_eq!(core_a.state.store.lock().thread(&parent_p)?.warp, None);
    assert_eq!(core_b.state.store.lock().thread(&child_c)?.warp, None);

    // `Action::MoveThread { raise_only: true }` MUST declare `SIDEBAR_RAISE_ONLY` at
    // transport send time so older decoders (`daeeaeb268d`, which ignore `raise_only` and
    // run membership-changing `Store::reorder`) can never receive it, even across reconnects,
    // while upgraded shared daemons (which strip `TEAM_SHARING_HUMAN_APPROVAL` but keep
    // `SIDEBAR_RAISE_ONLY`) still support position-only raises and sidebar reorders.
    assert!(
        crate::peers::DIAL_CAPABILITIES.contains(&crate::link::SIDEBAR_RAISE_ONLY),
        "SIDEBAR_RAISE_ONLY must be advertised in DIAL_CAPABILITIES"
    );
    assert!(
        !crate::link::PEER_ONLY_CAPABILITIES.contains(&crate::link::SIDEBAR_RAISE_ONLY),
        "SIDEBAR_RAISE_ONLY must remain advertised on shared daemons"
    );
    assert_eq!(
        Request::Act {
            action: Action::MoveThread {
                id: "t1".into(),
                position: 0,
                warp: Some("w1".into()),
                raise_only: true,
            },
        }
        .requires(),
        Some(crate::link::SIDEBAR_RAISE_ONLY)
    );
    assert_eq!(
        Request::Act {
            action: Action::MoveThread {
                id: "t1".into(),
                position: 0,
                warp: Some("w1".into()),
                raise_only: false,
            },
        }
        .requires(),
        Some(crate::link::SIDEBAR_ORDER)
    );

    // 2. Connected legacy peer B (lacking `TEAM_SHARING_HUMAN_APPROVAL`, like `daeeaeb268d`):
    //    both `assign_and_raise` AND `warps::act move_thread` with stale replica membership
    //    (A's replica thinks B-owned thread `stale_t` has `warp: None`, while B has moved it
    //    into `shared_w`) MUST fail closed without sending an unsafe `MoveThread`!
    run_action(
        &core_b,
        Actor::User,
        Action::AssignWarp {
            id: stale_t.clone(),
            warp: Some(shared_w.clone()),
        },
    )
    .await?;
    assert_eq!(
        core_a.state.store.lock().thread(&stale_t)?.warp,
        None,
        "A's replica is intentionally stale (warp: None)"
    );
    assert_eq!(
        core_b.state.store.lock().thread(&stale_t)?.warp.as_deref(),
        Some(shared_w.as_str())
    );
    *link_a_to_b.caps.lock().unwrap() = legacy_caps;
    link_a_to_b
        .online
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let legacy_raise_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": parent_p,
            "warp": shared_w,
            "top": true,
            "host": "host-b",
        }),
    )
    .await
    .expect_err(
        "assign_and_raise to legacy peer lacking TEAM_SHARING_HUMAN_APPROVAL must fail closed",
    );
    assert!(
        format!("{legacy_raise_err:#}").contains("position-only sidebar raise"),
        "expected upgrade-required error: {legacy_raise_err:#}"
    );
    // Grant acting-for-user so `warps::act move_thread` reaches the peer-forwarding path.
    core_a.state.store.lock().set_delegate(&caller_a, true)?;
    let legacy_act_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "act",
            "thread": stale_t,
            "host": "host-b",
            "action": {"action": "move_thread", "position": 0},
        }),
    )
    .await
    .expect_err("act move_thread to legacy peer with stale replica must fail closed");
    assert!(
        format!("{legacy_act_err:#}").contains("position-only sidebar reorder"),
        "expected upgrade-required error: {legacy_act_err:#}"
    );
    assert!(
        link_a_to_b.seen_kinds.lock().unwrap().is_empty(),
        "must never send MoveThread to legacy decoder lacking SIDEBAR_RAISE_ONLY"
    );
    assert_eq!(
        core_b.state.store.lock().thread(&stale_t)?.warp.as_deref(),
        Some(shared_w.as_str()),
        "legacy peer B's warp membership for stale_t must remain intact"
    );
    assert_eq!(core_a.state.store.lock().thread(&parent_p)?.warp, None);
    assert_eq!(core_b.state.store.lock().thread(&child_c)?.warp, None);

    // 2b. Upgraded shared daemon (advertises `SIDEBAR_RAISE_ONLY` without
    //     `TEAM_SHARING_HUMAN_APPROVAL`, as `filter_hello_capabilities` produces for shared
    //     daemons): pure sidebar reorder (`act move_thread` omitting `warp`) and `assign top:true`
    //     BOTH succeed position-only without modifying `.warp`, while explicit `warp` changes on
    //     a shared host are refused cleanly!
    let shared_caps = vec![
        crate::link::PULL.into(),
        crate::link::SIDEBAR_ORDER.into(),
        crate::link::SIDEBAR_RAISE_ONLY.into(),
    ];
    *link_a_to_b.caps.lock().unwrap() = shared_caps;
    crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "act",
            "thread": stale_t,
            "host": "host-b",
            "action": {"action": "move_thread", "position": 0},
        }),
    )
    .await?;
    assert_eq!(
        core_b.state.store.lock().thread(&stale_t)?.warp.as_deref(),
        Some(shared_w.as_str()),
        "shared-daemon position-only reorder must preserve authoritative warp on host B"
    );
    let shared_warp_change_err = crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "act",
            "thread": stale_t,
            "host": "host-b",
            "action": {"action": "move_thread", "position": 0, "warp": null},
        }),
    )
    .await
    .expect_err("explicit warp membership change via act move_thread on shared host must fail");
    assert!(
        format!("{shared_warp_change_err:#}").contains("shared host"),
        "expected shared-host warp error: {shared_warp_change_err:#}"
    );
    link_a_to_b.seen_kinds.lock().unwrap().clear();

    // 3. Upgraded peer B reconnect during approval wait: A awaits human approval to assign P
    //    into A's shared warp W while B briefly reconnects. After human approves on A, A builds
    //    the raise request from fresh capabilities (`Request::Warp { raiseOnly: true }`), NOT a
    //    cached bare `MoveThread`, and unseen B-owned child C is NEVER moved into W!
    *link_a_to_b.caps.lock().unwrap() = full_caps.clone();
    let core_a_task = core_a.clone();
    let caller_task = caller_a.clone();
    let parent_task = parent_p.clone();
    let warp_task = shared_w.clone();
    let assign_task = tokio::spawn(async move {
        crate::warps::execute(
            &core_a_task,
            &caller_task,
            json!({
                "op": "assign",
                "thread": parent_task,
                "warp": warp_task,
                "top": true,
                "host": "host-b",
            }),
        )
        .await
    });
    let req_id = wait_for_pending_approval(&core_a, &caller_a).await;
    // B goes offline briefly, then reconnects as an upgraded peer BEFORE approval resolves!
    link_a_to_b
        .online
        .store(false, std::sync::atomic::Ordering::SeqCst);
    *link_a_to_b.caps.lock().unwrap() = full_caps;
    link_a_to_b
        .online
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // Human approves on A.
    run_action(
        &core_a,
        Actor::User,
        Action::Approve {
            id: caller_a.clone(),
            request: req_id,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assign_task.await??;
    assert_eq!(
        core_a.state.store.lock().thread(&parent_p)?.warp.as_deref(),
        Some(shared_w.as_str())
    );
    assert_eq!(
        core_b.state.store.lock().thread(&child_c)?.warp,
        None,
        "upgraded peer B must NEVER move unseen child C into shared warp W without approval"
    );
    assert_eq!(
        link_a_to_b.seen_kinds.lock().unwrap().as_slice(),
        &["warp"],
        "fresh capabilities after approval must send Request::Warp raiseOnly, not cached MoveThread"
    );

    // 4. Even if `Action::MoveThread { raise_only: true }` arrived directly on upgraded
    //    peer B, B runs position-only reorder and NEVER moves C into W!
    session::handle(
        &core_b,
        Actor::Peer(host_a.clone()),
        Request::Act {
            action: Action::MoveThread {
                id: parent_p.clone(),
                position: 0,
                warp: Some(shared_w.clone()),
                raise_only: true,
            },
        },
    )
    .await?;
    assert_eq!(
        core_b.state.store.lock().thread(&child_c)?.warp,
        None,
        "Action::MoveThread with raise_only: true must NEVER call set_thread_warp or move child C"
    );

    // 4. Local agent calling `warps::execute` with `raiseOnly: true` MUST NOT
    //    silently void its own assignment — `raiseOnly` is only honored on peer-forwarded Warp RPCs.
    let solo = create_thread(&mut core_a.state.store.lock(), dir_a.path(), "Solo Agent")?;
    let unshared_a = core_a.state.store.lock().create_warp("Unshared A")?.id;
    crate::warps::execute(
        &core_a,
        &caller_a,
        json!({
            "op": "assign",
            "thread": solo,
            "warp": unshared_a,
            "top": true,
            "host": host_a,
            "raiseOnly": true,
        }),
    )
    .await?;
    assert_eq!(
        core_a.state.store.lock().thread(&solo)?.warp.as_deref(),
        Some(unshared_a.as_str()),
        "local agent passing raiseOnly: true must NOT bypass/void assignment"
    );
    Ok(())
}

#[tokio::test]
async fn remote_control_take_in_and_import_thread_refuse_shared_warp() -> Result<()> {
    let dir_rx = tempfile::tempdir()?;
    let dir_tx = tempfile::tempdir()?;
    let receiver = crate::projector_tests::core(dir_rx.path())?;
    let sender = crate::projector_tests::core(dir_tx.path())?;

    let shared_w = receiver
        .state
        .store
        .lock()
        .create_warp("Receiver Shared Warp")?
        .id;
    let unshared_w = receiver
        .state
        .store
        .lock()
        .create_warp("Receiver Unshared Warp")?
        .id;
    rpcs::upsert_live(
        &receiver,
        None,
        UpsertShareInput {
            id: Some("take-in-shared-warp".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: shared_w.clone(),
            host_ids: vec![receiver.state.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        },
        None,
    )
    .await?;

    // Sender builds a manifest whose `.warp` targets `shared_w` on the receiving host.
    let imported_id = create_thread(
        &mut sender.state.store.lock(),
        dir_tx.path(),
        "Handoff Thread",
    )?;
    let mut shared_manifest = sender.state.store.lock().manifest(&imported_id)?;
    shared_manifest["details"]["thread"]["warp"] = json!(shared_w);

    // 1. Opus 5.5 exact probe (`Created`): `remote_control::take_in` MUST fail closed and NOT
    //    land the imported thread in the shared warp!
    assert!(
        crate::remote_control::take_in(&receiver, &shared_manifest, &sender.state.host, "Sender")
            .is_err(),
        "remote_control::take_in targeting a shared warp must fail closed"
    );
    assert!(
        receiver
            .state
            .store
            .lock()
            .find_thread(&imported_id)?
            .is_none(),
        "refused take_in must not persist thread in receiver store"
    );

    // 2. `Replaced` and `Forked` branches of `import_thread_authorized` MUST ALSO refuse moving
    //    an existing thread / divergent fork into `shared_w`!
    let mut unshared_manifest = sender.state.store.lock().manifest(&imported_id)?;
    unshared_manifest["details"]["thread"]["warp"] = json!(unshared_w);
    let (outcome, imported) = crate::remote_control::take_in(
        &receiver,
        &unshared_manifest,
        &sender.state.host,
        "Sender",
    )?;
    assert_eq!(outcome, crate::records::Import::Created);
    assert_eq!(imported.warp.as_deref(), Some(unshared_w.as_str()));

    // Advance sender transcript so import would take the `Replaced` path, targeting `shared_w`.
    sender.state.store.lock().event(&json!({
        "threadId": imported_id,
        "kind": "item",
        "item": {"id": "tx-step-2", "threadId": imported_id, "kind": "assistant", "text": "more", "state": "complete"}
    }))?;
    let mut replace_shared = sender.state.store.lock().manifest(&imported_id)?;
    replace_shared["details"]["thread"]["warp"] = json!(shared_w);
    assert!(
        crate::remote_control::take_in(&receiver, &replace_shared, &sender.state.host, "Sender")
            .is_err(),
        "take_in Replaced path targeting a shared warp must fail closed atomically"
    );
    // Atomic rollback: existing thread remains intact in `unshared_w`!
    assert_eq!(
        receiver
            .state
            .store
            .lock()
            .thread(&imported_id)?
            .warp
            .as_deref(),
        Some(unshared_w.as_str())
    );

    // Diverge receiver transcript so import would take the `Forked` path, targeting `shared_w`.
    receiver.state.store.lock().event(&json!({
        "threadId": imported_id,
        "kind": "item",
        "item": {"id": "rx-diverge", "threadId": imported_id, "kind": "assistant", "text": "local", "state": "complete"}
    }))?;
    assert!(
        crate::remote_control::take_in(&receiver, &replace_shared, &sender.state.host, "Sender")
            .is_err(),
        "take_in Forked path targeting a shared warp must fail closed"
    );
    assert_eq!(
        receiver
            .state
            .store
            .lock()
            .threads()?
            .iter()
            .filter(|t| t.warp.as_deref() == Some(shared_w.as_str()))
            .count(),
        0,
        "zero threads may land in receiver's shared warp via take_in"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manifest_for_host_releases_share_mutation_lock_before_fill_fork() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let source = create_thread(&mut core.state.store.lock(), dir.path(), "Source thread")?;
    let target = create_thread(&mut core.state.store.lock(), dir.path(), "Share target")?;
    core.state.store.lock().event(&json!({
        "kind": "modelItem",
        "threadId": source,
        "item": {"type": "message", "id": "fork-item-1", "role": "user", "content": [{"type": "input_text", "text": "hello"}]}
    }))?;
    core.state.store.lock().event(&json!({
        "threadId": source,
        "kind": "item",
        "item": {"id": "fork-item-1", "threadId": source, "kind": "user", "text": "hello", "state": "complete"}
    }))?;

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let entered_tx = std::sync::Mutex::new(Some(entered_tx));
    let release_rx = std::sync::Mutex::new(release_rx);
    let _hook = crate::fork::set_before_fill_fork_hook(&core.state.root, move || {
        if let Some(tx) = entered_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(30));
    });

    let core_for_fork = core.clone();
    let src_for_fork = source.clone();
    let fork_task = tokio::spawn(async move {
        crate::fork::manifest_for_host(&core_for_fork, src_for_fork, None, "Host A".into()).await
    });

    tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
        .await
        .expect("manifest_for_host should enter fill_fork")
        .expect("fill_fork hook sender dropped");

    // Run `upsert_live` on a separate task so a blocking `SHARE_MUTATION_LOCK`
    // wait cannot stall the timeout timer; if `manifest_for_host` still held the
    // lock inside `fill_fork`, this 2 s timeout fails deterministically.
    let core_for_upsert = core.clone();
    let target_for_upsert = target.clone();
    let upsert_task = tokio::spawn(async move {
        rpcs::upsert_live(
            &core_for_upsert,
            None,
            UpsertShareInput {
                id: Some("fork-concurrent-share".into()),
                target_kind: ShareTargetKind::Thread,
                target_id: target_for_upsert,
                host_ids: vec![core_for_upsert.state.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Read,
                writes_paused: false,
                acl: Vec::new(),
            },
            None,
        )
        .await
    });
    let (share, _) = tokio::time::timeout(std::time::Duration::from_secs(2), upsert_task)
        .await
        .expect("concurrent share upsert must not stall on manifest_for_host::fill_fork")??;
    assert_eq!(share.target_id, target);
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        rpcs::revoke_live(&core, &share.id),
    )
    .await
    .expect("concurrent share revoke must not stall on manifest_for_host::fill_fork")?;

    let _ = release_tx.send(());
    let manifest = fork_task.await??;
    assert!(manifest["details"]["thread"]["id"].as_str().is_some());
    Ok(())
}

#[tokio::test]
async fn pause_writes_unpause_and_warp_widening_approvals_include_audience_permission_and_titles()
-> Result<()> {
    // Isolate process-wide `SHARED_WORKSPACES` registration: a thread the
    // warp tool creates under the shared thread runs workspace setup, whose
    // `load_sandboxed_git_check` registers the shared thread's directory.
    if !super::tests::run_isolated_shared_ws_test(
        "team_sharing::tool_rpcs_routing_tests::pause_writes_unpause_and_warp_widening_approvals_include_audience_permission_and_titles",
        "RIVER_PILOT_TEST_PAUSE_WRITES_APPROVALS_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    enable_hosted_stub(&core, "test-pause-writes-enriched-dir")?;
    let tid = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "secret_runbook\nline_two",
    )?;
    let warp_id = {
        let mut st = core.state.store.lock();
        st.create_warp("ops_shared_warp")?.id
    };
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "caller_thread")?;
    let normal = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "incident_triage_thread",
    )?;

    // 1. PauseWrites unpause approval includes targetKind, targetTitle, audienceKind, permission, and acl,
    //    and collapses newlines in the single-line header while preserving verbatim targetTitle in JSON.
    let (thread_share, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("share-thread-resume".into()),
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Write,
            writes_paused: true,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "alice_dev@example.com".into(),
            }],
        },
        None,
    )
    .await?;

    let (resume_prompt, resume_res) = run_team_share_with_human_decision(
        &core,
        &tid,
        json!({"op": "pause_writes", "id": thread_share.id, "paused": false}),
        true,
    )
    .await;
    resume_res?;
    let (resume_header, resume_json_str) = resume_prompt
        .split_once('\n')
        .expect("pause_writes approval text must have header and JSON body");
    assert!(
        resume_header.contains("secret_runbook line_two")
            && resume_header.contains("alice_dev@example.com"),
        "pause_writes approval header must collapse newlines and name target title and recipients: {resume_header}"
    );
    let resume_body: Value = serde_json::from_str(resume_json_str)?;
    assert_eq!(resume_body["op"], "pause_writes");
    assert_eq!(resume_body["targetKind"], "thread");
    assert_eq!(resume_body["targetTitle"], "secret_runbook\nline_two");
    assert_eq!(resume_body["audienceKind"], "emails");
    assert_eq!(resume_body["permission"], "write");
    assert_eq!(resume_body["writesPaused"], false);
    assert_eq!(
        resume_body["acl"],
        json!([{"kind": "email", "id": "alice_dev@example.com"}])
    );

    // 2. Warp widening approvals (`assign` and `spawn`) include audienceKind, permission, writesPaused, acl, and warpName.
    rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("share-warp-widen".into()),
            target_kind: ShareTargetKind::Warp,
            target_id: warp_id.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "bob_ops@example.com".into(),
            }],
        },
        None,
    )
    .await?;

    let c1 = core.clone();
    let caller1 = caller.clone();
    let normal1 = normal.clone();
    let wid1 = warp_id.clone();
    let assign_task = tokio::spawn(async move {
        crate::warps::execute(
            &c1,
            &caller1,
            json!({"op": "assign", "thread": normal1, "warp": wid1}),
        )
        .await
    });
    let assign_req = wait_for_pending_approval(&core, &caller).await;
    let assign_text = core
        .state
        .store
        .lock()
        .pending_approval(&caller)?
        .expect("assign approval item")
        .text;
    let (_, assign_json_str) = assign_text
        .split_once('\n')
        .expect("warp assign approval must have header and JSON body");
    let assign_body: Value = serde_json::from_str(assign_json_str)?;
    assert_eq!(assign_body["op"], "assign");
    assert_eq!(assign_body["warpName"], "ops_shared_warp");
    assert_eq!(assign_body["audienceKind"], "emails");
    assert_eq!(assign_body["permission"], "write");
    assert_eq!(assign_body["writesPaused"], false);
    assert_eq!(
        assign_body["acl"],
        json!([{"kind": "email", "id": "bob_ops@example.com"}])
    );
    assert_eq!(
        assign_body["newlySharedThreads"],
        json!([{"id": normal, "title": "incident_triage_thread"}])
    );
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: caller.clone(),
            request: assign_req,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    assign_task.await??;

    let c2 = core.clone();
    let parent2 = normal.clone();
    let spawn_task = tokio::spawn(async move {
        crate::warps::execute(
            &c2,
            &parent2,
            json!({"op": "spawn", "title": "new_child_worker", "prompt": "do work"}),
        )
        .await
    });
    let spawn_req = wait_for_pending_approval(&core, &normal).await;
    let spawn_text = core
        .state
        .store
        .lock()
        .pending_approval(&normal)?
        .expect("spawn approval item")
        .text;
    let (_, spawn_json_str) = spawn_text
        .split_once('\n')
        .expect("warp spawn approval must have header and JSON body");
    let spawn_body: Value = serde_json::from_str(spawn_json_str)?;
    assert_eq!(spawn_body["op"], "spawn");
    assert_eq!(spawn_body["warpName"], "ops_shared_warp");
    assert_eq!(spawn_body["title"], "new_child_worker");
    assert_eq!(spawn_body["audienceKind"], "emails");
    assert_eq!(spawn_body["permission"], "write");
    assert_eq!(spawn_body["writesPaused"], false);
    assert_eq!(
        spawn_body["acl"],
        json!([{"kind": "email", "id": "bob_ops@example.com"}])
    );
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: normal.clone(),
            request: spawn_req,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    spawn_task.await??;
    Ok(())
}

#[tokio::test]
async fn team_share_tool_availability_requires_paired_peer_hosted_directory_or_existing_share()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let caller = create_thread(&mut core.state.store.lock(), dir.path(), "Caller")?;
    let caller_row = core.state.store.lock().thread(&caller)?;
    let has_team_share = |c: &Core| {
        crate::agent::test_river_pilot_host(c, &caller_row)
            .specs()
            .iter()
            .any(|s| s.name == crate::tools::TEAM_SHARE)
    };

    // 1. Fresh daemon: 0 peers, hosted off, 0 shares -> team_share absent AND sqlite NOT created.
    assert!(!has_team_share(&core));
    assert!(
        !dir.path().join("team-sharing.sqlite").exists(),
        "checking tool_available must never create team-sharing.sqlite on a fresh daemon"
    );

    // 2. Hosted enabled WITHOUT an available directory -> still absent.
    core.state
        .config
        .lock()
        .team_sharing
        .hosted_directory_enabled = true;
    assert!(!has_team_share(&core));

    // 3. Hosted enabled WITH an available directory -> present.
    crate::modules::register(Arc::new(StubDirectoryModule {
        id: "test-tool-avail-dir",
        dirs: vec![Arc::new(StubDirectory {
            id: "test-tool-avail-dir-1",
            label: "Test Avail Directory",
            host_filter: core.state.host.clone(),
            result: Mutex::new(Some(Ok(Vec::new()))),
        })],
    }))?;
    assert!(has_team_share(&core));

    // Turning hosted back off -> absent again.
    core.state
        .config
        .lock()
        .team_sharing
        .hosted_directory_enabled = false;
    assert!(!has_team_share(&core));

    // 4. Existing local share keeps team_share available even while hosted is off.
    let (share, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("avail-local-share".into()),
            target_kind: ShareTargetKind::Thread,
            target_id: caller.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "alice@example.com".into(),
            }],
        },
        None,
    )
    .await?;
    assert!(
        has_team_share(&core),
        "existing share must keep team_share available so it can be listed and revoked"
    );

    // Sharing off or shared daemon still hides team_share even when a share exists.
    core.state.config.lock().team_sharing.iroh_enabled = Some(false);
    assert!(!has_team_share(&core));
    core.state.config.lock().team_sharing.iroh_enabled = None;
    core.state.config.lock().shared_daemon.enabled = true;
    assert!(!has_team_share(&core));
    core.state.config.lock().shared_daemon.enabled = false;
    assert!(has_team_share(&core));

    // 6. Revoking the last local share hides team_share again.
    rpcs::revoke_live(&core, &share.id).await?;
    assert!(!has_team_share(&core));
    Ok(())
}

#[tokio::test]
async fn team_share_refuses_unreachable_org_emails_and_unpaired_peers_before_approval() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    let tid = create_thread(
        &mut core.state.store.lock(),
        dir.path(),
        "Unreachable Check",
    )?;

    // 1. org and emails fail visibly when hosted_directory_enabled is false (no prompt, no sqlite).
    let org_err = tokio::time::timeout(
        Duration::from_secs(2),
        run_team_share(
            &core,
            &tid,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": tid,
                "audience_kind": "org",
                "permission": "read"
            }),
        ),
    )
    .await
    .expect("org share must fail immediately without prompting")
    .expect_err("org share must fail when hosted sharing is off");
    assert!(
        org_err.to_string().contains("Hosted team sharing"),
        "expected plain hosted-sharing error, got: {org_err:#}"
    );
    assert!(core.state.store.lock().pending_approval(&tid)?.is_none());

    let email_err = tokio::time::timeout(
        Duration::from_secs(2),
        run_team_share(
            &core,
            &tid,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": tid,
                "audience_kind": "emails",
                "permission": "read",
                "acl": [{"kind": "email", "id": "alice@example.com"}]
            }),
        ),
    )
    .await
    .expect("emails share must fail immediately without prompting")
    .expect_err("emails share must fail when hosted sharing is off");
    assert!(
        email_err.to_string().contains("Hosted team sharing"),
        "expected plain hosted-sharing error, got: {email_err:#}"
    );
    assert!(core.state.store.lock().pending_approval(&tid)?.is_none());

    // 2. Hosted enabled without any registered/available directory also fails visibly.
    core.state
        .config
        .lock()
        .team_sharing
        .hosted_directory_enabled = true;
    let no_dir_err = tokio::time::timeout(
        Duration::from_secs(2),
        run_team_share(
            &core,
            &tid,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": tid,
                "audience_kind": "emails",
                "permission": "read",
                "acl": [{"kind": "email", "id": "alice@example.com"}]
            }),
        ),
    )
    .await
    .expect("emails share without directory must fail immediately without prompting")
    .expect_err("emails share must fail when no hosted directory is available");
    assert!(
        no_dir_err.to_string().contains("Hosted team sharing"),
        "expected plain hosted-sharing error, got: {no_dir_err:#}"
    );
    core.state
        .config
        .lock()
        .team_sharing
        .hosted_directory_enabled = false;

    // 3. PauseWrites(paused=false) refuses unreachable Emails share when hosted is off.
    let (paused_email_share, _) = rpcs::upsert_live(
        &core,
        None,
        UpsertShareInput {
            id: Some("paused-email-unreachable".into()),
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![core.state.host.clone()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Write,
            writes_paused: true,
            acl: vec![super::AclRecipient {
                kind: super::RecipientKind::Email,
                id: "alice@example.com".into(),
            }],
        },
        None,
    )
    .await?;
    let resume_email_err = tokio::time::timeout(
        Duration::from_secs(2),
        run_team_share(
            &core,
            &tid,
            json!({"op": "pause_writes", "id": paused_email_share.id, "paused": false}),
        ),
    )
    .await
    .expect("resuming paused emails share with hosted off must fail immediately")
    .expect_err("resuming paused emails share when hosted is off must fail");
    assert!(resume_email_err.to_string().contains("Hosted team sharing"));
    rpcs::revoke_live(&core, &paused_email_share.id).await?;

    // 4. TOCTOU check for hosted_directory_enabled toggled off while Org approval is pending.
    enable_hosted_stub(&core, "test-toctou-hosted-dir")?;
    let (c_h, t_h) = (core.clone(), tid.clone());
    let hosted_toctou_task = tokio::spawn(async move {
        run_team_share(
            &c_h,
            &t_h,
            json!({
                "op": "share",
                "target_kind": "thread",
                "target_id": t_h,
                "audience_kind": "org",
                "permission": "read"
            }),
        )
        .await
    });
    let hosted_req = wait_for_pending_approval(&core, &tid).await;
    core.state
        .config
        .lock()
        .team_sharing
        .hosted_directory_enabled = false;
    run_action(
        &core,
        Actor::User,
        Action::Approve {
            id: tid.clone(),
            request: hosted_req,
            allow: true,
            for_thread: false,
            answers: Default::default(),
        },
    )
    .await?;
    let hosted_toctou_err = hosted_toctou_task
        .await?
        .expect_err("approving stale Org prompt after disabling hosted sharing must fail closed");
    assert!(
        hosted_toctou_err
            .to_string()
            .contains("Hosted team sharing")
    );
    assert!(
        TeamSharingDb::open_if_exists_read_only(dir.path())?
            .and_then(|d| d.get_share_by_target(ShareTargetKind::Thread, &tid).ok())
            .flatten()
            .is_none()
    );
    Ok(())
}
