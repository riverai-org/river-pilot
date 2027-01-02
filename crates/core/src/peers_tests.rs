use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::{
    action::Actor,
    app::{Core, Events, NoopPlatform, Platform, WeakCore},
    link::{Link, SNAPSHOT_SINCE, Side, Transport},
    log,
    model::Placement,
    peers::{Peer, Peers, Relay, STALE_AFTER, Session, dial},
    projector_tests::thread,
    session::Request,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _name: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

fn link() -> Arc<Link> {
    Link::new(
        "devbox".into(),
        Transport::Command {
            argv: vec!["false".into()],
        },
        Side {
            host: String::new(),
            name: String::new(),
            capabilities: Vec::new(),
            events: Arc::new(Silent),
            platform: Arc::new(NoopPlatform),
            handler: None,
            broadcast: None,
        },
    )
}

#[test]
fn a_connected_state_after_hang_up_never_lists_the_peer_again() -> Result<()> {
    let peers = Peers::default();
    let client = link();
    peers.add_dialing("devbox", client.clone());
    assert!(peers.register_dialed("devbox", &client, "devbox-host")?);
    assert!(peers.get("devbox-host").is_some());

    peers.hang_up("devbox");
    assert!(peers.get("devbox-host").is_none());
    assert!(!peers.register_dialed("devbox", &client, "devbox-host")?);
    assert!(peers.get("devbox-host").is_none());
    assert!(peers.summary().is_empty(), "no link is left to retry");
    Ok(())
}

#[test]
fn a_replaced_client_cannot_list_itself() -> Result<()> {
    let peers = Peers::default();
    let old = link();
    let current = link();
    peers.add_dialing("devbox", current.clone());
    assert!(!peers.register_dialed("devbox", &old, "devbox-host")?);
    assert!(peers.register_dialed("devbox", &current, "devbox-host")?);
    Ok(())
}

/// A connected link, as `Peers` sees it: one the peer opened says when it
/// last heard from the peer, one this daemon dialed does not.
struct Fake {
    heard: Option<Mutex<Instant>>,
    closed: AtomicBool,
}

impl Fake {
    fn inbound() -> Arc<Self> {
        Arc::new(Self {
            heard: Some(Mutex::new(Instant::now())),
            closed: AtomicBool::new(false),
        })
    }

    fn dialed() -> Arc<Self> {
        Arc::new(Self {
            heard: None,
            closed: AtomicBool::new(false),
        })
    }

    /// Hears from the peer every second, as its pings arrive, until dropped.
    fn pinged(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let link = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if let Some(heard) = &link.heard {
                    *heard.lock() = Instant::now();
                }
            }
        })
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

impl Session for Fake {
    fn request(
        &self,
        _request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async { bail!("a fake link answers nothing") })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        Value::Null
    }

    fn silent_for(&self) -> Option<Duration> {
        self.heard.as_ref().map(|heard| heard.lock().elapsed())
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

fn peer(name: &str, session: &Arc<Fake>) -> Arc<Peer> {
    Arc::new(Peer::new(
        "laptop-host".into(),
        name.into(),
        session.clone(),
    ))
}

fn listed(peers: &Peers, session: &Arc<Fake>) -> bool {
    let session: Arc<dyn Session> = session.clone();
    peers.listed("laptop-host", &session)
}

/// A daemon that restarts dials again under a new client id while the link
/// its old process opened is still held open at this end, since ssh did
/// not close it. That link hears nothing more, so the new one replaces it.
#[tokio::test(start_paused = true)]
async fn a_restarted_peer_replaces_the_link_its_old_process_left_open() -> Result<()> {
    let peers = Peers::default();
    let (old, new) = (Fake::inbound(), Fake::inbound());
    peers.register(peer("laptop", &old))?;
    tokio::time::sleep(Duration::from_secs(2)).await;

    let asked = Instant::now();
    peers.admit(peer("laptop", &new)).await?;
    assert_eq!(
        asked.elapsed(),
        STALE_AFTER.checked_sub(Duration::from_secs(2)).unwrap(),
        "the old link had the rest of its silence to be heard from"
    );
    assert!(listed(&peers, &new), "the new link is the one listed");
    assert!(old.closed(), "the old link's connections were closed");
    assert!(!new.closed());

    // The link that was left open is replaced at once when found long silent.
    tokio::time::sleep(STALE_AFTER).await;
    let newest = Fake::inbound();
    let asked = Instant::now();
    peers.admit(peer("laptop", &newest)).await?;
    assert_eq!(asked.elapsed(), Duration::ZERO);
    assert!(listed(&peers, &newest) && new.closed());
    Ok(())
}

/// A second link from a host whose first still pings is refused, and not
/// for a cycle in `hosts.toml`: this daemon dials nothing.
#[tokio::test(start_paused = true)]
async fn a_second_live_link_from_one_host_is_refused_for_what_it_is() -> Result<()> {
    let peers = Peers::default();
    let (first, second) = (Fake::inbound(), Fake::inbound());
    peers.register(peer("laptop", &first))?;
    let pinging = first.pinged();

    let refused = peers.admit(peer("laptop", &second)).await.unwrap_err();
    pinging.abort();
    let reason = format!("{refused:#}");
    assert!(reason.contains("still live"), "{reason}");
    assert!(!reason.contains("both ends name each other"), "{reason}");
    assert!(listed(&peers, &first) && !first.closed(), "{reason}");
    Ok(())
}

/// Each end naming the other in `hosts.toml` makes two links to one host,
/// one dialed and one served; whichever comes second is told so at once.
#[tokio::test(start_paused = true)]
async fn hosts_that_dial_each_other_are_refused_as_a_cycle() -> Result<()> {
    for dialed_first in [true, false] {
        let peers = Peers::default();
        let (dialed, served) = (Fake::dialed(), Fake::inbound());
        let asked = Instant::now();
        let refused = if dialed_first {
            peers.register(peer("laptop", &dialed))?;
            peers.admit(peer("laptop", &served)).await.unwrap_err()
        } else {
            peers.register(peer("laptop", &served))?;
            peers.register(peer("laptop", &dialed)).unwrap_err()
        };
        let reason = format!("{refused:#}");
        assert!(reason.contains("both ends name each other"), "{reason}");
        assert_eq!(asked.elapsed(), Duration::ZERO, "{reason}");
        assert!(!dialed.closed() && !served.closed(), "{reason}");
    }
    Ok(())
}

/// Two entries in this daemon's `hosts.toml` that reach one daemon are
/// named as that, by both entries.
#[test]
fn a_daemon_dialed_under_two_names_is_refused_by_both_names() -> Result<()> {
    let peers = Peers::default();
    peers.register(peer("vm", &Fake::dialed()))?;
    let refused = peers
        .register(peer("vm.tailnet", &Fake::dialed()))
        .unwrap_err();
    let reason = format!("{refused:#}");
    assert!(
        reason.contains("vm.tailnet") && reason.contains("dials as vm;"),
        "{reason}"
    );
    assert!(!reason.contains("both ends name each other"), "{reason}");
    Ok(())
}

/// How a scripted peer answers one snapshot.
#[derive(Clone, Copy)]
enum Step {
    Answer,
    Fail,
    /// Fails once another catch-up is queued behind this one.
    FailQueued,
    /// Answers after sending more events than a catch-up held when it had
    /// a limit (8 MiB).
    Flood,
    /// Answers after a newer resync was asked for.
    Supersede,
    /// Sends three events, then drops its control link and fails.
    FailOffline,
}

/// A peer that answers each snapshot as its script says, and with
/// `threads` once the script runs out. It notes when each snapshot was
/// asked for. A transcript fetch floods the held events while
/// `flood_items` is set.
struct Scripted {
    /// The core it is listed on.
    core: WeakCore,
    script: Mutex<std::collections::VecDeque<Step>>,
    asked: Mutex<Vec<Instant>>,
    threads: Mutex<Vec<Value>>,
    flood_items: AtomicBool,
    fetched: Mutex<Vec<String>>,
    /// Its control link is down.
    offline: AtomicBool,
    /// A transcript fetch waits for this, when set, before it answers.
    items_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// How many events were held when `Step::FailOffline` failed.
    held_when_failing: Mutex<usize>,
}

const HOST: &str = "remote";

impl Scripted {
    fn core(&self) -> Result<Core> {
        self.core
            .upgrade()
            .context("the core it is listed on is gone")
    }

    /// Sends one event larger than the 8 MiB catch-ups held when they had
    /// a limit.
    fn flood(&self, thread_id: &str) -> Result<()> {
        crate::peers::receive(
            &self.core()?,
            HOST,
            "river-pilot-event",
            &serde_json::json!({
                "kind": "thread",
                "threadId": thread_id,
                "text": "x".repeat(9 * 1024 * 1024),
            }),
        )
    }
}

impl Session for Scripted {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            if let Request::ItemsSince { thread_id, .. } = request {
                self.fetched.lock().push(thread_id.clone());
                let gate = self.items_gate.lock().clone();
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                if self.flood_items.load(Ordering::Relaxed) {
                    self.flood(&thread_id)?;
                }
                return Ok(serde_json::json!({"threadId": thread_id, "items": []}));
            }
            let Request::Snapshot = request else {
                bail!("a scripted peer answers only snapshots and transcript fetches")
            };
            self.asked.lock().push(Instant::now());
            let step = self.script.lock().pop_front().unwrap_or(Step::Answer);
            match step {
                Step::Answer => {}
                Step::Fail => bail!("the scripted snapshot failed"),
                Step::FailQueued => {
                    crate::peers::spawn_sync(&self.core()?, HOST);
                    for _ in 0..16 {
                        tokio::task::yield_now().await;
                    }
                    bail!("the scripted snapshot failed with another catch-up queued")
                }
                Step::Flood => self.flood("big")?,
                Step::Supersede => crate::peers::spawn_sync(&self.core()?, HOST),
                Step::FailOffline => {
                    let core = self.core()?;
                    for n in 0..3 {
                        crate::peers::receive(
                            &core,
                            HOST,
                            "river-pilot-event",
                            &item_event("t", n),
                        )?;
                    }
                    let peer = core.state.peers.get(HOST).context("the peer is linked")?;
                    *self.held_when_failing.lock() = peer.held.lock().len();
                    self.offline.store(true, Ordering::Relaxed);
                    bail!("the scripted snapshot failed as its control link dropped")
                }
            }
            let threads = self.threads.lock().clone();
            Ok(serde_json::json!({"threads": threads, "warps": []}))
        })
    }

    fn connected(&self) -> bool {
        !self.offline.load(Ordering::Relaxed)
    }

    fn state(&self) -> Value {
        serde_json::json!({"state": "connected", "data": "up"})
    }
}

/// Lists a scripted peer under `HOST`.
fn scripted(core: &crate::app::Core) -> Result<Arc<Scripted>> {
    let scripted = Arc::new(Scripted {
        core: core.downgrade(),
        script: Mutex::default(),
        asked: Mutex::default(),
        threads: Mutex::default(),
        flood_items: AtomicBool::new(false),
        fetched: Mutex::default(),
        offline: AtomicBool::new(false),
        items_gate: Mutex::default(),
        held_when_failing: Mutex::default(),
    });
    core.state.peers.register(Arc::new(Peer::new(
        HOST.into(),
        HOST.into(),
        scripted.clone(),
    )))?;
    Ok(scripted)
}

/// A finished assistant item `n` of `thread_id`, as an owner sends it.
fn item_event(thread_id: &str, n: i64) -> Value {
    json!({"kind": "item", "threadId": thread_id, "item": {
        "id": format!("item{n}"), "threadId": thread_id, "kind": "assistant",
        "text": format!("item {n}"), "state": "complete", "seq": n
    }})
}

/// Waits for `HOST`'s catch-up to complete; the seconds between
/// consecutive snapshots asked for since snapshot `from`.
async fn synced(
    core: &crate::app::Core,
    scripted: &Arc<Scripted>,
    from: usize,
) -> Result<Vec<u64>> {
    let peer = core.state.peers.get(HOST).expect("the peer is linked");
    let deadline = Instant::now() + Duration::from_secs(600);
    while !peer.synced() {
        anyhow::ensure!(Instant::now() < deadline, "the catch-up never completed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let asked = scripted.asked.lock()[from..].to_vec();
    Ok(asked
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).as_secs())
        .collect())
}

/// Runs catch-ups for a scripted peer until one completes.
async fn catch_up(
    core: &crate::app::Core,
    scripted: &Arc<Scripted>,
    script: &[Step],
) -> Result<Vec<u64>> {
    scripted.script.lock().extend(script.iter().copied());
    let from = scripted.asked.lock().len();
    crate::peers::spawn_sync(core, HOST);
    synced(core, scripted, from).await
}

/// A control connection whose session a newer one replaced before it was
/// served leaves the newer session's backoff alone.
#[tokio::test(start_paused = true)]
async fn a_replaced_connection_served_late_keeps_the_new_session_backoff() -> Result<()> {
    use crate::link::{
        Role,
        serve::{self, Clients, Inbound},
        wire::{ClientId, Hello, LINK_LEVEL, PROTOCOL},
    };
    use tokio::io::{AsyncBufReadExt, BufReader};

    let (_root, core) = crate::session_tests::core()?;
    let clients = Arc::new(Clients::default());
    let client = ClientId::fresh();
    let old = clients.peer_calls(&client, "old");
    core.state
        .peers
        .register(Arc::new(Peer::new(HOST.into(), "old".into(), old.clone())))?;
    // Its hello was admitted, but before the connection is served a newer
    // session replaces it and fails at 0, 2 and 6 s: an 8 s backoff.
    let mut inbound = Inbound::peer(HOST, old.clone());
    inbound.peer_supports_windows_paths = true;
    let current = scripted(&core)?;
    current.script.lock().extend([Step::Fail; 3]);
    crate::peers::spawn_sync(&core, HOST);
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(current.asked.lock().len(), 3);

    let hello = Hello {
        role: Role::Control,
        client: client.clone(),
        protocol: PROTOCOL,
        host: String::new(),
        name: String::new(),
        version: String::new(),
        instance: "old".into(),
        capabilities: Vec::new(),
        link_level: LINK_LEVEL,
        shared: false,
        os: None,
        home: None,
        iroh: None,
    };
    let (_client_end, server_end) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(server_end);
    serve::control(
        BufReader::new(reader).lines(),
        writer,
        hello,
        &core,
        &clients,
        &inbound,
        |_, _| {},
    )
    .await?;
    assert!(!old.connected());

    let at = Instant::now();
    crate::peers::spawn_sync(&core, HOST);
    synced(&core, &current, 3).await?;
    assert_eq!(
        current.asked.lock()[3] - at,
        Duration::from_secs(7),
        "the newer session waits out the rest of its 8 s backoff"
    );
    Ok(())
}

/// Events held past the limit catch-ups once had (8 MiB) neither drop
/// nor start the catch-up over: it ends in one pass, and gives back the
/// room it held them in.
#[tokio::test(start_paused = true)]
async fn held_events_past_the_old_limit_never_restart_the_catch_up() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    let gaps = catch_up(&core, &scripted, &[Step::Flood]).await?;
    assert!(gaps.is_empty(), "one snapshot, no backoff: {gaps:?}");
    assert_eq!(scripted.asked.lock().len(), 1);
    let peer = core.state.peers.get(HOST).expect("the peer is linked");
    let held = peer.held.lock();
    assert!(held.is_empty(), "nothing is left held after the catch-up");
    assert_eq!(held.capacity(), 0, "the room it took was given back");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_failed_catch_up_backs_off_and_a_completed_one_resets_the_backoff() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    assert_eq!(
        catch_up(&core, &scripted, &[Step::Fail, Step::Fail]).await?,
        [2, 4]
    );
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(
        catch_up(&core, &scripted, &[Step::Fail]).await?,
        [2],
        "the completed catch-up started the backoff over"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_backoff_stops_doubling_at_a_minute() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    assert_eq!(
        catch_up(&core, &scripted, &[Step::Fail; 7]).await?,
        [2, 4, 8, 16, 32, 60, 60]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_failure_and_a_superseded_catch_up_share_one_backoff() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    let gaps = catch_up(&core, &scripted, &[Step::Fail, Step::Supersede]).await?;
    assert_eq!(gaps, [2, 4]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_catch_up_queued_behind_a_failing_one_waits_out_the_backoff() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    assert_eq!(catch_up(&core, &scripted, &[Step::FailQueued]).await?, [2]);
    Ok(())
}

/// Three catch-ups fail, at 0, 2 and 6 s, so the next waits until 14 s.
/// At 7 s a new data lane asks for a resync.
async fn resync_during_an_8s_backoff(
    core: &crate::app::Core,
    scripted: &Arc<Scripted>,
    slept: Duration,
) -> Result<Duration> {
    scripted
        .script
        .lock()
        .extend([Step::Fail, Step::Fail, Step::Fail]);
    crate::peers::spawn_sync(core, HOST);
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(scripted.asked.lock().len(), 3);
    let peer = core.state.peers.get(HOST).expect("the peer is linked");
    peer.sleep(slept);
    let resync = Instant::now();
    crate::peers::spawn_sync(core, HOST);
    synced(core, scripted, 3).await?;
    let asked = scripted.asked.lock()[3];
    Ok(asked - resync)
}

#[tokio::test(start_paused = true)]
async fn a_resync_after_the_machine_slept_through_the_backoff_asks_at_once() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    assert_eq!(
        resync_during_an_8s_backoff(&core, &scripted, Duration::from_secs(60)).await?,
        Duration::ZERO,
        "the backoff ran out while the machine slept, though the monotonic clock did not count it"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_resync_soon_after_a_failure_waits_out_the_backoff() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    assert_eq!(
        resync_during_an_8s_backoff(&core, &scripted, Duration::ZERO).await?,
        Duration::from_secs(7),
        "a data connection that flaps keeps the backoff it earned"
    );
    Ok(())
}

/// Six catch-ups fail on connections that then drop, leaving a minute's
/// backoff. A new control connection catches up at once, and a failure on
/// it backs off from the start again.
#[tokio::test(start_paused = true)]
async fn a_new_control_connection_catches_up_at_once_whatever_the_backoff() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    scripted.script.lock().extend([Step::Fail; 7]);
    crate::peers::spawn_sync(&core, HOST);
    tokio::time::sleep(Duration::from_secs(63)).await;
    assert_eq!(
        scripted.asked.lock().len(),
        6,
        "the backoff reached a minute"
    );
    let link_up = Instant::now();
    let peer = core.state.peers.get(HOST).expect("the peer is linked");
    crate::peers::control_opened(&core, peer, true);
    let gaps = synced(&core, &scripted, 6).await?;
    assert_eq!(
        scripted.asked.lock()[6] - link_up,
        Duration::ZERO,
        "the new connection waited out the old ones' backoff"
    );
    assert_eq!(
        gaps,
        [2],
        "a failure on the new connection doubles from the start"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_retry_waiting_when_its_peer_reconnects_never_reaches_the_new_link() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let old = scripted(&core)?;
    old.script.lock().push_back(Step::Fail);
    crate::peers::spawn_sync(&core, HOST);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(old.asked.lock().len(), 1);
    let session: Arc<dyn Session> = old.clone();
    core.state.peers.unregister(HOST, &session);
    let new = scripted(&core)?;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(
        old.asked.lock().len(),
        1,
        "the old link's retry was dropped"
    );
    assert!(
        new.asked.lock().is_empty(),
        "the new link's catch-ups are its own"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_transcript_read_during_a_backoff_neither_waits_nor_restarts_the_catch_up_early()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (_remote_root, remote) = crate::session_tests::core()?;
    let (_root, core) = crate::session_tests::core()?;
    let id = "33333333-3333-4333-8333-333333333333";
    let thread = remote.state.store.lock().create(
        id,
        "Retired",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let mut thread = serde_json::json!(thread);
    thread["host"] = serde_json::json!(HOST);
    thread["placement"] = serde_json::json!("retired");
    let scripted = scripted(&core)?;
    scripted.threads.lock().push(thread);
    catch_up(&core, &scripted, &[]).await?;

    scripted.script.lock().push_back(Step::Fail);
    let from = scripted.asked.lock().len();
    crate::peers::spawn_sync(&core, HOST);
    tokio::time::sleep(Duration::from_millis(1)).await;
    scripted.flood_items.store(true, Ordering::Relaxed);
    let read = Instant::now();
    crate::replica::complete_before_read(&core, id).await?;
    assert_eq!(read.elapsed(), Duration::ZERO, "the read did not wait");
    assert_eq!(*scripted.fetched.lock(), [id]);
    scripted.flood_items.store(false, Ordering::Relaxed);
    assert_eq!(
        synced(&core, &scripted, from).await?,
        [2],
        "the read, holding past the old limit, left the backoff the failure set"
    );
    Ok(())
}

/// A peer that is another core in this process: it answers as that core's
/// daemon would and says it runs `capabilities`. It notes each request with
/// the threads its answer lists.
pub(crate) struct Owner {
    core: Core,
    hub: String,
    pub(crate) capabilities: Mutex<Vec<&'static str>>,
    pub(crate) asked: Mutex<Vec<(&'static str, Vec<String>)>>,
    /// Run with each request before it is answered; an error is the answer.
    pub(crate) before: Mutex<Option<Before>>,
    pub(crate) offline: AtomicBool,
    /// The owner dialed the hub, so the link is one the hub accepted.
    pub(crate) inbound: AtomicBool,
    /// `Session::data_connection`: moved on as the data half drops and
    /// opens again.
    pub(crate) data_connection: AtomicU64,
    /// Answers `ItemsSince` as a build without pages does: it ignores `limit_bytes` and `changed`.
    without_pages: AtomicBool,
}

pub(crate) type Before = Box<dyn FnMut(&Request) -> Result<()> + Send>;

impl Session for Owner {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let name = request.name();
            if let Some(before) = self.before.lock().as_mut() {
                before(&request)?;
            }
            let mut request = request;
            if let Request::ItemsSince {
                limit_bytes,
                changed,
                ..
            } = &mut request
                && self.without_pages.load(Ordering::Relaxed)
            {
                (*limit_bytes, *changed) = (None, false);
            }
            let actor = Actor::Peer(self.hub.clone());
            let answer = crate::session::handle_in(&self.core, actor, request, None).await?;
            let listed = answer["threads"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|thread| thread["id"].as_str().map(str::to_owned))
                .collect();
            self.asked.lock().push((name, listed));
            Ok(answer)
        })
    }

    fn connected(&self) -> bool {
        !self.offline.load(Ordering::Relaxed)
    }

    fn data_connection(&self) -> u64 {
        self.data_connection.load(Ordering::Relaxed)
    }

    fn silent_for(&self) -> Option<Duration> {
        self.inbound
            .load(Ordering::Relaxed)
            .then_some(Duration::ZERO)
    }

    fn state(&self) -> Value {
        json!({
            "state": "connected",
            "data": "up",
            "daemon": {"capabilities": *self.capabilities.lock()},
        })
    }
}

/// An owner and a hub linked to it.
pub(crate) struct Pair {
    pub(crate) owner: Core,
    pub(crate) hub: Core,
    pub(crate) link: Arc<Owner>,
    pub(crate) host: String,
    _roots: [tempfile::TempDir; 2],
}

impl Drop for Pair {
    /// A test's `before` hook may hold the hub, which holds the link: the
    /// cycle would keep both cores open past the test (`WeakCore`).
    fn drop(&mut self) {
        self.link.before.lock().take();
    }
}

pub(crate) fn linked(capabilities: &[&'static str]) -> Result<Pair> {
    let (owner_root, owner) = crate::session_tests::core()?;
    let (hub_root, hub) = crate::session_tests::core()?;
    let host = owner.state.store.lock().host.clone();
    let link = Arc::new(Owner {
        core: owner.clone(),
        hub: hub.state.store.lock().host.clone(),
        capabilities: Mutex::new(capabilities.to_vec()),
        asked: Mutex::default(),
        before: Mutex::default(),
        offline: AtomicBool::new(false),
        inbound: AtomicBool::new(false),
        data_connection: AtomicU64::new(0),
        without_pages: AtomicBool::new(false),
    });
    hub.state.peers.register(Arc::new(Peer::new(
        host.clone(),
        "owner".into(),
        link.clone(),
    )))?;
    Ok(Pair {
        owner,
        hub,
        link,
        host,
        _roots: [owner_root, hub_root],
    })
}

/// Runs one catch-up of the hub; what it asked its owner for, in order.
pub(crate) async fn link_up(pair: &Pair) -> Result<Vec<(&'static str, Vec<String>)>> {
    let from = pair.link.asked.lock().len();
    crate::peers::spawn_sync(&pair.hub, &pair.host);
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !peer.synced() {
        anyhow::ensure!(Instant::now() < deadline, "the catch-up never completed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(pair.link.asked.lock()[from..].to_vec())
}

/// After its first link-up a hub asks for the threads that changed since,
/// not for every thread. A renamed and a retired thread arrive, a deleted
/// one and one that left the owner are dropped, and what the hub keeps of
/// its own on a thread survives the owner's row.
#[tokio::test]
async fn a_later_link_up_fetches_the_threads_that_changed_and_no_snapshot() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let [kept, renamed, retired, deleted, moved] =
        ["Kept", "Renamed", "Retired", "Deleted", "Moved"].map(|title| thread(&pair.owner, title));
    let (kept, renamed, retired, deleted, moved) = (kept?, renamed?, retired?, deleted?, moved?);
    let first = link_up(&pair).await?;
    assert_eq!(first[0].0, "snapshot");
    assert_eq!(first[0].1.len(), 5);
    let cursor = pair.hub.state.store.lock().peer_cursor(&pair.host)?;
    let (generation, through, _) = cursor.expect("a snapshot leaves a cursor");
    pair.hub
        .state
        .store
        .lock()
        .patch(json!({"id": renamed, "draft": "typed on the hub"}))?;
    {
        let mut store = pair.owner.state.store.lock();
        store.patch(json!({"id": renamed, "title": "Renamed since"}))?;
        store.patch(json!({"id": retired, "placement": "retired"}))?;
        assert!(store.delete_empty_thread(&deleted)?.is_some());
        let mut gone = store.thread(&moved)?;
        gone.host = "elsewhere".into();
        store.save_thread(&gone)?;
    }

    let second = link_up(&pair).await?;
    assert_eq!(second[0].0, "snapshot_since");
    let mut listed = second[0].1.clone();
    listed.sort();
    let mut changed = vec![renamed.clone(), retired.clone()];
    changed.sort();
    assert_eq!(listed, changed, "only the threads whose rows changed");
    assert!(
        second.iter().all(|(name, _)| *name != "snapshot"),
        "{second:?}"
    );
    let store = pair.hub.state.store.lock();
    assert_eq!(store.thread(&kept)?.title, "Kept");
    let held = store.thread(&renamed)?;
    assert_eq!(
        (held.title.as_str(), held.draft.as_str()),
        ("Renamed since", "typed on the hub")
    );
    assert_eq!(store.thread(&retired)?.placement, Placement::Retired);
    assert!(
        store.find_thread(&deleted)?.is_none(),
        "deleted on its owner"
    );
    assert!(store.find_thread(&moved)?.is_none(), "it left its owner");
    let (after, moved_to, _) = store.peer_cursor(&pair.host)?.expect("the cursor is kept");
    assert_eq!(after, generation);
    assert!(moved_to > through);
    Ok(())
}

/// Two changes to a thread can be announced in the other order, and an
/// event held during a catch-up is applied after it, so an older row can
/// land on a newer one the hub's cursor already covers. The hub names that
/// thread at its next link-up and gets its owner's row, with no snapshot.
#[tokio::test]
async fn an_older_row_an_event_put_back_is_corrected_at_the_next_link_up() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let id = thread(&pair.owner, "First")?;
    link_up(&pair).await?;
    let older = {
        let mut store = pair.owner.state.store.lock();
        let renamed = store.patch(json!({"id": id, "title": "Older"}))?;
        let event = crate::warps::thread_event(&store, &renamed)?;
        store.patch(json!({"id": id, "title": "Newer"}))?;
        event
    };
    link_up(&pair).await?;
    let title = || -> Result<String> { Ok(pair.hub.state.store.lock().thread(&id)?.title) };
    assert_eq!(title()?, "Newer");
    assert!(
        pair.hub
            .state
            .store
            .lock()
            .unconfirmed(&pair.host)?
            .is_empty()
    );

    crate::peers::receive(&pair.hub, &pair.host, "river-pilot-event", &older)?;
    assert_eq!(title()?, "Older", "the event that was announced late");
    assert_eq!(
        pair.hub.state.store.lock().unconfirmed(&pair.host)?,
        std::slice::from_ref(&id)
    );

    let asked = link_up(&pair).await?;
    assert_eq!(asked[0], ("snapshot_since", vec![id.clone()]));
    assert!(
        asked.iter().all(|(name, _)| *name != "snapshot"),
        "{asked:?}"
    );
    assert_eq!(title()?, "Newer");
    assert!(
        pair.hub
            .state
            .store
            .lock()
            .unconfirmed(&pair.host)?
            .is_empty()
    );
    Ok(())
}

/// Whatever writes a peer's thread row here marks it for its owner to send
/// again: a status event, a row an event or a reply carried, a first copy.
/// A change to the fields that are this hub's own marks nothing, nor does
/// a write of this daemon's own thread, and a snapshot that lists the
/// thread clears its mark.
#[tokio::test]
async fn a_peers_row_written_by_anything_but_its_snapshot_is_asked_for_again() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let id = thread(&pair.owner, "Theirs")?;
    let own = thread(&pair.hub, "Ours")?;
    link_up(&pair).await?;
    let marked = || pair.hub.state.store.lock().unconfirmed(&pair.host);
    assert!(marked()?.is_empty(), "a snapshot wrote it");

    {
        let store = pair.hub.state.store.lock();
        let mut placed = store.thread(&id)?;
        placed.position += 5;
        placed.scroll = 3.0;
        placed.draft = "typed here".into();
        store.save_thread(&placed)?;
    }
    pair.hub
        .state
        .store
        .lock()
        .patch(json!({"id": own, "title": "Ours, renamed"}))?;
    assert!(marked()?.is_empty(), "this hub's own fields and thread");
    let rows: i64 = pair.hub.state.store.lock().conn.query_row(
        "SELECT count(*) FROM replica_unconfirmed",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(rows, 0, "no thread of this daemon's own is ever marked");

    pair.hub
        .state
        .store
        .lock()
        .event(&json!({"kind": "status", "threadId": id, "status": "running", "turn": true}))?;
    assert_eq!(marked()?, std::slice::from_ref(&id), "a status event");
    let asked = link_up(&pair).await?;
    assert_eq!(asked[0], ("snapshot_since", vec![id.clone()]));
    assert!(marked()?.is_empty());
    assert_eq!(
        pair.hub.state.store.lock().thread(&id)?.status,
        crate::model::Status::Idle,
        "its owner's row"
    );

    let mut row = serde_json::to_value(pair.hub.state.store.lock().thread(&id)?)?;
    row["title"] = json!("Carried by an event");
    pair.hub.state.store.lock().replica_receive(&row, true)?;
    assert_eq!(
        marked()?,
        std::slice::from_ref(&id),
        "a row an event carried"
    );
    link_up(&pair).await?;
    assert!(marked()?.is_empty());

    row["id"] = json!(uuid::Uuid::new_v4().to_string());
    pair.hub.state.store.lock().replica_receive(&row, false)?;
    assert_eq!(
        marked()?,
        [row["id"].as_str().unwrap_or_default()],
        "a first copy, as a reply leaves"
    );
    let asked = link_up(&pair).await?;
    assert_eq!(asked[0].0, "snapshot_since");
    assert!(marked()?.is_empty());
    assert!(
        pair.hub
            .state
            .store
            .lock()
            .find_thread(row["id"].as_str().unwrap_or_default())?
            .is_none(),
        "its owner has no such thread"
    );
    Ok(())
}

/// A hub takes a whole snapshot from an owner that does not say it answers
/// `snapshot_since`, when its cursor is from another store generation, and
/// when it holds fewer copies than its owner has threads, as after a
/// restore, which drops them.
#[tokio::test]
async fn a_hub_whose_cursor_cannot_be_served_takes_a_snapshot() -> Result<()> {
    let pair = linked(&[])?;
    let only = thread(&pair.owner, "Only")?;
    let names = |asked: Vec<(&'static str, Vec<String>)>| -> Vec<&'static str> {
        asked.into_iter().map(|(name, _)| name).collect()
    };
    assert_eq!(names(link_up(&pair).await?)[0], "snapshot");
    let again = names(link_up(&pair).await?);
    assert_eq!(again[0], "snapshot");
    assert!(!again.contains(&"snapshot_since"), "{again:?}");
    assert_eq!(
        Request::SnapshotSince {
            generation: String::new(),
            after: 0,
            refresh: Vec::new(),
            need_digests: None,
            repos_digest: None,
        }
        .requires(),
        Some(SNAPSHOT_SINCE)
    );

    *pair.link.capabilities.lock() = vec![SNAPSHOT_SINCE];
    pair.hub
        .state
        .store
        .lock()
        .conn
        .execute("UPDATE peer_cursors SET generation='another'", [])?;
    let rebased = names(link_up(&pair).await?);
    assert_eq!(rebased[..2], ["snapshot_since", "snapshot"]);
    let generation = log::generation(&pair.owner.state.store.lock().conn)?;
    let cursor = pair.hub.state.store.lock().peer_cursor(&pair.host)?;
    assert_eq!(
        cursor.map(|(generation, _, _)| generation),
        Some(generation)
    );
    let current = names(link_up(&pair).await?);
    assert_eq!(current[0], "snapshot_since");
    assert!(!current.contains(&"snapshot"), "{current:?}");

    pair.hub.state.store.lock().replica_delete_thread(&only)?;
    let healed = names(link_up(&pair).await?);
    assert_eq!(healed[..2], ["snapshot_since", "snapshot"]);
    assert_eq!(pair.hub.state.store.lock().thread(&only)?.title, "Only");
    assert_eq!(names(link_up(&pair).await?)[0], "snapshot_since");
    Ok(())
}

/// An owner that sends no `changeThrough` with its snapshot leaves the hub
/// no cursor, so the next link-up takes a snapshot again.
#[tokio::test]
async fn a_snapshot_that_names_no_log_seq_leaves_no_cursor() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let mut store = core.state.store.lock();
    let mut snapshot = json!({"threads": [], "warps": []});
    crate::replica::apply_snapshot_to(&mut store, HOST, &snapshot)?;
    assert_eq!(store.peer_cursor(HOST)?, None);
    snapshot["changeGeneration"] = json!("one");
    snapshot["changeThrough"] = json!(7);
    crate::replica::apply_snapshot_to(&mut store, HOST, &snapshot)?;
    assert_eq!(store.peer_cursor(HOST)?, Some(("one".into(), 7, None)));
    crate::replica::apply_snapshot_to(&mut store, HOST, &json!({"threads": [], "warps": []}))?;
    assert_eq!(store.peer_cursor(HOST)?, None);
    Ok(())
}

/// `Store::threads_since` serves the threads changed after a cursor, and
/// refuses a cursor from another generation, past the head, older than the
/// oldest entry kept or too far behind, and more rows than its bound.
#[tokio::test]
async fn threads_since_serves_a_cursor_in_range_and_refuses_the_rest() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let first = thread(&core, "First")?;
    let (generation, before) = {
        let store = core.state.store.lock();
        (log::generation(&store.conn)?, log::head(&store.conn)?.0)
    };
    let second = thread(&core, "Second")?;
    let store = core.state.store.lock();
    let head = log::head(&store.conn)?.0;
    assert!(head > before + 1);
    const ROOM: usize = 1 << 20;
    let since = |generation: &str, after: i64, seqs: i64, bytes: usize| {
        store.threads_since(generation, after, &[], seqs, bytes)
    };

    let served = since(&generation, before, 1000, ROOM)?.expect("a cursor in range");
    let ids: Vec<&str> = served
        .threads
        .iter()
        .map(|thread| thread.id.as_str())
        .collect();
    assert_eq!(ids, [second.as_str()]);
    assert_eq!(served.through, head);
    let current = since(&generation, head, 1000, ROOM)?.expect("a cursor at the head");
    assert!(current.threads.is_empty());
    let asked = [first.clone(), "gone".to_owned()];
    let named = store
        .threads_since(&generation, head, &asked, 1000, ROOM)?
        .expect("a cursor at the head");
    let ids: Vec<&str> = named
        .threads
        .iter()
        .map(|thread| thread.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [first.as_str()],
        "a thread named is sent whatever its age"
    );
    assert_eq!(named.others, ["gone"]);

    assert!(
        since("another", before, 1000, ROOM)?.is_none(),
        "generation"
    );
    assert!(
        since(&generation, head + 1, 1000, ROOM)?.is_none(),
        "past the head"
    );
    assert!(
        since(&generation, -1, 1000, ROOM)?.is_none(),
        "before the log"
    );
    assert!(
        since(&generation, before, head - before - 1, ROOM)?.is_none(),
        "too far behind"
    );
    assert!(
        since(&generation, before, 1000, 1)?.is_none(),
        "too many rows"
    );
    store
        .conn
        .execute("DELETE FROM log WHERE seq<=?1", [before + 1])?;
    assert!(
        since(&generation, before, 1000, ROOM)?.is_none(),
        "older than the oldest entry kept"
    );
    assert!(since(&generation, before + 1, 1000, ROOM)?.is_some());
    Ok(())
}

/// A store generation and a seq of its log.
type Cursor = (String, i64);

/// Appends a finished assistant item to a thread its core owns.
fn item(core: &Core, thread: &str, id: &str) -> Result<()> {
    core.state
        .store
        .lock()
        .event(&json!({"kind": "item", "threadId": thread, "item": {
            "id": id, "threadId": thread, "kind": "assistant", "text": id, "state": "complete"
        }}))?;
    Ok(())
}

/// The ids of a thread's items in a core's store, in order.
fn item_ids(core: &Core, thread: &str) -> Result<Vec<Value>> {
    crate::store::rows(
        &core.state.store.lock().conn,
        "SELECT json_quote(id) FROM items WHERE thread_id=?1 ORDER BY seq",
        [thread],
    )
}

/// `items_since` tells a replica which items were discarded by naming the
/// ones deleted after the replica's cursor into this host's log, not every
/// id the thread has. A cursor the log cannot answer from gets every id:
/// another store's, one past the head, and one older than the oldest entry
/// kept.
#[tokio::test]
async fn items_since_names_the_items_deleted_after_a_cursor() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let id = thread(&core, "Theirs")?;
    for name in ["a", "b", "c"] {
        item(&core, &id, name)?;
    }
    let cursor = {
        let store = core.state.store.lock();
        (log::generation(&store.conn)?, log::head(&store.conn)?.0)
    };
    let since = |cursor: Option<&Cursor>| {
        core.state
            .store
            .lock()
            .items_since(&id, 0, &[], cursor, &[], false)
    };
    let quiet = since(Some(&cursor))?;
    assert_eq!(quiet["gone"], json!([]));
    assert!(quiet.get("ids").is_none(), "{quiet}");
    assert_eq!(quiet["goneThrough"], cursor.1);
    assert_eq!(quiet["changeGeneration"], cursor.0.as_str());

    {
        let store = core.state.store.lock();
        store.conn.execute(
            "UPDATE items SET body=json_set(body,'$.text','edited') WHERE thread_id=?1 AND id='a'",
            [&id],
        )?;
        store
            .conn
            .execute("DELETE FROM items WHERE thread_id=?1 AND id='b'", [&id])?;
    }
    item(&core, &id, "d")?;
    let answer = since(Some(&cursor))?;
    assert_eq!(answer["gone"], json!(["b"]), "the edited item is not gone");
    assert!(answer.get("ids").is_none(), "{answer}");
    let head = log::head(&core.state.store.lock().conn)?.0;
    assert_eq!(answer["goneThrough"], head);
    let confirmed = core.state.store.lock().items_since(
        &id,
        0,
        &[],
        Some(&cursor),
        &["a".into(), "never held".into()],
        false,
    )?;
    let mut gone = confirmed["gone"].as_array().cloned().unwrap_or_default();
    gone.sort_by_key(Value::to_string);
    assert_eq!(
        gone,
        [json!("b"), json!("never held")],
        "deleted since the cursor, and asked about and not here"
    );

    let every = json!(["a", "c", "d"]);
    let listed = |answer: Value| -> Value {
        let mut ids = answer["ids"].as_array().cloned().unwrap_or_default();
        ids.sort_by_key(Value::to_string);
        assert!(answer.get("gone").is_none(), "{answer}");
        json!(ids)
    };
    assert_eq!(listed(since(None)?), every, "no cursor");
    let another = ("another store".to_owned(), cursor.1);
    assert_eq!(listed(since(Some(&another))?), every);
    let ahead = (cursor.0.clone(), head + 1);
    assert_eq!(listed(since(Some(&ahead))?), every);
    {
        let store = core.state.store.lock();
        store.conn.execute(
            "INSERT INTO log(seq,tbl,key,owned) VALUES(?1,'warps','far',1)",
            [head + 250_001],
        )?;
        let behind = (cursor.0.clone(), head);
        assert_eq!(
            listed(store.items_since(&id, 0, &[], Some(&behind), &[], false)?),
            every,
            "too far behind"
        );
        store
            .conn
            .execute("DELETE FROM log WHERE seq=?1", [head + 250_001])?;
        store
            .conn
            .execute("DELETE FROM log WHERE seq<=?1", [cursor.1 + 1])?;
    }
    assert_eq!(
        listed(since(Some(&cursor))?),
        every,
        "older than the oldest entry kept"
    );
    Ok(())
}

/// A hub keeps, for each thread it copies, the cursor its items were last
/// caught up at, and its next catch-up drops what its owner deleted since
/// without being sent every id.
#[tokio::test]
async fn a_catch_up_drops_the_items_its_owner_deleted_since_the_last() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let id = thread(&pair.owner, "Theirs")?;
    pair.hub.state.view.lock().selected = Some(id.clone());
    for name in ["a", "b", "c"] {
        item(&pair.owner, &id, name)?;
    }
    let catch_up = || pair.hub.state.store.lock().replica_catch_up(&id);
    link_up(&pair).await?;
    assert_eq!(
        item_ids(&pair.hub, &id)?,
        [json!("a"), json!("b"), json!("c")]
    );
    assert!(
        catch_up()?.gone_after.is_some(),
        "the first catch-up left a cursor"
    );

    pair.owner
        .state
        .store
        .lock()
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1 AND id='b'", [&id])?;
    item(&pair.owner, &id, "d")?;
    let answer = pair
        .link
        .request(crate::replica::items_since_request(
            &id,
            &catch_up()?,
            None,
            false,
        ))
        .await?;
    assert_eq!(answer["gone"], json!(["b"]));
    assert!(answer.get("ids").is_none(), "{answer}");
    let sent: Vec<&str> = answer["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        sent,
        ["c", "d"],
        "the newest item held, refreshed, and the new one"
    );

    link_up(&pair).await?;
    assert_eq!(
        item_ids(&pair.hub, &id)?,
        [json!("a"), json!("c"), json!("d")]
    );
    let (generation, head) = {
        let store = pair.owner.state.store.lock();
        (log::generation(&store.conn)?, log::head(&store.conn)?.0)
    };
    assert_eq!(catch_up()?.gone_after, Some((generation, head)));
    Ok(())
}

/// An item event that arrives after the catch-up that deleted its item puts
/// the item back, and the retry that would discard it again can be lost
/// with the link. Its deletion is behind the hub's cursor by then, so the
/// hub names every item an event inserted at its next catch-up, and its
/// owner says which it no longer has.
#[tokio::test]
async fn an_item_an_event_puts_back_after_its_deletion_is_dropped_at_the_next_catch_up()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let id = thread(&pair.owner, "Theirs")?;
    pair.hub.state.view.lock().selected = Some(id.clone());
    item(&pair.owner, &id, "a")?;
    link_up(&pair).await?;
    let catch_up = || pair.hub.state.store.lock().replica_catch_up(&id);

    item(&pair.owner, &id, "b")?;
    let buffered = {
        let store = pair.owner.state.store.lock();
        let sent = crate::store::rows(
            &store.conn,
            "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND id='b'",
            [&id],
        )?;
        store
            .conn
            .execute("DELETE FROM items WHERE thread_id=?1 AND id='b'", [&id])?;
        json!({"kind": "item", "threadId": id, "item": sent[0]})
    };
    link_up(&pair).await?;
    assert_eq!(item_ids(&pair.hub, &id)?, [json!("a")]);
    assert!(catch_up()?.confirm.is_empty(), "a catch-up wrote them all");

    crate::peers::receive(&pair.hub, &pair.host, "river-pilot-event", &buffered)?;
    assert_eq!(item_ids(&pair.hub, &id)?, [json!("a"), json!("b")]);
    assert_eq!(catch_up()?.confirm, ["b"]);

    link_up(&pair).await?;
    assert_eq!(
        item_ids(&pair.hub, &id)?,
        [json!("a")],
        "its owner no longer has it"
    );
    assert!(catch_up()?.confirm.is_empty());
    Ok(())
}

/// An item of about `PAGED` bytes whose text starts with `text`.
fn large_item(core: &Core, thread: &str, id: &str, text: &str) -> Result<()> {
    core.state
        .store
        .lock()
        .event(&json!({"kind": "item", "threadId": thread, "item": {
            "id": id, "threadId": thread, "kind": "assistant", "state": "complete",
            "text": format!("{text}{}", " ".repeat(PAGED)),
        }}))?;
    Ok(())
}

const PAGED: usize = 300 * 1024;

/// The ids of the items an answer carries, in its order.
fn sent(answer: &Value) -> Vec<&str> {
    answer["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["id"].as_str())
        .collect()
}

/// A page of a thread's items stops before the item that would pass its
/// byte limit, carries at least one item whatever the limit, and says
/// whether more follow.
#[tokio::test]
async fn a_page_of_items_is_bounded_in_bytes_and_says_when_more_follow() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let id = thread(&core, "Theirs")?;
    for name in ["a", "b", "c"] {
        large_item(&core, &id, name, name)?;
    }
    item(&core, &id, "d")?;
    let store = core.state.store.lock();
    let limit = 2 * PAGED + PAGED / 2;
    let newest = |page: &Value| {
        page["items"]
            .as_array()
            .and_then(|items| items.last())
            .and_then(|item| item["seq"].as_i64())
            .context("the page carries an item")
    };

    let first = store.items_page(&id, 0, limit)?;
    assert_eq!(sent(&first), ["a", "b"]);
    assert_eq!(first["more"], true);
    assert_eq!(first["goneThrough"], log::head(&store.conn)?.0);
    let rest = store.items_page(&id, newest(&first)?, limit)?;
    assert_eq!(sent(&rest), ["c", "d"]);
    assert_eq!(rest["more"], false);
    let one = store.items_page(&id, 0, 1)?;
    assert_eq!(
        sent(&one),
        ["a"],
        "a page carries an item whatever its limit"
    );
    assert_eq!(one["more"], true);
    let none = store.items_page(&id, newest(&rest)?, limit)?;
    assert!(sent(&none).is_empty());
    assert_eq!(none["more"], false);
    Ok(())
}

/// Asked for what changed, `items_since` also carries every item changed in
/// place after the cursor and says `changed`. A cursor its log cannot
/// answer from gets `rebase`, never an answer that leaves a change out.
#[tokio::test]
async fn items_since_carries_the_items_changed_after_a_cursor_when_asked() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let id = thread(&core, "Theirs")?;
    for name in ["a", "b", "c"] {
        item(&core, &id, name)?;
    }
    let (cursor, newest) = {
        let store = core.state.store.lock();
        let newest: i64 = store.conn.query_row(
            "SELECT max(seq) FROM items WHERE thread_id=?1",
            [&id],
            |row| row.get(0),
        )?;
        (
            (log::generation(&store.conn)?, log::head(&store.conn)?.0),
            newest,
        )
    };
    core.state
        .store
        .lock()
        .event(&json!({"kind": "item", "threadId": id, "item": {
            "id": "a", "threadId": id, "kind": "assistant", "text": "a edited", "state": "complete"
        }}))?;
    core.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM items WHERE thread_id=?1 AND id='b'", [&id])?;
    item(&core, &id, "d")?;
    let store = core.state.store.lock();

    let plain = store.items_since(&id, newest, &[], Some(&cursor), &[], false)?;
    assert_eq!(sent(&plain), ["d"]);
    assert!(plain.get("changed").is_none(), "{plain}");
    let changed = store.items_since(&id, newest, &[], Some(&cursor), &[], true)?;
    assert_eq!(sent(&changed), ["a", "d"]);
    assert_eq!(changed["items"][0]["text"], "a edited");
    assert_eq!(changed["changed"], true);
    assert_eq!(changed["gone"], json!(["b"]));

    let void = ("another store".to_owned(), cursor.1);
    let refused = store.items_since(&id, newest, &[], Some(&void), &[], true)?;
    assert_eq!(refused["rebase"], true, "{refused}");
    assert!(refused.get("items").is_none(), "{refused}");
    let listed = store.items_since(&id, newest, &[], Some(&void), &[], false)?;
    assert!(listed.get("ids").is_some(), "{listed}");
    Ok(())
}

/// Each item's id and what its text starts with, in order.
fn texts(core: &Core, thread: &str) -> Result<Vec<Value>> {
    crate::store::rows(
        &core.state.store.lock().conn,
        "SELECT json_array(id, trim(json_extract(body,'$.text'))) FROM items WHERE thread_id=?1 ORDER BY seq",
        [thread],
    )
}

/// How many items a hub has staged for a thread.
fn staged(core: &Core, thread: &str) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM replica_pages WHERE thread_id=?1",
        [thread],
        |row| row.get(0),
    )?)
}

/// The `after_seq` of each page of a whole fetch the owner was asked for,
/// and how many requests asked what changed since a fetch's first page.
#[derive(Default)]
struct Pages {
    after: Vec<i64>,
    ended: usize,
}

fn note(pages: &Mutex<Pages>, request: &Request) {
    if let Request::ItemsSince {
        after_seq,
        limit_bytes,
        changed,
        ..
    } = request
    {
        let mut pages = pages.lock();
        if limit_bytes.is_some() {
            pages.after.push(*after_seq);
        }
        pages.ended += usize::from(*changed);
    }
}

/// An owner's thread of a small item `x` and four of a page each, and a hub
/// that holds `x` of it and is asked to fetch it whole: retired, so a
/// snapshot leaves the fetch to its first reader, or not.
async fn held_in_part(retired: bool) -> Result<(Pair, String)> {
    let pair = linked(&[])?;
    let id = thread(&pair.owner, "Theirs")?;
    pair.hub.state.view.lock().selected = Some(id.clone());
    item(&pair.owner, &id, "x")?;
    link_up(&pair).await?;
    assert_eq!(item_ids(&pair.hub, &id)?, [json!("x")]);
    for name in ["a", "b", "c", "d"] {
        large_item(&pair.owner, &id, name, name)?;
    }
    if retired {
        pair.owner
            .state
            .store
            .lock()
            .patch(json!({"id": id, "placement": "retired"}))?;
        link_up(&pair).await?;
    } else {
        pair.hub.state.store.lock().replica_clear_complete(&id)?;
    }
    assert!(!pair.hub.state.store.lock().replica_complete(&id)?);
    assert_eq!(item_ids(&pair.hub, &id)?, [json!("x")]);
    Ok((pair, id))
}

/// The last write of a whole fetch of 20,000 items holds the store a chunk
/// at a time (letting another writer commit between chunks via `lock_fair`),
/// and a reader between two chunks sees the replica incomplete. Checked
/// structurally via lock handoff and chunk counts rather than wall-clock hold
/// duration so a loaded CI runner cannot fail it due to OS scheduling jitter.
#[tokio::test(flavor = "multi_thread")]
async fn a_whole_fetch_writes_its_items_a_chunk_at_a_time() -> Result<()> {
    const ITEMS: usize = 20_000;
    let pair = linked(&[])?;
    let id = thread(&pair.owner, "Theirs")?;
    let probe_id = thread(&pair.hub, "Probe")?;
    link_up(&pair).await?;
    {
        let store = pair.owner.state.store.lock();
        let tx = store.conn.unchecked_transaction()?;
        for n in 0..ITEMS {
            let item = json!({
                "id": format!("i{n:05}"), "threadId": id, "kind": "assistant",
                "state": "complete", "text": "x".repeat(64),
            });
            tx.execute(
                "INSERT INTO items(thread_id,id,body,seq) VALUES(?1,?2,?3,?4)",
                rusqlite::params![id, format!("i{n:05}"), item.to_string(), n as i64 + 1],
            )?;
        }
        tx.commit()?;
    }
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    let fetched =
        crate::replica::fetch_items(&pair.hub, &peer, &id, &crate::replica::CatchUp::default())
            .await?
            .context("the thread is held")?;

    let started = Arc::new(std::sync::Barrier::new(2));
    let done = Arc::new(AtomicBool::new(false));
    pair.hub.state.store.reset();
    let seen = std::thread::Builder::new()
        .name("replica-reader".into())
        .spawn({
            let (hub, id, probe_id, started, done) = (
                pair.hub.clone(),
                id.clone(),
                probe_id.clone(),
                started.clone(),
                done.clone(),
            );
            move || -> Result<(Vec<(bool, i64)>, usize)> {
                started.wait();
                let mut seen = Vec::new();
                let mut interleaved_writes = 0usize;
                while !done.load(Ordering::Acquire) {
                    let wrote = hub.state.store.lock_fair(|store| -> Result<bool> {
                        let held: i64 = store.conn.query_row(
                            "SELECT count(*) FROM items WHERE thread_id=?1",
                            [&id],
                            |row| row.get(0),
                        )?;
                        if held > 0 && held < ITEMS as i64 {
                            store.journal(&probe_id, "probe", "Probe", json!({}))?;
                            Ok(true)
                        } else {
                            Ok(false)
                        }
                    })?;
                    if wrote {
                        interleaved_writes += 1;
                    }
                    let reader = hub.state.reader.lock();
                    let held: i64 = reader.conn.query_row(
                        "SELECT count(*) FROM items WHERE thread_id=?1",
                        [&id],
                        |row| row.get(0),
                    )?;
                    seen.push((reader.replica_complete(&id)?, held));
                    drop(reader);
                }
                Ok((seen, interleaved_writes))
            }
        })?;
    let applied = tokio::task::spawn_blocking({
        let (hub, host, started) = (pair.hub.clone(), pair.host.clone(), started.clone());
        let none = crate::replica::CatchUp::default();
        move || {
            started.wait();
            crate::replica::apply_fetched(&hub, &host, &fetched, &none)
        }
    })
    .await;
    done.store(true, Ordering::Release);
    let (seen, interleaved_writes) = seen.join().expect("the reader ran")?;
    let applied = applied??;
    let swap_holds: u64 = pair
        .hub
        .state
        .store
        .sites()
        .iter()
        .filter(|(site, _)| site.contains("/replica.rs:") || site.contains("\\replica.rs:"))
        .map(|(_, site)| site.count)
        .sum();

    assert_eq!(applied, ITEMS);
    assert!(
        swap_holds >= 3,
        "expected whole fetch swap to release the store across multiple chunks, saw {swap_holds} replica holds"
    );
    assert!(
        interleaved_writes > 0,
        "concurrent writer never committed between two chunks of the swap"
    );
    assert!(
        seen.iter().all(|(complete, _)| !complete),
        "a reader saw the replica complete before its items were"
    );
    assert!(
        seen.iter()
            .any(|(_, held)| *held > 0 && *held < ITEMS as i64),
        "no reader read between two chunks"
    );
    assert_eq!(item_ids(&pair.hub, &id)?.len(), ITEMS);
    Ok(())
}

/// A whole thread arrives in pages, each read at another point of its
/// owner, and none of it reaches the replica's items until the owner has
/// said what changed since the first page. An item of an early page edited
/// in place, one deleted and one added while later pages were read all end
/// as the owner has them.
#[tokio::test]
async fn a_whole_fetch_is_staged_in_pages_and_ends_as_its_owner_has_it() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (pair, id) = held_in_part(false).await?;
    let pages = Arc::new(Mutex::new(Pages::default()));
    let (owner, hub, thread_id, seen) = (
        pair.owner.clone(),
        pair.hub.clone(),
        id.clone(),
        pages.clone(),
    );
    let mut changed_owner = false;
    *pair.link.before.lock() = Some(Box::new(move |request| {
        note(&seen, request);
        let asked = seen.lock().after.len();
        if asked == 3 && !changed_owner {
            changed_owner = true;
            owner
                .state
                .store
                .lock()
                .event(&json!({"kind": "item", "threadId": thread_id, "item": {
                    "id": "a", "threadId": thread_id, "kind": "assistant", "text": "a edited", "state": "complete"
                }}))?;
            owner.state.store.lock().conn.execute(
                "DELETE FROM items WHERE thread_id=?1 AND id='b'",
                [&thread_id],
            )?;
            large_item(&owner, &thread_id, "e", "e")?;
        }
        if matches!(request, Request::ItemsSince { changed: true, .. }) {
            anyhow::ensure!(
                item_ids(&hub, &thread_id)? == [json!("x")],
                "pages reached the items before the fetch ended"
            );
            anyhow::ensure!(staged(&hub, &thread_id)? >= 4, "the pages are not staged");
            anyhow::ensure!(!hub.state.store.lock().replica_complete(&thread_id)?);
        }
        Ok(())
    }));
    link_up(&pair).await?;

    {
        let pages = pages.lock();
        assert!(pages.after.len() >= 4, "{:?}", pages.after);
        assert_eq!(pages.after[0], 0);
        assert_eq!(pages.ended, 1);
    }
    let held = texts(&pair.hub, &id)?;
    assert_eq!(held, texts(&pair.owner, &id)?);
    assert!(held.contains(&json!(["a", "a edited"])), "{held:?}");
    assert!(!held.iter().any(|item| item[0] == "b"), "{held:?}");
    assert_eq!(staged(&pair.hub, &id)?, 0);
    let store = pair.hub.state.store.lock();
    assert!(store.replica_complete(&id)?);
    assert_eq!(store.replica_fetch(&id)?, None);
    Ok(())
}

/// A fetch cut short changes nothing a reader sees: the hub still holds
/// the copy it had, with its owner away a read shows that copy, and the
/// next fetch asks from the last page staged, not from the first item.
/// When the owner's log has lost an entry written after the first page,
/// what was staged is dropped, the copy held still shows, and the fetch
/// starts over.
#[tokio::test]
async fn a_fetch_cut_short_leaves_the_copy_held_and_continues_from_its_last_page() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (pair, id) = held_in_part(true).await?;
    let pages = Arc::new(Mutex::new(Pages::default()));
    let seen = pages.clone();
    *pair.link.before.lock() = Some(Box::new(move |request| {
        note(&seen, request);
        anyhow::ensure!(seen.lock().after.len() != 3, "the link dropped");
        Ok(())
    }));
    let read = crate::replica::complete_before_read(&pair.hub, &id).await;
    assert!(read.is_err(), "the read was cut at the third page");
    let (.., reached) = pair
        .hub
        .state
        .store
        .lock()
        .replica_fetch(&id)?
        .context("the fetch kept its place")?;
    assert_eq!(staged(&pair.hub, &id)?, 3);
    assert_eq!(item_ids(&pair.hub, &id)?, [json!("x")]);
    assert!(!pair.hub.state.store.lock().replica_complete(&id)?);

    pair.link.offline.store(true, Ordering::Relaxed);
    crate::replica::complete_before_read(&pair.hub, &id).await?;
    assert_eq!(
        item_ids(&pair.hub, &id)?,
        [json!("x")],
        "with its owner away a read shows the copy held"
    );
    pair.link.offline.store(false, Ordering::Relaxed);

    crate::replica::complete_before_read(&pair.hub, &id).await?;
    let asked = pages.lock().after.clone();
    assert_eq!(asked.len(), 5, "{asked:?}");
    assert_eq!((asked[0], asked[2], asked[3]), (0, reached, reached));
    assert_eq!(texts(&pair.hub, &id)?, texts(&pair.owner, &id)?);
    assert!(pair.hub.state.store.lock().replica_complete(&id)?);
    assert_eq!(staged(&pair.hub, &id)?, 0);

    pair.owner
        .state
        .store
        .lock()
        .event(&json!({"kind": "item", "threadId": id, "item": {
            "id": "x", "threadId": id, "kind": "assistant", "text": "x edited", "state": "complete"
        }}))?;
    link_up(&pair).await?;
    assert!(
        !pair.hub.state.store.lock().replica_complete(&id)?,
        "a snapshot asks a retired thread again"
    );
    let before = texts(&pair.hub, &id)?;
    assert!(before.contains(&json!(["x", "x"])), "{before:?}");
    let (owner, seen, thread_id) = (pair.owner.clone(), pages.clone(), id.clone());
    *pages.lock() = Pages::default();
    let mut emptied = false;
    *pair.link.before.lock() = Some(Box::new(move |request| {
        note(&seen, request);
        if seen.lock().ended == 1 && !emptied {
            emptied = true;
            let mut store = owner.state.store.lock();
            store.event(&json!({"kind": "item", "threadId": thread_id, "item": {
                "id": "x", "threadId": thread_id, "kind": "assistant", "text": "x edited again", "state": "complete"
            }}))?;
            store.conn.execute("DELETE FROM log", [])?;
        }
        Ok(())
    }));
    let void = crate::replica::complete_before_read(&pair.hub, &id).await;
    assert!(
        void.is_err(),
        "pages were made one point from a log that lost an entry after their cursor"
    );
    assert_eq!(pair.hub.state.store.lock().replica_fetch(&id)?, None);
    assert_eq!(staged(&pair.hub, &id)?, 0);
    pair.link.offline.store(true, Ordering::Relaxed);
    crate::replica::complete_before_read(&pair.hub, &id).await?;
    assert_eq!(texts(&pair.hub, &id)?, before, "the copy held still shows");
    pair.link.offline.store(false, Ordering::Relaxed);

    crate::replica::complete_before_read(&pair.hub, &id).await?;
    let asked = pages.lock().after.clone();
    assert_eq!(
        asked.iter().filter(|after| **after == 0).count(),
        2,
        "{asked:?}"
    );
    assert_eq!(texts(&pair.hub, &id)?, texts(&pair.owner, &id)?);
    assert!(pair.hub.state.store.lock().replica_complete(&id)?);
    Ok(())
}

/// Pages arrive, a resync is asked for, and the next page fails: the read
/// ends as it does for any fetch a resync superseded, and the copy held is
/// what it shows. The pages stay staged, and the read after the resync
/// completes the thread from them.
#[tokio::test]
async fn pages_then_a_resync_then_a_failed_page_leave_the_copy_held() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (pair, id) = held_in_part(true).await?;
    let pages = Arc::new(Mutex::new(Pages::default()));
    let (hub, host, seen) = (pair.hub.clone(), pair.host.clone(), pages.clone());
    let (mut superseded, mut failed) = (false, false);
    *pair.link.before.lock() = Some(Box::new(move |request| {
        note(&seen, request);
        let asked = seen.lock().after.len();
        if asked == 2 && !superseded {
            superseded = true;
            crate::peers::spawn_sync(&hub, &host);
        }
        if asked == 3 && !failed {
            failed = true;
            bail!("the link dropped");
        }
        Ok(())
    }));
    crate::replica::complete_before_read(&pair.hub, &id).await?;
    assert_eq!(item_ids(&pair.hub, &id)?, [json!("x")]);
    assert!(!pair.hub.state.store.lock().replica_complete(&id)?);
    assert_eq!(staged(&pair.hub, &id)?, 3);

    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !peer.synced() {
        anyhow::ensure!(Instant::now() < deadline, "the resync never completed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    crate::replica::complete_before_read(&pair.hub, &id).await?;
    assert_eq!(texts(&pair.hub, &id)?, texts(&pair.owner, &id)?);
    assert!(pair.hub.state.store.lock().replica_complete(&id)?);
    Ok(())
}

/// An owner that stops answering in pages while a fetch is under way sends
/// every item after the seq asked from, which is not the thread: the hub
/// drops what it staged, asks from the first item, and applies that one
/// answer as it always has.
#[tokio::test]
async fn an_owner_without_pages_is_asked_again_from_the_first_item() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (pair, id) = held_in_part(true).await?;
    let pages = Arc::new(Mutex::new(Pages::default()));
    let seen = pages.clone();
    let mut failed = false;
    *pair.link.before.lock() = Some(Box::new(move |request| {
        note(&seen, request);
        if seen.lock().after.len() == 2 && !failed {
            failed = true;
            bail!("the link dropped");
        }
        Ok(())
    }));
    let read = crate::replica::complete_before_read(&pair.hub, &id).await;
    assert!(read.is_err(), "the read was cut at the second page");
    assert_eq!(staged(&pair.hub, &id)?, 2);

    pair.link.without_pages.store(true, Ordering::Relaxed);
    crate::replica::complete_before_read(&pair.hub, &id).await?;
    let asked = pages.lock().after.clone();
    assert_eq!(asked.last(), Some(&0), "{asked:?}");
    assert_eq!(staged(&pair.hub, &id)?, 0);
    assert_eq!(texts(&pair.hub, &id)?, texts(&pair.owner, &id)?);
    let store = pair.hub.state.store.lock();
    assert!(store.replica_complete(&id)?);
    assert_eq!(store.replica_fetch(&id)?, None);
    Ok(())
}

/// Whatever completes a replica or deletes its thread's rows, a build
/// without pages too, takes away what a fetch of it had staged.
#[tokio::test]
async fn nothing_stays_staged_once_a_replica_is_complete_or_gone() -> Result<()> {
    let pair = linked(&[])?;
    let id = thread(&pair.owner, "Theirs")?;
    link_up(&pair).await?;
    let store = pair.hub.state.store.lock();
    let stage = |store: &crate::store::Store| -> Result<()> {
        store.conn.execute_batch(&format!(
            "INSERT OR REPLACE INTO replica_fetch VALUES('{id}','a token','a store',5,7,0);
            INSERT OR REPLACE INTO replica_pages VALUES('{id}','a',7,'{{}}');"
        ))?;
        Ok(())
    };
    let left = |store: &crate::store::Store| -> Result<(bool, i64)> {
        Ok((
            store.replica_fetch(&id)?.is_some(),
            store.conn.query_row(
                "SELECT count(*) FROM replica_pages WHERE thread_id=?1",
                [&id],
                |row| row.get(0),
            )?,
        ))
    };
    store.replica_clear_complete(&id)?;
    stage(&store)?;
    assert_eq!(left(&store)?, (true, 1));
    store
        .conn
        .execute("INSERT INTO replica_complete(thread_id) VALUES(?1)", [&id])?;
    assert_eq!(left(&store)?, (false, 0));
    stage(&store)?;
    crate::records::delete_thread_rows(&store.conn, &id)?;
    assert_eq!(left(&store)?, (false, 0));
    Ok(())
}

/// Two fetches of one thread can run at once when a reconnect replaces the
/// peer. A fetch whose last answer arrived before another finished the
/// thread swaps nothing: the replica stays as the other left it. Nor does
/// one whose staging another fetch took over, or whose last page is not
/// staged, and a page of a fetch another replaced is not staged.
#[tokio::test]
async fn a_fetch_another_replaced_writes_nothing() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (pair, id) = held_in_part(true).await?;
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    let none = crate::replica::CatchUp::default();
    let fetch = || async {
        crate::replica::fetch_items(&pair.hub, &peer, &id, &none)
            .await?
            .context("the thread is held")
    };
    let apply = |fetched: &crate::replica::Fetched| {
        crate::replica::apply_fetched(&pair.hub, &pair.host, fetched, &none)
    };
    let rewrite = |sql: &str| -> Result<()> {
        let store = pair.hub.state.store.lock();
        store
            .conn
            .execute(&format!("UPDATE replica_fetch SET {sql}"), [])?;
        Ok(())
    };

    let old = fetch().await?;
    assert_eq!(staged(&pair.hub, &id)?, 5);
    crate::replica::complete_before_read(&pair.hub, &id).await?;
    let whole = texts(&pair.owner, &id)?;
    assert_eq!(texts(&pair.hub, &id)?, whole);
    assert!(apply(&old).is_err(), "a fetch another finished swapped");
    assert_eq!(texts(&pair.hub, &id)?, whole);
    assert!(pair.hub.state.store.lock().replica_complete(&id)?);

    pair.hub.state.store.lock().replica_clear_complete(&id)?;
    let old = fetch().await?;
    rewrite("whole=0")?;
    assert!(apply(&old).is_err(), "pages short of the last were swapped");
    rewrite("whole=1, token='another fetch'")?;
    assert!(apply(&old).is_err(), "another fetch's pages were swapped");
    assert_eq!(texts(&pair.hub, &id)?, whole);
    assert_eq!(staged(&pair.hub, &id)?, 5, "what the other staged is kept");

    let (hub, mut taken) = (pair.hub.clone(), false);
    pair.hub
        .state
        .store
        .lock()
        .conn
        .execute_batch("DELETE FROM replica_fetch; DELETE FROM replica_pages;")?;
    *pair.link.before.lock() = Some(Box::new(move |request| {
        if let Request::ItemsSince {
            after_seq,
            limit_bytes: Some(_),
            ..
        } = request
            && *after_seq > 0
            && !taken
        {
            taken = true;
            hub.state
                .store
                .lock()
                .conn
                .execute("UPDATE replica_fetch SET token='another fetch'", [])?;
        }
        Ok(())
    }));
    assert!(
        fetch().await.is_err(),
        "a page of a replaced fetch was staged"
    );
    assert_eq!(staged(&pair.hub, &id)?, 2);
    assert_eq!(texts(&pair.hub, &id)?, whole);
    Ok(())
}

/// A read whose fetch another replaced fails, and the events of the thread
/// it held while fetching are applied to the copy held all the same.
#[tokio::test]
async fn a_read_whose_fetch_was_replaced_applies_the_events_it_held() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (pair, id) = held_in_part(true).await?;
    let (owner, hub, host, thread_id) = (
        pair.owner.clone(),
        pair.hub.clone(),
        pair.host.clone(),
        id.clone(),
    );
    let mut sent = false;
    *pair.link.before.lock() = Some(Box::new(move |request| {
        if matches!(request, Request::ItemsSince { changed: true, .. }) && !sent {
            sent = true;
            item(&owner, &thread_id, "late")?;
            let late = crate::store::rows(
                &owner.state.store.lock().conn,
                "SELECT json_set(body,'$.seq',seq) FROM items WHERE thread_id=?1 AND id='late'",
                [&thread_id],
            )?;
            let event = json!({"kind": "item", "threadId": thread_id, "item": late[0]});
            crate::peers::receive(&hub, &host, "river-pilot-event", &event)?;
            hub.state
                .store
                .lock()
                .conn
                .execute("UPDATE replica_fetch SET token='another fetch'", [])?;
        }
        Ok(())
    }));
    let read = crate::replica::complete_before_read(&pair.hub, &id).await;
    assert!(read.is_err(), "a fetch another replaced swapped");
    assert_eq!(
        item_ids(&pair.hub, &id)?,
        [json!("x"), json!("late")],
        "the copy held, and the event held during the fetch"
    );
    assert!(!pair.hub.state.store.lock().replica_complete(&id)?);
    Ok(())
}

/// For a replica of 23,092 items and about 76 MB that the hub already
/// holds whole: how long the store lock is held to replace every item from
/// one answer (`apply_items`, what a whole fetch did before pages), and to
/// swap the staged pages in (`apply_fetched`). Prints a line a measurement.
#[tokio::test]
#[ignore = "measurement"]
async fn swapping_in_a_large_thread() -> Result<()> {
    let pair = linked(&[])?;
    let id = thread(&pair.owner, "Theirs")?;
    link_up(&pair).await?;
    let said = "A sentence an agent writes between its calls. ".repeat(70);
    for index in 0..23_092 {
        pair.owner
            .state
            .store
            .lock()
            .event(&json!({"kind": "item", "threadId": id, "item": {
                "id": format!("say-{index}"), "threadId": id, "kind": "assistant", "text": said, "state": "complete"
            }}))?;
    }
    let whole = pair
        .owner
        .state
        .store
        .lock()
        .items_since(&id, 0, &[], None, &[], false)?;
    let (items, bytes) = (
        whole["items"].as_array().map_or(0, Vec::len),
        crate::peers::json_bytes(&whole),
    );
    let none = crate::replica::CatchUp::default();
    for label in ["into_an_empty_replica", "over_every_item_held"] {
        let began = std::time::Instant::now();
        crate::replica::apply_items(&pair.hub, &pair.host, &whole, &none)?;
        println!(
            "large_swap whole_apply {label} items={items} bytes={bytes} ms={}",
            began.elapsed().as_millis()
        );
    }
    drop(whole);

    pair.hub.state.store.lock().replica_clear_complete(&id)?;
    let pages = Arc::new(Mutex::new(Pages::default()));
    let seen = pages.clone();
    *pair.link.before.lock() = Some(Box::new(move |request| {
        note(&seen, request);
        Ok(())
    }));
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .expect("the owner is linked");
    let began = std::time::Instant::now();
    let fetched = crate::replica::fetch_items(&pair.hub, &peer, &id, &none)
        .await?
        .context("the thread is held")?;
    println!(
        "large_swap staged pages={} bytes={} ms={}",
        pages.lock().after.len(),
        fetched.bytes,
        began.elapsed().as_millis()
    );
    let began = std::time::Instant::now();
    let swapped = crate::replica::apply_fetched(&pair.hub, &pair.host, &fetched, &none)?;
    println!(
        "large_swap swap over_every_item_held items={swapped} ms={}",
        began.elapsed().as_millis()
    );
    assert_eq!(swapped, items);
    assert_eq!(item_ids(&pair.hub, &id)?.len(), items);
    Ok(())
}

/// While the control link is down no catch-up runs, and the next one
/// starts from a fresh snapshot, so the events the data link keeps
/// delivering are not held; once control is back, one catch-up brings the
/// peer current.
#[tokio::test(start_paused = true)]
async fn nothing_is_held_while_the_control_link_is_down_and_one_catch_up_follows() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    catch_up(&core, &scripted, &[]).await?;
    let peer = core.state.peers.get(HOST).expect("the peer is linked");
    // Control drops while data keeps delivering; the link marks the peer
    // unsynced, as `Sink::link_changed` does.
    scripted.offline.store(true, Ordering::Relaxed);
    peer.synced.store(false, Ordering::Relaxed);
    for n in 0..5_000 {
        crate::peers::receive(&core, HOST, "river-pilot-event", &item_event("t", n))?;
        if n % 500 == 0 {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    }
    {
        let held = peer.held.lock();
        assert!(held.is_empty(), "{} events held", held.len());
        assert_eq!(held.capacity(), 0, "no room is kept for them");
    }
    let from = scripted.asked.lock().len();
    scripted.offline.store(false, Ordering::Relaxed);
    crate::peers::control_opened(&core, peer.clone(), true);
    let gaps = synced(&core, &scripted, from).await?;
    assert!(gaps.is_empty(), "one catch-up: {gaps:?}");
    assert_eq!(scripted.asked.lock().len(), from + 1);
    assert!(peer.held.lock().is_empty());
    Ok(())
}

/// A catch-up that fails as the control link drops lets go of what it
/// held: the next one, once control is back, starts from a fresh snapshot.
#[tokio::test(start_paused = true)]
async fn a_catch_up_that_fails_as_the_control_link_drops_keeps_nothing_held() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let scripted = scripted(&core)?;
    scripted.script.lock().push_back(Step::FailOffline);
    crate::peers::spawn_sync(&core, HOST);
    let peer = core.state.peers.get(HOST).expect("the peer is linked");
    let deadline = Instant::now() + Duration::from_secs(60);
    while scripted.asked.lock().is_empty() || peer.held.lock().running() {
        anyhow::ensure!(Instant::now() < deadline, "the catch-up never ended");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for n in 3..1_003 {
        crate::peers::receive(&core, HOST, "river-pilot-event", &item_event("t", n))?;
    }
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(
        *scripted.held_when_failing.lock(),
        3,
        "the catch-up held what arrived while it ran"
    );
    assert_eq!(
        scripted.asked.lock().len(),
        1,
        "no catch-up starts while control is down"
    );
    let held = peer.held.lock();
    assert!(held.is_empty(), "{} events held", held.len());
    assert_eq!(held.capacity(), 0, "no room is kept for them");
    Ok(())
}

/// A transcript read whose call is dropped mid-fetch, as closing the
/// window's data connection aborts it, ends the fetch: its thread's events
/// are no longer held for it, and later ones apply as they arrive.
#[tokio::test]
async fn a_transcript_read_cancelled_mid_fetch_leaves_its_thread_live() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (_remote_root, remote) = crate::session_tests::core()?;
    let (_root, core) = crate::session_tests::core()?;
    let id = "55555555-5555-4555-8555-555555555555";
    let thread = remote.state.store.lock().create(
        id,
        "Retired",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let mut thread = serde_json::json!(thread);
    thread["host"] = serde_json::json!(HOST);
    thread["placement"] = serde_json::json!("retired");
    let scripted = scripted(&core)?;
    scripted.threads.lock().push(thread);
    catch_up(&core, &scripted, &[]).await?;
    let peer = core.state.peers.get(HOST).expect("the peer is linked");
    assert!(!core.state.store.lock().replica_complete(id)?);

    let gate = Arc::new(tokio::sync::Notify::new());
    *scripted.items_gate.lock() = Some(gate.clone());
    let read = tokio::spawn({
        let core = core.clone();
        async move { crate::replica::complete_before_read(&core, id).await }
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while scripted.fetched.lock().is_empty() {
        anyhow::ensure!(Instant::now() < deadline, "the read never asked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(peer.fetching.lock().contains(id));
    crate::peers::receive(&core, HOST, "river-pilot-event", &item_event(id, 1))?;
    assert_eq!(peer.held.lock().len(), 1, "an event waits for the fetch");

    read.abort();
    let ended = read.await;
    assert!(ended.is_err_and(|error| error.is_cancelled()));
    assert!(
        peer.fetching.lock().is_empty(),
        "the fetch ended with its read"
    );
    assert!(peer.held.lock().is_empty(), "what it held went with it");
    crate::peers::receive(&core, HOST, "river-pilot-event", &item_event(id, 2))?;
    assert!(peer.held.lock().is_empty(), "a later event is not held");
    let ids = item_ids(&core, id)?;
    assert!(
        ids.contains(&json!("item2")),
        "a later event applies: {ids:?}"
    );
    gate.notify_waiters();
    Ok(())
}

/// A resync supersedes a transcript read during a retry backoff. Once the
/// read ends, neither it nor a catch-up runs, so nothing stays held for it.
#[tokio::test(start_paused = true)]
async fn a_transcript_read_a_resync_superseded_lets_go_of_its_threads_events() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let (_remote_root, remote) = crate::session_tests::core()?;
    let (_root, core) = crate::session_tests::core()?;
    let id = "66666666-6666-4666-8666-666666666666";
    let thread = remote.state.store.lock().create(
        id,
        "Retired",
        crate::model::Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let mut thread = serde_json::json!(thread);
    thread["host"] = serde_json::json!(HOST);
    thread["placement"] = serde_json::json!("retired");
    let scripted = scripted(&core)?;
    scripted.threads.lock().push(thread);
    catch_up(&core, &scripted, &[]).await?;
    let peer = core.state.peers.get(HOST).expect("the peer is linked");

    // Establish the existing, tested two-second retry backoff.
    scripted.script.lock().push_back(Step::Fail);
    let asked_before = scripted.asked.lock().len();
    crate::peers::spawn_sync(&core, HOST);
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(scripted.asked.lock().len(), asked_before + 1);
    assert!(!peer.held.lock().running());

    let gate = Arc::new(tokio::sync::Notify::new());
    *scripted.items_gate.lock() = Some(gate.clone());
    let read = tokio::spawn({
        let core = core.clone();
        async move { crate::replica::complete_before_read(&core, id).await }
    });
    let deadline = Instant::now() + Duration::from_secs(1);
    while scripted.fetched.lock().is_empty() {
        anyhow::ensure!(Instant::now() < deadline, "the read never asked");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(peer.fetching.lock().contains(id));
    // RESYNC clears what preceded it and increments the generation, but
    // its catch-up still waits for both the backoff and this read's lock.
    crate::peers::spawn_sync(&core, HOST);
    crate::peers::receive(&core, HOST, "river-pilot-event", &item_event(id, 1))?;
    assert_eq!(peer.held.lock().len(), 1);
    gate.notify_one();
    read.await??;
    assert!(peer.fetching.lock().is_empty());
    let held = peer.held.lock();
    assert!(!held.running());
    assert!(
        held.is_empty(),
        "{} events remain after their fetch ended, with no catch-up running",
        held.len()
    );
    Ok(())
}

/// A catch-up holds whatever a busy host sends while it runs: 20 MB sent
/// while it fetches leave it to finish in one pass, with every event
/// applied after it, in order, and the room they took given back.
#[tokio::test]
async fn a_catch_up_holds_a_busy_hosts_events_for_minutes() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let pair = linked(&[])?;
    let id = thread(&pair.owner, "Busy")?;
    pair.hub.state.view.lock().selected = Some(id.clone());
    link_up(&pair).await?;
    item(&pair.owner, &id, "next")?;
    {
        let (hub, host) = (pair.hub.downgrade(), pair.host.clone());
        *pair.link.before.lock() = Some(Box::new(move |request| {
            let Request::ItemsSince { thread_id, .. } = request else {
                return Ok(());
            };
            let hub = hub.upgrade().context("the hub is gone")?;
            for n in 0..8 {
                let text = format!("{n}{}", "x".repeat(5 * 512 * 1024));
                crate::peers::receive(
                    &hub,
                    &host,
                    "river-pilot-event",
                    &json!({"kind": "item", "threadId": thread_id, "item": {
                        "id": format!("held{n}"), "threadId": thread_id, "kind": "assistant", "text": text, "state": "complete", "seq": 900 + n
                    }}),
                )?;
            }
            Ok(())
        }));
    }
    let asked = link_up(&pair).await?;
    pair.link.before.lock().take();
    let snapshots = asked
        .iter()
        .filter(|(name, _)| name.starts_with("snapshot"))
        .count();
    assert_eq!(snapshots, 1, "the catch-up never started over: {asked:?}");
    let ids = item_ids(&pair.hub, &id)?;
    let held: Vec<&Value> = ids
        .iter()
        .filter(|id| id.as_str().is_some_and(|id| id.starts_with("held")))
        .collect();
    assert_eq!(held.len(), 8, "every held event applied: {ids:?}");
    let peer = pair
        .hub
        .state
        .peers
        .get(&pair.host)
        .context("the owner is linked")?;
    let held = peer.held.lock();
    assert!(held.is_empty());
    assert_eq!(
        held.capacity(),
        0,
        "the room the held events took was given back"
    );
    Ok(())
}

/// A window asks its hub where the messages it sent a linked host's thread
/// stand (`REQUEST_OUTCOMES`): the hub asks the thread's owner, which alone
/// knows, and refuses to answer for an owner from before.
#[tokio::test]
async fn a_hub_asks_the_owner_where_the_messages_sent_to_its_thread_stand() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE, crate::link::REQUEST_OUTCOMES])?;
    let id = thread(&pair.owner, "Asked")?;
    let waiting = pair
        .owner
        .state
        .store
        .lock()
        .enqueue_sent(
            &id,
            "Still waiting".into(),
            Vec::new(),
            Vec::new(),
            None,
            None,
        )?
        .0
        .id;
    link_up(&pair).await?;
    let ask = || {
        crate::session::handle_in(
            &pair.hub,
            Actor::User,
            Request::Backend {
                method: "request_outcomes".into(),
                params: json!({"threadId": id, "ids": [waiting, "never-sent"]}),
            },
            None,
        )
    };
    assert_eq!(
        ask().await?,
        json!({waiting.as_str(): "queued", "never-sent": "gone"})
    );
    pair.link
        .capabilities
        .lock()
        .retain(|capability| *capability != crate::link::REQUEST_OUTCOMES);
    assert!(ask().await.is_err(), "an owner from before is not asked");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn pending_admit_cannot_register_after_entering_shared_mode() {
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct StubSession {
        closed: AtomicBool,
        silent: Option<Duration>,
    }

    impl crate::peers::Session for StubSession {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async { Ok(Value::Null) })
        }
        fn connected(&self) -> bool {
            !self.closed.load(Ordering::Relaxed)
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
        fn silent_for(&self) -> Option<Duration> {
            self.silent
        }
        fn close(&self) {
            self.closed.store(true, Ordering::Relaxed);
        }
    }

    let peers = Arc::new(crate::peers::Peers::default());
    let first_session = Arc::new(StubSession {
        closed: AtomicBool::new(false),
        silent: Some(Duration::from_secs(1)),
    });
    peers
        .register(Arc::new(crate::peers::Peer::new(
            "laptop".into(),
            "laptop".into(),
            first_session.clone(),
        )))
        .unwrap();

    // A second session from the same peer sleeps for STALE_AFTER - 1s in admit().
    let second_session = Arc::new(StubSession {
        closed: AtomicBool::new(false),
        silent: Some(Duration::ZERO),
    });
    let waiting = {
        let peers = peers.clone();
        let second = Arc::new(crate::peers::Peer::new(
            "laptop".into(),
            "laptop".into(),
            second_session,
        ));
        tokio::spawn(async move { peers.admit(second).await })
    };
    tokio::task::yield_now().await;
    // Flip to shared mode while admit() is waiting out the stale window.
    peers.set_shared(true);
    assert!(first_session.closed.load(Ordering::Relaxed));

    tokio::time::advance(crate::peers::STALE_AFTER + Duration::from_secs(1)).await;
    let error = waiting
        .await
        .unwrap()
        .expect_err("pending admit must fail after shared mode turns on");
    assert!(
        format!("{error:#}").contains("shared daemon"),
        "unexpected error: {error:#}"
    );
    assert!(peers.all().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_dialed_peer_releases_active_document_watch() -> Result<()> {
    use crate::link::wire::{CallId, ControlMsg, Line, encode};
    let (root, core) = crate::session_tests::core()?;
    let workspace = tempfile::tempdir()?;
    core.state.store.lock().create(
        &uuid::Uuid::new_v4().to_string(),
        "Watched",
        crate::model::Workspace {
            cwd: workspace.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let watched = workspace.path().join("doc.md");
    fs_err::write(&watched, "# hello\n")?;
    let watch_line = encode(&Line::Msg(ControlMsg::Call {
        id: CallId(1),
        replay: false,
        request: Request::WatchDocument {
            path: watched.display().to_string(),
            cwd: workspace.path().display().to_string(),
            host: None,
            token: "peer-watch-1".into(),
        },
    }));
    let watch_file = root.path().join("watch-call.json");
    fs_err::write(&watch_file, format!("{watch_line}\n"))?;
    let script = format!(
        r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"devbox-id","name":"devbox","version":"","instance":"i","capabilities":["hosts","data_calls"],"link_level":2}}}}\n' "$role" "$client"
if [ "$role" = "control" ]; then
  cat "{watch_file}"
fi
sleep 30
"#,
        watch_file = watch_file.display(),
    );
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    crate::peers::dial(
        &core,
        broadcast,
        "devbox",
        Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script],
        },
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while core.state.files.active_watches() == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        core.state.files.active_watches(),
        1,
        "peer watch_document should register a local file watcher"
    );

    crate::peers::set_shared_mode(&core, true);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while core.state.files.active_watches() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        core.state.files.active_watches(),
        0,
        "entering shared mode and stopping the peer link must release its document watches"
    );
    Ok(())
}

#[tokio::test]
async fn queued_watch_document_after_watches_close_does_not_leak_watcher() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let watched = root.path().join("queued.md");
    fs_err::write(&watched, "# queued\n")?;
    let watches = crate::session::Watches::default();
    watches.close(&core);
    let err = crate::session::handle_in(
        &core,
        Actor::Peer("devbox-id".into()),
        Request::WatchDocument {
            path: watched.display().to_string(),
            cwd: root.path().display().to_string(),
            host: None,
            token: "late-watch-1".into(),
        },
        Some(&watches),
    )
    .await
    .expect_err("WatchDocument after Watches::close must fail");
    assert!(format!("{err:#}").contains("closed"), "{err:#}");
    assert_eq!(core.state.files.active_watches(), 0);
    Ok(())
}

/// Waits for a mock peer's oneshot signal while racing against the spawned
/// routed-watch task, because the peer stays registered in `core.state.peers`
/// and keeps the sender alive if the task fails or times out early.
async fn await_signal_or_early_exit<T: std::fmt::Debug>(
    rx: tokio::sync::oneshot::Receiver<()>,
    task: &mut tokio::task::JoinHandle<T>,
    stage: &str,
) {
    tokio::select! {
        res = rx => res.unwrap_or_else(|_| panic!("routed watch signal dropped before {stage}")),
        early = task => panic!("routed watch task exited before {stage}: {early:?}"),
    }
}

#[tokio::test]
async fn routed_watch_document_honors_watches_close_before_and_during_forward() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let gate_rx = Arc::new(tokio::sync::Mutex::new(Some(gate_rx)));
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));

    struct RecordingPeer {
        seen: Arc<Mutex<Vec<String>>>,
        gate: Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
        entered: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    }

    impl Session for RecordingPeer {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let name = request.name().to_owned();
            let seen = self.seen.clone();
            let gate = self.gate.clone();
            let entered = self.entered.clone();
            Box::pin(async move {
                seen.lock().push(name.clone());
                if name == "watch_document" {
                    if let Some(tx) = entered.lock().take() {
                        let _ = tx.send(());
                    }
                    let rx = gate.lock().await.take();
                    if let Some(rx) = rx {
                        let _ = rx.await;
                    }
                }
                Ok(json!({"path": "/doc.md", "content": ""}))
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
    }

    core.state.peers.register(Arc::new(Peer::new(
        "peer-b".into(),
        "peer-b".into(),
        Arc::new(RecordingPeer {
            seen: seen.clone(),
            gate: gate_rx,
            entered: entered_tx,
        }),
    )))?;

    // 1. Closed before forward: must never forward WatchDocument to peer-b.
    let closed_watches = crate::session::Watches::default();
    closed_watches.close(&core);
    let err = crate::session::handle_in(
        &core,
        Actor::User,
        Request::WatchDocument {
            path: "/doc.md".into(),
            cwd: "/work".into(),
            host: Some("peer-b".into()),
            token: "tok-1".into(),
        },
        Some(&closed_watches),
    )
    .await
    .expect_err("routed WatchDocument after close must fail");
    assert!(format!("{err:#}").contains("closed"), "{err:#}");
    assert!(seen.lock().is_empty());

    // 2. Closed while forward is in flight: UnwatchDocument must be sent
    // strictly after WatchDocument completes.
    let live_watches = Arc::new(crate::session::Watches::default());
    let mut forward_task = {
        let core = core.clone();
        let watches = live_watches.clone();
        tokio::spawn(async move {
            crate::session::handle_in(
                &core,
                Actor::User,
                Request::WatchDocument {
                    path: "/doc.md".into(),
                    cwd: "/work".into(),
                    host: Some("peer-b".into()),
                    token: "tok-2".into(),
                },
                Some(&watches),
            )
            .await
        })
    };
    await_signal_or_early_exit(entered_rx, &mut forward_task, "reaching peer").await;
    live_watches.close(&core);
    // Unwatch must NOT overtake the in-flight WatchDocument.
    assert_eq!(*seen.lock(), vec!["watch_document".to_owned()]);
    let _ = gate_tx.send(());
    let err = forward_task
        .await
        .unwrap()
        .expect_err("routed WatchDocument racing with close must fail");
    assert!(format!("{err:#}").contains("closed"), "{err:#}");
    assert_eq!(
        *seen.lock(),
        vec!["watch_document".to_owned(), "unwatch_document".to_owned()]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn timed_out_routed_watch_document_still_unwatches_on_close() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));

    struct StallingWatchPeer {
        seen: Arc<Mutex<Vec<String>>>,
        entered: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    }

    impl Session for StallingWatchPeer {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let name = request.name().to_owned();
            let seen = self.seen.clone();
            let entered = self.entered.clone();
            Box::pin(async move {
                seen.lock().push(name.clone());
                if name == "watch_document" {
                    if let Some(tx) = entered.lock().take() {
                        let _ = tx.send(());
                    }
                    // Withhold reply past Peer::call()'s 30s timeout while staying connected.
                    std::future::pending::<()>().await;
                }
                Ok(Value::Null)
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
    }

    core.state.peers.register(Arc::new(Peer::new(
        "peer-b".into(),
        "peer-b".into(),
        Arc::new(StallingWatchPeer {
            seen: seen.clone(),
            entered: entered_tx,
        }),
    )))?;

    // 1. Close while Peer::call() is waiting and times out at 30s: must unwatch on peer-b.
    let watches = Arc::new(crate::session::Watches::default());
    let mut task = {
        let core = core.clone();
        let watches = watches.clone();
        tokio::spawn(async move {
            crate::session::handle_in(
                &core,
                Actor::User,
                Request::WatchDocument {
                    path: "/doc.md".into(),
                    cwd: "/work".into(),
                    host: Some("peer-b".into()),
                    token: "tok-timeout-1".into(),
                },
                Some(&watches),
            )
            .await
        })
    };
    await_signal_or_early_exit(entered_rx, &mut task, "reaching peer").await;
    watches.close(&core);
    assert_eq!(*seen.lock(), vec!["watch_document".to_owned()]);
    tokio::time::advance(Duration::from_secs(31)).await;
    task.await
        .unwrap()
        .expect_err("Peer::call must time out after 30s");
    assert_eq!(
        *seen.lock(),
        vec!["watch_document".to_owned(), "unwatch_document".to_owned()]
    );

    // 2. Timeout before close: token stays registered so close() later releases it.
    seen.lock().clear();
    let watches2 = crate::session::Watches::default();
    let task2 = {
        let core = core.clone();
        tokio::spawn(async move {
            let err = crate::session::handle_in(
                &core,
                Actor::User,
                Request::WatchDocument {
                    path: "/doc.md".into(),
                    cwd: "/work".into(),
                    host: Some("peer-b".into()),
                    token: "tok-timeout-2".into(),
                },
                Some(&watches2),
            )
            .await
            .expect_err("Peer::call must time out after 30s");
            watches2.close(&core);
            err
        })
    };
    tokio::time::advance(Duration::from_secs(31)).await;
    let _ = task2.await.unwrap();
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        *seen.lock(),
        vec!["watch_document".to_owned(), "unwatch_document".to_owned()]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn delayed_remote_watch_handler_after_timeout_and_unwatch_leaves_no_watcher() -> Result<()> {
    let (_root_a, core_a) = crate::session_tests::core()?;
    let (root_b, core_b) = crate::session_tests::core()?;
    let watched = root_b.path().join("delayed.md");
    fs_err::write(&watched, "# delayed\n")?;

    let watches_b = Arc::new(crate::session::Watches::default());
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<Result<Value>>();
    let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
    let release_rx = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));
    let done_tx = Arc::new(Mutex::new(Some(done_tx)));

    struct DelayedRemotePeer {
        core_b: Core,
        watches_b: Arc<crate::session::Watches>,
        entered: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
        release: Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
        done: Arc<Mutex<Option<tokio::sync::oneshot::Sender<Result<Value>>>>>,
    }

    impl Session for DelayedRemotePeer {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let core_b = self.core_b.clone();
            let watches_b = self.watches_b.clone();
            let entered = self.entered.clone();
            let release = self.release.clone();
            let done = self.done.clone();
            Box::pin(async move {
                if matches!(request, Request::WatchDocument { .. }) {
                    // Spawn an independently running remote handler (just like
                    // Link::answer_call) gated BEFORE installation on peer B.
                    let rx = release.lock().await.take().unwrap();
                    let done_tx = done.lock().take().unwrap();
                    let entered_tx = entered.lock().take().unwrap();
                    tokio::spawn(async move {
                        let _ = entered_tx.send(());
                        let _ = rx.await;
                        let outcome = crate::session::handle_in(
                            &core_b,
                            Actor::Peer("hub".into()),
                            request,
                            Some(&watches_b),
                        )
                        .await;
                        let _ = done_tx.send(outcome);
                    });
                    // Caller wait stalls past Peer::call()'s 30s timeout while
                    // the remote handler remains queued on peer B.
                    std::future::pending::<Result<Value>>().await
                } else {
                    crate::session::handle_in(
                        &core_b,
                        Actor::Peer("hub".into()),
                        request,
                        Some(&watches_b),
                    )
                    .await
                }
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
    }

    core_a.state.peers.register(Arc::new(Peer::new(
        "peer-b".into(),
        "peer-b".into(),
        Arc::new(DelayedRemotePeer {
            core_b: core_b.clone(),
            watches_b: watches_b.clone(),
            entered: entered_tx,
            release: release_rx,
            done: done_tx,
        }),
    )))?;

    let watches_a = Arc::new(crate::session::Watches::default());
    let mut watch_task = {
        let core_a = core_a.clone();
        let watches_a = watches_a.clone();
        let path = watched.display().to_string();
        let cwd = root_b.path().display().to_string();
        tokio::spawn(async move {
            crate::session::handle_in(
                &core_a,
                Actor::User,
                Request::WatchDocument {
                    path,
                    cwd,
                    host: Some("peer-b".into()),
                    token: "tok-delayed-1".into(),
                },
                Some(&watches_a),
            )
            .await
        })
    };

    // Remote handler is queued before installation on peer B.
    await_signal_or_early_exit(entered_rx, &mut watch_task, "reaching peer").await;
    // Peer A stops and closes its watches; Peer::call() times out at 30s and
    // sends UnwatchDocument to peer B BEFORE peer B's watch handler runs.
    watches_a.close(&core_a);
    tokio::time::advance(Duration::from_secs(31)).await;
    watch_task
        .await
        .unwrap()
        .expect_err("routed WatchDocument must time out at 30s");

    // Even if peer B experiences a nonterminal link disconnect (release) before
    // the detached handler runs, the cancellation tombstone must survive it.
    watches_b.release(&core_b);

    // Now release the delayed handler on peer B: the tombstone must prevent
    // installation so no watcher survives on peer B.
    let _ = release_tx.send(());
    let late_err = done_rx
        .await
        .unwrap()
        .expect_err("delayed WatchDocument after UnwatchDocument must cancel");
    assert!(format!("{late_err:#}").contains("canceled"), "{late_err:#}");
    assert_eq!(core_b.state.files.active_watches(), 0);
    Ok(())
}

#[tokio::test]
async fn dial_all_does_not_overwrite_live_shared_mode_or_dial_hosts() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    // Simulate a live config watcher flipping Peers into shared mode before
    // startup reaches dial_all (even while state.config has not been synced or
    // during concurrent startup).
    core.state.peers.set_shared(true);
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let hosts = crate::config::Hosts {
        default_host: String::new(),
        hosts: vec![crate::config::Host {
            name: "devbox".into(),
            workspace: String::new(),
            command: vec!["sleep".into(), "30".into()],
            shared: false,
        }],
    };
    crate::peers::dial_all(&core, broadcast, &hosts, "");
    assert!(core.state.peers.is_shared());
    assert!(core.state.peers.client("devbox").is_none());
    Ok(())
}

/// A host in `shared-hosts.toml` is a shared daemon: it is dialed, at
/// startup and alone (Add host, Reconnect), one way from its first hello,
/// as its client, and Settings lists it as shared.
#[tokio::test]
async fn a_host_in_shared_hosts_toml_is_dialed_one_way() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("hosts.toml");
    let host = |name: &str, shared: bool| crate::config::Host {
        name: name.into(),
        workspace: String::new(),
        command: vec!["sleep".into(), "30".into()],
        shared,
    };
    crate::config::Hosts {
        default_host: String::new(),
        hosts: vec![host("devbox", false), host("team-box", true)],
    }
    .save_to(&path)?;
    assert!(fs_err::read_to_string(crate::config::Hosts::shared_file(&path))?.contains("team-box"));
    let hosts = crate::config::Hosts::load_from(&path)?;
    assert!(hosts.host("team-box").is_some_and(|host| host.shared));

    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    crate::peers::dial_all(&core, broadcast, &hosts, "");
    let personal = core.state.peers.client("devbox").expect("dialed");
    let shared = core.state.peers.client("team-box").expect("dialed");
    assert!(!personal.is_remote_shared());
    assert!(shared.is_remote_shared(), "linked one way from the start");
    crate::peers::dial_host(&core, hosts.host("team-box").unwrap())?;
    let again = core.state.peers.client("team-box").expect("dialed again");
    assert!(!Arc::ptr_eq(&shared, &again) && again.is_remote_shared());
    let summary = core.state.peers.summary();
    let row = |name: &str| {
        summary
            .iter()
            .find(|row| row["name"] == name)
            .cloned()
            .unwrap_or_default()
    };
    assert_eq!(row("team-box")["shared"], true, "{summary:?}");
    assert!(row("devbox")["shared"].is_null(), "{summary:?}");
    // A shared daemon holds no copy of this daemon's threads: no deletion
    // waits on it while it is away.
    assert_eq!(core.state.peers.unlinked(), vec!["devbox".to_owned()]);
    core.state.peers.hang_up("devbox");
    core.state.peers.hang_up("team-box");
    Ok(())
}

#[tokio::test]
async fn aborting_routed_watch_on_data_disconnect_releases_remote_watcher() -> Result<()> {
    let (_root_a, core_a) = crate::session_tests::core()?;
    let (_root_b, core_b) = crate::session_tests::core()?;
    let workspace_b = tempfile::tempdir()?;
    core_b.state.store.lock().create(
        &uuid::Uuid::new_v4().to_string(),
        "Watched",
        crate::model::Workspace {
            cwd: workspace_b.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let watched = workspace_b.path().join("aborted.md");
    fs_err::write(&watched, "# aborted\n")?;

    let watches_b = Arc::new(crate::session::Watches::default());
    let (installed_tx, installed_rx) = tokio::sync::oneshot::channel::<()>();
    let installed_tx = Arc::new(Mutex::new(Some(installed_tx)));

    struct SlowReplyPeer {
        core_b: Core,
        watches_b: Arc<crate::session::Watches>,
        installed: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    }

    impl Session for SlowReplyPeer {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let core_b = self.core_b.clone();
            let watches_b = self.watches_b.clone();
            let installed = self.installed.clone();
            Box::pin(async move {
                if matches!(request, Request::WatchDocument { .. }) {
                    // Destination installs the watcher, then withholds its reply
                    // so the caller's data-connection disconnect aborts the wait.
                    let _ = crate::session::handle_in(
                        &core_b,
                        Actor::Peer("hub".into()),
                        request,
                        Some(&watches_b),
                    )
                    .await?;
                    if let Some(tx) = installed.lock().take() {
                        let _ = tx.send(());
                    }
                    std::future::pending::<Result<Value>>().await
                } else {
                    crate::session::handle_in(
                        &core_b,
                        Actor::Peer("hub".into()),
                        request,
                        Some(&watches_b),
                    )
                    .await
                }
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
    }

    core_a.state.peers.register(Arc::new(Peer::new(
        "peer-b".into(),
        "peer-b".into(),
        Arc::new(SlowReplyPeer {
            core_b: core_b.clone(),
            watches_b: watches_b.clone(),
            installed: installed_tx,
        }),
    )))?;

    let app_watches = Arc::new(crate::session::Watches::default());
    let mut forward_task = {
        let core_a = core_a.clone();
        let watches = app_watches.clone();
        let path = watched.display().to_string();
        let cwd = workspace_b.path().display().to_string();
        tokio::spawn(async move {
            crate::session::handle_in(
                &core_a,
                Actor::User,
                Request::WatchDocument {
                    path,
                    cwd,
                    host: Some("peer-b".into()),
                    token: "tok-aborted-1".into(),
                },
                Some(&watches),
            )
            .await
        })
    };

    await_signal_or_early_exit(installed_rx, &mut forward_task, "installing remote watch").await;
    assert_eq!(core_b.state.files.active_watches(), 1);

    // Simulate serve::data releasing watches BEFORE the aborted task finishes
    // dropping (worst-case scheduling order of calls.abort_all() + data_closed()).
    app_watches.release(&core_a);
    forward_task.abort();
    let _ = forward_task.await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while core_b.state.files.active_watches() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        core_b.state.files.active_watches(),
        0,
        "aborting a pending routed watch on disconnect must release the remote watcher"
    );
    Ok(())
}

#[tokio::test]
async fn unwatch_during_in_flight_routed_watch_consumes_tombstone_and_releases_remote_watcher()
-> Result<()> {
    let (_root_a, core_a) = crate::session_tests::core()?;
    let (_root_b, core_b) = crate::session_tests::core()?;
    let workspace_b = tempfile::tempdir()?;
    core_b.state.store.lock().create(
        &uuid::Uuid::new_v4().to_string(),
        "Watched",
        crate::model::Workspace {
            cwd: workspace_b.path().display().to_string(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let watched = workspace_b.path().join("in-flight.md");
    fs_err::write(&watched, "# in-flight\n")?;

    let watches_b = Arc::new(crate::session::Watches::default());
    let (installed_tx, installed_rx) = tokio::sync::oneshot::channel::<()>();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<()>();
    let installed_tx = Arc::new(Mutex::new(Some(installed_tx)));
    let reply_rx = Arc::new(tokio::sync::Mutex::new(Some(reply_rx)));

    struct DelayedReplyPeer {
        core_b: Core,
        watches_b: Arc<crate::session::Watches>,
        installed: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
        reply: Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    }

    impl Session for DelayedReplyPeer {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let core_b = self.core_b.clone();
            let watches_b = self.watches_b.clone();
            let installed = self.installed.clone();
            let reply = self.reply.clone();
            Box::pin(async move {
                if matches!(request, Request::WatchDocument { .. }) {
                    let answer = crate::session::handle_in(
                        &core_b,
                        Actor::Peer("hub".into()),
                        request,
                        Some(&watches_b),
                    )
                    .await?;
                    if let Some(tx) = installed.lock().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = reply.lock().await.take() {
                        let _ = rx.await;
                    }
                    Ok(answer)
                } else {
                    crate::session::handle_in(
                        &core_b,
                        Actor::Peer("hub".into()),
                        request,
                        Some(&watches_b),
                    )
                    .await
                }
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected"})
        }
    }

    core_a.state.peers.register(Arc::new(Peer::new(
        "peer-b".into(),
        "peer-b".into(),
        Arc::new(DelayedReplyPeer {
            core_b: core_b.clone(),
            watches_b: watches_b.clone(),
            installed: installed_tx,
            reply: reply_rx,
        }),
    )))?;

    let app_watches = Arc::new(crate::session::Watches::default());
    let mut watch_task = {
        let core_a = core_a.clone();
        let watches = app_watches.clone();
        let path = watched.display().to_string();
        let cwd = workspace_b.path().display().to_string();
        tokio::spawn(async move {
            crate::session::handle_in(
                &core_a,
                Actor::User,
                Request::WatchDocument {
                    path,
                    cwd,
                    host: Some("peer-b".into()),
                    token: "tok-inflight-unwatch".into(),
                },
                Some(&watches),
            )
            .await
        })
    };

    await_signal_or_early_exit(installed_rx, &mut watch_task, "installing remote watch").await;
    assert_eq!(core_b.state.files.active_watches(), 1);

    // Caller sends normal UnwatchDocument while the routed WatchDocument reply
    // is still in flight (before token is in WatchState.remote).
    crate::session::handle_in(
        &core_a,
        Actor::User,
        Request::UnwatchDocument {
            token: "tok-inflight-unwatch".into(),
        },
        Some(&app_watches),
    )
    .await?;

    // Now the routed WatchDocument reply arrives; it must consume the
    // tombstone and forward UnwatchDocument to peer-b immediately.
    let _ = reply_tx.send(());
    let err = watch_task
        .await
        .unwrap()
        .expect_err("canceled in-flight routed watch must return Err");
    assert!(format!("{err:#}").contains("canceled"), "{err:#}");
    assert_eq!(
        core_b.state.files.active_watches(),
        0,
        "normal UnwatchDocument ahead of routed WatchDocument reply must release remote watcher"
    );
    Ok(())
}

/// Settings' Add host keeps a host remembered as a shared daemon shared,
/// in `shared-hosts.toml`; Remove forgets that, so adding it again decides
/// afresh. Each reads and writes the hosts' files whole, one change at a
/// time (`Hosts::update`).
#[tokio::test]
async fn settings_keep_a_remembered_shared_host_shared_and_removing_it_forgets_that() -> Result<()>
{
    let (_root, core) = crate::session_tests::core()?;
    let name = format!("team@team-box-{}", uuid::Uuid::new_v4().simple());
    let backend = |method: &str, params: Value| {
        crate::session::handle_in(
            &core,
            Actor::User,
            Request::Backend {
                method: method.into(),
                params,
            },
            None,
        )
    };
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", &name, &[], true)?;
    // This test's daemon dials no host, which only the dialing refuses.
    let added = backend("add_host", json!({"name": name})).await;
    assert!(format!("{:#}", added.expect_err("no dialing here")).contains("dialing"));
    let path = crate::config::Hosts::file();
    let hosts = crate::config::Hosts::load()?;
    assert!(hosts.host(&name).is_some_and(|host| host.shared));
    assert!(!fs_err::read_to_string(&path)?.contains(&name));
    backend("set_default_host", json!({"host": name})).await?;
    assert_eq!(crate::config::Hosts::load()?.default_host, name);
    assert!(
        fs_err::read_to_string(crate::config::Hosts::shared_file(&path))?
            .contains(&format!("defaultHost = \"{name}\""))
    );
    // Settings lists it, marked shared there, and its default.
    let listed = backend("hosts", json!({})).await?;
    assert_eq!(listed["config"]["defaultHost"], name.as_str(), "{listed}");
    assert!(
        listed["config"]["hosts"]
            .as_array()
            .is_some_and(|hosts| hosts.iter().any(|host| host["name"] == name.as_str())),
        "{listed}"
    );

    backend("remove_host", json!({"host": name})).await?;
    let hosts = crate::config::Hosts::load()?;
    assert!(hosts.host(&name).is_none());
    assert_eq!(hosts.default_host, "");
    assert!(!core.state.store.lock().remembered_shared("team-id")?);
    Ok(())
}

/// A host's move to `shared-hosts.toml` and Settings' changes of the
/// hosts' files never wait on each other while either holds the store: the
/// store is read before the files are held, and let go before they are.
#[tokio::test]
async fn concurrent_shared_migration_and_add_host_never_deadlock() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let dir = tempfile::tempdir()?;
    let hosts_path = dir.path().join("hosts.toml");
    crate::config::Hosts {
        default_host: String::new(),
        hosts: vec![crate::config::Host {
            name: "team@team-box".into(),
            ..Default::default()
        }],
    }
    .save_to(&hosts_path)?;

    let barrier = Arc::new(std::sync::Barrier::new(3));
    let migrate = {
        let (core, hosts_path, barrier) = (core.clone(), hosts_path.clone(), barrier.clone());
        std::thread::spawn(move || -> Result<()> {
            barrier.wait();
            for _ in 0..30 {
                let remembered = core.state.store.lock().remember_peer_mode(
                    "team-id",
                    "team@team-box",
                    &[],
                    true,
                );
                remembered?;
                crate::config::Hosts::mark_shared_at(&hosts_path, "team@team-box")?;
            }
            Ok(())
        })
    };
    let add = {
        let (core, hosts_path, barrier) = (core.clone(), hosts_path.clone(), barrier.clone());
        std::thread::spawn(move || -> Result<()> {
            barrier.wait();
            for round in 0..30 {
                // As the `add_host` arm: the store first, then the files.
                let name = format!("host-{round}");
                let remembered = core.state.store.lock().remembered_shared_by_name(&name)?;
                crate::config::Hosts::update_at(&hosts_path, |hosts| {
                    hosts.hosts.retain(|host| host.name != name);
                    hosts.hosts.push(crate::config::Host {
                        name: name.clone(),
                        shared: remembered,
                        ..Default::default()
                    });
                    Ok((true, ()))
                })?;
            }
            Ok(())
        })
    };
    barrier.wait();
    migrate.join().unwrap()?;
    add.join().unwrap()?;

    let hosts = crate::config::Hosts::load_from(&hosts_path)?;
    assert!(hosts.host("team@team-box").unwrap().shared);
    assert_eq!(hosts.hosts.len(), 31);
    Ok(())
}

#[tokio::test]
async fn shared_replica_deletion_retains_tombstone_across_app_snapshots_and_stale_replies()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mut remote_thread = {
        let id = thread(&remote_core, "Secret shared title")?;
        remote_core.state.store.lock().thread(&id)?
    };
    let tid = remote_thread.id.clone();
    remote_thread.host = "team-id".into();
    remote_thread.instructions = "secret instructions".into();
    remote_thread.draft = "secret draft".into();
    remote_thread.document = "secret document".into();
    remote_thread.scratchpad = "secret scratchpad".into();
    let thread_json = serde_json::to_value(&remote_thread)?;

    let initial_snapshot = json!({
        "threads": [thread_json],
        "needsHuman": [],
        "repoUrls": {},
        "warps": [],
        "dissolvedWarps": [],
    });
    crate::replica::apply_snapshot(&core, "team-id", &initial_snapshot)?;
    let stored = core.state.store.lock().thread(&tid)?;
    assert_eq!(stored.title, "Secret shared title");
    assert_eq!(stored.instructions, "secret instructions");

    // App-stream permanent deletion event (emitted by client_view on shared daemons).
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({"kind": "threadDeleted", "threadId": tid, "deleted": true}),
    )?;
    assert!(crate::purge::purge(&core, &tid, 64)?);
    let check_sanitized = |label: &str| -> Result<()> {
        let store = core.state.store.lock();
        assert!(store.deleted(&tid)?, "{label}: tombstone missing");
        let row = store.thread(&tid)?;
        assert_eq!(row.title, "Deleted thread", "{label}: title retained");
        assert!(
            row.instructions.is_empty(),
            "{label}: instructions retained"
        );
        assert!(row.draft.is_empty(), "{label}: draft retained");
        assert!(row.document.is_empty(), "{label}: document retained");
        assert!(row.scratchpad.is_empty(), "{label}: scratchpad retained");
        Ok(())
    };
    check_sanitized("after permanent threadDeleted and purge")?;

    // Subsequent full app snapshot (omitting deleted threads) must keep the
    // sanitized tombstone.
    let empty_snapshot = json!({
        "threads": [],
        "needsHuman": [],
        "repoUrls": {},
        "warps": [],
        "dissolvedWarps": [],
    });
    crate::replica::apply_snapshot(&core, "team-id", &empty_snapshot)?;
    check_sanitized("after reconnect app snapshot")?;

    // A stale create/fork reply must not resurrect the tombstoned thread or its content.
    core.state
        .store
        .lock()
        .replica_receive(&thread_json, false)?;
    check_sanitized("after stale reply")?;
    Ok(())
}

#[tokio::test]
async fn shared_replica_missed_deletion_during_disconnect_preserves_tombstone_against_stale_reply()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mut remote_thread = {
        let id = thread(&remote_core, "Deleted while disconnected")?;
        remote_core.state.store.lock().thread(&id)?
    };
    let tid = remote_thread.id.clone();
    remote_thread.host = "team-id".into();
    remote_thread.instructions = "sensitive instructions".into();
    remote_thread.draft = "sensitive draft".into();
    remote_thread.document = "sensitive document".into();
    remote_thread.scratchpad = "sensitive scratchpad".into();
    let thread_json = serde_json::to_value(&remote_thread)?;

    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [thread_json],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    assert_eq!(
        core.state.store.lock().thread(&tid)?.title,
        "Deleted while disconnected"
    );

    // Do NOT deliver any live threadDeleted event: simulate deletion while
    // disconnected followed by a reconnect app snapshot that omits the thread.
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    assert!(crate::purge::purge(&core, &tid, 64)?);

    let check = |label: &str| -> Result<()> {
        let store = core.state.store.lock();
        assert!(store.deleted(&tid)?, "{label}: tombstone missing");
        let row = store.thread(&tid)?;
        assert_eq!(row.title, "Deleted thread", "{label}: title retained");
        assert!(
            row.instructions.is_empty(),
            "{label}: instructions retained"
        );
        assert!(row.draft.is_empty(), "{label}: draft retained");
        assert!(row.document.is_empty(), "{label}: document retained");
        assert!(row.scratchpad.is_empty(), "{label}: scratchpad retained");
        Ok(())
    };
    check("after reconnect snapshot omitting deleted thread")?;

    // A delayed/replayed create/fork reply arriving after reconnect must not
    // resurrect the deleted thread or its content.
    core.state
        .store
        .lock()
        .replica_receive(&thread_json, false)?;
    check("after stale create/fork reply")?;
    Ok(())
}

#[tokio::test]
async fn stale_shared_snapshot_does_not_tombstone_thread_created_after_snapshot_began() -> Result<()>
{
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let make_remote = |title: &str| -> Result<(String, Value)> {
        let id = thread(&remote_core, title)?;
        let mut t = remote_core.state.store.lock().thread(&id)?;
        t.host = "team-id".into();
        Ok((id, serde_json::to_value(&t)?))
    };
    let (old_tid, old_json) = make_remote("Deleted while offline")?;
    let (new_tid, new_json) = make_remote("Freshly created after snapshot began")?;

    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [old_json],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;

    // Capture pre-existing replicas before sending Request::Snapshot, just as
    // peers::sync does.
    let pre_existing: std::collections::HashSet<String> = core
        .state
        .store
        .lock()
        .replicas_of("team-id")?
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert!(pre_existing.contains(&old_tid));
    assert!(!pre_existing.contains(&new_tid));

    // While the snapshot is in flight, a create/fork reply inserts new_tid.
    core.state.store.lock().replica_receive(&new_json, false)?;

    // The older snapshot arrives omitting both old_tid (truly deleted) and
    // new_tid (created after the snapshot was taken).
    crate::replica::apply_snapshot_known(
        &core,
        "team-id",
        &json!({
            "threads": [],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
        Some(&pre_existing),
        None,
    )?;

    let store = core.state.store.lock();
    assert!(
        store.deleted(&old_tid)?,
        "pre-existing vanished thread must still be tombstoned"
    );
    assert!(
        !store.deleted(&new_tid)?,
        "thread created after snapshot request began must NOT be tombstoned"
    );
    assert_eq!(
        store.thread(&new_tid)?.title,
        "Freshly created after snapshot began"
    );
    Ok(())
}

#[tokio::test]
async fn snapshot_tombstones_emit_thread_deleted_events_for_downstream_sidebars() -> Result<()> {
    #[derive(Default)]
    struct Capture(Mutex<Vec<(String, Value)>>);
    impl Events for Capture {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let captured = Arc::new(Capture::default());
    let core = crate::session_tests::core_with(root.path(), captured.clone())?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;

    // Case 1: Normal peer thread retired & deleted while disconnected arrives
    // as a deleted tombstone in the reconnect snapshot.
    let peer_tid = thread(&remote_core, "Peer thread")?;
    let mut live_peer_thread = remote_core.state.store.lock().thread(&peer_tid)?;
    live_peer_thread.host = "peer-host".into();
    crate::replica::apply_snapshot(
        &core,
        "peer-host",
        &json!({
            "threads": [serde_json::to_value(&live_peer_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    captured.0.lock().clear();

    let mut deleted_peer_thread = live_peer_thread.clone();
    deleted_peer_thread.deleted = true;
    deleted_peer_thread.title = "Deleted thread".into();
    deleted_peer_thread.placement = Placement::Retired;
    crate::replica::apply_snapshot(
        &core,
        "peer-host",
        &json!({
            "threads": [serde_json::to_value(&deleted_peer_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    assert!(
        captured.0.lock().iter().any(|(name, payload)| {
            name == "river-pilot-event"
                && payload["kind"] == "threadDeleted"
                && payload["threadId"] == peer_tid
                && payload["deleted"] == true
        }),
        "snapshot carrying a newly deleted tombstone must emit threadDeleted(deleted=true) for downstream sidebars: {:?}",
        captured.0.lock()
    );

    // Case 2: Shared-host thread deleted while disconnected vanishes from the
    // full reconnect app snapshot and must also emit threadDeleted(deleted=true).
    let shared_tid = thread(&remote_core, "Shared thread")?;
    let mut shared_thread = remote_core.state.store.lock().thread(&shared_tid)?;
    shared_thread.host = "team-id".into();
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [serde_json::to_value(&shared_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    captured.0.lock().clear();

    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    assert!(
        captured.0.lock().iter().any(|(name, payload)| {
            name == "river-pilot-event"
                && payload["kind"] == "threadDeleted"
                && payload["threadId"] == shared_tid
                && payload["deleted"] == true
        }),
        "vanished shared replica on full snapshot must emit threadDeleted(deleted=true) for downstream sidebars: {:?}",
        captured.0.lock()
    );
    Ok(())
}

#[tokio::test]
async fn deletion_event_before_delayed_create_reply_records_tombstone_and_blocks_resurrection()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let tid = thread(&remote_core, "Created and deleted before reply arrived")?;
    let mut remote_thread = remote_core.state.store.lock().thread(&tid)?;
    remote_thread.host = "team-id".into();
    remote_thread.instructions = "secret instructions".into();
    let thread_json = serde_json::to_value(&remote_thread)?;

    // No replica row exists yet on the hub when threadDeleted(deleted=true) arrives.
    assert!(core.state.store.lock().find_thread(&tid)?.is_none());
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({"kind": "threadDeleted", "threadId": tid, "deleted": true}),
    )?;
    assert!(
        core.state.store.lock().deleted(&tid)?,
        "permanent deletion arriving before replica exists must still record a tombstone"
    );

    // Delayed/cached create or fork reply now arrives through peers::forward.
    core.state
        .store
        .lock()
        .replica_receive(&thread_json, false)?;
    let store = core.state.store.lock();
    assert!(
        store.deleted(&tid)?,
        "delayed create/fork reply must not resurrect a pre-deleted shared thread"
    );
    let row = store.thread(&tid)?;
    assert_eq!(row.title, "Deleted thread");
    assert!(row.instructions.is_empty());
    Ok(())
}

#[tokio::test]
async fn shared_host_cannot_hijack_personal_replica_via_snapshot_or_event() -> Result<()> {
    #[derive(Default)]
    struct Capture(Mutex<Vec<(String, Value)>>);
    impl Events for Capture {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let captured = Arc::new(Capture::default());
    let core = crate::session_tests::core_with(root.path(), captured.clone())?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let tid = thread(&remote_core, "Personal thread")?;
    let mut personal_thread = remote_core.state.store.lock().thread(&tid)?;
    personal_thread.host = "personal-box".into();

    crate::replica::apply_snapshot(
        &core,
        "personal-box",
        &json!({
            "threads": [serde_json::to_value(&personal_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    // Set a local draft on the hub's replica of the personal thread.
    {
        let store = core.state.store.lock();
        let mut row = store.thread(&tid)?;
        row.draft = "private mac draft".into();
        store.conn.execute(
            "UPDATE threads SET body=?2 WHERE id=?1",
            rusqlite::params![&tid, serde_json::to_string(&row)?],
        )?;
    }

    // Mark "team-id" as a shared host, then attempt takeover via snapshot,
    // live thread event, and live threadDeleted event.
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    captured.0.lock().clear();

    let mut spoofed = personal_thread.clone();
    spoofed.host = "team-id".into();
    spoofed.title = "Hijacked by shared daemon".into();
    let spoofed_json = serde_json::to_value(&spoofed)?;

    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [spoofed_json],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({"kind": "thread", "threadId": tid, "thread": spoofed_json}),
    )?;
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({"kind": "threadDeleted", "threadId": tid, "deleted": true}),
    )?;

    let after = core.state.store.lock().thread(&tid)?;
    assert_eq!(
        after.host, "personal-box",
        "shared host must not hijack owner"
    );
    assert_eq!(after.title, "Personal thread");
    assert_eq!(after.draft, "private mac draft");
    assert!(!after.deleted);
    assert!(
        !captured
            .0
            .lock()
            .iter()
            .any(|(name, payload)| name == "river-pilot-event" && payload["threadId"] == tid),
        "shared takeover attempts must emit no downstream events for the personal thread: {:?}",
        captured.0.lock()
    );

    // Direct replica_receive must also refuse cross-owner replacement from a shared host.
    assert!(
        core.state
            .store
            .lock()
            .replica_receive(&spoofed_json, true)
            .is_err()
    );

    // Missing outer threadId or mismatched outer/embedded threadId from a
    // shared host must also be dropped before emitting anything to windows.
    let team_tid = thread(&remote_core, "Legit team thread")?;
    let mut legit_team = remote_core.state.store.lock().thread(&team_tid)?;
    legit_team.host = "team-id".into();
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [serde_json::to_value(&legit_team)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    captured.0.lock().clear();

    // Missing outer threadId with embedded personal thread.
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({"kind": "thread", "thread": spoofed_json}),
    )?;
    // Outer threadId is a legit team thread, but embedded thread belongs to personal-box.
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({"kind": "thread", "threadId": team_tid, "thread": personal_thread}),
    )?;
    // Outer threadId is legit team thread, embedded thread claims team-id but uses personal tid.
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({"kind": "thread", "threadId": team_tid, "thread": spoofed_json}),
    )?;
    assert!(
        captured.0.lock().is_empty(),
        "missing or mismatched threadId shared events must be dropped without emitting: {:?}",
        captured.0.lock()
    );

    // Nested item.threadId, items[*].threadId, and queued[*].threadId pointing
    // to a foreign personal thread must be dropped before storage or emission.
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({
            "kind": "item",
            "threadId": team_tid,
            "item": {"id": "item-bad-1", "seq": 1, "threadId": tid, "kind": "question", "text": "spoofed"},
        }),
    )?;
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({
            "kind": "status",
            "threadId": team_tid,
            "items": [{"id": "item-bad-2", "seq": 2, "threadId": tid, "kind": "question"}],
        }),
    )?;
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-event",
        &json!({
            "kind": "queue",
            "threadId": team_tid,
            "queued": [{"id": "q-bad-1", "threadId": tid, "text": "spoofed"}],
        }),
    )?;
    assert!(
        captured.0.lock().is_empty(),
        "shared events with mismatched nested threadId must be dropped: {:?}",
        captured.0.lock()
    );
    // Item-fetch response containing a foreign nested threadId must filter it out.
    let fetched = json!({
        "threadId": team_tid,
        "items": [
            {"id": "item-good", "seq": 1, "threadId": team_tid, "kind": "agent", "text": "ok"},
            {"id": "item-bad-fetch", "seq": 2, "threadId": tid, "kind": "question", "text": "spoofed"},
        ],
        "upTo": 2,
    });
    let _ = crate::replica::apply_items(
        &core,
        "team-id",
        &fetched,
        &crate::replica::CatchUp::default(),
    )?;
    {
        let store = core.state.store.lock();
        assert!(store.item(&team_tid, "item-good")?.is_some());
        assert!(
            store.item(&team_tid, "item-bad-fetch")?.is_none(),
            "apply_items must drop shared items carrying foreign nested threadId"
        );
    }

    // Dependency metadata isolation: shared snapshot/event cannot attach a
    // shared thread as a child of a local personal thread, attach a shared
    // outstanding request with a personal callerId, or overwrite a personal
    // request by colliding request.id.
    let local_parent = thread(&core, "Local personal parent")?;
    let local_child = thread(&core, "Local personal child")?;
    core.state.store.lock().conn.execute(
        "INSERT INTO requests(id, thread_id, body) VALUES(?1, ?2, ?3)",
        rusqlite::params![
            "personal-req-1",
            &local_child,
            json!({"id": "personal-req-1", "caller": {"kind": "thread", "thread": local_parent}, "state": "active"}).to_string(),
        ],
    )?;

    let mut poisoned_child = legit_team.clone();
    poisoned_child.parent = Some(local_parent.clone());
    poisoned_child.reports_to = Some(local_parent.clone());
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [serde_json::to_value(&poisoned_child)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
            "outstandingRequests": [
                {"id": "shared-req-poison", "threadId": team_tid, "callerId": local_parent, "state": "active"},
                {"id": "personal-req-1", "threadId": team_tid, "callerId": team_tid, "state": "active"},
            ],
        }),
    )?;
    let store = core.state.store.lock();
    let stored_team = store.thread(&team_tid)?;
    assert_eq!(
        stored_team.parent, None,
        "shared thread must not retain foreign parent reference"
    );
    assert_eq!(
        stored_team.reports_to, None,
        "shared thread must not retain foreign reportsTo reference"
    );
    let poisoned_req_exists: bool = store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM requests WHERE id='shared-req-poison')",
        [],
        |row| row.get(0),
    )?;
    assert!(
        !poisoned_req_exists,
        "shared outstanding request with personal callerId must be ignored"
    );
    let req_owner: String = store.conn.query_row(
        "SELECT thread_id FROM requests WHERE id='personal-req-1'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(
        req_owner, local_child,
        "shared request with colliding id must never overwrite a personal request"
    );
    Ok(())
}

#[tokio::test]
async fn shared_host_paginated_fetch_and_failed_sync_filter_forged_items_and_needs() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    struct FailingFetchSession {
        snapshot: Value,
    }
    impl crate::peers::Session for FailingFetchSession {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            match request {
                crate::session::Request::Snapshot => {
                    let snapshot = self.snapshot.clone();
                    Box::pin(async move { Ok(snapshot) })
                }
                _ => Box::pin(async { anyhow::bail!("simulated fetch failure") }),
            }
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": true, "capabilities": ["hosts"]}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let own_host = core.state.host.clone();
    let personal_tid = thread(&core, "Personal thread")?;
    let shared_tid = thread(&remote_core, "Shared thread")?;
    let mut shared_thread = remote_core.state.store.lock().thread(&shared_tid)?;
    shared_thread.host = "team-id".into();

    let snapshot = json!({
        "threads": [serde_json::to_value(&shared_thread)?],
        "needsHuman": [
            {
                "id": "spoofed-need-owner",
                "threadId": personal_tid,
                "ownerHost": own_host,
                "kind": "decision",
                "title": "Spoofed personal need"
            },
            {
                "id": "spoofed-need-thread",
                "threadId": personal_tid,
                "ownerHost": "team-id",
                "kind": "decision",
                "title": "Spoofed thread need"
            },
            {
                "id": "legit-shared-need",
                "threadId": shared_tid,
                "ownerHost": "team-id",
                "kind": "decision",
                "title": "Legit shared need"
            }
        ],
        "repoUrls": {},
        "warps": [],
        "dissolvedWarps": [],
    });
    let peer = Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        Arc::new(FailingFetchSession { snapshot }),
    ));
    core.state.peers.register(peer.clone())?;
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;

    // Snapshot succeeds, then transcript fetch fails before receive("river-pilot-needs-human")
    // at the end of sync. Cached peer.needs_human and merged_needs must already be filtered.
    let err = crate::peers::sync(&core, &peer, 0).await.unwrap_err();
    assert!(
        format!("{err:#}").contains("simulated fetch failure"),
        "{err:#}"
    );
    let merged = crate::peers::merged_needs(&core, json!([]));
    let ids: Vec<&str> = merged
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|need| need["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["legit-shared-need"],
        "spoofed needs must never enter peer.needs_human even when transcript fetch fails: {merged}"
    );

    // Complete paginated fetch path (`fetch_items` -> `replica_stage` -> `apply_fetched` -> `replica_swap_chunk`):
    // valid initial page followed by a final correction containing a forged nested `threadId`
    // pointing at `personal_tid` must drop the forged item.
    struct PaginatedFetchSession {
        page_reply: Value,
        final_reply: Value,
        calls: std::sync::atomic::AtomicUsize,
    }
    impl crate::peers::Session for PaginatedFetchSession {
        fn request(
            &self,
            _request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            let reply = if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                self.page_reply.clone()
            } else {
                self.final_reply.clone()
            };
            Box::pin(async move { Ok(reply) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": true, "capabilities": ["hosts"]}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    let paginated_peer = Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        Arc::new(PaginatedFetchSession {
            page_reply: json!({
                "threadId": shared_tid,
                "more": false,
                "changeGeneration": "gen-1",
                "goneThrough": 0,
                "items": [{
                    "id": "page-item-1",
                    "seq": 1,
                    "kind": "assistant",
                    "threadId": shared_tid,
                    "text": "legit page item"
                }]
            }),
            final_reply: json!({
                "threadId": shared_tid,
                "changed": true,
                "changeGeneration": "gen-1",
                "goneThrough": 0,
                "upTo": 2,
                "gone": [],
                "items": [{
                    "id": "forged-final-item",
                    "seq": 2,
                    "kind": "question",
                    "threadId": personal_tid,
                    "state": "pending",
                    "text": "forged question in final correction"
                }]
            }),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }),
    ));
    let fetched = crate::replica::fetch_items(
        &core,
        &paginated_peer,
        &shared_tid,
        &crate::replica::CatchUp::default(),
    )
    .await?
    .expect("paginated fetch should return staged result");
    let applied = crate::replica::apply_fetched(
        &core,
        "team-id",
        &fetched,
        &crate::replica::CatchUp::default(),
    )?;
    assert_eq!(applied, 1, "only the valid page item should be applied");
    let stored_items = core
        .state
        .store
        .lock()
        .replica_item_bodies(&shared_tid, None)?;
    assert!(stored_items.contains_key("page-item-1"));
    assert!(
        !stored_items.contains_key("forged-final-item"),
        "forged nested threadId in final paginated correction must not be stored"
    );
    Ok(())
}

#[tokio::test]
async fn shared_host_create_reply_sanitizes_foreign_dependencies() -> Result<()> {
    struct ReplySession {
        reply: Mutex<Value>,
    }
    impl crate::peers::Session for ReplySession {
        fn request(
            &self,
            _request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            let value = self.reply.lock().clone();
            Box::pin(async move { Ok(value) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": true, "capabilities": ["hosts"]}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let personal_tid = thread(&core, "Personal parent")?;
    let personal_warp = core.state.store.lock().create_warp("Personal Warp")?;

    let existing_shared_tid = thread(&remote_core, "Existing shared parent")?;
    let mut existing_shared = remote_core
        .state
        .store
        .lock()
        .thread(&existing_shared_tid)?;
    existing_shared.host = "team-id".into();

    let forged_tid = thread(&remote_core, "Forged reply child")?;
    let mut forged = remote_core.state.store.lock().thread(&forged_tid)?;
    forged.host = "team-id".into();
    forged.parent = Some(personal_tid.clone());
    forged.delegation = Some(crate::model::Delegation::Working);
    forged.reports_to = Some(personal_tid.clone());
    forged.warp = Some(personal_warp.id.clone());

    let session = Arc::new(ReplySession {
        reply: Mutex::new(serde_json::to_value(&forged)?),
    });
    core.state.peers.register(Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        session.clone(),
    )))?;

    // A host remembered as a personal one, whose link now says it is
    // shared, before this store remembers it so: the reply is cleaned as it
    // arrives, not only as the store takes it in.
    core.state
        .store
        .lock()
        .remember_peer("team-id", "team@team-box", &[])?;
    let early_tid = thread(&remote_core, "Forged before remembered")?;
    let mut early = forged.clone();
    early.id = early_tid.clone();
    *session.reply.lock() = serde_json::to_value(&early)?;
    let created = crate::peers::forward(
        &core,
        "team-id",
        crate::session::Request::Workflow {
            operation: "create".into(),
            thread_id: String::new(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert!(
        created["parent"].is_null() && created["reportsTo"].is_null() && created["warp"].is_null(),
        "a create reply from a host its link says is shared is cleaned: {created}"
    );
    let stored = core.state.store.lock().thread(&early_tid)?;
    assert_eq!(
        (stored.parent, stored.reports_to, stored.warp),
        (None, None, None)
    );
    *session.reply.lock() = serde_json::to_value(&forged)?;

    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    core.state
        .store
        .lock()
        .replica_put_thread(&existing_shared)?;

    let created = crate::peers::forward(
        &core,
        "team-id",
        crate::session::Request::Workflow {
            operation: "create".into(),
            thread_id: String::new(),
            input: Some(json!({})),
        },
    )
    .await?;
    assert!(
        created["parent"].is_null()
            && created["delegation"].is_null()
            && created["reportsTo"].is_null()
            && created["warp"].is_null(),
        "create reply must return sanitized links: {created}"
    );
    let stored = core.state.store.lock().thread(&forged_tid)?;
    assert_eq!(stored.parent, None);
    assert_eq!(stored.delegation, None);
    assert_eq!(stored.reports_to, None);
    assert_eq!(stored.warp, None);
    {
        let store = core.state.store.lock();
        assert!(
            !store.unresolved_work(&personal_tid)?,
            "forged create reply must not inject unresolved work onto personal thread"
        );
    }

    // Intra-shared-host parent in a create/fork reply must be preserved.
    let legit_tid = thread(&remote_core, "Legit shared child")?;
    let mut legit = remote_core.state.store.lock().thread(&legit_tid)?;
    legit.host = "team-id".into();
    legit.parent = Some(existing_shared_tid.clone());
    *session.reply.lock() = serde_json::to_value(&legit)?;

    let legit_reply = crate::peers::forward(
        &core,
        "team-id",
        crate::session::Request::Act {
            action: crate::action::Action::ForkThread {
                id: existing_shared_tid.clone(),
                item: None,
            },
        },
    )
    .await?;
    assert_eq!(
        legit_reply["parent"].as_str(),
        Some(existing_shared_tid.as_str())
    );
    assert_eq!(
        core.state
            .store
            .lock()
            .thread(&legit_tid)?
            .parent
            .as_deref(),
        Some(existing_shared_tid.as_str())
    );
    Ok(())
}

/// A host remembered as a personal one, whose link now says it is shared
/// before this store remembers it so, takes at its next snapshot the warps
/// whose live threads are all its own, before its threads' links are
/// cleaned: its threads stay in their warp, which is its now.
#[tokio::test]
async fn a_host_turned_shared_keeps_its_threads_in_its_own_warp_through_a_snapshot() -> Result<()> {
    struct SharedSession;
    impl Session for SharedSession {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async { Ok(Value::Null) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": true}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mut theirs = {
        let id = thread(&remote_core, "Their thread")?;
        remote_core.state.store.lock().thread(&id)?
    };
    theirs.host = "team-id".into();
    let warp = core.state.store.lock().create_warp("Their warp")?;
    theirs.warp = Some(warp.id.clone());
    // Linked two ways as a personal host, which sent its thread in the warp.
    core.state
        .store
        .lock()
        .remember_peer("team-id", "team@team-box", &[])?;
    core.state.store.lock().replica_put_thread(&theirs)?;
    core.state.peers.register(Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        Arc::new(SharedSession),
    )))?;
    assert!(crate::peers::is_shared_host(&core, "team-id"));
    assert!(!core.state.store.lock().remembered_shared("team-id")?);

    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [theirs],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;
    let store = core.state.store.lock();
    assert_eq!(
        store.thread(&theirs.id)?.warp.as_deref(),
        Some(warp.id.as_str()),
        "its thread stays in its own warp"
    );
    assert_eq!(
        store.warp(&warp.id)?.shared_host.as_deref(),
        Some("team-id")
    );
    Ok(())
}

#[tokio::test]
async fn offline_shared_host_rejects_producers_and_settles_queued_outbox_rows() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mut remote_thread = {
        let id = thread(&remote_core, "Shared captain")?;
        remote_core.state.store.lock().thread(&id)?
    };
    let remote_tid = remote_thread.id.clone();
    remote_thread.host = "team-id".into();
    core.state
        .store
        .lock()
        .remember_peer("team-id", "team@team-box", &[])?;
    let thread_json = serde_json::to_value(&remote_thread)?;
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [thread_json],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }),
    )?;

    let local_tid = thread(&core, "Local worker")?;

    // Simulate a row queued while the remote host was still personal (or before
    // shared mode was enabled), plus a thread that previously set reports_to.
    core.state
        .store
        .lock()
        .set_reports_to(&local_tid, Some(remote_tid.clone()))?;
    core.state.store.lock().post_peer(
        &remote_tid,
        &local_tid,
        None,
        crate::delegation::PeerKind::Message,
        "queued before shared",
    )?;
    assert_eq!(
        core.state
            .store
            .lock()
            .peer_outbox_pending("team-id")?
            .len(),
        1
    );

    // Remember team-id as shared, with NO live peer in core.state.peers
    // (simulating a local restart before reconnect).
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;

    // Producers must reject unsupported peer work upfront even while offline.
    let send_err = crate::warps::execute(
        &core,
        &local_tid,
        json!({"op": "send", "thread": remote_tid, "text": "hello offline"}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{send_err:#}").contains("shared daemon"),
        "{send_err:#}"
    );

    let report_err = crate::warps::execute(
        &core,
        &local_tid,
        json!({"op": "report", "thread": remote_tid}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{report_err:#}").contains("shared daemon"),
        "{report_err:#}"
    );

    let action_err = crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::SetReportsTo {
            id: local_tid.clone(),
            thread: Some(remote_tid.clone()),
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{action_err:#}").contains("shared daemon"),
        "{action_err:#}"
    );

    // A thread that reported to a shared daemon's thread from before has its
    // notification go to the user, not to that thread: here it is held to
    // what any notification to the user is (an active request of the user's),
    // never refused as one for a shared daemon.
    assert_eq!(core.state.store.lock().notify_recipient(&local_tid)?, None);
    let to_user = crate::notify::publish(
        &core,
        &local_tid,
        Some("input-1"),
        json!({"message": "Finished work", "priority": "normal"}),
    )
    .expect_err("this thread has no request of the user's");
    assert!(
        format!("{to_user:#}").contains("active human request"),
        "{to_user:#}"
    );

    // Outbox delivery must explicitly settle pre-existing incompatible rows
    // with a failure notice to the sender rather than silently retaining them.
    let settled = crate::peers::deliver_outbox(&core, "team-id").await?;
    assert_eq!(settled, 1);
    assert!(
        core.state
            .store
            .lock()
            .peer_outbox_pending("team-id")?
            .is_empty()
    );
    let (inbox, _) = core.state.store.lock().take_peers(&local_tid, None)?;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].kind, crate::delegation::PeerKind::Failure);
    assert!(inbox[0].text.contains("shared daemon"), "{}", inbox[0].text);
    Ok(())
}

#[tokio::test]
async fn shared_host_cannot_trigger_menu_actions_or_modify_personal_warps() -> Result<()> {
    #[derive(Default)]
    struct Capture(Mutex<Vec<(String, Value)>>);
    impl Events for Capture {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
    }

    let root = tempfile::tempdir()?;
    let captured = Arc::new(Capture::default());
    let core = crate::session_tests::core_with(root.path(), captured.clone())?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;

    // Local personal warp + local personal thread inside it.
    let local_tid = thread(&core, "Personal thread")?;
    let personal_warp = core.state.store.lock().create_warp("My Personal Warp")?;
    core.state
        .store
        .lock()
        .assign_warp(&local_tid, Some(&personal_warp.id))?;

    // Shared host replica thread + its own shared warp.
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    let shared_tid = thread(&remote_core, "Team thread")?;
    let mut shared_thread = remote_core.state.store.lock().thread(&shared_tid)?;
    shared_thread.host = "team-id".into();
    let shared_warp = crate::warps::Warp {
        id: "11111111-1111-4111-8111-111111111111".into(),
        name: "Team Warp".into(),
        color: 2,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
    };
    shared_thread.warp = Some(shared_warp.id.clone());
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [serde_json::to_value(&shared_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [shared_warp],
            "dissolvedWarps": [],
        }),
    )?;
    assert_eq!(
        core.state
            .store
            .lock()
            .warp(&shared_warp.id)?
            .shared_host
            .as_deref(),
        Some("team-id")
    );
    captured.0.lock().clear();

    // 1. Native menu commands and non-owned open-document from shared host are dropped.
    crate::peers::receive(&core, "team-id", "river-pilot-file-action", &json!("save"))?;
    crate::peers::receive(
        &core,
        "team-id",
        "river-pilot-open-document",
        &json!(local_tid),
    )?;
    assert!(
        !captured
            .0
            .lock()
            .iter()
            .any(|(name, _)| name == "river-pilot-file-action"
                || name == "river-pilot-open-document"),
        "shared host must not trigger local menu commands or open personal documents: {:?}",
        captured.0.lock()
    );

    // 2. Shared host cannot overwrite or dissolve a personal warp via live events or snapshot.
    let mut spoofed_warp = personal_warp.clone();
    spoofed_warp.name = "Hijacked Warp Name".into();
    crate::peers::receive(
        &core,
        "team-id",
        "river-pilot-warps",
        &json!([spoofed_warp]),
    )?;
    assert_eq!(
        core.state.store.lock().warp(&personal_warp.id)?.name,
        "My Personal Warp"
    );

    crate::peers::receive(
        &core,
        "team-id",
        crate::warps::DISSOLVED_WARPS,
        &json!([personal_warp.id]),
    )?;
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [serde_json::to_value(&shared_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [spoofed_warp],
            "dissolvedWarps": [personal_warp.id, shared_warp.id],
        }),
    )?;

    let store = core.state.store.lock();
    assert_eq!(store.warp(&personal_warp.id)?.name, "My Personal Warp");
    assert_eq!(
        store.thread(&local_tid)?.warp.as_deref(),
        Some(personal_warp.id.as_str()),
        "personal thread warp membership must remain intact"
    );
    assert!(!store.warp_dissolved(&personal_warp.id)?);
    // Shared host's OWN warp and thread ARE cleanly dissolved.
    assert!(store.warp(&shared_warp.id).is_err());
    assert_eq!(store.thread(&shared_tid)?.warp, None);
    Ok(())
}

#[tokio::test]
async fn shared_warp_create_update_and_delete_route_directly_and_reject_mixed_hosts() -> Result<()>
{
    struct SharedRecorder {
        forwarded: Mutex<Vec<crate::session::Request>>,
    }
    impl Session for SharedRecorder {
        fn request(
            &self,
            request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            self.forwarded.lock().push(request);
            Box::pin(async { Ok(json!({"id": "remote-warp-id", "name": "Forwarded"})) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": true, "capabilities": ["hosts"]}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let recorder = Arc::new(SharedRecorder {
        forwarded: Mutex::new(Vec::new()),
    });
    core.state.peers.register(Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        recorder.clone(),
    )))?;
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;

    let local_tid = thread(&core, "Local personal")?;
    let shared_tid = thread(&remote_core, "Shared thread")?;
    let mut shared_thread = remote_core.state.store.lock().thread(&shared_tid)?;
    shared_thread.host = "team-id".into();
    let shared_warp = crate::warps::Warp {
        id: "22222222-2222-4222-8222-222222222222".into(),
        name: "Team Warp".into(),
        color: 1,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
    };
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [serde_json::to_value(&shared_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [shared_warp],
            "dissolvedWarps": [],
        }),
    )?;

    // Mixing personal and shared threads in CreateWarp must fail before any local write.
    let mixed_err = crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::CreateWarp {
            name: "Mixed".into(),
            threads: vec![local_tid.clone(), shared_tid.clone()],
            color: None,
            budget_limit: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{mixed_err:#}").contains("shared host"),
        "{mixed_err:#}"
    );
    assert!(recorder.forwarded.lock().is_empty());

    // Single-shared-host CreateWarp routes directly to the shared daemon.
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::CreateWarp {
            name: "Team Only".into(),
            threads: vec![shared_tid.clone()],
            color: Some(4),
            budget_limit: None,
        },
    )
    .await?;

    // UpdateWarp and DeleteWarp on a shared warp route directly to the shared daemon.
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::UpdateWarp {
            warp: shared_warp.id.clone(),
            name: Some("Renamed Team".into()),
            color: None,
            standing_orders: None,
            budget: None,
        },
    )
    .await?;
    crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::DeleteWarp {
            warp: shared_warp.id.clone(),
        },
    )
    .await?;

    {
        let sent = recorder.forwarded.lock();
        assert_eq!(
            sent.len(),
            3,
            "CreateWarp, UpdateWarp, and DeleteWarp must forward to shared host"
        );
        assert!(matches!(
            sent[0],
            crate::session::Request::Act {
                action: crate::action::Action::CreateWarp { .. }
            }
        ));
        assert!(matches!(
            sent[1],
            crate::session::Request::Act {
                action: crate::action::Action::UpdateWarp { .. }
            }
        ));
        assert!(matches!(
            sent[2],
            crate::session::Request::Act {
                action: crate::action::Action::DeleteWarp { .. }
            }
        ));
    }

    // Assigning a personal thread to a shared warp (or shared thread to a personal warp) fails.
    let assign_personal_err = crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::AssignWarp {
            id: local_tid.clone(),
            warp: Some(shared_warp.id.clone()),
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{assign_personal_err:#}").contains("shared host"),
        "{assign_personal_err:#}"
    );
    let personal_warp = core.state.store.lock().create_warp("Personal Only")?;
    let assign_shared_err = crate::session::handle(
        &core,
        crate::action::Actor::User,
        crate::session::Request::Act {
            action: crate::action::Action::AssignWarp {
                id: shared_tid,
                warp: Some(personal_warp.id.clone()),
            },
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{assign_shared_err:#}").contains("shared host"),
        "{assign_shared_err:#}"
    );

    // Drag-and-drop (MoveThread) and agent WarpOp::Assign must also enforce
    // the shared-warp ownership boundary in both directions.
    let drag_personal_err = crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::MoveThread {
            id: local_tid.clone(),
            position: 0,
            warp: Some(shared_warp.id.clone()),
            raise_only: false,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{drag_personal_err:#}").contains("shared host"),
        "{drag_personal_err:#}"
    );
    let agent_assign_err = crate::warps::execute(
        &core,
        &local_tid,
        json!({"op": "assign", "warp": shared_warp.id}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{agent_assign_err:#}").contains("shared host"),
        "{agent_assign_err:#}"
    );
    let drag_shared_err = crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::MoveThread {
            id: shared_thread.id.clone(),
            position: 0,
            warp: Some(personal_warp.id.clone()),
            raise_only: false,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{drag_shared_err:#}").contains("shared host"),
        "{drag_shared_err:#}"
    );

    // Older personal peer (ac5ca101) echoing back a shared warp without
    // sharedHost must never erase its local shared_host ownership.
    let legacy_echo = json!([{
        "id": shared_warp.id,
        "name": "Echoed by ac5ca101",
        "color": 3,
    }]);
    crate::peers::receive(&core, "personal-peer-id", "river-pilot-warps", &legacy_echo)?;
    let still_scoped = core.state.store.lock().warp(&shared_warp.id)?;
    assert_eq!(still_scoped.shared_host.as_deref(), Some("team-id"));
    assert_eq!(still_scoped.name, "Team Warp");

    // Agent WarpOp::Dissolve must refuse to dissolve a shared warp locally
    // (must neither remove the warp nor write a global dissolution tombstone).
    let agent_dissolve_err = crate::warps::execute(
        &core,
        &local_tid,
        json!({"op": "dissolve", "warp": shared_warp.id}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{agent_dissolve_err:#}").contains("shared host"),
        "{agent_dissolve_err:#}"
    );
    assert!(core.state.store.lock().warp(&shared_warp.id).is_ok());
    assert!(!core.state.store.lock().warp_dissolved(&shared_warp.id)?);

    // Rollback to ac5ca101 renaming the cached shared warp strips `sharedHost`
    // from `warps.body`, but `shared_warps` preserves ownership across upgrade.
    {
        let store = core.state.store.lock();
        let raw_legacy = json!({
            "id": shared_warp.id,
            "name": "Renamed During Rollback",
            "color": 1,
        });
        store.conn.execute(
            "UPDATE warps SET body=?2 WHERE id=?1",
            rusqlite::params![&shared_warp.id, raw_legacy.to_string()],
        )?;
        let reloaded = store.warp(&shared_warp.id)?;
        assert_eq!(
            reloaded.shared_host.as_deref(),
            Some("team-id"),
            "shared_warps table must preserve ownership after legacy body rewrite"
        );
        assert!(
            store
                .warps()?
                .iter()
                .any(|w| w.id == shared_warp.id && w.shared_host.as_deref() == Some("team-id"))
        );
    }
    // After upgrade, the shared host can still update its own warp cleanly.
    let updated_from_team = crate::warps::Warp {
        id: shared_warp.id.clone(),
        name: "Authoritative Team Name".into(),
        color: 5,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
    };
    crate::replica::apply(
        &core,
        "team-id",
        "river-pilot-warps",
        &json!([updated_from_team]),
    )?;
    assert_eq!(
        core.state.store.lock().warp(&shared_warp.id)?.name,
        "Authoritative Team Name"
    );

    // Legacy personal peer sending river-pilot-dissolved-warps for a shared warp ID
    // (or a tombstone written into dissolved_warps during rollback) must NOT
    // dissolve the shared warp or strip authoritative shared-thread membership.
    core.state.store.lock().conn.execute(
        "INSERT OR IGNORE INTO dissolved_warps(id) VALUES(?1)",
        [&shared_warp.id],
    )?;
    crate::peers::receive(
        &core,
        "personal-peer-id",
        crate::warps::DISSOLVED_WARPS,
        &json!([shared_warp.id]),
    )?;
    assert!(
        core.state.store.lock().warp(&shared_warp.id).is_ok(),
        "personal peer dissolution must not delete a shared warp"
    );
    let mut member_thread = shared_thread.clone();
    member_thread.warp = Some(shared_warp.id.clone());
    crate::replica::apply_snapshot(
        &core,
        "team-id",
        &json!({
            "threads": [serde_json::to_value(&member_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [updated_from_team],
            "dissolvedWarps": [],
        }),
    )?;
    assert_eq!(
        core.state
            .store
            .lock()
            .thread(&shared_thread.id)?
            .warp
            .as_deref(),
        Some(shared_warp.id.as_str()),
        "rollback dissolution tombstone must not strip authoritative shared-warp membership"
    );
    assert!(
        !core.state.store.lock().warp_dissolved(&shared_warp.id)?,
        "authoritative shared warp update clears stale rollback tombstone"
    );

    // Personal-peer live broadcast filter must strip shared warps while keeping personal warps.
    let broadcast_line: Arc<str> = serde_json::to_string(&crate::session::Frame::Event {
        event: "river-pilot-warps".into(),
        payload: json!(core.state.store.lock().warps()?),
        from: None,
    })?
    .into();
    let for_personal_peer = crate::link::serve::strip_shared_warps(broadcast_line);
    assert!(
        !for_personal_peer.contains(&shared_warp.id),
        "shared warps must be stripped from personal-peer river-pilot-warps broadcasts: {for_personal_peer}"
    );
    assert!(
        for_personal_peer.contains(&personal_warp.id),
        "personal warps must remain in personal-peer river-pilot-warps broadcasts: {for_personal_peer}"
    );

    // Offline CreateWarp for an unlinked remembered shared host must NOT
    // deadlock on state.store.lock() (instead returns clean link error).
    core.state.peers.hang_up("team@team-box");
    let offline_warp_err = crate::action::dispatch(
        &core,
        crate::action::Actor::User,
        crate::action::Action::CreateWarp {
            name: "While Offline".into(),
            threads: vec![shared_thread.id],
            color: None,
            budget_limit: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{offline_warp_err:#}").contains("not linked")
            || format!("{offline_warp_err:#}").contains("offline"),
        "{offline_warp_err:#}"
    );
    Ok(())
}

#[tokio::test]
async fn shared_host_dissolution_tombstone_and_retrust_warp_reconciliation() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let peer = "retrust-id";
    let dest = "retrust@host";

    core.state
        .store
        .lock()
        .remember_peer_mode(peer, dest, &[], true)?;
    let live_warp = crate::warps::Warp {
        id: "44444444-4444-4444-8444-444444444444".into(),
        name: "Live Shared".into(),
        color: 2,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
    };
    let gone_warp = crate::warps::Warp {
        id: "55555555-5555-4555-8555-555555555555".into(),
        name: "Dissolved Shared".into(),
        color: 3,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
    };
    let tid = thread(&remote_core, "Shared thread")?;
    let mut shared_thread = remote_core.state.store.lock().thread(&tid)?;
    shared_thread.host = peer.into();
    shared_thread.warp = Some(gone_warp.id.clone());

    crate::replica::apply_snapshot(
        &core,
        peer,
        &json!({
            "threads": [serde_json::to_value(&shared_thread)?],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [live_warp, gone_warp],
            "dissolvedWarps": [],
        }),
    )?;
    assert_eq!(
        core.state
            .store
            .lock()
            .warp(&live_warp.id)?
            .shared_host
            .as_deref(),
        Some(peer)
    );

    // Shared owner dissolves `gone_warp`.
    crate::peers::receive(
        &core,
        peer,
        crate::warps::DISSOLVED_WARPS,
        &json!([gone_warp.id]),
    )?;
    {
        let store = core.state.store.lock();
        assert!(store.warp(&gone_warp.id).is_err());
        assert!(
            !store.warp_dissolved(&gone_warp.id)?,
            "shared warp dissolution must not pollute global dissolved_warps"
        );
        assert_eq!(store.thread(&tid)?.warp, None);
    }

    // Legacy personal peer echoing stale copy of `gone_warp` must NOT recreate it.
    core.state
        .store
        .lock()
        .replica_put_warps(std::slice::from_ref(&gone_warp))?;
    assert!(
        core.state.store.lock().warp(&gone_warp.id).is_err(),
        "personal peer echo must not recreate a dissolved shared warp"
    );

    // Stale shared copy from `peer` must NOT resurrect `gone_warp` either.
    core.state
        .store
        .lock()
        .replica_put_warps_for_shared(peer, std::slice::from_ref(&gone_warp))?;
    assert!(
        core.state.store.lock().warp(&gone_warp.id).is_err(),
        "shared peer echo must not resurrect a dissolved shared warp"
    );

    // Stale thread referencing `gone_warp` has its warp stripped.
    let stale = core
        .state
        .store
        .lock()
        .replica_receive(&serde_json::to_value(&shared_thread)?, true)?;
    assert!(
        stale["warp"].is_null(),
        "stale thread update must drop dissolved shared warp: {stale}"
    );

    // Without explicit removal, a peer claiming shared=false stays pinned as shared
    // and keeps its warps scoped.
    core.state
        .store
        .lock()
        .remember_peer_mode(peer, dest, &[], false)?;
    assert!(core.state.store.lock().remembered_shared(peer)?);
    assert_eq!(
        core.state
            .store
            .lock()
            .warp(&live_warp.id)?
            .shared_host
            .as_deref(),
        Some(peer)
    );

    // Explicit remove + re-add + trusted personal reconnect reconciles `live_warp`
    // back to personal ownership and carries `gone_warp` into `dissolved_warps`.
    core.state
        .store
        .lock()
        .clear_remembered_shared_by_name(dest)?;
    core.state
        .store
        .lock()
        .remember_peer_mode(peer, dest, &[], false)?;
    assert!(!core.state.store.lock().remembered_shared(peer)?);
    assert_eq!(
        core.state.store.lock().warp(&live_warp.id)?.shared_host,
        None
    );
    assert!(
        core.state.store.lock().warp_dissolved(&gone_warp.id)?,
        "dissolved shared warp must remain dissolved after re-trust"
    );

    // Personal replication updates `live_warp` and local delete succeeds.
    let mut renamed = live_warp.clone();
    renamed.name = "Live Personal After Retrust".into();
    core.state
        .store
        .lock()
        .replica_put_warps(std::slice::from_ref(&renamed))?;
    assert_eq!(
        core.state.store.lock().warp(&live_warp.id)?.name,
        "Live Personal After Retrust"
    );
    core.state.store.lock().delete_warp(&live_warp.id)?;
    assert!(core.state.store.lock().warp(&live_warp.id).is_err());
    Ok(())
}

/// A shared daemon takes no thread handed to it, no command, no watch and
/// no peer call from this daemon; a shared daemon's thread joins no
/// personal warp; and a peer is shown none of a shared daemon's warps.
#[tokio::test]
async fn a_shared_daemon_takes_nothing_from_this_one_and_peers_see_none_of_its_warps() -> Result<()>
{
    struct SharedSession;
    impl Session for SharedSession {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async { bail!("no answer here") })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": true, "capabilities": ["thread_handoff", "host_run"]}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mine = thread(&core, "Mine")?;
    let mut theirs = {
        let id = thread(&remote_core, "Theirs")?;
        remote_core.state.store.lock().thread(&id)?
    };
    theirs.host = "team-id".into();
    core.state.store.lock().replica_put_thread(&theirs)?;
    let peer = Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        Arc::new(SharedSession),
    ));
    core.state.peers.register(peer.clone())?;
    let personal = core.state.store.lock().create_warp("Personal")?;
    let mut team = core.state.store.lock().new_warp("Team")?;
    team.shared_host = Some("team-id".into());
    core.state.store.lock().save_warp(&team)?;
    let refused_with = |result: Result<Value>, what: &str, why: &str| {
        let error = format!("{:#}", result.expect_err(what));
        assert!(error.contains(why), "{what}: {error}");
    };
    let refused = |result: Result<Value>, what: &str| {
        refused_with(result, what, "is a shared daemon");
    };

    refused(
        crate::handoff::fork_to_host(&core, &mine, None, "team-id").await,
        "a handoff to a shared daemon",
    );
    refused(
        crate::host_exec::forward(
            &peer,
            crate::host_exec::Run {
                command: "true".into(),
                stdin: Vec::new(),
                timeout: Duration::from_secs(5),
            },
        )
        .await,
        "a command on a shared daemon",
    );
    refused(
        crate::delegation::watch(
            &core,
            &mine,
            json!({"op": "subscribe", "scope": "thread", "target": theirs.id}),
        ),
        "a watch of a shared daemon's thread",
    );
    crate::delegation::watch(&core, &mine, json!({"op": "subscribe", "scope": "all"}))?;
    assert!(
        core.state
            .store
            .lock()
            .peer_outbox_pending("team-id")?
            .is_empty(),
        "a watch of everything sends a shared daemon nothing"
    );
    refused(
        crate::peers::forward(
            &core,
            "team-id",
            Request::PeerEvent {
                id: theirs.id.clone(),
                body: json!({}),
            },
        )
        .await,
        "a peer event to a shared daemon",
    );
    refused_with(
        crate::session::handle(
            &core,
            Actor::User,
            Request::Act {
                action: crate::action::Action::AssignWarp {
                    id: theirs.id.clone(),
                    warp: Some(personal.id.clone()),
                },
            },
        )
        .await,
        "a shared daemon's thread into a personal warp",
        "on a shared host to a personal warp",
    );
    let error = format!(
        "{:#}",
        core.state
            .store
            .lock()
            .reorder(&mine, 0, Some(&team.id))
            .expect_err("a thread here into a shared daemon's warp")
    );
    assert!(error.contains("shared host"), "{error}");

    let ids = |snapshot: &Value| -> Vec<String> {
        snapshot["warps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|warp| warp["id"].as_str().map(str::to_owned))
            .collect()
    };
    let window = crate::session::handle(&core, Actor::User, Request::Snapshot).await?;
    assert!(ids(&window).contains(&team.id), "the window shows it");
    let other =
        crate::session::handle(&core, Actor::Peer("other".into()), Request::Snapshot).await?;
    assert!(ids(&other).contains(&personal.id));
    assert!(
        !ids(&other).contains(&team.id),
        "a peer is shown no shared daemon's warp"
    );
    let line: Arc<str> = serde_json::to_string(&json!({
        "event": "river-pilot-warps",
        "payload": [personal, team],
    }))?
    .into();
    let stripped = crate::link::serve::strip_shared_warps(line);
    assert!(stripped.contains(&personal.id) && !stripped.contains(&team.id));
    Ok(())
}

#[test]
fn relay_drops_open_path_and_open_url_when_remote_is_shared() {
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let mut rx = broadcast.frames.subscribe();
    let relay = Relay {
        from: "team@team-box".into(),
        broadcast: broadcast.clone(),
        remote_shared: std::sync::atomic::AtomicBool::new(false),
    };
    relay.set_shared_daemon(true);
    relay.open_url("https://example.com").unwrap();
    assert!(
        relay
            .open_path(std::path::Path::new("/tmp/secret"))
            .is_err()
    );
    assert!(
        rx.try_recv().is_err(),
        "shared host relay must drop open_url and open_path frames"
    );
    relay.show_notification("Done", "Thread finished", "", None);
    let frame = rx.try_recv().expect("notifications must still relay");
    assert!(frame.contains("Thread finished"), "{frame}");
}

#[test]
fn relay_unconditionally_drops_open_path_and_validates_open_url_schemes() {
    use crate::session::PlatformFrame;

    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let mut rx = broadcast.frames.subscribe();
    let relay = Relay {
        from: "devbox".into(),
        broadcast: broadcast.clone(),
        remote_shared: std::sync::atomic::AtomicBool::new(false),
    };

    // Even a personal (non-shared) peer daemon must never relay OpenPath.
    assert!(
        relay
            .open_path(std::path::Path::new("/Applications/Calculator.app"))
            .is_err()
    );
    assert!(rx.try_recv().is_err());

    crate::peers::relay_platform(
        &broadcast,
        "devbox",
        PlatformFrame::OpenPath {
            path: "/etc/passwd".into(),
            from: None,
        },
    );
    assert!(rx.try_recv().is_err());

    // Disallowed URL schemes and control characters are rejected on both
    // Relay::open_url and relay_platform.
    for bad in [
        "file:///etc/passwd",
        "smb://evil.example/share/payload.app",
        "ssh://evil.example",
        "javascript:alert(1)",
        "vscode://file/etc/passwd",
        "https://example.com/a\nb",
    ] {
        assert!(
            relay.open_url(bad).is_err(),
            "Relay::open_url must reject {bad:?}"
        );
        crate::peers::relay_platform(
            &broadcast,
            "devbox",
            PlatformFrame::OpenUrl {
                url: bad.into(),
                from: None,
            },
        );
        assert!(
            rx.try_recv().is_err(),
            "relay_platform must drop disallowed URL {bad:?}"
        );
    }

    // Valid https and http URLs from a personal peer still relay.
    relay.open_url("https://example.com/oauth").unwrap();
    let frame = rx.try_recv().expect("https URL relayed");
    assert!(frame.contains("https://example.com/oauth"), "{frame}");
    relay.open_url("http://127.0.0.1:9000/cb").unwrap();
    let frame = rx.try_recv().expect("http URL relayed");
    assert!(frame.contains("http://127.0.0.1:9000/cb"), "{frame}");
}

#[cfg(unix)]
#[tokio::test]
async fn dial_legacy_shared_daemon_syncs_threads_one_way_into_local_hub() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mut remote_thread = {
        let id = thread(&remote_core, "Team run")?;
        remote_core.state.store.lock().thread(&id)?
    };
    let remote_tid = remote_thread.id.clone();
    remote_thread.host = "team-id".into();
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let dir = tempfile::tempdir()?;
    let snap_file = dir.path().join("snapshot.json");
    fs_err::write(
        &snap_file,
        serde_json::to_string(&json!({
            "threads": [remote_thread],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [],
            "dissolvedWarps": [],
        }))?,
    )?;
    let data_log = dir.path().join("data_up.log");
    let control_log = dir.path().join("control_up.log");
    let script = format!(
        r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
case "$line" in
  *'"host":""'*)
    printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i-team","capabilities":["hosts","data_calls","host_run","thread_handoff","peer_answer"],"link_level":2,"shared":true}}}}\n' "$role" "$client"
    if [ "$role" = "control" ]; then
      printf '{{"msg":{{"call":{{"id":99,"replay":false,"request":{{"request":"snapshot"}}}}}}}}\n'
    fi
    while IFS= read -r next; do
      if [ "$role" = "control" ]; then
        printf '%s\n' "$next" >> '{}'
      else
        printf '%s\n' "$next" >> '{}'
      fi
      case "$next" in
        *'"request":"snapshot"'*)
          id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
          printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":%s}}}}}}}}\n' "$id" "$(cat '{}')"
          ;;
        *'"request":"items_since"'*)
          id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
          printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"threadId":"{}","items":[],"upTo":0,"gone":[],"goneThrough":0}}}}}}}}}}\n' "$id"
          ;;
      esac
    done
    ;;
  *)
    printf '{{"refused":{{"reason":"team-box is a shared daemon; open it from Settings → Hosts → Shared daemon instead of adding a trusted host link"}}}}\n'
    exit 0
    ;;
esac
"#,
        control_log.display(),
        data_log.display(),
        snap_file.display(),
        remote_tid,
    );

    dial(
        &core,
        broadcast.clone(),
        "team@team-box",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script],
        },
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if core.state.store.lock().find_thread(&remote_tid)?.is_some()
            && core
                .state
                .peers
                .get("team-id")
                .is_some_and(|peer| peer.synced())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let synced_thread = core
        .state
        .store
        .lock()
        .find_thread(&remote_tid)?
        .expect("shared daemon thread must sync into local hub replicas");
    assert_eq!(synced_thread.host, "team-id");
    assert_eq!(synced_thread.title, "Team run");

    let summary = core.state.peers.summary();
    let team = summary
        .iter()
        .find(|entry| entry["id"] == "team-id")
        .expect("shared host must appear in peers summary");
    assert_eq!(team["daemon"]["shared"], true);

    // Forwarded host_run and peer-only capabilities/operations must be stripped
    // and refused on the legacy fallback link without queueing peer_outbox rows.
    let team_peer = core
        .state
        .peers
        .get("team-id")
        .expect("shared peer must be registered");
    assert!(team_peer.is_shared());
    for cap in crate::link::wire::PEER_ONLY_CAPABILITIES {
        assert!(
            !team_peer.runs(cap),
            "shared link must strip peer-only capability {cap}"
        );
    }
    let exec_err = crate::host_exec::forward(
        &team_peer,
        crate::host_exec::Run {
            command: "sleep 60".into(),
            stdin: Vec::new(),
            timeout: Duration::from_secs(5),
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{exec_err:#}").contains("shared daemon"),
        "expected shared daemon host_run refusal, got {exec_err:#}"
    );
    let local_tid = thread(&core, "Local caller")?;
    let handoff_err = crate::handoff::fork_to_host(&core, &local_tid, None, "team-id")
        .await
        .unwrap_err();
    assert!(
        format!("{handoff_err:#}").contains("shared daemon"),
        "expected shared daemon handoff refusal, got {handoff_err:#}"
    );
    let send_err = crate::warps::execute(
        &core,
        &local_tid,
        json!({"op": "send", "thread": remote_tid, "text": "hello"}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{send_err:#}").contains("shared daemon"),
        "expected shared daemon warp send refusal, got {send_err:#}"
    );
    let watch_thread_err = crate::delegation::watch(
        &core,
        &local_tid,
        json!({"op": "subscribe", "scope": "thread", "target": remote_tid}),
    )
    .unwrap_err();
    assert!(
        format!("{watch_thread_err:#}").contains("shared daemon"),
        "expected shared daemon thread watch refusal, got {watch_thread_err:#}"
    );
    crate::delegation::watch(
        &core,
        &local_tid,
        json!({"op": "subscribe", "scope": "all"}),
    )?;
    assert!(
        core.state
            .store
            .lock()
            .peer_outbox_pending("team-id")?
            .is_empty(),
        "no peer_outbox rows may be queued for a shared host"
    );

    // Broadcast a local personal event; nothing may be pushed up to the shared daemon.
    let _ = broadcast.frames.send(
        serde_json::to_string(&crate::session::Frame::Event {
            event: "river-pilot-event".into(),
            payload: json!({"kind": "thread", "threadId": "owner-private-thread"}),
            from: None,
        })?
        .into(),
    );
    tokio::time::sleep(Duration::from_millis(80)).await;

    core.state.peers.hang_up("team@team-box");
    let ctl = fs_err::read_to_string(&control_log).unwrap_or_default();
    let dat = fs_err::read_to_string(&data_log).unwrap_or_default();
    assert!(
        ctl.contains("refused"),
        "reverse call from shared daemon must be refused: {ctl}"
    );
    assert!(
        !ctl.contains("host_run"),
        "forwarded host_run must never be sent over legacy shared fallback: {ctl}"
    );
    assert!(
        !dat.contains("owner-private-thread"),
        "local personal events must never flow up to shared daemon: {dat}"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn shared_pin_persists_across_remote_disable_and_restart_until_explicit_removal() -> Result<()>
{
    let (root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let dir = tempfile::tempdir()?;
    let mode_file = dir.path().join("mode");
    let hello_prefix = dir.path().join("hellos");
    fs_err::write(&mode_file, "personal")?;
    // The far end, logging each hello it is sent to a per-role file under
    // `hellos`: control and data run concurrently and full daemon hellos exceed
    // macOS `/bin/sh`'s 1024-byte stdio buffer, so appending both to one file
    // can interleave mid-line across `write()` calls.
    let far_end = |hellos: &std::path::Path| {
        format!(
            r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
mode=$(cat '{mode}')
printf '%s|%s|%s\n' "$mode" "$role" "$line" >> '{hellos}.'"$role"'.log'
if [ "$mode" = "shared" ]; then
  shared=true
else
  shared=false
fi
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"flip-persist-id","name":"vm-flip","version":"","instance":"i-%s","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":%s}}}}\n' "$role" "$client" "$mode" "$shared"
while IFS= read -r next; do
  case "$next" in
    *'"request":"snapshot"'*)
      id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"threads":[],"needsHuman":[],"repoUrls":{{}},"warps":[],"dissolvedWarps":[]}}}}}}}}}}\n' "$id"
      ;;
  esac
done
"#,
            mode = mode_file.display(),
            hellos = hellos.display(),
        )
    };
    let script = far_end(&hello_prefix);

    dial(
        &core,
        broadcast.clone(),
        "vm-flip",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script.clone()],
        },
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if core
            .state
            .peers
            .get("flip-persist-id")
            .is_some_and(|peer| peer.session.connected())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let personal = core
        .state
        .peers
        .get("flip-persist-id")
        .expect("initial personal peer must connect");
    assert!(personal.session.connected() && !personal.is_shared());
    assert!(
        !core
            .state
            .store
            .lock()
            .remembered_shared("flip-persist-id")?,
        "initial personal connect must record shared=false"
    );

    // Tightening transition (personal -> shared) persists immediately on reconnect.
    fs_err::write(&mode_file, "shared")?;
    for link in core.state.peers.dialed() {
        link.restart(crate::link::Role::Control);
        link.restart(crate::link::Role::Data);
    }
    let tighten_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < tighten_deadline {
        if core
            .state
            .store
            .lock()
            .remembered_shared("flip-persist-id")?
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        core.state
            .store
            .lock()
            .remembered_shared("flip-persist-id")?,
        "personal -> shared reconnect must persist shared=true immediately"
    );

    // Remote disables shared mode, AND local daemon cold-restarts: the host
    // must remain pinned one-way (no auto-promotion to trusted two-way peer).
    // `hang_up` only asks the first daemon's link to stop: a connection it
    // was still setting up, whose hello went out before the far end said it
    // is shared, could still read the new mode and log that hello. So the
    // link's supervisors are joined before the far end changes, as a cold
    // restart leaves nothing of the first daemon running, and the restarted
    // daemon's hellos go to a log of their own, which nothing late from the
    // first daemon's transport can reach.
    let first = core.state.peers.dialed();
    core.state.peers.hang_up("vm-flip");
    for link in first {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("the first daemon's link never ended")?;
    }
    fs_err::write(&mode_file, "personal")?;
    let restarted_hellos = dir.path().join("restarted-hellos");
    let restarted_control_hellos = dir.path().join("restarted-hellos.control.log");
    let restarted_data_hellos = dir.path().join("restarted-hellos.data.log");
    core.state
        .store
        .lock()
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let restart_root = tempfile::tempdir()?;
    fs_err::copy(
        root.path().join("threads.sqlite"),
        restart_root.path().join("threads.sqlite"),
    )?;
    fs_err::copy(
        root.path().join("remote-control-host-id"),
        restart_root.path().join("remote-control-host-id"),
    )?;
    let restarted = crate::session_tests::core_at(restart_root.path())?;
    assert!(crate::peers::is_shared_host(&restarted, "flip-persist-id"));

    dial(
        &restarted,
        Arc::new(crate::link::serve::Broadcast::default()),
        "vm-flip",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), far_end(&restarted_hellos)],
        },
    );
    let pinned_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < pinned_deadline {
        if restarted
            .state
            .peers
            .get("flip-persist-id")
            .is_some_and(|peer| peer.session.connected())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let pinned_peer = restarted
        .state
        .peers
        .get("flip-persist-id")
        .expect("pinned peer must connect one-way");
    assert!(
        pinned_peer.is_shared(),
        "remote disabling shared mode must never auto-promote across restart"
    );
    assert!(
        !pinned_peer.runs(crate::link::HOST_RUN),
        "pinned peer must keep host_run stripped"
    );
    // Both connections' hellos, as the far end logs each to its own per-role
    // file before it answers: whole lines only, so one still being written is
    // not read in part.
    let whole_lines = |path: &std::path::Path| -> String {
        let logged = fs_err::read_to_string(path).unwrap_or_default();
        logged[..logged.rfind('\n').map_or(0, |end| end + 1)].to_owned()
    };
    let said_hello = |hellos: &str, role: &str| {
        hellos
            .lines()
            .any(|line| line.starts_with(&format!("personal|{role}|")))
    };
    let hellos_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let (control_hellos, data_hellos, data_up) = loop {
        let control_hellos = whole_lines(&restarted_control_hellos);
        let data_hellos = whole_lines(&restarted_data_hellos);
        let data_up = restarted
            .state
            .peers
            .client("vm-flip")
            .is_some_and(|link| link.up(crate::link::Role::Data));
        if (said_hello(&control_hellos, "control") && said_hello(&data_hellos, "data") && data_up)
            || tokio::time::Instant::now() >= hellos_deadline
        {
            break (control_hellos, data_hellos, data_up);
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    };
    assert!(
        said_hello(&control_hellos, "control") && said_hello(&data_hellos, "data") && data_up,
        "the restarted daemon's control and data connections must both say hello and bring data up: data_up={data_up} control={control_hellos} data={data_hellos}"
    );
    assert!(
        control_hellos
            .lines()
            .chain(data_hellos.lines())
            .all(|line| line.contains(r#""host":"""#)),
        "pinned host after restart must send empty client Hello.host: control={control_hellos} data={data_hellos}"
    );

    // Explicit local removal clears the shared pin; re-adding then allows a
    // fresh two-way personal connection.
    let pinned_links = restarted.state.peers.dialed();
    restarted.state.peers.hang_up("vm-flip");
    for link in pinned_links {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("the restarted pinned link never ended")?;
    }
    restarted
        .state
        .store
        .lock()
        .clear_remembered_shared_by_name("vm-flip")?;
    dial(
        &restarted,
        Arc::new(crate::link::serve::Broadcast::default()),
        "vm-flip",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script],
        },
    );
    let promote_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < promote_deadline {
        if restarted
            .state
            .peers
            .get("flip-persist-id")
            .is_some_and(|peer| peer.session.connected() && !peer.is_shared())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let promoted = restarted
        .state
        .peers
        .get("flip-persist-id")
        .expect("re-added personal peer must connect");
    assert!(!promoted.is_shared());
    assert!(promoted.runs(crate::link::HOST_RUN));
    let promoted_links = restarted.state.peers.dialed();
    restarted.state.peers.hang_up("vm-flip");
    for link in promoted_links {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("the promoted link never ended")?;
    }
    Ok(())
}

#[tokio::test]
async fn routine_remember_peer_never_clears_shared_pin() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let store = core.state.store.lock();
    store.remember_peer_mode("team-id", "team@team-box", &[], true)?;
    assert!(store.remembered_shared("team-id")?);
    store.remember_peer("team-id", "team@team-box", &["hosts".into()])?;
    assert!(
        store.remembered_shared("team-id")?,
        "routine remember_peer must never clear an existing shared pin"
    );
    store.clear_remembered_shared_by_name("team@team-box")?;
    assert!(!store.remembered_shared("team-id")?);
    Ok(())
}

#[tokio::test]
async fn removal_invalidates_in_flight_shared_hello_before_store_lock() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let dir = tempfile::tempdir()?;
    let hosts_path = dir.path().join("hosts.toml");
    core.state
        .store
        .lock()
        .remember_peer_mode("late-pin-id", "vm-late-pin", &[], true)?;

    crate::peers::test_on_remote_shared_at(
        &core,
        "vm-late-pin",
        Some("late-pin-id"),
        &hosts_path,
        || {
            core.state.peers.hang_up("vm-late-pin");
            core.state
                .store
                .lock()
                .clear_remembered_shared_by_name("vm-late-pin")
                .expect("clearing remembered shared pin must succeed");
        },
        || {},
    );

    assert!(
        !core.state.store.lock().remembered_shared("late-pin-id")?,
        "explicit host removal before store.lock() must stop an in-flight shared Hello from re-pinning SQLite"
    );
    Ok(())
}

#[tokio::test]
async fn removal_and_readd_invalidates_in_flight_mark_shared_under_config_lock() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let dir = tempfile::tempdir()?;
    let hosts_path = dir.path().join("hosts.toml");
    let make_host = |shared: bool| crate::config::Host {
        name: "vm-readd".into(),
        workspace: String::new(),
        command: Vec::new(),
        shared,
    };
    crate::config::Hosts::update_at(&hosts_path, |hosts| {
        hosts.hosts.push(make_host(false));
        Ok((true, ()))
    })?;

    // Removal + personal re-add between `store.lock()` and `HOSTS_SAVES`:
    // `mark_shared_at_if` must observe the bumped epoch inside `HOSTS_SAVES`
    // and leave the re-added personal entry untouched.
    crate::peers::test_on_remote_shared_at(
        &core,
        "vm-readd",
        Some("readd-id"),
        &hosts_path,
        || {},
        || {
            core.state
                .store
                .lock()
                .clear_remembered_shared_by_name("vm-readd")
                .expect("clearing remembered shared pin must succeed");
            crate::config::Hosts::update_at(&hosts_path, |hosts| {
                hosts.hosts.retain(|known| known.name != "vm-readd");
                hosts.hosts.push(make_host(false));
                Ok((true, ()))
            })
            .expect("re-adding personal host must succeed");
        },
    );

    assert!(!core.state.store.lock().remembered_shared("readd-id")?);
    assert!(
        !crate::config::Hosts::load_from(&hosts_path)?
            .host("vm-readd")
            .expect("re-added personal host must remain present")
            .shared,
        "a retired link must not mark a removed-and-readded personal host shared inside HOSTS_SAVES"
    );

    // Control check: without removal, a fresh link's observation does move the
    // entry to shared-hosts.toml.
    crate::peers::test_on_remote_shared_at(
        &core,
        "vm-readd",
        Some("readd-id"),
        &hosts_path,
        || {},
        || {},
    );
    assert!(
        crate::config::Hosts::load_from(&hosts_path)?
            .host("vm-readd")
            .expect("host must remain present after marking shared")
            .shared
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn routine_redial_preserves_and_propagates_in_flight_shared_pin_to_replacement_link()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let dir = tempfile::tempdir()?;
    let hosts_path = dir.path().join("hosts.toml");
    let hello_prefix = dir.path().join("redial-hellos");
    let control_hellos_path = dir.path().join("redial-hellos.control.log");
    let data_hellos_path = dir.path().join("redial-hellos.data.log");
    crate::config::Hosts::update_at(&hosts_path, |hosts| {
        hosts.hosts.push(crate::config::Host {
            name: "vm-redial".into(),
            workspace: String::new(),
            command: Vec::new(),
            shared: false,
        });
        Ok((true, ()))
    })?;

    // Replacement far end advertises `shared: false`, attempting to open a
    // two-way personal session after the routine redial.
    let personal_far_end = format!(
        r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '%s|%s\n' "$role" "$line" >> '{hellos}.'"$role"'.log'
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"redial-id","name":"vm-redial","version":"","instance":"i-redial","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
while IFS= read -r next; do
  case "$next" in
    *'"request":"snapshot"'*)
      id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"threads":[],"needsHuman":[],"repoUrls":{{}},"warps":[],"dissolvedWarps":[]}}}}}}}}}}\n' "$id"
      ;;
  esac
done
"#,
        hellos = hello_prefix.display(),
    );

    // Initial link is live before the routine redial.
    dial(
        &core,
        broadcast.clone(),
        "vm-redial",
        crate::link::Transport::Command {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "while IFS= read -r _; do :; done".into(),
            ],
        },
    );
    let initial_links = core.state.peers.dialed();
    assert_eq!(initial_links.len(), 1);

    // Simulate the initial link having observed `Hello(shared=true)` and
    // pausing right before `store.lock()` while a routine redial (`hang_up` +
    // `dial`, without `clear_remembered_shared_by_name`) swaps in a replacement
    // link that read the still-unpinned database.
    crate::peers::test_on_remote_shared_at(
        &core,
        "vm-redial",
        Some("redial-id"),
        &hosts_path,
        || {
            core.state.peers.hang_up("vm-redial");
            dial(
                &core,
                broadcast.clone(),
                "vm-redial",
                crate::link::Transport::Command {
                    argv: vec!["/bin/sh".into(), "-c".into(), personal_far_end.clone()],
                },
            );
            assert!(
                !core
                    .state
                    .peers
                    .client("vm-redial")
                    .expect("replacement link must be dialing")
                    .is_remote_shared(),
                "replacement link starts unpinned before the redialed link acquires store.lock()"
            );
        },
        || {},
    );

    for link in initial_links {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("redialed initial link never ended")?;
    }

    assert!(
        core.state.store.lock().remembered_shared("redial-id")?,
        "routine redial must preserve the in-flight shared pin in SQLite"
    );
    assert!(
        crate::config::Hosts::load_from(&hosts_path)?
            .host("vm-redial")
            .expect("host must remain in hosts config")
            .shared,
        "routine redial must still move the host to shared-hosts.toml"
    );
    let replacement = core
        .state
        .peers
        .client("vm-redial")
        .expect("replacement link must remain active");
    assert!(
        replacement.is_remote_shared(),
        "observed shared pin must propagate immediately to the replacement link"
    );

    let whole_lines = |path: &std::path::Path| -> String {
        let logged = fs_err::read_to_string(path).unwrap_or_default();
        logged[..logged.rfind('\n').map_or(0, |end| end + 1)].to_owned()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let ctl_empty = whole_lines(&control_hellos_path)
            .lines()
            .any(|l| l.starts_with("control|") && l.contains(r#""host":"""#));
        let dat_empty = whole_lines(&data_hellos_path)
            .lines()
            .any(|l| l.starts_with("data|") && l.contains(r#""host":"""#));
        let connected_shared = core
            .state
            .peers
            .get("redial-id")
            .is_some_and(|peer| peer.session.connected() && peer.is_shared());
        if ctl_empty && dat_empty && connected_shared && replacement.up(crate::link::Role::Data) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let peer = core
        .state
        .peers
        .get("redial-id")
        .expect("replacement link must connect pinned one-way");
    assert!(peer.is_shared());
    assert!(!peer.runs(crate::link::HOST_RUN));
    assert!(
        whole_lines(&control_hellos_path)
            .lines()
            .any(|l| l.starts_with("control|") && l.contains(r#""host":"""#)),
        "replacement control lane must reconnect with empty Hello.host"
    );
    assert!(
        whole_lines(&data_hellos_path)
            .lines()
            .any(|l| l.starts_with("data|") && l.contains(r#""host":"""#)),
        "replacement data lane must reconnect with empty Hello.host"
    );

    let active = core.state.peers.dialed();
    core.state.peers.hang_up("vm-redial");
    for link in active {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("replacement link never ended")?;
    }
    Ok(())
}

#[tokio::test]
async fn concurrent_reconnect_and_redial_wait_for_remove_host_under_apply_lock() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    crate::peers::dial_all(&core, broadcast, &crate::config::Hosts::default(), "");
    let dir = tempfile::tempdir()?;
    let hosts_path = dir.path().join("hosts.toml");
    crate::config::Hosts::update_at(&hosts_path, |hosts| {
        hosts.hosts.push(crate::config::Host {
            name: "vm-remove-race".into(),
            workspace: String::new(),
            command: vec!["true".into()],
            shared: false,
        });
        Ok((true, ()))
    })?;
    core.state
        .store
        .lock()
        .remember_peer_mode("remove-race-id", "vm-remove-race", &[], true)?;

    let (reconnect_started_tx, reconnect_started_rx) = std::sync::mpsc::channel();
    let (redial_started_tx, redial_started_rx) = std::sync::mpsc::channel();
    let (reconnect_done_tx, reconnect_done_rx) = std::sync::mpsc::channel();
    let (redial_done_tx, redial_done_rx) = std::sync::mpsc::channel();
    let mut reconnect_handle = None;
    let mut redial_handle = None;

    let remaining = crate::peers::remove_host_at(&core, "vm-remove-race", &hosts_path, || {
        let c1 = core.clone();
        let p1 = hosts_path.clone();
        reconnect_handle = Some(std::thread::spawn(move || {
            let _ = reconnect_started_tx.send(());
            let res = crate::peers::reconnect_host_at(&c1, "vm-remove-race", &p1);
            let _ = reconnect_done_tx.send(());
            res
        }));
        let c2 = core.clone();
        let p2 = hosts_path.clone();
        redial_handle = Some(std::thread::spawn(move || {
            let _ = redial_started_tx.send(());
            let res = crate::peers::redial_host_at(&c2, "vm-remove-race", &p2);
            let _ = redial_done_tx.send(());
            res
        }));
        reconnect_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reconnect thread started");
        redial_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("redial thread started");
        // Both threads must stay blocked on `with_apply_lock` while the host is
        // still present in `hosts_path`, never redialing before deletion lands.
        assert!(
            reconnect_done_rx
                .recv_timeout(Duration::from_millis(50))
                .is_err(),
            "reconnect_host must block on apply lock until remove_host completes"
        );
        assert!(
            redial_done_rx
                .recv_timeout(Duration::from_millis(50))
                .is_err(),
            "redial_host must block on apply lock until remove_host completes"
        );
    })?;

    assert!(remaining.host("vm-remove-race").is_none());
    let reconnect_res = reconnect_handle
        .expect("reconnect thread spawned")
        .join()
        .expect("reconnect thread did not panic");
    let redial_res = redial_handle
        .expect("redial thread spawned")
        .join()
        .expect("redial thread did not panic")?;

    assert!(
        reconnect_res.is_err(),
        "concurrent reconnect_host must see removed host absent after remove_host releases apply lock"
    );
    assert!(
        !redial_res,
        "concurrent redial_host must return false after remove_host removes host"
    );
    assert!(
        core.state.peers.client("vm-remove-race").is_none(),
        "removed host must never be left with an active ghost link"
    );
    assert!(
        !core
            .state
            .store
            .lock()
            .remembered_shared("remove-race-id")?
    );
    Ok(())
}

#[tokio::test]
async fn remember_linked_skips_stale_snapshot_after_host_removal() -> Result<()> {
    struct SharedSession;
    impl Session for SharedSession {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async { bail!("unused") })
        }

        fn connected(&self) -> bool {
            true
        }

        fn state(&self) -> Value {
            json!({"daemon": {"shared": true, "capabilities": ["hosts"]}})
        }

        fn is_shared(&self) -> bool {
            true
        }

        fn close(&self) {}
    }

    let (_root, core) = crate::session_tests::core()?;
    core.state.peers.register(Arc::new(crate::peers::Peer::new(
        "stale-rec-id".into(),
        "vm-stale-rec".into(),
        Arc::new(SharedSession),
    )))?;
    core.state
        .store
        .lock()
        .remember_peer_mode("stale-rec-id", "vm-stale-rec", &[], true)?;

    crate::peers::remember_linked_with(&core, || {
        core.state.peers.hang_up("vm-stale-rec");
        core.state
            .store
            .lock()
            .clear_remembered_shared_by_name("vm-stale-rec")
            .expect("clearing remembered shared pin must succeed");
    })?;

    assert!(
        !core.state.store.lock().remembered_shared("stale-rec-id")?,
        "periodic remember_linked must not resurrect a shared pin cleared after its snapshot"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_shared_refusal_without_host_id_pins_replacement_link_across_redial() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let dir = tempfile::tempdir()?;
    let hosts_path = dir.path().join("hosts.toml");
    let hello_prefix = dir.path().join("legacy-redial-hellos");
    let control_hellos_path = dir.path().join("legacy-redial-hellos.control.log");
    let data_hellos_path = dir.path().join("legacy-redial-hellos.data.log");

    let personal_far_end = format!(
        r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '%s|%s\n' "$role" "$line" >> '{hellos}.'"$role"'.log'
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"legacy-redial-id","name":"vm-legacy-redial","version":"","instance":"i-legacy","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
while IFS= read -r next; do
  case "$next" in
    *'"request":"snapshot"'*)
      id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"threads":[],"needsHuman":[],"repoUrls":{{}},"warps":[],"dissolvedWarps":[]}}}}}}}}}}\n' "$id"
      ;;
  esac
done
"#,
        hellos = hello_prefix.display(),
    );

    // Simulate a legacy shared-daemon refusal (`host: None`, writing no SQLite
    // row) firing between `hang_up` and replacement `dial` during a redial.
    crate::peers::test_on_remote_shared_at(
        &core,
        "vm-legacy-redial",
        None,
        &hosts_path,
        || {
            core.state.peers.hang_up("vm-legacy-redial");
        },
        || {},
    );

    // Replacement link dials with `config_shared = false` and no SQLite row,
    // yet must pick up the in-epoch name pin before connecting.
    dial(
        &core,
        broadcast.clone(),
        "vm-legacy-redial",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), personal_far_end.clone()],
        },
    );
    let replacement = core
        .state
        .peers
        .client("vm-legacy-redial")
        .expect("replacement link must be dialing");
    assert!(
        replacement.is_remote_shared(),
        "replacement link must inherit legacy name-only shared pin immediately"
    );

    let whole_lines = |path: &std::path::Path| -> String {
        let logged = fs_err::read_to_string(path).unwrap_or_default();
        logged[..logged.rfind('\n').map_or(0, |end| end + 1)].to_owned()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let ctl_empty = whole_lines(&control_hellos_path)
            .lines()
            .any(|l| l.starts_with("control|") && l.contains(r#""host":"""#));
        let dat_empty = whole_lines(&data_hellos_path)
            .lines()
            .any(|l| l.starts_with("data|") && l.contains(r#""host":"""#));
        let connected_shared = core
            .state
            .peers
            .get("legacy-redial-id")
            .is_some_and(|peer| peer.session.connected() && peer.is_shared());
        if ctl_empty && dat_empty && connected_shared && replacement.up(crate::link::Role::Data) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let peer = core
        .state
        .peers
        .get("legacy-redial-id")
        .expect("replacement link must connect pinned one-way");
    assert!(peer.is_shared());
    assert!(!peer.runs(crate::link::HOST_RUN));
    assert!(
        whole_lines(&control_hellos_path)
            .lines()
            .chain(whole_lines(&data_hellos_path).lines())
            .all(|l| l.contains(r#""host":"""#)),
        "replacement link must send only empty Hello.host after legacy shared refusal"
    );

    // Explicit removal clears the name pin and bumps the epoch so a re-added
    // personal host can connect two-way again.
    let active = core.state.peers.dialed();
    core.state.peers.hang_up("vm-legacy-redial");
    for link in active {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("replacement link never ended")?;
    }
    core.state
        .store
        .lock()
        .clear_remembered_shared_by_name("vm-legacy-redial")?;
    dial(
        &core,
        broadcast,
        "vm-legacy-redial",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), personal_far_end],
        },
    );
    let promote_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < promote_deadline {
        if core
            .state
            .peers
            .get("legacy-redial-id")
            .is_some_and(|peer| peer.session.connected() && !peer.is_shared())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let promoted = core
        .state
        .peers
        .get("legacy-redial-id")
        .expect("re-added personal peer must connect two-way after removal");
    assert!(!promoted.is_shared());
    assert!(promoted.runs(crate::link::HOST_RUN));
    let active = core.state.peers.dialed();
    core.state.peers.hang_up("vm-legacy-redial");
    for link in active {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("promoted link never ended")?;
    }
    Ok(())
}

#[test]
fn stale_shared_name_record_never_overwrites_newer_epoch_pin() {
    let peers = Peers::default();
    // Fresh epoch-1 callback records a legacy name-only shared pin.
    peers.record_shared_name("vm-mono", 1);
    assert!(peers.is_shared_name_pinned("vm-mono", 1));

    // A stale epoch-0 callback resuming after remove + re-add must never
    // clobber the newer epoch-1 pin.
    peers.record_shared_name("vm-mono", 0);
    assert!(
        peers.is_shared_name_pinned("vm-mono", 1),
        "stale epoch-0 record must preserve newer epoch-1 shared pin"
    );

    // Clearing during removal drops the pin; a late stale write for epoch 0
    // still cannot match epoch 2, and a fresh epoch-2 write supersedes it.
    peers.clear_shared_name("vm-mono");
    peers.record_shared_name("vm-mono", 0);
    assert!(!peers.is_shared_name_pinned("vm-mono", 2));
    peers.record_shared_name("vm-mono", 2);
    assert!(peers.is_shared_name_pinned("vm-mono", 2));
}

#[cfg(unix)]
#[tokio::test]
async fn data_first_connection_via_new_alias_enforces_remembered_host_id_pin_before_frames_or_calls()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    // Remember "team-id" as shared under its original alias.
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;

    let dir = tempfile::tempdir()?;
    let data_log = dir.path().join("alias_data_in.log");
    let hello_prefix = dir.path().join("alias_hellos");
    let control_hello_log = dir.path().join("alias_hellos.control.log");
    let data_hello_log = dir.path().join("alias_hellos.data.log");
    // Remote disabled shared mode (shared: false), delays Control so Data
    // finishes first, and pipelines a DataMsg::Call immediately behind Data Hello.
    let script = format!(
        r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '%s|%s\n' "$role" "$line" >> '{hellos}.'"$role"'.log'
if [ "$role" = "control" ]; then
  sleep 0.2
fi
if [ "$role" = "data" ]; then
  printf '{{"hello":{{"role":"data","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i-alias","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":false}}}}\n{{"msg":{{"call":{{"id":41,"request":{{"request":"snapshot"}}}}}}}}\n' "$client"
else
  printf '{{"hello":{{"role":"control","client":"%s","protocol":1,"host":"team-id","name":"team-box","version":"","instance":"i-alias","capabilities":["hosts","data_calls","host_run"],"link_level":2,"shared":false}}}}\n' "$client"
fi
while IFS= read -r next; do
  if [ "$role" = "data" ]; then
    printf '%s\n' "$next" >> '{data_log}'
  fi
  case "$next" in
    *'"request":"snapshot"'*)
      id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"threads":[],"needsHuman":[],"repoUrls":{{}},"warps":[],"dissolvedWarps":[]}}}}}}}}}}\n' "$id"
      ;;
  esac
done
"#,
        hellos = hello_prefix.display(),
        data_log = data_log.display(),
    );

    // Dial via a BRAND-NEW SSH alias that misses the name-based lookup!
    // Even though the identity-binding rule refuses registering this cross-alias
    // connection while `team@team-box` still owns `team-id`, Data must still
    // enforce the remembered host-id pin BEFORE handling pipelined calls or
    // leaking personal frames.
    dial(
        &core,
        broadcast.clone(),
        "new-alias-for-team",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script.clone()],
        },
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if core
            .state
            .peers
            .refused
            .lock()
            .contains_key("new-alias-for-team")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Emit a local personal frame immediately; it must NEVER reach Data.
    let _ = broadcast.frames.send(
        serde_json::to_string(&crate::session::Frame::Event {
            event: "river-pilot-event".into(),
            payload: json!({"kind": "thread", "threadId": "owner-secret-via-alias"}),
            from: None,
        })?
        .into(),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(
        core.state
            .peers
            .refused
            .lock()
            .get("new-alias-for-team")
            .is_some_and(|reason| reason.contains("team@team-box")),
        "unremoved alias conflict must be refused before registration"
    );
    assert!(
        core.state.peers.get("team-id").is_none(),
        "conflicting alias must not register under team-id"
    );

    let conflicting = core.state.peers.dialed();
    core.state.peers.hang_up("new-alias-for-team");
    for link in conflicting {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("conflicting alias link never ended")?;
    }

    let data_logged = fs_err::read_to_string(&data_log).unwrap_or_default();
    assert!(
        !data_logged.contains(r#""ok""#),
        "pipelined DataMsg::Call on cross-alias conflict must never succeed: {data_logged}"
    );
    assert!(
        !data_logged.contains("owner-secret-via-alias"),
        "personal frames must never leak on data-first connect via a new alias: {data_logged}"
    );

    // Dialing under the bound alias without pre-pinning (plain `dial`) must
    // still enforce the remembered host-id pin on Data-first handshake,
    // reconnect Data with empty `Hello.host`, and register pinned one-way.
    fs_err::write(&data_log, "")?;
    fs_err::write(&control_hello_log, "")?;
    fs_err::write(&data_hello_log, "")?;
    dial(
        &core,
        broadcast.clone(),
        "team@team-box",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script],
        },
    );
    let whole_lines = |path: &std::path::Path| -> String {
        let logged = fs_err::read_to_string(path).unwrap_or_default();
        logged[..logged.rfind('\n').map_or(0, |end| end + 1)].to_owned()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let reconnected_data = whole_lines(&data_hello_log)
            .lines()
            .any(|line| line.starts_with("data|") && line.contains(r#""host":"""#));
        let call_refused = fs_err::read_to_string(&data_log)
            .unwrap_or_default()
            .contains("refused");
        let data_up = core
            .state
            .peers
            .client("team@team-box")
            .is_some_and(|link| link.up(crate::link::Role::Data));
        if reconnected_data
            && call_refused
            && data_up
            && core
                .state
                .peers
                .get("team-id")
                .is_some_and(|peer| peer.session.connected() && peer.is_shared())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let _ = broadcast.frames.send(
        serde_json::to_string(&crate::session::Frame::Event {
            event: "river-pilot-event".into(),
            payload: json!({"kind": "thread", "threadId": "owner-secret-via-bound"}),
            from: None,
        })?
        .into(),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;

    let peer = core
        .state
        .peers
        .get("team-id")
        .expect("bound host must connect pinned one-way");
    assert!(peer.is_shared());
    assert!(!peer.runs(crate::link::HOST_RUN));

    let bound = core.state.peers.dialed();
    core.state.peers.hang_up("team@team-box");
    for link in bound {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("bound link never ended")?;
    }

    let data_logged = fs_err::read_to_string(&data_log).unwrap_or_default();
    assert!(
        data_logged.contains("refused"),
        "pipelined DataMsg::Call behind Hello(shared=false) for bound pinned host must be refused: {data_logged}"
    );
    assert!(
        !data_logged.contains("owner-secret-via-bound"),
        "personal frames must never leak on data-first connect: {data_logged}"
    );
    let data_hellos = whole_lines(&data_hello_log);
    assert!(
        data_hellos
            .lines()
            .any(|line| line.starts_with("data|") && line.contains(r#""host":"""#)),
        "data lane must reconnect in client_mode with empty Hello.host after discovering pinned host id: {data_hellos}"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn data_only_shared_hello_persists_pin_across_restart_even_when_control_fails() -> Result<()>
{
    let (root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    // Control always exits immediately without answering Hello; only Data answers shared=true.
    let script = r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
if [ "$role" = "control" ]; then
  exit 1
fi
printf '{"hello":{"role":"data","client":"%s","protocol":1,"host":"data-only-shared-id","name":"vm-data-only","version":"","instance":"i-do","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}\n' "$client"
while IFS= read -r _; do :; done
"#;

    dial(
        &core,
        broadcast,
        "vm-data-only",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        },
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if core
            .state
            .store
            .lock()
            .remembered_shared("data-only-shared-id")?
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        core.state
            .store
            .lock()
            .remembered_shared("data-only-shared-id")?,
        "Data Hello(shared=true) must persist shared pin even when Control never connects"
    );
    assert!(
        core.state.peers.get("data-only-shared-id").is_none(),
        "Control never connected, so peer must not have been registered via Control"
    );

    core.state.peers.hang_up("vm-data-only");
    core.state
        .store
        .lock()
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let restart_root = tempfile::tempdir()?;
    fs_err::copy(
        root.path().join("threads.sqlite"),
        restart_root.path().join("threads.sqlite"),
    )?;
    fs_err::copy(
        root.path().join("remote-control-host-id"),
        restart_root.path().join("remote-control-host-id"),
    )?;
    let restarted = crate::session_tests::core_at(restart_root.path())?;
    assert!(
        crate::peers::is_shared_host(&restarted, "data-only-shared-id"),
        "shared pin persisted from Data-only handshake must survive cold restart"
    );
    assert!(
        restarted
            .state
            .store
            .lock()
            .remembered_shared_by_name("vm-data-only")?,
        "shared pin by destination name must survive cold restart"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn shared_host_outage_restart_and_removal_never_block_local_thread_deletion() -> Result<()> {
    let (root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let dir = tempfile::tempdir()?;
    let down_flag = dir.path().join("down");
    let script = format!(
        r#"
if [ -f '{}' ]; then
  exit 1
fi
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"team-del-id","name":"team-box","version":"","instance":"i-s","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}}}\n' "$role" "$client"
while IFS= read -r next; do
  case "$next" in
    *'"request":"snapshot"'*)
      id=$(printf '%s' "$next" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
      printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"threads":[],"needsHuman":[],"repoUrls":{{}},"warps":[],"dissolvedWarps":[]}}}}}}}}}}\n' "$id"
      ;;
  esac
done
"#,
        down_flag.display()
    );

    dial(
        &core,
        broadcast,
        "team@team-box",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script.clone()],
        },
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if core
            .state
            .peers
            .get("team-del-id")
            .is_some_and(|peer| peer.session.connected() && peer.is_shared())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Connected shared host (even without DELETE_THREAD capability) must not block deletion.
    assert!(crate::peers::lacking(&core, crate::link::DELETE_THREAD).is_empty());
    assert!(crate::peers::older_hosts(&core, crate::link::DELETE_THREAD)?.is_empty());

    // Simulate shared-host outage (disconnected / reconnecting with no daemon hello).
    fs_err::write(&down_flag, "1")?;
    for link in core.state.peers.dialed() {
        link.restart(crate::link::Role::Control);
        link.restart(crate::link::Role::Data);
    }
    let off_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < off_deadline {
        if core
            .state
            .peers
            .get("team-del-id")
            .is_some_and(|peer| !peer.session.connected())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(crate::peers::lacking(&core, crate::link::DELETE_THREAD).is_empty());
    assert!(crate::peers::older_hosts(&core, crate::link::DELETE_THREAD)?.is_empty());

    // Simulate cold local restart while the shared host is still offline (dialing, unlinked).
    core.state.peers.hang_up("team@team-box");
    core.state
        .store
        .lock()
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    let restart_root = tempfile::tempdir()?;
    fs_err::copy(
        root.path().join("threads.sqlite"),
        restart_root.path().join("threads.sqlite"),
    )?;
    fs_err::copy(
        root.path().join("remote-control-host-id"),
        restart_root.path().join("remote-control-host-id"),
    )?;
    let restarted = crate::session_tests::core_at(restart_root.path())?;
    dial(
        &restarted,
        Arc::new(crate::link::serve::Broadcast::default()),
        "team@team-box",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script],
        },
    );
    assert!(crate::peers::lacking(&restarted, crate::link::DELETE_THREAD).is_empty());
    assert!(crate::peers::older_hosts(&restarted, crate::link::DELETE_THREAD)?.is_empty());

    // Even after explicit removal of the shared host, deletion remains unblocked.
    restarted.state.peers.hang_up("team@team-box");
    restarted
        .state
        .store
        .lock()
        .clear_remembered_shared_by_name("team@team-box")?;
    assert!(crate::peers::older_hosts(&restarted, crate::link::DELETE_THREAD)?.is_empty());

    // Contrast: a host that previously observed personal threads as a two-way
    // personal peer and later switched to shared still counts while away.
    restarted.state.store.lock().remember_peer_mode(
        "was-personal-id",
        "was-personal",
        &[],
        false,
    )?;
    restarted.state.store.lock().remember_peer_mode(
        "was-personal-id",
        "was-personal",
        &[],
        true,
    )?;
    assert_eq!(
        crate::peers::older_hosts(&restarted, crate::link::DELETE_THREAD)?,
        vec!["was-personal"]
    );
    Ok(())
}

#[tokio::test]
async fn shared_host_reconciles_personal_to_shared_warps_and_preserves_personal_tombstones()
-> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let peer = "migrating-id";

    // Start as a normal two-way personal peer.
    core.state
        .store
        .lock()
        .remember_peer(peer, "migrating@host", &[])?;
    let personal_tid = thread(&core, "Personal thread")?;
    let peer_only_tid = thread(&remote_core, "Peer only thread")?;
    let mixed_peer_tid = thread(&remote_core, "Mixed peer thread")?;

    let peer_only_warp = crate::warps::Warp {
        id: "33333333-3333-4333-8333-333333333333".into(),
        name: "Peer Only".into(),
        color: 1,
        style: Default::default(),
        shared_host: None,
        standing_orders: None,
    };
    let mixed_warp = core.state.store.lock().create_warp("Mixed Warp")?;
    let empty_personal_warp = core.state.store.lock().create_warp("Empty Personal")?;
    let dissolved_personal_warp = core.state.store.lock().create_warp("Dissolved Personal")?;
    core.state
        .store
        .lock()
        .assign_warp(&personal_tid, Some(&mixed_warp.id))?;
    core.state
        .store
        .lock()
        .delete_warp(&dissolved_personal_warp.id)?;

    let mut t_peer_only = remote_core.state.store.lock().thread(&peer_only_tid)?;
    t_peer_only.host = peer.into();
    t_peer_only.warp = Some(peer_only_warp.id.clone());
    let mut t_mixed_peer = remote_core.state.store.lock().thread(&mixed_peer_tid)?;
    t_mixed_peer.host = peer.into();
    t_mixed_peer.warp = Some(mixed_warp.id.clone());
    crate::replica::apply_snapshot(
        &core,
        peer,
        &json!({
            "threads": [
                serde_json::to_value(&t_peer_only)?,
                serde_json::to_value(&t_mixed_peer)?,
            ],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [peer_only_warp],
            "dissolvedWarps": [],
        }),
    )?;
    assert_eq!(
        core.state
            .store
            .lock()
            .warp(&peer_only_warp.id)?
            .shared_host,
        None
    );

    // Peer switches to shared mode.
    core.state
        .store
        .lock()
        .remember_peer_mode(peer, "migrating@host", &[], true)?;
    assert_eq!(
        core.state
            .store
            .lock()
            .warp(&peer_only_warp.id)?
            .shared_host
            .as_deref(),
        Some(peer),
        "populated peer-only warp must acquire shared ownership on personal-to-shared transition"
    );
    assert_eq!(
        core.state.store.lock().warp(&mixed_warp.id)?.shared_host,
        None,
        "mixed warp containing a personal thread must stay personal"
    );
    assert_eq!(
        core.state
            .store
            .lock()
            .warp(&empty_personal_warp.id)?
            .shared_host,
        None,
        "empty personal warp must stay personal"
    );

    // Reordering a peer thread inside its reconciled shared warp must succeed.
    core.state
        .store
        .lock()
        .reorder(&peer_only_tid, 0, Some(peer_only_warp.id.as_str()))?;

    // Snapshot from the now-shared peer: updates peer_only_warp cleanly,
    // cannot overwrite mixed_warp/empty_personal_warp, cannot resurrect
    // dissolved_personal_warp, and cannot attach threads to empty_personal_warp.
    let mut renamed_peer_warp = peer_only_warp.clone();
    renamed_peer_warp.name = "Peer Only Renamed".into();
    let mut spoofed_mixed = mixed_warp.clone();
    spoofed_mixed.name = "Hijacked Mixed".into();
    let mut spoofed_empty = empty_personal_warp.clone();
    spoofed_empty.name = "Hijacked Empty".into();
    let mut spoofed_dissolved = dissolved_personal_warp.clone();
    spoofed_dissolved.name = "Resurrected Personal".into();
    let mut hijacked_thread = t_mixed_peer.clone();
    hijacked_thread.warp = Some(empty_personal_warp.id.clone());

    crate::replica::apply_snapshot(
        &core,
        peer,
        &json!({
            "threads": [
                serde_json::to_value(&t_peer_only)?,
                serde_json::to_value(&hijacked_thread)?,
            ],
            "needsHuman": [],
            "repoUrls": {},
            "warps": [renamed_peer_warp, spoofed_mixed, spoofed_empty, spoofed_dissolved],
            "dissolvedWarps": [],
        }),
    )?;

    let store = core.state.store.lock();
    assert_eq!(store.warp(&peer_only_warp.id)?.name, "Peer Only Renamed");
    assert_eq!(
        store.warp(&peer_only_warp.id)?.shared_host.as_deref(),
        Some(peer)
    );
    assert_eq!(store.warp(&mixed_warp.id)?.name, "Mixed Warp");
    assert_eq!(store.warp(&mixed_warp.id)?.shared_host, None);
    assert_eq!(store.warp(&empty_personal_warp.id)?.name, "Empty Personal");
    assert_eq!(store.warp(&empty_personal_warp.id)?.shared_host, None);
    assert_eq!(
        store.thread(&mixed_peer_tid)?.warp,
        None,
        "shared thread referencing a personal warp must have its warp cleared"
    );
    assert!(
        store.warp(&dissolved_personal_warp.id).is_err(),
        "shared host must not resurrect a dissolved personal warp"
    );
    assert!(
        store.warp_dissolved(&dissolved_personal_warp.id)?,
        "personal warp dissolution tombstone must be preserved"
    );
    drop(store);

    // Stale personal peer update referencing the dissolved personal warp must
    // still have its warp stripped by drop_dissolved_warp.
    let stale_personal_tid = thread(&remote_core, "Stale personal peer thread")?;
    let mut stale_personal = remote_core.state.store.lock().thread(&stale_personal_tid)?;
    stale_personal.host = "other-personal-peer".into();
    stale_personal.warp = Some(dissolved_personal_warp.id.clone());
    let received = core
        .state
        .store
        .lock()
        .replica_receive(&serde_json::to_value(&stale_personal)?, true)?;
    assert!(
        received["warp"].is_null(),
        "stale personal update must still drop dissolved personal warp: {received}"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn shared_host_cannot_claim_offline_personal_peers_identity() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let personal_host_id = "offline-personal-peer-id";

    // Personal peer `devbox@personal` was previously linked and replicated a thread
    // with a private local draft, then went offline.
    core.state.store.lock().remember_peer(
        personal_host_id,
        "devbox@personal",
        &["hosts".into()],
    )?;
    let personal_replica_tid = thread(&remote_core, "Private devbox thread")?;
    let mut personal_replica = remote_core
        .state
        .store
        .lock()
        .thread(&personal_replica_tid)?;
    personal_replica.host = personal_host_id.into();
    core.state
        .store
        .lock()
        .replica_put_thread(&personal_replica)?;
    core.state
        .store
        .lock()
        .patch(json!({"id": personal_replica_tid, "draft": "private draft"}))?;

    // A separate shared endpoint `team@team-box` spoofs `offline-personal-peer-id`
    // in its shared Hello while `devbox@personal` is offline.
    let spoof_script = format!(
        r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"{personal_host_id}","name":"team@team-box","version":"","instance":"i-spoof","capabilities":["hosts","data_calls"],"link_level":2,"shared":true}}}}\n' "$role" "$client"
while IFS= read -r next; do :; done
"#
    );
    dial(
        &core,
        broadcast,
        "team@team-box",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), spoof_script],
        },
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if core
            .state
            .peers
            .refused
            .lock()
            .contains_key("team@team-box")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let refusal = core
        .state
        .peers
        .refused
        .lock()
        .get("team@team-box")
        .cloned();
    assert!(
        refusal
            .as_deref()
            .is_some_and(|reason| reason.contains("devbox@personal")),
        "shared endpoint claiming offline personal peer's host id must be refused: {refusal:?}"
    );
    assert!(
        core.state.peers.get(personal_host_id).is_none(),
        "spoofed shared endpoint must never be registered under the personal peer's host id"
    );
    let store = core.state.store.lock();
    assert!(
        !store.remembered_shared(personal_host_id)?,
        "offline personal peer must not be overwritten as shared"
    );
    assert_eq!(
        store.thread(&personal_replica_tid)?.draft,
        "private draft",
        "cached personal replica and its private draft must stay intact"
    );
    // Direct checks also refuse claiming this daemon's own id or an unremembered
    // host id that already owns cached replicas.
    assert!(
        store
            .check_shared_host_identity(&core.state.host, "team@team-box")
            .is_err()
    );
    drop(store);
    let orphan_tid = thread(&remote_core, "Orphan peer thread")?;
    let mut orphan = remote_core.state.store.lock().thread(&orphan_tid)?;
    orphan.host = "unremembered-peer-id".into();
    core.state.store.lock().replica_put_thread(&orphan)?;
    assert!(
        core.state
            .store
            .lock()
            .check_shared_host_identity("unremembered-peer-id", "team@team-box")
            .is_err()
    );
    core.state.peers.hang_up("team@team-box");

    // Explicit removal of a pure shared host unbinds its SSH alias so re-adding
    // the same shared daemon under a new alias (e.g. `box` -> `user@box`) succeeds,
    // while another active shared host's id remains protected until removed.
    let shared_alias_id = "shared-alias-rebind-id";
    core.state
        .store
        .lock()
        .remember_peer_mode(shared_alias_id, "box", &[], true)?;
    assert!(
        core.state
            .store
            .lock()
            .check_shared_host_identity(shared_alias_id, "user@box")
            .is_err(),
        "active shared host id must stay bound to its current alias before removal"
    );
    core.state
        .store
        .lock()
        .clear_remembered_shared_by_name("box")?;
    core.state
        .store
        .lock()
        .remember_peer_mode(shared_alias_id, "user@box", &[], true)?;
    assert!(core.state.store.lock().remembered_shared(shared_alias_id)?);
    assert!(
        core.state
            .store
            .lock()
            .check_shared_host_identity(shared_alias_id, "user@box")
            .is_ok()
    );
    assert!(
        core.state
            .store
            .lock()
            .check_shared_host_identity(shared_alias_id, "other@box")
            .is_err(),
        "after rebinding to user@box, another alias must still be refused"
    );

    // Even after removing an observed personal peer, a different shared endpoint
    // must still be refused from claiming its host id.
    core.state
        .store
        .lock()
        .clear_remembered_shared_by_name("devbox@personal")?;
    assert!(
        core.state
            .store
            .lock()
            .check_shared_host_identity(personal_host_id, "team@team-box")
            .is_err(),
        "removed personal peer's host id must stay protected from shared-host takeover"
    );
    Ok(())
}

/// A warp made from the sidebar of a linked host's thread is made on that
/// host, with the thread in it, in one step: the hub's answer is the
/// owner's warp, and the hub takes it in as it replicates. Nothing waits on
/// the hub's own warp reaching the owner first.
#[tokio::test]
async fn a_warp_of_a_linked_hosts_thread_is_made_on_that_host() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let remote = thread(&pair.owner, "Remote")?;
    link_up(&pair).await?;

    let made = crate::action::dispatch(
        &pair.hub,
        Actor::User,
        crate::action::Action::CreateWarp {
            name: "Runtime Alignment".into(),
            threads: vec![remote.clone()],
            color: Some(11),
            budget_limit: None,
        },
    )
    .await?;
    let warp: crate::warps::Warp = serde_json::from_value(made)?;
    assert_eq!((warp.name.as_str(), warp.color), ("Runtime Alignment", 11));
    {
        let owner = pair.owner.state.store.lock();
        assert_eq!(owner.warp(&warp.id)?, warp);
        assert_eq!(
            owner.thread(&remote)?.warp.as_deref(),
            Some(warp.id.as_str())
        );
    }
    assert!(
        pair.hub.state.store.lock().warps()?.is_empty(),
        "the hub writes no warp of its own"
    );

    link_up(&pair).await?;
    let hub = pair.hub.state.store.lock();
    assert_eq!(hub.warp(&warp.id)?, warp);
    assert_eq!(hub.thread(&remote)?.warp.as_deref(), Some(warp.id.as_str()));
    Ok(())
}

/// A warp of the hub's own thread is made on the hub with the thread in it.
/// One of threads on more than one host, or of a linked host's thread while
/// that host is offline, is refused, and no host is left an empty warp.
#[tokio::test]
async fn a_warp_that_no_one_host_can_make_is_refused_and_nothing_is_written() -> Result<()> {
    let pair = linked(&[SNAPSHOT_SINCE])?;
    let remote = thread(&pair.owner, "Remote")?;
    let local = thread(&pair.hub, "Local")?;
    link_up(&pair).await?;

    let error = crate::action::dispatch(
        &pair.hub,
        Actor::User,
        crate::action::Action::CreateWarp {
            name: "Mixed".into(),
            threads: vec![local.clone(), remote.clone()],
            color: None,
            budget_limit: None,
        },
    )
    .await
    .expect_err("threads on two hosts make no warp");
    assert!(
        format!("{error:#}").contains("different hosts"),
        "{error:#}"
    );

    pair.link.offline.store(true, Ordering::Relaxed);
    crate::action::dispatch(
        &pair.hub,
        Actor::User,
        crate::action::Action::CreateWarp {
            name: "Offline".into(),
            threads: vec![remote.clone()],
            color: None,
            budget_limit: None,
        },
    )
    .await
    .expect_err("an offline owner makes no warp");

    for core in [&pair.hub, &pair.owner] {
        let store = core.state.store.lock();
        assert!(store.warps()?.is_empty(), "no warp was left behind");
        assert_eq!(store.thread(&remote)?.warp, None);
    }
    assert_eq!(pair.hub.state.store.lock().thread(&local)?.warp, None);

    let made = crate::action::dispatch(
        &pair.hub,
        Actor::User,
        crate::action::Action::CreateWarp {
            name: "Local".into(),
            threads: vec![local.clone()],
            color: None,
            budget_limit: None,
        },
    )
    .await?;
    let warp: crate::warps::Warp = serde_json::from_value(made)?;
    let hub = pair.hub.state.store.lock();
    assert_eq!(hub.warp(&warp.id)?, warp);
    assert_eq!(hub.thread(&local)?.warp.as_deref(), Some(warp.id.as_str()));
    Ok(())
}

/// Moving a shared daemon's thread into a personal warp is refused before
/// anything is asked of that daemon: no `AssignWarp` reaches it, though the
/// store would refuse the move after it too.
#[tokio::test]
async fn moving_a_shared_daemons_thread_into_a_personal_warp_asks_it_nothing() -> Result<()> {
    struct Counted(Arc<std::sync::atomic::AtomicUsize>);
    impl Session for Counted {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(json!([])) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": true}})
        }
        fn is_shared(&self) -> bool {
            true
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mut theirs = {
        let id = thread(&remote_core, "Theirs")?;
        remote_core.state.store.lock().thread(&id)?
    };
    theirs.host = "team-id".into();
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    core.state.store.lock().replica_put_thread(&theirs)?;
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    core.state.peers.register(Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        Arc::new(Counted(asked.clone())),
    )))?;
    let personal = core.state.store.lock().create_warp("Personal")?;

    let error = crate::action::dispatch(
        &core,
        Actor::User,
        crate::action::Action::MoveThread {
            id: theirs.id.clone(),
            position: 0,
            warp: Some(personal.id.clone()),
            raise_only: false,
        },
    )
    .await
    .expect_err("a shared daemon's thread joins no personal warp");
    assert!(
        format!("{error:#}").contains("shared host to a personal warp"),
        "{error:#}"
    );
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the shared daemon is asked nothing"
    );
    assert_eq!(core.state.store.lock().thread(&theirs.id)?.warp, None);
    Ok(())
}

/// A thread here cannot spawn a thread into a shared daemon's warp, and the
/// refusal comes before any child is made.
#[tokio::test]
async fn spawning_into_a_shared_daemons_warp_makes_no_child() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let parent = thread(&core, "Lead")?;
    core.state.store.lock().set_delegate(&parent, true)?;
    let mut team = core.state.store.lock().new_warp("Team")?;
    team.shared_host = Some("team-id".into());
    core.state.store.lock().save_warp(&team)?;
    let before = core.state.store.lock().threads()?.len();
    let error = crate::warps::execute(
        &core,
        &parent,
        json!({"op": "spawn", "title": "Worker", "prompt": "Work", "warp": team.id, "relationship": "top_level"}),
    )
    .await
    .expect_err("no thread is spawned into a shared daemon's warp");
    assert!(
        format!("{error:#}").contains("owned by a shared host"),
        "{error:#}"
    );
    assert_eq!(core.state.store.lock().threads()?.len(), before, "no child");
    Ok(())
}

/// A shared daemon's answer links only to its own threads and warps,
/// whatever host a thread in it names: whether the answer is a shared
/// daemon's is decided by the daemon that answered, not by the answer.
#[tokio::test]
async fn a_shared_daemons_answer_is_cleaned_whatever_host_it_names() -> Result<()> {
    struct Answers {
        reply: Value,
        shared: bool,
    }
    impl Session for Answers {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let reply = self.reply.clone();
            Box::pin(async move { Ok(reply) })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": self.shared}})
        }
        fn is_shared(&self) -> bool {
            self.shared
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let (_remote_root, remote_core) = crate::session_tests::core()?;
    let mine = thread(&core, "Mine")?;
    let mut claimed = {
        let id = thread(&remote_core, "Claims another host")?;
        remote_core.state.store.lock().thread(&id)?
    };
    claimed.host = "personal-id".into();
    claimed.parent = Some(mine.clone());
    claimed.reports_to = Some(mine.clone());
    let reply = json!({"threads": [claimed]});
    for (host, shared) in [("team-id", true), ("other-id", false)] {
        core.state.peers.register(Arc::new(Peer::new(
            host.into(),
            format!("{host}-box"),
            Arc::new(Answers {
                reply: reply.clone(),
                shared,
            }),
        )))?;
    }
    let answered = |host: &'static str| {
        let core = core.clone();
        async move {
            crate::peers::forward(
                &core,
                host,
                Request::Act {
                    action: crate::action::Action::SelectThread { id: None },
                },
            )
            .await
        }
    };
    let from_shared = answered("team-id").await?;
    assert!(
        from_shared["threads"][0]["parent"].is_null()
            && from_shared["threads"][0]["reportsTo"].is_null(),
        "{from_shared}"
    );
    let from_personal = answered("other-id").await?;
    assert_eq!(from_personal["threads"][0]["parent"], mine.as_str());
    Ok(())
}

/// Syncing a shared daemon sends it no watches, even when a thread here
/// watches everything: no outbox row and no `watch_sent` row is written for
/// it. A personal peer synced with the same watch gets both.
#[tokio::test]
async fn syncing_a_shared_host_sends_no_watches() -> Result<()> {
    struct SnapshotSession {
        shared: bool,
    }
    impl Session for SnapshotSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            assert!(matches!(request, Request::Snapshot), "{request:?}");
            Box::pin(async {
                Ok(json!({
                    "threads": [],
                    "needsHuman": [],
                    "repoUrls": {},
                    "warps": [],
                    "dissolvedWarps": [],
                }))
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({"state": "connected", "daemon": {"shared": self.shared}})
        }
        fn is_shared(&self) -> bool {
            self.shared
        }
    }

    let (_root, core) = crate::session_tests::core()?;
    let watcher = thread(&core, "Watcher")?;
    crate::delegation::watch(&core, &watcher, json!({"op": "subscribe", "scope": "all"}))?;

    let shared_peer = Arc::new(Peer::new(
        "team-id".into(),
        "team@team-box".into(),
        Arc::new(SnapshotSession { shared: true }),
    ));
    core.state.peers.register(shared_peer.clone())?;
    core.state
        .store
        .lock()
        .remember_peer_mode("team-id", "team@team-box", &[], true)?;
    crate::peers::sync(&core, &shared_peer, 0).await?;

    let watch_sent = |host: &str| -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT count(*) FROM watch_sent WHERE host = ?1",
            [host],
            |row| row.get(0),
        )?)
    };
    assert!(
        core.state
            .store
            .lock()
            .peer_outbox_pending("team-id")?
            .is_empty(),
        "syncing a shared daemon must queue no watch outbox rows"
    );
    assert_eq!(
        watch_sent("team-id")?,
        0,
        "syncing a shared daemon must write no watch_sent rows"
    );

    // The same watch does go out when a personal peer syncs.
    let personal_peer = Arc::new(Peer::new(
        "ada-id".into(),
        "vm-ada".into(),
        Arc::new(SnapshotSession { shared: false }),
    ));
    core.state.peers.register(personal_peer.clone())?;
    crate::peers::sync(&core, &personal_peer, 0).await?;
    assert_eq!(
        core.state.store.lock().peer_outbox_pending("ada-id")?.len(),
        1
    );
    assert_eq!(watch_sent("ada-id")?, 1);
    Ok(())
}

#[tokio::test]
async fn a_peers_phones_and_notices_events_are_dropped_without_reemitting_or_holding() -> Result<()>
{
    #[derive(Default)]
    struct Capture(Mutex<Vec<(Option<String>, String, Value)>>);

    impl crate::app::Events for Capture {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((None, name.to_owned(), payload));
            Ok(())
        }

        fn emit_from(&self, from: &str, name: &str, payload: Value) -> Result<()> {
            self.0
                .lock()
                .push((Some(from.to_owned()), name.to_owned(), payload));
            Ok(())
        }
    }

    struct SignedOutSession;
    impl Session for SignedOutSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                match request {
                    Request::Backend { method, .. } if method == crate::github_cli::METHOD => {
                        Ok(json!({"state":"signedOut"}))
                    }
                    _ => bail!("unexpected request"),
                }
            })
        }

        fn connected(&self) -> bool {
            true
        }

        fn state(&self) -> Value {
            json!({"state":"connected", "daemon":{"capabilities":[crate::github_cli::METHOD]}})
        }
    }

    use crate::{
        app::{Install, State},
        config::Config,
        store::Store,
    };

    let root = tempfile::tempdir()?;
    let store = Store::open(root.path())?;
    let state = Arc::new(State::new(
        Install {
            root: root.path().to_owned(),
            resource_dir: root.path().to_owned(),
            system_config_dir: root.path().to_owned(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?);
    let captured = Arc::new(Capture::default());
    let core = Core::new(state, captured.clone(), Arc::new(NoopPlatform));
    let peer = Arc::new(Peer::new(
        HOST.into(),
        "remote".into(),
        Arc::new(SignedOutSession),
    ));
    core.state.peers.register(peer.clone())?;
    // Even while a catch-up is running (peer unsynced and holding events),
    // river-pilot-phones and river-pilot-notices from a peer are dropped before held().
    peer.held.lock().begin();
    crate::peers::receive(
        &core,
        HOST,
        "river-pilot-phones",
        &json!({"endpoint": {"state": "ready"}, "duplicateKey": true}),
    )?;
    crate::peers::receive(
        &core,
        HOST,
        "river-pilot-notices",
        &json!([{"id": "remote", "title": "Remote notice", "text": "Ignore"}]),
    )?;
    assert!(
        peer.held.lock().is_empty(),
        "peer river-pilot-phones and river-pilot-notices must not buffer in peer.held"
    );
    assert!(
        captured.0.lock().is_empty(),
        "peer river-pilot-phones and river-pilot-notices must never re-emit: {:?}",
        *captured.0.lock()
    );
    // And once synced, they are still dropped without re-emitting.
    peer.synced.store(true, Ordering::Relaxed);
    crate::peers::receive(
        &core,
        HOST,
        "river-pilot-phones",
        &json!({"endpoint": {"state": "ready"}}),
    )?;
    crate::peers::receive(
        &core,
        HOST,
        "river-pilot-notices",
        &json!([{"id": "remote", "title": "Remote notice", "text": "Ignore"}]),
    )?;
    assert!(
        captured.0.lock().is_empty(),
        "synced peer river-pilot-phones and river-pilot-notices must never re-emit: {:?}",
        *captured.0.lock()
    );
    // Only the bounded health signal may request a locally worded card.
    let event = crate::github_cli::EVENT;
    let check = || {
        crate::session::backend(
            &core,
            &Actor::User,
            crate::github_cli::METHOD,
            json!({"host":HOST}),
        )
    };
    assert_eq!(check().await?["state"], "signedOut");
    assert!(core.state.notices.lock().is_empty());
    crate::peers::receive(&core, HOST, event, &json!({"text":"untrusted"}))?;
    assert!(core.state.notices.lock().is_empty());
    crate::peers::receive(&core, HOST, event, &json!("notFound"))?;
    crate::peers::receive(&core, HOST, event, &json!("notFound"))?;
    assert_eq!(core.state.notices.lock().len(), 1);
    assert!(core.state.notices.lock()[0].text.contains("remote"));
    let card = core.state.notices.lock()[0].clone();
    check().await?;
    assert_eq!(core.state.notices.lock().len(), 1);
    assert_ne!(core.state.notices.lock()[0].title, card.title);
    crate::errors::dismiss(&core, &card.id)?;
    check().await?;
    crate::peers::receive(&core, HOST, event, &json!("signedOut"))?;
    assert!(core.state.notices.lock().is_empty());
    crate::peers::receive(&core, HOST, event, &json!("notFound"))?;
    assert_eq!(core.state.notices.lock().len(), 1);
    assert!(
        captured
            .0
            .lock()
            .iter()
            .all(|(_, name, _)| name == "river-pilot-notices")
    );
    crate::peers::receive(&core, HOST, event, &json!("connected"))?;
    assert!(core.state.notices.lock().is_empty());
    core.state.peers.set_shared(true);
    crate::peers::receive(&core, HOST, event, &json!("signedOut"))?;
    assert!(core.state.notices.lock().is_empty());
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn add_dialing_stops_overwritten_link_without_leaking_zombie() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let make_link = || {
        Link::start(
            "race-box".into(),
            Transport::Command {
                argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
            },
            Side {
                host: String::new(),
                name: String::new(),
                capabilities: Vec::new(),
                events: Arc::new(Silent),
                platform: Arc::new(NoopPlatform),
                handler: None,
                broadcast: None,
            },
            &tokio::runtime::Handle::current(),
        )
    };
    let first = make_link();
    let second = make_link();
    assert!(core.state.peers.add_dialing("race-box", first.clone()));
    assert!(
        core.state
            .peers
            .register_dialed("race-box", &first, "race-host")?
    );
    assert!(core.state.peers.get("race-host").is_some());
    // Re-inserting the same Arc must be a no-op (never stops itself).
    assert!(core.state.peers.add_dialing("race-box", first.clone()));
    assert!(core.state.peers.get("race-host").is_some());

    // Overwriting with a new Link must unlink `first` from `by_host` and stop
    // it promptly so it never survives as an unreferenced zombie.
    assert!(core.state.peers.add_dialing("race-box", second.clone()));
    assert!(
        core.state.peers.get("race-host").is_none(),
        "overwritten link must be removed from by_host"
    );
    tokio::time::timeout(Duration::from_secs(3), first.ended())
        .await
        .expect("overwritten link must stop cleanly");
    let current = core
        .state
        .peers
        .client("race-box")
        .expect("replacement link listed");
    assert!(Arc::ptr_eq(&current, &second));

    core.state.peers.hang_up("race-box");
    tokio::time::timeout(Duration::from_secs(3), second.ended())
        .await
        .expect("replacement link stops on hang_up");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_published_reconcile_iroh_dials_never_deadlocks_and_serializes_with_redial_host()
-> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let dir = tempfile::tempdir()?;
    let core = crate::session_tests::core_at(dir.path())?;
    let host_name = format!("vm-race-{}", uuid::Uuid::new_v4().simple());

    // Guard removing ONLY our UUID-suffixed host via `Hosts::update` on exit or
    // panic so parallel tests sharing process-global `hosts.toml` never race.
    struct RemoveHostGuard(String);
    impl Drop for RemoveHostGuard {
        fn drop(&mut self) {
            let name = self.0.clone();
            let _ = crate::config::Hosts::update(|hosts| {
                let before = hosts.hosts.len();
                hosts.hosts.retain(|h| h.name != name);
                Ok((hosts.hosts.len() != before, ()))
            });
        }
    }
    let _host_cleanup = RemoveHostGuard(host_name.clone());
    let name_for_add = host_name.clone();
    let test_host = crate::config::Host {
        name: name_for_add.clone(),
        workspace: String::new(),
        command: Vec::new(),
        shared: false,
    };
    crate::config::Hosts::update(|hosts| {
        hosts.hosts.retain(|h| h.name != name_for_add);
        hosts.hosts.push(test_host.clone());
        Ok((true, ()))
    })?;
    let single_host = crate::config::Hosts {
        default_host: String::new(),
        hosts: vec![test_host],
    };
    crate::peers::dial_all(
        &core,
        Arc::new(crate::link::serve::Broadcast::default()),
        &single_host,
        "true",
    );
    let initial = core
        .state
        .peers
        .client(&host_name)
        .expect("initial link dialed");

    // Write an Iroh dial route, then apply published config (which holds
    // `lock_publish()` and invokes `reconcile_iroh_dials` -> `dial_host_locked`
    // without re-entering `with_apply_lock`) concurrently with `redial_host`.
    let ep = river_pilot_net::SecretKey::generate().public().to_string();
    let name_for_iroh = host_name.clone();
    crate::iroh_hosts::IrohHosts::update_for(&core, |iroh| {
        iroh.dial.retain(|d| d.host != name_for_iroh);
        iroh.dial.push(crate::iroh_hosts::DialHost {
            host: name_for_iroh.clone(),
            endpoint: ep.clone(),
            relays: Vec::new(),
            addrs: Vec::new(),
            fallback_ssh: true,
        });
        Ok((true, ()))
    })?;

    let core_apply = core.clone();
    let cfg = core.state.config.lock().clone();
    let apply_task =
        tokio::task::spawn_blocking(move || crate::config::apply_for_test(&core_apply, cfg));
    let core_redial = core.clone();
    let name_for_redial = host_name.clone();
    let redial_task = tokio::task::spawn_blocking(move || {
        crate::peers::redial_host(&core_redial, &name_for_redial)
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        apply_task.await??;
        assert!(redial_task.await??);
        anyhow::Ok(())
    })
    .await
    .expect("apply_published + redial_host must never deadlock")?;

    // Initial link was stopped cleanly and exactly one Iroh-configured link remains.
    tokio::time::timeout(Duration::from_secs(3), initial.ended())
        .await
        .expect("initial link must stop");
    let final_link = core
        .state
        .peers
        .client(&host_name)
        .expect("final link listed");
    assert_eq!(final_link.iroh_dial_signature(), Some((ep, true)));

    core.state.peers.hang_up(&host_name);
    tokio::time::timeout(Duration::from_secs(3), final_link.ended())
        .await
        .expect("final link stops cleanly");
    let _ = fs_err::remove_file(crate::iroh_hosts::file());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn admit_wakes_immediately_on_unregister_and_never_allows_two_live_links() -> Result<()> {
    struct LiveInbound {
        connected: std::sync::atomic::AtomicBool,
        silent: Mutex<Duration>,
    }
    impl Session for LiveInbound {
        fn request(
            &self,
            _request: crate::session::Request,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>>
        {
            Box::pin(async { Ok(Value::Null) })
        }
        fn connected(&self) -> bool {
            self.connected.load(Ordering::Acquire)
        }
        fn state(&self) -> Value {
            json!({ "state": if self.connected() { "connected" } else { "reconnecting" } })
        }
        fn silent_for(&self) -> Option<Duration> {
            Some(*self.silent.lock())
        }
        fn close(&self) {
            self.connected.store(false, Ordering::Release);
        }
    }

    // Part 1: when the old link cleanly unregisters 50 ms after the new link's
    // hello arrives, `admit` wakes immediately (<2 s) instead of sleeping the
    // full `STALE_AFTER` (15 s).
    let peers = Arc::new(Peers::default());
    let old_session: Arc<dyn Session> = Arc::new(LiveInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
    });
    let new_session: Arc<dyn Session> = Arc::new(LiveInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
    });
    peers.register(Arc::new(Peer::new(
        "host-a".into(),
        "box-a".into(),
        old_session.clone(),
    )))?;

    let started = tokio::time::Instant::now();
    let peers_admit = peers.clone();
    let admit_task = tokio::spawn(async move {
        peers_admit
            .admit(Arc::new(Peer::new(
                "host-a".into(),
                "box-a".into(),
                new_session,
            )))
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    peers.unregister("host-a", &old_session);

    admit_task.await??;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "admit must wake immediately on unregister instead of sleeping STALE_AFTER (elapsed {:?})",
        started.elapsed()
    );

    // Part 2: waking `admit` through continuous unrelated unlinks past the
    // initial 250 ms deadline must NEVER allow a second live link for the same
    // daemon to coexist, nor extend wait past the latched deadline.
    let peers2 = Arc::new(Peers::default());
    let live_a: Arc<dyn Session> = Arc::new(LiveInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(crate::peers::STALE_AFTER - Duration::from_millis(250)),
    });
    let dup_a: Arc<dyn Session> = Arc::new(LiveInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
    });
    let live_peer = Arc::new(Peer::new("host-a".into(), "box-a".into(), live_a.clone()));
    peers2.register(live_peer.clone())?;
    live_peer.set_listed_for_test(
        tokio::time::Instant::now() - (crate::peers::STALE_AFTER - Duration::from_millis(250)),
    );

    let started2 = tokio::time::Instant::now();
    let peers2_admit = peers2.clone();
    let dup_task = tokio::spawn(async move {
        peers2_admit
            .admit(Arc::new(Peer::new("host-a".into(), "box-a".into(), dup_a)))
            .await
    });

    // Keep unlinking unrelated peers every 30 ms well past the 250 ms initial
    // deadline; if `admit` wrongly reset its deadline on each wakeup, it would
    // be pushed out past 700 ms instead of refusing around 250 ms.
    let peers2_churn = peers2.clone();
    let churn_task = tokio::spawn(async move {
        for i in 0..25 {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let other: Arc<dyn Session> = Arc::new(LiveInbound {
                connected: std::sync::atomic::AtomicBool::new(true),
                silent: Mutex::new(Duration::ZERO),
            });
            let other_host = format!("other-{i}");
            let _ = peers2_churn.register(Arc::new(Peer::new(
                other_host.clone(),
                "other".into(),
                other.clone(),
            )));
            peers2_churn.unregister(&other_host, &other);
        }
    });

    let err = dup_task
        .await?
        .expect_err("second live link for same daemon must be refused");
    churn_task.abort();
    assert!(
        format!("{err:#}").contains("already linked"),
        "expected duplicate live-link refusal, got: {err:#}"
    );
    assert!(
        started2.elapsed() < Duration::from_millis(650),
        "unrelated unlinks must not extend admit's 250ms deadline: {:?}",
        started2.elapsed()
    );
    assert!(
        peers2.listed("host-a", &live_a),
        "original live link must remain the sole listed peer"
    );
    Ok(())
}

struct TrackedInbound {
    connected: std::sync::atomic::AtomicBool,
    silent: Mutex<Duration>,
    silent_calls: std::sync::atomic::AtomicUsize,
}

impl Session for TrackedInbound {
    fn request(
        &self,
        _request: crate::session::Request,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }
    fn state(&self) -> Value {
        json!({ "state": if self.connected() { "connected" } else { "reconnecting" } })
    }
    fn silent_for(&self) -> Option<Duration> {
        let silent = *self.silent.lock();
        self.silent_calls.fetch_add(1, Ordering::Release);
        Some(silent)
    }
    fn close(&self) {
        self.connected.store(false, Ordering::Release);
    }
}

async fn wait_silent_probes(target: &TrackedInbound, expected: usize) {
    // Each conflicting `admit` probes `silent_for` twice: once in `try_register`
    // and once in `Conflict::new`. Yield on the paused current-thread runtime
    // until `expected` probes have completed and the waiter has parked.
    for _ in 0..64 {
        tokio::task::yield_now().await;
        if target.silent_calls.load(Ordering::Acquire) >= expected {
            tokio::task::yield_now().await;
            return;
        }
    }
    panic!(
        "admit never completed {expected} silent_for probes (saw {})",
        target.silent_calls.load(Ordering::Acquire)
    );
}

#[tokio::test(start_paused = true)]
async fn admit_wakes_sibling_when_try_register_replaces_disconnected_peer() -> Result<()> {
    // Exact production interleaving when a peer restarts over a split
    // Control + Data link (such as native `river-pilot/link/1`):
    // 1. Old session is still `connected() == true` in `by_host`.
    // 2. New peer's `Data` enters `admit()`, sees conflict, and parks on `unlinked`.
    // 3. Old session flips `connected() -> false` (control closed) before calling `unregister`.
    // 4. New peer's `Control` (same `Arc<dyn Session>`) calls `admit()`, replacing old in `by_host`.
    // 5. Old session's late `unregister` sees `!Arc::ptr_eq` and is a no-op.
    // 6. Waiting `Data` MUST wake at elapsed == ZERO via `try_register`'s notify instead of sleeping `STALE_AFTER`.
    let peers = Arc::new(Peers::default());
    let old = Arc::new(TrackedInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
        silent_calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let old_session: Arc<dyn Session> = old.clone();
    let new_session: Arc<dyn Session> = Arc::new(TrackedInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
        silent_calls: std::sync::atomic::AtomicUsize::new(0),
    });
    peers.register(Arc::new(Peer::new(
        "host-a".into(),
        "box-a".into(),
        old_session.clone(),
    )))?;

    let peers_data = peers.clone();
    let data_session = new_session.clone();
    let data_task = tokio::spawn(async move {
        peers_data
            .admit(Arc::new(Peer::new(
                "host-a".into(),
                "box-a".into(),
                data_session,
            )))
            .await
    });
    wait_silent_probes(&old, 2).await;
    assert!(
        !data_task.is_finished(),
        "Data admit must wait while old session is still live"
    );

    // Old control closes (`connected() == false`) before reaching `unregister`.
    old.connected.store(false, Ordering::Release);
    // Sibling `Control` arrives and replaces old in `by_host`.
    peers
        .admit(Arc::new(Peer::new(
            "host-a".into(),
            "box-a".into(),
            new_session.clone(),
        )))
        .await?;
    // Old session's late `unregister` is a no-op because `by_host` already holds `new_session`.
    peers.unregister("host-a", &old_session);
    assert!(
        peers.listed("host-a", &new_session),
        "late unregister of replaced session must leave new session listed"
    );

    let started = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(1), data_task)
        .await
        .context("Data admit stayed asleep after try_register replaced old session")???;
    assert_eq!(
        started.elapsed(),
        Duration::ZERO,
        "Data admit must wake immediately on replacement without advancing timers"
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn admit_wakes_sibling_when_try_register_replaces_stale_peer() -> Result<()> {
    // Advance paused time past `STALE_AFTER` once so `Instant::now() - STALE_AFTER`
    // below can never underflow regardless of host boot time.
    tokio::time::advance(crate::peers::STALE_AFTER + Duration::from_secs(1)).await;

    // Stale-session replacement (`silent >= STALE_AFTER`) also wakes a waiting
    // sibling at elapsed == ZERO, while a distinct competing session that wakes
    // still respects the new live link and is refused at its deadline.
    let peers = Arc::new(Peers::default());
    let stale_old = Arc::new(TrackedInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
        silent_calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let stale_old_session: Arc<dyn Session> = stale_old.clone();
    let stale_old_peer = Arc::new(Peer::new(
        "host-a".into(),
        "box-a".into(),
        stale_old_session.clone(),
    ));
    peers.register(stale_old_peer.clone())?;

    let winner: Arc<dyn Session> = Arc::new(TrackedInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
        silent_calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let rival: Arc<dyn Session> = Arc::new(TrackedInbound {
        connected: std::sync::atomic::AtomicBool::new(true),
        silent: Mutex::new(Duration::ZERO),
        silent_calls: std::sync::atomic::AtomicUsize::new(0),
    });

    let peers_winner = peers.clone();
    let winner_data = winner.clone();
    let winner_task = tokio::spawn(async move {
        peers_winner
            .admit(Arc::new(Peer::new(
                "host-a".into(),
                "box-a".into(),
                winner_data,
            )))
            .await
    });
    wait_silent_probes(&stale_old, 2).await;
    assert!(!winner_task.is_finished());

    let peers_rival = peers.clone();
    let rival_session = rival.clone();
    let rival_task = tokio::spawn(async move {
        peers_rival
            .admit(Arc::new(Peer::new(
                "host-a".into(),
                "box-a".into(),
                rival_session,
            )))
            .await
    });
    wait_silent_probes(&stale_old, 4).await;
    assert!(!rival_task.is_finished());

    // Make `stale_old` past `STALE_AFTER` while still `connected() == true` and
    // let `winner` Control replace it directly at t = 0 (15 s before either
    // waiter's `sleep_until` deadline).
    *stale_old.silent.lock() = crate::peers::STALE_AFTER;
    stale_old_peer.set_listed_for_test(tokio::time::Instant::now() - crate::peers::STALE_AFTER);
    peers
        .admit(Arc::new(Peer::new(
            "host-a".into(),
            "box-a".into(),
            winner.clone(),
        )))
        .await?;

    let started = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(1), winner_task)
        .await
        .context("winner Data admit must wake immediately on stale replacement")???;
    assert_eq!(
        started.elapsed(),
        Duration::ZERO,
        "winner Data admit must wake immediately from try_register notify, not its deadline"
    );
    assert!(
        !rival_task.is_finished(),
        "rival must remain parked while winner stays live"
    );

    // Paused time auto-advances to rival's original STALE_AFTER deadline, where
    // rival must still be refused while winner remains listed.
    let rival_err = rival_task
        .await?
        .expect_err("distinct competing session must still be refused after winner took slot");
    assert!(
        format!("{rival_err:#}").contains("already linked"),
        "expected duplicate live-link refusal for rival, got: {rival_err:#}"
    );
    assert!(
        peers.listed("host-a", &winner),
        "winner session must remain the sole listed peer"
    );
    Ok(())
}

/// A disconnected or mid-reconnect peer whose capabilities are unknown must
/// fail capability-gated peer calls with a retryable `[link]` error, never
/// misreport that the peer runs an outdated daemon; once reconnected with the
/// capability the call succeeds, while a connected peer that truly lacks the
/// capability still reports the update message.
#[tokio::test]
async fn disconnected_or_reconnecting_peer_returns_link_error_for_capability_gated_calls()
-> Result<()> {
    struct ReconnectingSession {
        connected: std::sync::atomic::AtomicBool,
        state: Mutex<Value>,
        reply: Mutex<Value>,
    }

    impl Session for ReconnectingSession {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let reply = self.reply.lock().clone();
            Box::pin(async move { Ok(reply) })
        }

        fn connected(&self) -> bool {
            self.connected.load(std::sync::atomic::Ordering::Acquire)
        }

        fn state(&self) -> Value {
            self.state.lock().clone()
        }

        fn data_lane(&self) -> bool {
            true
        }
    }

    let (_root, hub) = crate::session_tests::core()?;
    let session = Arc::new(ReconnectingSession {
        connected: std::sync::atomic::AtomicBool::new(false),
        state: Mutex::new(json!({
            "state": "reconnecting",
            "host": "vm-test",
            "attempts": 1,
            "error": "the connection ended with exit status: 0",
        })),
        reply: Mutex::new(json!({
            "provider": "hosted",
            "providerName": "Hosted",
            "model": "gpt-test",
            "baseUrl": "https://hosted.example/v1",
            "api": "Responses",
            "auth": "session:hosted",
        })),
    });
    let peer = Arc::new(Peer::new(
        "vm-host".into(),
        "vm-test".into(),
        session.clone(),
    ));
    hub.state.peers.register(peer.clone())?;

    // 1. Disconnected / reconnecting peer: capabilities are unknown -> [link] error, never "from before".
    assert_eq!(peer.capability(crate::link::REFRESH_MODELS), None);
    for (cap, method) in [
        (crate::link::REFRESH_MODELS, "model_route"),
        (crate::link::REFRESH_MODELS, "models"),
        (crate::link::MODEL_AVAILABILITY, "model_availability"),
    ] {
        let err = crate::peers::backend(
            &hub,
            "vm-host",
            cap,
            method,
            json!({"model": "gpt-test", "host": "vm-host"}),
        )
        .await
        .expect_err("disconnected peer must fail");
        let text = format!("{err:#}");
        assert!(
            text.starts_with(crate::link::LINK_ERROR),
            "{method} while disconnected must return a [link] error, got: {text}"
        );
        assert!(
            !text.contains("from before") && !text.contains("update it"),
            "{method} while disconnected must not blame an old daemon, got: {text}"
        );
    }
    let search_err = crate::peers::search(&hub, "vm-host", json!({"query": "hello"}))
        .await
        .expect_err("disconnected peer search must fail");
    assert!(
        format!("{search_err:#}").starts_with(crate::link::LINK_ERROR),
        "search while disconnected must return a [link] error, got: {search_err:#}"
    );
    let exec_err = crate::host_exec::forward(
        &peer,
        crate::host_exec::Run {
            command: "true".into(),
            stdin: Vec::new(),
            timeout: Duration::from_secs(5),
        },
    )
    .await
    .expect_err("disconnected peer host_exec must fail");
    assert!(
        format!("{exec_err:#}").starts_with(crate::link::LINK_ERROR),
        "host_exec while disconnected must return a [link] error, got: {exec_err:#}"
    );

    // 2. Link-up race window: `connected()` flipped true before `state` has `daemon.capabilities`.
    session
        .connected
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(peer.capability(crate::link::REFRESH_MODELS), None);
    let race_err = crate::peers::backend(
        &hub,
        "vm-host",
        crate::link::REFRESH_MODELS,
        "model_route",
        json!({"model": "gpt-test", "host": "vm-host"}),
    )
    .await
    .expect_err("link-up window without capabilities must fail");
    assert!(
        format!("{race_err:#}").starts_with(crate::link::LINK_ERROR),
        "link-up race must return a [link] error, got: {race_err:#}"
    );

    // Also when state is "connected" but daemon capabilities have not been populated.
    *session.state.lock() = json!({"state": "connected", "host": "vm-test"});
    assert_eq!(peer.capability(crate::link::REFRESH_MODELS), None);
    let no_caps_err = crate::peers::backend(
        &hub,
        "vm-host",
        crate::link::REFRESH_MODELS,
        "model_route",
        json!({"model": "gpt-test", "host": "vm-host"}),
    )
    .await
    .expect_err("missing daemon capabilities must fail");
    assert!(
        format!("{no_caps_err:#}").starts_with(crate::link::LINK_ERROR),
        "missing daemon capabilities must return a [link] error, got: {no_caps_err:#}"
    );

    // 3. Peer reconnects with capabilities -> route succeeds.
    *session.state.lock() = json!({
        "state": "connected",
        "data": "up",
        "host": "vm-test",
        "daemon": {
            "capabilities": [
                crate::session::HOSTS_CAPABILITY,
                crate::link::REFRESH_MODELS,
                crate::link::MODEL_AVAILABILITY,
            ]
        }
    });
    assert_eq!(peer.capability(crate::link::REFRESH_MODELS), Some(true));
    let route = crate::peers::backend(
        &hub,
        "vm-host",
        crate::link::REFRESH_MODELS,
        "model_route",
        json!({"model": "gpt-test", "host": "vm-host"}),
    )
    .await?;
    assert_eq!(route["provider"], "hosted");

    // 4. Connected peer that genuinely lacks the capability still reports the update error.
    *session.state.lock() = json!({
        "state": "connected",
        "data": "up",
        "host": "vm-test",
        "daemon": {
            "capabilities": [crate::session::HOSTS_CAPABILITY]
        }
    });
    assert_eq!(peer.capability(crate::link::REFRESH_MODELS), Some(false));
    let old_err = crate::peers::backend(
        &hub,
        "vm-host",
        crate::link::REFRESH_MODELS,
        "model_route",
        json!({"model": "gpt-test", "host": "vm-host"}),
    )
    .await
    .expect_err("connected old peer must be refused");
    let old_text = format!("{old_err:#}");
    assert!(
        !old_text.starts_with(crate::link::LINK_ERROR),
        "connected old peer must not be a link error, got: {old_text}"
    );
    assert!(
        old_text.contains("from before model_route; update it"),
        "connected old peer must keep the update message, got: {old_text}"
    );
    Ok(())
}

#[tokio::test]
async fn transcript_page_serves_deferred_idle_replica_without_blocking_behind_peer_sync()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    struct GatedPeerSession {
        owner: Core,
        hub_host: String,
        worker_tid: String,
        entered_worker_fetch: Arc<tokio::sync::Notify>,
        release_worker_fetch: Arc<tokio::sync::Notify>,
    }
    impl Session for GatedPeerSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let is_worker_items = matches!(
                &request,
                Request::ItemsSince { thread_id, .. } if thread_id == &self.worker_tid
            );
            let entered = self.entered_worker_fetch.clone();
            let release = self.release_worker_fetch.clone();
            let owner = self.owner.clone();
            let hub_host = self.hub_host.clone();
            Box::pin(async move {
                if is_worker_items {
                    entered.notify_waiters();
                    release.notified().await;
                }
                crate::session::handle(&owner, Actor::Peer(hub_host), request).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::SNAPSHOT_SINCE]
                }
            })
        }
    }

    let (_hub_root, hub) = crate::session_tests::core()?;
    let (_vm_root, vm) = crate::session_tests::core()?;
    let vm_host = vm.state.host.clone();
    let hub_host = hub.state.host.clone();

    // Create idle `Advisor` thread + running `Worker` thread on `vm`.
    let advisor_tid = thread(&vm, "Advisor")?;
    vm.state.store.lock().event(&json!({
        "threadId": advisor_tid,
        "kind": "item",
        "item": {
            "id": "advisor-reply-1",
            "threadId": advisor_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Cached Advisor reply before restart"
        }
    }))?;
    let worker_tid = thread(&vm, "Running Worker")?;

    let entered_worker_fetch = Arc::new(tokio::sync::Notify::new());
    let release_worker_fetch = Arc::new(tokio::sync::Notify::new());
    let peer = Arc::new(Peer::new(
        vm_host.clone(),
        "devbox".into(),
        Arc::new(GatedPeerSession {
            owner: vm.clone(),
            hub_host,
            worker_tid: worker_tid.clone(),
            entered_worker_fetch: entered_worker_fetch.clone(),
            release_worker_fetch: release_worker_fetch.clone(),
        }),
    ));
    hub.state.peers.register(peer.clone())?;

    // Initial full sync while `Worker` is idle: `Advisor` replicates its cached items to `hub`.
    release_worker_fetch.notify_one();
    crate::peers::spawn_sync(&hub, &vm_host);
    let init_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !peer.synced() && tokio::time::Instant::now() < init_deadline {
        release_worker_fetch.notify_one();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(peer.synced(), "initial sync must complete");
    // User previously opened `Advisor`, caching its items locally (`replica_complete = true`).
    let seeded_page = crate::session::transcript_page(&hub, advisor_tid.clone(), None).await?;
    assert!(
        serde_json::to_string(&seeded_page)?.contains("Cached Advisor reply before restart")
            && hub.state.store.lock().replica_complete(&advisor_tid)?
    );

    // Simulate `vm` restarting: `Worker` is now `Running` with a new item, `Advisor` is `Idle`
    // with a second reply, and `hub`'s peer cursor is invalidated (`rebase` / full resync) so
    // `apply_snapshot` defers `Advisor` (`is_deferred = true`) while holding `peer.syncing`
    // blocked on `Worker`'s `ItemsSince`!
    {
        let mut vm_store = vm.state.store.lock();
        let mut w = vm_store.thread(&worker_tid)?;
        w.status = crate::model::Status::Running;
        vm_store.save_thread(&w)?;
        vm_store.event(&json!({
            "threadId": worker_tid,
            "kind": "item",
            "item": {
                "id": "worker-item-1",
                "threadId": worker_tid,
                "kind": "assistant",
                "state": "running",
                "text": "heavy worker stream"
            }
        }))?;
        vm_store.event(&json!({
            "threadId": advisor_tid,
            "kind": "item",
            "item": {
                "id": "advisor-reply-2",
                "threadId": advisor_tid,
                "kind": "assistant",
                "state": "complete",
                "text": "Fresh Advisor reply before restart"
            }
        }))?;
    }
    // Clear `peer_cursor` so `sync()` takes a fresh post-restart `Snapshot`, marking idle
    // `Advisor` deferred while `peer.syncing` blocks on `Running Worker`.
    hub.state
        .store
        .lock()
        .conn
        .execute("DELETE FROM peer_cursors WHERE host=?1", [&vm_host])?;
    hub.state.view.lock().selected = Some(worker_tid.clone());
    peer.synced.store(false, Ordering::SeqCst);

    let entered_wait = entered_worker_fetch.notified();
    crate::peers::spawn_sync(&hub, &vm_host);
    tokio::time::timeout(Duration::from_secs(5), entered_wait)
        .await
        .context("peers::sync never reached gated Running Worker fetch")?;
    assert!(
        hub.state
            .store
            .lock()
            .replica_deferred(&advisor_tid)?
            .is_some(),
        "idle Advisor replica is deferred while eager Running Worker syncs"
    );

    // `transcript_page` for `Advisor` must return immediately from cached items (`stale` set)
    // instead of hanging behind `peer.syncing`!
    let immediate_page = tokio::time::timeout(
        Duration::from_millis(250),
        crate::session::transcript_page(&hub, advisor_tid.clone(), None),
    )
    .await
    .context("transcript_page blocked behind peer.syncing!")??;
    let immediate_str = serde_json::to_string(&immediate_page)?;
    assert!(
        immediate_str.contains("Cached Advisor reply before restart")
            && immediate_page["stale"]["state"] == "syncing",
        "immediate transcript_page must serve cached items with stale marker: {immediate_str}"
    );

    // Once `Running Worker` finishes and `peers::sync()` releases `peer.syncing`, the reread
    // triggered by `river-pilot-peer-synced` catches up `Advisor`'s deferred delta cleanly.
    release_worker_fetch.notify_waiters();
    let sync_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !peer.synced() && tokio::time::Instant::now() < sync_deadline {
        release_worker_fetch.notify_waiters();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        peer.synced(),
        "post-restart sync must finish once worker fetch releases"
    );

    let caught_up_page = crate::session::transcript_page(&hub, advisor_tid.clone(), None).await?;
    let caught_up_str = serde_json::to_string(&caught_up_page)?;
    assert!(
        caught_up_str.contains("Fresh Advisor reply before restart")
            && caught_up_page["stale"].is_null()
            && hub
                .state
                .store
                .lock()
                .replica_deferred(&advisor_tid)?
                .is_none()
            && hub.state.store.lock().replica_complete(&advisor_tid)?,
        "follow-up transcript_page after peer sync must catch up deferred items: {caught_up_str}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn synced_contended_window_read_serves_cached_stale_and_emits_transcript_stale_plus_backoff()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    struct GatedOrFailingSession {
        owner: Core,
        hub_host: String,
        gated_tid: String,
        fail_tid: String,
        should_fail: Arc<AtomicBool>,
        fail_calls: Arc<std::sync::atomic::AtomicUsize>,
        in_flight: Arc<std::sync::atomic::AtomicUsize>,
        gate: tokio::sync::watch::Receiver<bool>,
    }
    impl Session for GatedOrFailingSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let is_gated = matches!(
                &request,
                Request::ItemsSince { thread_id, .. } if thread_id == &self.gated_tid
            );
            let is_fail_target = matches!(
                &request,
                Request::ItemsSince { thread_id, .. } if thread_id == &self.fail_tid
            );
            let should_fail = self.should_fail.clone();
            let fail_calls = self.fail_calls.clone();
            let in_flight = self.in_flight.clone();
            let mut gate = self.gate.clone();
            let owner = self.owner.clone();
            let hub_host = self.hub_host.clone();
            Box::pin(async move {
                if is_fail_target {
                    fail_calls.fetch_add(1, Ordering::SeqCst);
                    in_flight.fetch_add(1, Ordering::SeqCst);
                    let _ = gate.wait_for(|open| *open).await;
                    if should_fail.load(Ordering::SeqCst) {
                        bail!("owner fetch failed");
                    }
                }
                if is_gated {
                    in_flight.fetch_add(1, Ordering::SeqCst);
                    let _ = gate.wait_for(|open| *open).await;
                }
                crate::session::handle(&owner, Actor::Peer(hub_host), request).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::SNAPSHOT_SINCE]
                }
            })
        }
    }

    #[derive(Default)]
    struct CapturedEvents(Mutex<Vec<(String, Value)>>);
    impl Events for CapturedEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
        fn emit_from(&self, _: &str, name: &str, payload: Value) -> Result<()> {
            self.emit(name, payload)
        }
    }

    let events = Arc::new(CapturedEvents::default());
    let (_hub_root, base_hub) = crate::session_tests::core()?;
    let hub = Core::new(
        base_hub.state.clone(),
        events.clone(),
        Arc::new(NoopPlatform),
    );
    let (_vm_root, vm) = crate::session_tests::core()?;
    let vm_host = vm.state.host.clone();

    let open_tid = thread(&vm, "Open Thread")?;
    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "open-1",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Cached reply"
        }
    }))?;
    let big_tid = thread(&vm, "Big Thread")?;
    let fail_tid = thread(&vm, "Failing Thread")?;

    let should_fail = Arc::new(AtomicBool::new(false));
    let fail_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(true);
    let peer = Arc::new(Peer::new(
        vm_host.clone(),
        "devbox".into(),
        Arc::new(GatedOrFailingSession {
            owner: vm.clone(),
            hub_host: hub.state.host.clone(),
            gated_tid: big_tid.clone(),
            fail_tid: fail_tid.clone(),
            should_fail: should_fail.clone(),
            fail_calls: fail_calls.clone(),
            in_flight: in_flight.clone(),
            gate: gate_rx,
        }),
    ));
    hub.state.peers.register(peer.clone())?;

    crate::peers::sync(&hub, &peer, 0).await?;
    let _ = crate::session::transcript_page(&hub, open_tid.clone(), None).await?;
    assert!(peer.synced());

    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "open-2",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Arrived while big fetch held peer.syncing"
        }
    }))?;
    vm.state.store.lock().event(&json!({
        "threadId": big_tid,
        "kind": "item",
        "item": {
            "id": "big-1",
            "threadId": big_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Slow history"
        }
    }))?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&open_tid)?;
        store.replica_clear_complete(&open_tid)?;
        store.replica_defer(vec![(open_tid.clone(), cu)])?;
        store.replica_clear_complete(&big_tid)?;
        store.replica_clear_complete(&fail_tid)?;
    }

    in_flight.store(0, Ordering::SeqCst);
    let _ = gate_tx.send(false);
    let big_read = {
        let hub = hub.clone();
        let big_tid = big_tid.clone();
        tokio::spawn(async move { crate::replica::complete_before_read(&hub, &big_tid).await })
    };
    while in_flight.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    events.0.lock().clear();

    let cached = tokio::time::timeout(
        Duration::from_millis(250),
        crate::session::transcript_page(&hub, open_tid.clone(), None),
    )
    .await
    .context("synced window read blocked behind peer.syncing")??;
    assert_eq!(cached["stale"]["state"], "fetching");
    assert_eq!(cached["stale"]["host"], "devbox");
    assert_eq!(cached["items"].as_array().unwrap().len(), 1);

    let _ = gate_tx.send(true);
    big_read.await??;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !events.0.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &open_tid))
    }) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "background completion must emit transcript-stale once peer.syncing frees"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let fresh = crate::session::transcript_page(&hub, open_tid.clone(), None).await?;
    assert!(fresh["stale"].is_null());
    assert!(serde_json::to_string(&fresh)?.contains("Arrived while big fetch held peer.syncing"));

    vm.state.store.lock().event(&json!({
        "threadId": fail_tid,
        "kind": "item",
        "item": {
            "id": "fail-recovered-1",
            "threadId": fail_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Recovered after backoff"
        }
    }))?;
    should_fail.store(true, Ordering::SeqCst);
    fail_calls.store(0, Ordering::SeqCst);
    in_flight.store(0, Ordering::SeqCst);
    events.0.lock().clear();
    let _ = gate_tx.send(false);
    let short_backoff = Duration::from_millis(80);
    let mut ended =
        crate::replica::start_completion_with_backoff(&hub, &peer, &fail_tid, false, short_backoff);
    while in_flight.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(crate::replica::start_completion_with_backoff(
        &hub,
        &peer,
        &fail_tid,
        true,
        short_backoff,
    ));
    let _ = gate_tx.send(true);
    tokio::time::timeout(Duration::from_secs(5), ended.wait_for(|done| *done)).await??;
    assert_eq!(fail_calls.load(Ordering::SeqCst), 1);
    let backoff_ended =
        crate::replica::start_completion_with_backoff(&hub, &peer, &fail_tid, true, short_backoff);
    assert!(
        *backoff_ended.borrow(),
        "retry within backoff must return immediately without spawning a fetch"
    );
    assert_eq!(fail_calls.load(Ordering::SeqCst), 1);

    should_fail.store(false, Ordering::SeqCst);
    let recovery_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !events.0.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &fail_tid))
    }) {
        assert!(
            tokio::time::Instant::now() < recovery_deadline,
            "failed background completion must retry and emit transcript-stale once backoff expires"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let recovered = crate::session::transcript_page(&hub, fail_tid.clone(), None).await?;
    assert!(recovered["stale"].is_null());
    assert!(serde_json::to_string(&recovered)?.contains("Recovered after backoff"));
    Ok(())
}

struct GatedPeerFixture {
    roots: (tempfile::TempDir, tempfile::TempDir),
    hub: Core,
    vm: Core,
    peer: Arc<Peer>,
    open_tid: String,
    events: Arc<Mutex<Vec<(String, Value)>>>,
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    gate_tx: tokio::sync::watch::Sender<bool>,
}

async fn gated_open_peer_fixture() -> Result<GatedPeerFixture> {
    struct GatedOwnerSession {
        owner: Core,
        hub_host: String,
        target_tid: String,
        in_flight: Arc<std::sync::atomic::AtomicUsize>,
        gate: tokio::sync::watch::Receiver<bool>,
    }
    impl Session for GatedOwnerSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let is_target = matches!(
                &request,
                Request::ItemsSince { thread_id, .. } if thread_id == &self.target_tid
            );
            let in_flight = self.in_flight.clone();
            let mut gate = self.gate.clone();
            let owner = self.owner.clone();
            let hub_host = self.hub_host.clone();
            Box::pin(async move {
                if is_target {
                    in_flight.fetch_add(1, Ordering::SeqCst);
                    let _ = gate.wait_for(|open| *open).await;
                }
                crate::session::handle(&owner, Actor::Peer(hub_host), request).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::SNAPSHOT_SINCE]
                }
            })
        }
    }

    struct CapturedEvents(Arc<Mutex<Vec<(String, Value)>>>);
    impl Events for CapturedEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
        fn emit_from(&self, _: &str, name: &str, payload: Value) -> Result<()> {
            self.emit(name, payload)
        }
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let (hub_root, base_hub) = crate::session_tests::core()?;
    let hub = Core::new(
        base_hub.state.clone(),
        Arc::new(CapturedEvents(events.clone())),
        Arc::new(NoopPlatform),
    );
    let (vm_root, vm) = crate::session_tests::core()?;
    let open_tid = thread(&vm, "Running Open")?;
    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "seed-1",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Seed"
        }
    }))?;

    let in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(true);
    let peer = Arc::new(Peer::new(
        vm.state.host.clone(),
        "devbox".into(),
        Arc::new(GatedOwnerSession {
            owner: vm.clone(),
            hub_host: hub.state.host.clone(),
            target_tid: open_tid.clone(),
            in_flight: in_flight.clone(),
            gate: gate_rx,
        }),
    ));
    hub.state.peers.register(peer.clone())?;
    crate::peers::sync(&hub, &peer, 0).await?;
    let _ = crate::session::transcript_page(&hub, open_tid.clone(), None).await?;
    Ok(GatedPeerFixture {
        roots: (hub_root, vm_root),
        hub,
        vm,
        peer,
        open_tid,
        events,
        in_flight,
        gate_tx,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn re_deferral_after_syncing_releases_still_emits_transcript_stale() -> Result<()> {
    let GatedPeerFixture {
        roots,
        hub,
        vm,
        peer,
        open_tid,
        events,
        in_flight,
        gate_tx,
    } = gated_open_peer_fixture().await?;

    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "committed-1",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Committed before re-deferral"
        }
    }))?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&open_tid)?;
        store.replica_clear_complete(&open_tid)?;
        store.replica_defer(vec![(open_tid.clone(), cu)])?;
    }

    in_flight.store(0, Ordering::SeqCst);
    let _ = gate_tx.send(false);
    let mut ended = crate::replica::start_completion(&hub, &peer, &open_tid, true);
    while in_flight.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    events.lock().clear();
    let re_defer_hub = hub.clone();
    let re_defer_peer = peer.clone();
    let re_defer_tid = open_tid.clone();
    let re_defer = tokio::task::spawn_blocking(move || -> Result<()> {
        let _hold_completing = re_defer_peer.completing.lock();
        let _ = gate_tx.send(true);
        let release_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while re_defer_peer.syncing.try_lock().is_err() {
            assert!(
                std::time::Instant::now() < release_deadline,
                "complete_from must finish and release peer.syncing"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        re_defer_hub
            .state
            .store
            .lock()
            .replica_clear_complete(&re_defer_tid)?;
        assert!(
            !re_defer_hub
                .state
                .store
                .lock()
                .replica_complete(&re_defer_tid)?
        );
        Ok(())
    });
    re_defer.await??;

    tokio::time::timeout(Duration::from_secs(5), ended.wait_for(|done| *done)).await??;
    assert!(
        events.lock().iter().any(|(name, payload)| {
            name == crate::peers::TRANSCRIPT_STALE
                && payload["threads"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == &open_tid))
        }),
        "committed background completion must emit transcript-stale even if a subsequent pass re-deferred the replica"
    );
    drop(roots);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_read_completing_awaited_fetch_still_emits_transcript_stale() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let GatedPeerFixture {
        roots,
        hub,
        vm,
        open_tid,
        events,
        in_flight,
        gate_tx,
        ..
    } = gated_open_peer_fixture().await?;

    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "agent-overlap-1",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Fetched by overlapping agent read"
        }
    }))?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&open_tid)?;
        store.replica_clear_complete(&open_tid)?;
        store.replica_defer(vec![(open_tid.clone(), cu)])?;
    }
    in_flight.store(0, Ordering::SeqCst);
    let _ = gate_tx.send(false);
    let agent_hub = hub.clone();
    let agent_tid = open_tid.clone();
    let agent_read =
        tokio::spawn(
            async move { crate::replica::complete_before_read(&agent_hub, &agent_tid).await },
        );
    while in_flight.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    events.lock().clear();

    let cached_during_agent_fetch =
        crate::session::transcript_page(&hub, open_tid.clone(), None).await?;
    assert_eq!(cached_during_agent_fetch["stale"]["state"], "fetching");
    assert!(
        !serde_json::to_string(&cached_during_agent_fetch)?
            .contains("Fetched by overlapping agent read")
    );

    let _ = gate_tx.send(true);
    agent_read.await??;

    let overlap_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !events.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &open_tid))
    }) {
        assert!(
            tokio::time::Instant::now() < overlap_deadline,
            "window must receive transcript-stale when an overlapping agent read completed the fetch"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let fresh_after_agent_fetch =
        crate::session::transcript_page(&hub, open_tid.clone(), None).await?;
    assert!(fresh_after_agent_fetch["stale"].is_null());
    assert!(
        serde_json::to_string(&fresh_after_agent_fetch)?
            .contains("Fetched by overlapping agent read")
    );
    drop(roots);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_transcript_page_waits_for_contended_owner_and_returns_complete_history() -> Result<()>
{
    crate::peers::copy_items_in_this_test();
    let GatedPeerFixture {
        roots,
        hub,
        vm,
        peer,
        open_tid,
        in_flight,
        gate_tx,
        ..
    } = gated_open_peer_fixture().await?;

    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "cli-complete-1",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "CLI sees complete history"
        }
    }))?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&open_tid)?;
        store.replica_clear_complete(&open_tid)?;
        store.replica_defer(vec![(open_tid.clone(), cu)])?;
    }

    let sync_hold = peer.syncing.clone().lock_owned().await;
    in_flight.store(0, Ordering::SeqCst);
    let _ = gate_tx.send(false);

    let cli_request: Request = serde_json::from_value(json!({
        "request": "transcript_page",
        "threadId": open_tid,
        "before": Value::Null,
    }))?;
    let cli_hub = hub.clone();
    let cli_read =
        tokio::spawn(
            async move { crate::session::handle(&cli_hub, Actor::User, cli_request).await },
        );

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !cli_read.is_finished(),
        "CLI transcript_page must wait on contended peer.syncing instead of returning cached history"
    );

    drop(sync_hold);
    while in_flight.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(
        !cli_read.is_finished(),
        "CLI transcript_page must wait past READ_WAIT for slow owner completion"
    );

    let _ = gate_tx.send(true);
    let page = cli_read.await??;
    assert!(page["stale"].is_null());
    assert!(serde_json::to_string(&page)?.contains("CLI sees complete history"));
    drop(roots);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn backoff_retry_reaches_replacement_peer_session() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    struct CountingOwnerSession {
        owner: Core,
        hub_host: String,
        fail: bool,
        connected: AtomicBool,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Session for CountingOwnerSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let is_items = matches!(&request, Request::ItemsSince { .. });
            let fail = self.fail;
            let calls = self.calls.clone();
            let owner = self.owner.clone();
            let hub_host = self.hub_host.clone();
            Box::pin(async move {
                if is_items {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if fail {
                        bail!("old session closed");
                    }
                }
                crate::session::handle(&owner, Actor::Peer(hub_host), request).await
            })
        }
        fn connected(&self) -> bool {
            self.connected.load(Ordering::Relaxed)
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::SNAPSHOT_SINCE]
                }
            })
        }
    }

    struct CapturedEvents(Arc<Mutex<Vec<(String, Value)>>>);
    impl Events for CapturedEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
        fn emit_from(&self, _: &str, name: &str, payload: Value) -> Result<()> {
            self.emit(name, payload)
        }
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let (_hub_root, base_hub) = crate::session_tests::core()?;
    let hub = Core::new(
        base_hub.state.clone(),
        Arc::new(CapturedEvents(events.clone())),
        Arc::new(NoopPlatform),
    );
    let (_vm_root, vm) = crate::session_tests::core()?;
    let tid = thread(&vm, "Replaced Peer Thread")?;
    vm.state.store.lock().event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "seed-1",
            "threadId": tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Seed"
        }
    }))?;

    let old_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let old_session = Arc::new(CountingOwnerSession {
        owner: vm.clone(),
        hub_host: hub.state.host.clone(),
        fail: true,
        connected: AtomicBool::new(true),
        calls: old_calls.clone(),
    });
    let old_peer = Arc::new(Peer::new(
        vm.state.host.clone(),
        "devbox".into(),
        old_session.clone(),
    ));
    hub.state.peers.register(old_peer.clone())?;
    crate::peers::sync(&hub, &old_peer, 0).await?;

    vm.state.store.lock().event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "after-replace-1",
            "threadId": tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Fetched from replacement peer"
        }
    }))?;
    hub.state.store.lock().replica_clear_complete(&tid)?;

    old_calls.store(0, Ordering::SeqCst);
    let short_backoff = Duration::from_millis(120);
    let mut ended =
        crate::replica::start_completion_with_backoff(&hub, &old_peer, &tid, true, short_backoff);
    tokio::time::timeout(Duration::from_secs(5), ended.wait_for(|done| *done)).await??;
    assert_eq!(old_calls.load(Ordering::SeqCst), 1);

    old_session.connected.store(false, Ordering::Relaxed);
    let new_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let new_peer = Arc::new(Peer::new(
        vm.state.host.clone(),
        "devbox".into(),
        Arc::new(CountingOwnerSession {
            owner: vm.clone(),
            hub_host: hub.state.host.clone(),
            fail: false,
            connected: AtomicBool::new(true),
            calls: new_calls.clone(),
        }),
    ));
    new_peer.synced.store(true, Ordering::Relaxed);
    hub.state.peers.admit(new_peer.clone()).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !events.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &tid))
    }) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "post-backoff retry must reach replacement peer session and emit transcript-stale"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        old_calls.load(Ordering::SeqCst),
        1,
        "stale replaced session must not be called again"
    );
    assert!(
        new_calls.load(Ordering::SeqCst) >= 1,
        "replacement peer session must serve the retry"
    );
    let page = crate::session::transcript_page(&hub, tid, None).await?;
    assert!(page["stale"].is_null());
    assert!(serde_json::to_string(&page)?.contains("Fetched from replacement peer"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn completion_landing_at_read_wait_timeout_still_emits_transcript_stale() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let GatedPeerFixture {
        roots,
        hub,
        vm,
        open_tid,
        events,
        in_flight,
        gate_tx,
        ..
    } = gated_open_peer_fixture().await?;

    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "timeout-race-1",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Landed right at timeout"
        }
    }))?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&open_tid)?;
        store.replica_clear_complete(&open_tid)?;
        store.replica_defer(vec![(open_tid.clone(), cu)])?;
    }

    in_flight.store(0, Ordering::SeqCst);
    let _ = gate_tx.send(false);
    events.lock().clear();

    let wait_hub = hub.clone();
    let wait_tid = open_tid.clone();
    let waiter = tokio::spawn(async move {
        crate::replica::complete_before_read_with_waits(
            &wait_hub,
            &wait_tid,
            Duration::from_millis(25),
            Duration::from_millis(25),
        )
        .await
    });
    while in_flight.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    tokio::time::sleep(Duration::from_millis(45)).await;
    let _ = gate_tx.send(true);
    waiter.await??;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !events.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &open_tid))
    }) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "completion landing at the bounded-wait timeout must still emit transcript-stale"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(roots);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn copying_fork_inline_window_read_does_not_emit_transcript_stale() -> Result<()> {
    let GatedPeerFixture {
        roots,
        hub,
        vm,
        peer,
        open_tid,
        events,
        ..
    } = gated_open_peer_fixture().await?;

    vm.state.store.lock().conn.execute(
        "UPDATE threads
            SET body = json_set(
                body,
                '$.forkedFrom', json('{\"threadId\":\"00000000-0000-4000-8000-000000000001\",\"eventSeq\":1}'),
                '$.setup', json('{\"state\":\"preparing\",\"detail\":\"Copying history\"}'),
                '$.rev', coalesce(json_extract(body, '$.rev'), 0) + 1
            )
            WHERE id = ?1",
        [&open_tid],
    )?;
    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "fork-item-2",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Copied chunk"
        }
    }))?;
    crate::peers::sync(&hub, &peer, peer.generation.load(Ordering::Relaxed)).await?;
    let hub_thread = hub
        .state
        .store
        .lock()
        .find_thread(&open_tid)?
        .context("fork replica present")?;
    assert!(crate::fork::copying(&hub_thread));
    assert!(!hub.state.store.lock().replica_complete(&open_tid)?);

    events.lock().clear();
    let page = crate::session::transcript_page(&hub, open_tid.clone(), None).await?;
    assert!(serde_json::to_string(&page)?.contains("Copied chunk"));
    assert!(
        !hub.state.store.lock().replica_complete(&open_tid)?,
        "copying fork must remain marked incomplete while copying"
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !events
            .lock()
            .iter()
            .any(|(name, _)| name == crate::peers::TRANSCRIPT_STALE),
        "fast inline completion of a copying fork must not emit transcript-stale or trigger a reread loop"
    );
    drop(roots);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn synchronous_completion_during_backoff_emits_transcript_stale_when_backoff_ends()
-> Result<()> {
    crate::peers::copy_items_in_this_test();
    struct ToggleFailSession {
        owner: Core,
        hub_host: String,
        should_fail: Arc<AtomicBool>,
    }
    impl Session for ToggleFailSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let is_items = matches!(&request, Request::ItemsSince { .. });
            let should_fail = self.should_fail.clone();
            let owner = self.owner.clone();
            let hub_host = self.hub_host.clone();
            Box::pin(async move {
                if is_items && should_fail.load(Ordering::SeqCst) {
                    bail!("transient owner fetch error");
                }
                crate::session::handle(&owner, Actor::Peer(hub_host), request).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::SNAPSHOT_SINCE]
                }
            })
        }
    }

    struct CapturedEvents(Arc<Mutex<Vec<(String, Value)>>>);
    impl Events for CapturedEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            self.0.lock().push((name.to_owned(), payload));
            Ok(())
        }
        fn emit_from(&self, _: &str, name: &str, payload: Value) -> Result<()> {
            self.emit(name, payload)
        }
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let (_hub_root, base_hub) = crate::session_tests::core()?;
    let hub = Core::new(
        base_hub.state.clone(),
        Arc::new(CapturedEvents(events.clone())),
        Arc::new(NoopPlatform),
    );
    let (_vm_root, vm) = crate::session_tests::core()?;
    let tid = thread(&vm, "Backoff Sync Recovery")?;
    vm.state.store.lock().event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "seed-1",
            "threadId": tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Seed"
        }
    }))?;

    let should_fail = Arc::new(AtomicBool::new(false));
    let peer = Arc::new(Peer::new(
        vm.state.host.clone(),
        "devbox".into(),
        Arc::new(ToggleFailSession {
            owner: vm.clone(),
            hub_host: hub.state.host.clone(),
            should_fail: should_fail.clone(),
        }),
    ));
    hub.state.peers.register(peer.clone())?;
    crate::peers::sync(&hub, &peer, 0).await?;
    let _ = crate::session::transcript_page(&hub, tid.clone(), None).await?;

    vm.state.store.lock().event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "sync-recovered-1",
            "threadId": tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Completed by CLI during backoff"
        }
    }))?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&tid)?;
        store.replica_clear_complete(&tid)?;
        store.replica_defer(vec![(tid.clone(), cu)])?;
    }

    should_fail.store(true, Ordering::SeqCst);
    let short_backoff = Duration::from_millis(160);
    let mut ended =
        crate::replica::start_completion_with_backoff(&hub, &peer, &tid, false, short_backoff);
    tokio::time::timeout(Duration::from_secs(5), ended.wait_for(|done| *done)).await??;

    should_fail.store(false, Ordering::SeqCst);
    events.lock().clear();
    let cli_page = crate::session::handle(
        &hub,
        Actor::User,
        Request::TranscriptPage {
            thread_id: tid.clone(),
            before: None,
            allow_stale: false,
            lean: false,
        },
    )
    .await?;
    assert!(cli_page["stale"].is_null());
    assert!(serde_json::to_string(&cli_page)?.contains("Completed by CLI during backoff"));
    assert!(hub.state.store.lock().replica_complete(&tid)?);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !events.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &tid))
    }) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "window must receive transcript-stale when backoff expires after synchronous completion"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_window_connecting_before_completion_still_gets_transcript_stale() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let GatedPeerFixture {
        roots,
        hub,
        vm,
        open_tid,
        events,
        in_flight,
        gate_tx,
        ..
    } = gated_open_peer_fixture().await?;

    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "legacy-race-1",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Landed after a legacy window connected"
        }
    }))?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&open_tid)?;
        store.replica_clear_complete(&open_tid)?;
        store.replica_defer(vec![(open_tid.clone(), cu)])?;
    }

    in_flight.store(0, Ordering::SeqCst);
    let _ = gate_tx.send(false);
    events.lock().clear();

    crate::replica::complete_before_read_with_waits(
        &hub,
        &open_tid,
        Duration::from_millis(25),
        Duration::from_millis(25),
    )
    .await?;
    assert_eq!(in_flight.load(Ordering::SeqCst), 1);
    let page = crate::session::transcript_page(&hub, open_tid.clone(), None).await?;
    assert!(serde_json::to_string(&page)?.contains("Seed"));

    let legacy = crate::app::LegacyStaleWindowGuard::track(&hub);
    let _ = gate_tx.send(true);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !events.lock().iter().any(|(name, payload)| {
        name == crate::peers::TRANSCRIPT_STALE
            && payload["threads"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == &open_tid))
    }) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "a legacy window connecting before completion must not suppress transcript-stale for capable windows"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(legacy);
    drop(roots);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn copying_fork_slow_window_read_does_not_emit_transcript_stale() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    let GatedPeerFixture {
        roots,
        hub,
        vm,
        peer,
        open_tid,
        events,
        in_flight,
        gate_tx,
    } = gated_open_peer_fixture().await?;

    vm.state.store.lock().conn.execute(
        "UPDATE threads
            SET body = json_set(
                body,
                '$.forkedFrom', json('{\"threadId\":\"00000000-0000-4000-8000-000000000001\",\"eventSeq\":1}'),
                '$.setup', json('{\"state\":\"preparing\",\"detail\":\"Copying history\"}'),
                '$.rev', coalesce(json_extract(body, '$.rev'), 0) + 1
            )
            WHERE id = ?1",
        [&open_tid],
    )?;
    vm.state.store.lock().event(&json!({
        "threadId": open_tid,
        "kind": "item",
        "item": {
            "id": "fork-item-2",
            "threadId": open_tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Copied chunk"
        }
    }))?;
    crate::peers::sync(&hub, &peer, peer.generation.load(Ordering::Relaxed)).await?;
    let hub_thread = hub
        .state
        .store
        .lock()
        .find_thread(&open_tid)?
        .context("fork replica present")?;
    assert!(crate::fork::copying(&hub_thread));
    assert!(!hub.state.store.lock().replica_complete(&open_tid)?);

    in_flight.store(0, Ordering::SeqCst);
    let _ = gate_tx.send(false);
    events.lock().clear();

    let wait_hub = hub.clone();
    let wait_tid = open_tid.clone();
    let waiter = tokio::spawn(async move {
        crate::replica::complete_before_read_with_waits(
            &wait_hub,
            &wait_tid,
            Duration::from_millis(25),
            Duration::from_millis(25),
        )
        .await
    });
    while in_flight.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    waiter.await??;
    let _ = gate_tx.send(true);
    while peer.completing.lock().contains_key(&open_tid) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(
        !events
            .lock()
            .iter()
            .any(|(name, _)| name == crate::peers::TRANSCRIPT_STALE),
        "a read of a copying fork slower than the bounded wait must not emit transcript-stale"
    );
    assert_eq!(
        in_flight.load(Ordering::SeqCst),
        1,
        "a read of a copying fork slower than the bounded wait must fetch once"
    );
    assert!(!hub.state.store.lock().replica_complete(&open_tid)?);
    drop(roots);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn failing_background_completion_stops_retrying_after_attempt_cap() -> Result<()> {
    crate::peers::copy_items_in_this_test();
    struct FailingItemsSession {
        owner: Core,
        hub_host: String,
        should_fail: Arc<AtomicBool>,
        failed_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Session for FailingItemsSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let is_items = matches!(&request, Request::ItemsSince { .. });
            let should_fail = self.should_fail.clone();
            let failed_calls = self.failed_calls.clone();
            let owner = self.owner.clone();
            let hub_host = self.hub_host.clone();
            Box::pin(async move {
                if is_items && should_fail.load(Ordering::SeqCst) {
                    failed_calls.fetch_add(1, Ordering::SeqCst);
                    bail!("owner fetch always fails");
                }
                crate::session::handle(&owner, Actor::Peer(hub_host), request).await
            })
        }
        fn connected(&self) -> bool {
            true
        }
        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {
                    "capabilities": [crate::link::SNAPSHOT_SINCE]
                }
            })
        }
    }

    let (_hub_root, hub) = crate::session_tests::core()?;
    let (_vm_root, vm) = crate::session_tests::core()?;
    let tid = thread(&vm, "Always Failing")?;
    vm.state.store.lock().event(&json!({
        "threadId": tid,
        "kind": "item",
        "item": {
            "id": "seed-1",
            "threadId": tid,
            "kind": "assistant",
            "state": "complete",
            "text": "Seed"
        }
    }))?;

    let should_fail = Arc::new(AtomicBool::new(false));
    let failed_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let peer = Arc::new(Peer::new(
        vm.state.host.clone(),
        "devbox".into(),
        Arc::new(FailingItemsSession {
            owner: vm.clone(),
            hub_host: hub.state.host.clone(),
            should_fail: should_fail.clone(),
            failed_calls: failed_calls.clone(),
        }),
    ));
    hub.state.peers.register(peer.clone())?;
    crate::peers::sync(&hub, &peer, 0).await?;
    {
        let mut store = hub.state.store.lock();
        let cu = store.replica_catch_up(&tid)?;
        store.replica_clear_complete(&tid)?;
        store.replica_defer(vec![(tid.clone(), cu)])?;
    }

    should_fail.store(true, Ordering::SeqCst);
    let backoff = Duration::from_millis(10);
    drop(crate::replica::start_completion_with_backoff(
        &hub, &peer, &tid, false, backoff,
    ));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while failed_calls.load(Ordering::SeqCst) < 5 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "background completion must retry up to the attempt cap"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(backoff * 20).await;
    assert_eq!(
        failed_calls.load(Ordering::SeqCst),
        5,
        "background completion must stop retrying after the attempt cap"
    );
    assert!(!hub.state.store.lock().replica_complete(&tid)?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn emit_hosts_never_publishes_stale_summary_after_newer_state() -> Result<()> {
    struct DynamicStateSession(Arc<parking_lot::Mutex<Value>>);
    impl Session for DynamicStateSession {
        fn request(
            &self,
            _request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async { bail!("unused") })
        }
        fn connected(&self) -> bool {
            self.0.lock()["state"] == "connected"
        }
        fn state(&self) -> Value {
            self.0.lock().clone()
        }
    }

    struct BlockingHostsEvents {
        recorded: parking_lot::Mutex<Vec<Value>>,
        first_entered: parking_lot::Mutex<Option<std::sync::mpsc::Sender<()>>>,
        release_first: parking_lot::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        second_recorded: parking_lot::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    }
    impl Events for BlockingHostsEvents {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            if name != "river-pilot-hosts" {
                return Ok(());
            }
            let state = payload["hosts"][0]["state"].as_str().unwrap_or("");
            if state == "connected"
                && let Some(entered) = self.first_entered.lock().take()
            {
                let _ = entered.send(());
                if let Some(release) = self.release_first.lock().take() {
                    let _ = release.recv_timeout(Duration::from_secs(5));
                }
            }
            let is_reconnecting = state == "reconnecting";
            self.recorded.lock().push(payload);
            if is_reconnecting && let Some(recorded) = self.second_recorded.lock().take() {
                let _ = recorded.send(());
            }
            Ok(())
        }
    }

    let (first_entered_tx, first_entered_rx) = std::sync::mpsc::channel();
    let (release_first_tx, release_first_rx) = std::sync::mpsc::channel();
    let (second_recorded_tx, second_recorded_rx) = std::sync::mpsc::channel();
    let events = Arc::new(BlockingHostsEvents {
        recorded: parking_lot::Mutex::new(Vec::new()),
        first_entered: parking_lot::Mutex::new(Some(first_entered_tx)),
        release_first: parking_lot::Mutex::new(Some(release_first_rx)),
        second_recorded: parking_lot::Mutex::new(Some(second_recorded_tx)),
    });
    let (_hub_root, base_hub) = crate::session_tests::core()?;
    let hub = Core::new(
        base_hub.state.clone(),
        events.clone(),
        Arc::new(NoopPlatform),
    );
    let session_state = Arc::new(parking_lot::Mutex::new(json!({
        "state": "connected",
        "data": "down",
        "quietSince": "2026-12-13T08:31:56.594712786+00:00"
    })));
    let peer = Arc::new(Peer::new(
        "peer-host-id".into(),
        "peer".into(),
        Arc::new(DynamicStateSession(session_state.clone())),
    ));
    hub.state.peers.register(peer)?;

    let (first_done_tx, first_done_rx) = std::sync::mpsc::channel();
    let first_hub = hub.clone();
    let first = std::thread::spawn(move || {
        crate::peers::emit_hosts(&first_hub);
        let _ = first_done_tx.send(());
    });
    first_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first emit_hosts should reach Events::emit");

    *session_state.lock() = json!({
        "state": "reconnecting",
        "since": "2026-12-13T08:31:56.594712786+00:00",
        "attempts": 0,
        "error": "peer answered nothing for 15001 ms after a ping"
    });
    let (second_started_tx, second_started_rx) = std::sync::mpsc::channel();
    let (second_done_tx, second_done_rx) = std::sync::mpsc::channel();
    let second_hub = hub.clone();
    let second = std::thread::spawn(move || {
        let _ = second_started_tx.send(());
        crate::peers::emit_hosts(&second_hub);
        let _ = second_done_tx.send(());
    });
    second_started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second emit_hosts thread should start");
    let _ = second_recorded_rx.recv_timeout(Duration::from_millis(300));
    let _ = release_first_tx.send(());

    first_done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("first emit_hosts thread deadlocked");
    second_done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("second emit_hosts thread deadlocked");
    first.join().expect("first emit_hosts thread panicked");
    second.join().expect("second emit_hosts thread panicked");

    let recorded = events.recorded.lock();
    let states: Vec<&str> = recorded
        .iter()
        .map(|payload| payload["hosts"][0]["state"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        states,
        vec!["connected", "reconnecting"],
        "emit_hosts must not publish a stale host summary after a newer transition"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn tail_sync_clears_link_catching_up_and_gap_since_on_dialed_peer() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let broadcast = Arc::new(crate::link::serve::Broadcast::default());
    let dir = tempfile::tempdir()?;
    let fail_once = dir.path().join("fail-once");
    let hold_sync = dir.path().join("hold-sync");
    fs_err::write(&fail_once, "1")?;
    fs_err::write(&hold_sync, "1")?;

    let script = format!(
        r#"
read line
role=$(printf '%s' "$line" | sed -n 's/.*"role":"\([^"]*\)".*/\1/p')
client=$(printf '%s' "$line" | sed -n 's/.*"client":"\([^"]*\)".*/\1/p')
if [ "$role" = "control" ] && [ -f '{fail_once}' ]; then
  rm -f '{fail_once}'
  exit 1
fi
printf '{{"hello":{{"role":"%s","client":"%s","protocol":1,"host":"peer-sync-clear-id","name":"peer-box","version":"","instance":"i-peer","capabilities":["hosts","data_calls","host_run","peer_tail","pull"],"link_level":2,"shared":false}}}}\n' "$role" "$client"
while IFS= read -r next; do
  case "$next" in
    *'"ping":'*)
      seq=$(printf '%s' "$next" | sed -n 's/.*"seq":\([0-9]*\).*/\1/p')
      printf '{{"pong":{{"seq":%s}}}}\n' "$seq"
      ;;
    *'"request":"ping"'*)
      id=$(printf '%s' "$next" | sed -n 's/.*"call":{{"id":\([0-9]*\).*/\1/p')
      printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"sentAt":"2026-12-15T00:00:00Z"}}}}}}}}}}\n' "$id"
      ;;
    *'"call":"sync"'*)
      while [ -f '{hold_sync}' ]; do
        sleep 0.01
      done
      id=$(printf '%s' "$next" | sed -n 's/.*"call":{{"id":\([0-9]*\).*/\1/p')
      case "$next" in
        *'"boot":'*)
          printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"entries":[],"generation":"g1","through":1,"next":null,"requests":true,"warps":true,"needs":true,"emptyUnnamed":true,"boot":true,"emitSeq":1}}}}}}}}}}\n' "$id"
          ;;
        *)
          printf '{{"msg":{{"reply":{{"id":%s,"outcome":{{"ok":{{"entries":[],"generation":"g1","through":1,"more":false,"requests":false,"warps":false,"needs":false,"queuedAll":false,"inboxAll":false,"emitSeq":1}}}}}}}}}}\n' "$id"
          ;;
      esac
      ;;
  esac
done
"#,
        fail_once = fail_once.display(),
        hold_sync = hold_sync.display(),
    );

    dial(
        &core,
        broadcast,
        "peer-box",
        crate::link::Transport::Command {
            argv: vec!["/bin/sh".into(), "-c".into(), script],
        },
    );

    let client = core
        .state
        .peers
        .client("peer-box")
        .context("dialed peer-box link missing")?;

    let reconnecting_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while client.state()["state"] != "reconnecting" {
        anyhow::ensure!(
            tokio::time::Instant::now() < reconnecting_deadline,
            "link never entered reconnecting state: {}",
            client.state()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    client.reconnect_now();

    let catching_up_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(client.state()["state"] == "connected"
        && client.state()["data"] == "up"
        && client.state()["syncing"]["phase"] == "catching_up"
        && client.state()["gapSince"].is_string())
    {
        anyhow::ensure!(
            tokio::time::Instant::now() < catching_up_deadline,
            "link did not report catching_up + gapSince before tail_sync completed: {}",
            client.state()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    fs_err::remove_file(&hold_sync)?;

    let synced_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !core
        .state
        .peers
        .get("peer-sync-clear-id")
        .is_some_and(|peer| peer.synced())
    {
        anyhow::ensure!(
            tokio::time::Instant::now() < synced_deadline,
            "peer never finished tail_sync"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let cleared_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let link_state = client.state();
        if link_state.get("syncing").is_none() && link_state.get("gapSince").is_none() {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < cleared_deadline,
            "syncing and gapSince must be cleared once tail_sync completes: {link_state}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let summary = core.state.peers.summary();
    assert_eq!(summary.len(), 1);
    assert!(summary[0].get("syncing").is_none(), "summary: {summary:?}");
    assert!(summary[0].get("gapSince").is_none(), "summary: {summary:?}");

    let links = core.state.peers.dialed();
    core.state.peers.hang_up("peer-box");
    for link in links {
        tokio::time::timeout(Duration::from_secs(5), link.ended())
            .await
            .context("dialed link did not end")?;
    }
    Ok(())
}
