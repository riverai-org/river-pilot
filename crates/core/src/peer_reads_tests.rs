use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    action::Actor,
    app::{Core, Events, Install, NoopPlatform, State},
    config::Config,
    model::Workspace,
    peers::Peer,
    session::{Request, handle, handle_in},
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

#[derive(Clone, Copy, PartialEq)]
enum Link {
    Up,
    Offline,
    Hangs,
    Unregistered,
}

/// The hub's end of a link to `owner`: each request runs on the owner's
/// daemon as a linked peer's would.
struct Session {
    owner: Core,
    hub: String,
    link: Link,
    requests: Option<Arc<AtomicUsize>>,
}

impl crate::peers::Session for Session {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        if let Some(requests) = &self.requests {
            requests.fetch_add(1, Ordering::SeqCst);
        }
        Box::pin(async move {
            if self.link == Link::Hangs {
                std::future::pending::<()>().await;
            }
            handle_in(&self.owner, Actor::Peer(self.hub.clone()), request, None).await
        })
    }

    fn connected(&self) -> bool {
        self.link != Link::Offline
    }

    fn state(&self) -> Value {
        json!({})
    }
}

struct Hosts {
    _roots: [tempfile::TempDir; 3],
    hub: Core,
    vm: Core,
    thread: String,
    plan: Value,
    cwd: String,
}

/// A hub linked to `vm-ada`, which owns a thread with a plan and a
/// document in its workspace; the hub holds the thread as a replica.
fn hosts(link: Link) -> Result<Hosts> {
    let hub_root = tempfile::tempdir()?;
    let vm_root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let hub = core(hub_root.path())?;
    let vm = core(vm_root.path())?;
    let cwd = workspace.path().to_string_lossy().into_owned();
    fs_err::write(workspace.path().join("NOTES.md"), "# On the VM\n")?;
    let thread = Uuid::new_v4().to_string();
    let plan = {
        let mut store = vm.state.store.lock();
        store.create(
            &thread,
            "River Pilot sharing plan",
            Workspace {
                cwd: cwd.clone(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        store.create_plan(
            &thread,
            json!({"name":"Share threads","overview":"Two hosts","plan":"Forward reads"}),
        )?
    };
    let replica = vm.state.store.lock().thread(&thread)?;
    hub.state.store.lock().replica_put_thread(&replica)?;
    if link != Link::Unregistered {
        link_to(&hub, &vm, "vm-ada", link)?;
    }
    Ok(Hosts {
        _roots: [hub_root, vm_root, workspace],
        hub,
        vm,
        thread,
        plan,
        cwd,
    })
}

fn link_to(hub: &Core, owner: &Core, name: &str, link: Link) -> Result<()> {
    link_to_counted(hub, owner, name, link, None)
}

fn link_to_counted(
    hub: &Core,
    owner: &Core,
    name: &str,
    link: Link,
    requests: Option<Arc<AtomicUsize>>,
) -> Result<()> {
    let host = owner.state.store.lock().host.clone();
    let hub_host = hub.state.store.lock().host.clone();
    hub.state.peers.register(Arc::new(Peer::new(
        host,
        name.into(),
        Arc::new(Session {
            owner: owner.clone(),
            hub: hub_host,
            link,
            requests,
        }),
    )))
}

async fn workflow(core: &Core, thread: &str, operation: &str, input: Value) -> Result<Value> {
    handle(
        core,
        Actor::User,
        Request::Workflow {
            thread_id: thread.into(),
            operation: operation.into(),
            input: Some(input),
        },
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hub_lists_peer_plan_summaries_only_when_asked_and_reads_the_body_by_id() -> Result<()>
{
    let hosts = hosts(Link::Up)?;
    let id = hosts.plan["id"].as_str().unwrap();

    let index = workflow(&hosts.hub, "", "plans", json!({"summaries": true})).await?;
    assert!(index.get("threads").is_none() && index.get("warps").is_none());
    let listed = &index["plans"][0];
    assert_eq!(listed["id"], id);
    assert_eq!(listed["title"], "Share threads");
    assert!(listed.get("text").is_none(), "{listed}");
    assert!(!index.to_string().contains("Forward reads"));

    let older_window = workflow(&hosts.hub, "", "plans", json!({})).await?;
    assert_eq!(older_window["plans"][0]["text"], "Forward reads");

    let plan = workflow(&hosts.hub, "", "plan", json!({"id": id})).await?;
    assert_eq!(plan["text"], "Forward reads");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_hub_opens_and_edits_a_peer_threads_plan_and_document() -> Result<()> {
    let hosts = hosts(Link::Up)?;
    let id = hosts.plan["id"].as_str().unwrap();
    assert!(
        hosts.hub.state.reader.lock().plan(id)?.is_null(),
        "the hub holds no copy of the plan"
    );

    let plan = workflow(&hosts.hub, "", "plan", json!({"id": id})).await?;
    assert_eq!(plan["title"], "Share threads");
    assert_eq!(plan["threadId"], hosts.thread.as_str());

    let index = workflow(&hosts.hub, "", "plans", json!({})).await?;
    assert_eq!(index["unreachable"], json!([]));
    let listed: Vec<&str> = index["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plan| plan["id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, [id]);

    let revision = plan["revision"].as_u64().unwrap();
    workflow(
        &hosts.hub,
        &hosts.thread,
        "update_plan",
        json!({"id": id, "revision": revision, "name": "Share every thread"}),
    )
    .await?;
    assert_eq!(
        hosts.vm.state.reader.lock().plan(id)?["title"],
        "Share every thread",
        "the edit landed on the owner"
    );
    let plan = workflow(&hosts.hub, "", "plan", json!({"id": id})).await?;
    assert_eq!(plan["title"], "Share every thread");
    let revisions = workflow(&hosts.hub, &hosts.thread, "revisions", json!({"id": id})).await?;
    assert!(
        revisions.as_array().is_some_and(|all| all.len() >= 2),
        "{revisions}"
    );

    let vm_host = hosts.vm.state.store.lock().host.clone();
    let document = handle(
        &hosts.hub,
        Actor::User,
        Request::ReadDocument {
            path: "NOTES.md".into(),
            cwd: hosts.cwd.clone(),
            host: Some(vm_host),
        },
    )
    .await?;
    assert_eq!(document["content"], "# On the VM\n");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_owner_is_named_never_not_found() -> Result<()> {
    for link in [Link::Offline, Link::Hangs] {
        let hosts = hosts(link)?;
        let id = hosts.plan["id"].as_str().unwrap();
        let started = std::time::Instant::now();
        let error = crate::peer_reads::plan(&hosts.hub, id, Duration::from_millis(100))
            .await
            .expect_err("an unreachable owner is an error");
        assert!(started.elapsed() < Duration::from_secs(2));
        let message = format!("{error:#}");
        assert!(message.contains("vm-ada unreachable"), "{message}");
        assert!(message.starts_with(crate::link::LINK_ERROR), "{message}");

        let index = crate::peer_reads::plans(&hosts.hub, Duration::from_millis(100), false).await?;
        assert_eq!(index["plans"], json!([]));
        assert_eq!(index["unreachable"][0]["name"], "vm-ada", "{index:#}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    let hosts = hosts(Link::Offline)?;
    let id = hosts.plan["id"].as_str().unwrap();
    let error = workflow(
        &hosts.hub,
        &hosts.thread,
        "update_plan",
        json!({"id": id, "revision": hosts.plan["revision"], "name": "Lost"}),
    )
    .await
    .expect_err("an edit for an offline owner fails");
    assert!(
        format!("{error:#}").contains("vm-ada is offline"),
        "{error:#}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hub_copy_of_a_moved_threads_plan_defers_to_the_owner() -> Result<()> {
    let hosts = hosts(Link::Up)?;
    let id = hosts.plan["id"].as_str().unwrap();
    let mut stale = hosts.plan.clone();
    stale["title"] = json!("Left behind");
    hosts.hub.state.store.lock().conn.execute(
        "INSERT INTO artifacts(id,thread_id,body) VALUES(?1,?2,?3)",
        rusqlite::params![id, hosts.thread, stale.to_string()],
    )?;
    let plan = workflow(&hosts.hub, "", "plan", json!({"id": id})).await?;
    assert_eq!(plan["title"], "Share threads");
    let index = workflow(&hosts.hub, "", "plans", json!({})).await?;
    let titles: Vec<&str> = index["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|plan| plan["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Share threads"]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_owner_not_yet_linked_after_a_restart_is_named() -> Result<()> {
    let hosts = hosts(Link::Unregistered)?;
    let id = hosts.plan["id"].as_str().unwrap();
    let vm_host = hosts.vm.state.store.lock().host.clone();
    let error = workflow(&hosts.hub, "", "plan", json!({"id": id}))
        .await
        .expect_err("a known owner without a link is not a missing plan");
    assert!(
        format!("{error:#}").contains(&format!("{} unreachable", &vm_host[..8])),
        "{error:#}"
    );
    let index = workflow(&hosts.hub, "", "plans", json!({})).await?;
    assert_eq!(index["unreachable"][0]["name"], &vm_host[..8]);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_former_owners_copy_never_stands_in_for_the_owner() -> Result<()> {
    for link in [Link::Up, Link::Offline] {
        let hosts = hosts(link)?;
        let id = hosts.plan["id"].as_str().unwrap();
        let former_root = tempfile::tempdir()?;
        let former = core(former_root.path())?;
        {
            let mut store = former.state.store.lock();
            store.replica_put_thread(&hosts.vm.state.store.lock().thread(&hosts.thread)?)?;
            let mut stale = hosts.plan.clone();
            stale["title"] = json!("Left behind");
            store.conn.execute(
                "INSERT INTO artifacts(id,thread_id,body) VALUES(?1,?2,?3)",
                rusqlite::params![id, hosts.thread, stale.to_string()],
            )?;
        }
        link_to(&hosts.hub, &former, "mac-mini", Link::Up)?;
        let index = workflow(&hosts.hub, "", "plans", json!({})).await?;
        assert!(
            index["plans"]
                .as_array()
                .unwrap()
                .iter()
                .all(|plan| plan["title"] != "Left behind"),
            "{index:#}"
        );
        let answer = workflow(&hosts.hub, "", "plan", json!({"id": id})).await;
        match link {
            Link::Up => assert_eq!(answer?["title"], "Share threads"),
            _ => {
                let error = answer.expect_err("the owner is offline");
                assert!(
                    format!("{error:#}").contains("vm-ada unreachable"),
                    "{error:#}"
                );
            }
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn read_activity_gives_a_thread_acting_for_the_user_every_active_plan() -> Result<()> {
    let hosts = hosts(Link::Up)?;
    let vm_plan = hosts.plan["id"].as_str().unwrap().to_owned();
    let built = hosts.plan["revision"].as_u64().unwrap();
    {
        let mut store = hosts.vm.state.store.lock();
        store.mark_plan_built(&vm_plan, built, "build-request")?;
        let revised = store.update_plan(
            &hosts.thread,
            json!({"id": vm_plan, "revision": built, "plan": "Forward reads, then writes"}),
        )?;
        assert_eq!(
            revised["builtRevision"], built,
            "a revision keeps the revision Build started"
        );
    }
    let workspace = || Workspace {
        cwd: hosts.cwd.clone(),
        repository: None,
        branch: None,
        head: None,
        dirty: false,
        observed_at: String::new(),
        remote: None,
    };
    let [chief, worker, owner] = ["Chief of Staff", "Worker", "Local owner"].map(|title| {
        let id = Uuid::new_v4().to_string();
        hosts
            .hub
            .state
            .store
            .lock()
            .create(&id, title, workspace())
            .map(|_| id)
    });
    let (chief, worker, owner) = (chief?, worker?, owner?);
    let local_plan = {
        let mut store = hosts.hub.state.store.lock();
        store.set_delegate(&chief, true)?;
        for id in [&chief, &worker] {
            store.event(&json!({"kind":"status","threadId":id,"status":"running","turn":true}))?;
        }
        store.create_plan(
            &owner,
            json!({"name":"Local plan","overview":"On the hub","plan":"# Local"}),
        )?
    };
    let window = json!({"from":"2000-01-01T00:00:00Z","to":"2100-01-01T00:00:00Z"});

    let report =
        crate::workflow::execute(&hosts.hub, &chief, "activity", window.clone(), true).await?;
    let plans = report["plans"]["plans"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let by_id = |id: &str| plans.iter().find(|plan| plan["id"] == id).cloned();
    let remote = by_id(&vm_plan).expect("the peer's plan is listed");
    assert_eq!(remote["owner"], "River Pilot sharing plan", "{remote}");
    assert_eq!(remote["revision"], built + 1);
    assert_eq!(remote["builtRevision"], built);
    let local = by_id(local_plan["id"].as_str().unwrap()).expect("the hub's plan is listed");
    assert_eq!(local["owner"], "Local owner");
    assert!(local["builtRevision"].is_null());

    let report = crate::workflow::execute(&hosts.hub, &worker, "activity", window, true).await?;
    assert!(
        report.get("plans").is_none(),
        "a thread that does not act for the user gets no plan index: {report}"
    );
    let listed = |report: &Value| {
        report["threads"]
            .as_array()
            .expect("threads are listed")
            .iter()
            .find(|thread| thread["id"] == worker)
            .expect("the caller is listed")
            .clone()
    };
    let before = listed(&report);
    assert!(before.get("instructions").is_none() && before.get("scratchpad").is_none());
    let seq = before["lastSeq"].as_i64().expect("a transcript cursor");
    // A message that lands in the transcript moves the cursor; nothing else
    // about the thread (its title, its use) does.
    hosts.hub.state.store.lock().event(&json!({
        "threadId": worker, "kind": "item",
        "item": {"id": "later", "threadId": worker, "kind": "user", "text": "please summarize"}
    }))?;
    let after = listed(
        &crate::workflow::execute(
            &hosts.hub,
            &worker,
            "activity",
            json!({"from":"2000-01-01T00:00:00Z","to":"2100-01-01T00:00:00Z"}),
            true,
        )
        .await?,
    );
    assert!(after["lastSeq"].as_i64().unwrap() > seq, "{after}");
    assert_eq!(after["ownHost"], true);
    assert_eq!(after["conversation"], false);

    // A replica of the VM's thread that was never brought current has no
    // cursor until it is; a completed one reports its newest item.
    let replica = |report: &Value| {
        report["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["id"] == hosts.thread.as_str())
            .expect("the VM's thread is replicated on the hub")
            .clone()
    };
    let window = json!({"from":"2000-01-01T00:00:00Z","to":"2100-01-01T00:00:00Z"});
    hosts
        .hub
        .state
        .store
        .lock()
        .replica_clear_complete(&hosts.thread)?;
    let listed = replica(
        &crate::workflow::execute(&hosts.hub, &worker, "activity", window.clone(), true).await?,
    );
    assert_eq!(listed["ownHost"], false);
    assert!(listed["lastSeq"].is_null(), "{listed}");
    hosts
        .hub
        .state
        .store
        .lock()
        .replica_mark_complete(&hosts.thread)?;
    let listed =
        replica(&crate::workflow::execute(&hosts.hub, &worker, "activity", window, true).await?);
    assert!(listed["lastSeq"].is_i64(), "{listed}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn build_plan_records_the_built_revision_and_request_only_when_it_starts() -> Result<()> {
    let hosts = hosts(Link::Up)?;
    let core = &hosts.vm;
    let plan = hosts.plan["id"].as_str().unwrap();
    let revision = hosts.plan["revision"].as_u64().unwrap();
    let error = crate::workflow::execute(
        core,
        &hosts.thread,
        "build_plan",
        json!({"id": plan, "revision": revision + 1}),
        false,
    )
    .await
    .expect_err("a stale revision is refused");
    assert!(format!("{error:#}").contains("changed since"), "{error:#}");
    let unbuilt = core.state.store.lock().plan(plan)?;
    assert!(unbuilt.get("builtRevision").is_none(), "{unbuilt}");

    crate::workflow::execute(
        core,
        &hosts.thread,
        "build_plan",
        json!({"id": plan, "revision": revision}),
        false,
    )
    .await?;
    let built = core.state.store.lock().plan(plan)?;
    assert_eq!(built["builtRevision"], revision);
    assert_eq!(built["revision"], revision, "Build makes no new revision");
    let request = built["buildRequest"]
        .as_str()
        .expect("Build names its request");
    let mut store = core.state.store.lock();
    store.event(&json!({"kind":"modelItem","threadId":hosts.thread,"item":{"type":"message","id":request,"role":"user","content":[{"type":"input_text","text":"Implement"}]}}))?;
    assert_eq!(
        store.thread(&hosts.thread)?.request_id.as_deref(),
        Some(request),
        "once delivered, the owner works on the request the plan names"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_hinted_and_streaming_fanout_do_not_wait_for_hanging_sibling_peer() -> Result<()> {
    let hosts = hosts(Link::Up)?;
    let slow_root = tempfile::tempdir()?;
    let slow_vm = core(slow_root.path())?;
    let slow_requests = Arc::new(AtomicUsize::new(0));
    link_to_counted(
        &hosts.hub,
        &slow_vm,
        "vm-slow",
        Link::Hangs,
        Some(Arc::clone(&slow_requests)),
    )?;

    let id = hosts.plan["id"].as_str().unwrap();
    let bound = Duration::from_secs(5);

    // 1. Hinted lookup asks only the owning peer directly (0 requests sent to sibling peer).
    let started = std::time::Instant::now();
    let hinted = crate::peer_reads::plan_hinted(&hosts.hub, id, Some(&hosts.thread), bound).await?;
    assert_eq!(hinted["title"], "Share threads");
    assert_eq!(
        slow_requests.load(Ordering::SeqCst),
        0,
        "hinted lookup must not contact non-owning sibling peers"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "hinted lookup blocked on hanging sibling peer: {:?}",
        started.elapsed()
    );

    // 2. A stale hint pointing to the hanging peer still falls back within the same bound
    //    and returns the plan from the healthy owning peer.
    let stale_thread = Uuid::new_v4().to_string();
    {
        let mut store = slow_vm.state.store.lock();
        store.create(
            &stale_thread,
            "Stale thread on hanging peer",
            Workspace {
                cwd: hosts.cwd.clone(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let replica = store.thread(&stale_thread)?;
        hosts.hub.state.store.lock().replica_put_thread(&replica)?;
    }
    let started = std::time::Instant::now();
    let recovered = crate::peer_reads::plan_hinted(
        &hosts.hub,
        id,
        Some(&stale_thread),
        Duration::from_millis(300),
    )
    .await?;
    assert_eq!(recovered["title"], "Share threads");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stale hanging hint failed to fall back within bound: {:?}",
        started.elapsed()
    );

    // 3. Unhinted fan-out streams responses and returns as soon as the owning peer answers.
    let started = std::time::Instant::now();
    let streamed = crate::peer_reads::plan(&hosts.hub, id, bound).await?;
    assert_eq!(streamed["title"], "Share threads");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "unhinted fan-out blocked on hanging sibling peer: {:?}",
        started.elapsed()
    );

    // 3. Exact 36-char UUID lookups (lowercase & uppercase) and prefix lookups respect deleted threads.
    {
        let reader = hosts.vm.state.reader.lock();
        assert_eq!(reader.plans_matching(id)?.len(), 1);
        assert_eq!(reader.plans_matching(&id.to_ascii_uppercase())?.len(), 1);
        assert_eq!(reader.plans_matching(&id[..8])?.len(), 1);
        assert!(
            reader
                .plans_matching(&Uuid::new_v4().to_string())?
                .is_empty()
        );
    }
    {
        let mut store = hosts.vm.state.store.lock();
        store.patch(json!({"id": hosts.thread, "placement": "retired"}))?;
        store.delete_thread(&hosts.thread)?;
    }
    {
        let reader = hosts.vm.state.reader.lock();
        assert!(reader.plan(id)?.is_null());
        assert!(reader.plans_matching(id)?.is_empty());
        assert!(reader.plans_matching(&id.to_ascii_uppercase())?.is_empty());
        assert!(reader.plans_matching(&id[..8])?.is_empty());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_hinted_preserves_unlinked_host_error_when_sole_linked_hint_misses() -> Result<()> {
    let hosts = hosts(Link::Up)?;
    // Add a replica owned by an unlinked host while `vm-ada` is the only linked peer.
    let unlinked_root = tempfile::tempdir()?;
    let unlinked_vm = core(unlinked_root.path())?;
    let unlinked_thread = Uuid::new_v4().to_string();
    let unlinked_plan = {
        let mut store = unlinked_vm.state.store.lock();
        store.create(
            &unlinked_thread,
            "Unlinked owner thread",
            Workspace {
                cwd: hosts.cwd.clone(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let plan = store.create_plan(
            &unlinked_thread,
            json!({"name": "Unlinked plan", "overview": "Unlinked host", "plan": "# Hidden"}),
        )?;
        let replica = store.thread(&unlinked_thread)?;
        hosts.hub.state.store.lock().replica_put_thread(&replica)?;
        plan
    };

    // Stale hint points to the sole linked peer `vm-ada`, which misses; must report
    // the unlinked host error instead of returning `null` (not found).
    let unlinked_id = unlinked_plan["id"].as_str().unwrap();
    let error = crate::peer_reads::plan_hinted(
        &hosts.hub,
        unlinked_id,
        Some(&hosts.thread),
        Duration::from_secs(2),
    )
    .await
    .expect_err("sole linked peer miss with an unlinked host must report unreachable");
    let message = format!("{error:#}");
    assert!(message.starts_with(crate::link::LINK_ERROR), "{message}");
    assert!(message.contains("not linked to this daemon"), "{message}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_state_preserves_resolved_needs_for_unreplicated_answering_peer_threads()
-> Result<()> {
    struct AgentReadSession {
        owner: Core,
        hub: String,
    }
    impl crate::peers::Session for AgentReadSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            Box::pin(async move {
                handle_in(&self.owner, Actor::Peer(self.hub.clone()), request, None).await
            })
        }

        fn connected(&self) -> bool {
            true
        }

        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {"capabilities": [crate::link::PEER_AGENT_READS]}
            })
        }
    }

    let hosts = hosts(Link::Unregistered)?;
    let vm_host = hosts.vm.state.store.lock().host.clone();
    let hub_host = hosts.hub.state.store.lock().host.clone();
    hosts.hub.state.peers.register(Arc::new(Peer::new(
        vm_host,
        "vm-ada".into(),
        Arc::new(AgentReadSession {
            owner: hosts.vm.clone(),
            hub: hub_host,
        }),
    )))?;

    let chief = Uuid::new_v4().to_string();
    {
        let mut hub_store = hosts.hub.state.store.lock();
        hub_store.create(
            &chief,
            "Chief",
            Workspace {
                cwd: hosts.cwd.clone(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        hub_store.set_delegate(&chief, true)?;
        hub_store.event(&json!({
            "kind": "status",
            "threadId": chief,
            "status": "running",
            "turn": true
        }))?;
    }

    // Create a brand-new thread on `hosts.vm` that is NOT replicated into `hosts.hub`'s store,
    // and resolve a decision on it with a recorded user answer.
    let peer_only = Uuid::new_v4().to_string();
    let peer_need_id = {
        let mut vm_store = hosts.vm.state.store.lock();
        vm_store.create(
            &peer_only,
            "Brand-new peer worker",
            Workspace {
                cwd: hosts.cwd.clone(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        let need: crate::needs_human::DeclaredNeed = serde_json::from_value(json!({
            "kind": "decision",
            "url": format!("thread:{peer_only}"),
            "title": "Peer rollout choice",
            "question": "Ship to dev?",
            "blocked_on": "Choose dev or hold.",
            "context": "Peer thread not yet replicated to hub.",
            "options": ["Ship", "Hold"],
        }))?;
        vm_store.declare_needs(&peer_only, Some("n"), &[need])?;
        let open = vm_store.needs_human(Some(&peer_only))?.remove(0);
        let q_item: crate::model::Item = serde_json::from_value(open.question.clone().unwrap())?;
        let qid = q_item.request.unwrap().questions[0].id.clone();
        vm_store.answer_question(
            &peer_only,
            &q_item.id,
            std::collections::BTreeMap::from([(
                qid,
                serde_json::from_value(json!({"selected": ["Ship"], "text": "Go ahead"}))?,
            )]),
        )?;
        open.id
    };

    // Confirm `peer_only` is absent from the hub's local DB.
    assert!(hosts.hub.state.store.lock().thread(&peer_only).is_err());

    let reply =
        crate::workflow::execute(&hosts.hub, &chief, crate::tools::STATE, json!({}), true).await?;
    assert!(
        reply["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == peer_only),
        "unreplicated answering peer thread must appear in merged state.threads"
    );
    let peer_resolved = reply["resolvedNeeds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|need| need["id"] == peer_need_id)
        .unwrap_or_else(|| {
            panic!(
                "resolved need for unreplicated peer thread {peer_only} was dropped: {}",
                reply["resolvedNeeds"]
            )
        });
    assert_eq!(peer_resolved["threadId"], peer_only);
    assert_eq!(peer_resolved["question"], "Ship to dev?");
    assert_eq!(peer_resolved["resolution"], "answered");
    assert_eq!(
        peer_resolved["answer"],
        json!({"selected": ["Ship"], "text": "Go ahead"})
    );
    assert!(peer_resolved.get("declaration").is_none());
    assert!(peer_resolved.get("context").is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_read_thread_records_caps_older_peer_journal_even_without_local_journal()
-> Result<()> {
    struct OlderPeerSession {
        thread_id: String,
        peer_host: String,
    }
    impl crate::peers::Session for OlderPeerSession {
        fn request(
            &self,
            request: Request,
        ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
            let thread_id = self.thread_id.clone();
            let peer_host = self.peer_host.clone();
            Box::pin(async move {
                let Request::Workflow {
                    operation, input, ..
                } = request
                else {
                    anyhow::bail!("unexpected request");
                };
                assert_eq!(operation, "details");
                let view = input
                    .as_ref()
                    .and_then(|v| v["view"].as_str())
                    .unwrap_or("records");
                if view == "state" {
                    return Ok(json!({
                        "threadId": thread_id,
                        "title": "Legacy peer thread",
                        "status": "idle",
                        "activeTurn": false,
                        "placement": "active",
                        "queued": [],
                        "runningTools": [],
                        "waitingOnTools": false,
                        "unresolvedWork": false,
                        "requests": [],
                        "peerInbox": [],
                        "pendingAnswers": [],
                        "children": [],
                        "outgoingRequests": [],
                        "needsHuman": [],
                        "resolvedNeeds": [],
                    }));
                }
                // Simulate an older peer returning 150 journal entries (> 100), 60 raw
                // resolvedNeeds (> 50) with declaration.question & context bloat, and a PR
                // with passed + failed checkDetails.
                let journal: Vec<Value> = (0..150)
                    .map(|i| {
                        json!({
                            "id": i + 1,
                            "at": format!("2026-12-09T{:02}:{:02}:00Z", 10 + i / 60, i % 60),
                            "kind": "note",
                            "text": format!("Legacy journal entry #{i:03}"),
                            "data": {"i": i},
                        })
                    })
                    .collect();
                let resolved_needs: Vec<Value> = (0..60)
                    .map(|i| {
                        json!({
                            "id": format!("dec-legacy-{i:02}"),
                            "kind": "decision",
                            "threadId": thread_id,
                            "threadTitle": "Legacy peer thread",
                            "title": format!("Legacy decision {i:02}"),
                            "url": format!("thread:{thread_id}"),
                            "resolution": "answered",
                            "resolvedAt": format!("2026-12-09T12:{:02}:00Z", i),
                            "resolved": true,
                            "questionId": format!("q-{i:02}"),
                            "context": "Large legacy context blob",
                            "declaration": {
                                "kind": "decision",
                                "question": format!("Legacy question {i:02}?"),
                                "context": "Large legacy context blob",
                            },
                        })
                    })
                    .collect();
                Ok(json!({
                    "thread": {
                        "id": thread_id,
                        "title": "Legacy peer thread",
                        "host": peer_host,
                        "status": "idle",
                    },
                    "journal": journal,
                    "prs": [{
                        "id": "https://github.com/acme/repo/pull/99",
                        "url": "https://github.com/acme/repo/pull/99",
                        "number": 99,
                        "state": "OPEN",
                        "checks": "failed",
                        "checkDetails": [
                            {"name": "pass-1", "state": "passed", "required": true},
                            {"name": "pass-2", "state": "passed", "required": true},
                            {"name": "fail-1", "state": "failed", "required": true},
                        ],
                    }],
                    "needsHuman": [],
                    "resolvedNeeds": resolved_needs,
                }))
            })
        }

        fn connected(&self) -> bool {
            true
        }

        fn state(&self) -> Value {
            json!({
                "state": "connected",
                "daemon": {"capabilities": [crate::link::PEER_AGENT_READS]}
            })
        }
    }

    let hosts = hosts(Link::Unregistered)?;
    let vm_host = hosts.vm.state.store.lock().host.clone();
    hosts.hub.state.peers.register(Arc::new(Peer::new(
        vm_host.clone(),
        "peer-legacy".into(),
        Arc::new(OlderPeerSession {
            thread_id: hosts.thread.clone(),
            peer_host: vm_host,
        }),
    )))?;

    let caller = Uuid::new_v4().to_string();
    {
        let mut hub_store = hosts.hub.state.store.lock();
        hub_store.create(
            &caller,
            "Coordinator",
            Workspace {
                cwd: hosts.cwd.clone(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        hub_store.event(&json!({
            "kind": "status",
            "threadId": caller,
            "status": "running",
            "turn": true
        }))?;
        // Confirm hub has ZERO local journal entries for `hosts.thread`.
        let local_journal_count: i64 = hub_store.conn.query_row(
            "SELECT count(*) FROM journal WHERE thread_id=?1",
            [&hosts.thread],
            |row| row.get(0),
        )?;
        assert_eq!(local_journal_count, 0);
    }

    let reply = crate::workflow::execute(
        &hosts.hub,
        &caller,
        "details",
        json!({"id": hosts.thread, "view": "records"}),
        true,
    )
    .await?;

    // Journal from older peer MUST be truncated to newest 100 even when hub local_journal is empty.
    let journal = reply["journal"].as_array().unwrap();
    assert_eq!(journal.len(), crate::records::READ_THREAD_JOURNAL_LIMIT);
    assert_eq!(journal.len(), 100);
    assert_eq!(journal[0]["text"], "Legacy journal entry #149");
    assert_eq!(journal[99]["text"], "Legacy journal entry #050");

    // Resolved needs from older peer are leaned (preserving `question`) and capped to newest 50.
    let resolved = reply["resolvedNeeds"].as_array().unwrap();
    assert_eq!(resolved.len(), crate::needs_human::RESOLVED_NEEDS_LIMIT);
    assert_eq!(resolved.len(), 50);
    assert_eq!(resolved[0]["question"], "Legacy question 59?");
    assert_eq!(resolved[49]["question"], "Legacy question 10?");
    assert!(
        resolved
            .iter()
            .all(|r| r.get("declaration").is_none() && r.get("context").is_none())
    );

    // PR checkDetails from older peer are leaned to failing/pending only.
    let checks = reply["prs"][0]["checkDetails"].as_array().unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["name"], "fail-1");

    // `view=state` does not inject an empty `journal` array when absent.
    let state_reply = crate::workflow::execute(
        &hosts.hub,
        &caller,
        "details",
        json!({"id": hosts.thread, "view": "state"}),
        true,
    )
    .await?;
    assert!(state_reply.get("journal").is_none());
    Ok(())
}
