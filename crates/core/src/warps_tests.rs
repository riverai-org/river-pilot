use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State, WeakCore},
    config::Config,
    model::{Placement, RuntimeEvent, Status, Workspace},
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

/// Puts the caller in `linked` on `model`, gives the hub one provider,
/// `hub-gateway`, and the laptop another, `gateway`, that lists `served`.
async fn providers_apart(
    hub: &Core,
    mac: &Core,
    caller: &str,
    model: &str,
    served: &[&str],
) -> Result<()> {
    providers_on(hub, mac, caller, model, &["gateway"], served).await
}

/// `providers_apart` with the laptop's providers named `targets`, the
/// first of which lists `served`.
async fn providers_on(
    hub: &Core,
    mac: &Core,
    caller: &str,
    model: &str,
    targets: &[&str],
    served: &[&str],
) -> Result<()> {
    let provider = |id: &str| {
        crate::provider::Provider::new(
            id,
            crate::provider::Api::Responses,
            "http://127.0.0.1:9/v1",
            river_pilot_harness::Credential::Token(format!("{id}-key")),
        )
    };
    hub.state.config.lock().providers = vec![provider("hub-gateway")];
    let thread = {
        let store = hub.state.store.lock();
        let mut thread = store.thread(caller)?;
        thread.model = model.to_owned();
        store.save_thread(&thread)?;
        thread
    };
    mac.state.store.lock().replica_put_thread(&thread)?;
    let config = {
        let mut config = mac.state.config.lock();
        config.providers = targets.iter().map(|id| provider(id)).collect();
        config.clone()
    };
    let listed: Vec<Value> = served
        .iter()
        .map(|id| json!({"id": format!("{}/{id}", targets[0])}))
        .collect();
    mac.state.catalog.relist(&config, &listed, &[]).await;
    Ok(())
}

/// The model of the thread the caller in `linked` spawns on the laptop,
/// naming no model.
async fn spawned_model(hub: &Core, mac: &Core, caller: &str) -> Result<String> {
    let spawned = crate::warps::execute(
        hub,
        caller,
        json!({"op": "spawn", "title": "Mac worker", "prompt": "Work", "host": "mac"}),
    )
    .await?;
    let id = spawned["id"]
        .as_str()
        .context("the spawn names its thread")?;
    Ok(mac.state.store.lock().thread(id)?.model)
}

/// A spawn that omits `model` inherits the caller's. On another host whose
/// providers differ, the caller's `<provider>/<model>` names a provider that
/// host lacks; the thread runs on that exact model id at a provider there,
/// not on a reference its only provider would be sent whole.
#[tokio::test]
async fn a_spawn_on_another_host_inherits_the_callers_model_as_that_host_names_it() -> Result<()> {
    let (hub_root, mac_root, folder) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
    providers_apart(
        &hub,
        &mac,
        &caller,
        "hub-gateway/gemini-4-neon",
        &["gemini-4-neon-preview", "gemini-4-neon"],
    )
    .await?;
    assert_eq!(
        spawned_model(&hub, &mac, &caller).await?,
        "gateway/gemini-4-neon"
    );
    Ok(())
}

/// With nothing listed there, the laptop cannot tell which provider serves
/// the model: the thread takes that model id at its only provider, and
/// requests carry the caller's model id whole, even one whose first
/// segment names that provider, never the hub's provider-qualified one.
#[tokio::test]
async fn a_spawn_on_a_host_that_lists_nothing_inherits_the_model_at_its_only_provider() -> Result<()>
{
    for (target, caller_model, inherited, sent) in [
        (
            "gateway",
            "hub-gateway/gemini-4-neon",
            "gateway/gemini-4-neon",
            "gemini-4-neon",
        ),
        (
            "vendor",
            "hub-gateway/vendor/model-1",
            "vendor/vendor/model-1",
            "vendor/model-1",
        ),
    ] {
        let (hub_root, mac_root, folder) = (
            tempfile::tempdir()?,
            tempfile::tempdir()?,
            tempfile::tempdir()?,
        );
        let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
        providers_on(&hub, &mac, &caller, caller_model, &[target], &[]).await?;
        let model = spawned_model(&hub, &mac, &caller).await?;
        assert_eq!(model, inherited);
        let config = mac.state.config.lock().clone();
        let route = mac.state.catalog.route(&config, &model).await?;
        assert_eq!(
            (route.provider.id.as_str(), route.model.as_str()),
            (target, sent)
        );
    }
    Ok(())
}

/// With several providers there and nothing listed, a model id routing
/// would read as one of them is refused rather than sent to the wrong
/// provider; any other id stands alone.
#[tokio::test]
async fn a_spawn_on_a_host_with_several_unlisted_providers_keeps_ids_routing_cannot_misread()
-> Result<()> {
    for (caller_model, inherited) in [
        ("hub-gateway/gemini-4-neon", Some("gemini-4-neon")),
        ("hub-gateway/vendor/model-1", None),
    ] {
        let (hub_root, mac_root, folder) = (
            tempfile::tempdir()?,
            tempfile::tempdir()?,
            tempfile::tempdir()?,
        );
        let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
        providers_on(
            &hub,
            &mac,
            &caller,
            caller_model,
            &["gateway", "vendor"],
            &[],
        )
        .await?;
        let before = mac.state.store.lock().threads()?.len();
        let spawned = spawned_model(&hub, &mac, &caller).await;
        match inherited {
            Some(inherited) => assert_eq!(spawned?, inherited),
            None => {
                let error = format!("{:#}", spawned.expect_err("the id would route to vendor"));
                assert!(error.contains("pass model"), "{error}");
                assert_eq!(before, mac.state.store.lock().threads()?.len());
            }
        }
    }
    Ok(())
}

/// A model id with a slash in it names no provider of the caller's host,
/// so it is inherited as it is, even where its last segment is listed.
#[tokio::test]
async fn a_spawn_on_another_host_keeps_a_model_id_with_a_slash() -> Result<()> {
    let (hub_root, mac_root, folder) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
    providers_apart(&hub, &mac, &caller, "vendor/model-1", &["model-1"]).await?;
    assert_eq!(spawned_model(&hub, &mac, &caller).await?, "vendor/model-1");
    Ok(())
}

#[tokio::test]
async fn a_spawn_on_a_host_that_serves_no_such_model_fails_and_creates_nothing() -> Result<()> {
    let (hub_root, mac_root, folder) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let (hub, mac, caller) = linked(hub_root.path(), mac_root.path(), folder.path())?;
    providers_apart(
        &hub,
        &mac,
        &caller,
        "hub-gateway/gemini-4-neon",
        &["gemini-4-neon-preview"],
    )
    .await?;
    let before = mac.state.store.lock().threads()?.len();
    let error = spawned_model(&hub, &mac, &caller)
        .await
        .expect_err("no provider on the laptop lists the caller's model");
    let error = format!("{error:#}");
    assert!(
        error.contains("\"gemini-4-neon\"")
            && error.contains("\"hub-gateway\"")
            && error.contains("pass model"),
        "the error names the model and how to choose another: {error}"
    );
    assert_eq!(before, mac.state.store.lock().threads()?.len());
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

fn thread_in(core: &Core, title: &str) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    core.state.store.lock().create(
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

fn status(core: &Core, id: &str, status: Status) {
    crate::agent::emit(
        core,
        id,
        RuntimeEvent::Status {
            status,
            turn: status == Status::Running,
            failed_on: None,
        },
    );
}

/// Waiting threads read their targets without the store's write lock and
/// wake on the commit that settles them, not on a poll.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn warp_wait_reads_without_the_store_lock_and_wakes_on_commit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let core = core(root.path())?;
    let mut waits = Vec::new();
    let mut workers = Vec::new();
    for index in 0..10 {
        let caller = thread_in(&core, &format!("Coordinator {index}"))?;
        let worker = thread_in(&core, &format!("Worker {index}"))?;
        {
            let store = core.state.store.lock();
            let mut thread = store.thread(&caller)?;
            thread.delegate = true;
            store.save_thread(&thread)?;
        }
        status(&core, &worker, Status::Running);
        let (waiter, target) = (core.clone(), worker.clone());
        waits.push(tokio::spawn(async move {
            crate::warps::execute(
                &waiter,
                &caller,
                json!({"op": "wait", "threads": [target], "timeout_minutes": 1}),
            )
            .await
            .map(|_| Instant::now())
        }));
        workers.push(worker);
    }
    let busy = thread_in(&core, "Unrelated")?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    core.state.store.reset();
    for turn in 0..20 {
        crate::agent::emit(
            &core,
            &busy,
            RuntimeEvent::Item {
                item: Box::new(serde_json::from_value(json!({
                    "id": format!("note-{turn}"), "threadId": busy, "kind": "assistant",
                    "state": "complete", "text": "Unrelated work",
                }))?),
            },
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let waiting: Vec<String> = core
        .state
        .store
        .sites()
        .into_keys()
        .filter(|site| site.contains("warps.rs"))
        .collect();
    assert!(
        waiting.is_empty(),
        "waiting took the store lock at {waiting:?}"
    );
    assert!(waits.iter().all(|wait| !wait.is_finished()));
    let mut settled = Vec::new();
    for worker in &workers {
        status(&core, worker, Status::Idle);
        settled.push(Instant::now());
    }
    for (wait, settled) in waits.into_iter().zip(settled) {
        let woke = tokio::time::timeout(Duration::from_secs(10), wait).await???;
        let latency = woke.saturating_duration_since(settled);
        assert!(
            latency < Duration::from_millis(200),
            "a wait woke {latency:?} after its thread settled"
        );
    }
    Ok(())
}

/// Moving one Retired thread among thousands rewrites only that thread:
/// it takes a position between its new neighbours.
#[test]
fn a_retired_move_rewrites_only_the_moved_thread() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path())?;
    let template = Uuid::new_v4().to_string();
    store.create(
        &template,
        "Template",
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
    store.conn.execute(
        "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<2849)
         INSERT INTO threads(id,body) SELECT printf('retired-%04d',x), json_set(threads.body,'$.id',printf('retired-%04d',x),'$.placement','retired','$.position',x) FROM n, threads WHERE threads.id=?1",
        [&template],
    )?;
    fn order(store: &Store) -> Result<Vec<String>> {
        let mut retired: Vec<_> = store
            .threads()?
            .into_iter()
            .filter(|thread| thread.placement == Placement::Retired)
            .collect();
        retired.sort_by_key(|thread| thread.position);
        Ok(retired.into_iter().map(|thread| thread.id).collect())
    }
    fn moved(store: &mut Store, expected: &mut Vec<String>, id: &str, index: usize) -> Result<()> {
        let changed: Vec<String> = store
            .reorder(id, index, None)?
            .into_iter()
            .map(|thread| thread.id)
            .collect();
        assert_eq!(changed, [id], "moving {id} to {index}");
        expected.retain(|other| other != id);
        expected.insert(index, id.to_owned());
        assert_eq!(order(store)?, *expected);
        Ok(())
    }
    let mut expected = order(&store)?;
    assert_eq!(expected.len(), 2_850);
    moved(&mut store, &mut expected, "retired-2849", 0)?;
    moved(&mut store, &mut expected, "retired-0000", 2_849)?;
    moved(&mut store, &mut expected, "retired-1000", 0)?;
    moved(&mut store, &mut expected, "retired-2000", 2_849)?;
    moved(&mut store, &mut expected, "retired-1500", 1)?;
    moved(&mut store, &mut expected, "retired-1600", 2_848)?;
    let fresh = Uuid::new_v4().to_string();
    store.create(
        &fresh,
        "Retiring",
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
    store.patch(json!({"id": fresh, "placement": "retired"}))?;
    expected.push(fresh.clone());
    assert_eq!(order(&store)?, expected);
    moved(&mut store, &mut expected, "retired-0500", 2_849)?;
    moved(&mut store, &mut expected, &fresh, 0)?;
    Ok(())
}

#[test]
fn retired_slots_stay_distinct_increasing_and_within_i64() {
    use crate::warps::retired_slots;
    let check = |positions: &[i64], most_changed: usize| {
        let slots = retired_slots(positions);
        assert!(
            slots.windows(2).all(|pair| pair[0] < pair[1]),
            "{positions:?} -> {slots:?}"
        );
        let changed = slots
            .iter()
            .zip(positions)
            .filter(|(slot, position)| slot != position)
            .count();
        assert!(changed <= most_changed, "{positions:?} -> {slots:?}");
    };
    check(&[i64::MAX, i64::MIN, 0], 2);
    check(&[1, 2, i64::MIN], 1);
    check(&[i64::MAX, i64::MIN + 1, i64::MIN + 2], 1);
    check(&[i64::MIN + 1, i64::MIN + 2, i64::MIN], 1);
    check(&[i64::MAX, i64::MAX - 2, i64::MAX - 1], 1);
    check(&[i64::MIN, i64::MIN + 1, i64::MAX, i64::MAX - 1], 2);
    check(&[5, 5, 5, 5], 3);
    check(&[i64::MAX, i64::MAX, i64::MAX], 3);
    check(&[0, 1, 2, 3, 9, 4, 5, 6, 7, 8], 6);
    check(&[0, 1024, 3, 2048], 1);
    let gapped: Vec<i64> = (0..2_850).map(|index| index * 1024).collect();
    let mut middle = gapped.clone();
    let last = middle.pop().unwrap_or_default();
    middle.insert(1_400, last);
    check(&middle, 1);
}
