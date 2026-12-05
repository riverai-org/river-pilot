use std::{future::Future, pin::Pin, sync::Arc};

use anyhow::Result;
use serde_json::{Value, json};

use crate::{
    action::Actor,
    app::Core,
    link::SEARCH_OWNED,
    peers::{Peer, Session},
    session::{Request, handle, handle_in},
    store_tests::create,
};

/// The hub's link to an owner: each request runs on the owner as a linked
/// peer's would, and its hello lists `capabilities`.
struct Owner {
    core: Core,
    capabilities: Vec<&'static str>,
    dialed: bool,
}

impl Session for Owner {
    fn request(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + '_>> {
        Box::pin(handle_in(
            &self.core,
            Actor::Peer("hub".into()),
            request,
            None,
        ))
    }

    fn connected(&self) -> bool {
        true
    }

    fn state(&self) -> Value {
        json!({"daemon": {"capabilities": self.capabilities}})
    }

    fn data_lane(&self) -> bool {
        self.dialed
    }
}

fn said(core: &Core, thread: &str, id: &str, text: &str) -> Result<()> {
    let mut store = core.state.store.lock();
    store.event(&json!({"threadId": thread, "kind": "item",
        "item": {"id": id, "threadId": thread, "kind": "assistant", "state": "complete", "text": text}}))?;
    while !store.index_search_batch(100)? {}
    Ok(())
}

async fn search(hub: &Core, params: Value) -> Result<Value> {
    handle(
        hub,
        Actor::User,
        Request::Backend {
            method: "search_threads".into(),
            params,
        },
    )
    .await
}

fn held(core: &Core, thread: &str) -> Result<i64> {
    Ok(core.state.store.lock().conn.query_row(
        "SELECT count(*) FROM items WHERE thread_id=?1",
        [thread],
        |row| row.get(0),
    )?)
}

fn threads(result: &Value) -> Vec<String> {
    result["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|group| group["threadId"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// A hub holds a replica of an owner's thread but none of its messages.
/// Its own search answers at once and names the owner as one to ask; asked
/// with `host`, the hub has the owner search its own threads, and the
/// owner's old message is found without its transcript reaching the hub.
#[tokio::test(flavor = "multi_thread")]
async fn a_hub_finds_an_owners_message_it_does_not_hold_by_asking_the_owner() -> Result<()> {
    let (hub_root, hub) = crate::session_tests::core()?;
    let (vm_root, vm) = crate::session_tests::core()?;
    let mine = create(&mut hub.state.store.lock(), hub_root.path())?;
    said(&hub, &mine, "m", "the gateway on this machine")?;
    let theirs = create(&mut vm.state.store.lock(), vm_root.path())?;
    said(&vm, &theirs, "t", "the gateway on the vm")?;
    let replica = vm.state.store.lock().thread(&theirs)?;
    hub.state.store.lock().replica_put_thread(&replica)?;
    let vm_host = replica.host.clone();
    hub.state.peers.register(Arc::new(Peer::new(
        vm_host.clone(),
        "vm-ada".into(),
        Arc::new(Owner {
            core: vm.clone(),
            capabilities: vec![SEARCH_OWNED],
            dialed: true,
        }),
    )))?;

    let local = search(&hub, json!({"query": "gateway"})).await?;
    assert_eq!(threads(&local), std::slice::from_ref(&mine), "{local}");
    assert_eq!(
        local["hosts"],
        json!([{"host": vm_host, "askable": true}]),
        "{local}"
    );
    assert_eq!(
        held(&hub, &theirs)?,
        0,
        "the hub holds none of the owner's messages"
    );

    let asked = search(&hub, json!({"query": "gateway", "host": vm_host})).await?;
    assert_eq!(
        threads(&asked),
        std::slice::from_ref(&theirs),
        "only the owner's own thread: {asked}"
    );
    assert_eq!(held(&hub, &theirs)?, 0, "answering fetched no transcript");
    Ok(())
}

/// An owner without `search_owned` is listed but not askable, and asking
/// it anyway is refused here rather than sent.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_cannot_search_its_threads_is_not_asked() -> Result<()> {
    let (_hub_root, hub) = crate::session_tests::core()?;
    let (vm_root, vm) = crate::session_tests::core()?;
    let theirs = create(&mut vm.state.store.lock(), vm_root.path())?;
    let replica = vm.state.store.lock().thread(&theirs)?;
    hub.state.store.lock().replica_put_thread(&replica)?;
    let vm_host = replica.host.clone();
    hub.state.peers.register(Arc::new(Peer::new(
        vm_host.clone(),
        "vm-ada".into(),
        Arc::new(Owner {
            core: vm.clone(),
            capabilities: Vec::new(),
            dialed: true,
        }),
    )))?;

    let local = search(&hub, json!({"query": "gateway"})).await?;
    assert_eq!(local["hosts"], json!([{"host": vm_host, "askable": false}]));
    let refused = search(&hub, json!({"query": "gateway", "host": vm_host}))
        .await
        .expect_err("an owner without search_owned is not asked");
    assert!(
        format!("{refused:#}").contains("cannot search"),
        "{refused:#}"
    );
    Ok(())
}

/// An owner that dialed this hub sends every request on control, so a
/// search's answer would queue ahead of control replies: it is not asked.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_dialed_the_hub_is_not_asked() -> Result<()> {
    let (_hub_root, hub) = crate::session_tests::core()?;
    let (vm_root, vm) = crate::session_tests::core()?;
    let theirs = create(&mut vm.state.store.lock(), vm_root.path())?;
    let replica = vm.state.store.lock().thread(&theirs)?;
    hub.state.store.lock().replica_put_thread(&replica)?;
    let vm_host = replica.host.clone();
    hub.state.peers.register(Arc::new(Peer::new(
        vm_host.clone(),
        "vm-ada".into(),
        Arc::new(Owner {
            core: vm.clone(),
            capabilities: vec![SEARCH_OWNED],
            dialed: false,
        }),
    )))?;

    let local = search(&hub, json!({"query": "gateway"})).await?;
    assert_eq!(local["hosts"], json!([{"host": vm_host, "askable": false}]));
    let refused = search(&hub, json!({"query": "gateway", "host": vm_host}))
        .await
        .expect_err("an owner that dialed in is not asked");
    assert!(format!("{refused:#}").contains("on control"), "{refused:#}");
    Ok(())
}
