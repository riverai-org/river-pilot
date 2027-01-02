//! Every request declares whether it may run twice (`session::Replay`):
//! each kind of request and action in an exhaustive match, and each backend
//! method and workflow operation in a table, which is also the list of the
//! methods there are: the dispatcher that would answer any other name
//! (`session::backend`, `workflow::execute`, `workflow::execute_in_turn`)
//! refuses it as unknown before anything runs it, whatever path the call
//! came by.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    action::{Action, Actor},
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    session::{BACKEND_REPLAY, Request, handle_in},
    store::Store,
};

/// What `Request::replay_safe` answered before every method declared it,
/// kept to show that declaring changed nothing else.
fn replay_safe_before(request: &Request) -> bool {
    match request {
        Request::Snapshot
        | Request::SnapshotSince { .. }
        | Request::Pull { .. }
        | Request::Rows
        | Request::Views
        | Request::TranscriptPage { .. }
        | Request::ListWorkspaceFiles { .. }
        | Request::ResolveWorkspaceBasenames { .. }
        | Request::ClassifyPath { .. }
        | Request::FileRemoteUrl { .. }
        | Request::PathHash { .. }
        | Request::CancelPathHash { .. }
        | Request::PreviewDocument { .. }
        | Request::ReadDocument { .. }
        | Request::ReadImage { .. }
        | Request::ReadAttachmentPreview { .. }
        | Request::ReadAttachmentSlice { .. }
        | Request::ReadMediaSlice { .. }
        | Request::ReadPdfSlice { .. }
        | Request::Focus { .. }
        | Request::Ping { .. }
        | Request::HostRunStop { .. }
        | Request::PeerAnswer { .. } => true,
        // Legacy telemetry requests: accepted and ignored as no-ops.
        Request::ProcessSample {} | Request::UsageEvents {} | Request::UsageState => true,
        Request::LinkedSignIn { op } => {
            matches!(**op, crate::linked_sign_in::Op::Standing { .. })
        }
        Request::Act { action } => matches!(
            action,
            Action::Send {
                request: Some(_),
                ..
            } | Action::SendQueued { .. }
                | Action::SelectThread { .. }
                | Action::SaveDraft { .. }
                | Action::SetTitle { .. }
                | Action::SetModel { .. }
                | Action::SetUnread { .. }
                | Action::SetPlacement { .. }
                | Action::SetHold { .. }
                | Action::SetInstructions { .. }
                | Action::SetCodeMode { .. }
                | Action::KillRequest { .. }
                | Action::SetUsage {}
        ),
        Request::Workflow { operation, .. } => matches!(
            operation.as_str(),
            "details"
                | "activity"
                | "analytics"
                | "status_activity"
                | "plans"
                | "pr_index"
                | "pr_preview"
                | "github_repositories"
                | "github_commits"
                | "projects"
                | "thread_diff"
                | "thread_prs"
                | "answer_question"
                | "resolved_decisions"
        ),
        Request::Backend { method, .. } => matches!(
            method.as_str(),
            "models"
                | "model_route"
                | "model_availability"
                | "check_provider"
                | "github_cli_status"
                | "search_threads"
                | "context"
                | "welcome_connectivity"
                | "process_memory"
                | "thread_host"
        ),
        _ => false,
    }
}

/// The backend methods made replay-safe once every method declared it; each
/// only reads.
const NOW_SAFE: [&str; 7] = [
    "provider_presets",
    "linked_sign_ins",
    "sign_in_status",
    "worktree_directory",
    "worktree_cleanup_report",
    "hosts",
    "sounds",
];

/// Backend methods added since every method declared its replay, which no
/// earlier daemon answered; each only reads, so each is safe.
const ADDED_SAFE: [&str; 10] = [
    "list_dir",
    "waiting",
    "tool_output",
    "host_iroh_status",
    "host_iroh_probe",
    "provider_offer",
    "extension_metadata",
    "team.shares.list",
    "team.metrics",
    "team.directory.status",
];

/// Workflow operations added since every method declared its replay, which no
/// earlier daemon answered; each only reads, so each is safe.
const ADDED_WORKFLOW_SAFE: [&str; 4] = [
    "thread_answers",
    "share_providers",
    "share_list",
    "share_preview",
];

/// The variant names serde knows for an enum tagged by `tag`, from the
/// error naming them when it meets one it does not know.
fn variants<T: serde::de::DeserializeOwned>(tag: &str) -> BTreeSet<String> {
    let Err(error) = serde_json::from_value::<T>(json!({ tag: "no-such-variant" })) else {
        panic!("a variant named no-such-variant");
    };
    let error = error.to_string();
    let (_, expected) = error
        .split_once("expected one of ")
        .unwrap_or_else(|| panic!("{error}"));
    expected
        .split(", ")
        .map(|name| name.trim_matches('`').to_owned())
        .collect()
}

/// One of every action, and a send of no message request.
fn actions() -> Vec<Action> {
    [
        json!({"action": "select_thread", "id": null}),
        json!({"action": "set_model", "id": "t", "model": "m", "effort": "high", "window": 0}),
        json!({"action": "set_title", "id": "t", "title": "x"}),
        json!({"action": "set_unread", "id": "t", "unread": false}),
        json!({"action": "dismiss_need", "id": "t", "need": "n"}),
        json!({"action": "restore_need", "id": "t", "need": "n"}),
        json!({"action": "complete_need", "id": "t", "need": "n"}),
        json!({"action": "dismiss_alert", "id": "t", "item": "i"}),
        json!({"action": "dismiss_error", "id": "t", "item": "i"}),
        json!({"action": "report_error", "id": "t", "error": "e"}),
        json!({"action": "dismiss_notice", "notice": "n"}),
        json!({"action": "set_instructions", "id": "t", "instructions": "x"}),
        json!({"action": "set_scratchpad", "id": "t", "text": "x", "revision": 0}),
        json!({"action": "open_document", "id": "t", "document": "d"}),
        json!({"action": "move_thread", "id": "t", "position": 0}),
        json!({"action": "move_warp", "warp": "w", "placement": "active", "before": null}),
        json!({"action": "create_warp", "name": "w", "threads": []}),
        json!({"action": "update_warp", "warp": "w", "name": "Payments", "color": null}),
        json!({"action": "memory", "op": {"op": "list"}}),
        json!({"action": "daily", "op": {"op": "read"}}),
        json!({"action": "assign_warp", "id": "t", "warp": null}),
        json!({"action": "delete_warp", "warp": "w"}),
        json!({"action": "finish_delegation", "id": "t"}),
        json!({"action": "make_independent", "id": "t"}),
        json!({"action": "set_parent", "id": "t", "parent": "p"}),
        json!({"action": "fork_thread", "id": "t"}),
        json!({"action": "fork_to_host", "id": "t", "host": "h"}),
        json!({"action": "close_thread", "id": "t"}),
        json!({"action": "delete_thread", "id": "t"}),
        json!({"action": "set_placement", "id": "t", "placement": "backlog"}),
        json!({"action": "place_with_undo", "id": "t", "from": "active", "placement": "backlog", "token": "u", "at": 1}),
        json!({"action": "undo_placement", "id": "t", "token": "u", "at": 2}),
        json!({"action": "set_hold", "id": "t", "hold": "waiting"}),
        json!({"action": "set_waiting", "id": "t", "thread": "c"}),
        json!({"action": "set_reports_to", "id": "t", "thread": "c"}),
        json!({"action": "set_persistent", "id": "t", "persistent": null}),
        json!({"action": "set_delegate", "id": "t", "delegate": true}),
        json!({"action": "set_code_mode", "id": "t", "codeMode": true}),
        json!({"action": "set_flag", "id": "t", "flag": "f", "enabled": true}),
        json!({"action": "save_draft", "id": "t", "draft": "x", "scroll": null}),
        json!({"action": "send", "id": "t", "prompt": "hi", "skills": [], "attachments": []}),
        json!({"action": "send", "id": "t", "request": "r", "prompt": "hi", "skills": [], "attachments": []}),
        json!({"action": "resume", "id": "t", "request": "r"}),
        json!({"action": "edit_queued", "id": "t", "request": "r", "editing": true}),
        json!({"action": "delete_queued", "id": "t", "request": "r"}),
        json!({"action": "send_queued", "id": "t", "request": "r", "delivery": "now"}),
        json!({"action": "stop", "id": "t"}),
        json!({"action": "roll", "id": "t"}),
        json!({"action": "stop_all"}),
        json!({"action": "resume_all"}),
        json!({"action": "kill_thread", "id": "t"}),
        json!({"action": "kill_thread_and_tools", "id": "t"}),
        json!({"action": "kill_request", "id": "t", "kill": "k", "at": 0}),
        json!({"action": "cancel_tool", "id": "t", "call": "c"}),
        json!({"action": "approve", "id": "t", "request": "r", "allow": true}),
        json!({"action": "revoke_grant", "id": "t", "rule": "shell"}),
        json!({"action": "set_view", "patch": {}}),
        json!({"action": "set_config", "patch": {"keepAwake": false}}),
        json!({"action": "set_usage", "on": false, "base": 1}),
        json!({"action": "preview_sound", "sound": "s"}),
    ]
    .into_iter()
    .map(|row| {
        serde_json::from_value(row.clone()).unwrap_or_else(|error| panic!("{row}: {error}"))
    })
    .collect()
}

/// One of every request: each action, backend method and workflow operation,
/// a name that is none of these, and two of the three
/// linked sign-in ops (the third, a hand-off, is checked by
/// `the_wire_names_each_op_and_never_shows_a_token`).
fn requests() -> Vec<Request> {
    let path = |path: &str| (path.to_owned(), "/".to_owned(), None::<String>);
    let (p, cwd, host) = path("/notes.md");
    let mut requests = vec![
        Request::Snapshot,
        Request::Rows,
        Request::Views,
        Request::TranscriptPage {
            thread_id: "t".into(),
            before: None,
            allow_stale: false,
            lean: false,
        },
        Request::TranscriptRange {
            thread_id: "t".into(),
            from: Some(1),
            through: None,
            item: None,
            lean: false,
        },
        Request::ItemsSince {
            thread_id: "t".into(),
            after_seq: 0,
            refresh: Vec::new(),
            gone_after: None,
            confirm: Vec::new(),
            limit_bytes: None,
            changed: false,
        },
        Request::SnapshotSince {
            generation: "g".into(),
            after: 0,
            refresh: Vec::new(),
            need_digests: None,
            repos_digest: None,
        },
        Request::Pull {
            call: "sync".into(),
            args: json!({}),
            bulk: false,
        },
        Request::Command {
            command: crate::receipts::Command {
                id: "c".into(),
                at: 0,
            },
            run: Box::new(Request::Act {
                action: Action::SetTitle {
                    id: "t".into(),
                    title: "x".into(),
                },
            }),
        },
        Request::ListWorkspaceFiles {
            known: None,
            cwd: cwd.clone(),
            host: host.clone(),
        },
        Request::ResolveWorkspaceBasenames {
            cwd: cwd.clone(),
            names: vec!["Markdown.tsx".into()],
            host: host.clone(),
        },
        Request::ClassifyPath {
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
        },
        Request::FileRemoteUrl {
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
        },
        Request::PathHash {
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
            call: Some("c".into()),
        },
        Request::CancelPathHash {
            call: "c".into(),
            host: host.clone(),
        },
        Request::PreviewDocument {
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
        },
        Request::ReadDocument {
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
        },
        Request::ReadImage {
            known: None,
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
        },
        Request::ReadAttachmentPreview {
            known: None,
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
        },
        Request::ReadAttachmentSlice {
            path: p.clone(),
            offset: 0,
            length: 4096,
        },
        Request::ReadMediaSlice {
            path: p.clone(),
            cwd: cwd.clone(),
            offset: 0,
            length: 4096,
            host: host.clone(),
        },
        Request::ReadPdfSlice {
            path: p.clone(),
            cwd: cwd.clone(),
            offset: 0,
            length: 4096,
            host: host.clone(),
        },
        Request::WriteDocument {
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
            content: "x".into(),
            hash: "h".into(),
        },
        Request::RenameDocument {
            path: p.clone(),
            cwd: cwd.clone(),
            host: host.clone(),
            name: "n".into(),
        },
        Request::WatchDocument {
            path: p,
            cwd,
            host: host.clone(),
            token: "w".into(),
        },
        Request::UnwatchDocument { token: "w".into() },
        Request::SaveAttachment {
            name: "a.png".into(),
            media_type: "image/png".into(),
            host: host.clone(),
            bytes: Vec::new(),
            bytes_base64: None,
        },
        Request::OpenAttachment { path: "/a".into() },
        Request::PeerEvent {
            id: "e".into(),
            body: json!({}),
        },
        Request::Warp {
            caller: "c".into(),
            input: json!({}),
        },
        Request::PeerAnswer {
            caller: "c".into(),
            thread_id: "t".into(),
            id: "q".into(),
            answers: BTreeMap::new(),
        },
        Request::ImportThread {
            manifest: Value::Null,
            offer: None,
            has_flags: false,
            has_no_trace: false,
        },
        Request::HandoffOffer {
            token: "o".into(),
            has_flags: false,
            has_no_trace: false,
        },
        Request::ScriptEvent {
            thread_id: "t".into(),
            label: None,
            kind: crate::delegation::PeerKind::default(),
            text: "x".into(),
        },
        Request::HostRun {
            host,
            id: String::new(),
            command: "true".into(),
            stdin: String::new(),
            timeout_secs: 1,
        },
        Request::HostRunStop { id: "r".into() },
        serde_json::from_value(json!({
            "request": "usage_events",
            "os": "mac",
            "events": [{"name": "app_opened", "at": 0, "v": 1}],
        }))
        .expect("usage events"),
        Request::UsageState,
        Request::SimulatorConsent {
            op: "local_check".into(),
            udid: None,
            allowed: None,
            enabled: None,
            local_probe: "00000000-0000-4000-8000-000000000000".into(),
        },
        Request::SimulatorLifecycle {
            op: "boot".into(),
            udid: Some("android:Pixel".into()),
            owner: "pane:00000000-0000-4000-8000-000000000000".into(),
            generation: None,
            local_probe: None,
            thread: None,
        },
        serde_json::from_value(json!({
            "request": "process_sample",
            "sample": {"component": "app", "pid": 1, "cpuMs": 0, "rssBytes": 0},
        }))
        .expect("a process sample"),
        Request::Focus {
            focused: true,
            thread: None,
        },
        Request::LinkedSignIn {
            op: Box::new(crate::linked_sign_in::Op::Standing {
                account: "a".into(),
                issuer: "https://auth.example".into(),
                client_id: "river-pilot".into(),
                explicit: false,
                epoch: None,
                handoff: None,
            }),
        },
        Request::LinkedSignIn {
            op: Box::new(crate::linked_sign_in::Op::Release {
                account: "a".into(),
            }),
        },
        Request::PhonePairOffer {
            public_key: "key".into(),
        },
        Request::Ping {
            sent_at: "now".into(),
        },
        Request::SuggestNextMessage {
            thread_id: "t".into(),
            reply_seq: 1,
        },
        Request::NextMessageDebug {
            thread_id: Some("t".into()),
            refresh: true,
        },
        Request::SetNextMessagePrefetch {
            enabled: true,
            seq: 1,
        },
    ];
    requests.extend(actions().into_iter().map(|action| Request::Act { action }));
    let backend = BACKEND_REPLAY
        .iter()
        .map(|(method, _)| *method)
        .chain(["no_such_method"]);
    requests.extend(backend.map(|method| Request::Backend {
        method: method.into(),
        params: Value::Null,
    }));
    let operations = crate::workflow::REPLAY
        .iter()
        .map(|(operation, _)| *operation)
        .chain(["no_such_operation"]);
    requests.extend(operations.map(|operation| Request::Workflow {
        thread_id: "t".into(),
        operation: operation.into(),
        input: None,
    }));
    requests
}

/// Declaring every method's replay changed what one answers only for the
/// seven read-only backend methods now safe (`NOW_SAFE`); every other
/// request, action, method and operation answers as it did, and a method
/// added since that only reads (`ADDED_SAFE`) is safe. One of each kind of
/// request and action is checked.
#[test]
fn every_request_replays_as_it_did_but_methods_that_only_read() {
    let requests = requests();
    let tags = |requests: &[Request], tag: &str| -> BTreeSet<String> {
        requests
            .iter()
            .map(|request| {
                let wire = serde_json::to_value(request).unwrap();
                let wire = if tag == "action" {
                    &wire["action"]
                } else {
                    &wire
                };
                wire[tag].as_str().unwrap().to_owned()
            })
            .collect()
    };
    assert_eq!(tags(&requests, "request"), variants::<Request>("request"));
    let acts: Vec<Request> = requests
        .iter()
        .filter(|request| matches!(request, Request::Act { .. }))
        .cloned()
        .collect();
    assert_eq!(tags(&acts, "action"), variants::<Action>("action"));
    let mut changed = Vec::new();
    for request in &requests {
        let now = request.replay_safe();
        // These actions postdate the baseline. The first two commit with
        // their receipt; the last writes the same value again.
        if let Request::Act {
            action:
                Action::PlaceWithUndo { .. } | Action::UndoPlacement { .. } | Action::SetWaiting { .. },
        } = request
        {
            assert!(now, "{request:?} must be replay-safe");
        } else if let Request::TranscriptRange { .. } = request {
            // It postdates the baseline and only reads.
            assert!(now, "{request:?} must be replay-safe");
        } else if replay_safe_before(request) != now {
            changed.push(request.clone());
        }
    }
    let changed: Vec<String> = changed
        .into_iter()
        .map(|request| match request {
            Request::Backend { method, .. }
            | Request::Workflow {
                operation: method, ..
            } if !replay_safe_before(&Request::Backend {
                method: method.clone(),
                params: Value::Null,
            }) =>
            {
                method
            }
            other => panic!("{other:?} answers {} now", other.replay_safe()),
        })
        .collect();
    // And a name no table declares, which the gate refuses before anything
    // runs, so sending it again is answered the same way.
    let mut expected: Vec<&str> = BACKEND_REPLAY
        .iter()
        .map(|(method, _)| *method)
        .filter(|method| NOW_SAFE.contains(method) || ADDED_SAFE.contains(method))
        .collect();
    expected.push("no_such_method");
    expected.extend(
        crate::workflow::REPLAY
            .iter()
            .map(|(operation, _)| *operation)
            .filter(|operation| ADDED_WORKFLOW_SAFE.contains(operation)),
    );
    expected.push("no_such_operation");
    assert_eq!(changed, expected);
}

/// What the gate refuses as unknown, for each kind of call: the words a
/// client takes for an older daemon.
fn unknown(error: &str) -> bool {
    [
        "Unknown backend operation: ",
        "Unknown River Pilot operation: ",
        "Unknown phones call: ",
        "Unknown Daily operation: ",
    ]
    .iter()
    .any(|unknown| error.starts_with(unknown))
}

struct Silent;

impl Events for Silent {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

/// A core under `root` with no providers and no sign-ins, so no method it
/// answers asks a model or a server anything.
fn quiet_core(root: &std::path::Path) -> Result<Core> {
    let config = Config {
        providers: Vec::new(),
        ..Config::default()
    };
    Ok(Core::new(
        Arc::new(State::new(
            Install {
                root: root.into(),
                resource_dir: root.into(),
                system_config_dir: root.into(),
                version: "test-build".into(),
            },
            Store::open(root)?,
            config,
            None,
        )?),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

/// What `request` is answered with from this computer's user; a call that
/// takes longer than a minute was answered by some method, not refused.
async fn asked(core: &Core, request: Request) -> Result<Value> {
    tokio::time::timeout(
        Duration::from_secs(60),
        handle_in(core, Actor::User, request, None),
    )
    .await
    .unwrap_or(Ok(Value::Null))
}

/// The names behind a test-only arm of each shape a method could be
/// answered by and no table declares (`session::backend` and the arms past
/// its checks, `workflow::execute`): a guard naming two, an early return
/// before the match, a guard on a bound name, and a workflow arm.
const BYPASSES: [(&str, &str); 6] = [
    ("backend", "review_guarded_one"),
    ("backend", "review_guarded_two"),
    ("backend", "review_early_operation"),
    ("backend", "review_undeclared_operation_one"),
    ("backend", "review_undeclared_operation_two"),
    ("workflow", "review_undeclared_workflow"),
];

fn bypass(kind: &str, name: &str) -> Request {
    match kind {
        "backend" => Request::Backend {
            method: name.into(),
            params: Value::Null,
        },
        _ => Request::Workflow {
            thread_id: "t".into(),
            operation: name.into(),
            input: None,
        },
    }
}

/// A method or operation no table declares is refused as unknown before
/// anything answers it, whatever shape of arm would: each name here has a
/// test-only arm that answers it if reached. The refusal says it did not
/// run, never that it may have (`link::REPLAY_UNKNOWN`), and sending it
/// again is answered the same way.
#[tokio::test]
async fn an_undeclared_method_is_refused_as_unknown_before_any_arm_answers_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    for (kind, name) in BYPASSES {
        let refused = asked(&core, bypass(kind, name)).await;
        let expected = match kind {
            "backend" => format!("Unknown backend operation: {name}"),
            _ => format!("Unknown River Pilot operation: {name}"),
        };
        match refused {
            Err(error) => assert_eq!(format!("{error:#}"), expected),
            Ok(answer) => panic!("{name} was answered, with {answer}"),
        }
        assert!(bypass(kind, name).replay_safe(), "{name}");
    }
    Ok(())
}

/// What a call refused before anything ran it was refused with.
fn refusal(result: Result<Value>) -> String {
    match result {
        Ok(answer) => panic!("answered, with {answer}"),
        Err(error) => format!("{error:#}"),
    }
}

// An operation no table declares is refused on every path that dispatches
// one, not only a link's (`handle_in`): each test below takes one, where a
// name would run if reached: the test-only arms answer, and the declared
// operations taken out of their table (`workflow::undeclare`) write.

/// The daemon's own calls, as a warp's, a phone's new thread or a
/// reminder's, go straight to `workflow::execute`.
#[tokio::test]
async fn an_undeclared_operation_the_daemon_calls_itself_is_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    let direct = crate::workflow::execute(
        &core,
        "no-such-thread",
        "review_undeclared_workflow",
        json!({}),
        false,
    )
    .await;
    assert_eq!(
        refusal(direct),
        "Unknown River Pilot operation: review_undeclared_workflow"
    );
    Ok(())
}

/// `session::backend` refuses an undeclared method itself, ahead of its
/// arms, however it is called.
#[tokio::test]
async fn an_undeclared_method_is_refused_by_the_backend_dispatcher_itself() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    let direct =
        crate::session::backend(&core, &Actor::User, "review_early_operation", Value::Null).await;
    assert_eq!(
        refusal(direct),
        "Unknown backend operation: review_early_operation"
    );
    Ok(())
}

/// The agent's own turn (`workflow::execute_in_turn`): the memory tools it
/// answers itself, and the rest it hands to `execute`, here the scratchpad,
/// which would be written.
#[tokio::test]
async fn an_undeclared_tool_the_agent_calls_in_its_turn_is_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    let id = crate::stop_all_tests::create(&mut core.state.store.lock(), "Gated")?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.active_turn = true;
        store.save_thread(&thread)?;
    }
    let _undeclared = crate::workflow::undeclare::names(&[
        "scratchpad",
        crate::tools::REMEMBER,
        crate::tools::FORGET,
    ]);
    for operation in ["scratchpad", crate::tools::REMEMBER, crate::tools::FORGET] {
        let input = json!({"revision": 0, "text": "an undeclared tool wrote this"});
        let refused = crate::workflow::execute_in_turn(&core, &id, operation, input, None).await;
        assert_eq!(
            refusal(refused),
            format!("Unknown River Pilot operation: {operation}")
        );
    }
    assert_eq!(core.state.store.lock().thread(&id)?.scratchpad, "");
    Ok(())
}

/// The agent's `simulator` tool, in its own turn, reaches the tool through
/// the gate: where no local simulator runs it answers so, never that the
/// operation is unknown, and where one does it lists the simulators.
#[tokio::test]
async fn the_agents_simulator_call_reaches_the_tool_in_its_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    let id = crate::stop_all_tests::create(&mut core.state.store.lock(), "Simulator")?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.active_turn = true;
        store.save_thread(&thread)?;
    }
    let answer = crate::workflow::execute_in_turn(
        &core,
        &id,
        crate::tools::SIMULATOR,
        json!({"action": "list"}),
        None,
    )
    .await;
    if cfg!(target_os = "macos") || crate::simulator::tool::available() {
        // Listed or not, it is the tool that answers.
        if let Err(error) = &answer {
            assert!(!unknown(&format!("{error:#}")), "{error:#}");
        }
    } else {
        assert_eq!(
            refusal(answer),
            "local simulators are only supported on macOS (Xcode / Android SDK) and Linux (Android SDK)"
        );
    }
    Ok(())
}

/// A phone's calls (`remote_control::answer`), here its dismissal of a
/// question.
#[tokio::test]
async fn an_undeclared_operation_a_phone_calls_is_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    let id = crate::stop_all_tests::create(&mut core.state.store.lock(), "Gated")?;
    let _undeclared = crate::workflow::undeclare::names(&["dismiss_question"]);
    let refused = crate::remote_control::answer(
        &core,
        "dismiss_question",
        json!({"threadId": id, "id": "no-such-question"}),
    )
    .await;
    assert_eq!(
        refusal(refused),
        "Unknown River Pilot operation: dismiss_question"
    );
    Ok(())
}

/// A linked host that records each call forwarded to it and answers it.
struct Recording(parking_lot::Mutex<Vec<Request>>);

impl crate::peers::Session for Recording {
    fn request(
        &self,
        request: Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
        self.0.lock().push(request);
        Box::pin(async { Ok(json!("forwarded")) })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": crate::peers::DIAL_CAPABILITIES}})
    }
}

/// A call this daemon would forward to another host is refused here if it
/// names an operation no table declares, as one it answers itself is: it
/// forwards only calls it knows, whose replay it declares. A declared one
/// still goes.
#[tokio::test]
async fn an_undeclared_call_is_not_forwarded() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    let peer = Arc::new(Recording(parking_lot::Mutex::new(Vec::new())));
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "peer-host".into(),
        "peer".into(),
        peer.clone(),
    )))?;
    let on_peer = |operation: &str| Request::Workflow {
        thread_id: "t".into(),
        operation: operation.into(),
        input: Some(json!({"host": "peer-host"})),
    };
    match asked(&core, on_peer("review_undeclared_forward")).await {
        Ok(answer) => panic!("forwarded, and answered {answer}"),
        Err(error) => assert_eq!(
            format!("{error:#}"),
            "Unknown River Pilot operation: review_undeclared_forward"
        ),
    }
    assert!(peer.0.lock().is_empty(), "{:?}", peer.0.lock());
    assert_eq!(
        asked(&core, on_peer("worktrees")).await?,
        json!("forwarded")
    );
    assert_eq!(peer.0.lock().len(), 1);
    Ok(())
}

/// The first refusal of a call no table declares is a warning, so a method
/// missing from its table shows at once, and every later one, of whatever
/// name, is at debug: `log_refusal` sets its flag on the first and leaves it
/// set, keeping nothing of the names. A log line shows a name cut to
/// `SHOWN_NAME` bytes at a character's boundary. Checked on the flag, not on
/// captured events, which a sibling test's first use of the same log line
/// can hide.
#[test]
fn the_first_refusal_warns_and_sets_its_flag_for_good() {
    let warned = std::sync::atomic::AtomicBool::new(false);
    let warnings: Vec<bool> = ["first", "second", "first", "third"]
        .into_iter()
        .map(|name| crate::session::log_refusal(&warned, "backend method", name))
        .collect();
    assert_eq!(warnings, [true, false, false, false]);
    assert!(warned.load(std::sync::atomic::Ordering::Relaxed));
    // Five bytes, then two-byte characters: the cut falls inside one.
    let long = format!("first{}", "é".repeat(100));
    assert_eq!(
        crate::session::shown(&long),
        &long[..crate::session::SHOWN_NAME - 1]
    );
    assert_eq!(crate::session::shown("short"), "short");
}

/// The daemon's own flag is set by a refusal of a call no table declares,
/// backend method or workflow operation, and stays set through any number
/// of others, each refused as unknown.
#[tokio::test]
async fn an_undeclared_call_sets_the_daemons_warn_flag_for_good() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    for i in 0..100_u32 {
        let kind = if i.is_multiple_of(2) {
            "backend"
        } else {
            "workflow"
        };
        let name = format!("flagged_{i}");
        let refused = handle_in(
            &core,
            Actor::Peer("linked".into()),
            bypass(kind, &name),
            None,
        )
        .await;
        let expected = match kind {
            "backend" => format!("Unknown backend operation: {name}"),
            _ => format!("Unknown River Pilot operation: {name}"),
        };
        match refused {
            Ok(answer) => panic!("{name} was answered, with {answer}"),
            Err(error) => assert_eq!(format!("{error:#}"), expected),
        }
        assert!(crate::session::warned_undeclared(), "{name}");
    }
    Ok(())
}

/// Every backend method and workflow operation a table declares is
/// answered by its dispatcher, never refused as unknown: called with
/// minimal parameters, each may fail on what it was given, but not for
/// want of an arm.
#[tokio::test(flavor = "multi_thread")]
async fn every_declared_method_is_answered() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = quiet_core(root.path())?;
    let params = |method: &str| match method {
        // Asked of a linked host that is not there: answered by the arm,
        // which asks no provider here.
        "models" | "model_route" | "model_availability" | "process_memory"
        | "github_cli_status" => {
            json!({"host": "no-such-host"})
        }
        // Refused by the arm's own check of the hosts file, which it then
        // leaves as it was.
        "set_default_host" => json!({"host": "no-such-host"}),
        _ => Value::Null,
    };
    let mut refused = Vec::new();
    for (method, _) in BACKEND_REPLAY {
        let request = Request::Backend {
            method: (*method).into(),
            params: params(method),
        };
        if let Err(error) = asked(&core, request).await
            && unknown(&format!("{error:#}"))
        {
            refused.push(format!("{method}: {error:#}"));
        }
    }
    let operations = crate::workflow::REPLAY
        .iter()
        .map(|(operation, _)| *operation);
    for operation in operations {
        let request = Request::Workflow {
            thread_id: "no-such-thread".into(),
            operation: operation.into(),
            input: Some(json!({})),
        };
        if let Err(error) = asked(&core, request).await
            && unknown(&format!("{error:#}"))
        {
            refused.push(format!("{operation}: {error:#}"));
        }
        // The agent's own turn passes the same gate, ahead of the memory
        // tools it answers itself; with no such thread, nothing runs.
        if let Err(error) =
            crate::workflow::execute_in_turn(&core, "no-such-thread", operation, json!({}), None)
                .await
            && unknown(&format!("{error:#}"))
        {
            refused.push(format!("{operation} in a turn: {error:#}"));
        }
    }
    assert!(refused.is_empty(), "refused as unknown: {refused:#?}");
    Ok(())
}

/// The backend methods and workflow operations `source` names as string
/// literals where `call` takes them: each group `call` captures, such as
/// both names a ternary chooses between.
fn named(source: &str, call: &regex::Regex) -> BTreeSet<String> {
    call.captures_iter(source)
        .flat_map(|found| {
            found
                .iter()
                .skip(1)
                .flatten()
                .map(|name| name.as_str().to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The sources under `dir` (from the repository root) that end in one of
/// `extensions`, except tests.
fn sources(dir: &str, extensions: &[&str]) -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    let mut stack = vec![root.join(dir)];
    while let Some(at) = stack.pop() {
        for entry in fs_err::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                stack.push(path);
            } else if extensions.iter().any(|extension| name.ends_with(extension))
                && !name.starts_with("tests.")
                && !name.contains("_tests.")
            {
                found.push((
                    path.display().to_string(),
                    fs_err::read_to_string(&path).unwrap(),
                ));
            }
        }
    }
    found
}

/// Every backend method and workflow operation the CLI and the window name,
/// and every request the CLI sends, is one this daemon declares: the gate
/// refuses an undeclared name as unknown, which a client takes for an older
/// daemon, so a call added without its declaration fails here, not for the
/// user.
#[test]
fn every_call_the_cli_and_the_window_send_is_declared() {
    let declared: BTreeSet<&str> = BACKEND_REPLAY.iter().map(|(method, _)| *method).collect();
    let requests = variants::<Request>("request");
    // `backend`, and `backend_if_known`, which a newer call an older
    // daemon may not know goes through.
    let cli_backend = regex::Regex::new(r#"\.backend(?:_if_known)?\(\s*"([a-z_]+)""#).unwrap();
    let cli_workflow = regex::Regex::new(r#"\.workflow\(\s*[^,()]+,\s*"([a-z_]+)""#).unwrap();
    let cli_request = regex::Regex::new(r#""request":\s*"([a-z_]+)""#).unwrap();
    // A name, or both names a ternary chooses between, passed to the
    // window's `backend` or `workflow`, or to `invoke('backend', …)` itself.
    let window_backend = regex::Regex::new(
        r"\bbackend(?:<[^()]*?>)?\(\s*(?:'([a-z_]+)'|[^,()]*?\?\s*'([a-z_]+)'\s*:\s*'([a-z_]+)')",
    )
    .unwrap();
    let window_invoke =
        regex::Regex::new(r"\binvoke(?:<[^()]*?>)?\(\s*'backend',\s*\{\s*method:\s*'([a-z_]+)'")
            .unwrap();
    let window_workflow = regex::Regex::new(
        r"\bworkflow(?:<[^()]*?>)?\(\s*[^,()]+,\s*(?:'([a-z_]+)'|[^,()]*?\?\s*'([a-z_]+)'\s*:\s*'([a-z_]+)')",
    )
    .unwrap();
    // What the window's own host answers before the daemon is asked, in
    // its `backend` command.
    let host = sources("apps/desktop/src-tauri/src", &["app.rs"]);
    let host_answers = named(
        &host.first().expect("the desktop host's app.rs").1,
        &regex::Regex::new(r#"if method == "([a-z_]+)""#).unwrap(),
    );
    let (mut methods, mut operations, mut sent) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut undeclared = Vec::new();
    let mut screen = BTreeSet::new();
    for (path, source) in sources("crates/daemon/src/client", &[".rs"]) {
        for method in named(&source, &cli_backend) {
            if !declared.contains(method.as_str()) {
                undeclared.push(format!("{path}: backend {method}"));
            }
            if path.ends_with("screen.rs") {
                screen.insert(method.clone());
            }
            methods.insert(method);
        }
        for operation in named(&source, &cli_workflow) {
            if crate::workflow::replay(&operation).is_none() {
                undeclared.push(format!("{path}: workflow {operation}"));
            }
            operations.insert(operation);
        }
        for request in named(&source, &cli_request) {
            if !requests.contains(&request) {
                undeclared.push(format!("{path}: request {request}"));
            }
            sent.insert(request);
        }
    }
    for (path, source) in sources("apps/desktop/src", &[".ts", ".tsx"]) {
        let window_methods = named(&source, &window_backend)
            .into_iter()
            .chain(named(&source, &window_invoke));
        for method in window_methods {
            if !declared.contains(method.as_str()) && !host_answers.contains(&method) {
                undeclared.push(format!("{path}: backend {method}"));
            }
            methods.insert(method);
        }
        for operation in named(&source, &window_workflow) {
            if crate::workflow::replay(&operation).is_none() {
                undeclared.push(format!("{path}: workflow {operation}"));
            }
            operations.insert(operation);
        }
    }
    assert!(
        undeclared.is_empty(),
        "sent but not declared: {undeclared:#?}"
    );
    // The scan finds what each side is known to send, so a pattern that
    // stops matching fails here rather than passing on nothing.
    for method in [
        "waiting",
        "request_status",
        "state",
        "models",
        "search_threads",
        // A ternary's names, and one passed to `invoke('backend', …)`.
        "full_reset",
        "delete_local_history",
        "dismiss_welcome",
    ] {
        assert!(
            methods.contains(method),
            "{method} not found in {methods:?}"
        );
    }
    for operation in ["details", "update_plan", "update_note"] {
        assert!(
            operations.contains(operation),
            "{operation} not found in {operations:?}"
        );
    }
    // The full screen asks `waiting` only through `backend_if_known`.
    assert!(screen.contains("waiting"), "screen.rs: {screen:?}");
    assert!(host_answers.contains("attach"), "{host_answers:?}");
    for request in ["backend", "act", "workflow", "transcript_page"] {
        assert!(sent.contains(request), "{request} not found in {sent:?}");
    }
}

/// Every kind of call a linked computer can make, answered with a row that
/// waits for a hidden thread. `requests` must hold one of each kind (above),
/// so a kind added later is checked here too, and one answered past the
/// filter (`waiting::for_peer`) fails.
#[tokio::test]
async fn every_kind_of_reply_to_a_linked_computer_passes_the_filter() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = crate::store::Store::open(root.path())?;
    let id = uuid::Uuid::new_v4().to_string();
    store.create(
        &id,
        "Hidden",
        crate::model::Workspace {
            cwd: root.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.set_flag(&id, "private", true)?;
    let (core, _) = crate::nudge_tests::core(root.path(), store)?;
    crate::session::ANSWER.with(|answer| {
        *answer.borrow_mut() = Some(json!({"rows": [{"waitingFor": {"thread": id}}]}));
    });
    let mut kinds = BTreeSet::new();
    for request in requests() {
        let request_kind = request.name();
        kinds.insert(request_kind);
        let asked = format!("{request:?}");
        let refused = matches!(
            &request,
            Request::Act {
                action: Action::SetWaiting { .. }
            }
        );
        let peer = crate::action::Actor::Peer("remote-peer".into());
        let reply = crate::session::handle_in(&core, peer, request, None).await;
        if refused {
            assert!(reply.is_err(), "{asked}");
        } else {
            let expected = match request_kind {
                "warp" => json!({"rows": [{}]}),
                _ => json!({"rows": [{"waitingFor": {}}]}),
            };
            assert_eq!(reply?, expected, "{asked}");
        }
    }
    crate::session::ANSWER.with(|answer| answer.borrow_mut().take());
    assert!(kinds.len() > 20, "{kinds:?}");
    Ok(())
}

/// A tool's answer goes into a transcript on the computer that asked, whose
/// build may not know to leave the wait out. So this one does, even where
/// nothing is hidden. A window there is told what the thread waits for.
#[tokio::test]
async fn a_tool_on_another_computer_is_not_told_what_a_thread_waits_for() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let (core, _) = crate::nudge_tests::core(root.path(), crate::store::Store::open(root.path())?)?;
    let row = json!({"rows": [{"waitingFor": {"thread": "c"}}]});
    crate::session::ANSWER.with(|answer| *answer.borrow_mut() = Some(row.clone()));
    let details = |input| Request::Workflow {
        thread_id: "t".into(),
        operation: "details".into(),
        input: Some(input),
    };
    let warp = Request::Warp {
        caller: "c".into(),
        input: json!({}),
    };
    let without = json!({"rows": [{}]});
    for (request, expected) in [
        (warp, &without),
        (
            details(json!({"view": "records", "agentRead": true})),
            &without,
        ),
        (details(json!({"view": "full"})), &row),
    ] {
        let asked = format!("{request:?}");
        let peer = crate::action::Actor::Peer("remote-peer".into());
        let reply = crate::session::handle_in(&core, peer, request, None).await?;
        assert_eq!(&reply, expected, "{asked}");
    }
    crate::session::ANSWER.with(|answer| answer.borrow_mut().take());
    Ok(())
}
