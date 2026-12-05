use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    model::{Item, ItemState, Status, Workspace},
    needs_human::DeclaredNeed,
    queue::{Delivery, RequestOrigin},
    stop_all_tests::{ModelServer, locked_store, reopen_with},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// A Responses endpoint that records every request body. A turn's first
/// call runs `command` in bash; every later call replies with text. With a
/// long command the thread waits on tools and the turn stays open.
pub(crate) fn tool_model(command: &str) -> Result<(ModelServer, Arc<Mutex<Vec<Value>>>)> {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let command = command.to_owned();
    let server = ModelServer::start("tool-model", move |mut stream| {
        let recorded = recorded.clone();
        let command = command.clone();
        async move {
            let Some(body) = read_request(&mut stream).await else {
                return;
            };
            let first = !body["input"]
                .as_array()
                .is_some_and(|input| input.iter().any(|item| item["type"] == "function_call"));
            recorded.lock().push(body);
            let output = if first {
                json!({"type":"function_call","id":format!("fc_{}", Uuid::new_v4()),"call_id":format!("call_{}", Uuid::new_v4()),"name":"bash","arguments":json!({"command":command}).to_string()})
            } else {
                json!({"type":"message","id":format!("msg_{}", Uuid::new_v4()),"role":"assistant","content":[{"type":"output_text","text":"Noted."}]})
            };
            let events = [
                json!({"type":"response.created","response":{"id":format!("resp_{}", Uuid::new_v4())}}),
                json!({"type":"response.output_item.done","output_index":0,"item":output}),
                json!({"type":"response.completed","response":{"id":format!("resp_{}", Uuid::new_v4()),"usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12}}}),
            ];
            let mut sse = String::new();
            for event in events {
                sse.push_str(&format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap_or_default()
                ));
            }
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                    .as_bytes(),
                )
                .await;
        }
    })?;
    Ok((server, requests))
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 8192];
    let head = loop {
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    };
    let headers = String::from_utf8_lossy(&request[..head]).to_lowercase();
    if !headers.starts_with("post /v1/responses ") {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
            .await;
        return None;
    }
    let length: usize = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())?;
    while request.len() < head + length {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => request.extend_from_slice(&buffer[..read]),
        }
    }
    serde_json::from_slice(&request[head..head + length]).ok()
}

fn core_with_model(root: &Path, base_url: &str) -> Result<Core> {
    let config = Config {
        providers: vec![crate::provider::Provider::new(
            "test",
            crate::provider::Api::Responses,
            base_url,
            river_pilot_harness::Credential::Token("test-key".into()),
        )],
        ..Config::default()
    };
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        locked_store(root)?,
        config,
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

async fn until(what: &str, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if done()? {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .with_context(|| format!("Waiting for {what}"))?
}

fn decision(owner: &str, question: &str) -> Result<DeclaredNeed> {
    Ok(serde_json::from_value(json!({
        "kind":"decision",
        "url":format!("thread:{owner}"),
        "title":question,
        "question":question,
        "options":["Yes","No"],
        "blocked_on":"Choose an option",
    }))?)
}

/// The three decisions two `notify_user` calls posted, in declaration order.
fn declare_three(core: &Core, owner: &str) -> Result<Vec<String>> {
    let mut store = core.state.store.lock();
    store.declare_needs(owner, Some("notify-1"), &[decision(owner, "First?")?])?;
    store.declare_needs(
        owner,
        Some("notify-2"),
        &[decision(owner, "Second?")?, decision(owner, "Third?")?],
    )?;
    let questions: Vec<Item> = crate::store::rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='question' ORDER BY seq",
        [owner],
    )?
    .into_iter()
    .map(serde_json::from_value)
    .collect::<Result<_, _>>()?;
    assert_eq!(
        questions
            .iter()
            .map(|q| q.text.as_str())
            .collect::<Vec<_>>(),
        ["First?", "Second?", "Third?"],
        "cards keep declaration order across notify_user calls"
    );
    Ok(questions.into_iter().map(|question| question.id).collect())
}

fn answer(core: &Core, owner: &str, question: &str, choice: &str) -> Result<()> {
    crate::queue::answer_question(
        core,
        owner,
        question,
        serde_json::from_value(
            json!({(question): {"selected": [choice], "text": format!("because {question}")}}),
        )?,
        None,
        core.state.agent.epochs(owner),
    )?;
    assert_eq!(
        stored(core, owner, question)?.state,
        ItemState::Resolved,
        "the card flips on Submit"
    );
    assert!(
        core.state
            .store
            .lock()
            .queued(Some(owner))?
            .iter()
            .all(|message| message.answer_to.is_none()),
        "an answer never enters the queue"
    );
    Ok(())
}

fn stored(core: &Core, owner: &str, question: &str) -> Result<Item> {
    let store = core.state.store.lock();
    Ok(serde_json::from_value(
        crate::store::rows(
            &store.conn,
            "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
            [owner, question],
        )?
        .pop()
        .context("question item")?,
    )?)
}

/// How many model requests carried the answer to `question`, as a user message.
fn deliveries(requests: &Mutex<Vec<Value>>, question: &str) -> usize {
    let marker = format!("(ID {question})");
    let requests = requests.lock();
    let Some(last) = requests.last() else {
        return 0;
    };
    last["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item["role"] == "user"
                && item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|part| {
                        part["text"]
                            .as_str()
                            .is_some_and(|text| text.contains(&marker))
                    })
        })
        .count()
}

async fn start_waiting_turn(core: &Core, owner: &str, requests: &Mutex<Vec<Value>>) -> Result<()> {
    let (_, delivered) = crate::queue::submit(
        core,
        owner,
        "Run the long check".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(owner),
    )?;
    delivered.await??;
    until("the turn to wait on its command", || {
        Ok(!requests.lock().is_empty() && core.state.store.lock().thread(owner)?.waiting_on_tools)
    })
    .await
}

fn create(store: &mut Store) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        "Busy coordinator",
        Workspace {
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    store.set_delegate(&id, true)?;
    Ok(id)
}

/// A busy thread posts three decisions in two `notify_user` calls; the user
/// answers the third, then the first, then the second while the turn waits
/// on a command. Each card resolves on Submit, nothing is queued, and every
/// answer reaches the model once, before the turn ends.
#[tokio::test]
async fn answers_in_any_order_reach_a_busy_thread_before_its_turn_ends() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = tool_model("sleep 60")?;
    let owner = create(&mut Store::open(root.path())?)?;
    let core = core_with_model(root.path(), &model.url)?;
    start_waiting_turn(&core, &owner, &requests).await?;
    let questions = declare_three(&core, &owner)?;
    let mut answered = Vec::new();
    for (index, choice) in [(2, "Yes"), (0, "No"), (1, "Yes")] {
        answer(&core, &owner, &questions[index], choice)?;
        answered.push(index);
        until("the answer to reach the next model call", || {
            Ok(deliveries(&requests, &questions[index]) == 1)
        })
        .await?;
        for (other, question) in questions.iter().enumerate() {
            if !answered.contains(&other) {
                let item = stored(&core, &owner, question)?;
                assert_eq!(
                    item.state,
                    ItemState::Pending,
                    "an unanswered card stays open"
                );
                assert_eq!(
                    deliveries(&requests, question),
                    0,
                    "an unanswered card sends nothing"
                );
            }
        }
    }
    for question in &questions {
        assert_eq!(
            deliveries(&requests, question),
            1,
            "each answer arrives once"
        );
    }
    until("the turn to wait on its command again", || {
        Ok(core.state.store.lock().thread(&owner)?.waiting_on_tools)
    })
    .await?;
    let store = core.state.store.lock();
    assert_eq!(
        store.thread(&owner)?.status,
        Status::Running,
        "the turn is still open"
    );
    assert!(!store.has_pending_answers(&owner)?);
    let request = store.thread(&owner)?.request_id.context("active request")?;
    let input = crate::store::rows(
        &store.conn,
        "SELECT json_quote(json_extract(body,'$.inputId')) FROM requests WHERE id=?1",
        [request],
    )?
    .pop()
    .context("request")?;
    assert_eq!(
        input,
        json!(format!("answer-{}", questions[1])),
        "the latest answer is the request's input, as in the live session"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// The same scenario with a daemon restart in the middle: an answer
/// recorded while River Pilot shuts down is kept and delivered once after the
/// restart, together with the answers on either side of it.
#[tokio::test]
async fn an_answer_recorded_across_a_restart_is_delivered_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = tool_model("sleep 60")?;
    let owner = create(&mut Store::open(root.path())?)?;
    let core = core_with_model(root.path(), &model.url)?;
    start_waiting_turn(&core, &owner, &requests).await?;
    let questions = declare_three(&core, &owner)?;
    answer(&core, &owner, &questions[2], "Yes")?;
    until("the third answer to arrive", || {
        Ok(deliveries(&requests, &questions[2]) == 1)
    })
    .await?;

    core.state.agent.shutdown();
    answer(&core, &owner, &questions[0], "No")?;
    assert!(
        core.state.store.lock().has_pending_answers(&owner)?,
        "the answer is kept while River Pilot shuts down"
    );

    let core = reopen_with(core, || core_with_model(root.path(), &model.url)).await?;
    crate::sleep::resume_interrupted(&core)?;
    crate::sleep::deliver_pending_answers(&core)?;
    until("the answer recorded during shutdown to arrive", || {
        Ok(deliveries(&requests, &questions[0]) == 1)
    })
    .await?;
    answer(&core, &owner, &questions[1], "Yes")?;
    until("the second answer to arrive", || {
        Ok(deliveries(&requests, &questions[1]) == 1)
    })
    .await?;
    for question in &questions {
        assert_eq!(
            deliveries(&requests, question),
            1,
            "each answer arrives once"
        );
    }
    assert!(!core.state.store.lock().has_pending_answers(&owner)?);
    core.state.agent.shutdown();
    Ok(())
}

/// An answer starts a turn the way the user's message would, on a thread
/// that failed after it asked; a peer event alone does not, and a Stop
/// after the answer holds.
#[test]
fn an_answer_wakes_a_failed_or_stopped_thread() -> Result<()> {
    for status in ["failed", "disconnected", "killed"] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let owner = create(&mut store)?;
        store.declare_needs(&owner, Some("notify"), &[decision(&owner, "Ship it?")?])?;
        store.event(&json!({"kind":"status","threadId":owner,"status":status}))?;
        assert!(crate::agent::prepare_peer_wake(&store, &owner)?.is_none());
        let question = crate::store::rows(
            &store.conn,
            "SELECT json_quote(id) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='question'",
            [&owner],
        )?
        .pop()
        .context("question")?;
        let question = question.as_str().context("question id")?;
        store.answer_question(
            &owner,
            question,
            serde_json::from_value(json!({(question): {"selected": ["Yes"]}}))?,
        )?;
        store.pause_queue(&owner)?;
        assert!(
            crate::agent::prepare_peer_wake(&store, &owner)?.is_none(),
            "a Stop after the answer holds"
        );
        store.unpause_queue(&owner)?;
        let woken = crate::agent::prepare_peer_wake(&store, &owner)?
            .with_context(|| format!("an answer wakes a {status} thread"))?;
        assert_eq!(woken.status, Status::Running);
        assert!(store.queued(Some(&owner))?.is_empty());
        assert_eq!(store.pending_answers(&owner)?.len(), 1);
    }
    Ok(())
}

/// An answer handed over again after it was read, as the outbox does when
/// its acknowledgment was lost, changes nothing: it does not reopen a thread
/// retired since.
#[tokio::test]
async fn a_repeated_answer_does_not_reopen_a_retired_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let owner = create(&mut Store::open(root.path())?)?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let question = declare_three(&core, &owner)?.remove(0);
    let answers = || -> Result<_> {
        Ok(serde_json::from_value(
            json!({(question.clone()): {"selected": ["Yes"]}}),
        )?)
    };
    core.state
        .store
        .lock()
        .answer_question(&owner, &question, answers()?)?;
    core.state
        .store
        .lock()
        .take_answers(&owner, &Default::default())?;
    core.state.store.lock().set_delegate(&owner, false)?;
    core.state
        .store
        .lock()
        .patch(json!({"id": owner, "placement": "retired"}))?;
    crate::queue::answer_question(
        &core,
        &owner,
        &question,
        answers()?,
        None,
        core.state.agent.epochs(&owner),
    )?;
    let store = core.state.store.lock();
    assert_eq!(
        store.thread(&owner)?.placement,
        crate::model::Placement::Retired
    );
    assert!(!store.has_pending_answers(&owner)?);
    Ok(())
}

/// A picture saved in `root`'s attachments, as `SaveAttachment` leaves one,
/// and how an answer names it.
fn saved_picture(root: &Path, name: &str, bytes: &[u8]) -> Result<Value> {
    let directory = root.join("attachments");
    fs_err::create_dir_all(&directory)?;
    let path = directory.join(name);
    fs_err::write(&path, bytes)?;
    Ok(json!({"path": path, "name": name, "mediaType": "image/png"}))
}

/// The pictures the user adds to an answer reach the agent with it: each
/// after the path it is saved at, in the model item the answer becomes, and
/// as the attachments of the reply the transcript shows. One that can no
/// longer be read still names its path.
#[tokio::test]
async fn an_answers_pictures_reach_the_agent_and_the_transcript() -> Result<()> {
    let root = tempfile::tempdir()?;
    let owner = create(&mut Store::open(root.path())?)?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let question = declare_three(&core, &owner)?.remove(0);
    let shown = saved_picture(root.path(), "shown.png", b"\x89PNG shown")?;
    let lost = saved_picture(root.path(), "lost.png", b"\x89PNG lost")?;
    let epoch = core.state.agent.kill_epoch(&owner);
    core.state.store.lock().answer_question(
        &owner,
        &question,
        serde_json::from_value(json!({(question.clone()): {
            "text": "As pictured",
            "attachments": [shown, lost],
        }}))?,
    )?;
    fs_err::remove_file(lost["path"].as_str().context("path")?)?;

    let pending = core.state.store.lock().pending_answers(&owner)?;
    assert_eq!(json!(pending[0].attachments), json!([shown, lost]));
    // A daemon rolled back before the thread reads the answer knows no
    // pictures in an answer: it is handed the answer as text, which names
    // each one's path, and no typed answer to rebuild without them.
    assert_eq!(pending[0].message, None);
    let as_text = crate::message::queued_prompt(&core.state.store.lock(), &pending[0])?;
    assert_eq!(as_text, pending[0].prompt);
    for picture in [&shown, &lost] {
        // `as_text` embeds `serde_json::to_string_pretty(questions)`, which
        // JSON-escapes Windows backslashes in `path`.
        let encoded_path = serde_json::to_string(picture["path"].as_str().context("path")?)?;
        assert!(as_text.contains(&encoded_path), "{as_text}");
    }

    let items = crate::agent::session_updates(&core, &owner, epoch)?;
    let content = json!(items)[0]["content"].clone();
    let texts: Vec<&str> = content
        .as_array()
        .context("content")?
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect();
    assert!(texts[0].contains("As pictured"), "{texts:?}");
    assert_eq!(
        texts[1..],
        [
            format!("Attached image: {}", shown["path"].as_str().unwrap()),
            format!("Attached image: {}", lost["path"].as_str().unwrap()),
        ]
    );
    let images: Vec<&str> = content
        .as_array()
        .context("content")?
        .iter()
        .filter_map(|part| part["image_url"].as_str())
        .collect();
    assert_eq!(
        images,
        [river_pilot_harness::item::data_url(
            "image/png",
            b"\x89PNG shown"
        )],
        "the picture that can be read follows its path; the lost one has none"
    );
    // The picture comes straight after the path that names it.
    assert_eq!(content[2]["image_url"], json!(images[0]));

    let store = core.state.store.lock();
    let reply = store
        .item(&owner, &format!("answer-{question}"))?
        .context("the answer's transcript row")?;
    assert_eq!(reply["attachments"], json!([shown, lost]));
    assert_eq!(
        reply["message"]["questions"][0]["answer"]["attachments"],
        json!([shown, lost])
    );
    assert!(!store.has_pending_answers(&owner)?);
    core.state.agent.shutdown();
    Ok(())
}

/// A picture alone answers a question; a skipped question takes none.
#[tokio::test]
async fn a_picture_alone_is_an_answer_and_a_skip_takes_none() -> Result<()> {
    let root = tempfile::tempdir()?;
    let owner = create(&mut Store::open(root.path())?)?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let questions = declare_three(&core, &owner)?;
    let picture = saved_picture(root.path(), "only.png", b"\x89PNG only")?;
    let mut store = core.state.store.lock();

    let error = store
        .answer_question(
            &owner,
            &questions[0],
            serde_json::from_value(json!({(questions[0].clone()): {
                "skipped": true,
                "attachments": [picture],
            }}))?,
        )
        .expect_err("a skip with a picture is refused");
    assert!(format!("{error:#}").contains("skipped"), "{error:#}");
    assert!(!store.has_pending_answers(&owner)?);

    let (_, recorded) = store.answer_question(
        &owner,
        &questions[0],
        serde_json::from_value(json!({(questions[0].clone()): {"attachments": [picture]}}))?,
    )?;
    assert_eq!(
        json!(recorded.context("recorded")?.attachments),
        json!([picture])
    );
    // An answer without pictures is typed, as before.
    let (_, plain) = store.answer_question(
        &owner,
        &questions[1],
        serde_json::from_value(json!({(questions[1].clone()): {"selected": ["Yes"]}}))?,
    )?;
    assert!(plain.context("recorded")?.message.is_some());
    Ok(())
}

/// Only the user's own answer carries pictures, and only pictures this
/// daemon saved: a thread answering for the user, a file elsewhere on the
/// machine, and a file that is no image are refused, and the question stays
/// open. A saved picture is recorded at the path the daemon keeps it at.
#[tokio::test]
async fn an_answer_takes_only_saved_pictures_from_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let owner = create(&mut Store::open(root.path())?)?;
    let other = create(&mut Store::open(root.path())?)?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let question = declare_three(&core, &owner)?.remove(0);
    let picture = saved_picture(root.path(), "saved.png", b"\x89PNG saved")?;
    let elsewhere = root.path().join("secret.png");
    fs_err::write(&elsewhere, b"not an attachment")?;
    let answer = |attachment: Value, from: Option<&str>| {
        crate::queue::answer_question(
            &core,
            &owner,
            &question,
            serde_json::from_value(json!({(question.clone()): {
                "selected": ["Yes"],
                "attachments": [attachment],
            }}))?,
            from,
            core.state.agent.epochs(&owner),
        )
    };

    for (attachment, from, why) in [
        (
            json!({"path": elsewhere, "name": "secret.png", "mediaType": "image/png"}),
            None,
            "Only saved attachments",
        ),
        (
            json!({"path": picture["path"], "name": "saved.png", "mediaType": "text/plain"}),
            None,
            "must be images",
        ),
        (picture.clone(), Some(other.as_str()), "user's own answer"),
    ] {
        let error = answer(attachment, from).expect_err(why);
        assert!(format!("{error:#}").contains(why), "{error:#}");
        let store = core.state.store.lock();
        assert_eq!(
            store.question(&owner, &question)?.state,
            ItemState::Pending,
            "{why}: the question stays open"
        );
    }

    // Named through another spelling of its path.
    let dotted = root.path().join("attachments/../attachments/saved.png");
    answer(
        json!({"path": dotted, "name": "saved.png", "mediaType": "image/png"}),
        None,
    )?;
    let store = core.state.store.lock();
    let recorded = store.question(&owner, &question)?;
    assert_eq!(recorded.state, ItemState::Resolved);
    assert_eq!(
        json!(recorded.request.context("request")?.questions[0].answer),
        json!({
            "selected": ["Yes"],
            "text": "",
            "attachments": [{
                "path": root.path().join("attachments").join("saved.png"),
                "name": "saved.png",
                "mediaType": "image/png",
            }],
        })
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// An answer with pictures is handed only to a daemon that takes them: one
/// from before would record the answer without them and say it was
/// answered, so the link refuses the call and the answer stays in the
/// outbox. An answer without pictures goes to any daemon.
#[test]
fn an_answer_with_pictures_needs_a_daemon_that_takes_them() -> Result<()> {
    let answer = |answers: Value| -> Result<crate::session::Request> {
        Ok(serde_json::from_value(json!({
            "request": "workflow",
            "threadId": "asker",
            "operation": "answer_question",
            "input": {"id": "q", "answers": answers},
        }))?)
    };
    let picture =
        json!({"path": "/data/attachments/a.png", "name": "a.png", "mediaType": "image/png"});
    assert_eq!(
        answer(json!({
            "first": {"selected": ["Yes"], "text": ""},
            "second": {"selected": [], "text": "", "attachments": [picture]},
        }))?
        .requires(),
        Some(crate::link::ANSWER_ATTACHMENTS)
    );
    for plain in [
        json!({"first": {"selected": ["Yes"], "text": ""}}),
        json!({"first": {"selected": [], "text": "typed", "attachments": []}}),
        json!({"first": {"selected": [], "text": "", "skipped": true}}),
    ] {
        assert_eq!(answer(plain.clone())?.requires(), None, "{plain}");
    }
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::ANSWER_ATTACHMENTS));
    Ok(())
}

/// A daemon whose data directory is reached through a link records an
/// answer's picture under the directory as it spells it, as `SaveAttachment`
/// does, whichever spelling named the picture: a thread moved to another
/// host looks for its files under that one.
#[cfg(unix)]
#[tokio::test]
async fn an_answers_picture_is_recorded_under_the_data_directory_as_the_daemon_spells_it()
-> Result<()> {
    let home = tempfile::tempdir()?;
    let real = fs_err::canonicalize(home.path())?.join("real");
    fs_err::create_dir_all(&real)?;
    let root = home.path().join("link");
    std::os::unix::fs::symlink(&real, &root)?;
    let owner = create(&mut Store::open(&root)?)?;
    let core = core_with_model(&root, "http://127.0.0.1:1/v1")?;
    let question = declare_three(&core, &owner)?.remove(0);
    saved_picture(&root, "saved.png", b"\x89PNG saved")?;
    crate::queue::answer_question(
        &core,
        &owner,
        &question,
        serde_json::from_value(json!({(question.clone()): {"attachments": [{
            "path": real.join("attachments/saved.png"),
            "name": "saved.png",
            "mediaType": "image/png",
        }]}}))?,
        None,
        core.state.agent.epochs(&owner),
    )?;
    let pending = core.state.store.lock().pending_answers(&owner)?;
    assert_eq!(
        pending[0].attachments[0].path,
        root.join("attachments/saved.png").to_string_lossy()
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Existing Android and iOS clients decode `Answer` without `attachments` and
/// render only `selected` and `text`. A picture-only answer sent from desktop
/// stays readable across every mobile read path (`for_phone`, `transcript_page`,
/// `items`, `turns`, and `sync`), while desktop and SQLite keep `text` empty
/// and answers with their own text stay untouched.
#[tokio::test]
async fn a_picture_only_answer_stays_readable_on_existing_mobile_clients() -> Result<()> {
    let root = tempfile::tempdir()?;
    let owner = create(&mut Store::open(root.path())?)?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let sketch = saved_picture(root.path(), "sketch.png", b"\x89PNG sketch")?;
    let diagram = saved_picture(root.path(), "diagram.png", b"\x89PNG diagram")?;
    let unnamed = json!({
        "path": sketch["path"],
        "name": "",
        "mediaType": "image/png",
    });
    let batch = core.state.store.lock().ask_question(
        &owner,
        json!({"questions": [
            {"question": "Show the layout"},
            {"question": "Show one"},
            {"question": "No name"},
            {"question": "Explain too"},
        ]}),
    )?;
    let ids: Vec<String> = batch
        .request
        .as_ref()
        .context("request")?
        .questions
        .iter()
        .map(|question| question.id.clone())
        .collect();
    let epoch = core.state.agent.kill_epoch(&owner);
    core.state.store.lock().answer_question(
        &owner,
        &batch.id,
        serde_json::from_value(json!({
            (ids[0].clone()): {"attachments": [sketch, diagram]},
            (ids[1].clone()): {"attachments": [sketch]},
            (ids[2].clone()): {"attachments": [unnamed]},
            (ids[3].clone()): {"text": "With note", "attachments": [sketch]},
        }))?,
    )?;
    crate::agent::session_updates(&core, &owner, epoch)?;
    crate::projector::backfill(&core)?;
    core.state.directory_compared.send_replace(true);
    crate::turn_rows::catch_up(&core, &owner)?;

    // Desktop / Store keeps picture-only answers with empty text (thumbnails show instead).
    let desktop_page = core.state.store.lock().transcript_page(&owner, None)?;
    let desktop_items = desktop_page["items"].as_array().context("desktop items")?;
    let desktop_question = desktop_items
        .iter()
        .find(|item| item["id"] == batch.id)
        .context("desktop question")?;
    assert_eq!(
        desktop_question["request"]["questions"][0]["answer"]["text"],
        ""
    );
    assert_eq!(
        desktop_question["request"]["questions"][3]["answer"]["text"],
        "With note"
    );

    let assert_mobile_questions = |questions: &Value, where_from: &str| {
        assert_eq!(
            questions[0]["answer"]["text"], "Attached images: sketch.png, diagram.png",
            "{where_from}: multi-image fallback"
        );
        assert_eq!(
            questions[1]["answer"]["text"], "Attached image: sketch.png",
            "{where_from}: single-image fallback"
        );
        assert_eq!(
            questions[2]["answer"]["text"], "Attached image",
            "{where_from}: unnamed-image fallback"
        );
        assert_eq!(
            questions[3]["answer"]["text"], "With note",
            "{where_from}: existing text preserved"
        );
    };

    // 1. Live phone event (`for_phone`).
    let reply_id = format!("answer-{}", batch.id);
    let desktop_reply = desktop_items
        .iter()
        .find(|item| item["id"] == reply_id)
        .context("desktop reply")?;
    let live_question = crate::remote_control::for_phone(
        "river-pilot-event",
        &json!({"kind": "item", "threadId": owner, "item": desktop_question}),
    );
    assert_mobile_questions(
        &live_question["item"]["request"]["questions"],
        "for_phone question",
    );
    let live_reply = crate::remote_control::for_phone(
        "river-pilot-event",
        &json!({"kind": "item", "threadId": owner, "item": desktop_reply}),
    );
    assert_mobile_questions(
        &live_reply["item"]["message"]["questions"],
        "for_phone reply message",
    );
    assert_mobile_questions(
        &live_reply["item"]["request"]["questions"],
        "for_phone reply request",
    );

    // 2. Mobile `transcript_page`.
    let phone_page =
        crate::remote_control::answer(&core, "transcript_page", json!({"threadId": owner})).await?;
    let phone_items = phone_page["items"].as_array().context("phone items")?;
    let phone_question = phone_items
        .iter()
        .find(|item| item["id"] == batch.id)
        .context("phone question")?;
    let phone_reply = phone_items
        .iter()
        .find(|item| item["id"] == reply_id)
        .context("phone reply")?;
    assert_mobile_questions(
        &phone_question["request"]["questions"],
        "transcript_page question",
    );
    assert_mobile_questions(
        &phone_reply["message"]["questions"],
        "transcript_page reply",
    );

    // 3. Mobile `items` headers.
    let through = phone_reply["seq"].as_i64().context("reply seq")?;
    let headers = crate::remote_control::answer(
        &core,
        "items",
        json!({"threadId": owner, "from": 1, "through": through}),
    )
    .await?;
    let header_reply = headers["items"]
        .as_array()
        .context("header items")?
        .iter()
        .find(|item| item["id"] == reply_id)
        .context("header reply")?;
    assert_mobile_questions(&header_reply["message"]["questions"], "items headers reply");

    // 4. Mobile `turns` page.
    let turns = crate::remote_control::answer(&core, "turns", json!({"threadId": owner})).await?;
    let turn_reply = turns["entries"]
        .as_array()
        .context("turn entries")?
        .iter()
        .filter_map(|entry| entry["row"]["body"]["entries"].as_array())
        .flatten()
        .find(|item| item["id"] == reply_id)
        .context("turn reply")?;
    assert_mobile_questions(&turn_reply["message"]["questions"], "turns reply");

    // 5. Mobile `sync` tail.
    let generation = turns["generation"]
        .as_str()
        .context("generation")?
        .to_owned();
    let synced = crate::remote_control::answer(
        &core,
        "sync",
        json!({"generation": generation, "after": 0, "want": [owner]}),
    )
    .await?;
    let sync_reply = synced["entries"]
        .as_array()
        .context("sync entries")?
        .iter()
        .filter(|entry| entry["tbl"] == "turns")
        .filter_map(|entry| entry["row"]["body"]["entries"].as_array())
        .flatten()
        .find(|item| item["id"] == reply_id)
        .context("sync reply")?;
    assert_mobile_questions(&sync_reply["message"]["questions"], "sync reply");

    core.state.agent.shutdown();
    Ok(())
}
