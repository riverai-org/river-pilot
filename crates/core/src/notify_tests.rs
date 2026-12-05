use std::sync::Arc;

use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    app::{Core, Events, Install, NoopPlatform, State},
    delegation::{Caller, PeerKind, RequestState},
    model::Workspace,
    queue::Delivery,
    store::Store,
};

struct Quiet;

impl Events for Quiet {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn thread(store: &mut Store, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        title,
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
    Ok(id)
}

/// Delivers a request: a user-origin one is River Pilot's own (a tick, a Build,
/// a recovery), as `enqueue_request` records it.
fn accept(store: &mut Store, id: &str, caller: Caller) -> Result<String> {
    let (message, _) =
        store.enqueue_request(id, "Do work".into(), Vec::new(), Vec::new(), caller, None)?;
    deliver(store, id, &message.id)
}

/// Delivers what the user typed in thread `id`, as the composer sends it.
fn accept_typed(store: &mut Store, id: &str) -> Result<String> {
    let (message, _) =
        store.enqueue_sent(id, "Do work".into(), Vec::new(), Vec::new(), None, None)?;
    deliver(store, id, &message.id)
}

fn deliver(store: &mut Store, id: &str, message: &str) -> Result<String> {
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message,"role":"user","content":[{"type":"input_text","text":"Do work"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(message.to_owned())
}

fn core(store: Store, root: &std::path::Path) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.into(),
            resource_dir: root.into(),
            system_config_dir: root.into(),
            version: "test".into(),
        },
        store,
        Default::default(),
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Quiet),
        Arc::new(NoopPlatform),
    ))
}

fn notification() -> Value {
    json!({
        "message": "PR ready",
        "needs": [{
            "kind": "decision",
            "url": "https://github.com/acme/app/pull/1",
            "title": "Ship it",
            "question": "Ship the change?",
            "blocked_on": "The change waits for a ship decision.",
        }],
    })
}

#[derive(Debug, PartialEq)]
enum Route {
    User,
    Thread(String),
}

fn publish(core: &Core, worker: &str, input: &str) -> Result<Route> {
    let result = crate::notify::publish(core, worker, Some(input), notification())?;
    let mut store = core.state.store.lock();
    let declared = store.needs_human(None)?.len();
    Ok(match result["status"].as_str() {
        Some("relayed") => {
            let recipient = result["to"].as_str().unwrap().to_owned();
            assert_eq!(declared, 0, "a relayed notification posts no needs");
            let (events, _) = store.take_peers(&recipient, None)?;
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].from, worker);
            assert_eq!(events[0].kind, PeerKind::Message);
            assert!(events[0].text.starts_with("PR ready"));
            assert!(events[0].text.contains("Ship the change?"));
            Route::Thread(recipient)
        }
        Some("published") => {
            assert_eq!(declared, 1);
            Route::User
        }
        status => panic!("unexpected notify status {status:?}"),
    })
}

#[tokio::test]
async fn notifications_reach_the_thread_a_worker_answers_to_unless_it_acts_for_the_user_or_the_user_typed_the_request()
-> Result<()> {
    for case in [
        "caller",
        "acts_for_me",
        "user",
        "reports_to",
        "reports_to_typed",
        "reports_to_retired",
    ] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let worker = thread(&mut store, "Worker")?;
        let boss = thread(&mut store, "Boss")?;
        let caller = match case {
            "caller" | "acts_for_me" => Caller::Thread {
                thread: boss.clone(),
            },
            _ => Caller::User,
        };
        // River Pilot's own requests to a reporting thread report; one the user
        // typed there is answered to the user.
        let input = if case == "reports_to_typed" {
            accept_typed(&mut store, &worker)?
        } else {
            accept(&mut store, &worker, caller)?
        };
        if case == "acts_for_me" {
            store.set_delegate(&worker, true)?;
        }
        if case == "reports_to_retired" {
            store.patch(json!({"id":boss,"placement":"retired"}))?;
        }
        let core = core(store, root.path())?;
        if case.starts_with("reports_to") {
            let reported =
                crate::warps::execute(&core, &worker, json!({"op":"report","thread":boss})).await;
            if case == "reports_to_retired" {
                assert!(reported.is_err());
                let mut thread = core.state.store.lock().thread(&worker)?;
                thread.reports_to = Some(boss.clone());
                core.state.store.lock().save_thread(&thread)?;
            } else {
                reported?;
            }
        }
        let expected = match case {
            "caller" | "reports_to" => Route::Thread(boss.clone()),
            _ => Route::User,
        };
        assert_eq!(publish(&core, &worker, &input)?, expected, "{case}");
    }
    Ok(())
}

#[tokio::test]
async fn warp_create_refuses_a_name_a_warp_already_has_in_any_case() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let caller = thread(&mut store, "Captain")?;
    let core = core(store, root.path())?;
    let created =
        crate::warps::execute(&core, &caller, json!({"op":"create","name":"River Pilot"})).await?;
    let lower = "River Pilot".to_lowercase();
    for name in ["River Pilot", lower.as_str(), "  RIVER PILOT  "] {
        let error = crate::warps::execute(&core, &caller, json!({"op":"create","name":name}))
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains(created["id"].as_str().unwrap()),
            "{error:#}"
        );
    }
    crate::warps::execute(
        &core,
        &caller,
        json!({"op":"create","name":"River Pilot 2"}),
    )
    .await?;
    assert_eq!(core.state.store.lock().warps()?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn an_acts_for_me_coordinator_woken_by_a_relay_notifies_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    let coordinator = thread(&mut store, "Chief of Staff")?;
    store.set_delegate(&coordinator, true)?;
    let input = accept(
        &mut store,
        &worker,
        Caller::Thread {
            thread: coordinator.clone(),
        },
    )?;
    let core = core(store, root.path())?;
    assert_eq!(
        publish(&core, &worker, &input)?,
        Route::Thread(coordinator.clone())
    );
    {
        let store = core.state.store.lock();
        if !store.thread(&coordinator)?.active_turn {
            crate::agent::prepare_peer_wake(&store, &coordinator)?;
        }
        let woken = store.thread(&coordinator)?;
        assert!(woken.active_turn && woken.peer_only);
        assert!(
            store
                .requests(&coordinator, crate::delegation::RequestState::Active)?
                .is_empty()
        );
    }
    let published = crate::notify::publish(&core, &coordinator, None, notification())?;
    assert_eq!(published["status"], "published");
    assert_eq!(core.state.store.lock().needs_human(None)?.len(), 1);
    Ok(())
}

/// A persistent thread that answers to no thread has only the user to tell:
/// its idle never alerts, so `notify_user` from a turn its peer events or
/// its tick started reaches them. A thread caller's request, `reports_to`,
/// or a parent still takes the message instead, and a peer-woken thread
/// that is not persistent still has no one to notify.
#[tokio::test]
async fn a_persistent_thread_that_answers_to_no_thread_notifies_the_user() -> Result<()> {
    for case in [
        "message",
        "watch",
        "tick",
        "not_persistent",
        "reports_to",
        "child",
        "thread_caller",
    ] {
        let root = tempfile::tempdir()?;
        let mut store = Store::open(root.path())?;
        let coordinator = thread(&mut store, "Chief of Staff")?;
        let other = thread(&mut store, "Worker")?;
        if case == "child" {
            let warp = store.create_warp("Family")?;
            store.assign_warp(&other, Some(&warp.id))?;
            store.assign_warp(&coordinator, Some(&warp.id))?;
            store.delegate(&coordinator, &other)?;
        }
        if case != "not_persistent" {
            store.set_persistent(
                &coordinator,
                Some(crate::model::Persistence {
                    tick_secs: 600,
                    failures: 0,
                    last_failure: None,
                }),
            )?;
        }
        if case == "reports_to" {
            store.set_reports_to(&coordinator, Some(other.clone()))?;
        }
        let input = match case {
            "tick" => {
                let ticked = store.wake_requests_due("2099-06-15T16:00:00.000Z")?;
                assert_eq!(ticked.len(), 1, "{case}");
                let tick = store
                    .claim_queued(&coordinator, None)?
                    .expect("tick request");
                Some(deliver(&mut store, &coordinator, &tick.id)?)
            }
            "thread_caller" => Some(accept(
                &mut store,
                &coordinator,
                Caller::Thread {
                    thread: other.clone(),
                },
            )?),
            _ => {
                let kind = if case == "watch" {
                    PeerKind::Watch
                } else {
                    PeerKind::Message
                };
                store.post_peer(&coordinator, &other, None, kind, "Worker settled")?;
                crate::agent::prepare_peer_wake(&store, &coordinator)?.expect("peer wake");
                let woken = store.thread(&coordinator)?;
                assert!(woken.active_turn && woken.peer_only, "{case}");
                None
            }
        };
        assert!(!store.thread(&coordinator)?.unread, "{case}");
        let core = core(store, root.path())?;
        let published =
            crate::notify::publish(&core, &coordinator, input.as_deref(), notification());
        let mut store = core.state.store.lock();
        match case {
            "message" | "watch" | "tick" => {
                assert_eq!(published?["status"], "published", "{case}");
                assert!(store.thread(&coordinator)?.unread, "{case}");
                assert_eq!(store.needs_human(None)?.len(), 1, "{case}");
            }
            "reports_to" | "thread_caller" => {
                let published = published?;
                assert_eq!(published["status"], "relayed", "{case}");
                assert_eq!(published["to"], other, "{case}");
                assert!(!store.thread(&coordinator)?.unread, "{case}");
                assert!(store.needs_human(None)?.is_empty(), "{case}");
            }
            _ => {
                assert!(published.is_err(), "{case}");
                // The store refuses the event itself too, whatever input
                // the runtime names.
                let event = json!({"kind":"notification","threadId":coordinator,"inputId":"","item":{
                    "id":Uuid::new_v4().to_string(),"threadId":coordinator,"kind":"assistant","state":"complete","text":"Worker settled"
                }});
                assert!(store.event(&event).is_err(), "{case}");
                assert!(!store.thread(&coordinator)?.unread, "{case}");
                assert!(store.needs_human(None)?.is_empty(), "{case}");
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_completed_thread_request_does_not_override_reports_to() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    let boss = thread(&mut store, "Boss")?;
    let temporary = thread(&mut store, "Temporary caller")?;
    accept(
        &mut store,
        &worker,
        Caller::Thread {
            thread: temporary.clone(),
        },
    )?;
    store.event(&json!({"kind":"item","threadId":worker,"item":{"id":"done","threadId":worker,"kind":"assistant","state":"complete","text":"Done"}}))?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert!(
        store
            .requests(&worker, crate::delegation::RequestState::Active)?
            .is_empty()
    );
    let core = core(store, root.path())?;
    crate::warps::execute(&core, &worker, json!({"op":"report","thread":boss})).await?;
    let store = core.state.store.lock();
    assert_eq!(store.notify_recipient(&worker)?, Some(boss));
    Ok(())
}

#[tokio::test]
async fn a_notification_answers_the_message_the_user_typed_while_the_thread_worked() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    let task = accept_typed(&mut store, &worker)?;
    let core = core(store, root.path())?;
    let answers = |input: &str, message: &str| -> Result<Option<String>> {
        let published =
            crate::notify::publish(&core, &worker, Some(input), json!({ "message": message }))?;
        let id = published["id"].as_str().unwrap();
        let item = core.state.store.lock().item(&worker, id)?.unwrap();
        Ok(item["answers"].as_str().map(str::to_owned))
    };
    assert_eq!(
        answers(&task, "PR ready")?,
        None,
        "a notification about the task the thread started with answers nothing"
    );
    let question = send(&core, &worker, Delivery::Steer)?;
    deliver(&mut core.state.store.lock(), &worker, &question)?;
    assert_eq!(answers(&question, "The cap is 5")?, Some(question.clone()));
    assert_eq!(
        answers(&question, "CI is green")?,
        None,
        "only the first notification after the message answers it"
    );
    let scheduled = accept(&mut core.state.store.lock(), &worker, Caller::User)?;
    assert_eq!(
        answers(&scheduled, "Still working")?,
        None,
        "River Pilot's own request mid-task, such as a Build, is not the user's question"
    );
    Ok(())
}

/// Sends `text` to thread `id` from its composer.
fn send(core: &Core, id: &str, delivery: Delivery) -> Result<String> {
    let (request, _) = crate::queue::submit(
        core,
        id,
        "How is it going?".into(),
        Vec::new(),
        Vec::new(),
        delivery,
        crate::queue::RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(id),
    )?;
    Ok(request)
}

fn joined(core: &Core, id: &str, request: &str) -> Result<bool> {
    let store = core.state.store.lock();
    let mut requests = store.requests(id, RequestState::Queued)?;
    requests.extend(store.requests(id, RequestState::Active)?);
    Ok(requests
        .into_iter()
        .find(|work| work.id == request)
        .is_some_and(|work| work.joined))
}

#[tokio::test]
async fn a_message_typed_into_a_turn_under_way_joins_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    let boss = thread(&mut store, "Boss")?;
    accept(&mut store, &worker, Caller::Thread { thread: boss })?;
    let core = core(store, root.path())?;
    let steer = send(&core, &worker, Delivery::Steer)?;
    let after_turn = send(&core, &worker, Delivery::Queue)?;
    assert!(joined(&core, &worker, &steer)?);
    assert!(
        !joined(&core, &worker, &after_turn)?,
        "a message sent after the turn waits for the next one"
    );
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":worker,"status":"idle"}))?;
    assert!(
        !joined(&core, &worker, &steer)?,
        "a turn that ends before the message reaches the agent leaves it to start the next"
    );
    Ok(())
}

#[tokio::test]
async fn a_message_typed_into_a_turn_peer_events_woke_joins_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    let boss = thread(&mut store, "Boss")?;
    store.post_peer(&worker, &boss, None, PeerKind::Message, "CI is red")?;
    let woken = crate::agent::prepare_peer_wake(&store, &worker)?.unwrap();
    assert!(woken.peer_only && woken.active_turn);
    let core = core(store, root.path())?;
    let steer = send(&core, &worker, Delivery::Steer)?;
    assert!(joined(&core, &worker, &steer)?);
    Ok(())
}

#[tokio::test]
async fn a_message_sent_after_the_turn_to_a_delegating_thread_does_not_join_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    accept_typed(&mut store, &worker)?;
    store.event(&json!({"kind":"status","threadId":worker,"status":"delegating"}))?;
    let core = core(store, root.path())?;
    let after_turn = send(&core, &worker, Delivery::Queue)?;
    let steer = send(&core, &worker, Delivery::Steer)?;
    assert!(
        !joined(&core, &worker, &after_turn)?,
        "Send after turn asks for its own turn, though a delegating thread takes it at once"
    );
    assert!(joined(&core, &worker, &steer)?);
    Ok(())
}

#[tokio::test]
async fn what_a_model_writes_for_people_through_a_tool_loses_unresolved_citation_markers()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    let peer = thread(&mut store, "Peer")?;
    let asker = thread(&mut store, "Asker")?;
    let reporter = thread(&mut store, "Reporter")?;
    let task = accept_typed(&mut store, &worker)?;
    let core = core(store, root.path())?;
    let marker = "\u{e200}cite\u{e202}turn310217search6\u{e201}";
    let decision = |thread: &str| {
        json!({
            "kind": "decision",
            "url": format!("thread:{thread}"),
            "title": format!("Pick a reading {marker}"),
            "question": format!("Which reading {marker} holds?"),
            "blocked_on": "Choose one.",
            "options": [format!("Literal {marker}"), "Loose"],
        })
    };
    // A notification relayed to the thread its sender reports to.
    crate::warps::execute(&core, &reporter, json!({"op":"report","thread":peer})).await?;
    crate::notify::publish(
        &core,
        &reporter,
        None,
        json!({"message": format!("Two readings fit. {marker}"), "needs": [decision(&reporter)]}),
    )?;
    // A notification to the user. A private-use character that begins no
    // marker is an icon, and stays.
    let published = crate::notify::publish(
        &core,
        &worker,
        Some(&task),
        json!({
            "message": format!("They do not say what 80% means. {marker}\nAn icon \u{e200} stays."),
            "needs": [decision(&worker)],
        }),
    )?;
    // A message to another thread.
    crate::warps::execute(
        &core,
        &worker,
        json!({"op":"send","thread":peer,"text":format!("See the source. {marker}")}),
    )
    .await?;

    let mut store = core.state.store.lock();
    let notification = published["id"].as_str().unwrap();
    assert_eq!(
        store.item(&worker, notification)?.unwrap()["text"],
        "They do not say what 80% means.\nAn icon \u{e200} stays."
    );
    let (events, _) = store.take_peers(&peer, None)?;
    assert_eq!(events.len(), 2);
    assert!(events[0].text.starts_with("Two readings fit.\n"));
    assert!(events[0].text.contains("- decision: Pick a reading ("));
    assert!(events[0].text.contains("; question: Which reading holds?;"));
    assert!(events[0].text.contains("options: Literal | Loose;"));
    assert_eq!(events[1].text, "See the source.");
    // The question a decision asks, and the choices that answer it.
    let needs = store.needs_human(None)?;
    assert_eq!(needs.len(), 1);
    let question = needs[0].question.as_ref().unwrap();
    let asked = &question["request"]["questions"][0];
    assert_eq!(asked["question"], "Which reading holds?");
    assert_eq!(asked["options"], json!(["Literal", "Loose"]));
    store.answer_question(
        &worker,
        question["id"].as_str().unwrap(),
        std::collections::BTreeMap::from([(
            asked["id"].as_str().unwrap().to_owned(),
            serde_json::from_value(json!({"selected":["Literal"]}))?,
        )]),
    )?;
    // A question that pauses its thread.
    let pending = store.ask_question(
        &asker,
        json!({"questions":[{"question":format!("Ship it {marker} now?"),"options":[format!("Yes {marker}"),"No"]}]}),
    )?;
    assert_eq!(pending.text, "Ship it now?");
    let request = pending.request.unwrap();
    assert_eq!(request.questions[0].question, "Ship it now?");
    assert_eq!(request.questions[0].options, ["Yes", "No"]);
    // The first message to a thread it starts.
    let warp = store.create_warp("Crew")?;
    store.assign_warp(&worker, Some(&warp.id))?;
    drop(store);
    let spawned = crate::warps::execute(
        &core,
        &worker,
        json!({"op":"spawn","title":"Child","prompt":format!("Read the source. {marker}")}),
    )
    .await?;
    let child = spawned["id"].as_str().unwrap();
    let prompts: Vec<_> = core
        .state
        .store
        .lock()
        .queued(Some(child))?
        .into_iter()
        .map(|message| message.prompt)
        .collect();
    assert_eq!(prompts, ["Read the source."], "{spawned}");
    Ok(())
}

#[tokio::test]
async fn a_needs_you_item_keeps_the_words_it_was_declared_with() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = thread(&mut store, "Worker")?;
    accept_typed(&mut store, &worker)?;
    let core = core(store, root.path())?;
    let marker = "\u{e200}cite\u{e202}turn310217search6\u{e201}";
    let title = format!("Check the price {marker}");
    let add = json!({"kind":"action","title":title,"body":format!("1. Open it {marker}")});
    let board = |input: Value| crate::workflow::execute(&core, &worker, "board", input, true);
    let declare = |card: Value| -> Result<String> {
        let declared = core.state.store.lock().declare_needs(
            &worker,
            None,
            &[serde_json::from_value(card)?],
        )?;
        Ok(declared[0]["id"].as_str().unwrap().to_owned())
    };
    let id = declare(add.clone())?;
    {
        let mut store = core.state.store.lock();
        let need = store.needs_human(None)?.remove(0);
        assert_eq!(need.title, title);
        store.complete_need(&worker, &id, Some(&need.version))?;
    }
    // The same words again are the same card, which the user marked done.
    assert_eq!(declare(add.clone())?, id);
    assert!(core.state.store.lock().needs_human(None)?.is_empty());
    // Changed words reopen it, and its thread still resolves it by its title.
    let mut changed = add;
    changed["body"] = json!("1. Open it");
    declare(changed)?;
    assert_eq!(core.state.store.lock().needs_human(None)?.len(), 1);
    board(json!({"op":"resolve","item":title})).await?;
    assert!(core.state.store.lock().needs_human(None)?.is_empty());
    Ok(())
}
