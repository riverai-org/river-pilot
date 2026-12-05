#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use common::run;
use river_pilot_core::{
    delegation::PeerKind,
    link::{
        DISMISS_QUESTION, Role,
        wire::{ClientId, ControlMsg, DataMsg, Hello, Line, Outcome, PROTOCOL},
    },
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::{Dirs, control};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    time::timeout,
};

mod common;

const WAIT: Duration = Duration::from_secs(20);

/// One connection of a link, as an app opens it: control carries calls
/// and their replies, data carries the daemon's events.
struct Session {
    lines: tokio::io::Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    events: Vec<(String, Value)>,
    /// What the daemon said hello with.
    hello: Value,
}

impl Session {
    async fn open(dirs: &Dirs, client: &ClientId, role: Role) -> Result<Self> {
        Self::open_with_hello(
            dirs,
            Hello {
                role,
                client: client.clone(),
                protocol: PROTOCOL,
                host: String::new(),
                name: String::new(),
                version: String::new(),
                instance: String::new(),
                capabilities: vec![HOSTS_CAPABILITY.to_owned()],
                link_level: river_pilot_core::link::wire::LINK_LEVEL,
                shared: false,
                os: None,
                home: None,
            },
        )
        .await
    }

    async fn open_with_hello(dirs: &Dirs, hello: Hello) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + WAIT;
        let stream = loop {
            match UnixStream::connect(&dirs.socket).await {
                Ok(stream) => break stream,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(error).context("the daemon never answered"),
            }
        };
        let (reader, mut writer) = stream.into_split();
        let line = match hello.role {
            Role::Control => serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?,
            Role::Data => serde_json::to_string(&Line::<DataMsg>::Hello(hello))?,
        };
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut session = Self {
            lines: BufReader::new(reader).lines(),
            writer,
            events: Vec::new(),
            hello: Value::Null,
        };
        let answer = session.next().await?;
        ensure!(
            answer.get("hello").is_some(),
            "the daemon's first line was not its hello: {answer}"
        );
        session.hello = answer["hello"].clone();
        Ok(session)
    }

    /// Sends `request` as call `id` on the control connection.
    async fn send(&mut self, id: u64, request: Value) -> Result<()> {
        let call = json!({"msg": {"call": {"id": id, "request": request}}});
        self.writer
            .write_all(format!("{call}\n").as_bytes())
            .await?;
        Ok(())
    }

    async fn next(&mut self) -> Result<Value> {
        let line = timeout(WAIT, self.lines.next_line())
            .await
            .context("waiting for a line")??
            .context("the daemon closed the connection")?;
        serde_json::from_str(&line).with_context(|| format!("decoding {line}"))
    }

    async fn reply(&mut self, id: u64) -> Result<Value> {
        loop {
            let line = self.next().await?;
            if line["msg"]["reply"]["id"] == id {
                let outcome: Outcome =
                    serde_json::from_value(line["msg"]["reply"]["outcome"].clone())?;
                return match outcome {
                    Outcome::Ok(raw) => Ok(serde_json::from_str(raw.get())?),
                    Outcome::Refused(error) => bail!("call {id} failed: {error}"),
                };
            }
        }
    }

    /// The next event named `name` on the data connection.
    async fn event(&mut self, name: &str) -> Result<Value> {
        if let Some(index) = self.events.iter().position(|(event, _)| event == name) {
            return Ok(self.events.remove(index).1);
        }
        loop {
            let line = self.next().await?;
            if let Some(event) = line["msg"]["event"].as_object() {
                let (event_name, payload) = (
                    event["name"].as_str().unwrap_or_default().to_owned(),
                    event["payload"].clone(),
                );
                if event_name == name {
                    return Ok(payload);
                }
                self.events.push((event_name, payload));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_attached_client_calls_the_core_and_hears_its_events() -> Result<()> {
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the daemon must not touch the user's directories.
    unsafe {
        common::seal(home.path());
        std::env::set_var("HOME", home.path());
        std::env::set_var("RIVER_PILOT_CONFIG_DIR", &config_dir);
        std::env::set_var("RIVER_PILOT_DATA_DIR", home.path().join("data"));
        std::env::set_var("XDG_STATE_HOME", home.path().join("state"));
        std::env::set_var("XDG_RUNTIME_DIR", &runtime);
    }
    let dirs = Dirs::from_env()?;
    common::assert_isolated(&dirs, home.path());
    fs_err::create_dir_all(&dirs.root)?;
    // No default workspace: the thread below gets its workspace from its
    // create request. A fresh store whose settings name one makes its
    // "Welcome to River Pilot" thread when the settings are next applied, and on
    // macOS the config watcher applies them once its first watch is known
    // to report, about when these sessions attach; that thread's events
    // and count would then race this test's own.
    fs_err::write(&dirs.config, "keepAwake = false\n")?;
    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };

    let client = ClientId::fresh();
    let mut attached = Session::open(&dirs, &client, Role::Control).await?;
    let mut data = Session::open(&dirs, &client, Role::Data).await?;
    // The window offers "Don't answer" only to a daemon that says it runs
    // `dismiss_question`.
    ensure!(
        attached.hello["capabilities"]
            .as_array()
            .is_some_and(|list| list.iter().any(|c| c == DISMISS_QUESTION)),
        "the daemon's hello omits {DISMISS_QUESTION}: {}",
        attached.hello
    );
    let thread_id = uuid::Uuid::new_v4().to_string();
    attached
        .send(
            1,
            json!({
                "request": "workflow",
                "threadId": thread_id,
                "operation": "create",
                "input": {"title": "Session test", "cwd": workspace.display().to_string()},
            }),
        )
        .await?;
    let created = attached.reply(1).await?;
    ensure!(created["id"] == thread_id, "create answered {created}");
    ensure!(
        created["title"] == "Session test",
        "create answered {created}"
    );
    let event = data.event("river-pilot-event").await?;
    ensure!(
        event["threadId"] == thread_id || event["thread"]["id"] == thread_id,
        "the first event was about another thread: {event}"
    );

    attached.send(2, json!({"request": "snapshot"})).await?;
    let snapshot = attached.reply(2).await?;
    let listed = snapshot["threads"]
        .as_array()
        .context("snapshot threads")?
        .iter()
        .any(|thread| thread["id"] == thread_id);
    ensure!(
        listed,
        "the snapshot does not list the new thread: {snapshot}"
    );

    attached
        .send(
            3,
            json!({"request": "backend", "method": "no_such_method", "params": {}}),
        )
        .await?;
    let error = attached.reply(3).await.unwrap_err().to_string();
    ensure!(
        error.contains("no_such_method"),
        "the error lost its cause: {error}"
    );

    let page = control::call(
        &dirs.socket,
        &json!({"id": 9, "request": "transcript_page", "threadId": thread_id, "before": null})
            .to_string(),
    )?;
    ensure!(
        page["ok"].is_object(),
        "a one-shot transcript page on the control socket answered {page}"
    );

    let sent = control::send(
        &dirs,
        &thread_id,
        Some("disk-alerts"),
        PeerKind::Message,
        "node-7 disk 97%",
    )?;
    ensure!(
        sent["from"] == "script:disk-alerts" && sent["event"].is_string(),
        "a script's event answered {sent}"
    );
    let page = control::call(
        &dirs.socket,
        &json!({"id": 10, "request": "transcript_page", "threadId": thread_id, "before": null})
            .to_string(),
    )?;
    let delivered = page["ok"]["items"]
        .as_array()
        .context("transcript items")?
        .iter()
        .find(|item| item["id"] == sent["event"])
        .with_context(|| format!("the script's event is not in the transcript: {page}"))?;
    ensure!(
        delivered["kind"] == "peer" && delivered["from"] == "script:disk-alerts",
        "the script's event is not a peer event from the script: {delivered}"
    );
    let missing = uuid::Uuid::new_v4().to_string();
    let error = control::send(&dirs, &missing, None, PeerKind::Message, "hello")
        .unwrap_err()
        .to_string();
    ensure!(
        error.contains(&format!("No thread {missing} on this host")),
        "a script's event for a missing thread answered {error}"
    );

    let status = control::status(&dirs);
    ensure!(status["running"] == true, "status answered {status}");
    ensure!(status["threads"]["total"] == 1, "status answered {status}");
    let refused = control::call(&dirs.socket, "stop");
    ensure!(
        refused.as_ref().err().is_some_and(|error| error
            .downcast_ref::<control::Refused>()
            .is_some_and(|refused| refused.0.contains("service"))),
        "stop on the control socket must be refused: {refused:?}"
    );
    ensure!(
        control::status(&dirs)["running"] == true,
        "the daemon stopped on a control-socket stop"
    );

    // Shared daemon mode checks on the live daemon: personal daemon starts
    // with `shared` omitted, refuses shared peers, admits a personal peer, and
    // drops that active peer + refuses new peers/add_host once `sharedDaemon`
    // flips on live.
    ensure!(
        attached.hello.get("shared").is_none(),
        "personal daemon hello must omit shared: {}",
        attached.hello
    );
    let (answer, _) = send_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "shared-host-id".into(),
            name: "team-box".into(),
            version: String::new(),
            instance: "i".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: true,
            os: None,
            home: None,
        },
    )
    .await?;
    ensure!(
        answer["refused"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("shared daemon")),
        "expected shared peer refusal, got {answer}"
    );
    let (peer_answer, mut peer_stream) = send_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "personal-peer-id".into(),
            name: "laptop".into(),
            version: String::new(),
            instance: "i".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    ensure!(
        peer_answer.get("hello").is_some(),
        "personal peer must be admitted: {peer_answer}"
    );
    attached
        .send(
            11,
            json!({
                "request": "act",
                "action": {
                    "action": "set_config",
                    "patch": {"sharedDaemon": {"enabled": true}},
                },
            }),
        )
        .await?;
    attached.reply(11).await?;
    let mut closed = String::new();
    let n = timeout(
        WAIT,
        BufReader::new(&mut peer_stream).read_line(&mut closed),
    )
    .await
    .context("active peer link was not closed when daemon became shared")??;
    ensure!(
        n == 0,
        "expected peer link EOF after entering shared mode, read: {closed:?}"
    );
    let shared_app = Session::open(&dirs, &ClientId::fresh(), Role::Control).await?;
    ensure!(
        shared_app.hello["shared"] == true,
        "shared daemon hello must set shared=true: {}",
        shared_app.hello
    );
    // A shared daemon still refuses shared-to-shared peer links, while
    // admitting personal daemons as one-way client sessions without listing
    // them as peers.
    let (refused_shared, _) = send_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "other-shared-id".into(),
            name: "other-shared".into(),
            version: String::new(),
            instance: "i-shared".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: true,
            os: None,
            home: None,
        },
    )
    .await?;
    ensure!(
        refused_shared["refused"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("shared daemon")),
        "shared daemon must refuse shared-to-shared peer links: {refused_shared}"
    );
    // A shared daemon refuses personal daemons that do not advertise
    // one-way shared-host support (prevents pre-PR daemons from pushing
    // personal threads up to a shared account), while admitting upgraded
    // personal daemons as one-way client sessions without listing them as peers.
    let (refused_old_peer, _) = send_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "old-personal-peer-id".into(),
            name: "old-laptop".into(),
            version: String::new(),
            instance: "i-old".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    ensure!(
        refused_old_peer["refused"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("shared daemon")),
        "shared daemon must refuse personal peers without one_way_shared_host: {refused_old_peer}"
    );
    let mut client_link = Session::open_with_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "personal-peer-id".into(),
            name: "laptop".into(),
            version: String::new(),
            instance: "i2".into(),
            capabilities: vec![
                HOSTS_CAPABILITY.to_owned(),
                river_pilot_core::link::ONE_WAY_SHARED_HOST.to_owned(),
            ],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    ensure!(
        client_link.hello["shared"] == true,
        "shared daemon must accept personal daemon as one-way client with shared=true: {}",
        client_link.hello
    );
    for cap in river_pilot_core::link::wire::PEER_ONLY_CAPABILITIES {
        ensure!(
            !client_link.hello["capabilities"]
                .as_array()
                .is_some_and(|caps| caps.iter().any(|c| c == cap)),
            "shared daemon one-way client hello must omit {cap}: {}",
            client_link.hello
        );
    }
    // Both a one-way personal daemon and an isolated SHARED_CLIENT window on a
    // shared daemon must be refused host-admin RPCs and host_run (even with id: "").
    let mut shared_client_window = Session::open_with_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: String::new(),
            capabilities: vec![
                HOSTS_CAPABILITY.to_owned(),
                river_pilot_core::link::SHARED_CLIENT.to_owned(),
            ],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    for (label, conn) in [
        ("one-way personal daemon", &mut client_link),
        ("isolated SHARED_CLIENT window", &mut shared_client_window),
    ] {
        for (call_id, req) in [
            (
                100_u64,
                json!({
                    "request": "host_run",
                    "id": "",
                    "command": "true",
                    "stdin": "",
                    "timeoutSecs": 10,
                }),
            ),
            (
                101,
                json!({"request": "backend", "method": "full_reset", "params": {"id": "r1"}}),
            ),
            (
                102,
                json!({"request": "backend", "method": "delete_local_history", "params": {"id": "d1"}}),
            ),
            (
                103,
                json!({"request": "backend", "method": "add_host", "params": {"name": "box", "workspace": "", "command": []}}),
            ),
            (
                104,
                json!({"request": "backend", "method": "phone_pair", "params": {}}),
            ),
            (
                105,
                json!({
                    "request": "act",
                    "action": {
                        "action": "set_config",
                        "patch": {"sharedDaemon": {"enabled": false}},
                    },
                }),
            ),
            (
                107,
                json!({
                    "request": "act",
                    "action": {
                        "action": "set_config",
                        "patch": {"providers": []},
                    },
                }),
            ),
            (
                108,
                json!({
                    "request": "act",
                    "action": {
                        "action": "set_usage",
                        "on": true,
                        "base": 0,
                    },
                }),
            ),
            (
                109,
                json!({"request": "backend", "method": "check_provider", "params": {}}),
            ),
            (
                110,
                json!({
                    "request": "read_document",
                    "path": dirs.config.display().to_string(),
                    "cwd": workspace.display().to_string(),
                }),
            ),
            (
                111,
                json!({
                    "request": "read_document",
                    "path": dirs.config.with_file_name("shared-daemon.toml").display().to_string(),
                    "cwd": workspace.display().to_string(),
                }),
            ),
        ] {
            conn.send(call_id, req.clone()).await?;
            ensure!(
                conn.reply(call_id).await.is_err(),
                "{label} must be refused {req}"
            );
        }
    }
    drop(shared_client_window);
    drop(client_link);

    // Local attached session is ALSO refused host_run unconditionally on a shared
    // daemon, both with a non-empty id and with id: "".
    for (call_id, id) in [(16_u64, "forwarded-cmd-1"), (160, "")] {
        attached
            .send(
                call_id,
                json!({
                    "request": "host_run",
                    "id": id,
                    "command": "true",
                    "stdin": "",
                    "timeoutSecs": 10,
                }),
            )
            .await?;
        let host_run_err = attached
            .reply(call_id)
            .await
            .expect_err("shared daemon must refuse host_run unconditionally")
            .to_string();
        ensure!(
            host_run_err.contains("shared daemon"),
            "expected shared daemon host_run refusal for id={id:?}, got: {host_run_err}"
        );
    }
    attached
        .send(
            15,
            json!({
                "request": "backend",
                "method": "hosts",
                "params": {},
            }),
        )
        .await?;
    let shared_hosts = attached.reply(15).await?;
    ensure!(
        shared_hosts["hosts"].as_array().is_some_and(Vec::is_empty),
        "shared daemon must not register one-way client links as peers: {shared_hosts}"
    );
    attached
        .send(
            12,
            json!({
                "request": "backend",
                "method": "add_host",
                "params": {"name": "laptop", "workspace": "", "command": []},
            }),
        )
        .await?;
    let add_error = attached
        .reply(12)
        .await
        .expect_err("shared daemon must refuse add_host")
        .to_string();
    ensure!(
        add_error.contains("shared mode"),
        "shared daemon must refuse add_host: {add_error}"
    );
    // Shared daemon suppresses open_external / open_path on the daemon itself,
    // protecting older attached desktops that lack client-side guards.
    let sample_file = workspace.join("note.txt");
    fs_err::write(&sample_file, "hello")?;
    attached
        .send(
            13,
            json!({
                "request": "backend",
                "method": "open_external",
                "params": {"path": sample_file.display().to_string(), "cwd": workspace.display().to_string()},
            }),
        )
        .await?;
    let open_error = attached
        .reply(13)
        .await
        .expect_err("shared daemon must refuse open_external")
        .to_string();
    ensure!(
        open_error.contains("shared daemon"),
        "shared daemon must refuse open_external: {open_error}"
    );
    // Flipping sharedDaemon back to false restores personal peer admission.
    attached
        .send(
            14,
            json!({
                "request": "act",
                "action": {
                    "action": "set_config",
                    "patch": {"sharedDaemon": {"enabled": false}},
                },
            }),
        )
        .await?;
    attached.reply(14).await?;
    let (readmitted, _) = send_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "personal-peer-id".into(),
            name: "laptop".into(),
            version: String::new(),
            instance: "i3".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    ensure!(
        readmitted.get("hello").is_some(),
        "peer must be readmitted after leaving shared mode: {readmitted}"
    );
    // Dial a shared daemon so this personal daemon remembers its shared pin,
    // then verify an inbound Hello with shared=false from that host is refused
    // instead of being admitted as Actor::Peer and erasing the pin.
    let fake_shared = r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{"hello":{"role":"%s","client":"%s","protocol":1,"host":"pinned-shared-peer","name":"team-box","version":"","instance":"i-sh","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}\n' "$role" "$client"
while IFS= read -r next; do
  case "$next" in
    *'"request":"snapshot"'*)
      id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{"msg":{"reply":{"id":%s,"outcome":{"ok":{"threads":[],"needsHuman":[],"repoUrls":{},"warps":[],"dissolvedWarps":[]}}}}}\n' "$id"
      ;;
  esac
done
"#;
    // Configure custom host command in hosts.toml directly (add_host over RPC
    // rejects custom commands in production builds) and dial via reconnect_host.
    let hosts_path = dirs.config.with_file_name("hosts.toml");
    river_pilot_core::config::Hosts {
        default_host: String::new(),
        hosts: vec![river_pilot_core::config::Host {
            name: "team-box-pin-test".into(),
            workspace: String::new(),
            command: vec!["/bin/sh".into(), "-c".into(), fake_shared.into()],
            shared: false,
        }],
    }
    .save_to(&hosts_path)?;
    attached
        .send(
            17,
            json!({
                "request": "backend",
                "method": "reconnect_host",
                "params": {
                    "host": "team-box-pin-test",
                },
            }),
        )
        .await?;
    attached.reply(17).await?;
    let pin_deadline = tokio::time::Instant::now() + WAIT;
    let mut seq = 18_u64;
    loop {
        attached
            .send(
                seq,
                json!({"request": "backend", "method": "hosts", "params": {}}),
            )
            .await?;
        let state = attached.reply(seq).await?;
        seq += 1;
        if state["hosts"].as_array().is_some_and(|list| {
            list.iter().any(|entry| {
                entry["id"] == "pinned-shared-peer" && entry["daemon"]["shared"] == true
            })
        }) {
            break;
        }
        ensure!(
            tokio::time::Instant::now() < pin_deadline,
            "pinned shared host never connected: {state}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (refused_pinned, _) = send_hello(
        &dirs,
        Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: "pinned-shared-peer".into(),
            name: "team-box".into(),
            version: String::new(),
            instance: "i-pinned".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: river_pilot_core::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    ensure!(
        refused_pinned["refused"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("shared daemon")),
        "personal daemon must refuse inbound peer connection from a pinned shared host: {refused_pinned}"
    );
    daemon.abort();
    Ok(())
}

async fn send_hello(dirs: &Dirs, hello: Hello) -> Result<(Value, UnixStream)> {
    let deadline = tokio::time::Instant::now() + WAIT;
    let mut stream = loop {
        match UnixStream::connect(&dirs.socket).await {
            Ok(stream) => break stream,
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(error).context("the daemon never answered"),
        }
    };
    let line = serde_json::to_string(&Line::<ControlMsg>::Hello(hello))?;
    stream.write_all(format!("{line}\n").as_bytes()).await?;
    let mut buf = String::new();
    let mut reader = BufReader::new(&mut stream);
    timeout(WAIT, reader.read_line(&mut buf))
        .await
        .context("the daemon did not answer hello")??;
    let answer: Value = serde_json::from_str(buf.trim())?;
    Ok((answer, stream))
}
