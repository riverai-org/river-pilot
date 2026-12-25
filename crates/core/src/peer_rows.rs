//! A hub's copy of each peer's `directory` and `turns` rows, in a
//! `river-pilot-sync` cache file of its own per peer (`peers/<host>.sqlite` in the
//! data directory), so a window paints a peer's thread from its turns with
//! no trip to the owner. The rows cannot live in this host's own
//! `directory` and `turns` tables: those are logged to this host's clients,
//! and a start deletes every `turns` row of a thread it does not own.
//!
//! A `river_pilot_sync::Client` decides each call and `Request::Pull` carries it
//! to the owner, one page in flight per peer, on the data connection. A
//! pass runs after each catch-up of a peer (`peers::sync`), when a window
//! reads a peer thread's turns, and, from a peer whose log this daemon
//! tails (`peers::tails`), after each pass its `peers::PEER_HEAD` notices
//! start. Thread rows and items still arrive as they did before this cache.
#![expect(
    clippy::disallowed_methods,
    reason = "it changes the disk outside the reset paths; the spawn types stay refused (clippy::disallowed_types)"
)]

use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use river_pilot_sync::{
    cache::Cache,
    client::{Client, Policy},
    wire::Call,
};
use serde_json::{Value, json, value::RawValue};
use tracing::{debug, warn};

use crate::{
    app::Core,
    link,
    log::{Entry, Seq},
    peers::Peer,
    session::Request,
    sync::TurnsArgs,
};

/// The bytes of rows one peer's cache keeps.
pub const BUDGET: i64 = 64 << 20;
/// The turns kept per thread.
const WINDOW: i64 = 20;
/// The bytes of one reply, so a page holds the data connection no longer
/// than one 16 KiB frame.
pub const PAGE: usize = 16 * 1024;
/// The most calls one pass makes.
const CALLS: usize = 4096;

/// Every peer's cache, opened on first use.
#[derive(Default)]
pub struct Caches {
    open: Mutex<HashMap<String, Arc<Rows>>>,
    /// Held while a file is opened, so one file is opened once.
    opening: tokio::sync::Mutex<()>,
}

pub struct Rows {
    state: Mutex<State>,
    /// Held by the pass under way, so one peer has one call in flight.
    pass: tokio::sync::Mutex<()>,
    /// A pass waits to start: another asked for meanwhile would read the
    /// same changes, so none is.
    waiting: std::sync::atomic::AtomicBool,
}

/// The cache and what a reader may trust of it, changed together.
struct State {
    client: Client,
    /// The last pass ran to its end: the cache is as current as the owner
    /// was then. A pass that failed or stopped, as when the data connection
    /// dropped or reached a build without `pull`, clears it.
    fresh: bool,
}

/// `host`'s cache, opened on a blocking thread the first time.
async fn rows(core: &Core, host: &str) -> Result<Arc<Rows>> {
    let caches = &core.state.peers.rows;
    if let Some(rows) = caches.open.lock().get(host) {
        return Ok(rows.clone());
    }
    let _opening = caches.opening.lock().await;
    if let Some(rows) = caches.open.lock().get(host) {
        return Ok(rows.clone());
    }
    ensure!(
        !host.is_empty() && !host.starts_with('.') && !host.contains(['/', '\\']),
        "a peer named {host:?} cannot name a cache file"
    );
    let (dir, name) = (core.state.root.join("peers"), host.to_owned());
    let cache = tokio::task::spawn_blocking(move || {
        fs_err::create_dir_all(&dir)?;
        Cache::open(&dir.join(format!("{name}.sqlite")), &name, BUDGET, WINDOW)
    })
    .await
    .context("joining a peer rows cache open")??;
    let policy = Policy {
        wanted: crate::sync::WANT as i64,
        first_page: PAGE,
        page: PAGE,
    };
    let opened = Arc::new(Rows {
        state: Mutex::new(State {
            client: Client::new(cache, policy),
            fresh: false,
        }),
        pass: tokio::sync::Mutex::new(()),
        waiting: std::sync::atomic::AtomicBool::new(false),
    });
    caches.open.lock().insert(host.to_owned(), opened.clone());
    Ok(opened)
}

/// Waits until no pass of `host`'s cache runs or is about to.
#[cfg(test)]
pub(crate) async fn quiet(core: &Core, host: &str) -> Result<()> {
    let rows = rows(core, host).await?;
    loop {
        let free = rows.pass.try_lock().is_ok();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if free && rows.pass.try_lock().is_ok() {
            return Ok(());
        }
    }
}

/// Forgets every opened cache, as a restart does.
#[cfg(test)]
pub(crate) fn close_all(core: &Core) {
    core.state.peers.rows.open.lock().clear();
}

async fn with<T: Send + 'static>(
    rows: &Arc<Rows>,
    run: impl FnOnce(&mut State) -> Result<T> + Send + 'static,
) -> Result<T> {
    let rows = rows.clone();
    tokio::task::spawn_blocking(move || run(&mut rows.state.lock()))
        .await
        .context("joining a peer rows cache write")?
}

/// Whether passes keep this daemon's cache of `peer` current: the peer
/// answers `pull`, over a link this daemon dialed.
fn refreshes(peer: &Peer) -> bool {
    // a link the peer dialed carries every call on its control connection
    peer.runs(link::PULL) && peer.session.silent_for().is_none()
}

/// Starts a pass that brings `peer`'s rows in this daemon's cache current,
/// when the cache `refreshes`.
pub fn pull(core: &Core, peer: &Arc<Peer>) {
    if !refreshes(peer) {
        return;
    }
    let (core, host) = (core.clone(), peer.host.clone());
    core.runtime().clone().spawn(async move {
        let rows = match rows(&core, &host).await {
            Ok(rows) => rows,
            Err(error) => {
                warn!(%host, error = %format!("{error:#}"), "opening a peer's turn rows");
                return;
            }
        };
        if let Err(error) = pass(&core, &host, &rows).await {
            warn!(%host, error = %format!("{error:#}"), "pulling a peer's turn rows");
        }
    });
}

/// The peer listed under `host` now, while the cache `refreshes` from it:
/// a peer that reconnected on a build without `pull` is sent none.
fn current(core: &Core, host: &str) -> Option<Arc<Peer>> {
    core.state.peers.get(host).filter(|peer| refreshes(peer))
}

/// Brings the cache current, and records whether it ran to its end
/// before the next pass may start.
async fn pass(core: &Core, host: &str, rows: &Arc<Rows>) -> Result<()> {
    rows.state.lock().client.behind();
    if rows.waiting.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return Ok(());
    }
    let _one = rows.pass.lock().await;
    rows.waiting
        .store(false, std::sync::atomic::Ordering::Release);
    let ended = run(core, host, rows).await;
    let completed = matches!(ended, Ok(true));
    with(rows, move |state| {
        state.fresh = completed;
        Ok(())
    })
    .await?;
    ended.map(drop)
}

/// One pass; whether it ran to its end.
async fn run(core: &Core, host: &str, rows: &Arc<Rows>) -> Result<bool> {
    let started = std::time::Instant::now();
    let held = with(rows, |state| state.client.cache.wanted()).await?;
    let deleted: Vec<String> = {
        let reader = core.state.reader.lock();
        held.into_iter()
            .map(|wanted| wanted.id)
            .filter(|id| matches!(reader.find_thread(id), Ok(Some(thread)) if thread.deleted))
            .collect()
    };
    if !deleted.is_empty() {
        with(rows, move |state| {
            let write = state.client.cache.write()?;
            for thread in &deleted {
                write.forget(thread)?;
            }
            write.commit()
        })
        .await?;
    }
    let (mut calls, mut bytes) = (0, 0);
    loop {
        let call = with(rows, |state| {
            let write = state.client.cache.write()?;
            write.want_listed(crate::sync::WANT as i64)?;
            write.commit()?;
            state.client.next_call()
        })
        .await?;
        let Some(call) = call else { break };
        let Some(peer) = current(core, host) else {
            debug!(%host, "a pass stopped: the peer no longer answers pull");
            return Ok(false);
        };
        calls += 1;
        ensure!(calls <= CALLS, "a pass made {CALLS} calls and stopped");
        let request = Request::Pull {
            call: call.name().to_owned(),
            args: serde_json::to_value(&call)?,
            bulk: true,
        };
        match peer.call(request).await {
            Ok(reply) => {
                let text = reply.to_string();
                bytes += text.len();
                with(rows, move |state| {
                    // a page read at its own `asOf` can hold a row a later fold replaced; the sync after it settles that
                    if matches!(call, Call::Turns { .. } | Call::Newest { .. }) {
                        let write = state.client.cache.write()?;
                        write.partial(true)?;
                        write.commit()?;
                        state.client.behind();
                    }
                    state.client.reply(&call, &text)
                })
                .await?;
            }
            Err(error)
                if matches!(
                    call,
                    Call::Turns { .. } | Call::Newest { .. } | Call::Body { .. }
                ) && !format!("{error:#}").starts_with(link::LINK_ERROR) =>
            {
                debug!(host = %peer.host, error = %format!("{error:#}"), "a peer refused a turns page");
                with(rows, move |state| state.client.refused(&call)).await?;
            }
            Err(error) => return Err(error),
        }
    }
    debug!(%host, calls, bytes, ms = started.elapsed().as_millis(), "peer rows pulled");
    Ok(true)
}

/// Answers `Request::Pull`: this host's own `directory`, `sync` and
/// `turns`, and a `turns` page of a peer's thread from that peer's cache.
pub async fn answer(core: &Core, call: &str, mut args: Value) -> Result<Value> {
    if call != "turns" {
        return crate::sync::answer(core, call, args).await;
    }
    ensure!(
        args.is_object(),
        "a turns call's args are an object, not {args}"
    );
    let limit = args["limitBytes"]
        .as_u64()
        .map_or(PAGE, |asked| (asked as usize).min(PAGE));
    args["limitBytes"] = json!(limit);
    let parsed: TurnsArgs = serde_json::from_value(args.clone())?;
    let owner = match &parsed.thread_id {
        Some(thread) => {
            let reader = core.state.reader.lock();
            reader
                .find_thread(thread)?
                .filter(|found| !found.deleted && found.host != reader.host)
                .map(|found| found.host)
        }
        None => None,
    };
    match owner {
        Some(host) => peer_turns(core, &host, parsed, args).await,
        None => crate::sync::answer(core, call, args).await,
    }
}

/// A page of a peer's thread: from the cache when it holds the page, else
/// from the owner. Either way the thread is kept current from then on.
async fn peer_turns(core: &Core, host: &str, parsed: TurnsArgs, args: Value) -> Result<Value> {
    let Some(thread) = parsed.thread_id else {
        bail!("a peer's turns are read one thread at a time");
    };
    ensure!(
        !parsed.full,
        "{host}'s thread {thread}: whole turns are read from the thread's own host, not from this host's copy of its rows"
    );
    let rows = rows(core, host).await?;
    let now = chrono::Utc::now().timestamp_millis();
    let (before, limit_rows) = (parsed.before, parsed.limit_rows.unwrap_or(usize::MAX));
    let limit = parsed.limit_bytes.unwrap_or(PAGE);
    let (held, meta, fresh) = with(&rows, move |state| {
        state.client.open(&thread, now)?;
        let meta = state.client.cache.meta()?;
        // a sync stopped between pages may hold part of a fold, which the next sync completes
        let held = match meta.partial {
            true => None,
            false => state
                .client
                .cache
                .turns_page(&thread, before, limit_rows, limit)?,
        };
        Ok((held, meta, state.fresh))
    })
    .await?;
    let peer = core.state.peers.get(host);
    let online = peer.as_ref().is_some_and(|peer| peer.session.connected());
    let pulls = peer.as_ref().is_some_and(|peer| peer.runs(link::PULL));
    let current = fresh && peer.as_ref().is_some_and(|peer| refreshes(peer));
    if let Some(peer) = &peer {
        pull(core, peer);
    }
    if let Some(held) = held.filter(|_| current || !online) {
        let cursor = meta.cursor.unwrap_or_default();
        let entries = held
            .entries
            .into_iter()
            .map(|(key, seq, body)| {
                Ok(Entry {
                    seq: Seq(seq.max(cursor)),
                    tbl: crate::turn_rows::TABLE.to_owned(),
                    key,
                    thread: None,
                    row: Some(RawValue::from_string(body)?),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        return Ok(json!({
            "entries": entries,
            "asOf": meta.cursor,
            "generation": meta.generation,
            "before": held.before,
            "rest": [],
            "held": true,
            "ownerOnline": online,
        }));
    }
    let Some(peer) = peer.filter(|_| pulls && online) else {
        return Ok(json!({
            "entries": [],
            "asOf": meta.cursor,
            "generation": meta.generation,
            "before": null,
            "rest": [],
            "held": false,
            "ownerOnline": online,
        }));
    };
    let mut reply = peer
        .call(Request::Pull {
            call: "turns".to_owned(),
            args,
            bulk: false,
        })
        .await?;
    reply["held"] = json!(false);
    reply["ownerOnline"] = json!(true);
    Ok(reply)
}
