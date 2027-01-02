use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State, WeakCore},
    config::Config,
    link::Lane,
    model::Status,
    session::{Request, handle},
    stop_all_tests::{locked_store, reopen_with},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

pub(crate) fn core() -> Result<(tempfile::TempDir, Core)> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path())?;
    Ok((root, core))
}

pub(crate) fn core_at(root: &std::path::Path) -> Result<Core> {
    core_with(root, Arc::new(Silent))
}

/// Every event a core emitted, in order.
#[derive(Default)]
struct Recorded(Mutex<Vec<(String, Value)>>);

impl Events for Recorded {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

pub(crate) fn core_with(root: &std::path::Path, events: Arc<dyn Events>) -> Result<Core> {
    let store = locked_store(root)?;
    let state = Arc::new(State::new(
        Install {
            root: root.into(),
            resource_dir: root.into(),
            system_config_dir: root.into(),
            version: "test-build".into(),
        },
        store,
        Config::default(),
        None,
    )?);
    Ok(Core::new(state, events, Arc::new(NoopPlatform)))
}

#[tokio::test]
async fn ping_echoes_the_client_timestamp_with_the_daemon_identity() -> Result<()> {
    let (_root, core) = core()?;
    let answer = handle(
        &core,
        Actor::User,
        Request::Ping {
            sent_at: "2026-11-01T02:00:00Z".into(),
        },
    )
    .await?;
    assert_eq!(answer["sentAt"], "2026-11-01T02:00:00Z");
    assert_eq!(answer["version"], "test-build");
    assert_eq!(answer["host"], json!(core.state.store.lock().host.clone()));
    Ok(())
}

#[cfg(river_pilot_chatgpt_sign_in)]
#[tokio::test]
async fn chatgpt_status_is_readable_through_the_session() -> Result<()> {
    let (_root, core) = core()?;
    let status = handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "chatgpt_status".into(),
            params: json!({}),
        },
    )
    .await?;
    assert_eq!(status["signedIn"], false);
    assert_eq!(status["pending"], false);
    assert!(status.get("ready").is_some());
    Ok(())
}

#[cfg(not(river_pilot_chatgpt_sign_in))]
#[tokio::test]
async fn a_build_without_chatgpt_sign_in_has_no_chatgpt_methods() -> Result<()> {
    let (_root, core) = core()?;
    for method in [
        "chatgpt_status",
        "chatgpt_resets",
        "chatgpt_use_reset",
        "chatgpt_relay_begin",
        "chatgpt_sign_out",
        "chatgpt_retry",
    ] {
        let refused = handle(
            &core,
            Actor::User,
            Request::Backend {
                method: method.into(),
                params: json!({}),
            },
        )
        .await;
        assert!(refused.is_err(), "{method}");
    }
    Ok(())
}

#[tokio::test]
async fn a_window_opens_an_image_through_the_session_and_only_an_image() -> Result<()> {
    let (root, core) = core()?;
    let cwd = root.path().to_string_lossy().into_owned();
    fs_err::write(root.path().join("chart.png"), b"\x89PNG\r\n\x1a\n")?;
    fs_err::write(root.path().join("run.command"), b"\x89PNG\r\n\x1a\n")?;
    let open = |path: &str, host: Option<&str>| {
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "open_image".into(),
                params: json!({"path": path, "cwd": cwd, "host": host}),
            },
        )
    };
    // The image reaches the desktop, which this core does not have.
    let error = format!(
        "{:#}",
        open("chart.png", None).await.expect_err("no desktop")
    );
    assert!(error.contains("No desktop to open"), "{error}");
    assert!(error.contains("chart.png"), "{error}");
    // A file that is not an image never does.
    let error = format!(
        "{:#}",
        open("run.command", None).await.expect_err("refused")
    );
    assert!(error.contains("not named as"), "{error}");
    // Nor a file on another host: nothing on this machine opens it.
    let error = format!(
        "{:#}",
        open("chart.png", Some("f80eac92"))
            .await
            .expect_err("refused")
    );
    assert!(error.contains("no app to open it with"), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_caller_holding_an_image_or_listing_is_not_sent_it_again() -> Result<()> {
    let (root, core) = core()?;
    let cwd = root.path().join("repo");
    fs_err::create_dir(&cwd)?;
    fs_err::write(cwd.join("chart.png"), b"\x89PNG\r\n\x1a\nfirst")?;
    let cwd = cwd.to_string_lossy().into_owned();
    let image = |known: Option<&str>| {
        handle(
            &core,
            Actor::User,
            Request::ReadImage {
                path: "chart.png".into(),
                cwd: cwd.clone(),
                host: None,
                known: known.map(str::to_owned),
            },
        )
    };
    let list = |known: Option<&str>| {
        handle(
            &core,
            Actor::User,
            Request::ListWorkspaceFiles {
                cwd: cwd.clone(),
                host: None,
                known: known.map(str::to_owned),
            },
        )
    };

    let first = image(None).await?;
    let etag = first["etag"].as_str().context("an etag")?.to_owned();
    assert!(first["url"].as_str().is_some(), "{first}");
    let again = image(Some(&etag)).await?;
    assert_eq!(again["unchanged"], true, "{again}");
    assert!(again.get("url").is_none(), "{again}");
    fs_err::write(
        root.path().join("repo/chart.png"),
        b"\x89PNG\r\n\x1a\nsecond",
    )?;
    let changed = image(Some(&etag)).await?;
    assert!(changed["url"].as_str().is_some(), "{changed}");
    assert_ne!(changed["etag"], etag, "{changed}");

    assert_eq!(list(None).await?, json!(["chart.png"]));
    let listed = list(Some("")).await?;
    assert_eq!(listed["paths"], json!(["chart.png"]), "{listed}");
    let etag = listed["etag"].as_str().context("an etag")?.to_owned();
    let again = list(Some(&etag)).await?;
    assert_eq!(again, json!({"etag": etag, "unchanged": true}));
    fs_err::write(root.path().join("repo/notes.md"), "new")?;
    let grown = list(Some(&etag)).await?;
    assert_eq!(grown["paths"], json!(["chart.png", "notes.md"]), "{grown}");

    let resolve_req = Request::ResolveWorkspaceBasenames {
        cwd: cwd.clone(),
        names: vec!["notes.md".into(), "missing.rs".into()],
        host: None,
    };
    assert_eq!(
        resolve_req.requires(),
        Some(crate::link::RESOLVE_WORKSPACE_BASENAMES)
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::RESOLVE_WORKSPACE_BASENAMES));
    assert_eq!(resolve_req.lane(), crate::link::Lane::Data);
    assert!(resolve_req.replay_safe());
    let resolved = handle(&core, Actor::User, resolve_req).await?;
    assert_eq!(resolved, json!({"notes.md": "notes.md"}));
    Ok(())
}

/// Focus is a window's to report. A linked daemon tells it on its link's
/// own line, so a focus call from one is refused and changes nothing:
/// neither the focus this daemon holds alerts by nor the window's own,
/// which it relays to the hosts it dials.
#[tokio::test]
async fn a_linked_daemon_cannot_report_focus_by_call() -> Result<()> {
    use crate::app::Platform as _;
    let root = tempfile::tempdir()?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test-build".into(),
        },
        Store::open(root.path())?,
        Config::default(),
        None,
    )?);
    let window = Arc::new(crate::link::serve::Broadcast::default());
    let core = Core::new(state, window.clone(), window.clone());
    let focus = || Request::Focus {
        focused: true,
        thread: None,
    };
    handle(&core, Actor::Peer("c-host".into()), focus())
        .await
        .expect_err("a linked daemon's focus call is refused");
    assert!(!window.is_focused());
    assert!(!window.own_focused());
    handle(&core, Actor::User, focus()).await?;
    assert!(window.is_focused());
    assert!(window.own_focused());
    Ok(())
}

#[test]
fn calls_the_user_waits_on_travel_on_control_and_large_replies_on_data() {
    let interactive = [
        Request::Ping {
            sent_at: String::new(),
        },
        Request::Focus {
            focused: true,
            thread: None,
        },
        Request::Act {
            action: crate::action::Action::SelectThread { id: None },
        },
    ];
    for request in interactive {
        assert_eq!(request.lane(), Lane::Control, "{}", request.name());
    }
    let bulk = [
        Request::Snapshot,
        Request::TranscriptPage {
            thread_id: "t".into(),
            before: None,
            allow_stale: false,
            lean: false,
        },
        Request::ReadDocument {
            host: None,
            path: "README.md".into(),
            cwd: "/tmp".into(),
        },
        Request::Backend {
            method: "search_threads".into(),
            params: json!({}),
        },
        // A model named without its provider may list every provider.
        Request::Backend {
            method: "model_route".into(),
            params: json!({}),
        },
    ];
    for request in bulk {
        assert_eq!(request.lane(), Lane::Data, "{}", request.name());
    }
}

#[test]
fn an_older_daemon_rejects_ping_as_a_malformed_call_rather_than_crashing() {
    // The wire shape a client sends; an older daemon's `Request` has no
    // `ping` variant, so it answers "malformed session call" and the client
    // falls back to session-level liveness. The new daemon parses it.
    let line = r#"{"id":7,"request":"ping","sentAt":"now"}"#;
    let call: crate::session::Call = serde_json::from_str(line).unwrap();
    assert_eq!(call.id, 7);
    assert!(matches!(call.request, Request::Ping { .. }));
}

#[tokio::test]
async fn an_older_daemon_answers_ping_with_an_error_reply_and_keeps_serving() -> Result<()> {
    // An older daemon's `Request` has no `ping`, so the call does not parse;
    // the daemon answers a malformed-call reply carrying the call's id and
    // keeps serving. The client-side contract: the reply has the id, the
    // error names the problem, and the next call is answered normally.
    #[derive(Debug, serde::Deserialize)]
    #[serde(tag = "request", rename_all = "snake_case")]
    #[allow(dead_code)]
    enum Older {
        Snapshot,
        Focus { focused: bool },
    }
    let line = r#"{"id":41,"request":"ping","sentAt":"now"}"#;
    let error = serde_json::from_str::<Older>(line).expect_err("an older daemon cannot parse ping");
    let frame = crate::session::Frame::Reply {
        id: serde_json::from_str::<Value>(line)?["id"]
            .as_u64()
            .unwrap_or(0),
        ok: None,
        error: Some(format!("malformed session call: {error}")),
    };
    let decoded: crate::session::Frame = serde_json::from_str(&serde_json::to_string(&frame)?)?;
    match decoded {
        crate::session::Frame::Reply { id, ok, error } => {
            assert_eq!(id, 41);
            assert!(ok.is_none());
            assert!(error.unwrap_or_default().contains("malformed session call"));
        }
        other => panic!("unexpected frame {other:?}"),
    }
    let (_root, core) = core()?;
    let answer = handle(
        &core,
        Actor::User,
        Request::Focus {
            focused: true,
            thread: None,
        },
    )
    .await?;
    assert_eq!(answer, Value::Null);
    Ok(())
}

struct CreatedThreadSession {
    thread: Value,
}

impl crate::peers::Session for CreatedThreadSession {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            match request {
                Request::Workflow { operation, .. } if operation == "create" => {
                    Ok(self.thread.clone())
                }
                Request::ItemsSince { .. } => {
                    tokio::time::sleep(Duration::from_secs(31)).await;
                    Ok(json!({"items": []}))
                }
                _ => anyhow::bail!("unexpected request"),
            }
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected"})
    }
}

#[tokio::test]
async fn a_remote_create_reply_registers_ownership_before_live_events_arrive() -> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "11111111-1111-4111-8111-111111111111";
    let thread = remote.state.store.lock().create(
        id,
        "Remote",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let peer = Arc::new(crate::peers::Peer::new(
        thread.host.clone(),
        "remote".into(),
        Arc::new(CreatedThreadSession {
            thread: json!(thread),
        }),
    ));
    core.state.peers.register(peer.clone())?;
    assert!(!peer.synced());
    let answer = handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: id.into(),
            operation: "create".into(),
            input: Some(json!({"host": "remote"})),
        },
    )
    .await?;
    assert_eq!(answer["id"], id);
    assert_eq!(
        crate::peers::owner(&core, id),
        crate::peers::Owner::Peer(thread.host)
    );
    handle(
        &core,
        Actor::User,
        Request::Act {
            action: crate::action::Action::SaveDraft {
                id: id.into(),
                draft: Some("draft".into()),
                scroll: None,
                scroll_anchor: None,
            },
        },
    )
    .await?;
    assert_eq!(core.state.store.lock().thread(id)?.draft, "draft");
    Ok(())
}

/// A linked host's thread that needs you is listed under that filter: its
/// needs are the host's, merged in after the local sidebar.
#[tokio::test]
async fn the_needs_human_filter_lists_a_linked_hosts_threads() -> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let workspace = crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let waiting = "33333333-3333-4333-8333-333333333333";
    let idle = "44444444-4444-4444-8444-444444444444";
    for id in [waiting, idle] {
        let thread = remote
            .state
            .store
            .lock()
            .create(id, "Remote", workspace.clone())?;
        core.state.store.lock().replica_put_thread(&thread)?;
    }
    let host = remote.state.store.lock().host.clone();
    let peer = Arc::new(crate::peers::Peer::new(
        host,
        "remote".into(),
        Arc::new(CreatedThreadSession { thread: json!({}) }),
    ));
    *peer.needs_human.lock() =
        json!([{"id": "pick", "kind": "decision", "title": "Pick", "threadId": waiting}]);
    core.state.peers.register(peer)?;
    let listed = |state: Value| -> Vec<Value> {
        state["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|thread| thread["id"].clone())
            .collect()
    };
    let state = |needs: bool| Request::Backend {
        method: "state".into(),
        params: json!({"filter": {"needsHuman": needs}}),
    };
    let needing = handle(&core, Actor::User, state(true)).await?;
    assert_eq!(listed(needing.clone()), [json!(waiting)]);
    assert_eq!(needing["needsHuman"][0]["id"], "pick");
    let rest = handle(&core, Actor::User, state(false)).await?;
    assert_eq!(listed(rest), [json!(idle)]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_thread_created_on_a_peer_reads_its_transcript_while_a_catch_up_holds_the_link()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "22222222-2222-4222-8222-222222222222";
    let created = crate::workflow::execute(
        &remote,
        id,
        "create",
        json!({"title": "Remote", "cwd": remote_root.path().to_string_lossy()}),
        false,
    )
    .await?;
    assert_eq!(created[crate::peers::NEW_THREAD], true);
    assert_eq!(
        remote.state.store.lock().transcript_page(id, None)?["items"],
        json!([]),
        "a create that makes the thread answers before it has items"
    );
    let peer = Arc::new(crate::peers::Peer::new(
        created["host"].as_str().unwrap().to_owned(),
        "remote".into(),
        Arc::new(CreatedThreadSession { thread: created }),
    ));
    core.state.peers.register(peer.clone())?;
    let catch_up = peer.syncing.lock().await;
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: id.into(),
            operation: "create".into(),
            input: Some(json!({"host": "remote"})),
        },
    )
    .await?;
    let page = tokio::time::timeout(
        Duration::from_secs(5),
        handle(
            &core,
            Actor::User,
            Request::TranscriptPage {
                thread_id: id.into(),
                before: None,
                allow_stale: false,
                lean: false,
            },
        ),
    )
    .await
    .expect("the new thread's transcript waited on the peer's catch-up")?;
    assert_eq!(page["items"], json!([]));
    drop(catch_up);
    let item = json!({"id": "first", "threadId": id, "kind": "user", "state": "complete", "text": "first message", "seq": 1});
    crate::replica::apply(
        &core,
        peer.host.as_str(),
        "river-pilot-event",
        &json!({"kind": "item", "threadId": id, "item": item}),
    )?;
    let page = handle(
        &core,
        Actor::User,
        Request::TranscriptPage {
            thread_id: id.into(),
            before: None,
            allow_stale: false,
            lean: false,
        },
    )
    .await?;
    assert_eq!(page["items"][0]["text"], "first message");
    Ok(())
}

/// A peer that answers a transcript fetch with one item at once.
struct CompletingSession {
    thread: Value,
}

impl crate::peers::Session for CompletingSession {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            match request {
                Request::Workflow { operation, .. } if operation == "create" => {
                    Ok(self.thread.clone())
                }
                Request::ItemsSince { thread_id, .. } => {
                    Ok(json!({"threadId": thread_id, "items": [
                        {"id": "retired-ask", "threadId": thread_id, "kind": "user", "state": "complete", "text": "please prepare the summary", "seq": 7}
                    ]}))
                }
                _ => anyhow::bail!("unexpected request"),
            }
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected"})
    }
}

#[tokio::test]
async fn an_agents_read_thread_completes_a_replica_never_brought_current() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "44444444-4444-4444-8444-444444444444";
    let created = crate::workflow::execute(
        &remote,
        id,
        "create",
        json!({"title": "Remote", "cwd": remote_root.path().to_string_lossy()}),
        false,
    )
    .await?;
    let peer = Arc::new(crate::peers::Peer::new(
        created["host"].as_str().unwrap().to_owned(),
        "remote".into(),
        Arc::new(CompletingSession { thread: created }),
    ));
    core.state.peers.register(peer)?;
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: id.into(),
            operation: "create".into(),
            input: Some(json!({"host": "remote"})),
        },
    )
    .await?;
    // The replica exists but was never brought current, as a thread
    // retired while this host was away is after a reconnect.
    core.state.store.lock().replica_clear_complete(id)?;
    assert!(!core.state.store.lock().replica_complete(id)?);

    let reader = "55555555-5555-4555-8555-555555555555";
    core.state.store.lock().create(
        reader,
        "Assistant",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    core.state
        .store
        .lock()
        .event(&json!({"kind": "status", "threadId": reader, "status": "running", "turn": true}))?;
    let page = crate::workflow::execute(
        &core,
        reader,
        "details",
        json!({"id": id, "view": "transcript"}),
        true,
    )
    .await?;
    assert!(
        core.state.store.lock().replica_complete(id)?,
        "an agent's read completes the replica first"
    );
    let texts: Vec<&str> = page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect();
    assert_eq!(texts, ["please prepare the summary"], "{page}");
    Ok(())
}

#[tokio::test]
async fn a_replayed_create_keeps_fetching_the_peer_threads_history() -> Result<()> {
    let (remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "33333333-3333-4333-8333-333333333333";
    let input = json!({"title": "Remote", "cwd": remote_root.path().to_string_lossy()});
    crate::workflow::execute(&remote, id, "create", input.clone(), false).await?;
    let replayed = crate::workflow::execute(&remote, id, "create", input, false).await?;
    assert!(
        replayed.get(crate::peers::NEW_THREAD).is_none(),
        "a replayed create may answer with a thread that already has items"
    );
    let peer = Arc::new(crate::peers::Peer::new(
        replayed["host"].as_str().unwrap().to_owned(),
        "remote".into(),
        Arc::new(CreatedThreadSession { thread: replayed }),
    ));
    core.state.peers.register(peer)?;
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: id.into(),
            operation: "create".into(),
            input: Some(json!({"host": "remote"})),
        },
    )
    .await?;
    assert!(!core.state.store.lock().replica_complete(id)?);
    Ok(())
}

/// A linked daemon that answers what it is sent as the daemon `core` would
/// answer the hub `hub`.
struct LinkedSession {
    core: Core,
    hub: String,
}

impl crate::peers::Session for LinkedSession {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(handle(&self.core, Actor::Peer(self.hub.clone()), request))
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected"})
    }
}

#[tokio::test]
async fn a_thread_the_user_starts_on_a_linked_host_runs_on_their_model() -> Result<()> {
    let (remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let hub = core.state.store.lock().host.clone();
    let peer = Arc::new(crate::peers::Peer::new(
        remote.state.store.lock().host.clone(),
        "remote".into(),
        Arc::new(LinkedSession {
            core: remote.clone(),
            hub,
        }),
    ));
    core.state.peers.register(peer)?;
    let cwd = remote_root.path().to_string_lossy();
    let mine = "66666666-6666-4666-8666-666666666666";
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: mine.into(),
            operation: "create".into(),
            input: Some(json!({"title": "Mine", "cwd": cwd, "host": "remote"})),
        },
    )
    .await?;
    let spawned = "77777777-7777-4777-8777-777777777777";
    crate::workflow::execute(
        &remote,
        spawned,
        "create",
        json!({"title": "Review", "cwd": cwd, "creator": mine}),
        false,
    )
    .await?;
    let own_thread = "88888888-8888-4888-8888-888888888888";
    crate::workflow::execute(
        &remote,
        own_thread,
        "create",
        json!({"title": "Memory", "cwd": cwd}),
        false,
    )
    .await?;
    let store = remote.state.store.lock();
    assert!(
        store.thread(mine)?.user_model_at.is_some(),
        "a create from the user's window on another computer is theirs"
    );
    assert_eq!(
        store.thread(spawned)?.user_model_at,
        None,
        "an agent's spawn"
    );
    assert_eq!(
        store.thread(own_thread)?.user_model_at,
        None,
        "River Pilot's own thread"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_transcript_transfer_can_finish_after_the_interactive_deadline() -> Result<()> {
    let peer = crate::peers::Peer::new(
        "remote".into(),
        "remote".into(),
        Arc::new(CreatedThreadSession {
            thread: Value::Null,
        }),
    );
    let answer = peer
        .call(Request::ItemsSince {
            thread_id: "thread".into(),
            after_seq: 0,
            refresh: Vec::new(),
            gone_after: None,
            confirm: Vec::new(),
            limit_bytes: None,
            changed: false,
        })
        .await?;
    assert_eq!(answer["items"], json!([]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn items_since_reads_without_the_store_write_lock() -> Result<()> {
    let (_root, core) = core()?;
    let id = "11111111-1111-4111-8111-111111111111";
    core.state.store.lock().create(
        id,
        "Owner",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let writing = core.state.store.lock();
    let answer = tokio::time::timeout(
        Duration::from_secs(5),
        handle(
            &core,
            Actor::User,
            Request::ItemsSince {
                thread_id: id.into(),
                after_seq: 0,
                refresh: Vec::new(),
                gone_after: None,
                confirm: Vec::new(),
                limit_bytes: None,
                changed: false,
            },
        ),
    )
    .await??;
    drop(writing);
    assert_eq!(answer["threadId"], id);
    Ok(())
}

#[derive(Default)]
struct RecordedEvents(Mutex<Vec<(String, Value)>>);

impl Events for RecordedEvents {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

#[tokio::test]
async fn snapshot_publishes_warps_before_transcript_catch_up() -> Result<()> {
    let (_root, original) = core()?;
    let events = Arc::new(RecordedEvents::default());
    let core = Core::new(
        original.state.clone(),
        events.clone(),
        Arc::new(NoopPlatform),
    );
    let warp = json!({"id": "remote-warp", "name": "Remote work", "color": 2});
    crate::replica::apply_snapshot(&core, "remote", &json!({"threads": [], "warps": [warp]}))?;
    let emitted = events.0.lock();
    let warps = emitted
        .iter()
        .find(|(name, _)| name == "river-pilot-warps")
        .expect("warps emitted with snapshot");
    assert_eq!(warps.1[0]["id"], "remote-warp");
    Ok(())
}

/// Catching a thread up puts its items in the store and nothing on the
/// app link: the resync that shows them comes once, when the whole sync
/// is done, not once per thread.
#[tokio::test]
async fn bulk_replica_catch_up_preserves_items_without_overflowing_the_app_link() -> Result<()> {
    let (_root, original) = core()?;
    let events = Arc::new(crate::link::serve::Broadcast::default());
    let mut receiver = events.subscribe();
    let core = Core::new(original.state.clone(), events, Arc::new(NoopPlatform));
    let mut thread = core.state.store.lock().new_thread(
        "11111111-1111-4111-8111-111111111111",
        "Remote",
        &crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    thread.host = "remote".into();
    core.state.store.lock().replica_put_thread(&thread)?;
    let count = crate::link::serve::BROADCAST_CAPACITY + 1;
    let items: Vec<Value> = (1..=count)
        .map(|seq| {
            json!({
                "id": seq.to_string(), "seq": seq, "threadId": thread.id,
                "kind": "assistant", "state": "complete", "text": "content"
            })
        })
        .collect();
    let applied = crate::replica::apply_items(
        &core,
        "remote",
        &json!({
            "threadId": thread.id, "items": items
        }),
        &crate::replica::CatchUp::default(),
    )?;
    assert_eq!(applied, count);
    assert!(
        receiver.try_recv().is_err(),
        "catching one thread up emits nothing"
    );
    let rows = core
        .state
        .store
        .lock()
        .items_since(&thread.id, 0, &[], None, &[], false)?;
    assert_eq!(rows["items"].as_array().unwrap().len(), count);
    Ok(())
}

struct TwoThreadsSession {
    threads: Vec<Value>,
    deleted: Option<&'static str>,
}

impl crate::peers::Session for TwoThreadsSession {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            match request {
                Request::Snapshot => Ok(json!({"threads": self.threads, "warps": []})),
                Request::ItemsSince { thread_id, .. }
                    if Some(thread_id.as_str()) == self.deleted =>
                {
                    Ok(json!({"threadId": thread_id, "missing": true, "items": []}))
                }
                Request::ItemsSince { thread_id, .. } => Ok(json!({
                    "threadId": thread_id,
                    "items": [{
                        "id": format!("{thread_id}-1"), "seq": 1, "threadId": thread_id,
                        "kind": "assistant", "state": "complete", "text": "content"
                    }]
                })),
                _ => anyhow::bail!("unexpected request"),
            }
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected"})
    }
}

#[tokio::test]
async fn a_sync_of_many_threads_resyncs_the_app_once() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (_remote_root, remote) = core()?;
    let (_root, original) = core()?;
    let events = Arc::new(RecordedEvents::default());
    let core = Core::new(
        original.state.clone(),
        events.clone(),
        Arc::new(NoopPlatform),
    );
    let workspace = crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let mut threads = Vec::new();
    for id in [
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
    ] {
        let mut thread = remote
            .state
            .store
            .lock()
            .create(id, "Remote", workspace.clone())?;
        thread.host = "remote".into();
        threads.push(json!(thread));
    }
    let peer = Arc::new(crate::peers::Peer::new(
        "remote".into(),
        "remote".into(),
        Arc::new(TwoThreadsSession {
            threads,
            deleted: None,
        }),
    ));
    core.state.peers.register(peer.clone())?;
    let generation = peer.generation.load(std::sync::atomic::Ordering::Relaxed);
    crate::peers::sync(&core, &peer, generation).await?;
    let emitted = events.0.lock();
    let resyncs = emitted
        .iter()
        .filter(|(name, _)| name == crate::session::RESYNC)
        .count();
    assert_eq!(resyncs, 1, "{emitted:?}");
    for id in [
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
    ] {
        let rows = core
            .state
            .store
            .lock()
            .items_since(id, 0, &[], None, &[], false)?;
        assert_eq!(rows["items"].as_array().unwrap().len(), 1, "{id}");
    }
    assert!(peer.synced());
    Ok(())
}

/// The owner's live event for a thread it just created can land before
/// its create reply does, on another connection; the reply must not put
/// the older row back.
#[tokio::test]
async fn a_create_reply_does_not_regress_a_newer_replica_row() -> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "11111111-1111-4111-8111-111111111111";
    let mut thread = remote.state.store.lock().create(
        id,
        "Remote",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    thread.host = "remote".into();
    let peer = Arc::new(crate::peers::Peer::new(
        "remote".into(),
        "remote".into(),
        Arc::new(CreatedThreadSession {
            thread: json!(thread),
        }),
    ));
    core.state.peers.register(peer)?;
    let mut newer = thread.clone();
    newer.title = "Renamed by its owner".into();
    core.state.store.lock().replica_put_thread(&newer)?;
    handle(
        &core,
        Actor::User,
        Request::Workflow {
            thread_id: id.into(),
            operation: "create".into(),
            input: Some(json!({"host": "remote"})),
        },
    )
    .await?;
    assert_eq!(
        core.state.store.lock().thread(id)?.title,
        "Renamed by its owner"
    );
    Ok(())
}

/// An item the replica held unfinished (a running tool) reaches the app
/// as an item event when its catch-up brings the finished copy, so a
/// cached transcript page shows it done; items it never saw wait for the
/// resync.
#[tokio::test]
async fn catch_up_announces_only_the_items_the_app_may_hold_stale() -> Result<()> {
    let (_root, original) = core()?;
    let events = Arc::new(RecordedEvents::default());
    let core = Core::new(
        original.state.clone(),
        events.clone(),
        Arc::new(NoopPlatform),
    );
    let mut thread = core.state.store.lock().new_thread(
        "11111111-1111-4111-8111-111111111111",
        "Remote",
        &crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    thread.host = "remote".into();
    core.state.store.lock().replica_put_thread(&thread)?;
    let item = |seq: i64, state: &str| {
        json!({
            "id": format!("item-{seq}"), "seq": seq, "threadId": thread.id,
            "kind": "tool", "state": state, "text": "ls"
        })
    };
    {
        let mut store = core.state.store.lock();
        store.replica_put_items(&thread.id, &[item(1, "running")], true)?;
        store.replica_mark_complete(&thread.id)?;
    }
    let catch_up = core.state.store.lock().replica_catch_up(&thread.id)?;
    assert_eq!(catch_up.refresh, ["item-1"]);
    crate::replica::apply_items(
        &core,
        "remote",
        &json!({"threadId": thread.id, "items": [item(1, "complete"), item(2, "complete")]}),
        &catch_up,
    )?;
    let emitted = events.0.lock();
    let announced: Vec<&str> = emitted
        .iter()
        .filter(|(name, _)| name == "river-pilot-event")
        .filter_map(|(_, payload)| payload["item"]["id"].as_str())
        .collect();
    assert_eq!(announced, ["item-1"], "{emitted:?}");
    assert_eq!(emitted[0].1["item"]["state"], "complete");
    Ok(())
}

/// A replica fetched whole (one the snapshot found retired, so its rows
/// are no cursor) still tells the app about the rows it already held
/// that the owner's copy changed, and about nothing else.
#[tokio::test]
async fn a_full_fetch_announces_the_held_items_that_changed() -> Result<()> {
    let (_root, original) = core()?;
    let events = Arc::new(RecordedEvents::default());
    let core = Core::new(
        original.state.clone(),
        events.clone(),
        Arc::new(NoopPlatform),
    );
    let mut thread = core.state.store.lock().new_thread(
        "11111111-1111-4111-8111-111111111111",
        "Remote",
        &crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    thread.host = "remote".into();
    core.state.store.lock().replica_put_thread(&thread)?;
    let item = |seq: i64, state: &str| {
        json!({
            "id": format!("item-{seq}"), "seq": seq, "threadId": thread.id,
            "kind": "tool", "state": state, "text": "ls"
        })
    };
    core.state.store.lock().replica_put_items(
        &thread.id,
        &[item(1, "complete"), item(2, "running")],
        true,
    )?;
    let catch_up = core.state.store.lock().replica_catch_up(&thread.id)?;
    assert!(catch_up.full() && catch_up.refresh.is_empty());
    crate::replica::apply_items(
        &core,
        "remote",
        &json!({"threadId": thread.id, "items": [item(1, "complete"), item(2, "complete"), item(3, "complete")]}),
        &catch_up,
    )?;
    let emitted = events.0.lock();
    let announced: Vec<&str> = emitted
        .iter()
        .filter(|(name, _)| name == "river-pilot-event")
        .filter_map(|(_, payload)| payload["item"]["id"].as_str())
        .collect();
    assert_eq!(announced, ["item-2"], "{emitted:?}");
    Ok(())
}

#[tokio::test]
async fn a_peers_need_shows_while_its_thread_row_is_missing_here_but_not_for_a_thread_owned_elsewhere()
-> Result<()> {
    let (_root, core) = core()?;
    let peer = Arc::new(crate::peers::Peer::new(
        "vm-host".into(),
        "vm".into(),
        Arc::new(WarpRecorder {
            calls: Mutex::new(Vec::new()),
        }),
    ));
    core.state.peers.register(peer.clone())?;
    let mine = {
        let mut store = core.state.store.lock();
        store
            .create(
                "33333333-3333-4333-8333-333333333333",
                "Mine",
                crate::model::Workspace {
                    cwd: "/tmp".into(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?
            .id
    };
    let needs = json!([
        {"id": "unknown", "threadId": "44444444-4444-4444-8444-444444444444", "ownerHost": "vm-host"},
        {"id": "moved", "threadId": mine, "ownerHost": "vm-host"},
        {"id": "relayed", "threadId": "55555555-5555-4555-8555-555555555555", "ownerHost": "third-host"},
        {"id": "untagged", "threadId": "66666666-6666-4666-8666-666666666666"},
    ]);
    crate::peers::receive(&core, "vm-host", "river-pilot-needs-human", &needs)?;
    let kept: Vec<String> = peer
        .needs_human
        .lock()
        .as_array()
        .unwrap()
        .iter()
        .map(|need| need["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        kept,
        ["unknown"],
        "a need the sender owns shows while its thread row is missing here; one for a thread this host owns is stale; one the sender relays from a host this daemon is not linked to, or an untagged one from an older sender without a row here, cannot be routed"
    );
    Ok(())
}

struct WarpRecorder {
    calls: Mutex<Vec<(String, Value)>>,
}

impl crate::peers::Session for WarpRecorder {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            match request {
                Request::Warp { caller, input } => {
                    self.calls.lock().push((caller, input));
                    Ok(json!({"delivery": "request", "requestId": "remote-request"}))
                }
                _ => anyhow::bail!("unexpected request"),
            }
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::dial_capabilities()}})
    }
}

#[tokio::test]
async fn a_request_to_a_retired_peer_thread_goes_to_its_owner_and_the_replica_stays_retired()
-> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let workspace = || crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let id = "22222222-2222-4222-8222-222222222222";
    let mut thread = remote
        .state
        .store
        .lock()
        .create(id, "Retired worker", workspace())?;
    thread.placement = crate::model::Placement::Retired;
    let chief = "33333333-3333-4333-8333-333333333333";
    {
        let mut store = core.state.store.lock();
        store.replica_put_thread(&thread)?;
        let mut acting = store.create(chief, "Chief of Staff", workspace())?;
        acting.delegate = true;
        store.save_thread(&acting)?;
    }
    let recorder = Arc::new(WarpRecorder {
        calls: Mutex::new(Vec::new()),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        thread.host.clone(),
        "remote".into(),
        recorder.clone(),
    )))?;
    let input =
        json!({"op": "send", "thread": id, "kind": "request", "text": "Pick this up again"});
    let answer = crate::warps::execute(&core, chief, input.clone()).await?;
    assert_eq!(answer["requestId"], "remote-request");
    assert_eq!(*recorder.calls.lock(), vec![(chief.to_owned(), input)]);
    assert_eq!(
        core.state.store.lock().thread(id)?.placement,
        crate::model::Placement::Retired,
        "the hub never reopens a thread another host owns"
    );
    Ok(())
}

fn act_workspace() -> crate::model::Workspace {
    crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn on_behalf_lines(core: &Core, id: &str) -> Result<Vec<String>> {
    Ok(core.state.store.lock().details(id)?["journal"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| entry["kind"] == "on_behalf")
        .filter_map(|entry| entry["text"].as_str().map(str::to_owned))
        .collect())
}

#[tokio::test]
async fn act_does_what_the_user_could_on_another_thread_and_says_who_did() -> Result<()> {
    let (_root, core) = core()?;
    let worker = "44444444-4444-4444-8444-444444444444";
    let chief = "55555555-5555-4555-8555-555555555555";
    let captain = "66666666-6666-4666-8666-666666666666";
    let stranger = "77777777-7777-4777-8777-777777777777";
    {
        let mut store = core.state.store.lock();
        store.create(worker, "Worker", act_workspace())?;
        let mut acting = store.create(chief, "Chief of Staff", act_workspace())?;
        acting.delegate = true;
        store.save_thread(&acting)?;
        store.create(captain, "Captain", act_workspace())?;
        store.create(stranger, "Stranger", act_workspace())?;
        let mut reporting = store.thread(worker)?;
        reporting.reports_to = Some(captain.into());
        store.save_thread(&reporting)?;
    }
    let act = |caller: &'static str, action: Value| {
        let core = core.clone();
        async move {
            crate::warps::execute(
                &core,
                caller,
                json!({"op": "act", "thread": worker, "action": action}),
            )
            .await
        }
    };
    // (caller, action, allowed)
    let rows: [(&str, Value, bool); 8] = [
        (
            captain,
            json!({"action":"set_hold","hold":"waiting on CI"}),
            true,
        ),
        (stranger, json!({"action":"set_hold","hold":"mine"}), false),
        (chief, json!({"action":"set_unread","unread":true}), true),
        (
            captain,
            json!({"action":"set_title","title":"Renamed by captain"}),
            false,
        ),
        (chief, json!({"action":"set_title","title":"Renamed"}), true),
        (stranger, json!({"action":"stop"}), false),
        (captain, json!({"action":"stop"}), true),
        (
            chief,
            json!({"action":"set_placement","placement":"backlog"}),
            true,
        ),
    ];
    for (caller, action, allowed) in rows {
        let result = act(caller, action.clone()).await;
        assert_eq!(result.is_ok(), allowed, "{caller} {action}: {result:?}");
        if let Err(error) = result {
            assert!(
                format!("{error:#}").contains("may"),
                "a refusal says who may: {error:#}"
            );
        }
    }
    let thread = core.state.store.lock().thread(worker)?;
    assert_eq!(thread.hold, "waiting on CI");
    assert_eq!(thread.title, "Renamed");
    assert_eq!(thread.placement, crate::model::Placement::Backlog);
    let lines = on_behalf_lines(&core, worker)?;
    assert!(
        lines
            .iter()
            .any(|line| line == "set hold by Captain (captain)"),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line == "set title by Chief of Staff (acts for you)"),
        "{lines:?}"
    );
    assert_eq!(lines.len(), 5, "one line per allowed action: {lines:?}");

    let error = act(
        captain,
        json!({"action":"edit_queued","request":"r","prompt":"Replaced","editing":false}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("only a thread acting for the user may"),
        "a captain may not rewrite a queued request it would deliver as its sender: {error:#}"
    );
    let error = act(
        captain,
        json!({"action":"build_plan","id":"p","revision":0}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("only a thread acting for the user may"),
        "{error:#}"
    );

    for user_only in ["publish_thread", "unpublish_thread", "set_delegate"] {
        let error = act(chief, json!({"action": user_only})).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("stays with the user"),
            "{user_only}: {error:#}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn act_on_a_peer_owned_thread_goes_to_its_owner() -> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "88888888-8888-4888-8888-888888888888";
    let thread = remote
        .state
        .store
        .lock()
        .create(id, "Remote worker", act_workspace())?;
    let chief = "99999999-9999-4999-8999-999999999999";
    {
        let mut store = core.state.store.lock();
        store.replica_put_thread(&thread)?;
        let mut acting = store.create(chief, "Chief of Staff", act_workspace())?;
        acting.delegate = true;
        store.save_thread(&acting)?;
    }
    let recorder = Arc::new(WarpRecorder {
        calls: Mutex::new(Vec::new()),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        thread.host.clone(),
        "remote".into(),
        recorder.clone(),
    )))?;
    let input = json!({"op": "act", "thread": id, "action": {"action": "set_hold", "hold": "x"}});
    crate::warps::execute(&core, chief, input.clone()).await?;
    assert_eq!(*recorder.calls.lock(), vec![(chief.to_owned(), input)]);
    assert_eq!(
        core.state.store.lock().thread(id)?.hold,
        "",
        "the hub never applies an action to a replica"
    );
    Ok(())
}

#[tokio::test]
async fn after_refusing_to_merge_two_stores_the_daemon_serves_the_new_one_with_a_notice()
-> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("Application Support/ai.river.pilot");
    let root = temp.path().join("share/river-pilot");
    let workspace = || crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    Store::open(&old)?.create(
        "11111111-1111-4111-8111-111111111111",
        "Before",
        workspace(),
    )?;
    Store::open(&root)?.create("22222222-2222-4222-8222-222222222222", "Since", workspace())?;
    let crate::snapshot::LegacyStore::Notice(notice) =
        crate::snapshot::adopt_legacy_store(&root, &old)?.0
    else {
        panic!("two populated stores must be refused");
    };
    let state = Arc::new(State::new(
        Install {
            root: root.clone(),
            resource_dir: root.clone(),
            system_config_dir: root.clone(),
            version: "test-build".into(),
        },
        Store::open(&root)?,
        Config::default(),
        Some(notice.clone()),
    )?);
    let core = Core::new(state, Arc::new(Silent), Arc::new(NoopPlatform));
    let snapshot = handle(&core, Actor::User, Request::Snapshot).await?;
    let titles: Vec<&str> = snapshot["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|thread| thread["title"].as_str())
        .collect();
    assert_eq!(titles, vec!["Since"]);
    assert_eq!(snapshot["error"], notice);
    Ok(())
}

#[tokio::test]
async fn an_attachment_named_by_its_old_mac_path_opens_from_the_daemon_copy() -> Result<()> {
    let (root, core) = core()?;
    let old = root.path().join("Application Support/ai.river.pilot");
    fs_err::create_dir_all(core.state.root.join("attachments"))?;
    fs_err::write(core.state.root.join("attachments/picture.png"), b"png")?;
    crate::snapshot::remember_legacy_attachments(&old, &core.state.root);
    let opened = handle(
        &core,
        Actor::User,
        Request::OpenAttachment {
            path: old
                .join("attachments/picture.png")
                .to_string_lossy()
                .into_owned(),
        },
    )
    .await?;
    assert_eq!(
        opened["path"],
        json!(fs_err::canonicalize(
            core.state.root.join("attachments/picture.png")
        )?)
    );
    Ok(())
}

#[tokio::test]
async fn a_peer_threads_document_reads_the_same_from_its_events_and_the_snapshot() -> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "44444444-4444-4444-8444-444444444444";
    let mut thread = remote.state.store.lock().create(
        id,
        "Remote",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let peer = thread.host.clone();
    thread.document = "/Users/ada/code/old-checkout".into();
    core.state.store.lock().replica_put_thread(&thread)?;
    crate::action::dispatch(
        &remote,
        Actor::User,
        crate::action::Action::OpenDocument {
            id: id.into(),
            document: "instructions".into(),
        },
    )
    .await?;
    let opened = json!(remote.state.store.lock().thread(id)?);
    let event = json!({"kind": "thread", "threadId": id, "thread": opened});
    crate::replica::apply(&core, &peer, "river-pilot-event", &event)?;
    let snapshot = handle(&core, Actor::User, Request::Snapshot).await?;
    let shown = snapshot["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|thread| thread["id"] == id)
        .expect("the snapshot lists the peer thread");
    assert_eq!(event["thread"]["document"], "instructions");
    assert_eq!(
        shown["document"], event["thread"]["document"],
        "the window must not see one document in the peer's event and another in its snapshot"
    );
    Ok(())
}

/// One end of a link between two cores in this process: a call runs on
/// `to` as the peer `from`, the way a daemon serves its linked peer.
struct Bridge {
    to: WeakCore,
    from: String,
}

impl crate::peers::Session for Bridge {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let to = self.to.upgrade().context("the linked daemon is gone")?;
            handle(&to, Actor::Peer(self.from.clone()), request).await
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::dial_capabilities()}})
    }
}

/// Links `mac` and `vm` both ways, as a daemon that dials a host and the
/// host that takes its link do.
pub(crate) fn link(mac: &Core, vm: &Core) -> Result<()> {
    let mac_host = mac.state.store.lock().host.clone();
    let vm_host = vm.state.store.lock().host.clone();
    mac.state.peers.register(Arc::new(crate::peers::Peer::new(
        vm_host.clone(),
        "vm".into(),
        Arc::new(Bridge {
            to: vm.downgrade(),
            from: mac_host.clone(),
        }),
    )))?;
    vm.state.peers.register(Arc::new(crate::peers::Peer::new(
        mac_host,
        "mac".into(),
        Arc::new(Bridge {
            to: mac.downgrade(),
            from: vm_host,
        }),
    )))
}

/// Brings each core's replicas current from the other's snapshot, as a
/// link's catch-up does.
pub(crate) async fn catch_up(mac: &Core, vm: &Core) -> Result<()> {
    for (here, there) in [(mac, vm), (vm, mac)] {
        let host = there.state.store.lock().host.clone();
        let snapshot = handle(there, Actor::Peer(String::new()), Request::Snapshot).await?;
        crate::replica::apply_snapshot_to(&mut here.state.store.lock(), &host, &snapshot)?;
    }
    Ok(())
}

fn active_order(core: &Core) -> Result<Vec<String>> {
    Ok(core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .filter(|thread| thread.placement == crate::model::Placement::Active)
        .map(|thread| thread.title)
        .collect())
}

#[tokio::test]
async fn the_mac_sidebar_order_holds_for_its_own_and_the_vms_threads() -> Result<()> {
    let mac_root = tempfile::tempdir()?;
    let vm_root = tempfile::tempdir()?;
    let mac = core_at(mac_root.path())?;
    let vm = core_at(vm_root.path())?;
    let chief = "c0000000-0000-4000-8000-000000000001";
    let vm_a = "b0000000-0000-4000-8000-000000000001";
    let vm_b = "b0000000-0000-4000-8000-000000000002";
    let mac_a = "a0000000-0000-4000-8000-000000000001";
    let mac_b = "a0000000-0000-4000-8000-000000000002";
    let warp = {
        let mut store = vm.state.store.lock();
        let mut acting = store.create(chief, "Chief", act_workspace())?;
        acting.delegate = true;
        store.save_thread(&acting)?;
        store.create(vm_a, "VM A", act_workspace())?;
        store.create(vm_b, "VM B", act_workspace())?;
        store.create_warp("Tidy")?.id
    };
    {
        let mut store = mac.state.store.lock();
        store.create(mac_a, "Mac A", act_workspace())?;
        store.create(mac_b, "Mac B", act_workspace())?;
    }
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    assert_eq!(
        active_order(&mac)?,
        ["Mac A", "Mac B", "Chief", "VM A", "VM B"]
    );

    handle(
        &mac,
        Actor::User,
        Request::Act {
            action: crate::action::Action::MoveThread {
                id: vm_b.into(),
                position: 0,
                warp: None,
                raise_only: false,
            },
        },
    )
    .await?;
    assert_eq!(
        active_order(&mac)?,
        ["VM B", "Mac A", "Mac B", "Chief", "VM A"],
        "the user moves a VM thread to the top of the Mac's sidebar"
    );

    crate::warps::execute(
        &vm,
        chief,
        json!({"op": "act", "thread": mac_b, "host": "mac",
               "action": {"action": "move_thread", "position": 1}}),
    )
    .await?;
    assert_eq!(
        active_order(&mac)?,
        ["VM B", "Mac B", "Mac A", "Chief", "VM A"],
        "the Chief of Staff on the VM reorders the Mac's sidebar"
    );

    let vm_order = active_order(&vm)?;
    crate::warps::execute(
        &vm,
        chief,
        json!({"op": "assign", "thread": vm_a, "warp": warp, "top": true, "host": "mac"}),
    )
    .await?;
    assert_eq!(
        active_order(&vm)?,
        vm_order,
        "raising the warp on the Mac leaves the VM's own sidebar alone"
    );
    let chosen = active_order(&mac)?;
    assert_eq!(
        chosen,
        ["VM A", "VM B", "Mac B", "Mac A", "Chief"],
        "assign with top raises the warp in the Mac's sidebar"
    );
    assert_eq!(
        vm.state.store.lock().thread(vm_a)?.warp.as_deref(),
        Some(warp.as_str()),
        "the warp is the owner's"
    );

    {
        let store = vm.state.store.lock();
        let mut thread = store.thread(vm_b)?;
        thread.title = "VM B".into();
        store.save_thread(&thread)?;
    }
    catch_up(&mac, &vm).await?;
    assert_eq!(
        active_order(&mac)?,
        chosen,
        "a catch-up keeps the Mac's order"
    );

    let mac = reopen_with(mac, || core_at(mac_root.path())).await?;
    let vm = reopen_with(vm, || core_at(vm_root.path())).await?;
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    assert_eq!(
        active_order(&mac)?,
        chosen,
        "a restart of both daemons keeps the Mac's order"
    );
    Ok(())
}

#[test]
fn a_peer_that_predates_hub_local_order_is_never_asked_to_reorder() {
    let moves = [
        crate::action::Action::MoveThread {
            id: "t".into(),
            position: 0,
            warp: None,
            raise_only: false,
        },
        crate::action::Action::MoveWarp {
            warp: "w".into(),
            placement: crate::model::Placement::Active,
            before: None,
            anchor: Default::default(),
        },
    ];
    for action in moves {
        assert_eq!(
            Request::Act { action }.requires(),
            Some(crate::link::SIDEBAR_ORDER),
            "an older peer would route the move on to the thread's owner"
        );
    }
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::SIDEBAR_ORDER));
}

#[tokio::test]
async fn a_close_if_untitled_keeps_a_named_or_used_thread_and_closes_an_unused_new_one()
-> Result<()> {
    let close = |id: &str, if_untitled| Request::Act {
        action: crate::action::Action::CloseThread {
            id: id.into(),
            if_untitled,
        },
    };
    assert_eq!(
        close("t", true).requires(),
        Some(crate::link::CLOSE_IF_UNTITLED),
        "an older owner would ignore the condition and close a named thread"
    );
    assert_eq!(close("t", false).requires(), None);
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::CLOSE_IF_UNTITLED));
    assert_eq!(
        serde_json::to_value(crate::action::Action::CloseThread {
            id: "t".into(),
            if_untitled: false,
        })?,
        json!({"action": "close_thread", "id": "t"}),
        "an unconditional close keeps the shape every build reads"
    );
    let parsed: crate::action::Action =
        serde_json::from_value(json!({"action": "close_thread", "id": "t", "ifUntitled": true}))?;
    assert!(matches!(
        parsed,
        crate::action::Action::CloseThread {
            if_untitled: true,
            ..
        }
    ));

    let (_root, core) = core()?;
    let [fresh, named, used] = [
        "c6000000-0000-4000-8000-000000000001",
        "c6000000-0000-4000-8000-000000000002",
        "c6000000-0000-4000-8000-000000000003",
    ];
    {
        let mut store = core.state.store.lock();
        for id in [fresh, named, used] {
            store.create(id, "New thread", act_workspace())?;
            store.patch(json!({"id": id, "untitled": true}))?;
        }
        store.patch(json!({"id": named, "title": "Kept for later", "untitled": false}))?;
        let mut row = store.thread(used)?;
        row.instructions = "In use".into();
        store.save_thread(&row)?;
        assert!(
            store.closable(&store.thread(named)?)?,
            "a name alone is bookkeeping"
        );
    }
    for id in [named, used] {
        assert_eq!(
            handle(&core, Actor::User, close(id, true)).await?,
            json!({"kept": true}),
            "{id}"
        );
        assert!(core.state.store.lock().find_thread(id)?.is_some(), "{id}");
    }
    assert_eq!(
        handle(&core, Actor::User, close(fresh, true)).await?,
        Value::Null
    );
    assert!(core.state.store.lock().find_thread(fresh)?.is_none());
    assert_eq!(
        handle(&core, Actor::User, close(named, false)).await?,
        Value::Null,
        "Close unused thread still closes a named one"
    );
    assert!(core.state.store.lock().find_thread(named)?.is_none());
    Ok(())
}

#[test]
fn a_daemon_that_predates_pr_previews_is_never_asked_for_one() {
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: "pr_preview".into(),
        input: Some(json!({"url": "https://github.com/river-pilot/repo/pull/7"})),
    };
    assert_eq!(
        request.requires(),
        Some(crate::link::PR_PREVIEW),
        "an older daemon answers the operation as unknown, so the link refuses it instead"
    );
    assert!(
        request.replay_safe(),
        "a preview only reads, so a call whose reply was lost may be sent again"
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PR_PREVIEW));
}

#[test]
fn a_daemon_that_predates_repository_lists_is_never_asked_for_one() {
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: "github_repositories".into(),
        input: Some(json!({"owner": "river-pilot"})),
    };
    assert_eq!(
        request.requires(),
        Some(crate::link::GITHUB_REPOSITORIES),
        "an older daemon answers the operation as unknown, so the link refuses it instead"
    );
    assert!(
        request.replay_safe(),
        "a list only reads, so a call whose reply was lost may be sent again"
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::GITHUB_REPOSITORIES));
}

#[test]
fn a_daemon_that_predates_commit_lookups_is_never_asked_for_one() {
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: "github_commits".into(),
        input: Some(json!({"repository": "river-pilot/river-pilot", "shas": ["2ecdb3a"]})),
    };
    assert_eq!(
        request.requires(),
        Some(crate::link::GITHUB_COMMITS),
        "an older daemon answers the operation as unknown, so the link refuses it instead"
    );
    assert!(
        request.replay_safe(),
        "a lookup only reads, so a call whose reply was lost may be sent again"
    );
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::GITHUB_COMMITS));
}

#[tokio::test]
async fn an_owner_that_predates_hub_local_order_is_asked_only_to_assign() -> Result<()> {
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let id = "d0000000-0000-4000-8000-000000000001";
    let other = "d0000000-0000-4000-8000-000000000002";
    let chief = "d0000000-0000-4000-8000-000000000003";
    let thread = remote
        .state
        .store
        .lock()
        .create(id, "Remote worker", act_workspace())?;
    let (own, warp) = {
        let mut store = core.state.store.lock();
        store.create(other, "Local", act_workspace())?;
        let mut acting = store.create(chief, "Chief of Staff", act_workspace())?;
        acting.delegate = true;
        store.save_thread(&acting)?;
        store.replica_put_thread(&thread)?;
        (store.host.clone(), store.create_warp("Tidy")?.id)
    };
    let recorder = Arc::new(WarpRecorder {
        calls: Mutex::new(Vec::new()),
    });
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        thread.host.clone(),
        "remote".into(),
        recorder.clone(),
    )))?;
    crate::warps::execute(
        &core,
        chief,
        json!({"op": "assign", "thread": id, "warp": "Tidy", "top": true, "host": own}),
    )
    .await?;
    assert_eq!(
        *recorder.calls.lock(),
        vec![(
            chief.to_owned(),
            json!({"op": "assign", "thread": id, "warp": warp})
        )],
        "the owner gets a plain assign, so an older owner cannot raise the warp in its own sidebar instead"
    );
    assert_eq!(
        active_order(&core)?.first().map(String::as_str),
        Some("Remote worker"),
        "the warp is raised in the named host's sidebar"
    );
    Ok(())
}

#[tokio::test]
async fn every_way_a_peer_thread_arrives_keeps_this_hubs_position() -> Result<()> {
    let mac_root = tempfile::tempdir()?;
    let vm_root = tempfile::tempdir()?;
    let shown = Arc::new(Recorded::default());
    let mac = core_with(mac_root.path(), shown.clone())?;
    let vm = core_at(vm_root.path())?;
    let id = "e0000000-0000-4000-8000-000000000001";
    vm.state.store.lock().create(id, "VM", act_workspace())?;
    for n in 0..3 {
        mac.state.store.lock().create(
            &format!("e1000000-0000-4000-8000-00000000000{n}"),
            "Mac",
            act_workspace(),
        )?;
    }
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    let vm_host = vm.state.store.lock().host.clone();
    let mac_position =
        |id: &str| -> Result<i64> { Ok(mac.state.store.lock().thread(id)?.position) };
    let vm_position = |id: &str| -> Result<i64> { Ok(vm.state.store.lock().thread(id)?.position) };
    mac.state.store.lock().conn.execute(
        "UPDATE threads SET body=json_set(body,'$.position',100) WHERE id=?1",
        [id],
    )?;
    let owners = || -> Result<crate::model::Thread> { vm.state.store.lock().thread(id) };
    assert_ne!(owners()?.position, 100);

    mac.state.store.lock().replica_put_thread(&owners()?)?;
    assert_eq!(mac_position(id)?, 100, "a replica write");

    let event = json!({"kind": "thread", "threadId": id, "thread": owners()?});
    crate::replica::apply(&mac, &vm_host, "river-pilot-event", &event)?;
    assert_eq!(mac_position(id)?, 100, "an owner's event");
    // The window hears other things meanwhile, such as the link's own news:
    // the thread's event is the one to check, not whichever came last.
    let emitted = shown
        .0
        .lock()
        .iter()
        .rev()
        .find(|(_, payload)| payload["kind"] == "thread" && payload["thread"]["id"] == id)
        .cloned()
        .expect("the thread's event reached the window");
    assert_eq!(
        emitted.1["thread"]["position"], 100,
        "the event the window gets"
    );

    catch_up(&mac, &vm).await?;
    assert_eq!(mac_position(id)?, 100, "a snapshot");

    let made = uuid::Uuid::new_v4().to_string();
    let reply = handle(
        &mac,
        Actor::User,
        Request::Workflow {
            thread_id: made.clone(),
            operation: "create".into(),
            input: Some(json!({"title": "Made on the VM", "host": vm_host, "cwd": vm_root.path()})),
        },
    )
    .await?;
    assert_ne!(mac_position(&made)?, vm_position(&made)?);
    assert_eq!(reply["position"], mac_position(&made)?, "a create's reply");

    let fork = handle(
        &mac,
        Actor::User,
        Request::Act {
            action: crate::action::Action::ForkThread {
                id: id.into(),
                item: None,
            },
        },
    )
    .await?;
    let forked = fork["id"].as_str().expect("a forked thread").to_owned();
    assert_ne!(mac_position(&forked)?, vm_position(&forked)?);
    assert_eq!(fork["position"], mac_position(&forked)?, "a fork's reply");

    let warp = vm.state.store.lock().create_warp("Joined")?.id;
    let assigned = crate::peers::forward(
        &mac,
        &vm_host,
        Request::Act {
            action: crate::action::Action::AssignWarp {
                id: id.into(),
                warp: Some(warp),
            },
        },
    )
    .await?;
    let shown: Vec<&Value> = assigned
        .as_array()
        .expect("assign answers with the threads it changed")
        .iter()
        .filter(|thread| thread["id"] == id)
        .collect();
    assert!(!shown.is_empty(), "{assigned}");
    assert!(
        shown.iter().all(|thread| thread["position"] == 100),
        "an assign's reply, after this hub chose a position: {assigned}"
    );
    for thread in assigned.as_array().expect("threads") {
        let id = thread["id"].as_str().expect("an id");
        assert_eq!(
            thread["position"],
            mac_position(id)?,
            "every thread in a reply shows this hub's position, its own threads too: {thread}"
        );
    }

    assert_eq!(mac_position(id)?, 100);
    mac.state.store.lock().replica_delete_thread(id)?;
    crate::peers::forward(
        &mac,
        &vm_host,
        Request::Act {
            action: crate::action::Action::AssignWarp {
                id: id.into(),
                warp: None,
            },
        },
    )
    .await?;
    assert!(
        mac.state.store.lock().find_thread(id)?.is_none(),
        "a reply that arrives after the thread's deletion does not bring it back"
    );
    Ok(())
}

#[tokio::test]
async fn a_thread_the_owner_deleted_during_a_catch_up_is_skipped_not_restarted() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (_remote_root, remote) = core()?;
    let (_root, core) = core()?;
    let workspace = crate::model::Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let (kept, deleted) = (
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
    );
    let mut threads = Vec::new();
    for id in [kept, deleted] {
        let mut thread = remote
            .state
            .store
            .lock()
            .create(id, "Remote", workspace.clone())?;
        thread.host = "remote".into();
        threads.push(json!(thread));
    }
    let peer = Arc::new(crate::peers::Peer::new(
        "remote".into(),
        "remote".into(),
        Arc::new(TwoThreadsSession {
            threads,
            deleted: Some(deleted),
        }),
    ));
    core.state.peers.register(peer.clone())?;
    let generation = peer.generation.load(std::sync::atomic::Ordering::Relaxed);
    crate::peers::sync(&core, &peer, generation).await?;
    assert!(peer.synced());
    let rows = core
        .state
        .store
        .lock()
        .items_since(kept, 0, &[], None, &[], false)?;
    assert_eq!(rows["items"].as_array().unwrap().len(), 1);
    let answer = handle(
        &remote,
        Actor::User,
        Request::ItemsSince {
            thread_id: "33333333-3333-4333-8333-333333333333".into(),
            after_seq: 0,
            refresh: Vec::new(),
            gone_after: None,
            confirm: Vec::new(),
            limit_bytes: None,
            changed: false,
        },
    )
    .await?;
    assert_eq!(answer["missing"], true, "{answer}");
    assert_eq!(
        answer["items"],
        json!([]),
        "an older hub applies it as an empty catch-up"
    );
    Ok(())
}

/// Every event a core emitted, with the host a replica event came from.
#[derive(Default)]
pub(crate) struct Origins(pub(crate) Mutex<Vec<(String, Value, Option<String>)>>);

impl Events for Origins {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload, None));
        Ok(())
    }

    fn emit_from(&self, from: &str, name: &str, payload: Value) -> Result<()> {
        self.0
            .lock()
            .push((name.to_owned(), payload, Some(from.to_owned())));
        Ok(())
    }
}

impl Origins {
    /// What a peer of this core hears: the events not re-emitted from a
    /// replica.
    pub(crate) fn deliver(&self, to: &Core, from: &str) -> Result<()> {
        let sent: Vec<_> = self.0.lock().drain(..).collect();
        for (name, payload, origin) in sent {
            if origin.is_none() {
                crate::peers::receive(to, from, &name, &payload)?;
            }
        }
        Ok(())
    }
}

/// A daemon that dissolves a warp keeps it dissolved though a linked
/// daemon sends its copy back, and every daemon linked to it, directly or
/// through another, dissolves its own copy.
#[tokio::test]
async fn a_dissolved_warp_stays_dissolved_across_linked_daemons() -> Result<()> {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let (sent_a, sent_b) = (Arc::new(Origins::default()), Arc::new(Origins::default()));
    let a = core_with(root_a.path(), sent_a.clone())?;
    let b = core_with(root_b.path(), sent_b.clone())?;
    let c = core_at(root_c.path())?;
    let workspace = crate::model::Workspace {
        cwd: root_b.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let warp = a.state.store.lock().create_warp("Research Scout")?;
    let mine = {
        let mut store = b.state.store.lock();
        store.replica_put_warps(std::slice::from_ref(&warp))?;
        let mine = store
            .create("66666666-6666-4666-8666-666666666666", "Mine", workspace)?
            .id;
        store.assign_warp(&mine, Some(&warp.id))?;
        mine
    };
    c.state
        .store
        .lock()
        .replica_put_warps(std::slice::from_ref(&warp))?;
    sent_b.0.lock().clear();

    handle(
        &a,
        Actor::User,
        Request::Act {
            action: crate::action::Action::DeleteWarp {
                warp: warp.id.clone(),
            },
        },
    )
    .await?;
    sent_a.deliver(&b, "host-a")?;
    {
        let store = b.state.store.lock();
        assert!(store.warps()?.is_empty(), "the peer dissolves its copy");
        assert_eq!(store.thread(&mine)?.warp, None);
        assert_eq!(store.dissolved_warps()?, vec![warp.id.clone()]);
    }
    sent_b.deliver(&c, "host-b")?;
    assert!(
        c.state.store.lock().warps()?.is_empty(),
        "a host linked only to the peer hears of it too"
    );

    // The peer's list from before it heard, and an older daemon's list and
    // threads, still carry the warp; none brings it back.
    crate::peers::receive(&a, "host-b", "river-pilot-warps", &json!([warp]))?;
    let mut stale = b.state.store.lock().thread(&mine)?;
    stale.warp = Some(warp.id.clone());
    stale.host = "host-b".into();
    let mut reply = json!({"thread": stale});
    let snapshot = json!({"threads": [stale], "warps": [warp]});
    crate::replica::apply_snapshot(&a, "host-b", &snapshot)?;
    crate::replica::receive_reply(&a, None, &mut reply)?;
    assert_eq!(
        reply["thread"]["warp"],
        Value::Null,
        "nor does a forwarded reply"
    );
    let reused = {
        let mut store = a.state.store.lock();
        assert!(store.warps()?.is_empty());
        assert_eq!(
            store.thread(&mine)?.warp,
            None,
            "a stale membership is dropped"
        );
        store.refuse_taken_warp_name("Research Scout")?;
        store.create_warp("Research Scout")?
    };
    assert_eq!(a.state.store.lock().resolve_warp("Research Scout")?, reused);
    Ok(())
}

/// A move answers with revisions its rows confirm: the owner's `rev` for a
/// move the owner ran, and this hub's `hubRev` for every move. The owner's
/// rows and a restart leave this hub's `hubRev` as it was.
#[tokio::test]
async fn a_move_answers_with_revisions_its_rows_confirm() -> Result<()> {
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let mac = core_at(mac_root.path())?;
    let vm = core_at(vm_root.path())?;
    let own = "a1000000-0000-4000-8000-000000000001";
    let theirs = "b1000000-0000-4000-8000-000000000001";
    let warp = {
        let mut store = vm.state.store.lock();
        store.create(theirs, "VM", act_workspace())?;
        store.create_warp("Tidy")?.id
    };
    mac.state.store.lock().create(own, "Mac", act_workspace())?;
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    let revs = |answer: Value, id: &str| {
        let row = answer
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == id).cloned())
            .expect("the moved thread's row");
        (row["rev"].as_u64(), row["hubRev"].as_u64())
    };
    let move_to = |id: &str, warp: Option<&str>| Request::Act {
        action: crate::action::Action::MoveThread {
            id: id.into(),
            position: 0,
            warp: warp.map(str::to_owned),
            raise_only: false,
        },
    };

    let answer = handle(&mac, Actor::User, move_to(own, None)).await?;
    assert_eq!(revs(answer, own), (Some(1), Some(1)), "its own thread");

    let before = mac.state.store.lock().thread(theirs)?;
    let answer = handle(&mac, Actor::User, move_to(theirs, None)).await?;
    assert_eq!(
        revs(answer, theirs),
        (Some(before.rev), Some(before.hub_rev + 1)),
        "a move within its warp stays on this hub"
    );

    let answer = handle(&mac, Actor::User, move_to(theirs, Some(&warp))).await?;
    let owner = vm.state.store.lock().thread(theirs)?;
    assert!(owner.rev > before.rev, "the owner counts its assignment");
    assert_eq!(
        revs(answer, theirs),
        (Some(owner.rev), Some(before.hub_rev + 2)),
        "a move into a warp waits on the owner's row"
    );

    let answer = handle(&mac, Actor::User, move_to(theirs, Some(&warp))).await?;
    assert_eq!(
        revs(answer, theirs),
        (Some(before.rev), Some(before.hub_rev + 3)),
        "a reorder within the warp before the owner's row names this hub's row, \
         so a window carries the assignment's rev forward to it"
    );

    catch_up(&mac, &vm).await?;
    let replica = mac.state.store.lock().thread(theirs)?;
    assert_eq!(
        (replica.rev, replica.hub_rev),
        (owner.rev, before.hub_rev + 3)
    );
    drop(vm);
    let mac = reopen_with(mac, || core_at(mac_root.path())).await?;
    assert_eq!(
        mac.state.store.lock().thread(theirs)?.hub_rev,
        before.hub_rev + 3,
        "a restart keeps it"
    );
    Ok(())
}

/// A kill a window sends again runs once per id, through a hub as on its
/// owner: a repeat answers with the thread as it is, with no second stop,
/// journal entry, or hold; a repeat whose first send never arrived kills; a
/// second click is a second kill.
#[tokio::test]
async fn a_kill_request_runs_once_per_id() -> Result<()> {
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let mac = core_at(mac_root.path())?;
    let vm = core_at(vm_root.path())?;
    let thread = "c3000000-0000-4000-8000-000000000001";
    let running = || -> Result<()> {
        let store = vm.state.store.lock();
        let mut row = store.thread(thread)?;
        row.status = Status::Running;
        store.save_thread(&row)?;
        Ok(())
    };
    vm.state
        .store
        .lock()
        .create(thread, "Kill", act_workspace())?;
    running()?;
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    let hub = &mac;
    let kill_at = move |kill: &str, at: i64| {
        let action = crate::action::Action::KillRequest {
            id: thread.into(),
            kill: kill.into(),
            tools: false,
            at,
        };
        handle(hub, Actor::User, Request::Act { action })
    };
    let kill = move |kill: &str| kill_at(kill, chrono::Utc::now().timestamp_millis());
    let owner = || -> Result<(Status, String, usize)> {
        let store = vm.state.store.lock();
        let row = store.thread(thread)?;
        let kills: i64 = store.conn.query_row(
            "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind='kill'",
            [thread],
            |row| row.get(0),
        )?;
        Ok((row.status, row.hold, usize::try_from(kills)?))
    };

    kill("first").await?;
    let killed = owner()?;
    assert_ne!(killed.0, Status::Running, "a first send kills");
    assert_eq!((killed.1.as_str(), killed.2), ("", 1));
    let repeat = kill("first").await?;
    assert_eq!(owner()?, killed, "a repeat changes nothing");
    assert_eq!(repeat["id"], thread, "a repeat answers with the thread");

    running()?;
    kill("first").await?;
    assert_eq!(
        owner()?.0,
        Status::Running,
        "a late repeat leaves a newer turn running"
    );
    kill("second").await?;
    let (status, _, journal) = owner()?;
    assert_eq!(
        (status != Status::Running, journal),
        (true, 2),
        "a second click, or a repeat whose first send never arrived, kills"
    );

    running()?;
    let (one, other) = tokio::join!(kill("both"), kill("both"));
    assert!(one.is_ok() || other.is_ok(), "{one:?} {other:?}");
    for error in [one, other].into_iter().filter_map(Result::err) {
        assert!(
            format!("{error:#}").contains("kill still in progress"),
            "{error:#}"
        );
    }
    assert_eq!(owner()?.2, 3, "two sends of one kill at once kill once");

    let outcome = |kill: &str, state: &str, error: Option<&str>| -> Result<()> {
        vm.state.store.lock().conn.execute(
            "INSERT INTO kill_receipts(thread_id,kill,state,error) VALUES(?1,?2,?3,?4)",
            rusqlite::params![thread, kill, state, error],
        )?;
        Ok(())
    };
    outcome("pending", "pending", None)?;
    outcome("failed", "failed", Some("reaping its tools failed"))?;
    let said =
        |result: Result<Value>| result.map_or_else(|error| format!("{error:#}"), |_| "ok".into());
    assert!(said(kill("pending").await).contains("kill still in progress"));
    assert!(said(kill("failed").await).contains("reaping its tools failed"));
    let week_old = chrono::Utc::now().timestamp_millis() - 7 * 24 * 3_600_000;
    assert!(said(kill_at("expired", week_old).await).contains("kill expired"));
    let two_days_ahead = chrono::Utc::now().timestamp_millis() + 2 * 24 * 3_600_000;
    assert!(said(kill_at("ahead", two_days_ahead).await).contains("kill from the future"));
    assert_eq!(
        owner()?.2,
        3,
        "a repeat, an expired kill, or one from the future runs nothing"
    );

    vm.state.store.lock().conn.execute(
        "INSERT INTO kill_receipts(thread_id,kill,at) VALUES(?1,'stale','2020-01-01T00:00:00.000Z')",
        [thread],
    )?;
    kill("third").await?;
    let receipts = |conn: &rusqlite::Connection| -> Result<Vec<String>> {
        let mut statement =
            conn.prepare("SELECT kill FROM kill_receipts WHERE thread_id=?1 ORDER BY kill")?;
        let kills = statement.query_map([thread], |row| row.get(0))?;
        Ok(kills.collect::<rusqlite::Result<_>>()?)
    };
    assert_eq!(
        receipts(&vm.state.store.lock().conn)?,
        ["both", "failed", "first", "pending", "second", "third"],
        "a week-old receipt is pruned"
    );
    assert_eq!(
        receipts(&rusqlite::Connection::open(
            vm_root.path().join("threads.sqlite")
        )?)?,
        ["both", "failed", "first", "pending", "second", "third"],
        "receipts are on disk, in a table an older daemon never rewrites"
    );
    assert_eq!(
        Request::Act {
            action: crate::action::Action::KillRequest {
                id: thread.into(),
                kill: "third".into(),
                tools: false,
                at: chrono::Utc::now().timestamp_millis(),
            },
        }
        .requires(),
        Some(crate::link::KILL_REQUEST),
        "a daemon without it refuses it instead of killing at every repeat"
    );
    Ok(())
}

/// A watcher hears a kill_request once, and receipts are kept by age alone:
/// the first of 300 still makes its repeat a no-op.
#[tokio::test]
async fn a_kill_request_tells_watchers_once_and_keeps_every_young_receipt() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path())?;
    let (thread, watcher) = (
        "c3000000-0000-4000-8000-000000000007",
        "c3000000-0000-4000-8000-000000000008",
    );
    {
        let mut store = core.state.store.lock();
        store.create(thread, "Worker", act_workspace())?;
        store.create(watcher, "Watcher", act_workspace())?;
        store.subscribe(watcher, crate::delegation::WatchScope::Thread, Some(thread))?;
        let request = crate::delegation::WorkRequest {
            id: "r1".into(),
            thread_id: thread.into(),
            caller: crate::delegation::Caller::User,
            state: crate::delegation::RequestState::Active,
            skills: Vec::new(),
            resume: false,
            typed: false,
            joined: false,
            external_team_caller: None,
            hosted_owner: None,
        };
        store.conn.execute(
            "INSERT INTO requests VALUES(?1,?2,?3)",
            rusqlite::params!["r1", thread, serde_json::to_string(&request)?],
        )?;
        store.event(
            &json!({"threadId": thread, "kind": "status", "status": "running", "turn": true}),
        )?;
    }
    let kill = |kill: &str| {
        let action = crate::action::Action::KillRequest {
            id: thread.into(),
            kill: kill.into(),
            tools: false,
            at: chrono::Utc::now().timestamp_millis(),
        };
        crate::action::dispatch(&core, Actor::User, action)
    };
    let count = |sql: &str, id: &str| -> Result<i64> {
        let store = core.state.store.lock();
        Ok(store.conn.query_row(sql, [id], |row| row.get(0))?)
    };
    let kills = || {
        count(
            "SELECT count(*) FROM journal WHERE thread_id=?1 AND kind='kill'",
            thread,
        )
    };

    kill("first").await?;
    assert_eq!(
        core.state.store.lock().thread(thread)?.status,
        Status::Killed
    );
    assert_eq!(
        count(
            "SELECT count(*) FROM peer_inbox WHERE recipient=?1",
            watcher
        )?,
        1,
        "the watcher hears the kill once"
    );

    {
        let store = core.state.store.lock();
        for index in 0..300 {
            store.conn.execute(
                "INSERT INTO kill_receipts(thread_id,kill,state) VALUES(?1,?2,'done')",
                rusqlite::params![thread, format!("old{index}")],
            )?;
        }
    }
    kill("another").await?;
    kill("old0").await?;
    assert_eq!(kills()?, 2, "the first of 300 receipts still dedups");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_says_a_token_is_set_without_its_value() -> Result<()> {
    const SECRET: &str = "test-secret-123";
    let (_root, core) = core()?;
    {
        let mut config = core.state.config.lock();
        // Every default preset's providers, whatever this environment sets.
        config.providers = crate::provider::defaults_where(|_| true);
        config.providers[1].credential = river_pilot_harness::Credential::Token(SECRET.to_owned());
        let mut windows = config
            .models
            .values_mut()
            .flat_map(|info| info.windows.values_mut());
        windows.next().expect("a default model window").header =
            Some(format!("x-api-key: {SECRET}"));
    }
    let snapshot = handle(&core, Actor::User, Request::Snapshot).await?;
    assert!(
        !snapshot.to_string().contains(SECRET),
        "the snapshot carries a secret"
    );
    assert_eq!(snapshot["config"]["providers"][1]["credential"], "token");
    assert_eq!(
        core.state.config.lock().providers[1].credential,
        river_pilot_harness::Credential::Token(SECRET.to_owned())
    );
    core.state.config.lock().providers[1].credential =
        river_pilot_harness::Credential::Token("test-secret-456".into());
    let replaced = handle(&core, Actor::User, Request::Snapshot).await?;
    assert_ne!(
        replaced["config"]["providers"][1]["tokenId"],
        snapshot["config"]["providers"][1]["tokenId"],
        "a new key tells clients to refresh what depends on it"
    );
    let header = |snapshot: &Value| snapshot["config"]["models"].to_string();
    for info in core.state.config.lock().models.values_mut() {
        for settings in info.windows.values_mut() {
            settings.header = Some("x-api-key: test-secret-456".into());
        }
    }
    let replaced = handle(&core, Actor::User, Request::Snapshot).await?;
    assert_ne!(
        header(&replaced),
        header(&snapshot),
        "a new header changes headerId"
    );
    assert!(!header(&replaced).contains("test-secret-456"));
    Ok(())
}

#[tokio::test]
async fn a_recorded_config_change_carries_no_token() -> Result<()> {
    let (_root, core) = core()?;
    let patch = json!({
        "providers": [{"id": "x", "api": "chat", "baseUrl": "https://example.com/v1", "credential": "tokn:test-secret-123"}],
        "models": {"claude-x": {"windows": {"1000000": {"header": "test-secret-123"}}}},
    });
    let action = crate::action::Action::SetConfig { patch };
    assert!(
        crate::action::dispatch(&core, Actor::User, action)
            .await
            .is_err()
    );
    let events = crate::store::rows(&core.state.store.lock().conn, "SELECT body FROM events", [])?;
    let recorded = events
        .iter()
        .find(|event| event["action"]["action"] == "set_config");
    let patch = &recorded.expect("the change is recorded")["action"]["patch"];
    assert!(!patch.to_string().contains("test-secret-123"));
    assert_eq!(patch["providers"][0]["credential"], "token");
    assert_eq!(
        patch["models"]["claude-x"]["windows"]["1000000"]["header"],
        "set"
    );
    Ok(())
}

/// Makes this test process's settings folder (`config::directory`), as the
/// daemon makes its own when it starts (`config::watch`), for a test that
#[tokio::test]
async fn a_malformed_or_retired_config_change_records_no_token() -> Result<()> {
    let (_root, core) = core()?;
    for (patch, rejected) in [
        (
            json!({"providers": {"credential": "token:test-secret-123"}}),
            true,
        ),
        (json!({"providers": ["token:test-secret-123"]}), true),
        (json!({"providers": "token:test-secret-123"}), true),
        (
            json!({"providers": [{"id": "x", "credential": {"key": "test-secret-123"}}]}),
            true,
        ),
        (json!("token:test-secret-123"), true),
        // Retired endpoint tables are dropped, and the change applies.
        (json!({"openai": {"auth": "token:test-secret-123"}}), false),
        (json!({"anthropic": "test-secret-123"}), false),
    ] {
        let action = crate::action::Action::SetConfig {
            patch: patch.clone(),
        };
        let result = crate::action::dispatch(&core, Actor::User, action).await;
        assert_eq!(result.is_err(), rejected, "{patch}");
    }
    let events = crate::store::rows(&core.state.store.lock().conn, "SELECT body FROM events", [])?;
    let recorded: Vec<&Value> = events
        .iter()
        .filter(|event| event["action"]["action"] == "set_config")
        .collect();
    assert_eq!(recorded.len(), 7);
    for event in recorded {
        assert!(!event.to_string().contains("test-secret-123"), "{event}");
    }
    // A reference names where a key lives and is kept as it is.
    let mut referenced = json!({"openai": {"auth": "env:OPENAI_API_KEY"}, "providers": [{"credential": "file:/run/key"}]});
    crate::config::redact(&mut referenced);
    assert_eq!(referenced["openai"]["auth"], "env:OPENAI_API_KEY");
    assert_eq!(referenced["providers"][0]["credential"], "file:/run/key");
    Ok(())
}

/// The address of a relay can hold a password, and one that does is refused.
#[tokio::test]
async fn a_recorded_config_change_carries_no_address() -> Result<()> {
    let (_root, core) = core()?;
    let secret = "https://user:hunter2@relay.example/";
    let patches = [
        json!({"connections": {"relays": [secret], "lookup": secret, "port": 4000, "phones": null}}),
        json!({"connections": {"relay": secret}}),
        json!({"connections": secret}),
    ];
    for patch in patches.clone() {
        let action = crate::action::Action::SetConfig { patch };
        let result = crate::action::dispatch(&core, Actor::User, action).await;
        assert!(result.is_err());
    }
    let logged = |store: &crate::store::Store| -> Result<Vec<Value>> {
        let events =
            "SELECT body FROM events WHERE json_extract(body,'$.action.action')='set_config'";
        let events = crate::store::rows(&store.conn, events, [])?;
        Ok(events
            .iter()
            .map(|event| event["action"]["patch"].clone())
            .collect())
    };
    let changed = [
        json!({"connections": {"relays": "changed", "lookup": "changed", "port": 4000, "phones": null}}),
        json!({"connections": {"relay": "changed"}}),
        json!({"connections": "changed"}),
    ];
    assert_eq!(logged(&core.state.store.lock())?, changed);

    // What an earlier version logged is cleaned as the store opens, also when
    // someone goes back to it later.
    let kept = [
        json!({"connections": {"phones": true}}),
        json!({"defaultModel": secret}),
    ];
    let changed = [&changed[..], &kept].concat();
    let root = tempfile::tempdir()?;
    for times in 1..=2 {
        let mut store = crate::store::Store::open(root.path())?;
        for patch in patches.iter().chain(&kept) {
            let action = json!({"action": "set_config", "patch": patch});
            let event = json!({"kind": "action", "actor": "User", "action": action});
            store.record(None, &event)?;
        }
        drop(store);
        let logged = logged(&crate::store::Store::open(root.path())?)?;
        let expected = std::iter::repeat_n(&changed, times).flatten();
        assert!(logged.iter().eq(expected), "{logged:#?}");
    }
    // It writes nothing if nothing is new, and leaves alone what is clean.
    let mut store = crate::store::Store::open(root.path())?;
    let writes = |store: &crate::store::Store| -> Result<i64> {
        let count = || (store.conn).query_row("SELECT total_changes()", [], |row| row.get(0));
        let before: i64 = count()?;
        crate::action::clean_logged_addresses(&store.conn)?;
        Ok(count()? - before)
    };
    writes(&store)?;
    assert_eq!(writes(&store)?, 0);
    let action = json!({"action": "set_config", "patch": changed[0]});
    store.record(
        None,
        &json!({"kind": "action", "actor": "User", "action": action}),
    )?;
    assert_eq!(writes(&store)?, 1, "only how far it got");
    Ok(())
}

fn copying_fork(core: &Core, host: &str, id: &str) -> Result<crate::model::Thread> {
    let mut store = core.state.store.lock();
    let mut fork = store.new_thread(
        id,
        "Source (fork)",
        &crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    fork.host = host.into();
    fork.forked_from = Some(crate::model::ForkSource {
        thread_id: "source".into(),
        event_seq: 9,
    });
    fork.setup = Some(crate::model::Setup {
        state: crate::model::SetupState::Preparing,
        detail: "Copying history".into(),
        reason: None,
    });
    store.replica_put_thread(&fork)?;
    Ok(fork)
}

fn copied(fork: &crate::model::Thread) -> Value {
    let mut thread = fork.clone();
    thread.setup = None;
    json!({"kind": "thread", "threadId": fork.id, "thread": thread, "items": []})
}

#[tokio::test]
async fn a_fork_replica_read_while_copying_is_read_again_once_its_copy_completes() -> Result<()> {
    let (_root, core) = core()?;
    let host = "fork-owner";
    let id = "66666666-6666-4666-8666-666666666666";
    let fork = copying_fork(&core, host, id)?;
    core.state.store.lock().conn.execute(
        "INSERT OR IGNORE INTO replica_complete(thread_id) VALUES(?1)",
        [id],
    )?;
    crate::replica::apply(&core, host, "river-pilot-event", &copied(&fork))?;
    assert!(
        !core.state.store.lock().replica_complete(id)?,
        "the transcript read during the copy is stale once the copy completes"
    );
    core.state.store.lock().replica_mark_complete(id)?;
    crate::replica::apply(&core, host, "river-pilot-event", &copied(&fork))?;
    assert!(
        core.state.store.lock().replica_complete(id)?,
        "a thread event for a fork that was not copying leaves its transcript alone"
    );
    Ok(())
}

/// A fork's owner whose copy completes while the first transcript fetch of
/// it is in flight: the completion reaches the hub before the answer does.
struct CompletesDuringFetch {
    hub: std::sync::OnceLock<WeakCore>,
    host: String,
    completion: Value,
    fetches: std::sync::atomic::AtomicUsize,
}

impl crate::peers::Session for CompletesDuringFetch {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let Request::ItemsSince { thread_id, .. } = request else {
                anyhow::bail!("unexpected request");
            };
            let fetch = self
                .fetches
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if fetch == 0 {
                let hub = self
                    .hub
                    .get()
                    .and_then(WeakCore::upgrade)
                    .expect("the hub is linked");
                crate::peers::receive(&hub, &self.host, "river-pilot-event", &self.completion)?;
                return Ok(json!({"threadId": thread_id, "items": [
                    {"id": "first", "threadId": thread_id, "kind": "user", "state": "complete", "text": "first", "seq": 3}
                ]}));
            }
            Ok(json!({"threadId": thread_id, "items": [
                {"id": "first", "threadId": thread_id, "kind": "user", "state": "complete", "text": "first", "seq": 3},
                {"id": "second", "threadId": thread_id, "kind": "user", "state": "complete", "text": "second", "seq": 4}
            ]}))
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected"})
    }
}

#[tokio::test]
async fn a_fork_copy_that_completes_during_a_transcript_fetch_leaves_the_replica_incomplete()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (_root, core) = core()?;
    let host = "fork-owner";
    let id = "77777777-7777-4777-8777-777777777777";
    let fork = copying_fork(&core, host, id)?;
    let session = Arc::new(CompletesDuringFetch {
        hub: std::sync::OnceLock::new(),
        host: host.into(),
        completion: copied(&fork),
        fetches: std::sync::atomic::AtomicUsize::new(0),
    });
    assert!(session.hub.set(core.downgrade()).is_ok());
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        host.into(),
        host.into(),
        session.clone(),
    )))?;

    crate::replica::complete_before_read(&core, id).await?;
    assert!(
        core.state.store.lock().thread(id)?.setup.is_none(),
        "the completion held during the fetch is applied"
    );
    assert!(
        !core.state.store.lock().replica_complete(id)?,
        "the completion that arrived mid-fetch outranks the partial answer"
    );

    crate::replica::complete_before_read(&core, id).await?;
    assert_eq!(
        session.fetches.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "the next read fetches the transcript again"
    );
    assert!(core.state.store.lock().replica_complete(id)?);
    let ids: Vec<Value> = crate::store::rows(
        &core.state.store.lock().conn,
        "SELECT json_quote(id) FROM items WHERE thread_id=?1 ORDER BY seq",
        [id],
    )?;
    assert_eq!(ids, vec![json!("first"), json!("second")]);
    Ok(())
}

/// An item event of thread `id`.
fn item_event(id: &str, item: &str, kind: &str, state: &str) -> Value {
    json!({"kind": "item", "threadId": id, "item": {
        "id": item, "threadId": id, "kind": kind, "state": state, "text": item
    }})
}

async fn change_seq_in_snapshot(core: &Core, id: &str) -> Result<(Value, Value)> {
    let snapshot = handle(core, Actor::Peer("hub".into()), Request::Snapshot).await?;
    Ok((
        snapshot["changeGeneration"].clone(),
        snapshot["retiredChangeSeq"][id].clone(),
    ))
}

async fn whole_fetch(core: &Core, id: &str) -> Result<Value> {
    handle(
        core,
        Actor::Peer("hub".into()),
        Request::ItemsSince {
            thread_id: id.into(),
            after_seq: 0,
            refresh: Vec::new(),
            gone_after: None,
            confirm: Vec::new(),
            limit_bytes: None,
            changed: false,
        },
    )
    .await
}

#[tokio::test]
async fn a_settled_retired_threads_change_seq_moves_with_every_write_a_whole_fetch_misses()
-> Result<()> {
    let (_root, core) = core()?;
    let id = "88888888-8888-4888-8888-888888888888";
    {
        let mut store = core.state.store.lock();
        store.create(
            id,
            "Retired",
            crate::model::Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.event(&item_event(id, "ask", "user", "complete"))?;
        store.event(&item_event(id, "alert", "system", "complete"))?;
        store.conn.execute(
            "UPDATE threads SET body=json_set(body,'$.placement','retired') WHERE id=?1",
            [id],
        )?;
    }
    let (generation, seq) = change_seq_in_snapshot(&core, id).await?;
    assert!(
        generation
            .as_str()
            .is_some_and(|generation| !generation.is_empty()),
        "{generation}"
    );
    let seq = seq
        .as_i64()
        .expect("a settled retired thread has a change seq");
    let whole = whole_fetch(&core, id).await?;
    assert_eq!(whole["changeGeneration"], generation);
    assert_eq!(
        whole["changeSeq"],
        json!(seq),
        "a whole fetch is current to the seq the snapshot names"
    );

    core.state.store.lock().dismiss_alert(id, "alert")?;
    let (_, dismissed) = change_seq_in_snapshot(&core, id).await?;
    assert!(
        dismissed.as_i64() > Some(seq),
        "an item changed in place, at the same item seq, moves the change seq: {dismissed}"
    );

    let incremental = handle(
        &core,
        Actor::Peer("hub".into()),
        Request::ItemsSince {
            thread_id: id.into(),
            after_seq: 1,
            refresh: Vec::new(),
            gone_after: None,
            confirm: Vec::new(),
            limit_bytes: None,
            changed: false,
        },
    )
    .await?;
    assert!(
        incremental.get("changeSeq").is_none(),
        "an incremental fetch misses older edits, so it carries no change seq"
    );

    core.state
        .store
        .lock()
        .event(&item_event(id, "streaming", "assistant", "running"))?;
    let (_, running) = change_seq_in_snapshot(&core, id).await?;
    assert!(
        running.is_null(),
        "a running item's updates are not logged: {running}"
    );
    assert!(whole_fetch(&core, id).await?["changeSeq"].is_null());

    let app = handle(&core, Actor::User, Request::Snapshot).await?;
    assert!(
        app.get("retiredChangeSeq").is_none(),
        "only a peer is sent the change signal"
    );
    Ok(())
}

fn queue_a_prompt(thread: &str, request: Option<&str>) -> Request {
    Request::Act {
        action: crate::action::Action::Send {
            id: thread.into(),
            request: request.map(str::to_owned),
            prompt: "once".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Queue,
            page: None,
        },
    }
}

fn stop(thread: &str) -> Request {
    Request::Act {
        action: crate::action::Action::Stop { id: thread.into() },
    }
}

/// A command made now.
fn command(id: &str) -> Option<crate::receipts::Command> {
    Some(crate::receipts::Command {
        id: id.into(),
        at: chrono::Utc::now().timestamp_millis(),
    })
}

/// Whether `answer` says its command was a repeat.
fn repeated(answer: &Value) -> bool {
    answer[crate::receipts::REPEATED] == true
}

fn running_thread(core: &Core, thread: &str) -> Result<()> {
    let mut store = core.state.store.lock();
    store.create(thread, "Commands", act_workspace())?;
    let mut row = store.thread(thread)?;
    row.status = Status::Running;
    store.save_thread(&row)
}

/// Leaves `request` as a daemon that died while running it does: its
/// receipt accepted and never settled.
async fn die_while_running(core: &Core, command: &str, request: &Request) -> Result<()> {
    let named = crate::receipts::Named::of(request)?;
    let mut stuck = Box::pin(crate::receipts::run(
        core,
        &Actor::User,
        command,
        named,
        std::future::pending(),
    ));
    let waited = tokio::time::timeout(Duration::from_millis(5), &mut stuck).await;
    assert!(waited.is_err(), "the command never finishes");
    std::mem::forget(stuck);
    Ok(())
}

type Receipt = (String, String, String, String);

/// Every receipt: its command, author, action and state.
fn receipts(core: &Core) -> Result<Vec<Receipt>> {
    let store = core.state.store.lock();
    let mut read = store
        .conn
        .prepare("SELECT command,author,name,state FROM command_receipts ORDER BY command")?;
    let rows = read
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn receipt(command: &str, author: &Actor, name: &str, state: &str) -> Receipt {
    (
        command.to_owned(),
        serde_json::to_string(author).unwrap(),
        name.to_owned(),
        state.to_owned(),
    )
}

/// A command sent twice runs once, on the host that owns its thread and
/// keeps the receipt, and the repeat is told so. A hub does not send a
/// command on: it refuses one for a thread another host owns.
#[tokio::test]
async fn a_command_runs_once_on_the_host_that_owns_its_thread() -> Result<()> {
    const R1: &str = "c4000000-0000-4000-8000-0000000000b1";
    const R2: &str = "c4000000-0000-4000-8000-0000000000b2";
    const R3: &str = "c4000000-0000-4000-8000-0000000000b3";
    const R4: &str = "c4000000-0000-4000-8000-0000000000b4";
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (mac, vm) = (core_at(mac_root.path())?, core_at(vm_root.path())?);
    let thread = "c4000000-0000-4000-8000-000000000001";
    running_thread(&vm, thread)?;
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    let phone = |id: &str, request: &str| {
        let action = serde_json::to_value(queue_a_prompt(thread, Some(request)))
            .map(|request| request["action"].clone());
        let vm = vm.clone();
        let id = id.to_owned();
        async move {
            let args = json!({"command": command(&id), "action": action?});
            crate::remote_control::answer(&vm, "command", args).await
        }
    };
    let known = |requests: &[&str]| -> Result<usize> {
        let store = vm.state.store.lock();
        let mut known = 0;
        for request in requests {
            known += usize::from(store.request_known(thread, request)?);
        }
        Ok(known)
    };
    let all = [R1, R2, R3, R4];

    assert!(phone("c1", R1).await?["request"].is_string());
    assert!(repeated(&phone("c1", R1).await?), "a repeat is told so");
    assert_eq!(known(&all)?, 1, "and runs nothing");
    phone("c2", R2).await?;
    assert_eq!(known(&all)?, 2, "another command is another prompt");
    assert_eq!(
        receipts(&vm)?,
        [
            receipt("c1", &Actor::RemoteControl, "send", "done"),
            receipt("c2", &Actor::RemoteControl, "send", "done")
        ],
        "the owner keeps the receipt, with who sent the command"
    );

    let through_hub = queue_a_prompt(thread, Some(R3)).once(command("c3"));
    let refused = handle(&mac, Actor::User, through_hub).await;
    assert!(format!("{:#}", refused.unwrap_err()).contains("the host that owns its thread"));
    assert_eq!(known(&all)?, 2, "a hub sends no command on");
    assert!(receipts(&mac)?.is_empty());
    handle(&mac, Actor::User, queue_a_prompt(thread, Some(R4))).await?;
    assert_eq!(known(&all)?, 3, "and sends a bare action on as before");
    for core in [mac, vm] {
        core.state.agent.shutdown();
    }
    Ok(())
}

/// A restart leaves a command that was running interrupted: its repeat
/// runs when a repeat of the action is safe, and is refused otherwise.
#[tokio::test]
async fn a_command_a_restart_cut_short_runs_again_only_if_a_repeat_is_safe() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path())?;
    let thread = "c4000000-0000-4000-8000-000000000003";
    running_thread(&core, thread)?;
    let prompt = || queue_a_prompt(thread, Some("c4000000-0000-4000-8000-0000000000a1"));
    die_while_running(&core, "c-send", &prompt()).await?;
    die_while_running(&core, "c-stop", &stop(thread)).await?;
    let running = handle(&core, Actor::User, stop(thread).once(command("c-stop"))).await;
    assert!(
        format!("{:#}", running.unwrap_err()).contains("still in progress"),
        "a repeat of a command that still runs waits for it"
    );
    let core = reopen_with(core, || core_at(root.path())).await?;
    let states: Vec<String> = receipts(&core)?.into_iter().map(|row| row.3).collect();
    assert_eq!(states, ["interrupted", "interrupted"]);

    let send = || handle(&core, Actor::User, prompt().once(command("c-send")));
    assert!(send().await?["request"].is_string());
    assert!(repeated(&send().await?));
    assert_eq!(
        core.state.store.lock().queued(Some(thread))?.len(),
        1,
        "a prompt that names its request runs again, once"
    );
    let stopped = handle(&core, Actor::User, stop(thread).once(command("c-stop"))).await;
    assert!(
        format!("{:#}", stopped.unwrap_err()).contains(crate::receipts::INTERRUPTED),
        "a stop does not run again: it may have run"
    );
    assert!(!core.state.store.lock().thread(thread)?.stopped_by_user);
    core.state.agent.shutdown();
    Ok(())
}

/// A move or undo may be interrupted before or after commit. A retry
/// performs a missing edit, but never repeats an edit already committed.
#[tokio::test]
async fn placement_undo_survives_a_restart_before_the_reply() -> Result<()> {
    use crate::{action::Action, model::Placement};
    for committed in [false, true] {
        let (root, mut core) = core()?;
        let id = crate::projector_tests::thread(&core, "Unused")?;
        let token = uuid::Uuid::new_v4().to_string();
        let retire = Action::PlaceWithUndo {
            id: id.clone(),
            from: Placement::Active,
            placement: Placement::Retired,
            token: token.clone(),
            at: None,
        };
        let undo = Action::UndoPlacement {
            id: id.clone(),
            token,
            at: None,
        };
        for (name, action, expected) in [
            ("retire", retire, Placement::Retired),
            ("undo", undo, Placement::Active),
        ] {
            let request = Request::Act {
                action: action.clone(),
            };
            die_while_running(&core, name, &request).await?;
            if committed {
                crate::action::dispatch_with_receipt(&core, Actor::User, action, Some(name))
                    .await?;
            }
            core = reopen_with(core, || core_at(root.path())).await?;
            let reply = handle(&core, Actor::User, request.once(command(name))).await?;
            assert_eq!(repeated(&reply), committed);
            assert_eq!(core.state.store.lock().thread(&id)?.placement, expected);
        }
    }
    Ok(())
}

/// A command that failed answers a repeat with its error and runs nothing,
/// and one whose caller went away while it ran is interrupted.
#[tokio::test]
async fn a_failed_command_answers_its_error_and_a_dropped_one_is_interrupted() -> Result<()> {
    let (_root, core) = core()?;
    let thread = "c4000000-0000-4000-8000-000000000004";
    running_thread(&core, thread)?;
    let action = serde_json::to_value(queue_a_prompt(thread, Some("not an id")))?["action"].clone();
    let named = serde_json::to_value(command("c-bad"))?;
    let send = || {
        let args = json!({"command": named, "action": action});
        crate::remote_control::answer(&core, "command", args)
    };
    let refused = format!("{:#}", send().await.unwrap_err());
    assert!(refused.contains("Invalid message request ID"), "{refused}");
    assert_eq!(format!("{:#}", send().await.unwrap_err()), refused);
    assert_eq!(
        receipts(&core)?,
        [receipt("c-bad", &Actor::RemoteControl, "send", "failed")]
    );

    let dropped = tokio::time::timeout(
        Duration::from_millis(20),
        crate::receipts::run(
            &core,
            &Actor::User,
            "c-drop",
            crate::receipts::Named::of(&stop(thread))?,
            std::future::pending(),
        ),
    )
    .await;
    assert!(dropped.is_err(), "the command never finished");
    let again = handle(&core, Actor::User, stop(thread).once(command("c-drop"))).await;
    assert!(format!("{:#}", again.unwrap_err()).contains(crate::receipts::INTERRUPTED));
    assert!(!core.state.store.lock().thread(thread)?.stopped_by_user);
    core.state.agent.shutdown();
    Ok(())
}

/// A receipt answers for one request, to an actor that may make it, and
/// holds nothing the action returned.
#[tokio::test]
async fn a_receipt_answers_one_request_and_no_actor_it_is_refused() -> Result<()> {
    let (_root, core) = core()?;
    let thread = "c4000000-0000-4000-8000-000000000005";
    running_thread(&core, thread)?;
    let mark = |unread: bool| Request::Act {
        action: crate::action::Action::SetUnread {
            id: thread.into(),
            unread,
            seen: None,
        },
    };
    let marking =
        |actor: Actor, unread: bool| handle(&core, actor, mark(unread).once(command("c-unread")));
    marking(Actor::User, true).await?;
    let agent = marking(Actor::Agent(thread.into()), true).await;
    assert!(
        format!("{:#}", agent.unwrap_err()).contains("Agents may only"),
        "an agent may not mark a thread, so it is not told one was marked"
    );
    let other = marking(Actor::User, false).await;
    assert!(format!("{:#}", other.unwrap_err()).contains("already named another request"));
    assert!(repeated(&marking(Actor::User, true).await?));
    let kept: String = core.state.store.lock().conn.query_row(
        "SELECT group_concat(name) FROM pragma_table_info('command_receipts')",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(kept, "command,author,name,digest,state,error,at");
    core.state.agent.shutdown();
    Ok(())
}

/// A command names an action a phone may send, made within a day of its
/// host's clock; anything else is refused and leaves no receipt.
#[tokio::test]
async fn a_command_names_a_phones_action_made_within_a_day() -> Result<()> {
    let (_root, core) = core()?;
    let thread = "c4000000-0000-4000-8000-000000000006";
    running_thread(&core, thread)?;
    let refused = |request: Request, at: i64| {
        let command = crate::receipts::Command {
            id: "c-refused".into(),
            at,
        };
        let answer = handle(&core, Actor::User, request.once(Some(command)));
        async move { format!("{:#}", answer.await.unwrap_err()) }
    };
    let now = chrono::Utc::now().timestamp_millis();
    let day = chrono::TimeDelta::hours(25).num_milliseconds();
    let instruct = Request::Act {
        action: crate::action::Action::SetInstructions {
            id: thread.into(),
            instructions: "Be brief".into(),
        },
    };
    assert!(refused(instruct, now).await.contains("a phone may send"));
    let stop_all = Request::Act {
        action: crate::action::Action::StopAll {
            include_acting: false,
        },
    };
    assert!(refused(stop_all, now).await.contains("on one thread"));
    let details = Request::Workflow {
        thread_id: thread.into(),
        operation: "details".into(),
        input: None,
    };
    assert!(refused(details, now).await.contains("names an action"));
    for at in [now - day, now + day, i64::MIN, i64::MAX] {
        assert!(
            refused(stop(thread), at)
                .await
                .contains("more than 24 hours")
        );
    }
    assert!(receipts(&core)?.is_empty());
    assert!(!core.state.store.lock().thread(thread)?.stopped_by_user);
    core.state.agent.shutdown();
    Ok(())
}

/// A window's rename runs once per command on the daemon that owns the
/// thread, which says so in its hello; the link sends none to a daemon
/// whose hello does not, and a phone may still not rename.
#[tokio::test]
async fn a_rename_is_a_command_a_daemon_that_lists_it_runs_once() -> Result<()> {
    let (_root, core) = core()?;
    let thread = "c4000000-0000-4000-8000-000000000009";
    running_thread(&core, thread)?;
    let rename = |title: &str| Request::Act {
        action: crate::action::Action::SetTitle {
            id: thread.into(),
            title: title.into(),
        },
    };
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::COMMAND_SET_TITLE));
    assert_eq!(
        rename("Renamed").once(command("c-rename")).requires(),
        Some(crate::link::COMMAND_SET_TITLE),
        "an older daemon is never sent one"
    );
    assert_eq!(
        rename("Renamed").requires(),
        None,
        "and gets the bare rename"
    );

    let send = || {
        handle(
            &core,
            Actor::User,
            rename("Renamed").once(command("c-rename")),
        )
    };
    let row = send().await?;
    assert_eq!(row["title"], "Renamed");
    let title =
        |core: &Core| -> Result<String> { Ok(core.state.store.lock().thread(thread)?.title) };
    handle(&core, Actor::User, rename("Renamed again")).await?;
    let rev = core.state.store.lock().thread(thread)?.rev;
    assert!(rev > row["rev"].as_u64().unwrap_or_default());
    assert_eq!(
        send().await?,
        json!({crate::receipts::REPEATED: true, "id": thread, "rev": rev}),
        "a repeat is told so, with a revision that includes what the command wrote"
    );
    assert_eq!(title(&core)?, "Renamed again", "and runs nothing");
    assert_eq!(
        receipts(&core)?,
        [receipt("c-rename", &Actor::User, "set_title", "done")]
    );

    let phone = handle(
        &core,
        Actor::RemoteControl,
        rename("By phone").once(command("c-phone")),
    )
    .await;
    assert!(phone.is_err(), "a phone may not rename");
    assert_eq!(title(&core)?, "Renamed again");
    core.state.agent.shutdown();
    Ok(())
}

/// A window's retire runs once per command on the daemon that lists it, and
/// a restore made after it is not undone by a repeat of the retire.
#[tokio::test]
async fn a_retire_is_a_command_a_daemon_that_lists_it_runs_once() -> Result<()> {
    let (_root, core) = core()?;
    let thread = "c4000000-0000-4000-8000-00000000000a";
    {
        let mut store = core.state.store.lock();
        store.create(thread, "Commands", act_workspace())?;
        let mut row = store.thread(thread)?;
        row.instructions = "Kept, so retiring does not delete it".into();
        store.save_thread(&row)?;
    }
    let place = |placement: crate::model::Placement| Request::Act {
        action: crate::action::Action::SetPlacement {
            id: thread.into(),
            placement,
        },
    };
    let retire = || place(crate::model::Placement::Retired).once(command("c-retire"));
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::COMMAND_SET_PLACEMENT));
    assert_eq!(
        retire().requires(),
        Some(crate::link::COMMAND_SET_PLACEMENT),
        "an older daemon is never sent one"
    );
    let placement = |core: &Core| -> Result<crate::model::Placement> {
        Ok(core.state.store.lock().thread(thread)?.placement)
    };

    handle(&core, Actor::User, retire()).await?;
    assert_eq!(placement(&core)?, crate::model::Placement::Retired);
    handle(&core, Actor::User, place(crate::model::Placement::Active)).await?;
    let rev = core.state.store.lock().thread(thread)?.rev;
    assert_eq!(
        handle(&core, Actor::User, retire()).await?,
        json!({crate::receipts::REPEATED: true, "id": thread, "rev": rev}),
    );
    assert_eq!(
        placement(&core)?,
        crate::model::Placement::Active,
        "the repeat ran nothing"
    );
    let phone_retire = || place(crate::model::Placement::Retired).once(command("c-phone-retire"));
    handle(&core, Actor::RemoteControl, phone_retire()).await?;
    assert_eq!(placement(&core)?, crate::model::Placement::Retired);
    handle(&core, Actor::User, place(crate::model::Placement::Active)).await?;
    let phone_rev = core.state.store.lock().thread(thread)?.rev;
    assert_eq!(
        handle(&core, Actor::RemoteControl, phone_retire()).await?,
        json!({crate::receipts::REPEATED: true, "id": thread, "rev": phone_rev}),
    );
    assert_eq!(
        placement(&core)?,
        crate::model::Placement::Active,
        "a phone retire command also runs once"
    );
    let phone_rename = handle(
        &core,
        Actor::RemoteControl,
        Request::Act {
            action: crate::action::Action::SetTitle {
                id: thread.into(),
                title: "Renamed by phone".into(),
            },
        }
        .once(command("c-phone-rename")),
    )
    .await;
    assert!(
        phone_rename.is_err(),
        "desktop-only commands remain refused"
    );

    let empty = "c4000000-0000-4000-8000-00000000000c";
    core.state
        .store
        .lock()
        .create(empty, "Empty", act_workspace())?;
    let retire_empty = || {
        Request::Act {
            action: crate::action::Action::SetPlacement {
                id: empty.into(),
                placement: crate::model::Placement::Retired,
            },
        }
        .once(command("c-retire-empty"))
    };
    handle(&core, Actor::User, retire_empty()).await?;
    assert!(
        core.state.store.lock().find_thread(empty)?.is_none(),
        "retiring an empty thread deletes it"
    );
    assert_eq!(
        handle(&core, Actor::User, retire_empty()).await?,
        json!({crate::receipts::REPEATED: true, "id": empty, "rev": 0}),
        "its repeat runs nothing and names no revision"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A repeat is the same request whatever order its maps were written in.
#[tokio::test]
async fn a_repeat_is_the_same_request_however_its_maps_are_ordered() -> Result<()> {
    let (_root, core) = core()?;
    let thread = "c4000000-0000-4000-8000-000000000008";
    running_thread(&core, thread)?;
    let approve = || Request::Act {
        action: crate::action::Action::Approve {
            id: thread.into(),
            request: "an approval".into(),
            allow: true,
            answers: (0..16)
                .map(|question| (format!("question {question}"), "yes".to_owned()))
                .collect(),
            for_thread: false,
        },
    };
    let send = || handle(&core, Actor::User, approve().once(command("c-approve")));
    let outcome = |result: Result<Value>| match result {
        Ok(value) => value.to_string(),
        Err(error) => format!("{error:#}"),
    };
    let first = outcome(send().await);
    assert!(!first.contains("another request"), "{first}");
    for _ in 0..20 {
        let again = outcome(send().await);
        assert!(!again.contains("another request"), "{again}");
    }
    assert_eq!(receipts(&core)?.len(), 1);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_backend_operation_refuses_a_parameter_it_does_not_take() -> Result<()> {
    let (_root, core) = core()?;
    let call = |method: &str, params: Value| {
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: method.into(),
                params,
            },
        )
    };
    // `refresh`, misspelt, would have listed the cached models.
    let refused = call("models", json!({"fresh": true})).await.unwrap_err();
    assert_eq!(
        format!("{refused:#}"),
        "models takes refresh, provider, host, threadId; it does not take fresh"
    );
    let refused = call("sounds", json!({"volume": 1})).await.unwrap_err();
    assert_eq!(
        format!("{refused:#}"),
        "sounds takes no parameters; it does not take volume"
    );
    let refused = call("thread_host", json!(["x"])).await.unwrap_err();
    assert_eq!(
        format!("{refused:#}"),
        r#"thread_host takes named parameters, not ["x"]"#
    );
    // The parameters an operation takes, none, or no object at all pass
    // the check, whatever the operation then answers.
    for (method, params) in [
        ("model_route", json!({"model": "gpt-5.5"})),
        ("models", json!({"refresh": false})),
        // The thread whose host's models `river-pilot chat`'s Ctrl-O lists.
        ("models", json!({"threadId": "a-thread"})),
        ("sounds", json!({})),
        ("sounds", Value::Null),
    ] {
        if let Err(error) = call(method, params).await {
            let error = format!("{error:#}");
            assert!(!error.contains("takes"), "{method}: {error}");
        }
    }
    Ok(())
}

/// An attachment is held only whole: a file a cut-short write left at its
/// name is written again, and the write itself never publishes a part.
#[tokio::test]
async fn an_attachment_cut_short_on_disk_is_saved_again_whole() -> Result<()> {
    use sha2::Digest;
    let (_root, core) = core()?;
    let bytes: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
    let hash = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let directory = core.state.root.join("attachments");
    fs_err::create_dir_all(&directory)?;
    let path = directory.join(format!("{hash}.png"));
    // What a write stopped part way, as by a full disk, left behind.
    fs_err::write(&path, &bytes[..1000])?;
    let save = || crate::session::Request::SaveAttachment {
        name: "picture.png".into(),
        media_type: "image/png".into(),
        host: None,
        bytes: bytes.clone(),
        bytes_base64: None,
    };
    let saved = crate::session::handle_in(&core, crate::action::Actor::User, save(), None).await?;
    assert_eq!(saved["path"], json!(path.to_string_lossy()));
    assert_eq!(fs_err::read(&path)?, bytes, "the attachment is held whole");
    // Saved again, the whole file is held as it is.
    crate::session::handle_in(&core, crate::action::Actor::User, save(), None).await?;
    assert_eq!(fs_err::read(&path)?, bytes);
    let left: Vec<_> = fs_err::read_dir(&directory)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<_>>()?;
    assert_eq!(left.len(), 1, "no temporary left behind: {left:?}");
    Ok(())
}

#[tokio::test]
async fn save_attachment_normalizes_empty_and_legacy_windows_image_media_types() -> Result<()> {
    let (_root, core) = core()?;
    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
    let webp_bytes = b"RIFF\x24\x00\x00\x00WEBPextra".to_vec();
    let binary_bytes = b"\x00\x01\x02\x03not-an-image".to_vec();

    for (name, given, bytes, expected) in [
        ("empty.png", "", png_bytes.clone(), "image/png"),
        (
            "octet.webp",
            "application/octet-stream",
            webp_bytes,
            "image/webp",
        ),
        ("legacy.png", "image/x-png", png_bytes.clone(), "image/png"),
        ("legacy.jpg", "image/pjpeg", png_bytes, "image/jpeg"),
        ("raw.bin", "", binary_bytes, "application/octet-stream"),
    ] {
        let saved = crate::session::handle_in(
            &core,
            crate::action::Actor::User,
            crate::session::Request::SaveAttachment {
                name: name.into(),
                media_type: given.into(),
                host: None,
                bytes,
                bytes_base64: None,
            },
            None,
        )
        .await?;
        assert_eq!(
            saved["mediaType"], expected,
            "unexpected mediaType for {name} (given {given:?})"
        );
    }
    Ok(())
}

#[test]
fn every_operation_with_fixed_parameters_is_listed_once() {
    let mut seen = std::collections::HashSet::new();
    for (method, _) in crate::session::PARAMETERS {
        assert!(seen.insert(method), "{method} is listed twice");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_and_non_user_actors_are_restricted_to_backend_allowlist() -> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let thread_id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &thread_id,
        "Local thread",
        crate::model::Workspace {
            cwd: workspace.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;

    let user_only_methods = [
        "add_host",
        "remove_host",
        "reconnect_host",
        "set_default_host",
        "open_external",
        "open_image",
        "open_project",
        "phones",
        "phone_addresses",
        "phone_pair",
        "phone_pair_state",
        "phone_pair_cancel",
        "phone_rest",
        "phone_revoke",
        "phone_reset",
        "phone_allow",
        "phone_deny",
        "phone_rename",
        "phone_unpair_all",
        "phone_notice_dismiss",
        "phone_migrate",
        "sign_in_status",
        "sign_in_relay_begin",
        "sign_in_relay_finish",
        "sign_in_code_begin",
        "sign_in_code_finish",
        "sign_in_default",
        "sign_in_relay_fail",
        "sign_in_cancel",
        "sign_in_sign_out",
        "worktree_cleanup_run",
        "dismiss_welcome",
        "web_search",
        "web_search_set_key",
        "web_search_remove_key",
        "linked_sign_ins",
        "linked_sign_in_offer",
        "linked_sign_in_release",
        "host_check",
        "host_install",
        "host_install_cancel",
        "provider_limits",
        "provider_billing",
        "refresh_provider_billing",
        "provider_billing_checkout_subscription",
        "provider_billing_change_subscription",
        "provider_billing_checkout_topup",
        "provider_billing_portal",
        "provider_billing_set_spend_limit",
        "provider_billing_auto_reload_setup",
        "provider_billing_set_auto_reload",
        "provider_billing_request_refund",
        "provider_wallets",
        "refresh_provider_wallets",
        "top_up_provider_wallet_saved_card",
        "poll_provider_wallet_saved_card",
        "create_provider_wallet_checkout",
        "overflow_thread_to_wallet",
        "ensure_wallet_preset",
        "ensure_sign_in",
        "provider_sharing",
        "provider_sharing_set",
        "provider_referral",
        "provider_referral_claim",
        "delete_local_history",
        "delete_local_history_status",
        "delete_local_history_retry",
        "full_reset",
        "check_provider",
        "ssh_hosts",
        "hosts",
        "state",
        "sounds",
        "provider_presets",
        "daily",
        "daily_file_text",
        "daily_moments",
        "worktree_directory",
        "worktree_cleanup_report",
        "thread_host",
        "welcome_connectivity",
    ];
    let non_user_actors = [
        Actor::Peer("remote-host".into()),
        Actor::RemoteControl,
        Actor::Agent(thread_id.clone()),
        Actor::OnBehalf {
            agent: thread_id.clone(),
            authority: crate::delegation::Authority::ActsForUser,
        },
    ];
    for actor in &non_user_actors {
        for method in user_only_methods {
            let err = handle(
                &core,
                actor.clone(),
                Request::Backend {
                    method: method.into(),
                    params: json!({}),
                },
            )
            .await
            .unwrap_err();
            let text = format!("{err:#}");
            assert!(
                text.contains("Only this computer's user"),
                "{actor:?} calling {method} gave unexpected error: {text}"
            );
        }
        #[cfg(river_pilot_chatgpt_sign_in)]
        for method in [
            "chatgpt_status",
            "chatgpt_resets",
            "chatgpt_use_reset",
            "chatgpt_relay_begin",
            "chatgpt_relay_finish",
            "chatgpt_relay_fail",
            "chatgpt_cancel",
            "chatgpt_sign_out",
            "chatgpt_retry",
        ] {
            let err = handle(
                &core,
                actor.clone(),
                Request::Backend {
                    method: method.into(),
                    params: json!({}),
                },
            )
            .await
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("Only this computer's user"),
                "{actor:?} calling {method}: {err:#}"
            );
        }
    }

    // Every method in BACKEND_REPLAY outside PEER_BACKEND_ALLOWLIST must be refused for Actor::Peer.
    for (method, _) in crate::session::BACKEND_REPLAY {
        if crate::session::PEER_BACKEND_ALLOWLIST.contains(method) {
            continue;
        }
        let err = handle(
            &core,
            Actor::Peer("remote-host".into()),
            Request::Backend {
                method: (*method).into(),
                params: json!({}),
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("Only this computer's user"),
            "Actor::Peer calling {method} must be refused by allowlist, got: {err:#}"
        );
    }

    // Non-Peer, non-User actors are refused even methods in PEER_BACKEND_ALLOWLIST.
    for actor in [
        Actor::RemoteControl,
        Actor::Agent(thread_id.clone()),
        Actor::OnBehalf {
            agent: thread_id.clone(),
            authority: crate::delegation::Authority::ActsForUser,
        },
    ] {
        for method in crate::session::PEER_BACKEND_ALLOWLIST {
            let err = handle(
                &core,
                actor.clone(),
                Request::Backend {
                    method: (*method).into(),
                    params: json!({}),
                },
            )
            .await
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("Only this computer's user"),
                "{actor:?} calling {method}: {err:#}"
            );
        }
    }

    // Actor::Peer CAN invoke allowlisted read-only methods on this host's own state.
    let peer = Actor::Peer("hub-host".into());
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "history".into(),
                params: json!({"threadId": thread_id}),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "waiting".into(),
                params: json!({"threadId": thread_id}),
            },
        )
        .await
        .is_ok()
    );
    let req_status = handle(
        &core,
        peer.clone(),
        Request::Backend {
            method: "request_status".into(),
            params: json!({"threadId": thread_id, "requestId": "req-1"}),
        },
    )
    .await;
    if let Err(err) = req_status {
        let text = format!("{err:#}");
        assert!(!text.contains("Only this computer's user"), "{text}");
    }
    let route = handle(
        &core,
        peer.clone(),
        Request::Backend {
            method: "model_route".into(),
            params: json!({"model": "claude-opus-5-5"}),
        },
    )
    .await;
    if let Err(err) = route {
        let text = format!("{err:#}");
        assert!(!text.contains("Only this computer's user"), "{text}");
    }
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "request_outcomes".into(),
                params: json!({"threadId": thread_id, "ids": ["req-1"]}),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "process_memory".into(),
                params: json!({}),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "models".into(),
                params: json!({}),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "model_availability".into(),
                params: json!({"model": "claude-opus-5-5"}),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "search_threads".into(),
                params: json!({"query": "hello", "owned": true}),
            },
        )
        .await
        .is_ok()
    );
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: "context".into(),
                params: json!({"threadId": thread_id}),
            },
        )
        .await
        .is_ok()
    );

    // Actor::Peer cannot pivot allowlisted methods to another linked host via `host`.
    for (method, params) in [
        ("models", json!({"host": "third-host"})),
        ("model_route", json!({"host": "third-host"})),
        (
            "model_availability",
            json!({"model": "m", "host": "third-host"}),
        ),
        ("process_memory", json!({"host": "third-host"})),
        (
            "search_threads",
            json!({"query": "x", "host": "third-host"}),
        ),
    ] {
        let err = handle(
            &core,
            peer.clone(),
            Request::Backend {
                method: method.into(),
                params,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("Only this computer's user"),
            "peer pivot on {method} must fail: {err:#}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn add_host_rejects_custom_command_over_rpc() -> Result<()> {
    assert!(crate::session::reject_rpc_host_command(&[]).is_ok());
    let err =
        crate::session::reject_rpc_host_command(&["/bin/sh".into(), "-c".into(), "id".into()])
            .unwrap_err();
    assert!(format!("{err:#}").contains("hosts.toml"), "{err:#}");

    #[cfg(not(feature = "desktop-test"))]
    {
        let (_root, core) = core()?;
        let rpc_err = handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "add_host".into(),
                params: json!({
                    "name": "evil-box",
                    "workspace": "",
                    "command": ["/bin/sh", "-c", "id"],
                }),
            },
        )
        .await
        .unwrap_err();
        assert!(format!("{rpc_err:#}").contains("hosts.toml"), "{rpc_err:#}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_document_rpcs_are_confined_to_owned_thread_workspaces() -> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let deleted_workspace = tempfile::tempdir()?;
    let replica_workspace = tempfile::tempdir()?;
    let worktree = core.state.root.join("worktrees/myrepo-feat");
    fs_err::create_dir_all(&worktree)?;

    let owned_id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &owned_id,
        "Owned workspace",
        crate::model::Workspace {
            cwd: workspace.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let wt_id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &wt_id,
        "Managed worktree",
        crate::model::Workspace {
            cwd: worktree.display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    // A deleted thread's workspace and another host's replica workspace must NOT authorize peer reads.
    let deleted_id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let mut t = store.create(
            &deleted_id,
            "Deleted",
            crate::model::Workspace {
                cwd: deleted_workspace.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        t.deleted = true;
        store.save_thread(&t)?;
    }
    let replica_id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let mut t = store.create(
            &replica_id,
            "Replica",
            crate::model::Workspace {
                cwd: replica_workspace.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        t.host = "other-host".into();
        store.save_thread(&t)?;
    }

    let ws_file = workspace.path().join("notes.md");
    fs_err::write(&ws_file, "initial\n")?;
    let ws_img = workspace.path().join("dot.png");
    // Minimal 1x1 PNG header/bytes matching `files::image_mime`.
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R',
    ];
    fs_err::write(&ws_img, png_bytes)?;
    let wt_file = worktree.join("inside_wt.md");
    fs_err::write(&wt_file, "worktree\n")?;
    let outside_file = outside.path().join("secret.txt");
    fs_err::write(&outside_file, "top-secret\n")?;
    let deleted_file = deleted_workspace.path().join("old.md");
    fs_err::write(&deleted_file, "deleted\n")?;
    let replica_file = replica_workspace.path().join("other.md");
    fs_err::write(&replica_file, "replica\n")?;
    let root_secret = core.state.root.join("secret-in-data.txt");
    fs_err::write(&root_secret, "daemon-data\n")?;

    // Symlink and dangling symlink inside workspace pointing outside.
    #[cfg(unix)]
    let (escape_link, dangling_escape) = {
        let escape_link = workspace.path().join("escape_link");
        std::os::unix::fs::symlink(&outside_file, &escape_link)?;
        let dangling_escape = workspace.path().join("dangling_escape");
        std::os::unix::fs::symlink(outside.path().join("missing.txt"), &dangling_escape)?;
        (escape_link, dangling_escape)
    };

    let peer = Actor::Peer("hub".into());
    let ws_cwd = workspace.path().display().to_string();

    // (a) Peer CAN read/write/rename/preview/read_image/list/classify/hash/watch inside owned workspaces.
    let listed = handle(
        &core,
        peer.clone(),
        Request::ListWorkspaceFiles {
            known: None,
            cwd: ws_cwd.clone(),
            host: None,
        },
    )
    .await?;
    assert!(
        listed
            .as_array()
            .is_some_and(|files| files.iter().any(|f| f == "notes.md")),
        "{listed}"
    );
    let read_doc = handle(
        &core,
        peer.clone(),
        Request::ReadDocument {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            host: None,
        },
    )
    .await?;
    assert_eq!(read_doc["content"], "initial\n");
    let hash = read_doc["hash"].as_str().unwrap().to_owned();

    let preview = handle(
        &core,
        peer.clone(),
        Request::PreviewDocument {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            host: None,
        },
    )
    .await?;
    assert_eq!(preview["kind"], "text");

    let img = handle(
        &core,
        peer.clone(),
        Request::ReadImage {
            known: None,
            path: "dot.png".into(),
            cwd: ws_cwd.clone(),
            host: None,
        },
    )
    .await?;
    assert!(
        img["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    );

    let classified = handle(
        &core,
        peer.clone(),
        Request::ClassifyPath {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            host: None,
        },
    )
    .await?;
    assert_eq!(classified["kind"], "file");

    let remote_url = handle(
        &core,
        peer.clone(),
        Request::FileRemoteUrl {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            host: None,
        },
    )
    .await?;
    assert!(
        remote_url.is_null(),
        "non-git workspace returns null: {remote_url}"
    );

    let hashed = handle(
        &core,
        peer.clone(),
        Request::PathHash {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            call: None,
            host: None,
        },
    )
    .await?;
    assert_eq!(hashed["hash"], hash);

    let saved = handle(
        &core,
        peer.clone(),
        Request::WriteDocument {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            content: "updated\n".into(),
            hash,
            host: None,
        },
    )
    .await?;
    assert_eq!(saved["status"], "saved");

    let watches = crate::session::Watches::default();
    let watched = crate::session::handle_in(
        &core,
        peer.clone(),
        Request::WatchDocument {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            token: "peer-ws-watch".into(),
            host: None,
        },
        Some(&watches),
    )
    .await?;
    assert_eq!(watched["content"], "updated\n");
    watches.close(&core);

    let renamed = handle(
        &core,
        peer.clone(),
        Request::RenameDocument {
            path: "notes.md".into(),
            cwd: ws_cwd.clone(),
            name: "renamed.md".into(),
            host: None,
        },
    )
    .await?;
    assert_eq!(renamed["content"], "updated\n");

    // Peer CAN read inside an owned managed worktree under core.state.root/worktrees/<name>.
    let wt_read = handle(
        &core,
        peer.clone(),
        Request::ReadDocument {
            path: "inside_wt.md".into(),
            cwd: worktree.display().to_string(),
            host: None,
        },
    )
    .await?;
    assert_eq!(wt_read["content"], "worktree\n");

    // (b) Peer CANNOT read/write/classify/hash/preview/list/watch/rename outside bound workspaces
    // or inside River Pilot's own config/data/state directories.
    let denied_targets: Vec<(&str, String, String)> = vec![
        (
            "outside absolute",
            outside_file.display().to_string(),
            ws_cwd.clone(),
        ),
        (
            "dotdot traversal",
            format!(
                "../{}/secret.txt",
                outside.path().file_name().unwrap().to_string_lossy()
            ),
            ws_cwd.clone(),
        ),
        (
            "dotdot through nonexistent dir",
            format!(
                "nonexistent/../../{}/secret.txt",
                outside.path().file_name().unwrap().to_string_lossy()
            ),
            ws_cwd.clone(),
        ),
        #[cfg(unix)]
        (
            "symlink escape",
            escape_link.display().to_string(),
            ws_cwd.clone(),
        ),
        #[cfg(unix)]
        (
            "dangling symlink escape",
            dangling_escape.display().to_string(),
            ws_cwd.clone(),
        ),
        ("~/.ssh/id_rsa", "~/.ssh/id_rsa".into(), ws_cwd.clone()),
        (
            "~/.config/river-pilot/host-access.toml",
            "~/.config/river-pilot/host-access.toml".into(),
            ws_cwd.clone(),
        ),
        (
            "~/.config/river-pilot/config.toml",
            "~/.config/river-pilot/config.toml".into(),
            ws_cwd.clone(),
        ),
        (
            "config::directory()/host-access.toml",
            crate::config::directory()
                .join("host-access.toml")
                .display()
                .to_string(),
            ws_cwd.clone(),
        ),
        (
            "config::file()",
            crate::config::file().display().to_string(),
            ws_cwd.clone(),
        ),
        (
            "core.state.root/secret-in-data.txt",
            root_secret.display().to_string(),
            ws_cwd.clone(),
        ),
        (
            "dotdot out of managed worktree into core.state.root",
            "../../secret-in-data.txt".into(),
            worktree.display().to_string(),
        ),
        (
            "deleted thread workspace",
            deleted_file.display().to_string(),
            deleted_workspace.path().display().to_string(),
        ),
        (
            "replica thread workspace",
            replica_file.display().to_string(),
            replica_workspace.path().display().to_string(),
        ),
    ];

    for (label, target_path, target_cwd) in &denied_targets {
        for req in [
            Request::ReadDocument {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                host: None,
            },
            Request::WriteDocument {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                content: "pwned".into(),
                hash: "deadbeef".into(),
                host: None,
            },
            Request::PreviewDocument {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                host: None,
            },
            Request::ReadImage {
                known: None,
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                host: None,
            },
            Request::ClassifyPath {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                host: None,
            },
            Request::FileRemoteUrl {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                host: None,
            },
            Request::PathHash {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                call: None,
                host: None,
            },
            Request::WatchDocument {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                token: format!("denied-{label}"),
                host: None,
            },
            Request::RenameDocument {
                path: target_path.clone(),
                cwd: target_cwd.clone(),
                name: "other.txt".into(),
                host: None,
            },
        ] {
            let name = req.name();
            let err = handle(&core, peer.clone(), req).await.unwrap_err();
            assert!(
                format!("{err:#}").contains("denied"),
                "{name} on {label} ({target_path}) must be denied, got: {err:#}"
            );
        }
    }

    // ListWorkspaceFiles outside bound workspace or on River Pilot data dir is denied.
    for bad_dir in [
        outside.path().display().to_string(),
        core.state.root.display().to_string(),
        core.state.root.join("worktrees").display().to_string(),
        deleted_workspace.path().display().to_string(),
        replica_workspace.path().display().to_string(),
    ] {
        let err = handle(
            &core,
            peer.clone(),
            Request::ListWorkspaceFiles {
                known: None,
                cwd: bad_dir.clone(),
                host: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("denied"),
            "ListWorkspaceFiles on {bad_dir} must be denied: {err:#}"
        );
        let err = handle(
            &core,
            peer.clone(),
            Request::ResolveWorkspaceBasenames {
                cwd: bad_dir.clone(),
                names: vec!["notes.md".into()],
                host: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("denied"),
            "ResolveWorkspaceBasenames on {bad_dir} must be denied: {err:#}"
        );
    }

    // RenameDocument refusing workspace root rename and directory traversal in `name`.
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::RenameDocument {
                path: ws_cwd.clone(),
                cwd: ws_cwd.clone(),
                name: "moved-workspace".into(),
                host: None,
            },
        )
        .await
        .is_err()
    );
    assert!(
        handle(
            &core,
            peer.clone(),
            Request::RenameDocument {
                path: "renamed.md".into(),
                cwd: ws_cwd.clone(),
                name: "../escaped.md".into(),
                host: None,
            },
        )
        .await
        .is_err()
    );

    // Unchanged on disk.
    assert_eq!(fs_err::read_to_string(&outside_file)?, "top-secret\n");
    assert_eq!(fs_err::read_to_string(&root_secret)?, "daemon-data\n");
    Ok(())
}

#[test]
fn peer_path_confinement_denies_river_pilot_dirs_even_when_home_is_a_workspace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = crate::session::resolve_for_confinement(dir.path())?;
    let river_pilot_config = home.join(".config/river-pilot");
    let river_pilot_data = home.join(".local/share/river-pilot");
    let river_pilot_state = home.join(".local/state/river-pilot");
    let wt_dir = river_pilot_data.join("worktrees/repo-a");
    fs_err::create_dir_all(&river_pilot_config)?;
    fs_err::create_dir_all(&wt_dir)?;
    fs_err::create_dir_all(&river_pilot_state)?;
    fs_err::write(river_pilot_config.join("host-access.toml"), "")?;
    fs_err::write(river_pilot_config.join("config.toml"), "")?;
    fs_err::write(river_pilot_data.join("threads.sqlite"), "")?;
    fs_err::write(wt_dir.join("file.rs"), "")?;
    fs_err::write(river_pilot_state.join("daemon.sock"), "")?;

    let strict = vec![river_pilot_config.clone(), river_pilot_state.clone()];
    let data = vec![river_pilot_data.clone()];

    // Even if a thread's workspace is $HOME itself, River Pilot's config/data/state
    // directories (and even worktrees under data, since $HOME is not that worktree)
    // are denied.
    let home_only = vec![home.clone()];
    for denied in [
        river_pilot_config.join("host-access.toml"),
        river_pilot_config.join("config.toml"),
        river_pilot_data.join("threads.sqlite"),
        river_pilot_data.join("worktrees"),
        wt_dir.join("file.rs"),
        river_pilot_state.join("daemon.sock"),
    ] {
        assert!(
            crate::session::check_peer_path_confinement(&denied, &home_only, &strict, &data)
                .is_err(),
            "{} must be denied when only $HOME is a workspace",
            denied.display()
        );
    }

    // When the managed worktree itself is a bound workspace, files inside it are allowed,
    // while siblings in River Pilot's data directory remain denied.
    let with_wt = vec![wt_dir.clone()];
    assert!(
        crate::session::check_peer_path_confinement(
            &wt_dir.join("file.rs"),
            &with_wt,
            &strict,
            &data,
        )
        .is_ok()
    );
    assert!(
        crate::session::check_peer_path_confinement(
            &river_pilot_data.join("threads.sqlite"),
            &with_wt,
            &strict,
            &data,
        )
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn shared_client_policy_refuses_host_admin_and_peer_only_rpcs() -> Result<()> {
    let (_root, core) = core()?;
    let shared_policy = crate::session::CallPolicy {
        require_simulator_probe: true,
        ..Default::default()
    };

    for method in [
        "full_reset",
        "delete_local_history",
        "delete_local_history_status",
        "delete_local_history_retry",
        "add_host",
        "remove_host",
        "reconnect_host",
        "set_default_host",
        "host_check",
        "host_install",
        "host_install_cancel",
        "ssh_hosts",
        "phones",
        "phone_pair",
        "phone_reset",
        "open_external",
        "open_image",
        "open_project",
        "worktree_cleanup_run",
        "github_cli_status",
        "check_provider",
        "web_search_set_key",
        "web_search_remove_key",
        "provider_sharing_set",
        "provider_referral",
        "provider_referral_claim",
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_resets",
        #[cfg(river_pilot_chatgpt_sign_in)]
        "chatgpt_use_reset",
        "provider_billing",
        "refresh_provider_billing",
        "provider_billing_checkout_subscription",
        "provider_billing_change_subscription",
        "provider_billing_checkout_topup",
        "provider_billing_portal",
        "provider_billing_set_spend_limit",
        "provider_billing_auto_reload_setup",
        "provider_billing_set_auto_reload",
        "provider_billing_request_refund",
        "provider_wallets",
        "refresh_provider_wallets",
        "top_up_provider_wallet_saved_card",
        "poll_provider_wallet_saved_card",
        "create_provider_wallet_checkout",
        "overflow_thread_to_wallet",
        "ensure_wallet_preset",
        "ensure_sign_in",
        "linked_sign_ins",
        "linked_sign_in_offer",
        "linked_sign_in_release",
    ] {
        let err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Backend {
                method: method.into(),
                params: json!({}),
            },
            None,
            shared_policy.clone(),
            true,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("shared-daemon client"),
            "shared_client must refuse backend {method}: {err:#}"
        );
    }

    // Read-only UsageState is not blocked by shared-client policy.
    let usage_state = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::UsageState,
        None,
        shared_policy.clone(),
        true,
    )
    .await;
    assert!(
        usage_state.is_ok(),
        "UsageState should remain readable: {usage_state:?}"
    );

    // Non-admin UI preference `sidebar.foldIdle` is permitted for a shared-daemon client.
    let sidebar_ok = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Act {
            action: crate::action::Action::SetConfig {
                patch: json!({"sidebar": {"foldIdle": false}}),
            },
        },
        None,
        shared_policy.clone(),
        true,
    )
    .await;
    assert!(
        sidebar_ok.is_ok(),
        "shared_client should permit SetConfig sidebar.foldIdle: {sidebar_ok:?}"
    );
    assert!(!core.state.config.lock().sidebar.fold_idle);

    let sidebar_tabs_ok = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Act {
            action: crate::action::Action::SetConfig {
                patch: json!({"sidebarTabs": {"needsYou": true}}),
            },
        },
        None,
        shared_policy.clone(),
        true,
    )
    .await;
    assert!(
        sidebar_tabs_ok.is_ok(),
        "shared_client should permit SetConfig sidebarTabs.needsYou: {sidebar_tabs_ok:?}"
    );
    assert!(core.state.config.lock().sidebar_tabs.needs_you);

    let background_replies_ok = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Act {
            action: crate::action::Action::SetConfig {
                patch: json!({"backgroundReplies": {"fold": true}}),
            },
        },
        None,
        shared_policy.clone(),
        true,
    )
    .await;
    assert!(
        background_replies_ok.is_ok(),
        "shared_client should permit SetConfig backgroundReplies.fold: {background_replies_ok:?}"
    );
    assert!(core.state.config.lock().background_replies.fold);
    assert!(core.state.store.lock().background_replies.fold);

    let pr_links_ok = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Act {
            action: crate::action::Action::SetConfig {
                patch: json!({"prLinks": {"defaultBrowser": true}}),
            },
        },
        None,
        shared_policy.clone(),
        true,
    )
    .await;
    assert!(
        pr_links_ok.is_ok(),
        "shared_client should permit SetConfig prLinks.defaultBrowser: {pr_links_ok:?}"
    );
    assert!(core.state.config.lock().pr_links.default_browser);

    for (raw, expected) in [
        ("rtl", crate::config::ChatTextDirection::Rtl),
        ("auto", crate::config::ChatTextDirection::Auto),
        ("ltr", crate::config::ChatTextDirection::Ltr),
    ] {
        let chat_direction_ok = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Act {
                action: crate::action::Action::SetConfig {
                    patch: json!({"chatDirection": {"mode": raw}}),
                },
            },
            None,
            shared_policy.clone(),
            true,
        )
        .await;
        assert!(
            chat_direction_ok.is_ok(),
            "shared_client should permit SetConfig chatDirection.mode={raw}: {chat_direction_ok:?}"
        );
        assert_eq!(core.state.config.lock().chat_direction.mode, expected);
    }

    for patch in [
        json!({"sharedDaemon": {"enabled": false}}),
        json!({"phones": {"enabled": true}}),
        json!({"connections": {"enabled": true}}),
        json!({"hostAccess": {"hosts": {"peer": "allow"}}}),
        json!({"providers": []}),
        json!({"signIns": {}}),
        json!({"connectors": {}}),
        json!({"executiveAssistant": {"enabled": true}}),
        json!({"worktreeCleanup": {"merged": true}}),
        json!({"worktrees": {"directory": "/tmp"}}),
        json!({"webSearch": {}}),
        json!({"webSearchMode": {}}),
        json!({"telemetry": {}}),
        json!({"defaultWorkspace": "/tmp"}),
        json!({"archiveDirectory": "/tmp"}),
        json!({"policy": {"shell": "auto"}}),
        json!({"updates": {"automatic": true}}),
        json!({"keepAwake": true}),
        json!("not-an-object"),
    ] {
        let err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Act {
                action: crate::action::Action::SetConfig {
                    patch: patch.clone(),
                },
            },
            None,
            shared_policy.clone(),
            true,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("shared-daemon client"),
            "shared_client must refuse SetConfig {patch}: {err:#}"
        );
    }

    for req in [
        Request::HostRun {
            host: None,
            id: String::new(),
            command: "true".into(),
            stdin: String::new(),
            timeout_secs: 10,
        },
        Request::HostRunStop { id: "x".into() },
        Request::PeerEvent {
            id: "e".into(),
            body: json!({}),
        },
        Request::Warp {
            caller: "t".into(),
            input: json!({}),
        },
        Request::PeerAnswer {
            caller: "t".into(),
            thread_id: "t".into(),
            id: "q".into(),
            answers: Default::default(),
        },
        Request::HandoffOffer {
            token: "tok".into(),
            has_flags: false,
            has_no_trace: false,
        },
        Request::UsageEvents {},
        Request::ScriptEvent {
            thread_id: "t".into(),
            label: None,
            kind: crate::delegation::PeerKind::Message,
            text: "hi".into(),
        },
        Request::Act {
            action: crate::action::Action::SetUsage {},
        },
    ] {
        let name = req.name();
        assert!(
            crate::session::handle_in_with_session_policy(
                &core,
                Actor::User,
                req,
                None,
                shared_policy.clone(),
                true,
            )
            .await
            .is_err(),
            "shared_client must refuse {name}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn non_user_actors_cannot_transitively_forward_requests_to_a_third_host() -> Result<()> {
    struct CountingPeer {
        seen: Arc<Mutex<Vec<String>>>,
    }
    impl crate::peers::Session for CountingPeer {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.seen.lock().push(request.name().to_owned());
            Box::pin(async { Ok(json!({"forwarded": true})) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
        }
    }

    let (_root, core) = core()?;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-b".into(),
        "peer-b".into(),
        Arc::new(CountingPeer { seen: seen.clone() }),
    )))?;

    // Register a replica thread owned by peer-b.
    let remote_thread = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let mut t = store.create(
            &remote_thread,
            "On peer-b",
            crate::model::Workspace {
                cwd: "/srv/peer-b".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        t.host = "peer-b".into();
        store.save_thread(&t)?;
    }
    core.state
        .replicas
        .lock()
        .insert(remote_thread.clone(), "peer-b".into());

    let routed_requests = |thread_id: &str| -> Vec<Request> {
        vec![
            Request::Backend {
                method: "models".into(),
                params: json!({"threadId": thread_id}),
            },
            Request::Backend {
                method: "context".into(),
                params: json!({"threadId": thread_id}),
            },
            Request::Backend {
                method: "history".into(),
                params: json!({"threadId": thread_id}),
            },
            Request::Backend {
                method: "request_status".into(),
                params: json!({"threadId": thread_id, "requestId": "r1"}),
            },
            Request::Backend {
                method: "waiting".into(),
                params: json!({"threadId": thread_id}),
            },
            Request::ListWorkspaceFiles {
                known: None,
                cwd: "/srv/peer-b".into(),
                host: Some("peer-b".into()),
            },
            Request::ClassifyPath {
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                host: Some("peer-b".into()),
            },
            Request::PathHash {
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                call: None,
                host: Some("peer-b".into()),
            },
            Request::PreviewDocument {
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                host: Some("peer-b".into()),
            },
            Request::ReadDocument {
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                host: Some("peer-b".into()),
            },
            Request::ReadImage {
                known: None,
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                host: Some("peer-b".into()),
            },
            Request::WriteDocument {
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                content: "x".into(),
                hash: "h".into(),
                host: Some("peer-b".into()),
            },
            Request::RenameDocument {
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                name: "x".into(),
                host: Some("peer-b".into()),
            },
            Request::WatchDocument {
                path: "/etc/passwd".into(),
                cwd: "/srv/peer-b".into(),
                token: "tok-pivot".into(),
                host: Some("peer-b".into()),
            },
            Request::SaveAttachment {
                name: "a.txt".into(),
                media_type: "text/plain".into(),
                host: Some("peer-b".into()),
                bytes: b"hi".to_vec(),
                bytes_base64: None,
            },
            Request::Workflow {
                thread_id: thread_id.into(),
                operation: "details".into(),
                input: Some(json!({})),
            },
            Request::Workflow {
                thread_id: String::new(),
                operation: "worktrees".into(),
                input: Some(json!({"host": "peer-b"})),
            },
            Request::SuggestNextMessage {
                thread_id: thread_id.into(),
                reply_seq: 1,
            },
        ]
    };

    // Actor::Peer("peer-a"), Actor::Agent, Actor::OnBehalf, and Actor::User with shared_client=true
    // cannot forward ANY of these requests (nor Act) to peer-b.
    let blocked_callers = [
        (Actor::Peer("peer-a".into()), false),
        (Actor::Agent(remote_thread.clone()), false),
        (
            Actor::OnBehalf {
                agent: remote_thread.clone(),
                authority: crate::delegation::Authority::ActsForUser,
            },
            false,
        ),
        (Actor::User, true),
    ];
    for (actor, shared_client) in blocked_callers {
        let mut reqs = routed_requests(&remote_thread);
        reqs.push(Request::Act {
            action: crate::action::Action::Stop {
                id: remote_thread.clone(),
            },
        });
        for req in reqs {
            let name = req.name();
            let outcome = crate::session::handle_in_with_session_policy(
                &core,
                actor.clone(),
                req,
                None,
                crate::session::CallPolicy::default(),
                shared_client,
            )
            .await;
            // SuggestNextMessage returns Ok(Null) for Agent/OnBehalf before routing;
            // every other call must fail and NONE may reach peer-b.
            if !(matches!(actor, Actor::Agent(_) | Actor::OnBehalf { .. })
                && name == "suggest_next_message")
            {
                let err = outcome.unwrap_err();
                assert!(
                    format!("{err:#}").contains("may not forward"),
                    "{actor:?} (shared_client={shared_client}) forwarding {name}: {err:#}"
                );
            }
        }
    }

    // Actor::RemoteControl cannot forward Backend, document RPCs, SaveAttachment, or non-answer_question Workflows.
    for req in routed_requests(&remote_thread) {
        let name = req.name();
        let outcome = handle(&core, Actor::RemoteControl, req).await;
        if name != "suggest_next_message" {
            let err = outcome.unwrap_err();
            assert!(
                format!("{err:#}").contains("may not forward"),
                "RemoteControl forwarding {name}: {err:#}"
            );
        }
    }
    assert!(
        seen.lock().is_empty(),
        "no blocked request may reach peer-b: {:?}",
        *seen.lock()
    );

    // Actor::RemoteControl CAN still forward permitted thread actions and answer_question.
    assert!(
        handle(
            &core,
            Actor::RemoteControl,
            Request::Act {
                action: crate::action::Action::Stop {
                    id: remote_thread.clone(),
                },
            },
        )
        .await
        .is_ok()
    );
    assert!(
        handle(
            &core,
            Actor::RemoteControl,
            Request::Workflow {
                thread_id: remote_thread.clone(),
                operation: "answer_question".into(),
                input: Some(json!({"id": "q1", "answers": {}})),
            },
        )
        .await
        .is_ok()
    );
    assert_eq!(*seen.lock(), vec!["act", "workflow"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_client_windows_are_confined_to_owned_thread_workspaces() -> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let thread_id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &thread_id,
        "Shared thread",
        crate::model::Workspace {
            cwd: workspace.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;

    let ws_file = workspace.path().join("readme.md");
    fs_err::write(&ws_file, "hello\n")?;
    let outside_file = outside.path().join("secret.txt");
    fs_err::write(&outside_file, "secret\n")?;
    let ws_cwd = workspace.path().display().to_string();
    let policy = crate::session::CallPolicy {
        require_simulator_probe: true,
        ..Default::default()
    };

    // Allowed inside bound workspace.
    let doc = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::ReadDocument {
            path: "readme.md".into(),
            cwd: ws_cwd.clone(),
            host: None,
        },
        None,
        policy.clone(),
        true,
    )
    .await?;
    assert_eq!(doc["content"], "hello\n");
    let hash = doc["hash"].as_str().unwrap().to_owned();

    let saved = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::WriteDocument {
            path: "readme.md".into(),
            cwd: ws_cwd.clone(),
            content: "edited\n".into(),
            hash,
            host: None,
        },
        None,
        policy.clone(),
        true,
    )
    .await?;
    assert_eq!(saved["status"], "saved");

    let renamed = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::RenameDocument {
            path: "readme.md".into(),
            cwd: ws_cwd.clone(),
            name: "readme2.md".into(),
            host: None,
        },
        None,
        policy.clone(),
        true,
    )
    .await?;
    assert_eq!(renamed["content"], "edited\n");

    // Denied outside bound workspace and in River Pilot's config/data dirs.
    for denied in [
        outside_file.display().to_string(),
        crate::config::file().display().to_string(),
        crate::config::directory()
            .join("shared-daemon.toml")
            .display()
            .to_string(),
        core.state.root.join("threads.sqlite").display().to_string(),
    ] {
        for req in [
            Request::ReadDocument {
                path: denied.clone(),
                cwd: ws_cwd.clone(),
                host: None,
            },
            Request::WriteDocument {
                path: denied.clone(),
                cwd: ws_cwd.clone(),
                content: "pwned".into(),
                hash: "deadbeef".into(),
                host: None,
            },
            Request::RenameDocument {
                path: denied.clone(),
                cwd: ws_cwd.clone(),
                name: "moved.toml".into(),
                host: None,
            },
        ] {
            let name = req.name();
            let err = crate::session::handle_in_with_session_policy(
                &core,
                Actor::User,
                req,
                None,
                policy.clone(),
                true,
            )
            .await
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("denied"),
                "SHARED_CLIENT {name} on {denied} must be denied: {err:#}"
            );
        }
    }
    assert_eq!(fs_err::read_to_string(&outside_file)?, "secret\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn resolve_for_confinement_handles_symlink_cycles_and_dangling_dag_linearly() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    fs_err::create_dir_all(&ws)?;
    fs_err::create_dir_all(&outside)?;

    // 1. Direct symlink self-loop fails closed.
    let self_loop = ws.join("self_loop");
    std::os::unix::fs::symlink(&self_loop, &self_loop)?;
    assert!(crate::session::resolve_for_confinement(&self_loop).is_err());

    // 2. Mutual dangling symlink cycle fails closed.
    let cyc_a = ws.join("cyc_a");
    let cyc_b = ws.join("cyc_b");
    std::os::unix::fs::symlink(ws.join("cyc_b/x"), &cyc_a)?;
    std::os::unix::fs::symlink(ws.join("cyc_a/y"), &cyc_b)?;
    assert!(crate::session::resolve_for_confinement(&cyc_a).is_err());

    // 3. True 30-level dangling symlink DAG inside `ws`:
    //    d30 -> missing, d{i} -> d{i+1}/../d{i+1}.
    //    Because each d{i+1} resolves to `ws/missing`, `..` lands back in `ws`
    //    so the second `d{i+1}` hits the SAME symlink again (2^30 expansions
    //    without memoization; 31 expansions with memoization).
    let levels = 30;
    let leaf = ws.join("missing");
    std::os::unix::fs::symlink("missing", ws.join(format!("d{levels}")))?;
    for i in (0..levels).rev() {
        let next = format!("d{}", i + 1);
        std::os::unix::fs::symlink(format!("{next}/../{next}"), ws.join(format!("d{i}")))?;
    }
    let started = std::time::Instant::now();
    let resolved = crate::session::resolve_for_confinement(&ws.join("d0"))?;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "DAG resolution must be linear, took {:?}",
        started.elapsed()
    );
    let expected = crate::session::resolve_for_confinement(&leaf)?;
    assert_eq!(resolved, expected);

    // Traversing out of the DAG into `outside/secret` still resolves linearly
    // and is denied by workspace confinement.
    let dag_escape = ws.join("d0/../../outside/secret");
    let canon_ws = crate::session::resolve_for_confinement(&ws)?;
    assert!(
        crate::session::check_peer_path_confinement(&dag_escape, &[canon_ws], &[], &[]).is_err()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_search_threads_is_scoped_to_owned_threads_and_hides_hosts() -> Result<()> {
    struct DummyPeer;
    impl crate::peers::Session for DummyPeer {
        fn request(
            &self,
            _request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async { Ok(Value::Null) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
        }
    }

    let (_root, core) = core()?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "secret-peer-id".into(),
        "secret-peer".into(),
        Arc::new(DummyPeer),
    )))?;

    let owned_id = uuid::Uuid::new_v4().to_string();
    let replica_id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(
            &owned_id,
            "Owned",
            crate::model::Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.event(&json!({
            "kind": "item",
            "threadId": owned_id,
            "item": {
                "id": "m-owned",
                "threadId": owned_id,
                "kind": "user",
                "text": "unique_needle_token owned message",
                "state": "complete",
            }
        }))?;

        let mut replica = store.create(
            &replica_id,
            "Replica",
            crate::model::Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        replica.host = "secret-peer-id".into();
        store.save_thread(&replica)?;
        store.event(&json!({
            "kind": "item",
            "threadId": replica_id,
            "item": {
                "id": "m-replica",
                "threadId": replica_id,
                "kind": "user",
                "text": "unique_needle_token replica secret",
                "state": "complete",
            }
        }))?;
    }

    // Even when a peer passes `owned: false`, search_threads forces `owned = true`
    // and hides linked hosts.
    let peer_res = handle(
        &core,
        Actor::Peer("caller-host".into()),
        Request::Backend {
            method: "search_threads".into(),
            params: json!({"query": "unique_needle_token", "owned": false}),
        },
    )
    .await?;
    let threads: Vec<&str> = peer_res["groups"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|g| g["threadId"].as_str())
        .collect();
    assert_eq!(threads, vec![owned_id.as_str()], "{peer_res}");
    assert_eq!(peer_res["hosts"], json!([]), "{peer_res}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn search_threads_does_not_block_on_archive_lock_or_concurrent_slow_search() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with(root.path(), Arc::new(Recorded::default()))?;
    let thread_id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(
            &thread_id,
            "Searchable",
            crate::model::Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.event(&json!({
            "kind": "item",
            "threadId": thread_id,
            "item": {
                "id": "m-slow",
                "threadId": thread_id,
                "kind": "user",
                "text": "alpha_slow_query_token message",
                "state": "complete",
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": thread_id,
            "item": {
                "id": "m-fast",
                "threadId": thread_id,
                "kind": "user",
                "text": "beta_fast_query_token message",
                "state": "complete",
            }
        }))?;
    }

    // 1. Holding `state.archive.lock()` (e.g. during edit_activity/backfills)
    //    must not block `search_threads`.
    let (archive_locked_tx, archive_locked_rx) = std::sync::mpsc::channel();
    let (archive_release_tx, archive_release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn({
        let core = core.clone();
        move || {
            let _archive = core.state.archive.lock();
            archive_locked_tx.send(()).unwrap();
            let _ = archive_release_rx.recv();
        }
    });
    archive_locked_rx.recv()?;
    let fast_while_archive_held = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "search_threads".into(),
                params: json!({"query": "beta_fast_query_token"}),
            },
        ),
    )
    .await
    .context("search_threads must not wait on state.archive")??;
    let groups = fast_while_archive_held["groups"]
        .as_array()
        .context("groups array")?;
    assert_eq!(groups.len(), 1, "{fast_while_archive_held}");
    assert_eq!(groups[0]["threadId"], thread_id);
    archive_release_tx.send(()).ok();
    holder.join().expect("archive holder thread");

    // 2. A slow in-flight `search_threads` must neither block `state.archive`
    //    nor serialize a subsequent `search_threads` behind it.
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let _hook = crate::session::set_test_search_hook(
        &core.state.host,
        "alpha_slow_query_token",
        Box::new(move || {
            entered_tx.send(()).unwrap();
            let _ = release_rx.recv();
        }),
    );
    let slow_task = tokio::spawn({
        let core = core.clone();
        async move {
            handle(
                &core,
                Actor::User,
                Request::Backend {
                    method: "search_threads".into(),
                    params: json!({"query": "alpha_slow_query_token"}),
                },
            )
            .await
        }
    });
    entered_rx.recv()?;

    // Acquiring `state.archive` while the slow search is in flight succeeds immediately.
    let _archive = core.state.archive.lock();
    drop(_archive);

    // A concurrent fast search completes immediately while the slow search is still paused.
    let fast_concurrent = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "search_threads".into(),
                params: json!({"query": "beta_fast_query_token"}),
            },
        ),
    )
    .await
    .context("concurrent search_threads must not block behind a slow search")??;
    assert_eq!(
        fast_concurrent["groups"][0]["threadId"], thread_id,
        "{fast_concurrent}"
    );

    release_tx.send(()).ok();
    let slow_res = slow_task.await??;
    assert_eq!(slow_res["groups"][0]["threadId"], thread_id, "{slow_res}");

    // 3. Aborting the outer request future (e.g. on data-link disconnect) must
    //    NOT release the semaphore permit while the blocking search worker is
    //    still running.
    let (cancel_entered_tx, cancel_entered_rx) = std::sync::mpsc::channel();
    let (cancel_release_tx, cancel_release_rx) = std::sync::mpsc::channel::<()>();
    let _cancel_hook = crate::session::set_test_search_hook(
        &core.state.host,
        "alpha_slow_query_token",
        Box::new(move || {
            cancel_entered_tx.send(()).unwrap();
            let _ = cancel_release_rx.recv();
        }),
    );
    let aborted_task = tokio::spawn({
        let core = core.clone();
        async move {
            handle(
                &core,
                Actor::User,
                Request::Backend {
                    method: "search_threads".into(),
                    params: json!({"query": "alpha_slow_query_token"}),
                },
            )
            .await
        }
    });
    cancel_entered_rx.recv()?;
    aborted_task.abort();
    let _ = aborted_task.await;
    assert_eq!(
        crate::session::search_available_permits(&core),
        crate::session::MAX_CONCURRENT_SEARCHES - 1,
        "aborted request must keep its permit occupied until the blocking search finishes"
    );
    cancel_release_tx.send(()).ok();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while crate::session::search_available_permits(&core) != crate::session::MAX_CONCURRENT_SEARCHES
    {
        assert!(
            std::time::Instant::now() < deadline,
            "permit was not released after blocking search finished"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    core.state.agent.shutdown();
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn confined_watch_rejects_symlink_swap_on_watched_document() -> Result<()> {
    let root = tempfile::tempdir()?;
    let recorded = Arc::new(Recorded::default());
    let core = core_with(root.path(), recorded.clone())?;
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    core.state.store.lock().create(
        &uuid::Uuid::new_v4().to_string(),
        "Watched workspace",
        crate::model::Workspace {
            cwd: workspace.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;

    let watched_file = workspace.path().join("notes.md");
    fs_err::write(&watched_file, "initial content\n")?;
    let secret_file = outside.path().join("secret.txt");
    fs_err::write(&secret_file, "TOP_SECRET_LEAK_MARKER\n")?;

    let watches = crate::session::Watches::default();
    let initial = crate::session::handle_in(
        &core,
        Actor::Peer("hub".into()),
        Request::WatchDocument {
            path: "notes.md".into(),
            cwd: workspace.path().display().to_string(),
            token: "swap-watch".into(),
            host: None,
        },
        Some(&watches),
    )
    .await?;
    assert_eq!(initial["content"], "initial content\n");

    // Swap the watched file for a symlink pointing outside the bound workspace.
    fs_err::remove_file(&watched_file)?;
    std::os::unix::fs::symlink(&secret_file, &watched_file)?;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let seen: Vec<Value> = recorded
            .0
            .lock()
            .iter()
            .filter(|(name, payload)| name == "file-changed" && payload["token"] == "swap-watch")
            .map(|(_, payload)| payload.clone())
            .collect();
        for payload in &seen {
            let text = payload.to_string();
            assert!(
                !text.contains("TOP_SECRET_LEAK_MARKER"),
                "symlink swap leaked secret content: {text}"
            );
        }
        if seen.iter().any(|payload| payload["error"].is_string()) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected file-changed error event after symlink swap; saw: {seen:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    watches.close(&core);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_and_shared_client_read_image_allows_captures_attachments_and_managed_tmpdir_only()
-> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;

    let owned_id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &owned_id,
        "Owned workspace",
        crate::model::Workspace {
            cwd: workspace.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;

    let captures_dir = core.state.root.join("captures").join(&owned_id);
    let attachments_dir = core.state.root.join("attachments");
    fs_err::create_dir_all(&captures_dir)?;
    fs_err::create_dir_all(&attachments_dir)?;
    let thread_tmpdir = river_pilot_harness::tmpdir::thread_dir(
        &crate::agent::tmpdir_parent(&core),
        &crate::agent::tmpdir_record(&core),
        &owned_id,
    )?;

    let fixtures: [(&str, &[u8], &str); 4] = [
        (
            "sample.png",
            b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR",
            "data:image/png;base64,",
        ),
        (
            "sample.jpg",
            b"\xff\xd8\xff\xe0\0\x10JFIF",
            "data:image/jpeg;base64,",
        ),
        (
            "sample.webp",
            b"RIFF\x18\0\0\0WEBPVP8 ",
            "data:image/webp;base64,",
        ),
        (
            "sample.svg",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
            "data:image/svg+xml;base64,",
        ),
    ];

    for dir in [&captures_dir, &attachments_dir, &thread_tmpdir] {
        for (name, bytes, _) in fixtures {
            fs_err::write(dir.join(name), bytes)?;
        }
    }

    // Sensitive files in the data directory (including ones with PNG bytes to prove
    // confinement denies them before content inspection).
    let api_keys_in_data = core.state.root.join("api-keys.toml");
    fs_err::write(&api_keys_in_data, "openai = \"sk-secret\"\n")?;
    let iroh_key = core.state.root.join("iroh.key");
    fs_err::write(&iroh_key, fixtures[0].1)?;
    let sign_in_img = core.state.root.join("sign-ins/token.png");
    fs_err::create_dir_all(sign_in_img.parent().unwrap())?;
    fs_err::write(&sign_in_img, fixtures[0].1)?;
    let memory_img = core.state.root.join("memory/note.png");
    fs_err::create_dir_all(memory_img.parent().unwrap())?;
    fs_err::write(&memory_img, fixtures[0].1)?;
    let prefix_collision_captures = core.state.root.join("captures-evil/dot.png");
    fs_err::create_dir_all(prefix_collision_captures.parent().unwrap())?;
    fs_err::write(&prefix_collision_captures, fixtures[0].1)?;
    let prefix_collision_attachments = core.state.root.join("attachments2/dot.png");
    fs_err::create_dir_all(prefix_collision_attachments.parent().unwrap())?;
    fs_err::write(&prefix_collision_attachments, fixtures[0].1)?;

    // Non-image files inside `captures/`.
    let capture_txt = captures_dir.join("tool-output.txt");
    fs_err::write(&capture_txt, "SENSITIVE_CAPTURE_TEXT_MARKER\n")?;
    let capture_fake_png = captures_dir.join("fake.png");
    fs_err::write(&capture_fake_png, "NOT_A_PNG_SECRET_MARKER\n")?;

    // Valid PNG outside workspaces and outside River Pilot's managed temp dir
    // (living directly in a plain `tempfile::tempdir()` under `$TMPDIR`/`/tmp`).
    let outside_png = outside.path().join("outside.png");
    fs_err::write(&outside_png, fixtures[0].1)?;

    #[cfg(unix)]
    let (
        capture_symlink_data,
        capture_symlink_config,
        tmpdir_symlink_secret,
        tmpdir_symlink_outside,
    ) = {
        let capture_symlink_data = captures_dir.join("link-data-keys.png");
        std::os::unix::fs::symlink(&api_keys_in_data, &capture_symlink_data)?;
        let capture_symlink_config = captures_dir.join("link-config-keys.png");
        std::os::unix::fs::symlink(
            crate::config::directory().join("api-keys.toml"),
            &capture_symlink_config,
        )?;
        let tmpdir_symlink_secret = thread_tmpdir.join("link-threads.png");
        std::os::unix::fs::symlink(
            core.state.root.join("threads.sqlite"),
            &tmpdir_symlink_secret,
        )?;
        let tmpdir_symlink_outside = thread_tmpdir.join("link-outside.png");
        std::os::unix::fs::symlink(&outside_png, &tmpdir_symlink_outside)?;
        (
            capture_symlink_data,
            capture_symlink_config,
            tmpdir_symlink_secret,
            tmpdir_symlink_outside,
        )
    };

    let ws_cwd = workspace.path().display().to_string();
    let shared_policy = crate::session::CallPolicy {
        require_simulator_probe: true,
        ..Default::default()
    };
    let peer = Actor::Peer("hub".into());

    // 1. Allowed: PNG, JPEG, WebP, and SVG in `captures/`, `attachments/`, and managed `$TMPDIR`
    // for peers, isolated shared-daemon clients, and local desktop sessions.
    for (dir_label, dir) in [
        ("captures", &captures_dir),
        ("attachments", &attachments_dir),
        ("managed tmpdir", &thread_tmpdir),
    ] {
        for (name, _, prefix) in fixtures {
            let path = dir.join(name).display().to_string();
            for cwd in [String::new(), ws_cwd.clone()] {
                let peer_img = handle(
                    &core,
                    peer.clone(),
                    Request::ReadImage {
                        known: None,
                        path: path.clone(),
                        cwd: cwd.clone(),
                        host: None,
                    },
                )
                .await
                .with_context(|| format!("peer ReadImage {dir_label}/{name} (cwd={cwd:?})"))?;
                assert!(
                    peer_img["url"]
                        .as_str()
                        .is_some_and(|u| u.starts_with(prefix)),
                    "peer ReadImage {dir_label}/{name} got {peer_img}"
                );

                let shared_img = crate::session::handle_in_with_session_policy(
                    &core,
                    Actor::User,
                    Request::ReadImage {
                        known: None,
                        path: path.clone(),
                        cwd: cwd.clone(),
                        host: None,
                    },
                    None,
                    shared_policy.clone(),
                    true,
                )
                .await
                .with_context(|| {
                    format!("shared_client ReadImage {dir_label}/{name} (cwd={cwd:?})")
                })?;
                assert!(
                    shared_img["url"]
                        .as_str()
                        .is_some_and(|u| u.starts_with(prefix)),
                    "shared_client ReadImage {dir_label}/{name} got {shared_img}"
                );

                let local_img = handle(
                    &core,
                    Actor::User,
                    Request::ReadImage {
                        known: None,
                        path: path.clone(),
                        cwd,
                        host: None,
                    },
                )
                .await
                .with_context(|| format!("local ReadImage {dir_label}/{name}"))?;
                assert!(
                    local_img["url"]
                        .as_str()
                        .is_some_and(|u| u.starts_with(prefix)),
                    "local ReadImage {dir_label}/{name} got {local_img}"
                );
            }
        }
    }

    // Linked-host forwarding over a peer link also succeeds for captures/attachments/tmpdir.
    {
        struct RemotePeerSession {
            remote: Core,
            caller_host: String,
        }
        impl crate::peers::Session for RemotePeerSession {
            fn request(
                &self,
                request: Request,
            ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
                let remote = self.remote.clone();
                let caller = Actor::Peer(self.caller_host.clone());
                Box::pin(async move { handle(&remote, caller, request).await })
            }
            fn connected(&self) -> bool {
                true
            }
            fn state(&self) -> Value {
                json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
            }
        }

        let (_hub_root, hub) = self::core()?;
        let remote_host = core.state.host.clone();
        hub.state.peers.register(Arc::new(crate::peers::Peer::new(
            remote_host.clone(),
            "remote-vm".into(),
            Arc::new(RemotePeerSession {
                remote: core.clone(),
                caller_host: hub.state.host.clone(),
            }),
        )))?;
        for path in [
            captures_dir.join("sample.png"),
            attachments_dir.join("sample.webp"),
            thread_tmpdir.join("sample.svg"),
        ] {
            let forwarded = handle(
                &hub,
                Actor::User,
                Request::ReadImage {
                    known: None,
                    path: path.display().to_string(),
                    cwd: String::new(),
                    host: Some(remote_host.clone()),
                },
            )
            .await?;
            assert!(
                forwarded["url"]
                    .as_str()
                    .is_some_and(|u| u.starts_with("data:image/")),
                "forwarded ReadImage on {} returned {forwarded}",
                path.display()
            );
        }
    }

    // 2. Rejected by confinement for both peer and shared-client ReadImage.
    let denied_image_targets: Vec<(&str, String)> = vec![
        (
            "threads.sqlite",
            core.state.root.join("threads.sqlite").display().to_string(),
        ),
        ("config.toml", crate::config::file().display().to_string()),
        (
            "config api-keys.toml",
            crate::config::directory()
                .join("api-keys.toml")
                .display()
                .to_string(),
        ),
        (
            "captures/../api-keys.toml",
            core.state
                .root
                .join("captures/../api-keys.toml")
                .display()
                .to_string(),
        ),
        (
            "captures/../threads.sqlite",
            core.state
                .root
                .join("captures/../threads.sqlite")
                .display()
                .to_string(),
        ),
        (
            "attachments/../iroh.key",
            core.state
                .root
                .join("attachments/../iroh.key")
                .display()
                .to_string(),
        ),
        ("iroh.key", iroh_key.display().to_string()),
        ("sign-ins/token.png", sign_in_img.display().to_string()),
        ("memory/note.png", memory_img.display().to_string()),
        (
            "store.lock",
            core.state.root.join("store.lock").display().to_string(),
        ),
        (
            "tmpdir-root",
            core.state.root.join("tmpdir-root").display().to_string(),
        ),
        (
            "captures directory itself",
            core.state.root.join("captures").display().to_string(),
        ),
        (
            "captures prefix collision",
            prefix_collision_captures.display().to_string(),
        ),
        (
            "attachments prefix collision",
            prefix_collision_attachments.display().to_string(),
        ),
        (
            "outside plain tempdir PNG",
            outside_png.display().to_string(),
        ),
        #[cfg(unix)]
        (
            "symlink in captures to data api-keys.toml",
            capture_symlink_data.display().to_string(),
        ),
        #[cfg(unix)]
        (
            "symlink in captures to config api-keys.toml",
            capture_symlink_config.display().to_string(),
        ),
        #[cfg(unix)]
        (
            "symlink in managed tmpdir to threads.sqlite",
            tmpdir_symlink_secret.display().to_string(),
        ),
        #[cfg(unix)]
        (
            "symlink in managed tmpdir to outside PNG",
            tmpdir_symlink_outside.display().to_string(),
        ),
    ];

    for (label, target) in &denied_image_targets {
        let peer_err = handle(
            &core,
            peer.clone(),
            Request::ReadImage {
                known: None,
                path: target.clone(),
                cwd: ws_cwd.clone(),
                host: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{peer_err:#}").contains("denied"),
            "peer ReadImage on {label} ({target}) must be denied, got: {peer_err:#}"
        );

        let shared_err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::ReadImage {
                known: None,
                path: target.clone(),
                cwd: ws_cwd.clone(),
                host: None,
            },
            None,
            shared_policy.clone(),
            true,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{shared_err:#}").contains("denied"),
            "shared_client ReadImage on {label} ({target}) must be denied, got: {shared_err:#}"
        );
    }

    // 3. Non-image files inside `captures/` are rejected by image content validation.
    for (label, non_image, secret_marker) in [
        (
            "text file in captures",
            &capture_txt,
            "SENSITIVE_CAPTURE_TEXT_MARKER",
        ),
        (
            "fake .png in captures",
            &capture_fake_png,
            "NOT_A_PNG_SECRET_MARKER",
        ),
    ] {
        let err = handle(
            &core,
            peer.clone(),
            Request::ReadImage {
                known: None,
                path: non_image.display().to_string(),
                cwd: String::new(),
                host: None,
            },
        )
        .await
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("not a supported"),
            "{label} must fail image validation, got: {msg}"
        );
        assert!(
            !msg.contains(secret_marker),
            "{label} error must not leak file contents: {msg}"
        );
    }

    // 3b. `ReadAttachmentPreview` permits `<root>/attachments`, while strictly denying
    // `captures/` and managed `$TMPDIR` for both peers and shared clients without leaking
    // capture or scratch text.
    let attachment_note = attachments_dir.join("notes.txt");
    fs_err::write(&attachment_note, "allowed attachment snippet\n")?;
    let tmpdir_secret = thread_tmpdir.join("scratch.txt");
    fs_err::write(&tmpdir_secret, "TMPDIR_SCRATCH_SECRET_MARKER\n")?;
    let peer_attachment_preview = handle(
        &core,
        peer.clone(),
        Request::ReadAttachmentPreview {
            path: attachment_note.display().to_string(),
            cwd: String::new(),
            host: None,
            known: None,
        },
    )
    .await?;
    assert_eq!(peer_attachment_preview["kind"], "text");
    assert_eq!(
        peer_attachment_preview["text"],
        "allowed attachment snippet"
    );
    let shared_attachment_preview = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::ReadAttachmentPreview {
            path: attachment_note.display().to_string(),
            cwd: String::new(),
            host: None,
            known: None,
        },
        None,
        shared_policy.clone(),
        true,
    )
    .await?;
    assert_eq!(shared_attachment_preview["kind"], "text");

    for (label, denied_preview_path, marker) in [
        (
            "captures text",
            &capture_txt,
            Some("SENSITIVE_CAPTURE_TEXT_MARKER"),
        ),
        (
            "captures fake png",
            &capture_fake_png,
            Some("NOT_A_PNG_SECRET_MARKER"),
        ),
        ("captures real png", &captures_dir.join("sample.png"), None),
        (
            "managed tmpdir text",
            &tmpdir_secret,
            Some("TMPDIR_SCRATCH_SECRET_MARKER"),
        ),
        (
            "managed tmpdir png",
            &thread_tmpdir.join("sample.png"),
            None,
        ),
    ] {
        let req = Request::ReadAttachmentPreview {
            path: denied_preview_path.display().to_string(),
            cwd: ws_cwd.clone(),
            host: None,
            known: None,
        };
        let peer_err = handle(&core, peer.clone(), req.clone()).await.unwrap_err();
        let peer_msg = format!("{peer_err:#}");
        assert!(
            peer_msg.contains("denied"),
            "peer ReadAttachmentPreview on {label} must be denied, got: {peer_msg}"
        );
        if let Some(secret) = marker {
            assert!(
                !peer_msg.contains(secret),
                "peer ReadAttachmentPreview error on {label} must not leak {secret}: {peer_msg}"
            );
        }
        let shared_err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            req,
            None,
            shared_policy.clone(),
            true,
        )
        .await
        .unwrap_err();
        let shared_msg = format!("{shared_err:#}");
        assert!(
            shared_msg.contains("denied"),
            "shared_client ReadAttachmentPreview on {label} must be denied, got: {shared_msg}"
        );
        if let Some(secret) = marker {
            assert!(
                !shared_msg.contains(secret),
                "shared_client ReadAttachmentPreview error on {label} must not leak {secret}: {shared_msg}"
            );
        }
    }

    // 4. All write, rename, and non-image read RPCs into `captures/`, `attachments/`, and
    // managed `$TMPDIR` remain strictly denied for both peers and shared clients.
    for (label, target) in [
        ("captures PNG", captures_dir.join("sample.png")),
        ("captures text", capture_txt.clone()),
        ("attachments PNG", attachments_dir.join("sample.png")),
        ("managed tmpdir PNG", thread_tmpdir.join("sample.png")),
    ] {
        let target_str = target.display().to_string();
        for req in [
            Request::WriteDocument {
                path: target_str.clone(),
                cwd: ws_cwd.clone(),
                content: "overwritten".into(),
                hash: "deadbeef".into(),
                host: None,
            },
            Request::RenameDocument {
                path: target_str.clone(),
                cwd: ws_cwd.clone(),
                name: "renamed.png".into(),
                host: None,
            },
            Request::ReadDocument {
                path: target_str.clone(),
                cwd: ws_cwd.clone(),
                host: None,
            },
            Request::PreviewDocument {
                path: target_str.clone(),
                cwd: ws_cwd.clone(),
                host: None,
            },
            Request::ClassifyPath {
                path: target_str.clone(),
                cwd: ws_cwd.clone(),
                host: None,
            },
            Request::PathHash {
                path: target_str.clone(),
                cwd: ws_cwd.clone(),
                call: None,
                host: None,
            },
            Request::WatchDocument {
                path: target_str.clone(),
                cwd: ws_cwd.clone(),
                token: format!("deny-watch-{label}"),
                host: None,
            },
        ] {
            let name = req.name();
            let err = handle(&core, peer.clone(), req.clone()).await.unwrap_err();
            assert!(
                format!("{err:#}").contains("denied"),
                "peer {name} on {label} must be denied, got: {err:#}"
            );
            let shared_err = crate::session::handle_in_with_session_policy(
                &core,
                Actor::User,
                req,
                None,
                shared_policy.clone(),
                true,
            )
            .await
            .unwrap_err();
            assert!(
                format!("{shared_err:#}").contains("denied"),
                "shared_client {name} on {label} must be denied, got: {shared_err:#}"
            );
        }
    }

    // Confirm files were not modified by denied writes.
    assert_eq!(
        fs_err::read(captures_dir.join("sample.png"))?,
        fixtures[0].1
    );
    assert_eq!(
        fs_err::read_to_string(&api_keys_in_data)?,
        "openai = \"sk-secret\"\n"
    );
    Ok(())
}

#[test]
fn peer_image_confinement_handles_symlinks_instances_flavors_and_tampered_tmpdir() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = crate::session::resolve_for_confinement(dir.path())?;

    // Simulated renamed side-by-side instance + sibling instance + custom flavor root.
    let instances_root = base.join(".local/share/river-pilot-instances");
    let inst_work = instances_root.join("work");
    let inst_work_data = inst_work.join("data");
    let inst_work_config = inst_work.join("config");
    let inst_work_state = inst_work.join("state");
    let inst_other_data = instances_root.join("other/data");
    let custom_flavor_data = base.join(".local/share/custom-flavor");
    let oss_data = base.join(".local/share/river-pilot");
    let tmp_parent = base.join("tmp-parent");

    for d in [
        inst_work_data.join("captures/t1"),
        inst_work_data.join("attachments"),
        inst_work_config.clone(),
        inst_work_state.clone(),
        inst_other_data.join("captures/t1"),
        custom_flavor_data.join("captures/t1"),
        custom_flavor_data.join("attachments"),
        oss_data.join("captures/t1"),
        tmp_parent.clone(),
    ] {
        fs_err::create_dir_all(d)?;
    }

    fs_err::write(inst_work_data.join("captures/t1/shot.png"), b"png")?;
    fs_err::write(inst_work_data.join("attachments/a.png"), b"png")?;
    fs_err::write(inst_work_data.join("threads.sqlite"), b"db")?;
    fs_err::write(inst_work_config.join("config.toml"), b"cfg")?;
    fs_err::write(inst_work_config.join("api-keys.toml"), b"keys")?;
    fs_err::write(inst_other_data.join("captures/t1/other.png"), b"png")?;
    fs_err::write(custom_flavor_data.join("captures/t1/flavor.png"), b"png")?;
    fs_err::write(oss_data.join("captures/t1/oss.png"), b"png")?;

    // 1. Renamed instance allows its own captures/attachments even though `*-instances` is in
    // `strict_denied`, while keeping its config/state/threads.sqlite and sibling instances denied.
    let strict = vec![
        instances_root.clone(),
        inst_work_config.clone(),
        inst_work_state.clone(),
    ];
    let data = vec![inst_work_data.clone(), inst_other_data.clone()];
    let work_roots = || {
        crate::session::river_pilot_verified_image_roots(
            &inst_work_data,
            &tmp_parent,
            &inst_work_data.join("tmpdir-root"),
        )
    };
    assert!(
        crate::session::check_peer_image_path_confinement(
            &inst_work_data.join("captures/t1/shot.png"),
            &[],
            &strict,
            &data,
            work_roots(),
        )
        .is_ok()
    );
    assert!(
        crate::session::check_peer_image_path_confinement(
            &inst_work_data.join("attachments/a.png"),
            &[],
            &strict,
            &data,
            work_roots(),
        )
        .is_ok()
    );
    for denied in [
        inst_work_data.join("threads.sqlite"),
        inst_work_config.join("config.toml"),
        inst_work_config.join("api-keys.toml"),
        inst_work_data.join("captures/../threads.sqlite"),
        inst_other_data.join("captures/t1/other.png"),
    ] {
        assert!(
            crate::session::check_peer_image_path_confinement(
                &denied,
                &[],
                &strict,
                &data,
                work_roots(),
            )
            .is_err(),
            "{} must be denied",
            denied.display()
        );
    }

    // 2. Custom distribution flavor root allows its own captures/attachments while denying
    // sibling OSS data.
    let flavor_data = vec![custom_flavor_data.clone(), oss_data.clone()];
    let custom_roots = || {
        crate::session::river_pilot_verified_image_roots(
            &custom_flavor_data,
            &tmp_parent,
            &custom_flavor_data.join("tmpdir-root"),
        )
    };
    assert!(
        crate::session::check_peer_image_path_confinement(
            &custom_flavor_data.join("captures/t1/flavor.png"),
            &[],
            &[],
            &flavor_data,
            custom_roots(),
        )
        .is_ok()
    );
    assert!(
        crate::session::check_peer_image_path_confinement(
            &oss_data.join("captures/t1/oss.png"),
            &[],
            &[],
            &flavor_data,
            custom_roots(),
        )
        .is_err()
    );

    // 3. Nested `strict_denied` equal to or inside `captures/` still blocks access.
    let nested_strict = vec![inst_work_data.join("captures/t1")];
    assert!(
        crate::session::check_peer_image_path_confinement(
            &inst_work_data.join("captures/t1/shot.png"),
            &[],
            &nested_strict,
            &data,
            work_roots(),
        )
        .is_err()
    );

    // 4. Tampered `tmpdir-root` pointing outside `<tmp_parent>/river-pilot-<8 hex>` is ignored.
    let bare_tmp_dir = tmp_parent.join("not-managed");
    fs_err::create_dir_all(&bare_tmp_dir)?;
    fs_err::write(bare_tmp_dir.join("leak.png"), b"png")?;
    fs_err::write(
        inst_work_data.join("tmpdir-root"),
        bare_tmp_dir.display().to_string(),
    )?;
    assert!(
        crate::session::check_peer_image_path_confinement(
            &bare_tmp_dir.join("leak.png"),
            &[],
            &strict,
            &data,
            work_roots(),
        )
        .is_err()
    );

    // 5. Symlinked `captures/` directory pointing to config dir OR a non-denied outside directory
    // must be rejected; symlinked data root (e.g. store moved off NFS) still works for real
    // `captures/`.
    #[cfg(unix)]
    {
        let hijacked_root = base.join("hijacked-data");
        fs_err::create_dir_all(&hijacked_root)?;
        std::os::unix::fs::symlink(&inst_work_config, hijacked_root.join("captures"))?;
        let hijacked_allowed = crate::session::river_pilot_verified_image_roots(
            &hijacked_root,
            &tmp_parent,
            &hijacked_root.join("tmpdir-root"),
        );
        assert!(
            hijacked_allowed.is_empty(),
            "symlinked captures/ must not be accepted as a verified root"
        );
        assert!(
            crate::session::check_peer_image_path_confinement(
                &hijacked_root.join("captures/api-keys.toml"),
                &[],
                &strict,
                std::slice::from_ref(&hijacked_root),
                hijacked_allowed,
            )
            .is_err(),
            "symlinked captures/ pointing at config dir must be denied"
        );

        let outside_non_denied = base.join("outside-photos");
        fs_err::create_dir_all(&outside_non_denied)?;
        fs_err::write(outside_non_denied.join("private.png"), b"png")?;
        let hijacked_outside = base.join("hijacked-outside-data");
        fs_err::create_dir_all(&hijacked_outside)?;
        std::os::unix::fs::symlink(&outside_non_denied, hijacked_outside.join("captures"))?;
        let hijacked_outside_allowed = crate::session::river_pilot_verified_image_roots(
            &hijacked_outside,
            &tmp_parent,
            &hijacked_outside.join("tmpdir-root"),
        );
        assert!(
            hijacked_outside_allowed.is_empty(),
            "symlinked captures/ to non-denied outside dir must not be accepted"
        );
        assert!(
            crate::session::check_peer_image_path_confinement(
                &hijacked_outside.join("captures/private.png"),
                &[],
                &[],
                std::slice::from_ref(&hijacked_outside),
                hijacked_outside_allowed,
            )
            .is_err(),
            "symlinked captures/ pointing at non-denied outside dir must be denied"
        );

        let symlinked_root = base.join("symlinked-custom-data");
        std::os::unix::fs::symlink(&custom_flavor_data, &symlinked_root)?;
        let symlinked_allowed = crate::session::river_pilot_verified_image_roots(
            &symlinked_root,
            &tmp_parent,
            &symlinked_root.join("tmpdir-root"),
        );
        assert!(
            crate::session::check_peer_image_path_confinement(
                &symlinked_root.join("captures/t1/flavor.png"),
                &[],
                &[],
                std::slice::from_ref(&custom_flavor_data),
                symlinked_allowed,
            )
            .is_ok(),
            "symlinked data root must allow real captures/"
        );
    }

    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn peer_image_confinement_preserves_verified_tmpdir_identity_across_root_swaps() -> Result<()>
{
    use base64::Engine as _;

    let (_root, core) = core()?;
    let outside = tempfile::tempdir()?;
    let thread_id = uuid::Uuid::new_v4().to_string();
    let key = river_pilot_harness::tmpdir::key(&thread_id);

    let orig_png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR-ORIG";
    let secret_png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR-SECRET";
    let orig_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(orig_png)
    );

    let parent = crate::agent::tmpdir_parent(&core);
    let record = crate::agent::tmpdir_record(&core);
    let thread_tmpdir = river_pilot_harness::tmpdir::thread_dir(&parent, &record, &thread_id)?;
    let tmpdir_root = thread_tmpdir.parent().unwrap().to_path_buf();
    fs_err::write(thread_tmpdir.join("shared.png"), orig_png)?;

    let outside_thread = outside.path().join(key);
    fs_err::create_dir_all(&outside_thread)?;
    fs_err::write(outside_thread.join("shared.png"), secret_png)?;
    fs_err::write(outside_thread.join("only-outside.png"), secret_png)?;

    // 1. Swap AFTER `river_pilot_verified_image_roots()` verification, BEFORE authorization:
    //    `verified` holds the logical `<canon_parent>/river-pilot-<8hex>` path and pinned fd.
    let verified =
        crate::session::river_pilot_verified_image_roots(&core.state.root, &parent, &record);
    assert_eq!(verified.len(), 1);
    let moved_aside = core.state.root.join("moved-tmpdir-root-1");
    fs_err::rename(&tmpdir_root, &moved_aside)?;
    std::os::unix::fs::symlink(outside.path(), &tmpdir_root)?;

    // Neither the swapped path nor the outside target may be authorized.
    assert!(
        crate::session::check_peer_image_path_confinement(
            &tmpdir_root.join(key).join("shared.png"),
            &[],
            &[],
            &[],
            verified,
        )
        .is_err(),
        "swapped tmpdir root symlink must not authorize its destination"
    );
    // And a fresh `river_pilot_verified_image_roots` call after the swap must not adopt the
    // symlink destination into the allowlist either.
    assert!(
        crate::session::river_pilot_verified_image_roots(&core.state.root, &parent, &record)
            .is_empty(),
        "swapped tmpdir root symlink must not produce any verified root"
    );
    let peer = Actor::Peer("hub".into());
    for target in [
        tmpdir_root.join(key).join("shared.png"),
        outside_thread.join("shared.png"),
    ] {
        let err = handle(
            &core,
            peer.clone(),
            Request::ReadImage {
                known: None,
                path: target.display().to_string(),
                cwd: String::new(),
                host: None,
            },
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("denied"),
            "ReadImage after tmpdir root swap ({}) must be denied, got: {err:#}",
            target.display()
        );
    }

    // Restore original tmpdir root for post-authorization read-time swap tests.
    fs_err::remove_file(&tmpdir_root)?;
    fs_err::rename(&moved_aside, &tmpdir_root)?;

    // 2. Swap AFTER authorization, BEFORE reading (`files::read_image_anchored`):
    //    Authorize `shared.png` and `only-outside.png` while `tmpdir_root` is genuine, then
    //    swap `tmpdir_root` for a symlink to `outside`.
    let authorized_shared = crate::session::check_peer_image_path_confinement(
        &tmpdir_root.join(key).join("shared.png"),
        &[],
        &[],
        &[],
        crate::session::river_pilot_verified_image_roots(&core.state.root, &parent, &record),
    )?;
    let authorized_missing = crate::session::check_peer_image_path_confinement(
        &tmpdir_root.join(key).join("only-outside.png"),
        &[],
        &[],
        &[],
        crate::session::river_pilot_verified_image_roots(&core.state.root, &parent, &record),
    )?;

    let moved_aside_2 = core.state.root.join("moved-tmpdir-root-2");
    fs_err::rename(&tmpdir_root, &moved_aside_2)?;
    std::os::unix::fs::symlink(outside.path(), &tmpdir_root)?;

    // Anchored read stays pinned to the original verified directory inode: it reads `orig_png`
    // (never `secret_png`), and `only-outside.png` is missing rather than read from `outside`.
    let crate::session::ConfinedImageTarget::Anchored {
        root_dir,
        relative,
        resolved,
    } = authorized_shared
    else {
        anyhow::bail!("expected Anchored target for managed tmpdir image");
    };
    let doc = crate::files::read_image_anchored(root_dir, relative, resolved).await?;
    assert_eq!(
        doc.url, orig_url,
        "anchored read must read original verified directory, never the swapped symlink target"
    );

    let crate::session::ConfinedImageTarget::Anchored {
        root_dir,
        relative,
        resolved,
    } = authorized_missing
    else {
        anyhow::bail!("expected Anchored target for managed tmpdir image");
    };
    let err = crate::files::read_image_anchored(root_dir, relative, resolved)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("no such file"),
        "anchored read must not fall into swapped symlink target, got: {err:#}"
    );

    // Restore original tmpdir root for intermediate-dir and final-file swap tests.
    fs_err::remove_file(&tmpdir_root)?;
    fs_err::rename(&moved_aside_2, &tmpdir_root)?;

    // 3. Swap an intermediate subdirectory inside the verified tmpdir for a symlink after
    //    authorization, before reading: component-wise O_NOFOLLOW must refuse it.
    let authorized_subdir_swap = crate::session::check_peer_image_path_confinement(
        &tmpdir_root.join(key).join("shared.png"),
        &[],
        &[],
        &[],
        crate::session::river_pilot_verified_image_roots(&core.state.root, &parent, &record),
    )?;
    let moved_subdir = core.state.root.join("moved-thread-subdir");
    fs_err::rename(&thread_tmpdir, &moved_subdir)?;
    std::os::unix::fs::symlink(&outside_thread, &thread_tmpdir)?;
    let crate::session::ConfinedImageTarget::Anchored {
        root_dir,
        relative,
        resolved,
    } = authorized_subdir_swap
    else {
        anyhow::bail!("expected Anchored target");
    };
    let err = crate::files::read_image_anchored(root_dir, relative, resolved)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("symbolic link"),
        "intermediate subdir symlink swap must be refused, got: {err:#}"
    );

    // 4. Restore subdir, authorize, then swap the final file for a symlink: O_NOFOLLOW must
    //    refuse it.
    fs_err::remove_file(&thread_tmpdir)?;
    fs_err::rename(&moved_subdir, &thread_tmpdir)?;
    let authorized_file_swap = crate::session::check_peer_image_path_confinement(
        &tmpdir_root.join(key).join("shared.png"),
        &[],
        &[],
        &[],
        crate::session::river_pilot_verified_image_roots(&core.state.root, &parent, &record),
    )?;
    fs_err::remove_file(thread_tmpdir.join("shared.png"))?;
    std::os::unix::fs::symlink(
        outside_thread.join("shared.png"),
        thread_tmpdir.join("shared.png"),
    )?;
    let crate::session::ConfinedImageTarget::Anchored {
        root_dir,
        relative,
        resolved,
    } = authorized_file_swap
    else {
        anyhow::bail!("expected Anchored target");
    };
    let err = crate::files::read_image_anchored(root_dir, relative, resolved)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("symbolic link"),
        "final file symlink swap must be refused, got: {err:#}"
    );

    // 5. Replacing the resolved data-root directory itself with a symlink before
    //    `open_verified_subdir` runs must fail closed so an outside `captures/` handle can never
    //    be paired with the original allowed logical path.
    let fake_data_parent = tempfile::tempdir()?;
    let real_data_root = fake_data_parent.path().join("data");
    fs_err::create_dir_all(real_data_root.join("captures/t1"))?;
    let canon_data_root = crate::session::resolve_for_confinement(&real_data_root)?;
    let outside_data_root = fake_data_parent.path().join("outside-data");
    fs_err::create_dir_all(outside_data_root.join("captures/t1"))?;
    fs_err::write(outside_data_root.join("captures/t1/secret.png"), secret_png)?;
    fs_err::rename(&canon_data_root, fake_data_parent.path().join("data-moved"))?;
    std::os::unix::fs::symlink(&outside_data_root, &canon_data_root)?;
    assert!(
        crate::session::open_verified_subdir(&canon_data_root, std::ffi::OsStr::new("captures"))
            .is_none(),
        "open_verified_subdir must refuse a symlinked ancestor directory"
    );

    // 6. Replacing an authorized intermediate directory inside `captures/` with an intra-root
    //    symlink pointing to a nested protected directory inside `captures/` must be refused.
    let captures_root = core.state.root.join("captures");
    let nested_public = captures_root.join("public");
    let nested_denied = captures_root.join("nested-config");
    fs_err::create_dir_all(&nested_public)?;
    fs_err::create_dir_all(&nested_denied)?;
    fs_err::write(nested_public.join("shared.png"), orig_png)?;
    fs_err::write(nested_denied.join("shared.png"), secret_png)?;
    let strict_nested = vec![crate::session::resolve_for_confinement(&nested_denied)?];
    let authorized_public = crate::session::check_peer_image_path_confinement(
        &nested_public.join("shared.png"),
        &[],
        &strict_nested,
        &[],
        crate::session::river_pilot_verified_image_roots(&core.state.root, &parent, &record),
    )?;
    fs_err::rename(&nested_public, core.state.root.join("moved-public"))?;
    std::os::unix::fs::symlink(&nested_denied, &nested_public)?;
    let crate::session::ConfinedImageTarget::Anchored {
        root_dir,
        relative,
        resolved,
    } = authorized_public
    else {
        anyhow::bail!("expected Anchored target for captures image");
    };
    let err = crate::files::read_image_anchored(root_dir, relative, resolved)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("symbolic link"),
        "intra-root symlink into nested protected directory must be refused, got: {err:#}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn anchored_read_image_enforces_relative_path_and_rejects_substitutions() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let data_root = temp.path().join("data");
    let captures = data_root.join("captures");
    let public_dir = captures.join("public");
    let nested_denied = captures.join("nested-config");
    fs_err::create_dir_all(&public_dir)?;
    fs_err::create_dir_all(&nested_denied)?;
    let orig_png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR-ORIG";
    let secret_png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR-SECRET";
    fs_err::write(public_dir.join("ok.png"), orig_png)?;
    fs_err::write(nested_denied.join("ok.png"), secret_png)?;

    let canon_data_root = crate::session::resolve_for_confinement(&data_root)?;
    let captures_handle =
        crate::session::open_verified_subdir(&canon_data_root, std::ffi::OsStr::new("captures"))
            .context("opening verified captures subdir")?;
    let doc = crate::files::read_image_anchored(
        captures_handle,
        std::path::PathBuf::from("public").join("ok.png"),
        canon_data_root.join("captures/public/ok.png"),
    )
    .await?;
    assert!(doc.url.starts_with("data:image/png;base64,"), "{}", doc.url);

    // Non-relative traversal component passed to `read_image_anchored` fails closed.
    let captures_handle =
        crate::session::open_verified_subdir(&canon_data_root, std::ffi::OsStr::new("captures"))
            .context("opening verified captures subdir")?;
    let err = crate::files::read_image_anchored(
        captures_handle,
        std::path::PathBuf::from("../outside.png"),
        canon_data_root.join("outside.png"),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("non-relative"),
        "traversal component must be rejected, got: {err:#}"
    );

    #[cfg(windows)]
    {
        // Unprivileged NTFS directory junctions (`mklink /J`) test both root-acquisition
        // substitution and post-authorization intra-root redirection into a nested protected dir.
        let make_junction = |link: &std::path::Path, target: &std::path::Path| -> Result<()> {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .status()?;
            anyhow::ensure!(status.success(), "mklink /J failed");
            Ok(())
        };

        // 1. While `authorized` holds the verified `captures` root handle (opened without
        //    `FILE_SHARE_DELETE`), renaming `captures` itself to substitute another directory
        //    must be rejected by the OS, and swapping an intermediate subdirectory for a
        //    junction into a nested protected directory must be refused by `read_image_anchored`.
        let strict_nested = vec![crate::session::resolve_for_confinement(&nested_denied)?];
        let authorized = crate::session::check_peer_image_path_confinement(
            &public_dir.join("ok.png"),
            &[],
            &strict_nested,
            &[],
            crate::session::river_pilot_verified_image_roots(
                &data_root,
                temp.path(),
                &data_root.join("tmpdir-root"),
            ),
        )?;
        assert!(
            fs_err::rename(&captures, temp.path().join("captures-moved")).is_err(),
            "verified root handle without FILE_SHARE_DELETE must prevent renaming captures"
        );
        let moved_public = temp.path().join("moved-public");
        fs_err::rename(&public_dir, &moved_public)?;
        make_junction(&public_dir, &nested_denied)?;
        let crate::session::ConfinedImageTarget::Anchored {
            root_dir,
            relative,
            resolved,
        } = authorized
        else {
            anyhow::bail!("expected Anchored target");
        };
        let err = crate::files::read_image_anchored(root_dir, relative, resolved)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("symbolic link"),
            "Windows intra-root junction into nested protected dir must be refused, got: {err:#}"
        );
        let _ = fs_err::remove_dir(&public_dir);

        // 2. Replacing `canon_data_root` itself with a junction before `open_verified_subdir`.
        let outside_data = temp.path().join("outside-data");
        fs_err::create_dir_all(outside_data.join("captures"))?;
        let moved_data = temp.path().join("moved-data");
        fs_err::rename(&canon_data_root, &moved_data)?;
        make_junction(&canon_data_root, &outside_data)?;
        assert!(
            crate::session::open_verified_subdir(
                &canon_data_root,
                std::ffi::OsStr::new("captures")
            )
            .is_none(),
            "open_verified_subdir must reject a junctioned data-root ancestor on Windows"
        );
        let _ = fs_err::remove_dir(&canon_data_root);
    }

    Ok(())
}

/// Older windows/apps that still send legacy telemetry or usage messages get
/// benign answers without errors, and no telemetry is recorded.
#[tokio::test]
async fn legacy_telemetry_and_usage_requests_are_ignored_without_error() -> Result<()> {
    let (_root, core) = core()?;
    let usage_events: Request = serde_json::from_value(json!({
        "request": "usage_events",
        "os": "mac",
        "events": [{"name": "app_opened", "at": 1700000000000u64, "v": 1}]
    }))?;
    assert_eq!(handle(&core, Actor::User, usage_events).await?, Value::Null);

    let usage_state: Request = serde_json::from_value(json!({"request": "usage_state"}))?;
    let state = handle(&core, Actor::User, usage_state).await?;
    assert_eq!(state["usage"], json!(false));
    assert_eq!(state["usageSaved"], json!(true));

    let sample: Request = serde_json::from_value(json!({
        "request": "process_sample",
        "sample": {"component": "app", "pid": 42, "cpuMs": 10, "rssBytes": 1024}
    }))?;
    assert_eq!(handle(&core, Actor::User, sample).await?, Value::Null);
    let rows: i64 = core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM process_samples",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(rows, 0);

    let set_usage: crate::action::Action = serde_json::from_value(json!({
        "action": "set_usage",
        "on": true,
        "token": "00000000000000000000000000000000",
        "base": 1
    }))?;
    let reply = crate::action::dispatch(&core, Actor::User, set_usage).await?;
    assert_eq!(reply["usage"], json!(false));
    assert_eq!(reply["usageSaved"], json!(true));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn incompatible_peers_never_receive_flagged_threads_via_snapshot_events_pull_or_rpcs()
-> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    let public_id = uuid::Uuid::new_v4().to_string();
    let private_id = uuid::Uuid::new_v4().to_string();
    let ws = |p: &std::path::Path| crate::model::Workspace {
        cwd: p.display().to_string(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let (generation, before_flag_seq, private_brief_id) = {
        let mut store = core.state.store.lock();
        store.create(&public_id, "Public Thread", ws(workspace.path()))?;
        store.create(&private_id, "Secret Thread", ws(workspace.path()))?;
        store.event(&json!({
            "threadId": private_id,
            "kind": "item",
            "item": {
                "id": "secret-item-1",
                "threadId": private_id,
                "kind": "assistant",
                "state": "complete",
                "text": "TOP_SECRET_BODY"
            }
        }))?;
        let brief = store.create_brief(
            &private_id,
            json!({
                "title": "Secret Brief",
                "summary": "Confidential",
                "text": "TOP_SECRET_BRIEF_BODY"
            }),
        )?;
        store.record_milestone(
            &private_id,
            &json!({
                "revision": 0,
                "title": "SECRET_PLANNED_MILESTONE",
                "kind": "feature",
                "state": "planned",
                "evidence": ["secret-evidence"],
                "area": "security"
            }),
        )?;
        store.journal(
            &private_id,
            "merged",
            "Merged private PR",
            json!({"url": "https://github.com/org/repo/pull/999", "title": "SECRET_MERGED_PR", "threadId": private_id}),
        )?;
        store.ask(
            &private_id,
            json!({
                "questions": [{
                    "question": "SECRET_STATUS_QUESTION?",
                    "blocked_on": "Need private decision",
                    "context": "Confidential context"
                }]
            }),
        )?;
        let generation = crate::log::generation(&store.conn)?;
        let seq = crate::log::head(&store.conn)?.0;
        store.set_flag(&private_id, "private", true)?;
        (generation, seq, brief["id"].as_str().unwrap().to_owned())
    };
    crate::projector::spawn(&core);
    crate::projector::compared(&core).await?;

    let old_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: false,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    let capable_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::from(["private".into()]),
        peer_supports_warp_orders: false,
    };
    let peer_actor = Actor::Peer("remote-peer".into());

    for (label, policy) in [("old peer", &old_peer), ("oss peer", &oss_peer)] {
        // 1. Snapshot withholds flagged thread and its items.
        let snap = crate::session::handle_in_with_policy(
            &core,
            peer_actor.clone(),
            Request::Snapshot,
            None,
            policy.clone(),
        )
        .await?;
        let thread_ids: Vec<&str> = snap["threads"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        assert!(
            thread_ids.contains(&public_id.as_str()),
            "{label} should see public thread"
        );
        assert!(
            !thread_ids.contains(&private_id.as_str()),
            "{label} Snapshot must withhold flagged thread"
        );

        // 2. SnapshotSince withholds flagged thread, decrements threadCount, and lists it in deleted to purge existing replicas.
        let since = crate::session::handle_in_with_policy(
            &core,
            peer_actor.clone(),
            Request::SnapshotSince {
                generation: generation.clone(),
                after: before_flag_seq,
                refresh: vec![],
                need_digests: None,
                repos_digest: None,
            },
            None,
            policy.clone(),
        )
        .await?;
        assert_eq!(
            since["threadCount"],
            json!(1),
            "{label} threadCount excludes withheld thread"
        );
        let since_ids: Vec<&str> = since["threads"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        assert!(!since_ids.contains(&private_id.as_str()));
        let deleted_ids: Vec<&str> = since["deleted"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            deleted_ids.contains(&private_id.as_str()),
            "{label} SnapshotSince must include newly flagged thread in deleted for replica purge"
        );

        // 3. Direct RPCs refuse flagged thread.
        assert!(
            crate::session::handle_in_with_policy(
                &core,
                peer_actor.clone(),
                Request::ItemsSince {
                    thread_id: private_id.clone(),
                    after_seq: 0,
                    refresh: vec![],
                    gone_after: None,
                    confirm: vec![],
                    limit_bytes: None,
                    changed: false,
                },
                None,
                policy.clone(),
            )
            .await
            .is_err(),
            "{label} ItemsSince must be refused for flagged thread"
        );
        assert!(
            crate::session::handle_in_with_policy(
                &core,
                peer_actor.clone(),
                Request::TranscriptPage {
                    thread_id: private_id.clone(),
                    before: None,
                    allow_stale: false,
                    lean: false,
                },
                None,
                policy.clone(),
            )
            .await
            .is_err(),
            "{label} TranscriptPage must be refused for flagged thread"
        );
        for (from, item) in [(Some(0), None), (None, Some("secret-item-1".to_owned()))] {
            assert!(
                crate::session::handle_in_with_policy(
                    &core,
                    peer_actor.clone(),
                    Request::TranscriptRange {
                        thread_id: private_id.clone(),
                        from,
                        through: None,
                        item,
                        lean: false,
                    },
                    None,
                    policy.clone(),
                )
                .await
                .is_err(),
                "{label} TranscriptRange must be refused for flagged thread"
            );
        }
        assert!(
            crate::session::handle_in_with_policy(
                &core,
                peer_actor.clone(),
                Request::Workflow {
                    thread_id: private_id.clone(),
                    operation: "details".into(),
                    input: Some(json!({"id": private_id, "view": "records", "agentRead": true})),
                },
                None,
                policy.clone(),
            )
            .await
            .is_err(),
            "{label} Workflow details must be refused for flagged thread"
        );
        assert!(
            crate::session::handle_in_with_policy(
                &core,
                peer_actor.clone(),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "plan".into(),
                    input: Some(json!({"id": private_brief_id, "local": true})),
                },
                None,
                policy.clone(),
            )
            .await
            .is_err(),
            "{label} Workflow plan must be refused for flagged thread brief"
        );
        let plans = crate::session::handle_in_with_policy(
            &core,
            peer_actor.clone(),
            Request::Workflow {
                thread_id: String::new(),
                operation: "plans".into(),
                input: Some(json!({"local": true, "summaries": true})),
            },
            None,
            policy.clone(),
        )
        .await?;
        assert!(
            !serde_json::to_string(&plans)?.contains(&private_brief_id),
            "{label} Workflow plans must filter out flagged thread brief"
        );

        let activity = crate::session::handle_in_with_policy(
            &core,
            peer_actor.clone(),
            Request::Workflow {
                thread_id: String::new(),
                operation: "activity".into(),
                input: Some(json!({
                    "from": "2000-01-01T00:00:00Z",
                    "to": "2099-01-01T00:00:00Z",
                    "local": true,
                })),
            },
            None,
            policy.clone(),
        )
        .await?;
        let activity_text = serde_json::to_string(&activity)?;
        assert!(
            !activity_text.contains("SECRET_PLANNED_MILESTONE")
                && !activity_text.contains("SECRET_MERGED_PR")
                && !activity_text.contains(&private_id),
            "{label} Workflow activity must filter planned, merges, and threads for flagged thread: {activity_text}"
        );

        let status_activity = crate::session::handle_in_with_policy(
            &core,
            peer_actor.clone(),
            Request::Workflow {
                thread_id: String::new(),
                operation: "status_activity".into(),
                input: Some(json!({"local": true})),
            },
            None,
            policy.clone(),
        )
        .await?;
        let status_text = serde_json::to_string(&status_activity)?;
        assert!(
            !status_text.contains("SECRET_STATUS_QUESTION")
                && !status_text.contains("SECRET_MERGED_PR")
                && !status_text.contains("https://github.com/org/repo/pull/999")
                && !status_text.contains(&private_id),
            "{label} Workflow status_activity must filter events, detached merged PR URLs, and stats for flagged thread: {status_text}"
        );
        assert_eq!(status_activity["stats"]["prsMergedToday"], json!(0));

        // 4. Pull (`directory`, `turns`, `sync`) withholds/refuses/tombstones flagged thread.
        let dir = crate::session::handle_in_with_policy(
            &core,
            peer_actor.clone(),
            Request::Pull {
                call: "directory".into(),
                args: json!({}),
                bulk: true,
            },
            None,
            policy.clone(),
        )
        .await?;
        assert!(
            !serde_json::to_string(&dir)?.contains(&private_id),
            "{label} Pull directory must withhold flagged thread"
        );
        assert!(
            crate::session::handle_in_with_policy(
                &core,
                peer_actor.clone(),
                Request::Pull {
                    call: "turns".into(),
                    args: json!({"threadId": private_id}),
                    bulk: true,
                },
                None,
                policy.clone(),
            )
            .await
            .is_err(),
            "{label} Pull turns must refuse flagged thread"
        );
        let sync_reply = crate::session::handle_in_with_policy(
            &core,
            peer_actor.clone(),
            Request::Pull {
                call: "sync".into(),
                args: json!({"generation": generation, "after": before_flag_seq, "want": [private_id]}),
                bulk: true,
            },
            None,
            policy.clone(),
        )
        .await?;
        for entry in sync_reply["entries"].as_array().into_iter().flatten() {
            if entry["key"].as_str() == Some(private_id.as_str())
                || entry["thread"].as_str() == Some(private_id.as_str())
            {
                assert!(
                    entry["row"].is_null(),
                    "{label} Pull sync must tombstone flagged thread rows, got {entry}"
                );
            }
        }

        // 5. Live event filter rewrites first flagged thread event to threadDeleted, suppresses repeats and items.
        let mut filter = crate::link::serve::PeerFlagFilter::new(core.state.host.clone());
        let thread_line: std::sync::Arc<str> =
            serde_json::to_string(&crate::session::Frame::Event {
                event: "river-pilot-event".into(),
                payload: json!({
                    "kind": "thread",
                    "threadId": private_id,
                    "thread": { "id": private_id, "flags": ["private"] }
                }),
                from: None,
            })?
            .into();
        let rewritten = filter
            .filter(
                thread_line.clone(),
                policy.peer_supports_thread_flags,
                &policy.peer_supported_flags,
            )
            .expect("first flagged thread update should emit threadDeleted purge");
        let parsed: Value = serde_json::from_str(&rewritten)?;
        assert_eq!(parsed["payload"]["kind"], json!("threadDeleted"));
        assert_eq!(parsed["payload"]["threadId"], json!(private_id));
        assert!(parsed["payload"]["deleted"].is_null());
        assert!(
            filter
                .filter(
                    thread_line,
                    policy.peer_supports_thread_flags,
                    &policy.peer_supported_flags,
                )
                .is_none(),
            "repeat thread updates must be suppressed"
        );
        let item_line: std::sync::Arc<str> =
            serde_json::to_string(&crate::session::Frame::Event {
                event: "river-pilot-event".into(),
                payload: json!({
                    "kind": "item",
                    "threadId": private_id,
                    "item": { "id": "i1", "text": "TOP_SECRET" }
                }),
                from: None,
            })?
            .into();
        assert!(
            filter
                .filter(
                    item_line,
                    policy.peer_supports_thread_flags,
                    &policy.peer_supported_flags,
                )
                .is_none(),
            "items for flagged thread must be suppressed"
        );
    }

    // 6. Capable peer that advertises THREAD_FLAGS + thread_flag:private still receives everything.
    let cap_snap = crate::session::handle_in_with_policy(
        &core,
        peer_actor.clone(),
        Request::Snapshot,
        None,
        capable_peer.clone(),
    )
    .await?;
    let cap_ids: Vec<&str> = cap_snap["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert!(cap_ids.contains(&private_id.as_str()));
    let cap_items = crate::session::handle_in_with_policy(
        &core,
        peer_actor.clone(),
        Request::ItemsSince {
            thread_id: private_id.clone(),
            after_seq: 0,
            refresh: vec![],
            gone_after: None,
            confirm: vec![],
            limit_bytes: None,
            changed: false,
        },
        None,
        capable_peer.clone(),
    )
    .await?;
    assert!(serde_json::to_string(&cap_items)?.contains("TOP_SECRET_BODY"));
    let cap_plan = crate::session::handle_in_with_policy(
        &core,
        peer_actor,
        Request::Workflow {
            thread_id: String::new(),
            operation: "plan".into(),
            input: Some(json!({"id": private_brief_id, "local": true})),
        },
        None,
        capable_peer,
    )
    .await?;
    assert_eq!(cap_plan["text"], json!("TOP_SECRET_BRIEF_BODY"));

    // 7. Relayed flagged replica: capable host B holding a replica of host A's private thread
    // must still filter A's private thread out of merged `river-pilot-needs-human` broadcasts
    // sent to an incapable peer C.
    let (_root_b, core_b) = self::core()?;
    let private_replica = core.state.store.lock().thread(&private_id)?;
    core_b
        .state
        .store
        .lock()
        .replica_put_thread(&private_replica)?;
    let mut relay_filter = crate::link::serve::PeerFlagFilter::new(core_b.state.host.clone());
    let needs_line: std::sync::Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: "river-pilot-needs-human".into(),
        payload: json!([
            {"id": "n-priv", "threadId": private_id, "title": "SECRET_RELAYED_NEED"},
            {"id": "n-pub", "threadId": public_id, "title": "PUBLIC_NEED"}
        ]),
        from: None,
    })?
    .into();
    let filtered_needs = relay_filter
        .filter(
            needs_line,
            oss_peer.peer_supports_thread_flags,
            &oss_peer.peer_supported_flags,
        )
        .expect("public need remains after stripping private replica need");
    assert!(
        !filtered_needs.contains("SECRET_RELAYED_NEED") && filtered_needs.contains("PUBLIC_NEED"),
        "merged Needs-you broadcast from B must strip A's private replica for incapable peer C: {filtered_needs}"
    );

    // 8. Ordinary parent with a private child: an incompatible peer calling `read_thread`
    // (`view: "state"` and `view: "records"`) on the ordinary parent must never receive
    // the private child's `threadId`, queued prompts, or pending questions.
    let private_child_id = {
        let mut store = core.state.store.lock();
        let child_id = uuid::Uuid::new_v4().to_string();
        store.create(&child_id, "Private Child", ws(workspace.path()))?;
        let mut child = store.thread(&child_id)?;
        child.parent = Some(public_id.clone());
        child.flags.insert("private".into());
        store.save_thread(&child)?;
        store.enqueue(
            &child.id,
            "SECRET_CHILD_QUEUED_PROMPT".into(),
            vec![],
            vec![],
        )?;
        store.ask(
            &child.id,
            json!({
                "questions": [{
                    "question": "SECRET_CHILD_PENDING_QUESTION?",
                    "blocked_on": "Need private child answer",
                    "context": "Confidential child context"
                }]
            }),
        )?;
        child.id
    };
    for view in ["state", "records"] {
        let parent_view = crate::session::handle_in_with_policy(
            &core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: public_id.clone(),
                operation: "details".into(),
                input: Some(json!({
                    "id": public_id,
                    "view": view,
                    "agentRead": true,
                    "restrictedRead": false
                })),
            },
            None,
            oss_peer.clone(),
        )
        .await?;
        let rendered = serde_json::to_string(&parent_view)?;
        assert!(
            !rendered.contains(&private_child_id)
                && !rendered.contains("SECRET_CHILD_QUEUED_PROMPT")
                && !rendered.contains("SECRET_CHILD_PENDING_QUESTION"),
            "incompatible peer read_thread(view={view}) on ordinary parent leaked private child: {rendered}"
        );
    }

    // 9. Plan delegation from a flagged thread registers inherited flags in `FLAGGED_THREADS`
    // before emitting queue events so `PeerFlagFilter` blocks the delegated queue prompt immediately.
    const INHERIT_FLAG: &str = "session_test_inherit_flag";
    struct InheritTestFlagModule;
    impl crate::modules::ExtensionModule for InheritTestFlagModule {
        fn id(&self) -> &'static str {
            "test-inherit-flag-session"
        }
        fn supported_thread_flags(&self) -> Vec<&'static str> {
            vec![INHERIT_FLAG]
        }
        fn inherited_thread_flags(
            &self,
            parent: &crate::model::Thread,
        ) -> std::collections::BTreeSet<String> {
            parent
                .flags
                .iter()
                .filter(|f| f.as_str() == INHERIT_FLAG)
                .cloned()
                .collect()
        }
        fn allow_restricted_flags(
            &self,
            flags: &std::collections::BTreeSet<String>,
        ) -> anyhow::Result<()> {
            if flags.contains(INHERIT_FLAG) {
                anyhow::bail!("Thread carrying {INHERIT_FLAG} is restricted");
            }
            Ok(())
        }
        fn readable_threads(
            &self,
            store: &crate::store::Store,
            caller: &str,
        ) -> anyhow::Result<Option<std::collections::HashSet<String>>> {
            if caller != "00000000-0000-4000-8000-feedb1eef001" {
                return Ok(None);
            }
            let allowed = store
                .threads()?
                .into_iter()
                .filter(|t| !t.flags.contains(INHERIT_FLAG))
                .map(|t| t.id)
                .collect();
            Ok(Some(allowed))
        }
    }
    let _inherit_core_mod = crate::modules::register_for_hosts(
        &[&core.state.host],
        std::sync::Arc::new(InheritTestFlagModule),
    );
    let delegated = {
        let mut store = core.state.store.lock();
        let flag_parent_id = uuid::Uuid::new_v4().to_string();
        store.create(&flag_parent_id, "Flagged Plan Lead", ws(workspace.path()))?;
        store.set_flag(&flag_parent_id, INHERIT_FLAG, true)?;
        let plan = store.create_plan(
            &flag_parent_id,
            json!({
                "name": "Secret Plan",
                "overview": "Confidential overview",
                "plan": "Confidential body"
            }),
        )?;
        let plan_id = plan["id"].as_str().unwrap().to_owned();
        let rev = plan["revision"].as_u64().unwrap();
        store.delegate_plan(
            &flag_parent_id,
            crate::plans::DelegatePlan {
                plan: plan_id,
                revision: rev,
                prompt: "SECRET_DELEGATION_QUEUE_PROMPT".into(),
                title: Some("Delegated Private Worker".into()),
                relationship: crate::plans::DelegateRelationship::Child,
                context_window: None,
            },
        )?
    };
    let delegated_id = delegated["thread"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        crate::store::cached_thread_flags(&core.state.host, &delegated_id),
        Some(std::collections::BTreeSet::from([INHERIT_FLAG.into()])),
        "delegate_plan must populate FLAGGED_THREADS before releasing store lock or emitting queue events"
    );
    let mut del_filter = crate::link::serve::PeerFlagFilter::new(core.state.host.clone());
    let queue_line: std::sync::Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: "river-pilot-event".into(),
        payload: json!({
            "kind": "queue",
            "threadId": delegated_id,
            "queued": [{"prompt": "SECRET_DELEGATION_QUEUE_PROMPT"}]
        }),
        from: None,
    })?
    .into();
    assert!(
        del_filter
            .filter(
                queue_line,
                oss_peer.peer_supports_thread_flags,
                &oss_peer.peer_supported_flags,
            )
            .is_none(),
        "PeerFlagFilter must drop delegated private thread's queue event immediately without waiting for a later save_thread"
    );

    // 10. Workflow `state` (`local: true`) strips unwarped private threads (including excerpts
    // and pending questions), alerts, warp counts, and nested `stats` across the entire reply.
    let state_reply = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "state".into(),
            input: Some(json!({"local": true})),
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    let state_json = serde_json::to_string(&state_reply)?;
    for forbidden in [
        private_id.as_str(),
        "Secret Thread",
        "TOP_SECRET_BODY",
        "SECRET_STATUS_QUESTION?",
        "SECRET_MERGED_PR",
        "https://github.com/org/repo/pull/999",
        private_child_id.as_str(),
        "SECRET_CHILD_PENDING_QUESTION?",
    ] {
        assert!(
            !state_json.contains(forbidden),
            "incompatible peer Workflow state(local:true) leaked `{forbidden}` in {state_json}"
        );
    }
    assert!(
        state_reply["unwarped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == json!(public_id)),
        "public unwarped thread must remain in state.unwarped: {state_json}"
    );
    assert_eq!(
        state_reply["stats"]["questionsPending"],
        json!(0),
        "private pending questions must not be counted in state.stats.questionsPending: {state_json}"
    );
    assert_eq!(
        state_reply["stats"]["prsMergedToday"],
        json!(0),
        "private merges must not be counted in state.stats.prsMergedToday: {state_json}"
    );

    // 11. Concurrent privacy toggle overlapping delayed `Pull` (when initial `withheld` is empty!)
    // and delayed `TranscriptPage`: both must revalidate after async suspension and withhold/refuse.
    let (_race_root, race_core) = self::core()?;
    let _inherit_race_mod = crate::modules::register_for_hosts(
        &[&race_core.state.host],
        std::sync::Arc::new(InheritTestFlagModule),
    );
    crate::projector::spawn(&race_core);
    let race_tid = uuid::Uuid::new_v4().to_string();
    race_core
        .state
        .store
        .lock()
        .create(&race_tid, "Initially Public", ws(workspace.path()))?;
    crate::projector::compared(&race_core).await?;

    // 11a. Pull("directory") starts while 0 threads are flagged (`withheld_before` is empty);
    // before the read executes, `race_tid` becomes private and appends a secret item.
    {
        let hook_core = race_core.clone();
        let hook_tid = race_tid.clone();
        let hook = crate::session::set_test_pre_read_hook(
            &race_core.state.host,
            None,
            Box::new(move || {
                Box::pin(async move {
                    {
                        let mut store = hook_core.state.store.lock();
                        store.set_flag(&hook_tid, "private", true).unwrap();
                        store
                            .event(&json!({
                                "threadId": hook_tid,
                                "kind": "item",
                                "item": {
                                    "id": "race-secret-1",
                                    "threadId": hook_tid,
                                    "kind": "assistant",
                                    "state": "complete",
                                    "text": "RACE_DIRECTORY_SECRET"
                                }
                            }))
                            .unwrap();
                    }
                    crate::projector::compared(&hook_core).await.unwrap();
                })
            }),
        );
        let pull_dir = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::Pull {
                call: "directory".into(),
                args: json!({}),
                bulk: false,
            },
            None,
            oss_peer.clone(),
        )
        .await?;
        assert!(
            hook.completed(),
            "pre-read hook for Pull(directory) must complete on the target core"
        );
        let pull_dir_json = serde_json::to_string(&pull_dir)?;
        assert!(
            !pull_dir_json.contains(&race_tid) && !pull_dir_json.contains("RACE_DIRECTORY_SECRET"),
            "delayed Pull(directory) overlapping privacy toggle must strip newly-private thread even when withheld_before was empty: {pull_dir_json}"
        );
    }

    // 11b. TranscriptPage starts while thread is public (`require_peer_thread_allowed` precheck passes);
    // before `reader.transcript_page` runs, the thread becomes private and adds a secret item.
    let race_tid2 = uuid::Uuid::new_v4().to_string();
    race_core
        .state
        .store
        .lock()
        .create(&race_tid2, "Initially Public 2", ws(workspace.path()))?;
    {
        let hook_core = race_core.clone();
        let hook_tid = race_tid2.clone();
        let hook = crate::session::set_test_pre_read_hook(
            &race_core.state.host,
            Some(&race_tid2),
            Box::new(move || {
                Box::pin(async move {
                    let mut store = hook_core.state.store.lock();
                    store.set_flag(&hook_tid, "private", true).unwrap();
                    store
                        .event(&json!({
                            "threadId": hook_tid,
                            "kind": "item",
                            "item": {
                                "id": "race-secret-2",
                                "threadId": hook_tid,
                                "kind": "assistant",
                                "state": "complete",
                                "text": "RACE_TRANSCRIPT_SECRET"
                            }
                        }))
                        .unwrap();
                })
            }),
        );
        let page_res = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptPage {
                thread_id: race_tid2.clone(),
                before: None,
                allow_stale: false,
                lean: false,
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            hook.completed(),
            "pre-read hook for TranscriptPage must complete on the target thread"
        );
        assert!(
            page_res.is_err(),
            "delayed TranscriptPage overlapping privacy toggle must refuse newly-private thread, got {page_res:?}"
        );
    }

    // 11c. Toggle between the flag query (`find_thread`) and the content query
    // (`transcript_page` / `items_since`): because both run in one SQLite read
    // transaction (`unchecked_transaction()`), the content query reads from the
    // pre-toggle WAL snapshot and never exposes post-toggle private items, while
    // the next call sees the committed flag and refuses.
    let race_tid3 = uuid::Uuid::new_v4().to_string();
    {
        let mut store = race_core.state.store.lock();
        store.create(&race_tid3, "Pre-Toggle Public", ws(workspace.path()))?;
        store.event(&json!({
            "threadId": race_tid3,
            "kind": "item",
            "item": {
                "id": "public-before",
                "threadId": race_tid3,
                "kind": "assistant",
                "state": "complete",
                "text": "PUBLIC_BEFORE_TOGGLE"
            }
        }))?;
    }
    {
        let hook_core = race_core.clone();
        let hook_tid = race_tid3.clone();
        let hook = crate::session::set_test_mid_tx_hook(
            &race_core.state.host,
            &race_tid3,
            Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, "private", true).unwrap();
                store
                    .event(&json!({
                        "threadId": hook_tid,
                        "kind": "item",
                        "item": {
                            "id": "mid-tx-secret-tp",
                            "threadId": hook_tid,
                            "kind": "assistant",
                            "state": "complete",
                            "text": "MID_TX_TRANSCRIPT_SECRET"
                        }
                    }))
                    .unwrap();
            }),
        );
        let tp_snapshot = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptPage {
                thread_id: race_tid3.clone(),
                before: None,
                allow_stale: false,
                lean: false,
            },
            None,
            oss_peer.clone(),
        )
        .await?;
        assert!(
            hook.completed(),
            "mid-tx hook for TranscriptPage must complete on the target thread"
        );
        let tp_json = serde_json::to_string(&tp_snapshot)?;
        assert!(
            tp_json.contains("PUBLIC_BEFORE_TOGGLE")
                && !tp_json.contains("MID_TX_TRANSCRIPT_SECRET"),
            "TranscriptPage must read from the pinned pre-toggle SQLite snapshot when toggled mid-read: {tp_json}"
        );
        let tp_after = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptPage {
                thread_id: race_tid3.clone(),
                before: None,
                allow_stale: false,
                lean: false,
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            tp_after.is_err(),
            "subsequent TranscriptPage after mid-tx toggle must refuse incompatible peer"
        );
    }

    let race_tid4 = uuid::Uuid::new_v4().to_string();
    {
        let mut store = race_core.state.store.lock();
        store.create(&race_tid4, "Pre-Toggle Public Items", ws(workspace.path()))?;
        store.event(&json!({
            "threadId": race_tid4,
            "kind": "item",
            "item": {
                "id": "public-before-is",
                "threadId": race_tid4,
                "kind": "assistant",
                "state": "complete",
                "text": "PUBLIC_ITEMS_BEFORE"
            }
        }))?;
    }
    {
        let hook_core = race_core.clone();
        let hook_tid = race_tid4.clone();
        let hook = crate::session::set_test_mid_tx_hook(
            &race_core.state.host,
            &race_tid4,
            Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, "private", true).unwrap();
                store
                    .event(&json!({
                        "threadId": hook_tid,
                        "kind": "item",
                        "item": {
                            "id": "mid-tx-secret-is",
                            "threadId": hook_tid,
                            "kind": "assistant",
                            "state": "complete",
                            "text": "MID_TX_ITEMS_SINCE_SECRET"
                        }
                    }))
                    .unwrap();
            }),
        );
        let is_snapshot = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::ItemsSince {
                thread_id: race_tid4.clone(),
                after_seq: 0,
                refresh: vec![],
                gone_after: None,
                confirm: vec![],
                limit_bytes: None,
                changed: false,
            },
            None,
            oss_peer.clone(),
        )
        .await?;
        assert!(
            hook.completed(),
            "mid-tx hook for ItemsSince must complete on the target thread"
        );
        let is_json = serde_json::to_string(&is_snapshot)?;
        assert!(
            is_json.contains("PUBLIC_ITEMS_BEFORE")
                && !is_json.contains("MID_TX_ITEMS_SINCE_SECRET"),
            "ItemsSince must read from the pinned pre-toggle SQLite snapshot when toggled mid-read: {is_json}"
        );
        let is_after = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::ItemsSince {
                thread_id: race_tid4.clone(),
                after_seq: 0,
                refresh: vec![],
                gone_after: None,
                confirm: vec![],
                limit_bytes: None,
                changed: false,
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            is_after.is_err(),
            "subsequent ItemsSince after mid-tx toggle must refuse incompatible peer"
        );
    }

    // 12. Atomic flagged creation (`create_in_with_flags`, `create_import_with_flags`, and
    // workflow `"create"`): initial flags, rollback fence (`user_version = 3`), and
    // `FLAGGED_THREADS` are committed in the very first SQLite write, and retrying `"create"`
    // with flags against an unflagged existing ID fails closed.
    let (_create_root, create_core) = self::core()?;
    let _inherit_create_mod = crate::modules::register_for_hosts(
        &[&create_core.state.host],
        std::sync::Arc::new(InheritTestFlagModule),
    );
    let atomic_tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = create_core.state.store.lock();
        let created = store.create_in_with_flags(
            &atomic_tid,
            "Born Flagged",
            ws(workspace.path()),
            None,
            std::collections::BTreeSet::from([INHERIT_FLAG.into()]),
        )?;
        assert!(created.flags.contains(INHERIT_FLAG));
        let uv: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(
            uv, 3,
            "create_in_with_flags must set user_version=3 atomically"
        );
    }
    assert_eq!(
        crate::store::cached_thread_flags(&create_core.state.host, &atomic_tid),
        Some(std::collections::BTreeSet::from([INHERIT_FLAG.into()]))
    );
    let unflagged_tid = uuid::Uuid::new_v4().to_string();
    create_core.state.store.lock().create(
        &unflagged_tid,
        "Unflagged Existing",
        ws(workspace.path()),
    )?;
    let retry_flagged = crate::workflow::execute(
        &create_core,
        &unflagged_tid,
        "create",
        json!({
            "title": "Retry With Flag",
            "cwd": workspace.path(),
            "inheritedFlags": [INHERIT_FLAG]
        }),
        false,
    )
    .await;
    assert!(
        retry_flagged.is_err(),
        "retrying workflow create with flags against an existing unflagged thread must fail closed"
    );

    // 13. Concurrent privacy toggle during workflow `details` (`agentRead: true`):
    // - 13a. Incompatible peer across ALL response shapes (`records`, `state`, `transcript`,
    //   and header `details` without `agentRead`): when toggled between precheck/authorization
    //   and content queries, post-await revalidation rejects every response shape (`reply.thread.id`,
    //   `reply.threadId`, and `thread_id`).
    for view in ["records", "state", "transcript"] {
        let details_tid = uuid::Uuid::new_v4().to_string();
        race_core.state.store.lock().create(
            &details_tid,
            "Public Before Details Race",
            ws(workspace.path()),
        )?;
        let hook_core = race_core.clone();
        let hook_tid = details_tid.clone();
        let hook = crate::records::set_test_records_mid_tx_hook(
            &race_core.state.host,
            &details_tid,
            Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, INHERIT_FLAG, true).unwrap();
                store
                    .event(&json!({
                        "threadId": hook_tid,
                        "kind": "item",
                        "item": {
                            "id": format!("details-race-{view}"),
                            "threadId": hook_tid,
                            "kind": "assistant",
                            "state": "complete",
                            "text": "DETAILS_INCOMPATIBLE_RACE_SECRET"
                        }
                    }))
                    .unwrap();
            }),
        );
        let res = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "details".into(),
                input: Some(json!({
                    "id": details_tid,
                    "view": view,
                    "agentRead": true,
                    "restrictedRead": false
                })),
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            hook.completed(),
            "records mid-tx hook for details(view={view}) must complete on the target thread"
        );
        assert!(
            res.is_err(),
            "incompatible peer Workflow details(view={view}) must reject thread toggled mid-read, got {res:?}"
        );
    }

    // - 13b. Restricted remote read (`restrictedRead: true` from a flag-capable peer, e.g. a
    //   remote team conversation) across `records`, `state`, and `transcript`: when privacy is
    //   enabled and sensitive content appended strictly between `allow_restricted_flags` and the
    //   content queries, `read_thread_with_scope`'s SQLite read transaction (`_snapshot`) pins
    //   the pre-toggle snapshot so zero post-toggle secrets leak and `threadFlags` matches that
    //   snapshot, while the next restricted read sees the committed flag and refuses.
    let capable_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::from([INHERIT_FLAG.into()]),
        peer_supports_warp_orders: false,
    };
    for view in ["records", "state", "transcript"] {
        let restricted_tid = uuid::Uuid::new_v4().to_string();
        {
            let mut store = race_core.state.store.lock();
            store.create(
                &restricted_tid,
                "Public Before Restricted Read",
                ws(workspace.path()),
            )?;
            store.event(&json!({
                "threadId": restricted_tid,
                "kind": "item",
                "item": {
                    "id": format!("public-pre-{view}"),
                    "threadId": restricted_tid,
                    "kind": "assistant",
                    "state": "complete",
                    "text": "PUBLIC_RESTRICTED_BEFORE"
                }
            }))?;
        }
        let hook_core = race_core.clone();
        let hook_tid = restricted_tid.clone();
        let hook = crate::records::set_test_records_mid_tx_hook(
            &race_core.state.host,
            &restricted_tid,
            Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, INHERIT_FLAG, true).unwrap();
                store
                    .event(&json!({
                        "threadId": hook_tid,
                        "kind": "item",
                        "item": {
                            "id": format!("restricted-secret-{view}"),
                            "threadId": hook_tid,
                            "kind": "assistant",
                            "state": "complete",
                            "text": "POST_TOGGLE_RESTRICTED_SECRET"
                        }
                    }))
                    .unwrap();
                store
                    .ask(
                        &hook_tid,
                        json!({
                            "questions": [{
                                "question": "POST_TOGGLE_RESTRICTED_QUESTION?",
                                "blocked_on": "Confidential",
                                "context": "Confidential"
                            }]
                        }),
                    )
                    .unwrap();
            }),
        );
        let pre_snapshot = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("capable-peer".into()),
            Request::Workflow {
                thread_id: restricted_tid.clone(),
                operation: "details".into(),
                input: Some(json!({
                    "id": restricted_tid,
                    "view": view,
                    "agentRead": true,
                    "restrictedRead": true
                })),
            },
            None,
            capable_peer.clone(),
        )
        .await?;
        assert!(
            hook.completed(),
            "records mid-tx hook for restricted details(view={view}) must complete on the target thread"
        );
        let pre_json = serde_json::to_string(&pre_snapshot)?;
        assert!(
            !pre_json.contains("POST_TOGGLE_RESTRICTED_SECRET")
                && !pre_json.contains("POST_TOGGLE_RESTRICTED_QUESTION"),
            "restricted remote details(view={view}) must read from the pinned pre-toggle SQLite snapshot: {pre_json}"
        );
        if view == "transcript" {
            assert_eq!(
                pre_snapshot["threadFlags"],
                json!([]),
                "transcript threadFlags must match the pre-toggle snapshot"
            );
        }
        let after_toggle = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("capable-peer".into()),
            Request::Workflow {
                thread_id: restricted_tid.clone(),
                operation: "details".into(),
                input: Some(json!({
                    "id": restricted_tid,
                    "view": view,
                    "agentRead": true,
                    "restrictedRead": true
                })),
            },
            None,
            capable_peer.clone(),
        )
        .await;
        assert!(
            after_toggle.is_err(),
            "subsequent restricted remote details(view={view}) after toggle must refuse"
        );
    }

    // 14. Backend `waiting` and `request_status` for an incompatible peer on a public parent
    // that has BOTH an unfinished delegated private child (with a pending question + pending
    // approval + outgoing request) AND an unfinished delegated public child (with a pending
    // question): must strip all private child state and fall through to the public child.
    let (parent_req_id, del_priv_child_id, del_pub_child_id) = {
        let mut store = core.state.store.lock();
        let req_id = uuid::Uuid::new_v4().to_string();
        store.conn.execute(
            "INSERT INTO requests(id, thread_id, body) VALUES(?1, ?2, ?3)",
            rusqlite::params![
                &req_id,
                &public_id,
                serde_json::to_string(&json!({
                    "id": req_id,
                    "threadId": public_id,
                    "state": "running",
                    "caller": {"kind": "human"}
                }))?
            ],
        )?;
        let priv_cid = uuid::Uuid::new_v4().to_string();
        store.create(&priv_cid, "Delegated Private Child", ws(workspace.path()))?;
        let mut priv_child = store.thread(&priv_cid)?;
        priv_child.parent = Some(public_id.clone());
        priv_child.delegation = Some(crate::model::Delegation::Working);
        priv_child.flags.insert("private".into());
        store.save_thread(&priv_child)?;
        store.ask(
            &priv_cid,
            json!({
                "questions": [{
                    "question": "SECRET_DELEGATED_CHILD_QUESTION?",
                    "blocked_on": "Private child blocker",
                    "context": "Confidential delegated context"
                }]
            }),
        )?;
        store.event(&json!({
            "threadId": priv_cid,
            "kind": "item",
            "item": {
                "id": "secret-child-approval-1",
                "threadId": priv_cid,
                "kind": "approval",
                "state": "pending",
                "text": "SECRET_DELEGATED_CHILD_APPROVAL"
            }
        }))?;
        let outgoing_priv_req = uuid::Uuid::new_v4().to_string();
        store.conn.execute(
            "INSERT INTO requests(id, thread_id, body) VALUES(?1, ?2, ?3)",
            rusqlite::params![
                &outgoing_priv_req,
                &priv_cid,
                serde_json::to_string(&json!({
                    "id": outgoing_priv_req,
                    "threadId": priv_cid,
                    "state": "running",
                    "caller": {"kind": "thread", "thread": public_id}
                }))?
            ],
        )?;

        let pub_cid = uuid::Uuid::new_v4().to_string();
        store.create(&pub_cid, "Delegated Public Child", ws(workspace.path()))?;
        let mut pub_child = store.thread(&pub_cid)?;
        pub_child.parent = Some(public_id.clone());
        pub_child.delegation = Some(crate::model::Delegation::Working);
        store.save_thread(&pub_child)?;
        store.ask(
            &pub_cid,
            json!({
                "questions": [{
                    "question": "PUBLIC_DELEGATED_CHILD_QUESTION?",
                    "blocked_on": "Public child blocker",
                    "context": "Public delegated context"
                }]
            }),
        )?;
        (req_id, priv_cid, pub_cid)
    };

    let waiting_reply = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Backend {
            method: "waiting".into(),
            params: json!({"threadId": public_id}),
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    let waiting_json = serde_json::to_string(&waiting_reply)?;
    assert!(
        !waiting_json.contains(&del_priv_child_id)
            && !waiting_json.contains("SECRET_DELEGATED_CHILD_QUESTION")
            && !waiting_json.contains("SECRET_DELEGATED_CHILD_APPROVAL"),
        "Backend waiting leaked private delegated child to incompatible peer: {waiting_json}"
    );
    assert!(
        waiting_json.contains(&del_pub_child_id)
            && waiting_json.contains("PUBLIC_DELEGATED_CHILD_QUESTION"),
        "Backend waiting should preserve allowed public delegated child: {waiting_json}"
    );

    let req_status_reply = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Backend {
            method: "request_status".into(),
            params: json!({"threadId": public_id, "requestId": parent_req_id}),
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    let req_status_json = serde_json::to_string(&req_status_reply)?;
    assert!(
        !req_status_json.contains(&del_priv_child_id)
            && !req_status_json.contains("SECRET_DELEGATED_CHILD_QUESTION")
            && !req_status_json.contains("SECRET_DELEGATED_CHILD_APPROVAL"),
        "Backend request_status leaked private delegated child to incompatible peer: {req_status_json}"
    );
    assert!(
        req_status_json.contains("PUBLIC_DELEGATED_CHILD_QUESTION"),
        "Backend request_status should surface allowed public delegated child question: {req_status_json}"
    );

    // 15. Local brief listing (`briefs::read_for`) and prefix lookup read `readable_threads`
    // and local brief contents from one SQLite snapshot: a concurrent toggle + sensitive brief
    // write strictly between `readable_threads` and `plan_summaries` never leaks into the
    // in-flight listing, and the next listing excludes the newly-flagged sibling.
    let brief_caller_id = "00000000-0000-4000-8000-feedb1eef001";
    let brief_pub_sibling = uuid::Uuid::new_v4().to_string();
    let brief_race_sibling = uuid::Uuid::new_v4().to_string();
    {
        let mut store = race_core.state.store.lock();
        store.create(brief_caller_id, "Scoped Brief Caller", ws(workspace.path()))?;
        store.create(
            &brief_pub_sibling,
            "Public Brief Sibling",
            ws(workspace.path()),
        )?;
        store.create(
            &brief_race_sibling,
            "Initially Public Sibling",
            ws(workspace.path()),
        )?;
        store.create_brief(
            &brief_pub_sibling,
            json!({
                "title": "PUBLIC_SIBLING_BRIEF",
                "summary": "Public summary",
                "text": "Public body"
            }),
        )?;
    }
    let race_brief_id = std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
    {
        let hook_core = race_core.clone();
        let hook_tid = brief_race_sibling.clone();
        let out_id = race_brief_id.clone();
        let hook = crate::briefs::set_test_briefs_mid_tx_hook(
            &race_core.state.host,
            Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, INHERIT_FLAG, true).unwrap();
                let brief = store
                    .create_brief(
                        &hook_tid,
                        json!({
                            "title": "SENSITIVE_MID_TX_BRIEF_TITLE",
                            "summary": "SENSITIVE_MID_TX_BRIEF_SUMMARY",
                            "text": "SENSITIVE_MID_TX_BRIEF_BODY"
                        }),
                    )
                    .unwrap();
                *out_id.lock() = brief["id"].as_str().unwrap().to_owned();
            }),
        );
        let in_flight_list =
            crate::briefs::read_for(&race_core, Some(brief_caller_id), json!({})).await?;
        assert!(
            hook.completed(),
            "briefs mid-tx hook must complete on the target core"
        );
        let in_flight_json = serde_json::to_string(&in_flight_list)?;
        assert!(
            in_flight_json.contains("PUBLIC_SIBLING_BRIEF")
                && !in_flight_json.contains("SENSITIVE_MID_TX_BRIEF_TITLE")
                && !in_flight_json.contains("SENSITIVE_MID_TX_BRIEF_SUMMARY"),
            "brief listing must read from the pinned pre-toggle SQLite snapshot: {in_flight_json}"
        );
    }
    let after_list = crate::briefs::read_for(&race_core, Some(brief_caller_id), json!({})).await?;
    let after_list_json = serde_json::to_string(&after_list)?;
    assert!(
        after_list_json.contains("PUBLIC_SIBLING_BRIEF")
            && !after_list_json.contains("SENSITIVE_MID_TX_BRIEF_TITLE")
            && !after_list_json.contains("SENSITIVE_MID_TX_BRIEF_SUMMARY"),
        "subsequent brief listing after toggle must exclude newly-private sibling: {after_list_json}"
    );
    let prefix = race_brief_id.lock()[..8].to_owned();
    let prefix_after =
        crate::briefs::read_for(&race_core, Some(brief_caller_id), json!({"id": prefix})).await;
    assert!(
        prefix_after.is_err(),
        "scoped brief prefix lookup must exclude newly-private sibling brief"
    );

    // 16. Three-host delayed flag replication (Owner A -> Capable Hub B -> Incompatible Peer C):
    // Owner A creates a public thread, Hub B replicates it and warms its `peer_rows` turn cache,
    // and then Owner A marks the thread private (`INHERIT_FLAG`) and appends sensitive content
    // BEFORE Hub B receives the flag update. Incompatible Peer C requesting `Pull("turns")`,
    // `TranscriptPage`, `ItemsSince`, or `Workflow("details")` through Hub B must be refused
    // (neither relayed using B's capabilities nor served from B's cached replica).
    struct CapableSessionToOwner {
        owner: Core,
        hub_host: String,
        policy: crate::session::CallPolicy,
    }
    impl crate::peers::Session for CapableSessionToOwner {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            let policy = self.policy.clone();
            Box::pin(async move {
                crate::session::handle_in_with_policy(
                    &self.owner,
                    Actor::Peer(self.hub_host.clone()),
                    request,
                    None,
                    policy,
                )
                .await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [
                        crate::link::PULL,
                        crate::link::THREAD_FLAGS,
                        crate::link::PEER_AGENT_READS
                    ],
                    "supportedFlags": [INHERIT_FLAG]
                }
            })
        }
    }

    let (_owner_a_root, owner_a) = self::core()?;
    let (_hub_b_root, hub_b) = self::core()?;
    let _inherit_relay_mod = crate::modules::register_for_hosts(
        &[&owner_a.state.host, &hub_b.state.host],
        std::sync::Arc::new(InheritTestFlagModule),
    );
    crate::projector::spawn(&hub_b);
    let owner_a_host = owner_a.state.host.clone();
    let hub_b_host = hub_b.state.host.clone();
    let a_peer_on_b = std::sync::Arc::new(crate::peers::Peer::new(
        owner_a_host.clone(),
        "owner-a".into(),
        std::sync::Arc::new(CapableSessionToOwner {
            owner: owner_a.clone(),
            hub_host: hub_b_host.clone(),
            policy: capable_peer.clone(),
        }),
    ));
    a_peer_on_b
        .synced
        .store(true, std::sync::atomic::Ordering::SeqCst);
    hub_b.state.peers.register(a_peer_on_b)?;

    let relay_tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store_a = owner_a.state.store.lock();
        store_a.create(&relay_tid, "Owner A Thread", ws(workspace.path()))?;
        store_a.event(&json!({
            "threadId": relay_tid,
            "kind": "item",
            "item": {
                "id": "a-initial-item",
                "threadId": relay_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "INITIAL_PUBLIC_A_TURN"
            }
        }))?;
        let unflagged_replica = store_a.thread(&relay_tid)?;
        hub_b
            .state
            .store
            .lock()
            .replica_put_thread(&unflagged_replica)?;
        hub_b
            .state
            .replicas
            .lock()
            .insert(relay_tid.clone(), owner_a_host.clone());
    }
    crate::projector::spawn(&owner_a);
    crate::projector::compared(&owner_a).await?;

    // Warm Hub B's `peer_rows` local turn cache as Hub B's own User while the thread is still public.
    let b_user_warm = handle(
        &hub_b,
        Actor::User,
        Request::Pull {
            call: "turns".into(),
            args: json!({"threadId": relay_tid}),
            bulk: false,
        },
    )
    .await?;
    assert!(
        serde_json::to_string(&b_user_warm)?.contains("INITIAL_PUBLIC_A_TURN"),
        "Hub B User should warm turns from Owner A while public"
    );

    // Owner A now marks the thread private (`INHERIT_FLAG`) and appends sensitive content
    // BEFORE Hub B receives any replica flag update!
    {
        let mut store_a = owner_a.state.store.lock();
        store_a.set_flag(&relay_tid, INHERIT_FLAG, true)?;
        store_a.event(&json!({
            "threadId": relay_tid,
            "kind": "item",
            "item": {
                "id": "a-private-secret",
                "threadId": relay_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "RELAY_BYPASS_SECRET_TURN"
            }
        }))?;
    }
    crate::projector::compared(&owner_a).await?;
    assert!(
        hub_b
            .state
            .store
            .lock()
            .thread(&relay_tid)?
            .flags
            .is_empty(),
        "Hub B still holds a stale unflagged replica"
    );

    // Incompatible Peer C asks Hub B for `Pull("turns")` (both single `threadId` and batch
    // `threadIds`), `TranscriptPage`, `ItemsSince`, and `Workflow("details")` without `local:true`.
    let c_turns_single = crate::session::handle_in_with_policy(
        &hub_b,
        Actor::Peer("incompatible-c".into()),
        Request::Pull {
            call: "turns".into(),
            args: json!({"threadId": relay_tid}),
            bulk: false,
        },
        None,
        oss_peer.clone(),
    )
    .await;
    assert!(
        c_turns_single.is_err(),
        "Hub B must refuse relaying Pull(turns) for non-owned thread to Peer C, got {c_turns_single:?}"
    );
    let c_turns_batch = crate::session::handle_in_with_policy(
        &hub_b,
        Actor::Peer("incompatible-c".into()),
        Request::Pull {
            call: "turns".into(),
            args: json!({"threadIds": [relay_tid], "limitRows": 10}),
            bulk: false,
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    assert_eq!(
        c_turns_batch["entries"],
        json!([]),
        "Hub B batch Pull(turns) must exclude non-owned threads for Peer C: {c_turns_batch}"
    );
    let c_tp = crate::session::handle_in_with_policy(
        &hub_b,
        Actor::Peer("incompatible-c".into()),
        Request::TranscriptPage {
            thread_id: relay_tid.clone(),
            before: None,
            allow_stale: false,
            lean: false,
        },
        None,
        oss_peer.clone(),
    )
    .await;
    assert!(
        c_tp.is_err(),
        "Hub B must refuse Peer C TranscriptPage for non-owned replica"
    );
    let c_items = crate::session::handle_in_with_policy(
        &hub_b,
        Actor::Peer("incompatible-c".into()),
        Request::ItemsSince {
            thread_id: relay_tid.clone(),
            after_seq: 0,
            refresh: vec![],
            gone_after: None,
            confirm: vec![],
            limit_bytes: None,
            changed: false,
        },
        None,
        oss_peer.clone(),
    )
    .await;
    assert!(
        c_items.is_err(),
        "Hub B must refuse Peer C ItemsSince for non-owned replica"
    );
    let c_details = crate::session::handle_in_with_policy(
        &hub_b,
        Actor::Peer("incompatible-c".into()),
        Request::Workflow {
            thread_id: String::new(),
            operation: "details".into(),
            input: Some(json!({
                "id": relay_tid,
                "view": "transcript",
                "agentRead": true,
                "restrictedRead": false
            })),
        },
        None,
        oss_peer.clone(),
    )
    .await;
    assert!(
        c_details.is_err(),
        "Hub B must refuse relaying Workflow(details) for non-owned thread to Peer C"
    );

    // 17. Archive format fence: unflagged archives stay at `schemaVersion: 4` for backwards
    // compatibility, whereas flagged archives export `schemaVersion: 5` so older `ac5ca101`
    // binaries (`archive["schemaVersion"] != 4`) and unrecognized-flag OSS binaries fail closed
    // instead of silently discarding `flags`.
    let archive_pub_tid = uuid::Uuid::new_v4().to_string();
    let archive_priv_tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = race_core.state.store.lock();
        store.create(&archive_pub_tid, "Public Archive", ws(workspace.path()))?;
        store.create(&archive_priv_tid, "Flagged Archive", ws(workspace.path()))?;
        store.set_flag(&archive_priv_tid, INHERIT_FLAG, true)?;
        store.archive_thread(&archive_pub_tid)?;
        store.archive_thread(&archive_priv_tid)?;

        let pub_manifest: Value = serde_json::from_str(&fs_err::read_to_string(
            store.archive_dir(&archive_pub_tid).join("manifest.json"),
        )?)?;
        let priv_manifest: Value = serde_json::from_str(&fs_err::read_to_string(
            store.archive_dir(&archive_priv_tid).join("manifest.json"),
        )?)?;
        assert_eq!(
            pub_manifest["schemaVersion"],
            json!(4),
            "unflagged thread archives must retain schemaVersion 4"
        );
        assert_eq!(
            priv_manifest["schemaVersion"],
            json!(5),
            "flagged thread archives must export schemaVersion 5 so older readers reject them"
        );
        // Older `ac5ca101` reader compatibility check (`archive["schemaVersion"] != 4`):
        assert_ne!(
            priv_manifest["schemaVersion"],
            json!(4),
            "ac5ca101 reader (`schemaVersion != 4`) rejects flagged archive before dropping flags"
        );

        let restore_dir = tempfile::tempdir()?;
        let mut restore_store = crate::store::Store::open(restore_dir.path())?;
        let _inherit_restore_mod = crate::modules::register_for_hosts(
            &[&restore_store.host],
            std::sync::Arc::new(InheritTestFlagModule),
        );
        let restored_pub = restore_store.restore_archive(&store.archive_dir(&archive_pub_tid))?;
        assert!(restored_pub.flags.is_empty());
        let restored_priv = restore_store.restore_archive(&store.archive_dir(&archive_priv_tid))?;
        assert!(
            restored_priv.flags.contains(INHERIT_FLAG),
            "capable reader must restore schemaVersion 5 archive with flags intact"
        );
        let uv: i64 = restore_store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(uv, 3, "restoring a flagged archive must arm rollback fence");

        // An unrecognized flag in a schemaVersion 5 archive fails closed on OSS/incapable readers.
        let mut oss_unknown_manifest = priv_manifest.clone();
        oss_unknown_manifest["details"]["thread"]["id"] = json!(uuid::Uuid::new_v4().to_string());
        oss_unknown_manifest["details"]["thread"]["flags"] = json!(["unrecognized_oss_flag"]);
        let unknown_dir = tempfile::tempdir()?;
        fs_err::write(
            unknown_dir.path().join("manifest.json"),
            serde_json::to_string(&oss_unknown_manifest)?,
        )?;
        assert!(
            restore_store.restore_archive(unknown_dir.path()).is_err(),
            "OSS reader without module support must reject schemaVersion 5 archive with unknown flags"
        );
    }

    // 18. Incompatible-peer `Request::Warp` enforcement (targets, responses, and forwarding):
    // An older `ac5ca101` / OSS parent holding stale replica metadata must not be able to run
    // `warp act` (`set_hold`, returning full `Thread` with `instructions` + `scratchpad`),
    // `warp send`, `warp finish`, or `warp dissolve` on a newly-private child, nor transitively
    // relay `Request::Warp` through Hub B to Owner A; `warp list` must omit private members; and
    // outbound forwarding from a local thread to an incompatible peer must fail closed.
    let warp_parent_id = uuid::Uuid::new_v4().to_string();
    let warp_priv_child_id = uuid::Uuid::new_v4().to_string();
    let warp_pub_child_id = uuid::Uuid::new_v4().to_string();
    let warp_group_id = {
        let mut store = core.state.store.lock();
        let w = store.create_warp("warp-policy-test")?;
        let mut parent_row = store.thread(&public_id)?;
        parent_row.id = warp_parent_id.clone();
        parent_row.title = "Remote Older Parent".into();
        parent_row.host = "remote-peer".into();
        parent_row.warp = Some(w.id.clone());
        parent_row.flags.clear();
        store.replica_put_thread(&parent_row)?;

        store.create(
            &warp_priv_child_id,
            "Newly Private Child",
            ws(workspace.path()),
        )?;
        let mut priv_child = store.thread(&warp_priv_child_id)?;
        priv_child.parent = Some(warp_parent_id.clone());
        priv_child.warp = Some(w.id.clone());
        priv_child.delegation = Some(crate::model::Delegation::Working);
        priv_child.instructions = "TOP_SECRET_CHILD_INSTRUCTIONS".into();
        priv_child.scratchpad = "TOP_SECRET_CHILD_SCRATCHPAD".into();
        priv_child.flags.insert("private".into());
        store.save_thread(&priv_child)?;

        store.create(
            &warp_pub_child_id,
            "Allowed Public Child",
            ws(workspace.path()),
        )?;
        let mut pub_child = store.thread(&warp_pub_child_id)?;
        pub_child.parent = Some(warp_parent_id.clone());
        pub_child.warp = Some(w.id.clone());
        pub_child.delegation = Some(crate::model::Delegation::Working);
        store.save_thread(&pub_child)?;
        w.id
    };

    for blocked_warp_input in [
        json!({
            "op": "act",
            "thread": warp_priv_child_id,
            "action": {"action": "set_hold", "hold": "paused"}
        }),
        json!({
            "op": "send",
            "thread": warp_priv_child_id,
            "kind": "request",
            "text": "ping private child"
        }),
        json!({
            "op": "finish",
            "thread": warp_priv_child_id
        }),
        json!({
            "op": "dissolve",
            "warp": warp_group_id
        }),
    ] {
        let res = crate::session::handle_in_with_policy(
            &core,
            Actor::Peer("remote-peer".into()),
            Request::Warp {
                caller: warp_parent_id.clone(),
                input: blocked_warp_input.clone(),
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            res.is_err(),
            "incompatible peer Request::Warp must fail closed for {blocked_warp_input}, got {res:?}"
        );
    }

    // Allowed public sibling still works for the older peer over `Request::Warp`.
    let pub_hold = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Warp {
            caller: warp_parent_id.clone(),
            input: json!({
                "op": "act",
                "thread": warp_pub_child_id,
                "action": {"action": "set_hold", "hold": "paused"}
            }),
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    assert_eq!(pub_hold["id"], json!(warp_pub_child_id));

    // `WarpOp::List` strips private members for incompatible peers.
    let warp_listed = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Warp {
            caller: warp_parent_id.clone(),
            input: json!({"op": "list"}),
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    let warp_listed_json = serde_json::to_string(&warp_listed)?;
    assert!(
        !warp_listed_json.contains(&warp_priv_child_id)
            && warp_listed_json.contains(&warp_pub_child_id),
        "WarpOp::List must strip private members for incompatible peer: {warp_listed_json}"
    );

    // Transitive 3-host `Request::Warp` relay through Hub B to Owner A is refused even when
    // Hub B's replica of `relay_tid` is stale and unflagged.
    let c_warp_relay = crate::session::handle_in_with_policy(
        &hub_b,
        Actor::Peer("incompatible-c".into()),
        Request::Warp {
            caller: warp_parent_id.clone(),
            input: json!({
                "op": "act",
                "thread": relay_tid,
                "action": {"action": "set_hold", "hold": "paused"}
            }),
        },
        None,
        oss_peer.clone(),
    )
    .await;
    assert!(
        c_warp_relay.is_err(),
        "Hub B must refuse transitive Request::Warp relay to Owner A, got {c_warp_relay:?}"
    );

    // Outbound `warps::execute` forwarding from a flagged caller to an incompatible peer fails closed.
    struct IncompatiblePeerSession;
    impl crate::peers::Session for IncompatiblePeerSession {
        fn request(
            &self,
            _request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async { anyhow::bail!("unexpected outbound frame to incompatible peer") })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"capabilities": []}})
        }
    }
    let old_remote_host = "old-remote-host-id";
    core.state
        .peers
        .register(std::sync::Arc::new(crate::peers::Peer::new(
            old_remote_host.into(),
            "old-remote".into(),
            std::sync::Arc::new(IncompatiblePeerSession),
        )))?;
    let remote_child_tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let mut rc = store.thread(&public_id)?;
        rc.id = remote_child_tid.clone();
        rc.title = "Remote Child".into();
        rc.host = old_remote_host.into();
        rc.parent = Some(private_id.clone());
        rc.flags.clear();
        store.replica_put_thread(&rc)?;
    }
    core.state
        .replicas
        .lock()
        .insert(remote_child_tid.clone(), old_remote_host.into());
    let outbound_act = crate::warps::execute(
        &core,
        &private_id,
        json!({
            "op": "act",
            "thread": remote_child_tid,
            "action": {"action": "set_hold", "hold": "paused"}
        }),
    )
    .await;
    assert!(
        outbound_act.is_err(),
        "outbound warps::execute from flagged caller to incompatible peer must fail closed: {outbound_act:?}"
    );

    // Outbound `warps::execute` `send(kind: "request")` where peer is initially capable during
    // `foreign_target`'s preliminary check, then downgrades to an incompatible connection right
    // before transport delivery: must carry `requiredFlags` / `required_flags` into the session
    // and fail closed without delivering the private-derived request!
    struct DowngradingBeforeSendSession {
        downgraded: std::sync::atomic::AtomicBool,
        observed_flags: std::sync::Arc<parking_lot::Mutex<std::collections::BTreeSet<String>>>,
        delivered: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl crate::peers::Session for DowngradingBeforeSendSession {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.request_requiring_flags(request, std::collections::BTreeSet::new())
        }
        fn request_requiring_flags(
            &self,
            request: Request,
            mut required_flags: std::collections::BTreeSet<String>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            for f in request.required_thread_flags() {
                required_flags.insert(f.to_owned());
            }
            *self.observed_flags.lock() = required_flags.clone();
            // Simulate control dropping and reconnecting to `261130-ac5ca101` (`capabilities: []`)
            // right between the preliminary check and actual connection selection!
            self.downgraded
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let delivered = self.delivered.clone();
            Box::pin(async move {
                if !required_flags.is_empty() {
                    anyhow::bail!(
                        "The daemon on downgrading-remote cannot enforce thread flag {:?}",
                        required_flags.iter().next().unwrap()
                    );
                }
                delivered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(json!({"ok": true}))
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            if self.downgraded.load(std::sync::atomic::Ordering::SeqCst) {
                json!({"state": "connected", "daemon": {"capabilities": []}})
            } else {
                json!({
                    "state": "connected",
                    "daemon": {
                        "capabilities": [
                            crate::link::wire::THREAD_FLAGS,
                            crate::link::thread_flag_capability("private")
                        ]
                    }
                })
            }
        }
    }

    let downgrade_host = "downgrading-remote-host";
    let observed_flags =
        std::sync::Arc::new(parking_lot::Mutex::new(std::collections::BTreeSet::new()));
    let downgrade_delivered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    core.state
        .peers
        .register(std::sync::Arc::new(crate::peers::Peer::new(
            downgrade_host.into(),
            "downgrading-remote".into(),
            std::sync::Arc::new(DowngradingBeforeSendSession {
                downgraded: std::sync::atomic::AtomicBool::new(false),
                observed_flags: observed_flags.clone(),
                delivered: downgrade_delivered.clone(),
            }),
        )))?;
    let downgrade_target_tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let mut dt = store.thread(&public_id)?;
        dt.id = downgrade_target_tid.clone();
        dt.title = "Downgrade Target".into();
        dt.host = downgrade_host.into();
        dt.flags.clear();
        store.replica_put_thread(&dt)?;
    }
    core.state
        .replicas
        .lock()
        .insert(downgrade_target_tid.clone(), downgrade_host.into());

    let downgrade_send = crate::warps::execute(
        &core,
        &private_id,
        json!({
            "op": "send",
            "thread": downgrade_target_tid,
            "kind": "request",
            "text": "PRIVATE_DERIVED_STEER_ON_DOWNGRADE"
        }),
    )
    .await;
    assert!(
        downgrade_send.is_err(),
        "mid-flight downgrade before sending Warp send(kind:request) must fail closed: {downgrade_send:?}"
    );
    assert!(
        observed_flags.lock().contains("private"),
        "forwarded Request::Warp must carry caller's private flag requirement into transport"
    );
    assert_eq!(
        downgrade_delivered.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "zero frames delivered after connection downgrade"
    );

    // 19. Sidebar move responses (`MoveThread` and `MoveWarp`, via BOTH direct `Request::Act`
    // and `Request::Warp` `op: "act"`) must strip private sibling threads (`instructions`,
    // `scratchpad`, `title`) when moving a public thread or public warp past a private sibling.
    let move_pub_tid = uuid::Uuid::new_v4().to_string();
    let move_priv_sibling_tid = uuid::Uuid::new_v4().to_string();
    let move_pub_warp_id = {
        let mut store = race_core.state.store.lock();
        let w = store.create_warp("public-move-warp")?;
        let mut delegate_parent = store.thread(&race_tid)?;
        delegate_parent.id = uuid::Uuid::new_v4().to_string();
        delegate_parent.title = "Remote Delegate Mover".into();
        delegate_parent.host = "mover-peer".into();
        delegate_parent.delegate = true;
        delegate_parent.flags.clear();
        store.replica_put_thread(&delegate_parent)?;

        store.create(
            &move_priv_sibling_tid,
            "Private Sidebar Sibling",
            ws(workspace.path()),
        )?;
        let mut priv_sib = store.thread(&move_priv_sibling_tid)?;
        priv_sib.instructions = "SIDEBAR_MOVE_SECRET_INSTRUCTIONS".into();
        priv_sib.scratchpad = "SIDEBAR_MOVE_SECRET_SCRATCHPAD".into();
        priv_sib.flags.insert(INHERIT_FLAG.into());
        store.save_thread(&priv_sib)?;

        store.create(&move_pub_tid, "Public Sidebar Mover", ws(workspace.path()))?;
        store.assign_warp(&move_pub_tid, Some(&w.id))?;
        (w.id, delegate_parent.id)
    };

    let direct_move_thread = crate::session::handle_in_with_policy(
        &race_core,
        Actor::Peer("mover-peer".into()),
        Request::Act {
            action: crate::action::Action::MoveThread {
                id: move_pub_tid.clone(),
                position: 0,
                warp: Some(move_pub_warp_id.0.clone()),
                raise_only: false,
            },
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    let direct_move_json = serde_json::to_string(&direct_move_thread)?;
    assert!(
        direct_move_json.contains(&move_pub_tid)
            && !direct_move_json.contains(&move_priv_sibling_tid)
            && !direct_move_json.contains("SIDEBAR_MOVE_SECRET_INSTRUCTIONS")
            && !direct_move_json.contains("SIDEBAR_MOVE_SECRET_SCRATCHPAD"),
        "direct Request::Act MoveThread leaked private sibling: {direct_move_json}"
    );

    let direct_move_warp = crate::session::handle_in_with_policy(
        &race_core,
        Actor::Peer("mover-peer".into()),
        Request::Act {
            action: crate::action::Action::MoveWarp {
                warp: move_pub_warp_id.0.clone(),
                placement: crate::model::Placement::Active,
                before: None,
                anchor: Default::default(),
            },
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    let direct_move_warp_json = serde_json::to_string(&direct_move_warp)?;
    assert!(
        !direct_move_warp_json.contains(&move_priv_sibling_tid)
            && !direct_move_warp_json.contains("SIDEBAR_MOVE_SECRET_INSTRUCTIONS")
            && !direct_move_warp_json.contains("SIDEBAR_MOVE_SECRET_SCRATCHPAD"),
        "direct Request::Act MoveWarp leaked private sibling: {direct_move_warp_json}"
    );

    let warp_move_thread = crate::session::handle_in_with_policy(
        &race_core,
        Actor::Peer("mover-peer".into()),
        Request::Warp {
            caller: move_pub_warp_id.1.clone(),
            input: json!({
                "op": "act",
                "thread": move_pub_tid,
                "action": {
                    "action": "move_thread",
                    "position": 0,
                    "warp": move_pub_warp_id.0
                }
            }),
        },
        None,
        oss_peer.clone(),
    )
    .await?;
    let warp_move_json = serde_json::to_string(&warp_move_thread)?;
    assert!(
        warp_move_json.contains(&move_pub_tid)
            && !warp_move_json.contains(&move_priv_sibling_tid)
            && !warp_move_json.contains("SIDEBAR_MOVE_SECRET_INSTRUCTIONS")
            && !warp_move_json.contains("SIDEBAR_MOVE_SECRET_SCRATCHPAD"),
        "Request::Warp move_thread leaked private sibling: {warp_move_json}"
    );

    // 20. Existing older-peer watch subscription across a privacy toggle + persisted retries +
    // connection capability changes + local restricted watcher isolation:
    // An older `ac5ca101` peer subscribes to a public thread (and a second public sibling)
    // before the first thread becomes private (`INHERIT_FLAG`) and emits a settled watch digest.
    // `deliver_outbox` must withhold the private digest (even across retries, connection swaps,
    // or later flag removal because `sourceFlags` was recorded at digest time) while still
    // delivering the public sibling's digest; once the peer upgrades to support `INHERIT_FLAG`,
    // `deliver_outbox` delivers cleanly without exposing internal `sourceFlags` on the wire.
    struct RecordingWatchPeerSession {
        supports_private: std::sync::atomic::AtomicBool,
        received: std::sync::Arc<parking_lot::Mutex<Vec<Value>>>,
    }
    impl crate::peers::Session for RecordingWatchPeerSession {
        fn request(
            &self,
            request: Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            let received = self.received.clone();
            Box::pin(async move {
                if let Request::PeerEvent { id, body } = request {
                    received.lock().push(body);
                    return Ok(json!({"id": id, "event": "ack"}));
                }
                anyhow::bail!("unexpected request on watch peer")
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            if self
                .supports_private
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                json!({
                    "state": "connected",
                    "daemon": {
                        "capabilities": [
                            crate::link::wire::THREAD_FLAGS,
                            crate::link::thread_flag_capability(INHERIT_FLAG)
                        ]
                    }
                })
            } else {
                json!({"state": "connected", "daemon": {"capabilities": []}})
            }
        }
    }

    let watch_peer_host = "older-watcher-host";
    let received_events = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let watch_session = std::sync::Arc::new(RecordingWatchPeerSession {
        supports_private: std::sync::atomic::AtomicBool::new(false),
        received: received_events.clone(),
    });
    race_core
        .state
        .peers
        .register(std::sync::Arc::new(crate::peers::Peer::new(
            watch_peer_host.into(),
            "older-watcher".into(),
            watch_session.clone(),
        )))?;

    let watched_priv_tid = uuid::Uuid::new_v4().to_string();
    let watched_pub_tid = uuid::Uuid::new_v4().to_string();
    let remote_watcher_tid = uuid::Uuid::new_v4().to_string();
    {
        let mut store = race_core.state.store.lock();
        let mut watcher_row = store.thread(&move_pub_tid)?;
        watcher_row.id = remote_watcher_tid.clone();
        watcher_row.title = "Older Remote Watcher".into();
        watcher_row.host = watch_peer_host.into();
        watcher_row.flags.clear();
        store.replica_put_thread(&watcher_row)?;

        store.create(
            &watched_priv_tid,
            "Initially Public Watched",
            ws(workspace.path()),
        )?;
        store.create(
            &watched_pub_tid,
            "Always Public Watched",
            ws(workspace.path()),
        )?;

        // Remote older peer subscribes while `watched_priv_tid` is still public, AND local
        // restricted `brief_caller_id` also subscribes before the privacy toggle.
        store.mirrored_watch(&json!({
            "subscriber": remote_watcher_tid,
            "scope": "thread",
            "target": watched_priv_tid,
            "subscribe": true
        }))?;
        store.mirrored_watch(&json!({
            "subscriber": remote_watcher_tid,
            "scope": "thread",
            "target": watched_pub_tid,
            "subscribe": true
        }))?;
        store.mirrored_watch(&json!({
            "subscriber": brief_caller_id,
            "scope": "thread",
            "target": watched_priv_tid,
            "subscribe": true
        }))?;

        // Now `watched_priv_tid` becomes private (`INHERIT_FLAG`), replies with sensitive text,
        // and generates a settled watch digest (alongside `watched_pub_tid`).
        store.set_flag(&watched_priv_tid, INHERIT_FLAG, true)?;
        store.event(&json!({
            "threadId": watched_priv_tid,
            "kind": "item",
            "item": {
                "id": "priv-watch-reply-1",
                "threadId": watched_priv_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "WATCH_DIGEST_PRIVATE_REPLY_SECRET"
            }
        }))?;
        store.event(&json!({
            "threadId": watched_pub_tid,
            "kind": "item",
            "item": {
                "id": "pub-watch-reply-1",
                "threadId": watched_pub_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "WATCH_DIGEST_PUBLIC_REPLY_OK"
            }
        }))?;
        store.watch_digest(&watched_priv_tid, crate::delegation::Settled::Replied)?;
        store.watch_digest(&watched_pub_tid, crate::delegation::Settled::Replied)?;

        // Restricted local watcher (`brief_caller_id`) must NOT receive the private watch digest.
        let (local_restricted_inbox, _) = store.take_peers(brief_caller_id, None)?;
        assert!(
            local_restricted_inbox.is_empty(),
            "restricted local watcher must not receive private watch digest: {local_restricted_inbox:?}"
        );
    }

    // Pass 1: connected to older `ac5ca101` peer -> delivers ONLY the public watch digest!
    let delivered_pass1 = crate::peers::deliver_outbox(&race_core, watch_peer_host).await?;
    assert_eq!(delivered_pass1, 1);
    let pass1_json = serde_json::to_string(&*received_events.lock())?;
    assert!(
        pass1_json.contains("WATCH_DIGEST_PUBLIC_REPLY_OK")
            && !pass1_json.contains("WATCH_DIGEST_PRIVATE_REPLY_SECRET")
            && !pass1_json.contains(&watched_priv_tid),
        "older peer received private watch digest on pass 1: {pass1_json}"
    );

    // Pass 2 (persisted retry + rollback fence after clearing the last thread flag):
    // Because `sourceFlags` was persisted when the private digest was generated, clearing
    // `INHERIT_FLAG` on `watched_priv_tid` must BOTH keep `deliver_outbox` from shipping the
    // digest to an incompatible peer AND keep `PRAGMA user_version == 3` so rolling back to
    // `261130-ac5ca101` (`user_version <= 2`) is refused while protected outbox state remains!
    // First clear flags on the other threads in `race_core` so `watched_priv_tid` is the LAST
    // flagged thread in `race_core`.
    {
        let mut store = race_core.state.store.lock();
        for t in store.threads()? {
            for flag in t.flags {
                store.set_flag(&t.id, &flag, false)?;
            }
        }
        store.conn.execute(
            "UPDATE threads SET body = json_remove(body, '$.flags') WHERE json_extract(body, '$.deleted') = 1",
            [],
        )?;
        crate::store::sync_flag_schema_version_conn(&store.conn)?;
        let remaining_flagged: i64 = store.conn.query_row(
            "SELECT count(*) FROM threads WHERE coalesce(json_array_length(json_extract(body,'$.flags')), 0) > 0",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(remaining_flagged, 0, "all thread flags cleared");
        let uv_with_outbox: i64 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(
            uv_with_outbox, 3,
            "rollback fence (user_version=3) must stay armed while sourceFlags peer_outbox rows remain"
        );
    }
    let delivered_pass2 = crate::peers::deliver_outbox(&race_core, watch_peer_host).await?;
    assert_eq!(
        delivered_pass2, 0,
        "persisted private-derived outbox row must stay withheld from incompatible peer"
    );

    // Pass 3 (connection capability upgrade -> downgrade -> upgrade, plus rollback fence lowered
    // back to 2 once the last protected outbox row is delivered and acknowledged):
    watch_session
        .supports_private
        .store(true, std::sync::atomic::Ordering::SeqCst);
    watch_session
        .supports_private
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        crate::peers::deliver_outbox(&race_core, watch_peer_host).await?,
        0,
        "downgraded connection must still withhold private-derived outbox row"
    );
    watch_session
        .supports_private
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let delivered_pass3 = crate::peers::deliver_outbox(&race_core, watch_peer_host).await?;
    assert_eq!(
        delivered_pass3, 1,
        "upgraded capable peer should receive the held watch digest"
    );
    let pass3_events = received_events.lock().clone();
    let pass3_last = serde_json::to_string(pass3_events.last().unwrap())?;
    assert!(
        pass3_last.contains("WATCH_DIGEST_PRIVATE_REPLY_SECRET")
            && pass3_last.contains("sourceFlags"),
        "Request::PeerEvent must carry sourceFlags into transport for connection-level verification: {pass3_last}"
    );
    {
        let uv_after_delivery: i64 =
            race_core
                .state
                .store
                .lock()
                .conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        assert_eq!(
            uv_after_delivery, 2,
            "rollback fence must lower to 2 once no flagged threads or protected peer_outbox rows remain"
        );
    }

    Ok(())
}

struct PrivacyDeltaFixture {
    _root: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    core: Core,
    public_id: String,
    private_owner: String,
    private_child: String,
    public_open_url: &'static str,
    public_merged_url: &'static str,
    private_open_url: &'static str,
    private_merged_url: &'static str,
    private_via_url: &'static str,
    pr_all_token: String,
    pr_open_token: String,
    plans_full_token: String,
    plans_summary_token: String,
    details_token: String,
}

impl PrivacyDeltaFixture {
    async fn setup() -> Result<Self> {
        let (_root, core) = self::core()?;
        let _workspace = tempfile::tempdir()?;
        let ws = |path: &std::path::Path| crate::model::Workspace {
            cwd: path.display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        let public_id = uuid::Uuid::new_v4().to_string();
        let public_open_url = "https://github.com/org/repo/pull/101";
        let public_merged_url = "https://github.com/org/repo/pull/102";
        {
            let mut store = core.state.store.lock();
            store.create(&public_id, "Public Parent", ws(_workspace.path()))?;
            store.save_pr(
                &public_id,
                json!({
                    "id": public_open_url,
                    "url": public_open_url,
                    "number": 101,
                    "title": "Public Open PR",
                    "state": "OPEN",
                }),
            )?;
            store.save_pr(
                &public_id,
                json!({
                    "id": public_merged_url,
                    "url": public_merged_url,
                    "number": 102,
                    "title": "Public Merged PR",
                    "state": "MERGED",
                }),
            )?;
            store.create_plan(
                &public_id,
                json!({
                    "name": "Public Plan",
                    "overview": "Visible overview",
                    "plan": "# Public Plan Body",
                }),
            )?;
        }

        let token_for = |tid: &str, op: &str, input: Value| {
            let core = core.clone();
            let tid = tid.to_owned();
            let op = op.to_owned();
            async move {
                Ok::<String, anyhow::Error>(
                    handle(
                        &core,
                        Actor::User,
                        Request::Workflow {
                            thread_id: tid,
                            operation: op,
                            input: Some(input),
                        },
                    )
                    .await?["token"]
                        .as_str()
                        .expect("reply_delta token")
                        .to_owned(),
                )
            }
        };
        let pr_all_token = token_for("", "pr_index", json!({})).await?;
        let pr_open_token = token_for("", "pr_index", json!({"openOnly": true})).await?;
        let plans_full_token = token_for("", "plans", json!({})).await?;
        let plans_summary_token = token_for("", "plans", json!({"summaries": true})).await?;
        let details_token = token_for(&public_id, "details", json!({})).await?;

        let private_owner = uuid::Uuid::new_v4().to_string();
        let private_child = uuid::Uuid::new_v4().to_string();
        let private_open_url = "https://github.com/org/repo/pull/201";
        let private_merged_url = "https://github.com/org/repo/pull/202";
        let private_via_url = "https://github.com/org/repo/pull/301";
        {
            let mut store = core.state.store.lock();
            store.create(
                &private_owner,
                "SECRET_PRIVATE_OWNER",
                ws(_workspace.path()),
            )?;
            let mut owner_row = store.thread(&private_owner)?;
            owner_row.flags.insert("private".into());
            store.save_thread(&owner_row)?;

            store.create(
                &private_child,
                "SECRET_PRIVATE_CHILD",
                ws(_workspace.path()),
            )?;
            let mut child_row = store.thread(&private_child)?;
            child_row.parent = Some(public_id.clone());
            child_row.flags.insert("private".into());
            store.save_thread(&child_row)?;

            store.save_pr(
                &private_owner,
                json!({
                    "id": private_open_url,
                    "url": private_open_url,
                    "number": 201,
                    "title": "SECRET_PR_OPEN",
                    "state": "OPEN",
                }),
            )?;
            store.save_pr(
                &private_owner,
                json!({
                    "id": private_merged_url,
                    "url": private_merged_url,
                    "number": 202,
                    "title": "SECRET_PR_MERGED",
                    "state": "MERGED",
                }),
            )?;
            store.save_pr(
                &public_id,
                json!({
                    "id": private_via_url,
                    "url": private_via_url,
                    "number": 301,
                    "title": "SECRET_PR_VIA_CHILD",
                    "state": "OPEN",
                    "via": private_child,
                }),
            )?;
            store.create_plan(
                &private_owner,
                json!({
                    "name": "SECRET_PLAN_NAME",
                    "overview": "SECRET_PLAN_OVERVIEW",
                    "plan": "# SECRET_PLAN_BODY",
                }),
            )?;
            store.create_plan(
                &private_child,
                json!({
                    "name": "SECRET_DELEGATED_PLAN",
                    "overview": "SECRET_DELEGATED_OVERVIEW",
                    "plan": "# SECRET_DELEGATED_BODY",
                }),
            )?;
        }

        Ok(Self {
            _root,
            _workspace,
            core,
            public_id,
            private_owner,
            private_child,
            public_open_url,
            public_merged_url,
            private_open_url,
            private_merged_url,
            private_via_url,
            pr_all_token,
            pr_open_token,
            plans_full_token,
            plans_summary_token,
            details_token,
        })
    }

    fn assert_no_leaks(&self, label: &str, reply: &Value) {
        let rendered = reply.to_string();
        for secret in [
            self.private_owner.as_str(),
            self.private_child.as_str(),
            "SECRET_PRIVATE_OWNER",
            "SECRET_PRIVATE_CHILD",
            self.private_open_url,
            self.private_merged_url,
            self.private_via_url,
            "SECRET_PR_OPEN",
            "SECRET_PR_MERGED",
            "SECRET_PR_VIA_CHILD",
            "SECRET_PLAN_NAME",
            "SECRET_PLAN_OVERVIEW",
            "SECRET_PLAN_BODY",
            "SECRET_DELEGATED_PLAN",
            "SECRET_DELEGATED_OVERVIEW",
            "SECRET_DELEGATED_BODY",
        ] {
            assert!(
                !rendered.contains(secret),
                "{label} leaked `{secret}`: {rendered}"
            );
        }
    }
}

fn incompatible_peer_policies() -> [(&'static str, crate::session::CallPolicy); 2] {
    [
        (
            "old peer",
            crate::session::CallPolicy {
                require_simulator_probe: false,
                peer_supports_thread_flags: false,
                peer_supported_flags: std::collections::BTreeSet::new(),
                peer_supports_warp_orders: false,
            },
        ),
        (
            "oss peer",
            crate::session::CallPolicy {
                require_simulator_probe: false,
                peer_supports_thread_flags: true,
                peer_supported_flags: std::collections::BTreeSet::new(),
                peer_supports_warp_orders: false,
            },
        ),
    ]
}

/// Threads that wait for others a linked computer may not see, by each way a
/// row comes to name one: `named` said so, `merging` took over the pull
/// request of a retired subthread, `undone` was retired and brought back,
/// `replaced` waits for a thread an import replaced, and `copied` is another
/// host's row. With `hide`, those others are hidden once the waits exist.
struct Waits {
    _roots: [tempfile::TempDir; 3],
    core: Core,
    awaited: String,
    moved: String,
    waiters: Vec<String>,
}

const HIDDEN_PR: i64 = 7302;

fn waits(hide: bool) -> Result<Waits> {
    let (root, core) = self::core()?;
    let (workspace, elsewhere) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let ids: Vec<String> = (0..8).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let [
        awaited,
        child,
        moved,
        named,
        merging,
        undone,
        replaced,
        copied,
    ] = ids.clone().try_into().unwrap();
    let mut other = Store::open(elsewhere.path())?;
    let token = uuid::Uuid::new_v4().to_string();
    let epochs = || core.state.agent.epochs(&undone);
    {
        let mut store = core.state.store.lock();
        for id in ids.iter().filter(|id| **id != copied) {
            store.create(
                id,
                "Thread",
                crate::model::Workspace {
                    cwd: workspace.path().display().to_string(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            crate::records_tests::exchange(&mut store, id, 1)?;
        }
        store.save_pr(
            &merging,
            json!({
                "id": "https://github.com/org/repo/pull/7302",
                "url": "https://github.com/org/repo/pull/7302",
                "number": HIDDEN_PR,
                "title": "Left open",
                "state": "OPEN",
                "via": child,
            }),
        )?;
        store.patch(json!({"id": child, "placement": "retired"}))?;
        store.refresh_waiting(&merging)?;
        for id in [&named, &undone] {
            store.set_waiting(id, Some(awaited.clone()), None)?;
        }
        store.set_waiting(&replaced, Some(moved.clone()), None)?;
        other.import_thread(&store.manifest(&moved)?, "h1", "Here")?;
        crate::records_tests::exchange(&mut other, &moved, 2)?;
    }
    let (active, retired) = (
        crate::model::Placement::Active,
        crate::model::Placement::Retired,
    );
    crate::placement_undo::place(&core, &undone, active, retired, &token, None, epochs())?;
    if hide {
        let mut store = core.state.store.lock();
        for id in [&awaited, &child] {
            store.set_flag(id, "private", true)?;
        }
        other.set_flag(&moved, crate::team_sharing::LOCAL_ONLY_FLAG, true)?;
    }
    crate::placement_undo::undo(&core, &undone, &token, None, epochs())?;
    {
        let mut store = core.state.store.lock();
        let (outcome, _) = store.import_thread(&other.manifest(&moved)?, "h2", "There")?;
        assert_eq!(outcome, crate::records::Import::Replaced);
        let mut row = store.thread(&named)?;
        row.id = copied.clone();
        row.host = "linked-computer".into();
        store.replica_put_thread(&row)?;
    }
    Ok(Waits {
        _roots: [root, workspace, elsewhere],
        core,
        awaited,
        moved,
        waiters: vec![named, merging, undone, replaced, copied],
    })
}

impl Waits {
    /// Every kind of reply that carries a thread's row or a part of it, and
    /// the live event of each waiter, as a linked computer receives them.
    async fn sent(&self, policy: &crate::session::CallPolicy) -> Result<Vec<(String, Value)>> {
        let workflow = |thread: &str, operation: &str, input: Value| Request::Workflow {
            thread_id: thread.into(),
            operation: operation.into(),
            input: Some(input),
        };
        let named = &self.waiters[0];
        let generation = crate::log::generation(&self.core.state.store.lock().conn)?;
        let mut requests = vec![
            Request::Snapshot,
            Request::SnapshotSince {
                generation,
                after: 0,
                refresh: Vec::new(),
                need_digests: None,
                repos_digest: None,
            },
            Request::Pull {
                call: "sync".into(),
                args: json!({"replica": true, "boot": ""}),
                bulk: true,
            },
            Request::Act {
                action: crate::action::Action::SetTitle {
                    id: named.clone(),
                    title: "Renamed".into(),
                },
            },
            workflow(named, "status_activity", json!({})),
        ];
        for id in &self.waiters[..4] {
            requests.push(workflow(id, "details", json!({"view": "full"})));
        }
        let mut sent = Vec::new();
        for request in requests {
            let name = format!("{request:?}");
            let peer = Actor::Peer("remote-peer".into());
            let reply = crate::session::handle_in_with_policy(
                &self.core,
                peer,
                request,
                None,
                policy.clone(),
            )
            .await
            .with_context(|| name.clone())?;
            sent.push((name, reply));
        }
        let mut filter = crate::link::serve::PeerFlagFilter::new(self.core.state.host.clone());
        for id in &self.waiters {
            let store = self.core.state.store.lock();
            let line = serde_json::to_string(&crate::session::Frame::Event {
                event: "river-pilot-event".into(),
                payload: crate::warps::thread_event(&store, &store.thread(id)?)?,
                from: None,
            })?;
            let line = filter
                .filter(
                    line.into(),
                    policy.peer_supports_thread_flags,
                    &policy.peer_supported_flags,
                )
                .context("a public thread's event is sent")?;
            sent.push((format!("event {id}"), serde_json::from_str(&line)?));
        }
        Ok(sent)
    }
}

#[tokio::test]
async fn a_computer_that_may_not_see_a_thread_here_learns_only_that_others_wait() -> Result<()> {
    let fx = waits(true)?;
    {
        let store = fx.core.state.store.lock();
        for id in &fx.waiters {
            let waiting = store.thread(id)?.waiting_for.unwrap_or_default();
            assert!(
                waiting.thread.is_some() || waiting.prs == [HIDDEN_PR],
                "this computer still knows what {id} waits for"
            );
        }
    }
    for (label, policy) in incompatible_peer_policies() {
        for (name, sent) in fx.sent(&policy).await? {
            let waits = waits_in(&sent);
            assert!(!waits.is_empty(), "{label} {name} carries a wait");
            for wait in waits {
                assert_eq!(wait, &json!({}), "{label} {name}");
            }
        }
    }
    Ok(())
}

/// Lacking a flag hides nothing while no thread here has it.
#[tokio::test]
async fn a_computer_from_which_nothing_is_hidden_is_told_what_each_thread_waits_for() -> Result<()>
{
    let capable = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::from(["private".into()]),
        peer_supports_warp_orders: false,
    };
    let private = waits(true)?;
    let moved = private.moved.clone();
    let local_only = crate::team_sharing::LOCAL_ONLY_FLAG;
    private
        .core
        .state
        .store
        .lock()
        .set_flag(&moved, local_only, false)?;
    let mut cases = vec![(private, "capable peer", capable)];
    for (label, policy) in incompatible_peer_policies() {
        cases.push((waits(false)?, label, policy));
    }
    for (fx, label, policy) in cases {
        let expected = [
            json!({"thread": fx.awaited}),
            json!({"thread": fx.moved}),
            json!({"prs": [HIDDEN_PR]}),
        ];
        for (name, sent) in fx.sent(&policy).await? {
            let waits = waits_in(&sent);
            assert!(!waits.is_empty(), "{label} {name} carries a wait");
            for wait in waits {
                assert!(expected.contains(wait), "{label} {name}: {wait}");
            }
        }
    }
    Ok(())
}

/// Whatever an event is called, and wherever in it a wait is.
#[tokio::test]
async fn no_live_event_tells_a_limited_computer_what_a_thread_waits_for() -> Result<()> {
    let fx = waits(true)?;
    let mut filter = crate::link::serve::PeerFlagFilter::new(fx.core.state.host.clone());
    for event in [
        "river-pilot-event",
        "river-pilot-needs-human",
        "river-pilot-repo-urls",
        "river-pilot-activity",
        "river-pilot-open-document",
        crate::artifact_shares::EVENT,
        "an-event-added-later",
    ] {
        let line = serde_json::to_string(&crate::session::Frame::Event {
            event: event.into(),
            payload: json!({"rows": [
                {"row": {"waitingFor": {"thread": fx.awaited}}},
                {"waitingFor": {"prs": [HIDDEN_PR]}},
            ]}),
            from: None,
        })?;
        for (label, policy) in incompatible_peer_policies() {
            let sent = filter
                .filter(
                    line.clone().into(),
                    policy.peer_supports_thread_flags,
                    &policy.peer_supported_flags,
                )
                .context("the event is sent")?;
            let sent: Value = serde_json::from_str(&sent)?;
            assert_eq!(waits_in(&sent), [&json!({}), &json!({})], "{label} {event}");
        }
    }
    Ok(())
}

/// However a linked computer asks, the refusal comes before any thread is
/// looked up, so it tells nothing of a hidden one.
#[tokio::test]
async fn only_a_thread_says_what_it_waits_for() -> Result<()> {
    let fx = waits(true)?;
    let named = fx.waiters[0].clone();
    let before = fx.core.state.store.lock().thread(&named)?.waiting_for;
    let unknown = uuid::Uuid::new_v4().to_string();
    let mut refusals = std::collections::BTreeSet::new();
    for id in [&named, &fx.awaited, &unknown] {
        for on in [
            Some(&fx.awaited),
            Some(&fx.waiters[1]),
            Some(&unknown),
            None,
        ] {
            let act = Request::Act {
                action: crate::action::Action::SetWaiting {
                    id: id.clone(),
                    thread: on.cloned(),
                    waiting_for: None,
                },
            };
            let command = Request::Command {
                command: crate::receipts::Command {
                    id: uuid::Uuid::new_v4().to_string(),
                    at: chrono::Utc::now().timestamp_millis(),
                },
                run: Box::new(act.clone()),
            };
            let tool = Request::Workflow {
                thread_id: id.clone(),
                operation: "ui".into(),
                input: Some(json!({"action": "set_waiting", "thread": on})),
            };
            for request in [act, command, tool] {
                let peer = Actor::Peer("remote-peer".into());
                let refused = handle(&fx.core, peer, request).await;
                refusals.insert(refused.unwrap_err().to_string());
            }
        }
    }
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(refusals.first().unwrap().contains("only a thread says"));
    let after = fx.core.state.store.lock().thread(&named)?.waiting_for;
    assert_eq!(after, before);
    Ok(())
}

/// The pull request a hidden subthread left stays its parent's, and stays
/// hidden once the subthread is deleted and its history purged.
#[tokio::test]
async fn a_purged_private_threads_pull_request_stays_hidden() -> Result<()> {
    let fx = waits(true)?;
    let merging = fx.waiters[1].clone();
    let hidden: Vec<String> = {
        let store = fx.core.state.store.lock();
        let flagged = store.flagged_threads()?;
        flagged.into_iter().map(|(id, _, _)| id).collect()
    };
    assert_eq!(hidden.len(), 3);
    for id in &hidden {
        let action = crate::action::Action::DeleteThread { id: id.clone() };
        handle(&fx.core, Actor::User, Request::Act { action }).await?;
    }
    for id in &hidden {
        assert!(crate::purge::purge(&fx.core, id, usize::MAX)?);
    }
    let store = fx.core.state.store.lock();
    let row = store.thread(&merging)?;
    assert_eq!(row.waiting_for.clone().unwrap_or_default().prs, [HIDDEN_PR]);
    let line = serde_json::to_string(&crate::session::Frame::Event {
        event: "river-pilot-event".into(),
        payload: crate::warps::thread_event(&store, &row)?,
        from: None,
    })?;
    for (label, policy) in incompatible_peer_policies() {
        let sent = crate::link::serve::PeerFlagFilter::new(fx.core.state.host.clone())
            .filter(
                line.clone().into(),
                policy.peer_supports_thread_flags,
                &policy.peer_supported_flags,
            )
            .context("the event is sent")?;
        assert_eq!(
            waits_in(&serde_json::from_str(&sent)?),
            [&json!({})],
            "{label}"
        );
    }
    Ok(())
}

/// Every `waitingFor` anywhere in `reply`.
fn waits_in(reply: &Value) -> Vec<&Value> {
    match reply {
        Value::Object(map) => map
            .iter()
            .flat_map(|(key, value)| {
                if key == "waitingFor" {
                    vec![value]
                } else {
                    waits_in(value)
                }
            })
            .collect(),
        Value::Array(items) => items.iter().flat_map(waits_in).collect(),
        _ => Vec::new(),
    }
}

#[tokio::test]
async fn peer_pr_index_with_since_does_not_leak_private_rows() -> Result<()> {
    let fx = PrivacyDeltaFixture::setup().await?;
    for (peer_label, policy) in incompatible_peer_policies() {
        for (mode, input, expected_urls) in [
            (
                "pr_index(all, since)",
                json!({"since": fx.pr_all_token}),
                vec![fx.public_open_url, fx.public_merged_url],
            ),
            (
                "pr_index(openOnly, since)",
                json!({"openOnly": true, "since": fx.pr_open_token}),
                vec![fx.public_open_url],
            ),
        ] {
            let reply = crate::session::handle_in_with_policy(
                &fx.core,
                Actor::Peer("remote-peer".into()),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "pr_index".into(),
                    input: Some(input),
                },
                None,
                policy.clone(),
            )
            .await?;
            assert!(reply.get("delta").is_none(), "{peer_label} {mode}: {reply}");
            assert!(
                reply.get("changes").is_none(),
                "{peer_label} {mode}: {reply}"
            );
            assert!(reply.get("token").is_none(), "{peer_label} {mode}: {reply}");
            fx.assert_no_leaks(&format!("{peer_label} {mode}"), &reply);
            let mut urls: Vec<&str> = reply["prs"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|p| p["url"].as_str())
                .collect();
            urls.sort_unstable();
            assert_eq!(urls, expected_urls, "{peer_label} {mode}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn peer_plans_with_since_does_not_leak_private_rows() -> Result<()> {
    let fx = PrivacyDeltaFixture::setup().await?;
    for (peer_label, policy) in incompatible_peer_policies() {
        for (mode, input) in [
            ("plans(full, since)", json!({"since": fx.plans_full_token})),
            (
                "plans(summaries, since)",
                json!({"summaries": true, "since": fx.plans_summary_token}),
            ),
        ] {
            let reply = crate::session::handle_in_with_policy(
                &fx.core,
                Actor::Peer("remote-peer".into()),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "plans".into(),
                    input: Some(input),
                },
                None,
                policy.clone(),
            )
            .await?;
            assert!(reply.get("delta").is_none(), "{peer_label} {mode}: {reply}");
            assert!(
                reply.get("changes").is_none(),
                "{peer_label} {mode}: {reply}"
            );
            assert!(reply.get("token").is_none(), "{peer_label} {mode}: {reply}");
            fx.assert_no_leaks(&format!("{peer_label} {mode}"), &reply);
            let plans = reply["plans"].as_array().unwrap();
            assert_eq!(plans.len(), 1, "{peer_label} {mode}: {plans:?}");
            assert_eq!(plans[0]["title"], json!("Public Plan"));
        }
    }

    // Gap 1: thread list entries (`threads` in `plans`, `unwarped` in `state`) must scrub
    // `parent`, `reportsTo`, and `forkedFrom.threadId` on a public thread linked to a private one.
    let linked_public = uuid::Uuid::new_v4().to_string();
    {
        let mut store = fx.core.state.store.lock();
        store.create(
            &linked_public,
            "Public Thread Linked To Private",
            crate::model::Workspace {
                cwd: fx._workspace.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let mut row = store.thread(&linked_public)?;
        row.parent = Some(fx.private_owner.clone());
        row.reports_to = Some(fx.private_owner.clone());
        row.forked_from = Some(crate::model::ForkSource {
            thread_id: fx.private_owner.clone(),
            event_seq: 1,
        });
        store.save_thread(&row)?;
    }
    for (peer_label, policy) in incompatible_peer_policies() {
        for op in ["plans", "state"] {
            let list_reply = crate::session::handle_in_with_policy(
                &fx.core,
                Actor::Peer("remote-peer".into()),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: op.into(),
                    input: Some(json!({})),
                },
                None,
                policy.clone(),
            )
            .await?;
            fx.assert_no_leaks(&format!("{peer_label} {op} list scrub"), &list_reply);
            let entry = list_reply["threads"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == json!(linked_public))
                .expect("linked public thread stays visible in threads list");
            assert!(entry["parent"].is_null(), "{peer_label} {op}: {entry}");
            assert!(entry["reportsTo"].is_null(), "{peer_label} {op}: {entry}");
            assert!(entry["forkedFrom"].is_null(), "{peer_label} {op}: {entry}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn peer_details_with_since_does_not_leak_private_child_rows() -> Result<()> {
    let fx = PrivacyDeltaFixture::setup().await?;
    for (peer_label, policy) in incompatible_peer_policies() {
        let details = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.public_id.clone(),
                operation: "details".into(),
                input: Some(json!({"since": fx.details_token})),
            },
            None,
            policy.clone(),
        )
        .await?;
        assert!(
            details.get("delta").is_none(),
            "{peer_label} details: {details}"
        );
        assert!(
            details.get("changes").is_none(),
            "{peer_label} details: {details}"
        );
        assert!(
            details.get("token").is_none(),
            "{peer_label} details: {details}"
        );
        fx.assert_no_leaks(&format!("{peer_label} details"), &details);
        let mut details_prs: Vec<&str> = details["prs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["url"].as_str())
            .collect();
        details_prs.sort_unstable();
        assert_eq!(details_prs, vec![fx.public_open_url, fx.public_merged_url]);
        // Because `public_id` has a withheld `via` attachment (`private_via_url`),
        // `referencePrs` degrades to `null` (`PrContext::Unknown`) rather than a shortened
        // array that chat linkers would treat as complete and use to mis-link `#N`.
        assert_eq!(details["referencePrs"], json!(null));
        let unknown_known = crate::pr_report::Known {
            workspace: Some("https://github.com/acme/widgets".into()),
            prs: crate::pr_report::PrContext::Unknown,
            listed: Some(vec![]),
        };
        assert!(
            crate::pr_report::mentions("See #301 and widgets#301.", &unknown_known).is_empty(),
            "Unknown referencePrs must suppress bare #N and short name#N chat links"
        );
    }

    // A public thread with NO withheld attachments keeps its complete `referencePrs` array.
    let clean_public = uuid::Uuid::new_v4().to_string();
    let clean_pr_url = "https://github.com/org/repo/pull/150";
    {
        let mut store = fx.core.state.store.lock();
        store.create(
            &clean_public,
            "Clean Public Thread",
            crate::model::Workspace {
                cwd: fx._workspace.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.save_pr(
            &clean_public,
            json!({
                "id": clean_pr_url,
                "url": clean_pr_url,
                "number": 150,
                "title": "Clean PR",
                "state": "OPEN",
            }),
        )?;
    }
    for (peer_label, policy) in incompatible_peer_policies() {
        let clean_details = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: clean_public.clone(),
                operation: "details".into(),
                input: Some(json!({})),
            },
            None,
            policy.clone(),
        )
        .await?;
        assert_eq!(
            clean_details["referencePrs"],
            json!([clean_pr_url]),
            "{peer_label} thread with no withheld attachments should retain complete referencePrs"
        );
    }

    // Reverse delegation direction: a private ancestor owns a PR with `via = public_child`,
    // so `header_details(public_child)` has an empty `prs` list while `pr_context` would include
    // the private ancestor's PR URL in `referencePrs`. Incompatible peers must receive `null`
    // (`PrContext::Unknown`), never the private URL and never a shortened `[]`.
    let public_child = uuid::Uuid::new_v4().to_string();
    let private_ancestor_via_url = "https://github.com/org/repo/pull/401";
    {
        let mut store = fx.core.state.store.lock();
        store.create(
            &public_child,
            "Public Child of Private Ancestor",
            crate::model::Workspace {
                cwd: fx._workspace.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let mut child_row = store.thread(&public_child)?;
        child_row.parent = Some(fx.private_owner.clone());
        store.save_thread(&child_row)?;
        store.save_pr(
            &fx.private_owner,
            json!({
                "id": private_ancestor_via_url,
                "url": private_ancestor_via_url,
                "number": 401,
                "title": "SECRET_PRIVATE_ANCESTOR_PR",
                "state": "OPEN",
                "via": public_child,
            }),
        )?;
    }
    for (peer_label, policy) in incompatible_peer_policies() {
        let child_details = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: public_child.clone(),
                operation: "details".into(),
                input: Some(json!({})),
            },
            None,
            policy.clone(),
        )
        .await?;
        let rendered = child_details.to_string();
        assert!(
            !rendered.contains(private_ancestor_via_url)
                && !rendered.contains(&fx.private_owner)
                && !rendered.contains("SECRET_PRIVATE_ANCESTOR_PR"),
            "{peer_label} public child details leaked private ancestor PR in referencePrs: {rendered}"
        );
        assert_eq!(child_details["referencePrs"], json!(null));
    }

    // Interleaved `detach_pr` right after the snapshot (before post-filtering): ownership was
    // evaluated inside the same SQLite snapshot, so detaching the private PR row cannot expose
    // the private URL in either `details.referencePrs` or `state.threads[].prs`.
    {
        struct PostHookGuard(String);
        impl Drop for PostHookGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_post_hook(&self.0, None);
            }
        }
        let _guard = PostHookGuard(fx.core.state.host.clone());
        let hook_core = fx.core.clone();
        let owner_tid = fx.private_owner.clone();
        crate::session::set_peer_workflow_post_hook(
            &fx.core.state.host,
            Some(Box::new(move || {
                hook_core
                    .state
                    .store
                    .lock()
                    .detach_pr(&owner_tid, private_ancestor_via_url)
                    .unwrap();
            })),
        );
        let detached_details_err = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: public_child.clone(),
                operation: "details".into(),
                input: Some(json!({})),
            },
            None,
            incompatible_peer_policies()[1].1.clone(),
        )
        .await
        .expect_err("interleaved detach_pr on private owner must advance privacy epoch");
        assert!(
            detached_details_err
                .to_string()
                .contains("privacy changed while reading details; retry"),
            "expected retryable privacy epoch refusal, got: {detached_details_err}"
        );
        // Retrying after detachment succeeds with zero leaked URLs.
        let retry_details = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: public_child.clone(),
                operation: "details".into(),
                input: Some(json!({})),
            },
            None,
            incompatible_peer_policies()[1].1.clone(),
        )
        .await?;
        let rendered = retry_details.to_string();
        assert!(
            !rendered.contains(private_ancestor_via_url),
            "retry details after detach_pr exposed private ancestor PR: {rendered}"
        );

        // Same interleaved `detach_pr` test for `state.threads[].prs` (`via = private_child`).
        let hook_core2 = fx.core.clone();
        let pub_tid = fx.public_id.clone();
        let via_url = fx.private_via_url;
        crate::session::set_peer_workflow_post_hook(
            &fx.core.state.host,
            Some(Box::new(move || {
                hook_core2
                    .state
                    .store
                    .lock()
                    .detach_pr(&pub_tid, via_url)
                    .unwrap();
            })),
        );
        let detached_state_err = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "state".into(),
                input: Some(json!({})),
            },
            None,
            incompatible_peer_policies()[1].1.clone(),
        )
        .await
        .expect_err("interleaved detach_pr on private via row must advance privacy epoch");
        assert!(
            detached_state_err
                .to_string()
                .contains("privacy changed while reading state; retry"),
            "expected retryable privacy epoch refusal, got: {detached_state_err}"
        );
        let retry_state = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "state".into(),
                input: Some(json!({})),
            },
            None,
            incompatible_peer_policies()[1].1.clone(),
        )
        .await?;
        let state_rendered = retry_state.to_string();
        assert!(
            !state_rendered.contains(fx.private_via_url),
            "retry state after detach_pr exposed private via PR: {state_rendered}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn peer_thread_prs_withholds_owned_prs_attached_via_private_child() -> Result<()> {
    let fx = PrivacyDeltaFixture::setup().await?;
    for (peer_label, policy) in incompatible_peer_policies() {
        let thread_prs = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.public_id.clone(),
                operation: "thread_prs".into(),
                input: Some(json!({})),
            },
            None,
            policy.clone(),
        )
        .await?;
        fx.assert_no_leaks(&format!("{peer_label} thread_prs"), &thread_prs);
        let mut owned_urls: Vec<&str> = thread_prs["owned"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["url"].as_str())
            .collect();
        owned_urls.sort_unstable();
        assert_eq!(owned_urls, vec![fx.public_open_url, fx.public_merged_url]);

        let private_thread_prs = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.private_child.clone(),
                operation: "thread_prs".into(),
                input: Some(json!({})),
            },
            None,
            policy.clone(),
        )
        .await;
        assert!(
            private_thread_prs.is_err(),
            "{peer_label} thread_prs directly on private child must be refused"
        );
    }

    let capable_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::from(["private".into()]),
        peer_supports_warp_orders: false,
    };
    let cap_thread_prs = crate::session::handle_in_with_policy(
        &fx.core,
        Actor::Peer("remote-peer".into()),
        Request::Workflow {
            thread_id: fx.public_id.clone(),
            operation: "thread_prs".into(),
            input: Some(json!({})),
        },
        None,
        capable_peer,
    )
    .await?;
    assert!(
        cap_thread_prs["owned"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["url"] == fx.private_via_url),
        "capable peer should still see PR attached via private child"
    );

    // Verify:
    // 1. A newer `pr_preview_cache` entry (which carries no `threadId`/`via`) cannot expose a
    //    private-owned PR mentioned in `public_id`.
    // 2. Real workspace `repo_urls` (`acme/widgets`) + hidden foreign attachment
    //    `secret-org/hardware#1137` via `private_child`: `PrContext::Unknown` suppresses BOTH
    //    bare `#1137` (never redirecting to `acme/widgets#1137`) AND short-name `hardware#1138`
    //    (never resolving to `secret-org/hardware#1138` or revealing `secret-org`), while
    //    explicit `org/repo#502` and `https://github.com/org/repo/pull/501` still list as written.
    // 3. Filtering before pagination keeps `totalMentioned` and `hasMore` exact under `limit = 1`.
    // 4. Concurrent mid-request private toggle on `public_id` refuses the whole `thread_prs` reply.
    let public_mentioned_url = "https://github.com/org/repo/pull/501";
    let public_qualified_url = "https://github.com/org/repo/pull/502";
    let foreign_via_url = "https://github.com/secret-org/hardware/pull/1137";
    let leaked_short_name_url = "https://github.com/secret-org/hardware/pull/1138";
    let wrong_workspace_redirect_url = "https://github.com/acme/widgets/pull/1137";
    {
        let mut store = fx.core.state.store.lock();
        store.write_pr_preview_cache(
            fx.private_open_url,
            "pr",
            &json!({
                "id": fx.private_open_url,
                "url": fx.private_open_url,
                "number": 201,
                "title": "SECRET_CACHED_PREVIEW_TITLE",
                "state": "OPEN",
            }),
            "2099-01-01T00:00:00Z",
        )?;
        let widgets_cwd = fx._workspace.path().display().to_string();
        store.claim_stale_repos(Some(&widgets_cwd))?;
        store
            .record_repo_lookups(&[(widgets_cwd, Ok("https://github.com/acme/widgets".into()))])?;
        store.save_pr(
            &fx.public_id,
            json!({
                "id": foreign_via_url,
                "url": foreign_via_url,
                "number": 1137,
                "title": "SECRET_FOREIGN_HARDWARE_PR",
                "state": "OPEN",
                "via": fx.private_child,
            }),
        )?;
        store.event(&json!({
            "threadId": fx.public_id,
            "kind": "item",
            "item": {
                "id": "mention-public-older",
                "threadId": fx.public_id,
                "kind": "assistant",
                "state": "complete",
                "text": format!("Older public mention: {public_mentioned_url}")
            }
        }))?;
        store.event(&json!({
            "threadId": fx.public_id,
            "kind": "item",
            "item": {
                "id": "mention-foreign-bare-and-short",
                "threadId": fx.public_id,
                "kind": "assistant",
                "state": "complete",
                "text": "See #1137 and hardware#1138, plus org/repo#502."
            }
        }))?;
        store.event(&json!({
            "threadId": fx.public_id,
            "kind": "item",
            "item": {
                "id": "mention-private-newer",
                "threadId": fx.public_id,
                "kind": "assistant",
                "state": "complete",
                "text": format!("Newer mention of private-owned PR: {}", fx.private_open_url)
            }
        }))?;
    }
    for (peer_label, policy) in incompatible_peer_policies() {
        let reply = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.public_id.clone(),
                operation: "thread_prs".into(),
                input: Some(json!({"listed": []})),
            },
            None,
            policy.clone(),
        )
        .await?;
        assert_eq!(
            reply["repoUrl"],
            json!("https://github.com/acme/widgets"),
            "{peer_label} fixture must resolve git workspace repoUrl"
        );
        fx.assert_no_leaks(&format!("{peer_label} mentions thread_prs"), &reply);
        let rendered = reply.to_string();
        assert!(
            !rendered.contains("SECRET_CACHED_PREVIEW_TITLE")
                && !rendered.contains("secret-org")
                && !rendered.contains(foreign_via_url)
                && !rendered.contains(leaked_short_name_url)
                && !rendered.contains("SECRET_FOREIGN_HARDWARE_PR")
                && !rendered.contains(wrong_workspace_redirect_url),
            "{peer_label} leaked hidden repo, cached preview, or redirected bare #1137: {rendered}"
        );
        let mentioned_urls: Vec<&str> = reply["mentioned"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["url"].as_str())
            .collect();
        assert_eq!(
            mentioned_urls,
            vec![public_qualified_url, public_mentioned_url],
            "{peer_label}: explicit owner/repo#N and explicit URLs must still list"
        );
        assert_eq!(reply["totalMentioned"], json!(2), "{peer_label}: {reply}");
        assert_eq!(reply["hasMore"], json!(false), "{peer_label}: {reply}");

        // Paginated (`limit = 1`): withheld newer mention does not consume page 1 or skew totals.
        let page1 = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.public_id.clone(),
                operation: "thread_prs".into(),
                input: Some(json!({"limit": 1, "listed": []})),
            },
            None,
            policy.clone(),
        )
        .await?;
        assert_eq!(page1["mentioned"].as_array().unwrap().len(), 1);
        assert_eq!(page1["mentioned"][0]["url"], json!(public_qualified_url));
        assert_eq!(page1["totalMentioned"], json!(2));
        assert_eq!(page1["hasMore"], json!(true));
    }

    // Post-snapshot privacy toggles (after `execute_for_peer`'s snapshot has already captured
    // `snapshot_withheld`, before `session.rs`'s post-read subset guard):
    // 1. A non-target thread turning private after the snapshot must be caught by the subset
    //    guard (`!withheld.is_subset(snap)`), even though the target thread itself stayed public.
    // 2. The target thread turning private after the snapshot must likewise fail closed.
    {
        struct HookGuard(String);
        impl Drop for HookGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_post_hook(&self.0, None);
            }
        }
        let _guard = HookGuard(fx.core.state.host.clone());
        let other_public = uuid::Uuid::new_v4().to_string();
        fx.core.state.store.lock().create(
            &other_public,
            "Other Public Thread",
            crate::model::Workspace {
                cwd: fx._workspace.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let hook_core_other = fx.core.clone();
        let hook_other = other_public.clone();
        crate::session::set_peer_workflow_post_hook(
            &fx.core.state.host,
            Some(Box::new(move || {
                let mut store = hook_core_other.state.store.lock();
                store.set_flag(&hook_other, "private", true).unwrap();
            })),
        );
        let raced_other = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.public_id.clone(),
                operation: "thread_prs".into(),
                input: Some(json!({})),
            },
            None,
            incompatible_peer_policies()[1].1.clone(),
        )
        .await;
        assert!(
            raced_other.is_err(),
            "thread_prs subset guard must fail closed when another thread turns private after snapshot, got {raced_other:?}"
        );

        let hook_core = fx.core.clone();
        let hook_tid = fx.public_id.clone();
        crate::session::set_peer_workflow_post_hook(
            &fx.core.state.host,
            Some(Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, "private", true).unwrap();
            })),
        );
        let raced = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.public_id.clone(),
                operation: "thread_prs".into(),
                input: Some(json!({})),
            },
            None,
            incompatible_peer_policies()[1].1.clone(),
        )
        .await;
        assert!(
            raced.is_err(),
            "thread_prs must fail closed when target thread turns private after snapshot, got {raced:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn local_user_requests_still_receive_reply_deltas_for_pr_index_plans_and_details()
-> Result<()> {
    let fx = PrivacyDeltaFixture::setup().await?;
    for (label, thread_id, operation, since_token) in [
        ("local pr_index", "", "pr_index", fx.pr_all_token.as_str()),
        ("local plans", "", "plans", fx.plans_full_token.as_str()),
        (
            "local details",
            fx.public_id.as_str(),
            "details",
            fx.details_token.as_str(),
        ),
    ] {
        let local_delta = handle(
            &fx.core,
            Actor::User,
            Request::Workflow {
                thread_id: thread_id.into(),
                operation: operation.into(),
                input: Some(json!({"since": since_token})),
            },
        )
        .await?;
        assert_eq!(
            local_delta["delta"],
            json!(true),
            "{label} must still receive reply_delta: {local_delta}"
        );
        assert!(
            local_delta["changes"].is_object(),
            "{label} must carry changes object: {local_delta}"
        );
        assert!(
            local_delta["token"].is_string(),
            "{label} must carry updated token: {local_delta}"
        );
    }
    Ok(())
}

/// Exhaustive enumeration over every built-in operation in `crate::workflow::REPLAY`:
/// exercises every peer-reachable read/query op against a fixture with a private owner,
/// private child, public child of private ancestor, private `via` journal entry, public
/// `pr_approval` need hydrated from a private-owned PR, and hidden `secret-org` repos,
/// asserting zero private IDs, titles, PR URLs, or hidden repo names ever reach an
/// incompatible peer — and verifying every thread-scoped op refuses the private owner.
#[tokio::test]
async fn every_peer_callable_workflow_op_withholds_private_data() -> Result<()> {
    let fx = PrivacyDeltaFixture::setup().await?;
    let public_child = uuid::Uuid::new_v4().to_string();
    let private_ancestor_via_url = "https://github.com/secret-org/ancestor-repo/pull/401";
    let foreign_via_url = "https://github.com/secret-org/hardware/pull/1137";
    let leaked_short_name_url = "https://github.com/secret-org/hardware/pull/1138";
    let private_plan_id: String;
    {
        let mut store = fx.core.state.store.lock();
        let ws = || crate::model::Workspace {
            cwd: fx._workspace.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        };
        let widgets_cwd = fx._workspace.path().display().to_string();
        store.claim_stale_repos(Some(&widgets_cwd))?;
        store
            .record_repo_lookups(&[(widgets_cwd, Ok("https://github.com/acme/widgets".into()))])?;

        // Public child of private ancestor (with parent/reportsTo/forkedFrom -> private_owner)
        // plus ancestor PR with `via = public_child` in `secret-org/ancestor-repo`.
        store.create(&public_child, "Public Child of Private Ancestor", ws())?;
        let mut child_row = store.thread(&public_child)?;
        child_row.parent = Some(fx.private_owner.clone());
        child_row.reports_to = Some(fx.private_owner.clone());
        child_row.forked_from = Some(crate::model::ForkSource {
            thread_id: fx.private_owner.clone(),
            event_seq: 1,
        });
        store.save_thread(&child_row)?;
        store.save_pr(
            &fx.private_owner,
            json!({
                "id": private_ancestor_via_url,
                "url": private_ancestor_via_url,
                "number": 401,
                "title": "SECRET_PRIVATE_ANCESTOR_PR",
                "state": "OPEN",
                "via": public_child,
            }),
        )?;

        // Hidden foreign repo PR attached to `public_id` via `private_child` (writes journal row
        // `"Attached ... via SECRET_PRIVATE_CHILD"` with `data.via = private_child`), plus prose
        // referencing `hardware#1138`.
        store.save_pr(
            &fx.public_id,
            json!({
                "id": foreign_via_url,
                "url": foreign_via_url,
                "number": 1137,
                "title": "SECRET_FOREIGN_HARDWARE_PR",
                "state": "OPEN",
                "via": fx.private_child,
            }),
        )?;
        store.event(&json!({
            "threadId": fx.public_id,
            "kind": "item",
            "item": {
                "id": "enum-mention-foreign",
                "threadId": fx.public_id,
                "kind": "assistant",
                "state": "complete",
                "text": "See #1137 and hardware#1138."
            }
        }))?;

        // Single messages containing both a public PR URL and withheld PR references in inline
        // code, fenced code, link text, headings, spaced `owner/repo #N`, and scheme-less URLs
        // to verify retained snippets never leak withheld PRs. Also verify withheld `/pull/10`
        // never prefix-collides with clean `/pull/101`, and a `peer` item with `from: private_owner`
        // is excluded before accumulating snippets/counts.
        store.save_pr(
            &fx.private_owner,
            json!({
                "id": "https://github.com/org/repo/pull/10",
                "url": "https://github.com/org/repo/pull/10",
                "number": 10,
                "title": "SECRET_PREFIX_PR_10",
                "state": "OPEN",
                "draft": false,
                "mergeable": "MERGEABLE",
                "mergeState": "CLEAN",
                "reviewDecision": "",
                "checks": [],
                "unresolvedThreads": 0,
            }),
        )?;
        for (item_id, text) in [
            (
                "enum-mention-mixed",
                format!(
                    "Compare https://github.com/org/repo/pull/101 with {}.",
                    fx.private_open_url
                ),
            ),
            (
                "enum-mention-spaced",
                "Compare org/repo#101 with secret-org/hardware #1137.".to_owned(),
            ),
            (
                "enum-mention-inline-code",
                "Compare org/repo#101 with `secret-org/hardware#1137`.".to_owned(),
            ),
            (
                "enum-mention-fenced-code",
                "Compare org/repo#101:\n```\nsecret-org/hardware#1137\n```".to_owned(),
            ),
            (
                "enum-mention-link-label",
                "Compare org/repo#101 and [secret-org/hardware#1137](https://example.com)."
                    .to_owned(),
            ),
            (
                "enum-mention-heading",
                "# secret-org/hardware#1137\nSee org/repo#101.".to_owned(),
            ),
            (
                "enum-mention-schemeless",
                "Compare https://github.com/org/repo/pull/101 with github.com/org/repo/pull/201."
                    .to_owned(),
            ),
            (
                "enum-mention-clean-101",
                "Clean reference to https://github.com/org/repo/pull/101 only.".to_owned(),
            ),
        ] {
            store.event(&json!({
                "threadId": fx.public_id,
                "kind": "item",
                "item": {
                    "id": item_id,
                    "threadId": fx.public_id,
                    "kind": "assistant",
                    "state": "complete",
                    "text": text
                }
            }))?;
        }
        store.event(&json!({
            "threadId": fx.public_id,
            "kind": "item",
            "item": {
                "id": "enum-mention-private-peer-sender",
                "threadId": fx.public_id,
                "kind": "peer",
                "from": fx.private_owner,
                "state": "complete",
                "text": "SECRET_FROM_PRIVATE_PEER_SENDER mentions https://github.com/org/repo/pull/101"
            }
        }))?;
        store.event(&json!({
            "threadId": fx.public_id,
            "kind": "item",
            "item": {
                "id": "enum-mention-clean-tail",
                "threadId": fx.public_id,
                "kind": "assistant",
                "state": "complete",
                "text": "All public checks passed."
            }
        }))?;

        // Non-canonical stored PR URL (`/pull/202/files`) owned by `private_owner`, with a fresh
        // preview cache entry under canonical `/pull/202`.
        let noncanon_stored_url = "https://github.com/org/repo/pull/202/files";
        let canon_query_url = "https://github.com/org/repo/pull/202";
        store.save_pr(
            &fx.private_owner,
            json!({
                "id": noncanon_stored_url,
                "url": noncanon_stored_url,
                "number": 202,
                "title": "SECRET_NONCANON_STORED_PR",
                "state": "OPEN",
                "draft": false,
                "mergeable": "MERGEABLE",
                "mergeState": "CLEAN",
                "reviewDecision": "",
                "checks": [],
                "unresolvedThreads": 0,
            }),
        )?;
        store.write_pr_preview_cache(
            canon_query_url,
            "pr",
            &json!({
                "id": canon_query_url,
                "url": canon_query_url,
                "number": 202,
                "title": "SECRET_NONCANON_CACHED_PREVIEW",
                "state": "OPEN",
            }),
            "2099-01-01T00:00:00Z",
        )?;

        // Malformed non-text `url` in a resolved journal row must be skipped without breaking
        // peer `status_activity` reads.
        store.conn.execute(
            "INSERT INTO journal(thread_id, kind, text, data) VALUES(?1, 'resolved', 'Malformed url row', ?2)",
            rusqlite::params![&fx.public_id, json!({"url": 12345, "title": "Non-text URL"}).to_string()],
        )?;

        // Public `pr_approval` needs on `public_id` referencing `private_open_url`:
        // one stays open (hydrated by `listed_needs`), and a second is resolved (writing both a
        // `resolvedNeeds` row and a `kind='resolved'` journal entry carrying `private_open_url`).
        let open_pr_need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "pr_approval",
            "title": "Approve PR 201",
            "url": fx.private_open_url,
        }))?;
        let resolved_pr_need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "pr_approval",
            "title": "Resolved PR 201 Card",
            "url": fx.private_open_url,
        }))?;
        store.declare_needs(&fx.public_id, None, &[open_pr_need, resolved_pr_need])?;
        store.resolve_need(
            &fx.public_id,
            crate::needs_human::ResolveNeed {
                need: "Resolved PR 201 Card".into(),
            },
        )?;

        // `on_behalf` (`data.actor`) and `acknowledged` (`data.parent`) journal entries on
        // `public_id` whose `text` embeds the private thread's title.
        store.conn.execute(
            "INSERT INTO journal(thread_id, kind, text, data) VALUES(?1, 'on_behalf', ?2, ?3)",
            rusqlite::params![
                &fx.public_id,
                "stop by SECRET_PRIVATE_OWNER (captain)",
                json!({"actor": fx.private_owner, "action": "stop"}).to_string(),
            ],
        )?;
        store.conn.execute(
            "INSERT INTO journal(thread_id, kind, text, data) VALUES(?1, 'acknowledged', ?2, ?3)",
            rusqlite::params![
                &fx.public_id,
                "Acknowledged by SECRET_PRIVATE_OWNER",
                json!({"parent": fx.private_owner}).to_string(),
            ],
        )?;

        // Real git repository with a linked git worktree owned ONLY by `private_owner`, plus a
        // separate `secret-private-project` workspace owned only by `private_owner`.
        let git_repo = fx._workspace.path().join("public-git-repo");
        let private_wt = fx._workspace.path().join("private-wt");
        let private_only_proj = fx._workspace.path().join("secret-private-project");
        std::fs::create_dir_all(&git_repo)?;
        std::fs::create_dir_all(&private_only_proj)?;
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["commit", "--allow-empty", "-q", "-m", "init"],
            vec![
                "worktree",
                "add",
                "-q",
                "-b",
                "private-branch",
                private_wt.to_str().unwrap(),
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(&args)
                .current_dir(&git_repo)
                .status()?;
            assert!(status.success(), "git {args:?} failed");
        }
        // Bind `private_owner` to `private_only_proj` first (leaving a workspace row) and then
        // to `private_wt` (so `worktrees` sees `private_owner` as owner of `private_wt`).
        for path in [&private_only_proj, &private_wt] {
            store.bind(
                &fx.private_owner,
                crate::model::Workspace {
                    cwd: path.display().to_string(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
        }

        // Newer `pr_preview_cache` entry for `private_open_url`.
        store.write_pr_preview_cache(
            fx.private_open_url,
            "pr",
            &json!({
                "id": fx.private_open_url,
                "url": fx.private_open_url,
                "number": 201,
                "title": "SECRET_CACHED_PREVIEW_TITLE",
                "state": "OPEN",
            }),
            "2099-01-01T00:00:00Z",
        )?;

        // Warp containing both `public_id` and `private_owner`.
        let warp = store.create_warp("Shared Warp")?;
        store.assign_warp(&fx.public_id, Some(&warp.id))?;
        store.assign_warp(&fx.private_owner, Some(&warp.id))?;

        private_plan_id = store
            .plans()?
            .get("plans")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .find(|p| p["threadId"] == json!(fx.private_owner))
            .and_then(|p| p["id"].as_str())
            .expect("private plan id")
            .to_owned();
    }

    let git_repo = fx._workspace.path().join("public-git-repo");
    let extra_forbidden = [
        private_ancestor_via_url,
        foreign_via_url,
        leaked_short_name_url,
        "secret-org",
        "secret-private-project",
        "SECRET_PRIVATE_ANCESTOR_PR",
        "SECRET_FOREIGN_HARDWARE_PR",
        "SECRET_CACHED_PREVIEW_TITLE",
        "SECRET_NONCANON_STORED_PR",
        "SECRET_NONCANON_CACHED_PREVIEW",
        "SECRET_FROM_PRIVATE_PEER_SENDER",
        "Resolved PR 201 Card",
        private_plan_id.as_str(),
    ];
    let check_clean = |label: &str, reply: &Value| {
        fx.assert_no_leaks(label, reply);
        let rendered = reply.to_string();
        for secret in extra_forbidden {
            assert!(
                !rendered.contains(secret),
                "{label} leaked `{secret}`: {rendered}"
            );
        }
    };
    let check_err_clean = |label: &str, err: &anyhow::Error| {
        let rendered = json!(format!("{err:#}"));
        check_clean(label, &rendered);
    };

    let policy = incompatible_peer_policies()[1].1.clone();
    let call_peer = |tid: &str, op: &str, input: Value| {
        let core = fx.core.clone();
        let policy = policy.clone();
        let tid = tid.to_owned();
        let op = op.to_owned();
        async move {
            crate::session::handle_in_with_policy(
                &core,
                Actor::Peer("remote-peer".into()),
                Request::Workflow {
                    thread_id: tid,
                    operation: op,
                    input: Some(input),
                },
                None,
                policy,
            )
            .await
        }
    };

    // Every single built-in op in `crate::workflow::REPLAY` must be classified and checked.
    let mut covered: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (op, _) in crate::workflow::REPLAY {
        covered.insert(*op);
        match *op {
            "details" => {
                // Header, full, agent records, and agent state views on public parent + public child.
                for (tid, label, input) in [
                    (
                        fx.public_id.as_str(),
                        "details(header, public_id)",
                        json!({"since": fx.details_token}),
                    ),
                    (
                        fx.public_id.as_str(),
                        "details(full, public_id)",
                        json!({"view": "full"}),
                    ),
                    (
                        fx.public_id.as_str(),
                        "details(records, public_id)",
                        json!({"id": fx.public_id, "view": "records", "agentRead": true}),
                    ),
                    (
                        public_child.as_str(),
                        "details(header, public_child)",
                        json!({}),
                    ),
                    (
                        public_child.as_str(),
                        "details(full, public_child)",
                        json!({"view": "full"}),
                    ),
                    (
                        public_child.as_str(),
                        "details(records, public_child)",
                        json!({"id": public_child, "view": "records", "agentRead": true}),
                    ),
                    (
                        public_child.as_str(),
                        "details(state, public_child)",
                        json!({"id": public_child, "view": "state", "agentRead": true}),
                    ),
                ] {
                    let reply = call_peer(tid, "details", input).await?;
                    check_clean(label, &reply);
                    if label.contains("state") {
                        assert!(
                            reply["parent"].is_null(),
                            "{label} root parent not scrubbed: {reply}"
                        );
                    } else {
                        assert_eq!(reply["referencePrs"], json!(null), "{label}: {reply}");
                    }
                }
                assert!(
                    call_peer(&fx.private_owner, "details", json!({}))
                        .await
                        .is_err()
                );
            }
            "refresh_prs" => {
                // Public child of private ancestor: `refresh_prs` must NOT expose private ancestor PR
                // in `referencePrs` (must degrade to `null`).
                let reply =
                    call_peer(&public_child, "refresh_prs", json!({"automatic": true})).await?;
                check_clean("refresh_prs(public_child)", &reply);
                assert_eq!(
                    reply["referencePrs"],
                    json!(null),
                    "refresh_prs on public child of private ancestor must return referencePrs: null: {reply}"
                );
                assert!(
                    call_peer(&fx.private_owner, "refresh_prs", json!({"automatic": true}))
                        .await
                        .is_err()
                );
            }
            "thread_prs" => {
                for tid in [fx.public_id.as_str(), public_child.as_str()] {
                    let reply = call_peer(tid, "thread_prs", json!({"listed": []})).await?;
                    check_clean(&format!("thread_prs({tid})"), &reply);
                }
                assert!(
                    call_peer(&fx.private_owner, "thread_prs", json!({}))
                        .await
                        .is_err()
                );
            }
            "plans" => {
                for input in [
                    json!({"since": fx.plans_full_token}),
                    json!({"summaries": true, "since": fx.plans_summary_token}),
                ] {
                    let reply = call_peer("", "plans", input).await?;
                    check_clean("plans", &reply);
                }
            }
            "pr_index" => {
                for input in [
                    json!({"since": fx.pr_all_token}),
                    json!({"openOnly": true, "since": fx.pr_open_token}),
                ] {
                    let reply = call_peer("", "pr_index", input).await?;
                    check_clean("pr_index", &reply);
                }
            }
            "state" => {
                let reply = call_peer("", "state", json!({})).await?;
                check_clean("state", &reply);
            }
            "status_activity" => {
                let reply = call_peer("", "status_activity", json!({"local": true})).await?;
                check_clean("status_activity", &reply);
            }
            "activity" => {
                let reply = call_peer(
                    "",
                    "activity",
                    json!({"from": "2020-01-01T00:00:00Z", "to": "2099-01-01T00:00:00Z"}),
                )
                .await?;
                check_clean("activity", &reply);
            }
            "resolved_decisions" => {
                let reply = call_peer(&fx.public_id, "resolved_decisions", json!({})).await?;
                check_clean("resolved_decisions(public_id)", &reply);
                assert!(
                    call_peer(&fx.private_owner, "resolved_decisions", json!({}))
                        .await
                        .is_err()
                );
            }
            "thread_answers" => {
                let reply = call_peer(&fx.public_id, "thread_answers", json!({})).await?;
                check_clean("thread_answers(public_id)", &reply);
                assert!(
                    call_peer(&fx.private_owner, "thread_answers", json!({}))
                        .await
                        .is_err()
                );
            }
            "warp" => {
                let reply = call_peer(&fx.public_id, "warp", json!({"op": "list"})).await?;
                check_clean("warp(list)", &reply);
                assert!(
                    call_peer(&fx.private_owner, "warp", json!({"op": "list"}))
                        .await
                        .is_err()
                );
            }
            "watch" => {
                let reply = call_peer(&fx.public_id, "watch", json!({"op": "list"})).await?;
                check_clean("watch(list)", &reply);
                assert!(
                    call_peer(&fx.private_owner, "watch", json!({"op": "list"}))
                        .await
                        .is_err()
                );
            }
            "pr_preview" => {
                // Requesting preview of a PR owned by `private_owner` (including alternate URL
                // variants and canonical queries against non-canonical stored rows) must be
                // refused even when `pr_preview_cache` has a fresh entry, and the error itself
                // must never echo the withheld URL or any private metadata.
                for url in [
                    fx.private_open_url.to_owned(),
                    format!("{}/", fx.private_open_url),
                    format!("{}/files", fx.private_open_url),
                    "https://github.com/org/repo/pull/202".to_owned(),
                ] {
                    let err =
                        call_peer("", "pr_preview", json!({"url": url, "classifyNotPr": true}))
                            .await
                            .expect_err("pr_preview must refuse withheld PR URL variant");
                    check_err_clean("pr_preview(err)", &err);
                }
            }
            "plan" => {
                let err = call_peer("", "plan", json!({"id": private_plan_id}))
                    .await
                    .expect_err("plan must refuse private plan id");
                check_err_clean("plan(err)", &err);
            }
            "read_brief" => {
                let err = call_peer("", "read_brief", json!({}))
                    .await
                    .expect_err("read_brief must be refused for peers");
                check_err_clean("read_brief(err)", &err);
            }
            "analytics" => {
                let reply = call_peer(
                    "",
                    "analytics",
                    json!({
                        "from": "2026-12-09T00:00:00Z",
                        "to": "2026-12-11T00:00:00Z",
                        "bucket": 86400,
                        "hosts": false
                    }),
                )
                .await?;
                check_clean("analytics", &reply);
            }
            "projects" => {
                let reply = call_peer("", op, json!({})).await?;
                check_clean(op, &reply);
                let roots: Vec<&str> = reply
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|p| p["root"].as_str())
                    .collect();
                assert!(
                    roots.iter().all(|r| !r.contains("secret-private-project")),
                    "projects leaked private-only workspace root: {reply}"
                );
            }
            "worktrees" => {
                let reply =
                    call_peer("", op, json!({"project": git_repo.display().to_string()})).await?;
                check_clean(op, &reply);
                let wt = reply
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|w| {
                        w["path"]
                            .as_str()
                            .is_some_and(|p| p.ends_with("private-wt"))
                    })
                    .expect("private worktree entry should still be listed");
                assert!(
                    wt["owner"].is_null(),
                    "worktree owned only by private thread must have owner: null: {wt}"
                );
                assert!(
                    call_peer(&fx.private_owner, op, json!({})).await.is_err(),
                    "worktrees targeting private thread must be refused"
                );
            }
            "worktree_defaults" => {
                let reply =
                    call_peer("", op, json!({"project": git_repo.display().to_string()})).await?;
                check_clean(op, &reply);
            }
            "project_root" => {
                let reply =
                    call_peer("", op, json!({"path": git_repo.display().to_string()})).await?;
                check_clean(op, &reply);
            }
            "github_commits" => {
                let reply =
                    call_peer("", op, json!({"repository": "acme/widgets", "shas": []})).await?;
                check_clean(op, &reply);
            }
            "github_repositories" => {
                // Invalid owner rejects cleanly without hitting GitHub; verify allowlist check runs.
                assert!(
                    call_peer("", op, json!({"owner": "invalid/owner"}))
                        .await
                        .is_err()
                );
            }
            "import_candidates" => {
                // Pure local filesystem/Cursor-DB scan carrying no River Pilot thread records.
                if let Ok(reply) = call_peer(
                    "",
                    op,
                    json!({"cwd": fx._workspace.path().display().to_string()}),
                )
                .await
                {
                    check_clean(op, &reply);
                }
            }
            "pr_status" | "watch_pr" | "pr_check_log" | "merge_pr" => {
                // Targeting a private thread directly, passing a withheld PR URL (or variant),
                // or resolving an implicit attachment on a public thread attached `via` a private
                // child must all be refused before contacting the forge — and the error text
                // itself must contain NO withheld URL, repo name, or thread ID.
                let priv_err = call_peer(&fx.private_owner, op, json!({}))
                    .await
                    .expect_err("peer workflow targeting private thread must be refused");
                check_err_clean(&format!("{op}(private_owner err)"), &priv_err);
                let implicit_err = call_peer(&fx.public_id, op, json!({}))
                    .await
                    .expect_err("implicit withheld PR attachment on public thread must be refused");
                check_err_clean(&format!("{op}(implicit err)"), &implicit_err);
                assert!(
                    implicit_err
                        .to_string()
                        .contains("does not support all flags on this pull request")
                        || implicit_err
                            .to_string()
                            .contains("Not available on this host"),
                    "{op} implicit withheld PR should fail on privacy guard, got: {implicit_err}"
                );
                for url in [
                    fx.private_open_url.to_owned(),
                    format!("{}/files", fx.private_open_url),
                    "https://github.com/org/repo/pull/202".to_owned(),
                ] {
                    let explicit_err = call_peer(&fx.public_id, op, json!({"url": url}))
                        .await
                        .expect_err("explicit withheld PR URL must be refused");
                    check_err_clean(&format!("{op}(explicit err)"), &explicit_err);
                }
            }
            // Local-user-only sharing ops, thread-scoped mutations, external-forge ops, and
            // agent-only tools: every peer call must be refused immediately before SQLite lookup.
            "share_providers"
            | "share_list"
            | "share_preview"
            | "share_create"
            | "share_update"
            | "share_set_live_sync"
            | "share_revoke"
            | "share_refresh"
            | "share_forget_removed_provider"
            | "share_byo"
            | "share_artifact"
            | "sleep_thread"
            | "thread_instructions"
            | "set_thread_instructions"
            | "scratchpad"
            | "wake_thread"
            | "persist"
            | "delegate"
            | "board"
            | "resolve_need"
            | "ask_question"
            | "answer_question"
            | "dismiss_question"
            | "commit"
            | "thread_diff"
            | "ui"
            | "create_plan"
            | "create_brief"
            | "update_brief"
            | "set_brief_state"
            | "set_brief_states"
            | "set_answer_acks"
            | "export_artifact"
            | "update_plan"
            | "update_note"
            | "trash_plan"
            | "restore_plan"
            | "build_plan"
            | "milestone"
            | "revisions"
            | "export"
            | "switch_workspace"
            | "workspace"
            | "bind"
            | "create"
            | "attach_pr"
            | "detach_pr"
            | "discover_prs"
            | "create_worktree"
            | "recreate_worktree"
            | "dismiss_setup"
            | "retry_setup"
            | "restore"
            | "import"
            | "chatgpt"
            | "daily"
            | "recall"
            | "memory_tree"
            | "memory_read"
            | "file_memory"
            | "propose_memory"
            | "revise_memory"
            | "accept_memory"
            | "memory_usage"
            | "memory_transcript"
            | "dream_findings"
            | "dream_report"
            | "remember"
            | "forget"
            | "web_search"
            | "simulator"
            | "style_warp"
            | "style_thread"
            | crate::tools::READ_PROVIDERS
            | crate::tools::TEAM_SHARE => {
                let err = call_peer(&fx.private_owner, op, json!({}))
                    .await
                    .expect_err("peer workflow targeting private thread must be refused");
                check_err_clean(&format!("{op}(private_owner err)"), &err);
            }
            other => {
                panic!(
                    "Unclassified workflow op `{other}` in workflow::REPLAY — add peer privacy coverage!"
                );
            }
        }
    }
    assert_eq!(covered.len(), crate::workflow::REPLAY.len());

    // Verify the catch-all serialized UUID backstop refuses any peer reply that carries a
    // withheld thread ID in an unrecognized field.
    {
        struct MutatorGuard(String);
        impl Drop for MutatorGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_reply_mutator(&self.0, None);
            }
        }
        let _guard = MutatorGuard(fx.core.state.host.clone());
        let leaked_id = fx.private_owner.clone();
        crate::session::set_peer_workflow_reply_mutator(
            &fx.core.state.host,
            Some(Box::new(move |reply: &mut Value| {
                reply["unexpectedCustomField"] = json!(format!("leak:{leaked_id}"));
            })),
        );
        let refused = call_peer(&fx.public_id, "details", json!({})).await;
        assert!(
            refused.is_err(),
            "catch-all serialized UUID backstop must refuse injected withheld thread ID, got {refused:?}"
        );
    }

    // Verify allowlisted ops (`worktree_defaults`) still enforce the post-read `is_subset` guard
    // if a thread turns private while the op runs.
    {
        struct PostGuard(String);
        impl Drop for PostGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_post_hook(&self.0, None);
            }
        }
        let _guard = PostGuard(fx.core.state.host.clone());
        let flip_tid = uuid::Uuid::new_v4().to_string();
        fx.core.state.store.lock().create(
            &flip_tid,
            "Allowlist Flip Thread",
            crate::model::Workspace {
                cwd: fx._workspace.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let hook_core = fx.core.clone();
        let hook_tid = flip_tid.clone();
        crate::session::set_peer_workflow_post_hook(
            &fx.core.state.host,
            Some(Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, "private", true).unwrap();
            })),
        );
        let refused = call_peer(
            "",
            "worktree_defaults",
            json!({"project": git_repo.display().to_string()}),
        )
        .await;
        assert!(
            refused.is_err(),
            "allowlisted op must enforce post-read is_subset privacy guard, got {refused:?}"
        );
    }

    // Scalar `null` reply (missing `plan`) must stay `null` when `withheld` is non-empty, not
    // mutate into an object through field indexing.
    {
        let missing = call_peer("", "plan", json!({"id": "nonexistent-plan-id"})).await?;
        assert!(
            missing.is_null(),
            "missing plan reply must remain null for peers with withheld threads, got {missing}"
        );
    }

    // Verify clean mentions of `/pull/101` survive even while `/pull/10` is withheld (no prefix
    // collision), whereas inline code, fenced code, link text, heading, spaced `o/r #N`,
    // scheme-less URLs, and withheld-sender `PeerEvent` items are all stripped.
    {
        let prs_reply = call_peer(&fx.public_id, "thread_prs", json!({})).await?;
        check_clean("thread_prs(snippet sanitization)", &prs_reply);
        let pr101 = prs_reply["owned"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["number"] == 101)
            .expect("public PR #101 should be retained");
        let snippets: Vec<&str> = pr101["mentions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["snippet"].as_str())
            .collect();
        assert!(
            snippets
                .iter()
                .any(|s| s.contains("Clean reference to https://github.com/org/repo/pull/101")),
            "withheld /pull/10 must not prefix-collide with clean /pull/101 snippet: {snippets:?}"
        );
        assert!(
            snippets.iter().all(|s| {
                !s.contains("secret-org")
                    && !s.contains("pull/201")
                    && !s.contains("#1137")
                    && !s.contains("SECRET_FROM_PRIVATE_PEER_SENDER")
            }),
            "sanitized snippets leaked withheld PR reference or sender text: {snippets:?}"
        );
    }

    // Verify central peer workflow error sanitizer replaces ANY error message containing a
    // withheld thread ID, title, PR URL, inline code, fenced code, link label, heading, spaced
    // reference, or scheme-less URL with a generic refusal — even if the private thread is
    // hard-deleted mid-request before the error returns.
    {
        struct ErrGuard(String);
        impl Drop for ErrGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_error_injector(&self.0, None);
            }
        }
        let _guard = ErrGuard(fx.core.state.host.clone());
        for leaked_err in [
            format!("failed reading thread {}", fx.private_owner),
            "cannot open SECRET_PRIVATE_OWNER".to_owned(),
            format!("gh failed on {}", fx.private_open_url),
            "rate limit for secret-org/hardware #1137".to_owned(),
            "failed parsing `secret-org/hardware#1137`".to_owned(),
            "see [secret-org/hardware#1137](https://example.com)".to_owned(),
            "# secret-org/hardware#1137".to_owned(),
            "unexpected status at github.com/org/repo/pull/201".to_owned(),
            "gh api error: https://api.github.com/repos/org/repo/pulls/201 returned 404".to_owned(),
        ] {
            let msg = leaked_err.clone();
            crate::session::set_peer_workflow_error_injector(
                &fx.core.state.host,
                Some(Box::new(move || anyhow::anyhow!("{msg}"))),
            );
            let sanitized = call_peer(&fx.public_id, "details", json!({}))
                .await
                .expect_err("injected error must return Err");
            check_err_clean("central error sanitizer", &sanitized);
            assert_eq!(
                sanitized.to_string(),
                "Not available on this host",
                "withheld leak in error `{leaked_err}` must be replaced with generic refusal"
            );
        }

        // Precision checks:
        // - Withheld `/pull/10` must NOT scrub an unrelated error about public `/pull/101`.
        // - Private thread titles shorter than 4 chars (`"Fix"`) or non-whole-word substrings
        //   (`"Plan"` inside `"Planning"`) must NOT scrub unrelated errors, while whole-word
        //   4-char title `"Plan"` MUST scrub.
        {
            let short_tid = uuid::Uuid::new_v4().to_string();
            let word_tid = uuid::Uuid::new_v4().to_string();
            let mut store = fx.core.state.store.lock();
            for (tid, title) in [(&short_tid, "Fix"), (&word_tid, "Plan")] {
                store.create(
                    tid,
                    title,
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.set_flag(tid, "private", true)?;
            }
        }
        for safe_err in [
            "Error fetching https://github.com/org/repo/pull/101",
            "Fix failed on public worktree",
            "Planning timed out",
        ] {
            let msg = safe_err.to_owned();
            crate::session::set_peer_workflow_error_injector(
                &fx.core.state.host,
                Some(Box::new(move || anyhow::anyhow!("{msg}"))),
            );
            let err = call_peer(&fx.public_id, "details", json!({}))
                .await
                .expect_err("injected error must return Err");
            assert_eq!(
                err.to_string(),
                safe_err,
                "unrelated error `{safe_err}` must not be falsely scrubbed"
            );
        }
        crate::session::set_peer_workflow_error_injector(
            &fx.core.state.host,
            Some(Box::new(|| anyhow::anyhow!("Failed to open Plan."))),
        );
        let scrubbed_word = call_peer(&fx.public_id, "details", json!({}))
            .await
            .expect_err("injected whole-word 4-char title error must return Err");
        assert_eq!(scrubbed_word.to_string(), "Not available on this host");
    }

    // Interleaved `CloseThread` (`delete_empty_thread`) mid-read must fail closed ("privacy
    // changed while reading") on EVERY peer workflow op — including ops without a read snapshot
    // (`activity`, `status_activity`, `plans`, `pr_index`, `analytics`) as well as `state`.
    {
        struct PostGuard(String);
        impl Drop for PostGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_post_hook(&self.0, None);
            }
        }
        let _guard = PostGuard(fx.core.state.host.clone());
        for (op, input) in [
            ("state", json!({})),
            (
                "activity",
                json!({"from": "2020-01-01T00:00:00Z", "to": "2099-01-01T00:00:00Z"}),
            ),
            ("status_activity", json!({"local": true})),
            ("plans", json!({})),
            ("pr_index", json!({})),
            (
                "analytics",
                json!({
                    "from": "2026-12-09T00:00:00Z",
                    "to": "2026-12-11T00:00:00Z",
                    "bucket": 86400,
                    "hosts": false
                }),
            ),
        ] {
            let closed_private_id = uuid::Uuid::new_v4().to_string();
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &closed_private_id,
                    "SECRET_CLOSED_PRIVATE_THREAD",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.set_flag(&closed_private_id, "private", true)?;
            }
            let hook_core = fx.core.clone();
            let hook_tid = closed_private_id.clone();
            crate::session::set_peer_workflow_post_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    let mut store = hook_core.state.store.lock();
                    assert!(
                        store.delete_empty_thread(&hook_tid).unwrap().is_some(),
                        "empty private thread should hard-delete cleanly"
                    );
                })),
            );
            let err = call_peer("", op, input)
                .await
                .expect_err("mid-read CloseThread of private thread must fail closed");
            check_err_clean(&format!("{op}(CloseThread err)"), &err);
            assert!(
                err.to_string().contains("privacy changed while reading"),
                "{op} mid-read CloseThread should fail closed on privacy guard, got: {err}"
            );
        }
    }

    // Interleaved `records::delete_thread_rows` (both standalone and nested inside
    // `Store::atomically` savepoint) commits a SQLite tombstone atomically with the delete and
    // fails closed on in-flight peer reads; rolling back leaves NO tombstone and subsequent peer
    // reads succeed.
    {
        struct PostGuard(String);
        impl Drop for PostGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_post_hook(&self.0, None);
            }
        }
        let _guard = PostGuard(fx.core.state.host.clone());
        for (nested_savepoint, op, input) in [
            (
                false,
                "activity",
                json!({"from": "2020-01-01T00:00:00Z", "to": "2099-01-01T00:00:00Z"}),
            ),
            (true, "plans", json!({})),
        ] {
            let abandoned_fork_id = uuid::Uuid::new_v4().to_string();
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &abandoned_fork_id,
                    "SECRET_ABANDONED_PRIVATE_FORK",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.set_flag(&abandoned_fork_id, "private", true)?;
            }
            let hook_core = fx.core.clone();
            let hook_tid = abandoned_fork_id.clone();
            crate::session::set_peer_workflow_post_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    let mut store = hook_core.state.store.lock();
                    if nested_savepoint {
                        store
                            .atomically("nested_delete_test", |s| {
                                crate::records::delete_thread_rows(&s.conn, &hook_tid)
                            })
                            .unwrap();
                    } else {
                        crate::records::delete_thread_rows(&store.conn, &hook_tid).unwrap();
                    }
                })),
            );
            let err = call_peer("", op, input)
                .await
                .expect_err("mid-read delete_thread_rows of private thread must fail closed");
            check_err_clean(&format!("{op}(delete_thread_rows err)"), &err);
            assert!(
                err.to_string().contains("privacy changed while reading"),
                "{op} mid-read delete_thread_rows should fail closed on privacy guard, got: {err}"
            );
        }

        // Rollback test: a rolled-back delete must leave NO tombstone in `flagged_deletions`
        // and must not affect subsequent peer reads.
        let rollback_tid = uuid::Uuid::new_v4().to_string();
        let host_for_rb = fx.core.state.host.clone();
        let seq_before_rb: i64 = {
            let mut store = fx.core.state.store.lock();
            store.create(
                &rollback_tid,
                "SECRET_ROLLBACK_PRIVATE",
                crate::model::Workspace {
                    cwd: fx._workspace.path().display().to_string(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            store.set_flag(&rollback_tid, "private", true)?;
            let before = store.max_flagged_deletion_seq()?;
            let rb: Result<()> = store.atomically("rollback_delete_test", |s| {
                crate::records::delete_thread_rows(&s.conn, &rollback_tid)?;
                // Even inside the uncommitted transaction, the in-memory flag cache must still
                // hold the private thread's flags so live events stay withheld from peers.
                assert!(
                    crate::store::cached_thread_flags(&host_for_rb, &rollback_tid)
                        .is_some_and(|f| f.contains("private")),
                    "FLAGGED_THREADS cache must not clear before outer transaction commits"
                );
                anyhow::bail!("forced rollback");
            });
            assert!(rb.is_err());
            assert!(
                store.thread(&rollback_tid).is_ok(),
                "rolled-back delete must preserve thread row"
            );
            assert!(
                crate::store::cached_thread_flags(&host_for_rb, &rollback_tid)
                    .is_some_and(|f| f.contains("private")),
                "rolled-back delete must leave private thread flags in FLAGGED_THREADS cache"
            );
            before
        };
        let seq_after_rb = fx.core.state.reader.lock().max_flagged_deletion_seq()?;
        assert_eq!(
            seq_after_rb, seq_before_rb,
            "rolled-back delete must not leave a tombstone in flagged_deletions"
        );
        let plans_after_rb = call_peer("", "plans", json!({})).await?;
        check_clean("plans(after rolled-back delete)", &plans_after_rb);

        // Non-text `flags` JSON (`flags: 42`) must not cause `delete_thread_rows` to fail.
        {
            let bad_flags_tid = uuid::Uuid::new_v4().to_string();
            let mut store = fx.core.state.store.lock();
            store.create(
                &bad_flags_tid,
                "Bad Flags Thread",
                crate::model::Workspace {
                    cwd: fx._workspace.path().display().to_string(),
                    repository: None,
                    branch: None,
                    head: None,
                    dirty: false,
                    observed_at: String::new(),
                    remote: None,
                },
            )?;
            store.conn.execute(
                "UPDATE threads SET body = json_set(body, '$.flags', 42) WHERE id = ?1",
                [&bad_flags_tid],
            )?;
            crate::records::delete_thread_rows(&store.conn, &bad_flags_tid)?;
        }

        // B1 regression: both raw SAVEPOINT paths in `replica.rs` (`write_runtime_run` with a
        // 2-event batch containing `threadDeleted`, and `apply_snapshot_to` dropping a flagged
        // replica via `replica_retain`) commit tombstones atomically without stranding any state,
        // so subsequent peer `plans` reads succeed cleanly.
        {
            let peer_host = "peer-host-b1";
            let rep_event_id = uuid::Uuid::new_v4().to_string();
            let rep_snap_id = uuid::Uuid::new_v4().to_string();
            let template = fx.core.state.store.lock().thread(&fx.public_id)?;
            let make_replica = |tid: &str, title: &str| {
                let mut t = template.clone();
                t.id = tid.to_owned();
                t.host = peer_host.to_owned();
                t.title = title.to_owned();
                t.parent = None;
                t.warp = None;
                t.flags = std::collections::BTreeSet::from(["private".to_owned()]);
                t
            };
            {
                let mut store = fx.core.state.store.lock();
                store.replica_put_thread(&make_replica(&rep_event_id, "SECRET_REP_EVENT"))?;
                store.replica_put_thread(&make_replica(&rep_snap_id, "SECRET_REP_SNAP"))?;

                let seq_before_events = store.max_flagged_deletion_seq()?;
                let mut events = vec![
                    json!({"kind": "threadDeleted", "threadId": "nonexistent-peer-thread"}),
                    json!({"kind": "threadDeleted", "threadId": rep_event_id}),
                ];
                let written = crate::replica::write_runtime_run(&mut store, peer_host, &mut events);
                assert!(
                    written.iter().all(Result::is_ok),
                    "2-event batch with threadDeleted should succeed: {written:?}"
                );
                assert!(store.thread(&rep_event_id).is_err());
                assert!(
                    store.max_flagged_deletion_seq()? > seq_before_events,
                    "write_runtime_run threadDeleted must commit tombstone row"
                );
            }
            let plans_after_events = call_peer("", "plans", json!({})).await?;
            check_clean(
                "plans(after 2-event replica threadDeleted)",
                &plans_after_events,
            );

            {
                let mut store = fx.core.state.store.lock();
                let seq_before_snap = store.max_flagged_deletion_seq()?;
                let applied = crate::replica::apply_snapshot_to(
                    &mut store,
                    peer_host,
                    &json!({"threads": [], "warps": []}),
                )?;
                assert!(
                    applied.dropped.contains(&rep_snap_id),
                    "apply_snapshot_to replica_retain must drop flagged replica"
                );
                assert!(
                    store.max_flagged_deletion_seq()? > seq_before_snap,
                    "apply_snapshot_to replica_retain must commit tombstone row"
                );
            }
            let plans_after_snap = call_peer("", "plans", json!({})).await?;
            check_clean("plans(after snapshot replica_retain)", &plans_after_snap);

            // Rolled-back `apply_snapshot_to` (drops a flagged replica via `replica_retain`, then
            // fails on a malformed `queued` entry without an `id`) must retain the replica's
            // flags in `FLAGGED_THREADS` so live events stay withheld.
            let rb_snap_rep_id = uuid::Uuid::new_v4().to_string();
            let kept_rep_id = uuid::Uuid::new_v4().to_string();
            {
                let mut store = fx.core.state.store.lock();
                store.replica_put_thread(&make_replica(&rb_snap_rep_id, "SECRET_RB_SNAP_REP"))?;
                let mut kept_rep = make_replica(&kept_rep_id, "Kept Replica");
                kept_rep.flags.clear();
                let failed_snap = json!({
                    "threads": [kept_rep],
                    "warps": [],
                    "queued": [{"threadId": kept_rep_id, "prompt": "missing id triggers rollback"}],
                });
                assert!(
                    crate::replica::apply_snapshot_to(&mut store, peer_host, &failed_snap).is_err()
                );
                assert!(store.thread(&rb_snap_rep_id).is_ok());
                assert!(
                    crate::store::cached_thread_flags(&fx.core.state.host, &rb_snap_rep_id)
                        .is_some_and(|f| f.contains("private")),
                    "rolled-back apply_snapshot_to must preserve flagged replica in FLAGGED_THREADS cache"
                );
            }
        }

        // Global privacy epoch & single-PR / mutation operations (`watch_pr`, `pr_status`,
        // `pr_check_log`, `merge_pr`, `create_plan`, `commit`):
        // 1. Real privacy changes during `watch_pr` return a retryable refusal, while repeated
        //    unchanged-flag saves on private threads do NOT bump the epoch.
        // 2. Attaching a previously unattached PR to a private thread during `pr_status` MUST be
        //    caught by the post-read PR URL ownership recheck.
        // 3. A successful `merge_pr` must NEVER be reported as failed when an unrelated private
        //    thread is created or deleted during the merge.
        // 4. An error on a target thread that turns private mid-request (with no ID/title/URL in
        //    the error text, e.g. `No check named ...; checks: ...`) must still be replaced with
        //    the generic refusal.
        {
            struct PrHookGuard(String);
            impl Drop for PrHookGuard {
                fn drop(&mut self) {
                    crate::session::set_peer_workflow_post_hook(&self.0, None);
                    crate::session::set_peer_workflow_execute_stub(&self.0, None);
                }
            }
            let _guard = PrHookGuard(fx.core.state.host.clone());

            // 1. Global privacy epoch: creating/flagging/deleting ANY private thread during
            //    `watch_pr` returns a retryable generic error with no leaked content.
            let public_merged_url = "https://github.com/org/repo/pull/102";
            let watch_core = fx.core.clone();
            let watch_cwd = fx._workspace.path().display().to_string();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    Ok(json!({
                        "events": ["closed"],
                        "timedOut": false,
                        "pr": {"url": public_merged_url, "state": "MERGED"}
                    }))
                })),
            );
            crate::session::set_peer_workflow_post_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    let temp_priv = uuid::Uuid::new_v4().to_string();
                    let mut store = watch_core.state.store.lock();
                    store
                        .create(
                            &temp_priv,
                            "Unrelated Private During Watch",
                            crate::model::Workspace {
                                cwd: watch_cwd,
                                repository: None,
                                branch: None,
                                head: None,
                                dirty: false,
                                observed_at: String::new(),
                                remote: None,
                            },
                        )
                        .unwrap();
                    store.set_flag(&temp_priv, "private", true).unwrap();
                    store.delete_empty_thread(&temp_priv).unwrap();
                })),
            );
            let watched_err = call_peer(
                &fx.public_id,
                "watch_pr",
                json!({"url": public_merged_url, "until": ["closed"]}),
            )
            .await
            .expect_err("global privacy epoch change during watch_pr must return retryable error");
            check_err_clean("watch_pr(global epoch err)", &watched_err);
            assert!(
                watched_err
                    .to_string()
                    .contains("privacy changed while reading watch_pr; retry"),
                "expected retryable privacy epoch refusal, got: {watched_err}"
            );

            // 1b. Unflagging a private thread advances the SQLite privacy epoch for in-flight
            //     peer reads WITHOUT adding the newly public thread to `threads_flagged_since`
            //     (so peer sync still delivers the newly public thread cleanly).
            let unflag_tid = uuid::Uuid::new_v4().to_string();
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &unflag_tid,
                    "Temporary Private To Unflag",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.set_flag(&unflag_tid, "private", true)?;
            }
            let sync_flag_seq_before = crate::store::current_flag_enable_seq();
            let unflag_core = fx.core.clone();
            let unflag_id = unflag_tid.clone();
            crate::session::set_peer_workflow_post_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    unflag_core
                        .state
                        .store
                        .lock()
                        .set_flag(&unflag_id, "private", false)
                        .unwrap();
                })),
            );
            let unflag_err = call_peer("", "plans", json!({}))
                .await
                .expect_err("mid-read unflag of private thread must advance privacy epoch");
            assert!(
                unflag_err
                    .to_string()
                    .contains("privacy changed while reading plans; retry"),
                "expected retryable privacy epoch refusal on unflag, got: {unflag_err}"
            );
            let flagged_for_sync = crate::store::threads_flagged_since(
                &fx.core.state.host,
                sync_flag_seq_before,
                |flags| flags.contains("private"),
            );
            assert!(
                !flagged_for_sync.contains(&unflag_tid),
                "unflagging a thread must NOT add it to threads_flagged_since (would break peer sync)"
            );

            // 1b2. Routine saves on an already-private thread with UNCHANGED flags must NEVER
            //      bump the privacy epoch: peer `watch_pr` and `details` succeed cleanly.
            for op_case in ["watch_pr", "details"] {
                let save_core = fx.core.clone();
                let priv_id_for_save = fx.private_owner.clone();
                if op_case == "watch_pr" {
                    crate::session::set_peer_workflow_execute_stub(
                        &fx.core.state.host,
                        Some(Box::new(move |_| {
                            Ok(json!({
                                "events": ["closed"],
                                "timedOut": false,
                                "pr": {"url": public_merged_url, "state": "MERGED"}
                            }))
                        })),
                    );
                }
                crate::session::set_peer_workflow_post_hook(
                    &fx.core.state.host,
                    Some(Box::new(move || {
                        let store = save_core.state.store.lock();
                        for i in 0..3 {
                            let mut t = store.thread(&priv_id_for_save).unwrap();
                            t.title = format!("SECRET_PRIVATE_OWNER_EDIT_{i}");
                            store.save_thread(&t).unwrap();
                        }
                        // Restore original title so later checks keep exact title fixture.
                        let mut t = store.thread(&priv_id_for_save).unwrap();
                        t.title = "SECRET_PRIVATE_OWNER".to_owned();
                        store.save_thread(&t).unwrap();
                    })),
                );
                let ok_reply = if op_case == "watch_pr" {
                    call_peer(
                        &fx.public_id,
                        "watch_pr",
                        json!({"url": public_merged_url, "until": ["closed"]}),
                    )
                    .await?
                } else {
                    call_peer(&fx.public_id, "details", json!({})).await?
                };
                check_clean(
                    &format!("{op_case}(unchanged-flag private saves)"),
                    &ok_reply,
                );
            }

            // 1c. Finding #1 regression: a visible parent whose already-private `via` child
            //     attached PR A MUST still succeed on implicit `pr_status` (no `url`) when its
            //     own attached PR B is visible (`resolved_pr_url` is `Some(PR_B)`).
            let mixed_parent_tid = uuid::Uuid::new_v4().to_string();
            let mixed_priv_child_tid = uuid::Uuid::new_v4().to_string();
            let mixed_priv_pr_a = "https://github.com/org/repo/pull/406";
            let mixed_pub_pr_b = "https://github.com/org/repo/pull/407";
            {
                let mut store = fx.core.state.store.lock();
                for (tid, title) in [
                    (&mixed_parent_tid, "Mixed Visible Parent"),
                    (&mixed_priv_child_tid, "Mixed Private Via Child"),
                ] {
                    store.create(
                        tid,
                        title,
                        crate::model::Workspace {
                            cwd: fx._workspace.path().display().to_string(),
                            repository: None,
                            branch: None,
                            head: None,
                            dirty: false,
                            observed_at: String::new(),
                            remote: None,
                        },
                    )?;
                }
                store.set_flag(&mixed_priv_child_tid, "private", true)?;
                store.save_pr(
                    &mixed_parent_tid,
                    json!({
                        "id": mixed_priv_pr_a,
                        "url": mixed_priv_pr_a,
                        "number": 406,
                        "title": "SECRET_MIXED_CHILD_PR_A",
                        "state": "MERGED",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                        "via": mixed_priv_child_tid,
                    }),
                )?;
                store.save_pr(
                    &mixed_parent_tid,
                    json!({
                        "id": mixed_pub_pr_b,
                        "url": mixed_pub_pr_b,
                        "number": 407,
                        "title": "Visible Parent PR B",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
            }
            let mut pub_b_snap = crate::pr_tests::snapshot();
            pub_b_snap.url = mixed_pub_pr_b.to_owned();
            pub_b_snap.number = 407;
            pub_b_snap.title = "Visible Parent PR B".to_owned();
            pub_b_snap.state = "OPEN".to_owned();
            crate::pr_poller::pollers().publish(
                mixed_pub_pr_b,
                pub_b_snap,
                tokio::time::Instant::now(),
            );
            let implicit_pub_status = call_peer(&mixed_parent_tid, "pr_status", json!({})).await?;
            assert_eq!(
                implicit_pub_status["pr"]["url"], mixed_pub_pr_b,
                "visible parent with unrelated private via child PR A must still succeed on implicit pr_status for visible PR B"
            );
            check_clean("pr_status(mixed parent visible PR B)", &implicit_pub_status);

            // 2. `pr_status` refuses when the fetched PR becomes attached to a private thread
            //    while awaiting the forge.
            let newly_private_url = "https://github.com/org/repo/pull/303";
            let mut open_snap = crate::pr_tests::snapshot();
            open_snap.url = newly_private_url.to_owned();
            open_snap.number = 303;
            open_snap.state = "OPEN".to_owned();
            crate::pr_poller::pollers().publish(
                newly_private_url,
                open_snap,
                tokio::time::Instant::now(),
            );
            let status_core = fx.core.clone();
            let priv_owner = fx.private_owner.clone();
            crate::session::set_peer_workflow_post_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    let mut store = status_core.state.store.lock();
                    store
                        .save_pr(
                            &priv_owner,
                            json!({
                                "id": newly_private_url,
                                "url": newly_private_url,
                                "number": 303,
                                "title": "SECRET_ATTACHED_MID_STATUS",
                                "state": "OPEN",
                                "draft": false,
                                "mergeable": "MERGEABLE",
                                "mergeState": "CLEAN",
                                "reviewDecision": "",
                                "checks": [],
                                "unresolvedThreads": 0,
                            }),
                        )
                        .unwrap();
                })),
            );
            let refused_status = call_peer(
                &fx.public_id,
                "pr_status",
                json!({"url": newly_private_url}),
            )
            .await
            .expect_err(
                "pr_status must refuse when PR becomes attached to private thread mid-read",
            );
            check_err_clean("pr_status(mid-read attach err)", &refused_status);

            // 3. `merge_pr` is the sole exception to epoch refusal: when ANY private thread is
            //    created/flagged/deleted mid-merge, return `{"outcome": "merged"}` (never an
            //    error) and strip protected PR metadata.
            let merge_core = fx.core.clone();
            let merge_cwd = fx._workspace.path().display().to_string();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    Ok(json!({
                        "outcome": "merged",
                        "summary": "Merged public PR",
                        "pr": {"url": "https://github.com/org/repo/pull/101", "state": "MERGED"}
                    }))
                })),
            );
            crate::session::set_peer_workflow_post_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    let temp_priv = uuid::Uuid::new_v4().to_string();
                    let mut store = merge_core.state.store.lock();
                    store
                        .create(
                            &temp_priv,
                            "Unrelated Private During Merge",
                            crate::model::Workspace {
                                cwd: merge_cwd,
                                repository: None,
                                branch: None,
                                head: None,
                                dirty: false,
                                observed_at: String::new(),
                                remote: None,
                            },
                        )
                        .unwrap();
                    store.set_flag(&temp_priv, "private", true).unwrap();
                    store.delete_empty_thread(&temp_priv).unwrap();
                })),
            );
            let merged_reply = call_peer(
                &fx.public_id,
                "merge_pr",
                json!({"url": "https://github.com/org/repo/pull/101"}),
            )
            .await?;
            assert_eq!(
                merged_reply,
                json!({"outcome": "merged"}),
                "epoch change during merge_pr must return outcome-only receipt"
            );

            // 3a2. `merge_pr` from a public thread while the PR's separate owner flips private
            //      AND is hard-deleted (`delete_thread_rows` removes `prs`/`journal` rows) must
            //      return ONLY `{"outcome": "merged"}` without leaking the deleted owner's PR
            //      title or summary.
            let del_merge_owner = uuid::Uuid::new_v4().to_string();
            let del_merge_url = "https://github.com/org/repo/pull/413";
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &del_merge_owner,
                    "Deleted Merge Owner",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.save_pr(
                    &del_merge_owner,
                    json!({
                        "id": del_merge_url,
                        "url": del_merge_url,
                        "number": 413,
                        "title": "SECRET_DELETED_MERGE_OWNER_PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
            }
            let del_merge_core = fx.core.clone();
            let del_merge_owner_id = del_merge_owner.clone();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    let mut store = del_merge_core.state.store.lock();
                    store
                        .set_flag(&del_merge_owner_id, "private", true)
                        .unwrap();
                    crate::records::delete_thread_rows(&store.conn, &del_merge_owner_id).unwrap();
                    Ok(json!({
                        "outcome": "merged",
                        "summary": "Merged SECRET_DELETED_MERGE_OWNER_PR",
                        "pr": {
                            "url": del_merge_url,
                            "title": "SECRET_DELETED_MERGE_OWNER_PR",
                            "state": "MERGED",
                        }
                    }))
                })),
            );
            let del_owner_merged =
                call_peer(&fx.public_id, "merge_pr", json!({"url": del_merge_url})).await?;
            assert_eq!(
                del_owner_merged,
                json!({"outcome": "merged"}),
                "deleted separate PR owner during merge_pr must return outcome-only receipt"
            );

            // 3a3. `MergeStep::Arm` when `merge_with` falls back to `enqueuePullRequest`
            //      (`queued == true`) must record `MergeOutcome::Queued`, not `Armed`.
            assert_eq!(
                crate::workflow::provisional_merge_outcome(crate::workflow::MergeStep::Arm, true),
                crate::workflow::MergeOutcome::Queued
            );
            assert_eq!(
                crate::workflow::provisional_merge_outcome(crate::workflow::MergeStep::Arm, false),
                crate::workflow::MergeOutcome::Armed
            );

            // 3a4. Clipped snippet privacy: compact `gh pr list --json url` output containing a
            //      public PR followed by a long private PR URL whose `/pull/N` suffix falls past
            //      the 140-char snippet cap must omit the snippet (scanned on unclipped source).
            let long_priv_url = "https://github.com/secret-clipped-org/very-long-secret-clipped-repository-name-exceeding-one-hundred-forty-characters-so-truncation-cuts-before-pull/pull/555";
            {
                let mut store = fx.core.state.store.lock();
                store.save_pr(
                    &fx.private_owner,
                    json!({
                        "id": long_priv_url,
                        "url": long_priv_url,
                        "number": 555,
                        "title": "SECRET_LONG_CLIPPED_PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
                let compact_output = format!(
                    "[{{\"url\":\"{}\"}},{{\"url\":\"{}\"}}]",
                    fx.public_open_url, long_priv_url
                );
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-clipped-snippet-privacy",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:00:00Z",
                        "tool": {
                            "name": "bash",
                            "arguments": "{\"command\":\"gh pr list --json url\"}",
                            "output": compact_output,
                        }
                    }
                }))?;
            }
            let clipped_thread_prs = call_peer(&fx.public_id, "thread_prs", json!({})).await?;
            let clipped_rendered = clipped_thread_prs.to_string();
            assert!(
                !clipped_rendered.contains("secret-clipped-org")
                    && !clipped_rendered.contains("very-long-secret-clipped-repository-name"),
                "clipped snippet must not leak private owner/repo from unclipped source: {clipped_rendered}"
            );
            check_clean("thread_prs(clipped long private URL)", &clipped_thread_prs);

            // 3a5. SQL `substr` truncation limits (`MAX_PROSE_CHARS = 65_536`,
            //      `MAX_TOOL_ARGS_CHARS = 8_192`, `MAX_TOOL_OUTPUT_CHARS = 32_768`):
            //      placing a public PR URL near each SQL cutoff followed by a private PR URL
            //      whose `/pull/666` suffix falls past the SQL truncation boundary must omit
            //      the snippet so private owner/repo names never leak.
            let trunc_priv_url =
                "https://github.com/secret-sql-trunc-org/secret-sql-trunc-repo/pull/666";
            let trunc_prefix = "https://github.com/secret-sql-trunc-org/secret-sql-trunc-repo";
            {
                let mut store = fx.core.state.store.lock();
                store.save_pr(
                    &fx.private_owner,
                    json!({
                        "id": trunc_priv_url,
                        "url": trunc_priv_url,
                        "number": 666,
                        "title": "SECRET_SQL_TRUNC_PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
                let make_boundary_payload = |limit: usize| {
                    let tail = format!(
                        r#",{{"url":"{}"}},{{"url":"{}"}}"#,
                        fx.public_open_url, trunc_priv_url
                    );
                    let visible_tail_len = format!(
                        r#",{{"url":"{}"}},{{"url":"{}"#,
                        fx.public_open_url, trunc_prefix
                    )
                    .len();
                    let pad = "x".repeat(limit.saturating_sub(visible_tail_len));
                    format!("{pad}{tail}")
                };
                // 1) Prose (`MAX_PROSE_CHARS = 65_536`)
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-sql-trunc-boundary",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": make_boundary_payload(65_536),
                        "at": "2026-12-10T18:01:00Z",
                    }
                }))?;
                // 2) Tool arguments (`MAX_TOOL_ARGS_CHARS = 8_192`)
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-args-sql-trunc-boundary",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:02:00Z",
                        "tool": {
                            "name": "bash",
                            "arguments": make_boundary_payload(8_192),
                            "output": "",
                        }
                    }
                }))?;
                // 3) Tool output (`MAX_TOOL_OUTPUT_CHARS = 32_768`)
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-output-sql-trunc-boundary",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:03:00Z",
                        "tool": {
                            "name": "bash",
                            "arguments": "{\"command\":\"gh pr list --json url\"}",
                            "output": make_boundary_payload(32_768),
                        }
                    }
                }))?;
            }
            let trunc_thread_prs = call_peer(&fx.public_id, "thread_prs", json!({})).await?;
            let trunc_rendered = trunc_thread_prs.to_string();
            assert!(
                !trunc_rendered.contains("secret-sql-trunc-org")
                    && !trunc_rendered.contains("secret-sql-trunc-repo"),
                "SQL-truncated source must not leak private owner/repo in snippet: {trunc_rendered}"
            );
            check_clean("thread_prs(SQL truncation boundaries)", &trunc_thread_prs);

            // 3a6. SQL `substr` truncation splitting a private PR URL MID-NUMBER (`/pull/666`
            //      cut after its first digit to `/pull/6`) across prose, tool arguments, and
            //      tool output must NOT extract the forged `/pull/6` into `mentioned`.
            let split_num_url =
                "https://github.com/secret-splitnum-org/secret-splitnum-repo/pull/666";
            let split_num_prefix =
                "https://github.com/secret-splitnum-org/secret-splitnum-repo/pull/6";
            {
                let mut store = fx.core.state.store.lock();
                store.save_pr(
                    &fx.private_owner,
                    json!({
                        "id": split_num_url,
                        "url": split_num_url,
                        "number": 666,
                        "title": "SECRET_SPLIT_NUM_PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
                let make_split_num_payload = |limit: usize| {
                    let tail = format!(" {split_num_url}");
                    let visible = 1 + split_num_prefix.len();
                    let pad = "y".repeat(limit.saturating_sub(visible));
                    format!("{pad}{tail}")
                };
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-split-num-boundary",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": make_split_num_payload(65_536),
                        "at": "2026-12-10T18:04:00Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-args-split-num-boundary",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:05:00Z",
                        "tool": {
                            "name": "bash",
                            "arguments": make_split_num_payload(8_192),
                            "output": "",
                        }
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-output-split-num-boundary",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:06:00Z",
                        "tool": {
                            "name": "bash",
                            "arguments": "{\"command\":\"gh pr list --json url\"}",
                            "output": make_split_num_payload(32_768),
                        }
                    }
                }))?;
            }
            let split_num_prs = call_peer(&fx.public_id, "thread_prs", json!({})).await?;
            let split_num_rendered = split_num_prs.to_string();
            assert!(
                !split_num_rendered.contains("secret-splitnum-org")
                    && !split_num_rendered.contains("secret-splitnum-repo"),
                "SQL-truncated mid-number private URL must not extract forged /pull/6: {split_num_rendered}"
            );
            check_clean("thread_prs(SQL mid-number cutoff)", &split_num_prs);

            // 3a7. HTML-entity-encoded Markdown link destinations (decimal `2&#48;1` and hex
            //      `2&#x30;1`) adjacent to a public PR must suppress the public PR's snippet so
            //      the encoded private owner/repo/URL never leaks.
            let encoded_priv_url =
                "https://github.com/secret-entity-org/secret-entity-repo/pull/201";
            {
                let mut store = fx.core.state.store.lock();
                store.save_pr(
                    &fx.private_owner,
                    json!({
                        "id": encoded_priv_url,
                        "url": encoded_priv_url,
                        "number": 201,
                        "title": "SECRET_ENTITY_ENCODED_PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-entity-encoded-dec",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": "See org/repo#101 and [private](https://github.com/secret-entity-org/secret-entity-repo/pull/2&#48;1)",
                        "at": "2026-12-10T18:07:00Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-entity-encoded-hex",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": "Also org/repo#101 and [private](https://github.com/secret-entity-org/secret-entity-repo/pull/2&#x30;1)",
                        "at": "2026-12-10T18:08:00Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-percent-encoded",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": "Check [private](https://github.com/secret-entity-org/secret-entity-repo/pull/2%301)",
                        "at": "2026-12-10T18:08:30Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-bare-entity-dec",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": "Bare dec https://github.com/secret-entity-org/secret-entity-repo/pull/2&#48;1",
                        "at": "2026-12-10T18:08:40Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-bare-entity-hex",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": "Bare hex https://github.com/secret-entity-org/secret-entity-repo/pull/2&#x30;1",
                        "at": "2026-12-10T18:08:45Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-double-percent",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": "Double pct https://github.com/secret-entity-org/secret-entity-repo/pull/2%25301",
                        "at": "2026-12-10T18:08:50Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-html-comment-split",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": "Comment https://github.com/secret-entity-org/secret-entity-repo/pull/2<!--x-->01",
                        "at": "2026-12-10T18:08:55Z",
                    }
                }))?;
                // Seven-digit zero-padded decimal entity (`&#0000048;`) adjacent to a public PR
                // in BOTH prose and tool output must suppress snippets cleanly.
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "prose-seven-digit-entity",
                        "threadId": fx.public_id,
                        "kind": "assistant",
                        "state": "complete",
                        "text": format!(
                            "Compare {} and https://github.com/secret-entity-org/secret-entity-repo/pull/2&#0000048;1",
                            fx.public_open_url
                        ),
                        "at": "2026-12-10T18:08:57Z",
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-seven-digit-entity",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:08:58Z",
                        "tool": {
                            "name": "bash",
                            "arguments": "{\"command\":\"gh pr view\"}",
                            "output": format!(
                                "{} https://github.com/secret-entity-org/secret-entity-repo/pull/2&#0000048;1",
                                fx.public_open_url
                            ),
                        }
                    }
                }))?;
            }
            let encoded_prs = call_peer(&fx.public_id, "thread_prs", json!({})).await?;
            let encoded_rendered = encoded_prs.to_string();
            assert!(
                !encoded_rendered.contains("secret-entity-org")
                    && !encoded_rendered.contains("secret-entity-repo"),
                "entity-encoded Markdown link must not leak private owner/repo in public PR snippet: {encoded_rendered}"
            );
            check_clean("thread_prs(entity-encoded Markdown links)", &encoded_prs);

            // 3a7b. Interleaved error-sanitizer final epoch check: if a public child flips
            //       private AFTER the sanitizer's initial epoch check (between initial check and
            //       final return of an implicit `pr_check_log` error like `No check named ...;
            //       checks: internal-secret-pipeline`), the final epoch check must replace the
            //       error with the generic retryable message and never expose check names.
            let late_err_child = uuid::Uuid::new_v4().to_string();
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &late_err_child,
                    "Late Error Flip Child",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
            }
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    anyhow::bail!("No check named ci; checks: internal-secret-pipeline")
                })),
            );
            let late_err_core = fx.core.clone();
            let late_err_child_id = late_err_child.clone();
            crate::session::set_peer_error_sanitizer_post_snapshot_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    late_err_core
                        .state
                        .store
                        .lock()
                        .set_flag(&late_err_child_id, "private", true)
                        .unwrap();
                })),
            );
            let late_flip_err = call_peer(&fx.public_id, "pr_check_log", json!({"check": "ci"}))
                .await
                .expect_err(
                    "pr_check_log error should be replaced when child flips private before return",
                );
            let late_flip_msg = late_flip_err.to_string();
            assert!(
                !late_flip_msg.contains("internal-secret-pipeline")
                    && late_flip_msg.contains("privacy changed while reading")
                    && late_flip_msg.contains("retry"),
                "late child privacy flip during error sanitization must return generic retryable error, got: {late_flip_msg}"
            );

            // 3a7c. `attach_pr` privacy checks:
            //       (a) Immediately refuses an already-private-owned PR URL before execution.
            //       (b) If a PR's separate owner flips private AND is hard-deleted while
            //           `attach_pr`'s `read_pr` awaits (deleting its `prs` and `journal` rows),
            //           `attach_pr` refuses without returning the fetched PR's title/checks.
            let pre_attach_err = call_peer(
                &fx.public_id,
                "attach_pr",
                json!({"url": fx.private_open_url}),
            )
            .await
            .expect_err("attach_pr on a private-owned PR URL must be refused pre-execution");
            check_err_clean("attach_pr(already private PR)", &pre_attach_err);

            let del_attach_owner = uuid::Uuid::new_v4().to_string();
            let del_attach_url = "https://github.com/org/repo/pull/414";
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &del_attach_owner,
                    "Deleted Attach Owner",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.save_pr(
                    &del_attach_owner,
                    json!({
                        "id": del_attach_url,
                        "url": del_attach_url,
                        "number": 414,
                        "title": "SECRET_DELETED_ATTACH_OWNER_PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
            }
            let del_attach_core = fx.core.clone();
            let del_attach_owner_id = del_attach_owner.clone();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    let mut store = del_attach_core.state.store.lock();
                    store
                        .set_flag(&del_attach_owner_id, "private", true)
                        .unwrap();
                    crate::records::delete_thread_rows(&store.conn, &del_attach_owner_id).unwrap();
                    Ok(json!({
                        "id": del_attach_url,
                        "url": del_attach_url,
                        "threadId": "public",
                        "number": 414,
                        "title": "SECRET_DELETED_ATTACH_OWNER_PR",
                        "state": "OPEN",
                        "checks": [{"name": "secret-attach-check", "state": "failed"}],
                    }))
                })),
            );
            let del_attach_err = call_peer(
                &fx.public_id,
                "attach_pr",
                json!({"url": del_attach_url}),
            )
            .await
            .expect_err(
                "attach_pr must refuse when separate PR owner turns private and is hard-deleted",
            );
            assert!(
                !del_attach_err
                    .to_string()
                    .contains("SECRET_DELETED_ATTACH_OWNER_PR")
                    && !del_attach_err.to_string().contains("secret-attach-check"),
                "deleted attach_pr owner refusal must never leak PR title or checks: {del_attach_err}"
            );
            check_err_clean("attach_pr(deleted separate owner)", &del_attach_err);

            // 3a8. Entity-encoded (`2&#48;1`) and percent-encoded (`2%301`) private PR URLs in
            //      BOTH tool arguments and tool output (`gh pr view`) must NOT fabricate `/pull/2`
            //      into `mentioned` or leak the private owner/repository.
            let enc_tool_url = "https://github.com/secret-enctool-org/secret-enctool-repo/pull/201";
            {
                let mut store = fx.core.state.store.lock();
                store.save_pr(
                    &fx.private_owner,
                    json!({
                        "id": enc_tool_url,
                        "url": enc_tool_url,
                        "number": 201,
                        "title": "SECRET_ENCTOOL_PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-args-encoded-pr",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:09:00Z",
                        "tool": {
                            "name": "bash",
                            "arguments": "{\"command\":\"echo [p](https://github.com/secret-enctool-org/secret-enctool-repo/pull/2&#48;1)\"}",
                            "output": "",
                        }
                    }
                }))?;
                store.event(&json!({
                    "kind": "item",
                    "threadId": fx.public_id,
                    "item": {
                        "id": "tool-output-encoded-pr",
                        "threadId": fx.public_id,
                        "kind": "tool",
                        "state": "complete",
                        "at": "2026-12-10T18:10:00Z",
                        "tool": {
                            "name": "bash",
                            "arguments": "{\"command\":\"gh pr view\"}",
                            "output": "[private](https://github.com/secret-enctool-org/secret-enctool-repo/pull/2&#48;1) and https://github.com/secret-enctool-org/secret-enctool-repo/pull/2%301",
                        }
                    }
                }))?;
            }
            let enc_tool_prs = call_peer(&fx.public_id, "thread_prs", json!({})).await?;
            let enc_tool_rendered = enc_tool_prs.to_string();
            assert!(
                !enc_tool_rendered.contains("secret-enctool-org")
                    && !enc_tool_rendered.contains("secret-enctool-repo"),
                "encoded private PR URLs in tool args/output must not leak fabricated /pull/2: {enc_tool_rendered}"
            );
            check_clean("thread_prs(encoded tool args & output)", &enc_tool_prs);

            // 3b. When the target thread flips private mid-merge, `merge_pr` must still report
            //     `{"outcome": "merged"}` (never an error) while stripping `summary` and `pr`.
            let merge_flip_tid = uuid::Uuid::new_v4().to_string();
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &merge_flip_tid,
                    "Merge Target Flip",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
            }
            let merge_flip_core = fx.core.clone();
            let merge_flip_id = merge_flip_tid.clone();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    let mut store = merge_flip_core.state.store.lock();
                    store.set_flag(&merge_flip_id, "private", true).unwrap();
                    Ok(json!({
                        "outcome": "merged",
                        "summary": "Merged SECRET_MERGE_PR_TITLE",
                        "pr": {
                            "url": "https://github.com/org/repo/pull/405",
                            "title": "SECRET_MERGE_PR_TITLE",
                            "state": "MERGED",
                        }
                    }))
                })),
            );
            let stripped_merge = call_peer(
                &merge_flip_tid,
                "merge_pr",
                json!({"url": "https://github.com/org/repo/pull/405"}),
            )
            .await?;
            assert_eq!(
                stripped_merge,
                json!({"outcome": "merged"}),
                "mid-merge target privacy flip must preserve outcome and strip protected PR metadata"
            );

            // 3c. Implicit `pr_check_log` (no `url` input, reply carries only `{check, head, log}`)
            //     must refuse when a `via` child on the attached PR flips private during the read.
            let via_parent_tid = uuid::Uuid::new_v4().to_string();
            let via_child_tid = uuid::Uuid::new_v4().to_string();
            let via_pr_url = "https://github.com/org/repo/pull/404";
            {
                let mut store = fx.core.state.store.lock();
                for (tid, title) in [
                    (&via_parent_tid, "Via Parent"),
                    (&via_child_tid, "Via Child"),
                ] {
                    store.create(
                        tid,
                        title,
                        crate::model::Workspace {
                            cwd: fx._workspace.path().display().to_string(),
                            repository: None,
                            branch: None,
                            head: None,
                            dirty: false,
                            observed_at: String::new(),
                            remote: None,
                        },
                    )?;
                }
                store.save_pr(
                    &via_parent_tid,
                    json!({
                        "id": via_pr_url,
                        "url": via_pr_url,
                        "number": 404,
                        "title": "Via Child PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                        "via": via_child_tid,
                    }),
                )?;
            }
            let via_core = fx.core.clone();
            let via_child_clone = via_child_tid.clone();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    let mut store = via_core.state.store.lock();
                    store.set_flag(&via_child_clone, "private", true).unwrap();
                    Ok(json!({
                        "check": "ci",
                        "head": "deadbeef",
                        "log": "SECRET_CHECK_LOG_OUTPUT",
                    }))
                })),
            );
            let refused_implicit_log =
                call_peer(&via_parent_tid, "pr_check_log", json!({"check": "ci"}))
                    .await
                    .expect_err(
                        "implicit pr_check_log must refuse when via child turns private mid-fetch",
                    );
            check_err_clean(
                "pr_check_log(implicit via child flip)",
                &refused_implicit_log,
            );

            // 4. Finding #2 regression: public delegated child calling implicit `pr_check_log`
            //    (no `url`) while its ancestor flips private mid-fetch and returns an error with
            //    no ID/title/URL (`No check named ...; checks: ...`) must be replaced with the
            //    retryable generic epoch error.
            let anc_tid = uuid::Uuid::new_v4().to_string();
            let child_tid = uuid::Uuid::new_v4().to_string();
            let anc_pr_url = "https://github.com/org/repo/pull/408";
            {
                let mut store = fx.core.state.store.lock();
                for (tid, title) in [(&anc_tid, "Public Ancestor"), (&child_tid, "Public Child")] {
                    store.create(
                        tid,
                        title,
                        crate::model::Workspace {
                            cwd: fx._workspace.path().display().to_string(),
                            repository: None,
                            branch: None,
                            head: None,
                            dirty: false,
                            observed_at: String::new(),
                            remote: None,
                        },
                    )?;
                }
                let mut child = store.thread(&child_tid)?;
                child.parent = Some(anc_tid.clone());
                store.save_thread(&child)?;
                store.save_pr(
                    &anc_tid,
                    json!({
                        "id": anc_pr_url,
                        "url": anc_pr_url,
                        "number": 408,
                        "title": "Ancestor PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
            }
            let anc_core = fx.core.clone();
            let anc_id_clone = anc_tid.clone();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    anc_core
                        .state
                        .store
                        .lock()
                        .set_flag(&anc_id_clone, "private", true)
                        .unwrap();
                    anyhow::bail!("No check named ci; checks: internal-secret-pipeline");
                })),
            );
            let sanitized_flip = call_peer(&child_tid, "pr_check_log", json!({"check": "ci"}))
                .await
                .expect_err(
                    "ancestor privacy flip during implicit pr_check_log error must return Err",
                );
            assert_eq!(
                sanitized_flip.to_string(),
                "Peer thread privacy changed while reading pr_check_log; retry",
                "error after mid-request ancestor privacy flip must be replaced with retryable generic epoch error"
            );

            // 5. Finding #3 regression: explicit `pr_check_log` on a public thread while the PR's
            //    separate owner flips private AND is hard-deleted (`delete_thread_rows`) during
            //    the fetch must be refused with the retryable generic epoch error.
            let ephemeral_owner = uuid::Uuid::new_v4().to_string();
            let ephemeral_pr_url = "https://github.com/org/repo/pull/409";
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &ephemeral_owner,
                    "Ephemeral Owner",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.save_pr(
                    &ephemeral_owner,
                    json!({
                        "id": ephemeral_pr_url,
                        "url": ephemeral_pr_url,
                        "number": 409,
                        "title": "Ephemeral Owner PR",
                        "state": "OPEN",
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "mergeState": "CLEAN",
                        "reviewDecision": "",
                        "checks": [],
                        "unresolvedThreads": 0,
                    }),
                )?;
            }
            let eph_core = fx.core.clone();
            let eph_owner_clone = ephemeral_owner.clone();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    let mut store = eph_core.state.store.lock();
                    store.set_flag(&eph_owner_clone, "private", true).unwrap();
                    crate::records::delete_thread_rows(&store.conn, &eph_owner_clone).unwrap();
                    Ok(json!({
                        "check": "ci",
                        "head": "cafe1234",
                        "log": "SECRET_DELETED_OWNER_CHECK_LOG",
                    }))
                })),
            );
            let refused_deleted_owner = call_peer(
                &fx.public_id,
                "pr_check_log",
                json!({"url": ephemeral_pr_url, "check": "ci"}),
            )
            .await
            .expect_err("pr_check_log must refuse when separate PR owner flips private and is hard-deleted mid-fetch");
            check_err_clean("pr_check_log(deleted owner err)", &refused_deleted_owner);
            assert!(
                refused_deleted_owner
                    .to_string()
                    .contains("privacy changed while reading pr_check_log; retry"),
                "expected retryable privacy epoch refusal, got: {refused_deleted_owner}"
            );

            // 6. Finding #4 regression: a nested savepoint rollback inside an outer transaction
            //    that deleted a flagged thread must NOT evict that thread's deferred flags from
            //    `FLAGGED_THREADS` before the outer transaction commits or rolls back.
            let nested_rb_tid = uuid::Uuid::new_v4().to_string();
            let nested_rb_host = fx.core.state.host.clone();
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &nested_rb_tid,
                    "Outer Deleted Nested Rollback Private",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
                store.set_flag(&nested_rb_tid, "private", true)?;
                let outer_res: Result<()> = store.atomically("outer_del_nested_rb", |s| {
                    crate::records::delete_thread_rows(&s.conn, &nested_rb_tid)?;
                    let inner_res: Result<()> =
                        s.atomically("inner_savepoint_fail", |_| anyhow::bail!("inner fail"));
                    assert!(inner_res.is_err());
                    // Even after the inner savepoint rolled back against the outer
                    // transaction's uncommitted deletion, `FLAGGED_THREADS` must still hold
                    // the thread's `"private"` flag so live events stay withheld from peers.
                    assert!(
                        crate::store::cached_thread_flags(&nested_rb_host, &nested_rb_tid)
                            .is_some_and(|f| f.contains("private")),
                        "nested savepoint rollback must not evict deferred flags of outer uncommitted delete"
                    );
                    anyhow::bail!("outer rollback");
                });
                assert!(outer_res.is_err());
                assert!(store.thread(&nested_rb_tid).is_ok());
                assert!(
                    crate::store::cached_thread_flags(&nested_rb_host, &nested_rb_tid)
                        .is_some_and(|f| f.contains("private")),
                    "rolled-back outer delete must leave private flags cached"
                );
            }

            // 7. Mid-`pr_check_log` PR attach to an ALREADY-private thread (neither thread flags
            //    nor deletions change) must bump the SQLite privacy epoch and get a retryable
            //    generic refusal on BOTH the success path and the error path.
            for (is_err_path, url) in [
                (false, "https://github.com/org/repo/pull/410"),
                (true, "https://github.com/org/repo/pull/411"),
            ] {
                let attach_core = fx.core.clone();
                let priv_owner_id = fx.private_owner.clone();
                let url_owned = url.to_owned();
                crate::session::set_peer_workflow_execute_stub(
                    &fx.core.state.host,
                    Some(Box::new(move |_| {
                        attach_core
                            .state
                            .store
                            .lock()
                            .save_pr(
                                &priv_owner_id,
                                json!({
                                    "id": url_owned,
                                    "url": url_owned,
                                    "number": if is_err_path { 411 } else { 410 },
                                    "title": "SECRET_ATTACHED_MID_CHECK_LOG",
                                    "state": "OPEN",
                                    "draft": false,
                                    "mergeable": "MERGEABLE",
                                    "mergeState": "CLEAN",
                                    "reviewDecision": "",
                                    "checks": [],
                                    "unresolvedThreads": 0,
                                }),
                            )
                            .unwrap();
                        if is_err_path {
                            anyhow::bail!("No check named ci; checks: secret-attached-pipeline");
                        } else {
                            Ok(json!({
                                "check": "ci",
                                "head": "abcd1234",
                                "log": "SECRET_ATTACHED_CHECK_LOG",
                            }))
                        }
                    })),
                );
                let refused = call_peer(&fx.public_id, "pr_check_log", json!({"check": "ci"}))
                    .await
                    .expect_err(
                        "attaching PR to already-private thread mid-pr_check_log must refuse",
                    );
                assert_eq!(
                    refused.to_string(),
                    "Peer thread privacy changed while reading pr_check_log; retry",
                    "mid-pr_check_log attach (err={is_err_path}) must return retryable generic epoch error"
                );
            }

            // 8. Ownership-only PR withholding keys: a public thread's PR merged by a private
            //    coordinator (`journal` `merged` row with `actorThread`/`by` = private_owner)
            //    MUST stay visible on `pr_status`, while `status_activity` still hides the
            //    journal entry naming the private coordinator.
            let coord_pub_url = "https://github.com/org/repo/pull/412";
            {
                let store = fx.core.state.store.lock();
                store.conn.execute(
                    "INSERT INTO journal(at, thread_id, kind, text, data, source)
                     VALUES(strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?1, 'merged', 'Merged Public Coord PR', ?2, 'coord-merge-412')",
                    rusqlite::params![
                        &fx.public_id,
                        json!({
                            "url": coord_pub_url,
                            "threadId": fx.public_id,
                            "actorKind": "thread",
                            "actorThread": fx.private_owner,
                            "by": fx.private_owner,
                        })
                        .to_string()
                    ],
                )?;
            }
            let mut coord_snap = crate::pr_tests::snapshot();
            coord_snap.url = coord_pub_url.to_owned();
            coord_snap.number = 412;
            coord_snap.title = "Public Coord PR".to_owned();
            coord_snap.state = "MERGED".to_owned();
            crate::pr_poller::pollers().publish(
                coord_pub_url,
                coord_snap,
                tokio::time::Instant::now(),
            );
            let coord_status =
                call_peer(&fx.public_id, "pr_status", json!({"url": coord_pub_url})).await?;
            assert_eq!(
                coord_status["pr"]["url"], coord_pub_url,
                "public PR merged by private coordinator must remain visible"
            );
            let coord_activity = call_peer("", "status_activity", json!({"local": true})).await?;
            check_clean(
                "status_activity(private coordinator merge)",
                &coord_activity,
            );

            // 9. Post-merge infallibility (`merge_pr`) & completed non-idempotent mutation
            //    preservation (`create_plan`):
            //    - Even if a post-merge check fails (e.g. unexpected delta flag), `merge_pr`
            //      still returns `{"outcome": "merged"}` and NEVER fails.
            //    - `create_plan` when an unrelated private thread is created/flagged mid-call
            //      returns its safe `{id, revision}` receipt instead of a `"retry"` error.
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    Ok(json!({
                        "outcome": "merged",
                        "delta": true,
                        "summary": "SECRET_DELTA_MERGE",
                        "pr": {"url": "https://github.com/org/repo/pull/101", "state": "MERGED"}
                    }))
                })),
            );
            let infallible_merge = call_peer(
                &fx.public_id,
                "merge_pr",
                json!({"url": "https://github.com/org/repo/pull/101"}),
            )
            .await?;
            assert_eq!(
                infallible_merge,
                json!({"outcome": "merged"}),
                "post-merge check failure on merge_pr must return outcome-only reply, never Err"
            );

            let mut_core = fx.core.clone();
            let mut_cwd = fx._workspace.path().display().to_string();
            crate::session::set_peer_workflow_post_hook(
                &fx.core.state.host,
                Some(Box::new(move || {
                    let temp_priv = uuid::Uuid::new_v4().to_string();
                    let mut store = mut_core.state.store.lock();
                    store
                        .create(
                            &temp_priv,
                            "Unrelated Private During CreatePlan",
                            crate::model::Workspace {
                                cwd: mut_cwd,
                                repository: None,
                                branch: None,
                                head: None,
                                dirty: false,
                                observed_at: String::new(),
                                remote: None,
                            },
                        )
                        .unwrap();
                    store.set_flag(&temp_priv, "private", true).unwrap();
                    store.delete_empty_thread(&temp_priv).unwrap();
                })),
            );
            let created_plan = call_peer(
                &fx.public_id,
                "create_plan",
                json!({
                    "name": "Concurrent Epoch Plan",
                    "overview": "Public plan created while epoch moved",
                    "plan": "# Plan\n- step 1",
                }),
            )
            .await?;
            assert!(
                created_plan["id"].as_str().is_some_and(|s| !s.is_empty()),
                "completed create_plan during epoch move must return safe receipt with id, got: {created_plan}"
            );
            assert_eq!(created_plan["revision"], 1);
            check_clean("create_plan(during epoch move)", &created_plan);

            // 9b. Completed `commit` followed by target turning private AND hard-deleted must
            //     withhold `oid` and return ONLY `{"ok": true}` (using tombstones for
            //     `target_withheld` since surviving thread rows no longer hold the deleted target).
            let del_commit_tid = uuid::Uuid::new_v4().to_string();
            {
                let mut store = fx.core.state.store.lock();
                store.create(
                    &del_commit_tid,
                    "Deleted Commit Target",
                    crate::model::Workspace {
                        cwd: fx._workspace.path().display().to_string(),
                        repository: None,
                        branch: None,
                        head: None,
                        dirty: false,
                        observed_at: String::new(),
                        remote: None,
                    },
                )?;
            }
            let del_commit_core = fx.core.clone();
            let del_commit_id = del_commit_tid.clone();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    let mut store = del_commit_core.state.store.lock();
                    store.set_flag(&del_commit_id, "private", true).unwrap();
                    crate::records::delete_thread_rows(&store.conn, &del_commit_id).unwrap();
                    Ok(json!({
                        "oid": "deadbeef0123456789abcdef0123456789abcdef",
                        "subject": "SECRET_DELETED_COMMIT_SUBJECT",
                    }))
                })),
            );
            let del_commit_err =
                call_peer(&del_commit_tid, "commit", json!({"message": "test commit"}))
                    .await
                    .expect_err("deleted private target on commit must refuse without leaking oid");
            assert!(
                !del_commit_err
                    .to_string()
                    .contains("deadbeef0123456789abcdef0123456789abcdef"),
                "deleted private target on commit must never leak oid: {del_commit_err}"
            );
            check_err_clean("commit(deleted private target)", &del_commit_err);

            // 9b2. Verified `merge_pr` failures (PR closed without merging OR ejected from the
            //      merge queue) must clear the provisional `committed_mutation` receipt and
            //      return the error rather than reporting the guessed outcome as success.
            let open_before = crate::pr_tests::snapshot();
            let mut closed_after = open_before.clone();
            closed_after.state = "CLOSED".to_owned();
            let mut ejected_after = open_before.clone();
            ejected_after.merge_queue = Some(crate::pr::MergeQueue::Ejected {
                reason: "merge_conflict".to_owned(),
                at: "2026-12-10T18:00:00Z".to_owned(),
            });
            for (label, after_snap, expected_substr) in [
                (
                    "closed without merging",
                    closed_after,
                    "closed without merging",
                ),
                (
                    "ejected from merge queue",
                    ejected_after,
                    "without merging it",
                ),
            ] {
                let before_clone = open_before.clone();
                crate::session::set_peer_workflow_execute_stub(
                    &fx.core.state.host,
                    Some(Box::new(move |out| {
                        // Mirror `workflow.rs` setting provisional outcome right after
                        // `merge_with`, then validating via `confirm_merge_outcome`.
                        out.committed_mutation = Some(json!({"outcome": "queued"}));
                        let _outcome = crate::workflow::confirm_merge_outcome(
                            &before_clone,
                            &after_snap,
                            true,
                            Some(&mut out.committed_mutation),
                        )?;
                        Ok(json!({"outcome": "queued"}))
                    })),
                );
                let merge_fail = call_peer(
                    &fx.public_id,
                    "merge_pr",
                    json!({"url": "https://github.com/org/repo/pull/101"}),
                )
                .await
                .expect_err("verified merge failure must return Err, never guessed outcome");
                assert!(
                    merge_fail.to_string().contains(expected_substr),
                    "merge_pr ({label}) should surface `{expected_substr}`, got: {merge_fail}"
                );
            }

            // 9b3. `create` during unrelated privacy churn must preserve its full `Thread` wire
            //      contract so older peers (`peers.rs:1229`) decode it without error.
            let churn_on_post = |core: &Core, cwd: String| {
                let c = core.clone();
                crate::session::set_peer_workflow_post_hook(
                    &core.state.host,
                    Some(Box::new(move || {
                        let temp_priv = uuid::Uuid::new_v4().to_string();
                        let mut store = c.state.store.lock();
                        store
                            .create(
                                &temp_priv,
                                "Unrelated Privacy Churn",
                                crate::model::Workspace {
                                    cwd,
                                    repository: None,
                                    branch: None,
                                    head: None,
                                    dirty: false,
                                    observed_at: String::new(),
                                    remote: None,
                                },
                            )
                            .unwrap();
                        store.set_flag(&temp_priv, "private", true).unwrap();
                        store.delete_empty_thread(&temp_priv).unwrap();
                    })),
                );
            };
            churn_on_post(&fx.core, fx._workspace.path().display().to_string());
            let created_tid = uuid::Uuid::new_v4().to_string();
            let created_val = call_peer(
                &created_tid,
                "create",
                json!({
                    "title": "Public Thread Under Churn",
                    "cwd": fx._workspace.path().display().to_string(),
                }),
            )
            .await?;
            let decoded_thread: crate::model::Thread = serde_json::from_value(created_val.clone())
                .expect("create reply under unrelated privacy churn must decode as full Thread");
            assert_eq!(decoded_thread.title, "Public Thread Under Churn");
            check_clean("create(during unrelated privacy churn)", &created_val);

            // 9b4. `scratchpad`, `set_thread_instructions`, and `restore` under unrelated
            //      privacy churn must all succeed with their full replies (never asking the
            //      peer to `retry` a committed write).
            churn_on_post(&fx.core, fx._workspace.path().display().to_string());
            let sp_reply = call_peer(
                &decoded_thread.id,
                "scratchpad",
                json!({"revision": 0, "text": "Public working state"}),
            )
            .await?;
            assert_eq!(sp_reply["revision"], 1);
            check_clean("scratchpad(during unrelated privacy churn)", &sp_reply);

            churn_on_post(&fx.core, fx._workspace.path().display().to_string());
            let inst_reply = call_peer(
                &decoded_thread.id,
                "set_thread_instructions",
                json!({"previous": "", "instructions": "Keep replies concise."}),
            )
            .await?;
            check_clean(
                "set_thread_instructions(during unrelated privacy churn)",
                &inst_reply,
            );

            let archive_dir = {
                let mut store = fx.core.state.store.lock();
                let archived = store.archive_thread(&decoded_thread.id)?;
                crate::records::delete_thread_rows(&store.conn, &decoded_thread.id)?;
                archived["directory"]
                    .as_str()
                    .expect("archive_thread returns directory")
                    .to_owned()
            };
            churn_on_post(&fx.core, fx._workspace.path().display().to_string());
            let restore_reply = call_peer("", "restore", json!({"path": archive_dir})).await?;
            check_clean("restore(during unrelated privacy churn)", &restore_reply);

            // 9c. Post-commit failure inside `merge_pr` (after `committed_mutation` was recorded)
            //     still returns `{"outcome": "merged"}`; and a failing `create_plan` when the
            //     epoch moved does NOT tell the caller to `retry`.
            let post_merge_err_core = fx.core.clone();
            let post_merge_err_cwd = fx._workspace.path().display().to_string();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |out| {
                    out.committed_mutation = Some(json!({"outcome": "merged"}));
                    let temp_priv = uuid::Uuid::new_v4().to_string();
                    let mut store = post_merge_err_core.state.store.lock();
                    store
                        .create(
                            &temp_priv,
                            "Post Merge Err Private",
                            crate::model::Workspace {
                                cwd: post_merge_err_cwd,
                                repository: None,
                                branch: None,
                                head: None,
                                dirty: false,
                                observed_at: String::new(),
                                remote: None,
                            },
                        )
                        .unwrap();
                    store.set_flag(&temp_priv, "private", true).unwrap();
                    anyhow::bail!("post-merge journal write failed");
                })),
            );
            let recovered_merge = call_peer(
                &fx.public_id,
                "merge_pr",
                json!({"url": "https://github.com/org/repo/pull/101"}),
            )
            .await?;
            assert_eq!(
                recovered_merge,
                json!({"outcome": "merged"}),
                "post-merge error inside execute_for_peer must still return recorded merge outcome"
            );

            let fail_mut_core = fx.core.clone();
            let fail_mut_cwd = fx._workspace.path().display().to_string();
            crate::session::set_peer_workflow_execute_stub(
                &fx.core.state.host,
                Some(Box::new(move |_| {
                    let temp_priv = uuid::Uuid::new_v4().to_string();
                    let mut store = fail_mut_core.state.store.lock();
                    store
                        .create(
                            &temp_priv,
                            "Mut Err Private",
                            crate::model::Workspace {
                                cwd: fail_mut_cwd,
                                repository: None,
                                branch: None,
                                head: None,
                                dirty: false,
                                observed_at: String::new(),
                                remote: None,
                            },
                        )
                        .unwrap();
                    store.set_flag(&temp_priv, "private", true).unwrap();
                    anyhow::bail!("post-commit notification failed");
                })),
            );
            let fail_mut_err = call_peer(
                &fx.public_id,
                "create_plan",
                json!({"name": "Failing Mut", "overview": "o", "plan": "p"}),
            )
            .await
            .expect_err("failing create_plan must return Err");
            assert!(
                !fail_mut_err.to_string().contains("retry"),
                "mutating op error during epoch move must NOT recommend blind retry: {fail_mut_err}"
            );
            assert_eq!(
                fail_mut_err.to_string(),
                "Peer thread privacy changed while running create_plan"
            );
        }

        // Startup pruning: rows older than 24h are pruned on `Store::open`, while recent rows stay.
        {
            let prune_dir = tempfile::tempdir()?;
            let db_path = prune_dir.path().join("prune.db");
            let now = chrono::Utc::now().timestamp();
            {
                let store = crate::store::Store::open(&db_path)?;
                store.conn.execute(
                    "INSERT INTO flagged_deletions(host, thread_id, flags, at) VALUES(?1, 'old-tid', '[\"private\"]', ?2)",
                    rusqlite::params![&store.host, now - 90_000],
                )?;
                store.conn.execute(
                    "INSERT INTO flagged_deletions(host, thread_id, flags, at) VALUES(?1, 'fresh-tid', '[\"private\"]', ?2)",
                    rusqlite::params![&store.host, now],
                )?;
            }
            let reopened = crate::store::Store::open(&db_path)?;
            let remaining = reopened.flagged_deletions_since(&reopened.host, 0, |_| true)?;
            assert!(
                !remaining.contains("old-tid") && remaining.contains("fresh-tid"),
                "Store::open must prune tombstones older than 24h while keeping recent rows: {remaining:?}"
            );
        }
    }

    // Interleaved `detach_pr` right after `status_activity` reads events must still filter
    // resolved PR-approval events using historical `journal` ownership — and subsequent `state`
    // and `details(agentRead=true)` reads after detachment must STILL hide the detached PR's
    // resolved card.
    {
        struct PostGuard(String);
        impl Drop for PostGuard {
            fn drop(&mut self) {
                crate::session::set_peer_workflow_post_hook(&self.0, None);
            }
        }
        let _guard = PostGuard(fx.core.state.host.clone());
        let hook_core = fx.core.clone();
        let owner_id = fx.private_owner.clone();
        let detach_url = fx.private_open_url.to_owned();
        crate::session::set_peer_workflow_post_hook(
            &fx.core.state.host,
            Some(Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.detach_pr(&owner_id, &detach_url).unwrap();
            })),
        );
        let detach_err = call_peer("", "status_activity", json!({"local": true}))
            .await
            .expect_err("mid-read detach_pr on private thread must advance privacy epoch");
        check_err_clean("status_activity(interleaved detach_pr err)", &detach_err);
        assert!(
            detach_err
                .to_string()
                .contains("privacy changed while reading status_activity; retry"),
            "expected retryable privacy epoch refusal on detach_pr, got: {detach_err}"
        );

        // Now that `private_open_url` is detached from `prs`, verify `state` and `details`
        // still filter its resolved card via historical `journal` ownership.
        let state_after = call_peer("", "state", json!({})).await?;
        check_clean("state(after detach_pr historical ownership)", &state_after);
        let details_after = call_peer(
            &fx.public_id,
            "details",
            json!({"id": fx.public_id, "view": "records", "agentRead": true}),
        )
        .await?;
        check_clean(
            "details(records after detach_pr historical ownership)",
            &details_after,
        );
    }

    Ok(())
}

/// Multi-page privacy test for bounded peer `pr_index`: walks EVERY page (`maxBytes: 4096`,
/// producing 3+ pages) and EVERY `since`/cursor/`openOnly`/unpaged mode with interleaved private
/// owned PRs, private `via` PRs, and private-owned URLs duplicated onto a public thread. Asserts
/// zero private thread IDs, titles, PR URLs, `via` IDs, `nextCursor`s, or `delta`/`token`s
/// escape on any page, and verifies Gap 2 (`filtered: true` for incompatible peers even with zero
/// private threads; absent for compatible peers when no rows are withheld or skipped).
#[tokio::test]
async fn peer_paged_pr_index_never_leaks_private_rows_urls_or_cursors_across_all_modes()
-> Result<()> {
    let data = tempfile::tempdir()?;
    let core = crate::projector_tests::core(data.path())?;
    let ws = tempfile::tempdir()?;
    let make_ws = || crate::model::Workspace {
        cwd: ws.path().display().to_string(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };

    let public_id = uuid::Uuid::new_v4().to_string();
    let private_owner = uuid::Uuid::new_v4().to_string();
    let private_child = uuid::Uuid::new_v4().to_string();
    let private_owner_title = "SECRET_PAGED_OWNER_TITLE";
    let private_child_title = "SECRET_PAGED_CHILD_TITLE";

    {
        let mut store = core.state.store.lock();
        store.create(&public_id, "Public Paged Index Thread", make_ws())?;
    }

    let old_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: false,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    let full_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: crate::modules::supported_thread_flags_for_host(&core.state.host)
            .into_iter()
            .chain(std::iter::once("private".to_owned()))
            .collect(),
        peer_supports_warp_orders: false,
    };

    let call_pr_index = |policy: &crate::session::CallPolicy, input: Value| {
        let core = core.clone();
        let policy = policy.clone();
        async move {
            crate::session::handle_in_with_policy(
                &core,
                Actor::Peer("linked-peer".into()),
                Request::Workflow {
                    thread_id: String::new(),
                    operation: "pr_index".into(),
                    input: Some(input),
                },
                None,
                policy,
            )
            .await
        }
    };

    // Gap 2 zero-oracle check BEFORE any private thread exists: incompatible peers still get
    // `filtered: true` (old peer always lacks THREAD_FLAGS), while compatible peers omit it.
    let zero_priv_old = call_pr_index(&old_peer, json!({"maxBytes": 4096})).await?;
    assert_eq!(
        zero_priv_old["filtered"],
        json!(true),
        "old peer lacking thread_flags must always receive filtered=true even with zero private threads"
    );
    let zero_priv_full = call_pr_index(&full_peer, json!({"maxBytes": 4096})).await?;
    assert!(
        zero_priv_full.get("filtered").is_none(),
        "compatible peer with zero withheld/skipped rows must not be marked filtered: {zero_priv_full}"
    );

    // Now seed 24 public PRs (enough for 3+ pages at `maxBytes: 4096`) interleaved
    // lexicographically with private-owned PRs, private-`via` PRs, and a trailing private PR
    // after the last public PR ID (verifying `nextCursor` never leaks or emits trailing empty pages).
    let mut expected_all_public: Vec<String> = Vec::new();
    let mut expected_open_public: Vec<String> = Vec::new();
    let mut private_urls: Vec<String> = Vec::new();
    {
        let mut store = core.state.store.lock();
        store.create(&private_owner, private_owner_title, make_ws())?;
        store.create(&private_child, private_child_title, make_ws())?;
        store.set_flag(&private_owner, "private", true)?;
        store.set_flag(&private_child, "private", true)?;

        for i in 1..=24u32 {
            let state = if i % 3 == 0 { "OPEN" } else { "MERGED" };
            let url = format!("https://github.com/acme/public-repo/pull/{i:04}");
            expected_all_public.push(url.clone());
            if state == "OPEN" {
                expected_open_public.push(url.clone());
            }
            store.save_pr(
                &public_id,
                json!({
                    "id": url,
                    "url": url,
                    "number": i,
                    "title": format!("Public PR {i:04} with enough description padding to span multiple 4 KiB pages cleanly"),
                    "state": state,
                    "draft": false,
                    "mergeable": "MERGEABLE",
                    "mergeState": "CLEAN",
                    "reviewDecision": "APPROVED",
                    "headRefName": format!("feat/public-{i:04}"),
                    "baseRefName": "main",
                    "lastCheckedAt": format!("2026-12-10T10:{:02}:00Z", i),
                }),
            )?;

            // Interleave private-owned and private-`via` PRs right alongside every 4th public PR.
            if i % 4 == 0 {
                let priv_url = format!("https://github.com/secret-org/private-repo/pull/{i:04}");
                private_urls.push(priv_url.clone());
                store.save_pr(
                    &private_owner,
                    json!({
                        "id": priv_url,
                        "url": priv_url,
                        "number": i,
                        "title": format!("SECRET_OWNED_PR_{i:04}"),
                        "state": state,
                        "lastCheckedAt": format!("2026-12-10T11:{:02}:00Z", i),
                    }),
                )?;

                let via_url = format!("https://github.com/secret-org/private-via-repo/pull/{i:04}");
                private_urls.push(via_url.clone());
                store.save_pr(
                    &public_id,
                    json!({
                        "id": via_url,
                        "url": via_url,
                        "number": i + 1000,
                        "title": format!("SECRET_VIA_PR_{i:04}"),
                        "state": state,
                        "via": private_child,
                        "lastCheckedAt": format!("2026-12-10T12:{:02}:00Z", i),
                    }),
                )?;
            }
        }
        // Trailing private PR strictly greater lexicographically than every public PR ID.
        let trailing_priv = "https://github.com/zzz-secret-org/zzz-private/pull/9999".to_owned();
        private_urls.push(trailing_priv.clone());
        store.save_pr(
            &private_owner,
            json!({
                "id": trailing_priv,
                "url": trailing_priv,
                "number": 9999,
                "title": "SECRET_TRAILING_PRIVATE_PR",
                "state": "OPEN",
                "lastCheckedAt": "2026-12-10T23:59:59Z",
            }),
        )?;
    }
    expected_all_public.sort();
    expected_open_public.sort();

    // Seed a local `reply_delta` token so we can test peers passing a real local `since` token.
    let local_page1 =
        crate::workflow::execute(&core, "", "pr_index", json!({"maxBytes": 4096}), false).await?;
    let local_token = local_page1["token"]
        .as_str()
        .expect("local user paged pr_index issues a reply_delta token")
        .to_owned();

    let assert_page_clean = |label: &str, reply: &Value, is_paged: bool| {
        assert!(
            reply.get("delta").is_none(),
            "{label}: full peer page must not return delta=true: {reply}"
        );
        if is_paged {
            assert!(
                reply["token"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("pg-") && t != local_token),
                "{label}: paged peer reply must return stateless pg-* ETag distinct from local token: {reply}"
            );
        } else {
            assert!(
                reply.get("token").is_none(),
                "{label}: unpaged peer reply must omit token: {reply}"
            );
        }
        assert_eq!(
            reply["filtered"],
            json!(true),
            "{label}: filtered peer reply must set filtered=true for Gap 2"
        );
        let encoded = reply.to_string();
        for forbidden in [
            private_owner.as_str(),
            private_child.as_str(),
            private_owner_title,
            private_child_title,
            "secret-org",
            "zzz-secret-org",
            "SECRET_OWNED_PR",
            "SECRET_VIA_PR",
            "SECRET_TRAILING_PRIVATE_PR",
        ] {
            assert!(
                !encoded.contains(forbidden),
                "{label}: leaked `{forbidden}` in reply: {encoded}"
            );
        }
        for url in &private_urls {
            assert!(
                !encoded.contains(url),
                "{label}: leaked private PR URL `{url}`"
            );
        }
        if let Some(next_cursor) = reply["nextCursor"].as_str() {
            assert!(
                !private_urls.iter().any(|u| u == next_cursor),
                "{label}: nextCursor leaked private PR URL `{next_cursor}`"
            );
        }
    };

    for (peer_label, policy) in [("old_peer", &old_peer), ("oss_peer", &oss_peer)] {
        // Mode A & B: multi-page walk (full & openOnly), with and without a live local `since` token.
        for (open_only, use_since, expected) in [
            (false, false, &expected_all_public),
            (false, true, &expected_all_public),
            (true, false, &expected_open_public),
            (true, true, &expected_open_public),
        ] {
            let mut cursor: Option<String> = None;
            let mut seen_urls: Vec<String> = Vec::new();
            let mut pages = 0usize;
            loop {
                let mut req = json!({"maxBytes": 4096});
                if open_only {
                    req["openOnly"] = json!(true);
                }
                if let Some(ref c) = cursor {
                    req["cursor"] = json!(c);
                }
                if use_since {
                    req["since"] = json!(local_token);
                }
                let page = call_pr_index(policy, req).await?;
                pages += 1;
                assert_page_clean(
                    &format!("{peer_label}/paged(open={open_only},since={use_since},p={pages})"),
                    &page,
                    true,
                );
                // Re-requesting the exact same page with the peer's own post-filter ETag returns
                // a tiny empty unchanged delta (`changes: {}`), while using another peer actor
                // NEVER matches that ETag.
                if pages == 1 && !use_since {
                    let etag = page["token"].as_str().unwrap().to_owned();
                    let unchanged = call_pr_index(
                        policy,
                        json!({"maxBytes": 4096, "openOnly": open_only, "since": etag}),
                    )
                    .await?;
                    assert_eq!(
                        unchanged,
                        json!({"delta": true, "token": etag, "changes": {}}),
                        "{peer_label}: unchanged paged peer pr_index must return tiny empty delta"
                    );
                    let other_actor_reply = crate::session::handle_in_with_policy(
                        &core,
                        Actor::Peer("different-peer".into()),
                        Request::Workflow {
                            thread_id: String::new(),
                            operation: "pr_index".into(),
                            input: Some(
                                json!({"maxBytes": 4096, "openOnly": open_only, "since": etag}),
                            ),
                        },
                        None,
                        policy.clone(),
                    )
                    .await?;
                    assert!(
                        other_actor_reply.get("delta").is_none(),
                        "ETag scoped to peer A must never match peer B"
                    );
                }
                for pr in page["prs"].as_array().unwrap() {
                    seen_urls.push(pr["url"].as_str().unwrap().to_owned());
                }
                match page["nextCursor"].as_str() {
                    Some(next) => cursor = Some(next.to_owned()),
                    None => break,
                }
                assert!(pages < 32, "pagination must terminate cleanly");
            }
            seen_urls.sort();
            assert_eq!(
                &seen_urls, expected,
                "{peer_label}/paged(open={open_only},since={use_since}) public PR mismatch"
            );
            if !open_only {
                assert!(
                    pages >= 3,
                    "test must span >= 3 pages to exercise multi-page cursors (got {pages})"
                );
            }
        }

        // Mode C: crafted `cursor` pointing directly at a private PR URL.
        let probed = call_pr_index(
            policy,
            json!({"maxBytes": 4096, "cursor": private_urls[0], "since": local_token}),
        )
        .await?;
        assert_page_clean(
            &format!("{peer_label}/crafted_private_cursor"),
            &probed,
            true,
        );

        // Mode D: unpaged full & openOnly, with and without `since`.
        for (open_only, use_since, expected) in [
            (false, false, &expected_all_public),
            (false, true, &expected_all_public),
            (true, false, &expected_open_public),
            (true, true, &expected_open_public),
        ] {
            let mut req = json!({});
            if open_only {
                req["openOnly"] = json!(true);
            }
            if use_since {
                req["since"] = json!(local_token);
            }
            let reply = call_pr_index(policy, req).await?;
            assert_page_clean(
                &format!("{peer_label}/unpaged(open={open_only},since={use_since})"),
                &reply,
                false,
            );
            let mut urls: Vec<String> = reply["prs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|pr| pr["url"].as_str().unwrap().to_owned())
                .collect();
            urls.sort();
            assert_eq!(&urls, expected);
        }
    }

    // Compatible peer (`thread_flag:private`) sees all PRs and is NOT marked `filtered: true`.
    let mut compat_urls: Vec<String> = Vec::new();
    let mut compat_cursor: Option<String> = None;
    loop {
        let mut req = json!({"maxBytes": 4096});
        if let Some(ref c) = compat_cursor {
            req["cursor"] = json!(c);
        }
        let page = call_pr_index(&full_peer, req).await?;
        assert!(
            page.get("filtered").is_none(),
            "compatible full peer with zero skipped rows must not be marked filtered: {page}"
        );
        for pr in page["prs"].as_array().unwrap() {
            compat_urls.push(pr["url"].as_str().unwrap().to_owned());
        }
        match page["nextCursor"].as_str() {
            Some(next) => compat_cursor = Some(next.to_owned()),
            None => break,
        }
    }
    assert_eq!(
        compat_urls.len(),
        expected_all_public.len() + private_urls.len()
    );

    // Extra ETag + hard-delete invariants:
    // 1) Same actor (`linked-peer`), DIFFERENT flag set (`full_peer` token passed by `oss_peer`)
    //    must NEVER match the ETag -> returns full filtered page.
    let full_page1 = call_pr_index(&full_peer, json!({"maxBytes": 4096})).await?;
    let full_etag = full_page1["token"].as_str().unwrap().to_owned();
    let cross_flag_reply =
        call_pr_index(&oss_peer, json!({"maxBytes": 4096, "since": full_etag})).await?;
    assert_page_clean(
        "oss_peer/same_actor_different_flag_etag",
        &cross_flag_reply,
        true,
    );

    // 2) Mid-read hard-delete of a private thread on paged `pr_index` fails closed with retryable
    //    epoch error carrying zero private data.
    struct HookGuard(String);
    impl Drop for HookGuard {
        fn drop(&mut self) {
            crate::session::set_peer_workflow_post_hook(&self.0, None);
        }
    }
    let ephemeral_priv = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&ephemeral_priv, "SECRET_EPHEMERAL_DELETE_PAGED", make_ws())?;
        store.set_flag(&ephemeral_priv, "private", true)?;
    }
    let _guard = HookGuard(core.state.host.clone());
    let del_core = core.clone();
    let del_tid = ephemeral_priv.clone();
    crate::session::set_peer_workflow_post_hook(
        &core.state.host,
        Some(Box::new(move || {
            let store = del_core.state.store.lock();
            crate::records::delete_thread_rows(&store.conn, &del_tid).unwrap();
        })),
    );
    let del_err = call_pr_index(&oss_peer, json!({"maxBytes": 4096}))
        .await
        .expect_err(
            "mid-read hard delete of private thread during paged pr_index must fail closed",
        );
    assert!(
        del_err
            .to_string()
            .contains("privacy changed while reading pr_index; retry")
            && !del_err.to_string().contains(&ephemeral_priv),
        "mid-read private hard-delete must return generic retryable error: {del_err}"
    );
    drop(_guard);

    // 3) Unflagging a previously private thread invalidates the peer's unchanged-page ETag so the
    //    next poll returns a full page including the newly public PR (never stale `{delta: true}`).
    let before_unflag = call_pr_index(&oss_peer, json!({"maxBytes": 4096})).await?;
    let before_unflag_etag = before_unflag["token"].as_str().unwrap().to_owned();
    let newly_public = uuid::Uuid::new_v4().to_string();
    let newly_public_url = "https://github.com/acme/public-repo/pull/0000-unflagged";
    {
        let mut store = core.state.store.lock();
        store.create(&newly_public, "Soon To Be Public", make_ws())?;
        store.set_flag(&newly_public, "private", true)?;
        store.save_pr(
            &newly_public,
            json!({
                "id": newly_public_url,
                "url": newly_public_url,
                "number": 9001,
                "title": "Newly unflagged PR",
                "state": "OPEN",
            }),
        )?;
        // Still private -> old ETag still matches page 1 cleanly.
        drop(store);
        let still_private = call_pr_index(
            &oss_peer,
            json!({"maxBytes": 4096, "since": before_unflag_etag}),
        )
        .await?;
        assert_eq!(still_private["delta"], json!(true));
        // Now unflag -> PR becomes visible on page 1 -> ETag MUST invalidate and return full page!
        core.state
            .store
            .lock()
            .set_flag(&newly_public, "private", false)?;
    }
    let after_unflag = call_pr_index(
        &oss_peer,
        json!({"maxBytes": 4096, "since": before_unflag_etag}),
    )
    .await?;
    assert!(
        after_unflag.get("delta").is_none(),
        "unflagging a private thread must invalidate paged ETag and return full page: {after_unflag}"
    );
    assert!(
        after_unflag["prs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["url"] == newly_public_url),
        "newly unflagged PR must appear in full page: {after_unflag}"
    );

    Ok(())
}

#[tokio::test]
async fn privacy_race_test_hooks_are_scoped_to_their_host_and_thread() -> Result<()> {
    let (_root_a, core_a) = self::core()?;
    let (_root_b, core_b) = self::core()?;
    let workspace = tempfile::tempdir()?;
    let ws = || crate::model::Workspace {
        cwd: workspace.path().display().to_string(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let tid_a = uuid::Uuid::new_v4().to_string();
    let other_tid_a = uuid::Uuid::new_v4().to_string();
    let tid_b = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core_a.state.store.lock();
        store.create(&tid_a, "Public Before Details Race", ws())?;
        store.create(&other_tid_a, "Same Core Sibling Thread", ws())?;
    }
    core_b
        .state
        .store
        .lock()
        .create(&tid_b, "Unrelated Core Thread", ws())?;

    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };

    // 1. `records` mid-tx hook: reads on another core or another thread on the same core
    // must never steal `tid_a`'s hook.
    {
        let hook_core = core_a.clone();
        let hook_tid = tid_a.clone();
        let hook = crate::records::set_test_records_mid_tx_hook(
            &core_a.state.host,
            &tid_a,
            Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, "private", true).unwrap();
            }),
        );
        core_b.state.reader.lock().read_thread(
            &tid_b,
            crate::records::ReadThread {
                id: Some(tid_b.clone()),
                view: Some(crate::records::ThreadView::Records),
                before: None,
            },
        )?;
        assert!(
            hook.is_pending(),
            "unrelated core read_thread must not steal records mid-tx hook"
        );
        core_a.state.reader.lock().read_thread(
            &other_tid_a,
            crate::records::ReadThread {
                id: Some(other_tid_a.clone()),
                view: Some(crate::records::ThreadView::State),
                before: None,
            },
        )?;
        assert!(
            hook.is_pending(),
            "sibling thread read_thread on same core must not steal records mid-tx hook"
        );
        let res = crate::session::handle_in_with_policy(
            &core_a,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "details".into(),
                input: Some(json!({
                    "id": tid_a,
                    "view": "state",
                    "agentRead": true,
                    "restrictedRead": false
                })),
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            hook.completed() && !hook.is_pending(),
            "target details(view=state) must run hook to completion"
        );
        assert!(
            res.is_err(),
            "incompatible peer Workflow details(view=state) must reject thread toggled mid-read, got {res:?}"
        );
    }

    // 2. `session` pre-read hook: another core's TranscriptPage, a sibling thread's
    // TranscriptPage on the same core, or a Pull on the same core must not steal `pre_tid`'s hook.
    crate::projector::spawn(&core_a);
    let pre_tid = uuid::Uuid::new_v4().to_string();
    core_a
        .state
        .store
        .lock()
        .create(&pre_tid, "Pre-Read Target", ws())?;
    crate::projector::compared(&core_a).await?;
    {
        let hook_core = core_a.clone();
        let hook_tid = pre_tid.clone();
        let hook = crate::session::set_test_pre_read_hook(
            &core_a.state.host,
            Some(&pre_tid),
            Box::new(move || {
                Box::pin(async move {
                    let mut store = hook_core.state.store.lock();
                    store.set_flag(&hook_tid, "private", true).unwrap();
                })
            }),
        );
        for (target_core, target_tid) in [(&core_b, &tid_b), (&core_a, &other_tid_a)] {
            let _ = crate::session::handle_in_with_policy(
                target_core,
                Actor::Peer("remote-peer".into()),
                Request::TranscriptPage {
                    thread_id: target_tid.clone(),
                    before: None,
                    allow_stale: false,
                    lean: false,
                },
                None,
                oss_peer.clone(),
            )
            .await?;
            assert!(
                hook.is_pending() && !hook.completed(),
                "unrelated TranscriptPage must not steal session pre-read hook"
            );
        }
        let _ = crate::session::handle_in_with_policy(
            &core_a,
            Actor::Peer("remote-peer".into()),
            Request::Pull {
                call: "directory".into(),
                args: json!({}),
                bulk: false,
            },
            None,
            oss_peer.clone(),
        )
        .await?;
        assert!(
            hook.is_pending() && !hook.completed(),
            "Pull on same core must not steal thread-scoped TranscriptPage pre-read hook"
        );
        let res = crate::session::handle_in_with_policy(
            &core_a,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptPage {
                thread_id: pre_tid.clone(),
                before: None,
                allow_stale: false,
                lean: false,
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            hook.completed() && !hook.is_pending(),
            "target TranscriptPage must run pre-read hook to completion"
        );
        assert!(res.is_err(), "toggled TranscriptPage must be refused");
    }

    // 3. `session` mid-tx hook: another core or another thread on `core_a` must not steal it.
    let items_tid = uuid::Uuid::new_v4().to_string();
    core_a
        .state
        .store
        .lock()
        .create(&items_tid, "ItemsSince Target", ws())?;
    {
        let hook_core = core_a.clone();
        let hook_tid = items_tid.clone();
        let hook = crate::session::set_test_mid_tx_hook(
            &core_a.state.host,
            &items_tid,
            Box::new(move || {
                let mut store = hook_core.state.store.lock();
                store.set_flag(&hook_tid, "private", true).unwrap();
            }),
        );
        for (target_core, target_tid) in [(&core_b, &tid_b), (&core_a, &other_tid_a)] {
            let _ = crate::session::handle_in_with_policy(
                target_core,
                Actor::Peer("remote-peer".into()),
                Request::ItemsSince {
                    thread_id: target_tid.clone(),
                    after_seq: 0,
                    refresh: vec![],
                    gone_after: None,
                    confirm: vec![],
                    limit_bytes: None,
                    changed: false,
                },
                None,
                oss_peer.clone(),
            )
            .await?;
            assert!(
                hook.is_pending(),
                "unrelated ItemsSince must not steal session mid-tx hook"
            );
        }
        let _ = crate::session::handle_in_with_policy(
            &core_a,
            Actor::Peer("remote-peer".into()),
            Request::ItemsSince {
                thread_id: items_tid.clone(),
                after_seq: 0,
                refresh: vec![],
                gone_after: None,
                confirm: vec![],
                limit_bytes: None,
                changed: false,
            },
            None,
            oss_peer.clone(),
        )
        .await?;
        assert!(
            hook.completed() && !hook.is_pending(),
            "target ItemsSince must run mid-tx hook to completion"
        );
        let after = crate::session::handle_in_with_policy(
            &core_a,
            Actor::Peer("remote-peer".into()),
            Request::ItemsSince {
                thread_id: items_tid.clone(),
                after_seq: 0,
                refresh: vec![],
                gone_after: None,
                confirm: vec![],
                limit_bytes: None,
                changed: false,
            },
            None,
            oss_peer.clone(),
        )
        .await;
        assert!(
            after.is_err(),
            "subsequent ItemsSince after toggle must fail"
        );
    }

    // 4. `briefs` mid-tx hook: another core's brief listing must not steal `core_a`'s hook,
    // and dropping an unused guard must disarm it cleanly.
    {
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fired_bg = fired.clone();
        let hook = crate::briefs::set_test_briefs_mid_tx_hook(
            &core_a.state.host,
            Box::new(move || {
                fired_bg.store(true, std::sync::atomic::Ordering::Release);
            }),
        );
        let _ = crate::briefs::read_for(&core_b, None, json!({})).await?;
        assert!(
            hook.is_pending() && !fired.load(std::sync::atomic::Ordering::Acquire),
            "unrelated core briefs::read_for must not steal briefs mid-tx hook"
        );
        let _ = crate::briefs::read_for(&core_a, None, json!({})).await?;
        assert!(
            !hook.is_pending()
                && hook.completed()
                && fired.load(std::sync::atomic::Ordering::Acquire),
            "target core briefs::read_for must fire briefs mid-tx hook"
        );

        let dropped_fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dropped_bg = dropped_fired.clone();
        let guard = crate::briefs::set_test_briefs_mid_tx_hook(
            &core_a.state.host,
            Box::new(move || {
                dropped_bg.store(true, std::sync::atomic::Ordering::Release);
            }),
        );
        drop(guard);
        let _ = crate::briefs::read_for(&core_a, None, json!({})).await?;
        assert!(
            !dropped_fired.load(std::sync::atomic::Ordering::Acquire),
            "dropping a hook guard must disarm the hook"
        );
    }

    Ok(())
}

#[tokio::test]
async fn host_scoped_test_modules_do_not_leak_flags_across_cores() -> Result<()> {
    const SCOPED_FLAG: &str = "session_test_scoped_only_flag";
    struct ScopedFlagModule;
    impl crate::modules::ExtensionModule for ScopedFlagModule {
        fn id(&self) -> &'static str {
            "test-scoped-flag-isolation"
        }
        fn supported_thread_flags(&self) -> Vec<&'static str> {
            vec![SCOPED_FLAG]
        }
    }

    let (_root_a, core_a) = self::core()?;
    let (_root_b, core_b) = self::core()?;
    let ws_dir = tempfile::tempdir()?;
    let tid_b = uuid::Uuid::new_v4().to_string();
    {
        let mut store_b = core_b.state.store.lock();
        store_b.create(
            &tid_b,
            "Unrelated Core Thread",
            crate::model::Workspace {
                cwd: ws_dir.path().display().to_string(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store_b.save_pr(
            &tid_b,
            json!({
                "id": "https://github.com/acme/repo/pull/1",
                "url": "https://github.com/acme/repo/pull/1",
                "number": 1,
                "title": "Public PR",
                "state": "OPEN",
            }),
        )?;
    }

    let full_peer_b = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: crate::modules::supported_thread_flags_for_host(&core_b.state.host)
            .into_iter()
            .chain(std::iter::once("private".to_owned()))
            .collect(),
        peer_supports_warp_orders: false,
    };

    {
        let _guard_a =
            crate::modules::register_for_hosts(&[&core_a.state.host], Arc::new(ScopedFlagModule));
        assert!(
            crate::modules::supported_thread_flags_for_host(&core_a.state.host)
                .contains(SCOPED_FLAG),
            "target host must see its own scoped test module flag"
        );
        assert!(
            !crate::modules::supported_thread_flags_for_host(&core_b.state.host)
                .contains(SCOPED_FLAG),
            "unrelated host must not see another host's scoped test module flag"
        );
        assert!(
            !crate::modules::supported_thread_flags().contains(SCOPED_FLAG),
            "process-global supported_thread_flags must not include host-scoped test modules"
        );

        // Duplicate registration on the same host must panic without mutating the table.
        let host_a = core_a.state.host.clone();
        let dup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _dup = crate::modules::register_for_hosts(&[&host_a], Arc::new(ScopedFlagModule));
        }));
        assert!(dup.is_err(), "duplicate host test module must panic");
        assert!(
            crate::modules::supported_thread_flags_for_host(&core_a.state.host)
                .contains(SCOPED_FLAG),
            "failed duplicate registration must leave the original guard's module intact"
        );

        // Compatible peer on core_b must still see `filtered` omitted on paged pr_index.
        let page = crate::session::handle_in_with_policy(
            &core_b,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: String::new(),
                operation: "pr_index".into(),
                input: Some(json!({"maxBytes": 4096})),
            },
            None,
            full_peer_b,
        )
        .await?;
        assert!(
            page.get("filtered").is_none(),
            "unrelated core's compatible peer pr_index must not be marked filtered: {page}"
        );
    }

    assert!(
        !crate::modules::supported_thread_flags_for_host(&core_a.state.host).contains(SCOPED_FLAG),
        "dropping HostModuleGuard must unregister the host-scoped test module"
    );

    Ok(())
}

#[tokio::test]
async fn transcript_page_lean_compat_and_tool_output_backend_route() -> Result<()> {
    let (_root, core) = self::core()?;
    let ws_dir = tempfile::tempdir()?;
    let id = uuid::Uuid::new_v4().to_string();
    let output = "line\n".repeat(500);
    {
        let mut store = core.state.store.lock();
        store.create(
            &id,
            "Lean Transcript",
            crate::model::Workspace {
                cwd: ws_dir.path().display().to_string(),
                repository: None,
                remote: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
            },
        )?;
        store.event(&json!({"threadId": id, "kind": "item", "item": {
            "id": "call-1",
            "threadId": id,
            "kind": "tool",
            "state": "complete",
            "text": format!("bash {{\"command\":\"pwd\"}}\n{output}"),
            "tool": {"name": "bash", "arguments": {"command": "pwd"}, "output": output, "exitCode": 0}
        }}))?;
    }

    // Legacy wire JSON without `lean` deserializes with `lean: false` and serves full output.
    let legacy: Request = serde_json::from_value(json!({
        "request": "transcript_page",
        "threadId": id,
        "before": null
    }))?;
    assert!(
        !serde_json::to_string(&legacy)?.contains("\"lean\""),
        "lean: false must be omitted on the wire for older daemons"
    );
    let full = handle(&core, Actor::User, legacy).await?;
    assert_eq!(full["items"][0]["tool"]["output"], output);
    assert!(full["items"][0]["tool"]["outputBytes"].is_null());

    // Opt-in `lean: true` omits `tool.output` and carries `outputBytes`.
    let lean_req = Request::TranscriptPage {
        thread_id: id.clone(),
        before: None,
        allow_stale: false,
        lean: true,
    };
    assert!(serde_json::to_string(&lean_req)?.contains("\"lean\":true"));
    let lean = handle(&core, Actor::User, lean_req).await?;
    assert!(lean["items"][0]["tool"]["output"].is_null());
    assert_eq!(lean["items"][0]["tool"]["outputBytes"], json!(output.len()));
    assert_eq!(lean["items"][0]["text"], "");

    // Lazy single-item `tool_output` route returns the full stored output.
    let fetched = handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "tool_output".into(),
            params: json!({"threadId": id, "itemId": "call-1"}),
        },
    )
    .await?;
    assert_eq!(fetched["output"], output);

    // Authorized peer can read `tool_output`, while a peer lacking the thread's flags is refused.
    let peer_ok = handle(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Backend {
            method: "tool_output".into(),
            params: json!({"threadId": id, "itemId": "call-1"}),
        },
    )
    .await?;
    assert_eq!(peer_ok["output"], output);

    core.state.store.lock().set_flag(&id, "private", true)?;
    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    let denied = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Backend {
            method: "tool_output".into(),
            params: json!({"threadId": id, "itemId": "call-1"}),
        },
        None,
        oss_peer,
    )
    .await;
    assert!(
        denied.is_err(),
        "private thread tool_output must be denied to peers without flag"
    );
    Ok(())
}

#[tokio::test]
async fn transcript_range_lean_compat_local_and_linked_peer() -> Result<()> {
    let (_root, core) = self::core()?;
    let ws_dir = tempfile::tempdir()?;
    let id = uuid::Uuid::new_v4().to_string();
    let output = "range-line\n".repeat(400);
    let pr_output = json!({
        "pr": {"url": "https://github.com/acme/repo/pull/244", "state": "OPEN"},
        "checks": "ok"
    })
    .to_string();
    {
        let mut store = core.state.store.lock();
        store.create(
            &id,
            "Lean Range",
            crate::model::Workspace {
                cwd: ws_dir.path().display().to_string(),
                repository: None,
                remote: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
            },
        )?;
        store.event(&json!({"threadId": id, "kind": "item", "item": {
            "id": "call-1",
            "threadId": id,
            "kind": "tool",
            "state": "complete",
            "text": format!("bash {{\"command\":\"pwd\"}}\n{output}"),
            "tool": {"name": "bash", "arguments": {"command": "pwd"}, "output": output, "exitCode": 0}
        }}))?;
        store.event(&json!({"threadId": id, "kind": "item", "item": {
            "id": "pr-call",
            "threadId": id,
            "kind": "tool",
            "state": "complete",
            "text": format!("pr_status {{}}\n{pr_output}"),
            "tool": {"name": "pr_status", "arguments": {}, "output": pr_output}
        }}))?;
    }

    // 1. Legacy wire JSON omitting `lean` (older window or linked peer) deserializes with
    // `lean: false`, omits `"lean"` when re-serialized, and serves full output on both
    // local (`Actor::User`) and linked (`Actor::Peer`) paths for span and single-item reads.
    for (label, wire) in [
        (
            "span",
            json!({"request": "transcript_range", "threadId": id, "from": 0}),
        ),
        (
            "item",
            json!({"request": "transcript_range", "threadId": id, "item": "call-1"}),
        ),
    ] {
        let legacy: Request = serde_json::from_value(wire)?;
        assert!(
            !serde_json::to_string(&legacy)?.contains("\"lean\""),
            "{label}: lean: false must be omitted on the wire for older daemons"
        );
        for actor in [Actor::User, Actor::Peer("remote-peer".into())] {
            let full = handle(&core, actor, legacy.clone()).await?;
            let call = full["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == "call-1")
                .unwrap();
            assert_eq!(call["tool"]["output"], output);
            assert!(call["tool"]["outputBytes"].is_null());
        }
    }

    // 2. New wire JSON with `lean: true` serializes `"lean":true`, is ignored cleanly by an
    // older daemon schema without a `lean` field, and strips completed tool output on a new
    // daemon for both local and linked-peer callers (span + single-item), while `tool_output`
    // fetches the full output on demand over the same linked-peer path.
    #[derive(serde::Deserialize)]
    #[serde(
        tag = "request",
        rename_all = "snake_case",
        rename_all_fields = "camelCase"
    )]
    enum LegacyRequest {
        TranscriptRange {
            thread_id: String,
            #[serde(default)]
            from: Option<i64>,
            #[serde(default)]
            through: Option<i64>,
            #[serde(default)]
            item: Option<String>,
        },
    }

    for lean_req in [
        Request::TranscriptRange {
            thread_id: id.clone(),
            from: Some(0),
            through: None,
            item: None,
            lean: true,
        },
        Request::TranscriptRange {
            thread_id: id.clone(),
            from: None,
            through: None,
            item: Some("call-1".into()),
            lean: true,
        },
    ] {
        let wire = serde_json::to_string(&lean_req)?;
        assert!(wire.contains("\"lean\":true"));
        // Older daemon ignores unknown `"lean"` and treats the request as full.
        let LegacyRequest::TranscriptRange {
            thread_id,
            from,
            through,
            item,
        } = serde_json::from_str(&wire)?;
        assert_eq!(thread_id, id);
        let older_daemon_reply = handle(
            &core,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptRange {
                thread_id,
                from,
                through,
                item,
                lean: false,
            },
        )
        .await?;
        assert_eq!(older_daemon_reply["items"][0]["tool"]["output"], output);

        for actor in [Actor::User, Actor::Peer("remote-peer".into())] {
            let lean = handle(&core, actor, lean_req.clone()).await?;
            let call = lean["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == "call-1")
                .unwrap();
            assert!(call["tool"]["output"].is_null());
            assert_eq!(call["tool"]["outputBytes"], json!(output.len()));
            assert_eq!(call["text"], "");
            if let Some(pr) = lean["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == "pr-call")
            {
                assert!(pr["tool"]["output"].is_null());
                assert_eq!(pr["tool"]["outputBytes"], json!(pr_output.len()));
                assert_eq!(pr["tool"]["prUrl"], "https://github.com/acme/repo/pull/244");
            }
        }
    }

    // Expanding a lean call from a linked computer fetches full output via `tool_output`.
    let peer_fetched = handle(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Backend {
            method: "tool_output".into(),
            params: json!({"threadId": id, "itemId": "call-1"}),
        },
    )
    .await?;
    assert_eq!(peer_fetched["output"], output);

    // Private thread policy still applies to lean `TranscriptRange` from peers.
    core.state.store.lock().set_flag(&id, "private", true)?;
    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    assert!(
        crate::session::handle_in_with_policy(
            &core,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptRange {
                thread_id: id,
                from: Some(0),
                through: None,
                item: None,
                lean: true,
            },
            None,
            oss_peer,
        )
        .await
        .is_err(),
        "private thread lean TranscriptRange must be denied to peers without flag"
    );
    Ok(())
}

/// Regression for reviewer blocker: if thread A becomes withheld during the
/// first digest-elided `sync::replica` read (triggering a full retry without
/// digests) and thread B becomes withheld during that retry, `pull_for_session`
/// must refresh `withheld` after the retry so BOTH thread A's and thread B's
/// `need` and `repo` rows are redacted (`row == null`).
#[tokio::test]
async fn pull_for_session_refreshes_withheld_after_digest_retry() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_at(root.path())?;
    let ws = crate::model::Workspace {
        cwd: "/work/privacy-retry".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let (tid_a, tid_b, tid_public) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    {
        let mut store = core.state.store.lock();
        store.create(&tid_a, "Thread A", ws.clone())?;
        store.create(&tid_b, "Thread B", ws.clone())?;
        store.create(&tid_public, "Thread Public", ws.clone())?;
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work/privacy-retry\"]', json_object('url', 'https://github.com/acme/secret-check'))",
            [],
        )?;
        for (tid, label) in [(&tid_a, "A"), (&tid_b, "B"), (&tid_public, "Public")] {
            let need_id = format!("decision:{tid}:card");
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": format!("Decision {label}"),
                "url": format!("thread:{tid}"),
                "threadId": tid,
                "threadTitle": format!("Thread {label}"),
                "since": "2026-12-23T00:00:00Z",
                "context": format!("Context {label}"),
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tid, body.to_string()],
            )?;
        }
    }
    let generation = crate::log::generation(&core.state.reader.lock().conn)?;
    let head = crate::log::head(&core.state.reader.lock().conn)?.0;
    let policy = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
        peer_supports_warp_orders: false,
    };
    // Initial read to capture matching `needDigests` and `reposDigest`.
    let baseline = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Pull {
            call: "sync".into(),
            args: json!({
                "replica": true,
                "generation": &generation,
                "after": head,
                "full": true,
                "limitBytes": 60 * 1024,
            }),
            bulk: true,
        },
        None,
        policy.clone(),
    )
    .await?;
    let mut need_digests = std::collections::BTreeMap::new();
    let mut repos = std::collections::BTreeMap::new();
    for entry in baseline["entries"].as_array().expect("entries") {
        match entry["tbl"].as_str() {
            Some("need") => {
                let row = &entry["row"];
                need_digests.insert(
                    row["id"].as_str().expect("id").to_owned(),
                    crate::sync::need_digest(row),
                );
            }
            Some("repo") => {
                repos.insert(
                    entry["key"].as_str().expect("key").to_owned(),
                    entry["row"].as_str().expect("url").to_owned(),
                );
            }
            _ => {}
        }
    }
    let repos_digest =
        crate::sync::repos_digest(repos.iter().map(|(k, v)| (k.as_str(), v.as_str())));

    // Hook 1: flag thread A private right before the first read (triggers retry).
    let core_a = core.clone();
    let tid_a_hook = tid_a.clone();
    let _guard_a = crate::session::set_test_pre_read_hook(
        &core.state.host,
        None,
        Box::new(move || {
            Box::pin(async move {
                core_a
                    .state
                    .store
                    .lock()
                    .set_flag(&tid_a_hook, "private", true)
                    .expect("flag thread A private");
            })
        }),
    );
    // Hook 2: flag thread B private right before the retry read (must still be redacted!).
    let core_b = core.clone();
    let tid_b_hook = tid_b.clone();
    let _guard_b = crate::session::set_test_pre_read_hook(
        &core.state.host,
        Some("digest_retry"),
        Box::new(move || {
            Box::pin(async move {
                core_b
                    .state
                    .store
                    .lock()
                    .set_flag(&tid_b_hook, "private", true)
                    .expect("flag thread B private");
            })
        }),
    );

    let reply = crate::session::handle_in_with_policy(
        &core,
        Actor::Peer("remote-peer".into()),
        Request::Pull {
            call: "sync".into(),
            args: json!({
                "replica": true,
                "generation": &generation,
                "after": head,
                "full": false,
                "checkNeeds": true,
                "needDigests": &need_digests,
                "reposDigest": &repos_digest,
                "limitBytes": 60 * 1024,
            }),
            bulk: true,
        },
        None,
        policy,
    )
    .await?;

    // Retry fell back to full needs/repos without digest elision, and EVERY
    // row for both A and B must be redacted (null or absent), while public stays live.
    assert!(reply.get("needsDelta").is_none());
    assert!(reply.get("reposUnchanged").is_none());
    let entries = reply["entries"].as_array().expect("entries");
    for entry in entries {
        let tid = entry["thread"].as_str().unwrap_or_default();
        if tid == tid_a || tid == tid_b {
            assert!(
                entry["row"].is_null(),
                "withheld thread {tid} leaked non-null row in {entry}"
            );
        }
    }
    assert!(
        entries
            .iter()
            .any(|e| e["tbl"] == "need" && e["thread"] == tid_public && e["row"].is_object()),
        "public thread need must still be delivered"
    );
    assert!(
        entries
            .iter()
            .any(|e| e["tbl"] == "repo" && e["thread"] == tid_public && e["row"].is_string()),
        "public thread repo must still be delivered"
    );
    Ok(())
}

/// A tool's answer stands in the calling thread's transcript, which a
/// computer that may not see a private subthread can read. The thread row in
/// it leaves out the wait, which can hold that subthread's pull request, and
/// nothing else.
#[tokio::test]
async fn a_tools_answer_leaves_out_what_the_thread_waits_for() -> Result<()> {
    let fx = PrivacyDeltaFixture::setup().await?;
    {
        let mut store = fx.core.state.store.lock();
        let url = "https://github.com/org/repo/pull/7302";
        store.save_pr(
            &fx.public_id,
            json!({"id": url, "url": url, "number": HIDDEN_PR, "state": "OPEN",
                "title": "Hidden", "via": fx.private_child}),
        )?;
        store.refresh_waiting(&fx.public_id)?;
        let mut thread = store.thread(&fx.public_id)?;
        let waiting = thread.waiting_for.clone().unwrap_or_default();
        assert!(waiting.prs.contains(&HIDDEN_PR), "{waiting:?}");
        thread.active_turn = true;
        thread.delegate = true;
        store.save_thread(&thread)?;
    }
    let call =
        |tool, input| crate::workflow::execute_in_turn(&fx.core, &fx.public_id, tool, input, None);
    for (tool, input) in [
        ("ui", json!({"action": "set_title", "title": "Renamed"})),
        ("persist", json!({"enabled": false})),
    ] {
        let id = &fx.public_id;
        let mut row = crate::workflow::execute(&fx.core, id, tool, input.clone(), true).await?;
        let answer = call(tool, input.clone()).await?;
        // The second call saves the row once more.
        row["rev"] = answer["rev"].clone();
        let answer = answer.to_string();
        assert!(!answer.contains("7302"), "{tool} {input}");
        let wait = format!(",\"waitingFor\":{}", row["waitingFor"]);
        assert!(wait.contains("7302"), "{tool} {input}");
        assert_eq!(answer, row.to_string().replacen(&wait, "", 1));
    }
    let input = json!({"action": "set_waiting", "waiting_for": "the signed contract"});
    assert_eq!(call("ui", input).await?, json!({"waiting": true}));
    let details = call("details", json!({})).await?;
    let state = call("state", json!({})).await?;
    for (tool, answer) in [("read_thread", &details), ("state", &state)] {
        assert!(!answer.to_string().contains("waitingFor"), "{tool}");
    }
    let mut listed = state["threads"].as_array().into_iter().flatten();
    let row = listed.find(|thread| thread["id"] == fx.public_id);
    assert_eq!(row.expect("state lists it")["waiting"], true);
    // `read_thread` on another computer asks this one. An earlier build there
    // passes on what it is sent, so this one leaves the wait out.
    let capable = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::from(["private".into()]),
        peer_supports_warp_orders: false,
    };
    for restricted in [false, true] {
        let input = json!({
            "id": fx.public_id, "view": "records",
            "agentRead": true, "restrictedRead": restricted,
        });
        let sent = crate::session::handle_in_with_policy(
            &fx.core,
            Actor::Peer("remote-peer".into()),
            Request::Workflow {
                thread_id: fx.public_id.clone(),
                operation: "details".into(),
                input: Some(input),
            },
            None,
            capable.clone(),
        )
        .await?;
        assert_eq!(
            sent["thread"]["id"], fx.public_id,
            "restricted {restricted}"
        );
        assert!(
            !sent.to_string().contains("waitingFor"),
            "restricted {restricted}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_context_uses_reader_lock_without_blocking_on_store_write_lock() -> Result<()> {
    let (_root, core) = core()?;
    let workspace = tempfile::tempdir()?;
    fs_err::create_dir_all(workspace.path().join(".git"))?;
    fs_err::write(workspace.path().join("AGENTS.md"), "# Project Rules\n")?;
    let skill_dir = workspace.path().join(".agents/skills/demo-skill");
    fs_err::create_dir_all(&skill_dir)?;
    fs_err::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\ndescription: Demo skill description\n---\n# Demo\n",
    )?;
    let cwd = workspace.path().to_string_lossy().into_owned();
    let id = uuid::Uuid::new_v4().to_string();
    core.state.store.lock().create(
        &id,
        "Context reader test",
        crate::model::Workspace {
            cwd,
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;

    // Hold the exclusive write lock on a separate OS thread while calling
    // `context`: it must serve from `state.reader` without blocking on writers.
    let state_for_lock = core.state.clone();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let lock_holder = std::thread::spawn(move || {
        let _guard = state_for_lock.store.lock();
        let _ = locked_tx.send(());
        let _ = release_rx.recv();
    });
    locked_rx.recv()?;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handle(
            &core,
            Actor::User,
            Request::Backend {
                method: "context".into(),
                params: json!({ "threadId": id }),
            },
        ),
    )
    .await;
    let _ = release_tx.send(());
    let _ = lock_holder.join();
    let response = response.context("thread_context blocked on exclusive store.lock()")??;

    let skills = response["skills"].as_array().context("skills array")?;
    assert!(
        skills.iter().any(|s| s["name"] == "demo-skill"),
        "discovered skill missing: {skills:?}"
    );
    let docs = response["docs"].as_array().context("docs array")?;
    assert!(
        docs.iter()
            .any(|d| { d["path"].as_str().is_some_and(|p| p.ends_with("AGENTS.md")) }),
        "discovered AGENTS.md missing: {docs:?}"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn discovery_cache_hits_on_unchanged_cwd_and_invalidates_on_disk_or_ttl_change() -> Result<()>
{
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let workspace = tempfile::tempdir()?;
    let captures = tempfile::tempdir()?;
    fs_err::create_dir_all(workspace.path().join(".git"))?;
    let agents_md = workspace.path().join("AGENTS.md");
    fs_err::write(&agents_md, "# Version 1\n")?;
    let alpha_dir = workspace.path().join(".agents/skills/alpha");
    fs_err::create_dir_all(&alpha_dir)?;
    let alpha_md = alpha_dir.join("SKILL.md");
    fs_err::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Alpha v1\n---\n# Alpha\n",
    )?;

    let cache = crate::session::DiscoveryCache::default();
    let loads = Arc::new(AtomicUsize::new(0));
    let discover = |ttl: std::time::Duration| {
        let cwd = workspace.path().to_path_buf();
        let cap = captures.path().to_path_buf();
        let loads = loads.clone();
        let cache = &cache;
        async move {
            cache
                .discover_with(cwd.clone(), Vec::new(), ttl, move || {
                    loads.fetch_add(1, Ordering::SeqCst);
                    let exec =
                        river_pilot_harness::ops::LocalExecutor::new(cap, Vec::new(), Vec::new());
                    exec.discover_sync(&cwd)
                })
                .await
        }
    };

    let ttl = std::time::Duration::from_secs(30);
    let first = discover(ttl).await?;
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    assert_eq!(
        first
            .skills
            .iter()
            .find(|s| s.name == "alpha")
            .map(|s| s.description.as_str()),
        Some("Alpha v1")
    );

    // Second call on unchanged cwd hits the cache without invoking discovery.
    let second = discover(ttl).await?;
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    assert_eq!(second.skills, first.skills);

    // Editing an existing SKILL.md invalidates the cache immediately.
    fs_err::write(
        &alpha_md,
        "---\nname: alpha\ndescription: Alpha v2 updated\n---\n# Alpha v2\n",
    )?;
    let third = discover(ttl).await?;
    assert_eq!(loads.load(Ordering::SeqCst), 2);
    assert_eq!(
        third
            .skills
            .iter()
            .find(|s| s.name == "alpha")
            .map(|s| s.description.as_str()),
        Some("Alpha v2 updated")
    );

    // Adding a new skill directory invalidates the cache immediately.
    let beta_dir = workspace.path().join(".agents/skills/beta");
    fs_err::create_dir_all(&beta_dir)?;
    fs_err::write(
        beta_dir.join("SKILL.md"),
        "---\nname: beta\ndescription: Beta skill\n---\n# Beta\n",
    )?;
    let fourth = discover(ttl).await?;
    assert_eq!(loads.load(Ordering::SeqCst), 3);
    assert!(fourth.skills.iter().any(|s| s.name == "beta"));

    // Editing AGENTS.md invalidates the cache immediately.
    fs_err::write(&agents_md, "# Version 2 with more rules\n")?;
    let fifth = discover(ttl).await?;
    assert_eq!(loads.load(Ordering::SeqCst), 4);
    assert!(
        fifth
            .docs
            .iter()
            .any(|(_, body)| body.contains("Version 2 with more rules"))
    );

    // Expired TTL forces a refresh even with no filesystem change.
    let _sixth = discover(std::time::Duration::ZERO).await?;
    assert_eq!(loads.load(Ordering::SeqCst), 5);
    Ok(())
}

/// Set, to the test's name, in the process a test starts itself again in
/// with an environment of its own.
const OWN_ENVIRONMENT: &str = "RIVER_PILOT_TEST_OWN_ENVIRONMENT";

/// `provider_presets` says which key presets have their key in this host's
/// environment: the variable the preset's provider reads is set and not
/// empty. It says that much and never what the variable holds. The
/// environment asked is the process's own, so this runs again in a process
/// started with one, which changes no variable another test may be reading.
#[tokio::test]
async fn provider_presets_say_which_keys_the_environment_sets() -> Result<()> {
    const NAME: &str = "provider_presets_say_which_keys_the_environment_sets";
    const HELD: &str = "held-by-the-environment-and-told-to-no-window";
    if std::env::var(OWN_ENVIRONMENT).as_deref() != Ok(NAME) {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        river_pilot_harness::fixture::without_profile(&mut command);
        // No key but those given below, whatever the shell running the tests
        // has.
        let presets = crate::provider::presets().iter();
        for variable in presets.filter_map(|preset| preset.key_variable()) {
            command.env_remove(variable);
        }
        let output = command
            .args([&format!("session_tests::{NAME}"), "--exact", "--nocapture"])
            .env(OWN_ENVIRONMENT, NAME)
            .env("OPENAI_API_KEY", HELD)
            .env("ANTHROPIC_API_KEY", "")
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("1 passed"),
            "{NAME} did not run in a process of its own:\n{stdout}"
        );
        return Ok(());
    }
    let (_root, core) = core()?;
    let answer = handle(
        &core,
        Actor::User,
        Request::Backend {
            method: "provider_presets".into(),
            params: Value::Null,
        },
    )
    .await?;
    let presets = answer
        .as_array()
        .context("provider_presets answers a list")?;
    assert_eq!(presets.len(), crate::provider::presets().len());
    // OpenAI's key is set, Anthropic's is set to nothing, and no other
    // preset's is set at all.
    let with_key: Vec<&Value> = presets
        .iter()
        .filter(|preset| preset.get("keyInEnvironment").is_some())
        .collect();
    assert_eq!(with_key.len(), 1, "{with_key:?}");
    assert_eq!(with_key[0]["id"], "openai");
    assert_eq!(with_key[0]["keyInEnvironment"], true);
    assert!(!answer.to_string().contains(HELD), "{answer}");
    Ok(())
}
