use std::sync::Arc;

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    delegation::RequestState,
    model::{ItemState, Status},
    questions::Answer,
    store::{Store, rows},
    store_tests::create,
};

const BATCH: &str = r#"{"questions":[
    {"question":"Choose one","options":["One","Two"]},
    {"question":"Explain"}
]}"#;

fn user_items(store: &Store, id: &str) -> Result<Vec<Value>> {
    rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='user' ORDER BY seq",
        [id],
    )
}

fn model_text(store: &Store, id: &str) -> Result<String> {
    Ok(serde_json::to_string(&store.history(id)?.active)?)
}

#[test]
fn an_open_question_holds_neither_the_queue_nor_a_peer_wake_of_an_ordinary_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let peer = create(&mut store, root.path())?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    let posted = store.ask(&id, serde_json::from_str(BATCH)?)?;
    assert_eq!(posted.len(), 2);
    store.event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(!thread.queue_paused);
    // The thread waits on its question, and takes everything else meanwhile.
    assert!(store.pending_question(&id)?.is_some());

    store.post_peer(
        &id,
        &peer,
        None,
        crate::delegation::PeerKind::Message,
        "The port is free",
    )?;
    assert!(crate::agent::decide_peer_wake(&store, &id)?.is_some());
    let queued = store.enqueue(&id, "Next task".into(), Vec::new(), Vec::new())?;
    let claimed = store.claim_queued(&id, None)?;
    assert_eq!(claimed.map(|message| message.id), Some(queued.id));
    assert!(store.pending_question(&id)?.is_some());
    Ok(())
}

#[test]
fn a_dismissed_batch_resolves_without_an_answer_and_survives_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let item = store.ask_question(&id, serde_json::from_str(BATCH)?)?;
    store.enqueue(&id, "Later request".into(), Vec::new(), Vec::new())?;
    store.unpause_queue(&id)?;
    let history = model_text(&store, &id)?;

    let dismissed = store.dismiss_question(&id, &item.id)?;
    assert_eq!(dismissed.state, ItemState::Resolved);
    let request = dismissed.request.as_ref().context("question request")?;
    assert!(request.dismissed);
    assert!(request.skip_reason.is_none());
    assert!(request.questions.iter().all(|q| q.answer.is_none()));
    assert!(store.pending_question(&id)?.is_none());
    // No answer message joins the queue, and no user item is recorded.
    let queued = store.queued(Some(&id))?;
    assert_eq!(queued.len(), 1);
    assert!(queued[0].answer_to.is_none());
    assert!(user_items(&store, &id)?.is_empty());
    assert_eq!(model_text(&store, &id)?, history);

    drop(store);
    let mut store = Store::open(root.path())?;
    let restored = rows(
        &store.conn,
        "SELECT body FROM items WHERE thread_id=?1 AND id=?2",
        [&id, &item.id],
    )?
    .pop()
    .context("stored question")?;
    assert_eq!(restored["state"], "resolved");
    assert_eq!(restored["request"]["dismissed"], true);
    assert!(
        restored["request"]["questions"]
            .as_array()
            .context("questions")?
            .iter()
            .all(|q| q.get("answer").is_none())
    );
    let details = store.details(&id)?;
    assert_eq!(details["questions"][0]["request"]["dismissed"], true);
    // Repeating the dismissal is a no-op; answering it afterwards is refused.
    assert!(
        store
            .dismiss_question(&id, &item.id)?
            .request
            .unwrap()
            .dismissed
    );
    let answers = request
        .questions
        .iter()
        .map(|q| {
            (
                q.id.clone(),
                Answer {
                    selected: Vec::new(),
                    text: "Late".into(),
                    skipped: false,
                    attachments: Vec::new(),
                },
            )
        })
        .collect();
    let error = store
        .answer_question(&id, &item.id, answers)
        .expect_err("a dismissed batch takes no answer");
    assert!(format!("{error:#}").contains("dismissed"), "{error:#}");
    assert_eq!(store.queued(Some(&id))?.len(), 1);

    // The next turn starts from the later message alone.
    let next = store.claim_queued(&id, None)?.context("queue resumes")?;
    assert_eq!(next.prompt, "Later request");
    assert!(next.answer_to.is_none());
    Ok(())
}

#[test]
fn the_latest_page_carries_the_question_of_an_answer_the_thread_has_not_read() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let item = store.ask_question(&id, serde_json::from_str(BATCH)?)?;
    for index in 0..150 {
        store.event(&json!({"kind":"item","threadId":id,"item":{
            "id":format!("message-{index}"),"threadId":id,"kind":"assistant","text":"reply","state":"complete"
        }}))?;
    }
    let related = |store: &Store, before: Option<i64>| -> Result<Vec<Value>> {
        Ok(store.transcript_page(&id, before)?["related"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    };
    assert!(related(&store, None)?.is_empty());

    let answers = item
        .request
        .as_ref()
        .context("question data")?
        .questions
        .iter()
        .map(|question| {
            (
                question.id.clone(),
                Answer {
                    selected: Vec::new(),
                    text: "Yes".into(),
                    skipped: false,
                    attachments: Vec::new(),
                },
            )
        })
        .collect();
    store.answer_question(&id, &item.id, answers)?;

    let page = store.transcript_page(&id, None)?;
    assert!(
        page["items"]
            .as_array()
            .context("items")?
            .iter()
            .all(|listed| listed["id"] != item.id.as_str()),
        "the question is older than the page"
    );
    let unread = related(&store, None)?;
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0]["id"], item.id.as_str());
    assert_eq!(unread[0]["state"], "resolved");
    assert_eq!(
        unread[0]["request"]["questions"][0]["answer"]["text"],
        "Yes"
    );
    assert!(related(&store, page["before"].as_i64())?.is_empty());
    Ok(())
}

#[test]
fn answered_or_skipped_batches_cannot_be_dismissed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let item = store.ask_question(&id, json!({"questions":[{"question":"Ship?"}]}))?;
    store.answer_question(
        &id,
        &item.id,
        [(
            item.id.clone(),
            Answer {
                selected: Vec::new(),
                text: "Yes".into(),
                skipped: false,
                attachments: Vec::new(),
            },
        )]
        .into(),
    )?;
    assert!(store.dismiss_question(&id, &item.id).is_err());

    let other = create(&mut store, root.path())?;
    store.ask_question(&other, json!({"questions":[{"question":"Ship?"}]}))?;
    let skipped = store
        .skip_pending_question(&other, None, "Interrupted".into())?
        .context("skipped question")?;
    let error = store
        .dismiss_question(&other, &skipped.id)
        .expect_err("a skipped batch is no longer pending");
    assert!(format!("{error:#}").contains("Interrupted"), "{error:#}");
    Ok(())
}

#[derive(Default)]
struct Recorded(Mutex<Vec<(String, Value)>>);

impl Events for Recorded {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.0.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

#[tokio::test]
async fn dismissing_a_decision_an_idle_worker_waits_on_delivers_its_callers_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = create(&mut store, root.path())?;
    let caller = create(&mut store, root.path())?;
    let (request, _) = store.enqueue_request(
        &worker,
        "Do the task".into(),
        Vec::new(),
        Vec::new(),
        crate::delegation::Caller::Thread {
            thread: caller.clone(),
        },
        None,
    )?;
    store.claim_queued(&worker, Some(&request.id))?;
    store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
    let posted = store.ask(&worker, json!({"questions":[{"question":"Ship it?"}]}))?;
    let question = posted[0]["questionId"]
        .as_str()
        .context("question ID")?
        .to_owned();
    store.event(&json!({"kind":"item","threadId":worker,"item":{"id":"asked","threadId":worker,"kind":"assistant","state":"complete","text":"Asked."}}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert_eq!(store.requests(&worker, RequestState::Active)?.len(), 1);
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let core = Core::new(
        Arc::new(state),
        Arc::new(Recorded::default()),
        Arc::new(NoopPlatform),
    );

    crate::workflow::execute(
        &core,
        &worker,
        "dismiss_question",
        json!({"id": question}),
        false,
    )
    .await?;

    let store = core.state.store.lock();
    assert!(store.requests(&worker, RequestState::Active)?.is_empty());
    assert!(store.has_pending_peers(&caller)?);
    Ok(())
}

#[tokio::test]
async fn dismissing_a_waiting_question_settles_the_thread_without_a_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, root.path())?;
    let request = store
        .enqueue(&id, "Do the task".into(), Vec::new(), Vec::new())?
        .id;
    store.unpause_queue(&id)?;
    store.claim_queued(&id, None)?.context("first request")?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":request,"role":"user","content":[]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    let state = State::new(
        Install {
            root: root.path().into(),
            resource_dir: root.path().into(),
            system_config_dir: root.path().into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    let events = Arc::new(Recorded::default());
    let core = Core::new(Arc::new(state), events.clone(), Arc::new(NoopPlatform));
    let question = core
        .state
        .store
        .lock()
        .ask_question(&id, serde_json::from_str(BATCH)?)?
        .id;
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"idle"}))?;
    let (users, history) = {
        let store = core.state.store.lock();
        assert_eq!(store.thread(&id)?.status, Status::Idle);
        assert_eq!(store.requests(&id, RequestState::Active)?.len(), 1);
        (user_items(&store, &id)?, model_text(&store, &id)?)
    };
    events.0.lock().clear();

    crate::workflow::execute(
        &core,
        &id,
        "dismiss_question",
        json!({"id": question}),
        false,
    )
    .await?;

    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(!thread.queue_paused);
    assert!(!thread.active_turn);
    assert!(store.pending_question(&id)?.is_none());
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    assert!(store.queued(Some(&id))?.is_empty());
    assert_eq!(user_items(&store, &id)?, users);
    assert_eq!(model_text(&store, &id)?, history);
    let recorded = events.0.lock();
    assert!(
        recorded
            .iter()
            .any(|(name, payload)| name == "river-pilot-event"
                && payload["item"]["id"] == question.as_str()
                && payload["item"]["request"]["dismissed"] == true)
    );
    assert!(
        !recorded
            .iter()
            .any(|(_, payload)| payload["status"] == "running"),
        "{recorded:?}"
    );
    Ok(())
}
