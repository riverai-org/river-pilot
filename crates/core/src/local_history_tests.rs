use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::Result;
use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

use crate::{
    action::Actor,
    local_history::{self, FILES, MARKER, Pending, RESET_MARKER, Scope, TREES, prepare},
    model::Workspace,
    session::{Request, handle},
    store::Store,
};

fn workspace() -> Workspace {
    Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn write(path: &Path, text: &str) {
    fs_err::create_dir_all(path.parent().unwrap()).unwrap();
    fs_err::write(path, text).unwrap();
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs_err::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The entries of history a data directory holds beside the store.
const ENTRIES: &[&str] = &[
    "worktree-0b9c.json",
    "replaced-20261101T000000.000Z-7/threads.sqlite",
    "before-mac-move-20261101T000000Z/threads.sqlite",
    ".mac-copy/threads.sqlite",
    // A snapshot restore stopped part way, and writes left part way.
    "restoring-Ab3xQ/threads.sqlite",
    "worktree-0b9c.5e0c41a2-9f2b-4c55-8d0e-3b0f6f7a1c22.tmp",
    "web-search-usage.0a6d1f6e-2b1c-4d8e-9b7a-1f2e3d4c5b6a.tmp",
    "assistant-notion-edits.7c9e6679-7425-40de-944b-e07fc1f90ae7.tmp",
    // Which threads the simulators River Pilot booted are for, and a write of it left part way.
    "simulator-owned.json",
    "simulator-owned.4f1c2b9e-6d3a-4e8b-9c7d-2a1b0e9f8d7c.tmp",
];

/// Files beside the store that are kept: sign-ins, legacy connector files, the
/// connection key, the phone TLS key, the phones' notice, the last fold of
/// each foldable simulator, and per-device simulator agent consent.
const KEPT_FILES: &[&str] = &[
    "sign-ins/account.json",
    "chatgpt-session.json",
    "iroh.key",
    "iroh.key.host",
    "phone-tls-key.der",
    "phones-relays-notice",
    "assistant-notion-permission.json",
    "assistant-notion-token.json",
    "simulator-fold.json",
    "simulator-consent.json",
];

/// A store with history, a phone pairing and its own settings, and the
/// files a data directory and an archive folder hold beside it.
fn filled(root: &Path, archive: &Path) -> Result<(String, String)> {
    let mut store = Store::open(root)?;
    let thread = Uuid::new_v4().to_string();
    store.create(&thread, "Work", workspace())?;
    store.conn.execute(
        "INSERT INTO paired_phones(id, body) VALUES('phone-1', '{\"name\":\"Ada’s phone\"}')",
        [],
    )?;
    store.dismiss_welcome()?;
    let host = store.host.clone();
    drop(store);
    for tree in TREES {
        write(&root.join(tree).join("before.txt"), "history");
    }
    for file in FILES.iter().chain(ENTRIES) {
        write(&root.join(file), "history");
    }
    write(&root.join("memory/notes/one.md"), "learned");
    for kept in KEPT_FILES {
        write(&root.join(kept), "kept");
    }
    write(&archive.join(&thread).join("manifest.json"), "{}");
    // An archive left part way, a document's Markdown export, and another
    // app's files in a synced folder.
    write(
        &archive
            .join(Uuid::new_v4().to_string())
            .join("transcript.jsonl"),
        "",
    );
    write(
        &archive.join(format!("exports/{}-r3.md", Uuid::new_v4())),
        "a plan",
    );
    // An export written part way.
    write(
        &archive.join(format!(
            "exports/{}-r4.{}.tmp",
            Uuid::new_v4(),
            Uuid::new_v4()
        )),
        "a plan, half written",
    );
    write(&archive.join("exports/my-notes.md"), "mine");
    write(&archive.join("notes.txt"), "mine");
    write(&archive.join("Photos/one.jpg"), "mine");
    // The archive in the data directory too keeps what is not River Pilot's.
    write(
        &root.join("archive").join(&thread).join("manifest.json"),
        "{}",
    );
    write(&root.join("archive/personal-notes.txt"), "mine");
    Ok((thread, host))
}

fn start(root: &Path, archive: &Path) -> Result<Store> {
    start_with(root, archive, None)
}

fn start_with(root: &Path, archive: &Path, legacy: Option<&Path>) -> Result<Store> {
    let pending = prepare(root, archive, legacy)?;
    let mut store = Store::open(root)?;
    if let Some(pending) = pending {
        Pending::finish(pending, &mut store)?;
    }
    Ok(store)
}

fn paired(store: &Store) -> Result<i64> {
    Ok(store
        .conn
        .query_row("SELECT count(*) FROM paired_phones", [], |row| row.get(0))?)
}

/// Whether this process can write into a directory it may not write into,
/// as root can; then a refused rename cannot be staged.
fn ignores_permissions() -> bool {
    let dir = tempfile::tempdir().unwrap();
    fs_err::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let wrote = fs_err::write(dir.path().join("probe"), "").is_ok();
    fs_err::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    wrote
}

/// Without a request a start deletes nothing.
#[test]
fn a_start_without_a_request_deletes_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    assert!(prepare(root.path(), archive.path(), None)?.is_none());
    let store = Store::open(root.path())?;
    assert!(store.thread(&thread).is_ok());
    assert!(root.path().join("captures").exists());
    assert!(archive.path().join(&thread).exists());
    Ok(())
}

/// The next start after a request deletes every thread, the history trees
/// and files, the copies of the store River Pilot set aside, and River Pilot's archive
/// entries; it keeps the host id, the phone pairings, the sign-ins and the
/// archive folder's other files, and leaves a receipt.
#[test]
fn a_request_deletes_history_and_keeps_pairings_sign_ins_and_the_host_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, host) = filled(root.path(), archive.path())?;
    let pending_off = root.path().join("usage-off/another-host");
    write(&pending_off, "4");
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;

    let store = start(root.path(), archive.path())?;
    assert_eq!(
        fs_err::read_to_string(&pending_off)?,
        "4",
        "the app's record of an off not yet recorded stays"
    );
    assert!(store.thread(&thread).is_err(), "the thread is gone");
    assert!(store.threads()?.is_empty());
    assert_eq!(store.host, host, "the same host");
    assert_eq!(paired(&store)?, 1, "the phone stays paired");
    assert_eq!(
        store.welcome()?,
        json!({"threadId": null, "dismissed": true}),
        "no welcome thread comes back"
    );
    for entry in TREES.iter().chain(FILES).chain(ENTRIES) {
        let top = entry.split('/').next().unwrap();
        assert!(!root.path().join(top).exists(), "{top} is deleted");
    }
    assert_eq!(names(&root.path().join("archive")), ["personal-notes.txt"]);
    for kept in KEPT_FILES {
        assert!(root.path().join(kept).exists(), "{kept} is kept");
    }
    assert_eq!(
        names(archive.path()),
        ["Photos", "exports", "notes.txt"],
        "only River Pilot's archive entries go"
    );
    assert_eq!(names(&archive.path().join("exports")), ["my-notes.md"]);
    assert!(!local_history::requested(root.path()), "done");
    assert!(!root.path().join("history-deleted").exists());
    assert_eq!(
        local_history::status(root.path())?,
        json!({"state": "done", "id": id, "scope": "history", "serving": true, "failure": null, "root": root.path()})
    );
    Ok(())
}

/// A deletion of history keeps the host id, so the start after it keeps the
/// connection key and everything the phones' move wrote: the check for a
/// Full reset by an older build never trips on it.
#[test]
fn a_history_deletion_keeps_the_connection_key() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    let config = settings.path().join("config.toml");
    let (_, host) = filled(root.path(), archive.path())?;
    // As this build writes them: private, the record naming this host.
    let key = vec![3u8; crate::iroh_key::KEY_BYTES];
    crate::private_file::write(&crate::iroh_key::path(root.path()), &key, "test key")?;
    crate::iroh_key::record_host(root.path(), &host)?;
    write(&root.path().join("phones-relays-notice"), "relays");
    let marker = crate::config::moved_marker_path(&config);
    write(&marker, "moved");
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;

    let store = start(root.path(), archive.path())?;
    assert_eq!(store.host, host);
    assert!(!crate::phones::forget_an_older_reset(
        root.path(),
        &config,
        &store.host
    )?);
    assert_eq!(fs_err::read(crate::iroh_key::path(root.path()))?, key);
    assert!(root.path().join("phones-relays-notice").exists());
    assert!(marker.exists());
    Ok(())
}

/// A start that stopped part way finishes at the next, keeping what is
/// kept: before the store opened, after it opened, and with the database's
/// write-ahead log moved but not the database, its last rows in the log
/// alone.
#[test]
fn a_start_that_stopped_part_way_finishes_at_the_next() -> Result<()> {
    for opened in [false, true] {
        let root = tempfile::tempdir()?;
        let archive = tempfile::tempdir()?;
        let (thread, host) = filled(root.path(), archive.path())?;
        local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
        assert!(prepare(root.path(), archive.path(), None)?.is_some());
        if opened {
            drop(Store::open(root.path())?);
        }
        assert!(local_history::requested(root.path()), "not done yet");

        let store = start(root.path(), archive.path())?;
        assert!(store.thread(&thread).is_err());
        assert_eq!(store.host, host);
        assert_eq!(paired(&store)?, 1, "kept, stopped after open: {opened}");
        assert!(!local_history::requested(root.path()));
    }

    // The database's last pairing is in its write-ahead log alone.
    let source = tempfile::tempdir()?;
    let conn = Connection::open(source.path().join("threads.sqlite"))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE paired_phones(id TEXT PRIMARY KEY, body TEXT NOT NULL);
         INSERT INTO paired_phones VALUES('phone-1', '{}');",
    )?;
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    drop(Store::open(root.path())?);
    let id = Uuid::new_v4().to_string();
    let aside = root.path().join("history-deleted").join(&id);
    fs_err::create_dir_all(&aside)?;
    for name in ["threads.sqlite-wal", "threads.sqlite-shm"] {
        fs_err::remove_file(root.path().join(name)).ok();
    }
    // Stopped after the log was set aside and before the database was.
    fs_err::copy(
        source.path().join("threads.sqlite"),
        root.path().join("threads.sqlite"),
    )?;
    fs_err::copy(
        source.path().join("threads.sqlite-wal"),
        aside.join("threads.sqlite-wal"),
    )?;
    drop(conn);
    local_history::ask(root.path(), &id)?;
    let store = start(root.path(), archive.path())?;
    assert_eq!(paired(&store)?, 1, "the pairing in the log was kept");
    assert!(!local_history::requested(root.path()));
    Ok(())
}

/// Old data that cannot be set aside is put back whole, the store opens as
/// it was, and a later start deletes it; no new database ever opens beside
/// the old one's files.
#[test]
fn what_cannot_be_set_aside_is_put_back_and_deleted_later() -> Result<()> {
    if ignores_permissions() {
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    // A directory that may not be written cannot move to another one.
    let captures = root.path().join("captures");
    fs_err::set_permissions(&captures, std::fs::Permissions::from_mode(0o500))?;
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_ok(), "the store opened as it was");
    assert_eq!(paired(&store)?, 1);
    drop(store);
    for entry in TREES.iter().chain(FILES) {
        assert!(root.path().join(entry).exists(), "{entry} is back");
    }
    assert!(local_history::requested(root.path()), "the request stays");

    fs_err::set_permissions(&captures, std::fs::Permissions::from_mode(0o700))?;
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_err());
    assert_eq!(paired(&store)?, 1);
    assert!(!local_history::requested(root.path()), "done");
    Ok(())
}

/// What could not be deleted after the new store opened is deleted at a
/// later start, and nothing written in between is: a thread created since
/// keeps its rows and its archive.
#[test]
fn a_later_start_never_deletes_what_was_written_since() -> Result<()> {
    let root = tempfile::tempdir()?;
    let folder = tempfile::tempdir()?;
    let archive = folder.path().join("archive");
    let (old, _) = filled(root.path(), &folder.path().join("unused"))?;
    // An archive folder that is not a folder cannot be read.
    write(&archive, "not a folder");
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    let mut store = start(root.path(), &archive)?;
    assert!(store.thread(&old).is_err());
    assert!(local_history::requested(root.path()), "the request stays");
    let new = Uuid::new_v4().to_string();
    store.create(&new, "Since", workspace())?;
    drop(store);
    write(&root.path().join("captures/since.txt"), "new output");

    fs_err::remove_file(&archive)?;
    write(&archive.join(&new).join("manifest.json"), "{}");
    write(&archive.join(&old).join("manifest.json"), "{}");
    let store = start(root.path(), &archive)?;
    assert!(store.thread(&new).is_ok(), "the new thread stays");
    assert!(root.path().join("captures/since.txt").exists());
    assert_eq!(names(&archive), [new.as_str()], "only the old archive goes");
    assert_eq!(paired(&store)?, 1);
    assert!(!local_history::requested(root.path()), "done");
    Ok(())
}

/// A welcome thread still waiting for a working folder is gone with the
/// rest and is not made again; nothing that reads the welcome row fails.
#[test]
fn a_waiting_welcome_is_not_made_again() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    drop(Store::open(root.path())?);
    {
        let conn = Connection::open(root.path().join("threads.sqlite"))?;
        conn.execute(
            "UPDATE welcome SET thread_id=?1, initialized=0, dismissed=0",
            [Uuid::new_v4().to_string()],
        )?;
    }
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    let mut store = start(root.path(), archive.path())?;
    assert_eq!(store.initialize_welcome(|| Ok(Some("/tmp".into())))?, None);
    assert!(store.threads()?.is_empty());
    Ok(())
}

/// The Mac app's old store loses its history and the trees set aside from
/// it, and keeps its identity, sign-in, records and the window's files.
#[test]
fn the_mac_apps_old_store_loses_its_history_too() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let parent = tempfile::tempdir()?;
    let legacy = parent.path().join("ai.example.river-pilot");
    for entry in [
        "threads.sqlite",
        "archive/a/manifest.json",
        "captures/t/out.txt",
        "attachments/p.png",
        "daily/notes.md",
        "exports/x.md",
        "worktree-1.json",
    ] {
        write(&legacy.join(entry), "history");
    }
    for entry in [
        "remote-control-host-id",
        "chatgpt-session.json",
        "sign-ins/a.json",
        "moved-to-river-pilot-daemon.txt",
        "store-retired.txt",
        "compose/drafts/d.json",
    ] {
        write(&legacy.join(entry), "kept");
    }
    write(
        &parent
            .path()
            .join("ai.example.river-pilot-retired-20261101T000000Z/captures/t.txt"),
        "history",
    );
    write(&parent.path().join("another-app/data"), "theirs");
    drop(Store::open(root.path())?);
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    drop(start_with(root.path(), archive.path(), Some(&legacy))?);
    assert_eq!(
        names(&legacy),
        [
            "chatgpt-session.json",
            "compose",
            "moved-to-river-pilot-daemon.txt",
            "remote-control-host-id",
            "sign-ins",
            "store-retired.txt",
            "store.lock"
        ]
    );
    assert_eq!(
        names(parent.path()),
        ["ai.example.river-pilot", "another-app"]
    );
    Ok(())
}

/// The window's user asks, under the window's id; the daemon writes the
/// request, answers, and only then starts again. Nobody else may ask or
/// look: not a phone, a linked host or an agent.
#[tokio::test(flavor = "multi_thread")]
async fn only_this_computers_user_may_ask() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let settings = tempfile::tempdir()?;
    local_history::settings_for_test(&core, settings.path());
    let id = Uuid::new_v4().to_string();
    let ask = |method: &str| Request::Backend {
        method: method.into(),
        params: json!({"id": id}),
    };
    for actor in [
        Actor::RemoteControl,
        Actor::Peer("hub".into()),
        Actor::Agent(Uuid::new_v4().to_string()),
    ] {
        for method in ["delete_local_history", "delete_local_history_status"] {
            let refused = handle(&core, actor.clone(), ask(method)).await.unwrap_err();
            assert!(format!("{refused:#}").contains("Only this computer's user"));
        }
        assert!(!root.path().join(MARKER).exists());
    }
    let refused = handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "delete_local_history".into(),
            params: json!({"id": "not an id"}),
        },
    )
    .await;
    assert!(refused.is_err(), "the request names itself");

    let restarted = core.state.restart.notified();
    handle(&core, Actor::User, ask("delete_local_history")).await?;
    assert!(local_history::requested(root.path()));
    assert_eq!(
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "delete_local_history_status".into(),
                params: json!({}),
            }
        )
        .await?,
        json!({"state": "requested", "id": id, "scope": "history", "serving": false, "failure": null, "root": core.state.root})
    );
    // Asking again while it waits starts no other: the answer names it.
    let again = Uuid::new_v4().to_string();
    assert_eq!(local_history::request(&core, &again)?, id);
    assert_eq!(
        local_history::status(root.path())?,
        json!({"state": "requested", "id": id, "scope": "history", "serving": false, "failure": null, "root": root.path()})
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), restarted)
        .await
        .expect("the daemon is told to start again");
    Ok(())
}

/// Nothing serves without what is kept: the new store is built and checked
/// beside the live one, which stays live, its history whole, if that fails.
/// The record says why, and the next start builds it again and deletes.
#[test]
fn a_failed_build_keeps_the_old_store_live_and_says_why() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    // Nowhere to build the new store.
    write(&root.path().join("history-new"), "not a folder");
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_ok(), "the old store serves, whole");
    assert_eq!(paired(&store)?, 1);
    drop(store);
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "failed", "{record}");
    assert_eq!(record["serving"], false, "{record}");
    assert!(
        record["failure"]["message"]
            .as_str()
            .is_some_and(|error| error.starts_with("Building the new store")),
        "{record}"
    );
    assert!(record["failure"]["at"].is_string(), "{record}");
    assert_eq!(record["failure"]["phase"], "requested", "{record}");
    assert!(
        !root.path().join("history-deleted").exists(),
        "nothing set aside"
    );
    // The failed build left nothing behind, so the next start builds again.
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_err(), "deleted at the next start");
    assert_eq!(paired(&store)?, 1, "the phone stays paired");
    assert_eq!(local_history::status(root.path())?["state"], "done");
    assert!(!root.path().join("history-new").exists());
    Ok(())
}

/// A start that stops on an error, here the record's own write as the old
/// history goes aside, says so on the record, its id and phase as on disk,
/// rather than leaving a deletion that seems to go on; and the next start
/// finishes it, putting back what was set aside first.
#[test]
fn a_start_that_stops_on_an_error_says_so_and_the_next_finishes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    local_history::FAIL_PHASE_WRITE
        .lock()
        .push((id.clone(), "moved"));
    let error = match local_history::prepare(root.path(), archive.path(), None) {
        Err(error) => error,
        Ok(_) => panic!("the record's write fails"),
    };
    local_history::note_stopped(root.path(), &error);
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "failed", "{record}");
    assert_eq!(record["id"], id, "{record}");
    assert_eq!(record["failure"]["phase"], "requested", "{record}");
    assert!(
        record["failure"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("Input/output error")),
        "{record}"
    );
    // The next start puts back what went aside, and finishes.
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_err(), "deleted at the next start");
    assert_eq!(paired(&store)?, 1, "the phone stays paired");
    assert_eq!(local_history::status(root.path())?["state"], "done");
    Ok(())
}

/// A failure this process could not write down still reads as one: the
/// record is not left saying the deletion goes on.
#[test]
fn a_failure_the_marker_missed_still_reads_as_failed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    let marker = root.path().join(MARKER);
    let moved =
        fs_err::read_to_string(&marker)?.replace("\"phase\":\"requested\"", "\"phase\":\"copied\"");
    fs_err::write(&marker, moved)?;
    assert_eq!(local_history::status(root.path())?["state"], "deleting");
    local_history::FAILED.lock().insert(
        id.clone(),
        (
            "Removing the old history: disk full".into(),
            "2026-11-24T12:00:00Z".into(),
        ),
    );
    let record = local_history::status(root.path())?;
    local_history::FAILED.lock().remove(&id);
    assert_eq!(
        record,
        json!({
            "state": "failed",
            "id": id,
            "scope": "history",
            "serving": true,
            "failure": {
                "message": "Removing the old history: disk full",
                "phase": "copied",
                "at": "2026-11-24T12:00:00Z",
            },
            "root": root.path(),
        })
    );
    Ok(())
}

/// A failure this process holds is its own deletion's: another deletion's
/// failure in the same process neither hides it nor stands in for it, and
/// another's retry does not clear it. The tests run deletions side by side,
/// each in a data directory of its own.
#[tokio::test]
async fn a_failure_held_here_is_its_own_deletions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    let held = (
        "Removing the old history: disk full".to_owned(),
        "2026-11-24T12:00:00Z".to_owned(),
    );
    local_history::FAILED
        .lock()
        .insert(id.clone(), held.clone());
    let failure = || -> Result<serde_json::Value> {
        Ok(local_history::status(root.path())?["failure"].clone())
    };
    let expected = json!({"message": held.0, "phase": "requested", "at": held.1});
    assert_eq!(failure()?, expected);

    // Another deletion fails, and says so in this process too.
    let (_dir, core) = crate::session_tests::core()?;
    let other = Uuid::new_v4().to_string();
    local_history::ask(&core.state.root, &other)?;
    local_history::note_stopped(&core.state.root, &anyhow::anyhow!("its own error"));
    let others = local_history::status(&core.state.root)?;
    assert_eq!(others["state"], "failed", "{others}");
    assert!(
        others["failure"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("its own error")),
        "{others}"
    );
    assert_eq!(
        failure()?,
        expected,
        "another deletion's failure took its place"
    );

    // That deletion is retried.
    local_history::retry(&core).await?;
    assert_eq!(
        local_history::status(&core.state.root)?["state"],
        "requested"
    );
    assert_eq!(failure()?, expected, "another deletion's retry cleared it");

    local_history::FAILED.lock().remove(&id);
    assert_eq!(local_history::status(root.path())?["state"], "requested");
    Ok(())
}

/// The Mac app's old store is cleared only under its own lock: while an older
/// River Pilot holds it, nothing there is touched and the request stays.
#[test]
fn the_mac_apps_old_store_is_cleared_only_under_its_lock() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let parent = tempfile::tempdir()?;
    let legacy = parent.path().join("ai.example.river-pilot");
    write(&legacy.join("threads.sqlite"), "history");
    drop(Store::open(root.path())?);
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    let held = crate::store::Exclusive::acquire(&legacy, "an older River Pilot")?;
    drop(start_with(root.path(), archive.path(), Some(&legacy))?);
    assert!(
        legacy.join("threads.sqlite").exists(),
        "untouched while held"
    );
    assert!(local_history::requested(root.path()), "the request stays");
    drop(held);
    drop(start_with(root.path(), archive.path(), Some(&legacy))?);
    assert!(!legacy.join("threads.sqlite").exists());
    assert!(!local_history::requested(root.path()), "done");
    Ok(())
}

/// An archive folder whose exports cannot be read keeps the request: the
/// receipt is written only once every River Pilot entry is gone.
#[test]
fn unreadable_exports_keep_the_request() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    fs_err::remove_dir_all(archive.path().join("exports"))?;
    write(&archive.path().join("exports"), "not a folder");
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    drop(start(root.path(), archive.path())?);
    assert!(local_history::requested(root.path()));
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "failed", "{record}");
    assert_eq!(record["serving"], true, "{record}");
    assert!(
        record["failure"]["message"]
            .as_str()
            .is_some_and(|error| error.starts_with("Removing the old history")),
        "{record}"
    );
    fs_err::remove_file(archive.path().join("exports"))?;
    drop(start(root.path(), archive.path())?);
    assert!(!local_history::requested(root.path()));
    Ok(())
}

/// Deleting stops the daemon the way SIGTERM does, so every process a
/// turn's tools started goes with it, a child that left its group included,
/// before the next start deletes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_stops_every_process_a_turns_tools_started() -> Result<()> {
    let (_dir, core) = crate::session_tests::core()?;
    let root = core.state.root.clone();
    let thread = Uuid::new_v4().to_string();
    let executor = std::sync::Arc::new(river_pilot_harness::ops::LocalExecutor::new(
        root.as_path().join("captures").join(&thread),
        Vec::new(),
        vec![(
            river_pilot_harness::ops::THREAD_ENV.to_owned(),
            thread.clone(),
        )],
    ));
    core.state.agent.track_executor(&thread, executor.clone());
    let background = root.as_path().join("background.pid");
    let escaped = root.as_path().join("escaped.pid");
    let command = format!(
        "sleep 300 & echo $! > {}; perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' sleep 300 > /dev/null 2>&1 < /dev/null & echo $! > {}; wait",
        background.display(),
        escaped.display()
    );
    let cwd = root.as_path().to_owned();
    let call = tokio::spawn({
        let executor = executor.clone();
        async move {
            executor
                .run(
                    &cwd,
                    "server",
                    river_pilot_harness::tools::Operation::Shell {
                        command,
                        max_output: 1000,
                        timeout_secs: 600,
                    },
                )
                .await
        }
    });
    let ps = |field: &str, pid: i32| {
        std::process::Command::new("ps")
            .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let alive = |pid: i32| {
        let stat = ps("stat", pid);
        !stat.is_empty() && !stat.starts_with('Z')
    };
    let pid = |path: std::path::PathBuf| async move {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Ok(text) = fs_err::read_to_string(&path)
                    && let Ok(pid) = text.trim().parse::<i32>()
                {
                    return pid;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
    };
    let background = pid(background).await?;
    let escaped = pid(escaped).await?;
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !ps("comm", escaped).ends_with("sleep") {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert!(alive(background) && alive(escaped));

    let restart = core.state.restart.notified();
    local_history::request(&core, &Uuid::new_v4().to_string())?;
    tokio::time::timeout(std::time::Duration::from_secs(5), restart)
        .await
        .expect("the daemon is told to stop to be started again");
    // What the daemon does on that notice: the stop SIGTERM takes.
    core.state.agent.shutdown();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while (alive(background) || alive(escaped)) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let left: Vec<i32> = [background, escaped]
        .into_iter()
        .filter(|pid| alive(*pid))
        .collect();
    for pid in &left {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    }
    assert!(
        left.is_empty(),
        "tool processes outlived the delete: {left:?}"
    );
    assert!(call.await?.is_error, "the tool call ended");
    assert!(
        local_history::requested(root.as_path()),
        "the next start deletes"
    );
    Ok(())
}

/// There is only ever one deletion. A request while one is recorded and not
/// done starts no other and names it, failed or not; once it is done, a new
/// request is a fresh deletion, and what was written since goes too.
#[test]
fn one_deletion_at_a_time() -> Result<()> {
    let root = tempfile::tempdir()?;
    let folder = tempfile::tempdir()?;
    let archive = folder.path().join("archive");
    filled(root.path(), &folder.path().join("unused"))?;
    // Cleaning the archive fails, so the first deletion stays, failed.
    write(&archive, "not a folder");
    let first = Uuid::new_v4().to_string();
    assert_eq!(
        local_history::record(root.path(), &first, Scope::History, None)?,
        (first.clone(), true)
    );
    let waiting = Uuid::new_v4().to_string();
    assert_eq!(
        local_history::record(root.path(), &waiting, Scope::History, None)?,
        (first.clone(), false),
        "a request while one waits names it"
    );
    let mut store = start(root.path(), &archive)?;
    let newer = Uuid::new_v4().to_string();
    store.create(&newer, "Written since", workspace())?;
    drop(store);
    assert_eq!(local_history::status(root.path())?["state"], "failed");
    let again = Uuid::new_v4().to_string();
    assert_eq!(
        local_history::record(root.path(), &again, Scope::History, None)?,
        (first.clone(), false),
        "a request while one failed names it, for its Retry"
    );
    fs_err::remove_file(&archive)?;
    drop(start(root.path(), &archive)?);
    assert_eq!(
        local_history::status(root.path())?,
        json!({"state": "done", "id": first, "scope": "history", "serving": true, "failure": null, "root": root.path()})
    );
    let second = Uuid::new_v4().to_string();
    assert_eq!(
        local_history::record(root.path(), &second, Scope::History, None)?,
        (second.clone(), true)
    );
    let store = start(root.path(), &archive)?;
    assert!(store.thread(&newer).is_err(), "what was written since goes");
    assert_eq!(
        local_history::status(root.path())?,
        json!({"state": "done", "id": second, "scope": "history", "serving": true, "failure": null, "root": root.path()})
    );
    Ok(())
}

/// A deletion a start could not finish says why, and Retry starts the
/// daemon again at once to go on.
#[tokio::test]
async fn a_failed_deletion_says_why_and_is_retried_at_once() -> Result<()> {
    let (_dir, core) = crate::session_tests::core()?;
    let root = core.state.root.clone();
    let id = Uuid::new_v4().to_string();
    local_history::ask(&root, &id)?;
    let marker = root.join(MARKER);
    let mut failed: serde_json::Value = serde_json::from_str(&fs_err::read_to_string(&marker)?)?;
    failed["error"] = json!("Setting the old history aside: permission denied");
    failed["failedAt"] = json!("2026-11-24T12:00:00Z");
    fs_err::write(&marker, failed.to_string())?;
    assert_eq!(
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "delete_local_history_status".into(),
                params: json!({}),
            },
        )
        .await?,
        json!({
            "state": "failed",
            "id": id,
            "scope": "history",
            "serving": false,
            "failure": {
                "message": "Setting the old history aside: permission denied",
                "phase": "requested",
                "at": "2026-11-24T12:00:00Z",
            },
            "root": core.state.root,
        })
    );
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
    assert_eq!(local_history::status(&root)?["state"], "requested");
    tokio::time::timeout(std::time::Duration::from_secs(5), restart)
        .await
        .expect("the daemon is told to start again");
    Ok(())
}

/// Two requests at once record one deletion: one is fresh, and both name it.
#[test]
fn requests_at_once_record_one_deletion() -> Result<()> {
    let root = tempfile::tempdir()?;
    let answers: Vec<(String, bool)> = std::thread::scope(|scope| {
        let asking: Vec<_> = (0..8)
            .map(|_| {
                let root = root.path();
                scope.spawn(move || {
                    local_history::record(root, &Uuid::new_v4().to_string(), Scope::History, None)
                })
            })
            .collect();
        asking
            .into_iter()
            .map(|asked| asked.join().expect("a request panicked"))
            .collect::<Result<_>>()
    })?;
    let fresh: Vec<_> = answers.iter().filter(|(_, fresh)| *fresh).collect();
    assert_eq!(fresh.len(), 1, "{answers:?}");
    let recorded = &fresh[0].0;
    assert!(answers.iter().all(|(id, _)| id == recorded), "{answers:?}");
    assert_eq!(local_history::status(root.path())?["id"], recorded.as_str());
    Ok(())
}

/// A request whose record's write fails once the record is already in
/// place (its folder's sync failing) says so on that record, its phase as it
/// is, for the window to show with Retry: never a request that seems to go
/// on with no restart coming. It stays the one deletion.
#[test]
fn a_request_whose_write_fails_once_in_place_says_so() -> Result<()> {
    let root = tempfile::tempdir()?;
    let id = Uuid::new_v4().to_string();
    local_history::FAIL_AFTER_WRITE
        .lock()
        .push((id.clone(), "requested"));
    assert!(local_history::record(root.path(), &id, Scope::History, None).is_err());
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "failed", "{record}");
    assert_eq!(record["id"], id, "{record}");
    assert_eq!(record["failure"]["phase"], "requested", "{record}");
    assert!(
        record["failure"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("Recording the request")),
        "{record}"
    );
    let again = Uuid::new_v4().to_string();
    assert_eq!(
        local_history::record(root.path(), &again, Scope::History, None)?,
        (id, false)
    );
    Ok(())
}

/// A deletion that is done stays done: a data directory that cannot be
/// synced once the marker is gone never brings back an unfinished record.
#[test]
fn a_finished_deletion_stays_done_when_its_folder_cannot_be_synced() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    *local_history::FAIL_FINAL_SYNC.lock() = Some(id.clone());
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_err(), "deleted");
    assert!(
        local_history::FAIL_FINAL_SYNC.lock().is_none(),
        "the sync failed"
    );
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "done", "{record}");
    assert_eq!(record["id"], id, "{record}");
    assert!(!local_history::requested(root.path()));
    Ok(())
}

/// A swap that failed is not serving: the old data is aside, the new store
/// not in its place, and the window keeps what it holds until the new store
/// serves.
#[test]
fn a_failed_swap_is_not_serving() -> Result<()> {
    let root = tempfile::tempdir()?;
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    let marker = root.path().join(MARKER);
    let moved = fs_err::read_to_string(&marker)?.replace(
        "\"phase\":\"requested\"",
        "\"phase\":\"moved\",\"error\":\"Putting the new store in place: Input/output error\"",
    );
    fs_err::write(&marker, moved)?;
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "failed", "{record}");
    assert_eq!(record["failure"]["phase"], "moved", "{record}");
    assert_eq!(record["serving"], false, "{record}");
    Ok(())
}

/// Only a receipt that is not there says no deletion was asked for, and
/// only one that decodes, its id a deletion's, says it is done: one that
/// cannot be read or has another shape is failed, "unreadable", with Retry,
/// which writes it again, under an id of its own, for the window to clear
/// for once.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_receipt_is_failed_and_retry_writes_it_again() -> Result<()> {
    let (_dir, core) = crate::session_tests::core()?;
    let root = core.state.root.clone();
    assert_eq!(local_history::status(&root)?["state"], "none");
    let receipt = root.join(local_history::RECEIPT);
    let unreadable = |record: &serde_json::Value| {
        record["state"] == "failed"
            && record["id"].is_null()
            && record["serving"] == false
            && record["failure"]["message"]
                .as_str()
                .is_some_and(|message| message.starts_with("The deletion record is unreadable"))
    };
    for text in [
        "{not json",
        "{}",
        "null",
        r#"{"id":42}"#,
        r#"{"id":"x","deletedAt":""}"#,
    ] {
        write(&receipt, text);
        let record = local_history::status(&root)?;
        assert!(unreadable(&record), "{text}: {record}");
    }
    if !ignores_permissions() {
        let id = Uuid::new_v4().to_string();
        write(&receipt, &format!(r#"{{"id":"{id}","deletedAt":""}}"#));
        assert_eq!(local_history::status(&root)?["id"], id);
        fs_err::set_permissions(&receipt, std::fs::Permissions::from_mode(0o000))?;
        let record = local_history::status(&root);
        fs_err::set_permissions(&receipt, std::fs::Permissions::from_mode(0o600))?;
        assert!(unreadable(&record?), "unreadable");
        write(&receipt, "{}");
    }
    handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "delete_local_history_retry".into(),
            params: json!({}),
        },
    )
    .await?;
    let record = local_history::status(&root)?;
    assert_eq!(record["state"], "done", "{record}");
    assert!(
        record["id"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok()),
        "{record}"
    );
    assert!(!local_history::requested(&root), "no deletion was started");
    Ok(())
}

/// A full reset keeps nothing: no phone pairing, no store setting, no
/// welcome shown, a new identity for this host, and none of the sign-ins,
/// legacy connector tokens, web search's key, the phones' TLS key, the telemetry
/// exporter's place, or anything in the settings directory. It says it
/// finished, for the daemon to start again on a first run's settings.
#[test]
fn a_full_reset_keeps_nothing_and_mints_a_new_identity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    let host = root.path().join("remote-control-host-id");
    let old_host = fs_err::read_to_string(&host)?;
    for name in [
        "iroh.key",
        "iroh.key.host",
        "phone-tls-key.der",
        "phones-relays-notice",
        "chatgpt-session.json",
        "assistant-google-token.json",
        "assistant-google-client.json",
        "assistant-slack-token.json",
        "assistant-notion-token.json",
        "assistant-notion-permission.json",
        "web-search-key",
        "telemetry-cursor.json",
        "moved-id",
        "sign-ins/openai.json",
    ] {
        write(&root.path().join(name), "secret");
    }
    for name in [
        "config.toml",
        "connections.toml",
        "connections.moved",
        "AGENTS.md",
        "themes/mine.json",
        "telemetry.toml",
    ] {
        write(&settings.path().join(name), "mine");
    }
    // The app's record of an off a daemon has not recorded yet, which may be
    // another host's: no history, no event, no id, so it stays, and the off
    // is still asked for of that host.
    let pending_off = root.path().join("usage-off/another-host");
    write(&pending_off, "4");
    let id = Uuid::new_v4().to_string();
    local_history::ask_reset(root.path(), &id, settings.path())?;
    let pending = prepare(root.path(), archive.path(), None)?.expect("a reset is under way");
    let mut store = Store::open(root.path())?;
    assert!(
        Pending::finish(pending, &mut store)?,
        "it says the reset finished"
    );
    assert!(store.thread(&thread).is_err(), "history goes");
    assert_eq!(paired(&store)?, 0, "every phone pairs again");
    let shown: i64 = store.conn.query_row(
        "SELECT count(*) FROM welcome WHERE initialized=1",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(shown, 0, "the first run comes again");
    let new_host = fs_err::read_to_string(&host)?;
    assert!(
        !new_host.trim().is_empty() && new_host != old_host,
        "a new identity"
    );
    assert_eq!(store.host, new_host.trim(), "the store serves under it");
    let left: Vec<String> = names(root.path())
        .into_iter()
        .filter(|name| {
            name.starts_with("assistant-")
                || name.contains("session")
                || name.contains("key")
                || name.starts_with("telemetry")
                || name == "sign-ins"
                || name == "moved-id"
                || name.starts_with("simulator-")
                || name.starts_with("phones-")
        })
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
    assert_eq!(
        fs_err::read_to_string(&pending_off)?,
        "4",
        "the app's record of an off not yet recorded stays"
    );
    assert!(settings.path().exists(), "the settings directory stays");
    assert!(
        names(settings.path()).is_empty(),
        "settings directory is cleared"
    );
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "done", "{record}");
    assert_eq!(record["scope"], "everything", "{record}");
    Ok(())
}

/// A full reset never clears a settings directory that holds the data
/// directory: it is refused when asked, and a record of one written before
/// fails safe, nothing of it cleared.
#[test]
fn a_full_reset_never_clears_a_settings_directory_holding_the_data() -> Result<()> {
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("data");
    let archive = tempfile::tempdir()?;
    fs_err::create_dir_all(&root)?;
    write(&parent.path().join("mine.txt"), "mine");
    let id = Uuid::new_v4().to_string();
    assert!(local_history::ask_reset(&root, &id, parent.path()).is_err());
    local_history::ask_reset_unchecked(&root, &id, parent.path())?;
    let pending = prepare(&root, archive.path(), None)?.expect("a reset is under way");
    let mut store = Store::open(&root)?;
    assert!(!Pending::finish(pending, &mut store)?, "not finished");
    assert!(
        parent.path().join("mine.txt").exists(),
        "nothing of it cleared"
    );
    let record = local_history::status(&root)?;
    assert_eq!(record["state"], "failed", "{record}");
    assert!(
        record["failure"]["message"].as_str().is_some_and(
            |message| message.contains("is not a settings directory a full reset may clear")
        ),
        "{record}"
    );
    Ok(())
}

/// Never through a link: a settings directory that is a link is cleared
/// only as what it resolved to when asked; one that resolves to the home
/// directory is refused; and a link inside it goes as a link, what it
/// points at untouched.
#[test]
fn a_full_reset_never_deletes_through_a_link() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("data");
    let archive = dir.path().join("archive");
    let home = dir.path().join("home");
    let outside = dir.path().join("outside");
    let settings = dir.path().join("settings");
    for made in [&root, &archive, &home, &outside, &settings] {
        fs_err::create_dir_all(made)?;
    }
    write(&home.join("thesis.tex"), "mine");
    write(&outside.join("photo.jpg"), "mine");
    write(&settings.join("config.toml"), "settings");
    // A settings directory that resolves to the home directory is refused,
    // whether named as it is or through a link.
    let linked_home = dir.path().join("linked-home");
    symlink(&home, &linked_home)?;
    assert!(local_history::clear_settings_for_test(&home, &root, &home).is_err());
    assert!(local_history::clear_settings_for_test(&linked_home, &root, &home).is_err());
    assert!(home.join("thesis.tex").exists());
    // A record that names a link, not what it resolved to, fails safe.
    let id = Uuid::new_v4().to_string();
    local_history::ask_reset_unchecked(&root, &id, &linked_home)?;
    let pending = prepare(&root, &archive, None)?.expect("a reset is under way");
    let mut store = Store::open(&root)?;
    assert!(!Pending::finish(pending, &mut store)?, "not finished");
    drop(store);
    assert!(home.join("thesis.tex").exists(), "nothing through the link");
    let record = local_history::status(&root)?;
    assert_eq!(record["state"], "failed", "{record}");
    fs_err::remove_file(root.join(RESET_MARKER))?;
    // A link inside the settings directory goes as a link.
    symlink(&outside, settings.join("themes"))?;
    symlink(outside.join("photo.jpg"), settings.join("photo.jpg"))?;
    let id = Uuid::new_v4().to_string();
    local_history::ask_reset(&root, &id, &settings)?;
    let store = start(&root, &archive)?;
    drop(store);
    assert_eq!(local_history::status(&root)?["state"], "done");
    // `photo.jpg` is not River Pilot's to remove; `themes` was, as a link.
    assert_eq!(names(&settings), ["photo.jpg"], "{:?}", names(&settings));
    assert!(
        outside.join("photo.jpg").exists(),
        "what a link pointed at stays"
    );
    Ok(())
}

/// A full reset removes the temporaries a write of a secret left part way
/// (`<stem>.<uuid>.tmp`), as it removes the secrets.
#[test]
fn a_full_reset_removes_secrets_a_write_left_part_way() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    let written: Vec<String> = [
        "assistant-google-token",
        "assistant-slack-token",
        "chatgpt-session",
        "iroh",
        "phone-tls-key",
        "web-search-key",
        "simulator-consent",
    ]
    .iter()
    .map(|stem| format!("{stem}.{}.tmp", Uuid::new_v4()))
    .collect();
    for name in &written {
        write(&root.path().join(name), "secret");
    }
    write(
        &root
            .path()
            .join(format!("unrelated.{}.tmp", Uuid::new_v4())),
        "mine",
    );
    local_history::ask_reset(root.path(), &Uuid::new_v4().to_string(), settings.path())?;
    drop(start(root.path(), archive.path())?);
    let left = names(root.path());
    for name in &written {
        assert!(!left.contains(name), "{name} left in {left:?}");
    }
    assert!(
        left.iter().any(|name| name.starts_with("unrelated.")),
        "{left:?}"
    );
    Ok(())
}

/// Settings go last: a full reset that cannot clear the archive folder
/// keeps the settings, which say where that folder is, for the start that
/// resumes it.
#[test]
fn a_full_reset_keeps_the_settings_until_all_else_is_done() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    fs_err::remove_dir_all(archive.path().join("exports"))?;
    write(&archive.path().join("exports"), "not a folder");
    write(
        &settings.path().join("config.toml"),
        "archiveDirectory = \"elsewhere\"",
    );
    let id = Uuid::new_v4().to_string();
    local_history::ask_reset(root.path(), &id, settings.path())?;
    drop(start(root.path(), archive.path())?);
    assert_eq!(local_history::status(root.path())?["state"], "failed");
    assert!(
        settings.path().join("config.toml").exists(),
        "the settings stay"
    );
    // It served before it was done: it revokes again before it goes on, and
    // a start meanwhile deletes nothing more.
    assert!(fs_err::read_to_string(root.path().join(RESET_MARKER))?.contains("\"revoking\":true"));
    fs_err::remove_file(archive.path().join("exports"))?;
    drop(start(root.path(), archive.path())?);
    assert_eq!(local_history::status(root.path())?["state"], "failed");
    local_history::revoked(root.path(), &id)?;
    drop(start(root.path(), archive.path())?);
    assert_eq!(local_history::status(root.path())?["state"], "done");
    assert!(names(settings.path()).is_empty());
    Ok(())
}

/// A full reset removes the legacy Mac store's copies of the ChatGPT
/// session, the sign-ins and the host's identity, keeping its records of
/// the move; a deletion of history keeps them.
#[test]
fn a_full_reset_removes_the_mac_apps_old_sign_ins() -> Result<()> {
    for (reset, kept) in [(false, true), (true, false)] {
        let parent = tempfile::tempdir()?;
        let root = parent.path().join("data");
        let legacy = parent.path().join("ai.example.river-pilot");
        let archive = tempfile::tempdir()?;
        let settings = tempfile::tempdir()?;
        fs_err::create_dir_all(&root)?;
        for name in [
            "chatgpt-session.json",
            "sign-ins/openai.json",
            "remote-control-host-id",
            "moved-to-river-pilot-daemon.txt",
        ] {
            write(&legacy.join(name), "copy");
        }
        let id = Uuid::new_v4().to_string();
        if reset {
            local_history::ask_reset(&root, &id, settings.path())?;
        } else {
            local_history::ask(&root, &id)?;
        }
        drop(start_with(&root, archive.path(), Some(&legacy))?);
        let left = names(&legacy);
        for name in ["chatgpt-session.json", "remote-control-host-id"] {
            assert_eq!(left.contains(&name.to_owned()), kept, "{name} in {left:?}");
        }
        // Its sign-ins, which this daemon cannot revoke, stay with the app.
        assert!(left.contains(&"sign-ins".to_owned()), "{left:?}");
        assert!(
            left.contains(&"moved-to-river-pilot-daemon.txt".to_owned()),
            "{left:?}"
        );
    }
    Ok(())
}

/// A request is checked before anything else, and admitted one at a time:
/// a full reset with an id that is not a request's records nothing, one
/// asked while a deletion is recorded follows that one, and one admitted is
/// recorded before anything is revoked, its revocation then marked done.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_reset_is_recorded_before_it_revokes() -> Result<()> {
    let (_dir, core) = crate::session_tests::core()?;
    let settings = tempfile::tempdir()?;
    local_history::settings_for_test(&core, settings.path());
    let root = core.state.root.clone();
    assert!(
        local_history::admit(&core, "not an id", Scope::Everything)
            .await
            .is_err()
    );
    assert!(!local_history::requested(&root), "nothing recorded");
    let first = Uuid::new_v4().to_string();
    local_history::record(&root, &first, Scope::History, None)?;
    let reset = Uuid::new_v4().to_string();
    assert_eq!(
        local_history::admit(&core, &reset, Scope::Everything).await?,
        first
    );
    assert_eq!(local_history::status(&root)?["scope"], "history");
    fs_err::remove_file(root.join(MARKER))?;
    let restarted = core.state.restart.notified();
    assert_eq!(
        local_history::admit(&core, &reset, Scope::Everything).await?,
        reset
    );
    let record = local_history::status(&root)?;
    assert_eq!(
        (record["scope"].as_str(), record["state"].as_str()),
        (Some("everything"), Some("requested")),
        "{record}"
    );
    assert!(
        !fs_err::read_to_string(root.join(RESET_MARKER))?.contains("revoking"),
        "revoked"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), restarted).await?;
    Ok(())
}

/// A full reset whose sign-ins were not all revoked deletes nothing at any
/// start: the old store stays live, and the record says why, for Retry.
#[test]
fn a_full_reset_deletes_nothing_until_its_sign_ins_are_revoked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    write(&settings.path().join("config.toml"), "mine");
    local_history::ask_reset_revoking(root.path(), &Uuid::new_v4().to_string(), settings.path())?;
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_ok(), "the old store serves, whole");
    assert_eq!(paired(&store)?, 1);
    drop(store);
    assert!(settings.path().join("config.toml").exists());
    let record = local_history::status(root.path())?;
    assert_eq!(record["state"], "failed", "{record}");
    assert!(
        record["failure"]["message"].as_str().is_some_and(
            |message| message.starts_with("Signing out of every provider did not finish")
        ),
        "{record}"
    );
    Ok(())
}

/// Never through a link, in every place a reset removes from: a link where
/// the sign-ins were, a secret that is a link, a link where the archive's
/// exports were, and a link in the Mac app's old store each go as links,
/// and nothing they point at is touched.
#[test]
fn a_full_reset_removes_links_as_links_everywhere() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("data");
    let archive = dir.path().join("archive");
    let legacy = dir.path().join("ai.example.river-pilot");
    let settings = dir.path().join("settings");
    let outside = dir.path().join("outside");
    for made in [&root, &archive, &legacy, &settings, &outside] {
        fs_err::create_dir_all(made)?;
    }
    let document = format!("{}-r1.md", Uuid::new_v4());
    for name in [
        "test.json",
        "session.json",
        document.as_str(),
        "legacy.json",
    ] {
        write(&outside.join(name), "mine");
    }
    symlink(&outside, root.join("sign-ins"))?;
    symlink(
        outside.join("session.json"),
        root.join("chatgpt-session.json"),
    )?;
    symlink(&outside, archive.join("exports"))?;
    symlink(
        outside.join("legacy.json"),
        legacy.join("chatgpt-session.json"),
    )?;
    local_history::ask_reset(&root, &Uuid::new_v4().to_string(), &settings)?;
    drop(start_with(&root, &archive, Some(&legacy))?);
    assert_eq!(local_history::status(&root)?["state"], "done");
    for link in [
        root.join("sign-ins"),
        root.join("chatgpt-session.json"),
        archive.join("exports"),
        legacy.join("chatgpt-session.json"),
    ] {
        assert!(
            fs_err::symlink_metadata(&link).is_err(),
            "{} stays",
            link.display()
        );
    }
    let mut left = names(&outside);
    left.sort();
    let mut all = vec![
        "legacy.json".to_owned(),
        "session.json".to_owned(),
        "test.json".to_owned(),
        document,
    ];
    all.sort();
    assert_eq!(left, all, "nothing outside is touched");
    Ok(())
}

/// One deletion at a time, whatever is asked: a full reset asked while a
/// deletion of history is unfinished answers with that one, which stays a
/// deletion of history; a deletion of history leaves the identity and
/// pairings as they are.
#[test]
fn a_deletion_under_way_is_followed_whatever_is_asked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    let host = fs_err::read_to_string(root.path().join("remote-control-host-id"))?;
    let first = Uuid::new_v4().to_string();
    assert_eq!(
        local_history::record(root.path(), &first, Scope::History, None)?,
        (first.clone(), true)
    );
    let reset = Uuid::new_v4().to_string();
    local_history::ask_reset(root.path(), &reset, settings.path())?;
    let record = local_history::status(root.path())?;
    assert_eq!(
        (record["id"].as_str(), record["scope"].as_str()),
        (Some(first.as_str()), Some("history"))
    );
    let store = start(root.path(), archive.path())?;
    assert_eq!(paired(&store)?, 1, "pairings stay");
    assert_eq!(
        fs_err::read_to_string(root.path().join("remote-control-host-id"))?,
        host
    );
    assert_eq!(local_history::status(root.path())?["scope"], "history");
    Ok(())
}

/// A rollback never brings in what lies elsewhere: an `aside` that is a link
/// to a folder outside is refused, the start fails safe, and nothing outside
/// is moved or removed.
#[test]
fn a_rollback_refuses_an_aside_that_is_a_link() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("data");
    let archive = dir.path().join("archive");
    let outside = dir.path().join("outside");
    for made in [&root, &archive, &outside] {
        fs_err::create_dir_all(made)?;
    }
    write(&outside.join("captures/irreplaceable.txt"), "mine");
    let id = Uuid::new_v4().to_string();
    local_history::ask(&root, &id)?;
    fs_err::create_dir_all(root.join("history-deleted"))?;
    symlink(&outside, root.join("history-deleted").join(&id))?;
    assert!(prepare(&root, &archive, None).is_err(), "refused");
    assert_eq!(
        fs_err::read_to_string(outside.join("captures/irreplaceable.txt"))?,
        "mine"
    );
    assert!(!root.join("captures").exists(), "nothing brought in");
    assert_eq!(local_history::status(&root)?["state"], "failed");
    Ok(())
}

/// A data directory that is itself a link (to another disk, say) is
/// deleted from as the directory it resolves to: a deletion works there as
/// anywhere.
#[test]
fn a_data_directory_that_is_a_link_is_deleted_from_as_it_resolves() -> Result<()> {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir()?;
    let real = dir.path().join("disk/river-pilot");
    fs_err::create_dir_all(&real)?;
    let root = dir.path().join("data");
    symlink(&real, &root)?;
    let archive = tempfile::tempdir()?;
    let (thread, _) = filled(&root, archive.path())?;
    local_history::ask(&root, &Uuid::new_v4().to_string())?;
    let store = start(&root, archive.path())?;
    assert!(store.thread(&thread).is_err(), "deleted");
    assert_eq!(paired(&store)?, 1);
    drop(store);
    assert_eq!(local_history::status(&root)?["state"], "done");
    assert!(
        fs_err::symlink_metadata(&root)?.is_symlink(),
        "the link stays"
    );
    Ok(())
}

/// A full reset clears only what River Pilot writes in the settings directory:
/// settings files, global instructions and themes go; a `.git`, notes and
/// anything else of the user's stay; and the directory every app keeps its
/// settings in is never taken for River Pilot's.
#[test]
fn a_full_reset_clears_only_river_pilot_settings() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("data");
    let home = dir.path().join("home");
    let settings = home.join(".config/river-pilot");
    fs_err::create_dir_all(&root)?;
    for name in [
        "config.toml",
        "keybindings.toml",
        "connections.moved",
        "AGENTS.md",
        "themes/mine.json",
        ".git/HEAD",
        "notes.txt",
    ] {
        write(&settings.join(name), "mine");
    }
    write(
        &settings.join(format!("config.{}.tmp", Uuid::new_v4())),
        "half",
    );
    let resolved = fs_err::canonicalize(&settings)?;
    local_history::clear_settings_for_test(&resolved, &root, &home)?;
    let mut left = names(&settings);
    left.sort();
    assert_eq!(left, [".git", "notes.txt"]);
    assert!(
        local_history::clear_settings_for_test(
            &fs_err::canonicalize(home.join(".config"))?,
            &root,
            &home
        )
        .is_err(),
        "every app's settings directory is not River Pilot's"
    );
    assert!(home.join(".config/river-pilot/notes.txt").exists());
    Ok(())
}

/// A record whose id is not a deletion's is refused before it names any
/// folder: nothing is removed, the store opens as it is.
#[test]
fn a_record_whose_id_is_not_a_deletions_is_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    fs_err::create_dir_all(root.path().join("history-new"))?;
    fs_err::write(
        root.path().join(MARKER),
        r#"{"id":"..","requestedAt":"","phase":"requested"}"#,
    )?;
    assert!(prepare(root.path(), archive.path(), None).is_err());
    assert!(local_history::status(root.path()).is_err());
    let store = Store::open(root.path())?;
    assert!(store.thread(&thread).is_ok(), "nothing removed");
    Ok(())
}

/// A full reset keeps its record in a file of its own, which a daemon from
/// before full resets does not know, never in the history deletion's.
#[test]
fn a_full_reset_keeps_its_record_in_a_file_of_its_own() -> Result<()> {
    let root = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    local_history::ask_reset(root.path(), &Uuid::new_v4().to_string(), settings.path())?;
    assert!(root.path().join(RESET_MARKER).exists());
    assert!(!root.path().join(MARKER).exists());
    assert!(local_history::requested(root.path()));
    assert_eq!(local_history::status(root.path())?["scope"], "everything");
    Ok(())
}

/// A deletion of history recorded beside a full reset (by an older River Pilot on
/// the same store) never stops either: the full reset, which deletes all
/// that one would, goes on, and both records go once it is done.
#[test]
fn a_full_reset_wins_over_a_deletion_of_history_beside_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    let reset = Uuid::new_v4().to_string();
    local_history::ask_reset(root.path(), &reset, settings.path())?;
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    let record = local_history::status(root.path())?;
    assert_eq!(record["id"], reset, "{record}");
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_err(), "deleted");
    assert_eq!(paired(&store)?, 0, "reset");
    drop(store);
    assert!(!root.path().join(MARKER).exists());
    assert!(!root.path().join(RESET_MARKER).exists());
    let record = local_history::status(root.path())?;
    assert_eq!(
        (record["state"].as_str(), record["id"].as_str()),
        (Some("done"), Some(reset.as_str()))
    );
    Ok(())
}

/// A store another River Pilot opened in the data directory while a swap waited
/// goes aside with the old data before the swap, its sidecars with it: the
/// new store never opens beside them.
#[test]
fn a_store_opened_while_a_swap_waits_goes_aside_first() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    local_history::FAIL_AFTER_WRITE
        .lock()
        .push((id.clone(), "moved"));
    assert!(
        prepare(root.path(), archive.path(), None).is_err(),
        "stopped before the swap"
    );
    // Another River Pilot opens a store of its own here meanwhile, and leaves it
    // with its sidecars.
    let other = Store::open(root.path())?;
    other.conn.execute_batch(
        "PRAGMA journal_mode=WAL; CREATE TABLE since(x); INSERT INTO since VALUES(1);",
    )?;
    std::mem::forget(other);
    let store = start(root.path(), archive.path())?;
    let since: i64 = store.conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name='since'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(since, 0, "the new store, not the one opened meanwhile");
    drop(store);
    assert_eq!(local_history::status(root.path())?["state"], "done");
    Ok(())
}

/// A full reset whose new store cannot be built serves the old store, and
/// records first that it revokes again before it goes on: a sign-in made
/// while the old store serves is revoked, never just removed at the next
/// start.
#[test]
fn a_full_reset_that_serves_before_its_swap_revokes_again_first() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    let (thread, _) = filled(root.path(), archive.path())?;
    write(&root.path().join("history-new"), "not a folder");
    let id = Uuid::new_v4().to_string();
    local_history::ask_reset(root.path(), &id, settings.path())?;
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_ok(), "the old store serves");
    drop(store);
    let record = fs_err::read_to_string(root.path().join(RESET_MARKER))?;
    assert!(record.contains("\"revoking\":true"), "{record}");
    // Signed in again while the old store serves: no start removes it
    // until it is revoked.
    let again = root.path().join("sign-ins/again.json");
    write(&again, "{}");
    drop(start(root.path(), archive.path())?);
    assert!(again.exists(), "nothing goes unrevoked");
    assert_eq!(local_history::status(root.path())?["state"], "failed");
    local_history::revoked(root.path(), &id)?;
    drop(start(root.path(), archive.path())?);
    assert_eq!(local_history::status(root.path())?["state"], "done");
    assert!(!again.exists());
    Ok(())
}

/// A full reset that would serve the old store but cannot record that it
/// revokes again does not serve at all.
#[test]
fn a_full_reset_that_cannot_record_it_revokes_again_does_not_serve() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    write(&root.path().join("history-new"), "not a folder");
    let id = Uuid::new_v4().to_string();
    local_history::ask_reset(root.path(), &id, settings.path())?;
    local_history::FAIL_PHASE_WRITE
        .lock()
        .push((id.clone(), "requested"));
    assert!(
        prepare(root.path(), archive.path(), None).is_err(),
        "the old store does not serve"
    );
    let record = fs_err::read_to_string(root.path().join(RESET_MARKER))?;
    assert!(!record.contains("\"revoking\":true"), "{record}");
    // Nothing served meanwhile, so nothing was signed in to: the next start
    // goes on.
    drop(start(root.path(), archive.path())?);
    assert_eq!(local_history::status(root.path())?["state"], "done");
    Ok(())
}

/// A full reset whose clean-up fails after the swap, and whose record cannot
/// say it revokes again, does not serve the new store either.
#[test]
fn a_full_reset_whose_clean_up_cannot_record_it_revokes_again_does_not_serve() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    fs_err::remove_dir_all(archive.path().join("exports"))?;
    write(&archive.path().join("exports"), "not a folder");
    let id = Uuid::new_v4().to_string();
    local_history::ask_reset(root.path(), &id, settings.path())?;
    let pending = prepare(root.path(), archive.path(), None)?.expect("a deletion to finish");
    local_history::FAIL_PHASE_WRITE
        .lock()
        .push((id.clone(), "copied"));
    let mut store = Store::open(root.path())?;
    assert!(
        Pending::finish(pending, &mut store).is_err(),
        "the new store does not serve"
    );
    let record = fs_err::read_to_string(root.path().join(RESET_MARKER))?;
    assert!(!record.contains("\"revoking\":true"), "{record}");
    Ok(())
}

/// The sidecars of a store opened while a swap waited go aside before it:
/// when one of them cannot, the database still lies beside its sidecars,
/// never sidecars without their database.
#[test]
fn a_store_opened_while_a_swap_waits_goes_aside_sidecars_first() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;
    let id = Uuid::new_v4().to_string();
    local_history::ask(root.path(), &id)?;
    local_history::FAIL_AFTER_WRITE
        .lock()
        .push((id.clone(), "moved"));
    assert!(
        prepare(root.path(), archive.path(), None).is_err(),
        "stopped before the swap"
    );
    let other = Store::open(root.path())?;
    other.conn.execute_batch(
        "PRAGMA journal_mode=WAL; CREATE TABLE since(x); INSERT INTO since VALUES(1);",
    )?;
    std::mem::forget(other);
    assert!(root.path().join("threads.sqlite-wal").exists());
    // Its write-ahead log cannot go aside: a directory waits where it would.
    let blocker = root
        .path()
        .join("history-deleted")
        .join(&id)
        .join("since-threads.sqlite-wal");
    write(&blocker.join("in-the-way"), "");
    assert!(start(root.path(), archive.path()).is_err());
    assert!(root.path().join("threads.sqlite").exists());
    assert!(root.path().join("threads.sqlite-wal").exists());
    fs_err::remove_dir_all(&blocker)?;
    let store = start(root.path(), archive.path())?;
    let since: i64 = store.conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name='since'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(since, 0, "the new store, not the one opened meanwhile");
    drop(store);
    assert_eq!(local_history::status(root.path())?["state"], "done");
    Ok(())
}

/// A settings directory with a companion file linked to a file outside it.
struct Linked {
    settings: PathBuf,
}

fn linked_settings(dir: &Path) -> Result<Linked> {
    let root = dir.join("data");
    let home = dir.join("home");
    let settings = home.join(".config/river-pilot");
    fs_err::create_dir_all(&root)?;
    write(&settings.join("config.toml"), "");
    Ok(Linked {
        settings: fs_err::canonicalize(&settings)?,
    })
}

/// The guard itself: on the thread that resets, the ordinary settings
/// writer stops.
#[test]
#[should_panic(expected = "through the ordinary writer")]
fn the_ordinary_settings_writer_stops_inside_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    let _resetting = crate::config::ResetScope::enter(None);
    let _ = crate::config::replace_file(&dir.path().join("config.toml"), "");
}

/// And an explicit change stops there too: a reset that made one would fail.
#[test]
#[should_panic(expected = "through the ordinary writer")]
fn an_explicit_change_stops_inside_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    let settings = linked_settings(dir.path()).unwrap().settings;
    let _resetting = crate::config::ResetScope::enter(Some(&settings));
    let _ = crate::config::patch_file(&settings.join("config.toml"), json!({ "keepAwake": false }));
}

/// The guard holds for the whole process: while a reset
/// writes a settings folder, a write into it from any other thread stops,
/// as a reload the watcher started for the reset's own replacement would;
/// a settings folder of its own elsewhere is written as ever.
#[test]
fn a_write_into_the_folder_under_reset_stops_on_every_thread() {
    let dir = tempfile::tempdir().unwrap();
    let settings = linked_settings(dir.path()).unwrap().settings;
    let elsewhere = dir.path().join("elsewhere-settings");
    fs_err::create_dir_all(&elsewhere).unwrap();
    let resetting = crate::config::ResetScope::enter(Some(&settings));
    let into = settings.join("chat.toml");
    let other = std::thread::spawn(move || crate::config::replace_file(&into, "")).join();
    assert!(
        other.is_err(),
        "another thread's write into the folder stops"
    );
    assert!(!settings.join("chat.toml").exists());
    let beside = elsewhere.join("chat.toml");
    std::thread::spawn(move || crate::config::replace_file(&beside, ""))
        .join()
        .expect("another folder is written as ever")
        .unwrap();
    drop(resetting);
    let into = settings.join("chat.toml");
    std::thread::spawn(move || crate::config::replace_file(&into, ""))
        .join()
        .expect("written once the reset is done")
        .unwrap();
}

/// A reload the config watcher makes writes nothing, and
/// is held to it (`config::WriteFree`): a write it tried, as a later change
/// that made a reload write would, stops there, on the watcher's thread,
/// whenever that reload runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_watchers_reload_writes_nothing() -> Result<()> {
    let (_core_dir, core) = crate::session_tests::core()?;
    let dir = tempfile::tempdir()?;
    let target = dir.path().join("written.toml");
    let (told, heard) = std::sync::mpsc::channel();
    let written = target.clone();
    *crate::config::RELOAD_WRITES.lock() = Some(Box::new(move || {
        let tried = std::panic::catch_unwind(|| crate::config::replace_file(&written, "").is_ok());
        told.send(tried).unwrap();
    }));
    std::thread::spawn(move || crate::config::reload(&core))
        .join()
        .unwrap();
    assert!(
        !matches!(heard.recv()?, Ok(true)),
        "the reload's write was refused"
    );
    assert!(!target.exists());
    Ok(())
}

/// Deleting history replaces one file in the settings folder, so a folder
/// nested in the data directory (`RIVER_PILOT_CONFIG_DIR` under `RIVER_PILOT_DATA_DIR`)
/// is no reason to refuse it; a full reset, which clears
/// the folder, still refuses one, and records nothing.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_history_allows_settings_under_the_data_directory() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let settings = root.path().join("config");
    fs_err::create_dir_all(&settings)?;
    fs_err::write(settings.join("config.toml"), "# keep my settings\n")?;
    local_history::settings_for_test(&core, &settings);
    let reset = local_history::admit(&core, &Uuid::new_v4().to_string(), Scope::Everything).await;
    assert!(
        format!("{:#}", reset.unwrap_err()).contains("a full reset may clear"),
        "a full reset still refuses it"
    );
    assert!(!local_history::requested(root.path()));
    let id = Uuid::new_v4().to_string();
    let admitted = local_history::admit(&core, &id, Scope::History).await;
    assert!(admitted.is_ok(), "{admitted:?}");
    assert!(local_history::requested(root.path()));
    assert_eq!(
        fs_err::read_to_string(settings.join("config.toml"))?,
        "# keep my settings\n"
    );
    assert!(
        !settings.join("telemetry.toml").exists(),
        "no telemetry.toml is created"
    );
    Ok(())
}

/// And the deletion itself keeps settings nested in the data directory, as
/// it always has: only history goes.
#[test]
fn deleting_history_keeps_settings_nested_in_the_data_directory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let (thread, _host) = filled(root.path(), archive.path())?;
    let config = root.path().join("config/config.toml");
    let telemetry = root.path().join("config/telemetry.toml");
    write(&config, "# keep my settings\n");
    write(&telemetry, "metrics = false\ntraces = false\n");
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    let store = start(root.path(), archive.path())?;
    assert!(store.thread(&thread).is_err(), "the old thread was deleted");
    assert!(
        !root.path().join("captures/before.txt").exists(),
        "old captured output was deleted"
    );
    assert_eq!(local_history::status(root.path())?["state"], "done");
    assert_eq!(fs_err::read_to_string(&config)?, "# keep my settings\n");
    assert_eq!(
        fs_err::read_to_string(&telemetry)?,
        "metrics = false\ntraces = false\n"
    );
    Ok(())
}

/// Review #282 v12: a full reset does not need the settings it deletes to
/// read; a hand-broken config.toml is discarded, and the reset recorded.
#[tokio::test(flavor = "multi_thread")]
async fn review_282_full_reset_can_discard_a_broken_config() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let settings = tempfile::tempdir()?;
    local_history::settings_for_test(&core, settings.path());
    fs_err::write(settings.path().join("config.toml"), "defaultEffort = [\n")?;
    let id = Uuid::new_v4().to_string();
    let admitted = local_history::admit(&core, &id, Scope::Everything).await;
    assert!(
        admitted.is_ok(),
        "full reset must discard invalid settings, got {admitted:?}"
    );
    assert!(local_history::requested(root.path()));
    Ok(())
}

/// `river-pilot chat`'s short lines are settings the user made: deleting history
/// keeps them, and a full reset takes them with the lock and a temporary a
/// write of them left part way (`chat-aliases.toml.lock`,
/// `chat-aliases.toml.<id>.tmp`).
#[tokio::test(flavor = "multi_thread")]
async fn deleting_history_keeps_the_chats_short_lines_and_a_full_reset_takes_them() -> Result<()> {
    let aliases = "[aliases]\nq = \"ship it\"\n";
    let written = |settings: &Path| {
        write(&settings.join("chat-aliases.toml"), aliases);
        write(&settings.join("chat-aliases.toml.lock"), "");
        write(
            &settings.join(format!("chat-aliases.toml.{}.tmp", Uuid::new_v4())),
            "half",
        );
    };
    let (_root, core) = crate::session_tests::core()?;
    let settings = tempfile::tempdir()?;
    local_history::settings_for_test(&core, settings.path());
    written(settings.path());
    handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "delete_local_history".into(),
            params: json!({"id": Uuid::new_v4().to_string()}),
        },
    )
    .await?;
    assert_eq!(
        fs_err::read_to_string(settings.path().join("chat-aliases.toml"))?,
        aliases,
        "deleting history keeps them"
    );

    let dir = tempfile::tempdir()?;
    let root = dir.path().join("data");
    let home = dir.path().join("home");
    let settings = home.join(".config/river-pilot");
    fs_err::create_dir_all(&root)?;
    written(&settings);
    local_history::clear_settings_for_test(&fs_err::canonicalize(&settings)?, &root, &home)?;
    assert!(names(&settings).is_empty(), "a full reset takes them");
    Ok(())
}

/// A full reset (`Scope::Everything`) deletes stored provider API keys for
/// both configured providers and built-in presets before wiping settings,
/// while a local-history deletion (`Scope::History`) leaves them intact.
#[test]
fn full_reset_clears_provider_api_keys_while_history_deletion_keeps_them() -> Result<()> {
    use std::sync::Arc;

    use crate::api_keys::{MemorySecrets, Secrets, account_for};

    let root = tempfile::tempdir()?;
    let archive = tempfile::tempdir()?;
    let settings = tempfile::tempdir()?;
    filled(root.path(), archive.path())?;

    let resolved_settings = fs_err::canonicalize(settings.path())?;
    let config_path = resolved_settings.join("config.toml");
    let alias_config = Path::new("/symlinked/profile/config.toml");
    let other_config = Path::new("/another/profile/config.toml");

    let preset_account = account_for(&config_path, "openai");
    let custom_account = account_for(&config_path, "my-custom");
    let explicit_handle = account_for(alias_config, "legacy-custom");
    let other_profile_account = account_for(other_config, "openai");

    let config_toml = format!(
        "[[providers]]\nid = \"my-custom\"\napi = \"chat\"\nbaseUrl = \"https://api.example/v1\"\ncredential = \"session:{custom_account}\"\n\n\
         [[providers]]\nid = \"legacy-custom\"\napi = \"chat\"\nbaseUrl = \"https://api.example/v1\"\ncredential = \"session:{explicit_handle}\"\n"
    );
    write(&config_path, &config_toml);
    write(
        &resolved_settings.join("api-keys").join(&custom_account),
        "fallback-secret",
    );

    let secrets = Arc::new(MemorySecrets::default());
    secrets.save(&preset_account, "sk-openai-secret")?;
    secrets.save(&custom_account, "sk-custom-secret")?;
    secrets.save(&explicit_handle, "sk-legacy-secret")?;
    secrets.save(&other_profile_account, "sk-other-profile")?;
    let _guard = local_history::secrets_for_test(&resolved_settings, secrets.clone());

    // Scope::History must leave every stored provider API key intact.
    local_history::ask(root.path(), &Uuid::new_v4().to_string())?;
    drop(start(root.path(), archive.path())?);
    assert_eq!(secrets.read(&preset_account)?, "sk-openai-secret");
    assert_eq!(secrets.read(&custom_account)?, "sk-custom-secret");
    assert_eq!(secrets.read(&explicit_handle)?, "sk-legacy-secret");
    assert_eq!(secrets.read(&other_profile_account)?, "sk-other-profile");
    assert!(
        resolved_settings
            .join("api-keys")
            .join(&custom_account)
            .exists(),
        "history deletion keeps api-keys"
    );

    // Scope::Everything must delete all of this profile's provider API keys
    // before removing settings, while leaving other profiles untouched.
    local_history::ask_reset(root.path(), &Uuid::new_v4().to_string(), &resolved_settings)?;
    let pending = prepare(root.path(), archive.path(), None)?.expect("a reset is under way");
    let mut store = Store::open(root.path())?;
    assert!(Pending::finish(pending, &mut store)?);

    assert!(
        secrets.read(&preset_account).is_err(),
        "built-in preset key must be cleared"
    );
    assert!(
        secrets.read(&custom_account).is_err(),
        "configured custom provider key must be cleared"
    );
    assert!(
        secrets.read(&explicit_handle).is_err(),
        "explicit session:key-... handle from config.toml must be cleared"
    );
    assert_eq!(
        secrets.read(&other_profile_account)?,
        "sk-other-profile",
        "unrelated profile key must remain intact"
    );
    assert!(
        names(&resolved_settings).is_empty(),
        "api-keys directory and config.toml are removed"
    );
    Ok(())
}

/// During a full reset, a symlinked `config.toml` or `api-keys` entry in
/// settings is never followed: outside provider entries are neither read nor
/// deleted through the link.
#[test]
fn full_reset_never_follows_symlinked_config_or_api_keys() -> Result<()> {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;

    use crate::api_keys::{MemorySecrets, Secrets, account_for};

    let dir = tempfile::tempdir()?;
    let root = dir.path().join("data");
    let archive = dir.path().join("archive");
    let outside = dir.path().join("outside");
    let settings = dir.path().join("settings");
    for made in [&root, &archive, &outside, &settings] {
        fs_err::create_dir_all(made)?;
    }

    let resolved_settings = fs_err::canonicalize(&settings)?;
    let outside_config = outside.join("config.toml");
    let outside_only_id = "outside-only";
    let outside_only_account = account_for(&resolved_settings.join("config.toml"), outside_only_id);
    write(
        &outside_config,
        &format!(
            "[[providers]]\nid = \"{outside_only_id}\"\napi = \"chat\"\nbaseUrl = \"https://api.example/v1\"\ncredential = \"session:{outside_only_account}\"\n"
        ),
    );
    let outside_keys = outside.join("api-keys");
    write(&outside_keys.join("keep"), "mine");

    symlink(&outside_config, resolved_settings.join("config.toml"))?;
    symlink(&outside_keys, resolved_settings.join("api-keys"))?;

    let secrets = Arc::new(MemorySecrets::default());
    let preset_account = account_for(&resolved_settings.join("config.toml"), "openai");
    secrets.save(&preset_account, "sk-openai")?;
    secrets.save(&outside_only_account, "sk-outside")?;
    let _guard = local_history::secrets_for_test(&resolved_settings, secrets.clone());

    local_history::ask_reset(&root, &Uuid::new_v4().to_string(), &resolved_settings)?;
    drop(start(&root, &archive)?);

    assert!(
        secrets.read(&preset_account).is_err(),
        "built-in preset key is still cleared"
    );
    assert_eq!(
        secrets.read(&outside_only_account)?,
        "sk-outside",
        "symlinked config.toml must not be followed"
    );
    assert_eq!(
        fs_err::read_to_string(outside_keys.join("keep"))?,
        "mine",
        "symlinked api-keys target must stay untouched"
    );
    assert!(names(&resolved_settings).is_empty());
    Ok(())
}
