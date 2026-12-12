//! The stream every connected phone is sent, whichever way it reached this
//! host: interface events cut for a phone (`remote_control::for_phone`),
//! batches of sidebar changes, and `river-pilot-sync` heads. A transport
//! subscribes with the queue its outbound frames go through, so an event
//! keeps its place among the call answers that queue also carries. The
//! feed encodes each event once and queues it to every subscriber with a
//! phone watching. A subscriber whose queue is full, or every subscriber
//! when the sync head cannot be read, is told to drop its phones so they
//! resync.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use parking_lot::Mutex;
use river_pilot_relay_protocol::{FORWARDED_EVENTS, HostInfo, RelayToClient};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, MissedTickBehavior, interval, interval_at},
};
use tracing::warn;

use crate::{
    app::Core,
    model::Placement,
    remote_control::{SidebarChanges, for_phone, phone_repo_urls, sidebar_host_names},
    store::Store,
    store_lock::TimedMutex,
};

const SIDEBAR_FLUSH: Duration = Duration::from_millis(250);
/// How often the feed looks for a newer `sync` head to announce.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(1);
/// How often the head is announced again although it has not moved, so a
/// phone that missed one, or joined since, learns it.
const REPEAT_HEAD_EVERY: Duration = Duration::from_secs(20);

/// An `event` frame with its payload already encoded: a phone's
/// `RelayToClient::Event`.
#[derive(Serialize)]
struct EventFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    host: &'a str,
    event: &'a str,
    payload: &'a RawValue,
}

/// State for a direct phone transport that also proxies connected personal
/// linked peers (`RelayToClient::Hosts` updates and peer-tagged live events).
struct ProxyState {
    own: HostInfo,
    last_hosts: Mutex<Vec<HostInfo>>,
}

/// One transport's end of the feed.
struct Sink {
    tx: mpsc::Sender<String>,
    /// The host id each own-host event frame names.
    host: String,
    /// Present on direct phone sessions (`phone_endpoint`, `phone_server`) that
    /// advertise and proxy personal linked peers; `None` for single-host
    /// callers such as `Feed::subscribe`.
    proxy: Option<ProxyState>,
    /// Whether a phone is watching through this transport; events reach
    /// only a sink that has one.
    watching: AtomicBool,
    overflow: Notify,
}

impl Sink {
    fn queue(&self, event: &str, payload: &RawValue) {
        self.queue_for_host(&self.host, event, payload);
    }

    fn queue_for_host(&self, host: &str, event: &str, payload: &RawValue) {
        let frame = EventFrame {
            kind: "event",
            host,
            event,
            payload,
        };
        match serde_json::to_string(&frame) {
            Ok(text) => {
                if self.tx.try_send(text).is_err() {
                    self.overflow.notify_one();
                }
            }
            Err(error) => warn!(event, %error, "encoding a forwarded event"),
        }
    }

    fn queue_hosts(&self, core: &Core) {
        let Some(proxy) = &self.proxy else {
            return;
        };
        // Hold `last_hosts` while computing and queuing so racing
        // `river-pilot-hosts` events cannot enqueue an older host list last.
        let mut last = proxy.last_hosts.lock();
        let hosts = crate::remote_control::advertised_hosts(core, &proxy.own);
        if *last == hosts {
            return;
        }
        let frame = RelayToClient::Hosts {
            hosts: hosts.clone(),
        };
        match serde_json::to_string(&frame) {
            Ok(text) => {
                *last = hosts;
                if self.tx.try_send(text).is_err() {
                    self.overflow.notify_one();
                }
            }
            Err(error) => warn!(%error, "encoding a hosts update for a phone"),
        }
    }
}

pub struct Feed {
    sinks: Mutex<HashMap<u64, Arc<Sink>>>,
    /// The sidebar changes not yet sent, while any transport subscribes.
    sidebar: TimedMutex<Option<SidebarChanges>>,
    next: AtomicU64,
    /// A sink started watching: the feed's timers start, and its next
    /// head goes out even if the head has not moved.
    wake: Notify,
    repeat_head: AtomicBool,
    running: AtomicBool,
}

/// A transport's place on the feed; dropping it leaves.
pub struct Subscription {
    feed: Arc<Feed>,
    id: u64,
    sink: Arc<Sink>,
}

impl Subscription {
    /// Sets whether a phone watches through this transport.
    pub fn watch(&self, watching: bool) {
        let was = self.sink.watching.swap(watching, Ordering::Relaxed);
        if watching && !was {
            self.feed.repeat_head.store(true, Ordering::Relaxed);
            self.feed.wake.notify_one();
        }
    }

    /// Re-checks `advertised_hosts` after starting to watch and queues a
    /// `RelayToClient::Hosts` update if linked peers changed since the initial
    /// snapshot.
    pub(crate) fn sync_hosts(&self, core: &Core) {
        if self.sink.watching.load(Ordering::Relaxed) {
            self.sink.queue_hosts(core);
        }
    }

    /// Resolves once this transport fell behind: its queue was full when
    /// an event came, or the sync head could not be read. Its phones must
    /// reconnect and resync.
    pub async fn overflowed(&self) {
        self.sink.overflow.notified().await;
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut sinks = self.feed.sinks.lock();
        sinks.remove(&self.id);
        if sinks.is_empty() {
            *self.feed.sidebar.lock() = None;
        }
    }
}

/// The event that tells a phone to call `needs` again; it carries nothing.
pub const NEEDS_CHANGED: &str = "river-pilot-needs-changed";

impl Feed {
    pub(crate) fn new() -> Self {
        Self {
            sinks: Mutex::new(HashMap::new()),
            sidebar: TimedMutex::new(None),
            next: AtomicU64::new(0),
            wake: Notify::new(),
            repeat_head: AtomicBool::new(false),
            running: AtomicBool::new(false),
        }
    }

    pub(crate) fn claim_runner(&self) -> bool {
        !self.running.swap(true, Ordering::AcqRel)
    }

    /// Starts [`Feed::run`] on `core`'s runtime if no runner has claimed this
    /// feed yet.
    pub fn ensure_running(self: &Arc<Self>, core: &Core) {
        if self.claim_runner() {
            let feed = self.clone();
            let core_for_run = core.clone();
            core.runtime().spawn(async move {
                feed.run_claimed(core_for_run).await;
            });
        }
    }

    /// Records a peer host's display name for live sidebar updates while a
    /// phone sidebar tracker is active.
    pub(crate) fn remember_host_name(&self, host: &str, name: &str) {
        if let Some(changes) = self.sidebar.lock().as_mut() {
            changes.set_host_name(host, name);
        }
    }

    /// Subscribes a transport whose outbound frames go through `tx`.
    /// `host` is the host id its event frames name. It
    /// starts with no phone watching.
    pub fn subscribe(
        self: &Arc<Self>,
        store: &Store,
        tx: mpsc::Sender<String>,
        host: String,
    ) -> Result<Subscription> {
        self.subscribe_inner(store, tx, host, None)
    }

    /// Subscribes a direct phone transport that advertises and proxies
    /// connected personal linked peers alongside `own`.
    pub(crate) fn subscribe_with_peers(
        self: &Arc<Self>,
        store: &Store,
        tx: mpsc::Sender<String>,
        own: HostInfo,
        initial_hosts: Vec<HostInfo>,
    ) -> Result<Subscription> {
        let host = own.id.clone();
        self.subscribe_inner(
            store,
            tx,
            host,
            Some(ProxyState {
                own,
                last_hosts: Mutex::new(initial_hosts),
            }),
        )
    }

    fn subscribe_inner(
        self: &Arc<Self>,
        store: &Store,
        tx: mpsc::Sender<String>,
        host: String,
        proxy: Option<ProxyState>,
    ) -> Result<Subscription> {
        // Read before the sidebar lock: an emit holding the store lock
        // takes it.
        let threads = store.threads()?;
        let host_names = sidebar_host_names(store)?;
        let visible = SidebarChanges::with_host_names(
            threads
                .iter()
                .filter(|thread| !thread.deleted && thread.placement != Placement::Retired)
                .map(|thread| thread.id.clone()),
            host_names.clone(),
        );
        let sink = Arc::new(Sink {
            tx,
            host,
            proxy,
            watching: AtomicBool::new(false),
            overflow: Notify::new(),
        });
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut sinks = self.sinks.lock();
        sinks.insert(id, sink.clone());
        let mut sidebar = self.sidebar.lock();
        match sidebar.as_mut() {
            Some(existing) => existing.merge_host_names(host_names),
            None => *sidebar = Some(visible),
        }
        Ok(Subscription {
            feed: self.clone(),
            id,
            sink,
        })
    }

    fn watching(&self) -> Vec<Arc<Sink>> {
        self.sinks
            .lock()
            .values()
            .filter(|sink| sink.watching.load(Ordering::Relaxed))
            .cloned()
            .collect()
    }

    fn anyone_watching(&self) -> bool {
        self.sinks
            .lock()
            .values()
            .any(|sink| sink.watching.load(Ordering::Relaxed))
    }

    /// Every sink drops its phones, which then resync.
    fn overflow_all(&self) {
        for sink in self.sinks.lock().values() {
            sink.overflow.notify_one();
        }
    }

    pub(crate) fn forward_sidebar(&self, name: &str, payload: &Value) {
        if name != "river-pilot-event"
            || !matches!(
                payload["kind"].as_str(),
                Some("thread" | "threadDeleted" | "status" | "compacting")
            )
        {
            return;
        }
        let watching = self.anyone_watching();
        if let Some(changes) = self.sidebar.lock().as_mut() {
            changes.push(payload, watching);
        }
    }

    pub(crate) fn forward(&self, name: &str, payload: &Value) {
        if FORWARDED_EVENTS.contains(&name) {
            self.send_to_phones(name, payload);
        } else if name == "river-pilot-needs-human" {
            self.send_to_phones(NEEDS_CHANGED, &json!({}));
        }
    }

    pub(crate) fn forward_repo_urls(&self, store: &Store) -> Result<()> {
        self.send_to_phones("river-pilot-repo-urls", &json!(phone_repo_urls(store)?));
        Ok(())
    }

    /// Streams an event, cut for a phone, while one is watching.
    pub(crate) fn send_to_phones(&self, name: &str, payload: &Value) {
        let sinks = self.watching();
        if sinks.is_empty() {
            return;
        }
        broadcast(&sinks, name, &for_phone(name, payload));
    }

    /// Streams a live event from a connected personal linked peer `host` to
    /// direct phone transports that proxy linked peers. Hub-merged
    /// `river-pilot-warps` updates are filtered to personal warps
    /// (`sharedHost == null`) so shared-host warps never leak into a personal
    /// peer's warp list while live warp edits still reach the phone.
    pub(crate) fn forward_for_host(
        &self,
        host: &str,
        name: &str,
        payload: &Value,
        is_owned: impl Fn(&str) -> bool,
    ) {
        if name == "river-pilot-event"
            && payload["kind"] == "thread"
            && payload["thread"]["host"]
                .as_str()
                .is_some_and(|thread_host| thread_host != host)
        {
            return;
        }
        if name == "river-pilot-event"
            && let Some(item_tid) = payload["item"]["threadId"].as_str()
            && !is_owned(item_tid)
        {
            return;
        }
        let send_name = if name == "river-pilot-needs-human" {
            NEEDS_CHANGED
        } else if FORWARDED_EVENTS.contains(&name) {
            name
        } else {
            return;
        };
        let sinks: Vec<Arc<Sink>> = self
            .watching()
            .into_iter()
            .filter(|sink| sink.proxy.is_some())
            .collect();
        if sinks.is_empty() {
            return;
        }
        let body = if send_name == NEEDS_CHANGED {
            json!({})
        } else if send_name == "river-pilot-warps" {
            let mut filtered = payload.clone();
            if let Some(warps) = filtered.as_array_mut() {
                warps.retain(crate::remote_control::is_personal_warp);
            }
            for_phone(send_name, &filtered)
        } else {
            let filtered =
                crate::remote_control::filter_proxied_event(send_name, payload, is_owned);
            for_phone(send_name, &filtered)
        };
        match serde_json::value::to_raw_value(&body) {
            Ok(raw) => {
                for sink in &sinks {
                    sink.queue_for_host(host, send_name, &raw);
                }
            }
            Err(error) => warn!(event = send_name, %error, "encoding a proxied peer event"),
        }
    }

    /// Pushes an updated `RelayToClient::Hosts` frame to direct phone
    /// transports whose advertised personal-peer list changed.
    pub(crate) fn send_hosts(&self, core: &Core) {
        for sink in self.watching() {
            sink.queue_hosts(core);
        }
    }

    /// Sends the pending sidebar batch to the phones watching.
    pub(crate) fn flush_sidebar(&self) {
        let batch = self.sidebar.lock().as_mut().and_then(SidebarChanges::take);
        if let Some(batch) = batch {
            broadcast(&self.watching(), "river-pilot-event", &batch);
        }
    }

    /// Announces the `sync` head to the phones watching when it moved, or
    /// when a transport asked for it again.
    pub(crate) fn announce(&self, announcer: &mut crate::sync::Announcer, conn: &Connection) {
        let repeat_head = self.repeat_head.swap(false, Ordering::Relaxed);
        match announcer.due(conn, repeat_head) {
            Ok(Some(payload)) => broadcast(&self.watching(), "river-pilot-sync", &payload),
            Ok(None) => {}
            Err(error) => {
                warn!(error = %format!("{error:#}"), "reading the sync head; resyncing phones");
                self.overflow_all();
            }
        }
    }

    /// Sends the pending sidebar batch and announces the `sync` head while
    /// a phone watches. Runs for the life of the process, on the runtime
    /// that keeps phones' connections, so a blocked core worker never
    /// holds it.
    #[cfg(test)]
    pub(crate) async fn run(self: Arc<Self>, core: Core) {
        if !self.claim_runner() {
            return;
        }
        self.run_claimed(core).await;
    }

    pub(crate) async fn run_claimed(self: Arc<Self>, core: Core) {
        let mut sidebar_flush = interval(SIDEBAR_FLUSH);
        sidebar_flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut announce = interval(ANNOUNCE_EVERY);
        announce.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Not at once: the first look announces the head anyway.
        let mut repeat = interval_at(Instant::now() + REPEAT_HEAD_EVERY, REPEAT_HEAD_EVERY);
        repeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut announcer = crate::sync::Announcer::default();
        loop {
            if core.state.agent.shutting_down() {
                return;
            }
            let wake = self.wake.notified();
            if !self.anyone_watching() {
                announcer = crate::sync::Announcer::default();
                wake.await;
            } else {
                tokio::select! {
                    _ = sidebar_flush.tick() => {
                        self.flush_sidebar();
                        continue;
                    }
                    _ = announce.tick() => {}
                    _ = repeat.tick() => {
                        self.repeat_head.store(true, Ordering::Relaxed);
                        continue;
                    }
                    () = wake => {}
                }
            }
            if core.state.agent.shutting_down() {
                return;
            }
            // A transport that starts watching hears the head at once, not
            // at the next tick.
            if self.anyone_watching() {
                self.announce(&mut announcer, &core.state.reader.lock().conn);
            }
        }
    }
}

/// Queues `payload`, as it is, to every sink in `sinks`.
fn broadcast(sinks: &[Arc<Sink>], event: &str, payload: &Value) {
    if sinks.is_empty() {
        return;
    }
    match serde_json::value::to_raw_value(payload) {
        Ok(payload) => {
            for sink in sinks {
                sink.queue(event, &payload);
            }
        }
        Err(error) => warn!(event, %error, "encoding a forwarded event"),
    }
}
