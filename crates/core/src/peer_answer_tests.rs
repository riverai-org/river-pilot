//! A thread on one host answering a question of a thread another linked
//! host runs (`session::Request::PeerAnswer`), between two daemons in this
//! process: the Chief of Staff on `hub`, the asking thread on `mac`.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, atomic::Ordering},
};

use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, WeakCore},
    model::{ItemState, Thread, Workspace},
    session::{Request, handle_in},
    stop_all_tests::{core_with_model, hanging_model, until},
};

/// `from`'s link to `to`. Each call travels as JSON and `to` answers it as
/// it answers a linked daemon. Like both ends of a real link, it refuses a
/// call whose capability `to` did not name, without sending it.
struct Wire {
    to: WeakCore,
    from: String,
    capabilities: Vec<&'static str>,
    sent: Mutex<Vec<String>>,
}

impl crate::peers::Session for Wire {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            if let Some(needed) = request.requires()
                && !self.capabilities.contains(&needed)
            {
                anyhow::bail!("The daemon on mac cannot run {needed}; update it");
            }
            self.sent.lock().push(request.name().to_owned());
            let request: Request = serde_json::from_value(serde_json::to_value(&request)?)?;
            let to = self.to.upgrade().context("the linked daemon is gone")?;
            handle_in(&to, Actor::Peer(self.from.clone()), request, None).await
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected", "daemon": {"capabilities": self.capabilities}})
    }
}

struct Hosts {
    hub: Core,
    mac: Core,
    /// The Chief of Staff, on `hub`, acting for the user.
    chief: String,
    /// The thread on `mac` that asks.
    asker: String,
    /// `hub`'s link to `mac`.
    wire: Arc<Wire>,
    _model: crate::stop_all_tests::ModelServer,
    requests: Arc<std::sync::atomic::AtomicUsize>,
    _roots: (tempfile::TempDir, tempfile::TempDir),
}

fn workspace() -> Workspace {
    Workspace {
        cwd: "/tmp".into(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    }
}

fn host(core: &Core) -> String {
    core.state.store.lock().host.clone()
}

/// Two linked hosts, each holding a replica of the other's thread, as a
/// synced link leaves them; `mac` runs a model that takes every turn and
/// never finishes it, and lists `capabilities` to `hub`.
fn hosts(capabilities: Vec<&'static str>) -> Result<Hosts> {
    let (hub_root, mac_root) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let (model, requests) = hanging_model()?;
    let hub = core_with_model(hub_root.path(), "http://127.0.0.1:9/v1")?;
    let mac = core_with_model(mac_root.path(), &model.url)?;
    let (chief, asker) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let chief_row: Thread = {
        let mut store = hub.state.store.lock();
        store.create(&chief, "Chief of Staff", workspace())?;
        store.set_delegate(&chief, true)?;
        let mut thread = store.thread(&chief)?;
        // Its tool calls run in its own turn.
        thread.active_turn = true;
        store.save_thread(&thread)?;
        thread
    };
    let asker_row = mac
        .state
        .store
        .lock()
        .create(&asker, "Mixpanel", workspace())?;
    mac.state.store.lock().replica_put_thread(&chief_row)?;
    hub.state.store.lock().replica_put_thread(&asker_row)?;
    let wire = Arc::new(Wire {
        to: mac.downgrade(),
        from: host(&hub),
        capabilities,
        sent: Mutex::new(Vec::new()),
    });
    hub.state.peers.register(Arc::new(crate::peers::Peer::new(
        host(&mac),
        "mac".into(),
        wire.clone(),
    )))?;
    mac.state.peers.register(Arc::new(crate::peers::Peer::new(
        host(&hub),
        "hub".into(),
        Arc::new(Wire {
            to: hub.downgrade(),
            from: host(&mac),
            capabilities: crate::peers::DIAL_CAPABILITIES.to_vec(),
            sent: Mutex::new(Vec::new()),
        }),
    )))?;
    Ok(Hosts {
        hub,
        mac,
        chief,
        asker,
        wire,
        _model: model,
        requests,
        _roots: (hub_root, mac_root),
    })
}

/// `mac`'s thread asks a question in a turn; returns its id and the agent
/// tool input that answers it.
fn ask(hosts: &Hosts) -> Result<(String, Value)> {
    let mut store = hosts.mac.state.store.lock();
    crate::stop_all_tests::running(&mut store, &hosts.asker)?;
    let question = store.ask_question(
        &hosts.asker,
        json!({"questions":[{"question":"Go ahead with steps 2-6?","options":["Yes","Not yet"]}]}),
    )?;
    let input = json!({
        "action": "answer",
        "thread": hosts.asker,
        "id": question.id,
        "answers": {(question.id.clone()): {"selected": ["Yes"], "text": "Keep the projects separate."}},
    });
    Ok((question.id, input))
}

fn question_state(hosts: &Hosts, question: &str) -> Result<(ItemState, Option<String>)> {
    let item = hosts
        .mac
        .state
        .store
        .lock()
        .question(&hosts.asker, question)?;
    Ok((item.state, item.from))
}

/// The Chief of Staff stops and kills a thread on another host that waits on
/// a question, which leaves the question pending. Its answer, sent from the
/// other host, reaches the thread with the Chief of Staff's attribution and
/// resumes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_answers_the_question_of_a_thread_another_host_runs() -> Result<()> {
    let hosts = hosts(crate::peers::DIAL_CAPABILITIES.to_vec())?;
    let (question, input) = ask(&hosts)?;
    for action in ["stop", "kill_thread"] {
        crate::warps::execute(
            &hosts.hub,
            &hosts.chief,
            json!({"op": "act", "thread": hosts.asker, "action": {"action": action}}),
        )
        .await?;
    }
    {
        let store = hosts.mac.state.store.lock();
        assert!(
            store.pending_question(&hosts.asker)?.is_some(),
            "Stop and Kill leave the question for its answer"
        );
    }

    let answered = crate::workflow::execute(
        &hosts.hub,
        &hosts.chief,
        "answer_question",
        input.clone(),
        true,
    )
    .await?;
    assert_eq!(answered["status"], "answered");
    assert_eq!(
        question_state(&hosts, &question)?,
        (ItemState::Resolved, Some(hosts.chief.clone())),
        "the owner records the answer as the calling thread's"
    );
    until("the answered thread to resume", || {
        Ok(hosts.requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    let delivered = hosts
        .mac
        .state
        .store
        .lock()
        .transcript_page(&hosts.asker, None)?;
    let delivered = delivered["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["kind"] == "user")
        .filter_map(|item| item["text"].as_str())
        .find(|text| text.contains(&format!("(ID {question})")))
        .context("the answer reached the thread")?;
    assert!(
        delivered.contains(&format!(
            "Answered by thread Chief of Staff (ID {})",
            hosts.chief
        )) && delivered.contains("(acts for you)"),
        "{delivered}"
    );
    assert!(
        !hosts
            .mac
            .state
            .store
            .lock()
            .thread(&hosts.asker)?
            .queue_paused
    );

    // A lost reply's repeat changes nothing.
    crate::workflow::execute(&hosts.hub, &hosts.chief, "answer_question", input, true).await?;
    assert_eq!(
        hosts
            .mac
            .state
            .store
            .lock()
            .pending_answers(&hosts.asker)?
            .len(),
        0,
        "the answer was delivered once"
    );
    hosts.mac.state.agent.shutdown();
    Ok(())
}

/// An owner from before `peer_answer` is never sent the answer: the caller
/// hears why, and the question stays pending for a later answer.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_owner_refuses_the_answer_and_its_question_stays_pending() -> Result<()> {
    let older = crate::peers::DIAL_CAPABILITIES
        .iter()
        .copied()
        .filter(|capability| *capability != crate::link::PEER_ANSWER)
        .collect();
    let hosts = hosts(older)?;
    let (question, input) = ask(&hosts)?;
    let refused =
        crate::workflow::execute(&hosts.hub, &hosts.chief, "answer_question", input, true)
            .await
            .expect_err("the older owner cannot take the answer");
    let refused = format!("{refused:#}");
    assert!(
        refused.contains(crate::link::PEER_ANSWER) && refused.contains("update"),
        "{refused}"
    );
    assert!(hosts.wire.sent.lock().is_empty(), "nothing was sent");
    assert_eq!(
        question_state(&hosts, &question)?,
        (ItemState::Pending, None)
    );
    Ok(())
}

/// Only a linked daemon answers, and only as a thread it runs.
#[tokio::test]
async fn an_owner_takes_an_answer_only_from_the_host_that_runs_its_caller() -> Result<()> {
    let hosts = hosts(crate::peers::DIAL_CAPABILITIES.to_vec())?;
    let (question, input) = ask(&hosts)?;
    let answer = |caller: &str| -> Result<Request> {
        Ok(Request::PeerAnswer {
            caller: caller.to_owned(),
            thread_id: hosts.asker.clone(),
            id: question.clone(),
            answers: serde_json::from_value(input["answers"].clone())?,
        })
    };
    let own = hosts
        .mac
        .state
        .store
        .lock()
        .create(&Uuid::new_v4().to_string(), "Local", workspace())?
        .id;
    for (actor, caller) in [
        (Actor::User, hosts.chief.clone()),
        (Actor::Peer("third-host".into()), hosts.chief.clone()),
        (Actor::Peer(host(&hosts.hub)), own),
        (Actor::Peer(host(&hosts.hub)), Uuid::new_v4().to_string()),
    ] {
        let refused = handle_in(&hosts.mac, actor.clone(), answer(&caller)?, None).await;
        assert!(refused.is_err(), "{actor:?} as {caller}");
    }
    assert_eq!(
        question_state(&hosts, &question)?,
        (ItemState::Pending, None)
    );
    Ok(())
}

/// The wire form, and the capability that gates it.
#[test]
fn a_peer_answer_needs_its_capability_and_every_daemon_names_it() -> Result<()> {
    let request: Request = serde_json::from_value(json!({
        "request": "peer_answer",
        "caller": "chief",
        "threadId": "asker",
        "id": "q",
        "answers": {"q": {"selected": ["Yes"], "text": ""}},
    }))?;
    assert_eq!(request.requires(), Some(crate::link::PEER_ANSWER));
    assert!(request.replay_safe());
    assert!(crate::peers::DIAL_CAPABILITIES.contains(&crate::link::PEER_ANSWER));
    Ok(())
}
