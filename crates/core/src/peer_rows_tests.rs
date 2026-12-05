use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::{
    app::Core,
    link::{Lane, PULL, SNAPSHOT_SINCE},
    peer_rows::answer,
    peers_tests::{Pair, link_up, linked},
    projector::backfill,
    projector_tests::{caught_up, thread},
    session::Request,
    turn_rows_tests::write,
};

fn keys(reply: &Value) -> Vec<String> {
    reply["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["key"].as_str().map(str::to_owned))
        .collect()
}

/// An owner thread of three prompts and replies, its turns folded.
fn talked(pair: &Pair) -> Result<String> {
    let after = backfill(&pair.owner)?;
    let id = thread(&pair.owner, "Painted from its turns")?;
    for turn in 0..3 {
        write(
            &pair.owner,
            &id,
            &format!("u{turn}"),
            "user",
            json!({"text": format!("ask {turn}")}),
        )?;
        write(
            &pair.owner,
            &id,
            &format!("a{turn}"),
            "assistant",
            json!({"text": format!("answer {turn}")}),
        )?;
    }
    caught_up(&pair.owner, after)?;
    Ok(id)
}

/// The host that owns `id`, as the hub holds it.
fn reply_host(hub: &Core, id: &str) -> String {
    hub.state
        .store
        .lock()
        .thread(id)
        .map(|thread| thread.host)
        .unwrap_or_default()
}

fn read(id: &str) -> Value {
    json!({"threadId": id, "limitRows": 20})
}

/// The hub's own `pull turns` of the owner's thread, until its cache holds
/// all of it: a pass reads each thread's newest row before the rest.
async fn held(hub: &Core, id: &str) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let reply = answer(hub, "turns", read(id)).await?;
        if reply["held"] == true && reply["before"].is_null() {
            crate::peer_rows::quiet(hub, &reply_host(hub, id)).await?;
            return Ok(reply);
        }
        ensure!(
            Instant::now() < deadline,
            "the hub never held the thread's turns: {reply}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A hub fills its cache of a peer's turns after the catch-up, and then
/// answers a window's `pull turns` of that peer's thread from the cache,
/// with the owner offline, as the owner itself would.
#[tokio::test]
async fn a_peer_threads_turns_are_read_from_the_hubs_cache_with_its_owner_offline() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    link_up(&pair).await?;
    let owners = answer(&pair.owner, "turns", read(&id)).await?;
    assert_eq!(
        keys(&owners).len(),
        3,
        "a turn starts at each prompt: {owners}"
    );
    held(&pair.hub, &id).await?;
    let pulled = pair
        .link
        .asked
        .lock()
        .iter()
        .filter(|(name, _)| *name == "pull")
        .count();
    ensure!(pulled > 0, "the hub filled its cache by pull");

    pair.link.offline.store(true, Ordering::Relaxed);
    let reply = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(reply["held"], true);
    assert_eq!(reply["ownerOnline"], false);
    assert_eq!(
        keys(&reply),
        keys(&owners),
        "the cache answers what the owner does"
    );
    assert_eq!(reply["entries"][0]["row"], owners["entries"][0]["row"]);
    assert_eq!(
        reply["before"],
        Value::Null,
        "the cache holds the thread from its start"
    );
    stamped_at_as_of(&reply);
    Ok(())
}

/// No entry of a page is stamped older than the seq the page is current
/// to, so a cache that reads it from there keeps its rows.
fn stamped_at_as_of(reply: &Value) {
    let as_of = reply["asOf"].as_i64().expect("a page names its asOf");
    for entry in reply["entries"].as_array().into_iter().flatten() {
        assert!(
            entry["seq"].as_i64() >= Some(as_of),
            "{entry} is older than {as_of}"
        );
    }
}

/// A row read again after the cache's cursor moved past it is stamped
/// with the newer cursor, not the seq it was first read at.
#[tokio::test]
async fn a_cached_row_is_stamped_with_the_cursor_it_is_current_to() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    link_up(&pair).await?;
    let first = held(&pair.hub, &id).await?;
    let after = backfill(&pair.owner)?;
    let other = thread(&pair.owner, "Moves the log on")?;
    write(&pair.owner, &other, "u0", "user", json!({"text": "later"}))?;
    caught_up(&pair.owner, after)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let later = loop {
        let reply = answer(&pair.hub, "turns", read(&id)).await?;
        if reply["held"] == true && reply["asOf"].as_i64() > first["asOf"].as_i64() {
            break reply;
        }
        ensure!(
            Instant::now() < deadline,
            "the cache cursor never moved: {reply}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(keys(&later), keys(&first));
    stamped_at_as_of(&later);
    Ok(())
}

/// An owner rolled back to a build without `pull` is no longer read from
/// the cache while it is online; offline, the cache still answers.
#[tokio::test]
async fn an_owner_that_stopped_answering_pull_is_not_read_from_the_cache() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    link_up(&pair).await?;
    held(&pair.hub, &id).await?;
    *pair.link.capabilities.lock() = vec![SNAPSHOT_SINCE];
    let online = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(online["held"], false, "{online}");
    assert_eq!(online["entries"], json!([]));
    pair.link.offline.store(true, Ordering::Relaxed);
    let offline = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(offline["held"], true, "{offline}");
    Ok(())
}

/// A peer thread deleted on the hub is never read from the cache, and the
/// next pass drops its rows.
#[tokio::test]
async fn a_deleted_peer_thread_is_not_served_and_leaves_the_cache() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    link_up(&pair).await?;
    held(&pair.hub, &id).await?;
    pair.hub.state.store.lock().conn.execute(
        "UPDATE threads SET body=json_set(body,'$.deleted',json('true')) WHERE id=?1",
        [&id],
    )?;
    pair.link.offline.store(true, Ordering::Relaxed);
    let refused = answer(&pair.hub, "turns", read(&id)).await;
    assert!(refused.is_err(), "a deleted thread was served: {refused:?}");

    pair.link.offline.store(false, Ordering::Relaxed);
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    crate::peer_rows::pull(&pair.hub, &peer);
    let file = pair
        .hub
        .state
        .root
        .join("peers")
        .join(format!("{}.sqlite", pair.host));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let rows: i64 = rusqlite::Connection::open(&file)?.query_row(
            "SELECT count(*) FROM rows WHERE thread=?1",
            [&id],
            |row| row.get(0),
        )?;
        if rows == 0 {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "the deleted thread's {rows} rows stayed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A cache no pass keeps current, because the owner now dials the hub, is
/// not read while the owner is online: its newer turns come from the owner.
#[tokio::test]
async fn a_cache_of_an_owner_that_now_dials_in_is_not_read_while_it_is_online() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    link_up(&pair).await?;
    let cached = held(&pair.hub, &id).await?;
    pair.link.inbound.store(true, Ordering::Relaxed);
    let after = backfill(&pair.owner)?;
    write(
        &pair.owner,
        &id,
        "u9",
        "user",
        json!({"text": "asked later"}),
    )?;
    caught_up(&pair.owner, after)?;
    let online = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(online["held"], false, "{online}");
    assert_eq!(keys(&online).len(), keys(&cached).len() + 1, "{online}");
    Ok(())
}

/// An owner that reconnects on a build without `pull` while a pass runs
/// is sent no further page: the capability is checked before each one.
#[tokio::test]
async fn a_pass_stops_when_its_owner_stops_answering_pull() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    talked(&pair)?;
    let owner = Arc::downgrade(&pair.link);
    let pulls = Arc::new(AtomicUsize::new(0));
    let counted = pulls.clone();
    *pair.link.before.lock() = Some(Box::new(move |request| {
        if request.name() == "pull" && counted.fetch_add(1, Ordering::Relaxed) == 0 {
            let owner = owner.upgrade().expect("the owner outlives its link");
            *owner.capabilities.lock() = vec![SNAPSHOT_SINCE];
        }
        Ok(())
    }));
    link_up(&pair).await?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while pulls.load(Ordering::Relaxed) == 0 {
        ensure!(Instant::now() < deadline, "the hub never pulled");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        pulls.load(Ordering::Relaxed),
        1,
        "a page went to an owner without pull"
    );
    Ok(())
}

/// An owner that rolls back while a pass waits to start is sent nothing.
#[tokio::test]
async fn a_queued_pass_sends_nothing_to_an_owner_that_rolled_back() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE])?;
    talked(&pair)?;
    link_up(&pair).await?;
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    *pair.link.capabilities.lock() = vec![SNAPSHOT_SINCE, PULL];
    crate::peer_rows::pull(&pair.hub, &peer);
    *pair.link.capabilities.lock() = vec![SNAPSHOT_SINCE];
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        pair.link
            .asked
            .lock()
            .iter()
            .all(|(name, _)| *name != "pull"),
        "{:?}",
        pair.link.asked.lock()
    );
    Ok(())
}

/// A cache whose last pass failed, as when only the data connection
/// dropped, is not read while the owner answers on control: the page comes
/// from the owner until a pass runs to its end again.
#[tokio::test]
async fn a_cache_whose_fill_failed_is_not_read_while_its_owner_answers() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    link_up(&pair).await?;
    held(&pair.hub, &id).await?;
    let data_down = Arc::new(AtomicBool::new(true));
    let down = data_down.clone();
    *pair.link.before.lock() = Some(Box::new(move |request| match request {
        Request::Pull { bulk: true, .. } if down.load(Ordering::Relaxed) => {
            anyhow::bail!("{}the data connection is down", crate::link::LINK_ERROR)
        }
        _ => Ok(()),
    }));
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    crate::peer_rows::pull(&pair.hub, &peer);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let reply = answer(&pair.hub, "turns", read(&id)).await?;
        if reply["held"] == false {
            assert_eq!(keys(&reply).len(), 3, "{reply}");
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "the failed pass left the cache read: {reply}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    data_down.store(false, Ordering::Relaxed);
    held(&pair.hub, &id).await?;
    Ok(())
}

/// A sync that stopped between its pages may leave part of a fold held,
/// so the cache is not read, with its owner offline or after a restart,
/// until a sync runs to its last page.
#[tokio::test]
async fn a_cache_a_sync_left_between_pages_is_not_read() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    let after = backfill(&pair.owner)?;
    let long = thread(&pair.owner, "Long enough to span pages")?;
    for index in 0..18 {
        let text = format!(
            "{index} {}",
            "a prompt long enough to fill a row ".repeat(26)
        );
        write(
            &pair.owner,
            &long,
            &format!("u{index}"),
            "user",
            json!({"text": text}),
        )?;
    }
    caught_up(&pair.owner, after)?;
    link_up(&pair).await?;
    held(&pair.hub, &id).await?;
    let first = answer(&pair.hub, "turns", read(&long)).await?;
    assert_eq!(first["held"], true, "{first}");
    ensure!(
        !first["before"].is_null(),
        "the long thread spans more than a page"
    );
    pair.owner.state.store.lock().conn.execute(
        "UPDATE items SET seq=seq+1000000 WHERE thread_id=?1",
        [&long],
    )?;
    crate::turn_rows::catch_up(&pair.owner, &long)?;
    let pages = Arc::new(AtomicUsize::new(0));
    let counted = pages.clone();
    *pair.link.before.lock() = Some(Box::new(move |request| match request {
        Request::Pull { bulk: true, .. } if counted.fetch_add(1, Ordering::Relaxed) > 0 => {
            anyhow::bail!("{}the data connection dropped", crate::link::LINK_ERROR)
        }
        _ => Ok(()),
    }));
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    crate::peer_rows::pull(&pair.hub, &peer);
    let deadline = Instant::now() + Duration::from_secs(10);
    while pages.load(Ordering::Relaxed) < 2 {
        ensure!(
            Instant::now() < deadline,
            "the pass never asked a second page"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    crate::peer_rows::quiet(&pair.hub, &pair.host).await?;
    pair.link.offline.store(true, Ordering::Relaxed);
    let offline = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(offline["held"], false, "{offline}");
    crate::peer_rows::close_all(&pair.hub);
    let reopened = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(
        reopened["held"], false,
        "a restart keeps the mark: {reopened}"
    );

    pair.link.offline.store(false, Ordering::Relaxed);
    *pair.link.before.lock() = None;
    held(&pair.hub, &id).await?;
    Ok(())
}

/// A turns page read after a refold can hold a row that replaced a cached
/// one; until the sync after it runs to its last page the cache is not
/// read, with its owner offline or after a restart, and that sync heals it.
#[tokio::test]
async fn a_cache_paged_across_a_refold_is_not_read_until_a_sync_follows() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    talked(&pair)?;
    let after = backfill(&pair.owner)?;
    let long = thread(&pair.owner, "Paged across a refold")?;
    for index in 0..8 {
        write(
            &pair.owner,
            &long,
            &format!("u{index}"),
            "user",
            json!({"text": format!("prompt {index}")}),
        )?;
    }
    caught_up(&pair.owner, after)?;
    let refolded = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let (owner, thread_id) = (pair.owner.clone(), long.clone());
    let (refolding, dropping) = (refolded.clone(), dropped.clone());
    *pair.link.before.lock() = Some(Box::new(move |request| {
        let Request::Pull {
            args, bulk: true, ..
        } = request
        else {
            return Ok(());
        };
        if refolding.load(Ordering::Relaxed) {
            dropping.store(true, Ordering::Relaxed);
            anyhow::bail!("{}the data connection dropped", crate::link::LINK_ERROR);
        }
        if args["threadId"] == json!(thread_id) && !args["before"].is_null() {
            owner.state.store.lock().conn.execute(
                "UPDATE items SET seq=seq+1000000 WHERE thread_id=?1",
                [&thread_id],
            )?;
            crate::turn_rows::catch_up(&owner, &thread_id)?;
            refolding.store(true, Ordering::Relaxed);
        }
        Ok(())
    }));
    link_up(&pair).await?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !dropped.load(Ordering::Relaxed) {
        ensure!(
            Instant::now() < deadline,
            "the pass never asked past the refolded page"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    crate::peer_rows::quiet(&pair.hub, &pair.host).await?;
    pair.link.offline.store(true, Ordering::Relaxed);
    let offline = answer(&pair.hub, "turns", read(&long)).await?;
    assert_eq!(offline["held"], false, "{offline}");
    crate::peer_rows::close_all(&pair.hub);
    let reopened = answer(&pair.hub, "turns", read(&long)).await?;
    assert_eq!(
        reopened["held"], false,
        "a restart keeps the mark: {reopened}"
    );

    pair.link.offline.store(false, Ordering::Relaxed);
    *pair.link.before.lock() = None;
    let healed = held(&pair.hub, &long).await?;
    let owned: Vec<String> = pair
        .owner
        .state
        .store
        .lock()
        .conn
        .prepare("SELECT CAST(json_array(thread_id,seq) AS TEXT) FROM turns WHERE thread_id=?1 ORDER BY seq DESC")?
        .query_map([&long], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        keys(&healed),
        owned,
        "the sync after the pages heals the cache"
    );
    Ok(())
}

/// An owner that does not run `pull` is never sent one: a read of its
/// thread says the cache holds nothing, and the window keeps today's path.
#[tokio::test]
async fn an_owner_without_pull_is_never_pulled_from() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let id = talked(&pair)?;
    link_up(&pair).await?;
    let reply = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(reply["held"], false);
    assert_eq!(reply["entries"], json!([]));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        pair.link
            .asked
            .lock()
            .iter()
            .all(|(name, _)| *name != "pull"),
        "{:?}",
        pair.link.asked.lock()
    );
    Ok(())
}

/// A thread the cache does not hold yet is read from its owner at once.
#[tokio::test]
async fn a_thread_the_cache_lacks_is_read_from_its_owner() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    let id = talked(&pair)?;
    *pair.link.before.lock() = Some(Box::new(|request| match request {
        Request::Pull { bulk: true, .. } => anyhow::bail!("this owner serves no fill"),
        _ => Ok(()),
    }));
    link_up(&pair).await?;
    let first = answer(&pair.hub, "turns", read(&id)).await?;
    assert_eq!(first["held"], false, "{first}");
    assert_eq!(keys(&first).len(), 3, "{first}");
    assert_eq!(first["ownerOnline"], true);
    Ok(())
}

/// Arguments of the wrong shape are refused or read as defaults, never
/// indexed into, and a call `pull` does not carry is refused.
#[tokio::test]
async fn a_pull_with_arguments_of_the_wrong_shape_is_answered() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, PULL])?;
    backfill(&pair.hub)?;
    for args in [json!([]), json!(3), json!("turns")] {
        let refused = answer(&pair.hub, "turns", args.clone()).await;
        assert!(refused.is_err(), "turns {args}: {refused:?}");
        for call in ["sync", "directory"] {
            drop(answer(&pair.hub, call, args.clone()).await);
        }
        assert!(answer(&pair.hub, "items", args).await.is_err());
    }
    Ok(())
}

/// A window's page of turns travels on control, ahead of a transcript
/// page; a hub's fill and the other calls travel on data.
#[test]
fn a_readers_turns_page_travels_on_control() {
    let pull = |call: &str, bulk| Request::Pull {
        call: call.to_owned(),
        args: json!({}),
        bulk,
    };
    assert_eq!(pull("turns", false).lane(), Lane::Control);
    assert_eq!(pull("turns", true).lane(), Lane::Data);
    assert_eq!(pull("sync", false).lane(), Lane::Data);
    assert_eq!(pull("directory", true).lane(), Lane::Data);
    assert_eq!(pull("turns", false).requires(), Some(PULL));
    assert!(pull("sync", true).replay_safe());
}
