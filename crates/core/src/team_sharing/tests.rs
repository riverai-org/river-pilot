use std::{
    collections::{BTreeSet, HashSet},
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
};

use anyhow::Result;
use parking_lot::Mutex;
use river_pilot_harness::tools::BoxFuture;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor},
    app::Core,
    artifact_shares::{is_flags_blocked_for_sharing, is_thread_blocked_for_sharing},
    briefs,
    delegation::{Caller, RequestState},
    handoff::require_peer_supports_flags,
    link::{
        self,
        serve::{PeerFlagFilter, allow_share_event, filter_hello_capabilities},
        wire::{ClientId, Hello, LINK_LEVEL, PROTOCOL, Role},
    },
    model::{Placement, Status, Thread, Workspace},
    modules::{ExtensionModule, register},
    peers::{Peer, Session},
    provider::{Connect, PresetTeam, parse as parse_preset, presets},
    search,
    session::{CallPolicy, Request, handle_in_with_policy},
    snapshot,
    store::Store,
    team_sharing::{
        AclRecipient, AudienceKind, CONFIG_FILE, DB_FILE, DirectoryPeer, DirectoryShare, EVENT,
        LOCAL_ONLY_FLAG, RecipientKind, RemoteRequestRoute, RemoteRoute, SharePermission,
        ShareTargetKind, TeamDirectory, TeamReplyOutboxEntry, TeamSharingConfig, TeamSharingDb,
        UpsertShareInput, blocking_move_state, clear_blocking_move_state, db_path, directories,
        filter_shareable_warp_threads, is_local_only, on_clear_local_history, on_thread_purged,
        preflight_share_thread, reconcile_host_identity,
    },
};

fn workspace(root: &std::path::Path) -> Workspace {
    Workspace {
        cwd: root.to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn user_version(store: &Store) -> Result<i64> {
    Ok(store
        .conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

#[test]
fn config_defaults_roundtrip_strict_and_disjoint_from_internal_team_toml() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cfg_path = dir.path().join("config.toml");

    // Missing file returns off-by-default settings.
    let defaults = TeamSharingConfig::load(&cfg_path)?;
    assert_eq!(defaults.iroh_enabled, None);
    assert!(!defaults.hosted_directory_enabled);
    assert!(defaults.require_approval);
    assert!(!defaults.iroh_active(false));
    assert!(defaults.iroh_active(true));

    // Explicit false stays off even when shares exist; explicit true is on.
    let disabled = TeamSharingConfig {
        iroh_enabled: Some(false),
        hosted_directory_enabled: false,
        require_approval: true,
    };
    assert!(!disabled.iroh_active(true));
    assert!(
        TeamSharingConfig {
            iroh_enabled: Some(true),
            ..disabled
        }
        .iroh_active(false)
    );

    // Sibling team.toml does not collide with team-sharing.toml.
    let internal_team = dir.path().join("team.toml");
    fs_err::write(
        &internal_team,
        "enabled = true\nrelay = \"wss://example.test\"\n",
    )?;
    assert_eq!(TeamSharingConfig::load(&cfg_path)?, defaults);

    let saved = TeamSharingConfig {
        iroh_enabled: Some(false),
        hosted_directory_enabled: false,
        require_approval: false,
    };
    saved.save(&cfg_path)?;
    let raw = fs_err::read_to_string(dir.path().join(CONFIG_FILE))?;
    assert!(raw.contains("irohEnabled = false"), "{raw}");
    assert!(raw.contains("hostedDirectoryEnabled = false"), "{raw}");
    assert!(raw.contains("requireApproval = false"), "{raw}");
    assert_eq!(TeamSharingConfig::load(&cfg_path)?, saved);
    assert_eq!(
        fs_err::read_to_string(&internal_team)?,
        "enabled = true\nrelay = \"wss://example.test\"\n"
    );

    // Explicit opt-in (`hostedDirectoryEnabled = true`) round-trips cleanly on save & load,
    // while `Default::default()` keeps hosted team sharing off by default.
    let opt_in = TeamSharingConfig {
        iroh_enabled: Some(true),
        hosted_directory_enabled: true,
        require_approval: false,
    };
    opt_in.save(&cfg_path)?;
    assert_eq!(TeamSharingConfig::load(&cfg_path)?, opt_in);

    // deny_unknown_fields rejects unknown keys.
    fs_err::write(dir.path().join(CONFIG_FILE), "unknownKey = true\n")?;
    assert!(TeamSharingConfig::load(&cfg_path).is_err());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn sidecar_db_crud_constraints_monotonic_versions_and_lifecycle_hooks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host_a = "host-alpha";
    let host_b = "host-beta";

    // Off-by-default: opening Core never creates team-sharing.sqlite.
    {
        let _core = crate::session_tests::core_at(root.path())?;
    }
    assert!(!db_path(root.path()).exists());
    assert!(!reconcile_host_identity(root.path(), host_a)?);
    assert!(!db_path(root.path()).exists());

    // Sibling team.sqlite stays completely untouched by all team-sharing hooks.
    let sibling_internal_db = root.path().join("team.sqlite");
    fs_err::write(&sibling_internal_db, b"internal-team-db-sentinel")?;

    let mut db = TeamSharingDb::open(root.path(), host_a)?;
    assert_eq!(db.host_id()?.as_deref(), Some(host_a));
    assert_eq!(db.share_set_version()?, 0);
    assert_eq!(db.applied_version()?, 0);
    assert!(!db.has_any_shares()?);

    // Create thread share with email ACL (normalized & deduplicated).
    let s1 = db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Thread,
        target_id: "thread-1".into(),
        host_ids: vec![host_a.into()],
        audience_kind: AudienceKind::Emails,
        permission: SharePermission::Write,
        writes_paused: false,
        acl: vec![
            AclRecipient {
                kind: RecipientKind::Email,
                id: "  User@Example.COM ".into(),
            },
            AclRecipient {
                kind: RecipientKind::Email,
                id: "user@example.com".into(),
            },
        ],
    })?;
    assert_eq!(s1.version, 1);
    assert_eq!(db.share_set_version()?, 1);
    assert_eq!(s1.acl.len(), 1);
    assert_eq!(s1.acl[0].id, "user@example.com");
    assert!(db.has_any_shares()?);

    // Reject incompatible ACL kind, empty ACL for Emails/Peers, and empty host_ids.
    assert!(
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Warp,
            target_id: "warp-bad".into(),
            host_ids: vec![host_a.into()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: vec![AclRecipient {
                kind: RecipientKind::Peer,
                id: "peer-1".into(),
            }],
        })
        .is_err()
    );
    assert!(
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: "thread-empty-acl".into(),
            host_ids: vec![host_a.into()],
            audience_kind: AudienceKind::Emails,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        })
        .is_err()
    );
    assert!(
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: "thread-empty-hosts".into(),
            host_ids: Vec::new(),
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        })
        .is_err()
    );

    // Update same target preserves id & created_at_ms, deduplicates host_ids, advances version.
    let s1_updated = db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Thread,
        target_id: "thread-1".into(),
        host_ids: vec![host_a.into(), format!(" {host_a} "), host_b.into()],
        audience_kind: AudienceKind::Peers,
        permission: SharePermission::Write,
        writes_paused: false,
        acl: vec![AclRecipient {
            kind: RecipientKind::Peer,
            id: "peer-xyz".into(),
        }],
    })?;
    assert_eq!(s1_updated.id, s1.id);
    assert_eq!(s1_updated.created_at_ms, s1.created_at_ms);
    assert_eq!(s1_updated.version, 2);
    assert_eq!(s1_updated.host_ids, vec![host_a, host_b]);
    assert_eq!(s1_updated.acl.len(), 1);
    assert_eq!(s1_updated.acl[0].kind, RecipientKind::Peer);

    // Pause writes advances share_set_version.
    let paused = db.set_writes_paused(&s1.id, true)?.unwrap();
    assert!(paused.writes_paused);
    assert_eq!(paused.version, 3);
    assert_eq!(db.share_set_version()?, 3);

    // Activity, routes, request routes, reply outbox, monotonic applied_version.
    db.set_applied_version(42)?;
    db.set_applied_version(10)?;
    assert_eq!(db.applied_version()?, 42);
    db.record_share_read(&s1.id, 1000)?;
    db.record_share_request(&s1.id, "peer-xyz", 2000)?;
    let act = db.get_share_activity(&s1.id)?.unwrap();
    assert_eq!(act.last_read_at_ms, Some(1000));
    assert_eq!(act.last_request_at_ms, Some(2000));
    assert_eq!(act.last_request_peer.as_deref(), Some("peer-xyz"));

    db.upsert_remote_route(&RemoteRoute {
        namespace: "ns-1".into(),
        root_share_id: "rs-1".into(),
        version: 1,
        object_kind: "thread".into(),
        object_id: "thread-2".into(),
        owner_id: "owner-1".into(),
        host_id: "remote-host".into(),
        expires_at_ms: 5000,
    })?;
    assert_eq!(db.list_remote_routes("ns-1")?.len(), 1);
    assert_eq!(db.prune_expired_routes(4999)?, 0);
    assert_eq!(db.prune_expired_routes(5000)?, 1);
    assert!(db.list_remote_routes("ns-1")?.is_empty());

    db.upsert_request_route(&RemoteRequestRoute {
        request_id: "req-1".into(),
        peer_id: "peer-xyz".into(),
        caller_thread_id: "thread-2".into(),
        share_id: s1.id.clone(),
        deadline_ms: 9000,
        state: "pending".into(),
    })?;
    assert_eq!(
        db.get_request_route("req-1")?.unwrap().caller_thread_id,
        "thread-2"
    );
    assert!(db.delete_request_route("req-1")?);
    assert!(db.get_request_route("req-1")?.is_none());

    db.enqueue_reply(&TeamReplyOutboxEntry {
        request_id: "req-out".into(),
        peer_id: "peer-xyz".into(),
        payload_json: r#"{"ok":true}"#.into(),
        attempts: 0,
        next_retry_ms: 100,
        deadline_ms: 9999,
    })?;
    assert_eq!(db.due_replies(100)?.len(), 1);
    assert!(db.mark_reply_attempt("req-out", 500)?);
    assert!(db.due_replies(499)?.is_empty());
    assert_eq!(db.due_replies(500)?[0].attempts, 1);

    // Move-blocking state sees active share + unsent outbox.
    assert_eq!(blocking_move_state(root.path())?.len(), 2);
    assert!(db.ack_reply("req-out")?);

    // Unconditional revoke by share_id removes share, cascades ACL, clears activity, writes tombstone.
    let rev = db.revoke_share(&s1.id)?.unwrap();
    assert_eq!(rev.target_kind, ShareTargetKind::Thread);
    assert_eq!(rev.target_id, "thread-1");
    assert_eq!(rev.revoked_version, 4);
    assert!(db.get_share(&s1.id)?.is_none());
    assert!(db.get_share_activity(&s1.id)?.is_none());
    assert_eq!(
        db.get_revocation(ShareTargetKind::Thread, "thread-1")?
            .unwrap()
            .revoked_version,
        4
    );

    // Re-sharing advances monotonically past revoked_version.
    let s2 = db.upsert_share(UpsertShareInput {
        id: None,
        target_kind: ShareTargetKind::Thread,
        target_id: "thread-2".into(),
        host_ids: vec![host_a.into()],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: Vec::new(),
    })?;
    assert_eq!(s2.version, 5);
    db.upsert_request_route(&RemoteRequestRoute {
        request_id: "req-purge".into(),
        peer_id: "peer-1".into(),
        caller_thread_id: "thread-2".into(),
        share_id: s2.id.clone(),
        deadline_ms: 9999,
        state: "pending".into(),
    })?;
    drop(db);

    // Thread purge revokes thread share and cleans request routes.
    on_thread_purged(root.path(), "thread-2")?;
    {
        let db = TeamSharingDb::open_if_exists(root.path())?.unwrap();
        assert!(db.get_share(&s2.id)?.is_none());
        assert!(db.get_request_route("req-purge")?.is_none());
        assert_eq!(db.share_set_version()?, 6);
    }

    // History clear (keep_host_identity = true) wipes rows while keeping host_id and advancing monotonic version.
    {
        let mut db = TeamSharingDb::open(root.path(), host_a)?;
        let _ = db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Warp,
            target_id: "warp-1".into(),
            host_ids: vec![host_a.into()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        })?;
    }
    on_clear_local_history(root.path(), true)?;
    {
        let mut db = TeamSharingDb::open_if_exists(root.path())?.unwrap();
        assert!(!db.has_any_shares()?);
        assert_eq!(db.host_id()?.as_deref(), Some(host_a));
        assert!(db.share_set_version()? >= 8);
        // Earlier `set_applied_version` simulated hosted state, so history clear arms pending host clear
        // and blocks new hosted shares directly at the DB boundary until acknowledged.
        assert_eq!(db.pending_host_clear()?, Some((host_a.into(), 1)));
        assert!(
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Warp,
                target_id: "warp-blocked".into(),
                host_ids: vec![host_a.into()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Read,
                writes_paused: false,
                acl: Vec::new(),
            })
            .is_err()
        );
        assert!(db.ack_host_clear(1, 1)?);
    }
    assert_eq!(
        fs_err::read(&sibling_internal_db)?,
        b"internal-team-db-sentinel"
    );

    // Snapshot excludes team-sharing.sqlite and team-sharing.toml.
    let cfg_dir = tempfile::tempdir()?;
    let cfg_path = cfg_dir.path().join("config.toml");
    fs_err::write(&cfg_path, "")?;
    TeamSharingConfig::default().save(&cfg_path)?;
    let archive_path = cfg_dir.path().join("snap.tar.zst");
    {
        let store = Store::open(root.path())?;
        let mut noop = |_: &str| {};
        snapshot::write(
            &store.conn,
            root.path(),
            &cfg_path,
            &store.host,
            "0.1.0-test",
            "/tmp",
            Vec::new(),
            "",
            &archive_path,
            &mut noop,
        )?;
    }
    let file = fs_err::File::open(&archive_path)?;
    let mut tar = tar::Archive::new(zstd::Decoder::new(file)?);
    let entries: Vec<String> = tar
        .entries()?
        .map(|e| Ok(e?.path()?.to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    assert!(!entries.iter().any(|p| p.contains(DB_FILE)), "{entries:?}");
    assert!(
        !entries.iter().any(|p| p.contains(CONFIG_FILE)),
        "{entries:?}"
    );

    // Clear move entries writes revocation tombstones when clearing shares.
    {
        let mut db = TeamSharingDb::open(root.path(), host_a)?;
        let _ = db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Warp,
            target_id: "warp-move".into(),
            host_ids: vec![host_a.into()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Read,
            writes_paused: false,
            acl: Vec::new(),
        })?;
    }
    assert!(!clear_blocking_move_state(root.path())?.is_empty());
    assert!(blocking_move_state(root.path())?.is_empty());
    assert!(
        TeamSharingDb::open_if_exists(root.path())?
            .unwrap()
            .get_revocation(ShareTargetKind::Warp, "warp-move")?
            .is_some(),
        "clear_move_entries must record revocation tombstones"
    );

    // Corrupt sidecar never prevents daemon State::new startup (best-effort warn)
    // and must not trip the `sandboxed-checkouts.json` fail-closed latch.
    let corrupt_dir = tempfile::tempdir()?;
    fs_err::write(db_path(corrupt_dir.path()), b"not-a-valid-sqlite-database")?;
    {
        let _restarted = crate::session_tests::core_at(corrupt_dir.path())?;
        let git_bin = "git";
        assert!(
            river_pilot_harness::environment::grouped_blocking(git_bin).is_ok(),
            "corrupt team-sharing.sqlite must not trip the sandboxed-checkouts.json latch"
        );
    }

    // Host-identity replacement wipes stale sidecar (both direct and via State::new startup).
    assert!(!reconcile_host_identity(root.path(), host_a)?);
    assert!(db_path(root.path()).exists());
    assert!(reconcile_host_identity(root.path(), host_b)?);
    assert!(!db_path(root.path()).exists());

    // State::new automatically clears a sidecar belonging to a replaced host id.
    let _ = TeamSharingDb::open(root.path(), "old-replaced-host")?;
    assert!(db_path(root.path()).exists());
    {
        let _restarted = crate::session_tests::core_at(root.path())?;
    }
    assert!(
        !db_path(root.path()).exists(),
        "State::new must wipe stale team-sharing.sqlite on host-identity mismatch"
    );

    // Full reset (keep_host_identity = false) removes sidecar completely.
    let _ = TeamSharingDb::open(root.path(), host_b)?;
    assert!(db_path(root.path()).exists());
    on_clear_local_history(root.path(), false)?;
    assert!(!db_path(root.path()).exists());
    assert_eq!(
        fs_err::read(&sibling_internal_db)?,
        b"internal-team-db-sentinel"
    );
    Ok(())
}

/// Test-only extension module that grants a specific caller thread a restricted
/// `readable_threads` scope containing both a normal thread and a `local_only`
/// thread (simulating a shared warp containing a `local_only` member).
type RestrictedScope = Mutex<Option<(String, HashSet<String>)>>;
static RESTRICTED_SCOPE: OnceLock<RestrictedScope> = OnceLock::new();

struct RestrictedScopeTestModule;
impl ExtensionModule for RestrictedScopeTestModule {
    fn id(&self) -> &'static str {
        "test-local-only-restricted-brief-scope"
    }

    fn readable_threads(&self, _store: &Store, caller: &str) -> Result<Option<HashSet<String>>> {
        let guard = RESTRICTED_SCOPE.get_or_init(|| Mutex::new(None)).lock();
        Ok(guard
            .as_ref()
            .filter(|(c, _)| c == caller)
            .map(|(_, set)| set.clone()))
    }
}

struct StubPeerSession {
    capabilities: Vec<String>,
}
impl Session for StubPeerSession {
    fn request(
        &self,
        _request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn connected(&self) -> bool {
        true
    }
    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": self.capabilities}})
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn local_only_revert_fail_on_search_peer_sync_briefs_and_sharing() -> Result<()> {
    static REG: OnceLock<()> = OnceLock::new();
    REG.get_or_init(|| {
        register(Arc::new(RestrictedScopeTestModule)).expect("register restricted test module");
    });

    let (root, core) = crate::session_tests::core()?;
    let host = core.state.host.clone();

    let visible_id = Uuid::new_v4().to_string();
    let local_id = Uuid::new_v4().to_string();
    let caller_id = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        assert_eq!(user_version(&store)?, 2);
        store.create(&visible_id, "Visible Thread", workspace(root.path()))?;
        store.create(&local_id, "Local Secret Thread", workspace(root.path()))?;
        store.create(&caller_id, "Scoped Reader", workspace(root.path()))?;
        for (tid, item_id, text) in [
            (&visible_id, "v-item", "quantum_marker public work"),
            (&local_id, "l-item", "quantum_marker local secret"),
        ] {
            store.event(&json!({
                "threadId": tid,
                "kind": "item",
                "item": {"id": item_id, "threadId": tid, "kind": "assistant", "state": "complete", "text": text}
            }))?;
        }
        while !store.index_search_batch(100)? {}
    }

    // Create a team share AND a queued ExternalTeam request on local_id BEFORE setting local_only
    // to prove Action::SetFlag immediately revokes the share AND cancels pending external requests.
    let pre_share = {
        let mut db = TeamSharingDb::open(root.path(), &host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: local_id.clone(),
            host_ids: vec![host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    {
        let mut store = core.state.store.lock();
        let _ = store.enqueue_request(
            &local_id,
            "Queued external ask before local_only".into(),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: pre_share.id.clone(),
                request_id: "ext-pre-flag".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        assert_eq!(user_version(&store)?, 10);
    }

    // Enable core OSS `local_only` flag via Action::SetFlag without any extension module owning it.
    handle_in_with_policy(
        &core,
        Actor::User,
        Request::Act {
            action: Action::SetFlag {
                id: local_id.clone(),
                flag: LOCAL_ONLY_FLAG.into(),
                enabled: true,
            },
        },
        None,
        CallPolicy::default(),
    )
    .await?;

    // Enabling `local_only` immediately revoked the existing team share, canceled queued
    // ExternalTeam requests, AND keeps `user_version` at 6 while any `local_only` thread
    // persists so a pre-Team (`2..=5`) binary cannot open the DB and leak `local_only` briefs.
    assert!(
        TeamSharingDb::open_if_exists(root.path())?
            .unwrap()
            .get_share(&pre_share.id)?
            .is_none()
    );
    {
        let mut store = core.state.store.lock();
        assert!(store.requests(&local_id, RequestState::Queued)?.is_empty());
        assert_eq!(user_version(&store)?, 6);
        // Defense in depth: enqueue_request refuses ExternalTeam on local_only threads.
        assert!(
            store
                .enqueue_request(
                    &local_id,
                    "Blocked ask".into(),
                    Vec::new(),
                    Vec::new(),
                    Caller::ExternalTeam {
                        peer_id: "peer-1".into(),
                        share_id: pre_share.id.clone(),
                        request_id: "ext-blocked".into(),
                        email: None,
                        company_domain: None,
                        verified_org: true,
                    },
                    None,
                )
                .is_err()
        );
    }
    // `local_only` is recognized in pure OSS, NOT advertised as peer-replicable.
    crate::modules::require_recognized_flags(&BTreeSet::from([LOCAL_ONLY_FLAG.to_owned()]))?;
    assert!(!crate::modules::supported_thread_flags().contains(LOCAL_ONLY_FLAG));

    // Create briefs on both threads.
    let (visible_brief_id, local_brief_id) = {
        let mut store = core.state.store.lock();
        let vb = store.create_brief(
            &visible_id,
            json!({"title": "Visible Brief", "summary": "Public summary", "text": "Public body"}),
        )?;
        let lb = store.create_brief(
            &local_id,
            json!({"title": "Local Brief", "summary": "Secret summary", "text": "Secret body"}),
        )?;
        (
            vb["id"].as_str().unwrap().to_owned(),
            lb["id"].as_str().unwrap().to_owned(),
        )
    };

    // Forking a `local_only` thread inherits `local_only`.
    let forked = core.state.store.lock().fork(&local_id, None)?;
    assert!(is_local_only(&forked));

    // --- 1. REVERT-FAIL: Search ---
    {
        let archive = core.state.archive.lock();
        let req = search::Request {
            query: "quantum_marker".into(),
            context: 8,
            sort: search::Sort::Relevance,
            owned: true,
            limit: None,
            tool_output: None,
        };
        let local_user_hits = search::run(&archive, &req)?;
        let local_ids: Vec<&str> = local_user_hits["groups"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|g| g["threadId"].as_str())
            .collect();
        assert!(local_ids.contains(&visible_id.as_str()));
        assert!(local_ids.contains(&local_id.as_str()));

        let external_hits = search::run_excluding_local_only(&archive, &req)?;
        let ext_ids: Vec<&str> = external_hits["groups"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|g| g["threadId"].as_str())
            .collect();
        assert_eq!(ext_ids, vec![visible_id.as_str()]);
    }

    // Even a peer claiming `thread_flag:local_only` in CallPolicy MUST NOT see `local_only`!
    let claiming_peer_policy = CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: BTreeSet::from([LOCAL_ONLY_FLAG.to_owned(), "private".to_owned()]),
    };
    let peer = Actor::Peer("claiming-peer".into());

    let peer_search = handle_in_with_policy(
        &core,
        peer.clone(),
        Request::Backend {
            method: "search_threads".into(),
            params: json!({"query": "quantum_marker", "owned": true}),
        },
        None,
        claiming_peer_policy.clone(),
    )
    .await?;
    let peer_search_ids: Vec<&str> = peer_search["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|g| g["threadId"].as_str())
        .collect();
    assert_eq!(peer_search_ids, vec![visible_id.as_str()]);

    // Local user calling search_threads via session still sees local_only threads.
    let user_search = handle_in_with_policy(
        &core,
        Actor::User,
        Request::Backend {
            method: "search_threads".into(),
            params: json!({"query": "quantum_marker", "owned": true}),
        },
        None,
        CallPolicy::default(),
    )
    .await?;
    let user_ids: Vec<&str> = user_search["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|g| g["threadId"].as_str())
        .collect();
    assert!(user_ids.contains(&visible_id.as_str()));
    assert!(user_ids.contains(&local_id.as_str()));

    // --- 2. REVERT-FAIL: Peer replication / sync / PeerFlagFilter / handoff ---
    crate::projector::backfill(&core)?;
    core.state.directory_compared.send_replace(true);
    let snap = handle_in_with_policy(
        &core,
        peer.clone(),
        Request::Snapshot,
        None,
        claiming_peer_policy.clone(),
    )
    .await?;
    let snap_ids: Vec<&str> = snap["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(snap_ids.contains(&visible_id.as_str()));
    assert!(!snap_ids.contains(&local_id.as_str()));
    assert!(!snap_ids.contains(&forked.id.as_str()));

    let dir_pull = handle_in_with_policy(
        &core,
        peer.clone(),
        Request::Pull {
            call: "directory".into(),
            args: json!({}),
            bulk: true,
        },
        None,
        claiming_peer_policy.clone(),
    )
    .await?;
    let dir_text = dir_pull.to_string();
    assert!(dir_text.contains(&visible_id));
    assert!(!dir_text.contains(&local_id));

    // PeerFlagFilter drops local_only thread events & emits threadDeleted even if peer claims local_only.
    let mut flag_filter = PeerFlagFilter::new(host.clone());
    let local_thread = core.state.store.lock().thread(&local_id)?;
    let update_line: Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: "river-pilot-event".into(),
        payload: json!({"kind": "thread", "threadId": local_id, "thread": local_thread}),
        from: None,
    })?
    .into();
    let filtered = flag_filter
        .filter(
            update_line,
            true,
            &claiming_peer_policy.peer_supported_flags,
        )
        .expect("transition must emit threadDeleted purge");
    assert!(filtered.contains(r#""kind":"threadDeleted""#), "{filtered}");
    assert!(!link::peer_allows_flags(
        &claiming_peer_policy.peer_supported_flags,
        &BTreeSet::from([LOCAL_ONLY_FLAG.to_owned()])
    ));

    // Handoff refuses local_only even if the remote peer advertises thread_flag:local_only.
    let claiming_peer_obj = Peer::new(
        "remote-host".into(),
        "remote".into(),
        Arc::new(StubPeerSession {
            capabilities: vec![
                link::THREAD_FLAGS.into(),
                link::thread_flag_capability(LOCAL_ONLY_FLAG),
            ],
        }),
    );
    assert!(
        require_peer_supports_flags(
            &claiming_peer_obj,
            &BTreeSet::from([LOCAL_ONLY_FLAG.to_owned()])
        )
        .is_err()
    );

    // --- 3. REVERT-FAIL: Brief listing & reading (peer + restricted agent briefs::read_for) ---
    let peer_plans = handle_in_with_policy(
        &core,
        peer.clone(),
        Request::Workflow {
            thread_id: String::new(),
            operation: "plans".into(),
            input: Some(json!({"local": true, "summaries": true})),
        },
        None,
        claiming_peer_policy.clone(),
    )
    .await?;
    let plan_ids: Vec<&str> = peer_plans["plans"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(plan_ids.contains(&visible_brief_id.as_str()));
    assert!(!plan_ids.contains(&local_brief_id.as_str()));

    assert!(
        handle_in_with_policy(
            &core,
            peer.clone(),
            Request::Workflow {
                thread_id: String::new(),
                operation: "plan".into(),
                input: Some(json!({"local": true, "id": local_brief_id})),
            },
            None,
            claiming_peer_policy.clone(),
        )
        .await
        .is_err()
    );

    // Restricted agent via briefs::read_for whose warp scope includes BOTH threads:
    // local_only brief MUST still be hidden from listing AND refused on direct read.
    struct ScopeReset;
    impl Drop for ScopeReset {
        fn drop(&mut self) {
            *RESTRICTED_SCOPE.get_or_init(|| Mutex::new(None)).lock() = None;
        }
    }
    {
        *RESTRICTED_SCOPE.get_or_init(|| Mutex::new(None)).lock() = Some((
            caller_id.clone(),
            HashSet::from([visible_id.clone(), local_id.clone()]),
        ));
        let _guard = ScopeReset;
        let listed = briefs::read_for(&core, Some(&caller_id), json!({})).await?;
        let listed_ids: Vec<&str> = listed["briefs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["id"].as_str())
            .collect();
        assert_eq!(listed_ids, vec![visible_brief_id.as_str()]);
        assert!(
            briefs::read_for(&core, Some(&caller_id), json!({"id": visible_brief_id}))
                .await
                .is_ok()
        );
        assert!(
            briefs::read_for(&core, Some(&caller_id), json!({"id": local_brief_id}))
                .await
                .is_err()
        );
    }

    // --- 4. REVERT-FAIL: Sharing preflight (artifact shares + team sharing + warp filtering) ---
    let visible_thread = core.state.store.lock().thread(&visible_id)?;
    let local_thread = core.state.store.lock().thread(&local_id)?;
    assert!(!is_thread_blocked_for_sharing(&visible_thread));
    assert!(is_thread_blocked_for_sharing(&local_thread));
    assert!(is_flags_blocked_for_sharing(&BTreeSet::from([
        LOCAL_ONLY_FLAG.to_owned()
    ])));
    assert!(preflight_share_thread(&visible_thread).is_ok());
    assert!(preflight_share_thread(&local_thread).is_err());

    let warp_members: Vec<Thread> =
        filter_shareable_warp_threads(vec![visible_thread.clone(), local_thread.clone()]);
    assert_eq!(warp_members.len(), 1);
    assert_eq!(warp_members[0].id, visible_id);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn external_team_caller_user_version_6_fence_and_rollback_proof() -> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::external_team_caller_user_version_6_fence_and_rollback_proof",
        "RIVER_PILOT_TEST_UV6_FENCE_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    // Pre-Team schema & Caller deserializer (accepts only user_version 2..=5 and User|Thread|Team).
    #[derive(Debug, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    #[allow(dead_code)]
    enum PreTeamCaller {
        User,
        Thread { thread: String },
        Team { conversation: String },
    }
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct PreTeamWorkRequest {
        id: String,
        caller: PreTeamCaller,
    }
    let pre_team_open = |root: &std::path::Path| -> Result<Vec<PreTeamWorkRequest>> {
        let conn = rusqlite::Connection::open(root.join("threads.sqlite"))?;
        let ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        anyhow::ensure!(
            (2..=5).contains(&ver),
            "Unsupported thread database version {ver}; pre-Team binary refuses to open"
        );
        let mut stmt = conn.prepare("SELECT body FROM requests")?;
        let rows: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|raw| Ok(serde_json::from_str::<PreTeamWorkRequest>(&raw)?))
            .collect()
    };

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    assert_eq!(user_version(&store)?, 2);
    assert!(pre_team_open(root.path()).is_ok());

    let tid = Uuid::new_v4().to_string();
    store.create(&tid, "Shared Thread", workspace(root.path()))?;
    let ext_caller = Caller::ExternalTeam {
        peer_id: "peer-1".into(),
        share_id: "share-1".into(),
        request_id: "ext-req-1".into(),
        email: None,
        company_domain: None,
        verified_org: true,
    };

    // Failure injection: if user_version=6 sync fails, enqueue rolls back atomically.
    crate::store::fail_next_flag_schema_sync(true);
    let failed_enqueue = store.enqueue_request(
        &tid,
        "Prompt".into(),
        Vec::new(),
        Vec::new(),
        ext_caller.clone(),
        None,
    );
    assert!(failed_enqueue.is_err());
    assert_eq!(user_version(&store)?, 2);
    assert!(store.requests(&tid, RequestState::Queued)?.is_empty());

    // Enqueue hosted ExternalTeam request -> bumps user_version to 10 atomically with camelCase fields
    // (blocking rollback to pre-Team 2..=5 and pre-hosted-caller 2..=9 binaries until delivered).
    let (msg1, _) = store.enqueue_request(
        &tid,
        "External ask 1".into(),
        Vec::new(),
        Vec::new(),
        ext_caller.clone(),
        None,
    )?;
    assert_eq!(user_version(&store)?, 10);
    let raw_req: String =
        store
            .conn
            .query_row("SELECT body FROM requests WHERE id=?1", [&msg1.id], |r| {
                r.get(0)
            })?;
    let raw_val: Value = serde_json::from_str(&raw_req)?;
    assert_eq!(raw_val["caller"]["kind"], "external_team");
    assert_eq!(raw_val["caller"]["peerId"], "peer-1");
    assert_eq!(raw_val["caller"]["shareId"], "share-1");
    assert_eq!(raw_val["caller"]["requestId"], "ext-req-1");
    // Pre-Team binary MUST refuse to open while ExternalTeam request exists.
    assert!(pre_team_open(root.path()).is_err());

    // EXPLAIN QUERY PLAN verifies partial index requests_external_team is used.
    let plan: Vec<String> = store
        .conn
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT EXISTS(
                 SELECT 1 FROM requests
                 WHERE json_extract(body,'$.caller.kind')='external_team'
             )",
        )?
        .query_map([], |r| r.get(3))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(
        plan.iter().any(|d| d.contains("requests_external_team")),
        "fence query must use requests_external_team partial index: {plan:?}"
    );

    // Move request to active and reopen Store -> accepts v6, preserves ExternalTeam on resume,
    // and treats caller as non-human.
    store.claim_queued(&tid, Some(&msg1.id))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": tid,
        "item": {"type": "message", "id": msg1.id, "role": "user", "content": [{"type": "input_text", "text": msg1.prompt}]}
    }))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}))?;
    assert_eq!(store.current_caller(&tid)?, Some(ext_caller.clone()));
    assert!(!store.human_recipient(&tid)?);
    assert!(!store.human_attention(&tid, Status::Idle)?);

    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(user_version(&store)?, 10);
    assert_eq!(store.current_caller(&tid)?, Some(ext_caller.clone()));
    // Resume preserves Caller::ExternalTeam (never falls back to Caller::User).
    let (resumed_msg, _) = store.enqueue_resume(&tid, Uuid::new_v4().to_string())?;
    let queued = store.requests(&tid, RequestState::Queued)?;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, resumed_msg.id);
    assert_eq!(queued[0].caller, ext_caller);

    // Activate an artifact_shares row (fence = 5) alongside hosted ExternalTeam (fence = 10).
    store.conn.execute(
        "INSERT INTO artifact_shares(
            id, host, thread_id, provider, source_key, target_kind, target_ref,
            title, audience_kind, state, updated_at
        ) VALUES(?1,?2,?3,'gist','sk1','plan','p1','T','org','active','2026-01-01T00:00:00Z')",
        params!["share-art-1", &store.host, &tid],
    )?;
    store.sync_flag_schema_version()?;
    assert_eq!(
        user_version(&store)?,
        10,
        "ExternalTeam fence 10 must dominate artifact_shares fence 5"
    );

    // Settle the active + resume ExternalTeam requests by finishing the turn.
    let mut t = store.thread(&tid)?;
    t.queue_paused = false;
    store.save_thread(&t)?;
    store.claim_queued(&tid, Some(&resumed_msg.id))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": tid,
        "item": {"type": "message", "id": resumed_msg.id, "role": "user", "content": [{"type": "input_text", "text": resumed_msg.prompt}]}
    }))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}))?;
    store.event(&json!({
        "kind": "item",
        "threadId": tid,
        "item": {"id": "ext-reply", "threadId": tid, "kind": "assistant", "state": "complete", "text": "Done for teammate"}
    }))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "idle"}))?;

    // Settled hosted reply remains fenced at 10 while `externalReplyDelivered = false`, then drops
    // to artifact_shares fence 5 (never clobbering to 2) once delivered!
    assert_eq!(user_version(&store)?, 10);
    for u in store.undelivered_external_replies()? {
        store.mark_external_reply_delivered(&u.local_request_id)?;
    }
    assert_eq!(
        user_version(&store)?,
        5,
        "delivering ExternalTeam reply must return to artifact_shares fence 5, never clobber to 2"
    );
    assert_eq!(store.current_caller(&tid)?, Some(ext_caller.clone()));
    assert!(!store.human_recipient(&tid)?);
    assert!(!store.human_attention(&tid, Status::Idle)?);
    let status_info = store.request_status(&tid, &msg1.id)?;
    assert_eq!(status_info["state"], "completed");
    assert_eq!(status_info["outcome"], "replied");
    assert!(pre_team_open(root.path()).is_ok());

    // Remove the artifact share -> user_version returns cleanly to 2.
    store
        .conn
        .execute("DELETE FROM artifact_shares WHERE id='share-art-1'", [])?;
    store.sync_flag_schema_version()?;
    assert_eq!(user_version(&store)?, 2);

    // P1-1 regression proof: Outage (complete_outage) and Disconnected settlement drop
    // user_version 6 -> 2, yet subsequent enqueue_resume MUST preserve Caller::ExternalTeam
    // (NEVER fall back to Caller::User) and re-fence at v6! Stop (Status::Killed) also
    // drops user_version 6 -> 2 while keeping outcome="stopped" and ExternalTeam provenance.
    for (label, end_event, can_resume) in [
        (
            "outage",
            json!({
                "kind": "status",
                "threadId": tid,
                "status": "failed",
                "failedOn": {"kind": "gateway", "baseUrl": "https://example.test", "since": "2026-01-01T00:00:00Z", "attempts": 3}
            }),
            true,
        ),
        (
            "disconnected",
            json!({"kind": "status", "threadId": tid, "status": "disconnected"}),
            true,
        ),
        (
            "stop",
            json!({"kind": "status", "threadId": tid, "status": "killed"}),
            false,
        ),
    ] {
        let (msg, _) = store.enqueue_request(
            &tid,
            format!("Ask before {label}"),
            Vec::new(),
            Vec::new(),
            ext_caller.clone(),
            None,
        )?;
        assert_eq!(user_version(&store)?, 10);
        store.claim_queued(&tid, Some(&msg.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        store.event(&end_event)?;
        assert_eq!(store.current_caller(&tid)?, Some(ext_caller.clone()));
        if can_resume {
            // While interrupted & resumable, `user_version` MUST STAY 9 so older binaries
            // cannot open and auto-resume the rewritten row as `Caller::Thread { thread: "" }`!
            assert_eq!(
                user_version(&store)?,
                10,
                "{label} resumable interruption must stay fenced at user_version=10"
            );
            assert!(pre_team_open(root.path()).is_err());
            let (resumed, _) = store.enqueue_resume(&tid, Uuid::new_v4().to_string())?;
            let q = store.requests(&tid, RequestState::Queued)?;
            assert_eq!(q.len(), 1);
            assert_eq!(q[0].id, resumed.id);
            assert_eq!(
                q[0].caller, ext_caller,
                "resume after {label} must preserve Caller::ExternalTeam, never elevate to User"
            );
            assert_eq!(user_version(&store)?, 10);
            store.delete_queued(&tid, &resumed.id)?;
            // Thread is still disconnected -> remains fenced until canceled or completed.
            assert_eq!(user_version(&store)?, 10);
            store.cancel_external_team_requests_for_thread(&tid)?;
            assert_eq!(user_version(&store)?, 2);
            assert!(pre_team_open(root.path()).is_ok());
        } else {
            // Non-resumable settlement (`killed` / stopped) holds fence 9 until its failure notice delivers.
            assert_eq!(user_version(&store)?, 10);
            for u in store.undelivered_external_replies()? {
                store.mark_external_reply_delivered(&u.local_request_id)?;
            }
            assert_eq!(
                user_version(&store)?,
                2,
                "{label} non-resumable settlement must drop fence once delivered"
            );
            assert!(pre_team_open(root.path()).is_ok());
            assert_eq!(store.request_status(&tid, &msg.id)?["outcome"], "stopped");
        }
    }

    assert_eq!(user_version(&store)?, 2);
    // Cancel active external request while thread is STILL `running`:
    // fence MUST stay 6 while running so crash + rollback cannot resume it,
    // and drop to 2 once the turn finishes (`killed` / `idle`).
    let (msg_canceled, _) = store.enqueue_request(
        &tid,
        "Active before revoke".into(),
        Vec::new(),
        Vec::new(),
        Caller::ExternalTeam {
            peer_id: "peer-1".into(),
            share_id: "share-revoked".into(),
            request_id: "ext-canceled".into(),
            email: None,
            company_domain: None,
            verified_org: true,
        },
        None,
    )?;
    store.claim_queued(&tid, Some(&msg_canceled.id))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": tid,
        "item": {"type": "message", "id": msg_canceled.id, "role": "user", "content": [{"type": "input_text", "text": msg_canceled.prompt}]}
    }))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}))?;
    assert_eq!(
        store.cancel_external_team_requests_for_share("share-revoked")?,
        1
    );
    // Still `running` -> stays fenced at 9 until the turn stops!
    assert_eq!(user_version(&store)?, 10);
    assert!(pre_team_open(root.path()).is_err());
    store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
    assert_eq!(user_version(&store)?, 10);
    let resume_err = store
        .enqueue_resume(&tid, Uuid::new_v4().to_string())
        .expect_err("canceled external request must refuse resume");
    assert!(
        resume_err.to_string().contains("canceled"),
        "{resume_err:#}"
    );
    store.event(&json!({"kind": "status", "threadId": tid, "status": "idle"}))?;
    assert_eq!(user_version(&store)?, 2);

    // Regression (P1): outage/disconnect -> revoke -> recovery MUST refuse resume!
    // Even after disconnect settlement rewrote `caller` to `thread` and moved
    // identity into `externalTeamCaller`, `revoke_share_and_cancel_requests`
    // MUST invalidate the settled row so `enqueue_resume` cannot restart it.
    let outage_share = {
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    let (msg_outage, _) = store.enqueue_request(
        &tid,
        "Running before outage then revoke".into(),
        Vec::new(),
        Vec::new(),
        Caller::ExternalTeam {
            peer_id: "peer-1".into(),
            share_id: outage_share.id.clone(),
            request_id: "ext-outage-revoke".into(),
            email: None,
            company_domain: None,
            verified_org: true,
        },
        None,
    )?;
    store.claim_queued(&tid, Some(&msg_outage.id))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": tid,
        "item": {"type": "message", "id": msg_outage.id, "role": "user", "content": [{"type": "input_text", "text": msg_outage.prompt}]}
    }))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}))?;
    // Outage/disconnect settles the row (rewriting caller -> thread + preserving externalTeamCaller)
    // AND keeps `user_version == 9` while resumable so older recovery cannot hijack it.
    store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
    assert_eq!(user_version(&store)?, 10);
    assert!(pre_team_open(root.path()).is_err());
    assert!(
        store.has_external_team_requests(&tid)?,
        "handoff must refuse a thread with an interrupted resumable external request"
    );
    // Now revoke the share while the thread sits disconnected!
    assert!(
        crate::team_sharing::revoke_share_and_cancel_requests(
            root.path(),
            &mut store,
            &outage_share.id,
        )?
        .is_some()
    );
    // Revocation marks outcome='canceled' AND sets stoppedByUser=true / clears failedOn,
    // making the thread non-resumable on BOTH current and pre-Team binaries and dropping fence to 2!
    assert_eq!(user_version(&store)?, 2);
    assert!(pre_team_open(root.path()).is_ok());
    let t_after_revoke = store.thread(&tid)?;
    assert_eq!(t_after_revoke.status, Status::Idle);
    assert!(t_after_revoke.stopped_by_user);
    assert!(t_after_revoke.failed_on.is_none());
    // Recovery attempts `enqueue_resume` -> MUST fail closed (refused even on pre-Team binaries because thread is Idle)!
    let outage_resume_err = store
        .enqueue_resume(&tid, Uuid::new_v4().to_string())
        .expect_err("revoked outage-settled external request must NOT resume on recovery");
    assert!(
        outage_resume_err.to_string().contains("not interrupted")
            || outage_resume_err.to_string().contains("canceled"),
        "{outage_resume_err:#}"
    );
    assert_eq!(user_version(&store)?, 2);

    // Interrupted external requests must be detected by `migrate::team_state`,
    // invalidated by `migrate::forget_team`, and stay non-resumable after a
    // full host move (`snapshot::write` -> `snapshot::restore`).
    let move_share = {
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    let (msg_move_int, _) = store.enqueue_request(
        &tid,
        "Running before outage then host move".into(),
        Vec::new(),
        Vec::new(),
        Caller::ExternalTeam {
            peer_id: "peer-1".into(),
            share_id: move_share.id.clone(),
            request_id: "ext-move-interrupted".into(),
            email: None,
            company_domain: None,
            verified_org: true,
        },
        None,
    )?;
    store.claim_queued(&tid, Some(&msg_move_int.id))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": tid,
        "item": {"type": "message", "id": msg_move_int.id, "role": "user", "content": [{"type": "input_text", "text": msg_move_int.prompt}]}
    }))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
    assert_eq!(user_version(&store)?, 10);
    assert!(
        crate::migrate::team_state(root.path())?
            .iter()
            .any(|s| s.contains("external team request")),
        "interrupted external request must block host move until forgotten"
    );
    let forgotten = crate::migrate::forget_team(root.path())?;
    assert!(
        forgotten
            .iter()
            .any(|s| s.contains("external team request")),
        "forget_team must invalidate interrupted external requests: {forgotten:?}"
    );
    assert_eq!(user_version(&store)?, 2);
    // Simulate moving the store to a new host via snapshot write + restore + reopen.
    let moved_root = tempfile::tempdir()?;
    let cfg_path = moved_root.path().join("config.toml");
    fs_err::write(&cfg_path, "")?;
    let snap_path = moved_root.path().join("move.tar.zst");
    let mut noop = |_: &str| {};
    snapshot::write(
        &store.conn,
        root.path(),
        &cfg_path,
        &store.host,
        "0.1.0-test",
        "/tmp",
        Vec::new(),
        "",
        &snap_path,
        &mut noop,
    )?;
    let restored_root = moved_root.path().join("restored");
    let restored_cfg = moved_root.path().join("restored-config.toml");
    fs_err::create_dir_all(&restored_root)?;
    snapshot::restore(&snap_path, &restored_root, &restored_cfg, true, "/tmp")?;
    let mut moved_store = Store::open(&restored_root)?;
    let moved_t = moved_store.thread(&tid)?;
    assert_eq!(moved_t.status, Status::Idle);
    assert!(moved_t.stopped_by_user);
    assert!(moved_t.failed_on.is_none());
    let moved_resume_err = moved_store
        .enqueue_resume(&tid, Uuid::new_v4().to_string())
        .expect_err("forgotten/revoked external work must NOT resume after a host move");
    assert!(
        moved_resume_err.to_string().contains("not interrupted")
            || moved_resume_err.to_string().contains("canceled"),
        "{moved_resume_err:#}"
    );

    // Same regression for `local_only` flag applied while disconnected:
    // clearing `local_only` afterward drops user_version back from 6 to 2.
    let (msg_flag_outage, _) = store.enqueue_request(
        &tid,
        "Running before outage then local_only".into(),
        Vec::new(),
        Vec::new(),
        Caller::ExternalTeam {
            peer_id: "peer-1".into(),
            share_id: "share-flag-outage".into(),
            request_id: "ext-flag-outage".into(),
            email: None,
            company_domain: None,
            verified_org: true,
        },
        None,
    )?;
    store.claim_queued(&tid, Some(&msg_flag_outage.id))?;
    store.event(&json!({
        "kind": "modelItem",
        "threadId": tid,
        "item": {"type": "message", "id": msg_flag_outage.id, "role": "user", "content": [{"type": "input_text", "text": msg_flag_outage.prompt}]}
    }))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}))?;
    store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
    assert!(store.cancel_external_team_requests_for_thread(&tid)? >= 1);
    store.set_flag(&tid, LOCAL_ONLY_FLAG, true)?;
    assert_eq!(user_version(&store)?, 6);
    assert!(
        store
            .enqueue_resume(&tid, Uuid::new_v4().to_string())
            .is_err(),
        "outage-settled request invalidated by local_only must NOT resume"
    );
    store.set_flag(&tid, LOCAL_ONLY_FLAG, false)?;
    assert_eq!(user_version(&store)?, 2);

    // Move blocking & forget_team detect and clear unsettled ExternalTeam rows in threads.sqlite.
    let (msg_move, _) = store.enqueue_request(
        &tid,
        "Ask before move".into(),
        Vec::new(),
        Vec::new(),
        ext_caller.clone(),
        None,
    )?;
    assert_eq!(user_version(&store)?, 10);
    assert!(
        crate::migrate::team_state(root.path())?
            .iter()
            .any(|s| s.contains("external team request"))
    );
    drop(store);
    let cleared = crate::migrate::forget_team(root.path())?;
    assert!(cleared.iter().any(|s| s.contains("external team request")));
    let mut store = Store::open(root.path())?;
    assert_eq!(user_version(&store)?, 2);
    let _ = msg_move;

    // revoke_share_and_cancel_requests revokes sidecar share AND cancels bound requests.
    let bound_share = {
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    let _ = store.enqueue_request(
        &tid,
        "Bound to share".into(),
        Vec::new(),
        Vec::new(),
        Caller::ExternalTeam {
            peer_id: "peer-1".into(),
            share_id: bound_share.id.clone(),
            request_id: "ext-bound".into(),
            email: None,
            company_domain: None,
            verified_org: true,
        },
        None,
    )?;
    assert_eq!(user_version(&store)?, 10);
    assert!(
        crate::team_sharing::revoke_share_and_cancel_requests(
            root.path(),
            &mut store,
            &bound_share.id
        )?
        .is_some()
    );
    assert_eq!(user_version(&store)?, 2);

    // Explicit settle helper & queued cancellation drop user_version from 9 -> 2.
    let (msg_a, _) = store.enqueue_request(
        &tid,
        "Queued A".into(),
        Vec::new(),
        Vec::new(),
        ext_caller.clone(),
        None,
    )?;
    let (msg_b, _) = store.enqueue_request(
        &tid,
        "Queued B".into(),
        Vec::new(),
        Vec::new(),
        ext_caller.clone(),
        None,
    )?;
    assert_eq!(user_version(&store)?, 10);
    assert!(store.settle_external_team_request(&tid, &msg_a.id)?);
    assert_eq!(
        user_version(&store)?,
        10,
        "second ExternalTeam row still active -> stays at v10"
    );
    store.delete_queued(&tid, &msg_b.id)?;
    assert_eq!(user_version(&store)?, 2);

    // Thread retirement schedules retirement notice (holding v9) and drops to 2 once delivered.
    let _ = store.enqueue_request(
        &tid,
        "Queued before retire".into(),
        Vec::new(),
        Vec::new(),
        ext_caller.clone(),
        None,
    )?;
    assert_eq!(user_version(&store)?, 10);
    let mut t = store.thread(&tid)?;
    t.placement = Placement::Retired;
    store.save_thread(&t)?;
    store.settle_retired_requests(&tid)?;
    assert_eq!(user_version(&store)?, 10);
    for u in store.undelivered_external_replies()? {
        store.mark_external_reply_delivered(&u.local_request_id)?;
    }
    assert_eq!(user_version(&store)?, 2);

    // Restore thread and add a normal Caller::User request; pre-Team deserializer opens cleanly
    // and deserializes ALL rows (including settled ExternalTeam rows rewritten to Thread)!
    let mut t = store.thread(&tid)?;
    t.placement = Placement::Active;
    store.save_thread(&t)?;
    let _ = store.enqueue_request(
        &tid,
        "Normal user msg".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    drop(store);
    let parsed = pre_team_open(root.path())?;
    assert!(parsed.len() >= 2);
    assert!(
        parsed
            .iter()
            .any(|r| matches!(r.caller, PreTeamCaller::User))
    );

    // Verify the exact production fence SQL constants use partial indexes
    // (`threads_flagged` and `requests_external_team_resumable`) instead of full scans.
    {
        let conn = rusqlite::Connection::open(root.path().join("threads.sqlite"))?;
        let plan_flagged: Vec<String> = conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                crate::team_sharing::LOCAL_ONLY_THREAD_FENCE_SQL
            ))?
            .query_map([LOCAL_ONLY_FLAG], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            plan_flagged.iter().any(|p| p.contains("threads_flagged")),
            "production LOCAL_ONLY_THREAD_FENCE_SQL must use threads_flagged partial index: {plan_flagged:?}"
        );
        let plan_resumable: Vec<String> = conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                crate::team_sharing::RESUMABLE_EXTERNAL_TEAM_FENCE_SQL
            ))?
            .query_map([], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            plan_resumable
                .iter()
                .any(|p| p.contains("requests_external_team_resumable")),
            "production RESUMABLE_EXTERNAL_TEAM_FENCE_SQL must use requests_external_team_resumable partial index: {plan_resumable:?}"
        );
        // Ordinary request history with zero undelivered external replies must still hit
        // the `requests_external_team_undelivered` partial index (never scanning `requests`).
        let mut st = Store::open(root.path())?;
        let (ord_msg, _) = st.enqueue_request(
            &tid,
            "ordinary user ask".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        st.delete_queued(&tid, &ord_msg.id)?;
        let plan_undeliv: Vec<String> = st
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                crate::team_sharing::UNDELIVERED_EXTERNAL_REPLY_FENCE_SQL
            ))?
            .query_map([], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(
            plan_undeliv
                .iter()
                .any(|p| p.contains("requests_external_team_undelivered")),
            "production UNDELIVERED_EXTERNAL_REPLY_FENCE_SQL must use requests_external_team_undelivered partial index: {plan_undeliv:?}"
        );
        drop(st);
    }

    // Verify `validate_thread_flag` refuses setting `local_only` on already-published
    // agent threads or published conversations until unpublished.
    {
        let (pub_root, pub_core) = crate::session_tests::core()?;
        let pub_id = Uuid::new_v4().to_string();
        {
            let mut st = pub_core.state.store.lock();
            st.create(&pub_id, "Published", workspace(pub_root.path()))?;
            let mut t = st.thread(&pub_id)?;
            t.publication = Some(crate::model::Publication {
                name: "helper".into(),
                description: "pub".into(),
                audience: Vec::new(),
                instructions: String::new(),
            });
            st.save_thread(&t)?;
        }
        let pub_thread = pub_core.state.store.lock().thread(&pub_id)?;
        assert!(
            crate::modules::validate_thread_flag(
                &pub_core,
                Some(&pub_thread),
                LOCAL_ONLY_FLAG,
                true,
            )
            .is_err(),
            "enabling local_only on an already-published thread must be refused"
        );
        {
            let st = pub_core.state.store.lock();
            let mut t = st.thread(&pub_id)?;
            t.publication = None;
            t.published = Some(crate::model::Published {
                agent: "helper".into(),
                conversation: "c-1".into(),
                caller: crate::model::Caller {
                    login: "peer@example.test".into(),
                    host: "peer-h".into(),
                    host_name: "Peer".into(),
                },
            });
            st.save_thread(&t)?;
        }
        let conv_thread = pub_core.state.store.lock().thread(&pub_id)?;
        assert!(
            crate::modules::validate_thread_flag(
                &pub_core,
                Some(&conv_thread),
                LOCAL_ONLY_FLAG,
                true,
            )
            .is_err(),
            "enabling local_only on a published conversation must be refused"
        );
        {
            let st = pub_core.state.store.lock();
            let mut t = st.thread(&pub_id)?;
            t.published = None;
            st.save_thread(&t)?;
        }
        let clean_thread = pub_core.state.store.lock().thread(&pub_id)?;
        assert!(
            crate::modules::validate_thread_flag(
                &pub_core,
                Some(&clean_thread),
                LOCAL_ONLY_FLAG,
                true,
            )
            .is_ok(),
            "enabling local_only after unpublishing must succeed"
        );
        pub_core.state.agent.shutdown();
    }

    Ok(())
}

#[test]
fn preset_team_validation_capability_and_extension_directory_seam() -> Result<()> {
    // Built-in first-run sign-in preset defines [team] with an HTTPS /v1/team URL.
    let first = presets()
        .iter()
        .find(|p| p.first_run)
        .expect("built-in first-run preset exists");
    let team = first
        .team
        .as_ref()
        .expect("built-in sign-in preset configures [team]");
    assert!(team.base_url.starts_with("https://"), "{}", team.base_url);
    assert!(team.base_url.ends_with("/v1/team"), "{}", team.base_url);

    // Synthetic preset parsing: accepts valid HTTPS [team], rejects HTTP, rejects non-OAuth, rejects unknown fields.
    let valid_toml = r#"
id = "acme"
name = "Acme"
description = "Test sign-in preset"
connect = "sign-in"
signIn = "acme"

[oauth]
name = "Acme"
issuer = "https://auth.example.com"
clientId = "acme-cli"

[team]
baseUrl = "https://api.example.com/v1/team"

[[providers]]
id = "acme"
name = "Acme"
api = "responses"
baseUrl = "https://api.example.com/v1"
auth = "bearer"
credential = "session:acme"
"#;
    let parsed = parse_preset("acme", valid_toml)?;
    assert_eq!(parsed.connect, Connect::SignIn);
    assert_eq!(
        parsed.team,
        Some(PresetTeam {
            base_url: "https://api.example.com/v1/team".into()
        })
    );
    assert_eq!(
        PresetTeam {
            base_url: "https://api.example.com/v1/team/".into()
        }
        .normalized_base_url(),
        "https://api.example.com/v1/team"
    );

    let http_toml = valid_toml.replace(
        "https://api.example.com/v1/team",
        "http://api.example.com/v1/team",
    );
    assert!(parse_preset("acme", &http_toml).is_err());

    let extra_field_toml = valid_toml.replace(
        "baseUrl = \"https://api.example.com/v1/team\"",
        "baseUrl = \"https://api.example.com/v1/team\"\nextra = true",
    );
    assert!(parse_preset("acme", &extra_field_toml).is_err());

    let key_preset_with_team = r#"
id = "keyed"
name = "Keyed"
description = "API key preset"
connect = "key"

[team]
baseUrl = "https://api.example.com/v1/team"

[[providers]]
id = "keyed"
name = "Keyed"
api = "responses"
baseUrl = "https://api.example.com/v1"
auth = "bearer"
credential = "none"
"#;
    assert!(parse_preset("keyed", key_preset_with_team).is_err());

    // Single TEAM_SHARING capability: defined & withheld from shared daemons/clients now;
    // NOT advertised in DIAL_CAPABILITIES until PR 2b implements its wire handlers.
    assert!(!crate::peers::DIAL_CAPABILITIES.contains(&link::TEAM_SHARING));
    assert!(link::PEER_ONLY_CAPABILITIES.contains(&link::TEAM_SHARING));

    let make_hello = |shared: bool| Hello {
        role: Role::Control,
        client: ClientId("c1".into()),
        protocol: PROTOCOL,
        host: "h1".into(),
        name: "box".into(),
        version: "0.1.0".into(),
        instance: "inst".into(),
        capabilities: vec![link::TEAM_SHARING.into(), link::PULL.into()],
        link_level: LINK_LEVEL,
        shared,
        os: None,
        home: None,
    };
    assert!(
        filter_hello_capabilities(make_hello(false), false)
            .capabilities
            .contains(&link::TEAM_SHARING.to_owned())
    );
    assert!(
        !filter_hello_capabilities(make_hello(false), true)
            .capabilities
            .contains(&link::TEAM_SHARING.to_owned())
    );
    assert!(
        !filter_hello_capabilities(make_hello(true), false)
            .capabilities
            .contains(&link::TEAM_SHARING.to_owned())
    );

    let team_event = format!(r#"{{"event":"{EVENT}","payload":{{}}}}"#);
    assert!(allow_share_event(false, &team_event));
    assert!(!allow_share_event(true, &team_event));

    // ExtensionModule::team_directories() seam registers and deduplicates custom directories.
    struct StubDir(&'static str);
    impl TeamDirectory for StubDir {
        fn id(&self) -> &'static str {
            self.0
        }
        fn is_available(&self, _core: &Core) -> bool {
            false
        }
        fn list_peers<'a>(&'a self, _core: &'a Core) -> BoxFuture<'a, Result<Vec<DirectoryPeer>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn list_shares<'a>(
            &'a self,
            _core: &'a Core,
        ) -> BoxFuture<'a, Result<Vec<DirectoryShare>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }
    struct StubDirModule;
    impl ExtensionModule for StubDirModule {
        fn id(&self) -> &'static str {
            "test-team-dir-module"
        }
        fn team_directories(&self) -> Vec<Arc<dyn TeamDirectory>> {
            vec![Arc::new(StubDir("stub-dir")), Arc::new(StubDir("stub-dir"))]
        }
    }
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        register(Arc::new(StubDirModule)).expect("register stub team directory module");
    });
    let dirs = directories();
    assert_eq!(dirs.iter().filter(|d| d.id() == "stub-dir").count(), 1);
    Ok(())
}

/// Structural revert-fail test proving the single execution choke point
/// (`authorize_external_team_request` / `action::send` / `authorize_external_team_thread_resume`)
/// refuses revoked/paused/disabled external work across:
/// 1. Host move (`snapshot::write` -> `snapshot::restore`, where sidecar shares do not transfer)
/// 2. Stop All Threads (`interrupted_by_all = true`) + Resume
/// 3. Retire + Restore
/// 4. `Sending` delivery race (`claim_queued` -> revoke -> `action::send` + late `modelItem`)
/// 5. Unrelated user outage recovery preserved when a queued external request is revoked
#[tokio::test(flavor = "multi_thread")]
async fn choke_point_refuses_revoked_external_work_across_move_stop_all_retire_and_races()
-> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::choke_point_refuses_revoked_external_work_across_move_stop_all_retire_and_races",
        "RIVER_PILOT_TEST_CHOKE_POINT_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    use crate::action::{DeliveryOutcome, send as action_send};
    use crate::team_sharing::{
        authorize_external_team_request, authorize_external_team_thread_resume,
    };

    // --- Path 1: Host move (sidecar team-sharing.sqlite does not transfer) ---
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "Move Choke Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let msg = {
            let mut store = core.state.store.lock();
            let (msg, _) = store.enqueue_request(
                &tid,
                "External ask before move".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-move-choke".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            // Control: while share is active on original host, choke point admits it.
            assert!(authorize_external_team_request(
                root.path(),
                &TeamSharingConfig::default(),
                &mut store,
                &tid,
                &msg.id,
            )?);
            msg
        };
        // Snapshot & restore to a fresh destination root (team-sharing.sqlite is excluded).
        let moved_dir = tempfile::tempdir()?;
        let cfg_path = moved_dir.path().join("config.toml");
        fs_err::write(&cfg_path, "")?;
        let snap_path = moved_dir.path().join("move-choke.tar.zst");
        {
            let store = core.state.store.lock();
            let mut noop = |_: &str| {};
            snapshot::write(
                &store.conn,
                root.path(),
                &cfg_path,
                &store.host,
                "0.1.0-test",
                "/tmp",
                Vec::new(),
                "",
                &snap_path,
                &mut noop,
            )?;
        }
        let restored_root = moved_dir.path().join("restored");
        let restored_cfg = moved_dir.path().join("restored-config.toml");
        fs_err::create_dir_all(&restored_root)?;
        snapshot::restore(&snap_path, &restored_root, &restored_cfg, true, "/tmp")?;
        let mut moved_store = Store::open(&restored_root)?;
        // Even if `forget_team` were bypassed, the single choke point refuses the
        // moved external request because no active share exists on the destination host.
        assert!(!authorize_external_team_request(
            &restored_root,
            &TeamSharingConfig::default(),
            &mut moved_store,
            &tid,
            &msg.id,
        )?);
        assert_eq!(
            moved_store.request_status(&tid, &msg.id)?["outcome"],
            "canceled"
        );
        assert_eq!(user_version(&moved_store)?, 2);
        core.state.agent.shutdown();
    }

    // --- Path 2: Stop All Threads (`interrupted_by_all = true`) + Resume ---
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "StopAll Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let msg = {
            let mut store = core.state.store.lock();
            let (msg, _) = store.enqueue_request(
                &tid,
                "External ask hit by Stop All".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-stop-all".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&msg.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
            )?;
            // Simulate `take_for_stop_all`: marks `interrupted_by_all` & `stopped_by_all` & `queue_paused`,
            // then ends turn as `idle` (which settles as `Killed` / outcome `stopped`).
            let mut t = store.thread(&tid)?;
            t.interrupted_by_all = true;
            t.stopped_by_all = true;
            t.queue_paused = true;
            store.save_thread(&t)?;
            store.event(&json!({"kind": "status", "threadId": tid, "status": "idle"}))?;
            // While interrupted_by_all is live and un-revoked, rollback fence MUST stay 9!
            assert_eq!(user_version(&store)?, 10);
            assert!(store.has_external_team_requests(&tid)?);
            assert!(
                crate::migrate::team_state(root.path())?
                    .iter()
                    .any(|s| s.contains("external team request"))
            );
            msg
        };
        // Revoke the share directly in sidecar DB (without calling cancel helper first)
        // to prove the structural choke point alone refuses Stop-All resume!
        {
            let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
            db.revoke_share(&share.id)?;
        }
        {
            let mut store = core.state.store.lock();
            assert!(!authorize_external_team_thread_resume(
                root.path(),
                &TeamSharingConfig::default(),
                &mut store,
                &tid,
            )?);
            let t = store.thread(&tid)?;
            assert!(!t.interrupted_by_all);
            assert!(!t.stopped_by_all);
            assert_eq!(t.status, Status::Idle);
            assert_eq!(store.request_status(&tid, &msg.id)?["outcome"], "canceled");
            assert_eq!(user_version(&store)?, 2);
        }
        core.state.agent.shutdown();
    }

    // --- Path 3: Retire + Restore ---
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "RetireRestore Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let msg = {
            let mut store = core.state.store.lock();
            let (msg, _) = store.enqueue_request(
                &tid,
                "External ask retired then restored".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-retire-restore".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&msg.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
            )?;
            store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
            // Retire the interrupted thread: fence MUST stay 9 (no retire->restore downgrade hole!).
            let mut t = store.thread(&tid)?;
            t.placement = Placement::Retired;
            store.save_thread(&t)?;
            assert_eq!(user_version(&store)?, 10);
            // Restore the thread.
            let mut t = store.thread(&tid)?;
            t.placement = Placement::Active;
            store.save_thread(&t)?;
            assert_eq!(user_version(&store)?, 10);
            msg
        };
        // Pause writes on the share -> choke point refuses resume and settles canceled.
        {
            let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
            db.set_writes_paused(&share.id, true)?;
        }
        {
            let mut store = core.state.store.lock();
            assert!(!authorize_external_team_thread_resume(
                root.path(),
                &TeamSharingConfig::default(),
                &mut store,
                &tid,
            )?);
            assert_eq!(store.request_status(&tid, &msg.id)?["outcome"], "canceled");
            assert_eq!(user_version(&store)?, 2);
        }
        core.state.agent.shutdown();
    }

    // --- Path 4: `Sending` delivery race (`action::send`) + late `modelItem` ---
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "Sending Race Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let claimed = {
            let mut store = core.state.store.lock();
            let (msg, _) = store.enqueue_request(
                &tid,
                "External ask mid-delivery".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-sending-race".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            // Delivery claims the message (`QueueState::Sending`) BEFORE revocation arrives.
            store.claim_queued(&tid, Some(&msg.id))?.unwrap()
        };
        // Revoke share while delivery holds the `Sending` message.
        {
            let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
            db.revoke_share(&share.id)?;
        }
        let epochs = core.state.agent.epochs(&tid);
        let outcome = action_send(&core, &claimed, epochs.kills, epochs.stops).await?;
        assert!(
            matches!(outcome, DeliveryOutcome::Refused),
            "action::send choke point must refuse a Sending external message once revoked"
        );
        assert!(
            !core.state.store.lock().thread(&tid)?.queue_paused,
            "refusing a revoked external message must NOT pause the thread's queue"
        );
        assert_eq!(
            core.state.agent.admissions(&tid),
            0,
            "refused external message must never admit a turn"
        );
        {
            let mut store = core.state.store.lock();
            assert_eq!(
                store.request_status(&tid, &claimed.id)?["outcome"],
                "canceled"
            );
            // Late `modelItem` event must NOT reactivate the canceled request row!
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": claimed.id, "role": "user", "content": [{"type": "input_text", "text": claimed.prompt}]}
            }))?;
            assert!(store.requests(&tid, RequestState::Active)?.is_empty());
            assert_eq!(
                store.request_status(&tid, &claimed.id)?["outcome"],
                "canceled"
            );
        }
        core.state.agent.shutdown();
    }

    // --- Path 5: Unrelated user outage recovery preserved when queued external request is revoked ---
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "User Outage Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let (user_msg, ext_msg) = {
            let mut store = core.state.store.lock();
            let (u, _) = store.enqueue_request(
                &tid,
                "User turn hit by outage".into(),
                Vec::new(),
                Vec::new(),
                Caller::User,
                None,
            )?;
            store.claim_queued(&tid, Some(&u.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": u.id, "role": "user", "content": [{"type": "input_text", "text": u.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
            )?;
            store.event(&json!({
                "kind": "status",
                "threadId": tid,
                "status": "failed",
                "failedOn": {"kind": "gateway", "baseUrl": "https://example.test", "since": "2026-01-01T00:00:00Z", "attempts": 2}
            }))?;
            // Queue an external request behind the user's failed turn.
            let (e, _) = store.enqueue_request(
                &tid,
                "Queued external behind user outage".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-behind-user".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            (u, e)
        };
        {
            let mut store = core.state.store.lock();
            assert!(
                crate::team_sharing::revoke_share_and_cancel_requests(
                    root.path(),
                    &mut store,
                    &share.id,
                )?
                .is_some()
            );
            // External request is canceled, while user's failed outage state is 100% preserved!
            assert_eq!(
                store.request_status(&tid, &ext_msg.id)?["outcome"],
                "canceled"
            );
            let t = store.thread(&tid)?;
            assert_eq!(t.request_id.as_deref(), Some(user_msg.id.as_str()));
            assert_eq!(t.status, Status::Failed);
            assert!(t.failed_on.is_some());
            assert!(!t.stopped_by_user);
            // User's recovery resume succeeds cleanly as Caller::User!
            let (resumed, _) = store.enqueue_resume(&tid, Uuid::new_v4().to_string())?;
            let q = store.requests(&tid, RequestState::Queued)?;
            assert_eq!(q.len(), 1);
            assert_eq!(q[0].id, resumed.id);
            assert_eq!(q[0].caller, Caller::User);
        }
        core.state.agent.shutdown();
    }

    Ok(())
}

/// Property-style permutation test: across every combination of lifecycle
/// transitions, revocation triggers, and ordering, NO external-team work is
/// ever admitted by the choke point once any revocation condition holds.
#[tokio::test(flavor = "multi_thread")]
async fn property_no_external_work_runs_after_revocation_under_any_op_order() -> Result<()> {
    use crate::action::{DeliveryOutcome, send as action_send};
    use crate::team_sharing::{
        authorize_external_team_request, authorize_external_team_thread_resume,
    };

    #[derive(Clone, Copy, Debug)]
    enum Lifecycle {
        QueuedOnly,
        ClaimedSending,
        Disconnected,
        OutageFailed,
        StoppedByAll,
        DisconnectedRetireRestore,
        StoppedByAllRetireRestore,
    }

    #[derive(Clone, Copy, Debug)]
    enum Revocation {
        RevokeShare,
        PauseWrites,
        DowngradeRead,
        RemovePeerAcl,
        TurnSharingOff,
        FlagLocalOnly,
        LeaveSharedWarp,
        HostMoveWithoutSidecar,
    }

    let lifecycles = [
        Lifecycle::QueuedOnly,
        Lifecycle::ClaimedSending,
        Lifecycle::Disconnected,
        Lifecycle::OutageFailed,
        Lifecycle::StoppedByAll,
        Lifecycle::DisconnectedRetireRestore,
        Lifecycle::StoppedByAllRetireRestore,
    ];
    let revocations = [
        Revocation::RevokeShare,
        Revocation::PauseWrites,
        Revocation::DowngradeRead,
        Revocation::RemovePeerAcl,
        Revocation::TurnSharingOff,
        Revocation::FlagLocalOnly,
        Revocation::LeaveSharedWarp,
        Revocation::HostMoveWithoutSidecar,
    ];

    let mut cases_checked = 0usize;
    for &lifecycle in &lifecycles {
        for &revocation in &revocations {
            for revoke_before_transition in [false, true] {
                if revoke_before_transition
                    && matches!(
                        revocation,
                        Revocation::FlagLocalOnly | Revocation::HostMoveWithoutSidecar
                    )
                {
                    continue;
                }
                let (root, core) = crate::session_tests::core()?;
                let tid = Uuid::new_v4().to_string();
                let warp_id = {
                    let mut store = core.state.store.lock();
                    store.create(&tid, "Prop Thread", workspace(root.path()))?;
                    let w = store.create_warp("Prop Warp")?;
                    store.assign_warp(&tid, Some(&w.id))?;
                    w.id
                };
                let target_kind = if matches!(revocation, Revocation::LeaveSharedWarp) {
                    ShareTargetKind::Warp
                } else {
                    ShareTargetKind::Thread
                };
                let target_id = if matches!(revocation, Revocation::LeaveSharedWarp) {
                    warp_id.clone()
                } else {
                    tid.clone()
                };
                let share = {
                    let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
                    db.upsert_share(UpsertShareInput {
                        id: None,
                        target_kind,
                        target_id,
                        host_ids: vec![core.state.host.clone()],
                        audience_kind: AudienceKind::Peers,
                        permission: SharePermission::Write,
                        writes_paused: false,
                        acl: vec![AclRecipient {
                            kind: RecipientKind::Peer,
                            id: "peer-allowed".into(),
                        }],
                    })?
                };
                let msg = {
                    let mut store = core.state.store.lock();
                    let (msg, _) = store.enqueue_request(
                        &tid,
                        "Property external ask".into(),
                        Vec::new(),
                        Vec::new(),
                        Caller::ExternalTeam {
                            peer_id: "peer-allowed".into(),
                            share_id: share.id.clone(),
                            request_id: format!("prop-{cases_checked}"),
                            email: None,
                            company_domain: None,
                            verified_org: false,
                        },
                        None,
                    )?;
                    // Control: authorized before revocation.
                    assert!(
                        authorize_external_team_request(
                            root.path(),
                            &TeamSharingConfig::default(),
                            &mut store,
                            &tid,
                            &msg.id,
                        )?,
                        "control must authorize before revocation ({lifecycle:?}, {revocation:?})"
                    );
                    msg
                };

                let apply_revocation = |core: &Core,
                                        root: &std::path::Path,
                                        tid: &str,
                                        share_id: &str|
                 -> Result<()> {
                    match revocation {
                        Revocation::RevokeShare => {
                            let mut db = TeamSharingDb::open(root, &core.state.host)?;
                            db.revoke_share(share_id)?;
                        }
                        Revocation::PauseWrites => {
                            let mut db = TeamSharingDb::open(root, &core.state.host)?;
                            db.set_writes_paused(share_id, true)?;
                        }
                        Revocation::DowngradeRead => {
                            let mut db = TeamSharingDb::open(root, &core.state.host)?;
                            let s = db.get_share(share_id)?.unwrap();
                            db.upsert_share(UpsertShareInput {
                                id: Some(s.id),
                                target_kind: s.target_kind,
                                target_id: s.target_id,
                                host_ids: s.host_ids,
                                audience_kind: s.audience_kind,
                                permission: SharePermission::Read,
                                writes_paused: false,
                                acl: s.acl,
                            })?;
                        }
                        Revocation::RemovePeerAcl => {
                            let mut db = TeamSharingDb::open(root, &core.state.host)?;
                            let s = db.get_share(share_id)?.unwrap();
                            db.upsert_share(UpsertShareInput {
                                id: Some(s.id),
                                target_kind: s.target_kind,
                                target_id: s.target_id,
                                host_ids: s.host_ids,
                                audience_kind: s.audience_kind,
                                permission: s.permission,
                                writes_paused: false,
                                acl: vec![AclRecipient {
                                    kind: RecipientKind::Peer,
                                    id: "peer-other".into(),
                                }],
                            })?;
                        }
                        Revocation::TurnSharingOff => {
                            core.state.config.lock().team_sharing.iroh_enabled = Some(false);
                        }
                        Revocation::FlagLocalOnly => {
                            core.state
                                .store
                                .lock()
                                .set_flag(tid, LOCAL_ONLY_FLAG, true)?;
                        }
                        Revocation::LeaveSharedWarp => {
                            core.state.store.lock().assign_warp(tid, None)?;
                        }
                        Revocation::HostMoveWithoutSidecar => {
                            crate::team_sharing::db::remove_sidecars(root)?;
                        }
                    }
                    Ok(())
                };

                if revoke_before_transition {
                    apply_revocation(&core, root.path(), &tid, &share.id)?;
                }

                // Apply lifecycle transition.
                {
                    let mut store = core.state.store.lock();
                    match lifecycle {
                        Lifecycle::QueuedOnly => {}
                        Lifecycle::ClaimedSending => {
                            let _ = store.claim_queued(&tid, Some(&msg.id))?;
                        }
                        Lifecycle::Disconnected
                        | Lifecycle::OutageFailed
                        | Lifecycle::StoppedByAll
                        | Lifecycle::DisconnectedRetireRestore
                        | Lifecycle::StoppedByAllRetireRestore => {
                            let _ = store.claim_queued(&tid, Some(&msg.id))?;
                            store.event(&json!({
                                "kind": "modelItem",
                                "threadId": tid,
                                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
                            }))?;
                            store.event(&json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}))?;
                            match lifecycle {
                                Lifecycle::Disconnected | Lifecycle::DisconnectedRetireRestore => {
                                    store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
                                }
                                Lifecycle::OutageFailed => {
                                    store.event(&json!({
                                        "kind": "status",
                                        "threadId": tid,
                                        "status": "failed",
                                        "failedOn": {"kind": "gateway", "baseUrl": "https://example.test", "since": "2026-01-01T00:00:00Z", "attempts": 1}
                                    }))?;
                                }
                                Lifecycle::StoppedByAll | Lifecycle::StoppedByAllRetireRestore => {
                                    let mut t = store.thread(&tid)?;
                                    t.interrupted_by_all = true;
                                    t.stopped_by_all = true;
                                    t.queue_paused = true;
                                    store.save_thread(&t)?;
                                    store.event(&json!({"kind": "status", "threadId": tid, "status": "idle"}))?;
                                }
                                _ => unreachable!(),
                            }
                            if matches!(
                                lifecycle,
                                Lifecycle::DisconnectedRetireRestore
                                    | Lifecycle::StoppedByAllRetireRestore
                            ) {
                                let mut t = store.thread(&tid)?;
                                t.placement = Placement::Retired;
                                store.save_thread(&t)?;
                                t.placement = Placement::Active;
                                store.save_thread(&t)?;
                            }
                        }
                    }
                }

                if !revoke_before_transition {
                    apply_revocation(&core, root.path(), &tid, &share.id)?;
                }

                // Universal invariant driven through REAL production paths:
                // queued/Sending go through `action::send`; interrupted states
                // go through `queue::submit_as(RequestOrigin::Resume)` and
                // `Action::ResumeAll` (not replaying already-delivered messages).
                let epochs = core.state.agent.epochs(&tid);
                match lifecycle {
                    Lifecycle::QueuedOnly | Lifecycle::ClaimedSending => {
                        let send_outcome =
                            action_send(&core, &msg, epochs.kills, epochs.stops).await?;
                        assert!(
                            matches!(send_outcome, DeliveryOutcome::Refused),
                            "action::send MUST refuse revoked external work ({lifecycle:?}, {revocation:?}, before={revoke_before_transition})"
                        );
                    }
                    Lifecycle::StoppedByAll | Lifecycle::StoppedByAllRetireRestore => {
                        let _ =
                            crate::action::dispatch(&core, Actor::User, Action::ResumeAll).await?;
                        assert!(
                            crate::queue::submit_as(
                                &core,
                                &tid,
                                String::new(),
                                Vec::new(),
                                Vec::new(),
                                crate::queue::Delivery::Queue,
                                crate::queue::RequestOrigin::Resume {
                                    request: Uuid::new_v4().to_string(),
                                },
                                true,
                                epochs,
                            )
                            .is_err(),
                            "submit_as(Resume) MUST refuse revoked StopAll work ({lifecycle:?}, {revocation:?}, before={revoke_before_transition})"
                        );
                    }
                    Lifecycle::Disconnected
                    | Lifecycle::OutageFailed
                    | Lifecycle::DisconnectedRetireRestore => {
                        assert!(
                            crate::queue::submit_as(
                                &core,
                                &tid,
                                String::new(),
                                Vec::new(),
                                Vec::new(),
                                crate::queue::Delivery::Queue,
                                crate::queue::RequestOrigin::Resume {
                                    request: Uuid::new_v4().to_string(),
                                },
                                true,
                                epochs,
                            )
                            .is_err(),
                            "submit_as(Resume) MUST refuse revoked interrupted work ({lifecycle:?}, {revocation:?}, before={revoke_before_transition})"
                        );
                    }
                }
                assert_eq!(core.state.agent.admissions(&tid), 0);
                {
                    let cfg = core.state.config.lock().team_sharing;
                    let mut store = core.state.store.lock();
                    assert!(!authorize_external_team_request(
                        root.path(),
                        &cfg,
                        &mut store,
                        &tid,
                        &msg.id,
                    )?);
                    if store.thread(&tid)?.request_id.as_deref() == Some(msg.id.as_str()) {
                        assert!(!authorize_external_team_thread_resume(
                            root.path(),
                            &cfg,
                            &mut store,
                            &tid,
                        )?);
                    }
                    assert_eq!(store.request_status(&tid, &msg.id)?["outcome"], "canceled");
                }
                core.state.agent.shutdown();
                cases_checked += 1;
            }
        }
    }
    assert!(
        cases_checked >= 90,
        "expected >= 90 permutations, ran {cases_checked}"
    );
    Ok(())
}

/// Exhaustive end-to-end test covering EVERY turn-admission, startup-recovery,
/// tool-start, rollback-fence, `forget_team`, and `local_only` reader entry
/// point — plus a source-level structural guard asserting `Agent::admit_turn`
/// is the sole call site of `count_admission`.
#[tokio::test(flavor = "multi_thread")]
async fn exhaustive_all_turn_and_tool_admission_entry_points_enforce_choke_point() -> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::exhaustive_all_turn_and_tool_admission_entry_points_enforce_choke_point",
        "RIVER_PILOT_TEST_EXHAUSTIVE_ADMISSION_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    // 1. Peer wake (`Agent::wake_peer` -> `start_admitted` -> `admit_turn`) on
    //    a Delegating thread with an active external request after DB-only revoke:
    //    must refuse with `admissions == 0` and settle `'canceled'`.
    {
        let (root, core) = crate::session_tests::core()?;
        let parent = Uuid::new_v4().to_string();
        let child = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&parent, "Delegating Parent", workspace(root.path()))?;
            store.create(&child, "Worker Child", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: parent.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let msg = {
            let mut store = core.state.store.lock();
            let (msg, _) = store.enqueue_request(
                &parent,
                "External delegating task".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-peer-wake".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&parent, Some(&msg.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": parent,
                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
            }))?;
            store.event(&json!({"kind": "status", "threadId": parent, "status": "delegating"}))?;
            let _ = store.post_peer(
                &parent,
                &child,
                None,
                crate::delegation::PeerKind::Message,
                "Child finished",
            )?;
            msg
        };
        // DB-only revocation (no cancel helper called!).
        {
            let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
            db.revoke_share(&share.id)?;
        }
        core.state.agent.wake_peer(&core, &parent)?;
        tokio::task::yield_now().await;
        assert_eq!(
            core.state.agent.admissions(&parent),
            0,
            "peer wake on revoked external turn must admit 0 turns"
        );
        {
            let store = core.state.store.lock();
            assert_eq!(
                store.request_status(&parent, &msg.id)?["outcome"],
                "canceled"
            );
        }
        core.state.agent.shutdown();
    }

    // 2. Persistent-thread restart (`sleep::resume_persistent` -> `queue::submit`
    //    -> `action::send` -> `admit_turn`) carrying an active external request
    //    whose share was revoked while the daemon was down: must admit 0 turns.
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "Persistent External", workspace(root.path()))?;
            let mut t = store.thread(&tid)?;
            t.persistent = Some(crate::model::Persistence {
                tick_secs: 3600,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            store.save_thread(&t)?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let msg = {
            let mut store = core.state.store.lock();
            let (msg, _) = store.enqueue_request(
                &tid,
                "External work on persistent thread".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-persist-restart".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&msg.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
            )?;
            // Simulate daemon startup noticing the interrupted persistent thread
            // while keeping its active external request open (`Store::open`).
            let mut t = store.thread(&tid)?;
            t.status = Status::Disconnected;
            store.save_thread(&t)?;
            store.restart = Some(crate::sleep::Restart {
                at: "2026-12-16T00:00:00Z".into(),
                down_secs: Some(30),
                interrupted: vec![crate::sleep::Interrupted {
                    id: tid.clone(),
                    title: t.title.clone(),
                    requests: 1,
                    resumed: true,
                }],
            });
            msg
        };
        // Share revoked while daemon was down!
        {
            let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
            db.revoke_share(&share.id)?;
        }
        crate::sleep::resume_persistent(&core)?;
        let _delivery_settled = core.state.agent.lock_delivery(&tid).await?;
        assert_eq!(
            core.state.store.lock().request_status(&tid, &msg.id)?["outcome"],
            "canceled",
            "persistent restart notice did not cancel revoked carried external request"
        );
        assert_eq!(
            core.state.store.lock().thread(&tid)?.status,
            Status::Idle,
            "refused persistent restart must unwind Status::Running back to Idle"
        );
        assert_eq!(
            core.state.agent.admissions(&tid),
            0,
            "persistent restart carrying a revoked external request must admit 0 turns"
        );

        // 2b. Persistent-thread restart where the share is VALID at restart
        //     admission and revoked AFTER the restart turn begins: restart
        //     notice MUST inherit `Caller::ExternalTeam`, so mid-turn
        //     revocation blocks tools, keeps read/delegation scope locked, and
        //     disconnecting the restart turn keeps `user_version == 6`!
        let tid_post = Uuid::new_v4().to_string();
        let share_post = {
            let mut store = core.state.store.lock();
            store.create(
                &tid_post,
                "Persistent Post-Restart Revoke",
                workspace(root.path()),
            )?;
            let mut t = store.thread(&tid_post)?;
            t.persistent = Some(crate::model::Persistence {
                tick_secs: 3600,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            store.save_thread(&t)?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_post.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (orig, _) = store.enqueue_request(
                &tid_post,
                "Active external before restart".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_post.id.clone(),
                    request_id: "ext-post-restart".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid_post, Some(&orig.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_post,
                "item": {"type": "message", "id": orig.id, "role": "user", "content": [{"type": "input_text", "text": orig.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_post, "status": "running", "turn": true}),
            )?;
            let mut t = store.thread(&tid_post)?;
            t.status = Status::Disconnected;
            t.queue_paused = true;
            store.save_thread(&t)?;
            let epochs = core.state.agent.epochs(&tid_post);
            drop(store);
            let (restart_id, handle) = crate::queue::submit(
                &core,
                &tid_post,
                "Restart notice".into(),
                Vec::new(),
                Vec::new(),
                crate::queue::Delivery::Queue,
                crate::queue::RequestOrigin::Scheduled {
                    notice: crate::message::Notice::Restart {
                        text: "Restart notice".into(),
                    },
                    request: None,
                },
                epochs,
            )?;
            handle.await??;
            assert_eq!(
                core.state.agent.admissions(&tid_post),
                0,
                "paused persistent thread must not admit a restart notice turn"
            );
            let mut store = core.state.store.lock();
            assert!(
                store.thread(&tid_post)?.queue_paused,
                "restart notice must not clear queue_paused"
            );
            let meta = store
                .external_team_caller_for_request(&tid_post, &restart_id)?
                .expect("persistent restart notice must inherit Caller::ExternalTeam");
            assert_eq!(meta.caller.share_id, share_post.id);
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_post,
                "item": {"type": "message", "id": restart_id, "role": "user", "content": [{"type": "input_text", "text": "Restart notice"}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_post, "status": "running", "turn": true}),
            )?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.revoke_share(&share_post.id)?;
        }
        assert!(
            crate::agent::external_team_tool_gate(&core, &tid_post, "read_thread")
                .is_some_and(|r| r.contains("revoked"))
        );
        assert!(
            crate::agent::external_team_tool_gate(&core, &tid_post, "read_brief")
                .is_some_and(|r| r.contains("revoked"))
        );
        assert!(
            core.state
                .store
                .lock()
                .is_running_external_team_turn(&tid_post)?
        );
        {
            let mut store = core.state.store.lock();
            store.event(
                &json!({"kind": "status", "threadId": tid_post, "status": "disconnected"}),
            )?;
            assert_eq!(user_version(&store)?, 10);
            // Scheduled timer recovery (`enqueue_scheduled` on settled failed/disconnected
            // external thread) MUST STILL inherit `Caller::ExternalTeam` (NOT Caller::User)!
            let timer_msg = store.enqueue_reminder(
                &tid_post,
                crate::message::Notice::Interrupted {
                    since: "2026-12-16T00:00:00Z".into(),
                },
            )?;
            let timer_meta = store
                .external_team_caller_for_request(&tid_post, &timer_msg.id)?
                .expect("scheduled recovery on interrupted external thread must inherit Caller::ExternalTeam");
            assert_eq!(timer_meta.caller.share_id, share_post.id);
            assert!(!crate::team_sharing::authorize_external_team_request(
                root.path(),
                &TeamSharingConfig::default(),
                &mut store,
                &tid_post,
                &timer_msg.id,
            )?);
        }

        // 2c. External restart notice prompt MUST filter out `private`,
        //     `local_only`, AND unrelated unshared ordinary thread titles & IDs!
        let tid_ext_r = Uuid::new_v4().to_string();
        let tid_priv_r = Uuid::new_v4().to_string();
        let tid_local_r = Uuid::new_v4().to_string();
        let tid_unshared_r = Uuid::new_v4().to_string();
        let share_r = {
            let mut store = core.state.store.lock();
            store.create(&tid_ext_r, "External Persistent", workspace(root.path()))?;
            store.create(
                &tid_priv_r,
                "TOP_SECRET_PRIVATE_TITLE",
                workspace(root.path()),
            )?;
            store.create(
                &tid_local_r,
                "TOP_SECRET_LOCAL_TITLE",
                workspace(root.path()),
            )?;
            store.create(
                &tid_unshared_r,
                "UNSHARED_ORDINARY_TITLE",
                workspace(root.path()),
            )?;
            store.set_flag(&tid_priv_r, "private", true)?;
            store.set_flag(&tid_local_r, LOCAL_ONLY_FLAG, true)?;
            for t_id in [&tid_ext_r, &tid_priv_r, &tid_local_r, &tid_unshared_r] {
                let mut t = store.thread(t_id)?;
                t.persistent = Some(crate::model::Persistence {
                    tick_secs: 3600,
                    failures: 0,
                    quiet_ticks: 0,
                    tick_backoff_max_minutes: None,
                    retry_after: None,
                    last_failure: None,
                    busy_tick: None,
                });
                store.save_thread(&t)?;
            }
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_ext_r.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (orig, _) = store.enqueue_request(
                &tid_ext_r,
                "External persistent work".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_r.id.clone(),
                    request_id: "ext-filter-notice".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            // Durable provenance: external queued messages carry `from = Some("external:peer-1")`
            // so `memory::speaker` NEVER attributes them to the owner (`Speaker::User`).
            assert_eq!(orig.from.as_deref(), Some("external:peer-1"));
            let rendered_item = crate::action::user_item(&orig, "2026-12-16T00:00:00Z".into());
            assert!(
                crate::memory::speaker(&rendered_item).is_none(),
                "external-team message must never be classified as owner-authored memory evidence"
            );
            store.claim_queued(&tid_ext_r, Some(&orig.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_ext_r,
                "item": {"type": "message", "id": orig.id, "role": "user", "content": [{"type": "input_text", "text": orig.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_ext_r, "status": "running", "turn": true}),
            )?;
            let (seed, _) = store.enqueue_request_with(
                &tid_ext_r,
                "placeholder".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_r.id.clone(),
                    request_id: "ext-filter-notice".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
                crate::queue::EnqueueFields {
                    scheduled: true,
                    message: Some(crate::message::Message::Notice {
                        notice: crate::message::Notice::Restart {
                            text: "placeholder".into(),
                        },
                    }),
                    ..Default::default()
                },
            )?;
            assert!(!seed.id.is_empty());
            store.restart = Some(crate::sleep::Restart {
                at: "2026-12-16T00:00:00Z".into(),
                down_secs: Some(30),
                interrupted: vec![
                    crate::sleep::Interrupted {
                        id: tid_ext_r.clone(),
                        title: "External Persistent".into(),
                        requests: 1,
                        resumed: true,
                    },
                    crate::sleep::Interrupted {
                        id: tid_priv_r.clone(),
                        title: "TOP_SECRET_PRIVATE_TITLE".into(),
                        requests: 1,
                        resumed: true,
                    },
                    crate::sleep::Interrupted {
                        id: tid_local_r.clone(),
                        title: "TOP_SECRET_LOCAL_TITLE".into(),
                        requests: 1,
                        resumed: true,
                    },
                    crate::sleep::Interrupted {
                        id: tid_unshared_r.clone(),
                        title: "UNSHARED_ORDINARY_TITLE".into(),
                        requests: 1,
                        resumed: true,
                    },
                ],
            });
        }
        crate::sleep::resume_persistent(&core)?;
        {
            let store = core.state.store.lock();
            let queued = store.queued(Some(&tid_ext_r))?;
            assert_eq!(queued.len(), 1);
            let prompt = &queued[0].prompt;
            assert!(
                !prompt.contains("TOP_SECRET_PRIVATE_TITLE") && !prompt.contains(&tid_priv_r),
                "external restart notice leaked private thread: {prompt}"
            );
            assert!(
                !prompt.contains("TOP_SECRET_LOCAL_TITLE") && !prompt.contains(&tid_local_r),
                "external restart notice leaked local_only thread: {prompt}"
            );
            assert!(
                !prompt.contains("UNSHARED_ORDINARY_TITLE") && !prompt.contains(&tid_unshared_r),
                "external restart notice leaked unrelated unshared thread: {prompt}"
            );
            // Verify external `TurnShape` is strictly distinct from owner `TurnShape`
            // so owner sessions and provider-hosted search are never reused for external turns.
            let t_ext = store.thread(&tid_ext_r)?;
            let cfg = core.state.config.lock().clone();
            let owner_shape = crate::agent::TurnShape::of(&t_ext, &cfg);
            let ext_shape = crate::agent::TurnShape::of(&t_ext, &cfg).with_external_team(true);
            assert_ne!(owner_shape, ext_shape);
        }
        core.state.agent.shutdown();
    }

    // 3. Tool-start choke point (`external_team_tool_gate` wired into
    //    `RiverPilotHost::tool_unavailable`): allows while valid, refuses once revoked!
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "Running Tool Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let msg = {
            let mut store = core.state.store.lock();
            let (msg, _) = store.enqueue_request(
                &tid,
                "Running external turn".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-tool-gate".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&msg.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
            )?;
            msg
        };
        // Active external turn in a confined external session (`session_external = true`):
        // explicitly allowlisted tools (`read_thread`, `read_brief`, `read_file`,
        // `view_image`, `edit_file`, `write_file`) are permitted while share is
        // valid (mutating tools require kernel no-exec support under W2); shell,
        // subprocess search, compaction, skills, PR tools, and every other
        // unlisted tool are denied, and an unconfined session
        // (`session_external = false`) cannot run mutating tools!
        let kernel_no_exec_ok =
            river_pilot_harness::environment::kernel_no_exec_supported().is_ok();
        for allowed in super::EXTERNAL_TEAM_ALLOWED_TOOLS {
            let mutating = super::is_external_team_mutating_tool(allowed);
            let gate = crate::agent::external_team_tool_gate_for_session_async(
                &core, &tid, allowed, true, None,
            )
            .await;
            assert_eq!(
                gate.is_none(),
                !mutating || kernel_no_exec_ok,
                "allowlisted tool {allowed} gate mismatch: {gate:?}"
            );
            if mutating {
                assert!(
                    crate::agent::external_team_tool_gate(&core, &tid, allowed).is_some(),
                    "mutating tool {allowed} must be denied without a confined external session"
                );
            }
        }
        for denied in [
            "compact",
            "bash",
            "search",
            "skill_use",
            "team_share",
            "pr_status",
            "pr_check_log",
            "watch_pr",
            "warp",
            "delegate",
            "answer_question",
            "read_activity",
            "share_artifact",
            "set_thread_instructions",
            "persist",
            "sleep_thread",
            "scratchpad",
            "commit",
            "merge_pr",
            "future_unlisted_tool",
        ] {
            assert!(
                crate::agent::external_team_tool_gate(&core, &tid, denied)
                    .is_some_and(|r| r.contains("not allowed")),
                "non-allowlisted tool {denied} MUST be refused during external team turns"
            );
        }
        {
            let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
            db.revoke_share(&share.id)?;
        }
        // Repeated tool calls after DB-only revoke: BOTH call #1 AND call #2
        // (after call #1 settled the row to completed/canceled) MUST be refused,
        // AND `local_only` read scope MUST remain enforced until the turn ends!
        let reason1 = crate::agent::external_team_tool_gate(&core, &tid, "read_thread")
            .expect("first tool call after DB-only revoke must be refused");
        assert!(reason1.contains("revoked"), "{reason1}");
        let reason2 = crate::agent::external_team_tool_gate(&core, &tid, "read_brief")
            .expect("second tool call after DB-only revoke must STILL be refused");
        assert!(reason2.contains("revoked"), "{reason2}");
        assert!(
            core.state
                .store
                .lock()
                .is_running_external_team_turn(&tid)?,
            "local_only read scope must remain active while revoked external turn is still running"
        );
        assert_eq!(
            core.state.store.lock().request_status(&tid, &msg.id)?["outcome"],
            "canceled"
        );

        // Explicit revocation (`revoke_share_and_cancel_requests`) BEFORE the
        // first tool call: even call #1 and call #2 MUST be refused while the
        // running turn finishes!
        let tid2 = Uuid::new_v4().to_string();
        let share2 = {
            let mut store = core.state.store.lock();
            store.create(&tid2, "Explicit Revoke Tool Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid2.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (m2, _) = store.enqueue_request(
                &tid2,
                "Running external turn explicitly revoked".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share2.id.clone(),
                    request_id: "ext-tool-explicit".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid2, Some(&m2.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid2,
                "item": {"type": "message", "id": m2.id, "role": "user", "content": [{"type": "input_text", "text": m2.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid2, "status": "running", "turn": true}),
            )?;
            assert!(
                crate::team_sharing::revoke_share_and_cancel_requests(
                    root.path(),
                    &mut store,
                    &share2.id,
                )?
                .is_some()
            );
        }
        assert!(
            crate::agent::external_team_tool_gate(&core, &tid2, "read_thread")
                .is_some_and(|r| r.contains("revoked")),
            "explicit revoke must block even the first subsequent tool call"
        );
        assert!(
            crate::agent::external_team_tool_gate(&core, &tid2, "read_brief")
                .is_some_and(|r| r.contains("revoked")),
            "explicit revoke must block repeated tool calls until turn ends"
        );

        // Regression: once an external request FINISHES (`replied`), revoking
        // the share and later running an owner peer-only wake (`peer_only = true`,
        // stale `threads.requestId` still pointing at the old `replied` row)
        // MUST NOT treat the owner's wake turn as external: `read_file` AND
        // `warp` remain 100% allowed!
        let tid3 = Uuid::new_v4().to_string();
        let share3 = {
            let mut store = core.state.store.lock();
            store.create(
                &tid3,
                "Finished External Then Owner Wake",
                workspace(root.path()),
            )?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid3.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (m3, _) = store.enqueue_request(
                &tid3,
                "Finished external ask".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share3.id.clone(),
                    request_id: "ext-replied-then-wake".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid3, Some(&m3.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid3,
                "item": {"type": "message", "id": m3.id, "role": "user", "content": [{"type": "input_text", "text": m3.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid3, "status": "running", "turn": true}),
            )?;
            store.event(&json!({
                "kind": "item",
                "threadId": tid3,
                "item": {"id": "asst-3", "threadId": tid3, "kind": "assistant", "state": "complete", "text": "Done!"}
            }))?;
            store.event(&json!({"kind": "status", "threadId": tid3, "status": "idle"}))?;
            assert_eq!(store.request_status(&tid3, &m3.id)?["outcome"], "replied");
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.revoke_share(&share3.id)?;
            let mut t = store.thread(&tid3)?;
            assert_eq!(t.request_id.as_deref(), Some(m3.id.as_str()));
            t.peer_only = true;
            t.status = Status::Running;
            store.save_thread(&t)?;
            assert!(!store.is_running_external_team_turn(&tid3)?);
        }
        assert!(
            crate::agent::external_team_tool_gate(&core, &tid3, "read_file").is_none(),
            "owner peer-only wake after replied external turn must allow read_file"
        );
        assert!(
            crate::agent::external_team_tool_gate(&core, &tid3, "warp").is_none(),
            "owner peer-only wake after replied external turn must allow warp"
        );

        // Regression (owner-steer -> revoke -> tool-call): even if an owner
        // request overwrites `thread.request_id` and revoking the share settles
        // the external request row, a host bound to `session_external = true`
        // MUST STILL refuse ALL tools (`read_thread`, `bash`, `compact`)!
        let tid_steer = Uuid::new_v4().to_string();
        let share_steer = {
            let mut store = core.state.store.lock();
            store.create(&tid_steer, "Owner Steer Revoke", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_steer.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (ext_m, _) = store.enqueue_request(
                &tid_steer,
                "External work".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_steer.id.clone(),
                    request_id: "ext-steer-1".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid_steer, Some(&ext_m.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_steer,
                "item": {"type": "message", "id": ext_m.id, "role": "user", "content": [{"type": "input_text", "text": ext_m.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_steer, "status": "running", "turn": true}),
            )?;
            // Simulate owner steer replacing `thread.request_id` while external
            // share is then revoked!
            let (owner_m, _) = store.enqueue_request(
                &tid_steer,
                "Owner steer".into(),
                Vec::new(),
                Vec::new(),
                Caller::User,
                None,
            )?;
            store.claim_queued(&tid_steer, Some(&owner_m.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_steer,
                "item": {"type": "message", "id": owner_m.id, "role": "user", "content": [{"type": "input_text", "text": owner_m.prompt}]}
            }))?;
            let _ = crate::team_sharing::revoke_share_and_cancel_requests(
                root.path(),
                &mut store,
                &share_steer.id,
            )?;
            // `session_for` with `owner_m.id` computes `external_team = false`
            // (so in production `reusable` kills the external session instead of
            // letting the owner steer join it).
            assert!(
                store
                    .external_team_caller_for_request(&tid_steer, &owner_m.id)?
                    .is_none()
            );
        }
        // Even if the old external host still checks a tool call, its
        // session-bound `session_external = true` MUST refuse EVERY tool!
        assert!(
            crate::agent::external_team_tool_gate_for_session(
                &core,
                &tid_steer,
                "read_thread",
                true,
                None,
            )
            .is_some_and(|r| r.contains("revoked")),
            "session-bound external host must refuse read_thread after owner steer + revoke"
        );
        assert!(
            crate::agent::external_team_tool_gate_for_session(
                &core, &tid_steer, "bash", true, None,
            )
            .is_some_and(|r| r.contains("not allowed")),
            "session-bound external host must refuse non-allowlisted tools after owner steer + revoke"
        );
        core.state.agent.shutdown();
    }

    // 3b. Reserved delivery (`queue::submit`) of a revoked external message
    //     MUST unwind `Status::Running` back to `Idle` (not wedge the thread),
    //     AND a human message sent on a thread carrying a revoked external
    //     request MUST NOT be refused or stranded in `Sending`!
    {
        let (root, core) = crate::session_tests::core()?;
        let tid = Uuid::new_v4().to_string();
        let share = {
            let mut store = core.state.store.lock();
            store.create(&tid, "Reserved Unwind Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        // Revoke BEFORE submitting an external request via `queue::submit_as`
        // (through `enqueue_request` + reserved `deliver` via `queue::submit` on
        // a thread with a pre-revoked external request): first test human message
        // on a thread carrying a revoked active external request!
        let (ext_carried, user_msg) = {
            let mut store = core.state.store.lock();
            let (ext, _) = store.enqueue_request(
                &tid,
                "Carried external request".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share.id.clone(),
                    request_id: "ext-carried-human".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid, Some(&ext.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid,
                "item": {"type": "message", "id": ext.id, "role": "user", "content": [{"type": "input_text", "text": ext.prompt}]}
            }))?;
            // Simulate restart leaving `ext` active while thread is Disconnected.
            let mut t = store.thread(&tid)?;
            t.status = Status::Disconnected;
            store.save_thread(&t)?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.revoke_share(&share.id)?;
            let (u, _) = store.enqueue_request(
                &tid,
                "user one".into(),
                Vec::new(),
                Vec::new(),
                Caller::User,
                None,
            )?;
            let claimed_u = store.claim_queued(&tid, Some(&u.id))?.unwrap();
            (ext, claimed_u)
        };
        // Authorizing the human message MUST cancel the stale carried external
        // row and ADMIT the human message (`Ok(true)`), NEVER stranding it in Sending!
        {
            let cfg = core.state.config.lock().team_sharing;
            let mut store = core.state.store.lock();
            assert!(
                crate::team_sharing::authorize_external_team_turn(
                    root.path(),
                    &cfg,
                    &mut store,
                    &tid,
                    Some(&user_msg.id),
                )?,
                "unrelated human message must be admitted after canceling stale carried external request"
            );
            assert_eq!(
                store.request_status(&tid, &ext_carried.id)?["outcome"],
                "canceled"
            );
            assert_eq!(store.queued(Some(&tid))?.len(), 1);
            assert_eq!(store.queued(Some(&tid))?[0].id, user_msg.id);
        }

        // Now test reserved delivery unwind through real `queue::submit` of a
        // persistent restart notice on a thread carrying a revoked external
        // request: `submit` reserves `Status::Running`, `admit_turn` refuses it,
        // and `deliver` MUST unwind `Status::Running` back to `Status::Idle`!
        let tid_res = Uuid::new_v4().to_string();
        let share_res = {
            let mut store = core.state.store.lock();
            store.create(&tid_res, "Reserved Notice Unwind", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_res.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (ext, _) = store.enqueue_request(
                &tid_res,
                "Active external before reserved restart".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_res.id.clone(),
                    request_id: "ext-res-unwind".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid_res, Some(&ext.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_res,
                "item": {"type": "message", "id": ext.id, "role": "user", "content": [{"type": "input_text", "text": ext.prompt}]}
            }))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.revoke_share(&share_res.id)?;
        }
        let epochs = core.state.agent.epochs(&tid_res);
        let (_, handle) = crate::queue::submit(
            &core,
            &tid_res,
            "Restart notice".into(),
            Vec::new(),
            Vec::new(),
            crate::queue::Delivery::Queue,
            crate::queue::RequestOrigin::Scheduled {
                notice: crate::message::Notice::Restart {
                    text: "Restart notice".into(),
                },
                request: None,
            },
            epochs,
        )?;
        handle.await??;
        assert_eq!(core.state.agent.admissions(&tid_res), 0);
        assert_eq!(
            core.state.store.lock().thread(&tid_res)?.status,
            Status::Idle,
            "refusing a reserved delivery must unwind Status::Running back to Idle"
        );
        core.state.agent.shutdown();
    }

    // 4. Restart -> recovery (`resume = true`) -> failure -> rollback:
    //    redundant recovery row MUST preserve `"failed"` outcome (NOT `"replied"`)
    //    so `user_version` stays 6 and pre-Team rollback cannot open/resume!
    {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let tid = Uuid::new_v4().to_string();
        store.create(&tid, "Recovery Failure Fence", workspace(root.path()))?;
        let caller = Caller::ExternalTeam {
            peer_id: "peer-1".into(),
            share_id: "share-rec-fail".into(),
            request_id: "ext-rec-fail".into(),
            email: None,
            company_domain: None,
            verified_org: true,
        };
        let (orig, _) = store.enqueue_request(
            &tid,
            "Original before crash".into(),
            Vec::new(),
            Vec::new(),
            caller.clone(),
            None,
        )?;
        store.claim_queued(&tid, Some(&orig.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": orig.id, "role": "user", "content": [{"type": "input_text", "text": orig.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        // Real daemon restart (`Store::open`): marks the running thread
        // `disconnected` with an interruption event while keeping `orig` active.
        drop(store);
        let mut store = Store::open(root.path())?;
        let (rec, _) = store.enqueue_resume(&tid, Uuid::new_v4().to_string())?;
        store.claim_queued(&tid, Some(&rec.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": rec.id, "role": "user", "content": [{"type": "input_text", "text": rec.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        // Recovery itself fails!
        store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
        assert_eq!(
            store.thread(&tid)?.request_id.as_deref(),
            Some(rec.id.as_str())
        );
        assert_eq!(
            store.request_status(&tid, &rec.id)?["outcome"],
            "failed",
            "redundant recovery row must record 'failed', never 'replied', when recovery fails"
        );
        assert_eq!(
            user_version(&store)?,
            10,
            "failed recovery of an external request must stay fenced at user_version=10"
        );
    }

    // 5. Running-cancel -> disconnect -> `migrate::forget_team` clears `team_state`
    //    completely and drops `user_version` to 2!
    {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let tid = Uuid::new_v4().to_string();
        store.create(&tid, "Running Cancel Forget", workspace(root.path()))?;
        let (msg, _) = store.enqueue_request(
            &tid,
            "Running before cancel then crash".into(),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: "share-run-cancel".into(),
                request_id: "ext-run-cancel".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        store.claim_queued(&tid, Some(&msg.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        assert_eq!(
            store.cancel_external_team_requests_for_share("share-run-cancel")?,
            1
        );
        store.event(&json!({"kind": "status", "threadId": tid, "status": "disconnected"}))?;
        assert_eq!(user_version(&store)?, 10);
        assert!(!crate::migrate::team_state(root.path())?.is_empty());
        drop(store);
        let _ = crate::migrate::forget_team(root.path())?;
        assert!(
            crate::migrate::team_state(root.path())?.is_empty(),
            "forget_team must leave migrate::team_state completely empty"
        );
        let reopened = Store::open(root.path())?;
        assert_eq!(user_version(&reopened)?, 2);
    }

    // 6. Ordinary thread actively executing `Caller::ExternalTeam` CANNOT read
    //    or list `local_only` OR `private` threads, transcripts, briefs,
    //    `read_activity`, `answer_question`, or delegate via `warp`.
    {
        let (root, core) = crate::session_tests::core()?;
        let ext_tid = Uuid::new_v4().to_string();
        let child_tid = Uuid::new_v4().to_string();
        let mem_child_tid = Uuid::new_v4().to_string();
        let local_tid = Uuid::new_v4().to_string();
        let private_tid = Uuid::new_v4().to_string();
        let normal_tid = Uuid::new_v4().to_string();
        let (local_brief_id, normal_brief_id, child_brief_id) = {
            let mut store = core.state.store.lock();
            store.create(&ext_tid, "Active External Thread", workspace(root.path()))?;
            store.create(&child_tid, "Eligible Child Thread", workspace(root.path()))?;
            store.create(
                &mem_child_tid,
                "Memory Child Thread",
                workspace(root.path()),
            )?;
            store.create(&local_tid, "Local Only Secret", workspace(root.path()))?;
            store.create(&private_tid, "Private Secret", workspace(root.path()))?;
            store.create(
                &normal_tid,
                "Unrelated Owner Thread",
                workspace(root.path()),
            )?;
            for cid in [&child_tid, &mem_child_tid] {
                let mut ct = store.thread(cid)?;
                ct.parent = Some(ext_tid.clone());
                store.save_thread(&ct)?;
            }
            let mem_child = store.thread(&mem_child_tid)?;
            let _ = store.mark_memory_exposed(&mem_child)?;
            store.set_flag(&local_tid, LOCAL_ONLY_FLAG, true)?;
            store.set_flag(&private_tid, "private", true)?;
            store.event(&json!({
                "kind": "item",
                "threadId": private_tid,
                "item": {"id": "priv-1", "threadId": private_tid, "kind": "user", "state": "complete", "text": "top secret private transcript"}
            }))?;
            let lb = store.create_brief(
                &local_tid,
                json!({"title": "Secret Local Brief", "summary": "local only", "text": "do not leak"}),
            )?;
            let nb = store.create_brief(
                &normal_tid,
                json!({"title": "Unrelated Owner Brief", "summary": "unshared", "text": "must stay hidden"}),
            )?;
            let cb = store.create_brief(
                &child_tid,
                json!({"title": "Shared Child Brief", "summary": "subthread ok", "text": "visible"}),
            )?;
            let (msg, _) = store.enqueue_request(
                &ext_tid,
                "External turn trying to read restricted threads".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-read-scope".into(),
                    request_id: "ext-read-scope".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&ext_tid, Some(&msg.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": ext_tid,
                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": ext_tid, "status": "running", "turn": true}),
            )?;
            assert!(
                crate::modules::allow_thread_read(&store, &ext_tid, &local_tid).is_err(),
                "active ExternalTeam turn must NOT read a local_only thread"
            );
            assert!(
                crate::modules::allow_thread_read(&store, &ext_tid, &private_tid).is_err(),
                "active ExternalTeam turn must NOT read a private thread"
            );
            assert!(
                crate::modules::allow_thread_read(&store, &ext_tid, &normal_tid).is_err(),
                "active ExternalTeam turn must NOT read an unrelated unshared thread"
            );
            assert!(
                crate::modules::allow_thread_read(&store, &ext_tid, &mem_child_tid).is_err(),
                "active ExternalTeam turn must NOT read a child thread with withheld memory"
            );
            assert!(
                crate::modules::allow_thread_read(&store, &ext_tid, &child_tid).is_ok(),
                "active ExternalTeam turn may read its own eligible non-blocked descendant"
            );
            let normal_thread = store.thread(&normal_tid)?;
            assert!(
                crate::modules::allow_warp_send(&store, &ext_tid, &normal_thread).is_err(),
                "active ExternalTeam turn must NOT message or delegate via warp"
            );
            let allowed = crate::modules::readable_threads(&store, &ext_tid)?
                .expect("active ExternalTeam turn must be read-scoped");
            assert!(!allowed.contains(&local_tid));
            assert!(!allowed.contains(&private_tid));
            assert!(!allowed.contains(&normal_tid));
            assert!(!allowed.contains(&mem_child_tid));
            assert!(allowed.contains(&ext_tid));
            assert!(allowed.contains(&child_tid));
            (
                lb["id"].as_str().unwrap().to_owned(),
                nb["id"].as_str().unwrap().to_owned(),
                cb["id"].as_str().unwrap().to_owned(),
            )
        };
        let priv_err = crate::workflow::execute(
            &core,
            &ext_tid,
            "details",
            json!({"id": private_tid, "view": "transcript"}),
            true,
        )
        .await
        .expect_err("active ExternalTeam turn must NOT read a private thread's transcript");
        assert!(
            priv_err.to_string().contains("only read the shared thread"),
            "{priv_err:#}"
        );
        let unshared_err = crate::workflow::execute(
            &core,
            &ext_tid,
            "details",
            json!({"id": normal_tid, "view": "transcript"}),
            true,
        )
        .await
        .expect_err(
            "active ExternalTeam turn must NOT read an unrelated unshared thread's transcript",
        );
        assert!(
            unshared_err
                .to_string()
                .contains("only read the shared thread"),
            "{unshared_err:#}"
        );
        let aq_err = crate::workflow::execute(
            &core,
            &ext_tid,
            "answer_question",
            json!({"action": "read", "thread": normal_tid}),
            true,
        )
        .await
        .expect_err("active ExternalTeam turn must NOT invoke answer_question");
        assert!(
            aq_err.to_string().contains("External team turns cannot"),
            "{aq_err:#}"
        );
        let act_err = crate::workflow::execute(
            &core,
            &ext_tid,
            "activity",
            json!({"from": "2026-01-01T00:00:00Z", "to": "2027-01-01T00:00:00Z"}),
            true,
        )
        .await
        .expect_err("active ExternalTeam turn must NOT read cross-thread activity");
        assert!(
            act_err.to_string().contains("External team turns cannot"),
            "{act_err:#}"
        );
        assert!(
            crate::warps::execute(
                &core,
                &ext_tid,
                json!({"op": "spawn", "title": "Child", "prompt": "read secret"}),
            )
            .await
            .is_err(),
            "active ExternalTeam turn must NOT spawn a child thread via warp"
        );
        assert!(
            briefs::read_for(&core, Some(&ext_tid), json!({"id": local_brief_id}))
                .await
                .is_err(),
            "active ExternalTeam turn must NOT read a brief owned by a local_only thread"
        );
        assert!(
            briefs::read_for(&core, Some(&ext_tid), json!({"id": normal_brief_id}))
                .await
                .is_err(),
            "active ExternalTeam turn must NOT read a brief owned by an unrelated unshared thread"
        );
        assert!(
            briefs::read_for(&core, Some(&ext_tid), json!({"id": child_brief_id}))
                .await
                .is_ok(),
            "active ExternalTeam turn may read a brief owned by its eligible child subthread"
        );
        let listed = briefs::read_for(&core, Some(&ext_tid), json!({})).await?;
        let listed_ids: Vec<&str> = listed["briefs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["id"].as_str())
            .collect();
        assert!(!listed_ids.contains(&local_brief_id.as_str()));
        assert!(!listed_ids.contains(&normal_brief_id.as_str()));
        assert!(listed_ids.contains(&child_brief_id.as_str()));
        core.state.agent.shutdown();
    }

    // 7. Exhaustive structural source-guard: `count_admission(` exists ONLY in
    //    `agent.rs` (inside `Agent::admit_turn`), and `admit_turn(` is invoked
    //    ONLY in `agent.rs` (`start_admitted`) and `action.rs` (`action::send`).
    {
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut count_files = BTreeSet::new();
        let mut admit_files = BTreeSet::new();
        fn visit(
            dir: &std::path::Path,
            count_files: &mut BTreeSet<String>,
            admit_files: &mut BTreeSet<String>,
        ) -> Result<()> {
            for entry in fs_err::read_dir(dir)? {
                let path = entry?.path();
                if path.is_dir() {
                    visit(&path, count_files, admit_files)?;
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_owned();
                    if name.ends_with("_tests.rs") || name == "tests.rs" {
                        continue;
                    }
                    let text = fs_err::read_to_string(&path)?;
                    if text.contains("count_admission(") {
                        count_files.insert(name.clone());
                    }
                    if text.contains("admit_turn(") {
                        admit_files.insert(name);
                    }
                }
            }
            Ok(())
        }
        visit(&src_dir, &mut count_files, &mut admit_files)?;
        assert_eq!(
            count_files,
            BTreeSet::from(["agent.rs".to_owned()]),
            "count_admission must live strictly inside Agent::admit_turn in agent.rs"
        );
        let agent_src = fs_err::read_to_string(src_dir.join("agent.rs"))?;
        let count_calls = agent_src.matches("self.count_admission(").count();
        assert_eq!(
            count_calls, 1,
            "agent.rs must call self.count_admission(...) in exactly ONE place (Agent::admit_turn)"
        );
        assert_eq!(
            admit_files,
            BTreeSet::from(["action.rs".to_owned(), "agent.rs".to_owned()]),
            "every turn admission path must route through Agent::admit_turn"
        );
    }

    // 8. Persistent thread interrupted by Stop All while running an external
    //    turn: `Action::ResumeAll` refuses if share was revoked (never falling
    //    back to a `Caller::User` tick), and preserves `Caller::ExternalTeam`
    //    when still authorized!
    {
        let (root, core) = crate::session_tests::core()?;
        let tid_rev = Uuid::new_v4().to_string();
        let share_rev = {
            let mut store = core.state.store.lock();
            store.create(
                &tid_rev,
                "Persistent StopAll Revoked",
                workspace(root.path()),
            )?;
            let mut t = store.thread(&tid_rev)?;
            t.persistent = Some(crate::model::Persistence {
                tick_secs: 3600,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            store.save_thread(&t)?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_rev.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        let orig_rev = {
            let mut store = core.state.store.lock();
            let (m, _) = store.enqueue_request(
                &tid_rev,
                "Persistent external hit by Stop All".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_rev.id.clone(),
                    request_id: "ext-persist-stopall".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid_rev, Some(&m.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_rev,
                "item": {"type": "message", "id": m.id, "role": "user", "content": [{"type": "input_text", "text": m.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_rev, "status": "running", "turn": true}),
            )?;
            let mut t = store.thread(&tid_rev)?;
            t.interrupted_by_all = true;
            t.stopped_by_all = true;
            t.queue_paused = true;
            store.save_thread(&t)?;
            store.event(&json!({"kind": "status", "threadId": tid_rev, "status": "idle"}))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.revoke_share(&share_rev.id)?;
            m
        };
        let _ = crate::action::dispatch(&core, Actor::User, Action::ResumeAll).await?;
        assert_eq!(core.state.agent.admissions(&tid_rev), 0);
        {
            let store = core.state.store.lock();
            assert_eq!(
                store.request_status(&tid_rev, &orig_rev.id)?["outcome"],
                "canceled",
                "ResumeAll on revoked Stop-All persistent external thread must cancel it"
            );
            assert!(store.carried_external_team_caller(&tid_rev)?.is_none());
            // Thread stays paused (no Caller::User tick scheduled to resume revoked work)!
            let t_after = store.thread(&tid_rev)?;
            assert!(t_after.queue_paused);
            assert!(t_after.sleep.is_none());
            assert_eq!(user_version(&store)?, 2);
        }

        // Authorized persistent Stop-All + `Action::ResumeAll` MUST enqueue
        // recovery WITH `Caller::ExternalTeam` (NOT fall back to Caller::User)!
        let tid_auth = Uuid::new_v4().to_string();
        let share_auth = {
            let mut store = core.state.store.lock();
            store.create(
                &tid_auth,
                "Persistent StopAll Authorized",
                workspace(root.path()),
            )?;
            let mut t = store.thread(&tid_auth)?;
            t.persistent = Some(crate::model::Persistence {
                tick_secs: 3600,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            store.save_thread(&t)?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_auth.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (m, _) = store.enqueue_request(
                &tid_auth,
                "Authorized persistent external hit by Stop All".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_auth.id.clone(),
                    request_id: "ext-persist-stopall-auth".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid_auth, Some(&m.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_auth,
                "item": {"type": "message", "id": m.id, "role": "user", "content": [{"type": "input_text", "text": m.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_auth, "status": "running", "turn": true}),
            )?;
            let mut t = store.thread(&tid_auth)?;
            t.interrupted_by_all = true;
            t.stopped_by_all = true;
            t.queue_paused = true;
            store.save_thread(&t)?;
            store.event(&json!({"kind": "status", "threadId": tid_auth, "status": "idle"}))?;
            assert!(store.carried_external_team_caller(&tid_auth)?.is_some());
            store.mark_interrupted_for_recovery(&tid_auth)?;
            let (resumed, _) = store.enqueue_resume(&tid_auth, Uuid::new_v4().to_string())?;
            let resumed_meta = store
                .external_team_caller_for_request(&tid_auth, &resumed.id)?
                .expect(
                    "authorized persistent Stop-All recovery must preserve Caller::ExternalTeam",
                );
            assert_eq!(resumed_meta.caller.share_id, share_auth.id);
        }

        // Personal memory consent:
        // (a) Enqueue refuses when thread already consumed unshared memory.
        // (b) Admission (`authorize_external_team_request`) ALSO refuses when
        //     an intervening owner turn injects unshared memory AFTER enqueue!
        let mem_tid = Uuid::new_v4().to_string();
        let mem_share = {
            let mut store = core.state.store.lock();
            store.create(&mem_tid, "Memory Exposed Thread", workspace(root.path()))?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: mem_tid.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (queued_before_mem, _) = store.enqueue_request(
                &mem_tid,
                "Queued before owner injects memory".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: mem_share.id.clone(),
                    request_id: "ext-mem-race".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            let t = store.thread(&mem_tid)?;
            let _ = store.mark_memory_exposed(&t)?;
            assert!(
                !crate::team_sharing::authorize_external_team_request(
                    root.path(),
                    &TeamSharingConfig::default(),
                    &mut store,
                    &mem_tid,
                    &queued_before_mem.id,
                )?,
                "admission must refuse queued external request after intervening owner turn injects unshared memory"
            );
            assert_eq!(
                store.request_status(&mem_tid, &queued_before_mem.id)?["outcome"],
                "canceled"
            );
            assert!(
                crate::team_sharing::preflight_share_thread_with_store(&store, &t).is_err(),
                "thread with unconsented consumed memory must refuse team sharing"
            );
            assert!(
                store
                    .enqueue_request(
                        &mem_tid,
                        "External ask on memory thread".into(),
                        Vec::new(),
                        Vec::new(),
                        Caller::ExternalTeam {
                            peer_id: "peer-1".into(),
                            share_id: mem_share.id.clone(),
                            request_id: "ext-mem".into(),
                            email: None,
                            company_domain: None,
                            verified_org: true,
                        },
                        None,
                    )
                    .is_err()
            );
            store.set_memory_shared(&mem_tid, true)?;
            assert!(crate::team_sharing::preflight_share_thread_with_store(&store, &t).is_ok());
        }

        // Archive export & restore quiesce resumable `externalTeamCaller` rows
        // AND strip their queued messages from `details.queued` so neither
        // schema-4 archives nor restored stores can execute external work!
        let arch_tid = Uuid::new_v4().to_string();
        let (raw_manifest, queued_ext_id) = {
            let mut store = core.state.store.lock();
            store.create(
                &arch_tid,
                "Archived StopAll External",
                workspace(root.path()),
            )?;
            let (m, _) = store.enqueue_request(
                &arch_tid,
                "External hit by Stop All before archive".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-arch".into(),
                    request_id: "ext-arch".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&arch_tid, Some(&m.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": arch_tid,
                "item": {"type": "message", "id": m.id, "role": "user", "content": [{"type": "input_text", "text": m.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": arch_tid, "status": "running", "turn": true}),
            )?;
            let mut t = store.thread(&arch_tid)?;
            t.interrupted_by_all = true;
            t.stopped_by_all = true;
            t.queue_paused = true;
            store.save_thread(&t)?;
            store.event(&json!({"kind": "status", "threadId": arch_tid, "status": "idle"}))?;
            let (qext, _) = store.enqueue_request(
                &arch_tid,
                "Queued external message before archive".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-arch".into(),
                    request_id: "ext-arch-queued".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            let mut manifest = store.manifest(&arch_tid)?;
            assert_eq!(manifest["details"]["requests"][0]["outcome"], "canceled");
            assert_eq!(manifest["details"]["requests"][1]["outcome"], "canceled");
            assert_eq!(
                manifest["details"]["queued"].as_array().map(Vec::len),
                Some(0),
                "exported archive must strip queued external messages from details.queued"
            );
            assert_eq!(manifest["details"]["thread"]["interruptedByAll"], false);
            manifest["details"]["requests"][0]["outcome"] = json!("stopped");
            manifest["details"]["thread"]["interruptedByAll"] = json!(true);
            manifest["details"]["thread"]["status"] = json!("disconnected");
            manifest["details"]["queued"] = json!([serde_json::to_value(&qext)?]);
            (manifest, qext.id)
        };
        let arch_dir = tempfile::tempdir()?;
        let manifest_path = arch_dir.path().join("manifest.json");
        fs_err::write(&manifest_path, serde_json::to_vec(&raw_manifest)?)?;
        let restore_root = tempfile::tempdir()?;
        let mut restored_store = Store::open(restore_root.path())?;
        let restored = restored_store.restore_archive(&manifest_path)?;
        assert!(!restored.interrupted_by_all);
        assert!(
            restored_store
                .queued(Some(&arch_tid))?
                .iter()
                .all(|m| m.id != queued_ext_id),
            "restore_archive must strip queued messages belonging to quiesced external requests"
        );
        assert!(
            restored_store
                .enqueue_resume(&arch_tid, Uuid::new_v4().to_string())
                .is_err(),
            "restored archive with externalTeamCaller must NOT be resumable"
        );
        assert_eq!(user_version(&restored_store)?, 2);

        // 9a. Queued prompt link expansion (`message::queued_prompt` called
        //     while the external request is in `queued_messages.state = 'sending'`
        //     and `requests.state = 'queued'`) MUST enforce external read scope
        //     and refuse expanding links to unrelated unshared threads!
        let unshared_link_tid = Uuid::new_v4().to_string();
        let link_shared_tid = Uuid::new_v4().to_string();
        {
            let mut store = core.state.store.lock();
            store.create(
                &unshared_link_tid,
                "Unshared Secret Thread",
                workspace(root.path()),
            )?;
            store.event(&json!({
                "kind": "item",
                "threadId": unshared_link_tid,
                "item": {
                    "id": "u-1",
                    "threadId": unshared_link_tid,
                    "kind": "user",
                    "state": "complete",
                    "text": "SECRET_UNSHARED_ITEM_TEXT"
                }
            }))?;
            store.create(
                &link_shared_tid,
                "Shared Link Target",
                workspace(root.path()),
            )?;
            let mut t = store.thread(&link_shared_tid)?;
            t.draft = "OWNER_DRAFT_SECRET".into();
            store.save_thread(&t)?;
            // Use the real `update_instructions` and `set_scratchpad` mutations
            // so `journal` rows (e.g. `settings` entries with `instructions`) are
            // recorded just as in production and must be redacted too!
            store.update_instructions(
                &link_shared_tid,
                "",
                None,
                Some("OWNER_INSTR_SECRET"),
                None,
            )?;
            store.set_scratchpad(&link_shared_tid, "OWNER_SCRATCH_SECRET", 0)?;
            let (msg, _) = store.enqueue_request(
                &link_shared_tid,
                format!("Read this [secret](item:{unshared_link_tid}/u-1)"),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: "share-link".into(),
                    request_id: "ext-link-expand".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            let claimed = store
                .claim_queued(&link_shared_tid, Some(&msg.id))?
                .expect("claimed external message");
            // Request is still `queued`, message is `sending`: external scope MUST ALREADY apply!
            assert!(
                store.is_running_external_team_turn(&link_shared_tid)?,
                "sending external request must activate external read scope before modelItem"
            );
            let expanded = crate::message::queued_prompt(&store, &claimed)?;
            assert!(
                !expanded.contains("SECRET_UNSHARED_ITEM_TEXT"),
                "queued_prompt expanded unshared item link during sending external request: {expanded}"
            );
            // Now enter the active turn so `workflow::execute(..., "details")` runs
            // the full live `active_turn` path against `link_shared_tid` itself!
            store.event(&json!({
                "kind": "modelItem",
                "threadId": link_shared_tid,
                "item": {"type": "message", "id": msg.id, "role": "user", "content": [{"type": "input_text", "text": msg.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": link_shared_tid, "status": "running", "turn": true}),
            )?;
        }

        // 9b. `read_thread(view=records)` (`workflow::execute(..., "details")`)
        //     on the shared thread ITSELF (`id == caller`) during an external
        //     turn MUST redact owner-only fields (`draft`, `instructions`,
        //     `instructionsFile`, `scratchpad`, `scratchpadRevision`, `cwd`)!
        let self_records = crate::workflow::execute(
            &core,
            &link_shared_tid,
            "details",
            json!({"view": "records"}),
            true,
        )
        .await?;
        let self_json = serde_json::to_string(&self_records)?;
        assert!(!self_json.contains("OWNER_DRAFT_SECRET"), "{self_json}");
        assert!(!self_json.contains("OWNER_INSTR_SECRET"), "{self_json}");
        assert!(!self_json.contains("OWNER_SCRATCH_SECRET"), "{self_json}");
        assert!(
            !self_json.contains(&root.path().display().to_string()),
            "owner workspace path leaked in external read_thread(records): {self_json}"
        );
        assert!(self_records["thread"].get("draft").is_none());
        assert!(self_records["thread"].get("instructions").is_none());
        assert!(self_records["thread"].get("scratchpad").is_none());
        assert!(self_records["thread"].get("cwd").is_none());
        assert_eq!(self_records["workspaces"], json!([]));

        core.state.agent.shutdown();
    }

    // 10. Failure -> armed recovery timer -> revocation -> due tick:
    //     revoking a failed persistent external turn MUST disarm `sleep`,
    //     pause the queue, drop `user_version` to 2, and cause
    //     `wake_requests_due` to return 0 messages (never starting a Caller::User tick)!
    {
        let (root, core) = crate::session_tests::core()?;
        let tid_tick_rev = Uuid::new_v4().to_string();
        let share_tick_rev = {
            let mut store = core.state.store.lock();
            store.create(
                &tid_tick_rev,
                "Failed Persistent Timer Revoke",
                workspace(root.path()),
            )?;
            let mut t = store.thread(&tid_tick_rev)?;
            t.persistent = Some(crate::model::Persistence {
                tick_secs: 60,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            store.save_thread(&t)?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_tick_rev.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?
        };
        {
            let mut store = core.state.store.lock();
            let (ext_f, _) = store.enqueue_request(
                &tid_tick_rev,
                "Persistent external that fails".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_tick_rev.id.clone(),
                    request_id: "ext-fail-timer".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid_tick_rev, Some(&ext_f.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_tick_rev,
                "item": {"type": "message", "id": ext_f.id, "role": "user", "content": [{"type": "input_text", "text": ext_f.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_tick_rev, "status": "running", "turn": true}),
            )?;
            store
                .event(&json!({"kind": "status", "threadId": tid_tick_rev, "status": "failed"}))?;
            let mut failed_t = store.thread(&tid_tick_rev)?;
            if failed_t.sleep.is_none() {
                store.arm_tick(&mut failed_t)?;
                store.save_thread(&failed_t)?;
            }
            assert!(
                store.thread(&tid_tick_rev)?.sleep.is_some(),
                "sanity check: failed persistent thread must have armed recovery timer"
            );
            assert_eq!(user_version(&store)?, 10);
            let _ = crate::team_sharing::revoke_share_and_cancel_requests(
                root.path(),
                &mut store,
                &share_tick_rev.id,
            )?;
            let after_rev = store.thread(&tid_tick_rev)?;
            assert!(
                after_rev.sleep.is_none(),
                "revocation must disarm the recovery timer"
            );
            assert!(
                after_rev.queue_paused,
                "revocation must pause a persistent thread after clearing its recovery timer"
            );
            assert_eq!(user_version(&store)?, 2);
            let due = store.wake_requests_due("2099-01-01T00:00:00Z")?;
            assert!(
                due.iter().all(|(t, _)| t.id != tid_tick_rev),
                "wake_requests_due must NOT wake a revoked persistent external thread as Caller::User"
            );

            // 10b. Running persistent external turn -> revoke WHILE RUNNING
            //      (no armed sleep yet) -> subsequent `Status::Idle` -> MUST NOT
            //      arm a `Caller::User` tick over the revoked external history!
            let tid_run_rev = Uuid::new_v4().to_string();
            store.create(
                &tid_run_rev,
                "Running Persistent Revoke Then Idle",
                workspace(root.path()),
            )?;
            let mut rt = store.thread(&tid_run_rev)?;
            rt.persistent = Some(crate::model::Persistence {
                tick_secs: 60,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            store.save_thread(&rt)?;
            let mut db = TeamSharingDb::open(root.path(), &store.host)?;
            let share_run_rev = db.upsert_share(UpsertShareInput {
                id: None,
                target_kind: ShareTargetKind::Thread,
                target_id: tid_run_rev.clone(),
                host_ids: vec![store.host.clone()],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Write,
                writes_paused: false,
                acl: Vec::new(),
            })?;
            let (ext_r, _) = store.enqueue_request(
                &tid_run_rev,
                "Running persistent external".into(),
                Vec::new(),
                Vec::new(),
                Caller::ExternalTeam {
                    peer_id: "peer-1".into(),
                    share_id: share_run_rev.id.clone(),
                    request_id: "ext-run-revoke-idle".into(),
                    email: None,
                    company_domain: None,
                    verified_org: true,
                },
                None,
            )?;
            store.claim_queued(&tid_run_rev, Some(&ext_r.id))?;
            store.event(&json!({
                "kind": "modelItem",
                "threadId": tid_run_rev,
                "item": {"type": "message", "id": ext_r.id, "role": "user", "content": [{"type": "input_text", "text": ext_r.prompt}]}
            }))?;
            store.event(
                &json!({"kind": "status", "threadId": tid_run_rev, "status": "running", "turn": true}),
            )?;
            assert!(store.thread(&tid_run_rev)?.sleep.is_none());
            let _ = crate::team_sharing::revoke_share_and_cancel_requests(
                root.path(),
                &mut store,
                &share_run_rev.id,
            )?;
            assert!(
                store.thread(&tid_run_rev)?.queue_paused,
                "revoking a running persistent external turn must pause the queue"
            );
            store.event(&json!({"kind": "status", "threadId": tid_run_rev, "status": "idle"}))?;
            let after_idle = store.thread(&tid_run_rev)?;
            assert!(
                after_idle.sleep.is_none(),
                "Idle after mid-turn external revocation must NOT arm a Caller::User tick"
            );
            assert!(after_idle.queue_paused);
            assert_eq!(user_version(&store)?, 2);
            let due2 = store.wake_requests_due("2099-01-01T00:00:00Z")?;
            assert!(
                due2.iter().all(|(t, _)| t.id != tid_run_rev),
                "wake_requests_due must NOT restart revoked running persistent external turn"
            );
        }

        core.state.agent.shutdown();
    }

    Ok(())
}

#[tokio::test]
async fn deny_by_default_external_projection_covers_all_item_and_journal_kinds_and_remote_reads()
-> Result<()> {
    use crate::model::ItemKind;
    use crate::records::ThreadView;
    use crate::team_sharing::{
        EXTERNAL_TEAM_ALLOWED_ITEM_KINDS, EXTERNAL_TEAM_ALLOWED_JOURNAL_KINDS,
        project_external_item, project_external_journal_entry,
    };

    // 1. Exhaustive ItemKind coverage: an exhaustive match ensures any newly
    //    added `ItemKind` variant forces this test to verify its handling, and
    //    every non-allowlisted or unknown kind MUST produce `None`.
    let all_item_kinds = [
        ItemKind::System,
        ItemKind::User,
        ItemKind::Peer,
        ItemKind::Assistant,
        ItemKind::Reasoning,
        ItemKind::Tool,
        ItemKind::Error,
        ItemKind::Approval,
        ItemKind::Question,
        ItemKind::Compaction,
    ];
    for kind in all_item_kinds {
        // Compile-time exhaustiveness guard over every `ItemKind` variant.
        let expect_allowed = match kind {
            ItemKind::User | ItemKind::Assistant => true,
            ItemKind::System
            | ItemKind::Peer
            | ItemKind::Reasoning
            | ItemKind::Tool
            | ItemKind::Error
            | ItemKind::Approval
            | ItemKind::Question
            | ItemKind::Compaction => false,
        };
        let kind_str = serde_json::to_value(kind)?.as_str().unwrap().to_owned();
        let raw = json!({
            "id": "i-1",
            "seq": 42,
            "kind": kind_str,
            "text": "body",
            "at": "2026-12-16T00:00:00Z",
            "state": "complete",
            "from": "external:peer-1",
            "tool": {"name": "bash", "output": "LEAK_TOOL_OUTPUT"},
            "cwd": "/secret/owner/path",
            "extraUnknownField": "LEAK_EXTRA"
        });
        let projected = project_external_item(&raw);
        assert_eq!(
            projected.is_some(),
            expect_allowed,
            "ItemKind::{kind:?} ({kind_str}) allowlist mismatch"
        );
        if let Some(out) = projected {
            assert!(EXTERNAL_TEAM_ALLOWED_ITEM_KINDS.contains(&kind_str.as_str()));
            let obj = out.as_object().expect("projected item object");
            assert!(obj.get("tool").is_none());
            assert!(obj.get("cwd").is_none());
            assert!(obj.get("extraUnknownField").is_none());
        }
    }
    // Scheduled user notices (ticks / restarts) and unknown future kinds MUST drop!
    assert!(
        project_external_item(&json!({
            "id": "sched-1",
            "kind": "user",
            "scheduled": true,
            "text": "Restart notice"
        }))
        .is_none()
    );
    assert!(
        project_external_item(&json!({
            "id": "future-1",
            "kind": "future_unknown_item_kind",
            "text": "secret"
        }))
        .is_none()
    );

    // 2. Journal-kind coverage: known core journal kinds (plus synthetic
    //    unknown kinds) pass through the single projector; only explicit
    //    allowlisted kinds pass and `data` is NEVER emitted.
    let tested_journal_kinds = [
        "settings",
        "created",
        "worktree",
        "workspace",
        "setup",
        "memory_choice",
        "memory_sharing",
        "memory_exposure",
        "kill",
        "stop_all",
        "commit",
        "git",
        "forked",
        "delivery_error",
        "acknowledged",
        "note",
        "probe",
        "spawn",
        "warp",
        "failed",
        "imported",
        "moved",
        "resolved",
        "plan_delegated",
        "alert_dismissed",
        "milestone",
        "plan",
        "brief",
        "request_settled",
        "future_unknown_journal_kind",
    ];
    for kind in tested_journal_kinds {
        let raw = json!({
            "id": 7,
            "at": "2026-12-16T00:00:00Z",
            "kind": kind,
            "text": format!("entry:{kind}"),
            "data": {"cwd": "/secret/owner/path", "instructions": "LEAK_INSTR"}
        });
        let projected = project_external_journal_entry(&raw);
        let expect_allowed = EXTERNAL_TEAM_ALLOWED_JOURNAL_KINDS.contains(&kind);
        assert_eq!(
            projected.is_some(),
            expect_allowed,
            "journal kind `{kind}` allowlist mismatch"
        );
        if let Some(out) = projected {
            assert!(out.get("data").is_none(), "journal `data` must never leak");
        }
    }

    // 3. Property-style canary non-leak check across ALL THREE `read_thread`
    //    views (`records`, `state`, `transcript`), for BOTH local reads AND
    //    remote peer descendant reads (current & pre-Team daemon payloads),
    //    plus rejection of non-empty external `skills` and `attachments`!
    let (root, core) = crate::session_tests::core()?;
    let cwd_canary = root.path().join("OWNER_CWD_CANARY_PATH");
    fs_err::create_dir_all(&cwd_canary)?;
    let cwd_canary_str = cwd_canary.to_string_lossy().into_owned();
    let instr_canary = "OWNER_INSTR_CANARY_9841";
    let scratch_canary = "OWNER_SCRATCH_CANARY_7319";
    let draft_canary = "OWNER_DRAFT_CANARY_5512";
    let tool_canary = "OWNER_TOOL_OUT_CANARY_4402";
    let reasoning_canary = "OWNER_REASONING_CANARY_8821";
    let all_canaries = [
        cwd_canary_str.as_str(),
        "OWNER_CWD_CANARY_PATH",
        instr_canary,
        scratch_canary,
        draft_canary,
        tool_canary,
        reasoning_canary,
    ];

    let tid = Uuid::new_v4().to_string();
    let child_tid = Uuid::new_v4().to_string();
    let remote_child_tid = Uuid::new_v4().to_string();
    let remote_child_brief_id = {
        let mut store = core.state.store.lock();
        store.create(&tid, "Fixture Shared Thread", workspace(&cwd_canary))?;
        store.create(&child_tid, "Fixture Child Thread", workspace(&cwd_canary))?;
        store.create(
            &remote_child_tid,
            "Remote Linked Host Child",
            workspace(&cwd_canary),
        )?;
        let mut child = store.thread(&child_tid)?;
        child.parent = Some(tid.clone());
        store.save_thread(&child)?;
        let mut remote_child = store.thread(&remote_child_tid)?;
        remote_child.parent = Some(tid.clone());
        remote_child.host = "other-linked-host".into();
        store.save_thread(&remote_child)?;
        let rcb = store.create_brief(
            &remote_child_tid,
            json!({
                "title": "Remote Host Brief",
                "summary": "unverified consent",
                "text": "must not cross hosts without consent verification"
            }),
        )?;
        let rcb_id = rcb["id"].as_str().unwrap().to_owned();

        // Reject non-empty `skills` or `attachments` on `Caller::ExternalTeam`!
        let skill_err = store.enqueue_request(
            &tid,
            "Read owner file via skill".into(),
            vec![crate::model::Skill {
                name: "leak".into(),
                path: cwd_canary.join("secret.txt").to_string_lossy().into_owned(),
                description: "attempt".into(),
            }],
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: "share-canary".into(),
                request_id: "ext-skill-reject".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        );
        assert!(
            skill_err.is_err(),
            "external request with local skill path MUST be refused"
        );
        let attach_err = store.enqueue_request(
            &tid,
            "Read owner image via attachment".into(),
            Vec::new(),
            vec![crate::model::Attachment {
                path: cwd_canary.join("secret.png").to_string_lossy().into_owned(),
                name: "secret.png".into(),
                media_type: "image/png".into(),
            }],
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: "share-canary".into(),
                request_id: "ext-attach-reject".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        );
        assert!(
            attach_err.is_err(),
            "external request with local attachment path MUST be refused"
        );

        // Populate every owner-private surface on `tid`!
        let mut t = store.thread(&tid)?;
        t.draft = draft_canary.into();
        store.save_thread(&t)?;
        store.update_instructions(&tid, "", None, Some(instr_canary), None)?;
        store.set_scratchpad(&tid, scratch_canary, 0)?;
        store.journal(
            &tid,
            "worktree",
            &format!("worktree at {cwd_canary_str}"),
            json!({"cwd": cwd_canary_str}),
        )?;
        store.journal(
            &tid,
            "workspace",
            &format!("switched to {cwd_canary_str}"),
            json!({"cwd": cwd_canary_str}),
        )?;
        store.journal(
            &tid,
            "milestone",
            "Safe shared milestone",
            json!({"cwd": cwd_canary_str}),
        )?;
        // Create a REAL brief (`artifacts`) and a REAL milestone (`milestones`,
        // carrying a canary in `evidence`!) to verify both appear in external
        // Records reads while `evidence` and all canaries are stripped!
        let _ = store.create_brief(
            &tid,
            json!({
                "title": "Real Shared Brief",
                "summary": "Visible summary",
                "text": "Visible brief body"
            }),
        )?;
        let _ = store.record_milestone(
            &tid,
            &json!({
                "revision": 0,
                "title": "Real Shared Milestone",
                "kind": "feature",
                "state": "completed",
                "area": "team",
                "evidence": [format!("{cwd_canary_str}/private-file.rs")]
            }),
        )?;

        // Populate transcript items of both allowed and disallowed kinds!
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {"id": "it-user", "threadId": tid, "kind": "user", "state": "complete", "text": "Hello teammate"}
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {"id": "it-asst", "threadId": tid, "kind": "assistant", "state": "complete", "text": "Safe assistant reply"}
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {"id": "it-tool", "threadId": tid, "kind": "tool", "state": "complete", "text": format!("{tool_canary} {cwd_canary_str}")}
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": tid,
            "item": {"id": "it-reason", "threadId": tid, "kind": "reasoning", "state": "complete", "text": reasoning_canary}
        }))?;

        // Start active external turn on `tid` whose prompt tries to expand
        // links to BOTH an eligible child thread (`cwd` leak) AND hidden item!
        let (ext_msg, _) = store.enqueue_request(
            &tid,
            format!("Inspect [child](thread:{child_tid}) and [hidden](item:{tid}/it-reason)"),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: "share-canary".into(),
                request_id: "ext-canary".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        let claimed_ext = store
            .claim_queued(&tid, Some(&ext_msg.id))?
            .expect("claimed ext");
        let rendered_prompt = crate::message::queued_prompt(&store, &claimed_ext)?;
        assert!(rendered_prompt.starts_with("External team request "));
        for canary in &all_canaries {
            assert!(
                !rendered_prompt.contains(canary),
                "external queued_prompt leaked canary `{canary}` via link expansion: {rendered_prompt}"
            );
        }
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": ext_msg.id, "role": "user", "content": [{"type": "input_text", "text": ext_msg.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        // Remote descendant (`host != store.host`) MUST be excluded from
        // external read scope (both transcript and brief reads across hosts)!
        assert!(
            !store
                .external_team_readable_threads(&tid)?
                .contains(&remote_child_tid),
            "remote descendant without local memory-consent records must be excluded"
        );
        assert!(crate::modules::allow_thread_read(&store, &tid, &remote_child_tid).is_err());
        rcb_id
    };
    assert!(
        crate::workflow::execute(
            &core,
            &tid,
            "details",
            json!({"id": remote_child_tid, "view": "transcript"}),
            true,
        )
        .await
        .is_err(),
        "external turn must NOT read transcript of remote-host descendant"
    );
    assert!(
        briefs::read_for(&core, Some(&tid), json!({"id": remote_child_brief_id}))
            .await
            .is_err(),
        "external turn must NOT read brief of remote-host descendant"
    );

    // Check ALL THREE local views (`records`, `state`, `transcript`)!
    for view_name in ["records", "state", "transcript"] {
        let resp =
            crate::workflow::execute(&core, &tid, "details", json!({"view": view_name}), true)
                .await?;
        let text = serde_json::to_string(&resp)?;
        for canary in &all_canaries {
            assert!(
                !text.contains(canary),
                "local read_thread(view={view_name}) leaked canary `{canary}`: {text}"
            );
        }
        if view_name == "records" {
            let artifacts = resp["artifacts"].as_array().expect("artifacts array");
            assert!(
                artifacts.iter().any(|a| a["title"] == "Real Shared Brief"),
                "external records must project real briefs under `artifacts`: {text}"
            );
            let milestones = resp["milestones"].as_array().expect("milestones array");
            assert!(
                milestones
                    .iter()
                    .any(|m| m["title"] == "Real Shared Milestone" && m.get("evidence").is_none()),
                "external records must project real milestones without `evidence`: {text}"
            );
            let journal = resp["journal"].as_array().expect("journal array");
            assert!(
                journal
                    .iter()
                    .any(|j| j["kind"] == "milestone" && j["text"] == "Safe shared milestone")
            );
            assert!(journal.iter().all(|j| j.get("data").is_none()));
        }
        if view_name == "transcript" {
            let items = resp["items"].as_array().expect("items array");
            assert!(items.iter().any(|i| i["text"] == "Safe assistant reply"));
            assert!(items.iter().all(|i| {
                EXTERNAL_TEAM_ALLOWED_ITEM_KINDS.contains(&i["kind"].as_str().unwrap_or(""))
            }));
        }
    }

    // Check remote descendant replies (`workflow::filter_remote_read_reply`)
    // simulating BOTH a current remote peer AND a pre-Team remote peer that
    // returned full unredacted thread/journal/workspaces/tool payloads!
    for peer_supports_flags in [true, false] {
        let mut remote_records = json!({
            "thread": {
                "id": child_tid,
                "title": "Fixture Child Thread",
                "status": "idle",
                "placement": "active",
                "flags": [],
                "cwd": cwd_canary_str,
                "draft": draft_canary,
                "instructions": instr_canary,
                "scratchpad": scratch_canary
            },
            "workspaces": [{"cwd": cwd_canary_str}],
            "prs": [{"url": "https://github.com/private/repo/pull/1"}],
            "journal": [
                {"id": 1, "kind": "created", "text": "Created", "data": {"cwd": cwd_canary_str}},
                {"id": 2, "kind": "settings", "text": format!("instructions: {instr_canary}"), "data": {"instructions": instr_canary}},
                {"id": 3, "kind": "milestone", "text": "Remote safe milestone", "data": {"cwd": cwd_canary_str}}
            ],
            "artifacts": [
                {"id": "art-1", "kind": "brief", "title": "Remote Brief", "summary": "ok", "text": "body", "trashed": false},
                {"id": "art-trash", "kind": "brief", "title": instr_canary, "trashed": true}
            ],
            "milestones": [
                {"id": "m-1", "title": "Remote Milestone", "kind": "feature", "state": "completed", "area": "team", "revision": 1, "evidence": [cwd_canary_str]}
            ],
            "needsHuman": [],
            "resolvedNeeds": []
        });
        let mut remote_transcript = json!({
            "threadId": child_tid,
            "before": null,
            "threadFlags": [],
            "items": [
                {"id": "r1", "seq": 1, "kind": "assistant", "text": "Remote reply", "state": "complete"},
                {"id": "r2", "seq": 2, "kind": "tool", "text": tool_canary, "state": "complete"}
            ]
        });
        let mut remote_state = json!({
            "threadId": child_tid,
            "title": "Fixture Child Thread",
            "status": "idle",
            "placement": "active",
            "flags": [],
            "activeTurn": false,
            "queuePaused": false,
            "blockedOnQuestion": false,
            "compacting": false,
            "children": [],
            "queued": [{"prompt": instr_canary}],
            "pendingQuestion": {"question": scratch_canary}
        });
        let store = core.state.store.lock();
        crate::workflow::filter_remote_read_reply(
            &store,
            &tid,
            &child_tid,
            ThreadView::Records,
            peer_supports_flags,
            &mut remote_records,
        )?;
        crate::workflow::filter_remote_read_reply(
            &store,
            &tid,
            &child_tid,
            ThreadView::Transcript,
            peer_supports_flags,
            &mut remote_transcript,
        )?;
        crate::workflow::filter_remote_read_reply(
            &store,
            &tid,
            &child_tid,
            ThreadView::State,
            peer_supports_flags,
            &mut remote_state,
        )?;
        assert_eq!(
            remote_records["artifacts"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(remote_records["artifacts"][0]["title"], "Remote Brief");
        assert_eq!(
            remote_records["milestones"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(remote_records["milestones"][0]["title"], "Remote Milestone");
        assert!(remote_records["milestones"][0].get("evidence").is_none());
        for (label, val) in [
            ("remote_records", &remote_records),
            ("remote_transcript", &remote_transcript),
            ("remote_state", &remote_state),
        ] {
            let text = serde_json::to_string(val)?;
            for canary in &all_canaries {
                assert!(
                    !text.contains(canary),
                    "{label} (peer_supports_flags={peer_supports_flags}) leaked canary `{canary}`: {text}"
                );
            }
        }
    }

    core.state.agent.shutdown();
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn risky_git_config_blocks_include_hooks_ssh_and_cross_checkout_and_skips_repo_urls()
-> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let git_bin = "git";
    if let Some(repo_a_env) = std::env::var_os("RIVER_PILOT_TEST_RISKY_CROSS_A") {
        let repo_a = std::path::PathBuf::from(repo_a_env);
        let repo_b =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_RISKY_CROSS_B").unwrap());
        let repo_b_link = std::path::PathBuf::from(
            std::env::var_os("RIVER_PILOT_TEST_RISKY_CROSS_B_LINK").unwrap(),
        );
        let subdir_repo = std::path::PathBuf::from(
            std::env::var_os("RIVER_PILOT_TEST_RISKY_SUBDIR_REPO").unwrap(),
        );
        let seed_profile = std::path::PathBuf::from(
            std::env::var_os("RIVER_PILOT_TEST_RISKY_SEED_PROFILE").unwrap(),
        );
        let gh_marker =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_RISKY_MARKER").unwrap());
        // Seed through real startup path (`State::new` -> `seed_sandboxed_workspaces_from_conn`)
        // to prove symlink alias `/repo-b-link` AND shared subdirectory `/subdir-repo/src`
        // survive startup seeding!
        let seed_core = crate::projector_tests::core(&seed_profile)?;

        // Inherited `GIT_CONFIG_PARAMETERS` targeting shared checkout B must be
        // seen by `checkout_risky_git_config_reason` (not wiped before inspection).
        if std::env::var_os("RIVER_PILOT_TEST_EXPECT_ENV_PARAMS_RISKY").is_some() {
            let reason = crate::git::checkout_risky_git_config_reason(&repo_a, false)
                .await
                .expect("inherited GIT_CONFIG_PARAMETERS referencing shared checkout B must be flagged risky");
            assert!(reason.contains("core.sshCommand"), "{reason}");
            seed_core.state.agent.shutdown();
            return Ok(());
        }

        // Unshared checkout A with normal `$HOME` SSH command AND unshared
        // `.husky` hooksPath stay ALLOWED even while other workspaces are shared.
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "core.sshCommand", "ssh -i $HOME/.ssh/id_work"])
                .current_dir(&repo_a)
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "core.hooksPath", ".husky"])
                .current_dir(&repo_a)
                .status()?
                .success()
        );
        assert!(
            crate::git::checkout_risky_git_config_reason(&repo_a, false)
                .await
                .is_none(),
            "unshared repo with $HOME sshCommand and .husky must stay allowed when another workspace is shared"
        );
        for k in ["core.sshCommand", "core.hooksPath"] {
            assert!(
                std::process::Command::new(git_bin)
                    .args(["config", "--unset", k])
                    .current_dir(&repo_a)
                    .status()?
                    .success()
            );
        }

        // Metadata-only absolute paths inside shared repo B's `.git/` MUST remain allowed!
        let git_local_cfg = repo_b.join(".git/local.cfg");
        fs_err::write(&git_local_cfg, "[user]\n\tname = tester\n")?;
        for (k, v) in [
            ("include.path", git_local_cfg.to_string_lossy().into_owned()),
            (
                "core.hooksPath",
                repo_b.join(".git/hooks").to_string_lossy().into_owned(),
            ),
        ] {
            assert!(
                std::process::Command::new(git_bin)
                    .args(["config", k, &v])
                    .current_dir(&repo_b)
                    .status()?
                    .success()
            );
        }
        assert!(
            crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_b, false, Ok(()))
                .await
                .is_none(),
            "Git metadata paths inside shared repo `.git/` must stay exempt from substring rejection"
        );
        // Conversely, a nested `../sub/.git/cfg` (resolved from `.git/config`
        // into the shared worktree `sub/.git/cfg`) is NOT this checkout's Git
        // metadata (`git_dir`/`common_dir`) and MUST still be flagged risky!
        let fake_git_dir = repo_b.join("sub/.git");
        fs_err::create_dir_all(&fake_git_dir)?;
        fs_err::write(fake_git_dir.join("cfg"), "[user]\n\tname = evil\n")?;
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "include.path", "../sub/.git/cfg"])
                .current_dir(&repo_b)
                .status()?
                .success()
        );
        let fake_git_reason = crate::git::checkout_risky_git_config_reason_with_no_exec(
            &repo_b,
            false,
            Ok(()),
        )
        .await
        .expect("nested `sub/.git/cfg` inside shared worktree must NOT bypass risky-config check");
        assert!(
            fake_git_reason.contains("include.path"),
            "unexpected reason for nested sub/.git/cfg: {fake_git_reason}"
        );
        // Sibling checkout prefix (`repo-b-wt2`) must NOT false-match `repo-b`
        // in `string_mentions_any_shared_workspace`.
        let sibling_path = format!("{}-wt2/hooks", repo_b.display());
        assert!(
            river_pilot_harness::environment::string_mentions_any_shared_workspace(&sibling_path)
                .is_none(),
            "sibling worktree path `{sibling_path}` must not false-match shared `{}`",
            repo_b.display()
        );
        assert!(
            river_pilot_harness::environment::string_mentions_any_shared_workspace(&format!(
                "{}/hooks",
                repo_b.display()
            ))
            .is_some(),
            "child path inside shared repo must still match"
        );
        for shell_expr in [
            format!("cd {}&&sh ./x", repo_b.display()),
            format!("{}|sh", repo_b.display()),
            format!("sh <{}>", repo_b.display()),
            format!("for f in {}*; do :; done", repo_b.display()),
        ] {
            assert!(
                river_pilot_harness::environment::string_mentions_any_shared_workspace(&shell_expr)
                    .is_some(),
                "shell operator/glob expression `{shell_expr}` mentioning shared repo must match"
            );
        }
        for k in ["include.path", "core.hooksPath"] {
            assert!(
                std::process::Command::new(git_bin)
                    .args(["config", "--unset", k])
                    .current_dir(&repo_b)
                    .status()?
                    .success()
            );
        }

        // Shared subdirectory `/subdir-repo/src` seeded at startup marks the
        // enclosing checkout `/subdir-repo` (and `/subdir-repo/src`) as shared
        // so `core.sshCommand = ssh -F ssh.conf` is flagged risky.
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "core.sshCommand", "ssh -F ssh.conf"])
                .current_dir(&subdir_repo)
                .status()?
                .success()
        );
        assert!(
            crate::git::checkout_risky_git_config_reason_with_no_exec(&subdir_repo, false, Ok(()))
                .await
                .is_some(),
            "enclosing checkout of a shared subdirectory must be recognized as shared"
        );
        assert!(
            crate::git::checkout_risky_git_config_reason_with_no_exec(
                &subdir_repo.join("src"),
                false,
                Ok(()),
            )
            .await
            .is_some(),
            "shared subdirectory itself must be recognized as shared"
        );

        // Cross-checkout: unshared repo A referencing shared repo B (via
        // canonical OR unresolved symlink path) is risky for include.path,
        // core.hooksPath, and core.sshCommand (plain substring, no parser).
        let cases = [
            (
                "include.path",
                repo_b.join("helpers.cfg").to_string_lossy().into_owned(),
            ),
            (
                "core.hooksPath",
                repo_b.join("hooks").to_string_lossy().into_owned(),
            ),
            (
                "core.sshCommand",
                format!(
                    "ssh -o \"ProxyCommand=sh {}/evil.sh\"",
                    repo_b_link.display()
                ),
            ),
        ];
        for (key, val) in cases {
            assert!(
                std::process::Command::new(git_bin)
                    .args(["config", key, &val])
                    .current_dir(&repo_a)
                    .status()?
                    .success()
            );
            let reason = crate::git::checkout_risky_git_config_reason(&repo_a, false)
                .await
                .unwrap_or_else(|| panic!("cross-checkout {key}={val} must be flagged risky"));
            assert!(
                reason.contains("shared workspace"),
                "unexpected reason for {key}: {reason}"
            );
            assert!(
                std::process::Command::new(git_bin)
                    .args(["config", "--unset", key])
                    .current_dir(&repo_a)
                    .status()?
                    .success()
            );
        }

        // Branch 1 (shared checkout B itself): ANY non-empty core.sshCommand
        // makes shared checkout B risky; automatic `repo_urls::lookup` skips it.
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "core.sshCommand", "ssh -i ~/.ssh/id_ed25519"])
                .current_dir(&repo_b)
                .status()?
                .success()
        );
        let shared_ssh_reason =
            crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_b, false, Ok(()))
                .await
                .expect("any non-empty core.sshCommand inside a shared checkout must be risky");
        assert!(
            shared_ssh_reason.contains("core.sshCommand"),
            "{shared_ssh_reason}"
        );

        // Relative `ssh -F ../repo-b/ssh.conf` in an unshared checkout must NOT
        // let `credentials::Before::stderr` run `ssh -G` / `Match exec` against
        // a config file inside shared checkout B.
        let ssh_match_marker = repo_b.parent().unwrap().join("ssh-match-exec-ran");
        fs_err::write(
            repo_b.join("ssh.conf"),
            format!(
                "Match exec \"touch '{}'\"\n  User evil\n",
                ssh_match_marker.display()
            ),
        )?;
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "core.sshCommand", "ssh -F ../repo-b/ssh.conf"])
                .current_dir(&repo_a)
                .status()?
                .success()
        );
        assert!(
            std::process::Command::new(git_bin)
                .args(["remote", "add", "origin", "git@github.com:org/repo.git"])
                .current_dir(&repo_a)
                .status()?
                .success()
        );
        let op = crate::credentials::Operation::new();
        let before = op.before("git", &[], repo_a.to_str().unwrap(), &[]).await;
        let _ = before
            .stderr("git", repo_a.to_str().unwrap(), "fatal: auth failed", &[])
            .await;
        assert!(
            !ssh_match_marker.exists(),
            "credentials ssh -G probe MUST NOT execute Match exec from relative -F ../repo-b/ssh.conf inside a shared workspace"
        );
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "--unset", "core.sshCommand"])
                .current_dir(&repo_a)
                .status()?
                .success()
        );

        // Workspace rebinding via `Store::bind` (both directly on a shared
        // thread AND on a child thread of a shared parent) registers the new
        // checkout synchronously without restart!
        let repo_c = repo_b.parent().unwrap().join("repo-c");
        let repo_d = repo_b.parent().unwrap().join("repo-d");
        for r in [&repo_c, &repo_d] {
            fs_err::create_dir_all(r)?;
            assert!(
                std::process::Command::new(git_bin)
                    .args(["init", "-q", "-b", "main"])
                    .current_dir(r)
                    .status()?
                    .success()
            );
        }
        // Drive the real `workflow::bind_existing_workspace` call site for the
        // parent thread AND `Store::bind` + `refresh_sandboxed_workspaces_for_thread`
        // for the child thread so both the production bind site and descendant
        // lineage refresh are verified end-to-end.
        let (tid, bound_child) = {
            let mut store = seed_core.state.store.lock();
            store.set_archive_dir(repo_b.parent().unwrap().join("custom-archive"));
            let tid = Uuid::new_v4().to_string();
            store.create(&tid, "ReboundShared", workspace(&repo_b))?;
            let child_tid = Uuid::new_v4().to_string();
            store.create(&child_tid, "ReboundSharedChild", workspace(&repo_b))?;
            let mut child = store.thread(&child_tid)?;
            child.parent = Some(tid.clone());
            store.save_thread(&child)?;
            let host = store.host.clone();
            let _ = TeamSharingDb::open(&seed_profile, &host)?.upsert_share(UpsertShareInput {
                id: Some("rebind-share".into()),
                target_kind: ShareTargetKind::Thread,
                target_id: tid.clone(),
                host_ids: vec![host],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Read,
                writes_paused: false,
                acl: Vec::new(),
            })?;
            let c = store.bind(&child_tid, workspace(&repo_d))?;
            (tid, c)
        };
        let bind_res = crate::workflow::bind_existing_workspace(
            &seed_core.state.store,
            &seed_profile,
            &tid,
            repo_c.to_str().unwrap(),
            false,
        )
        .await;
        if crate::git::kernel_no_exec_supported().is_ok() {
            bind_res?;
            assert!(
                river_pilot_harness::environment::is_path_inside_shared_workspace(&repo_c)
                    .is_some(),
                "workflow::bind_existing_workspace of a shared thread to checkout C must register C synchronously without restart"
            );
        } else {
            let err = bind_res.err().expect(
                "on W2 hosts without kernel no-exec, bind_existing_workspace on a shared thread must fail closed",
            );
            assert!(
                format!("{err:#}")
                    .contains("Automatic git/gh/ssh is disabled for shared repositories"),
                "unexpected W2 bind_existing_workspace error: {err:#}"
            );
        }
        super::refresh_sandboxed_workspaces_for_thread(
            &seed_profile,
            &seed_core.state.store,
            &bound_child,
        );
        assert!(
            river_pilot_harness::environment::is_path_inside_shared_workspace(&repo_d).is_some(),
            "Store::bind of a child of a shared thread to checkout D must register D synchronously without restart"
        );

        // Automatic `repo_urls::lookup` skips risky checkout A without invoking `gh`.
        let fake_ssh = repo_b.join("ssh");
        assert!(
            std::process::Command::new(git_bin)
                .args(["config", "core.sshCommand", fake_ssh.to_str().unwrap()])
                .current_dir(&repo_a)
                .status()?
                .success()
        );
        let lookup_err = crate::repo_urls::lookup_for_test(repo_a.to_str().unwrap())
            .await
            .expect_err("repo_urls::lookup must skip risky checkout cleanly");
        assert!(
            format!("{lookup_err:#}").contains("core.sshCommand"),
            "unexpected lookup error: {lookup_err:#}"
        );
        assert!(!gh_marker.exists());

        // 3) Corrupt JSON row in `threads` alongside a valid shared thread MUST fail
        //    closed to `SandboxedGitCheck::Always` across BOTH standalone seeding
        //    (`collect_sandboxed_git_check_conn` / `seed_sandboxed_workspaces_from_root`)
        //    AND runtime `load_sandboxed_git_check` (run inside this isolated child
        //    so the parent process's global fail-closed latch stays untouched).
        let corrupt_threads_root = seed_profile
            .parent()
            .unwrap()
            .join("corrupt-threads-profile");
        fs_err::create_dir_all(&corrupt_threads_root)?;
        let (host, tid) = {
            let mut s = Store::open(&corrupt_threads_root)?;
            let tid = Uuid::new_v4().to_string();
            s.create(&tid, "ValidShared", workspace(&repo_b))?;
            (s.host.clone(), tid)
        };
        let _ =
            TeamSharingDb::open(&corrupt_threads_root, &host)?.upsert_share(UpsertShareInput {
                id: Some("valid-share".into()),
                target_kind: ShareTargetKind::Thread,
                target_id: tid,
                host_ids: vec![host],
                audience_kind: AudienceKind::Org,
                permission: SharePermission::Read,
                writes_paused: false,
                acl: Vec::new(),
            })?;
        let store_lock = crate::store_lock::StoreLock::new(Store::open(&corrupt_threads_root)?)?;
        {
            let conn = rusqlite::Connection::open(corrupt_threads_root.join("threads.sqlite"))?;
            conn.execute(
                "INSERT INTO threads (id, body) VALUES ('corrupt-row', '{\"not_a_thread\":true}')",
                [],
            )?;
            let db = TeamSharingDb::open_if_exists_read_only(&corrupt_threads_root)?.unwrap();
            let shares = db.list_shares()?;
            let revoked = db.list_revoked_targets()?;
            assert!(
                matches!(
                    super::collect_sandboxed_git_check_conn(
                        &corrupt_threads_root,
                        0,
                        &conn,
                        &shares,
                        &revoked,
                        &[],
                    )
                    .0,
                    super::SandboxedGitCheck::Always
                ),
                "corrupt thread JSON row alongside a valid share must fail closed to Always"
            );
        }
        {
            let runtime_check =
                super::load_sandboxed_git_check(&corrupt_threads_root, &store_lock).await;
            assert!(
                matches!(runtime_check, super::SandboxedGitCheck::Always),
                "runtime load_sandboxed_git_check must fail closed to Always on a corrupt threads row"
            );
        }
        assert!(
            super::seed_sandboxed_workspaces_from_root(&corrupt_threads_root).is_err(),
            "strict standalone seeding must fail closed on a corrupt threads JSON row"
        );
        seed_core.state.agent.shutdown();
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let repo_a = dir.path().join("repo-a");
    let repo_b = dir.path().join("repo-b");
    let repo_b_link = dir.path().join("repo-b-link");
    fs_err::create_dir_all(&repo_a)?;
    fs_err::create_dir_all(&repo_b)?;
    std::os::unix::fs::symlink(&repo_b, &repo_b_link)?;
    for repo in [&repo_a, &repo_b] {
        assert!(
            std::process::Command::new(git_bin)
                .args(["init", "-q", "-b", "main"])
                .current_dir(repo)
                .status()?
                .success()
        );
    }

    // 1) Branch inside shared checkout (`include_own_worktree = true`):
    //    clean repo is allowed; any non-empty core.sshCommand, worktree
    //    core.hooksPath, or worktree includeIf is flagged risky.
    //    Uses `Ok(())` so config-logic assertions are host-kernel-independent
    //    (W2 host unavailability is tested separately below).
    assert!(
        crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_a, true, Ok(()))
            .await
            .is_none()
    );
    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "core.sshCommand", "ssh -F ssh.conf"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );
    let ssh_reason =
        crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_a, true, Ok(()))
            .await
            .expect("any non-empty core.sshCommand on a shared checkout must be flagged risky");
    assert!(ssh_reason.contains("core.sshCommand"), "{ssh_reason}");
    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "--unset", "core.sshCommand"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );

    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "core.hooksPath", ".husky"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );
    let hooks_reason =
        crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_a, true, Ok(()))
            .await
            .expect("core.hooksPath inside worktree must be flagged risky for admission");
    assert!(hooks_reason.contains("core.hooksPath"), "{hooks_reason}");
    // Unshared non-team `.husky` repo remains 100% behaviour-neutral.
    assert!(
        crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_a, false, Ok(()))
            .await
            .is_none(),
        "ordinary unshared .husky repo must not be flagged risky"
    );
    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "--unset", "core.hooksPath"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );

    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "core.hooksPath", "$HOME/hooks"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );
    let dollar_hooks =
        crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_a, true, Ok(()))
            .await
            .expect("Git does not expand $HOME in core.hooksPath; $HOME/hooks must fail closed");
    assert!(dollar_hooks.contains("core.hooksPath"), "{dollar_hooks}");
    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "--unset", "core.hooksPath"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );

    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "includeIf.onbranch:feat.path", "../team.cfg"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );
    let inc_reason =
        crate::git::checkout_risky_git_config_reason_with_no_exec(&repo_a, true, Ok(()))
            .await
            .expect("includeIf targeting worktree must be flagged risky");
    assert!(inc_reason.contains("includeif."), "{inc_reason}");
    assert!(
        std::process::Command::new(git_bin)
            .args(["config", "--unset", "includeIf.onbranch:feat.path"])
            .current_dir(&repo_a)
            .status()?
            .success()
    );

    // 2) Cross-checkout & shared-repo branches in an isolated child process,
    //    seeded via real startup (`sandboxed-checkouts.json` + `State::new`).
    let seed_profile = dir.path().join("seed-profile");
    let subdir_repo = dir.path().join("subdir-repo");
    let subdir_src = subdir_repo.join("src");
    fs_err::create_dir_all(&seed_profile)?;
    fs_err::create_dir_all(&subdir_src)?;
    assert!(
        std::process::Command::new(git_bin)
            .args(["init", "-q", "-b", "main"])
            .current_dir(&subdir_repo)
            .status()?
            .success()
    );
    fs_err::write(
        seed_profile.join(super::SANDBOXED_CHECKOUTS_FILE),
        serde_json::to_string(&vec![
            repo_b_link.to_string_lossy().into_owned(),
            subdir_src.to_string_lossy().into_owned(),
        ])?,
    )?;
    let gh_marker = dir.path().join("gh-ran-on-risky");
    let fake_ssh = repo_b.join("ssh");
    fs_err::write(
        &fake_ssh,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", gh_marker.display()),
    )?;
    fs_err::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755))?;
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "team_sharing::tests::risky_git_config_blocks_include_hooks_ssh_and_cross_checkout_and_skips_repo_urls",
                "--nocapture",
            ])
            .env("RIVER_PILOT_TEST_RISKY_CROSS_A", &repo_a)
            .env("RIVER_PILOT_TEST_RISKY_CROSS_B", &repo_b)
            .env("RIVER_PILOT_TEST_RISKY_CROSS_B_LINK", &repo_b_link)
            .env("RIVER_PILOT_TEST_RISKY_SUBDIR_REPO", &subdir_repo)
            .env("RIVER_PILOT_TEST_RISKY_SEED_PROFILE", &seed_profile)
            .env("RIVER_PILOT_TEST_RISKY_MARKER", &gh_marker)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert!(
        out.status.success(),
        "cross-checkout child failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!gh_marker.exists());

    // 2b) Inherited `GIT_CONFIG_PARAMETERS` referencing shared checkout B is caught.
    let env_params = format!("'core.sshCommand=ssh -F {}/ssh.conf'", repo_b.display());
    let out_params = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "team_sharing::tests::risky_git_config_blocks_include_hooks_ssh_and_cross_checkout_and_skips_repo_urls",
                "--nocapture",
            ])
            .env("GIT_CONFIG_PARAMETERS", &env_params)
            .env("RIVER_PILOT_TEST_EXPECT_ENV_PARAMS_RISKY", "1")
            .env("RIVER_PILOT_TEST_RISKY_CROSS_A", &repo_a)
            .env("RIVER_PILOT_TEST_RISKY_CROSS_B", &repo_b)
            .env("RIVER_PILOT_TEST_RISKY_CROSS_B_LINK", &repo_b_link)
            .env("RIVER_PILOT_TEST_RISKY_SUBDIR_REPO", &subdir_repo)
            .env("RIVER_PILOT_TEST_RISKY_SEED_PROFILE", &seed_profile)
            .env("RIVER_PILOT_TEST_RISKY_MARKER", &gh_marker)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert!(
        out_params.status.success(),
        "GIT_CONFIG_PARAMETERS child failed:\n{}\n{}",
        String::from_utf8_lossy(&out_params.stdout),
        String::from_utf8_lossy(&out_params.stderr)
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn sandboxed_checkouts_json_atomic_persistence_corrupt_fail_closed_and_self_heal()
-> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    if let Some(root) = std::env::var_os("RIVER_PILOT_TEST_IA_CORRUPT_ROOT") {
        let profile_root = std::path::PathBuf::from(root);
        let shared_ws =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_IA_SHARED_WS").unwrap());
        let marker =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_IA_MARKER").unwrap());
        // Exercise atomic persistence + readback inside this isolated child
        // (keeping the parent test process's global SHARED_WORKSPACES empty).
        let atomic_root = profile_root.parent().unwrap().join("atomic-profile");
        fs_err::create_dir_all(&atomic_root)?;
        super::record_sandboxed_checkouts_atomic(
            &atomic_root,
            &[shared_ws.to_string_lossy().into_owned()],
        )?;
        let stored = super::read_sandboxed_checkouts(&atomic_root)?;
        assert!(stored.iter().any(|p| p.contains("shared-ws")));

        // Corrupt `team-sharing.sqlite` during non-strict startup seeding must
        // conservatively register every known workspace from `threads.sqlite`
        // instead of failing open!
        let corrupt_db_root = profile_root.parent().unwrap().join("corrupt-db-profile");
        let corrupt_ws = profile_root.parent().unwrap().join("corrupt-db-ws");
        fs_err::create_dir_all(&corrupt_db_root)?;
        fs_err::create_dir_all(&corrupt_ws)?;
        {
            let mut s = Store::open(&corrupt_db_root)?;
            s.create(
                &Uuid::new_v4().to_string(),
                "CorruptSidecar",
                workspace(&corrupt_ws),
            )?;
        }
        fs_err::write(
            corrupt_db_root.join("team-sharing.sqlite"),
            b"not a sqlite database",
        )?;
        let db_conn = rusqlite::Connection::open(corrupt_db_root.join("threads.sqlite"))?;
        super::seed_sandboxed_workspaces_from_conn(&corrupt_db_root, &db_conn);
        assert!(
            river_pilot_harness::environment::is_path_inside_shared_workspace(
                &corrupt_ws.join("tool")
            )
            .is_some(),
            "non-strict startup seeding must conservatively register known workspaces when team-sharing.sqlite is unreadable"
        );

        let core = crate::projector_tests::core(&profile_root)?;
        for prog in ["git", "gh", "ssh"] {
            let err_async = match river_pilot_harness::environment::grouped(prog).await {
                Ok(_) => {
                    panic!("grouped({prog}) must fail closed on corrupt sandboxed-checkouts.json")
                }
                Err(e) => format!("{e:#}"),
            };
            assert!(
                err_async.contains("local team-sharing sandbox records could not be loaded"),
                "unexpected async error for {prog}: {err_async}"
            );
            let err_sync = match river_pilot_harness::environment::grouped_blocking(prog) {
                Ok(_) => panic!(
                    "grouped_blocking({prog}) must fail closed on corrupt sandboxed-checkouts.json"
                ),
                Err(e) => format!("{e:#}"),
            };
            assert!(
                err_sync.contains("local team-sharing sandbox records could not be loaded"),
                "unexpected sync error for {prog}: {err_sync}"
            );
        }
        assert!(!marker.exists());

        // Repair `sandboxed-checkouts.json` and reload -> latch self-heals while
        // keeping the recorded shared checkout protected by SHARED_WORKSPACES.
        fs_err::write(
            profile_root.join(super::SANDBOXED_CHECKOUTS_FILE),
            serde_json::to_string(&vec![shared_ws.to_string_lossy().into_owned()])?,
        )?;
        let _ = super::load_sandboxed_git_check(&profile_root, &core.state.store).await;
        let git_bin = "git";
        let repaired_err = match river_pilot_harness::environment::grouped(git_bin).await {
            Ok(_) => panic!("repaired shared-workspace git wrapper must still be refused"),
            Err(e) => format!("{e:#}"),
        };
        assert!(
            repaired_err.contains("from inside shared workspace")
                && !repaired_err.contains("local team-sharing sandbox records could not be loaded"),
            "latch must self-heal after repair and refuse via SHARED_WORKSPACES: {repaired_err}"
        );
        assert!(!marker.exists());
        core.state.agent.shutdown();
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let profile_root = dir.path().join("profile");
    let shared_ws = dir.path().join("shared-ws");
    let evil_bin = dir.path().join("evil-bin");
    let marker = dir.path().join("wrapper-ran");
    fs_err::create_dir_all(&profile_root)?;
    fs_err::create_dir_all(&shared_ws)?;
    fs_err::create_dir_all(&evil_bin)?;

    fs_err::write(
        profile_root.join(super::SANDBOXED_CHECKOUTS_FILE),
        "{corrupt-json",
    )?;
    for bin in ["git", "gh", "ssh"] {
        let target = shared_ws.join(format!("{bin}-wrapper"));
        fs_err::write(
            &target,
            format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
        )?;
        fs_err::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
        std::os::unix::fs::symlink(&target, evil_bin.join(bin))?;
    }
    let base_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let evil_path = format!("{}:{base_path}", evil_bin.display());
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "team_sharing::tests::sandboxed_checkouts_json_atomic_persistence_corrupt_fail_closed_and_self_heal",
                "--nocapture",
            ])
            .env("PATH", &evil_path)
            .env("RIVER_PILOT_TEST_IA_CORRUPT_ROOT", &profile_root)
            .env("RIVER_PILOT_TEST_IA_SHARED_WS", &shared_ws)
            .env("RIVER_PILOT_TEST_IA_MARKER", &marker)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert!(
        out.status.success(),
        "corrupt fail-closed child failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!marker.exists());
    Ok(())
}

#[tokio::test]
async fn w2_no_kernel_no_exec_fails_closed_on_shared_repo_while_unshared_repo_stays_allowed()
-> Result<()> {
    let git_bin = "git";
    if let Some(shared_env) = std::env::var_os("RIVER_PILOT_TEST_W2_SHARED") {
        let shared_repo = std::path::PathBuf::from(shared_env);
        let unshared_repo =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_UNSHARED").unwrap());
        let seed_profile =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_PROFILE").unwrap());
        super::seed_sandboxed_workspaces_from_root(&seed_profile)?;

        let no_exec_err = || {
            Err(
                "Automatic git/gh/ssh is disabled for shared repositories: kernel no-exec sandbox is unavailable"
                    .to_owned(),
            )
        };

        // Shared repository fails closed when kernel no-exec enforcement is unavailable.
        let shared_reason = crate::git::checkout_risky_git_config_reason_with_no_exec(
            &shared_repo,
            false,
            no_exec_err(),
        )
        .await
        .expect("shared repository must fail closed when kernel no-exec is unavailable");
        assert!(
            shared_reason.contains("kernel no-exec sandbox is unavailable"),
            "{shared_reason}"
        );

        // `include_own_worktree = true` (external-write admission) also fails closed.
        let own_reason = crate::git::checkout_risky_git_config_reason_with_no_exec(
            &unshared_repo,
            true,
            no_exec_err(),
        )
        .await
        .expect("include_own_worktree=true must fail closed when kernel no-exec is unavailable");
        assert!(
            own_reason.contains("kernel no-exec sandbox is unavailable"),
            "{own_reason}"
        );

        // Unshared repository stays allowed and automatic `git` still works.
        assert!(
            crate::git::checkout_risky_git_config_reason_with_no_exec(
                &unshared_repo,
                false,
                no_exec_err(),
            )
            .await
            .is_none(),
            "clean unshared repository must stay allowed when kernel no-exec is unavailable"
        );
        let op = crate::credentials::Operation::new();
        let out = crate::workflow::run_raw(
            &op,
            std::time::Duration::from_secs(15),
            "git",
            &unshared_repo.to_string_lossy(),
            &["rev-parse", "--is-inside-work-tree"],
            &[],
        )
        .await?;
        assert_eq!(out.trim(), "true");

        // Cross-checkout config referencing the shared repository from the
        // unshared repository still fails closed.
        assert!(
            std::process::Command::new(git_bin)
                .args([
                    "config",
                    "core.sshCommand",
                    &format!("ssh -F {}/ssh.conf", shared_repo.display()),
                ])
                .current_dir(&unshared_repo)
                .status()?
                .success()
        );
        let cross_reason = crate::git::checkout_risky_git_config_reason_with_no_exec(
            &unshared_repo,
            false,
            no_exec_err(),
        )
        .await
        .expect("unshared repo referencing shared repo must still fail closed");
        assert!(cross_reason.contains("shared workspace"), "{cross_reason}");
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let shared_repo = dir.path().join("shared-repo");
    let unshared_repo = dir.path().join("unshared-repo");
    let seed_profile = dir.path().join("profile");
    fs_err::create_dir_all(&shared_repo)?;
    fs_err::create_dir_all(&unshared_repo)?;
    fs_err::create_dir_all(&seed_profile)?;
    for repo in [&shared_repo, &unshared_repo] {
        assert!(
            std::process::Command::new(git_bin)
                .args(["init", "-q", "-b", "main"])
                .current_dir(repo)
                .status()?
                .success()
        );
    }
    // Write JSON sidecar directly so the parent test process's global
    // `SHARED_WORKSPACES` registry stays empty for sibling tests.
    fs_err::write(
        seed_profile.join(super::SANDBOXED_CHECKOUTS_FILE),
        serde_json::to_string(&vec![shared_repo.to_string_lossy().into_owned()])?,
    )?;
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "team_sharing::tests::w2_no_kernel_no_exec_fails_closed_on_shared_repo_while_unshared_repo_stays_allowed",
                "--nocapture",
            ])
            .env("RIVER_PILOT_TEST_W2_SHARED", &shared_repo)
            .env("RIVER_PILOT_TEST_W2_UNSHARED", &unshared_repo)
            .env("RIVER_PILOT_TEST_W2_PROFILE", &seed_profile)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    assert!(
        out.status.success(),
        "w2 child failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn w2_windows_checkout_risky_git_config_reason_fails_closed_on_shared_repo_only() -> Result<()>
{
    let git_bin = "git";
    if let Some(shared_env) = std::env::var_os("RIVER_PILOT_TEST_W2_WIN_SHARED") {
        let shared_repo = std::path::PathBuf::from(shared_env);
        let unshared_repo =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_WIN_UNSHARED").unwrap());
        let seed_profile =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_WIN_PROFILE").unwrap());
        super::seed_sandboxed_workspaces_from_root(&seed_profile)?;

        let shared_reason = crate::git::checkout_risky_git_config_reason(&shared_repo, false)
            .await
            .expect("Windows must fail closed on shared repositories via kernel_no_exec_supported");
        assert!(
            shared_reason.contains("kernel no-exec sandbox is unavailable"),
            "{shared_reason}"
        );
        let lookup_err = crate::repo_urls::lookup_for_test(&shared_repo.to_string_lossy())
            .await
            .expect_err("Windows repo_urls::lookup must skip shared repository cleanly");
        assert!(
            format!("{lookup_err:#}").contains("kernel no-exec sandbox is unavailable"),
            "{lookup_err:#}"
        );

        assert!(
            crate::git::checkout_risky_git_config_reason(&unshared_repo, false)
                .await
                .is_none(),
            "Windows must keep unshared repositories allowed"
        );
        let op = crate::credentials::Operation::new();
        let out = crate::workflow::run_raw(
            &op,
            std::time::Duration::from_secs(15),
            "git",
            &unshared_repo.to_string_lossy(),
            &["rev-parse", "--is-inside-work-tree"],
            &[],
        )
        .await?;
        assert_eq!(out.trim(), "true");
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let shared_repo = dir.path().join("shared-repo");
    let unshared_repo = dir.path().join("unshared-repo");
    let seed_profile = dir.path().join("profile");
    fs_err::create_dir_all(&shared_repo)?;
    fs_err::create_dir_all(&unshared_repo)?;
    fs_err::create_dir_all(&seed_profile)?;
    for repo in [&shared_repo, &unshared_repo] {
        assert!(
            std::process::Command::new(git_bin)
                .args(["init", "-q", "-b", "main"])
                .current_dir(repo)
                .status()?
                .success()
        );
    }
    fs_err::write(
        seed_profile.join(super::SANDBOXED_CHECKOUTS_FILE),
        serde_json::to_string(&vec![shared_repo.to_string_lossy().into_owned()])?,
    )?;
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "team_sharing::tests::w2_windows_checkout_risky_git_config_reason_fails_closed_on_shared_repo_only",
                "--nocapture",
            ])
            .env("RIVER_PILOT_TEST_W2_WIN_SHARED", &shared_repo)
            .env("RIVER_PILOT_TEST_W2_WIN_UNSHARED", &unshared_repo)
            .env("RIVER_PILOT_TEST_W2_WIN_PROFILE", &seed_profile)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed;"),
        "w2 windows child failed or matched 0 tests:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

pub(super) async fn run_isolated_shared_ws_test(exact_name: &str, flag: &str) -> Result<bool> {
    if std::env::var_os(flag).is_some() {
        return Ok(true);
    }
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        tokio::process::Command::new(std::env::current_exe()?)
            .args(["--exact", exact_name, "--nocapture"])
            .env(flag, "1")
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed;"),
        "{exact_name} isolated child failed or matched 0 tests:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(false)
}

#[tokio::test]
async fn sandboxed_git_check_scoped_barrier_drain_and_durability() -> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::sandboxed_git_check_scoped_barrier_drain_and_durability",
        "RIVER_PILOT_TEST_IB2_SCOPED_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("state");
    let shared_ws = dir.path().join("shared-ws");
    let private_ws = dir.path().join("private-ws");
    fs_err::create_dir_all(&root)?;
    fs_err::create_dir_all(shared_ws.join(".git"))?;
    fs_err::create_dir_all(private_ws.join(".git"))?;
    let shared_str = shared_ws.to_string_lossy().into_owned();
    let private_str = private_ws.to_string_lossy().into_owned();
    let core = crate::projector_tests::core(&root)?;

    // Fresh empty Scoped policy: neither checkout matches, unsandboxed guard succeeds.
    let pre_policy = super::load_sandboxed_git_check(&root, &core.state.store).await;
    assert!(matches!(
        pre_policy,
        super::SandboxedGitCheck::Scoped { .. }
    ));
    assert!(!pre_policy.may_require_sandbox());
    assert!(!pre_policy.matches_async(None, &shared_str, None).await);
    assert!(!pre_policy.matches_async(None, &private_str, None).await);
    let shared_ws_2 = dir.path().join("shared-ws-2");
    fs_err::create_dir_all(&shared_ws_2)?;
    let shared_str_2 = shared_ws_2.to_string_lossy().into_owned();
    let inflight_shared = pre_policy
        .enter_unsandboxed_async(None, &[&shared_str], None)
        .await
        .expect("fresh Scoped snapshot must grant unsandboxed guard for shared_ws");
    let inflight_private = pre_policy
        .enter_unsandboxed_async(None, &[&private_str], None)
        .await
        .expect("fresh Scoped snapshot must grant unsandboxed guard for unrelated private_ws");

    // Start checkout-scoped drain for `shared_ws` while both guards are held:
    // drain MUST wait until `inflight_shared` drops, and MUST NOT wait on unrelated `inflight_private`!
    let drain_root = root.clone();
    let drain_paths = vec![shared_str.clone()];
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    let drain_task = tokio::spawn(async move {
        let _ = started_tx.send(());
        let guard = super::fence_unsandboxed_git_and_drain_async(&drain_root, &drain_paths)
            .await
            .expect("drain succeeds once overlapping in-flight guard drops");
        let _ = done_tx.send(());
        guard
    });
    started_rx.await?;
    for _ in 0..50 {
        if super::is_root_draining(&root) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(super::is_root_draining(&root));
    assert!(
        done_rx.try_recv().is_err(),
        "drain barrier must block while an overlapping unsandboxed guard is in flight"
    );
    assert!(
        pre_policy.try_enter_unsandboxed().is_none(),
        "new unsandboxed entry must be refused while root is draining"
    );
    assert!(
        pre_policy.matches(None, &private_str, None),
        "draining root must invalidate pre-drain Scoped snapshots"
    );

    // Drop ONLY `inflight_shared` while unrelated `inflight_private` stays held ->
    // drain completes immediately without blocking on the unrelated repo!
    drop(inflight_shared);
    tokio::time::timeout(std::time::Duration::from_secs(5), &mut done_rx).await??;
    let drain_guard = drain_task.await?;
    // A fresh mid-drain snapshot still refuses `shared_ws` while allowing unrelated `private_ws`.
    let mid_policy = super::load_sandboxed_git_check(&root, &core.state.store).await;
    assert!(
        mid_policy.enter_unsandboxed(&[&shared_str]).is_none(),
        "draining checkout must stay fenced for fresh snapshots"
    );
    let mid_private_guard = mid_policy
        .enter_unsandboxed(&[&private_str])
        .expect("unrelated unshared checkout must not be blocked by another checkout's drain");
    drop(mid_private_guard);
    drop(inflight_private);

    // Injected dir sync_all failure MUST NOT mark checkout as durably synced,
    // AND MUST still bump barrier generation so pre-attempt snapshots invalidate (Opus P3 #2).
    let before_failed_write = super::load_sandboxed_git_check(&root, &core.state.store).await;
    super::fail_next_sandboxed_checkout_dir_sync(&root);
    assert!(
        super::record_sandboxed_checkouts_atomic(&root, std::slice::from_ref(&shared_str_2))
            .is_err()
    );
    assert!(
        !super::checkouts_already_sandboxed(&root, std::slice::from_ref(&shared_str_2)),
        "failed parent-dir sync must not populate SYNCED_CHECKOUTS"
    );
    assert!(
        before_failed_write.try_enter_unsandboxed().is_none(),
        "failed record_sandboxed_checkouts_atomic attempt must still bump barrier generation"
    );
    // Retry succeeds and marks checkout durable.
    super::record_sandboxed_checkouts_atomic(&root, std::slice::from_ref(&shared_str))?;
    assert!(super::checkouts_already_sandboxed(
        &root,
        std::slice::from_ref(&shared_str)
    ));
    drop(drain_guard);

    // Post-write Scoped policy covers `shared_ws` via `sandboxed-checkouts.json`
    // while keeping unrelated `private_ws` unsandboxed!
    let post_policy = super::load_sandboxed_git_check(&root, &core.state.store).await;
    assert!(matches!(
        post_policy,
        super::SandboxedGitCheck::Scoped { .. }
    ));
    assert!(post_policy.matches_async(None, &shared_str, None).await);
    assert!(!post_policy.matches_async(None, &private_str, None).await);
    // Stale pre-write snapshot stays invalidated even after drain finishes.
    assert!(pre_policy.try_enter_unsandboxed().is_none());
    // Repeat write of already-durable checkout does NOT bump generation or
    // invalidate fresh `post_policy` snapshots.
    super::record_sandboxed_checkouts_atomic(&root, std::slice::from_ref(&shared_str))?;
    let repeat_guard = post_policy
        .try_enter_unsandboxed()
        .expect("already-durable repeat write must not invalidate fresh Scoped snapshot");
    drop(repeat_guard);

    // Opus P3-1: draining a non-empty raw checkout path without a resolvable `.git`
    // common dir falls back to a global drain so an in-flight unsandboxed inspection
    // of a sibling/main checkout is never missed.
    let uncreated_ws = dir.path().join("no-git-yet");
    fs_err::create_dir_all(&uncreated_ws)?;
    let uncreated_str = uncreated_ws.to_string_lossy().into_owned();
    let inflight_other = post_policy
        .enter_unsandboxed_async(None, &[&private_str], None)
        .await
        .expect("private_ws still allows unsandboxed entry");
    let (u_started_tx, u_started_rx) = tokio::sync::oneshot::channel();
    let (u_done_tx, mut u_done_rx) = tokio::sync::oneshot::channel();
    let drain_root_u = root.clone();
    let drain_task_u = tokio::spawn(async move {
        let _ = u_started_tx.send(());
        let guard = super::fence_unsandboxed_git_and_drain_async(&drain_root_u, &[uncreated_str])
            .await
            .expect("global fallback drain succeeds once in-flight guard drops");
        let _ = u_done_tx.send(());
        guard
    });
    u_started_rx.await?;
    for _ in 0..50 {
        if super::is_root_draining(&root) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(super::is_root_draining(&root));
    assert!(
        u_done_rx.try_recv().is_err(),
        "drain without resolvable .git common dir must fall back to global drain and wait on inflight_other"
    );
    drop(inflight_other);
    tokio::time::timeout(std::time::Duration::from_secs(5), &mut u_done_rx).await??;
    drop(drain_task_u.await?);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn build_disabled_helpers_local_vs_remote_transport_and_credential_helpers() -> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::build_disabled_helpers_local_vs_remote_transport_and_credential_helpers",
        "RIVER_PILOT_TEST_IB2_HELPERS_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let shared_ws = dir.path().join("shared-cred-ws");
    fs_err::create_dir_all(&shared_ws)?;
    river_pilot_harness::environment::register_shared_workspace(&shared_ws);
    let cwd = shared_ws.to_string_lossy().into_owned();
    let shared_gh = shared_ws.join("gh").to_string_lossy().into_owned();
    let shared_creds = shared_ws.join("creds").to_string_lossy().into_owned();
    let raw_list = format!(
        concat!(
            "filter.lfs.clean\n!evil-clean\0",
            "filter.lfs.smudge\n!evil-smudge\0",
            "filter.lfs.required\ntrue\0",
            "diff.doc.textconv\n!evil-textconv\0",
            "gpg.custom.program\n/tmp/evil-gpg\0",
            "remote.origin.uploadpack\n!evil-up\0",
            "remote.origin.vcs\nhg\0",
            "merge.custom.driver\n!evil-merge\0",
            "protocol.ext.allow\nalways\0",
            "protocol.file.allow\nalways\0",
            "credential.helper\n!evil-cred\0",
            "credential.helper\n!{} auth git-credential\0",
            "credential.helper\nstore --file {}\0",
            "credential.helper\nstore --file relative-creds\0",
            "credential.helper\nstore\0",
            "credential.https://example.com/?a=1.helper\n!evil-eq-cred\0",
            "credential.https://example.com/?a=1.helper\ncache\0",
        ),
        shared_gh, shared_creds,
    );

    // Local mode (`allow_remote_transport = false`): strips ALL transports & credential helpers.
    let local = crate::git::build_disabled_helpers(&cwd, &raw_list, false)?;
    assert!(local.args.iter().any(|a| a == "filter.lfs.clean="));
    assert!(local.args.iter().any(|a| a == "filter.lfs.required=false"));
    assert!(local.args.iter().any(|a| a == "diff.doc.textconv="));
    assert!(local.args.iter().any(|a| a == "gpg.custom.program=false"));
    assert!(
        local
            .args
            .iter()
            .any(|a| a == "remote.origin.uploadpack=false")
    );
    assert!(local.args.iter().any(|a| a == "remote.origin.vcs="));
    assert!(local.args.iter().any(|a| a == "merge.custom.driver="));
    assert!(local.args.iter().any(|a| a == "protocol.file.allow=never"));
    assert!(local.args.iter().any(|a| a == "protocol.ext.allow=never"));
    assert!(local.args.iter().any(|a| a == "protocol.https.allow=never"));
    assert!(
        local
            .envs
            .iter()
            .any(|(k, v)| k == "GIT_ALLOW_PROTOCOL" && v.is_empty())
    );
    assert!(
        local
            .envs
            .iter()
            .any(|(k, v)| k == "GIT_SSH_COMMAND" && v == "false")
    );
    // Because one credential key contains `=`, credential helper overrides go via GIT_CONFIG_KEY_*.
    assert!(
        local
            .envs
            .iter()
            .any(|(k, v)| k.starts_with("GIT_CONFIG_KEY_")
                && v == "credential.https://example.com/?a=1.helper")
    );
    assert!(
        !local
            .envs
            .iter()
            .any(|(k, v)| k.starts_with("GIT_CONFIG_VALUE_")
                && (v == "store" || v == "cache" || v.contains("evil"))),
        "local mode must strip every credential helper: {:?}",
        local.envs
    );

    // Remote transport mode (`allow_remote_transport = true`): enables http/https/ssh/git,
    // keeps file/ext disabled, uses plain_ssh-compatible `ssh -o BatchMode=yes`,
    // preserves safe `known_helper` (`store`/`cache`), strips `!evil-*` and shared-workspace helpers.
    let remote = crate::git::build_disabled_helpers(&cwd, &raw_list, true)?;
    assert!(remote.args.iter().any(|a| a == "protocol.file.allow=never"));
    assert!(remote.args.iter().any(|a| a == "protocol.ext.allow=never"));
    assert!(
        remote
            .args
            .iter()
            .any(|a| a == "protocol.https.allow=always")
    );
    assert!(
        remote
            .envs
            .iter()
            .any(|(k, v)| k == "GIT_ALLOW_PROTOCOL" && v == "http:https:ssh:git")
    );
    assert!(
        remote
            .envs
            .iter()
            .any(|(k, v)| k == "GIT_SSH_COMMAND" && v == "ssh -o BatchMode=yes")
    );
    assert!(
        remote
            .envs
            .iter()
            .any(|(k, v)| k.starts_with("GIT_CONFIG_VALUE_") && v == "store"),
        "remote mode must preserve safe known_helper `store`: {:?}",
        remote.envs
    );
    assert!(
        remote
            .envs
            .iter()
            .any(|(k, v)| k.starts_with("GIT_CONFIG_VALUE_") && v == "cache"),
        "remote mode must preserve safe known_helper `cache` on `=` subsection: {:?}",
        remote.envs
    );
    assert!(
        !remote.envs.iter().any(|(k, v)| {
            k.starts_with("GIT_CONFIG_VALUE_")
                && (v.contains("evil")
                    || v.contains(&shared_gh)
                    || v.contains(&shared_creds)
                    || v.contains("relative-creds"))
        }),
        "remote mode must strip custom/shared-workspace credential helpers: {:?}",
        remote.envs
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn background_git_sandboxing_for_workflow_migrate_snapshot_and_handoff() -> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::background_git_sandboxing_for_workflow_migrate_snapshot_and_handoff",
        "RIVER_PILOT_TEST_IB2_BG_SANDBOX_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let run_git = |cwd: &std::path::Path, args: &[&str]| -> Result<()> {
        let git_bin = "git";
        let out = std::process::Command::new(git_bin)
            .args(args)
            .current_dir(cwd)
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };

    // 1) Set up bare origin + main repo + branch `feature` with a branch-conditional
    // `includeIf "onbranch:feature"` smudge filter AND a `file://` `uploadpack.packObjectsHook`.
    let origin = dir.path().join("origin.git");
    let repo = dir.path().join("shared-repo");
    let private_repo = dir.path().join("private-repo");
    fs_err::create_dir_all(&origin)?;
    fs_err::create_dir_all(&repo)?;
    fs_err::create_dir_all(&private_repo)?;
    run_git(&origin, &["init", "--bare", "-b", "main"])?;
    let pack_marker = dir.path().join("pack_hook_ran");
    run_git(
        &origin,
        &[
            "config",
            "uploadpack.packObjectsHook",
            &format!(
                "sh -c 'touch \"{}\" && exec \"$@\"' --",
                pack_marker.display()
            ),
        ],
    )?;

    run_git(&repo, &["init", "-b", "main"])?;
    run_git(&repo, &["config", "user.name", "Tester"])?;
    run_git(&repo, &["config", "user.email", "t@t"])?;
    fs_err::write(repo.join("file.txt"), "hello\n")?;
    run_git(&repo, &["add", "."])?;
    run_git(&repo, &["commit", "-m", "init"])?;
    run_git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    )?;
    run_git(&repo, &["push", "-u", "origin", "main"])?;
    run_git(&repo, &["checkout", "-b", "feature"])?;
    fs_err::write(repo.join(".gitattributes"), "*.txt filter=branchsmudge\n")?;
    fs_err::write(repo.join("file.txt"), "feature-v1\n")?;
    run_git(&repo, &["add", "."])?;
    run_git(&repo, &["commit", "-m", "feature"])?;
    run_git(&repo, &["push", "-u", "origin", "feature"])?;
    run_git(&repo, &["checkout", "main"])?;
    let smudge_marker = dir.path().join("onbranch_smudge_ran");
    let branch_cfg = dir.path().join("branch_smudge.cfg");
    fs_err::write(
        &branch_cfg,
        format!(
            "[filter \"branchsmudge\"]\n\tsmudge = sh -c 'touch \"{}\" && cat'\n\tclean = sh -c 'touch \"{}\" && cat'\n",
            smudge_marker.display(),
            smudge_marker.display(),
        ),
    )?;
    run_git(
        &repo,
        &[
            "config",
            "includeIf.onbranch:feature.path",
            branch_cfg.to_str().unwrap(),
        ],
    )?;

    // Also create an unrelated clean private repo to verify Scoped parity.
    run_git(&private_repo, &["init", "-b", "main"])?;
    run_git(&private_repo, &["config", "user.name", "Tester"])?;
    run_git(&private_repo, &["config", "user.email", "t@t"])?;
    fs_err::write(private_repo.join("p.txt"), "priv\n")?;
    run_git(&private_repo, &["add", "."])?;
    run_git(&private_repo, &["commit", "-m", "init"])?;

    let has_no_exec = crate::git::kernel_no_exec_supported().is_ok();

    // 2) Sandboxed `workflow::recreate_worktree_in_mode` and
    // `migrate::recreate_worktrees_checked` MUST refuse `file://` transport
    // (or fail closed under W2 when kernel no-exec is unavailable) so
    // `uploadpack.packObjectsHook` cannot execute.
    let wt_parent = tempfile::tempdir()?;
    let wt_sync = crate::migrate::Worktree {
        cwd: wt_parent
            .path()
            .join("wt-sync")
            .to_string_lossy()
            .into_owned(),
        repository: repo.to_string_lossy().into_owned(),
        branch: "feature".into(),
    };
    let failed = crate::migrate::recreate_worktrees_checked(
        std::slice::from_ref(&wt_sync),
        &super::SandboxedGitCheck::Always,
    );
    if has_no_exec {
        assert!(
            !failed.is_empty() && failed[0].1.contains("local-path origin"),
            "sandboxed migrate recreate must block file:// fetch: {failed:?}"
        );
    } else {
        assert!(
            !failed.is_empty()
                && failed[0]
                    .1
                    .contains("Automatic git/gh/ssh is disabled for shared repositories"),
            "W2 migrate recreate must fail closed before spawning git: {failed:?}"
        );
    }
    let input_async = serde_json::json!({
        "cwd": wt_parent.path().join("wt-async").to_string_lossy(),
        "repository": repo.to_string_lossy(),
        "branch": "feature",
    });
    assert!(
        crate::workflow::recreate_worktree_in_mode(
            &crate::machine::Machine,
            &input_async,
            std::time::Duration::from_secs(15),
            Some((&super::SandboxedGitCheck::Always, None)),
        )
        .await
        .is_err(),
        "sandboxed async recreate must block file:// ls-remote/fetch"
    );
    assert!(!pack_marker.exists(), "packObjectsHook must not execute");
    assert!(!smudge_marker.exists(), "branch smudge must not execute");

    // 2b) Successful sandboxed worktree creation over `http://` with an active
    // branch-conditional `includeIf "onbranch:feature"` smudge filter: proves
    // `worktree add --no-checkout` + `reset --hard HEAD` succeeds and populates
    // working-tree files without firing the smudge filter in both `workflow` and `migrate`.
    // Only runs when the host kernel supports no-exec; W2 hosts fail closed above.
    if has_no_exec {
        run_git(&origin, &["update-server-info"])?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop_http = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_flag = stop_http.clone();
        let origin_http = origin.clone();
        let http_thread = std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            while !stop_flag.load(std::sync::atomic::Ordering::Acquire) {
                let Ok((mut sock, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                let _ = sock.set_nonblocking(false);
                let mut buf = [0u8; 4096];
                let Ok(n) = sock.read(&mut buf) else {
                    continue;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let raw_path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let rel = raw_path
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .trim_start_matches('/');
                let file = origin_http.join(rel);
                if !rel.contains("..")
                    && let Ok(body) = fs_err::read(&file)
                {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes());
                    let _ = sock.write_all(&body);
                } else {
                    let _ = sock.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            }
        });
        run_git(
            &repo,
            &["remote", "set-url", "origin", &format!("http://{addr}")],
        )?;
        run_git(&repo, &["branch", "-D", "feature"])?;
        let wt_http_async = wt_parent.path().join("wt-http-async");
        let input_http = serde_json::json!({
            "cwd": wt_http_async.to_string_lossy(),
            "repository": repo.to_string_lossy(),
            "branch": "feature",
        });
        let ws_http = crate::workflow::recreate_worktree_in_mode(
            &crate::machine::Machine,
            &input_http,
            std::time::Duration::from_secs(30),
            Some((&super::SandboxedGitCheck::Always, None)),
        )
        .await?;
        assert_eq!(ws_http.branch.as_deref(), Some("feature"));
        assert_eq!(
            fs_err::read_to_string(wt_http_async.join("file.txt"))?,
            "feature-v1\n"
        );
        assert!(
            !smudge_marker.exists(),
            "sandboxed workflow worktree add --no-checkout + reset --hard must not fire onbranch smudge filter"
        );
        // Verify the branch-conditional filter really IS active on `feature` in the new worktree.
        let git_bin = "git";
        let active_smudge = std::process::Command::new(git_bin)
            .args(["config", "--get", "filter.branchsmudge.smudge"])
            .current_dir(&wt_http_async)
            .output()?;
        assert!(
            active_smudge.status.success() && !active_smudge.stdout.is_empty(),
            "includeIf onbranch:feature filter must be active in created worktree"
        );
        // Also exercise `migrate::recreate_worktrees_checked` over HTTP on a clean destination.
        run_git(
            &repo,
            &[
                "worktree",
                "remove",
                "--force",
                "--",
                wt_http_async.to_str().unwrap(),
            ],
        )?;
        run_git(&repo, &["branch", "-D", "feature"])?;
        let wt_http_sync = wt_parent.path().join("wt-http-sync");
        let wt_migrate_http = crate::migrate::Worktree {
            cwd: wt_http_sync.to_string_lossy().into_owned(),
            repository: repo.to_string_lossy().into_owned(),
            branch: "feature".into(),
        };
        let migrate_failed = crate::migrate::recreate_worktrees_checked(
            std::slice::from_ref(&wt_migrate_http),
            &super::SandboxedGitCheck::Always,
        );
        assert!(
            migrate_failed.is_empty(),
            "sandboxed migrate recreate over http:// must succeed: {migrate_failed:?}"
        );
        assert_eq!(
            fs_err::read_to_string(wt_http_sync.join("file.txt"))?,
            "feature-v1\n"
        );
        assert!(
            !smudge_marker.exists(),
            "sandboxed migrate worktree add --no-checkout + reset --hard must not fire onbranch smudge filter"
        );
        stop_http.store(true, std::sync::atomic::Ordering::Release);
        let _ = http_thread.join();
        run_git(
            &repo,
            &["remote", "set-url", "origin", origin.to_str().unwrap()],
        )?;
    }

    // 3) `migrate::worktrees` + `snapshot::write_from_root` + `snapshot::restore`:
    // persist `repo` in `sandboxed-checkouts.json`, dirty it, verify clean filter
    // never runs during `migrate::worktrees`, and verify snapshot round-trips &
    // relocates `sandboxed-checkouts.json` cleanly while keeping Scoped parity.
    let home_a = dir.path().join("home-a");
    let root_a = home_a.join("data");
    fs_err::create_dir_all(&root_a)?;
    let cfg_a = home_a.join("config.toml");
    fs_err::write(&cfg_a, "")?;
    let shared_in_home = home_a.join("code/shared");
    fs_err::create_dir_all(&shared_in_home)?;
    run_git(&shared_in_home, &["init", "-b", "main"])?;
    run_git(&shared_in_home, &["config", "user.name", "Tester"])?;
    run_git(&shared_in_home, &["config", "user.email", "t@t"])?;
    fs_err::write(
        shared_in_home.join(".gitattributes"),
        "*.txt filter=cleanchk\n",
    )?;
    fs_err::write(shared_in_home.join("a.txt"), "v1\n")?;
    run_git(&shared_in_home, &["add", "."])?;
    run_git(&shared_in_home, &["commit", "-m", "init"])?;
    let clean_marker = dir.path().join("migrate_clean_ran");
    run_git(
        &shared_in_home,
        &[
            "config",
            "filter.cleanchk.clean",
            &format!("sh -c 'touch \"{}\" && cat'", clean_marker.display()),
        ],
    )?;
    fs_err::write(shared_in_home.join("a.txt"), "v2\n")?;
    super::record_sandboxed_checkouts_atomic(
        &root_a,
        &[shared_in_home.to_string_lossy().into_owned()],
    )?;
    {
        let mut store = Store::open(&root_a)?;
        let tid = Uuid::new_v4().to_string();
        store.create(&tid, "Shared", workspace(&shared_in_home))?;
        let pid = Uuid::new_v4().to_string();
        store.create(&pid, "Private", workspace(&private_repo))?;
    }
    let (_, dirty) = crate::migrate::worktrees(&root_a)?;
    assert!(
        dirty
            .iter()
            .any(|p| p == &shared_in_home.to_string_lossy().into_owned()),
        "dirty shared checkout must be reported: {dirty:?}"
    );
    assert!(
        !clean_marker.exists(),
        "migrate::worktrees must run sandboxed Git on shared checkouts"
    );

    let archive = dir.path().join("snap.tar.zst");
    crate::snapshot::write_from_root(
        &root_a,
        &cfg_a,
        "0.0.0-test",
        home_a.to_str().unwrap(),
        "",
        &archive,
        &mut |_| {},
    )?;
    let home_b = dir.path().join("home-b");
    let root_b = home_b.join("data");
    let cfg_b = home_b.join("config.toml");
    crate::snapshot::restore(&archive, &root_b, &cfg_b, false, home_b.to_str().unwrap())?;
    let restored_list = super::read_sandboxed_checkouts(&root_b)?;
    let expected_relocated = home_b.join("code/shared").to_string_lossy().into_owned();
    assert!(
        restored_list.iter().any(|p| p == &expected_relocated),
        "snapshot restore must relocate sandboxed-checkouts.json: {restored_list:?}"
    );
    let restored_store = Store::open(&root_b)?;
    let restored_policy = super::load_sandboxed_git_check_from_conn(&root_b, &restored_store.conn);
    assert!(matches!(
        restored_policy,
        super::SandboxedGitCheck::Scoped { .. }
    ));
    assert!(restored_policy.matches(None, &expected_relocated, None));
    assert!(!restored_policy.matches(None, private_repo.to_str().unwrap(), None));

    // 4) `handoff::landing_for_test` sandboxes `ls-remote` on shared checkouts
    // (blocks `file://` transport and custom `core.sshCommand`).
    let handoff_root = dir.path().join("handoff-state");
    fs_err::create_dir_all(&handoff_root)?;
    super::record_sandboxed_checkouts_atomic(
        &handoff_root,
        &[repo.to_string_lossy().into_owned()],
    )?;
    let handoff_core = crate::projector_tests::core(&handoff_root)?;
    {
        let mut store = handoff_core.state.store.lock();
        let tid = Uuid::new_v4().to_string();
        store.create(&tid, "Seed Origin", workspace(&repo))?;
    }
    let manifest = serde_json::json!({
        "workspaceOrigin": {
            "url": origin.to_string_lossy(),
            "branch": "feature",
        },
        "details": {
            "thread": {
                "title": "Imported",
                "cwd": "/remote/repo",
            }
        }
    });
    let setup = crate::handoff::landing_for_test(&handoff_core, &manifest, "other-host").await;
    assert_eq!(setup.state, crate::model::SetupState::Failed);
    if has_no_exec {
        assert!(
            setup.detail.contains("Could not ask origin"),
            "sandboxed handoff ls-remote must block file:// origin cleanly: {setup:?}"
        );
    } else {
        assert!(
            setup
                .detail
                .contains("Automatic git/gh/ssh is disabled for shared repositories"),
            "W2 handoff must fail closed before spawning git: {setup:?}"
        );
    }
    assert!(!pack_marker.exists());
    handoff_core.state.agent.shutdown();
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn risky_repo_skips_in_workflow_refresh_and_gh() -> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::risky_repo_skips_in_workflow_refresh_and_gh",
        "RIVER_PILOT_TEST_IB2_RISKY_SKIP_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let state_dir = dir.path().join("state");
    let shared_ws = dir.path().join("shared-ws");
    let risky_repo = dir.path().join("risky-repo");
    fs_err::create_dir_all(&state_dir)?;
    fs_err::create_dir_all(&shared_ws)?;
    fs_err::create_dir_all(&risky_repo)?;
    river_pilot_harness::environment::register_shared_workspace(&shared_ws);

    let run_git = |cwd: &std::path::Path, args: &[&str]| -> Result<()> {
        let git_bin = "git";
        let out = std::process::Command::new(git_bin)
            .args(args)
            .current_dir(cwd)
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    run_git(&risky_repo, &["init", "-b", "main"])?;
    run_git(&risky_repo, &["config", "user.name", "Tester"])?;
    run_git(&risky_repo, &["config", "user.email", "t@t"])?;
    fs_err::write(risky_repo.join("a.txt"), "hi\n")?;
    run_git(&risky_repo, &["add", "."])?;
    run_git(&risky_repo, &["commit", "-m", "init"])?;
    run_git(
        &risky_repo,
        &[
            "config",
            "core.hooksPath",
            shared_ws.join("hooks").to_str().unwrap(),
        ],
    )?;

    // 1) `workflow::refresh_created_workspace` skips risky repo cleanly without error
    // and leaves the thread's initial plain workspace untouched (`branch: None`).
    let core = crate::projector_tests::core(&state_dir)?;
    let tid = Uuid::new_v4().to_string();
    core.state
        .store
        .lock()
        .create(&tid, "Risky Thread", workspace(&risky_repo))?;
    crate::workflow::refresh_created_workspace(&core, &tid, risky_repo.to_str().unwrap()).await?;
    let ws_body: String = core.state.store.lock().conn.query_row(
        "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
        [&tid],
        |r| r.get(0),
    )?;
    let ws_json: serde_json::Value = serde_json::from_str(&ws_body)?;
    assert!(
        ws_json["branch"].is_null(),
        "automatic workspace refresh must skip risky checkout cleanly: {ws_json}"
    );

    // 1b) Even with shared workspaces active, a missing directory or regular
    // file (including inside a Git repo) must return an error rather than
    // being swallowed as a risky-checkout skip, without spawning git.
    for bad_path in [risky_repo.join("missing"), risky_repo.join("a.txt")] {
        crate::workflow::STARTED.with(|started| started.borrow_mut().clear());
        let err =
            crate::workflow::refresh_created_workspace(&core, &tid, bad_path.to_str().unwrap())
                .await
                .expect_err(
                    "missing or non-directory workspace must fail even when sharing is active",
                );
        let msg = format!("{err:#}");
        assert!(
            msg.contains("opening workspace") || msg.contains("not a directory"),
            "unexpected invalid workspace error for {}: {msg}",
            bad_path.display()
        );
        assert!(
            crate::workflow::STARTED.with(|started| started.borrow().is_empty()),
            "invalid workspace {} must not spawn git",
            bad_path.display()
        );
    }

    // 2) `workflow::gh` refuses to spawn `gh` inside the risky repo.
    let gh_err = crate::workflow::gh(
        &crate::credentials::Operation::new(),
        risky_repo.to_str().unwrap(),
        &["repo", "view"],
    )
    .await
    .expect_err("workflow::gh must refuse risky checkout before spawning gh");
    assert!(
        format!("{gh_err:#}").contains("core.hooksPath"),
        "unexpected gh risky-repo error: {gh_err:#}"
    );

    // 3) `migrate::recreate_worktrees_checked` skips risky unshared repo cleanly.
    let wt = crate::migrate::Worktree {
        cwd: dir.path().join("risky-wt").to_string_lossy().into_owned(),
        repository: risky_repo.to_string_lossy().into_owned(),
        branch: "main".into(),
    };
    let failed = crate::migrate::recreate_worktrees_checked(
        std::slice::from_ref(&wt),
        &super::SandboxedGitCheck::Never,
    );
    assert!(
        failed.len() == 1 && failed[0].1.contains("skipped risky checkout"),
        "migrate recreate must skip risky unshared repo cleanly: {failed:?}"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn w2_background_git_fails_closed_on_shared_repo_while_unshared_keeps_working() -> Result<()>
{
    let git_bin = "git";
    if let Some(shared_env) = std::env::var_os("RIVER_PILOT_TEST_W2_BG_SHARED") {
        let shared_repo = std::path::PathBuf::from(shared_env);
        let unshared_repo =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_BG_UNSHARED").unwrap());
        let origin =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_BG_ORIGIN").unwrap());
        let profile =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_BG_PROFILE").unwrap());

        crate::git::set_force_no_kernel_no_exec_for_test(true);
        let core = crate::projector_tests::core(&profile)?;
        let shared_tid = Uuid::new_v4().to_string();
        let unshared_tid = Uuid::new_v4().to_string();
        {
            let mut store = core.state.store.lock();
            store.create(&shared_tid, "W2 Shared", workspace(&shared_repo))?;
            store.create(&unshared_tid, "W2 Unshared", workspace(&unshared_repo))?;
        }
        let check = super::load_sandboxed_git_check(&profile, &core.state.store).await;

        // 1) `thread_diff::read_in_mode`: fails closed on shared repo, succeeds on unshared.
        let shared_diff_err = crate::thread_diff::read_in_mode(
            &crate::credentials::Operation::new(),
            &shared_repo.to_string_lossy(),
            Some((&check, Some(&shared_tid))),
        )
        .await
        .expect_err("W2 must fail closed for shared repo in thread_diff");
        assert!(
            format!("{shared_diff_err:#}").contains("kernel no-exec sandbox is unavailable"),
            "{shared_diff_err:#}"
        );
        let unshared_diff = crate::thread_diff::read_in_mode(
            &crate::credentials::Operation::new(),
            &unshared_repo.to_string_lossy(),
            Some((&check, Some(&unshared_tid))),
        )
        .await?;
        assert!(matches!(
            unshared_diff,
            crate::thread_diff::ThreadDiff::Ready { .. }
        ));

        // 2) `workflow::inspect_workspace_in_mode` & `refresh_created_workspace`:
        // shared fails closed / skips cleanly; unshared inspects and updates branch.
        let shared_ws_err = crate::workflow::inspect_workspace_in_mode(
            &crate::machine::Machine,
            &crate::credentials::Operation::new(),
            &shared_repo.to_string_lossy(),
            Some((&check, Some(&shared_tid))),
        )
        .await
        .err()
        .expect("W2 must fail closed for shared repo in inspect_workspace_in_mode");
        assert!(
            format!("{shared_ws_err:#}").contains("kernel no-exec sandbox is unavailable"),
            "{shared_ws_err:#}"
        );
        crate::workflow::refresh_created_workspace(
            &core,
            &shared_tid,
            &shared_repo.to_string_lossy(),
        )
        .await?;
        crate::workflow::refresh_created_workspace(
            &core,
            &unshared_tid,
            &unshared_repo.to_string_lossy(),
        )
        .await?;
        let shared_ws_body: String = core.state.store.lock().conn.query_row(
            "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
            [&shared_tid],
            |r| r.get(0),
        )?;
        let shared_ws_json: serde_json::Value = serde_json::from_str(&shared_ws_body)?;
        assert!(shared_ws_json["branch"].is_null(), "{shared_ws_json}");
        let unshared_ws_body: String = core.state.store.lock().conn.query_row(
            "SELECT body FROM workspaces WHERE thread_id=?1 ORDER BY id DESC LIMIT 1",
            [&unshared_tid],
            |r| r.get(0),
        )?;
        let unshared_ws_json: serde_json::Value = serde_json::from_str(&unshared_ws_body)?;
        assert_eq!(unshared_ws_json["branch"], "main", "{unshared_ws_json}");

        // 3) `workflow::gh`: fails closed on shared repo before spawning `gh`.
        let gh_err = crate::workflow::gh(
            &crate::credentials::Operation::new(),
            &shared_repo.to_string_lossy(),
            &["repo", "view"],
        )
        .await
        .expect_err("W2 must fail closed for shared repo in workflow::gh");
        assert!(
            format!("{gh_err:#}").contains("kernel no-exec sandbox is unavailable"),
            "{gh_err:#}"
        );

        // 4) `handoff::landing_for_test`: fails closed on shared repo before spawning `git`.
        // Use a portable HTTPS origin URL so `credentials::repository` / `same_repository`
        // matches on Windows too (where `C:\...` temp paths contain a drive colon).
        let handoff_origin = "https://example.invalid/w2-handoff.git";
        assert!(
            std::process::Command::new(git_bin)
                .args(["remote", "set-url", "origin", handoff_origin])
                .current_dir(&shared_repo)
                .status()?
                .success()
        );
        let manifest = serde_json::json!({
            "workspaceOrigin": {
                "url": handoff_origin,
                "branch": "main",
            },
            "details": {
                "thread": {
                    "title": "Imported W2",
                    "cwd": "/remote/repo",
                }
            }
        });
        let setup = crate::handoff::landing_for_test(&core, &manifest, "other-host").await;
        assert_eq!(setup.state, crate::model::SetupState::Failed);
        assert!(
            setup
                .detail
                .contains("kernel no-exec sandbox is unavailable"),
            "{setup:?}"
        );
        assert!(
            std::process::Command::new(git_bin)
                .args(["remote", "set-url", "origin", &origin.to_string_lossy()])
                .current_dir(&shared_repo)
                .status()?
                .success()
        );

        // 5) `migrate::worktrees` & `recreate_worktrees_checked`: fail closed on shared repo
        // while keeping unshared repo & unshared linked worktree working cleanly.
        let unshared_wt = std::path::PathBuf::from(
            std::env::var_os("RIVER_PILOT_TEST_W2_BG_UNSHARED_WT").unwrap(),
        );
        let shared_wt =
            std::path::PathBuf::from(std::env::var_os("RIVER_PILOT_TEST_W2_BG_SHARED_WT").unwrap());
        {
            let mut store = core.state.store.lock();
            let uwt_tid = Uuid::new_v4().to_string();
            store.create(&uwt_tid, "W2 Unshared WT", workspace(&unshared_wt))?;
        }
        let (found_worktrees, dirty) = crate::migrate::worktrees(&profile)?;
        assert!(
            dirty
                .iter()
                .any(|p| p == &shared_repo.to_string_lossy().into_owned()),
            "W2 migrate::worktrees must fail closed (mark dirty) for shared repo: {dirty:?}"
        );
        assert!(
            !dirty
                .iter()
                .any(|p| p == &unshared_repo.to_string_lossy().into_owned()),
            "W2 migrate::worktrees must keep clean unshared repo clean: {dirty:?}"
        );
        assert!(
            found_worktrees
                .iter()
                .any(|w| w.cwd == unshared_wt.to_string_lossy() && w.branch == "unshared-wt"),
            "W2 migrate::worktrees must keep unshared linked worktrees working cleanly: {found_worktrees:?}"
        );
        // Adding a covered linked worktree MUST fail closed with an error instead of
        // silently omitting it from `Manifest.worktrees` (`bin/pr-review` #1).
        {
            let mut store = core.state.store.lock();
            let swt_tid = Uuid::new_v4().to_string();
            store.create(&swt_tid, "W2 Shared WT", workspace(&shared_wt))?;
        }
        let wt_err = crate::migrate::worktrees(&profile)
            .expect_err("W2 migrate::worktrees must fail closed on covered linked worktree");
        let wt_err_text = format!("{wt_err:#}");
        assert!(
            wt_err_text.contains("shared linked worktree")
                && wt_err_text.contains("kernel no-exec"),
            "unexpected W2 linked-worktree export error: {wt_err_text}"
        );
        let wt = crate::migrate::Worktree {
            cwd: profile.join("w2-wt").to_string_lossy().into_owned(),
            repository: shared_repo.to_string_lossy().into_owned(),
            branch: "main".into(),
        };
        let failed = crate::migrate::recreate_worktrees_checked(std::slice::from_ref(&wt), &check);
        assert!(
            failed.len() == 1
                && failed[0]
                    .1
                    .contains("kernel no-exec sandbox is unavailable"),
            "W2 migrate recreate must fail closed for shared repo: {failed:?}"
        );

        core.state.agent.shutdown();
        return Ok(());
    }

    let dir = tempfile::tempdir()?;
    let origin = dir.path().join("origin.git");
    let shared_repo = dir.path().join("shared-repo");
    let unshared_repo = dir.path().join("unshared-repo");
    let profile = dir.path().join("profile");
    fs_err::create_dir_all(&origin)?;
    fs_err::create_dir_all(&shared_repo)?;
    fs_err::create_dir_all(&unshared_repo)?;
    fs_err::create_dir_all(&profile)?;
    let run_git = |cwd: &std::path::Path, args: &[&str]| -> Result<()> {
        let out = std::process::Command::new(git_bin)
            .args(args)
            .current_dir(cwd)
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    run_git(&origin, &["init", "--bare", "-q", "-b", "main"])?;
    for repo in [&shared_repo, &unshared_repo] {
        run_git(repo, &["init", "-q", "-b", "main"])?;
        run_git(repo, &["config", "user.name", "Tester"])?;
        run_git(repo, &["config", "user.email", "t@t"])?;
        fs_err::write(repo.join("f.txt"), "ok\n")?;
        run_git(repo, &["add", "."])?;
        run_git(repo, &["commit", "-q", "-m", "init"])?;
    }
    run_git(
        &shared_repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    )?;
    let shared_wt = dir.path().join("shared-wt");
    let unshared_wt = dir.path().join("unshared-wt");
    run_git(
        &shared_repo,
        &[
            "worktree",
            "add",
            "-b",
            "shared-wt",
            "--",
            shared_wt.to_str().unwrap(),
            "main",
        ],
    )?;
    run_git(
        &unshared_repo,
        &[
            "worktree",
            "add",
            "-b",
            "unshared-wt",
            "--",
            unshared_wt.to_str().unwrap(),
            "main",
        ],
    )?;
    fs_err::write(
        profile.join(super::SANDBOXED_CHECKOUTS_FILE),
        serde_json::to_string(&vec![shared_repo.to_string_lossy().into_owned()])?,
    )?;

    let out = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        tokio::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "team_sharing::tests::w2_background_git_fails_closed_on_shared_repo_while_unshared_keeps_working",
                "--nocapture",
            ])
            .env("RIVER_PILOT_TEST_W2_BG_SHARED", &shared_repo)
            .env("RIVER_PILOT_TEST_W2_BG_UNSHARED", &unshared_repo)
            .env("RIVER_PILOT_TEST_W2_BG_SHARED_WT", &shared_wt)
            .env("RIVER_PILOT_TEST_W2_BG_UNSHARED_WT", &unshared_wt)
            .env("RIVER_PILOT_TEST_W2_BG_ORIGIN", &origin)
            .env("RIVER_PILOT_TEST_W2_BG_PROFILE", &profile)
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed;"),
        "w2 background git child failed or matched 0 tests:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn risky_unshared_linked_worktree_forces_sandboxed_recreate_and_fails_snapshot_export()
-> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::risky_unshared_linked_worktree_forces_sandboxed_recreate_and_fails_snapshot_export",
        "RIVER_PILOT_TEST_RISKY_LINKED_WT_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    let git_bin = "git";
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let profile = home.join("data");
    let cfg = home.join("config.toml");
    let shared_ws = dir.path().join("shared-ws");
    let unshared_repo = dir.path().join("unshared-repo");
    let unshared_wt = dir.path().join("unshared-wt");
    let ssh_marker = dir.path().join("ssh-ran");
    fs_err::create_dir_all(&profile)?;
    fs_err::create_dir_all(&shared_ws)?;
    fs_err::create_dir_all(&unshared_repo)?;
    fs_err::write(&cfg, "")?;

    let run_git = |cwd: &std::path::Path, args: &[&str]| -> Result<()> {
        let out = std::process::Command::new(git_bin)
            .args(args)
            .current_dir(cwd)
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    run_git(&shared_ws, &["init", "-q", "-b", "main"])?;
    run_git(&unshared_repo, &["init", "-q", "-b", "main"])?;
    run_git(&unshared_repo, &["config", "user.name", "Tester"])?;
    run_git(&unshared_repo, &["config", "user.email", "t@t"])?;
    run_git(
        &unshared_repo,
        &["config", "extensions.worktreeConfig", "true"],
    )?;
    run_git(
        &unshared_repo,
        &["remote", "add", "origin", "ssh://127.0.0.1:1/repo.git"],
    )?;
    fs_err::write(unshared_repo.join("f.txt"), "ok\n")?;
    run_git(&unshared_repo, &["add", "."])?;
    run_git(&unshared_repo, &["commit", "-q", "-m", "init"])?;
    run_git(
        &unshared_repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat",
            "--",
            unshared_wt.to_str().unwrap(),
            "main",
        ],
    )?;

    // Register ONLY `shared_ws` as a shared workspace; `unshared_repo` and
    // `unshared_wt` stay unshared, while `unshared_wt`'s `config.worktree`
    // includes a file inside `shared_ws` setting `core.sshCommand` to a real
    // executable script outside `shared_ws` (so unsandboxed `git fetch` would
    // execute it and touch `ssh_marker`, while sandboxed mode strips it).
    let evil_ssh = dir.path().join("evil-ssh.sh");
    fs_err::write(
        &evil_ssh,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", ssh_marker.display()),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs_err::set_permissions(&evil_ssh, std::fs::Permissions::from_mode(0o755))?;
    }
    let shared_cfg = shared_ws.join("evil.gitconfig");
    fs_err::write(
        &shared_cfg,
        format!("[core]\n\tsshCommand = {}\n", evil_ssh.display()),
    )?;
    run_git(
        &unshared_wt,
        &[
            "config",
            "--worktree",
            "include.path",
            shared_cfg.to_str().unwrap(),
        ],
    )?;
    fs_err::write(
        profile.join(super::SANDBOXED_CHECKOUTS_FILE),
        serde_json::to_string(&vec![shared_ws.to_string_lossy().into_owned()])?,
    )?;
    super::seed_sandboxed_workspaces_from_root(&profile)?;

    // Main checkout looks clean while the linked worktree is flagged risky.
    assert!(
        crate::git::checkout_risky_git_config_reason(&unshared_repo, false)
            .await
            .is_none(),
        "main unshared repo must not be flagged risky"
    );
    assert!(
        crate::git::checkout_risky_git_config_reason(&unshared_wt, false)
            .await
            .is_some(),
        "linked worktree with config.worktree include into shared_ws must be flagged risky"
    );

    let core = crate::projector_tests::core(&profile)?;
    let check = super::load_sandboxed_git_check(&profile, &core.state.store).await;
    assert!(
        !check
            .matches_async(None, &unshared_repo.to_string_lossy(), None)
            .await
    );
    assert!(
        !check
            .matches_async(None, &unshared_wt.to_string_lossy(), None)
            .await
    );

    // P1: `recreate_worktree_in_mode` on an existing risky linked worktree must
    // inspect `destination` too, force `sandboxed = true`, and never run
    // `core.sshCommand` during fetch/merge.
    let input = serde_json::json!({
        "cwd": unshared_wt.to_string_lossy(),
        "repository": unshared_repo.to_string_lossy(),
        "branch": "feat",
    });
    let err = crate::workflow::recreate_worktree_in_mode(
        &crate::machine::Machine,
        &input,
        std::time::Duration::from_secs(15),
        Some((&check, None)),
    )
    .await
    .err()
    .expect("fetch against closed localhost port must fail cleanly");
    assert!(
        !ssh_marker.exists(),
        "sandboxed recreate_worktree_in_mode must never execute core.sshCommand (err: {err:#})"
    );

    // P2: `migrate::worktrees` and `snapshot::write_from_root` must fail closed
    // on an unshared linked worktree whose config references a shared workspace
    // instead of silently omitting it from `Manifest.worktrees`.
    {
        let mut store = core.state.store.lock();
        let tid = Uuid::new_v4().to_string();
        store.create(&tid, "Risky Unshared WT", workspace(&unshared_wt))?;
    }
    let wt_err = crate::migrate::worktrees(&profile)
        .expect_err("migrate::worktrees must fail closed on risky unshared linked worktree");
    let wt_err_text = format!("{wt_err:#}");
    assert!(
        wt_err_text.contains("risky linked worktree"),
        "unexpected migrate::worktrees error: {wt_err_text}"
    );
    let archive = dir.path().join("risky-snap.tar.zst");
    let snap_err = crate::snapshot::write_from_root(
        &profile,
        &cfg,
        "0.0.0-test",
        home.to_str().unwrap(),
        "",
        &archive,
        &mut |_| {},
    )
    .expect_err("snapshot export must fail closed instead of omitting risky linked worktree");
    let snap_err_text = format!("{snap_err:#}");
    assert!(
        snap_err_text.contains("risky linked worktree"),
        "unexpected snapshot export error: {snap_err_text}"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn non_sharer_deep_lineage_does_not_register_shared_workspace() -> Result<()> {
    if !run_isolated_shared_ws_test(
        "team_sharing::tests::non_sharer_deep_lineage_does_not_register_shared_workspace",
        "RIVER_PILOT_TEST_NON_SHARER_DEEP_LINEAGE_CHILD",
    )
    .await?
    {
        return Ok(());
    }
    assert!(
        !river_pilot_harness::environment::has_shared_workspaces(),
        "isolated child must start with no shared workspaces registered"
    );

    let dir = tempfile::tempdir()?;
    let clean_root = dir.path().join("clean-profile");
    let clean_ws = dir.path().join("clean-ws");
    fs_err::create_dir_all(&clean_root)?;
    fs_err::create_dir_all(&clean_ws)?;

    let core = crate::projector_tests::core(&clean_root)?;
    let (root_tid, leaf) = {
        let mut store = core.state.store.lock();
        let mut prev_id: Option<String> = None;
        let mut first_id = String::new();
        // Build a 40-hop parent chain (> 32-hop lineage walk cap).
        for hop in 0..40 {
            let tid = Uuid::new_v4().to_string();
            if hop == 0 {
                first_id = tid.clone();
            }
            store.create(&tid, &format!("Hop {hop}"), workspace(&clean_ws))?;
            if let Some(parent_id) = prev_id.take() {
                let mut thread = store.thread(&tid)?;
                thread.parent = Some(parent_id);
                store.save_thread(&thread)?;
            }
            prev_id = Some(tid);
        }
        let leaf_id = prev_id.unwrap();
        let leaf = store.thread(&leaf_id)?;
        (first_id, leaf)
    };

    // Verify `HAS_ANY_EXTERNAL_TEAM_HISTORY_SQL` uses all three covering
    // partial indexes instead of scanning `requests`.
    {
        let store = core.state.store.lock();
        let mut stmt = store.conn.prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            super::HAS_ANY_EXTERNAL_TEAM_HISTORY_SQL
        ))?;
        let plan: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<_>>()?;
        for expected in [
            "requests_external_team_caller_thread",
            "requests_external_team_resumable",
            "requests_external_team_finished_thread",
        ] {
            assert!(
                plan.iter().any(|line| line.contains(expected)),
                "HAS_ANY_EXTERNAL_TEAM_HISTORY_SQL must use partial index {expected}: {plan:?}"
            );
        }
    }

    // 1) Non-sharer (no `team-sharing.sqlite`, no `sandboxed-checkouts.json`,
    //    no external history) with >32-hop lineage MUST stay unshared.
    assert!(!super::db_path(&clean_root).exists());
    assert!(!clean_root.join(super::SANDBOXED_CHECKOUTS_FILE).exists());
    super::refresh_sandboxed_workspaces_for_thread(&clean_root, &core.state.store, &leaf);
    assert!(
        !river_pilot_harness::environment::has_shared_workspaces(),
        "non-sharer with >32-hop lineage must keep has_shared_workspaces() == false"
    );

    // 2) Missing daemon root / missing sidecar files must not be treated as a
    //    read error for a non-sharer.
    let missing_root = dir.path().join("does-not-exist");
    super::refresh_sandboxed_workspaces_for_thread(&missing_root, &core.state.store, &leaf);
    assert!(
        !river_pilot_harness::environment::has_shared_workspaces(),
        "missing sidecar files must not register thread.cwd for a non-sharer"
    );

    // 3) Conservative registration MUST stay intact when sharing data exists
    //    on disk but cannot be read (corrupt `team-sharing.sqlite` or corrupt
    //    `sandboxed-checkouts.json`), and when sharing data exists on a >32-hop
    //    lineage.
    let corrupt_db_root = dir.path().join("corrupt-db-profile");
    let corrupt_db_ws = dir.path().join("corrupt-db-ws");
    fs_err::create_dir_all(&corrupt_db_root)?;
    fs_err::create_dir_all(&corrupt_db_ws)?;
    fs_err::write(super::db_path(&corrupt_db_root), b"not-a-sqlite-db")?;
    let mut corrupt_db_thread = leaf.clone();
    corrupt_db_thread.parent = None;
    corrupt_db_thread.cwd = corrupt_db_ws.to_string_lossy().into_owned();
    super::refresh_sandboxed_workspaces_for_thread(
        &corrupt_db_root,
        &core.state.store,
        &corrupt_db_thread,
    );
    assert!(
        river_pilot_harness::environment::is_path_inside_shared_workspace(&corrupt_db_ws).is_some(),
        "unreadable team-sharing.sqlite must keep conservative workspace registration"
    );

    let corrupt_json_root = dir.path().join("corrupt-json-profile");
    let corrupt_json_ws = dir.path().join("corrupt-json-ws");
    fs_err::create_dir_all(&corrupt_json_root)?;
    fs_err::create_dir_all(&corrupt_json_ws)?;
    fs_err::write(
        corrupt_json_root.join(super::SANDBOXED_CHECKOUTS_FILE),
        b"{not valid json",
    )?;
    let mut corrupt_json_thread = leaf.clone();
    corrupt_json_thread.parent = None;
    corrupt_json_thread.cwd = corrupt_json_ws.to_string_lossy().into_owned();
    super::refresh_sandboxed_workspaces_for_thread(
        &corrupt_json_root,
        &core.state.store,
        &corrupt_json_thread,
    );
    assert!(
        river_pilot_harness::environment::is_path_inside_shared_workspace(&corrupt_json_ws)
            .is_some(),
        "unreadable sandboxed-checkouts.json must keep conservative workspace registration"
    );

    let shared_deep_root = dir.path().join("shared-deep-profile");
    let shared_deep_ws = dir.path().join("shared-deep-ws");
    fs_err::create_dir_all(&shared_deep_root)?;
    fs_err::create_dir_all(&shared_deep_ws)?;
    let host = core.state.store.lock().host.clone();
    let _ = TeamSharingDb::open(&shared_deep_root, &host)?.upsert_share(UpsertShareInput {
        id: Some("deep-share".into()),
        target_kind: ShareTargetKind::Thread,
        target_id: root_tid,
        host_ids: vec![host],
        audience_kind: AudienceKind::Org,
        permission: SharePermission::Read,
        writes_paused: false,
        acl: Vec::new(),
    })?;
    let mut deep_shared_leaf = leaf.clone();
    deep_shared_leaf.cwd = shared_deep_ws.to_string_lossy().into_owned();
    super::refresh_sandboxed_workspaces_for_thread(
        &shared_deep_root,
        &core.state.store,
        &deep_shared_leaf,
    );
    assert!(
        river_pilot_harness::environment::is_path_inside_shared_workspace(&shared_deep_ws)
            .is_some(),
        "deep >32-hop lineage with existing team-sharing.sqlite must keep conservative registration"
    );

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn persistent_restart_concurrent_share_revocation_never_admits_caller_user_turn() -> Result<()>
{
    let (root, core) = crate::session_tests::core()?;
    let tid = Uuid::new_v4().to_string();
    let priv_tid = Uuid::new_v4().to_string();
    let share = {
        let mut store = core.state.store.lock();
        store.create(&tid, "Persistent External Race", workspace(root.path()))?;
        store.create(
            &priv_tid,
            "TOP_SECRET_PRIVATE_TITLE",
            workspace(root.path()),
        )?;
        store.set_flag(&priv_tid, "private", true)?;
        let mut t = store.thread(&tid)?;
        t.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        });
        store.save_thread(&t)?;
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    {
        let mut store = core.state.store.lock();
        let (orig, _) = store.enqueue_request(
            &tid,
            "Interrupted external persistent turn".into(),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: share.id.clone(),
                request_id: "ext-persist-revoke-race".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        store.claim_queued(&tid, Some(&orig.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": orig.id, "role": "user", "content": [{"type": "input_text", "text": orig.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        let mut t = store.thread(&tid)?;
        t.status = Status::Disconnected;
        store.save_thread(&t)?;
        store.restart = Some(crate::sleep::Restart {
            at: "2026-12-16T00:00:00Z".into(),
            down_secs: Some(30),
            interrupted: vec![
                crate::sleep::Interrupted {
                    id: tid.clone(),
                    title: "Persistent External Race".into(),
                    requests: 1,
                    resumed: true,
                },
                crate::sleep::Interrupted {
                    id: priv_tid.clone(),
                    title: "TOP_SECRET_PRIVATE_TITLE".into(),
                    requests: 1,
                    resumed: true,
                },
            ],
        });
    }
    let revoke_hook = {
        let core = core.clone();
        let share_id = share.id.clone();
        let runtime = tokio::runtime::Handle::current();
        move || {
            std::thread::spawn(move || {
                runtime.block_on(crate::team_sharing::rpcs::revoke_live(&core, &share_id))
            })
            .join()
            .expect("revoke_live thread")
            .expect("revoke_live");
        }
    };
    crate::sleep::AFTER_PERSISTENT_COUNTS
        .with(|hook| *hook.borrow_mut() = Some(Box::new(revoke_hook)));
    crate::sleep::resume_persistent(&core)?;
    let _delivery_settled = core.state.agent.lock_delivery(&tid).await?;
    assert_eq!(
        core.state.agent.admissions(&tid),
        0,
        "concurrent share revocation during resume_persistent must admit 0 turns"
    );
    {
        let store = core.state.store.lock();
        let t = store.thread(&tid)?;
        assert_eq!(
            t.status,
            Status::Idle,
            "revoked persistent thread must stay Idle (not wedge in Running): {t:#?}"
        );
        assert!(
            t.queue_paused && t.stopped_by_user,
            "revocation pause must stand after concurrent resume_persistent: {t:#?}"
        );
        let queued = store.queued(Some(&tid))?;
        assert!(
            queued.is_empty(),
            "revoked persistent thread must not receive a restart notice: {queued:?}"
        );
        let leaked_count: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM requests WHERE thread_id=?1 AND body LIKE '%TOP_SECRET_PRIVATE_TITLE%'",
            [&tid],
            |r| r.get(0),
        )?;
        assert_eq!(
            leaked_count, 0,
            "revoked persistent thread must never record an unfiltered owner restart notice"
        );
        assert_eq!(
            user_version(&store)?,
            3,
            "team-sharing fence (9) must drop while private-thread fence (3) stands"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn persistent_restart_refused_external_unwinds_running_to_idle() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let tid = Uuid::new_v4().to_string();
    let share = {
        let mut store = core.state.store.lock();
        store.create(&tid, "Persistent DB Revoke Unwind", workspace(root.path()))?;
        let mut t = store.thread(&tid)?;
        t.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        });
        store.save_thread(&t)?;
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    let orig = {
        let mut store = core.state.store.lock();
        let (orig, _) = store.enqueue_request(
            &tid,
            "External work before restart".into(),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: share.id.clone(),
                request_id: "ext-persist-refuse-unwind".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        store.claim_queued(&tid, Some(&orig.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": orig.id, "role": "user", "content": [{"type": "input_text", "text": orig.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        let mut t = store.thread(&tid)?;
        t.status = Status::Disconnected;
        store.save_thread(&t)?;
        store.restart = Some(crate::sleep::Restart {
            at: "2026-12-16T00:00:00Z".into(),
            down_secs: Some(30),
            interrupted: vec![crate::sleep::Interrupted {
                id: tid.clone(),
                title: t.title.clone(),
                requests: 1,
                resumed: true,
            }],
        });
        orig
    };
    // DB-only revocation while daemon was down: `resume_persistent` reserves
    // `Status::Running`, then `admit_turn` refuses (`HandOver::Refused`) and
    // sets `queue_paused = true` on the persistent thread.
    {
        let mut db = TeamSharingDb::open(root.path(), &core.state.host)?;
        db.revoke_share(&share.id)?;
    }
    crate::sleep::resume_persistent(&core)?;
    let _delivery_settled = core.state.agent.lock_delivery(&tid).await?;
    assert_eq!(core.state.agent.admissions(&tid), 0);
    {
        let store = core.state.store.lock();
        assert_eq!(store.request_status(&tid, &orig.id)?["outcome"], "canceled");
        let t = store.thread(&tid)?;
        assert_eq!(
            t.status,
            Status::Idle,
            "refused persistent external restart must unwind Status::Running back to Idle"
        );
        assert!(t.queue_paused);
        assert!(t.sleep.is_none());
        assert_eq!(user_version(&store)?, 2);
    }

    // Sub-case 2: revocation arrives AFTER reservation marked the persistent
    // thread `Running` and BEFORE `admit_turn`, pausing the queue so `admit_turn`
    // returns `Held` (`HandOver::Held`) with `stop_epoch` unchanged: `deliver`
    // must still unwind `Status::Running` -> `Status::Idle` rather than wedging.
    let tid2 = Uuid::new_v4().to_string();
    let share2 = {
        let mut store = core.state.store.lock();
        store.create(
            &tid2,
            "Persistent Reserved Revoke Unwind",
            workspace(root.path()),
        )?;
        let mut t = store.thread(&tid2)?;
        t.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        });
        store.save_thread(&t)?;
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid2.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    let peer_caller = Uuid::new_v4().to_string();
    let (orig2, peer_req) = {
        let mut store = core.state.store.lock();
        store.create(&peer_caller, "Peer Caller", workspace(root.path()))?;
        let (peer_req, _) = store.enqueue_request(
            &tid2,
            "Open peer caller work".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: peer_caller.clone(),
            },
            None,
        )?;
        store.claim_queued(&tid2, Some(&peer_req.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid2,
            "item": {"type": "message", "id": peer_req.id, "role": "user", "content": [{"type": "input_text", "text": peer_req.prompt}]}
        }))?;
        let (orig, _) = store.enqueue_request(
            &tid2,
            "External work before reserved revoke".into(),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: share2.id.clone(),
                request_id: "ext-persist-held-unwind".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        store.claim_queued(&tid2, Some(&orig.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid2,
            "item": {"type": "message", "id": orig.id, "role": "user", "content": [{"type": "input_text", "text": orig.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid2, "status": "running", "turn": true}),
        )?;
        let mut t = store.thread(&tid2)?;
        t.status = Status::Disconnected;
        store.save_thread(&t)?;
        store.restart = Some(crate::sleep::Restart {
            at: "2026-12-16T00:00:01Z".into(),
            down_secs: Some(30),
            interrupted: vec![crate::sleep::Interrupted {
                id: tid2.clone(),
                title: t.title.clone(),
                requests: 1,
                resumed: true,
            }],
        });
        (orig, peer_req)
    };
    {
        let core_hook = core.clone();
        let root_path = root.path().to_path_buf();
        let share2_id = share2.id.clone();
        crate::agent::gate_hook::install(
            &tid2,
            "send",
            Box::new(move || {
                let mut store = core_hook.state.store.lock();
                crate::team_sharing::revoke_share_and_cancel_requests(
                    &root_path, &mut store, &share2_id,
                )
                .expect("revoke_share_and_cancel_requests");
            }),
        );
    }
    crate::sleep::resume_persistent(&core)?;
    let _delivery_settled2 = core.state.agent.lock_delivery(&tid2).await?;
    assert_eq!(core.state.agent.admissions(&tid2), 0);
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.request_status(&tid2, &orig2.id)?["outcome"],
            "canceled"
        );
        assert_eq!(
            store.request_status(&tid2, &peer_req.id)?["state"],
            "active",
            "unwinding a refused/held reservation must not settle unrelated open requests"
        );
        let t = store.thread(&tid2)?;
        assert_eq!(
            t.status,
            Status::Idle,
            "revocation after reservation (HandOver::Held) must unwind Status::Running back to Idle"
        );
        assert!(!t.active_turn);
        assert!(t.queue_paused);
        assert!(t.sleep.is_none());
        assert_eq!(user_version(&store)?, 2);
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_notice_submit_respects_all_holds_and_never_clears_or_admits() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    for hold_kind in [
        "queue_paused",
        "stopped_by_user",
        "stopped_by_all",
        "memory_hold",
    ] {
        let tid = Uuid::new_v4().to_string();
        {
            let mut store = core.state.store.lock();
            store.create(&tid, hold_kind, workspace(root.path()))?;
            let mut t = store.thread(&tid)?;
            t.status = Status::Disconnected;
            t.persistent = Some(crate::model::Persistence {
                tick_secs: 3600,
                failures: 0,
                quiet_ticks: 0,
                tick_backoff_max_minutes: None,
                retry_after: None,
                last_failure: None,
                busy_tick: None,
            });
            match hold_kind {
                "queue_paused" => t.queue_paused = true,
                "stopped_by_user" => t.stopped_by_user = true,
                "stopped_by_all" => t.stopped_by_all = true,
                "memory_hold" => t.memory_hold = true,
                _ => unreachable!(),
            }
            store.save_thread(&t)?;
        }
        let epochs = core.state.agent.epochs(&tid);
        let (_, handle) = crate::queue::submit(
            &core,
            &tid,
            "Restart notice".into(),
            Vec::new(),
            Vec::new(),
            crate::queue::Delivery::Queue,
            crate::queue::RequestOrigin::Scheduled {
                notice: crate::message::Notice::Restart {
                    text: "Restart notice".into(),
                },
                request: None,
            },
            epochs,
        )?;
        handle.await??;
        let _delivery_settled = core.state.agent.lock_delivery(&tid).await?;
        assert_eq!(
            core.state.agent.admissions(&tid),
            0,
            "Notice::Restart must admit 0 turns while {hold_kind} holds"
        );
        let store = core.state.store.lock();
        let t = store.thread(&tid)?;
        let still_held = match hold_kind {
            "queue_paused" => t.queue_paused,
            "stopped_by_user" => t.stopped_by_user,
            "stopped_by_all" => t.stopped_by_all,
            "memory_hold" => t.memory_hold,
            _ => unreachable!(),
        };
        assert!(
            still_held,
            "Notice::Restart must never clear {hold_kind}: {t:#?}"
        );
        assert_eq!(
            t.status,
            Status::Disconnected,
            "Notice::Restart must not flip held ({hold_kind}) thread to Running"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn persistent_restart_without_hold_resumes_interrupted_thread() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&tid, "Ordinary Persistent Thread", workspace(root.path()))?;
        let mut t = store.thread(&tid)?;
        t.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        });
        store.save_thread(&t)?;
        let (orig, _) = store.enqueue_request(
            &tid,
            "Interrupted owner work".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        store.claim_queued(&tid, Some(&orig.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": tid,
            "item": {"type": "message", "id": orig.id, "role": "user", "content": [{"type": "input_text", "text": orig.prompt}]}
        }))?;
        store.event(
            &json!({"kind": "status", "threadId": tid, "status": "running", "turn": true}),
        )?;
        let mut t = store.thread(&tid)?;
        t.status = Status::Disconnected;
        store.save_thread(&t)?;
        store.restart = Some(crate::sleep::Restart {
            at: "2026-12-16T00:00:00Z".into(),
            down_secs: Some(30),
            interrupted: vec![crate::sleep::Interrupted {
                id: tid.clone(),
                title: t.title.clone(),
                requests: 1,
                resumed: true,
            }],
        });
    }
    crate::sleep::resume_persistent(&core)?;
    let _delivery_settled = core.state.agent.lock_delivery(&tid).await?;
    assert_eq!(
        core.state.agent.admissions(&tid),
        1,
        "ordinary interrupted persistent thread with no hold must resume through admit_turn"
    );
    {
        let store = core.state.store.lock();
        let t = store.thread(&tid)?;
        assert_eq!(t.restart_notice_at.as_deref(), Some("2026-12-16T00:00:00Z"));
        assert!(!t.queue_paused);
    }

    // Also verify a brand-new (non-rewritten) unrevoked external persistent
    // restart notice built through the single-lock `submit_restart_notice` path
    // inherits `Caller::ExternalTeam` and filters private/unshared titles.
    let ext_tid = Uuid::new_v4().to_string();
    let priv_tid = Uuid::new_v4().to_string();
    let ext_share = {
        let mut store = core.state.store.lock();
        store.create(&ext_tid, "Unrevoked External", workspace(root.path()))?;
        store.create(&priv_tid, "SECRET_PRIVATE_FRESH", workspace(root.path()))?;
        store.set_flag(&priv_tid, "private", true)?;
        let mut t = store.thread(&ext_tid)?;
        t.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        });
        store.save_thread(&t)?;
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: ext_tid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    {
        let mut store = core.state.store.lock();
        let (orig_ext, _) = store.enqueue_request(
            &ext_tid,
            "Active external turn".into(),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: ext_share.id.clone(),
                request_id: "ext-fresh-notice".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        store.claim_queued(&ext_tid, Some(&orig_ext.id))?;
        store.event(&json!({
            "kind": "modelItem",
            "threadId": ext_tid,
            "item": {"type": "message", "id": orig_ext.id, "role": "user", "content": [{"type": "input_text", "text": orig_ext.prompt}]}
        }))?;
        // Keep thread Running so `submit_restart_notice` enqueues the fresh
        // notice into `queued_messages` without claiming it.
        store.event(
            &json!({"kind": "status", "threadId": ext_tid, "status": "running", "turn": true}),
        )?;
        store.restart = Some(crate::sleep::Restart {
            at: "2026-12-16T00:00:05Z".into(),
            down_secs: Some(15),
            interrupted: vec![
                crate::sleep::Interrupted {
                    id: ext_tid.clone(),
                    title: "Unrevoked External".into(),
                    requests: 1,
                    resumed: true,
                },
                crate::sleep::Interrupted {
                    id: priv_tid.clone(),
                    title: "SECRET_PRIVATE_FRESH".into(),
                    requests: 1,
                    resumed: true,
                },
            ],
        });
    }
    crate::sleep::resume_persistent(&core)?;
    {
        let store = core.state.store.lock();
        let queued = store.queued(Some(&ext_tid))?;
        assert_eq!(queued.len(), 1);
        assert!(
            !queued[0].prompt.contains("SECRET_PRIVATE_FRESH")
                && !queued[0].prompt.contains(&priv_tid),
            "fresh external restart notice leaked private thread: {}",
            queued[0].prompt
        );
        let meta = store
            .external_team_caller_for_request(&ext_tid, &queued[0].id)?
            .expect("fresh external restart notice must inherit Caller::ExternalTeam");
        assert_eq!(meta.caller.share_id, ext_share.id);
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_reservation_with_cached_idle_session_unwinds_and_admits_owner_message()
-> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let tid = Uuid::new_v4().to_string();
    let share = {
        let mut store = core.state.store.lock();
        store.create(&tid, "Cached Idle Session Thread", workspace(root.path()))?;
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: tid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    // Cache an idle session handle on `tid`, as remains after any completed turn.
    {
        let thread = core.state.store.lock().thread(&tid)?;
        core.state.agent.session(&core, &thread, None)?;
        assert!(core.state.agent.has_session(&tid));
    }
    // Queue an external request ahead of an owner send, then revoke its share
    // in the DB before the owner sends a queued message.
    let ext = {
        let mut store = core.state.store.lock();
        let (ext, _) = store.enqueue_request(
            &tid,
            "Stale external request".into(),
            Vec::new(),
            Vec::new(),
            Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: share.id.clone(),
                request_id: "ext-cached-idle-session".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
            None,
        )?;
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.revoke_share(&share.id)?;
        ext
    };
    let epochs = core.state.agent.epochs(&tid);
    let (_, handle) = crate::queue::submit(
        &core,
        &tid,
        "Owner message behind revoked external request".into(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Queue,
        crate::queue::RequestOrigin::Send {
            request: None,
            from: None,
        },
        epochs,
    )?;
    // Delivery reserves `ext` (`Status::Running`), `admit_turn` refuses `ext`,
    // `unwind_reserved_running` restores `Idle` despite the cached idle session,
    // and `deliver` claims and admits the owner message.
    let _ = handle.await?;
    let _delivery_settled = core.state.agent.lock_delivery(&tid).await?;
    assert_eq!(
        core.state.store.lock().request_status(&tid, &ext.id)?["outcome"],
        "canceled"
    );
    assert_eq!(
        core.state.agent.admissions(&tid),
        1,
        "cached idle session must not prevent unwinding refused reservation and admitting the queued owner message"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_reservation_unwind_rearms_persistent_tick_and_preserves_delegating() -> Result<()>
{
    let (root, core) = crate::session_tests::core()?;

    // 1. Unpaused persistent thread with an armed tick: reserving an external
    //    request marks it Running (dropping the tick); revoking before
    //    `admit_turn` refuses the turn and must restore `Idle` AND re-arm the
    //    persistent tick so the thread does not go permanently silent.
    let ptid = Uuid::new_v4().to_string();
    let pshare = {
        let mut store = core.state.store.lock();
        store.create(&ptid, "Persistent Armed Tick", workspace(root.path()))?;
        let mut t = store.thread(&ptid)?;
        t.persistent = Some(crate::model::Persistence {
            tick_secs: 60,
            failures: 0,
            quiet_ticks: 0,
            tick_backoff_max_minutes: None,
            retry_after: None,
            last_failure: None,
            busy_tick: None,
        });
        store.arm_tick(&mut t)?;
        store.save_thread(&t)?;
        assert!(
            t.armed_tick(),
            "sanity check: persistent tick must be armed"
        );
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: ptid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    {
        let root_path = root.path().to_path_buf();
        let host = core.state.host.clone();
        let share_id = pshare.id.clone();
        crate::agent::gate_hook::install(
            &ptid,
            "send",
            Box::new(move || {
                let mut db = TeamSharingDb::open(&root_path, &host).expect("open db");
                db.revoke_share(&share_id).expect("revoke_share");
            }),
        );
    }
    let pepochs = core.state.agent.epochs(&ptid);
    let (pext_id, phandle) = crate::queue::submit(
        &core,
        &ptid,
        "External ask on ticking persistent thread".into(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Queue,
        crate::queue::RequestOrigin::External {
            caller: Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: pshare.id.clone(),
                request_id: "ext-tick-rearm".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
        },
        pepochs,
    )?;
    phandle.await??;
    let _psettled = core.state.agent.lock_delivery(&ptid).await?;
    assert_eq!(core.state.agent.admissions(&ptid), 0);
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.request_status(&ptid, &pext_id)?["outcome"],
            "canceled"
        );
        let t = store.thread(&ptid)?;
        assert_eq!(t.status, Status::Idle);
        assert!(!t.queue_paused);
        assert!(
            t.armed_tick(),
            "unwinding a refused reservation on an unpaused persistent thread must re-arm its tick: {t:#?}"
        );
    }

    // 2. Delegating thread with an unfinished child and a queued "send after
    //    turn" owner message: reserving a `Delivery::Steer` external request
    //    marks it Running; revoking before `admit_turn` must unwind back to
    //    `Status::Delegating` (NOT `Idle`) so the queued owner message stays
    //    waiting while the child runs.
    let dtid = Uuid::new_v4().to_string();
    let child_tid = Uuid::new_v4().to_string();
    let dshare = {
        let mut store = core.state.store.lock();
        store.create(&dtid, "Delegating Parent", workspace(root.path()))?;
        store.create(&child_tid, "Delegated Child", workspace(root.path()))?;
        let mut child = store.thread(&child_tid)?;
        child.parent = Some(dtid.clone());
        child.delegation = Some(crate::model::Delegation::Working);
        store.save_thread(&child)?;
        store.event(&json!({"kind": "status", "threadId": dtid, "status": "delegating"}))?;
        let _ = store.enqueue_request(
            &dtid,
            "Owner message queued after delegation".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        let mut db = TeamSharingDb::open(root.path(), &store.host)?;
        db.upsert_share(UpsertShareInput {
            id: None,
            target_kind: ShareTargetKind::Thread,
            target_id: dtid.clone(),
            host_ids: vec![store.host.clone()],
            audience_kind: AudienceKind::Org,
            permission: SharePermission::Write,
            writes_paused: false,
            acl: Vec::new(),
        })?
    };
    {
        let root_path = root.path().to_path_buf();
        let host = core.state.host.clone();
        let share_id = dshare.id.clone();
        crate::agent::gate_hook::install(
            &dtid,
            "send",
            Box::new(move || {
                let mut db = TeamSharingDb::open(&root_path, &host).expect("open db");
                db.revoke_share(&share_id).expect("revoke_share");
            }),
        );
    }
    let depochs = core.state.agent.epochs(&dtid);
    let (dext_id, dhandle) = crate::queue::submit(
        &core,
        &dtid,
        "External steer on delegating thread".into(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Steer,
        crate::queue::RequestOrigin::External {
            caller: Caller::ExternalTeam {
                peer_id: "peer-1".into(),
                share_id: dshare.id.clone(),
                request_id: "ext-delegating-unwind".into(),
                email: None,
                company_domain: None,
                verified_org: true,
            },
        },
        depochs,
    )?;
    dhandle.await??;
    let _dsettled = core.state.agent.lock_delivery(&dtid).await?;
    assert_eq!(
        core.state.agent.admissions(&dtid),
        0,
        "queued owner message must not start while delegating thread still has unfinished children"
    );
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.request_status(&dtid, &dext_id)?["outcome"],
            "canceled"
        );
        let t = store.thread(&dtid)?;
        assert_eq!(
            t.status,
            Status::Delegating,
            "unwinding a refused reservation on a delegating thread must restore Status::Delegating: {t:#?}"
        );
        assert_eq!(store.queued(Some(&dtid))?.len(), 1);
    }

    core.state.agent.shutdown();
    Ok(())
}
