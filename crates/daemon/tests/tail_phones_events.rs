#![cfg(unix)]
//! Live daemon-socket tail-mode regression test for `river-pilot-phones` and
//! `river-pilot-notices`:
//! - enabling/disabling phones delivers live `river-pilot-phones` updates to a
//!   tail-mode desktop client (`tail` + `turns`);
//! - pairing, connecting, and disconnecting a real Iroh phone delivers live
//!   `connected: true` then `connected: false` with an updated `lastActiveAt`;
//! - a linked peer's spoofed `river-pilot-phones` and `river-pilot-notices` never reach
//!   the tail-mode desktop client, and local `river-pilot-phones` / `river-pilot-notices`
//!   never leak to linked peers;
//! - a live duplicate-key alert delivers both the `river-pilot-notices` Needs-you
//!   card and `river-pilot-phones` `duplicateKey: true`, and `phone_reset` clears
//!   both live.
#![allow(
    clippy::disallowed_methods,
    reason = "tests start the programs they test directly"
)]

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use common::run;
use river_pilot_core::{
    link::{
        Role,
        tail::{TAIL, TURNS},
        wire::{ClientId, ControlMsg, DataMsg, Hello, LINK_LEVEL, Line, Outcome, PROTOCOL, encode},
    },
    log::Seq,
    session::HOSTS_CAPABILITY,
};
use river_pilot_daemon::Dirs;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::watch,
    time::timeout,
};

mod common;

const WAIT: Duration = Duration::from_secs(20);
const DUPLICATE_KEY_TITLE: &str = "Another computer is using this connection key";

struct ChipKey(aws_lc_rs::signature::EcdsaKeyPair);

impl ChipKey {
    fn new() -> Result<Self> {
        Ok(Self(aws_lc_rs::signature::EcdsaKeyPair::generate(
            &aws_lc_rs::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
        )?))
    }
}

impl river_pilot_phone_client::Signer for ChipKey {
    fn public_key(&self) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        use aws_lc_rs::signature::KeyPair;
        Ok(self.0.public_key().as_ref().to_vec())
    }

    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, river_pilot_phone_client::SignerError> {
        self.0
            .sign(&aws_lc_rs::rand::SystemRandom::new(), &message)
            .map(|signature| signature.as_ref().to_vec())
            .map_err(|_| river_pilot_phone_client::SignerError::Failed {
                reason: "the test key did not sign".into(),
            })
    }
}

fn phone() -> Result<Arc<river_pilot_phone_client::PhoneClient>> {
    Ok(river_pilot_phone_client::PhoneClient::new(
        river_pilot_phone_client::new_transport_secret(),
        Arc::new(ChipKey::new()?),
        river_pilot_phone_client::DeviceInfo {
            platform: river_pilot_relay_protocol::direct::Platform::Ios,
            model: "iPhone 17 Pro".into(),
            os: "iOS 27.1".into(),
            app_version: "1.4".into(),
        },
        river_pilot_phone_client::EndpointConfig {
            port_mapping: false,
        },
        tokio::runtime::Handle::current(),
    )?)
}

struct Session {
    lines: tokio::io::Lines<BufReader<OwnedReadHalf>>,
    writer: OwnedWriteHalf,
    role: Role,
    seen_events: Vec<(String, Value)>,
}

impl Session {
    async fn open(dirs: &Dirs, hello: Hello) -> Result<Self> {
        let role = hello.role;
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
        let line = match role {
            Role::Control => encode(&Line::<ControlMsg>::Hello(hello)),
            Role::Data => encode(&Line::<DataMsg>::Hello(hello)),
        };
        writer.write_all(format!("{line}\n").as_bytes()).await?;
        let mut session = Self {
            lines: BufReader::new(reader).lines(),
            writer,
            role,
            seen_events: Vec::new(),
        };
        let answer = session.next_raw().await?;
        ensure!(
            answer.get("hello").is_some(),
            "the daemon's first line was not its hello: {answer}"
        );
        Ok(session)
    }

    async fn write_line(&mut self, line: &str) -> Result<()> {
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await?;
        Ok(())
    }

    async fn call(&mut self, id: u64, request: Value) -> Result<Value> {
        let line = json!({"msg": {"call": {"id": id, "request": request}}}).to_string();
        self.write_line(&line).await?;
        loop {
            let answer = self.next_raw().await?;
            if answer["msg"]["reply"]["id"] == id {
                let outcome: Outcome =
                    serde_json::from_value(answer["msg"]["reply"]["outcome"].clone())?;
                return match outcome {
                    Outcome::Ok(raw) => Ok(serde_json::from_str(raw.get())?),
                    Outcome::Refused(error) => bail!("call {id} refused: {error}"),
                };
            }
        }
    }

    async fn next_raw(&mut self) -> Result<Value> {
        let line = timeout(WAIT, self.lines.next_line())
            .await
            .context("waiting for a line")??
            .context("the daemon closed the connection")?;
        if self.role == Role::Data {
            let credit = encode(&Line::Msg(DataMsg::Credit {
                bytes: u32::try_from(line.len() + 1).unwrap_or(u32::MAX),
            }));
            let _ = self.write_line(&credit).await;
        }
        serde_json::from_str(&line).with_context(|| format!("decoding {line}"))
    }

    async fn next_event(&mut self) -> Result<(String, Value)> {
        loop {
            let line = self.next_raw().await?;
            if let Some(event) = line["msg"]["event"].as_object() {
                let name = event["name"].as_str().unwrap_or_default().to_owned();
                let payload = event["payload"].clone();
                self.seen_events.push((name.clone(), payload.clone()));
                return Ok((name, payload));
            }
        }
    }

    async fn wait_event(
        &mut self,
        target: &str,
        predicate: impl Fn(&Value) -> bool,
    ) -> Result<Value> {
        timeout(WAIT, async {
            loop {
                let (name, payload) = self.next_event().await?;
                if name == target && predicate(&payload) {
                    return anyhow::Ok(payload);
                }
            }
        })
        .await
        .with_context(|| format!("timed out waiting for {target} matching predicate"))?
    }
}

fn find_phone<'a>(status: &'a Value, device: &str) -> Option<&'a Value> {
    status["phones"]
        .as_array()?
        .iter()
        .find(|entry| entry["id"] == device)
}

struct ClearDuplicateKey;

impl Drop for ClearDuplicateKey {
    fn drop(&mut self) {
        river_pilot_net::log_filter::clear_duplicate_key();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tail_mode_forwards_live_phones_disconnect_and_notices_and_isolates_peers() -> Result<()> {
    river_pilot_net::log_filter::clear_duplicate_key();
    let _clear_duplicate_key = ClearDuplicateKey;
    let home = tempfile::Builder::new().tempdir_in("/tmp")?;
    let config_dir = home.path().join("config");
    fs_err::create_dir_all(&config_dir)?;
    let runtime = home.path().join("run");
    fs_err::create_dir_all(&runtime)?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    // SAFETY: this is the only test in this integration-test binary and nothing
    // has read the environment yet; the daemon must not touch the user's files.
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
    fs_err::write(&dirs.config, "keepAwake = false\n")?;

    let daemon = {
        let dirs = dirs.clone();
        tokio::spawn(async move { run(&dirs).await })
    };

    // Connect a desktop window in tail mode (exact capabilities used by apps/desktop).
    let app_client = ClientId::fresh();
    let app_caps = vec![
        HOSTS_CAPABILITY.to_owned(),
        TAIL.to_owned(),
        TURNS.to_owned(),
    ];
    let mut control = Session::open(
        &dirs,
        Hello {
            role: Role::Control,
            client: app_client.clone(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: String::new(),
            capabilities: app_caps.clone(),
            link_level: LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    let mut data = Session::open(
        &dirs,
        Hello {
            role: Role::Data,
            client: app_client,
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: String::new(),
            capabilities: app_caps,
            link_level: LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;

    // Bootstrap rows and enter live tail mode from the store's head cursor.
    let rows = control.call(1, json!({"request": "rows"})).await?;
    let through = rows["through"].as_i64().context("rows.through")?;
    let generation = rows["generation"]
        .as_str()
        .context("rows.generation")?
        .to_owned();
    let tail_line = encode(&Line::Msg(DataMsg::Tail {
        after: Seq(through),
        generation,
    }));
    data.write_line(&tail_line).await?;

    // Also attach an inbound linked peer daemon to verify two-way peer isolation.
    let peer_client = ClientId::fresh();
    let _peer_control = Session::open(
        &dirs,
        Hello {
            role: Role::Control,
            client: peer_client.clone(),
            protocol: PROTOCOL,
            host: "remote-peer-host".into(),
            name: "remote-laptop".into(),
            version: String::new(),
            instance: "peer-1".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    let mut peer_data = Session::open(
        &dirs,
        Hello {
            role: Role::Data,
            client: peer_client,
            protocol: PROTOCOL,
            host: "remote-peer-host".into(),
            name: "remote-laptop".into(),
            version: String::new(),
            instance: "peer-1".into(),
            capabilities: vec![HOSTS_CAPABILITY.to_owned()],
            link_level: LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        },
    )
    .await?;
    let (peer_events_tx, mut peer_events_rx) = watch::channel(Vec::<(String, Value)>::new());
    let peer_writer = Arc::new(tokio::sync::Mutex::new(peer_data.writer));
    let peer_reader = {
        let writer = peer_writer.clone();
        tokio::spawn(async move {
            while let Ok(Some(line)) = peer_data.lines.next_line().await {
                let credit = encode(&Line::Msg(DataMsg::Credit {
                    bytes: u32::try_from(line.len() + 1).unwrap_or(u32::MAX),
                }));
                let _ = writer
                    .lock()
                    .await
                    .write_all(format!("{credit}\n").as_bytes())
                    .await;
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && let Some(event) = value["msg"]["event"].as_object()
                    && let Some(name) = event["name"].as_str()
                {
                    let payload = event.get("payload").cloned().unwrap_or(Value::Null);
                    peer_events_tx.send_modify(|events| events.push((name.to_owned(), payload)));
                }
            }
        })
    };

    // 1. Enable phones over loopback Iroh (no external relay/lookup): tail-mode
    // client must receive live `river-pilot-phones` reaching `endpoint.state == "ready"`.
    control
        .call(
            2,
            json!({
                "request": "act",
                "action": {
                    "action": "set_config",
                    "patch": {
                        "connections": {
                            "phones": true,
                            "relays": "none",
                            "lookup": "none",
                            "listen": ["127.0.0.1"],
                            "port": 0,
                        }
                    },
                },
            }),
        )
        .await?;
    let ready = data
        .wait_event("river-pilot-phones", |status| {
            status["connections"]["phones"] == true
                && status["endpoint"]["state"] == "ready"
                && status["endpoint"]["port"]
                    .as_u64()
                    .is_some_and(|port| port > 0)
        })
        .await?;
    ensure!(
        ready["phones"].as_array().is_some_and(Vec::is_empty),
        "expected empty phone list before pairing: {ready}"
    );

    // 2. Pair a real Iroh phone, observe live `connected: true`, then disconnect
    // and assert live `connected: false` with an updated `lastActiveAt` (Bug #6).
    let pair = control
        .call(
            3,
            json!({"request": "backend", "method": "phone_pair", "params": {}}),
        )
        .await?;
    let offer = pair["offer"].as_str().context("pair.offer")?.to_owned();
    let link = pair["link"].as_str().context("pair.link")?;
    let river_pilot_phone_client::PairingLink::V2 {
        daemon: address,
        code,
        ..
    } = river_pilot_phone_client::parse_pairing_link(link)?
    else {
        bail!("expected a v2 pairing link: {link}");
    };
    let ada = phone()?;
    let dial = ada.connect(
        address,
        Some(river_pilot_phone_client::PairingClaim {
            code,
            name: "Ada's iPhone".into(),
        }),
    );
    let river_pilot_phone_client::DialEvent::AwaitingApproval { digits } =
        timeout(WAIT, dial.next()).await??
    else {
        bail!("phone did not reach AwaitingApproval");
    };
    let mut call_id = 10u64;
    let attempt = timeout(WAIT, async {
        loop {
            call_id += 1;
            let state = control
                .call(
                    call_id,
                    json!({
                        "request": "backend",
                        "method": "phone_pair_state",
                        "params": {"offer": offer},
                    }),
                )
                .await?;
            if state["state"] == "awaitingApproval" {
                ensure!(state["digits"] == digits.as_str(), "{state} vs {digits}");
                return state["attempt"]
                    .as_str()
                    .map(str::to_owned)
                    .context("attempt id");
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    call_id += 1;
    control
        .call(
            call_id,
            json!({
                "request": "backend",
                "method": "phone_allow",
                "params": {"attempt": attempt},
            }),
        )
        .await?;
    let river_pilot_phone_client::DialEvent::Welcomed { session, welcome } =
        timeout(WAIT, dial.next()).await??
    else {
        bail!("phone was not welcomed after Allow");
    };
    let device = welcome.device.clone();

    let connected_status = data
        .wait_event("river-pilot-phones", |status| {
            find_phone(status, &device).is_some_and(|phone| phone["connected"] == true)
        })
        .await?;
    let connected_at = find_phone(&connected_status, &device)
        .and_then(|phone| phone["lastActiveAt"].as_str())
        .context("connected phone missing lastActiveAt")?
        .to_owned();

    // Advance clock past 1ms so `phone_active`'s millisecond RFC 3339 timestamp
    // is strictly newer than the connect timestamp.
    tokio::time::sleep(Duration::from_millis(15)).await;
    session.shutdown();
    ada.shutdown();

    let disconnected_status = data
        .wait_event("river-pilot-phones", |status| {
            find_phone(status, &device).is_some_and(|phone| phone["connected"] == false)
        })
        .await?;
    let disconnected_at = find_phone(&disconnected_status, &device)
        .and_then(|phone| phone["lastActiveAt"].as_str())
        .context("disconnected phone missing lastActiveAt")?;
    ensure!(
        disconnected_at > connected_at.as_str(),
        "disconnect river-pilot-phones must carry updated lastActiveAt: connected={connected_at}, disconnected={disconnected_at}"
    );

    // 3. Peer isolation: spoofed `river-pilot-phones` and `river-pilot-notices` sent up the
    // peer link must NEVER reach the tail-mode desktop client.
    let spoof_phones = encode(&Line::Msg(DataMsg::Event {
        name: "river-pilot-phones".into(),
        payload: serde_json::value::to_raw_value(&json!({
            "endpoint": {"state": "failed", "port": 1, "error": "spoofed-peer-phones", "portInUse": false},
            "duplicateKey": true,
            "phones": [],
        }))?,
    }));
    let spoof_notices = encode(&Line::Msg(DataMsg::Event {
        name: "river-pilot-notices".into(),
        payload: serde_json::value::to_raw_value(&json!([
            {"id": "spoof", "title": "spoofed-peer-notice", "text": "from peer"}
        ]))?,
    }));
    // Sent right after the spoofed frames on the same FIFO peer data stream and
    // forwarded through `peers::receive` -> `tail::feed`, so receiving it
    // guarantees both spoofed frames were already processed by the daemon.
    let peer_barrier = encode(&Line::Msg(DataMsg::Event {
        name: "river-pilot-changed".into(),
        payload: serde_json::value::to_raw_value(&json!("peer-sentinel-thread"))?,
    }));
    {
        let mut writer = peer_writer.lock().await;
        writer
            .write_all(format!("{spoof_phones}\n{spoof_notices}\n{peer_barrier}\n").as_bytes())
            .await?;
    }
    data.wait_event("river-pilot-changed", |payload| {
        payload == "peer-sentinel-thread"
    })
    .await?;
    // Also verify a live local rename still arrives cleanly over tail mode.
    call_id += 1;
    control
        .call(
            call_id,
            json!({
                "request": "backend",
                "method": "phone_rename",
                "params": {"id": device, "name": "Verified Local Phone"},
            }),
        )
        .await?;
    data.wait_event("river-pilot-phones", |status| {
        find_phone(status, &device).is_some_and(|phone| phone["name"] == "Verified Local Phone")
    })
    .await?;
    for (name, payload) in &data.seen_events {
        let text = payload.to_string();
        ensure!(
            !text.contains("spoofed-peer-phones") && !text.contains("spoofed-peer-notice"),
            "remote peer frame leaked to tail client in {name}: {text}"
        );
    }

    // 4. Live duplicate-key alert delivers BOTH the `river-pilot-notices` Needs-you
    // card AND `river-pilot-phones` `duplicateKey: true`, and `phone_reset` clears both.
    river_pilot_net::log_filter::note_duplicate_key();
    let mut saw_notice = false;
    let mut saw_phones_dup = false;
    timeout(WAIT, async {
        while !(saw_notice && saw_phones_dup) {
            let (name, payload) = data.next_event().await?;
            if name == "river-pilot-notices"
                && payload.as_array().is_some_and(|list| {
                    list.iter()
                        .any(|notice| notice["title"] == DUPLICATE_KEY_TITLE)
                })
            {
                saw_notice = true;
            }
            if name == "river-pilot-phones" && payload["duplicateKey"] == true {
                saw_phones_dup = true;
            }
        }
        anyhow::Ok(())
    })
    .await
    .context("waiting for live duplicate-key river-pilot-notices and river-pilot-phones")??;

    call_id += 1;
    control
        .call(
            call_id,
            json!({"request": "backend", "method": "phone_reset", "params": {}}),
        )
        .await?;
    let mut cleared_notice = false;
    let mut cleared_phones = false;
    timeout(WAIT, async {
        while !(cleared_notice && cleared_phones) {
            let (name, payload) = data.next_event().await?;
            if name == "river-pilot-notices"
                && payload.as_array().is_some_and(|list| {
                    !list
                        .iter()
                        .any(|notice| notice["title"] == DUPLICATE_KEY_TITLE)
                })
            {
                cleared_notice = true;
            }
            if name == "river-pilot-phones"
                && payload["duplicateKey"] == false
                && payload["phones"].as_array().is_some_and(Vec::is_empty)
            {
                cleared_phones = true;
            }
        }
        anyhow::Ok(())
    })
    .await
    .context("waiting for phone_reset to clear river-pilot-notices and river-pilot-phones")??;

    // 5. Turning phones off emits live `endpoint.state == "off"` to tail mode.
    call_id += 1;
    control
        .call(
            call_id,
            json!({
                "request": "act",
                "action": {
                    "action": "set_config",
                    "patch": {"connections": {"phones": false}},
                },
            }),
        )
        .await?;
    data.wait_event("river-pilot-phones", |status| {
        status["connections"]["phones"] == false && status["endpoint"]["state"] == "off"
    })
    .await?;

    // 6. Flush the peer's outbound data stream with a peer-visible local event
    // (`river-pilot-config`), then verify local `river-pilot-phones` and `river-pilot-notices`
    // were never sent to the peer.
    call_id += 1;
    control
        .call(
            call_id,
            json!({
                "request": "act",
                "action": {
                    "action": "set_config",
                    "patch": {"defaultEffort": "low"},
                },
            }),
        )
        .await?;
    let peer_events = timeout(
        WAIT,
        peer_events_rx.wait_for(|events| {
            events.iter().any(|(name, payload)| {
                name == "river-pilot-config" && payload["defaultEffort"] == "low"
            })
        }),
    )
    .await
    .context("waiting for peer flush barrier river-pilot-config")??;
    let leaked: Vec<String> = peer_events
        .iter()
        .filter(|(name, _)| matches!(name.as_str(), "river-pilot-phones" | "river-pilot-notices"))
        .map(|(name, _)| name.clone())
        .collect();
    ensure!(
        leaked.is_empty(),
        "local daemon leaked host-only events to linked peer: {leaked:?}"
    );

    peer_reader.abort();
    daemon.abort();
    Ok(())
}
