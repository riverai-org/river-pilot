use serde_json::{Value, json};

use crate::{
    action::Action,
    link::{
        Decoder, Encoder,
        wire::{CallId, ControlMsg, DataMsg, Line, Outcome, encode},
    },
    session::Request,
};

fn item(thread: &str, id: &str, kind: &str, state: &str, text: &str) -> Value {
    json!({
        "kind": "item",
        "threadId": thread,
        "item": {"id": id, "threadId": thread, "kind": kind, "state": state, "text": text, "at": "t0"},
    })
}

/// Runs `frames` through an encoder and a decoder as the two ends of one
/// data connection would, returning what the client emits.
fn round_trip(frames: &[Value]) -> (Vec<Value>, usize) {
    let (mut encoder, mut decoder) = (Encoder::default(), Decoder::default());
    let mut deltas = 0;
    let emitted = frames
        .iter()
        .map(|frame| match encoder.encode(&frame.to_string()) {
            Some(delta) => {
                deltas += 1;
                decoder.delta(delta).unwrap()
            }
            None => {
                decoder.event(frame);
                frame.clone()
            }
        })
        .collect();
    (emitted, deltas)
}

#[test]
fn a_streaming_item_is_rebuilt_whole_from_its_deltas() {
    let frames = [
        item("t", "m", "assistant", "running", "Hel"),
        item("t", "m", "assistant", "running", "Hello, wö"),
        item("t", "m", "assistant", "running", "Hello, wörld 🌍"),
        item("t", "m", "assistant", "complete", "Hello, wörld 🌍!"),
        item("t", "m", "assistant", "complete", "Hello, wörld 🌍!"),
    ];
    let (emitted, deltas) = round_trip(&frames);
    assert_eq!(deltas, 4);
    assert_eq!(emitted, frames);
}

/// A running copy whose other fields changed mid-stream travels whole, so
/// the client renders every copy exactly as the daemon broadcast it.
#[test]
fn a_running_item_whose_other_fields_change_travels_whole() {
    let mut commentary = item("t", "m", "assistant", "running", "Checking");
    commentary["item"]["display"] = json!("commentary");
    let mut reply = item("t", "m", "assistant", "running", "Checking the code");
    reply["item"]["display"] = json!("reply");
    let mut more = reply.clone();
    more["item"]["text"] = json!("Checking the code now");
    let mut done = more.clone();
    done["item"]["state"] = json!("complete");
    done["item"]["doneAt"] = json!("2026-11-02T00:00:00Z");
    let frames = [commentary, reply, more, done];
    let (emitted, deltas) = round_trip(&frames);
    assert_eq!(deltas, 2);
    assert_eq!(emitted, frames);
}

#[test]
fn rewritten_text_and_tool_items_travel_whole() {
    let frames = [
        item("t", "m", "assistant", "running", "first attempt"),
        item("t", "m", "assistant", "running", "second"),
        item("t", "c", "tool", "running", "bash {\"comm"),
        item("t", "c", "tool", "running", "bash {\"command\":1}"),
    ];
    let (emitted, deltas) = round_trip(&frames);
    assert_eq!(deltas, 0);
    assert_eq!(emitted[1]["item"]["text"], "second");
}

#[test]
fn retries_and_stops_drop_bases_on_both_ends() {
    let mut encoder = Encoder::default();
    let mut decoder = Decoder::default();
    for frame in [
        item("t", "a", "assistant", "running", "one"),
        item("t", "b", "reasoning", "running", "two"),
        item("u", "c", "assistant", "running", "three"),
    ] {
        assert!(encoder.encode(&frame.to_string()).is_none());
        decoder.event(&frame);
    }
    let retry = json!({"kind": "retry", "threadId": "t", "retry": null, "discarded": ["a"]});
    let stop = json!({"kind": "status", "threadId": "u", "status": "idle"});
    let running = json!({"kind": "status", "threadId": "t", "status": "running"});
    for frame in [&retry, &stop, &running] {
        assert!(encoder.encode(&frame.to_string()).is_none());
        decoder.event(frame);
    }
    assert_eq!((encoder.len(), decoder.len()), (1, 1));
    let idle = json!({"kind": "status", "threadId": "t", "status": "idle"});
    encoder.encode(&idle.to_string());
    decoder.event(&idle);
    assert!(encoder.is_empty() && decoder.is_empty());
}

#[test]
fn a_delta_without_its_base_is_an_error_not_a_guess() {
    let mut encoder = Encoder::default();
    encoder.encode(&item("t", "m", "assistant", "running", "abc").to_string());
    let delta = encoder
        .encode(&item("t", "m", "assistant", "running", "abcdef").to_string())
        .unwrap();
    assert!(Decoder::default().delta(delta).is_err());
}

#[test]
fn control_and_data_lines_round_trip_with_raw_payloads() {
    let call = encode(&Line::Msg(ControlMsg::Call {
        id: CallId(7),
        request: Request::Act {
            action: Action::SelectThread {
                id: Some("t".into()),
            },
        },
        replay: false,
    }));
    let Line::Msg(ControlMsg::Call { id, request, .. }) =
        serde_json::from_str::<Line<ControlMsg>>(&call).unwrap()
    else {
        panic!("not a call: {call}");
    };
    assert_eq!(id, CallId(7));
    assert_eq!(request.name(), "act");

    let payload = r#"{"kind":"usage","threadId":"t","used":3}"#;
    let event = encode(&Line::Msg(DataMsg::Event {
        name: "river-pilot-event".into(),
        payload: serde_json::value::RawValue::from_string(payload.into()).unwrap(),
    }));
    let Line::Msg(DataMsg::Event { payload: read, .. }) =
        serde_json::from_str::<Line<DataMsg>>(&event).unwrap()
    else {
        panic!("not an event: {event}");
    };
    assert_eq!(read.get(), payload);

    let reply = encode(&Line::Msg(ControlMsg::Reply {
        id: CallId(7),
        outcome: Outcome::Refused("no".into()),
    }));
    assert!(matches!(
        serde_json::from_str::<Line<ControlMsg>>(&reply).unwrap(),
        Line::Msg(ControlMsg::Reply {
            outcome: Outcome::Refused(_),
            ..
        })
    ));
}

#[test]
fn a_data_line_does_not_decode_as_a_control_line() {
    let credit = encode(&Line::Msg(DataMsg::Credit { bytes: 1 }));
    assert!(serde_json::from_str::<Line<ControlMsg>>(&credit).is_err());
}

/// Regression for RUSTSEC-2026-0650 and RUSTSEC-2026-0649 (fixed in
/// `serde_json` 1.0.157): deeply nested JSON and nested
/// `$serde_json::private::RawValue` payloads must be rejected cleanly instead
/// of overflowing the stack, and deserializing `RawValue` from a `Map` must
/// reject injected JSON.
#[test]
fn deeply_nested_and_crafted_raw_value_inputs_are_rejected_without_stack_overflow() {
    let data_frame = |payload: &str| {
        format!(r#"{{"msg":{{"event":{{"name":"river-pilot-event","payload":{payload}}}}}}}"#)
    };
    let control_frame = |args: &str| {
        format!(
            r#"{{"msg":{{"call":{{"id":1,"request":{{"request":"pull","call":"sync","args":{args}}}}}}}}}"#
        )
    };

    // Sanity-check that both wire envelopes decode with an ordinary payload so
    // the rejections below come from the malicious payload rather than framing.
    assert!(serde_json::from_str::<Line<DataMsg>>(&data_frame("{}")).is_ok());
    assert!(serde_json::from_str::<Line<ControlMsg>>(&control_frame("{}")).is_ok());

    // Plain deep nesting (>128) is rejected by serde_json's recursion limit on
    // direct `Value` decode, on `ControlMsg::Call` (`Request::Pull.args`), and
    // when a `DataMsg::Event` `RawValue` payload is subsequently parsed as a
    // `Value` (the `link/client.rs` event path).
    let deep_arrays = format!("{}1{}", "[".repeat(256), "]".repeat(256));
    assert!(serde_json::from_str::<Value>(&deep_arrays).is_err());
    assert!(serde_json::from_str::<Line<ControlMsg>>(&control_frame(&deep_arrays)).is_err());
    match serde_json::from_str::<Line<DataMsg>>(&data_frame(&deep_arrays)) {
        Ok(Line::Msg(DataMsg::Event { payload, .. })) => {
            assert!(serde_json::from_str::<Value>(payload.get()).is_err());
        }
        Err(_) => {}
        other => panic!("unexpected data frame decode: {other:?}"),
    }

    // RUSTSEC-2026-0650: nested `$serde_json::private::RawValue` strings used
    // to bypass the 128-level recursion limit and overflow the stack.
    let mut nested = "1".to_owned();
    for _ in 0..400 {
        let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    assert!(serde_json::from_str::<Value>(&nested).is_err());
    assert!(serde_json::from_str::<Line<DataMsg>>(&data_frame(&nested)).is_err());
    assert!(serde_json::from_str::<Line<ControlMsg>>(&control_frame(&nested)).is_err());

    // RUSTSEC-2026-0649: deserializing `RawValue` from a `Map` must validate
    // that the inner string is a single well-formed JSON value.
    let injected = r#"{"$serde_json::private::RawValue":"1,\"role\":\"admin\""}"#;
    let map: serde_json::Map<String, Value> = serde_json::from_str(injected).unwrap();
    assert!(<Box<serde_json::value::RawValue> as serde::Deserialize>::deserialize(&map).is_err());
}

mod replay {
    use std::{sync::Arc, time::Duration};

    use anyhow::{Context, Result};
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use crate::{
        action::Action,
        app::{Core, Events, Install, NoopPlatform, State},
        config::Config,
        link::{
            Role,
            serve::{self, Clients},
            wire::{CallId, ClientId, ControlMsg, Hello, Line, Outcome, PROTOCOL, encode},
        },
        session::Request,
        store::Store,
    };

    struct Silent;

    impl Events for Silent {
        fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
            Ok(())
        }
    }

    /// A call sent again after its connection dropped runs again only when a
    /// second run is harmless; any other, with no reply left to repeat, is
    /// refused at the daemon instead of running twice.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_daemon_refuses_a_repeated_call_it_cannot_answer_from_its_cache() -> Result<()> {
        let root = tempfile::tempdir()?;
        let core = Core::new(
            Arc::new(State::new(
                Install {
                    root: root.path().into(),
                    resource_dir: root.path().into(),
                    system_config_dir: root.path().into(),
                    version: "test-build".into(),
                },
                Store::open(root.path())?,
                Config::default(),
                None,
            )?),
            Arc::new(Silent),
            Arc::new(NoopPlatform),
        );
        let (client_end, daemon_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let hello = Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: "i".into(),
            capabilities: Vec::new(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let clients = Arc::new(Clients::default());
        let serving = {
            let core = core.clone();
            tokio::spawn(async move {
                let lines = BufReader::new(daemon_read).lines();
                let inbound = serve::Inbound::app();
                serve::control(
                    lines,
                    daemon_write,
                    hello,
                    &core,
                    &clients,
                    &inbound,
                    |_, _| {},
                )
                .await
            })
        };
        let (client_read, mut client_write) = tokio::io::split(client_end);
        let mut replies = BufReader::new(client_read).lines();
        replies.next_line().await?.expect("the daemon's hello");
        let calls = [
            (
                1,
                Request::Act {
                    action: Action::ForkThread {
                        id: "no-such-thread".into(),
                        item: None,
                    },
                },
            ),
            (
                2,
                Request::Act {
                    action: Action::SelectThread { id: None },
                },
            ),
        ];
        for (id, request) in calls {
            let line = encode(&Line::Msg(ControlMsg::Call {
                id: CallId(id),
                request,
                replay: true,
            }));
            client_write
                .write_all(format!("{line}\n").as_bytes())
                .await?;
        }
        let mut outcomes = std::collections::HashMap::new();
        while outcomes.len() < 2 {
            let line = replies.next_line().await?.expect("a reply");
            if let Line::Msg(ControlMsg::Reply { id, outcome }) =
                serde_json::from_str::<Line<ControlMsg>>(&line)?
            {
                outcomes.insert(id.0, outcome);
            }
        }
        assert!(
            matches!(&outcomes[&1], Outcome::Refused(reason) if reason.contains("may have run")),
            "{:?}",
            outcomes[&1]
        );
        assert!(matches!(outcomes[&2], Outcome::Ok(_)), "{:?}", outcomes[&2]);
        drop(client_write);
        drop(replies);
        serving.abort();
        Ok(())
    }

    /// A core with a fresh store under `root`: a daemon just started, with
    /// no reply cache.
    fn fresh(root: &std::path::Path) -> Result<Core> {
        Ok(Core::new(
            Arc::new(State::new(
                Install {
                    root: root.into(),
                    resource_dir: root.into(),
                    system_config_dir: root.into(),
                    version: "test-build".into(),
                },
                Store::open(root)?,
                Config::default(),
                None,
            )?),
            Arc::new(Silent),
            Arc::new(NoopPlatform),
        ))
    }

    /// Sends `calls`, by id, from `client` on a control connection of its
    /// own, each as one sent again after its link dropped when `replay`, and
    /// answers what `core` replied to each, in order.
    async fn answers(
        core: &Core,
        client: &ClientId,
        calls: Vec<(u64, Request)>,
        replay: bool,
    ) -> Result<Vec<Outcome>> {
        let (client_end, daemon_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let hello = Hello {
            role: Role::Control,
            client: client.clone(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: "restarted".into(),
            capabilities: Vec::new(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let clients = Arc::new(Clients::default());
        let serving = {
            let core = core.clone();
            tokio::spawn(async move {
                let lines = BufReader::new(daemon_read).lines();
                let inbound = serve::Inbound::app();
                serve::control(
                    lines,
                    daemon_write,
                    hello,
                    &core,
                    &clients,
                    &inbound,
                    |_, _| {},
                )
                .await
            })
        };
        let (client_read, mut client_write) = tokio::io::split(client_end);
        let mut replies = BufReader::new(client_read).lines();
        replies.next_line().await?.expect("the daemon's hello");
        let count = calls.len();
        let ids: Vec<u64> = calls.iter().map(|(id, _)| *id).collect();
        for (id, request) in calls {
            let line = encode(&Line::Msg(ControlMsg::Call {
                id: CallId(id),
                request,
                replay,
            }));
            client_write
                .write_all(format!("{line}\n").as_bytes())
                .await?;
        }
        let mut outcomes = std::collections::BTreeMap::new();
        while outcomes.len() < count {
            let line = tokio::time::timeout(Duration::from_secs(10), replies.next_line())
                .await
                .context("no answer to a call")??
                .expect("a reply");
            if let Line::Msg(ControlMsg::Reply { id, outcome }) =
                serde_json::from_str::<Line<ControlMsg>>(&line)?
            {
                outcomes.insert(id.0, outcome);
            }
        }
        drop(client_write);
        drop(replies);
        serving.abort();
        Ok(ids
            .iter()
            .map(|id| outcomes.remove(id).expect("an answer"))
            .collect())
    }

    /// Asking which host a thread lives on writes nothing, so a daemon that
    /// restarted answers it when it is sent again after the link dropped,
    /// rather than refusing it as one that may have run. A message's and an
    /// answer's send ask it first, so that refusal failed sends that never
    /// started.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_restarted_daemon_answers_a_thread_host_sent_again() -> Result<()> {
        let request = |thread: &str| Request::Backend {
            method: "thread_host".into(),
            params: serde_json::json!({"threadId": thread}),
        };
        let root = tempfile::tempdir()?;
        let core = fresh(root.path())?;
        let thread = crate::stop_all_tests::create(&mut core.state.store.lock(), "Elsewhere")?;
        let host = core.state.store.lock().thread(&thread)?.host;
        let outcomes =
            answers(&core, &ClientId::fresh(), vec![(1, request(&thread))], true).await?;
        let Outcome::Ok(raw) = &outcomes[0] else {
            panic!("the thread's host, not {:?}", outcomes[0]);
        };
        assert_eq!(
            serde_json::from_str::<Value>(raw.get())?,
            serde_json::json!(host)
        );
        // The link client asks the same question before sending a call again.
        assert!(request(&thread).replay_safe());
        Ok(())
    }

    /// The backend methods that only read, which a window asks for as
    /// Settings opens, are answered when sent again to a daemon that
    /// restarted, rather than refused as calls that may have run.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_restarted_daemon_answers_settings_reads_sent_again() -> Result<()> {
        let root = tempfile::tempdir()?;
        let core = fresh(root.path())?;
        core.state
            .sign_ins
            .configure(&std::collections::BTreeMap::from([(
                "service".to_owned(),
                crate::oauth::tests::config("https://auth.example"),
            )]));
        let methods = [
            "provider_presets",
            "linked_sign_ins",
            "sign_in_status",
            "worktree_directory",
            "worktree_cleanup_report",
            "hosts",
            "sounds",
        ];
        let request = |method: &str| Request::Backend {
            method: method.into(),
            params: match method {
                "sign_in_status" => serde_json::json!({"account": "service"}),
                _ => Value::Null,
            },
        };
        let calls = (1..).zip(methods.map(request)).collect();
        let outcomes = answers(&core, &ClientId::fresh(), calls, true).await?;
        let answers = methods
            .iter()
            .zip(&outcomes)
            .map(|(method, outcome)| {
                let Outcome::Ok(raw) = outcome else {
                    panic!("{method} sent again is answered, not {outcome:?}");
                };
                Ok((*method, serde_json::from_str::<Value>(raw.get())?))
            })
            .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
        assert!(
            answers["provider_presets"]
                .as_array()
                .is_some_and(|presets| !presets.is_empty()),
            "{answers:?}"
        );
        assert_eq!(answers["linked_sign_ins"], serde_json::json!({"hosts": {}}));
        assert_eq!(answers["sign_in_status"]["signedIn"], false, "{answers:?}");
        assert_eq!(
            answers["hosts"]["hosts"],
            serde_json::json!([]),
            "{answers:?}"
        );
        assert!(answers["hosts"]["self"]["name"].is_string(), "{answers:?}");
        assert_eq!(answers["worktree_cleanup_report"], Value::Null);
        assert!(answers["worktree_directory"].is_string(), "{answers:?}");
        assert!(answers["sounds"]["sounds"].is_array(), "{answers:?}");
        // The link client asks the same question before sending a call again.
        for method in methods {
            assert!(request(method).replay_safe(), "{method}");
        }
        Ok(())
    }

    /// A call no table declares, sent again after its link dropped, is
    /// refused as unknown, as it is the first time: it never runs, so the
    /// daemon can tell it did not, and says nothing of it having run
    /// (`REPLAY_UNKNOWN`).
    #[tokio::test(flavor = "multi_thread")]
    async fn an_undeclared_call_sent_again_is_refused_as_unknown() -> Result<()> {
        let root = tempfile::tempdir()?;
        let core = fresh(root.path())?;
        let calls = vec![(
            1,
            Request::Backend {
                method: "review_early_operation".into(),
                params: Value::Null,
            },
        )];
        for replay in [true, false] {
            let outcomes = answers(&core, &ClientId::fresh(), calls.clone(), replay).await?;
            assert!(
                matches!(&outcomes[0], Outcome::Refused(reason)
                    if reason == "Unknown backend operation: review_early_operation"),
                "replay: {replay}: {:?}",
                outcomes[0]
            );
        }
        Ok(())
    }

    /// A control call whose handler panics is logged where the panic is
    /// caught: the call, its client and its id, and the panic's text with
    /// its credentials taken out. Its caller's refusal comes from the
    /// claim's guard as well (`Claimed`), so this checks the log on its own.
    #[tokio::test]
    async fn a_control_call_whose_handler_panics_is_logged_without_its_credentials() -> Result<()> {
        let logged = Arc::new(std::sync::Mutex::new(Vec::new()));
        // The test's runtime has one thread, so every task's events reach
        // this subscriber.
        let _logging =
            tracing::subscriber::set_default(serve::panic_report_tests::Logged(logged.clone()));
        let root = tempfile::tempdir()?;
        let core = fresh(root.path())?;
        let client = ClientId::fresh();
        crate::link::serve::panic_hook::arm(&client, "act");
        let select = Request::Act {
            action: Action::SelectThread { id: None },
        };
        let outcomes = answers(&core, &client, vec![(41, select)], false).await?;
        // `answers`' client names nothing in its hello, so it is told the
        // call failed, as one that does not park a call that may have run.
        assert!(
            serve::failed_partway(&outcomes[0], "act", false),
            "{:?}",
            outcomes[0]
        );
        let logged = logged.lock().unwrap().join("\n");
        let line = logged
            .lines()
            .find(|line| line.contains("a link call's handler panicked"))
            .unwrap_or_else(|| panic!("no line logs the panic where it was caught: {logged}"));
        for field in [
            "call=\"act\" ".to_owned(),
            format!("client={} ", client.0),
            "id=41 ".to_owned(),
            "a test made the act handler panic at https://example.invalid/repo".to_owned(),
        ] {
            assert!(line.contains(&field), "{field} is not in {line}");
        }
        assert!(!logged.contains("REVIEW_ONLY_SECRET"), "{logged}");
        Ok(())
    }

    /// What a window's hello names: that it parks a call that may have run,
    /// or nothing (`parks`).
    fn capabilities(parks: bool) -> Vec<String> {
        if parks {
            vec![crate::link::PARKS_MAY_HAVE_RUN.to_owned()]
        } else {
            Vec::new()
        }
    }

    /// The window `hello` names, as the daemon serves it (`river-pilot-daemon`'s
    /// `serve`): told a call may have run only if it parks one.
    fn window(hello: &Hello) -> serve::Inbound {
        let mut inbound = serve::Inbound::app();
        inbound.parks = serve::parks(&hello.capabilities);
        inbound
    }

    /// A call whose handler panics is answered with a refusal that names it,
    /// and a copy sent again after a drop gets that refusal from the cache:
    /// neither waits on a call that will never finish. The daemon goes on
    /// answering later calls. A window that parks a call that may have run
    /// is told it may have run.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_daemon_answers_a_call_whose_handler_panicked() -> Result<()> {
        answers_a_call_whose_handler_panicked(true).await
    }

    /// As `the_daemon_answers_a_call_whose_handler_panicked`, to a window
    /// whose hello does not say it parks a call that may have run, as one
    /// from before parking: it is told the call failed, never that it may
    /// have run, which it would send again at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_that_does_not_park_is_told_a_call_that_panicked_failed() -> Result<()> {
        answers_a_call_whose_handler_panicked(false).await
    }

    /// Answers a panicked call to a window whose hello says it parks a call
    /// that may have run, or not (`parks`).
    async fn answers_a_call_whose_handler_panicked(parks: bool) -> Result<()> {
        let root = tempfile::tempdir()?;
        let core = Core::new(
            Arc::new(State::new(
                Install {
                    root: root.path().into(),
                    resource_dir: root.path().into(),
                    system_config_dir: root.path().into(),
                    version: "test-build".into(),
                },
                Store::open(root.path())?,
                Config::default(),
                None,
            )?),
            Arc::new(Silent),
            Arc::new(NoopPlatform),
        );
        let (client_end, daemon_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let hello = Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: "i".into(),
            capabilities: capabilities(parks),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let client = hello.client.clone();
        let clients = Arc::new(Clients::default());
        let serving = {
            let core = core.clone();
            tokio::spawn(async move {
                let lines = BufReader::new(daemon_read).lines();
                let inbound = window(&hello);
                serve::control(
                    lines,
                    daemon_write,
                    hello,
                    &core,
                    &clients,
                    &inbound,
                    |_, _| {},
                )
                .await
            })
        };
        let (client_read, mut client_write) = tokio::io::split(client_end);
        let mut replies = BufReader::new(client_read).lines();
        replies.next_line().await?.expect("the daemon's hello");
        let select = || Request::Act {
            action: Action::SelectThread { id: None },
        };
        crate::link::serve::panic_hook::arm(&client, "act");
        // Answers bounded only so the old code fails here instead of hanging.
        let mut reply_to = async |id: u64, request: Request, replay: bool| -> Result<Outcome> {
            let line = encode(&Line::Msg(ControlMsg::Call {
                id: CallId(id),
                request,
                replay,
            }));
            client_write
                .write_all(format!("{line}\n").as_bytes())
                .await?;
            loop {
                let line = tokio::time::timeout(Duration::from_secs(10), replies.next_line())
                    .await
                    .context("no answer to a call whose handler panicked")??
                    .expect("a reply");
                if let Line::Msg(ControlMsg::Reply {
                    id: answered,
                    outcome,
                }) = serde_json::from_str::<Line<ControlMsg>>(&line)?
                    && answered.0 == id
                {
                    return Ok(outcome);
                }
            }
        };
        let panicked = reply_to(1, select(), false).await?;
        // Only which call failed, as one that may have run: never what the
        // panic said, which here carries a URL's credentials.
        assert!(
            serve::failed_partway(&panicked, "act", parks),
            "{panicked:?}"
        );
        // The same call sent again, as after a dropped link: the cached refusal.
        let again = reply_to(1, select(), true).await?;
        assert!(serve::failed_partway(&again, "act", parks), "{again:?}");
        // The daemon answers the next call as usual.
        let next = reply_to(2, select(), false).await?;
        assert!(matches!(next, Outcome::Ok(_)), "{next:?}");
        serving.abort();
        Ok(())
    }

    /// A call that panics once its handler answered, before it is settled,
    /// is still settled with the refusal: its caller gets it, so does a
    /// copy sent again while it ran, which waits on it, and so does one
    /// sent after, from the cache.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_that_panics_before_it_is_settled_still_answers_its_waiters() -> Result<()> {
        settles_a_call_that_panics_before_it_is_settled(true).await
    }

    /// As `a_call_that_panics_before_it_is_settled_still_answers_its_waiters`,
    /// to a window that does not park a call that may have run: every answer
    /// says the call failed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_that_does_not_park_is_told_an_unsettled_call_failed() -> Result<()> {
        settles_a_call_that_panics_before_it_is_settled(false).await
    }

    async fn settles_a_call_that_panics_before_it_is_settled(parks: bool) -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let (client_end, daemon_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let hello = Hello {
            role: Role::Control,
            client: ClientId::fresh(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: "i".into(),
            capabilities: capabilities(parks),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let client = hello.client.clone();
        let clients = Arc::new(Clients::default());
        let serving = tokio::spawn(async move {
            let inbound = window(&hello);
            serve::control(
                BufReader::new(daemon_read).lines(),
                daemon_write,
                hello,
                &core,
                &clients,
                &inbound,
                |_, _| {},
            )
            .await
        });
        let (client_read, mut client_write) = tokio::io::split(client_end);
        let mut lines = BufReader::new(client_read).lines();
        lines.next_line().await?.expect("the daemon's hello");
        let call = |id: u64, replay: bool| {
            encode(&Line::Msg(ControlMsg::Call {
                id: CallId(id),
                request: Request::Act {
                    action: Action::SelectThread { id: None },
                },
                replay,
            }))
        };
        // Bounded only so the old code fails here instead of hanging.
        let mut next = async || -> Result<Line<ControlMsg>> {
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await
                .context("no answer to a call that panicked before it was settled")??
                .context("the control connection closed")?;
            Ok(serde_json::from_str(&line)?)
        };
        let refused = |outcome: &Outcome| serve::failed_partway(outcome, "act", parks);
        let (release, released) = tokio::sync::oneshot::channel();
        crate::link::serve::panic_hook::arm_settling(&client, "act", Some(released));
        // The call, then a copy of it while it runs, as after a dropped
        // link; the pong behind them says both were read, so the copy
        // waits on the call.
        let ping = encode(&Line::<ControlMsg>::Ping { seq: 1 });
        client_write
            .write_all(format!("{}\n{}\n{ping}\n", call(1, false), call(1, true)).as_bytes())
            .await?;
        loop {
            match next().await? {
                Line::Pong { seq: 1 } => break,
                Line::Msg(ControlMsg::Reply { id, outcome }) => {
                    anyhow::bail!("call {} answered before it panicked: {outcome:?}", id.0)
                }
                _ => {}
            }
        }
        release
            .send(())
            .ok()
            .context("the call never reached the hook")?;
        // Two answers: the call's own, and the copy that waited on it.
        for answer in ["the call", "the copy that waited"] {
            let outcome = loop {
                if let Line::Msg(ControlMsg::Reply { id, outcome }) = next().await?
                    && id == CallId(1)
                {
                    break outcome;
                }
            };
            assert!(refused(&outcome), "{answer}: {outcome:?}");
        }
        // A copy sent after: the cached refusal.
        client_write
            .write_all(format!("{}\n", call(1, true)).as_bytes())
            .await?;
        let cached = loop {
            if let Line::Msg(ControlMsg::Reply { id, outcome }) = next().await?
                && id == CallId(1)
            {
                break outcome;
            }
        };
        assert!(refused(&cached), "{cached:?}");
        // The daemon answers the next call as usual.
        client_write
            .write_all(format!("{}\n", call(2, false)).as_bytes())
            .await?;
        let answered = loop {
            if let Line::Msg(ControlMsg::Reply { id, outcome }) = next().await?
                && id == CallId(2)
            {
                break outcome;
            }
        };
        assert!(matches!(answered, Outcome::Ok(_)), "{answered:?}");
        serving.abort();
        Ok(())
    }
}

#[test]
fn a_hello_names_the_link_level_its_sender_speaks() {
    use crate::link::wire::{ClientId, Hello, LINK_LEVEL, PROTOCOL, Role};
    let hello = |link_level, capabilities: &[&str]| Hello {
        role: Role::Control,
        client: ClientId::fresh(),
        protocol: PROTOCOL,
        host: String::new(),
        name: String::new(),
        version: String::new(),
        instance: String::new(),
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
        link_level,
        shared: false,
        os: None,
        home: None,
    };
    assert_eq!(hello(LINK_LEVEL + 1, &[]).level(), LINK_LEVEL + 1);
    assert_eq!(hello(0, &[crate::session::HOSTS_CAPABILITY]).level(), 2);
    assert_eq!(hello(0, &[]).level(), 1);
}

#[test]
fn a_hello_from_a_build_before_link_level_decodes_at_its_level() {
    use crate::link::wire::{ControlMsg, Line};
    for (fields, instance, link_level, level) in [
        ("", "", 0, 2),
        (r#","instance":"i""#, "i", 0, 2),
        (r#","instance":"i","link_level":3"#, "i", 3, 3),
    ] {
        let line = format!(
            r#"{{"hello":{{"role":"control","client":"c","protocol":1,"capabilities":["hosts"]{fields}}}}}"#
        );
        let Line::<ControlMsg>::Hello(hello) = serde_json::from_str(&line).unwrap() else {
            panic!("not a hello: {line}");
        };
        assert_eq!(
            (hello.instance.as_str(), hello.link_level, hello.level()),
            (instance, link_level, level),
            "{line}"
        );
        assert!(!hello.shared);
    }
}

#[test]
fn hello_shared_flag_omits_false_and_round_trips_true() {
    use crate::link::wire::{
        ClientId, ControlMsg, Hello, LINK_LEVEL, Line, PROTOCOL, Role, encode,
    };
    let mut hello = Hello {
        role: Role::Control,
        client: ClientId("c".into()),
        protocol: PROTOCOL,
        host: String::new(),
        name: String::new(),
        version: String::new(),
        instance: String::new(),
        capabilities: vec![crate::session::HOSTS_CAPABILITY.to_owned()],
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    };
    let personal = encode(&Line::<ControlMsg>::Hello(hello.clone()));
    assert!(!personal.contains("\"shared\""), "{personal}");
    assert!(!personal.contains("\"os\""), "{personal}");
    assert!(!personal.contains("\"home\""), "{personal}");
    hello.shared = true;
    hello.os = Some("linux".into());
    hello.home = Some("/home/ada".into());
    let shared = encode(&Line::<ControlMsg>::Hello(hello));
    assert!(shared.contains("\"shared\":true"), "{shared}");
    assert!(shared.contains("\"os\":\"linux\""), "{shared}");
    assert!(shared.contains("\"home\":\"/home/ada\""), "{shared}");
    let Line::<ControlMsg>::Hello(decoded) = serde_json::from_str(&shared).unwrap() else {
        panic!("not a hello: {shared}");
    };
    assert!(decoded.shared);
    assert_eq!(decoded.os.as_deref(), Some("linux"));
    assert_eq!(decoded.home.as_deref(), Some("/home/ada"));
    // An older build omits os and home; decoding defaults both to None.
    let Line::<ControlMsg>::Hello(older) = serde_json::from_str(&personal).unwrap() else {
        panic!("not a hello: {personal}");
    };
    assert_eq!(older.os, None);
    assert_eq!(older.home, None);
}

mod superseded {
    use std::{sync::Arc, time::Duration};

    use anyhow::{Context, Result};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
        task::JoinHandle,
        time::timeout,
    };

    use crate::{
        app::Core,
        link::{
            Role,
            serve::{self, Broadcast, Clients, Feed, Inbound},
            wire::{ClientId, ControlMsg, Hello, Line, PROTOCOL, encode},
        },
        peers::Session,
    };

    const WAIT: Duration = Duration::from_secs(10);

    /// Serves one connection of a peer as the daemon does once the peer is
    /// listed; `inbound` was made when its hello arrived.
    pub(super) fn serve(
        core: &Core,
        clients: &Arc<Clients>,
        client: &ClientId,
        inbound: Inbound,
        role: Role,
    ) -> (DuplexStream, JoinHandle<Result<()>>) {
        let (client_end, daemon_end) = tokio::io::duplex(64 * 1024);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let hello = Hello {
            role,
            client: client.clone(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: "i".into(),
            capabilities: Vec::new(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let (core, clients) = (core.clone(), clients.clone());
        let heard_by = serve::HeardBy::default();
        if let Some(calls) = &inbound.calls {
            heard_by.set(calls.clone());
        }
        let serving = tokio::spawn(async move {
            let lines = BufReader::new(serve::Hearing::new(daemon_read, heard_by)).lines();
            match role {
                Role::Control => {
                    serve::control(
                        lines,
                        daemon_write,
                        hello,
                        &core,
                        &clients,
                        &inbound,
                        |_, _| {},
                    )
                    .await
                }
                Role::Data => {
                    serve::data(
                        lines,
                        daemon_write,
                        hello,
                        &core,
                        &clients,
                        &inbound,
                        Broadcast::default().subscribe(),
                        Feed::Events {
                            selected: |_: &str| false,
                        },
                        || {},
                    )
                    .await
                }
            }
        });
        (client_end, serving)
    }

    /// A link can be replaced after its peer was listed and before the
    /// connection that listed it is served. That connection must still
    /// close, on control and on data, or it would be served for good beside
    /// the link that replaced it. Closing ends the connections open at the
    /// time, not the peer's later ones: the same daemon may dial again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_closed_before_its_connection_is_served_still_closes_it() -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let clients = Arc::new(Clients::default());
        let client = ClientId::fresh();
        let calls = clients.peer_calls(&client, "laptop");
        for role in [Role::Control, Role::Data] {
            let inbound = Inbound::peer("laptop-host", calls.clone());
            calls.close();
            let (client_end, serving) = serve(&core, &clients, &client, inbound, role);
            timeout(WAIT, serving).await.with_context(|| {
                format!("a closed link's {role:?} connection is still served")
            })???;
            assert!(!calls.connected(), "{role:?}");
            drop(client_end);
        }

        let inbound = Inbound::peer("laptop-host", calls.clone());
        let (client_end, serving) = serve(&core, &clients, &client, inbound, Role::Control);
        let (read, mut write) = tokio::io::split(client_end);
        let ping = encode(&Line::<ControlMsg>::Ping { seq: 7 });
        write.write_all(format!("{ping}\n").as_bytes()).await?;
        let mut lines = BufReader::new(read).lines();
        timeout(WAIT, async {
            loop {
                let line = lines.next_line().await?.context("the connection closed")?;
                if matches!(
                    serde_json::from_str(&line)?,
                    Line::<ControlMsg>::Pong { seq: 7 }
                ) {
                    return anyhow::Ok(());
                }
            }
        })
        .await
        .context("a connection opened after the close was not served")??;
        assert!(calls.connected());

        calls.close();
        timeout(WAIT, serving)
            .await
            .context("a served connection outlived its link's close")???;
        assert!(!calls.connected());
        Ok(())
    }

    /// A peer's link that stops sending anything, its pings included, is
    /// closed `PEER_GONE` after its last byte, on control and on data, so
    /// the link is unregistered instead of timing out every call until the
    /// machine on the far side wakes. Pings on either connection keep it,
    /// and so do the bytes of a line still arriving.
    #[tokio::test(start_paused = true)]
    async fn a_peer_link_silent_for_peer_gone_is_closed() -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let clients = Arc::new(Clients::default());
        let client = ClientId::fresh();
        let calls = clients.peer_calls(&client, "laptop");
        let (control_end, control) = serve(
            &core,
            &clients,
            &client,
            Inbound::peer("laptop-host", calls.clone()),
            Role::Control,
        );
        let (mut data_end, data) = serve(
            &core,
            &clients,
            &client,
            Inbound::peer("laptop-host", calls.clone()),
            Role::Data,
        );
        let (read, mut write) = tokio::io::split(control_end);
        let mut lines = BufReader::new(read).lines();
        let ping = format!("{}\n", encode(&Line::<ControlMsg>::Ping { seq: 1 }));
        let long = serve::PEER_GONE * 2;
        let each_second = || tokio::time::sleep(Duration::from_secs(1));

        let started = tokio::time::Instant::now();
        while started.elapsed() < long {
            write.write_all(ping.as_bytes()).await?;
            timeout(WAIT, async {
                loop {
                    let line = lines.next_line().await?.context("the connection closed")?;
                    if matches!(
                        serde_json::from_str(&line)?,
                        Line::<ControlMsg>::Pong { .. }
                    ) {
                        return anyhow::Ok(());
                    }
                }
            })
            .await
            .context("a pinging peer's control connection stopped answering")??;
            each_second().await;
        }
        assert!(calls.connected(), "pings on control keep the link");

        let started = tokio::time::Instant::now();
        while started.elapsed() < long {
            data_end.write_all(ping.as_bytes()).await?;
            each_second().await;
        }
        assert!(calls.connected(), "pings on data alone keep the link");

        let started = tokio::time::Instant::now();
        write.write_all(b"{\"msg\":").await?;
        while started.elapsed() < long {
            write.write_all(b" ").await?;
            each_second().await;
        }
        assert!(calls.connected(), "a line still arriving keeps the link");
        assert!(!control.is_finished() && !data.is_finished());

        write.write_all(b" ").await?;
        let last_byte = tokio::time::Instant::now();
        timeout(long, control)
            .await
            .context("a silent peer's control connection was never closed")???;
        let closed_after = last_byte.elapsed();
        assert!(
            closed_after >= serve::PEER_GONE
                && closed_after < serve::PEER_GONE + Duration::from_secs(2),
            "closed {closed_after:?} after the last byte"
        );
        timeout(WAIT, data)
            .await
            .context("a silent peer's data connection outlived its link's close")???;
        assert!(!calls.connected());
        drop((write, lines, data_end));
        Ok(())
    }
}

mod catch_up {
    use std::{sync::Arc, time::Duration};

    use anyhow::{Context, Result};
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        time::timeout,
    };

    use super::superseded::serve;
    use crate::{
        action::Actor,
        app::Core,
        link::{
            Role,
            serve::{Clients, Inbound},
            wire::{ClientId, ControlMsg, Line, Outcome, encode},
        },
        peers::{Peer, Session},
        projector_tests::thread,
    };

    const WAIT: Duration = Duration::from_secs(10);

    /// The event for an item `far` wrote to `thread` and no longer holds, so
    /// only the event can bring it.
    fn item_event(far: &Core, thread: &str, id: &str) -> Result<Value> {
        let mut store = far.state.store.lock();
        store.event(&json!({"kind": "item", "threadId": thread, "item": {
            "id": id, "threadId": thread, "kind": "assistant", "text": id, "state": "complete"
        }}))?;
        let sent = crate::store::rows(
            &store.conn,
            "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND id=?2",
            [thread, id],
        )?;
        store.conn.execute(
            "DELETE FROM items WHERE thread_id=?1 AND id=?2",
            [thread, id],
        )?;
        Ok(json!({"kind": "item", "threadId": thread, "item": sent[0]}))
    }

    /// A peer's control connection is replaced while its data connection
    /// stays open. The copies of its threads are caught up once the new
    /// connection carries calls, and an event the peer sent during the
    /// catch-up is applied after it. A catch-up started before the
    /// connection carried calls found the peer offline, and nothing started
    /// another.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_replaced_control_connection_beside_an_open_data_connection_is_caught_up()
    -> Result<()> {
        let (_far_root, far) = crate::session_tests::core()?;
        let (_root, core) = crate::session_tests::core()?;
        let host = far.state.store.lock().host.clone();
        let own = core.state.store.lock().host.clone();
        let id = thread(&far, "Theirs")?;
        let clients = Arc::new(Clients::default());
        let client = ClientId::fresh();
        let calls = clients.peer_calls(&client, "far");
        let session: Arc<dyn Session> = calls.clone();
        let (_data, _serving) = serve(
            &core,
            &clients,
            &client,
            Inbound::peer(&host, calls.clone()),
            Role::Data,
        );
        timeout(WAIT, async {
            while !clients.data_open(&client) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .context("the data connection never opened")?;

        for held in ["first", "second"] {
            core.state.peers.register(Arc::new(Peer::new(
                host.clone(),
                "far".into(),
                session.clone(),
            )))?;
            let peer = core.state.peers.get(&host).context("the peer is listed")?;
            let (control, serving) = serve(
                &core,
                &clients,
                &client,
                Inbound::peer(&host, calls.clone()),
                Role::Control,
            );
            let (read, mut write) = tokio::io::split(control);
            let mut lines = BufReader::new(read).lines();
            let mut asked = false;
            timeout(WAIT, async {
                while !peer.synced() {
                    let Ok(line) = timeout(Duration::from_millis(50), lines.next_line()).await
                    else {
                        continue;
                    };
                    let line = line?.context("the control connection closed")?;
                    let Ok(Line::Msg(ControlMsg::Call {
                        id: call, request, ..
                    })) = serde_json::from_str::<Line<ControlMsg>>(&line)
                    else {
                        continue;
                    };
                    if !std::mem::replace(&mut asked, true) {
                        let event = item_event(&far, &id, held)?;
                        crate::peers::receive(&core, &host, "river-pilot-event", &event)?;
                    }
                    let actor = Actor::Peer(own.clone());
                    let answer = crate::session::handle_in(&far, actor, request, None).await?;
                    let outcome = Outcome::Ok(serde_json::value::to_raw_value(&answer)?);
                    let reply = encode(&Line::Msg(ControlMsg::Reply { id: call, outcome }));
                    write.write_all(format!("{reply}\n").as_bytes()).await?;
                }
                anyhow::Ok(())
            })
            .await
            .with_context(|| format!("no catch-up followed the control connection ({held})"))??;
            let items = crate::store::rows(
                &core.state.store.lock().conn,
                "SELECT json_quote(id) FROM items WHERE thread_id=?1 AND id=?2",
                [id.as_str(), held],
            )?;
            assert_eq!(items, [json!(held)], "the event held during the catch-up");

            write.shutdown().await?;
            drop((lines, write));
            timeout(WAIT, serving)
                .await
                .context("the control connection was still served")???;
            core.state.peers.unregister(&host, &session);
        }
        Ok(())
    }
}

mod fork_completion {
    use std::{sync::Arc, time::Duration};

    use anyhow::{Context, Result};
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncBufReadExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf},
        time::timeout,
    };

    use crate::{
        app::{Core, Install, NoopPlatform, State},
        config::Config,
        link::{
            FORK_COMPLETION, Role,
            serve::{self, Broadcast, Clients, Feed, Inbound},
            wire::{ClientId, DataMsg, Hello, Line, PROTOCOL},
        },
        session::HOSTS_CAPABILITY,
        store::Store,
    };

    const WAIT: Duration = Duration::from_secs(30);

    struct Peer {
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
    }

    /// A peer daemon's data connection to `core`, whose hello named
    /// `capabilities`.
    fn connect(
        core: &Core,
        clients: &Arc<Clients>,
        broadcast: &Broadcast,
        name: &str,
        capabilities: &[&str],
    ) -> Peer {
        let client = ClientId::fresh();
        let calls = clients.peer_calls(&client, name);
        calls.set_capabilities(
            &capabilities
                .iter()
                .map(|capability| (*capability).to_owned())
                .collect::<Vec<_>>(),
        );
        let inbound = Inbound::peer(&format!("{name}-host"), calls);
        let (client_end, daemon_end) = tokio::io::duplex(1 << 20);
        let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
        let hello = Hello {
            role: Role::Data,
            client,
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: "i".into(),
            capabilities: Vec::new(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        };
        let events = broadcast.subscribe();
        let (core, clients) = (core.clone(), clients.clone());
        tokio::spawn(async move {
            serve::data(
                BufReader::new(daemon_read).lines(),
                daemon_write,
                hello,
                &core,
                &clients,
                &inbound,
                events,
                Feed::Events {
                    selected: |_: &str| false,
                },
                || {},
            )
            .await
        });
        let (read, writer) = tokio::io::split(client_end);
        Peer {
            lines: BufReader::new(read).lines(),
            writer,
        }
    }

    /// Reads `peer`'s data lines until `last` matches one, returning every
    /// message up to and including it.
    async fn read_until(peer: &mut Peer, last: impl Fn(&DataMsg) -> bool) -> Result<Vec<DataMsg>> {
        let mut read = Vec::new();
        timeout(WAIT, async {
            loop {
                let line = peer
                    .lines
                    .next_line()
                    .await?
                    .context("the data connection closed")?;
                let Ok(Line::Msg(message)) = serde_json::from_str::<Line<DataMsg>>(&line) else {
                    continue;
                };
                let done = last(&message);
                read.push(message);
                if done {
                    return anyhow::Ok(());
                }
            }
        })
        .await
        .context("the awaited frame never arrived")??;
        Ok(read)
    }

    fn named(message: &DataMsg, event: &str) -> Option<Value> {
        match message {
            DataMsg::Event { name, payload } if name == event => {
                serde_json::from_str(payload.get()).ok()
            }
            _ => None,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_without_fork_completion_sees_a_fork_only_once_its_copy_completes() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let broadcast = Arc::new(Broadcast::default());
        let state = State::new(
            Install {
                root: root.path().to_owned(),
                resource_dir: root.path().to_owned(),
                system_config_dir: root.path().to_owned(),
                version: "test".into(),
            },
            Store::open(root.path())?,
            Config::default(),
            None,
        )?;
        let core = Core::new(Arc::new(state), broadcast.clone(), Arc::new(NoopPlatform));
        let clients = Arc::new(Clients::default());
        let mut legacy = connect(&core, &clients, &broadcast, "legacy", &[HOSTS_CAPABILITY]);
        let mut current = connect(
            &core,
            &clients,
            &broadcast,
            "current",
            &[HOSTS_CAPABILITY, FORK_COMPLETION],
        );
        let fork = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        let about = |message: &DataMsg| {
            named(message, "river-pilot-event").filter(|event| event["threadId"] == fork.as_str())
        };
        let daily = |message: &DataMsg| named(message, "river-pilot-daily").is_some();
        let barrier = |core: &Core| core.emit("river-pilot-daily", Value::Null);

        crate::fork::hide(&other);
        crate::fork::hide(&fork);
        core.emit(
            "river-pilot-event",
            json!({"kind": "thread", "threadId": fork, "thread": {"id": fork, "reportsTo": other,
                "setup": {"state": "preparing", "detail": "Copying history"}}}),
        )?;
        barrier(&core)?;
        let legacy_copying = read_until(&mut legacy, daily).await?;
        let current_copying = read_until(&mut current, daily).await?;
        crate::fork::reveal(&fork);
        crate::fork::reveal(&other);
        core.emit(
            "river-pilot-event",
            json!({"kind": "thread", "threadId": fork, "thread": {"id": fork}, "items": []}),
        )?;
        barrier(&core)?;
        let legacy_copied = read_until(&mut legacy, daily).await?;
        let current_copied = read_until(&mut current, daily).await?;

        assert!(
            !legacy_copying
                .iter()
                .any(|message| about(message).is_some()),
            "a peer without {FORK_COMPLETION} is not shown a fork while it copies, even one naming another copying fork"
        );
        assert!(
            current_copying
                .iter()
                .any(|message| about(message).is_some()),
            "a peer with {FORK_COMPLETION} sees the fork while it copies"
        );
        for copied in [&legacy_copied, &current_copied] {
            assert_eq!(
                copied
                    .iter()
                    .filter(|message| about(message).is_some())
                    .count(),
                1,
                "every peer gets the copied fork once"
            );
        }
        assert!(
            ![
                legacy_copying,
                current_copying,
                legacy_copied,
                current_copied
            ]
            .iter()
            .flatten()
            .any(|message| matches!(message, DataMsg::Resync)),
            "a fork's completion sends no resync"
        );
        drop((legacy.writer, current.writer));
        Ok(())
    }
}

mod focus {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf},
        task::JoinHandle,
        time::timeout,
    };

    use super::item;
    use crate::{
        app::{Core, Events},
        link::{
            Role,
            serve::{self, Broadcast, Calls, Clients, Feed, Inbound},
            wire::{ClientId, ControlMsg, DataMsg, Hello, Line, PROTOCOL, encode},
        },
    };

    const WAIT: Duration = Duration::from_secs(10);
    /// A shown thread's next copy arrives in about `SELECTED_FRAME`; any
    /// other thread's no sooner than `BACKGROUND_FRAME` (1 s) after its
    /// first, so this leaves loaded runners 700 ms.
    const SELECTED_WITHIN: Duration = Duration::from_millis(800);

    fn hello(role: Role, client: &ClientId) -> Hello {
        Hello {
            role,
            client: client.clone(),
            protocol: PROTOCOL,
            host: String::new(),
            name: String::new(),
            version: String::new(),
            instance: "i".into(),
            capabilities: Vec::new(),
            link_level: crate::link::wire::LINK_LEVEL,
            shared: false,
            os: None,
            home: None,
        }
    }

    struct Hub {
        core: Core,
        clients: Arc<Clients>,
        client: ClientId,
        calls: Arc<Calls>,
    }

    impl Hub {
        fn new(core: &Core) -> Self {
            let clients = Arc::new(Clients::default());
            let client = ClientId::fresh();
            let calls = clients.peer_calls(&client, "hub");
            Self {
                core: core.clone(),
                clients,
                client,
                calls,
            }
        }

        fn control(&self) -> Control {
            let (end, daemon_end) = tokio::io::duplex(64 * 1024);
            let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
            let (core, clients) = (self.core.clone(), self.clients.clone());
            let inbound = Inbound::peer("hub-host", self.calls.clone());
            let hello = hello(Role::Control, &self.client);
            let served = tokio::spawn(async move {
                serve::control(
                    BufReader::new(daemon_read).lines(),
                    daemon_write,
                    hello,
                    &core,
                    &clients,
                    &inbound,
                    |_, _| {},
                )
                .await
            });
            let (read, writer) = tokio::io::split(end);
            Control {
                lines: BufReader::new(read).lines(),
                writer,
                served,
                pings: 0,
            }
        }

        fn data(&self, broadcast: &Broadcast) -> Lines<BufReader<ReadHalf<DuplexStream>>> {
            let (end, daemon_end) = tokio::io::duplex(1 << 20);
            let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
            let (core, clients) = (self.core.clone(), self.clients.clone());
            let inbound = Inbound::peer("hub-host", self.calls.clone());
            let (events, hello) = (broadcast.subscribe(), hello(Role::Data, &self.client));
            tokio::spawn(async move {
                serve::data(
                    BufReader::new(daemon_read).lines(),
                    daemon_write,
                    hello,
                    &core,
                    &clients,
                    &inbound,
                    events,
                    Feed::Events {
                        selected: |_: &str| false,
                    },
                    || {},
                )
                .await
            });
            BufReader::new(tokio::io::split(end).0).lines()
        }
    }

    struct Control {
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
        served: JoinHandle<Result<()>>,
        pings: u64,
    }

    impl Control {
        /// Says the window shows `thread`, and waits until the daemon has
        /// read it.
        async fn shows(&mut self, thread: Option<&str>) -> Result<()> {
            self.pings += 1;
            let seq = self.pings;
            let focus = encode(&Line::Msg(ControlMsg::Focus {
                focused: false,
                thread: thread.map(str::to_owned),
            }));
            let ping = encode(&Line::<ControlMsg>::Ping { seq });
            self.writer
                .write_all(format!("{focus}\n{ping}\n").as_bytes())
                .await?;
            timeout(WAIT, async {
                loop {
                    let line = self
                        .lines
                        .next_line()
                        .await?
                        .context("the control connection closed")?;
                    if matches!(
                        serde_json::from_str(&line)?,
                        Line::<ControlMsg>::Pong { seq: answered } if answered == seq
                    ) {
                        return anyhow::Ok(());
                    }
                }
            })
            .await
            .context("the control connection never answered the ping")?
        }

        async fn close(mut self) -> Result<()> {
            self.writer.shutdown().await?;
            drop(self.writer);
            timeout(WAIT, self.served)
                .await
                .context("the control connection was still served")???;
            Ok(())
        }
    }

    /// How long thread `t`'s second streaming copy takes to reach `data`,
    /// from just before its first copy.
    async fn second_copy(
        broadcast: &Broadcast,
        data: &mut Lines<BufReader<ReadHalf<DuplexStream>>>,
    ) -> Result<Duration> {
        let mut next = async |text: &str| {
            timeout(WAIT, async {
                loop {
                    let line = data
                        .next_line()
                        .await?
                        .context("the data connection closed")?;
                    let reached = match serde_json::from_str::<Line<DataMsg>>(&line) {
                        Ok(Line::Msg(DataMsg::Delta { append, .. })) => text.ends_with(&append),
                        Ok(Line::Msg(DataMsg::Event { payload, .. })) => {
                            payload.get().contains(text)
                        }
                        _ => false,
                    };
                    if reached {
                        return anyhow::Ok(());
                    }
                }
            })
            .await
            .with_context(|| format!("{text:?} never reached the hub"))?
        };
        let started = Instant::now();
        broadcast.emit(
            "river-pilot-event",
            item("t", "m", "assistant", "running", "Hel"),
        )?;
        next("Hel").await?;
        broadcast.emit(
            "river-pilot-event",
            item("t", "m", "assistant", "running", "Hello"),
        )?;
        next("Hello").await?;
        Ok(started.elapsed())
    }

    /// A hub's window shows a thread this daemon owns: the hub says so on
    /// control, and the thread's streaming text reaches it on data at the
    /// selected pace, though this daemon's own selection is elsewhere.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_thread_a_hub_shows_streams_at_the_selected_pace() -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let hub = Hub::new(&core);
        let broadcast = Broadcast::default();
        let mut control = hub.control();
        let mut data = hub.data(&broadcast);
        control.shows(Some("t")).await?;
        let took = second_copy(&broadcast, &mut data).await?;
        assert!(
            took < SELECTED_WITHIN,
            "the second copy of the shown thread took {took:?}; a thread the hub does not show waits a whole second"
        );
        Ok(())
    }

    /// A reconnect reuses the client id, and the old control connection can
    /// still deliver a focus after its replacement spoke, then close. Neither
    /// undoes what the replacement said.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_superseded_control_connection_cannot_change_what_its_replacement_shows() -> Result<()>
    {
        let (_root, core) = crate::session_tests::core()?;
        let hub = Hub::new(&core);
        let broadcast = Broadcast::default();
        let mut old = hub.control();
        old.shows(Some("t")).await?;
        let mut replacement = hub.control();
        replacement.shows(Some("t")).await?;
        old.shows(None).await?;
        old.close().await?;
        let mut data = hub.data(&broadcast);
        let took = second_copy(&broadcast, &mut data).await?;
        assert!(
            took < SELECTED_WITHIN,
            "the second copy took {took:?}: the old connection undid what its replacement shows"
        );
        drop(replacement);
        Ok(())
    }
}

/// A daemon's calls to a peer that dialed it: a call with a large reply
/// goes on the data connection when the peer answers calls there
/// (`DATA_CALLS`), so it never holds up control; otherwise on control, as
/// a peer from before it expects.
mod data_calls {
    use std::{sync::Arc, time::Duration};

    use anyhow::{Context, Result};
    use serde_json::value::RawValue;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf},
        time::timeout,
    };

    use crate::{
        link::{
            DATA_CALLS, LINK_ERROR, Role,
            serve::{Calls, Clients, Inbound},
            wire::{CallId, ClientId, ControlMsg, DataMsg, Line, Outcome, encode},
        },
        peers::Session,
        session::{HOSTS_CAPABILITY, Request},
    };

    const WAIT: Duration = Duration::from_secs(10);

    struct End {
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
        writer: WriteHalf<DuplexStream>,
    }

    /// A peer that dialed `core`: its calls, and its control and data
    /// connections, the data one's hello naming `DATA_CALLS` when `answers`.
    struct Dialer {
        core: crate::app::Core,
        client: ClientId,
        calls: Arc<Calls>,
        control: End,
        data: End,
        _root: tempfile::TempDir,
    }

    async fn dial(answers: bool) -> Result<Dialer> {
        dial_as(answers, true).await
    }

    /// `dial`, by a peer whose hello says it parks a call that may have run,
    /// as one of this build does, or not (`parks`).
    async fn dial_as(answers: bool, parks: bool) -> Result<Dialer> {
        let (root, core) = crate::session_tests::core()?;
        let clients = Arc::new(Clients::default());
        let client = ClientId::fresh();
        let calls = clients.peer_calls(&client, "laptop");
        let mut capabilities = vec![HOSTS_CAPABILITY.to_owned()];
        if answers {
            capabilities.push(DATA_CALLS.to_owned());
        }
        if parks {
            capabilities.push(crate::link::PARKS_MAY_HAVE_RUN.to_owned());
        }
        calls.set_capabilities(&capabilities);
        let mut ends = Vec::new();
        for role in [Role::Control, Role::Data] {
            let mut inbound = Inbound::peer("laptop-host", calls.clone());
            inbound.answers_on_data = answers;
            inbound.parks = crate::link::serve::parks(&capabilities);
            let (end, _serving) = super::superseded::serve(&core, &clients, &client, inbound, role);
            let (read, writer) = tokio::io::split(end);
            let mut end = End {
                lines: BufReader::new(read).lines(),
                writer,
            };
            end.lines.next_line().await?.context("no hello")?;
            ends.push(end);
        }
        let data = ends.pop().context("data")?;
        let control = ends.pop().context("control")?;
        Ok(Dialer {
            core,
            client,
            calls,
            control,
            data,
            _root: root,
        })
    }

    fn read_document() -> Request {
        Request::ReadDocument {
            path: "/notes.md".into(),
            cwd: "/".into(),
            host: None,
        }
    }

    fn ping() -> Request {
        Request::Ping {
            sent_at: "now".into(),
        }
    }

    /// The next call on control, skipping pings and the like.
    async fn control_call(end: &mut End) -> Result<(CallId, Request)> {
        timeout(WAIT, async {
            loop {
                let line = end.lines.next_line().await?.context("control closed")?;
                if let Ok(Line::Msg(ControlMsg::Call { id, request, .. })) =
                    serde_json::from_str::<Line<ControlMsg>>(&line)
                {
                    return anyhow::Ok((id, request));
                }
            }
        })
        .await
        .context("no call came on control")?
    }

    /// The next call on data, skipping frames.
    async fn data_call(end: &mut End) -> Result<(CallId, Request)> {
        timeout(WAIT, async {
            loop {
                let line = end.lines.next_line().await?.context("data closed")?;
                if let Ok(Line::Msg(DataMsg::Call { id, request })) =
                    serde_json::from_str::<Line<DataMsg>>(&line)
                {
                    return anyhow::Ok((id, request));
                }
            }
        })
        .await
        .context("no call came on data")?
    }

    fn ok(text: &str) -> Outcome {
        Outcome::Ok(RawValue::from_string(serde_json::to_string(text).unwrap()).unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_with_a_large_reply_goes_on_data_and_never_holds_up_control() -> Result<()> {
        let mut dialer = dial(true).await?;
        // A call so large it cannot all be written while the peer reads
        // nothing from data.
        let calls = dialer.calls.clone();
        let large = tokio::spawn(async move {
            calls
                .request(Request::WriteDocument {
                    path: "/big.md".into(),
                    cwd: "/".into(),
                    content: "x".repeat(1 << 20),
                    hash: String::new(),
                    host: None,
                })
                .await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        // A small call still goes on control at once and is answered.
        let calls = dialer.calls.clone();
        let small = tokio::spawn(async move { calls.request(ping()).await });
        let (id, request) = control_call(&mut dialer.control).await?;
        assert_eq!(request.name(), "ping");
        let reply = encode(&Line::Msg(ControlMsg::Reply {
            id,
            outcome: ok("pong"),
        }));
        dialer
            .control
            .writer
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        assert_eq!(timeout(WAIT, small).await???, "pong");
        assert!(!large.is_finished(), "the large call waits on data");
        // The large call came on data, and its reply goes back there.
        let (id, request) = data_call(&mut dialer.data).await?;
        assert_eq!(request.name(), "write_document");
        let reply = encode(&Line::Msg(DataMsg::Reply {
            id,
            outcome: ok("written"),
        }));
        dialer
            .data
            .writer
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        assert_eq!(timeout(WAIT, large).await???, "written");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_that_does_not_answer_on_data_gets_every_call_on_control() -> Result<()> {
        let mut dialer = dial(false).await?;
        let calls = dialer.calls.clone();
        let read = tokio::spawn(async move { calls.request(read_document()).await });
        let (id, request) = control_call(&mut dialer.control).await?;
        assert_eq!(request.name(), "read_document");
        let reply = encode(&Line::Msg(ControlMsg::Reply {
            id,
            outcome: ok("contents"),
        }));
        dialer
            .control
            .writer
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        assert_eq!(timeout(WAIT, read).await???, "contents");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_waiting_on_data_fails_when_that_connection_drops() -> Result<()> {
        let mut dialer = dial(true).await?;
        let calls = dialer.calls.clone();
        let read = tokio::spawn(async move { calls.request(read_document()).await });
        data_call(&mut dialer.data).await?;
        drop(dialer.data);
        let error = timeout(WAIT, read).await??.unwrap_err();
        assert!(
            format!("{error:#}").starts_with(LINK_ERROR)
                && format!("{error:#}").contains("data connection"),
            "{error:#}"
        );
        // Until data opens again, a call with a large reply goes on control.
        let calls = dialer.calls.clone();
        let read = tokio::spawn(async move { calls.request(read_document()).await });
        let (id, request) = control_call(&mut dialer.control).await?;
        assert_eq!(request.name(), "read_document");
        let reply = encode(&Line::Msg(ControlMsg::Reply {
            id,
            outcome: ok("contents"),
        }));
        dialer
            .control
            .writer
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        assert_eq!(timeout(WAIT, read).await???, "contents");
        Ok(())
    }

    /// A cancel sent right behind its hash on the same data connection
    /// always finds it: the hash is registered as its line is read, before
    /// the cancel's is. The hash answers none, and nothing is kept.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancel_right_behind_its_hash_on_one_connection_cancels_it() -> Result<()> {
        let mut dialer = dial(true).await?;
        let root = tempfile::tempdir()?;
        dialer.core.state.store.lock().create(
            &uuid::Uuid::new_v4().to_string(),
            "Hashed",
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
        let path = root.path().join("huge.bin");
        // Sparse: a gigabyte to read, none of it on disk.
        std::fs::File::create(&path)?.set_len(1 << 30)?;
        let call = "call-behind";
        let hash = encode(&Line::Msg(DataMsg::Call {
            id: CallId(7),
            request: Request::PathHash {
                path: path.to_str().context("path")?.into(),
                cwd: "/".into(),
                host: None,
                call: Some(call.into()),
            },
        }));
        let cancel = encode(&Line::Msg(DataMsg::Call {
            id: CallId(8),
            request: Request::CancelPathHash {
                call: call.into(),
                host: None,
            },
        }));
        dialer
            .data
            .writer
            .write_all(format!("{hash}\n{cancel}\n").as_bytes())
            .await?;
        let mut replies = std::collections::HashMap::new();
        timeout(WAIT, async {
            while replies.len() < 2 {
                let line = dialer
                    .data
                    .lines
                    .next_line()
                    .await?
                    .context("data closed")?;
                if let Ok(Line::Msg(DataMsg::Reply { id, outcome })) =
                    serde_json::from_str::<Line<DataMsg>>(&line)
                {
                    let Outcome::Ok(raw) = outcome else {
                        anyhow::bail!("call {} refused: {outcome:?}", id.0);
                    };
                    replies.insert(id.0, serde_json::from_str::<serde_json::Value>(raw.get())?);
                }
            }
            anyhow::Ok(())
        })
        .await
        .context("no answers on data")??;
        assert_eq!(replies[&8], serde_json::json!({"canceled": true}));
        assert_eq!(replies[&7], serde_json::json!({"hash": null}));
        assert_eq!(crate::files::hashes_called(call), 0, "nothing kept");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_fails_when_its_own_data_connection_drops_whatever_replaced_it() -> Result<()> {
        let (_root, core) = crate::session_tests::core()?;
        let clients = Arc::new(Clients::default());
        let client = ClientId::fresh();
        let calls = clients.peer_calls(&client, "laptop");
        calls.set_capabilities(&[HOSTS_CAPABILITY.to_owned(), DATA_CALLS.to_owned()]);
        let open = |role| {
            let mut inbound = Inbound::peer("laptop-host", calls.clone());
            inbound.answers_on_data = true;
            let (end, _serving) = super::superseded::serve(&core, &clients, &client, inbound, role);
            let (read, writer) = tokio::io::split(end);
            End {
                lines: BufReader::new(read).lines(),
                writer,
            }
        };
        let mut control = open(Role::Control);
        let mut first = open(Role::Data);
        for end in [&mut control, &mut first] {
            end.lines.next_line().await?.context("no hello")?;
        }
        let request =
            |calls: Arc<Calls>| tokio::spawn(async move { calls.request(read_document()).await });

        // A call on the first data connection; a replacement opens, then the
        // first drops: the call fails at once, not at its timeout.
        let waiting = request(calls.clone());
        data_call(&mut first).await?;
        let mut second = open(Role::Data);
        second.lines.next_line().await?.context("no hello")?;
        drop(first);
        let error = timeout(Duration::from_secs(5), waiting)
            .await
            .context("the call on the dropped connection waited for its timeout")??
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("data connection"),
            "{error:#}"
        );

        // A call on the second; a third opens and drops: the second's call
        // goes on, and its reply arrives.
        let waiting = request(calls.clone());
        let (id, _) = data_call(&mut second).await?;
        let mut third = open(Role::Data);
        third.lines.next_line().await?.context("no hello")?;
        drop(third);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !waiting.is_finished(),
            "a call failed when another connection dropped"
        );
        let reply = encode(&Line::Msg(DataMsg::Reply {
            id,
            outcome: ok("contents"),
        }));
        second
            .writer
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        assert_eq!(timeout(WAIT, waiting).await???, "contents");
        drop(control);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_its_caller_stops_waiting_for_is_forgotten_and_its_late_reply_ignored()
    -> Result<()> {
        let mut dialer = dial(true).await?;
        // A caller that gives up, as `Peer::call`'s own timeout does.
        let calls = dialer.calls.clone();
        let abandoned = tokio::spawn(async move { calls.request(read_document()).await });
        let (late, _) = data_call(&mut dialer.data).await?;
        abandoned.abort();
        assert!(abandoned.await.is_err_and(|error| error.is_cancelled()));
        assert_eq!(
            dialer.calls.waiting(),
            0,
            "a call no one waits for is still tracked"
        );

        // Its late reply changes nothing, and data still carries calls.
        let reply = encode(&Line::Msg(DataMsg::Reply {
            id: late,
            outcome: ok("late"),
        }));
        dialer
            .data
            .writer
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        let calls = dialer.calls.clone();
        let read = tokio::spawn(async move { calls.request(read_document()).await });
        let (id, _) = data_call(&mut dialer.data).await?;
        let reply = encode(&Line::Msg(DataMsg::Reply {
            id,
            outcome: ok("contents"),
        }));
        dialer
            .data
            .writer
            .write_all(format!("{reply}\n").as_bytes())
            .await?;
        assert_eq!(timeout(WAIT, read).await???, "contents");
        assert_eq!(dialer.calls.waiting(), 0);
        Ok(())
    }

    /// A call on data whose handler panics is answered with a refusal that
    /// names it, as on control, and so is one that panics past the
    /// handler's catch, before its reply goes: its caller waits for that
    /// reply. Data goes on answering later calls.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_data_call_that_panics_is_refused() -> Result<()> {
        refuses_a_data_call_that_panics(true).await
    }

    /// As `a_data_call_that_panics_is_refused`, from a peer whose hello does
    /// not say it parks a call that may have run: told each call failed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_that_does_not_park_is_told_a_data_call_failed() -> Result<()> {
        refuses_a_data_call_that_panics(false).await
    }

    async fn refuses_a_data_call_that_panics(parks: bool) -> Result<()> {
        let mut dialer = dial_as(true, parks).await?;
        let mut reply_to = async |id: u64| -> Result<Outcome> {
            let call = encode(&Line::Msg(DataMsg::Call {
                id: CallId(id),
                request: ping(),
            }));
            dialer
                .data
                .writer
                .write_all(format!("{call}\n").as_bytes())
                .await?;
            // Bounded only so the old code fails here instead of hanging.
            timeout(WAIT, async {
                loop {
                    let line = dialer
                        .data
                        .lines
                        .next_line()
                        .await?
                        .context("data closed")?;
                    if let Ok(Line::Msg(DataMsg::Reply {
                        id: answered,
                        outcome,
                    })) = serde_json::from_str::<Line<DataMsg>>(&line)
                        && answered.0 == id
                    {
                        return anyhow::Ok(outcome);
                    }
                }
            })
            .await
            .with_context(|| format!("no answer to data call {id}"))?
        };
        // Only which call failed, as one that may have run: never what the
        // panic said, which carries a URL's credentials.
        let refused =
            |outcome: &Outcome| crate::link::serve::failed_partway(outcome, "ping", parks);
        crate::link::serve::panic_hook::arm(&dialer.client, "ping");
        let in_handler = reply_to(1).await?;
        assert!(refused(&in_handler), "{in_handler:?}");
        crate::link::serve::panic_hook::arm_settling(&dialer.client, "ping", None);
        let past_catch = reply_to(2).await?;
        assert!(refused(&past_catch), "{past_catch:?}");
        let next = reply_to(3).await?;
        assert!(matches!(next, Outcome::Ok(_)), "{next:?}");
        Ok(())
    }
}
