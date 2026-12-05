use anyhow::{Context, Result};
use serde_json::json;
use uuid::Uuid;

use crate::{migrate, model::Workspace, snapshot, store::Store};

fn create(store: &mut Store, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        title,
        Workspace {
            cwd: "/work".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    for n in 0..20 {
        store.event(&json!({"threadId":id,"kind":"item","item":{"id":format!("reply-{n}"),"threadId":id,"kind":"assistant","text":format!("Reply {n} {}", "x".repeat(2000)),"state":"complete"}}))?;
    }
    Ok(id)
}

#[test]
fn snapshot_round_trips_the_store_and_its_files() -> Result<()> {
    let source = tempfile::tempdir()?;
    let config_dir = source.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let config = config_dir.join("config.toml");
    fs_err::write(&config, "keepAwake = false\n")?;
    fs_err::write(
        config_dir.join("keybindings.toml"),
        "send = \"mod+enter\"\n",
    )?;
    let root = source.path().join("data");
    fs_err::create_dir_all(&root)?;
    fs_err::write(root.join("remote-control-host-id"), "mac-1")?;
    let mut store = Store::open(&root)?;
    let first = create(&mut store, "First")?;
    let second = Uuid::new_v4().to_string();
    store.create(
        &second,
        "Second",
        Workspace {
            cwd: "/work".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.delete_empty_thread(&second)?;
    fs_err::create_dir_all(root.join("attachments"))?;
    fs_err::write(root.join("attachments").join("shot.png"), b"png!")?;
    let memory = crate::memory::Memory::open(&root, crate::memory::ceiling_bytes([200_000]))?;
    let mut approval = crate::memory::HumanAction::new(crate::memory::ActionOp::Approve);
    approval.text = "use the gateway".into();
    approval.scope = crate::memory::Scope::Repo("/home/a/project/.git".into());
    let directive = memory.approve_directive(
        approval,
        crate::memory::Kind::Rule,
        crate::memory::Author::human(Some(&first), None),
        None,
    )?;
    drop(memory);
    fs_err::create_dir_all(root.join("captures").join(&first))?;
    fs_err::write(
        root.join("captures").join(&first).join("out.txt"),
        "captured",
    )?;
    fs_err::write(
        root.join("chatgpt-session.json"),
        r#"{"refresh_token":"refresh-secret-marker"}"#,
    )?;
    store.conn.execute(
        "INSERT INTO events(thread_id,body) VALUES(?1,json_object('kind','status','text',printf('%.*c',200000,'x')))",
        [&first],
    )?;
    store
        .conn
        .execute("DELETE FROM events WHERE length(body)>100000", [])?;
    let transcript = store.transcript_page(&first, None)?;
    let live_pages: i64 = store
        .conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))?;

    let out = source.path().join("river-pilot.snapshot.tar.zst");
    let mut phases = Vec::new();
    let written = snapshot::write(
        &store.conn,
        &root,
        &config,
        "mac-1",
        "0.0.0-test",
        "/home/a",
        Vec::new(),
        "",
        &out,
        &mut |phase| {
            phases.push(phase.to_owned());
        },
    )?;
    assert!(out.is_file());
    assert!(!out.with_extension("partial").exists());
    assert_eq!(written.manifest.host, "mac-1");
    assert!(written.bytes < written.database_bytes, "{written:?}");
    assert!(
        phases.iter().any(|phase| phase.contains("database")),
        "{phases:?}"
    );
    assert_eq!(snapshot::inspect(&out)?.taken_at, written.manifest.taken_at);

    let target = tempfile::tempdir()?;
    let restored_root = target.path().join("data");
    let restored_config = target.path().join("config").join("config.toml");
    let manifest = snapshot::restore(&out, &restored_root, &restored_config, false, "/home/b")?;
    assert_eq!(manifest.host, "mac-1");
    assert_eq!(
        fs_err::read_to_string(&restored_config)?,
        "keepAwake = false\n"
    );
    let restored_keybindings = target.path().join("config").join("keybindings.toml");
    assert_eq!(
        fs_err::read_to_string(&restored_keybindings)?,
        "send = \"mod+enter\"\n"
    );
    assert_eq!(manifest.keybindings, "send = \"mod+enter\"\n");
    assert_eq!(
        fs_err::read(restored_root.join("attachments").join("shot.png"))?,
        b"png!"
    );
    assert_eq!(
        fs_err::read_to_string(restored_root.join("captures").join(&first).join("out.txt"))?,
        "captured"
    );
    assert!(!restored_root.join("remote-control-host-id").exists());
    let restored_memory =
        crate::memory::Memory::open(&restored_root, crate::memory::ceiling_bytes([200_000]))?;
    let moved = restored_memory
        .snapshot()
        .note(&directive.id)
        .cloned()
        .unwrap();
    assert_eq!(
        moved.scope,
        crate::memory::Scope::Repo("/home/b/project/.git".into()),
        "a repository scope follows the workspaces to the new home"
    );
    assert_eq!(moved.text, directive.text);
    assert_eq!(moved.revision, directive.revision + 1);
    assert!(
        restored_memory
            .action(directive.approved_by.as_deref().unwrap())?
            .is_some()
    );
    assert!(!restored_root.join("chatgpt-session.json").exists());
    let unpacked = zstd::decode_all(fs_err::File::open(&out)?)?;
    assert!(
        !unpacked
            .windows(b"refresh-secret-marker".len())
            .any(|window| window == b"refresh-secret-marker"),
        "a snapshot never carries the ChatGPT session"
    );
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &std::path::Path| -> Result<u32> {
            Ok(fs_err::metadata(path)?.permissions().mode() & 0o777)
        };
        assert_eq!(mode(&out)?, 0o600, "the archive is owner-only");
        assert_eq!(mode(&restored_config)?, 0o600, "config.toml is owner-only");
        assert_eq!(mode(&restored_keybindings)?, 0o600);
        assert_eq!(mode(&restored_root.join("threads.sqlite"))?, 0o600);
    }
    let restored = Store::open(&restored_root)?;
    let titles: Vec<String> = restored.threads()?.into_iter().map(|t| t.title).collect();
    assert_eq!(titles, ["First"]);
    let parked = restored.thread(&first)?;
    assert!(
        parked
            .setup
            .as_ref()
            .is_some_and(|setup| setup.state == crate::model::SetupState::Failed
                && setup.detail.contains("/work")),
        "a workspace that is not on this machine parks the thread: {:?}",
        parked.setup
    );
    assert_eq!(restored.transcript_page(&first, None)?, transcript);
    let restored_pages: i64 = restored
        .conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))?;
    assert!(
        restored_pages < live_pages,
        "the snapshot kept the pages a delete freed: {restored_pages} >= {live_pages}"
    );

    assert!(
        snapshot::restore(&out, &restored_root, &restored_config, false, "/home/b").is_err(),
        "restoring over a database needs --replace"
    );
    fs_err::write(&restored_config, "keepAwake = true\n")?;
    snapshot::restore(&out, &restored_root, &restored_config, true, "/home/b")?;
    assert_eq!(
        fs_err::read_to_string(&restored_config)?,
        "keepAwake = true\n",
        "an existing config survives a replace"
    );
    let aside: Vec<_> = fs_err::read_dir(&restored_root)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("replaced-"))
        .collect();
    assert_eq!(aside.len(), 1, "the replaced store is kept aside");
    assert!(aside[0].path().join("threads.sqlite").is_file());
    assert_eq!(Store::open(&restored_root)?.threads()?.len(), 1);
    snapshot::restore(&out, &restored_root, &restored_config, true, "/home/b")?;
    let aside: Vec<_> = fs_err::read_dir(&restored_root)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("replaced-"))
        .collect();
    assert_eq!(aside.len(), 2, "each replace keeps its own backup");
    assert!(
        !fs_err::read_dir(&restored_root)?
            .filter_map(|entry| entry.ok())
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("restoring-")),
        "no staging directory is left behind"
    );
    Ok(())
}

#[test]
fn restore_rewrites_attachment_paths_and_keeps_workspaces_that_exist() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root = source.path().join("data");
    let config = source.path().join("config.toml");
    fs_err::write(&config, "")?;
    let workspace = tempfile::tempdir()?;
    let mut store = Store::open(&root)?;
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Attached",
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
    fs_err::create_dir_all(root.join("attachments"))?;
    let attachment = root.join("attachments").join("abc.png");
    fs_err::write(&attachment, b"png!")?;
    let recorded = attachment.to_string_lossy().into_owned();
    fs_err::create_dir_all(root.join("daily"))?;
    let daily_file = root.join("daily").join("notes.md");
    fs_err::write(&daily_file, b"# notes")?;
    store.conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS daily_files(id TEXT PRIMARY KEY, body TEXT NOT NULL);",
    )?;
    store.conn.execute(
        "INSERT INTO daily_files(id, body) VALUES('d1', ?1)",
        [json!({"id": "d1", "name": "notes.md", "kind": "text", "path": daily_file.to_string_lossy()}).to_string()],
    )?;
    store.conn.execute(
        "INSERT INTO queued_messages(id, thread_id, body) VALUES(?1, ?2, ?3)",
        rusqlite::params![
            Uuid::new_v4().to_string(),
            id,
            json!({"prompt": "look", "attachments": [{"path": recorded, "name": "abc.png", "mediaType": "image/png"}]}).to_string()
        ],
    )?;
    let out = source.path().join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        &store.host,
        "0.0.0-test",
        "/home/a",
        Vec::new(),
        "",
        &out,
        &mut |_| {},
    )?;

    let target = tempfile::tempdir()?;
    let restored_root = target.path().join("elsewhere");
    snapshot::restore(
        &out,
        &restored_root,
        &target.path().join("config.toml"),
        false,
        "/home/b",
    )?;
    let restored = Store::open(&restored_root)?;
    let body: String = restored.conn.query_row(
        "SELECT body FROM queued_messages WHERE thread_id = ?1",
        [&id],
        |row| row.get(0),
    )?;
    let expected = restored_root
        .join("attachments")
        .join("abc.png")
        .to_string_lossy()
        .into_owned();
    assert!(body.contains(&expected), "{body}");
    assert!(!body.contains(&recorded), "{body}");
    assert!(std::path::Path::new(&expected).is_file());
    assert!(
        restored.thread(&id)?.setup.is_none(),
        "a workspace that exists here is left alone"
    );
    let daily_body: String =
        restored
            .conn
            .query_row("SELECT body FROM daily_files WHERE id='d1'", [], |row| {
                row.get(0)
            })?;
    let expected_daily = restored_root
        .join("daily")
        .join("notes.md")
        .to_string_lossy()
        .into_owned();
    assert!(daily_body.contains(&expected_daily), "{daily_body}");
    assert_eq!(fs_err::read(&expected_daily)?, b"# notes");
    Ok(())
}

#[test]
fn a_setup_still_preparing_at_snapshot_time_is_recoverable_after_restore() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root = source.path().join("data");
    let config = source.path().join("config.toml");
    fs_err::write(&config, "")?;
    let workspace = tempfile::tempdir()?;
    let mut store = Store::open(&root)?;
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Preparing",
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
    store.conn.execute(
        "UPDATE threads SET body = json_set(body, '$.setup', json_object('state','preparing','detail','creating a worktree')) WHERE id = ?1",
        [&id],
    )?;
    let out = source.path().join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        &store.host,
        "0.0.0-test",
        "/home/a",
        Vec::new(),
        "",
        &out,
        &mut |_| {},
    )?;
    let target = tempfile::tempdir()?;
    let restored_root = target.path().join("data");
    snapshot::restore(
        &out,
        &restored_root,
        &target.path().join("config.toml"),
        false,
        "/home/b",
    )?;
    let thread = Store::open(&restored_root)?.thread(&id)?;
    let setup = thread.setup.expect("the setup is kept");
    assert_eq!(setup.state, crate::model::SetupState::Failed);
    assert!(setup.detail.contains("moved"), "{}", setup.detail);
    Ok(())
}

#[test]
fn a_failed_restore_puts_the_previous_store_back() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root = source.path().join("data");
    let config = source.path().join("config.toml");
    fs_err::write(&config, "")?;
    let mut store = Store::open(&root)?;
    create(&mut store, "Keep me")?;
    drop(store);
    let bad = source.path().join("bad.tar.zst");
    {
        let file = fs_err::File::create(&bad)?;
        let mut encoder = zstd::Encoder::new(file, 3)?;
        {
            let mut tar = tar::Builder::new(&mut encoder);
            let manifest = serde_json::to_vec(&snapshot::Manifest {
                version: snapshot::MANIFEST_VERSION,
                host: "x".into(),
                taken_at: String::new(),
                river_pilot_version: String::new(),
                schema: 0,
                root: String::new(),
                home: String::new(),
                worktrees: Vec::new(),
                move_id: String::new(),
                keybindings: String::new(),
            })?;
            let mut header = tar::Header::new_gnu();
            header.set_size(manifest.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            tar.append_data(&mut header, "snapshot.json", manifest.as_slice())?;
            let garbage = b"not a database";
            let mut header = tar::Header::new_gnu();
            header.set_size(garbage.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            tar.append_data(&mut header, "threads.sqlite", &garbage[..])?;
            tar.finish()?;
        }
        encoder.finish()?;
    }
    let error = snapshot::restore(&bad, &root, &config, true, "/home/b").unwrap_err();
    assert!(
        format!("{error:#}").contains("integrity") || format!("{error:#}").contains("database"),
        "{error:#}"
    );
    let titles: Vec<String> = Store::open(&root)?
        .threads()?
        .into_iter()
        .map(|t| t.title)
        .collect();
    assert_eq!(titles, ["Keep me"], "the previous store is untouched");
    assert!(
        !fs_err::read_dir(&root)?
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with("replaced-") || name.starts_with("restoring-")
            }),
        "a restore that never got to the swap leaves no backup or staging behind"
    );
    Ok(())
}

#[test]
fn a_move_refuses_while_a_river_pilot_holds_the_store() -> Result<()> {
    let root = tempfile::tempdir()?;
    let held = crate::store::Exclusive::acquire(root.path(), "River Pilot")?;
    let error = match migrate::require_quit(root.path(), "moving it") {
        Ok(_) => panic!("a move took the lock a running River Pilot holds"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("Quit River Pilot first") || error.contains("River Pilot"),
        "{error}"
    );
    let spawning_child = held.lock.file().try_clone()?;
    drop(held);
    crate::store::Exclusive::acquire(root.path(), "again")
        .context("the lock is free once its holder is gone, even while a spawning child holds a copy of its descriptor")?;
    drop(spawning_child);
    Ok(())
}

#[test]
fn a_move_refuses_with_team_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    assert!(migrate::team_state(root.path())?.is_empty());
    let id = create(&mut store, "Asker")?;
    store.conn.execute(
        "INSERT INTO team_conversations(agent, conversation, thread_id) VALUES('helper', 'c1', ?1)",
        [&id],
    )?;
    store
        .conn
        .execute("INSERT INTO team_outbox(body) VALUES('{}')", [])?;
    store.conn.execute(
        "UPDATE threads SET body = json_set(body, '$.publication', json_object('name','helper')) WHERE id = ?1",
        [&id],
    )?;
    let found = migrate::team_state(root.path())?;
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.iter().any(|f| f.contains("published")), "{found:?}");
    assert!(
        found.iter().any(|f| f.contains("conversation")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|f| f.contains("not yet sent")),
        "{found:?}"
    );
    Ok(())
}

#[test]
fn the_moved_to_marker_is_written_read_and_cleared_by_a_restore() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root = source.path().join("data");
    let config = source.path().join("config.toml");
    fs_err::write(&config, "")?;
    let mut store = Store::open(&root)?;
    create(&mut store, "Moved")?;
    assert_eq!(migrate::moved_to(&root)?, None);
    let moved = migrate::MovedTo {
        host: "vm-ada".into(),
        at: "2026-10-30T00:00:00Z".into(),
        snapshot: "/tmp/river-pilot.tar.zst".into(),
        id: "move-1".into(),
    };
    migrate::mark_moved(&root, &moved)?;
    assert_eq!(migrate::moved_to(&root)?, Some(moved.clone()));
    migrate::clear_moved(&root)?;
    assert_eq!(migrate::moved_to(&root)?, None);
    migrate::clear_moved(&root)?;

    migrate::mark_moved(&root, &moved)?;
    let out = source.path().join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        &store.host,
        "0.0.0-test",
        "/home/a",
        Vec::new(),
        "",
        &out,
        &mut |_| {},
    )?;
    drop(store);
    snapshot::restore(&out, &root, &config, true, "/home/a")?;
    assert_eq!(
        migrate::moved_to(&root)?,
        None,
        "a restored store runs here, so the marker goes"
    );
    assert_eq!(migrate::moved_id(&root)?, None);
    Ok(())
}

#[test]
fn a_restored_store_records_the_move_that_brought_it() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root = source.path().join("data");
    let config = source.path().join("config.toml");
    fs_err::write(&config, "")?;
    let mut store = Store::open(&root)?;
    create(&mut store, "Moved")?;
    let out = source.path().join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        &store.host,
        "0.0.0-test",
        "/home/a",
        Vec::new(),
        "move-7",
        &out,
        &mut |_| {},
    )?;
    drop(store);
    let other = tempfile::tempdir()?;
    let root_b = other.path().join("data");
    snapshot::restore(
        &out,
        &root_b,
        &other.path().join("c.toml"),
        false,
        "/home/b",
    )?;
    assert_eq!(migrate::moved_id(&root_b)?, Some("move-7".into()));
    Ok(())
}

fn git(cwd: &std::path::Path, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[test]
fn a_restore_relocates_working_directories_and_recreates_worktrees() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let dir = fs_err::canonicalize(tempdir.path())?;
    let dir = dir.as_path();
    let origin = dir.join("origin.git");
    git(dir, &["init", "--bare", "-b", "main", "origin.git"])?;
    let home_a = dir.join("a");
    let home_b = dir.join("b");
    let checkout_a = home_a.join("code").join("repo");
    fs_err::create_dir_all(&checkout_a)?;
    git(&checkout_a, &["init", "-b", "main"])?;
    fs_err::write(checkout_a.join("README"), "hi")?;
    git(&checkout_a, &["add", "."])?;
    git(&checkout_a, &["commit", "-m", "init"])?;
    git(
        &checkout_a,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    )?;
    git(&checkout_a, &["push", "-u", "origin", "main"])?;
    let worktree_a = home_a.join("code").join("repo-feature");
    git(
        &checkout_a,
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            &worktree_a.to_string_lossy(),
        ],
    )?;
    fs_err::write(worktree_a.join("WORK"), "done")?;
    git(&worktree_a, &["add", "."])?;
    git(&worktree_a, &["commit", "-m", "work"])?;
    let head = git(&worktree_a, &["rev-parse", "HEAD"])?;

    let root = home_a.join("data");
    let config = home_a.join("config.toml");
    fs_err::write(&config, "")?;
    let mut store = Store::open(&root)?;
    let workspace = |cwd: &std::path::Path| Workspace {
        cwd: cwd.to_string_lossy().into_owned(),
        repository: Some(checkout_a.join(".git").to_string_lossy().into_owned()),
        branch: Some("feature".into()),
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let on_branch = Uuid::new_v4().to_string();
    store.create(&on_branch, "On a branch", workspace(&worktree_a))?;
    let on_main = Uuid::new_v4().to_string();
    store.create(&on_main, "On main", workspace(&checkout_a))?;
    let nowhere = Uuid::new_v4().to_string();
    store.create(&nowhere, "Nowhere", workspace(&home_a.join("gone")))?;

    let unpushed = home_a.join("code").join("repo-unpushed");
    git(
        &checkout_a,
        &[
            "worktree",
            "add",
            "-b",
            "unpushed",
            &unpushed.to_string_lossy(),
        ],
    )?;
    let not_on_origin = Uuid::new_v4().to_string();
    store.create(&not_on_origin, "Never pushed", workspace(&unpushed))?;

    fs_err::write(worktree_a.join("SCRATCH"), "wip")?;
    fs_err::write(checkout_a.join("SCRATCH"), "wip")?;
    let (found, mut dirty) = migrate::worktrees(&root)?;
    dirty.sort();
    let mut expected = [
        checkout_a.to_string_lossy().into_owned(),
        worktree_a.to_string_lossy().into_owned(),
    ];
    expected.sort();
    assert_eq!(
        dirty, expected,
        "dirty worktrees and main checkouts are reported, not refused"
    );
    fs_err::remove_file(worktree_a.join("SCRATCH"))?;
    fs_err::remove_file(checkout_a.join("SCRATCH"))?;
    assert_eq!(
        found,
        [
            migrate::Worktree {
                cwd: worktree_a.to_string_lossy().into_owned(),
                repository: checkout_a.to_string_lossy().into_owned(),
                branch: "feature".into(),
            },
            migrate::Worktree {
                cwd: unpushed.to_string_lossy().into_owned(),
                repository: checkout_a.to_string_lossy().into_owned(),
                branch: "unpushed".into(),
            },
        ],
    );
    git(&worktree_a, &["push", "-u", "origin", "feature"])?;
    assert_eq!(git(&origin, &["rev-parse", "refs/heads/feature"])?, head);
    let pushed = found;

    let out = dir.join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        &store.host,
        "0.0.0-test",
        &home_a.to_string_lossy(),
        pushed,
        "",
        &out,
        &mut |_| {},
    )?;
    drop(store);

    let checkout_b = home_b.join("code").join("repo");
    fs_err::create_dir_all(checkout_b.parent().unwrap())?;
    git(
        &home_b,
        &[
            "clone",
            "-q",
            &origin.to_string_lossy(),
            &checkout_b.to_string_lossy(),
        ],
    )?;
    let root_b = home_b.join("data");
    snapshot::restore(
        &out,
        &root_b,
        &home_b.join("config.toml"),
        false,
        &home_b.to_string_lossy(),
    )?;
    let restored = Store::open(&root_b)?;
    let worktree_b = home_b.join("code").join("repo-feature");
    let thread = restored.thread(&on_branch)?;
    assert_eq!(thread.cwd, worktree_b.to_string_lossy());
    assert!(thread.setup.is_none(), "{:?}", thread.setup);
    assert_eq!(git(&worktree_b, &["rev-parse", "HEAD"])?, head);
    assert_eq!(
        git(&worktree_b, &["rev-parse", "--abbrev-ref", "HEAD"])?,
        "feature"
    );
    assert_eq!(fs_err::read_to_string(worktree_b.join("WORK"))?, "done");
    let workspace_b: String = restored.conn.query_row(
        "SELECT body FROM workspaces WHERE thread_id = ?1 ORDER BY id DESC LIMIT 1",
        [&on_branch],
        |row| row.get(0),
    )?;
    assert!(
        workspace_b.contains(&checkout_b.join(".git").to_string_lossy().into_owned()),
        "{workspace_b}"
    );
    assert!(
        !workspace_b.contains(&home_a.to_string_lossy().into_owned()),
        "{workspace_b}"
    );

    let thread = restored.thread(&on_main)?;
    assert_eq!(thread.cwd, checkout_b.to_string_lossy());
    assert!(thread.setup.is_none(), "{:?}", thread.setup);

    let thread = restored.thread(&nowhere)?;
    assert_eq!(thread.cwd, home_b.join("gone").to_string_lossy());
    let setup = thread.setup.expect("a missing directory parks the thread");
    assert_eq!(setup.state, crate::model::SetupState::Failed);
    assert!(
        setup.detail.contains("not on this machine"),
        "{}",
        setup.detail
    );

    let thread = restored.thread(&not_on_origin)?;
    let setup = thread
        .setup
        .expect("a branch that is not on origin parks the thread");
    assert_eq!(setup.state, crate::model::SetupState::Failed);
    assert_eq!(
        setup.reason,
        Some(crate::model::SetupFailure::BranchDeleted)
    );
    assert!(
        setup.detail.contains("gone from origin"),
        "{}",
        setup.detail
    );
    assert!(!home_b.join("code").join("repo-unpushed").exists());

    // The park is durable: Retry has an intent to retry, which fails for
    // the real reason (the branch is gone), not for a missing file.
    let intent_path = root_b.join(format!("worktree-{not_on_origin}.json"));
    let intent: serde_json::Value = serde_json::from_str(&fs_err::read_to_string(&intent_path)?)?;
    assert_eq!(intent["operation"], "recreate");
    assert_eq!(intent["branch"], "unpushed");
    assert_eq!(
        intent["repository"].as_str(),
        Some(checkout_b.to_string_lossy().as_ref())
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let error = match runtime.block_on(crate::workflow::recreate_worktree(
        &crate::machine::Machine,
        &intent,
        std::time::Duration::from_secs(60),
    )) {
        Ok(_) => panic!("a deleted branch cannot be recreated from"),
        Err(error) => error,
    };
    assert!(
        error
            .downcast_ref::<crate::workflow::BranchDeleted>()
            .is_some(),
        "{error:#}"
    );

    // Once the branch is on origin, the same intent recreates the worktree.
    git(&unpushed, &["push", "-u", "origin", "unpushed"])?;
    let recreated = runtime.block_on(crate::workflow::recreate_worktree(
        &crate::machine::Machine,
        &intent,
        std::time::Duration::from_secs(60),
    ))?;
    assert_eq!(recreated.branch.as_deref(), Some("unpushed"));
    assert!(home_b.join("code").join("repo-unpushed").is_dir());
    Ok(())
}

#[test]
fn snapshot_refuses_archives_that_are_not_snapshots() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("not.tar.zst");
    let file = fs_err::File::create(&archive)?;
    let mut encoder = zstd::Encoder::new(file, 1)?;
    {
        let mut tar = tar::Builder::new(&mut encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "stray.txt", b"hi".as_slice())?;
        tar.finish()?;
    }
    encoder.finish()?;
    let error = snapshot::inspect(&archive).unwrap_err().to_string();
    assert!(error.contains("not a River Pilot snapshot"), "{error}");
    assert!(
        snapshot::restore(
            &archive,
            &dir.path().join("data"),
            &dir.path().join("c.toml"),
            false,
            "/home/b",
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn restore_rejects_symlinks_hardlinks_and_special_entries() -> Result<()> {
    let manifest_bytes = serde_json::to_vec(&snapshot::Manifest {
        version: snapshot::MANIFEST_VERSION,
        host: "src".into(),
        taken_at: String::new(),
        river_pilot_version: String::new(),
        schema: 0,
        root: String::new(),
        home: String::new(),
        worktrees: Vec::new(),
        move_id: String::new(),
        keybindings: String::new(),
    })?;

    for (label, entry_type, link_target) in [
        ("symlink", tar::EntryType::Symlink, Some("/etc/passwd")),
        ("hardlink", tar::EntryType::Link, Some("threads.sqlite")),
        ("fifo", tar::EntryType::Fifo, None),
    ] {
        let dir = tempfile::tempdir()?;
        let archive = dir.path().join(format!("{label}.tar.zst"));
        {
            let file = fs_err::File::create(&archive)?;
            let mut encoder = zstd::Encoder::new(file, 1)?;
            {
                let mut tar = tar::Builder::new(&mut encoder);
                let mut header = tar::Header::new_gnu();
                header.set_size(manifest_bytes.len() as u64);
                header.set_mode(0o600);
                header.set_cksum();
                tar.append_data(&mut header, "snapshot.json", manifest_bytes.as_slice())?;

                let mut bad = tar::Header::new_gnu();
                bad.set_entry_type(entry_type);
                bad.set_size(0);
                bad.set_mode(0o644);
                if let Some(target) = link_target {
                    tar.append_link(&mut bad, "attachments/escape", target)?;
                } else {
                    bad.set_cksum();
                    tar.append_data(&mut bad, "attachments/escape", &[][..])?;
                }
                tar.finish()?;
            }
            encoder.finish()?;
        }
        let target_root = dir.path().join("data");
        let error = snapshot::restore(
            &archive,
            &target_root,
            &dir.path().join("config.toml"),
            false,
            "/home/b",
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("unsupported entry type"),
            "{label}: {error:#}"
        );
        assert!(
            !target_root.join("attachments").exists(),
            "{label}: nothing should be restored into data dir"
        );
    }
    Ok(())
}

#[test]
fn stale_team_conversations_are_forgotten_and_live_ones_refuse() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let retired = create(&mut store, "Old asker")?;
    store.conn.execute(
        "UPDATE threads SET body = json_set(body, '$.placement', 'retired') WHERE id = ?1",
        [&retired],
    )?;
    store.conn.execute(
        "INSERT INTO team_conversations(agent, conversation, thread_id) VALUES('helper', 'old', ?1)",
        [&retired],
    )?;
    assert!(
        migrate::team_state(root.path())?.is_empty(),
        "a retired thread's conversation is not live team state"
    );
    assert_eq!(migrate::forget_stale_team_conversations(root.path())?, 1);
    let left: i64 = store
        .conn
        .query_row("SELECT count(*) FROM team_conversations", [], |row| {
            row.get(0)
        })?;
    assert_eq!(left, 0);

    let active = create(&mut store, "Asker")?;
    store.conn.execute(
        "INSERT INTO team_conversations(agent, conversation, thread_id) VALUES('helper', 'c1', ?1)",
        [&active],
    )?;
    let found = migrate::team_state(root.path())?;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(migrate::forget_stale_team_conversations(root.path())?, 0);
    let cleared = migrate::forget_team(root.path())?;
    assert_eq!(cleared.len(), 1, "{cleared:?}");
    assert!(migrate::team_state(root.path())?.is_empty());
    Ok(())
}

#[test]
fn a_restore_that_fails_at_the_last_step_keeps_the_previous_move_markers() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let source = tempfile::tempdir()?;
    let mac = source.path().join("mac");
    let mut store = Store::open(&mac)?;
    create(&mut store, "Moving")?;
    drop(store);
    let mac_config = source.path().join("mac-config.toml");
    fs_err::write(&mac_config, "keepAwake = false\n")?;
    let archive = source.path().join("river-pilot.tar.zst");
    snapshot::write_from_root(
        &mac,
        &mac_config,
        "test",
        "/home/a",
        "new-move",
        &archive,
        &mut |_| {},
    )?;

    let root = source.path().join("host");
    let mut store = Store::open(&root)?;
    create(&mut store, "Keep me")?;
    drop(store);
    migrate::mark_moved_id(&root, "old-move")?;
    let moved = migrate::MovedTo {
        host: "mac".into(),
        at: "2026-10-31T00:00:00Z".into(),
        snapshot: String::new(),
        id: "back".into(),
    };
    migrate::mark_moved(&root, &moved)?;
    let locked = source.path().join("locked");
    fs_err::create_dir_all(&locked)?;
    fs_err::set_permissions(&locked, std::fs::Permissions::from_mode(0o500))?;
    let config = locked.join("config.toml");

    let result = snapshot::restore(&archive, &root, &config, true, "/home/b");
    fs_err::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))?;
    assert!(result.is_err(), "writing the config fails");
    assert_eq!(
        migrate::moved_id(&root)?.as_deref(),
        Some("old-move"),
        "a rolled-back restore does not claim the new move"
    );
    assert_eq!(migrate::moved_to(&root)?, Some(moved));
    let titles: Vec<String> = Store::open(&root)?
        .threads()?
        .into_iter()
        .map(|t| t.title)
        .collect();
    assert_eq!(titles, ["Keep me"], "the previous store is back");

    snapshot::restore(&archive, &root, &config, true, "/home/b")?;
    assert_eq!(migrate::moved_id(&root)?.as_deref(), Some("new-move"));
    assert_eq!(migrate::moved_to(&root)?, None);
    Ok(())
}

#[test]
fn restore_carries_default_workspace_to_the_same_repo_under_this_home() -> Result<()> {
    let laptop = tempfile::tempdir()?;
    let vm = tempfile::tempdir()?;
    fs_err::create_dir_all(laptop.path().join("code/webapp"))?;
    let source = tempfile::tempdir()?;
    let root = source.path().join("data");
    let config = source.path().join("config.toml");
    fs_err::write(
        &config,
        format!(
            "defaultWorkspace = \"{}\"\nkeepAwake = false\n",
            laptop.path().join("code/webapp").display()
        ),
    )?;
    let store = Store::open(&root)?;
    let out = source.path().join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        "mac",
        "0.0.0-test",
        &laptop.path().to_string_lossy(),
        Vec::new(),
        "",
        &out,
        &mut |_| {},
    )?;
    let restore = |config: &std::path::Path| -> Result<crate::config::Config> {
        let target = tempfile::tempdir()?;
        snapshot::restore(
            &out,
            &target.path().join("data"),
            config,
            true,
            &vm.path().to_string_lossy(),
        )?;
        crate::config::load(config)
    };

    let fresh = vm.path().join("fresh.toml");
    assert_eq!(restore(&fresh)?.default_workspace, "");
    assert!(!fs_err::read_to_string(&fresh)?.contains("defaultWorkspace"));
    let existing = vm.path().join("existing.toml");
    fs_err::write(&existing, "[editor]\nfontSize = 15.0\n")?;
    assert_eq!(restore(&existing)?.default_workspace, "");

    fs_err::create_dir_all(vm.path().join("code/webapp"))?;
    let expected = fs_err::canonicalize(vm.path().join("code/webapp"))?
        .to_string_lossy()
        .into_owned();
    let fresh = vm.path().join("fresh-with-repo.toml");
    let restored = restore(&fresh)?;
    assert_eq!(restored.default_workspace, expected);
    assert!(!restored.keep_awake);
    let existing = vm.path().join("existing-with-repo.toml");
    fs_err::write(&existing, "[editor]\nfontSize = 15.0\n")?;
    let restored = restore(&existing)?;
    assert_eq!(restored.default_workspace, expected);
    assert_eq!(restored.editor.font_size, 15.0);
    let chosen = vm.path().join("chosen");
    fs_err::create_dir_all(&chosen)?;
    let chosen = fs_err::canonicalize(chosen)?.to_string_lossy().into_owned();
    let kept = vm.path().join("kept.toml");
    fs_err::write(&kept, format!("defaultWorkspace = \"{chosen}\"\n"))?;
    assert_eq!(restore(&kept)?.default_workspace, chosen);
    Ok(())
}

fn legacy_store(old: &std::path::Path) -> Result<String> {
    let mut store = Store::open(old)?;
    let id = create(&mut store, "Before the daemon")?;
    fs_err::create_dir_all(old.join("attachments"))?;
    let picture = old.join("attachments/picture.png");
    fs_err::write(&picture, b"png")?;
    store.enqueue(
        &id,
        "Look at this".into(),
        Vec::new(),
        vec![crate::model::Attachment {
            path: picture.to_string_lossy().into_owned(),
            name: "picture.png".into(),
            media_type: "image/png".into(),
        }],
    )?;
    fs_err::create_dir_all(old.join("archive"))?;
    fs_err::write(old.join("archive/kept.json"), b"{}")?;
    fs_err::create_dir_all(old.join("compose/drafts"))?;
    fs_err::write(
        old.join("compose/drafts/draft.json"),
        serde_json::to_string(&json!({"attachments":[{"path": picture}]}))?,
    )?;
    fs_err::write(old.join("webview-id"), b"webview")?;
    Ok(id)
}

#[test]
fn a_legacy_copy_reports_progress_only_while_it_holds_the_old_lock() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let progress = format!(
        r#"{{"phase":"copying","files_done":1,"files_total":2,"bytes_done":3,"bytes_total":4,"pid":{}}}"#,
        std::process::id()
    );
    fs_err::write(old.join(snapshot::LEGACY_MIGRATION), &progress)?;
    assert_eq!(
        snapshot::legacy_migration(&old),
        None,
        "a stopped copy's file is ignored"
    );
    let held = crate::store::Exclusive::acquire(&old, "river-pilot-daemon")?;
    assert_eq!(
        snapshot::legacy_migration(&old).map(|value| value["phase"].clone()),
        Some(json!("copying"))
    );
    // Another River Pilot that takes the lock after the copy stopped is not a copy.
    fs_err::write(old.join("store.lock"), "River Pilot (pid 1)\n")?;
    assert_eq!(
        snapshot::legacy_migration(&old),
        None,
        "the lock is held by something other than the copy's daemon"
    );
    // A file from a daemon before copies recorded their pid still counts
    // while the lock is held: it cannot be told from a live copy.
    fs_err::write(
        old.join(snapshot::LEGACY_MIGRATION),
        r#"{"phase":"copying","files_done":1,"files_total":2,"bytes_done":3,"bytes_total":4}"#,
    )?;
    assert_eq!(
        snapshot::legacy_migration(&old).map(|value| value["phase"].clone()),
        Some(json!("copying"))
    );
    drop(held);
    fs_err::remove_file(old.join(snapshot::LEGACY_MIGRATION))?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    assert!(
        !old.join(snapshot::LEGACY_MIGRATION).exists(),
        "the copy removes its progress"
    );
    Ok(())
}

#[test]
fn an_old_mac_store_moves_into_an_empty_daemon_directory_with_its_attachments() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    let id = legacy_store(&old)?;
    fs_err::create_dir_all(&root)?;
    fs_err::write(root.join("daemon-token"), b"token")?;
    Store::open(&root)?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    let store = Store::open(&root)?;
    assert_eq!(store.threads()?.len(), 1);
    let queued = store.queued(Some(&id))?;
    let attachment = std::path::Path::new(&queued[0].attachments[0].path).to_owned();
    assert_eq!(attachment, root.join("attachments/picture.png"));
    assert_eq!(fs_err::read(&attachment)?, b"png");
    assert!(root.join("archive/kept.json").exists());
    assert_eq!(fs_err::read_to_string(root.join("daemon-token"))?, "token");
    assert_eq!(
        Store::open(&old)?.threads()?.len(),
        1,
        "the old store stays readable for a rolled-back app"
    );
    assert_eq!(
        fs_err::read(old.join("webview-id"))?,
        b"webview",
        "the window's files stay"
    );
    let draft: serde_json::Value = serde_json::from_str(&fs_err::read_to_string(
        old.join("compose/drafts/draft.json"),
    )?)?;
    let cached = draft["attachments"][0]["path"].as_str().unwrap_or_default();
    assert_eq!(
        fs_err::read(cached)?,
        b"png",
        "a draft the window cached still finds its attachment"
    );
    assert!(!root.join("compose").exists());
    assert_eq!(
        fs_err::read_to_string(old.join(snapshot::LEGACY_MOVED_MARKER))?
            .lines()
            .next(),
        Some(root.to_string_lossy().as_ref())
    );
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Untouched,
        "a second run is a no-op"
    );
    assert_eq!(Store::open(&root)?.threads()?.len(), 1);
    Ok(())
}

#[test]
fn two_stores_with_conversations_are_left_alone_with_a_notice() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let mut current = Store::open(&root)?;
    create(&mut current, "Since the daemon")?;
    drop(current);
    let snapshot::LegacyStore::Notice(notice) = snapshot::adopt_legacy_store(&root, &old)?.0 else {
        panic!("two populated stores must not be merged or replaced");
    };
    assert!(
        notice.contains(&old.to_string_lossy().into_owned()),
        "{notice}"
    );
    assert!(
        notice.contains(&root.to_string_lossy().into_owned()),
        "{notice}"
    );
    assert!(
        notice.contains("the 1 in") && notice.contains("The 1 in"),
        "the notice gives both counts: {notice}"
    );
    assert!(old.join("threads.sqlite").exists());
    assert!(!old.join(snapshot::LEGACY_MOVED_MARKER).exists());
    let store = Store::open(&root)?;
    assert_eq!(store.threads()?.len(), 1);
    assert_eq!(store.threads()?[0].title, "Since the daemon");
    Ok(())
}

#[test]
fn no_legacy_store_leaves_the_daemon_directory_untouched() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("share/river-pilot");
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &temp.path().join("missing"))?.0,
        snapshot::LegacyStore::Untouched
    );
    assert!(!root.exists());
    Ok(())
}

#[test]
fn a_stale_write_ahead_log_beside_an_empty_store_is_set_aside_with_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    rusqlite::Connection::open(old.join("threads.sqlite"))?
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    for name in ["threads.sqlite-wal", "threads.sqlite-shm"] {
        let _ = fs_err::remove_file(old.join(name));
    }
    Store::open(&root)?;
    fs_err::write(root.join("threads.sqlite-wal"), b"stale pages")?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    if root.join("threads.sqlite-wal").exists() {
        assert_ne!(
            fs_err::read(root.join("threads.sqlite-wal"))?,
            b"stale pages"
        );
    }
    let aside: Vec<_> = fs_err::read_dir(&root)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("before-mac-move-")
        })
        .collect();
    assert_eq!(aside.len(), 1);
    assert_eq!(
        fs_err::read(aside[0].path().join("threads.sqlite-wal"))?,
        b"stale pages"
    );
    assert!(aside[0].path().join("threads.sqlite").exists());
    assert_eq!(Store::open(&root)?.threads()?.len(), 1);
    Ok(())
}

#[test]
fn writes_to_the_old_store_after_its_copy_bring_the_two_store_notice() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Untouched
    );
    let mut rolled_back = Store::open(&old)?;
    create(&mut rolled_back, "Written after a rollback")?;
    drop(rolled_back);
    let snapshot::LegacyStore::Notice(notice) = snapshot::adopt_legacy_store(&root, &old)?.0 else {
        panic!("conversations an older app wrote after the copy must not be skipped silently");
    };
    assert!(notice.contains("The 2 in"), "{notice}");
    assert_eq!(Store::open(&root)?.threads()?.len(), 1);
    Ok(())
}

#[test]
fn a_retried_send_naming_an_old_attachment_path_is_the_same_message() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    let id = legacy_store(&old)?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    let mut store = Store::open(&root)?;
    let request = uuid::Uuid::new_v4().to_string();
    let attachment = || crate::model::Attachment {
        path: old
            .join("attachments/picture.png")
            .to_string_lossy()
            .into_owned(),
        name: "picture.png".into(),
        media_type: "image/png".into(),
    };
    let (first, _) = store.enqueue_request(
        &id,
        "Again".into(),
        Vec::new(),
        vec![attachment()],
        crate::delegation::Caller::User,
        Some(request.clone()),
    )?;
    assert_eq!(
        std::path::Path::new(&first.attachments[0].path),
        root.join("attachments/picture.png")
    );
    let (again, _) = store.enqueue_request(
        &id,
        "Again".into(),
        Vec::new(),
        vec![attachment()],
        crate::delegation::Caller::User,
        Some(request.clone()),
    )?;
    assert_eq!(
        again.id, first.id,
        "a retried send is answered with what was recorded"
    );
    Ok(())
}

#[test]
fn a_copy_stopped_before_its_database_was_in_place_is_redone() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    let id = legacy_store(&old)?;
    fs_err::create_dir_all(root.join(".mac-copy/attachments"))?;
    fs_err::write(root.join(".mac-copy/attachments/partial.png"), b"part")?;
    fs_err::create_dir_all(root.join("attachments"))?;
    fs_err::write(root.join("attachments/picture.png"), b"stale")?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    assert!(!root.join(".mac-copy").exists());
    let store = Store::open(&root)?;
    let queued = store.queued(Some(&id))?;
    let attachment = std::path::Path::new(&queued[0].attachments[0].path).to_owned();
    assert_eq!(attachment, root.join("attachments/picture.png"));
    assert_eq!(fs_err::read(&attachment)?, b"png");
    assert!(!root.join("attachments/partial.png").exists());
    Ok(())
}

#[test]
fn a_copy_of_an_unchanged_old_store_resumes_from_its_staging() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    // Many captures, so a stopped copy has something to keep.
    fs_err::create_dir_all(old.join("captures/t"))?;
    for index in 0..20 {
        fs_err::write(old.join(format!("captures/t/{index}.txt")), vec![b'x'; 100])?;
    }
    // A previous daemon copied some of them, then was replaced. It had
    // written what it was copying first.
    let staging = root.join(".mac-copy");
    fs_err::create_dir_all(staging.join("captures/t"))?;
    fs_err::write(staging.join(".copy-of"), fingerprint_of(&old)?)?;
    for index in 0..10 {
        fs_err::write(
            staging.join(format!("captures/t/{index}.txt")),
            vec![b'x'; 100],
        )?;
    }
    // One it was in the middle of: wrong size, must be rewritten.
    fs_err::write(staging.join("captures/t/10.txt"), b"xx")?;
    // Marks on the staged files tell a kept file from a recopied one.
    let kept = staging.join("captures/t/3.txt");
    let kept_before = fs_err::metadata(&kept)?.modified()?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    assert!(!staging.exists());
    for index in 0..20 {
        assert_eq!(
            fs_err::read(root.join(format!("captures/t/{index}.txt")))?,
            vec![b'x'; 100],
            "{index}"
        );
    }
    assert_eq!(
        fs_err::metadata(root.join("captures/t/3.txt"))?.modified()?,
        kept_before,
        "a complete staged file was kept, not copied again"
    );
    assert!(!root.join(".copy-of").exists());
    assert!(Store::open(&root).is_ok());
    Ok(())
}

/// The fingerprint `adopt_legacy_store` records for a staging of `old`.
fn fingerprint_of(old: &std::path::Path) -> Result<String> {
    let mut names: Vec<String> = fs_err::read_dir(old)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    names.retain(|name| {
        matches!(
            name.as_str(),
            "threads.sqlite"
                | "threads.sqlite-wal"
                | "threads.sqlite-shm"
                | "archive"
                | "attachments"
                | "captures"
                | "daily"
                | "exports"
                | "remote-control-host-id"
                | "chatgpt-session.json"
        ) || (name.starts_with("worktree-") && name.ends_with(".json"))
    });
    names.sort();
    let identity = snapshot::legacy_identity(old)?;
    snapshot::legacy_fingerprint(old, &names, &identity)
}

#[test]
fn a_staging_is_thrown_away_when_the_old_store_changed_since() -> Result<()> {
    // A same-size rewrite, a removed file, or a sign-out on the old side
    // all change the fingerprint, so stale staged bytes never win.
    for change in ["rewrite", "remove", "sign-out"] {
        let temp = tempfile::tempdir()?;
        let old = temp.path().join("Application Support/ai.river.pilot");
        let root = temp.path().join("share/river-pilot");
        legacy_store(&old)?;
        fs_err::write(old.join("chatgpt-session.json"), b"{\"a\":1}")?;
        let staging = root.join(".mac-copy");
        fs_err::create_dir_all(staging.join("archive"))?;
        fs_err::write(staging.join(".copy-of"), fingerprint_of(&old)?)?;
        fs_err::write(staging.join("archive/kept.json"), b"{}")?;
        fs_err::write(staging.join("chatgpt-session.json"), b"{\"a\":1}")?;
        std::thread::sleep(std::time::Duration::from_millis(20));
        match change {
            "rewrite" => fs_err::write(old.join("archive/kept.json"), b"[]")?,
            "remove" => fs_err::remove_file(old.join("archive/kept.json"))?,
            "sign-out" => fs_err::remove_file(old.join("chatgpt-session.json"))?,
            _ => unreachable!(),
        }
        assert_eq!(
            snapshot::adopt_legacy_store(&root, &old)?.0,
            snapshot::LegacyStore::Moved,
            "{change}"
        );
        match change {
            "rewrite" => assert_eq!(fs_err::read(root.join("archive/kept.json"))?, b"[]"),
            "remove" => assert!(!root.join("archive/kept.json").exists(), "{change}"),
            "sign-out" => assert!(!root.join("chatgpt-session.json").exists(), "{change}"),
            _ => unreachable!(),
        }
    }
    Ok(())
}

#[test]
fn a_resumed_copy_keeps_a_staged_symlink() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    std::os::unix::fs::symlink("kept.json", old.join("archive/link.json"))?;
    std::os::unix::fs::symlink("gone.json", old.join("archive/dangling.json"))?;
    let staging = root.join(".mac-copy");
    fs_err::create_dir_all(staging.join("archive"))?;
    fs_err::write(staging.join(".copy-of"), fingerprint_of(&old)?)?;
    std::os::unix::fs::symlink("kept.json", staging.join("archive/link.json"))?;
    std::os::unix::fs::symlink("gone.json", staging.join("archive/dangling.json"))?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    assert_eq!(
        fs_err::read_link(root.join("archive/link.json"))?,
        std::path::PathBuf::from("kept.json")
    );
    assert_eq!(
        fs_err::read_link(root.join("archive/dangling.json"))?,
        std::path::PathBuf::from("gone.json")
    );
    Ok(())
}

#[test]
fn a_staging_of_a_different_old_store_is_thrown_away() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let staging = root.join(".mac-copy");
    fs_err::create_dir_all(staging.join("captures"))?;
    fs_err::write(staging.join(".copy-of"), "threads:999 items:999")?;
    fs_err::write(staging.join("captures/stale.txt"), b"stale")?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    assert!(!root.join("captures/stale.txt").exists());
    Ok(())
}

#[test]
fn an_old_store_moved_to_another_host_is_not_copied() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    crate::migrate::mark_moved(
        &old,
        &crate::migrate::MovedTo {
            host: "studio".into(),
            at: "2026-11-01T00:00:00Z".into(),
            snapshot: "snapshot".into(),
            id: "move".into(),
        },
    )?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Untouched
    );
    assert!(!root.join("threads.sqlite").exists());
    Ok(())
}

#[test]
fn a_copy_stopped_after_its_database_was_in_place_is_still_recorded() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    let marker = fs_err::read_to_string(old.join(snapshot::LEGACY_MOVED_MARKER))?;
    fs_err::remove_file(old.join(snapshot::LEGACY_MOVED_MARKER))?;
    fs_err::write(root.join("mac-copied-from"), &marker)?;
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Untouched,
        "the stopped copy is finished, not reported as two stores"
    );
    assert_eq!(
        fs_err::read_to_string(old.join(snapshot::LEGACY_MOVED_MARKER))?,
        marker
    );
    assert!(!root.join("mac-copied-from").exists());
    assert_eq!(
        snapshot::current_attachment_path(&old.join("attachments/picture.png").to_string_lossy()),
        root.join("attachments/picture.png").to_string_lossy()
    );
    Ok(())
}

#[test]
fn a_half_copied_fork_is_left_out_of_the_snapshot_itself() -> Result<()> {
    let source = tempfile::tempdir()?;
    let root = source.path().join("data");
    let config = source.path().join("config.toml");
    fs_err::write(&config, "")?;
    let mut store = Store::open(&root)?;
    let kept = create(&mut store, "Kept")?;
    let partial = create(&mut store, "Half-copied fork")?;
    store.conn.execute(
        "UPDATE threads SET body = json_set(body,
            '$.forkedFrom', json_object('threadId', ?2, 'eventSeq', 0),
            '$.setup', json_object('state', 'preparing', 'detail', 'Copying history'))
         WHERE id = ?1",
        [&partial, &kept],
    )?;
    let out = source.path().join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        &store.host,
        "0.0.0-test",
        "/home/a",
        Vec::new(),
        "",
        &out,
        &mut |_| {},
    )?;
    let unpacked = tempfile::tempdir()?;
    tar::Archive::new(zstd::decode_all(fs_err::File::open(&out)?)?.as_slice())
        .unpack(unpacked.path())?;
    let copy = rusqlite::Connection::open(unpacked.path().join("threads.sqlite"))?;
    let ids: Vec<String> = copy
        .prepare("SELECT id FROM threads")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(ids.contains(&kept));
    assert!(
        !ids.contains(&partial),
        "a restore of any version never sees the half-copied fork"
    );
    Ok(())
}

#[test]
fn the_old_store_lock_says_what_the_copy_is_doing() -> Result<()> {
    // A River Pilot from before the daemon that finds the old store locked shows
    // the lock's text, so the copy writes what it is doing there.
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    legacy_store(&old)?;
    let lock = crate::store::Exclusive::acquire(&old, "river-pilot-daemon")?;
    assert_eq!(
        fs_err::read_to_string(old.join("store.lock"))?.trim(),
        format!("river-pilot-daemon (pid {})", std::process::id())
    );
    lock.describe(
        "river-pilot-daemon",
        "copying these conversations into /x: 5 of 9 files",
    )?;
    assert_eq!(
        fs_err::read_to_string(old.join("store.lock"))?.trim(),
        format!(
            "river-pilot-daemon (pid {}), copying these conversations into /x: 5 of 9 files",
            std::process::id()
        )
    );
    // A shorter description trims the longer one, and the holder prefix
    // is never rewritten, so a reader racing a description sees it.
    lock.describe("river-pilot-daemon", "saving")?;
    assert_eq!(
        fs_err::read_to_string(old.join("store.lock"))?.trim(),
        format!("river-pilot-daemon (pid {}), saving", std::process::id())
    );
    assert_eq!(
        snapshot::lock_holder_pid(&fs_err::read_to_string(old.join("store.lock"))?),
        Some(u64::from(std::process::id()))
    );
    // Another River Pilot reads it back in its refusal.
    let refused = match crate::store::Exclusive::acquire(&old, "River Pilot") {
        Ok(_) => panic!("the store is locked"),
        Err(error) => error.to_string(),
    };
    assert!(refused.contains("saving"), "{refused}");
    drop(lock);
    Ok(())
}

#[test]
fn a_fingerprint_frames_its_fields_so_a_renamed_link_changes_it() -> Result<()> {
    // "archive/a" -> "blc" and "archive/alb" -> "c" concatenate to the same
    // bytes without framing.
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    legacy_store(&old)?;
    std::os::unix::fs::symlink("blc", old.join("archive/a"))?;
    let first = fingerprint_of(&old)?;
    fs_err::remove_file(old.join("archive/a"))?;
    std::os::unix::fs::symlink("c", old.join("archive/alb"))?;
    assert_ne!(first, fingerprint_of(&old)?);
    Ok(())
}

#[test]
fn a_resumed_copy_replaces_a_partial_file_and_removes_its_leftovers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    fs_err::write(old.join("archive/big.json"), vec![b'x'; 300])?;
    // Source files that merely look like temporaries are data.
    fs_err::write(old.join("archive/.keep.partial"), b"mine")?;
    fs_err::write(old.join("archive/keep"), b"also mine")?;
    let staging = root.join(".mac-copy");
    fs_err::create_dir_all(staging.join("archive"))?;
    fs_err::write(staging.join(".copy-of"), fingerprint_of(&old)?)?;
    // A previous copy finished `keep`, and stopped between copying and
    // syncing `big.json`: its temporary sits in the staging's own
    // temporary directory, never beside the copied files.
    fs_err::write(staging.join("archive/keep"), b"also mine")?;
    let kept_before = fs_err::metadata(staging.join("archive/keep"))?.modified()?;
    fs_err::create_dir_all(staging.join(".partial"))?;
    fs_err::write(staging.join(".partial/1-7"), vec![b'x'; 300])?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(
        snapshot::adopt_legacy_store(&root, &old)?.0,
        snapshot::LegacyStore::Moved
    );
    assert_eq!(
        fs_err::read(root.join("archive/big.json"))?,
        vec![b'x'; 300]
    );
    assert_eq!(fs_err::read(root.join("archive/.keep.partial"))?, b"mine");
    assert_eq!(fs_err::read(root.join("archive/keep"))?, b"also mine");
    assert_eq!(
        fs_err::metadata(root.join("archive/keep"))?.modified()?,
        kept_before,
        "the resume path was taken: the finished file was kept"
    );
    assert!(!root.join(".partial").exists());
    Ok(())
}

#[test]
fn an_adopted_old_store_is_fenced_and_refuses_builds_from_before_the_daemon() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Moved);
    // The daemon holds the original's lock while it serves the copy: a
    // build from before the daemon cannot take it, whatever it checked first.
    let fence = fence.expect("the adoption hands back the lock on the old store");
    assert!(crate::store::Exclusive::acquire(&old, "River Pilot").is_err());
    drop(fence);
    // A later daemon start recognises its own adoption, does not copy
    // again, and takes the fence again.
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    assert!(fence.is_some());
    assert!(root.join("threads.sqlite").exists());
    Ok(())
}

#[test]
fn finishing_an_interrupted_copy_fences_the_original_first() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let identity = snapshot::legacy_identity(&old)?;
    // A copy that stopped after the database was in place but before the markers.
    fs_err::create_dir_all(&root)?;
    fs_err::copy(old.join("threads.sqlite"), root.join("threads.sqlite"))?;
    crate::records::atomic_write(
        &root.join("mac-copied-from"),
        &format!("{}\n{}\n", root.display(), identity),
    )?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    assert!(fence.is_some());
    assert!(old.join(snapshot::LEGACY_MOVED_MARKER).exists());
    assert!(!root.join("mac-copied-from").exists());
    Ok(())
}

#[test]
fn an_adopted_copy_does_not_start_beside_a_live_owner_of_the_original() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Moved);
    drop(fence);
    // An older River Pilot got to the original first (it was reopened by the
    // system, say). The daemon must not serve the copy beside it.
    let older = crate::store::Exclusive::acquire(&old, "River Pilot")?;
    let error = snapshot::adopt_legacy_store(&root, &old)
        .err()
        .expect("startup fails rather than running the copy beside the original");
    assert!(format!("{error:#}").contains("open elsewhere"), "{error:#}");
    drop(older);
    assert!(snapshot::adopt_legacy_store(&root, &old)?.1.is_some());
    Ok(())
}

#[test]
fn an_original_that_changed_after_the_copy_stays_fenced() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Moved);
    drop(fence);
    // The original gains a conversation after the copy (an older River Pilot ran
    // on it while no daemon held the fence).
    create(&mut Store::open(&old)?, "Added after the copy")?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    let snapshot::LegacyStore::Notice(notice) = outcome else {
        panic!("expected the two-places notice, got {outcome:?}");
    };
    assert!(notice.contains("two places"), "{notice}");
    assert!(
        fence.is_some(),
        "the copy is served, so the original stays fenced"
    );
    assert!(crate::store::Exclusive::acquire(&old, "River Pilot").is_err());
    Ok(())
}

#[test]
fn finishing_an_interrupted_copy_refuses_while_the_original_is_open_elsewhere() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let identity = snapshot::legacy_identity(&old)?;
    fs_err::create_dir_all(&root)?;
    fs_err::copy(old.join("threads.sqlite"), root.join("threads.sqlite"))?;
    let record = format!("{}\n{}\n", root.display(), identity);
    crate::records::atomic_write(&root.join("mac-copied-from"), &record)?;
    let older = crate::store::Exclusive::acquire(&old, "River Pilot")?;
    assert!(snapshot::adopt_legacy_store(&root, &old).is_err());
    // Nothing was recorded while the original was owned elsewhere.
    assert!(root.join("mac-copied-from").exists());
    assert!(!old.join(snapshot::LEGACY_MOVED_MARKER).exists());
    drop(older);
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    assert!(fence.is_some());
    Ok(())
}

#[test]
fn refencing_a_finished_copy_clears_a_stale_progress_record() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    legacy_store(&old)?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Moved);
    drop(fence);
    // A copy from before progress records carried a pid crashed after its
    // database was in place, leaving its record behind.
    fs_err::write(
        old.join(snapshot::LEGACY_MIGRATION),
        r#"{"doing":"copying","copied":1,"total":2}"#,
    )?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    assert!(fence.is_some());
    assert!(!old.join(snapshot::LEGACY_MIGRATION).exists());
    // With the lock held and no record, nothing reads a copy in progress.
    assert!(snapshot::legacy_migration(&old).is_none());
    Ok(())
}

/// An adopted old store with every kind of entry: the copied trees, the
/// database, and the window's own files. Returns the old directory, the
/// daemon's, a directory to set trees aside in, and the daemon's fence on
/// the old one.
fn adopted_store(
    temp: &std::path::Path,
) -> Result<(
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    crate::store::Exclusive,
)> {
    let old = temp.join("Application Support/ai.river.pilot");
    let root = temp.join("share/river-pilot");
    legacy_store(&old)?;
    fs_err::create_dir_all(old.join("captures/thread"))?;
    fs_err::write(old.join("captures/thread/output.txt"), b"captured")?;
    fs_err::write(old.join("captures/thread/second.txt"), b"second")?;
    fs_err::create_dir_all(old.join("daily"))?;
    fs_err::write(old.join("daily/notes.md"), b"notes")?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Moved);
    let fence = fence.expect("the daemon fences the store it copied");
    Ok((old, root, temp.join("Application Support/retired"), fence))
}

const TREES: [&str; 4] = ["archive", "attachments", "captures", "daily"];

/// Dates `path` `seconds` from now, whatever the file system's clock
/// resolution.
fn dated_later(path: &std::path::Path, seconds: u64) -> Result<()> {
    std::fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(seconds))?;
    Ok(())
}

fn is_tree(at: &std::path::Path) -> bool {
    at.is_dir() && !at.is_symlink()
}

#[test]
fn trees_the_copy_holds_are_set_aside_and_nothing_else_moves() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?;
    assert_eq!(retired.aside, aside);
    assert_eq!(retired.retired, TREES);
    assert_eq!(retired.verified, TREES);
    assert!(retired.kept.is_empty(), "{:?}", retired.kept);
    assert_eq!(
        fs_err::read_to_string(old.join(snapshot::LEGACY_RETIRED))?,
        format!(
            "{}\nretired archive\nretired attachments\nretired captures\nretired daily\n",
            aside.display()
        )
    );
    // The trees are whole in the directory set aside, and only the trees.
    for name in [
        "archive/kept.json",
        "attachments/picture.png",
        "captures/thread/output.txt",
        "daily/notes.md",
    ] {
        assert!(aside.join(name).is_file(), "{name} was set aside");
    }
    let mut aside_entries: Vec<_> = fs_err::read_dir(&aside)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_>>()?;
    aside_entries.sort();
    assert_eq!(aside_entries, TREES);
    // The database, the window's own files, and the copy's marker never moved.
    assert!(old.join("threads.sqlite").is_file());
    assert_eq!(Store::open(&old)?.threads()?.len(), 1);
    assert!(old.join("compose/drafts/draft.json").is_file());
    assert_eq!(fs_err::read(old.join("webview-id"))?, b"webview");
    assert!(old.join(snapshot::LEGACY_MOVED_MARKER).is_file());
    // A path into an old tree, kept by a document or a report the copy
    // never rewrote, opens the same bytes: the daemon's copy.
    assert_eq!(
        fs_err::read(old.join("captures/thread/output.txt"))?,
        b"captured"
    );
    assert_eq!(fs_err::read(old.join("archive/kept.json"))?, b"{}");
    assert_eq!(
        fs_err::canonicalize(old.join("attachments/picture.png"))?,
        fs_err::canonicalize(root.join("attachments/picture.png"))?
    );
    // The fence was held throughout and still is, and a restarted daemon
    // takes it again.
    assert!(crate::store::Exclusive::acquire(&old, "River Pilot").is_err());
    drop(fence);
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    let fence = fence.expect("fenced");
    // What is saved under an old path afterwards lands in the daemon's
    // copy, and what the daemon writes is found under the old path.
    fs_err::write(old.join("captures/thread/output.txt"), b"saved later")?;
    assert_eq!(
        fs_err::read(root.join("captures/thread/output.txt"))?,
        b"saved later"
    );
    fs_err::write(root.join("captures/thread/later.txt"), b"later")?;
    assert_eq!(
        fs_err::read(old.join("captures/thread/later.txt"))?,
        b"later"
    );
    // Asked again, it moves nothing. The tree written since is still set
    // aside, its old path still opens the save, and it is no longer among
    // the trees the copy holds byte for byte.
    let again =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?;
    assert_eq!(again.retired, TREES);
    assert_eq!(again.verified, ["archive", "attachments", "daily"]);
    assert!(again.kept.is_empty());
    assert_eq!(
        fs_err::read(old.join("captures/thread/output.txt"))?,
        b"saved later"
    );
    assert_eq!(
        fs_err::read(aside.join("captures/thread/output.txt"))?,
        b"captured"
    );
    Ok(())
}

#[test]
fn a_tree_the_copy_does_not_hold_keeps_its_old_path_and_its_bytes() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    // The copy was cut short later, and is the newer file.
    fs_err::write(root.join("captures/thread/output.txt"), b"")?;
    dated_later(&root.join("captures/thread/output.txt"), 5)?;
    // Other bytes of the same length, dated as the original is.
    let picture = root.join("attachments/picture.png");
    fs_err::write(&picture, b"gnp")?;
    std::fs::File::options()
        .write(true)
        .open(&picture)?
        .set_modified(fs_err::metadata(old.join("attachments/picture.png"))?.modified()?)?;
    // The daemon removed its copy.
    fs_err::remove_file(root.join("daily/notes.md"))?;
    // A document saved under its old path after the copy was made.
    fs_err::write(old.join("archive/kept.json"), b"{\"saved\":true}")?;
    let originals = |old: &std::path::Path| -> Result<()> {
        for name in TREES {
            assert!(is_tree(&old.join(name)), "{name} is where it was");
        }
        assert_eq!(
            fs_err::read(old.join("captures/thread/output.txt"))?,
            b"captured"
        );
        assert_eq!(fs_err::read(old.join("attachments/picture.png"))?, b"png");
        assert_eq!(fs_err::read(old.join("daily/notes.md"))?, b"notes");
        assert_eq!(
            fs_err::read(old.join("archive/kept.json"))?,
            b"{\"saved\":true}"
        );
        Ok(())
    };
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?;
    assert!(retired.retired.is_empty() && retired.verified.is_empty());
    assert_eq!(retired.kept.keys().collect::<Vec<_>>(), TREES);
    assert!(
        retired
            .kept
            .values()
            .all(|why| why.contains("does not hold every byte")),
        "{:?}",
        retired.kept
    );
    // Nothing went anywhere: every old path opens what it opened before.
    originals(&old)?;
    assert!(!aside.exists());
    assert!(!old.join(snapshot::LEGACY_RETIRED).exists());
    // The same after a restart, and there is nothing to put back.
    drop(fence);
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    let fence = fence.expect("fenced");
    assert!(
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?
            .retired
            .is_empty()
    );
    originals(&old)?;
    Ok(())
}

#[test]
fn only_the_trees_the_copy_holds_go_and_the_rest_stay_usable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    // The daemon rewrote a thread's archive since, as it does whenever the
    // thread changes.
    fs_err::write(root.join("archive/kept.json"), b"{\"rewritten\":true}")?;
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?;
    assert_eq!(retired.retired, ["attachments", "captures", "daily"]);
    assert_eq!(retired.verified, retired.retired);
    assert_eq!(retired.kept.keys().collect::<Vec<_>>(), ["archive"]);
    assert!(is_tree(&old.join("archive")));
    assert_eq!(fs_err::read(old.join("archive/kept.json"))?, b"{}");
    assert!(!aside.join("archive").exists());
    assert!(old.join("captures").is_symlink());
    Ok(())
}

#[test]
fn a_tree_that_changes_during_the_comparison_is_not_set_aside() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    let cwd = temp.path().to_string_lossy().into_owned();
    let (at, to, copy) = (
        old.join("captures"),
        aside.join("captures"),
        root.join("captures"),
    );
    fs_err::create_dir_all(&aside)?;
    let document = at.join("thread/output.txt");
    // A document saved under its old path after the trees were compared.
    let before = snapshot::tree_state(&at, &copy)?;
    let opened = files.read(&document.to_string_lossy(), &cwd)?;
    let saved = files.write(
        &document.to_string_lossy(),
        &cwd,
        "saved during the comparison".into(),
        &opened.hash,
    )?;
    assert!(matches!(saved, crate::files::Save::Saved { .. }));
    assert!(!snapshot::set_aside_unchanged(
        &files, &at, &to, &copy, &before
    )?);
    assert!(is_tree(&at));
    assert!(
        fs_err::symlink_metadata(&to).is_err(),
        "nothing stays aside"
    );
    assert_eq!(
        fs_err::read_to_string(&document)?,
        "saved during the comparison"
    );
    assert_eq!(
        fs_err::read(root.join("captures/thread/output.txt"))?,
        b"captured",
        "the save never went to the copy"
    );
    // The daemon rewrote its copy of a file after the trees were compared.
    let before = snapshot::tree_state(&at, &copy)?;
    fs_err::write(copy.join("thread/second.txt"), b"rewritten by the daemon")?;
    dated_later(&copy.join("thread/second.txt"), 5)?;
    assert!(!snapshot::set_aside_unchanged(
        &files, &at, &to, &copy, &before
    )?);
    assert!(is_tree(&at));
    assert_eq!(fs_err::read(at.join("thread/second.txt"))?, b"second");
    // Nothing changed: the tree goes, and its old path opens the copy.
    let before = snapshot::tree_state(&at, &copy)?;
    assert!(snapshot::set_aside_unchanged(
        &files, &at, &to, &copy, &before
    )?);
    assert!(at.is_symlink() && is_tree(&to));
    assert_eq!(
        snapshot::tree_state(&to, &copy)?,
        before,
        "set aside, it is still the tree that was compared"
    );
    // The daemon purges a deleted thread's captures from its copy just as
    // the tree goes: that shows, so the tree is not vouched for.
    fs_err::remove_file(copy.join("thread/second.txt"))?;
    assert_ne!(snapshot::tree_state(&to, &copy)?, before);
    // The whole retirement, asked for now, does not vouch for it: the copy
    // does not hold either file as the original has it.
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?;
    assert!(!retired.retired.iter().any(|tree| tree == "captures"));
    assert!(
        retired.unsettled["captures"].contains("killed"),
        "{:?}",
        retired.unsettled
    );
    Ok(())
}

#[test]
fn a_save_never_lands_between_a_trees_check_and_its_trade() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    let cwd = temp.path().to_string_lossy().into_owned();
    let (at, to, copy) = (
        old.join("captures"),
        aside.join("captures"),
        root.join("captures"),
    );
    // The document is checked first and enough files after it that the
    // rest of the check takes a while: a save that did not wait would land
    // in the tree after its file was checked and before the trade.
    for tree in [&at, &copy] {
        fs_err::write(tree.join("thread/a-document.txt"), b"opened")?;
        for file in 0..3000 {
            fs_err::write(tree.join(format!("thread/filler-{file}.txt")), b"filler")?;
        }
    }
    fs_err::create_dir_all(&aside)?;
    let document = at
        .join("thread/a-document.txt")
        .to_string_lossy()
        .into_owned();
    // The tree by itself: what it holds, whatever its copy does.
    let alone = |tree: &std::path::Path| snapshot::tree_state(tree, &temp.path().join("nowhere"));
    let (go, going) = std::sync::mpsc::channel::<u32>();
    let (done, saved) = std::sync::mpsc::channel::<bool>();
    let trades = std::thread::scope(|scope| -> Result<u32> {
        // Saves the document once under its old path, through the daemon's
        // own writer, each time it is told to.
        scope.spawn(|| {
            for round in going {
                // Where the path leads can change between the read and the
                // save; the save then reports the file it found, and is
                // made again on that.
                let saved = (0..5).any(|_| {
                    let outcome = files.read(&document, &cwd).and_then(|opened| {
                        files.write(&document, &cwd, format!("save {round}"), &opened.hash)
                    });
                    matches!(outcome, Ok(crate::files::Save::Saved { .. }))
                });
                if done.send(saved).is_err() {
                    break;
                }
            }
        });
        let mut trades = 0;
        for round in 0..60 {
            let held = alone(&at)?;
            let before = snapshot::tree_state(&at, &copy)?;
            go.send(round)?;
            let stayed = snapshot::set_aside_unchanged(&files, &at, &to, &copy, &before)?;
            anyhow::ensure!(saved.recv()?, "a save under the old path failed");
            if !stayed {
                // The save came first, and the check saw it.
                continue;
            }
            trades += 1;
            assert_eq!(
                alone(&to)?,
                held,
                "the tree set aside is the tree that was checked"
            );
            assert_eq!(
                fs_err::read_to_string(&document)?,
                format!("save {round}"),
                "the save went where the old path leads now"
            );
            if trades == 5 {
                break;
            }
            // Back where it was, for another round.
            fs_err::remove_file(&at)?;
            fs_err::rename(&to, &at)?;
        }
        drop(go);
        Ok(trades)
    })?;
    assert!(trades > 0, "no round reached a trade");
    drop(fence);
    Ok(())
}

#[test]
fn a_killed_retirement_is_finished_by_the_next_run_or_reported() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    fs_err::create_dir_all(&aside)?;
    crate::records::atomic_write(
        &old.join(snapshot::LEGACY_RETIRED),
        &format!("{}\n", aside.display()),
    )?;
    // Killed with one tree's link staged and not yet traded in,
    std::os::unix::fs::symlink(root.join("archive"), aside.join("archive"))?;
    // one traded and not yet confirmed, which the copy holds,
    fs_err::rename(old.join("attachments"), aside.join("attachments"))?;
    std::os::unix::fs::symlink(root.join("attachments"), old.join("attachments"))?;
    // and one traded and not yet confirmed, which the copy does not hold:
    // a file in it was written just before the trade.
    fs_err::write(
        old.join("captures/thread/output.txt"),
        b"saved before the trade",
    )?;
    fs_err::rename(old.join("captures"), aside.join("captures"))?;
    std::os::unix::fs::symlink(root.join("captures"), old.join("captures"))?;
    // The daemon restarts in between.
    drop(fence);
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    let fence = fence.expect("fenced");
    // Another directory is offered; the record's is the one used.
    let another = temp.path().join("Application Support/another");
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &another, &files, &root.join("archive"))?;
    assert_eq!(retired.aside, aside);
    assert!(!another.exists());
    assert_eq!(retired.retired, ["archive", "attachments", "daily"]);
    assert_eq!(retired.verified, retired.retired);
    assert!(is_tree(&aside.join("archive")) && old.join("archive").is_symlink());
    // The save is not vouched for, and is not lost: it is named, with the
    // tree that holds it left as it is, set aside.
    assert!(retired.kept.is_empty(), "{:?}", retired.kept);
    assert!(
        retired.unsettled["captures"].contains("killed"),
        "{:?}",
        retired.unsettled
    );
    assert_eq!(
        fs_err::read(aside.join("captures/thread/output.txt"))?,
        b"saved before the trade"
    );
    assert_eq!(
        fs_err::read_to_string(old.join(snapshot::LEGACY_RETIRED))?,
        format!(
            "{}\nretired archive\nretired attachments\nretired daily\n",
            aside.display()
        )
    );
    // Reconciled by hand, the next run confirms it.
    fs_err::write(
        old.join("captures/thread/output.txt"),
        b"saved before the trade",
    )?;
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &another, &files, &root.join("archive"))?;
    assert_eq!(retired.verified, TREES);
    Ok(())
}

#[test]
fn a_later_run_reports_each_tree_as_it_is_now() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    let retire =
        || snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"));
    retire()?;
    // Since then a document is saved under its old path, one tree goes to
    // the Trash, something makes a tree of its own at an old path, and one
    // tree is put back by hand.
    fs_err::write(old.join("captures/thread/output.txt"), b"saved since")?;
    let trash = temp.path().join("Trash");
    fs_err::rename(aside.join("attachments"), &trash)?;
    fs_err::remove_file(old.join("daily"))?;
    fs_err::create_dir_all(old.join("daily"))?;
    fs_err::write(old.join("daily/made-since.md"), b"made since")?;
    fs_err::remove_file(old.join("archive"))?;
    fs_err::rename(aside.join("archive"), old.join("archive"))?;
    // The tree put back is set aside again; nothing else moves.
    let retired = retire()?;
    assert_eq!(retired.retired, ["archive", "captures"]);
    assert_eq!(retired.verified, ["archive"]);
    assert!(
        retired.unsettled["daily"].contains("made since"),
        "{:?}",
        retired.unsettled
    );
    // The save is still what its old path opens, and its original is kept.
    assert_eq!(
        fs_err::read(old.join("captures/thread/output.txt"))?,
        b"saved since"
    );
    assert_eq!(
        fs_err::read(aside.join("captures/thread/output.txt"))?,
        b"captured"
    );
    // The link whose tree is in the Trash still opens the copy, nothing
    // stands in for that tree, and the tree made since and the original it
    // stands beside are both whole.
    assert_eq!(fs_err::read(old.join("attachments/picture.png"))?, b"png");
    assert!(!aside.join("attachments").exists());
    assert_eq!(
        fs_err::read(old.join("daily/made-since.md"))?,
        b"made since"
    );
    assert_eq!(fs_err::read(aside.join("daily/notes.md"))?, b"notes");
    // A tree put back by hand that the copy no longer holds stays, and is
    // no longer on record as set aside: a run killed as it trades that
    // tree later is not taken for a trade that was confirmed.
    fs_err::remove_file(old.join("captures"))?;
    fs_err::rename(aside.join("captures"), old.join("captures"))?;
    let retired = retire()?;
    assert!(
        retired.kept["captures"].contains("does not hold every byte"),
        "{:?}",
        retired.kept
    );
    fs_err::rename(old.join("captures"), aside.join("captures"))?;
    std::os::unix::fs::symlink(root.join("captures"), old.join("captures"))?;
    let retired = retire()?;
    assert_eq!(retired.retired, ["archive"]);
    assert!(
        retired.unsettled["captures"].contains("killed"),
        "{:?}",
        retired.unsettled
    );
    assert!(crate::store::Exclusive::acquire(&old, "River Pilot").is_err());
    Ok(())
}

#[test]
fn a_tree_that_cannot_be_traded_stays_whole_where_it_is() -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    // `daily` cannot leave its directory.
    let stuck = old.join("daily");
    fs_err::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500))?;
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"));
    fs_err::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700))?;
    let retired = retired?;
    assert_eq!(retired.retired, ["archive", "attachments", "captures"]);
    assert!(retired.kept.contains_key("daily"), "{:?}", retired.kept);
    assert!(is_tree(&stuck));
    assert_eq!(fs_err::read(stuck.join("notes.md"))?, b"notes");
    assert!(
        fs_err::symlink_metadata(aside.join("daily")).is_err(),
        "no link is left staged"
    );
    // Once it can move, the next run sets it aside too.
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?;
    assert_eq!(retired.verified, TREES);
    Ok(())
}

#[test]
fn retirement_needs_a_recorded_copy_and_a_directory_outside_the_stores() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    let untouched = |old: &std::path::Path| {
        for name in TREES {
            assert!(is_tree(&old.join(name)));
        }
        assert!(!old.join(snapshot::LEGACY_RETIRED).exists());
    };
    // A daemon directory the store was not copied into.
    let elsewhere = temp.path().join("share/elsewhere");
    fs_err::create_dir_all(&elsewhere)?;
    fs_err::copy(
        root.join("threads.sqlite"),
        elsewhere.join("threads.sqlite"),
    )?;
    assert!(
        snapshot::retire_legacy_store(&elsewhere, &fence, &aside, &files, &root.join("archive"))
            .is_err()
    );
    untouched(&old);
    // A directory to set trees aside in that is inside a data directory.
    for inside in [old.join("retired"), root.join("retired")] {
        assert!(
            snapshot::retire_legacy_store(&root, &fence, &inside, &files, &root.join("archive"))
                .is_err()
        );
        assert!(!inside.exists());
    }
    untouched(&old);
    assert!(!aside.exists());
    Ok(())
}

#[test]
fn retirements_asked_for_at_once_set_each_tree_aside_once() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (old, root, aside, fence) = adopted_store(temp.path())?;
    let files = crate::files::Files::default();
    let asides: Vec<_> = std::iter::once(aside)
        .chain((1..4).map(|run| {
            temp.path()
                .join(format!("Application Support/retired-{run}"))
        }))
        .collect();
    let answers = std::thread::scope(|scope| {
        let runs: Vec<_> = asides
            .iter()
            .map(|aside| {
                scope.spawn(|| {
                    snapshot::retire_legacy_store(
                        &root,
                        &fence,
                        aside,
                        &files,
                        &root.join("archive"),
                    )
                })
            })
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("no run panics"))
            .collect::<Result<Vec<_>>>()
    })?;
    // Every run answers with the one directory the first of them used,
    // and with every tree in it.
    let first = &answers[0].aside;
    for answer in &answers {
        assert_eq!(&answer.aside, first);
        assert_eq!(answer.verified, TREES);
    }
    for aside in &asides {
        assert_eq!(aside.exists(), aside == first, "{}", aside.display());
    }
    for name in TREES {
        assert!(old.join(name).is_symlink());
        assert!(is_tree(&first.join(name)));
    }
    Ok(())
}

#[test]
fn a_tree_with_a_link_in_it_or_that_the_daemon_archives_into_stays_in_place() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    let aside = temp.path().join("Application Support/retired");
    legacy_store(&old)?;
    // A capture that is a link out of its tree, into the archive.
    fs_err::create_dir_all(old.join("captures/thread"))?;
    std::os::unix::fs::symlink(
        "../../archive/kept.json",
        old.join("captures/thread/report"),
    )?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Moved);
    let fence = fence.expect("fenced");
    assert!(root.join("captures/thread/report").is_symlink());
    let files = crate::files::Files::default();
    // From the copy's place that link would lead to the daemon's archive,
    // not to the original's: the tree stays. So does the tree the daemon
    // is set to write thread archives into, however it is named.
    let synced = temp.path().join("synced");
    std::os::unix::fs::symlink(old.join("archive"), &synced)?;
    for archive in [
        old.join("archive"),
        synced.join("threads"),
        synced.join("not/made/yet"),
    ] {
        let retired = snapshot::retire_legacy_store(&root, &fence, &aside, &files, &archive)?;
        assert_eq!(retired.retired, ["attachments"]);
        assert!(
            retired.kept["archive"].contains("archive_directory"),
            "{:?}",
            retired.kept
        );
        assert!(
            retired.kept["captures"].contains("does not hold every byte"),
            "{:?}",
            retired.kept
        );
    }
    assert!(is_tree(&old.join("archive")) && is_tree(&old.join("captures")));
    assert_eq!(fs_err::read(old.join("captures/thread/report"))?, b"{}");
    Ok(())
}

#[test]
fn the_tree_the_daemon_exports_documents_into_stays_in_place() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    let aside = temp.path().join("Application Support/retired");
    legacy_store(&old)?;
    fs_err::create_dir_all(old.join("exports"))?;
    fs_err::write(old.join("exports/plan-r1.md"), b"# Plan")?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Moved);
    let fence = fence.expect("fenced");
    let files = crate::files::Files::default();
    // The daemon is set to archive into the old directory itself, by either
    // name for it: the documents it exports go to that directory's exports.
    let synced = temp.path().join("synced");
    std::os::unix::fs::symlink(&old, &synced)?;
    for archive in [old.clone(), synced] {
        let retired = snapshot::retire_legacy_store(&root, &fence, &aside, &files, &archive)?;
        assert_eq!(retired.retired, ["archive", "attachments"]);
        assert!(
            retired.kept["exports"].contains("archive_directory"),
            "{:?}",
            retired.kept
        );
    }
    assert!(is_tree(&old.join("exports")));
    assert_eq!(fs_err::read(old.join("exports/plan-r1.md"))?, b"# Plan");
    // Archiving into its own directory, the daemon writes nothing there.
    let retired =
        snapshot::retire_legacy_store(&root, &fence, &aside, &files, &root.join("archive"))?;
    assert_eq!(retired.retired, ["archive", "attachments", "exports"]);
    assert_eq!(fs_err::read(old.join("exports/plan-r1.md"))?, b"# Plan");
    Ok(())
}

#[test]
fn a_directory_whose_copied_store_is_gone_is_still_fenced_and_aliased() -> Result<()> {
    // Copied by an earlier daemon process, then the database was removed:
    // nothing in this process has registered the directory yet.
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    {
        let mut store = Store::open(&root)?;
        create(&mut store, "Copied before")?;
    }
    fs_err::create_dir_all(old.join("compose/drafts"))?;
    let picture = old.join("attachments/picture.png");
    assert_eq!(
        snapshot::current_attachment_path(&picture.to_string_lossy()),
        picture.to_string_lossy()
    );
    // A marker for a copy into another directory is not this daemon's.
    crate::records::atomic_write(
        &old.join(snapshot::LEGACY_MOVED_MARKER),
        &format!(
            "{}\nthreads:1 items:0\n",
            temp.path().join("share/other").display()
        ),
    )?;
    assert!(snapshot::adopt_legacy_store(&root, &old)?.1.is_none());
    crate::records::atomic_write(
        &old.join(snapshot::LEGACY_MOVED_MARKER),
        &format!("{}\nthreads:1 items:0\n", root.display()),
    )?;
    // A copy that crashed long ago left its progress record, from before
    // records carried a pid.
    fs_err::write(
        old.join(snapshot::LEGACY_MIGRATION),
        r#"{"phase":"saving","files_done":2,"files_total":2,"bytes_done":4,"bytes_total":4}"#,
    )?;
    let (outcome, fence) = snapshot::adopt_legacy_store(&root, &old)?;
    assert_eq!(outcome, snapshot::LegacyStore::Untouched);
    let fence = fence.expect("the daemon fences a directory whose store it serves");
    assert!(crate::store::Exclusive::acquire(&old, "River Pilot").is_err());
    assert_eq!(
        snapshot::legacy_migration(&old),
        None,
        "the window is not told a copy is running"
    );
    // A draft the window kept still names its attachment in the old directory.
    assert_eq!(
        snapshot::current_attachment_path(&picture.to_string_lossy()),
        root.join("attachments/picture.png").to_string_lossy()
    );
    drop(fence);
    // Beside a live owner of the directory the daemon does not start.
    let owner = crate::store::Exclusive::acquire(&old, "River Pilot")?;
    assert!(snapshot::adopt_legacy_store(&root, &old).is_err());
    drop(owner);
    Ok(())
}

/// A worktree that is here but cannot be brought to its moved branch parks
/// its thread with git's error, and the credentials in this host's origin,
/// which git quotes, stay out of the stored thread and every file of the
/// restored store.
#[test]
fn a_parked_worktree_keeps_its_origins_credentials_out_of_the_store() -> Result<()> {
    const CANARY: &str = "Cnry5Rst9q";
    let tempdir = tempfile::tempdir()?;
    let dir = fs_err::canonicalize(tempdir.path())?;
    let dir = dir.as_path();
    let origin = dir.join("origin.git");
    git(dir, &["init", "--bare", "-b", "main", "origin.git"])?;
    let home_a = dir.join("a");
    let home_b = dir.join("b");
    let checkout_a = home_a.join("code").join("repo");
    fs_err::create_dir_all(&checkout_a)?;
    git(&checkout_a, &["init", "-b", "main"])?;
    fs_err::write(checkout_a.join("README"), "hi")?;
    git(&checkout_a, &["add", "."])?;
    git(&checkout_a, &["commit", "-m", "init"])?;
    git(
        &checkout_a,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    )?;
    git(&checkout_a, &["push", "-u", "origin", "main"])?;
    let worktree_a = home_a.join("code").join("repo-feature");
    git(
        &checkout_a,
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            &worktree_a.to_string_lossy(),
        ],
    )?;
    git(&worktree_a, &["push", "-u", "origin", "feature"])?;

    let root = home_a.join("data");
    let config = home_a.join("config.toml");
    fs_err::write(&config, "")?;
    let mut store = Store::open(&root)?;
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "On a branch",
        Workspace {
            cwd: worktree_a.to_string_lossy().into_owned(),
            repository: Some(checkout_a.join(".git").to_string_lossy().into_owned()),
            branch: Some("feature".into()),
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let (found, _) = migrate::worktrees(&root)?;
    let out = dir.join("snap.tar.zst");
    snapshot::write(
        &store.conn,
        &root,
        &config,
        &store.host,
        "0.0.0-test",
        &home_a.to_string_lossy(),
        found,
        "",
        &out,
        &mut |_| {},
    )?;
    drop(store);

    // b has the checkout and the worktree, and an origin that holds the
    // canary where nothing answers.
    let checkout_b = home_b.join("code").join("repo");
    fs_err::create_dir_all(checkout_b.parent().unwrap())?;
    git(
        &home_b,
        &[
            "clone",
            "-q",
            &origin.to_string_lossy(),
            &checkout_b.to_string_lossy(),
        ],
    )?;
    let worktree_b = home_b.join("code").join("repo-feature");
    git(
        &checkout_b,
        &["worktree", "add", &worktree_b.to_string_lossy(), "feature"],
    )?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    git(
        &checkout_b,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("https://user:{CANARY}@127.0.0.1:{port}/repo.git?access_token={CANARY}"),
        ],
    )?;
    let root_b = home_b.join("data");
    snapshot::restore(
        &out,
        &root_b,
        &home_b.join("config.toml"),
        false,
        &home_b.to_string_lossy(),
    )?;

    let restored = Store::open(&root_b)?;
    let body: String =
        restored
            .conn
            .query_row("SELECT body FROM threads WHERE id = ?1", [&id], |row| {
                row.get(0)
            })?;
    // Parked with why git's words about it are withheld: origin holds a
    // credential.
    assert!(
        body.contains(crate::credentials::WITHHELD) && body.contains("a remote has"),
        "the thread is parked with why: {body}"
    );
    assert!(!body.contains(CANARY), "{body}");
    drop(restored);
    let mut stack = vec![root_b];
    while let Some(dir) = stack.pop() {
        for entry in fs_err::read_dir(&dir)? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let bytes = fs_err::read(&path)?;
                assert!(
                    !bytes
                        .windows(CANARY.len())
                        .any(|window| window == CANARY.as_bytes()),
                    "the canary is in {}",
                    path.display()
                );
            }
        }
    }
    Ok(())
}
