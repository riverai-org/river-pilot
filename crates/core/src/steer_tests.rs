use std::sync::atomic::Ordering;

use anyhow::Result;
use serde_json::json;

use crate::{
    action::{Action, Actor, dispatch},
    app::Core,
    delegation::Caller,
    model::Status,
    queue::{Delivery, QueueState},
    stop_all_tests::{core_with_model, create, hanging_model, running, until},
    store::Store,
};

fn send(id: &str, prompt: &str, delivery: Delivery) -> Action {
    Action::Send {
        id: id.to_owned(),
        request: None,
        prompt: prompt.to_owned(),
        skills: Vec::new(),
        attachments: Vec::new(),
        delivery,
        page: None,
    }
}

fn waiting(core: &Core, id: &str, prompt: &str) -> Result<bool> {
    Ok(core
        .state
        .store
        .lock()
        .queued(Some(id))?
        .iter()
        .any(|message| message.prompt == prompt && message.state != QueueState::Sending))
}

/// The rowid of the first model item that mentions `text`, to order deliveries.
fn first_event(core: &Core, id: &str, text: &str) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT min(rowid) FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='modelItem' AND instr(body, ?2) > 0",
        rusqlite::params![id, text],
        |row| row.get(0),
    )?)
}

fn end_turn(core: &Core, id: &str) -> Result<()> {
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"idle","turn":false}))?;
    Ok(())
}

async fn started(core: &Core, requests: &std::sync::atomic::AtomicUsize, id: &str) -> Result<()> {
    dispatch(core, Actor::User, send(id, "start", Delivery::Steer)).await?;
    until("the idle thread to start a turn", || {
        Ok(requests.load(Ordering::SeqCst) == 1
            && core.state.store.lock().thread(id)?.status == Status::Running)
    })
    .await
}

#[test]
fn claim_steer_takes_only_steers_oldest_first_and_each_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Inbox")?;
    let peer = create(&mut store, "Peer")?;
    let mut enqueue = |prompt: &str, caller: Caller, steer: bool| -> Result<_> {
        let (mut message, _) =
            store.enqueue_request(&id, prompt.into(), Vec::new(), Vec::new(), caller, None)?;
        message.steer = steer;
        store.save_queued(&message)?;
        Ok(message)
    };
    enqueue("first", Caller::User, true)?;
    enqueue("after the turn", Caller::User, false)?;
    enqueue("from a peer", Caller::Thread { thread: peer }, false)?;
    let second = enqueue(
        "second, being edited by a released client",
        Caller::User,
        true,
    )?;
    enqueue("third", Caller::User, true)?;
    store.edit_queued(&id, &second.id, None, None, true)?;
    store.pause_queue(&id)?;

    let mut claimed = Vec::new();
    while let Some(message) = store.claim_steer(&id)? {
        claimed.push(message.prompt);
    }
    assert_eq!(
        claimed,
        [
            "first",
            "second, being edited by a released client",
            "third"
        ]
    );
    let left: Vec<_> = store
        .queued(Some(&id))?
        .into_iter()
        .filter(|message| message.state == QueueState::Queued)
        .map(|message| message.prompt)
        .collect();
    assert_eq!(left, ["after the turn", "from a peer"]);
    Ok(())
}

#[tokio::test]
async fn a_steer_starts_an_idle_turn_and_joins_a_busy_one_while_queue_waits_for_the_turn()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Steered")?;
    let core = core_with_model(root.path(), &model.url)?;
    started(&core, &requests, &id).await?;

    dispatch(&core, Actor::User, send(&id, "and also", Delivery::Steer)).await?;
    assert!(
        !waiting(&core, &id, "and also")?,
        "a steer to a busy thread is handed to its session at once"
    );
    let released = send(&id, "from a released client", Delivery::Queue);
    dispatch(&core, Actor::User, released).await?;
    assert!(
        waiting(&core, &id, "from a released client")?,
        "a queue send waits for the turn, as it did on the release that sent it"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1, "neither starts a turn");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn messages_queued_before_the_upgrade_wait_for_the_turn_and_go_in_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Upgraded mid-turn")?;
    running(&mut store, &id)?;
    for prompt in ["queued one", "queued two"] {
        store.enqueue_request(
            &id,
            prompt.into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
    }
    drop(store);

    let core = core_with_model(root.path(), &model.url)?;
    crate::sleep::resume_interrupted(&core)?;
    until("the interrupted turn to resume", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    assert!(waiting(&core, &id, "queued one")? && waiting(&core, &id, "queued two")?);
    assert!(core.state.store.lock().claim_steer(&id)?.is_none());

    end_turn(&core, &id)?;
    crate::queue::advance(
        &core,
        &id,
        None,
        Delivery::Queue,
        core.state.agent.epochs(&id),
    )
    .await??;
    assert!(
        !waiting(&core, &id, "queued one")?,
        "the end of the turn delivers the first"
    );
    assert!(waiting(&core, &id, "queued two")?, "and only the first");
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_kill_holds_untaken_steers_until_the_next_send_carries_them_first() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Killed")?;
    let core = core_with_model(root.path(), &model.url)?;
    started(&core, &requests, &id).await?;
    {
        let mut store = core.state.store.lock();
        let (mut held, _) = store.enqueue_request(
            &id,
            "held-steer-alpha".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        held.steer = true;
        store.save_queued(&held)?;
    }

    let kill = serde_json::from_value(json!({"action": "kill_thread", "id": id}))?;
    dispatch(&core, Actor::User, kill).await?;
    until("the kill to end the turn", || {
        Ok(!core.state.store.lock().thread(&id)?.status.busy())
    })
    .await?;
    assert!(core.state.store.lock().thread(&id)?.queue_paused);
    crate::queue::advance(
        &core,
        &id,
        None,
        Delivery::Queue,
        core.state.agent.epochs(&id),
    )
    .await??;
    assert!(waiting(&core, &id, "held-steer-alpha")?, "a Kill holds it");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "nothing restarts the thread"
    );

    let next = send(&id, "fresh-steer-bravo", Delivery::Steer);
    dispatch(&core, Actor::User, next).await?;
    until("the next send to carry the held steer", || {
        Ok(!waiting(&core, &id, "held-steer-alpha")? && !waiting(&core, &id, "fresh-steer-bravo")?)
    })
    .await?;
    until("both to reach the session", || {
        Ok(first_event(&core, &id, "fresh-steer-bravo").is_ok())
    })
    .await?;
    assert!(
        first_event(&core, &id, "held-steer-alpha")?
            < first_event(&core, &id, "fresh-steer-bravo")?
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_queue_send_waits_for_the_turn_and_no_steer_carries_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "After the turn")?;
    let core = core_with_model(root.path(), &model.url)?;
    started(&core, &requests, &id).await?;

    dispatch(&core, Actor::User, send(&id, "afterwards", Delivery::Queue)).await?;
    dispatch(&core, Actor::User, send(&id, "meanwhile", Delivery::Steer)).await?;
    until("the steer to reach the session", || {
        Ok(!waiting(&core, &id, "meanwhile")?)
    })
    .await?;
    assert!(
        waiting(&core, &id, "afterwards")?,
        "a steer does not carry it"
    );

    end_turn(&core, &id)?;
    crate::queue::advance(
        &core,
        &id,
        None,
        Delivery::Queue,
        core.state.agent.epochs(&id),
    )
    .await??;
    assert!(
        !waiting(&core, &id, "afterwards")?,
        "the end of the turn delivers it"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_queue_send_to_a_delegating_thread_is_delivered_at_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let id = create(&mut Store::open(root.path())?, "Delegating")?;
    let core = core_with_model(root.path(), &model.url)?;
    core.state
        .store
        .lock()
        .event(&json!({"kind":"status","threadId":id,"status":"delegating","turn":false}))?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Delegating
    );

    let released = send(&id, "from a released client", Delivery::Queue);
    dispatch(&core, Actor::User, released).await?;
    assert!(
        !waiting(&core, &id, "from a released client")?,
        "a delegating thread takes a human message at once"
    );
    until("the message to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}
