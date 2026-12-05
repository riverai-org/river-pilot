// Changing files is the reset's concern only (`crates/core/clippy.toml`).
#![allow(clippy::disallowed_methods)]

mod common;

use std::sync::Arc;

use anyhow::{Result, ensure};
use common::{Collected, Provider, assistant_texts, eventually, serve};
use river_pilot_core::{
    action::{Action, Actor, dispatch},
    delegation::PeerKind,
    model::{Status, Workspace},
    queue::Delivery,
};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread")]
async fn headless_thread_replies_and_wakes_for_peer_events() -> Result<()> {
    let home = tempfile::tempdir()?;
    // SAFETY: this is the only test in this binary and nothing has read the
    // environment yet; the config directory must not be the user's.
    unsafe { common::own_config(&home.path().join("config")) };
    let provider = Provider::default();
    let endpoint = serve(provider.clone()).await;
    let root = home.path().join("data");
    fs_err::create_dir_all(&root)?;
    let workspace = home.path().join("workspace");
    fs_err::create_dir_all(&workspace)?;
    let events = Arc::new(Collected::default());
    let core = common::core(&root, endpoint, events.clone())?;

    let thread_id = Uuid::new_v4().to_string();
    let peer_id = Uuid::new_v4().to_string();
    for id in [&thread_id, &peer_id] {
        core.state.store.lock().create(
            id,
            "Headless",
            Workspace {
                cwd: workspace.to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
    }

    let sent = dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: thread_id.clone(),
            request: None,
            prompt: "Say hello".to_owned(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: Delivery::Now,
            page: None,
        },
    )
    .await?;
    ensure!(sent["request"].is_string(), "send returned {sent}");
    eventually("the reply to persist and the thread to go idle", || {
        let store = core.state.store.lock();
        Ok(
            assistant_texts(&store, &thread_id)?.contains(&"reply 1".to_owned())
                && store.thread(&thread_id)?.status == Status::Idle,
        )
    })
    .await?;
    let first = provider.requests.lock()[0].clone();
    ensure!(
        first["model"] == "gpt-headless" && first.to_string().contains("Say hello"),
        "first request was {first}"
    );
    ensure!(
        events.statuses(&thread_id).contains(&"idle".to_owned()),
        "status events were {:?}",
        events.statuses(&thread_id)
    );

    let before = events.statuses(&thread_id).len();
    core.state.store.lock().post_peer(
        &thread_id,
        &peer_id,
        None,
        PeerKind::Message,
        "peer ping",
    )?;
    core.state.agent.wake_peer(&core, &thread_id)?;
    eventually("the peer event to wake the thread", || {
        let requests = provider.requests.lock();
        Ok(requests.len() >= 2 && requests[1].to_string().contains("peer ping"))
    })
    .await?;
    eventually("the woken thread to settle", || {
        Ok(core.state.store.lock().thread(&thread_id)?.status == Status::Idle)
    })
    .await?;
    let after = events.statuses(&thread_id);
    ensure!(
        after[before..].contains(&"running".to_owned()) && after.last() == Some(&"idle".to_owned()),
        "status events after the wake were {:?}",
        &after[before..]
    );
    let texts = assistant_texts(&core.state.store.lock(), &thread_id)?;
    ensure!(
        texts.contains(&"reply 2".to_owned()),
        "transcript holds {texts:?}"
    );
    ensure!(
        !core.state.store.lock().has_pending_peers(&thread_id)?,
        "the peer event was not consumed"
    );
    core.state.agent.shutdown();
    Ok(())
}
