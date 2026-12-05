use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::{Action, Actor},
    app::{Core, Events, Install, NoopPlatform, Platform, State, WeakCore},
    config::Config,
    model::Workspace,
    peers::Peer,
    session::{Request, handle, handle_in},
    store::Store,
};
use tokio::sync::Notify;

/// The owner's event sink: every event it emits reaches the hub's replica
/// as the link would deliver it.
struct Relay {
    owner: String,
    hub: OnceLock<WeakCore>,
}

impl Events for Relay {
    fn emit(&self, name: &str, payload: Value) -> Result<()> {
        let Some(hub) = self.hub.get().and_then(WeakCore::upgrade) else {
            return Ok(());
        };
        crate::replica::apply(&hub, &self.owner, name, &payload)
    }
}

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

/// The hub's window: focus as the app last reported it, showing the
/// daemon's selection.
#[derive(Default)]
struct Window {
    focused: AtomicBool,
}

impl Platform for Window {
    fn show_notification(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&crate::notify::NotificationTarget>,
    ) {
    }

    fn set_badge(&self, _: Option<i64>) {}

    fn keep_awake(&self, _: bool, _: bool) {}

    fn open_url(&self, url: &str) -> Result<()> {
        bail!("No desktop to open {url} in")
    }

    fn open_path(&self, path: &Path) -> Result<()> {
        bail!("No desktop to open {} in", path.display())
    }

    fn is_focused(&self) -> bool {
        self.focused.load(Ordering::SeqCst)
    }

    fn window_focused(&self) -> bool {
        self.is_focused()
    }

    fn set_focused(&self, focused: bool, _: Option<&str>) {
        self.focused.store(focused, Ordering::SeqCst);
    }
}

fn core(
    store: Store,
    root: &Path,
    events: Arc<dyn Events>,
    platform: Arc<dyn Platform>,
) -> Result<Core> {
    let state = State::new(
        Install {
            root: root.to_path_buf(),
            resource_dir: root.to_path_buf(),
            system_config_dir: root.to_path_buf(),
            version: "test".into(),
        },
        store,
        Config::default(),
        None,
    )?;
    Ok(Core::new(Arc::new(state), events, platform))
}

/// The hub's end of the link: each request runs on the owner as a linked
/// peer's would, and the owner's instance is the one it says at hello.
/// While `holding`, a mark-read waits for `release` before it reaches the
/// owner.
struct Session {
    owner: Core,
    hub: String,
    holding: AtomicBool,
    read_left: Notify,
    release: Notify,
    read_done: Notify,
}

impl crate::peers::Session for Session {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let read = matches!(
                request,
                Request::Act {
                    action: Action::SetUnread { .. }
                }
            );
            if read && self.holding.load(Ordering::SeqCst) {
                self.read_left.notify_one();
                self.release.notified().await;
            }
            let answer = handle_in(&self.owner, Actor::Peer(self.hub.clone()), request, None).await;
            if read {
                self.read_done.notify_one();
            }
            answer
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({})
    }

    fn instance(&self) -> String {
        self.owner.state.peers.instance.lock().clone()
    }
}

/// The owner finishes a turn that answers a human request, which marks
/// the thread unread there, and publishes the thread.
fn reply(owner: &Core, thread: &str) -> Result<()> {
    {
        let mut store = owner.state.store.lock();
        let request = store.enqueue(thread, "Do work".into(), vec![], vec![])?;
        store.event(&json!({"kind":"modelItem","threadId":thread,"item":{"type":"message","id":request.id,"role":"user","content":[]}}))?;
        store.event(&json!({"kind":"status","threadId":thread,"status":"running","turn":true}))?;
        let item = Uuid::new_v4().to_string();
        store.event(&json!({"kind":"item","threadId":thread,"item":{
            "id":item,"threadId":thread,"kind":"assistant","state":"complete","text":"Work ready"
        }}))?;
        store
            .event(&json!({"kind":"reply","threadId":thread,"inputId":request.id,"itemId":item}))?;
        store.event(&json!({"kind":"status","threadId":thread,"status":"idle"}))?;
    }
    let thread = owner.state.store.lock().thread(thread)?;
    crate::warps::emit_threads(owner, std::slice::from_ref(&thread))
}

fn unread(core: &Core, thread: &str) -> Result<bool> {
    Ok(core.state.store.lock().thread(thread)?.unread)
}

async fn settles(core: &Core, thread: &str, expected: bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while unread(core, thread)? != expected {
        if Instant::now() > deadline {
            let host = core.state.store.lock().host.clone();
            bail!("{thread} on {host} never became unread={expected}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

async fn act(core: &Core, action: Action) -> Result<Value> {
    handle(core, Actor::User, Request::Act { action }).await
}

async fn focus(core: &Core, focused: bool, thread: &str) -> Result<Value> {
    handle(
        core,
        Actor::User,
        Request::Focus {
            focused,
            thread: Some(thread.into()),
        },
    )
    .await
}

/// A hub linked to the VM that owns `thread`, which the hub replicates.
struct Linked {
    hub: Core,
    vm: Core,
    thread: String,
    session: Arc<Session>,
    #[expect(
        dead_code,
        reason = "keeps both stores' directories until the test ends"
    )]
    roots: [tempfile::TempDir; 2],
}

fn linked() -> Result<Linked> {
    let hub_root = tempfile::tempdir()?;
    let vm_root = tempfile::tempdir()?;
    let hub = core(
        Store::open(hub_root.path())?,
        hub_root.path(),
        Arc::new(Silent),
        Arc::new(Window::default()),
    )?;
    let vm_store = Store::open(vm_root.path())?;
    let relay = Arc::new(Relay {
        owner: vm_store.host.clone(),
        hub: OnceLock::new(),
    });
    let vm = core(
        vm_store,
        vm_root.path(),
        relay.clone(),
        Arc::new(NoopPlatform),
    )?;
    let thread = Uuid::new_v4().to_string();
    let replica = {
        let mut store = vm.state.store.lock();
        store.create(
            &thread,
            "Unread on a hub",
            Workspace {
                cwd: vm_root.path().to_string_lossy().into_owned(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.thread(&thread)?
    };
    hub.state.store.lock().replica_put_thread(&replica)?;
    let hub_host = hub.state.store.lock().host.clone();
    let session = Arc::new(Session {
        owner: vm.clone(),
        hub: hub_host,
        holding: AtomicBool::new(false),
        read_left: Notify::new(),
        release: Notify::new(),
        read_done: Notify::new(),
    });
    hub.state.peers.register(Arc::new(Peer::new(
        replica.host.clone(),
        "vm-ada".into(),
        session.clone(),
    )))?;
    if relay.hub.set(hub.downgrade()).is_err() {
        bail!("the relay already reaches a hub");
    }

    Ok(Linked {
        hub,
        vm,
        thread,
        session,
        roots: [hub_root, vm_root],
    })
}

/// A thread the VM owns, shown on a hub: viewing it there reads it on the
/// owner, so it stays read until a newer reply, and Mark as unread on the
/// hub is the owner's state too.
#[tokio::test(flavor = "multi_thread")]
async fn a_hub_viewing_a_peer_thread_reads_it_on_its_owner_and_marks_stick() -> Result<()> {
    let linked = linked()?;
    let hub = &linked.hub;
    let vm = &linked.vm;
    let thread = linked.thread.clone();
    reply(vm, &thread)?;
    assert!(
        unread(vm, &thread)?,
        "a finished reply is unread on its owner"
    );
    assert!(unread(hub, &thread)?, "the hub copies the owner's unread");

    act(
        hub,
        Action::SelectThread {
            id: Some(thread.clone()),
        },
    )
    .await?;
    focus(hub, true, &thread).await?;
    settles(hub, &thread, false).await?;
    assert!(
        !unread(vm, &thread)?,
        "viewing on the hub reads the owner's thread"
    );

    focus(hub, false, &thread).await?;
    reply(vm, &thread)?;
    assert!(
        unread(vm, &thread)?,
        "a newer reply is unread again on the owner"
    );
    assert!(
        unread(hub, &thread)?,
        "a newer reply is unread again on the hub"
    );

    focus(hub, true, &thread).await?;
    settles(hub, &thread, false).await?;
    assert!(!unread(vm, &thread)?);

    act(
        hub,
        Action::SetUnread {
            id: thread.clone(),
            unread: true,
            seen: None,
        },
    )
    .await?;
    assert!(
        unread(vm, &thread)?,
        "Mark as unread on the hub reaches the owner"
    );
    assert!(unread(hub, &thread)?);
    let owned = vm.state.store.lock().thread(&thread)?;
    crate::warps::emit_threads(vm, std::slice::from_ref(&owned))?;
    assert!(
        unread(hub, &thread)?,
        "the owner's next event keeps the mark"
    );
    Ok(())
}

async fn signalled(notify: &Notify, what: &str) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), notify.notified())
        .await
        .map_err(|_| anyhow::anyhow!("{what} never happened"))
}

async fn view(hub: &Core, thread: &str) -> Result<()> {
    act(
        hub,
        Action::SelectThread {
            id: Some(thread.to_owned()),
        },
    )
    .await?;
    focus(hub, true, thread).await?;
    Ok(())
}

/// The hub views the thread and its read is held on the way to the owner,
/// which runs `meanwhile` and then answers it. Returns whether the owner
/// still has the thread unread.
async fn read_held_while(linked: &Linked, meanwhile: impl FnOnce() -> Result<()>) -> Result<bool> {
    let session = &linked.session;
    session.holding.store(true, Ordering::SeqCst);
    view(&linked.hub, &linked.thread).await?;
    signalled(&session.read_left, "the hub's read leaving").await?;
    meanwhile()?;
    session.release.notify_one();
    signalled(&session.read_done, "the owner answering the read").await?;
    unread(&linked.vm, &linked.thread)
}

/// The owner daemon restarts: a new process with a new instance.
fn restart(vm: &Core) {
    *vm.state.peers.instance.lock() = Uuid::new_v4().to_string();
}

/// A reply the owner writes after the hub's read left is newer than
/// anything the hub showed, so the owner keeps the thread unread.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_written_after_the_hubs_read_left_stays_unread() -> Result<()> {
    let linked = linked()?;
    reply(&linked.vm, &linked.thread)?;
    let unread_on_owner = read_held_while(&linked, || reply(&linked.vm, &linked.thread)).await?;
    assert!(
        unread_on_owner,
        "a reply the hub never showed stays unread on the owner"
    );
    assert!(
        unread(&linked.hub, &linked.thread)?,
        "and on the hub's copy"
    );
    Ok(())
}

/// A row from before the owner counted its raises reads as count 0, so a
/// reply after the read left still keeps the thread unread.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_an_uncounted_row_still_keeps_a_newer_reply_unread() -> Result<()> {
    let linked = linked()?;
    let uncounted = {
        let store = linked.vm.state.store.lock();
        let mut row = store.thread(&linked.thread)?;
        row.unread = true;
        row.unread_rev = None;
        store.save_thread(&row)?;
        row
    };
    linked
        .hub
        .state
        .store
        .lock()
        .replica_put_thread(&uncounted)?;
    let unread_on_owner = read_held_while(&linked, || reply(&linked.vm, &linked.thread)).await?;
    assert!(
        unread_on_owner,
        "a reply after a read of an uncounted row stays unread"
    );
    Ok(())
}

/// A read leaves with the bound it was made with when the window showed the
/// row, even when a newer reply reached the hub's replica before it is
/// sent: the owner keeps that newer reply unread.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_names_the_row_shown_not_a_newer_one() -> Result<()> {
    let linked = linked()?;
    let (hub, vm) = (&linked.hub, &linked.vm);
    let thread = linked.thread.clone();
    reply(vm, &thread)?;
    let shown = hub.state.store.lock().thread(&thread)?.unread_rev;
    let read = crate::badge::OwnerRead {
        thread: thread.clone(),
        seen: Some(crate::action::Seen {
            unread_rev: shown.unwrap_or(0),
            instance: vm.state.peers.instance.lock().clone(),
        }),
    };
    reply(vm, &thread)?;
    assert!(
        hub.state.store.lock().thread(&thread)?.unread_rev > shown,
        "the newer reply reached the hub's replica before the read is sent"
    );
    crate::badge::deliver(hub, read).await;
    assert!(
        unread(vm, &thread)?,
        "a read keeps the bound of the row the window showed"
    );
    Ok(())
}

/// The owner restarts with its count reset while the hub's read is on its
/// way: the count the read names was the old process's, so the new one
/// keeps the thread unread.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_bounded_against_an_owner_that_restarted_keeps_the_thread_unread() -> Result<()> {
    let linked = linked()?;
    let (vm, thread) = (&linked.vm, &linked.thread);
    for _ in 0..3 {
        reply(vm, thread)?;
    }
    let unread_on_owner = read_held_while(&linked, || {
        restart(vm);
        {
            let store = vm.state.store.lock();
            let mut row = store.thread(thread)?;
            row.unread_rev = None;
            store.save_thread(&row)?;
        }
        reply(vm, thread)
    })
    .await?;
    assert!(
        unread_on_owner,
        "a read bounded against the old owner process clears nothing"
    );
    Ok(())
}
