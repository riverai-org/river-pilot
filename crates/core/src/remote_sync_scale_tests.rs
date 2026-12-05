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
            scheduled: false,
            to: None,
            peer: None,
        }),
    }
}

type ItemsHook = Box<dyn Fn(&str) + Send + Sync>;

struct LiveSession {
    remote: Core,
    hub_host: String,
    connected: AtomicBool,
    capabilities: Vec<String>,
    items_since_calls: AtomicUsize,
    reply_bytes: AtomicUsize,
    simulated_rtt: Mutex<Duration>,
    items_gate: Mutex<Option<tokio::sync::watch::Receiver<bool>>>,
    snapshot_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    items_hook: Mutex<Option<ItemsHook>>,
}

impl LiveSession {
    fn new(remote: Core, hub_host: String) -> Arc<Self> {
        Arc::new(Self {
            remote,
            hub_host,
            connected: AtomicBool::new(true),
            capabilities: crate::peers::dial_capabilities(),
            items_since_calls: AtomicUsize::new(0),
            reply_bytes: AtomicUsize::new(0),
            simulated_rtt: Mutex::new(Duration::ZERO),
            items_gate: Mutex::new(None),
            snapshot_hook: Mutex::new(None),
            items_hook: Mutex::new(None),
        })
    }
}

impl Session for LiveSession {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            if !self.connected.load(Ordering::Relaxed) {
                bail!("{}remote offline", crate::link::LINK_ERROR);
            }
            match &request {
                Request::Snapshot | Request::SnapshotSince { .. } => {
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
                _ => {}
            }
            let rtt = *self.simulated_rtt.lock();
            if !rtt.is_zero() {
                tokio::time::sleep(rtt).await;
            }
            let reply = handle_in(
                &self.remote,
                Actor::Peer(self.hub_host.clone()),
                request,
                None,
            )
            .await?;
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
                "host": self.remote.state.host,
                "capabilities": self.capabilities,
            }
        })
    }

    fn data_lane(&self) -> bool {
        true
    }
}

async fn wait_synced(core: &Core, host: &str) -> Result<()> {
    let peer = core
        .state
        .peers
        .get(host)
        .ok_or_else(|| anyhow::anyhow!("peer {host} not registered"))?;
    let deadline = Instant::now() + Duration::from_secs(45);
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
        hub.state
            .peers
            .get(&remote_host)
            .unwrap()
            .is_deferred(&ids[1]),
        "unselected changed thread must preserve incremental cursor in peer.deferred_cursors"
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
                priority: None,
                options: vec!["Yes".into(), "No".into()],
                multiple: false,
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
                })) => {
                    if let Ok(payload) = decoder.delta(crate::link::Delta {
                        thread,
                        item,
                        from,
                        append,
                        done,
                        rev,
                        emit_seq,
                    }) {
                        batch.push(("river-pilot-event".to_owned(), payload));
                    }
                }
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
            worker_ids.iter().enumerate().all(|(idx, tid)| {
                let thread_ok = store
                    .thread(tid)
                    .is_ok_and(|t| t.status == Status::Idle && t.running_tools.is_empty());
                let item_ok = store
                    .item(tid, "final-reply")
                    .ok()
                    .flatten()
                    .is_some_and(|i| {
                        i["state"] == "complete" && i["text"] == format!("DONE-{idx}")
                    });
                thread_ok && item_ok
            })
        };
        if all_converged {
            break;
        }
        if Instant::now() >= deadline {
            let mut stale = Vec::new();
            let store = hub.state.reader.lock();
            for (idx, tid) in worker_ids.iter().enumerate() {
                let t = store.thread(tid).ok();
                let i = store.item(tid, "final-reply").ok().flatten();
                let ok = t
                    .as_ref()
                    .is_some_and(|t| t.status == Status::Idle && t.running_tools.is_empty())
                    && i.as_ref().is_some_and(|i| {
                        i["state"] == "complete" && i["text"] == format!("DONE-{idx}")
                    });
                if !ok {
                    stale.push(format!(
                        "worker {idx}: status={:?} tools={:?} item={:?}",
                        t.as_ref().map(|t| t.status),
                        t.as_ref().map(|t| &t.running_tools),
                        i.as_ref().map(|i| (&i["state"], &i["text"]))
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

    server_task.abort();
    reader_task.abort();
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
        remote: remote.clone(),
        hub_host: hub.state.host.clone(),
        connected: AtomicBool::new(true),
        capabilities: vec![crate::link::SNAPSHOT_SINCE.to_owned()],
        items_since_calls: AtomicUsize::new(0),
        reply_bytes: AtomicUsize::new(0),
        simulated_rtt: Mutex::new(Duration::ZERO),
        items_gate: Mutex::new(None),
        snapshot_hook: Mutex::new(None),
        items_hook: Mutex::new(None),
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
                priority: None,
                options: Vec::new(),
                multiple: false,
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
                priority: None,
                options: Vec::new(),
                multiple: false,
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
                priority: None,
                options: Vec::new(),
                multiple: false,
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
