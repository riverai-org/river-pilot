use anyhow::Result;
use rusqlite::params;
use uuid::Uuid;

use crate::{
    link::serve::{Audience, wanted},
    model::Workspace,
    store::Store,
};

fn create(store: &mut Store, cwd: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Repo URL test",
        Workspace {
            cwd: cwd.into(),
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

fn checked(store: &Store, key: &str, url: Option<&str>, minutes_ago: i64) -> Result<()> {
    store.conn.execute(
        "INSERT INTO repo_urls VALUES(?1,json_object('checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now',?2),'url',?3))",
        params![key, format!("-{minutes_ago} minutes"), url],
    )?;
    Ok(())
}

#[test]
fn repo_urls_maps_every_thread_in_a_resolved_workspace() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, "/work/a")?;
    let second = create(&mut store, "/work/a")?;
    let unresolved = create(&mut store, "/work/b")?;
    checked(
        &store,
        r#"[null,"/work/a"]"#,
        Some("https://github.com/o/a"),
        0,
    )?;
    checked(&store, r#"[null,"/work/b"]"#, None, 0)?;
    let urls = store.repo_urls()?;
    assert_eq!(urls.len(), 2, "{urls:?}");
    assert_eq!(urls[&first], "https://github.com/o/a");
    assert_eq!(urls[&second], "https://github.com/o/a");
    assert!(!urls.contains_key(&unresolved));
    Ok(())
}

#[test]
fn a_legacy_remote_thread_keeps_its_own_repository_and_is_never_refreshed_locally() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let local = create(&mut store, "/work/a")?;
    let legacy = create(&mut store, "/work/a")?;
    store.conn.execute(
        "UPDATE threads SET body = json_set(body, '$.remote', 'devbox') WHERE id = ?1",
        params![legacy],
    )?;
    checked(
        &store,
        r#"[null,"/work/a"]"#,
        Some("https://github.com/o/local"),
        0,
    )?;
    checked(
        &store,
        r#"["devbox","/work/a"]"#,
        Some("https://github.com/o/remote"),
        600,
    )?;
    let urls = store.repo_urls()?;
    assert_eq!(urls[&local], "https://github.com/o/local");
    assert_eq!(urls[&legacy], "https://github.com/o/remote");
    assert_eq!(
        store.repo_url(&legacy)?.as_deref(),
        Some("https://github.com/o/remote")
    );
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "a legacy remote workspace is never re-resolved on this machine"
    );
    Ok(())
}

#[test]
fn refresh_all_skips_workspaces_checked_in_the_last_five_minutes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    for cwd in [
        "/work/recent",
        "/work/recent",
        "/work/old",
        "/work/old",
        "/work/never",
    ] {
        create(&mut store, cwd)?;
    }
    checked(&store, r#"[null,"/work/recent"]"#, None, 1)?;
    checked(&store, r#"[null,"/work/old"]"#, None, 10)?;
    let mut stale = store.claim_stale_repos(None)?;
    stale.sort();
    assert_eq!(stale, ["/work/never", "/work/old"]);
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "a claimed workspace is checked now"
    );
    Ok(())
}

#[test]
fn the_sweep_backs_off_a_workspace_that_keeps_failing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    create(&mut store, "/work/gone")?;
    store.claim_stale_repos(None)?;
    for _ in 0..3 {
        store.record_repo_lookups(&[("/work/gone".into(), Err(anyhow::anyhow!("gone")))])?;
    }
    let age = |store: &Store, minutes: i64| {
        store.conn.execute(
            "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now',?1))",
            [format!("-{minutes} minutes")],
        )
    };
    age(&store, 30)?;
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "three failures wait 40 minutes"
    );
    assert_eq!(
        store.claim_stale_repos(Some("/work/gone"))?,
        ["/work/gone"],
        "a thread's own refresh keeps the five-minute window"
    );
    age(&store, 41)?;
    assert_eq!(store.claim_stale_repos(None)?, ["/work/gone"]);
    store.record_repo_lookups(&[("/work/gone".into(), Ok("https://github.com/o/a".into()))])?;
    let body: String = store
        .conn
        .query_row("SELECT body FROM repo_urls", [], |row| row.get(0))?;
    let body: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(body["url"], "https://github.com/o/a");
    assert!(
        body.get("failures").is_none() && body.get("error").is_none(),
        "{body}"
    );
    age(&store, 6)?;
    assert_eq!(store.claim_stale_repos(None)?, ["/work/gone"]);
    Ok(())
}

/// Counts the maps sent to peers; windows get each merged, as from this host.
struct Published(parking_lot::Mutex<usize>);

impl crate::app::Events for Published {
    fn emit(&self, name: &str, _: serde_json::Value) -> Result<()> {
        if name == "river-pilot-repo-urls" {
            *self.0.lock() += 1;
        }
        Ok(())
    }

    fn emit_from(&self, _: &str, _: &str, _: serde_json::Value) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn repository_urls_are_resent_only_when_they_change() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let state = crate::app::State::new(
        crate::app::Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let published = std::sync::Arc::new(Published(Default::default()));
    let core = crate::app::Core::new(
        std::sync::Arc::new(state),
        published.clone(),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    let urls =
        std::collections::HashMap::from([("t".to_owned(), "https://github.com/o/a".to_owned())]);
    for _ in 0..3 {
        crate::repo_urls::publish(&core, urls.clone())?;
    }
    assert_eq!(*published.0.lock(), 1, "an unchanged map is sent once");
    let mut changed = urls;
    changed.insert("u".into(), "https://github.com/o/b".into());
    crate::repo_urls::publish(&core, changed)?;
    assert_eq!(*published.0.lock(), 2, "a changed map is sent");
    Ok(())
}

/// The last `river-pilot-repo-urls` map of those `sent` that a peer gets.
fn sent_to_peers(sent: &crate::session_tests::Origins) -> serde_json::Value {
    sent.0
        .lock()
        .iter()
        .rev()
        .find(|(event, _, from)| event == "river-pilot-repo-urls" && from.is_none())
        .map(|(_, urls, _)| urls.clone())
        .unwrap_or_default()
}

/// The `river-pilot-repo-urls` map a window holds once its link has delivered
/// every frame in `sent`, when the window read nothing until the last was
/// queued, so the link kept only the newest copy of each it could.
async fn shown(sent: &crate::session_tests::Origins) -> Result<serde_json::Value> {
    use std::sync::Arc;
    use tokio::sync::{broadcast, mpsc};
    let (events, receiver) = broadcast::channel::<Arc<str>>(1024);
    let (out, mut lines) = mpsc::channel::<Arc<str>>(1);
    out.send("held".into()).await?;
    let forwarder = tokio::spawn(crate::link::serve::forward_events(
        receiver,
        out,
        |_: &str| false,
        |line: Arc<str>| wanted(&line, Audience::App).then_some(line),
    ));
    let frames: Vec<String> = sent
        .0
        .lock()
        .iter()
        .map(|(event, payload, from)| {
            serde_json::to_string(&crate::session::Frame::Event {
                event: event.clone(),
                payload: payload.clone(),
                from: from.clone(),
            })
        })
        .collect::<serde_json::Result<_>>()?;
    for frame in frames {
        events.send(frame.into())?;
    }
    while !events.is_empty() {
        tokio::task::yield_now().await;
    }
    drop(events);
    let mut urls = serde_json::Value::Null;
    while let Some(line) = lines.recv().await {
        let mut frame: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
        if frame["event"] == "river-pilot-repo-urls" {
            urls = frame["payload"].take();
        }
    }
    forwarder.await?;
    Ok(urls)
}

/// A window replaces its repository URLs with each map it gets, so the map a
/// daemon sends windows for a change of its own carries its linked peers'
/// threads too. Each thread's URL is the one its owner resolved, as the
/// thread's row names that owner, and a peer is sent only the threads their
/// owner sent, so an older peer never gets a copy of its own back.
#[tokio::test]
async fn windows_get_every_hosts_repository_urls_and_peers_only_their_owners() -> Result<()> {
    use crate::{
        action::Actor,
        session::{Request, handle},
        session_tests::{Origins, catch_up, core_with, link},
    };
    use serde_json::json;
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (from_mac, from_vm) = (
        std::sync::Arc::new(Origins::default()),
        std::sync::Arc::new(Origins::default()),
    );
    let mac = core_with(mac_root.path(), from_mac.clone())?;
    let vm = core_with(vm_root.path(), from_vm.clone())?;
    let (mac_host, vm_host) = (
        mac.state.store.lock().host.clone(),
        vm.state.store.lock().host.clone(),
    );
    let on_mac = create(&mut mac.state.store.lock(), "/Users/me/work")?;
    let on_vm = create(&mut vm.state.store.lock(), "/home/me/work")?;
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    // Each daemon resolved its own workspace and also looked up the path of
    // the other's thread, which on this machine is another repository.
    for (core, key, url) in [
        (
            &mac,
            r#"[null,"/Users/me/work"]"#,
            "https://github.com/o/mac",
        ),
        (
            &mac,
            r#"[null,"/home/me/work"]"#,
            "https://github.com/o/elsewhere",
        ),
        (&vm, r#"[null,"/home/me/work"]"#, "https://github.com/o/vm"),
        (
            &vm,
            r#"[null,"/Users/me/work"]"#,
            "https://github.com/o/elsewhere",
        ),
    ] {
        checked(&core.state.store.lock(), key, Some(url), 0)?;
    }
    let publish = |core: &crate::app::Core| -> Result<()> {
        let urls = core.state.store.lock().repo_urls()?;
        crate::repo_urls::publish(core, urls)
    };
    from_vm.0.lock().clear();
    publish(&vm)?;
    assert_eq!(
        sent_to_peers(&from_vm),
        json!({on_vm.as_str(): "https://github.com/o/vm"})
    );
    from_vm.deliver(&mac, &vm_host)?;
    publish(&mac)?;
    let both = json!({
        on_mac.as_str(): "https://github.com/o/mac",
        on_vm.as_str(): "https://github.com/o/vm",
    });
    assert_eq!(
        shown(&from_mac).await?,
        both,
        "the Mac's own change keeps the VM's thread"
    );
    let own = json!({on_mac.as_str(): "https://github.com/o/mac"});
    assert_eq!(sent_to_peers(&from_mac), own);
    let snapshot = |actor| handle(&mac, actor, Request::Snapshot);
    assert_eq!(snapshot(Actor::User).await?["repoUrls"], both);
    assert_eq!(
        snapshot(Actor::Peer(vm_host.clone())).await?["repoUrls"],
        own
    );

    // An older VM's map holds the Mac's thread too: its own lookup of that
    // path, or a stale copy in a snapshot. The Mac's URL stands, and once its
    // thread's workspace resolves no more, the copy brings none back.
    crate::peers::receive(
        &mac,
        &vm_host,
        "river-pilot-repo-urls",
        &json!({on_vm.as_str(): "https://github.com/o/vm", on_mac.as_str(): "https://github.com/o/stale"}),
    )?;
    assert_eq!(shown(&from_mac).await?, both);
    mac.state.store.lock().conn.execute(
        "UPDATE threads SET body=json_set(body,'$.cwd','/Users/me/scratch') WHERE id=?1",
        [&on_mac],
    )?;
    publish(&mac)?;
    assert_eq!(
        shown(&from_mac).await?,
        json!({on_vm.as_str(): "https://github.com/o/vm"})
    );

    // A URL that arrives before its thread's row still shows.
    let later = create(&mut vm.state.store.lock(), "/home/me/later")?;
    checked(
        &vm.state.store.lock(),
        r#"[null,"/home/me/later"]"#,
        Some("https://github.com/o/later"),
        0,
    )?;
    publish(&vm)?;
    from_vm.deliver(&mac, &vm_host)?;
    assert_eq!(
        shown(&from_mac).await?[later.as_str()],
        "https://github.com/o/later"
    );

    // The VM's thread taken in as the Mac's own, as an import that replaces
    // a replica does: the Mac's URL is now the owner's.
    mac.state.store.lock().conn.execute(
        "UPDATE threads SET body=json_set(body,'$.host',?2) WHERE id=?1",
        [&on_vm, &mac_host],
    )?;
    publish(&mac)?;
    assert_eq!(
        shown(&from_mac).await?[on_vm.as_str()],
        "https://github.com/o/elsewhere"
    );
    Ok(())
}

/// Records the repository URL maps sent to windows. Once `held`, the next
/// one waits, after its map is made, until another goes out or a moment
/// passes.
#[derive(Default)]
struct Gate {
    held: std::sync::atomic::AtomicBool,
    made: parking_lot::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    sent: parking_lot::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    maps: parking_lot::Mutex<Vec<serde_json::Value>>,
}

impl crate::app::Events for Gate {
    fn emit(&self, _: &str, _: serde_json::Value) -> Result<()> {
        Ok(())
    }

    fn emit_from(&self, _: &str, name: &str, payload: serde_json::Value) -> Result<()> {
        if name != "river-pilot-repo-urls" {
            return Ok(());
        }
        let made = self.made.lock().take();
        if self.held.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let sent = self.sent.lock().take();
            if let Some(made) = made {
                made.send(())?;
            }
            if let Some(sent) = sent {
                sent.recv_timeout(std::time::Duration::from_secs(1)).ok();
            }
            self.maps.lock().push(payload);
        } else {
            // Recorded before the held one hears it went, as a window gets it.
            self.maps.lock().push(payload);
            if let Some(made) = made {
                made.send(()).ok();
            }
        }
        Ok(())
    }
}

/// A change of this daemon's own makes a map for windows from the VM's map
/// as it stands, and the VM's newer map arrives before that one goes out:
/// the window still ends with the VM's newer URL.
#[tokio::test]
async fn a_window_map_made_before_a_peers_newer_one_never_goes_out_after_it() -> Result<()> {
    use crate::session_tests::{core_with, link};
    use serde_json::json;
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let gate = std::sync::Arc::new(Gate::default());
    let mac = core_with(mac_root.path(), gate.clone())?;
    let vm = core_with(vm_root.path(), std::sync::Arc::new(Gate::default()))?;
    let vm_host = vm.state.store.lock().host.clone();
    link(&mac, &vm)?;
    let vm_map = |version: &str| json!({"on-vm": format!("https://github.com/o/vm-{version}")});
    crate::peers::receive(&mac, &vm_host, "river-pilot-repo-urls", &vm_map("old"))?;
    create(&mut mac.state.store.lock(), "/Users/me/work")?;
    checked(
        &mac.state.store.lock(),
        r#"[null,"/Users/me/work"]"#,
        Some("https://github.com/o/mac"),
        0,
    )?;
    let urls = mac.state.store.lock().repo_urls()?;
    let (made, made_rx) = std::sync::mpsc::channel();
    let (sent, sent_rx) = std::sync::mpsc::channel();
    // The gate's own map goes out first; the VM's tells the held one it went.
    *gate.made.lock() = Some(made);
    *gate.sent.lock() = Some(sent_rx);
    gate.held.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::scope(|threads| -> Result<()> {
        let ours = threads.spawn(|| crate::repo_urls::publish(&mac, urls));
        made_rx.recv_timeout(std::time::Duration::from_secs(10))?;
        *gate.made.lock() = Some(sent);
        crate::peers::receive(&mac, &vm_host, "river-pilot-repo-urls", &vm_map("new"))?;
        ours.join().expect("publishing panicked")
    })?;
    assert_eq!(
        gate.maps.lock().last().map(|urls| urls["on-vm"].clone()),
        Some(vm_map("new")["on-vm"].clone())
    );
    Ok(())
}

#[tokio::test]
async fn lookup_via_git_remote_resolves_github_origin_without_gh() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let run_git = |args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    run_git(&["init", "-q"])?;
    for (remote, expected) in [
        (
            "https://github.com/acme/widget.git",
            "https://github.com/acme/widget",
        ),
        (
            "git@github.com:acme/widget.git",
            "https://github.com/acme/widget",
        ),
        (
            "ssh://git@github.com/acme/widget",
            "https://github.com/acme/widget",
        ),
    ] {
        let _ = std::process::Command::new("git")
            .args(["remote", "remove", "origin"])
            .current_dir(dir.path())
            .status();
        run_git(&["remote", "add", "origin", remote])?;
        let found = crate::repo_urls::lookup_via_git_remote(
            &crate::credentials::Operation::new(),
            dir.path().to_str().unwrap(),
        )
        .await?;
        assert_eq!(found, expected, "remote={remote}");
    }
    Ok(())
}

#[tokio::test]
async fn lookup_prefers_local_git_remote_and_respects_quota_pause_on_fallback() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    let dir = tempfile::tempdir()?;
    let run_git = |args: &[&str]| -> Result<()> {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
        Ok(())
    };
    run_git(&["init", "-q"])?;
    run_git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/widget.git",
    ])?;

    let cache = crate::repo_urls::CanonicalCache::default();
    let gh_calls = Arc::new(AtomicUsize::new(0));
    let paused = Arc::new(AtomicBool::new(false));

    // A standard GitHub origin remote canonicalizes once per distinct remote URL
    // and reuses the canonical cache on subsequent lookups without invoking `gh`.
    for _ in 0..3 {
        let calls = gh_calls.clone();
        let is_paused = paused.clone();
        let url = crate::repo_urls::lookup_with_for_test(
            dir.path().to_str().unwrap(),
            None,
            &cache,
            move || is_paused.load(Ordering::SeqCst),
            |_, slug| {
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    let slug = slug.expect("local remote lookup passes owner/repo slug");
                    Ok(format!(r#"{{"url":"https://github.com/{slug}"}}"#))
                }
            },
        )
        .await?;
        assert_eq!(url, "https://github.com/acme/widget");
    }
    assert_eq!(
        gh_calls.load(Ordering::SeqCst),
        1,
        "repeated lookups of the same remote must reuse the canonical cache"
    );

    // Without a GitHub origin (e.g. only an upstream remote), fallback uses gh
    // when quota is available and skips gh when quota is paused.
    run_git(&["remote", "remove", "origin"])?;
    paused.store(true, Ordering::SeqCst);
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let paused_err = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/from-gh"}"#.to_owned()) }
        },
    )
    .await
    .expect_err("quota pause must skip the gh repo view fallback");
    assert!(
        format!("{paused_err:#}").contains("quota is low"),
        "unexpected error: {paused_err:#}"
    );
    assert_eq!(gh_calls.load(Ordering::SeqCst), 1);

    paused.store(false, Ordering::SeqCst);
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let fallback_url = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, slug| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert!(slug.is_none());
            async { Ok(r#"{"url":"https://github.com/acme/from-gh"}"#.to_owned()) }
        },
    )
    .await?;
    assert_eq!(fallback_url, "https://github.com/acme/from-gh");
    assert_eq!(gh_calls.load(Ordering::SeqCst), 2);

    // Without `gh-resolved`, match `gh`'s implicit precedence:
    // `upstream` > `github` > `origin`, all resolved locally (even while quota is paused!).
    paused.store(true, Ordering::SeqCst);
    run_git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/contributor/widget.git",
    ])?;
    run_git(&[
        "remote",
        "add",
        "github",
        "https://github.com/mirror/widget.git",
    ])?;
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let github_url = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/from-gh"}"#.to_owned()) }
        },
    )
    .await?;
    assert_eq!(github_url, "https://github.com/mirror/widget");
    assert_eq!(gh_calls.load(Ordering::SeqCst), 2);

    run_git(&[
        "remote",
        "add",
        "upstream",
        "https://github.com/acme/widget.git",
    ])?;
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let implicit_upstream_url = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/from-gh"}"#.to_owned()) }
        },
    )
    .await?;
    assert_eq!(implicit_upstream_url, "https://github.com/acme/widget");
    assert_eq!(gh_calls.load(Ordering::SeqCst), 2);

    // Explicit `gh repo set-default` (`remote.origin.gh-resolved=base`)
    // overrides implicit precedence locally without invoking `gh`.
    run_git(&["config", "remote.origin.gh-resolved", "base"])?;
    run_git(&["config", "remote.upstream.gh-resolved", "other"])?;
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let explicit_origin_url = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/from-gh"}"#.to_owned()) }
        },
    )
    .await?;
    assert_eq!(explicit_origin_url, "https://github.com/contributor/widget");
    assert_eq!(gh_calls.load(Ordering::SeqCst), 2);

    // Explicit `remote.upstream.gh-resolved=base` also resolves locally (and hits cache).
    run_git(&["config", "remote.origin.gh-resolved", "other"])?;
    run_git(&["config", "remote.upstream.gh-resolved", "base"])?;
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let upstream_url = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/from-gh"}"#.to_owned()) }
        },
    )
    .await?;
    assert_eq!(upstream_url, "https://github.com/acme/widget");
    assert_eq!(gh_calls.load(Ordering::SeqCst), 2);

    // A non-`base` gh-resolved override falls back to the quota-gated gh path.
    run_git(&["config", "remote.upstream.gh-resolved", "acme/renamed"])?;
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let paused_override_err = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/renamed"}"#.to_owned()) }
        },
    )
    .await
    .expect_err("quota pause must gate gh fallback for non-base gh-resolved");
    assert!(format!("{paused_override_err:#}").contains("quota is low"));
    assert_eq!(gh_calls.load(Ordering::SeqCst), 2);

    paused.store(false, Ordering::SeqCst);
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let override_url = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/renamed"}"#.to_owned()) }
        },
    )
    .await?;
    assert_eq!(override_url, "https://github.com/acme/renamed");
    assert_eq!(gh_calls.load(Ordering::SeqCst), 3);

    // An alternate-SSH higher-priority remote (`upstream`) that the local parser
    // cannot resolve must defer to the quota-gated `gh` fallback instead of
    // silently falling through to `origin`.
    run_git(&["config", "--unset-all", "remote.origin.gh-resolved"])?;
    run_git(&["config", "--unset-all", "remote.upstream.gh-resolved"])?;
    run_git(&[
        "remote",
        "set-url",
        "upstream",
        "ssh://git@ssh.github.com:443/acme/widget.git",
    ])?;
    paused.store(true, Ordering::SeqCst);
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let paused_alt_err = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/widget"}"#.to_owned()) }
        },
    )
    .await
    .expect_err("quota pause must refuse instead of substituting origin");
    assert!(format!("{paused_alt_err:#}").contains("quota is low"));
    assert_eq!(gh_calls.load(Ordering::SeqCst), 3);

    paused.store(false, Ordering::SeqCst);
    let calls = gh_calls.clone();
    let is_paused = paused.clone();
    let alt_url = crate::repo_urls::lookup_with_for_test(
        dir.path().to_str().unwrap(),
        None,
        &cache,
        move || is_paused.load(Ordering::SeqCst),
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(r#"{"url":"https://github.com/acme/widget"}"#.to_owned()) }
        },
    )
    .await?;
    assert_eq!(alt_url, "https://github.com/acme/widget");
    assert_eq!(gh_calls.load(Ordering::SeqCst), 4);
    Ok(())
}

#[tokio::test]
async fn transferred_repository_preserves_canonical_url_and_pr_references() -> Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let wt1 = tempfile::tempdir()?;
    let wt2 = tempfile::tempdir()?;
    for dir in [wt1.path(), wt2.path()] {
        for args in [
            &["init", "-q"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/old/widget.git",
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .status()?;
            anyhow::ensure!(status.success(), "git {args:?} failed");
        }
    }

    let cache = crate::repo_urls::CanonicalCache::default();
    let gh_calls = Arc::new(AtomicUsize::new(0));

    // Worktree 1 canonicalizes `old/widget` -> `new/widget` via a single `gh` call;
    // worktree 2 sharing the same stale remote gets the canonical URL from the cache
    // without calling `gh` again.
    for dir in [wt1.path(), wt2.path()] {
        let calls = gh_calls.clone();
        let url = crate::repo_urls::lookup_with_for_test(
            dir.to_str().unwrap(),
            None,
            &cache,
            || false,
            |_, slug| {
                calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(slug.as_deref(), Some("old/widget"));
                async { Ok(r#"{"url":"https://github.com/new/widget"}"#.to_owned()) }
            },
        )
        .await?;
        assert_eq!(url, "https://github.com/new/widget");
    }
    assert_eq!(
        gh_calls.load(Ordering::SeqCst),
        1,
        "multiple worktrees of one transferred repo must canonicalize with one gh call"
    );

    // After a restart (empty canonical cache) while quota is paused or `gh` fails,
    // an existing cached canonical URL (both pre-upgrade `remote_url: None` and
    // matching `remote_url: Some("https://github.com/old/widget")`) must be preserved
    // rather than overwritten with the stale remote URL.
    for prior in [
        crate::repo_urls::CachedRepo {
            url: Some("https://github.com/new/widget".into()),
            remote_url: None,
        },
        crate::repo_urls::CachedRepo {
            url: Some("https://github.com/new/widget".into()),
            remote_url: Some("https://github.com/old/widget".into()),
        },
    ] {
        let fresh_cache = crate::repo_urls::CanonicalCache::default();
        let calls = gh_calls.clone();
        let preserved = crate::repo_urls::lookup_with_for_test(
            wt1.path().to_str().unwrap(),
            Some(&prior),
            &fresh_cache,
            || true,
            |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { anyhow::bail!("must not call gh while paused") }
            },
        )
        .await?;
        assert_eq!(preserved, "https://github.com/new/widget");
        assert_eq!(gh_calls.load(Ordering::SeqCst), 1);

        // With an attached `new/widget` PR, `widget#123` stays unambiguous in `pr_report`.
        let known = crate::pr_report::Known {
            workspace: Some(preserved),
            prs: crate::pr_report::PrContext::Known(vec![
                "https://github.com/new/widget/pull/1".into(),
            ]),
            listed: None,
        };
        assert_eq!(
            crate::pr_report::mentions("See widget#123.", &known),
            vec!["https://github.com/new/widget/pull/123"]
        );
    }

    // If the workspace's local remote genuinely changes to a different repository
    // while quota is paused, update to the new remote instead of keeping the old URL.
    let status = std::process::Command::new("git")
        .args([
            "remote",
            "set-url",
            "origin",
            "https://github.com/acme/other.git",
        ])
        .current_dir(wt1.path())
        .status()?;
    anyhow::ensure!(status.success());
    let fresh_cache = crate::repo_urls::CanonicalCache::default();
    let switched = crate::repo_urls::lookup_with_for_test(
        wt1.path().to_str().unwrap(),
        Some(&crate::repo_urls::CachedRepo {
            url: Some("https://github.com/new/widget".into()),
            remote_url: Some("https://github.com/old/widget".into()),
        }),
        &fresh_cache,
        || true,
        |_, _| async { anyhow::bail!("must not call gh while paused") },
    )
    .await?;
    assert_eq!(switched, "https://github.com/acme/other");
    Ok(())
}

#[test]
fn sweep_skips_replicas_deleted_threads_and_resolved_retired_workspaces() -> Result<()> {
    let root = tempfile::tempdir()?;
    let peer_root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let mut peer = Store::open(peer_root.path())?;

    let active = create(&mut store, "/work/active")?;
    let retired_resolved = create(&mut store, "/work/retired-resolved")?;
    let retired_new = create(&mut store, "/work/retired-new")?;
    let deleted = create(&mut store, "/work/deleted")?;
    let shared_retired = create(&mut store, "/work/shared")?;
    let _shared_active = create(&mut store, "/work/shared")?;
    let replica = create(&mut peer, "/Users/peer/work")?;

    for id in [&retired_resolved, &retired_new, &shared_retired] {
        store.conn.execute(
            "UPDATE threads SET body = json_set(body, '$.placement', 'retired') WHERE id = ?1",
            params![id],
        )?;
    }
    store.mark_deleted(&deleted)?;
    store.replica_put_thread(&peer.thread(&replica)?)?;

    // Age previously resolved workspaces past the 5-minute TTL.
    checked(
        &store,
        r#"[null,"/work/active"]"#,
        Some("https://github.com/o/a"),
        10,
    )?;
    checked(
        &store,
        r#"[null,"/work/retired-resolved"]"#,
        Some("https://github.com/o/r"),
        10,
    )?;
    checked(
        &store,
        r#"[null,"/work/shared"]"#,
        Some("https://github.com/o/s"),
        10,
    )?;

    let mut stale = store.claim_stale_repos(None)?;
    stale.sort();
    assert_eq!(
        stale,
        ["/work/active", "/work/retired-new", "/work/shared"],
        "periodic sweep claims stale active/shared workspaces and unresolved retired ones, skipping replicas, deleted threads, and already-resolved retired-only workspaces"
    );

    // An interrupted claim (no URL recorded yet) on `/work/retired-new` is retried
    // once the 5-minute TTL expires instead of being suppressed permanently.
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-6 minutes')) WHERE id=?1",
        [r#"[null,"/work/retired-new"]"#],
    )?;
    assert_eq!(
        store.claim_stale_repos(None)?,
        ["/work/retired-new"],
        "an interrupted retired-only claim must retry after TTL"
    );

    // A failed lookup on `/work/retired-new` backs off (1 failure -> 10m) and retries
    // after backoff expires.
    store.record_repo_lookups(&[(
        "/work/retired-new".into(),
        Err(anyhow::anyhow!("transient failure")),
    )])?;
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-6 minutes')) WHERE id=?1",
        [r#"[null,"/work/retired-new"]"#],
    )?;
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "a failed retired-only lookup respects exponential backoff"
    );
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-11 minutes')) WHERE id=?1",
        [r#"[null,"/work/retired-new"]"#],
    )?;
    assert_eq!(
        store.claim_stale_repos(None)?,
        ["/work/retired-new"],
        "a failed retired-only lookup retries once backoff expires"
    );

    // Once `/work/retired-new` resolves a URL, aging it past 5 minutes does not re-claim it.
    store.record_repo_lookups(&[(
        "/work/retired-new".into(),
        Ok("https://github.com/o/new".into()),
    )])?;
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-60 minutes'))",
        [],
    )?;
    let mut second = store.claim_stale_repos(None)?;
    second.sort();
    assert_eq!(second, ["/work/active", "/work/shared"]);

    // Explicit per-workspace refresh still works for a retired workspace when asked.
    assert_eq!(
        store.claim_stale_repos(Some("/work/retired-resolved"))?,
        ["/work/retired-resolved"]
    );
    // And retired threads' cached URLs stay in `repo_urls()` for UI link resolution.
    let urls = store.repo_urls()?;
    assert_eq!(urls[&active], "https://github.com/o/a");
    assert_eq!(urls[&retired_resolved], "https://github.com/o/r");
    assert_eq!(urls[&retired_new], "https://github.com/o/new");
    Ok(())
}

#[test]
fn unchanged_repo_polls_produce_zero_log_writes_while_changes_replicate() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let log_count = |store: &Store| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT COUNT(*) FROM log WHERE tbl='repo_urls'",
            [],
            |row| row.get(0),
        )?)
    };

    create(&mut store, "/work/stable")?;
    create(&mut store, "/work/dead")?;

    // Initial discovery writes the row once on claim and once on first resolution.
    let mut first = store.claim_stale_repos(None)?;
    first.sort();
    assert_eq!(first, ["/work/dead", "/work/stable"]);
    store.record_repo_lookups(&[
        (
            "/work/stable".into(),
            Ok("https://github.com/o/stable".into()),
        ),
        ("/work/dead".into(), Err(anyhow::anyhow!("directory gone"))),
    ])?;

    // Age `/work/stable` past the 5-minute TTL: claiming and re-recording the
    // exact same URL must produce zero `repo_urls` log rows.
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-10 minutes')) WHERE id=?1",
        [r#"[null,"/work/stable"]"#],
    )?;
    let before_noop = log_count(&store)?;
    assert_eq!(store.claim_stale_repos(None)?, ["/work/stable"]);
    assert_eq!(
        log_count(&store)?,
        before_noop,
        "claiming an already-known workspace must not write to repo_urls/log"
    );
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "in-memory poll state must suppress immediate re-claim"
    );
    store.record_repo_lookups(&[(
        "/work/stable".into(),
        Ok("https://github.com/o/stable".into()),
    )])?;
    assert_eq!(
        log_count(&store)?,
        before_noop,
        "recording an unchanged URL must produce zero repo_urls log rows"
    );
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "in-memory poll state stays fresh after an unchanged lookup"
    );

    // A genuine URL change must persist and write a `log` row immediately.
    store.record_repo_lookups(&[(
        "/work/stable".into(),
        Ok("https://github.com/o/renamed".into()),
    )])?;
    assert_eq!(
        log_count(&store)?,
        before_noop + 1,
        "semantic URL change must persist and replicate immediately"
    );
    assert_eq!(
        store.repo_urls()?.values().next().map(String::as_str),
        Some("https://github.com/o/renamed")
    );

    // Failure backoff persists up to max shift (6) so restarts stay backed off,
    // skips writes for repeated identical errors within the 320-minute window,
    // and refreshes durable retry timing when a capped retry fails after 320m.
    for _ in 0..5 {
        store.record_repo_lookups(&[(
            "/work/dead".into(),
            Err(anyhow::anyhow!("directory gone")),
        )])?;
    }
    let at_max = log_count(&store)?;
    store.record_repo_lookups(&[("/work/dead".into(), Err(anyhow::anyhow!("directory gone")))])?;
    assert_eq!(
        log_count(&store)?,
        at_max,
        "repeated identical failure within the capped backoff window must produce zero log rows"
    );

    // After 320 minutes, the 7th identical failure refreshes durable `checkedAt`
    // so an immediate daemon restart still respects the full 320-minute delay.
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-325 minutes')) WHERE id=?1",
        [r#"[null,"/work/dead"]"#],
    )?;
    let before_seventh_claim = log_count(&store)?;
    assert_eq!(store.claim_stale_repos(None)?, ["/work/dead"]);
    assert_eq!(
        log_count(&store)?,
        before_seventh_claim,
        "claiming a due capped failure must still produce zero log rows"
    );
    store.record_repo_lookups(&[("/work/dead".into(), Err(anyhow::anyhow!("directory gone")))])?;
    assert_eq!(
        log_count(&store)?,
        before_seventh_claim + 1,
        "a capped failure past 320m refreshes persisted checkedAt once"
    );

    // Simulating a restart immediately after the 7th failure must keep the full
    // 320-minute backoff (not due immediately, not due at 319m, due at 321m).
    crate::repo_urls::clear_poll_cache_for_host(&store.host);
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "restart immediately after 7th failure must respect the 320-minute delay"
    );
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-319 minutes')) WHERE id=?1",
        [r#"[null,"/work/dead"]"#],
    )?;
    assert!(
        store.claim_stale_repos(None)?.is_empty(),
        "still backed off at 319 minutes after 7th failure"
    );
    store.conn.execute(
        "UPDATE repo_urls SET body=json_set(body,'$.checkedAt',strftime('%Y-%m-%dT%H:%M:%fZ','now','-321 minutes')) WHERE id=?1",
        [r#"[null,"/work/dead"]"#],
    )?;
    assert_eq!(
        store.claim_stale_repos(None)?,
        ["/work/dead"],
        "due again once 320 minutes have elapsed after 7th failure"
    );
    Ok(())
}
