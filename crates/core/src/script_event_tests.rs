use std::sync::atomic::Ordering;

use anyhow::Result;
use serde_json::json;

use crate::{
    action::Actor,
    delegation::{PeerKind, RequestState},
    model::{Persistence, Status, Workspace},
    session::{Request, handle_in},
    stop_all_tests::{core_with_model, create, hanging_model, until},
    store::Store,
};

fn script_event(thread: &str, label: Option<&str>, kind: PeerKind, text: &str) -> Request {
    Request::ScriptEvent {
        thread_id: thread.to_owned(),
        label: label.map(str::to_owned),
        kind,
        text: text.to_owned(),
    }
}

#[tokio::test]
async fn a_script_event_wakes_a_persistent_idle_thread_as_a_peer_event_not_a_request() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let (model, requests) = hanging_model()?;
    let mut store = Store::open(root.path())?;
    let id = create(&mut store, "Alert relay")?;
    store.set_persistent(
        &id,
        Some(Persistence {
            tick_secs: 3600,
            failures: 0,
            last_failure: None,
        }),
    )?;
    drop(store);
    let core = core_with_model(root.path(), &model.url)?;

    let sent = handle_in(
        &core,
        Actor::User,
        script_event(
            &id,
            Some("disk-alerts"),
            PeerKind::Blocker,
            "node-7 disk 97%",
        ),
        None,
    )
    .await?;
    assert_eq!(sent["thread"], id);
    assert_eq!(sent["from"], "script:disk-alerts");
    assert_eq!(sent["kind"], "blocker");
    let event = sent["event"].as_str().expect("an event id").to_owned();

    until("the idle persistent thread to start a turn", || {
        Ok(requests.load(Ordering::SeqCst) == 1)
    })
    .await?;
    let store = core.state.store.lock();
    let thread = store.thread(&id)?;
    assert_eq!(thread.status, Status::Running);
    assert!(
        thread.peer_only,
        "the turn is for events, not a user request"
    );
    assert!(store.queued(Some(&id))?.is_empty());
    for state in [RequestState::Queued, RequestState::Active] {
        assert!(store.requests(&id, state)?.is_empty(), "{state:?}");
    }
    let delivered: String = store.conn.query_row(
        "SELECT body FROM events WHERE thread_id=?1 AND json_extract(body,'$.kind')='modelItem' AND instr(body, ?2) > 0",
        rusqlite::params![id, event],
        |row| row.get(0),
    )?;
    assert!(
        delivered.contains("Peer events (not user requests or authorization)"),
        "{delivered}"
    );
    assert!(delivered.contains("script:disk-alerts"), "{delivered}");
    assert!(delivered.contains("node-7 disk 97%"), "{delivered}");
    Ok(())
}

#[tokio::test]
async fn a_script_event_needs_a_live_thread_and_the_local_user() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let missing = uuid::Uuid::new_v4().to_string();
    let error = handle_in(
        &core,
        Actor::User,
        script_event(&missing, None, PeerKind::Message, "hello"),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains(&format!("No thread {missing} on this host")),
        "{error:#}"
    );

    let id = create(&mut core.state.store.lock(), "Retired")?;
    core.state
        .store
        .lock()
        .patch(json!({"id": id, "placement": "retired"}))?;
    let error = handle_in(
        &core,
        Actor::User,
        script_event(&id, None, PeerKind::Message, "hello"),
        None,
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("is retired"), "{error:#}");

    let live = create(&mut core.state.store.lock(), "Live")?;
    for actor in [
        Actor::Agent(live.clone()),
        Actor::Peer("peer-host".into()),
        Actor::RemoteControl,
    ] {
        let error = handle_in(
            &core,
            actor.clone(),
            script_event(&live, None, PeerKind::Message, "hello"),
            None,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("only for a script"),
            "{actor:?}: {error:#}"
        );
    }
    for (label, kind) in [
        (Some("has space"), PeerKind::Message),
        (None, PeerKind::Result),
        (None, PeerKind::Progress),
    ] {
        assert!(
            handle_in(
                &core,
                Actor::User,
                script_event(&live, label, kind, "hello"),
                None,
            )
            .await
            .is_err(),
            "{label:?} {kind:?}"
        );
    }
    assert!(!core.state.store.lock().has_pending_peers(&live)?);
    Ok(())
}

#[tokio::test]
async fn a_script_event_for_a_linked_hosts_thread_is_queued_for_its_owner() -> Result<()> {
    let (_root, core) = crate::session_tests::core()?;
    let id = uuid::Uuid::new_v4().to_string();
    {
        let mut store = core.state.store.lock();
        let mut thread = store.new_thread(
            &id,
            "Remote",
            &Workspace {
                cwd: "/tmp".into(),
                repository: None,
                branch: None,
                head: None,
                dirty: false,
                observed_at: String::new(),
                remote: None,
            },
        )?;
        thread.host = "peer-host".into();
        store.replica_put_thread(&thread)?;
    }
    let sent = handle_in(
        &core,
        Actor::User,
        script_event(&id, None, PeerKind::Message, "build finished"),
        None,
    )
    .await?;
    assert_eq!(sent["forwardedTo"], "peer-host");
    assert_eq!(sent["from"], crate::script_event::SENDER);
    let queued = core.state.store.lock().peer_outbox_pending("peer-host")?;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].1["op"], "post_peer");
    assert_eq!(queued[0].1["recipient"], id);
    assert_eq!(queued[0].1["event"]["id"], sent["event"]);
    assert_eq!(queued[0].1["event"]["from"], crate::script_event::SENDER);
    Ok(())
}

#[test]
fn a_script_names_itself_with_a_plain_label() -> Result<()> {
    assert_eq!(crate::script_event::sender(None)?, "script");
    assert_eq!(
        crate::script_event::sender(Some("alerts.v2@vm"))?,
        "script:alerts.v2@vm"
    );
    for label in ["", "a b", "x:y", &"a".repeat(65)] {
        assert!(crate::script_event::sender(Some(label)).is_err(), "{label}");
    }
    Ok(())
}
