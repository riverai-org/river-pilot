use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use futures_util::FutureExt;
use river_pilot_relay_protocol::RelayToClient;
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};

use crate::{
    phone_feed::Feed,
    projector_tests::{core, thread},
    remote_control::for_phone,
};

const WAIT: Duration = Duration::from_secs(30);

/// Every frame queued so far, decoded.
fn frames(rx: &mut mpsc::Receiver<String>) -> Result<Vec<Value>> {
    let mut frames = Vec::new();
    while let Ok(text) = rx.try_recv() {
        frames.push(serde_json::from_str(&text)?);
    }
    Ok(frames)
}

/// The next frame queued, waiting for it.
async fn next(rx: &mut mpsc::Receiver<String>) -> Result<Value> {
    let text = timeout(WAIT, rx.recv())
        .await
        .context("no frame came")?
        .context("the queue closed")?;
    Ok(serde_json::from_str(&text)?)
}

#[tokio::test]
async fn an_event_reaches_only_the_transports_a_phone_watches_through() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let feed = Arc::new(Feed::new());
    let (other_tx, mut other_rx) = mpsc::channel(8);
    let (phone_tx, mut phone_rx) = mpsc::channel(8);
    let other = feed.subscribe(&core.state.store.lock(), other_tx, "h1".into())?;
    let phone = feed.subscribe(&core.state.store.lock(), phone_tx, "h1".into())?;
    let event = json!({
        "kind": "thread",
        "threadId": "t1",
        "thread": {"id": "t1", "title": "Ship it", "draft": "an unsent draft"},
    });

    feed.send_to_phones("river-pilot-event", &event);
    assert!(frames(&mut other_rx)?.is_empty(), "no phone watches");
    assert!(frames(&mut phone_rx)?.is_empty(), "no phone watches");

    phone.watch(true);
    feed.send_to_phones("river-pilot-event", &event);
    assert!(
        frames(&mut other_rx)?.is_empty(),
        "no phone watches through the other transport"
    );
    let sent = frames(&mut phone_rx)?;
    assert_eq!(
        sent,
        [
            json!({"type": "event", "host": "h1", "event": "river-pilot-event", "payload": for_phone("river-pilot-event", &event)})
        ]
    );
    assert_eq!(
        sent[0]["payload"]["thread"].get("draft"),
        None,
        "a phone is sent the fields it decodes"
    );
    let RelayToClient::Event {
        host, event: name, ..
    } = serde_json::from_value(sent[0].clone())?
    else {
        bail!("a direct phone reads an event frame: {}", sent[0]);
    };
    assert_eq!((host.as_str(), name.as_str()), ("h1", "river-pilot-event"));

    other.watch(true);
    feed.send_to_phones("river-pilot-event", &event);
    assert_eq!(frames(&mut other_rx)?.len(), 1);
    assert_eq!(
        frames(&mut phone_rx)?.len(),
        1,
        "and the first phone still hears it"
    );

    phone.watch(false);
    feed.send_to_phones("river-pilot-event", &event);
    assert!(frames(&mut phone_rx)?.is_empty(), "the phone left");
    Ok(())
}

#[tokio::test]
async fn a_transport_that_falls_behind_is_told_to_resync_and_the_others_are_not() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let feed = Arc::new(Feed::new());
    let (slow_tx, mut slow_rx) = mpsc::channel(1);
    let (fast_tx, mut fast_rx) = mpsc::channel(8);
    let slow = feed.subscribe(&core.state.store.lock(), slow_tx, "h1".into())?;
    let fast = feed.subscribe(&core.state.store.lock(), fast_tx, "h1".into())?;
    slow.watch(true);
    fast.watch(true);

    feed.send_to_phones("river-pilot-warps", &json!([]));
    assert!(slow.overflowed().now_or_never().is_none());
    feed.send_to_phones("river-pilot-warps", &json!([]));
    assert!(
        slow.overflowed().now_or_never().is_some(),
        "a full queue drops that transport's phones"
    );
    assert!(fast.overflowed().now_or_never().is_none());
    assert_eq!(frames(&mut fast_rx)?.len(), 2);
    assert_eq!(frames(&mut slow_rx)?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn sidebar_changes_go_out_in_one_batch_however_large() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core, "Visible")?;
    let feed = Arc::new(Feed::new());
    let (watching_tx, mut watching_rx) = mpsc::channel(64);
    let (idle_tx, mut idle_rx) = mpsc::channel(64);
    let watching = feed.subscribe(&core.state.store.lock(), watching_tx, "h1".into())?;
    let idle = feed.subscribe(&core.state.store.lock(), idle_tx, "h1".into())?;
    watching.watch(true);

    for status in ["running", "idle"] {
        feed.forward_sidebar(
            "river-pilot-event",
            &json!({"kind": "status", "threadId": id, "status": status}),
        );
    }
    feed.flush_sidebar();
    let sent = frames(&mut watching_rx)?;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["event"], "river-pilot-event");
    assert_eq!(sent[0]["payload"]["kind"], "sidebar");
    assert_eq!(
        sent[0]["payload"]["sidebar"],
        json!([{"id": id, "status": "idle", "compacting": false}]),
        "the newest change per thread"
    );
    assert!(frames(&mut idle_rx)?.is_empty());
    feed.flush_sidebar();
    assert!(frames(&mut watching_rx)?.is_empty(), "nothing pending");

    // More than a mebibyte waits: it all goes, and no transport resyncs.
    let title = "t".repeat(64 * 1024);
    for n in 0..20 {
        feed.forward_sidebar(
            "river-pilot-event",
            &json!({"kind": "thread", "threadId": format!("big-{n}"), "thread": {"id": format!("big-{n}"), "placement": "active", "title": title}}),
        );
    }
    assert!(watching.overflowed().now_or_never().is_none());
    assert!(idle.overflowed().now_or_never().is_none());
    feed.flush_sidebar();
    let sent = frames(&mut watching_rx)?;
    assert_eq!(sent.len(), 1);
    let rows = sent[0]["payload"]["sidebar"]
        .as_array()
        .context("sidebar rows")?;
    assert_eq!(rows.len(), 20);
    assert!(
        rows.iter()
            .all(|row| row["thread"]["title"] == json!(title))
    );
    Ok(())
}

#[tokio::test]
async fn the_sidebar_lives_while_any_transport_subscribes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core, "Visible")?;
    let status = json!({"kind": "status", "threadId": id, "status": "running"});
    let feed = Arc::new(Feed::new());
    let (first_tx, _first_rx) = mpsc::channel(8);
    let (second_tx, mut second_rx) = mpsc::channel(8);
    let first = feed.subscribe(&core.state.store.lock(), first_tx, "h1".into())?;
    let second = feed.subscribe(&core.state.store.lock(), second_tx, "h1".into())?;
    second.watch(true);
    drop(first);
    feed.forward_sidebar("river-pilot-event", &status);
    feed.flush_sidebar();
    assert_eq!(frames(&mut second_rx)?.len(), 1, "one transport left");

    feed.forward_sidebar("river-pilot-event", &status);
    drop(second);
    let (third_tx, mut third_rx) = mpsc::channel(8);
    let third = feed.subscribe(&core.state.store.lock(), third_tx, "h1".into())?;
    third.watch(true);
    feed.flush_sidebar();
    assert!(
        frames(&mut third_rx)?.is_empty(),
        "changes pending when the last transport left went with it"
    );
    Ok(())
}

#[tokio::test]
async fn a_phone_that_starts_watching_hears_the_sync_head_then_sidebar_batches() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = thread(&core, "Visible")?;
    let feed = Arc::new(Feed::new());
    let runner = tokio::spawn(feed.clone().run(core.clone()));
    let (first_tx, mut first_rx) = mpsc::channel(64);
    let first = feed.subscribe(&core.state.store.lock(), first_tx, "h1".into())?;
    first.watch(true);

    let head = next(&mut first_rx).await?;
    assert_eq!(head["event"], "river-pilot-sync", "{head}");
    assert!(head["payload"]["head"].is_i64(), "{head}");
    assert!(head["payload"]["generation"].is_string(), "{head}");

    feed.forward_sidebar(
        "river-pilot-event",
        &json!({"kind": "status", "threadId": id, "status": "running"}),
    );
    let batch = loop {
        let frame = next(&mut first_rx).await?;
        if frame["event"] == "river-pilot-event" {
            break frame;
        }
    };
    assert_eq!(batch["payload"]["sidebar"][0]["id"], json!(id));

    runner.abort();
    Ok(())
}

/// With the clock paused, a timer that would fire later fires only when
/// nothing else can run: a frame that arrives before `SOON` came without
/// waiting for the feed's next tick.
#[tokio::test(start_paused = true)]
async fn a_transport_that_joins_a_busy_feed_hears_the_head_at_once() -> Result<()> {
    const SOON: Duration = Duration::from_millis(100);
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let feed = Arc::new(Feed::new());
    let runner = tokio::spawn(feed.clone().run(core.clone()));
    let (first_tx, mut first_rx) = mpsc::channel(64);
    let first = feed.subscribe(&core.state.store.lock(), first_tx, "h1".into())?;
    first.watch(true);
    let head = timeout(SOON, next(&mut first_rx))
        .await
        .context("the first transport to watch hears the head at once")??;
    assert_eq!(head["event"], "river-pilot-sync", "{head}");
    // Past the feed's first ticks, so the next is a whole interval away.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(frames(&mut first_rx)?.is_empty(), "the head has not moved");

    let (second_tx, mut second_rx) = mpsc::channel(64);
    let second = feed.subscribe(&core.state.store.lock(), second_tx, "h1".into())?;
    second.watch(true);
    let again = timeout(SOON, next(&mut second_rx))
        .await
        .context("a transport that joins hears the head before the next tick")??;
    assert_eq!(
        again["payload"], head["payload"],
        "the head that has not moved"
    );

    second.watch(false);
    first.watch(false);
    tokio::time::sleep(Duration::from_secs(5)).await;
    while first_rx.try_recv().is_ok() {}
    first.watch(true);
    let resumed = timeout(SOON, next(&mut first_rx))
        .await
        .context("a feed nobody watched hears the head as soon as one watches again")??;
    assert_eq!(resumed["event"], "river-pilot-sync", "{resumed}");
    runner.abort();
    Ok(())
}

#[tokio::test]
async fn sidebar_updates_attach_remembered_host_names_and_omit_raw_host_ids() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let feed = Arc::new(Feed::new());
    let (tx, mut rx) = mpsc::channel(16);
    let sub = feed.subscribe(&core.state.store.lock(), tx, "h1".into())?;
    sub.watch(true);

    feed.remember_host_name("peer-1", "dev-vm");
    feed.remember_host_name("peer-2", "peer-2");
    feed.forward_sidebar(
        "river-pilot-event",
        &json!({"kind": "thread", "threadId": "t1", "thread": {"id": "t1", "host": "peer-1", "placement": "active", "title": "Named"}}),
    );
    feed.forward_sidebar(
        "river-pilot-event",
        &json!({"kind": "thread", "threadId": "t2", "thread": {"id": "t2", "host": "peer-2", "placement": "active", "title": "Raw"}}),
    );
    feed.flush_sidebar();
    let sent = frames(&mut rx)?;
    assert_eq!(sent.len(), 1);
    let rows = sent[0]["payload"]["sidebar"]
        .as_array()
        .context("sidebar rows")?;
    let by_id: std::collections::HashMap<&str, &Value> = rows
        .iter()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    assert_eq!(by_id["t1"]["thread"]["hostName"], json!("dev-vm"));
    assert!(by_id["t2"]["thread"].get("hostName").is_none());
    Ok(())
}
