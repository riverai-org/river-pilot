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
        json!({"state": "connected"})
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
        json!({"state": "connected"})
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
        },
        crate::action::Action::MoveWarp {
            warp: "w".into(),
            placement: crate::model::Placement::Active,
            before: None,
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
    let (mac_root, vm_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (mac, vm) = (core_at(mac_root.path())?, core_at(vm_root.path())?);
    let thread = "c4000000-0000-4000-8000-000000000001";
    running_thread(&vm, thread)?;
    link(&mac, &vm)?;
    catch_up(&mac, &vm).await?;
    let action = serde_json::to_value(queue_a_prompt(thread, None))?["action"].clone();
    let phone = |id: &str| {
        let args = json!({"command": command(id), "action": action});
        crate::remote_control::answer(&vm, "command", args)
    };
    let queued = || -> Result<usize> { Ok(vm.state.store.lock().queued(Some(thread))?.len()) };

    assert!(phone("c1").await?["request"].is_string());
    assert!(repeated(&phone("c1").await?), "a repeat is told so");
    assert_eq!(queued()?, 1, "and runs nothing");
    phone("c2").await?;
    assert_eq!(queued()?, 2, "another command is another prompt");
    assert_eq!(
        receipts(&vm)?,
        [
            receipt("c1", &Actor::RemoteControl, "send", "done"),
            receipt("c2", &Actor::RemoteControl, "send", "done")
        ],
        "the owner keeps the receipt, with who sent the command"
    );

    let through_hub = queue_a_prompt(thread, None).once(command("c3"));
    let refused = handle(&mac, Actor::User, through_hub).await;
    assert!(format!("{:#}", refused.unwrap_err()).contains("the host that owns its thread"));
    assert_eq!(queued()?, 2, "a hub sends no command on");
    assert!(receipts(&mac)?.is_empty());
    handle(&mac, Actor::User, queue_a_prompt(thread, None)).await?;
    assert_eq!(queued()?, 3, "and sends a bare action on as before");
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
    let phone = handle(
        &core,
        Actor::RemoteControl,
        place(crate::model::Placement::Retired).once(command("c-phone-retire")),
    )
    .await;
    assert!(phone.is_err(), "a phone may not retire");
    assert_eq!(placement(&core)?, crate::model::Placement::Active);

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
        "models takes refresh, host, threadId; it does not take fresh"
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
        "provider_wallets",
        "refresh_provider_wallets",
        "top_up_provider_wallet_saved_card",
        "poll_provider_wallet_saved_card",
        "create_provider_wallet_checkout",
        "overflow_thread_to_wallet",
        "ensure_wallet_preset",
        "provider_sharing",
        "provider_sharing_set",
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
        "check_provider",
        "web_search_set_key",
        "web_search_remove_key",
        "provider_sharing_set",
        "provider_wallets",
        "refresh_provider_wallets",
        "top_up_provider_wallet_saved_card",
        "poll_provider_wallet_saved_card",
        "create_provider_wallet_checkout",
        "overflow_thread_to_wallet",
        "ensure_wallet_preset",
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
    };
    let oss_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::new(),
    };
    let capable_peer = crate::session::CallPolicy {
        require_simulator_probe: false,
        peer_supports_thread_flags: true,
        peer_supported_flags: std::collections::BTreeSet::from(["private".into()]),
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
                },
                None,
                policy.clone(),
            )
            .await
            .is_err(),
            "{label} TranscriptPage must be refused for flagged thread"
        );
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
    let _ = crate::modules::register(std::sync::Arc::new(InheritTestFlagModule));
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
        crate::session::set_test_pre_read_hook(Box::new(move || {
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
        }));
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
        crate::session::set_test_pre_read_hook(Box::new(move || {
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
        }));
        let page_res = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptPage {
                thread_id: race_tid2.clone(),
                before: None,
                allow_stale: false,
            },
            None,
            oss_peer.clone(),
        )
        .await;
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
        crate::session::set_test_mid_tx_hook(Box::new(move || {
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
        }));
        let tp_snapshot = crate::session::handle_in_with_policy(
            &race_core,
            Actor::Peer("remote-peer".into()),
            Request::TranscriptPage {
                thread_id: race_tid3.clone(),
                before: None,
                allow_stale: false,
            },
            None,
            oss_peer.clone(),
        )
        .await?;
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
        crate::session::set_test_mid_tx_hook(Box::new(move || {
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
        }));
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
        crate::records::set_test_records_mid_tx_hook(Box::new(move || {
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
        }));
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
        crate::records::set_test_records_mid_tx_hook(Box::new(move || {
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
        }));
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
        crate::briefs::set_test_briefs_mid_tx_hook(Box::new(move || {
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
        }));
        let in_flight_list =
            crate::briefs::read_for(&race_core, Some(brief_caller_id), json!({})).await?;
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
