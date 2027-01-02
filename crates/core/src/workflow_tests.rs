use std::{process::Command, sync::Arc};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    time::{Duration, timeout},
};
use uuid::Uuid;

use crate::{
    agent::prepare_peer_wake,
    app::{Core, Events, Install, NoopPlatform, State},
    config::{Config, WorktreeLocation, Worktrees, managed_worktree_directory},
    delegation::PeerKind,
    machine::Machine,
    model::{Setup, SetupState, Workspace},
    project::{defaults, slug},
    store::Store,
    workflow::{
        MergeOutcome, MergeStep, STARTED, begin_binding, bind_existing_workspace, create_worktree,
        finish_setup, inspect_workspace, merge_outcome, merge_step, merge_summary, merge_with,
        quick_workspace, refresh_created_workspace, restart_setup, run_within, setup_worktree,
    },
};

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(future)
}

fn git(path: &std::path::Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(path)
        .env("GIT_AUTHOR_NAME", "River Pilot Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "River Pilot Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

#[test]
fn quick_threads_use_saved_workspaces_without_reading_git_or_the_filesystem() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let root = data
        .path()
        .join("missing-checkout")
        .to_string_lossy()
        .into_owned();
    let parent = Uuid::new_v4().to_string();
    let workspace = Workspace {
        cwd: data
            .path()
            .join("missing-worktree")
            .to_string_lossy()
            .into_owned(),
        repository: Some(format!("{root}/.git")),
        branch: Some("topic".into()),
        head: Some("topic-head".into()),
        dirty: true,
        observed_at: "2026-01-01T00:00:00Z".into(),
        remote: None,
    };
    store.create(&parent, "Parent", workspace.clone())?;
    let first = quick_workspace(&store, &parent, None)?;
    assert_eq!(first.cwd, root);
    assert!(first.branch.is_none());
    assert!(first.head.is_none());
    let mut primary = workspace.clone();
    primary.cwd = root.clone();
    primary.branch = Some("main".into());
    store.create(&Uuid::new_v4().to_string(), "Primary", primary.clone())?;
    let cached = quick_workspace(&store, &parent, None)?;
    assert_eq!(cached.branch, primary.branch);
    assert_eq!(cached.observed_at, primary.observed_at);
    let warp = store.create_warp("Shared work")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    let shared = quick_workspace(&store, &parent, Some(&warp.id))?;
    assert_eq!(shared.cwd, workspace.cwd);
    assert_eq!(shared.branch, workspace.branch);
    assert_eq!(shared.observed_at, workspace.observed_at);
    let another = store.create_warp("Empty")?;
    assert_eq!(
        quick_workspace(&store, &parent, Some(&another.id))?.cwd,
        root
    );
    let plain = Uuid::new_v4().to_string();
    store.create(
        &plain,
        "Non-Git",
        Workspace {
            repository: None,
            ..workspace.clone()
        },
    )?;
    assert_eq!(quick_workspace(&store, &plain, None)?.cwd, workspace.cwd);
    assert!(quick_workspace(&store, "missing-thread", None).is_err());
    Ok(())
}

#[tokio::test]
async fn any_workflow_request_naming_a_remote_is_refused_before_it_acts() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-b", "trunk"])?;
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    )?;
    let cwd = river_pilot_installer::ipc::strip_windows_verbatim(workspace.path().canonicalize()?)
        .to_string_lossy()
        .into_owned();
    let observed = inspect_workspace(&Machine, &crate::credentials::Operation::new(), &cwd).await?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, "Local", observed)?;
    for operation in ["project_root", "worktrees", "worktree_defaults", "bind"] {
        let error = crate::workflow::execute(
            &core,
            &id,
            operation,
            json!({"path": cwd, "project": cwd, "cwd": cwd, "remote": "devbox"}),
            false,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("devbox"),
            "{operation}: {error:#}"
        );
    }
    let thread = core.state.store.lock().thread(&id)?;
    assert_eq!(thread.cwd, cwd);
    assert!(thread.setup.is_none(), "nothing was bound or started");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_legacy_remote_thread_never_records_a_local_checkout_head() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-b", "trunk"])?;
    git(
        workspace.path(),
        &[
            "commit",
            "--allow-empty",
            "-m",
            "local commit the remote never had",
        ],
    )?;
    let cwd = river_pilot_installer::ipc::strip_windows_verbatim(workspace.path().canonicalize()?)
        .to_string_lossy()
        .into_owned();
    let observed = inspect_workspace(&Machine, &crate::credentials::Operation::new(), &cwd).await?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, "Legacy", observed)?;
    core.state.store.lock().conn.execute(
        "UPDATE threads SET body = json_set(body, '$.remote', 'devbox') WHERE id = ?1",
        rusqlite::params![id],
    )?;
    crate::git::observe_head(&core, &id).await;
    assert!(
        core.state.store.lock().last_head(&id).is_none(),
        "the local checkout's HEAD is not this thread's"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn head_moves_are_journaled_once_and_an_unchanged_checkout_writes_nothing() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-b", "trunk"])?;
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "first"],
    )?;
    let cwd = river_pilot_installer::ipc::strip_windows_verbatim(workspace.path().canonicalize()?)
        .to_string_lossy()
        .into_owned();
    let observed = inspect_workspace(&Machine, &crate::credentials::Operation::new(), &cwd).await?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, "Worker", observed)?;
    let head_rows = |core: &Core| -> Result<Vec<Value>> {
        crate::store::rows(
            &core.state.store.lock().conn,
            "SELECT json_object('text',text,'data',json(data)) FROM journal WHERE thread_id=?1 AND kind='head' ORDER BY id",
            [&id],
        )
    };
    async fn observe(core: &Core, id: &str) {
        crate::git::observe_head(core, id).await;
        crate::git::observe_head(core, id).await;
    }
    observe(&core, &id).await;
    assert!(
        core.state.store.lock().last_head(&id).is_some(),
        "the first observation records the HEAD event"
    );
    assert!(
        head_rows(&core)?.is_empty(),
        "a first observation writes no row"
    );
    {
        let store = core.state.store.lock();
        assert!(
            store.closable(&store.thread(&id)?)?,
            "an observed but unchanged checkout leaves a new thread unused"
        );
    }
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "second"],
    )?;
    let second = git(workspace.path(), &["rev-parse", "HEAD"])?;
    observe(&core, &id).await;
    let rows = head_rows(&core)?;
    assert_eq!(rows.len(), 1, "one row for one move: {rows:?}");
    assert_eq!(rows[0]["data"]["oid"], second);
    assert_eq!(rows[0]["data"]["subject"], "second");
    assert_eq!(rows[0]["data"]["branch"], "trunk");
    assert!(
        rows[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("HEAD moved to")
    );
    {
        let store = core.state.store.lock();
        assert!(
            !store.closable(&store.thread(&id)?)?,
            "a head row is history the thread keeps"
        );
    }
    git(workspace.path(), &["checkout", "-q", "-b", "side"])?;
    observe(&core, &id).await;
    assert_eq!(
        head_rows(&core)?.len(),
        1,
        "a branch switch at the same commit is not a move"
    );
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "aside"],
    )?;
    observe(&core, &id).await;
    let rows = head_rows(&core)?;
    assert_eq!(rows.len(), 2, "a commit on the new branch: {rows:?}");
    assert_eq!(rows[1]["data"]["branch"], "side");
    git(workspace.path(), &["checkout", "-q", "trunk"])?;
    observe(&core, &id).await;
    let rows = head_rows(&core)?;
    assert_eq!(rows.len(), 3, "switching back moves HEAD: {rows:?}");
    assert_eq!(rows[2]["data"]["oid"], second);
    git(
        workspace.path(),
        &["config", "user.name", "River Pilot Test"],
    )?;
    git(
        workspace.path(),
        &["config", "user.email", "test@example.invalid"],
    )?;
    fs_err::write(workspace.path().join("note.txt"), "by the tool\n")?;
    crate::git::commit(&core, &id, &json!({"message": "by the tool"})).await?;
    observe(&core, &id).await;
    assert_eq!(
        head_rows(&core)?.len(),
        3,
        "the commit tool's commit is its own row, not a move"
    );
    git(workspace.path(), &["reset", "-q", "--hard", "HEAD~1"])?;
    observe(&core, &id).await;
    let rows = head_rows(&core)?;
    assert_eq!(
        rows.len(),
        4,
        "a reset after a tool commit is a move: {rows:?}"
    );
    assert_eq!(rows[3]["data"]["oid"], second);
    let store = core.state.store.lock();
    let page = crate::status_board::page(
        &store.conn,
        &store.host,
        &crate::status_board::Query::default(),
    )?;
    drop(store);
    let heads: Vec<(String, String)> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "head")
        .map(|event| {
            (
                event["parts"][1]["label"].as_str().unwrap().to_owned(),
                event["parts"][2]["label"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(heads.len(), 4);
    assert!(heads.iter().all(|(verb, _)| verb == "moved to"));
    assert_eq!(
        heads[3].1,
        format!("trunk {} second", &second[..10]),
        "the board names the branch, the commit and its subject"
    );
    assert_eq!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["kind"] == "head")
            .unwrap()["actorThread"]["id"],
        id,
        "the thread itself is the actor"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn workspace_refresh_discards_deleted_threads_without_hiding_errors() -> Result<()> {
    #[derive(Default)]
    struct RecordedEvents(Mutex<Vec<(String, Value)>>);

    impl Events for RecordedEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-b", "trunk"])?;
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    )?;
    let cwd = river_pilot_installer::ipc::strip_windows_verbatim(workspace.path().canonicalize()?)
        .to_string_lossy()
        .into_owned();
    let observed = inspect_workspace(&Machine, &crate::credentials::Operation::new(), &cwd).await?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let events = Arc::new(RecordedEvents::default());
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state
        .store
        .lock()
        .create(&id, "Refreshing", observed.clone())?;
    let (arrived, release) = crate::workflow::refresh_pause::arm(&id);

    let refresh = refresh_created_workspace(&core, &id, &cwd);
    tokio::pin!(refresh);
    tokio::select! {
        result = &mut refresh => panic!("workspace refresh finished before the inspection gate: {result:?}"),
        gate = timeout(Duration::from_secs(5), arrived) => gate.context("waiting for workspace refresh to reach inspection gate")??,
    };
    assert!(core.state.store.lock().delete_empty_thread(&id)?.is_some());
    let _ = release.send(());
    timeout(Duration::from_secs(5), &mut refresh)
        .await
        .context("finishing workspace refresh after deletion")??;
    assert!(events.0.lock().is_empty());
    assert!(core.state.store.lock().threads()?.is_empty());
    assert_eq!(
        core.state.store.lock().conn.query_row(
            "SELECT COUNT(*) FROM workspaces WHERE thread_id=?1",
            [&id],
            |row| row.get::<_, i64>(0),
        )?,
        0
    );

    timeout(
        Duration::from_secs(5),
        refresh_created_workspace(&core, &id, &cwd),
    )
    .await
    .context("refreshing a thread deleted before inspection")??;
    assert!(events.0.lock().is_empty());

    core.state
        .store
        .lock()
        .create(&id, "Refreshing", observed)?;
    refresh_created_workspace(&core, &id, &cwd).await?;
    assert!(
        events
            .0
            .lock()
            .iter()
            .any(|(name, _)| name == "river-pilot-changed")
    );
    let missing = workspace.path().join("missing");
    assert!(
        refresh_created_workspace(&core, &id, missing.to_str().unwrap())
            .await
            .is_err()
    );
    core.state
        .store
        .lock()
        .conn
        .execute("ALTER TABLE threads RENAME TO unavailable_threads", [])?;
    let error = refresh_created_workspace(&core, &id, &cwd)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("no such table: threads"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn read_activity_finds_each_transcript_cursor_without_scanning_every_item() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let (busy, quiet) = {
        let mut store = core.state.store.lock();
        let busy = crate::store_tests::create(&mut store, root.path())?;
        let quiet = crate::store_tests::create(&mut store, root.path())?;
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
            INSERT INTO items SELECT ?1,'bulk-'||x,json_object('id','bulk-'||x,'kind','assistant','state','complete','text','x'),x FROM n",
            [&busy],
        )?;
        store.event(&json!({"kind":"status","threadId":quiet,"status":"running","turn":true}))?;
        (busy, quiet)
    };
    let steps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let count = |store: &mut Store| -> Result<()> {
        let counted = steps.clone();
        store.conn.progress_handler(
            100,
            Some(move || {
                counted.fetch_add(100, std::sync::atomic::Ordering::Relaxed);
                false
            }),
        )?;
        Ok(())
    };
    count(&mut core.state.store.lock())?;
    core.state.reader.each(count)?;
    let report = crate::workflow::execute(
        &core,
        &quiet,
        "activity",
        json!({"from":"2000-01-01T00:00:00Z","to":"2100-01-01T00:00:00Z"}),
        true,
    )
    .await;
    let unhook = |store: &mut Store| -> Result<()> {
        store.conn.progress_handler(0, None::<fn() -> bool>)?;
        Ok(())
    };
    unhook(&mut core.state.store.lock())?;
    core.state.reader.each(unhook)?;
    let report = report?;
    let cursor = |id: &str| {
        report["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|thread| thread["id"] == id)
            .map(|thread| thread["lastSeq"].clone())
    };
    assert_eq!(cursor(&busy), Some(json!(20000)));
    assert_eq!(cursor(&quiet), Some(json!(0)));
    let steps = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        steps < 5_000,
        "read_activity ran {steps} VM steps over 20,000 transcript items"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn record_reads_run_on_a_reader_and_leave_the_write_connection_free() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = {
        let mut store = core.state.store.lock();
        let id = crate::store_tests::create(&mut store, root.path())?;
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
            INSERT INTO items SELECT ?1,'bulk-'||x,json_object('id','bulk-'||x,'kind','assistant','state','complete','text','x'),x FROM n",
            [&id],
        )?;
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        id
    };
    let steps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = steps.clone();
    core.state.store.lock().conn.progress_handler(
        100,
        Some(move || {
            counted.fetch_add(100, std::sync::atomic::Ordering::Relaxed);
            false
        }),
    )?;
    let mut reads = Vec::new();
    for view in ["records", "state", "transcript"] {
        reads.push(
            crate::workflow::execute(&core, &id, "details", json!({ "view": view }), true).await,
        );
    }
    let read_thread = steps.swap(0, std::sync::atomic::Ordering::Relaxed);
    let refreshed = crate::workflow::execute(&core, &id, "refresh_prs", json!({}), false).await;
    let refresh_prs = steps.load(std::sync::atomic::Ordering::Relaxed);
    core.state
        .store
        .lock()
        .conn
        .progress_handler(0, None::<fn() -> bool>)?;
    for read in reads {
        assert!(read?["needsHuman"].is_array());
    }
    assert_eq!(refreshed?["thread"]["id"], json!(id));
    assert!(
        read_thread < 5_000,
        "read_thread ran {read_thread} VM steps on the write connection over 20,000 transcript items"
    );
    assert!(
        refresh_prs < 5_000,
        "refresh_prs ran {refresh_prs} VM steps on the write connection over 20,000 transcript items"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// The daemon refreshes the PRs of every thread with an open PR every
/// minute, and nothing reads the answer, so it builds no `details`: for a
/// thread with a long history that held a shared reader for seconds each
/// time. A thread none of whose PRs was due a read is left as it was and
/// announces no change, while the `refresh_prs` operation still answers
/// with the thread's details.
#[tokio::test]
async fn the_background_pr_refresh_builds_no_details_and_announces_nothing_it_did_not_read()
-> Result<()> {
    #[derive(Default)]
    struct Recorded(Mutex<Vec<String>>);
    impl Events for Recorded {
        fn emit(&self, name: &str, _: Value) -> Result<()> {
            self.0.lock().push(name.to_owned());
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let events = Arc::new(Recorded::default());
    let core = crate::projector_tests::core_with(root.path(), events.clone())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = crate::store_tests::create(&mut store, root.path())?;
        store.conn.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<20000)
            INSERT INTO peer_inbox(recipient,body,consumed) SELECT ?1,json_object('id','event-'||x,'kind','message','text','x'),1 FROM n",
            [&id],
        )?;
        id
    };
    let steps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    core.state.reader.each(|reader| {
        let counted = steps.clone();
        reader.conn.progress_handler(
            100,
            Some(move || {
                counted.fetch_add(100, std::sync::atomic::Ordering::Relaxed);
                false
            }),
        )?;
        Ok(())
    })?;
    events.0.lock().clear();

    crate::workflow::refresh_prs_in_background(&core, &id).await?;
    let background = steps.swap(0, std::sync::atomic::Ordering::Relaxed);
    assert!(
        events.0.lock().is_empty(),
        "a refresh that read no PR announced {:?}",
        events.0.lock()
    );

    let details =
        crate::workflow::execute(&core, &id, "refresh_prs", json!({"automatic": true}), false)
            .await?;
    assert_eq!(details["thread"]["id"], json!(id));
    assert_eq!(details["peerInbox"].as_array().map(Vec::len), Some(20_000));
    let answered = steps.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        answered > 20_000 && background * 10 < answered,
        "the background refresh ran {background} VM steps on readers over 20,000 peer events, the operation {answered}"
    );
    core.state.reader.each(|reader| {
        reader.conn.progress_handler(0, None::<fn() -> bool>)?;
        Ok(())
    })?;
    core.state.agent.shutdown();
    Ok(())
}

/// The `details` a chat reads carry the PRs its references resolve against
/// (`referencePrs`): every PR the thread attached, a delegated child's held
/// by its top-level ancestor, also after Make independent. A replica's,
/// served while the owner is offline, are unknown (`null`), never none.
#[tokio::test]
async fn a_chats_details_carry_its_prs_from_its_owner_and_none_from_a_replica() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let merged = "https://github.com/acme/hardware/pull/1137";
    let (parent, child) = {
        let mut store = core.state.store.lock();
        let parent = crate::store_tests::create(&mut store, root.path())?;
        let child = crate::store_tests::create(&mut store, root.path())?;
        let warp = store.create_warp("Hardware")?;
        for id in [&parent, &child] {
            store.assign_warp(id, Some(&warp.id))?;
        }
        store.delegate(&child, &parent)?;
        store.save_pr(
            &child,
            json!({"id": merged, "url": merged, "state": "MERGED"}),
        )?;
        (parent, child)
    };
    let details = async |id: &str| {
        crate::workflow::execute(&core, id, "details", json!({}), false)
            .await
            .map(|details| {
                (
                    details["referencePrs"].clone(),
                    details["ownerOffline"].clone(),
                )
            })
    };
    // The child attached it; its ancestor holds it.
    assert_eq!(details(&child).await?.0, json!([merged]));
    assert_eq!(details(&parent).await?.0, json!([merged]));
    // Made independent, the child still attached it.
    core.state.store.lock().make_independent(&child)?;
    assert_eq!(details(&child).await?.0, json!([merged]));
    // Another host owns it now, offline: this daemon answers from its replica,
    // which does not hold that host's PRs.
    core.state.store.lock().conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host','offline-host') WHERE id=?1",
        [&child],
    )?;
    core.state.store.lock().reload_replica_owners()?;
    assert_eq!(details(&child).await?, (Value::Null, json!(true)));
    core.state.agent.shutdown();
    Ok(())
}

/// `read_thread` runs on a reader, which cannot settle a need, so the
/// `details` read settles them on the writer first: an agent reading a thread
/// never sees a need its answer already settled.
#[tokio::test]
async fn a_thread_read_settles_its_needs_before_it_reads() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = {
        let mut store = core.state.store.lock();
        let id = crate::store_tests::create(&mut store, root.path())?;
        store.conn.execute(
            "INSERT INTO items VALUES(?1,'q1',json_object('id','q1','kind','question','state','resolved','text','Pick one'),1)",
            [&id],
        )?;
        let need_id = format!("decision:{id}:q1");
        let body = json!({
            "id":need_id,"kind":"decision","title":"Pick one","url":format!("thread:{id}"),
            "threadId":id,"threadTitle":"Task","since":"2020-01-01T00:00:00Z","questionId":"q1"
        });
        store.conn.execute(
            "INSERT INTO human_decisions VALUES(?1,?2,?3)",
            rusqlite::params![need_id, id, body.to_string()],
        )?;
        assert_eq!(store.settled_needs()?.len(), 1);
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        id
    };
    let read =
        crate::workflow::execute(&core, &id, "details", json!({ "view": "records" }), true).await?;
    assert_eq!(read["needsHuman"], json!([]), "{read}");
    assert!(core.state.store.lock().settled_needs()?.is_empty());
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn workspace_observations_of_a_new_thread_keep_it_closable() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-b", "trunk"])?;
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    )?;
    let cwd = river_pilot_installer::ipc::strip_windows_verbatim(workspace.path().canonicalize()?)
        .to_string_lossy()
        .into_owned();
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    let unobserved = Workspace {
        cwd: cwd.clone(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    core.state
        .store
        .lock()
        .create(&id, "New thread", unobserved)?;
    crate::workflow::execute(&core, &id, "workspace", json!({}), false).await?;
    let store = core.state.store.lock();
    assert!(store.closable(&store.thread(&id)?)?);
    drop(store);
    git(workspace.path(), &["checkout", "-b", "topic"])?;
    crate::workflow::execute(&core, &id, "workspace", json!({}), false).await?;
    let store = core.state.store.lock();
    let journaled: i64 = store.conn.query_row(
        "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind='git'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(journaled, 1, "the branch change is recorded");
    assert!(
        store.closable(&store.thread(&id)?)?,
        "a checkout someone else switched is not this thread's work"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_command_stops_at_its_limit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().to_str().context("utf-8 temp path")?;
    let started = std::time::Instant::now();
    let error = block_on(run_within(
        &crate::credentials::Operation::new(),
        Duration::from_secs(1),
        "sleep",
        cwd,
        &["30"],
    ))
    .unwrap_err()
    .to_string();
    assert!(started.elapsed() < Duration::from_secs(15));
    assert!(error.contains("timed out after 1s"), "{error}");
    assert_eq!(
        block_on(run_within(
            &crate::credentials::Operation::new(),
            Duration::from_secs(30),
            "echo",
            cwd,
            &["done"]
        ))?,
        "done"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn send_stop_and_kill_answer_while_setup_holds_the_delivery() -> Result<()> {
    for stop in [
        |id: String| crate::action::Action::Stop { id },
        |id: String| crate::action::Action::KillThread { id },
        |id: String| crate::action::Action::KillThreadAndTools { id },
    ] {
        stop_while_setup_holds_the_delivery(stop).await?;
    }
    Ok(())
}

async fn stop_while_setup_holds_the_delivery(
    stop: fn(String) -> crate::action::Action,
) -> Result<()> {
    struct Quiet;

    impl Events for Quiet {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        "Setting up",
        Workspace {
            cwd: workspace.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    core.state.store.lock().set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree".into(),
            reason: None,
        }),
    )?;
    // Setup never finishes here, as a slow fetch or checkout on NFS can
    // take minutes. Both calls must answer well inside the 30 seconds an
    // attached desktop waits.
    let send = timeout(
        Duration::from_secs(5),
        crate::action::dispatch(
            &core,
            crate::action::Actor::User,
            crate::action::Action::Send {
                id: id.clone(),
                request: None,
                prompt: "Start".into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery: crate::queue::Delivery::Now,
                page: None,
            },
        ),
    )
    .await;
    assert!(
        matches!(send, Ok(Ok(_))),
        "a send now to a thread being set up is answered once it is queued"
    );
    timeout(Duration::from_secs(5), async {
        while core.state.agent.try_lock_delivery(&id).is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("the delivery takes the lock and waits for setup")?;
    let stop = timeout(
        Duration::from_secs(5),
        crate::action::dispatch(&core, crate::action::Actor::User, stop(id.clone())),
    )
    .await;
    assert!(
        matches!(stop, Ok(Ok(_))),
        "Stop and Kill do not wait for the delivery waiting on setup"
    );
    timeout(Duration::from_secs(5), async {
        while core.state.agent.try_lock_delivery(&id).is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("the delivery waiting on setup gives up its lock")?;
    assert!(core.state.store.lock().thread(&id)?.queue_paused);
    let queued = core.state.store.lock().queued(Some(&id))?;
    assert_eq!(queued.len(), 1, "the stopped message waits in the queue");
    assert_eq!(queued[0].state, crate::queue::QueueState::Queued);
    Ok(())
}

#[tokio::test]
async fn immediate_sends_acknowledge_setup_started_after_waiting_for_delivery() -> Result<()> {
    use std::{future::Future, task::Poll};

    use crate::{
        action::{Action, Actor, dispatch},
        delegation::Caller,
        queue::Delivery,
    };

    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    for existing in [false, true] {
        for delivery in [Delivery::Now, Delivery::Steer] {
            let id = Uuid::new_v4().to_string();
            let request = Uuid::new_v4().to_string();
            core.state.store.lock().create(
                &id,
                "Delivery before setup",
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
            let action = if existing {
                core.state.store.lock().enqueue_request(
                    &id,
                    "Start".into(),
                    Vec::new(),
                    Vec::new(),
                    Caller::User,
                    Some(request.clone()),
                )?;
                Action::SendQueued {
                    id: id.clone(),
                    request: request.clone(),
                    delivery,
                    prompt: None,
                    attachments: None,
                }
            } else {
                Action::Send {
                    id: id.clone(),
                    request: Some(request.clone()),
                    prompt: "Start".into(),
                    skills: Vec::new(),
                    attachments: Vec::new(),
                    delivery,
                    page: None,
                }
            };
            let held = core.state.agent.lock_delivery(&id).await?;
            let sending = dispatch(&core, Actor::User, action);
            tokio::pin!(sending);
            // Poll through dispatch's initial workspace check while setup is
            // absent. Normal sends must still wait for backend delivery.
            std::future::poll_fn(|cx| {
                assert!(sending.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
            assert!(core.state.store.lock().thread(&id)?.setup.is_none());
            // A running agent can start setup without taking the delivery
            // lock. Keep that lock held to ensure acknowledgement does not
            // depend on either acquiring it or finishing setup.
            core.state.store.lock().set_setup(
                &id,
                Some(Setup {
                    state: SetupState::Preparing,
                    detail: "Creating worktree".into(),
                    reason: None,
                }),
            )?;
            timeout(Duration::from_secs(2), &mut sending)
                .await
                .with_context(|| {
                    format!("late setup was missed: existing={existing}, {delivery:?}")
                })??;
            let queued = core.state.store.lock().queued(Some(&id))?;
            assert_eq!(queued.len(), 1);
            assert_eq!(queued[0].id, request);
            assert!(core.state.agent.try_lock_delivery(&id).is_none());

            // End the detached delivery without starting a real agent turn.
            core.state.agent.request_stop(&id);
            drop(held);
            dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_delivery_scheduled_before_stop_leaves_the_thread_idle() -> Result<()> {
    struct Quiet;

    impl Events for Quiet {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    let request = {
        let mut store = core.state.store.lock();
        store.create(
            &id,
            "Stopping",
            Workspace {
                cwd: workspace.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.set_setup(
            &id,
            Some(Setup {
                state: SetupState::Preparing,
                detail: "Creating worktree".into(),
                reason: None,
            }),
        )?;
        let (message, _) = store.enqueue_request(
            &id,
            "Queued".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        store.pause_queue(&id)?;
        message.id
    };
    // Send queued schedules a delivery, and Stop completes before that
    // delivery first runs (this runtime has one thread and Stop never
    // yields while the lock is free).
    let delivered = crate::queue::advance(
        &core,
        &id,
        Some(request.clone()),
        crate::queue::Delivery::Now,
        core.state.agent.epochs(&id),
    );
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::Stop { id: id.clone() },
    )
    .await?;
    timeout(Duration::from_secs(5), delivered).await???;
    let thread = core.state.store.lock().thread(&id)?;
    assert!(
        !thread.status.busy(),
        "the stale delivery left the thread {:?}",
        thread.status
    );
    assert!(thread.queue_paused);
    let queued = core.state.store.lock().queued(Some(&id))?;
    assert!(
        queued.len() == 1
            && queued[0].id == request
            && queued[0].state == crate::queue::QueueState::Queued,
        "the message stays queued: {queued:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_stop_between_reserving_and_scheduling_a_delivery_still_applies() -> Result<()> {
    /// Requests Stop from inside `queue::submit`: its first event comes
    /// after it reserves the delivery lock and before it schedules the
    /// delivery.
    #[derive(Default)]
    struct StopOnEmit(Mutex<Option<(Arc<crate::agent::Agent>, String)>>);

    impl Events for StopOnEmit {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            if let Some((agent, id)) = self.0.lock().take() {
                agent.request_stop(&id);
            }
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let events = Arc::new(StopOnEmit::default());
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        "Setting up",
        Workspace {
            cwd: workspace.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    core.state.store.lock().set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree".into(),
            reason: None,
        }),
    )?;
    events
        .0
        .lock()
        .replace((core.state.agent.clone(), id.clone()));
    let (request, delivered) = crate::queue::submit(
        &core,
        &id,
        "Start".into(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Now,
        crate::queue::RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    assert!(
        events.0.lock().is_none(),
        "Stop was requested while submit held the reserved lock"
    );
    // Setup never finishes here: only the Stop can end the delivery's wait.
    timeout(Duration::from_secs(5), delivered)
        .await
        .context("the delivery missed the Stop and kept waiting for setup")???;
    assert!(
        core.state.agent.try_lock_delivery(&id).is_some(),
        "the delivery released its lock for the waiting Stop"
    );
    let queued = core.state.store.lock().queued(Some(&id))?;
    assert!(
        queued.len() == 1
            && queued[0].id == request
            && queued[0].state == crate::queue::QueueState::Queued,
        "the message stays queued: {queued:?}"
    );
    timeout(
        Duration::from_secs(5),
        crate::action::dispatch(
            &core,
            crate::action::Actor::User,
            crate::action::Action::Stop { id: id.clone() },
        ),
    )
    .await??;
    let thread = core.state.store.lock().thread(&id)?;
    assert!(
        !thread.status.busy(),
        "Stop left the thread {:?}",
        thread.status
    );
    assert!(thread.queue_paused);
    Ok(())
}

#[tokio::test]
async fn a_stop_before_reserving_a_send_leaves_the_thread_idle() -> Result<()> {
    struct Quiet;

    impl Events for Quiet {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        "Setting up",
        Workspace {
            cwd: workspace.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    core.state.store.lock().set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree".into(),
            reason: None,
        }),
    )?;
    // A Stop on the idle thread completes after `submit` reads the Stop
    // count and before it reserves the lock: it pauses the queue and counts
    // the Stop, and with no session there is nothing else to do.
    crate::queue::BEFORE_RESERVING.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            core.state
                .store
                .lock()
                .pause_queue(&id)
                .expect("pausing the queue");
            core.state.agent.request_stop(&id);
        }));
    });
    let (request, delivered) = crate::queue::submit(
        &core,
        &id,
        "Start".into(),
        Vec::new(),
        Vec::new(),
        crate::queue::Delivery::Now,
        crate::queue::RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    assert!(
        crate::queue::BEFORE_RESERVING.with(|hook| hook.borrow().is_none()),
        "the Stop ran inside submit"
    );
    timeout(Duration::from_secs(5), delivered).await???;
    let thread = core.state.store.lock().thread(&id)?;
    assert!(
        !thread.status.busy(),
        "the send started after Stop and left the thread {:?}",
        thread.status
    );
    assert!(thread.queue_paused, "the send kept the Stop's pause");
    let queued = core.state.store.lock().queued(Some(&id))?;
    assert!(
        queued.len() == 1
            && queued[0].id == request
            && queued[0].state == crate::queue::QueueState::Queued,
        "the message stays queued: {queued:?}"
    );
    Ok(())
}

#[tokio::test]
async fn setup_and_delivery_waiters_enforce_their_supplied_budget() -> Result<()> {
    let wait = Duration::from_millis(20);
    let agent = crate::agent::Agent::with_delivery_wait(wait);
    let held = agent.lock_delivery("pending").await?;
    let blocked = timeout(Duration::from_secs(2), agent.lock_delivery("pending")).await?;
    assert!(
        blocked.is_err(),
        "delivery locking must use the supplied budget"
    );
    drop(held);
    assert!(agent.lock_delivery("pending").await.is_ok());

    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = binding_fixture(&mut store)?;
    store.set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Waiting for checkout".into(),
            reason: None,
        }),
    )?;
    let blocked = timeout(
        Duration::from_secs(2),
        crate::action::await_workspace(wait, || store.thread(&id)),
    )
    .await?;
    assert!(blocked.is_err(), "setup must use the supplied budget");
    store.set_setup(&id, None)?;
    assert!(
        crate::action::await_workspace(wait, || store.thread(&id))
            .await?
            .setup
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn worktree_timeout_is_loaded_at_startup_and_used_by_real_setup() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    let remote = root.path().join("remote.git");
    fs_err::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "fixture"])?;
    git(
        root.path(),
        &[
            "clone",
            "--bare",
            repo.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
    )?;
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    )?;
    let config_path = root.path().join("config.toml");
    let sidecar = root.path().join("worktree.toml");
    fs_err::write(&sidecar, "timeoutSecs = 1200\n")?;
    let install = || Install {
        root: root.path().join("data"),
        resource_dir: root.path().into(),
        system_config_dir: root.path().into(),
        version: "test".into(),
    };
    let state = Arc::new(State::new(
        install(),
        Store::open(&root.path().join("data"))?,
        crate::config::load(&config_path)?,
        None,
    )?);
    assert_eq!(
        state.worktree_timeout.command_limit(),
        Duration::from_secs(1200)
    );
    assert_eq!(state.agent.delivery_wait, Duration::from_secs(3000));
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    let workspace = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        repo.to_str().unwrap(),
    )
    .await?;
    core.state
        .store
        .lock()
        .create(&id, "Configured setup", workspace)?;
    // Even replacing hot-reloaded settings must not shrink the running
    // host's budget. A subsequent host startup uses the new value.
    fs_err::write(&sidecar, "timeoutSecs = 42\n")?;
    *core.state.config.lock() = crate::config::load(&config_path)?;
    let restarted = State::new(
        install(),
        Store::open(&root.path().join("data"))?,
        crate::config::load(&config_path)?,
        None,
    )?;
    assert_eq!(
        restarted.worktree_timeout.command_limit(),
        Duration::from_secs(42)
    );
    assert_eq!(restarted.agent.delivery_wait, Duration::from_secs(684));
    assert_eq!(core.state.agent.delivery_wait, Duration::from_secs(3000));
    STARTED.with(|started| started.take());
    timeout(
        Duration::from_secs(10),
        crate::workflow::execute(
            &core,
            &id,
            "create_worktree",
            json!({"branch":"configured", "destination":root.path().join("worktree")}),
            false,
        ),
    )
    .await??;
    timeout(
        Duration::from_secs(10),
        crate::action::await_setup(&core, &id),
    )
    .await??;
    let started = STARTED.with(|started| started.take());
    let slow: Vec<_> = started
        .iter()
        .filter(|(_, limit)| *limit == Duration::from_secs(1200))
        .collect();
    assert_eq!(
        slow.len(),
        2,
        "the configured startup limit reaches both slow commands: {started:?}"
    );
    assert!(slow[0].0.starts_with("git fetch"));
    assert!(slow[1].0.starts_with("git worktree add"));
    assert!(
        started
            .iter()
            .all(|(_, limit)| [Duration::from_secs(1200), Duration::from_secs(30)].contains(limit))
    );
    assert!(core.state.store.lock().thread(&id)?.setup.is_none());
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn worktrees_use_fresh_remote_default_and_leave_dirty_source_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    let remote = root.path().join("remote.git");
    let destination = root.path().join("worktree");
    fs_err::create_dir(&repo)?;
    git(&repo, &["init", "-b", "trunk"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "fixture"])?;
    git(
        root.path(),
        &[
            "clone",
            "--bare",
            repo.to_str().context("repo path")?,
            remote.to_str().context("remote path")?,
        ],
    )?;
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    )?;
    fs_err::write(repo.join("uncommitted.txt"), "retain this")?;
    fs_err::write(repo.join("tracked.txt"), "remote\n")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(&repo, &["commit", "-m", "newer"])?;
    git(&repo, &["push", "origin", "trunk"])?;
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/trunk", "HEAD~1"],
    )?;
    STARTED.with(|started| started.take());
    let workspace = block_on(create_worktree(
        &Machine,
        &crate::credentials::Operation::new(),
        repo.to_str().unwrap(),
        destination.to_str().unwrap(),
        "river-pilot/test",
        crate::config::WorktreeTimeout::default().command_limit(),
    ))?;
    let started = STARTED.with(|started| started.take());
    let slow: Vec<&str> = started
        .iter()
        .filter(|(_, limit)| *limit == Duration::from_secs(600))
        .map(|(command, _)| command.as_str())
        .collect();
    assert!(
        slow.len() == 2
            && slow[0].starts_with("git fetch")
            && slow[1].starts_with("git worktree add"),
        "only fetch and checkout get the long limit: {started:?}"
    );
    assert!(
        started
            .iter()
            .all(|(_, limit)| *limit == Duration::from_secs(600)
                || *limit == Duration::from_secs(30)),
        "every other command keeps 30 seconds: {started:?}"
    );
    assert_eq!(workspace.branch.as_deref(), Some("river-pilot/test"));
    assert_eq!(
        workspace.head,
        Some(git(&repo, &["rev-parse", "HEAD"])?),
        "the worktree starts at the fetched remote default, not the stale local ref"
    );
    assert!(!workspace.dirty);
    assert!(repo.join("uncommitted.txt").exists());
    assert!(!destination.join("uncommitted.txt").exists());
    assert_eq!(
        fs_err::read_to_string(destination.join("tracked.txt"))?.replace("\r\n", "\n"),
        "remote\n"
    );
    let occupied = block_on(create_worktree(
        &Machine,
        &crate::credentials::Operation::new(),
        repo.to_str().unwrap(),
        destination.to_str().unwrap(),
        "river-pilot/other",
        crate::config::WorktreeTimeout::default().command_limit(),
    ));
    let Err(error) = occupied else {
        panic!("an existing folder is never touched");
    };
    assert!(format!("{error:#}").contains("already exists"));
    let taken = block_on(create_worktree(
        &Machine,
        &crate::credentials::Operation::new(),
        repo.to_str().unwrap(),
        root.path().join("elsewhere").to_str().unwrap(),
        "river-pilot/test",
        crate::config::WorktreeTimeout::default().command_limit(),
    ));
    assert!(taken.is_err(), "an existing branch is never reused");
    assert!(!root.path().join("elsewhere").exists());
    assert!(
        block_on(create_worktree(
            &Machine,
            &crate::credentials::Operation::new(),
            repo.to_str().unwrap(),
            root.path().join("bad").to_str().unwrap(),
            "-not-a-branch",
            crate::config::WorktreeTimeout::default().command_limit(),
        ))
        .is_err()
    );
    let source = block_on(inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        repo.to_str().unwrap(),
    ))?;
    assert!(source.dirty);
    assert_eq!(source.repository, workspace.repository);
    let from_worktree = block_on(crate::project::root(
        &Machine,
        destination.to_str().unwrap(),
    ))?;
    let from_repo = block_on(crate::project::root(&Machine, repo.to_str().unwrap()))?;
    assert_eq!(from_worktree, from_repo);
    assert_eq!(
        from_repo.root.replace('\\', "/"),
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&repo)?)
            .to_string_lossy()
            .replace('\\', "/")
    );
    assert_eq!(from_repo.name, "repo");
    let plain = root.path().join("plain");
    fs_err::create_dir(&plain)?;
    let outside = block_on(crate::project::root(&Machine, plain.to_str().unwrap()))?;
    assert_eq!(
        outside.root.replace('\\', "/"),
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&plain)?)
            .to_string_lossy()
            .replace('\\', "/")
    );
    Ok(())
}

#[test]
fn failed_setup_rebinding_validates_first_and_survives_restart() -> Result<()> {
    for agent in [false, true] {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let checkout = root.path().join("checkout");
        let abandoned = root.path().join("abandoned-worktree");
        fs_err::create_dir(&checkout)?;
        fs_err::create_dir(&abandoned)?;
        fs_err::write(abandoned.join("keep.txt"), "keep abandoned files")?;
        git(&checkout, &["init", "-b", "main"])?;
        fs_err::write(checkout.join("keep.txt"), "keep checkout files")?;
        let store = crate::store_lock::StoreLock::new(Store::open(&data)?)?;
        let id = Uuid::new_v4().to_string();
        let initial = Workspace {
            cwd: root.path().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        store.lock().create(&id, "Recovery", initial.clone())?;
        store.lock().set_setup(
            &id,
            Some(Setup {
                state: SetupState::Failed,
                detail: "Git failed".into(),
                reason: None,
            }),
        )?;
        if agent {
            store
                .lock()
                .event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
        }
        let intent_path = data.join(format!("worktree-{id}.json"));
        let intent =
            json!({"cwd":initial.cwd,"destination":abandoned,"branch":"failed-branch"}).to_string();
        fs_err::write(&intent_path, &intent)?;
        let before = serde_json::to_value(store.lock().thread(&id)?)?;
        for invalid in [root.path().join("missing"), checkout.join("keep.txt")] {
            assert!(
                block_on(bind_existing_workspace(
                    &store,
                    &data,
                    &id,
                    invalid.to_str().context("invalid path")?,
                    agent,
                ))
                .is_err()
            );
            assert_eq!(serde_json::to_value(store.lock().thread(&id)?)?, before);
            assert_eq!(fs_err::read_to_string(&intent_path)?, intent);
            assert_eq!(
                store.lock().details(&id)?["workspaces"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        let (thread, workspace) = block_on(bind_existing_workspace(
            &store,
            &data,
            &id,
            checkout.to_str().context("checkout path")?,
            agent,
        ))?;
        assert!(thread.setup.is_none());
        assert_eq!(thread.cwd, workspace.cwd);
        assert_eq!(workspace.branch.as_deref(), Some("main"));
        assert!(workspace.dirty);
        assert!(!intent_path.exists());
        assert_eq!(
            fs_err::read_to_string(checkout.join("keep.txt"))?,
            "keep checkout files"
        );
        assert_eq!(
            fs_err::read_to_string(abandoned.join("keep.txt"))?,
            "keep abandoned files"
        );
        drop(store);
        let reopened = Store::open(&data)?;
        assert!(reopened.thread(&id)?.setup.is_none());
        assert_eq!(reopened.thread(&id)?.cwd, workspace.cwd);
        assert!(!intent_path.exists());
    }
    Ok(())
}

#[test]
fn preparing_setup_rejects_existing_workspace_without_losing_intent() -> Result<()> {
    for agent in [false, true] {
        let root = tempfile::tempdir()?;
        let data = root.path().join("data");
        let checkout = root.path().join("checkout");
        fs_err::create_dir(&checkout)?;
        git(&checkout, &["init", "-b", "main"])?;
        let store = crate::store_lock::StoreLock::new(Store::open(&data)?)?;
        let id = Uuid::new_v4().to_string();
        store.lock().create(
            &id,
            "Preparing",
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
        store.lock().set_setup(
            &id,
            Some(Setup {
                state: SetupState::Preparing,
                detail: "Creating worktree".into(),
                reason: None,
            }),
        )?;
        if agent {
            store
                .lock()
                .event(&json!({"threadId":id,"kind":"status","status":"running","turn":true}))?;
        }
        let intent_path = data.join(format!("worktree-{id}.json"));
        let intent =
            json!({"cwd":root.path(),"destination":checkout,"branch":"pending"}).to_string();
        fs_err::write(&intent_path, &intent)?;
        let before = serde_json::to_value(store.lock().thread(&id)?)?;
        assert!(
            block_on(bind_existing_workspace(
                &store,
                &data,
                &id,
                checkout.to_str().context("checkout path")?,
                agent,
            ))
            .is_err()
        );
        assert_eq!(serde_json::to_value(store.lock().thread(&id)?)?, before);
        assert_eq!(fs_err::read_to_string(&intent_path)?, intent);
        assert_eq!(
            store.lock().details(&id)?["workspaces"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    Ok(())
}

fn binding_fixture(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Rebind",
        Workspace {
            cwd: "/old/workspace".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

#[test]
fn background_binding_accepts_a_missing_path_without_inspection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = binding_fixture(&mut store)?;
    let missing = root.path().join("does-not-exist-yet");
    let other = root.path().join("other");
    let thread = begin_binding(&mut store, root.path(), &id, &json!({"cwd": missing}))?;
    assert_eq!(thread.cwd, "/old/workspace");
    let setup = thread.setup.context("pending setup")?;
    assert_eq!(setup.state, SetupState::Preparing);
    let path = root.path().join(format!("worktree-{id}.json"));
    let intent: serde_json::Value = serde_json::from_str(&fs_err::read_to_string(&path)?)?;
    assert_eq!(intent["operation"], "bind");
    assert_eq!(intent["cwd"], json!(missing));
    let before = fs_err::read_to_string(&path)?;
    assert!(begin_binding(&mut store, root.path(), &id, &json!({"cwd": other})).is_err());
    assert_eq!(fs_err::read_to_string(&path)?, before);
    assert_eq!(
        store.details(&id)?["workspaces"].as_array().unwrap().len(),
        1
    );
    Ok(())
}

#[test]
fn background_binding_rejects_busy_threads_and_invalid_arguments_without_intent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = binding_fixture(&mut store)?;
    let next = root.path().join("new");
    for input in [json!({}), json!({"cwd":"relative"}), json!({"cwd":42})] {
        assert!(begin_binding(&mut store, root.path(), &id, &input).is_err());
    }
    for condition in ["status", "activeTurn", "compacting", "runningTools"] {
        let mut thread = store.thread(&id)?;
        match condition {
            "status" => thread.status = crate::model::Status::Running,
            "activeTurn" => thread.active_turn = true,
            "compacting" => thread.compacting = true,
            "runningTools" => thread.running_tools.push("tool".into()),
            _ => unreachable!(),
        }
        store.save_thread(&thread)?;
        assert!(
            begin_binding(&mut store, root.path(), &id, &json!({"cwd": next})).is_err(),
            "{condition}"
        );
        thread.status = crate::model::Status::Idle;
        thread.active_turn = false;
        thread.compacting = false;
        thread.running_tools.clear();
        store.save_thread(&thread)?;
    }
    assert!(store.thread(&id)?.setup.is_none());
    assert!(!root.path().join(format!("worktree-{id}.json")).exists());
    Ok(())
}

#[test]
fn background_binding_failure_preserves_binding_and_retries_after_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let data = root.path().join("data");
    let target = root.path().join("later");
    let mut store = Store::open(&data)?;
    let id = binding_fixture(&mut store)?;
    let thread = begin_binding(&mut store, &data, &id, &json!({"cwd":target}))?;
    let path = data.join(format!("worktree-{id}.json"));
    let input: serde_json::Value = serde_json::from_str(&fs_err::read_to_string(&path)?)?;
    let outcome = block_on(inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        target.to_str().unwrap(),
    ));
    assert!(outcome.is_err());
    let failed =
        finish_setup(&mut store, &path, &thread, Some(&input), outcome)?.context("failure")?;
    assert_eq!(failed.cwd, thread.cwd);
    assert_eq!(failed.setup.as_ref().unwrap().state, SetupState::Failed);
    assert!(!failed.setup.as_ref().unwrap().detail.is_empty());
    assert!(path.exists());
    fs_err::create_dir(&target)?;
    drop(store);
    let mut store = Store::open(&data)?;
    assert_eq!(store.thread(&id)?.setup, failed.setup);
    let resumed = restart_setup(&mut store, &id)?;
    drop(store);
    let mut store = Store::open(&data)?;
    assert_eq!(store.thread(&id)?.setup, resumed.setup);
    let resumed = restart_setup(&mut store, &id)?;
    let outcome = block_on(inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        target.to_str().unwrap(),
    ));
    let bound =
        finish_setup(&mut store, &path, &resumed, Some(&input), outcome)?.context("success")?;
    assert!(bound.setup.is_none());
    assert_eq!(
        bound.cwd,
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&target)?)
            .to_string_lossy()
    );
    assert!(!path.exists());
    drop(store);
    assert_eq!(Store::open(&data)?.thread(&id)?.cwd, bound.cwd);
    Ok(())
}

#[test]
fn background_binding_ignores_cancelled_or_replaced_setup_outcomes() -> Result<()> {
    for change in ["cancel", "failed", "binding", "replacement"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let id = binding_fixture(&mut store)?;
        let input = json!({"cwd": root.path().join("next")});
        let thread = begin_binding(&mut store, root.path(), &id, &input)?;
        let path = root.path().join(format!("worktree-{id}.json"));
        let intent = serde_json::from_str(&fs_err::read_to_string(&path)?)?;
        let mut changed = store.thread(&id)?;
        match change {
            "cancel" => changed.setup = None,
            "failed" => changed.setup.as_mut().unwrap().state = SetupState::Failed,
            "binding" => changed.cwd = "/elsewhere".into(),
            "replacement" => changed.setup = None,
            _ => unreachable!(),
        }
        store.save_thread(&changed)?;
        if change == "replacement" {
            begin_binding(&mut store, root.path(), &id, &input)?;
        }
        let before = serde_json::to_value(store.thread(&id)?)?;
        let saved = fs_err::read_to_string(&path)?;
        for outcome in [
            Ok(Workspace {
                cwd: "/stale".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            }),
            Err(anyhow::anyhow!("stale error")),
        ] {
            assert!(
                finish_setup(&mut store, &path, &thread, Some(&intent), outcome)?.is_none(),
                "{change}"
            );
            assert_eq!(serde_json::to_value(store.thread(&id)?)?, before);
            assert_eq!(fs_err::read_to_string(&path)?, saved);
        }
    }
    Ok(())
}

#[test]
fn peer_wake_waits_for_binding_and_uses_the_completed_workspace() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = binding_fixture(&mut store)?;
    let path = data.path().join(format!("worktree-{id}.json"));
    let next = data.path().join("new").to_string_lossy().into_owned();
    let input = json!({"cwd": next});
    let expected = begin_binding(&mut store, data.path(), &id, &input)?;
    let intent = serde_json::from_str(&fs_err::read_to_string(&path)?)?;
    store.post_peer(&id, "sibling", None, PeerKind::Message, "Review is ready")?;
    assert!(prepare_peer_wake(&store, &id)?.is_none());
    assert!(store.has_pending_peers(&id)?);
    assert!(!store.thread(&id)?.active_turn);
    finish_setup(
        &mut store,
        &path,
        &expected,
        Some(&intent),
        Ok(Workspace {
            cwd: next.clone(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        }),
    )?
    .unwrap();
    let ready = prepare_peer_wake(&store, &id)?.unwrap();
    assert_eq!(ready.cwd, next);
    assert!(ready.active_turn);
    assert!(ready.status.busy());
    assert!(store.has_pending_peers(&id)?);
    assert!(begin_binding(&mut store, data.path(), &id, &input).is_err());
    Ok(())
}

#[test]
fn peer_wake_stays_deferred_on_setup_failure_until_dismissed() -> Result<()> {
    let data = tempfile::tempdir()?;
    let mut store = Store::open(data.path())?;
    let id = binding_fixture(&mut store)?;
    let path = data.path().join(format!("worktree-{id}.json"));
    let offline = data.path().join("offline");
    let expected = begin_binding(&mut store, data.path(), &id, &json!({"cwd": offline}))?;
    let intent = serde_json::from_str(&fs_err::read_to_string(&path)?)?;
    store.post_peer(&id, "sibling", None, PeerKind::Message, "Review is ready")?;
    finish_setup(
        &mut store,
        &path,
        &expected,
        Some(&intent),
        Err(anyhow::anyhow!("SSH unavailable")),
    )?
    .unwrap();
    assert!(prepare_peer_wake(&store, &id)?.is_none());
    assert!(store.has_pending_peers(&id)?);
    store.set_setup(&id, None)?;
    let ready = prepare_peer_wake(&store, &id)?.unwrap();
    assert_eq!(ready.cwd, "/old/workspace");
    assert!(ready.active_turn);
    Ok(())
}

#[test]
fn setup_cleanup_failure_preserves_the_committed_thread_for_event_delivery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = binding_fixture(&mut store)?;
    let next = root.path().join("next").to_string_lossy().into_owned();
    let thread = begin_binding(&mut store, root.path(), &id, &json!({"cwd": next}))?;
    let workspace = Workspace {
        cwd: next,
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let error = finish_setup(
        &mut store,
        root.path(),
        &thread,
        None,
        Ok(workspace.clone()),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("Removing worktree intent"));
    let committed = store.thread(&id)?;
    assert!(committed.setup.is_none());
    assert_eq!(committed.cwd, workspace.cwd);
    drop(store);
    assert!(Store::open(root.path())?.thread(&id)?.setup.is_none());
    Ok(())
}

#[test]
fn durable_worktree_intent_resumes_existing_worktree_without_new_fields() -> Result<()> {
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    let target = root.path().join("worktree");
    fs_err::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "fixture"])?;
    git(
        &repo,
        &["worktree", "add", "-b", "topic", target.to_str().unwrap()],
    )?;
    let intent = json!({"cwd":repo,"destination":target,"branch":"topic"});
    let limit = crate::config::WorktreeTimeout::default().command_limit();
    let workspace = block_on(setup_worktree(&Machine, &intent, limit))?;
    assert_eq!(workspace.branch.as_deref(), Some("topic"));
    let data = root.path().join("data");
    let mut store = Store::open(&data)?;
    let id = binding_fixture(&mut store)?;
    let thread = store.set_setup(
        &id,
        Some(Setup {
            state: SetupState::Preparing,
            detail: "Creating worktree topic".into(),
            reason: None,
        }),
    )?;
    let path = data.join(format!("worktree-{id}.json"));
    fs_err::write(&path, serde_json::to_string(&intent)?)?;
    let bound = finish_setup(&mut store, &path, &thread, Some(&intent), Ok(workspace))?.unwrap();
    assert!(bound.setup.is_none());
    let details = store.details(&id)?;
    assert!(
        details["journal"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == "worktree" && entry["data"]["branch"] == "topic")
    );
    let mut mismatched = intent;
    mismatched["branch"] = json!("wrong");
    assert!(block_on(setup_worktree(&Machine, &mismatched, limit)).is_err());
    Ok(())
}

#[test]
fn slugs_are_short_lowercase_and_hyphenated() {
    assert_eq!(
        slug("Investigate startup latency"),
        "investigate-startup-latency"
    );
    assert_eq!(slug("  auto  pool / release!! "), "auto-pool-release");
    assert_eq!(slug("!!!"), "");
    assert!(slug(&"word ".repeat(30)).len() <= 40);
    assert!(!slug(&"word ".repeat(30)).ends_with('-'));
}

#[test]
fn worktree_defaults_use_managed_and_custom_parent_directories() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (location, parent) in [
        (WorktreeLocation::Managed, managed_worktree_directory()?),
        (WorktreeLocation::Custom, root.path().join("new parent")),
    ] {
        let settings = Worktrees {
            branch_prefix: "fix/".into(),
            location,
            directory: parent.to_string_lossy().into_owned(),
        };
        let picked = defaults("/source/project", "Task", &settings)?;
        assert_eq!(picked.branch, "fix/task");
        assert_eq!(
            std::path::Path::new(&picked.destination),
            parent.join("project-task")
        );
    }
    Ok(())
}

#[test]
fn worktree_defaults_use_adjacent_location() {
    let settings = Worktrees {
        branch_prefix: "ada/".into(),
        ..Worktrees::default()
    };
    let picked = defaults("/Users/ada/code/webapp", "Fix the scheduler!", &settings).unwrap();
    assert_eq!(picked.branch, "ada/fix-the-scheduler");
    assert_eq!(
        picked.destination.replace('\\', "/"),
        "/Users/ada/code/webapp-fix-the-scheduler"
    );
    let blank = defaults("/Users/ada/code/webapp", "!!!", &settings).unwrap();
    assert_eq!(blank.branch, "ada/thread");
    assert_eq!(
        blank.destination.replace('\\', "/"),
        "/Users/ada/code/webapp-thread"
    );
}

#[test]
fn primary_checkout_is_the_parent_of_a_dot_git_directory() {
    assert_eq!(
        crate::project::primary_checkout("/Users/ada/code/webapp/.git"),
        Some("/Users/ada/code/webapp".to_owned())
    );
    assert_eq!(crate::project::primary_checkout("/srv/bare.git"), None);
}

#[test]
fn project_argument_takes_the_last_positional_path_relative_to_cwd() {
    fn args(list: &[&str]) -> std::vec::IntoIter<String> {
        list.iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }
    assert_eq!(
        crate::app::project_argument(args(&["."]), Some("/work".into())),
        Some("/work/.".into())
    );
    assert_eq!(
        crate::app::project_argument(args(&["--flag", "/abs"]), Some("/work".into())),
        Some("/abs".into())
    );
    assert_eq!(
        crate::app::project_argument(args(&[]), Some("/work".into())),
        None
    );
}

#[test]
fn a_launch_takes_subcommands_folders_files_and_links_and_refuses_the_rest() {
    use crate::app::{Launch, launch};
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path();
    fs_err::create_dir(cwd.join("project")).unwrap();
    fs_err::write(cwd.join("notes.md"), "").unwrap();
    let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let window = |project: Option<std::path::PathBuf>, link: Option<&str>| Launch::Window {
        project,
        link: link.map(str::to_owned),
        new_window: false,
    };
    // No arguments, a folder, a file, or a link: the window.
    assert_eq!(launch(&[], Some(cwd)), window(None, None));
    assert_eq!(
        launch(&args(&["project"]), Some(cwd)),
        window(Some(cwd.join("project")), None)
    );
    assert_eq!(
        launch(&args(&["./notes.md"]), Some(cwd)),
        window(Some(cwd.join("./notes.md")), None)
    );
    let link = "river-pilot://thread/7d3c?question=q1";
    assert_eq!(launch(&args(&[link]), Some(cwd)), window(None, Some(link)));
    let url = format!("file://{}", cwd.join("project").display());
    assert_eq!(
        launch(&args(&[&url, "-psn_0_12345"]), Some(cwd)),
        window(Some(cwd.join("project")), None)
    );
    // Another window, alone or with what it opens.
    assert_eq!(
        launch(&args(&["--new-window"]), Some(cwd)),
        Launch::Window {
            project: None,
            link: None,
            new_window: true,
        }
    );
    assert_eq!(
        launch(&args(&["--new-window", link]), Some(cwd)),
        Launch::Window {
            project: None,
            link: Some(link.to_owned()),
            new_window: true,
        }
    );
    // Help, in each spelling, before anything else is looked at.
    for help in [&["--help"][..], &["-h"], &["help"], &["project", "--help"]] {
        assert_eq!(launch(&args(help), Some(cwd)), Launch::Help, "{help:?}");
    }
    // The daemon's commands, and its command line either way.
    assert_eq!(
        launch(&args(&["daemon", "status"]), Some(cwd)),
        Launch::Daemon(args(&["status"]))
    );
    assert_eq!(
        launch(&args(&["cli", "backend", "models"]), Some(cwd)),
        Launch::Daemon(args(&["cli", "backend", "models"]))
    );
    // A word that is no folder, a flag, or a path that is not there: refused.
    assert_eq!(
        launch(&args(&["models"]), Some(cwd)),
        Launch::Refused("unknown command \"models\"".into())
    );
    assert_eq!(
        launch(&args(&["--verbose"]), Some(cwd)),
        Launch::Refused("unknown option \"--verbose\"".into())
    );
    assert_eq!(
        launch(&args(&["./missing"]), Some(cwd)),
        Launch::Refused(format!(
            "no such folder or file: {}",
            cwd.join("./missing").display()
        ))
    );
    assert_eq!(
        launch(&args(&["project", "backend"]), Some(cwd)),
        Launch::Refused(format!(
            "no such folder or file: {}",
            cwd.join("backend").display()
        ))
    );
}

#[test]
fn a_river_pilot_link_is_no_project_and_a_file_url_names_its_path() {
    fn args(list: &[&str]) -> std::vec::IntoIter<String> {
        list.iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }
    let link = "river-pilot://thread/7d3c?question=q1";
    assert_eq!(
        crate::app::project_argument(args(&[link]), Some("/work".into())),
        None
    );
    assert_eq!(
        crate::app::project_argument(
            args(&["/abs", "RIVER-PILOT://thread/x"]),
            Some("/work".into())
        ),
        Some("/abs".into())
    );
    #[cfg(unix)]
    assert_eq!(
        crate::app::project_argument(args(&["file:///srv/my%20app"]), Some("/work".into())),
        Some("/srv/my app".into())
    );
    #[cfg(windows)]
    assert_eq!(
        crate::app::project_argument(args(&["file:///C:/srv/my%20app"]), Some(r"C:\work".into())),
        Some(r"C:\srv\my app".into())
    );
    assert_eq!(
        crate::app::link_argument(args(&["/abs", link, "river-pilot:thread/y"])),
        Some("river-pilot:thread/y".to_owned())
    );
    assert_eq!(crate::app::link_argument(args(&["/abs", "--flag"])), None);
    // A path that merely starts with the word is a path.
    assert!(!crate::app::is_river_pilot_link("river-pilot/thread"));
    assert!(!crate::app::is_river_pilot_link("./river-pilot:x"));
    assert!(crate::app::is_river_pilot_link("River-Pilot://thread/x"));
}

#[test]
fn chat_model_filter_drops_non_chat_families_and_dated_snapshots() {
    assert!(crate::app::is_chat_model("gpt-5.5"));
    assert!(crate::app::is_chat_model("gpt-5.5-pro"));
    assert!(crate::app::is_chat_model("o3"));
    assert!(!crate::app::is_chat_model("gpt-5.5-2026-03-01"));
    assert!(crate::app::is_dated_snapshot("claude-haiku-4-5-20251001"));
    assert!(!crate::app::is_dated_snapshot("claude-opus-4-6"));
    assert!(!crate::app::is_dated_snapshot("claude-sonnet-5"));
    assert!(!crate::app::is_chat_model("whisper-1"));
    assert!(!crate::app::is_chat_model("gpt-4o-mini-tts"));
    assert!(!crate::app::is_chat_model("gpt-4o-realtime-preview"));
    assert!(!crate::app::is_chat_model("text-embedding-3-large"));
    // Gemini models that make music, images or video, not text.
    for model in [
        "lyria-3-clip-preview",
        "lyria-3-pro-preview",
        "gemini-nano-banana-2.1",
        "gemini-omni-1.1-flash",
        "gemini-omni-1.2-flash",
        "gemini-2.5-flash-image",
        "imagen-4.0-generate-001",
    ] {
        assert!(!crate::app::is_chat_model(model), "{model}");
    }
    for model in [
        "gemini-3.1-pro-preview",
        "gemini-3-flash",
        "gemini-2.5-flash-lite",
    ] {
        assert!(crate::app::is_chat_model(model), "{model}");
    }
    // A deployment's handle, not a model's name.
    assert!(!crate::app::is_chat_model("dep-6b6b20bd998f"));
    assert!(!crate::app::is_chat_model("ep-e951a2c4/glm53"));
    for model in [
        "GLM-5.3",
        "Qwen/Qwen3.8-27B-FP8",
        "deepseek-ai/DeepSeek-V4.1-Flash",
        "gpt-6-astra",
        "o4-mini",
        "claude-opus-5-5",
        "gemini-4-argon",
        "abc-deadbeef",
        "ep-abc123",
    ] {
        assert!(crate::app::is_chat_model(model), "{model}");
    }
}

/// GitHub's answer to `enqueuePullRequest` that queued the PR.
const ENQUEUED: &str =
    r#"{"data":{"enqueuePullRequest":{"mergeQueueEntry":{"state":"QUEUED","position":2}}}}"#;

/// What `gh pr merge` prints when GitHub refuses auto-merge on a repository
/// that has it turned off, as it printed it on riverai-org/river-pilot.
const AUTO_MERGE_OFF: &str =
    "GraphQL: Auto merge is not allowed for this repository (enablePullRequestAutoMerge)";

/// The arguments of each `gh` call a stand-in got.
type GhCalls = Arc<Mutex<Vec<Vec<String>>>>;

/// How `gh` fails as `run_within_env` reports it: its stderr, kept apart
/// from the command line it is wrapped in.
fn gh_failed(command: &str, stderr: &str) -> anyhow::Error {
    anyhow::Error::new(crate::workflow::CommandFailure::failed(
        format!("{stderr}\n"),
        format!("{stderr}\n"),
    ))
    .context(format!("gh {command} failed in /data: {stderr}\n"))
}

/// A `gh` stand-in that records its arguments and answers each call in turn.
fn recorded_gh(
    answers: Vec<Result<String, anyhow::Error>>,
) -> (
    GhCalls,
    impl Fn(Vec<String>) -> std::future::Ready<Result<String>>,
) {
    let calls: GhCalls = Arc::default();
    let answers = Arc::new(Mutex::new(answers.into_iter()));
    let seen = calls.clone();
    let gh = move |args: Vec<String>| {
        seen.lock().push(args);
        let answer = answers.lock().next().expect("an answer for every gh call");
        std::future::ready(answer)
    };
    (calls, gh)
}

fn enqueue_args(snapshot: &crate::pr::Snapshot) -> Vec<String> {
    vec![
        "api".into(),
        "graphql".into(),
        "-f".into(),
        "query=mutation($id:ID!,$head:GitObjectID){enqueuePullRequest(input:{pullRequestId:$id,expectedHeadOid:$head}){mergeQueueEntry{state position}}}".into(),
        "-f".into(),
        format!("id={}", snapshot.node_id),
        "-f".into(),
        format!("head={}", snapshot.head),
    ]
}

#[test]
fn merge_retries_without_delete_branch_on_a_merge_queue_and_reports_queued() -> Result<()> {
    let snapshot = merge_snapshot("CLEAN");
    let url = snapshot.url.clone();
    let (calls, gh) = recorded_gh(vec![
        Err(gh_failed(
            "pr merge",
            "X Cannot use `-d` or `--delete-branch` when merge queue enabled",
        )),
        Ok(String::new()),
    ]);
    assert!(block_on(merge_with(
        gh,
        &snapshot,
        "--squash",
        MergeStep::Merge
    ))?);
    assert_eq!(
        *calls.lock(),
        vec![
            vec![
                "pr".to_owned(),
                "merge".into(),
                url.clone(),
                "--squash".into(),
                "--delete-branch".into()
            ],
            vec![
                "pr".to_owned(),
                "merge".into(),
                url.clone(),
                "--squash".into()
            ],
        ]
    );

    let (calls, gh) = recorded_gh(vec![Ok(String::new())]);
    assert!(!block_on(merge_with(
        gh,
        &snapshot,
        "--rebase",
        MergeStep::Merge
    ))?);
    assert_eq!(calls.lock().len(), 1);

    let (_, gh) = recorded_gh(vec![Err(gh_failed(
        "pr merge",
        "X Pull request is not mergeable",
    ))]);
    let error = block_on(merge_with(gh, &snapshot, "--squash", MergeStep::Merge))
        .expect_err("other errors propagate");
    assert!(format!("{error:#}").contains("not mergeable"));
    Ok(())
}

#[test]
fn arming_runs_gh_pr_merge_auto_without_deleting_the_branch() -> Result<()> {
    let snapshot = merge_snapshot("BLOCKED");
    let (calls, gh) = recorded_gh(vec![Ok(String::new())]);
    assert!(!block_on(merge_with(
        gh,
        &snapshot,
        "--squash",
        MergeStep::Arm
    ))?);
    assert_eq!(
        *calls.lock(),
        vec![vec![
            "pr".to_owned(),
            "merge".into(),
            snapshot.url.clone(),
            "--squash".into(),
            "--auto".into()
        ]]
    );
    Ok(())
}

/// Where the repository's configuration withholds gh's words from its
/// messages (`crate::credentials`), the merge-queue and auto-merge-off
/// refusals are still told apart, from what gh said: the PR still joins
/// its queue through `enqueuePullRequest`.
#[test]
fn a_refusal_whose_words_are_withheld_is_still_told_apart() -> Result<()> {
    let withheld = |said: &str| {
        anyhow::Error::new(crate::workflow::CommandFailure::failed(
            format!(
                "{} (a remote has a user name)",
                crate::credentials::WITHHELD
            ),
            format!("{said}\n"),
        ))
        .context("gh pr merge failed in /data")
    };
    let snapshot = merge_snapshot("CLEAN");
    let (calls, gh) = recorded_gh(vec![
        Err(withheld(
            "X Cannot use `-d` or `--delete-branch` when merge queue enabled",
        )),
        Err(withheld(AUTO_MERGE_OFF)),
        Ok(ENQUEUED.into()),
    ]);
    assert!(block_on(merge_with(
        gh,
        &snapshot,
        "--squash",
        MergeStep::Merge
    ))?);
    assert_eq!(calls.lock().len(), 3);
    assert_eq!(calls.lock()[2], enqueue_args(&snapshot));
    Ok(())
}

/// A ready PR whose merge queue `gh pr merge` cannot join because the
/// repository has auto-merge turned off joins it through
/// `enqueuePullRequest`, at the head it was read at.
#[test]
fn a_queue_auto_merge_cannot_join_is_joined_through_enqueue() -> Result<()> {
    let snapshot = merge_snapshot("CLEAN");
    let url = snapshot.url.clone();
    let (calls, gh) = recorded_gh(vec![
        Err(gh_failed(
            "pr merge",
            "X Cannot use `-d` or `--delete-branch` when merge queue enabled",
        )),
        Err(gh_failed("pr merge", AUTO_MERGE_OFF)),
        Ok(ENQUEUED.into()),
    ]);
    assert!(block_on(merge_with(
        gh,
        &snapshot,
        "--squash",
        MergeStep::Merge
    ))?);
    assert_eq!(
        *calls.lock(),
        vec![
            vec![
                "pr".to_owned(),
                "merge".into(),
                url.clone(),
                "--squash".into(),
                "--delete-branch".into()
            ],
            vec![
                "pr".to_owned(),
                "merge".into(),
                url.clone(),
                "--squash".into()
            ],
            enqueue_args(&snapshot),
        ]
    );
    assert!(calls.lock()[2].contains(&"id=PR_kwDORiverPilot7".to_owned()));
    assert!(calls.lock()[2].contains(&"head=abc".to_owned()));

    // Armed when it waits, on a branch with a merge queue: queued directly
    // when GitHub takes it.
    let mut waiting = merge_snapshot("BEHIND");
    waiting.merge_queue_enabled = true;
    let (calls, gh) = recorded_gh(vec![
        Err(gh_failed("pr merge", AUTO_MERGE_OFF)),
        Ok(ENQUEUED.into()),
    ]);
    assert!(block_on(merge_with(
        gh,
        &waiting,
        "--squash",
        MergeStep::Arm
    ))?);
    assert_eq!(calls.lock()[1], enqueue_args(&waiting));
    Ok(())
}

fn read_back_args(snapshot: &crate::pr::Snapshot) -> Vec<String> {
    vec![
        "api".into(),
        "graphql".into(),
        "-f".into(),
        "query=query($id:ID!){node(id:$id){... on PullRequest{state mergeStateStatus mergeQueueEntry{state position}}}}".into(),
        "-f".into(),
        format!("id={}", snapshot.node_id),
    ]
}

/// GitHub's answer to the read-back for a PR in the merge queue.
const READ_QUEUED: &str = r#"{"data":{"node":{"state":"OPEN","mergeStateStatus":"BLOCKED","mergeQueueEntry":{"state":"QUEUED","position":3}}}}"#;

/// GitHub's answer to the read-back for a PR outside the merge queue.
const READ_NOT_QUEUED: &str =
    r#"{"data":{"node":{"state":"OPEN","mergeStateStatus":"BLOCKED","mergeQueueEntry":null}}}"#;

/// After any failed `enqueuePullRequest`, what GitHub shows decides: one
/// read of the PR's queue entry and merge state. In the queue is `queued`,
/// a 502 whose request GitHub had carried out among them.
#[test]
fn a_failed_enqueue_whose_pr_github_shows_queued_is_queued() -> Result<()> {
    let mut snapshot = merge_snapshot("BLOCKED");
    snapshot.merge_queue_enabled = true;
    let timed_out = anyhow::Error::new(crate::workflow::CommandFailure::timeout())
        .context("gh api graphql timed out after 30s in /data; inspect state before retrying");
    let failures = [
        Err(gh_failed("api graphql", "gh: Bad Gateway (HTTP 502)")),
        Err(timed_out),
        Ok(r#"{"data":{"enqueuePullRequest":{"mergeQueueEntry":null}}}"#.to_owned()),
    ];
    for failure in failures {
        let (calls, gh) = recorded_gh(vec![
            Err(gh_failed("pr merge", AUTO_MERGE_OFF)),
            failure,
            Ok(READ_QUEUED.to_owned()),
        ]);
        assert!(block_on(merge_with(
            gh,
            &snapshot,
            "--squash",
            MergeStep::Arm
        ))?);
        assert_eq!(calls.lock()[1], enqueue_args(&snapshot));
        assert_eq!(calls.lock()[2], read_back_args(&snapshot));
    }
    // Merged already counts too: merge_outcome then reports it merged.
    let (_, gh) = recorded_gh(vec![
        Err(gh_failed("pr merge", AUTO_MERGE_OFF)),
        Err(gh_failed("api graphql", "gh: Bad Gateway (HTTP 502)")),
        Ok(r#"{"data":{"node":{"state":"MERGED","mergeStateStatus":"UNKNOWN","mergeQueueEntry":null}}}"#.to_owned()),
    ]);
    assert!(block_on(merge_with(
        gh,
        &snapshot,
        "--squash",
        MergeStep::Arm
    ))?);
    Ok(())
}

/// A failed `enqueuePullRequest` whose PR GitHub shows outside the queue is
/// "not in the merge queue", with GitHub's merge state and what the failed
/// call printed, word for word and without its command line; no claim
/// about why beyond that, and never `queued`.
#[test]
fn a_failed_enqueue_whose_pr_github_shows_unqueued_says_so_with_the_error() {
    let mut snapshot = merge_snapshot("BLOCKED");
    snapshot.merge_queue_enabled = true;
    let refused = r#"{"data":{"enqueuePullRequest":null},"errors":[{"type":"UNPROCESSABLE","path":["enqueuePullRequest"],"locations":[{"line":1,"column":43}],"message":"Required status check \"CI\" is expected."}]}"#;
    let cases = [
        (
            Err(gh_failed(
                "api graphql",
                "gh: Required status check \"CI\" is expected.",
            )),
            "gh: Required status check \"CI\" is expected.",
        ),
        (
            Ok(refused.to_owned()),
            "Required status check \"CI\" is expected.",
        ),
        (
            Err(gh_failed("api graphql", "gh: Bad Gateway (HTTP 502)")),
            "gh: Bad Gateway (HTTP 502)",
        ),
    ];
    for (failure, printed) in cases {
        let (calls, gh) = recorded_gh(vec![
            Err(gh_failed("pr merge", AUTO_MERGE_OFF)),
            failure,
            Ok(READ_NOT_QUEUED.to_owned()),
        ]);
        let error = format!(
            "{:#}",
            block_on(merge_with(gh, &snapshot, "--squash", MergeStep::Arm)).unwrap_err()
        );
        assert_eq!(calls.lock().len(), 3);
        assert_eq!(
            error,
            format!(
                "PR #7 is not in the merge queue; GitHub's merge state for it is BLOCKED. river-pilot/repo has auto-merge turned off, so merge_pr asked GitHub to add it to the queue directly, and that failed: {printed}"
            )
        );
    }
}

/// A failed `enqueuePullRequest` whose read-back fails too says the PR may
/// or may not be queued, with both failures, and to check it.
#[test]
fn a_failed_enqueue_github_cannot_show_says_it_may_or_may_not_be_queued() {
    let mut snapshot = merge_snapshot("BLOCKED");
    snapshot.merge_queue_enabled = true;
    let reads = [
        (
            Err(gh_failed("api graphql", "gh: Bad Gateway (HTTP 502)")),
            "gh: Bad Gateway (HTTP 502)",
        ),
        (
            Ok(r#"{"data":{"node":null}}"#.to_owned()),
            r#"GitHub's answer did not show the PR: {"data":{"node":null}}"#,
        ),
        (
            Ok("<html>502</html>".to_owned()),
            "GitHub's answer was not JSON: <html>502</html>",
        ),
    ];
    for (read, said) in reads {
        let (calls, gh) = recorded_gh(vec![
            Err(gh_failed("pr merge", AUTO_MERGE_OFF)),
            Err(gh_failed("api graphql", "gh: Bad Gateway (HTTP 502)")),
            read,
        ]);
        let error = format!(
            "{:#}",
            block_on(merge_with(gh, &snapshot, "--squash", MergeStep::Arm)).unwrap_err()
        );
        assert_eq!(calls.lock().len(), 3);
        assert!(
            error.starts_with(&format!(
                "PR #7 may or may not be in the merge queue: asking GitHub to add it failed (gh: Bad Gateway (HTTP 502)), and reading it back failed too ({said}"
            )),
            "{error}"
        );
        assert!(
            error.ends_with("Check the PR with pr_status before calling merge_pr again."),
            "{error}"
        );
    }
}

/// With no merge queue to add it to, a PR GitHub will not arm because
/// auto-merge is turned off gets an error that says what it waits on, at
/// once, with no further call; another refusal that mentions auto-merge is
/// passed on as it is.
#[test]
fn arming_with_auto_merge_turned_off_and_no_queue_says_what_the_pr_waits_on() {
    let mut review = merge_snapshot("BLOCKED");
    review.checks[0].state = crate::pr::CheckState::Passed;
    review.expected_checks.clear();
    review.review_decision = "REVIEW_REQUIRED".into();
    let (calls, gh) = recorded_gh(vec![Err(gh_failed("pr merge", AUTO_MERGE_OFF))]);
    let error = format!(
        "{:#}",
        block_on(merge_with(gh, &review, "--squash", MergeStep::Arm)).unwrap_err()
    );
    assert_eq!(calls.lock().len(), 1, "no queue to join");
    assert_eq!(
        error,
        "PR #7 is not ready to merge yet: it waits on a required review. river-pilot/repo has auto-merge turned off, so River Pilot cannot arm it to merge once it is ready. Call merge_pr again when it is: watch_pr with until required_checks_settled and review_changed says when."
    );

    let pending = merge_snapshot("BLOCKED");
    let (_, gh) = recorded_gh(vec![Err(gh_failed("pr merge", AUTO_MERGE_OFF))]);
    let error = format!(
        "{:#}",
        block_on(merge_with(gh, &pending, "--squash", MergeStep::Arm)).unwrap_err()
    );
    assert!(
        error.starts_with(
            "PR #7 is not ready to merge yet: it waits on required checks still running: CI."
        ),
        "{error}"
    );

    let mut queue = merge_snapshot("BLOCKED");
    queue.merge_queue_enabled = true;
    let (calls, gh) = recorded_gh(vec![Err(gh_failed(
        "pr merge",
        "GraphQL: Pull request Auto merge is not allowed while it is a draft (mergePullRequest)",
    ))]);
    let error = format!(
        "{:#}",
        block_on(merge_with(gh, &queue, "--squash", MergeStep::Arm)).unwrap_err()
    );
    assert!(error.contains("(mergePullRequest)"), "{error}");
    assert_eq!(calls.lock().len(), 1);
}

fn merge_snapshot(merge_state: &str) -> crate::pr::Snapshot {
    let mut snapshot = crate::pr::from_responses(
        "https://github.com/river-pilot/repo/pull/7",
        7,
        &json!({"id":"PR_kwDORiverPilot7","state":"OPEN","headRefOid":"abc","mergeable":"MERGEABLE","mergeStateStatus":merge_state,
        "statusCheckRollup":[
            {"name":"CI","status":"IN_PROGRESS","conclusion":""},
            {"name":"Build macOS app","status":"COMPLETED","conclusion":"FAILURE"},
        ]}),
        &[],
        &["CI".to_owned()],
    );
    snapshot.merge_state = merge_state.to_owned();
    snapshot
}

fn armed() -> Option<crate::pr::AutoMerge> {
    Some(crate::pr::AutoMerge {
        enabled_at: "2026-10-28T16:00:00Z".into(),
        enabled_by: "ada".into(),
        merge_method: "SQUASH".into(),
    })
}

#[test]
fn merge_pr_arms_a_blocked_pr_and_merges_a_ready_one() -> Result<()> {
    assert_eq!(merge_step(&merge_snapshot("BLOCKED"))?, MergeStep::Arm);
    assert_eq!(merge_step(&merge_snapshot("BEHIND"))?, MergeStep::Arm);
    for ready in ["CLEAN", "UNSTABLE", "HAS_HOOKS", "UNKNOWN"] {
        assert_eq!(
            merge_step(&merge_snapshot(ready))?,
            MergeStep::Merge,
            "{ready}: a failed advisory check does not block"
        );
    }

    let mut already = merge_snapshot("BLOCKED");
    already.auto_merge = armed();
    assert_eq!(
        merge_step(&already)?,
        MergeStep::Report(MergeOutcome::Armed)
    );
    already.merge_queue = Some(crate::pr::MergeQueue::Queued {
        position: Some(1),
        entry_state: "AWAITING_CHECKS".into(),
        enqueued_at: "2026-10-28T16:00:00Z".into(),
    });
    assert_eq!(
        merge_step(&already)?,
        MergeStep::Report(MergeOutcome::Queued)
    );
    Ok(())
}

#[test]
fn merge_pr_refuses_drafts_closed_prs_and_failed_required_checks() {
    let mut failed = merge_snapshot("BLOCKED");
    failed.checks[0].state = crate::pr::CheckState::Failed;
    let error = format!("{:#}", merge_step(&failed).unwrap_err());
    assert!(error.contains("failed required checks: CI"), "{error}");
    assert!(!error.contains("macOS"), "{error}");

    let mut draft = merge_snapshot("DRAFT");
    draft.draft = true;
    assert!(format!("{:#}", merge_step(&draft).unwrap_err()).contains("draft"));

    let mut merged = merge_snapshot("CLEAN");
    merged.state = "MERGED".into();
    assert!(format!("{:#}", merge_step(&merged).unwrap_err()).contains("not open"));

    let mut unknown = merge_snapshot("CLEAN");
    unknown.checks[0].state = crate::pr::CheckState::Passed;
    unknown.checks[0].required = false;
    unknown.required_checks_error =
        Some("reading the rulesets: gh: Resource not accessible (HTTP 403)".into());
    let unknown_err = format!("{:#}", merge_step(&unknown).unwrap_err());
    assert!(
        unknown_err.contains("could not determine which checks are required"),
        "{unknown_err}"
    );
    assert!(unknown_err.contains("merge it on GitHub"), "{unknown_err}");
    unknown.auto_merge = armed();
    assert!(
        merge_step(&unknown).is_err(),
        "unknown required checks must not be treated as passed even if auto-merge is armed"
    );
}

#[test]
fn merge_outcome_reads_the_pr_after_gh_pr_merge() -> Result<()> {
    let open = merge_snapshot("BLOCKED");
    let error = merge_outcome(&open, &open, false).unwrap_err();
    assert!(format!("{error:#}").contains("not merged, queued, or armed"));
    assert_eq!(
        merge_outcome(&open, &open, true)?,
        MergeOutcome::Queued,
        "gh took the queue path before GitHub reports the entry"
    );

    let mut armed_pr = open.clone();
    armed_pr.auto_merge = armed();
    assert_eq!(merge_outcome(&open, &armed_pr, true)?, MergeOutcome::Armed);

    let mut queued = armed_pr.clone();
    queued.merge_queue = Some(crate::pr::MergeQueue::Queued {
        position: None,
        entry_state: "QUEUED".into(),
        enqueued_at: String::new(),
    });
    assert_eq!(merge_outcome(&open, &queued, false)?, MergeOutcome::Queued);

    let mut merged = open.clone();
    merged.state = "MERGED".into();
    assert_eq!(merge_outcome(&open, &merged, false)?, MergeOutcome::Merged);
    Ok(())
}

/// A PR that took the merge-queue path is no queued one when GitHub shows
/// it closed, or removed from the queue since it was read, before it
/// reports the entry.
#[test]
fn a_pr_closed_or_ejected_after_queuing_is_not_reported_queued() -> Result<()> {
    let open = merge_snapshot("CLEAN");
    let mut closed = open.clone();
    closed.state = "CLOSED".into();
    let error = format!("{:#}", merge_outcome(&open, &closed, true).unwrap_err());
    assert!(error.contains("closed without merging"), "{error}");

    let ejected = |at: &str| crate::pr::MergeQueue::Ejected {
        reason: "failed checks".into(),
        at: at.into(),
    };
    let mut removed = open.clone();
    removed.merge_queue = Some(ejected("2026-11-25T14:20:00Z"));
    let error = format!("{:#}", merge_outcome(&open, &removed, true).unwrap_err());
    assert!(
        error.contains("removed PR #7 without merging it"),
        "{error}"
    );
    assert!(error.contains("failed checks"), "{error}");

    // A removal from before this merge_pr is no news: the queue path stands.
    let mut earlier = open;
    earlier.merge_queue = Some(ejected("2026-11-25T09:00:00Z"));
    assert_eq!(
        merge_outcome(&earlier, &earlier.clone(), true)?,
        MergeOutcome::Queued
    );
    Ok(())
}

#[test]
fn armed_merge_summary_surfaces_review_decision_and_current_review_verdict() {
    let mut blocked = merge_snapshot("BLOCKED");
    blocked.head = "d22594bf953132987cd025ed464d70137a0c2eab".into();
    blocked.review_decision = "REVIEW_REQUIRED".into();
    blocked.auto_merge = armed();
    blocked.comment_review = Some(crate::pr::CommentReview {
        label: "CI review".into(),
        reviewed_head: Some("d22594b".into()),
        verdict: crate::pr::ReviewVerdict::Blocking,
        open_count: 3,
    });
    blocked.reviewed_head_is_current = true;

    let summary = merge_summary(MergeOutcome::Armed, &blocked);
    assert!(
        summary.contains("reviewDecision: REVIEW_REQUIRED"),
        "{summary}"
    );
    assert!(
        summary.contains(
            "review verdict: CI review blocking on d22594b (current head, 3 open issues)"
        ),
        "{summary}"
    );
    assert!(
        summary.contains("current head already carries a blocking review/verdict"),
        "{summary}"
    );

    let mut pending = blocked.clone();
    pending.comment_review = Some(crate::pr::CommentReview {
        label: "CI review".into(),
        reviewed_head: Some("d22594b".into()),
        verdict: crate::pr::ReviewVerdict::Pending,
        open_count: 0,
    });
    let pending_summary = merge_summary(MergeOutcome::Armed, &pending);
    assert!(
        pending_summary.contains("reviewDecision: REVIEW_REQUIRED"),
        "{pending_summary}"
    );
    assert!(
        pending_summary.contains("review verdict: CI review pending on d22594b (current head)"),
        "{pending_summary}"
    );
    assert!(
        !pending_summary.contains("already carries a blocking review/verdict"),
        "{pending_summary}"
    );
}

#[test]
fn saved_workspace_lookup_uses_the_cwd_index() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let plan: Vec<String> = store
        .conn
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::workflow::SAVED_WORKSPACE
        ))?
        .query_map(rusqlite::params!["/work"], |row| row.get(3))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(
        plan.iter()
            .any(|step| step.contains("USING INDEX workspaces_cwd")),
        "{plan:?}"
    );
    assert!(
        !plan.iter().any(|step| step.starts_with("SCAN")),
        "{plan:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn creating_in_a_known_workspace_does_not_wait_for_git() -> Result<()> {
    struct Silent;
    impl crate::app::Events for Silent {
        fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-q"])?;
    let cwd = river_pilot_installer::ipc::strip_windows_verbatim(workspace.path().canonicalize()?)
        .to_string_lossy()
        .into_owned();
    let install = crate::app::Install {
        root: root.path().to_path_buf(),
        resource_dir: root.path().to_path_buf(),
        system_config_dir: root.path().to_path_buf(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(
        install,
        Store::open(root.path())?,
        crate::config::Config::default(),
        None,
    )?);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let core = crate::app::Core::new(
            state,
            std::sync::Arc::new(Silent),
            std::sync::Arc::new(crate::app::NoopPlatform),
        );
        let input = json!({"title":"New thread","cwd":cwd,"model":"test-model"});
        let (first, second) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
        crate::workflow::execute(&core, &first, "create", input.clone(), false).await?;
        let hook = workspace.path().join("slow-fsmonitor");
        river_pilot_harness::fixture::executable(&hook, "#!/bin/sh\nsleep 30\n")?;
        git(
            workspace.path(),
            &["config", "core.fsmonitor", &hook.to_string_lossy()],
        )?;
        let started = std::time::Instant::now();
        let created = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            crate::workflow::execute(&core, &second, "create", input, false),
        )
        .await
        .context("Creating a thread in a known workspace waited on git status")??;
        assert_eq!(created["cwd"], json!(cwd));
        let moved = workspace.path().with_extension("moved");
        fs_err::rename(workspace.path(), &moved)?;
        let missing = crate::workflow::execute(
            &core,
            &Uuid::new_v4().to_string(),
            "create",
            json!({"title":"New thread","cwd":cwd,"model":"test-model"}),
            false,
        )
        .await
        .expect_err("a deleted workspace folder must not create a thread");
        assert!(
            format!("{missing:#}").contains("opening workspace"),
            "{missing:#}"
        );
        let quick = crate::workflow::execute(
            &core,
            &Uuid::new_v4().to_string(),
            "create",
            json!({"title":"New thread","projectOf":first,"model":"test-model"}),
            false,
        )
        .await
        .expect_err("a quick thread must not join a deleted project");
        assert!(
            format!("{quick:#}").contains("opening workspace"),
            "{quick:#}"
        );
        fs_err::rename(&moved, workspace.path())?;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        anyhow::Ok(())
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_after_a_send_reserves_its_delivery_starts_no_session() -> Result<()> {
    struct Quiet;

    impl Events for Quiet {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            Ok(())
        }
    }

    for tools in [false, true] {
        let root = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let state = Arc::new(State::new(
            Install {
                root: root.path().into(),
                resource_dir: root.path().into(),
                system_config_dir: root.path().into(),
                version: "test".into(),
            },
            Store::open(root.path())?,
            Config::default(),
            None,
        )?);
        let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
        let id = Uuid::new_v4().to_string();
        core.state.store.lock().create(
            &id,
            "Reserved",
            Workspace {
                cwd: workspace.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        crate::queue::AFTER_RESERVING.with(|hook| {
            let core = core.clone();
            let id = id.clone();
            hook.borrow_mut().replace(Box::new(move || {
                let kill = if tools {
                    crate::action::Action::KillThreadAndTools { id }
                } else {
                    crate::action::Action::KillThread { id }
                };
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(crate::action::dispatch(
                        &core,
                        crate::action::Actor::User,
                        kill,
                    ))
                })
                .expect("killing the thread");
            }));
        });
        let (_, delivered) = crate::queue::submit(
            &core,
            &id,
            "Start".into(),
            Vec::new(),
            Vec::new(),
            crate::queue::Delivery::Now,
            crate::queue::RequestOrigin::Send {
                request: None,
                from: None,
            },
            core.state.agent.epochs(&id),
        )?;
        assert!(
            crate::queue::AFTER_RESERVING.with(|hook| hook.borrow().is_none()),
            "the kill ran inside submit"
        );
        timeout(Duration::from_secs(10), delivered).await???;
        assert!(
            !core.state.agent.has_session(&id),
            "the reserved delivery started a session after the kill (tools: {tools})"
        );
        assert_eq!(
            core.state.store.lock().thread(&id)?.status,
            crate::model::Status::Killed
        );
        assert_eq!(core.state.store.lock().queued(Some(&id))?.len(), 1);
        core.state.agent.shutdown();
    }
    Ok(())
}

struct QuietEvents;

impl Events for QuietEvents {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// A repository with an `origin`, a core whose store is isolated in `root`,
/// and a thread bound to the repository with an active turn.
async fn worktree_thread(root: &std::path::Path) -> Result<(Core, String, std::path::PathBuf)> {
    let repo = root.join("repo");
    let remote = root.join("remote.git");
    fs_err::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "fixture"])?;
    git(
        root,
        &[
            "clone",
            "--bare",
            repo.to_str().context("repo path")?,
            remote.to_str().context("remote path")?,
        ],
    )?;
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            remote.to_str().context("remote path")?,
        ],
    )?;
    let config_path = root.join("config.toml");
    fs_err::write(&config_path, "")?;
    let state = Arc::new(State::new(
        Install {
            root: root.join("data"),
            resource_dir: root.into(),
            system_config_dir: root.into(),
            version: "test".into(),
        },
        Store::open(&root.join("data"))?,
        crate::config::load(&config_path)?,
        None,
    )?);
    let core = Core::new(state, Arc::new(QuietEvents), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    let workspace = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        repo.to_str().context("repo path")?,
    )
    .await?;
    let mut store = core.state.store.lock();
    store.create(&id, "Agent worktree", workspace)?;
    let mut thread = store.thread(&id)?;
    thread.active_turn = true;
    store.save_thread(&thread)?;
    drop(store);
    Ok((core, id, repo))
}

fn journal_kinds(core: &Core, id: &str) -> Result<Vec<String>> {
    Ok(core.state.store.lock().details(id)?["journal"]
        .as_array()
        .context("journal")?
        .iter()
        .filter_map(|entry| entry["kind"].as_str().map(str::to_owned))
        .collect())
}

#[tokio::test]
async fn an_agent_worktree_failure_goes_to_the_agent_only() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id, repo) = worktree_thread(root.path()).await?;
    git(
        &repo,
        &["remote", "set-url", "origin", "/nonexistent/remote.git"],
    )?;
    let destination = root.path().join("topic");
    let before = core.state.store.lock().thread(&id)?;
    let journal = journal_kinds(&core, &id)?;

    let error = crate::workflow::execute(
        &core,
        &id,
        "create_worktree",
        json!({"branch": "topic", "destination": destination}),
        true,
    )
    .await
    .unwrap_err();

    assert!(
        format!("{error:#}").contains("Creating worktree topic"),
        "the tool gets the cause: {error:#}"
    );
    let after = core.state.store.lock().thread(&id)?;
    assert_eq!(after.cwd, before.cwd);
    assert!(after.setup.is_none(), "no setup banner: {:?}", after.setup);
    assert_eq!(journal_kinds(&core, &id)?, journal, "no journal row");
    assert!(
        !root
            .path()
            .join("data")
            .join(format!("worktree-{id}.json"))
            .exists()
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn an_agent_worktree_binds_the_thread_and_clears_a_stale_failure() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id, _) = worktree_thread(root.path()).await?;
    core.state.store.lock().set_setup(
        &id,
        Some(Setup {
            state: SetupState::Failed,
            detail: "an earlier setup failed".into(),
            reason: None,
        }),
    )?;
    let destination = root.path().join("topic");

    let result = crate::workflow::execute(
        &core,
        &id,
        "create_worktree",
        json!({"branch": "topic", "destination": destination}),
        true,
    )
    .await?;

    let thread = core.state.store.lock().thread(&id)?;
    assert_eq!(result["cwd"], json!(thread.cwd));
    assert_eq!(
        std::path::Path::new(&thread.cwd),
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&destination)?)
    );
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert!(journal_kinds(&core, &id)?.contains(&"worktree".to_owned()));
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_user_worktree_failure_keeps_its_setup_banner() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id, repo) = worktree_thread(root.path()).await?;
    git(
        &repo,
        &["remote", "set-url", "origin", "/nonexistent/remote.git"],
    )?;
    let destination = root.path().join("topic");

    crate::workflow::execute(
        &core,
        &id,
        "create_worktree",
        json!({"branch": "topic", "destination": destination}),
        false,
    )
    .await?;
    assert!(
        timeout(
            Duration::from_secs(10),
            crate::action::await_setup(&core, &id)
        )
        .await?
        .is_err()
    );

    let thread = core.state.store.lock().thread(&id)?;
    let setup = thread
        .setup
        .context("the user's setup failure stays visible")?;
    assert_eq!(setup.state, SetupState::Failed);
    assert!(!setup.detail.is_empty());
    assert!(journal_kinds(&core, &id)?.contains(&"setup".to_owned()));
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_slow_agent_worktree_never_replaces_a_newer_binding() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id, repo) = worktree_thread(root.path()).await?;
    let generation = core.state.store.lock().workspace_generation(&id)?;
    let destination = root.path().join("topic");
    let created = create_worktree(
        &Machine,
        &crate::credentials::Operation::new(),
        repo.to_str().context("repo path")?,
        destination.to_str().context("destination")?,
        "topic",
        Duration::from_secs(60),
    )
    .await?;
    let other = root.path().join("other");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "other",
            other.to_str().context("other")?,
        ],
    )?;
    let switched = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        other.to_str().context("other")?,
    )
    .await?;
    core.state
        .store
        .lock()
        .switch_workspace(&id, switched.clone())?;

    let error = crate::workflow::bind_agent_worktree(
        &mut core.state.store.lock(),
        &id,
        generation,
        created,
        "topic",
    )
    .unwrap_err();

    assert!(format!("{error:#}").contains("changed"), "{error:#}");
    assert_eq!(core.state.store.lock().thread(&id)?.cwd, switched.cwd);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_thread_created_without_a_model_never_waits_on_providers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let silent = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}/v1", silent.local_addr()?);
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            open.push(socket);
        }
    });
    let core = crate::stop_all_tests::core_with_model(root.path(), &base_url)?;
    let id = Uuid::new_v4().to_string();
    let created = timeout(
        Duration::from_secs(2),
        crate::workflow::execute(
            &core,
            &id,
            "create",
            json!({"title":"Debug","cwd":root.path().to_str().unwrap(),"contextWindow":null}),
            false,
        ),
    )
    .await
    .context("creating a thread with no model waited on a provider that never answers")??;
    assert_eq!(created["model"], json!(Config::default().default_model));
    held.abort();
    Ok(())
}

#[tokio::test]
async fn a_thread_created_in_a_warp_is_never_written_outside_it_nor_moves_a_warp() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let workspace = Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let [first, second, loose, id] = std::array::from_fn(|_| Uuid::new_v4().to_string());
    let (first_warp, second_warp) = {
        let mut store = core.state.store.lock();
        for (thread, title) in [(&first, "First"), (&second, "Second"), (&loose, "Loose")] {
            store.create(thread, title, workspace.clone())?;
        }
        let first_warp = store.create_warp("First")?.id;
        let second_warp = store.create_warp("Second")?.id;
        store.assign_warp(&first, Some(&first_warp))?;
        store.assign_warp(&second, Some(&second_warp))?;
        store.conn.execute_batch(&format!(
            "CREATE TEMP TABLE written(warp TEXT);
             CREATE TEMP TRIGGER written_insert AFTER INSERT ON threads WHEN new.id='{id}'
             BEGIN INSERT INTO written VALUES(json_extract(new.body,'$.warp')); END;
             CREATE TEMP TRIGGER written_update AFTER UPDATE ON threads WHEN new.id='{id}'
             BEGIN INSERT INTO written VALUES(json_extract(new.body,'$.warp')); END;"
        ))?;
        (first_warp, second_warp)
    };
    let created = crate::workflow::execute(
        &core,
        &id,
        "create",
        json!({"title":"New thread","untitled":true,"fromThread":second,"warp":second_warp,"contextWindow":null}),
        false,
    )
    .await?;
    assert_eq!(created["warp"], json!(second_warp));
    let mut store = core.state.store.lock();
    let written: Vec<Option<String>> = store
        .conn
        .prepare("SELECT warp FROM temp.written ORDER BY rowid")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(!written.is_empty());
    assert!(
        written
            .iter()
            .all(|warp| warp.as_deref() == Some(&*second_warp)),
        "every write of the new thread's row is inside its warp: {written:?}"
    );
    let order = |store: &Store| -> Result<Vec<(String, Option<String>)>> {
        Ok(store
            .threads()?
            .into_iter()
            .filter(|thread| thread.placement == crate::model::Placement::Active)
            .map(|thread| (thread.id, thread.warp))
            .collect())
    };
    let in_place = vec![
        (first, Some(first_warp)),
        (second, Some(second_warp.clone())),
        (id, Some(second_warp)),
        (loose.clone(), None),
    ];
    assert_eq!(order(&store)?, in_place);
    let empty = store.create_warp("Empty")?.id;
    drop(store);
    let last = Uuid::new_v4().to_string();
    crate::workflow::execute(
        &core,
        &last,
        "create",
        json!({"title":"New thread","fromThread":loose,"warp":empty,"contextWindow":null}),
        false,
    )
    .await?;
    let mut expected = in_place;
    expected.push((last, Some(empty)));
    assert_eq!(
        order(&core.state.store.lock())?,
        expected,
        "an empty warp's first thread goes after every thread"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_missing_workspace_refusal_reaches_the_window_through_eval_call() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let project_cwd = project.path().to_string_lossy().into_owned();
    let existing = Uuid::new_v4().to_string();
    let created = crate::workflow::execute(
        &core,
        &existing,
        "create",
        json!({"title":"Existing","cwd":project_cwd,"model":"test-model"}),
        false,
    )
    .await?;
    let canonical_project_cwd = created["cwd"]
        .as_str()
        .context("created thread carries canonical cwd")?
        .to_owned();
    let warp_id = {
        let mut store = core.state.store.lock();
        let warp = store.create_warp("Deleted workspace warp")?.id;
        store.assign_warp(&existing, Some(&warp))?;
        warp
    };
    // Delete the workspace directory so explicit cwd, projectOf, and (fromThread, warp)
    // all hit Machine::directory.
    drop(project);
    let missing_path = root.path().join("no-such-folder");
    let missing_cwd = missing_path.to_string_lossy().into_owned();
    for (label, input, expected_path) in [
        (
            "explicit missing cwd",
            json!({"title":"New thread","cwd":missing_cwd,"model":"test-model"}),
            missing_cwd.as_str(),
        ),
        (
            "deleted projectOf",
            json!({"title":"New thread","projectOf":existing,"model":"test-model"}),
            canonical_project_cwd.as_str(),
        ),
        (
            "deleted warp fromThread",
            json!({"title":"New thread","fromThread":existing,"warp":warp_id,"model":"test-model"}),
            canonical_project_cwd.as_str(),
        ),
    ] {
        let call = serde_json::to_string(&crate::session::Call {
            id: 1,
            request: crate::session::Request::Workflow {
                thread_id: Uuid::new_v4().to_string(),
                operation: "create".to_owned(),
                input: Some(input),
            },
        })?;
        let reply: Value = serde_json::from_str(
            &crate::session::eval_call(&core, &call, crate::action::Actor::User, None).await?,
        )?;
        let error = reply["error"]
            .as_str()
            .with_context(|| format!("{label} should return an RPC error"))?;
        assert_ne!(
            error,
            crate::errors::INTERNAL_FAILURE,
            "{label} must not collapse into INTERNAL_FAILURE: {error}"
        );
        assert!(
            error.contains("opening workspace") && error.contains(expected_path),
            "{label} should name the missing workspace: {error}"
        );
        assert!(
            error.contains("no such folder"),
            "{label} should explain why opening the workspace failed: {error}"
        );
    }
    // A regular file as the workspace itself hits `!metadata.is_dir()` on every platform.
    let regular_file = root.path().join("not-a-dir");
    fs_err::write(&regular_file, "x")?;
    let regular_file_cwd = regular_file.to_string_lossy().into_owned();
    let call = serde_json::to_string(&crate::session::Call {
        id: 2,
        request: crate::session::Request::Workflow {
            thread_id: Uuid::new_v4().to_string(),
            operation: "create".to_owned(),
            input: Some(json!({"title":"New thread","cwd":regular_file_cwd,"model":"test-model"})),
        },
    })?;
    let reply: Value = serde_json::from_str(
        &crate::session::eval_call(&core, &call, crate::action::Actor::User, None).await?,
    )?;
    let error = reply["error"]
        .as_str()
        .context("regular file workspace must fail")?;
    assert_ne!(error, crate::errors::INTERNAL_FAILURE, "{error}");
    assert!(error.contains("not a directory"), "{error}");
    // A regular file as a parent component (NotADirectory on Unix, NotFound on Windows) also surfaces cleanly.
    let beneath_file = regular_file.join("child").to_string_lossy().into_owned();
    let call = serde_json::to_string(&crate::session::Call {
        id: 3,
        request: crate::session::Request::Workflow {
            thread_id: Uuid::new_v4().to_string(),
            operation: "create".to_owned(),
            input: Some(json!({"title":"New thread","cwd":beneath_file,"model":"test-model"})),
        },
    })?;
    let reply: Value = serde_json::from_str(
        &crate::session::eval_call(&core, &call, crate::action::Actor::User, None).await?,
    )?;
    let error = reply["error"]
        .as_str()
        .context("child under a regular file must fail")?;
    assert_ne!(error, crate::errors::INTERNAL_FAILURE, "{error}");
    #[cfg(unix)]
    assert!(error.contains("not a directory"), "{error}");
    #[cfg(not(unix))]
    assert!(
        error.contains("not a directory") || error.contains("no such folder"),
        "{error}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = root.path().join("locked");
        let inner = locked.join("project");
        fs_err::create_dir_all(&inner)?;
        fs_err::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))?;
        let blocked = std::fs::canonicalize(&inner).is_err();
        if blocked {
            let locked_cwd = inner.to_string_lossy().into_owned();
            let call = serde_json::to_string(&crate::session::Call {
                id: 3,
                request: crate::session::Request::Workflow {
                    thread_id: Uuid::new_v4().to_string(),
                    operation: "create".to_owned(),
                    input: Some(
                        json!({"title":"New thread","cwd":locked_cwd,"model":"test-model"}),
                    ),
                },
            })?;
            let reply: Value = serde_json::from_str(
                &crate::session::eval_call(&core, &call, crate::action::Actor::User, None).await?,
            )?;
            let error = reply["error"]
                .as_str()
                .context("unreadable workspace parent must fail")?;
            assert_ne!(error, crate::errors::INTERNAL_FAILURE, "{error}");
            assert!(
                error.contains("opening workspace") && error.contains("permission denied"),
                "{error}"
            );
        }
        let _ = fs_err::set_permissions(&locked, std::fs::Permissions::from_mode(0o700));
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Alive and not a zombie waiting to be reaped.
#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|output| {
            let stat = String::from_utf8_lossy(&output.stdout);
            !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
        })
}

#[cfg(unix)]
fn read_pid(path: &std::path::Path) -> Result<i32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Ok(text) = fs_err::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            return Ok(pid);
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "the command never wrote its pid"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A daemon that stops under a host command, a Git hook say, takes what the
/// command started with it: the runtime drops the command's future, and its
/// whole process group is killed, not only the command.
#[cfg(unix)]
#[test]
fn a_host_command_given_up_on_takes_its_process_group_with_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pid_file = dir.path().join("background.pid");
    let script = format!("sleep 300 & echo $! > {}; wait", pid_file.display());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let cwd = dir.path().to_string_lossy().into_owned();
    runtime.spawn(async move {
        crate::workflow::run(
            &crate::credentials::Operation::new(),
            "sh",
            &cwd,
            &["-c", &script],
        )
        .await
    });
    let background = read_pid(&pid_file)?;
    assert!(process_alive(background));

    drop(runtime);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while process_alive(background) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !process_alive(background),
        "the command's background process survived the runtime"
    );
    Ok(())
}

/// A host command that finished keeps what it left running, as a terminal
/// would: Git's credential cache, say.
#[cfg(unix)]
#[tokio::test]
async fn a_finished_host_command_keeps_what_it_left_running() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pid_file = dir.path().join("background.pid");
    let script = format!(
        "sleep 300 > /dev/null 2>&1 < /dev/null & echo $! > {}",
        pid_file.display()
    );
    let cwd = dir.path().to_string_lossy().into_owned();
    crate::workflow::run(
        &crate::credentials::Operation::new(),
        "sh",
        &cwd,
        &["-c", &script],
    )
    .await?;
    let background = read_pid(&pid_file)?;
    let alive = process_alive(background);
    let _ = Command::new("kill")
        .args(["-9", &background.to_string()])
        .status();
    assert!(alive, "a finished command's background process was killed");
    Ok(())
}

/// A host command that exited is done with, even while something it left
/// running keeps its output open: its group is not signalled once it was
/// reaped, so a group id the system has since given to others is never hit.
#[cfg(unix)]
#[tokio::test]
async fn a_host_command_that_exited_leaves_its_group_alone_while_its_output_stays_open()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let pid_file = dir.path().join("background.pid");
    let script = format!("sleep 300 & echo $! > {}", pid_file.display());
    let cwd = dir.path().to_string_lossy().into_owned();
    let ran = crate::workflow::run_within(
        &crate::credentials::Operation::new(),
        std::time::Duration::from_secs(2),
        "sh",
        &cwd,
        &["-c", &script],
    )
    .await;
    let background = read_pid(&pid_file)?;
    let alive = process_alive(background);
    let _ = Command::new("kill")
        .args(["-9", &background.to_string()])
        .status();
    assert!(ran.is_err(), "the output stayed open past the limit");
    assert!(alive, "the exited command's group was killed");
    Ok(())
}

/// A worktree setup runs on its own task, for its thread, whoever asked for
/// it. A daemon that stops while it runs kills what its Git hook left
/// running outside the hook's group, and no command of it starts after.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recreate_setup_still_running_at_shutdown_leaves_nothing_behind() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let dir = tempfile::tempdir()?;
    let origin = dir.path().join("origin");
    fs_err::create_dir_all(&origin)?;
    git(&origin, &["init", "-b", "trunk"])?;
    git(&origin, &["commit", "--allow-empty", "-m", "first"])?;
    git(&origin, &["branch", "topic"])?;
    let primary = dir.path().join("primary");
    git(
        dir.path(),
        &[
            "clone",
            "--quiet",
            origin.to_str().context("origin")?,
            primary.to_str().context("primary")?,
        ],
    )?;
    let pid_file = dir.path().join("hook.pid");
    let hook = primary.join(".git/hooks/post-checkout");
    // Written by a child process, so git's start of the hook never meets a
    // descriptor this process holds open for writing (ETXTBSY).
    river_pilot_harness::fixture::executable(
        &hook,
        format!(
            "#!/bin/sh\nperl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' sleep 300 > /dev/null 2>&1 < /dev/null &\necho $! > {}\nexec sleep 300\n",
            pid_file.display()
        ),
    )?;
    let primary_path = primary.to_string_lossy().into_owned();
    let observed = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        &primary_path,
    )
    .await?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(&id, "Recreated", observed)?;
    let intent = crate::workflow::intent_path(&core.state, &id);
    fs_err::create_dir_all(intent.parent().context("intent folder")?)?;
    fs_err::write(
        &intent,
        json!({
            "operation": "recreate",
            "cwd": dir.path().join("worktrees/topic"),
            "repository": primary_path,
            "branch": "topic",
        })
        .to_string(),
    )?;

    crate::workflow::spawn_setup(core.clone(), id.clone())?;

    let ps = |field: &str, pid: i32| {
        Command::new("ps")
            .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let escaped = read_pid(&pid_file)?;
    timeout(Duration::from_secs(10), async {
        while !ps("comm", escaped).ends_with("sleep") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert!(process_alive(escaped), "the hook's child runs");

    core.state.agent.shutdown();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while process_alive(escaped) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let survived = process_alive(escaped);
    if survived {
        let _ = Command::new("kill")
            .args(["-9", &escaped.to_string()])
            .status();
    }
    assert!(!survived, "the hook's escaped child survived the shutdown");
    let late = dir.path().join("late");
    let refused = crate::workflow::TOOL_OWNER
        .scope(
            crate::workflow::ToolOwner::of(&core, &id),
            crate::workflow::run(
                &crate::credentials::Operation::new(),
                "touch",
                &dir.path().to_string_lossy(),
                &[late.to_str().context("late")?],
            ),
        )
        .await;
    assert!(
        refused.is_err() && !late.exists(),
        "a command after the stop does not start"
    );
    Ok(())
}

/// Every table's row count in a store, and every file under its folder but
/// the database's own journal files.
type Holdings = (Vec<(String, i64)>, Vec<std::path::PathBuf>);

/// What `core`'s store under `root` holds; see `Holdings`.
fn holdings(core: &Core, root: &std::path::Path) -> Result<Holdings> {
    let store = core.state.store.lock();
    let tables: Vec<String> = store
        .conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let mut counts = Vec::new();
    for table in tables {
        let count: i64 =
            store
                .conn
                .query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |row| {
                    row.get(0)
                })?;
        counts.push((table, count));
    }
    drop(store);
    let mut files = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let path = entry?.path();
            if path.is_dir() {
                folders.push(path.clone());
            }
            let name = path.to_string_lossy();
            if !["-wal", "-shm", "-journal"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
            {
                files.push(path.strip_prefix(root)?.to_path_buf());
            }
        }
    }
    files.sort();
    Ok((counts, files))
}

/// A window sends nothing naming a thread its host has not confirmed, but
/// it keeps the list of workflow fields that name one by hand: a call it
/// misses must still find a host that answers with an error and changes
/// nothing, for a thread it does not have, as for one being created.
#[tokio::test]
async fn a_workflow_call_naming_a_thread_this_host_lacks_fails_and_creates_nothing() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let unknown = Uuid::new_v4().to_string();
    let before = holdings(&core, root.path())?;
    let cwd = workspace.path().to_string_lossy().into_owned();
    // The operations a window asks of one of its threads.
    for (operation, input) in [
        ("details", json!({"milestones": "newest"})),
        ("workspace", json!({})),
        ("bind", json!({"cwd": cwd})),
        ("thread_instructions", json!({})),
        (
            "set_thread_instructions",
            json!({"previous": "", "instructions": "Be brief."}),
        ),
        (
            "sleep_thread",
            json!({"until": "2099-01-01T00:00:00Z", "reminder": "Later"}),
        ),
        ("wake_thread", json!({})),
        ("persist", json!({"enabled": true})),
        ("dismiss_setup", json!({})),
        ("retry_setup", json!({})),
        (
            "milestone",
            json!({"title": "Done", "kind": "feature", "state": "completed", "evidence": [], "area": "x", "revision": 0}),
        ),
        ("export", json!({})),
        ("thread_diff", json!({})),
        ("refresh_prs", json!({"automatic": true})),
        (
            "update_plan",
            json!({"id": "plan", "revision": 1, "plan": "x"}),
        ),
    ] {
        let answer = crate::workflow::execute(&core, &unknown, operation, input, false).await;
        assert!(
            answer.is_err(),
            "{operation} answered for a thread this host does not have: {answer:?}"
        );
        assert_eq!(
            holdings(&core, root.path())?,
            before,
            "{operation} left something behind for a thread this host does not have"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// The daemon's own command sets the folder where there is no window to.
#[test]
fn a_missing_working_folder_names_the_command_that_sets_it() {
    assert_eq!(
        crate::workflow::no_folder(None),
        "Choose a default working folder in Settings before starting a thread"
    );
    assert_eq!(
        crate::workflow::no_folder(Some("river-pilot-daemon")),
        "Choose a default working folder in Settings, or with `river-pilot-daemon onboard workspace <folder>`, before starting a thread"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_refresh_skips_noop_updates_and_tracks_git_changes() -> Result<()> {
    struct Quiet;
    impl Events for Quiet {
        fn emit(&self, _: &str, _: Value) -> Result<()> {
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-b", "main"])?;
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    )?;
    let cwd =
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(workspace.path())?)
            .to_string_lossy()
            .into_owned();
    let state = Arc::new(State::new(
        Install {
            root: root.path().to_path_buf(),
            resource_dir: root.path().to_path_buf(),
            system_config_dir: root.path().to_path_buf(),
            version: "0.0.0-test".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let core = Core::new(state, Arc::new(Quiet), Arc::new(NoopPlatform));
    let id = Uuid::new_v4().to_string();
    let unobserved = Workspace {
        cwd: cwd.clone(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    core.state
        .store
        .lock()
        .create(&id, "Workspace cache test", unobserved)?;

    // First refresh observes the git repo and persists the workspace row.
    let first = crate::workflow::execute(&core, &id, "workspace", json!({}), false).await?;
    assert_eq!(first["branch"], "main");
    assert_eq!(first["dirty"], false);
    let log_seq_after_first: i64 = core.state.reader.lock().conn.query_row(
        "SELECT coalesce(max(seq), 0) FROM log WHERE tbl='workspaces' AND thread_id=?1",
        [&id],
        |row| row.get(0),
    )?;

    // Second refresh with unchanged git state must hit the cache and skip
    // `UPDATE workspaces` without needing the exclusive `store.lock()`.
    let state_for_lock = core.state.clone();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let lock_holder = std::thread::spawn(move || {
        let _guard = state_for_lock.store.lock();
        let _ = locked_tx.send(());
        let _ = release_rx.recv();
    });
    locked_rx.recv()?;
    let second = tokio::time::timeout(
        Duration::from_secs(5),
        crate::workflow::execute(&core, &id, "workspace", json!({}), false),
    )
    .await;
    let _ = release_tx.send(());
    let _ = lock_holder.join();
    let second = second.context("unchanged workflow(workspace) blocked on store.lock()")??;

    assert_eq!(second["observedAt"], first["observedAt"]);
    let log_seq_after_second: i64 = core.state.reader.lock().conn.query_row(
        "SELECT coalesce(max(seq), 0) FROM log WHERE tbl='workspaces' AND thread_id=?1",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(
        log_seq_after_second, log_seq_after_first,
        "unchanged workspace refresh must not write a no-op UPDATE workspaces"
    );

    // Switching branches invalidates the cache immediately via `.git/HEAD`
    // and persists both the updated workspace row and a git journal entry.
    git(workspace.path(), &["checkout", "-b", "topic"])?;
    let third = crate::workflow::execute(&core, &id, "workspace", json!({}), false).await?;
    assert_eq!(third["branch"], "topic");
    let log_seq_after_branch: i64 = core.state.reader.lock().conn.query_row(
        "SELECT coalesce(max(seq), 0) FROM log WHERE tbl='workspaces' AND thread_id=?1",
        [&id],
        |row| row.get(0),
    )?;
    assert!(log_seq_after_branch > log_seq_after_second);

    // Staging a file invalidates via `.git/index` and flips `dirty` to true.
    fs_err::write(workspace.path().join("staged.txt"), "hello\n")?;
    git(workspace.path(), &["add", "staged.txt"])?;
    let fourth = crate::workflow::execute(&core, &id, "workspace", json!({}), false).await?;
    assert_eq!(fourth["dirty"], true);

    // Committing invalidates via the branch ref and updates `head` + `dirty`.
    git(workspace.path(), &["commit", "-m", "add staged"])?;
    let fifth = crate::workflow::execute(&core, &id, "workspace", json!({}), false).await?;
    assert_eq!(fifth["dirty"], false);
    assert_ne!(fifth["head"], third["head"]);

    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn workspace_cache_invalidates_on_git_mutations_ttl_force_and_explicit_invalidate()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    git(workspace.path(), &["init", "-b", "main"])?;
    git(
        workspace.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    )?;
    let cwd =
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(workspace.path())?)
            .to_string_lossy()
            .into_owned();
    let cache = crate::workflow::WorkspaceCache::default();
    let probes = Arc::new(AtomicUsize::new(0));
    let probe = |force: bool, ttl: Duration| {
        let probes = probes.clone();
        let cwd_ref = cwd.clone();
        let cache = &cache;
        let root_path = root.path();
        async move {
            cache
                .inspect_with(root_path, &cwd_ref, force, ttl, || async {
                    probes.fetch_add(1, Ordering::SeqCst);
                    inspect_workspace(&Machine, &crate::credentials::Operation::new(), &cwd_ref)
                        .await
                })
                .await
        }
    };

    let ttl = Duration::from_secs(15);
    let w1 = probe(false, ttl).await?;
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    assert_eq!(w1.branch.as_deref(), Some("main"));

    // Unchanged state hits cache.
    let w2 = probe(false, ttl).await?;
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    assert_eq!(w2.head, w1.head);

    // Explicit invalidation forces a re-probe.
    cache.invalidate(&cwd);
    let _ = probe(false, ttl).await?;
    assert_eq!(probes.load(Ordering::SeqCst), 2);

    // `force = true` bypasses cache.
    let _ = probe(true, ttl).await?;
    assert_eq!(probes.load(Ordering::SeqCst), 3);

    // TTL expiry forces a re-probe.
    let _ = probe(false, Duration::ZERO).await?;
    assert_eq!(probes.load(Ordering::SeqCst), 4);

    // External branch checkout invalidates immediately even within TTL.
    git(workspace.path(), &["checkout", "-b", "feature"])?;
    let w_branch = probe(false, ttl).await?;
    assert_eq!(probes.load(Ordering::SeqCst), 5);
    assert_eq!(w_branch.branch.as_deref(), Some("feature"));

    // Staging a file invalidates immediately via `.git/index`.
    fs_err::write(workspace.path().join("change.txt"), "data\n")?;
    git(workspace.path(), &["add", "change.txt"])?;
    let w_dirty = probe(false, ttl).await?;
    assert_eq!(probes.load(Ordering::SeqCst), 6);
    assert!(w_dirty.dirty);
    Ok(())
}

#[cfg(unix)]
fn find_executable_on_path(name: &str) -> Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let path = std::env::var_os("PATH").context("PATH is unset")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if let Ok(meta) = fs_err::metadata(&candidate)
            && meta.is_file()
            && meta.permissions().mode() & 0o111 != 0
        {
            return Ok(fs_err::canonicalize(&candidate).unwrap_or(candidate));
        }
    }
    anyhow::bail!("could not locate executable `{name}` on PATH")
}

#[cfg(unix)]
#[tokio::test]
async fn localized_git_probes_force_c_locale_without_breaking_errors_or_commit_hooks() -> Result<()>
{
    const CHILD_ENV: &str = "RIVER_PILOT_TEST_LOCALIZED_GIT_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let wrapper_root = tempfile::tempdir()?;
        let real_git = find_executable_on_path("git")?;
        let wrapper = wrapper_root.path().join("git");
        let real_git_quoted = real_git.to_string_lossy().replace('\'', "'\\''");
        // Emulates a localized git build (e.g. Homebrew git on macOS under
        // zh-Hans-CN or Linux gettext with LANGUAGE) unless LC_ALL=C and
        // LANGUAGE is empty/unset. Also simulates a non-"not a git repository"
        // rev-parse error (dubious ownership) when `.dubious-ownership` exists.
        river_pilot_harness::fixture::executable(
            &wrapper,
            format!(
                r#"#!/bin/sh
has_rev_parse=0
has_worktree_or_common=0
has_remote=0
has_verbose=0
has_ls_remote=0
for arg in "$@"; do
    case "$arg" in
        rev-parse) has_rev_parse=1 ;;
        --is-inside-work-tree|--git-common-dir) has_worktree_or_common=1 ;;
        remote) has_remote=1 ;;
        -v) has_verbose=1 ;;
        ls-remote) has_ls_remote=1 ;;
    esac
done
if [ "$has_rev_parse" -eq 1 ] && [ "$has_worktree_or_common" -eq 1 ]; then
    if [ -e ".dubious-ownership" ]; then
        printf 'fatal: detected dubious ownership in repository at '\''%s'\''\n' "$PWD" >&2
        exit 128
    fi
    if [ "${{LC_ALL:-}}" != "C" ] || [ -n "${{LANGUAGE:-}}" ]; then
        printf '致命错误：不是 Git 仓库（或者任何父目录）：.git\n' >&2
        exit 128
    fi
fi
if [ "$has_remote" -eq 1 ] && [ "$has_verbose" -eq 1 ]; then
    if [ "${{LC_ALL:-}}" != "C" ] || [ -n "${{LANGUAGE:-}}" ]; then
        printf 'origin\thttps://example.invalid/team/r.git (获取)\n'
        exit 0
    fi
fi
if [ "$has_ls_remote" -eq 1 ]; then
    if [ "${{LC_ALL:-}}" != "C" ] || [ -n "${{LANGUAGE:-}}" ]; then
        printf '致命错误：ls-remote 未强制 C locale\n' >&2
        exit 128
    fi
fi
exec '{real_git_quoted}' "$@"
"#
            ),
        )?;
        let mut paths = vec![wrapper_root.path().to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let joined_path = std::env::join_paths(paths)?;

        let mut command = Command::new(std::env::current_exe()?);
        river_pilot_harness::fixture::without_profile(&mut command);
        let output = command
            .args([
                "workflow_tests::localized_git_probes_force_c_locale_without_breaking_errors_or_commit_hooks",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("PATH", joined_path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LC_ALL", "zh_CN.UTF-8")
            .env("LC_MESSAGES", "zh_CN.UTF-8")
            .env("LANGUAGE", "zh_CN:zh")
            .env("LANG", "zh_CN.UTF-8")
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "localized git child failed:\n{stdout}\n{stderr}"
        );
        assert!(
            stdout.contains("1 passed"),
            "localized git child did not run the test:\n{stdout}"
        );
        return Ok(());
    }

    let root = tempfile::tempdir()?;
    let plain = root.path().join("plain");
    fs_err::create_dir(&plain)?;
    let plain_cwd = plain.to_string_lossy().into_owned();
    let plain_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&plain)?)
            .to_string_lossy()
            .into_owned();

    // 1. Plain non-Git folders succeed under localized git in both
    //    `inspect_workspace` and `project::root`.
    let observed =
        inspect_workspace(&Machine, &crate::credentials::Operation::new(), &plain_cwd).await?;
    assert_eq!(observed.cwd, plain_canon);
    assert_eq!(observed.repository, None);
    assert_eq!(observed.branch, None);
    assert_eq!(observed.head, None);
    assert!(!observed.dirty);

    let project = crate::project::root(&Machine, &plain_cwd).await?;
    assert_eq!(project.root, plain_canon);
    assert_eq!(project.name, "plain");

    // 2. Real git errors (such as dubious ownership) must still surface as
    //    errors rather than being misclassified as non-Git folders.
    let dubious = root.path().join("dubious");
    fs_err::create_dir(&dubious)?;
    fs_err::write(dubious.join(".dubious-ownership"), "")?;
    let dubious_cwd = dubious.to_string_lossy().into_owned();
    let Err(ws_err) = inspect_workspace(
        &Machine,
        &crate::credentials::Operation::new(),
        &dubious_cwd,
    )
    .await
    else {
        anyhow::bail!("dubious ownership must still fail inspect_workspace");
    };
    assert!(
        format!("{ws_err:#}").contains("dubious ownership"),
        "expected dubious ownership error from inspect_workspace, got: {ws_err:#}"
    );
    let Err(project_err) = crate::project::root(&Machine, &dubious_cwd).await else {
        anyhow::bail!("dubious ownership must still fail project::root");
    };
    assert!(
        format!("{project_err:#}").contains("dubious ownership"),
        "expected dubious ownership error from project::root, got: {project_err:#}"
    );

    // 3. `credentials.rs` internal `git remote -v` probes (both async and
    //    blocking) must force C locale even when caller `envs` set a non-C
    //    locale.
    let repo = root.path().join("repo");
    fs_err::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["config", "user.name", "River Pilot Test"])?;
    git(&repo, &["config", "user.email", "test@example.invalid"])?;
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/team/r.git",
        ],
    )?;
    fs_err::write(repo.join("file.txt"), "one\n")?;
    git(&repo, &["add", "file.txt"])?;
    git(&repo, &["commit", "-m", "initial"])?;
    let repo_cwd = repo.to_string_lossy().into_owned();
    const LOCALIZED_CALLER_ENVS: [(&str, &str); 4] = [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("LC_ALL", "zh_CN.UTF-8"),
        ("LANGUAGE", "zh_CN"),
    ];
    let started = crate::credentials::at_start("git", &repo_cwd, &LOCALIZED_CALLER_ENVS).await;
    let shown = crate::credentials::stderr(
        "git",
        &repo_cwd,
        "fatal: plain error",
        &LOCALIZED_CALLER_ENVS,
        started,
    )
    .await;
    assert_eq!(
        shown, "fatal: plain error",
        "async credentials git probe must force C locale over inherited and caller envs"
    );
    let started_blocking =
        crate::credentials::at_start_blocking("git", &repo_cwd, &LOCALIZED_CALLER_ENVS);
    let shown_blocking = crate::credentials::stderr_blocking(
        "git",
        &repo_cwd,
        "fatal: plain error",
        &LOCALIZED_CALLER_ENVS,
        started_blocking,
    );
    assert_eq!(
        shown_blocking, "fatal: plain error",
        "blocking credentials git probe must force C locale over inherited and caller envs"
    );

    // 4. Remote-contacting `run_inspect_within` (e.g. `ls-remote`) and
    //    sandboxed helper envs (used by `migrate.rs` and sandboxed worktree
    //    commands) carry both `LC_ALL=C` and `LANGUAGE=""`.
    let listed = crate::git::run_inspect_within(
        &Machine,
        &crate::credentials::Operation::new(),
        Duration::from_secs(30),
        &repo_cwd,
        &["ls-remote", "--heads", &repo_cwd],
    )
    .await?;
    assert!(
        listed.contains("refs/heads/main"),
        "remote run_inspect_within must force C locale: {listed}"
    );
    for allow_remote in [false, true] {
        let helpers = crate::git::build_disabled_helpers(&repo_cwd, "", allow_remote)?;
        let envs = helpers.env_refs();
        assert!(envs.contains(&("LC_ALL", "C")), "{envs:?}");
        assert!(envs.contains(&("LANGUAGE", "")), "{envs:?}");
    }

    // 5. User-triggered `git commit` must keep the user's inherited locale for
    //    repository hooks (e.g. UTF-8 tools in pre-commit).
    let hook_locale = root.path().join("hook-locale.txt");
    let hook_locale_quoted = hook_locale.to_string_lossy().replace('\'', "'\\''");
    let pre_commit = repo.join(".git/hooks/pre-commit");
    river_pilot_harness::fixture::executable(
        &pre_commit,
        format!(
            "#!/bin/sh\nprintf '%s|%s' \"${{LC_ALL:-}}\" \"${{LANGUAGE:-}}\" > '{hook_locale_quoted}'\nexit 0\n"
        ),
    )?;
    fs_err::write(repo.join("file.txt"), "two\n")?;
    crate::git::commit_paths(
        &Machine,
        &crate::credentials::Operation::new(),
        &repo_cwd,
        "keep hook locale",
        &[],
    )
    .await?;
    assert_eq!(
        fs_err::read_to_string(&hook_locale)?,
        "zh_CN.UTF-8|zh_CN:zh",
        "git commit hooks must inherit the user's locale"
    );
    Ok(())
}

#[tokio::test]
async fn unicode_cjk_workspaces_preserve_paths_branches_and_subjects() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plain = root.path().join("中文非仓库-日本語");
    fs_err::create_dir(&plain)?;
    let plain_cwd = plain.to_string_lossy().into_owned();
    let plain_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&plain)?)
            .to_string_lossy()
            .into_owned();

    let observed_plain =
        inspect_workspace(&Machine, &crate::credentials::Operation::new(), &plain_cwd).await?;
    assert_eq!(observed_plain.cwd, plain_canon);
    assert_eq!(observed_plain.repository, None);

    let plain_project = crate::project::root(&Machine, &plain_cwd).await?;
    assert_eq!(plain_project.root, plain_canon);
    assert_eq!(plain_project.name, "中文非仓库-日本語");

    let repo = root.path().join("中文仓库-日本語");
    fs_err::create_dir(&repo)?;
    git(&repo, &["init", "-b", "分支-测试"])?;
    git(&repo, &["config", "user.name", "River Pilot Test"])?;
    git(&repo, &["config", "user.email", "test@example.invalid"])?;
    fs_err::write(repo.join("中文文件.txt"), "你好世界\n")?;
    git(&repo, &["add", "中文文件.txt"])?;
    git(&repo, &["commit", "-m", "提交消息：中文测试"])?;
    fs_err::write(repo.join("未跟踪文件.txt"), "未跟踪\n")?;

    let wt = root.path().join("中文工作树-日本語");
    git(
        &repo,
        &["worktree", "add", "-b", "分支-工作树", wt.to_str().unwrap()],
    )?;

    let repo_cwd = repo.to_string_lossy().into_owned();
    let wt_cwd = wt.to_string_lossy().into_owned();
    let repo_canon =
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&repo)?)
            .to_string_lossy()
            .into_owned();

    let observed_repo =
        inspect_workspace(&Machine, &crate::credentials::Operation::new(), &repo_cwd).await?;
    assert_eq!(observed_repo.cwd, repo_canon);
    assert_eq!(observed_repo.branch.as_deref(), Some("分支-测试"));
    assert!(observed_repo.head.is_some());
    assert!(observed_repo.dirty);
    assert!(
        observed_repo
            .repository
            .as_deref()
            .is_some_and(|r| r.contains("中文仓库-日本語")),
        "expected repository path to preserve UTF-8 CJK characters: {:?}",
        observed_repo.repository
    );

    let repo_project = crate::project::root(&Machine, &repo_cwd).await?;
    let wt_project = crate::project::root(&Machine, &wt_cwd).await?;
    assert_eq!(repo_project.name, "中文仓库-日本語");
    assert_eq!(repo_project, wt_project);

    let observed_head =
        crate::git::head(&Machine, &crate::credentials::Operation::new(), &repo_cwd).await?;
    assert_eq!(
        observed_head.as_ref().map(|(_, subject)| subject.as_str()),
        Some("提交消息：中文测试")
    );

    let listing = crate::git::run_inspect(
        &Machine,
        &crate::credentials::Operation::new(),
        &repo_cwd,
        &["worktree", "list", "--porcelain"],
    )
    .await?;
    assert!(listing.contains("中文仓库-日本語"), "{listing}");
    assert!(listing.contains("中文工作树-日本語"), "{listing}");
    assert!(listing.contains("branch refs/heads/分支-测试"), "{listing}");
    assert!(
        listing.contains("branch refs/heads/分支-工作树"),
        "{listing}"
    );
    Ok(())
}
