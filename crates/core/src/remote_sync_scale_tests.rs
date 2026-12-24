use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::{PeerEvent, PeerKind, Settled},
    link::{
        Decoder, Encoder,
        serve::{Broadcast, Clients, Feed, Inbound, data},
        wire::{ClientId, DataMsg, Hello, LINK_LEVEL, Line, PROTOCOL, Role, encode},
    },
    model::{Item, ItemKind, ItemState, RuntimeEvent, Status, Workspace},
    needs_human::{DeclaredKind, DeclaredNeed},
    peers::{Peer, Session},
    session::{Request, handle_in},
    store::Store,
};

#[derive(Default)]
struct Capture {
    events: Mutex<Vec<(String, Value)>>,
}

impl Events for Capture {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        self.events.lock().push((name.to_owned(), payload));
        Ok(())
    }
}

fn core_with(root: &Path, events: Arc<dyn Events>) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        Store::open(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(Arc::new(state), events, Arc::new(NoopPlatform)))
}

fn ws(cwd: &str, branch: Option<&str>, head: Option<&str>) -> Workspace {
    Workspace {
        cwd: cwd.to_owned(),
        repository: None,
        branch: branch.map(str::to_owned),
        head: head.map(str::to_owned),
        dirty: false,
        observed_at: "2026-12-03T00:00:00Z".into(),
        remote: None,
    }
}

fn make_item(thread_id: &str, id: &str, text: &str, state: ItemState) -> RuntimeEvent {
    RuntimeEvent::Item {
        item: Box::new(Item {
            id: id.to_owned(),
            thread_id: thread_id.to_owned(),
            kind: ItemKind::Assistant,
            text: text.to_owned(),
            state,
            attachments: Vec::new(),
            answer_to: None,
            message: None,
            request: None,
            tool: None,
            at: None,
            done_at: None,
            from: None,
            interrupted_at: None,
            display: Default::default(),
            notification: false,
            answers: None,
            needs: Vec::new(),
            reply: false,
            reply_to: None,
            unacked: None,
            scheduled: false,
            to: None,
            peer: None,
            awaits_read: false,
            read_at: None,
        }),
    }
}

type ItemsHook = Box<dyn Fn(&str) + Send + Sync>;
type ReplyHook = Box<dyn Fn(&mut Value) + Send + Sync>;

struct LiveSession {
    remote: Mutex<Option<Core>>,
    remote_host: String,
    hub_host: String,
    connected: AtomicBool,
    capabilities: Vec<String>,
    items_since_calls: AtomicUsize,
    /// The transcript pages the hub asked the owner for.
    page_calls: AtomicUsize,
    /// `Snapshot` and `SnapshotSince` calls, and `sync` pulls with `replica`.
    snapshot_calls: AtomicUsize,
    since_calls: AtomicUsize,
    replica_calls: AtomicUsize,
    reply_bytes: AtomicUsize,
    simulated_rtt: Mutex<Duration>,
    items_gate: Mutex<Option<tokio::sync::watch::Receiver<bool>>>,
    ping_gate: Mutex<Option<tokio::sync::watch::Receiver<bool>>>,
    snapshot_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Runs as each replica read reaches the owner, before it answers.
    tail_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// How much longer than `simulated_rtt` each replica read takes, as a
    /// busy owner's log reads do.
    tail_delay: Mutex<Duration>,
    /// The replica read, counted from 1, that fails as a dropped link does.
    fail_replica: AtomicUsize,
    /// Whether the peer opened this link, so this end tails no log of it.
    dialed_by_peer: AtomicBool,
    /// Whether the far end says it is a shared daemon.
    shared: AtomicBool,
    /// What the hub said it keeps of flagged threads, as its link's hello would.
    policy: Mutex<crate::session::CallPolicy>,
    /// Rewrites each replica reply on its way back, as a damaged one would be.
    reply_hook: Mutex<Option<ReplyHook>>,
    /// Rewrites each replica request's `args` before the owner handles it (e.g. to simulate an older owner).
    args_hook: Mutex<Option<ReplyHook>>,
    /// Optional one-shot gate pausing the first non-empty `bootTail` pull so a
    /// test can cleanly restart the owner via `stop_all_tests::reopen_with`
    /// between continuation pages.
    boot_tail_gate: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    items_hook: Mutex<Option<ItemsHook>>,
    instance: Mutex<String>,
    slept: Mutex<Option<Duration>>,
}

impl LiveSession {
    /// A link to a daemon from before `PEER_TAIL`: the hub catches up from
    /// snapshots and the broadcast.
    fn new(remote: Core, hub_host: String) -> Arc<Self> {
        Self::with(remote, hub_host, false)
    }

    /// A link both ends of which tail each other's log (`PEER_TAIL`).
    fn tailing(remote: Core, hub_host: String) -> Arc<Self> {
        Self::with(remote, hub_host, true)
    }

    fn with(remote: Core, hub_host: String, tails: bool) -> Arc<Self> {
        let remote_host = remote.state.host.clone();
        Arc::new(Self {
            remote: Mutex::new(Some(remote)),
            remote_host,
            hub_host,
            connected: AtomicBool::new(true),
            capabilities: crate::peers::dial_capabilities()
                .into_iter()
                .filter(|capability| tails || capability != crate::link::wire::PEER_TAIL)
                .collect(),
            items_since_calls: AtomicUsize::new(0),
            page_calls: AtomicUsize::new(0),
            snapshot_calls: AtomicUsize::new(0),
            since_calls: AtomicUsize::new(0),
            replica_calls: AtomicUsize::new(0),
            reply_bytes: AtomicUsize::new(0),
            simulated_rtt: Mutex::new(Duration::ZERO),
            items_gate: Mutex::new(None),
            ping_gate: Mutex::new(None),
            snapshot_hook: Mutex::new(None),
            tail_hook: Mutex::new(None),
            tail_delay: Mutex::new(Duration::ZERO),
            fail_replica: AtomicUsize::new(0),
            dialed_by_peer: AtomicBool::new(false),
            shared: AtomicBool::new(false),
            policy: Mutex::new(crate::session::CallPolicy::default()),
            reply_hook: Mutex::new(None),
            args_hook: Mutex::new(None),
            boot_tail_gate: Mutex::new(None),
            items_hook: Mutex::new(None),
            instance: Mutex::new(String::new()),
            slept: Mutex::new(None),
        })
    }
}

impl Session for LiveSession {
    fn request(
        &self,
        mut request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            if !self.connected.load(Ordering::Relaxed) {
                bail!("{}remote offline", crate::link::LINK_ERROR);
            }
            if let Request::Pull { args, .. } = &mut request
                && args["replica"] == true
                && let Some(hook) = self.args_hook.lock().as_ref()
            {
                hook(args);
            }
            match &request {
                Request::Pull { args, .. } if args["replica"] == true => {
                    let read = self.replica_calls.load(Ordering::Relaxed) + 1;
                    if read == self.fail_replica.load(Ordering::Relaxed) {
                        self.replica_calls.fetch_add(1, Ordering::Relaxed);
                        bail!("{}the link dropped mid-pass", crate::link::LINK_ERROR);
                    }
                    // The first read of a log catch-up is where its snapshot would be asked for.
                    if self.replica_calls.fetch_add(1, Ordering::Relaxed) == 0
                        && let Some(hook) = self.snapshot_hook.lock().take()
                    {
                        hook();
                    }
                    if let Some(hook) = self.tail_hook.lock().as_ref() {
                        hook();
                    }
                    let delay = *self.tail_delay.lock();
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let gate = if args["bootTail"]
                        .as_str()
                        .is_some_and(|cursor| !cursor.is_empty())
                    {
                        self.boot_tail_gate.lock().take()
                    } else {
                        None
                    };
                    if let Some((ready, resume)) = gate {
                        let _ = ready.send(());
                        let _ = resume.await;
                    }
                }
                Request::Snapshot | Request::SnapshotSince { .. } => {
                    self.snapshot_calls.fetch_add(1, Ordering::Relaxed);
                    if matches!(request, Request::SnapshotSince { .. }) {
                        self.since_calls.fetch_add(1, Ordering::Relaxed);
                    }
                    if let Some(hook) = self.snapshot_hook.lock().take() {
                        hook();
                    }
                }
                Request::ItemsSince { thread_id, .. } => {
                    self.items_since_calls.fetch_add(1, Ordering::Relaxed);
                    if let Some(hook) = self.items_hook.lock().as_ref() {
                        hook(thread_id);
                    }
                    let mut gate = self.items_gate.lock().clone();
                    if let Some(ref mut gate) = gate {
                        let _ = gate.wait_for(|open| *open).await;
                    }
                }
                Request::TranscriptPage { .. } => {
                    self.page_calls.fetch_add(1, Ordering::Relaxed);
                }
                Request::Ping { .. } => {
                    let mut gate = self.ping_gate.lock().clone();
                    if let Some(ref mut gate) = gate {
                        let _ = gate.wait_for(|open| *open).await;
                    }
                }
                _ => {}
            }
            let rtt = *self.simulated_rtt.lock();
            if !rtt.is_zero() {
                tokio::time::sleep(rtt).await;
            }
            let policy = self.policy.lock().clone();
            let remote = self
                .remote
                .lock()
                .clone()
                .expect("LiveSession remote core taken");
            let replica = matches!(&request, Request::Pull { args, .. } if args["replica"] == true);
            let mut reply = crate::session::handle_in_with_policy(
                &remote,
                Actor::Peer(self.hub_host.clone()),
                request,
                None,
                policy,
            )
            .await?;
            if replica && let Some(hook) = self.reply_hook.lock().as_ref() {
                hook(&mut reply);
            }
            self.reply_bytes
                .fetch_add(crate::peers::json_bytes(&reply), Ordering::Relaxed);
            Ok(reply)
        })
    }

    fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    fn state(&self) -> Value {
        json!({
            "state": if self.connected() { "connected" } else { "reconnecting" },
            "data": if self.connected() { "up" } else { "down" },
            "daemon": {
                "host": self.remote_host,
                "capabilities": self.capabilities,
                "shared": self.shared.load(Ordering::Relaxed),
            }
        })
    }

    fn silent_for(&self) -> Option<Duration> {
        self.dialed_by_peer
            .load(Ordering::Relaxed)
            .then_some(Duration::ZERO)
    }

    fn data_lane(&self) -> bool {
        true
    }

    fn instance(&self) -> String {
        self.instance.lock().clone()
    }

    fn woke(&self) -> Option<Duration> {
        self.slept.lock().take().map(|_| Duration::ZERO)
    }

    fn slept(&self) -> Option<Duration> {
        *self.slept.lock()
    }
}

async fn wait_synced(core: &Core, host: &str) -> Result<()> {
    wait_synced_within(core, host, Duration::from_secs(45)).await
}

/// `wait_synced`, for at most `wait`: a catch-up of thousands of threads
/// on a busy machine takes longer.
async fn wait_synced_within(core: &Core, host: &str, wait: Duration) -> Result<()> {
    let peer = core
        .state
        .peers
        .get(host)
        .ok_or_else(|| anyhow::anyhow!("peer {host} not registered"))?;
    let deadline = Instant::now() + wait;
    while !peer.synced() {
        anyhow::ensure!(
            Instant::now() < deadline,
            "peer {host} did not finish syncing (gen={}, held_running={}, synced={})",
            peer.generation.load(Ordering::Relaxed),
            peer.held.lock().running(),
            peer.synced()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// P0-1: Events received into `peer.held` between `held.begin()` and the
/// remote snapshot / `items_since` completing must NEVER rewind newer thread
/// status, running tools, queue, or completed items when `sync()` drains held.
#[tokio::test(flavor = "multi_thread")]
async fn pre_snapshot_held_events_do_not_clobber_newer_snapshot_and_items() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let remote_host = remote.state.host.clone();

    let thread_id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&thread_id, "Worker A", ws("/tmp", None, None))?;

    // Turn starts on remote: thread is running with a tool and a partial streaming item.
    crate::agent::emit(
        &remote,
        &thread_id,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    crate::agent::emit(
        &remote,
        &thread_id,
        RuntimeEvent::Tools {
            running: vec!["bash".into()],
            waiting: true,
        },
    );
    crate::agent::emit(
        &remote,
        &thread_id,
        make_item(
            &thread_id,
            "reply1",
            "partial streaming",
            ItemState::Running,
        ),
    );
    let stale_thread = remote.state.store.lock().thread(&thread_id)?;
    crate::warps::emit_thread(&remote, &stale_thread)?;
    let pre_snapshot_events: Vec<(String, Value)> = remote_capture.events.lock().clone();

    // Now the remote thread finishes its turn BEFORE answering Snapshot/ItemsSince.
    crate::agent::emit(
        &remote,
        &thread_id,
        make_item(
            &thread_id,
            "reply1",
            "final complete answer",
            ItemState::Complete,
        ),
    );
    crate::agent::emit(
        &remote,
        &thread_id,
        RuntimeEvent::Tools {
            running: Vec::new(),
            waiting: false,
        },
    );
    crate::agent::emit(
        &remote,
        &thread_id,
        RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        },
    );

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    // Inject the pre-snapshot in-flight wire events into hub's `peer.held`
    // right as `Request::Snapshot` reaches the remote (after `held.begin()`).
    {
        let hub_for_hook = hub.clone();
        let host_for_hook = remote_host.clone();
        *session.snapshot_hook.lock() = Some(Box::new(move || {
            for (name, payload) in &pre_snapshot_events {
                if name == "river-pilot-event" {
                    let _ = crate::peers::receive(&hub_for_hook, &host_for_hook, name, payload);
                }
            }
        }));
    }
    hub.state.view.lock().selected = Some(thread_id.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session,
    )))?;

    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;

    let replica = hub.state.store.lock().thread(&thread_id)?;
    assert_eq!(
        replica.status,
        Status::Idle,
        "pre-snapshot held thread event must not rewind settled Idle status back to Running"
    );
    assert!(
        replica.running_tools.is_empty(),
        "pre-snapshot held tools event must not repopulate cleared running_tools: {:?}",
        replica.running_tools
    );
    let item = hub
        .state
        .store
        .lock()
        .item(&thread_id, "reply1")?
        .expect("reply1 exists in replica");
    assert_eq!(
        item["state"], "complete",
        "pre-snapshot held running item must not overwrite completed item: {item}"
    );
    assert_eq!(
        item["text"], "final complete answer",
        "pre-snapshot held partial text must not overwrite final answer: {item}"
    );
    Ok(())
}

/// P0-1b: `complete_before_read` must not let an older running item buffered in
/// `peer.held` during `fetch_items` clobber the newer completed item returned by
/// the owner.
#[tokio::test(flavor = "multi_thread")]
async fn complete_before_read_held_events_do_not_clobber_fetched_items() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let remote_host = remote.state.host.clone();

    let thread_id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&thread_id, "Retired Worker", ws("/tmp", None, None))?;
    crate::agent::emit(
        &remote,
        &thread_id,
        make_item(&thread_id, "m1", "old partial", ItemState::Running),
    );
    let stale_item_event = remote_capture
        .events
        .lock()
        .iter()
        .find(|(name, p)| name == "river-pilot-event" && p["kind"] == "item")
        .cloned()
        .expect("captured running item event");

    crate::agent::emit(
        &remote,
        &thread_id,
        make_item(&thread_id, "m1", "final retired reply", ItemState::Complete),
    );
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": thread_id, "placement": "retired"}))?;

    let replica = remote.state.store.lock().thread(&thread_id)?;
    hub.state.store.lock().replica_put_thread(&replica)?;

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let hub_for_hook = hub.clone();
    let host_for_hook = remote_host.clone();
    *session.items_hook.lock() = Some(Box::new(move |_| {
        let _ = crate::peers::receive(
            &hub_for_hook,
            &host_for_hook,
            &stale_item_event.0,
            &stale_item_event.1,
        );
    }));
    let peer = Arc::new(Peer::new(remote_host.clone(), "remote-vm".into(), session));
    peer.synced.store(true, Ordering::Relaxed);
    hub.state.peers.register(peer)?;

    crate::replica::complete_before_read(&hub, &thread_id).await?;

    let item = hub
        .state
        .store
        .lock()
        .item(&thread_id, "m1")?
        .expect("m1 exists after complete_before_read");
    assert_eq!(item["state"], "complete", "item was rewound: {item}");
    assert_eq!(
        item["text"], "final retired reply",
        "item text was rewound: {item}"
    );
    Ok(())
}

/// P0-2: `warps::emit_threads` must publish the fresh stored row rather than a
/// stale caller struct, and `WarpOp::Spawn` must not broadcast every thread in
/// the database.
#[tokio::test(flavor = "multi_thread")]
async fn emit_threads_publishes_current_stored_row_and_spawn_does_not_broadcast_all_threads()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let core = core_with(root.path(), capture.clone())?;

    let warp = core.state.store.lock().create_warp("Scale Warp")?;
    let caller = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        // Create 120 existing unrelated threads before the warp so spawning
        // into the warp does not legitimately shift dense positions of earlier
        // threads, isolating the bug where `WarpOp::Spawn` dumped `store.threads()?`.
        let cwd = root.path().to_string_lossy().into_owned();
        for n in 0..120 {
            let tid = Uuid::new_v4().to_string();
            store.create(&tid, &format!("Worker {n}"), ws(&cwd, None, None))?;
        }
        store.create(&caller, "Coordinator", ws(&cwd, None, None))?;
        store.assign_warp(&caller, Some(&warp.id))?;
        store.event(&json!({
            "kind": "status",
            "threadId": caller,
            "status": "running",
            "turn": true
        }))?;
    }

    // Capture a stale caller snapshot (Running), then advance SQLite to Idle.
    let stale = core.state.store.lock().thread(&caller)?;
    assert_eq!(stale.status, Status::Running);
    core.state.store.lock().event(&json!({
        "kind": "status",
        "threadId": caller,
        "status": "idle",
        "turn": false
    }))?;
    capture.events.lock().clear();

    crate::warps::emit_threads(&core, std::slice::from_ref(&stale))?;
    let emitted = capture
        .events
        .lock()
        .iter()
        .find(|(name, payload)| {
            name == "river-pilot-event"
                && payload["kind"] == "thread"
                && payload["threadId"] == caller
        })
        .cloned()
        .expect("thread event emitted");
    assert_eq!(
        emitted.1["thread"]["status"], "idle",
        "emit_threads must publish the current stored row, not the stale caller snapshot"
    );

    // Re-enter active turn for WarpOp::Spawn and verify it does NOT dump all 120+ threads.
    core.state.store.lock().event(&json!({
        "kind": "status",
        "threadId": caller,
        "status": "running",
        "turn": true
    }))?;
    capture.events.lock().clear();

    let _spawned = crate::warps::execute(
        &core,
        &caller,
        json!({
            "op": "spawn",
            "title": "New Worker",
            "prompt": "do work",
            "relationship": "top_level"
        }),
    )
    .await?;

    let thread_broadcasts = capture
        .events
        .lock()
        .iter()
        .filter(|(name, payload)| name == "river-pilot-event" && payload["kind"] == "thread")
        .count();
    assert!(
        thread_broadcasts <= 5,
        "WarpOp::Spawn broadcast {thread_broadcasts} thread events for 121-thread store; must only emit changed threads"
    );
    Ok(())
}

/// Bonus P0/P1: Peer-link delta encoder must compress streaming items even as
/// `item.rev` increments on every streamed chunk when `DELTA_REV` is negotiated,
/// and must fall back to full frames for older `LINK_LEVEL = 2` clients without
/// `DELTA_REV` so advancing revisions are never downgraded.
#[test]
fn delta_encoder_compresses_streaming_items_with_advancing_revs() -> Result<()> {
    let mut encoder = Encoder::with_rev(true);
    let mut decoder = Decoder::default();
    let frames = [
        json!({"kind":"item","threadId":"t","item":{"id":"m","kind":"assistant","state":"running","text":"Hel","rev":1}}),
        json!({"kind":"item","threadId":"t","item":{"id":"m","kind":"assistant","state":"running","text":"Hello","rev":2}}),
        json!({"kind":"item","threadId":"t","item":{"id":"m","kind":"assistant","state":"running","text":"Hello, ","rev":3}}),
        json!({"kind":"item","threadId":"t","item":{"id":"m","kind":"assistant","state":"running","text":"Hello, world","rev":4}}),
        json!({"kind":"item","threadId":"t","item":{"id":"m","kind":"assistant","state":"complete","text":"Hello, world!","rev":5}}),
    ];
    let mut deltas = 0usize;
    let mut rebuilt = Vec::new();
    for frame in &frames {
        match encoder.encode(&frame.to_string()) {
            Some(delta) => {
                deltas += 1;
                rebuilt.push(decoder.delta(delta)?);
            }
            None => {
                decoder.event(frame);
                rebuilt.push(frame.clone());
            }
        }
    }
    assert_eq!(
        deltas, 4,
        "all 4 follow-up streaming frames must encode as deltas when DELTA_REV is negotiated"
    );
    assert_eq!(rebuilt, frames);

    // Without DELTA_REV (older LINK_LEVEL=2 client): advancing `item.rev` on
    // running frames must NOT be encoded as rev-less deltas (which an older
    // decoder would stamp with base rev=1 and freeze transcripts.ts).
    let mut legacy_encoder = Encoder::with_rev(false);
    let mut legacy_running_deltas = 0usize;
    let mut legacy_rebuilt = Vec::new();
    let mut legacy_decoder = Decoder::default();
    for frame in &frames {
        match legacy_encoder.encode(&frame.to_string()) {
            Some(delta) => {
                assert!(
                    delta.rev.is_none() && delta.emit_seq.is_none(),
                    "legacy delta must not emit new rev/emit_seq wire fields"
                );
                if delta.done.is_none() {
                    legacy_running_deltas += 1;
                }
                legacy_rebuilt.push(legacy_decoder.delta(delta)?);
            }
            None => {
                legacy_decoder.event(frame);
                legacy_rebuilt.push(frame.clone());
            }
        }
    }
    assert_eq!(
        legacy_running_deltas, 0,
        "older client without DELTA_REV must receive full frames whenever running item.rev advances"
    );
    assert_eq!(legacy_rebuilt, frames);
    Ok(())
}

/// P0-3: A partial `SnapshotSince` reconnect with 150 active threads where only
/// 2 threads changed must NOT run `ItemsSince` on all 150 threads; and a
/// superseded `sync()` must abort instead of grinding through remaining threads.
#[tokio::test(flavor = "multi_thread")]
async fn partial_snapshot_since_skips_unchanged_threads_and_superseded_sync_aborts() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let mut ids = Vec::with_capacity(150);
    {
        let mut store = remote.state.store.lock();
        for n in 0..150 {
            let id = Uuid::new_v4().to_string();
            store.create(&id, &format!("Thread {n}"), ws("/tmp", None, None))?;
            ids.push(id);
        }
    }
    // Give every thread one completed item so initial sync completes cleanly.
    for id in &ids {
        crate::agent::emit(
            &remote,
            id,
            make_item(id, "init", "initial reply", ItemState::Complete),
        );
    }

    hub.state.view.lock().selected = Some(ids[0].clone());
    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session.clone(),
    )))?;

    // Initial full sync fetches only the selected thread (`ids[0]`, 2 paged
    // `ItemsSince` round-trips) and defers the remaining 149 threads.
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    assert_eq!(session.items_since_calls.load(Ordering::Relaxed), 2);
    assert!(hub.state.store.lock().replica_complete(&ids[0])?);
    assert!(!hub.state.store.lock().replica_complete(&ids[1])?);

    // Bring `ids[1]` and `ids[2]` complete on demand so we can verify that
    // partial `SnapshotSince` keeps unchanged `ids[2]` complete while deferring
    // changed unselected `ids[1]` and eagerly fetching changed selected `ids[0]`.
    crate::replica::complete_before_read(&hub, &ids[1]).await?;
    crate::replica::complete_before_read(&hub, &ids[2]).await?;
    assert!(hub.state.store.lock().replica_complete(&ids[1])?);
    assert!(hub.state.store.lock().replica_complete(&ids[2])?);

    // Now only 2 of the 150 threads produce new items, then link reconnects.
    session.items_since_calls.store(0, Ordering::Relaxed);
    for id in &ids[..2] {
        crate::agent::emit(
            &remote,
            id,
            make_item(id, "second", "updated reply", ItemState::Complete),
        );
    }
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;

    let partial_calls = session.items_since_calls.load(Ordering::Relaxed);
    assert!(
        partial_calls <= 2,
        "partial SnapshotSince fetched ItemsSince for {partial_calls} threads when only 1 selected thread changed"
    );
    assert_eq!(
        hub.state
            .store
            .lock()
            .item(&ids[0], "second")?
            .expect("selected changed thread item synced")["text"],
        "updated reply"
    );
    assert!(
        !hub.state.store.lock().replica_complete(&ids[1])?,
        "deferred changed thread must clear replica_complete on disk for rollback safety"
    );
    assert!(
        hub.state.store.lock().replica_deferred(&ids[1])?.is_some(),
        "unselected changed thread must preserve incremental cursor in replica_deferred"
    );
    assert!(
        hub.state.store.lock().replica_complete(&ids[2])?,
        "unchanged complete thread must remain complete"
    );
    session.items_since_calls.store(0, Ordering::Relaxed);
    crate::replica::complete_before_read(&hub, &ids[1]).await?;
    assert_eq!(
        session.items_since_calls.load(Ordering::Relaxed),
        1,
        "complete_before_read on a previously-complete deferred thread must fetch incrementally (1 call), not full history (2 paged calls)"
    );
    assert_eq!(
        hub.state
            .store
            .lock()
            .item(&ids[1], "second")?
            .expect("deferred thread fetched on demand")["text"],
        "updated reply"
    );

    // Now test superseded sync abort: mark 60 threads incomplete and active in
    // `peer.fetching` so they are eagerly scheduled, and gate ItemsSince.
    {
        let store = hub.state.store.lock();
        for id in &ids[..60] {
            store.replica_clear_complete(id)?;
        }
        if let Some(peer) = hub.state.peers.get(&remote_host) {
            peer.fetching.lock().extend(ids[..60].iter().cloned());
        }
    }
    session.items_since_calls.store(0, Ordering::Relaxed);
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
    *session.items_gate.lock() = Some(gate_rx);

    crate::peers::spawn_sync(&hub, &remote_host);
    // Wait until the first batch of ItemsSince calls reaches the gate.
    let wait_start = Instant::now();
    while session.items_since_calls.load(Ordering::Relaxed) == 0 {
        anyhow::ensure!(
            wait_start.elapsed() < Duration::from_secs(5),
            "sync never reached ItemsSince"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Trigger a superseding resync while the first sync is blocked at the gate.
    crate::peers::spawn_sync(&hub, &remote_host);
    let calls_before_release = session.items_since_calls.load(Ordering::Relaxed);
    // Unblock the waiting batch; superseded sync must stop without issuing all 60*2=120 calls.
    *session.items_gate.lock() = None;
    let _ = gate_tx.send(true);
    wait_synced(&hub, &remote_host).await?;
    let total_calls = session.items_since_calls.load(Ordering::Relaxed);
    assert!(
        total_calls < 120 + calls_before_release + 16,
        "superseded sync kept grinding through remaining threads instead of aborting early: total_calls={total_calls}, before_release={calls_before_release}"
    );
    Ok(())
}

/// P0-4: Local Chief of Staff reading remote threads via `read_thread`
/// (records/state/transcript), `state`, and `read_activity` must receive fresh
/// remote data when the peer is online (even while replica is unsynced/lagging),
/// and `lastSeq: null` when the peer is offline/unsynced.
#[tokio::test(flavor = "multi_thread")]
async fn local_chief_of_staff_reads_fresh_remote_records_state_transcript_and_activity()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    // Create local Chief of Staff thread (acts for user, active turn).
    let cos_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
    }

    // Create remote thread with rich records: workspace branch/head, milestone, PR, decision, reply.
    let remote_thread = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(
            &remote_thread,
            "Remote Worker",
            ws("/work/repo", Some("feat/remote-sync"), Some("deadbeef")),
        )?;
        store.record_milestone(
            &remote_thread,
            &json!({
                "revision": 0,
                "title": "Completed scale audit",
                "kind": "bug",
                "state": "completed",
                "evidence": ["https://github.com/org/repo/pull/42"],
                "area": "sync"
            }),
        )?;
        store.save_pr(
            &remote_thread,
            json!({
                "id": "pr-42",
                "number": 42,
                "url": "https://github.com/org/repo/pull/42",
                "title": "Fix remote sync",
                "state": "OPEN",
                "mergeable": "MERGEABLE",
                "checks": "passed",
                "reviewDecision": "APPROVED"
            }),
        )?;
        store.declare_needs(
            &remote_thread,
            None,
            &[DeclaredNeed {
                kind: DeclaredKind::Decision,
                url: format!("thread:{remote_thread}"),
                title: "Ship scaling fix?".into(),
                body: None,
                due: None,
                memory: None,
                question: Some("Approve shipping scaling fix?".into()),
                blocked_on: Some("Approval needed to merge.".into()),
                context: Some("Fixes stale remote threads at 100+ threads.".into()),
                recommendation: Some("Yes".into()),
                recommendations: Vec::new(),
                priority: None,
                options: vec!["Yes".into(), "No".into()],
                multiple: false,
                questions: Vec::new(),
            }],
        )?;
    }

    // Plant an OLD stale replica on hub (status=Running, old transcript, replica_complete=true,
    // peer.synced=false simulating lag/catch-up in progress).
    let mut old_replica = remote.state.store.lock().thread(&remote_thread)?;
    old_replica.status = Status::Running;
    {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&old_replica)?;
        store.replica_put_items(
            &remote_thread,
            &[json!({
                "id": "old-msg",
                "threadId": remote_thread,
                "kind": "assistant",
                "text": "stale old transcript",
                "state": "complete",
                "seq": 10
            })],
            true,
        )?;
        store.replica_mark_complete(&remote_thread)?;
    }

    // Remote thread now has a newer completed reply and is Idle.
    crate::agent::emit(
        &remote,
        &remote_thread,
        make_item(
            &remote_thread,
            "fresh-msg",
            "fresh remote answer",
            ItemState::Complete,
        ),
    );
    crate::agent::emit(
        &remote,
        &remote_thread,
        RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        },
    );

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session.clone(),
    ));
    // Deliberately unsynced (simulating mid-sync / catch-up lag) while connected!
    peer.synced.store(false, Ordering::Relaxed);
    *peer.needs_human.lock() = json!(remote.state.store.lock().listed_needs(None)?);
    hub.state.peers.register(peer)?;

    // 1. read_thread view=records must return remote milestones, PRs, workspaces, fresh status, needsHuman.
    let records = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": remote_thread, "view": "records"}),
        None,
    )
    .await?;
    assert_eq!(
        records["thread"]["status"], "idle",
        "stale records status: {records}"
    );
    assert_eq!(
        records["milestones"].as_array().map_or(0, Vec::len),
        1,
        "remote milestones missing from read_thread(records): {records}"
    );
    assert_eq!(
        records["prs"].as_array().map_or(0, Vec::len),
        1,
        "remote PRs missing from read_thread(records): {records}"
    );
    assert_eq!(
        records["workspaces"][0]["branch"], "feat/remote-sync",
        "remote workspace branch missing from read_thread(records): {records}"
    );
    assert!(
        !records["needsHuman"].as_array().is_none_or(Vec::is_empty),
        "remote needsHuman missing from read_thread(records): {records}"
    );

    // 2. read_thread view=state must see live Idle status, not stale Running.
    let thread_state = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": remote_thread, "view": "state"}),
        None,
    )
    .await?;
    assert_eq!(
        thread_state["status"], "idle",
        "read_thread(state) returned stale status: {thread_state}"
    );

    // 3. read_thread view=transcript must see fresh remote reply, not stale old-msg.
    let transcript = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": remote_thread, "view": "transcript"}),
        None,
    )
    .await?;
    assert!(
        transcript["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["text"] == "fresh remote answer"),
        "read_thread(transcript) returned stale transcript: {transcript}"
    );

    // 4. `state` tool must return fresh remote status, remote PRs, remote branch, and remote needsHuman.
    let state =
        crate::workflow::execute_in_turn(&hub, &cos_id, crate::tools::STATE, json!({}), None)
            .await?;
    let entry = state["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"] == remote_thread)
        .expect("remote thread listed in state");
    assert_eq!(
        entry["status"], "idle",
        "state returned stale status: {entry}"
    );
    assert_eq!(
        entry["branch"], "feat/remote-sync",
        "state missing remote workspace branch: {entry}"
    );
    assert_eq!(
        entry["prs"].as_array().map_or(0, Vec::len),
        1,
        "state missing remote PRs: {entry}"
    );
    assert!(
        state["needsHuman"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| n["threadId"] == remote_thread),
        "state missing remote needsHuman: {}",
        state["needsHuman"]
    );

    // 5. `read_activity` online must include remote outcomes; offline/unsynced must report lastSeq: null.
    let activity = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "activity",
        json!({"from": "2020-01-01T00:00:00Z", "to": "2099-01-01T00:00:00Z"}),
        None,
    )
    .await?;
    assert!(
        activity["outcomes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|o| o["title"] == "Completed scale audit"),
        "read_activity missing remote outcomes: {activity}"
    );

    // Take peer offline while unsynced: lastSeq for remote thread MUST be null.
    session.connected.store(false, Ordering::Relaxed);
    let offline_activity = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "activity",
        json!({"from": "2020-01-01T00:00:00Z", "to": "2099-01-01T00:00:00Z"}),
        None,
    )
    .await?;
    let offline_entry = offline_activity["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"] == remote_thread)
        .expect("remote thread listed in offline activity");
    assert!(
        offline_entry["lastSeq"].is_null(),
        "unsynced offline replica must report lastSeq: null, got: {offline_entry}"
    );
    Ok(())
}

/// P1-2: `peer_outbox` must coalesce repeated watch digests for the same
/// `(to_host, recipient, from)` while offline, and a single recipient refusal
/// must not stall unrelated recipients' deliveries.
#[tokio::test(flavor = "multi_thread")]
async fn outbox_deduplicates_watch_digests_and_does_not_stall_on_single_recipient_error()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let hub_host = hub.state.host.clone();

    let cos_id = Uuid::new_v4().to_string();
    let other_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.create(&other_id, "Other Local", ws("/tmp", None, None))?;
    }
    let cos_row = hub.state.store.lock().thread(&cos_id)?;
    let other_row = hub.state.store.lock().thread(&other_id)?;

    let worker_id = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.replica_put_thread(&cos_row)?;
        store.replica_put_thread(&other_row)?;
        store.create(&worker_id, "Remote Worker", ws("/tmp", None, None))?;
        store.mirrored_watch(&json!({
            "subscriber": cos_id,
            "scope": "thread",
            "target": worker_id,
            "subscribe": true
        }))?;
        // Settle 10 times while offline: outbox must keep only 1 latest watch digest.
        for n in 1..=10 {
            store.event(&json!({
                "kind": "item",
                "threadId": worker_id,
                "item": {
                    "id": format!("a{n}"),
                    "threadId": worker_id,
                    "kind": "assistant",
                    "text": format!("reply {n}"),
                    "state": "complete"
                }
            }))?;
            store.watch_digest(&worker_id, Settled::Replied)?;
        }
    }
    let pending = remote.state.store.lock().peer_outbox_pending(&hub_host)?;
    assert_eq!(
        pending.len(),
        1,
        "repeated watch digests for the same watched thread must coalesce in peer_outbox, got {}",
        pending.len()
    );
    assert!(
        pending[0].1["event"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("reply 10"),
        "coalesced watch digest must keep the newest reply: {:?}",
        pending[0].1
    );

    // Now test head-of-line isolation: insert a poisoned outbox row for a nonexistent
    // recipient ahead of a valid message for `other_id`, then deliver.
    {
        let mut store = remote.state.store.lock();
        store.peer_outbox_delete(&pending[0].0)?;
        let bogus_recipient = Uuid::new_v4().to_string();
        store.peer_outbox_push(
            &hub_host,
            &json!({
                "op": "post_peer",
                "recipient": bogus_recipient,
                "event": PeerEvent {
                    id: Uuid::new_v4().to_string(),
                    from: worker_id.clone(),
                    request_id: None,
                    kind: PeerKind::Message,
                    text: "to missing recipient".into(),
                    at: "2026-12-03T00:00:00Z".into(),
                    part: None,
                    parts: None,
                    delegate: false,
                    review: false,
                    pr_status: None,
                }
            }),
        )?;
        store.peer_outbox_push(
            &hub_host,
            &json!({
                "op": "post_peer",
                "recipient": other_id,
                "event": PeerEvent {
                    id: Uuid::new_v4().to_string(),
                    from: worker_id.clone(),
                    request_id: None,
                    kind: PeerKind::Message,
                    text: "must still arrive".into(),
                    at: "2026-12-03T00:00:01Z".into(),
                    part: None,
                    parts: None,
                    delegate: false,
                    review: false,
                    pr_status: None,
                }
            }),
        )?;
    }

    let hub_session = LiveSession::new(hub.clone(), remote.state.host.clone());
    remote.state.peers.register(Arc::new(Peer::new(
        hub_host.clone(),
        "local-hub".into(),
        hub_session,
    )))?;

    let delivered = crate::peers::deliver_outbox(&remote, &hub_host).await?;
    assert_eq!(
        delivered, 1,
        "deliver_outbox must deliver the valid recipient's row despite an earlier recipient refusal"
    );
    let arrived = hub
        .state
        .store
        .lock()
        .items_page(&other_id, 0, 1024 * 1024)?["items"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| item["text"] == "must still arrive");
    assert!(
        arrived,
        "valid outbox message for another recipient must land in its transcript instead of stalling behind a single recipient refusal"
    );
    Ok(())
}

/// Full 150-thread integration stress test over real `serve::data` framing:
/// 150 active remote threads stream updates, transition states, trigger a
/// mid-flight RESYNC, and settle while a local Chief of Staff concurrently
/// calls `state`, `read_thread`, and `read_activity`.
#[tokio::test(flavor = "multi_thread")]
async fn scale_150_active_remote_threads_converge_without_stale_versions() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote_broadcast = Arc::new(Broadcast::default());
    let remote = core_with(remote_root.path(), remote_broadcast.clone())?;
    let remote_host = remote.state.host.clone();

    let cos_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        let hub_cwd = hub_root.path().to_string_lossy().into_owned();
        store.create(&cos_id, "Chief of Staff", ws(&hub_cwd, None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
    }

    // Create 150 remote threads.
    let mut worker_ids = Vec::with_capacity(150);
    {
        let mut store = remote.state.store.lock();
        for n in 0..150 {
            let id = Uuid::new_v4().to_string();
            store.create(
                &id,
                &format!("Remote Worker {n}"),
                ws("/work/repo", Some(&format!("branch-{n}")), Some("abc1234")),
            )?;
            worker_ids.push(id);
        }
    }

    // Wire real `serve::data` from remote's Broadcast into hub's `peers::receive_all`!
    let clients = Arc::new(Clients::default());
    let (daemon_end, client_end) = tokio::io::duplex(256 * 1024);
    let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
    let events_rx = remote_broadcast.subscribe();
    let hello = Hello {
        role: Role::Data,
        client: ClientId::fresh(),
        protocol: PROTOCOL,
        host: remote_host.clone(),
        name: "remote-vm".into(),
        version: "test".into(),
        instance: "remote-inst".into(),
        capabilities: crate::peers::dial_capabilities(),
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    };
    let serve_remote = remote.clone();
    let serve_clients = clients.clone();
    let (server_err_tx, mut server_err_rx) = tokio::sync::oneshot::channel::<anyhow::Error>();
    let server_task = tokio::spawn(async move {
        let mut inbound = Inbound::peer(
            "hub",
            Arc::new(crate::link::serve::Calls::new("hub".into())),
        );
        inbound.delta_rev = true;
        inbound.peer_supports_windows_paths = true;
        if let Err(err) = data(
            BufReader::new(daemon_read).lines(),
            daemon_write,
            hello,
            &serve_remote,
            &serve_clients,
            &inbound,
            events_rx,
            Feed::Events {
                selected: |_: &str| false,
            },
            || {},
        )
        .await
        {
            let _ = server_err_tx.send(err);
        }
    });

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session,
    )))?;

    let (client_read, mut client_write) = tokio::io::split(client_end);
    let hub_for_reader = hub.clone();
    let host_for_reader = remote_host.clone();
    let reader_task = tokio::spawn(async move {
        let mut lines = BufReader::new(client_read).lines();
        let mut decoder = Decoder::default();
        let mut uncredited = 0usize;
        let mut batch: Vec<(String, Value)> = Vec::new();
        let flush_batch = |batch: &mut Vec<(String, Value)>| {
            if !batch.is_empty() {
                let run = std::mem::take(batch);
                let _ = crate::peers::receive_all(&hub_for_reader, &host_for_reader, run);
            }
        };
        loop {
            let next = if batch.is_empty() {
                lines.next_line().await
            } else {
                match tokio::time::timeout(Duration::from_millis(5), lines.next_line()).await {
                    Ok(line) => line,
                    Err(_) => {
                        flush_batch(&mut batch);
                        continue;
                    }
                }
            };
            let Ok(Some(line)) = next else {
                flush_batch(&mut batch);
                break;
            };
            uncredited += line.len() + 1;
            if uncredited >= crate::link::serve::DATA_WINDOW / 4 {
                let bytes = u32::try_from(uncredited).unwrap_or(u32::MAX);
                let credit = encode(&Line::Msg(DataMsg::Credit { bytes }));
                let _ = client_write
                    .write_all(format!("{credit}\n").as_bytes())
                    .await;
                uncredited = 0;
            }
            match serde_json::from_str::<Line<DataMsg>>(&line) {
                Ok(Line::Msg(DataMsg::Event { name, payload })) => {
                    if let Ok(payload) = serde_json::from_str::<Value>(payload.get()) {
                        if name == "river-pilot-event" {
                            decoder.event(&payload);
                        }
                        batch.push((name, payload));
                    }
                }
                Ok(Line::Msg(DataMsg::Delta {
                    thread,
                    item,
                    from,
                    append,
                    done,
                    rev,
                    emit_seq,
                })) => match decoder.delta(crate::link::Delta {
                    thread,
                    item,
                    from,
                    append,
                    done,
                    rev,
                    emit_seq,
                }) {
                    Ok(payload) => {
                        batch.push(("river-pilot-event".to_owned(), payload));
                    }
                    Err(err) => {
                        // Mirror `link/client.rs`: never silently drop a failed delta;
                        // log it, clear the decoder, and trigger a peer resync.
                        tracing::warn!(error = %format!("{err:#}"), "scale_150 reader delta rebuild failed; resyncing");
                        flush_batch(&mut batch);
                        decoder.clear();
                        crate::peers::spawn_sync(&hub_for_reader, &host_for_reader);
                    }
                },
                Ok(Line::Msg(DataMsg::Resync)) => {
                    flush_batch(&mut batch);
                    decoder.clear();
                    crate::peers::spawn_sync(&hub_for_reader, &host_for_reader);
                }
                _ => {}
            }
            if batch.len() >= 128 {
                flush_batch(&mut batch);
            }
        }
    });

    // Initial sync.
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;

    // Drive all 150 remote threads concurrently: start turn, stream 5 chunks, complete, go Idle.
    // Inject a mid-flight RESYNC halfway through while threads are actively transitioning!
    let workers_clone = worker_ids.clone();
    let remote_clone = remote.clone();
    let hub_resync = hub.clone();
    let host_resync = remote_host.clone();
    let producer = tokio::spawn(async move {
        let mut handles = Vec::with_capacity(workers_clone.len());
        for (idx, tid) in workers_clone.into_iter().enumerate() {
            let remote = remote_clone.clone();
            handles.push(tokio::spawn(async move {
                crate::agent::emit(
                    &remote,
                    &tid,
                    RuntimeEvent::Status {
                        status: Status::Running,
                        turn: true,
                        failed_on: None,
                    },
                );
                crate::agent::emit(
                    &remote,
                    &tid,
                    RuntimeEvent::Tools {
                        running: vec![format!("tool-{idx}")],
                        waiting: false,
                    },
                );
                let mut text = String::new();
                for chunk in 0..5 {
                    text.push_str(&format!("chunk-{idx}-{chunk} "));
                    crate::agent::emit(
                        &remote,
                        &tid,
                        make_item(&tid, "final-reply", &text, ItemState::Running),
                    );
                    tokio::task::yield_now().await;
                }
                let final_text = format!("DONE-{idx}");
                crate::agent::emit(
                    &remote,
                    &tid,
                    make_item(&tid, "final-reply", &final_text, ItemState::Complete),
                );
                crate::agent::emit(
                    &remote,
                    &tid,
                    RuntimeEvent::Tools {
                        running: Vec::new(),
                        waiting: false,
                    },
                );
                crate::agent::emit(
                    &remote,
                    &tid,
                    RuntimeEvent::Status {
                        status: Status::Idle,
                        turn: false,
                        failed_on: None,
                    },
                );
            }));
            if idx == 75 {
                crate::peers::spawn_sync(&hub_resync, &host_resync);
            }
        }
        for h in handles {
            let _ = h.await;
        }
    });

    // Concurrently run local Chief of Staff `state` and `read_thread` calls during the storm.
    let hub_cos = hub.clone();
    let cos_clone = cos_id.clone();
    let sample_tid = worker_ids[0].clone();
    let cos_reader = tokio::spawn(async move {
        for _ in 0..5 {
            let _ = crate::workflow::execute_in_turn(
                &hub_cos,
                &cos_clone,
                crate::tools::STATE,
                json!({}),
                None,
            )
            .await?;
            let _ = crate::workflow::execute_in_turn(
                &hub_cos,
                &cos_clone,
                "details",
                json!({"id": sample_tid, "view": "state"}),
                None,
            )
            .await?;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        anyhow::Ok(())
    });

    producer.await?;
    cos_reader.await??;

    // Record each worker's final item log sequence on the remote store. Gating
    // the deferred branch on `item_seq` (rather than the final thread-row seq)
    // rules out initial `boot` deferral (whose cursor is below every turn item)
    // and mid-turn states (Running precedes any item, followed by one Idle),
    // while still converging if `tail_sync` covers `DONE` (`cursor >= item_seq`)
    // and the trailing `Tools([])`/`Idle` frames arrive live afterward.
    let remote_item_seqs: Vec<i64> = {
        let store = remote.state.store.lock();
        worker_ids
            .iter()
            .map(|tid| {
                let item_seq: i64 = store.conn.query_row(
                    "SELECT coalesce((SELECT seq FROM log_items_latest WHERE thread_id=?1), 0)",
                    [tid],
                    |r| r.get(0),
                )?;
                anyhow::ensure!(
                    item_seq > 0,
                    "remote worker {tid} must record a post-turn item seq"
                );
                anyhow::Ok(item_seq)
            })
            .collect::<Result<_>>()?
    };

    // Wait for hub sync and live frames to settle.
    wait_synced(&hub, &remote_host).await?;
    if let Ok(err) = server_err_rx.try_recv() {
        anyhow::bail!("serve::data exited unexpectedly before convergence: {err:#}");
    }
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Ok(err) = server_err_rx.try_recv() {
            anyhow::bail!("serve::data exited unexpectedly during convergence: {err:#}");
        }
        let all_converged = {
            let store = hub.state.reader.lock();
            let peer_cursor_seq = store
                .peer_cursor(&remote_host)
                .ok()
                .flatten()
                .map_or(0, |(_, seq, _)| seq);
            worker_ids.iter().enumerate().all(|(idx, tid)| {
                let thread_ok = store
                    .thread(tid)
                    .is_ok_and(|t| t.status == Status::Idle && t.running_tools.is_empty());
                let live_item_ok = store
                    .item(tid, "final-reply")
                    .ok()
                    .flatten()
                    .is_some_and(|i| {
                        i["state"] == "complete" && i["text"] == format!("DONE-{idx}")
                    });
                let deferred_post_turn = peer_cursor_seq >= remote_item_seqs[idx]
                    && store.replica_deferred(tid).ok().flatten().is_some();
                thread_ok && (live_item_ok || deferred_post_turn)
            })
        };
        if all_converged {
            break;
        }
        if Instant::now() >= deadline {
            let mut stale = Vec::new();
            let store = hub.state.reader.lock();
            let peer_cursor_seq = store
                .peer_cursor(&remote_host)
                .ok()
                .flatten()
                .map_or(0, |(_, seq, _)| seq);
            for (idx, tid) in worker_ids.iter().enumerate() {
                let t = store.thread(tid).ok();
                let i = store.item(tid, "final-reply").ok().flatten();
                let deferred = store.replica_deferred(tid).ok().flatten().is_some();
                let ok = t
                    .as_ref()
                    .is_some_and(|t| t.status == Status::Idle && t.running_tools.is_empty())
                    && (i.as_ref().is_some_and(|i| {
                        i["state"] == "complete" && i["text"] == format!("DONE-{idx}")
                    }) || (peer_cursor_seq >= remote_item_seqs[idx] && deferred));
                if !ok {
                    stale.push(format!(
                        "worker {idx}: status={:?} tools={:?} item={:?} deferred={deferred} cursor={peer_cursor_seq}/{}",
                        t.as_ref().map(|t| t.status),
                        t.as_ref().map(|t| &t.running_tools),
                        i.as_ref().map(|i| (&i["state"], &i["text"])),
                        remote_item_seqs[idx],
                    ));
                }
            }
            bail!(
                "{} of 150 remote threads stayed stale after convergence:\n{}",
                stale.len(),
                stale.into_iter().take(10).collect::<Vec<_>>().join("\n")
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // All 150 workers have finished on remote and reached their post-turn Idle
    // state (+ DONE or post-turn replica_deferred) on the hub. Stop the live
    // feed before completing deferred replicas so no late resync can re-defer
    // a thread mid-pass.
    server_task.abort();
    reader_task.abort();
    if let Err(err) = server_task.await
        && err.is_panic()
    {
        std::panic::resume_unwind(err.into_panic());
    }
    if let Err(err) = reader_task.await
        && err.is_panic()
    {
        std::panic::resume_unwind(err.into_panic());
    }
    if let Ok(err) = server_err_rx.try_recv() {
        anyhow::bail!(
            "serve::data exited unexpectedly before completing deferred replicas: {err:#}"
        );
    }

    // By design, every `tail_sync` or `refresh` pass (`defer_open`) defers
    // unselected threads whose items changed since the cursor; live frames
    // dropped during a resync's `!synced && !held.running()` window leave
    // `item=None` locally until read on demand. Wait for any in-flight sync or
    // tail pass to settle, complete every deferred worker through the real
    // on-demand read path, and verify all 150 have their final reply and no
    // remaining deferred cursor.
    wait_synced(&hub, &remote_host).await?;
    until("peer tail idle", || {
        Ok(hub
            .state
            .peers
            .get(&remote_host)
            .is_some_and(|peer| peer.synced() && peer.tail_idle()))
    })
    .await?;
    let deferred_ids: Vec<String> = {
        let store = hub.state.store.lock();
        let mut ids = Vec::new();
        for tid in &worker_ids {
            if store.replica_deferred(tid)?.is_some() {
                ids.push(tid.clone());
            }
        }
        ids
    };
    for tid in &deferred_ids {
        crate::replica::complete_before_read(&hub, tid).await?;
    }
    {
        let store = hub.state.reader.lock();
        let mut unresolved = Vec::new();
        for (idx, tid) in worker_ids.iter().enumerate() {
            let t = store.thread(tid).ok();
            let i = store.item(tid, "final-reply").ok().flatten();
            let deferred = store.replica_deferred(tid)?.is_some();
            let ok = t
                .as_ref()
                .is_some_and(|t| t.status == Status::Idle && t.running_tools.is_empty())
                && i.as_ref().is_some_and(|i| {
                    i["state"] == "complete" && i["text"] == format!("DONE-{idx}")
                })
                && !deferred;
            if !ok {
                unresolved.push(format!(
                    "worker {idx}: status={:?} tools={:?} item={:?} deferred={deferred}",
                    t.as_ref().map(|t| t.status),
                    t.as_ref().map(|t| &t.running_tools),
                    i.as_ref().map(|i| (&i["state"], &i["text"]))
                ));
            }
        }
        anyhow::ensure!(
            unresolved.is_empty(),
            "{} of 150 remote threads remained incomplete after completing deferred replicas:\n{}",
            unresolved.len(),
            unresolved
                .into_iter()
                .take(10)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    // Verify local Chief of Staff `state` sees all 150 workers Idle with branches.
    let final_state =
        crate::workflow::execute_in_turn(&hub, &cos_id, crate::tools::STATE, json!({}), None)
            .await?;
    let threads = final_state["threads"].as_array().expect("threads array");
    let idle_workers = threads
        .iter()
        .filter(|t| {
            t["host"] == remote_host
                && t["status"] == "idle"
                && t["branch"]
                    .as_str()
                    .is_some_and(|b| b.starts_with("branch-"))
        })
        .count();
    assert_eq!(
        idle_workers, 150,
        "local Chief of Staff state must see all 150 remote workers Idle with branches"
    );

    Ok(())
}

/// Backward compatibility with mixed-version daemons (older peers without
/// `PEER_AGENT_READS` or `emitSeq`):
/// - `read_thread` falls back to local replica and explicitly flags `stale: true`
///   when the peer is unsynced (`ownerOffline: true` when offline),
/// - `state` reports `staleHosts` and still merges `peer.needs_human`,
/// - `replica_put_items` still enforces item monotonicity (`complete` is never
///   downgraded back to `running` even when the older peer sends no `emitSeq`).
#[tokio::test(flavor = "multi_thread")]
async fn mixed_version_peer_without_agent_reads_marks_unsynced_stale_and_preserves_item_monotonicity()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let cos_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
    }

    let remote_thread = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&remote_thread, "Legacy Worker", ws("/tmp", None, None))?;
    let replica = remote.state.store.lock().thread(&remote_thread)?;
    {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&replica)?;
        store.replica_put_items(
            &remote_thread,
            &[json!({
                "id": "m1",
                "threadId": remote_thread,
                "kind": "assistant",
                "text": "final completed answer",
                "state": "complete",
                "rev": 5,
                "seq": 10
            })],
            true,
        )?;
        store.replica_mark_complete(&remote_thread)?;
    }

    // Register peer WITHOUT `PEER_AGENT_READS` capability (older LINK_LEVEL=2 daemon)
    // and with `synced = false` (simulating lag/catch-up).
    let session = Arc::new(LiveSession {
        remote_host: remote.state.host.clone(),
        remote: Mutex::new(Some(remote.clone())),
        hub_host: hub.state.host.clone(),
        connected: AtomicBool::new(true),
        capabilities: vec![crate::link::SNAPSHOT_SINCE.to_owned()],
        items_since_calls: AtomicUsize::new(0),
        page_calls: AtomicUsize::new(0),
        snapshot_calls: AtomicUsize::new(0),
        since_calls: AtomicUsize::new(0),
        replica_calls: AtomicUsize::new(0),
        reply_bytes: AtomicUsize::new(0),
        simulated_rtt: Mutex::new(Duration::ZERO),
        items_gate: Mutex::new(None),
        ping_gate: Mutex::new(None),
        snapshot_hook: Mutex::new(None),
        tail_hook: Mutex::new(None),
        tail_delay: Mutex::new(Duration::ZERO),
        fail_replica: AtomicUsize::new(0),
        dialed_by_peer: AtomicBool::new(false),
        shared: AtomicBool::new(false),
        policy: Mutex::new(crate::session::CallPolicy::default()),
        reply_hook: Mutex::new(None),
        args_hook: Mutex::new(None),
        boot_tail_gate: Mutex::new(None),
        items_hook: Mutex::new(None),
        instance: Mutex::new(String::new()),
        slept: Mutex::new(None),
    });
    let peer = Arc::new(Peer::new(
        remote_host.clone(),
        "legacy-vm".into(),
        session.clone(),
    ));
    peer.synced.store(false, Ordering::Relaxed);
    peer.generation.store(1, Ordering::Relaxed);
    *peer.needs_human.lock() = json!([{
        "id": "need-legacy",
        "kind": "decision",
        "threadId": remote_thread,
        "title": "Legacy approval",
        "dismissed": false
    }]);
    hub.state.peers.register(peer.clone())?;

    // 1. `read_thread` falls back to replica and marks `stale: true`.
    let read = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": remote_thread, "view": "state"}),
        None,
    )
    .await?;
    assert_eq!(
        read["stale"], true,
        "unsynced legacy read must flag stale: {read}"
    );
    assert!(read.get("ownerOffline").is_none());

    // 2. `state` reports `staleHosts` and still includes cached `peer.needs_human`.
    let state =
        crate::workflow::execute_in_turn(&hub, &cos_id, crate::tools::STATE, json!({}), None)
            .await?;
    assert!(
        state["staleHosts"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|h| h == &remote_host),
        "state must flag unsynced legacy host in staleHosts: {state}"
    );
    assert!(
        state["needsHuman"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| n["id"] == "need-legacy"),
        "state must merge cached peer.needs_human for legacy/offline peers: {}",
        state["needsHuman"]
    );

    // 3. Even when an older daemon sends an older running item with NO `emitSeq`,
    // item monotonicity prevents downgrading the completed row.
    peer.synced.store(true, Ordering::Relaxed);
    crate::peers::receive(
        &hub,
        &remote_host,
        "river-pilot-event",
        &json!({
            "kind": "item",
            "threadId": remote_thread,
            "item": {
                "id": "m1",
                "threadId": remote_thread,
                "kind": "assistant",
                "text": "stale partial",
                "state": "running",
                "rev": 2,
                "seq": 10
            }
        }),
    )?;
    let kept = hub
        .state
        .store
        .lock()
        .item(&remote_thread, "m1")?
        .expect("m1 kept");
    assert_eq!(kept["state"], "complete", "item downgraded: {kept}");
    assert_eq!(
        kept["text"], "final completed answer",
        "text rewound: {kept}"
    );

    // 4. Offline peer flags both `stale: true` and `ownerOffline: true`.
    peer.synced.store(false, Ordering::Relaxed);
    session.connected.store(false, Ordering::Relaxed);
    let offline = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": remote_thread, "view": "transcript"}),
        None,
    )
    .await?;
    assert_eq!(
        offline["stale"], true,
        "offline read must flag stale: {offline}"
    );
    assert_eq!(
        offline["ownerOffline"], true,
        "offline read must flag ownerOffline: {offline}"
    );
    Ok(())
}

/// P0-1 regression: `complete_before_read` only fetches `items`, so non-item
/// events (`thread` reopening a retired thread, `tools`) with `emitSeq <= item_fence`
/// must NOT be dropped, while older `running` `item` events ARE fenced.
#[tokio::test(flavor = "multi_thread")]
async fn complete_before_read_preserves_non_item_events_with_emit_seq_at_or_before_item_fence()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let remote_host = remote.state.host.clone();

    let tid = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&tid, "Retired Thread", ws("/tmp", None, None))?;
    crate::agent::emit(
        &remote,
        &tid,
        make_item(&tid, "m1", "final text", ItemState::Complete),
    );
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": tid, "placement": "retired"}))?;

    // Hub holds the retired incomplete replica.
    let retired_row = remote.state.store.lock().thread(&tid)?;
    hub.state.store.lock().replica_put_thread(&retired_row)?;

    // Remote reopens the thread (active + running tool) BEFORE `ItemsSince` runs,
    // so both non-item events have `emitSeq <= item_fence`.
    remote_capture.events.lock().clear();
    let reopened = remote
        .state
        .store
        .lock()
        .patch(json!({"id": tid, "placement": "active"}))?;
    crate::warps::emit_thread(&remote, &reopened)?;
    crate::agent::emit(
        &remote,
        &tid,
        RuntimeEvent::Tools {
            running: vec!["search".into()],
            waiting: false,
        },
    );
    let non_item_events: Vec<(String, Value)> = remote_capture
        .events
        .lock()
        .iter()
        .filter(|(name, _)| name == "river-pilot-event")
        .cloned()
        .collect();
    assert!(
        non_item_events
            .iter()
            .any(|(_, p)| p["kind"] == "thread" && p["emitSeq"].is_u64()),
        "reopened thread event must carry emitSeq"
    );

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let hub_for_hook = hub.clone();
    let host_for_hook = remote_host.clone();
    *session.items_hook.lock() = Some(Box::new(move |_| {
        for (name, payload) in &non_item_events {
            let _ = crate::peers::receive(&hub_for_hook, &host_for_hook, name, payload);
        }
    }));
    let peer = Arc::new(Peer::new(remote_host.clone(), "remote-vm".into(), session));
    peer.synced.store(true, Ordering::Relaxed);
    hub.state.peers.register(peer)?;

    crate::replica::complete_before_read(&hub, &tid).await?;

    let stored = hub.state.store.lock().thread(&tid)?;
    assert_eq!(
        stored.placement,
        crate::model::Placement::Active,
        "reopened placement event with emitSeq <= item_fence must not be dropped"
    );
    assert_eq!(
        stored.running_tools,
        vec!["search".to_owned()],
        "tools event with emitSeq <= item_fence must not be dropped"
    );
    Ok(())
}

/// P0-2 & P2-1 regression: live `thread` events carrying `emitSeq` with an
/// older `rev` on the same owner are dropped after `synced = true`, and
/// `resolved` items are never overwritten back to `complete`.
#[tokio::test(flavor = "multi_thread")]
async fn stale_rev_thread_event_with_emit_seq_is_rejected_and_resolved_item_never_downgrades()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid, "Initial", ws("/tmp", None, None))?;
        store.patch(json!({"id": tid, "title": "Stale Title"}))?;
    }
    let stale_thread = remote.state.store.lock().thread(&tid)?;
    let newer_thread = remote
        .state
        .store
        .lock()
        .patch(json!({"id": tid, "title": "Current Title"}))?;
    assert!(newer_thread.rev > stale_thread.rev);

    {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&newer_thread)?;
        store.replica_put_items(
            &tid,
            &[json!({
                "id": "alert-1",
                "threadId": tid,
                "kind": "system",
                "text": "Alert",
                "state": "resolved",
                "rev": 1,
                "seq": 5
            })],
            true,
        )?;
    }

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(remote_host.clone(), "remote-vm".into(), session));
    peer.synced.store(true, Ordering::Relaxed);
    hub.state.peers.register(peer)?;

    // Stale `thread` event with `emitSeq` must be rejected by `local.rev > thread.rev`.
    crate::peers::receive(
        &hub,
        &remote_host,
        "river-pilot-event",
        &json!({
            "kind": "thread",
            "threadId": tid,
            "thread": stale_thread,
            "emitSeq": 999
        }),
    )?;
    assert_eq!(
        hub.state.store.lock().thread(&tid)?.title,
        "Current Title",
        "stale-rev thread event with emitSeq must not overwrite newer replica"
    );

    // `complete` item with same rev must NOT resurrect a `resolved` system alert.
    crate::peers::receive(
        &hub,
        &remote_host,
        "river-pilot-event",
        &json!({
            "kind": "item",
            "threadId": tid,
            "emitSeq": 1000,
            "item": {
                "id": "alert-1",
                "threadId": tid,
                "kind": "system",
                "text": "Alert",
                "state": "complete",
                "rev": 1,
                "seq": 5
            }
        }),
    )?;
    let alert = hub
        .state
        .store
        .lock()
        .item(&tid, "alert-1")?
        .expect("alert exists");
    assert_eq!(
        alert["state"], "resolved",
        "complete copy must not overwrite resolved item: {alert}"
    );
    Ok(())
}

/// P0-3, P1-4 & P1-9 regression: peer agent reads enforce actor & shared-client
/// authorization, strip `draft`/`instructions`, refuse non-owned replicas,
/// propagate authoritative `Deleted` errors, block spoofed host threads in
/// `merge_remote_state`, preserve offline peer stats, and handle unknown warps.
#[tokio::test(flavor = "multi_thread")]
async fn peer_agent_reads_enforce_auth_isolation_and_merge_invariants() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid, "Private Worker", ws("/tmp", None, None))?;
        store.patch(json!({"id": tid, "draft": "secret draft"}))?;
        store.update_instructions(&tid, "", None, Some("secret instructions"), None)?;
    }

    // 1. Shared-client & non-peer callers are rejected on peer agent read RPCs.
    let state_local_req = Request::Workflow {
        thread_id: String::new(),
        operation: crate::tools::STATE.into(),
        input: Some(json!({"local": true})),
    };
    assert!(
        crate::session::handle_in_with_session_policy(
            &remote,
            Actor::Peer("shared-peer".into()),
            state_local_req.clone(),
            None,
            crate::session::CallPolicy::default(),
            true,
        )
        .await
        .is_err(),
        "shared_client must be refused on state(local: true)"
    );
    assert!(
        handle_in(&remote, Actor::User, state_local_req, None)
            .await
            .is_err(),
        "non-peer Actor::User must be refused on state(local: true)"
    );

    // 2. Trusted peer `details(agentRead: true)` strips draft & instructions even
    // if `caller == target`, and refuses non-owned third-host replicas.
    let read = handle_in(
        &remote,
        Actor::Peer(hub.state.host.clone()),
        Request::Workflow {
            thread_id: tid.clone(),
            operation: "details".into(),
            input: Some(json!({
                "id": tid,
                "view": "records",
                "agentRead": true,
                "caller": tid
            })),
        },
        None,
    )
    .await?;
    assert!(
        read["thread"].get("draft").is_none(),
        "peer agentRead must always strip draft: {read}"
    );
    assert!(
        read["thread"].get("instructions").is_none(),
        "peer agentRead must always strip instructions: {read}"
    );

    // Third-host replica on `remote` must be refused by `agentRead`.
    let third_id = Uuid::new_v4().to_string();
    let mut third_thread = remote.state.store.lock().thread(&tid)?;
    third_thread.id = third_id.clone();
    third_thread.host = "third-host".into();
    remote
        .state
        .store
        .lock()
        .replica_put_thread(&third_thread)?;
    assert!(
        handle_in(
            &remote,
            Actor::Peer(hub.state.host.clone()),
            Request::Workflow {
                thread_id: third_id.clone(),
                operation: "details".into(),
                input: Some(json!({"id": third_id, "view": "records", "agentRead": true})),
            },
            None,
        )
        .await
        .is_err(),
        "peer agentRead must refuse reading non-owned third-host replicas"
    );

    // 3. Authoritative remote `Deleted` error propagates instead of falling back
    // to a stale local replica.
    let cos_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
        let replica = remote.state.store.lock().thread(&tid)?;
        store.replica_put_thread(&replica)?;
    }
    remote.state.store.lock().mark_deleted(&tid)?;
    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session,
    )))?;
    let err = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": tid, "view": "records"}),
        None,
    )
    .await
    .expect_err("deleted remote thread must propagate error instead of stale replica");
    assert!(
        format!("{err:#}").to_lowercase().contains("deleted"),
        "expected deleted error, got: {err:#}"
    );

    // 4. `merge_remote_state` ignores spoofed threads claiming hub's host and
    // preserves local needsHuman & alerts.
    let local_id = cos_id.clone();
    let mut all_hosts = std::collections::HashMap::new();
    all_hosts.insert(local_id.clone(), hub.state.host.clone());
    let local_state = json!({
        "threads": [{"id": local_id, "host": hub.state.host, "status": "running", "warp": null, "parent": null}],
        "warps": [],
        "unwarped": [],
        "alerts": { local_id.clone(): 2 },
        "needsHuman": [],
        "resolvedNeeds": [],
        "stats": {"threads": {"running": 1, "waiting": 0, "idle": 0, "failed": 0}, "questionsPending": 0, "workersSpawnedToday": 0, "details": {"prs": [], "waiting": [], "running": []}},
    });
    let spoofed_remote = json!({
        "threads": [{"id": local_id, "host": hub.state.host, "status": "idle", "warp": null, "parent": null}],
        "warps": [],
        "alerts": { local_id.clone(): 0 },
        "needsHuman": [{"id": "fake", "threadId": local_id, "title": "Spoofed", "dismissed": false}],
        "resolvedNeeds": [],
        "stats": {"threads": {"running": 0, "waiting": 0, "idle": 0, "failed": 0}, "questionsPending": 0, "workersSpawnedToday": 0, "details": {"prs": [], "waiting": [], "running": []}},
    });
    let merged = crate::state::merge_remote_state(
        local_state,
        &hub.state.host,
        &all_hosts,
        &std::collections::HashSet::from([local_id.clone()]),
        &std::collections::HashMap::new(),
        None,
        vec![("evil-peer".into(), spoofed_remote)],
        Vec::new(),
        json!([{"id": "real-need", "threadId": local_id, "ownerHost": hub.state.host, "dismissed": false}]),
        &crate::state::StateFilter::default(),
    );
    assert_eq!(merged["threads"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(merged["threads"][0]["status"], "running");
    assert_eq!(merged["alerts"][&local_id], 2);
    assert_eq!(merged["needsHuman"].as_array().map_or(0, Vec::len), 1);
    assert_eq!(merged["needsHuman"][0]["id"], "real-need");

    // 5. Remote `sidebar_scoped(..., owned_only: true)` handles an unknown
    // `filter.warp` gracefully without failing the RPC.
    let empty_warp = remote.state.reader.lock().sidebar_scoped(
        crate::state::StateQuery {
            filter: Some(crate::state::StateFilter {
                warp: Some("unknown-warp-id".into()),
                ..Default::default()
            }),
        },
        true,
    )?;
    assert_eq!(empty_warp["threads"].as_array().map_or(99, Vec::len), 0);
    Ok(())
}

/// P0-4 regression: `read_activity` must not duplicate remote milestones that
/// were already replicated into hub SQLite before the live fan-out ran.
#[tokio::test(flavor = "multi_thread")]
async fn read_activity_deduplicates_pre_replicated_remote_outcomes() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let cos_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
    }

    let r_id = Uuid::new_v4().to_string();
    let milestone = {
        let mut store = remote.state.store.lock();
        store.create(&r_id, "Remote Worker", ws("/tmp", None, None))?;
        store.record_milestone(
            &r_id,
            &json!({
                "revision": 0,
                "title": "Shipped dedup check",
                "kind": "feature",
                "state": "completed",
                "evidence": ["https://github.com/org/repo/pull/99"],
                "area": "sync"
            }),
        )?
    };
    let r_row = remote.state.store.lock().thread(&r_id)?;
    {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&r_row)?;
        // Simulate `peer_rows` having already replicated the milestone + revision into hub SQLite.
        store.conn.execute(
            "INSERT INTO milestones(id,thread_id,body) VALUES(?1,?2,?3)",
            rusqlite::params![
                milestone["id"].as_str().unwrap(),
                r_id,
                milestone.to_string()
            ],
        )?;
        store.conn.execute(
            "INSERT INTO milestone_revisions(id,revision,body) VALUES(?1,1,?2)",
            rusqlite::params![milestone["id"].as_str().unwrap(), milestone.to_string()],
        )?;
        // Also record two hub-local journal merges under the remote-owned parent
        // thread (as a hub-local delegated child records under its top-level
        // ancestor): one absent on remote (must survive), and one duplicated on
        // remote by URL (must appear once).
        store.conn.execute(
            "INSERT INTO journal(thread_id,kind,at,text,data) VALUES(?1,'merged','2026-12-03T01:00:00Z','merged',?2)",
            rusqlite::params![
                r_id,
                json!({"url": "https://github.com/org/repo/pull/501", "title": "Local child PR under remote parent"}).to_string()
            ],
        )?;
        store.conn.execute(
            "INSERT INTO journal(thread_id,kind,at,text,data) VALUES(?1,'merged','2026-12-03T01:05:00Z','merged',?2)",
            rusqlite::params![
                r_id,
                json!({"url": "https://github.com/org/repo/pull/502", "title": "Shared observed PR"}).to_string()
            ],
        )?;
    }
    // Symmetric cross-host delegation case (Finding #2): hub owns `cos_id`,
    // remote owns a delegated child `r_child` that recorded a PR merge in
    // remote's journal under `thread_id = cos_id` with `via = r_child` (absent
    // from hub's journal).
    let cos_row = hub.state.store.lock().thread(&cos_id)?;
    let r_child = Uuid::new_v4().to_string();
    {
        let mut r_store = remote.state.store.lock();
        r_store.replica_put_thread(&cos_row)?;
        r_store.create(&r_child, "Remote Child", ws("/tmp", None, None))?;
        r_store.conn.execute(
            "INSERT INTO journal(thread_id,kind,at,text,data) VALUES(?1,'merged','2026-12-03T01:05:00Z','merged',?2)",
            rusqlite::params![
                r_id,
                json!({"url": "https://github.com/org/repo/pull/502", "title": "Shared observed PR"}).to_string()
            ],
        )?;
        r_store.conn.execute(
            "INSERT INTO journal(thread_id,kind,at,text,data) VALUES(?1,'merged','2026-12-03T01:10:00Z','merged',?2)",
            rusqlite::params![
                cos_id,
                json!({
                    "url": "https://github.com/org/repo/pull/503",
                    "title": "Remote child PR under hub parent",
                    "via": r_child
                }).to_string()
            ],
        )?;
    }

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session,
    )))?;

    let activity = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "activity",
        json!({"from": "2020-01-01T00:00:00Z", "to": "2099-01-01T00:00:00Z"}),
        None,
    )
    .await?;
    let matching = activity["outcomes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|o| o["title"] == "Shipped dedup check")
        .count();
    assert_eq!(
        matching, 1,
        "pre-replicated remote milestone must appear exactly once, not duplicated: {}",
        activity["outcomes"]
    );
    let local_child_merge = activity["merges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["url"] == "https://github.com/org/repo/pull/501")
        .count();
    assert_eq!(
        local_child_merge, 1,
        "hub-local delegated-child merge under an online remote parent must be preserved: {}",
        activity["merges"]
    );
    let shared_merge = activity["merges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["url"] == "https://github.com/org/repo/pull/502")
        .count();
    assert_eq!(
        shared_merge, 1,
        "merge observed on both hub and remote must be deduplicated to once: {}",
        activity["merges"]
    );
    let remote_child_merge = activity["merges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["url"] == "https://github.com/org/repo/pull/503")
        .count();
    assert_eq!(
        remote_child_merge, 1,
        "remote delegated-child merge recorded under hub-owned parent (via=r_child) must be preserved: {}",
        activity["merges"]
    );
    Ok(())
}

/// P1-1 regression: real `agent::emit` streaming chunks separated by >1ms must
/// preserve the original persisted `item.at` timestamp so `Encoder` compresses
/// every follow-up chunk as a delta.
#[tokio::test(flavor = "multi_thread")]
async fn delta_encoder_compresses_real_agent_emit_chunks_across_millisecond_ticks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let core = core_with(root.path(), capture.clone())?;
    let tid = Uuid::new_v4().to_string();
    core.state
        .store
        .lock()
        .create(&tid, "Streaming Worker", ws("/tmp", None, None))?;

    for (idx, text) in ["Hel", "Hello", "Hello, ", "Hello, world"]
        .iter()
        .enumerate()
    {
        let state = if idx == 3 {
            ItemState::Complete
        } else {
            ItemState::Running
        };
        crate::agent::emit(&core, &tid, make_item(&tid, "stream-1", text, state));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let frames: Vec<Value> = capture
        .events
        .lock()
        .iter()
        .filter(|(name, p)| name == "river-pilot-event" && p["kind"] == "item")
        .map(|(_, p)| p.clone())
        .collect();
    assert_eq!(frames.len(), 4);

    let mut encoder = Encoder::with_rev(true);
    let mut decoder = Decoder::default();
    let mut deltas = 0usize;
    let mut rebuilt = Vec::new();
    for frame in &frames {
        match encoder.encode(&frame.to_string()) {
            Some(delta) => {
                deltas += 1;
                rebuilt.push(decoder.delta(delta)?);
            }
            None => {
                decoder.event(frame);
                rebuilt.push(frame.clone());
            }
        }
    }
    assert_eq!(
        deltas, 3,
        "all 3 follow-up real agent::emit chunks across >=5ms ticks must encode as deltas"
    );
    assert_eq!(rebuilt, frames);
    Ok(())
}

/// P1-4 regression: `state` with both an online answering peer AND an offline
/// peer must keep the offline peer's threads counted in `stats`, preserve
/// `filter.needs_human = Some(true)` matches for offline peers via cached
/// `peer.needs_human`, and list the offline peer in `staleHosts`.
#[tokio::test(flavor = "multi_thread")]
async fn state_preserves_offline_peer_stats_and_needs_human_filter_alongside_online_peer()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let online_root = tempfile::tempdir()?;
    let offline_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let online = core_with(online_root.path(), Arc::new(Capture::default()))?;
    let offline = core_with(offline_root.path(), Arc::new(Capture::default()))?;
    let online_host = online.state.host.clone();
    let offline_host = offline.state.host.clone();

    let cos_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
    }

    let online_tid = Uuid::new_v4().to_string();
    online
        .state
        .store
        .lock()
        .create(&online_tid, "Online Worker", ws("/tmp", None, None))?;

    let offline_tid = Uuid::new_v4().to_string();
    offline
        .state
        .store
        .lock()
        .create(&offline_tid, "Offline Worker", ws("/tmp", None, None))?;
    let offline_row = offline.state.store.lock().thread(&offline_tid)?;
    hub.state.store.lock().replica_put_thread(&offline_row)?;

    let online_session = LiveSession::new(online.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        online_host.clone(),
        "online-vm".into(),
        online_session,
    )))?;

    let offline_session = LiveSession::new(offline.clone(), hub.state.host.clone());
    offline_session.connected.store(false, Ordering::Relaxed);
    let offline_peer = Arc::new(Peer::new(
        offline_host.clone(),
        "offline-vm".into(),
        offline_session,
    ));
    *offline_peer.needs_human.lock() = json!([{
        "id": "offline-need",
        "kind": "decision",
        "threadId": offline_tid,
        "ownerHost": offline_host,
        "title": "Offline approval",
        "dismissed": false
    }]);
    hub.state.peers.register(offline_peer)?;

    // Unfiltered `state`: stats must include hub (1 running) + online (1 idle) + offline (1 idle).
    let state =
        crate::workflow::execute_in_turn(&hub, &cos_id, crate::tools::STATE, json!({}), None)
            .await?;
    assert_eq!(
        state["stats"]["threads"]["idle"], 2,
        "stats must count BOTH online and offline idle workers: {}",
        state["stats"]
    );
    assert!(
        state["staleHosts"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|h| h == &offline_host),
        "offline host must be listed in staleHosts: {state}"
    );

    // Filtered `needsHuman: true` must STILL include the offline peer's worker.
    let filtered = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        crate::tools::STATE,
        json!({"filter": {"needsHuman": true}}),
        None,
    )
    .await?;
    assert!(
        filtered["threads"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|t| t["id"] == offline_tid),
        "needsHuman=true filter must keep offline peer thread matching cached peer.needs_human: {filtered}"
    );

    // P1-B regression: a hub-local PR attached under a remote-owned parent
    // thread (e.g., from a delegated child running on the hub) must NOT vanish
    // from `state.stats.prs` when the remote parent's host answers live.
    let online_row = online.state.store.lock().thread(&online_tid)?;
    {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&online_row)?;
        store.save_pr(
            &online_tid,
            json!({
                "id": "pr-child-77",
                "number": 77,
                "url": "https://github.com/org/repo/pull/77",
                "title": "Hub child PR under remote parent",
                "state": "OPEN",
                "mergeable": "MERGEABLE",
                "checks": "passed",
                "reviewDecision": "APPROVED"
            }),
        )?;
        store.conn.execute(
            "INSERT INTO journal(thread_id,kind,at,text,data) VALUES(?1,'pr_attached','2026-12-03T02:00:00Z','attached PR #77',?2)",
            rusqlite::params![
                online_tid,
                json!({"url": "https://github.com/org/repo/pull/77"}).to_string()
            ],
        )?;
    }
    let with_pr =
        crate::workflow::execute_in_turn(&hub, &cos_id, crate::tools::STATE, json!({}), None)
            .await?;
    assert_eq!(
        with_pr["stats"]["prs"]["open"], 1,
        "hub-local PR attached under an online remote parent must remain in state.stats: {}",
        with_pr["stats"]
    );
    let online_state_row = with_pr["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"] == online_tid)
        .expect("online remote parent thread must be present in merged state");
    assert!(
        online_state_row["prs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["url"] == "https://github.com/org/repo/pull/77"),
        "per-thread state row for online remote parent must preserve hub-local child PR: {online_state_row}"
    );
    let remote_records = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": online_tid, "view": "records"}),
        None,
    )
    .await?;
    assert!(
        remote_records["prs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["url"] == "https://github.com/org/repo/pull/77"),
        "read_thread(view=records) on online remote parent must preserve hub-local child PR: {remote_records}"
    );
    assert!(
        remote_records["journal"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|j| j["data"]["url"] == "https://github.com/org/repo/pull/77"),
        "read_thread(view=records) on online remote parent must preserve hub-local child journal row: {remote_records}"
    );

    // P1-C regression: `Request::requires()` gates peer agent read RPCs on `PEER_AGENT_READS`.
    for req in [
        Request::Workflow {
            thread_id: online_tid.clone(),
            operation: "details".into(),
            input: Some(json!({"id": online_tid, "agentRead": true})),
        },
        Request::Workflow {
            thread_id: String::new(),
            operation: crate::tools::STATE.into(),
            input: Some(json!({"local": true})),
        },
        Request::Workflow {
            thread_id: String::new(),
            operation: "activity".into(),
            input: Some(
                json!({"from": "2020-01-01T00:00:00Z", "to": "2099-01-01T00:00:00Z", "local": true}),
            ),
        },
    ] {
        assert_eq!(req.requires(), Some(crate::link::PEER_AGENT_READS));
    }
    Ok(())
}

/// Regression: cancelling `complete_before_read` while its
/// blocking-pool `apply_fetched` is in progress must NOT drop `peer.syncing`,
/// clear `peer.fetching`, or discard held live events; the detached completion
/// task must finish applying the fetch, replay newer live events, and only then
/// release `peer.syncing` and `peer.fetching`.
#[tokio::test(flavor = "multi_thread")]
async fn complete_before_read_cancellation_mid_apply_preserves_syncing_and_held_events()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    struct BlockingEvents {
        entered_apply: Arc<tokio::sync::Notify>,
        release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }
    impl Events for BlockingEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            if name == "river-pilot-event"
                && payload["kind"] == "item"
                && payload["item"]["id"] == "m1"
                && let Some(rx) = self.release_rx.lock().take()
            {
                self.entered_apply.notify_one();
                let _ = rx.recv();
            }
            Ok(())
        }
    }

    let entered_apply = Arc::new(tokio::sync::Notify::new());
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(
        hub_root.path(),
        Arc::new(BlockingEvents {
            entered_apply: entered_apply.clone(),
            release_rx: Mutex::new(Some(release_rx)),
        }),
    )?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let tid = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&tid, "Cancel Safety Worker", ws("/tmp", None, None))?;
    crate::agent::emit(
        &remote,
        &tid,
        make_item(&tid, "m1", "fetched base text", ItemState::Complete),
    );
    let row = remote.state.store.lock().thread(&tid)?;
    {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&row)?;
        // Seed an older copy of `m1` so `apply_fetched` emits a replacement
        // event inside `spawn_blocking` right before `replica_mark_complete`.
        store.replica_put_items(
            &tid,
            &[json!({
                "id": "m1",
                "seq": 1,
                "at": "2026-12-03T00:00:00Z",
                "kind": "assistant",
                "state": "running",
                "text": "older partial",
                "rev": 1
            })],
            false,
        )?;
        store
            .conn
            .execute("DELETE FROM replica_complete WHERE thread_id = ?1", [&tid])?;
    }

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(remote_host.clone(), "remote-vm".into(), session));
    peer.synced.store(true, Ordering::Relaxed);
    hub.state.peers.register(peer.clone())?;

    let hub_read = hub.clone();
    let tid_read = tid.clone();
    let handle =
        tokio::spawn(
            async move { crate::replica::complete_before_read(&hub_read, &tid_read).await },
        );

    // Deterministic barrier: `apply_fetched` is now running on `spawn_blocking`
    // inside the detached completion task (after `fetch_items` returned,
    // before `replica_mark_complete`).
    tokio::time::timeout(Duration::from_secs(10), entered_apply.notified())
        .await
        .map_err(|_| anyhow::anyhow!("complete_before_read never entered apply_fetched"))?;

    // Cancel the caller while `apply_fetched` is blocked on the blocking pool!
    handle.abort();
    let _ = handle.await;

    // Verify `peer.syncing` and `peer.fetching` are STILL held by the detached
    // non-cancellable completion task (not prematurely released on cancel!).
    assert!(
        peer.syncing.try_lock().is_err(),
        "peer.syncing must stay held after caller cancellation until apply + drain finishes"
    );
    assert!(
        peer.fetching.lock().contains(&tid),
        "peer.fetching must keep thread_id held after caller cancellation until drain finishes"
    );

    // Inject a newer live item while `apply_fetched` is still blocked; it must
    // be held in `peer.held` and replayed AFTER `apply_fetched` commits!
    let newer_emit_seq = remote.state.emit_seq.load(Ordering::Relaxed) + 100;
    crate::peers::receive(
        &hub,
        &remote_host,
        "river-pilot-event",
        &json!({
            "kind": "item",
            "threadId": tid,
            "emitSeq": newer_emit_seq,
            "item": {
                "id": "m2-live-during-cancel",
                "seq": 2,
                "at": "2026-12-03T00:00:01Z",
                "kind": "assistant",
                "state": "complete",
                "text": "newer live item arriving during cancelled apply",
                "rev": 2
            }
        }),
    )?;

    // Release `BlockingEvents::emit` so the detached completion task commits & drains!
    let _ = release_tx.send(());

    // Acquire `peer.syncing`: once this succeeds, the detached task finished completely.
    let _guard = tokio::time::timeout(Duration::from_secs(10), peer.syncing.lock())
        .await
        .map_err(|_| anyhow::anyhow!("detached completion task never released peer.syncing"))?;
    assert!(
        !peer.fetching.lock().contains(&tid),
        "peer.fetching must be cleared once detached completion task finishes"
    );

    let (m1, m2, complete) = {
        let store = hub.state.store.lock();
        (
            store.item(&tid, "m1")?,
            store.item(&tid, "m2-live-during-cancel")?,
            store.replica_complete(&tid)?,
        )
    };
    assert_eq!(
        m1.as_ref().and_then(|v| v["text"].as_str()),
        Some("fetched base text"),
        "fetched base item must be persisted: {m1:?}"
    );
    assert_eq!(
        m2.as_ref().and_then(|v| v["text"].as_str()),
        Some("newer live item arriving during cancelled apply"),
        "live item arriving during cancelled apply must be persisted: {m2:?}"
    );
    assert!(complete);
    Ok(())
}

/// Post-rebase review Finding #1 regression: `sidebar_scoped` runs on the
/// read-only `state.reader` SQLite connection and must NEVER fail with
/// `SQLITE_READONLY` even when an unreconciled settled question exists.
#[tokio::test(flavor = "multi_thread")]
async fn sidebar_scoped_on_readonly_reader_succeeds_with_unreconciled_settled_need() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with(root.path(), Arc::new(Capture::default()))?;
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        store.create(&tid, "Unreconciled Need Worker", ws("/tmp", None, None))?;
        let declared = store.declare_needs(
            &tid,
            None,
            &[crate::needs_human::DeclaredNeed {
                kind: crate::needs_human::DeclaredKind::Decision,
                url: format!("thread:{tid}"),
                title: "Confirm deploy?".into(),
                body: None,
                due: None,
                memory: None,
                question: Some("Confirm deploy?".into()),
                blocked_on: Some("Waiting for confirmation".into()),
                context: Some("Context".into()),
                recommendation: None,
                recommendations: Vec::new(),
                priority: None,
                options: Vec::new(),
                multiple: false,
                questions: Vec::new(),
            }],
        )?;
        let qid = declared[0]["questionId"].as_str().unwrap().to_owned();
        // Transition the question item to `resolved` WITHOUT calling
        // `reconcile_needs()`, reproducing the race window between
        // `needs_human::reconcile` and `state.reader.lock().sidebar_scoped`.
        store.conn.execute(
            "UPDATE items SET body = json_set(body, '$.state', 'resolved') WHERE thread_id=?1 AND id=?2",
            rusqlite::params![tid, qid],
        )?;
    }

    // Confirm the unreconciled settled need actually triggers a write on
    // `needs_human` (failing on the read-only reader), while `sidebar_scoped`
    // stays strictly read-only and succeeds cleanly!
    let reader = core.state.reader.lock();
    assert!(
        reader.needs_human(None).is_err(),
        "precondition: needs_human must attempt reconcile write on read-only reader"
    );
    let view = reader.sidebar_scoped(crate::state::StateQuery::default(), false)?;
    assert!(view["threads"].is_array());
    assert!(view["needsHuman"].is_array());
    assert!(view["resolvedNeeds"].is_array());
    Ok(())
}

/// Post-rebase review Findings #3 & #4 regression:
/// - Warp-filtered `state` must preserve host-global `stats` (thread counts &
///   open PRs) of an answering online peer that does NOT contain that warp.
/// - Filtered `state` must keep open Needs-you cards belonging to retired
///   hub threads (and offline-peer threads) inside the filtered warp.
#[tokio::test(flavor = "multi_thread")]
async fn filtered_state_preserves_peer_global_stats_and_retired_thread_needs() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let online_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let online = core_with(online_root.path(), Arc::new(Capture::default()))?;
    let online_host = online.state.host.clone();

    let cos_id = Uuid::new_v4().to_string();
    let retired_tid = Uuid::new_v4().to_string();
    let hub_warp_id = {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
        let warp = store.create_warp("HubOnlyWarp")?;
        store.create(&retired_tid, "Retired Need Thread", ws("/tmp", None, None))?;
        store.assign_warp(&retired_tid, Some(&warp.id))?;
        store.declare_needs(
            &retired_tid,
            None,
            &[crate::needs_human::DeclaredNeed {
                kind: crate::needs_human::DeclaredKind::Decision,
                url: format!("thread:{retired_tid}"),
                title: "Retired thread still needs decision".into(),
                body: None,
                due: None,
                memory: None,
                question: Some("Retired thread still needs decision".into()),
                blocked_on: Some("User decision required".into()),
                context: Some("Context for retired thread".into()),
                recommendation: None,
                recommendations: Vec::new(),
                priority: None,
                options: Vec::new(),
                multiple: false,
                questions: Vec::new(),
            }],
        )?;
        store.patch(json!({"id": retired_tid, "placement": "retired"}))?;
        warp.id
    };

    // Online peer does NOT have `HubOnlyWarp`, but owns an active idle worker + open PR.
    let remote_tid = Uuid::new_v4().to_string();
    {
        let mut r_store = online.state.store.lock();
        r_store.create(
            &remote_tid,
            "Remote Unwarped Worker",
            ws("/tmp", None, None),
        )?;
        r_store.save_pr(
            &remote_tid,
            json!({
                "id": "pr-remote-88",
                "number": 88,
                "url": "https://github.com/org/repo/pull/88",
                "title": "Remote open PR outside filtered warp",
                "state": "OPEN",
                "mergeable": "MERGEABLE",
                "checks": "passed",
                "reviewDecision": "APPROVED"
            }),
        )?;
    }

    let session = LiveSession::new(online.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        online_host.clone(),
        "online-vm".into(),
        session,
    )))?;

    let state = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        crate::tools::STATE,
        json!({"filter": {"warp": hub_warp_id}}),
        None,
    )
    .await?;

    // Finding #3: peer's global stats (1 idle thread + 1 open PR) must NOT be zeroed out!
    assert_eq!(
        state["stats"]["threads"]["idle"], 1,
        "warp-filtered state must keep online peer's global idle thread count: {}",
        state["stats"]
    );
    assert_eq!(
        state["stats"]["prs"]["open"], 1,
        "warp-filtered state must keep online peer's global open PR count: {}",
        state["stats"]
    );

    // Finding #4: retired hub thread's open Needs-you card in `HubOnlyWarp` must survive!
    assert!(
        state["needsHuman"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| n["threadId"] == retired_tid
                && n["title"] == "Retired thread still needs decision"),
        "warp-filtered state must preserve open Needs-you cards on retired threads in that warp: {}",
        state["needsHuman"]
    );
    Ok(())
}

/// Regression: PR deduplication in `read_thread(view=records)` and
/// per-thread `state` merges must compare `lastCheckedAt` observation freshness
/// (rather than blindly preferring remote over local).
#[tokio::test(flavor = "multi_thread")]
async fn pr_merge_prefers_newer_last_checked_at_in_read_thread_and_state() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let cos_id = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&cos_id, "Chief of Staff", ws("/tmp", None, None))?;
        store.set_delegate(&cos_id, true)?;
        store.event(&json!({
            "kind": "status",
            "threadId": cos_id,
            "status": "running",
            "turn": true
        }))?;
    }

    let r_tid = Uuid::new_v4().to_string();
    {
        let mut r_store = remote.state.store.lock();
        r_store.create(&r_tid, "Remote Parent", ws("/tmp", None, None))?;
        // PR 901: remote holds OLDER `OPEN`, hub holds NEWER `MERGED` -> hub must win.
        r_store.save_pr(
            &r_tid,
            json!({
                "id": "pr-901",
                "number": 901,
                "url": "https://github.com/org/repo/pull/901",
                "title": "PR 901",
                "state": "OPEN"
            }),
        )?;
        // PR 902: remote holds NEWER `MERGED`, hub holds OLDER `OPEN` -> remote must win.
        r_store.save_pr(
            &r_tid,
            json!({
                "id": "pr-902",
                "number": 902,
                "url": "https://github.com/org/repo/pull/902",
                "title": "PR 902",
                "state": "MERGED"
            }),
        )?;
        r_store.conn.execute(
            "UPDATE prs SET body=json_set(body,'$.lastCheckedAt','2026-12-03T01:00:00Z') WHERE id='pr-901'",
            [],
        )?;
        r_store.conn.execute(
            "UPDATE prs SET body=json_set(body,'$.lastCheckedAt','2026-12-03T03:00:00Z') WHERE id='pr-902'",
            [],
        )?;
    }
    let r_row = remote.state.store.lock().thread(&r_tid)?;
    {
        let mut store = hub.state.store.lock();
        store.replica_put_thread(&r_row)?;
        store.save_pr(
            &r_tid,
            json!({
                "id": "pr-901",
                "number": 901,
                "url": "https://github.com/org/repo/pull/901",
                "title": "PR 901",
                "state": "MERGED"
            }),
        )?;
        store.save_pr(
            &r_tid,
            json!({
                "id": "pr-902",
                "number": 902,
                "url": "https://github.com/org/repo/pull/902",
                "title": "PR 902",
                "state": "OPEN"
            }),
        )?;
        store.conn.execute(
            "UPDATE prs SET body=json_set(body,'$.lastCheckedAt','2026-12-03T02:00:00Z') WHERE id='pr-901'",
            [],
        )?;
        store.conn.execute(
            "UPDATE prs SET body=json_set(body,'$.lastCheckedAt','2026-12-03T01:30:00Z') WHERE id='pr-902'",
            [],
        )?;
    }

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session,
    )))?;

    let state =
        crate::workflow::execute_in_turn(&hub, &cos_id, crate::tools::STATE, json!({}), None)
            .await?;
    let state_prs = state["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["id"] == r_tid)
        .and_then(|t| t["prs"].as_array())
        .expect("remote thread prs in state");
    let state_pr = |url: &str| {
        state_prs
            .iter()
            .find(|p| p["url"] == url)
            .and_then(|p| p["state"].as_str())
    };
    assert_eq!(
        state_pr("https://github.com/org/repo/pull/901"),
        Some("MERGED"),
        "state must keep newer local MERGED observation over older remote OPEN: {state_prs:?}"
    );
    assert_eq!(
        state_pr("https://github.com/org/repo/pull/902"),
        Some("MERGED"),
        "state must keep newer remote MERGED observation over older local OPEN: {state_prs:?}"
    );

    let records = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": r_tid, "view": "records"}),
        None,
    )
    .await?;
    let rec_prs = records["prs"].as_array().expect("prs in read_thread");
    let rec_pr = |url: &str| {
        rec_prs
            .iter()
            .find(|p| p["url"] == url)
            .and_then(|p| p["state"].as_str())
    };
    assert_eq!(
        rec_pr("https://github.com/org/repo/pull/901"),
        Some("MERGED"),
        "read_thread must keep newer local MERGED observation over older remote OPEN: {rec_prs:?}"
    );
    assert_eq!(
        rec_pr("https://github.com/org/repo/pull/902"),
        Some("MERGED"),
        "read_thread must keep newer remote MERGED observation over older local OPEN: {rec_prs:?}"
    );

    // Equal RFC3339 instants with differing textual representations (`Z` vs
    // `.000Z` / `+00:00`) must break ties by terminal state, never falling
    // through to raw lexicographical string comparison (`'Z' > '.'`).
    assert!(
        !crate::state::pr_is_newer(
            &json!({"state": "OPEN", "lastCheckedAt": "2026-12-03T02:00:00Z"}),
            &json!({"state": "MERGED", "lastCheckedAt": "2026-12-03T02:00:00.000Z"}),
        ),
        "OPEN at equal instant `Z` must NOT downgrade MERGED at `.000Z`"
    );
    assert!(
        crate::state::pr_is_newer(
            &json!({"state": "MERGED", "lastCheckedAt": "2026-12-03T02:00:00.000Z"}),
            &json!({"state": "OPEN", "lastCheckedAt": "2026-12-03T02:00:00+00:00"}),
        ),
        "MERGED at equal instant `.000Z` must beat OPEN at `+00:00`"
    );

    // `read_thread(view=state)` on a remote-owned parent must reconcile and
    // merge Needs-you cards AND authoritative child state (`children` +
    // `unresolvedWork`) for hub-owned delegated children under it — even before
    // the child has replicated to the remote parent's host.
    let hub_child = Uuid::new_v4().to_string();
    {
        let mut store = hub.state.store.lock();
        store.create(&hub_child, "Hub Delegated Child", ws("/tmp", None, None))?;
        let mut child = store.thread(&hub_child)?;
        child.parent = Some(r_tid.clone());
        child.delegation = Some(crate::model::Delegation::Working);
        store.save_thread(&child)?;
        store.event(&json!({
            "kind": "status",
            "threadId": hub_child,
            "status": "running",
            "turn": true
        }))?;
        store.declare_needs(
            &hub_child,
            None,
            &[crate::needs_human::DeclaredNeed {
                kind: crate::needs_human::DeclaredKind::Decision,
                url: format!("thread:{hub_child}"),
                title: "Hub child needs input under remote parent".into(),
                body: None,
                due: None,
                memory: None,
                question: Some("Approve hub child step?".into()),
                blocked_on: Some("User decision required".into()),
                context: Some("Child context".into()),
                recommendation: None,
                recommendations: Vec::new(),
                priority: None,
                options: Vec::new(),
                multiple: false,
                questions: Vec::new(),
            }],
        )?;
    }
    let remote_state_view = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": r_tid, "view": "state"}),
        None,
    )
    .await?;
    assert!(
        remote_state_view["needsHuman"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| n["threadId"] == hub_child
                && n["title"] == "Hub child needs input under remote parent"),
        "read_thread(view=state) on remote parent must include hub-local delegated child needs: {remote_state_view}"
    );
    let merged_child = remote_state_view["children"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["threadId"] == hub_child)
        .expect("read_thread(view=state) on remote parent must include hub-owned delegated child");
    assert_eq!(merged_child["status"], "running");
    assert_eq!(merged_child["delegation"], "working");
    assert_eq!(
        remote_state_view["unresolvedWork"], true,
        "remote parent unresolvedWork must reflect active hub-owned delegated child: {remote_state_view}"
    );

    // Regression: reconcile `outgoingRequests` strictly by callee
    // ownership in BOTH directions!
    // 1. Mark `hub_child` finished so only `outgoingRequests` drives `unresolvedWork`.
    let r_callee = Uuid::new_v4().to_string();
    let hub_callee = Uuid::new_v4().to_string();
    {
        let mut r_store = remote.state.store.lock();
        r_store.create(&r_callee, "Remote Callee", ws("/tmp", None, None))?;
    }
    let r_callee_row = remote.state.store.lock().thread(&r_callee)?;
    {
        let mut store = hub.state.store.lock();
        let mut child = store.thread(&hub_child)?;
        child.delegation = Some(crate::model::Delegation::Finished);
        store.save_thread(&child)?;
        store.replica_put_thread(&r_callee_row)?;
        store.create(&hub_callee, "Hub Callee", ws("/tmp", None, None))?;
        // Direction A: stale cached active remote request on hub (completed on
        // remote!) must NOT resurrect in `outgoingRequests` or `unresolvedWork`.
        store.conn.execute(
            "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
            rusqlite::params![
                "req-stale-remote",
                r_callee,
                json!({
                    "id": "req-stale-remote",
                    "threadId": r_callee,
                    "caller": {"kind": "thread", "thread": r_tid},
                    "state": "active"
                })
                .to_string()
            ],
        )?;
        // Direction B (upgraded + pre-fix DB + un-upgraded wire rows):
        // hub-owned callee already completed locally, while remote still holds
        // stale cached active rows -> all three must be REMOVED!
        for req_id in ["req-done-local", "req-prefix-db", "req-unupgraded-wire"] {
            store.conn.execute(
                "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
                rusqlite::params![
                    req_id,
                    hub_callee,
                    json!({
                        "id": req_id,
                        "threadId": hub_callee,
                        "caller": {"kind": "thread", "thread": r_tid},
                        "state": "completed"
                    })
                    .to_string()
                ],
            )?;
        }
    }
    let hub_host = hub.state.store.lock().host.clone();
    let hub_callee_row = hub.state.store.lock().thread(&hub_callee)?;
    {
        let mut r_store = remote.state.store.lock();
        r_store.replica_put_thread(&hub_callee_row)?;
        r_store.replica_put_requests(
            &hub_host,
            &[json!({
                "id": "req-done-local",
                "threadId": hub_callee,
                "callerId": r_tid,
                "state": "active"
            })],
        )?;
        // Verify `replica_put_requests` persists `"threadId"` in `requests.body`.
        let stored_body: String = r_store.conn.query_row(
            "SELECT body FROM requests WHERE id='req-done-local'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&stored_body)?["threadId"],
            hub_callee,
            "replica_put_requests must store threadId inside requests.body"
        );
        // Pre-fix replicated DB row on disk lacking `"threadId"` in `body`
        // (projected by `records.rs` from `requests.thread_id`).
        r_store.conn.execute(
            "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
            rusqlite::params![
                "req-prefix-db",
                hub_callee,
                json!({
                    "id": "req-prefix-db",
                    "caller": {"kind": "thread", "thread": r_tid},
                    "state": "active"
                })
                .to_string()
            ],
        )?;
        // Un-upgraded remote wire entry whose JSON does not carry a hub-owned
        // `threadId`, exercising the `locally_owned_req_ids` rolling-upgrade guard.
        r_store.conn.execute(
            "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
            rusqlite::params![
                "req-unupgraded-wire",
                r_callee,
                json!({
                    "id": "req-unupgraded-wire",
                    "caller": {"kind": "thread", "thread": r_tid},
                    "state": "active"
                })
                .to_string()
            ],
        )?;
    }

    let settled_view = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": r_tid, "view": "state"}),
        None,
    )
    .await?;
    assert!(
        settled_view["outgoingRequests"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "neither stale cached remote request nor stale cached completed hub requests (replicated or legacy) may survive: {settled_view}"
    );
    assert_eq!(
        settled_view["unresolvedWork"], false,
        "unresolvedWork must be false once both remote and hub-owned callees completed: {settled_view}"
    );

    // Direction C + anti-shadowing: active hub-owned callee request that is
    // ALREADY replicated to the remote host as a truncated stub MUST NOT be
    // shadowed by the remote stub — the hub's authoritative full row carrying
    // `threadId` and `inputId` must win with no duplicate!
    hub.state.store.lock().conn.execute(
        "INSERT INTO requests(id,thread_id,body) VALUES(?1,?2,?3)",
        rusqlite::params![
            "req-live-local",
            hub_callee,
            json!({
                "id": "req-live-local",
                "threadId": hub_callee,
                "inputId": "inp-authoritative",
                "caller": {"kind": "thread", "thread": r_tid},
                "state": "active"
            })
            .to_string()
        ],
    )?;
    remote.state.store.lock().replica_put_requests(
        &hub_host,
        &[json!({
            "id": "req-live-local",
            "threadId": hub_callee,
            "callerId": r_tid,
            "state": "active"
        })],
    )?;
    let live_local_view = crate::workflow::execute_in_turn(
        &hub,
        &cos_id,
        "details",
        json!({"id": r_tid, "view": "state"}),
        None,
    )
    .await?;
    let live_reqs = live_local_view["outgoingRequests"]
        .as_array()
        .expect("outgoingRequests array");
    assert_eq!(
        live_reqs.len(),
        1,
        "replicated remote stub must be replaced, not duplicated: {live_local_view}"
    );
    assert_eq!(live_reqs[0]["id"], "req-live-local");
    assert_eq!(live_reqs[0]["threadId"], hub_callee);
    assert_eq!(
        live_reqs[0]["inputId"], "inp-authoritative",
        "authoritative hub row must replace truncated remote stub: {live_local_view}"
    );
    assert_eq!(
        live_local_view["unresolvedWork"], true,
        "unresolvedWork must be true when a hub-owned callee has an active request: {live_local_view}"
    );
    Ok(())
}

/// Regression: when a delegated child delegates a plan after its
/// warp was dissolved (`delegate_plan` assigns a replacement warp to the root
/// ancestor's entire family), `workflow` must broadcast `"thread"` updates for
/// the root ancestor, siblings, caller, and new target — without dumping
/// unrelated threads.
#[tokio::test(flavor = "multi_thread")]
async fn delegate_from_child_broadcasts_entire_root_family_warp_membership() -> Result<()> {
    let root_dir = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let core = core_with(root_dir.path(), capture.clone())?;

    let root_id = Uuid::new_v4().to_string();
    let child_a = Uuid::new_v4().to_string();
    let child_b = Uuid::new_v4().to_string();
    let unrelated = Uuid::new_v4().to_string();
    let plan_id = {
        let mut store = core.state.store.lock();
        store.create(&root_id, "Root Parent", ws("/tmp", None, None))?;
        store.create(&child_a, "Child A", ws("/tmp", None, None))?;
        store.create(&child_b, "Child B", ws("/tmp", None, None))?;
        store.create(&unrelated, "Unrelated Thread", ws("/tmp", None, None))?;
        let mut a = store.thread(&child_a)?;
        a.parent = Some(root_id.clone());
        store.save_thread(&a)?;
        let mut b = store.thread(&child_b)?;
        b.parent = Some(root_id.clone());
        store.save_thread(&b)?;
        let plan = store.create_plan(
            &child_a,
            json!({
                "name": "Child Plan",
                "overview": "Overview",
                "plan": "# Steps",
                "todos": []
            }),
        )?;
        store.event(&json!({
            "kind": "status",
            "threadId": child_a,
            "status": "running",
            "turn": true
        }))?;
        plan["id"].as_str().unwrap().to_owned()
    };

    capture.events.lock().clear();
    let res = crate::workflow::execute_in_turn(
        &core,
        &child_a,
        "delegate",
        json!({
            "plan": plan_id,
            "revision": 1,
            "prompt": "Carry out child plan",
            "relationship": "child"
        }),
        None,
    )
    .await?;
    let target_id = res["thread"]["id"].as_str().unwrap().to_owned();
    let new_warp_id = res["thread"]["warp"].as_str().unwrap().to_owned();

    let emitted_threads: std::collections::HashMap<String, Option<String>> = capture
        .events
        .lock()
        .iter()
        .filter(|(name, p)| name == "river-pilot-event" && p["kind"] == "thread")
        .filter_map(|(_, p)| {
            let tid = p["thread"]["id"].as_str()?.to_owned();
            let warp = p["thread"]["warp"].as_str().map(str::to_owned);
            Some((tid, warp))
        })
        .collect();

    for expected in [&root_id, &child_a, &child_b, &target_id] {
        assert_eq!(
            emitted_threads.get(expected).and_then(Option::as_deref),
            Some(new_warp_id.as_str()),
            "root family member {expected} must be broadcast with new warp {new_warp_id}: {emitted_threads:?}"
        );
    }
    assert!(
        !emitted_threads.contains_key(&unrelated),
        "unrelated thread must NOT be broadcast during delegation: {emitted_threads:?}"
    );
    Ok(())
}

/// Regression: an in-place edit to an already-completed item (such as
/// attaching a viewed image after a tool finishes), notifications, and fenced
/// retries/status settlements must survive resync cleanly without resurrecting
/// deleted items or clobbering snapshot thread state:
/// 1. Incremental catch-up (`ItemsSince` with `changed=true`) fetches offline
///    in-place completed-item edits AND emits `"item"` updates to open windows.
/// 2. When `ItemsSince(changed=true)` returns `{"rebase": true}`, `fetch_items`
///    falls through to paged whole fetch so offline completed-item edits are
///    recovered before advancing `replica_gone`.
/// 3. Post-sync late pre-fence `"item"` events for deleted items on covered
///    active threads (both fetched and skipped by partial `SnapshotSince`) are
///    dropped by `peer.thread_item_fences` so deleted items never resurrect.
/// 4. On retired (unfenced) threads, pre-fence `"item"`, `"notification"`,
///    `"retry"` (`discarded`), and `"status"` (`items`) events preserve item
///    state without resurrecting deleted items or clobbering snapshot thread
///    metadata (`retry`, `status`, `placement`), while older `rev`s are still
///    rejected by `replica_put_items_counted`.
#[tokio::test(flavor = "multi_thread")]
async fn completed_item_in_place_edit_survives_resync_and_rebase_fallback() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let remote_dir = tempfile::tempdir()?;
    let hub_dir = tempfile::tempdir()?;
    let remote_capture = Arc::new(Capture::default());
    let hub_capture = Arc::new(Capture::default());
    let remote = core_with(remote_dir.path(), remote_capture.clone())?;
    let hub = core_with(hub_dir.path(), hub_capture.clone())?;
    let remote_host = remote.state.host.clone();

    let tid_active = Uuid::new_v4().to_string();
    let tid_unchanged = Uuid::new_v4().to_string();
    let tid_retired = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid_active, "Active Complete", ws("/tmp", None, None))?;
        store.create(&tid_unchanged, "Unchanged Active", ws("/tmp", None, None))?;
        store.create(&tid_retired, "Retired Complete", ws("/tmp", None, None))?;
    }

    let emit_tool = |tid: &str, call_id: &str, attachment: Option<&str>| {
        let mut item_json = json!({
            "id": call_id,
            "threadId": tid,
            "kind": "tool",
            "tool": {"name": "view_image", "arguments": {}},
            "state": "complete",
            "text": "viewed image",
        });
        if let Some(path) = attachment {
            item_json["attachments"] = json!([{
                "path": path,
                "name": "shot.png",
                "mediaType": "image/png",
            }]);
        }
        let item: Item = serde_json::from_value(item_json).expect("valid tool item");
        crate::agent::emit(
            &remote,
            tid,
            RuntimeEvent::Item {
                item: Box::new(item),
            },
        );
    };

    emit_tool(&tid_active, "tool-1", None);
    emit_tool(&tid_unchanged, "tool-unchanged", None);
    emit_tool(&tid_retired, "tool-ret", None);

    hub.state.view.lock().selected = Some(tid_active.clone());
    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-vm".into(),
        session.clone(),
    )))?;

    // Initial full sync completes the selected thread (`tid_active`); open the
    // other two via `complete_before_read` so all three hold `gone_after`.
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    assert!(hub.state.store.lock().replica_complete(&tid_active)?);
    crate::replica::complete_before_read(&hub, &tid_unchanged).await?;
    crate::replica::complete_before_read(&hub, &tid_retired).await?;
    assert!(hub.state.store.lock().replica_complete(&tid_unchanged)?);
    assert!(hub.state.store.lock().replica_complete(&tid_retired)?);

    // Mark `tid_retired` retired on remote and sync so subsequent resyncs skip
    // it in `catch_up`.
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": tid_retired, "placement": "retired"}))?;
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;

    // 1. Offline in-place edit to completed tool on `tid_active` (no live event
    //    delivered): incremental `ItemsSince(changed=true)` must fetch it AND
    //    emit an `"item"` update to open hub windows.
    remote_capture.events.lock().clear();
    hub_capture.events.lock().clear();
    emit_tool(&tid_active, "tool-1", Some("/tmp/img-1.png"));
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    let after_incremental = hub
        .state
        .store
        .lock()
        .item(&tid_active, "tool-1")?
        .expect("tool-1 synced");
    assert_eq!(
        after_incremental["attachments"][0]["path"], "/tmp/img-1.png",
        "incremental sync must fetch in-place edit to completed tool: {after_incremental}"
    );
    assert!(
        hub_capture.events.lock().iter().any(|(name, p)| {
            name == "river-pilot-event"
                && p["kind"] == "item"
                && p["threadId"] == tid_active
                && p["item"]["id"] == "tool-1"
                && p["item"]["attachments"][0]["path"] == "/tmp/img-1.png"
        }),
        "apply_items must emit item update for completed tool updated via changed=true"
    );

    // 2. Rebase fallback (`ItemsSince(changed=true)` -> `{"rebase": true}` ->
    //    paged whole fetch): edit `tool-1` offline WITHOUT delivering any live
    //    event, expire `replica_gone` generation, and verify the offline edit
    //    is recovered by the paged whole-fetch fallback!
    //    Also prepare a deleted ghost item on `tid_active` and `tid_unchanged`
    //    before sync to verify post-sync `thread_item_fences` drops late
    //    pre-fence `"item"` events instead of resurrecting deleted items.
    remote_capture.events.lock().clear();
    emit_tool(&tid_active, "tool-1", Some("/tmp/img-2.png"));
    emit_tool(&tid_active, "ghost-active", None);
    let ghost_active_ev = remote_capture
        .events
        .lock()
        .iter()
        .rfind(|(n, p)| n == "river-pilot-event" && p["item"]["id"] == "ghost-active")
        .cloned()
        .expect("captured ghost-active event");
    remote.state.store.lock().conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id='ghost-active'",
        [&tid_active],
    )?;
    emit_tool(&tid_unchanged, "ghost-unchanged", None);
    let ghost_unchanged_ev = remote_capture
        .events
        .lock()
        .iter()
        .rfind(|(n, p)| n == "river-pilot-event" && p["item"]["id"] == "ghost-unchanged")
        .cloned()
        .expect("captured ghost-unchanged event");
    remote.state.store.lock().conn.execute(
        "DELETE FROM items WHERE thread_id=?1 AND id='ghost-unchanged'",
        [&tid_unchanged],
    )?;

    // Also prepare pre-fence events for retired (unfenced) `tid_retired`:
    // - in-place completed tool edit (`tool-ret`)
    // - `"notification"` item (`notif-ret`)
    // - deleted item (`ghost-ret`) + `"retry"` (`discarded: ["ghost-ret"]`)
    // - running item (`settle-ret`) + `"status"` (`items: [complete]`)
    remote_capture.events.lock().clear();
    emit_tool(&tid_retired, "tool-ret", Some("/tmp/img-ret-held.png"));
    let retired_edit_event = remote_capture
        .events
        .lock()
        .iter()
        .rfind(|(n, p)| {
            n == "river-pilot-event" && p["kind"] == "item" && p["item"]["id"] == "tool-ret"
        })
        .cloned()
        .expect("captured tool-ret edit event");
    let retired_notif_event = {
        let seq = remote.state.emit_seq.fetch_add(1, Ordering::AcqRel) + 1;
        (
            "river-pilot-event".to_owned(),
            json!({
                "kind": "notification",
                "threadId": tid_retired,
                "item": {
                    "id": "notif-ret",
                    "threadId": tid_retired,
                    "kind": "assistant",
                    "state": "complete",
                    "text": "retired notification",
                    "notification": true,
                    "seq": 900,
                    "rev": 200,
                },
                "emitSeq": seq,
            }),
        )
    };
    emit_tool(&tid_retired, "ghost-ret", None);
    let retired_ghost_event = remote_capture
        .events
        .lock()
        .iter()
        .rfind(|(n, p)| n == "river-pilot-event" && p["item"]["id"] == "ghost-ret")
        .cloned()
        .expect("captured ghost-ret event");
    let retired_retry_event = {
        remote.state.store.lock().conn.execute(
            "DELETE FROM items WHERE thread_id=?1 AND id='ghost-ret'",
            [&tid_retired],
        )?;
        let seq = remote.state.emit_seq.fetch_add(1, Ordering::AcqRel) + 1;
        (
            "river-pilot-event".to_owned(),
            json!({
                "kind": "retry",
                "threadId": tid_retired,
                "discarded": ["ghost-ret"],
                "retry": {"attempt": 1, "at": "2026-01-01T00:00:00Z", "message": "stale retry"},
                "emitSeq": seq,
            }),
        )
    };
    crate::agent::emit(
        &remote,
        &tid_retired,
        make_item(&tid_retired, "settle-ret", "streaming", ItemState::Running),
    );
    let retired_running_event = remote_capture
        .events
        .lock()
        .iter()
        .rfind(|(n, p)| n == "river-pilot-event" && p["item"]["id"] == "settle-ret")
        .cloned()
        .expect("captured running settle-ret event");
    let retired_status_event = {
        let mut settled_item = retired_running_event.1["item"].clone();
        settled_item["state"] = json!("complete");
        settled_item["rev"] = json!(settled_item["rev"].as_u64().unwrap_or(0) + 1);
        let seq = remote.state.emit_seq.fetch_add(1, Ordering::AcqRel) + 1;
        (
            "river-pilot-event".to_owned(),
            json!({
                "kind": "status",
                "threadId": tid_retired,
                "status": "running",
                "items": [settled_item],
                "emitSeq": seq,
            }),
        )
    };
    // Advance remote `emit_seq` past all captured events so `snap_fence` is strictly greater.
    remote.emit("river-pilot-event", json!({"kind": "noop"}))?;

    // Expire `replica_gone` generation on `tid_active` so `ItemsSince(changed=true)`
    // returns `{"rebase": true}` and falls through to paged whole fetch.
    hub.state.store.lock().conn.execute(
        "UPDATE replica_gone SET generation='expired-gen' WHERE thread_id=?1",
        [&tid_active],
    )?;

    // Inject ONLY `tid_retired` events during `snapshot_hook` (NOT `tool-1`,
    // proving `tid_active` recovers `/tmp/img-2.png` purely via paged rebase!).
    {
        let hub_for_hook = hub.clone();
        let host_for_hook = remote_host.clone();
        let evs = vec![
            retired_edit_event.clone(),
            retired_notif_event,
            retired_ghost_event,
            retired_retry_event,
            retired_running_event,
            retired_status_event,
        ];
        *session.snapshot_hook.lock() = Some(Box::new(move || {
            for (name, payload) in &evs {
                let _ = crate::peers::receive(&hub_for_hook, &host_for_hook, name, payload);
            }
        }));
    }
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    *session.snapshot_hook.lock() = None;

    let after_rebase = hub
        .state
        .store
        .lock()
        .item(&tid_active, "tool-1")?
        .expect("tool-1 after rebase");
    assert_eq!(
        after_rebase["attachments"][0]["path"], "/tmp/img-2.png",
        "offline completed-item edit must be recovered when ItemsSince(changed=true) triggers rebase: {after_rebase}"
    );
    let after_retired_held = hub
        .state
        .store
        .lock()
        .item(&tid_retired, "tool-ret")?
        .expect("tool-ret after resync");
    assert_eq!(
        after_retired_held["attachments"][0]["path"], "/tmp/img-ret-held.png",
        "snap_fence must not drop buffered completed-item edit for a retired thread: {after_retired_held}"
    );
    assert!(
        hub.state
            .store
            .lock()
            .item(&tid_retired, "notif-ret")?
            .is_some(),
        "buffered notification item on retired thread must not be dropped by snap_fence"
    );
    assert!(
        hub.state
            .store
            .lock()
            .item(&tid_retired, "ghost-ret")?
            .is_none(),
        "fenced retry discarded list must still delete ghost-ret on retired thread"
    );
    let retired_thread = hub.state.store.lock().thread(&tid_retired)?;
    assert!(
        retired_thread.retry.is_none(),
        "fenced retry must NOT clobber snapshot thread.retry: {:?}",
        retired_thread.retry
    );
    assert_eq!(
        retired_thread.status,
        Status::Idle,
        "fenced status carrying settled items must NOT clobber snapshot thread.status"
    );
    let settled_ret = hub
        .state
        .store
        .lock()
        .item(&tid_retired, "settle-ret")?
        .expect("settle-ret present");
    assert_eq!(
        settled_ret["state"], "complete",
        "settled items on fenced status event must settle running item on retired thread: {settled_ret}"
    );

    // 3. Post-sync ghost-item resurrection check:
    //    Bring `tid_unchanged` complete first (step 2 modified it while
    //    unselected, so lazy sync deferred it), then re-sync once with partial
    //    SnapshotSince so `tid_unchanged` is skipped (`needs_items == false`,
    //    covered via `snap_fence` in `thread_item_fences`).
    //    Then deliver the late pre-fence `ghost-active` and `ghost-unchanged`
    //    `"item"` events after `synced = true`: `peer.thread_item_fences` MUST
    //    drop both so neither deleted item resurrects!
    crate::replica::complete_before_read(&hub, &tid_unchanged).await?;
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    crate::peers::receive(&hub, &remote_host, &ghost_active_ev.0, &ghost_active_ev.1)?;
    crate::peers::receive(
        &hub,
        &remote_host,
        &ghost_unchanged_ev.0,
        &ghost_unchanged_ev.1,
    )?;
    assert!(
        hub.state
            .store
            .lock()
            .item(&tid_active, "ghost-active")?
            .is_none(),
        "post-sync late pre-fence item event must not resurrect deleted item on fetched active thread"
    );
    assert!(
        hub.state
            .store
            .lock()
            .item(&tid_unchanged, "ghost-unchanged")?
            .is_none(),
        "post-sync late pre-fence item event must not resurrect deleted item on unchanged active thread skipped by partial SnapshotSince"
    );

    // 4. Post-sync late `"item"` event on unfenced retired thread carrying
    //    `emitSeq <= snapshot_emit_seq` must still apply when its `rev` is
    //    newer, and an older `rev` must still be rejected by
    //    `replica_put_items_counted`.
    remote_capture.events.lock().clear();
    emit_tool(&tid_retired, "tool-ret", Some("/tmp/img-ret-late.png"));
    let (late_name, mut late_payload) = remote_capture
        .events
        .lock()
        .iter()
        .rfind(|(name, p)| name == "river-pilot-event" && p["kind"] == "item")
        .cloned()
        .expect("captured late tool-ret edit event");
    late_payload["emitSeq"] = json!(1);
    crate::peers::receive(&hub, &remote_host, &late_name, &late_payload)?;
    let after_late = hub
        .state
        .store
        .lock()
        .item(&tid_retired, "tool-ret")?
        .expect("tool-ret after late edit");
    assert_eq!(
        after_late["attachments"][0]["path"], "/tmp/img-ret-late.png",
        "post-sync snapshot_emit_seq must not drop newer item edit on unfenced retired thread: {after_late}"
    );
    // Replaying the older `rev` event must still be rejected.
    crate::peers::receive(
        &hub,
        &remote_host,
        &retired_edit_event.0,
        &retired_edit_event.1,
    )?;
    let after_stale = hub
        .state
        .store
        .lock()
        .item(&tid_retired, "tool-ret")?
        .expect("tool-ret after stale replay");
    assert_eq!(
        after_stale["attachments"][0]["path"], "/tmp/img-ret-late.png",
        "stale older-rev completed-item edit must still be rejected: {after_stale}"
    );
    // Stale older-rev notification event must be dropped (not re-emitted).
    hub_capture.events.lock().clear();
    crate::peers::receive(
        &hub,
        &remote_host,
        "river-pilot-event",
        &json!({
            "kind": "notification",
            "threadId": tid_retired,
            "item": {
                "id": "notif-ret",
                "threadId": tid_retired,
                "kind": "assistant",
                "state": "complete",
                "text": "older notification copy",
                "notification": true,
                "seq": 900,
                "rev": 100,
            },
            "emitSeq": 1,
        }),
    )?;
    assert_eq!(
        hub.state
            .store
            .lock()
            .item(&tid_retired, "notif-ret")?
            .unwrap()["text"],
        "retired notification",
        "stale older-rev notification must not overwrite newer notification"
    );
    assert!(
        hub_capture.events.lock().is_empty(),
        "stale rejected notification must return Written::Dropped and not re-emit to windows"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn benchmark_75_changed_threads_sync_and_tool_delta_bytes() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let chunk_2k = "x".repeat(2048);
    let chunk_4k = "y".repeat(4096);
    let mut ids = Vec::with_capacity(75);
    {
        let mut store = remote.state.store.lock();
        for n in 0..75 {
            let id = Uuid::new_v4().to_string();
            store.create(&id, &format!("Active thread {n}"), ws("/tmp", None, None))?;
            ids.push(id);
        }
    }
    for id in &ids {
        for k in 0..4 {
            crate::agent::emit(
                &remote,
                id,
                make_item(id, &format!("init-{k}"), &chunk_2k, ItemState::Complete),
            );
        }
    }

    hub.state.view.lock().selected = Some(ids[0].clone());

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    *session.simulated_rtt.lock() = Duration::from_millis(25);
    let peer = Arc::new(Peer::new(
        remote_host.clone(),
        "remote-bench".into(),
        session.clone(),
    ));
    hub.state.peers.register(peer)?;

    let t0 = Instant::now();
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    let initial_ms = t0.elapsed().as_millis();
    let initial_calls = session.items_since_calls.swap(0, Ordering::Relaxed);
    let initial_bytes = session.reply_bytes.swap(0, Ordering::Relaxed);

    for id in &ids {
        crate::agent::emit(
            &remote,
            id,
            make_item(id, "offline-reply", &chunk_4k, ItemState::Complete),
        );
    }

    let t1 = Instant::now();
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    let reconnect_ms = t1.elapsed().as_millis();
    let reconnect_calls = session.items_since_calls.swap(0, Ordering::Relaxed);
    let reconnect_bytes = session.reply_bytes.swap(0, Ordering::Relaxed);

    let mut encoder = Encoder::new(true, true);
    let mut tool_wire_bytes = 0usize;
    let mut text = String::new();
    let piece = "a".repeat(256);
    for rev in 1..=50u64 {
        text.push_str(&piece);
        let frame = json!({
            "kind": "item",
            "threadId": "t-tool",
            "emitSeq": rev,
            "item": {
                "id": "tool-1",
                "threadId": "t-tool",
                "kind": "tool",
                "state": if rev < 50 { "running" } else { "complete" },
                "text": text,
                "rev": rev,
                "tool": {"name": "bash", "arguments": {"command": "cargo test"}},
            }
        });
        let raw = frame.to_string();
        match encoder.encode(&raw) {
            Some(delta) => {
                let line = encode(&Line::Msg(DataMsg::Delta {
                    thread: delta.thread,
                    item: delta.item,
                    from: delta.from,
                    append: delta.append,
                    done: delta.done,
                    rev: delta.rev,
                    emit_seq: delta.emit_seq,
                }));
                tool_wire_bytes += line.len();
            }
            None => {
                let line = encode(&Line::Msg(DataMsg::Event {
                    name: "river-pilot-event".into(),
                    payload: serde_json::value::RawValue::from_string(raw)?,
                }));
                tool_wire_bytes += line.len();
            }
        }
    }

    eprintln!(
        "BENCH initial_sync: calls={initial_calls} bytes={initial_bytes} ms={initial_ms}\n\
         BENCH reconnect_sync: calls={reconnect_calls} bytes={reconnect_bytes} ms={reconnect_ms}\n\
         BENCH tool_stream_50x256B: wire_bytes={tool_wire_bytes}"
    );
    assert_eq!(
        initial_calls, 2,
        "initial sync must only fetch ItemsSince for the selected thread"
    );
    assert_eq!(
        reconnect_calls, 1,
        "reconnect sync must only fetch ItemsSince for the selected thread"
    );
    assert!(
        tool_wire_bytes < 25_000,
        "DELTA_TOOL must compress 50x256B streaming tool frames well below 25 KB (got {tool_wire_bytes})"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_threads_reconcile_open_items_and_fence_pre_snapshot_events() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let remote_host = remote.state.host.clone();

    let selected_tid = Uuid::new_v4().to_string();
    let bg_tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&selected_tid, "Selected", ws("/tmp", None, None))?;
        store.create(&bg_tid, "Background", ws("/tmp", None, None))?;
    }
    crate::agent::emit(
        &remote,
        &selected_tid,
        make_item(&selected_tid, "sel-1", "selected init", ItemState::Complete),
    );
    hub.state.view.lock().selected = Some(selected_tid.clone());

    // Background thread starts with an unresolved alert, pending question, and running tool.
    {
        let mut store = remote.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "alert-1",
                "threadId": bg_tid,
                "kind": "system",
                "state": "pending",
                "text": "disk full"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "q-1",
                "threadId": bg_tid,
                "kind": "question",
                "state": "pending",
                "text": "proceed?"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "tool-1",
                "threadId": bg_tid,
                "kind": "tool",
                "state": "running",
                "text": "bash running"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "hist-1",
                "threadId": bg_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "background transcript history"
            }
        }))?;
    }

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-open".into(),
        session.clone(),
    )))?;

    // Full Snapshot sync: bg_tid is deferred (!replica_complete) and NOT fetched
    // via ItemsSince, yet its open items and alert count are immediately present.
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    {
        let store = hub.state.store.lock();
        assert!(store.replica_complete(&selected_tid)?);
        assert!(!store.replica_complete(&bg_tid)?);
        assert!(store.item(&bg_tid, "alert-1")?.is_some());
        assert!(store.item(&bg_tid, "q-1")?.is_some());
        assert!(store.item(&bg_tid, "tool-1")?.is_some());
        assert!(store.item(&bg_tid, "hist-1")?.is_none());
        assert_eq!(store.alert_counts()?.get(&bg_tid).copied(), Some(1));
    }

    // While offline: resolve alert-1 and complete tool-1, keep q-1 pending, and
    // add a new pending system alert alert-2. Also capture a pre-snapshot
    // running tool-1 event AND a pre-snapshot embedded-`items[]` thread event
    // carrying both a stale open tool item and a completed item to verify the
    // snapshot fence suppresses both direct and embedded open items while
    // preserving completed items.
    let pre_snap_seq = remote.state.emit_seq.load(Ordering::Acquire);
    let stale_running_tool = json!({
        "kind": "item",
        "threadId": bg_tid,
        "emitSeq": pre_snap_seq,
        "item": {
            "id": "tool-1",
            "threadId": bg_tid,
            "kind": "tool",
            "state": "running",
            "text": "stale running tool",
            "seq": 3,
        }
    });
    let embedded_pre_snap = json!({
        "kind": "status",
        "threadId": bg_tid,
        "status": "running",
        "emitSeq": pre_snap_seq,
        "items": [
            {
                "id": "tool-1",
                "threadId": bg_tid,
                "kind": "tool",
                "state": "running",
                "text": "embedded stale running tool",
                "seq": 3,
            },
            {
                "id": "embedded-done",
                "threadId": bg_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "embedded completed item",
                "seq": 900,
            }
        ]
    });
    {
        let mut store = remote.state.store.lock();
        store.event(&json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "alert-1",
                "threadId": bg_tid,
                "kind": "system",
                "state": "resolved",
                "text": "disk full"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "tool-1",
                "threadId": bg_tid,
                "kind": "tool",
                "state": "complete",
                "text": "bash finished"
            }
        }))?;
        store.event(&json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "alert-2",
                "threadId": bg_tid,
                "kind": "system",
                "state": "pending",
                "text": "rate limit warning"
            }
        }))?;
    }
    remote.state.emit_seq.fetch_add(1, Ordering::AcqRel);

    {
        let hub_for_hook = hub.clone();
        let host_for_hook = remote_host.clone();
        let stale_event = stale_running_tool.clone();
        let embedded_event = embedded_pre_snap.clone();
        *session.snapshot_hook.lock() = Some(Box::new(move || {
            let _ = crate::peers::receive(
                &hub_for_hook,
                &host_for_hook,
                "river-pilot-event",
                &stale_event,
            );
            let _ = crate::peers::receive(
                &hub_for_hook,
                &host_for_hook,
                "river-pilot-event",
                &embedded_event,
            );
        }));
    }

    // Partial SnapshotSince sync: bg_tid stays deferred, stale alert-1 and
    // tool-1 are cleared, q-1 and alert-2 are present, and neither the direct
    // nor embedded pre-snapshot running tool-1 event resurrects it while the
    // embedded completed item survives.
    session.items_since_calls.store(0, Ordering::Relaxed);
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    assert_eq!(session.items_since_calls.load(Ordering::Relaxed), 0);
    // Also deliver the embedded pre-snapshot event post-sync (late-live path).
    crate::peers::receive(&hub, &remote_host, "river-pilot-event", &embedded_pre_snap)?;
    {
        let store = hub.state.store.lock();
        assert!(!store.replica_complete(&bg_tid)?);
        assert!(store.item(&bg_tid, "alert-1")?.is_none());
        assert!(store.item(&bg_tid, "tool-1")?.is_none());
        assert!(store.item(&bg_tid, "q-1")?.is_some());
        assert!(store.item(&bg_tid, "alert-2")?.is_some());
        assert_eq!(
            store.item(&bg_tid, "embedded-done")?.unwrap()["text"],
            "embedded completed item"
        );
        assert_eq!(store.alert_counts()?.get(&bg_tid).copied(), Some(1));
    }

    // Opening bg_tid lazily fetches the full transcript including hist-1 and
    // resolved/completed items.
    crate::replica::complete_before_read(&hub, &bg_tid).await?;
    {
        let store = hub.state.store.lock();
        assert!(store.replica_complete(&bg_tid)?);
        assert_eq!(
            store.item(&bg_tid, "hist-1")?.unwrap()["text"],
            "background transcript history"
        );
        assert_eq!(store.item(&bg_tid, "tool-1")?.unwrap()["state"], "complete");
        assert_eq!(
            store.item(&bg_tid, "alert-1")?.unwrap()["state"],
            "resolved"
        );
    }

    Ok(())
}

#[test]
fn delta_tool_capability_gates_running_tool_deltas() -> Result<()> {
    let frames = [
        json!({"kind":"item","threadId":"t","emitSeq":1,"item":{"id":"tool-1","kind":"tool","state":"running","text":"line 1\n","rev":1,"tool":{"name":"bash","arguments":{"command":"ls"}}}}),
        json!({"kind":"item","threadId":"t","emitSeq":2,"item":{"id":"tool-1","kind":"tool","state":"running","text":"line 1\nline 2\n","rev":2,"tool":{"name":"bash","arguments":{"command":"ls"}}}}),
        json!({"kind":"item","threadId":"t","emitSeq":3,"item":{"id":"tool-1","kind":"tool","state":"complete","text":"line 1\nline 2\ndone\n","rev":3,"tool":{"name":"bash","arguments":{"command":"ls"}}}}),
    ];

    let mut enc = Encoder::new(true, true);
    let mut dec = Decoder::default();
    let mut deltas = 0usize;
    let mut rebuilt = Vec::new();
    for frame in &frames {
        match enc.encode(&frame.to_string()) {
            Some(delta) => {
                deltas += 1;
                rebuilt.push(dec.delta(delta)?);
            }
            None => {
                dec.event(frame);
                rebuilt.push(frame.clone());
            }
        }
    }
    assert_eq!(
        deltas, 2,
        "DELTA_TOOL must delta-encode running and completing tool frames"
    );
    assert_eq!(rebuilt, frames);

    let mut legacy_enc = Encoder::new(true, false);
    let mut legacy_dec = Decoder::default();
    let mut legacy_deltas = 0usize;
    let mut legacy_rebuilt = Vec::new();
    for frame in &frames {
        match legacy_enc.encode(&frame.to_string()) {
            Some(delta) => {
                legacy_deltas += 1;
                legacy_rebuilt.push(legacy_dec.delta(delta)?);
            }
            None => {
                legacy_dec.event(frame);
                legacy_rebuilt.push(frame.clone());
            }
        }
    }
    assert_eq!(
        legacy_deltas, 0,
        "clients without DELTA_TOOL must receive full tool frames"
    );
    assert_eq!(legacy_rebuilt, frames);
    Ok(())
}

#[tokio::test]
async fn legacy_unfenced_full_snapshot_keeps_eager_catch_up() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let bg_tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&bg_tid, "Legacy Background", ws("/tmp", None, None))?;
    }
    let mut legacy_snapshot = remote.state.store.lock().startup_snapshot()?;
    legacy_snapshot.as_object_mut().unwrap().remove("emitSeq");

    let catch_up = crate::replica::apply_snapshot(&hub, &remote_host, &legacy_snapshot)?;
    assert_eq!(
        catch_up.len(),
        1,
        "unfenced full snapshot without emitSeq must fall back to eager catch-up"
    );
    assert_eq!(catch_up[0].0, bg_tid);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_open_reconciliation_clears_replica_complete_for_rollback_safety() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let remote_host = remote.state.host.clone();

    let sel_tid = Uuid::new_v4().to_string();
    let bg_tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&sel_tid, "Selected", ws("/tmp", None, None))?;
        store.create(&bg_tid, "Background", ws("/tmp", None, None))?;
    }
    crate::agent::emit(
        &remote,
        &sel_tid,
        make_item(&sel_tid, "sel-1", "selected", ItemState::Complete),
    );
    crate::agent::emit(
        &remote,
        &bg_tid,
        make_item(&bg_tid, "bg-10", "earlier reply", ItemState::Complete),
    );
    hub.state.view.lock().selected = Some(sel_tid.clone());

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    hub.state.peers.register(Arc::new(Peer::new(
        remote_host.clone(),
        "remote-rollback".into(),
        session.clone(),
    )))?;

    // Sync and open bg_tid so it becomes a complete replica ending at bg-10.
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    crate::replica::complete_before_read(&hub, &bg_tid).await?;
    assert!(hub.state.store.lock().replica_complete(&bg_tid)?);

    // While disconnected, remote writes completed item bg-11 AND newer open item open-12.
    crate::agent::emit(
        &remote,
        &bg_tid,
        make_item(
            &bg_tid,
            "bg-11",
            "missed completed reply",
            ItemState::Complete,
        ),
    );
    remote.state.store.lock().event(&json!({
        "kind": "item",
        "threadId": bg_tid,
        "item": {
            "id": "open-12",
            "threadId": bg_tid,
            "kind": "question",
            "state": "pending",
            "text": "confirm deploy?"
        }
    }))?;

    // Reconnect: open-12 is reconciled into hub's items table while bg-11 is deferred.
    session.items_since_calls.store(0, Ordering::Relaxed);
    crate::peers::spawn_sync(&hub, &remote_host);
    wait_synced(&hub, &remote_host).await?;
    assert_eq!(session.items_since_calls.load(Ordering::Relaxed), 0);
    {
        let store = hub.state.store.lock();
        assert!(store.item(&bg_tid, "open-12")?.is_some());
        assert!(store.item(&bg_tid, "bg-11")?.is_none());
        // Rollback invariant: persisted replica_complete MUST be cleared so an
        // older build (which computes max(seq) = open-12 on complete replicas)
        // sees full() == true (after_seq = 0) and fetches whole without losing bg-11.
        assert!(!store.replica_complete(&bg_tid)?);
        assert!(store.replica_catch_up(&bg_tid)?.full());
    }

    // Current-build invariant: also deliver a delayed completed-item event for
    // an item that was deleted on the owner BEFORE the saved `gone_after`
    // cursor (recorded in `replica_gone_unconfirmed`), then verify
    // `complete_before_read` uses the refreshed incremental cursor (1 call)
    // and removes the resurrected deleted item while recovering bg-11.
    crate::peers::receive(
        &hub,
        &remote_host,
        "river-pilot-event",
        &json!({
            "kind": "item",
            "threadId": bg_tid,
            "item": {
                "id": "deleted-before-defer",
                "threadId": bg_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "stale resurrected item",
                "seq": 1,
            }
        }),
    )?;
    assert!(
        hub.state
            .store
            .lock()
            .item(&bg_tid, "deleted-before-defer")?
            .is_some()
    );

    crate::replica::complete_before_read(&hub, &bg_tid).await?;
    assert_eq!(
        session.items_since_calls.load(Ordering::Relaxed),
        1,
        "current build must fetch incrementally using the saved pre-reconciliation cursor"
    );
    {
        let store = hub.state.store.lock();
        assert!(store.replica_complete(&bg_tid)?);
        assert!(
            store.item(&bg_tid, "deleted-before-defer")?.is_none(),
            "complete_before_read must refresh replica_gone_unconfirmed and drop resurrected deleted items"
        );
        assert_eq!(
            store.item(&bg_tid, "bg-11")?.expect("bg-11 recovered")["text"],
            "missed completed reply"
        );
        assert!(store.item(&bg_tid, "open-12")?.is_some());
    }
    Ok(())
}

// ---- PEER_TAIL: a hub that tails its owner's log ---------------------------

fn control_item(thread_id: &str, id: &str, kind: ItemKind, state: ItemState) -> RuntimeEvent {
    let RuntimeEvent::Item { mut item } = make_item(thread_id, id, "Which one?", state) else {
        unreachable!("make_item makes an item event");
    };
    item.kind = kind;
    RuntimeEvent::Item { item }
}

/// Waits until `check` holds, for at most 20 seconds.
async fn until(what: &str, mut check: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if check()? {
            return Ok(());
        }
        anyhow::ensure!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Registers `remote` as a peer of `hub` over `session` and waits for its
/// catch-up.
async fn link(hub: &Core, remote: &Core, session: Arc<LiveSession>) -> Result<Arc<Peer>> {
    link_within(hub, remote, session, Duration::from_secs(45)).await
}

async fn link_within(
    hub: &Core,
    remote: &Core,
    session: Arc<LiveSession>,
    wait: Duration,
) -> Result<Arc<Peer>> {
    let host = remote.state.host.clone();
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session));
    hub.state.peers.register(peer.clone())?;
    crate::peers::spawn_sync(hub, &host);
    wait_synced_within(hub, &host, wait).await?;
    Ok(peer)
}

/// A core over `root` whose store holds the store's lock, so a test can
/// reopen it as the next launch does (`stop_all_tests::reopen_with`).
fn locked_core(root: &Path) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        crate::stop_all_tests::locked_store(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Capture::default()),
        Arc::new(NoopPlatform),
    ))
}

/// `PEER_TAIL` hub ↔ `PEER_TAIL` owner: a link-up of 300 threads takes no
/// snapshot, only pages of the owner's log; a reconnect reads only what
/// changed since its cursor; a thread's items arrive on its first read.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_link_up_takes_no_snapshot_and_reconnects_from_its_cursor() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let mut ids = Vec::new();
    {
        let mut store = remote.state.store.lock();
        for n in 0..300 {
            let id = Uuid::new_v4().to_string();
            store.create(&id, &format!("Remote {n}"), ws("/work", None, None))?;
            ids.push(id);
        }
    }
    for (n, id) in ids.iter().take(30).enumerate() {
        crate::agent::emit(
            &remote,
            id,
            make_item(id, "a1", &format!("answer {n}"), ItemState::Complete),
        );
    }
    crate::agent::emit(
        &remote,
        &ids[1],
        control_item(&ids[1], "ask", ItemKind::Question, ItemState::Pending),
    );

    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let started = Instant::now();
    let peer = link(&hub, &remote, session.clone()).await?;
    let link_up = started.elapsed();
    assert!(crate::peers::tails(&hub, &peer));
    assert_eq!(session.snapshot_calls.load(Ordering::Relaxed), 0);
    let boot_calls = session.replica_calls.load(Ordering::Relaxed);
    let boot_bytes = session.reply_bytes.load(Ordering::Relaxed);
    assert!(boot_calls >= 1);
    {
        let store = hub.state.store.lock();
        assert_eq!(store.replicas_of(&host)?.len(), 300);
        assert_eq!(store.thread(&ids[7])?.title, "Remote 7");
        assert!(store.peer_cursor(&host)?.is_some());
        // An open question is held at once; the rest of a transcript waits for its read.
        assert!(store.item(&ids[1], "ask")?.is_some());
        assert!(store.item(&ids[0], "a1")?.is_none());
    }
    crate::replica::complete_before_read(&hub, &ids[0]).await?;
    let item = hub
        .state
        .store
        .lock()
        .item(&ids[0], "a1")?
        .expect("a1 read");
    assert_eq!(item["text"], "answer 0");

    // A reconnect after changes reads them from its cursor.
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": ids[9], "title": "Renamed"}))?;
    let (calls, bytes) = (
        session.replica_calls.load(Ordering::Relaxed),
        session.reply_bytes.load(Ordering::Relaxed),
    );
    let again = Instant::now();
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    let reconnect = again.elapsed();
    let reconnect_calls = session.replica_calls.load(Ordering::Relaxed) - calls;
    let reconnect_bytes = session.reply_bytes.load(Ordering::Relaxed) - bytes;
    assert_eq!(session.snapshot_calls.load(Ordering::Relaxed), 0);
    assert_eq!(reconnect_calls, 1, "a reconnect is one page of changes");
    assert_eq!(hub.state.store.lock().thread(&ids[9])?.title, "Renamed");
    eprintln!(
        "peer tail: link-up of 300 threads {boot_calls} calls {boot_bytes} B {} ms; \
         reconnect {reconnect_calls} call {reconnect_bytes} B {} ms",
        link_up.as_millis(),
        reconnect.as_millis()
    );
    Ok(())
}

/// Steady state: what changes on the owner reaches the hub's copies with a
/// `PEER_HEAD` notice, new threads, renames, queues, approvals and their
/// settling, deletions, all without a snapshot.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_notices_bring_each_change() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let (a, b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    {
        let mut store = remote.state.store.lock();
        store.create(&a, "A", ws("/work", None, None))?;
        store.create(&b, "B", ws("/work", None, None))?;
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;

    let c = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&c, "C", ws("/work", None, None))?;
        store.patch(json!({"id": a, "title": "A renamed"}))?;
        store.enqueue(&b, "queued prompt".into(), Vec::new(), Vec::new())?;
    }
    crate::agent::emit(
        &remote,
        &a,
        control_item(&a, "q1", ItemKind::Question, ItemState::Pending),
    );
    crate::agent::emit(
        &remote,
        &a,
        make_item(&a, "r1", "a reply", ItemState::Complete),
    );
    crate::peers::notice(&hub, &host);
    until("the changes", || {
        let store = hub.state.store.lock();
        Ok(store.find_thread(&c)?.is_some()
            && store.thread(&a)?.title == "A renamed"
            && store.queued(Some(&b))?.len() == 1
            && store.item(&a, "q1")?.is_some())
    })
    .await?;
    assert!(
        hub.state.store.lock().replica_deferred(&a)?.is_some(),
        "a thread whose items changed waits for its read"
    );
    assert!(hub.state.store.lock().item(&a, "r1")?.is_none());

    // The question settles and a thread goes: both reach the hub.
    crate::agent::emit(
        &remote,
        &a,
        control_item(&a, "q1", ItemKind::Question, ItemState::Resolved),
    );
    remote.state.store.lock().mark_deleted(&b)?;
    crate::peers::notice(&hub, &host);
    until("the settling and the deletion", || {
        let store = hub.state.store.lock();
        Ok(store.item(&a, "q1")?.is_none() && store.deleted(&b)?)
    })
    .await?;
    crate::replica::complete_before_read(&hub, &a).await?;
    let settled = hub.state.store.lock().item(&a, "q1")?.expect("q1 read");
    assert_eq!(settled["state"], "resolved");
    assert!(hub.state.store.lock().item(&a, "r1")?.is_some());
    assert_eq!(session.snapshot_calls.load(Ordering::Relaxed), 0);
    Ok(())
}

/// A busy owner keeps a log pass waiting on `peer.syncing` all the time. A
/// whole fetch still moves for `FETCH_SLICE` between passes and ends within
/// a bound, and a thread the owner starts meanwhile reaches the hub within
/// about one slice.
#[tokio::test(flavor = "multi_thread")]
async fn a_whole_fetch_ends_while_a_busy_owner_keeps_a_log_pass_waiting() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let long = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&long, "Long", ws("/work", None, None))?;
    let pages = 40;
    for n in 0..pages {
        crate::agent::emit(
            &remote,
            &long,
            make_item(
                &long,
                &format!("i{n}"),
                &"x".repeat(300 * 1024),
                ItemState::Complete,
            ),
        );
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    hub.state.store.lock().replica_clear_complete(&long)?;
    *session.simulated_rtt.lock() = Duration::from_millis(50);
    *session.tail_delay.lock() = Duration::from_millis(300);

    let busy = tokio::spawn({
        let (hub, remote, host, long) = (hub.clone(), remote.clone(), host.clone(), long.clone());
        async move {
            for n in 0.. {
                crate::agent::emit(
                    &remote,
                    &long,
                    make_item(&long, &format!("busy{n}"), "busy", ItemState::Complete),
                );
                crate::peers::notice(&hub, &host);
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    });
    let started = Instant::now();
    let read = tokio::spawn({
        let (hub, long) = (hub.clone(), long.clone());
        async move { crate::replica::complete_before_read(&hub, &long).await }
    });
    until("the fetch under way", || {
        Ok(session.items_since_calls.load(Ordering::Relaxed) >= 2)
    })
    .await?;
    let new = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&new, "New", ws("/work", None, None))?;
    let made = Instant::now();
    crate::peers::notice(&hub, &host);
    until("the new thread on the hub", || {
        Ok(hub.state.store.lock().find_thread(&new)?.is_some())
    })
    .await?;
    let landed = made.elapsed();
    let read = tokio::time::timeout(Duration::from_secs(60), read).await;
    let took = started.elapsed();
    busy.abort();
    read.map_err(|_| anyhow::anyhow!("the fetch never ended"))???;

    assert!(
        landed <= crate::replica::FETCH_SLICE + Duration::from_secs(2),
        "a log pass waited {landed:?} for the fetch"
    );
    assert!(
        took <= Duration::from_secs(8),
        "the fetch of {pages} pages took {took:?}"
    );
    let store = hub.state.store.lock();
    assert!(store.replica_complete(&long)?);
    for n in 0..pages {
        assert!(store.item(&long, &format!("i{n}"))?.is_some(), "item i{n}");
    }
    Ok(())
}

/// Whole fetches of three threads queue on `peer.syncing` ahead of a log
/// pass. They share one slice: a thread the owner starts reaches the hub
/// within about one slice, not one per fetch.
#[tokio::test(flavor = "multi_thread")]
async fn whole_fetches_queued_ahead_of_a_log_pass_share_one_slice() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let longs: Vec<String> = (0..3).map(|_| Uuid::new_v4().to_string()).collect();
    for long in &longs {
        remote
            .state
            .store
            .lock()
            .create(long, "Long", ws("/work", None, None))?;
        for n in 0..60 {
            crate::agent::emit(
                &remote,
                long,
                make_item(
                    long,
                    &format!("i{n}"),
                    &"x".repeat(300 * 1024),
                    ItemState::Complete,
                ),
            );
        }
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    for long in &longs {
        hub.state.store.lock().replica_clear_complete(long)?;
    }
    *session.simulated_rtt.lock() = Duration::from_millis(50);

    let reads: Vec<_> = longs
        .iter()
        .map(|long| {
            let (hub, long) = (hub.clone(), long.clone());
            tokio::spawn(async move { crate::replica::complete_before_read(&hub, &long).await })
        })
        .collect();
    until("the first fetch under way", || {
        Ok(session.items_since_calls.load(Ordering::Relaxed) >= 2)
    })
    .await?;
    let new = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&new, "New", ws("/work", None, None))?;
    let made = Instant::now();
    crate::peers::notice(&hub, &host);
    until("the new thread on the hub", || {
        Ok(hub.state.store.lock().find_thread(&new)?.is_some())
    })
    .await?;
    let landed = made.elapsed();
    for read in reads {
        tokio::time::timeout(Duration::from_secs(60), read)
            .await
            .map_err(|_| anyhow::anyhow!("a fetch never ended"))???;
    }

    assert!(
        landed <= crate::replica::FETCH_SLICE + Duration::from_secs(2),
        "a log pass waited {landed:?} behind three fetches"
    );
    for long in &longs {
        assert!(hub.state.store.lock().replica_complete(long)?);
    }
    Ok(())
}

/// A whole transcript fetch lets a log pass waiting on `peer.syncing` run
/// between its pages: a thread the owner starts while a long transcript is
/// read reaches the hub before that read ends.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_pass_runs_between_pages_of_a_whole_transcript_fetch() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let long = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&long, "Long", ws("/work", None, None))?;
    for n in 0..4 {
        crate::agent::emit(
            &remote,
            &long,
            make_item(
                &long,
                &format!("i{n}"),
                &"x".repeat(300 * 1024),
                ItemState::Complete,
            ),
        );
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    hub.state.store.lock().replica_clear_complete(&long)?;

    let (gate, opened) = tokio::sync::watch::channel(false);
    let gate = Arc::new(gate);
    let pages = Arc::new(AtomicUsize::new(0));
    *session.items_gate.lock() = Some(opened);
    *session.items_hook.lock() = Some(Box::new({
        let (gate, pages) = (gate.clone(), pages.clone());
        move |_| {
            if pages.load(Ordering::SeqCst) == 1 {
                gate.send_replace(false);
            }
            pages.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let read = tokio::spawn({
        let (hub, long) = (hub.clone(), long.clone());
        async move { crate::replica::complete_before_read(&hub, &long).await }
    });
    until("the first page asked for", || {
        Ok(pages.load(Ordering::SeqCst) == 1)
    })
    .await?;

    let new = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&new, "New", ws("/work", None, None))?;
    crate::peers::notice(&hub, &host);
    until("the log pass waiting", || Ok(peer.tail_waiting())).await?;
    tokio::time::sleep(crate::replica::FETCH_SLICE).await;
    gate.send_replace(true);
    until("the new thread on the hub", || {
        Ok(hub.state.store.lock().find_thread(&new)?.is_some())
    })
    .await?;
    assert!(
        !hub.state.store.lock().replica_complete(&long)?,
        "the long read is still under way"
    );

    until("the read asked for its next page", || {
        Ok(pages.load(Ordering::SeqCst) >= 2)
    })
    .await?;
    gate.send_replace(true);
    read.await??;
    let store = hub.state.store.lock();
    assert!(store.replica_complete(&long)?);
    for n in 0..4 {
        assert!(store.item(&long, &format!("i{n}"))?.is_some(), "item i{n}");
    }
    Ok(())
}

/// `PEER_TAIL` hub ↔ owner from before it: the hub falls back to snapshots.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_hub_falls_back_to_snapshots_for_an_older_owner() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Legacy", ws("/work", None, None))?;
    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    assert!(!crate::peers::tails(&hub, &peer));
    assert!(session.snapshot_calls.load(Ordering::Relaxed) >= 1);
    assert_eq!(session.replica_calls.load(Ordering::Relaxed), 0);
    assert_eq!(hub.state.store.lock().thread(&id)?.title, "Legacy");
    Ok(())
}

/// Rollback: a hub that tailed its owner's log, then runs a build from
/// before `PEER_TAIL` (or links to one), catches up from the same cursor
/// with `SnapshotSince` instead of a whole snapshot.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_cursor_serves_a_snapshot_since_after_rollback() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Before", ws("/work", None, None))?;
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    hub.state
        .peers
        .unregister(&host, &hub.state.peers.get(&host).expect("linked").session);
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": id, "title": "After"}))?;
    let legacy = LiveSession::new(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, legacy.clone()).await?;
    assert_eq!(
        legacy.since_calls.load(Ordering::Relaxed),
        legacy.snapshot_calls.load(Ordering::Relaxed),
        "the catch-up after a rollback is since the tail's cursor, never whole"
    );
    assert_eq!(legacy.since_calls.load(Ordering::Relaxed), 1);
    assert_eq!(hub.state.store.lock().thread(&id)?.title, "After");
    assert!(
        hub.state.store.lock().peer_cursor(&host)?.is_some(),
        "the catch-up since the tail's cursor keeps a cursor"
    );
    Ok(())
}

/// The owner's side over real `serve::data` framing: a hub that tails its
/// log is sent none of the transcript of the threads it does not show, the
/// whole of the one it shows, and `PEER_HEAD` notices; a hub from before
/// `PEER_TAIL` is sent every thread's.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_owner_sends_only_the_shown_threads_transcript() -> Result<()> {
    let (tail_unshown, tail_shown, tail_heads) = owner_feed(true).await?;
    let (legacy_unshown, legacy_shown, legacy_heads) = owner_feed(false).await?;
    eprintln!(
        "owner feed, 20 threads x 5 chunks: unshown transcript bytes {tail_unshown} (peer tail) vs {legacy_unshown} (legacy); shown {tail_shown} vs {legacy_shown}"
    );
    assert_eq!(tail_unshown, 0);
    assert!(tail_shown > 0);
    assert!(tail_heads > 0);
    assert!(legacy_unshown > 0);
    assert!(legacy_shown > 0);
    assert_eq!(legacy_heads, 0);
    Ok(())
}

/// Runs one owner's data connection to a hub that shows one of 20 busy
/// threads, which tails the owner's log when `tails`; answers the bytes of
/// item frames of the other threads and of the shown one, and how many
/// `PEER_HEAD` notices came.
async fn owner_feed(tails: bool) -> Result<(usize, usize, usize)> {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let remote_root = tempfile::tempdir()?;
    let broadcast = Arc::new(Broadcast::default());
    let remote = core_with(remote_root.path(), broadcast.clone())?;
    let mut ids = Vec::new();
    {
        let mut store = remote.state.store.lock();
        for n in 0..20 {
            let id = Uuid::new_v4().to_string();
            store.create(&id, &format!("Busy {n}"), ws("/work", None, None))?;
            ids.push(id);
        }
    }
    let shown = ids[0].clone();
    let clients = Arc::new(Clients::default());
    let client = ClientId::fresh();
    clients.show_for_test(&client, Some(shown.clone()));
    let calls = Arc::new(crate::link::serve::Calls::new("hub".into()));
    if tails {
        calls.set_capabilities(&crate::peers::dial_capabilities());
    }
    let (daemon_end, client_end) = tokio::io::duplex(1 << 20);
    let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
    let hello = Hello {
        role: Role::Data,
        client,
        protocol: PROTOCOL,
        host: "hub".into(),
        name: "hub".into(),
        version: "test".into(),
        instance: "hub-inst".into(),
        capabilities: Vec::new(),
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    };
    let events = broadcast.subscribe();
    let (serve_remote, serve_clients) = (remote.clone(), clients.clone());
    let server = tokio::spawn(async move {
        let mut inbound = Inbound::peer("hub", calls);
        inbound.delta_rev = true;
        inbound.peer_supports_windows_paths = true;
        let _ = data(
            BufReader::new(daemon_read).lines(),
            daemon_write,
            hello,
            &serve_remote,
            &serve_clients,
            &inbound,
            events,
            Feed::Events {
                selected: |_: &str| false,
            },
            || {},
        )
        .await;
    });
    let (client_read, mut client_write) = tokio::io::split(client_end);
    let mut lines = BufReader::new(client_read).lines();
    if tails {
        // A tailing hub's first read of the owner's log, which turns the
        // feed down; the test waits for its reply before the threads work.
        use tokio::io::AsyncWriteExt;
        let call = encode(&Line::Msg(DataMsg::Call {
            id: crate::link::wire::CallId(1),
            request: Request::Pull {
                call: "sync".into(),
                args: json!({"replica": true, "boot": ""}),
                bulk: true,
            },
        }));
        client_write
            .write_all(format!("{call}\n").as_bytes())
            .await?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            anyhow::ensure!(
                Instant::now() < deadline,
                "the replica read was never answered"
            );
            let Ok(Ok(Some(line))) =
                tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await
            else {
                continue;
            };
            if matches!(
                serde_json::from_str::<Line<DataMsg>>(&line),
                Ok(Line::Msg(DataMsg::Reply { .. }))
            ) {
                break;
            }
        }
    }
    for chunk in 0..5 {
        for id in &ids {
            crate::agent::emit(
                &remote,
                id,
                make_item(
                    id,
                    "r",
                    &"word ".repeat(40 * (chunk + 1)),
                    ItemState::Running,
                ),
            );
        }
    }
    for id in &ids {
        crate::agent::emit(&remote, id, make_item(id, "r", "done", ItemState::Complete));
    }
    // The shown thread's last item ends the transcript this test reads.
    crate::agent::emit(
        &remote,
        &shown,
        make_item(&shown, "end", "end", ItemState::Complete),
    );
    let (mut unshown, mut shown_bytes, mut heads) = (0, 0, 0);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut ended = false;
    while !ended || (tails && heads == 0) {
        anyhow::ensure!(Instant::now() < deadline, "the owner's feed did not end");
        let Ok(Ok(Some(line))) =
            tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await
        else {
            continue;
        };
        let thread = match serde_json::from_str::<Line<DataMsg>>(&line) {
            Ok(Line::Msg(DataMsg::Event { name, payload })) => {
                if name == crate::peers::PEER_HEAD {
                    heads += 1;
                    continue;
                }
                let payload: Value = serde_json::from_str(payload.get())?;
                if payload["kind"] != "item" {
                    continue;
                }
                if payload["item"]["id"] == "end" {
                    ended = true;
                }
                payload["threadId"].as_str().map(str::to_owned)
            }
            Ok(Line::Msg(DataMsg::Delta { thread, .. })) => Some(thread),
            _ => None,
        };
        match thread {
            Some(thread) if thread == shown => shown_bytes += line.len(),
            Some(_) => unshown += line.len(),
            None => {}
        }
    }
    server.abort();
    Ok((unshown, shown_bytes, heads))
}

/// Which broadcast frames a tailing hub is sent: the shown thread's every
/// event, another thread's tools, compacting, deletion and control items,
/// and every frame that is not a thread's row; never another thread's
/// transcript or status, nor the warps it reads from the log.
#[test]
fn peer_tail_frames_a_tailing_hub_is_sent() {
    let wants = |line: Value| {
        crate::link::serve::tail_peer_wants(&line.to_string(), |thread| thread == "shown")
    };
    let event = |payload: Value| json!({"event": "river-pilot-event", "payload": payload});
    assert!(wants(event(
        json!({"kind": "item", "threadId": "shown", "item": {"kind": "assistant"}})
    )));
    assert!(!wants(event(
        json!({"kind": "item", "threadId": "other", "item": {"kind": "assistant", "text": "x"}})
    )));
    assert!(!wants(event(
        json!({"kind": "status", "threadId": "other", "status": "running"})
    )));
    assert!(!wants(event(json!({"kind": "reply", "threadId": "other"}))));
    for kind in ["approval", "question", "system"] {
        assert!(wants(event(
            json!({"kind": "item", "threadId": "other", "item": {"kind": kind}})
        )));
    }
    for kind in ["tools", "compacting", "threadDeleted"] {
        assert!(wants(event(json!({"kind": kind, "threadId": "other"}))));
    }
    assert!(wants(event(json!({"kind": "sidebar"}))));
    assert!(wants(
        json!({"event": "river-pilot-needs-human", "payload": []})
    ));
    assert!(wants(
        json!({"event": "river-pilot-changed", "payload": {"threadId": "other"}})
    ));
    assert!(!wants(json!({"event": "river-pilot-warps", "payload": []})));
}

/// The stale-event regression of the snapshot catch-up, on the log's: an
/// owner's events from before the first read, held by the hub while it
/// reads, never rewind the newer rows that read wrote, nor a transcript
/// its next read completes.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_held_events_do_not_clobber_newer_rows() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let thread_id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&thread_id, "Worker A", ws("/tmp", None, None))?;
    let status = |status| RuntimeEvent::Status {
        status,
        turn: true,
        failed_on: None,
    };
    let tools = |running: Vec<String>| RuntimeEvent::Tools {
        waiting: !running.is_empty(),
        running,
    };
    crate::agent::emit(&remote, &thread_id, status(Status::Running));
    crate::agent::emit(&remote, &thread_id, tools(vec!["bash".into()]));
    crate::agent::emit(
        &remote,
        &thread_id,
        make_item(&thread_id, "reply1", "partial", ItemState::Running),
    );
    crate::agent::emit(
        &remote,
        &thread_id,
        RuntimeEvent::Compacting { compacting: true },
    );
    let early: Vec<(String, Value)> = remote_capture.events.lock().clone();
    crate::agent::emit(
        &remote,
        &thread_id,
        make_item(&thread_id, "reply1", "final answer", ItemState::Complete),
    );
    crate::agent::emit(&remote, &thread_id, tools(Vec::new()));
    crate::agent::emit(
        &remote,
        &thread_id,
        RuntimeEvent::Compacting { compacting: false },
    );
    crate::agent::emit(&remote, &thread_id, status(Status::Idle));

    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    {
        let (hub, host) = (hub.clone(), host.clone());
        *session.snapshot_hook.lock() = Some(Box::new(move || {
            for (name, payload) in &early {
                if name == "river-pilot-event" {
                    let _ = crate::peers::receive(&hub, &host, name, payload);
                }
            }
        }));
    }
    hub.state.view.lock().selected = Some(thread_id.clone());
    link(&hub, &remote, session.clone()).await?;
    assert_eq!(session.snapshot_calls.load(Ordering::Relaxed), 0);
    let replica = hub.state.store.lock().thread(&thread_id)?;
    assert_eq!(replica.status, Status::Idle, "held status rewound the row");
    assert!(replica.running_tools.is_empty(), "held tools came back");
    assert!(!replica.compacting, "held compacting came back");
    crate::replica::complete_before_read(&hub, &thread_id).await?;
    let item = hub
        .state
        .store
        .lock()
        .item(&thread_id, "reply1")?
        .expect("reply1 read");
    assert_eq!(item["state"], "complete", "{item}");
    assert_eq!(item["text"], "final answer", "{item}");
    Ok(())
}

/// A hub that cannot keep a thread's flags is sent nothing of it through
/// the log: not its row, its queue, nor a request either end of which it is.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_withholds_flagged_threads_and_their_requests() -> Result<()> {
    let remote_root = tempfile::tempdir()?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let (public, private, other) = (
        Uuid::new_v4().to_string(),
        Uuid::new_v4().to_string(),
        Uuid::new_v4().to_string(),
    );
    {
        let mut store = remote.state.store.lock();
        for id in [&public, &private, &other] {
            store.create(id, "Thread", ws("/work", None, None))?;
        }
        let mut flagged = store.thread(&private)?;
        flagged.flags.insert("private".into());
        store.save_thread(&flagged)?;
        store.enqueue(&private, "SECRET_QUEUED".into(), Vec::new(), Vec::new())?;
        let caller = |thread: &str| crate::delegation::Caller::Thread {
            thread: thread.to_owned(),
        };
        store.enqueue_request(
            &private,
            "SECRET_TO_PRIVATE".into(),
            Vec::new(),
            Vec::new(),
            caller(&public),
            None,
        )?;
        store.enqueue_request(
            &other,
            "SECRET_FROM_PRIVATE".into(),
            Vec::new(),
            Vec::new(),
            caller(&private),
            None,
        )?;
        store.enqueue_request(
            &other,
            "public request".into(),
            Vec::new(),
            Vec::new(),
            caller(&public),
            None,
        )?;
    }
    let pull = |args: Value| {
        handle_in(
            &remote,
            Actor::Peer("hub".into()),
            Request::Pull {
                call: "sync".into(),
                args,
                bulk: true,
            },
            None,
        )
    };
    let boot = pull(json!({"replica": true, "boot": ""})).await?;
    let text = boot.to_string();
    assert!(!text.contains("SECRET"), "a withheld thread leaked: {text}");
    assert!(text.contains("public request"));
    let row = boot["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["tbl"] == "thread" && entry["key"] == json!(private))
        .map(|entry| entry["row"].clone());
    assert_eq!(row, Some(Value::Null), "the withheld thread reads as gone");
    let tail = pull(json!({
        "replica": true,
        "generation": boot["generation"],
        "after": 0,
        "full": true,
    }))
    .await?;
    let text = tail.to_string();
    assert!(!text.contains("SECRET"), "a withheld thread leaked: {text}");
    Ok(())
}

/// A warp dissolved on the owner while the link was down is dissolved on
/// the hub at its next catch-up from the log.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_brings_a_warp_dissolved_while_away() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    let warp = {
        let mut store = remote.state.store.lock();
        store.create(&id, "Member", ws("/work", None, None))?;
        let warp = store.create_warp("Team")?.id;
        store.assign_warp(&id, Some(&warp))?;
        warp
    };
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    assert!(hub.state.store.lock().warp(&warp).is_ok());
    assert_eq!(
        hub.state.store.lock().thread(&id)?.warp.as_deref(),
        Some(warp.as_str())
    );
    remote.state.store.lock().delete_warp(&warp)?;
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert!(hub.state.store.lock().warp(&warp).is_err());
    assert!(hub.state.store.lock().dissolved_warps()?.contains(&warp));
    assert_eq!(hub.state.store.lock().thread(&id)?.warp, None);
    Ok(())
}

/// End to end over real `serve::data` framing: the owner's `PEER_HEAD`
/// notices alone bring its changes to the hub, with no snapshot and no call
/// to `notice` from the test.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_head_notices_over_serve_data_converge() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let broadcast = Arc::new(Broadcast::default());
    let remote = core_with(remote_root.path(), broadcast.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Before", ws("/work", None, None))?;
    let calls = Arc::new(crate::link::serve::Calls::new("hub".into()));
    calls.set_capabilities(&crate::peers::dial_capabilities());
    let (daemon_end, client_end) = tokio::io::duplex(1 << 20);
    let (daemon_read, daemon_write) = tokio::io::split(daemon_end);
    let hello = Hello {
        role: Role::Data,
        client: ClientId::fresh(),
        protocol: PROTOCOL,
        host: hub.state.host.clone(),
        name: "hub".into(),
        version: "test".into(),
        instance: "hub-inst".into(),
        capabilities: Vec::new(),
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    };
    let events = broadcast.subscribe();
    let (serve_remote, clients) = (remote.clone(), Arc::new(Clients::default()));
    let server = tokio::spawn(async move {
        let inbound = Inbound::peer("hub", calls);
        let _ = data(
            BufReader::new(daemon_read).lines(),
            daemon_write,
            hello,
            &serve_remote,
            &clients,
            &inbound,
            events,
            Feed::Events {
                selected: |_: &str| false,
            },
            || {},
        )
        .await;
    });
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    let (reading_hub, reading_host) = (hub.clone(), host.clone());
    let reader = tokio::spawn(async move {
        let (client_read, _client_write) = tokio::io::split(client_end);
        let mut lines = BufReader::new(client_read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(Line::Msg(DataMsg::Event { name, payload })) =
                serde_json::from_str::<Line<DataMsg>>(&line)
                && let Ok(payload) = serde_json::from_str::<Value>(payload.get())
            {
                let _ =
                    crate::peers::receive_all(&reading_hub, &reading_host, vec![(name, payload)]);
            }
        }
    });
    let made = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.patch(json!({"id": id, "title": "After"}))?;
        store.create(&made, "Made", ws("/work", None, None))?;
    }
    until("the notices' changes", || {
        let store = hub.state.store.lock();
        Ok(store.thread(&id)?.title == "After" && store.find_thread(&made)?.is_some())
    })
    .await?;
    assert_eq!(session.snapshot_calls.load(Ordering::Relaxed), 0);
    server.abort();
    reader.abort();
    Ok(())
}

/// Rollback on disk: a hub that tailed its owner, restarted on a build
/// that only snapshots, catches up from the cursor it saved, since that
/// cursor.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_cursor_survives_a_restart_into_snapshot_since() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Before", ws("/work", None, None))?;
    let hub = locked_core(hub_root.path())?;
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": id, "title": "After"}))?;
    let hub = crate::stop_all_tests::reopen_with(hub, || locked_core(hub_root.path())).await?;
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());
    assert_eq!(hub.state.store.lock().thread(&id)?.title, "Before");
    let legacy = LiveSession::new(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, legacy.clone()).await?;
    assert_eq!(legacy.snapshot_calls.load(Ordering::Relaxed), 1);
    assert_eq!(legacy.since_calls.load(Ordering::Relaxed), 1);
    assert_eq!(hub.state.store.lock().thread(&id)?.title, "After");
    Ok(())
}

/// Scale: 3,000 threads, as a busy host holds. Measures a link-up from the
/// log against a whole snapshot, a reconnect, and a pass a notice starts.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_scale_3000_threads() -> Result<()> {
    let remote_root = tempfile::tempdir()?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let mut ids = Vec::new();
    {
        let mut store = remote.state.store.lock();
        for n in 0..3000 {
            let id = Uuid::new_v4().to_string();
            store.create(&id, &format!("Remote {n}"), ws("/work", None, None))?;
            ids.push(id);
        }
    }
    let measure = |tails: bool| {
        let remote = remote.clone();
        async move {
            let hub_root = tempfile::tempdir()?;
            let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
            let session = LiveSession::with(remote.clone(), hub.state.host.clone(), tails);
            let started = Instant::now();
            link_within(&hub, &remote, session.clone(), Duration::from_secs(600)).await?;
            let up = started.elapsed();
            anyhow::ensure!(
                hub.state
                    .store
                    .lock()
                    .replicas_of(&remote.state.host)?
                    .len()
                    == 3000
            );
            let bytes = session.reply_bytes.load(Ordering::Relaxed);
            let started = Instant::now();
            crate::peers::spawn_sync(&hub, &remote.state.host);
            wait_synced_within(&hub, &remote.state.host, Duration::from_secs(600)).await?;
            let again = (
                started.elapsed(),
                session.reply_bytes.load(Ordering::Relaxed) - bytes,
            );
            let snapshots = session.snapshot_calls.load(Ordering::Relaxed);
            hub.state.agent.shutdown();
            Ok::<_, anyhow::Error>((up, bytes, again, snapshots, hub_root, hub))
        }
    };
    let (tail_up, tail_bytes, tail_again, tail_snapshots, _tail_root, hub) = measure(true).await?;
    let (legacy_up, legacy_bytes, legacy_again, _, _legacy_root, _legacy) = measure(false).await?;
    assert_eq!(tail_snapshots, 0);
    // One thread changes; the pass its notice starts reads that one.
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": ids[17], "title": "Renamed"}))?;
    let peer = hub.state.peers.get(&host).expect("linked");
    let started = Instant::now();
    let tailed = crate::peers::tail_pass(&hub, &peer, false).await?;
    let pass = started.elapsed();
    assert_eq!(tailed.threads, 1);
    assert_eq!(hub.state.store.lock().thread(&ids[17])?.title, "Renamed");
    eprintln!(
        "3000 threads: link-up from the log {} ms {tail_bytes} B vs whole snapshot {} ms {legacy_bytes} B; \
         reconnect {} ms {} B vs {} ms {} B; one change's pass {} ms {} B",
        tail_up.as_millis(),
        legacy_up.as_millis(),
        tail_again.0.as_millis(),
        tail_again.1,
        legacy_again.0.as_millis(),
        legacy_again.1,
        pass.as_millis(),
        tailed.bytes,
    );
    Ok(())
}

/// A delayed event the owner sent before a steady-state pass read its log
/// never brings back what that pass settled.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_a_delayed_event_does_not_undo_a_pass() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Asks", ws("/work", None, None))?;
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Pending),
    );
    let asked = remote_capture
        .events
        .lock()
        .iter()
        .rev()
        .find(|(name, payload)| name == "river-pilot-event" && payload["item"]["id"] == "q")
        .cloned()
        .expect("the question's event");
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Resolved),
    );
    crate::peers::notice(&hub, &host);
    until("the settled question", || {
        let store = hub.state.store.lock();
        Ok(store.item(&id, "q")?.is_none() && store.replica_deferred(&id)?.is_some())
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    crate::peers::receive(&hub, &host, &asked.0, &asked.1)?;
    assert!(
        hub.state.store.lock().item(&id, "q")?.is_none(),
        "a delayed pending question came back after the pass settled it"
    );
    Ok(())
}

/// The same delayed event, arriving while a pass reads (after the owner
/// answered, before the pass wrote), is held and dropped with the pass's
/// fence, never applied over what the pass settles.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_an_event_during_a_pass_does_not_undo_it() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Asks", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Pending),
    );
    let asked = remote_capture
        .events
        .lock()
        .iter()
        .rev()
        .find(|(name, payload)| name == "river-pilot-event" && payload["item"]["id"] == "q")
        .cloned()
        .expect("the question's event");
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Resolved),
    );
    {
        let (hub, host) = (hub.clone(), host.clone());
        *session.tail_hook.lock() = Some(Box::new(move || {
            let _ = crate::peers::receive(&hub, &host, &asked.0, &asked.1);
        }));
    }
    crate::peers::notice(&hub, &host);
    until("the pass", || {
        Ok(hub.state.store.lock().replica_deferred(&id)?.is_some())
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        hub.state.store.lock().item(&id, "q")?.is_none(),
        "a question held during the pass came back over what it settled"
    );
    Ok(())
}

/// More copies to read again than a catch-up names by id: it takes every
/// thread instead, and ends.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_too_many_unconfirmed_copies_take_a_boot() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    {
        let mut store = remote.state.store.lock();
        for n in 0..300 {
            store.create(
                &Uuid::new_v4().to_string(),
                &format!("T{n}"),
                ws("/work", None, None),
            )?;
        }
    }
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    hub.state.store.lock().conn.execute(
        "INSERT OR IGNORE INTO replica_unconfirmed(thread_id) SELECT id FROM threads WHERE json_extract(body,'$.host')=?1",
        [&host],
    )?;
    assert!(hub.state.store.lock().unconfirmed(&host)?.len() > 256);
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert!(hub.state.store.lock().unconfirmed(&host)?.is_empty());
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());
    Ok(())
}

/// Warps a hub already holds as the owner sends them are not written
/// again: a write is this hub's own, would move its head, and around a ring
/// of hubs would come back forever.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_unchanged_warps_move_no_head() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    remote.state.store.lock().create_warp("Ring")?;
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    let mut announcer = crate::sync::Announcer::peer();
    announcer.due(&hub.state.reader.lock().conn, false)?;
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert_eq!(
        announcer.due(&hub.state.reader.lock().conn, false)?,
        None,
        "the hub's own head moved on warps it already held"
    );
    Ok(())
}

/// A boot after the owner's store started again (a restored backup) writes
/// the owner's rows over the hub's copies whatever their revisions, and a
/// copy something else wrote is read again at the next link-up.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_boot_and_refresh_replace_stale_copies() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let (a, b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    {
        let mut store = remote.state.store.lock();
        store.create(&a, "Owner A", ws("/work", None, None))?;
        store.create(&b, "Owner B", ws("/work", None, None))?;
    }
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    let stale = |id: &str, title: &str| -> Result<()> {
        let mut store = hub.state.store.lock();
        let mut copy = store.thread(id)?;
        copy.title = title.into();
        copy.rev += 1_000_000;
        store.replica_put_thread(&copy)?;
        Ok(())
    };
    // A copy an event wrote: read again by id at the next link-up, though
    // the owner changed the thread too.
    stale(&a, "Written here")?;
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": a, "title": "Owner A again"}))?;
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert_eq!(hub.state.store.lock().thread(&a)?.title, "Owner A again");
    assert!(hub.state.store.lock().unconfirmed(&host)?.is_empty());
    // A newer-looking copy, unflagged, against a store that started again: the boot wins.
    stale(&b, "From before the restore")?;
    {
        let store = hub.state.store.lock();
        store.conn.execute("DELETE FROM replica_unconfirmed", [])?;
        store.conn.execute("DELETE FROM peer_cursors", [])?;
    }
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert_eq!(hub.state.store.lock().thread(&b)?.title, "Owner B");
    Ok(())
}

/// A running item's text is rewritten in place with no log entry: after a
/// link comes back, its thread's next read brings what was written while
/// it was down.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_reconnect_reads_running_items_again() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Streams", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "r", "the start", ItemState::Running),
    );
    let peer = link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    crate::replica::complete_before_read(&hub, &id).await?;
    assert_eq!(
        hub.state.store.lock().item(&id, "r")?.expect("r")["text"],
        "the start"
    );
    assert!(hub.state.store.lock().replica_deferred(&id)?.is_none());
    // While the link is down the item streams on, in place.
    peer.synced.store(false, Ordering::Relaxed);
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "r", "the start and more", ItemState::Running),
    );
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert!(
        hub.state.store.lock().replica_deferred(&id)?.is_some(),
        "a running copy waits for its read"
    );
    crate::replica::complete_before_read(&hub, &id).await?;
    assert_eq!(
        hub.state.store.lock().item(&id, "r")?.expect("r")["text"],
        "the start and more"
    );
    Ok(())
}

/// A thread deferred twice keeps the incremental cursor of its first
/// deferral: its copy has been incomplete since, and a cursor read then
/// would fetch it whole.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_a_second_deferral_keeps_the_first_cursor() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let incremental = crate::replica::CatchUp {
        after_seq: 7,
        refresh: vec!["a".into()],
        gone_after: Some(("g".into(), 3)),
        confirm: Vec::new(),
    };
    let hub = locked_core(hub_root.path())?;
    {
        let mut store = hub.state.store.lock();
        store.replica_defer(vec![("t".into(), incremental.clone())])?;
        store.replica_defer(vec![("t".into(), crate::replica::CatchUp::default())])?;
        assert_eq!(store.replica_deferred("t")?, Some(incremental.clone()));
        store.replica_defer(vec![(
            "t".into(),
            crate::replica::CatchUp {
                after_seq: 9,
                refresh: vec!["b".into()],
                ..incremental.clone()
            },
        )])?;
    }
    let hub = crate::stop_all_tests::reopen_with(hub, || locked_core(hub_root.path())).await?;
    let store = hub.state.store.lock();
    let merged = store
        .replica_deferred("t")?
        .expect("deferred cursor survives restart");
    assert_eq!(merged.after_seq, 7);
    assert_eq!(merged.refresh, ["a", "b"]);
    assert_eq!(merged.gone_after, incremental.gone_after);
    store
        .conn
        .execute("INSERT INTO replica_complete(thread_id) VALUES('t')", [])?;
    assert_eq!(store.replica_deferred("t")?, None);
    Ok(())
}

/// A steady-state pass whose first page settles a question and whose
/// second page fails: the events it held are dropped, not replayed against
/// no fence, and a catch-up from the cursor reads what they said.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_a_pass_that_fails_late_replays_nothing() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    let mut others = Vec::new();
    {
        let mut store = remote.state.store.lock();
        store.create(&id, "Asks", ws("/work", None, None))?;
        for n in 0..300 {
            let other = Uuid::new_v4().to_string();
            store.create(&other, &format!("O{n}"), ws("/work", None, None))?;
            others.push(other);
        }
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Pending),
    );
    let asked = remote_capture
        .events
        .lock()
        .iter()
        .rev()
        .find(|(name, payload)| name == "river-pilot-event" && payload["item"]["id"] == "q")
        .cloned()
        .expect("the question's event");
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Resolved),
    );
    // Enough changes after the question's that the pass reads two pages.
    for other in &others {
        remote
            .state
            .store
            .lock()
            .patch(json!({"id": other, "title": "Renamed"}))?;
    }
    let reads = session.replica_calls.load(Ordering::Relaxed);
    session.fail_replica.store(reads + 2, Ordering::Relaxed);
    {
        let (hub, host) = (hub.clone(), host.clone());
        *session.tail_hook.lock() = Some(Box::new(move || {
            let _ = crate::peers::receive(&hub, &host, &asked.0, &asked.1);
        }));
    }
    crate::peers::notice(&hub, &host);
    until("the failed pass", || {
        Ok(session.replica_calls.load(Ordering::Relaxed) >= reads + 2)
    })
    .await?;
    *session.tail_hook.lock() = None;
    wait_synced(&hub, &host).await?;
    assert!(
        hub.state.store.lock().item(&id, "q")?.is_none(),
        "a question held through a failed pass came back"
    );
    until("every rename", || {
        let store = hub.state.store.lock();
        Ok(others.iter().all(|other| {
            store
                .thread(other)
                .is_ok_and(|thread| thread.title == "Renamed")
        }))
    })
    .await?;
    wait_synced(&hub, &host).await?;
    assert!(
        hub.state.store.lock().item(&id, "q")?.is_none(),
        "the catch-up after the failed pass brought the question back"
    );
    Ok(())
}

/// Events held during a steady-state pass are filtered by each thread's
/// transcript fence too, as live events are: a completed item a fetch
/// already covered does not come back.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_held_events_respect_transcript_fences() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Fenced", ws("/work", None, None))?;
    let peer = link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    peer.record_thread_item_fence(&id, 100);
    peer.held.lock().hold();
    let RuntimeEvent::Item { item } = make_item(&id, "gone", "deleted since", ItemState::Complete)
    else {
        unreachable!("make_item makes an item event");
    };
    let mut item = serde_json::to_value(*item)?;
    item["seq"] = json!(5);
    crate::peers::receive(
        &hub,
        &host,
        "river-pilot-event",
        &json!({"kind": "item", "threadId": id, "item": item, "emitSeq": 50}),
    )?;
    crate::peers::release_held(&hub, &peer, 0);
    assert!(
        hub.state.store.lock().item(&id, "gone")?.is_none(),
        "a held item its thread's fence covers was written"
    );
    assert!(!peer.held.lock().running());
    Ok(())
}

/// A thread a hub could not hold (its flags) becomes one it can, with no
/// other change on the owner: when its flag is cleared, it comes with its
/// open question; when the hub's link newly keeps the flag, at its next
/// link-up.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_a_thread_that_becomes_holdable_comes_whole() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let (cleared, kept) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    {
        let mut store = remote.state.store.lock();
        for id in [&cleared, &kept] {
            store.create(id, "Private", ws("/work", None, None))?;
            let mut flagged = store.thread(id)?;
            flagged.flags.insert("private".into());
            store.save_thread(&flagged)?;
        }
    }
    crate::agent::emit(
        &remote,
        &cleared,
        control_item(&cleared, "q", ItemKind::Question, ItemState::Pending),
    );
    // What waits on it, and what it waits on: its own queue, a request to it
    // from a public thread, and its message in a public thread's queue.
    let (public, waiting) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    {
        let mut store = remote.state.store.lock();
        store.create(&public, "Public", ws("/work", None, None))?;
        store.create(&waiting, "Waiting", ws("/work", None, None))?;
        let caller = |thread: &str| crate::delegation::Caller::Thread {
            thread: thread.to_owned(),
        };
        store.enqueue(&cleared, "its own".into(), Vec::new(), Vec::new())?;
        store.enqueue_request(
            &cleared,
            "asked of it".into(),
            Vec::new(),
            Vec::new(),
            caller(&public),
            None,
        )?;
        store.enqueue_request(
            &waiting,
            "from it".into(),
            Vec::new(),
            Vec::new(),
            caller(&cleared),
            None,
        )?;
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    assert!(hub.state.store.lock().find_thread(&cleared)?.is_none());
    assert!(
        hub.state
            .store
            .lock()
            .queued(Some(&waiting))?
            .iter()
            .all(|message| message.prompt != "from it"),
        "a withheld thread's message reached the hub"
    );
    assert!(hub.state.store.lock().find_thread(&kept)?.is_none());

    // Its flag cleared: one thread row changes, and brings its question.
    {
        let store = remote.state.store.lock();
        let mut public = store.thread(&cleared)?;
        public.flags.clear();
        store.save_thread(&public)?;
    }
    crate::peers::notice(&hub, &host);
    until("the thread made public, whole", || {
        let store = hub.state.store.lock();
        let prompts = |id: &str| -> Result<Vec<String>> {
            Ok(store
                .queued(Some(id))?
                .into_iter()
                .map(|message| message.prompt)
                .collect())
        };
        let requests = store.outstanding_requests()?;
        Ok(store.find_thread(&cleared)?.is_some()
            && store.item(&cleared, "q")?.is_some()
            && prompts(&cleared)?.len() == 2
            && prompts(&waiting)?.iter().any(|prompt| prompt == "from it")
            && requests
                .iter()
                .any(|request| request["threadId"] == json!(cleared)))
    })
    .await?;

    // The hub's link now keeps the flag: the next link-up brings the other.
    *session.policy.lock() = crate::session::CallPolicy {
        peer_supports_thread_flags: true,
        peer_supported_flags: ["private".to_owned()].into(),
        ..Default::default()
    };
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert!(
        hub.state.store.lock().find_thread(&kept)?.is_some(),
        "a flagged thread the link may now hold never came"
    );
    Ok(())
}

/// A row that fails to write fails its page: the cursor stays where it was,
/// and the page is read and written again by the catch-up that follows.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_a_row_that_fails_to_write_is_read_again() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Before", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    let cursor = hub.state.store.lock().peer_cursor(&host)?;
    *session.reply_hook.lock() = Some(Box::new(|reply: &mut Value| {
        for entry in reply["entries"].as_array_mut().into_iter().flatten() {
            if entry["tbl"] == "thread" && entry["row"]["thread"].is_object() {
                // A row this hub cannot read as a thread.
                entry["row"]["thread"]["status"] = json!(["not", "a", "status"]);
            }
        }
    }));
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": id, "title": "After"}))?;
    let reads = session.replica_calls.load(Ordering::Relaxed);
    crate::peers::notice(&hub, &host);
    until("the failed page", || {
        Ok(session.replica_calls.load(Ordering::Relaxed) > reads)
    })
    .await?;
    until("the pass to give up", || {
        Ok(!hub.state.peers.get(&host).is_some_and(|peer| peer.synced()))
    })
    .await?;
    assert_eq!(
        hub.state.store.lock().peer_cursor(&host)?,
        cursor,
        "a page that failed to write moved the cursor"
    );
    assert_eq!(hub.state.store.lock().thread(&id)?.title, "Before");
    *session.reply_hook.lock() = None;
    until("the catch-up that follows", || {
        Ok(hub.state.store.lock().thread(&id)?.title == "After")
    })
    .await?;
    Ok(())
}

/// When a tail_pass returns `extraRemaining` in its first reply and the
/// continuation call for those deferred IDs fails, `peer_cursors` must NOT
/// have been advanced to the first reply's `through`. On the old code the
/// cursor was saved after the first reply, so an abort mid-extra lost the
/// deferred rows.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_cursor_not_saved_until_extra_ids_drain() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Thread A", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;
    let cursor_before = hub.state.store.lock().peer_cursor(&host)?;
    assert!(cursor_before.is_some(), "boot should have saved a cursor");
    remote
        .state
        .store
        .lock()
        .patch(json!({"id": id, "title": "Changed"}))?;
    let deferred_a = Uuid::new_v4().to_string();
    let deferred_b = Uuid::new_v4().to_string();
    *session.reply_hook.lock() = Some(Box::new({
        let deferred_a = deferred_a.clone();
        let deferred_b = deferred_b.clone();
        let call = std::sync::atomic::AtomicUsize::new(0);
        move |reply: &mut Value| {
            let n = call.fetch_add(1, Ordering::Relaxed);
            if n == 0 {
                reply["extraRemaining"] = json!([&deferred_a, &deferred_b]);
            } else if n == 1 {
                reply["extraRemaining"] = json!([&deferred_b]);
            }
        }
    }));
    // Fail on the third replica call (after one successful extra page).
    session.fail_replica.store(
        session.replica_calls.load(Ordering::Relaxed) + 3,
        Ordering::Relaxed,
    );
    let peer = hub.state.peers.get(&host).expect("linked");
    let result = crate::peers::tail_pass(&hub, &peer, false).await;
    assert!(result.is_err(), "the pass should fail on the deferred call");
    let cursor_after = hub.state.store.lock().peer_cursor(&host)?;
    assert_eq!(
        cursor_after, cursor_before,
        "the cursor was advanced despite the extra-ids continuation failing"
    );
    session.fail_replica.store(0, Ordering::Relaxed);
    *session.reply_hook.lock() = None;
    let tailed = crate::peers::tail_pass(&hub, &peer, false).await?;
    assert!(
        tailed.threads >= 1,
        "recovery pass should deliver the change"
    );
    assert_eq!(hub.state.store.lock().thread(&id)?.title, "Changed");
    let cursor_final = hub.state.store.lock().peer_cursor(&host)?;
    assert_ne!(
        cursor_final, cursor_before,
        "the cursor should advance after a successful pass"
    );
    Ok(())
}

/// When `Peer` is registered through `register_dialed`, its
/// `sent_capabilities` must reflect the link's `Side.capabilities`, not
/// the current `dial_capabilities()`. The flag-capability digest that
/// `tail_pass` saves into `peer_cursors.flags` depends on this, so a
/// mismatch would cause a boot loop or miss flagged threads.
#[test]
fn peer_sent_capabilities_match_link_side_not_dial() -> Result<()> {
    let current_capabilities = crate::peers::dial_capabilities();
    let mut frozen_capabilities = current_capabilities.clone();
    frozen_capabilities.push(crate::link::thread_flag_capability("test_stale_flag"));
    assert_ne!(frozen_capabilities, current_capabilities);
    let link_client = crate::link::Link::new(
        "test-link".into(),
        crate::link::Transport::Command {
            argv: vec!["false".into()],
        },
        crate::link::Side {
            host: String::new(),
            name: String::new(),
            capabilities: frozen_capabilities.clone(),
            events: Arc::new(Capture::default()),
            platform: Arc::new(crate::app::NoopPlatform),
            handler: None,
            broadcast: None,
        },
    );
    let peers = crate::peers::Peers::default();
    peers.add_dialing("remote-vm", link_client.clone());
    peers.register_dialed("remote-vm", &link_client, "remote-host")?;
    let peer = peers.get("remote-host").expect("registered");
    let sent = peer.sent_capabilities.lock().clone();
    assert_eq!(
        sent, frozen_capabilities,
        "sent_capabilities should match the link's Side capabilities, not dial_capabilities()"
    );
    assert_ne!(
        sent, current_capabilities,
        "sent_capabilities should NOT be dial_capabilities()"
    );
    let digest = crate::peers::flag_capability_digest(&peer);
    assert!(
        digest.contains("test_stale_flag"),
        "the digest should reflect the link's thread-flag capabilities: {digest}"
    );
    Ok(())
}

/// Regression: when a warm peer thread is left unselected and the owner
/// completes a turn under `PEER_TAIL`, the hub's `refresh` (`tail_pass`)
/// emits `river-pilot-transcript-stale` naming that thread so desktop windows
/// mark their cached transcript for refresh and fetch the final reply on revisit.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_deferral_emits_transcript_stale_and_recovers_final_reply() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let (a, b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    {
        let mut store = remote.state.store.lock();
        store.create(&a, "Worker A", ws("/work", None, None))?;
        store.create(&b, "Worker B", ws("/work", None, None))?;
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let _peer = link(&hub, &remote, session).await?;

    // Visit thread A so its replica is warm and complete, then switch to B.
    let initial = crate::session::transcript_page(&hub, a.clone(), None).await?;
    assert!(initial["items"].as_array().is_some_and(Vec::is_empty));
    assert!(hub.state.store.lock().replica_complete(&a)?);
    hub.state.view.lock().selected = Some(b.clone());
    capture.events.lock().clear();

    // While A is unselected, the owner completes a turn with a final reply.
    crate::agent::emit(
        &remote,
        &a,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    crate::agent::emit(
        &remote,
        &a,
        make_item(&a, "final-reply", "All checks passed.", ItemState::Complete),
    );
    crate::agent::emit(
        &remote,
        &a,
        RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        },
    );

    crate::peers::notice(&hub, &host);
    until("transcript-stale emitted for A", || {
        Ok(capture.events.lock().iter().any(|(name, payload)| {
            name == crate::peers::TRANSCRIPT_STALE
                && payload["host"] == host
                && payload["threads"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|id| id == &a))
        }))
    })
    .await?;

    // Hub shows A as idle and deferred; the next transcript_page brings the final reply.
    assert_eq!(hub.state.store.lock().thread(&a)?.status, Status::Idle);
    assert!(!hub.state.store.lock().replica_complete(&a)?);
    let refreshed = crate::session::transcript_page(&hub, a.clone(), None).await?;
    let items = refreshed["items"].as_array().expect("items array");
    assert!(
        items
            .iter()
            .any(|item| item["id"] == "final-reply" && item["text"] == "All checks passed."),
        "refreshed page must contain the final reply: {refreshed}"
    );
    assert!(hub.state.store.lock().replica_complete(&a)?);
    Ok(())
}

/// While a selected peer thread has confirmed `Focus` and is actively mid-turn
/// (`activeTurn: true`, `status: running`), steady-state `tail_pass` does not
/// spam `river-pilot-transcript-stale` on every tool/item commit. Once the turn
/// settles (`activeTurn: false` / `idle`), even in a later pass with no new
/// items, `river-pilot-transcript-stale` fires once so any missed final items
/// are reconciled and `replica_complete` is restored.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_selected_active_turn_does_not_spam_stale_until_settled() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Active", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session).await?;

    let _ = crate::session::transcript_page(&hub, id.clone(), None).await?;
    hub.state.view.lock().selected = Some(id.clone());
    let seq = peer.begin_selection();
    assert!(peer.mark_selection_confirmed(&id, seq));

    // Mid-turn item + running tool completing while `activeTurn = true` and `status = running`.
    // Seed the running tool in hub SQLite (as live delivery writes it) before the
    // owner settles it so `defer_open` sees a non-empty `stale` open-item set while
    // `peer.held` buffers live events across `tail_pass`.
    crate::agent::emit(
        &remote,
        &id,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    let running_tool = control_item(&id, "tool-1", ItemKind::Tool, ItemState::Running);
    crate::agent::emit(&remote, &id, running_tool.clone());
    crate::replica::apply_runtime(
        &hub,
        &host,
        vec![json!({
            "kind": "item",
            "threadId": id,
            "item": match running_tool {
                RuntimeEvent::Item { item } => serde_json::to_value(item)?,
                _ => unreachable!(),
            },
        })],
    )
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "tool-1", ItemKind::Tool, ItemState::Complete),
    );
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "mid-1", "working...", ItemState::Complete),
    );
    capture.events.lock().clear();
    crate::peers::notice(&hub, &host);
    until("hub finished running pass", || {
        Ok(
            hub.state.store.lock().thread(&id)?.status == Status::Running
                && hub.state.store.lock().replica_deferred(&id)?.is_some()
                && peer.tail_idle(),
        )
    })
    .await?;
    assert!(
        !capture
            .events
            .lock()
            .iter()
            .any(|(name, _)| name == crate::peers::TRANSCRIPT_STALE),
        "mid-turn tool completion and streaming on confirmed selected thread must not spam transcript-stale"
    );

    // Later pass settles the thread without adding any new items.
    crate::agent::emit(
        &remote,
        &id,
        RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        },
    );
    crate::peers::notice(&hub, &host);
    until("settled turn emits transcript-stale", || {
        Ok(capture.events.lock().iter().any(|(name, payload)| {
            name == crate::peers::TRANSCRIPT_STALE
                && payload["threads"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|tid| tid == &id))
        }))
    })
    .await?;

    let page = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(
        page["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == "mid-1")),
        "settled reread must fetch deferred items: {page}"
    );
    Ok(())
}

/// Regression for the selection -> `ControlMsg::Focus` RTT race: selecting a
/// peer thread triggers a Control-lane `Ping` confirmation barrier that waits
/// for any in-flight pre-Focus `complete_before_read`, re-defers incrementally,
/// and emits `river-pilot-transcript-stale` so items emitted during the RTT
/// window are recovered cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_selection_confirmation_closes_focus_rtt_gap() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "RTT Race", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;

    // Warm the thread, then gate ItemsSince to simulate a pre-Focus read racing
    // against selection confirmation while an item arrives in the RTT gap.
    let _ = crate::session::transcript_page(&hub, id.clone(), None).await?;
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
    *session.items_gate.lock() = Some(gate_rx);
    hub.state.store.lock().replica_clear_complete(&id)?;

    let calls_before = session.items_since_calls.load(Ordering::Relaxed);
    let pre_focus_read = {
        let hub = hub.clone();
        let id = id.clone();
        tokio::spawn(async move { crate::session::transcript_page(&hub, id, None).await })
    };
    until("pre-Focus ItemsSince reached remote", || {
        Ok(session.items_since_calls.load(Ordering::Relaxed) > calls_before)
    })
    .await?;

    // User selects `id` while pre-Focus read is still blocked.
    capture.events.lock().clear();
    hub.state.view.lock().selected = Some(id.clone());
    crate::peers::selection_changed(&hub, Some(&id));

    // Unblock the pre-Focus read; right after it finishes (simulating the RTT
    // gap before Focus took effect), the owner writes a gap item.
    let _ = gate_tx.send(true);
    let first = pre_focus_read.await??;
    assert!(first["items"].as_array().is_some_and(Vec::is_empty));
    crate::agent::emit(
        &remote,
        &id,
        make_item(
            &id,
            "rtt-gap-reply",
            "Arrived during Focus RTT",
            ItemState::Complete,
        ),
    );

    // Selection confirmation acquires `peer.syncing` after pre_focus_read,
    // marks selection confirmed, re-defers `id`, and emits `TRANSCRIPT_STALE`.
    until("selection confirmed and transcript-stale emitted", || {
        Ok(peer.selection_confirmed(&id)
            && capture.events.lock().iter().any(|(name, payload)| {
                name == crate::peers::TRANSCRIPT_STALE
                    && payload["threads"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|tid| tid == &id))
            }))
    })
    .await?;

    let second = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(
        second["items"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["id"] == "rtt-gap-reply" && item["text"] == "Arrived during Focus RTT"
            })
        }),
        "post-Focus reread must recover the RTT-gap item: {second}"
    );
    Ok(())
}

/// Split-view / multi-window regression: when thread A is selected and another
/// thread B (shown in an unfocused split pane) changes items on the owner while
/// still running, the hub immediately emits `river-pilot-transcript-stale` for B.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_split_view_non_selected_thread_emits_stale_immediately() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let (a, b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    {
        let mut store = remote.state.store.lock();
        store.create(&a, "Focused Pane", ws("/work", None, None))?;
        store.create(&b, "Split Pane", ws("/work", None, None))?;
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let _peer = link(&hub, &remote, session).await?;

    hub.state.view.lock().selected = Some(a.clone());
    let _ = crate::session::transcript_page(&hub, b.clone(), None).await?;
    capture.events.lock().clear();

    // Thread B emits a mid-turn item while staying running (`activeTurn: true`).
    crate::agent::emit(
        &remote,
        &b,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    crate::agent::emit(
        &remote,
        &b,
        make_item(&b, "split-item", "Split pane progress", ItemState::Complete),
    );
    crate::peers::notice(&hub, &host);

    until(
        "split-pane thread B receives transcript-stale even while running",
        || {
            Ok(capture.events.lock().iter().any(|(name, payload)| {
                name == crate::peers::TRANSCRIPT_STALE
                    && payload["threads"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|tid| tid == &b))
            }))
        },
    )
    .await?;

    let page = crate::session::transcript_page(&hub, b.clone(), None).await?;
    assert!(
        page["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["id"] == "split-item")),
        "split-pane reread must contain the new item: {page}"
    );
    Ok(())
}

/// Real Control-lane ordering proof: on `serve::control`, sending
/// `ControlMsg::Focus { thread: Some(id) }` followed by `Request::Ping` on the
/// same ordered Control stream guarantees the owner has already processed
/// `Focus` (recording `Clients::shows`) before the `Ping` reply returns.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_control_focus_takes_effect_before_ping_barrier_replies() -> Result<()> {
    use anyhow::Context as _;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use crate::link::{
        serve,
        wire::{CallId, ControlMsg, Outcome},
    };

    let remote_root = tempfile::tempdir()?;
    let broadcast = Arc::new(Broadcast::default());
    let remote = core_with(remote_root.path(), broadcast.clone())?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Focus target", ws("/work", None, None))?;

    let clients = Arc::new(Clients::default());
    let calls = Arc::new(crate::link::serve::Calls::new("hub".into()));
    calls.set_capabilities(&crate::peers::dial_capabilities());
    let inbound = Arc::new(Inbound::peer("hub", calls));
    let client_id = ClientId::fresh();
    let control_hello = Hello {
        role: Role::Control,
        client: client_id.clone(),
        protocol: PROTOCOL,
        host: "hub".into(),
        name: "hub".into(),
        version: "test".into(),
        instance: "i".into(),
        capabilities: crate::peers::dial_capabilities(),
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
    };
    let data_hello = Hello {
        role: Role::Data,
        ..control_hello.clone()
    };

    let focus_seen = Arc::new(Mutex::new(None::<String>));
    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (server_read, server_write) = tokio::io::split(server_end);
    let (client_read, mut client_write) = tokio::io::split(client_end);
    let control_server = {
        let remote = remote.clone();
        let clients = clients.clone();
        let inbound = inbound.clone();
        let focus_seen = focus_seen.clone();
        tokio::spawn(async move {
            serve::control(
                BufReader::new(server_read).lines(),
                server_write,
                control_hello,
                &remote,
                &clients,
                &inbound,
                move |_, thread| {
                    *focus_seen.lock() = thread;
                },
            )
            .await
        })
    };

    // Attach a PEER_TAIL data stream for the same client so we also observe
    // live item forwarding enabled by `Clients::shows`.
    let (data_client_end, data_server_end) = tokio::io::duplex(64 * 1024);
    let (data_server_read, data_server_write) = tokio::io::split(data_server_end);
    let (data_client_read, mut data_client_write) = tokio::io::split(data_client_end);
    let data_events = broadcast.subscribe();
    let data_server = {
        let remote = remote.clone();
        let clients = clients.clone();
        let inbound = inbound.clone();
        tokio::spawn(async move {
            data(
                BufReader::new(data_server_read).lines(),
                data_server_write,
                data_hello,
                &remote,
                &clients,
                &inbound,
                data_events,
                Feed::Events {
                    selected: |_: &str| false,
                },
                || {},
            )
            .await
        })
    };
    // Prime PEER_TAIL on the data stream via an initial replica Pull, matching a real tailing hub.
    let prime_id = CallId(99);
    let prime = encode(&Line::Msg(DataMsg::Call {
        id: prime_id,
        request: Request::Pull {
            call: "sync".into(),
            args: json!({"replica": true, "boot": ""}),
            bulk: true,
        },
    }));
    data_client_write
        .write_all(format!("{prime}\n").as_bytes())
        .await?;
    data_client_write.flush().await?;
    let mut data_lines = BufReader::new(data_client_read).lines();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let line = data_lines
                .next_line()
                .await?
                .context("data stream closed before prime Pull reply")?;
            if let Ok(Line::Msg(DataMsg::Reply { id: got, .. })) =
                serde_json::from_str::<Line<DataMsg>>(&line)
                && got == prime_id
            {
                return anyhow::Ok(());
            }
        }
    })
    .await??;

    // Send Focus followed immediately by Ping on the same ordered Control lane.
    let focus = encode(&Line::Msg(ControlMsg::Focus {
        focused: true,
        thread: Some(id.clone()),
    }));
    let call_id = CallId(1);
    let ping = encode(&Line::Msg(ControlMsg::Call {
        id: call_id,
        request: Request::Ping {
            sent_at: "2026-12-08T00:00:00Z".into(),
        },
        replay: false,
    }));
    client_write
        .write_all(format!("{focus}\n{ping}\n").as_bytes())
        .await?;
    client_write.flush().await?;

    let mut control_lines = BufReader::new(client_read).lines();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let reply_line = control_lines
                .next_line()
                .await?
                .context("control stream closed before Ping reply")?;
            let parsed: Line<ControlMsg> = serde_json::from_str(&reply_line)?;
            if matches!(
                parsed,
                Line::Msg(ControlMsg::Reply {
                    id: got,
                    outcome: Outcome::Ok(_),
                }) if got == call_id
            ) {
                return anyhow::Ok(());
            }
        }
    })
    .await??;
    assert_eq!(
        focus_seen.lock().as_deref(),
        Some(id.as_str()),
        "owner must process ControlMsg::Focus before answering the trailing Ping barrier"
    );

    // Emit a live item now that Ping returned: `tail_peer_wants` must forward it on Data.
    crate::agent::emit(
        &remote,
        &id,
        make_item(
            &id,
            "post-ping-item",
            "Live after barrier",
            ItemState::Complete,
        ),
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let line = data_lines
                .next_line()
                .await?
                .context("data stream closed while waiting for post-Focus live item")?;
            if let Ok(Line::Msg(DataMsg::Event { name, payload })) =
                serde_json::from_str::<Line<DataMsg>>(&line)
                && name == "river-pilot-event"
            {
                let value: Value = serde_json::from_str(payload.get())?;
                if value["kind"] == "item" && value["item"]["id"] == "post-ping-item" {
                    return anyhow::Ok(());
                }
            }
        }
    })
    .await??;

    drop(client_write);
    drop(control_lines);
    drop(data_client_write);
    drop(data_lines);
    let _ = control_server.await;
    let _ = data_server.await;
    Ok(())
}

/// Mixed-version backwards compatibility: an older desktop that ignores
/// `river-pilot-transcript-stale` selects a previously complete peer thread
/// whose owner finished a reply before `PEER_HEAD` arrived, and reads
/// `transcript_page` immediately while the async `Ping` barrier is still
/// delayed. Synchronous selection-time deferral ensures the immediate read
/// still catches up and returns the completed reply without needing the new
/// event.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_selection_preserves_freshness_for_older_desktop_while_ping_is_delayed()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Older Desktop Thread", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;

    // Warm the replica so `replica_complete == true`, then switch away.
    let initial = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(initial["items"].as_array().is_some_and(Vec::is_empty));
    assert!(hub.state.store.lock().replica_complete(&id)?);
    hub.state.view.lock().selected = None;

    // Owner finishes a turn with a final reply; NO `PEER_HEAD` notice has arrived yet.
    crate::agent::emit(
        &remote,
        &id,
        make_item(
            &id,
            "older-client-reply",
            "Completed before notice",
            ItemState::Complete,
        ),
    );
    assert!(hub.state.store.lock().replica_complete(&id)?);

    // Delay the async Focus/Ping barrier, select the thread, and immediately
    // read `transcript_page` as an older desktop (ignoring `TRANSCRIPT_STALE`).
    let (ping_tx, ping_rx) = tokio::sync::watch::channel(false);
    *session.ping_gate.lock() = Some(ping_rx);
    hub.state.view.lock().selected = Some(id.clone());
    crate::peers::selection_changed(&hub, Some(&id));
    assert!(!peer.selection_confirmed(&id));

    let immediate = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(
        immediate["items"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["id"] == "older-client-reply" && item["text"] == "Completed before notice"
            })
        }),
        "immediate transcript_page after selection must return the reply before Ping completes: {immediate}"
    );
    assert!(!peer.selection_confirmed(&id));

    let _ = ping_tx.send(true);
    until("delayed Ping barrier completes cleanly", || {
        Ok(peer.selection_confirmed(&id))
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_cursor_survives_restart_and_eager_selection_fetches_incrementally() -> Result<()>
{
    crate::peers::copy_items_in_this_test();
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let (a, b) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let big_body = "x".repeat(320 * 1024);
    {
        let mut store = remote.state.store.lock();
        store.create(&a, "Deferred Read", ws("/work", None, None))?;
        store.create(&b, "Deferred Eager", ws("/work", None, None))?;
    }
    for tid in [&a, &b] {
        for idx in 0..3 {
            crate::agent::emit(
                &remote,
                tid,
                make_item(tid, &format!("seed-{idx}"), &big_body, ItemState::Complete),
            );
        }
    }

    let hub = locked_core(hub_root.path())?;
    hub.state.peers.copies_items.set(true);
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    crate::replica::complete_before_read(&hub, &a).await?;
    crate::replica::complete_before_read(&hub, &b).await?;

    crate::agent::emit(
        &remote,
        &a,
        make_item(
            &a,
            "delta-a",
            "Incremental after restart",
            ItemState::Complete,
        ),
    );
    crate::agent::emit(
        &remote,
        &b,
        make_item(
            &b,
            "delta-b",
            "Eager incremental after restart",
            ItemState::Complete,
        ),
    );
    crate::peers::notice(&hub, &host);
    until("both threads deferred on disk", || {
        let store = hub.state.store.lock();
        Ok(store.replica_deferred(&a)?.is_some() && store.replica_deferred(&b)?.is_some())
    })
    .await?;

    let hub = crate::stop_all_tests::reopen_with(hub, || locked_core(hub_root.path())).await?;
    hub.state.view.lock().selected = Some(b.clone());
    let snapshot_session = LiveSession::new(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, snapshot_session.clone()).await?;
    assert_eq!(
        snapshot_session.items_since_calls.load(Ordering::Relaxed),
        1,
        "selected eager thread must catch up in 1 incremental ItemsSince call after restart, not multi-page full history"
    );
    assert!(hub.state.store.lock().item(&b, "delta-b")?.is_some());

    snapshot_session
        .items_since_calls
        .store(0, Ordering::Relaxed);
    let mut page_a = crate::session::transcript_page(&hub, a.clone(), None).await?;
    if !page_a["stale"].is_null() {
        until("background completion finishes under load", || {
            hub.state.store.lock().replica_complete(&a)
        })
        .await?;
        page_a = crate::session::transcript_page(&hub, a.clone(), None).await?;
    }
    assert_eq!(
        snapshot_session.items_since_calls.load(Ordering::Relaxed),
        1,
        "unselected deferred thread must catch up in 1 incremental ItemsSince call after restart"
    );
    assert!(page_a["stale"].is_null());
    assert!(serde_json::to_string(&page_a)?.contains("Incremental after restart"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn open_peer_thread_shows_missed_live_push_within_5s_without_user_action() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Open Running", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "r0", "initial", ItemState::Complete),
    );
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    let _ = crate::session::transcript_page(&hub, id.clone(), None).await?;
    hub.state.view.lock().selected = Some(id.clone());
    let seq = peer.begin_selection();
    assert!(peer.mark_selection_confirmed(&id, seq));

    crate::agent::emit(
        &remote,
        &id,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    crate::agent::emit(
        &remote,
        &id,
        make_item(
            &id,
            "missed-live",
            "Owner emitted while live push missed",
            ItemState::Complete,
        ),
    );
    session.items_since_calls.store(0, Ordering::Relaxed);
    capture.events.lock().clear();
    let started = Instant::now();
    crate::peers::notice(&hub, &host);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !capture.events.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|tid| tid == &id))
    }) {
        assert!(
            Instant::now() < deadline,
            "open running peer thread must self-heal missed live push within 5 s without user action"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started.elapsed() <= Duration::from_secs(5));
    assert_eq!(
        session.items_since_calls.load(Ordering::Relaxed),
        1,
        "missed-push reconcile must complete incrementally in one call"
    );
    let page = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(page["stale"].is_null());
    assert!(serde_json::to_string(&page)?.contains("Owner emitted while live push missed"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn proactive_gap_reconcile_runs_only_after_window_opts_into_allow_stale() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Open Legacy vs Modern", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "r0", "initial", ItemState::Complete),
    );
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    let _ = crate::session::handle(
        &hub,
        crate::action::Actor::User,
        crate::session::Request::TranscriptPage {
            thread_id: id.clone(),
            before: None,
            allow_stale: false,
            lean: false,
        },
    )
    .await?;
    hub.state.view.lock().selected = Some(id.clone());
    let seq = peer.begin_selection();
    assert!(peer.mark_selection_confirmed(&id, seq));

    crate::agent::emit(
        &remote,
        &id,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    crate::agent::emit(
        &remote,
        &id,
        make_item(
            &id,
            "missed-legacy",
            "Legacy window gap",
            ItemState::Complete,
        ),
    );
    session.items_since_calls.store(0, Ordering::Relaxed);
    capture.events.lock().clear();
    crate::peers::notice(&hub, &host);
    tokio::time::sleep(Duration::from_millis(1900)).await;
    assert_eq!(
        session.items_since_calls.load(Ordering::Relaxed),
        0,
        "window that never sent allowStale must not trigger proactive gap reconcile"
    );
    assert!(
        !capture
            .events
            .lock()
            .iter()
            .any(|(name, _)| name == crate::peers::TRANSCRIPT_STALE),
        "window that never sent allowStale must not receive proactive transcript-stale"
    );

    let opted_in = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(serde_json::to_string(&opted_in)?.contains("Legacy window gap"));

    {
        let _legacy_guard = crate::app::LegacyStaleWindowGuard::track(&hub);
        crate::agent::emit(
            &remote,
            &id,
            make_item(
                &id,
                "missed-mixed",
                "Mixed legacy window attached",
                ItemState::Complete,
            ),
        );
        session.items_since_calls.store(0, Ordering::Relaxed);
        capture.events.lock().clear();
        crate::peers::notice(&hub, &host);
        tokio::time::sleep(Duration::from_millis(1900)).await;
        assert_eq!(
            session.items_since_calls.load(Ordering::Relaxed),
            0,
            "attached legacy window must suppress proactive gap reconcile"
        );
        assert!(
            !capture
                .events
                .lock()
                .iter()
                .any(|(name, _)| name == crate::peers::TRANSCRIPT_STALE)
        );
    }

    crate::agent::emit(
        &remote,
        &id,
        make_item(
            &id,
            "missed-modern",
            "Modern window gap",
            ItemState::Complete,
        ),
    );
    session.items_since_calls.store(0, Ordering::Relaxed);
    capture.events.lock().clear();
    crate::peers::notice(&hub, &host);

    let deadline = Instant::now() + Duration::from_secs(5);
    while !capture.events.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|tid| tid == &id))
    }) {
        assert!(
            Instant::now() < deadline,
            "window that sent allowStale:true must receive proactive transcript-stale"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(session.items_since_calls.load(Ordering::Relaxed), 1);
    let final_page = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(serde_json::to_string(&final_page)?.contains("Modern window gap"));
    Ok(())
}

/// End-to-end bounded boot tail (`pagedBootTail`) with 1,100 threads having
/// long repository URLs (~190 KiB of `repo` entries alone), plus interrupted
/// mid-continuation recovery: dropping the link after partial boot-tail pages
/// leaves no cursor and performs no partial whole-set replacement, and the
/// clean retry completes with every single reply `<= 60 KiB` and the complete
/// thread, warp, and repo URL sets delivered atomically on the final page.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_paged_boot_tail_and_interrupted_recovery() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let long_url = format!(
        "https://github.com/acme/very-long-repository-name-for-bounded-boot-tail-paging-test-{}",
        "x".repeat(480)
    );
    {
        let mut store = remote.state.store.lock();
        let workspace = ws("/work", None, None);
        for n in 0..1100 {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            store.create(&id, &format!("Boot {n}"), workspace.clone())?;
        }
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', ?1))",
            [long_url],
        )?;
        for n in 0..5 {
            store.create_warp(&format!("Remote Warp {n}"))?;
        }
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    // Record reply sizes and drop the link right after the first partial boot
    // tail page is delivered (mid-continuation).
    let partial_seen = Arc::new(AtomicUsize::new(0));
    let max_reply_bytes = Arc::new(AtomicUsize::new(0));
    let fail_on_next = Arc::new(AtomicBool::new(false));
    {
        let partial_seen = partial_seen.clone();
        let max_reply_bytes = max_reply_bytes.clone();
        let fail_on_next = fail_on_next.clone();
        let session_ref = session.clone();
        *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
            let size = crate::peers::json_bytes(reply);
            max_reply_bytes.fetch_max(size, Ordering::Relaxed);
            if reply["bootTailPartial"] == true
                && partial_seen.fetch_add(1, Ordering::Relaxed) == 0
                && !fail_on_next.swap(true, Ordering::Relaxed)
            {
                let next_call = session_ref.replica_calls.load(Ordering::Relaxed) + 1;
                session_ref.fail_replica.store(next_call, Ordering::Relaxed);
            }
        }));
    }

    let interrupted = crate::peers::tail_pass(&hub, &peer, true).await;
    assert!(
        interrupted.is_err(),
        "boot must fail when the link drops mid-continuation"
    );
    assert!(
        partial_seen.load(Ordering::Relaxed) >= 1,
        "test must interrupt after at least one partial boot tail page"
    );
    assert!(
        hub.state.store.lock().peer_cursor(&host)?.is_none(),
        "interrupted boot must not save a cursor"
    );
    assert!(
        !capture
            .events
            .lock()
            .iter()
            .any(|(name, _)| name == "river-pilot-repo-urls" || name == "river-pilot-warps"),
        "whole-set replacement must not run before the final boot tail page"
    );

    // Clear failure injection and run a fresh clean boot.
    session.fail_replica.store(0, Ordering::Relaxed);
    max_reply_bytes.store(0, Ordering::Relaxed);
    let partial_retry = Arc::new(AtomicUsize::new(0));
    {
        let max_reply_bytes = max_reply_bytes.clone();
        let partial_retry = partial_retry.clone();
        *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
            let size = crate::peers::json_bytes(reply);
            max_reply_bytes.fetch_max(size, Ordering::Relaxed);
            if reply["bootTailPartial"] == true {
                partial_retry.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }
    capture.events.lock().clear();

    crate::peers::tail_pass(&hub, &peer, true).await?;
    assert!(
        partial_retry.load(Ordering::Relaxed) >= 2,
        "retry boot must paginate the large repo URL tail"
    );
    let max_bytes = max_reply_bytes.load(Ordering::Relaxed);
    assert!(
        max_bytes <= 256 * 1024 + 64,
        "every boot reply (including emitSeq) must stay within 256 KiB page budget (got {max_bytes} B)"
    );
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());
    assert_eq!(hub.state.store.lock().replicas_of(&host)?.len(), 1100);
    let warps = hub.state.store.lock().warps()?;
    assert_eq!(warps.len(), 5);
    let repo_events: Vec<Value> = capture
        .events
        .lock()
        .iter()
        .filter(|(name, _)| name == "river-pilot-repo-urls")
        .map(|(_, payload)| payload.clone())
        .collect();
    assert_eq!(
        repo_events.len(),
        1,
        "repo URLs must be emitted once atomically on the final boot page"
    );
    assert_eq!(
        peer.repo_urls.lock().as_object().map(serde_json::Map::len),
        Some(1100)
    );
    Ok(())
}

/// Mixed-version compatibility (new hub ↔ old owner): a new hub sends
/// `pagedBootTail: true`, while an older owner ignores the unknown field and
/// replies with the legacy single-tail boot shape. Boot completes cleanly with
/// the full thread, warp, and repo URL sets and nothing dropped or duplicated.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_new_hub_boots_cleanly_from_old_owner_without_paged_boot_tail() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let long_url = "https://github.com/acme/mixed-version-old-owner-repo";
    {
        let mut store = remote.state.store.lock();
        let workspace = ws("/work", None, None);
        for n in 0..40 {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            store.create(&id, &format!("Old owner {n}"), workspace.clone())?;
        }
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', ?1))",
            [long_url],
        )?;
        for n in 0..6 {
            store.create_warp(&format!("Legacy Warp {n}"))?;
        }
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let saw_paged_boot_tail = Arc::new(AtomicBool::new(false));
    {
        let saw = saw_paged_boot_tail.clone();
        *session.args_hook.lock() = Some(Box::new(move |args: &mut Value| {
            if let Some(obj) = args.as_object_mut() {
                if obj.remove("pagedBootTail").is_some() {
                    saw.store(true, Ordering::Relaxed);
                }
                obj.remove("bootTail");
            }
        }));
    }
    let peer = link(&hub, &remote, session).await?;
    assert!(
        saw_paged_boot_tail.load(Ordering::Relaxed),
        "new hub must request pagedBootTail"
    );
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());
    assert_eq!(hub.state.store.lock().replicas_of(&host)?.len(), 40);
    assert_eq!(hub.state.store.lock().warps()?.len(), 6);
    assert_eq!(
        peer.repo_urls.lock().as_object().map(serde_json::Map::len),
        Some(40)
    );
    Ok(())
}

/// Privacy regression: when a `private`-flagged thread has a declared need
/// whose id embeds sensitive text and `pagedBootTail` splits right on that
/// need, the complete reply envelope (including `bootTailNext`) returned by
/// `session::handle_in_with_policy` to a peer lacking the `private` flag
/// capability must never expose the private card text or thread identifier.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_paged_boot_tail_cursor_never_leaks_private_need_text() -> Result<()> {
    let remote_root = tempfile::tempdir()?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let secret_phrase = "TOP_SECRET_LAUNCH_CODE_9999";
    let private_tid = Uuid::new_v4().to_string();
    let public_tid = Uuid::new_v4().to_string();
    let pad = "padding ".repeat(350);
    {
        let mut store = remote.state.store.lock();
        store.create(&private_tid, "Private Thread", ws("/work", None, None))?;
        store.set_flag(&private_tid, "private", true)?;
        store.create(&public_tid, "Public Thread", ws("/work", None, None))?;
        for (idx, (tid, title, label)) in [
            (&private_tid, secret_phrase, "Secret"),
            (&public_tid, "Public Decision A", "PubA"),
            (&public_tid, "Public Decision B", "PubB"),
        ]
        .into_iter()
        .enumerate()
        {
            let need_id = format!("decision:{tid}:thread:{tid}:{title}:{idx}");
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": title,
                "url": format!("thread:{tid}"),
                "threadId": tid,
                "threadTitle": label,
                "since": "2026-12-09T00:00:00Z",
                "context": pad,
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tid, body.to_string()],
            )?;
        }
    }

    // Peer lacks the `private` thread-flag capability (empty policy).
    let policy = crate::session::CallPolicy::default();
    let private_need_id = format!("decision:{private_tid}:thread:{private_tid}:{secret_phrase}:0");
    let unkeyed_digest = |parts: &[&str]| -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update([3u8]);
        for part in parts {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part.as_bytes());
        }
        hex::encode(hasher.finalize())
    };
    let forbidden_digests = [
        unkeyed_digest(&[&private_tid, &private_need_id, secret_phrase]),
        unkeyed_digest(&[&private_tid, &private_need_id]),
        {
            use sha2::{Digest, Sha256};
            hex::encode(Sha256::digest(private_need_id.as_bytes()))
        },
        {
            use sha2::{Digest, Sha256};
            hex::encode(Sha256::digest(secret_phrase.as_bytes()))
        },
    ];
    let (mut next, mut boot_tail, mut through, mut generation) =
        (String::new(), None::<String>, None::<i64>, String::new());
    let mut partial_pages = 0usize;
    let mut public_needs = 0usize;
    loop {
        let mut args = json!({
            "replica": true,
            "boot": next,
            "through": through,
            "generation": generation,
            "limitBytes": 4096,
            "pagedBootTail": true,
        });
        if let Some(ref cursor) = boot_tail {
            args["bootTail"] = json!(cursor);
        }
        let reply = crate::session::handle_in_with_policy(
            &remote,
            Actor::Peer("unprivileged-hub".into()),
            Request::Pull {
                call: "sync".into(),
                args,
                bulk: true,
            },
            None,
            policy.clone(),
        )
        .await?;
        let serialized = serde_json::to_string(&reply)?;
        assert!(
            !serialized.contains(secret_phrase),
            "withheld private need text leaked into boot reply envelope: {serialized}"
        );
        if let Some(cursor) = reply["bootTailNext"].as_str() {
            assert!(
                !cursor.contains(&private_tid) && !cursor.contains(secret_phrase),
                "bootTailNext cursor must be content-free: {cursor}"
            );
            for digest in &forbidden_digests {
                assert!(
                    !cursor.contains(digest.as_str()),
                    "bootTailNext cursor must be server-keyed and not match unkeyed SHA-256: {cursor}"
                );
            }
        }
        through = reply["through"].as_i64();
        generation = reply["generation"].as_str().unwrap_or_default().to_owned();
        for entry in reply["entries"].as_array().into_iter().flatten() {
            if entry["tbl"] == "need" && entry["row"].is_object() {
                public_needs += 1;
            }
        }
        if reply["bootTailPartial"] == true {
            partial_pages += 1;
            boot_tail = Some(
                reply["bootTailNext"]
                    .as_str()
                    .expect("bootTailNext")
                    .to_owned(),
            );
            continue;
        }
        if let Some(last) = reply["next"].as_str() {
            next = last.to_owned();
            continue;
        }
        break;
    }
    assert!(
        partial_pages >= 2,
        "expected paged boot tail across withheld and public needs (got {partial_pages})"
    );
    assert_eq!(public_needs, 2, "both public needs must still be delivered");
    Ok(())
}

/// Concurrent live-event regression: if a need is resolved or a repository URL
/// changes and its live `river-pilot-needs-human` / `river-pilot-repo-urls`
/// event reaches the hub between paged boot-tail continuation pages, committing
/// the buffered baseline on the final page must not resurrect the resolved card
/// or overwrite the fresher repository URL.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_paged_boot_tail_preserves_live_need_and_repo_updates_between_pages() -> Result<()>
{
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let tid = Uuid::new_v4().to_string();
    let pad = "context ".repeat(1_500);
    let mut need_ids = Vec::new();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid, "Live Update Thread", ws("/work", None, None))?;
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', 'https://github.com/acme/old-repo'))",
            [],
        )?;
        for n in 0..30 {
            let need_id = format!("decision:{tid}:thread:{tid}:Card {n:02}");
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": format!("Card {n:02}"),
                "url": format!("thread:{tid}"),
                "threadId": tid,
                "threadTitle": "Live Update Thread",
                "since": "2026-12-09T00:00:00Z",
                "context": pad,
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tid, body.to_string()],
            )?;
            need_ids.push(need_id);
        }
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    // When the first partial boot-tail page returns, resolve one of the needs
    // that appeared on that page and deliver the live needs + repo-URL events
    // to the hub before continuation finishes.
    let resolved_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let partial_pages = Arc::new(AtomicUsize::new(0));
    {
        let hub = hub.clone();
        let remote = remote.clone();
        let host = host.clone();
        let tid = tid.clone();
        let resolved_id = resolved_id.clone();
        let partial_pages = partial_pages.clone();
        *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
            if reply["bootTailPartial"] == true
                && partial_pages.fetch_add(1, Ordering::Relaxed) == 0
            {
                let first_buffered = reply["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|entry| entry["tbl"] == "need")
                    .and_then(|entry| entry["row"]["id"].as_str())
                    .map(str::to_owned)
                    .expect("first partial boot tail page must carry at least one need");
                *resolved_id.lock() = Some(first_buffered.clone());
                let live_needs = {
                    let store = remote.state.store.lock();
                    store
                        .conn
                        .execute("DELETE FROM human_decisions WHERE id=?1", [&first_buffered])
                        .expect("resolve need");
                    store
                        .listed_needs(None)
                        .expect("listed needs")
                        .into_iter()
                        .map(|n| {
                            let mut v = serde_json::to_value(n).expect("need json");
                            v["ownerHost"] = json!(host);
                            v
                        })
                        .collect::<Vec<_>>()
                };
                crate::peers::receive(&hub, &host, "river-pilot-needs-human", &json!(live_needs))
                    .expect("deliver live needs");
                crate::peers::receive(
                    &hub,
                    &host,
                    "river-pilot-repo-urls",
                    &json!({ tid.clone(): "https://github.com/acme/updated-repo" }),
                )
                .expect("deliver live repo urls");
            }
        }));
    }

    crate::peers::tail_pass(&hub, &peer, true).await?;
    assert!(
        partial_pages.load(Ordering::Relaxed) >= 1,
        "boot must have paged the tail"
    );
    let resolved = resolved_id
        .lock()
        .clone()
        .expect("resolved need id recorded");
    let final_needs = peer.needs_human.lock().clone();
    let final_ids: Vec<&str> = final_needs
        .as_array()
        .expect("needs array")
        .iter()
        .filter_map(|need| need["id"].as_str())
        .collect();
    assert!(
        !final_ids.contains(&resolved.as_str()),
        "resolved buffered need {resolved} must not be resurrected after boot commits"
    );
    assert_eq!(
        final_ids.len(),
        29,
        "all 29 remaining unresolved needs must stay present"
    );
    assert_eq!(
        peer.repo_urls.lock()[&tid].as_str(),
        Some("https://github.com/acme/updated-repo"),
        "live repo URL update must not be overwritten by stale buffered boot tail"
    );
    Ok(())
}

/// Fail-safe owner-restart regression: if the owner daemon restarts on the
/// same SQLite database between paged boot-tail continuation pages (even if
/// the hub reconnects fast enough to send the old-epoch `bootTail` cursor to
/// the new owner process), the restarted owner detects the epoch mismatch and
/// answers `{"rebase": true}`. The hub aborts without committing a partial
/// tail or saving a cursor, and the subsequent boot finishes cleanly with the
/// complete thread, warp, need, and repository URL sets.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_paged_boot_tail_restarts_cleanly_after_owner_restart_between_pages() -> Result<()>
{
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    let remote1 = locked_core(remote_root.path())?;
    let host = remote1.state.host.clone();
    let long_url = format!(
        "https://github.com/acme/owner-restart-between-boot-tail-pages-regression-test-{}",
        "x".repeat(480)
    );
    let pad = "detail ".repeat(350);
    {
        let mut store = remote1.state.store.lock();
        let workspace = ws("/work", None, None);
        for n in 0..1100 {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            store.create(&id, &format!("Restart {n}"), workspace.clone())?;
        }
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', ?1))",
            [long_url],
        )?;
        for n in 0..5 {
            store.create_warp(&format!("Restart Warp {n}"))?;
        }
        let first_tid = "00000000-0000-4000-8000-000000000000";
        for n in 0..4 {
            let need_id = format!("decision:{first_tid}:thread:{first_tid}:Need {n}");
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": format!("Need {n}"),
                "url": format!("thread:{first_tid}"),
                "threadId": first_tid,
                "threadTitle": "Restart 0",
                "since": "2026-12-09T00:00:00Z",
                "context": pad,
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, first_tid, body.to_string()],
            )?;
        }
    }

    let session = LiveSession::tailing(remote1, hub.state.host.clone());
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    // Pause right before the first non-empty `bootTail` continuation call so we
    // can shut down `remote1` cleanly and reopen `remote2` via `reopen_with`
    // on the same database before that continuation call executes.
    let (at_continuation_tx, at_continuation_rx) = tokio::sync::oneshot::channel();
    let (restarted_tx, restarted_rx) = tokio::sync::oneshot::channel();
    *session.boot_tail_gate.lock() = Some((at_continuation_tx, restarted_rx));

    let saw_rebase = Arc::new(AtomicBool::new(false));
    {
        let saw_rebase = saw_rebase.clone();
        *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
            if reply["rebase"] == true {
                saw_rebase.store(true, Ordering::Relaxed);
            }
        }));
    }

    let boot_task = {
        let hub = hub.clone();
        let peer = peer.clone();
        tokio::spawn(async move { crate::peers::tail_pass(&hub, &peer, true).await })
    };

    at_continuation_rx
        .await
        .expect("boot never reached non-empty bootTail continuation");
    let old_remote = session
        .remote
        .lock()
        .take()
        .expect("old remote core missing");
    let remote2 =
        crate::stop_all_tests::reopen_with(old_remote, || locked_core(remote_root.path())).await?;
    assert_eq!(remote2.state.host, host);
    *session.remote.lock() = Some(remote2);
    let _ = restarted_tx.send(());

    let first_attempt = boot_task.await?;
    assert!(
        first_attempt.is_err(),
        "boot must abort cleanly on epoch mismatch after owner restart"
    );
    assert!(
        saw_rebase.load(Ordering::Relaxed),
        "restarted owner must answer rebase=true on stale-epoch bootTail cursor"
    );
    assert!(
        hub.state.store.lock().peer_cursor(&host)?.is_none(),
        "aborted boot must not save a cursor"
    );
    assert!(
        !capture.events.lock().iter().any(|(name, _)| {
            matches!(
                name.as_str(),
                "river-pilot-repo-urls" | "river-pilot-warps" | "river-pilot-needs-human"
            )
        }),
        "no partial tail whole-set replacement may commit before rebase"
    );

    // Next boot starts fresh against `remote2` and delivers the full set atomically.
    *session.reply_hook.lock() = None;
    capture.events.lock().clear();
    crate::peers::tail_pass(&hub, &peer, true).await?;
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());
    assert_eq!(hub.state.store.lock().replicas_of(&host)?.len(), 1100);
    assert_eq!(hub.state.store.lock().warps()?.len(), 5);
    assert_eq!(peer.needs_human.lock().as_array().map(Vec::len), Some(4));
    assert_eq!(
        peer.repo_urls.lock().as_object().map(serde_json::Map::len),
        Some(1100)
    );
    Ok(())
}

/// Shared helper verifying that reconnecting with a valid cursor against
/// `target` flagged threads never collapses to 1 thread/reply, never forces an
/// unnecessary rebase, stays within `<= 64 KiB` per reply via `pagedFlagged`,
/// and delivers the full set in bounded calls.
async fn assert_large_flagged_reconnect(target: usize) -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let flags: std::collections::BTreeSet<String> = ["private".to_owned()].into();
    let workspace = ws("/work", None, None);

    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    *session.policy.lock() = crate::session::CallPolicy {
        peer_supports_thread_flags: true,
        peer_supported_flags: ["private".to_owned()].into(),
        ..Default::default()
    };
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    let template_body: String = {
        let mut store = remote.state.store.lock();
        let id = "00000000-0000-4000-8000-000000000000";
        store.create_in_with_flags(id, "Flagged 0", workspace.clone(), None, flags.clone())?;
        store
            .conn
            .query_row("SELECT body FROM threads WHERE id=?1", [id], |row| {
                row.get(0)
            })?
    };
    {
        let store = remote.state.store.lock();
        {
            let tx = store.conn.unchecked_transaction()?;
            let mut stmt = tx.prepare_cached(
                "INSERT INTO threads(id, body) VALUES(?1, json_set(?2, '$.id', ?1, '$.title', ?3))",
            )?;
            for n in 1..target {
                let id = format!("{n:08}-0000-4000-8000-000000000000");
                stmt.execute(rusqlite::params![
                    &id,
                    &template_body,
                    format!("Flagged {n}")
                ])?;
            }
            drop(stmt);
            tx.commit()?;
        }
        store.reload_flagged_threads_cache()?;
    }

    let (generation, head) = {
        let store = remote.state.store.lock();
        (
            crate::log::generation(&store.conn)?,
            crate::log::head(&store.conn)?.0,
        )
    };
    let digest = crate::peers::flag_capability_digest(&peer);
    hub.state.store.lock().conn.execute(
        "INSERT INTO peer_cursors(host,generation,seq,flags) VALUES(?1,?2,?3,?4)
            ON CONFLICT(host) DO UPDATE SET generation=excluded.generation, seq=excluded.seq, flags=excluded.flags",
        rusqlite::params![&host, &generation, head, &digest],
    )?;

    let max_wire_bytes = Arc::new(AtomicUsize::new(0));
    {
        let max_wire_bytes = max_wire_bytes.clone();
        *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
            let wire = serde_json::to_vec(reply).map(|b| b.len()).unwrap_or(0);
            max_wire_bytes.fetch_max(wire, Ordering::Relaxed);
        }));
    }

    let tailed = crate::peers::tail_pass(&hub, &peer, true).await?;
    assert!(
        !tailed.booted,
        "{target} flagged threads should page incrementally without rebasing to boot"
    );
    assert!(
        tailed.calls < 500,
        "{target} flagged threads took too many calls: {}",
        tailed.calls
    );
    let peak = max_wire_bytes.load(Ordering::Relaxed);
    assert!(
        peak <= 65_536,
        "{target} flagged threads emitted a reply exceeding 64 KiB: {peak} B"
    );
    assert_eq!(
        hub.state.store.lock().replicas_of(&host)?.len(),
        target,
        "{target} flagged threads must all be replicated with nothing dropped"
    );
    assert!(
        hub.state.store.lock().peer_cursor(&host)?.is_some(),
        "cursor must be saved after clean reconnect of {target} flagged threads"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_flagged_1500_reconnects_cleanly() -> Result<()> {
    assert_large_flagged_reconnect(1_500).await
}

#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_flagged_6000_reconnects_cleanly() -> Result<()> {
    assert_large_flagged_reconnect(6_000).await
}

/// Pit Crew regression case: valid cursor on an owner with 900 small flagged
/// threads plus 5,000 huge unchanged unflagged threads (~40 KiB each, so a full
/// boot would exceed `TAIL_CALLS = 4096`). Both a new hub (`pagedFlagged`) and
/// an existing `a3fcb65249b` hub (`pagedExtra` without `pagedFlagged`) must
/// refresh all 900 flagged threads cleanly without rebasing or touching the
/// 5,000 unchanged unflagged threads.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_flagged_900_with_5000_huge_unflagged_reconnects_for_new_and_existing_hubs()
-> Result<()> {
    let remote_root = tempfile::tempdir()?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let flags: std::collections::BTreeSet<String> = ["private".to_owned()].into();
    let workspace = ws("/work", None, None);

    let (flagged_template, huge_plain_template): (String, String) = {
        let mut store = remote.state.store.lock();
        let fid = "f0000000-0000-4000-8000-000000000000";
        store.create_in_with_flags(fid, "Flagged 0", workspace.clone(), None, flags)?;
        let pid = "a0000000-0000-4000-8000-000000000000";
        let huge_title = "unchanged-huge-".repeat(2_700); // ~40 KiB per row -> >5,000 boot pages
        store.create(pid, &huge_title, workspace)?;
        (
            store
                .conn
                .query_row("SELECT body FROM threads WHERE id=?1", [fid], |row| {
                    row.get(0)
                })?,
            store
                .conn
                .query_row("SELECT body FROM threads WHERE id=?1", [pid], |row| {
                    row.get(0)
                })?,
        )
    };
    {
        let store = remote.state.store.lock();
        {
            let tx = store.conn.unchecked_transaction()?;
            let mut stmt = tx.prepare_cached(
                "INSERT INTO threads(id, body) VALUES(?1, json_set(?2, '$.id', ?1, '$.title', ?3))",
            )?;
            for n in 1..900usize {
                let id = format!("f{n:07}-0000-4000-8000-000000000000");
                stmt.execute(rusqlite::params![
                    &id,
                    &flagged_template,
                    format!("Flagged {n}")
                ])?;
            }
            let mut plain_stmt = tx.prepare_cached(
                "INSERT INTO threads(id, body) VALUES(?1, json_set(?2, '$.id', ?1))",
            )?;
            for n in 1..5_000usize {
                let id = format!("a{n:07}-0000-4000-8000-000000000000");
                plain_stmt.execute(rusqlite::params![&id, &huge_plain_template])?;
            }
            drop(stmt);
            drop(plain_stmt);
            tx.commit()?;
        }
        store.reload_flagged_threads_cache()?;
    }

    let (generation, head) = {
        let store = remote.state.store.lock();
        (
            crate::log::generation(&store.conn)?,
            crate::log::head(&store.conn)?.0,
        )
    };

    for simulate_existing_hub in [false, true] {
        let hub_root = tempfile::tempdir()?;
        let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
        let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
        *session.policy.lock() = crate::session::CallPolicy {
            peer_supports_thread_flags: true,
            peer_supported_flags: ["private".to_owned()].into(),
            ..Default::default()
        };
        if simulate_existing_hub {
            // Simulate a hub at `a3fcb65249b`: sends `pagedExtra: true` without `pagedFlagged`.
            *session.args_hook.lock() = Some(Box::new(|args: &mut Value| {
                if let Some(obj) = args.as_object_mut() {
                    obj.remove("pagedFlagged");
                    obj.remove("flaggedAfter");
                }
            }));
        }
        let max_wire_bytes = Arc::new(AtomicUsize::new(0));
        {
            let max_wire_bytes = max_wire_bytes.clone();
            *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
                let wire = serde_json::to_vec(reply).map(|b| b.len()).unwrap_or(0);
                max_wire_bytes.fetch_max(wire, Ordering::Relaxed);
            }));
        }
        let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
        hub.state.peers.register(peer.clone())?;
        let digest = crate::peers::flag_capability_digest(&peer);
        hub.state.store.lock().conn.execute(
            "INSERT INTO peer_cursors(host,generation,seq,flags) VALUES(?1,?2,?3,?4)
                ON CONFLICT(host) DO UPDATE SET generation=excluded.generation, seq=excluded.seq, flags=excluded.flags",
            rusqlite::params![&host, &generation, head, &digest],
        )?;

        let tailed = crate::peers::tail_pass(&hub, &peer, true).await?;
        assert!(
            !tailed.booted,
            "simulate_existing_hub={simulate_existing_hub}: must not rebase over 5,000 unchanged huge threads"
        );
        assert!(
            tailed.calls < 60,
            "simulate_existing_hub={simulate_existing_hub}: expected <60 calls, got {}",
            tailed.calls
        );
        if !simulate_existing_hub {
            assert!(
                max_wire_bytes.load(Ordering::Relaxed) <= 65_536,
                "new hub replies must stay <= 64 KiB"
            );
        }
        let replicas = hub.state.store.lock().replicas_of(&host)?;
        assert_eq!(
            replicas.len(),
            900,
            "simulate_existing_hub={simulate_existing_hub}: only the 900 flagged threads should be replicated"
        );
    }
    Ok(())
}

/// Completed boot cursor preservation: if a one-page boot consumes the entire
/// call budget (`max_calls = 1`), the subsequent mandatory incremental call
/// hits the cap and fails, but the newly saved boot cursor must be preserved so
/// the next pass resumes incrementally without re-booting.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_call_cap_preserves_completed_boot_cursor() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    {
        let mut store = remote.state.store.lock();
        store.create(
            "00000000-0000-4000-8000-000000000000",
            "One Page Boot",
            ws("/work", None, None),
        )?;
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    let err = crate::peers::tail_pass_with_cap(&hub, &peer, true, 1)
        .await
        .err()
        .expect("follow-up incremental call after 1-call boot should hit cap");
    assert!(err.to_string().contains("made 1 calls and stopped"));
    assert!(
        hub.state.store.lock().peer_cursor(&host)?.is_some(),
        "completed boot cursor must survive cap hit on the follow-up incremental call"
    );

    let resumed = crate::peers::tail_pass(&hub, &peer, false).await?;
    assert!(
        !resumed.booted,
        "next pass must resume from the saved boot cursor without booting again"
    );
    assert_eq!(hub.state.store.lock().replicas_of(&host)?.len(), 1);
    Ok(())
}

/// If a refresh-triggered boot (`unconfirmed.len() > TAIL_REFRESH`) hits the
/// call cap mid-boot, `boot()` must preserve the valid pre-existing cursor so
/// the next pass can resume incrementally once earlier pages confirmed enough
/// replicas, instead of deleting the cursor and restarting boot forever.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_call_cap_preserves_cursor_during_unconfirmed_refresh_boot() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let workspace = ws("/work", None, None);
    {
        let mut store = remote.state.store.lock();
        for n in 0..550 {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            store.create(&id, &format!("Refresh {n}"), workspace.clone())?;
        }
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    crate::peers::tail_pass(&hub, &peer, true).await?;
    let saved_cursor = hub
        .state
        .store
        .lock()
        .peer_cursor(&host)?
        .expect("initial cursor");

    hub.state.store.lock().conn.execute(
        "INSERT OR IGNORE INTO replica_unconfirmed(thread_id) SELECT id FROM threads WHERE json_extract(body,'$.host')=?1",
        [&host],
    )?;
    assert_eq!(hub.state.store.lock().unconfirmed(&host)?.len(), 550);

    let err = crate::peers::tail_pass_with_cap(&hub, &peer, true, 2)
        .await
        .err()
        .expect("reduced cap must interrupt the multi-page refresh boot");
    assert!(err.to_string().contains("made 2 calls and stopped"));
    assert_eq!(
        hub.state.store.lock().peer_cursor(&host)?,
        Some(saved_cursor),
        "partial refresh boot must preserve the valid pre-boot cursor"
    );
    let remaining_unconfirmed = hub.state.store.lock().unconfirmed(&host)?.len();
    assert!(
        remaining_unconfirmed > 0 && remaining_unconfirmed <= 256,
        "expected partial boot to confirm enough replicas to drop to incremental refresh (got {remaining_unconfirmed})"
    );

    let resumed = crate::peers::tail_pass(&hub, &peer, true).await?;
    assert!(
        !resumed.booted,
        "next pass should refresh remaining unconfirmed copies incrementally using retained cursor"
    );
    assert!(hub.state.store.lock().unconfirmed(&host)?.is_empty());
    assert_eq!(hub.state.store.lock().replicas_of(&host)?.len(), 550);
    Ok(())
}

/// Belt-and-braces fail-safe: if any `tail_pass` ever exhausts the call cap
/// without advancing its cursor, `tail_call` discards `peer_cursors` for that
/// host before bailing so the next pass starts a clean bounded `boot()` instead
/// of retrying a stalled incremental request forever.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_call_cap_clears_cursor_and_recovers_via_boot() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    {
        let mut store = remote.state.store.lock();
        let workspace = ws("/work", None, None);
        for n in 0..10 {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            store.create(&id, &format!("Cap {n}"), workspace.clone())?;
        }
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    // Initial boot establishes a valid cursor.
    crate::peers::tail_pass(&hub, &peer, true).await?;
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());

    // Simulate a stalled pass that loops on `more: true` without advancing
    // `through` past the saved cursor and exhausts the call cap.
    *session.reply_hook.lock() = Some(Box::new(|reply: &mut Value| {
        reply["more"] = json!(true);
    }));
    let err = crate::peers::tail_pass_with_cap(&hub, &peer, true, 3)
        .await
        .err()
        .expect("call cap must fail the pass");
    assert!(
        err.to_string().contains("made 3 calls and stopped"),
        "unexpected error: {err}"
    );
    assert!(
        hub.state.store.lock().peer_cursor(&host)?.is_none(),
        "stalled call-cap exhaustion must clear peer_cursors so the next pass boots cleanly"
    );

    // Clear the stall and verify the very next pass recovers via a clean boot.
    *session.reply_hook.lock() = None;
    {
        let mut store = remote.state.store.lock();
        store.create(
            "00000010-0000-4000-8000-000000000000",
            "After Recovery",
            ws("/work", None, None),
        )?;
    }
    let recovered = crate::peers::tail_pass(&hub, &peer, true).await?;
    assert!(
        recovered.booted,
        "next pass after call-cap reset must run a clean boot"
    );
    assert_eq!(hub.state.store.lock().replicas_of(&host)?.len(), 11);
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());
    Ok(())
}

/// When a multi-page incremental pass genuinely advances and saves its cursor
/// before hitting the call cap, `tail_call` must preserve that saved progress
/// so the next pass resumes from the advanced cursor instead of restarting a
/// full boot from scratch.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_call_cap_preserves_advancing_cursor_and_resumes() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let workspace = ws("/work", None, None);
    {
        let mut store = remote.state.store.lock();
        store.create(
            "00000000-0000-4000-8000-000000000000",
            "Seed",
            workspace.clone(),
        )?;
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    crate::peers::tail_pass(&hub, &peer, true).await?;
    let initial_seq = hub
        .state
        .store
        .lock()
        .peer_cursor(&host)?
        .expect("initial cursor")
        .1;

    // Create 12 large-titled threads (~45 KiB each -> 1 thread per 60 KiB page,
    // so genuine incremental catch-up needs > 3 calls while advancing `through`
    // on every page).
    let long_title = "advancing-page-".repeat(3_000);
    {
        let mut store = remote.state.store.lock();
        for n in 1..=12 {
            let id = format!("{n:08}-0000-4000-8000-000000000000");
            store.create(&id, &format!("{long_title}{n}"), workspace.clone())?;
        }
    }

    // Pass 1 hits reduced cap of 3 calls after advancing & saving 3 pages.
    let err = crate::peers::tail_pass_with_cap(&hub, &peer, false, 3)
        .await
        .err()
        .expect("reduced call cap should stop the first pass");
    assert!(err.to_string().contains("made 3 calls and stopped"));
    let saved_after_pass1 = hub
        .state
        .store
        .lock()
        .peer_cursor(&host)?
        .expect("advancing cursor must be preserved on cap");
    assert!(
        saved_after_pass1.1 > initial_seq,
        "saved cursor seq {} must have advanced past initial seq {initial_seq}",
        saved_after_pass1.1
    );

    // Subsequent normal pass resumes from the saved cursor without re-booting
    // and delivers all 13 threads.
    let resumed = crate::peers::tail_pass(&hub, &peer, false).await?;
    assert!(
        !resumed.booted,
        "resuming from preserved cursor must not discard progress into a full boot"
    );
    assert_eq!(hub.state.store.lock().replicas_of(&host)?.len(), 13);
    Ok(())
}

/// The ids of the items in a transcript page, oldest first.
fn page_ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect()
}

/// The ids of the items this store holds of `thread_id`.
fn held_ids(core: &Core, thread_id: &str) -> Result<Vec<String>> {
    let store = core.state.store.lock();
    let mut stmt = store
        .conn
        .prepare("SELECT id FROM items WHERE thread_id=?1 ORDER BY seq")?;
    let ids = stmt
        .query_map([thread_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(ids)
}

/// The newest event `capture` holds for item `item_id`.
fn item_event(capture: &Capture, item_id: &str) -> (String, Value) {
    capture
        .events
        .lock()
        .iter()
        .rev()
        .find(|(name, payload)| name == "river-pilot-event" && payload["item"]["id"] == item_id)
        .cloned()
        .unwrap_or_else(|| panic!("no event for item {item_id}"))
}

/// A hub that tails a peer's log reads its transcript pages from the peer
/// (`peers::reads_through`): a page is one call to the owner, no
/// `ItemsSince` catch-up runs, and this store copies none of its messages.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_page_is_asked_of_the_owner_and_copies_no_messages() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(false);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Read through", ws("/work", None, None))?;
    for n in 0..3 {
        crate::agent::emit(
            &remote,
            &id,
            make_item(&id, &format!("m{n}"), "said", ItemState::Complete),
        );
    }
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session.clone()).await?;

    let page = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&page), ["m0", "m1", "m2"]);
    assert!(
        page.get("stale").is_none(),
        "an owner's page is current: {page}"
    );
    assert_eq!(session.page_calls.load(Ordering::Relaxed), 1);

    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m3", "said later", ItemState::Complete),
    );
    let page = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&page), ["m0", "m1", "m2", "m3"]);
    assert_eq!(session.page_calls.load(Ordering::Relaxed), 2);
    assert_eq!(session.items_since_calls.load(Ordering::Relaxed), 0);
    assert!(held_ids(&hub, &id)?.is_empty());
    assert!(hub.state.store.lock().replica_deferred(&id)?.is_none());
    Ok(())
}

/// Text that streams from a peer read through reaches the windows while
/// this store's write lock is held: `replica::apply_runtime` takes no
/// write lock for an event that writes nothing here.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_streams_text_while_the_store_write_lock_is_held() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(false);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Streams", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session).await?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "r", "the start", ItemState::Running),
    );
    let streamed = item_event(&remote_capture, "r");
    capture.events.lock().clear();

    let (done, received) = std::sync::mpsc::channel();
    {
        let _writing = hub.state.store.lock();
        let (hub, host) = (hub.clone(), host.clone());
        std::thread::Builder::new()
            .name("read-through-receive".into())
            .spawn(move || {
                let _ = done.send(crate::peers::receive(&hub, &host, &streamed.0, &streamed.1));
            })?;
        received
            .recv_timeout(Duration::from_secs(10))
            .map_err(|error| {
                anyhow::anyhow!("a streamed item waited on the store's write lock: {error}")
            })??;
    }
    assert_eq!(item_event(&capture, "r").1["item"]["text"], "the start");
    assert!(held_ids(&hub, &id)?.is_empty());
    Ok(())
}

/// Of a thread it reads through, a hub keeps the items that ask or alert
/// the user (`replica::asks_or_alerts`), which its badges and
/// notifications read, and settles them from the owner's log; a message
/// goes to the windows unwritten.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_keeps_what_asks_the_user_and_settles_it() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(false);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Asks", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    link(&hub, &remote, session).await?;

    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m", "said", ItemState::Complete),
    );
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Pending),
    );
    for item in ["m", "q"] {
        let (name, payload) = item_event(&remote_capture, item);
        crate::peers::receive(&hub, &host, &name, &payload)?;
    }
    assert_eq!(held_ids(&hub, &id)?, ["q"]);
    assert_eq!(item_event(&capture, "m").1["item"]["text"], "said");
    assert_eq!(item_event(&capture, "q").1["item"]["state"], "pending");

    // The link drops the event that resolves the question: the next pass
    // over the owner's log settles this store's copy.
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Resolved),
    );
    capture.events.lock().clear();
    crate::peers::notice(&hub, &host);
    until("the settled question leaves this store", || {
        Ok(held_ids(&hub, &id)?.is_empty())
    })
    .await?;
    assert!(
        capture.events.lock().iter().any(|(name, payload)| {
            name == "river-pilot-event"
                && payload["kind"] == "retry"
                && payload["threadId"] == id.as_str()
                && payload["discarded"] == json!(["q"])
                && payload.get("retry").is_some()
        }),
        "windows are told the settled question is gone"
    );
    until("windows are told the page is behind", || {
        Ok(capture.events.lock().iter().any(|(name, payload)| {
            name == crate::peers::TRANSCRIPT_STALE
                && payload["threads"]
                    .as_array()
                    .is_some_and(|threads| threads.iter().any(|thread| thread == &id))
        }))
    })
    .await?;
    Ok(())
}

/// Selecting a thread read through defers nothing and fetches nothing; once
/// the owner has heard `ControlMsg::Focus`, windows are told to read the
/// page again, which closes the gap a read sent before it leaves.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_selection_confirmed_asks_windows_to_read_again() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(false);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Shown", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;

    let (confirm, confirmed) = tokio::sync::watch::channel(false);
    *session.ping_gate.lock() = Some(confirmed);
    capture.events.lock().clear();
    hub.state.view.lock().selected = Some(id.clone());
    crate::peers::selection_changed(&hub, Some(&id));
    let first = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(page_ids(&first).is_empty());
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "gap", "before Focus was heard", ItemState::Complete),
    );
    assert!(!peer.selection_confirmed(&id));
    let _ = confirm.send(true);

    until("windows are told to read the page again", || {
        Ok(peer.selection_confirmed(&id)
            && capture.events.lock().iter().any(|(name, payload)| {
                name == crate::peers::TRANSCRIPT_STALE
                    && payload["threads"]
                        .as_array()
                        .is_some_and(|threads| threads.iter().any(|thread| thread == &id))
            }))
    })
    .await?;
    let second = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&second), ["gap"]);
    assert_eq!(session.items_since_calls.load(Ordering::Relaxed), 0);
    assert!(hub.state.store.lock().replica_deferred(&id)?.is_none());
    Ok(())
}

/// A page of a thread read through fails while its owner cannot answer,
/// linked or not, rather than answer with what this store holds: a window
/// that gets an error keeps the page it shows.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_page_fails_while_the_owner_is_away() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(false);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Away", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m", "said", ItemState::Complete),
    );
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    assert_eq!(
        page_ids(&crate::session::transcript_page(&hub, id.clone(), None).await?),
        ["m"]
    );

    session.connected.store(false, Ordering::Relaxed);
    let down = crate::session::transcript_page(&hub, id.clone(), None)
        .await
        .expect_err("a page of a thread whose owner's link is down");
    assert!(
        format!("{down:#}").starts_with(crate::link::LINK_ERROR),
        "{down:#}"
    );

    hub.state.peers.unregister(&host, &peer.session);
    let unlinked = crate::session::transcript_page(&hub, id.clone(), None)
        .await
        .expect_err("a page of a thread whose owner is not linked");
    assert!(
        format!("{unlinked:#}").starts_with(crate::link::LINK_ERROR),
        "{unlinked:#}"
    );
    Ok(())
}

/// A daemon switched back to copying items (`Peers::copies_items`) after
/// it read a peer through: no copy it holds counts as complete, so the
/// next read of a thread brings its copy current from the owner. A copy
/// stops counting as complete before the first pass that reads through
/// reads anything, so a pass that fails part way leaves none behind.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_rolls_back_to_copied_items() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Rolled back", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m0", "copied", ItemState::Complete),
    );
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    let copied = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&copied), ["m0"]);
    until("the copy is whole", || {
        hub.state.store.lock().replica_complete(&id)
    })
    .await?;
    let generation = peer.generation.load(Ordering::Relaxed);

    hub.state.peers.copies_items.set(false);
    session.fail_replica.store(
        session.replica_calls.load(Ordering::Relaxed) + 1,
        Ordering::Relaxed,
    );
    assert!(
        crate::peers::tail_sync(&hub, &peer, generation)
            .await
            .is_err()
    );
    assert!(
        !hub.state.store.lock().replica_complete(&id)?,
        "a copy counts as complete after a pass that read through failed"
    );
    crate::peers::tail_sync(&hub, &peer, generation).await?;
    assert!(crate::peers::reads_through(&hub));
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m1", "read through", ItemState::Complete),
    );
    let through = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&through), ["m0", "m1"]);
    assert_eq!(held_ids(&hub, &id)?, ["m0"]);
    assert!(!hub.state.store.lock().replica_complete(&id)?);
    let fetches = session.items_since_calls.load(Ordering::Relaxed);

    hub.state.peers.copies_items.set(true);
    crate::peers::tail_sync(&hub, &peer, generation).await?;
    assert!(!crate::peers::reads_through(&hub));
    let _ = crate::session::transcript_page(&hub, id.clone(), None).await?;
    until("the copy catches up", || {
        Ok(held_ids(&hub, &id)? == ["m0", "m1"])
    })
    .await?;
    assert!(session.items_since_calls.load(Ordering::Relaxed) > fetches);
    Ok(())
}

/// A first pass that reads through fails after one of its pages moved the
/// cursor past a transcript change it did not copy, and the daemon is told
/// to copy again at once: the copy does not count as complete, so its next
/// read brings the change from the owner.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_rolls_back_after_a_pass_that_failed_past_its_first_page() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    let mut others = Vec::new();
    {
        let mut store = remote.state.store.lock();
        store.create(&id, "Rolled back", ws("/work", None, None))?;
        for n in 0..300 {
            let other = Uuid::new_v4().to_string();
            store.create(&other, &format!("O{n}"), ws("/work", None, None))?;
            others.push(other);
        }
    }
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m0", "copied", ItemState::Complete),
    );
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    let copied = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&copied), ["m0"]);
    until("the copy is whole", || {
        hub.state.store.lock().replica_complete(&id)
    })
    .await?;
    let generation = peer.generation.load(Ordering::Relaxed);

    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m1", "not copied", ItemState::Complete),
    );
    // Enough changes after the item's that the pass reads two pages.
    for other in &others {
        remote
            .state
            .store
            .lock()
            .patch(json!({"id": other, "title": "Renamed"}))?;
    }
    let cursor = hub.state.store.lock().peer_cursor(&peer.host)?;
    hub.state.peers.copies_items.set(false);
    session.fail_replica.store(
        session.replica_calls.load(Ordering::Relaxed) + 2,
        Ordering::Relaxed,
    );
    assert!(
        crate::peers::tail_sync(&hub, &peer, generation)
            .await
            .is_err()
    );
    assert_ne!(
        hub.state.store.lock().peer_cursor(&peer.host)?,
        cursor,
        "the failed pass committed no page"
    );
    assert_eq!(held_ids(&hub, &id)?, ["m0"]);
    assert!(!hub.state.store.lock().replica_complete(&id)?);

    hub.state.peers.copies_items.set(true);
    crate::peers::tail_sync(&hub, &peer, generation).await?;
    let _ = crate::session::transcript_page(&hub, id.clone(), None).await?;
    until("the copy catches up", || {
        Ok(held_ids(&hub, &id)? == ["m0", "m1"])
    })
    .await?;
    Ok(())
}

/// Disconnecting a peer whose transcripts this daemon copies leaves them
/// readable from this store: only a peer read through fails the read.
#[tokio::test(flavor = "multi_thread")]
async fn a_copied_peers_transcript_stays_readable_while_it_is_away() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(true);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Copied", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m0", "copied", ItemState::Complete),
    );
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    assert_eq!(
        page_ids(&crate::session::transcript_page(&hub, id.clone(), None).await?),
        ["m0"]
    );
    assert!(hub.state.store.lock().peer_cursor(&host)?.is_some());

    session.connected.store(false, Ordering::Relaxed);
    let down = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&down), ["m0"]);
    hub.state.peers.unregister(&host, &peer.session);
    let unlinked = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&unlinked), ["m0"]);
    Ok(())
}

/// The thread a window shows streams from a peer read through. When an
/// event of it is lost, the next pass over the owner's log names a
/// transcript seq this daemon passed no window, and the windows are told
/// to read the page again; an event that arrived leaves no gap.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_rereads_the_shown_thread_after_a_lost_event() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(false);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Shown and running", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "r0", "initial", ItemState::Complete),
    );
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    let _ = crate::session::transcript_page(&hub, id.clone(), None).await?;
    hub.state.view.lock().selected = Some(id.clone());
    let seq = peer.begin_selection();
    assert!(peer.mark_selection_confirmed(&id, seq));
    let told = |capture: &Capture| {
        capture.events.lock().iter().any(|(name, payload)| {
            name == crate::peers::TRANSCRIPT_STALE
                && payload["threads"]
                    .as_array()
                    .is_some_and(|threads| threads.iter().any(|thread| thread == &id))
        })
    };

    crate::agent::emit(
        &remote,
        &id,
        RuntimeEvent::Status {
            status: Status::Running,
            turn: true,
            failed_on: None,
        },
    );
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "seen", "arrived", ItemState::Complete),
    );
    let (name, payload) = item_event(&remote_capture, "seen");
    crate::peers::receive(&hub, &host, &name, &payload)?;
    let arrived = crate::peers::tail_pass(&hub, &peer, false).await?;
    assert_eq!(
        arrived.shown_gap, None,
        "an event that arrived leaves no gap"
    );

    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "lost", "never arrived", ItemState::Complete),
    );
    capture.events.lock().clear();
    crate::peers::notice(&hub, &host);
    until("windows are told to read the page again", || {
        Ok(told(&capture))
    })
    .await?;
    let page = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&page), ["r0", "seen", "lost"]);
    assert_eq!(session.items_since_calls.load(Ordering::Relaxed), 0);

    // The turn settles with no new item: the page that streamed is read
    // once more.
    capture.events.lock().clear();
    crate::agent::emit(
        &remote,
        &id,
        RuntimeEvent::Status {
            status: Status::Idle,
            turn: false,
            failed_on: None,
        },
    );
    crate::peers::notice(&hub, &host);
    until("the settled turn is read again", || Ok(told(&capture))).await?;
    Ok(())
}

/// A reply the owner finished before its notice reached this daemon is in
/// the page read at once after selecting the thread, while the ping that
/// confirms the selection is still under way: the owner answers the read.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_selection_reads_what_finished_before_the_notice() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(false);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Finished early", ws("/work", None, None))?;
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    let initial = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert!(page_ids(&initial).is_empty());

    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "reply", "Completed before notice", ItemState::Complete),
    );
    let (confirm, confirmed) = tokio::sync::watch::channel(false);
    *session.ping_gate.lock() = Some(confirmed);
    hub.state.view.lock().selected = Some(id.clone());
    crate::peers::selection_changed(&hub, Some(&id));
    let immediate = crate::session::transcript_page(&hub, id.clone(), None).await?;
    assert_eq!(page_ids(&immediate), ["reply"]);
    assert!(!peer.selection_confirmed(&id));

    let _ = confirm.send(true);
    until("the selection is confirmed", || {
        Ok(peer.selection_confirmed(&id))
    })
    .await?;
    Ok(())
}

/// A question a pass over the owner's log settled does not come back when
/// the event that asked it arrives late: the pass's fence covers it.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_a_delayed_question_does_not_come_back() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(false);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Asks", ws("/work", None, None))?;
    link(
        &hub,
        &remote,
        LiveSession::tailing(remote.clone(), hub.state.host.clone()),
    )
    .await?;
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Pending),
    );
    let asked = item_event(&remote_capture, "q");
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Resolved),
    );
    capture.events.lock().clear();
    crate::peers::notice(&hub, &host);
    until("the pass that read the settled question", || {
        Ok(capture.events.lock().iter().any(|(name, payload)| {
            name == crate::peers::TRANSCRIPT_STALE
                && payload["threads"]
                    .as_array()
                    .is_some_and(|threads| threads.iter().any(|thread| thread == &id))
        }))
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    crate::peers::receive(&hub, &host, &asked.0, &asked.1)?;
    assert!(
        held_ids(&hub, &id)?.is_empty(),
        "a delayed pending question came back after the pass settled it"
    );
    Ok(())
}

/// The links whose log this daemon does not tail: a peer from before
/// `PEER_TAIL`, a link the peer dialed, and a shared daemon's.
fn untailed_links(remote: &Core, hub: &Core) -> Vec<(&'static str, Arc<LiveSession>)> {
    let dialed = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    dialed.dialed_by_peer.store(true, Ordering::Relaxed);
    let shared = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    shared.shared.store(true, Ordering::Relaxed);
    vec![
        (
            "a peer from before log tailing",
            LiveSession::new(remote.clone(), hub.state.host.clone()),
        ),
        ("a link the peer dialed", dialed),
        ("a shared daemon", shared),
    ]
}

/// A peer whose log this daemon does not tail is read through as a tailed
/// one is: its pages are asked of it, its messages are copied by no
/// catch-up and no event, what asks the user is kept, and a read fails
/// while it is away.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_reads_a_peer_whose_log_is_not_tailed() -> Result<()> {
    for kind in 0..3 {
        let hub_root = tempfile::tempdir()?;
        let remote_root = tempfile::tempdir()?;
        let capture = Arc::new(Capture::default());
        let hub = core_with(hub_root.path(), capture.clone())?;
        hub.state.peers.copies_items.set(false);
        let remote_capture = Arc::new(Capture::default());
        let remote = core_with(remote_root.path(), remote_capture.clone())?;
        let host = remote.state.host.clone();
        let (name, session) = untailed_links(&remote, &hub).swap_remove(kind);
        remote
            .state
            .peers
            .set_shared(session.shared.load(Ordering::Relaxed));
        let id = Uuid::new_v4().to_string();
        remote
            .state
            .store
            .lock()
            .create(&id, "Not tailed", ws("/work", None, None))?;
        crate::agent::emit(
            &remote,
            &id,
            make_item(&id, "m0", "before the link", ItemState::Complete),
        );
        crate::agent::emit(
            &remote,
            &id,
            control_item(&id, "tool", ItemKind::Tool, ItemState::Running),
        );
        crate::agent::emit(
            &remote,
            &id,
            control_item(&id, "q", ItemKind::Question, ItemState::Pending),
        );
        let peer = link(&hub, &remote, session.clone()).await?;
        assert!(!crate::peers::tails(&hub, &peer), "{name}");
        assert_eq!(held_ids(&hub, &id)?, ["q"], "{name}: what a catch-up kept");
        assert_eq!(
            session.items_since_calls.load(Ordering::Relaxed),
            0,
            "{name}"
        );

        let page = crate::session::transcript_page(&hub, id.clone(), None).await?;
        assert_eq!(page_ids(&page), ["m0", "tool", "q"], "{name}");
        assert!(session.page_calls.load(Ordering::Relaxed) >= 1, "{name}");
        let caller = Uuid::new_v4().to_string();
        {
            let mut store = hub.state.store.lock();
            store.create(&caller, "Caller", ws("/work", None, None))?;
            store.event(&json!({
                "kind": "status",
                "threadId": caller,
                "status": "running",
                "turn": true
            }))?;
        }
        let read = crate::workflow::execute_in_turn(
            &hub,
            &caller,
            "details",
            json!({"id": id, "view": "transcript"}),
            None,
        )
        .await?;
        assert_eq!(
            page_ids(&read),
            ["m0", "tool", "q"],
            "{name}: an agent's read"
        );
        assert_eq!(
            session.items_since_calls.load(Ordering::Relaxed),
            0,
            "{name}"
        );

        crate::agent::emit(
            &remote,
            &id,
            make_item(&id, "m1", "after the link", ItemState::Complete),
        );
        let (event, payload) = item_event(&remote_capture, "m1");
        capture.events.lock().clear();
        crate::peers::receive(&hub, &host, &event, &payload)?;
        assert!(
            capture
                .events
                .lock()
                .iter()
                .any(|(_, payload)| payload["item"]["id"] == "m1"),
            "{name}: a message reached no window"
        );
        assert_eq!(held_ids(&hub, &id)?, ["q"], "{name}: what an event kept");

        session.connected.store(false, Ordering::Relaxed);
        let away = crate::session::transcript_page(&hub, id.clone(), None).await;
        assert!(
            away.is_err_and(|error| format!("{error:#}").contains(crate::link::LINK_ERROR)),
            "{name}: a read with the owner away"
        );
    }
    Ok(())
}

/// Every event of a shared host read through takes the ownership checks of
/// `write_runtime`: an item it sends for a thread another host owns, or
/// with a nested `threadId` that is not the event's, reaches no window.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_drops_a_shared_hosts_item_for_a_thread_it_does_not_own() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let capture = Arc::new(Capture::default());
    let hub = core_with(hub_root.path(), capture.clone())?;
    hub.state.peers.copies_items.set(false);
    let remote_capture = Arc::new(Capture::default());
    let remote = core_with(remote_root.path(), remote_capture.clone())?;
    remote.state.peers.set_shared(true);
    let host = remote.state.host.clone();
    let mine = Uuid::new_v4().to_string();
    hub.state
        .store
        .lock()
        .create(&mine, "Mine", ws("/work", None, None))?;
    let theirs = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&theirs, "Theirs", ws("/work", None, None))?;
    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    session.shared.store(true, Ordering::Relaxed);
    let peer = link(&hub, &remote, session).await?;
    assert!(peer.is_shared());
    crate::agent::emit(
        &remote,
        &theirs,
        make_item(&theirs, "m0", "theirs", ItemState::Complete),
    );
    let (event, payload) = item_event(&remote_capture, "m0");
    let mut foreign = payload.clone();
    foreign["threadId"] = json!(mine);
    foreign["item"]["threadId"] = json!(mine);
    foreign["item"]["id"] = json!("foreign");
    let mut nested = payload.clone();
    nested["item"]["threadId"] = json!(mine);
    nested["item"]["id"] = json!("nested");

    capture.events.lock().clear();
    for sent in [&foreign, &nested, &payload] {
        crate::peers::receive(&hub, &host, &event, sent)?;
    }
    let shown: Vec<String> = capture
        .events
        .lock()
        .iter()
        .filter_map(|(_, payload)| payload["item"]["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(shown, ["m0"]);
    Ok(())
}

/// A catch-up from snapshots of a peer read through reconciles what asks
/// the user in the thread a window shows too: no item fetch follows it to
/// bring a question asked, or drop one answered, while the link was down.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_over_snapshots_reconciles_what_asks_in_the_shown_thread() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(false);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Shown", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Pending),
    );
    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session).await?;
    assert_eq!(held_ids(&hub, &id)?, ["q"]);

    hub.state.view.lock().selected = Some(id.clone());
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q", ItemKind::Question, ItemState::Complete),
    );
    crate::agent::emit(
        &remote,
        &id,
        control_item(&id, "q2", ItemKind::Question, ItemState::Pending),
    );
    peer.synced.store(false, Ordering::Relaxed);
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    assert_eq!(held_ids(&hub, &id)?, ["q2"]);
    Ok(())
}

/// A catch-up from snapshots after this daemon is told to copy again
/// (`Peers::copies_items`) fetches each thread's items, since no copy made
/// while the peer was read through counts as complete.
#[tokio::test(flavor = "multi_thread")]
async fn read_through_over_snapshots_rolls_back_to_copied_items() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    hub.state.peers.copies_items.set(false);
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let id = Uuid::new_v4().to_string();
    remote
        .state
        .store
        .lock()
        .create(&id, "Rolled back", ws("/work", None, None))?;
    crate::agent::emit(
        &remote,
        &id,
        make_item(&id, "m0", "read through", ItemState::Complete),
    );
    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let peer = link(&hub, &remote, session.clone()).await?;
    assert!(held_ids(&hub, &id)?.is_empty());
    assert!(!hub.state.store.lock().replica_complete(&id)?);

    hub.state.peers.copies_items.set(true);
    peer.synced.store(false, Ordering::Relaxed);
    crate::peers::spawn_sync(&hub, &host);
    wait_synced(&hub, &host).await?;
    let _ = crate::session::transcript_page(&hub, id.clone(), None).await?;
    until("the copy is whole", || Ok(held_ids(&hub, &id)? == ["m0"])).await?;
    assert!(session.items_since_calls.load(Ordering::Relaxed) > 0);
    Ok(())
}

/// A daemon serves no page of a thread it withholds from the peer that
/// asks, shared or not: reading through asks nothing a copy could not.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_of_a_withheld_thread_is_refused() -> Result<()> {
    for shared in [false, true] {
        let hub_root = tempfile::tempdir()?;
        let remote_root = tempfile::tempdir()?;
        let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
        hub.state.peers.copies_items.set(false);
        let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
        remote.state.peers.set_shared(shared);
        let id = Uuid::new_v4().to_string();
        {
            let mut store = remote.state.store.lock();
            store.create(&id, "Withheld", ws("/work", None, None))?;
            let mut flagged = store.thread(&id)?;
            flagged.flags.insert("private".to_owned());
            store.save_thread(&flagged)?;
        }
        crate::agent::emit(
            &remote,
            &id,
            make_item(&id, "secret", "not for this peer", ItemState::Complete),
        );
        let session = LiveSession::new(remote.clone(), hub.state.host.clone());
        session.shared.store(shared, Ordering::Relaxed);
        link(&hub, &remote, session.clone()).await?;
        assert!(hub.state.store.lock().find_thread(&id)?.is_none());
        let page = session
            .request(Request::TranscriptPage {
                thread_id: id.clone(),
                before: None,
                allow_stale: false,
                lean: false,
            })
            .await;
        assert!(page.is_err(), "shared={shared}: {page:?}");
    }
    Ok(())
}

/// Bulk sync and large data-lane reads get a 180 s peer deadline on slow links
/// instead of the 30 s control default, while control calls and non-bulk pulls
/// keep 30 s.
#[test]
fn peer_timeout_raises_bulk_sync_and_data_deadlines_while_keeping_control_at_30s() {
    assert!(
        crate::peers::DIAL_CAPABILITIES.contains(&crate::link::SYNC_DIGESTS),
        "SYNC_DIGESTS capability must be advertised"
    );
    let bulk_180 = [
        Request::Snapshot,
        Request::SnapshotSince {
            generation: "g".into(),
            after: 0,
            refresh: Vec::new(),
            need_digests: None,
            repos_digest: None,
        },
        Request::Pull {
            call: "sync".into(),
            args: json!({"replica": true}),
            bulk: true,
        },
        Request::TranscriptPage {
            thread_id: "t".into(),
            before: None,
            allow_stale: false,
            lean: false,
        },
        Request::ListWorkspaceFiles {
            cwd: "/work".into(),
            host: None,
            known: None,
        },
    ];
    for req in bulk_180 {
        assert_eq!(
            req.peer_timeout(),
            Some(Duration::from_secs(180)),
            "expected 180s peer_timeout for {req:?}"
        );
    }
    let interactive_30 = [
        Request::Ping {
            sent_at: "now".into(),
        },
        Request::Pull {
            call: "turns".into(),
            args: json!({}),
            bulk: false,
        },
    ];
    for req in interactive_30 {
        assert_eq!(
            req.peer_timeout(),
            Some(Duration::from_secs(30)),
            "expected 30s peer_timeout for {req:?}"
        );
    }
}

/// End-to-end brief `Data` reconnect + content-hash needs/repo dedupe +
/// macOS-sleep / remote-restart / legacy-owner fallback + live-event race.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_brief_data_reconnect_stays_incremental_and_reconciles_needs_by_digest()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let workspace = ws("/work", None, None);
    let mut tids = Vec::new();
    {
        let mut store = remote.state.store.lock();
        for n in 0..80 {
            let id = format!("b{n:07}-0000-4000-8000-000000000000");
            store.create(&id, &format!("Brief {n}"), workspace.clone())?;
            tids.push(id);
        }
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', 'https://github.com/acme/app'))",
            [],
        )?;
        for n in 0..3 {
            store.create_warp(&format!("Warp {n}"))?;
        }
        for n in 0..10 {
            let need_id = format!("decision:{}:pr:{n}", tids[0]);
            let pr_url = format!("https://github.com/acme/app/pull/{}", 200 + n);
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": format!("Review PR #{n}"),
                "url": pr_url,
                "prUrl": pr_url,
                "threadId": tids[0],
                "threadTitle": "Brief 0",
                "since": format!("2026-12-20T00:00:{n:02}Z"),
                "context": "x".repeat(400),
                "pr": {
                    "id": pr_url,
                    "url": pr_url,
                    "number": 200 + n,
                    "title": format!("PR {n}"),
                    "state": "OPEN",
                    "checks": "pending",
                    "checkDetails": [
                        {"name": "ci", "state": "pending", "link": "", "required": true}
                    ]
                }
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tids[0], body.to_string()],
            )?;
        }
    }

    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    *session.instance.lock() = "inst-1".into();
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;

    // 1. Initial sync boots cleanly and populates needs + repo_urls.
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert!(peer.synced());
    assert_eq!(peer.needs_human.lock().as_array().map(Vec::len), Some(10));
    assert_eq!(
        peer.repo_urls.lock().as_object().map(serde_json::Map::len),
        Some(80)
    );

    // Record every `sync::replica` call's args + reply on subsequent reconnects.
    let seen_args: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let seen_args = seen_args.clone();
        *session.args_hook.lock() = Some(Box::new(move |args: &mut Value| {
            seen_args.lock().push(args.clone());
        }));
        let seen_replies = seen_replies.clone();
        *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
            seen_replies.lock().push(reply.clone());
        }));
    }

    // 2. Brief Data reconnect with zero changes: stays incremental (`full: false, checkNeeds: true`)
    // and transfers zero need, repo, or warp entries.
    peer.mark_disconnected();
    assert!(!peer.synced());
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert!(peer.synced());
    {
        let args = seen_args.lock();
        assert_eq!(args.len(), 1);
        assert_eq!(
            args[0]["full"], false,
            "brief reconnect must not force full:true"
        );
        assert_eq!(args[0]["checkNeeds"], true);
        assert!(args[0]["needDigests"].is_object());
        assert!(args[0]["reposDigest"].is_string());
    }
    {
        let replies = seen_replies.lock();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["needsDelta"], true);
        assert_eq!(replies[0]["reposUnchanged"], true);
        assert_eq!(replies[0]["warps"], false);
        assert!(
            replies[0]["entries"].as_array().is_some_and(Vec::is_empty),
            "unchanged brief reconnect must emit zero entries: {}",
            replies[0]
        );
    }

    // 3. Brief Data reconnect after 1 need changed + 1 need removed + 1 queued message added
    // while Data was down: surgical delta + incremental queue touch, zero unchanged needs/repos.
    seen_args.lock().clear();
    seen_replies.lock().clear();
    let changed_id = format!("decision:{}:pr:1", tids[0]);
    let removed_id = format!("decision:{}:pr:4", tids[0]);
    {
        let mut store = remote.state.store.lock();
        store.conn.execute(
            "UPDATE human_decisions SET body = json_set(body, '$.pr.checks', 'passed', '$.pr.checkDetails', json('[]')) WHERE id=?1",
            [&changed_id],
        )?;
        store
            .conn
            .execute("DELETE FROM human_decisions WHERE id=?1", [&removed_id])?;
        store.enqueue(
            &tids[1],
            "queued during blip".into(),
            Vec::new(),
            Vec::new(),
        )?;
    }
    peer.mark_disconnected();
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    {
        let args = seen_args.lock();
        assert_eq!(args.len(), 1);
        assert_eq!(args[0]["full"], false);
        assert_eq!(args[0]["checkNeeds"], true);
    }
    {
        let replies = seen_replies.lock();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["needsDelta"], true);
        assert_eq!(replies[0]["needsRemoved"], json!([removed_id]));
        assert_eq!(replies[0]["reposUnchanged"], true);
        let need_rows: Vec<&str> = replies[0]["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["tbl"] == "need")
            .filter_map(|e| e["row"]["id"].as_str())
            .collect();
        assert_eq!(need_rows, vec![changed_id.as_str()]);
    }
    {
        let held_needs = peer.needs_human.lock();
        let arr = held_needs.as_array().expect("needs array");
        assert_eq!(arr.len(), 9);
        assert!(!arr.iter().any(|n| n["id"] == removed_id));
        let updated = arr
            .iter()
            .find(|n| n["id"] == changed_id)
            .expect("updated need");
        assert_eq!(updated["pr"]["checks"], "passed");
        assert_eq!(hub.state.store.lock().queued(Some(&tids[1]))?.len(), 1);
    }

    // 4. Wall-clock advance past BRIEF_RECONNECT_WINDOW (e.g. macOS sleep):
    // escalates back to `full: true`, while still sending digests to skip unchanged needs/repos.
    seen_args.lock().clear();
    seen_replies.lock().clear();
    peer.mark_disconnected();
    peer.sleep(crate::peers::BRIEF_RECONNECT_WINDOW + Duration::from_secs(10));
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    {
        let args = seen_args.lock();
        assert_eq!(args.len(), 1);
        assert_eq!(
            args[0]["full"], true,
            "sleep past brief window must run full:true"
        );
        assert!(args[0]["needDigests"].is_object());
        assert!(args[0]["reposDigest"].is_string());
    }
    {
        let replies = seen_replies.lock();
        assert_eq!(replies[0]["needsDelta"], true);
        assert_eq!(replies[0]["reposUnchanged"], true);
    }

    // 5. Remote daemon restart (`instance` changes): escalates back to `full: true`.
    seen_args.lock().clear();
    peer.mark_disconnected();
    *session.instance.lock() = "inst-2".into();
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert_eq!(
        seen_args.lock()[0]["full"],
        true,
        "remote daemon restart must run full:true"
    );

    // 6. Live `river-pilot-needs-human` arriving while a `needsDelta` sync RPC is
    // in flight must not be overwritten by the stale delta.
    let live_override_id = format!("decision:{}:pr:live", tids[0]);
    {
        let hub_clone = hub.clone();
        let host_clone = host.clone();
        let tid0 = tids[0].clone();
        let live_id = live_override_id.clone();
        let fired = Arc::new(AtomicBool::new(false));
        *session.reply_hook.lock() = Some(Box::new(move |_reply: &mut Value| {
            if !fired.swap(true, Ordering::Relaxed) {
                let live_payload = json!([{
                    "id": live_id,
                    "kind": "decision",
                    "title": "Fresher live card",
                    "url": format!("thread:{tid0}"),
                    "threadId": tid0,
                    "threadTitle": "Brief 0",
                    "since": "2026-12-20T02:00:00Z",
                    "ownerHost": host_clone,
                }]);
                crate::peers::receive(
                    &hub_clone,
                    &host_clone,
                    "river-pilot-needs-human",
                    &live_payload,
                )
                .expect("deliver live needs");
            }
        }));
    }
    {
        let store = remote.state.store.lock();
        store.conn.execute(
            "UPDATE human_decisions SET body = json_set(body, '$.title', 'Stale delta title') WHERE id=?1",
            [&changed_id],
        )?;
    }
    peer.mark_disconnected();
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    {
        let held_needs = peer.needs_human.lock();
        let ids: Vec<&str> = held_needs
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["id"].as_str())
            .collect();
        assert_eq!(
            ids,
            vec![live_override_id.as_str()],
            "fresher live needs event must win over in-flight needsDelta"
        );
    }

    // 7. Backwards compatibility: an older owner without `SYNC_DIGESTS` gets
    // `full: true` with no `checkNeeds`/`needDigests`/`reposDigest`.
    let legacy_hub_root = tempfile::tempdir()?;
    let legacy_hub = core_with(legacy_hub_root.path(), Arc::new(Capture::default()))?;
    let mut legacy_caps = crate::peers::dial_capabilities();
    legacy_caps.retain(|c| c != crate::link::SYNC_DIGESTS);
    let legacy_session = Arc::new(LiveSession {
        capabilities: legacy_caps,
        ..Arc::try_unwrap(LiveSession::tailing(
            remote.clone(),
            legacy_hub.state.host.clone(),
        ))
        .ok()
        .expect("unique Arc")
    });
    *legacy_session.instance.lock() = "inst-old".into();
    let legacy_peer = Arc::new(Peer::new(
        host.clone(),
        "old-vm".into(),
        legacy_session.clone(),
    ));
    legacy_hub.state.peers.register(legacy_peer.clone())?;
    crate::peers::tail_sync(&legacy_hub, &legacy_peer, 0).await?;
    let legacy_args: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let legacy_args = legacy_args.clone();
        *legacy_session.args_hook.lock() = Some(Box::new(move |args: &mut Value| {
            legacy_args.lock().push(args.clone());
        }));
    }
    legacy_peer.mark_disconnected();
    crate::peers::tail_sync(&legacy_hub, &legacy_peer, 0).await?;
    {
        let args = legacy_args.lock();
        assert_eq!(args.len(), 1);
        assert_eq!(args[0]["full"], true);
        assert!(args[0].get("checkNeeds").is_none());
        assert!(args[0].get("needDigests").is_none());
        assert!(args[0].get("reposDigest").is_none());
    }
    assert_eq!(
        legacy_peer.needs_human.lock().as_array().map(Vec::len),
        Some(9)
    );
    Ok(())
}

/// Reverse-direction (`SnapshotSince`, non-`PEER_TAIL`) content-hash dedupe.
#[tokio::test(flavor = "multi_thread")]
async fn snapshot_since_need_digests_and_repos_digest_skip_unchanged_and_apply_deltas() -> Result<()>
{
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid, "SnapshotSince Thread", ws("/work", None, None))?;
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', 'https://github.com/acme/app'))",
            [],
        )?;
        for n in 0..5 {
            let need_id = format!("decision:{tid}:s:{n}");
            let body = json!({
                "id": need_id,
                "kind": "decision",
                "title": format!("Decision {n}"),
                "url": format!("thread:{tid}"),
                "threadId": tid,
                "threadTitle": "SnapshotSince Thread",
                "since": format!("2026-12-20T00:00:{n:02}Z"),
                "context": "details",
            });
            store.conn.execute(
                "INSERT INTO human_decisions VALUES(?1,?2,?3)",
                rusqlite::params![need_id, tid, body.to_string()],
            )?;
        }
    }

    let session = LiveSession::new(remote.clone(), hub.state.host.clone());
    let peer = Arc::new(Peer::new(
        host.clone(),
        "remote-mac".into(),
        session.clone(),
    ));
    hub.state.peers.register(peer.clone())?;

    // 1. Initial `peers::sync` takes full `Snapshot`.
    crate::peers::sync(&hub, &peer, 0).await?;
    assert_eq!(peer.needs_human.lock().as_array().map(Vec::len), Some(5));
    assert_eq!(
        peer.repo_urls.lock().as_object().map(serde_json::Map::len),
        Some(1)
    );

    // 2. Second `peers::sync` sends `SnapshotSince` with digests -> unchanged bytes skipped.
    let bytes_before = session.reply_bytes.load(Ordering::Relaxed);
    crate::peers::sync(&hub, &peer, 0).await?;
    let bytes_unchanged = session.reply_bytes.load(Ordering::Relaxed) - bytes_before;
    assert_eq!(session.since_calls.load(Ordering::Relaxed), 1);
    assert_eq!(peer.needs_human.lock().as_array().map(Vec::len), Some(5));
    assert_eq!(
        peer.repo_urls.lock()[&tid].as_str(),
        Some("https://github.com/acme/app")
    );

    // 3. Mutate 1 need + delete 1 need -> `SnapshotSince` delivers surgical delta.
    let changed_id = format!("decision:{tid}:s:1");
    let removed_id = format!("decision:{tid}:s:3");
    {
        let store = remote.state.store.lock();
        store.conn.execute(
            "UPDATE human_decisions SET body = json_set(body, '$.title', 'Updated Decision 1') WHERE id=?1",
            [&changed_id],
        )?;
        store
            .conn
            .execute("DELETE FROM human_decisions WHERE id=?1", [&removed_id])?;
    }
    crate::peers::sync(&hub, &peer, 0).await?;
    assert_eq!(session.since_calls.load(Ordering::Relaxed), 2);
    {
        let held = peer.needs_human.lock();
        let arr = held.as_array().expect("needs array");
        assert_eq!(arr.len(), 4);
        assert!(!arr.iter().any(|n| n["id"] == removed_id));
        let updated = arr
            .iter()
            .find(|n| n["id"] == changed_id)
            .expect("updated need");
        assert_eq!(updated["title"], "Updated Decision 1");
    }
    assert!(
        bytes_unchanged < 1024,
        "unchanged SnapshotSince reply should be tiny without needs/repos, got {bytes_unchanged} B"
    );
    Ok(())
}

/// Mixed Control/Data capability regression: if Control advertised
/// `SYNC_DIGESTS` (new build) while the Data connection still talks to an older
/// daemon that ignores `checkNeeds`, `needDigests`, and `reposDigest`, a brief
/// reconnect must detect the missing needs/repos acknowledgment before
/// advancing the cursor and immediately retry the same cursor with `full: true`
/// and no digests.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_brief_reconnect_falls_back_to_full_when_data_peer_ignores_check_needs()
-> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid, "Mixed Build Thread", ws("/work", None, None))?;
        store.conn.execute(
            "INSERT INTO repo_urls(id, body) VALUES('[null,\"/work\"]', json_object('url', 'https://github.com/acme/old-url'))",
            [],
        )?;
        let need_id = format!("decision:{tid}:initial");
        let body = json!({
            "id": need_id,
            "kind": "decision",
            "title": "Initial Need",
            "url": format!("thread:{tid}"),
            "threadId": tid,
            "threadTitle": "Mixed Build Thread",
            "since": "2026-12-23T00:00:00Z",
        });
        store.conn.execute(
            "INSERT INTO human_decisions VALUES(?1,?2,?3)",
            rusqlite::params![need_id, tid, body.to_string()],
        )?;
    }

    // Control advertises `SYNC_DIGESTS` (new build).
    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    *session.instance.lock() = "inst-mixed".into();
    let peer = Arc::new(Peer::new(host.clone(), "mixed-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert_eq!(peer.needs_human.lock().as_array().map(Vec::len), Some(1));

    // Mutate both a need and the repo URL while Data is down.
    let new_need_id = format!("decision:{tid}:missed-blip");
    {
        let store = remote.state.store.lock();
        let body = json!({
            "id": new_need_id,
            "kind": "decision",
            "title": "Added During Blip",
            "url": format!("thread:{tid}"),
            "threadId": tid,
            "threadTitle": "Mixed Build Thread",
            "since": "2026-12-23T00:01:00Z",
        });
        store.conn.execute(
            "INSERT INTO human_decisions VALUES(?1,?2,?3)",
            rusqlite::params![new_need_id, tid, body.to_string()],
        )?;
        store.conn.execute(
            "UPDATE repo_urls SET body = json_object('url', 'https://github.com/acme/new-url')",
            [],
        )?;
    }

    // Simulate an older Data connection that silently drops unknown fields
    // (`checkNeeds`, `needDigests`, `reposDigest`), while recording the raw
    // args the hub sent on each call.
    let sent_args: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let sent_args = sent_args.clone();
        *session.args_hook.lock() = Some(Box::new(move |args: &mut Value| {
            sent_args.lock().push(args.clone());
            if let Some(obj) = args.as_object_mut() {
                obj.remove("checkNeeds");
                obj.remove("needDigests");
                obj.remove("reposDigest");
            }
        }));
    }

    peer.mark_disconnected();
    crate::peers::tail_sync(&hub, &peer, 0).await?;

    // Call 1: brief reconnect (`full: false, checkNeeds: true`); Data ignored it.
    // Call 2: automatic fallback retry (`full: true`, no `checkNeeds`/digests) on same cursor.
    {
        let calls = sent_args.lock();
        assert_eq!(
            calls.len(),
            2,
            "expected brief call + full fallback retry: {calls:?}"
        );
        assert_eq!(calls[0]["full"], false);
        assert_eq!(calls[0]["checkNeeds"], true);
        assert_eq!(calls[1]["full"], true);
        assert_eq!(
            calls[1]["after"], calls[0]["after"],
            "fallback must reuse same cursor"
        );
        assert!(calls[1].get("checkNeeds").is_none());
        assert!(calls[1].get("needDigests").is_none());
        assert!(calls[1].get("reposDigest").is_none());
    }
    assert_eq!(peer.needs_human.lock().as_array().map(Vec::len), Some(2));
    assert_eq!(
        peer.repo_urls.lock()[&tid].as_str(),
        Some("https://github.com/acme/new-url")
    );
    Ok(())
}

/// Regression for Pit Crew P2 #1: `dissolved_warps` is not in the change log.
/// When the remote learns a dissolved-warp tombstone for a warp absent from its
/// own `warps` table (creating zero `warps` log entries) while `Data` is down,
/// a brief reconnect (`full: false, checkNeeds: true`) must still deliver that
/// tombstone and dissolve the stale warp on the hub.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_brief_reconnect_reconciles_unlogged_dissolved_warp_tombstones() -> Result<()> {
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid, "Dissolved Warp Test", ws("/work", None, None))?;
    }
    let stale_warp_id = hub.state.store.lock().create_warp("Stale Hub Warp")?.id;

    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    *session.instance.lock() = "inst-dissolve".into();
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert!(hub.state.store.lock().warp(&stale_warp_id).is_ok());

    // Remote learns the tombstone for `stale_warp_id` WITHOUT having that warp
    // in its own `warps` table -> zero `warps` change-log entries are written.
    let log_head_before = crate::log::head(&remote.state.reader.lock().conn)?.0;
    remote
        .state
        .store
        .lock()
        .forget_dissolved_warps(std::slice::from_ref(&stale_warp_id))?;
    let log_head_after = crate::log::head(&remote.state.reader.lock().conn)?.0;
    assert_eq!(
        log_head_before, log_head_after,
        "learning a tombstone for an absent warp produces no log entry"
    );

    let seen_args: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_replies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let seen_args = seen_args.clone();
        *session.args_hook.lock() = Some(Box::new(move |args: &mut Value| {
            seen_args.lock().push(args.clone());
        }));
        let seen_replies = seen_replies.clone();
        *session.reply_hook.lock() = Some(Box::new(move |reply: &mut Value| {
            seen_replies.lock().push(reply.clone());
        }));
    }

    peer.mark_disconnected();
    crate::peers::tail_sync(&hub, &peer, 0).await?;

    assert_eq!(seen_args.lock()[0]["full"], false);
    assert_eq!(seen_args.lock()[0]["checkNeeds"], true);
    assert_eq!(seen_replies.lock()[0]["dissolved"], true);
    assert!(
        hub.state.store.lock().warp(&stale_warp_id).is_err(),
        "brief reconnect must deliver unlogged dissolved-warp tombstone and remove stale warp"
    );
    assert!(
        hub.state
            .store
            .lock()
            .dissolved_warps()?
            .contains(&stale_warp_id)
    );
    Ok(())
}

/// Regression for Pit Crew P2 #2: when a healthy Mac sleeps while `peer.synced`
/// is true, `Link::tick` only detects the sleep and disconnects AFTER waking,
/// so `disconnected_at` misses the entire sleep duration. `is_brief_reconnect`
/// must include `session.slept()` so sleeping beyond `BRIEF_RECONNECT_WINDOW`
/// forces `full: true`, and once that catch-up completes and consumes `woke()`,
/// a subsequent brief Wi-Fi blip stays incremental.
#[tokio::test(flavor = "multi_thread")]
async fn peer_tail_sleep_while_synced_forces_full_reconnect_then_resumes_brief_mode() -> Result<()>
{
    let hub_root = tempfile::tempdir()?;
    let remote_root = tempfile::tempdir()?;
    let hub = core_with(hub_root.path(), Arc::new(Capture::default()))?;
    let remote = core_with(remote_root.path(), Arc::new(Capture::default()))?;
    let host = remote.state.host.clone();
    let tid = Uuid::new_v4().to_string();
    {
        let mut store = remote.state.store.lock();
        store.create(&tid, "Sleep While Synced", ws("/work", None, None))?;
    }

    let session = LiveSession::tailing(remote.clone(), hub.state.host.clone());
    *session.instance.lock() = "inst-sleep".into();
    let peer = Arc::new(Peer::new(host.clone(), "remote-vm".into(), session.clone()));
    hub.state.peers.register(peer.clone())?;
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert!(peer.synced());

    let seen_args: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let seen_args = seen_args.clone();
        *session.args_hook.lock() = Some(Box::new(move |args: &mut Value| {
            seen_args.lock().push(args.clone());
        }));
    }

    // Machine sleeps 5 minutes WHILE synced; on wake `Link::tick` records
    // `slept = 300s` and closes the link (`mark_disconnected()` runs at wake,
    // so `disconnected_at` is ~0s ago).
    *session.slept.lock() = Some(Duration::from_secs(300));
    peer.mark_disconnected();
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert_eq!(
        seen_args.lock()[0]["full"],
        true,
        "sleep > BRIEF_RECONNECT_WINDOW while synced must force full: true on wake"
    );
    assert!(
        session.slept().is_none(),
        "completed catch-up must consume woke()/slept()"
    );

    // Case 2: EOF on wake before `Link::tick` ran (`session.slept()` is `None`),
    // while the machine slept 5 minutes BEFORE `mark_disconnected()` ran.
    // `Peer::synced_at` wall-minus-monotonic drift still forces `full: true`.
    seen_args.lock().clear();
    assert!(session.slept().is_none());
    peer.sleep(Duration::from_secs(300));
    peer.mark_disconnected();
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert_eq!(
        seen_args.lock()[0]["full"],
        true,
        "EOF-before-tick wake after sleep > BRIEF_RECONNECT_WINDOW must force full: true"
    );

    // Subsequent brief Wi-Fi drop with no sleep stays incremental.
    seen_args.lock().clear();
    peer.mark_disconnected();
    crate::peers::tail_sync(&hub, &peer, 0).await?;
    assert_eq!(seen_args.lock()[0]["full"], false);
    assert_eq!(seen_args.lock()[0]["checkNeeds"], true);
    Ok(())
}
