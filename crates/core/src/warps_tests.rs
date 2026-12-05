use std::{future::Future, path::Path, pin::Pin, sync::Arc};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State, WeakCore},
    config::Config,
    model::Workspace,
    peers::Peer,
    session::{Request, handle_in},
    store::Store,
};

struct Silent;

impl Events for Silent {
    fn emit(&self, _: &str, _: Value) -> Result<()> {
        Ok(())
    }
}

fn core(root: &Path) -> Result<Core> {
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
    Ok(Core::new(
        Arc::new(state),
        Arc::new(Silent),
        Arc::new(NoopPlatform),
    ))
}

fn host(core: &Core) -> String {
    core.state.store.lock().host.clone()
}

/// A link to another daemon, which answers each call as its session
/// handler answers a linked daemon.
struct Link {
    to: WeakCore,
    from: String,
}

impl crate::peers::Session for Link {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(async move {
            let to = self.to.upgrade().context("the linked daemon is gone")?;
            handle_in(&to, Actor::Peer(self.from.clone()), request, None).await
        })
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"state": "connected"})
    }
}

/// Links `from` to `to`, which `from` lists under `name`.
fn link(from: &Core, to: &Core, name: &str) -> Result<()> {
    from.state.peers.register(Arc::new(Peer::new(
        host(to),
        name.into(),
        Arc::new(Link {
            to: to.downgrade(),
            from: host(from),
        }),
    )))
}

/// A hub with a thread in warp `Crew`, linked to a laptop named `mac`
/// whose default folder is `folder` and which holds a replica of that
/// thread and its warp, as a synced link leaves it.
fn linked(hub_root: &Path, mac_root: &Path, folder: &Path) -> Result<(Core, Core, String)> {
    let hub = core(hub_root)?;
    let mac = core(mac_root)?;
    mac.state.config.lock().default_workspace = folder.to_string_lossy().into_owned();
    let caller = Uuid::new_v4().to_string();
    let thread = {
        let mut store = hub.state.store.lock();
        store.create(
            &caller,
            "Chief of Staff",
            Workspace {
                cwd: "/home/hub/code/repo".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let warp = store.create_warp("Crew")?;
        store.assign_warp(&caller, Some(&warp.id))?;
        let mut thread = store.thread(&caller)?;
        thread.delegate = true;
        store.save_thread(&thread)?;
        mac.state.store.lock().save_warp(&warp)?;
        thread
    };
    mac.state.store.lock().replica_put_thread(&thread)?;
    link(&hub, &mac, "mac")?;
    link(&mac, &hub, "hub")?;
    Ok((hub, mac, caller))
}

#[tokio::test]
async fn a_spawn_naming_a_linked_host_creates_the_thread_on_that_host() -> Result<()> {
    let (hub_root, mac_root, folder) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
    let spawned = crate::warps::execute(
        &hub,
        &caller,
        json!({"op": "spawn", "title": "Mac worker", "prompt": "Open the on-call hub", "host": "mac"}),
    )
    .await?;
    let id = spawned["id"]
        .as_str()
        .context("the spawn names its thread")?;
    let thread = mac.state.store.lock().thread(id)?;
    assert_eq!(thread.host, host(&mac), "the laptop owns the thread");
    assert!(
        mac.state.store.lock().owns(&thread),
        "the laptop's daemon runs it"
    );
    assert_eq!(
        thread.cwd,
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(folder.path())?)
            .to_string_lossy(),
        "with no cwd the thread starts in the laptop's default folder, not the caller's path"
    );
    assert_eq!(thread.parent.as_deref(), Some(caller.as_str()));
    assert_eq!(
        thread.warp,
        hub.state.store.lock().thread(&caller)?.warp,
        "the thread joins its caller's warp"
    );
    let prompts: Vec<String> = mac
        .state
        .store
        .lock()
        .queued(Some(id))?
        .into_iter()
        .map(|message| message.prompt)
        .collect();
    assert_eq!(prompts, ["Open the on-call hub"]);
    let hub_store = hub.state.store.lock();
    if let Ok(copy) = hub_store.thread(id) {
        assert!(
            !hub_store.owns(&copy),
            "the hub holds at most a replica of a thread it asked another host to start"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_spawn_with_a_cwd_resolves_it_on_the_named_host() -> Result<()> {
    let (hub_root, mac_root, folder) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
    let project = folder.path().join("project");
    fs_err::create_dir_all(&project)?;
    let mac_id = host(&mac);
    let spawned = crate::warps::execute(
        &hub,
        &caller,
        json!({"op": "spawn", "title": "Mac worker", "prompt": "Work here", "host": mac_id, "cwd": project, "relationship": "top_level"}),
    )
    .await?;
    let thread = mac.state.store.lock().thread(
        spawned["id"]
            .as_str()
            .context("the spawn names its thread")?,
    )?;
    assert_eq!(
        thread.cwd,
        river_pilot_installer::ipc::strip_windows_verbatim(fs_err::canonicalize(&project)?)
            .to_string_lossy(),
        "a host named by id takes a path on that host"
    );
    assert_eq!(thread.parent, None, "a top-level spawn has no parent");
    Ok(())
}

#[tokio::test]
async fn a_spawn_naming_an_unlinked_host_fails_and_creates_nothing() -> Result<()> {
    let (hub_root, mac_root, folder) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
    let before = (
        hub.state.store.lock().threads()?.len(),
        mac.state.store.lock().threads()?.len(),
    );
    let error = crate::warps::execute(
        &hub,
        &caller,
        json!({"op": "spawn", "title": "Worker", "prompt": "Anything", "host": "desktop"}),
    )
    .await
    .expect_err("an unlinked host cannot take a spawn");
    assert!(
        error.to_string().contains("desktop"),
        "the error names the host it could not reach: {error:#}"
    );
    assert_eq!(
        before,
        (
            hub.state.store.lock().threads()?.len(),
            mac.state.store.lock().threads()?.len(),
        )
    );
    Ok(())
}
