//! Writes the JSON frames the iOS app must decode to `apps/ios/Fixtures`
//! and checks the checked-in copies match. Run with
//! `RIVER_PILOT_UPDATE_FIXTURES=1` to rewrite them after a protocol change; the
//! Swift tests in `apps/ios/RiverPilotKit` decode every file.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use river_pilot_relay_protocol::{ClientFrame, HostInfo, PROTOCOL, RelayToClient};
use serde_json::{Value, json};

use crate::{
    delegation::Caller,
    model::{
        Item, ItemKind, ItemState, Placement, Question, Request, RuntimeEvent, Status, ThreadRetry,
        ToolInfo, Workspace,
    },
    questions::Answer,
    remote_control::{ActArgs, AnswerArgs, TranscriptArgs, for_phone, snapshot},
    store::Store,
    warps::Warp,
};

const MAC: &str = "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e";
const SECOND_MAC: &str = "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f";
const WARP: &str = "a1b2c3d4-0001-4000-8000-000000000001";
const SHIP: &str = "11111111-1111-4111-8111-111111111111";
const REVIEW: &str = "22222222-2222-4222-8222-222222222222";
const JANITOR: &str = "33333333-3333-4333-8333-333333333333";
const RETIRED: &str = "44444444-4444-4444-8444-444444444444";
const AT: &str = "2026-10-19T17:00:00.000Z";

fn fixtures_dir() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"))
        .parent()
        .expect("river-pilot-core has a parent directory")
        .join("../apps/ios/Fixtures")
}

/// Replaces every RFC 3339 timestamp and local `sidebarThreads` `hostName` so
/// fixtures stay deterministic across developer machines and CI runners.
fn normalize(value: &mut Value) {
    match value {
        Value::String(text) if is_timestamp(text) => *text = AT.to_owned(),
        Value::Array(items) => items.iter_mut().for_each(normalize),
        Value::Object(fields) => {
            if let Some(Value::String(host)) = fields.get("host").cloned()
                && fields.contains_key("hostName")
            {
                let stable = match host.as_str() {
                    MAC => Some("Ada's MacBook Pro"),
                    SECOND_MAC => Some("Mac mini"),
                    _ => None,
                };
                if let Some(name) = stable {
                    fields.insert("hostName".into(), Value::String(name.to_owned()));
                }
            }
            fields.values_mut().for_each(normalize);
        }
        _ => {}
    }
}

fn is_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && text.ends_with('Z')
        && bytes[..4].iter().all(u8::is_ascii_digit)
}

fn workspace() -> Workspace {
    Workspace {
        cwd: "/Users/ada/code/webapp-ios".into(),
        repository: Some("/Users/ada/code/webapp/.git".into()),
        branch: Some("ada/river-pilot-ios".into()),
        head: Some("0015ea96e3".into()),
        dirty: false,
        observed_at: AT.into(),
        remote: None,
    }
}

fn item(id: &str, thread: &str, kind: ItemKind, state: ItemState, text: &str) -> Item {
    Item {
        id: id.into(),
        thread_id: thread.into(),
        kind,
        text: text.into(),
        state,
        attachments: Vec::new(),
        answer_to: None,
        message: None,
        request: None,
        tool: None,
        at: Some(AT.into()),
        done_at: matches!(state, ItemState::Complete | ItemState::Resolved).then(|| AT.into()),
        from: None,
        interrupted_at: None,
        display: Default::default(),
        notification: false,
        answers: None,
        needs: Vec::new(),
        reply: false,
        reply_to: None,
        unacked: None,
        scheduled: false,
        to: None,
        peer: None,
        awaits_read: false,
        read_at: None,
    }
}

fn event(host: &str, name: &str, payload: Value) -> Value {
    serde_json::to_value(RelayToClient::Event {
        host: host.into(),
        event: name.into(),
        payload: for_phone(name, &payload),
    })
    .expect("frames serialize")
}

fn runtime(thread: &str, event: RuntimeEvent) -> Value {
    let mut value = serde_json::to_value(&event).expect("runtime events serialize");
    value["threadId"] = json!(thread);
    value
}

fn call(id: u64, name: &str, args: Value) -> Value {
    serde_json::to_value(ClientFrame::Call {
        host: MAC.into(),
        id,
        call: name.into(),
        args,
    })
    .expect("frames serialize")
}

fn populate(store: &mut Store) -> Result<()> {
    store.save_warp(&Warp {
        id: WARP.into(),
        name: "River Pilot".into(),
        color: 3,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
        budget: None,
    })?;
    for (id, title) in [
        (SHIP, "River Pilot iOS: first-class native client"),
        (REVIEW, "Review relay pinning"),
        (JANITOR, "Janitor"),
        (RETIRED, "Old experiment"),
    ] {
        store.create(id, title, workspace())?;
    }
    store.claim_stale_repos(None)?;
    store.record_repo_lookups(&[(workspace().cwd, Ok("https://github.com/acme/app".into()))])?;
    store.assign_warp(SHIP, Some(WARP))?;
    store.assign_warp(REVIEW, Some(WARP))?;
    store.patch(json!({"id": RETIRED, "placement": Placement::Retired}))?;

    store.event(&json!({"kind":"item","threadId":SHIP,"item":item("u1", SHIP, ItemKind::User, ItemState::Complete, "Port the mobile web client to Swift.\n\nKeep **parity**; fix reconnects at the source.")}))?;
    store.event(&json!({"kind":"status","threadId":SHIP,"status":"running","turn":true}))?;
    store.event(&json!({"kind":"item","threadId":SHIP,"item":item("r1", SHIP, ItemKind::Reasoning, ItemState::Complete, "Reading relay.ts first.")}))?;
    let mut tool = item("t1", SHIP, ItemKind::Tool, ItemState::Complete, "");
    tool.tool = Some(ToolInfo {
        name: "bash".into(),
        arguments: json!({"command": "swift test", "description": "Run RiverPilotKit tests"}),
        output: Some("Executed 24 tests, with 0 failures".into()),
        exit_code: None,
        exec_trace: None,
    });
    store.event(&json!({"kind":"item","threadId":SHIP,"item":tool}))?;
    store.event(&json!({"kind":"item","threadId":SHIP,"item":item("a1", SHIP, ItemKind::Assistant, ItemState::Complete, "Done. `RelayClient` reconnects with jittered backoff.\n\n```swift\nlet relay = RelayClient(url: relayURL)\n```\n\n- re-sends `snapshot` on every connect\n- pins ISRG roots")}))?;
    let mut running = item("t2", SHIP, ItemKind::Tool, ItemState::Running, "");
    running.tool = Some(ToolInfo {
        name: "search".into(),
        arguments: json!({"query": "Origin"}),
        output: None,
        exit_code: None,
        exec_trace: None,
    });
    store.event(&json!({"kind":"item","threadId":SHIP,"item":running}))?;
    store.event(&json!({"kind":"tools","threadId":SHIP,"running":["t2"],"waiting":true}))?;

    store.event(&json!({"kind":"status","threadId":REVIEW,"status":"running","turn":true}))?;
    let mut question = item(
        "q1",
        REVIEW,
        ItemKind::Question,
        ItemState::Pending,
        "Pin the roots or the leaf?",
    );
    question.request = Some(Request {
        id: "q1".into(),
        question: true,
        blocking: None,
        questions: vec![Question {
            id: "q1".into(),
            question: "Pin the roots or the leaf?".into(),
            options: vec!["Roots".into(), "Leaf".into()],
            multiple: false,
            recommendation: None,
            recommendations: Vec::new(),
            blocked_on: None,
            context: None,
            answer: None,
        }],
        skip_reason: None,
        dismissed: false,
        reason: None,
        form: None,
    });
    store.event(&json!({"kind":"item","threadId":REVIEW,"item":question}))?;
    store.event(&json!({"kind":"status","threadId":REVIEW,"status":"waiting"}))?;

    store.event(&json!({"kind":"status","threadId":JANITOR,"status":"running","turn":true}))?;
    let mut approval = item(
        "ap1",
        JANITOR,
        ItemKind::Approval,
        ItemState::Pending,
        "git worktree remove /Users/ada/code/webapp-old",
    );
    approval.request = Some(Request {
        id: "req-ap1".into(),
        question: false,
        blocking: None,
        questions: Vec::new(),
        skip_reason: None,
        dismissed: false,
        reason: None,
        form: None,
    });
    store.event(&json!({"kind":"item","threadId":JANITOR,"item":approval}))?;
    store.event(&json!({"kind":"status","threadId":JANITOR,"status":"waiting"}))?;
    store.event(&json!({"kind":"item","threadId":JANITOR,"item":item("s1", JANITOR, ItemKind::System, ItemState::Complete, "Worktree /tmp/x is dirty; left in place")}))?;

    store.enqueue_request(
        SHIP,
        "Also add a settings screen.".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        Some("5d1a9c2e-0000-4000-8000-000000000001".into()),
    )?;
    Ok(())
}

fn sidebar_order_fixture() -> Result<Value> {
    let owner_root = tempfile::tempdir()?;
    let display_root = tempfile::tempdir()?;
    fs_err::write(owner_root.path().join("remote-control-host-id"), MAC)?;
    fs_err::write(
        display_root.path().join("remote-control-host-id"),
        SECOND_MAC,
    )?;
    let mut owner = Store::open(owner_root.path())?;
    let mut display = Store::open(display_root.path())?;
    let c = "55555555-5555-4555-8555-555555555555";
    let x = "66666666-6666-4666-8666-666666666666";
    owner.save_warp(&Warp {
        id: WARP.into(),
        name: "Together".into(),
        color: 0,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
        budget: None,
    })?;
    for (id, title) in [(SHIP, "A"), (REVIEW, "A-child"), (JANITOR, "B"), (c, "C")] {
        let mut thread = owner.create(id, title, workspace())?;
        thread.warp = Some(WARP.into());
        thread.parent = (id == REVIEW).then(|| SHIP.into());
        owner.save_thread(&thread)?;
    }
    for id in [REVIEW, x, JANITOR, c, SHIP] {
        if id == x {
            display.create(id, "X", workspace())?;
        } else {
            display.replica_put_thread(&owner.thread(id)?)?;
        }
    }
    let mut sidebar = snapshot(&display)?["sidebarThreads"].clone();
    normalize(&mut sidebar);
    display.arrange(Placement::Active)?;
    let expected_order: Vec<_> = display
        .threads()?
        .into_iter()
        .map(|thread| thread.id)
        .collect();
    // Before arrange writes new positions, desktop draws X, B, C, A, A-child:
    // a child never sets the position of its parent or of the parent's warp.
    Ok(
        json!({"host": SECOND_MAC, "sidebarThreads": sidebar, "expectedOrder": [x, JANITOR, c, SHIP, REVIEW], "arrangedOrder": expected_order}),
    )
}

fn fixtures(store: &Store) -> Result<Vec<(&'static str, Value)>> {
    let mac = HostInfo {
        id: MAC.into(),
        name: "Ada's MacBook Pro".into(),
        protocol: PROTOCOL,
        version: "0.42.0".into(),
    };
    let second_mac = HostInfo {
        id: SECOND_MAC.into(),
        name: "Mac mini".into(),
        protocol: PROTOCOL,
        version: "0.42.0".into(),
    };
    let mut snapshot_result = serde_json::to_value(RelayToClient::Result {
        host: MAC.into(),
        id: 1,
        result: snapshot(store)?,
    })?;
    normalize(&mut snapshot_result);
    let mut page_result = serde_json::to_value(RelayToClient::Result {
        host: MAC.into(),
        id: 2,
        result: store.transcript_page(SHIP, None)?,
    })?;
    normalize(&mut page_result);

    let mut ship = store.thread(SHIP)?;
    ship.status = Status::Idle;
    ship.unread = true;
    let mut thread_json = serde_json::to_value(&ship)?;
    normalize(&mut thread_json);
    let mut events = json!([
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Status {
                    status: Status::Running,
                    turn: true,
                    failed_on: None,
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Item {
                    item: Box::new(item(
                        "a2",
                        SHIP,
                        ItemKind::Assistant,
                        ItemState::Running,
                        "Looking at"
                    ))
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Item {
                    item: Box::new(item(
                        "a2",
                        SHIP,
                        ItemKind::Assistant,
                        ItemState::Running,
                        "Looking at the Origin check"
                    ))
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Tools {
                    running: vec!["t3".into()],
                    waiting: false
                }
            )
        ),
        event(MAC, "river-pilot-event", {
            let mut tool = item("t3", SHIP, ItemKind::Tool, ItemState::Pending, "");
            tool.tool = Some(ToolInfo {
                name: "bash".into(),
                arguments: json!({"command": "cargo test -p river-pilot-relay"}),
                output: None,
                exit_code: None,
                exec_trace: None,
            });
            runtime(
                SHIP,
                RuntimeEvent::Item {
                    item: Box::new(tool),
                },
            )
        }),
        event(MAC, "river-pilot-event", {
            let mut tool = item("t3", SHIP, ItemKind::Tool, ItemState::Complete, "");
            tool.tool = Some(ToolInfo {
                name: "bash".into(),
                arguments: json!({"command": "cargo test -p river-pilot-relay"}),
                output: Some("test result: ok. 19 passed".into()),
                exit_code: None,
                exec_trace: None,
            });
            runtime(
                SHIP,
                RuntimeEvent::Item {
                    item: Box::new(tool),
                },
            )
        }),
        event(
            MAC,
            "river-pilot-event",
            runtime(SHIP, RuntimeEvent::Compacting { compacting: true })
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(SHIP, RuntimeEvent::Compacting { compacting: false })
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Item {
                    item: Box::new(item(
                        "a2",
                        SHIP,
                        ItemKind::Assistant,
                        ItemState::Complete,
                        "Looking at the Origin check: the app sends `Origin: https://relay.example.ts.net`."
                    ))
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Notification {
                    item: Box::new(item(
                        "n1",
                        SHIP,
                        ItemKind::Assistant,
                        ItemState::Complete,
                        "Branch pushed; CI is running."
                    )),
                    input_id: "u1".into(),
                    priority: crate::notify::Priority::Urgent,
                    alert_text: None,
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Status {
                    status: Status::Idle,
                    turn: false,
                    failed_on: None,
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Thread {
                    thread: Box::new(ship.clone())
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Retry {
                    retry: Some(ThreadRetry {
                        attempt: 1,
                        max_attempts: 3,
                        retry_at: AT.into(),
                        reason: "model gateway 502".into(),
                        unreachable_since: None,
                        rate_limited_since: None,
                        provider: None,
                        model: None,
                        busy_scope: None,
                    }),
                    discarded: vec!["a2".into()],
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                SHIP,
                RuntimeEvent::Retry {
                    retry: None,
                    discarded: Vec::new()
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            json!({"kind":"queue","threadId":SHIP,"queued":[],"outstandingRequests":[]})
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                JANITOR,
                RuntimeEvent::Status {
                    status: Status::Failed,
                    turn: false,
                    failed_on: None,
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            runtime(
                JANITOR,
                RuntimeEvent::Item {
                    item: Box::new(item(
                        "e1",
                        JANITOR,
                        ItemKind::Error,
                        ItemState::Complete,
                        "Model gateway unreachable"
                    ))
                }
            )
        ),
        event(
            MAC,
            "river-pilot-event",
            json!({"kind":"threadDeleted","threadId":RETIRED})
        ),
        event(
            MAC,
            "river-pilot-warps",
            json!([
                store.warp(WARP)?,
                Warp {
                    id: "a1b2c3d4-0002-4000-8000-000000000002".into(),
                    name: "Infra".into(),
                    color: 7,
                    style: Default::default(),
                    shared_host: None,
                    standing_orders: None,
                    budget: None,
                }
            ])
        ),
        event(MAC, "river-pilot-changed", json!(SHIP)),
    ]);
    normalize(&mut events);

    let calls = json!([
        call(1, "snapshot", json!({})),
        call(2, "transcript_page", json!({"threadId": SHIP})),
        call(
            3,
            "transcript_page",
            json!({"threadId": SHIP, "before": 42})
        ),
        call(
            4,
            "act",
            json!({"action": {"action":"send","id":SHIP,"request":"5d1a9c2e-0000-4000-8000-000000000005","prompt":"Add a settings screen","skills":[],"attachments":[],"delivery":"steer"}})
        ),
        call(5, "act", json!({"action": {"action":"stop","id":SHIP}})),
        call(
            6,
            "act",
            json!({"action": {"action":"approve","id":JANITOR,"request":"req-ap1","allow":true,"answers":{}}})
        ),
        call(
            7,
            "act",
            json!({"action": {"action":"set_unread","id":SHIP,"unread":false}})
        ),
        call(
            8,
            "act",
            json!({"action": {"action":"cancel_tool","id":SHIP,"call":"t2"}})
        ),
        call(
            9,
            "answer_question",
            json!({"threadId":REVIEW,"id":"q1","answers":{"q1":{"selected":["Roots"],"text":""}}})
        ),
    ]);

    let mut sidebar = crate::remote_control::SidebarChanges::new(std::iter::empty());
    for thread in store.threads()? {
        sidebar.push(
            &json!({"kind":"thread","threadId":thread.id,"thread":thread}),
            true,
        );
    }
    sidebar.push(
        &json!({"kind":"status","threadId":SHIP,"status":"idle"}),
        true,
    );
    let mut sidebar_events = json!([event(
        MAC,
        "river-pilot-event",
        sidebar.take().context("sidebar fixture updates")?
    )]);
    normalize(&mut sidebar_events);

    Ok(vec![
        (
            "relay_hosts.json",
            serde_json::to_value(RelayToClient::Hosts {
                hosts: vec![mac, second_mac],
            })?,
        ),
        ("result_snapshot.json", snapshot_result),
        ("result_transcript_page.json", page_result),
        (
            "result_error.json",
            serde_json::to_value(RelayToClient::Error {
                host: MAC.into(),
                id: 3,
                error: "Thread not found: 4444".into(),
            })?,
        ),
        ("events.json", events),
        ("sidebar_events.json", sidebar_events),
        ("sidebar_order.json", sidebar_order_fixture()?),
        ("client_calls.json", calls),
    ])
}

#[test]
fn ios_fixtures_match_the_wire_protocol() -> Result<()> {
    let root = tempfile::tempdir()?;
    fs_err::write(root.path().join("remote-control-host-id"), MAC)?;
    let mut store = Store::open(root.path())?;
    populate(&mut store)?;
    let fixtures = fixtures(&store)?;

    let calls = fixtures
        .iter()
        .find(|(name, _)| *name == "client_calls.json")
        .map(|(_, calls)| calls.clone())
        .context("client calls fixture")?;
    for frame in calls.as_array().context("calls are an array")? {
        let ClientFrame::Call { call, args, .. } = serde_json::from_value(frame.clone())?;
        match call.as_str() {
            "snapshot" => {}
            "transcript_page" => {
                serde_json::from_value::<TranscriptArgs>(args)?;
            }
            "act" => {
                let ActArgs { action } = serde_json::from_value(args)?;
                assert!(
                    crate::action::permitted(&crate::action::Actor::RemoteControl, &action),
                    "{action:?}"
                );
            }
            "answer_question" => {
                let AnswerArgs { answers, .. } = serde_json::from_value(args)?;
                let answers: std::collections::HashMap<String, Answer> =
                    serde_json::from_value(answers.context("batch answers")?)?;
                assert_eq!(answers["q1"].selected, ["Roots"]);
            }
            other => bail!("fixture calls {other}, which no host answers"),
        }
    }

    let dir = fixtures_dir();
    let update = std::env::var_os("RIVER_PILOT_UPDATE_FIXTURES").is_some();
    if update {
        fs_err::create_dir_all(&dir)?;
    }
    let mut stale = Vec::new();
    for (name, value) in &fixtures {
        let path = dir.join(name);
        let mut value = value.clone();
        value.sort_all_objects();
        let rendered = format!("{}\n", serde_json::to_string_pretty(&value)?);
        if update {
            fs_err::write(&path, &rendered)?;
            continue;
        }
        let current = fs_err::read_to_string(&path)?.replace("\r\n", "\n");
        if current != rendered {
            stale.push(path.display().to_string());
        }
    }
    if !stale.is_empty() {
        bail!(
            "iOS fixtures are stale: {}. Run `RIVER_PILOT_UPDATE_FIXTURES=1 cargo test -p river-pilot-core ios_fixtures` and commit.",
            stale.join(", ")
        );
    }
    Ok(())
}
