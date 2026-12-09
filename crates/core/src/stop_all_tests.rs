use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use river_pilot_harness::{Event, Item, Status as HarnessStatus};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;

use crate::{
    action::{Action, Actor, dispatch},
    agent::forward,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    delegation::{Caller, PeerKind, RequestState},
    model::{Status, Workspace},
    queue::{Delivery, QueueState, RequestOrigin},
    sleep::interrupted,
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

pub(crate) fn create(store: &mut Store, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    store.create(
        &id,
        title,
        Workspace {
            cwd: "/tmp".into(),
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    Ok(id)
}

/// A thread the last shutdown found mid-turn, as `Store::open` records it.
pub(crate) fn running(store: &mut Store, id: &str) -> Result<()> {
    let (message, _) = store.enqueue_request(
        id,
        "Do work".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    store.claim_queued(id, Some(&message.id))?;
    store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Do work"}]}}))?;
    store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
    Ok(())
}

pub(crate) fn core(root: &Path) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        locked_store(root)?,
        Config::default(),
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

#[test]
fn a_restart_marks_running_threads_interrupted_and_leaves_stopped_held_and_sleeping_alone()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let plain = create(&mut store, "Plain")?;
    let held = create(&mut store, "Held")?;
    let asleep = create(&mut store, "Asleep")?;
    let stopped_by_all = create(&mut store, "Stopped by all")?;
    for id in [&plain, &held, &asleep, &stopped_by_all] {
        running(&mut store, id)?;
    }
    store.patch(json!({"id": held, "hold": "Leave it"}))?;
    let mut thread = store.thread(&stopped_by_all)?;
    thread.stopped_by_all = true;
    store.save_thread(&thread)?;
    drop(store);

    let store = Store::open(root.path())?;
    let thread = store.thread(&plain)?;
    assert_eq!(thread.status, Status::Disconnected);
    assert!(interrupted(&thread));
    assert!(!interrupted(&store.thread(&held)?));
    assert!(!interrupted(&store.thread(&stopped_by_all)?));
    let mut sleeping = store.thread(&asleep)?;
    sleeping.sleep = Some(crate::model::ThreadSleep {
        until: "2099-01-01T00:00:00Z".into(),
        reminder: "later".into(),
        pending: false,
        tick: false,
    });
    assert!(!interrupted(&sleeping));
    Ok(())
}

#[tokio::test]
async fn startup_resumes_interrupted_threads_but_not_those_stopped_by_stop_all() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let plain = create(&mut store, "Plain")?;
    let stopped = create(&mut store, "Stopped by all")?;
    running(&mut store, &plain)?;
    running(&mut store, &stopped)?;
    let mut thread = store.thread(&stopped)?;
    thread.stopped_by_all = true;
    store.save_thread(&thread)?;
    drop(store);

    let core = core(root.path())?;
    crate::sleep::resume_interrupted(&core)?;
    let store = core.state.store.lock();
    // The resumed thread has a recovery request queued or claimed; the
    // stopped one has nothing new.
    let recovery = |id: &str| -> Result<usize> {
        Ok(store
            .queued(Some(id))?
            .into_iter()
            .filter(|message| message.interrupted_at.is_some())
            .count())
    };
    assert!(recovery(&plain)? >= 1 || store.thread(&plain)?.status != Status::Disconnected);
    assert_eq!(recovery(&stopped)?, 0);
    assert_eq!(store.thread(&stopped)?.status, Status::Disconnected);
    Ok(())
}

#[tokio::test]
async fn stop_all_pauses_ticking_persistent_threads_and_resume_all_releases_only_those()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (ticking, stopped_by_hand, acting) = {
        let mut store = core.state.store.lock();
        let ticking = create(&mut store, "Ticking")?;
        let stopped_by_hand = create(&mut store, "Stopped by hand")?;
        let acting = create(&mut store, "Acts for you")?;
        for id in [&ticking, &stopped_by_hand, &acting] {
            store.set_persistent(
                id,
                Some(crate::model::Persistence {
                    tick_secs: 60,
                    failures: 0,
                    last_failure: None,
                }),
            )?;
            let mut thread = store.thread(id)?;
            store.arm_tick(&mut thread)?;
            store.save_thread(&thread)?;
        }
        store.pause_queue(&stopped_by_hand)?;
        let mut thread = store.thread(&acting)?;
        thread.delegate = true;
        store.save_thread(&thread)?;
        (ticking, stopped_by_hand, acting)
    };

    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    assert_eq!(result["paused"], 1, "{result}");
    {
        let store = core.state.store.lock();
        let thread = store.thread(&ticking)?;
        assert!(thread.queue_paused && thread.stopped_by_all);
        assert!(thread.sleep.is_none(), "the tick is disarmed");
        assert!(
            !store.thread(&acting)?.queue_paused,
            "acting threads were excluded"
        );
        assert!(!store.thread(&stopped_by_hand)?.stopped_by_all);
    }

    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: true,
        },
    )
    .await?;
    assert_eq!(result["paused"], 1, "{result}");
    assert!(core.state.store.lock().thread(&acting)?.stopped_by_all);

    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 2, "{result}");
    let store = core.state.store.lock();
    for id in [&ticking, &acting] {
        let thread = store.thread(id)?;
        assert!(!thread.queue_paused && !thread.stopped_by_all);
        assert!(
            thread.sleep.as_ref().is_some_and(|sleep| sleep.tick),
            "the tick is re-armed"
        );
    }
    // A thread the user stopped one at a time stays stopped.
    assert!(store.thread(&stopped_by_hand)?.queue_paused);
    Ok(())
}

#[test]
fn a_send_repeated_with_the_same_request_id_is_one_message() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Idempotent")?;
    let request = Uuid::new_v4().to_string();
    let (first, _) = store.enqueue_request(
        &id,
        "Hello".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        Some(request.clone()),
    )?;
    // The reply was lost on a dropped link; the client sends again.
    let (again, _) = store.enqueue_request(
        &id,
        "Hello".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        Some(request.clone()),
    )?;
    assert_eq!(again.id, first.id);
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    // Once delivered, a repeat is still answered, not re-queued.
    let claimed = store.claim_queued(&id, Some(&request))?.unwrap();
    store.event(&json!({
        "threadId": id,
        "kind": "item",
        "item": crate::action::user_item(&claimed, store.now()?),
    }))?;
    store
        .conn
        .execute("DELETE FROM queued_messages WHERE id=?1", [&request])?;
    let (delivered, _) = store.enqueue_request(
        &id,
        "Hello".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        Some(request.clone()),
    )?;
    assert_eq!(delivered.id, request);
    assert_eq!(store.queued(Some(&id))?.len(), 0);
    Ok(())
}

#[tokio::test]
async fn resume_all_recovers_a_turn_stop_all_cut_short_even_though_the_stop_left_it_idle()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Mid-turn")?;
        running(&mut store, &id)?;
        id
    };
    // No agent session is attached in this test, so `stop` reports nothing
    // to stop and the thread is set idle: the shape of a successful stop.
    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: true,
        },
    )
    .await?;
    assert_eq!(result["stopped"], 1, "{result}");
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Idle);
        assert!(thread.stopped_by_all && thread.interrupted_by_all);
    }
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 1, "{result}");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(!thread.stopped_by_all && !thread.interrupted_by_all);
    let recovery = store
        .queued(Some(&id))?
        .into_iter()
        .filter(|message| message.interrupted_at.is_some())
        .count();
    assert!(
        recovery >= 1 || thread.status != Status::Idle,
        "the cut-short turn got its recovery request"
    );
    Ok(())
}

#[test]
fn a_thread_the_user_stopped_is_not_resumed_at_the_next_launch_even_if_the_stop_had_to_kill_it()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Stopped by hand")?;
    running(&mut store, &id)?;
    let mut thread = store.thread(&id)?;
    thread.stopped_by_user = true;
    store.save_thread(&thread)?;
    // A stop that timed out kills the session, which marks the thread
    // disconnected: the shape of an interrupted turn, but not one to resume.
    store.event(&json!({"threadId": id, "kind": "status", "status": "disconnected"}))?;
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Disconnected);
    assert!(!crate::sleep::interrupted(&thread));
    Ok(())
}

#[tokio::test]
async fn an_older_builds_unmarked_disconnection_stays_stopped() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let shutdown = create(&mut store, "Older build shut down mid-request")?;
    let stopped = create(&mut store, "Older build Stop that had to kill")?;
    for id in [&shutdown, &stopped] {
        running(&mut store, id)?;
        // What an older build wrote on a shutdown mid-turn and on a Stop that
        // had to kill the session alike: no stop marker and no paused queue
        // to tell them apart.
        store.event(&json!({"threadId": id, "kind": "item", "item": {
            "id": format!("error-{id}"), "threadId": id, "kind": "error", "state": "complete",
            "text": "The agent session ended before finishing its turn. Send a message to start a new one."}}))?;
        store.event(&json!({"threadId": id, "kind": "status", "status": "disconnected"}))?;
    }
    drop(store);

    let core = core(root.path())?;
    crate::sleep::resume_interrupted(&core)?;
    let store = core.state.store.lock();
    for id in [&shutdown, &stopped] {
        let queued = store
            .queued(Some(id))?
            .iter()
            .any(|message| message.interrupted_at.is_some());
        assert!(
            !queued,
            "an ambiguous older-build disconnection was resumed"
        );
        assert_eq!(store.thread(id)?.status, Status::Disconnected);
    }
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A Responses endpoint on a thread and runtime of its own, so the test
/// runtime's live tasks are River Pilot's alone and a stuck test runtime cannot
/// stall it; `serve` answers each connection. Dropping it ends that
/// runtime, which closes the listener and every connection it holds.
pub(crate) struct ModelServer {
    pub(crate) url: String,
    stop: Option<oneshot::Sender<()>>,
}

impl ModelServer {
    pub(crate) fn start<Serve, Served>(name: &str, serve: Serve) -> Result<Self>
    where
        Serve: Fn(tokio::net::TcpStream) -> Served + Send + 'static,
        Served: std::future::Future<Output = ()> + Send + 'static,
    {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let (stop, stopped) = oneshot::channel::<()>();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("model runtime");
                runtime.block_on(async move {
                    let listener =
                        tokio::net::TcpListener::from_std(listener).expect("model listener");
                    let accepting = async {
                        while let Ok((stream, _)) = listener.accept().await {
                            tokio::spawn(serve(stream));
                        }
                    };
                    tokio::select! {
                        _ = stopped => {}
                        () = accepting => {}
                    }
                });
            })?;
        Ok(Self {
            url,
            stop: Some(stop),
        })
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

/// A Responses endpoint that accepts every turn and never finishes it, so
/// a session stays mid-turn until something ends it.
pub(crate) fn hanging_model() -> Result<(ModelServer, Arc<AtomicUsize>)> {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let server = ModelServer::start("hanging-model", move |mut stream| {
        let counted = counted.clone();
        async move {
            let mut request = Vec::new();
            let mut buffer = [0u8; 8192];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            }
            if !request.starts_with(b"POST /v1/responses ") {
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                    .await;
                return;
            }
            counted.fetch_add(1, Ordering::SeqCst);
            let created = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_hanging\"}}\n\n";
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{created}\r\n",
                        created.len()
                    )
                    .as_bytes(),
                )
                .await;
            std::future::pending::<()>().await;
        }
    })?;
    Ok((server, requests))
}

pub(crate) async fn until(what: &str, mut done: impl FnMut() -> Result<bool>) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if done()? {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .with_context(|| format!("Waiting for {what}"))?
}

#[tokio::test]
async fn a_shutdown_mid_turn_records_nothing_and_the_next_launch_resumes_the_thread() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Mid-turn at shutdown")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Do work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    delivered.await??;
    until("the turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0
            && core.state.store.lock().thread(&id)?.status == Status::Running)
    })
    .await?;

    core.state.agent.shutdown();
    until("the killed session to finish", || {
        Ok(core.runtime().metrics().num_alive_tasks() == 0)
    })
    .await?;
    let ended: i64 = core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.kind')='error'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(ended, 0, "a shutdown records no session-ended error");
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "a shutdown leaves the turn as it was"
    );

    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected
    );
    crate::sleep::resume_interrupted(&core)?;
    let store = core.state.store.lock();
    let recovery = store
        .queued(Some(&id))?
        .into_iter()
        .filter(|message| message.interrupted_at.is_some())
        .count();
    assert!(
        recovery == 1 || store.thread(&id)?.status != Status::Disconnected,
        "the next launch resumes the interrupted turn"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_delivery_that_races_shutdown_stays_queued_and_the_next_launch_resumes_it() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Delivered during shutdown")?;
    drop(store);
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    core.state.agent.shutdown();
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Do work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    delivered.await??;
    {
        let store = core.state.store.lock();
        assert_ne!(store.thread(&id)?.status, Status::Failed);
        let queued = store.queued(Some(&id))?;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].state, QueueState::Queued);
        let errors: i64 = store.conn.query_row(
            "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.kind')='error'",
            [&id],
            |row| row.get(0),
        )?;
        assert_eq!(errors, 0);
    }

    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected
    );
    crate::sleep::resume_interrupted(&core)?;
    assert_ne!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected
    );
    core.state.agent.shutdown();
    Ok(())
}

pub(crate) fn core_with_model(root: &Path, base_url: &str) -> Result<Core> {
    let config = Config {
        providers: vec![crate::provider::Provider::new(
            "test",
            crate::provider::Api::Responses,
            base_url,
            river_pilot_harness::Credential::Token("test-key".into()),
        )],
        ..Config::default()
    };
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        locked_store(root)?,
        config,
        None,
    )?;
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

/// The store at `root`, holding its lock as the daemon's does: the lock
/// goes only once the store's last connection has closed (`StoreLock`),
/// which is what `reopen_with` waits for. A core a test reopens opens its
/// store here.
pub(crate) fn locked_store(root: &Path) -> Result<Store> {
    let lock = crate::store::Exclusive::acquire(root, "a test's core")?;
    Store::open_locked(root, crate::store::StoreLock::new(lock))
}

/// Shuts `core` down, as the daemon's exit does, and waits until its store
/// has closed, then opens the next launch's store with `open`. A daemon
/// opens its store only once the last process has exited; here the old
/// core's tasks share the test's runtime and can still be writing as they
/// end, on any thread, so a reopen that does not wait races them for the
/// database ("database is locked"). What it waits for is the store's lock,
/// taken blocking: every connection to the store holds it, and it goes
/// only once the last has closed, wherever that happens. Every test that
/// reopens a store a core had open goes through this, as `reopen_tests`
/// checks.
pub(crate) async fn reopen_with<T>(core: Core, open: impl FnOnce() -> Result<T>) -> Result<T> {
    anyhow::ensure!(
        core.state.store.lock().lock().is_some(),
        "reopen_with waits for the old store's lock, which this core's store does not hold: \
         open it with `locked_store`"
    );
    let lock = core.state.root.join("store.lock");
    core.state.agent.shutdown();
    drop(core);
    tokio::task::spawn_blocking(move || -> Result<()> {
        let file =
            std::fs::File::open(&lock).with_context(|| format!("opening {}", lock.display()))?;
        file.lock()
            .with_context(|| format!("waiting for {}", lock.display()))?;
        file.unlock()?;
        Ok(())
    })
    .await??;
    open()
}

/// `reopen_with` for this suite's own core: the next launch's core over
/// `root`, its model at `base_url`.
pub(crate) async fn reopen(core: Core, root: &Path, base_url: &str) -> Result<Core> {
    reopen_with(core, || core_with_model(root, base_url)).await
}

/// A wake a drain holds clears only a stale Running mark, never the mark of
/// a turn shutdown cut short: shutdown ends the session but keeps the
/// thread Running, so the next launch finds the turn interrupted and
/// resumes it. A wake held during the shutdown (a delayed one, or a failed
/// wake's retry) leaves that mark alone.
#[tokio::test]
async fn a_wake_held_during_shutdown_keeps_the_interrupted_turns_mark() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Mid-turn at a held shutdown")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Do work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    delivered.await??;
    until("the turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0
            && core.state.store.lock().thread(&id)?.status == Status::Running)
    })
    .await?;

    let drain = crate::agent::drain(&core);
    core.state.agent.shutdown();
    until("the killed session to finish", || {
        Ok(!core.state.agent.has_session(&id) && core.state.agent.admissions_in_flight() == 0)
    })
    .await?;
    core.state.agent.wake_peer(&core, &id)?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "a wake held during shutdown leaves the interrupted turn's mark"
    );
    drop(drain);

    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected,
        "the next launch finds the turn interrupted"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_restart_keeps_every_interrupted_request_and_each_caller_gets_one_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let worker = create(&mut store, "Worker")?;
    let first = create(&mut store, "First caller")?;
    let second = create(&mut store, "Second caller")?;
    let callers = [
        Caller::Thread {
            thread: first.clone(),
        },
        Caller::Thread {
            thread: second.clone(),
        },
        Caller::User,
    ];
    for (index, caller) in callers.into_iter().enumerate() {
        let (message, _) = store.enqueue_request(
            &worker,
            format!("Request {index}"),
            Vec::new(),
            Vec::new(),
            caller,
            None,
        )?;
        store.claim_queued(&worker, Some(&message.id))?;
        store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":message.prompt}]}}))?;
    }
    store.event(&json!({"kind":"status","threadId":worker,"status":"running","turn":true}))?;
    drop(store);

    let core = core(root.path())?;
    {
        let store = core.state.store.lock();
        assert_eq!(store.requests(&worker, RequestState::Active)?.len(), 3);
        let failures: i64 = store.conn.query_row(
            "SELECT count(*) FROM peer_inbox WHERE json_extract(body,'$.kind')='failure'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(failures, 0, "no caller is told its request ended");
    }
    // The recovery request `resume_interrupted` queues, without starting a session.
    let mut store = core.state.store.lock();
    let (resume, _) = store.enqueue_resume(&worker, Uuid::new_v4().to_string())?;
    store.claim_queued(&worker, Some(&resume.id))?;
    store.event(&json!({"kind":"modelItem","threadId":worker,"item":{"type":"message","id":resume.id,"role":"user","content":[{"type":"input_text","text":resume.prompt}]}}))?;
    let at = store.now()?;
    store.event(&json!({"kind":"item","threadId":worker,"item":{"id":Uuid::new_v4().to_string(),"threadId":worker,"kind":"assistant","state":"complete","text":"All three done","at":at}}))?;
    store.complete_requests(&worker, Status::Idle, None)?;
    assert!(store.requests(&worker, RequestState::Active)?.is_empty());
    for caller in [&first, &second] {
        let results: Vec<String> = crate::store::rows(
            &store.conn,
            "SELECT body FROM peer_inbox WHERE recipient=?1 AND json_extract(body,'$.kind')='result'",
            [caller],
        )?
        .into_iter()
        .map(|event| event["text"].as_str().unwrap_or_default().to_owned())
        .collect();
        assert_eq!(
            results,
            vec!["All three done".to_owned()],
            "one result per caller"
        );
    }
    Ok(())
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|output| {
            let stat = String::from_utf8_lossy(&output.stdout);
            !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
        })
}

/// A tool of thread `id` that left a process in a session of its own, as
/// `setsid` or a daemonizing command does: `(tool, escaped)` pids.
#[cfg(unix)]
fn tool_with_an_escaped_child(dir: &Path, id: &str) -> Result<(std::process::Child, u32)> {
    let pid_file = dir.join(format!("{id}.escaped"));
    let mut tool = std::process::Command::new("sh");
    tool.arg("-c").arg(format!(
        "perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' sleep 600 & echo $! > {}; exec sleep 600",
        pid_file.display()
    ));
    river_pilot_harness::ops::mark_tool(&mut tool, id, dir)?;
    let tool = tool.spawn()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(pid) = fs_err::read_to_string(&pid_file)
            && let Ok(pid) = pid.trim().parse()
        {
            return Ok((tool, pid));
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "the tool never wrote its escaped child's pid"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[tokio::test]
async fn kill_thread_after_the_work_is_done_leaves_the_thread_idle_without_a_hold_and_asleep()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Woken after its work was done")?;
        let mut thread = store.thread(&id)?;
        thread.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            last_failure: None,
        });
        store.save_thread(&thread)?;
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        id
    };

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;

    let store = core.state.store.lock();
    let mut thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Idle);
    assert_eq!(thread.hold, "");
    assert!(
        thread.queue_paused,
        "Stop still keeps the thread from waking"
    );
    assert!(
        !store.caller_available(&id),
        "a peer event does not start a turn"
    );
    store.arm_tick(&mut thread)?;
    assert!(thread.sleep.is_none(), "no persistent tick is armed");
    Ok(())
}

#[tokio::test]
async fn kill_thread_clears_a_sleep_so_its_reminder_never_fires() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Sleeping")?;
        let mut thread = store.thread(&id)?;
        thread.sleep = Some(crate::model::ThreadSleep {
            until: "2000-01-01T00:00:00.000Z".into(),
            reminder: "Check the run".into(),
            pending: false,
            tick: false,
        });
        store.save_thread(&thread)?;
        id
    };

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;
    {
        let thread = core.state.store.lock().thread(&id)?;
        assert_eq!(thread.status, Status::Idle);
        assert!(thread.sleep.is_none(), "Stop clears the sleep");
    }
    crate::sleep::check_due(&core);

    let store = core.state.store.lock();
    let reminders: i64 = store.conn.query_row(
        "SELECT count(*) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='system' AND json_extract(body,'$.text')='Check the run'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(reminders, 0, "the reminder is not posted to the transcript");
    assert!(store.queued(Some(&id))?.is_empty(), "nothing is queued");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn kill_thread_stops_the_turn_and_kill_with_tools_leaves_no_tool_process() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (plain, with_tools) = {
        let mut store = core.state.store.lock();
        let plain = create(&mut store, "Kill thread")?;
        let with_tools = create(&mut store, "Kill thread and tools")?;
        running(&mut store, &plain)?;
        running(&mut store, &with_tools)?;
        (plain, with_tools)
    };
    let (mut plain_tool, plain_escaped) = tool_with_an_escaped_child(root.path(), &plain)?;
    let (mut tool, escaped) = tool_with_an_escaped_child(root.path(), &with_tools)?;

    dispatch(&core, Actor::User, Action::KillThread { id: plain.clone() }).await?;
    {
        let store = core.state.store.lock();
        let thread = store.thread(&plain)?;
        assert_eq!(thread.status, Status::Killed);
        assert!(thread.queue_paused);
        assert_eq!(thread.hold, "");
    }
    assert!(
        alive(plain_tool.id()) && alive(plain_escaped),
        "Kill thread leaves processes outside its session alone"
    );

    dispatch(
        &core,
        Actor::User,
        Action::KillThreadAndTools {
            id: with_tools.clone(),
        },
    )
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&with_tools)?.status,
        Status::Killed
    );
    tool.wait()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while alive(escaped) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!alive(escaped), "the escaped tool process survived");
    assert!(
        alive(plain_tool.id()) && alive(plain_escaped),
        "another thread's tools are untouched"
    );

    dispatch(&core, Actor::User, Action::KillThreadAndTools { id: plain }).await?;
    plain_tool.wait()?;
    Ok(())
}

#[tokio::test]
async fn a_kill_after_stop_all_is_not_undone_by_resume_all() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Killed after Stop All")?;
        running(&mut store, &id)?;
        store.enqueue(&id, "Queued behind the turn".into(), Vec::new(), Vec::new())?;
        id
    };
    dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: true,
        },
    )
    .await?;
    assert!(core.state.store.lock().thread(&id)?.stopped_by_all);
    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 0, "{result}");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(thread.queue_paused, "the kill keeps the queue paused");
    assert!(!thread.stopped_by_all && !thread.interrupted_by_all);
    assert_eq!(store.queued(Some(&id))?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_thread_acting_for_the_user_or_a_captain_resumes_a_thread_stop_all_and_a_restart_stopped()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (chief, captain, stranger, by_chief, by_captain) = {
        let mut store = Store::open(root.path())?;
        let chief = create(&mut store, "Chief of Staff")?;
        let captain = create(&mut store, "Captain")?;
        let stranger = create(&mut store, "Stranger")?;
        let by_chief = create(&mut store, "Resumed by the chief")?;
        let by_captain = create(&mut store, "Resumed by its captain")?;
        store.set_delegate(&chief, true)?;
        for id in [&by_chief, &by_captain] {
            store.set_persistent(
                id,
                Some(crate::model::Persistence {
                    tick_secs: 60,
                    failures: 0,
                    last_failure: None,
                }),
            )?;
            running(&mut store, id)?;
        }
        (chief, captain, stranger, by_chief, by_captain)
    };
    let stopping = core(root.path())?;
    dispatch(
        &stopping,
        Actor::User,
        Action::StopAll {
            include_acting: true,
        },
    )
    .await?;
    let core = reopen_with(stopping, || core(root.path())).await?;
    for id in [&by_chief, &by_captain] {
        let thread = core.state.store.lock().thread(id)?;
        assert!(
            thread.stopped_by_all && thread.queue_paused,
            "Stop All and the restart left it stopped"
        );
    }
    let act = |caller: &str, target: &str, action: Value| {
        let core = core.clone();
        let (caller, target) = (caller.to_owned(), target.to_owned());
        async move {
            crate::warps::execute(
                &core,
                &caller,
                json!({"op": "act", "thread": target, "action": action}),
            )
            .await
        }
    };
    let resume = || json!({"action": "resume", "request": Uuid::new_v4().to_string()});

    let refused = act(&captain, &by_captain, resume())
        .await
        .expect_err("the captain has no authority before the thread reports to it");
    assert!(format!("{refused:#}").contains("may"), "{refused:#}");
    act(
        &chief,
        &by_captain,
        json!({"action": "set_reports_to", "thread": captain}),
    )
    .await?;
    assert_eq!(
        core.state
            .store
            .lock()
            .thread(&by_captain)?
            .reports_to
            .as_deref(),
        Some(captain.as_str()),
        "the Chief of Staff assigns the thread to its captain"
    );
    act(
        &captain,
        &by_chief,
        json!({"action": "set_reports_to", "thread": captain}),
    )
    .await
    .expect_err("only a thread acting for the user reassigns a thread");
    act(&stranger, &by_chief, resume())
        .await
        .expect_err("a stranger may not resume");

    act(&chief, &by_chief, resume()).await?;
    act(&captain, &by_captain, resume()).await?;
    let store = core.state.store.lock();
    for id in [&by_chief, &by_captain] {
        let thread = store.thread(id)?;
        assert!(
            !thread.queue_paused && !thread.stopped_by_all,
            "{id} resumed"
        );
        assert!(
            thread.sleep.as_ref().is_some_and(|sleep| sleep.tick),
            "a persistent thread's tick is re-armed, as Resume Stopped Threads does"
        );
    }
    Ok(())
}

#[tokio::test]
async fn report_sets_and_clears_the_thread_this_one_answers_to() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (worker, captain) = {
        let mut store = Store::open(root.path())?;
        (
            create(&mut store, "Worker")?,
            create(&mut store, "Captain")?,
        )
    };
    let core = core(root.path())?;
    let report = |thread: Value| {
        crate::warps::execute(&core, &worker, json!({"op": "report", "thread": thread}))
    };
    report(json!(captain)).await?;
    assert_eq!(
        core.state
            .store
            .lock()
            .thread(&worker)?
            .reports_to
            .as_deref(),
        Some(captain.as_str())
    );
    let cleared = report(Value::Null).await?;
    assert!(cleared["reportsTo"].is_null(), "{cleared}");
    assert!(
        core.state
            .store
            .lock()
            .thread(&worker)?
            .reports_to
            .is_none()
    );
    assert!(
        report(json!(worker)).await.is_err(),
        "a thread cannot report to itself"
    );
    Ok(())
}

#[tokio::test]
async fn resume_names_what_blocks_recovery_and_act_clears_it_like_the_user_would() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (chief, killed) = {
        let mut store = Store::open(root.path())?;
        let chief = create(&mut store, "Chief of Staff")?;
        let killed = create(&mut store, "Killed and retired")?;
        store.set_delegate(&chief, true)?;
        running(&mut store, &killed)?;
        (chief, killed)
    };
    let core = core(root.path())?;
    core.state
        .store
        .lock()
        .patch(json!({"id": killed, "hold": "Killed by user", "placement": "retired"}))?;
    assert_eq!(
        core.state.store.lock().thread(&killed)?.status,
        Status::Disconnected,
        "the restart left the held, retired thread disconnected"
    );
    let act = |action: Value| {
        crate::warps::execute(
            &core,
            &chief,
            json!({"op": "act", "thread": killed, "action": action}),
        )
    };
    let resume = || json!({"action": "resume", "request": Uuid::new_v4().to_string()});
    let error = act(resume())
        .await
        .expect_err("a retired thread is not recovered");
    assert!(format!("{error:#}").contains("restore it"), "{error:#}");
    act(json!({"action": "set_placement", "placement": "active"})).await?;
    let error = act(resume())
        .await
        .expect_err("a held thread is not recovered");
    assert!(
        format!("{error:#}").contains("Killed by user")
            && format!("{error:#}").contains("clear the hold"),
        "{error:#}"
    );
    act(json!({"action": "set_hold", "hold": ""})).await?;
    act(resume()).await?;
    let thread = core.state.store.lock().thread(&killed)?;
    assert!(
        !thread.queue_paused,
        "the recovery request unpaused the queue"
    );
    Ok(())
}

#[tokio::test]
async fn a_killed_sessions_buffered_status_never_marks_the_thread_running_again() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (id, next) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Killed with events in flight")?;
        running(&mut store, &id)?;
        let (next, _) = store.enqueue_request(
            &id,
            "And this".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        store.claim_queued(&id, Some(&next.id))?;
        (id, next.id)
    };
    let mut handed = Item::user_text("And this");
    if let Item::Message(message) = &mut handed {
        message.id = Some(next.clone());
    }
    let taken = handed.clone();
    let (receipt, _) = oneshot::channel();
    let (killed_events, events) = mpsc::channel(8);
    let killed_session = tokio::spawn(forward(
        core.clone(),
        id.clone(),
        1,
        core.state.agent.kill_epoch(&id),
        1_000,
        900,
        events,
    ));

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;
    for event in [
        Event::Persist {
            item: handed,
            replace_tool_output: false,
            receipt,
        },
        Event::Accepted(next.clone()),
        Event::Status(HarnessStatus::Running),
    ] {
        killed_events
            .send(event)
            .await
            .ok()
            .context("the killed session's forwarder ended early")?;
    }
    drop(killed_events);
    timeout(Duration::from_secs(10), killed_session).await??;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Killed,
        "a status the killed session buffered never lands after the kill"
    );
    {
        let mut store = core.state.store.lock();
        assert!(
            store.requests(&id, RequestState::Active)?.is_empty(),
            "a message the killed session took starts no request"
        );
        assert!(
            store
                .queued(Some(&id))?
                .iter()
                .any(|queued| queued.id == next),
            "it stays queued for the next turn"
        );
        store.delete_queued(&id, &next)?;
        assert!(
            !store.history(&id)?.originals.contains(&taken),
            "a deleted message the killed session took never reaches the next session"
        );
    }

    let (next_events, events) = mpsc::channel(8);
    let next_session = tokio::spawn(forward(
        core.clone(),
        id.clone(),
        2,
        core.state.agent.kill_epoch(&id),
        1_000,
        900,
        events,
    ));
    let (receipt, recorded) = oneshot::channel();
    for event in [
        Event::Accepted("next".into()),
        Event::Held {
            items: Vec::new(),
            receipt,
        },
    ] {
        next_events
            .send(event)
            .await
            .ok()
            .context("the next session's forwarder ended early")?;
    }
    recorded.await??;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "a session started after the kill runs its turn"
    );
    core.state.agent.shutdown();
    drop(next_events);
    timeout(Duration::from_secs(10), next_session).await??;
    Ok(())
}

/// A thread whose session can never start, so a delivery stops right
/// after it marks the thread running.
fn unstartable(store: &mut Store, title: &str) -> Result<String> {
    let id = create(store, title)?;
    running(store, &id)?;
    let mut thread = store.thread(&id)?;
    thread.remote = Some("gone".into());
    store.save_thread(&thread)?;
    Ok(id)
}

/// The store keeps what marks a tool call interrupted by Kill, though the
/// fence drops the call's late output: its `function_call`, a `tools` event
/// listing it, and the status that ends the turn after that, with no output.
#[tokio::test]
async fn a_kill_leaves_a_running_tool_listed_until_the_status_that_ends_the_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Killed with a tool running")?;
        running(&mut store, &id)?;
        id
    };
    let (sender, receiver) = mpsc::channel(8);
    let session = tokio::spawn(forward(
        core.clone(),
        id.clone(),
        1,
        core.state.agent.kill_epoch(&id),
        1_000,
        900,
        receiver,
    ));
    persist(
        &sender,
        json!({"type":"function_call","call_id":"slow-1","name":"shell","arguments":"{}"}),
    )
    .await?;
    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;
    persist(
        &sender,
        json!({"type":"function_call_output","call_id":"slow-1","output":"Canceled","is_error":true}),
    )
    .await?;
    drop(sender);
    timeout(Duration::from_secs(10), session).await??;

    let store = core.state.store.lock();
    let stored = store
        .conn
        .prepare("SELECT body FROM events WHERE thread_id=?1 ORDER BY seq")?
        .query_map([&id], |row| row.get::<_, String>(0))?
        .map(|body| Ok(serde_json::from_str::<Value>(&body?)?))
        .collect::<Result<Vec<_>>>()?;
    let model_item = |kind: &str| {
        stored.iter().position(|event| {
            event["kind"] == "modelItem"
                && event["item"]["type"] == kind
                && event["item"]["call_id"] == "slow-1"
        })
    };
    let listed = stored.iter().position(|event| {
        event["kind"] == "tools"
            && event["running"]
                .as_array()
                .is_some_and(|running| running.iter().any(|open| open == "slow-1"))
    });
    let ended = stored.iter().position(|event| {
        event["kind"] == "status" && (event["status"] == "killed" || event["status"] == "idle")
    });
    assert!(model_item("function_call").is_some(), "{stored:#?}");
    assert_eq!(model_item("function_call_output"), None, "{stored:#?}");
    assert!(
        listed.is_some() && ended.is_some() && listed < ended,
        "{stored:#?}"
    );
    Ok(())
}

async fn persist(sender: &mpsc::Sender<Event>, item: Value) -> Result<()> {
    let (receipt, recorded) = oneshot::channel();
    sender
        .send(Event::Persist {
            item: serde_json::from_value(item)?,
            replace_tool_output: false,
            receipt,
        })
        .await
        .ok()
        .context("the session's forwarder ended early")?;
    recorded.await?
}

#[tokio::test]
async fn a_turn_after_a_kill_starts_on_a_newer_row_and_a_steer_does_not() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (id, steered) = {
        let mut store = core.state.store.lock();
        (
            unstartable(&mut store, "Killed, then sent to")?,
            unstartable(&mut store, "Steered")?,
        )
    };
    let send = || RequestOrigin::Send {
        request: None,
        from: None,
    };

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;
    let killed = core.state.store.lock().thread(&id)?.rev;
    let first_running = std::rc::Rc::new(std::cell::Cell::new(None));
    crate::queue::AFTER_RESERVING.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        let first_running = first_running.clone();
        hook.borrow_mut().replace(Box::new(move || {
            let thread = core.state.store.lock().thread(&id).expect("the thread");
            first_running.set(Some((thread.status, thread.rev)));
        }));
    });
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "After the kill".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Queue,
        send(),
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    assert_eq!(
        first_running.take(),
        Some((Status::Running, killed + 1)),
        "the reserved delivery's first running row is newer than the kill's"
    );

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;
    let killed = core.state.store.lock().thread(&id)?.rev;
    let (message, _) = core.state.store.lock().enqueue_request(
        &id,
        "Advanced".into(),
        Vec::new(),
        Vec::new(),
        Caller::User,
        None,
    )?;
    let delivered = crate::queue::advance(
        &core,
        &id,
        Some(message.id),
        Delivery::Now,
        core.state.agent.epochs(&id),
    );
    timeout(Duration::from_secs(10), delivered).await???;
    assert_eq!(
        core.state.store.lock().thread(&id)?.rev,
        killed + 1,
        "an advanced delivery's turn starts on a newer row than the kill's"
    );

    let before = core.state.store.lock().thread(&steered)?.rev;
    let (_, delivered) = crate::queue::submit(
        &core,
        &steered,
        "Also this".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Steer,
        send(),
        core.state.agent.epochs(&steered),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    assert_eq!(
        core.state.store.lock().thread(&steered)?.rev,
        before,
        "a steer into a running turn starts no turn"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_between_a_peer_wakes_admission_and_its_session_starts_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Woken by a peer")?;
        let sender = create(&mut store, "Sender")?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        id
    };
    crate::agent::AFTER_PEER_ADMISSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(dispatch(
                    &core,
                    Actor::User,
                    Action::KillThread { id },
                ))
            })
            .expect("killing the thread");
        }));
    });

    core.state.agent.wake_peer(&core, &id)?;

    assert!(
        crate::agent::AFTER_PEER_ADMISSION.with(|hook| hook.borrow().is_none()),
        "the kill ran between admission and the session"
    );
    assert!(
        !core.state.agent.has_session(&id),
        "a wake admitted before the kill started a session after it"
    );
    assert!(!core.state.store.lock().thread(&id)?.status.busy());

    let _cleanup = core.state.agent.cleanup(&id);
    core.state.store.lock().unpause_queue(&id)?;
    core.state.agent.wake_peer(&core, &id)?;
    assert!(
        !core.state.agent.has_session(&id),
        "a wake during a kill's cleanup starts no session"
    );
    assert!(!core.state.store.lock().thread(&id)?.status.busy());
    core.state.agent.shutdown();
    Ok(())
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_send_during_a_kills_reap_starts_after_it_and_its_tools_survive() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Sent to while its kill reaps")?;
        running(&mut store, &id)?;
        id
    };
    let (mut old_tool, old_escaped) = tool_with_an_escaped_child(root.path(), &id)?;
    let sent = std::rc::Rc::new(std::cell::RefCell::new(None));
    crate::action::BEFORE_REAP.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        let sent = sent.clone();
        hook.borrow_mut().replace(Box::new(move || {
            let (_, delivered) = crate::queue::submit(
                &core,
                &id,
                "After the kill".into(),
                Vec::new(),
                Vec::new(),
                Delivery::Queue,
                RequestOrigin::Send {
                    request: None,
                    from: None,
                },
                core.state.agent.epochs(&id),
            )
            .expect("sending during the reap");
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current()
                    .block_on(tokio::time::sleep(Duration::from_millis(500)))
            });
            *sent.borrow_mut() = Some((delivered, core.state.agent.has_session(&id)));
            Ok(())
        }));
    });

    dispatch(
        &core,
        Actor::User,
        Action::KillThreadAndTools { id: id.clone() },
    )
    .await?;

    let (delivered, started_during_reap) = sent
        .borrow_mut()
        .take()
        .context("the Send ran during the reap")?;
    assert!(
        !started_during_reap,
        "no session starts while the kill reaps"
    );
    old_tool.wait()?;
    assert!(
        !alive(old_escaped),
        "the reap killed the old turn's processes"
    );
    timeout(Duration::from_secs(10), delivered).await???;
    until("the new turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(
        core.state
            .agent
            .tracked_executors(&id)
            .last()
            .is_some_and(|executor| !executor.is_closed()),
        "the new turn's tools still run"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[test]
fn a_turn_started_from_waiting_or_delegating_counts_and_a_steer_does_not() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Turns")?;
    let mut status = |status: &str, turn: bool| -> Result<u64> {
        store.event(&json!({"kind":"status","threadId":id,"status":status,"turn":turn}))?;
        Ok(store.thread(&id)?.rev)
    };
    let start = status("idle", false)?;
    assert_eq!(status("running", true)?, start + 1, "a turn from idle");
    assert_eq!(status("running", true)?, start + 1, "a steer joins it");
    status("waiting", false)?;
    assert_eq!(status("running", true)?, start + 2, "a turn from waiting");
    status("delegating", false)?;
    assert_eq!(
        status("running", true)?,
        start + 3,
        "a turn from delegating"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_after_a_peer_wakes_session_starts_keeps_the_thread_killed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Killed as a peer wakes it")?;
        let sender = create(&mut store, "Sender")?;
        running(&mut store, &id)?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        id
    };
    crate::agent::AFTER_PEER_SESSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(dispatch(
                    &core,
                    Actor::User,
                    Action::KillThread { id },
                ))
            })
            .expect("killing the thread");
        }));
    });

    core.state.agent.wake_peer(&core, &id)?;

    assert!(
        crate::agent::AFTER_PEER_SESSION.with(|hook| hook.borrow().is_none()),
        "the kill ran between the session starting and the wake marking it running"
    );
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Killed,
        "the wake's running status never lands after the kill"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A thread retired while its peer wake's session starts: it stayed Idle
/// until that session existed, and retirement moves no epoch, so the wake
/// checks again as it marks. It marks nothing and starts nothing: the
/// thread stays Idle and retired, and heal counts no turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_retirement_while_a_peer_wakes_session_starts_leaves_the_thread_idle() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Retired as a peer wakes it")?;
        let sender = create(&mut store, "Sender")?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        id
    };
    crate::agent::AFTER_PEER_SESSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(dispatch(
                    &core,
                    Actor::User,
                    Action::SetPlacement {
                        id,
                        placement: crate::model::Placement::Retired,
                    },
                ))
            })
            .expect("retiring the thread");
        }));
    });

    core.state.agent.wake_peer(&core, &id)?;

    assert!(
        crate::agent::AFTER_PEER_SESSION.with(|hook| hook.borrow().is_none()),
        "the retirement ran between the session starting and the wake marking it"
    );
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_eq!(thread.placement, crate::model::Placement::Retired);
        assert_eq!(
            thread.status,
            Status::Idle,
            "a retired thread is not marked Running"
        );
        assert!(!thread.active_turn, "no turn was started");
    }
    assert_eq!(
        crate::agent::running_turns(&core)?,
        0,
        "heal counts no turn"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A workspace setup that begins while a peer wake's session starts (a
/// rebind, a worktree parked): the thread stayed Idle until that session
/// existed, so nothing refused the setup, and the wake decides again as it
/// marks. It marks nothing and starts nothing, so no turn runs in a
/// workspace being set up; its events stay pending for the setup's end.
#[tokio::test(flavor = "multi_thread")]
async fn a_setup_begun_while_a_peer_wakes_session_starts_starts_no_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Set up as a peer wakes it")?;
        let sender = create(&mut store, "Sender")?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        id
    };
    crate::agent::AFTER_PEER_SESSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            let store = core.state.store.lock();
            let mut thread = store.thread(&id).expect("the thread");
            thread.setup = Some(crate::model::Setup {
                state: crate::model::SetupState::Preparing,
                detail: "rebinding the workspace".into(),
                reason: None,
            });
            store.save_thread(&thread).expect("beginning the setup");
        }));
    });

    core.state.agent.wake_peer(&core, &id)?;

    assert!(
        crate::agent::AFTER_PEER_SESSION.with(|hook| hook.borrow().is_none()),
        "the setup began between the session starting and the wake marking it"
    );
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Idle, "no turn starts during a setup");
        assert!(!thread.active_turn, "no turn was started");
        assert!(store.has_pending_peers(&id)?, "its events still wait");
    }
    assert_eq!(
        crate::agent::running_turns(&core)?,
        0,
        "heal counts no turn"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_kill_while_a_session_starts_drops_what_that_session_sends() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, message) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Killed while its session starts")?;
        let (message, _) = store.enqueue_request(
            &id,
            "Do work".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        store.claim_queued(&id, Some(&message.id))?;
        (id, message.id)
    };
    crate::agent::AFTER_SESSION_ADMISSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            core.state.agent.fence(&id);
            core.state
                .store
                .lock()
                .event(&json!({"kind":"status","threadId":id,"status":"killed"}))
                .expect("saving the kill");
        }));
    });
    let thread = core.state.store.lock().thread(&id)?;
    let turn = crate::agent::Turn {
        id: message.clone(),
        prompt: "Do work".into(),
        skills: Vec::new(),
        attachments: Vec::new(),
    };
    let epoch = core.state.agent.kill_epoch(&id);

    assert!(core.state.agent.send(&core, &thread, turn, epoch)?);

    until("the turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.thread(&id)?.status,
            Status::Killed,
            "a session stamped before the kill records no status after it"
        );
        assert!(
            store.requests(&id, RequestState::Active)?.is_empty(),
            "nor starts its request"
        );
        assert!(
            !store.history(&id)?.originals.iter().any(
                |item| matches!(item, Item::Message(input) if input.id.as_ref() == Some(&message))
            ),
            "nor records its input"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_history_read_holds_up_only_its_own_threads_session_and_its_stop() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (slow, other) = {
        let mut store = core.state.store.lock();
        (
            create(&mut store, "Slow history")?,
            create(&mut store, "Other")?,
        )
    };
    let start = |id: &str| {
        let (core, id) = (core.clone(), id.to_owned());
        move || -> Result<u64> {
            let thread = core.state.store.lock().thread(&id)?;
            let epoch = core.state.agent.kill_epoch(&id);
            let handle = core
                .state
                .agent
                .session(&core, &thread, Some(epoch))?
                .context("session refused")?;
            Ok(handle.session())
        }
    };
    let (reading, read_started) = std::sync::mpsc::sync_channel(1);
    let (release, released) = std::sync::mpsc::sync_channel::<()>(1);
    let slow_start = start(&slow);
    let first = std::thread::Builder::new()
        .name("slow-history-session".into())
        .spawn(move || {
            crate::agent::BEFORE_SESSION_HISTORY.with(|hook| {
                hook.borrow_mut().replace(Box::new(move || {
                    reading.send(()).expect("announcing the history read");
                    released
                        .recv_timeout(Duration::from_secs(10))
                        .expect("waiting to finish the history read");
                }));
            });
            slow_start()
        })?;
    read_started.recv_timeout(Duration::from_secs(5))?;
    let (sessions, started) = std::sync::mpsc::channel();
    let mut waiting = Vec::new();
    for (name, id) in [("other-session", &other), ("same-session", &slow)] {
        let sessions = sessions.clone();
        let run = start(id);
        waiting.push(
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || sessions.send((name, run())))?,
        );
    }
    let other_started = started.recv_timeout(Duration::from_secs(5));
    let stop = tokio::spawn({
        let (core, slow) = (core.clone(), slow.clone());
        async move { core.state.agent.stop(&core, &slow).await }
    });
    release.send(())?;
    let (name, other_session) =
        other_started.context("the other thread's session waited for this one's history")?;
    assert_eq!(name, "other-session");
    other_session?;
    let first = first.join().expect("slow session thread")?;
    let (name, second) = started.recv_timeout(Duration::from_secs(5))?;
    assert_eq!(name, "same-session");
    assert_eq!(
        second?, first,
        "a second start of the same thread shares its session"
    );
    for thread in waiting {
        thread.join().expect("session thread")?;
    }
    assert!(
        stop.await??,
        "a Stop during the start waits for the session and stops it"
    );
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_stop_that_times_out_settles_the_thread_and_its_requests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (id, handed) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Stuck when stopped")?;
        running(&mut store, &id)?;
        let (handed, _) = store.enqueue_request(
            &id,
            "Also this".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        store.claim_queued(&id, Some(&handed.id))?;
        store.pause_queue(&id)?;
        (id, handed.id)
    };
    let epoch = core.state.agent.kill_epoch(&id);

    core.state.agent.end_unstopped(&core, &id)?;

    let mut store = core.state.store.lock();
    assert!(!store.thread(&id)?.status.busy());
    assert!(store.requests(&id, RequestState::Active)?.is_empty());
    assert!(
        store
            .queued(Some(&id))?
            .iter()
            .any(|queued| queued.id == handed && queued.state == QueueState::Queued),
        "a message handed to the ended session is back in the queue"
    );
    store.delete_queued(&id, &handed)?;
    assert_ne!(
        core.state.agent.kill_epoch(&id),
        epoch,
        "nothing the ended session sends records a status"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_during_a_plain_kill_starts_a_new_session_after_the_old_one_ends() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, first) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Sent to while it is killed")?;
        let (first, _) = store.enqueue_request(
            &id,
            "First".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        store.claim_queued(&id, Some(&first.id))?;
        (id, first.id)
    };
    let thread = core.state.store.lock().thread(&id)?;
    let turn = crate::agent::Turn {
        id: first,
        prompt: "First".into(),
        skills: Vec::new(),
        attachments: Vec::new(),
    };
    let epoch = core.state.agent.kill_epoch(&id);
    assert!(core.state.agent.send(&core, &thread, turn, epoch)?);
    until("the first turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) >= 1)
    })
    .await?;
    crate::action::BEFORE_KILL_SESSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            crate::queue::submit(
                &core,
                &id,
                "Second".into(),
                Vec::new(),
                Vec::new(),
                Delivery::Queue,
                RequestOrigin::Send {
                    request: None,
                    from: None,
                },
                core.state.agent.epochs(&id),
            )
            .expect("sending between the admission and the session's end");
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current()
                    .block_on(tokio::time::sleep(Duration::from_millis(500)))
            });
        }));
    });

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;

    until(
        "the Send's turn to reach the model in a new session",
        || Ok(requests.load(Ordering::SeqCst) >= 2),
    )
    .await?;
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Running);
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test]
async fn a_kill_returns_messages_handed_to_its_session_to_the_queue() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (id, handed) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Killed with a message handed over")?;
        running(&mut store, &id)?;
        let (handed, _) = store.enqueue_request(
            &id,
            "Also this".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        store.claim_queued(&id, Some(&handed.id))?;
        (id, handed.id)
    };

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;

    let mut store = core.state.store.lock();
    assert!(
        store
            .queued(Some(&id))?
            .iter()
            .any(|queued| queued.id == handed && queued.state == QueueState::Queued),
        "the kill itself returns the message, whatever the old session's forwarder does"
    );
    store.delete_queued(&id, &handed)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_event_during_a_kill_wakes_the_thread_after_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, sender) = {
        let mut store = core.state.store.lock();
        (
            create(&mut store, "Woken after its kill")?,
            create(&mut store, "Sender")?,
        )
    };
    crate::action::BEFORE_KILL_SESSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            {
                let mut store = core.state.store.lock();
                store
                    .post_peer(&id, &sender, None, PeerKind::Message, "Update")
                    .expect("posting the peer event");
                store
                    .unpause_queue(&id)
                    .expect("releasing the queue, as an answer does");
            }
            core.state
                .agent
                .wake_peer(&core, &id)
                .expect("waking during the kill");
            assert!(
                !core.state.agent.has_session(&id),
                "no wake starts a session during the kill"
            );
        }));
    });

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;

    assert!(crate::action::BEFORE_KILL_SESSION.with(|hook| hook.borrow().is_none()));
    until("the woken turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(core.state.agent.has_session(&id));
    core.state.agent.shutdown();
    Ok(())
}

/// A peer event that arrives during a cleanup, with the queue released as
/// an answer releases it: `wake_peer` admits nothing then.
fn arrive_during_cleanup(core: &Core, id: &str, sender: &str) {
    {
        let mut store = core.state.store.lock();
        store
            .post_peer(id, sender, None, PeerKind::Message, "Update")
            .expect("posting the peer event");
        store
            .unpause_queue(id)
            .expect("releasing the queue, as an answer does");
    }
    core.state
        .agent
        .wake_peer(core, id)
        .expect("waking during the cleanup");
    assert!(
        !core.state.agent.has_session(id),
        "no wake starts a session during the cleanup"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_event_during_a_failed_kill_still_wakes_the_thread_after_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, sender) = {
        let mut store = core.state.store.lock();
        (
            create(&mut store, "Woken after a failed kill")?,
            create(&mut store, "Sender")?,
        )
    };
    crate::action::BEFORE_REAP.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            arrive_during_cleanup(&core, &id, &sender);
            anyhow::bail!("injected reap failure")
        }));
    });

    let error = dispatch(
        &core,
        Actor::User,
        Action::KillThreadAndTools { id: id.clone() },
    )
    .await
    .expect_err("the reap fails");

    assert!(format!("{error:#}").contains("injected reap failure"));
    until("the woken turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(core.state.agent.has_session(&id));
    core.state.agent.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_peer_event_while_a_timed_out_stop_ends_its_session_wakes_the_thread_after_it()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, sender) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Woken after its stop timed out")?;
        running(&mut store, &id)?;
        (id, create(&mut store, "Sender")?)
    };
    crate::agent::BEFORE_UNSTOPPED_KILL.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            arrive_during_cleanup(&core, &id, &sender);
        }));
    });

    core.state.agent.end_unstopped(&core, &id)?;

    assert!(crate::agent::BEFORE_UNSTOPPED_KILL.with(|hook| hook.borrow().is_none()));
    until("the woken turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(core.state.agent.has_session(&id));
    core.state.agent.shutdown();
    Ok(())
}

/// Asks thread `id` a question and returns the answers that resolve it.
fn ask(
    store: &mut Store,
    id: &str,
) -> Result<(
    String,
    std::collections::BTreeMap<String, crate::questions::Answer>,
)> {
    let question = store.ask_question(id, json!({"questions":[{"question":"Ship?"}]}))?;
    let part = question
        .request
        .as_ref()
        .and_then(|request| request.questions.first())
        .context("the question has a part")?
        .id
        .clone();
    let answer = crate::questions::Answer {
        selected: Vec::new(),
        text: "Ship it".into(),
        skipped: false,
        attachments: Vec::new(),
    };
    Ok((question.id, [(part, answer)].into()))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_during_a_kill_wakes_the_thread_though_the_old_session_reports_stopped()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, (question, answers)) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Answered while it is killed")?;
        let asked = ask(&mut store, &id)?;
        (id, asked)
    };
    let (old_events, events) = mpsc::channel(8);
    let old_session = tokio::spawn(forward(
        core.clone(),
        id.clone(),
        1,
        core.state.agent.kill_epoch(&id),
        1_000,
        900,
        events,
    ));
    crate::action::BEFORE_KILL_SESSION.with(|hook| {
        let core = core.clone();
        let id = id.clone();
        hook.borrow_mut().replace(Box::new(move || {
            crate::queue::answer_question(
                &core,
                &id,
                &question,
                answers,
                None,
                core.state.agent.epochs(&id),
            )
            .expect("answering during the kill");
            let (receipt, recorded) = oneshot::channel();
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    for event in [
                        Event::Status(HarnessStatus::Stopped),
                        Event::Held {
                            items: Vec::new(),
                            receipt,
                        },
                    ] {
                        assert!(
                            old_events.send(event).await.is_ok(),
                            "the old session's forwarder is running"
                        );
                    }
                    recorded
                        .await
                        .expect("the old session's forwarder acknowledged")
                        .expect("nothing recorded");
                })
            });
            assert!(
                !core
                    .state
                    .store
                    .lock()
                    .thread(&id)
                    .expect("thread")
                    .queue_paused,
                "the old session's Stopped does not pause the queue the answer released"
            );
            assert!(!core.state.agent.has_session(&id));
        }));
    });

    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;

    assert!(crate::action::BEFORE_KILL_SESSION.with(|hook| hook.borrow().is_none()));
    until("the answered turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(core.state.agent.has_session(&id));
    core.state.agent.shutdown();
    timeout(Duration::from_secs(10), old_session).await??;
    Ok(())
}

#[tokio::test]
async fn a_killed_session_takes_no_answer_so_it_waits_for_the_next_session() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let (id, (question, answers)) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Answered after its session was killed")?;
        let asked = ask(&mut store, &id)?;
        (id, asked)
    };
    let old = core.state.agent.kill_epoch(&id);
    dispatch(&core, Actor::User, Action::KillThread { id: id.clone() }).await?;
    core.state
        .store
        .lock()
        .answer_question_from(&id, &question, answers, None)?;

    assert!(
        crate::agent::session_updates(&core, &id, old)?.is_empty(),
        "the killed session takes nothing"
    );
    assert!(
        core.state.store.lock().has_pending_answers(&id)?,
        "the answer waits for the next session"
    );
    let current = core.state.agent.kill_epoch(&id);
    assert!(!crate::agent::session_updates(&core, &id, current)?.is_empty());
    core.state.agent.shutdown();
    Ok(())
}

/// The thread's system notices, oldest first.
fn notices(core: &Core, id: &str) -> Result<Vec<String>> {
    let store = core.state.store.lock();
    let mut query = store.conn.prepare(
        "SELECT json_extract(body,'$.item.text') FROM events
         WHERE thread_id=?1 AND json_extract(body,'$.item.kind')='system' ORDER BY rowid",
    )?;
    let notices = query
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(notices)
}

fn send(core: &Core, id: &str) -> Result<tokio::task::JoinHandle<Result<()>>> {
    let (_, delivered) = crate::queue::submit(
        core,
        id,
        "Do work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(id),
    )?;
    Ok(delivered)
}

/// The daemon's startup, in the order it runs it, on a fresh core over
/// `root`'s store.
fn launch(root: &Path, url: &str) -> Result<Core> {
    let core = core_with_model(root, url)?;
    crate::sleep::resume_persistent(&core)?;
    crate::sleep::resume_interrupted(&core)?;
    crate::sleep::deliver_pending_answers(&core)?;
    crate::sleep::start_held(&core)?;
    Ok(core)
}

/// What the next launch does after a drain's restart: `launch` over
/// `root`'s store, once `core`, the last launch's, has let it go.
async fn restart(core: Core, root: &Path, url: &str) -> Result<Core> {
    reopen_with(core, || launch(root, url)).await
}

/// Waits for the first model request, then long enough for a second to
/// show, and returns how many came.
async fn turns_started(requests: &AtomicUsize, what: &str) -> Result<usize> {
    until(what, || Ok(requests.load(Ordering::SeqCst) > 0)).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    Ok(requests.load(Ordering::SeqCst))
}

/// Asserts that thread `id`'s message waits in its queue, unstarted, as for
/// a busy thread: the thread is idle, nothing was said or settled.
fn waits_in_the_queue(core: &Core, id: &str, messages: usize) -> Result<()> {
    assert!(!core.state.agent.has_session(id));
    assert!(notices(core, id)?.is_empty());
    let store = core.state.store.lock();
    let thread = store.thread(id)?;
    assert_eq!(thread.status, Status::Idle);
    assert!(!thread.queue_paused);
    let queued = store.queued(Some(id))?;
    assert_eq!(queued.len(), messages);
    assert!(
        queued
            .iter()
            .all(|message| message.state == QueueState::Queued)
    );
    Ok(())
}

/// A message sent while an upgrade drains the daemon starts nothing: it
/// waits in its thread's queue, as for a busy thread, and the restarted
/// daemon starts it, as exactly one turn.
#[tokio::test]
async fn a_message_a_drain_held_starts_exactly_one_turn_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Sent during a drain")?;
    drop(store);
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    assert_eq!(
        crate::agent::running_turns(&core)?,
        0,
        "it holds no upgrade"
    );
    core.state.agent.shutdown();
    held.await??;
    // The restart: the daemon exits with the drain still held.
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert_eq!(
        turns_started(
            &requests,
            "the held message to reach the model after the restart"
        )
        .await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A drain that ends without a restart, as when heal finds a turn that
/// started before it, starts what it held, as a turn's end would.
#[tokio::test]
async fn a_drain_that_ends_without_a_restart_starts_what_it_held() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Held, then started")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "no turn starts while draining"
    );
    drop(drain);
    held.await??;
    assert_eq!(
        turns_started(&requests, "the held message to reach the model").await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A drain whose holder goes away, as when the heal that holds it dies,
/// ends at once and starts what it held: no timer is involved.
#[tokio::test]
async fn a_drain_ends_the_moment_its_holder_goes_away() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Held until the holder goes")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let holder = {
        let core = core.clone();
        std::thread::spawn(move || {
            let _drain = crate::agent::drain(&core);
            std::thread::park();
        })
    };
    until("the drain to hold", || Ok(core.state.agent.draining())).await?;
    let held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    holder.thread().unpark();
    holder.join().expect("the holder thread");
    assert!(!core.state.agent.draining());
    held.await??;
    until("the held message to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

/// A drain refuses only new turns: one already running goes on.
#[tokio::test]
async fn a_drain_leaves_running_turns_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Running through a drain")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    send(&core, &id)?.await??;
    until("the turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0
            && core.state.store.lock().thread(&id)?.status == Status::Running)
    })
    .await?;
    let _drain = crate::agent::drain(&core);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(core.state.agent.has_session(&id));
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Running);
    assert!(notices(&core, &id)?.is_empty());
    core.state.agent.shutdown();
    Ok(())
}
/// A daemon newer than the installer that heals it is never drained, and
/// admits every turn as before.
#[tokio::test]
async fn a_daemon_never_drained_admits_turns_as_before() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Never drained")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    assert!(!core.state.agent.draining());
    send(&core, &id)?.await??;
    until("the turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(notices(&core, &id)?.is_empty());
    core.state.agent.shutdown();
    Ok(())
}
/// A message a drain held, then a Stop: the Stop pauses the thread's
/// queue, so neither the drain's end nor the restart starts it.
#[tokio::test]
async fn a_stopped_threads_held_message_stays_paused_through_the_drains_end_and_the_restart()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Stopped during a drain")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    drop(drain);
    held.await??;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the drain's end starts nothing"
    );
    let paused = |core: &Core| -> Result<()> {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert!(thread.queue_paused, "the Stop paused the queue");
        assert_eq!(store.queued(Some(&id))?.len(), 1, "the message is kept");
        Ok(())
    };
    paused(&core)?;

    let core = restart(core, root.path(), &model.url).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the restart starts nothing"
    );
    paused(&core)?;
    core.state.agent.shutdown();
    Ok(())
}

/// A message a drain held, then Stop All: the thread is idle, its turn not
/// yet started, but Stop All holds it as it would a running one. Neither
/// the drain's end nor the restart starts it, and Resume All delivers it.
#[tokio::test]
async fn stop_all_keeps_a_message_a_drain_held_through_the_drains_end_and_the_restart() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Stopped by Stop All during a drain")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    assert_eq!(result["paused"], 1, "{result}");
    drop(drain);
    held.await??;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the drain's end starts nothing"
    );
    let kept = |core: &Core| -> Result<()> {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert!(thread.queue_paused, "Stop All paused the queue");
        assert!(thread.stopped_by_all, "Stop All marked the thread");
        assert_eq!(store.queued(Some(&id))?.len(), 1, "the message is kept");
        Ok(())
    };
    kept(&core)?;

    let core = restart(core, root.path(), &model.url).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the restart starts nothing"
    );
    kept(&core)?;
    dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(
        turns_started(&requests, "Resume All to deliver the kept message").await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Send now on a message a drain holds, with Stop All committing at `point`
/// inside it: Send now read the Stop count when the user pressed it, so the
/// Stop All applies however late it lands. Neither the drain's end nor the
/// restart starts the message; the thread stays paused and marked.
async fn stop_all_during_send_now_on_a_held_message(point: &'static str) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Send now, then Stop All")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    let request = core.state.store.lock().queued(Some(&id))?[0].id.clone();
    let (reached, release) = crate::action::action_pause::install(&id, point);
    let sending = {
        let (core, id) = (core.clone(), id.clone());
        tokio::spawn(async move {
            dispatch(
                &core,
                Actor::User,
                Action::SendQueued {
                    id,
                    request,
                    delivery: Delivery::Now,
                    prompt: None,
                    attachments: None,
                },
            )
            .await
        })
    };
    reached.await?;
    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    assert_eq!(result["paused"], 1, "{point}: {result}");
    let _ = release.send(());
    sending.await??;
    drop(drain);
    held.await??;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "{point}: the drain's end starts nothing"
    );
    let kept = |core: &Core| -> Result<()> {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert!(thread.queue_paused, "{point}: Stop All paused the queue");
        assert!(thread.stopped_by_all, "{point}: Stop All marked the thread");
        assert_eq!(
            store.queued(Some(&id))?.len(),
            1,
            "{point}: the message is kept"
        );
        Ok(())
    };
    kept(&core)?;

    let core = restart(core, root.path(), &model.url).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "{point}: the restart starts nothing"
    );
    kept(&core)?;
    core.state.agent.shutdown();
    Ok(())
}

/// Stop All between Send now's save and its delivery.
#[tokio::test]
async fn stop_all_after_send_now_saved_its_message_cancels_its_delivery() -> Result<()> {
    stop_all_during_send_now_on_a_held_message("saved").await
}

/// Stop All between the user pressing Send now and its releasing the queue.
#[tokio::test]
async fn stop_all_before_send_now_released_the_queue_keeps_it_paused() -> Result<()> {
    stop_all_during_send_now_on_a_held_message("sampled").await
}

/// Resume All read every target's Stop count when the user pressed it: a
/// Stop on the last thread, landing while Resume All resumes the first,
/// keeps that thread stopped, and only the first gets its message.
#[tokio::test]
async fn a_stop_while_resume_all_resumes_an_earlier_thread_keeps_its_thread_stopped() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, "Resumed first")?;
    let last = create(&mut store, "Stopped while the first resumes")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let held = [send(&core, &first)?, send(&core, &last)?];
    waits_in_the_queue(&core, &first, 1)?;
    waits_in_the_queue(&core, &last, 1)?;
    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    assert_eq!(result["paused"], 2, "{result}");
    let order: Vec<String> = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .map(|thread| thread.id)
        .filter(|id| *id == first || *id == last)
        .collect();
    assert_eq!(order, [first.clone(), last.clone()], "Resume All's order");
    let (reached, release) = crate::action::action_pause::install(&first, "resumed");
    let resuming = {
        let core = core.clone();
        tokio::spawn(async move { dispatch(&core, Actor::User, Action::ResumeAll).await })
    };
    reached.await?;
    dispatch(&core, Actor::User, Action::Stop { id: last.clone() }).await?;
    let _ = release.send(());
    let result = resuming.await??;
    assert_eq!(result["resumed"], 1, "{result}");
    drop(drain);
    for held in held {
        held.await??;
    }
    assert_eq!(
        turns_started(&requests, "the first thread's message").await?,
        1,
        "only the first thread's message starts"
    );
    let store = core.state.store.lock();
    let thread = store.thread(&last)?;
    assert!(thread.queue_paused, "the Stop paused the last thread");
    assert_eq!(store.queued(Some(&last))?.len(), 1, "its message is kept");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A thread spawns a child, and a Stop lands on the child as it appears,
/// before its first request is queued: the child's counts were taken before
/// it existed, so the request waits and the child stays stopped.
#[tokio::test]
async fn a_stop_on_a_child_as_it_is_spawned_keeps_its_first_request_waiting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let parent = Uuid::new_v4().to_string();
    let cwd =
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(root.path())?)
            .to_string_lossy()
            .into_owned();
    store.create(
        &parent,
        "Spawns a child",
        Workspace {
            cwd,
            repository: None,
            branch: None,
            head: None,
            dirty: false,
            observed_at: String::new(),
            remote: None,
        },
    )?;
    let warp = store.create_warp("Crew")?;
    store.assign_warp(&parent, Some(&warp.id))?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (reached, release) = crate::action::action_pause::install(&parent, "spawned");
    let mut spawning = {
        let (core, parent) = (core.clone(), parent.clone());
        tokio::spawn(async move {
            crate::warps::execute(
                &core,
                &parent,
                json!({"op":"spawn","title":"Child","prompt":"Do work"}),
            )
            .await
        })
    };
    tokio::select! {
        res = reached => res?,
        res = &mut spawning => anyhow::bail!("spawn exited before reaching pause point: {res:?}"),
    }
    let child = core
        .state
        .store
        .lock()
        .threads()?
        .into_iter()
        .find(|thread| thread.title == "Child")
        .context("the spawned child")?
        .id;
    dispatch(&core, Actor::User, Action::Stop { id: child.clone() }).await?;
    let _ = release.send(());
    let spawned = spawning.await??;
    assert_eq!(spawned["id"], json!(child));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the stopped child's first request does not start"
    );
    let store = core.state.store.lock();
    assert!(
        store.thread(&child)?.queue_paused,
        "the Stop's pause stands"
    );
    assert_eq!(store.queued(Some(&child))?.len(), 1, "the request waits");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A delegating persistent thread's tick comes due, and a Stop lands just
/// after the tick is chosen: the thread is neither marked Running for the
/// tick's steer nor sent it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_as_a_delegating_threads_tick_is_chosen_leaves_it_unmarked_and_unsent() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Delegating, with a tick due")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.persistent = Some(crate::model::Persistence {
            tick_secs: 600,
            failures: 0,
            last_failure: None,
        });
        thread.status = Status::Delegating;
        thread.reminder = Some(crate::model::ThreadReminder {
            until: "2000-01-01T00:00:00Z".into(),
            text: "Check on the children".into(),
        });
        store.save_thread(&thread)?;
    }
    let stop = {
        let (core, id) = (core.clone(), id.clone());
        let runtime = tokio::runtime::Handle::current();
        move || {
            std::thread::spawn(move || {
                runtime.block_on(dispatch(&core, Actor::User, Action::Stop { id }))
            })
            .join()
            .expect("the Stop's thread")
            .expect("the Stop");
        }
    };
    crate::sleep::AFTER_TICKS_CHOSEN.with(|hook| *hook.borrow_mut() = Some(Box::new(stop)));
    crate::sleep::check_due(&core);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the tick's steer does not start"
    );
    let thread = core.state.store.lock().thread(&id)?;
    assert_ne!(thread.status, Status::Running, "no stale Running mark");
    assert!(thread.queue_paused, "the Stop's pause stands");
    core.state.agent.shutdown();
    Ok(())
}

/// Startup resumes two persistent threads, and a Stop lands on the last
/// while it resumes the first: startup read every thread's counts with the
/// snapshot that chose them, so the last stays stopped with its message.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_on_a_later_thread_while_startup_resumes_persistent_threads_keeps_it_stopped()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let first = create(&mut store, "Persistent, resumed first")?;
    let last = create(&mut store, "Persistent, stopped as the first resumes")?;
    for id in [&first, &last] {
        store.set_persistent(
            id,
            Some(crate::model::Persistence {
                tick_secs: 600,
                failures: 0,
                last_failure: None,
            }),
        )?;
        store.enqueue(id, "Do work".into(), Vec::new(), Vec::new())?;
    }
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let stop = {
        let (core, last) = (core.clone(), last.clone());
        let runtime = tokio::runtime::Handle::current();
        move || {
            std::thread::spawn(move || {
                runtime.block_on(dispatch(&core, Actor::User, Action::Stop { id: last }))
            })
            .join()
            .expect("the Stop's thread")
            .expect("the Stop");
        }
    };
    crate::sleep::AFTER_PERSISTENT_THREAD.with(|hook| *hook.borrow_mut() = Some(Box::new(stop)));
    crate::sleep::resume_persistent(&core)?;
    assert_eq!(
        turns_started(&requests, "the first thread's turn").await?,
        1,
        "only the first thread starts"
    );
    let store = core.state.store.lock();
    assert!(store.thread(&last)?.queue_paused, "the Stop's pause stands");
    // Its message waits, with the restart notice startup queued for it.
    let queued = store.queued(Some(&last))?;
    assert!(
        queued.iter().any(|message| message.prompt == "Do work"),
        "its message waits"
    );
    assert!(
        queued
            .iter()
            .all(|message| message.state == QueueState::Queued),
        "nothing of it was taken"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A message's delivery reserved it, and Stop All lands before the delivery
/// hands it over: the delivery keeps Stop All's pause and mark rather than
/// releasing the queue, so Resume All resumes the thread and the message
/// starts once.
#[tokio::test(flavor = "multi_thread")]
async fn stop_all_after_a_delivery_reserved_its_message_stays_for_resume_all() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Reserved, then Stop All")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (hook, slot) = stop_all_now(&core, &id);
    crate::queue::AFTER_RESERVING.with(|reserving| reserving.borrow_mut().replace(hook));
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Do work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Queue,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    delivered.await??;
    let stop_all = slot.lock().unwrap().take().context("Stop All ran")?;
    tokio::task::spawn_blocking(move || stop_all.join())
        .await?
        .map_err(|_| anyhow::anyhow!("Stop All's thread panicked"))??;
    tokio::time::sleep(Duration::from_millis(500)).await;
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert!(thread.queue_paused, "Stop All's pause stands");
        assert!(thread.stopped_by_all, "Stop All's mark stands");
        assert_eq!(store.queued(Some(&id))?.len(), 1, "the message waits");
    }
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "nothing reached the model"
    );
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 1, "{result}");
    assert_eq!(
        turns_started(&requests, "Resume All to start the message").await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Build pressed on an idle persistent thread during a drain, and Stop All
/// landing between Build's first check and its queuing: Build reads the
/// count again under the store's lock and refuses, so Stop All keeps its
/// pause and mark, and nothing is queued to start at the drain's end or the
/// restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_during_a_drained_build_keeps_its_pause_and_queues_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Built while Stop All lands")?;
    store.set_persistent(
        &id,
        Some(crate::model::Persistence {
            tick_secs: 600,
            failures: 0,
            last_failure: None,
        }),
    )?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (plan, revision) = {
        let plan = core.state.store.lock().create_plan(
            &id,
            json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
                {"id":"work","content":"Do work","status":"pending"}
            ]}),
        )?;
        (
            plan["id"].as_str().context("the plan id")?.to_owned(),
            plan["revision"].as_u64().context("the plan revision")?,
        )
    };
    let drain = crate::agent::drain(&core);
    let (hook, slot) = stop_all_now(&core, &id);
    crate::queue::BEFORE_BUILD_ENQUEUED.with(|before| before.borrow_mut().replace(hook));
    let built = crate::workflow::execute(
        &core,
        &id,
        "build_plan",
        json!({"id": plan, "revision": revision}),
        false,
    )
    .await;
    assert!(built.is_err(), "Build refuses once Stop All has landed");
    let stop_all = slot.lock().unwrap().take().context("Stop All ran")?;
    tokio::task::spawn_blocking(move || stop_all.join())
        .await?
        .map_err(|_| anyhow::anyhow!("Stop All's thread panicked"))??;
    drop(drain);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "nothing starts");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(thread.queue_paused, "Stop All's pause stands");
    assert!(thread.stopped_by_all, "Stop All's mark stands");
    assert!(store.queued(Some(&id))?.is_empty(), "no build is queued");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A delegating persistent thread Stop All stopped, whose reminder comes
/// due: its tick neither marks it Running nor sends its steer, which waits
/// for Resume All.
#[tokio::test]
async fn a_tick_due_on_a_delegating_thread_stop_all_stopped_starts_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Delegating, stopped, tick due")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.persistent = Some(crate::model::Persistence {
            tick_secs: 600,
            failures: 0,
            last_failure: None,
        });
        thread.status = Status::Delegating;
        store.save_thread(&thread)?;
    }
    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    assert_eq!(result["stopped"], 1, "{result}");
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.status = Status::Delegating;
        thread.reminder = Some(crate::model::ThreadReminder {
            until: "2000-01-01T00:00:00Z".into(),
            text: "Check on the children".into(),
        });
        store.save_thread(&thread)?;
    }
    crate::sleep::check_due(&core);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the tick starts nothing"
    );
    let thread = core.state.store.lock().thread(&id)?;
    assert!(thread.queue_paused, "Stop All's pause stands");
    assert!(thread.stopped_by_all, "Stop All's mark stands");
    assert_ne!(thread.status, Status::Running, "no Running mark");
    core.state.agent.shutdown();
    Ok(())
}

/// A user's action Stop All's pause holds back, made in a way the action
/// rejects. A rejected action changes nothing: Stop All's pause and marks
/// stand, nothing is queued, and nothing starts.
#[derive(Clone, Copy, Debug)]
enum Rejected {
    /// Build of a plan at a revision that is not its reviewed one.
    BuildStaleRevision,
    /// Build while the thread still has a queued message.
    BuildWithQueuedMessage,
    /// Send of a queued message that is not in the queue.
    SendQueuedMissing,
    /// An answer to a question the thread is not asking.
    AnswerUnknownQuestion,
    /// Resume of a turn Stop All cut short, on a thread held since.
    ResumeHeld,
    /// Resume of a peer's turn Stop All cut short, whose request has no
    /// caller to answer.
    ResumeCallerless,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejected_action_leaves_stop_alls_pause_and_marks_as_they_were() -> Result<()> {
    for rejected in [
        Rejected::BuildStaleRevision,
        Rejected::BuildWithQueuedMessage,
        Rejected::SendQueuedMissing,
        Rejected::AnswerUnknownQuestion,
        Rejected::ResumeHeld,
        Rejected::ResumeCallerless,
    ] {
        rejected_after_stop_all(rejected)
            .await
            .with_context(|| format!("{rejected:?}"))?;
    }
    Ok(())
}

async fn rejected_after_stop_all(rejected: Rejected) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, &format!("Stop All, then {rejected:?}"))?;
    // Persistent, so Stop All takes it with nothing queued; a queued message
    // where the case needs one; a running turn for Stop All to cut short
    // where the case resumes one.
    let resumes = matches!(rejected, Rejected::ResumeHeld | Rejected::ResumeCallerless);
    let callerless = matches!(rejected, Rejected::ResumeCallerless);
    let sender = create(&mut store, "Sender")?;
    if callerless {
        let mut thread = store.thread(&id)?;
        thread.peer_only = true;
        store.save_thread(&thread)?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
    }
    if !resumes {
        store.set_persistent(
            &id,
            Some(crate::model::Persistence {
                tick_secs: 600,
                failures: 0,
                last_failure: None,
            }),
        )?;
    }
    if matches!(
        rejected,
        Rejected::BuildWithQueuedMessage | Rejected::SendQueuedMissing
    ) {
        store.enqueue(&id, "Waiting".into(), Vec::new(), Vec::new())?;
    }
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (plan, revision) = {
        let plan = core.state.store.lock().create_plan(
            &id,
            json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
                {"id":"work","content":"Do work","status":"pending"}
            ]}),
        )?;
        (
            plan["id"].as_str().context("the plan id")?.to_owned(),
            plan["revision"].as_u64().context("the plan revision")?,
        )
    };
    if callerless {
        core.state.agent.wake_peer(&core, &id)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while requests.load(Ordering::SeqCst) < 1 {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "the peer's turn started"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A child whose interrupted turn answers no caller and is not one
        // its peer events alone started (which Resume starts again as it
        // began): nothing its recovery could answer.
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.peer_only = false;
        thread.parent = Some(sender.clone());
        store.save_thread(&thread)?;
    } else if resumes {
        let (_, delivered) = crate::queue::submit(
            &core,
            &id,
            "Work".into(),
            Vec::new(),
            Vec::new(),
            Delivery::Now,
            RequestOrigin::Send {
                request: None,
                from: None,
            },
            core.state.agent.epochs(&id),
        )?;
        timeout(Duration::from_secs(10), delivered).await???;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while requests.load(Ordering::SeqCst) < 1 {
            anyhow::ensure!(tokio::time::Instant::now() < deadline, "the turn started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    let taken = if resumes { "stopped" } else { "paused" };
    anyhow::ensure!(result[taken] == 1, "{result}");
    if matches!(rejected, Rejected::ResumeHeld) {
        dispatch(
            &core,
            Actor::User,
            Action::SetHold {
                id: id.clone(),
                hold: "Waiting on review".into(),
            },
        )
        .await?;
    }
    let before = requests.load(Ordering::SeqCst);
    let interrupted = core.state.store.lock().thread(&id)?.interrupted_by_all;
    let queued = core.state.store.lock().queued(Some(&id))?.len();
    let outcome = match rejected {
        Rejected::BuildStaleRevision => {
            crate::workflow::execute(
                &core,
                &id,
                "build_plan",
                json!({"id": plan, "revision": revision + 1}),
                false,
            )
            .await
        }
        Rejected::BuildWithQueuedMessage => {
            crate::workflow::execute(
                &core,
                &id,
                "build_plan",
                json!({"id": plan, "revision": revision}),
                false,
            )
            .await
        }
        Rejected::SendQueuedMissing => dispatch(
            &core,
            Actor::User,
            Action::SendQueued {
                id: id.clone(),
                request: uuid::Uuid::new_v4().to_string(),
                delivery: Delivery::Now,
                prompt: Some("Edited".into()),
                attachments: None,
            },
        )
        .await
        .map(|_| Value::Null),
        Rejected::AnswerUnknownQuestion => {
            crate::workflow::execute(
                &core,
                &id,
                "answer_question",
                json!({"id": uuid::Uuid::new_v4().to_string(), "answers": {}}),
                false,
            )
            .await
        }
        Rejected::ResumeHeld | Rejected::ResumeCallerless => dispatch(
            &core,
            Actor::User,
            Action::Resume {
                id: id.clone(),
                request: uuid::Uuid::new_v4().to_string(),
            },
        )
        .await
        .map(|_| Value::Null),
    };
    anyhow::ensure!(outcome.is_err(), "the action was rejected: {outcome:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    anyhow::ensure!(thread.queue_paused, "Stop All's pause stands");
    anyhow::ensure!(thread.stopped_by_all, "Stop All's mark stands");
    anyhow::ensure!(
        thread.interrupted_by_all == interrupted,
        "Stop All's interruption stands"
    );
    anyhow::ensure!(
        store.queued(Some(&id))?.len() == queued,
        "the queue is as it was"
    );
    drop(store);
    anyhow::ensure!(requests.load(Ordering::SeqCst) == before, "nothing starts");
    core.state.agent.shutdown();
    Ok(())
}

/// Send now, or a steer, on a thread Stop All is stopping: Stop All has
/// paused and marked it, and its stop of the running turn waits for the
/// delivery lock. The user acts after Stop All, so their message runs and
/// clears Stop All's marks, and Resume All later finds nothing to resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_now_after_stop_all_paused_a_busy_thread_clears_its_marks() -> Result<()> {
    for delivery in [Delivery::Now, Delivery::Steer] {
        fresh_action_after_stop_all(delivery)
            .await
            .with_context(|| format!("{delivery:?}"))?;
    }
    Ok(())
}

async fn fresh_action_after_stop_all(delivery: Delivery) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Busy, then Stop All, then Send now")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(tokio::time::Instant::now() < deadline, "the turn started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let guard = core.state.agent.lock_delivery(&id).await?;
    let stop_all = tokio::spawn({
        let core = core.clone();
        async move {
            dispatch(
                &core,
                Actor::User,
                Action::StopAll {
                    include_acting: false,
                },
            )
            .await
        }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let thread = core.state.store.lock().thread(&id)?;
        if thread.queue_paused && thread.stopped_by_all {
            anyhow::ensure!(thread.status.busy(), "Stop All has not stopped the turn");
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "Stop All committed on the thread"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Now".into(),
        Vec::new(),
        Vec::new(),
        delivery,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    drop(guard);
    timeout(Duration::from_secs(10), stop_all).await???;
    timeout(Duration::from_secs(10), delivered).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 2 {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the user's request started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let thread = core.state.store.lock().thread(&id)?;
    assert!(
        !thread.queue_paused,
        "the user's Send now released the queue"
    );
    assert!(!thread.stopped_by_all, "Stop All's mark is cleared");
    assert!(
        !thread.interrupted_by_all,
        "Stop All's interruption is cleared"
    );
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 0, "{result}");
    core.state.agent.shutdown();
    Ok(())
}

/// A phone's steer that left it before a Stop All and reaches the thread
/// while Stop All, having paused and marked it, is still ending its turn:
/// the phone could not have known, so the message is not the user's word
/// after that Stop. It is kept and waits; the turn ends, the pause and the
/// marks stand, and nothing starts. The same steer typed on the desktop at
/// that moment runs (`send_now_after_stop_all_paused_a_busy_thread_clears_its_marks`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_phones_steer_reaching_a_turn_stop_all_is_ending_waits_behind_the_pause() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Busy, then Stop All, then a phone's steer")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(tokio::time::Instant::now() < deadline, "the turn started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Holding the delivery lock keeps Stop All from ending the turn it has
    // already paused and marked.
    let guard = core.state.agent.lock_delivery(&id).await?;
    let stop_all = tokio::spawn({
        let core = core.clone();
        async move {
            dispatch(
                &core,
                Actor::User,
                Action::StopAll {
                    include_acting: false,
                },
            )
            .await
        }
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let thread = core.state.store.lock().thread(&id)?;
        if thread.queue_paused && thread.stopped_by_all {
            anyhow::ensure!(thread.status.busy(), "Stop All has not stopped the turn");
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "Stop All committed on the thread"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let request = Uuid::new_v4().to_string();
    // Kept at once: it does not wait on a delivery, which the lock held
    // here would never let start.
    let sent = timeout(
        Duration::from_secs(10),
        dispatch(
            &core,
            Actor::RemoteControl,
            Action::Send {
                id: id.clone(),
                request: Some(request.clone()),
                prompt: "Sent before the Stop, arriving after it".into(),
                skills: Vec::new(),
                attachments: Vec::new(),
                delivery: Delivery::Steer,
                page: None,
            },
        ),
    )
    .await
    .context("the phone's steer waited on a delivery, as one that lifts the pause does")??;
    assert_eq!(sent["request"], request, "the phone's message is kept");
    drop(guard);
    let stopped = timeout(Duration::from_secs(10), stop_all).await???;
    assert_eq!(stopped["stopped"], 1, "{stopped}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while core.state.store.lock().thread(&id)?.status.busy() {
        anyhow::ensure!(tokio::time::Instant::now() < deadline, "the turn ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Long enough for a delivery to start, had the pause been lifted.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 1, "no turn replaced it");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(!thread.status.busy(), "the thread stays stopped");
    assert!(thread.queue_paused, "Stop All's pause stands");
    assert!(thread.stopped_by_all, "Stop All's mark stands");
    let message = store.queued_message(&id, &request)?;
    assert_eq!(message.state, crate::queue::QueueState::Queued);
    assert!(!message.steer, "it waits for a turn of its own");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A claim never lifts a pause: a message claimed from a paused queue
/// leaves the queue paused and Stop All's marks in place, so the gate then
/// refuses its turn. Only a release, after an action's checks, lifts one.
#[test]
fn a_claim_never_lifts_a_pause() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Paused, then claimed")?;
    let message = store.enqueue(&id, "Waiting".into(), Vec::new(), Vec::new())?;
    store.pause_queue(&id)?;
    let mut thread = store.thread(&id)?;
    thread.stopped_by_all = true;
    store.save_thread(&thread)?;
    assert!(store.claim_queued(&id, Some(&message.id))?.is_some());
    let thread = store.thread(&id)?;
    assert!(thread.queue_paused, "the pause stands");
    assert!(thread.stopped_by_all, "Stop All's mark stands");
    Ok(())
}

/// A turn that starts after Stop All read the threads and before it paused
/// them (a delivery a drain held, released in between) is stopped, not
/// merely paused: Stop All reads whether each target is busy under the lock
/// that pauses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_stops_a_turn_that_started_after_it_read_the_threads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Held, then started during Stop All")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    let (reached, release) = crate::action::action_pause::install(&id, "chosen");
    let stop_all = tokio::spawn({
        let core = core.clone();
        async move {
            dispatch(
                &core,
                Actor::User,
                Action::StopAll {
                    include_acting: false,
                },
            )
            .await
        }
    });
    timeout(Duration::from_secs(10), reached).await??;
    drop(drain);
    timeout(Duration::from_secs(10), delivered).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the held turn started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    release
        .send(())
        .map_err(|()| anyhow::anyhow!("Stop All went on"))?;
    let result = timeout(Duration::from_secs(10), stop_all).await???;
    assert_eq!(result["stopped"], 1, "{result}");
    let thread = core.state.store.lock().thread(&id)?;
    assert!(
        !thread.status.busy(),
        "the turn was stopped: {:?}",
        thread.status
    );
    assert!(thread.queue_paused && thread.stopped_by_all);
    assert!(
        thread.interrupted_by_all,
        "Resume All recovers the cut turn"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Stop All between a delivery's reservation and its Running mark: the mark
/// is not recorded, the gate refuses the delivery, and the thread is left
/// idle and paused with its message queued, for Resume All to start once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_between_a_reservation_and_its_running_mark_leaves_no_running() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Reserved, then Stop All")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (hook, slot) = stop_all_now(&core, &id);
    crate::queue::BEFORE_RUNNING.with(|before| before.borrow_mut().replace(hook));
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    let stop_all = slot.lock().unwrap().take().context("Stop All ran")?;
    tokio::task::spawn_blocking(move || stop_all.join())
        .await?
        .map_err(|_| anyhow::anyhow!("Stop All's thread panicked"))??;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "nothing starts");
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert!(
            !thread.status.busy(),
            "no Running left: {:?}",
            thread.status
        );
        assert!(thread.queue_paused && thread.stopped_by_all);
        assert_eq!(store.queued(Some(&id))?.len(), 1, "the message waits");
    }
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 1, "{result}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "Resume All started it"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 1, "once");
    core.state.agent.shutdown();
    Ok(())
}

/// Stop All after a delivery reserved its message and marked the thread
/// Running, before its turn started: Stop All stops the thread, the gate
/// refuses the delivery, and since no turn ran nothing is left to recover.
/// Resume All starts the original message from the queue, not a synthetic
/// recovery of a turn that never ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_after_a_reservation_marked_running_resumes_the_message_not_a_recovery()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Reserved and Running, then Stop All")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (hook, slot) = stop_all_now(&core, &id);
    crate::queue::AFTER_RESERVING.with(|after| after.borrow_mut().replace(hook));
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    let stop_all = slot.lock().unwrap().take().context("Stop All ran")?;
    let result = tokio::task::spawn_blocking(move || stop_all.join())
        .await?
        .map_err(|_| anyhow::anyhow!("Stop All's thread panicked"))??;
    assert_eq!(result["stopped"], 1, "{result}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "nothing starts");
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert!(!thread.status.busy(), "settled: {:?}", thread.status);
        assert!(thread.queue_paused && thread.stopped_by_all);
        assert!(
            !thread.interrupted_by_all,
            "no turn ran, so none was cut short"
        );
        assert_eq!(store.queued(Some(&id))?.len(), 1, "the message waits");
    }
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 1, "{result}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "Resume All started it"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 1, "once");
    assert!(
        core.state.store.lock().queued(Some(&id))?.is_empty(),
        "the turn Resume All started is the original message"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A peer's turn that starts while a reservation is on its way to the gate
/// keeps Stop All's interruption: the refused reservation's message never
/// started, but the peer's turn did, and it is that turn's to recover.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_reservation_keeps_a_peer_turns_interruption() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Reserved, then a peer's turn, then Stop All")?;
    let sender = create(&mut store, "Sender")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (stop_all, slot) = stop_all_now(&core, &id);
    let hook = {
        let core = core.clone();
        let (id, sender) = (id.clone(), sender.clone());
        Box::new(move || {
            core.state
                .store
                .lock()
                .post_peer(&id, &sender, None, PeerKind::Message, "Update")
                .expect("a peer event");
            core.state
                .agent
                .wake_peer(&core, &id)
                .expect("the peer's wake");
            assert!(
                core.state
                    .store
                    .lock()
                    .thread(&id)
                    .expect("the thread")
                    .status
                    .busy(),
                "the peer's turn started"
            );
            stop_all();
        })
    };
    crate::queue::BEFORE_RUNNING.with(|before| before.borrow_mut().replace(hook));
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    let stop_all = slot.lock().unwrap().take().context("Stop All ran")?;
    tokio::task::spawn_blocking(move || stop_all.join())
        .await?
        .map_err(|_| anyhow::anyhow!("Stop All's thread panicked"))??;
    {
        let thread = core.state.store.lock().thread(&id)?;
        assert!(!thread.status.busy(), "stopped: {:?}", thread.status);
        assert!(thread.stopped_by_all, "Stop All's mark");
        assert!(thread.interrupted_by_all, "the peer's turn was cut short");
        assert_eq!(
            core.state.store.lock().queued(Some(&id))?.len(),
            1,
            "the refused message waits"
        );
    }
    let _ = requests;
    core.state.agent.shutdown();
    Ok(())
}

/// A small seeded generator, so a failing interleaving replays from its seed.
struct Interleaving(u64);

impl Interleaving {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, n: u64) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x % n
    }
}

/// One user or peer action in an interleaving, on thread `.0` where it has one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Send(usize, Delivery),
    PeerWake(usize),
    Build(usize),
    Resume(usize),
    ResumeAll,
    Stop(usize),
    StopAll,
    /// Makes the thread's sessions fail to start (a context window the
    /// model no longer offers), or start again: a Send, a wake or a
    /// recovery that meets it fails as a start does.
    Break(usize),
}

/// What the invariants read of a thread once it has settled.
#[derive(Clone, Debug, PartialEq)]
struct Settled {
    status: Status,
    paused: bool,
    stopped_by_all: bool,
    stopped_by_user: bool,
    interrupted_by_all: bool,
    queued: usize,
    sending: usize,
    session: bool,
}

const THREADS: usize = 3;

fn random_act(rng: &mut Interleaving) -> Act {
    let thread = rng.below(THREADS as u64) as usize;
    match rng.below(13) {
        0..=1 => Act::Send(thread, Delivery::Queue),
        2..=3 => Act::Send(thread, Delivery::Now),
        4 => Act::Send(thread, Delivery::Steer),
        5..=6 => Act::PeerWake(thread),
        7 => Act::Build(thread),
        8 => Act::Resume(thread),
        9 => Act::ResumeAll,
        10 => Act::Stop(thread),
        11 => Act::StopAll,
        _ => Act::Break(thread),
    }
}

/// What an action left to check: a request a Send queued, which is never
/// lost, and the threads Resume All reported it could not resume.
#[derive(Default)]
struct Acted {
    sent: Option<(String, String)>,
    unresumed: Vec<String>,
    /// The thread of an action its checks rejected.
    rejected: Option<usize>,
}

/// Runs `act`. A rejected action is expected and leaves nothing to check.
async fn run_act(
    core: &Core,
    ids: &[String],
    plans: &[(String, u64)],
    sender: &str,
    act: Act,
) -> Acted {
    match act {
        Act::Send(thread, delivery) => {
            let request = uuid::Uuid::new_v4().to_string();
            let sent = dispatch(
                core,
                Actor::User,
                Action::Send {
                    id: ids[thread].clone(),
                    request: Some(request.clone()),
                    prompt: format!("Message {request}"),
                    skills: Vec::new(),
                    attachments: Vec::new(),
                    delivery,
                    page: None,
                },
            )
            .await;
            Acted {
                rejected: sent.is_err().then_some(thread),
                sent: sent.ok().map(|_| (ids[thread].clone(), request)),
                ..Acted::default()
            }
        }
        Act::PeerWake(thread) => {
            let posted = core.state.store.lock().post_peer(
                &ids[thread],
                sender,
                None,
                PeerKind::Message,
                "Update",
            );
            if posted.is_ok() {
                let _ = core.state.agent.wake_peer(core, &ids[thread]);
            }
            Acted::default()
        }
        Act::Build(thread) => {
            let (plan, revision) = &plans[thread];
            let built = crate::workflow::execute(
                core,
                &ids[thread],
                "build_plan",
                json!({"id": plan, "revision": revision}),
                false,
            )
            .await;
            Acted {
                rejected: built.is_err().then_some(thread),
                ..Acted::default()
            }
        }
        Act::Resume(thread) => {
            let resumed = dispatch(
                core,
                Actor::User,
                Action::Resume {
                    id: ids[thread].clone(),
                    request: uuid::Uuid::new_v4().to_string(),
                },
            )
            .await;
            Acted {
                rejected: resumed.is_err().then_some(thread),
                ..Acted::default()
            }
        }
        Act::ResumeAll => {
            let result = dispatch(core, Actor::User, Action::ResumeAll)
                .await
                .unwrap_or_default();
            Acted {
                unresumed: result["failures"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|failure| failure.as_str())
                    .filter_map(|failure| failure.split(':').next())
                    .map(str::to_owned)
                    .collect(),
                ..Acted::default()
            }
        }
        Act::Stop(thread) => {
            let _ = dispatch(
                core,
                Actor::User,
                Action::Stop {
                    id: ids[thread].clone(),
                },
            )
            .await;
            Acted::default()
        }
        Act::StopAll => {
            let _ = dispatch(
                core,
                Actor::User,
                Action::StopAll {
                    include_acting: false,
                },
            )
            .await;
            Acted::default()
        }
        Act::Break(thread) => {
            let store = core.state.store.lock();
            if let Ok(mut broken) = store.thread(&ids[thread]) {
                broken.context_window = match broken.context_window {
                    Some(_) => None,
                    None => Some(1),
                };
                let _ = store.save_thread(&broken);
            }
            Acted::default()
        }
    }
}

fn settled_threads(core: &Core, ids: &[String]) -> Result<Vec<Settled>> {
    let store = core.state.store.lock();
    ids.iter()
        .map(|id| {
            let thread = store.thread(id)?;
            let queued = store.queued(Some(id))?;
            Ok(Settled {
                status: thread.status,
                paused: thread.queue_paused,
                stopped_by_all: thread.stopped_by_all,
                stopped_by_user: thread.stopped_by_user,
                interrupted_by_all: thread.interrupted_by_all,
                queued: queued.len(),
                sending: queued
                    .iter()
                    .filter(|message| message.state == crate::queue::QueueState::Sending)
                    .count(),
                session: core.state.agent.turn_under_way(id),
            })
        })
        .collect()
}

/// Waits until no delivery is under way and the threads read the same twice.
async fn settle(core: &Core, ids: &[String]) -> Result<Vec<Settled>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut last: Option<Vec<Settled>> = None;
    loop {
        let quiet = ids.iter().all(|id| {
            core.state.agent.try_lock_delivery(id).is_some() && !core.state.agent.input_waiting(id)
        });
        let now = settled_threads(core, ids)?;
        let sending = now.iter().any(|thread| thread.sending > 0);
        if quiet && !sending && last.as_ref() == Some(&now) {
            return Ok(now);
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the threads never settled: {now:?}"
        );
        last = Some(now);
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// The invariants above `Agent::admit_turn`, as a settled thread shows them.
/// The last status, pause and queue events of each of `ids`, for a failure.
fn recent_events(root: &Path, ids: &[String]) -> String {
    let read = || -> Result<String> {
        let conn = rusqlite::Connection::open_with_flags(
            root.join("threads.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut out = String::new();
        for (n, id) in ids.iter().enumerate() {
            let mut rows = conn.prepare(
                "SELECT seq, body FROM events WHERE thread_id=?1 AND (body LIKE '%\"status\"%' OR body LIKE '%aused%' OR body LIKE '%queue%') ORDER BY seq DESC LIMIT 16",
            )?;
            let mut lines: Vec<String> = rows
                .query_map([id], |row| {
                    Ok(format!(
                        "{} {}",
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?
                            .chars()
                            .take(220)
                            .collect::<String>()
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            lines.reverse();
            out.push_str(&format!("\nthread {n} {id}:\n  {}", lines.join("\n  ")));
        }
        Ok(out)
    };
    read().unwrap_or_else(|error| format!("events unreadable: {error:#}"))
}

fn check_invariants(
    core: &Core,
    ids: &[String],
    threads: &[Settled],
    sent: &[(String, String)],
) -> Result<()> {
    for (id, thread) in ids.iter().zip(threads) {
        anyhow::ensure!(
            !(thread.stopped_by_all || thread.stopped_by_user) || thread.paused,
            "a stop's mark without its pause on {id}: {thread:?}"
        );
        anyhow::ensure!(
            !thread.interrupted_by_all || thread.stopped_by_all,
            "an interruption without Stop All's mark on {id}: {thread:?}"
        );
        anyhow::ensure!(
            !thread.paused || !thread.status.busy(),
            "a turn running on a paused queue on {id}: {thread:?}"
        );
        anyhow::ensure!(
            !thread.status.busy() || thread.session,
            "busy with no turn under way on {id}: {thread:?}"
        );
    }
    let store = core.state.store.lock();
    for (thread, request) in sent {
        anyhow::ensure!(
            store.queued_or_delivered(thread, request)?.is_some(),
            "request {request} to {thread} was lost"
        );
    }
    Ok(())
}

async fn interleave(seed: u64, steps: usize) -> Result<()> {
    let mut rng = Interleaving::new(seed);
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let ids: Vec<String> = (0..THREADS)
        .map(|n| create(&mut store, &format!("Thread {n}")))
        .collect::<Result<_>>()?;
    let sender = create(&mut store, "Sender")?;
    drop(store);
    // In half the seeds an idle session gives its history back at once, so
    // the next input reads it back (`Loop::reload`) while Stops land.
    if seed.is_multiple_of(2) && std::env::var_os("RIVER_PILOT_INTERLEAVING_KEEP_HISTORY").is_none()
    {
        for id in &ids {
            crate::agent::RELEASE_AFTER_FOR
                .lock()
                .insert(id.clone(), Duration::from_millis(20));
        }
    }
    let mut core = core_with_model(root.path(), &model.url)?;
    let plans: Vec<(String, u64)> = ids
        .iter()
        .map(|id| {
            let plan = core.state.store.lock().create_plan(
                id,
                json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
                    {"id":"work","content":"Do work","status":"pending"}
                ]}),
            )?;
            Ok((
                plan["id"].as_str().context("the plan id")?.to_owned(),
                plan["revision"].as_u64().context("the plan revision")?,
            ))
        })
        .collect::<Result<_>>()?;
    let mut drain = None;
    let mut sent = Vec::new();
    let mut history = vec![format!("threads {ids:?}")];
    for step in 0..steps {
        match rng.below(12) {
            0 => {
                drain = match drain.take() {
                    Some(_) => None,
                    None => Some(crate::agent::drain(&core)),
                };
                history.push(format!("{step}: drain {}", drain.is_some()));
            }
            1 => {
                // As a daemon restarts: the process ends with the drain heal
                // holds still on (`shutdown` lets what it held give up), and
                // the new one opens the store only once nothing of the old
                // one runs. Here the old core's tasks share the test's
                // runtime, so the reopen waits for them to drop it.
                core.state.agent.shutdown();
                drop(drain.take());
                history.push(format!("{step}: restart"));
                core = restart(core, root.path(), &model.url)
                    .await
                    .with_context(|| format!("{history:?}"))?;
            }
            2..=3 => {
                // The next read of a released history on this thread takes
                // up to 300 ms, so what this step does can meet it.
                let thread = rng.below(THREADS as u64) as usize;
                let wait = rng.below(300);
                let (reached, _) = oneshot::channel();
                let (release, held) = oneshot::channel::<()>();
                crate::agent::HISTORY_HOLDS
                    .lock()
                    .insert(ids[thread].clone(), (reached, held));
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    drop(release);
                });
                history.push(format!("{step}: slow reload {thread} {wait} ms"));
            }
            _ => {}
        }
        let acts: Vec<Act> = (0..=rng.below(3)).map(|_| random_act(&mut rng)).collect();
        // Settled again after a restart or a drain's change, so what the step
        // changes is told from what they set going.
        let before = settle(&core, &ids)
            .await
            .with_context(|| format!("{history:?}"))?;
        history.push(format!("{step}: {acts:?}"));
        let mut running = Vec::new();
        for act in acts.iter().copied() {
            let delay = rng.below(25);
            let (core, ids, plans, sender) =
                (core.clone(), ids.clone(), plans.clone(), sender.clone());
            running.push(tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                run_act(&core, &ids, &plans, &sender, act).await
            }));
        }
        let mut unresumed = Vec::new();
        let mut rejected = Vec::new();
        for task in running {
            let acted = timeout(Duration::from_secs(20), task)
                .await
                .with_context(|| format!("an action hung: {history:?}"))??;
            sent.extend(acted.sent);
            unresumed.extend(acted.unresumed);
            rejected.extend(acted.rejected);
        }
        let threads = settle(&core, &ids)
            .await
            .with_context(|| format!("{history:?}"))?;
        check_invariants(&core, &ids, &threads, &sent)
            .with_context(|| format!("{history:?}"))
            .with_context(|| recent_events(root.path(), &ids))?;
        if acts == [Act::StopAll] && drain.is_none() {
            let before = requests.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(300)).await;
            let after = settled_threads(&core, &ids)?;
            anyhow::ensure!(
                after.iter().all(|thread| !thread.status.busy()),
                "a turn runs after Stop All: {after:?} {history:?}"
            );
            anyhow::ensure!(
                requests.load(Ordering::SeqCst) == before,
                "a turn started after Stop All: {history:?}"
            );
        }
        // A lone action its checks rejected changed nothing on its thread.
        if let ([_], [thread]) = (&acts[..], &rejected[..]) {
            let (was, is) = (&before[*thread], &threads[*thread]);
            anyhow::ensure!(
                (
                    was.paused,
                    was.stopped_by_all,
                    was.stopped_by_user,
                    was.interrupted_by_all,
                    was.queued
                ) == (
                    is.paused,
                    is.stopped_by_all,
                    is.stopped_by_user,
                    is.interrupted_by_all,
                    is.queued
                ),
                "a rejected {acts:?} changed thread {thread}: {was:?} -> {is:?} {history:?}"
            );
        }
        if let [Act::Stop(thread)] = acts[..] {
            let after = &threads[thread];
            anyhow::ensure!(
                !after.status.busy() && after.paused && after.stopped_by_user,
                "Stop left thread {thread} {after:?}: {history:?}"
            );
        }
        if acts == [Act::ResumeAll] {
            // A thread Resume All could not resume (a peer's turn with no
            // caller to answer) keeps Stop All's pause and marks.
            for (id, thread) in ids.iter().zip(&threads) {
                anyhow::ensure!(
                    !thread.stopped_by_all || unresumed.contains(id),
                    "Resume All left {id} stopped: {thread:?} {history:?}"
                );
            }
        }
    }
    drop(drain);
    core.state.agent.shutdown();
    Ok(())
}

/// Random interleavings of Send, Send now, a steer, a peer's wake, Build,
/// Resume, Resume All, Stop and Stop All on three threads, at random delays,
/// with a drain coming and going and restarts between steps. After every
/// step, once the threads settle, the invariants above `Agent::admit_turn`
/// hold. `RIVER_PILOT_INTERLEAVING_SEEDS` and `RIVER_PILOT_INTERLEAVING_FIRST_SEED` run
/// more, or replay one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_interleavings_keep_the_invariants() -> Result<()> {
    let seeds: u64 = std::env::var("RIVER_PILOT_INTERLEAVING_SEEDS")
        .ok()
        .and_then(|seeds| seeds.parse().ok())
        .unwrap_or(4);
    let first: u64 = std::env::var("RIVER_PILOT_INTERLEAVING_FIRST_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or(0);
    for seed in first..first + seeds {
        interleave(seed, 20)
            .await
            .with_context(|| format!("seed {seed}"))?;
    }
    Ok(())
}

/// One of `Agent::wake_peer`'s test hooks.
type WakeHook = &'static std::thread::LocalKey<std::cell::RefCell<Option<Box<dyn FnOnce()>>>>;

/// Stop at `hook` in a peer wake on thread `id`, run to its end.
fn stop_during_a_wake(core: &Core, id: &str, hook: WakeHook) {
    let (core, id) = (core.clone(), id.to_owned());
    hook.with(|hook| {
        hook.borrow_mut().replace(Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(dispatch(
                    &core,
                    Actor::User,
                    Action::Stop { id },
                ))
            })
            .expect("stopping the thread");
        }));
    });
}

/// A Stop between a peer wake's admission and its session: the wake starts
/// no turn and leaves no Running, and the thread stays stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_between_a_peer_wakes_admission_and_its_session_starts_nothing() -> Result<()> {
    a_stop_during_a_peer_wake(&crate::agent::AFTER_PEER_ADMISSION).await
}

/// A Stop after a peer wake's session is up and before the wake reaches it:
/// the idle session takes the stop, the wake starts no turn, and the Running
/// the wake's admission recorded is settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_a_peer_wakes_session_starts_starts_nothing() -> Result<()> {
    a_stop_during_a_peer_wake(&crate::agent::AFTER_PEER_SESSION).await
}

async fn a_stop_during_a_peer_wake(hook: WakeHook) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Stopped as a peer wakes it")?;
    let sender = create(&mut store, "Sender")?;
    store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    stop_during_a_wake(&core, &id, hook);
    core.state.agent.wake_peer(&core, &id)?;
    assert!(
        hook.with(|hook| hook.borrow().is_none()),
        "the Stop ran during the wake"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no turn starts");
    let thread = core.state.store.lock().thread(&id)?;
    assert!(
        !thread.status.busy(),
        "no Running left: {:?}",
        thread.status
    );
    assert!(
        thread.queue_paused && thread.stopped_by_user,
        "still stopped"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A peer wake with nothing to wake for while a reservation waits, then Stop
/// All: the wake admitted no turn, so the refused reservation's message is
/// what Resume All starts, not a recovery of a turn that never ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_with_nothing_to_do_does_not_count_as_a_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Reserved, an empty wake, then Stop All")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let woken = {
        let (core, id) = (core.clone(), id.clone());
        Box::new(move || {
            core.state
                .agent
                .wake_peer(&core, &id)
                .expect("the empty wake");
        })
    };
    crate::queue::BEFORE_RUNNING.with(|before| before.borrow_mut().replace(woken));
    let (stop_all, slot) = stop_all_now(&core, &id);
    crate::queue::AFTER_RESERVING.with(|after| after.borrow_mut().replace(stop_all));
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    let stop_all = slot.lock().unwrap().take().context("Stop All ran")?;
    tokio::task::spawn_blocking(move || stop_all.join())
        .await?
        .map_err(|_| anyhow::anyhow!("Stop All's thread panicked"))??;
    assert!(
        !core.state.store.lock().thread(&id)?.interrupted_by_all,
        "no turn ran, so none was cut short"
    );
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 1, "{result}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "Resume All started it"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        core.state.store.lock().queued(Some(&id))?.is_empty(),
        "the turn Resume All started is the original message"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Resume All of a turn Stop All cut short, with a peer's turn starting the
/// moment Resume All released the thread: the recovery was queued in the
/// same step as the release, so Resume All reports nothing failed and leaves
/// no Stop All mark on the thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_starting_as_resume_all_releases_leaves_no_stale_marks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Cut short, then resumed under a peer's wake")?;
    let sender = create(&mut store, "Sender")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Work".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while requests.load(Ordering::SeqCst) < 1 {
        anyhow::ensure!(tokio::time::Instant::now() < deadline, "the turn started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let result = dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: false,
        },
    )
    .await?;
    assert_eq!(result["stopped"], 1, "{result}");
    assert!(core.state.store.lock().thread(&id)?.interrupted_by_all);
    core.state
        .store
        .lock()
        .post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
    {
        let (core, id) = (core.clone(), id.clone());
        crate::action::action_pause::install_hook(
            &id.clone(),
            "released",
            Box::new(move || {
                let _ = core.state.agent.wake_peer(&core, &id);
            }),
        );
    }
    let result = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(result["resumed"], 1, "{result}");
    assert_eq!(result["failures"], json!([]), "{result}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let thread = core.state.store.lock().thread(&id)?;
    assert!(
        !thread.stopped_by_all && !thread.interrupted_by_all,
        "no stale Stop All mark: {:?}",
        thread.status
    );
    assert!(!thread.queue_paused, "resumed");
    core.state.agent.shutdown();
    Ok(())
}

/// A Stop, or Stop All, while a session reads its released history back
/// for a message: it cancels the read rather than waiting for it, the
/// message goes back to the queue unstarted, and the thread is left stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_during_a_history_reload_cancels_it() -> Result<()> {
    for all in [false, true] {
        stop_during_a_reload(all)
            .await
            .with_context(|| if all { "Stop All" } else { "Stop" })?;
    }
    Ok(())
}

/// A Stop that cancelled a history reload leaves a delayed stop for the
/// input it handed back. Newer work the user sends as that delayed stop
/// decides is left running: the delayed stop checks and stops in one hold of
/// the store's lock, so the newer turn cannot start in between, and it stops
/// only the turn it was for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_stop_leaves_newer_work_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests, gate) = gated_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Stopped during a reload, then sent to")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    crate::agent::RELEASE_AFTER_FOR
        .lock()
        .insert(id.clone(), Duration::from_millis(50));
    let freed = core.state.agent.histories_freed();
    let send = {
        let id = id.clone();
        move |core: &Core, prompt: &str| {
            crate::queue::submit(
                core,
                &id,
                prompt.into(),
                Vec::new(),
                Vec::new(),
                Delivery::Now,
                RequestOrigin::Send {
                    request: None,
                    from: None,
                },
                core.state.agent.epochs(&id),
            )
        }
    };
    let (_, delivered) = send(&core, "First")?;
    timeout(Duration::from_secs(10), delivered).await???;
    until(
        "the first turn to end and its history to be released",
        || {
            Ok(core.state.store.lock().thread(&id)?.status == Status::Idle
                && core.state.agent.histories_freed() > freed)
        },
    )
    .await?;
    // The answers' records so far: the first turn's.
    let answered = || -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT COUNT(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.text')='Done.'",
            [&id],
            |row| row.get(0),
        )?)
    };
    let first = answered()?;
    let (reached, reading) = oneshot::channel();
    let (mut release, held) = oneshot::channel();
    crate::agent::HISTORY_HOLDS
        .lock()
        .insert(id.clone(), (reached, held));
    let (stop_reached, deciding) = oneshot::channel();
    let (decide, stop_held) = std::sync::mpsc::channel();
    let (stop_done, decided) = oneshot::channel();
    crate::agent::DELAYED_STOP_HOLDS
        .lock()
        .insert(id.clone(), (stop_reached, stop_held, stop_done));
    let (_, delivered) = send(&core, "Second")?;
    timeout(Duration::from_secs(10), reading)
        .await
        .context("the reload to start")??;
    stop_during_the_held_read(&core, &id, Action::Stop { id: id.clone() }, &mut release).await?;
    timeout(Duration::from_secs(10), delivered).await???;
    timeout(Duration::from_secs(10), deciding)
        .await
        .context("the delayed stop to reach its decision")??;
    // The delayed stop has checked and not yet stopped: the user sends newer
    // work, which releases the Stop's pause as any Send does.
    let sending = {
        let (core, send) = (core.clone(), send.clone());
        tokio::task::spawn_blocking(move || send(&core, "Third"))
    };
    until("the newer turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) >= 2)
    })
    .await?;
    let _ = decide.send(());
    let (_, delivered) = timeout(Duration::from_secs(10), sending).await???;
    timeout(Duration::from_secs(10), delivered).await???;
    timeout(Duration::from_secs(10), decided)
        .await
        .context("the delayed stop to finish")??;
    // The newer turn answers now. Stopped, it would have ended without its
    // answer and with its queue paused; left alone, it ends answered.
    gate.add_permits(16);
    until("the newer turn to end", || {
        Ok(core.state.store.lock().thread(&id)?.status == Status::Idle)
    })
    .await?;
    assert!(answered()? > first, "the newer turn answered, not stopped");
    assert!(
        !core.state.store.lock().thread(&id)?.queue_paused,
        "and its queue is not paused again"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// The user items thread `id` recorded with `text`.
fn user_items(core: &Core, id: &str, text: &str) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT COUNT(*) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='user' AND json_extract(body,'$.text')=?2",
        rusqlite::params![id, text],
        |row| row.get(0),
    )?)
}

/// A Send that finds the thread's delivery lock held, as by a turn's end
/// delivering the next message, leaves a delivery by its message's id,
/// waiting for the lock. The turn's end takes that same message, the oldest
/// queued, hands it to the session and lets the lock go before the session
/// records it. The Send's delivery then finds the message on its way and
/// leaves it: no error for the Send, nothing reported to the agent, and the
/// message's turn runs once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_whose_message_a_turns_end_took_first_leaves_it_on_its_way() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests, gate) = gated_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Its message taken by the turn's end")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    crate::agent::RELEASE_AFTER_FOR
        .lock()
        .insert(id.clone(), Duration::from_millis(50));
    let freed = core.state.agent.histories_freed();
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "First".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    until(
        "the first turn to end and its history to be released",
        || {
            Ok(core.state.store.lock().thread(&id)?.status == Status::Idle
                && core.state.agent.histories_freed() > freed)
        },
    )
    .await?;
    // The session reads its history back for the next message, and holds
    // there: it has taken the message but not yet recorded it.
    let (reached, reading) = oneshot::channel();
    let (release, held) = oneshot::channel();
    crate::agent::HISTORY_HOLDS
        .lock()
        .insert(id.clone(), (reached, held));
    let message = core
        .state
        .store
        .lock()
        .enqueue(&id, "Second".into(), Vec::new(), Vec::new())?;
    let epochs = core.state.agent.epochs(&id);
    // The turn's end delivers the oldest message.
    let turns_end = crate::queue::advance(&core, &id, None, Delivery::Queue, epochs);
    timeout(Duration::from_secs(10), reading).await??;
    timeout(Duration::from_secs(10), turns_end).await???;
    assert_eq!(
        core.state
            .store
            .lock()
            .queued_message(&id, &message.id)?
            .state,
        QueueState::Sending,
        "the session took the message and has not recorded it"
    );
    // The Send's own delivery, by the message's id, gets the lock now.
    let sends = crate::queue::advance(&core, &id, Some(message.id.clone()), Delivery::Now, epochs);
    timeout(Duration::from_secs(10), sends)
        .await??
        .context("the Send's delivery finds its message on its way")?;
    assert_eq!(failure_reports(&core, &id)?, 0, "nothing told the agent");
    let _ = release.send(());
    gate.add_permits(16);
    until("the second turn to end", || {
        Ok(core.state.store.lock().thread(&id)?.status == Status::Idle
            && core.state.store.lock().queued(Some(&id))?.is_empty())
    })
    .await?;
    assert_eq!(requests.load(Ordering::SeqCst), 2, "one model call each");
    assert_eq!(user_items(&core, &id, "Second")?, 1, "delivered once");
    assert_eq!(failure_reports(&core, &id)?, 0);
    core.state.agent.shutdown();
    Ok(())
}

/// The other side of leaving a message on its way: the delivery that took
/// it fails to start its turn. It puts the message back in the queue, paused
/// as any failed start leaves it, before it lets the lock go, so nothing is
/// left sending. The Send's delivery by id, waiting for the lock, finds it
/// queued, and the failed start's kill refuses that delivery's turn, as it
/// would have before; nothing is reported to the agent. The user's next
/// send of the message delivers it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_whose_turn_failed_to_start_goes_back_to_the_queue() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = completes_first_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Its message's first turn could not start")?;
    let message = store.enqueue(&id, "Second".into(), Vec::new(), Vec::new())?;
    // A window the model does not offer: no session starts.
    let mut thread = store.thread(&id)?;
    thread.context_window = Some(1);
    store.save_thread(&thread)?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let epochs = core.state.agent.epochs(&id);
    let turns_end = crate::queue::advance(&core, &id, None, Delivery::Queue, epochs);
    timeout(Duration::from_secs(10), turns_end).await???;
    let back = |core: &Core| -> Result<()> {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_eq!(
            store.queued_message(&id, &message.id)?.state,
            QueueState::Queued,
            "back in the queue, not left sending"
        );
        assert!(thread.queue_paused, "paused, as a failed start leaves it");
        assert!(!thread.status.busy(), "{:?}", thread.status);
        Ok(())
    };
    back(&core)?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.context_window = None;
        store.save_thread(&thread)?;
    }
    // The Send's own delivery, by the message's id, gets the lock now.
    let sends = crate::queue::advance(&core, &id, Some(message.id.clone()), Delivery::Now, epochs);
    timeout(Duration::from_secs(10), sends).await???;
    back(&core)?;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(failure_reports(&core, &id)?, 0, "nothing told the agent");
    // The user sends it again.
    timeout(
        Duration::from_secs(10),
        dispatch(
            &core,
            Actor::User,
            Action::SendQueued {
                id: id.clone(),
                request: message.id.clone(),
                delivery: Delivery::Now,
                prompt: None,
                attachments: None,
            },
        ),
    )
    .await??;
    until("the message's turn to end", || {
        Ok(core.state.store.lock().thread(&id)?.status == Status::Idle
            && core.state.store.lock().queued(Some(&id))?.is_empty())
    })
    .await?;
    assert_eq!(requests.load(Ordering::SeqCst), 1, "its turn ran once");
    assert_eq!(user_items(&core, &id, "Second")?, 1, "delivered once");
    assert_eq!(failure_reports(&core, &id)?, 0);
    core.state.agent.shutdown();
    Ok(())
}

/// Hang guard only: names the test if a stop never returns. Correctness is
/// checked by the wait count, the failures list and the kill epoch, not by
/// time (`stop_during_the_held_read`).
const STOP_RETURNS: Duration = Duration::from_secs(6 * crate::agent::STOP_DEADLINE.as_secs());

/// Stops thread `id` with `action` while its session reads its history back,
/// held (`HISTORY_HOLDS`) until the test ends, `release` the hold's sender,
/// and checks what the stop did rather than how long it took: it stopped the
/// session rather than ending it unstopped at its own deadline (the kill
/// epoch, and Stop All's failures), it never polled for the input whose
/// history is being read (`STOP_WAIT_POLLS`), and the read it cancelled ends
/// (`release` closes: the read is held, so only a cancel ends it). A slow
/// machine fails it only where the stop misses its own deadline.
async fn stop_during_the_held_read(
    core: &Core,
    id: &str,
    action: Action,
    release: &mut oneshot::Sender<()>,
) -> Result<()> {
    let all = matches!(action, Action::StopAll { .. });
    let kills = core.state.agent.kill_epoch(id);
    let totals = timeout(STOP_RETURNS, dispatch(core, Actor::User, action))
        .await
        .context("the stop to return")??;
    if all {
        assert_eq!(totals["failures"], json!([]), "Stop All stopped it");
    }
    assert_eq!(
        core.state.agent.kill_epoch(id),
        kills,
        "the stop did not end the session unstopped"
    );
    assert_eq!(
        crate::agent::STOP_WAIT_POLLS.lock().get(id).copied(),
        None,
        "the stop cancelled the reload rather than waiting for it"
    );
    timeout(Duration::from_secs(10), release.closed())
        .await
        .context("the read the stop cancelled to end")?;
    Ok(())
}

async fn stop_during_a_reload(all: bool) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = completes_first_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Reloading its history, then stopped")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    crate::agent::RELEASE_AFTER_FOR
        .lock()
        .insert(id.clone(), Duration::from_millis(50));
    let freed = core.state.agent.histories_freed();
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "First".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered)
        .await
        .context("the first message's delivery to settle")???;
    until(
        "the first turn to end and its history to be released",
        || {
            Ok(core.state.store.lock().thread(&id)?.status == Status::Idle
                && core.state.agent.histories_freed() > freed)
        },
    )
    .await?;
    let (reached, reading) = oneshot::channel();
    let (mut release, held) = oneshot::channel();
    crate::agent::HISTORY_HOLDS
        .lock()
        .insert(id.clone(), (reached, held));
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Second".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), reading)
        .await
        .context("the reload to start")??;
    let action = if all {
        Action::StopAll {
            include_acting: false,
        }
    } else {
        Action::Stop { id: id.clone() }
    };
    stop_during_the_held_read(&core, &id, action, &mut release).await?;
    timeout(Duration::from_secs(10), delivered)
        .await
        .context("the second message's delivery to settle")???;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "the second turn never started"
    );
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(!thread.status.busy(), "stopped: {:?}", thread.status);
    assert!(thread.queue_paused, "the stop's pause");
    assert!(
        if all {
            thread.stopped_by_all
        } else {
            thread.stopped_by_user
        },
        "the stop's mark"
    );
    assert_eq!(
        store.queued(Some(&id))?.len(),
        1,
        "the message waits, unstarted"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A Stop on a thread the phone is creating, once it appears but before
/// its first message is handed over, applies to that message: the phone's
/// new thread and first message are one action, whose counts are read
/// before the thread exists. The message waits, and no turn starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_on_a_thread_the_phone_is_creating_holds_its_first_message() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    // A phone's thread starts in the default working folder.
    core.state.config.lock().default_workspace = root.path().display().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let (reached, release) = crate::action::action_pause::install(&id, "phone_created");
    let request = uuid::Uuid::new_v4().to_string();
    let args = json!({"id": id, "request": request, "prompt": "Do the work"});
    let creating = {
        let core = core.clone();
        tokio::spawn(
            async move { crate::remote_control::answer(&core, "create_thread", args).await },
        )
    };
    timeout(Duration::from_secs(10), reached)
        .await
        .context("the thread to appear")??;
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    let _ = release.send(());
    timeout(Duration::from_secs(10), creating)
        .await
        .context("the phone's create to return")???;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no turn starts");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(!thread.status.busy(), "stopped: {:?}", thread.status);
    assert!(
        thread.queue_paused && thread.stopped_by_user,
        "the Stop stands"
    );
    assert_eq!(store.queued(Some(&id))?.len(), 1, "the first message waits");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// Starts the phone's create of a thread with its first message, paused
/// once the thread exists and before its first message is delivered;
/// returns the thread's id, the request, the running create, and the
/// pause's release.
async fn phone_create_paused(
    core: &Core,
    root: &Path,
) -> Result<(
    String,
    String,
    tokio::task::JoinHandle<Result<Value>>,
    tokio::sync::oneshot::Sender<()>,
)> {
    // A phone's thread starts in the default working folder.
    core.state.config.lock().default_workspace = root.display().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    let (reached, release) = crate::action::action_pause::install(&id, "phone_created");
    let request = uuid::Uuid::new_v4().to_string();
    let args = json!({"id": id, "request": request, "prompt": "Do the work"});
    let creating = {
        let core = core.clone();
        tokio::spawn(
            async move { crate::remote_control::answer(&core, "create_thread", args).await },
        )
    };
    timeout(Duration::from_secs(10), reached)
        .await
        .context("the thread to appear")??;
    Ok((id, request, creating, release))
}

/// A Stop All while the phone creates a thread finds the thread holding its
/// first message, queued as the thread was created, and holds it: no turn
/// starts, the queue stays paused and marked, and the message waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_all_while_the_phone_creates_a_thread_holds_its_first_message() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, _, creating, release) = phone_create_paused(&core, root.path()).await?;
    dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: true,
        },
    )
    .await?;
    let _ = release.send(());
    timeout(Duration::from_secs(10), creating)
        .await
        .context("the phone's create to return")???;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no turn starts");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(!thread.status.busy(), "stopped: {:?}", thread.status);
    assert!(
        thread.queue_paused && thread.stopped_by_all,
        "Stop All holds the thread"
    );
    assert_eq!(store.queued(Some(&id))?.len(), 1, "the first message waits");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// The phone's retry of a create, after a Stop on the thread it created and
/// before its first message went, sends nothing that undoes the Stop: the
/// message stays queued behind the Stop's pause, from the retry and from
/// the original call alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_of_the_phones_create_after_a_stop_keeps_its_first_message_held() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, request, creating, release) = phone_create_paused(&core, root.path()).await?;
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    let retry = json!({"id": id, "request": request, "prompt": "Do the work"});
    crate::remote_control::answer(&core, "create_thread", retry).await?;
    let _ = release.send(());
    timeout(Duration::from_secs(10), creating)
        .await
        .context("the phone's create to return")???;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no turn starts");
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert!(
        thread.queue_paused && thread.stopped_by_user,
        "the Stop stands"
    );
    assert_eq!(store.queued(Some(&id))?.len(), 1, "the first message waits");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A way a turn starts.
#[derive(Clone, Copy, Debug)]
enum TurnStart {
    /// The user's message to an idle thread.
    Message,
    /// The user's steer to a delegating thread.
    Steer,
    /// A peer event's wake.
    PeerWake,
    /// A peer wake a drain held, at the drain's end.
    HeldWake,
    /// A message a drain held, at the restart (`sleep::start_held`).
    StartHeld,
    /// Build.
    Build,
    /// A persistent thread's queue at the restart (`sleep::resume_persistent`).
    PersistentResume,
    /// A persistent thread's reminder tick (`sleep::check_due`).
    ReminderTick,
    /// A sleeping thread's wake at its deadline (`sleep::check_due`).
    SleepWake,
    /// Another thread's request (`warp send`, kind request).
    DelegateRequest,
    /// River Pilot's own scheduled ask (a scheduled request with an id).
    Scheduled,
    /// Startup's recovery of an interrupted turn (`sleep::resume`).
    Recovery,
    /// The wake for an answer to the thread's question.
    AnswerWake,
}

/// Every way a turn starts, with Stop All committed just before the turn's
/// gate (`Agent::admit_turn`) takes the store's lock: the gate refuses it.
/// Nothing reaches the model, and the thread stays paused and marked as Stop
/// All's, for Resume All.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_at_any_turns_gate_keeps_the_turn_from_starting() -> Result<()> {
    for start in [
        TurnStart::Message,
        TurnStart::Steer,
        TurnStart::PeerWake,
        TurnStart::HeldWake,
        TurnStart::StartHeld,
        TurnStart::Build,
        TurnStart::PersistentResume,
        TurnStart::ReminderTick,
        TurnStart::SleepWake,
        TurnStart::DelegateRequest,
        TurnStart::Scheduled,
        TurnStart::Recovery,
        TurnStart::AnswerWake,
    ] {
        stop_all_at_the_gate(start)
            .await
            .with_context(|| format!("{start:?}"))?;
    }
    Ok(())
}

/// Starts Stop All on its own thread and waits until it has committed on
/// thread `id`: paused it and marked it as Stop All's, which happen first,
/// under the store's lock. Its stops of busy threads may then wait on what
/// the hook's caller holds, so the hook does not wait for them; the returned
/// slot keeps the Stop All to join afterwards.
type StopAllSlot = Arc<std::sync::Mutex<Option<std::thread::JoinHandle<Result<Value>>>>>;

fn stop_all_now(core: &Core, id: &str) -> (Box<dyn FnOnce() + Send>, StopAllSlot) {
    let slot: StopAllSlot = Arc::default();
    let (core, id, kept) = (core.clone(), id.to_owned(), slot.clone());
    let runtime = tokio::runtime::Handle::current();
    let hook = Box::new(move || {
        let stopping = core.clone();
        let handle = std::thread::spawn(move || {
            runtime.block_on(dispatch(
                &stopping,
                Actor::User,
                Action::StopAll {
                    include_acting: false,
                },
            ))
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let thread = core.state.store.lock().thread(&id).expect("the thread");
            if thread.queue_paused && thread.stopped_by_all {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Stop All committed on the thread"
            );
            std::thread::yield_now();
        }
        *kept.lock().unwrap() = Some(handle);
    });
    (hook, slot)
}

async fn stop_all_at_the_gate(start: TurnStart) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, &format!("{start:?}, then Stop All"))?;
    let sender = create(&mut store, "Sender")?;
    let persistent = Some(crate::model::Persistence {
        tick_secs: 600,
        failures: 0,
        last_failure: None,
    });
    match start {
        TurnStart::PersistentResume => {
            store.set_persistent(&id, persistent.clone())?;
            store.enqueue(&id, "Do work".into(), Vec::new(), Vec::new())?;
        }
        TurnStart::Recovery => running(&mut store, &id)?,
        TurnStart::PeerWake | TurnStart::HeldWake => {
            store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        }
        _ => {}
    }
    drop(store);
    let mut core = core_with_model(root.path(), &model.url)?;
    let question = match start {
        TurnStart::AnswerWake => Some(ask(&mut core.state.store.lock(), &id)?),
        _ => None,
    };
    let plan = match start {
        TurnStart::Build | TurnStart::SleepWake => {
            let plan = core.state.store.lock().create_plan(
                &id,
                json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
                    {"id":"work","content":"Do work","status":"in_progress"}
                ]}),
            )?;
            Some((
                plan["id"].as_str().context("the plan id")?.to_owned(),
                plan["revision"].as_u64().context("the plan revision")?,
            ))
        }
        _ => None,
    };
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        match start {
            TurnStart::Steer => thread.status = Status::Delegating,
            TurnStart::ReminderTick => {
                thread.persistent = persistent;
                thread.reminder = Some(crate::model::ThreadReminder {
                    until: "2000-01-01T00:00:00Z".into(),
                    text: "Check in".into(),
                });
            }
            _ => {}
        }
        store.save_thread(&thread)?;
    }
    if matches!(start, TurnStart::SleepWake) {
        // Asleep with its deadline passed.
        let mut store = core.state.store.lock();
        store.sleep_thread(&id, "2999-01-01T00:00:00Z", "Carry on", false)?;
        let mut thread = store.thread(&id)?;
        if let Some(sleep) = thread.sleep.as_mut() {
            sleep.until = "2000-01-01T00:00:00Z".into();
        }
        store.save_thread(&thread)?;
    }
    let gate = match start {
        TurnStart::PeerWake | TurnStart::HeldWake | TurnStart::AnswerWake => "wake",
        _ => "send",
    };
    let stopping;
    let send = |delivery| Action::Send {
        id: id.clone(),
        request: None,
        prompt: "Do work".into(),
        skills: Vec::new(),
        attachments: Vec::new(),
        delivery,
        page: None,
    };
    match start {
        TurnStart::HeldWake => {
            let drain = crate::agent::drain(&core);
            core.state.agent.wake_peer(&core, &id)?;
            let (hook, slot) = stop_all_now(&core, &id);
            crate::agent::gate_hook::install(&id, gate, hook);
            stopping = Some(slot);
            drop(drain);
        }
        TurnStart::StartHeld => {
            let drain = crate::agent::drain(&core);
            let held = send_now(&core, &id)?;
            core.state.agent.shutdown();
            held.await??;
            drop(drain);
            core = reopen(core, root.path(), &model.url).await?;
            let (hook, slot) = stop_all_now(&core, &id);
            crate::agent::gate_hook::install(&id, gate, hook);
            stopping = Some(slot);
            crate::sleep::start_held(&core)?;
        }
        _ => {
            let (hook, slot) = stop_all_now(&core, &id);
            crate::agent::gate_hook::install(&id, gate, hook);
            stopping = Some(slot);
            match start {
                TurnStart::Message => {
                    dispatch(&core, Actor::User, send(Delivery::Queue)).await?;
                }
                TurnStart::Steer => {
                    dispatch(&core, Actor::User, send(Delivery::Steer)).await?;
                }
                TurnStart::PeerWake => core.state.agent.wake_peer(&core, &id)?,
                TurnStart::Build => {
                    let (plan, revision) = plan.context("a plan")?;
                    let _ = crate::workflow::execute(
                        &core,
                        &id,
                        "build_plan",
                        json!({"id": plan, "revision": revision}),
                        false,
                    )
                    .await;
                }
                TurnStart::PersistentResume => crate::sleep::resume_persistent(&core)?,
                TurnStart::ReminderTick | TurnStart::SleepWake => crate::sleep::check_due(&core),
                TurnStart::DelegateRequest => {
                    crate::warps::execute(
                        &core,
                        &sender,
                        json!({"op":"send","thread": id,"text":"Do work","kind":"request"}),
                    )
                    .await?;
                }
                TurnStart::Scheduled => {
                    crate::queue::submit(
                        &core,
                        &id,
                        "Check in".into(),
                        Vec::new(),
                        Vec::new(),
                        Delivery::Queue,
                        RequestOrigin::Scheduled {
                            notice: crate::message::Notice::Reminder {
                                text: "Check in".into(),
                            },
                            request: Some(Uuid::new_v4().to_string()),
                        },
                        core.state.agent.epochs(&id),
                    )?;
                }
                TurnStart::Recovery => {
                    crate::sleep::resume(&core, &id, core.state.agent.epochs(&id))?;
                }
                TurnStart::AnswerWake => {
                    let (question, answers) = question.context("a question")?;
                    crate::workflow::execute(
                        &core,
                        &id,
                        "answer_question",
                        json!({"id": question, "answers": answers}),
                        false,
                    )
                    .await?;
                }
                TurnStart::HeldWake | TurnStart::StartHeld => unreachable!(),
            }
        }
    }
    // Wait for the spawned turn path (e.g. `sleep::check_due` -> `queue::advance`)
    // to reach its gate and finish committing Stop All under slow Windows NTFS
    // I/O, join Stop All, then settle for 500ms before asserting nothing reached
    // the model and Stop All's marks still hold.
    let gate_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let stop_all = loop {
        if let Some(handle) = stopping
            .as_ref()
            .and_then(|slot| slot.lock().unwrap().take())
        {
            break handle;
        }
        if tokio::time::Instant::now() >= gate_deadline {
            anyhow::bail!("the turn reached its gate");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    tokio::task::spawn_blocking(move || stop_all.join())
        .await?
        .map_err(|_| anyhow::anyhow!("Stop All's thread panicked"))??;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = requests.load(Ordering::SeqCst);
    let thread = core.state.store.lock().thread(&id)?;
    core.state.agent.shutdown();
    anyhow::ensure!(started == 0, "{started} requests reached the model");
    anyhow::ensure!(thread.queue_paused, "Stop All's pause was undone");
    anyhow::ensure!(thread.stopped_by_all, "Stop All's mark was undone");
    Ok(())
}

/// Sends thread `id` a message to start now, as the user does.
fn send_now(core: &Core, id: &str) -> Result<tokio::task::JoinHandle<Result<()>>> {
    send(core, id)
}

/// A user's action that can release a held or queued delivery.
#[derive(Clone, Copy, Debug)]
enum Entry {
    Send,
    SendNow,
    FinishEditing,
    DeleteQueued,
    Resume,
    ResumeAfterStopAll,
    ResumeAll,
    Answer,
    Dismiss,
    Build,
    Wake,
    /// Not the user's: startup resuming an idle persistent thread with
    /// nothing queued (its restart notice), with Stop All committed just
    /// after startup read its counts.
    PersistentAtStartup,
}

/// Every user action that can release a held or queued delivery, with a
/// Stop committed on its thread just after the action read the thread's
/// Stop count (its `sampled` pause point): the Stop wins. Nothing reaches
/// the model, through the end of the drain that holds each delivery, and
/// the thread stays paused. Each case would start a turn without the Stop.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_after_any_user_action_cancels_what_the_action_releases() -> Result<()> {
    for entry in [
        Entry::Send,
        Entry::SendNow,
        Entry::FinishEditing,
        Entry::DeleteQueued,
        Entry::Resume,
        Entry::ResumeAfterStopAll,
        Entry::ResumeAll,
        Entry::Answer,
        Entry::Dismiss,
        Entry::Build,
        Entry::Wake,
        Entry::PersistentAtStartup,
    ] {
        stop_after_the_user_acted(entry)
            .await
            .with_context(|| format!("{entry:?}"))?;
    }
    Ok(())
}

async fn stop_after_the_user_acted(entry: Entry) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, &format!("{entry:?}, then Stop"))?;
    let question = match entry {
        Entry::Answer | Entry::Dismiss => Some(ask(&mut store, &id)?),
        _ => None,
    };
    let plan = match entry {
        Entry::Build | Entry::Wake => {
            let plan = store.create_plan(
                &id,
                json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
                    {"id":"work","content":"Do work","status":"in_progress"}
                ]}),
            )?;
            Some((
                plan["id"].as_str().context("the plan id")?.to_owned(),
                plan["revision"].as_u64().context("the plan revision")?,
            ))
        }
        _ => None,
    };
    if matches!(entry, Entry::Wake) {
        store.sleep_thread(&id, "2999-01-01T00:00:00Z", "Carry on", false)?;
    }
    if matches!(entry, Entry::Resume) {
        // Mid-turn: opening the store again marks it interrupted, the shape
        // Resume recovers.
        running(&mut store, &id)?;
    }
    if matches!(entry, Entry::PersistentAtStartup) {
        store.set_persistent(
            &id,
            Some(crate::model::Persistence {
                tick_secs: 600,
                failures: 0,
                last_failure: None,
            }),
        )?;
    }
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    // What the action releases waits for the end of a drain, as it would
    // for a busy thread; the messages it works on wait, held, in the queue.
    let drain = crate::agent::drain(&core);
    let mut held = Vec::new();
    if matches!(
        entry,
        Entry::SendNow
            | Entry::FinishEditing
            | Entry::DeleteQueued
            | Entry::ResumeAfterStopAll
            | Entry::ResumeAll
            | Entry::Dismiss
    ) {
        held.push(send(&core, &id)?);
    }
    if matches!(entry, Entry::DeleteQueued) {
        held.push(send(&core, &id)?);
    }
    let queued = core.state.store.lock().queued(Some(&id))?;
    if matches!(entry, Entry::ResumeAfterStopAll | Entry::ResumeAll) {
        dispatch(
            &core,
            Actor::User,
            Action::StopAll {
                include_acting: false,
            },
        )
        .await?;
    }
    if matches!(entry, Entry::FinishEditing) {
        let request = queued[0].id.clone();
        dispatch(
            &core,
            Actor::User,
            Action::EditQueued {
                id: id.clone(),
                request,
                prompt: None,
                attachments: None,
                editing: true,
            },
        )
        .await?;
    }
    if matches!(entry, Entry::PersistentAtStartup) {
        let stop_all = {
            let core = core.clone();
            let runtime = tokio::runtime::Handle::current();
            move || {
                std::thread::spawn(move || {
                    runtime.block_on(dispatch(
                        &core,
                        Actor::User,
                        Action::StopAll {
                            include_acting: false,
                        },
                    ))
                })
                .join()
                .expect("Stop All's thread")
                .expect("Stop All");
            }
        };
        crate::sleep::AFTER_PERSISTENT_COUNTS
            .with(|hook| *hook.borrow_mut() = Some(Box::new(stop_all)));
        crate::sleep::resume_persistent(&core)?;
        return settled(&core, &id, &requests, drain, held).await;
    }
    let (reached, release) = crate::action::action_pause::install(&id, "sampled");
    let acting = {
        let (core, id) = (core.clone(), id.clone());
        let request = queued.first().map(|message| message.id.clone());
        let last = queued.last().map(|message| message.id.clone());
        let question = question.clone();
        let plan = plan.clone();
        tokio::spawn(async move {
            let act = |action| dispatch(&core, Actor::User, action);
            let run = |operation: &'static str, input: Value| {
                crate::workflow::execute(&core, &id, operation, input, false)
            };
            match entry {
                Entry::Send => {
                    act(Action::Send {
                        id: id.clone(),
                        request: None,
                        prompt: "Do more work".into(),
                        skills: Vec::new(),
                        attachments: Vec::new(),
                        delivery: Delivery::Queue,
                        page: None,
                    })
                    .await
                }
                Entry::SendNow => {
                    act(Action::SendQueued {
                        id: id.clone(),
                        request: request.context("a queued message")?,
                        delivery: Delivery::Now,
                        prompt: None,
                        attachments: None,
                    })
                    .await
                }
                Entry::FinishEditing => {
                    act(Action::EditQueued {
                        id: id.clone(),
                        request: request.context("a queued message")?,
                        prompt: None,
                        attachments: None,
                        editing: false,
                    })
                    .await
                }
                Entry::DeleteQueued => {
                    act(Action::DeleteQueued {
                        id: id.clone(),
                        request: last.context("a second queued message")?,
                    })
                    .await
                }
                Entry::Resume | Entry::ResumeAfterStopAll => {
                    act(Action::Resume {
                        id: id.clone(),
                        request: Uuid::new_v4().to_string(),
                    })
                    .await
                }
                Entry::ResumeAll => act(Action::ResumeAll).await,
                Entry::Answer => {
                    let (question, answers) = question.context("a question")?;
                    run(
                        "answer_question",
                        json!({"id": question, "answers": answers}),
                    )
                    .await
                }
                Entry::Dismiss => {
                    let (question, _) = question.context("a question")?;
                    run("dismiss_question", json!({"id": question})).await
                }
                Entry::Build => {
                    let (plan, revision) = plan.context("a plan")?;
                    run("build_plan", json!({"id": plan, "revision": revision})).await
                }
                Entry::Wake => run("wake_thread", json!({})).await,
                Entry::PersistentAtStartup => unreachable!("startup is not dispatched"),
            }
        })
    };
    reached.await?;
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    let _ = release.send(());
    // The action may refuse outright (Build does, for a thread just stopped);
    // either way it must start nothing.
    let _ = acting.await?;
    settled(&core, &id, &requests, drain, held).await
}

/// Ends the case's drain and checks that nothing reached the model and the
/// Stop's pause stands.
async fn settled(
    core: &Core,
    id: &str,
    requests: &AtomicUsize,
    drain: crate::agent::Drain,
    held: Vec<tokio::task::JoinHandle<Result<()>>>,
) -> Result<()> {
    drop(drain);
    for held in held {
        held.await??;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = requests.load(Ordering::SeqCst);
    let paused = core.state.store.lock().thread(id)?.queue_paused;
    core.state.agent.shutdown();
    anyhow::ensure!(
        started == 0,
        "{started} requests reached the model after the Stop"
    );
    anyhow::ensure!(paused, "the Stop's pause was undone");
    Ok(())
}

/// A persistent thread whose message a drain held gets it after the
/// restart too, through its own restart path.
#[tokio::test]
async fn a_persistent_threads_held_message_starts_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Persistent, sent during a drain")?;
    store.set_persistent(
        &id,
        Some(crate::model::Persistence {
            tick_secs: 60,
            failures: 0,
            last_failure: None,
        }),
    )?;
    drop(store);
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    core.state.agent.shutdown();
    held.await??;
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    until(
        "the held message to reach the model after the restart",
        || Ok(requests.load(Ordering::SeqCst) > 0),
    )
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

/// A peer wake admitted just before a drain, of a thread that is not yet
/// Running (here Delegating), counts as a running turn in the status heal
/// reads after the drain, so heal holds the upgrade for it.
#[tokio::test]
async fn a_turn_admitted_before_a_drain_counts_in_the_status_heal_reads_after_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Delegating recipient")?;
        let sender = create(&mut store, "Sender")?;
        let mut thread = store.thread(&id)?;
        thread.status = Status::Delegating;
        store.save_thread(&thread)?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        id
    };
    let seen = Arc::new(AtomicUsize::new(usize::MAX));
    let held = Arc::new(std::sync::Mutex::new(None));
    crate::agent::AFTER_PEER_SESSION.with(|hook| {
        let (core, seen, held) = (core.clone(), seen.clone(), held.clone());
        hook.borrow_mut().replace(Box::new(move || {
            *held.lock().unwrap() = Some(crate::agent::drain(&core));
            let turns = crate::agent::running_turns(&core).expect("counting turns");
            seen.store(turns, Ordering::SeqCst);
        }));
    });
    core.state.agent.wake_peer(&core, &id)?;
    assert_eq!(
        seen.load(Ordering::SeqCst),
        1,
        "the admitted wake counts before it marks its thread Running"
    );
    until("the admitted turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert_eq!(crate::agent::running_turns(&core)?, 1);
    core.state.agent.shutdown();
    Ok(())
}
/// A message a drain held does not hold the upgrade: its thread is idle.
#[tokio::test]
async fn a_message_a_drain_held_does_not_hold_the_upgrade() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Held")?;
    drop(store);
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    assert_eq!(crate::agent::running_turns(&core)?, 0);
    let _drain = crate::agent::drain(&core);
    let _held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    assert_eq!(crate::agent::running_turns(&core)?, 0);
    core.state.agent.shutdown();
    Ok(())
}

/// Two drains held at once, as by two heals: the daemon drains until the
/// last is released.
#[tokio::test]
async fn overlapping_drains_hold_until_the_last_is_released() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let first = crate::agent::drain(&core);
    let second = crate::agent::drain(&core);
    drop(first);
    assert!(core.state.agent.draining(), "the second drain still holds");
    drop(second);
    assert!(!core.state.agent.draining());
    core.state.agent.shutdown();
    Ok(())
}
/// A message sent after a Stop during a drain undoes the Stop's pause, as
/// any send does, so the drain's end delivers.
#[tokio::test]
async fn a_message_sent_after_a_stop_during_a_drain_is_delivered_when_it_ends() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Stopped, then sent again, during a drain")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let first = send(&core, &id)?;
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    let second = send(&core, &id)?;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    drop(drain);
    first.await??;
    second.await??;
    until("a held message to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(!core.state.store.lock().thread(&id)?.stopped_by_user);
    core.state.agent.shutdown();
    Ok(())
}

/// Overlapping admissions of one thread's turn each count: the first handed
/// over leaves the other counted until it is handed over too.
#[tokio::test]
async fn overlapping_admissions_of_one_thread_count_until_the_last_is_handed_over() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Admitted twice")?;
    drop(store);
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let thread = core.state.store.lock().thread(&id)?;
    let agent = &core.state.agent;
    let first = agent
        .session(&core, &thread, None)?
        .context("first admission")?;
    let second = agent
        .session(&core, &thread, None)?
        .context("second admission")?;
    assert_eq!(
        first.session(),
        second.session(),
        "the second reuses the session"
    );
    assert_eq!(crate::agent::running_turns(&core)?, 1);
    agent.end_admission(&id);
    assert_eq!(
        crate::agent::running_turns(&core)?,
        1,
        "the other admission still counts"
    );
    agent.end_admission(&id);
    assert_eq!(crate::agent::running_turns(&core)?, 0);
    agent.shutdown();
    Ok(())
}
/// A peer wake a drain held starts nothing and marks nothing: its events
/// stay pending, the thread idle, the upgrade unheld; the drain's end wakes
/// it.
#[tokio::test]
async fn a_peer_wake_a_drain_held_waits_for_the_drains_end() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Woken during a drain")?;
        let sender = create(&mut store, "Sender")?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        id
    };
    let drain = crate::agent::drain(&core);
    core.state.agent.wake_peer(&core, &id)?;
    assert!(!core.state.agent.has_session(&id));
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Idle);
    assert!(core.state.store.lock().has_pending_peers(&id)?);
    assert_eq!(crate::agent::running_turns(&core)?, 0);
    drop(drain);
    assert_eq!(
        turns_started(&requests, "the held wake to reach the model").await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A peer event whose wake a drain held starts exactly one turn after the
/// restart.
#[tokio::test]
async fn a_peer_event_a_drain_held_starts_exactly_one_turn_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Woken during a drain")?;
        let sender = create(&mut store, "Sender")?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
        id
    };
    let drain = crate::agent::drain(&core);
    core.state.agent.wake_peer(&core, &id)?;
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Idle);
    core.state.agent.shutdown();
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert_eq!(
        turns_started(
            &requests,
            "the held wake to reach the model after the restart"
        )
        .await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// The restart wakes an idle thread for its pending peer events only where
/// a wake would have started a turn when they arrived: a Stopped thread, a
/// held one and a finished one keep theirs, so a restart starts no wave of
/// turns.
#[tokio::test]
async fn a_restart_starts_no_turn_for_events_that_would_not_wake_their_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ids = {
        let mut store = Store::open(root.path())?;
        let sender = create(&mut store, "Sender")?;
        let mut ids = Vec::new();
        for (title, change) in [("Stopped", 0), ("Held", 1), ("Finished", 2)] {
            let id = create(&mut store, title)?;
            store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
            let mut thread = store.thread(&id)?;
            match change {
                0 => {
                    thread.queue_paused = true;
                    thread.stopped_by_user = true;
                }
                1 => thread.hold = "Held for review".into(),
                _ => {
                    thread.parent = Some(sender.clone());
                    thread.delegation = Some(crate::model::Delegation::Finished);
                }
            }
            store.save_thread(&thread)?;
            ids.push(id);
        }
        ids
    };
    let (model, requests) = hanging_model()?;
    let core = launch(root.path(), &model.url)?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no turn starts");
    for id in &ids {
        let store = core.state.store.lock();
        assert_eq!(store.thread(id)?.status, Status::Idle);
        assert!(store.has_pending_peers(id)?, "its events wait");
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Reads a full HTTP/1.1 request (headers plus any `Content-Length` body) so
/// closing the socket after writing the response never leaves unread request
/// bytes in the receive buffer (which triggers TCP RST on Windows Winsock).
async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut request = Vec::new();
    let mut buf = [0u8; 8192];
    let head = loop {
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => request.extend_from_slice(&buf[..n]),
        }
    };
    let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while request.len() < head + length {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => request.extend_from_slice(&buf[..n]),
        }
    }
    Some(request)
}

/// A model server whose first `responses` request completes a turn with a
/// final answer and whose later ones hang, counting them all.
fn completes_first_model() -> Result<(ModelServer, Arc<AtomicUsize>)> {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let model = ModelServer::start("completes-first-model", move |mut stream| {
        let counted = counted.clone();
        async move {
            let Some(request) = read_http_request(&mut stream).await else {
                return;
            };
            if !request.starts_with(b"POST /v1/responses ") {
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                    .await;
                let _ = stream.shutdown().await;
                return;
            }
            if counted.fetch_add(1, Ordering::SeqCst) > 0 {
                std::future::pending::<()>().await;
            }
            let output = json!({"type":"message","id":"answer","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Done."}]});
            let events = [
                json!({"type":"response.created","response":{"id":"r1"}}),
                json!({"type":"response.output_item.done","output_index":0,"item":output}),
                json!({"type":"response.completed","response":{"id":"r1","usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12}}}),
            ];
            let sse = events
                .into_iter()
                .map(|event| {
                    format!(
                        "event: {}\ndata: {event}\n\n",
                        event["type"].as_str().unwrap()
                    )
                })
                .collect::<String>();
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

/// As `completes_first_model`, but each later request waits for a permit
/// the test adds to the returned gate, then completes its turn the same way.
fn gated_model() -> Result<(ModelServer, Arc<AtomicUsize>, Arc<tokio::sync::Semaphore>)> {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let opened = gate.clone();
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let model = ModelServer::start("gated-model", move |mut stream| {
        let counted = counted.clone();
        let opened = opened.clone();
        async move {
            let Some(request) = read_http_request(&mut stream).await else {
                return;
            };
            if !request.starts_with(b"POST /v1/responses ") {
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                    .await;
                let _ = stream.shutdown().await;
                return;
            }
            if counted.fetch_add(1, Ordering::SeqCst) > 0 {
                match opened.acquire().await {
                    Ok(permit) => permit.forget(),
                    Err(_) => return,
                }
            }
            let output = json!({"type":"message","id":"answer","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Done."}]});
            let events = [
                json!({"type":"response.created","response":{"id":"r1"}}),
                json!({"type":"response.output_item.done","output_index":0,"item":output}),
                json!({"type":"response.completed","response":{"id":"r1","usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12}}}),
            ];
            let sse = events
                .into_iter()
                .map(|event| {
                    format!(
                        "event: {}\ndata: {event}\n\n",
                        event["type"].as_str().unwrap()
                    )
                })
                .collect::<String>();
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
    Ok((model, requests, gate))
}
/// Two peer wakes of one Delegating thread overlap: the second hands its
/// turn over, which runs and ends, while the first is still admitted. A drain
/// then still counts the first, which holds the upgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_peer_wakes_each_hold_the_upgrade_until_handed_over() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = completes_first_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, sender) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Overlapping wakes")?;
        let sender = create(&mut store, "Sender")?;
        let mut thread = store.thread(&id)?;
        thread.status = Status::Delegating;
        store.save_thread(&thread)?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "First update")?;
        (id, sender)
    };
    let (admitted_tx, admitted_rx) = oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let first = {
        let (core, id) = (core.clone(), id.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            crate::agent::AFTER_PEER_SESSION.with(|hook| {
                hook.borrow_mut().replace(Box::new(move || {
                    let _ = admitted_tx.send(());
                    let _ = release_rx.recv();
                }));
            });
            core.state.agent.wake_peer(&core, &id)
        })
    };
    admitted_rx.await?;
    core.state.agent.wake_peer(&core, &id)?;
    until("the second wake's turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    until("the second wake's turn to end", || {
        Ok(!core.state.agent.is_busy(&id)
            && core.state.store.lock().thread(&id)?.status == Status::Idle)
    })
    .await?;
    core.state
        .store
        .lock()
        .post_peer(&id, &sender, None, PeerKind::Message, "Second update")?;
    let _drain = crate::agent::drain(&core);
    assert_eq!(
        crate::agent::running_turns(&core)?,
        1,
        "the first wake, admitted before the drain, still holds the upgrade"
    );
    release_tx.send(())?;
    first.await??;
    core.state.agent.shutdown();
    Ok(())
}
/// Two messages a drain held, the later deleted: the drain's end delivers
/// the earlier one.
#[tokio::test]
async fn a_deleted_held_message_leaves_the_earlier_one_to_deliver() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Two held, one deleted")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let first = send(&core, &id)?;
    let second = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 2)?;
    // Oldest first: the later message is the last.
    let later = core
        .state
        .store
        .lock()
        .queued(Some(&id))?
        .last()
        .context("the later message")?
        .id
        .clone();
    dispatch(
        &core,
        Actor::User,
        Action::DeleteQueued {
            id: id.clone(),
            request: later,
        },
    )
    .await?;
    drop(drain);
    first.await??;
    second.await??;
    assert_eq!(
        turns_started(&requests, "the earlier held message to reach the model").await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A message a drain held and the user deleted: the drain's end starts
/// nothing, and the thread stays idle.
#[tokio::test]
async fn a_held_message_deleted_during_the_drain_starts_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Held, then deleted")?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    let request = core.state.store.lock().queued(Some(&id))?[0].id.clone();
    dispatch(
        &core,
        Actor::User,
        Action::DeleteQueued {
            id: id.clone(),
            request,
        },
    )
    .await?;
    drop(drain);
    held.await??;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Idle);
    core.state.agent.shutdown();
    Ok(())
}

/// A user's message to a Delegating thread is a steer; one a drain held is
/// delivered as one when the drain ends, as it would have been.
#[tokio::test]
async fn a_delegating_threads_held_message_is_delivered_as_its_steer_when_the_drain_ends()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Delegating, sent to during a drain")?;
        let mut thread = store.thread(&id)?;
        thread.status = Status::Delegating;
        store.save_thread(&thread)?;
        id
    };
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Delegating
    );
    drop(drain);
    held.await??;
    until("the held steer to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

/// A persistent Delegating thread's reminder that comes due during a drain
/// is held like any steer: the thread is not marked Running while the
/// drain holds its delivery, so heal counts no running turn for it
/// (`agent::running_turns`), and the steer starts once the drain ends.
#[tokio::test]
async fn a_delegating_threads_reminder_due_during_a_drain_counts_no_running_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Delegating, reminded during a drain")?;
        let mut thread = store.thread(&id)?;
        thread.status = Status::Delegating;
        thread.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            last_failure: None,
        });
        thread.reminder = Some(crate::model::ThreadReminder {
            until: "2000-01-01T00:00:00.000Z".into(),
            text: "Check the children".into(),
        });
        store.save_thread(&thread)?;
        id
    };
    let drain = crate::agent::drain(&core);
    crate::sleep::check_due(&core);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the drain holds the steer"
    );
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Delegating,
        "not Running while the drain holds its delivery"
    );
    assert_eq!(
        crate::agent::running_turns(&core)?,
        0,
        "heal counts no running turn"
    );
    drop(drain);
    until("the held reminder to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    until("the thread to run the reminder's turn", || {
        Ok(core.state.store.lock().thread(&id)?.status == Status::Running)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

/// One thread whose held work cannot start at the restart (here a legacy
/// ssh thread with a peer event waiting, whose session refuses to start)
/// leaves every other thread's held work to start: its failure is reported
/// to it, and startup goes on.
#[tokio::test]
async fn a_thread_that_cannot_start_its_held_work_leaves_the_others_to_start() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, stuck, healthy) = {
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let mut store = core.state.store.lock();
        let stuck = create(&mut store, "A context window the model no longer offers")?;
        let sender = create(&mut store, "Sender")?;
        let mut thread = store.thread(&stuck)?;
        // A session cannot start until the user changes it.
        thread.context_window = Some(1);
        store.save_thread(&thread)?;
        store.post_peer(&stuck, &sender, None, PeerKind::Message, "Update")?;
        let healthy = create(&mut store, "Healthy, a peer event waiting")?;
        store.post_peer(&healthy, &sender, None, PeerKind::Message, "Update")?;
        drop(store);
        (core, stuck, healthy)
    };
    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    until("the healthy thread's wake to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(core.state.agent.has_session(&healthy));
    assert!(!core.state.agent.has_session(&stuck));
    core.state.agent.shutdown();
    Ok(())
}

/// Two messages and then a steer a drain held, the steer opened to edit
/// again, across a restart: startup delivers the first message, and when
/// its turn ends the queue's next delivery, an automatic one, sends the
/// second without the steer the user is still editing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_automatic_delivery_sends_a_steer_being_edited() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id, steer) = {
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let id = {
            let mut store = core.state.store.lock();
            create(&mut store, "Two messages and a steer, sent during a drain")?
        };
        let drain = crate::agent::drain(&core);
        let first = send(&core, &id)?;
        let second = send(&core, &id)?;
        let (steer, steering) = crate::queue::submit(
            &core,
            &id,
            "An unfinished draft, not ready to send".into(),
            Vec::new(),
            Vec::new(),
            Delivery::Steer,
            RequestOrigin::Send {
                request: None,
                from: None,
            },
            core.state.agent.epochs(&id),
        )?;
        dispatch(
            &core,
            Actor::User,
            Action::EditQueued {
                id: id.clone(),
                request: steer.clone(),
                prompt: None,
                attachments: None,
                editing: true,
            },
        )
        .await?;
        core.state.agent.shutdown();
        drop(drain);
        for handle in [first, second, steering] {
            timeout(Duration::from_secs(10), handle).await???;
        }
        (core, id, steer)
    };
    let (model, requests) = completes_first_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    // The first turn completes; the second message's turn reaches the model
    // and hangs there.
    until("the second message's turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) >= 2)
    })
    .await?;
    // That delivery holds this lock through its whole steer loop.
    let delivered = timeout(Duration::from_secs(10), core.state.agent.lock_delivery(&id)).await??;
    let (queued, sent, waiting) = {
        let store = core.state.store.lock();
        let queued = store
            .queued_message(&id, &steer)
            .ok()
            .map(|message| message.state);
        let sent: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND id=?2)",
            rusqlite::params![id, steer],
            |row| row.get(0),
        )?;
        let waiting = store
            .queued(Some(&id))?
            .into_iter()
            .filter(|message| message.id != steer)
            .count();
        (queued, sent, waiting)
    };
    drop(delivered);
    core.state.agent.shutdown();
    assert_eq!(
        queued,
        Some(QueueState::Editing),
        "the steer being edited is left to the user"
    );
    assert!(!sent, "and it was never sent");
    assert_eq!(waiting, 0, "both messages were delivered");
    Ok(())
}

/// Which deliveries carry along a steer the user opened to edit again: only
/// one the user made themself (`Actor::for_user`: at a window, a phone, or
/// a thread acting for them), by each such path. Every automatic one, and
/// one a parent or captain made, leaves it Editing and unsent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edited_steer_goes_only_with_the_users_own_delivery() -> Result<()> {
    let for_user = Actor::OnBehalf {
        agent: "chief".into(),
        authority: crate::delegation::Authority::ActsForUser,
    };
    let parent = Actor::OnBehalf {
        agent: "parent".into(),
        authority: crate::delegation::Authority::Parent,
    };
    for (who, actor, path, carried) in [
        ("the user", Actor::User, "send", true),
        ("the user", Actor::User, "steer", true),
        ("a phone", Actor::RemoteControl, "send", true),
        ("the user", Actor::User, "send queued", true),
        (
            "a thread acting for the user",
            for_user.clone(),
            "send queued",
            true,
        ),
        ("the user", Actor::User, "resume", true),
        ("the user", Actor::User, "resume after stop all", true),
        (
            "a thread acting for the user",
            for_user.clone(),
            "resume",
            true,
        ),
        ("a parent", parent.clone(), "resume", false),
        ("a parent", parent.clone(), "resume after stop all", false),
        ("the user", Actor::User, "finish editing", false),
        ("the user", Actor::User, "delete queued", false),
        ("a turn's end", Actor::User, "advance", false),
        ("a peer", Actor::User, "peer", false),
        ("River Pilot's scheduler", Actor::User, "scheduled", false),
    ] {
        edited_steer_by(actor, path, carried)
            .await
            .with_context(|| format!("{path} by {who}"))?;
    }
    Ok(())
}

async fn edited_steer_by(actor: Actor, path: &str, carried: bool) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = create(&mut core.state.store.lock(), path)?;
    let resume = path.starts_with("resume");
    if resume {
        let mut store = core.state.store.lock();
        running(&mut store, &id)?;
        if path == "resume" {
            store.mark_interrupted_for_recovery(&id)?;
        }
    }
    if path == "resume after stop all" {
        dispatch(
            &core,
            Actor::User,
            Action::StopAll {
                include_acting: true,
            },
        )
        .await?;
    }
    let primary = (!resume)
        .then(|| {
            let mut store = core.state.store.lock();
            let primary = store
                .enqueue_request(
                    &id,
                    "Primary work".into(),
                    Vec::new(),
                    Vec::new(),
                    Caller::User,
                    None,
                )
                .map(|(message, _)| message.id);
            // What deleting the first message leaves next, ahead of the
            // draft: a message being edited at the head holds the queue.
            if path == "delete queued" {
                store.enqueue_request(
                    &id,
                    "Next work".into(),
                    Vec::new(),
                    Vec::new(),
                    Caller::User,
                    None,
                )?;
            }
            primary
        })
        .transpose()?;
    let steer = {
        let mut store = core.state.store.lock();
        let (mut steer, _) = store.enqueue_request(
            &id,
            "An unfinished draft, not ready to send".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        steer.steer = true;
        store.save_queued(&steer)?;
        store.edit_queued(&id, &steer.id, None, None, true)?;
        steer.id
    };
    let epochs = core.state.agent.epochs(&id);
    // The thread's transcript as the action begins: the delivery writes an
    // item as it hands its message over, holding the delivery lock.
    let items = |core: &Core| -> Result<i64> {
        Ok(core.state.store.lock().conn.query_row(
            "SELECT COUNT(*) FROM items WHERE thread_id=?1",
            rusqlite::params![id],
            |row| row.get(0),
        )?)
    };
    let before = items(&core)?;
    let send = |delivery| Action::Send {
        id: id.clone(),
        request: None,
        prompt: "New work".into(),
        skills: Vec::new(),
        attachments: Vec::new(),
        delivery,
        page: None,
    };
    match path {
        "send" => {
            dispatch(&core, actor, send(Delivery::Now)).await?;
        }
        "steer" => {
            dispatch(&core, actor, send(Delivery::Steer)).await?;
        }
        "send queued" => {
            dispatch(
                &core,
                actor,
                Action::SendQueued {
                    id: id.clone(),
                    request: primary.clone().context("the primary message")?,
                    delivery: Delivery::Now,
                    prompt: None,
                    attachments: None,
                },
            )
            .await?;
        }
        "resume" | "resume after stop all" => {
            dispatch(
                &core,
                actor,
                Action::Resume {
                    id: id.clone(),
                    request: uuid::Uuid::new_v4().to_string(),
                },
            )
            .await?;
        }
        "finish editing" => {
            let primary = primary.clone().context("the primary message")?;
            core.state
                .store
                .lock()
                .edit_queued(&id, &primary, None, None, true)?;
            dispatch(
                &core,
                actor,
                Action::EditQueued {
                    id: id.clone(),
                    request: primary,
                    prompt: None,
                    attachments: None,
                    editing: false,
                },
            )
            .await?;
        }
        "delete queued" => {
            dispatch(
                &core,
                actor,
                Action::DeleteQueued {
                    id: id.clone(),
                    request: primary.clone().context("the primary message")?,
                },
            )
            .await?;
        }
        "advance" => {
            timeout(
                Duration::from_secs(10),
                crate::queue::advance(&core, &id, None, Delivery::Queue, epochs),
            )
            .await???;
        }
        "peer" | "scheduled" => {
            let origin = if path == "scheduled" {
                RequestOrigin::Scheduled {
                    notice: crate::message::Notice::Reminder {
                        text: "Reminder".into(),
                    },
                    request: Some(uuid::Uuid::new_v4().to_string()),
                }
            } else {
                RequestOrigin::Send {
                    request: None,
                    from: Some(create(&mut core.state.store.lock(), "Peer")?),
                }
            };
            let (_, delivered) = crate::queue::submit(
                &core,
                &id,
                "New work".into(),
                Vec::new(),
                Vec::new(),
                Delivery::Steer,
                origin,
                epochs,
            )?;
            timeout(Duration::from_secs(10), delivered).await???;
        }
        _ => anyhow::bail!("no such path"),
    }
    // Once the delivery has handed its message over (its item is written,
    // inside the delivery lock) and its turn reached the model, taking the
    // lock waits for the rest of its steer loop.
    until("the delivery to hand its message over", || {
        Ok(items(&core)? > before && requests.load(Ordering::SeqCst) >= 1)
    })
    .await?;
    let delivered = timeout(Duration::from_secs(10), core.state.agent.lock_delivery(&id)).await??;
    let observe = |core: &Core| -> Result<(Option<QueueState>, bool)> {
        let store = core.state.store.lock();
        let queued = store
            .queued_message(&id, &steer)
            .ok()
            .map(|message| message.state);
        let sent: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND id=?2)",
            rusqlite::params![id, steer],
            |row| row.get(0),
        )?;
        Ok((queued, sent))
    };
    let (queued, sent) = observe(&core)?;
    drop(delivered);
    if carried {
        // A steer the loop claimed is no longer being edited by then; it
        // leaves the queue, and its item is written, as the session takes
        // it.
        anyhow::ensure!(
            queued != Some(QueueState::Editing),
            "the user's own delivery carries the steer: {queued:?}"
        );
        until("the carried steer to reach the transcript", || {
            let (queued, sent) = observe(&core)?;
            Ok(queued.is_none() && sent)
        })
        .await?;
        core.state.agent.shutdown();
    } else {
        core.state.agent.shutdown();
        anyhow::ensure!(
            queued == Some(QueueState::Editing) && !sent,
            "the steer is left to the user: {queued:?}, sent {sent}"
        );
    }
    Ok(())
}

/// Build refuses while anything waits in the queue, a steer being edited
/// included, so it never has one to carry.
#[tokio::test]
async fn build_refuses_while_a_steer_is_being_edited() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = create(&mut core.state.store.lock(), "Build with a draft")?;
    {
        let mut store = core.state.store.lock();
        let (mut steer, _) = store.enqueue_request(
            &id,
            "An unfinished draft".into(),
            Vec::new(),
            Vec::new(),
            Caller::User,
            None,
        )?;
        steer.steer = true;
        store.save_queued(&steer)?;
        store.edit_queued(&id, &steer.id, None, None, true)?;
    }
    let plan = core.state.store.lock().create_plan(
        &id,
        json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
            {"id":"work","content":"Do work","status":"pending"}
        ]}),
    )?;
    let built = crate::workflow::execute(
        &core,
        &id,
        "build_plan",
        json!({"id": plan["id"], "revision": plan["revision"]}),
        false,
    )
    .await;
    core.state.agent.shutdown();
    assert!(built.is_err(), "Build refuses: {built:?}");
    Ok(())
}

/// A thread an earlier River Pilot ran over ssh, with a peer event waiting, across
/// a restart: its session can never start, so startup leaves it Idle with
/// its event pending, counting no running turn, as without a drain.
#[tokio::test]
async fn a_restart_leaves_a_legacy_ssh_threads_held_work_idle() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, legacy) = {
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let mut store = core.state.store.lock();
        let legacy = create(&mut store, "Legacy ssh thread, a peer event waiting")?;
        let sender = create(&mut store, "Sender")?;
        let mut thread = store.thread(&legacy)?;
        thread.remote = Some("old-host".into());
        store.save_thread(&thread)?;
        store.post_peer(&legacy, &sender, None, PeerKind::Message, "Update")?;
        drop(store);
        (core, legacy)
    };
    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    let store = core.state.store.lock();
    let thread = store.thread(&legacy)?;
    assert_eq!(thread.status, Status::Idle, "not marked Running");
    assert!(!thread.active_turn);
    assert!(store.has_pending_peers(&legacy)?, "its event still waits");
    drop(store);
    assert_eq!(crate::agent::running_turns(&core)?, 0);
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    core.state.agent.shutdown();
    Ok(())
}

/// A message to a Failed thread starts it again; one a drain held does so
/// after the restart, which no longer pauses a Failed thread's queue as if
/// it were mid-turn.
#[tokio::test]
async fn a_failed_threads_held_message_starts_exactly_one_turn_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Failed, sent to during a drain")?;
        let mut thread = store.thread(&id)?;
        thread.status = Status::Failed;
        thread.queue_paused = true;
        store.save_thread(&thread)?;
        id
    };
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!core.state.store.lock().thread(&id)?.queue_paused);
    core.state.agent.shutdown();
    held.await??;
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert_eq!(
        turns_started(
            &requests,
            "the held message to reach the model after the restart"
        )
        .await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A Build a drain held, on a thread the user stopped, releases the queue
/// as its claim would and runs when the drain ends.
#[tokio::test]
async fn a_build_a_drain_held_runs_when_the_drain_ends() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, plan, revision) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Built during a drain")?;
        let plan = store.create_plan(
            &id,
            json!({"name":"Work","overview":"Work","plan":"# Work","todos":[
                {"id":"work","content":"Do work","status":"pending"}
            ]}),
        )?;
        let plan_id = plan["id"].as_str().context("the plan id")?.to_owned();
        let revision = plan["revision"].as_u64().context("the plan revision")?;
        (id, plan_id, revision)
    };
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    let drain = crate::agent::drain(&core);
    crate::queue::build_plan(
        &core,
        &id,
        &plan,
        revision,
        core.state.agent.epochs(&id),
        true,
    )?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(!core.state.store.lock().thread(&id)?.queue_paused);
    drop(drain);
    until("the held build to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

/// A queued message a client is editing holds the queue, so the restart
/// wakes the thread for its held peer events instead.
#[tokio::test]
async fn a_queue_held_by_an_edit_leaves_the_restart_to_wake_for_peer_events() -> Result<()> {
    let root = tempfile::tempdir()?;
    {
        let mut store = Store::open(root.path())?;
        let id = create(&mut store, "Editing, with events waiting")?;
        let sender = create(&mut store, "Sender")?;
        let (mut editing, _) = store.enqueue_request(
            &id,
            "Being edited".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        editing.state = QueueState::Editing;
        store.save_queued(&editing)?;
        // Queued behind it, so the queue holds work it cannot take yet.
        store.enqueue_request(
            &id,
            "Waiting behind it".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
    }
    let (model, requests) = hanging_model()?;
    let core = launch(root.path(), &model.url)?;
    until("the wake to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

/// Send now on a queued message during a drain: the action returns once the
/// delivery waits, and a delete before the drain ends leaves nothing to
/// start and nothing to report.
#[tokio::test]
async fn a_send_now_held_by_a_drain_returns_and_its_deleted_message_starts_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, request) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Sent now during a drain")?;
        let (message, _) = store.enqueue_request(
            &id,
            "Queued".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        (id, message.id)
    };
    let drain = crate::agent::drain(&core);
    tokio::time::timeout(
        Duration::from_secs(5),
        dispatch(
            &core,
            Actor::User,
            Action::SendQueued {
                id: id.clone(),
                request: request.clone(),
                delivery: Delivery::Now,
                prompt: None,
                attachments: None,
            },
        ),
    )
    .await
    .context("Send now returned while the drain held its delivery")??;
    dispatch(
        &core,
        Actor::User,
        Action::DeleteQueued {
            id: id.clone(),
            request,
        },
    )
    .await?;
    drop(drain);
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(core.state.agent.lock_delivery(&id).await?);
    assert_eq!(requests.load(Ordering::SeqCst), 0, "nothing starts");
    let store = core.state.store.lock();
    assert_eq!(store.thread(&id)?.status, Status::Idle);
    let errors: i64 = store.conn.query_row(
        "SELECT count(*) FROM events WHERE thread_id=?1 AND json_extract(body,'$.item.kind')='error'",
        [&id],
        |row| row.get(0),
    )?;
    assert_eq!(errors, 0, "nothing is reported");
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// Only a deleted message is passed over quietly: one that cannot be read
/// is still reported to its thread.
#[tokio::test]
async fn a_queued_message_that_cannot_be_read_is_still_reported() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, request) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "A queued message that cannot be read")?;
        let (message, _) = store.enqueue_request(
            &id,
            "Queued".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        store.conn.execute(
            "UPDATE queued_messages SET body=json_set(body,'$.state','unreadable') WHERE id=?1",
            [&message.id],
        )?;
        (id, message.id)
    };
    let sent = dispatch(
        &core,
        Actor::User,
        Action::SendQueued {
            id: id.clone(),
            request,
            delivery: Delivery::Now,
            prompt: None,
            attachments: None,
        },
    )
    .await;
    assert!(sent.is_err(), "the failure reaches the sender");
    core.state.agent.shutdown();
    Ok(())
}

/// Send now on a stopped thread's queued message, held by a drain the
/// restart ends: the send released the queue, so the restarted daemon
/// delivers it.
#[tokio::test]
async fn a_send_now_on_a_stopped_thread_held_by_a_drain_is_delivered_after_the_restart()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let (id, request) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Stopped, then sent now during a drain")?;
        let (message, _) = store.enqueue_request(
            &id,
            "Queued".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        (id, message.id)
    };
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    assert!(core.state.store.lock().thread(&id)?.queue_paused);
    let drain = crate::agent::drain(&core);
    dispatch(
        &core,
        Actor::User,
        Action::SendQueued {
            id: id.clone(),
            request,
            delivery: Delivery::Now,
            prompt: None,
            attachments: None,
        },
    )
    .await?;
    assert!(!core.state.store.lock().thread(&id)?.queue_paused);
    core.state.agent.shutdown();
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert_eq!(
        turns_started(
            &requests,
            "the sent message to reach the model after the restart"
        )
        .await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A message to a thread with a hold reason is delivered as any message is;
/// one a drain held is delivered after the restart too.
#[tokio::test]
async fn a_held_threads_message_a_drain_held_starts_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Held for review, sent during a drain")?;
        let mut thread = store.thread(&id)?;
        thread.hold = "Held for review".into();
        store.save_thread(&thread)?;
        id
    };
    let drain = crate::agent::drain(&core);
    let held = send(&core, &id)?;
    core.state.agent.shutdown();
    held.await??;
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert_eq!(
        turns_started(
            &requests,
            "the held thread's message to reach the model after the restart"
        )
        .await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Send now from an open editor, held by a drain the restart ends: the send
/// saved the edit and left the message Queued, so the restarted daemon
/// delivers it.
#[tokio::test]
async fn an_edited_send_now_held_by_a_drain_is_delivered_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let (id, request) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Edited, then sent now during a drain")?;
        let (message, _) = store.enqueue_request(
            &id,
            "Queued".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        store.pause_queue(&id)?;
        (id, message.id)
    };
    let drain = crate::agent::drain(&core);
    dispatch(
        &core,
        Actor::User,
        Action::SendQueued {
            id: id.clone(),
            request: request.clone(),
            delivery: Delivery::Now,
            prompt: Some("Edited".into()),
            attachments: None,
        },
    )
    .await?;
    {
        let store = core.state.store.lock();
        let message = store.queued_message(&id, &request)?;
        assert_eq!(message.state, QueueState::Queued);
        assert_eq!(message.prompt, "Edited");
    }
    core.state.agent.shutdown();
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert_eq!(
        turns_started(
            &requests,
            "the edited message to reach the model after the restart"
        )
        .await?,
        1
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Two messages a drain held, the second sent now from the queue during the
/// drain: after the restart they are ordinary queued messages, and the
/// restarted daemon delivers them in queue order, from the first. A Send now
/// made in the moment before a restart loses its place ahead of the queue.
#[tokio::test]
async fn messages_a_drain_held_are_delivered_in_queue_order_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let (id, first, second) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Two messages held by a drain")?;
        let mut enqueue = |text: &str| -> Result<String> {
            let (message, _) = store.enqueue_request(
                &id,
                text.into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            Ok(message.id)
        };
        let first = enqueue("First")?;
        let second = enqueue("Second")?;
        (id, first, second)
    };
    let drain = crate::agent::drain(&core);
    dispatch(
        &core,
        Actor::User,
        Action::SendQueued {
            id: id.clone(),
            request: second.clone(),
            delivery: Delivery::Now,
            prompt: None,
            attachments: None,
        },
    )
    .await?;
    core.state.agent.shutdown();
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert_eq!(
        turns_started(
            &requests,
            "the first message to reach the model after the restart"
        )
        .await?,
        1
    );
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.queued_message(&id, &second)?.state,
            QueueState::Queued,
            "the message sent now waits its turn behind the first"
        );
        assert!(
            store
                .queued_message(&id, &first)
                .map_or(true, |message| message.state == QueueState::Sending),
            "the turn took the queue's first message"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// A Stop after a Send now that a drain holds wins: the restarted daemon
/// starts nothing, and the message stays queued on the stopped thread.
#[tokio::test]
async fn a_stop_after_a_held_send_now_wins_after_the_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let (id, request) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Stopped after Send now")?;
        let (message, _) = store.enqueue_request(
            &id,
            "Sent now, then stopped".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        (id, message.id)
    };
    let drain = crate::agent::drain(&core);
    dispatch(
        &core,
        Actor::User,
        Action::SendQueued {
            id: id.clone(),
            request: request.clone(),
            delivery: Delivery::Now,
            prompt: None,
            attachments: None,
        },
    )
    .await?;
    dispatch(&core, Actor::User, Action::Stop { id: id.clone() }).await?;
    core.state.agent.shutdown();
    drop(drain);

    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "the restart starts nothing"
    );
    {
        let store = core.state.store.lock();
        assert_eq!(
            store.queued_message(&id, &request)?.state,
            QueueState::Queued
        );
        let thread = store.thread(&id)?;
        assert!(
            thread.stopped_by_user && thread.queue_paused,
            "the thread stays stopped"
        );
    }
    core.state.agent.shutdown();
    Ok(())
}

/// Send now that a drain holds, then the message opened to edit again
/// before the drain ends without a restart: the held delivery leaves the
/// message to the user, and starts nothing.
#[tokio::test]
async fn a_held_send_now_opened_to_edit_again_is_left_to_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let (id, request) = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Sent now, then edited again")?;
        let (message, _) = store.enqueue_request(
            &id,
            "Sent now".into(),
            Vec::new(),
            Vec::new(),
            crate::delegation::Caller::User,
            None,
        )?;
        (id, message.id)
    };
    let drain = crate::agent::drain(&core);
    dispatch(
        &core,
        Actor::User,
        Action::SendQueued {
            id: id.clone(),
            request: request.clone(),
            delivery: Delivery::Now,
            prompt: None,
            attachments: None,
        },
    )
    .await?;
    dispatch(
        &core,
        Actor::User,
        Action::EditQueued {
            id: id.clone(),
            request: request.clone(),
            prompt: None,
            attachments: None,
            editing: true,
        },
    )
    .await?;
    drop(drain);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "nothing was sent while the user edits it"
    );
    assert!(notices(&core, &id)?.is_empty(), "nothing was reported");
    assert_eq!(
        core.state.store.lock().queued_message(&id, &request)?.state,
        QueueState::Editing
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A message and then a steer a drain held, the steer opened to edit again,
/// across a restart: startup delivers the message and leaves the steer the
/// user is editing to them, as the drain's end would. For a persistent
/// thread too, whose restart notice startup sends first, and for a
/// Delegating one, which the restart resumes as interrupted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_leaves_a_held_steer_being_edited_to_the_user() -> Result<()> {
    for (persistent, delegating) in [(false, false), (true, false), (false, true)] {
        restart_with_a_held_steer_being_edited(persistent, delegating)
            .await
            .with_context(|| format!("persistent {persistent}, delegating {delegating}"))?;
    }
    Ok(())
}

/// `delegating`: the thread was Delegating, so the restart finds it
/// interrupted and resumes it (`sleep::resume`), and that recovery's
/// delivery is the one that must leave the steer alone.
async fn restart_with_a_held_steer_being_edited(persistent: bool, delegating: bool) -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id, steer) = {
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let id = {
            let mut store = core.state.store.lock();
            let id = create(&mut store, "Sent to during a drain, then restarted")?;
            if persistent {
                let mut thread = store.thread(&id)?;
                thread.persistent = Some(crate::model::Persistence {
                    tick_secs: 3600,
                    failures: 0,
                    last_failure: None,
                });
                store.save_thread(&thread)?;
            }
            if delegating {
                store.event(&json!({"threadId":id,"kind":"status","status":"delegating"}))?;
            }
            id
        };
        let drain = crate::agent::drain(&core);
        let held = send(&core, &id)?;
        let (steer, steering) = crate::queue::submit(
            &core,
            &id,
            "An unfinished draft, not ready to send".into(),
            Vec::new(),
            Vec::new(),
            Delivery::Steer,
            RequestOrigin::Send {
                request: None,
                from: None,
            },
            core.state.agent.epochs(&id),
        )?;
        dispatch(
            &core,
            Actor::User,
            Action::EditQueued {
                id: id.clone(),
                request: steer.clone(),
                prompt: None,
                attachments: None,
                editing: true,
            },
        )
        .await?;
        core.state.agent.shutdown();
        drop(drain);
        timeout(Duration::from_secs(10), held).await???;
        timeout(Duration::from_secs(10), steering).await???;
        (core, id, steer)
    };
    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    until("startup's delivery to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    // Startup's delivery holds this lock through its whole steer loop:
    // taking it waits for that loop to finish.
    let delivered = timeout(Duration::from_secs(10), core.state.agent.lock_delivery(&id)).await??;
    let (queued, sent) = {
        let store = core.state.store.lock();
        let queued = store
            .queued_message(&id, &steer)
            .ok()
            .map(|message| message.state);
        let sent: bool = store.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE thread_id=?1 AND id=?2)",
            rusqlite::params![id, steer],
            |row| row.get(0),
        )?;
        (queued, sent)
    };
    drop(delivered);
    core.state.agent.shutdown();
    assert_eq!(
        queued,
        Some(QueueState::Editing),
        "the steer being edited is left to the user"
    );
    assert!(!sent, "and it was never sent");
    Ok(())
}

/// A user's message to a Delegating thread, which steers it, held by a drain,
/// then sent now and opened to edit again: when the drain ends without a
/// restart, neither held delivery sends it; it is left to the user.
#[tokio::test]
async fn a_held_steer_opened_to_edit_again_is_left_to_the_user() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = {
        let mut store = core.state.store.lock();
        let id = create(&mut store, "Steered while delegating")?;
        store.event(&json!({"threadId":id,"kind":"status","status":"delegating"}))?;
        id
    };
    let drain = crate::agent::drain(&core);
    let (request, steer) = crate::queue::submit(
        &core,
        &id,
        "Steer it".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    assert!(
        core.state.store.lock().queued_message(&id, &request)?.steer,
        "a user's message to a Delegating thread steers it"
    );
    dispatch(
        &core,
        Actor::User,
        Action::SendQueued {
            id: id.clone(),
            request: request.clone(),
            delivery: Delivery::Now,
            prompt: None,
            attachments: None,
        },
    )
    .await?;
    dispatch(
        &core,
        Actor::User,
        Action::EditQueued {
            id: id.clone(),
            request: request.clone(),
            prompt: None,
            attachments: None,
            editing: true,
        },
    )
    .await?;
    drop(drain);
    steer.await??;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "nothing was sent while the user edits it"
    );
    assert!(notices(&core, &id)?.is_empty(), "nothing was reported");
    assert_eq!(
        core.state.store.lock().queued_message(&id, &request)?.state,
        QueueState::Editing
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A thread whose session cannot start until its user changes it (a context
/// window the model no longer offers), with a peer event waiting.
fn unstartable_with_peer_event(core: &Core, title: &str) -> Result<String> {
    let mut store = core.state.store.lock();
    let id = create(&mut store, title)?;
    let sender = create(&mut store, "Sender")?;
    let mut thread = store.thread(&id)?;
    thread.context_window = Some(1);
    store.save_thread(&thread)?;
    store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
    Ok(id)
}

fn post_update(core: &Core, id: &str) -> Result<()> {
    let mut store = core.state.store.lock();
    let sender = create(&mut store, "Another sender")?;
    store.post_peer(id, &sender, None, PeerKind::Message, "Another update")?;
    Ok(())
}

fn error_items(core: &Core, id: &str) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT COUNT(*) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='error'",
        [id],
        |row| row.get(0),
    )?)
}

fn failure_reports(core: &Core, id: &str) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT COUNT(*) FROM peer_inbox WHERE recipient=?1 AND json_extract(body,'$.kind')='failure'",
        [id],
        |row| row.get(0),
    )?)
}

/// A peer wake whose session cannot start, on a thread a caller's request
/// is under way on and a watcher watches: the Failed it records settles
/// that request and tells the watcher, and both read the thread's latest
/// error, which is the wake's own, not an earlier one.
#[tokio::test]
async fn a_failed_wake_tells_its_caller_and_watchers_its_own_error() -> Result<()> {
    const EARLIER: &str = "EARLIER-ERROR-5b1e: an earlier failure";
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = unstartable_with_peer_event(&core, "A window the model no longer offers")?;
    let (caller, watcher) = {
        let mut store = core.state.store.lock();
        let caller = create(&mut store, "Caller")?;
        let watcher = create(&mut store, "Watcher")?;
        store.subscribe(&watcher, crate::delegation::WatchScope::Thread, Some(&id))?;
        let (message, _) = store.enqueue_request(
            &id,
            "Do work".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Do work"}]}}))?;
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        (caller, watcher)
    };
    // An error of the request's turn before the wake's.
    crate::agent::ui_item(
        &core,
        &id,
        "earlier-error".into(),
        crate::model::ItemKind::Error,
        EARLIER.into(),
        crate::model::ItemState::Complete,
    );

    let error = match core.state.agent.wake_peer(&core, &id) {
        Err(error) => format!("{error:#}"),
        Ok(()) => anyhow::bail!("the wake's session started"),
    };

    let store = core.state.store.lock();
    assert_eq!(store.thread(&id)?.status, Status::Failed);
    let told = |recipient: &str, kind: &str| -> Result<Vec<String>> {
        Ok(crate::store::rows(
            &store.conn,
            "SELECT json_quote(body) FROM peer_inbox WHERE recipient=?1 AND json_extract(body,'$.kind')=?2",
            rusqlite::params![recipient, kind],
        )?
        .into_iter()
        .filter_map(|body| body.as_str().map(str::to_owned))
        .collect())
    };
    let head = &error[..error.len().min(40)];
    let results = told(&caller, "failure")?;
    assert_eq!(results.len(), 1, "the caller is told once: {results:?}");
    assert!(
        results[0].contains(head) && !results[0].contains("EARLIER-ERROR"),
        "the caller is told the wake's error ({head}): {}",
        results[0]
    );
    let digests = told(&watcher, "watch")?;
    assert!(
        digests
            .iter()
            .any(|digest| digest.contains(head) && !digest.contains("EARLIER-ERROR")),
        "the watcher is told the wake's error ({head}): {digests:?}"
    );
    drop(store);
    core.state.agent.shutdown();
    Ok(())
}

/// A peer wake admitted once a failed wake has published its error: the
/// failed wake stored that error and its Failed in one hold of the store's
/// lock, so the newer wake finds the thread Failed and starts nothing,
/// rather than taking an admission the failed wake then defers to while
/// itself leaving the thread unsettled. The thread ends Failed, never
/// Running, and the caller and the watcher are told the error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_after_a_failed_wakes_error_finds_the_thread_failed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = unstartable_with_peer_event(&core, "A wake after a failed one")?;
    let (caller, watcher) = {
        let mut store = core.state.store.lock();
        let caller = create(&mut store, "Caller")?;
        let watcher = create(&mut store, "Watcher")?;
        store.subscribe(&watcher, crate::delegation::WatchScope::Thread, Some(&id))?;
        let (message, _) = store.enqueue_request(
            &id,
            "Do work".into(),
            Vec::new(),
            Vec::new(),
            Caller::Thread {
                thread: caller.clone(),
            },
            None,
        )?;
        store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Do work"}]}}))?;
        store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        (caller, watcher)
    };
    let newer = Arc::new(std::sync::Mutex::new(None));
    {
        let (core, id, newer) = (core.clone(), id.clone(), newer.clone());
        let runtime = tokio::runtime::Handle::current();
        crate::agent::AFTER_WAKE_ERROR_PUBLISHED.with(|hook| {
            hook.borrow_mut().replace(Box::new(move || {
                // Another peer event, and the wake it brings, on its own
                // thread while the failed wake waits here.
                {
                    let mut store = core.state.store.lock();
                    let sender = create(&mut store, "Another sender").expect("a sender");
                    store
                        .post_peer(&id, &sender, None, PeerKind::Message, "Another update")
                        .expect("another update");
                }
                let woke = std::thread::spawn(move || {
                    let _runtime = runtime.enter();
                    core.state
                        .agent
                        .wake_peer(&core, &id)
                        .map_err(|e| format!("{e:#}"))
                })
                .join()
                .expect("the newer wake");
                *newer.lock().unwrap() = Some(woke);
            }));
        });
    }

    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the wake failed"
    );

    assert_eq!(
        newer.lock().unwrap().take().context("the newer wake ran")?,
        Ok(()),
        "the newer wake finds the thread Failed and starts nothing"
    );
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Failed, "never left Running");
    assert!(!thread.active_turn, "no turn");
    let told = |recipient: &str, kind: &str| -> Result<usize> {
        Ok(crate::store::rows(
            &store.conn,
            "SELECT json_quote(body) FROM peer_inbox WHERE recipient=?1 AND json_extract(body,'$.kind')=?2",
            rusqlite::params![recipient, kind],
        )?
        .len())
    };
    assert_eq!(told(&caller, "failure")?, 1, "the caller is told once");
    assert!(told(&watcher, "watch")? >= 1, "the watcher is told");
    drop(store);
    assert!(!core.state.agent.has_session(&id), "no session");
    core.state.agent.shutdown();
    Ok(())
}

/// Two peer wakes whose sessions cannot start overlap on one thread, a
/// caller's request under way on it and a watcher watching: the newer is
/// admitted while the older is between its failed start and its
/// settlement, and settles either before the older tries to (B first) or
/// after (A first). Either way the older defers to the newer, which
/// records its error and Failed in one hold of the store's lock: the
/// thread ends Failed, never Running, with the newer error alone, and the
/// caller and the watcher are told that error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_overlapping_failed_wakes_end_failed_with_the_newer_error() -> Result<()> {
    for newer_settles_first in [true, false] {
        let root = tempfile::tempdir()?;
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let id = unstartable_with_peer_event(&core, "Two wakes that cannot start")?;
        let (caller, watcher) = {
            let mut store = core.state.store.lock();
            let caller = create(&mut store, "Caller")?;
            let watcher = create(&mut store, "Watcher")?;
            store.subscribe(&watcher, crate::delegation::WatchScope::Thread, Some(&id))?;
            let (message, _) = store.enqueue_request(
                &id,
                "Do work".into(),
                Vec::new(),
                Vec::new(),
                Caller::Thread {
                    thread: caller.clone(),
                },
                None,
            )?;
            store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Do work"}]}}))?;
            store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
            (caller, watcher)
        };
        // Wake B, on its own thread, once wake A's start has failed: the
        // thread's window changes first, so B's error is told apart.
        let (b_reached, b_reached_rx) = std::sync::mpsc::channel::<()>();
        let (b_release, b_release_rx) = std::sync::mpsc::channel::<()>();
        let b_slot: Arc<std::sync::Mutex<Option<std::thread::JoinHandle<Result<String>>>>> =
            Arc::new(std::sync::Mutex::new(None));
        {
            let (core, id, b_slot) = (core.clone(), id.clone(), b_slot.clone());
            let runtime = tokio::runtime::Handle::current();
            crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
                hook.borrow_mut().replace(Box::new(move || {
                    {
                        let store = core.state.store.lock();
                        let mut thread = store.thread(&id).expect("the thread");
                        thread.context_window = Some(2);
                        store.save_thread(&thread).expect("changing the window");
                    }
                    let b = std::thread::spawn(move || -> Result<String> {
                        let _runtime = runtime.enter();
                        if !newer_settles_first {
                            crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
                                hook.borrow_mut().replace(Box::new(move || {
                                    let _ = b_reached.send(());
                                    let _ = b_release_rx.recv();
                                }));
                            });
                        }
                        match core.state.agent.wake_peer(&core, &id) {
                            Err(error) => Ok(format!("{error:#}")),
                            Ok(()) => anyhow::bail!("wake B started"),
                        }
                    });
                    if newer_settles_first {
                        // B settles before A goes on.
                        let _ = b.join();
                    } else {
                        // B waits to settle until A has tried.
                        b_reached_rx.recv().expect("B reached its settlement");
                        *b_slot.lock().unwrap() = Some(b);
                    }
                }));
            });
        }

        let a_error = match core.state.agent.wake_peer(&core, &id) {
            Err(error) => format!("{error:#}"),
            Ok(()) => anyhow::bail!("wake A started"),
        };
        let _ = b_release.send(());
        if let Some(b) = b_slot.lock().unwrap().take() {
            b.join().expect("wake B")?;
        }

        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_eq!(
            thread.status,
            Status::Failed,
            "never Running (newer first: {newer_settles_first})"
        );
        assert!(
            !thread.active_turn,
            "no turn (newer first: {newer_settles_first})"
        );
        let errors: Vec<String> = crate::store::rows(
            &store.conn,
            "SELECT json_quote(json_extract(body,'$.text')) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='error'",
            [&id],
        )?
        .into_iter()
        .filter_map(|text| text.as_str().map(str::to_owned))
        .collect();
        assert!(a_error.contains("Context window 1"), "{a_error}");
        assert_eq!(
            errors.len(),
            1,
            "one error (newer first: {newer_settles_first}): {errors:?}"
        );
        assert!(
            errors[0].contains("Context window 2"),
            "the newer wake's error (newer first: {newer_settles_first}): {errors:?}"
        );
        let told = |recipient: &str, kind: &str| -> Result<Vec<String>> {
            Ok(crate::store::rows(
                &store.conn,
                "SELECT json_quote(body) FROM peer_inbox WHERE recipient=?1 AND json_extract(body,'$.kind')=?2",
                rusqlite::params![recipient, kind],
            )?
            .into_iter()
            .filter_map(|body| body.as_str().map(str::to_owned))
            .collect())
        };
        let results = told(&caller, "failure")?;
        assert_eq!(results.len(), 1, "the caller is told once: {results:?}");
        assert!(
            results[0].contains("Context window 2"),
            "the caller is told the newer error: {}",
            results[0]
        );
        assert!(
            told(&watcher, "watch")?
                .iter()
                .any(|digest| digest.contains("Context window 2")),
            "the watcher is told the newer error"
        );
        drop(store);
        // Heal's count also takes the caller's and the watcher's own turns,
        // which what they were told starts; this thread has none.
        assert!(
            !core.state.agent.has_session(&id),
            "no session (newer first: {newer_settles_first})"
        );
        core.state.agent.shutdown();
    }
    Ok(())
}

/// A workspace setup (a rebind, say) begun while a peer wake's session was
/// starting and failing: the setup has taken the thread over, so the failed
/// wake settles nothing; the thread is not left Failed, which the wake at
/// the setup's end would refuse, and its events wait for that wake.
#[tokio::test]
async fn a_failed_wake_leaves_a_thread_a_setup_took_over_to_the_setup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = unstartable_with_peer_event(&core, "Rebound as its wake fails")?;
    {
        let (core, id) = (core.clone(), id.clone());
        crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
            hook.borrow_mut().replace(Box::new(move || {
                let store = core.state.store.lock();
                let mut thread = store.thread(&id).expect("the thread");
                thread.setup = Some(crate::model::Setup {
                    state: crate::model::SetupState::Preparing,
                    detail: "rebinding the workspace".into(),
                    reason: None,
                });
                store.save_thread(&thread).expect("beginning the setup");
            }));
        });
    }

    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the start failed"
    );

    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_ne!(thread.status, Status::Failed, "left to the setup");
        assert!(
            store.has_pending_peers(&id)?,
            "its events wait for the setup's end"
        );
    }
    assert_eq!(error_items(&core, &id)?, 0, "nothing settled");
    // The setup ends and wakes the thread, as its completion does: the wake
    // is admitted, not refused (here it fails again, and settles).
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.setup = None;
        store.save_thread(&thread)?;
    }
    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the setup's wake is admitted and tries the start"
    );
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Failed);
    assert_eq!(error_items(&core, &id)?, 1);
    core.state.agent.shutdown();
    Ok(())
}

/// What a peer wake's start read of its thread changed while that start
/// was failing (here its context window, as the user's model change saves
/// it, which wakes nothing itself). The failure is stale, so the wake settles
/// nothing and starts again with the thread as it is now: the repaired thread
/// is not left Failed, nor its events waiting for a wake no one sends, nor a
/// stale Running mark standing with no session. It starts again under its
/// own admission, so a drain begun meanwhile does not hold it back.
#[tokio::test]
async fn a_failed_wake_whose_thread_changed_starts_again_with_what_it_is_now() -> Result<()> {
    for stale_running in [false, true] {
        for drain_begins in [false, true] {
            let case = format!("stale Running: {stale_running}, drain: {drain_begins}");
            let root = tempfile::tempdir()?;
            let (model, inputs) = recording_hanging_model()?;
            let core = core_with_model(root.path(), &model.url)?;
            let id = unstartable_with_peer_event(&core, "Repaired as its wake fails")?;
            if stale_running {
                let store = core.state.store.lock();
                let mut thread = store.thread(&id)?;
                thread.status = Status::Running;
                store.save_thread(&thread)?;
            }
            let drain = Arc::new(parking_lot::Mutex::new(None));
            {
                let (core, id, drain) = (core.clone(), id.clone(), drain.clone());
                crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
                    hook.borrow_mut().replace(Box::new(move || {
                        {
                            let store = core.state.store.lock();
                            let mut thread = store.thread(&id).expect("the thread");
                            thread.context_window = None;
                            store.save_thread(&thread).expect("repairing the thread");
                        }
                        if drain_begins {
                            *drain.lock() = Some(crate::agent::drain(&core));
                        }
                    }));
                });
            }

            core.state
                .agent
                .wake_peer(&core, &id)
                .with_context(|| format!("the wake starts again ({case})"))?;

            until("the woken turn's model request", || {
                Ok(inputs.lock().iter().any(|input| input.contains("Update")))
            })
            .await
            .with_context(|| case.clone())?;
            let thread = core.state.store.lock().thread(&id)?;
            assert_eq!(thread.status, Status::Running, "its turn runs ({case})");
            assert!(core.state.agent.has_session(&id), "with a session ({case})");
            assert_eq!(
                error_items(&core, &id)?,
                0,
                "the stale failure records nothing ({case})"
            );
            drop(drain.lock().take());
            core.state.agent.shutdown();
        }
    }
    Ok(())
}

/// A peer wake whose session cannot start leaves its thread Failed, with
/// the error once in its transcript, its events still pending, and no
/// running turn: it marks nothing Running before a session exists. A later
/// peer event does not wake a Failed thread; an answer to its question
/// does, as a message would, and the same failure again records nothing
/// more.
#[tokio::test]
async fn a_wake_that_cannot_start_leaves_its_thread_failed_once() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = unstartable_with_peer_event(&core, "A window the model no longer offers")?;
    core.state.store.lock().declare_needs(
        &id,
        Some("notify"),
        &[serde_json::from_value(json!({
            "kind":"decision",
            "url":format!("thread:{id}"),
            "title":"Ship it?",
            "question":"Ship it?",
            "options":["Yes","No"],
            "blocked_on":"Choose an option",
        }))?],
    )?;
    assert!(core.state.agent.wake_peer(&core, &id).is_err());
    {
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Failed);
        assert!(!thread.active_turn, "no turn was started");
        assert!(store.has_pending_peers(&id)?, "its events still wait");
    }
    assert_eq!(error_items(&core, &id)?, 1);
    assert_eq!(
        crate::agent::running_turns(&core)?,
        0,
        "heal counts no turn"
    );
    post_update(&core, &id)?;
    assert!(
        core.state.agent.wake_peer(&core, &id).is_ok(),
        "a peer event does not wake a Failed thread"
    );
    assert_eq!(error_items(&core, &id)?, 1);
    {
        let mut store = core.state.store.lock();
        let question = crate::store::rows(
            &store.conn,
            "SELECT json_quote(id) FROM items WHERE thread_id=?1 AND json_extract(body,'$.kind')='question'",
            [&id],
        )?
        .pop()
        .context("the question")?;
        let question = question.as_str().context("the question id")?;
        store.answer_question(
            &id,
            question,
            serde_json::from_value(json!({(question): {"selected": ["Yes"]}}))?,
        )?;
    }
    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the answer wakes it, and its session still cannot start"
    );
    assert_eq!(
        error_items(&core, &id)?,
        1,
        "the same failure is not repeated"
    );
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Failed);
    core.state.agent.shutdown();
    Ok(())
}

/// The error a failed wake reports goes to the thread's own agent: the wake
/// that report makes finds the thread Failed, and a Failed thread is not
/// woken by a peer event, so nothing fails again, nothing loops, and a
/// later peer event reports nothing more.
#[tokio::test]
async fn a_failed_wakes_own_report_neither_loops_nor_repeats() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = unstartable_with_peer_event(&core, "Reports its own failure")?;
    let report = |core: &Core, error: anyhow::Error| {
        crate::errors::report(core, Some(&id), &format!("Waking thread {id}: {error:#}"));
    };
    let error = core
        .state
        .agent
        .wake_peer(&core, &id)
        .expect_err("the wake fails");
    report(&core, error);
    assert_eq!(error_items(&core, &id)?, 1, "one error item");
    assert_eq!(
        failure_reports(&core, &id)?,
        1,
        "reported to the agent once"
    );
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Failed);
    post_update(&core, &id)?;
    if let Err(error) = core.state.agent.wake_peer(&core, &id) {
        report(&core, error);
    }
    assert_eq!(error_items(&core, &id)?, 1, "still one error item");
    assert_eq!(failure_reports(&core, &id)?, 1, "not reported again");
    core.state.agent.shutdown();
    Ok(())
}

/// A wake refused because River Pilot is shutting down records nothing: the
/// thread stays as it was with its events pending, and the next launch
/// wakes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_refused_by_shutdown_records_nothing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id) = {
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let id = {
            let mut store = core.state.store.lock();
            let id = create(&mut store, "Woken as River Pilot shuts down")?;
            let sender = create(&mut store, "Sender")?;
            store.post_peer(&id, &sender, None, PeerKind::Message, "Update")?;
            id
        };
        core.state.agent.shutdown();
        let _ = core.state.agent.wake_peer(&core, &id);
        let store = core.state.store.lock();
        let thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Idle, "not Failed, not Running");
        assert!(store.has_pending_peers(&id)?, "its events wait");
        drop(store);
        assert_eq!(error_items(&core, &id)?, 0);
        (core, id)
    };
    let (model, requests) = hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    until("the next launch to wake the thread", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert!(core.state.agent.has_session(&id));
    core.state.agent.shutdown();
    Ok(())
}

/// A Delegating thread whose wake (for its children's reports) cannot start
/// a session stays Delegating: it is still waiting on its delegates.
#[tokio::test]
async fn a_delegating_threads_failed_wake_leaves_it_delegating() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = unstartable_with_peer_event(&core, "Delegating, a report waiting")?;
    core.state
        .store
        .lock()
        .event(&json!({"threadId":id,"kind":"status","status":"delegating"}))?;
    assert!(core.state.agent.wake_peer(&core, &id).is_err());
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Delegating
    );
    assert_eq!(error_items(&core, &id)?, 0);
    core.state.agent.shutdown();
    Ok(())
}

/// A Running mark with no session, no admission and no delivery behind it
/// is stale, not a turn: a wake that cannot start settles it Failed. One a
/// delivery holds (a Send's reservation) is that Send's, and stays.
#[tokio::test]
async fn a_failed_wake_settles_a_stale_running_mark_but_not_a_reservation() -> Result<()> {
    for reserved in [false, true] {
        let root = tempfile::tempdir()?;
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let id = unstartable_with_peer_event(&core, "Running, no session")?;
        {
            let store = core.state.store.lock();
            let mut thread = store.thread(&id)?;
            thread.status = Status::Running;
            store.save_thread(&thread)?;
        }
        let delivery = reserved
            .then(|| core.state.agent.try_lock_delivery(&id))
            .flatten();
        assert!(core.state.agent.wake_peer(&core, &id).is_err());
        let status = core.state.store.lock().thread(&id)?.status;
        if reserved {
            assert_eq!(status, Status::Running, "the reservation's mark stays");
            assert_eq!(error_items(&core, &id)?, 0);
        } else {
            assert_eq!(status, Status::Failed, "the stale mark is settled");
            assert_eq!(error_items(&core, &id)?, 1);
        }
        drop(delivery);
        core.state.agent.shutdown();
    }
    Ok(())
}

/// A user's Send reserved before a wake that cannot start (the Send holds
/// the thread's delivery), and one sent after the wake was admitted: the
/// wake leaves the Send's turn alone, so the thread ends with the Send's
/// own failure alone. A Send made after the wake was admitted fails on its
/// own task, and its failure kills the thread: when that kill comes before
/// the wake's session, the wake is superseded and starts nothing, so each
/// order is pinned here rather than left to the scheduler.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_wake_leaves_a_sends_turn_alone_in_either_order() -> Result<()> {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Order {
        /// The Send reserves the thread before the wake.
        SendReserves,
        /// The wake is admitted, then the Send; the wake fails first.
        WakeFails,
        /// The wake is admitted, then the Send, whose failure lands first.
        SendFails,
    }
    for order in [Order::SendReserves, Order::WakeFails, Order::SendFails] {
        let root = tempfile::tempdir()?;
        let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
        let id = unstartable_with_peer_event(&core, "A Send and a wake")?;
        let send_id = id.clone();
        let send = move |core: &Core| {
            crate::queue::submit(
                core,
                &send_id,
                "From the user".into(),
                Vec::new(),
                Vec::new(),
                Delivery::Now,
                RequestOrigin::Send {
                    request: None,
                    from: None,
                },
                core.state.agent.epochs(&send_id),
            )
            .map(|(_, delivered)| delivered)
        };
        let delivered = if order == Order::SendReserves {
            // The wake runs once the Send has reserved the thread.
            let woken = Arc::new(std::sync::Mutex::new(None));
            let (hook_core, hook_id, hook_woken) = (core.clone(), id.clone(), woken.clone());
            crate::queue::AFTER_RESERVING.with(|hook| {
                hook.borrow_mut().replace(Box::new(move || {
                    let failed = hook_core
                        .state
                        .agent
                        .wake_peer(&hook_core, &hook_id)
                        .is_err();
                    let status = hook_core
                        .state
                        .store
                        .lock()
                        .thread(&hook_id)
                        .map(|thread| thread.status);
                    *hook_woken.lock().unwrap() = Some((failed, status.ok()));
                }));
            });
            let delivered = send(&core)?;
            let (failed, status) = woken.lock().unwrap().take().context("the wake ran")?;
            assert!(failed, "the wake failed");
            assert_eq!(status, Some(Status::Running), "the Send's mark stands");
            Some(delivered)
        } else if order == Order::WakeFails {
            // The Send is made once the wake has been admitted, and its
            // delivery waits until the wake has failed.
            let (release, released) = std::sync::mpsc::channel::<()>();
            crate::agent::gate_hook::install(
                &id,
                "send",
                Box::new(move || {
                    let _ = released.recv();
                }),
            );
            let sent = Arc::new(std::sync::Mutex::new(None));
            let (hook_core, hook_sent) = (core.clone(), sent.clone());
            let hook_send = send;
            crate::agent::AFTER_PEER_ADMISSION.with(|hook| {
                hook.borrow_mut().replace(Box::new(move || {
                    *hook_sent.lock().unwrap() = Some(hook_send(&hook_core));
                }));
            });
            let woke = core.state.agent.wake_peer(&core, &id);
            release.send(()).ok();
            assert!(woke.is_err(), "the wake failed");
            Some(sent.lock().unwrap().take().context("the Send ran")??)
        } else {
            // The Send is made once the wake has been admitted, and the wake
            // goes on only once the Send's delivery has failed: that
            // failure's kill supersedes the wake, which starts nothing.
            let finished = Arc::new(std::sync::Mutex::new(None));
            let (hook_core, hook_finished) = (core.clone(), finished.clone());
            let hook_send = send;
            crate::agent::AFTER_PEER_ADMISSION.with(|hook| {
                hook.borrow_mut().replace(Box::new(move || {
                    let runtime = tokio::runtime::Handle::current();
                    let outcome = hook_send(&hook_core).map(|delivered| {
                        std::thread::spawn(move || runtime.block_on(delivered))
                            .join()
                            .expect("the Send's delivery ended")
                    });
                    *hook_finished.lock().unwrap() = Some(outcome);
                }));
            });
            assert!(
                core.state.agent.wake_peer(&core, &id).is_ok(),
                "the Send's failure superseded the wake"
            );
            // Its delivery has ended (with the Send's own failure, as in the
            // other orders): nothing is left to wait for.
            let _ = finished
                .lock()
                .unwrap()
                .take()
                .context("the Send ran")??
                .context("the Send's delivery ran to its end")?;
            None
        };
        if let Some(delivered) = delivered {
            let _ = timeout(Duration::from_secs(10), delivered).await?;
        }
        assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Failed);
        assert_eq!(
            error_items(&core, &id)?,
            1,
            "only the Send's failure ({order:?})"
        );
        core.state.agent.shutdown();
    }
    Ok(())
}

/// A persistent thread its failed wake left Failed keeps its tick: the tick
/// tries it again once its session can start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persistent_thread_a_failed_wake_left_failed_is_retried_by_its_tick() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = unstartable_with_peer_event(&core, "Persistent, its window gone")?;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.persistent = Some(crate::model::Persistence {
            tick_secs: 3600,
            failures: 0,
            last_failure: None,
        });
        store.save_thread(&thread)?;
    }
    assert!(core.state.agent.wake_peer(&core, &id).is_err());
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        assert_eq!(thread.status, Status::Failed);
        assert!(thread.armed_tick(), "its tick is armed again");
        // The user fixes what kept it from starting; its tick comes due.
        thread.context_window = None;
        if let Some(sleep) = thread.sleep.as_mut() {
            sleep.until = "2000-01-01T00:00:00.000Z".into();
        }
        store.save_thread(&thread)?;
    }
    crate::sleep::check_due(&core);
    until("the tick to start a turn", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    core.state.agent.shutdown();
    Ok(())
}

/// A user's Send whose turn started, and whose delivery let go of the
/// thread, after a wake's session failed and before the wake settled: the
/// wake leaves that running turn alone. Neither the delivery lock (let go)
/// nor the status (Running) tells them apart; the turn's session and its
/// admission do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_wake_leaves_a_turn_that_started_since_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = unstartable_with_peer_event(&core, "A turn starts as its wake fails")?;
    let (hook_core, hook_id, hook_requests) = (core.clone(), id.clone(), requests.clone());
    crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
        hook.borrow_mut().replace(Box::new(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    {
                        let store = hook_core.state.store.lock();
                        let mut thread = store.thread(&hook_id).expect("the thread");
                        thread.context_window = None;
                        store.save_thread(&thread).expect("saved");
                    }
                    dispatch(
                        &hook_core,
                        Actor::User,
                        Action::Send {
                            id: hook_id.clone(),
                            request: None,
                            prompt: "From the user".into(),
                            skills: Vec::new(),
                            attachments: Vec::new(),
                            delivery: Delivery::Now,
                            page: None,
                        },
                    )
                    .await
                    .expect("the Send");
                    until("the Send's turn to reach the model", || {
                        Ok(hook_requests.load(Ordering::SeqCst) > 0)
                    })
                    .await
                    .expect("the Send's turn");
                    // Its delivery has let go of the thread.
                    drop(
                        timeout(
                            Duration::from_secs(10),
                            hook_core.state.agent.lock_delivery(&hook_id),
                        )
                        .await
                        .expect("in time")
                        .expect("the lock"),
                    );
                });
            });
        }));
    });
    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the wake failed"
    );
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "the Send's turn runs on"
    );
    assert_eq!(error_items(&core, &id)?, 0, "the wake recorded nothing");
    core.state.agent.shutdown();
    Ok(())
}

/// A second wake admitted after a first one whose session failed, and still
/// starting when the first settles (no session yet, and a wake holds no
/// delivery lock): the first leaves the thread to it. The second then
/// starts its turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_wake_leaves_a_wake_admitted_since_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = unstartable_with_peer_event(&core, "Two wakes, the first fails")?;
    type Second = (
        std::sync::mpsc::Sender<()>,
        tokio::task::JoinHandle<Result<()>>,
    );
    let second: Arc<std::sync::Mutex<Option<Second>>> = Arc::default();
    let (hook_core, hook_id, hook_second) = (core.clone(), id.clone(), second.clone());
    crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
        hook.borrow_mut().replace(Box::new(move || {
            {
                let store = hook_core.state.store.lock();
                let mut thread = store.thread(&hook_id).expect("the thread");
                thread.context_window = None;
                store.save_thread(&thread).expect("saved");
            }
            post_update(&hook_core, &hook_id).expect("a second event");
            let (admitted, on_admitted) = std::sync::mpsc::channel();
            let (go, on_go) = std::sync::mpsc::channel::<()>();
            let (core, id) = (hook_core.clone(), hook_id.clone());
            let woken = tokio::task::spawn_blocking(move || {
                crate::agent::AFTER_PEER_ADMISSION.with(|hook| {
                    hook.borrow_mut().replace(Box::new(move || {
                        admitted.send(()).expect("admitted");
                        on_go.recv().expect("released");
                    }));
                });
                core.state.agent.wake_peer(&core, &id)
            });
            tokio::task::block_in_place(|| on_admitted.recv()).expect("the second wake admitted");
            *hook_second.lock().unwrap() = Some((go, woken));
        }));
    });
    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the first wake failed"
    );
    assert_eq!(
        error_items(&core, &id)?,
        0,
        "the first wake recorded nothing"
    );
    assert_ne!(core.state.store.lock().thread(&id)?.status, Status::Failed);
    let (go, woken) = second.lock().unwrap().take().context("the second wake")?;
    go.send(())?;
    timeout(Duration::from_secs(10), woken).await???;
    until("the second wake's turn to reach the model", || {
        Ok(requests.load(Ordering::SeqCst) > 0)
    })
    .await?;
    assert_eq!(error_items(&core, &id)?, 0);
    core.state.agent.shutdown();
    Ok(())
}
/// A model server that records each request's `input` and never answers:
/// every turn it is asked for stays under way.
fn recording_hanging_model() -> Result<(ModelServer, Arc<parking_lot::Mutex<Vec<String>>>)> {
    let inputs = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = inputs.clone();
    let server = ModelServer::start("recording-hanging-model", move |mut stream| {
        let seen = seen.clone();
        async move {
            let mut request = Vec::new();
            let mut buffer = [0u8; 8192];
            let head = loop {
                if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    break end + 4;
                }
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            };
            let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while request.len() < head + length {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => return,
                    Ok(read) => request.extend_from_slice(&buffer[..read]),
                }
            }
            if !request.starts_with(b"POST /v1/responses ") {
                let _ = stream
                    .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n")
                    .await;
                return;
            }
            let body: Value = serde_json::from_slice(&request[head..]).unwrap_or_default();
            seen.lock().push(body["input"].to_string());
            let created = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_recorded\"}}\n\n";
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{created}\r\n",
                        created.len()
                    )
                    .as_bytes(),
                )
                .await;
            std::future::pending::<()>().await;
        }
    })?;
    Ok((server, inputs))
}

const REPORT: &str = "REPORT-7f3c: the crawler finished 412 pages and found 3 broken links";

/// A captain (persistent or not) reading a worker's report in a turn its
/// peer events alone started; Stop All cuts that turn short. With
/// `earlier_request`, the captain first answered a request of the user's,
/// which, completed, still names its caller.
async fn captain_stopped_mid_report(
    root: &Path,
    persistent: bool,
    earlier_request: bool,
) -> Result<(
    Core,
    ModelServer,
    Arc<parking_lot::Mutex<Vec<String>>>,
    String,
)> {
    let (model, inputs) = recording_hanging_model()?;
    let core = core_with_model(root, &model.url)?;
    let captain = {
        let mut store = core.state.store.lock();
        let captain = create(&mut store, "Captain")?;
        let worker = create(&mut store, "Worker")?;
        if persistent {
            store.set_persistent(
                &captain,
                Some(crate::model::Persistence {
                    tick_secs: 3600,
                    failures: 0,
                    last_failure: None,
                }),
            )?;
        }
        if earlier_request {
            let (message, _) = store.enqueue_request(
                &captain,
                "Earlier work".into(),
                Vec::new(),
                Vec::new(),
                crate::delegation::Caller::User,
                None,
            )?;
            store.event(&json!({"kind":"modelItem","threadId":captain,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Earlier work"}]}}))?;
            store.event(
                &json!({"kind":"status","threadId":captain,"status":"running","turn":true}),
            )?;
            store.event(&json!({"kind":"item","threadId":captain,"item":{"id":"earlier-final","threadId":captain,"kind":"assistant","state":"complete","text":"Earlier work done"}}))?;
            store.event(&json!({"kind":"reply","threadId":captain}))?;
            store.event(&json!({"kind":"status","threadId":captain,"status":"idle"}))?;
            assert_eq!(
                store
                    .requests(&captain, crate::delegation::RequestState::Completed)?
                    .len(),
                1,
                "the earlier request completed"
            );
            assert!(
                store.current_caller(&captain)?.is_some(),
                "a completed request still names its caller"
            );
        }
        store.post_peer(&captain, &worker, None, PeerKind::Message, REPORT)?;
        captain
    };
    core.state.agent.wake_peer(&core, &captain)?;
    until(
        "the captain's turn to reach the model with the report",
        || {
            Ok(inputs
                .lock()
                .first()
                .is_some_and(|input| input.contains(REPORT)))
        },
    )
    .await?;
    assert!(core.state.store.lock().thread(&captain)?.peer_only);
    dispatch(
        &core,
        Actor::User,
        Action::StopAll {
            include_acting: true,
        },
    )
    .await?;
    until("Stop All to cut the turn short", || {
        let thread = core.state.store.lock().thread(&captain)?;
        Ok(thread.stopped_by_all && thread.interrupted_by_all && !thread.status.busy())
    })
    .await?;
    Ok((core, model, inputs, captain))
}

/// A worker's report reaches a captain, whose turn its peer events alone
/// started; Stop All cuts it short; Resume All starts it again as it began,
/// and the resumed turn's model request carries the report it was reading
/// (recorded in its history as it was handed over), with River Pilot's note. So
/// too for a captain that answered a request before: that completed
/// request is no caller for the peer-only turn's recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_all_continues_a_peer_only_turn_stop_all_cut_short() -> Result<()> {
    for (persistent, earlier_request) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let root = tempfile::tempdir()?;
        let (core, _model, inputs, captain) =
            captain_stopped_mid_report(root.path(), persistent, earlier_request).await?;
        let resumed = dispatch(&core, Actor::User, Action::ResumeAll).await?;
        assert_eq!(
            resumed["failures"],
            json!([]),
            "persistent {persistent}, earlier request {earlier_request}"
        );
        until("the resumed turn's model request", || {
            Ok(inputs.lock().len() >= 2)
        })
        .await?;
        let input = inputs.lock()[1].clone();
        assert!(
            input.contains(REPORT),
            "the report it was reading (persistent {persistent}, earlier request {earlier_request})"
        );
        assert!(
            input.contains("Resume has resumed you"),
            "River Pilot's note (persistent {persistent}, earlier request {earlier_request})"
        );
        let thread = core.state.store.lock().thread(&captain)?;
        assert!(!thread.stopped_by_all && !thread.queue_paused);
        assert!(thread.peer_only, "it runs as the first turn ran");
        core.state.agent.shutdown();
    }
    Ok(())
}

/// A Resume whose resumed turn cannot start (here a context window the
/// model no longer offers) is done all the same: Stop All's pause and
/// marks are released and its note posted, and the failed start settles
/// the thread Failed, with its error. So Resume reports no rejection (a
/// rejected Resume changes nothing), and Resume All counts the thread
/// resumed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_whose_turn_cannot_start_is_not_a_rejection() -> Result<()> {
    for all in [false, true] {
        let root = tempfile::tempdir()?;
        let (core, _model, _inputs, captain) =
            captain_stopped_mid_report(root.path(), false, false).await?;
        {
            let store = core.state.store.lock();
            let mut thread = store.thread(&captain)?;
            thread.context_window = Some(1);
            store.save_thread(&thread)?;
        }
        if all {
            let resumed = dispatch(&core, Actor::User, Action::ResumeAll).await?;
            assert_eq!(resumed["failures"], json!([]), "nothing rejected");
            assert_eq!(resumed["resumed"], json!(1), "the thread is resumed");
        } else {
            dispatch(
                &core,
                Actor::User,
                Action::Resume {
                    id: captain.clone(),
                    request: Uuid::new_v4().to_string(),
                },
            )
            .await
            .context("Resume reports no rejection")?;
        }
        let thread = core.state.store.lock().thread(&captain)?;
        assert!(
            !thread.stopped_by_all && !thread.interrupted_by_all && !thread.queue_paused,
            "Stop All's pause and marks are released (all: {all}): {thread:?}"
        );
        // Settled by the resumed wake, or, when another held the delivery
        // lock as it failed, once that holder lets it go.
        until("the failed start settles the thread", || {
            Ok(core.state.store.lock().thread(&captain)?.status == Status::Failed)
        })
        .await
        .with_context(|| format!("all: {all}"))?;
        assert_eq!(error_items(&core, &captain)?, 1, "its error (all: {all})");
        core.state.agent.shutdown();
    }
    Ok(())
}

/// Resume advances the thread's queue even when it is empty, and that
/// delivery holds the delivery lock a moment before it finds nothing (and
/// the interrupted turn's session, ending, may take it next). A resumed wake
/// that fails meanwhile cannot settle the thread (the lock's holder might be
/// a turn about to start), nor can the wake its own error report makes. So
/// the thread is woken again once the lock is free: the failure settles it
/// Failed, with its error, rather than leaving it Idle with its events and
/// nothing to wake them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_delivery_a_failed_resumed_wake_yielded_to_wakes_the_thread_again() -> Result<()> {
    for persistent in [false, true] {
        for all in [false, true] {
            let root = tempfile::tempdir()?;
            let (core, _model, _inputs, id) =
                captain_stopped_mid_report(root.path(), persistent, false).await?;
            {
                let store = core.state.store.lock();
                let mut thread = store.thread(&id)?;
                thread.context_window = Some(1);
                store.save_thread(&thread)?;
                assert!(store.queued(Some(&id))?.is_empty(), "nothing queued");
            }
            // Every earlier delivery is done: the next to take the lock is
            // the one Resume starts.
            drop(core.state.agent.lock_delivery(&id).await?);
            let (held, reached) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel::<()>();
            crate::agent::gate_hook::install(
                &id,
                "delivery",
                Box::new(move || {
                    held.send(()).expect("the wake waits");
                    released
                        .recv_timeout(Duration::from_secs(10))
                        .expect("the test releases the delivery");
                }),
            );
            crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
                hook.borrow_mut().replace(Box::new(move || {
                    reached
                        .recv_timeout(Duration::from_secs(10))
                        .expect("the empty delivery holds the lock");
                }));
            });
            let action = if all {
                Action::ResumeAll
            } else {
                Action::Resume {
                    id: id.clone(),
                    request: Uuid::new_v4().to_string(),
                }
            };
            let resumed = dispatch(&core, Actor::User, action).await;
            release.send(())?;
            let resumed = resumed.with_context(|| format!("Resume (all: {all})"))?;
            if all {
                assert_eq!(resumed["resumed"], json!(1), "resumed (all: {all})");
            }
            until("the failed start settles the thread", || {
                Ok(core.state.store.lock().thread(&id)?.status == Status::Failed)
            })
            .await
            .with_context(|| format!("persistent {persistent}, all {all}"))?;
            assert_eq!(
                error_items(&core, &id)?,
                1,
                "its error (persistent {persistent}, all {all})"
            );
            let thread = core.state.store.lock().thread(&id)?;
            assert!(
                !thread.active_turn && !core.state.agent.has_session(&id),
                "no turn (persistent {persistent}, all {all})"
            );
            core.state.agent.shutdown();
        }
    }
    Ok(())
}

/// A failed wake that yielded to the delivery lock's holder retries once the
/// lock is free. A drain begun in between holds that retry as it holds any
/// wake, and held work carries no Running mark: a stale one (here left from
/// before) settles the thread Idle, so heal waits on no turn that does not
/// exist. The drain's end wakes the thread like any held wake: a thread
/// repaired meanwhile starts a real turn, and one whose start still fails
/// settles Failed, with its error.
#[tokio::test]
async fn a_drain_holds_a_yielded_retry_without_a_running_mark() -> Result<()> {
    for stale_running in [false, true] {
        for repaired in [false, true] {
            let case = format!("stale Running: {stale_running}, repaired: {repaired}");
            let root = tempfile::tempdir()?;
            let (model, inputs) = recording_hanging_model()?;
            let core = core_with_model(root.path(), &model.url)?;
            let id = unstartable_with_peer_event(&core, "Yielded during a drain")?;
            if stale_running {
                let store = core.state.store.lock();
                let mut thread = store.thread(&id)?;
                thread.status = Status::Running;
                store.save_thread(&thread)?;
            }
            let holder = core.state.agent.lock_delivery(&id).await?;
            let (retried, retry) = oneshot::channel();
            crate::agent::gate_hook::install(
                &id,
                "yielded",
                Box::new(move || {
                    let _ = retried.send(());
                }),
            );
            assert!(
                core.state.agent.wake_peer(&core, &id).is_err(),
                "the start fails ({case})"
            );
            if repaired {
                let store = core.state.store.lock();
                let mut thread = store.thread(&id)?;
                thread.context_window = None;
                store.save_thread(&thread)?;
            }
            let drain = crate::agent::drain(&core);
            drop(holder);
            timeout(Duration::from_secs(10), retry)
                .await
                .with_context(|| format!("the retry runs ({case})"))??;
            {
                let thread = core.state.store.lock().thread(&id)?;
                assert!(
                    !(thread.status == Status::Running && !core.state.agent.has_session(&id)),
                    "no Running without a session while held ({case}): {:?}",
                    thread.status
                );
                assert!(
                    core.state.store.lock().has_pending_peers(&id)?,
                    "its events wait for the drain's end ({case})"
                );
                assert!(
                    inputs.lock().is_empty(),
                    "nothing starts while held ({case})"
                );
            }
            drop(drain);
            if repaired {
                until("the held wake's turn", || {
                    Ok(inputs.lock().iter().any(|input| input.contains("Update")))
                })
                .await
                .with_context(|| case.clone())?;
                assert!(core.state.agent.has_session(&id), "a real turn ({case})");
            } else {
                until("the held wake settles the thread", || {
                    Ok(core.state.store.lock().thread(&id)?.status == Status::Failed)
                })
                .await
                .with_context(|| case.clone())?;
                assert_eq!(error_items(&core, &id)?, 1, "its error ({case})");
            }
            core.state.agent.shutdown();
        }
    }
    Ok(())
}

/// Clearing the stale Running mark of a wake a drain holds changes only the
/// shown state: no turn ended, so a caller's request on the thread stays
/// open, and neither the caller nor a watcher is told the turn ended or
/// replied, with or without text written in that turn. The turn the drain's
/// end starts answers it.
#[tokio::test]
async fn a_cleared_running_mark_keeps_its_callers_request_open() -> Result<()> {
    for persistent in [false, true] {
        for wrote in [false, true] {
            let case = format!("persistent: {persistent}, wrote text: {wrote}");
            let root = tempfile::tempdir()?;
            let (model, inputs) = recording_hanging_model()?;
            let core = core_with_model(root.path(), &model.url)?;
            let id = unstartable_with_peer_event(&core, "Held with a caller")?;
            let (caller, watcher, request) = {
                let mut store = core.state.store.lock();
                let caller = create(&mut store, "Caller")?;
                let watcher = create(&mut store, "Watcher")?;
                for other in [&caller, &watcher] {
                    let mut thread = store.thread(other)?;
                    thread.hold = "the test drives this thread".into();
                    store.save_thread(&thread)?;
                }
                store.subscribe(&watcher, crate::delegation::WatchScope::Thread, Some(&id))?;
                let (message, _) = store.enqueue_request(
                    &id,
                    "Still working".into(),
                    Vec::new(),
                    Vec::new(),
                    Caller::Thread {
                        thread: caller.clone(),
                    },
                    None,
                )?;
                store.event(&json!({"kind":"modelItem","threadId":id,"item":{"type":"message","id":message.id,"role":"user","content":[{"type":"input_text","text":"Still working"}]}}))?;
                store.event(
                    &json!({"kind":"status","threadId":id,"status":"running","turn":true}),
                )?;
                if wrote {
                    store.event(&json!({"kind":"item","threadId":id,"item":{"id":"unfinished-text","threadId":id,"kind":"assistant","state":"complete","text":"Investigating; not ready yet."}}))?;
                }
                if persistent {
                    store.set_persistent(
                        &id,
                        Some(crate::model::Persistence {
                            tick_secs: 3600,
                            failures: 0,
                            last_failure: None,
                        }),
                    )?;
                }
                assert_eq!(store.requests(&id, RequestState::Active)?.len(), 1);
                (caller, watcher, message.id)
            };
            let holder = core.state.agent.lock_delivery(&id).await?;
            let (retried, retry) = oneshot::channel();
            crate::agent::gate_hook::install(
                &id,
                "yielded",
                Box::new(move || {
                    let _ = retried.send(());
                }),
            );
            assert!(
                core.state.agent.wake_peer(&core, &id).is_err(),
                "the start fails ({case})"
            );
            {
                let store = core.state.store.lock();
                let mut thread = store.thread(&id)?;
                thread.context_window = None;
                store.save_thread(&thread)?;
            }
            let drain = crate::agent::drain(&core);
            drop(holder);
            timeout(Duration::from_secs(10), retry)
                .await
                .with_context(|| format!("the retry runs ({case})"))??;
            {
                let store = core.state.store.lock();
                assert_ne!(
                    store.thread(&id)?.status,
                    Status::Running,
                    "the stale mark is cleared ({case})"
                );
                assert!(
                    store
                        .requests(&id, RequestState::Active)?
                        .iter()
                        .any(|active| active.id == request),
                    "the caller's request stays open ({case})"
                );
                let told = |recipient: &str| -> Result<usize> {
                    Ok(crate::store::rows(
                        &store.conn,
                        "SELECT json_quote(body) FROM peer_inbox WHERE recipient=?1",
                        [recipient],
                    )?
                    .len())
                };
                assert_eq!(told(&caller)?, 0, "the caller is told nothing ({case})");
                assert_eq!(told(&watcher)?, 0, "the watcher is told nothing ({case})");
            }
            drop(drain);
            until("the held wake's turn", || {
                Ok(inputs.lock().iter().any(|input| input.contains("Update")))
            })
            .await
            .with_context(|| case.clone())?;
            assert!(
                core.state
                    .store
                    .lock()
                    .requests(&id, RequestState::Active)?
                    .iter()
                    .any(|active| active.id == request),
                "the turn the drain's end starts answers it ({case})"
            );
            core.state.agent.shutdown();
        }
    }
    Ok(())
}

/// A held retry of a failed wake that yielded to its delivery lock's holder
/// clears the thread's stale Running mark once every holder is gone, however
/// many come in turn. Pinned: the retry has had the lock and let it go, a
/// second holder takes it before the retry checks (a real queue delivery
/// with nothing to deliver, holding an admission and the lock, or a bare
/// holder of the lock), and a drain begins, so the retry is held and the
/// second holder makes it leave the mark. That holder then ends without
/// starting a turn; the retry, still armed, clears the mark, and heal waits
/// on no turn that does not exist. The drain's end wakes the thread, whose
/// start still fails: Failed, with its error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_retry_clears_a_stale_mark_after_a_second_holder_ends() -> Result<()> {
    for queue_delivery in [true, false] {
        let case = if queue_delivery {
            "an empty queue delivery"
        } else {
            "a bare holder of the lock"
        };
        let root = tempfile::tempdir()?;
        let (model, inputs) = recording_hanging_model()?;
        let core = core_with_model(root.path(), &model.url)?;
        let id = unstartable_with_peer_event(&core, "A second holder")?;
        {
            let store = core.state.store.lock();
            assert!(store.queued(Some(&id))?.is_empty());
            let mut thread = store.thread(&id)?;
            thread.status = Status::Running;
            store.save_thread(&thread)?;
        }
        let first = core.state.agent.lock_delivery(&id).await?;
        let drain = Arc::new(parking_lot::Mutex::new(None));
        let bare = Arc::new(parking_lot::Mutex::new(None));
        let delivery = Arc::new(parking_lot::Mutex::new(None));
        let (at_gate, reached) = std::sync::mpsc::channel();
        let (go_on, proceed) = std::sync::mpsc::channel::<()>();
        if queue_delivery {
            crate::agent::gate_hook::install(
                &id,
                "delivery",
                Box::new(move || {
                    at_gate.send(()).expect("the test waits");
                    proceed
                        .recv_timeout(Duration::from_secs(15))
                        .expect("the test lets the delivery end");
                }),
            );
        }
        {
            let (core, id) = (core.clone(), id.clone());
            let (drain, bare, delivery) = (drain.clone(), bare.clone(), delivery.clone());
            crate::agent::gate_hook::install(
                &id.clone(),
                "yield-released",
                Box::new(move || {
                    if queue_delivery {
                        let (queue_core, queue_id) = (core.clone(), id.clone());
                        *delivery.lock() = Some(
                            std::thread::spawn(move || {
                                crate::queue::advance(
                                    &queue_core,
                                    &queue_id,
                                    None,
                                    Delivery::Queue,
                                    queue_core.state.agent.epochs(&queue_id),
                                )
                            })
                            .join()
                            .expect("the delivery spawns"),
                        );
                        reached
                            .recv_timeout(Duration::from_secs(15))
                            .expect("the delivery takes the lock");
                    } else {
                        *bare.lock() = Some(
                            core.state
                                .agent
                                .try_lock_delivery(&id)
                                .expect("the retry let the lock go"),
                        );
                    }
                    *drain.lock() = Some(crate::agent::drain(&core));
                }),
            );
        }
        let (gated, mut gates) = mpsc::unbounded_channel();
        for gate in ["yielded-again", "yielded"] {
            let gated = gated.clone();
            crate::agent::gate_hook::install(
                &id,
                gate,
                Box::new(move || {
                    let _ = gated.send(gate);
                }),
            );
        }
        assert!(
            core.state.agent.wake_peer(&core, &id).is_err(),
            "the start fails ({case})"
        );
        drop(first);
        timeout(Duration::from_secs(15), gates.recv())
            .await
            .with_context(|| format!("the retry meets the second holder ({case})"))?;
        assert!(drain.lock().is_some(), "a drain holds the retry ({case})");
        if queue_delivery {
            go_on.send(())?;
            let delivered = delivery.lock().take().context("the delivery's task")?;
            delivered.await??;
        } else {
            drop(bare.lock().take());
        }
        until(
            "the stale mark is cleared once the second holder ends",
            || Ok(core.state.store.lock().thread(&id)?.status != Status::Running),
        )
        .await
        .with_context(|| case.to_owned())?;
        assert!(!core.state.agent.has_session(&id), "no turn ({case})");
        assert_eq!(core.state.agent.admissions_in_flight(), 0, "{case}");
        assert!(
            core.state.store.lock().has_pending_peers(&id)?,
            "its events wait for the drain's end ({case})"
        );
        assert!(
            inputs.lock().is_empty(),
            "nothing starts while held ({case})"
        );
        drop(drain.lock().take());
        until("the drain's end settles the thread", || {
            Ok(core.state.store.lock().thread(&id)?.status == Status::Failed)
        })
        .await
        .with_context(|| case.to_owned())?;
        assert_eq!(error_items(&core, &id)?, 1, "its error ({case})");
        core.state.agent.shutdown();
    }
    Ok(())
}

/// The error a failed wake recorded, kept so a repeat of it while the thread
/// is still Failed records nothing more, goes once the thread's session
/// starts (here a message the user sends after fixing what failed) or the
/// thread is deleted: the daemon holds it only for threads whose last wake
/// failed.
#[tokio::test]
async fn a_failed_wakes_error_is_forgotten_once_the_thread_starts_or_is_deleted() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, inputs) = recording_hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let started = unstartable_with_peer_event(&core, "Starts later")?;
    let deleted = unstartable_with_peer_event(&core, "Deleted")?;
    for id in [&started, &deleted] {
        assert!(core.state.agent.wake_peer(&core, id).is_err());
        assert_eq!(core.state.store.lock().thread(id)?.status, Status::Failed);
        assert!(
            core.state.agent.wake_failure(id).is_some(),
            "the failure is recorded"
        );
    }
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&started)?;
        thread.context_window = None;
        store.save_thread(&thread)?;
    }
    dispatch(
        &core,
        Actor::User,
        Action::Send {
            id: started.clone(),
            request: None,
            prompt: "Go on".into(),
            skills: Vec::new(),
            attachments: Vec::new(),
            delivery: Delivery::Queue,
            page: None,
        },
    )
    .await?;
    until("the session starts", || {
        Ok(!inputs.lock().is_empty() && core.state.agent.has_session(&started))
    })
    .await?;
    assert_eq!(
        core.state.agent.wake_failure(&started),
        None,
        "a started session forgets it"
    );
    core.state
        .store
        .lock()
        .patch(json!({"id": deleted, "placement": "retired"}))?;
    dispatch(
        &core,
        Actor::User,
        Action::DeleteThread {
            id: deleted.clone(),
        },
    )
    .await?;
    assert_eq!(
        core.state.agent.wake_failure(&deleted),
        None,
        "a deleted thread's is forgotten"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A thread deleted while a wake's failing start is under way: the start's
/// settling finds it deleted and records nothing, so no failure is kept for
/// a thread that is gone (reviewer 641a1f56's interleaving).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thread_deleted_during_a_failing_start_keeps_no_wake_failure() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core_with_model(root.path(), "http://127.0.0.1:1/v1")?;
    let id = unstartable_with_peer_event(&core, "Deleted while its start fails")?;
    {
        let (core, id) = (core.clone(), id.clone());
        crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
            hook.borrow_mut().replace(Box::new(move || {
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        dispatch(
                            &core,
                            Actor::User,
                            Action::SetPlacement {
                                id: id.clone(),
                                placement: crate::model::Placement::Retired,
                            },
                        )
                        .await
                        .expect("retired");
                        dispatch(&core, Actor::User, Action::DeleteThread { id: id.clone() })
                            .await
                            .expect("deleted");
                    })
                });
            }))
        });
    }
    let _ = core.state.agent.wake_peer(&core, &id);
    assert!(core.state.store.lock().deleted(&id)?);
    assert_eq!(
        core.state.agent.wake_failure(&id),
        None,
        "a deleted thread keeps no wake failure"
    );
    assert_eq!(core.state.agent.admissions_in_flight(), 0);
    core.state.agent.shutdown();
    Ok(())
}

/// A failed peer wake leaves the Running mark of a turn shutdown cut short.
/// An earlier Send, admitted before the wake, starts its session while the
/// wake's own start fails; shutdown then begins after the wake has checked
/// for it, ending that Send's session but keeping its thread Running for the
/// next launch to resume. The wake's settling sees no session and must not
/// take the turn for none: it records no error and no Failed, so the next
/// launch finds the turn interrupted (reviewer fc135118's interleaving).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_wake_leaves_a_turn_shutdown_cut_short_running() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = create(
        &mut core.state.store.lock(),
        "An earlier Send, a later failed wake",
    )?;
    post_update(&core, &id)?;
    let (reached, at_session) = oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    crate::agent::gate_hook::install(
        &id,
        "send-session",
        Box::new(move || {
            let _ = reached.send(());
            released
                .recv_timeout(Duration::from_secs(15))
                .expect("the test releases the Send");
        }),
    );
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "Earlier send".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), at_session).await??;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.context_window = Some(1);
        store.save_thread(&thread)?;
    }
    let turn_requests = requests.clone();
    crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
        hook.borrow_mut().replace(Box::new(move || {
            release.send(()).expect("the Send waits");
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    timeout(Duration::from_secs(10), delivered)
                        .await
                        .expect("the Send in time")
                        .expect("its delivery task")
                        .expect("the earlier Send starts");
                    until("the earlier Send's turn reaches the model", || {
                        Ok(turn_requests.load(Ordering::SeqCst) == 1)
                    })
                    .await
                    .expect("the turn runs");
                })
            });
        }))
    });
    let stopping = core.clone();
    crate::agent::gate_hook::install(
        &id,
        "settle",
        Box::new(move || stopping.state.agent.shutdown()),
    );
    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the wake's start fails"
    );
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "the failed wake leaves the turn shutdown cut short"
    );
    assert_eq!(error_items(&core, &id)?, 0, "and records no error");
    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected,
        "the next launch finds the turn interrupted"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// As above, with the Send's session starting after the failed wake looked
/// for one. The wake's start fails while the Send waits for the thread's
/// start gate; the Send then reads the store before the wake's settling takes
/// its lock, and registers its session (which needs no store lock) only after
/// the settling found none, and hands its message over. Shutdown then ends
/// that session, and the Send's delivery, seeing shutdown, releases the
/// delivery lock with no store lock. (A shutdown before the hand-over makes
/// the delivery put the message back under the store's lock, which the
/// settling holds, so the settling finds the delivery lock held and yields.)
/// The settling, which then takes that lock, must read the shutdown again
/// rather than trust what it saw before: the thread stays Running with no
/// error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_wake_leaves_a_turn_shutdown_cut_short_after_its_check() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = create(
        &mut core.state.store.lock(),
        "A Send registering after the failed wake looked",
    )?;
    post_update(&core, &id)?;
    let (at_send, before_session) = oneshot::channel();
    let (send_on, send_released) = std::sync::mpsc::channel::<()>();
    crate::agent::gate_hook::install(
        &id,
        "send-session",
        Box::new(move || {
            let _ = at_send.send(());
            send_released
                .recv_timeout(Duration::from_secs(15))
                .expect("the test releases the Send");
        }),
    );
    let (at_register, before_register) = oneshot::channel();
    let (register_on, register_released) = std::sync::mpsc::channel::<()>();
    let (at_handed, before_stop_check) = oneshot::channel();
    let (handed_on, handed_released) = std::sync::mpsc::channel::<()>();
    crate::agent::gate_hook::install(
        &id,
        "handed-over",
        Box::new(move || {
            let _ = at_handed.send(());
            handed_released
                .recv_timeout(Duration::from_secs(15))
                .expect("the test lets the delivery go on");
        }),
    );
    let (_, _delivered) = crate::queue::submit(
        &core,
        &id,
        "Earlier send".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), before_session).await??;
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.context_window = Some(1);
        store.save_thread(&thread)?;
    }
    // The wake's own start passes the registration gate before it fails, so
    // the Send's hook goes in once that start has failed.
    let registering = id.clone();
    crate::agent::BEFORE_WAKE_SETTLES.with(|hook| {
        hook.borrow_mut().replace(Box::new(move || {
            crate::agent::gate_hook::install(
                &registering,
                "session-register",
                Box::new(move || {
                    let _ = at_register.send(());
                    register_released
                        .recv_timeout(Duration::from_secs(15))
                        .expect("the test lets the Send register");
                }),
            );
            send_on.send(()).expect("the Send waits");
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    timeout(Duration::from_secs(10), before_register)
                        .await
                        .expect("the Send reads the store in time")
                        .expect("the Send reaches registration");
                })
            });
        }))
    });
    let settling = core.clone();
    let settling_id = id.clone();
    crate::agent::gate_hook::install(
        &id,
        "settle-delivery",
        Box::new(move || {
            register_on.send(()).expect("the Send waits to register");
            let agent = &settling.state.agent;
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    timeout(Duration::from_secs(10), before_stop_check)
                        .await
                        .expect("the Send hands its message over in time")
                        .expect("the Send's delivery goes on");
                    assert!(agent.has_session(&settling_id), "the Send's session runs");
                    agent.shutdown();
                    handed_on.send(()).expect("the delivery waits");
                    until("the Send's delivery releases its lock", || {
                        Ok(agent.try_lock_delivery(&settling_id).is_some())
                    })
                    .await
                    .expect("the delivery ends");
                })
            });
        }),
    );
    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the wake's start fails"
    );
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "the failed wake leaves the turn shutdown cut short after its check"
    );
    assert_eq!(error_items(&core, &id)?, 0, "and records no error");
    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected,
        "the next launch finds the turn interrupted"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// And after: a Send that starts once a failed wake has settled its thread
/// Failed is a later turn of its own. Shutdown during it keeps its Running
/// mark, and the next launch resumes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_after_a_failed_wake_keeps_its_turn_through_shutdown() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = create(&mut core.state.store.lock(), "A Send after a failed wake")?;
    post_update(&core, &id)?;
    let window = {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        let window = thread.context_window;
        thread.context_window = Some(1);
        store.save_thread(&thread)?;
        window
    };
    assert!(
        core.state.agent.wake_peer(&core, &id).is_err(),
        "the wake's start fails"
    );
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Failed);
    {
        let store = core.state.store.lock();
        let mut thread = store.thread(&id)?;
        thread.context_window = window;
        store.save_thread(&thread)?;
    }
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "A later send".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    until("the Send's turn reaches the model", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    core.state.agent.shutdown();
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "shutdown keeps the later turn's mark"
    );
    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected,
        "the next launch finds it interrupted"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// An ended session's cleanup leaves a replacement's turn to shutdown. The
/// old session ends and its cleanup checks for shutdown; a peer wake then
/// starts a replacement session, whose turn runs, and shutdown ends it,
/// keeping the thread Running for the next launch. The old cleanup, going
/// on, finds no session at all: it must not take that for "not replaced" and
/// settle the thread Disconnected over the replacement's turn (reviewer
/// fc135118's interleaving).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_sessions_end_leaves_a_replacement_turn_shutdown_cut_short_running() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = create(&mut core.state.store.lock(), "Replaced before shutdown")?;
    let old = core.state.store.lock().thread(&id)?;
    assert!(
        core.state
            .agent
            .session(&core, &old, Some(core.state.agent.kill_epoch(&id)))?
            .is_some()
    );
    core.state.agent.end_admission(&id);
    let delivery = core.state.agent.lock_delivery(&id).await?;
    let (checked, reached) = oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    crate::agent::gate_hook::install(
        &id,
        "finish",
        Box::new(move || {
            let _ = checked.send(());
            released
                .recv_timeout(Duration::from_secs(15))
                .expect("the test lets the old cleanup go on");
        }),
    );
    core.state.agent.drop_session(&id);
    timeout(Duration::from_secs(10), reached).await??;
    post_update(&core, &id)?;
    core.state.agent.wake_peer(&core, &id)?;
    until("the replacement's turn reaches the model", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Running);
    assert!(core.state.agent.has_session(&id));
    core.state.agent.shutdown();
    drop(delivery);
    release.send(())?;
    until("both sessions' cleanup", || {
        Ok(core.runtime().metrics().num_alive_tasks() == 0)
    })
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "the old cleanup leaves the replacement's turn shutdown cut short"
    );
    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected,
        "the next launch finds it interrupted"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// As above, with the replacement starting after the old cleanup has found
/// itself not replaced. The cleanup holds the delivery lock, but a peer wake
/// takes none: it starts a session whose turn runs, and shutdown ends it,
/// keeping the thread Running. The old cleanup, going on, must not write
/// Disconnected over that turn (reviewer 5701eded's interleaving).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_sessions_end_leaves_a_turn_started_after_its_decision_to_shutdown() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = create(
        &mut core.state.store.lock(),
        "Replaced after the cleanup decided",
    )?;
    let old = core.state.store.lock().thread(&id)?;
    assert!(
        core.state
            .agent
            .session(&core, &old, Some(core.state.agent.kill_epoch(&id)))?
            .is_some()
    );
    core.state.agent.end_admission(&id);
    let (checked, reached) = oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    crate::agent::gate_hook::install(
        &id,
        "finish-decided",
        Box::new(move || {
            let _ = checked.send(());
            released
                .recv_timeout(Duration::from_secs(15))
                .expect("the test lets the old cleanup go on");
        }),
    );
    core.state.agent.drop_session(&id);
    timeout(Duration::from_secs(10), reached).await??;
    assert!(
        core.state.agent.try_lock_delivery(&id).is_none(),
        "the old cleanup holds the delivery lock"
    );
    assert!(!core.state.agent.has_session(&id));
    post_update(&core, &id)?;
    core.state.agent.wake_peer(&core, &id)?;
    until("the replacement's turn reaches the model", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Running);
    core.state.agent.shutdown();
    release.send(())?;
    until("both sessions' cleanup", || {
        Ok(core.runtime().metrics().num_alive_tasks() == 0)
    })
    .await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "the old cleanup leaves the turn that started after its decision"
    );
    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected,
        "the next launch finds it interrupted"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// An ended session's cleanup whose Disconnected write fails reports the
/// failure only once it has released the store and handles locks: reporting
/// takes the store's lock, so reporting inside the hold would deadlock the
/// ending session (reviewer 5701eded's fault probe). A trigger rejects only
/// that write; a bounded runtime shutdown turns a deadlock into a failure
/// rather than a hung harness.
#[test]
fn a_failed_disconnect_write_releases_the_store_before_reporting() -> Result<()> {
    let root = tempfile::tempdir()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let observed = runtime.block_on(async {
        let core = core(root.path())?;
        let id = create(&mut core.state.store.lock(), "Cleanup persistence failure")?;
        running(&mut core.state.store.lock(), &id)?;
        core.state.store.lock().conn.execute_batch(
            "CREATE TRIGGER reject_disconnect BEFORE INSERT ON events
             WHEN json_extract(NEW.body, '$.kind') = 'status'
               AND json_extract(NEW.body, '$.status') = 'disconnected'
             BEGIN SELECT RAISE(ABORT, 'injected disconnect persistence failure'); END;",
        )?;
        let (sender, receiver) = mpsc::channel(1);
        drop(sender);
        let task = core.runtime().spawn(forward(
            core.clone(),
            id,
            999,
            0,
            128_000,
            100_000,
            receiver,
        ));
        let ended = timeout(Duration::from_secs(2), task).await;
        let completed = matches!(ended, Ok(Ok(())));
        // Other tasks take the store briefly (the report itself, among
        // them); a deadlock holds it for good.
        let store_available = until("the store is free", || {
            Ok(core.state.store.try_lock().is_some())
        })
        .await
        .is_ok();
        eprintln!(
            "failed disconnect: forward_completed={completed}, store_available={store_available}"
        );
        Ok::<_, anyhow::Error>((completed, store_available))
    });
    runtime.shutdown_timeout(Duration::from_millis(100));
    let (completed, store_available) = observed?;
    assert!(completed, "error reporting deadlocked the ending session");
    assert!(
        store_available,
        "error reporting left the shared store locked"
    );
    Ok(())
}

/// Seed 254 of `stop_all_interleavings_keep_the_invariants`, which found a
/// Resume whose resumed turn could not start reported as a rejection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_all_interleavings_seed_254() -> Result<()> {
    interleave(254, 20).await.context("seed 254")
}

/// A Stop right after Resume All resumed a peer-only turn holds the thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_resume_all_holds_a_resumed_peer_only_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, _model, inputs, captain) =
        captain_stopped_mid_report(root.path(), false, false).await?;
    dispatch(&core, Actor::User, Action::ResumeAll).await?;
    until("the resumed turn's model request", || {
        Ok(inputs.lock().len() >= 2)
    })
    .await?;
    dispatch(
        &core,
        Actor::User,
        Action::Stop {
            id: captain.clone(),
        },
    )
    .await?;
    until("the Stop to end the turn", || {
        Ok(!core.state.store.lock().thread(&captain)?.status.busy())
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let thread = core.state.store.lock().thread(&captain)?;
    assert!(thread.queue_paused && thread.stopped_by_user, "{thread:?}");
    assert_eq!(inputs.lock().len(), 2, "nothing starts after the Stop");
    core.state.agent.shutdown();
    Ok(())
}

/// Stop All cuts a captain's peer-only turn short, River Pilot restarts, and
/// Resume All in the new process starts it again with the report.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_all_after_a_restart_continues_a_peer_only_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, captain) = {
        let (core, _model, _inputs, captain) =
            captain_stopped_mid_report(root.path(), false, false).await?;
        core.state.agent.shutdown();
        (core, captain)
    };
    let (model, inputs) = recording_hanging_model()?;
    let core = restart(core, root.path(), &model.url).await?;
    assert!(
        core.state.store.lock().thread(&captain)?.stopped_by_all,
        "it stays stopped"
    );
    let resumed = dispatch(&core, Actor::User, Action::ResumeAll).await?;
    assert_eq!(resumed["failures"], json!([]));
    until("the resumed turn's model request", || {
        Ok(!inputs.lock().is_empty())
    })
    .await?;
    let input = inputs.lock()[0].clone();
    assert!(input.contains(REPORT), "the report it was reading");
    assert!(
        input.contains("Resume has resumed you"),
        "River Pilot's note"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A persistent captain Stop All cut short in a peer-only turn, retired
/// after Resume All sampled it and before Resume All reached it: Resume All
/// reports it, and leaves Stop All's pause and marks as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_all_rejects_a_peer_only_thread_retired_since_it_sampled_it() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, _model, _inputs, captain) =
        captain_stopped_mid_report(root.path(), true, false).await?;
    let (reached, release) = crate::action::action_pause::install(&captain, "sampled");
    let resuming = {
        let core = core.clone();
        tokio::spawn(async move { dispatch(&core, Actor::User, Action::ResumeAll).await })
    };
    timeout(Duration::from_secs(5), reached).await??;
    dispatch(
        &core,
        Actor::User,
        Action::SetPlacement {
            id: captain.clone(),
            placement: crate::model::Placement::Retired,
        },
    )
    .await?;
    let before = core.state.store.lock().thread(&captain)?;
    let _ = release.send(());
    let result = timeout(Duration::from_secs(10), resuming).await???;
    let after = core.state.store.lock().thread(&captain)?;
    core.state.agent.shutdown();
    assert_eq!(result["resumed"], 0, "{result}");
    assert_eq!(
        result["failures"].as_array().map(Vec::len),
        Some(1),
        "{result}"
    );
    assert_eq!(
        (
            after.queue_paused,
            after.stopped_by_all,
            after.interrupted_by_all
        ),
        (
            before.queue_paused,
            before.stopped_by_all,
            before.interrupted_by_all
        ),
        "a rejected Resume changes nothing"
    );
    Ok(())
}

/// What a window hears on `river-pilot-event` as a sent message starts a turn: the
/// message's own item, then the reply's. A window takes items from that
/// stream and from the change log; a message heard only from the change log
/// reaches a window that hears the stream first (a linked host's) after the
/// reply it started.
#[tokio::test]
async fn a_window_hears_a_sent_message_before_its_reply() -> Result<()> {
    #[derive(Default)]
    struct Heard(parking_lot::Mutex<Vec<Value>>);
    impl Events for Heard {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            if name == "river-pilot-event" {
                self.0.lock().push(payload);
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let (model, _) = completes_first_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Sent to")?;
    drop(store);
    let quiet = core_with_model(root.path(), &model.url)?;
    let heard = Arc::new(Heard::default());
    let core = Core::new(quiet.state.clone(), heard.clone(), Arc::new(NoopPlatform));
    let (request, delivered) = crate::queue::submit(
        &core,
        &id,
        "Hello".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    until("the reply", || {
        Ok(core.state.store.lock().item(&id, "answer")?.is_some())
    })
    .await?;
    let items: Vec<(String, String)> = heard
        .0
        .lock()
        .iter()
        .filter(|event| event["kind"] == "item")
        .map(|event| {
            (
                event["item"]["kind"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                event["item"]["id"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let user = items
        .iter()
        .position(|(kind, item)| kind == "user" && *item == request);
    let reply = items.iter().position(|(_, item)| item == "answer");
    assert!(reply.is_some(), "the reply is heard: {items:?}");
    assert!(
        user.is_some_and(|user| Some(user) < reply),
        "the message is heard before its reply: {items:?}"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// A held wake's clear of a stale mark leaves the mark of a turn shutdown cut
/// short. A Send claims its message, marking its thread Running, and pauses
/// before registering its session; a drain is taken, and a peer wake it holds
/// finds the thread Running with no session. Before the clear takes the
/// delivery lock, the Send registers and hands its message over, shutdown ends
/// its session, and its delivery, seeing shutdown, releases the lock with no
/// store lock. The clear, which then takes that lock, must check again rather
/// than trust what it saw: the thread stays Running for the next launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_wakes_clear_leaves_a_turn_shutdown_cut_short_running() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (model, _requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    let id = create(
        &mut core.state.store.lock(),
        "A Send registering while a held wake clears",
    )?;
    post_update(&core, &id)?;
    let (at_register, before_register) = oneshot::channel();
    let (register_on, register_released) = std::sync::mpsc::channel::<()>();
    crate::agent::gate_hook::install(
        &id,
        "session-register",
        Box::new(move || {
            let _ = at_register.send(());
            register_released
                .recv_timeout(Duration::from_secs(15))
                .expect("the test lets the Send register");
        }),
    );
    let (at_handed, before_stop_check) = oneshot::channel();
    let (handed_on, handed_released) = std::sync::mpsc::channel::<()>();
    crate::agent::gate_hook::install(
        &id,
        "handed-over",
        Box::new(move || {
            let _ = at_handed.send(());
            handed_released
                .recv_timeout(Duration::from_secs(15))
                .expect("the test lets the delivery go on");
        }),
    );
    let (_, _delivered) = crate::queue::submit(
        &core,
        &id,
        "Earlier send".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), before_register).await??;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "the Send's claim marks the thread Running"
    );
    assert!(!core.state.agent.has_session(&id));
    let drain = crate::agent::drain(&core);
    let clearing = core.clone();
    let clearing_id = id.clone();
    crate::agent::gate_hook::install(
        &id,
        "clear-delivery",
        Box::new(move || {
            register_on.send(()).expect("the Send waits to register");
            let agent = &clearing.state.agent;
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    timeout(Duration::from_secs(10), before_stop_check)
                        .await
                        .expect("the Send hands its message over in time")
                        .expect("the Send's delivery goes on");
                    assert!(agent.has_session(&clearing_id), "the Send's session runs");
                    agent.shutdown();
                    handed_on.send(()).expect("the delivery waits");
                    until(
                        "the Send's delivery releases its lock and admission",
                        || {
                            Ok(agent.try_lock_delivery(&clearing_id).is_some()
                                && agent.admissions_in_flight() == 0)
                        },
                    )
                    .await
                    .expect("the delivery ends");
                })
            });
        }),
    );
    core.state.agent.wake_peer(&core, &id)?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Running,
        "the held wake's clear leaves the turn shutdown cut short"
    );
    drop(drain);
    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    assert_eq!(
        core.state.store.lock().thread(&id)?.status,
        Status::Disconnected,
        "the next launch finds it interrupted"
    );
    core.state.agent.shutdown();
    Ok(())
}

/// Starts a turn that asks for a tool's approval, so its thread is Waiting
/// with a busy session, after an earlier question the turn left unanswered.
/// Returns the core, the thread, the earlier question, the approval's task
/// and the model, which keeps the turn waiting while it lives.
async fn waiting_on_an_approval_after_a_question(
    root: &std::path::Path,
    events: impl FnOnce(Arc<crate::agent::Agent>, String) -> Arc<dyn Events>,
) -> Result<(
    Core,
    String,
    String,
    tokio::task::JoinHandle<bool>,
    ModelServer,
)> {
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root, &model.url)?;
    let id = create(&mut core.state.store.lock(), "Dismiss an older question")?;
    let question = core
        .state
        .store
        .lock()
        .ask_question(
            &id,
            json!({"questions":[{"question":"An earlier question"}]}),
        )?
        .id;
    let events = events(core.state.agent.clone(), question.clone());
    let core = Core::new(core.state.clone(), events, Arc::new(NoopPlatform));
    let (_, delivered) = crate::queue::submit(
        &core,
        &id,
        "A newer turn".into(),
        Vec::new(),
        Vec::new(),
        Delivery::Now,
        RequestOrigin::Send {
            request: None,
            from: None,
        },
        core.state.agent.epochs(&id),
    )?;
    timeout(Duration::from_secs(10), delivered).await???;
    until("the newer turn reaches its model", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    let approval_core = core.clone();
    let approval_id = id.clone();
    let approval_epoch = core.state.agent.kill_epoch(&id);
    let approval = tokio::spawn(async move {
        crate::agent::with_session_for_test(&approval_id, approval_epoch, async {
            approval_core
                .state
                .agent
                .tool_approval(
                    &approval_core,
                    &approval_id,
                    river_pilot_harness::Approval {
                        id: "approval".into(),
                        call_id: "approval-call".into(),
                        tool: "bash".into(),
                        arguments: json!({"command":"printf test"}),
                        class: river_pilot_harness::Class::Shell,
                    },
                )
                .await
        })
        .await
    });
    until("the approval marks the running turn Waiting", || {
        Ok(core.state.store.lock().thread(&id)?.status == Status::Waiting)
    })
    .await?;
    assert!(core.state.agent.is_busy(&id));
    Ok((core, id, question, approval, model))
}

/// Dismissing an older question while shutdown ends the newer turn that
/// waits on an approval leaves that turn's mark: the thread stays Waiting, so
/// the next launch finds the turn interrupted. Before, the dismissal read the
/// session gone and wrote Idle over it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dismissing_a_question_leaves_a_turn_shutdown_cut_short() -> Result<()> {
    struct ShutDownOnDismiss {
        agent: Arc<crate::agent::Agent>,
        question: String,
    }
    impl Events for ShutDownOnDismiss {
        fn emit(&self, name: &str, payload: Value) -> Result<()> {
            if name == "river-pilot-event"
                && payload["item"]["id"] == self.question
                && payload["item"]["request"]["dismissed"] == true
            {
                self.agent.shutdown();
            }
            Ok(())
        }
    }
    let root = tempfile::tempdir()?;
    let (core, id, question, approval, _model) =
        waiting_on_an_approval_after_a_question(root.path(), |agent, question| {
            Arc::new(ShutDownOnDismiss { agent, question })
        })
        .await?;
    crate::queue::dismiss_question(&core, &id, &question, core.state.agent.epochs(&id))?;
    assert!(core.state.agent.shutting_down());
    approval.abort();
    let _ = approval.await;
    let after_dismissal = core.state.store.lock().thread(&id)?.status;
    let core = reopen(core, root.path(), "http://127.0.0.1:1/v1").await?;
    let after_restart = core.state.store.lock().thread(&id)?.status;
    core.state.agent.shutdown();
    assert_eq!(
        (after_dismissal, after_restart),
        (Status::Waiting, Status::Disconnected),
        "dismissal must not erase the newer turn's shutdown recovery mark",
    );
    Ok(())
}

/// The same, with shutdown between the dismissal's check of the thread and
/// its write: the last check, made with the write in one hold of the handles
/// lock (`unless_turn_live`), finds shutdown begun and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dismissing_a_question_checks_for_shutdown_with_its_write() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (core, id, question, approval, _model) =
        waiting_on_an_approval_after_a_question(root.path(), |_, _| Arc::new(Silent)).await?;
    let agent = core.state.agent.clone();
    crate::agent::gate_hook::install(
        &id,
        "dismiss-settle",
        Box::new(move || {
            agent.shutdown();
        }),
    );
    // The turn is busy when the dismissal begins: only the gate's shutdown
    // ends it.
    crate::queue::dismiss_question(&core, &id, &question, core.state.agent.epochs(&id))?;
    assert!(core.state.agent.shutting_down());
    approval.abort();
    let _ = approval.await;
    assert_eq!(core.state.store.lock().thread(&id)?.status, Status::Waiting);
    Ok(())
}

/// River Pilot whose settings did not load runs closed (`app::start_closed`): an
/// interrupted thread does not resume, and a message sent waits in its
/// thread's queue, reaching no model.
#[tokio::test]
async fn river_pilot_running_closed_resumes_nothing_and_starts_no_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let interrupted = create(&mut store, "Interrupted")?;
    running(&mut store, &interrupted)?;
    let id = create(&mut store, "Sent while closed")?;
    drop(store);
    let (model, requests) = hanging_model()?;
    let core = core_with_model(root.path(), &model.url)?;
    crate::app::start_closed(&core);
    let held = send(&core, &id)?;
    waits_in_the_queue(&core, &id, 1)?;
    assert_eq!(crate::agent::running_turns(&core)?, 0);
    let recovery = core
        .state
        .store
        .lock()
        .queued(Some(&interrupted))?
        .into_iter()
        .filter(|message| message.interrupted_at.is_some())
        .count();
    assert_eq!(recovery, 0, "the interrupted thread was resumed");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "a turn reached the model"
    );
    core.state.agent.shutdown();
    held.await??;
    Ok(())
}
