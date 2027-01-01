use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::Result;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    action::{Action, Actor, dispatch},
    app::Core,
    model::Status,
    queue::{Delivery, RequestOrigin},
    stop_all_tests::{ModelServer, core_with_model, create, reopen, until},
    store::Store,
};

/// Tokens each scripted model call reports.
const CALL: u64 = 1_000;

/// A model that never finishes: every answer asks for one more command, and
/// reports `CALL` tokens.
fn tireless_model() -> Result<(ModelServer, Arc<AtomicUsize>)> {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let model = ModelServer::start("tireless-model", move |mut stream| {
        let counted = counted.clone();
        async move {
            let mut request = Vec::new();
            let mut buffer = [0u8; 8192];
            let body_at = loop {
                if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            };
            let head = String::from_utf8_lossy(&request[..body_at]).to_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|length| length.trim().parse().ok())
                .unwrap_or(0);
            while request.len() < body_at + length {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            }
            if !head.starts_with("post /v1/responses ") {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                return;
            }
            let n = counted.fetch_add(1, Ordering::SeqCst);
            let call = json!({"type":"function_call","id":format!("fc_{n}"),"call_id":format!("call_{n}"),"name":"bash","arguments":"{\"command\":\"true\"}"});
            let sse: String = [
                json!({"type":"response.created","response":{"id":format!("r{n}")}}),
                json!({"type":"response.output_item.done","output_index":0,"item":call}),
                json!({"type":"response.completed","response":{"id":format!("r{n}"),"usage":{"input_tokens":CALL - 10,"output_tokens":10,"total_tokens":CALL}}}),
            ]
            .iter()
            .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
            .collect();
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                    .as_bytes(),
                )
                .await;
            let _ = stream.shutdown().await;
        }
    })?;
    Ok((model, requests))
}

fn warp_of_two(root: &Path) -> Result<(String, [String; 2])> {
    let mut store = Store::open(root)?;
    let warp = store.create_warp("Night shift")?.id;
    let ids = [create(&mut store, "One")?, create(&mut store, "Two")?];
    for id in &ids {
        store.assign_warp(id, Some(&warp))?;
    }
    Ok((warp, ids))
}

async fn set_budget(core: &Core, actor: Actor, warp: &str, tokens: u64) -> Result<()> {
    let action = Action::UpdateWarp {
        warp: warp.into(),
        name: None,
        color: None,
        standing_orders: None,
        token_budget: Some(tokens),
    };
    dispatch(core, actor, action).await.map(drop)
}

async fn send(core: &Core, id: &str) -> Result<()> {
    let (_, delivered) = crate::queue::submit(
        core,
        id,
        "Work all night".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(id),
    )?;
    delivered.await?
}

fn used(core: &Core, warp: &str) -> Result<u64> {
    Ok(core
        .state
        .store
        .lock()
        .warp(warp)?
        .budget
        .map_or(0, |b| b.used))
}

fn all_stopped(core: &Core, ids: &[String]) -> Result<bool> {
    let store = core.state.store.lock();
    for id in ids {
        let thread = store.thread(id)?;
        if thread.status.busy() || !thread.queue_paused {
            return Ok(false);
        }
    }
    Ok(true)
}

fn cards(core: &Core) -> Vec<String> {
    core.state
        .notices
        .lock()
        .iter()
        .filter(|notice| notice.title.starts_with("Warp budget used up"))
        .map(|notice| notice.text.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_spent_warp_stops_both_agents_and_stays_stopped_after_a_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = tireless_model()?;
    let (warp, ids) = warp_of_two(root.path())?;
    let core = core_with_model(root.path(), &model.url)?;
    set_budget(&core, Actor::User, &warp, 10 * CALL).await?;
    for id in &ids {
        send(&core, id).await?;
    }
    until("both agents to stop", || all_stopped(&core, &ids)).await?;
    let sent = requests.load(Ordering::SeqCst) as u64;
    assert!(
        (10..=11).contains(&sent),
        "ten calls fit, and one more may have been under way: {sent}"
    );
    assert_eq!(used(&core, &warp)?, sent * CALL);
    assert_eq!(cards(&core).len(), 1, "{:?}", cards(&core));

    // A message sent to a stopped agent starts a turn that calls no model.
    send(&core, &ids[0]).await?;
    until("the refused turn to end", || {
        Ok(core.state.store.lock().thread(&ids[0])?.status == Status::Failed)
    })
    .await?;
    assert_eq!(requests.load(Ordering::SeqCst) as u64, sent);

    core.state.agent.shutdown();
    let core = reopen(core, root.path(), &model.url).await?;
    crate::sleep::resume_interrupted(&core)?;
    send(&core, &ids[1]).await?;
    until("the refused turn to end", || {
        Ok(core.state.store.lock().thread(&ids[1])?.status == Status::Failed)
    })
    .await?;
    assert_eq!(requests.load(Ordering::SeqCst) as u64, sent);
    assert_eq!(used(&core, &warp)?, sent * CALL, "the count survives");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn raising_a_spent_warp_clears_its_card_and_its_agents_go_on() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = tireless_model()?;
    let (warp, ids) = warp_of_two(root.path())?;
    let core = core_with_model(root.path(), &model.url)?;
    set_budget(&core, Actor::User, &warp, 4 * CALL).await?;
    for id in &ids {
        send(&core, id).await?;
    }
    until("both agents to stop", || all_stopped(&core, &ids)).await?;
    let before = requests.load(Ordering::SeqCst) as u64;

    set_budget(&core, Actor::User, &warp, 12 * CALL).await?;
    until("the warp to use its new budget", || {
        Ok(used(&core, &warp)? >= 12 * CALL)
    })
    .await?;
    until("both agents to stop again", || all_stopped(&core, &ids)).await?;
    let after = requests.load(Ordering::SeqCst) as u64;
    assert!(
        before < after && (12..=13).contains(&after),
        "{before} {after}"
    );
    assert_eq!(cards(&core).len(), 1);
    Ok(())
}

/// The stops run as tasks of their own, so the user can raise the budget
/// between the call that used it up and the stop it asked for.
#[tokio::test]
async fn a_budget_raised_before_its_stops_land_leaves_the_agents_working() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (warp, ids) = warp_of_two(root.path())?;
    let core = core_with_model(root.path(), "http://127.0.0.1:9")?;
    {
        let mut store = core.state.store.lock();
        for id in &ids {
            let mut thread = store.thread(id)?;
            thread.status = Status::Running;
            store.save_thread(&thread)?;
        }
        store.set_warp_budget(&warp, Some(CALL))?;
    }
    // One thread runs this test, so no stop starts before the first await.
    crate::warp_budget::spend(&core, &ids[0], CALL)?;
    assert_eq!(cards(&core).len(), 1);
    core.state
        .store
        .lock()
        .set_warp_budget(&warp, Some(10 * CALL))?;
    crate::warp_budget::changed(&core, &warp)?;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    for id in &ids {
        let thread = core.state.store.lock().thread(id)?;
        assert!(!thread.queue_paused, "{id} was stopped after the raise");
    }
    assert!(cards(&core).is_empty());
    Ok(())
}

#[tokio::test]
async fn an_agent_can_neither_change_a_warps_budget_nor_leave_or_dissolve_the_warp() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (warp, ids) = warp_of_two(root.path())?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let other = {
        let mut store = core.state.store.lock();
        // The most trusted agent there is: one acting for the user.
        let mut thread = store.thread(&ids[0])?;
        thread.delegate = true;
        store.save_thread(&thread)?;
        store.create_warp("Elsewhere")?.id
    };
    set_budget(&core, Actor::User, &warp, CALL).await?;

    let agent = || Actor::Agent(ids[0].clone());
    assert!(set_budget(&core, agent(), &warp, 9 * CALL).await.is_err());
    for input in [
        json!({"op":"assign"}),
        json!({"op":"assign","warp":other}),
        json!({"op":"dissolve","warp":warp}),
        json!({"op":"spawn","title":"Free","prompt":"Go","warp":other,"relationship":"top_level"}),
        json!({"op":"spawn","title":"Free","prompt":"Go","new_warp":"Free","relationship":"top_level"}),
        json!({"op":"act","thread":ids[1],"action":{"action":"update_warp","warp":warp,"tokenBudget":9000}}),
        json!({"op":"act","thread":ids[1],"action":{"action":"assign_warp","id":ids[1],"warp":other}}),
        json!({"op":"act","thread":ids[1],"action":{"action":"move_thread","id":ids[1],"warp":other,"position":0}}),
    ] {
        let outcome = crate::warps::execute(&core, &ids[0], input.clone()).await;
        assert!(outcome.is_err(), "{input} was allowed: {outcome:?}");
    }
    let store = core.state.store.lock();
    assert_eq!(store.warp(&warp)?.budget.map(|b| b.limit), Some(CALL));
    for id in &ids {
        assert_eq!(store.thread(id)?.warp.as_deref(), Some(warp.as_str()));
    }
    assert!(store.warps()?.iter().all(|warp| warp.name != "Free"));
    Ok(())
}

#[tokio::test]
async fn a_warp_with_no_budget_counts_nothing_and_a_cleared_one_forgets() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (warp, ids) = warp_of_two(root.path())?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    crate::warp_budget::spend(&core, &ids[0], CALL)?;
    assert_eq!(core.state.store.lock().warp(&warp)?.budget, None);
    assert_eq!(crate::warp_budget::refusal(&core, &ids[0])?, None);
    core.state
        .store
        .lock()
        .set_warp_budget(&warp, Some(2 * CALL))?;
    crate::warp_budget::spend(&core, &ids[0], CALL)?;
    assert_eq!(used(&core, &warp)?, CALL);
    core.state.store.lock().set_warp_budget(&warp, None)?;
    assert_eq!(core.state.store.lock().warp(&warp)?.budget, None);
    Ok(())
}

#[tokio::test]
async fn a_spent_warps_card_follows_its_name_and_goes_with_the_warp() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (warp, ids) = warp_of_two(root.path())?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    set_budget(&core, Actor::User, &warp, CALL).await?;
    crate::warp_budget::spend(&core, &ids[0], CALL)?;
    let before = cards(&core);
    assert!(
        before.len() == 1 && before[0].starts_with("Night shift has used"),
        "{before:?}"
    );

    let rename = Action::UpdateWarp {
        warp: warp.clone(),
        name: Some("Day shift".into()),
        color: None,
        standing_orders: None,
        token_budget: None,
    };
    dispatch(&core, Actor::User, rename).await?;
    let after = cards(&core);
    assert!(
        after.len() == 1 && after[0].starts_with("Day shift has used"),
        "{after:?}"
    );

    core.state.store.lock().delete_warp(&warp)?;
    crate::warps::emit_warps(&core)?;
    assert_eq!(cards(&core), Vec::<String>::new());
    Ok(())
}
