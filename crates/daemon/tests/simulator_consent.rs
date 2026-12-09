#![cfg(unix)]
//! Daemon-level integration tests for simulator agent consent, `LocalProbe`,
//! Part-2 `simulator_lifecycle` backwards compatibility, older-window consent
//! enforcement, and pane auto-open on agent `launch`.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use parking_lot::Mutex;
use river_pilot_core::action::{Action, Actor, dispatch};
use river_pilot_core::app::{Core, Events, Install, NoopPlatform, State};
use river_pilot_core::config::{Config, Harness};
use river_pilot_core::model::{ApprovalRule, Status, Workspace};
use river_pilot_core::provider::{Api, Provider};
use river_pilot_core::queue::Delivery;
use river_pilot_core::simulator::lifecycle::LIFECYCLE_CAPABILITY;
use river_pilot_core::simulator::permissions::{
    self, CONSENT_CAPABILITY, CONSENT_FILE, LocalProbe,
};
use river_pilot_core::store::Store;
use river_pilot_daemon::run;
use river_pilot_harness::context::RUNNING_PLACEHOLDER;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod common;
mod simulator;

use simulator::{DEVICE, Machine, Window, adb, started};

const LAUNCH_PROMPT_PREFIX: &str = "Launch the fixture app";
const DECLINED_PROMPT: &str = "Launch the fixture app (declined)";
const GRACE_DECLINED_PROMPT: &str = "Launch the fixture app (declined after grace)";
const ALLOWED_PROMPT: &str = "Launch the fixture app (allowed)";

fn user_texts(item: &Value) -> impl Iterator<Item = &str> {
    (item["role"] == "user")
        .then(|| item["content"].as_array())
        .flatten()
        .into_iter()
        .flatten()
        .filter_map(|part| (part["type"] == "input_text").then(|| part["text"].as_str())?)
}

fn is_launch_prompt(item: &Value) -> bool {
    user_texts(item).any(|text| text.contains(LAUNCH_PROMPT_PREFIX))
}

fn turn_slice<'a>(input: &'a [Value], prompt: &str) -> Option<&'a [Value]> {
    let start = input
        .iter()
        .rposition(|item| user_texts(item).any(|text| text.contains(prompt)))?;
    let tail = &input[start + 1..];
    let end = tail.iter().position(is_launch_prompt).unwrap_or(tail.len());
    Some(&tail[..end])
}

async fn read_responses_request(stream: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    let head = loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
        }
    };
    let headers = String::from_utf8_lossy(&bytes[..head]).to_ascii_lowercase();
    if !headers.starts_with("post /v1/responses ") {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await;
        let _ = stream.shutdown().await;
        return None;
    }
    let length: usize = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())?;
    while bytes.len() < head + length {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(count) => bytes.extend_from_slice(&buffer[..count]),
        }
    }
    serde_json::from_slice(&bytes[head..head + length]).ok()
}

#[derive(Default)]
struct Recorded(Mutex<Vec<(String, Value)>>);

impl Events for Recorded {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

/// Runs the launch through a real harness turn so its approval carries the
/// session's kill epoch. A stored Running status alone is not a live session.
///
/// Decides whether to emit the `simulator` tool call from the current turn's
/// `input` (never request parity), so a `grace_ms` `RUNNING_PLACEHOLDER` wake
/// on a slow or loaded runner never triggers a second unanswered approval.
struct LaunchModel {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl LaunchModel {
    async fn start() -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let received = received.clone();
                tokio::spawn(async move {
                    let Some(body) = read_responses_request(&mut stream).await else {
                        return;
                    };
                    let already_called = body["input"].as_array().is_some_and(|input| {
                        input
                            .iter()
                            .rposition(is_launch_prompt)
                            .is_some_and(|start| {
                                input[start + 1..]
                                    .iter()
                                    .any(|item| item["type"] == "function_call")
                            })
                    });
                    let index = {
                        let mut requests = received.lock();
                        let index = requests.len();
                        requests.push(body);
                        index
                    };
                    let output = if !already_called {
                        json!({"type": "function_call", "id": format!("fc_{index}"),
                            "call_id": format!("call_{index}"), "name": "simulator",
                            "arguments": json!({"action": "launch", "udid": DEVICE,
                                "bundle_id": "ai.example.app/.MainActivity"}).to_string()})
                    } else {
                        json!({"type": "message", "id": format!("msg_{index}"),
                            "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]})
                    };
                    let sse: String = [
                        json!({"type": "response.created", "response": {"id": format!("resp_{index}")}}),
                        json!({"type": "response.output_item.done", "output_index": 0, "item": output}),
                        json!({"type": "response.completed", "response": {"id": format!("resp_{index}"),
                            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
                    ]
                    .iter()
                    .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
                    .collect();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                        sse.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.flush().await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(Self {
            url,
            requests,
            task,
        })
    }

    /// Returns the real (non-placeholder) tool output delivered to the model
    /// for `prompt`, whether it arrived inline (`function_call_output`) or as a
    /// late user message after a `grace_ms` `RUNNING_PLACEHOLDER` wake.
    fn turn_tool_output(&self, prompt: &str) -> Option<String> {
        let requests = self.requests.lock();
        for body in requests.iter().rev() {
            let Some(input) = body["input"].as_array() else {
                continue;
            };
            let Some(turn_items) = turn_slice(input, prompt) else {
                continue;
            };
            if let Some(output) = turn_items.iter().rev().find_map(|item| {
                (item["type"] == "function_call_output")
                    .then(|| item["output"].as_str())
                    .flatten()
                    .filter(|output| *output != RUNNING_PLACEHOLDER)
            }) {
                return Some(output.to_owned());
            }
            if let Some(output) = turn_items.iter().rev().find_map(|item| {
                user_texts(item).find_map(|text| {
                    let (_, payload) = text.strip_prefix("Result of ")?.split_once('\n')?;
                    Some(payload)
                })
            }) {
                return Some(output.to_owned());
            }
        }
        None
    }

    fn saw_running_placeholder(&self, prompt: &str) -> bool {
        self.requests.lock().iter().any(|body| {
            body["input"]
                .as_array()
                .and_then(|input| turn_slice(input, prompt))
                .is_some_and(|turn_items| {
                    turn_items.iter().any(|item| {
                        item["type"] == "function_call_output"
                            && item["output"] == RUNNING_PLACEHOLDER
                    })
                })
        })
    }
}

async fn launch_turn(core: &Core, thread_id: &str, prompt: &str) -> Result<()> {
    dispatch(
        core,
        Actor::User,
        Action::Send {
            id: thread_id.to_owned(),
            request: None,
            prompt: prompt.into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: Delivery::Now,
            page: None,
        },
    )
    .await?;
    Ok(())
}

async fn wait_for_device_consent_approval(events: &Recorded, what: &str) -> Result<String> {
    simulator::until(what, || {
        events.0.lock().iter().any(|(name, payload)| {
            name == "river-pilot-event"
                && payload["item"]["kind"] == "approval"
                && payload["item"]["state"] == "pending"
                && payload["item"]["request"]["reason"] == "simulator_device"
        })
    })
    .await?;
    events
        .0
        .lock()
        .iter()
        .find_map(|(name, payload)| {
            (name == "river-pilot-event"
                && payload["item"]["kind"] == "approval"
                && payload["item"]["state"] == "pending"
                && payload["item"]["request"]["reason"] == "simulator_device")
                .then(|| payload["item"]["request"]["id"].as_str().map(str::to_owned))
                .flatten()
        })
        .context("missing simulator_device approval request id")
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_enforces_simulator_consent_local_probe_and_part2_compat() -> Result<()> {
    // SAFETY: this is the only test in this binary and nothing has read the environment yet.
    let machine = unsafe { Machine::new()? };
    // Let fake `adb` succeed on `shell monkey` / `shell am start` so we can also prove `launch`
    // auto-opens the Simulator pane below.
    let sdk = if cfg!(target_os = "macos") {
        machine.home.path().join("Library/Android/sdk")
    } else {
        machine.home.path().join("Android/Sdk")
    };
    let adb_path = sdk.join("platform-tools/adb");
    fs_err::write(
        &adb_path,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$*\" in *'shell monkey'*|*'shell am start'*) exit 0;; esac\nexit 1\n",
            machine.log.display()
        ),
    )?;
    fs_err::set_permissions(&adb_path, std::fs::Permissions::from_mode(0o755))?;

    let daemon = started(&machine.dirs).await?;

    // 1. An older window connects WITHOUT `simulator_consent` (nor `simulator_lifecycle`).
    // The daemon still advertises `simulator_consent` and keeps devices denied by default.
    let old_window = Window::open(
        &machine.dirs,
        &[river_pilot_core::session::HOSTS_CAPABILITY],
    )
    .await?;
    ensure!(
        old_window.hello["capabilities"]
            .as_array()
            .is_some_and(|list| list.iter().any(|c| c == CONSENT_CAPABILITY)),
        "daemon hello must advertise {CONSENT_CAPABILITY}: {}",
        old_window.hello
    );
    ensure!(
        !permissions::is_device_allowed(&machine.dirs.root, DEVICE),
        "devices must be denied by default while an older window is connected"
    );

    // 2. A Part-3 window connects with both `simulator_lifecycle` and `simulator_consent`.
    let mut window = Window::open(
        &machine.dirs,
        &[
            river_pilot_core::session::HOSTS_CAPABILITY,
            LIFECYCLE_CAPABILITY,
            CONSENT_CAPABILITY,
        ],
    )
    .await?;

    // Invalid / foreign `local_probe`: `get` returns `{"supported": false}`; mutating ops and
    // `local_check` are refused; `simulator_lifecycle` returns `{"supported": false}` without
    // changing `simulator-owned.json`.
    let bad_nonce = "00000000-0000-0000-0000-000000000000";
    let bad_get = window
        .call(
            1,
            json!({
                "request": "simulator_consent",
                "op": "get",
                "udid": DEVICE,
                "localProbe": bad_nonce,
            }),
        )
        .await?;
    ensure!(bad_get == json!({ "supported": false }), "{bad_get}");
    for (id, op, extra) in [
        (2, "local_check", json!({})),
        (3, "set_device", json!({"udid": DEVICE, "allowed": true})),
        (4, "set_enabled", json!({"enabled": false})),
    ] {
        let mut req = json!({
            "request": "simulator_consent",
            "op": op,
            "localProbe": bad_nonce,
        });
        for (k, v) in extra.as_object().unwrap() {
            req[k] = v.clone();
        }
        ensure!(
            window.call(id, req).await.is_err(),
            "{op} with invalid local_probe must be refused"
        );
    }
    ensure!(
        !machine.dirs.root.join(CONSENT_FILE).exists(),
        "refused calls must not create {CONSENT_FILE}"
    );

    let other_pane = format!("pane:{}", uuid::Uuid::new_v4());
    let bad_lifecycle = window
        .call(
            5,
            json!({
                "request": "simulator_lifecycle",
                "op": "attach",
                "udid": DEVICE,
                "owner": other_pane,
                "generation": 1,
                "localProbe": bad_nonce,
            }),
        )
        .await?;
    ensure!(
        bad_lifecycle == json!({ "supported": false }),
        "{bad_lifecycle}"
    );
    ensure!(
        !machine.saved("after bad lifecycle probe")?["devices"][DEVICE]["owners"]
            .as_array()
            .is_some_and(|owners| owners.iter().any(|o| *o == other_pane)),
        "invalid local_probe must not attach owner"
    );

    // 3. Part-3 window (`CONSENT_CAPABILITY`) and `SHARED_CLIENT` window omitting `local_probe`
    // on `simulator_lifecycle` get `{"supported": false}` without attaching; a Part-2 local window
    // (`LIFECYCLE_CAPABILITY` without `CONSENT_CAPABILITY` or `SHARED_CLIENT`) omitting
    // `local_probe` still succeeds for backwards compatibility.
    let part3_no_probe = window
        .call(
            6,
            json!({
                "request": "simulator_lifecycle",
                "op": "attach",
                "udid": DEVICE,
                "owner": other_pane,
                "generation": 1,
            }),
        )
        .await?;
    ensure!(
        part3_no_probe == json!({ "supported": false }),
        "Part-3 window omitting local_probe must get supported:false: {part3_no_probe}"
    );
    let mut shared_window = Window::open(
        &machine.dirs,
        &[
            river_pilot_core::session::HOSTS_CAPABILITY,
            LIFECYCLE_CAPABILITY,
            river_pilot_core::link::SHARED_CLIENT,
        ],
    )
    .await?;
    let shared_no_probe = shared_window
        .call(
            1,
            json!({
                "request": "simulator_lifecycle",
                "op": "attach",
                "udid": DEVICE,
                "owner": other_pane,
                "generation": 1,
            }),
        )
        .await?;
    ensure!(
        shared_no_probe == json!({ "supported": false }),
        "SHARED_CLIENT omitting local_probe must get supported:false: {shared_no_probe}"
    );
    drop(shared_window);

    let mut part2_window = Window::open(
        &machine.dirs,
        &[
            river_pilot_core::session::HOSTS_CAPABILITY,
            LIFECYCLE_CAPABILITY,
        ],
    )
    .await?;
    let part2_attach = part2_window
        .call(
            1,
            json!({
                "request": "simulator_lifecycle",
                "op": "attach",
                "udid": DEVICE,
                "owner": other_pane,
                "generation": 1,
            }),
        )
        .await?;
    ensure!(
        part2_attach == json!({ "supported": true }),
        "{part2_attach}"
    );
    ensure!(
        machine.saved("after part-2 attach")?["devices"][DEVICE]["owners"]
            .as_array()
            .is_some_and(|owners| owners.iter().any(|o| *o == other_pane)),
        "part-2 attach without local_probe must succeed"
    );
    drop(part2_window);

    // 4. Valid `LocalProbe`: `local_check`, `get`, `set_device`, `set_enabled`, and
    // `simulator_lifecycle` detach all succeed and persist `simulator-consent.json` (mode 0600).
    let probe = LocalProbe::create()?;
    let check = window
        .call(
            7,
            json!({
                "request": "simulator_consent",
                "op": "local_check",
                "localProbe": probe.token(),
            }),
        )
        .await?;
    ensure!(check == json!({ "supported": true }), "{check}");

    let initial = window
        .call(
            8,
            json!({
                "request": "simulator_consent",
                "op": "get",
                "udid": DEVICE,
                "localProbe": probe.token(),
            }),
        )
        .await?;
    ensure!(
        initial
            == json!({
                "supported": true,
                "state": {
                    "agentToolsEnabled": true,
                    "deviceAllowed": false,
                    "isolationMode": "isolated",
                    "deviceIsolated": true,
                    "deviceSharedOverride": false,
                }
            }),
        "{initial}"
    );

    let granted = window
        .call(
            9,
            json!({
                "request": "simulator_consent",
                "op": "set_device",
                "udid": DEVICE,
                "allowed": true,
                "localProbe": probe.token(),
            }),
        )
        .await?;
    ensure!(
        granted
            == json!({
                "supported": true,
                "state": {
                    "agentToolsEnabled": true,
                    "deviceAllowed": true,
                    "isolationMode": "isolated",
                    "deviceIsolated": true,
                    "deviceSharedOverride": false,
                }
            }),
        "{granted}"
    );
    let consent_meta = fs_err::symlink_metadata(machine.dirs.root.join(CONSENT_FILE))?;
    ensure!(
        consent_meta.is_file() && consent_meta.permissions().mode() & 0o777 == 0o600,
        "consent file must be mode 0600"
    );

    let disabled = window
        .call(
            10,
            json!({
                "request": "simulator_consent",
                "op": "set_enabled",
                "enabled": false,
                "localProbe": probe.token(),
            }),
        )
        .await?;
    ensure!(
        disabled
            == json!({
                "supported": true,
                "state": {
                    "agentToolsEnabled": false,
                    "deviceAllowed": false,
                    "isolationMode": "isolated",
                    "deviceIsolated": true,
                    "deviceSharedOverride": false,
                }
            }),
        "{disabled}"
    );

    // Valid-probe lifecycle detach returns `{"supported": true}` and leaves the device on.
    let detached = window
        .call(
            11,
            json!({
                "request": "simulator_lifecycle",
                "op": "detach",
                "udid": DEVICE,
                "owner": other_pane,
                "generation": 2,
                "localProbe": probe.token(),
            }),
        )
        .await?;
    ensure!(detached == json!({ "supported": true }), "{detached}");
    drop(probe);
    drop(window);
    drop(old_window);

    // 5. Prove agent `launch` (through the real Android `adb` launcher) auto-opens the Simulator
    // pane, and that a connected legacy window never bypasses device consent. Run before stopping
    // the daemon because `stop_signal` ends every subsequent grouped child in this test process.
    let core_root = machine.home.path().join("launch-core");
    fs_err::create_dir_all(&core_root)?;
    let store = Store::open(&core_root)?;
    let events = Arc::new(Recorded::default());
    let model = LaunchModel::start().await?;
    let config = Config {
        default_model: "gpt-simulator-test".into(),
        providers: vec![Provider::new(
            "fixture",
            Api::Responses,
            model.url.clone(),
            river_pilot_harness::Credential::Token("fixture".into()),
        )],
        keep_awake: false,
        ..Config::default()
    };
    let state = Arc::new(State::new(
        Install {
            root: core_root.clone(),
            resource_dir: core_root.clone(),
            system_config_dir: core_root.clone(),
            version: "test-build".into(),
        },
        store,
        config,
        None,
    )?);
    let core = Core::new(state, events.clone(), Arc::new(NoopPlatform));
    let thread_id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(
            &thread_id,
            "Launch auto-open",
            Workspace {
                cwd: core_root.to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
    }

    // Even with a legacy window guard held, unconsented `launch` blocks on `SimulatorDevice`
    // and is denied when declined.
    let _legacy = river_pilot_core::simulator::lifecycle::legacy_window(&core.state.root);
    launch_turn(&core, &thread_id, DECLINED_PROMPT).await?;
    let req_id = wait_for_device_consent_approval(&events, "device consent approval").await?;
    dispatch(
        &core,
        Actor::User,
        Action::Approve {
            id: thread_id.clone(),
            request: req_id,
            allow: false,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;
    simulator::until("declined launch turn finishes", || {
        model.turn_tool_output(DECLINED_PROMPT).is_some()
            && core
                .state
                .store
                .lock()
                .thread(&thread_id)
                .is_ok_and(|thread| thread.status == Status::Idle)
    })
    .await?;
    ensure!(
        model
            .turn_tool_output(DECLINED_PROMPT)
            .context("declined simulator tool output")?
            .starts_with("Error: "),
        "unconsented launch must be denied when declined"
    );
    ensure!(
        !adb(&machine.log).contains("ai.example.app"),
        "declined launch must not call adb"
    );

    // Regression: when `grace_ms` expires while `launch` waits on `SimulatorDevice`
    // approval (as happens on loaded runners when device discovery exceeds 1.5s),
    // the placeholder model call + late declined result must still settle cleanly.
    let grace_root = machine.home.path().join("launch-core-grace");
    fs_err::create_dir_all(&grace_root)?;
    let grace_store = Store::open(&grace_root)?;
    let grace_events = Arc::new(Recorded::default());
    let grace_config = Config {
        default_model: "gpt-simulator-test".into(),
        providers: vec![Provider::new(
            "fixture",
            Api::Responses,
            model.url.clone(),
            river_pilot_harness::Credential::Token("fixture".into()),
        )],
        keep_awake: false,
        harness: Harness {
            grace_ms: 1,
            ..Harness::default()
        },
        ..Config::default()
    };
    let grace_state = Arc::new(State::new(
        Install {
            root: grace_root.clone(),
            resource_dir: grace_root.clone(),
            system_config_dir: grace_root.clone(),
            version: "test-build".into(),
        },
        grace_store,
        grace_config,
        None,
    )?);
    let grace_core = Core::new(grace_state, grace_events.clone(), Arc::new(NoopPlatform));
    let grace_thread_id = uuid::Uuid::new_v4().to_string();
    grace_core.state.store.lock().create(
        &grace_thread_id,
        "Launch declined after grace",
        Workspace {
            cwd: grace_root.to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    launch_turn(&grace_core, &grace_thread_id, GRACE_DECLINED_PROMPT).await?;
    let grace_req_id =
        wait_for_device_consent_approval(&grace_events, "grace device consent approval").await?;
    simulator::until("grace placeholder request observed", || {
        model.saw_running_placeholder(GRACE_DECLINED_PROMPT)
    })
    .await?;
    dispatch(
        &grace_core,
        Actor::User,
        Action::Approve {
            id: grace_thread_id.clone(),
            request: grace_req_id,
            allow: false,
            answers: Default::default(),
            for_thread: false,
        },
    )
    .await?;
    simulator::until("declined launch turn after grace finishes", || {
        model.turn_tool_output(GRACE_DECLINED_PROMPT).is_some()
            && grace_core
                .state
                .store
                .lock()
                .thread(&grace_thread_id)
                .is_ok_and(|thread| thread.status == Status::Idle)
    })
    .await?;
    ensure!(
        model
            .turn_tool_output(GRACE_DECLINED_PROMPT)
            .context("grace-declined simulator tool output")?
            .starts_with("Error: "),
        "unconsented launch declined after grace must still report error"
    );
    ensure!(
        !adb(&machine.log).contains("ai.example.app"),
        "declined launch after grace must not call adb"
    );
    grace_core.state.agent.shutdown();

    // Once device consent and `SimulatorAction` are allowed, `launch` runs `adb` and opens the
    // Simulator pane automatically.
    permissions::set_device_allowed(&core.state.root, DEVICE, true)?;
    core.state
        .store
        .lock()
        .set_allowed(&thread_id, ApprovalRule::SimulatorAction, true)?;
    launch_turn(&core, &thread_id, ALLOWED_PROMPT).await?;
    simulator::until("allowed launch turn finishes", || {
        model.turn_tool_output(ALLOWED_PROMPT).is_some()
            && core
                .state
                .store
                .lock()
                .thread(&thread_id)
                .is_ok_and(|thread| thread.status == Status::Idle)
    })
    .await?;
    let launched: Value = serde_json::from_str(
        &model
            .turn_tool_output(ALLOWED_PROMPT)
            .context("allowed simulator tool output")?,
    )?;
    ensure!(
        launched == json!({"launched": "ai.example.app/.MainActivity"}),
        "{launched}"
    );
    ensure!(
        adb(&machine.log).contains("ai.example.app"),
        "expected adb launch call in log: {}",
        adb(&machine.log)
    );
    ensure!(
        core.state.store.lock().thread(&thread_id)?.document == "simulator",
        "launch must auto-open the simulator document"
    );
    ensure!(
        events
            .0
            .lock()
            .iter()
            .any(|(name, payload)| name == "river-pilot-open-document" && payload == &thread_id),
        "launch must emit river-pilot-open-document"
    );

    core.state.agent.shutdown();
    model.task.abort();

    river_pilot_harness::stop_signal::report_from_this_process(
        rustix::process::Signal::TERM.as_raw(),
    )?;
    ensure!(
        machine
            .stopped_shutting_nothing_down(daemon, "consent test stop")
            .await?
            == run::Stopped::Done,
        "the daemon did not stop"
    );
    Ok(())
}
