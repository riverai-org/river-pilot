use std::collections::BTreeSet;

use serde_json::json;

use crate::{
    action::{Action, Actor, AgentAction, context_window_settings, permitted, user_item},
    config::Config,
    model::{Item, Placement, Status, Workspace},
    queue::QueuedMessage,
    store::Store,
};

#[test]
fn changing_effort_preserves_an_existing_legacy_window_outside_the_new_tiers() {
    let config = Config::default();
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let mut thread = store
        .create(
            &uuid::Uuid::new_v4().to_string(),
            "Legacy window",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    thread.model = "gemini-4-argon".into();
    thread.window = 1_000_000;
    assert_eq!(
        context_window_settings(&config, &thread, &thread.model, Some(1_000_000)).unwrap(),
        (1_000_000, None)
    );
    assert_eq!(
        context_window_settings(&config, &thread, &thread.model, None).unwrap(),
        (0, None)
    );
    assert!(context_window_settings(&config, &thread, &thread.model, Some(900_000)).is_err());
    thread.window = 0;
    assert!(context_window_settings(&config, &thread, &thread.model, Some(1_000_000)).is_err());
}

#[test]
fn user_items_preserve_structured_attachments_and_question_references() {
    let queued: QueuedMessage = serde_json::from_value(json!({
        "id":"message", "threadId":"thread", "prompt":"添付ファイルを確認してください",
        "skills":[], "attachments":[{"path":"/saved/image.png","name":"画面.png","mediaType":"image/png"}],
        "state":"queued", "answerTo":"question"
    })).unwrap();
    let item = user_item(&queued, "2026-09-28T00:00:00Z".into());
    assert_eq!(item.text, queued.prompt);
    assert_eq!(item.answer_to, queued.answer_to);
    assert_eq!(
        serde_json::to_value(&item.attachments).unwrap(),
        serde_json::to_value(&queued.attachments).unwrap()
    );
    let restored: Item = serde_json::from_value(serde_json::to_value(&item).unwrap()).unwrap();
    assert_eq!(restored.attachments[0].path, queued.attachments[0].path);
    assert_eq!(restored.answer_to, queued.answer_to);
}

/// Legacy `set_usage` actions from older windows still deserialize cleanly,
/// and the daemon no longer advertises telemetry or usage capabilities.
#[test]
fn legacy_set_usage_deserializes_and_telemetry_capabilities_are_not_advertised() {
    for cap in [
        "set_usage",
        "set_usage_base",
        "usage_events",
        "process_sample",
    ] {
        assert!(
            !crate::peers::DIAL_CAPABILITIES.contains(&cap),
            "{cap} must not be advertised"
        );
    }
    let older: Action = serde_json::from_value(json!({
        "action": "set_usage",
        "on": true,
        "token": "00000000000000000000000000000000",
        "base": 7
    }))
    .unwrap();
    assert!(matches!(older, Action::SetUsage {}));
}

/// A send that carries a page reply goes only to a daemon that names
/// `page_reply`, on every hop and as a phone's command: an older one would
/// drop `page` and take the page's words as the user's own.
#[test]
fn a_page_reply_send_needs_a_daemon_that_names_page_reply() {
    let send = |page: Option<Box<crate::message::PageReply>>| Action::Send {
        id: "t".into(),
        request: None,
        prompt: "From quiz.html: A".into(),
        skills: Vec::new(),
        attachments: Vec::new(),
        delivery: crate::queue::Delivery::Queue,
        page,
    };
    let page = || {
        Some(Box::new(crate::message::PageReply {
            host: None,
            path: "/repo/quiz.html".into(),
            sha256: "0123456789abcdef".into(),
            text: "A".into(),
            data: None,
            reviewed: true,
        }))
    };
    let act = |action| crate::session::Request::Act { action };
    assert_eq!(act(send(None)).requires(), None);
    assert_eq!(act(send(page())).requires(), Some(crate::link::PAGE_REPLY));
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PAGE_REPLY));
}

#[test]
fn agents_only_touch_their_own_thread() {
    let mine = Actor::Agent("a".into());
    let open = Action::OpenDocument {
        id: "a".into(),
        document: "artifact:1".into(),
    };
    assert!(permitted(&mine, &open));
    let other = Action::OpenDocument {
        id: "b".into(),
        document: "artifact:1".into(),
    };
    assert!(!permitted(&mine, &other));
    for denied in [
        Action::KillThread { id: "a".into() },
        Action::CloseThread {
            id: "a".into(),
            if_untitled: false,
        },
        Action::ForkThread {
            id: "a".into(),
            item: None,
        },
        Action::DismissError {
            id: "a".into(),
            item: "error".into(),
        },
        Action::SetUnread {
            id: "a".into(),
            unread: true,
            seen: None,
        },
        Action::MoveThread {
            id: "a".into(),
            position: 0,
            warp: None,
            raise_only: false,
        },
        Action::AssignWarp {
            id: "a".into(),
            warp: None,
        },
        Action::SelectThread {
            id: Some("a".into()),
        },
        Action::SetConfig { patch: json!({}) },
        Action::SetUsage {},
        Action::Send {
            id: "a".into(),
            request: None,
            prompt: "x".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: crate::queue::Delivery::Queue,
            page: None,
        },
    ] {
        assert!(!permitted(&mine, &denied));
    }
    assert!(permitted(
        &Actor::User,
        &Action::KillThread { id: "a".into() }
    ));
}

#[test]
fn agent_actions_map_onto_the_owning_thread() {
    let action: AgentAction =
        serde_json::from_value(json!({"action":"set_placement","placement":"backlog"})).unwrap();
    assert!(matches!(
        action.into_action("t".into()),
        Action::SetPlacement {
            placement: Placement::Backlog,
            ..
        }
    ));
}

#[test]
fn ui_tool_schema_lists_every_agent_action() {
    let schema = (crate::tools::definition("ui").unwrap().schema)();
    let variants: Vec<String> = schema["properties"]["action"]["enum"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    for expected in [
        "open_document",
        "set_placement",
        "set_hold",
        "set_waiting",
        "set_title",
    ] {
        assert!(
            variants.iter().any(|v| v == expected),
            "{expected} missing from {schema}"
        );
    }
    assert!(crate::tools::definition("commit").is_ok());
    assert!(crate::tools::definition("nope").is_err());
}

#[test]
fn threads_are_not_published_to_a_team() {
    for action in [
        json!({"action": "publish_thread", "id": "a", "publication": {"name": "helper", "description": "Answers"}}),
        json!({"action": "unpublish_thread", "id": "a"}),
    ] {
        assert!(serde_json::from_value::<Action>(action).is_err());
    }
}

#[test]
fn the_phone_may_resolve_a_team_approval() {
    let request = format!("t:team-{}", uuid::Uuid::new_v4());
    for allow in [true, false] {
        let action: Action = serde_json::from_value(json!({
            "action":"approve","id":"t","request":request,"allow":allow,"answers":{}
        }))
        .unwrap();
        assert!(permitted(&Actor::RemoteControl, &action));
        assert!(!permitted(&Actor::Agent("t".into()), &action));
    }
}

#[derive(Default)]
struct Collected(parking_lot::Mutex<Vec<serde_json::Value>>);

impl crate::app::Events for Collected {
    fn emit(&self, _name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
        self.0.lock().push(payload);
        Ok(())
    }
}

/// Starts a close of `thread` from inside the first announcement of that
/// thread, after `emit_threads` has checked it still exists, and gives the
/// close a bounded chance to finish before the announcement goes out.
struct CloseDuringAnnounce {
    thread: String,
    core: std::sync::OnceLock<crate::app::WeakCore>,
    close: parking_lot::Mutex<Option<std::thread::JoinHandle<()>>>,
    events: parking_lot::Mutex<Vec<serde_json::Value>>,
}

impl crate::app::Events for CloseDuringAnnounce {
    fn emit(&self, _name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
        let announcing = payload["kind"] == "thread" && payload["threadId"] == self.thread;
        if announcing && self.close.lock().is_none() {
            let core = self
                .core
                .get()
                .and_then(crate::app::WeakCore::upgrade)
                .expect("core is set");
            let id = self.thread.clone();
            let (closed, done) = std::sync::mpsc::channel();
            *self.close.lock() = Some(
                std::thread::Builder::new()
                    .name("close-during-announce".into())
                    .spawn(move || {
                        core.runtime()
                            .block_on(crate::action::dispatch(
                                &core,
                                Actor::User,
                                Action::CloseThread {
                                    id,
                                    if_untitled: false,
                                },
                            ))
                            .unwrap();
                        let _ = closed.send(());
                    })
                    .unwrap(),
            );
            let _ = done.recv_timeout(std::time::Duration::from_millis(200));
        }
        self.events.lock().push(payload);
        Ok(())
    }
}

#[tokio::test]
async fn a_closed_thread_is_never_announced_again_from_an_earlier_read() {
    let root = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(root.path()).unwrap();
    let stale = store
        .create(
            &id,
            "Unused",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let events = std::sync::Arc::new(Collected::default());
    let core = crate::app::Core::new(
        state,
        events.clone(),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::CloseThread {
            id: id.clone(),
            if_untitled: false,
        },
    )
    .await
    .unwrap();
    crate::warps::emit_thread(&core, &stale).unwrap();
    let events = events.0.lock();
    let deleted = events
        .iter()
        .position(|event| event["kind"] == "threadDeleted" && event["threadId"] == id)
        .expect("the close announces the deletion");
    assert!(
        !events[deleted..]
            .iter()
            .any(|event| event["kind"] == "thread" && event["threadId"] == id),
        "{events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_waits_for_an_announcement_already_past_its_existence_check() {
    let root = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(root.path()).unwrap();
    let thread = store
        .create(
            &id,
            "Unused",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let events = std::sync::Arc::new(CloseDuringAnnounce {
        thread: id.clone(),
        core: std::sync::OnceLock::new(),
        close: parking_lot::Mutex::new(None),
        events: parking_lot::Mutex::new(Vec::new()),
    });
    let core = crate::app::Core::new(
        state,
        events.clone(),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    let _ = events.core.set(core.downgrade());
    let announce = core.clone();
    tokio::task::spawn_blocking(move || {
        crate::warps::emit_threads(&announce, std::slice::from_ref(&thread))
    })
    .await
    .unwrap()
    .unwrap();
    let close = events
        .close
        .lock()
        .take()
        .expect("the announcement started a close");
    tokio::task::spawn_blocking(move || close.join().unwrap())
        .await
        .unwrap();
    let events = events.events.lock();
    let deleted = events
        .iter()
        .position(|event| event["kind"] == "threadDeleted" && event["threadId"] == id)
        .expect("the close announces the deletion");
    assert!(
        !events[deleted..]
            .iter()
            .any(|event| event["kind"] == "thread" && event["threadId"] == id),
        "{events:?}"
    );
}

#[test]
fn kill_thread_and_tools_is_its_own_action_so_an_older_daemon_refuses_it() {
    let action: Action =
        serde_json::from_value(json!({"action":"kill_thread_and_tools","id":"a"})).unwrap();
    assert!(matches!(action, Action::KillThreadAndTools { .. }));
    let plain: Action = serde_json::from_value(json!({"action":"kill_thread","id":"a"})).unwrap();
    assert!(matches!(plain, Action::KillThread { .. }));
}

/// The send path's round-trip budget at the daemon: an idle thread's send
/// reports the thread running before the call answers, so a client hears
/// `running` within the one round trip the send itself takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_to_an_idle_thread_reports_running_before_it_answers() {
    let root = tempfile::tempdir().unwrap();
    let (model, _requests) = crate::stop_all_tests::hanging_model().unwrap();
    let config = Config {
        providers: vec![crate::provider::Provider::new(
            "test",
            crate::provider::Api::Responses,
            model.url.clone(),
            river_pilot_harness::Credential::Token("test-key".into()),
        )],
        ..Config::default()
    };
    let mut store = Store::open(root.path()).unwrap();
    let id = crate::stop_all_tests::create(&mut store, "Send").unwrap();
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(crate::app::State::new(install, store, config, None).unwrap());
    let events = std::sync::Arc::new(Collected::default());
    let core = crate::app::Core::new(
        state,
        events.clone(),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: id.clone(),
            request: Some(uuid::Uuid::new_v4().to_string()),
            prompt: "start".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: Default::default(),
            page: None,
        },
    )
    .await
    .unwrap();
    let answered = events.0.lock().clone();
    assert!(
        answered.iter().any(|event| event["kind"] == "status"
            && event["threadId"] == id
            && event["status"] == "running"),
        "the send answered before reporting the thread running: {answered:?}"
    );
}

#[test]
fn header_details_leave_out_request_and_inbox_history() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let worker = crate::stop_all_tests::create(&mut store, "Worker").unwrap();
    let caller = crate::stop_all_tests::create(&mut store, "Caller").unwrap();
    store
        .enqueue_request(
            &worker,
            "please check".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread { thread: caller },
            None,
        )
        .unwrap();
    let full = store.details(&worker).unwrap();
    assert_eq!(full["requests"].as_array().unwrap().len(), 1);
    let header = store.header_details(&worker, true, None).unwrap();
    for history in [
        "requests",
        "peerInbox",
        "questions",
        "queued",
        "humanDecisions",
    ] {
        assert!(
            header.get(history).is_none(),
            "{history} is in the header view"
        );
    }
    assert!(header.get("artifacts").is_none());
    for shown in ["thread", "workspaces", "milestones", "prs", "stats"] {
        assert_eq!(
            header[shown], full[shown],
            "{shown} differs from the full record"
        );
    }
}

#[test]
fn header_details_carry_only_what_a_window_reads() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let worker = crate::stop_all_tests::create(&mut store, "Worker").unwrap();
    let mut ids = Vec::new();
    for n in 0..25 {
        let milestone = store
            .record_milestone(
                &worker,
                &serde_json::json!({"title":format!("Result {n}"),"kind":"feature","state":"completed","evidence":["test"],"area":"river-pilot","revision":0}),
            )
            .unwrap();
        ids.push(milestone["id"].as_str().unwrap().to_owned());
    }
    store
        .journal(
            &worker,
            "commit",
            "Committed",
            serde_json::json!({"oid":"abc","subject":"fix"}),
        )
        .unwrap();
    store
        .journal(&worker, "settings", "Renamed", serde_json::json!({}))
        .unwrap();
    store
        .save_pr(
            &worker,
            serde_json::json!({"id":"pr1","url":"https://github.com/acme/repo/pull/1","number":1,"state":"OPEN","checks":"failed","checkDetails":[
                {"name":"build","state":"passed","link":"","required":true},
                {"name":"lint","state":"failed","link":"","required":true},
                {"name":"e2e","state":"pending","link":"","required":false},
                {"name":"docs","state":"skipped","link":"","required":false}
            ]}),
        )
        .unwrap();

    let header = store.header_details(&worker, true, None).unwrap();
    let milestones = |details: &serde_json::Value| -> Vec<String> {
        details["milestones"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let newest: Vec<String> = ids.iter().rev().take(20).cloned().collect();
    assert_eq!(milestones(&header), newest, "the newest 20, newest first");
    let named = store.header_details(&worker, true, Some(&ids[0])).unwrap();
    assert_eq!(milestones(&named).len(), 21);
    assert!(milestones(&named).contains(&ids[0]), "the named one too");
    assert_eq!(
        milestones(&store.header_details(&worker, false, None).unwrap()).len(),
        25,
        "a window that does not ask for the newest gets every milestone"
    );
    assert_eq!(milestones(&store.details(&worker).unwrap()).len(), 25);

    let kinds: Vec<&str> = header["journal"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["commit"], "the window lists recorded commits only");

    let states: Vec<&str> = header["prs"][0]["checkDetails"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| check["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["failed", "pending"], "the checks a window lists");
    assert_eq!(
        store.details(&worker).unwrap()["prs"][0]["checkDetails"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "the full record keeps every check"
    );
}

#[tokio::test]
async fn selecting_a_thread_closed_before_the_selection_arrived_selects_nothing() {
    let root = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(root.path()).unwrap();
    store
        .create(
            &id,
            "Unused",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let core = crate::app::Core::new(
        state.clone(),
        std::sync::Arc::new(Collected::default()),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::CloseThread {
            id: id.clone(),
            if_untitled: false,
        },
    )
    .await
    .unwrap();
    crate::action::dispatch(&core, Actor::User, Action::SelectThread { id: Some(id) })
        .await
        .unwrap();
    assert_eq!(state.view.lock().selected, None);
}

#[derive(Debug, PartialEq)]
enum Tier {
    /// A parent or captain may do it on its worker.
    Lifecycle,
    /// Only a thread acting for the user may.
    ForUser,
    /// No other thread may.
    Never,
}

/// The `warp op=act` tier of every action. The match is exhaustive, so a new
/// `Action` variant does not compile until it is classified here.
fn tier(action: &Action) -> Tier {
    match action {
        Action::EditQueued {
            prompt: Some(_), ..
        }
        | Action::EditQueued {
            attachments: Some(_),
            ..
        }
        | Action::SendQueued {
            prompt: Some(_), ..
        }
        | Action::SendQueued {
            attachments: Some(_),
            ..
        } => Tier::ForUser,
        Action::Resume { .. }
        | Action::Stop { .. }
        | Action::Roll { .. }
        | Action::KillThread { .. }
        | Action::KillThreadAndTools { .. }
        | Action::KillRequest { .. }
        | Action::CancelTool { .. }
        | Action::EditQueued { .. }
        | Action::DeleteQueued { .. }
        | Action::SendQueued { .. }
        | Action::SetPlacement { .. }
        | Action::SetHold { .. }
        | Action::SetPersistent { .. }
        | Action::DismissAlert { .. }
        | Action::DismissError { .. }
        | Action::SetUnread { .. } => Tier::Lifecycle,
        Action::Approve {
            for_thread: true, ..
        }
        | Action::RevokeGrant { .. } => Tier::Never,
        Action::Approve { .. }
        | Action::SetModel { .. }
        | Action::SetTitle { .. }
        | Action::SetInstructions { .. }
        | Action::MakeIndependent { .. }
        | Action::SetParent { .. }
        | Action::DismissNeed { .. }
        | Action::RestoreNeed { .. }
        | Action::CompleteNeed { .. }
        | Action::SetReportsTo { .. } => Tier::ForUser,
        Action::SelectThread { .. }
        | Action::SetScratchpad { .. }
        | Action::SetWaiting { .. }
        | Action::OpenDocument { .. }
        | Action::MoveThread { .. }
        | Action::MoveWarp { .. }
        | Action::CreateWarp { .. }
        | Action::UpdateWarp { .. }
        | Action::Memory { .. }
        | Action::Daily { .. }
        | Action::AssignWarp { .. }
        | Action::DeleteWarp { .. }
        | Action::FinishDelegation { .. }
        | Action::ForkThread { .. }
        | Action::ForkToHost { .. }
        | Action::CloseThread { .. }
        | Action::DeleteThread { .. }
        | Action::PlaceWithUndo { .. }
        | Action::UndoPlacement { .. }
        | Action::SetDelegate { .. }
        | Action::SetCodeMode { .. }
        | Action::SetFlag { .. }
        | Action::SaveDraft { .. }
        | Action::Send { .. }
        | Action::StopAll { .. }
        | Action::ResumeAll
        | Action::SetView { .. }
        | Action::SetConfig { .. }
        | Action::SetUsage { .. }
        | Action::PreviewSound { .. }
        | Action::ReportError { .. }
        | Action::DismissNotice { .. } => Tier::Never,
    }
}

#[test]
fn acting_on_another_thread_follows_one_table_of_authority() {
    use crate::delegation::Authority;
    let rows = [
        json!({"action":"resume","id":"t","request":"r"}),
        json!({"action":"stop","id":"t"}),
        json!({"action":"roll","id":"t","note":"stale"}),
        json!({"action":"kill_thread","id":"t"}),
        json!({"action":"kill_thread_and_tools","id":"t"}),
        json!({"action":"cancel_tool","id":"t","call":"c"}),
        json!({"action":"edit_queued","id":"t","request":"r","prompt":"p","editing":false}),
        json!({"action":"edit_queued","id":"t","request":"r","attachments":[],"editing":false}),
        json!({"action":"edit_queued","id":"t","request":"r","editing":true}),
        json!({"action":"delete_queued","id":"t","request":"r"}),
        json!({"action":"send_queued","id":"t","request":"r","delivery":"now"}),
        json!({"action":"send_queued","id":"t","request":"r","delivery":"now","prompt":"p"}),
        json!({"action":"set_placement","id":"t","placement":"backlog"}),
        json!({"action":"place_with_undo","id":"t","from":"active","placement":"backlog","token":"a"}),
        json!({"action":"undo_placement","id":"t","token":"a"}),
        json!({"action":"set_hold","id":"t","hold":"waiting"}),
        json!({"action":"set_waiting","id":"t","waiting_for":"a reply"}),
        json!({"action":"set_reports_to","id":"t","thread":"c"}),
        json!({"action":"set_persistent","id":"t","persistent":null}),
        json!({"action":"dismiss_alert","id":"t","item":"i"}),
        json!({"action":"dismiss_error","id":"t","item":"i"}),
        json!({"action":"set_unread","id":"t","unread":false}),
        json!({"action":"approve","id":"t","request":"r","allow":true}),
        json!({"action":"approve","id":"t","request":"r","allow":true,"for_thread":true}),
        json!({"action":"revoke_grant","id":"t","rule":"shell"}),
        json!({"action":"set_model","id":"t","model":"m","effort":"high","window":0}),
        json!({"action":"set_title","id":"t","title":"New"}),
        json!({"action":"set_instructions","id":"t","instructions":"x"}),
        json!({"action":"make_independent","id":"t"}),
        json!({"action":"set_parent","id":"t","parent":"p"}),
        json!({"action":"dismiss_need","id":"t","need":"n"}),
        json!({"action":"restore_need","id":"t","need":"n"}),
        json!({"action":"set_delegate","id":"t","delegate":true}),
        json!({"action":"set_flag","id":"t","flag":"private","enabled":true}),
        json!({"action":"fork_thread","id":"t"}),
        json!({"action":"close_thread","id":"t"}),
        json!({"action":"delete_thread","id":"t"}),
        json!({"action":"set_scratchpad","id":"t","text":"x","revision":0}),
        json!({"action":"stop_all"}),
    ];
    for row in rows {
        let action: Action = serde_json::from_value(row.clone()).unwrap_or_else(|error| {
            panic!("{row} parses: {error}");
        });
        let tier = tier(&action);
        let for_user = Actor::OnBehalf {
            agent: "chief".into(),
            authority: Authority::ActsForUser,
        };
        assert_eq!(
            permitted(&for_user, &action),
            tier != Tier::Never,
            "a thread acting for the user and {row}"
        );
        for authority in [Authority::Parent, Authority::Captain] {
            let manager = Actor::OnBehalf {
                agent: "captain".into(),
                authority,
            };
            assert_eq!(
                permitted(&manager, &action),
                tier == Tier::Lifecycle,
                "a {authority:?} and {row}"
            );
        }
    }
}

#[tokio::test]
async fn a_repeated_close_succeeds_and_an_action_on_a_missing_thread_names_it() {
    let root = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(root.path()).unwrap();
    store
        .create(
            &id,
            "Unused",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(Collected::default()),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    let archive = core.state.archive.lock().archive_dir("");
    fs_err::create_dir_all(&archive).unwrap();
    fs_err::write(archive.join("kept"), "").unwrap();
    for id in [id.as_str(), id.as_str(), "", "/", "../.."] {
        crate::action::dispatch(
            &core,
            Actor::User,
            Action::CloseThread {
                id: id.into(),
                if_untitled: false,
            },
        )
        .await
        .unwrap();
    }
    assert!(
        archive.join("kept").exists(),
        "a close of a missing thread deletes no files"
    );
    let error = crate::action::dispatch(
        &core,
        Actor::User,
        Action::SetTitle {
            id: id.clone(),
            title: "Gone".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains(&id), "{error:#}");
}

/// A close that lands after the user saved instructions to the thread is
/// refused, so a late answer to a close the window gave up on deletes no work.
#[tokio::test]
async fn a_close_after_instructions_were_saved_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let id = crate::stop_all_tests::create(&mut store, "Reopened").unwrap();
    let mut thread = store.thread(&id).unwrap();
    thread.instructions = "Written after the row came back".into();
    store.save_thread(&thread).unwrap();
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(Collected::default()),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    let refused = crate::action::dispatch(
        &core,
        Actor::User,
        Action::CloseThread {
            id: id.clone(),
            if_untitled: false,
        },
    )
    .await;
    assert!(refused.is_err(), "the close is refused");
    assert_eq!(
        core.state.store.lock().thread(&id).unwrap().instructions,
        "Written after the row came back"
    );
}

/// An older owner's `set_unread` has no `seen`; it decodes a bounded read
/// and clears as before. A read from an older hub carries no `seen` and
/// decodes here as unbounded.
#[test]
fn set_unread_with_and_without_seen_decodes_on_either_version() {
    #[derive(serde::Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case")]
    enum OlderAction {
        SetUnread { id: String, unread: bool },
    }
    let bounded = serde_json::to_value(Action::SetUnread {
        id: "t".into(),
        unread: false,
        seen: Some(crate::action::Seen {
            unread_rev: 3,
            instance: "owner".into(),
        }),
    })
    .unwrap();
    let OlderAction::SetUnread { id, unread } = serde_json::from_value(bounded).unwrap();
    assert_eq!((id.as_str(), unread), ("t", false));
    let older: Action =
        serde_json::from_value(json!({"action": "set_unread", "id": "t", "unread": false}))
            .unwrap();
    assert!(matches!(older, Action::SetUnread { seen: None, .. }));
}

fn kept_thread(store: &mut Store, root: &std::path::Path) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    store
        .create(
            &id,
            "Kept",
            Workspace {
                cwd: root.to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    store
        .patch(json!({"id": id, "instructions": "Keep this thread"}))
        .unwrap();
    id
}

fn retired_thread(store: &mut Store, root: &std::path::Path) -> String {
    let id = kept_thread(store, root);
    store
        .patch(json!({"id": id, "placement": "retired"}))
        .unwrap();
    id
}

fn collecting_core(
    root: &std::path::Path,
    store: Store,
) -> (crate::app::Core, std::sync::Arc<Collected>) {
    let install = crate::app::Install {
        root: root.to_owned(),
        resource_dir: root.to_owned(),
        system_config_dir: root.to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let events = std::sync::Arc::new(Collected::default());
    let core = crate::app::Core::new(
        state,
        events.clone(),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    (core, events)
}

async fn retire_announcing(root: &std::path::Path, store: Store, id: &str) -> BTreeSet<String> {
    let (core, events) = collecting_core(root, store);
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::SetPlacement {
            id: id.to_owned(),
            placement: Placement::Retired,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        core.state.store.lock().thread(id).unwrap().placement,
        Placement::Retired
    );
    events
        .0
        .lock()
        .iter()
        .filter(|event| event["kind"] == "thread")
        .filter_map(|event| event["threadId"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn retiring_a_thread_announces_it_and_not_every_retired_thread() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    for _ in 0..5 {
        retired_thread(&mut store, root.path());
    }
    let retiring = kept_thread(&mut store, root.path());
    assert_eq!(
        retire_announcing(root.path(), store, &retiring).await,
        BTreeSet::from([retiring])
    );
}

#[tokio::test]
async fn retiring_a_thread_announces_no_retired_warp_member() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let retired: Vec<String> = (0..3)
        .map(|_| retired_thread(&mut store, root.path()))
        .collect();
    let warp = store.create_warp("Archive").unwrap();
    for id in [&retired[0], &retired[2]] {
        let mut thread = store.thread(id).unwrap();
        thread.warp = Some(warp.id.clone());
        store.save_thread(&thread).unwrap();
    }
    let retiring = kept_thread(&mut store, root.path());
    store.assign_warp(&retiring, Some(&warp.id)).unwrap();
    assert_eq!(
        retire_announcing(root.path(), store, &retiring).await,
        BTreeSet::from([retiring]),
        "retired warp members stay where they are"
    );
}

/// Retiring warp members appends each after every retired thread, however
/// many there are: no other retired row is rewritten or announced.
#[tokio::test]
async fn retiring_warp_members_rewrites_and_announces_only_them() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let warp = store.create_warp("Archive")?;
    let template = kept_thread(&mut store, root.path());
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<1999)
         INSERT INTO threads(id,body) SELECT 'retired-'||x, json_set(threads.body,'$.id','retired-'||x,'$.placement','retired','$.position',x,'$.warp',CASE WHEN x BETWEEN 500 AND 999 THEN ?2 END) FROM n, threads WHERE threads.id=?1",
        rusqlite::params![template, warp.id],
    )?;
    let retiring: Vec<String> = (0..20)
        .map(|_| kept_thread(&mut store, root.path()))
        .collect();
    for id in &retiring {
        store.assign_warp(id, Some(&warp.id))?;
    }
    let bodies = |store: &Store| -> anyhow::Result<Vec<(String, String)>> {
        Ok(crate::store::rows(
            &store.conn,
            "SELECT json_array(id, body) FROM threads WHERE id LIKE 'retired-%' ORDER BY id",
            [],
        )?
        .into_iter()
        .map(|row| (row[0].to_string(), row[1].to_string()))
        .collect())
    };
    let before = bodies(&store)?;
    assert_eq!(before.len(), 2_000);
    let (core, events) = collecting_core(root.path(), store);
    let started = std::time::Instant::now();
    for id in &retiring {
        retire(&core, id).await?;
    }
    let elapsed = started.elapsed();
    let mut store = core.state.store.lock();
    assert_eq!(
        bodies(&store)?,
        before,
        "no earlier retired row was rewritten"
    );
    let announced: Vec<String> = events
        .0
        .lock()
        .iter()
        .filter(|event| event["kind"] == "thread")
        .filter_map(|event| event["threadId"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        announced.iter().cloned().collect::<BTreeSet<_>>(),
        retiring.iter().cloned().collect::<BTreeSet<_>>()
    );
    assert!(
        announced.len() <= 2 * retiring.len(),
        "each retirement announces its thread and its queue's lineage, nothing more: {announced:?}"
    );
    let mut last = 1_999;
    for id in &retiring {
        let thread = store.thread(id)?;
        assert_eq!(thread.placement, Placement::Retired);
        assert!(
            thread.position > last,
            "{id} appended after every retired thread"
        );
        last = thread.position;
    }
    eprintln!(
        "retired {} warp members among 2,000 retired threads in {elapsed:?}",
        retiring.len()
    );

    let moved: BTreeSet<String> = store
        .reorder("retired-1000", 1005, None)?
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    assert_eq!(
        moved,
        (1000..=1005).map(|n| format!("retired-{n}")).collect(),
        "a move in Retired rewrites only the threads it passes"
    );
    Ok(())
}

/// A thread waiting on a question its caller's request is blocked on.
struct Waiting {
    caller: String,
    id: String,
    request: String,
    question: String,
}

fn waiting_on_a_question(store: &mut Store, root: &std::path::Path) -> Waiting {
    let caller = kept_thread(store, root);
    let id = kept_thread(store, root);
    let (message, _) = store
        .enqueue_request(
            &id,
            "Work that needs a decision".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )
        .unwrap();
    store.claim_queued(&id, Some(&message.id)).unwrap();
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":message.prompt}]}})).unwrap();
    let question = store
        .ask_question(
            &id,
            json!({"questions":[{"question":"Choose a direction"}]}),
        )
        .unwrap();
    store
        .event(&json!({"threadId":id,"kind":"status","status":"waiting"}))
        .unwrap();
    Waiting {
        caller,
        id,
        request: message.id,
        question: question.id,
    }
}

async fn retire(core: &crate::app::Core, id: &str) -> anyhow::Result<serde_json::Value> {
    crate::action::dispatch(
        core,
        Actor::User,
        Action::SetPlacement {
            id: id.to_owned(),
            placement: Placement::Retired,
        },
    )
    .await
}

/// The peer events `waiting`'s caller holds about its request.
fn caller_heard(store: &mut Store, waiting: &Waiting) -> Vec<crate::delegation::PeerKind> {
    let (events, _) = store.take_peers(&waiting.caller, None).unwrap();
    events
        .into_iter()
        .filter(|event| event.request_id.as_deref() == Some(waiting.request.as_str()))
        .map(|event| event.kind)
        .collect()
}

#[tokio::test]
async fn placement_undo_rolls_back_failed_expiry_and_retries_once_after_restart()
-> anyhow::Result<()> {
    use crate::placement_undo::{finalize_due, place};
    use crate::stop_all_tests::{locked_store, reopen_with};
    let root = tempfile::tempdir()?;
    let mut store = locked_store(root.path())?;
    let waiting = waiting_on_a_question(&mut store, root.path());
    let id = waiting.id.as_str();
    let (core, _) = collecting_core(root.path(), store);
    let token = uuid::Uuid::new_v4().to_string();
    place(
        &core,
        id,
        Placement::Active,
        Placement::Retired,
        &token,
        None,
        core.state.agent.epochs(id),
    )?;
    core.state.store.lock().conn.execute_batch(
        "UPDATE placement_undos SET expires_at='2000-01-01';
         CREATE TEMP TRIGGER fail_delivery BEFORE INSERT ON peer_inbox BEGIN
             SELECT RAISE(ABORT, 'delivery failed');
         END;",
    )?;
    assert!(format!("{:#}", finalize_due(&core).unwrap_err()).contains("delivery failed"));
    {
        let mut store = core.state.store.lock();
        assert!(store.has_deferred_retirement(id)?);
        assert_eq!(store.pending_question(id)?.unwrap().id, waiting.question);
        assert!(caller_heard(&mut store, &waiting).is_empty());
    }
    let reopened = reopen_with(core, || locked_store(root.path())).await?;
    let (core, _) = collecting_core(root.path(), reopened);
    assert_eq!(finalize_due(&core)?, 1);
    assert_eq!(finalize_due(&core)?, 0);
    let mut store = core.state.store.lock();
    assert!(store.pending_question(id)?.is_none());
    assert!(store.thread(id)?.queue_paused);
    assert_eq!(
        caller_heard(&mut store, &waiting),
        [crate::delegation::PeerKind::Failure]
    );
    Ok(())
}

#[tokio::test]
async fn retiring_a_thread_waiting_on_a_question_skips_it_stops_the_thread_and_retires() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let waiting = waiting_on_a_question(&mut store, root.path());
    let id = waiting.id.as_str();
    assert!(
        store.patch(json!({"id":id,"placement":"retired"})).is_err(),
        "the store alone still refuses to retire a waiting thread"
    );
    let (core, events) = collecting_core(root.path(), store);
    retire(&core, id).await.unwrap();
    let mut store = core.state.store.lock();
    let thread = store.thread(id).unwrap();
    assert_eq!(thread.placement, Placement::Retired);
    assert_eq!(thread.status, Status::Idle);
    assert!(thread.stopped_by_user && thread.queue_paused);
    assert!(store.pending_question(id).unwrap().is_none());
    assert!(store.needs_human(None).unwrap().is_empty());
    let skipped = store.question(id, &waiting.question).unwrap();
    assert_eq!(
        skipped.request.unwrap().skip_reason.as_deref(),
        Some(crate::questions::SKIPPED_BY_RETIREMENT)
    );
    assert!(
        events.0.lock().iter().any(|event| event["kind"] == "item"
            && event["item"]["id"] == waiting.question.as_str()
            && event["item"]["state"] == "resolved"),
        "the window hears that the question closed"
    );
    assert!(
        store
            .requests(id, crate::delegation::RequestState::Active)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        caller_heard(&mut store, &waiting),
        [crate::delegation::PeerKind::Failure],
        "the caller hears once that its request ended unanswered"
    );
}

/// Records the session's idle status the moment the window hears that the
/// question closed, as a turn ending then would.
struct IdleOnSkip {
    question: String,
    core: std::sync::OnceLock<crate::app::WeakCore>,
}

impl crate::app::Events for IdleOnSkip {
    fn emit(&self, _name: &str, payload: serde_json::Value) -> anyhow::Result<()> {
        if payload["kind"] == "item"
            && payload["item"]["id"] == self.question.as_str()
            && payload["item"]["state"] == "resolved"
            && let Some(core) = self.core.get().and_then(crate::app::WeakCore::upgrade)
        {
            crate::agent::emit(
                &core,
                payload["threadId"].as_str().unwrap(),
                crate::model::RuntimeEvent::Status {
                    status: Status::Idle,
                    turn: false,
                    failed_on: None,
                },
            );
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_turn_ending_as_the_retirement_skips_the_question_settles_its_request_as_stopped() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let waiting = waiting_on_a_question(&mut store, root.path());
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let events = std::sync::Arc::new(IdleOnSkip {
        question: waiting.question.clone(),
        core: std::sync::OnceLock::new(),
    });
    let core = crate::app::Core::new(
        state,
        events.clone(),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    events.core.set(core.downgrade()).ok().unwrap();
    retire(&core, &waiting.id).await.unwrap();
    let mut store = core.state.store.lock();
    assert_eq!(
        store.thread(&waiting.id).unwrap().placement,
        Placement::Retired
    );
    assert_eq!(
        caller_heard(&mut store, &waiting),
        [crate::delegation::PeerKind::Failure],
        "a turn that ends once the question is gone ends stopped, not replied"
    );
}

#[tokio::test]
async fn a_refused_retirement_leaves_the_question_open_and_the_thread_waiting() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let waiting = waiting_on_a_question(&mut store, root.path());
    let child = kept_thread(&mut store, root.path());
    let mut thread = store.thread(&child).unwrap();
    thread.parent = Some(waiting.id.clone());
    thread.delegation = Some(crate::model::Delegation::Working);
    store.save_thread(&thread).unwrap();
    let (core, _) = collecting_core(root.path(), store);
    let refused = retire(&core, &waiting.id).await.unwrap_err();
    assert!(format!("{refused:#}").contains("Finish delegated work"));
    let store = core.state.store.lock();
    let thread = store.thread(&waiting.id).unwrap();
    assert_eq!(thread.placement, Placement::Active);
    assert_eq!(thread.status, Status::Waiting);
    assert!(!thread.stopped_by_user && !thread.queue_paused);
    assert_eq!(
        store.pending_question(&waiting.id).unwrap().unwrap().id,
        waiting.question
    );
    assert_eq!(
        store
            .requests(&waiting.id, crate::delegation::RequestState::Active)
            .unwrap()
            .len(),
        1
    );
}

/// The child of `parent`, retired with its delegation finished.
fn finished_child(store: &mut Store, root: &std::path::Path, parent: &str) -> String {
    let child = retired_thread(store, root);
    let mut thread = store.thread(&child).unwrap();
    thread.parent = Some(parent.to_owned());
    thread.delegation = Some(crate::model::Delegation::Finished);
    store.save_thread(&thread).unwrap();
    child
}

#[tokio::test]
async fn a_finished_child_becomes_independent_under_a_retired_or_active_parent() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let retired = retired_thread(&mut store, root.path());
    let active = kept_thread(&mut store, root.path());
    let under_retired = finished_child(&mut store, root.path(), &retired);
    let under_active = finished_child(&mut store, root.path(), &active);
    let (core, _) = collecting_core(root.path(), store);
    for child in [&under_retired, &under_active] {
        crate::action::dispatch(
            &core,
            Actor::User,
            Action::MakeIndependent { id: child.clone() },
        )
        .await
        .unwrap();
    }
    let mut store = core.state.store.lock();
    for child in [&under_retired, &under_active] {
        let thread = store.thread(child).unwrap();
        assert_eq!((thread.parent, thread.delegation), (None, None));
    }
    assert_eq!(
        store.thread(&retired).unwrap().placement,
        Placement::Retired,
        "the retired parent stays retired"
    );
    assert!(store.take_peers(&retired, None).unwrap().0.is_empty());
    assert_eq!(
        store.take_peers(&active, None).unwrap().0.len(),
        1,
        "an active parent hears that its child left"
    );
}

/// A full `events` scan holds the archive lock for minutes. A close must
/// neither wait for it nor, holding `ANNOUNCE`, stall a status emit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_close_during_an_archive_scan_stalls_no_status_emit() {
    let root = tempfile::tempdir().unwrap();
    let workspace = || Workspace {
        cwd: root.path().to_string_lossy().into_owned(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let (unused, busy) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let mut store = Store::open(root.path()).unwrap();
    store.create(&unused, "Unused", workspace()).unwrap();
    store.create(&busy, "Busy", workspace()).unwrap();
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let core = crate::app::Core::new(
        state,
        std::sync::Arc::new(Collected::default()),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    let (held, scanning) = std::sync::mpsc::channel();
    let (release, finish) = std::sync::mpsc::channel::<()>();
    let scanner = core.clone();
    let scan = std::thread::Builder::new()
        .name("archive-scan".into())
        .spawn(move || {
            let _archive = scanner.state.archive.lock();
            held.send(()).unwrap();
            let _ = finish.recv();
        })
        .unwrap();
    scanning.recv().unwrap();

    let closer = core.clone();
    let close = tokio::spawn(async move {
        crate::action::dispatch(
            &closer,
            Actor::User,
            Action::CloseThread {
                id: unused,
                if_untitled: false,
            },
        )
        .await
    });
    let emitter = core.clone();
    let emit = tokio::task::spawn_blocking(move || {
        crate::agent::emit(
            &emitter,
            &busy,
            crate::model::RuntimeEvent::Status {
                status: crate::model::Status::Idle,
                turn: false,
                failed_on: None,
            },
        );
    });
    let prompt = std::time::Duration::from_secs(2);
    let closed = tokio::time::timeout(prompt, close).await;
    let emitted = tokio::time::timeout(prompt, emit).await;
    drop(release);
    scan.join().unwrap();
    closed
        .expect("a close waited on the archive lock")
        .unwrap()
        .unwrap();
    emitted
        .expect("a status emit waited behind a close")
        .unwrap();
}

/// A model change waits for the store's lock once, not once for its record,
/// again for the thread and again for the patch: on a busy host every wait
/// queues behind other holders.
#[tokio::test]
async fn a_model_change_takes_the_store_lock_once() -> anyhow::Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let models = [json!({"id": "model-a"}), json!({"id": "model-b"})];
    let config = core.state.config.lock().clone();
    core.state.catalog.relist(&config, &models, &[]).await;
    let id = uuid::Uuid::new_v4().to_string();
    crate::session::handle(
        &core,
        Actor::User,
        crate::session::Request::Workflow {
            thread_id: id.clone(),
            operation: "create".into(),
            input: Some(json!({
                "title": "Model",
                "cwd": root.path().to_string_lossy(),
                "model": "model-a",
            })),
        },
    )
    .await?;
    core.state.store.reset();
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::SetModel {
            id: id.clone(),
            model: "model-b".to_owned(),
            effort: "low".to_owned(),
            window: 0,
            context_window: None,
        },
    )
    .await?;
    let holds: u64 = core
        .state
        .store
        .sites()
        .iter()
        .filter(|(site, _)| site.contains("/action.rs:") || site.contains("\\action.rs:"))
        .map(|(_, site)| site.count)
        .sum();
    assert_eq!(holds, 1, "a model change took the store lock {holds} times");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert_eq!(
        (thread.model.as_str(), thread.effort.as_str()),
        ("model-b", "low")
    );
    let recorded: i64 = store.conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='action' AND json_extract(body,'$.action.action')='set_model'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(recorded, 1, "the model change is in the action log");
    Ok(())
}

/// Who last chose a thread's model decides whether new threads may start on
/// it (`Thread::user_model_at`): the user's create, import, pick and typed
/// message count; an agent's pick, the memory agent's, a resent message and
/// a thread's message do not.
#[tokio::test]
async fn only_the_users_own_choices_make_a_threads_model_theirs() -> anyhow::Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let models = [json!({"id": "model-a"}), json!({"id": "model-b"})];
    let config = core.state.config.lock().clone();
    core.state.catalog.relist(&config, &models, &[]).await;
    let set_model = |id: &str, model: &str| Action::SetModel {
        id: id.to_owned(),
        model: model.to_owned(),
        effort: "high".to_owned(),
        window: 0,
        context_window: None,
    };
    let chosen = |id: &str| core.state.store.lock().thread(id).map(|t| t.user_model_at);
    const STALE: &str = "2000-01-01T00:00:00.000Z";
    let stale = |id: &str| {
        core.state.store.lock().conn.execute(
            "UPDATE threads SET body=json_set(body,'$.userModelAt',?2) WHERE id=?1",
            [id, STALE],
        )
    };
    let id = uuid::Uuid::new_v4().to_string();
    crate::session::handle(
        &core,
        Actor::User,
        crate::session::Request::Workflow {
            thread_id: id.clone(),
            operation: "create".into(),
            input: Some(json!({
                "title": "Mine",
                "cwd": root.path().to_string_lossy(),
                "model": "model-a",
            })),
        },
    )
    .await?;
    assert!(
        chosen(&id)?.is_some(),
        "a thread the user starts is on their model"
    );
    // A turn holds the thread, so what is sent below stays queued.
    core.state
        .store
        .lock()
        .event(&json!({"kind": "status", "threadId": id, "status": "running", "turn": true}))?;
    let send = |text: &str, request: &str, from: Option<String>| {
        crate::queue::submit(
            &core,
            &id,
            text.to_owned(),
            Vec::new(),
            Vec::new(),
            crate::queue::Delivery::Queue,
            crate::queue::RequestOrigin::Send {
                request: Some(request.to_owned()),
                from,
            },
            core.state.agent.epochs(&id),
        )
        .map(|_| ())
    };

    let agent = Actor::OnBehalf {
        agent: uuid::Uuid::new_v4().to_string(),
        authority: crate::delegation::Authority::ActsForUser,
    };
    crate::action::dispatch(&core, agent, set_model(&id, "model-b")).await?;
    assert_eq!(chosen(&id)?, None, "an agent's pick is not the user's");
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::SelectThread {
            id: Some(id.clone()),
        },
    )
    .await?;
    send(
        "On the agent's model",
        "11111111-1111-4111-8111-111111111111",
        None,
    )?;
    assert_eq!(
        chosen(&id)?,
        None,
        "using a thread on an agent's model does not make the model the user's"
    );

    crate::action::dispatch(&core, Actor::User, set_model(&id, "model-a")).await?;
    assert!(
        chosen(&id)?.is_some(),
        "the user's pick makes the model theirs"
    );
    stale(&id)?;
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::SelectThread {
            id: Some(id.clone()),
        },
    )
    .await?;
    assert_eq!(
        chosen(&id)?.as_deref(),
        Some(STALE),
        "selecting a thread reads it; it is not a use of its model"
    );
    send(
        "Typed by the user",
        "22222222-2222-4222-8222-222222222222",
        None,
    )?;
    let typed = chosen(&id)?.unwrap();
    assert!(
        typed.as_str() > STALE,
        "typing to it uses the model: {typed}"
    );
    stale(&id)?;
    send(
        "Typed by the user",
        "22222222-2222-4222-8222-222222222222",
        None,
    )?;
    assert_eq!(
        chosen(&id)?.as_deref(),
        Some(STALE),
        "a resent message is not a new use"
    );
    let sender = uuid::Uuid::new_v4().to_string();
    core.state
        .store
        .lock()
        .create(&sender, "Sender", workspace(root.path()))?;
    send(
        "From another thread",
        "33333333-3333-4333-8333-333333333333",
        Some(sender),
    )?;
    assert_eq!(
        chosen(&id)?.as_deref(),
        Some(STALE),
        "a thread's message is not the user's use"
    );

    let mut memory = core.state.store.lock().thread(&id)?;
    memory.memory_agent = true;
    core.state.store.lock().save_thread(&memory)?;
    crate::action::dispatch(&core, Actor::User, set_model(&id, "model-b")).await?;
    assert_eq!(
        chosen(&id)?,
        None,
        "the memory agent's model, upgraded in the user's name, is never theirs"
    );

    let rollout = root.path().join("rollout.jsonl");
    fs_err::write(
        &rollout,
        format!(
            "{}\n{}\n",
            json!({"type": "session_meta", "payload": {"cwd": root.path()}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Import this transcript"}]}}),
        ),
    )?;
    let imported = uuid::Uuid::new_v4().to_string();
    crate::session::handle(
        &core,
        Actor::User,
        crate::session::Request::Workflow {
            thread_id: imported.clone(),
            operation: "import".into(),
            input: Some(json!({
                "source": "codex",
                "path": rollout,
                "cwd": root.path(),
                "title": "Imported",
                "model": "model-a",
                "effort": "high",
            })),
        },
    )
    .await?;
    assert!(
        chosen(&imported)?.is_some(),
        "a transcript the user imports runs on the model they picked for it"
    );
    Ok(())
}

/// An import retried with the same thread ID, after an answer that never arrived, returns the
/// thread the first one made instead of making a second; an import that fails leaves no thread.
#[tokio::test]
async fn an_import_repeated_with_its_id_makes_one_thread() -> anyhow::Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let rollout = root.path().join("rollout.jsonl");
    fs_err::write(
        &rollout,
        format!(
            "{}\n{}\n",
            json!({"type": "session_meta", "payload": {"cwd": root.path()}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Import this transcript"}]}}),
        ),
    )?;
    let import = |id: &str, cwd: &std::path::Path| {
        crate::session::handle(
            &core,
            Actor::User,
            crate::session::Request::Workflow {
                thread_id: id.to_owned(),
                operation: "import".into(),
                input: Some(
                    json!({"source": "codex", "path": rollout, "cwd": cwd, "title": "Imported"}),
                ),
            },
        )
    };
    let threads = || -> anyhow::Result<usize> {
        Ok(core
            .state
            .store
            .lock()
            .threads()?
            .iter()
            .filter(|t| t.title == "Imported")
            .count())
    };
    let id = uuid::Uuid::new_v4().to_string();
    import(&id, root.path()).await?;
    import(&id, root.path()).await?;
    assert_eq!(
        threads()?,
        1,
        "a repeat answers with the thread already made"
    );

    // A thread an import left half made, the daemon going down mid-import, is cleared and made
    // whole by the retry: its journal says which import it was, and it saved part of a history.
    let interrupted = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create_import(
            &interrupted,
            "Imported",
            workspace(root.path()),
            json!("codex"),
            rollout.to_str().unwrap(),
        )?;
        store.event(&json!({"threadId": interrupted, "kind": "item", "item": {
            "threadId": interrupted, "type": "userMessage", "id": "partial", "text": "Import this transcript"}}))?;
    }
    import(&interrupted, root.path()).await?;
    assert_eq!(threads()?, 2);
    assert!(
        core.state
            .store
            .lock()
            .imported_thread(&interrupted, rollout.to_str().unwrap())?
            .is_some()
    );

    // A thread of the user's own under the same ID is no import to clear: the import fails and
    // the thread keeps its work.
    let theirs = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&theirs, "Their work", workspace(root.path()))?;
        let mut thread = store.thread(&theirs)?;
        thread.draft = "A draft to keep".into();
        store.save_thread(&thread)?;
    }
    assert!(import(&theirs, root.path()).await.is_err());
    assert_eq!(
        core.state.store.lock().thread(&theirs)?.draft,
        "A draft to keep"
    );

    // A folder that is gone fails the import before anything is kept.
    let lost = uuid::Uuid::new_v4().to_string();
    assert!(import(&lost, &root.path().join("gone")).await.is_err());
    assert!(core.state.store.lock().find_thread(&lost)?.is_none());
    Ok(())
}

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

/// A window that delivered a message settles it only on a positive signal
/// (`link::REQUEST_OUTCOMES`): its transcript item, or the user taking it
/// off the queue, which the `queue` event names in `canceled`. A queue row
/// going missing says neither: a message handed to the agent leaves the
/// queue too.
#[tokio::test]
async fn a_message_taken_off_the_queue_is_named_canceled_and_each_message_says_where_it_stands() {
    let root = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(root.path()).unwrap();
    store
        .create(
            &id,
            "Queue outcomes",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    let enqueue = |store: &mut Store, prompt: &str| {
        store
            .enqueue_sent(&id, prompt.into(), Vec::new(), Vec::new(), None, None)
            .unwrap()
            .0
            .id
    };
    let canceled = enqueue(&mut store, "Take this back");
    let accepted = enqueue(&mut store, "Answered");
    // The session takes it: its queue row goes and its transcript item comes.
    store
        .event(&json!({
            "kind": "modelItem",
            "threadId": id,
            "item": {"type": "message", "id": accepted, "role": "user", "content": []},
        }))
        .unwrap();
    assert!(!store.still_queued(&id, &accepted).unwrap());
    let install = crate::app::Install {
        root: root.path().to_owned(),
        resource_dir: root.path().to_owned(),
        system_config_dir: root.path().to_owned(),
        version: "test".to_owned(),
    };
    let state = std::sync::Arc::new(
        crate::app::State::new(install, store, Config::default(), None).unwrap(),
    );
    let events = std::sync::Arc::new(Collected::default());
    let core = crate::app::Core::new(
        state,
        events.clone(),
        std::sync::Arc::new(crate::app::NoopPlatform),
    );
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::DeleteQueued {
            id: id.clone(),
            request: canceled.clone(),
        },
    )
    .await
    .unwrap();
    let queue = events
        .0
        .lock()
        .iter()
        .find(|event| event["kind"] == "queue" && event["threadId"] == id)
        .cloned()
        .expect("the removal publishes the queue");
    assert_eq!(queue["canceled"], json!([canceled]));
    assert_eq!(queue["queued"], json!([]));
    let waiting = enqueue(&mut core.state.store.lock(), "Still waiting");
    let outcomes = core
        .state
        .reader
        .lock()
        .request_outcomes(
            &id,
            &[
                canceled.clone(),
                accepted.clone(),
                waiting.clone(),
                "never-sent".to_owned(),
            ],
        )
        .unwrap();
    assert_eq!(
        serde_json::Value::Object(outcomes),
        json!({
            canceled: "canceled",
            accepted: "accepted",
            waiting: "queued",
            "never-sent": "gone",
        })
    );
    core.state.agent.shutdown();
}

/// `request_outcomes` never answers `gone` for a message the session takes
/// while it reads: the queue row goes and the item comes in one
/// transaction, and the outcome is read in one statement. The take commits
/// from another connection at each step of the read in turn.
#[test]
fn a_message_taken_while_its_outcome_is_read_is_never_gone() {
    let root = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let mut store = Store::open(root.path()).unwrap();
    store
        .create(
            &id,
            "Taken while read",
            Workspace {
                cwd: root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )
        .unwrap();
    let path = store.conn.path().unwrap_or_default().to_owned();
    let mut taken_during_read = 0;
    for step in 1..200 {
        let request = store
            .enqueue_sent(
                &id,
                format!("Step {step}"),
                Vec::new(),
                Vec::new(),
                None,
                None,
            )
            .unwrap()
            .0
            .id;
        let writer = rusqlite::Connection::open(&path).unwrap();
        let (thread, message) = (id.clone(), request.clone());
        let mut calls = 0;
        let mut take = Some(move || {
            let tx = writer.unchecked_transaction().unwrap();
            tx.execute(
                "DELETE FROM queued_messages WHERE thread_id=?1 AND id=?2",
                [&thread, &message],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,'{}',(SELECT coalesce(max(seq),0)+1 FROM items))",
                [&thread, &message],
            )
            .unwrap();
            tx.commit().unwrap();
        });
        store
            .conn
            .progress_handler(
                1,
                Some(move || {
                    calls += 1;
                    if calls == step
                        && let Some(take) = take.take()
                    {
                        take();
                    }
                    false
                }),
            )
            .unwrap();
        let outcome = store
            .request_outcomes(&id, std::slice::from_ref(&request))
            .unwrap();
        store
            .conn
            .progress_handler(0, None::<fn() -> bool>)
            .unwrap();
        let stands = outcome[&request].as_str().unwrap().to_owned();
        assert!(
            stands == "accepted" || stands == "queued",
            "step {step}: {stands}"
        );
        if !store.still_queued(&id, &request).unwrap() && stands == "queued" {
            taken_during_read += 1;
        }
        if store.still_queued(&id, &request).unwrap() {
            // The read finished before this step: every step is covered.
            break;
        }
    }
    assert!(taken_during_read > 0, "a take committed during a read");
}

/// `create_warp` looks every member up before it writes anything, and makes
/// the warp with its members in one transaction: an unknown or deleted
/// member, or one that cannot move, leaves no warp behind and moves no
/// thread, and the threads read meanwhile and the watch digests queued go
/// with the rollback.
#[tokio::test]
async fn a_warp_whose_members_cannot_all_join_is_never_made() -> anyhow::Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let id = |_: ()| uuid::Uuid::new_v4().to_string();
    let (first, gone, parent, child) = (id(()), id(()), id(()), id(()));
    {
        let mut store = core.state.store.lock();
        for (thread, title) in [
            (&first, "First"),
            (&gone, "Gone"),
            (&parent, "Parent"),
            (&child, "Child"),
        ] {
            store.create(thread, title, workspace(root.path()))?;
        }
        store.mark_deleted(&gone)?;
        // A delegated thread shares its parent's warp.
        let family = store.create_warp("Family")?;
        store.assign_warp(&parent, Some(&family.id))?;
        store.assign_warp(&child, Some(&family.id))?;
        store.delegate(&child, &parent)?;
    }
    let before = |core: &crate::app::Core| -> anyhow::Result<_> {
        let store = core.state.store.lock();
        Ok((
            store.warps()?.len(),
            store
                .threads()?
                .into_iter()
                .map(|thread| (thread.id, thread.warp, thread.position))
                .collect::<Vec<_>>(),
            store.watch_outbox.len(),
        ))
    };
    let unchanged = before(&core)?;
    for (members, said) in [
        (
            vec![first.clone(), "no-such-thread".to_owned()],
            "not found",
        ),
        (vec![first.clone(), gone.clone()], "was deleted"),
        // A delegated thread cannot move on its own: found only as the
        // warp is made, after `first` has joined it.
        (vec![first.clone(), child.clone()], "delegated"),
    ] {
        let error = crate::action::dispatch(
            &core,
            Actor::User,
            Action::CreateWarp {
                name: "Crew".to_owned(),
                threads: members,
                color: Some(3),
                budget_limit: None,
            },
        )
        .await
        .expect_err("the warp cannot take every member");
        assert!(format!("{error:#}").contains(said), "{error:#}");
        assert_eq!(before(&core)?, unchanged, "{said}: something was written");
        // Read anew, not from what the rollback left cached.
        let store = core.state.store.lock();
        assert!(store.warps()?.iter().all(|warp| warp.name != "Crew"));
        assert_eq!(store.thread(&first)?.warp, None, "{said}");
    }
    // Every member found and movable: the warp is made, with them.
    let made = crate::action::dispatch(
        &core,
        Actor::User,
        Action::CreateWarp {
            name: "Crew".to_owned(),
            threads: vec![first.clone(), parent.clone()],
            color: None,
            budget_limit: None,
        },
    )
    .await?;
    let warp = made["id"].as_str().expect("the warp's id").to_owned();
    let store = core.state.store.lock();
    assert_eq!(store.thread(&first)?.warp.as_deref(), Some(warp.as_str()));
    assert_eq!(
        store.thread(&child)?.warp.as_deref(),
        Some(warp.as_str()),
        "with its parent"
    );
    Ok(())
}

/// A deleted thread is never moved, nor used as where a warp drops.
#[tokio::test]
async fn a_deleted_thread_is_neither_moved_nor_a_drop_target() -> anyhow::Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let (kept, gone) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let warp = {
        let mut store = core.state.store.lock();
        store.create(&kept, "Kept", workspace(root.path()))?;
        store.create(&gone, "Gone", workspace(root.path()))?;
        let warp = store.create_warp("Crew")?;
        store.assign_warp(&kept, Some(&warp.id))?;
        store.mark_deleted(&gone)?;
        warp
    };
    let order = |core: &crate::app::Core| -> anyhow::Result<Vec<_>> {
        Ok(core
            .state
            .store
            .lock()
            .threads()?
            .into_iter()
            .map(|thread| (thread.id, thread.warp, thread.position))
            .collect())
    };
    let unchanged = order(&core)?;
    let error = crate::action::dispatch(
        &core,
        Actor::User,
        Action::AssignWarp {
            id: gone.clone(),
            warp: Some(warp.id.clone()),
        },
    )
    .await
    .expect_err("a deleted thread is not moved");
    assert!(format!("{error:#}").contains("was deleted"), "{error:#}");
    let error = crate::action::dispatch(
        &core,
        Actor::User,
        Action::MoveWarp {
            warp: warp.id.clone(),
            placement: Placement::Active,
            before: Some(gone.clone()),
            anchor: Default::default(),
        },
    )
    .await
    .expect_err("a deleted thread is not a drop target");
    assert!(
        format!("{error:#}").contains("is not outside warp"),
        "{error:#}"
    );
    assert_eq!(order(&core)?, unchanged, "something moved");
    Ok(())
}

/// Where a thread or warp lands is counted among the threads the sidebar
/// shows: a deleted thread is never the target a warp is raised above, and
/// holds no place in a move's position.
#[tokio::test]
async fn deleted_threads_hold_no_place_in_a_move() -> anyhow::Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let new = || uuid::Uuid::new_v4().to_string();
    let shown = |core: &crate::app::Core, placement: Placement| -> anyhow::Result<Vec<String>> {
        let mut threads: Vec<_> = core
            .state
            .store
            .lock()
            .threads()?
            .into_iter()
            .filter(|thread| thread.placement == placement && !thread.deleted)
            .collect();
        threads.sort_by_key(|thread| thread.position);
        Ok(threads.into_iter().map(|thread| thread.id).collect())
    };

    // Retired, in order: a deleted thread, another, and the one a warp takes
    // to the top.
    let (deleted, other, target) = (new(), new(), new());
    let warp = {
        let mut store = core.state.store.lock();
        for id in [&deleted, &other, &target] {
            store.create(id, "Retired", workspace(root.path()))?;
            let mut thread = store.thread(id)?;
            thread.placement = Placement::Retired;
            store.save_thread(&thread)?;
        }
        store.mark_deleted(&deleted)?;
        let warp = store.create_warp("Crew")?;
        store.assign_warp_first(&target, &warp.id)?;
        warp
    };
    assert_eq!(
        shown(&core, Placement::Retired)?,
        [target.clone(), other.clone()]
    );
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.thread(&target)?.warp.as_deref(),
            Some(warp.id.as_str())
        );
        assert_eq!(
            store.thread(&deleted)?.warp,
            None,
            "the deleted thread untouched"
        );
    }

    // Retired, where a deleted thread stays, in order: one, a deleted
    // thread, two, three. Three moved to the end of what the sidebar shows
    // there stays last.
    let (one, gone, two, three) = (new(), new(), new(), new());
    {
        let mut store = core.state.store.lock();
        for id in [&one, &gone, &two, &three] {
            store.create(id, "Retired", workspace(root.path()))?;
            let mut thread = store.thread(id)?;
            thread.placement = Placement::Retired;
            store.save_thread(&thread)?;
        }
        store.mark_deleted(&gone)?;
    }
    let before = shown(&core, Placement::Retired)?;
    crate::action::dispatch(
        &core,
        Actor::User,
        Action::MoveThread {
            id: three.clone(),
            position: before.iter().filter(|id| **id != three).count(),
            warp: None,
            raise_only: false,
        },
    )
    .await?;
    let retired = shown(&core, Placement::Retired)?;
    assert_eq!(retired.last(), Some(&three), "{retired:?}");
    assert!(
        retired.iter().position(|id| *id == one) < retired.iter().position(|id| *id == two),
        "{retired:?}"
    );
    Ok(())
}

#[tokio::test]
async fn flag_schema_version_protects_rollback_while_flagged_threads_exist() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let user_version = |store: &Store| -> anyhow::Result<i64> {
        Ok(store
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    };
    assert_eq!(user_version(&store)?, 2);

    let id = uuid::Uuid::new_v4().to_string();
    store.create(&id, "Flagged", workspace(root.path()))?;
    assert_eq!(user_version(&store)?, 2);

    store.set_flag(&id, "private", true)?;
    assert_eq!(
        user_version(&store)?,
        3,
        "setting a thread flag must bump PRAGMA user_version to 3"
    );

    // Reopening with the current store accepts version 3 and keeps it at 3.
    drop(store);
    let mut store = Store::open(root.path())?;
    assert_eq!(user_version(&store)?, 3);

    // Clearing the flag drops user_version back to 2 for ordinary rollback.
    store.set_flag(&id, "private", false)?;
    assert_eq!(user_version(&store)?, 2);

    // Re-flag, retire, and delete: stays version 3 until purged!
    store.set_flag(&id, "private", true)?;
    assert_eq!(user_version(&store)?, 3);
    let mut thread = store.thread(&id)?;
    thread.placement = Placement::Retired;
    store.save_thread(&thread)?;
    store.delete_thread(&id)?;
    assert_eq!(
        user_version(&store)?,
        3,
        "deleted-but-unpurged flagged thread must keep user_version at 3"
    );

    let (core, _) = collecting_core(root.path(), store);
    assert!(crate::purge::purge(&core, &id, usize::MAX)?);
    assert_eq!(
        user_version(&core.state.store.lock())?,
        2,
        "purging the last flagged thread returns user_version to 2"
    );

    // Receiving a flagged replica from another host also bumps user_version to 3.
    let remote_root = tempfile::tempdir()?;
    let mut remote = Store::open(remote_root.path())?;
    let replica_id = uuid::Uuid::new_v4().to_string();
    remote.create(&replica_id, "Replica", workspace(remote_root.path()))?;
    let replica = remote.set_flag(&replica_id, "private", true)?;
    core.state.store.lock().replica_put_thread(&replica)?;
    assert_eq!(user_version(&core.state.store.lock())?, 3);

    // Failure injection: if PRAGMA user_version sync fails during save_thread or
    // replica_put_thread, the thread write must roll back atomically so no flagged
    // thread is ever committed at user_version=2.
    {
        let fail_root = tempfile::tempdir()?;
        let mut fail_store = Store::open(fail_root.path())?;
        let tid = uuid::Uuid::new_v4().to_string();
        fail_store.create(&tid, "Atomic Fence", workspace(fail_root.path()))?;
        assert_eq!(user_version(&fail_store)?, 2);

        crate::store::fail_next_flag_schema_sync(true);
        assert!(fail_store.set_flag(&tid, "private", true).is_err());
        assert!(
            fail_store.thread(&tid)?.flags.is_empty(),
            "save_thread must roll back flag write when user_version sync fails"
        );
        assert_eq!(user_version(&fail_store)?, 2);

        let remote_root = tempfile::tempdir()?;
        let mut remote = Store::open(remote_root.path())?;
        let rid = uuid::Uuid::new_v4().to_string();
        remote.create(&rid, "Remote Flagged", workspace(remote_root.path()))?;
        let flagged_replica = remote.set_flag(&rid, "private", true)?;

        crate::store::fail_next_flag_schema_sync(true);
        assert!(fail_store.replica_put_thread(&flagged_replica).is_err());
        assert!(
            fail_store.find_thread(&rid)?.is_none(),
            "replica_write must roll back flagged replica when user_version sync fails"
        );
        assert_eq!(user_version(&fail_store)?, 2);
    }

    // Importing an unrecognized flagged manifest fails closed and leaves destination at v2.
    let manifest = remote.manifest(&replica_id)?;
    let dest_root = tempfile::tempdir()?;
    let mut dest = Store::open(dest_root.path())?;
    assert_eq!(user_version(&dest)?, 2);
    assert!(
        dest.import_thread(&manifest, &remote.host, "Other")
            .is_err()
    );
    assert_eq!(user_version(&dest)?, 2);

    let plan_details: Vec<String> = dest
        .conn
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT EXISTS(
                 SELECT 1 FROM threads
                 WHERE json_type(body,'$.flags')='array'
                   AND json_array_length(body,'$.flags')>0
                   AND NOT (
                       json_extract(body,'$.deleted')=1
                       AND id IN (SELECT thread_id FROM purged_threads)
                   )
             )",
        )?
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(
        plan_details
            .iter()
            .any(|detail| detail.contains("threads_flagged")),
        "flag schema query must use the threads_flagged partial index, got: {plan_details:?}"
    );
    Ok(())
}

#[test]
fn only_structured_notice_tick_enables_silent_folding_never_identical_user_text()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = crate::store_tests::create(&mut store, root.path())?;
    let exact_tick_text = "Tick: no event woke you for 60 minutes. Read your scratchpad.";

    // 1. A real scheduled `Notice::Tick` enables silent folding.
    let tick = store.enqueue_reminder(&id, crate::message::Notice::Tick { minutes: 60 })?;
    assert!(
        crate::action::is_silent_fold_tick(&tick, &[]),
        "structured Notice::Tick must enable fold_if_silent"
    );

    // 2. A user message carrying the EXACT identical tick text MUST NOT fold.
    let user_same_text = store.enqueue(&id, exact_tick_text.into(), Vec::new(), Vec::new())?;
    assert!(
        !crate::action::is_silent_fold_tick(&user_same_text, &[]),
        "human user message with identical tick text must NEVER enable fold_if_silent"
    );

    // 3. A `Notice::Reminder` carrying identical tick text MUST NOT fold.
    let reminder_same_text = store.enqueue_reminder(
        &id,
        crate::message::Notice::Reminder {
            text: exact_tick_text.into(),
        },
    )?;
    assert!(
        !crate::action::is_silent_fold_tick(&reminder_same_text, &[]),
        "Notice::Reminder with identical tick text must NEVER enable fold_if_silent"
    );

    // 4. An unstructured legacy scheduled row (`message: None`) MUST NOT fold by wording.
    let mut legacy = tick.clone();
    legacy.message = None;
    assert!(
        !crate::action::is_silent_fold_tick(&legacy, &[]),
        "unstructured message=None row must NEVER trigger prompt-text matching"
    );
    Ok(())
}

/// A tick, and a persistent thread's reminder, join a turn under way
/// quietly (running, or waiting on an approval by delivery); anything else,
/// or a thread with no turn under way, takes a turn of its own.
#[test]
fn ticks_and_persistent_reminders_join_a_turn_under_way_quietly() -> anyhow::Result<()> {
    use crate::{action::joins_quietly, message::Notice, model::Persistence};
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = crate::store_tests::create(&mut store, root.path())?;
    let tick = store.enqueue_reminder(&id, Notice::Tick { minutes: 60 })?;
    let reminder = store.enqueue_reminder(
        &id,
        Notice::Reminder {
            text: "Check the rollout".into(),
        },
    )?;
    let typed = store.enqueue(&id, "Check the rollout".into(), Vec::new(), Vec::new())?;
    let mut thread = store.thread(&id)?;
    thread.persistent = Some(Persistence::new(600));
    for (status, joins) in [
        (Status::Running, true),
        (Status::Waiting, true),
        (Status::Idle, false),
        (Status::Delegating, false),
    ] {
        thread.status = status;
        assert_eq!(joins_quietly(&thread, &tick), joins, "{status:?}");
        assert_eq!(joins_quietly(&thread, &reminder), joins, "{status:?}");
        assert!(!joins_quietly(&thread, &typed), "{status:?}");
    }
    thread.status = Status::Running;
    thread.memory_agent = true;
    assert!(!joins_quietly(&thread, &reminder));
    thread.memory_agent = false;
    thread.persistent = None;
    assert!(!joins_quietly(&thread, &reminder));
    assert!(joins_quietly(&thread, &tick));
    Ok(())
}

#[test]
fn set_code_mode_requires_code_mode_capability() {
    let req = crate::session::Request::Act {
        action: crate::action::Action::SetCodeMode {
            id: "t1".into(),
            code_mode: true,
        },
    };
    assert_eq!(req.requires(), Some(crate::link::CODE_MODE));
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::CODE_MODE));
}
